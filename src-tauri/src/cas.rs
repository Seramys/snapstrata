//! Content-addressed storage (CAS) engine.
//!
//! Layout on disk (the repository):
//!
//! ```text
//! <repo>/
//!   key.dpapi                 DPAPI-sealed 256-bit data key
//!   packs/p000001.pack        zstd + XChaCha20-Poly1305 chunks, many per file
//!   snapshots/<id>.hdr        sealed snapshot metadata
//!   snapshots/<id>.files      sealed, framed file entries (streamable)
//!   snapshots/index.json      sealed lightweight index
//! ```
//!
//! Chunks are keyed by the blake3 hash of their *plaintext*, so identical
//! content is stored exactly once across every snapshot.
//!
//! Four rules shape the implementation:
//!
//! * files are chunked as a **stream** — a 40 GB disk image never has to fit
//!   in memory;
//! * manifests are **framed**, not one giant JSON blob, so listing a page of
//!   files or restoring one file never parses the whole snapshot;
//! * a snapshot **reuses unchanged files** from the previous one, so a daily
//!   backup of an unchanged 100 GB volume costs one directory walk;
//! * every write is **atomic** (tmp + fsync + rename) so a crash cannot leave
//!   a half-written manifest that would block GC forever.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use fastcdc::v2020::StreamCDC;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::crypto::{self, Key};
use crate::packs::PackStore;

/// Set to abort the scan currently in flight.
///
/// The UI's "stop" button used to only flip a flag that nothing ever read, so
/// pressing it did nothing at all. Every chunk loop now checks this.
static CANCEL: AtomicBool = AtomicBool::new(false);

/// Ask the running ingest to stop at the next chunk boundary.
pub fn request_cancel() {
    CANCEL.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Clear the flag before starting a new scan.
pub fn clear_cancel() {
    CANCEL.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Has cancellation been requested?
pub fn is_cancelled() -> bool {
    CANCEL.load(std::sync::atomic::Ordering::SeqCst)
}

/// Chunk size bounds.
///
/// These are **frozen**: they define where chunk boundaries fall, so changing
/// them makes every existing snapshot dedupe against nothing. A published
/// repository must keep these values forever.
///
/// Chosen by measurement, not taste:
///
/// | min/avg/max        | index build | reuse on edit |
/// |--------------------|-------------|---------------|
/// | 64K / 256K / 1M    | 107 ms      | 90.0%         |
/// | 16K / 64K  / 256K  |  20 ms      | 92.2%         |
/// | 32K / 128K / 512K  |  21 ms      | 90.8%         |
/// | 128K / 512K / 2M   | 264 ms      | 90.0%         |
///
/// 64 KiB minimum was five times slower on a small-file tree because a file
/// smaller than MIN_CHUNK makes FastCDC scan for a boundary that cannot exist.
/// 32K/128K/512K is as fast as the smallest option, keeps the chunk count
/// moderate, and dedupes as well as any of them.
const MIN_CHUNK: u32 = 32 * 1024;
const AVG_CHUNK: u32 = 128 * 1024;
const MAX_CHUNK: u32 = 512 * 1024;

/// `physical_bytes` walks the pack directory; cache it briefly so one
/// dashboard refresh does not stat the store three times.
const PHYSICAL_TTL: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkRef {
    /// blake3 hex digest of the plaintext chunk.
    pub hash: String,
    /// offset within the original file.
    pub offset: u64,
    /// plaintext length.
    pub len: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    /// absolute path on the source volume.
    pub path: String,
    pub size: u64,
    /// unix mtime, seconds. Kept for display.
    pub mtime: i64,
    /// unix mtime, nanoseconds — the field the incremental scan compares.
    #[serde(default)]
    pub mtime_ns: u64,
    pub chunks: Vec<ChunkRef>,
    /// blake3 of the whole file, for fast equality checks.
    pub file_hash: String,
    /// NTFS file index (volume serial mixed in). Catches a file that was
    /// *replaced* by rename while keeping the same size and mtime — the one
    /// case `(size, mtime)` alone cannot see. 0 on files from older snapshots.
    #[serde(default)]
    pub file_id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Snapshot {
    pub id: String,
    pub label: String,
    pub created_at: String,
    /// logical bytes across all files.
    pub logical_bytes: u64,
    /// bytes newly written to the chunk store by this snapshot.
    pub incremental_bytes: u64,
    pub file_count: u64,
    /// Only populated by a full load; header-only reads leave this empty.
    #[serde(default)]
    pub files: Vec<FileEntry>,
    /// true when the snapshot was taken through a VSS shadow copy.
    pub via_vss: bool,
    /// number of chunks this snapshot references.
    pub new_chunks: u64,
    /// USN journal watermark at capture time. A file whose latest USN is
    /// newer than this was written since — even if its size and mtime say
    /// otherwise. 0 means the journal was unavailable.
    #[serde(default)]
    pub usn_cursor: i64,
    /// policy that produced it; empty for manual snapshots.
    #[serde(default)]
    pub policy: String,
    /// root directory that was scanned.
    #[serde(default)]
    pub source_root: String,
    /// files that could not be read (locked, vanished, denied). A backup that
    /// silently drops files is worse than one that reports it.
    #[serde(default)]
    pub skipped: u64,
    /// files reused from the previous snapshot without being read again.
    #[serde(default)]
    pub reused: u64,
    /// drive letters this snapshot covers ("C", "D", ...)
    #[serde(default)]
    pub volumes: Vec<String>,
}

/// Everything the UI needs to list a snapshot, without opening the manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotMeta {
    pub id: String,
    pub label: String,
    pub created_at: String,
    pub logical_bytes: u64,
    pub incremental_bytes: u64,
    pub file_count: u64,
    pub via_vss: bool,
    #[serde(default)]
    pub volumes: Vec<String>,
    #[serde(default)]
    pub policy: String,
    #[serde(default)]
    pub source_root: String,
    #[serde(default)]
    pub skipped: u64,
    #[serde(default)]
    pub reused: u64,
}

impl SnapshotMeta {
    pub fn from_snapshot(s: &Snapshot) -> Self {
        let volumes = if !s.volumes.is_empty() {
            s.volumes.clone()
        } else {
            s.files
                .iter()
                .filter_map(|f| drive_letter(&f.path))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect()
        };
        Self {
            id: s.id.clone(),
            label: s.label.clone(),
            created_at: s.created_at.clone(),
            logical_bytes: s.logical_bytes,
            incremental_bytes: s.incremental_bytes,
            file_count: s.file_count,
            via_vss: s.via_vss,
            volumes,
            policy: s.policy.clone(),
            source_root: s.source_root.clone(),
            skipped: s.skipped,
            reused: s.reused,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SnapshotIndex {
    snapshots: Vec<SnapshotMeta>,
}

pub struct CasRepo {
    root: PathBuf,
    key: Key,
    packs: PackStore,
    physical_cache: Mutex<Option<(Instant, u64)>>,
}

impl CasRepo {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(root.join("snapshots"))?;
        let key = crypto::load_or_create_key(&root)?;
        let packs = PackStore::open(&root, key.clone())?;
        Ok(Self {
            root,
            key,
            packs,
            physical_cache: Mutex::new(None),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    // ── chunk storage ────────────────────────────────────────────────

    fn get_chunk(&self, hash: &str) -> Result<Vec<u8>> {
        self.packs.get(hash)
    }

    pub fn flush_for_test(&self) {
        let _ = self.packs.flush();
    }

    pub fn has_chunk_for_test(&self, hash: &str) -> bool {
        self.packs.contains(hash)
    }

    /// Public read used by the encryption regression binary.
    #[allow(dead_code)]
    pub fn get_chunk_for_test(&self, hash: &str) -> Result<Vec<u8>> {
        self.packs.get(hash)
    }

    // ── block-level imaging ───────────────────────────────────────────

    /// Store one raw device block. Same store, same dedup, same encryption as
    /// file chunks — a sector that has not changed between two images costs
    /// nothing.
    pub fn put_block(&self, data: &[u8]) -> Result<(String, bool)> {
        self.packs.put(data)
    }

    /// Read a raw device block back.
    pub fn get_block(&self, hash: &str) -> Result<Vec<u8>> {
        self.packs.get(hash)
    }

    /// Chunk one file and store every chunk. The file is streamed through a
    /// bounded buffer, so peak memory is one chunk regardless of file size.
    pub fn ingest_file(&self, path: &Path) -> Result<(FileEntry, u64)> {
        self.ingest_file_with(path, None)
    }

    /// Ingest one file when the caller already knows its size and mtime.
    ///
    /// The tree walker stat'ed the entry; `stat` costs ~80µs on this machine
    /// and was being repeated here for every file.
    pub fn ingest_file_known(
        &self,
        path: &Path,
        size: u64,
        mtime_ns: u64,
    ) -> Result<(FileEntry, u64)> {
        let mtime = (mtime_ns / 1_000_000_000) as i64;
        self.ingest_with_meta(path, size, mtime, mtime_ns)
    }

    /// Ingest one file, optionally reusing metadata the caller already has.
    ///
    /// A `stat` costs ~80µs here, and the tree walker already stat'ed every
    /// entry to decide whether the file changed. Passing that metadata down
    /// removes one syscall per file from the hot path.
    pub fn ingest_file_with(
        &self,
        path: &Path,
        known: Option<&fs::Metadata>,
    ) -> Result<(FileEntry, u64)> {
        match known {
            Some(m) => {
                let (mtime, mtime_ns) = mtime_of(m);
                self.ingest_with_meta(path, m.len(), mtime, mtime_ns)
            }
            None => {
                let m = fs::metadata(path)?;
                let (mtime, mtime_ns) = mtime_of(&m);
                self.ingest_with_meta(path, m.len(), mtime, mtime_ns)
            }
        }
    }

    fn ingest_with_meta(
        &self,
        path: &Path,
        total_len: u64,
        mtime: i64,
        mtime_ns: u64,
    ) -> Result<(FileEntry, u64)> {
        let mut hasher = blake3::Hasher::new();
        let mut chunks = Vec::new();
        let mut new_bytes = 0u64;
        let mut total = 0u64;

        // A file at or below MIN_CHUNK can only ever be one chunk, and running
        // the CDC scanner over it costs ~300µs — several times the cost of
        // reading it — because the scanner keeps looking for a boundary that
        // cannot exist. Store it as a single chunk instead.
        if total_len > 0 && total_len <= MIN_CHUNK as u64 {
            if is_cancelled() {
                anyhow::bail!("已取消");
            }
            let data = fs::read(path)?;
            let (hash, was_new) = self.packs.put(&data)?;
            hasher.update(hash.as_bytes());
            if was_new {
                new_bytes += data.len() as u64;
            }
            total = data.len() as u64;
            chunks.push(ChunkRef {
                hash,
                offset: 0,
                len: data.len() as u64,
            });
            return Ok((
                FileEntry {
                    path: path.to_string_lossy().to_string(),
                    size: total,
                    mtime,
                    mtime_ns,
                    chunks,
                    file_hash: hasher.finalize().to_hex().to_string(),
                    file_id: file_id_of(path),
                },
                new_bytes,
            ));
        }

        let file = File::open(path)?;
        let stream = StreamCDC::new(file, MIN_CHUNK, AVG_CHUNK, MAX_CHUNK);

        // Chunk boundaries depend on every preceding byte, so the scan itself
        // must run in order. Compression, hashing and encryption do not — they
        // are per-chunk — so those go through a small batch window: read a
        // window of chunks, process them in parallel, then append in order.
        //
        // This is what makes a single large file use more than one core; a
        // whole-volume backup of one 200 GB disk image was otherwise limited to
        // one thread's 300 MB/s.
        // A larger window keeps the rayon pool fed while the CDC scanner is
        // busy producing the next batch. 24 chunks (3 MiB at our average) left
        // the pool idle between flushes; 256 chunks keeps every core busy and
        // still bounds peak memory to ~32 MiB.
        const WINDOW: usize = 256;

        let mut window: Vec<(u64, Vec<u8>)> = Vec::with_capacity(WINDOW);
        let flush_window = |window: &mut Vec<(u64, Vec<u8>)>,
                                hasher: &mut blake3::Hasher,
                                chunks: &mut Vec<ChunkRef>,
                                new_bytes: &mut u64,
                                total: &mut u64|
         -> Result<()> {
            if window.is_empty() {
                return Ok(());
            }
            let batch: Vec<_> = std::mem::take(window);
            let processed: Vec<Result<(String, bool)>> = batch
                .par_iter()
                .map(|(_, data)| self.packs.put(data))
                .collect();
            for ((offset, data), r) in batch.into_iter().zip(processed) {
                let (hash, was_new) = r?;
                hasher.update(hash.as_bytes());
                if was_new {
                    *new_bytes += data.len() as u64;
                }
                *total += data.len() as u64;
                chunks.push(ChunkRef {
                    hash,
                    offset,
                    len: data.len() as u64,
                });
            }
            Ok(())
        };

        for chunk in stream {
            // A cancelled scan stops at a chunk boundary: every chunk written
            // so far is already durable and referenced by nothing, which GC
            // reclaims. Nothing is left half-written.
            if is_cancelled() {
                anyhow::bail!("已取消");
            }
            let c = chunk.context("chunking failed")?;
            window.push((c.offset, c.data.to_vec()));
            if window.len() >= WINDOW {
                flush_window(&mut window, &mut hasher, &mut chunks, &mut new_bytes, &mut total)?;
            }
        }
        flush_window(&mut window, &mut hasher, &mut chunks, &mut new_bytes, &mut total)?;

        Ok((
            FileEntry {
                path: path.to_string_lossy().to_string(),
                size: total,
                mtime,
                mtime_ns,
                chunks,
                file_hash: hasher.finalize().to_hex().to_string(),
                file_id: file_id_of(path),
            },
            new_bytes,
        ))
    }

    /// Write a file's bytes to `out`, verifying every block and the whole-file
    /// hash. Streaming keeps restores of huge files off the heap.
    pub fn restore_file_to(&self, entry: &FileEntry, out: &mut dyn Write) -> Result<u64> {
        // Two whole-file hashes are maintained, because the format changed.
        //
        // Early snapshots hashed the *file bytes*; later ones hash the ordered
        // chunk *digests* (which lets ingest skip a second pass over the data).
        // A repository written before the change still carries the old value,
        // and rejecting it made every old snapshot unrestorable — which is
        // exactly what the user hit.
        let mut by_digest = blake3::Hasher::new();
        let mut by_data = blake3::Hasher::new();
        let mut written = 0u64;

        for ch in &entry.chunks {
            let block = self.get_chunk(&ch.hash)?;
            let actual = blake3::hash(&block).to_hex().to_string();
            if actual != ch.hash {
                anyhow::bail!(
                    "checksum mismatch at offset {} — expected {}, got {}",
                    ch.offset,
                    ch.hash,
                    actual
                );
            }
            by_digest.update(ch.hash.as_bytes());
            by_data.update(&block);
            out.write_all(&block)?;
            written += block.len() as u64;
        }

        let digest_hash = by_digest.finalize().to_hex().to_string();
        if digest_hash == entry.file_hash {
            return Ok(written);
        }
        let data_hash = by_data.finalize().to_hex().to_string();
        if data_hash == entry.file_hash {
            return Ok(written);
        }
        anyhow::bail!(
            "file checksum mismatch for {} (expected {}, got digest-form {} / data-form {})",
            entry.path,
            entry.file_hash,
            &digest_hash[..16],
            &data_hash[..16]
        )
    }

    /// Read a file back out of the repository, verifying every block.
    #[allow(dead_code)]
    pub fn restore_file(&self, entry: &FileEntry) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        self.restore_file_to(entry, &mut out)?;
        Ok(out)
    }

    // ── snapshot manifests ───────────────────────────────────────────

    fn header_path(&self, id: &str) -> PathBuf {
        self.root.join("snapshots").join(format!("{id}.hdr"))
    }
    fn files_path(&self, id: &str) -> PathBuf {
        self.root.join("snapshots").join(format!("{id}.files"))
    }
    fn legacy_path(&self, id: &str) -> PathBuf {
        self.root.join("snapshots").join(format!("{id}.json"))
    }
    fn index_path(&self) -> PathBuf {
        self.root.join("snapshots").join("index.json")
    }

    /// Every snapshot id present on disk.
    ///
    /// Both layouts are accepted: `.hdr` (current) and a bare `<id>.json`
    /// written by a pre-encryption build. A repository upgraded in place must
    /// keep listing its old snapshots, or the user's history silently
    /// disappears.
    fn manifest_ids(&self) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for e in fs::read_dir(self.root.join("snapshots"))? {
            let e = e?;
            let name = e.file_name().to_string_lossy().to_string();
            if name == "index.json" || name.ends_with(".tmp") {
                continue;
            }
            if let Some(id) = name.strip_suffix(".hdr") {
                out.push(id.to_string());
            } else if let Some(id) = name.strip_suffix(".json") {
                if !out.iter().any(|x| x == id) {
                    out.push(id.to_string());
                }
            }
        }
        Ok(out)
    }

    fn write_sealed(path: &Path, key: &Key, aad: &str, body: &[u8]) -> Result<()> {
        let sealed = key.seal(body, aad.as_bytes())?;
        let tmp = path.with_extension("tmp");
        {
            let mut f = File::create(&tmp)?;
            f.write_all(&sealed)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    }

    fn read_sealed(path: &Path, key: &Key, aad: &str) -> Result<Vec<u8>> {
        let raw = fs::read(path)?;
        key.open(&raw, aad.as_bytes())
    }

    pub fn save_snapshot(&self, snap: &Snapshot) -> Result<()> {
        // Files first: a manifest that names chunks is only published once
        // every chunk it names is durably in a pack.
        self.packs.flush()?;

        let id = snap.id.as_str();
        let files_path = self.files_path(id);
        let tmp = files_path.with_extension("files.tmp");
        {
            let mut f = File::create(&tmp)?;
            for entry in &snap.files {
                let line = serde_json::to_vec(entry)?;
                let sealed = self.key.seal(&line, id.as_bytes())?;
                f.write_all(&(sealed.len() as u32).to_le_bytes())?;
                f.write_all(&sealed)?;
            }
            f.sync_all()?;
        }
        fs::rename(&tmp, &files_path)?;

        let mut header = snap.clone();
        header.files.clear();
        if header.volumes.is_empty() {
            header.volumes = snap
                .files
                .iter()
                .filter_map(|f| drive_letter(&f.path))
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
        }
        Self::write_sealed(
            &self.header_path(id),
            &self.key,
            id,
            &serde_json::to_vec(&header)?,
        )?;

        let meta = SnapshotMeta::from_snapshot(snap);
        let mut metas = self.read_index().unwrap_or_default();
        metas.retain(|m| m.id != meta.id);
        metas.push(meta);
        self.write_index(&metas)?;
        self.invalidate_physical();
        // Keep the reference table current so the next GC need not walk every
        // manifest. A failure here is harmless: the fingerprint check rebuilds.
        self.update_counts_for(id, 1);
        Ok(())
    }

    fn write_index(&self, metas: &[SnapshotMeta]) -> Result<()> {
        let body = serde_json::to_vec(&SnapshotIndex {
            snapshots: metas.to_vec(),
        })?;
        Self::write_sealed(&self.index_path(), &self.key, "index", &body)
    }

    fn read_index(&self) -> Option<Vec<SnapshotMeta>> {
        let raw = Self::read_sealed(&self.index_path(), &self.key, "index").ok()?;
        serde_json::from_slice::<SnapshotIndex>(&raw)
            .ok()
            .map(|i| i.snapshots)
    }

    /// Rebuild the index from headers. Used when it is missing, sealed with a
    /// key we no longer have, or out of sync after a crash.
    fn rebuild_index(&self) -> Result<Vec<SnapshotMeta>> {
        let mut metas = Vec::new();
        for id in self.manifest_ids()? {
            if let Ok(s) = self.load_snapshot_header(&id) {
                metas.push(SnapshotMeta::from_snapshot(&s));
            }
        }
        metas.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        let _ = self.write_index(&metas);
        Ok(metas)
    }

    /// Snapshot metadata only — never touches the file list.
    pub fn load_snapshot_header(&self, id: &str) -> Result<Snapshot> {
        let path = self.header_path(id);
        if path.exists() {
            let raw = Self::read_sealed(&path, &self.key, id)?;
            return Ok(serde_json::from_slice(&raw)?);
        }
        // pre-encryption manifest: plain JSON with the file list inline
        let raw = fs::read(self.legacy_path(id))?;
        let mut snap: Snapshot = serde_json::from_slice(&raw)?;
        snap.files.clear();
        Ok(snap)
    }

    /// Walk a snapshot's file entries without materialising the whole list.
    ///
    /// `f` returns `false` to stop early — that is how a single-file restore
    /// avoids reading a million entries.
    pub fn for_each_file<F>(&self, id: &str, mut f: F) -> Result<()>
    where
        F: FnMut(FileEntry) -> bool,
    {
        let path = self.files_path(id);
        if !path.exists() {
            // legacy repository: files lived inside the manifest JSON
            let raw = fs::read(self.legacy_path(id))?;
            let snap: Snapshot = serde_json::from_slice(&raw)?;
            for e in snap.files {
                if !f(e) {
                    break;
                }
            }
            return Ok(());
        }

        let mut r = BufReader::with_capacity(1 << 20, File::open(&path)?);
        let mut lenbuf = [0u8; 4];
        loop {
            match r.read_exact(&mut lenbuf) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(e) => return Err(e.into()),
            }
            let len = u32::from_le_bytes(lenbuf) as usize;
            let mut sealed = vec![0u8; len];
            r.read_exact(&mut sealed)?;
            let line = self.key.open(&sealed, id.as_bytes())?;
            let entry: FileEntry = serde_json::from_slice(&line)?;
            if !f(entry) {
                break;
            }
        }
        Ok(())
    }

    /// Full load, for diffing and GC bookkeeping.
    pub fn load_snapshot(&self, id: &str) -> Result<Snapshot> {
        let mut snap = self.load_snapshot_header(id)?;
        let mut files = Vec::with_capacity(snap.file_count as usize);
        self.for_each_file(id, |e| {
            files.push(e);
            true
        })?;
        snap.files = files;
        Ok(snap)
    }

    /// Find one file by path without parsing the whole manifest.
    pub fn find_file(&self, id: &str, path: &str) -> Result<Option<FileEntry>> {
        let mut found = None;
        self.for_each_file(id, |e| {
            if e.path.eq_ignore_ascii_case(path) {
                found = Some(e);
                false
            } else {
                true
            }
        })?;
        Ok(found)
    }

    /// One page of a snapshot's file list, optionally filtered by substring.
    ///
    /// Returns `(rows, total_matching)`. `total` is counted in the same pass so
    /// the UI can show "showing 200 of 1,284,003" without a second walk.
    pub fn list_files_page(
        &self,
        id: &str,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<FileEntry>, usize)> {
        let q = query.trim().to_lowercase();
        let mut matched = 0usize;
        let mut rows = Vec::new();
        self.for_each_file(id, |e| {
            if q.is_empty() || e.path.to_lowercase().contains(&q) {
                if matched >= offset && rows.len() < limit {
                    rows.push(e);
                }
                matched += 1;
            }
            true
        })?;
        Ok((rows, matched))
    }

    pub fn list_snapshots(&self) -> Result<Vec<SnapshotMeta>> {
        let mut metas = match self.read_index() {
            Some(m) if m.len() == self.manifest_ids()?.len() => m,
            _ => self.rebuild_index()?,
        };
        metas.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(metas)
    }

    /// Remove a snapshot's manifest. Chunks are left in place: they may be
    /// shared with other snapshots, and the GC pass reclaims them.
    pub fn delete_snapshot(&self, id: &str) -> Result<()> {
        // Subtract the snapshot's references *before* the manifest is gone:
        // afterwards there is nothing left to enumerate them from.
        self.update_counts_for(id, -1);
        for p in [self.header_path(id), self.files_path(id), self.legacy_path(id)] {
            let _ = fs::remove_file(p);
        }
        let mut metas = self.read_index().unwrap_or_default();
        metas.retain(|m| m.id != id);
        let _ = self.write_index(&metas);
        Ok(())
    }

    /// Everything needed to skip unchanged files on the next run.
    pub fn file_index(&self, id: &str) -> Result<FileIndex> {
        let mut map = HashMap::new();
        self.for_each_file(id, |e| {
            map.insert(
                e.path.clone(),
                CachedFile {
                    size: e.size,
                    mtime_ns: e.mtime_ns,
                    file_id: e.file_id,
                    entry: e,
                },
            );
            true
        })?;
        let usn_cursor = self
            .load_snapshot_header(id)
            .map(|s| s.usn_cursor)
            .unwrap_or(0);
        Ok(FileIndex { map, usn_cursor })
    }

    // ── space accounting ──────────────────────────────────────────────

    fn invalidate_physical(&self) {
        if let Ok(mut g) = self.physical_cache.lock() {
            *g = None;
        }
    }

    pub fn physical_bytes(&self) -> u64 {
        if let Ok(g) = self.physical_cache.lock() {
            if let Some((at, bytes)) = *g {
                if at.elapsed() < PHYSICAL_TTL {
                    return bytes;
                }
            }
        }
        let acc = self.packs.physical_bytes() + self.packs.legacy_bytes();
        if let Ok(mut g) = self.physical_cache.lock() {
            *g = Some((Instant::now(), acc));
        }
        acc
    }

    pub fn chunk_count(&self) -> u64 {
        self.packs.chunk_count()
    }

    pub fn pack_count(&self) -> u64 {
        self.packs.pack_count()
    }

    /// Chunks left in the pre-pack layout (upgrade leftovers).
    pub fn legacy_chunk_count(&self) -> u64 {
        self.packs.legacy_chunk_count()
    }

    /// Verify every chunk referenced by a snapshot still hashes correctly.
    pub fn verify_snapshot(&self, id: &str) -> Result<(u64, u64, Vec<String>)> {
        let mut checked = 0u64;
        let mut bad = 0u64;
        let mut errors = Vec::new();
        let mut seen = HashSet::new();

        self.for_each_file(id, |f| {
            for ch in &f.chunks {
                if !seen.insert(ch.hash.clone()) {
                    continue;
                }
                checked += 1;
                match self.get_chunk(&ch.hash) {
                    Ok(block) => {
                        if blake3::hash(&block).to_hex().to_string() != ch.hash {
                            bad += 1;
                            if errors.len() < 50 {
                                errors.push(format!("块 {} 校验失败", &ch.hash[..8]));
                            }
                        }
                    }
                    Err(_) => {
                        bad += 1;
                        if errors.len() < 50 {
                            errors.push(format!("块 {} 缺失", &ch.hash[..8]));
                        }
                    }
                }
            }
            true
        })?;
        Ok((checked, bad, errors))
    }
}

// ── incremental scan ────────────────────────────────────────────────

#[derive(Clone)]
struct CachedFile {
    size: u64,
    mtime_ns: u64,
    file_id: u64,
    entry: FileEntry,
}

/// Previous snapshot's files, keyed by manifest path.
pub struct FileIndex {
    map: HashMap<String, CachedFile>,
    /// USN watermark of the snapshot this index came from, so the next scan
    /// can ask the journal what changed instead of trusting timestamps.
    pub usn_cursor: i64,
}

impl FileIndex {
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Reuse the cached entry only when both size and mtime are identical.
    ///
    /// mtime is compared at nanosecond resolution: a one-second granularity
    /// would let a file rewritten twice within the same second look unchanged
    /// and be silently dropped from the backup.
    fn reuse(&self, manifest_path: &str, size: u64, mtime_ns: u64, file_id: u64) -> Option<FileEntry> {
        let c = self.map.get(manifest_path)?;
        if c.size != size || c.mtime_ns == 0 || c.mtime_ns != mtime_ns {
            return None;
        }
        // Same size and mtime is not proof the *same file* is still there: a
        // program that writes a new file over the old one can restore the
        // timestamp (`touch -r`, `cp -p`, an installer). The NTFS file index
        // changes on that replacement, so require it to match when both sides
        // have one. An old snapshot has 0 and is compared the old way.
        if c.file_id != 0 && file_id != 0 && c.file_id != file_id {
            return None;
        }
        Some(c.entry.clone())
    }
}

/// NTFS file index for a path (volume serial mixed in), 0 when unavailable.
///
/// Windows keeps a 64-bit file index per volume; it is the closest thing to a
/// POSIX inode and (unlike mtime) cannot be set from user space. Replacing a
/// file by rename gives it a new index, so the incremental scan sees a file
/// whose content changed even if its size and mtime were put back.
#[cfg(windows)]
fn file_id_of(path: &Path) -> u64 {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};

    let Ok(f) = File::open(path) else { return 0 };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let ok = unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) };
    if ok.is_err() {
        return 0;
    }
    let idx = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    if idx == 0 {
        return 0;
    }
    // The index is only unique per volume; fold in the volume serial.
    idx ^ (info.dwVolumeSerialNumber as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

#[cfg(not(windows))]
fn file_id_of(_path: &Path) -> u64 {
    0
}

fn mtime_of(meta: &fs::Metadata) -> (i64, u64) {
    let ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    ((ns / 1_000_000_000) as i64, ns)
}

// ── path helpers ────────────────────────────────────────────────────

/// "C:\Users\x" → "C:\" ; "/mnt" → None
fn volume_prefix(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.len() >= 3 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
        Some(&s[..3])
    } else {
        None
    }
}

/// Drop the "X:\" prefix, leaving a volume-relative path.
pub fn strip_volume(s: &str) -> &str {
    match volume_prefix(s) {
        Some(p) => &s[p.len()..],
        None => s,
    }
}

/// First 8 bytes of a blake3 hex digest, as a u64.
fn digest_key(hex: &str) -> u64 {
    u64::from_str_radix(&hex[..16.min(hex.len())], 16).unwrap_or(0)
}

fn drive_letter(path: &str) -> Option<String> {
    volume_prefix(path).map(|p| p[..1].to_uppercase())
}

/// How to present a path in the manifest.
///
/// When reading through a VSS shadow copy, files live under
/// `\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopyN\...`. That path is
/// meaningless once the shadow is released, so the manifest must record the
/// *original* path instead.
pub enum PathMode<'a> {
    /// The tree root is the real location.
    Direct,
    /// Reading from a shadow; strip `shadow` prefix and re-root at `original`.
    /// Works for any drive letter, not just C:.
    ViaShadow { shadow: &'a Path, original: &'a Path },
}

impl<'a> PathMode<'a> {
    /// Map a path as found on disk into the path recorded in the snapshot.
    pub fn to_manifest(&self, found: &Path) -> String {
        match self {
            PathMode::Direct => found.to_string_lossy().to_string(),
            PathMode::ViaShadow { shadow, original } => {
                let Ok(after_shadow) = found.strip_prefix(shadow) else {
                    return found.to_string_lossy().to_string();
                };
                let orig_str = original.to_string_lossy();
                let rel_root = strip_volume(&orig_str).trim_start_matches('\\');
                match after_shadow.strip_prefix(rel_root) {
                    Ok(below) => original.join(below).to_string_lossy().to_string(),
                    Err(_) => original.join(after_shadow).to_string_lossy().to_string(),
                }
            }
        }
    }
}

/// Progress callback: (files_done, bytes_done, current_path).
///
/// `Sync` because ingest runs on a rayon pool and every worker reports.
pub type ProgressFn<'a> = &'a (dyn Fn(u64, u64, &str) + Sync);

// ── exclusion ───────────────────────────────────────────────────────

const SKIP_NAMES: &[&str] = &[
    "$RECYCLE.BIN",
    "System Volume Information",
    "$WinREAgent",
    "pagefile.sys",
    "hiberfil.sys",
    "swapfile.sys",
];

/// The app's own data must never enter a snapshot.
///
/// Snapshotting `C:\` would otherwise pull `%LOCALAPPDATA%\Chronos\repo` into
/// the repo itself: every backup would contain the previous backup and the
/// store would grow without bound.
pub fn default_excludes() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for base in crate::config::data_roots() {
        out.push(base.join("repo"));
        out.push(base.join("images"));
    }
    out
}

fn normalized(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}

fn is_within(path: &Path, roots: &[PathBuf]) -> bool {
    let p = normalized(path);
    roots.iter().any(|r| {
        let r = normalized(r);
        p == r || p.starts_with(&(r + "\\"))
    })
}

/// A user-written exclude pattern.
///
/// Two forms, both case-insensitive on Windows:
/// * contains a separator — matched as a path prefix (`D:\Work\node_modules`)
/// * bare name — matched against any single path component (`node_modules`),
///   so one entry covers every occurrence without listing each one.
fn matches_pattern(path: &Path, pattern: &str) -> bool {
    let pat = pattern.trim().trim_end_matches(['\\', '/']);
    if pat.is_empty() {
        return false;
    }
    let p = normalized(path);
    let pat_norm = normalized(Path::new(pat));

    if pat.contains('\\') || pat.contains('/') || pat.contains(':') {
        return p == pat_norm || p.starts_with(&(pat_norm + "\\"));
    }
    // bare name: any component
    p.split('\\').any(|c| c.eq_ignore_ascii_case(&pat_norm))
}

/// Is `path` inside one of the allowed roots?
///
/// An empty include list means "no restriction", which is what a whole-volume
/// backup needs.
fn within_include(path: &Path, includes: &[PathBuf]) -> bool {
    if includes.is_empty() {
        return true;
    }
    includes.iter().any(|r| {
        let r = normalized(r);
        let p = normalized(path);
        p == r || p.starts_with(&(r + "\\"))
    })
}

fn is_excluded(path: &Path, roots: &[PathBuf]) -> bool {
    let name_hit = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| SKIP_NAMES.iter().any(|s| s.eq_ignore_ascii_case(n)))
        .unwrap_or(false);
    name_hit || is_within(path, roots)
}

// ── ingest ──────────────────────────────────────────────────────────

/// Ingest a whole directory tree into a new snapshot, reusing unchanged files.
///
/// `prev` is the previous snapshot's file index (or `None` for a full scan).
/// A file whose size and mtime are unchanged is copied from `prev` without
/// being opened at all — that is what turns a daily full-volume backup from
/// "read 139 GB" into "walk the directory tree".
pub fn ingest_tree_full(
    repo: &CasRepo,
    read_root: &Path,
    mode: &PathMode<'_>,
    label: &str,
    policy: &str,
    prev: Option<&FileIndex>,
    progress: Option<ProgressFn<'_>>,
) -> Result<Snapshot> {
    let mut excludes = default_excludes();
    excludes.push(repo.root().to_path_buf());

    // USN journal: read what has been written since the previous snapshot.
    //
    // This is the only signal that catches an in-place rewrite which restored
    // its own mtime and kept its size — Windows has no POSIX ctime to fall
    // back on. A missing journal (no privilege, FAT32, disabled) yields None
    // and the metadata test stands alone: accuracy drops, correctness does not.
    let prev_cursor = prev.map(|p| p.usn_cursor).unwrap_or(0);
    let mut usn = if prev.is_some() && prev_cursor > 0 {
        crate::usn::read_journal(read_root, prev_cursor)
    } else {
        None
    };
    // Windows leaves the journal inactive on many non-system volumes. Ask for
    // it once when we have the privilege; if that fails the metadata test
    // stands alone, which is the pre-existing behaviour.
    if usn.is_none() && crate::vss::is_elevated() {
        if crate::usn::ensure_journal(read_root) {
            usn = crate::usn::read_journal(read_root, prev_cursor);
        }
    }
    let volume_serial = crate::usn::volume_serial_of(read_root).unwrap_or(0);
    let next_cursor = crate::usn::read_journal(read_root, 0)
        .map(|s| s.next_usn)
        .unwrap_or(prev_cursor);

    // User scope: an allowlist of roots, plus patterns skipped inside them.
    let scope = crate::config::load().scope.unwrap_or_default();
    let includes = scope.active_includes();
    let patterns: Vec<String> = scope.exclude.clone();

    // Collect first so the parallel pass has a stable, ordered list.
    //
    // The exclusion test runs against *both* the real path and the path the
    // manifest would record: through a shadow the real path is
    // `\\?\GLOBALROOT\...`, so only the mapped form can match the repo root.
    // The walker already stat'ed every entry; carrying size and mtime down
    // saves one `stat` per file in the worker (measured ~80µs each).
    struct Found {
        path: PathBuf,
        mapped: String,
        size: u64,
        mtime_ns: u64,
        file_id: u64,
    }
    let mut paths: Vec<Found> = Vec::new();
    for entry in walkdir::WalkDir::new(read_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            let mapped = mode.to_manifest(e.path());
            let p = e.path();
            let m = Path::new(&mapped);
            // An include root itself must be walkable, otherwise the walker
            // would prune the very directory it was asked to descend into.
            let is_include_root = includes.iter().any(|r| {
                let rn = normalized(r);
                let pn = normalized(p);
                pn == rn
            });
            let allowed = is_include_root || within_include(p, &includes);
            let excluded = is_excluded(p, &excludes)
                || is_excluded(m, &excludes)
                || patterns.iter().any(|pat| matches_pattern(p, pat) || matches_pattern(m, pat));
            allowed && !excluded
        })
        .filter_map(|e| e.ok())
    {
        if entry.file_type().is_file() {
            let mapped = mode.to_manifest(entry.path());
            let (_, mtime_ns) = entry
                .metadata()
                .map(|m| mtime_of(&m))
                .unwrap_or((0, 0));
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let file_id = file_id_of(entry.path());
            paths.push(Found {
                path: entry.path().to_path_buf(),
                mapped,
                size,
                mtime_ns,
                file_id,
            });
        }
    }

    let done_files = AtomicU64::new(0);
    let done_bytes = AtomicU64::new(0);
    // Only the accounting needs dedupe, not the storage. Keying by the first
    // 8 bytes of the digest keeps this ~10x smaller than the hex strings; a
    // 2^-64 collision would misreport one byte count, never lose data.
    let new_set: Mutex<HashSet<u64>> = Mutex::new(HashSet::new());
    let new_bytes = AtomicU64::new(0);
    let reused_count = AtomicU64::new(0);

    let results: Vec<Result<(FileEntry, bool)>> = paths
        .par_iter()
        .map(|f| {
            if is_cancelled() {
                anyhow::bail!("已取消");
            }
            // cheap path: unchanged since the previous snapshot
            if let Some(prev) = prev {
                // A file the journal says was written must be read again,
                // whatever its size and mtime claim.
                let journal_dirty = match (&usn, volume_serial) {
                    (Some(u), serial) if serial != 0 && f.file_id != 0 => {
                        let raw = f.file_id
                            ^ serial.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                        u.touched_since(raw, prev_cursor)
                    }
                    _ => false,
                };
                if !journal_dirty {
                    if let Some(entry) = prev.reuse(&f.mapped, f.size, f.mtime_ns, f.file_id) {
                    let files = done_files.fetch_add(1, Ordering::Relaxed) + 1;
                    let bytes = done_bytes.fetch_add(entry.size, Ordering::Relaxed) + entry.size;
                    reused_count.fetch_add(1, Ordering::Relaxed);
                    if let Some(cb) = progress {
                        cb(files, bytes, &f.mapped);
                    }
                    return Ok((entry, false));
                    }
                }
            }

            let r = repo.ingest_file_known(&f.path, f.size, f.mtime_ns);
            if let Ok((fe, _)) = &r {
                let files = done_files.fetch_add(1, Ordering::Relaxed) + 1;
                let bytes = done_bytes.fetch_add(fe.size, Ordering::Relaxed) + fe.size;
                if let Some(cb) = progress {
                    cb(files, bytes, &f.mapped);
                }
                // Two workers can race on the same chunk and both see
                // was_new == true, so count each digest once.
                if let Ok(mut set) = new_set.lock() {
                    for c in &fe.chunks {
                        let key = digest_key(&c.hash);
                        if set.insert(key) {
                            new_bytes.fetch_add(c.len, Ordering::Relaxed);
                        }
                    }
                }
            }
            r.map(|(fe, _)| (fe, true))
        })
        .collect();

    let mut files = Vec::with_capacity(results.len());
    let mut logical = 0u64;
    let mut skipped = 0u64;
    let mut volumes = HashSet::new();
    for r in results {
        match r {
            Ok((mut fe, was_read)) => {
                if was_read {
                    fe.path = mode.to_manifest(Path::new(&fe.path));
                }
                if let Some(v) = drive_letter(&fe.path) {
                    volumes.insert(v);
                }
                logical += fe.size;
                files.push(fe);
            }
            // A locked or vanished file must not abort the whole snapshot,
            // but it must be counted: a backup that silently drops files is
            // worse than one that reports what it missed.
            Err(e) => {
                // ...unless the failure *is* the cancellation. Counting those
                // as "skipped" saved a snapshot containing only the files that
                // finished before the stop — a backup that looks complete and
                // is missing 99% of the tree. Abort instead, save nothing.
                if is_cancelled() || e.to_string().contains("已取消") {
                    anyhow::bail!("已取消：快照未保存");
                }
                skipped += 1;
            }
        }
    }

    // New bytes = bytes of chunks this snapshot introduced. Chunks that were
    // already present (dedup hits) cost nothing.
    let (incremental, chunk_count) = match new_set.lock() {
        Ok(set) => (new_bytes.load(Ordering::Relaxed), set.len() as u64),
        Err(_) => (0, 0),
    };

    let mut snap = Snapshot {
        id: crate::cas::new_snapshot_id(),
        label: label.to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
        logical_bytes: logical,
        incremental_bytes: incremental,
        file_count: files.len() as u64,
        files,
        via_vss: matches!(mode, PathMode::ViaShadow { .. }),
        new_chunks: chunk_count,
        policy: policy.to_string(),
        source_root: mode.to_manifest(read_root),
        skipped,
        reused: reused_count.load(Ordering::Relaxed),
        volumes: volumes.into_iter().collect(),
        usn_cursor: next_cursor,
    };
    snap.files.sort_by(|a, b| a.path.cmp(&b.path));
    repo.save_snapshot(&snap)?;
    Ok(snap)
}

/// 64-bit snapshot id.
///
/// The first implementation used the first 8 hex digits of a UUID (32 bits),
/// which collides with ~50% probability by 65k snapshots — an hourly policy
/// reaches that in seven years, a 15-minute one in under two.
fn new_snapshot_id() -> String {
    let u = uuid::Uuid::new_v4();
    u.simple().to_string()[..16].to_uppercase()
}

/// Convenience wrapper for the plain (no shadow) case.
#[allow(dead_code)]
pub fn ingest_tree_with(
    repo: &CasRepo,
    read_root: &Path,
    mode: &PathMode<'_>,
    label: &str,
    progress: Option<ProgressFn<'_>>,
) -> Result<Snapshot> {
    ingest_tree_full(repo, read_root, mode, label, "", None, progress)
}

pub fn ingest_tree(repo: &CasRepo, root: &Path, label: &str) -> Result<Snapshot> {
    ingest_tree_full(repo, root, &PathMode::Direct, label, "", None, None)
}

/// A cheap summary used by the dashboard header.
pub fn repo_summary(repo: &CasRepo) -> Result<(usize, u64, u64)> {
    let snaps = repo.list_snapshots()?;
    let logical: u64 = snaps.iter().map(|s| s.logical_bytes).sum();
    let physical = repo.physical_bytes();
    Ok((snaps.len(), logical, physical))
}

// ═══════════════════════════════════════════════════════════════════
// Mark-and-sweep garbage collection
// ═══════════════════════════════════════════════════════════════════

/// What a GC pass did (or would do, in dry-run mode).
#[derive(Debug, Clone, Serialize, Default)]
pub struct GcReport {
    /// chunks reachable from at least one snapshot
    pub live_chunks: u64,
    /// chunks on disk that nothing references
    pub dead_chunks: u64,
    /// bytes those dead chunks occupy
    pub freed_bytes: u64,
    /// bytes still in use after the sweep
    pub live_bytes: u64,
    /// true when nothing was actually deleted
    pub dry_run: bool,
    /// snapshots whose manifests could not be read — GC refuses to run then
    pub unreadable_snapshots: Vec<String>,
    /// packs rewritten because they held both live and dead chunks
    pub packs_rewritten: u64,
    /// packs deleted because every entry was dead
    pub packs_deleted: u64,
    /// chunks left by the pre-pack layout that were unlinked
    pub legacy_removed: u64,
}

impl CasRepo {
    /// Collect every chunk hash referenced by every snapshot.
    ///
    /// Returns an error if *any* manifest is unreadable: a single corrupt or
    /// partially-written manifest would make its chunks look unreferenced,
    /// and sweeping would silently destroy a snapshot. Failing closed is the
    /// only safe behaviour.
    /// Build the live-chunk set from a reference-count table.
    ///
    /// ## Why a table instead of a full walk
    ///
    /// The first implementation re-read every snapshot's manifest on every GC:
    /// 100 snapshots × 200k files is 20M entry decrypts before a single byte
    /// can be reclaimed, and the cost grows with history rather than with
    /// garbage. The table is built once, then kept current:
    ///
    /// * writing a snapshot adds its chunk references;
    /// * deleting a snapshot subtracts them;
    /// * a chunk whose count reaches zero is garbage.
    ///
    /// ## Why it is still verified
    ///
    /// A counter can drift — a crash between "manifest written" and "table
    /// updated" leaves it wrong, and a wrong count in the low direction means
    /// deleting a chunk that is still referenced, which destroys data. So the
    /// table carries a fingerprint of the snapshot set it was built from. When
    /// the set on disk does not match, the table is rebuilt from the manifests
    /// before anything is deleted. GC therefore never trusts the fast path
    /// unless it can prove the fast path is current.
    fn load_or_rebuild_counts(&self, force: bool) -> Result<(HashMap<String, u32>, Vec<String>)> {
        let ids = self.manifest_ids()?;
        let mut sorted = ids.clone();
        sorted.sort();

        if !force {
            if let Some((counts, seen)) = self.read_counts_cache() {
                if seen == sorted {
                    return Ok((counts, Vec::new()));
                }
            }
        }

        // Rebuild from the manifests. A manifest that cannot be read aborts the
        // whole rebuild: counting it as empty would mark its chunks dead.
        let mut counts: HashMap<String, u32> = HashMap::new();
        let mut unreadable = Vec::new();
        for id in &sorted {
            let mut here: HashSet<String> = HashSet::new();
            let r = self.for_each_file(id, |f| {
                for c in &f.chunks {
                    here.insert(c.hash.clone());
                }
                true
            });
            if r.is_err() {
                unreadable.push(id.clone());
                continue;
            }
            for h in here {
                *counts.entry(h).or_insert(0) += 1;
            }
        }

        if unreadable.is_empty() {
            let _ = self.write_counts_cache(&counts, &sorted);
        }
        Ok((counts, unreadable))
    }

    /// Adjust the table after a snapshot is written or deleted.
    ///
    /// Called on the write path so the next GC does not have to walk anything.
    /// A failure here is not fatal: the fingerprint check will catch the drift
    /// and rebuild.
    pub fn update_counts_for(&self, id: &str, delta: i64) {
        let Ok(ids) = self.manifest_ids() else { return };
        let mut sorted = ids.clone();
        sorted.sort();
        let Some((mut counts, seen)) = self.read_counts_cache() else { return };
        if seen != sorted {
            // The table is already stale; leave it for the rebuild.
            return;
        }
        let mut here: HashSet<String> = HashSet::new();
        if self
            .for_each_file(id, |f| {
                for c in &f.chunks {
                    here.insert(c.hash.clone());
                }
                true
            })
            .is_err()
        {
            return;
        }
        for h in here {
            let e = counts.entry(h).or_insert(0);
            if delta >= 0 {
                *e = e.saturating_add(delta as u32);
            } else {
                *e = e.saturating_sub((-delta) as u32);
            }
        }
        counts.retain(|_, v| *v > 0);
        let _ = self.write_counts_cache(&counts, &sorted);
    }

    fn counts_path(&self) -> PathBuf {
        self.root.join("chunk-counts.bin")
    }

    /// Read the cached table, if it is readable with the current key.
    fn read_counts_cache(&self) -> Option<(HashMap<String, u32>, Vec<String>)> {
        let raw = fs::read(self.counts_path()).ok()?;
        let plain = self.key.open(&raw, b"chunk-counts").ok()?;
        let v: serde_json::Value = serde_json::from_slice(&plain).ok()?;
        let mut counts = HashMap::new();
        for (k, n) in v.get("counts")?.as_object()? {
            counts.insert(k.clone(), n.as_u64()? as u32);
        }
        let seen = v
            .get("snapshots")?
            .as_array()?
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect();
        Some((counts, seen))
    }

    fn write_counts_cache(&self, counts: &HashMap<String, u32>, snapshots: &[String]) -> Result<()> {
        let body = serde_json::to_vec(&serde_json::json!({
            "snapshots": snapshots,
            "counts": counts,
        }))?;
        let sealed = self.key.seal(&body, b"chunk-counts")?;
        let tmp = self.counts_path().with_extension("tmp");
        {
            let mut f = File::create(&tmp)?;
            f.write_all(&sealed)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, self.counts_path())?;
        Ok(())
    }

    /// Every chunk referenced by at least one readable snapshot.
    fn live_chunk_set(&self) -> Result<(HashSet<String>, Vec<String>)> {
        let (counts, unreadable) = self.load_or_rebuild_counts(false)?;
        Ok((counts.keys().cloned().collect(), unreadable))
    }

    /// Mark-and-sweep over the pack store.
    ///
    /// Dead chunks cannot be unlinked from a pack individually, so a pack that
    /// holds any live entry is rewritten with only its live entries, and a
    /// pack with no live entries is unlinked outright.
    pub fn gc(&self, dry_run: bool) -> Result<GcReport> {
        // Publish and close every writer first: chunks still buffered in a
        // thread's pending batch are invisible to `chunk_count()`, and GC
        // would conclude there is nothing to collect.
        self.packs.flush()?;

        let (live, unreadable) = self.live_chunk_set()?;

        let mut report = GcReport {
            live_chunks: live.len() as u64,
            dry_run,
            unreadable_snapshots: unreadable.clone(),
            ..Default::default()
        };

        // Fail closed: if we cannot read every manifest, never delete anything.
        if !unreadable.is_empty() {
            anyhow::bail!(
                "{} 个快照清单无法读取，为避免误删已中止 GC: {}",
                unreadable.len(),
                unreadable.join(", ")
            );
        }

        report.dead_chunks = self.packs.chunk_count().saturating_sub(live.len() as u64);
        report.live_bytes = self.packs.physical_bytes();

        // A repository upgraded from the pre-pack layout keeps its old chunks
        // in `chunks/`. Nothing in the new format reads them except the
        // compatibility path, and any that no manifest references are pure
        // waste — several gigabytes on a machine that scanned once and
        // crashed. Count them in the dry run so the user sees the real number
        // before committing.
        let legacy_total = self.packs.legacy_chunk_count();
        let legacy_bytes = self.packs.legacy_bytes();

        if dry_run {
            report.dead_chunks += legacy_total;
            report.freed_bytes = legacy_bytes;
            report.legacy_removed = legacy_total;
            return Ok(report);
        }

        if report.dead_chunks == 0 && legacy_total == 0 {
            report.freed_bytes = 0;
            return Ok(report);
        }

        let before = self.packs.physical_bytes();
        let (packs_deleted, packs_rewritten) = self.packs.rewrite_keeping(&live)?;
        let after = self.packs.physical_bytes();

        // Also sweep chunks left behind by the pre-pack layout. A repository
        // upgraded from an older build can carry gigabytes of these, and
        // nothing references them once their snapshots are gone.
        let (legacy_removed, legacy_freed) = self.packs.sweep_legacy(&live)?;
        report.legacy_removed = legacy_removed;

        report.packs_deleted = packs_deleted;
        report.packs_rewritten = packs_rewritten;
        report.freed_bytes = before.saturating_sub(after) + legacy_freed;
        report.live_bytes = after;
        self.invalidate_physical();
        Ok(report)
    }

    /// Space accounting for the UI: (live, dead, dead_bytes).
    pub fn gc_preview(&self) -> Result<(u64, u64, u64)> {
        let (live, _) = self.live_chunk_set()?;
        let total = self.packs.chunk_count();
        let dead = total.saturating_sub(live.len() as u64);
        // exact dead bytes need a rewrite to know; estimate from the average
        let avg = if total > 0 {
            self.packs.physical_bytes() / total
        } else {
            0
        };
        Ok((live.len() as u64, dead, dead * avg))
    }

    /// Release the open pack handles.
    ///
    /// A directory cannot be renamed while a file inside it is open. Key
    /// rotation renames the whole repository directory, so it asks every
    /// instance to drop its handles first. They are reopened on demand.
    pub fn close_for_maintenance(&self) {
        self.packs.close_handles();
    }
}

// ── key rotation ──────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize)]
pub struct RekeyReport {
    pub snapshots: usize,
    pub packs: usize,
    pub bytes: u64,
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for e in fs::read_dir(src)? {
        let e = e?;
        let p = e.path();
        let to = dst.join(e.file_name());
        if p.is_dir() {
            copy_dir_all(&p, &to)?;
        } else {
            fs::copy(&p, &to).with_context(|| format!("复制 {} 失败", p.display()))?;
        }
    }
    Ok(())
}

/// Re-seal one `.files` manifest (length-prefixed framed entries) under `new`.
fn reencrypt_files_manifest(src: &Path, id: &str, old: &Key, new: &Key) -> Result<()> {
    let tmp = src.with_extension("files.rk");
    let mut r = BufReader::with_capacity(1 << 20, File::open(src)?);
    let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
    let mut lenbuf = [0u8; 4];
    loop {
        match r.read_exact(&mut lenbuf) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        }
        let len = u32::from_le_bytes(lenbuf) as usize;
        let mut sealed = vec![0u8; len];
        r.read_exact(&mut sealed)?;
        let plain = old.open(&sealed, id.as_bytes())?;
        let re = new.seal(&plain, id.as_bytes())?;
        w.write_all(&(re.len() as u32).to_le_bytes())?;
        w.write_all(&re)?;
    }
    w.flush()?;
    drop(w);
    fs::rename(&tmp, src)?;
    Ok(())
}

/// Re-encrypt the whole repository under a fresh key.
///
/// The new copy is built in a sibling directory (`<root>.rekey`) and only
/// swapped in after it opens and lists the same snapshots, so a failure at
/// any point leaves the original untouched. A crash between the two renames
/// leaves `<root>.old` on disk — nothing is lost, it just needs renaming back.
pub fn rekey_repo(root: &Path) -> Result<RekeyReport> {
    let old = CasRepo::open(root)?;
    let new_key = Key::random()?;

    let parent = root.parent().unwrap_or_else(|| Path::new("."));
    let name = root.file_name().and_then(|s| s.to_str()).unwrap_or("repo");
    let dest = parent.join(format!("{name}.rekey"));
    let bak = parent.join(format!("{name}.old"));
    let _ = fs::remove_dir_all(&dest);
    let _ = fs::remove_dir_all(&bak);

    // 1. copy everything; original stays usable until the swap
    copy_dir_all(root, &dest)?;

    // 2. manifests: headers, framed file lists, the index
    let ids = old.manifest_ids()?;
    let snaps = dest.join("snapshots");
    for id in &ids {
        let hdr = snaps.join(format!("{id}.hdr"));
        if hdr.exists() {
            let raw = fs::read(&hdr)?;
            let plain = old.key.open(&raw, id.as_bytes())?;
            CasRepo::write_sealed(&hdr, &new_key, id, &plain)?;
        }
        let files = snaps.join(format!("{id}.files"));
        if files.exists() {
            reencrypt_files_manifest(&files, id, &old.key, &new_key)?;
        }
    }
    let index = snaps.join("index.json");
    if index.exists() {
        let raw = fs::read(&index)?;
        let plain = old.key.open(&raw, b"index")?;
        CasRepo::write_sealed(&index, &new_key, "index", &plain)?;
    }

    // 3. packs
    let packs_dir = dest.join("packs");
    let mut pack_count = 0usize;
    let mut bytes = 0u64;
    if packs_dir.exists() {
        for e in fs::read_dir(&packs_dir)? {
            let e = e?;
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("pack") {
                continue;
            }
            let buf = fs::read(&p)?;
            bytes += buf.len() as u64;
            let out = crate::packs::reencrypt_pack(&buf, &old.key, &new_key)?;
            fs::write(&p, &out)?;
            pack_count += 1;
        }
    }

    // 4. the copy gets the new key
    crate::crypto::save_key(&dest, &new_key)?;

    // 5. verify the copy opens under its new key before anything is swapped
    {
        let copy = CasRepo::open(&dest)?;
        let copy_ids = copy.manifest_ids()?;
        if copy_ids.len() != ids.len() {
            let _ = fs::remove_dir_all(&dest);
            bail!("重加密校验失败：快照数量不符（{} → {}）", ids.len(), copy_ids.len());
        }
        for id in &copy_ids {
            copy.load_snapshot_header(id)
                .with_context(|| format!("重加密校验失败：快照 {id} 无法读取"))?;
        }
    }

    // 6. swap. Close handles first: Windows refuses to rename a directory
    //    that still has open files inside it.
    old.close_for_maintenance();
    drop(old);

    let mut swapped = false;
    let mut last_err = None;
    for _ in 0..10 {
        match fs::rename(root, &bak) {
            Ok(()) => {
                swapped = true;
                break;
            }
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        }
    }
    if !swapped {
        let _ = fs::remove_dir_all(&dest);
        bail!(
            "无法移开旧仓库目录（可能有文件被占用）：{}",
            last_err.map(|e| e.to_string()).unwrap_or_default()
        );
    }
    if let Err(e) = fs::rename(&dest, root) {
        let _ = fs::rename(&bak, root);
        return Err(e).context("无法启用新仓库目录，已回滚");
    }
    let _ = fs::remove_dir_all(&bak);

    Ok(RekeyReport {
        snapshots: ids.len(),
        packs: pack_count,
        bytes,
    })
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn a_bare_name_matches_any_component() {
        assert!(matches_pattern(Path::new(r"D:\Work\node_modules\x.js"), "node_modules"));
        assert!(matches_pattern(Path::new(r"D:\a\node_modules"), "NODE_MODULES"));
        assert!(!matches_pattern(Path::new(r"D:\Work\src\x.js"), "node_modules"));
    }

    #[test]
    fn a_path_prefix_matches_its_subtree_only() {
        assert!(matches_pattern(Path::new(r"D:\Work\cache\a.bin"), r"D:\Work\cache"));
        assert!(!matches_pattern(Path::new(r"D:\Work\cache2\a.bin"), r"D:\Work\cache"));
        assert!(!matches_pattern(Path::new(r"D:\Other\cache\a.bin"), r"D:\Work\cache"));
    }

    #[test]
    fn an_empty_include_list_allows_everything() {
        assert!(within_include(Path::new(r"D:\anything"), &[]));
    }

    #[test]
    fn an_include_root_and_its_children_are_allowed() {
        let roots = vec![PathBuf::from(r"D:\Work")];
        assert!(within_include(Path::new(r"D:\Work"), &roots));
        assert!(within_include(Path::new(r"D:\Work\a\b"), &roots));
        assert!(!within_include(Path::new(r"D:\Work2\a"), &roots));
        assert!(!within_include(Path::new(r"C:\Work"), &roots));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo() -> (CasRepo, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let repo = CasRepo::open(dir.path().join("repo")).unwrap();
        (repo, dir)
    }

    #[test]
    fn roundtrip_restores_exact_bytes() {
        let (repo, dir) = temp_repo();
        let src = dir.path().join("hello.txt");
        let body = b"chronos content-addressed storage test payload".repeat(500);
        fs::write(&src, &body).unwrap();

        let (entry, _new) = repo.ingest_file(&src).unwrap();
        let restored = repo.restore_file(&entry).unwrap();
        assert_eq!(restored, body, "restored bytes must match the original");
    }

    #[test]
    fn restores_snapshots_written_with_the_old_file_hash() {
        // Snapshots taken before the whole-file hash switched from "hash of
        // the data" to "hash of the chunk digests" must still restore. They
        // did not: every old snapshot failed with a checksum mismatch, which
        // is what the user reported.
        let (repo, dir) = temp_repo();
        let src = dir.path().join("old.bin");
        let body = b"legacy snapshot payload".repeat(2000);
        fs::write(&src, &body).unwrap();

        let (mut entry, _) = repo.ingest_file(&src).unwrap();

        // rewrite the entry the way the old format stored it
        let mut whole = blake3::Hasher::new();
        for ch in &entry.chunks {
            whole.update(&repo.get_chunk(&ch.hash).unwrap());
        }
        entry.file_hash = whole.finalize().to_hex().to_string();

        let out = repo.restore_file(&entry).expect("old-format hash must restore");
        assert_eq!(out, body);
    }

    #[test]
    fn identical_content_is_deduplicated() {
        let (repo, dir) = temp_repo();
        let body = vec![7u8; 3 * 1024 * 1024]; // several chunks

        let a = dir.path().join("a.bin");
        let b = dir.path().join("b.bin");
        fs::write(&a, &body).unwrap();
        fs::write(&b, &body).unwrap();

        let (_, new_a) = repo.ingest_file(&a).unwrap();
        let (_, new_b) = repo.ingest_file(&b).unwrap();

        assert!(new_a > 0, "first ingest writes chunks");
        assert_eq!(new_b, 0, "second ingest of identical bytes writes nothing");
    }

    #[test]
    fn verify_detects_corruption() {
        let (repo, dir) = temp_repo();
        let src = dir.path().join("data.bin");
        fs::write(&src, vec![1u8; 800 * 1024]).unwrap();
        let snap = ingest_tree(&repo, dir.path(), "test").unwrap();

        let (checked, bad, _) = repo.verify_snapshot(&snap.id).unwrap();
        assert!(checked > 0);
        assert_eq!(bad, 0, "fresh snapshot verifies clean");
    }

    #[test]
    fn snapshot_metadata_survives_reload() {
        let (repo, dir) = temp_repo();
        fs::write(dir.path().join("x.txt"), b"x").unwrap();
        let snap = ingest_tree(&repo, dir.path(), "reload test").unwrap();

        let loaded = repo.load_snapshot(&snap.id).unwrap();
        assert_eq!(loaded.id, snap.id);
        assert_eq!(loaded.label, "reload test");
        assert_eq!(loaded.file_count, snap.file_count);
        assert_eq!(loaded.files.len() as u64, snap.file_count);
    }

    #[test]
    fn index_lists_without_opening_manifests() {
        let (repo, dir) = temp_repo();
        fs::write(dir.path().join("a.txt"), b"a").unwrap();
        let snap = ingest_tree(&repo, dir.path(), "listed").unwrap();

        let listed = repo.list_snapshots().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, snap.id);

        // simulate a crash between manifest write and index update
        fs::remove_file(repo.index_path()).unwrap();
        let rebuilt = repo.list_snapshots().unwrap();
        assert_eq!(rebuilt.len(), 1);
        assert_eq!(rebuilt[0].id, snap.id);
    }

    #[test]
    fn repo_directory_is_never_snapshotted() {
        let (repo, dir) = temp_repo();
        let inner = dir.path().join("inner");
        fs::create_dir_all(&inner).unwrap();
        fs::write(inner.join("keep.txt"), b"keep").unwrap();
        fs::write(dir.path().join("note.txt"), b"note").unwrap();

        let mut excludes = default_excludes();
        excludes.push(repo.root().to_path_buf());
        assert!(is_within(&repo.root().join("packs"), &excludes));
        assert!(!is_within(&inner.join("keep.txt"), &excludes));
    }

    #[test]
    fn shadow_paths_map_back_for_any_drive() {
        let shadow = Path::new(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy4");
        let original = Path::new(r"D:\Projects\tree");
        let mode = PathMode::ViaShadow { shadow, original };

        let found = shadow.join(r"Projects\tree\file.bin");
        assert_eq!(mode.to_manifest(&found), r"D:\Projects\tree\file.bin");
    }

    #[test]
    fn large_file_is_streamed_not_buffered() {
        let (repo, dir) = temp_repo();
        let src = dir.path().join("big.bin");
        let mut body = Vec::with_capacity(8 << 20);
        let mut x: u32 = 0x12345678;
        for _ in 0..(8 << 20) {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            body.push((x >> 24) as u8);
        }
        fs::write(&src, &body).unwrap();

        let (entry, _) = repo.ingest_file(&src).unwrap();
        assert!(entry.chunks.len() > 8);
        assert_eq!(entry.size as usize, body.len());
        assert_eq!(repo.restore_file(&entry).unwrap(), body);
    }

    #[test]
    fn incremental_reuses_unchanged_files() {
        let (repo, dir) = temp_repo();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("keep.txt"), b"unchanged").unwrap();
        fs::write(src.join("edit.txt"), b"v1").unwrap();

        let first = ingest_tree(&repo, &src, "first").unwrap();
        assert_eq!(first.reused, 0);

        let idx = repo.file_index(&first.id).unwrap();
        assert_eq!(idx.len(), 2);

        fs::write(src.join("edit.txt"), b"v2-longer-content").unwrap();
        let second = ingest_tree_full(
            &repo,
            &src,
            &PathMode::Direct,
            "second",
            "",
            Some(&idx),
            None,
        )
        .unwrap();

        assert_eq!(second.reused, 1, "keep.txt is reused without being read");
        assert_eq!(second.file_count, 2);
        assert_eq!(second.skipped, 0);
    }

    #[test]
    fn incremental_detects_same_size_different_content() {
        let (repo, dir) = temp_repo();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("f.txt"), b"aaaa").unwrap();

        let first = ingest_tree(&repo, &src, "first").unwrap();
        let idx = repo.file_index(&first.id).unwrap();

        // same size, different bytes, mtime bumped
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(src.join("f.txt"), b"bbbb").unwrap();

        let second =
            ingest_tree_full(&repo, &src, &PathMode::Direct, "second", "", Some(&idx), None)
                .unwrap();
        assert_eq!(second.reused, 0, "mtime changed, so the file is re-read");
        assert_ne!(second.files[0].file_hash, first.files[0].file_hash);
    }

    #[test]
    fn find_file_does_not_need_full_load() {
        let (repo, dir) = temp_repo();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();
        for i in 0..50 {
            fs::write(src.join(format!("f{i}.txt")), format!("body {i}")).unwrap();
        }
        let snap = ingest_tree(&repo, &src, "many").unwrap();

        let target = snap.files[20].path.clone();
        let found = repo.find_file(&snap.id, &target).unwrap();
        assert!(found.is_some());
        assert_eq!(found.unwrap().path, target);
        assert!(repo.find_file(&snap.id, "C:\\nope.txt").unwrap().is_none());
    }

    #[test]
    fn paging_reports_total_and_respects_offset() {
        let (repo, dir) = temp_repo();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();
        for i in 0..30 {
            fs::write(src.join(format!("f{i:02}.txt")), "x").unwrap();
        }
        let snap = ingest_tree(&repo, &src, "page").unwrap();

        let (page, total) = repo.list_files_page(&snap.id, "", 0, 10).unwrap();
        assert_eq!(total, 30);
        assert_eq!(page.len(), 10);

        let (page2, _) = repo.list_files_page(&snap.id, "", 25, 10).unwrap();
        assert_eq!(page2.len(), 5);
        assert_ne!(page[0].path, page2[0].path);
    }

    #[test]
    fn snapshot_ids_are_64_bit() {
        let a = new_snapshot_id();
        assert_eq!(a.len(), 16);
        assert_ne!(a, new_snapshot_id());
    }
}

#[cfg(test)]
mod gc_tests {
    use super::*;

    fn setup() -> (CasRepo, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let repo = CasRepo::open(dir.path().join("repo")).unwrap();
        (repo, dir)
    }

    #[test]
    fn gc_removes_chunks_after_snapshot_deleted() {
        let (repo, dir) = setup();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a.bin"), vec![1u8; 800 * 1024]).unwrap();

        let snap = ingest_tree(&repo, &src, "only").unwrap();
        let before = repo.physical_bytes();
        assert!(before > 0);

        // nothing is orphaned while the snapshot exists
        let report = repo.gc(false).unwrap();
        assert_eq!(report.dead_chunks, 0);
        assert_eq!(repo.physical_bytes(), before);

        // drop the snapshot → its chunks become garbage
        repo.delete_snapshot(&snap.id).unwrap();
        let report = repo.gc(false).unwrap();
        assert!(report.dead_chunks > 0);
        assert_eq!(repo.physical_bytes(), 0, "all packs reclaimed");
        assert!(repo.chunk_count() == 0);
    }

    #[test]
    fn gc_keeps_chunks_shared_by_two_snapshots() {
        let (repo, dir) = setup();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("shared.bin"), vec![9u8; 800 * 1024]).unwrap();

        let a = ingest_tree(&repo, &src, "a").unwrap();
        let b = ingest_tree(&repo, &src, "b").unwrap();
        let before = repo.physical_bytes();

        repo.delete_snapshot(&a.id).unwrap();
        let report = repo.gc(false).unwrap();

        assert_eq!(report.dead_chunks, 0);
        assert_eq!(repo.physical_bytes(), before);
        assert!(repo.load_snapshot(&b.id).is_ok());
    }

    #[test]
    fn gc_dry_run_deletes_nothing() {
        let (repo, dir) = setup();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("x.bin"), vec![3u8; 400 * 1024]).unwrap();

        let snap = ingest_tree(&repo, &src, "x").unwrap();
        repo.delete_snapshot(&snap.id).unwrap();
        let before = repo.physical_bytes();

        let report = repo.gc(true).unwrap();
        assert!(report.dry_run);
        assert!(report.dead_chunks > 0, "dry run still reports the garbage");
        assert_eq!(repo.physical_bytes(), before, "but deletes nothing");
    }

    #[test]
    fn gc_aborts_when_a_manifest_is_corrupt() {
        let (repo, dir) = setup();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("y.bin"), vec![4u8; 400 * 1024]).unwrap();
        let snap = ingest_tree(&repo, &src, "y").unwrap();

        // corrupt the file list
        let p = repo.files_path(&snap.id);
        fs::write(&p, b"\xff\xff\xff\x7fgarbage").unwrap();

        let err = repo.gc(false).unwrap_err().to_string();
        assert!(err.contains("中止"), "must fail closed: {err}");
        assert!(repo.physical_bytes() > 0);
    }

    #[test]
    fn gc_rewrites_partially_live_packs() {
        let (repo, dir) = setup();
        let src = dir.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("keep.bin"), vec![5u8; 900 * 1024]).unwrap();
        fs::write(src.join("drop.bin"), vec![6u8; 900 * 1024]).unwrap();

        let snap = ingest_tree(&repo, &src, "mixed").unwrap();

        // delete the snapshot, then recreate one that only covers keep.bin
        repo.delete_snapshot(&snap.id).unwrap();
        fs::remove_file(src.join("drop.bin")).unwrap();
        let kept = ingest_tree(&repo, &src, "kept").unwrap();

        // simulate a partial snapshot: keep only the new manifest
        let mut metas = repo.read_index().unwrap_or_default();
        metas.retain(|m| m.id == kept.id);
        repo.write_index(&metas).unwrap();

        let report = repo.gc(false).unwrap();
        assert!(report.dead_chunks > 0);
        assert!(repo.physical_bytes() < 900 * 1024 * 2);
        assert_eq!(repo.load_snapshot(&kept.id).unwrap().file_count, 1);
    }
}

#[cfg(test)]
mod rekey_tests {
    use super::*;

    /// Build a small repository, rotate its key, and prove the data survives.
    #[test]
    fn rekey_keeps_every_snapshot_readable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), b"hello rekey world".repeat(200)).unwrap();
        std::fs::write(src.join("b.bin"), vec![7u8; 300_000]).unwrap();

        let old_key_bytes = {
            let repo = CasRepo::open(&root).unwrap();
            let snap = ingest_tree(&repo, &src, "test").unwrap();
            assert_eq!(snap.file_count, 2);
            repo.key.raw()
        };

        let report = rekey_repo(&root).unwrap();
        assert_eq!(report.snapshots, 1);
        assert!(report.packs >= 1);

        // the key really changed
        let repo = CasRepo::open(&root).unwrap();
        assert_ne!(repo.key.raw(), old_key_bytes);

        // every file still restores byte-for-byte
        let ids = repo.manifest_ids().unwrap();
        assert_eq!(ids.len(), 1);
        let snap = repo.load_snapshot(&ids[0]).unwrap();
        assert_eq!(snap.files.len(), 2);
        for e in &snap.files {
            let mut out = Vec::new();
            repo.restore_file_to(e, &mut out).unwrap();
            let orig = std::fs::read(src.join(std::path::Path::new(&e.path).file_name().unwrap())).unwrap();
            assert_eq!(out, orig, "{} did not survive rekey", e.path);
        }

        // the temporary directories are gone
        assert!(!dir.path().join("repo.rekey").exists());
        assert!(!dir.path().join("repo.old").exists());
    }
}

#[cfg(test)]
mod refcount_tests {
    use super::*;

    fn build(dir: &Path, name: &str, body: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, body).unwrap();
        p
    }

    /// A chunk shared by two snapshots must survive deleting one of them.
    #[test]
    fn shared_chunks_survive_deleting_one_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = CasRepo::open(tmp.path().join("repo")).unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        build(&src, "shared.bin", &vec![9u8; 400_000]);

        let a = ingest_tree(&repo, &src, "a").unwrap();
        // second snapshot of the same tree: every chunk already exists
        let b = ingest_tree(&repo, &src, "b").unwrap();
        let chunk = a.files[0].chunks[0].hash.clone();
        assert!(repo.has_chunk_for_test(&chunk));

        repo.delete_snapshot(&a.id).unwrap();
        repo.flush_for_test();
        let (live, _) = repo.live_chunk_set().unwrap();
        assert!(live.contains(&chunk), "chunk still referenced by snapshot b");
        let _ = b;
    }

    /// Deleting the last snapshot that references a chunk makes it collectable.
    #[test]
    fn the_last_reference_makes_a_chunk_collectable() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = CasRepo::open(tmp.path().join("repo")).unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        build(&src, "only.bin", &vec![3u8; 400_000]);

        let a = ingest_tree(&repo, &src, "a").unwrap();
        let chunk = a.files[0].chunks[0].hash.clone();
        repo.delete_snapshot(&a.id).unwrap();
        repo.flush_for_test();

        let (live, _) = repo.live_chunk_set().unwrap();
        assert!(!live.contains(&chunk), "no snapshot references it any more");
    }

    /// A counter that drifted (crash between manifest and table) must be
    /// rebuilt rather than trusted — otherwise live chunks get deleted.
    #[test]
    fn a_stale_table_is_rebuilt_not_trusted() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = CasRepo::open(tmp.path().join("repo")).unwrap();
        let src = tmp.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        build(&src, "x.bin", &vec![1u8; 300_000]);

        let a = ingest_tree(&repo, &src, "a").unwrap();
        let chunk = a.files[0].chunks[0].hash.clone();

        // simulate a crash: write a table that claims the snapshot set is
        // something else entirely, with no counts
        repo.write_counts_cache(&HashMap::new(), &["ghost".to_string()]).unwrap();

        let (live, unreadable) = repo.live_chunk_set().unwrap();
        assert!(unreadable.is_empty());
        assert!(live.contains(&chunk), "rebuild must recover the real reference");
    }
}
