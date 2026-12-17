//! Verify disk geometry + MBR/GPT parsing (no volume scan).
use std::io::Write;

fn main() {
    let mut log = String::new();
    log.push_str(&format!("elevated: {}\n", chronos_lib::vss_probe::is_elevated()));
    match chronos_lib::image_probe::probe_disk(0) {
        Ok((sector, size, style, parts, mbr)) => {
            log.push_str(&format!(
                "disk0: sector={sector} size={}GB style={style} partitions={}\n",
                size / (1024 * 1024 * 1024),
                parts.len()
            ));
            for p in &parts {
                log.push_str(&format!(
                    "  #{} {} kind={} offset={} size={}MB system={}\n",
                    p.index, p.label, p.kind,
                    p.offset_bytes, p.size_bytes / (1024 * 1024), p.is_system
                ));
            }
            log.push_str(&format!("mbr signature 0x{:02X}{:02X}\n", mbr[510], mbr[511]));
        }
        Err(e) => log.push_str(&format!("ERR {e}\n")),
    }
    print!("{log}");
    let _ = std::fs::File::create(chronos_lib::diag::path("disk_probe.txt"))
        .and_then(|mut f| f.write_all(log.as_bytes()));
}
