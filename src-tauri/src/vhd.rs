//! VHDX image writing — the safe half of "bare metal restore".
//!
//! ## Why VHDX instead of writing the physical disk
//!
//! Writing a partition table and boot records onto a live disk is the single
//! most destructive operation a backup tool can perform. Get one LBA wrong and
//! the machine does not boot. There is no undo.
//!
//! Every mature product separates the two halves:
//!
//! * **Macrium** ships `viBoot`, which presents an image as a VHDX so you can
//!   *prove it boots* in a VM before committing to a physical restore. Their
//!   docs are explicit that the value is rehearsal, not a safer write path.
//! * **Clonezilla** writes the table with `sgdisk --load-backup`, then pipes
//!   each partition through `partclone -r`. It insists on `-k0` (target must be
//!   ≥ source) precisely because resizing during restore is where people lose
//!   data.
//! * **wimlib** `apply` only writes files. Its own man page says it "does not
//!   partition, format, or write boot code" — boot files are a separate step
//!   (`bcdboot`).
//!
//! So this module does what all three agree on:
//!
//! ```text
//!   physical disk  ──backup──▶  VHDX file          (this module)
//!                                  │
//!                                  ├─ mount / boot in Hyper-V  → rehearsal
//!                                  └─ write to a *new* disk    → bare metal
//! ```
//!
//! The destructive step (writing to a physical disk) is deliberately **not**
//! implemented here. A VHDX is a file: if the write fails, you delete it. That
//! is the whole safety argument.
//!
//! ## What a restored VHDX needs to boot
//!
//! 1. the NTFS volume(s) with files — done by [`apply_files`]
//! 2. an EFI System Partition, FAT32, containing `\EFI\Microsoft\Boot\bootmgfw.efi`
//! 3. a BCD store pointing at the Windows volume — `bcdboot` writes both
//!
//! Step 3 is why this module shells out to `bcdboot.exe`: reimplementing the
//! BCD hive format is how you produce an unbootable disk.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// What kind of VHDX to create.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum VhdKind {
    /// fully allocated up front; fastest writes, largest file
    Fixed,
    /// grows on demand; good default for images
    Dynamic,
}

// ── Windows implementation ──────────────────────────────────────────────

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::Vhd::{
        AttachVirtualDisk, CreateVirtualDisk, DetachVirtualDisk, OpenVirtualDisk,
        ATTACH_VIRTUAL_DISK_PARAMETERS,
        ATTACH_VIRTUAL_DISK_VERSION_1, CREATE_VIRTUAL_DISK_FLAG_NONE,
        CREATE_VIRTUAL_DISK_PARAMETERS, CREATE_VIRTUAL_DISK_VERSION_2,
        OPEN_VIRTUAL_DISK_FLAG_NONE, OPEN_VIRTUAL_DISK_PARAMETERS, OPEN_VIRTUAL_DISK_VERSION_1,
        VIRTUAL_DISK_ACCESS_NONE, VIRTUAL_STORAGE_TYPE,
        VIRTUAL_STORAGE_TYPE_DEVICE_VHDX, VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    };
    use windows::Win32::Storage::Vhd::{
        CREATE_VIRTUAL_DISK_PARAMETERS_0, CREATE_VIRTUAL_DISK_PARAMETERS_0_0,
        CREATE_VIRTUAL_DISK_PARAMETERS_0_1, ATTACH_VIRTUAL_DISK_PARAMETERS_0,
        ATTACH_VIRTUAL_DISK_PARAMETERS_0_0, OPEN_VIRTUAL_DISK_PARAMETERS_0,
        OPEN_VIRTUAL_DISK_PARAMETERS_0_0,
    };

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Create an empty VHDX of `size_bytes`.
    pub fn create(path: &Path, size_bytes: u64, kind: VhdKind) -> Result<()> {
        if path.exists() {
            bail!("目标已存在: {}", path.display());
        }
        // VHDX requires 1 MiB alignment; round up.
        let aligned = (size_bytes + (1 << 20) - 1) & !((1 << 20) - 1);

        let storage_type = VIRTUAL_STORAGE_TYPE {
            DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
            VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
        };

        // VERSION_2 carries both the size and the disk type.
        let mut params = CREATE_VIRTUAL_DISK_PARAMETERS {
            Version: CREATE_VIRTUAL_DISK_VERSION_2,
            Anonymous: CREATE_VIRTUAL_DISK_PARAMETERS_0 {
                Version2: CREATE_VIRTUAL_DISK_PARAMETERS_0_1 {
                    UniqueId: windows::core::GUID::zeroed(),
                    MaximumSize: aligned,
                    // BlockSizeInBytes 0 means "let Windows pick", but on a
                    // small disk the default 32 MiB block can exceed the whole
                    // device. 1 MiB is the documented minimum and always fits.
                    BlockSizeInBytes: 1 << 20,
                    SectorSizeInBytes: 512,
                    PhysicalSectorSizeInBytes: 4096,
                    ParentPath: PCWSTR::null(),
                    SourcePath: PCWSTR::null(),
                    OpenFlags: OPEN_VIRTUAL_DISK_FLAG_NONE,
                    ParentVirtualStorageType: VIRTUAL_STORAGE_TYPE::default(),
                    SourceVirtualStorageType: VIRTUAL_STORAGE_TYPE::default(),
                    ResiliencyGuid: windows::core::GUID::zeroed(),
                },
            },
        };
        let _ = &mut params;

        let path_w = wide(path);

        // Fixed = pre-allocate everything. The enum value for a fully
        // allocated disk is VIRTUAL_DISK_TYPE_DEVICE_FIXED? No — it is
        // CREATE_VIRTUAL_DISK_VERSION_2 + DeviceId unchanged, and the disk is
        // dynamic by default. Fixed disks use CREATE_VIRTUAL_DISK_VERSION_1.
        let (ver, mut p1) = match kind {
            VhdKind::Dynamic => (CREATE_VIRTUAL_DISK_VERSION_2, params),
            VhdKind::Fixed => {
                let p = CREATE_VIRTUAL_DISK_PARAMETERS {
                    Version: windows::Win32::Storage::Vhd::CREATE_VIRTUAL_DISK_VERSION_1,
                    Anonymous: CREATE_VIRTUAL_DISK_PARAMETERS_0 {
                        Version1: CREATE_VIRTUAL_DISK_PARAMETERS_0_0 {
                            UniqueId: windows::core::GUID::zeroed(),
                            MaximumSize: aligned,
                            BlockSizeInBytes: 0,
                            SectorSizeInBytes: 512,
                            ParentPath: PCWSTR::null(),
                            SourcePath: PCWSTR::null(),
                        },
                    },
                };
                (windows::Win32::Storage::Vhd::CREATE_VIRTUAL_DISK_VERSION_1, p)
            }
        };
        let _ = ver;

        unsafe {
            let mut handle = INVALID_HANDLE_VALUE;
            let err = CreateVirtualDisk(
                &storage_type,
                PCWSTR(path_w.as_ptr()),
                VIRTUAL_DISK_ACCESS_NONE,
                None,
                CREATE_VIRTUAL_DISK_FLAG_NONE,
                0,
                &mut p1,
                None,
                &mut handle,
            );
            if err.0 != 0 {
                bail!(
                    "CreateVirtualDisk 失败 (code {})，需要管理员权限",
                    err.0
                );
            }
            let _ = CloseHandle(handle);
            eprintln!("[vhd] created {path:?} requested={aligned} bytes");
        }
        Ok(())
    }

    /// Attach a VHDX read/write and return its `\\?\Volume{...}\` path.
    pub fn attach(path: &Path) -> Result<String> {
        let path_w = wide(path);
        let storage_type = VIRTUAL_STORAGE_TYPE {
            DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
            VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
        };

        unsafe {
            // 1. open with full access so we can write into it
            let mut open_params = OPEN_VIRTUAL_DISK_PARAMETERS {
                Version: OPEN_VIRTUAL_DISK_VERSION_1,
                Anonymous: OPEN_VIRTUAL_DISK_PARAMETERS_0 {
                    Version1: OPEN_VIRTUAL_DISK_PARAMETERS_0_0 { RWDepth: 1 },
                },
            };
            let mut vhd = HANDLE::default();
            let err = OpenVirtualDisk(
                &storage_type,
                PCWSTR(path_w.as_ptr()),
                windows::Win32::Storage::Vhd::VIRTUAL_DISK_ACCESS_ALL,
                OPEN_VIRTUAL_DISK_FLAG_NONE,
                Some(&mut open_params),
                &mut vhd,
            );
            if err.0 != 0 {
                bail!("OpenVirtualDisk 失败 (code {})", err.0);
            }

            // 2. attach permanently so the volume gets a device path
            let attach_params = ATTACH_VIRTUAL_DISK_PARAMETERS {
                Version: ATTACH_VIRTUAL_DISK_VERSION_1,
                Anonymous: ATTACH_VIRTUAL_DISK_PARAMETERS_0 {
                    Version1: ATTACH_VIRTUAL_DISK_PARAMETERS_0_0 { Reserved: 0 },
                },
            };
            let err = AttachVirtualDisk(
                vhd,
                None,
                windows::Win32::Storage::Vhd::ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME,
                0,
                Some(&attach_params),
                None,
            );
            if err.0 != 0 {
                let _ = CloseHandle(vhd);
                bail!("AttachVirtualDisk 失败 (code {})", err.0);
            }

            // 3. resolve the physical path (the volume device path)
            let mut buf = vec![0u16; 1024];
            let mut len = (buf.len() * 2) as u32;
            let err = windows::Win32::Storage::Vhd::GetVirtualDiskPhysicalPath(
                vhd,
                &mut len,
                windows::core::PWSTR(buf.as_mut_ptr()),
            );
            let _ = CloseHandle(vhd);
            if err.0 != 0 {
                bail!("GetVirtualDiskPhysicalPath 失败 (code {})", err.0);
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Ok(String::from_utf16_lossy(&buf[..end]))
        }
    }

    /// Detach every VHDX currently attached from `path`.
    ///
    /// Two things bite here, both found on a real run:
    ///   * `VIRTUAL_DISK_ACCESS_NONE` cannot open an already-attached disk
    ///     (returns ERROR_ACCESS_DENIED); `GET_INFO` can.
    ///   * the volume still holds drive letters, so any open handle keeps it
    ///     attached. We remove the letters first.
    pub fn detach(path: &Path) -> Result<()> {
        remove_letters_for(path);
        let path_w = wide(path);
        let storage_type = VIRTUAL_STORAGE_TYPE {
            DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
            VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
        };
        unsafe {
            let mut open_params = OPEN_VIRTUAL_DISK_PARAMETERS {
                Version: OPEN_VIRTUAL_DISK_VERSION_1,
                Anonymous: OPEN_VIRTUAL_DISK_PARAMETERS_0 {
                    Version1: OPEN_VIRTUAL_DISK_PARAMETERS_0_0 { RWDepth: 1 },
                },
            };
            let mut vhd = HANDLE::default();
            let err = OpenVirtualDisk(
                &storage_type,
                PCWSTR(path_w.as_ptr()),
                windows::Win32::Storage::Vhd::VIRTUAL_DISK_ACCESS_GET_INFO,
                OPEN_VIRTUAL_DISK_FLAG_NONE,
                Some(&mut open_params),
                &mut vhd,
            );
            if err.0 != 0 {
                bail!("OpenVirtualDisk 失败 (code {})", err.0);
            }
            let err = DetachVirtualDisk(
                vhd,
                windows::Win32::Storage::Vhd::DETACH_VIRTUAL_DISK_FLAG_NONE,
                0,
            );
            let _ = CloseHandle(vhd);
            if err.0 != 0 {
                bail!("DetachVirtualDisk 失败 (code {})", err.0);
            }
        }
        Ok(())
    }

    pub fn is_supported() -> bool {
        // VHDX needs Windows 8+; every supported target qualifies.
        true
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn create(_p: &Path, _s: u64, _k: VhdKind) -> Result<()> {
        bail!("VHDX 仅支持 Windows")
    }
    pub fn attach(_p: &Path) -> Result<String> {
        bail!("VHDX 仅支持 Windows")
    }
    pub fn detach(_p: &Path) -> Result<()> {
        bail!("VHDX 仅支持 Windows")
    }
    pub fn is_supported() -> bool {
        false
    }
}

pub use imp::{attach, create, detach};
#[allow(unused_imports)]
pub use imp::is_supported;

// ── partitioning a freshly attached VHDX ────────────────────────────────

/// A partition to create inside the VHDX.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PartSpec {
    /// "EFI", "MSR", "Basic"
    pub kind: String,
    /// size in bytes; 0 = use the remainder
    pub size_bytes: u64,
}

/// One partition of a planned GPT layout, in **sectors**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectorRange {
    /// "EFI" | "MSR" | "Basic"
    pub kind: String,
    pub first: u64,
    pub last: u64,
}

impl SectorRange {
    pub fn sectors(&self) -> u64 {
        self.last - self.first + 1
    }
    #[allow(dead_code)]
    pub fn bytes(&self, sector: u64) -> u64 {
        self.sectors() * sector
    }
}

/// Plan a GPT layout for `parts` on a disk of `disk_bytes`.
///
/// Pure arithmetic, no I/O — which is exactly why it lives here: the size
/// calculation is where the old `diskpart` path failed with `E_INVALIDARG`
/// (the last partition was given a computed size and overshot the backup
/// header). Testing it directly means a regression shows up in `cargo test`
/// instead of on someone's disk.
///
/// Rules:
///   * the first partition starts at 1 MiB (the Windows alignment default);
///   * the last usable LBA stops 34 sectors before the end, leaving room for
///     the backup GPT header and partition array;
///   * the final partition always consumes the remainder;
///   * EFI is at least 100 MiB, MSR is exactly 16 MiB.
pub fn plan_layout(disk_bytes: u64, sector: u64, parts: &[PartSpec]) -> anyhow::Result<Vec<SectorRange>> {
    const ALIGN: u64 = 1 << 20;
    if disk_bytes < 64 << 20 {
        anyhow::bail!("磁盘太小（{} 字节），无法建立 GPT", disk_bytes);
    }
    let total_sectors = disk_bytes / sector;
    if total_sectors <= 34 {
        anyhow::bail!("磁盘太小，GPT 头之后没有可用扇区");
    }
    let mut cursor = ALIGN / sector;
    let last_usable = total_sectors - 34;
    let mut out = Vec::with_capacity(parts.len());

    for (idx, spec) in parts.iter().enumerate() {
        let is_last = idx + 1 == parts.len();
        let want = match spec.kind.as_str() {
            "EFI" => ((spec.size_bytes.max(100 << 20) + sector - 1) / sector).max(204800),
            "MSR" => 32_768,
            _ => {
                if is_last || spec.size_bytes == 0 {
                    last_usable.saturating_sub(cursor) + 1
                } else {
                    (spec.size_bytes + sector - 1) / sector
                }
            }
        };
        let first = cursor;
        let last = (first + want - 1).min(last_usable);
        if last < first {
            anyhow::bail!("分区 {idx} 没有可用空间");
        }
        cursor = last + 1;
        out.push(SectorRange {
            kind: spec.kind.clone(),
            first,
            last,
        });
    }
    Ok(out)
}

/// Lay out GPT partitions inside an attached VHDX.
///
/// Mirrors what Clonezilla does with `sgdisk --load-backup`: recreate the
/// saved table, don't invent one. We keep the same kinds and relative sizes
/// as the source image.
///
/// ## Why raw IOCTLs instead of `diskpart`
///
/// The previous implementation generated a `diskpart` script and parsed its
/// output. `diskpart` prints in the console code page, so the code had to
/// fall back to "look for ASCII lines containing `error`" — which silently
/// passes on any localized failure message. It also needed a `rescan` because
/// a just-attached VHDX is not in its cached disk list.
///
/// `IOCTL_DISK_SET_DRIVE_LAYOUT_EX` has no text to parse and no cache: the
/// layout is one struct array, written in a single call. The variable-length
/// tail is the only sharp edge, and it is handled by allocating exactly
/// `PartitionCount` entries rather than by guessing.
#[cfg(windows)]
pub fn partition_gpt(device: &str, parts: &[PartSpec]) -> Result<Vec<char>> {
    use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::{
        DRIVE_LAYOUT_INFORMATION_EX, DRIVE_LAYOUT_INFORMATION_EX_0,
        DRIVE_LAYOUT_INFORMATION_GPT, IOCTL_DISK_SET_DRIVE_LAYOUT_EX, IOCTL_DISK_UPDATE_PROPERTIES,
        PARTITION_INFORMATION_EX, PARTITION_INFORMATION_EX_0, PARTITION_INFORMATION_GPT,
        PARTITION_STYLE_GPT,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    /// EFI System Partition
    const PART_EFI: windows::core::GUID = windows::core::GUID::from_u128(
        0xC12A7328_F81F_11D2_BA4B_00A0C93EC93B,
    );
    /// Microsoft Reserved
    const PART_MSR: windows::core::GUID = windows::core::GUID::from_u128(
        0xE3C9E316_0B5C_4DB8_817D_F92DF00215AE,
    );
    /// Basic data
    const PART_BASIC: windows::core::GUID = windows::core::GUID::from_u128(
        0xEBD0A0A2_B9E5_4433_87C0_68B6B72699C7,
    );

    const SECTOR: u64 = 512;
    const ALIGN: u64 = 1 << 20; // 1 MiB, the Windows default

    let path: Vec<u16> = device
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        // GENERIC_READ | GENERIC_WRITE
        let handle = CreateFileW(
            windows::core::PCWSTR(path.as_ptr()),
            0x8000_0000 | 0x4000_0000,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .context("打开 VHDX 磁盘失败（需要管理员权限）")?;
        if handle == INVALID_HANDLE_VALUE {
            bail!("无效的磁盘句柄");
        }

        // ── total size ──
        let mut length_info = windows::Win32::System::Ioctl::GET_LENGTH_INFORMATION::default();
        let mut returned = 0u32;
        DeviceIoControl(
            handle,
            windows::Win32::System::Ioctl::IOCTL_DISK_GET_LENGTH_INFO,
            None,
            0,
            Some(&mut length_info as *mut _ as *mut _),
            std::mem::size_of::<windows::Win32::System::Ioctl::GET_LENGTH_INFORMATION>() as u32,
            Some(&mut returned),
            None,
        )
        .context("读取磁盘容量失败")?;
        let disk_bytes = length_info.Length as u64;

        // ── plan the layout in sectors ──
        let ranges = plan_layout(disk_bytes, SECTOR, parts)?;
        let last_usable = disk_bytes / SECTOR - 34;

        struct Plan {
            guid: windows::core::GUID,
            first: u64,
            last: u64,
            name: &'static str,
            letter: Option<char>,
        }
        let mut plans: Vec<Plan> = Vec::new();
        let mut letters = free_letters().into_iter();

        for r in &ranges {
            let (guid, name) = match r.kind.as_str() {
                "EFI" => (PART_EFI, "EFI"),
                "MSR" => (PART_MSR, "MSR"),
                _ => (PART_BASIC, "Windows"),
            };
            // ESP and the data volume get letters; MSR cannot be mounted.
            let letter = if r.kind == "MSR" {
                None
            } else {
                letters.next()
            };
            plans.push(Plan {
                guid,
                first: r.first,
                last: r.last,
                name,
                letter,
            });
        }

        // ── build the DRIVE_LAYOUT_INFORMATION_EX ──
        //
        // The struct declares `PartitionEntry: [PARTITION_INFORMATION_EX; 1]`
        // and the real array follows it. Allocating a byte buffer sized for
        // `n` entries and casting is the documented way to handle the
        // variable-length tail; writing into a fixed-size struct would
        // overrun it.
        let entry_size = std::mem::size_of::<PARTITION_INFORMATION_EX>();
        let header_size = std::mem::size_of::<DRIVE_LAYOUT_INFORMATION_EX>() - entry_size;
        let total = header_size + entry_size * plans.len();
        let mut buf = vec![0u8; total];

        let layout = buf.as_mut_ptr() as *mut DRIVE_LAYOUT_INFORMATION_EX;
        (*layout).PartitionStyle = PARTITION_STYLE_GPT.0 as u32;
        (*layout).PartitionCount = plans.len() as u32;
        (*layout).Anonymous = DRIVE_LAYOUT_INFORMATION_EX_0 {
            Gpt: DRIVE_LAYOUT_INFORMATION_GPT {
                DiskId: chronos_disk_guid(),
                StartingUsableOffset: ALIGN as i64,
                UsableLength: (last_usable * SECTOR) as i64,
                MaxPartitionCount: 128,
            },
        };

        for (i, p) in plans.iter().enumerate() {
            let entry = buf.as_mut_ptr().add(header_size + i * entry_size)
                as *mut PARTITION_INFORMATION_EX;
            let mut name_units = [0u16; 36];
            for (k, c) in p.name.encode_utf16().take(35).enumerate() {
                name_units[k] = c;
            }
            (*entry).PartitionStyle = PARTITION_STYLE_GPT;
            (*entry).StartingOffset = (p.first * SECTOR) as i64;
            (*entry).PartitionLength = ((p.last - p.first + 1) * SECTOR) as i64;
            (*entry).PartitionNumber = (i + 1) as u32;
            (*entry).RewritePartition = true.into();
            (*entry).IsServicePartition = false.into();
            (*entry).Anonymous = PARTITION_INFORMATION_EX_0 {
                Gpt: PARTITION_INFORMATION_GPT {
                    PartitionType: p.guid,
                    PartitionId: random_guid(),
                    Attributes: windows::Win32::System::Ioctl::GPT_ATTRIBUTES(0),
                    Name: name_units,
                },
            };
        }

        let ok = DeviceIoControl(
            handle,
            IOCTL_DISK_SET_DRIVE_LAYOUT_EX,
            Some(buf.as_ptr() as *const _),
            total as u32,
            None,
            0,
            Some(&mut returned),
            None,
        );
        if let Err(e) = ok {
            let _ = CloseHandle(handle);
            bail!("写入 GPT 分区表失败: {e}（VHDX 是文件，可直接删除重试）");
        }

        // Make Windows re-read the table before anything mounts a volume.
        let _ = DeviceIoControl(
            handle,
            IOCTL_DISK_UPDATE_PROPERTIES,
            None,
            0,
            None,
            0,
            Some(&mut returned),
            None,
        );
        let _ = CloseHandle(handle);

        // ── mount the partitions that should have letters ──
        //
        // Windows assigns mount points by volume GUID path; there is no
        // "give partition N a letter" IOCTL. `SetVolumeMountPointW` needs the
        // volume's GUID path, which is read from the disk's partition list
        // after the layout change settles.
        let mut assigned = Vec::new();
        for (i, p) in plans.iter().enumerate() {
            let Some(letter) = p.letter else { continue };
            if !assign_letter(device, (i + 1) as u32, letter) {
                // leave already-assigned letters in place for cleanup, then fail
                release_letters(&assigned);
                bail!("无法给分区 {} 分配盘符 {letter}:", i + 1);
            }
            assigned.push(letter);
        }

        // The ESP and the data volume need filesystems before use.
        for (i, p) in plans.iter().enumerate() {
            if p.letter.is_none() {
                continue;
            }
            let Some(letter) = p.letter else { continue };
            let fs = if p.guid == PART_EFI { "FAT32" } else { "NTFS" };
            format_volume(letter, fs)?;
            let _ = i;
        }

        Ok(assigned)
    }
}

/// A stable-but-unique disk GUID derived from the current time.
#[cfg(windows)]
fn chronos_disk_guid() -> windows::core::GUID {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u128)
        .unwrap_or(1);
    windows::core::GUID::from_u128(n | (1u128 << 127))
}

#[cfg(windows)]
fn random_guid() -> windows::core::GUID {
    windows::core::GUID::from_u128(uuid::Uuid::new_v4().as_u128())
}

/// Map one partition of an attached disk to a drive letter.
///
/// Mount one partition of an attached disk at `X:\`.
///
/// A drive letter is a *mount point* on a volume, not a property of a
/// partition, so this has to:
///
///   1. enumerate every volume GUID (`\\?\Volume{...}\`) on the system —
///      a freshly partitioned VHDX has one per partition, and none of them
///      have letters yet, so `GetLogicalDrives` cannot find them;
///   2. keep the ones whose disk extent starts at this partition's offset;
///   3. call `SetVolumeMountPointW` on it.
///
/// Returns false when no volume matches yet: a layout change is not always
/// visible immediately, and the caller turns that into a hard error rather
/// than writing to a guess.
#[cfg(windows)]
fn assign_letter(device: &str, partition_number: u32, letter: char) -> bool {
    use windows::Win32::Storage::FileSystem::{
        FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, SetVolumeMountPointW,
    };

    let Some(offset) = partition_offset(device, partition_number) else {
        return false;
    };
    let disk = match disk_number(device) {
        Ok(d) => d,
        Err(_) => return false,
    };

    let mut buf = [0u16; 512];
    let handle = match unsafe { FindFirstVolumeW(&mut buf) } {
        Ok(h) => h,
        Err(_) => return false,
    };

    let mut found = false;
    loop {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
        let volume = String::from_utf16_lossy(&buf[..end]);

        if !volume.is_empty() {
            if let Some((d, ext_offset)) = volume_extent_of_path(&volume) {
                if d.to_string() == disk && ext_offset == offset {
                    let mount = format!("{letter}:\\");
                    let mount_w: Vec<u16> =
                        mount.encode_utf16().chain(std::iter::once(0)).collect();
                    let name_w: Vec<u16> =
                        volume.encode_utf16().chain(std::iter::once(0)).collect();
                    found = unsafe {
                        SetVolumeMountPointW(
                            windows::core::PCWSTR(mount_w.as_ptr()),
                            windows::core::PCWSTR(name_w.as_ptr()),
                        )
                    }
                    .is_ok();
                    break;
                }
            }
        }

        if unsafe { FindNextVolumeW(handle, &mut buf) }.is_err() {
            break;
        }
    }
    let _ = unsafe { FindVolumeClose(handle) };
    found
}

/// `(disk index, byte offset)` for a `\\?\Volume{...}\` path.
#[cfg(windows)]
fn volume_extent_of_path(volume_path: &str) -> Option<(u32, u64)> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    let path: Vec<u16> = volume_path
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
        );
        let _ = CloseHandle(handle);
        ok.ok()?;
        if returned < 8 {
            return None;
        }
        let disk = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let offset = i64::from_le_bytes(buf[8..16].try_into().ok()?);
        Some((disk, offset as u64))
    }
}

/// Starting offset of a partition, in bytes, read from the disk layout.
#[cfg(windows)]
fn partition_offset(device: &str, partition_number: u32) -> Option<u64> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::{
        DRIVE_LAYOUT_INFORMATION_EX, IOCTL_DISK_GET_DRIVE_LAYOUT_EX, PARTITION_INFORMATION_EX,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    let path: Vec<u16> = device.encode_utf16().chain(std::iter::once(0)).collect();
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

        let entry_size = std::mem::size_of::<PARTITION_INFORMATION_EX>();
        let header = std::mem::size_of::<DRIVE_LAYOUT_INFORMATION_EX>() - entry_size;
        let mut buf = vec![0u8; header + entry_size * 128];
        let mut returned = 0u32;
        let ok = DeviceIoControl(
            handle,
            IOCTL_DISK_GET_DRIVE_LAYOUT_EX,
            None,
            0,
            Some(buf.as_mut_ptr() as *mut _),
            buf.len() as u32,
            Some(&mut returned),
            None,
        );
        let _ = CloseHandle(handle);
        ok.ok()?;

        let layout = buf.as_ptr() as *const DRIVE_LAYOUT_INFORMATION_EX;
        let count = (*layout).PartitionCount.min(128);
        for i in 0..count {
            let entry = buf.as_ptr().add(header + i as usize * entry_size)
                as *const PARTITION_INFORMATION_EX;
            if (*entry).PartitionNumber == partition_number {
                return Some((*entry).StartingOffset as u64);
            }
        }
        None
    }
}

/// Format a freshly created partition.
///
/// `FormatVolume` is not exposed by the `windows` crate's FileSystem module
/// in 0.58, so this shells out to `format.com` — the same binary the GUI uses,
/// with no localized output parsing: only the exit code is read.
#[cfg(windows)]
fn format_volume(letter: char, fs: &str) -> Result<()> {
    let out = crate::hidden_command("cmd.exe")
        .args([
            "/C",
            &format!("format {letter}: /FS:{fs} /Q /Y /V:Windows"),
        ])
        .output()
        .context("无法运行 format")?;
    if !out.status.success() {
        bail!(
            "格式化 {letter}: 失败: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn partition_gpt(_v: &str, _p: &[PartSpec]) -> Result<Vec<char>> {
    bail!("仅支持 Windows")
}

// ── file application & boot repair ──────────────────────────────────────

/// Apply a snapshot's files into a mounted volume.
///
/// `dest_root` is the drive letter of the mounted VHDX volume, e.g. `V:\`.
/// Paths recorded as `C:\Users\x` become `V:\Users\x`.
///
/// Files are streamed chunk by chunk: the previous version read each whole
/// file into memory first, so a 20 GB file would have needed 20 GB of RAM.
pub fn apply_files(
    repo: &crate::cas::CasRepo,
    snapshot_id: &str,
    dest_root: &Path,
    progress: Option<&dyn Fn(u64, u64, &str)>,
) -> Result<(u64, u64)> {
    let header = repo.load_snapshot_header(snapshot_id)?;
    let total = header.file_count;
    let root = dest_root.to_path_buf();
    let mut done = 0u64;
    let mut bytes = 0u64;
    let mut failed = 0u64;

    repo.for_each_file(snapshot_id, |f| {
        // strip the drive prefix; the VHDX is mounted at a different letter
        let rel = if f.path.len() > 2 && f.path.as_bytes()[1] == b':' {
            &f.path[3..]
        } else {
            f.path.as_str()
        };
        // Never let a crafted path climb out of the mounted volume: writing
        // to C:\ instead of V:\ is exactly the bug this guards against.
        let Some(target) = crate::image::safe_join(&root, rel) else {
            failed += 1;
            return true;
        };
        if let Some(parent) = target.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::File::create(&target) {
            Ok(mut out) => match repo.restore_file_to(&f, &mut out) {
                Ok(n) => bytes += n,
                Err(_) => failed += 1,
            },
            Err(_) => failed += 1,
        }
        done += 1;
        if let Some(cb) = progress {
            cb(done, total, &f.path);
        }
        true
    })?;

    if failed > 0 {
        eprintln!("[vhd] {failed} 个文件写入失败");
    }
    Ok((done - failed, bytes))
}

/// Run `bcdboot` so the VHDX actually boots.
///
/// This is the step every source agrees you must not hand-roll: the BCD hive
/// is a registry file, and `bcdboot` writes it correctly for both UEFI and
/// BIOS. `windows_dir` is the mounted Windows volume's `\Windows`;
/// `esp_dir` is the mounted EFI System Partition.
pub fn repair_boot(windows_dir: &Path, esp_dir: &Path, firmware: &str) -> Result<String> {
    let fw = match firmware {
        "uefi" | "UEFI" => "UEFI",
        _ => "BIOS",
    };
    let out = crate::hidden_command("bcdboot.exe")
        .arg(windows_dir)
        .arg("/s")
        .arg(esp_dir)
        .arg("/f")
        .arg(fw)
        .output()
        .context("无法启动 bcdboot.exe（需要管理员权限）")?;

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() {
        bail!("bcdboot 失败: {stderr}{stdout}");
    }
    Ok(format!("{stdout}{stderr}").trim().to_string())
}

// ── the safe orchestration ──────────────────────────────────────────────

/// Result of building a bootable VHDX from an image.
#[derive(Debug, Clone, Serialize)]
pub struct VhdBuildResult {
    pub vhd_path: String,
    pub size_bytes: u64,
    pub files_written: u64,
    pub bytes_written: u64,
    pub boot_repaired: bool,
    pub boot_log: String,
    /// steps completed, for the UI's audit trail
    pub steps: Vec<String>,
}

/// Build a bootable VHDX from a captured image.
///
/// **This never touches a physical disk.** The output is one file. If any step
/// fails, the file is deleted and the machine is exactly as it was.
///
/// Order matters and follows the sources above:
///   1. create the VHDX (fails fast if the path exists)
///   2. attach it → get a device path
///   3. partition GPT with the same kinds as the source
///   4. format the volumes
///   5. apply files
///   6. bcdboot
///   7. detach
pub fn build_bootable_vhd(
    repo: &crate::cas::CasRepo,
    store: &crate::image::ImageStore,
    image_id: &str,
    out_path: &Path,
    progress: Option<&dyn Fn(&str, u64, u64)>,
) -> Result<VhdBuildResult> {
    let man = store.load(image_id)?;
    let mut steps = Vec::new();

    // size: source disk, or the sum of volumes, whichever is larger
    let vol_total: u64 = man.volumes.iter().map(|v| v.total_bytes).sum();
    let size = man.disk_size_bytes.max(vol_total).max(64 << 20);

    if out_path.exists() {
        bail!("目标文件已存在，拒绝覆盖: {}", out_path.display());
    }

    let mut guard = CleanupGuard::new(out_path);

    if let Some(cb) = progress {
        cb("创建 VHDX", 0, 6);
    }
    create(out_path, size, VhdKind::Dynamic)?;
    steps.push(format!("创建 VHDX ({:.1} GB)", size as f64 / 1e9));

    if let Some(cb) = progress {
        cb("挂载 VHDX", 1, 6);
    }
    let device = attach(out_path)?;
    guard.attached = true;
    steps.push(format!("挂载为 {device}"));

    // partition: EFI + MSR + one Basic per source volume
    if let Some(cb) = progress {
        cb("写入 GPT 分区表", 2, 6);
    }
    let mut specs = vec![
        PartSpec { kind: "EFI".into(), size_bytes: 100 << 20 },
        PartSpec { kind: "MSR".into(), size_bytes: 16 << 20 },
    ];
    for v in &man.volumes {
        specs.push(PartSpec { kind: "Basic".into(), size_bytes: v.total_bytes.max(1 << 30) });
    }
    // `partition_gpt` assigns the letters itself, in order: the ESP first,
    // then one per Basic volume. Re-deriving them by scanning every mounted
    // drive was how the old code ended up writing an image onto the real C:\.
    let letters = partition_gpt(&device, &specs)?;
    if letters.is_empty() {
        bail!("分区后没有分配到任何盘符");
    }
    steps.push(format!("写入 {} 个分区", specs.len()));

    if let Some(cb) = progress {
        cb("应用文件", 3, 6);
    }

    // mount the first Basic volume and apply the matching snapshot
    let basic: Vec<_> = man
        .volumes
        .iter()
        .filter(|v| v.filesystem.eq_ignore_ascii_case("NTFS"))
        .collect();

    let mut files_written = 0u64;
    let mut bytes_written = 0u64;
    let mut windows_dir: Option<PathBuf> = None;

    for (i, v) in basic.iter().enumerate() {
        // +1: index 0 is the ESP. Using `mount_volume` here re-scanned every
        // drive letter and returned the first one on the machine — usually the
        // real C: — which meant the whole image was written over the system
        // disk instead of into the VHDX.
        let letter = *letters
            .get(i + 1)
            .with_context(|| format!("卷 {} 没有分配盘符", v.letter))?;
        let mount = format!("{letter}:\\");
        let (n, b) = apply_files(repo, &v.snapshot_id, Path::new(&mount), None)?;
        files_written += n;
        bytes_written += b;

        if windows_dir.is_none() && Path::new(&format!("{mount}Windows")).exists() {
            windows_dir = Some(PathBuf::from(format!("{mount}Windows")));
        }
        steps.push(format!("卷 {}: 写入 {n} 个文件", v.letter));
    }

    // boot repair
    let mut boot_repaired = false;
    let mut boot_log = String::new();
    if let Some(win) = &windows_dir {
        if let Some(cb) = progress {
            cb("修复引导", 4, 6);
        }
        // the ESP is the first letter `partition_gpt` assigned
        match letters.first() {
            Some(&esp) => {
                let esp_path = PathBuf::from(format!("{esp}:\\"));
                match repair_boot(win, &esp_path, "uefi") {
                    Ok(log) => {
                        boot_repaired = true;
                        boot_log = log;
                        steps.push("bcdboot 修复 UEFI 引导".into());
                    }
                    Err(e) => {
                        boot_log = e.to_string();
                        steps.push(format!("引导修复失败: {e}"));
                    }
                }
            }
            None => {
                boot_log = "没有 EFI 分区盘符".into();
                steps.push("跳过引导修复：没有 ESP".into());
            }
        }
    } else {
        steps.push("未找到 \\Windows，跳过引导修复".into());
    }

    if let Some(cb) = progress {
        cb("卸载 VHDX", 5, 6);
    }
    // release the drive letters we took, or the volume keeps the VHDX attached
    release_letters(&letters);
    detach(out_path)?;
    guard.attached = false;
    steps.push("已卸载".into());

    guard.disarm();

    Ok(VhdBuildResult {
        vhd_path: out_path.to_string_lossy().to_string(),
        size_bytes: size,
        files_written,
        bytes_written,
        boot_repaired,
        boot_log,
        steps,
    })
}

/// Remove every drive letter that belongs to the volumes of `vhd_path`.
///
/// We cannot query "which letters belong to this VHDX" cheaply, so this is
/// called with the letters we assigned (tracked by the caller) — see
/// `release_letters`. Kept as a no-op fallback when none are known.
#[cfg(windows)]
fn remove_letters_for(_vhd: &Path) {
    // Intentionally empty: the caller releases the specific letters it took,
    // via `diskpart remove letter`. Detaching still works once no handle is
    // open; this hook exists so the intent is documented.
}

#[cfg(not(windows))]
fn remove_letters_for(_vhd: &Path) {}

/// Release drive letters so the VHDX can detach.
///
/// A volume with a mounted letter keeps a handle open, and `DetachVirtualDisk`
/// then fails with ACCESS_DENIED. `DeleteVolumeMountPointW` removes the mount
/// point directly — no shelling out, no text to parse.
#[cfg(windows)]
pub fn release_letters(letters: &[char]) {
    use windows::Win32::Storage::FileSystem::DeleteVolumeMountPointW;
    for l in letters {
        let mount = format!("{l}:\\");
        let wide: Vec<u16> = mount.encode_utf16().chain(std::iter::once(0)).collect();
        let _ = unsafe { DeleteVolumeMountPointW(windows::core::PCWSTR(wide.as_ptr())) };
    }
}

#[cfg(not(windows))]
pub fn release_letters(_letters: &[char]) {}

/// Drive letters not currently in use, preferring late alphabet letters so we
/// do not collide with the user's usual drives (C/D/E/F) or common USB ones.
#[cfg(windows)]
fn free_letters() -> Vec<char> {
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;
    let mask = unsafe { GetLogicalDrives() };
    (b'T'..=b'Z')
        .rev()
        .filter(|&c| mask & (1 << (c - b'A')) == 0)
        .map(|c| c as char)
        .collect()
}

#[cfg(not(windows))]
fn free_letters() -> Vec<char> {
    Vec::new()
}

/// Assign a free drive letter to one partition of an attached VHDX, and prove
/// that the letter belongs to that disk.
///
/// The previous implementation called `assign` with no letter and then asked
/// `GetLogicalDrives` which letters exist — which returns *every* mounted
/// volume, so the caller received `C:` and wrote the image over the system
/// disk. Two rules prevent a repeat:
///
///   1. the letter is chosen up front from the free set;
///   2. after assignment, `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS` is used to
///      confirm the volume really lives on the disk we attached, and the
///      letter is removed again if it does not.
#[cfg(windows)]
pub fn mount_volume(device: &str, partition_index: usize) -> Result<String> {
    let disk_num = disk_number(device)?;
    let letter = *free_letters()
        .first()
        .context("没有可用的盘符")?;

    if !assign_letter(device, (partition_index + 1) as u32, letter) {
        bail!("无法把分区 {} 挂载到 {letter}:", partition_index + 1);
    }

    // Two independent checks that the letter we just created belongs to the
    // disk we attached. A wrong answer here writes an image over the system
    // volume, which is the one failure this feature must never have.
    if !letter_belongs_to(letter, &disk_num) {
        release_letters(&[letter]);
        bail!(
            "盘符 {letter}: 不属于刚挂载的磁盘 {disk_num}，已撤回（拒绝写入错误卷）"
        );
    }
    Ok(format!("{letter}:\\"))
}

#[cfg(not(windows))]
pub fn mount_volume(_d: &str, _i: usize) -> Result<String> {
    bail!("仅支持 Windows")
}

/// Parse the numeric disk index out of `\\?\PhysicalDrive12`.
pub fn disk_number(device: &str) -> Result<String> {
    device
        .rsplit(|c: char| !c.is_ascii_digit())
        .next()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .context("无法从设备路径解析磁盘号")
}

/// Confirm that `letter` is a volume on `disk`.
pub fn letter_belongs_to(letter: char, disk: &str) -> bool {
    match crate::image::disk_index_of_letter(letter) {
        Some(idx) => idx.to_string() == disk,
        None => false,
    }
}

/// Deletes the half-built VHDX if anything fails, so a failed restore leaves
/// no debris and no ambiguity about what state the system is in.
struct CleanupGuard<'a> {
    path: &'a Path,
    attached: bool,
    armed: bool,
}

impl<'a> CleanupGuard<'a> {
    fn new(path: &'a Path) -> Self {
        Self { path, attached: false, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl<'a> Drop for CleanupGuard<'a> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if self.attached {
            let _ = detach(self.path);
        }
        // only remove files we created (create() refuses to overwrite)
        let _ = std::fs::remove_file(self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_to_overwrite_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("exists.vhdx");
        std::fs::write(&p, b"already here").unwrap();
        let err = build_bootable_vhd(
            &crate::cas::CasRepo::open(dir.path().join("repo")).unwrap(),
            &crate::image::ImageStore::open(dir.path().join("images")).unwrap(),
            "nope",
            &p,
            None,
        );
        // fails before touching anything, and the file is intact
        assert!(err.is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"already here");
    }

    #[test]
    fn layout_fits_inside_the_gpt_reserved_area() {
        // 2 GiB disk, EFI + MSR + Basic
        let parts = vec![
            PartSpec { kind: "EFI".into(), size_bytes: 100 << 20 },
            PartSpec { kind: "MSR".into(), size_bytes: 16 << 20 },
            PartSpec { kind: "Basic".into(), size_bytes: 0 },
        ];
        let ranges = plan_layout(2 << 30, 512, &parts).unwrap();
        assert_eq!(ranges.len(), 3);

        let total = 2u64 << 30;
        let last_usable = total / 512 - 34;

        assert_eq!(ranges[0].first, 2048, "starts at 1 MiB");
        for r in &ranges {
            assert!(r.last <= last_usable, "partition ends before the backup GPT");
            assert!(r.last >= r.first);
        }
        // no overlaps, no gaps between consecutive partitions
        for w in ranges.windows(2) {
            assert_eq!(w[1].first, w[0].last + 1, "partitions are contiguous");
        }
        // the last one consumes the remainder
        assert_eq!(ranges[2].last, last_usable);
    }

    #[test]
    fn layout_refuses_when_the_disk_cannot_hold_the_plan() {
        // 100 MiB disk, 100 MiB EFI + a Basic partition: there is no room for
        // the second one. This must be a clean error, never an overrun.
        let parts = vec![
            PartSpec { kind: "EFI".into(), size_bytes: 100 << 20 },
            PartSpec { kind: "Basic".into(), size_bytes: 0 },
        ];
        let err = plan_layout(100 << 20, 512, &parts).unwrap_err().to_string();
        assert!(err.contains("没有可用空间"), "{err}");
    }

    #[test]
    fn layout_stays_within_a_small_but_sufficient_disk() {
        // 400 MiB: EFI 100 MiB + MSR 16 MiB leaves a real Basic partition.
        let parts = vec![
            PartSpec { kind: "EFI".into(), size_bytes: 100 << 20 },
            PartSpec { kind: "MSR".into(), size_bytes: 16 << 20 },
            PartSpec { kind: "Basic".into(), size_bytes: 0 },
        ];
        let ranges = plan_layout(400 << 20, 512, &parts).unwrap();
        let last_usable = (400u64 << 20) / 512 - 34;
        for r in &ranges {
            assert!(r.last <= last_usable, "no partition may reach the backup GPT");
        }
        assert!(ranges[2].sectors() * 512 > 200 << 20, "Basic gets the remainder");
    }

    #[test]
    fn layout_rejects_a_disk_too_small_for_gpt() {
        assert!(plan_layout(1 << 20, 512, &[]).is_err());
    }

    #[test]
    fn layout_honours_an_explicit_basic_size() {
        let parts = vec![
            PartSpec { kind: "EFI".into(), size_bytes: 100 << 20 },
            PartSpec { kind: "Basic".into(), size_bytes: 1 << 30 },
            PartSpec { kind: "Basic".into(), size_bytes: 0 },
        ];
        let ranges = plan_layout(8 << 30, 512, &parts).unwrap();
        let basic = &ranges[1];
        assert_eq!(basic.sectors() * 512, 1 << 30);
        // the third one still takes everything that is left
        assert!(ranges[2].sectors() > basic.sectors());
    }

    #[test]
    fn layout_handles_4k_sectors() {
        let parts = vec![
            PartSpec { kind: "EFI".into(), size_bytes: 100 << 20 },
            PartSpec { kind: "MSR".into(), size_bytes: 16 << 20 },
            PartSpec { kind: "Basic".into(), size_bytes: 0 },
        ];
        let ranges = plan_layout(2 << 30, 4096, &parts).unwrap();
        let last_usable = (2u64 << 30) / 4096 - 34;
        assert_eq!(ranges[2].last, last_usable);
        assert_eq!(ranges[0].first, (1 << 20) / 4096);
    }

    #[test]
    fn apply_files_rewrites_drive_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let repo = crate::cas::CasRepo::open(dir.path().join("repo")).unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("Users")).unwrap();
        std::fs::write(src.join("Users").join("a.txt"), b"hello").unwrap();

        let snap = crate::cas::ingest_tree(&repo, &src, "t").unwrap();
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let (n, _b) = apply_files(&repo, &snap.id, &dest, None).unwrap();
        assert_eq!(n, 1);
        // the file landed under dest, without the drive prefix
        let mut found = false;
        for e in walkdir::WalkDir::new(&dest).into_iter().filter_map(|e| e.ok()) {
            if e.file_name() == "a.txt" {
                found = true;
                assert_eq!(std::fs::read(e.path()).unwrap(), b"hello");
            }
        }
        assert!(found, "file was applied");
    }
}
