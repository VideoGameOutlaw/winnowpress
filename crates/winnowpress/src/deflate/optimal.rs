//! Optimal parsing with block splitting, in the manner of Zopfli.
//!
//! The cost of a symbol depends on the Huffman code, which depends on the parse.
//! The encoder breaks the cycle by iterating: parse with some cost model, count
//! the symbols, derive new costs from their entropy, parse again, and keep the
//! best result. Blocks are split first on a lazy parse, then again on the
//! optimal one, wherever two separate codes cost less than a shared one.

use super::encode::{block_bits, dist_code, len_code, parse_lazy, put_block, Hist, Sym};
use super::{DIST, LEN, MAX_MATCH, WINDOW};
use crate::io::BitWriter;
use crate::matcher::{Match, Tree};

const MAX_BLOCKS: usize = 24;

/// All match candidates of a chunk, found once and reused by every iteration.
struct Candidates {
    start: Vec<u32>,
    list: Vec<Match>,
}

impl Candidates {
    fn find(data: &[u8], from: usize) -> Self {
        let mut tree = Tree::new(data, WINDOW, 256, MAX_MATCH);
        let mut out = Vec::new();
        for p in 0..from {
            tree.matches(p, MAX_MATCH, &mut out);
        }
        let mut c = Candidates {
            start: Vec::with_capacity(data.len() - from + 1),
            list: Vec::new(),
        };
        for p in from..data.len() {
            c.start.push(c.list.len() as u32);
            tree.matches(p, MAX_MATCH, &mut out);
            c.list.extend_from_slice(&out);
        }
        c.start.push(c.list.len() as u32);
        c
    }
    fn at(&self, i: usize) -> &[Match] {
        &self.list[self.start[i] as usize..self.start[i + 1] as usize]
    }
}

struct Costs {
    lit: [f32; 256],
    /// Symbol plus extra bits, indexed by match length.
    len: [f32; 259],
    dist: [f32; 30],
}

impl Costs {
    /// Fractional entropy costs rather than whole Huffman bits: they change
    /// smoothly between iterations.
    fn from_hist(lit: &[f32; 288], dist: &[f32; 30]) -> Self {
        let cost = |f: f32, total: f32| {
            if f <= 0.0 {
                total.max(2.0).log2()
            } else {
                (total / f).log2()
            }
        };
        let lt: f32 = lit.iter().sum();
        let dt: f32 = dist.iter().sum();
        let mut c = Costs {
            lit: [0.0; 256],
            len: [0.0; 259],
            dist: [0.0; 30],
        };
        for (b, o) in c.lit.iter_mut().enumerate() {
            *o = cost(lit[b], lt);
        }
        for l in 3..=MAX_MATCH {
            let k = len_code(l);
            c.len[l] = cost(lit[257 + k], lt) + LEN[k].1 as f32;
        }
        for (d, o) in c.dist.iter_mut().enumerate() {
            *o = cost(dist[d], dt) + DIST[d].1 as f32;
        }
        c
    }
}

/// Cheapest parse of `data[a..b]` under `costs`, by forward dynamic programming.
fn shortest(data: &[u8], from: usize, a: usize, b: usize, cand: &Candidates, costs: &Costs) -> Vec<Sym> {
    let n = b - a;
    let mut best = vec![f32::INFINITY; n + 1];
    let mut step = vec![Sym { len: 0, dist: 0 }; n + 1];
    best[0] = 0.0;
    for i in 0..n {
        let here = best[i];
        let byte = data[a + i];
        let c = here + costs.lit[byte as usize];
        if c < best[i + 1] {
            best[i + 1] = c;
            step[i + 1] = Sym::lit(byte);
        }
        let mut len = 3;
        for m in cand.at(a + i - from) {
            let base = here + costs.dist[dist_code(m.dist as usize)];
            let top = (m.len as usize).min(n - i);
            while len <= top {
                let c = base + costs.len[len];
                if c < best[i + len] {
                    best[i + len] = c;
                    step[i + len] = Sym {
                        len: len as u16,
                        dist: m.dist as u16,
                    };
                }
                len += 1;
            }
        }
    }
    let mut out = Vec::new();
    let mut i = n;
    while i > 0 {
        out.push(step[i]);
        i -= step[i].span();
    }
    out.reverse();
    out
}

fn iterate(data: &[u8], from: usize, a: usize, b: usize, cand: &Candidates, rounds: usize, seed: &[Sym]) -> Vec<Sym> {
    let mut best = seed.to_vec();
    let mut best_bits = block_bits(seed, b - a);
    let as_f = |h: &Hist| (h.lit.map(|x| x as f32), h.dist.map(|x| x as f32));
    let mut stats = as_f(&Hist::of(seed));
    let mut last_bits = 0;
    // Deterministic perturbation, used when the iteration reaches a fixed point.
    let mut rng = 0x2545_F491u32;
    for _ in 0..rounds {
        let syms = shortest(data, from, a, b, cand, &Costs::from_hist(&stats.0, &stats.1));
        let bits = block_bits(&syms, b - a);
        let fresh = as_f(&Hist::of(&syms));
        if bits < best_bits {
            best_bits = bits;
            best = syms;
        }
        if bits == last_bits {
            let mut jitter = |v: &mut f32| {
                rng ^= rng << 13;
                rng ^= rng >> 17;
                rng ^= rng << 5;
                if rng.is_multiple_of(3) {
                    *v *= 0.5 + (rng >> 16) as f32 / 65536.0;
                }
            };
            stats.0.iter_mut().for_each(&mut jitter);
            stats.1.iter_mut().for_each(&mut jitter);
        } else {
            // Averaging damps oscillation between two parses.
            for (s, f) in stats.0.iter_mut().zip(fresh.0) {
                *s = *s * 0.5 + f;
            }
            for (s, f) in stats.1.iter_mut().zip(fresh.1) {
                *s = *s * 0.5 + f;
            }
        }
        last_bits = bits;
    }
    best
}

/// Prefix sums of spans so any symbol range knows its byte length.
fn byte_offsets(syms: &[Sym]) -> Vec<usize> {
    let mut v = Vec::with_capacity(syms.len() + 1);
    v.push(0);
    for s in syms {
        v.push(v.last().unwrap() + s.span());
    }
    v
}

/// Symbol indices where splitting into separate blocks pays off.
fn split(syms: &[Sym]) -> Vec<usize> {
    let off = byte_offsets(syms);
    let cost = |a: usize, b: usize| block_bits(&syms[a..b], off[b] - off[a]);
    let mut cuts = vec![0, syms.len()];
    let mut i = 0;
    while i + 1 < cuts.len() && cuts.len() <= MAX_BLOCKS {
        let (a, b) = (cuts[i], cuts[i + 1]);
        if b - a < 20 {
            i += 1;
            continue;
        }
        // The cost curve over split points is rough, so narrow in on the best of
        // nine probes instead of bisecting.
        let (mut lo, mut hi) = (a + 1, b - 1);
        let (mut best_at, mut best) = (a, u64::MAX);
        loop {
            let points: Vec<usize> = if hi - lo < 9 {
                (lo..=hi).collect()
            } else {
                (1..=9).map(|k| lo + (hi - lo) * k / 10).collect()
            };
            let mut improved = None;
            for (k, &p) in points.iter().enumerate() {
                let c = cost(a, p) + cost(p, b);
                if c < best {
                    best = c;
                    best_at = p;
                    improved = Some(k);
                }
            }
            let Some(k) = improved else { break };
            if hi - lo < 9 {
                break;
            }
            let (nlo, nhi) = (
                if k == 0 { lo } else { points[k - 1] },
                if k == 8 { hi } else { points[k + 1] },
            );
            (lo, hi) = (nlo, nhi);
        }
        if best < cost(a, b) {
            cuts.insert(i + 1, best_at);
        } else {
            i += 1;
        }
    }
    cuts
}

pub(super) fn encode(data: &[u8], from: usize, rounds: usize, last: bool, w: &mut BitWriter) {
    let first = parse_lazy(data, from, 8);
    if first.is_empty() {
        put_block(w, &[], &[], last);
        return;
    }
    let cand = Candidates::find(data, from);
    let mut syms = first;
    // Round one splits the lazy parse; round two splits the optimal parse.
    for pass in 0..2 {
        let cuts = split(&syms);
        let off = byte_offsets(&syms);
        let mut next = Vec::with_capacity(syms.len());
        let mut blocks = Vec::new();
        for c in cuts.windows(2) {
            let (a, b) = (from + off[c[0]], from + off[c[1]]);
            let n = if pass == 0 { rounds.div_ceil(2) } else { rounds };
            let s = iterate(data, from, a, b, &cand, n, &syms[c[0]..c[1]]);
            blocks.push((next.len(), next.len() + s.len(), a, b));
            next.extend(s);
        }
        syms = next;
        if pass == 1 {
            let n = blocks.len();
            for (i, (s0, s1, a, b)) in blocks.into_iter().enumerate() {
                put_block(w, &syms[s0..s1], &data[a..b], last && i + 1 == n);
            }
        }
    }
}
