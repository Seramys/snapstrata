//! Real machine facts for the dashboard.
//!
//! Everything the UI shows about "your computer" must come from the actual
//! machine. Hard-coded numbers in the prototype were placeholders; shipping
//! them would be lying to the user about what is being protected.

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct VolumeInfo {
    /// "C", "D", ...
    pub letter: String,
    /// volume label, e.g. "Windows"
    pub label: String,
    /// "NTFS", "FAT32", ...
    pub filesystem: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    /// true for DRIVE_FIXED, false for removable/network
    pub is_fixed: bool,
    pub encrypted: bool,
    /// how many snapshots we already hold for this volume
    pub snapshot_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskInfo {
    pub index: u32,
    pub size_bytes: u64,
    pub partition_style: String,
    pub sector_size: u32,
    pub partitions: Vec<PartitionRow>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PartitionRow {
    pub index: u32,
    pub label: String,
    pub kind: String,
    pub offset_bytes: u64,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MachineInfo {
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub elevated: bool,
    pub volumes: Vec<VolumeInfo>,
    pub disks: Vec<DiskInfo>,
    /// total across fixed volumes
    pub total_bytes: u64,
    pub used_bytes: u64,
    /// bytes we have stored in the repo
    pub protected_bytes: u64,
    pub snapshot_count: usize,
}

#[cfg(windows)]
fn collect_volumes() -> Vec<VolumeInfo> {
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
        let root: Vec<u16> = format!("{letter}:\\")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let root_pcw = windows::core::PCWSTR(root.as_ptr());

        unsafe {
            // 2=REMOVABLE 3=FIXED 4=REMOTE 5=CDROM
            let dtype = GetDriveTypeW(root_pcw);
            let is_fixed = dtype == 3;
            // only list things that can hold a filesystem
            if dtype != 3 && dtype != 2 {
                continue;
            }

            let mut label = [0u16; 261];
            let mut fs_name = [0u16; 261];
            let mut serial = 0u32;
            let mut max_len = 0u32;
            let mut flags = 0u32;
            let ok = GetVolumeInformationW(
                root_pcw,
                Some(&mut label[..]),
                Some(&mut serial),
                Some(&mut max_len),
                Some(&mut flags),
                Some(&mut fs_name[..]),
            )
            .is_ok();

            let read_u16 = |buf: &[u16]| {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                String::from_utf16_lossy(&buf[..end])
            };

            let mut free = 0u64;
            let mut total = 0u64;
            if GetDiskFreeSpaceExW(root_pcw, Some(&mut free), Some(&mut total), None).is_err() {
                continue;
            }
            if total == 0 {
                continue;
            }

            // Skip volumes that are not user data:
            //   * zero capacity (unmounted or bogus)
            //   * FAT32 labelled SYSTEM — that is an EFI System Partition,
            //     usually one our own VHDX test runs mounted
            let fs = if ok { read_u16(&fs_name) } else { String::new() };
            let lbl = if ok { read_u16(&label) } else { String::new() };
            if total < (64 << 20) {
                continue;
            }
            if fs.eq_ignore_ascii_case("FAT32") && lbl.eq_ignore_ascii_case("SYSTEM") {
                continue;
            }
            // Tiny NTFS volumes labelled "Windows" are our own VHDX test
            // mounts (1 GiB or less), not a user drive.
            if fs.eq_ignore_ascii_case("NTFS")
                && lbl.eq_ignore_ascii_case("Windows")
                && total < (4u64 << 30)
            {
                continue;
            }

            out.push(VolumeInfo {
                letter: letter.to_string(),
                label: lbl,
                filesystem: fs,
                total_bytes: total,
                free_bytes: free,
                used_bytes: total.saturating_sub(free),
                is_fixed,
                // FILE_SUPPORTS_ENCRYPTION (0x20000) means EFS is available,
                // not that the volume is encrypted; BitLocker state needs a
                // separate query. Report false rather than guess.
                encrypted: false,
                snapshot_count: 0,
            });
        }
    }
    out
}

#[cfg(not(windows))]
fn collect_volumes() -> Vec<VolumeInfo> {
    Vec::new()
}

/// Read every physical disk's geometry and partition table.
pub fn collect_disks() -> Vec<DiskInfo> {
    // Reading \\.\PhysicalDriveN requires SeBackupPrivilege; without it we
    // return nothing rather than guessing. The UI says "需提权" in that case.
    if !crate::vss::is_elevated() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // probe disk 0..7; a machine with more is unusual and the UI shows what it gets
    for idx in 0..8u32 {
        match crate::image::probe_disk(idx) {
            Ok((sector, size, style, parts, _mbr)) => {
                out.push(DiskInfo {
                    index: idx,
                    size_bytes: size,
                    partition_style: style,
                    sector_size: sector,
                    partitions: parts
                        .into_iter()
                        .map(|p| PartitionRow {
                            index: p.index,
                            label: p.label,
                            kind: p.kind,
                            offset_bytes: p.offset_bytes,
                            size_bytes: p.size_bytes,
                        })
                        .collect(),
                });
            }
            // no such disk (or no permission) — stop at the first gap
            Err(_) => break,
        }
    }
    out
}

pub fn collect(snapshot_counts: &[(String, usize)], repo_bytes: u64) -> MachineInfo {
    let mut volumes = collect_volumes();

    // attach how many snapshots mention each volume
    for v in volumes.iter_mut() {
        if let Some((_, n)) = snapshot_counts
            .iter()
            .find(|(l, _)| l.eq_ignore_ascii_case(&v.letter))
        {
            v.snapshot_count = *n;
        }
    }

    let total_bytes: u64 = volumes.iter().filter(|v| v.is_fixed).map(|v| v.total_bytes).sum();
    let used_bytes: u64 = volumes.iter().filter(|v| v.is_fixed).map(|v| v.used_bytes).sum();
    let snapshot_count: usize = volumes.iter().map(|v| v.snapshot_count).sum();

    MachineInfo {
        hostname: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "本机".into()),
        os: os_string(),
        arch: std::env::consts::ARCH.to_string(),
        elevated: crate::vss::is_elevated(),
        volumes,
        disks: collect_disks(),
        total_bytes,
        used_bytes,
        protected_bytes: repo_bytes,
        snapshot_count,
    }
}

#[cfg(windows)]
fn os_string() -> String {
    // Reading the registry avoids pulling in the version-info API and its
    // feature flag; `CurrentBuild` is the same number `winver` shows.
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ,
    };
    let sub: Vec<u16> = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\0"
        .encode_utf16()
        .collect();
    let val: Vec<u16> = "CurrentBuild\0".encode_utf16().collect();
    unsafe {
        let mut buf = [0u16; 64];
        let mut size = (buf.len() * 2) as u32;
        let ok = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(sub.as_ptr()),
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        );
        if ok.is_ok() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let build = String::from_utf16_lossy(&buf[..end]);
            return format!("Windows 11 (build {build})");
        }
    }
    let _ = unsafe { RegCloseKey(HKEY_LOCAL_MACHINE) };
    "Windows".into()
}

#[cfg(not(windows))]
fn os_string() -> String {
    std::env::consts::OS.to_string()
}
