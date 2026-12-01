use super::optimal;
use super::{fixed_lit, CL_ORDER, DIST, LEN, MAX_MATCH, WINDOW};
use crate::checksum::{adler32, crc32};
use crate::huffman;
use crate::io::BitWriter;
use crate::matcher::Chain;
use crate::parallel;

/// A literal (`len == 0`, value in `dist`) or a match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sym {
    pub len: u16,
    pub dist: u16,
}
impl Sym {
    pub fn lit(b: u8) -> Sym {
        Sym { len: 0, dist: b as u16 }
    }
    pub fn span(self) -> usize {
        self.len.max(1) as usize
    }
}

pub(super) fn len_code(len: usize) -> usize {
    LEN.partition_point(|&(b, _)| b as usize <= len) - 1
}
pub(super) fn dist_code(d: usize) -> usize {
    // Two codes per power of two, so the top two bits of d-1 name the code.
    if d <= 4 {
        return d - 1;
    }
    let l = (d - 1).ilog2() as usize;
    2 * l + ((d - 1) >> (l - 1) & 1)
}

/// Input handled as one parallel job.
const CHUNK: usize = 1 << 20;
const FAST_BLOCK: usize = 1 << 15;

pub(super) struct Hist {
    pub lit: [u32; 288],
    pub dist: [u32; 30],
}
impl Hist {
    pub fn of(syms: &[Sym]) -> Hist {
        let mut h = Hist {
            lit: [0; 288],
            dist: [0; 30],
        };
        h.lit[256] = 1;
        for s in syms {
            if s.len == 0 {
                h.lit[s.dist as usize] += 1;
            } else {
                h.lit[257 + len_code(s.len as usize)] += 1;
                h.dist[dist_code(s.dist as usize)] += 1;
            }
        }
        h
    }
    /// Bits spent on symbols and extra bits with the given code lengths.
    fn body_bits(&self, lit: &[u8], dist: &[u8]) -> u64 {
        let mut n = 0u64;
        for (s, &f) in self.lit.iter().enumerate() {
            if f > 0 {
                let extra = if s > 256 { LEN[s - 257].1 } else { 0 };
                n += f as u64 * (lit[s] + extra) as u64;
            }
        }
        for (s, &f) in self.dist.iter().enumerate() {
            if f > 0 {
                n += f as u64 * (dist[s] + DIST[s].1) as u64;
            }
        }
        n
    }
    pub fn dynamic(&self) -> (Vec<u8>, Vec<u8>) {
        (huffman::lengths(&self.lit[..286], 15), huffman::lengths(&self.dist, 15))
    }
}

/// The run-length coded code lengths of a dynamic block header.
struct Header {
    nlit: usize,
    ndist: usize,
    ncl: usize,
    cl: Vec<u8>,
    /// `(symbol, repeat value, repeat bits)`
    ops: Vec<(u8, u8, u8)>,
    bits: u64,
}

fn header(lit: &[u8], dist: &[u8]) -> Header {
    let nlit = lit.iter().rposition(|&l| l > 0).map_or(257, |i| (i + 1).max(257));
    let ndist = dist.iter().rposition(|&l| l > 0).map_or(1, |i| i + 1);
    let all: Vec<u8> = lit[..nlit].iter().chain(&dist[..ndist]).copied().collect();
    let mut best: Option<Header> = None;
    // Each repeat symbol helps some tables and hurts others; try every subset.
    for mask in 0..8u8 {
        let mut ops = Vec::new();
        let mut i = 0;
        while i < all.len() {
            let v = all[i];
            let mut run = all[i..].iter().take_while(|&&x| x == v).count();
            i += run;
            if v == 0 {
                while mask & 2 != 0 && run >= 11 {
                    let k = run.min(138);
                    ops.push((18, (k - 11) as u8, 7));
                    run -= k;
                }
                while mask & 1 != 0 && run >= 3 {
                    let k = run.min(10);
                    ops.push((17, (k - 3) as u8, 3));
                    run -= k;
                }
            }
            if run > 0 {
                ops.push((v, 0, 0));
                run -= 1;
            }
            while mask & 4 != 0 && run >= 3 {
                let k = run.min(6);
                ops.push((16, (k - 3) as u8, 2));
                run -= k;
            }
            for _ in 0..run {
                ops.push((v, 0, 0));
            }
        }
        let mut f = [0u32; 19];
        for o in &ops {
            f[o.0 as usize] += 1;
        }
        // The code length code must be complete, so give it two symbols.
        if f.iter().filter(|&&x| x > 0).count() == 1 {
            let spare = usize::from(f[0] > 0);
            f[spare] += 1;
        }
        let cl = huffman::lengths(&f, 7);
        let ncl = CL_ORDER.iter().rposition(|&s| cl[s] > 0).map_or(4, |i| (i + 1).max(4));
        let bits = 14 + 3 * ncl as u64 + ops.iter().map(|o| cl[o.0 as usize] as u64 + o.2 as u64).sum::<u64>();
        if best.as_ref().is_none_or(|b| bits < b.bits) {
            best = Some(Header {
                nlit,
                ndist,
                ncl,
                cl,
                ops,
                bits,
            });
        }
    }
    best.unwrap()
}

fn put_symbols(w: &mut BitWriter, syms: &[Sym], lit: &[u8], dist: &[u8]) {
    let (lc, dc) = (huffman::codes_lsb(lit), huffman::codes_lsb(dist));
    for s in syms {
        if s.len == 0 {
            w.put(lc[s.dist as usize] as u64, lit[s.dist as usize] as u32);
            continue;
        }
        let l = len_code(s.len as usize);
        w.put(lc[257 + l] as u64, lit[257 + l] as u32);
        w.put((s.len - LEN[l].0) as u64, LEN[l].1 as u32);
        let d = dist_code(s.dist as usize);
        w.put(dc[d] as u64, dist[d] as u32);
        w.put((s.dist - DIST[d].0) as u64, DIST[d].1 as u32);
    }
    w.put(lc[256] as u64, lit[256] as u32);
}

/// Size in bits of the best encoding of `syms` as one block.
pub(super) fn block_bits(syms: &[Sym], raw_len: usize) -> u64 {
    let h = Hist::of(syms);
    let (l, d) = h.dynamic();
    let dynamic = h.body_bits(&l, &d) + header(&l, &d).bits;
    let fixed = h.body_bits(&fixed_lit(), &[5; 30]);
    let stored = raw_len as u64 * 8 + 37 * (raw_len as u64 / 65535 + 1);
    3 + dynamic.min(fixed).min(stored)
}

/// Writes one block, choosing the cheapest of stored, fixed and dynamic.
pub(super) fn put_block(w: &mut BitWriter, syms: &[Sym], raw: &[u8], last: bool) {
    let h = Hist::of(syms);
    let (l, d) = h.dynamic();
    let head = header(&l, &d);
    let fixed_l = fixed_lit();
    let dynamic = h.body_bits(&l, &d) + head.bits;
    let fixed = h.body_bits(&fixed_l, &[5; 30]);
    let stored = raw.len() as u64 * 8 + 37 * (raw.len() as u64 / 65535 + 1);
    if stored < dynamic.min(fixed) {
        put_stored(w, raw, last);
        return;
    }
    w.put(last as u64, 1);
    if fixed <= dynamic {
        w.put(1, 2);
        put_symbols(w, syms, &fixed_l, &[5; 30]);
        return;
    }
    w.put(2, 2);
    w.put(head.nlit as u64 - 257, 5);
    w.put(head.ndist as u64 - 1, 5);
    w.put(head.ncl as u64 - 4, 4);
    for &s in &CL_ORDER[..head.ncl] {
        w.put(head.cl[s] as u64, 3);
    }
    let cc = huffman::codes_lsb(&head.cl);
    for &(s, v, n) in &head.ops {
        w.put(cc[s as usize] as u64, head.cl[s as usize] as u32);
        w.put(v as u64, n as u32);
    }
    put_symbols(w, syms, &l, &d);
}

pub(super) fn put_stored(w: &mut BitWriter, raw: &[u8], last: bool) {
    let pieces = raw.len().div_ceil(65535).max(1);
    for i in 0..pieces {
        let part = &raw[i * 65535..raw.len().min((i + 1) * 65535)];
        w.put((last && i + 1 == pieces) as u64, 1);
        w.put(0, 2);
        w.align();
        w.put(part.len() as u64, 16);
        w.put(!(part.len() as u16) as u64, 16);
        w.out.extend_from_slice(part);
    }
}

/// `(chain depth, lazy evaluation, good-enough length)` for levels 1..=9.
const PARAMS: [(usize, bool, usize); 9] = [
    (4, false, 16),
    (8, false, 32),
    (16, false, 64),
    (16, true, 32),
    (32, true, 64),
    (64, true, 128),
    (128, true, 258),
    (512, true, 258),
    (2048, true, 258),
];

/// Greedy or one-step-lazy parse of `data[from..]`; earlier bytes are history.
pub(super) fn parse_lazy(data: &[u8], from: usize, level: usize) -> Vec<Sym> {
    let (depth, lazy, good) = PARAMS[level.clamp(1, 9) - 1];
    let mut chain = Chain::new(data, 3, WINDOW);
    for p in 0..from {
        chain.insert(p);
    }
    let mut syms = Vec::with_capacity((data.len() - from) / 4);
    let mut p = from;
    let mut held: Option<crate::matcher::Match> = None;
    while p < data.len() {
        let floor = held.map_or(2, |m| m.len as usize);
        let mut m = if floor >= good && held.is_some() {
            None
        } else {
            let depth = if floor >= 32 { depth / 4 + 1 } else { depth };
            chain.best(p, floor, MAX_MATCH, depth)
        };
        // A three-byte match far away costs more than three literals.
        if m.is_some_and(|m| m.len == 3 && m.dist > 4096) {
            m = None;
        }
        chain.insert(p);
        if let Some(h) = held {
            if m.is_none() {
                // The held match started at p - 1.
                syms.push(Sym {
                    len: h.len as u16,
                    dist: h.dist as u16,
                });
                let end = p - 1 + h.len as usize;
                for q in p + 1..end {
                    chain.insert(q);
                }
                p = end;
                held = None;
                continue;
            }
            syms.push(Sym::lit(data[p - 1]));
            held = m;
            p += 1;
        } else if let Some(x) = m {
            if lazy && p + 1 < data.len() {
                held = m;
                p += 1;
            } else {
                syms.push(Sym {
                    len: x.len as u16,
                    dist: x.dist as u16,
                });
                for q in p + 1..p + x.len as usize {
                    chain.insert(q);
                }
                p += x.len as usize;
            }
        } else {
            syms.push(Sym::lit(data[p]));
            p += 1;
        }
    }
    if let Some(h) = held {
        syms.push(Sym {
            len: h.len as u16,
            dist: h.dist as u16,
        });
    }
    syms
}

/// Raw DEFLATE. Levels: 0 stored, 1-3 greedy, 4-9 lazy, 10-12 optimal parsing
/// with iterated cost models and block splitting.
///
/// The output depends on `data`, `dict` and `level`, not on `threads`.
pub fn deflate(data: &[u8], dict: &[u8], level: u32, threads: usize) -> Vec<u8> {
    if level == 0 {
        let mut w = BitWriter::default();
        put_stored(&mut w, data, true);
        return w.finish();
    }
    let dict = &dict[dict.len().saturating_sub(WINDOW)..];
    let jobs = data.len().div_ceil(CHUNK).max(1);
    let parts = parallel::map(jobs, threads, |i| {
        let (a, b) = (i * CHUNK, data.len().min((i + 1) * CHUNK));
        // History: up to a window of input, topped up from the dictionary.
        let hist = a.min(WINDOW);
        let mut joined = Vec::new();
        let (buf, from): (&[u8], usize) = if a == 0 && !dict.is_empty() {
            joined.extend_from_slice(dict);
            joined.extend_from_slice(&data[..b]);
            (&joined, dict.len())
        } else {
            (&data[a - hist..b], hist)
        };
        let mut w = BitWriter::default();
        let last = i + 1 == jobs;
        if level >= 10 {
            let iterations = match level {
                10 => 4,
                11 => 10,
                _ => 20,
            };
            optimal::encode(buf, from, iterations, last, &mut w);
        } else {
            let syms = parse_lazy(buf, from, level as usize);
            let mut p = from;
            let blocks = syms.chunks(FAST_BLOCK).len().max(1);
            for k in 0..blocks {
                let s = &syms[k * FAST_BLOCK..syms.len().min((k + 1) * FAST_BLOCK)];
                let n: usize = s.iter().map(|s| s.span()).sum();
                put_block(&mut w, s, &buf[p..p + n], last && k + 1 == blocks);
                p += n;
            }
        }
        // A stored block inside the next part aligns to that part's own start,
        // so every part must begin on a byte boundary. An empty stored block
        // ends this one there.
        if !last && !w.bit_len().is_multiple_of(8) {
            put_stored(&mut w, &[], false);
        }
        w.finish()
    });
    parts.concat()
}

pub fn zlib(data: &[u8], level: u32, threads: usize) -> Vec<u8> {
    zlib_with_dict(data, &[], level, threads)
}

pub fn zlib_with_dict(data: &[u8], dict: &[u8], level: u32, threads: usize) -> Vec<u8> {
    let hint: u32 = match level {
        0..=1 => 0,
        2..=5 => 1,
        6 => 2,
        _ => 3,
    };
    let flg = hint << 6 | if dict.is_empty() { 0 } else { 32 };
    let head = 0x7800 | flg;
    let head = head + (31 - head % 31) % 31;
    let mut out = vec![(head >> 8) as u8, head as u8];
    if !dict.is_empty() {
        out.extend_from_slice(&adler32(1, dict).to_be_bytes());
    }
    out.extend(deflate(data, dict, level, threads));
    out.extend_from_slice(&adler32(1, data).to_be_bytes());
    out
}

/// A single gzip member with no name and a zero timestamp.
pub fn gzip(data: &[u8], level: u32, threads: usize) -> Vec<u8> {
    let xfl = match level {
        0..=1 => 4,
        2..=8 => 0,
        _ => 2,
    };
    let mut out = vec![0x1F, 0x8B, 8, 0, 0, 0, 0, 0, xfl, 255];
    out.extend(deflate(data, &[], level, threads));
    out.extend_from_slice(&crc32(0, data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_cover_their_ranges() {
        for len in 3..=258usize {
            let c = len_code(len);
            let top = LEN[c].0 as usize + (1 << LEN[c].1);
            assert!(LEN[c].0 as usize <= len && len < top);
        }
        for d in 1..=32768usize {
            let c = dist_code(d);
            assert!(
                DIST[c].0 as usize <= d && d < DIST[c].0 as usize + (1 << DIST[c].1),
                "{d}"
            );
        }
    }
}
