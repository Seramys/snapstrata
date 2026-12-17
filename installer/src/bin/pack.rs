// Pack a directory into the payload the installer expects.
//
//   cargo run --release --bin pack -- <stage-dir> <out.zst>
//
// Layout: u32 manifest length | JSON manifest | file bytes, then zstd.

use std::io::Write;
use std::path::PathBuf;

#[derive(serde::Serialize)]
struct Entry {
    path: String,
    size: u64,
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        anyhow::bail!("usage: pack <stage-dir> <out.zst>");
    }
    let stage = PathBuf::from(&args[0]);
    let out = PathBuf::from(&args[1]);

    let mut entries = Vec::new();
    let mut body = Vec::new();

    let mut files: Vec<PathBuf> = std::fs::read_dir(&stage)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();

    for p in &files {
        let data = std::fs::read(p)?;
        entries.push(Entry {
            path: p.file_name().unwrap().to_string_lossy().to_string(),
            size: data.len() as u64,
        });
        body.extend_from_slice(&data);
    }

    let manifest = serde_json::to_vec(&entries)?;
    let mut raw = Vec::with_capacity(4 + manifest.len() + body.len());
    raw.extend_from_slice(&(manifest.len() as u32).to_le_bytes());
    raw.extend_from_slice(&manifest);
    raw.extend_from_slice(&body);

    let packed = zstd::encode_all(&raw[..], 19)?;
    let mut f = std::fs::File::create(&out)?;
    f.write_all(&packed)?;
    f.sync_all()?;

    println!(
        "{} files, {:.1} MB -> {:.1} MB",
        entries.len(),
        raw.len() as f64 / 1e6,
        packed.len() as f64 / 1e6
    );
    Ok(())
}
