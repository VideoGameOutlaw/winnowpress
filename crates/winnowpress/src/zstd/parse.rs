//! Turning a block into sequences: greedy, lazy and optimal parsers.

use super::{code_of, push_rep, rep_code, LL, ML};
use crate::matcher::{match_len, Chain, Match, Tree};

/// `run` literals, then a match of `len` bytes from `off` back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Seq {
    pub run: u32,
    pub len: u32,
    pub off: u32,
}

/// A long-distance match found ahead of time, in job coordinates.
#[derive(Clone, Copy, Debug)]
pub(super) struct Long {
    pub at: usize,
    pub len: usize,
    pub off: usize,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Strategy {
    pub window_log: u32,
    pub depth: usize,
    /// Positions to look ahead for something better; ignored when optimal.
    pub lazy: usize,
    pub nice: usize,
    pub optimal: bool,
    /// Pricing passes per block when optimal.
    pub passes: usize,
}

pub(super) fn strategy(level: u32) -> Strategy {
    let s = |window_log, depth, lazy, nice, optimal, passes| Strategy {
        window_log,
        depth,
        lazy,
        nice,
        optimal,
        passes,
    };
    match level {
        0 | 1 => s(19, 1, 0, 32, false, 0),
        2 => s(20, 2, 0, 32, false, 0),
        3 => s(21, 4, 0, 64, false, 0),
        4 => s(21, 4, 1, 64, false, 0),
        5 => s(21, 8, 1, 64, false, 0),
        6 => s(21, 16, 1, 128, false, 0),
        7 => s(21, 16, 2, 128, false, 0),
        8 => s(21, 32, 2, 256, false, 0),
        9 => s(22, 64, 2, 256, false, 0),
        10..=12 => s(22, 128, 2, 512, false, 0),
        13..=15 => s(22, 32, 0, 128, true, 1),
        16..=17 => s(22, 64, 0, 256, true, 2),
        18 => s(23, 128, 0, 384, true, 2),
        _ => s(23, 512, 0, 512, true, 3),
    }
}

enum Finder<'a> {
    Chain(Chain<'a>),
    Tree(Tree<'a>),
}

pub(super) struct Parser<'a> {
    data: &'a [u8],
    strat: Strategy,
    finder: Finder<'a>,
    window: usize,
    long: &'a [Long],
    /// Next position the finder has not indexed.
    indexed: usize,
    stats: Stats,
}

/// Symbol statistics of one parse, the source of the optimal parser's prices.
#[derive(Clone)]
struct Stats {
    lit: [f32; 256],
    ll: [f32; 36],
    ml: [f32; 53],
    of: [f32; 32],
}

impl Stats {
    fn guess() -> Stats {
        let mut s = Stats {
            lit: [1.0; 256],
            ll: [1.0; 36],
            ml: [1.0; 53],
            of: [1.0; 32],
        };
        for (i, x) in s.ll.iter_mut().enumerate() {
            *x = 40.0 / (1.0 + i as f32);
        }
        for (i, x) in s.ml.iter_mut().enumerate() {
            *x = 40.0 / (1.0 + i as f32 * 0.5);
        }
        s
    }
    fn of(data: &[u8], seqs: &[Seq], mut reps: [u32; 3]) -> Stats {
        let mut s = Stats {
            lit: [0.2; 256],
            ll: [0.2; 36],
            ml: [0.2; 53],
            of: [0.2; 32],
        };
        let mut p = 0;
        for q in seqs {
            for &b in &data[p..p + q.run as usize] {
                s.lit[b as usize] += 1.0;
            }
            p += (q.run + q.len) as usize;
            let v = rep_code(&reps, q.run, q.off).unwrap_or(q.off + 3);
            push_rep(&mut reps, q.run, v, q.off);
            s.ll[code_of(&LL, q.run)] += 1.0;
            s.ml[code_of(&ML, q.len)] += 1.0;
            s.of[v.ilog2() as usize] += 1.0;
        }
        for &b in &data[p..] {
            s.lit[b as usize] += 1.0;
        }
        s
    }
    fn blend(&mut self, o: &Stats, keep: f32) {
        let mix = |a: &mut [f32], b: &[f32]| a.iter_mut().zip(b).for_each(|(x, y)| *x = *x * keep + y);
        mix(&mut self.lit, &o.lit);
        mix(&mut self.ll, &o.ll);
        mix(&mut self.ml, &o.ml);
        mix(&mut self.of, &o.of);
    }
}

struct Prices {
    lit: [f32; 256],
    /// By run length, for runs short enough to matter per step.
    ll: Vec<f32>,
    ml: Vec<f32>,
    of: [f32; 32],
}

const LEN_TABLE: usize = 1100;

impl Prices {
    fn new(s: &Stats) -> Prices {
        fn cost(f: &[f32]) -> Vec<f32> {
            let total: f32 = f.iter().sum();
            f.iter().map(|&x| (total / x).log2()).collect()
        }
        let mut p = Prices {
            lit: [0.0; 256],
            ll: vec![],
            ml: vec![],
            of: [0.0; 32],
        };
        // Huffman cannot spend less than one bit on a literal.
        p.lit
            .iter_mut()
            .zip(cost(&s.lit))
            .for_each(|(a, b)| *a = b.clamp(1.0, 11.0));
        p.of.iter_mut()
            .zip(cost(&s.of))
            .enumerate()
            .for_each(|(i, (a, b))| *a = b + i as f32);
        let (ll, ml) = (cost(&s.ll), cost(&s.ml));
        let price = |t: &[(u32, u8)], c: &[f32], v: u32| {
            let k = code_of(t, v);
            c[k] + t[k].1 as f32
        };
        p.ll = (0..LEN_TABLE as u32).map(|v| price(&LL, &ll, v)).collect();
        p.ml = (0..LEN_TABLE as u32).map(|v| price(&ML, &ml, v.max(3))).collect();
        p
    }
    fn run(&self, n: u32) -> f32 {
        self.ll[(n as usize).min(LEN_TABLE - 1)]
    }
    fn len(&self, n: usize) -> f32 {
        self.ml[n.min(LEN_TABLE - 1)]
    }
}

#[derive(Clone, Copy)]
struct Node {
    price: f32,
    /// Literals since the last match on the best path here.
    run: u32,
    /// Length of the match that ends here, zero for a literal.
    len: u32,
    off: u32,
    reps: [u32; 3],
}

impl<'a> Parser<'a> {
    /// `data[..start]` is history the blocks may refer to.
    pub fn new(data: &'a [u8], start: usize, strat: Strategy, window: usize, long: &'a [Long]) -> Self {
        let finder = if strat.optimal {
            Finder::Tree(Tree::new(data, window, strat.depth, strat.nice))
        } else {
            Finder::Chain(Chain::new(data, 4, window))
        };
        let mut p = Parser {
            data,
            strat,
            finder,
            window,
            long,
            indexed: 0,
            stats: Stats::guess(),
        };
        p.index_to(start);
        p
    }

    fn index_to(&mut self, end: usize) {
        let mut sink = Vec::new();
        while self.indexed < end {
            let p = self.indexed;
            match &mut self.finder {
                Finder::Chain(c) => c.insert(p),
                Finder::Tree(t) => t.matches(p, usize::MAX, &mut sink),
            }
            self.indexed += 1;
        }
    }

    fn long_at(&self, p: usize) -> Option<Match> {
        let i = self.long.partition_point(|l| l.at + l.len <= p);
        let l = self.long.get(i)?;
        (l.at <= p).then(|| Match {
            len: (l.at + l.len - p) as u32,
            dist: l.off as u32,
        })
    }

    /// Parses `data[a..b]`; `reps` is the offset history on entry.
    pub fn block(&mut self, a: usize, b: usize, reps: [u32; 3]) -> Vec<Seq> {
        if !self.strat.optimal {
            return self.lazy(a, b, reps);
        }
        // Candidates are found once; pricing passes reuse them.
        let mut start = Vec::with_capacity(b - a + 1);
        let mut list: Vec<Match> = Vec::new();
        let mut found = Vec::new();
        for p in a..b {
            start.push(list.len() as u32);
            let Finder::Tree(t) = &mut self.finder else {
                unreachable!()
            };
            // The tree must always compare to the same depth, or its order
            // breaks; matches are cut at the block end afterwards.
            t.matches(p, usize::MAX, &mut found);
            self.indexed = p + 1;
            let room = (b - p) as u32;
            for m in &found {
                list.push(Match {
                    len: m.len.min(room),
                    dist: m.dist,
                });
                if m.len >= room {
                    break;
                }
            }
            if let Some(m) = self.long_at(p) {
                let m = Match {
                    len: m.len.min(room),
                    dist: m.dist,
                };
                if m.len > found.last().map_or(3, |x| x.len.min(room)) {
                    list.push(m);
                }
            }
        }
        start.push(list.len() as u32);
        let mut seqs = Vec::new();
        for pass in 0..self.strat.passes {
            seqs = self.shortest(a, b, reps, &start, &list, &Prices::new(&self.stats));
            let fresh = Stats::of(&self.data[a..b], &seqs, reps);
            // The last pass leaves a blend behind for the next block.
            self.stats
                .blend(&fresh, if pass + 1 < self.strat.passes { 0.1 } else { 0.25 });
        }
        seqs
    }

    fn shortest(&self, a: usize, b: usize, reps: [u32; 3], start: &[u32], list: &[Match], pr: &Prices) -> Vec<Seq> {
        let n = b - a;
        let blank = Node {
            price: f32::INFINITY,
            run: 0,
            len: 0,
            off: 0,
            reps,
        };
        let mut nodes = vec![blank; n + 1];
        nodes[0].price = pr.run(0);
        let mut i = 0;
        while i < n {
            let here = nodes[i];
            let p = a + i;
            let byte = self.data[p];
            let step = here.price + pr.lit[byte as usize] + pr.run(here.run + 1) - pr.run(here.run);
            if step < nodes[i + 1].price {
                nodes[i + 1] = Node {
                    price: step,
                    run: here.run + 1,
                    len: 0,
                    off: 0,
                    reps: here.reps,
                };
            }
            let max = n - i;
            let base = here.price + pr.run(0);
            let mut longest = 0;
            let mut take: Option<(usize, Node)> = None;
            let mut offer = |nodes: &mut [Node], lo: usize, hi: usize, off: u32, value: u32| {
                let mut r = here.reps;
                push_rep(&mut r, here.run, value, off);
                let c = base + pr.of[value.ilog2() as usize];
                let lo = if hi >= self.strat.nice { hi } else { lo };
                for len in lo..=hi {
                    let price = c + pr.len(len);
                    let node = Node {
                        price,
                        run: 0,
                        len: len as u32,
                        off,
                        reps: r,
                    };
                    if price < nodes[i + len].price {
                        nodes[i + len] = node;
                    }
                    if len == hi && hi >= self.strat.nice && take.as_ref().is_none_or(|t| hi > t.0) {
                        take = Some((hi, node));
                    }
                }
            };
            let shifted = if here.run > 0 {
                here.reps
            } else {
                [here.reps[1], here.reps[2], here.reps[0].saturating_sub(1)]
            };
            for (k, &r) in shifted.iter().enumerate() {
                let d = r as usize;
                if d == 0 || d > p || d > self.window || shifted[..k].contains(&r) {
                    continue;
                }
                let l = match_len(self.data, p - d, p, max);
                if l >= 3 {
                    offer(&mut nodes, 3, l, r, k as u32 + 1);
                    longest = longest.max(l);
                }
            }
            let mut lo = 3;
            for m in &list[start[i] as usize..start[i + 1] as usize] {
                let hi = m.len as usize;
                if hi > longest || hi < self.strat.nice {
                    let value = rep_code(&here.reps, here.run, m.dist).unwrap_or(m.dist + 3);
                    offer(&mut nodes, lo, hi, m.dist, value);
                }
                lo = hi + 1;
                longest = longest.max(hi);
            }
            if let Some((len, node)) = take {
                // Long enough to commit to; skipping ahead keeps runs linear.
                nodes[i + len] = node;
                i += len;
            } else {
                i += 1;
            }
        }
        let mut seqs = Vec::new();
        let mut i = n;
        while i > 0 {
            let x = nodes[i];
            if x.len == 0 {
                i -= 1;
            } else {
                i -= x.len as usize;
                seqs.push(Seq {
                    run: nodes[i].run,
                    len: x.len,
                    off: x.off,
                });
            }
        }
        seqs.reverse();
        seqs
    }

    /// Match gain in quarter-bytes: four per byte covered, less the offset's bits.
    fn gain(len: usize, value: u32) -> i64 {
        len as i64 * 4 - value.ilog2() as i64
    }

    fn candidate(&mut self, p: usize, b: usize, run: u32, reps: &[u32; 3], floor: usize) -> Option<(Seq, u32, i64)> {
        let max = b - p;
        if max < 4 {
            return None;
        }
        let mut best: Option<(Seq, u32, i64)> = None;
        let mut consider = |len: usize, off: u32, value: u32| {
            let g = Self::gain(len, value);
            if best.as_ref().is_none_or(|b| g > b.2) {
                best = Some((
                    Seq {
                        run,
                        len: len as u32,
                        off,
                    },
                    value,
                    g,
                ));
            }
        };
        let shifted = if run > 0 {
            *reps
        } else {
            [reps[1], reps[2], reps[0].saturating_sub(1)]
        };
        for (k, &r) in shifted.iter().enumerate() {
            let d = r as usize;
            if d != 0 && d <= p && d <= self.window {
                let l = match_len(self.data, p - d, p, max);
                if l >= 3 {
                    consider(l, r, k as u32 + 1);
                    if l >= self.strat.nice {
                        break;
                    }
                }
            }
        }
        self.index_to(p);
        if let Finder::Chain(c) = &self.finder {
            if let Some(m) = c.best(p, floor, max, self.strat.depth) {
                let value = rep_code(reps, run, m.dist).unwrap_or(m.dist + 3);
                consider(m.len as usize, m.dist, value);
            }
        }
        if let Some(m) = self.long_at(p) {
            let len = (m.len as usize).min(max);
            if len >= 4 {
                consider(len, m.dist, rep_code(reps, run, m.dist).unwrap_or(m.dist + 3));
            }
        }
        // Too short to pay for a distant offset.
        best.filter(|&(s, v, _)| v <= 3 || s.len >= 6 || (s.len == 5 && v < 1 << 18) || (s.len == 4 && v < 1 << 14))
    }

    fn lazy(&mut self, a: usize, b: usize, mut reps: [u32; 3]) -> Vec<Seq> {
        let mut seqs = Vec::new();
        let (mut anchor, mut p) = (a, a);
        let mut misses = 0usize;
        while p + 4 <= b {
            let Some(mut best) = self.candidate(p, b, (p - anchor) as u32, &reps, 3) else {
                misses += 1;
                p += 1 + if self.strat.lazy == 0 {
                    misses >> 6
                } else {
                    misses >> 10
                };
                continue;
            };
            misses = 0;
            let mut ahead = 1;
            while ahead <= self.strat.lazy && p + ahead + 4 <= b && (best.0.len as usize) < self.strat.nice {
                let q = p + ahead;
                let next = self.candidate(q, b, (q - anchor) as u32, &reps, best.0.len as usize - 1);
                // Each skipped byte becomes a literal, worth about one byte.
                match next {
                    Some(n) if n.2 > best.2 + 4 * ahead as i64 => {
                        best = n;
                        p = q;
                        ahead = 1;
                    }
                    _ => ahead += 1,
                }
            }
            let (s, v, _) = best;
            push_rep(&mut reps, s.run, v, s.off);
            seqs.push(s);
            p += s.len as usize;
            anchor = p;
            if self.strat.depth <= 2 {
                // Fast levels index only the edges of a match.
                let end = p.min(self.data.len());
                let keep = (end - s.len as usize + 2).min(end);
                self.index_to(keep);
                self.indexed = self.indexed.max(end.saturating_sub(2));
            }
        }
        seqs
    }
}
