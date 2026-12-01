use crate::args::Args;
use crate::bench;
use std::fs;
use std::io::{Read, Write};
use winnowpress::zstd::{self, Dictionary, ZstdOptions};
use winnowpress::{archive, default_level, deflate, inspect, lz4, max_level, Error, Format, Limits, Reader};

const USAGE: &str = "\
usage: winnowpress <command> [options]

  compress    [FILE] -f FORMAT [-l LEVEL] [-t THREADS] [-o OUT] [-D DICT]
              zstd only: [--long LOG] [--no-checksum] [--no-size]
  decompress  [FILE] [-f FORMAT] [-o OUT] [-D DICT] [--max-output N] [--max-window N]
  inspect     [FILE] [-f FORMAT] [--json [--ops]] [-D DICT]
  bench       FILE... [-f FORMAT] [-t THREADS] [--json]
  train       SAMPLE... -o DICT [--size N] [--id N]
  archive create   FILE... -o OUT [-l LEVEL] [--frame N] [-t THREADS]
  archive list     ARCHIVE
  archive extract  ARCHIVE NAME [-o OUT]
  archive read     ARCHIVE --range START:LENGTH [-o OUT]

FORMAT is one of: deflate zlib gzip zstd lz4 bzip2 xz cm
Levels: deflate/zlib/gzip 0-12, zstd 1-19, lz4 1-9, bzip2 1-9, xz 0-9, cm 1.
FILE defaults to standard input and OUT to standard output.";

type Res = Result<(), String>;

fn read_input(path: Option<&str>) -> Result<Vec<u8>, String> {
    let mut v = Vec::new();
    match path {
        None | Some("-") => std::io::stdin().lock().read_to_end(&mut v).map_err(|e| e.to_string())?,
        Some(p) => {
            v = fs::read(p).map_err(|e| format!("{p}: {e}"))?;
            0
        }
    };
    Ok(v)
}

fn write_output(a: &Args, d: &[u8]) -> Res {
    match a.get("output") {
        Some(p) if p != "-" => fs::write(p, d).map_err(|e| format!("{p}: {e}")),
        _ => std::io::stdout().lock().write_all(d).map_err(|e| e.to_string()),
    }
}

fn format_option(a: &Args) -> Result<Option<Format>, String> {
    match a.get("format") {
        None => Ok(None),
        Some(s) => Format::from_name(s).map(Some).ok_or(format!("unknown format {s}")),
    }
}

fn dict(a: &Args) -> Result<Vec<u8>, String> {
    match a.get("dict") {
        None => Ok(vec![]),
        Some(p) => fs::read(p).map_err(|e| format!("{p}: {e}")),
    }
}

fn text(e: Error) -> String {
    e.to_string()
}

pub fn run(argv: &[String]) -> Res {
    let Some(cmd) = argv.first() else {
        return Err(USAGE.to_string());
    };
    let a = Args::parse(&argv[1..])?;
    match cmd.as_str() {
        "compress" => compress(&a),
        "decompress" => decompress(&a),
        "inspect" => anatomy(&a),
        "bench" => {
            let files = a
                .positional
                .iter()
                .map(|p| Ok((p.clone(), read_input(Some(p))?)))
                .collect::<Result<_, String>>()?;
            bench::run(files, format_option(&a)?, a.threads()?, a.flag("json"))
        }
        "train" => train(&a),
        "archive" => archive_command(&a),
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        "version" | "--version" | "-V" => {
            println!("winnowpress {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        other => Err(format!("unknown command {other}\n{USAGE}")),
    }
}

fn compress(a: &Args) -> Res {
    let f = format_option(a)?.ok_or("compress needs --format")?;
    let level = a.number("level")?.unwrap_or(default_level(f));
    if level > max_level(f) {
        return Err(format!("{} levels go up to {}", f.name(), max_level(f)));
    }
    let data = read_input(a.positional.first().map(|s| s.as_str()))?;
    let d = dict(a)?;
    let threads = a.threads()?;
    let out = match f {
        Format::Zstd => {
            let o = ZstdOptions {
                level,
                threads,
                checksum: !a.flag("no-checksum"),
                content_size: !a.flag("no-size"),
                long: a.number("long")?,
            };
            let parsed = if d.is_empty() {
                None
            } else {
                Some(Dictionary::parse(&d).map_err(text)?)
            };
            zstd::compress_with(&data, &o, parsed.as_ref())
        }
        Format::Zlib => deflate::zlib_with_dict(&data, &d, level, threads),
        Format::Deflate => deflate::deflate(&data, &d, level, threads),
        Format::Lz4 => {
            let o = lz4::FrameOptions {
                level: level.max(1),
                threads,
                dict: d,
                ..Default::default()
            };
            lz4::compress_frame(&data, &o)
        }
        _ if !d.is_empty() => return Err(format!("{} has no dictionary support", f.name())),
        _ => winnowpress::compress(f, &data, level, threads),
    };
    write_output(a, &out)
}

fn limits(a: &Args) -> Result<Limits, String> {
    let d = Limits::default();
    Ok(Limits {
        max_output: a.number("max-output")?.unwrap_or(d.max_output),
        max_window: a.number("max-window")?.unwrap_or(d.max_window),
    })
}

fn decompress(a: &Args) -> Res {
    let src: Box<dyn Read> = match a.positional.first().map(|s| s.as_str()) {
        None | Some("-") => Box::new(std::io::stdin().lock()),
        Some(p) => Box::new(fs::File::open(p).map_err(|e| format!("{p}: {e}"))?),
    };
    // Detect from a short prefix, then stream.
    let mut src = src;
    let mut head = Vec::new();
    src.by_ref()
        .take(64)
        .read_to_end(&mut head)
        .map_err(|e| e.to_string())?;
    let f = format_option(a)?
        .or_else(|| Format::detect(&head))
        .ok_or("format not recognised; use --format")?;
    let mut r = Reader::with(
        head.as_slice().chain(src),
        f,
        limits(a)?,
        &dict(a)?,
        winnowpress::trace::NoTrace,
    )
    .map_err(text)?;
    let copied = match a.get("output") {
        Some(p) if p != "-" => {
            let mut w = std::io::BufWriter::new(fs::File::create(p).map_err(|e| format!("{p}: {e}"))?);
            std::io::copy(&mut r, &mut w).and_then(|_| w.flush())
        }
        _ => {
            let mut w = std::io::stdout().lock();
            std::io::copy(&mut r, &mut w).and_then(|_| w.flush())
        }
    };
    copied.map_err(|e| e.to_string())
}

fn anatomy(a: &Args) -> Res {
    let data = read_input(a.positional.first().map(|s| s.as_str()))?;
    let f = format_option(a)?
        .or_else(|| Format::detect(&data))
        .ok_or("format not recognised; use --format")?;
    let x = inspect::inspect(f, &data, &limits(a)?, &dict(a)?, 1 << 24).map_err(text)?;
    let shown = if a.flag("json") {
        x.json(a.flag("ops")) + "\n"
    } else {
        x.text()
    };
    write_output(a, shown.as_bytes())?;
    match x.error {
        Some(e) => Err(text(e)),
        None => Ok(()),
    }
}

fn train(a: &Args) -> Res {
    let samples = a
        .positional
        .iter()
        .map(|p| read_input(Some(p)))
        .collect::<Result<Vec<_>, _>>()?;
    let refs: Vec<&[u8]> = samples.iter().map(|s| s.as_slice()).collect();
    let size = a.number("size")?.unwrap_or(112_640);
    let id = match a.number("id")? {
        Some(n) => n,
        // Outside the ranges reserved for registered dictionaries.
        None => {
            let all: Vec<u8> = samples.concat();
            32768 + (winnowpress::checksum::xxh64(&all) % ((1 << 31) - 32768)) as u32
        }
    };
    write_output(a, &zstd::train(&refs, size, id).map_err(text)?)
}

fn archive_command(a: &Args) -> Res {
    let sub = a.positional.first().map(|s| s.as_str());
    let path = a.positional.get(1).ok_or("archive needs a file")?;
    if sub == Some("create") {
        let files = a.positional[1..]
            .iter()
            .map(|p| Ok((p.clone(), read_input(Some(p))?)))
            .collect::<Result<Vec<_>, String>>()?;
        let frame = a.number("frame")?.unwrap_or(1 << 20);
        let out = archive::create(&files, frame, a.number("level")?.unwrap_or(6), a.threads()?);
        return write_output(a, &out);
    }
    let data = read_input(Some(path))?;
    let ar = archive::Archive::open(&data).map_err(text)?;
    match sub {
        Some("list") => {
            for e in &ar.entries {
                println!("{:>12}  {:08x}  {}", e.size, e.crc32, e.name);
            }
            println!("{} files, {} frames", ar.entries.len(), ar.frame_count());
            Ok(())
        }
        Some("extract") => {
            let name = a.positional.get(2).ok_or("archive extract needs a name")?;
            let e = ar
                .entries
                .iter()
                .find(|e| &e.name == name)
                .ok_or(format!("{name} is not in the archive"))?;
            write_output(a, &ar.read(e).map_err(text)?)
        }
        Some("read") => {
            let r = a
                .get("range")
                .and_then(|r| r.split_once(':'))
                .ok_or("archive read needs --range START:LENGTH")?;
            let num = |s: &str| s.parse::<u64>().map_err(|_| format!("{s} is not a number"));
            let (d, frames) = ar.read_at(num(r.0)?, num(r.1)?).map_err(text)?;
            eprintln!("decoded {frames} of {} frames", ar.frame_count());
            write_output(a, &d)
        }
        _ => Err("archive needs create, list, extract or read".into()),
    }
}
