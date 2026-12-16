//! Prove the system image path: geometry + MBR/GPT + VSS volume capture.
use std::io::Write;

fn main() {
    let mut log = String::new();
    log.push_str(&format!("elevated: {}\n", chronos_lib::vss_probe::is_elevated()));

    let base = std::env::temp_dir().join("chronos-img-e2e");
    let _ = std::fs::remove_dir_all(&base);
    let store = match chronos_lib::image_probe::open_store(&base.join("images")) {
        Ok(s) => s,
        Err(e) => { println!("store err {e}"); return; }
    };
    let repo = chronos_lib::cas_probe::open(&base.join("repo")).unwrap();

    // RefCell keeps the closure `Fn` while still allowing appends.
    let buf = std::cell::RefCell::new(Vec::<String>::new());
    let progress = |stage: &str, done: u64, total: u64| {
        buf.borrow_mut().push(format!("  [{done}/{total}] {stage}"));
    };

    match chronos_lib::image_probe::create(&store, &repo, "e2e image", 0, Some(&progress)) {
        Ok(man) => {
            log.push_str(&format!(
                "\nOK id={} style={} disk={}GB sector={} volumes={}\n",
                man.id, man.partition_style,
                man.disk_size_bytes / (1024*1024*1024), man.sector_size, man.volumes.len()
            ));
            for v in &man.volumes {
                log.push_str(&format!(
                    "  volume {}: {} files, {} used, vss={}\n",
                    v.letter, v.file_count, v.used_bytes / (1024*1024), v.via_vss
                ));
            }
            log.push_str(&format!("  mbr_sha={}...\n", &man.mbr_sha256[..16]));
            log.push_str(&format!("  has_boot_sector={}\n", man.has_boot_sector));

            match chronos_lib::image_probe::verify(&store, &repo, &man.id) {
                Ok((ok, probs)) => log.push_str(&format!("  verify ok={ok} problems={:?}\n", probs)),
                Err(e) => log.push_str(&format!("  verify err {e}\n")),
            }
        }
        Err(e) => log.push_str(&format!("\nIMAGE ERR {e}\n")),
    }

    for line in buf.borrow().iter() {
        log.push_str(line);
        log.push('\n');
    }
    print!("{log}");
    let _ = std::fs::File::create(chronos_lib::diag::path("image_e2e.txt"))
        .and_then(|mut f| f.write_all(log.as_bytes()));
}
