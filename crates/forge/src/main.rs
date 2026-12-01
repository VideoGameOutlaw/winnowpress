//! Writes forged streams to a directory so that other decoders can judge them.
//! Usage: winnowpress-forge OUTDIR [SEEDS]
#![forbid(unsafe_code)]

use std::fs;

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = args.next().expect("usage: winnowpress-forge OUTDIR [SEEDS]");
    let seeds: u64 = args.next().map_or(1, |s| s.parse().expect("SEEDS is a number"));
    fs::create_dir_all(&dir)?;
    for seed in 0..seeds {
        for c in winnowpress_forge::cases(seed) {
            fs::write(format!("{dir}/{}.{}", c.name, c.format), &c.stream)?;
            if let Some(w) = c.want {
                fs::write(format!("{dir}/{}.want", c.name), w)?;
            }
        }
    }
    Ok(())
}
