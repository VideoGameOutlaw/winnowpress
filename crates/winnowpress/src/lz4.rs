//! LZ4: the byte-aligned block format and the frame container.

use crate::checksum::{xxh32, Xxh32};
use crate::error::{Error, Result};
use crate::io::{Input, Window};
use crate::matcher::{Chain, Match};
use crate::parallel;
use crate::reader::Decode;
use crate::trace::{Op, Tracer};
use std::io::Read;

pub const MAGIC: u32 = 0x184D_2204;
const MAX_DIST: usize = 65535;
/// The last five bytes of a block are always literals.
const LAST_LITERALS: usize = 5;
/// A match may not start within the last twelve bytes.
const MF_LIMIT: usize = 12;

// ---------------------------------------------------------------- encoding

fn put_len(out: &mut Vec<u8>, mut n: usize) {
    while n >= 255 {
        out.push(255);
        n -= 255;
    }
    out.push(n as u8);
}

fn put_sequence(out: &mut Vec<u8>, lits: &[u8], m: Option<Match>) {
    let l = lits.len().min(15);
    let ml = m.map_or(0, |m| (m.len as usize - 4).min(15));
    out.push((l << 4 | ml) as u8);
    if l == 15 {
        put_len(out, lits.len() - 15);
    }
    out.extend_from_slice(lits);
    if let Some(m) = m {
        out.extend_from_slice(&(m.dist as u16).to_le_bytes());
        if ml == 15 {
            put_len(out, m.len as usize - 19);
        }
    }
}

/// Bytes a sequence costs beyond its literals.
fn extra_len(n: usize) -> u32 {
    if n < 15 {
        0
    } else {
        ((n - 15) / 255 + 1) as u32
    }
}

/// Compresses `data[from..]` as one LZ4 block; bytes before `from` are history.
/// Levels 1-3 are greedy, 4-8 lazy, 9 and up a full optimal parse by size.
pub fn compress_block(data: &[u8], from: usize, level: u32) -> Vec<u8> {
    let end = data.len();
    let mut out = Vec::with_capacity((end - from) / 2 + 16);
    let mut anchor = from;
    if end - from > MF_LIMIT {
        let last_start = end - MF_LIMIT;
        if level >= 9 {
            for (p, m) in optimal(data, from) {
                put_sequence(&mut out, &data[anchor..p], Some(m));
                anchor = p + m.len as usize;
            }
        } else {
            let depth = [1, 1, 2, 4, 8, 16, 32, 64, 128][level as usize];
            let mut chain = Chain::new(data, 4, MAX_DIST);
            for p in 0..from {
                chain.insert(p);
            }
            let mut p = from;
            let mut misses = 0;
            while p <= last_start {
                let max = end - LAST_LITERALS - p;
                let mut found = chain.best(p, 3, max, depth);
                chain.insert(p);
                if found.is_none() {
                    // Skip faster through data that does not compress.
                    misses += 1;
                    p += 1 + if level <= 2 { misses >> 6 } else { 0 };
                    continue;
                }
                misses = 0;
                while level >= 4 && p < last_start {
                    let m = found.unwrap();
                    let next = chain.best(p + 1, m.len as usize + 1, end - LAST_LITERALS - p - 1, depth);
                    if next.is_none() {
                        break;
                    }
                    p += 1;
                    chain.insert(p);
                    found = next;
                }
                let m = found.unwrap();
                put_sequence(&mut out, &data[anchor..p], Some(m));
                let stop = p + m.len as usize;
                let stride = if level == 1 { 3 } else { 1 };
                for q in (p + 1..stop.min(last_start + 1)).step_by(stride) {
                    chain.insert(q);
                }
                p = stop;
                anchor = p;
            }
        }
    }
    put_sequence(&mut out, &data[anchor..], None);
    out
}

/// Backward dynamic programming over output size. A literal costs one byte plus
/// the occasional run-length byte, which the literal-run length tracked per
/// position accounts for exactly.
fn optimal(data: &[u8], from: usize) -> Vec<(usize, Match)> {
    let end = data.len();
    let n = end - from;
    let mut tree = crate::matcher::Tree::new(data, MAX_DIST, 512, 1 << 16);
    let mut found = Vec::new();
    let mut best_at: Vec<Match> = vec![Match { len: 0, dist: 0 }; n];
    for p in 0..end - MF_LIMIT + 1 {
        let max = end - LAST_LITERALS - p;
        tree.matches(p, max, &mut found);
        if p >= from {
            if let Some(m) = found.last() {
                best_at[p - from] = *m;
            }
        }
    }
    // cost[i]: bytes to encode data[i..]; run[i]: literals that begin it.
    let mut cost = vec![0u32; n + 1];
    let mut run = vec![0u32; n + 1];
    let mut take = vec![0u32; n + 1];
    cost[n] = 1;
    for i in (0..n).rev() {
        let r = run[i + 1] + 1;
        let grow = extra_len(r as usize) - extra_len(r as usize - 1);
        cost[i] = cost[i + 1] + 1 + grow;
        run[i] = r;
        let m = best_at[i];
        if m.len >= 4 {
            // For one distance, shorter lengths can still win; checking a bounded
            // set keeps long runs linear.
            let top = m.len as usize;
            for len in (4..=top.min(64)).chain((top > 64).then_some(top)) {
                let c = cost[i + len] + 3 + extra_len(len - 4);
                // A run of literals after a match re-uses that match's token.
                if c <= cost[i] {
                    cost[i] = c;
                    run[i] = 0;
                    take[i] = len as u32;
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if take[i] > 0 {
            out.push((
                from + i,
                Match {
                    len: take[i],
                    dist: best_at[i].dist,
                },
            ));
            i += take[i] as usize;
        } else {
            i += 1;
        }
    }
    out
}

/// Choices the frame format offers.
#[derive(Clone, Debug)]
pub struct FrameOptions {
    pub level: u32,
    /// Block size code: 4 is 64 KiB, 5 is 256 KiB, 6 is 1 MiB, 7 is 4 MiB.
    pub block_code: u8,
    /// Blocks may refer to the 64 KiB before them.
    pub linked: bool,
    pub block_checksum: bool,
    pub content_checksum: bool,
    pub content_size: bool,
    pub dict: Vec<u8>,
    pub threads: usize,
}
impl Default for FrameOptions {
    fn default() -> Self {
        FrameOptions {
            level: 3,
            block_code: 7,
            linked: true,
            block_checksum: false,
            content_checksum: true,
            content_size: true,
            dict: vec![],
            threads: 1,
        }
    }
}

pub fn compress(data: &[u8], level: u32, threads: usize) -> Vec<u8> {
    compress_frame(
        data,
        &FrameOptions {
            level,
            threads,
            ..Default::default()
        },
    )
}

pub fn compress_frame(data: &[u8], o: &FrameOptions) -> Vec<u8> {
    let code = o.block_code.clamp(4, 7);
    let size = 1usize << (8 + 2 * code as usize);
    let mut out = MAGIC.to_le_bytes().to_vec();
    let mut head = vec![
        0x40 | (!o.linked as u8) << 5
            | (o.block_checksum as u8) << 4
            | (o.content_size as u8) << 3
            | (o.content_checksum as u8) << 2,
        code << 4,
    ];
    if o.content_size {
        head.extend_from_slice(&(data.len() as u64).to_le_bytes());
    }
    head.push((xxh32(&head) >> 8) as u8);
    out.extend(head);
    let dict = &o.dict[o.dict.len().saturating_sub(MAX_DIST)..];
    let blocks = data.len().div_ceil(size);
    let parts = parallel::map(blocks, o.threads, |i| {
        let (a, b) = (i * size, data.len().min((i + 1) * size));
        if (i == 0 || !o.linked) && !dict.is_empty() {
            let mut joined = dict.to_vec();
            joined.extend_from_slice(&data[a..b]);
            compress_block(&joined, dict.len(), o.level)
        } else {
            let hist = if o.linked { a.min(MAX_DIST) } else { 0 };
            compress_block(&data[a - hist..b], hist, o.level)
        }
    });
    for (i, p) in parts.iter().enumerate() {
        let raw = &data[i * size..data.len().min((i + 1) * size)];
        let (body, flag) = if p.len() < raw.len() {
            (&p[..], 0)
        } else {
            (raw, 1u32 << 31)
        };
        out.extend_from_slice(&(body.len() as u32 | flag).to_le_bytes());
        out.extend_from_slice(body);
        if o.block_checksum {
            out.extend_from_slice(&xxh32(body).to_le_bytes());
        }
    }
    out.extend_from_slice(&[0; 4]);
    if o.content_checksum {
        out.extend_from_slice(&xxh32(data).to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------- decoding

/// Decodes one block into the window, which must not grow by more than `max`.
pub fn decode_block<T: Tracer>(src: &[u8], w: &mut Window, max: usize, t: &mut T) -> Result<()> {
    let limit = w.total() + max as u64;
    let mut p = 0;
    let byte = |p: &mut usize| -> Result<usize> {
        let b = *src.get(*p).ok_or(Error::Corrupt("LZ4 block ends early"))?;
        *p += 1;
        Ok(b as usize)
    };
    let long = |p: &mut usize, base: usize| -> Result<usize> {
        let mut n = base;
        loop {
            let b = byte(p)?;
            n += b;
            if b != 255 {
                return Ok(n);
            }
        }
    };
    loop {
        let start = p;
        let token = byte(&mut p)?;
        let mut lits = token >> 4;
        if lits == 15 {
            lits = long(&mut p, 15)?;
        }
        let overhead = p - start;
        let end = p
            .checked_add(lits)
            .filter(|&e| e <= src.len())
            .ok_or(Error::Corrupt("LZ4 literals run past the block"))?;
        if w.total() + lits as u64 > limit {
            return Err(Error::Corrupt("LZ4 block decodes to more than its maximum size"));
        }
        w.extend(&src[p..end]);
        if T::ON {
            // The token is charged to the literals when no match follows.
            let share = if end == src.len() && lits > 0 {
                overhead as f32 * 8.0 / lits as f32
            } else {
                0.0
            };
            for &b in &src[p..end] {
                t.op(Op::Lit {
                    byte: b,
                    cost: 8.0 + share,
                });
            }
        }
        p = end;
        if p == src.len() {
            return Ok(());
        }
        let dist = byte(&mut p)? | byte(&mut p)? << 8;
        let mut len = (token & 15) + 4;
        let at = p;
        if len == 19 {
            len = long(&mut p, 19)?;
        }
        if w.total() + len as u64 > limit {
            return Err(Error::Corrupt("LZ4 block decodes to more than its maximum size"));
        }
        w.copy(dist, len)?;
        if T::ON {
            let cost = (overhead + 2 + p - at) as f32 * 8.0;
            t.op(Op::Match {
                len: len as u32,
                dist: dist as u32,
                rep: false,
                cost,
            });
        }
        if p == src.len() {
            return Err(Error::Corrupt("LZ4 block ends with a match"));
        }
    }
}

struct Frame {
    linked: bool,
    block_checksum: bool,
    block_max: usize,
    content_size: Option<u64>,
    checksum: Option<Xxh32>,
    produced: u64,
}

/// Streaming LZ4 frame decoder: concatenated and skippable frames included.
pub struct Decoder {
    frame: Option<Frame>,
    frames: u64,
    dict: Vec<u8>,
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new(dict: &[u8]) -> Self {
        Decoder {
            frame: None,
            frames: 0,
            dict: dict[dict.len().saturating_sub(MAX_DIST)..].to_vec(),
            buf: Vec::new(),
        }
    }

    fn header<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<()> {
        let at = inp.bit_pos();
        let magic = inp.u32le()?;
        if magic & 0xFFFF_FFF0 == 0x184D_2A50 {
            t.open("skippable frame", at, w.total());
            let n = inp.u32le()?;
            inp.skip(n as u64)?;
            if T::ON {
                t.field("size", n.to_string());
            }
            t.close(inp.bit_pos(), w.total());
            self.frames += 1;
            return Ok(());
        }
        if magic != MAGIC {
            return Err(Error::Corrupt("LZ4 frame magic missing"));
        }
        t.open("lz4 frame header", at, w.total());
        let mut head = Vec::with_capacity(16);
        inp.read_into(&mut head, 2)?;
        let (flg, bd) = (head[0], head[1]);
        if flg >> 6 != 1 {
            return Err(Error::Corrupt("LZ4 frame version"));
        }
        if flg & 2 != 0 || bd & 0x8F != 0 {
            return Err(Error::Corrupt("reserved LZ4 frame bit set"));
        }
        let code = bd >> 4;
        if code < 4 {
            return Err(Error::Corrupt("LZ4 block size code"));
        }
        let mut content_size = None;
        if flg & 8 != 0 {
            inp.read_into(&mut head, 8)?;
            content_size = Some(u64::from_le_bytes(head[2..10].try_into().unwrap()));
        }
        if flg & 1 != 0 {
            inp.read_into(&mut head, 4)?;
            if self.dict.is_empty() {
                return Err(Error::Dictionary("the LZ4 frame names a dictionary"));
            }
        }
        if inp.byte()? != (xxh32(&head) >> 8) as u8 {
            return Err(Error::Checksum("LZ4 frame header"));
        }
        let block_max = 1usize << (8 + 2 * code as usize);
        w.begin(MAX_DIST);
        if !self.dict.is_empty() {
            w.preload(&self.dict);
        }
        if T::ON {
            t.field("block maximum", block_max.to_string());
            t.field("linked blocks", (flg & 32 == 0).to_string());
            t.field("block checksums", (flg & 16 != 0).to_string());
            t.field("content checksum", (flg & 4 != 0).to_string());
            if let Some(n) = content_size {
                t.field("content size", n.to_string());
            }
        }
        t.close(inp.bit_pos(), w.total());
        self.frame = Some(Frame {
            linked: flg & 32 == 0,
            block_checksum: flg & 16 != 0,
            block_max,
            content_size,
            checksum: (flg & 4 != 0).then(Xxh32::default),
            produced: 0,
        });
        Ok(())
    }
}

impl Decode for Decoder {
    fn step<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<bool> {
        let Some(f) = &mut self.frame else {
            if self.frames > 0 && inp.at_end()? {
                return Ok(false);
            }
            self.header(inp, w, t)?;
            return Ok(true);
        };
        let at = inp.bit_pos();
        let word = inp.u32le()?;
        if word == 0 {
            t.open("lz4 frame end", at, w.total());
            if let Some(h) = &f.checksum {
                if inp.u32le()? != h.finish() {
                    return Err(Error::Checksum("LZ4 content"));
                }
            }
            if f.content_size.is_some_and(|n| n != f.produced) {
                return Err(Error::Corrupt("LZ4 content size does not match"));
            }
            t.close(inp.bit_pos(), w.total());
            self.frame = None;
            self.frames += 1;
            return Ok(true);
        }
        let stored = word >> 31 != 0;
        let n = (word & 0x7FFF_FFFF) as usize;
        if n > f.block_max {
            return Err(Error::Corrupt("LZ4 block larger than the frame allows"));
        }
        t.open(if stored { "uncompressed block" } else { "lz4 block" }, at, w.total());
        let before = w.total();
        self.buf.clear();
        inp.read_into(&mut self.buf, n)?;
        if f.block_checksum && inp.u32le()? != xxh32(&self.buf) {
            return Err(Error::Checksum("LZ4 block"));
        }
        if !f.linked && f.produced > 0 {
            if self.dict.is_empty() {
                w.cut();
            } else {
                w.begin(MAX_DIST);
                w.preload(&self.dict);
            }
        }
        if stored {
            w.extend(&self.buf);
            if T::ON {
                t.op(Op::Raw {
                    len: n as u32,
                    cost: 8.0 * n as f32,
                });
            }
        } else {
            decode_block(&self.buf, w, f.block_max, t)?;
        }
        let made = (w.total() - before) as usize;
        f.produced += made as u64;
        if let Some(h) = &mut f.checksum {
            h.update(w.tail(made));
        }
        if T::ON {
            t.field("compressed", n.to_string());
            t.field("decoded", made.to_string());
        }
        t.close(inp.bit_pos(), w.total());
        Ok(true)
    }
}

/// Decodes a bare block whose decoded size is at most `max`.
pub fn decompress_block(src: &[u8], dict: &[u8], max: usize) -> Result<Vec<u8>> {
    let mut w = Window::new();
    w.begin(MAX_DIST);
    w.preload(dict);
    decode_block(src, &mut w, max, &mut crate::trace::NoTrace)?;
    Ok(w.pending().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_of_block_rules_hold() {
        // Runs make every parser want to match right up to the end.
        for n in 0..200usize {
            for level in [1, 3, 5, 9] {
                let d = vec![b'a'; n];
                let c = compress_block(&d, 0, level);
                assert_eq!(decompress_block(&c, &[], n).unwrap(), d);
                if n > 0 {
                    // The format says five, whatever the encoder's constant says.
                    let tail = c.len() - 5.min(n);
                    assert!(c[tail..].iter().all(|&b| b == b'a'), "n={n} level={level}");
                }
            }
        }
    }

    #[test]
    fn match_distance_zero_is_rejected() {
        assert!(decompress_block(&[0x10, b'a', 0, 0, 0x50, 1, 2, 3, 4, 5], &[], 100).is_err());
    }
}
