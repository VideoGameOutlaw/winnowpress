//! The streaming front end: format detection, limits, dictionaries, and an
//! [`std::io::Read`] adapter shared by every decoder.

use crate::error::{Error, Result};
use crate::io::{Input, Window};
use crate::trace::{NoTrace, Tracer};
use crate::{bzip2, cm, deflate, lz4, xz, zstd};
use std::io::Read;

/// A resumable decoder. Each `step` consumes some input and appends a bounded
/// amount of output to the window; `Ok(false)` means the stream has ended.
/// Pending output is always fully drained between steps.
pub trait Decode {
    fn step<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<bool>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Format {
    Deflate,
    Zlib,
    Gzip,
    Zstd,
    Lz4,
    Bzip2,
    Xz,
    /// The context-mixing research format, see `docs/wpcm.md`.
    Cm,
}

impl Format {
    pub const ALL: [Format; 8] = [
        Format::Deflate,
        Format::Zlib,
        Format::Gzip,
        Format::Zstd,
        Format::Lz4,
        Format::Bzip2,
        Format::Xz,
        Format::Cm,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Format::Deflate => "deflate",
            Format::Zlib => "zlib",
            Format::Gzip => "gzip",
            Format::Zstd => "zstd",
            Format::Lz4 => "lz4",
            Format::Bzip2 => "bzip2",
            Format::Xz => "xz",
            Format::Cm => "cm",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Format::Deflate => "deflate",
            Format::Zlib => "zz",
            Format::Gzip => "gz",
            Format::Zstd => "zst",
            Format::Lz4 => "lz4",
            Format::Bzip2 => "bz2",
            Format::Xz => "xz",
            Format::Cm => "wpcm",
        }
    }
    pub fn from_name(s: &str) -> Option<Format> {
        Format::ALL.into_iter().find(|f| f.name() == s || f.extension() == s)
    }
    /// Recognises a format from its first bytes. Raw DEFLATE has no signature.
    pub fn detect(d: &[u8]) -> Option<Format> {
        let magic = d.get(..4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if d.starts_with(&[0x1F, 0x8B]) {
            return Some(Format::Gzip);
        }
        if d.starts_with(b"BZh") {
            return Some(Format::Bzip2);
        }
        if d.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0]) {
            return Some(Format::Xz);
        }
        if d.starts_with(cm::MAGIC) {
            return Some(Format::Cm);
        }
        match magic {
            Some(zstd::MAGIC) => return Some(Format::Zstd),
            Some(lz4::MAGIC) => return Some(Format::Lz4),
            // Skippable frames are shared by LZ4 and Zstandard.
            Some(m) if m & 0xFFFF_FFF0 == 0x184D_2A50 => {
                let n = d
                    .get(4..8)
                    .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)?;
                return match d.get(8..).and_then(|r| r.get(n..)) {
                    Some(rest) if rest.len() >= 4 => Format::detect(rest),
                    _ => Some(Format::Zstd),
                };
            }
            _ => {}
        }
        if d.len() >= 2 && d[0] & 15 == 8 && d[0] >> 4 <= 7 && (d[0] as u32 * 256 + d[1] as u32).is_multiple_of(31) {
            return Some(Format::Zlib);
        }
        None
    }
}

/// Ceilings that protect a caller from hostile streams.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Total decoded bytes.
    pub max_output: u64,
    /// Largest window or dictionary a stream may ask for.
    pub max_window: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_output: u64::MAX,
            max_window: 128 << 20,
        }
    }
}
impl Limits {
    pub fn output(n: u64) -> Self {
        Limits {
            max_output: n,
            ..Default::default()
        }
    }
}

enum Any {
    Inflate(deflate::Inflate),
    Zstd(Box<zstd::Decoder>),
    Lz4(lz4::Decoder),
    Bzip2(bzip2::Decoder),
    Xz(Box<xz::Decoder>),
    Cm(Box<cm::Decoder>),
}

impl Any {
    fn new(f: Format, limits: &Limits, dict: &[u8]) -> Result<Any> {
        Ok(match f {
            Format::Deflate => Any::Inflate(deflate::Inflate::new(deflate::Wrapper::Raw, dict)),
            Format::Zlib => Any::Inflate(deflate::Inflate::new(deflate::Wrapper::Zlib, dict)),
            Format::Gzip => Any::Inflate(deflate::Inflate::new(deflate::Wrapper::Gzip, &[])),
            Format::Zstd => Any::Zstd(Box::new(zstd::Decoder::new(limits.max_window, dict)?)),
            Format::Lz4 => Any::Lz4(lz4::Decoder::new(dict)),
            Format::Bzip2 => Any::Bzip2(bzip2::Decoder::new()),
            Format::Xz => Any::Xz(Box::new(xz::Decoder::new(limits.max_window))),
            Format::Cm => Any::Cm(Box::new(cm::Decoder::new(limits.max_window))),
        })
    }
    fn step<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<bool> {
        match self {
            Any::Inflate(d) => d.step(inp, w, t),
            Any::Zstd(d) => d.step(inp, w, t),
            Any::Lz4(d) => d.step(inp, w, t),
            Any::Bzip2(d) => d.step(inp, w, t),
            Any::Xz(d) => d.step(inp, w, t),
            Any::Cm(d) => d.step(inp, w, t),
        }
    }
}

/// Decompresses `R` on the fly; implements [`Read`].
pub struct Reader<R, T = NoTrace> {
    inp: Input<R>,
    win: Window,
    dec: Any,
    limits: Limits,
    tracer: T,
    done: bool,
    failed: bool,
}

impl<R: Read> Reader<R> {
    pub fn new(r: R, format: Format) -> Result<Self> {
        Reader::with(r, format, Limits::default(), &[], NoTrace)
    }
}

impl<R: Read, T: Tracer> Reader<R, T> {
    pub fn with(r: R, format: Format, limits: Limits, dict: &[u8], tracer: T) -> Result<Self> {
        Ok(Reader {
            inp: Input::new(r),
            win: Window::new(),
            dec: Any::new(format, &limits, dict)?,
            limits,
            tracer,
            done: false,
            failed: false,
        })
    }
    /// Decodes until output is pending or the stream ends; returns the pending bytes.
    fn advance(&mut self) -> Result<&[u8]> {
        // Whatever a failed step left behind is unverified and must not leak out
        // as if the stream had ended.
        if self.failed {
            return Err(Error::Corrupt("the stream already failed"));
        }
        while self.win.pending().is_empty() && !self.done {
            match self.dec.step(&mut self.inp, &mut self.win, &mut self.tracer) {
                Ok(more) => self.done = !more,
                Err(e) => {
                    self.failed = true;
                    return Err(e);
                }
            }
            if self.win.total() > self.limits.max_output {
                self.failed = true;
                return Err(Error::Limit("decoded size"));
            }
        }
        Ok(self.win.pending())
    }
    /// Appends everything to `out`. On error, `out` holds what was decoded.
    pub fn drain_into(&mut self, out: &mut Vec<u8>) -> Result<()> {
        loop {
            let n = {
                let p = self.advance()?;
                out.extend_from_slice(p);
                p.len()
            };
            if n == 0 {
                return Ok(());
            }
            self.win.drained(n);
        }
    }
    pub fn into_tracer(self) -> T {
        self.tracer
    }
}

impl<R: Read, T: Tracer> Read for Reader<R, T> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let p = self.advance()?;
        let n = p.len().min(buf.len());
        buf[..n].copy_from_slice(&p[..n]);
        self.win.drained(n);
        Ok(n)
    }
}

/// Decompresses a whole buffer with default limits.
pub fn decompress(format: Format, data: &[u8]) -> Result<Vec<u8>> {
    decompress_with(format, data, &Limits::default(), &[])
}

pub fn decompress_with(format: Format, data: &[u8], limits: &Limits, dict: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    Reader::with(data, format, limits.clone(), dict, NoTrace)?.drain_into(&mut out)?;
    Ok(out)
}
