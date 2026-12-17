/// Run a console program without flashing a window.
///
/// `std::process::Command` on Windows gives the child a console. For a GUI
/// app that means a black rectangle blinks on every call — which is what
/// happened every time the user visited the schedule page, since it probes
/// `schtasks.exe` for its status.
pub fn hidden_command(program: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

mod audit;
mod block;
mod cas;
mod commands;
mod config;
mod crypto;
mod diff;
mod elevate;
mod image;
mod packs;
mod remote;
mod scheduler;
mod sysinfo;
mod tray;
mod tuning;
mod usn;
mod vhd;
mod vss;

use commands::AppState;

/// Elevated helper entry point for `Chronos.exe --helper`.
pub fn run_helper_process(parent_pid: u32) -> anyhow::Result<()> {
    elevate::run_helper(parent_pid)
}

/// Headless entry point for `Chronos.exe --run-policies`.
pub fn run_due_policies_headless() -> anyhow::Result<usize> {
    scheduler::run_due_policies()
}

/// Repository root, for the status binary.
pub fn repo_root_for_cli() -> std::path::PathBuf {
    config::repo_root()
}

/// Whether the repository shares the system volume, for the status binary.
pub fn repo_on_system_volume_for_cli() -> bool {
    config::repo_is_on_system_volume()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        // Auto-update: check the release endpoint, download, verify the
        // signature and install in place, so a user never has to fetch a
        // new installer by hand.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .manage(AppState::default())
        .setup(|app| {
            // Manifests used to live outside the repository; move them in so
            // they always point at chunks in the same store.
            let moved = block::migrate_legacy_manifests();
            if moved > 0 {
                eprintln!("[chronos] moved {moved} block-image manifest(s) into the repo");
            }

            // Window geometry and visibility are applied in `RunEvent::Ready`
            // below, not here: a frameless window ignores the configured
            // size, and any `set_size`/`show` issued during setup is
            // overwritten when tao applies the window's attributes. See the
            // long comment on the Ready arm.

            // Tray icon: closing the window only hides it, so the scheduler
            // keeps running. Exiting is a deliberate action from the tray.
            if let Err(e) = crate::tray::init(&app.handle().clone()) {
                eprintln!("[chronos] 托盘初始化失败: {e}");
            }

            // Start the background scheduler: it ticks every 30 s and fires
            // any policy whose interval has elapsed.
            use tauri::{Emitter, Manager};
            let handle = app.handle().clone();
            let state = app.state::<AppState>();

            let on_run = {
                let h = handle.clone();
                std::sync::Arc::new(move |policy: &crate::scheduler::Policy, snap: &crate::cas::SnapshotMeta| {
                    let _ = h.emit("scheduler://ran", serde_json::json!({
                        "policy": policy.name,
                        "snapshot": snap.id,
                        "files": snap.file_count,
                    }));
                })
            };
            let on_error = {
                let h = handle.clone();
                std::sync::Arc::new(move |policy: &crate::scheduler::Policy, msg: String| {
                    let _ = h.emit("scheduler://error", serde_json::json!({
                        "policy": policy.name,
                        "error": msg,
                    }));
                })
            };

            let sched = crate::scheduler::Scheduler::start(on_run, on_error);
            *state.scheduler.lock().unwrap() = Some(sched);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_dashboard,
            commands::list_snapshots,
            commands::create_snapshot,
            commands::cancel_snapshot,
            commands::delete_snapshot,
            commands::create_block_image,
            commands::list_block_images,
            commands::verify_block_image,
            commands::restore_block_image,
            commands::delete_block_image,
            commands::get_remote_config,
            commands::set_remote_config,
            commands::test_remote_target,
            commands::push_to_remote,
            commands::pull_from_remote,
            commands::get_repo_config,
            commands::set_repo_path,
            commands::install_autostart_task,
            commands::uninstall_autostart_task,
            commands::autostart_task_status,
            commands::verify_snapshot,
            commands::restore_file,
            commands::list_snapshot_files,
            commands::open_repo_folder,
            commands::seed_demo,
            commands::get_elevation,
            commands::relaunch_elevated,
            commands::enable_vss_helper,
            commands::helper_status,
            commands::stop_vss_helper,
            commands::show_main_window,
            commands::quit_app,
            commands::tray_quick_backup,
            commands::get_machine_info,
            commands::vhd_supported,
            commands::build_bootable_vhd,
            commands::run_gc,
            commands::gc_status,
            commands::audit_log,
            commands::audit_run_all,
            commands::scheduler_history,
            commands::run_policy_now,
            commands::delete_policy,
            commands::save_policy,
            commands::get_policies,
            commands::diff_snapshots,
            commands::restore_image,
            commands::delete_image,
            commands::verify_image,
            commands::create_system_image,
            commands::list_images,
            commands::get_tuning,
            commands::set_tuning,
            commands::rekey_repository,
            commands::restore_bare_metal,
            commands::bare_metal_targets,
            commands::get_scope,
            commands::set_scope,
            commands::get_scope,
            commands::set_scope,
        ])
        .on_window_event(|window, event| {
            // The close button hides to the tray instead of exiting: the
            // scheduler must keep running. Only the tray menu's "quit"
            // actually ends the process.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if window.label() == "main" {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }

            // The tray menu is a popup: it must vanish as soon as it loses
            // focus, which is what "click somewhere else" means for a window
            // that only covers its own rectangle. A document mousedown
            // listener inside it never fires for clicks outside the window.
            if let tauri::WindowEvent::Focused(false) = event {
                if window.label() == "tray-menu" {
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Chronos")
        .run(|app, event| {
            // Fixing the window geometry has to happen *after* the event loop
            // is running. Calls made inside `setup` are overwritten when tao
            // applies the window's configured attributes, which is why a
            // frameless window stayed at its 158x26 default, off-screen at
            // (-21333, -21333), with the UI rendered inside it and invisible.
            //
            // `Ready` fires once the loop is live, so a resize here sticks.
            // The helper runs elevated; if it outlives us, the unelevated app
            // cannot kill it and it keeps chronos.exe locked. A Vue unmount
            // hook is not reliable here — the webview is torn down before the
            // process exits — so tell it from the one place that always runs.
            if let tauri::RunEvent::Exit = event {
                crate::elevate::request_exit();
            }

            if let tauri::RunEvent::Ready = event {
                #[cfg(windows)]
                {
                    use tauri::Manager;

                    // Why this is here and not in `setup`:
                    //
                    //  * a frameless window does not pick up the configured
                    //    width/height — it starts at 158x26;
                    //  * `set_size` during setup is overwritten by tao when
                    //    it applies the window's attributes;
                    //  * `show()` during setup can leave the HWND behind the
                    //    desktop, so the app looks like it never opened.
                    //
                    // `Ready` fires once the loop is live, so a resize and a
                    // show here stick. The window is created with
                    // `visible: false` so the user never sees the 158x26
                    // flash.
                    let app = app.clone();
                    std::thread::spawn(move || {
                        // give tao one tick to finish creating the HWND
                        std::thread::sleep(std::time::Duration::from_millis(120));
                        let inner = app.clone();
                        let _ = app.run_on_main_thread(move || {
                            let Some(win) = inner.get_webview_window("main") else { return };

                            // Size to the screen, never past it.
                            //
                            // The previous version forced a 1180 logical
                            // minimum so the three cards fit side by side.
                            // On a 1280x720 display at 150% scaling that is
                            // only ~853 logical px of room, so the window
                            // came out 1555 px wide — wider than the screen,
                            // with the right-hand card cut off. The layout
                            // wraps instead, which is the correct answer.
                            let (mut w, mut h) = (1180.0_f64, 738.0_f64);
                            if let Ok(Some(monitor)) = win.current_monitor() {
                                let mscale = monitor.scale_factor();
                                let msize = monitor.size();
                                // `size()` is already in *physical* pixels;
                                // converting to logical needs a divide, and
                                // `set_size` takes logical — so this is the
                                // one place the divide belongs. Without it the
                                // window came out 1884 px wide on a 1280 px
                                // screen.
                                let avail_w = (msize.width as f64 / mscale) - 16.0;
                                let avail_h = (msize.height as f64 / mscale) - 56.0;
                                w = avail_w.max(800.0).min(1440.0);
                                h = (w / 1.6).min(avail_h).max(520.0);
                            }

                            // Order matters: show *first*, then resize.
                            //
                            // A frameless window created with `visible: false`
                            // reports whatever size it is given, but tao
                            // re-applies the configured attributes when the
                            // HWND is first shown — a `set_size` issued before
                            // `show()` is silently discarded and the window
                            // stays at its 158x26 default. Showing first, then
                            // sizing, then centring is the sequence that
                            // sticks.
                            let _ = win.show();
                            if let Err(e) = win.set_size(tauri::LogicalSize::new(w, h)) {
                                eprintln!("[chronos] set_size failed: {e}");
                            }
                            let _ = win.center();
                            let _ = win.set_focus();

                            // Report the size the *HWND* actually has.
                            //
                            // `win.inner_size()` is not trustworthy here: it
                            // reports the size Tauri believes it set (1264
                            // logical → 1896 px), while the real window can
                            // still be at tao's 158x26 default. Reading the
                            // rectangle straight from the OS is the only way
                            // this log can tell the truth.
                            let hwnd_size = {
                                #[cfg(windows)]
                                {
                                    use windows::Win32::Foundation::HWND;
                                    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
                                    let mut r = windows::Win32::Foundation::RECT::default();
                                    win.hwnd()
                                        .ok()
                                        .and_then(|h| {
                                            let ok = unsafe {
                                                GetWindowRect(HWND(h.0 as _), &mut r)
                                            };
                                            ok.ok().map(|_| (r.right - r.left, r.bottom - r.top))
                                        })
                                        .unwrap_or((0, 0))
                                }
                                #[cfg(not(windows))]
                                {
                                    (0, 0)
                                }
                            };
                            let scale = win.scale_factor().unwrap_or(1.0);
                            let shown = format!(
                                "[chronos] Ready: requested {:.0}x{:.0} logical, hwnd {}x{} px (scale {:.2})",
                                w, h, hwnd_size.0, hwnd_size.1, scale
                            );
                            eprintln!("{shown}");
                            let _ = std::fs::write(
                                crate::config::data_dir().join("startup.log"),
                                &shown,
                            );

                            // Re-apply once more after the loop has settled.
                            //
                            // tao applies the window's configured attributes
                            // on the first paint, which can land *after* the
                            // `set_size` above and snap the window back to its
                            // 158x26 default. A single delayed re-apply on the
                            // main thread wins that race; it is a no-op when
                            // the first resize already stuck.
                            let app2 = inner.clone();
                            let app3 = app2.clone();
                            std::thread::spawn(move || {
                                std::thread::sleep(std::time::Duration::from_millis(400));
                                let _ = app2.run_on_main_thread(move || {
                                    if let Some(win) = app3.get_webview_window("main") {
                                        let _ = win.set_size(tauri::LogicalSize::new(w, h));
                                        let _ = win.center();
                                        let _ = win.show();
                                        let _ = win.set_focus();
                                    }
                                });
                            });

                            // Device tuning runs *after* the window is on
                            // screen: it measures this CPU with a short zstd
                            // benchmark, and doing that before the event loop
                            // starts left the window stuck at its 158x26
                            // frameless default. The defaults (zstd 1, 8 MiB
                            // pack) are safe for the seconds it takes, and
                            // the scan reads them through atomics.
                            std::thread::spawn(|| crate::tuning::apply_saved());
                        });
                    });
                }
            }
        });
}

/// Where a diagnostic binary writes its report.
///
/// Derived from the crate location instead of a hard-coded `E:\Chronos\...`
/// path, so the probes work in any checkout. Falls back to the temp directory
/// when the source tree is not available at runtime.
pub mod diag {
    use std::path::PathBuf;

    pub fn path(name: &str) -> PathBuf {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
        let _ = std::fs::create_dir_all(&base);
        base.join(name)
    }
}

/// Re-exported for the diagnostic binary.
pub mod vss_probe {
    pub use crate::vss::{create_shadow_copy, is_elevated, ShadowCopy};
}

/// Re-exported for the diagnostic binaries.
pub mod cas_probe {
    use std::path::Path;
    pub use crate::cas::{CasRepo, PathMode, Snapshot};

    pub fn open(root: &Path) -> anyhow::Result<CasRepo> {
        CasRepo::open(root)
    }
    pub fn ingest_with(
        repo: &CasRepo, root: &Path, label: &str,
        cb: &(dyn Fn(u64, u64, &str) + Sync),
    ) -> anyhow::Result<Snapshot> {
        crate::cas::ingest_tree_with(repo, root, &PathMode::Direct, label, Some(cb))
    }
    pub fn ingest_direct(
        repo: &CasRepo, root: &Path, label: &str,
    ) -> anyhow::Result<Snapshot> {
        crate::cas::ingest_tree(repo, root, label)
    }

    /// Read one chunk by digest — used by the encryption regression.
    pub fn get_chunk_for_test(repo: &CasRepo, hash: &str) -> anyhow::Result<Vec<u8>> {
        repo.get_chunk_for_test(hash)
    }

    /// Map a path found under a shadow device back to its real location.
    pub fn map_shadow_path(shadow: &Path, original: &Path, found: &Path) -> String {
        PathMode::ViaShadow { shadow, original }.to_manifest(found)
    }

    pub fn ingest_shadow(
        repo: &CasRepo, read_root: &Path, shadow: &Path, original: &Path, label: &str,
    ) -> anyhow::Result<Snapshot> {
        crate::cas::ingest_tree_with(
            repo, read_root,
            &PathMode::ViaShadow { shadow, original },
            label, None,
        )
    }

    /// Ingest with an incremental file index, for the rewrite regression.
    pub fn ingest_with_prev(
        repo: &CasRepo, root: &Path, label: &str, prev: &crate::cas::FileIndex,
    ) -> anyhow::Result<Snapshot> {
        crate::cas::ingest_tree_full(
            repo, root, &PathMode::Direct, label, "", Some(prev), None,
        )
    }
}

pub mod diff_probe {
    pub use crate::diff::{diff_snapshots, ChangeKind, SnapshotDiff};
    pub fn diff(
        repo: &crate::cas::CasRepo, then_id: &str, now_id: &str, limit: usize,
    ) -> anyhow::Result<SnapshotDiff> {
        diff_snapshots(repo, then_id, now_id, limit)
    }
}

pub mod scheduler_probe {
    pub fn policy(interval: u32, last: &str) -> crate::scheduler::Policy {
        crate::scheduler::Policy {
            id: "probe".into(), name: "policy".into(), path: "C:\\".into(),
            interval_minutes: interval, disable_vss: false, enabled: true,
            keep: 2, last_run: last.into(), next_run: String::new(),
        }
    }
    pub fn due(p: &crate::scheduler::Policy) -> bool {
        crate::scheduler::is_due(p)
    }
    pub fn retention(
        repo: &crate::cas::CasRepo, name: &str, keep: usize,
    ) -> anyhow::Result<usize> {
        crate::scheduler::apply_retention(repo, name, keep)
    }
}

pub mod image_probe {
    use std::path::Path;
    pub use crate::image::{ImageManifest, ImageStore};
    pub fn open_store(root: &Path) -> anyhow::Result<ImageStore> {
        ImageStore::open(root)
    }
    pub fn create(
        store: &ImageStore, repo: &crate::cas::CasRepo, label: &str, disk: u32,
        progress: Option<&dyn Fn(&str, u64, u64)>,
    ) -> anyhow::Result<ImageManifest> {
        crate::image::create_image(store, repo, label, disk, progress)
    }
    pub fn verify(
        store: &ImageStore, repo: &crate::cas::CasRepo, id: &str,
    ) -> anyhow::Result<(bool, Vec<String>)> {
        crate::image::verify_image(store, repo, id)
    }
    pub use crate::image::{probe_disk, PartitionInfo};
}

pub mod vhd_probe {
    pub use crate::vhd::{
        apply_files, attach, build_bootable_vhd, create, detach, is_supported,
        mount_volume, partition_gpt, plan_layout, release_letters, repair_boot, PartSpec,
        SectorRange, VhdKind,
    };
}

/// Sector-level imaging, for the block-image regression.
pub mod block_probe {
    pub use crate::block::{capture, load, restore, verify, BlockImage};
}

pub mod sysinfo_probe {
    pub use crate::sysinfo::*;
    pub fn machine(
        counts: &[(String, usize)], repo_bytes: u64,
    ) -> anyhow::Result<MachineInfo> {
        Ok(crate::sysinfo::collect(counts, repo_bytes))
    }
}
