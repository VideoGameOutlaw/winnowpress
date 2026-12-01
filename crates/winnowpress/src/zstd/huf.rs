//! Zstandard's Huffman coding of literals: weight descriptions, tables, streams.

use super::fse::{normalize, pick_log, read_counts, write_counts, Back, Enc, Table};
use crate::error::{Error, Result};
use crate::huffman;
use crate::io::BitWriter;

pub(super) const MAX_BITS: u32 = 11;

/// Decoding table indexed by the next `log` bits.
#[derive(Clone, Debug)]
pub(super) struct Decode {
    pub log: u32,
    /// `symbol << 4 | bits`
    cells: Vec<u16>,
    pub lens: Vec<u8>,
}

/// Parses a tree description; returns the table and bytes used.
pub(super) fn read_tree(d: &[u8]) -> Result<(Decode, usize)> {
    let short = || Error::Corrupt("Huffman tree description ends early");
    let head = *d.first().ok_or_else(short)? as usize;
    let (weights, used) = if head >= 128 {
        let n = head - 127;
        let bytes = d.get(1..1 + n.div_ceil(2)).ok_or_else(short)?;
        let w = (0..n)
            .map(|i| {
                if i % 2 == 0 {
                    bytes[i / 2] >> 4
                } else {
                    bytes[i / 2] & 15
                }
            })
            .collect();
        (w, 1 + bytes.len())
    } else {
        (read_weights(d.get(1..1 + head).ok_or_else(short)?)?, 1 + head)
    };
    Ok((Decode::from_weights(weights)?, used))
}

/// Two interleaved FSE states take turns until the bits run out.
fn read_weights(d: &[u8]) -> Result<Vec<u8>> {
    let (counts, log, used) = read_counts(d, 12, 6)?;
    let table = Table::new(&counts, log);
    let mut r = Back::new(&d[used..])?;
    let mut s = [r.read(log) as usize, r.read(log) as usize];
    if r.left() < 0 {
        return Err(Error::Corrupt("Huffman weight stream too short"));
    }
    let mut out = Vec::new();
    let mut turn = 0;
    loop {
        if out.len() >= 255 {
            return Err(Error::Corrupt("too many Huffman weights"));
        }
        let c = table.cells[s[turn]];
        out.push(c.sym);
        s[turn] = c.base as usize + r.read(c.bits as u32) as usize;
        turn ^= 1;
        if r.left() < 0 {
            out.push(table.cells[s[turn]].sym);
            return Ok(out);
        }
    }
}

impl Decode {
    fn from_weights(mut w: Vec<u8>) -> Result<Decode> {
        if w.iter().any(|&x| x > 12) {
            return Err(Error::Corrupt("Huffman weight too large"));
        }
        let sum: u32 = w.iter().filter(|&&x| x > 0).map(|&x| 1u32 << (x - 1)).sum();
        if sum == 0 {
            return Err(Error::Corrupt("Huffman tree has no symbols"));
        }
        // The last weight is whatever completes the next power of two.
        let log = sum.ilog2() + 1;
        let rest = (1u32 << log) - sum;
        if log > MAX_BITS || !rest.is_power_of_two() || w.len() > 255 {
            return Err(Error::Corrupt("Huffman weights do not form a code"));
        }
        w.push(rest.ilog2() as u8 + 1);
        let lens: Vec<u8> = w.iter().map(|&x| if x == 0 { 0 } else { log as u8 + 1 - x }).collect();
        // Lighter symbols (longer codes) fill the table first.
        let mut cells = Vec::with_capacity(1 << log);
        for weight in 1..=log as u8 + 1 {
            for (s, _) in w.iter().enumerate().filter(|(_, &x)| x == weight) {
                let cell = (s as u16) << 4 | lens[s] as u16;
                cells.resize(cells.len() + (1 << (weight - 1)), cell);
            }
        }
        if cells.len() != 1 << log {
            return Err(Error::Corrupt("Huffman weights do not form a code"));
        }
        Ok(Decode { log, cells, lens })
    }

    /// Decodes exactly `n` symbols, which must use the whole stream.
    pub fn stream(&self, d: &[u8], n: usize, out: &mut Vec<u8>) -> Result<()> {
        let mut r = Back::new(d)?;
        for _ in 0..n {
            let c = self.cells[r.peek(self.log) as usize];
            r.skip((c & 15) as u32);
            out.push((c >> 4) as u8);
        }
        if r.left() != 0 {
            return Err(Error::Corrupt("Huffman stream length does not match"));
        }
        Ok(())
    }
}

/// Encoding table: code lengths, code values, and the description bytes.
#[derive(Clone, Debug)]
pub(super) struct Encode {
    pub lens: Vec<u8>,
    codes: Vec<u16>,
    pub desc: Vec<u8>,
}

impl Encode {
    /// `None` when the histogram cannot be described (fewer than two symbols, or
    /// weights that neither representation fits).
    pub fn build(freq: &[u32; 256]) -> Option<Encode> {
        let n = freq.iter().rposition(|&f| f > 0)? + 1;
        if freq.iter().filter(|&&f| f > 0).count() < 2 {
            return None;
        }
        Self::from_lens(huffman::lengths(&freq[..n], MAX_BITS as usize))
    }

    pub fn from_lens(lens: Vec<u8>) -> Option<Encode> {
        let log = *lens.iter().max()?;
        let weights: Vec<u8> = lens.iter().map(|&l| if l == 0 { 0 } else { log + 1 - l }).collect();
        let shown = &weights[..weights.len() - 1];
        let mut desc = None;
        if shown.len() <= 128 {
            let mut d = vec![127 + shown.len() as u8];
            d.extend(shown.chunks(2).map(|c| c[0] << 4 | c.get(1).copied().unwrap_or(0)));
            desc = Some(d);
        }
        if let Some(f) = fse_weights(shown) {
            if desc.as_ref().is_none_or(|d| f.len() + 1 < d.len()) {
                let mut d = vec![f.len() as u8];
                d.extend(f);
                desc = Some(d);
            }
        }
        let mut codes = vec![0u16; lens.len()];
        let mut next = 0u32;
        for weight in 1..=log {
            for s in (0..lens.len()).filter(|&s| weights[s] == weight) {
                codes[s] = (next >> (weight - 1)) as u16;
                next += 1 << (weight - 1);
            }
        }
        Some(Encode {
            lens,
            codes,
            desc: desc?,
        })
    }

    /// Bits to code this histogram, or `None` if a symbol has no code.
    pub fn bits(&self, freq: &[u32; 256]) -> Option<u64> {
        let mut n = 0;
        for (s, &f) in freq.iter().enumerate().filter(|(_, &f)| f > 0) {
            match self.lens.get(s) {
                None | Some(0) => return None,
                Some(&l) => n += f as u64 * l as u64,
            }
        }
        Some(n)
    }

    pub fn stream(&self, d: &[u8]) -> Vec<u8> {
        let mut w = BitWriter::default();
        for &b in d.iter().rev() {
            w.put(self.codes[b as usize] as u64, self.lens[b as usize] as u32);
        }
        w.put(1, 1);
        w.finish()
    }
}

fn fse_weights(w: &[u8]) -> Option<Vec<u8>> {
    if w.len() < 3 {
        return None;
    }
    let mut freq = [0u32; 13];
    for &x in w {
        freq[x as usize] += 1;
    }
    let distinct = freq.iter().filter(|&&f| f > 0).count();
    if distinct < 2 {
        return None;
    }
    let log = pick_log(w.len(), distinct, 6);
    let counts = normalize(&freq, log);
    let e = Enc::new(&counts, log);
    let mut out = write_counts(&counts, log);
    let mut bits = BitWriter::default();
    // Even positions belong to the first state, odd ones to the second.
    let n = w.len();
    let mut s = [0u32; 2];
    s[(n - 1) % 2] = e.start(w[n - 1] as usize);
    s[n % 2] = e.start(w[n - 2] as usize);
    for i in (0..n - 2).rev() {
        e.put(&mut bits, &mut s[i % 2], w[i] as usize);
    }
    e.flush(&mut bits, s[1]);
    e.flush(&mut bits, s[0]);
    bits.put(1, 1);
    out.extend(bits.finish());
    // The decoder stops when it over-reads, which a state that needs no bits
    // would hide; such rare tables fall back to the direct form.
    let ok = out.len() < 128 && read_weights(&out).is_ok_and(|r| r == w);
    ok.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_round_trip_for_many_alphabets() {
        let mut x = 1u32;
        for n in [2usize, 3, 10, 129, 130, 200, 256] {
            let data: Vec<u8> = (0..5000)
                .map(|_| {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    let r = (x >> 16) as usize % n;
                    (r * (r + 1) / n) as u8
                })
                .collect();
            let mut freq = [0u32; 256];
            data.iter().for_each(|&b| freq[b as usize] += 1);
            let e = Encode::build(&freq).unwrap();
            let (d, used) = read_tree(&e.desc).unwrap();
            assert_eq!(used, e.desc.len());
            assert_eq!(d.lens, e.lens);
            let mut out = vec![];
            d.stream(&e.stream(&data), data.len(), &mut out).unwrap();
            assert_eq!(out, data);
        }
    }
}
