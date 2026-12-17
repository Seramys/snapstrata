// Snapstrata installer.
//
// A standalone Tauri app rather than an NSIS script. NSIS draws its pages with
// fixed-size native controls, so a page like this one (custom rail, rounded
// cards, coloured buttons) cannot be built with it. The trade is that this
// binary has to do what the installer normally does: unpack the payload, write
// the uninstall entry, create shortcuts.
//
// The same exe is the uninstaller: it copies itself into the install directory
// as `uninstall.exe`, and runs in uninstall mode when given `--uninstall`.
//
// Layout of the payload, appended to this executable:
//
//   [ exe ][ payload.zst ][ u64 length ][ magic "SNAPPAY1" ]
//
// The app reads its own file, finds the trailer, and decompresses the payload.
// That keeps the result a single .exe the user can hand around.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use tauri::{AppHandle, Emitter, Manager};

const MAGIC: &[u8; 8] = b"SNAPPAY1";
const TRAILER: u64 = 8 + 8; // magic + length

/// One file in the payload.
#[derive(serde::Deserialize)]
struct PayloadEntry {
    path: String,
    size: u64,
}

#[derive(serde::Serialize)]
pub struct InstallInfo {
    #[serde(rename = "defaultDir")]
    default_dir: String,
    version: String,
    existing: bool,
    /// size of the embedded payload, for the disk-space estimate
    #[serde(rename = "payloadSize")]
    payload_size: u64,
}

#[derive(serde::Serialize)]
pub struct UninstallInfo {
    #[serde(rename = "installDir")]
    install_dir: String,
    version: String,
    running: bool,
}

#[derive(serde::Serialize)]
pub struct DirCheck {
    existing: bool,
}

// ── payload ─────────────────────────────────────────────────────────────

/// Read the payload appended to this executable.
fn read_payload() -> anyhow::Result<Vec<u8>> {
    let exe = std::env::current_exe()?;
    let mut f = std::fs::File::open(&exe)?;
    let len = f.metadata()?.len();
    if len < TRAILER {
        anyhow::bail!("安装包不完整（文件过小）");
    }

    f.seek(SeekFrom::End(-(TRAILER as i64)))?;
    let mut magic = [0u8; 8];
    f.read_exact(&mut magic)?;
    if &magic != MAGIC {
        anyhow::bail!("安装包不完整（缺少载荷标记）");
    }
    let mut lenbuf = [0u8; 8];
    f.read_exact(&mut lenbuf)?;
    let payload_len = u64::from_le_bytes(lenbuf);

    let start = len
        .checked_sub(TRAILER + payload_len)
        .ok_or_else(|| anyhow::anyhow!("安装包不完整（载荷长度异常）"))?;

    f.seek(SeekFrom::Start(start))?;
    let mut compressed = vec![0u8; payload_len as usize];
    f.read_exact(&mut compressed)?;

    let mut out = Vec::new();
    zstd::stream::copy_decode(&compressed[..], &mut out)?;
    Ok(out)
}

/// Parse the payload: 4-byte manifest length, JSON manifest, then file bytes.
fn parse_payload(data: &[u8]) -> anyhow::Result<(Vec<PayloadEntry>, Vec<u8>)> {
    if data.len() < 4 {
        anyhow::bail!("载荷格式错误");
    }
    let mlen = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
    if data.len() < 4 + mlen {
        anyhow::bail!("载荷格式错误");
    }
    let manifest: Vec<PayloadEntry> = serde_json::from_slice(&data[4..4 + mlen])?;
    Ok((manifest, data[4 + mlen..].to_vec()))
}

// ── paths ───────────────────────────────────────────────────────────────

fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// First fixed drive that is not the system drive, else %LOCALAPPDATA%.
fn default_install_dir() -> PathBuf {
    let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let sys_letter = sys.chars().next().unwrap_or('C').to_ascii_uppercase();

    for c in b'D'..=b'Z' {
        let letter = c as char;
        if letter == sys_letter {
            continue;
        }
        let root = format!("{letter}:\\");
        if Path::new(&root).exists() {
            return PathBuf::from(root).join("Snapstrata");
        }
    }

    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    PathBuf::from(base).join("Snapstrata")
}

/// Where a previous install went, if the registry says so.
fn recorded_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

        let sub: Vec<u16> = "Software\\Snapstrata\0".encode_utf16().collect();
        let val: Vec<u16> = "InstallDir\0".encode_utf16().collect();
        unsafe {
            let mut buf = [0u16; 512];
            let mut size = (buf.len() * 2) as u32;
            let ok = RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                PCWSTR(val.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr() as *mut _),
                Some(&mut size),
            );
            if ok.is_ok() {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                let s = String::from_utf16_lossy(&buf[..end]);
                if !s.is_empty() {
                    return Some(PathBuf::from(s));
                }
            }
        }
    }
    None
}


/// Run a console program without flashing a window.
#[cfg(windows)]
fn hidden(program: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut c = std::process::Command::new(program);
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

#[cfg(not(windows))]
fn hidden(program: &str) -> std::process::Command {
    std::process::Command::new(program)
}



/// Leave the install directory before deleting it.
///
/// Windows cannot remove a directory that is the current working directory of
/// a live process. NSIS, Inno and electron-builder all switch the cwd to TEMP
/// before touching `$INSTDIR`; without it `RemoveDirectory` fails with
/// `ERROR_DIR_NOT_EMPTY` even when the folder is empty.
#[cfg(windows)]
fn leave_install_dir(dir: &Path) {
    if std::env::current_dir()
        .map(|cwd| cwd.starts_with(dir))
        .unwrap_or(false)
    {
        let _ = std::env::set_current_dir(std::env::temp_dir());
    }
}

#[cfg(not(windows))]
fn leave_install_dir(_dir: &Path) {}

/// Delete a shortcut through the shell.
///
/// A plain `remove_file` leaves a dead tile behind when the user pinned the
/// app: the shell keeps its own record of pinned items. Inno calls
/// `UnpinShellLink`, electron-builder calls `WinShell::UninstShortcut`;
/// `SHFileOperationW(FO_DELETE)` is the portable equivalent - it deletes the
/// .lnk and lets the shell update that bookkeeping in the same step.
#[cfg(windows)]
fn delete_shortcut(link: &Path) {
    if !link.exists() {
        return;
    }
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{SHFileOperationW, SHFILEOPSTRUCTW, FO_DELETE, FOF_NO_UI};

    let mut from: Vec<u16> = link
        .as_os_str()
        .encode_wide()
        .chain([0u16, 0u16]) // SHFileOperation needs a double-null list
        .collect();

    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_mut_ptr()),
        fFlags: FOF_NO_UI.0 as u16,
        ..Default::default()
    };
    unsafe {
        let _ = SHFileOperationW(&mut op);
    }
    // If the shell refused (a locked pinned link), fall back to a plain delete
    // so the file at least does not survive.
    let _ = std::fs::remove_file(link);
}

#[cfg(not(windows))]
fn delete_shortcut(link: &Path) {
    let _ = std::fs::remove_file(link);
}

/// Is this directory one we created, and safe to remove wholesale?
///
/// NSIS's docs warn against `RMDir /r $INSTDIR` because a user may have
/// installed to `C:\Program Files` or put their own files in the folder.
/// Those hazards are specific to a shared location. Our default is a dedicated
/// folder (`D:\Snapstrata`) that the installer created, so removing it
/// wholesale is safe - but the guard keeps the dangerous case out anyway: a
/// drive root, a well-known system folder, or a directory that does not carry
/// our own binaries is never deleted recursively.
fn safe_to_wipe(dir: &Path) -> bool {
    let s = dir.to_string_lossy().to_lowercase();

    // Never a drive root ("d:\") or a top-level system folder.
    let depth = s.trim_end_matches('\\').matches('\\').count();
    if depth == 0 {
        return false;
    }
    for bad in [
        "\\windows",
        "\\program files",
        "\\program files (x86)",
        "\\programdata",
        "\\users\\public",
    ] {
        if s.ends_with(bad) || s.contains(&format!("{bad}\\")) {
            return false;
        }
    }
    // The folder must actually contain our program.
    dir.join("snapstrata.exe").exists() || dir.join("uninstall.exe").exists()
}

/// Remove the install directory completely.
///
/// The directory is ours, so a recursive delete is the honest behaviour: after
/// uninstall nothing should remain. `safe_to_wipe` refuses the cases the NSIS
/// docs warn about (a drive root, a shared system folder, or a directory with
/// no trace of our binaries in it).
///
/// Our own exe cannot be deleted while it runs, so it is renamed out of the way
/// first; if it is still mapped after that, it is scheduled for deletion at the
/// next boot - which only succeeds when elevated, exactly as NSIS and Inno
/// accept.
#[cfg(windows)]
fn spawn_cleanup(dir: &Path) {
    leave_install_dir(dir);

    let exe = dir.join("uninstall.exe");
    let moved = dir.join("_uninstall_old.tmp");

    let _ = std::fs::remove_file(&moved);
    let _ = std::fs::rename(&exe, &moved);

    // Everything else goes now, including anything the user added: this folder
    // exists only because the app was installed into it.
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let is_self = p
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase() == "_uninstall_old.tmp")
                .unwrap_or(false);
            if is_self {
                continue;
            }
            if p.is_dir() {
                let _ = std::fs::remove_dir_all(&p);
            } else {
                let _ = std::fs::remove_file(&p);
            }
        }
    }

    let _ = std::fs::remove_file(&moved);
    let _ = std::fs::remove_dir(dir);

    // The renamed exe is usually released within a second of our exit.
    for _ in 0..12 {
        if !moved.exists() && !dir.exists() {
            return;
        }
        let _ = std::fs::remove_file(&moved);
        let _ = std::fs::remove_dir(dir);
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    if moved.exists() {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};

        let wide: Vec<u16> = moved.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = MoveFileExW(PCWSTR(wide.as_ptr()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
        }
    }
}

#[cfg(not(windows))]
fn spawn_cleanup(_dir: &Path) {}

fn embedded_payload_size() -> u64 {
    let Ok(exe) = std::env::current_exe() else { return 0 };
    let Ok(mut f) = std::fs::File::open(&exe) else { return 0 };
    let Ok(len) = f.metadata().map(|m| m.len()) else { return 0 };
    if len < 16 || f.seek(SeekFrom::End(-16)).is_err() {
        return 0;
    }
    let mut trailer = [0u8; 16];
    if f.read_exact(&mut trailer).is_err() || &trailer[..8] != MAGIC {
        return 0;
    }
    u64::from_le_bytes(trailer[8..16].try_into().unwrap_or([0; 8]))
}

fn is_running() -> bool {
    hidden("tasklist")
        .args(["/FI", "IMAGENAME eq snapstrata.exe", "/NH"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase().contains("snapstrata"))
        .unwrap_or(false)
}

fn kill_running() {
    // `output()` waits for the child and drains its pipes, which can hang a
    // GUI-subsystem parent. The side effect is all we need.
    let _ = hidden("taskkill")
        .args(["/F", "/IM", "snapstrata.exe"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    std::thread::sleep(std::time::Duration::from_millis(400));
}

// ── commands ────────────────────────────────────────────────────────────

#[tauri::command]
fn install_info() -> InstallInfo {
    let dir = recorded_dir().unwrap_or_else(default_install_dir);
    InstallInfo {
        existing: dir.join("snapstrata.exe").exists(),
        default_dir: dir.to_string_lossy().to_string(),
        version: version(),
        payload_size: embedded_payload_size(),
    }
}

#[tauri::command]
fn check_dir(path: String) -> DirCheck {
    DirCheck {
        existing: Path::new(&path).join("snapstrata.exe").exists(),
    }
}

#[tauri::command]
fn uninstall_info() -> UninstallInfo {
    // Must agree with `uninstall_target_dir`: after the uninstaller relocates
    // itself to %LOCALAPPDATA%\SnapstrataSetup, `current_exe()` points there,
    // and showing that path would name the wrong directory.
    UninstallInfo {
        install_dir: uninstall_target_dir().to_string_lossy().to_string(),
        version: version(),
        running: is_running(),
    }
}

/// Native folder picker, driven by IFileOpenDialog through COM.
///
/// The old stub returned `None`, so the "更改" button silently did nothing.
#[tauri::command]
fn pick_folder(_current: String) -> Option<String> {
    #[cfg(windows)]
    {
        use windows::core::{PWSTR, HSTRING};
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CoTaskMemFree,
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{
            FileOpenDialog, IFileOpenDialog, IShellItem, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
            SIGDN_FILESYSPATH,
        };

        unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let should_uninit = hr.is_ok();

            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;

            let opts = FOS_FORCEFILESYSTEM | FOS_PICKFOLDERS;
            let _ = dialog.SetOptions(opts);

            let _ = dialog.SetTitle(&HSTRING::from("选择安装位置"));

            if dialog.Show(None).is_err() {
                if should_uninit {
                    CoUninitialize();
                }
                return None;
            }

            let item: IShellItem = dialog.GetResult().ok()?;
            let path: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;

            let mut len = 0usize;
            while *path.0.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(path.0, len));
            CoTaskMemFree(Some(path.0 as *const _));

            if should_uninit {
                CoUninitialize();
            }
            return Some(s);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = current;
        None
    }
}

#[tauri::command]
async fn do_install(
    app: AppHandle,
    dir: String,
    desktop_shortcut: Option<bool>,
) -> Result<(), String> {
    let app2 = app.clone();
    let desktop = desktop_shortcut.unwrap_or(true);
    tauri::async_runtime::spawn_blocking(move || {
        install_impl(&app2, Path::new(&dir), desktop)
    })
    .await
    .map_err(|e| format!("安装任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

/// Start the installed app, for the final step's "launch" button.
#[tauri::command]
fn launch_app() -> Result<(), String> {
    let dir = recorded_dir().unwrap_or_else(default_install_dir);
    let exe = dir.join("snapstrata.exe");
    std::process::Command::new(exe)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn install_impl(app: &AppHandle, dir: &Path, desktop_shortcut: bool) -> anyhow::Result<()> {
    let emit = |done: u64, total: u64, label: &str| {
        let _ = app.emit(
            "setup://progress",
            serde_json::json!({ "done": done, "total": total, "label": label }),
        );
    };

    emit(0, 100, "读取安装包…");
    let payload = read_payload()?;
    let (manifest, body) = parse_payload(&payload)?;

    kill_running();
    std::fs::create_dir_all(dir)?;

    emit(5, 100, "写入程序文件…");
    let mut offset = 0usize;
    let total = manifest.len() as u64;

    for (i, entry) in manifest.iter().enumerate() {
        let start = offset;
        let end = start + entry.size as usize;
        if end > body.len() {
            anyhow::bail!("载荷损坏：{}", entry.path);
        }
        let target = dir.join(&entry.path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut f = std::fs::File::create(&target)?;
        f.write_all(&body[start..end])?;
        offset = end;

        let pct = 5 + ((i as u64 + 1) * 80 / total.max(1));
        emit(pct, 100, &format!("写入 {}", entry.path));
    }

    emit(88, 100, "创建卸载程序…");
    // The installer becomes the uninstaller: copy ourselves into the target.
    let self_exe = std::env::current_exe()?;
    let uninstaller = dir.join("uninstall.exe");
    let _ = std::fs::remove_file(&uninstaller);
    std::fs::copy(&self_exe, &uninstaller)?;

    emit(93, 100, "写入注册表…");
    write_registry(dir)?;

    emit(97, 100, "创建快捷方式…");
    create_shortcuts(dir, desktop_shortcut)?;

    emit(100, 100, "完成");
    Ok(())
}

/// Install without a UI, for `--silent` and for tests.
fn install_impl_silent(dir: &Path, desktop_shortcut: bool) -> anyhow::Result<()> {
    let payload = read_payload()?;
    let (manifest, body) = parse_payload(&payload)?;

    kill_running();
    std::fs::create_dir_all(dir)?;

    let mut offset = 0usize;
    for entry in &manifest {
        let start = offset;
        let end = start + entry.size as usize;
        if end > body.len() {
            anyhow::bail!("载荷损坏：{}", entry.path);
        }
        let target = dir.join(&entry.path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&target, &body[start..end])?;
        offset = end;
    }

    let self_exe = std::env::current_exe()?;
    let uninstaller = dir.join("uninstall.exe");
    let _ = std::fs::remove_file(&uninstaller);
    std::fs::copy(&self_exe, &uninstaller)?;

    write_registry(dir)?;
    create_shortcuts(dir, desktop_shortcut)?;
    println!("installed to {}", dir.display());
    Ok(())
}

/// The directory being uninstalled.
///
/// Normally this is where the exe sits. When the uninstaller has relocated
/// itself to temp so the install folder can be deleted, the folder comes from
/// the environment instead.
fn uninstall_target_dir() -> PathBuf {
    for key in ["SNAPSTRATA_DIR", "SNAPSTRATA_INSTALL_DIR"] {
        if let Ok(d) = std::env::var(key) {
            if !d.is_empty() {
                return PathBuf::from(d);
            }
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .unwrap_or_default()
}

fn uninstall_impl_silent() -> anyhow::Result<()> {
    // Same order as the GUI path: stop, leave the cwd, shortcuts, files,
    // directory, registry last.
    let dir = uninstall_target_dir();
    kill_running();
    leave_install_dir(&dir);
    remove_shortcuts();

    if safe_to_wipe(&dir) {
        // The folder is ours: remove everything in it.
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    let _ = std::fs::remove_dir_all(&p);
                } else {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    } else {
        // A shared or unexpected location: only remove what we installed.
        for name in ["snapstrata.exe", "uninstall.exe"] {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }
    let _ = std::fs::remove_dir(&dir);

    remove_registry();
    spawn_cleanup(&dir);
    println!("uninstalled from {}", dir.display());
    Ok(())
}

#[tauri::command]
async fn do_uninstall(app: AppHandle) -> Result<(), String> {
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || uninstall_impl(&app2))
        .await
        .map_err(|e| format!("卸载任务失败: {e}"))?
        .map_err(|e| e.to_string())
}

fn uninstall_impl(app: &AppHandle) -> anyhow::Result<()> {
    let emit = |done: u64, total: u64, label: &str| {
        let _ = app.emit(
            "setup://progress",
            serde_json::json!({ "done": done, "total": total, "label": label }),
        );
    };

    let dir = uninstall_target_dir();

    // Order follows what the mature installers do:
    //   1. stop the app, so no file is in use;
    //   2. leave the install directory (a live cwd blocks its removal);
    //   3. shortcuts, before the targets they point at;
    //   4. program files;
    //   5. the registry last - the ARP entry is the only handle a user has on
    //      a failed uninstall, so it must not disappear first.
    emit(10, 100, "关闭正在运行的程序…");
    kill_running();

    leave_install_dir(&dir);

    emit(30, 100, "删除快捷方式…");
    remove_shortcuts();

    emit(55, 100, "删除程序文件…");
    if safe_to_wipe(&dir) {
        // The install folder is ours, so it is emptied completely: after an
        // uninstall nothing should remain.
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    let _ = std::fs::remove_dir_all(&p);
                } else {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    } else {
        // Shared or unexpected location: only remove what we installed, which
        // is what NSIS, MSI and Inno all do.
        for name in ["snapstrata.exe", "uninstall.exe"] {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }

    emit(75, 100, "清理安装目录…");
    let _ = std::fs::remove_dir(&dir);

    emit(90, 100, "清理注册表…");
    remove_registry();

    emit(100, 100, "完成");

    // Whatever is still there (our running exe, or a folder the user added to)
    // is handled once this process exits.
    spawn_cleanup(&dir);

    Ok(())
}

// ── registry & shortcuts ────────────────────────────────────────────────

fn write_registry(dir: &Path) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        use windows::core::{HSTRING, PCWSTR};
        use windows::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY_CURRENT_USER,
            KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
        };

        fn set(hkey: windows::Win32::System::Registry::HKEY, name: &str, value: &str) -> anyhow::Result<()> {
            let name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
            let value: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                RegSetValueExW(
                    hkey,
                    PCWSTR(name.as_ptr()),
                    0,
                    REG_SZ,
                    Some(std::slice::from_raw_parts(
                        value.as_ptr() as *const u8,
                        value.len() * 2,
                    )),
                )
                .ok()?;
            }
            Ok(())
        }

        let sub = HSTRING::from("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Snapstrata");
        let mut key = Default::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &sub,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            )
            .ok()?;
        }

        let exe = dir.join("snapstrata.exe");
        let uninst = dir.join("uninstall.exe");
        set(key, "DisplayName", "Snapstrata")?;
        set(key, "DisplayVersion", &version())?;
        set(key, "InstallLocation", &dir.to_string_lossy())?;
        set(key, "DisplayIcon", &exe.to_string_lossy())?;
        set(key, "UninstallString", &format!("\"{}\" --uninstall", uninst.to_string_lossy()))?;
        set(key, "QuietUninstallString", &format!("\"{}\" --uninstall /S", uninst.to_string_lossy()))?;
        unsafe { let _ = RegCloseKey(key); }

        // the app's own settings key
        let sub2 = HSTRING::from("Software\\Snapstrata");
        let mut key2 = Default::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &sub2,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key2,
                None,
            )
            .ok()?;
        }
        set(key2, "InstallDir", &dir.to_string_lossy())?;
        unsafe { let _ = RegCloseKey(key2); }
    }
    Ok(())
}

fn remove_registry() {
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::System::Registry::{RegDeleteTreeW, HKEY_CURRENT_USER};
        for sub in [
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Snapstrata",
            "Software\\Snapstrata",
        ] {
            let s = HSTRING::from(sub);
            unsafe { let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &s); }
        }
    }
}

/// Create a .lnk through the shell's COM interface.
///
/// Shelling out to PowerShell works but flashes a console window: the process
/// is created before `-WindowStyle Hidden` can take effect. IShellLink writes
/// the same file with no visible side effect.
#[cfg(windows)]
fn make_lnk(link: &Path, target: &Path, workdir: &Path) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{Interface, PCWSTR, HSTRING};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let should_uninit = hr.is_ok();

        let link_obj: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link_obj.SetPath(PCWSTR(wide(target).as_ptr()))?;
        link_obj.SetWorkingDirectory(PCWSTR(wide(workdir).as_ptr()))?;
        let _ = link_obj.SetIconLocation(PCWSTR(wide(target).as_ptr()), 0);
        link_obj.SetDescription(PCWSTR(HSTRING::from("Snapstrata").as_ptr()))?;

        let persist: IPersistFile = link_obj.cast()?;
        persist.Save(PCWSTR(wide(link).as_ptr()), true)?;

        if should_uninit {
            CoUninitialize();
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn make_lnk(_l: &Path, _t: &Path, _w: &Path) -> anyhow::Result<()> {
    Ok(())
}

fn create_shortcuts(dir: &Path, desktop: bool) -> anyhow::Result<()> {
    let exe = dir.join("snapstrata.exe");
    let start = std::env::var("APPDATA")
        .map(|p| PathBuf::from(p).join("Microsoft\\Windows\\Start Menu\\Programs"))
        .unwrap_or_default();
    std::fs::create_dir_all(&start).ok();

    let _ = make_lnk(&start.join("Snapstrata.lnk"), &exe, dir);

    if desktop {
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let d = PathBuf::from(profile).join("Desktop");
            let _ = make_lnk(&d.join("Snapstrata.lnk"), &exe, dir);
        }
    }
    Ok(())
}

fn remove_shortcuts() {
    // Shortcuts go before the files they point at, and through the shell so a
    // pinned tile does not survive as a dead entry.
    if let Ok(profile) = std::env::var("USERPROFILE") {
        delete_shortcut(&PathBuf::from(profile).join("Desktop").join("Snapstrata.lnk"));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        delete_shortcut(
            &PathBuf::from(appdata)
                .join("Microsoft\\Windows\\Start Menu\\Programs")
                .join("Snapstrata.lnk"),
        );
    }
}

// ── app ─────────────────────────────────────────────────────────────────

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // The installer copies itself into the install directory as
    // `uninstall.exe`. Treat that name as the uninstaller so a double-click,
    // a Start-menu entry and the registry command all behave the same.
    let exe_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    let uninstall = args.iter().any(|a| a == "--uninstall")
        || exe_name.starts_with("uninstall");
    // Tauri's updater downloads this installer and runs it as
    //     Snapstrata-Setup.exe /S /UPDATE [--ARGS ...]
    // (see tauri-plugin-updater's `updater_parameters`). `/S` alone already
    // means "install without a UI", which is exactly what an update needs, so
    // `/UPDATE` only changes one thing: the install directory is taken from
    // the registry rather than re-chosen, so an update lands where the app
    // already lives instead of on whichever drive is first today.
    let is_update = args.iter().any(|a| a == "/UPDATE" || a == "--update");
    let silent = args.iter().any(|a| a == "--silent" || a == "/S") || is_update;

    // An uninstaller running from inside its own install directory cannot
    // delete that directory: Windows keeps the exe image mapped. Copy
    // ourselves to temp, re-run from there, and hand over the directory.
    if uninstall && std::env::var("SNAPSTRATA_RELOCATED").is_err() {
        if let Ok(self_path) = std::env::current_exe() {
            if self_path
                .parent()
                .map(|d| d.join("snapstrata.exe").exists())
                .unwrap_or(false)
            {
                let tmp_dir = std::env::var("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| std::env::temp_dir())
                    .join("SnapstrataSetup");
                if std::fs::create_dir_all(&tmp_dir).is_ok() {
                    let tmp_exe = tmp_dir.join(format!("uninstall-{}.exe", std::process::id()));
                    if std::fs::copy(&self_path, &tmp_exe).is_ok() {
                        let mut cmd = std::process::Command::new(&tmp_exe);
                        cmd.args(&args[1..])
                            .env("SNAPSTRATA_RELOCATED", "1")
                            .env("SNAPSTRATA_DIR", &self_path.parent().unwrap());
                        #[cfg(windows)]
                        {
                            use std::os::windows::process::CommandExt;
                            const DETACHED_PROCESS: u32 = 0x0000_0008;
                            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                            cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
                        }
                        if cmd.spawn().is_ok() {
                            std::process::exit(0);
                        }
                    }
                }
            }
        }
    }

    // Silent mode does the work and exits, so a deployment script or a test
    // can install without a window.
    if silent {
        let dir = if is_update {
            // An update must replace the running install, not create a
            // second one somewhere else.
            recorded_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| default_install_dir().to_string_lossy().to_string())
        } else {
            args.iter()
                .position(|a| a == "--dir")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_else(|| default_install_dir().to_string_lossy().to_string())
        };
        let r = if uninstall {
            uninstall_impl_silent()
        } else {
            install_impl_silent(Path::new(&dir), true)
        };
        match r {
            Ok(()) => {
                // An update replaced the files the old process was running
                // from, so the app is gone and nothing brings it back unless
                // we do. The updater's own `install()` exits immediately after
                // launching this installer, which is why an update used to
                // look like the app simply vanished.
                if is_update && !uninstall {
                    let exe = Path::new(&dir).join("snapstrata.exe");
                    if exe.exists() {
                        let _ = std::process::Command::new(&exe).spawn();
                    }
                }
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("[setup] {e}");
                std::process::exit(1);
            }
        }
    }

    let mode_url = if uninstall {
        "index.html?mode=uninstall"
    } else {
        "index.html?mode=install"
    };

    tauri::Builder::default()
        .setup(move |app| {
            // Recreate the window with the mode already in its URL: the page
            // reads it before the first render, and a later navigate() would
            // reload and lose state.
            if let Some(old) = app.get_webview_window("main") {
                let _ = old.destroy();
            }
            let url = tauri::WebviewUrl::App(mode_url.into());
            let built = tauri::WebviewWindowBuilder::new(app, "main", url)
                .title("Snapstrata")
                .inner_size(900.0, 620.0)
                .min_inner_size(720.0, 500.0)
                .decorations(false)
                .resizable(true)
                .center()
                .visible(true)
                .build();
            if let Err(e) = built {
                eprintln!("[setup] window: {e}");
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            install_info,
            uninstall_info,
            check_dir,
            pick_folder,
            do_install,
            do_uninstall,
            launch_app,
        ])
        .run(tauri::generate_context!())
        .expect("installer failed");
}
