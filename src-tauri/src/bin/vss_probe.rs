//! Diagnostic: does the hand-written VSS binding actually work?
//!     cargo run --bin vss_probe        (normal)
//!     run as Administrator to see it succeed
use std::io::Write;

fn main() {
    let mut report = String::new();
    let elevated = chronos_lib::vss_probe::is_elevated();
    report.push_str(&format!("elevated: {elevated}\n"));
    match chronos_lib::vss_probe::create_shadow_copy("C:\\") {
        Ok(sc) => {
            let dev = sc.device_path().clone();
            report.push_str(&format!("OK shadow device = {dev:?}\n"));
            // prove we can actually read a locked file through the shadow
            let probe = sc.map_path("C:\\Windows\\System32\\config\\SYSTEM");
            report.push_str(&format!("probe path = {probe:?}\n"));
            match std::fs::metadata(&probe) {
                Ok(m) => report.push_str(&format!("read via shadow: {} bytes\n", m.len())),
                Err(e) => report.push_str(&format!("read failed: {e}\n")),
            }
        }
        Err(e) => report.push_str(&format!("ERR {e}\n")),
    }
    print!("{report}");
    let _ = std::fs::File::create(chronos_lib::diag::path("vss_result.txt"))
        .and_then(|mut f| f.write_all(report.as_bytes()));
}
