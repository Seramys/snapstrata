//! Measure what the incremental scan actually saves.
//!
//! Builds a synthetic tree in a temp directory (never touches the source
//! checkout), then takes three snapshots of it:
//!   1. full  — every file opened, chunked, hashed
//!   2. incr  — same tree, previous snapshot's index supplied
//!   3. edit  — one file changed, everything else reused
//!
//! Usage: `cargo run --release --bin incremental_bench [file_count] [size_kb]`

use std::io::Write;
use std::path::Path;
use std::time::Instant;

fn write_tree(root: &Path, files: usize, size_kb: usize) {
    std::fs::create_dir_all(root).unwrap();
    for i in 0..files {
        // deterministic pseudo-random content, so blocks are realistic
        let mut body = Vec::with_capacity(size_kb * 1024);
        let mut x = (i as u32).wrapping_mul(2654435761) | 1;
        for _ in 0..(size_kb * 1024) {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            body.push((x >> 24) as u8);
        }
        let dir = root.join(format!("d{:02}", i % 20));
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = std::fs::File::create(dir.join(format!("f{i:05}.bin"))).unwrap();
        f.write_all(&body).unwrap();
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let files: usize = args.first().and_then(|s| s.parse().ok()).unwrap_or(2000);
    let size_kb: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(64);

    let base = std::env::temp_dir().join(format!("chronos-incr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let tree = base.join("tree");
    write_tree(&tree, files, size_kb);

    let total_mb = (files * size_kb) as f64 / 1024.0;
    println!("测试数据: {files} 个文件 × {size_kb} KiB ≈ {total_mb:.0} MiB");

    let repo = chronos_lib::cas_probe::open(&base.join("repo")).unwrap();

    // ── 1. full scan ──
    let t0 = Instant::now();
    let first = chronos_lib::cas_probe::ingest_direct(&repo, &tree, "full").unwrap();
    let full = t0.elapsed();
    println!(
        "全量:   {:>9.1} ms   {} 文件, 写入 {:>10} 字节, 复用 {}",
        full.as_secs_f64() * 1000.0,
        first.file_count,
        first.incremental_bytes,
        first.reused
    );

    // ── 2. incremental, nothing changed ──
    let idx = repo.file_index(&first.id).unwrap();
    let t1 = Instant::now();
    let second = chronos_lib::cas_probe::ingest_with_prev(&repo, &tree, "incr", &idx).unwrap();
    let incr = t1.elapsed();
    println!(
        "增量:   {:>9.1} ms   {} 文件, 写入 {:>10} 字节, 复用 {}",
        incr.as_secs_f64() * 1000.0,
        second.file_count,
        second.incremental_bytes,
        second.reused
    );

    let speedup = full.as_secs_f64() / incr.as_secs_f64().max(1e-6);
    println!(
        "\n未变时: {speedup:.1}x 快 · 复用 {}/{} 个文件 · 新增 {} 字节",
        second.reused, second.file_count, second.incremental_bytes
    );

    // ── 3. change exactly one file ──
    let victim = tree.join("d00").join("f00000.bin");
    if victim.exists() {
        let mut body = std::fs::read(&victim).unwrap();
        body.extend_from_slice(b"chronos incremental bench marker");
        std::fs::write(&victim, &body).unwrap();

        let t2 = Instant::now();
        let third =
            chronos_lib::cas_probe::ingest_with_prev(&repo, &tree, "after-edit", &idx).unwrap();
        let edit = t2.elapsed();
        println!(
            "改 1 个: {:>9.1} ms   复用 {}/{}, 写入 {} 字节",
            edit.as_secs_f64() * 1000.0,
            third.reused,
            third.file_count,
            third.incremental_bytes
        );
        println!(
            "  只有被改的文件被重读；其余 {} 个文件未打开",
            third.reused
        );
    }

    let _ = std::fs::remove_dir_all(&base);
}
