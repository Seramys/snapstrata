//! Snapshot diffing for the "双面镜" (mirror) view.
//!
//! Compares two snapshots and classifies every path as added / modified /
//! deleted / unchanged. Because files are content-addressed, "modified" is a
//! cheap hash comparison rather than a byte-by-byte read.

use std::collections::HashMap;

use serde::Serialize;

use crate::cas::CasRepo;

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Unchanged,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileChange {
    pub path: String,
    pub kind: ChangeKind,
    /// size on the "now" side; 0 for deletions
    pub size_now: u64,
    /// size on the "then" side; 0 for additions
    pub size_then: u64,
    /// signed delta in bytes (now - then)
    pub delta: i64,
    pub mtime_now: i64,
    pub mtime_then: i64,
    pub chunks: usize,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DiffSummary {
    pub added: usize,
    pub modified: usize,
    pub deleted: usize,
    pub unchanged: usize,
    pub added_bytes: u64,
    pub modified_bytes: u64,
    pub deleted_bytes: u64,
    /// net change in logical size
    pub net_bytes: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SnapshotDiff {
    pub from_id: String,
    pub to_id: String,
    pub summary: DiffSummary,
    pub files: Vec<FileChange>,
    /// "then" side view: path -> size, for the mirror's right pane
    pub then_entries: Vec<ThenEntry>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ThenEntry {
    pub path: String,
    pub size: u64,
    /// whether this path also exists on the "now" side
    pub exists_now: bool,
    pub kind: ChangeKind,
}

/// Diff `then_id` → `now_id`.
///
/// Both manifests are streamed, never fully materialised: a snapshot of a
/// 1M-file volume used to cost two multi-hundred-megabyte JSON parses per
/// comparison. Only a compact `path → (hash, size, mtime)` map is held.
///
/// `limit` caps the number of detailed rows returned (the summary always
/// covers every file), so a 1M-file volume doesn't flood the IPC channel.
pub fn diff_snapshots(
    repo: &CasRepo,
    then_id: &str,
    now_id: &str,
    limit: usize,
) -> anyhow::Result<SnapshotDiff> {
    let mut then_idx: HashMap<String, (String, u64, i64)> = HashMap::new();
    repo.for_each_file(then_id, |f| {
        then_idx.insert(f.path, (f.file_hash, f.size, f.mtime));
        true
    })?;

    let mut now_idx: HashMap<String, u64> = HashMap::new();
    let mut summary = DiffSummary::default();
    let mut files: Vec<FileChange> = Vec::new();

    // walk the "now" side: added / modified / unchanged
    repo.for_each_file(now_id, |f| {
        let (kind, size_then, mtime_then) = match then_idx.get(&f.path) {
            Some((hash_then, size_then, mtime_then)) => {
                if *hash_then == f.file_hash {
                    (ChangeKind::Unchanged, *size_then, *mtime_then)
                } else {
                    (ChangeKind::Modified, *size_then, *mtime_then)
                }
            }
            None => (ChangeKind::Added, 0, 0),
        };

        match kind {
            ChangeKind::Added => {
                summary.added += 1;
                summary.added_bytes += f.size;
            }
            ChangeKind::Modified => {
                summary.modified += 1;
                summary.modified_bytes += f.size;
            }
            ChangeKind::Unchanged => summary.unchanged += 1,
            _ => {}
        }

        if files.len() < limit {
            files.push(FileChange {
                path: f.path.clone(),
                kind,
                size_now: f.size,
                size_then,
                delta: f.size as i64 - size_then as i64,
                mtime_now: f.mtime,
                mtime_then,
                chunks: f.chunks.len(),
            });
        }
        now_idx.insert(f.path, f.size);
        true
    })?;

    // walk the "then" side for deletions, and build the right-pane view
    let mut then_entries: Vec<ThenEntry> = Vec::new();
    for (path, (_, size, _mtime)) in &then_idx {
        let exists_now = now_idx.contains_key(path);
        if !exists_now {
            summary.deleted += 1;
            summary.deleted_bytes += size;
            if files.len() < limit {
                files.push(FileChange {
                    path: path.clone(),
                    kind: ChangeKind::Deleted,
                    size_now: 0,
                    size_then: *size,
                    delta: -(*size as i64),
                    mtime_now: 0,
                    mtime_then: 0,
                    chunks: 0,
                });
            }
        }
        then_entries.push(ThenEntry {
            path: path.clone(),
            size: *size,
            exists_now,
            kind: if exists_now {
                ChangeKind::Unchanged
            } else {
                ChangeKind::Deleted
            },
        });
    }

    summary.net_bytes = summary.added_bytes as i64 + summary.modified_bytes as i64
        - summary.deleted_bytes as i64;

    // biggest changes first — that's what a user wants to see
    files.sort_by_key(|f| -f.delta.abs());

    Ok(SnapshotDiff {
        from_id: then_id.to_string(),
        to_id: now_id.to_string(),
        summary,
        files,
        then_entries,
    })
}

/// Compare two arbitrary files inside one snapshot (byte-level metadata).
#[allow(dead_code)]
pub fn diff_file_versions(
    repo: &CasRepo,
    _snapshot_id: &str,
    path: &str,
) -> anyhow::Result<Vec<(String, u64, i64)>> {
    // Every snapshot that contains `path`, oldest first.
    let mut out = Vec::new();
    for meta in repo.list_snapshots()? {
        if let Ok(s) = repo.load_snapshot(&meta.id) {
            if let Some(f) = s.files.iter().find(|f| f.path == path) {
                out.push((meta.id.clone(), f.size, f.mtime));
            }
        }
    }
    out.reverse();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cas::{ingest_tree, CasRepo};
    use std::fs;

    #[test]
    fn detects_added_modified_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let repo = CasRepo::open(dir.path().join("repo")).unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();

        fs::write(src.join("keep.txt"), b"same").unwrap();
        fs::write(src.join("change.txt"), b"v1").unwrap();
        fs::write(src.join("gone.txt"), b"bye").unwrap();
        let then = ingest_tree(&repo, &src, "then").unwrap();

        fs::write(src.join("change.txt"), b"v2-longer").unwrap();
        fs::remove_file(src.join("gone.txt")).unwrap();
        fs::write(src.join("new.txt"), b"hello").unwrap();
        let now = ingest_tree(&repo, &src, "now").unwrap();

        let d = diff_snapshots(&repo, &then.id, &now.id, 100).unwrap();
        assert_eq!(d.summary.added, 1, "new.txt");
        assert_eq!(d.summary.modified, 1, "change.txt");
        assert_eq!(d.summary.deleted, 1, "gone.txt");
        assert_eq!(d.summary.unchanged, 1, "keep.txt");

        let added = d.files.iter().find(|f| f.kind == ChangeKind::Added).unwrap();
        assert!(added.path.ends_with("new.txt"));
        let deleted = d.files.iter().find(|f| f.kind == ChangeKind::Deleted).unwrap();
        assert!(deleted.path.ends_with("gone.txt"));
    }

    #[test]
    fn identical_snapshots_have_no_changes() {
        let dir = tempfile::tempdir().unwrap();
        let repo = CasRepo::open(dir.path().join("repo")).unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.txt"), b"x").unwrap();

        let a = ingest_tree(&repo, &src, "a").unwrap();
        let b = ingest_tree(&repo, &src, "b").unwrap();
        let d = diff_snapshots(&repo, &a.id, &b.id, 10).unwrap();
        assert_eq!(d.summary.added, 0);
        assert_eq!(d.summary.modified, 0);
        assert_eq!(d.summary.deleted, 0);
        assert_eq!(d.summary.unchanged, 1);
    }
}
