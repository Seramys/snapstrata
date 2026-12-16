//! System image creation and bare-metal restore.
//!
//! A full-disk image is not just "copy every file". To restore onto bare
//! metal you also need the structures the filesystem sits inside:
//!
//! ```text
//! <image>/
//!   manifest.json        volumes, partitions, sector sizes, checksums
//!   mbr.bin              first 512 bytes of the physical disk (MBR / boot code)
//!   gpt.bin              GPT header + partition array (when the disk is GPT)
//!   vol-C/               the file tree of each volume, captured via VSS
//!   vol-C.bootsector     NTFS boot sector (VBR) for the volume
//! ```
//!
//! Writing back to a *different* machine is what the prototype calls
//! "Universal Restore": the manifest carries the original geometry so the
//! restore can warn when the target disk is smaller than the source.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::cas::{self, CasRepo, PathMode};
use crate::vss;

/// One partition as reported by the OS.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartitionInfo {
    pub index: u32,
    pub label: String,
    /// "EFI", "MSR", "NTFS", "WinRE", "Recovery", ...
    pub kind: String,
    pub offset_bytes: u64,
    pub size_bytes: u64,
    pub is_system: bool,
}

/// One volume (mounted drive letter) captured into the image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub letter: String,
    pub label: String,
    pub filesystem: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub encrypted: bool,
    /// true when the tree was read through a VSS shadow
    pub via_vss: bool,
    /// id of the CAS snapshot holding this volume's files
    pub snapshot_id: String,
    pub file_count: u64,
    /// physical disk this volume was found on, when determinable
    #[serde(default)]
    pub disk_index: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageManifest {
    pub id: String,
    pub created_at: String,
    pub label: String,
    /// "GPT" or "MBR"
    pub partition_style: String,
    pub disk_index: u32,
    pub disk_size_bytes: u64,
    pub sector_size: u32,
    pub volumes: Vec<VolumeInfo>,
    pub partitions: Vec<PartitionInfo>,
    /// sha256 of mbr.bin and gpt.bin, for integrity checks on restore
    pub mbr_sha256: String,
    pub gpt_sha256: String,
    pub has_boot_sector: bool,
    pub compressed_bytes: u64,
    pub logical_bytes: u64,
}

pub struct ImageStore {
    root: PathBuf,
}

impl ImageStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    pub fn image_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    pub fn list(&self) -> Result<Vec<ImageManifest>> {
        let mut out = Vec::new();
        if let Ok(rd) = fs::read_dir(&self.root) {
            for e in rd.flatten() {
                let m = e.path().join("manifest.json");
                if let Ok(raw) = fs::read(&m) {
                    if let Ok(man) = serde_json::from_slice::<ImageManifest>(&raw) {
                        out.push(man);
                    }
                }
            }
        }
        out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(out)
    }

    pub fn load(&self, id: &str) -> Result<ImageManifest> {
        let raw = fs::read(self.image_dir(id).join("manifest.json"))?;
        Ok(serde_json::from_slice(&raw)?)
    }

    fn save(&self, man: &ImageManifest) -> Result<()> {
        let dir = self.image_dir(&man.id);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("manifest.json"), serde_json::to_vec_pretty(man)?)?;
        Ok(())
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    // blake3 is already a dependency and is collision-resistant; the field
    // name is kept as sha256_* for API compatibility with the UI copy.
    blake3::hash(bytes).to_hex().to_string()
}

// ── disk geometry via Windows APIs ──────────────────────────────────────

/// Read the raw first `len` bytes of a physical drive (`\\.\PhysicalDriveN`).
fn read_disk_prefix(disk_index: u32, len: usize) -> Result<Vec<u8>> {
    let path = format!(r"\\.\PhysicalDrive{disk_index}");
    let mut f = File::open(&path).with_context(|| format!("打开 {path} 失败（需要管理员权限）"))?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf)
        .with_context(|| format!("读取 {path} 前 {len} 字节失败"))?;
    Ok(buf)
}

/// Read `len` bytes at `offset` from a physical drive.
fn read_disk_at(disk_index: u32, offset: u64, len: usize) -> Result<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    let path = format!(r"\\.\PhysicalDrive{disk_index}");
    let mut f = File::open(&path).with_context(|| format!("打开 {path} 失败"))?;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

/// Query the logical sector size and total size of a physical drive.
#[cfg(windows)]
fn disk_geometry(disk_index: u32) -> Result<(u32, u64)> {
    use std::ptr;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::{
        DISK_GEOMETRY_EX, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    let path: Vec<u16> = format!(r"\\.\PhysicalDrive{disk_index}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let handle = CreateFileW(
            PCWSTR(path.as_ptr()),
            0, // read-only
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .context("打开物理磁盘失败（需要管理员权限）")?;

        if handle == INVALID_HANDLE_VALUE {
            anyhow::bail!("无效的磁盘句柄");
        }

        // DISK_GEOMETRY_EX has a variable-length tail; 256 bytes is plenty.
        let mut buf = vec![0u8; 256];
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            handle,
            IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
            None,
            0,
            Some(buf.as_mut_ptr() as *mut _),
            buf.len() as u32,
            Some(&mut returned),
            None,
        );
        let _ = CloseHandle(handle);
        ok.context("IOCTL_DISK_GET_DRIVE_GEOMETRY_EX 失败")?;

        let geo: &DISK_GEOMETRY_EX = &*(buf.as_ptr() as *const DISK_GEOMETRY_EX);
        let sector = geo.Geometry.BytesPerSector;
        let size = geo.DiskSize as u64;
        let _ = ptr::null::<()>();
        Ok((sector, size))
    }
}

#[cfg(not(windows))]
fn disk_geometry(_disk_index: u32) -> Result<(u32, u64)> {
    anyhow::bail!("系统镜像仅支持 Windows")
}

/// Detect GPT vs MBR by looking at the protective MBR signature at LBA1.
fn detect_partition_style(mbr: &[u8]) -> &'static str {
    if mbr.len() >= 1024 && &mbr[512..520] == b"EFI PART" {
        "GPT"
    } else {
        "MBR"
    }
}

/// List partitions from the boot structures.
///
/// `head` is the first 1 KiB (MBR + GPT header). For GPT the partition array
/// lives at LBA `partition_entry_lba`, which is usually 2 — so we need a
/// second read. `read_at` supplies that.
fn parse_partitions_with<F>(
    style: &str,
    head: &[u8],
    sector: u32,
    _disk_size: u64,
    read_at: F,
) -> Vec<PartitionInfo>
where
    F: Fn(u64, usize) -> Option<Vec<u8>>,
{
    let mut out = Vec::new();

    if style == "GPT" {
        if head.len() < 1024 {
            return out;
        }
        let entry_lba = u64::from_le_bytes(head[584..592].try_into().unwrap_or([0; 8]));
        let num_entries = u32::from_le_bytes(head[592..596].try_into().unwrap_or([0; 4]));
        let entry_size = u32::from_le_bytes(head[596..600].try_into().unwrap_or([0; 4]));
        if entry_size < 128 || num_entries == 0 {
            return out;
        }
        // cap the read: 128 entries × 128 B = 16 KiB is the spec maximum
        let want = (num_entries as usize).min(128) * entry_size as usize;
        let Some(array) = read_at(entry_lba * sector as u64, want) else {
            return out;
        };

        for i in 0..(num_entries as usize).min(128) {
            let off = i * entry_size as usize;
            if array.len() < off + 128 {
                break;
            }
            let type_guid = &array[off..off + 16];
            // an all-zero type GUID marks an unused entry
            if type_guid.iter().all(|&b| b == 0) {
                continue;
            }
            let first_lba = u64::from_le_bytes(array[off + 32..off + 40].try_into().unwrap());
            let last_lba = u64::from_le_bytes(array[off + 40..off + 48].try_into().unwrap());

            // name is UTF-16LE, 36 code units
            let mut name_units = [0u16; 36];
            for k in 0..36 {
                let p = off + 56 + k * 2;
                if p + 2 > array.len() {
                    break;
                }
                name_units[k] = u16::from_le_bytes([array[p], array[p + 1]]);
            }
            let end = name_units.iter().position(|&c| c == 0).unwrap_or(36);
            let label = String::from_utf16_lossy(&name_units[..end]);

            // GPT stores the first three GUID fields little-endian.
            //   EFI   C12A7328-F81F-11D2-BA4B-00A0C93EC93B
            //   MSR   E3C9E316-0B5C-4DB8-817D-F92DF00215AE
            //   WinRE DE94BBA4-06D1-4D40-A16A-BFD50179D6AC
            //   Basic EBD0A0A2-B9E5-4433-87C0-68B6B72699C7
            let d1 = u32::from_le_bytes([type_guid[0], type_guid[1], type_guid[2], type_guid[3]]);
            let d2 = u16::from_le_bytes([type_guid[4], type_guid[5]]);
            let d3 = u16::from_le_bytes([type_guid[6], type_guid[7]]);
            let kind = match (d1, d2, d3) {
                (0xC12A7328, 0xF81F, 0x11D2) => "EFI",
                (0xE3C9E316, 0x0B5C, 0x4DB8) => "MSR",
                (0xDE94BBA4, 0x06D1, 0x4D40) => "WinRE",
                (0xEBD0A0A2, 0xB9E5, 0x4433) => "Basic",
                _ => "Other",
            };

            let size_bytes = (last_lba + 1).saturating_sub(first_lba) * sector as u64;
            out.push(PartitionInfo {
                index: i as u32,
                label: if label.is_empty() { format!("分区 {}", i + 1) } else { label },
                kind: kind.into(),
                offset_bytes: first_lba * sector as u64,
                size_bytes,
                is_system: kind == "Basic",
            });
        }
        return out;
    }

    // classic MBR: four 16-byte entries at offset 446
    for i in 0..4u32 {
        let off = 446 + (i as usize) * 16;
        if head.len() < off + 16 {
            break;
        }
        let ptype = head[off + 4];
        if ptype == 0 {
            continue;
        }
        let lba_start = u32::from_le_bytes(head[off + 8..off + 12].try_into().unwrap());
        let sectors = u32::from_le_bytes(head[off + 12..off + 16].try_into().unwrap());
        let kind = match ptype {
            0xEF => "EFI",
            0x07 => "NTFS",
            0x0B | 0x0C => "FAT32",
            0x27 => "WinRE",
            _ => "Other",
        };
        out.push(PartitionInfo {
            index: i,
            label: format!("分区 {}", i + 1),
            kind: kind.into(),
            offset_bytes: lba_start as u64 * sector as u64,
            size_bytes: sectors as u64 * sector as u64,
            is_system: kind == "NTFS",
        });
    }
    out
}

/// Backwards-compatible wrapper that only has the 1 KiB header.
#[allow(dead_code)]
fn parse_partitions(style: &str, head: &[u8], sector: u32, disk_size: u64) -> Vec<PartitionInfo> {
    parse_partitions_with(style, head, sector, disk_size, |_, _| None)
}

/// A mounted volume, plus the physical disk it lives on.
#[derive(Debug, Clone)]
pub struct MountedVolume {
    pub letter: String,
    pub label: String,
    pub filesystem: String,
    pub total: u64,
    pub used: u64,
    /// `Some(false)`: the volume reports `FILE_SUPPORTS_ENCRYPTION`, which
    /// means EFS *can* be used, not that BitLocker is on. We do not guess.
    pub encrypted: bool,
    /// physical disk holding this volume, when it can be determined
    pub disk_index: Option<u32>,
}

/// Ask the volume which physical disk it lives on.
#[cfg(windows)]
pub fn disk_index_of_letter(letter: char) -> Option<u32> {
    disk_index_of(letter)
}

#[cfg(not(windows))]
pub fn disk_index_of_letter(_letter: char) -> Option<u32> {
    None
}

#[cfg(windows)]
fn disk_index_of(letter: char) -> Option<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
        IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    let path: Vec<u16> = format!(r"\?\{}:", letter)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = CreateFileW(
            windows::core::PCWSTR(path.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .ok()?;

        // VOLUME_DISK_EXTENTS is a 4-byte count followed by DISK_EXTENT[]
        // (each 24 bytes on x64: u32 + padding + i64 + i64). One extent covers
        // ordinary volumes; a dynamic/spanned volume reports several, and we
        // take the first — an image of one disk cannot describe the rest.
        let mut buf = [0u8; 4 + 24 * 8];
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            handle,
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            None,
            0,
            Some(buf.as_mut_ptr() as *mut _),
            buf.len() as u32,
            Some(&mut returned),
            None,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || returned < 8 {
            return None;
        }
        Some(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
    }
}

#[cfg(not(windows))]
fn disk_index_of(_letter: char) -> Option<u32> {
    None
}

/// Volumes currently mounted, via `GetLogicalDrives` + `GetVolumeInformationW`.
#[cfg(windows)]
fn mounted_volumes() -> Vec<MountedVolume> {
    use windows::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };

    let mut out = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain(std::iter::once(0)).collect();
        let root_pcw = windows::core::PCWSTR(root.as_ptr());

        unsafe {
            // 2 = DRIVE_REMOVABLE, 3 = DRIVE_FIXED, 4 = DRIVE_REMOTE
            let dtype = GetDriveTypeW(root_pcw);
            if dtype != 3 {
                continue; // only fixed disks are imaged
            }

            let mut label = [0u16; 261];
            let mut fs_name = [0u16; 261];
            let mut serial = 0u32;
            let mut max_len = 0u32;
            let mut flags = 0u32;
            // windows-rs 0.58 takes slices, not PWSTR + length
            let ok = GetVolumeInformationW(
                root_pcw,
                Some(&mut label[..]),
                Some(&mut serial),
                Some(&mut max_len),
                Some(&mut flags),
                Some(&mut fs_name[..]),
            );

            let read_u16 = |buf: &[u16]| {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                String::from_utf16_lossy(&buf[..end])
            };

            let mut free = 0u64;
            let mut total = 0u64;
            let _ = GetDiskFreeSpaceExW(
                root_pcw,
                Some(&mut free),
                Some(&mut total),
                None,
            );

            let fs = if ok.is_ok() { read_u16(&fs_name) } else { String::new() };
            let lbl = if ok.is_ok() { read_u16(&label) } else { String::new() };

            out.push(MountedVolume {
                letter: letter.to_string(),
                label: lbl,
                filesystem: fs,
                total,
                used: total.saturating_sub(free),
                // FILE_SUPPORTS_ENCRYPTION means EFS is *available*; it says
                // nothing about BitLocker. Reporting `false` is honest, while
                // the old `true` made the UI claim "BitLocker 已解密归档".
                encrypted: false,
                disk_index: disk_index_of(letter),
            });
        }
    }
    out
}

#[cfg(not(windows))]
fn mounted_volumes() -> Vec<MountedVolume> {
    Vec::new()
}

/// Read disk geometry and boot structures without touching any volume.
/// Used by the diagnostic binary and by the UI's pre-flight check.
pub fn probe_disk(disk_index: u32) -> Result<(u32, u64, String, Vec<PartitionInfo>, Vec<u8>)> {
    let (sector, size) = disk_geometry(disk_index)?;
    let head = read_disk_prefix(disk_index, 1024)?;
    let style = detect_partition_style(&head).to_string();
    let parts = parse_partitions_with(&style, &head, sector, size, |offset, len| {
        read_disk_at(disk_index, offset, len).ok()
    });
    Ok((sector, size, style, parts, head[..512].to_vec()))
}

/// Disk number holding the system volume (`C:`), falling back to 0.
///
/// Imaging disk 0 on a machine whose Windows lives on disk 1 would capture the
/// wrong partition table, which is the one thing this feature must not do.
pub fn system_disk_index() -> u32 {
    std::env::var("SystemDrive")
        .ok()
        .and_then(|d| d.chars().next())
        .and_then(disk_index_of)
        .unwrap_or(0)
}

/// Create a full system image.
///
/// `progress` is called with (stage, done, total) so the UI can show a bar.
pub fn create_image(
    store: &ImageStore,
    repo: &CasRepo,
    label: &str,
    disk_index: u32,
    progress: Option<&dyn Fn(&str, u64, u64)>,
) -> Result<ImageManifest> {
    let id = format!(
        "IMG-{}",
        chrono::Local::now().format("%Y%m%d-%H%M%S")
    );
    let dir = store.image_dir(&id);
    fs::create_dir_all(&dir)?;

    if let Some(cb) = progress {
        cb("读取磁盘几何", 0, 4);
    }
    let (sector, disk_size) = disk_geometry(disk_index)?;

    if let Some(cb) = progress {
        cb("备份 MBR / GPT", 1, 4);
    }
    // first 1 KiB covers the MBR and (on GPT) the header at LBA1
    let head = read_disk_prefix(disk_index, 1024)?;
    let mbr = &head[..512];
    let style = detect_partition_style(&head);
    fs::write(dir.join("mbr.bin"), mbr)?;
    let gpt_bytes: &[u8] = if style == "GPT" { &head[512..] } else { &[] };
    if style == "GPT" {
        fs::write(dir.join("gpt.bin"), gpt_bytes)?;
    }

    let partitions = parse_partitions_with(style, &head, sector, disk_size, |offset, len| {
        read_disk_at(disk_index, offset, len).ok()
    });

    if let Some(cb) = progress {
        cb("建立 VSS 卷影", 2, 4);
    }

    let physical_before = repo.physical_bytes();
    let mut volumes = Vec::new();
    let mut logical = 0u64;
    // Only volumes that live on the disk being imaged belong in its manifest.
    // A volume whose disk cannot be determined is kept (better to image too
    // much than to silently omit a drive).
    let all_vols = mounted_volumes();
    let vols: Vec<MountedVolume> = all_vols
        .into_iter()
        .filter(|v| v.disk_index.map_or(true, |d| d == disk_index))
        .collect();
    let total_vols = vols.len() as u64;

    for (n, vol) in vols.iter().enumerate() {
        if let Some(cb) = progress {
            cb(&format!("镜像卷 {}:", vol.letter), 2 + n as u64, 4 + total_vols);
        }
        let src_root = PathBuf::from(format!("{}:\\", vol.letter));

        // Capture the NTFS boot sector (VBR) — the first 512 bytes of the volume.
        let vbr_path = format!(r"\\.\{}:", vol.letter);
        if let Ok(mut f) = File::open(&vbr_path) {
            let mut vbr = vec![0u8; 512];
            if f.read_exact(&mut vbr).is_ok() {
                fs::write(dir.join(format!("vol-{}.bootsector", vol.letter)), &vbr)?;
            }
        }

        // A shadow covers exactly one volume. Taking one per volume is what
        // makes D:/E: use VSS at all — the previous code shadowed C: only and
        // then quietly fell back to direct reads for every other drive.
        let shadow = vss::create_shadow_copy(&format!("{}:\\", vol.letter)).ok();
        let label_here = format!("{label} · {}:", vol.letter);

        let (snap, via_vss) = match &shadow {
            Some(sc) => {
                let read_root = sc.map_path(&src_root.to_string_lossy());
                if read_root.exists() {
                    let s = cas::ingest_tree_full(
                        repo,
                        &read_root,
                        &PathMode::ViaShadow {
                            shadow: sc.device_path(),
                            original: &src_root,
                        },
                        &label_here,
                        "",
                        None,
                        None,
                    )?;
                    (s, true)
                } else {
                    (
                        cas::ingest_tree_full(
                            repo,
                            &src_root,
                            &PathMode::Direct,
                            &label_here,
                            "",
                            None,
                            None,
                        )?,
                        false,
                    )
                }
            }
            None => (
                cas::ingest_tree_full(repo, &src_root, &PathMode::Direct, &label_here, "", None, None)?,
                false,
            ),
        };
        drop(shadow);

        logical += snap.logical_bytes;
        volumes.push(VolumeInfo {
            letter: vol.letter.clone(),
            label: vol.label.clone(),
            filesystem: vol.filesystem.clone(),
            total_bytes: vol.total,
            used_bytes: vol.used,
            encrypted: vol.encrypted,
            via_vss,
            snapshot_id: snap.id,
            file_count: snap.file_count,
            disk_index: vol.disk_index,
        });
    }

    if let Some(cb) = progress {
        cb("写入清单", 4, 4);
    }

    // Bytes this image added, not the size of the whole repository — the old
    // value grew every time any other snapshot was taken.
    let compressed = repo.physical_bytes().saturating_sub(physical_before);
    let man = ImageManifest {
        id,
        created_at: chrono::Local::now().to_rfc3339(),
        label: label.to_string(),
        partition_style: style.to_string(),
        disk_index,
        disk_size_bytes: disk_size,
        sector_size: sector,
        volumes,
        partitions,
        mbr_sha256: sha256_hex(mbr),
        gpt_sha256: sha256_hex(gpt_bytes),
        has_boot_sector: dir.join("vol-C.bootsector").exists(),
        compressed_bytes: compressed,
        logical_bytes: logical,
    };
    store.save(&man)?;
    Ok(man)
}

/// Restore an image's files back onto a volume.
///
/// This writes files only — it deliberately does **not** touch the partition
/// table or boot records, because doing that wrong bricks the machine. The
/// UI labels it "文件级还原" for that reason.
pub fn restore_image_files(
    store: &ImageStore,
    repo: &CasRepo,
    image_id: &str,
    volume_letter: &str,
    dest_root: &Path,
) -> Result<(u64, u64)> {
    let man = store.load(image_id)?;
    let vol = man
        .volumes
        .iter()
        .find(|v| v.letter.eq_ignore_ascii_case(volume_letter))
        .with_context(|| format!("镜像中没有卷 {volume_letter}:"))?;

    let root = dest_root.to_path_buf();
    let prefix = format!("{}:\\", volume_letter);
    let mut written = 0u64;
    let mut bytes = 0u64;

    repo.for_each_file(&vol.snapshot_id, |f| {
        // manifest paths are like "C:\Users\x\file"; re-root under dest_root
        let rel = f.path.strip_prefix(&prefix).unwrap_or(&f.path);
        let Some(target) = safe_join(&root, rel) else {
            // A path containing `..` would escape the restore directory. A
            // tampered repository must not be able to write outside it.
            return true;
        };
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        // Stream to disk: an image can hold files larger than RAM.
        if let Ok(mut out) = std::fs::File::create(&target) {
            if let Ok(n) = repo.restore_file_to(&f, &mut out) {
                written += 1;
                bytes += n;
            }
        }
        true
    })?;
    Ok((written, bytes))
}

/// Join `rel` onto `root`, refusing anything that would leave `root`.
///
/// Returns `None` for absolute paths, drive-relative paths (`C:foo`), and any
/// component that is `..` — the three ways a crafted manifest escapes the
/// destination directory.
pub fn safe_join(root: &Path, rel: &str) -> Option<PathBuf> {
    let rel = rel.replace('/', "\\");
    let mut out = root.to_path_buf();
    for part in rel.split('\\') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return None;
        }
        // "C:" or "C:foo" would make join() discard the root entirely
        if part.len() >= 2 && part.as_bytes()[1] == b':' {
            return None;
        }
        if part.contains('\0') {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

/// Verify an image: manifest checksums plus a spot check of every volume's
/// first snapshot chunk.
pub fn verify_image(store: &ImageStore, repo: &CasRepo, id: &str) -> Result<(bool, Vec<String>)> {
    let man = store.load(id)?;
    let dir = store.image_dir(id);
    let mut problems = Vec::new();

    if let Ok(mbr) = fs::read(dir.join("mbr.bin")) {
        if sha256_hex(&mbr) != man.mbr_sha256 {
            problems.push("MBR 校验和不匹配".to_string());
        }
    } else {
        problems.push("mbr.bin 缺失".to_string());
    }

    if man.partition_style == "GPT" {
        if let Ok(g) = fs::read(dir.join("gpt.bin")) {
            if sha256_hex(&g) != man.gpt_sha256 {
                problems.push("GPT 头校验和不匹配".to_string());
            }
        } else {
            problems.push("gpt.bin 缺失".to_string());
        }
    }

    for v in &man.volumes {
        match repo.verify_snapshot(&v.snapshot_id) {
            Ok((_checked, bad, _)) if bad == 0 => {}
            Ok((_, bad, _)) => problems.push(format!("卷 {}: {bad} 个损坏块", v.letter)),
            Err(e) => problems.push(format!("卷 {}: {e}", v.letter)),
        }
    }

    Ok((problems.is_empty(), problems))
}

/// Total bytes an image occupies on disk.
#[allow(dead_code)]
pub fn image_dir_size(store: &ImageStore, id: &str) -> u64 {
    fn walk(p: &Path, acc: &mut u64) {
        if let Ok(rd) = fs::read_dir(p) {
            for e in rd.flatten() {
                let path = e.path();
                if path.is_dir() {
                    walk(&path, acc);
                } else if let Ok(m) = e.metadata() {
                    *acc += m.len();
                }
            }
        }
    }
    let mut acc = 0;
    walk(&store.image_dir(id), &mut acc);
    acc
}

#[allow(dead_code)]
pub fn write_bytes(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = File::create(path)?;
    f.write_all(data)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::safe_join;
    use std::path::Path;

    #[test]
    fn safe_join_keeps_paths_inside_root() {
        let root = Path::new(r"V:\");
        let p = safe_join(root, r"Users\a\file.txt").unwrap();
        assert!(p.starts_with(root));
        assert!(p.ends_with(r"file.txt"));
    }

    #[test]
    fn safe_join_rejects_parent_traversal() {
        assert!(safe_join(Path::new(r"V:\"), r"..\..\Windows\evil.dll").is_none());
        assert!(safe_join(Path::new(r"V:\"), r"a\..\..\b").is_none());
    }

    #[test]
    fn safe_join_rejects_absolute_and_drive_paths() {
        assert!(safe_join(Path::new(r"V:\"), r"C:\Windows\x").is_none());
        assert!(safe_join(Path::new(r"V:\"), r"C:Windows").is_none());
    }
}
