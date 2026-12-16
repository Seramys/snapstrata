//! Is the scan itself fast enough, and does progress fire?
use std::io::Write;
use std::time::Instant;

fn main() {
    let mut log = String::new();
    let dir = std::env::temp_dir().join("chronos-scan-probe");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // 500 small files
    for i in 0..500 {
        std::fs::write(dir.join(format!("f{i}.txt")), format!("payload {i}").repeat(20)).unwrap();
    }

    let repo = chronos_lib::cas_probe::open(&dir.join("repo")).unwrap();
    let t0 = Instant::now();
    // ingestion is parallel, so the counter must be atomic
    use std::sync::atomic::{AtomicU64, Ordering};
    let ticks = AtomicU64::new(0);
    let samples = std::sync::Mutex::new(Vec::<String>::new());
    let cb = |files: u64, bytes: u64, _cur: &str| {
        let t = ticks.fetch_add(1, Ordering::Relaxed) + 1;
        if t <= 3 || files % 100 == 0 {
            if let Ok(mut v) = samples.lock() {
                v.push(format!("  progress: {files} files, {bytes} B"));
            }
        }
    };
    match chronos_lib::cas_probe::ingest_with(&repo, &dir, "probe", &cb) {
        Ok(s) => {
            if let Ok(v) = samples.lock() {
                for l in v.iter() {
                    log.push_str(l);
                    log.push('\n');
                }
            }
            log.push_str(&format!(
                "OK {} files in {:?}, {} ticks, {} bytes new\n",
                s.file_count, t0.elapsed(), ticks.load(Ordering::Relaxed), s.incremental_bytes
            ));
        }
        Err(e) => log.push_str(&format!("ERR {e}\n")),
    }

    print!("{log}");
    let _ = std::fs::File::create(chronos_lib::diag::path("scan_probe.txt"))
        .and_then(|mut f| f.write_all(log.as_bytes()));
}
