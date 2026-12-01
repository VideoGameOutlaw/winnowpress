use std::time::Instant;
use winnowpress::inspect::json_string;
use winnowpress::{compress, decompress, max_level, Format};

fn levels(f: Format) -> Vec<u32> {
    match f {
        Format::Deflate | Format::Zlib | Format::Gzip => vec![1, 6, 9, 11],
        Format::Zstd => vec![1, 3, 9, 15, 19],
        Format::Lz4 => vec![1, 3, 9],
        Format::Bzip2 => vec![9],
        Format::Xz => vec![1, 6, 9],
        Format::Cm => vec![1],
    }
}

/// Times every level of interest once per file and checks the round trip.
pub fn run(files: Vec<(String, Vec<u8>)>, only: Option<Format>, threads: usize, json: bool) -> Result<(), String> {
    if files.is_empty() {
        return Err("bench needs at least one file".into());
    }
    let formats = match only {
        Some(f) => vec![f],
        None => vec![
            Format::Gzip,
            Format::Zstd,
            Format::Lz4,
            Format::Bzip2,
            Format::Xz,
            Format::Cm,
        ],
    };
    let mut rows = Vec::new();
    if !json {
        println!(
            "{:<28} {:>7} {:>5} {:>11} {:>8} {:>9} {:>9}",
            "file", "format", "level", "bytes", "ratio", "c MB/s", "d MB/s"
        );
    }
    for (name, data) in &files {
        for &f in &formats {
            for level in levels(f).into_iter().filter(|&l| l <= max_level(f)) {
                let t = Instant::now();
                let packed = compress(f, data, level, threads);
                let ct = t.elapsed().as_secs_f64();
                let t = Instant::now();
                let back = decompress(f, &packed).map_err(|e| e.to_string())?;
                let dt = t.elapsed().as_secs_f64();
                if &back != data {
                    return Err(format!("{name}: {} level {level} did not round-trip", f.name()));
                }
                let mb = data.len() as f64 / 1e6;
                let ratio = data.len() as f64 / packed.len().max(1) as f64;
                let (c, d) = (mb / ct.max(1e-9), mb / dt.max(1e-9));
                if json {
                    rows.push(format!(
                        "{{\"file\":{},\"format\":\"{}\",\"level\":{level},\"size\":{},\"packed\":{},\"compressMBs\":{c:.3},\"decompressMBs\":{d:.3}}}",
                        json_string(name),
                        f.name(),
                        data.len(),
                        packed.len()
                    ));
                } else {
                    let short = name.rsplit('/').next().unwrap_or(name);
                    println!(
                        "{short:<28} {:>7} {level:>5} {:>11} {ratio:>8.3} {c:>9.2} {d:>9.2}",
                        f.name(),
                        packed.len()
                    );
                }
            }
        }
    }
    if json {
        println!("[{}]", rows.join(",\n"));
    }
    Ok(())
}
