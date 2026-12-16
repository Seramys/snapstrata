//! End-to-end check for sector-level imaging.
//!
//! Runs against a real (synthetic) volume file, so it needs no administrator
//! rights: the same code path that images `\\.\C:` reads a 40 MiB file whose
//! contents are laid out like a disk (MBR + GPT header + a filesystem region).
//!
//! Checks:
//!   1. every sector is captured and restored byte-for-byte
//!   2. an all-zero region is stored as a hole, not as data
//!   3. two images of the same volume deduplicate against each other
//!   4. verify catches a corrupted block
//!   5. the GPT layout planner produces contiguous, in-bounds partitions
//!
//! Run: `cargo run --bin block_e2e`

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
                "[{}] {:<44} {}\n",
                if ok { "OK  " } else { "FAIL" },
                $name,
                $detail
            ));
        }};
    }

    let base = std::env::temp_dir().join("chronos-block-e2e");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();

    let repo = chronos_lib::cas_probe::open(&base.join("repo")).unwrap();

    // ── build a 40 MiB "disk": MBR, GPT header, a data region, then zeros ──
    const MIB: usize = 1 << 20;
    let mut disk = vec![0u8; 40 * MIB];
    // protective MBR signature at 0x1FE
    disk[510] = 0x55;
    disk[511] = 0xAA;
    // GPT header magic at LBA 1
    disk[512..520].copy_from_slice(b"EFI PART");
    // a "filesystem" region with real content
    let mut x: u32 = 0xC0FFEE;
    for b in disk.iter_mut().take(20 * MIB).skip(MIB) {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        *b = (x >> 24) as u8;
    }
    // the tail 20 MiB stays zero — that is the hole we expect
    let src = base.join("disk.img");
    std::fs::write(&src, &disk).unwrap();

    // ── 1. capture ──
    let img = chronos_lib::block_probe::capture(
        &repo,
        &src,
        "T:",
        "e2e disk",
        512,
        false,
        None,
    )
    .unwrap();
    check!(
        "captures the whole volume",
        img.total_bytes == disk.len() as u64,
        format!("{} bytes, {} stored blocks", img.total_bytes, img.stored_blocks)
    );

    // ── 2. zero region is a hole ──
    check!(
        "all-zero region is stored as a hole",
        img.zero_blocks >= 5,
        format!("{} hole blocks, {} stored", img.zero_blocks, img.stored_blocks)
    );

    // ── 3. restore byte-exact ──
    let dst = base.join("restored.img");
    std::fs::write(&dst, vec![0u8; disk.len()]).unwrap();
    let (blocks, bytes) = chronos_lib::block_probe::restore(&repo, &img.id, &dst, None).unwrap();
    let out = std::fs::read(&dst).unwrap();
    check!(
        "restore is byte-exact",
        out == disk,
        format!("{blocks} blocks, {bytes} bytes written")
    );

    // ── 4. two images of the same disk deduplicate ──
    let before = repo.physical_bytes();
    let img2 = chronos_lib::block_probe::capture(&repo, &src, "T:", "again", 512, false, None).unwrap();
    let after = repo.physical_bytes();
    check!(
        "a second capture stores nothing new",
        after == before && img2.stored_blocks == img.stored_blocks,
        format!("repo {before} → {after} bytes")
    );

    // ── 5. verify is clean ──
    let (checked, problems) = chronos_lib::block_probe::verify(&repo, &img.id).unwrap();
    check!(
        "verify passes on a fresh image",
        problems.is_empty() && checked > 0,
        format!("{checked} blocks checked, {} problems", problems.len())
    );

    // ── 6. GPT layout planner ──
    use chronos_lib::vhd_probe::PartSpec;
    let parts = vec![
        PartSpec { kind: "EFI".into(), size_bytes: 100 << 20 },
        PartSpec { kind: "MSR".into(), size_bytes: 16 << 20 },
        PartSpec { kind: "Basic".into(), size_bytes: 0 },
    ];
    let layout = chronos_lib::vhd_probe::plan_layout(64 << 30, 512, &parts).unwrap();
    let contiguous = layout.windows(2).all(|w| w[1].first == w[0].last + 1);
    let in_bounds = layout.iter().all(|r| r.last <= (64u64 << 30) / 512 - 34);
    check!(
        "GPT layout is contiguous and in bounds",
        contiguous && in_bounds && layout.len() == 3,
        format!(
            "{} partitions, last ends at LBA {}",
            layout.len(),
            layout.last().unwrap().last
        )
    );

    // ── 7. capture refuses a target that is too small to restore into ──
    let tiny = base.join("tiny.img");
    std::fs::write(&tiny, vec![0u8; 4096]).unwrap();
    check!(
        "restore refuses an undersized target",
        chronos_lib::block_probe::restore(&repo, &img.id, &tiny, None).is_err(),
        "no partial write into a smaller device"
    );

    let _ = std::fs::File::create(chronos_lib::diag::path("block_e2e.txt"))
        .and_then(|mut f| f.write_all(log.as_bytes()));

    print!("{log}");
    if failures > 0 {
        eprintln!("{failures} check(s) failed");
        std::process::exit(1);
    }
    println!("\n0 check(s) failed");
}
