//! LZMA2 encoder with an optimal parser over the model's live prices.

use super::lzma::*;
use crate::matcher::{match_len, Match, Tree};

const PRICE_SHIFT: u32 = 4;
const INF: u32 = 1 << 30;
const SEGMENT: usize = 2048;
const CHUNK_OUT: usize = (1 << 21) - 4096;
/// Leaves headroom below 64 KiB for the symbols of one parse segment's tail.
const CHUNK_IN: usize = (1 << 16) - 64;

/// Price of coding a bit with probability `p / 2048`, in 1/16 bit units.
fn price_table() -> [u32; 128] {
    let mut t = [0u32; 128];
    for (i, x) in t.iter_mut().enumerate() {
        let p = (i as f64 * 16.0 + 8.0) / 2048.0;
        *x = (-p.log2() * 16.0).round() as u32;
    }
    t
}

struct RangeEnc {
    low: u64,
    range: u32,
    cache: u8,
    pending: u64,
    out: Vec<u8>,
}
impl RangeEnc {
    fn new() -> Self {
        RangeEnc {
            low: 0,
            range: u32::MAX,
            cache: 0,
            pending: 1,
            out: Vec::new(),
        }
    }
    fn shift(&mut self) {
        if self.low < 0xFF00_0000 || self.low > 0xFFFF_FFFF {
            let carry = (self.low >> 32) as u8;
            let mut b = self.cache;
            while self.pending > 0 {
                self.out.push(b.wrapping_add(carry));
                b = 0xFF;
                self.pending -= 1;
            }
            self.cache = (self.low >> 24) as u8;
        }
        self.pending += 1;
        self.low = (self.low & 0x00FF_FFFF) << 8;
    }
    #[inline]
    fn bit(&mut self, p: &mut u16, b: usize) {
        let bound = (self.range >> 11) * *p as u32;
        if b == 0 {
            self.range = bound;
            *p += (2048 - *p) >> 5;
        } else {
            self.low += bound as u64;
            self.range -= bound;
            *p -= *p >> 5;
        }
        while self.range < TOP {
            self.range <<= 8;
            self.shift();
        }
    }
    fn direct(&mut self, v: u32, n: u32) {
        for i in (0..n).rev() {
            self.range >>= 1;
            if v >> i & 1 == 1 {
                self.low += self.range as u64;
            }
            while self.range < TOP {
                self.range <<= 8;
                self.shift();
            }
        }
    }
    fn tree(&mut self, p: &mut [u16], bits: u32, v: usize) {
        let mut m = 1;
        for i in (0..bits).rev() {
            let b = v >> i & 1;
            self.bit(&mut p[m], b);
            m = m << 1 | b;
        }
    }
    fn tree_rev(&mut self, p: &mut [u16], bits: u32, v: usize) {
        let mut m = 1;
        for i in 0..bits {
            let b = v >> i & 1;
            self.bit(&mut p[m], b);
            m = m << 1 | b;
        }
    }
    fn length(&mut self, m: &mut LenModel, ps: usize, len: usize) {
        let l = len - MATCH_MIN;
        if l < 8 {
            self.bit(&mut m.choice[0], 0);
            self.tree(&mut m.low[ps], 3, l);
        } else if l < 16 {
            self.bit(&mut m.choice[0], 1);
            self.bit(&mut m.choice[1], 0);
            self.tree(&mut m.mid[ps], 3, l - 8);
        } else {
            self.bit(&mut m.choice[0], 1);
            self.bit(&mut m.choice[1], 1);
            self.tree(&mut m.high, 8, l - 16);
        }
    }
    fn size(&self) -> usize {
        self.out.len() + self.pending as usize
    }
    fn finish(mut self) -> Vec<u8> {
        for _ in 0..5 {
            self.shift();
        }
        self.out
    }
}

fn slot_of(d: u32) -> u32 {
    if d < 4 {
        return d;
    }
    let k = d.ilog2();
    2 * k + (d >> (k - 1) & 1)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Lit,
    Short,
    Rep(u8),
    New(u32),
}

#[derive(Clone, Copy)]
struct Node {
    price: u32,
    len: u32,
    kind: Kind,
    state: u8,
    reps: [u32; 4],
}

/// Snapshot of prices for lengths and distances, refreshed periodically.
struct Prices {
    bit: [u32; 128],
    len: Vec<[u32; 16]>,
    rep_len: Vec<[u32; 16]>,
    slot: [[u32; 64]; 4],
    near: [[u32; 128]; 4],
    align: [u32; 16],
}

impl Prices {
    fn new() -> Self {
        Prices {
            bit: price_table(),
            len: vec![[0; 16]; MATCH_MAX + 1],
            rep_len: vec![[0; 16]; MATCH_MAX + 1],
            slot: [[0; 64]; 4],
            near: [[0; 128]; 4],
            align: [0; 16],
        }
    }
    #[inline]
    fn of(&self, p: u16, b: usize) -> u32 {
        let q = if b == 0 { p } else { 2048 - p };
        self.bit[(q >> PRICE_SHIFT) as usize]
    }
    fn tree(&self, p: &[u16], bits: u32, v: usize) -> u32 {
        let (mut m, mut c) = (1, 0);
        for i in (0..bits).rev() {
            let b = v >> i & 1;
            c += self.of(p[m], b);
            m = m << 1 | b;
        }
        c
    }
    fn tree_rev(&self, p: &[u16], bits: u32, v: usize) -> u32 {
        let (mut m, mut c) = (1, 0);
        for i in 0..bits {
            let b = v >> i & 1;
            c += self.of(p[m], b);
            m = m << 1 | b;
        }
        c
    }
    fn lengths(&self, m: &LenModel, states: usize) -> Vec<[u32; 16]> {
        let mut t = vec![[0u32; 16]; MATCH_MAX + 1];
        let high: Vec<u32> = (0..256).map(|l| self.tree(&m.high, 8, l)).collect();
        for ps in 0..states {
            for (l, row) in t[MATCH_MIN..].iter_mut().enumerate() {
                row[ps] = if l < 8 {
                    self.of(m.choice[0], 0) + self.tree(&m.low[ps], 3, l)
                } else if l < 16 {
                    self.of(m.choice[0], 1) + self.of(m.choice[1], 0) + self.tree(&m.mid[ps], 3, l - 8)
                } else {
                    self.of(m.choice[0], 1) + self.of(m.choice[1], 1) + high[l - 16]
                };
            }
        }
        t
    }
    fn refresh(&mut self, m: &Model) {
        self.len = self.lengths(&m.len, 1 << m.pb);
        self.rep_len = self.lengths(&m.rep_len, 1 << m.pb);
        for c in 0..4 {
            for s in 0..64 {
                let direct = if s >= 14 { ((s as u32 >> 1) - 5) * 16 } else { 0 };
                self.slot[c][s] = self.tree(&m.slot[c], 6, s) + direct;
            }
            for d in 0..128u32 {
                let s = slot_of(d);
                let mut p = self.slot[c][s as usize];
                if s >= 4 {
                    let k = (s >> 1) - 1;
                    let base = (2 | s & 1) << k;
                    p += self.tree_rev(&m.special[(base - s) as usize..], k, (d - base) as usize);
                }
                self.near[c][d as usize] = p;
            }
        }
        for a in 0..16 {
            self.align[a] = self.tree_rev(&m.align, 4, a);
        }
    }
    #[inline]
    fn dist(&self, d: u32, len: usize) -> u32 {
        let c = (len - MATCH_MIN).min(3);
        if d < 128 {
            self.near[c][d as usize]
        } else {
            self.slot[c][slot_of(d) as usize] + self.align[(d & 15) as usize]
        }
    }
    fn literal(&self, probs: &[u16; 0x300], state: usize, byte: u8, matched: u8) -> u32 {
        let (mut sym, mut c) = (1usize, 0);
        let mut offs = if state >= 7 { 0x100 } else { 0 };
        let mut mb = matched as usize;
        for i in (0..8).rev() {
            let b = byte as usize >> i & 1;
            mb <<= 1;
            let mbit = mb & offs;
            c += self.of(probs[offs + mbit + sym], b);
            sym = sym << 1 | b;
            offs &= if b == 1 { mbit } else { !mbit };
        }
        c
    }
    fn rep_choice(&self, m: &Model, s: usize, ps: usize, r: usize) -> u32 {
        match r {
            0 => self.of(m.is_rep0[s], 0) + self.of(m.is_rep0_long[s][ps], 1),
            1 => self.of(m.is_rep0[s], 1) + self.of(m.is_rep1[s], 0),
            _ => self.of(m.is_rep0[s], 1) + self.of(m.is_rep1[s], 1) + self.of(m.is_rep2[s], usize::from(r == 3)),
        }
    }
}

/// Effort settings for a level.
#[derive(Clone, Copy)]
pub(super) struct Effort {
    pub depth: usize,
    pub nice: usize,
}

struct Encoder<'a> {
    data: &'a [u8],
    tree: Tree<'a>,
    model: Model,
    prices: Prices,
    effort: Effort,
    nodes: Vec<Node>,
    found: Vec<Match>,
    /// Next position the tree has not seen.
    indexed: usize,
    stale: u32,
}

impl Encoder<'_> {
    fn scan(&mut self, p: usize) {
        // After a reset the plan restarts behind positions already indexed.
        self.found.clear();
        while self.indexed <= p {
            self.tree.matches(self.indexed, MATCH_MAX, &mut self.found);
            self.indexed += 1;
        }
    }

    fn relax(&mut self, at: usize, node: Node) {
        if at >= self.nodes.len() {
            let blank = Node {
                price: INF,
                len: 0,
                kind: Kind::Lit,
                state: 0,
                reps: [0; 4],
            };
            self.nodes.resize(at + 1, blank);
        }
        if node.price < self.nodes[at].price {
            self.nodes[at] = node;
        }
    }

    /// Chooses the next run of symbols, as `(kind, length)` in order.
    ///
    /// Every node keeps the cheapest way to reach it together with the coder
    /// state and recent distances that path leaves behind.
    fn plan(&mut self, p: usize) -> Vec<(Kind, u32)> {
        if self.stale == 0 {
            self.prices.refresh(&self.model);
            self.stale = 16;
        }
        self.stale -= 1;
        self.nodes.clear();
        self.nodes.push(Node {
            price: 0,
            len: 0,
            kind: Kind::Lit,
            state: self.model.state as u8,
            reps: self.model.reps,
        });
        let total = self.data.len() - p;
        let mut i = 0;
        let end = loop {
            if i >= total || (i > 0 && i + 1 == self.nodes.len()) || i >= SEGMENT {
                break i;
            }
            let here = self.nodes[i];
            let pos = p + i;
            self.scan(pos);
            let found = std::mem::take(&mut self.found);
            let avail = (total - i).min(MATCH_MAX);
            let (s, ps) = (here.state as usize, self.model.pos_state(pos as u64));
            let m = &self.model;
            let pr = &self.prices;
            let byte = self.data[pos];
            let d0 = here.reps[0] as usize + 1;
            let rep_byte = if d0 <= pos { self.data[pos - d0] } else { 0 };
            let prev = if pos > 0 { self.data[pos - 1] } else { 0 };
            let as_match = here.price + pr.of(m.is_match[s][ps], 1);
            let as_rep = as_match + pr.of(m.is_rep[s], 1);

            let probs = &m.lit[m.lit_ctx(pos as u64, prev)];
            let lit = here.price + pr.of(m.is_match[s][ps], 0) + pr.literal(probs, s, byte, rep_byte);
            let short = as_rep + pr.of(m.is_rep0[s], 0) + pr.of(m.is_rep0_long[s][ps], 0);
            let rep_base: [u32; 4] = std::array::from_fn(|r| as_rep + pr.rep_choice(m, s, ps, r));
            let new_base = as_match + pr.of(m.is_rep[s], 0);

            self.relax(
                i + 1,
                Node {
                    price: lit,
                    len: 1,
                    kind: Kind::Lit,
                    state: next_lit(s) as u8,
                    reps: here.reps,
                },
            );
            if d0 <= pos && rep_byte == byte {
                let state = next_short(s) as u8;
                self.relax(
                    i + 1,
                    Node {
                        price: short,
                        len: 1,
                        kind: Kind::Short,
                        state,
                        reps: here.reps,
                    },
                );
            }
            let mut best_rep = 1;
            for r in 0..4 {
                let d = here.reps[r] as usize + 1;
                if d > pos || here.reps[..r].contains(&here.reps[r]) {
                    continue;
                }
                let l = match_len(self.data, pos - d, pos, avail);
                if l < MATCH_MIN {
                    continue;
                }
                best_rep = best_rep.max(l);
                let mut reps = here.reps;
                reps[..=r].rotate_right(1);
                let state = next_rep(s) as u8;
                let shortest = if l >= self.effort.nice { l } else { MATCH_MIN };
                for len in shortest..=l {
                    let price = rep_base[r] + self.prices.rep_len[len][ps];
                    self.relax(
                        i + len,
                        Node {
                            price,
                            len: len as u32,
                            kind: Kind::Rep(r as u8),
                            state,
                            reps,
                        },
                    );
                }
                if l >= self.effort.nice {
                    break;
                }
            }
            let mut longest = best_rep;
            if best_rep < self.effort.nice {
                let mut len = MATCH_MIN.max(if best_rep > 1 { best_rep + 1 } else { 0 });
                for mt in &found {
                    let top = (mt.len as usize).min(avail);
                    if top >= self.effort.nice {
                        len = len.max(top);
                    }
                    let d = mt.dist - 1;
                    let reps = [d, here.reps[0], here.reps[1], here.reps[2]];
                    let state = next_match(s) as u8;
                    while len <= top {
                        let price = new_base + self.prices.len[len][ps] + self.prices.dist(d, len);
                        self.relax(
                            i + len,
                            Node {
                                price,
                                len: len as u32,
                                kind: Kind::New(d),
                                state,
                                reps,
                            },
                        );
                        len += 1;
                    }
                    longest = longest.max(top);
                }
            }
            self.found = found;
            if longest >= self.effort.nice {
                // Long enough: take it and stop looking.
                break i + longest;
            }
            i += 1;
        };
        let mut out = Vec::new();
        let mut at = end;
        while at > 0 {
            let n = self.nodes[at];
            out.push((n.kind, n.len));
            at -= n.len as usize;
        }
        out.reverse();
        out
    }

    fn emit(&mut self, rc: &mut RangeEnc, p: usize, kind: Kind, len: usize) {
        let m = &mut self.model;
        let (s, ps) = (m.state, m.pos_state(p as u64));
        if kind == Kind::Lit {
            rc.bit(&mut m.is_match[s][ps], 0);
            let prev = if p > 0 { self.data[p - 1] } else { 0 };
            let ctx = m.lit_ctx(p as u64, prev);
            let mut offs = if s >= 7 { 0x100 } else { 0 };
            let mut mb = if s >= 7 {
                self.data[p - m.reps[0] as usize - 1] as usize
            } else {
                0
            };
            let probs = &mut m.lit[ctx];
            let mut sym = 1usize;
            for i in (0..8).rev() {
                let b = self.data[p] as usize >> i & 1;
                mb <<= 1;
                let mbit = mb & offs;
                rc.bit(&mut probs[offs + mbit + sym], b);
                sym = sym << 1 | b;
                offs &= if b == 1 { mbit } else { !mbit };
            }
            m.state = next_lit(s);
            return;
        }
        rc.bit(&mut m.is_match[s][ps], 1);
        match kind {
            Kind::Lit => unreachable!(),
            Kind::New(d) => {
                rc.bit(&mut m.is_rep[s], 0);
                rc.length(&mut m.len, ps, len);
                let slot = slot_of(d);
                rc.tree(&mut m.slot[(len - MATCH_MIN).min(3)], 6, slot as usize);
                if slot >= 4 {
                    let k = (slot >> 1) - 1;
                    let base = (2 | slot & 1) << k;
                    if slot < 14 {
                        rc.tree_rev(&mut m.special[(base - slot) as usize..], k, (d - base) as usize);
                    } else {
                        rc.direct((d - base) >> 4, k - 4);
                        rc.tree_rev(&mut m.align, 4, (d & 15) as usize);
                    }
                }
                m.reps.rotate_right(1);
                m.reps[0] = d;
                m.state = next_match(s);
            }
            Kind::Short | Kind::Rep(0) => {
                rc.bit(&mut m.is_rep[s], 1);
                rc.bit(&mut m.is_rep0[s], 0);
                let long = kind != Kind::Short;
                rc.bit(&mut m.is_rep0_long[s][ps], long as usize);
                if long {
                    rc.length(&mut m.rep_len, ps, len);
                    m.state = next_rep(s);
                } else {
                    m.state = next_short(s);
                }
            }
            Kind::Rep(r) => {
                rc.bit(&mut m.is_rep[s], 1);
                rc.bit(&mut m.is_rep0[s], 1);
                rc.bit(&mut m.is_rep1[s], usize::from(r > 1));
                if r > 1 {
                    rc.bit(&mut m.is_rep2[s], usize::from(r == 3));
                }
                rc.length(&mut m.rep_len, ps, len);
                m.reps[..=r as usize].rotate_right(1);
                m.state = next_rep(s);
            }
        }
    }
}

/// Encodes `data` as a complete LZMA2 stream, end marker included.
pub(super) fn encode(data: &[u8], dict: usize, effort: Effort) -> Vec<u8> {
    let (lc, lp, pb) = (3, 0, 2);
    let props = ((pb * 5 + lp) * 9 + lc) as u8;
    let mut e = Encoder {
        data,
        tree: Tree::new(data, dict, effort.depth, effort.nice),
        model: Model::new(lc, lp, pb),
        prices: Prices::new(),
        effort,
        nodes: Vec::new(),
        found: Vec::new(),
        indexed: 0,
        stale: 0,
    };
    let mut out = Vec::new();
    let mut p = 0;
    // What the next chunk must reset: 3 dictionary, 2 properties, 1 state, 0 none.
    let mut reset = 3u8;
    let mut queue: std::collections::VecDeque<(Kind, u32)> = Default::default();
    let mut parsed = 0;
    while p < data.len() {
        if reset > 0 {
            e.model = Model::new(lc, lp, pb);
            e.stale = 0;
            // A plan made under the old state may use distances the reset forgot.
            queue.clear();
            parsed = p;
        }
        let start = p;
        let mut rc = RangeEnc::new();
        loop {
            if queue.is_empty() {
                if parsed >= data.len() {
                    break;
                }
                let plan = e.plan(p);
                parsed = p + plan.iter().map(|s| s.1 as usize).sum::<usize>();
                queue.extend(plan);
            }
            if rc.size() >= CHUNK_IN || p - start >= CHUNK_OUT {
                break;
            }
            let (kind, len) = queue.pop_front().unwrap();
            e.emit(&mut rc, p, kind, len as usize);
            p += len as usize;
        }
        let body = rc.finish();
        let n = p - start;
        if body.len() < n && body.len() <= 1 << 16 {
            out.push(0x80 | reset << 5 | ((n - 1) >> 16) as u8);
            out.extend_from_slice(&((n - 1) as u16).to_be_bytes());
            out.extend_from_slice(&((body.len() - 1) as u16).to_be_bytes());
            if reset >= 2 {
                out.push(props);
            }
            out.extend(body);
            reset = 0;
        } else {
            for part in data[start..p].chunks(1 << 16) {
                out.push(if reset == 3 { 1 } else { 2 });
                out.extend_from_slice(&((part.len() - 1) as u16).to_be_bytes());
                out.extend_from_slice(part);
                reset = 2;
            }
        }
    }
    out.push(0);
    out
}
