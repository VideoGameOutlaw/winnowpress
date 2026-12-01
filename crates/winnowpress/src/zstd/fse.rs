//! Finite State Entropy: table descriptions, decoding and encoding tables, and
//! the backward bit reader they run on.

use crate::error::{Error, Result};
use crate::io::BitWriter;

/// Reads a bitstream from its end. The last byte holds a final marker bit.
pub(super) struct Back<'a> {
    d: &'a [u8],
    pos: i64,
}
impl<'a> Back<'a> {
    pub fn new(d: &'a [u8]) -> Result<Self> {
        match d.last() {
            Some(&b) if b != 0 => Ok(Back {
                d,
                pos: d.len() as i64 * 8 - 8 + b.ilog2() as i64,
            }),
            _ => Err(Error::Corrupt("bitstream has no end marker")),
        }
    }
    #[inline]
    fn at(&self, pos: i64, n: u32) -> u64 {
        if n == 0 {
            return 0;
        }
        if pos < 0 {
            // Bits before the start read as zero; `left` exposes the overrun.
            let short = (-pos) as u32;
            return if short >= n { 0 } else { self.at(0, n - short) << short };
        }
        let i = (pos >> 3) as usize;
        let w = if i + 8 <= self.d.len() {
            u64::from_le_bytes(self.d[i..i + 8].try_into().unwrap())
        } else {
            let mut b = [0u8; 8];
            let s = &self.d[i.min(self.d.len())..];
            b[..s.len()].copy_from_slice(s);
            u64::from_le_bytes(b)
        };
        (w >> (pos & 7)) & ((1u64 << n) - 1)
    }
    /// The next `n` bits (at most 56) without consuming them.
    #[inline]
    pub fn peek(&self, n: u32) -> u64 {
        self.at(self.pos - n as i64, n)
    }
    #[inline]
    pub fn skip(&mut self, n: u32) {
        self.pos -= n as i64;
    }
    #[inline]
    pub fn read(&mut self, n: u32) -> u64 {
        self.pos -= n as i64;
        self.at(self.pos, n)
    }
    /// Unread bits; negative after reading past the start.
    #[inline]
    pub fn left(&self) -> i64 {
        self.pos
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Cell {
    pub sym: u8,
    pub bits: u8,
    pub base: u16,
}

/// A decoding table together with the counts it was built from.
#[derive(Clone, Debug)]
pub(super) struct Table {
    pub log: u32,
    pub cells: Vec<Cell>,
    pub counts: Vec<i16>,
}

/// Assigns table cells to symbols. Symbols with count -1 take the top cells.
fn spread(counts: &[i16], log: u32) -> Vec<u8> {
    let size = 1usize << log;
    let mut sym = vec![0u8; size];
    let mut high = size;
    for (s, &c) in counts.iter().enumerate() {
        if c == -1 {
            high -= 1;
            sym[high] = s as u8;
        }
    }
    let step = (size >> 1) + (size >> 3) + 3;
    let mut p = 0;
    for (s, &c) in counts.iter().enumerate() {
        for _ in 0..c.max(0) {
            sym[p] = s as u8;
            loop {
                p = (p + step) & (size - 1);
                if p < high {
                    break;
                }
            }
        }
    }
    sym
}

impl Table {
    pub fn new(counts: &[i16], log: u32) -> Table {
        let size = 1u32 << log;
        let mut next: Vec<u32> = counts.iter().map(|&c| c.unsigned_abs() as u32).collect();
        let cells = spread(counts, log)
            .into_iter()
            .map(|sym| {
                let x = next[sym as usize];
                next[sym as usize] += 1;
                let bits = log - x.ilog2();
                Cell {
                    sym,
                    bits: bits as u8,
                    base: ((x << bits) - size) as u16,
                }
            })
            .collect();
        Table {
            log,
            cells,
            counts: counts.to_vec(),
        }
    }
    /// A table whose only symbol costs nothing.
    pub fn rle(sym: u8) -> Table {
        let mut counts = vec![0; sym as usize + 1];
        counts[sym as usize] = 1;
        Table {
            log: 0,
            cells: vec![Cell { sym, bits: 0, base: 0 }],
            counts,
        }
    }
}

/// Parses a table description; returns counts, log, and bytes used.
pub(super) fn read_counts(d: &[u8], max_sym: usize, max_log: u32) -> Result<(Vec<i16>, u32, usize)> {
    let mut pos = 0usize;
    let total = d.len() * 8;
    let peek = |pos: usize, n: usize| -> u32 {
        (0..n).fold(0, |v, i| {
            let p = pos + i;
            if p < total {
                v | (d[p / 8] as u32 >> (p % 8) & 1) << i
            } else {
                v
            }
        })
    };
    let log = peek(0, 4) + 5;
    pos += 4;
    if log > max_log {
        return Err(Error::Corrupt("FSE accuracy too high"));
    }
    let mut left = 1i32 << log;
    let mut counts = Vec::new();
    while left > 0 {
        if counts.len() > max_sym {
            return Err(Error::Corrupt("FSE table has too many symbols"));
        }
        let bits = (left + 1).ilog2() as usize + 1;
        let half = 1u32 << (bits - 1);
        let t = (1u32 << bits) - 1 - (left as u32 + 1);
        let v = peek(pos, bits);
        let v = if v & (half - 1) < t {
            pos += bits - 1;
            v & (half - 1)
        } else {
            pos += bits;
            if v >= half {
                v - t
            } else {
                v
            }
        };
        let c = v as i32 - 1;
        left -= c.abs();
        counts.push(c as i16);
        if c == 0 {
            loop {
                let r = peek(pos, 2);
                pos += 2;
                counts.resize(counts.len() + r as usize, 0);
                if r < 3 || counts.len() > max_sym + 1 {
                    break;
                }
            }
        }
    }
    if left != 0 || counts.len() > max_sym + 1 {
        return Err(Error::Corrupt("FSE counts do not sum to the table size"));
    }
    if pos > total {
        return Err(Error::Corrupt("FSE table description ends early"));
    }
    Ok((counts, log, pos.div_ceil(8)))
}

pub(super) fn write_counts(counts: &[i16], log: u32) -> Vec<u8> {
    let mut w = BitWriter::default();
    w.put(log as u64 - 5, 4);
    let mut left = 1i32 << log;
    let mut i = 0;
    while left > 0 {
        let c = counts[i] as i32;
        i += 1;
        let bits = (left + 1).ilog2() + 1;
        let half = 1u32 << (bits - 1);
        let t = (1u32 << bits) - 1 - (left as u32 + 1);
        let v = (c + 1) as u32;
        if v < t {
            w.put(v as u64, bits - 1);
        } else if v < half {
            w.put(v as u64, bits);
        } else {
            w.put((v + t) as u64, bits);
        }
        left -= c.abs();
        if c == 0 {
            let mut z = counts[i..].iter().take_while(|&&x| x == 0).count();
            i += z;
            while z >= 3 {
                w.put(3, 2);
                z -= 3;
            }
            w.put(z as u64, 2);
        }
    }
    w.finish()
}

/// Scales a histogram to sum to `1 << log`, giving every present symbol a share.
pub(super) fn normalize(freq: &[u32], log: u32) -> Vec<i16> {
    let total: u64 = freq.iter().map(|&f| f as u64).sum();
    let size = 1i64 << log;
    let len = freq.iter().rposition(|&f| f > 0).map_or(0, |i| i + 1);
    let mut out = vec![0i16; len];
    let mut left = size;
    for (o, &f) in out.iter_mut().zip(freq) {
        if f == 0 {
            continue;
        }
        let scaled = (f as u64 * size as u64) / total;
        // A share below one cell is marked "less than one" and gets a full-length code.
        *o = if scaled == 0 { -1 } else { scaled as i16 };
        left -= o.unsigned_abs() as i64;
    }
    // Give away or reclaim the rounding error where it changes the cost least.
    while left != 0 {
        let delta = left.signum();
        let pick = (0..len)
            .filter(|&i| out[i] > 0 && (delta > 0 || out[i] > 1))
            .max_by(|&a, &b| {
                let gain = |i: usize| {
                    let (c, f) = (out[i] as f64, freq[i] as f64);
                    f * ((c + delta as f64) / c).log2()
                };
                gain(a).total_cmp(&gain(b)).then(b.cmp(&a))
            });
        match pick {
            Some(i) => out[i] += delta as i16,
            // Only sub-unit symbols remain: promote one.
            None => {
                let i = out.iter().position(|&c| c == -1).expect("a symbol exists");
                out[i] = 1 + delta.max(0) as i16;
                if delta < 0 {
                    unreachable!("more symbols than cells");
                }
            }
        }
        left -= delta;
    }
    out
}

/// A table size that suits `n` samples of `symbols` distinct values.
pub(super) fn pick_log(n: usize, symbols: usize, max_log: u32) -> u32 {
    let by_count = (n.max(2) - 1).ilog2().saturating_sub(2);
    let need = (n.max(1).ilog2() + 1).min(symbols.max(2).ilog2() + 2);
    by_count.max(need).clamp(5, max_log)
}

/// Encoding table.
#[derive(Clone, Debug)]
pub(super) struct Enc {
    pub log: u32,
    pub counts: Vec<i16>,
    states: Vec<u16>,
    /// `(delta bits, delta state)` per symbol.
    sym: Vec<(i64, i64)>,
}

impl Enc {
    pub fn new(counts: &[i16], log: u32) -> Enc {
        let size = 1i64 << log;
        let mut cum = vec![0usize; counts.len() + 1];
        for (i, &c) in counts.iter().enumerate() {
            cum[i + 1] = cum[i] + c.unsigned_abs() as usize;
        }
        let mut states = vec![0u16; size as usize];
        let mut fill = cum.clone();
        for (u, &s) in spread(counts, log).iter().enumerate() {
            states[fill[s as usize]] = (size as usize + u) as u16;
            fill[s as usize] += 1;
        }
        let sym = counts
            .iter()
            .enumerate()
            .map(|(i, &c)| {
                let start = cum[i] as i64;
                match c {
                    0 => (0, 0),
                    1 | -1 => (((log as i64) << 16) - size, start - 1),
                    c => {
                        let bits = log - (c as u32 - 1).ilog2();
                        (((bits as i64) << 16) - ((c as i64) << bits), start - c as i64)
                    }
                }
            })
            .collect();
        Enc {
            log,
            counts: counts.to_vec(),
            states,
            sym,
        }
    }
    pub fn rle(sym: u8) -> Enc {
        let mut counts = vec![0; sym as usize + 1];
        counts[sym as usize] = 1;
        Enc {
            log: 0,
            counts,
            states: vec![],
            sym: vec![],
        }
    }
    /// The state that encodes the final symbol.
    pub fn start(&self, s: usize) -> u32 {
        if self.log == 0 {
            return 0;
        }
        let (db, ds) = self.sym[s];
        let bits = (db + (1 << 15)) >> 16;
        let v = (bits << 16) - db;
        self.states[((v >> bits) + ds) as usize] as u32
    }
    #[inline]
    pub fn put(&self, w: &mut BitWriter, state: &mut u32, s: usize) {
        if self.log == 0 {
            return;
        }
        let (db, ds) = self.sym[s];
        let bits = ((*state as i64 + db) >> 16) as u32;
        w.put(*state as u64 & ((1 << bits) - 1), bits);
        *state = self.states[((*state as i64 >> bits) + ds) as usize] as u32;
    }
    pub fn flush(&self, w: &mut BitWriter, state: u32) {
        w.put(state as u64 & ((1u64 << self.log) - 1), self.log);
    }
    /// Cost of coding `freq` with this table in bits; `None` if a symbol is missing.
    pub fn cost(&self, freq: &[u32]) -> Option<f64> {
        let mut bits = 0.0;
        for (s, &f) in freq.iter().enumerate().filter(|(_, &f)| f > 0) {
            match self.counts.get(s) {
                None | Some(0) => return None,
                Some(&c) => bits += f as f64 * (self.log as f64 - (c.unsigned_abs() as f64).log2()),
            }
        }
        Some(bits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_round_trip_and_stay_exact() {
        let mut x = 5u32;
        for round in 0..500u32 {
            let n = 2 + round as usize % 50;
            let freq: Vec<u32> = (0..n)
                .map(|_| {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    if x >> 30 == 0 {
                        0
                    } else {
                        1 + (x >> 12) % (1 << (x >> 8 & 15))
                    }
                })
                .collect();
            if freq.iter().filter(|&&f| f > 0).count() < 2 {
                continue;
            }
            let log = 6 + round % 4;
            let c = normalize(&freq, log);
            assert_eq!(c.iter().map(|&v| v.unsigned_abs() as u32).sum::<u32>(), 1 << log);
            assert!(freq.iter().zip(&c).all(|(&f, &v)| (f > 0) == (v != 0)));
            let bytes = write_counts(&c, log);
            assert_eq!(read_counts(&bytes, 255, 9).unwrap(), (c, log, bytes.len()));
        }
    }

    /// Every state must be decodable: the encoder's transition undoes the decoder's.
    #[test]
    fn symbols_survive_a_round_trip() {
        let counts = [30i16, 1, -1, 20, 0, 10, 2];
        let (e, d) = (Enc::new(&counts, 6), Table::new(&counts, 6));
        let msg: Vec<usize> = (0..1000).map(|i| [0, 3, 5, 0, 1, 2, 6, 0, 3][i * 7 % 9]).collect();
        let mut w = BitWriter::default();
        let mut st = e.start(*msg.last().unwrap());
        for &s in msg.iter().rev().skip(1) {
            e.put(&mut w, &mut st, s);
        }
        e.flush(&mut w, st);
        w.put(1, 1);
        let bytes = w.finish();
        let mut r = Back::new(&bytes).unwrap();
        let mut s = r.read(6) as usize;
        for (i, &m) in msg.iter().enumerate() {
            assert_eq!(d.cells[s].sym as usize, m);
            if i + 1 < msg.len() {
                s = d.cells[s].base as usize + r.read(d.cells[s].bits as u32) as usize;
            }
        }
        assert_eq!(r.left(), 0);
    }
}
