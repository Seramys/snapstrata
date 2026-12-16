//! Background snapshot scheduler.
//!
//! Runs a single ticker thread that wakes every 30 s and decides whether any
//! policy is due. Policies live in `%LOCALAPPDATA%\Chronos\policies.json` so
//! they survive restarts and can be edited by the UI.
//!
//! Two corrections over the first implementation:
//!
//! * a scheduled run goes through the **same VSS-aware path** as a manual
//!   snapshot — an automated backup that skips every locked file is the one
//!   guarantee a backup tool cannot break;
//! * the ticker opens its **own repository handle** instead of holding the
//!   app-wide mutex for the whole scan, which used to freeze the UI.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::cas::{self, CasRepo, PathMode, Snapshot, SnapshotMeta};

/// One schedule rule.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Policy {
    pub id: String,
    pub name: String,
    /// directory to snapshot
    pub path: String,
    /// minutes between runs; 0 disables the policy
    pub interval_minutes: u32,
    /// skip VSS even when elevated
    #[serde(default)]
    pub disable_vss: bool,
    pub enabled: bool,
    /// retention: keep at most N most-recent snapshots for this policy
    pub keep: usize,
    /// last run, RFC3339; empty = never
    #[serde(default)]
    pub last_run: String,
    /// next planned run, RFC3339 (derived, for display)
    #[serde(default)]
    pub next_run: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PolicyFile {
    pub policies: Vec<Policy>,
}

pub fn policy_path() -> PathBuf {
    crate::config::data_dir().join("policies.json")
}

pub fn load_policies() -> PolicyFile {
    std::fs::read(policy_path())
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

pub fn save_policies(file: &PolicyFile) -> Result<()> {
    let p = policy_path();
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(p, serde_json::to_vec_pretty(file)?)?;
    Ok(())
}

fn now_rfc3339() -> String {
    chrono::Local::now().to_rfc3339()
}

fn minutes_since(ts: &str) -> Option<i64> {
    let t = chrono::DateTime::parse_from_rfc3339(ts).ok()?;
    let now = chrono::Local::now();
    Some((now - t.with_timezone(&chrono::Local)).num_minutes())
}

/// Is this policy due right now?
pub fn is_due(p: &Policy) -> bool {
    if !p.enabled || p.interval_minutes == 0 {
        return false;
    }
    match minutes_since(&p.last_run) {
        None => true, // never run
        Some(m) => m >= p.interval_minutes as i64,
    }
}

/// Compute the next run time for display.
pub fn next_run_of(p: &Policy) -> String {
    if !p.enabled || p.interval_minutes == 0 {
        return String::new();
    }
    let base = chrono::DateTime::parse_from_rfc3339(&p.last_run)
        .map(|t| t.with_timezone(&chrono::Local))
        .unwrap_or_else(|_| chrono::Local::now());
    (base + chrono::Duration::minutes(p.interval_minutes as i64)).to_rfc3339()
}

/// Drop the oldest snapshots belonging to `policy_name` beyond `keep`.
pub fn apply_retention(repo: &CasRepo, policy_name: &str, keep: usize) -> Result<usize> {
    let mut mine: Vec<SnapshotMeta> = repo
        .list_snapshots()?
        .into_iter()
        .filter(|s| s.policy == policy_name)
        .collect();
    // list_snapshots is newest-first already
    if mine.len() <= keep {
        return Ok(0);
    }
    let doomed = mine.split_off(keep);
    let mut removed = 0;
    for s in doomed {
        if repo.delete_snapshot(&s.id).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

fn repo_root() -> PathBuf {
    crate::config::repo_root()
}

/// The newest snapshot for this policy, used to reuse unchanged files.
fn previous_index(repo: &CasRepo, policy: &Policy) -> Option<crate::cas::FileIndex> {
    let snaps = repo.list_snapshots().ok()?;
    let newest = snaps
        .into_iter()
        .find(|s| s.policy == policy.name && s.source_root.eq_ignore_ascii_case(&policy.path))?;
    repo.file_index(&newest.id).ok()
}

/// Take one snapshot for `policy`, through VSS when available.
///
/// Shared by the ticker and by the UI's "立即执行" button so both paths behave
/// identically.
pub fn run_policy(policy: &Policy, progress: Option<&dyn Fn(&str)>) -> Result<Snapshot> {
    let repo = CasRepo::open(repo_root())?;
    let root = PathBuf::from(&policy.path);
    let label = format!(
        "{} · {}",
        policy.name,
        chrono::Local::now().format("%m-%d %H:%M")
    );

    let mut shadow = None;
    if !policy.disable_vss && crate::vss::is_elevated() {
        if let Some(vol) = drive_root(&policy.path) {
            if let Some(cb) = progress {
                cb("正在建立 VSS 卷影…");
            }
            shadow = crate::vss::create_shadow_copy(&vol).ok();
        }
    }

    let prev = previous_index(&repo, policy);

    let snap = match &shadow {
        Some(sc) => {
            let read_root = sc.map_path(&policy.path);
            if read_root.exists() {
                let mode = PathMode::ViaShadow {
                    shadow: sc.device_path(),
                    original: &root,
                };
                cas::ingest_tree_full(
                    &repo,
                    &read_root,
                    &mode,
                    &label,
                    &policy.name,
                    prev.as_ref(),
                    None,
                )?
            } else {
                cas::ingest_tree_full(
                    &repo,
                    &root,
                    &PathMode::Direct,
                    &label,
                    &policy.name,
                    prev.as_ref(),
                    None,
                )?
            }
        }
        None => cas::ingest_tree_full(
            &repo,
            &root,
            &PathMode::Direct,
            &label,
            &policy.name,
            prev.as_ref(),
            None,
        )?,
    };

    let _ = apply_retention(&repo, &policy.name, policy.keep);
    Ok(snap)
}

fn drive_root(path: &str) -> Option<String> {
    let b = path.as_bytes();
    if b.len() >= 2 && b[1] == b':' {
        Some(format!("{}:\\", &path[..1]))
    } else {
        None
    }
}

/// Run every due policy once, then return.
///
/// This is the entry point for `Chronos.exe --run-policies`, which Windows
/// Task Scheduler calls when the app is not running. The in-app ticker only
/// works while the window is open; a backup tool that stops protecting the
/// machine at log-off is not a backup tool.
pub fn run_due_policies() -> Result<usize> {
    let mut file = load_policies();
    let mut ran = 0usize;

    for policy in file.policies.iter_mut() {
        if !is_due(policy) {
            continue;
        }
        let root = PathBuf::from(&policy.path);
        if !root.exists() {
            eprintln!("[scheduler] 路径不存在: {}", policy.path);
            policy.last_run = now_rfc3339();
            continue;
        }
        match run_policy(policy, None) {
            Ok(snap) => {
                eprintln!(
                    "[scheduler] {} → {} 个文件, 新增 {} 字节, 跳过 {}",
                    policy.name, snap.file_count, snap.incremental_bytes, snap.skipped
                );
                ran += 1;
            }
            Err(e) => eprintln!("[scheduler] {} 失败: {e}", policy.name),
        }
        policy.last_run = now_rfc3339();
        policy.next_run = next_run_of(policy);
    }

    save_policies(&file)?;
    Ok(ran)
}

/// The ticker. Spawn once at startup; it holds a shared flag so the app can
/// stop it on exit.
pub struct Scheduler {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Scheduler {
    pub fn start(
        on_run: Arc<dyn Fn(&Policy, &SnapshotMeta) + Send + Sync>,
        on_error: Arc<dyn Fn(&Policy, String) + Send + Sync>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();

        let handle = std::thread::Builder::new()
            .name("chronos-scheduler".into())
            .spawn(move || {
                // wake every 30 s; policies are minute-granular
                while !stop_thread.load(Ordering::Relaxed) {
                    for _ in 0..60 {
                        if stop_thread.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }

                    let mut file = load_policies();
                    let mut changed = false;

                    for policy in file.policies.iter_mut() {
                        if !is_due(policy) {
                            continue;
                        }
                        let root = PathBuf::from(&policy.path);
                        if !root.exists() {
                            on_error(policy, format!("路径不存在: {}", policy.path));
                            policy.last_run = now_rfc3339();
                            changed = true;
                            continue;
                        }

                        match run_policy(policy, None) {
                            Ok(snap) => {
                                on_run(policy, &SnapshotMeta::from_snapshot(&snap));
                            }
                            Err(e) => on_error(policy, e.to_string()),
                        }

                        policy.last_run = now_rfc3339();
                        policy.next_run = next_run_of(policy);
                        changed = true;
                    }

                    if changed {
                        let _ = save_policies(&file);
                    }
                }
            })
            .expect("spawn scheduler thread");

        Self {
            stop,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(interval: u32, last: &str) -> Policy {
        Policy {
            id: "t".into(),
            name: "test".into(),
            path: "C:\\".into(),
            interval_minutes: interval,
            disable_vss: false,
            enabled: true,
            keep: 3,
            last_run: last.into(),
            next_run: String::new(),
        }
    }

    #[test]
    fn due_when_never_run() {
        assert!(is_due(&policy(15, "")));
    }

    #[test]
    fn not_due_before_interval() {
        let recent = chrono::Local::now().to_rfc3339();
        assert!(!is_due(&policy(60, &recent)));
    }

    #[test]
    fn due_after_interval() {
        let old = (chrono::Local::now() - chrono::Duration::minutes(90)).to_rfc3339();
        assert!(is_due(&policy(60, &old)));
    }

    #[test]
    fn disabled_is_never_due() {
        let mut p = policy(1, "");
        p.enabled = false;
        assert!(!is_due(&p));
    }
}
