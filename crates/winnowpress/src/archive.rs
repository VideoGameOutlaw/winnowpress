//! A seekable archive that is also a plain Zstandard stream.
//!
//! Files are concatenated and cut into independent frames. Two skippable frames
//! follow: a file table, and the seek table of Zstandard's published seekable
//! format. Any Zstandard decoder yields the concatenated contents; this module
//! opens any byte range by decoding only the frames that cover it.

use crate::checksum::{crc32, xxh64};
use crate::error::{Error, Result};
use crate::parallel;
use crate::reader::{decompress_with, Format, Limits};
use crate::zstd::{self, ZstdOptions};

const SEEK_MAGIC: u32 = 0x8F92_EAB1;
const TABLE_MAGIC: &[u8; 4] = b"WPAT";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub crc32: u32,
    /// Position in the concatenated contents.
    pub offset: u64,
}

#[derive(Clone, Copy, Debug)]
struct Frame {
    at: u64,
    packed: u32,
    start: u64,
    size: u32,
    check: u32,
}

/// Packs files into an archive with frames of `frame_size` decoded bytes.
pub fn create(files: &[(String, Vec<u8>)], frame_size: usize, level: u32, threads: usize) -> Vec<u8> {
    let frame_size = frame_size.clamp(1 << 10, 1 << 27);
    let all: Vec<u8> = files.iter().flat_map(|f| f.1.iter().copied()).collect();
    let chunks: Vec<&[u8]> = all.chunks(frame_size).collect();
    let o = ZstdOptions {
        level,
        checksum: false,
        threads: 1,
        ..Default::default()
    };
    let frames = parallel::map(chunks.len(), threads, |i| zstd::compress_with(chunks[i], &o, None));
    let mut table = TABLE_MAGIC.to_vec();
    table.extend_from_slice(&(files.len() as u32).to_le_bytes());
    for (name, d) in files {
        let name = &name.as_bytes()[..name.len().min(65535)];
        table.extend_from_slice(&(name.len() as u16).to_le_bytes());
        table.extend_from_slice(name);
        table.extend_from_slice(&(d.len() as u64).to_le_bytes());
        table.extend_from_slice(&crc32(0, d).to_le_bytes());
    }
    let c = crc32(0, &table);
    table.extend_from_slice(&c.to_le_bytes());
    let table = zstd::skippable(&table, 0xA);

    let mut out = Vec::new();
    let mut seek = Vec::new();
    for (f, raw) in frames.iter().zip(&chunks) {
        out.extend_from_slice(f);
        seek.extend_from_slice(&(f.len() as u32).to_le_bytes());
        seek.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        seek.extend_from_slice(&(xxh64(raw) as u32).to_le_bytes());
    }
    // The file table counts as a frame that decodes to nothing.
    seek.extend_from_slice(&(table.len() as u32).to_le_bytes());
    seek.extend_from_slice(&0u32.to_le_bytes());
    seek.extend_from_slice(&(xxh64(&[]) as u32).to_le_bytes());
    out.extend(table);
    seek.extend_from_slice(&(chunks.len() as u32 + 1).to_le_bytes());
    seek.push(0x80);
    seek.extend_from_slice(&SEEK_MAGIC.to_le_bytes());
    out.extend(zstd::skippable(&seek, 0xE));
    out
}

/// An opened archive over a byte slice.
pub struct Archive<'a> {
    data: &'a [u8],
    frames: Vec<Frame>,
    pub entries: Vec<Entry>,
}

fn u32_at(d: &[u8], p: usize) -> Result<u32> {
    let b = d.get(p..p + 4).ok_or(Error::UnexpectedEof)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

impl<'a> Archive<'a> {
    pub fn open(data: &'a [u8]) -> Result<Archive<'a>> {
        let bad = || Error::Corrupt("not a seekable archive");
        let foot = data.len().checked_sub(9).ok_or_else(bad)?;
        if u32_at(data, foot + 5)? != SEEK_MAGIC {
            return Err(bad());
        }
        let (count, flags) = (u32_at(data, foot)? as usize, data[foot + 4]);
        if flags & 0x7C != 0 {
            return Err(Error::Corrupt("reserved seek table bits set"));
        }
        let width = if flags & 0x80 != 0 { 12 } else { 8 };
        let body = count.checked_mul(width).ok_or_else(bad)?;
        let first = foot.checked_sub(body).ok_or_else(bad)?;
        let head = first.checked_sub(8).ok_or_else(bad)?;
        if u32_at(data, head)? != 0x184D_2A5E || u32_at(data, head + 4)? as usize != body + 9 {
            return Err(Error::Corrupt("seek table frame header"));
        }
        let mut frames = Vec::new();
        let (mut at, mut start) = (0u64, 0u64);
        for i in 0..count {
            let p = first + i * width;
            let (packed, size) = (u32_at(data, p)?, u32_at(data, p + 4)?);
            let check = if width == 12 { u32_at(data, p + 8)? } else { 0 };
            frames.push(Frame {
                at,
                packed,
                start,
                size,
                check,
            });
            at += packed as u64;
            start += size as u64;
        }
        if at != head as u64 {
            return Err(Error::Corrupt("seek table does not cover the archive"));
        }
        let t = frames.pop().ok_or_else(bad)?;
        let table = &data[t.at as usize..head];
        if table.len() < 20 || u32_at(table, 0)? != 0x184D_2A5A || &table[8..12] != TABLE_MAGIC {
            return Err(Error::Corrupt("archive has no file table"));
        }
        let table = &table[8..];
        let (body, tail) = table.split_at(table.len() - 4);
        if crc32(0, body) != u32_at(tail, 0)? {
            return Err(Error::Checksum("archive file table"));
        }
        let n = u32_at(body, 4)?;
        let mut p = 8;
        let mut entries = Vec::new();
        let mut offset = 0u64;
        for _ in 0..n {
            let len = body
                .get(p..p + 2)
                .map(|b| b[0] as usize | (b[1] as usize) << 8)
                .ok_or(Error::UnexpectedEof)?;
            let name = body.get(p + 2..p + 2 + len).ok_or(Error::UnexpectedEof)?;
            p += 2 + len;
            let size = u32_at(body, p)? as u64 | (u32_at(body, p + 4)? as u64) << 32;
            let crc = u32_at(body, p + 8)?;
            p += 12;
            entries.push(Entry {
                name: String::from_utf8_lossy(name).into_owned(),
                size,
                crc32: crc,
                offset,
            });
            offset = offset
                .checked_add(size)
                .ok_or(Error::Corrupt("archive sizes overflow"))?;
        }
        if p != body.len() || offset != start {
            return Err(Error::Corrupt("archive file table does not match its frames"));
        }
        Ok(Archive { data, frames, entries })
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Decodes `len` bytes of the concatenated contents from `offset`. Returns
    /// the bytes and how many frames had to be decoded.
    pub fn read_at(&self, offset: u64, len: u64) -> Result<(Vec<u8>, usize)> {
        let total = self.frames.last().map_or(0, |f| f.start + f.size as u64);
        let end = offset
            .checked_add(len)
            .filter(|&e| e <= total)
            .ok_or(Error::Corrupt("range outside the archive"))?;
        let mut out = Vec::new();
        let mut used = 0;
        let first = self.frames.partition_point(|f| f.start + f.size as u64 <= offset);
        for f in self.frames[first..].iter().take_while(|f| f.start < end && len > 0) {
            let packed = &self.data[f.at as usize..f.at as usize + f.packed as usize];
            let raw = decompress_with(Format::Zstd, packed, &Limits::output(f.size as u64), &[])?;
            if raw.len() != f.size as usize || (f.check != 0 && xxh64(&raw) as u32 != f.check) {
                return Err(Error::Checksum("archive frame"));
            }
            used += 1;
            let a = offset.saturating_sub(f.start) as usize;
            let b = (end - f.start).min(f.size as u64) as usize;
            out.extend_from_slice(&raw[a..b]);
        }
        Ok((out, used))
    }

    pub fn read(&self, e: &Entry) -> Result<Vec<u8>> {
        let d = self.read_at(e.offset, e.size)?.0;
        if crc32(0, &d) != e.crc32 {
            return Err(Error::Checksum("archive entry"));
        }
        Ok(d)
    }
}
