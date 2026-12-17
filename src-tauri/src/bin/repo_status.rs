//! Read-only status report for the repository this machine actually uses.
//!
//! Prints the snapshot list, chunk/pack counts, and what a GC *would* free.
//! Nothing is deleted — `gc(true)` is a dry run by construction.
//!
//! Run: `cargo run --bin repo_status`

fn main() {
    let root = chronos_lib::repo_root_for_cli();
    println!("仓库: {}", root.display());
    println!(
        "同系统盘: {}",
        chronos_lib::repo_on_system_volume_for_cli()
    );

    let repo = match chronos_lib::cas_probe::open(&root) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("无法打开仓库: {e}");
            std::process::exit(1);
        }
    };

    match repo.list_snapshots() {
        Ok(snaps) => {
            println!("快照: {} 个", snaps.len());
            for s in snaps.iter().take(10) {
                println!(
                    "  {}  {}  {} 文件  跳过 {}  复用 {}  {}",
                    s.id, s.label, s.file_count, s.skipped, s.reused, s.created_at
                );
            }
        }
        Err(e) => println!("读取快照失败: {e}"),
    }

    println!("块: {}", repo.chunk_count());
    println!("包文件: {}", repo.pack_count());
    println!("旧格式块: {}", repo.legacy_chunk_count());
    println!("占用: {:.1} GB", repo.physical_bytes() as f64 / 1e9);

    match repo.gc(true) {
        Ok(r) => {
            println!(
                "GC 试运行: 可释放 {:.2} GB，孤立块 {}，旧格式块将删除 {}（未实际删除）",
                r.freed_bytes as f64 / 1e9,
                r.dead_chunks,
                r.legacy_removed
            );
        }
        Err(e) => println!("GC 试运行中止: {e}"),
    }
}
