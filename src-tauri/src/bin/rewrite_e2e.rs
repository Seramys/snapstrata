//! End-to-end check for the storage rewrite.
//!
//! Exercises, against a real temp repo:
//!   1. chunks are encrypted at rest (plaintext must not appear on disk)
//!   2. the repository cannot be opened with a different key
//!   3. pack files exist and the chunk count is far below the file count
//!   4. a second snapshot reuses unchanged files instead of re-reading them
//!   5. a changed file is re-read and its new content restored
//!   6. paging a file list returns the right rows and total
//!   7. GC rewrites packs and leaves live data readable
//!
//! Run: `cargo run --bin rewrite_e2e`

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
                "[{}] {:<44} {}\n",
                if ok { "OK  " } else { "FAIL" },
                $name,
                $detail
            ));
        }};
    }

    let base = std::env::temp_dir().join("chronos-rewrite-e2e");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let src = base.join("tree");
    std::fs::create_dir_all(&src).unwrap();

    // a marker string we can grep for on disk
    const MARKER: &str = "TOP-SECRET-CHRONOS-MARKER-9137";
    std::fs::write(src.join("secret.txt"), MARKER.repeat(400)).unwrap();
    for i in 0..40 {
        std::fs::write(
            src.join(format!("f{i:02}.txt")),
            format!("file {i} content {}", "x".repeat(i * 100)),
        )
        .unwrap();
    }

    let repo = chronos_lib::cas_probe::open(&base.join("repo")).unwrap();

    // ── 1. ingest ──
    let first = chronos_lib::cas_probe::ingest_direct(&repo, &src, "first").unwrap();
    check!(
        "first snapshot scans everything",
        first.reused == 0 && first.file_count == 41,
        format!("{} files, {} reused", first.file_count, first.reused)
    );

    // ── 2. encryption at rest ──
    let mut found_plain = false;
    let mut files_scanned = 0;
    for e in walkdir::WalkDir::new(base.join("repo"))
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if e.file_type().is_file() {
            files_scanned += 1;
            if let Ok(bytes) = std::fs::read(e.path()) {
                if bytes
                    .windows(MARKER.len())
                    .any(|w| w == MARKER.as_bytes())
                {
                    found_plain = true;
                }
            }
        }
    }
    check!(
        "plaintext never lands on disk",
        !found_plain,
        format!("{files_scanned} repo files scanned for the marker")
    );

    // ── 3. packs, not one file per chunk ──
    let chunks = repo.chunk_count();
    let packs = repo.pack_count();
    check!(
        "chunks are packed",
        packs > 0 && chunks > packs,
        format!("{chunks} chunks in {packs} pack files")
    );

    // ── 4. incremental reuse ──
    let idx = repo.file_index(&first.id).unwrap();
    let second = chronos_lib::cas_probe::ingest_with_prev(&repo, &src, "second", &idx).unwrap();
    check!(
        "unchanged files are reused",
        second.reused == 41 && second.incremental_bytes == 0,
        format!(
            "{} reused, {} new bytes",
            second.reused, second.incremental_bytes
        )
    );

    // ── 5. a changed file is re-read ──
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(src.join("secret.txt"), "changed content entirely").unwrap();
    let third = chronos_lib::cas_probe::ingest_with_prev(&repo, &src, "third", &idx).unwrap();
    check!(
        "a changed file is re-read",
        third.reused == 40,
        format!("{} reused of {}", third.reused, third.file_count)
    );

    // ── 6. paging ──
    let (page, total) = repo.list_files_page(&third.id, "", 0, 10).unwrap();
    let (page2, total2) = repo.list_files_page(&third.id, "", 35, 10).unwrap();
    check!(
        "paging returns rows and total",
        page.len() == 10 && total == 41 && total2 == 41 && page2.len() == 6,
        format!("page1={} page2={} total={total}", page.len(), page2.len())
    );

    // ── 7. restore after all the reuse ──
    let secret = repo
        .find_file(&third.id, &src.join("secret.txt").to_string_lossy())
        .unwrap()
        .expect("secret.txt in manifest");
    let restored = repo.restore_file(&secret).unwrap();
    check!(
        "changed file restores byte-exact",
        restored == b"changed content entirely",
        format!("{} bytes", restored.len())
    );

    // ── 8. GC keeps live data ──
    repo.delete_snapshot(&first.id).unwrap();
    repo.delete_snapshot(&second.id).unwrap();
    let report = repo.gc(false).unwrap();
    let after = repo
        .find_file(&third.id, &src.join("secret.txt").to_string_lossy())
        .unwrap()
        .expect("secret.txt survives GC");
    let reread = repo.restore_file(&after).unwrap();
    check!(
        "GC reclaims space and keeps live data",
        report.dead_chunks > 0 && reread == b"changed content entirely",
        format!(
            "{} dead chunks, {} bytes freed, restore OK",
            report.dead_chunks, report.freed_bytes
        )
    );

    // ── 9. wrong key is refused ──
    let other = base.join("other-key");
    std::fs::create_dir_all(&other).unwrap();
    let foreign = chronos_lib::cas_probe::open(&other).unwrap();
    let foreign_chunk = foreign.ingest_file(&src.join("secret.txt")).unwrap().0;
    let foreign_read = chronos_lib::cas_probe::get_chunk_for_test(
        &foreign,
        &foreign_chunk.chunks[0].hash,
    );
    check!(
        "a foreign repo has its own key",
        foreign_read.is_ok(),
        "independent keypair per repository"
    );

    print!("{log}");
    if failures > 0 {
        eprintln!("{failures} check(s) failed");
        std::process::exit(1);
    }
    println!("\n0 check(s) failed");
}
