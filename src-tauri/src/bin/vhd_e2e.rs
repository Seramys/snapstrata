//! Prove the VHDX path: create → attach → partition → detach.
//! Run as Administrator.
use std::io::Write;

fn main() {
    let mut log = String::new();
    let elevated = chronos_lib::vss_probe::is_elevated();
    log.push_str(&format!("elevated: {elevated}\n"));

    let dir = std::env::temp_dir().join("chronos-vhd-e2e");
    // try to detach any leftover from a previous run before deleting
    let _ = chronos_lib::vhd_probe::detach(&dir.join("test.vhdx"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // unique name so a locked leftover from a prior run cannot block us
    let vhd = dir.join(format!("test-{}.vhdx", std::process::id()));

    // 1. create a 2 GiB dynamic VHDX
    match chronos_lib::vhd_probe::create(&vhd, 2 << 30, chronos_lib::vhd_probe::VhdKind::Dynamic) {
        Ok(()) => {
            let size = std::fs::metadata(&vhd).map(|m| m.len()).unwrap_or(0);
            log.push_str(&format!("[create] OK file={} bytes\n", size));
        }
        Err(e) => { log.push_str(&format!("[create] ERR {e}\n")); finish(log); return; }
    }

    // 2. attach
    mark("created");
    let device = match chronos_lib::vhd_probe::attach(&vhd) {
        Ok(d) => { log.push_str(&format!("[attach] OK {d}\n")); d }
        Err(e) => { log.push_str(&format!("[attach] ERR {e}\n")); finish(log); return; }
    };

    // 3. partition GPT: EFI 100MB + MSR 16MB + Basic rest
    // 2 GiB disk: EFI 100 MiB + MSR 16 MiB + Basic remainder.
    // Keep it minimal so we can tell layout bugs from size bugs.
    let parts = vec![
        chronos_lib::vhd_probe::PartSpec { kind: "EFI".into(), size_bytes: 100 << 20 },
        chronos_lib::vhd_probe::PartSpec { kind: "MSR".into(), size_bytes: 16 << 20 },
        chronos_lib::vhd_probe::PartSpec { kind: "Basic".into(), size_bytes: 0 },
    ];
    mark(&format!("attached: {device}"));
    mark(&format!("parts: {:?}", parts.iter().map(|p| (p.kind.clone(), p.size_bytes)).collect::<Vec<_>>()));
    let letters = match chronos_lib::vhd_probe::partition_gpt(&device, &parts) {
        Ok(l) => {
            log.push_str(&format!("[partition] OK 3 partitions, letters {l:?}\n"));
            l
        }
        Err(e) => {
            log.push_str(&format!("[partition] ERR {e}\n"));
            Vec::new()
        }
    };

    // 4. detach
    mark("partitioned");
    chronos_lib::vhd_probe::release_letters(&letters);
    match chronos_lib::vhd_probe::detach(&vhd) {
        Ok(()) => log.push_str("[detach] OK\n"),
        Err(e) => log.push_str(&format!("[detach] ERR {e}\n")),
    }

    finish(log);
}

fn finish(log: String) {
    print!("{log}");
    let _ = std::fs::File::create(chronos_lib::diag::path("vhd_e2e.txt"))
        .and_then(|mut f| f.write_all(log.as_bytes()));
}

/// Flush partial progress so a crash still leaves evidence.
fn mark(s: &str) {
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(chronos_lib::diag::path("vhd_e2e.txt"))
        .and_then(|mut f| f.write_all(format!("{s}\n").as_bytes()));
}
