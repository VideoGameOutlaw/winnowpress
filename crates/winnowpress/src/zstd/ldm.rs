//! Long-distance matching: a sparse, content-defined index over the whole input.
//!
//! A gear rolling hash marks about one position in 128. Because marks depend
//! only on nearby content, repeated regions get the same marks wherever they
//! are, so a small table finds matches across windows no chain could cover.

use super::parse::Long;
use crate::matcher::match_len;

const MIN: usize = 64;
const MARK_BITS: u32 = 7;
const BUCKET: usize = 4;

fn gear() -> [u64; 256] {
    let mut t = [0u64; 256];
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for v in t.iter_mut() {
        // splitmix64
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = x;
        z = (z ^ z >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        *v = z ^ z >> 31;
    }
    t
}

/// Non-overlapping long matches in position order.
pub(super) fn find(data: &[u8], window: usize) -> Vec<Long> {
    let gear = gear();
    let bits = (data.len() >> (MARK_BITS - 1)).max(256).ilog2().min(20);
    let mut table = vec![[(0u32, 0u32); BUCKET]; 1 << bits];
    let mut cursor = vec![0u8; 1 << bits];
    let mut out: Vec<Long> = Vec::new();
    let mut h = 0u64;
    let mut free = 0;
    for (i, &b) in data.iter().enumerate() {
        // The top bits of the hash cover the last 64 bytes.
        h = (h << 1).wrapping_add(gear[b as usize]);
        if i + 1 < MIN || h >> (64 - MARK_BITS) != 0 {
            continue;
        }
        let p = i + 1 - MIN;
        let mixed = h.wrapping_mul(0x9E37_79B1_85EB_CA87);
        let slot = (mixed >> (64 - bits)) as usize;
        let tag = mixed as u32;
        if p >= free {
            let mut best: Option<Long> = None;
            for &(q, t) in &table[slot] {
                let q = q as usize;
                if t != tag || q == 0 {
                    continue;
                }
                let c = q - 1;
                if p - c > window {
                    continue;
                }
                let fwd = match_len(data, c, p, data.len() - p);
                if fwd < MIN {
                    continue;
                }
                let room = (p - free).min(c);
                let back = (1..=room).take_while(|&k| data[c - k] == data[p - k]).count();
                let len = fwd + back;
                if best.is_none_or(|b| len > b.len) {
                    best = Some(Long {
                        at: p - back,
                        len,
                        off: p - c,
                    });
                }
            }
            if let Some(m) = best {
                free = m.at + m.len;
                out.push(m);
            }
        }
        let k = cursor[slot] as usize % BUCKET;
        table[slot][k] = (p as u32 + 1, tag);
        cursor[slot] = cursor[slot].wrapping_add(1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_distant_repeat_at_a_shifted_offset() {
        let mut x = 3u64;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|_| {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    (x >> 33) as u8
                })
                .collect()
        };
        let a = noise(20_000);
        let mut d = a.clone();
        d.extend(noise(100_003));
        let at = d.len();
        d.extend_from_slice(&a[5000..15_000]);
        d.extend(noise(1000));
        let m = find(&d, 1 << 27);
        assert_eq!(m.len(), 1);
        assert_eq!((m[0].at, m[0].off), (at, at - 5000));
        assert_eq!(m[0].len, 10_000);
    }
}
