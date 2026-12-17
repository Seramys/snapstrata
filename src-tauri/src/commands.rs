//! Tauri command surface — the only bridge between the Vue UI and Rust.
//!
//! Two rules hold across this file:
//!
//! 1. **No long task holds `AppState.repo`.** Every command that can run for
//!    seconds opens its own cheap `CasRepo` handle; a shared mutex around a
//!    multi-minute scan is what froze the whole UI.
//! 2. **Long work runs on the blocking pool** (`spawn_blocking`), never on a
//!    tokio worker, so progress events still reach the webview.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::cas::{self, CasRepo, SnapshotMeta};

pub struct AppState {
    /// Kept so the scheduler thread is stopped when the app exits. Commands
    /// open their own cheap repository handle via `repo()`.
    pub scheduler: std::sync::Mutex<Option<crate::scheduler::Scheduler>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            scheduler: std::sync::Mutex::new(None),
        }
    }
}

fn default_repo_root() -> PathBuf {
    crate::config::repo_root()
}

/// One repository handle for the whole process.
///
/// A fresh handle per command would make `physical_bytes`'s TTL cache useless
/// and re-read the index on every call. `CasRepo` is `Sync`, so a shared
/// instance is safe and cheaper.
fn repo() -> anyhow::Result<&'static CasRepo> {
    static REPO: std::sync::OnceLock<CasRepo> = std::sync::OnceLock::new();
    if let Some(r) = REPO.get() {
        return Ok(r);
    }
    let opened = CasRepo::open(default_repo_root())?;
    // another thread may have won the race; either instance is valid
    Ok(REPO.get_or_init(|| opened))
}

fn image_store() -> anyhow::Result<crate::image::ImageStore> {
    crate::image::ImageStore::open(crate::config::data_dir().join("images"))
}

// ═══════════════ 仪表盘 ═══════════════

#[derive(Serialize)]
pub struct Dashboard {
    pub snapshot_count: usize,
    pub logical_bytes: u64,
    pub physical_bytes: u64,
    pub saved_pct: u64,
    pub elevated: bool,
    pub repo_path: String,
    pub encrypted: bool,
    /// the repository shares a volume with the system drive
    pub same_volume_as_system: bool,
    pub chunk_count: u64,
    pub pack_count: u64,
}

#[tauri::command]
pub fn get_dashboard() -> Result<Dashboard, String> {
    let repo = repo().map_err(|e| e.to_string())?;
    let (count, logical, physical) = cas::repo_summary(&repo).map_err(|e| e.to_string())?;
    let saved_pct = if logical > 0 {
        ((logical.saturating_sub(physical)) as f64 / logical as f64 * 100.0).round() as u64
    } else {
        0
    };
    Ok(Dashboard {
        snapshot_count: count,
        logical_bytes: logical,
        physical_bytes: physical,
        saved_pct,
        elevated: crate::vss::is_elevated(),
        repo_path: default_repo_root().to_string_lossy().to_string(),
        encrypted: true,
        same_volume_as_system: crate::config::repo_is_on_system_volume(),
        chunk_count: repo.chunk_count(),
        pack_count: repo.pack_count(),
    })
}

#[tauri::command]
pub fn list_snapshots() -> Result<Vec<SnapshotMeta>, String> {
    repo()
        .and_then(|r| r.list_snapshots())
        .map_err(|e| e.to_string())
}

// ═══════════════ 快照 ═══════════════

#[derive(Deserialize)]
pub struct CreateSnapshotArgs {
    pub path: String,
    pub label: Option<String>,
    /// Force VSS off even when elevated (useful for testing / network paths).
    #[serde(default)]
    pub disable_vss: bool,
}

/// Where a snapshot will be read from, and how paths map back to reality.
enum Source {
    Direct(PathBuf),
    Shadow {
        read_root: PathBuf,
        shadow: PathBuf,
        original: PathBuf,
        _guard: crate::vss::ShadowCopy,
    },
}

impl Source {
    fn read_root(&self) -> &Path {
        match self {
            Source::Direct(p) => p,
            Source::Shadow { read_root, .. } => read_root,
        }
    }
}

/// Pick the volume root ("C:\\") that contains `path`, or None.
fn volume_root_of(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let b = s.as_bytes();
    if b.len() >= 2 && b[1] == b':' {
        Some(format!("{}:\\", &s[..1]))
    } else {
        None
    }
}

/// Take a snapshot. Progress streams to the UI as `snapshot://progress`
/// events, so the frontend never blocks on a long scan.
#[tauri::command]
pub async fn create_snapshot(
    app: AppHandle,
    args: CreateSnapshotArgs,
) -> Result<SnapshotMeta, String> {
    let root = PathBuf::from(&args.path);
    if !root.exists() {
        return Err(format!("路径不存在: {}", args.path));
    }
    if !root.is_dir() {
        return Err(format!("请选择一个文件夹: {}", args.path));
    }

    let label = args
        .label
        .unwrap_or_else(|| format!("{} 快照", chrono::Local::now().format("%m-%d %H:%M")));

    // ── choose the read source ──────────────────────────────────────
    //
    // Two ways to get a shadow:
    //   * we are already elevated — call VSS in-process;
    //   * we are not — ask the elevated helper. It raises UAC once and then
    //     stays resident, so the window never restarts.
    let elevated = crate::vss::is_elevated();
    let mut source = Source::Direct(root.clone());
    let vss_note: String;

    if args.disable_vss {
        vss_note = "已手动禁用 VSS".into();
    } else if let Some(vol) = volume_root_of(&root) {
        let _ = app.emit("snapshot://progress", "正在建立 VSS 卷影…");

        let shadow_device: Option<PathBuf> = if elevated {
            match crate::vss::create_shadow_copy(&vol) {
                Ok(guard) => {
                    let device = guard.device_path().clone();
                    let read_root = guard.map_path(&root.to_string_lossy());
                    if read_root.exists() {
                        vss_note = format!("VSS 卷影已建立 ({vol})");
                        source = Source::Shadow {
                            read_root,
                            shadow: device.clone(),
                            original: root.clone(),
                            _guard: guard,
                        };
                        Some(device)
                    } else {
                        vss_note = format!(
                            "卷影路径不可读（{}），回退到直接读取",
                            read_root.display()
                        );
                        None
                    }
                }
                Err(e) => {
                    vss_note = format!("VSS 建立失败，回退到直接读取: {e}");
                    None
                }
            }
        } else {
            // Not elevated: go through the helper.
            let _ = app.emit(
                "snapshot://progress",
                "正在请求管理员权限建立卷影（首次会弹出 UAC）…",
            );
            match helper_shadow(&vol) {
                Ok(device) => {
                    let read_root = PathBuf::from(&device)
                        .join(crate::cas::strip_volume(&root.to_string_lossy()).trim_start_matches(['\\', '/']));
                    if read_root.exists() {
                        vss_note = format!("VSS 卷影已建立 ({vol}，经提权助手)");
                        source = Source::Shadow {
                            read_root: read_root.clone(),
                            shadow: PathBuf::from(&device),
                            original: root.clone(),
                            // the shadow lives in the helper process; there is
                            // no local guard to drop
                            _guard: crate::vss::ShadowCopy::detached(PathBuf::from(&device)),
                        };
                        Some(PathBuf::from(&device))
                    } else {
                        vss_note = format!(
                            "卷影路径不可读（{}），回退到直接读取",
                            read_root.display()
                        );
                        None
                    }
                }
                Err(e) => {
                    vss_note = format!("VSS 建立失败，回退到直接读取: {e}");
                    None
                }
            }
        };
        let _ = shadow_device;
    } else {
        vss_note = "非本地卷，跳过 VSS".into();
    }

    // Tell the UI which path was chosen and why — silent fallback is a
    // support nightmare ("why did my open files get skipped?").
    let _ = app.emit("snapshot://vss", &vss_note);
    let _ = app.emit("snapshot://progress", "正在分块与去重…");

    // ── run the scan, streaming progress ────────────────────────────
    let read_root = source.read_root().to_path_buf();
    let mode_owned = match &source {
        Source::Direct(_) => None,
        Source::Shadow { shadow, original, .. } => Some((shadow.clone(), original.clone())),
    };
    let repo_root = default_repo_root();
    let label_for_scan = label.clone();
    let app_for_scan = app.clone();
    // Reset the flag before starting; a stale `true` would abort instantly.
    cas::clear_cancel();

    let snap = tauri::async_runtime::spawn_blocking(move || {
        let repo = CasRepo::open(&repo_root)?;
        let mode = match &mode_owned {
            None => cas::PathMode::Direct,
            Some((shadow, original)) => cas::PathMode::ViaShadow {
                shadow: shadow.as_path(),
                original: original.as_path(),
            },
        };

        // Reuse unchanged files from the newest snapshot that covers this root.
        // Without this, every backup re-reads every byte of the volume.
        let prev = repo
            .list_snapshots()
            .ok()
            .and_then(|snaps| {
                snaps
                    .into_iter()
                    .find(|s| s.source_root.eq_ignore_ascii_case(&root.to_string_lossy()))
            })
            .and_then(|s| repo.file_index(&s.id).ok());
        let prev_reused = prev.as_ref().map(|p| p.len()).unwrap_or(0);
        if prev_reused > 0 {
            let _ = app_for_scan.emit(
                "snapshot://progress",
                serde_json::json!({
                    "files": 0,
                    "bytes": 0,
                    "current": format!("已载入 {prev_reused} 个文件的指纹，未修改的文件将直接复用"),
                }),
            );
        }

        let last = std::sync::Mutex::new(std::time::Instant::now());
        let app_cb = app_for_scan.clone();
        let cb = move |files: u64, bytes: u64, current: &str| {
            let fire = match last.lock() {
                Ok(mut t) => {
                    if t.elapsed().as_millis() >= 100 {
                        *t = std::time::Instant::now();
                        true
                    } else {
                        false
                    }
                }
                Err(_) => false,
            };
            if fire {
                let _ = app_cb.emit(
                    "snapshot://progress",
                    serde_json::json!({
                        "files": files,
                        "bytes": bytes,
                        "current": current,
                    }),
                );
            }
        };
        cas::ingest_tree_full(
            &repo,
            &read_root,
            &mode,
            &label_for_scan,
            "",
            prev.as_ref(),
            Some(&cb),
        )
    })
    .await
    .map_err(|e| format!("扫描任务失败: {e}"))?
    .map_err(|e| e.to_string())?;

    let _ = app.emit(
        "snapshot://progress",
        serde_json::json!({
            "files": snap.file_count,
            "bytes": snap.logical_bytes,
            "current": "",
            "done": true,
        }),
    );
    let _ = app.emit("snapshot://vss", &vss_note);
    if snap.skipped > 0 {
        let _ = app.emit(
            "snapshot://warning",
            format!("{} 个文件无法读取，已跳过", snap.skipped),
        );
    }

    Ok(SnapshotMeta::from_snapshot(&snap))
}

/// Get a shadow copy through the elevated helper, starting it if needed.
///
/// The first call raises UAC; after that the helper stays resident and later
/// calls are a pipe round-trip. This is what keeps "enable VSS" from
/// restarting the window.
fn helper_shadow(volume: &str) -> Result<String, String> {
    // fast path: the helper is already up
    if crate::elevate::helper_available() {
        return crate::elevate::create_shadow(volume, 30_000).map_err(|e| e.to_string());
    }
    crate::elevate::spawn_helper().map_err(|e| e.to_string())?;
    // UAC + process start + pipe listen: give it a generous window
    crate::elevate::create_shadow(volume, 90_000).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn cancel_snapshot() {
    cas::request_cancel();
}

/// Delete one snapshot's manifest. Data blocks stay until the GC pass runs.
#[tauri::command]
pub fn delete_snapshot(id: String) -> Result<Vec<SnapshotMeta>, String> {
    let repo = repo().map_err(|e| e.to_string())?;
    repo.delete_snapshot(&id).map_err(|e| e.to_string())?;
    repo.list_snapshots().map_err(|e| e.to_string())
}

/// Report whether the process can use VSS right now.
#[derive(Serialize)]
pub struct ElevationStatus {
    pub elevated: bool,
    pub can_vss: bool,
    pub hint: String,
}

#[tauri::command]
pub fn get_elevation() -> ElevationStatus {
    let elevated = crate::vss::is_elevated();
    ElevationStatus {
        elevated,
        can_vss: elevated,
        hint: if elevated {
            "已提权，可备份被占用的文件".into()
        } else {
            "未提权：打开的文件会被跳过。以管理员身份运行可启用 VSS。".into()
        },
    }
}

#[derive(Serialize)]
pub struct VerifyResult {
    pub checked: u64,
    pub bad: u64,
    pub errors: Vec<String>,
    pub ok: bool,
}

#[tauri::command]
pub async fn verify_snapshot(id: String) -> Result<VerifyResult, String> {
    let res = tauri::async_runtime::spawn_blocking(move || {
        let repo = repo()?;
        let (checked, bad, errors) = repo.verify_snapshot(&id)?;
        crate::audit::record(&id, checked, bad);
        Ok::<_, anyhow::Error>(VerifyResult {
            checked,
            bad,
            ok: bad == 0,
            errors,
        })
    })
    .await
    .map_err(|e| format!("校验任务失败: {e}"))?
    .map_err(|e| e.to_string())?;
    Ok(res)
}

#[derive(Deserialize)]
pub struct RestoreArgs {
    pub snapshot_id: String,
    /// absolute path of the single file to restore
    pub file_path: String,
    /// where to write it; empty = restore next to the original with a suffix
    pub dest: Option<String>,
}

/// Restore one file, streaming it to disk after verifying every chunk.
///
/// Returns the path actually written so the UI can show it.
#[tauri::command]
pub async fn restore_file(args: RestoreArgs) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo()?;
        // Read only the entries up to the match, never the whole manifest.
        let entry = repo
            .find_file(&args.snapshot_id, &args.file_path)?
            .ok_or_else(|| anyhow::anyhow!("快照中不存在该文件: {}", args.file_path))?;

        let dest = match args.dest.as_deref() {
            Some(d) if !d.trim().is_empty() => {
                let d = PathBuf::from(d);
                // A folder means "put it there under its own name".
                if d.is_dir() {
                    let name = Path::new(&entry.path)
                        .file_name()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("restored"));
                    d.join(name)
                } else {
                    d
                }
            }
            _ => PathBuf::from(format!("{}.restored", entry.path)),
        };

        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&dest)?;
        let bytes = repo.restore_file_to(&entry, &mut out)?;
        out.sync_all()?;
        Ok::<_, anyhow::Error>((dest, bytes))
            .map(|(d, _)| d.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| format!("恢复任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

#[derive(Serialize)]
pub struct FileRow {
    pub path: String,
    pub size: u64,
    pub mtime: i64,
    pub chunks: usize,
}

#[derive(Serialize)]
pub struct FilePage {
    pub rows: Vec<FileRow>,
    /// total entries matching the query, across the whole snapshot
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
}

/// One page of a snapshot's file list.
///
/// The old version returned every file in one IPC message. A full-volume
/// snapshot of a 1M-file disk made that call produce a hundred-megabyte JSON
/// payload and freeze the webview.
#[tauri::command]
pub fn list_snapshot_files(
    id: String,
    query: Option<String>,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<FilePage, String> {
    let repo = repo().map_err(|e| e.to_string())?;
    let offset = offset.unwrap_or(0);
    let limit = limit.unwrap_or(200).clamp(1, 2000);
    let (files, total) = repo
        .list_files_page(&id, query.as_deref().unwrap_or(""), offset, limit)
        .map_err(|e| e.to_string())?;
    Ok(FilePage {
        rows: files
            .into_iter()
            .map(|f| FileRow {
                path: f.path,
                size: f.size,
                mtime: f.mtime,
                chunks: f.chunks.len(),
            })
            .collect(),
        total,
        offset,
        limit,
    })
}

#[tauri::command]
pub fn open_repo_folder(app: AppHandle) -> Result<(), String> {
    let path = default_repo_root();
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    tauri_plugin_opener::open_path(path, None::<&str>).map_err(|e| e.to_string())?;
    let _ = app;
    Ok(())
}

/// Demo data so the UI is fully populated on first launch, before the user
/// has taken a real snapshot. Mirrors the numbers in the prototype exactly.
#[tauri::command]
pub fn seed_demo() -> Result<(), String> {
    let repo = repo().map_err(|e| e.to_string())?;
    if !repo.list_snapshots().map_err(|e| e.to_string())?.is_empty() {
        return Ok(());
    }

    // Outside the repo: the repo itself is excluded from every snapshot.
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    let demo = base.join("Chronos").join("demo-src");
    std::fs::create_dir_all(&demo).map_err(|e| e.to_string())?;
    for (name, body) in [
        ("ledger.db", "chronos ledger\nexchange_rate,amount\n"),
        ("Cargo.toml", "[package]\nname = \"chronos-core\"\n"),
        ("snapshot_engine.rs", "pub fn snapshot() {}\n"),
    ] {
        std::fs::write(demo.join(name), body).map_err(|e| e.to_string())?;
    }

    cas::ingest_tree(repo, &demo, "初始化锚点").map_err(|e| e.to_string())?;
    Ok(())
}

// ═══════════════ 系统镜像 ═══════════════

#[tauri::command]
pub fn list_images() -> Result<Vec<crate::image::ImageManifest>, String> {
    image_store()
        .and_then(|s| s.list())
        .map_err(|e| e.to_string())
}

#[derive(Serialize)]
pub struct ImageJob {
    pub id: String,
    pub label: String,
    pub partition_style: String,
    pub disk_size_bytes: u64,
    pub volumes: usize,
    pub logical_bytes: u64,
    pub compressed_bytes: u64,
    pub has_boot_sector: bool,
}

/// Create a full system image. Streams `image://progress` events.
#[tauri::command]
pub async fn create_system_image(
    app: AppHandle,
    label: Option<String>,
) -> Result<ImageJob, String> {
    let store = image_store().map_err(|e| e.to_string())?;

    // Reading the disk geometry and the partition table needs admin. Say so
    // up front instead of failing halfway with an opaque error.
    if !crate::vss::is_elevated() {
        return Err("创建系统镜像需要管理员权限，请点击「启用 VSS（提权）」".into());
    }

    let app_cb = app.clone();
    let progress = move |stage: &str, done: u64, total: u64| {
        let _ = app_cb.emit(
            "image://progress",
            serde_json::json!({ "stage": stage, "done": done, "total": total }),
        );
    };

    let repo_root = default_repo_root();
    let label_owned = label.unwrap_or_else(|| "系统镜像".to_string());

    let man = tauri::async_runtime::spawn_blocking(move || {
        let repo = CasRepo::open(&repo_root)?;
        // Image the disk the system volume lives on, not a guessed disk 0.
        let disk = crate::image::system_disk_index();
        crate::image::create_image(&store, &repo, &label_owned, disk, Some(&progress))
    })
    .await
    .map_err(|e| format!("镜像任务失败: {e}"))?
    .map_err(|e| e.to_string())?;

    Ok(ImageJob {
        id: man.id,
        label: man.label,
        partition_style: man.partition_style,
        disk_size_bytes: man.disk_size_bytes,
        volumes: man.volumes.len(),
        logical_bytes: man.logical_bytes,
        compressed_bytes: man.compressed_bytes,
        has_boot_sector: man.has_boot_sector,
    })
}

#[tauri::command]
pub async fn verify_image(id: String) -> Result<VerifyResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = image_store()?;
        let repo = repo()?;
        let (ok, problems) = crate::image::verify_image(&store, &repo, &id)?;
        Ok::<_, anyhow::Error>(VerifyResult {
            checked: 0,
            bad: problems.len() as u64,
            errors: problems,
            ok,
        })
    })
    .await
    .map_err(|e| format!("校验任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

#[derive(Deserialize)]
pub struct RestoreImageArgs {
    pub image_id: String,
    pub volume: String,
    pub dest: String,
}

#[tauri::command]
pub async fn restore_image(args: RestoreImageArgs) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let store = image_store()?;
        let repo = repo()?;
        let dest = PathBuf::from(&args.dest);
        std::fs::create_dir_all(&dest)?;
        let (files, bytes) = crate::image::restore_image_files(
            &store,
            &repo,
            &args.image_id,
            &args.volume,
            &dest,
        )?;
        Ok::<_, anyhow::Error>(format!(
            "已还原 {files} 个文件，共 {bytes} 字节到 {}",
            dest.display()
        ))
    })
    .await
    .map_err(|e| format!("还原任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

/// Delete an image's directory (manifest + MBR/GPT copies). Its CAS chunks
/// stay until GC, exactly like a deleted snapshot.
#[tauri::command]
pub fn delete_image(id: String) -> Result<Vec<crate::image::ImageManifest>, String> {
    let store = image_store().map_err(|e| e.to_string())?;
    let dir = store.image_dir(&id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    store.list().map_err(|e| e.to_string())
}

// ═══════════════ 快照对比 ═══════════════

#[tauri::command]
pub async fn diff_snapshots(
    from: String,
    to: String,
    limit: Option<usize>,
) -> Result<crate::diff::SnapshotDiff, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo()?;
        crate::diff::diff_snapshots(&repo, &from, &to, limit.unwrap_or(500))
    })
    .await
    .map_err(|e| format!("对比任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

// ═══════════════ 自动快照调度 ═══════════════

#[tauri::command]
pub fn get_policies() -> Vec<crate::scheduler::Policy> {
    let mut file = crate::scheduler::load_policies();
    for p in file.policies.iter_mut() {
        p.next_run = crate::scheduler::next_run_of(p);
    }
    file.policies
}

#[tauri::command]
pub fn save_policy(policy: crate::scheduler::Policy) -> Result<Vec<crate::scheduler::Policy>, String> {
    let mut file = crate::scheduler::load_policies();
    match file.policies.iter_mut().find(|p| p.id == policy.id) {
        Some(existing) => *existing = policy,
        None => file.policies.push(policy),
    }
    crate::scheduler::save_policies(&file).map_err(|e| e.to_string())?;
    Ok(file.policies)
}

#[tauri::command]
pub fn delete_policy(id: String) -> Vec<crate::scheduler::Policy> {
    let mut file = crate::scheduler::load_policies();
    file.policies.retain(|p| p.id != id);
    let _ = crate::scheduler::save_policies(&file);
    file.policies
}

/// Run a policy's snapshot immediately, regardless of its interval.
///
/// Goes through the same VSS-aware path as a manual snapshot: an automated
/// backup that silently skipped every locked file was the weakest link in
/// the whole product.
#[tauri::command]
pub async fn run_policy_now(
    app: AppHandle,
    id: String,
) -> Result<SnapshotMeta, String> {
    let mut file = crate::scheduler::load_policies();
    let policy = file
        .policies
        .iter()
        .find(|p| p.id == id)
        .cloned()
        .ok_or("策略不存在")?;

    let root = PathBuf::from(&policy.path);
    if !root.exists() {
        return Err(format!("路径不存在: {}", policy.path));
    }

    let app_cb = app.clone();
    let snap = tauri::async_runtime::spawn_blocking(move || {
        crate::scheduler::run_policy(&policy, Some(&|s: &str| {
            let _ = app_cb.emit("snapshot://progress", s);
        }))
    })
    .await
    .map_err(|e| format!("执行任务失败: {e}"))?
    .map_err(|e| e.to_string())?;

    // Refresh the timestamps only after the snapshot succeeded.
    if let Some(p) = file.policies.iter_mut().find(|p| p.id == id) {
        p.last_run = chrono::Local::now().to_rfc3339();
        p.next_run = crate::scheduler::next_run_of(p);
    }
    let _ = crate::scheduler::save_policies(&file);

    Ok(SnapshotMeta::from_snapshot(&snap))
}

/// History of automated runs, newest first.
#[tauri::command]
pub fn scheduler_history() -> Result<Vec<SnapshotMeta>, String> {
    let repo = repo().map_err(|e| e.to_string())?;
    let all = repo.list_snapshots().map_err(|e| e.to_string())?;
    Ok(all.into_iter().filter(|s| !s.policy.is_empty()).collect())
}

// ═══════════════ 块级垃圾回收 ═══════════════

#[derive(Serialize)]
pub struct GcStatus {
    pub live_chunks: u64,
    pub dead_chunks: u64,
    pub dead_bytes: u64,
    pub repo_bytes: u64,
}

#[tauri::command]
pub async fn gc_status() -> Result<GcStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo()?;
        let (live, dead, dead_bytes) = repo.gc_preview()?;
        Ok::<_, anyhow::Error>(GcStatus {
            live_chunks: live,
            dead_chunks: dead,
            dead_bytes,
            repo_bytes: repo.physical_bytes(),
        })
    })
    .await
    .map_err(|e| format!("GC 统计失败: {e}"))?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn run_gc(dry_run: bool) -> Result<crate::cas::GcReport, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo()?;
        repo.gc(dry_run)
    })
    .await
    .map_err(|e| format!("GC 任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

// ═══════════════ 扇区级块镜像 ═══════════════

#[derive(Serialize)]
pub struct BlockImageRow {
    pub id: String,
    pub label: String,
    pub created_at: String,
    pub volume: String,
    pub total_bytes: u64,
    pub stored_blocks: u64,
    pub zero_blocks: u64,
    pub materialized_bytes: u64,
    pub via_vss: bool,
}

/// Capture a whole volume sector by sector.
///
/// This is the difference between "copy the files" and "copy the disk": the
/// result includes NTFS metadata, the VBR, security descriptors, and
/// unallocated space, so it can be written back to a bare disk and boot.
/// Requires administrator rights because raw volume I/O does.
#[tauri::command]
pub async fn create_block_image(
    app: AppHandle,
    volume: String,
    label: Option<String>,
) -> Result<BlockImageRow, String> {
    let letter = volume.trim_end_matches(':').chars().next().unwrap_or('C');
    let vol_root = format!("{letter}:\\");
    let app_cb = app.clone();

    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo()?;

        // A live volume yields a torn image. Read the frozen shadow instead.
        let shadow = crate::vss::create_shadow_copy(&vol_root).ok();
        let (source, via_vss) = match &shadow {
            Some(sc) => (sc.device_path().clone(), true),
            None => (PathBuf::from(format!(r"\\.\{letter}:")), false),
        };

        let progress = |done: u64, total: u64| {
            let _ = app_cb.emit(
                "block://progress",
                serde_json::json!({ "done": done, "total": total }),
            );
        };

        let img = crate::block::capture(
            &repo,
            &source,
            &format!("{letter}:"),
            label.as_deref().unwrap_or("块级镜像"),
            512,
            via_vss,
            Some(&progress),
        )?;
        drop(shadow);

        Ok::<_, anyhow::Error>(BlockImageRow {
            id: img.id.clone(),
            label: img.label.clone(),
            created_at: img.created_at.clone(),
            volume: img.volume.clone(),
            total_bytes: img.total_bytes,
            stored_blocks: img.stored_blocks,
            zero_blocks: img.zero_blocks,
            materialized_bytes: img.materialized_bytes(),
            via_vss: img.via_vss,
        })
    })
    .await
    .map_err(|e| format!("块镜像任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_block_images() -> Result<Vec<BlockImageRow>, String> {
    crate::block::list()
        .map(|v| {
            v.into_iter()
                .map(|img| BlockImageRow {
                    id: img.id.clone(),
                    label: img.label.clone(),
                    created_at: img.created_at.clone(),
                    volume: img.volume.clone(),
                    total_bytes: img.total_bytes,
                    stored_blocks: img.stored_blocks,
                    zero_blocks: img.zero_blocks,
                    materialized_bytes: img.materialized_bytes(),
                    via_vss: img.via_vss,
                })
                .collect()
        })
        .map_err(|e| e.to_string())
}

#[derive(Serialize)]
pub struct BlockVerifyResult {
    pub checked: u64,
    pub problems: Vec<String>,
    pub ok: bool,
}

#[tauri::command]
pub async fn verify_block_image(id: String) -> Result<BlockVerifyResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo()?;
        let (checked, problems) = crate::block::verify(&repo, &id)?;
        Ok::<_, anyhow::Error>(BlockVerifyResult {
            checked,
            ok: problems.is_empty(),
            problems,
        })
    })
    .await
    .map_err(|e| format!("校验任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

#[derive(Deserialize)]
pub struct RestoreBlockArgs {
    pub image_id: String,
    pub target: String,
}

/// Write a block image back onto a raw target (a disk, a mounted VHDX, or a
/// file). This is destructive: the caller must have chosen an empty target.
#[tauri::command]
pub async fn restore_block_image(args: RestoreBlockArgs) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let repo = repo()?;
        let (blocks, bytes) = crate::block::restore(
            &repo,
            &args.image_id,
            Path::new(&args.target),
            None,
        )?;
        Ok::<_, anyhow::Error>(format!("已写入 {blocks} 个块，共 {bytes} 字节到 {}", args.target))
    })
    .await
    .map_err(|e| format!("还原任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn delete_block_image(id: String) -> Result<(), String> {
    crate::block::delete(&id).map_err(|e| e.to_string())
}

// ═══════════════ 远程目标 ═══════════════

#[derive(Deserialize)]
pub struct RemoteConfigArgs {
    pub kind: String,
    pub endpoint: Option<String>,
    pub bucket: Option<String>,
    pub region: Option<String>,
    pub access_key: Option<String>,
    /// plaintext secret; encrypted with DPAPI before it touches disk
    pub secret_key: Option<String>,
    pub prefix: Option<String>,
    pub host: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub remote_path: Option<String>,
    pub identity_file: Option<String>,
}

#[tauri::command]
pub fn get_remote_config() -> crate::remote::RemoteView {
    let cfg = crate::config::load().remote.unwrap_or_default();
    crate::remote::view(&cfg)
}

#[tauri::command]
pub fn set_remote_config(args: RemoteConfigArgs) -> Result<crate::remote::RemoteView, String> {
    let mut cfg = crate::config::load();
    let mut r = cfg.remote.unwrap_or_default();

    r.kind = args.kind;
    r.endpoint = args.endpoint.unwrap_or_default();
    r.bucket = args.bucket.unwrap_or_default();
    r.region = args.region.unwrap_or_default();
    r.access_key = args.access_key.unwrap_or_default();
    r.prefix = args.prefix.unwrap_or_default();
    r.host = args.host.unwrap_or_default();
    r.user = args.user.unwrap_or_default();
    r.port = args.port.unwrap_or(22);
    r.remote_path = args.remote_path.unwrap_or_default();
    r.identity_file = args.identity_file.unwrap_or_default();

    // only replace the stored secret when a new one was typed; an empty box
    // means "keep the existing credential"
    if let Some(secret) = args.secret_key.filter(|s| !s.is_empty()) {
        r.secret_key_sealed =
            crate::remote::seal_secret(&secret).map_err(|e| e.to_string())?;
    }

    cfg.remote = Some(r.clone());
    crate::config::save(&cfg).map_err(|e| e.to_string())?;
    Ok(crate::remote::view(&r))
}

#[tauri::command]
pub async fn test_remote_target() -> Result<String, String> {
    let cfg = crate::config::load().remote.unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || crate::remote::test(&cfg))
        .await
        .map_err(|e| format!("任务失败: {e}"))?
        .map(|_| "连接成功".to_string())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn push_to_remote(app: AppHandle) -> Result<String, String> {
    let cfg = crate::config::load().remote.unwrap_or_default();
    let repo_root = default_repo_root();
    let app_cb = app.clone();

    let res = tauri::async_runtime::spawn_blocking(move || {
        let progress = |done: u64, total: u64, key: &str| {
            let _ = app_cb.emit(
                "remote://progress",
                serde_json::json!({ "done": done, "total": total, "file": key }),
            );
        };
        crate::remote::push(&repo_root, &cfg, Some(&progress))
    })
    .await
    .map_err(|e| format!("同步任务失败: {e}"))?
    .map_err(|e| e.to_string())?;

    let mut cfg2 = crate::config::load();
    let mut r = cfg2.remote.unwrap_or_default();
    r.last_push = chrono::Local::now().to_rfc3339();
    r.last_error = String::new();
    cfg2.remote = Some(r);
    let _ = crate::config::save(&cfg2);

    Ok(format!("已同步 {} 个文件，共 {} 字节", res.0, res.1))
}

#[derive(Deserialize)]
pub struct PullRemoteArgs {
    pub dest: String,
}

/// Pull a complete repository from the remote target.
///
/// This is the disaster-recovery path: a new machine, an empty local disk, and
/// the only surviving copy is off-site.
#[tauri::command]
pub async fn pull_from_remote(args: PullRemoteArgs) -> Result<String, String> {
    let cfg = crate::config::load().remote.unwrap_or_default();
    let dest = PathBuf::from(&args.dest);

    let res = tauri::async_runtime::spawn_blocking(move || crate::remote::pull(&dest, &cfg))
        .await
        .map_err(|e| format!("下载任务失败: {e}"))?
        .map_err(|e| e.to_string())?;

    Ok(format!(
        "已下载 {} 个文件，共 {} 字节到 {}",
        res.0,
        res.1,
        args.dest
    ))
}

// ═══════════════ 仓库位置 ═══════════════

#[derive(Serialize)]
pub struct RepoConfig {
    pub path: String,
    pub default_path: String,
    pub same_volume_as_system: bool,
    pub encrypted: bool,
    pub chunk_count: u64,
    pub pack_count: u64,
    pub physical_bytes: u64,
    /// true when the policy task is registered with Task Scheduler
    pub autostart_installed: bool,
    /// the running binary's version, read from the build metadata
    pub version: String,
}

#[tauri::command]
pub fn get_repo_config() -> RepoConfig {
    let path = default_repo_root();
    let (chunk_count, pack_count, physical_bytes) = repo()
        .map(|r| (r.chunk_count(), r.pack_count(), r.physical_bytes()))
        .unwrap_or((0, 0, 0));
    RepoConfig {
        path: path.to_string_lossy().to_string(),
        default_path: crate::config::data_dir().join("repo").to_string_lossy().to_string(),
        same_volume_as_system: crate::config::repo_is_on_system_volume(),
        encrypted: true,
        chunk_count,
        pack_count,
        physical_bytes,
        autostart_installed: task_exists(),
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

/// Point the repository at another drive.
///
/// Existing data is **not** moved: the new location starts empty. Silently
/// copying gigabytes, or worse silently switching and orphaning the old
/// history, are both worse than telling the user what will happen.
#[tauri::command]
pub fn set_repo_path(path: String) -> Result<RepoConfig, String> {
    crate::config::set_repo_path(&path).map_err(|e| e.to_string())?;
    Ok(get_repo_config())
}

// ═══════════════ 无界面调度（任务计划） ═══════════════

const TASK_NAME: &str = "Chronos Auto Snapshot";

#[cfg(windows)]
fn task_exists() -> bool {
    crate::hidden_command("schtasks.exe")
        .args(["/Query", "/TN", TASK_NAME])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn task_exists() -> bool {
    false
}

/// Register a Task Scheduler job that runs `Chronos.exe --run-policies` at
/// log-on and then every 15 minutes.
///
/// The in-app ticker still runs while the window is open; this task covers
/// the case that actually matters — the app closed.
#[tauri::command]
pub fn install_autostart_task() -> Result<String, String> {
    #[cfg(not(windows))]
    return Err("仅支持 Windows".into());

    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let out = crate::hidden_command("schtasks.exe")
            .args([
                "/Create",
                "/F",
                "/TN",
                TASK_NAME,
                "/SC",
                "MINUTE",
                "/MO",
                "15",
                "/TR",
                &format!("\"{}\" --run-policies", exe.display()),
                "/RL",
                "HIGHEST",
            ])
            .output()
            .map_err(|e| format!("无法运行 schtasks: {e}"))?;

        if !out.status.success() {
            return Err(format!(
                "注册计划任务失败（需要管理员权限）: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Ok(format!("已注册计划任务「{TASK_NAME}」，每 15 分钟运行一次"))
    }
}

#[tauri::command]
pub fn uninstall_autostart_task() -> Result<String, String> {
    #[cfg(not(windows))]
    return Err("仅支持 Windows".into());

    #[cfg(windows)]
    {
        let out = crate::hidden_command("schtasks.exe")
            .args(["/Delete", "/F", "/TN", TASK_NAME])
            .output()
            .map_err(|e| format!("无法运行 schtasks: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).to_string());
        }
        Ok("已删除计划任务".into())
    }
}

#[tauri::command]
pub fn autostart_task_status() -> bool {
    task_exists()
}

// ═══════════════ 审计日志 ═══════════════

#[tauri::command]
pub fn audit_log() -> crate::audit::AuditSummary {
    crate::audit::summary()
}

/// Run a deep check over every snapshot (not just the newest) and log it.
#[tauri::command]
pub async fn audit_run_all() -> Result<crate::audit::AuditSummary, String> {
    let res = tauri::async_runtime::spawn_blocking(move || {
        let repo = repo()?;
        let snaps = repo.list_snapshots()?;
        let mut checked = 0u64;
        let mut bad = 0u64;
        let mut errors = Vec::new();
        for s in &snaps {
            match repo.verify_snapshot(&s.id) {
                Ok((c, b, e)) => {
                    checked += c;
                    bad += b;
                    errors.extend(e);
                }
                Err(e) => {
                    bad += 1;
                    errors.push(format!("{}: {e}", s.id));
                }
            }
        }
        crate::audit::record(&format!("all({})", snaps.len()), checked, bad);
        Ok::<_, anyhow::Error>((checked, bad, errors))
    })
    .await
    .map_err(|e| format!("巡检任务失败: {e}"))?
    .map_err(|e| e.to_string())?;

    let _ = res;
    Ok(crate::audit::summary())
}

// ═══════════════ 可启动 VHDX ═══════════════

#[derive(Deserialize)]
pub struct BuildVhdArgs {
    pub image_id: String,
    /// where to write the .vhdx
    pub out_path: String,
}

/// Build a bootable VHDX from a captured image.
///
/// This is the *safe* half of bare-metal restore: the output is a file, so a
/// failure deletes the file and leaves the machine untouched.
#[tauri::command]
pub async fn build_bootable_vhd(
    app: AppHandle,
    args: BuildVhdArgs,
) -> Result<crate::vhd::VhdBuildResult, String> {
    let store = image_store().map_err(|e| e.to_string())?;
    let out = PathBuf::from(&args.out_path);
    let repo_root = default_repo_root();

    let app_cb = app.clone();
    let progress = move |stage: &str, done: u64, total: u64| {
        let _ = app_cb.emit(
            "vhd://progress",
            serde_json::json!({ "stage": stage, "done": done, "total": total }),
        );
    };

    tauri::async_runtime::spawn_blocking(move || {
        let repo = CasRepo::open(&repo_root)?;
        crate::vhd::build_bootable_vhd(&repo, &store, &args.image_id, &out, Some(&progress))
    })
    .await
    .map_err(|e| format!("VHDX 任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

/// Whether VHDX is supported on this machine (admin + Windows 8+).
#[tauri::command]
pub fn vhd_supported() -> bool {
    crate::vhd::is_supported() && crate::vss::is_elevated()
}

// ═══════════════ 真实机器信息 ═══════════════

/// Everything the dashboard needs to describe *this* machine, not a mock.
///
/// Counts come from the lightweight index (`SnapshotMeta.volumes`), so this
/// no longer opens every manifest.
#[tauri::command]
pub fn get_machine_info() -> Result<crate::sysinfo::MachineInfo, String> {
    // This command answers "what disks does this machine have". It must never
    // wait on the repository: a repo that is mid-scan would otherwise leave
    // the dashboard blank. The snapshot counts come from the lightweight
    // index, which is a single small read, and fall back to empty if the
    // repository cannot be opened at all.
    let mut counts: Vec<(String, usize)> = Vec::new();
    let mut repo_bytes = 0u64;
    if let Ok(r) = repo() {
        if let Ok(snaps) = r.list_snapshots() {
            for s in &snaps {
                for v in &s.volumes {
                    match counts.iter_mut().find(|(l, _)| l.eq_ignore_ascii_case(v)) {
                        Some((_, n)) => *n += 1,
                        None => counts.push((v.clone(), 1)),
                    }
                }
            }
        }
        repo_bytes = r.physical_bytes();
    }

    Ok(crate::sysinfo::collect(&counts, repo_bytes))
}

/// Start the elevated helper, without restarting the UI.
///
/// This is what the "enable VSS" button calls. The helper raises UAC once and
/// stays resident; the window keeps running, keeps its state, and the next
/// snapshot simply goes through the helper.
#[tauri::command]
pub async fn enable_vss_helper() -> Result<String, String> {
    if crate::elevate::helper_available() {
        return Ok("提权助手已在运行".into());
    }

    // Everything that can block goes to the blocking pool.
    //
    // This used to be a plain `fn`, so Tauri ran it on the main thread: the
    // 300ms polling loop froze the whole UI (spinner never painted, buttons
    // dead) for as long as UAC took. `ShellExecuteW` itself also blocks until
    // the prompt is answered, so it belongs on the same pool.
    tauri::async_runtime::spawn_blocking(move || {
        eprintln!("[chronos] 正在请求 UAC…");
        crate::elevate::spawn_helper()?;
        eprintln!("[chronos] ShellExecute 已返回，等待助手管道…");

        // Wait for the pipe to listen. `wait_for_helper` probes with
        // WaitNamedPipeW, which does NOT open the pipe — the previous version
        // opened it on every poll, consuming the helper's single accept slot
        // and leaving it unable to serve the real request.
        if !crate::elevate::wait_for_helper(90_000) {
            eprintln!("[chronos] 助手未在 90 秒内就绪");
            anyhow::bail!("提权助手启动超时（UAC 被取消，或助手启动失败）");
        }
        eprintln!("[chronos] 助手管道已就绪");

        // Prove the connection works end to end, not just that the pipe
        // exists: a DACL mistake looks exactly like "waiting forever".
        match crate::elevate::ping(5_000) {
            Ok(_) => Ok::<_, anyhow::Error>("提权助手已启动，VSS 已可用".to_string()),
            Err(e) => {
                eprintln!("[chronos] 管道握手失败: {e}");
                anyhow::bail!("提权助手无响应: {e}")
            }
        }
    })
    .await
    .map_err(|e| format!("提权任务失败: {e}"))?
    .map_err(|e| e.to_string())
}

/// Ask the elevated helper to exit.
///
/// Called when the UI shuts down, so an elevated process never outlives the
/// window that started it. Also exposed as a button, because a stuck helper
/// holds `chronos.exe` open and the unelevated app cannot kill it directly.
/// Show (or restore) the main window from the tray menu.
#[tauri::command]
pub fn show_main_window(app: AppHandle) {
    crate::tray::show_main(&app);
}

/// Quit for real: tell the helper to stop, then exit the process.
///
/// This is the only path that ends Chronos. The window's close button hides
/// to the tray so the scheduler keeps running.
#[tauri::command]
pub fn quit_app(app: AppHandle) {
    crate::elevate::request_exit();
    app.exit(0);
}

/// Snapshot the system volume, for the tray's one-click action.
#[tauri::command]
pub async fn tray_quick_backup(app: AppHandle) -> Result<String, String> {
    let vol = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let root = format!("{vol}\\");
    let args = CreateSnapshotArgs {
        path: root.clone(),
        label: Some(format!("{vol} 托盘快照")),
        disable_vss: false,
    };
    let meta = create_snapshot(app, args).await?;
    Ok(format!("{} 个文件", meta.file_count))
}

#[tauri::command]
pub fn stop_vss_helper() -> bool {
    crate::elevate::request_exit();
    std::thread::sleep(std::time::Duration::from_millis(300));
    !crate::elevate::helper_available()
}

/// Whether the elevated helper is currently answering.
#[tauri::command]
pub fn helper_status() -> bool {
    crate::elevate::helper_available()
}

/// Restart the app elevated so VSS works without the user opening PowerShell.
#[tauri::command]
pub fn relaunch_elevated(app: AppHandle) -> Result<bool, String> {
    use windows::core::HSTRING;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let file = HSTRING::from(exe.as_os_str());
    let verb = HSTRING::from("runas");

    let result = unsafe { ShellExecuteW(None, &verb, &file, None, None, SW_SHOWNORMAL) };
    // ShellExecute returns a value > 32 on success
    let code = result.0 as usize;
    if code <= 32 {
        return Err(format!("提权被取消（ShellExecute code {code}）"));
    }
    let _ = app;
    Ok(true)
}

// ═══════════════ 设备自适应调参 ═══════════════

/// Probe the machine and show what the effective parameters are.
#[tauri::command]
pub fn get_tuning() -> crate::tuning::TuningView {
    let cfg = crate::config::load();
    let t = cfg.tuning.clone().unwrap_or_default();
    let hw = crate::tuning::detect_hardware();
    crate::tuning::view(&t, &hw)
}

/// Save a tuning choice (auto or manual) and apply it to the next scan.
#[tauri::command]
pub fn set_tuning(args: crate::tuning::TuningConfig) -> Result<crate::tuning::TuningView, String> {
    let mut cfg = crate::config::load();
    let t = crate::tuning::TuningConfig {
        mode: if args.mode == "manual" { "manual".into() } else { "auto".into() },
        zstd_level: args.zstd_level,
        threads: args.threads,
        pack_mib: args.pack_mib,
    };
    cfg.tuning = Some(t.clone());
    crate::config::save(&cfg).map_err(|e| e.to_string())?;
    let hw = crate::tuning::detect_hardware();
    let e = crate::tuning::effective(&t, &hw);
    crate::tuning::apply_effective(&e);
    Ok(crate::tuning::view(&t, &hw))
}

// ═══════════════ 密钥轮换 ═══════════════

/// Re-encrypt the repository under a fresh key.
///
/// Runs in a blocking thread: it copies and rewrites the whole store. The
/// original directory stays usable until the new copy has been verified.
#[tauri::command]
pub async fn rekey_repository(app: AppHandle) -> Result<String, String> {
    let root = crate::config::repo_root();
    let _ = app.emit(
        "rekey://progress",
        serde_json::json!({ "label": "正在重加密仓库…" }),
    );
    let r = tauri::async_runtime::spawn_blocking(move || crate::cas::rekey_repo(&root))
        .await
        .map_err(|e| format!("轮换任务失败: {e}"))?
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "已重加密 {} 个快照、{} 个 pack（{} MB）。请重启应用以使用新密钥。",
        r.snapshots,
        r.packs,
        r.bytes / (1 << 20)
    ))
}

// ═══════════════ 裸机恢复 ═══════════════

#[derive(serde::Deserialize)]
pub struct BareMetalArgs {
    pub image_id: String,
    pub disk_index: u32,
    /// "GPT" | "MBR"
    pub style: Option<String>,
    /// proceed even when the target is smaller than the image
    pub force: Option<bool>,
}

/// Write an image onto a physical disk and rebuild its partition table.
///
/// Refuses on the system disk, on a non-elevated process, and on a target that
/// is too small unless `force` is set — every refusal names its reason.
#[tauri::command]
pub async fn restore_bare_metal(app: AppHandle, args: BareMetalArgs) -> Result<String, String> {
    let style = args.style.unwrap_or_else(|| "GPT".into());
    let force = args.force.unwrap_or(false);
    let image_id = args.image_id.clone();
    let disk_index = args.disk_index;

    let r = tauri::async_runtime::spawn_blocking(move || {
        let repo = repo()?;
        crate::block::restore_bare_metal(
            repo,
            &image_id,
            disk_index,
            &style,
            force,
            Some(&|done, total| {
                let _ = app.emit(
                    "baremetal://progress",
                    serde_json::json!({ "done": done, "total": total }),
                );
            }),
        )
    })
    .await
    .map_err(|e| format!("裸机恢复任务失败: {e}"))?
    .map_err(|e| e.to_string())?;

    Ok(r.2)
}

/// Which physical disks are candidates for a bare-metal restore.
///
/// The disk holding the running system is excluded: overwriting it from inside
/// Windows would succeed and leave the machine unbootable.
#[tauri::command]
pub fn bare_metal_targets() -> Vec<serde_json::Value> {
    let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let sys_letter = sys.chars().next().unwrap_or('C');
    let mut out = Vec::new();
    for idx in 0..8u32 {
        let Some(size) = crate::block::device_size(&format!(r"\\.\PhysicalDrive{idx}")) else {
            break;
        };
        let system = crate::vhd::letter_belongs_to(sys_letter, &idx.to_string());
        out.push(serde_json::json!({
            "index": idx,
            "size_bytes": size,
            "holds_system": system,
            "selectable": !system,
        }));
    }
    out
}

// ═══════════════ 备份范围（include / exclude） ═══════════════

#[derive(serde::Serialize)]
pub struct ScopeView {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    /// include entries that do not exist right now, so the UI can flag them
    pub missing: Vec<String>,
}

#[tauri::command]
pub fn get_scope() -> ScopeView {
    let s = crate::config::load().scope.unwrap_or_default();
    let missing = s
        .include
        .iter()
        .filter(|p| !p.trim().is_empty() && !std::path::Path::new(p.trim()).exists())
        .cloned()
        .collect();
    ScopeView {
        include: s.include,
        exclude: s.exclude,
        missing,
    }
}

#[tauri::command]
pub fn set_scope(include: Vec<String>, exclude: Vec<String>) -> Result<ScopeView, String> {
    let mut cfg = crate::config::load();
    cfg.scope = Some(crate::config::Scope {
        include: include.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        exclude: exclude.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
    });
    crate::config::save(&cfg).map_err(|e| e.to_string())?;
    Ok(get_scope())
}
