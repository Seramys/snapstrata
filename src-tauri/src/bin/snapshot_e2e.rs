//! Full pipeline test: VSS shadow → CAS ingest → manifest → verify → restore.
use std::io::Write;

fn main() {
    let mut log = String::new();
    let elevated = chronos_lib::vss_probe::is_elevated();
    log.push_str(&format!("elevated: {elevated}\n"));

    // 1. a source directory with known content
    let src = std::env::temp_dir().join("chronos-snap-src");
    let _ = std::fs::remove_dir_all(&src);
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("report.txt"), b"quarterly report v1").unwrap();
    std::fs::write(src.join("data.bin"), vec![0xABu8; 300 * 1024]).unwrap();

    // 2. open a repo
    let repo_dir = std::env::temp_dir().join("chronos-snap-repo");
    let _ = std::fs::remove_dir_all(&repo_dir);
    let repo = chronos_lib::cas_probe::open(&repo_dir).unwrap();

    // 3. take a snapshot (through VSS when possible)
    let snap = match chronos_lib::vss_probe::create_shadow_copy("C:\\") {
        Ok(sc) => {
            let read_root = sc.map_path(&src.to_string_lossy());
            log.push_str(&format!("via VSS: {read_root:?}\n"));
            chronos_lib::cas_probe::ingest_shadow(
                &repo, &read_root, sc.device_path(), &src, "e2e snapshot",
            ).unwrap()
        }
        Err(e) => {
            log.push_str(&format!("VSS unavailable ({e}), direct mode\n"));
            chronos_lib::cas_probe::ingest_direct(&repo, &src, "e2e snapshot").unwrap()
        }
    };

    log.push_str(&format!(
        "snapshot {}: {} files, {} bytes logical, {} bytes new, via_vss={}\n",
        snap.id, snap.file_count, snap.logical_bytes, snap.incremental_bytes, snap.via_vss
    ));

    // 4. manifest must record ORIGINAL paths, not shadow paths
    let has_shadow_path = snap.files.iter().any(|f| f.path.contains("GLOBALROOT"));
    let paths: Vec<_> = snap.files.iter().map(|f| f.path.clone()).collect();
    log.push_str(&format!("shadow paths leaked into manifest: {has_shadow_path}\n"));
    for p in &paths { log.push_str(&format!("  manifest path: {p}\n")); }

    // 5. verify integrity
    let (checked, bad, _) = repo.verify_snapshot(&snap.id).unwrap();
    log.push_str(&format!("verify: {checked} chunks checked, {bad} bad\n"));

    // 6. restore a file and compare bytes
    if let Some(entry) = snap.files.iter().find(|f| f.path.ends_with("data.bin")) {
        match repo.restore_file(entry) {
            Ok(bytes) => {
                let ok = bytes == vec![0xABu8; 300 * 1024];
                log.push_str(&format!("restore data.bin: {} bytes, byte-exact={ok}\n", bytes.len()));
            }
            Err(e) => log.push_str(&format!("restore FAILED: {e}\n")),
        }
    }

    print!("{log}");
    let _ = std::fs::File::create(chronos_lib::diag::path("snapshot_e2e.txt"))
        .and_then(|mut f| f.write_all(log.as_bytes()));
}
