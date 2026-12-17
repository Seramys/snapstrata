//! Smoke test the real commands the UI calls, so a broken path is caught
//! before the user ever opens the app.
use std::io::Write;

fn main() {
    let mut log = String::new();
    log.push_str(&format!("elevated: {}\n", chronos_lib::vss_probe::is_elevated()));

    // 1. machine info must reflect this machine
    match chronos_lib::sysinfo_probe::machine(&[], 0) {
        Ok(m) => {
            log.push_str(&format!(
                "machine: {} / {} / {}\n",
                m.hostname, m.os, m.arch
            ));
            log.push_str(&format!(
                "  volumes: {}  disks: {}  total: {} GB  used: {} GB\n",
                m.volumes.len(),
                m.disks.len(),
                m.total_bytes / (1 << 30),
                m.used_bytes / (1 << 30)
            ));
            for v in &m.volumes {
                log.push_str(&format!(
                    "  {}: {} {} used={}GB free={}GB fixed={}\n",
                    v.letter, v.label, v.filesystem,
                    v.used_bytes / (1 << 30), v.free_bytes / (1 << 30), v.is_fixed
                ));
            }
            for d in &m.disks {
                log.push_str(&format!(
                    "  disk{}: {} {}GB parts={}\n",
                    d.index, d.partition_style, d.size_bytes / (1 << 30), d.partitions.len()
                ));
            }
        }
        Err(e) => log.push_str(&format!("machine ERR {e}\n")),
    }

    // 2. a real scan of a small folder, with progress counted
    let dir = std::env::temp_dir().join("chronos-smoke");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for i in 0..200 {
        std::fs::write(dir.join(format!("s{i}.txt")), vec![b'x'; 2000]).unwrap();
    }
    let repo = chronos_lib::cas_probe::open(&dir.join("repo")).unwrap();
    use std::sync::atomic::{AtomicU64, Ordering};
    let ticks = AtomicU64::new(0);
    let t0 = std::time::Instant::now();
    let cb = |_f: u64, _b: u64, _p: &str| {
        ticks.fetch_add(1, Ordering::Relaxed);
    };
    match chronos_lib::cas_probe::ingest_with(&repo, &dir, "smoke", &cb) {
        Ok(s) => log.push_str(&format!(
            "scan: {} files, {:?}, {} progress ticks\n",
            s.file_count, t0.elapsed(), ticks.load(Ordering::Relaxed)
        )),
        Err(e) => log.push_str(&format!("scan ERR {e}\n")),
    }

    print!("{log}");
    let _ = std::fs::File::create(chronos_lib::diag::path("smoke_test.txt"))
        .and_then(|mut f| f.write_all(log.as_bytes()));
}
