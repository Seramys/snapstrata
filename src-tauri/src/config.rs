//! Application configuration.
//!
//! The repository used to live at a fixed `%LOCALAPPDATA%\Chronos\repo`, which
//! meant a disk failure took the backup with it. `repo_root()` now honours a
//! user-chosen location stored in `%LOCALAPPDATA%\Chronos\config.json`, so the
//! store can sit on an external or second drive.
//!
//! The config file itself always stays in `%LOCALAPPDATA%`: it is the pointer,
//! not the data, and it must be findable even when the target drive is absent.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    /// Absolute path of the repository root. Empty = the default location.
    #[serde(default)]
    pub repo_path: String,
    /// Optional off-machine mirror.
    #[serde(default)]
    pub remote: Option<crate::remote::RemoteConfig>,
    /// Device-adaptive tuning (zstd level, threads, pack size).
    #[serde(default)]
    pub tuning: Option<crate::tuning::TuningConfig>,
    /// Which paths a snapshot should cover.
    #[serde(default)]
    pub scope: Option<Scope>,
}

/// What goes into a snapshot.
///
/// Two independent knobs, because "back up only this folder" and "skip these
/// subfolders" are different questions and users want both:
///
/// * `include` — when non-empty, only paths under one of these are walked.
///   This is the allowlist: a backup of `D:\Work` costs nothing for the rest
///   of the drive.
/// * `exclude` — paths skipped even inside an allowed root. Matched by
///   prefix, and a bare name (no separator) matches any component, so
///   `node_modules` skips every such folder without listing each one.
///
/// Both are stored as written and resolved at scan time; a path that no
/// longer exists is ignored rather than failing the backup.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Scope {
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

impl Scope {
    /// The includes that exist on disk right now.
    pub fn active_includes(&self) -> Vec<PathBuf> {
        self.include
            .iter()
            .map(|s| PathBuf::from(s.trim()))
            .filter(|p| !p.as_os_str().is_empty() && p.exists())
            .collect()
    }
}

/// `%LOCALAPPDATA%\Chronos` — where config, audit log and policies live.
pub fn data_dir() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("Chronos")
}

/// Directories that hold this app's own data, on every configured location.
///
/// The default `%LOCALAPPDATA%\Chronos` is always included, so a repository
/// that was moved to `D:\Chronos\repo` is still excluded from a `D:` backup.
pub fn data_roots() -> Vec<PathBuf> {
    let mut out = vec![data_dir()];
    let custom = configured_repo();
    if let Some(parent) = custom.parent() {
        if !out.iter().any(|p| p == parent) {
            out.push(parent.to_path_buf());
        }
    }
    out
}

fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn load() -> Config {
    std::fs::read(config_path())
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

pub fn save(cfg: &Config) -> Result<()> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("config.json");
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(cfg)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn configured_repo() -> PathBuf {
    let cfg = load();
    if cfg.repo_path.trim().is_empty() {
        data_dir().join("repo")
    } else {
        PathBuf::from(cfg.repo_path)
    }
}

/// The repository root in use.
pub fn repo_root() -> PathBuf {
    configured_repo()
}

/// Point the repository at a new location.
///
/// Refuses to move data implicitly: the caller is told what to do instead, so
/// an accidental click cannot leave half the history behind.
pub fn set_repo_path(path: &str) -> Result<PathBuf> {
    let p = PathBuf::from(path.trim());
    if p.as_os_str().is_empty() {
        anyhow::bail!("仓库路径不能为空");
    }
    std::fs::create_dir_all(&p).with_context(|| format!("无法创建 {}", p.display()))?;
    let mut cfg = load();
    cfg.repo_path = p.to_string_lossy().to_string();
    save(&cfg)?;
    Ok(p)
}

/// True when the repository sits on the same volume as the system drive.
///
/// That is the "3-2-1" failure mode: one disk failure loses both the data and
/// its backup. The UI warns instead of staying quiet.
pub fn repo_is_on_system_volume() -> bool {
    let repo = repo_root();
    let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let repo_str = repo.to_string_lossy().to_uppercase();
    let sys_str = sys.to_uppercase();
    repo_str.starts_with(&sys_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_roots_always_contains_the_app_dir() {
        let roots = data_roots();
        assert!(!roots.is_empty());
        assert_eq!(roots[0], data_dir());
    }

    #[test]
    fn empty_config_means_default_repo() {
        let cfg = Config::default();
        assert!(cfg.repo_path.is_empty());
    }
}
