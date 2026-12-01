//! WPCM: a context-mixing compressor. The format is described in `docs/wpcm.md`.
//!
//! Each bit is predicted by several context models; a small online-trained
//! logistic mixer combines them; two adaptive maps correct the result; and a
//! binary arithmetic coder spends `-log2 p` bits on the outcome. Decoding
//! repeats the same predictions, so it costs as much as encoding.

use crate::checksum::crc32;
use crate::error::{Error, Result};
use crate::io::{Input, Window};
use crate::parallel;
use crate::reader::Decode;
use crate::trace::{Op, Tracer};
use std::io::Read;

pub const MAGIC: &[u8] = b"WPCM\x01";
/// Bytes per independently coded block at the default level.
const BLOCK: usize = 4 << 20;
/// Orders 1-4 and 6, a word model and a sparse model, each with two counters,
/// plus order 0 and the match model.
const CONTEXTS: usize = 7;
const INPUTS: usize = CONTEXTS * 2 + 3;

/// e^v from IEEE additions, multiplications and divisions only. The table built
/// from it is part of the format, and a platform's own `exp` may round differently.
fn exp(v: f64) -> f64 {
    let r = v / 1024.0;
    let mut t = 1.0 + r * (1.0 + r / 2.0 * (1.0 + r / 3.0 * (1.0 + r / 4.0 * (1.0 + r / 5.0))));
    for _ in 0..10 {
        t *= t;
    }
    t
}

fn squash(x: i32) -> i32 {
    // Logistic function: x in 1/256 units, result in 12 bits.
    let x = x.clamp(-2047, 2047);
    (4096.0 / (1.0 + exp(-x as f64 / 256.0))) as i32
}

/// Precomputed logistic tables, built with the same integer rounding everywhere.
struct Tables {
    squash: Vec<u16>,
    stretch: Vec<i16>,
}
impl Tables {
    fn new() -> Self {
        let squash: Vec<u16> = (0..4096).map(|i| squash(i - 2048).clamp(1, 4095) as u16).collect();
        // Inverse by search, so encoder and decoder agree bit for bit.
        let mut stretch = vec![0i16; 4096];
        let mut x = 0usize;
        for (p, s) in stretch.iter_mut().enumerate() {
            while x < 4095 && (squash[x] as usize) < p {
                x += 1;
            }
            *s = (x as i32 - 2048) as i16;
        }
        Tables { squash, stretch }
    }
    #[inline]
    fn squash(&self, x: i32) -> i32 {
        self.squash[(x.clamp(-2047, 2047) + 2048) as usize] as i32
    }
}

/// A hashed slot: probability in the high 22 bits, hit count in the low 10.
#[inline]
fn adapt(slot: &mut u32, bit: u32, limit: u32) {
    let n = *slot & 1023;
    let p = *slot >> 10;
    let target = if bit == 1 { (1u32 << 22) - 1 } else { 0 };
    let delta = (target as i64 - p as i64) * 2 / (2 * n as i64 + 3);
    let p = (p as i64 + delta) as u32;
    *slot = p << 10 | (n + 1).min(limit);
}

/// Adaptive probability map (secondary symbol estimation): refines a
/// probability given a small context by interpolating between 33 buckets.
struct Apm {
    t: Vec<u16>,
    at: usize,
}
impl Apm {
    fn new(contexts: usize, tb: &Tables) -> Self {
        let row: Vec<u16> = (0..33).map(|j| (tb.squash((j - 16) * 128) * 16) as u16).collect();
        Apm {
            t: row.repeat(contexts),
            at: 0,
        }
    }
    fn refine(&mut self, st: i32, cx: usize) -> i32 {
        let pos = (st.clamp(-2047, 2047) + 2048) as usize;
        let (lo, w) = (pos / 128, pos % 128);
        self.at = cx * 33 + lo + usize::from(w >= 64);
        let i = cx * 33 + lo;
        ((self.t[i] as usize * (128 - w) + self.t[i + 1] as usize * w) / 128 / 16) as i32
    }
    fn update(&mut self, bit: u32) {
        let v = &mut self.t[self.at];
        let target = if bit == 1 { 65535i32 } else { 0 };
        *v = (*v as i32 + (target - *v as i32) / 64) as u16;
    }
}

struct Predictor {
    tb: Tables,
    /// Slots for all hashed contexts; `mask` selects one.
    slots: Vec<u32>,
    checks: Vec<u8>,
    mask: usize,
    order0: Vec<u32>,
    weights: Vec<i32>,
    inputs: [i32; INPUTS],
    /// Slot index per context for the current bit.
    idx: [usize; CONTEXTS],
    base: [u32; CONTEXTS],
    set: usize,
    apm: [Apm; 2],
    /// History for the match model.
    hist: Vec<u8>,
    heads: Vec<u32>,
    match_at: usize,
    match_len: u32,
    match_slots: Vec<u32>,
    match_ix: usize,
    c0: u32,
    c4: u64,
    bit_pos: u32,
    word: u32,
    mixed: i32,
    out: i32,
}

impl Predictor {
    fn new(bits: u32) -> Self {
        let tb = Tables::new();
        let apm = [Apm::new(256, &tb), Apm::new(1 << 16, &tb)];
        let mut p = Predictor {
            slots: vec![1 << 31; 1 << bits],
            checks: vec![0; 1 << (bits - 4)],
            mask: (1 << bits) - 1,
            order0: vec![1 << 31; 256],
            weights: vec![(1 << 16) * 3 / 10; INPUTS * 256 * 4],
            inputs: [0; INPUTS],
            idx: [0; CONTEXTS],
            base: [0; CONTEXTS],
            set: 0,
            apm,
            hist: Vec::new(),
            heads: vec![0; 1 << 18],
            match_at: 0,
            match_len: 0,
            match_slots: vec![1 << 31; 64 * 2],
            match_ix: 0,
            c0: 1,
            c4: 0,
            bit_pos: 0,
            word: 0,
            mixed: 0,
            out: 2048,
            tb,
        };
        p.contexts();
        p.predict();
        p
    }

    /// New context hashes at a byte boundary.
    fn contexts(&mut self) {
        let c = self.c4;
        let keys = [
            c & 0xFF,
            c & 0xFFFF,
            c & 0xFF_FFFF,
            c & 0xFFFF_FFFF,
            c & 0xFFFF_FFFF_FFFF,
            self.word as u64,
            c >> 8 & 0xFFFF,
        ];
        for (i, k) in keys.into_iter().enumerate() {
            let h = (k.wrapping_add(i as u64 + 1) ^ (i as u64) << 56).wrapping_mul(0x9E37_79B1_85EB_CA87);
            self.base[i] = (h >> 32) as u32;
        }
        self.locate(0);
    }

    /// Each half-byte gets a row of sixteen slots guarded by a check byte; a
    /// mismatch resets the row instead of mixing unrelated statistics.
    fn locate(&mut self, half: u32) {
        for i in 0..CONTEXTS {
            let mut h = self.base[i];
            if half == 1 {
                h = (h ^ self.c0.wrapping_mul(0x2545_F491)).wrapping_mul(0x9E37_79B1);
                h ^= h >> 15;
            }
            let row = (h as usize >> 4) & (self.mask >> 4);
            let check = (h >> 24) as u8 | 1;
            if self.checks[row] != check {
                self.checks[row] = check;
                self.slots[row << 4..(row + 1) << 4].fill(1 << 31);
            }
            self.idx[i] = row << 4;
        }
    }

    #[inline]
    fn slot(&self, i: usize) -> usize {
        // Within a nibble the bits seen so far index a 15-node tree.
        let node = if self.bit_pos < 4 {
            self.c0
        } else {
            self.c0 & ((1 << (self.bit_pos - 4)) - 1) | 1 << (self.bit_pos - 4)
        };
        self.idx[i] + node as usize
    }

    fn predict(&mut self) {
        for i in 0..CONTEXTS {
            let s = self.slots[self.slot(i)];
            let st = self.tb.stretch[(s >> 20) as usize] as i32;
            let n = (s & 1023) as i32;
            self.inputs[2 * i] = if n == 0 { 0 } else { st };
            // Confidence input: deterministic contexts speak louder with age.
            let p = (s >> 20) as i32;
            self.inputs[2 * i + 1] = if n == 0 { 0 } else { (p - 2048) * n.min(30) / 32 };
        }
        let o0 = self.order0[self.c0 as usize];
        self.inputs[2 * CONTEXTS] = self.tb.stretch[(o0 >> 20) as usize] as i32;
        self.inputs[2 * CONTEXTS + 1] = 0;
        let mut state = 0;
        if self.match_len > 0 {
            let predicted = self.hist[self.match_at] as u32 | 256;
            if predicted >> (8 - self.bit_pos) == self.c0 {
                let bit = predicted >> (7 - self.bit_pos) & 1;
                self.match_ix = (self.match_len.min(63) * 2 + bit) as usize;
                let s = self.match_slots[self.match_ix];
                self.inputs[2 * CONTEXTS + 1] = self.tb.stretch[(s >> 20) as usize] as i32;
                state = 1 + usize::from(self.match_len >= 16) + usize::from(self.match_len >= 32);
            } else {
                self.match_len = 0;
            }
        }
        self.inputs[2 * CONTEXTS + 2] = 256;
        self.set = (state * 256 + self.c0 as usize) * INPUTS;
        let w = &self.weights[self.set..self.set + INPUTS];
        let dot: i64 = w.iter().zip(&self.inputs).map(|(&w, &x)| w as i64 * x as i64).sum();
        let st = (dot >> 16).clamp(-2047, 2047) as i32;
        self.mixed = self.tb.squash(st);
        let a = self.apm[0].refine(st, self.c0 as usize);
        let cx = (self.c0 as usize | (self.c4 as usize & 0xFF) << 8) & 0xFFFF;
        let b = self.apm[1].refine(st, cx);
        self.out = ((2 * self.mixed + a + b) / 4).clamp(1, 4095);
    }

    /// Probability that the next bit is one, in 1/4096.
    fn p(&self) -> u32 {
        self.out as u32
    }

    fn update(&mut self, bit: u32) {
        let err = ((bit as i32) << 12) - self.mixed;
        let w = &mut self.weights[self.set..self.set + INPUTS];
        for (w, &x) in w.iter_mut().zip(&self.inputs) {
            *w = (*w + ((x * err + 0x2000) >> 14)).clamp(-(1 << 20), 1 << 20);
        }
        for i in 0..CONTEXTS {
            let s = self.slot(i);
            adapt(&mut self.slots[s], bit, 250);
        }
        adapt(&mut self.order0[self.c0 as usize], bit, 1000);
        if self.match_len > 0 {
            adapt(&mut self.match_slots[self.match_ix], bit, 1000);
        }
        self.apm[0].update(bit);
        self.apm[1].update(bit);
        self.c0 = self.c0 << 1 | bit;
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            let b = self.c0 as u8;
            self.byte(b);
        } else if self.bit_pos == 4 {
            self.locate(1);
        }
        self.predict();
    }

    fn byte(&mut self, b: u8) {
        self.hist.push(b);
        self.c4 = self.c4 << 8 | b as u64;
        self.c0 = 1;
        self.bit_pos = 0;
        self.word = if b.is_ascii_alphanumeric() || b >= 128 {
            (self.word.wrapping_add(b.to_ascii_lowercase() as u32 + 1)).wrapping_mul(0x2F0B_4C47)
        } else {
            0
        };
        let n = self.hist.len();
        if self.match_len > 0 && self.hist[self.match_at] == b {
            self.match_at += 1;
            self.match_len = (self.match_len + 1).min(65535);
        } else {
            self.match_len = 0;
        }
        if n >= 6 {
            let h = ((self.c4 & 0xFFFF_FFFF_FFFF).wrapping_mul(0x9E37_79B1_85EB_CA87) >> 46) as usize;
            if self.match_len == 0 {
                self.match_at = self.heads[h] as usize;
                if self.match_at > 0 {
                    let max = self.match_at.min(400);
                    let len = (0..max)
                        .take_while(|&k| self.hist[self.match_at - 1 - k] == self.hist[n - 1 - k])
                        .count();
                    self.match_len = len as u32;
                }
            }
            self.heads[h] = n as u32;
        }
        self.contexts();
    }
}

fn table_bits(n: usize) -> u32 {
    (n.max(1).ilog2() + 5).clamp(16, 24)
}

fn encode_block(d: &[u8]) -> Vec<u8> {
    let mut m = Predictor::new(table_bits(d.len()));
    let (mut lo, mut hi) = (0u32, u32::MAX);
    let mut out = Vec::with_capacity(d.len() / 3);
    for &b in d {
        for i in (0..8).rev() {
            let bit = (b >> i & 1) as u32;
            let mid = lo + (((hi - lo) as u64 * m.p() as u64) >> 12) as u32;
            if bit == 1 {
                hi = mid;
            } else {
                lo = mid + 1;
            }
            m.update(bit);
            while (lo ^ hi) >> 24 == 0 {
                out.push((hi >> 24) as u8);
                lo <<= 8;
                hi = hi << 8 | 255;
            }
        }
    }
    // Enough leading bytes of a value inside the final interval.
    out.extend_from_slice(&(lo.saturating_add(1 << 16).min(hi)).to_be_bytes());
    out
}

pub fn compress(data: &[u8], threads: usize) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let n = data.len().div_ceil(BLOCK);
    let parts = parallel::map(n, threads, |i| {
        encode_block(&data[i * BLOCK..data.len().min((i + 1) * BLOCK)])
    });
    for (p, raw) in parts.iter().zip(data.chunks(BLOCK)) {
        out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        out.extend_from_slice(&(p.len() as u32).to_le_bytes());
        out.extend_from_slice(&crc32(0, raw).to_le_bytes());
        out.extend_from_slice(p);
    }
    out.extend_from_slice(&[0; 4]);
    out
}

struct Block {
    model: Predictor,
    left: usize,
    crc: u32,
    want: u32,
    lo: u32,
    hi: u32,
    code: u32,
    packed_left: u32,
}

impl Block {
    fn next<R: Read>(&mut self, inp: &mut Input<R>) -> Result<u32> {
        if self.packed_left == 0 {
            return Err(Error::Corrupt("WPCM block ends early"));
        }
        self.packed_left -= 1;
        Ok(inp.byte()? as u32)
    }
}

enum State {
    Magic,
    Between,
    Block(Box<Block>),
    Done,
}

pub struct Decoder {
    state: State,
    max_window: u64,
}

impl Decoder {
    pub fn new(max_window: u64) -> Self {
        Decoder {
            state: State::Magic,
            max_window,
        }
    }
}

impl Decode for Decoder {
    fn step<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<bool> {
        match &mut self.state {
            State::Magic => {
                let mut m = vec![];
                inp.read_into(&mut m, MAGIC.len())?;
                if m != MAGIC {
                    return Err(Error::Corrupt("WPCM magic missing"));
                }
                self.state = State::Between;
            }
            State::Between => {
                let at = inp.bit_pos();
                let n = inp.u32le()? as usize;
                if n == 0 {
                    self.state = State::Done;
                    return Ok(true);
                }
                if n > BLOCK || n as u64 > self.max_window {
                    return Err(Error::Limit("WPCM block size"));
                }
                let packed = inp.u32le()?;
                let want = inp.u32le()?;
                if packed < 4 {
                    return Err(Error::Corrupt("WPCM block too short"));
                }
                t.open("context-mixed block", at, w.total());
                if T::ON {
                    t.field("decoded", n.to_string());
                    t.field("compressed", packed.to_string());
                    t.field("slots", (1u64 << table_bits(n)).to_string());
                }
                let code = inp.u32le()?.swap_bytes();
                self.state = State::Block(Box::new(Block {
                    model: Predictor::new(table_bits(n)),
                    left: n,
                    crc: 0,
                    want,
                    lo: 0,
                    hi: u32::MAX,
                    code,
                    packed_left: packed - 4,
                }));
            }
            State::Block(b) => {
                let before = w.total();
                for _ in 0..b.left.min(16 << 10) {
                    let mut byte = 0u32;
                    let mut cost = 0f32;
                    for _ in 0..8 {
                        let p = b.model.p();
                        let mid = b.lo + (((b.hi - b.lo) as u64 * p as u64) >> 12) as u32;
                        let bit = u32::from(b.code <= mid);
                        if bit == 1 {
                            b.hi = mid;
                        } else {
                            b.lo = mid + 1;
                        }
                        if T::ON {
                            cost += 12.0 - (if bit == 1 { p } else { 4096 - p } as f32).log2();
                        }
                        b.model.update(bit);
                        while (b.lo ^ b.hi) >> 24 == 0 {
                            b.lo <<= 8;
                            b.hi = b.hi << 8 | 255;
                            b.code = b.code << 8 | b.next(inp)?;
                        }
                        byte = byte << 1 | bit;
                    }
                    w.push(byte as u8);
                    b.left -= 1;
                    if T::ON {
                        t.op(Op::Lit { byte: byte as u8, cost });
                    }
                }
                b.crc = crc32(b.crc, w.tail((w.total() - before) as usize));
                if b.left == 0 {
                    if b.packed_left != 0 {
                        return Err(Error::Corrupt("WPCM block has bytes left over"));
                    }
                    if b.crc != b.want {
                        return Err(Error::Checksum("WPCM block CRC-32"));
                    }
                    t.close(inp.bit_pos(), w.total());
                    self.state = State::Between;
                }
            }
            State::Done => {
                if !inp.at_end()? {
                    return Err(Error::Corrupt("bytes after the end of the stream"));
                }
                return Ok(false);
            }
        }
        Ok(true)
    }
}
