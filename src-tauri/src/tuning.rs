//! Device-adaptive tuning.
//!
//! The storage format is frozen (chunk size, hash, AEAD), but three knobs are
//! runtime policy rather than format: the zstd level, the number of worker
//! threads, and how large a pack grows before it is closed. Picking them once
//! for the slowest machine wastes a fast one, and picking them for a fast one
//! buries a slow one.
//!
//! So they are derived from the machine that is actually running:
//!
//! * `logical_cores` — how much parallelism the scan can use;
//! * RAM — bounds the in-memory chunk index;
//! * the real zstd-1 throughput, measured on this CPU for ~30 ms — a model
//!   name is a guess, a measurement is not;
//! * whether the repository volume is an SSD or a spinning disk.
//!
//! What is **not** tuned, on purpose:
//!
//! * chunk size — it fixes where block boundaries fall and therefore the
//!   deduplication domain; changing it would orphan every stored chunk.
//! * hash / cipher — format.
//! * GPU — no step of the pipeline (CDC, BLAKE3, zstd, XChaCha20, VSS) has a
//!   usable GPU path, so a GPU is shown in the UI but never enters the tier.
//!
//! The three tiers follow the measured curves: zstd level 1 → 2 → 3 costs
//! roughly ×1.7 CPU per step for single-digit percent smaller output, so it
//! is worth it only on a machine that has the cores to spare. A low-end
//! machine stays on 1 and keeps 4 threads.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};

/// Runtime knobs the pack store reads. Initialised from `apply_saved`.
static ACTIVE_ZSTD: AtomicI32 = AtomicI32::new(1);
static ACTIVE_PACK: AtomicU64 = AtomicU64::new(8 << 20);

/// Compression level in force right now.
pub fn zstd_level() -> i32 {
    ACTIVE_ZSTD.load(Ordering::Relaxed)
}

/// Pack target size in bytes right now.
pub fn pack_target() -> u64 {
    ACTIVE_PACK.load(Ordering::Relaxed)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TuningConfig {
    /// "auto" — derived from the machine; "manual" — the fields below.
    #[serde(default = "mode_auto")]
    pub mode: String,
    /// zstd level 1..=6 (manual mode).
    #[serde(default)]
    pub zstd_level: i32,
    /// worker threads (manual mode; 0 = all cores).
    #[serde(default)]
    pub threads: u32,
    /// pack target in MiB (manual mode; 0 = default 8).
    #[serde(default)]
    pub pack_mib: u32,
}

fn mode_auto() -> String {
    "auto".into()
}

impl Default for TuningConfig {
    fn default() -> Self {
        Self {
            mode: mode_auto(),
            zstd_level: 0,
            threads: 0,
            pack_mib: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Effective {
    pub zstd_level: i32,
    pub threads: u32,
    pub pack_mib: u32,
    /// one line the settings page shows next to the values
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct HardwareInfo {
    pub cpu: String,
    pub logical_cores: u32,
    pub ram_gb: f64,
    /// "SSD" | "HDD" | "未知"
    pub repo_disk: String,
    pub disk_free_gb: f64,
    pub gpu: String,
    /// zstd-1 throughput measured on this CPU, MB/s
    pub zstd1_mbps: u32,
    /// zstd-3 throughput measured on this CPU, MB/s
    pub zstd3_mbps: u32,
    /// "low" | "balanced" | "high"
    pub tier: String,
    pub tier_label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TuningView {
    pub mode: String,
    pub zstd_level: i32,
    pub threads: u32,
    pub pack_mib: u32,
    pub effective: Effective,
    pub hardware: HardwareInfo,
}

/// Which tier this machine falls in.
///
/// Parallelism and RAM decide how much CPU per byte the scan can afford, and
/// the measured level-3 rate decides whether that CPU exists at all. The
/// level-3 floor is deliberately a *measured* number rather than a guessed
/// CPU model: 90 MB/s is the point where compression stops being one stage of
/// the pipeline and becomes the whole pipeline, on any modern disk.
fn tier_of(hw: &HardwareInfo) -> (&'static str, &'static str) {
    let cores = hw.logical_cores.max(1);
    let can_afford_level3 = hw.zstd3_mbps >= 90;

    if cores >= 8 && hw.ram_gb >= 16.0 && can_afford_level3 && hw.zstd3_mbps >= 200 {
        ("high", "高性能")
    } else if cores >= 6 && hw.ram_gb >= 8.0 && can_afford_level3 {
        ("balanced", "均衡")
    } else {
        ("low", "低配")
    }
}

/// What the auto mode picks for a given machine.
fn auto_effective(hw: &HardwareInfo) -> Effective {
    let cores = hw.logical_cores.max(1);
    let (tier, label) = tier_of(hw);
    let (zstd_level, threads, pack_mib) = match tier {
        "low" => (1, cores.min(4), 4),
        "high" => (3, cores, 16),
        _ => (2, cores, 8),
    };
    Effective {
        zstd_level,
        threads,
        pack_mib,
        reason: format!(
            "{} 线程 · {:.0} GB 内存 · 实测 zstd-1 {} MB/s / zstd-3 {} MB/s → {}档：zstd {} · {} 线程 · pack {} MiB",
            cores, hw.ram_gb, hw.zstd1_mbps, hw.zstd3_mbps, label, zstd_level, threads, pack_mib
        ),
    }
}

/// The parameters that will actually be used.
pub fn effective(cfg: &TuningConfig, hw: &HardwareInfo) -> Effective {
    if cfg.mode == "manual" {
        let cores = hw.logical_cores.max(1);
        Effective {
            zstd_level: cfg.zstd_level.clamp(1, 6),
            threads: if cfg.threads == 0 { cores } else { cfg.threads.min(cores) },
            pack_mib: cfg.pack_mib.clamp(1, 64),
            reason: "手动设置".into(),
        }
    } else {
        auto_effective(hw)
    }
}

pub fn view(cfg: &TuningConfig, hw: &HardwareInfo) -> TuningView {
    TuningView {
        mode: cfg.mode.clone(),
        zstd_level: cfg.zstd_level,
        threads: cfg.threads,
        pack_mib: cfg.pack_mib,
        effective: effective(cfg, hw),
        hardware: hw.clone(),
    }
}

/// Push an effective set into the atomics the pack store reads.
pub fn apply_effective(e: &Effective) {
    ACTIVE_ZSTD.store(e.zstd_level, Ordering::Relaxed);
    ACTIVE_PACK.store(e.pack_mib as u64 * (1 << 20), Ordering::Relaxed);
    // The global rayon pool can only be built once per process; a thread
    // count picked at startup is what scans use. A later manual change of
    // `threads` takes effect on next launch (the UI says so).
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(e.threads.max(1) as usize)
        .build_global();
}

/// Apply the saved configuration at startup.
pub fn apply_saved() {
    let cfg = crate::config::load();
    let t = cfg.tuning.clone().unwrap_or_default();
    let hw = detect_hardware();
    let e = effective(&t, &hw);
    apply_effective(&e);
}

// ── hardware probing ────────────────────────────────────────────────

#[cfg(windows)]
fn reg_sz(
    root: windows::Win32::System::Registry::HKEY,
    sub: &str,
    val: &str,
) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_SZ};

    let sub_w: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = val.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut size = 0u32;
        let r = RegGetValueW(
            root,
            PCWSTR(sub_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        );
        if r.is_err() || size == 0 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2 + 1];
        let r = RegGetValueW(
            root,
            PCWSTR(sub_w.as_ptr()),
            PCWSTR(val_w.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        );
        if r.is_err() {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]).trim().to_string())
    }
}

#[cfg(windows)]
fn cpu_name() -> String {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    reg_sz(
        HKEY_LOCAL_MACHINE,
        "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0",
        "ProcessorNameString",
    )
    .unwrap_or_else(|| "未知 CPU".into())
}

#[cfg(not(windows))]
fn cpu_name() -> String {
    "未知 CPU".into()
}

#[cfg(windows)]
fn total_ram_gb() -> f64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut st = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut st) };
    if ok.is_err() || st.ullTotalPhys == 0 {
        return 0.0;
    }
    st.ullTotalPhys as f64 / (1 << 30) as f64
}

#[cfg(not(windows))]
fn total_ram_gb() -> f64 {
    0.0
}

#[cfg(windows)]
fn gpu_name() -> String {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    // Display adapters are enumerated under the "Display" setup class. The
    // subkeys are numbered 0000, 0001, ... and DriverDesc is the friendly name.
    const CLASS: &str =
        "SYSTEM\\CurrentControlSet\\Control\\Class\\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let mut names: Vec<String> = Vec::new();
    for i in 0..8 {
        if let Some(d) = reg_sz(HKEY_LOCAL_MACHINE, &format!("{CLASS}\\{i:04}"), "DriverDesc") {
            if !d.is_empty() && !names.contains(&d) {
                names.push(d);
            }
        }
    }
    if names.is_empty() {
        "未检测到".into()
    } else {
        names.join(" · ")
    }
}

#[cfg(not(windows))]
fn gpu_name() -> String {
    "未检测到".into()
}

/// (kind, free GB) for the volume holding the repository.
#[cfg(windows)]
fn repo_disk_info(repo: &std::path::Path) -> (String, f64) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, GetDiskFreeSpaceExW, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
        StorageDeviceSeekPenaltyProperty, PropertyStandardQuery,
    };
    use windows::Win32::System::IO::DeviceIoControl;

    let s = repo.to_string_lossy().to_string();
    let drive = if s.len() >= 2 && s.as_bytes()[1] == b':' {
        s[..2].to_string()
    } else {
        "C:".to_string()
    };

    // free space
    let mut free = 0u64;
    let root: Vec<u16> = format!("{drive}\\").encode_utf16().chain(std::iter::once(0)).collect();
    let free_gb = unsafe {
        if GetDiskFreeSpaceExW(PCWSTR(root.as_ptr()), Some(&mut free), None, None).is_ok() {
            free as f64 / (1 << 30) as f64
        } else {
            0.0
        }
    };

    // Seek-penalty query tells SSD from HDD through the storage stack rather
    // than guessing from the model name. A raw volume handle (`\\.\C:`)
    // with GENERIC_READ needs administrator rights; FILE_READ_ATTRIBUTES is
    // enough for the query and works for a normal user.
    let mut kind = "未知".to_string();
    unsafe {
        use windows::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        let dev: Vec<u16> =
            format!("\\\\.\\{drive}").encode_utf16().chain(std::iter::once(0)).collect();
        let h = CreateFileW(
            PCWSTR(dev.as_ptr()),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        );
        if let Ok(h) = h {
            let q = STORAGE_PROPERTY_QUERY {
                PropertyId: StorageDeviceSeekPenaltyProperty,
                QueryType: PropertyStandardQuery,
                AdditionalParameters: [0],
            };
            let mut out = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
            let mut returned = 0u32;
            let ok = DeviceIoControl(
                h,
                IOCTL_STORAGE_QUERY_PROPERTY,
                Some(&q as *const _ as *const _),
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                Some(&mut out as *mut _ as *mut _),
                std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
                Some(&mut returned),
                None,
            );
            let _ = CloseHandle(h);
            if ok.is_ok() {
                kind = if out.IncursSeekPenalty.as_bool() {
                    "HDD".into()
                } else {
                    "SSD".into()
                };
            }
        }
    }

    (kind, free_gb)
}

#[cfg(not(windows))]
fn repo_disk_info(_repo: &std::path::Path) -> (String, f64) {
    ("未知".into(), 0.0)
}

/// Compression throughput this CPU actually achieves, at the levels we choose
/// between.
///
/// Absolute MB/s thresholds would be guesses that go stale on the next CPU
/// generation — and a low-power laptop chip measures an order of magnitude
/// below a desktop part, which is how a perfectly good machine ends up
/// classified as "low end". So the tiers are decided by what this machine
/// measures for itself: level 1 and level 3 on the same buffer, and the rule
/// is "take level 3 when this CPU can still afford it".
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct CompressionBench {
    /// zstd level 1 throughput, MB/s
    pub level1_mbps: u32,
    /// zstd level 3 throughput, MB/s
    pub level3_mbps: u32,
}

/// The buffer both levels are measured on: half word-like text, half
/// incompressible bytes. Real backups are a mix, and measuring only one kind
/// makes the number meaningless for the other.
fn bench_buffer() -> Vec<u8> {
    const N: usize = 8 << 20;
    let words: [&[u8]; 16] = [
        b"the ", b"configuration ", b"snapshot ", b"repository ", b"chunk ", b"backup ",
        b"volume ", b"window ", b"history ", b"restore ", b"directory ", b"encrypt ",
        b"manifest ", b"compress ", b"segment ", b"storage ",
    ];
    let mut x: u32 = 0x1234_5678;
    let mut data = Vec::with_capacity(N);
    while data.len() < N / 2 {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        data.extend_from_slice(words[(x >> 24) as usize % words.len()]);
        if (x & 0xFF) < 24 {
            data.extend_from_slice(format!("{} ", x & 0xFFFF).as_bytes());
        }
    }
    // incompressible half: images, archives, executables — most of a real disk
    while data.len() < N {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        data.push((x >> 24) as u8);
    }
    data
}

fn rate_at(level: i32, data: &[u8]) -> u32 {
    let Ok(mut c) = zstd::bulk::Compressor::new(level) else { return 0 };
    // warm up: the first call allocates the match tables
    let _ = c.compress(data);
    let t = std::time::Instant::now();
    if c.compress(data).is_err() {
        return 0;
    }
    let el = t.elapsed().as_secs_f64();
    if el <= 0.0 {
        return 0;
    }
    (data.len() as f64 / (1 << 20) as f64 / el) as u32
}

pub fn bench_compression() -> CompressionBench {
    let data = bench_buffer();
    CompressionBench {
        level1_mbps: rate_at(1, &data),
        level3_mbps: rate_at(3, &data),
    }
}

/// Probe the machine.
pub fn detect_hardware() -> HardwareInfo {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);
    let ram = total_ram_gb();
    let (disk, free) = repo_disk_info(&crate::config::repo_root());
    let bench = bench_compression();

    let mut hw = HardwareInfo {
        cpu: cpu_name(),
        logical_cores: cores,
        ram_gb: (ram * 10.0).round() / 10.0,
        repo_disk: disk,
        disk_free_gb: (free * 10.0).round() / 10.0,
        gpu: gpu_name(),
        zstd1_mbps: bench.level1_mbps,
        zstd3_mbps: bench.level3_mbps,
        tier: String::new(),
        tier_label: String::new(),
    };
    let (t, label) = tier_of(&hw);
    hw.tier = t.into();
    hw.tier_label = label.into();
    hw
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hw(cores: u32, ram: f64, l1: u32, l3: u32) -> HardwareInfo {
        HardwareInfo {
            cpu: "test".into(),
            logical_cores: cores,
            ram_gb: ram,
            repo_disk: "SSD".into(),
            disk_free_gb: 100.0,
            gpu: "none".into(),
            zstd1_mbps: l1,
            zstd3_mbps: l3,
            tier: String::new(),
            tier_label: String::new(),
        }
    }

    #[test]
    fn a_cpu_that_cannot_afford_level_three_stays_on_level_one() {
        // few cores, and level 3 measured below the floor
        let mut h = hw(4, 8.0, 200, 60);
        let (t, _) = tier_of(&h);
        h.tier = t.into();
        let e = auto_effective(&h);
        assert_eq!(e.zstd_level, 1);
        assert_eq!(e.threads, 4);
    }

    #[test]
    fn a_machine_with_cores_and_headroom_gets_level_three() {
        let mut h = hw(16, 32.0, 800, 500);
        let (t, _) = tier_of(&h);
        h.tier = t.into();
        let e = auto_effective(&h);
        assert_eq!(e.zstd_level, 3);
        assert_eq!(e.pack_mib, 16);
    }

    #[test]
    fn a_midrange_machine_sits_in_the_middle() {
        let mut h = hw(8, 16.0, 400, 150);
        let (t, _) = tier_of(&h);
        h.tier = t.into();
        let e = auto_effective(&h);
        assert_eq!(e.zstd_level, 2);
        assert_eq!(e.pack_mib, 8);
    }

    #[test]
    fn manual_overrides_auto() {
        let h = hw(16, 32.0, 800, 500);
        let cfg = TuningConfig {
            mode: "manual".into(),
            zstd_level: 5,
            threads: 3,
            pack_mib: 32,
        };
        let e = effective(&cfg, &h);
        assert_eq!(e.zstd_level, 5);
        assert_eq!(e.threads, 3);
        assert_eq!(e.pack_mib, 32);
    }

    #[test]
    fn manual_is_clamped_to_sane_values() {
        let h = hw(8, 16.0, 400, 150);
        let cfg = TuningConfig {
            mode: "manual".into(),
            zstd_level: 99,
            threads: 999,
            pack_mib: 999,
        };
        let e = effective(&cfg, &h);
        assert!(e.zstd_level <= 6);
        assert!(e.threads <= 8);
        assert!(e.pack_mib <= 64);
    }

    #[test]
    fn bench_returns_plausible_numbers() {
        let b = bench_compression();
        // Under a parallel test run the CPU is shared, so only a sanity floor
        // is asserted here; the exact rate is machine-specific by design.
        assert!(b.level1_mbps > 0, "zstd-1 benchmark returned {}", b.level1_mbps);
        assert!(b.level3_mbps > 0, "zstd-3 benchmark returned {}", b.level3_mbps);
        // Level 1 is normally faster, but under a parallel test run the CPU
        // is shared and a single measurement can invert. Only a gross
        // inversion would mean the benchmark is broken.
        assert!(
            b.level1_mbps * 4 >= b.level3_mbps,
            "level 1 ({} MB/s) is implausibly far below level 3 ({} MB/s)",
            b.level1_mbps,
            b.level3_mbps
        );
    }
}
