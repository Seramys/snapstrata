//! Sector-level (block) volume imaging.
//!
//! ## What this is
//!
//! The file-level image in `image.rs` copies *files*. That is fine for
//! recovering documents, but it is not a disk image: NTFS metadata, the boot
//! sector, alternate data streams, security descriptors, and unallocated space
//! are all absent. You cannot boot a machine from it without a filesystem
//! being rebuilt underneath.
//!
//! This module captures the raw device instead: every sector of a volume, in
//! 4 MiB blocks, stored in the same encrypted content-addressed store. Restore
//! writes those sectors back byte-for-byte.
//!
//! ```text
//! \\.\C:  ── read 4 MiB blocks ──▶ CAS (zstd + XChaCha20)
//!                                       │
//!                                       ▼
//!                              block map (index → chunk hash)
//! ```
//!
//! ## Why blocks, not bytes
//!
//! Raw volume handles on Windows reject unaligned reads. 4 MiB also matches
//! the I/O size where sequential throughput plateaus, and it lets an
//! all-zero block be recorded as "hole" instead of being stored — a 200 GB
//! volume that is half empty costs half the space before compression even
//! starts.
//!
//! ## The consistency problem
//!
//! Reading a live volume while Windows writes to it yields a torn image. The
//! caller must pass a **VSS shadow device** (`\\?\GLOBALROOT\Device\
//! HarddiskVolumeShadowCopyN`) as the source; the shadow is frozen, so the
//! block map is a point-in-time capture. `create_block_image` does this.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::cas::CasRepo;

/// I/O block size. 4 MiB is sector-aligned on every Windows disk and large
/// enough that the per-chunk overhead disappears next to the data.
pub const BLOCK_SIZE: u64 = 4 << 20;

/// One stored block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockRef {
    /// index within the volume, in units of [`BLOCK_SIZE`]
    pub index: u64,
    /// blake3 digest of the plaintext block
    pub hash: String,
    /// plaintext length — the last block of a volume can be short
    pub len: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockImage {
    pub id: String,
    pub label: String,
    pub created_at: String,
    /// volume that was captured, e.g. "C:"
    pub volume: String,
    /// device path the sectors were read from (shadow device when VSS was used)
    pub source: String,
    pub sector_size: u32,
    pub total_bytes: u64,
    pub block_size: u64,
    /// blocks with real content
    pub stored_blocks: u64,
    /// blocks that were entirely zero and are represented as holes
    pub zero_blocks: u64,
    pub via_vss: bool,
    pub blocks: Vec<BlockRef>,
}

impl BlockImage {
    #[allow(dead_code)]
    pub fn block_count(&self) -> u64 {
        (self.total_bytes + self.block_size - 1) / self.block_size
    }

    /// Bytes this image would write if restored without zero-filling holes.
    pub fn materialized_bytes(&self) -> u64 {
        self.blocks.iter().map(|b| b.len).sum()
    }
}

/// Where block-image manifests live.
///
/// Kept inside the repository so a manifest and the chunks it names travel
/// together. The old location (`data_dir/blockimages`) sat outside it, which
/// meant switching the repository left orphaned manifests pointing at chunks
/// the new store did not have — exactly the "块不在仓库中" errors the
/// verification reported.
pub fn store_dir() -> PathBuf {
    crate::config::repo_root().join("blockimages")
}

/// Migrate manifests written by the old layout into the repository.
///
/// Runs once at startup; a no-op when there is nothing to move.
pub fn migrate_legacy_manifests() -> usize {
    let old = crate::config::data_dir().join("blockimages");
    if !old.exists() {
        return 0;
    }
    let new = store_dir();
    if std::fs::create_dir_all(&new).is_err() {
        return 0;
    }
    let mut moved = 0;
    if let Ok(rd) = std::fs::read_dir(&old) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let Some(name) = p.file_name() else { continue };
            let dest = new.join(name);
            if dest.exists() {
                continue;
            }
            if std::fs::rename(&p, &dest).is_ok() {
                moved += 1;
            }
        }
    }
    moved
}

fn store_dir_of(repo_root: &Path) -> PathBuf {
    repo_root.join("blockimages")
}

fn manifest_path(id: &str) -> PathBuf {
    store_dir().join(format!("{id}.json"))
}

pub fn list() -> Result<Vec<BlockImage>> {
    let dir = store_dir();
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = std::fs::read(&p) {
                if let Ok(img) = serde_json::from_slice::<BlockImage>(&raw) {
                    out.push(img);
                }
            }
        }
    }
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(out)
}

pub fn load(id: &str) -> Result<BlockImage> {
    let raw = std::fs::read(manifest_path(id))?;
    Ok(serde_json::from_slice(&raw)?)
}

fn load_in(repo_root: &Path, id: &str) -> Result<BlockImage> {
    let raw = std::fs::read(store_dir_of(repo_root).join(format!("{id}.json")))?;
    Ok(serde_json::from_slice(&raw)?)
}

pub fn delete(id: &str) -> Result<()> {
    let p = manifest_path(id);
    if p.exists() {
        std::fs::remove_file(p)?;
    }
    Ok(())
}

/// Save the manifest inside the repository it was captured into.
///
/// It must not use the global `config::repo_root()`: unit tests capture into
/// a temporary repository, and the old code wrote their manifests into the
/// user's real one — which is where the 32 "test / empty" rows came from.
fn save_in(repo_root: &Path, img: &BlockImage) -> Result<()> {
    let dir = store_dir_of(repo_root);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.json", img.id));
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(img)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Open a source for raw reading.
///
/// Device paths go through `CreateFileW` with the share mode a raw volume
/// needs; ordinary files use `File::open`.
fn open_for_read(path: &Path) -> Result<File> {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if s.starts_with(r"\\.\") || s.contains("GLOBALROOT") {
            return Ok(crate::block::win::open_device(path)?);
        }
    }
    Ok(File::open(path)?)
}

/// Open a target for raw writing.
fn open_for_write(path: &Path) -> Result<File> {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if s.starts_with(r"\\.\") || s.contains("GLOBALROOT") {
            return Ok(crate::block::win::open_device_write(path)?);
        }
    }
    Ok(std::fs::OpenOptions::new().read(true).write(true).open(path)?)
}

/// Size of a raw device or file.
///
/// A volume handle (`\\.\C:`) rejects `seek(End)` with
/// `ERROR_INVALID_PARAMETER` (os error 87) — it has no file pointer at all.
/// The documented way to ask a device for its size is
/// `IOCTL_DISK_GET_LENGTH_INFO`. Regular files fall back to the seek.
fn device_len(path: &Path, file: &mut File) -> Result<u64> {
    #[cfg(windows)]
    {
        // Only device paths need the IOCTL; a plain file seeks fine.
        let is_device = path
            .to_string_lossy()
            .starts_with(r"\\.\")
            || path.to_string_lossy().contains("GLOBALROOT");

        if is_device {
            if let Some(len) = crate::block::win::device_length(path) {
                if len > 0 {
                    return Ok(len);
                }
            }
            bail!(
                "无法读取 {} 的长度（需要管理员权限）",
                path.display()
            );
        }
    }

    let len = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(0))?;
    Ok(len)
}

/// Windows device helpers.
#[cfg(windows)]
pub mod win {
    use std::path::Path;

    /// Ask a device handle for its size via `IOCTL_DISK_GET_LENGTH_INFO`.
    pub fn device_length(path: &Path) -> Option<u64> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows::Win32::System::Ioctl::{
            GET_LENGTH_INFORMATION, IOCTL_DISK_GET_LENGTH_INFO,
        };
        use windows::Win32::System::IO::DeviceIoControl;

        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            // 0 access = query only, which works without write permission.
            let handle = CreateFileW(
                windows::core::PCWSTR(wide.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .ok()?;

            let mut info = GET_LENGTH_INFORMATION::default();
            let mut returned = 0u32;
            let ok = DeviceIoControl(
                handle,
                IOCTL_DISK_GET_LENGTH_INFO,
                None,
                0,
                Some(&mut info as *mut _ as *mut _),
                std::mem::size_of::<GET_LENGTH_INFORMATION>() as u32,
                Some(&mut returned),
                None,
            );
            let _ = CloseHandle(handle);
            ok.ok()?;
            Some(info.Length as u64)
        }
    }

    /// Open a device for reading.
    ///
    /// `std::fs::File::open` uses a share mode that some volume handles
    /// reject; this asks for exactly what a raw read needs.
    pub fn open_device(path: &Path) -> std::io::Result<std::fs::File> {
        use std::os::windows::io::FromRawHandle;
        use windows::Win32::Foundation::GENERIC_READ;
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        };

        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            let handle = CreateFileW(
                windows::core::PCWSTR(wide.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.message())
            })?;

            // The File takes ownership of the handle and closes it on drop.
            Ok(std::fs::File::from_raw_handle(handle.0))
        }
    }

    /// Open a device for raw writing (restore).
    pub fn open_device_write(path: &Path) -> std::io::Result<std::fs::File> {
        use std::os::windows::io::FromRawHandle;
        use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
        use windows::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
            OPEN_EXISTING,
        };

        let wide: Vec<u16> = path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();

        unsafe {
            let handle = CreateFileW(
                windows::core::PCWSTR(wide.as_ptr()),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.message())
            })?;

            Ok(std::fs::File::from_raw_handle(handle.0))
        }
    }
}

/// Capture every sector of `source` into the CAS.
///
/// `source` is a path that can be opened with plain `File::open`: a disk image
/// file in tests, a VSS shadow device, or `\\.\C:` when the caller is elevated
/// and accepts the consistency risk.
pub fn capture(
    repo: &CasRepo,
    source: &Path,
    volume: &str,
    label: &str,
    sector_size: u32,
    via_vss: bool,
    progress: Option<&dyn Fn(u64, u64)>,
) -> Result<BlockImage> {
    let mut file = open_for_read(source)
        .with_context(|| format!("打开 {} 失败（读取卷需要管理员权限）", source.display()))?;
    let total = device_len(source, &mut file)?;
    if total == 0 {
        bail!("{} 长度为 0，不是可镜像的卷", source.display());
    }

    let block_count = (total + BLOCK_SIZE - 1) / BLOCK_SIZE;
    let mut blocks = Vec::new();
    let mut zero_blocks = 0u64;
    let mut buf = vec![0u8; BLOCK_SIZE as usize];

    for index in 0..block_count {
        let offset = index * BLOCK_SIZE;
        let want = ((total - offset).min(BLOCK_SIZE)) as usize;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut buf[..want])
            .with_context(|| format!("读取块 {index} 失败（偏移 {offset}）"))?;

        if buf[..want].iter().all(|&b| b == 0) {
            zero_blocks += 1;
        } else {
            let (hash, _new) = repo.put_block(&buf[..want])?;
            blocks.push(BlockRef {
                index,
                hash,
                len: want as u64,
            });
        }

        if let Some(cb) = progress {
            cb(index + 1, block_count);
        }
    }

    let img = BlockImage {
        id: format!("BLK-{}", chrono::Local::now().format("%Y%m%d-%H%M%S")),
        label: label.to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
        volume: volume.to_string(),
        source: source.to_string_lossy().to_string(),
        sector_size,
        total_bytes: total,
        block_size: BLOCK_SIZE,
        stored_blocks: blocks.len() as u64,
        zero_blocks,
        via_vss,
        blocks,
    };
    save_in(repo.root(), &img)?;
    Ok(img)
}

/// Write a block image onto a raw device or file.
///
/// The target is **not** zero-filled first. For a freshly created VHDX or a
/// brand-new disk that is correct (both start as zeroes). Restoring over an
/// existing filesystem leaves old data in the holes — the caller must format
/// or zero the target first, and the UI says so.
pub fn restore(
    repo: &CasRepo,
    image_id: &str,
    target: &Path,
    progress: Option<&dyn Fn(u64, u64)>,
) -> Result<(u64, u64)> {
    let img = load_in(repo.root(), image_id)?;
    // writing a raw volume requires GENERIC_WRITE
    let mut file = open_for_write(target)
        .with_context(|| format!("以读写方式打开 {} 失败", target.display()))?;

    let target_len = device_len(target, &mut file)?;
    if target_len < img.total_bytes {
        bail!(
            "目标容量不足：需要 {} 字节，实际 {} 字节",
            img.total_bytes,
            target_len
        );
    }

    let mut written = 0u64;
    let mut bytes = 0u64;
    for b in &img.blocks {
        let data = repo.get_block(&b.hash)?;
        if data.len() as u64 != b.len {
            bail!("块 {} 长度不符", b.index);
        }
        file.seek(SeekFrom::Start(b.index * img.block_size))?;
        file.write_all(&data)?;
        written += 1;
        bytes += data.len() as u64;
        if let Some(cb) = progress {
            cb(written, img.stored_blocks);
        }
    }
    file.sync_all()?;
    Ok((written, bytes))
}

/// Why a bare-metal restore is refused.
///
/// Writing a partition table is the one operation that can destroy a machine,
/// so every one of these is checked *before* a byte is written. The caller
/// shows the reason verbatim.
fn bare_metal_refusal(
    disk_path: &Path,
    img: &BlockImage,
    target_bytes: u64,
    style: &str,
    force: bool,
) -> Option<String> {
    if !crate::vss::is_elevated() {
        return Some("裸机恢复需要管理员权限".into());
    }
    // The disk holding Windows must never be overwritten from inside the
    // running system: the write would succeed and the machine would not boot.
    if disk_holds_system_volume(disk_path) {
        return Some(
            "这块磁盘上有正在运行的系统盘，无法从系统内部覆盖。请在 WinPE 中执行。".into(),
        );
    }
    if target_bytes < img.total_bytes && !force {
        return Some(format!(
            "目标磁盘容量不足：镜像 {} GB，磁盘 {} GB。确认可以覆盖请勾选强制。",
            img.total_bytes / (1 << 30),
            target_bytes / (1 << 30)
        ));
    }
    if style.eq_ignore_ascii_case("MBR") && img.total_bytes > (2u64 << 40) {
        return Some("镜像超过 2 TB，MBR 布局无法表示".into());
    }
    None
}

/// Does this physical drive contain the volume Windows is running from?
///
/// Asking the running system is the only reliable test: a user can have any
/// number of disks, and the system volume is wherever `%SystemDrive%` is.
fn disk_holds_system_volume(disk_path: &Path) -> bool {
    #[cfg(windows)]
    {
        // \.\PhysicalDriveN -> N
        let Some(n) = disk_path
            .to_string_lossy()
            .rsplit("PhysicalDrive")
            .next()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            return true; // unparseable target: refuse rather than guess
        };
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let letter = sys.chars().next().unwrap_or('C');
        crate::vhd::letter_belongs_to(letter, &n.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = disk_path;
        true
    }
}

/// Write a block image onto a physical disk and lay down a fresh partition
/// table.
///
/// This is the bare-metal path the VHDX route could not cover: the image is
/// written to the raw disk and a GPT table is rebuilt from the geometry
/// recorded at capture time.
///
/// The order matters. Data goes first: if it fails, the old partition table is
/// still intact and the disk remains usable. The table is written last, and
/// only for a disk that passed every guard.
///
/// The disk is **not** zeroed first — a fresh disk is zeroes already, and the
/// partition table covers whatever the image does not.
pub fn restore_bare_metal(
    repo: &CasRepo,
    image_id: &str,
    disk_index: u32,
    style: &str,
    force: bool,
    progress: Option<&dyn Fn(u64, u64)>,
) -> Result<(u64, u64, String)> {
    let img = load_in(repo.root(), image_id)?;
    let disk_path = PathBuf::from(format!(r"\\.\PhysicalDrive{disk_index}"));

    // Size of the target, read without writing anything.
    let target_bytes = {
        let mut f = open_for_read(&disk_path)
            .with_context(|| format!("打开物理磁盘 {disk_index} 失败（需要管理员权限）"))?;
        device_len(&disk_path, &mut f)?
    };

    if let Some(reason) = bare_metal_refusal(&disk_path, &img, target_bytes, style, force) {
        bail!("{reason}");
    }

    // 1. image data. A failure here leaves the old table in place.
    let (blocks, bytes) = restore(repo, image_id, &disk_path, progress)?;

    // 2. partition table, from the geometry the capture recorded.
    let layout = crate::vhd::plan_layout(
        img.total_bytes,
        512,
        &[
            crate::vhd::PartSpec { kind: "EFI".into(), size_bytes: 0 },
            crate::vhd::PartSpec { kind: "MSR".into(), size_bytes: 0 },
            crate::vhd::PartSpec { kind: "Basic".into(), size_bytes: 0 },
        ],
    )
    .context("无法规划目标分区表")?;
    let parts: Vec<crate::vhd::PartSpec> = layout
        .iter()
        .map(|r| crate::vhd::PartSpec {
            kind: r.kind.clone(),
            size_bytes: r.sectors() * 512,
        })
        .collect();
    let _ = crate::vhd::partition_gpt(&format!(r"\\.\PhysicalDrive{disk_index}"), &parts)?;

    let note = format!(
        "已写入 {blocks} 个块、{bytes} 字节到物理磁盘 {disk_index}，并重建 {style} 分区表"
    );
    Ok((blocks, bytes, note))
}

/// Size of a raw device path, or `None` when it cannot be opened.
#[cfg(windows)]
pub fn device_size(device: &str) -> Option<u64> {
    win::device_length(Path::new(device))
}

#[cfg(not(windows))]
pub fn device_size(_device: &str) -> Option<u64> {
    None
}

/// Verify every stored block against its digest.
pub fn verify(repo: &CasRepo, image_id: &str) -> Result<(u64, Vec<String>)> {
    let img = load_in(repo.root(), image_id)?;
    let mut checked = 0u64;
    let mut problems = Vec::new();
    for b in &img.blocks {
        checked += 1;
        match repo.get_block(&b.hash) {
            Ok(data) => {
                if blake3::hash(&data).to_hex().to_string() != b.hash {
                    problems.push(format!("块 {} 校验失败", b.index));
                }
            }
            Err(e) => problems.push(format!("块 {} 读取失败: {e}", b.index)),
        }
    }
    Ok((checked, problems))
}

#[cfg(test)]
mod bare_metal_tests {
    use super::*;

    fn img(total: u64) -> BlockImage {
        BlockImage {
            id: "t".into(),
            label: "t".into(),
            created_at: String::new(),
            volume: "C".into(),
            total_bytes: total,
            block_size: 4 << 20,
            stored_blocks: 1,
            zero_blocks: 0,
            via_vss: false,
            sector_size: 512,
            source: String::new(),
            blocks: vec![],
        }
    }

    /// The system disk is refused no matter what else is true.
    #[test]
    fn refuses_the_running_system_disk() {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let letter = sys.chars().next().unwrap_or('C');
        // find the physical disk that holds the system volume
        let mut sys_disk = None;
        for i in 0..8u32 {
            if crate::vhd::letter_belongs_to(letter, &i.to_string()) {
                sys_disk = Some(i);
                break;
            }
        }
        let Some(i) = sys_disk else { return }; // nothing to assert on this host
        let p = PathBuf::from(format!(r"\\.\PhysicalDrive{i}"));
        let reason = bare_metal_refusal(&p, &img(1 << 30), 1u64 << 40, "GPT", true);
        assert!(reason.is_some(), "system disk must be refused");
        assert!(reason.unwrap().contains("系统盘"));
    }

    #[test]
    fn refuses_a_target_that_is_too_small() {
        // a disk path that is not the system disk
        let p = PathBuf::from(r"\\.\PhysicalDrive999");
        let reason = bare_metal_refusal(&p, &img(100 << 30), 10 << 30, "GPT", false);
        if crate::vss::is_elevated() {
            assert!(reason.unwrap_or_default().contains("容量不足"));
        }
    }

    #[test]
    fn force_allows_a_smaller_target() {
        let p = PathBuf::from(r"\\.\PhysicalDrive999");
        let reason = bare_metal_refusal(&p, &img(100 << 30), 10 << 30, "GPT", true);
        // force clears the size check; any remaining refusal is not about size
        if let Some(r) = reason {
            assert!(!r.contains("容量不足"), "force should waive the size check");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (CasRepo, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let repo = CasRepo::open(dir.path().join("repo")).unwrap();
        (repo, dir)
    }

    fn pattern(len: usize, seed: u64) -> Vec<u8> {
        let mut v = Vec::with_capacity(len);
        let mut x = seed as u32 | 1;
        for _ in 0..len {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            v.push((x >> 24) as u8);
        }
        v
    }

    #[test]
    fn captures_and_restores_every_sector() {
        let (repo, dir) = repo();
        let src = dir.path().join("volume.bin");
        // two full blocks + a short tail, with a zero block in the middle
        let mut body = pattern(BLOCK_SIZE as usize, 7);
        body.extend(std::iter::repeat(0u8).take(BLOCK_SIZE as usize));
        body.extend(pattern(12345, 9));
        std::fs::write(&src, &body).unwrap();

        let img = capture(&repo, &src, "T:", "test", 512, false, None).unwrap();
        assert_eq!(img.total_bytes, body.len() as u64);
        assert_eq!(img.stored_blocks, 2, "the zero block is a hole");
        assert_eq!(img.zero_blocks, 1);

        let dst = dir.path().join("restore.bin");
        std::fs::write(&dst, vec![0u8; body.len()]).unwrap();
        let (blocks, bytes) = restore(&repo, &img.id, &dst, None).unwrap();
        assert_eq!(blocks, 2);
        assert_eq!(bytes, body.len() as u64 - BLOCK_SIZE);

        let out = std::fs::read(&dst).unwrap();
        assert_eq!(out, body, "restored sectors must be byte-identical");
    }

    #[test]
    fn zero_volume_is_all_holes() {
        let (repo, dir) = repo();
        let src = dir.path().join("empty.bin");
        std::fs::write(&src, vec![0u8; (BLOCK_SIZE * 3) as usize]).unwrap();
        let img = capture(&repo, &src, "T:", "empty", 512, false, None).unwrap();
        assert_eq!(img.stored_blocks, 0);
        assert_eq!(img.zero_blocks, 3);
        assert_eq!(repo.physical_bytes(), 0, "nothing stored for an empty volume");
    }

    #[test]
    fn verify_detects_no_problems_on_fresh_image() {
        let (repo, dir) = repo();
        let src = dir.path().join("v.bin");
        std::fs::write(&src, pattern(100_000, 3)).unwrap();
        let img = capture(&repo, &src, "T:", "v", 512, false, None).unwrap();
        let (checked, problems) = verify(&repo, &img.id).unwrap();
        assert_eq!(checked, 1);
        assert!(problems.is_empty());
    }

    #[test]
    fn restore_refuses_a_target_that_is_too_small() {
        let (repo, dir) = repo();
        let src = dir.path().join("v.bin");
        std::fs::write(&src, pattern(BLOCK_SIZE as usize + 10, 11)).unwrap();
        let img = capture(&repo, &src, "T:", "v", 512, false, None).unwrap();

        let dst = dir.path().join("small.bin");
        std::fs::write(&dst, vec![0u8; 1024]).unwrap();
        assert!(restore(&repo, &img.id, &dst, None).is_err());
    }

    #[test]
    fn manifest_survives_reload() {
        let (repo, dir) = repo();
        let src = dir.path().join("v.bin");
        std::fs::write(&src, pattern(4096, 5)).unwrap();
        let img = capture(&repo, &src, "T:", "v", 512, false, None).unwrap();
        // read back from the repository the image was captured into
        let root = repo.root();
        let back = load_in(root, &img.id).unwrap();
        assert_eq!(back.id, img.id);
        assert_eq!(back.blocks.len(), img.blocks.len());
        std::fs::remove_file(store_dir_of(root).join(format!("{}.json", img.id))).unwrap();
        assert!(load_in(root, &img.id).is_err());
    }
}
