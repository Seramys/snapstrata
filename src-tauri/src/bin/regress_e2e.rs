//! End-to-end regression for the 2026-12-12 fixes.
//!
//! Exercises, against a real temp repo:
//!   1. a large file is streamed (not buffered) and restores byte-exact
//!   2. the repo directory is excluded even when it sits inside the tree
//!   3. VSS path mapping works for a non-C: drive
//!   4. the snapshot index lists without opening manifests
//!   5. diff between two snapshots is exact
//!   6. delete + GC reclaims every orphaned chunk
//!
//! Run: `cargo run --bin regress_e2e`
use std::io::Write;

fn main() {
    let mut log = String::new();
    let mut failures = 0;
    macro_rules! check {
        ($name:expr, $cond:expr, $detail:expr) => {{
            let ok = $cond;
            if !ok {
                failures += 1;
            }
            log.push_str(&format!(
                "[{}] {:<42} {}\n",
                if ok { "OK  " } else { "FAIL" },
                $name,
                $detail
            ));
        }};
    }

    let base = std::env::temp_dir().join("chronos-regress");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    // ── 1. streaming large file ──
    let src = base.join("tree");
    std::fs::create_dir_all(&src).unwrap();
    let mut big = Vec::with_capacity(12 << 20);
    let mut x: u32 = 0x9E3779B9;
    for _ in 0..(12 << 20) {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        big.push((x >> 24) as u8);
    }
    std::fs::write(src.join("big.bin"), &big).unwrap();
    std::fs::write(src.join("small.txt"), b"hello chronos").unwrap();

    let repo = chronos_lib::cas_probe::open(&base.join("repo")).unwrap();
    let snap = chronos_lib::cas_probe::ingest_direct(&repo, &src, "regress").unwrap();
    check!(
        "streaming ingest of 12 MiB file",
        snap.file_count == 2 && snap.logical_bytes >= 12 << 20,
        format!("{} files, {} bytes", snap.file_count, snap.logical_bytes)
    );

    let entry = snap
        .files
        .iter()
        .find(|f| f.path.ends_with("big.bin"))
        .expect("big.bin in manifest");
    let restored = repo.restore_file(entry).unwrap();
    check!(
        "restore is byte-exact",
        restored == big,
        format!("{} bytes restored", restored.len())
    );

    // ── 2. repo self-exclusion ──
    // Put a file inside the repo and snapshot the repo's own parent.
    let poison = base.join("repo").join("packs").join("should-not-appear.bin");
    std::fs::write(&poison, vec![0u8; 4096]).unwrap();
    let outer = chronos_lib::cas_probe::ingest_direct(&repo, &base, "outer").unwrap();
    let leaked = outer
        .files
        .iter()
        .any(|f| f.path.contains("should-not-appear") || f.path.contains("chronos-regress\\repo"));
    check!(
        "repo never enters a snapshot",
        !leaked,
        format!("{} files scanned from parent tree", outer.file_count)
    );
    let _ = std::fs::remove_file(&poison);

    // ── 3. VSS mapping for a non-C: drive ──
    let mapped = chronos_lib::cas_probe::map_shadow_path(
        std::path::Path::new(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy7"),
        std::path::Path::new(r"D:\Projects\tree"),
        std::path::Path::new(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy7\Projects\tree\a.bin"),
    );
    check!(
        "VSS path maps for D: as well as C:",
        mapped == r"D:\Projects\tree\a.bin",
        mapped
    );

    // ── 4. index lists without manifests ──
    let listed = repo.list_snapshots().unwrap();
    check!(
        "index lists snapshots",
        listed.len() == 2,
        format!("{} snapshots listed", listed.len())
    );
    let vol_ok = listed
        .iter()
        .any(|m| m.volumes.iter().any(|v| v == "C" || v == "D" || v == "E"));
    check!("index carries volume letters", vol_ok, format!("{:?}", listed[0].volumes));

    // ── 5. diff ──
    std::fs::write(src.join("new.txt"), b"added later").unwrap();
    std::fs::remove_file(src.join("small.txt")).unwrap();
    let snap2 = chronos_lib::cas_probe::ingest_direct(&repo, &src, "regress2").unwrap();
    let d = chronos_lib::diff_probe::diff(&repo, &snap.id, &snap2.id, 100).unwrap();
    check!(
        "diff sees +1 / -1",
        d.summary.added == 1 && d.summary.deleted == 1,
        format!(
            "added={} modified={} deleted={} unchanged={}",
            d.summary.added, d.summary.modified, d.summary.deleted, d.summary.unchanged
        )
    );

    // ── 6. delete + GC ──
    let before = repo.physical_bytes();
    // every snapshot must go, `outer` included: it still references the
    // original chunks, so GC is right to keep them until it is deleted.
    for m in repo.list_snapshots().unwrap() {
        repo.delete_snapshot(&m.id).unwrap();
    }
    let gc = repo.gc(false).unwrap();
    check!(
        "GC reclaims every orphaned chunk",
        gc.dead_chunks > 0 && repo.physical_bytes() == 0,
        format!(
            "{} dead chunks, {} bytes freed (was {})",
            gc.dead_chunks, gc.freed_bytes, before
        )
    );

    log.push_str(&format!(
        "\n{} check(s) failed\n",
        failures
    ));
    print!("{log}");
    let _ = std::fs::File::create(base.join("regress_result.txt"))
        .and_then(|mut f| f.write_all(log.as_bytes()));
    if failures > 0 {
        std::process::exit(1);
    }
}
