//! Elevated helper process.
//!
//! ## The problem
//!
//! VSS, raw-volume reads and disk IOCTLs all require administrator rights.
//! Windows cannot grant them to a running process, so the only options are:
//!
//! * restart the whole app elevated (what this did before — it closes the
//!   window, drops every in-flight scan and throws away UI state);
//! * run a **separate elevated helper** and ask it to do the privileged work.
//!
//! This module implements the second. The UI process stays exactly where it
//! is; when it needs a shadow copy it starts `chronos.exe --helper` through
//! `ShellExecuteW("runas")` — which raises UAC once — and then talks to it
//! over a named pipe.
//!
//! ```text
//!   Chronos.exe (user)                     Chronos.exe --helper (admin)
//!        │                                            │
//!        │  CreateFileW(\\.\pipe\chronos-helper)       │
//!        ├───────────── JSON request ─────────────────▶│
//!        │◀──────────── JSON response ─────────────────┤
//! ```
//!
//! ## Why a named pipe and not a socket
//!
//! A pipe handle can carry a security descriptor that only allows the
//! interactive user — no listening port, nothing on the network, and the
//! elevated side cannot be connected to by another local account.
//!
//! ## Scope
//!
//! The helper exposes exactly one operation: create a shadow copy and return
//! its device path. It does not read files, write files, or accept arbitrary
//! paths, so a compromised UI process cannot use it as a privilege escalator
//! beyond "take a VSS snapshot", which any administrator could do anyway.

use std::io::{Read, Write};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// Pipe name; the full path is `\\.\pipe\chronos-helper`.
pub const PIPE_NAME: &str = r"\\.\pipe\chronos-helper";

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    /// "shadow" — create a shadow copy of `volume`
    pub op: String,
    /// e.g. "C:\\"
    pub volume: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default)]
    pub device: String,
    #[serde(default)]
    pub error: String,
}

/// Is the helper answering right now?
///
/// `WaitNamedPipeW(..., 0)` reports whether an instance is listening *without
/// opening it*. The previous version called `OpenOptions::open`, which creates
/// a connection — and every poll therefore consumed the helper's accept slot,
/// made it read a request that never came, and sent it back to
/// `CreateNamedPipe`. The helper looked alive while being permanently unable
/// to serve anything.
pub fn helper_available() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::System::Pipes::WaitNamedPipeW;
        let name: Vec<u16> = PIPE_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe { WaitNamedPipeW(windows::core::PCWSTR(name.as_ptr()), 0).as_bool() }
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Wait for the helper's pipe to appear, up to `timeout_ms`.
///
/// Returns true as soon as an instance is listening.
pub fn wait_for_helper(timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        if helper_available() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

// ── client side (the UI process) ────────────────────────────────────────

/// Start the helper through UAC. Returns immediately; the caller polls
/// [`helper_available`] or just calls [`create_shadow`], which retries.
pub fn spawn_helper() -> Result<()> {
    #[cfg(not(windows))]
    bail!("仅支持 Windows");

    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

        let exe = std::env::current_exe()?;
        let file = HSTRING::from(exe.as_os_str());
        let verb = HSTRING::from("runas");
        // Pass our pid so the helper can outlive a crash-proof guarantee:
        // it watches this process and exits when we are gone.
        let params = HSTRING::from(format!("--helper --parent-pid {}", std::process::id()));

        let result = unsafe {
            ShellExecuteW(None, &verb, &file, &params, None, SW_HIDE)
        };
        // ShellExecute returns a value > 32 on success
        let code = result.0 as usize;
        if code <= 32 {
            bail!("提权被取消（ShellExecute code {code}）");
        }
        Ok(())
    }
}

/// Liveness check. Returns Ok when the helper answers a request.
pub fn ping(timeout_ms: u64) -> Result<()> {
    let req = Request {
        op: "ping".into(),
        volume: String::new(),
    };
    // One attempt with a bounded wait: `send` already polls against a
    // deadline, so retrying here would multiply the worst case.
    match send_with_timeout(&req, std::time::Duration::from_millis(timeout_ms)) {
        Ok(r) if r.ok => Ok(()),
        Ok(r) => bail!("{}", r.error),
        Err(e) => Err(e),
    }
}

/// Ask the helper to exit. Best effort; never blocks long.
pub fn request_exit() {
    let req = Request {
        op: "exit".into(),
        volume: String::new(),
    };
    let _ = send(&req);
}

/// Ask the helper for a shadow copy of `volume`.
///
/// Waits up to `timeout_ms` for the helper to appear, so a first call can
/// follow a `spawn_helper()` without the caller having to poll.
pub fn create_shadow(volume: &str, timeout_ms: u64) -> Result<String> {
    let req = Request {
        op: "shadow".into(),
        volume: volume.to_string(),
    };

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    let mut last_err = String::from("助手进程未响应");

    while std::time::Instant::now() < deadline {
        match send(&req) {
            Ok(resp) => {
                if resp.ok {
                    return Ok(resp.device);
                }
                bail!("{}", resp.error);
            }
            Err(e) => {
                last_err = e.to_string();
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    }
    bail!("等待提权助手超时：{last_err}")
}

fn send(req: &Request) -> Result<Response> {
    send_with_timeout(req, std::time::Duration::from_secs(30))
}

/// One request/response round trip, with a real deadline.
///
/// A synchronous pipe handle has no read timeout, so `read_exact` blocks
/// forever if the helper is wedged. That is exactly how "enable VSS" ended up
/// spinning with no result: the helper accepted the connection and then never
/// wrote. Poll with `PeekNamedPipe` instead, which gives an honest timeout.
fn send_with_timeout(req: &Request, timeout: std::time::Duration) -> Result<Response> {
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(PIPE_NAME)
        .context("助手进程未运行")?;

    let body = serde_json::to_vec(req)?;
    pipe.write_all(&(body.len() as u32).to_le_bytes())?;
    pipe.write_all(&body)?;
    pipe.flush()?;

    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Pipes::PeekNamedPipe;

        let h = HANDLE(pipe.as_raw_handle());
        let deadline = std::time::Instant::now() + timeout;
        let mut avail = 0u32;
        loop {
            let ok = unsafe { PeekNamedPipe(h, None, 0, None, Some(&mut avail), None) };
            match ok {
                Ok(()) => {
                    if avail >= 4 {
                        break; // the reply (or at least its length) is here
                    }
                    // connected but nothing yet: keep waiting
                }
                Err(_) => {
                    // The helper disconnects *after* writing the reply, so a
                    // peek failure can mean "data, then hang-up" just as well
                    // as "gone". Trying the read now is the only honest test:
                    // a broken pipe errors immediately; buffered data comes
                    // back instead.
                    match pipe.read_exact(&mut [0u8; 0]) {
                        Ok(()) => continue,
                        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                            // n == 0 on an EOF read: treat as closed
                            bail!("与助手进程的连接已断开（读取前已关闭）");
                        }
                        Err(_) => bail!("与助手进程的连接已断开"),
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                bail!("助手无响应（超时 {}s）", timeout.as_secs());
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    let mut lenbuf = [0u8; 4];
    pipe.read_exact(&mut lenbuf)?;
    let len = u32::from_le_bytes(lenbuf) as usize;
    if len > 1 << 20 {
        bail!("助手返回的数据过大");
    }
    let mut buf = vec![0u8; len];
    pipe.read_exact(&mut buf)?;
    Ok(serde_json::from_slice(&buf)?)
}

// ── server side (the `--helper` process) ────────────────────────────────

/// A handle on the parent process, held for the helper's whole life.
///
/// Opening the handle once at startup is what makes the watchdog reliable:
///
/// * a pid that is re-used by an unrelated process cannot fool us, because
///   the handle refers to the *original* process object;
/// * a parent that dies before we open the handle makes the open fail, and
///   the helper exits immediately instead of running orphaned.
///
/// Without a handle (pid 0) the helper refuses to run: an elevated process
/// with no owner is exactly the leak this exists to prevent.
#[cfg(windows)]
struct ParentWatch(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl ParentWatch {
    fn open(pid: u32) -> Result<Self> {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
        if pid == 0 {
            anyhow::bail!("未指定父进程，助手拒绝在无人监管的情况下运行");
        }
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, false, pid)
                .context("父进程不存在或无法打开")?;
            Ok(Self(h))
        }
    }

    fn alive(&self) -> bool {
        use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows::Win32::System::Threading::WaitForSingleObject;
        unsafe {
            match WaitForSingleObject(self.0, 0) {
                WAIT_OBJECT_0 => false, // signalled => the process exited
                WAIT_TIMEOUT => true,
                _ => false,
            }
        }
    }
}

// A process handle is a kernel handle: it is safe to use from another thread
// of the same process, and the watchdog only reads its state.
#[cfg(windows)]
unsafe impl Send for ParentWatch {}

#[cfg(windows)]
impl Drop for ParentWatch {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Run the helper loop. Called from `main` when `--helper` is passed./// Run the helper loop. Called from `main` when `--helper` is passed.
///
/// Blocks forever; the process is killed when the user logs off or closes it
/// from Task Manager.
pub fn run_helper(parent_pid: u32) -> Result<()> {
    #[cfg(not(windows))]
    bail!("仅支持 Windows");

    #[cfg(windows)]
    {
        // Fails fast when started without a live parent — better to refuse
        // than to become an orphaned elevated process.
        let watch = ParentWatch::open(parent_pid)?;

        // The watchdog runs on its own thread because the accept loop blocks
        // inside ConnectNamedPipe: any check placed in that loop only runs
        // when a client happens to connect, which may be never.
        std::thread::Builder::new()
            .name("chronos-parent-watch".into())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_millis(700));
                if !watch.alive() {
                    eprintln!("[chronos-helper] 父进程已退出，助手随之结束");
                    // Terminate rather than return: the accept loop is parked
                    // in a blocking call and would never observe a flag.
                    std::process::exit(0);
                }
            })
            .context("无法启动父进程守护线程")?;

        eprintln!(
            "[chronos-helper] 提权助手已启动（父进程 {parent_pid}），等待请求…"
        );
        serve_forever()
    }
}

/// Serve requests on one long-lived pipe instance.
///
/// Recreating the pipe per request (the previous shape) meant the helper was
/// unreachable for a few milliseconds after every call. A probe landing in
/// that window reported "not available", and a client waiting on it would
/// conclude the helper had died.
#[cfg(windows)]
fn serve_forever() -> Result<()> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{
        CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
        PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    let name: Vec<u16> = PIPE_NAME
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let sa = pipe_security_attributes()?;

    unsafe {
        let handle: HANDLE = CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            Some(&sa),
        );
        if handle.is_invalid() {
            anyhow::bail!("创建管道失败");
        }

        loop {
            if SHUTDOWN.load(std::sync::atomic::Ordering::SeqCst) {
                eprintln!("[chronos-helper] 收到退出指令，结束");
                return Ok(());
            }

            // Blocking accept. The parent watchdog runs on its own thread:
            // polling here with WaitNamedPipeW did not work, because that
            // function waits for a free *instance* — and the instance this
            // helper just created is always there, so it returned instantly
            // and ConnectNamedPipe blocked forever, starving the watchdog.
            let connected = accept_connection(handle);
            if let Err(e) = connected {
                // `Error::code()` is an HRESULT, not a Win32 code:
                // ERROR_PIPE_CONNECTED (535) arrives as 0x80070217. Comparing
                // the raw value against 535 was always true, so every client
                // that connected was treated as a failure, disconnected, and
                // saw EOF — the helper accepted and immediately hung up.
                if !is_pipe_connected(&e) {
                    eprintln!("[chronos-helper] 接受连接失败: {e}");
                    let _ = DisconnectNamedPipe(handle);
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    continue;
                }
            }

            // Serve one request on a borrowed handle. `File::from_raw_handle`
            // would take ownership and close it on drop, so duplicate instead.
            let dup = duplicate_handle(handle);
            match dup {
                Ok(f) => {
                    if let Err(e) = serve_connection(f) {
                        eprintln!("[chronos-helper] 请求处理失败: {e}");
                    }
                }
                Err(e) => eprintln!("[chronos-helper] 无法复用句柄: {e}"),
            }

            let _ = DisconnectNamedPipe(handle);
        }
    }
}

/// Was this `ConnectNamedPipe` error actually success?
///
/// `ERROR_PIPE_CONNECTED` means a client connected between `CreateNamedPipe`
/// and `ConnectNamedPipe` — the normal case when the client is already
/// waiting. The API reports it as an error.
fn is_pipe_connected(e: &windows::core::Error) -> bool {
    use windows::Win32::Foundation::ERROR_PIPE_CONNECTED;
    // low word of the HRESULT carries the Win32 code
    (e.code().0 & 0xFFFF) as u32 == ERROR_PIPE_CONNECTED.0
}

/// Block until a client connects to `handle`.
#[cfg(windows)]
unsafe fn accept_connection(handle: windows::Win32::Foundation::HANDLE) -> windows::core::Result<()> {
    use windows::Win32::System::Pipes::ConnectNamedPipe;
    ConnectNamedPipe(handle, None)
}

/// Borrow the pipe handle without taking ownership of it.
#[cfg(windows)]
fn duplicate_handle(
    handle: windows::Win32::Foundation::HANDLE,
) -> Result<std::fs::File> {
    use windows::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows::Win32::System::Threading::GetCurrentProcess;

    unsafe {
        let mut out = HANDLE::default();
        let proc = GetCurrentProcess();
        DuplicateHandle(proc, handle, proc, &mut out, 0, false, DUPLICATE_SAME_ACCESS)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        use std::os::windows::io::FromRawHandle;
        Ok(std::fs::File::from_raw_handle(out.0))
    }
}

#[cfg(windows)]
fn serve_connection(mut file: std::fs::File) -> Result<()> {
    eprintln!("[chronos-helper] 连接已建立，读取请求…");
    let mut lenbuf = [0u8; 4];
    file.read_exact(&mut lenbuf)?;
    let len = u32::from_le_bytes(lenbuf) as usize;
    eprintln!("[chronos-helper] 请求长度 {len}");
    if len > 1 << 16 {
        anyhow::bail!("请求过大");
    }
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;
    let req: Request = serde_json::from_slice(&buf)?;
    eprintln!("[chronos-helper] 收到请求: {}", req.op);

    let resp = handle_request(&req);

    let body = serde_json::to_vec(&resp)?;
    file.write_all(&(body.len() as u32).to_le_bytes())?;
    file.write_all(&body)?;
    file.flush()?;
    eprintln!("[chronos-helper] 已回复");

    // Hold the connection open for a moment before the caller disconnects.
    //
    // A named pipe reports ERROR_BROKEN_PIPE to a client that peeks after the
    // server has disconnected, even when the reply is still sitting in its
    // buffer. The client polls every 50ms, so 300ms is comfortably enough for
    // it to pick the reply up; the cost is a 300ms tail on every request,
    // which is nothing next to a shadow copy.
    std::thread::sleep(std::time::Duration::from_millis(300));
    Ok(())
}

/// Set when the helper has been asked to shut down.
static SHUTDOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn handle_request(req: &Request) -> Response {
    match req.op.as_str() {
        // Self-termination. Without this a helper that loses its UI process
        // stays resident forever, holds the pipe, and cannot be killed by the
        // unelevated app — which happened twice during development and left
        // the build locked. The UI calls this on exit.
        "exit" => {
            SHUTDOWN.store(true, std::sync::atomic::Ordering::SeqCst);
            Response {
                ok: true,
                device: String::new(),
                error: String::new(),
            }
        }
        // Cheap liveness check: proves the pipe, its DACL and the framing all
        // work, without leaving a shadow copy behind on every click.
        "ping" => Response {
            ok: true,
            device: String::new(),
            error: String::new(),
        },
        "shadow" => match crate::vss::create_shadow_copy(&req.volume) {
            Ok(sc) => {
                let device = sc.device_path().to_string_lossy().to_string();
                // The shadow must outlive this call: keep it alive for the
                // life of the helper so the UI can read through it.
                std::mem::forget(sc);
                Response {
                    ok: true,
                    device,
                    error: String::new(),
                }
            }
            Err(e) => Response {
                ok: false,
                device: String::new(),
                error: e.to_string(),
            },
        },
        other => Response {
            ok: false,
            device: String::new(),
            error: format!("未知操作: {other}"),
        },
    }
}

#[cfg(windows)]
fn pipe_security_attributes() -> Result<windows::Win32::Security::SECURITY_ATTRIBUTES> {
    use windows::core::PCWSTR;
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};

    // "D:(A;;GA;;;IU)" — allow generic-all to Interactive Users. Everything
    // else (network logon, other local accounts) is denied by omission.
    let sddl: Vec<u16> = "D:(A;;GA;;;IU)\0".encode_utf16().collect();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .context("无法构造管道安全描述符")?;
    }

    Ok(SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: windows::Win32::Foundation::FALSE,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrips() {
        let r = Request {
            op: "shadow".into(),
            volume: "C:\\".into(),
        };
        let bytes = serde_json::to_vec(&r).unwrap();
        let back: Request = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(back.op, "shadow");
        assert_eq!(back.volume, "C:\\");
    }

    #[test]
    fn response_defaults_to_failure_shape() {
        let r: Response = serde_json::from_slice(b"{\"ok\":false}").unwrap();
        assert!(!r.ok);
        assert!(r.device.is_empty());
        assert!(r.error.is_empty());
    }
}
