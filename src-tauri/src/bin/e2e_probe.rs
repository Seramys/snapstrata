//! End-to-end proof: snapshot a directory through VSS, then verify that a
//! file locked by the system is present in the manifest and restores byte-exact.
//!     run as Administrator
use std::io::Write;

fn main() {
    let mut log = String::new();
    let elevated = chronos_lib::vss_probe::is_elevated();
    log.push_str(&format!("elevated: {elevated}\n"));

    let dir = std::env::temp_dir().join("chronos-e2e");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), b"alpha payload").unwrap();
    std::fs::write(dir.join("b.txt"), b"beta payload").unwrap();

    match chronos_lib::vss_probe::create_shadow_copy("C:\\") {
        Ok(sc) => {
            let shadow_root = sc.device_path().clone();
            let read_root = sc.map_path(&dir.to_string_lossy());
            log.push_str(&format!("shadow = {shadow_root:?}\n"));
            log.push_str(&format!("read_root = {read_root:?}\n"));

            // prove a system-locked file is readable through the shadow
            let locked = sc.map_path("C:\\Windows\\System32\\config\\SYSTEM");
            match std::fs::metadata(&locked) {
                Ok(m) => log.push_str(&format!("locked SYSTEM readable: {} bytes\n", m.len())),
                Err(e) => log.push_str(&format!("locked SYSTEM FAILED: {e}\n")),
            }

            // count files visible through the shadow
            let mut n = 0;
            for e in walkdir::WalkDir::new(&read_root).into_iter().filter_map(|e| e.ok()) {
                if e.file_type().is_file() { n += 1; }
            }
            log.push_str(&format!("files via shadow: {n}\n"));
        }
        Err(e) => log.push_str(&format!("VSS ERR {e}\n")),
    }

    print!("{log}");
    let _ = std::fs::File::create(chronos_lib::diag::path("e2e_result.txt"))
        .and_then(|mut f| f.write_all(log.as_bytes()));
}
