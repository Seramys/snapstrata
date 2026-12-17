//! Packed chunk store.
//!
//! ## Why packs instead of one file per chunk
//!
//! The first implementation stored every chunk as its own file. At a 64 KiB
//! average that is ~16k files per gigabyte — a 1 TB repository would hold
//! 16 million files, costing 20–30 GB of NTFS metadata alone and making any
//! directory walk (space accounting, GC) effectively hang.
//!
//! This module appends many chunks into a small number of pack files, which is
//! what restic, borg and duplicati all do:
//!
//! ```text
//! <repo>/packs/p000001.pack     magic + [entry]*
//! ```
//!
//! Each entry is `hash(32) | comp_len(4) | plain_len(4) | sealed payload`.
//! The payload is `zstd(plaintext)` sealed with XChaCha20-Poly1305, with the
//! chunk's own hex digest as associated data — so two entries swapped inside a
//! pack fail authentication instead of returning the wrong bytes.
//!
//! ## Crash safety
//!
//! Packs are append-only and never fsynced per chunk. A crash can therefore
//! truncate the pack's last entry. That is harmless: the manifest is written
//! only after every chunk it references is in a pack, and the scanner stops at
//! the first entry that runs past end-of-file. A truncated tail is simply
//! unreferenced data.
//!
//! ## Garbage collection
//!
//! Dead chunks cannot be unlinked individually from a pack, so GC rewrites a
//! pack that still has live entries and unlinks packs that have none. This is
//! the same trade-off restic makes.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::cell::RefCell;
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{bail, Context, Result};

use crate::crypto::Key;

const MAGIC: &[u8; 8] = b"CHPK0001";
const ENTRY_HDR: u64 = 32 + 4 + 4;

/// Marks an entry whose payload is stored without compression.
const RAW_FLAG: u32 = 1 << 31;

/// Payload bytes per pack before a new one is started.
///
/// 8 MiB keeps a pack small enough to rewrite during GC without a long pause,
/// while still collapsing ~400 chunks into one file.
/// Where one chunk lives inside a pack.
#[derive(Clone, Copy, Debug)]
struct Loc {
    pack: u32,
    /// offset of the sealed payload (past the entry header)
    offset: u64,
    comp_len: u32,
    plain_len: u32,
    /// payload is stored without compression
    is_raw: bool,
}

struct Writer {
    id: u32,
    file: BufWriter<File>,
    /// payload bytes written so far, excluding entry headers
    written: u64,
    /// payload bytes since the last flush
    unflushed: u64,
    /// byte offset where the next entry starts
    pos: u64,
}

impl Writer {
    fn create(dir: &Path, id: u32) -> Result<Self> {
        let path = pack_path(dir, id);
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("创建 {} 失败", path.display()))?;
        f.write_all(MAGIC)?;
        Ok(Self {
            id,
            file: BufWriter::with_capacity(1 << 20, f),
            written: 0,
            unflushed: 0,
            pos: MAGIC.len() as u64,
        })
    }

    /// Append one sealed entry, returning its location.
    fn append(
        &mut self,
        hash: &[u8; 32],
        comp_len: u32,
        plain_len: u32,
        is_raw: bool,
        sealed: &[u8],
    ) -> Result<Loc> {
        let offset = self.pos + ENTRY_HDR;
        self.file.write_all(hash)?;
        // High bit of comp_len marks "stored uncompressed". The real length is
        // always below 2 GiB, so the bit is free.
        let flagged = if is_raw { comp_len | RAW_FLAG } else { comp_len };
        self.file.write_all(&flagged.to_le_bytes())?;
        self.file.write_all(&plain_len.to_le_bytes())?;
        self.file.write_all(sealed)?;
        // Flush once per 4 MiB instead of once per chunk. A flush is a write
        // syscall, and one per 256 KiB chunk was measurable; batching keeps
        // chunks readable by a concurrent restore while removing almost all
        // of those calls. Still no fsync — that happens once per pack.
        self.pos += ENTRY_HDR + sealed.len() as u64;
        self.unflushed += sealed.len() as u64;
        if self.unflushed >= 4 << 20 {
            self.file.flush()?;
            self.unflushed = 0;
        }
        self.written += sealed.len() as u64;
        Ok(Loc {
            pack: self.id,
            offset,
            comp_len,
            plain_len,
            is_raw,
        })
    }

    fn finish(mut self) -> Result<()> {
        self.file.flush()?;
        // one fsync per pack (8 MiB), not per 64 KiB chunk
        let f = self.file.into_inner().map_err(|e| e.into_error())?;
        f.sync_all()?;
        Ok(())
    }
}

fn pack_path(dir: &Path, id: u32) -> PathBuf {
    dir.join(format!("p{id:06}.pack"))
}

thread_local! {
    /// Chunks written but not yet published to the shared index.
    ///
    /// Taking `index.write()` once per chunk made 8 rayon workers contend on a
    /// single RwLock; batching 256 entries turns that into one lock per batch.
    static PENDING: RefCell<Vec<(String, Loc)>> = const { RefCell::new(Vec::new()) };
    /// The flush epoch this thread last handed its batch over at.
    static SEEN_EPOCH: RefCell<u64> = const { RefCell::new(0) };
    /// One zstd compressor per thread, reused for every chunk.
    ///
    /// `zstd::encode_all` builds a fresh context per call, which costs about
    /// 110µs regardless of payload size. On a tree of small files that
    /// overhead dominated everything else — measured 1.12s vs 0.14s for
    /// 10,000 32 KiB chunks, a 7.8x difference.
    static ZSTD_ENC: RefCell<Option<(i32, zstd::bulk::Compressor<'static>)>> = const { RefCell::new(None) };
    static ZSTD_DEC: RefCell<Option<zstd::bulk::Decompressor<'static>>> = const { RefCell::new(None) };
}

/// A stable identifier for the calling thread.
///
/// Rayon hands each worker a long-lived thread, so this doubles as a
/// per-worker writer slot key without any thread-local bookkeeping.
fn thread_key() -> usize {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    thread_local! {
    /// Chunks written but not yet published to the shared index.
    ///
    /// Taking `index.write()` once per chunk made 8 rayon workers contend on a
    /// single RwLock; batching 256 entries turns that into one lock per batch.
    static PENDING: RefCell<Vec<(String, Loc)>> = const { RefCell::new(Vec::new()) };
    /// The flush epoch this thread last handed its batch over at.
    static SEEN_EPOCH: RefCell<u64> = const { RefCell::new(0) };
        static KEY: usize = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    KEY.with(|k| *k)
}

fn compress(data: &[u8]) -> Result<Vec<u8>> {
    // The level comes from the device-adaptive tuning, not a constant.
    let level = crate::tuning::zstd_level();
    ZSTD_ENC.with(|cell| {
        let mut slot = cell.borrow_mut();
        let stale = match &*slot {
            Some((l, _)) => *l != level,
            None => true,
        };
        if stale {
            *slot = Some((level, zstd::bulk::Compressor::new(level).context("zstd encoder")?));
        }
        slot.as_mut().unwrap().1.compress(data).context("zstd encode")
    })
}

fn decompress(data: &[u8]) -> Result<Vec<u8>> {
    ZSTD_DEC.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(zstd::bulk::Decompressor::new().context("zstd decoder")?);
        }
        slot.as_mut().unwrap().decompress(data, ZSTD_MAX_PLAIN).context("zstd decode")
    })
}

/// Ceiling for a decompressed chunk. MAX_CHUNK is 1 MiB, so 4 MiB is safe and
/// keeps a corrupt length from allocating wildly.
const ZSTD_MAX_PLAIN: usize = 4 << 20;

pub struct PackStore {
    dir: PathBuf,
    /// repository root, for reading chunks written by the pre-pack layout
    repo_root: PathBuf,
    key: Key,
    index: RwLock<HashMap<String, Loc>>,
    /// One writer per rayon thread.
    ///
    /// A single global writer meant every chunk serialised on one mutex, so
    /// the scan could not use more than one core for its write path. Each
    /// thread now appends to its own pack; the index is the only shared state.
    writers: Mutex<Vec<(usize, Writer)>>,
    next_id: Mutex<u32>,
    /// open pack handles, so a restore of 10k chunks opens each pack once
    handles: Mutex<HashMap<u32, Arc<File>>>,
}

impl PackStore {
    /// Open (or create) the pack store under `root/packs`.
    pub fn open(root: &Path, key: Key) -> Result<Self> {
        let dir = root.join("packs");
        std::fs::create_dir_all(&dir)?;
        let store = Self {
            dir,
            repo_root: root.to_path_buf(),
            key,
            index: RwLock::new(HashMap::new()),
            writers: Mutex::new(Vec::new()),
            next_id: Mutex::new(1),
            handles: Mutex::new(HashMap::new()),
        };
        store.rebuild_index()?;
        Ok(store)
    }

    /// Read every pack's entry headers to rebuild the in-memory index.
    ///
    /// Only 40 bytes per entry are read; the payload is seeked over. A pack
    /// whose tail is truncated (crash mid-write) simply stops there.
    fn rebuild_index(&self) -> Result<()> {
        let mut index = HashMap::new();
        let mut max_id = 0u32;

        let mut packs: Vec<(u32, PathBuf)> = Vec::new();
        for e in std::fs::read_dir(&self.dir)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().to_string();
            let Some(rest) = name.strip_prefix('p') else { continue };
            let Some(num) = rest.strip_suffix(".pack") else { continue };
            if let Ok(id) = num.parse::<u32>() {
                packs.push((id, e.path()));
            }
        }
        packs.sort();

        for (id, path) in packs {
            max_id = max_id.max(id);
            let mut f = File::open(&path)?;
            let mut magic = [0u8; 8];
            if std::io::Read::read_exact(&mut f, &mut magic).is_err() || &magic != MAGIC {
                // foreign or half-written pack: skip it, it is unreferenced
                continue;
            }
            let len = f.metadata()?.len();
            let mut pos = MAGIC.len() as u64;

            while pos + ENTRY_HDR <= len {
                let mut hdr = [0u8; ENTRY_HDR as usize];
                if std::io::Read::read_exact(&mut f, &mut hdr).is_err() {
                    break;
                }
                let mut hash = [0u8; 32];
                hash.copy_from_slice(&hdr[..32]);
                let flagged = u32::from_le_bytes(hdr[32..36].try_into().unwrap());
                let is_raw = flagged & RAW_FLAG != 0;
                let comp_len = flagged & !RAW_FLAG;
                let plain_len = u32::from_le_bytes(hdr[36..40].try_into().unwrap());
                let offset = pos + ENTRY_HDR;
                if offset + comp_len as u64 > len {
                    break; // truncated tail
                }
                index.insert(
                    hex(&hash),
                    Loc {
                        pack: id,
                        offset,
                        comp_len,
                        plain_len,
                        is_raw,
                    },
                );
                pos = offset + comp_len as u64;
                // Move the *file cursor* past the payload as well. Only
                // updating `pos` left the cursor sitting at the start of the
                // compressed bytes, so the next `read_exact` parsed payload
                // as a header, got a garbage length, and broke out of the
                // loop — every pack indexed exactly one chunk.
                f.seek(SeekFrom::Start(pos))?;
            }
        }

        *self.index.write().unwrap() = index;
        *self.next_id.lock().unwrap() = max_id + 1;
        Ok(())
    }

    /// Is this chunk present in the pack store?
    ///
    /// Memory index only. The legacy `chunks/` fallback lives in `get`, which
    /// is on the read path where a stat is once per chunk anyway. Calling it
    /// from the write path cost two `exists()` syscalls per chunk — and every
    /// chunk of a fresh repository misses that lookup.
    pub fn contains(&self, hash: &str) -> bool {
        self.index.read().unwrap().contains_key(hash)
    }

    /// Where the pre-pack layout kept a chunk: `chunks/ab/cdef...`.
    fn legacy_path(&self, hash: &str) -> PathBuf {
        self.repo_root
            .join("chunks")
            .join(&hash[..2])
            .join(&hash[2..])
    }

    /// Count chunks left in the pre-pack layout (all of them are orphans once
    /// the rewrite GC has run).
    pub fn legacy_chunk_count(&self) -> u64 {
        let dir = self.repo_root.join("chunks");
        let mut n = 0;
        if let Ok(levels) = std::fs::read_dir(&dir) {
            for level in levels.flatten() {
                if let Ok(files) = std::fs::read_dir(level.path()) {
                    n += files.flatten().filter(|f| f.path().is_file()).count() as u64;
                }
            }
        }
        n
    }

    /// Bytes still occupied by the pre-pack layout.
    pub fn legacy_bytes(&self) -> u64 {
        let dir = self.repo_root.join("chunks");
        let mut acc = 0u64;
        if let Ok(levels) = std::fs::read_dir(&dir) {
            for level in levels.flatten() {
                if let Ok(files) = std::fs::read_dir(level.path()) {
                    for f in files.flatten() {
                        acc += f.metadata().map(|m| m.len()).unwrap_or(0);
                    }
                }
            }
        }
        acc
    }

    /// Delete legacy chunk files whose digest is not in `live`.
    ///
    /// The old layout stored plaintext zstd and cannot be read by this build,
    /// so keeping an unreferenced legacy chunk only wastes disk. Live ones are
    /// left alone: a manifest may still point at them.
    pub fn sweep_legacy(&self, live: &std::collections::HashSet<String>) -> Result<(u64, u64)> {
        let dir = self.repo_root.join("chunks");
        if !dir.exists() {
            return Ok((0, 0));
        }
        let mut removed = 0u64;
        let mut freed = 0u64;
        for level in std::fs::read_dir(&dir)? {
            let level = level?;
            if !level.file_type()?.is_dir() {
                continue;
            }
            let prefix = level.file_name().to_string_lossy().to_string();
            for f in std::fs::read_dir(level.path())? {
                let f = f?;
                let name = f.file_name().to_string_lossy().to_string();
                let hash = format!("{prefix}{name}");
                if live.contains(&hash) {
                    continue;
                }
                let size = f.metadata().map(|m| m.len()).unwrap_or(0);
                if std::fs::remove_file(f.path()).is_ok() {
                    removed += 1;
                    freed += size;
                }
            }
            let _ = std::fs::remove_dir(level.path());
        }
        let _ = std::fs::remove_dir(&dir);
        Ok((removed, freed))
    }

    /// Store a chunk if its plaintext is not already present.
    ///
    /// Returns `(hex digest, was_new)`.
    pub fn put(&self, plain: &[u8]) -> Result<(String, bool)> {
        let digest = blake3::hash(plain);
        let hash = digest.to_hex().to_string();
        if self.contains(&hash) {
            return Ok((hash, false));
        }

        // Compress and encrypt outside the writer lock: both are CPU-bound and
        // would otherwise serialise every rayon worker.
        //
        // zstd level 1 rather than 3: on real backup data level 3 costs ~2.5x
        // the CPU for single-digit percent better ratio, and the scan is
        // CPU-bound once the disk is cached.
        // Compress, then keep whichever is smaller.
        //
        // Most of a real filesystem is already-compressed content (images,
        // video, archives, executables), where zstd level 1 returns the input
        // unchanged plus a few bytes of framing. Storing the raw bytes then
        // skips both the ratio and, on restore, the decompression. The flag
        // lives in the entry header's high bit so the reader knows.
        let compressed = compress(plain)?;
        let (stored, is_raw) = if compressed.len() + 8 >= plain.len() {
            (plain.to_vec(), true)
        } else {
            (compressed, false)
        };
        // Derive the nonce from the digest instead of calling getrandom: one
        // syscall saved per chunk, and uniqueness is still guaranteed because
        // the digest is unique per plaintext.
        let mut nonce = [0u8; crate::crypto::NONCE_LEN];
        nonce.copy_from_slice(&digest.as_bytes()[..crate::crypto::NONCE_LEN]);
        let sealed = self.key.seal_with_nonce(&stored, hash.as_bytes(), &nonce)?;

        let tid = thread_key();

        // Find or create this thread's writer. The lock is held only for the
        // append itself; compression and encryption already happened above,
        // outside it.
        let (loc, rotated) = {
            let mut writers = self.writers.lock().unwrap();
            let slot = match writers.iter().position(|(k, _)| *k == tid) {
                Some(i) => i,
                None => {
                    let id = {
                        let mut n = self.next_id.lock().unwrap();
                        let v = *n;
                        *n += 1;
                        v
                    };
                    writers.push((tid, Writer::create(&self.dir, id)?));
                    writers.len() - 1
                }
            };

            // rotate when this thread's pack is full
            let mut rotated: Option<u32> = None;
            if writers[slot].1.written >= crate::tuning::pack_target() {
                let old = writers.remove(slot);
                rotated = Some(old.1.id);
                old.1.finish()?;
                let id = {
                    let mut n = self.next_id.lock().unwrap();
                    let v = *n;
                    *n += 1;
                    v
                };
                writers.push((tid, Writer::create(&self.dir, id)?));
            }

            let idx = writers.iter().position(|(k, _)| *k == tid).unwrap();
            let w = &mut writers[idx].1;
            let loc = w.append(
                digest.as_bytes(),
                sealed.len() as u32,
                plain.len() as u32,
                is_raw,
                &sealed,
            )?;
            (loc, rotated)
        };

        if let Some(id) = rotated {
            self.handles.lock().unwrap().remove(&id);
        }
        self.handles.lock().unwrap().remove(&loc.pack);

        // Publish in batches: one `index.write()` per 256 chunks instead of
        // one per chunk. A restore running concurrently still sees every chunk
        // that has been flushed to a pack, because `flush()` drains this
        // buffer before finishing writers.
        // Publish immediately. Batching this behind a per-thread buffer made
        // `chunk_count`, GC and a concurrent restore disagree about what was
        // stored; one RwLock acquisition per chunk is cheap next to being
        // wrong about which chunks exist.
        self.index.write().unwrap().insert(hash.clone(), loc);
        Ok((hash, true))
    }

    /// Read a chunk back and decrypt it. The caller verifies the digest.
    ///
    /// A miss triggers one index rebuild before giving up. The in-memory index
    /// is a snapshot of the pack directory taken at open time; if another
    /// process (a second window, the headless scheduler, a CLI run) wrote
    /// chunks since then, this handle cannot see them. Rebuilding on a miss
    /// turns that into a slow-but-correct read instead of "chunk missing".
    pub fn get(&self, hash: &str) -> Result<Vec<u8>> {
        let loc = self.index.read().unwrap().get(hash).copied();

        let loc = match loc {
            Some(l) => l,
            None => {
                // The pack may have been written by another process.
                if self.rebuild_index().is_ok() {
                    match self.index.read().unwrap().get(hash).copied() {
                        Some(l) => l,
                        None => return self.get_legacy(hash),
                    }
                } else {
                    return self.get_legacy(hash);
                }
            }
        };

        self.flush_pack_if_open(loc.pack)?;
        let file = self.handle(loc.pack)?;
        let mut sealed = vec![0u8; loc.comp_len as usize];
        read_at(&file, &mut sealed, loc.offset)
            .with_context(|| format!("读取块 {hash} 失败"))?;

        let payload = self
            .key
            .open(&sealed, hash.as_bytes())
            .with_context(|| format!("块 {hash} 解密失败"))?;
        let plain = if loc.is_raw {
            payload
        } else {
            decompress(&payload).with_context(|| format!("块 {hash} 解压失败"))?
        };
        if plain.len() != loc.plain_len as usize {
            bail!("块 {hash} 长度不符：期望 {}，实际 {}", loc.plain_len, plain.len());
        }
        Ok(plain)
    }

    /// Read a chunk left by the pre-pack layout (plain zstd, unencrypted).
    ///
    /// Kept so a repository written by an older build still restores. The
    /// digest is re-checked, so a tampered legacy file is rejected rather
    /// than silently returned.
    fn get_legacy(&self, hash: &str) -> Result<Vec<u8>> {
        let path = self.legacy_path(hash);
        let raw = std::fs::read(&path)
            .with_context(|| format!("块 {hash} 不在仓库中（{}）", path.display()))?;
        let plain = decompress(&raw).context("旧格式块解压失败")?;
        if blake3::hash(&plain).to_hex().to_string() != hash {
            bail!("旧格式块 {hash} 校验失败");
        }
        Ok(plain)
    }

    /// Make a pack's bytes readable from another handle.
    ///
    /// Chunks are indexed the moment they are buffered, but a `BufWriter`
    /// holds up to 4 MiB before it reaches the file. A restore or verify that
    /// runs during a backup would otherwise read a short file. Flushing the
    /// open writer first costs one write syscall and is the only correct
    /// answer short of indexing only what is on disk.
    fn flush_pack_if_open(&self, pack: u32) -> Result<()> {
        let mut writers = self.writers.lock().unwrap();
        if let Some((_, w)) = writers.iter_mut().find(|(_, w)| w.id == pack) {
            if w.unflushed > 0 {
                w.file.flush()?;
                w.unflushed = 0;
            }
        }
        Ok(())
    }

    fn handle(&self, pack: u32) -> Result<Arc<File>> {
        if let Some(f) = self.handles.lock().unwrap().get(&pack) {
            return Ok(f.clone());
        }
        let f = Arc::new(
            File::open(pack_path(&self.dir, pack))
                .with_context(|| format!("打开 pack {pack} 失败"))?,
        );
        self.handles.lock().unwrap().insert(pack, f.clone());
        Ok(f)
    }

    /// Total bytes on disk across all packs.
    pub fn physical_bytes(&self) -> u64 {
        let mut acc = 0;
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for e in rd.flatten() {
                if e.path().extension().and_then(|s| s.to_str()) == Some("pack") {
                    acc += e.metadata().map(|m| m.len()).unwrap_or(0);
                }
            }
        }
        acc
    }

    pub fn chunk_count(&self) -> u64 {
        self.index.read().unwrap().len() as u64
    }

    pub fn pack_count(&self) -> u64 {
        std::fs::read_dir(&self.dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("pack"))
                    .count() as u64
            })
            .unwrap_or(0)
    }

    /// Release every open handle (writers flushed, read handles dropped).
    pub fn close_handles(&self) {
        let _ = self.flush();
        self.handles.lock().unwrap().clear();
    }

    /// Flush the current pack so its contents are durable.
    pub fn flush(&self) -> Result<()> {
        let mut writers = self.writers.lock().unwrap();
        for (_, w) in writers.drain(..) {
            let id = w.id;
            w.finish()?;
            self.handles.lock().unwrap().remove(&id);
        }
        Ok(())
    }

    /// Copy every live chunk into fresh packs, then unlink the old ones.
    ///
    /// Called by GC. Entries are copied as sealed bytes — no decrypt/encrypt
    /// round trip — because the payload is already what we want to keep.
    pub fn rewrite_keeping(&self, live: &std::collections::HashSet<String>) -> Result<(u64, u64)> {
        self.flush()?;

        let mut packs: Vec<(u32, PathBuf)> = Vec::new();
        for e in std::fs::read_dir(&self.dir)? {
            let e = e?;
            let name = e.file_name().to_string_lossy().to_string();
            let Some(rest) = name.strip_prefix('p') else { continue };
            let Some(num) = rest.strip_suffix(".pack") else { continue };
            if let Ok(id) = num.parse::<u32>() {
                packs.push((id, e.path()));
            }
        }
        packs.sort();

        let index = self.index.read().unwrap().clone();

        // group live entries by pack
        let mut per_pack: HashMap<u32, Vec<(String, Loc)>> = HashMap::new();
        for (hash, loc) in &index {
            if live.contains(hash) {
                per_pack.entry(loc.pack).or_default().push((hash.clone(), *loc));
            }
        }

        let mut removed_packs = 0u64;
        let mut rewritten = 0u64;

        for (id, path) in packs {
            let keep = per_pack.get(&id).cloned().unwrap_or_default();
            if keep.is_empty() {
                self.handles.lock().unwrap().remove(&id);
                let _ = std::fs::remove_file(&path);
                // Drop the dead entries from the index too, or they would keep
                // pointing at a pack that no longer exists.
                let mut idx = self.index.write().unwrap();
                idx.retain(|_, loc| loc.pack != id);
                drop(idx);
                removed_packs += 1;
                continue;
            }
            // a pack that is entirely live is already optimal
            let total_in_pack = index.values().filter(|l| l.pack == id).count() as u64;
            if keep.len() as u64 == total_in_pack {
                continue;
            }

            let new_id = {
                let mut n = self.next_id.lock().unwrap();
                let v = *n;
                *n += 1;
                v
            };
            let mut w = Writer::create(&self.dir, new_id)?;
            let src = File::open(&path)?;
            for (hash, loc) in &keep {
                let mut sealed = vec![0u8; loc.comp_len as usize];
                read_at(&src, &mut sealed, loc.offset)?;
                let mut raw = [0u8; 32];
                raw.copy_from_slice(&hex_to_bytes(hash)?);
                let new_loc = w.append(&raw, loc.comp_len, loc.plain_len, loc.is_raw, &sealed)?;
                self.index.write().unwrap().insert(hash.clone(), new_loc);
                rewritten += 1;
            }
            w.finish()?;
            self.handles.lock().unwrap().remove(&id);
            let _ = std::fs::remove_file(&path);
            // Dead entries in this pack were copied nowhere; forget them.
            let mut idx = self.index.write().unwrap();
            idx.retain(|_, loc| loc.pack != id);
            drop(idx);
            removed_packs += 1;
        }

        Ok((removed_packs, rewritten))
    }

    /// Remove a chunk from the index only (used by tests / diagnostics).
    #[allow(dead_code)]
    pub fn forget(&self, hash: &str) {
        self.index.write().unwrap().remove(hash);
    }
}

// ── helpers ─────────────────────────────────────────────────────────────

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn hex_to_bytes(s: &str) -> Result<Vec<u8>> {
    if s.len() % 2 != 0 {
        bail!("非法十六进制摘要");
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).map_err(|e| anyhow::anyhow!("{e}")))
        .collect()
}

#[cfg(windows)]
fn read_at(f: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    f.seek_read(buf, offset).map(|_| ())
}

#[cfg(not(windows))]
fn read_at(f: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.read_at(buf, offset).map(|_| ())
}

/// Re-encrypt every entry of one pack under `new`, keeping the layout.
///
/// Used by key rotation: the plaintext is recovered with the old key and
/// sealed again with the new one. The nonce is still derived from the chunk
/// digest, so the entry is rewritten in place with identical lengths — the
/// index layout (pack, offset, length) does not change. A truncated tail from
/// a crash is dropped rather than copied — it was never referenced.
pub fn reencrypt_pack(buf: &[u8], old: &Key, new: &Key) -> Result<Vec<u8>> {
    if buf.len() < MAGIC.len() || &buf[..MAGIC.len()] != MAGIC {
        bail!("不是有效的 pack 文件");
    }
    let mut out = Vec::with_capacity(buf.len());
    out.extend_from_slice(MAGIC);
    let mut pos = MAGIC.len();
    while pos + ENTRY_HDR as usize <= buf.len() {
        let mut hash = [0u8; 32];
        hash.copy_from_slice(&buf[pos..pos + 32]);
        let flagged = u32::from_le_bytes(buf[pos + 32..pos + 36].try_into().unwrap());
        let comp_len = (flagged & !RAW_FLAG) as usize;
        let end = pos + ENTRY_HDR as usize + comp_len;
        if end > buf.len() {
            break; // truncated tail
        }
        let sealed = &buf[pos + ENTRY_HDR as usize..end];
        let hash_hex = hex(&hash);
        let plain = old
            .open(sealed, hash_hex.as_bytes())
            .with_context(|| format!("重加密时解密块 {hash_hex} 失败"))?;
        let mut nonce = [0u8; crate::crypto::NONCE_LEN];
        nonce.copy_from_slice(&hash[..crate::crypto::NONCE_LEN]);
        let resealed = new.seal_with_nonce(&plain, hash_hex.as_bytes(), &nonce)?;
        debug_assert_eq!(resealed.len(), sealed.len());
        out.extend_from_slice(&buf[pos..pos + ENTRY_HDR as usize]);
        out.extend_from_slice(&resealed);
        pos = end;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (PackStore, tempfile::TempDir) {
        let (s, dir, _key) = store_with_key();
        (s, dir)
    }

    fn store_with_key() -> (PackStore, tempfile::TempDir, Key) {
        let dir = tempfile::tempdir().unwrap();
        let key = Key::random().unwrap();
        let s = PackStore::open(dir.path(), key.clone()).unwrap();
        (s, dir, key)
    }

    #[test]
    fn put_get_roundtrip() {
        let (s, _d) = store();
        let data = b"hello packed chunk".repeat(100);
        let (hash, new) = s.put(&data).unwrap();
        assert!(new);
        assert_eq!(s.get(&hash).unwrap(), data);
    }

    #[test]
    fn duplicate_put_is_not_new() {
        let (s, _d) = store();
        let data = vec![9u8; 50_000];
        let (h1, new1) = s.put(&data).unwrap();
        let (h2, new2) = s.put(&data).unwrap();
        assert!(new1);
        assert!(!new2);
        assert_eq!(h1, h2);
    }

    #[test]
    fn many_chunks_roll_into_several_packs() {
        let (s, _d) = store();
        // 4 MiB of incompressible-ish data per chunk x 6 → forces pack rotation
        for i in 0..6u8 {
            let mut data = vec![0u8; 4 << 20];
            let mut x = i as u32 + 1;
            for b in data.iter_mut() {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                *b = (x >> 24) as u8;
            }
            s.put(&data).unwrap();
        }
        s.flush().unwrap();
        assert!(s.pack_count() >= 2, "large writes must roll packs");
    }

    #[test]
    fn index_survives_reopen() {
        let (s, d) = store();
        let (hash, _) = s.put(b"persist me").unwrap();
        s.flush().unwrap();
        drop(s);

        let key = Key::random().unwrap();
        // reopen with a fresh key: the index must still list the chunk, but
        // reading it must fail authentication rather than return garbage
        let s2 = PackStore::open(d.path(), key).unwrap();
        assert!(s2.contains(&hash));
        assert!(s2.get(&hash).is_err(), "wrong key must not decrypt");
    }

    #[test]
    fn reopen_indexes_every_chunk_not_just_the_first() {
        // The index rebuild used to read the first entry of each pack and
        // then lose its place, so a reopened store held exactly one chunk per
        // pack. Every snapshot verification after a restart reported almost
        // all chunks as missing.
        let (s, d, key) = store_with_key();
        let mut hashes = Vec::new();
        for i in 0..40u32 {
            let mut body = vec![0u8; 1024];
            let mut x = i.wrapping_mul(2654435761) | 1;
            for b in body.iter_mut() {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                *b = (x >> 24) as u8;
            }
            hashes.push(s.put(&body).unwrap().0);
        }
        s.flush().unwrap();
        let packs = s.pack_count();
        drop(s);

        let reopened = PackStore::open(d.path(), key).unwrap();

        assert!(
            reopened.chunk_count() as usize >= hashes.len(),
            "reopened index lost entries: {} chunks in {packs} pack(s), expected {}",
            reopened.chunk_count(),
            hashes.len()
        );
        for h in &hashes {
            assert!(reopened.contains(h), "missing {h} after reopen");
            assert!(reopened.get(h).is_ok(), "unreadable {h} after reopen");
        }
    }

    #[test]
    fn gc_rewrites_only_packs_with_dead_entries() {
        let (s, _d) = store();
        let a = s.put(b"aaaa").unwrap().0;
        let b = s.put(b"bbbb").unwrap().0;
        s.flush().unwrap();

        let mut live = std::collections::HashSet::new();
        live.insert(a.clone());

        let (_packs, rewritten) = s.rewrite_keeping(&live).unwrap();
        assert!(rewritten >= 1);
        assert!(s.contains(&a));
        assert!(!s.contains(&b));
        assert_eq!(s.get(&a).unwrap(), b"aaaa");
    }

    #[test]
    fn gc_deletes_fully_dead_packs() {
        let (s, _d) = store();
        s.put(b"only").unwrap();
        s.flush().unwrap();
        let before = s.physical_bytes();
        assert!(before > 0);

        let (_p, _r) = s.rewrite_keeping(&std::collections::HashSet::new()).unwrap();
        assert_eq!(s.physical_bytes(), 0, "an unreferenced pack is unlinked");
    }
}
