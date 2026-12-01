//! Zstandard frames covering every block, literals and sequence-table type.

use crate::bits::{random_lengths, Bits};
use crate::{copy, Case, Rng};

const LL_EXTRA: [u8; 36] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];
const ML_EXTRA: [u8; 53] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2,
    3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];
const LL_DEF: [i32; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1,
];
const OF_DEF: [i32; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

fn ml_def() -> Vec<i32> {
    let mut v = vec![1i32; 53];
    v[1] = 4;
    v[2] = 3;
    v[3..9].fill(2);
    v[46..].fill(-1);
    v
}

/// Code whose range holds `v`, and the offset within it.
fn code(extra: &[u8], first: usize, v: usize) -> (usize, usize) {
    let mut base = first;
    for (c, &e) in extra.iter().enumerate() {
        if v < base + (1 << e) {
            return (c, v - base);
        }
        base += 1 << e;
    }
    unreachable!("value beyond the last code")
}

/// An FSE table as decoding cells, which is enough to encode with: to emit a
/// symbol and land in state `next`, find the cell of that symbol whose range
/// contains `next`.
#[derive(Clone)]
struct Fse {
    log: usize,
    /// `(symbol, bits, base)`
    cells: Vec<(usize, usize, usize)>,
}

impl Fse {
    fn new(counts: &[i32], log: usize) -> Fse {
        let size = 1usize << log;
        let mut sym = vec![usize::MAX; size];
        let mut high = size;
        for (s, _) in counts.iter().enumerate().filter(|(_, &c)| c == -1) {
            high -= 1;
            sym[high] = s;
        }
        let mut p = 0;
        for (s, &c) in counts.iter().enumerate() {
            for _ in 0..c.max(0) {
                sym[p] = s;
                p = (p + size / 2 + size / 8 + 3) % size;
                while p >= high {
                    p = (p + size / 2 + size / 8 + 3) % size;
                }
            }
        }
        let mut seen: Vec<usize> = counts.iter().map(|c| c.unsigned_abs() as usize).collect();
        let cells = sym
            .iter()
            .map(|&s| {
                let x = seen[s];
                seen[s] += 1;
                let bits = log - x.ilog2() as usize;
                (s, bits, (x << bits) - size)
            })
            .collect();
        Fse { log, cells }
    }
    fn rle(s: usize) -> Fse {
        Fse {
            log: 0,
            cells: vec![(s, 0, 0)],
        }
    }
    fn any(&self, rng: &mut Rng, s: usize) -> usize {
        let v: Vec<usize> = (0..self.cells.len()).filter(|&i| self.cells[i].0 == s).collect();
        v[rng.below(v.len())]
    }
    /// The state that yields `s` and moves to `next`, with the bits that do it.
    fn back(&self, s: usize, next: usize) -> (usize, u64, usize) {
        for (i, &(sym, bits, base)) in self.cells.iter().enumerate() {
            if sym == s && (base..base + (1 << bits)).contains(&next) {
                return (i, (next - base) as u64, bits);
            }
        }
        unreachable!("FSE ranges of a symbol cover every state")
    }
}

/// Random counts that include every symbol of `need`.
fn random_counts(rng: &mut Rng, need: &[usize], max_sym: usize, max_log: usize) -> (Vec<i32>, usize) {
    let mut syms = need.to_vec();
    for _ in 0..rng.below(6) {
        syms.push(rng.below(max_sym + 1));
    }
    syms.sort();
    syms.dedup();
    if syms.len() < 2 {
        let other = if syms[0] == 0 { 1 } else { 0 };
        syms.push(other);
        syms.sort();
    }
    let min_log = (syms.len().ilog2() as usize + 1).max(5);
    let log = rng.range(min_log, max_log);
    let mut counts = vec![0i32; syms[syms.len() - 1] + 1];
    let mut left = (1i32 << log) - syms.len() as i32;
    for &s in &syms {
        let low = rng.chance(3);
        let extra = if low || left <= 0 {
            0
        } else {
            rng.below(left as usize + 1) as i32
        };
        counts[s] = if low { -1 } else { 1 + extra };
        left -= extra;
    }
    if left > 0 {
        let s = syms[rng.below(syms.len())];
        counts[s] = counts[s].abs() + left;
    }
    (counts, log)
}

fn describe(counts: &[i32], log: usize) -> Vec<u8> {
    let mut b = Bits::default();
    b.put(log as u64 - 5, 4);
    let mut left = 1i64 << log;
    let mut i = 0;
    while left > 0 {
        let c = counts[i];
        i += 1;
        let top = (left + 1) as u64;
        let bits = top.ilog2() as usize + 1;
        let spare = (1u64 << bits) - 1 - top;
        let v = (c + 1) as u64;
        // Small values are one bit shorter; large ones are shifted past them.
        if v < spare {
            b.put(v, bits - 1);
        } else if v < 1 << (bits - 1) {
            b.put(v, bits);
        } else {
            b.put(v + spare, bits);
        }
        left -= c.unsigned_abs() as i64;
        if c == 0 {
            let mut z = counts[i..].iter().take_while(|&&x| x == 0).count();
            i += z;
            while z >= 3 {
                b.put(3, 2);
                z -= 3;
            }
            b.put(z as u64, 2);
        }
    }
    b.bytes()
}

#[derive(Clone)]
struct Huf {
    /// `(code, bits)` by symbol.
    codes: Vec<(u64, usize)>,
    symbols: Vec<u8>,
    desc: Vec<u8>,
}

/// A random tree over a few symbols, described directly with four-bit weights.
fn random_huf(rng: &mut Rng) -> Huf {
    let n = rng.range(2, 100);
    let lens = random_lengths(rng, n, 11);
    let mut slots = [0u8; 128];
    for l in lens {
        loop {
            let s = rng.below(128);
            if slots[s] == 0 {
                slots[s] = l;
                break;
            }
        }
    }
    let end = slots.iter().rposition(|&l| l > 0).unwrap() + 1;
    let max = *slots.iter().max().unwrap();
    let weight: Vec<u8> = slots[..end]
        .iter()
        .map(|&l| if l == 0 { 0 } else { max + 1 - l })
        .collect();
    let mut codes = vec![(0, 0); 256];
    let mut at = 0u64;
    for w in 1..=max {
        for s in (0..end).filter(|&s| weight[s] == w) {
            codes[s] = (at >> (w - 1), (max + 1 - w) as usize);
            at += 1 << (w - 1);
        }
    }
    let shown = &weight[..end - 1];
    let mut desc = vec![127 + shown.len() as u8];
    desc.extend(shown.chunks(2).map(|c| c[0] << 4 | c.get(1).copied().unwrap_or(0)));
    let symbols = (0..end).filter(|&s| weight[s] > 0).map(|s| s as u8).collect();
    Huf { codes, symbols, desc }
}

fn huf_stream(h: &Huf, d: &[u8]) -> Vec<u8> {
    let mut b = Bits::default();
    d.iter()
        .rev()
        .for_each(|&x| b.put(h.codes[x as usize].0, h.codes[x as usize].1));
    b.put(1, 1);
    b.bytes()
}

struct Frame {
    window: usize,
    block_max: usize,
    reps: [usize; 3],
    huf: Option<Huf>,
    fse: [Option<Fse>; 3],
}

fn literals(rng: &mut Rng, f: &mut Frame, n: usize) -> (Vec<u8>, Vec<u8>) {
    let mut s = Vec::new();
    let mut kind = rng.below(4);
    if n == 0 || (kind == 3 && f.huf.is_none()) {
        kind = 0;
    }
    if kind < 2 {
        // Any size format that fits is legal, not only the shortest.
        let fmts: Vec<usize> = [(0, 31), (1, 4095), (3, (1 << 20) - 1)]
            .iter()
            .filter(|x| n <= x.1)
            .map(|x| x.0)
            .collect();
        let fmt = fmts[rng.below(fmts.len())];
        let v = (kind | fmt << 2) as u32;
        match fmt {
            // Bit three of the one-byte form already belongs to the size.
            0 => s.push((v | (n as u32) << 3) as u8),
            1 => s.extend_from_slice(&((v | (n as u32) << 4) as u16).to_le_bytes()),
            _ => s.extend_from_slice(&(v | (n as u32) << 4).to_le_bytes()[..3]),
        }
        let d = if kind == 0 {
            rng.bytes(n, 36)
        } else {
            vec![rng.below(256) as u8; n]
        };
        s.extend_from_slice(if kind == 0 { &d } else { &d[..1] });
        return (s, d);
    }
    let fresh = if kind == 2 { Some(random_huf(rng)) } else { None };
    let h = fresh.as_ref().or(f.huf.as_ref()).unwrap();
    let d: Vec<u8> = (0..n).map(|_| h.symbols[rng.below(h.symbols.len())]).collect();
    let four = n >= 6 && rng.chance(2) || n > 1000;
    let mut body = if kind == 2 { h.desc.clone() } else { vec![] };
    if four {
        let parts: Vec<Vec<u8>> = d.chunks(n.div_ceil(4)).map(|c| huf_stream(h, c)).collect();
        if parts.len() < 4 || n < 6 || parts[..3].iter().any(|p| p.len() > 65535) {
            return literals(rng, f, n);
        }
        parts[..3]
            .iter()
            .for_each(|p| body.extend_from_slice(&(p.len() as u16).to_le_bytes()));
        parts.iter().for_each(|p| body.extend_from_slice(p));
    } else {
        body.extend(huf_stream(h, &d));
    }
    let need = n.max(body.len());
    let fmts: Vec<(usize, usize, usize)> = [(1, 10, 3), (2, 14, 4), (3, 18, 5)]
        .into_iter()
        .filter(|&(_, b, _)| need < 1 << b)
        .collect();
    if fmts.is_empty() || (!four && need >= 1024) {
        return literals(rng, f, n);
    }
    let (fmt, bits, head) = if four { fmts[rng.below(fmts.len())] } else { (0, 10, 3) };
    let v = (kind | fmt << 2) as u64 | (n as u64) << 4 | (body.len() as u64) << (4 + bits);
    s.extend_from_slice(&v.to_le_bytes()[..head]);
    s.extend(body);
    if let Some(h) = fresh {
        f.huf = Some(h);
    }
    (s, d)
}

/// `(run, offset value, length, offset)`
type Seq = (usize, usize, usize, usize);

/// Random sequences; lengths obey the block limit and offsets the window.
fn sequences(rng: &mut Rng, f: &mut Frame, have: usize, lits: usize) -> Vec<Seq> {
    let mut v = Vec::new();
    let (mut pos, mut lits, mut room) = (have, lits, f.block_max - lits);
    let want = [1, 2, rng.below(40), rng.skewed(1, 300)][rng.below(4)];
    for _ in 0..want {
        let run = if rng.chance(3) { 0 } else { rng.skewed(0, 60).min(lits) };
        let run = if rng.chance(20) { lits } else { run };
        let len = if rng.chance(15) {
            rng.skewed(3, 70_000)
        } else {
            rng.skewed(3, 40)
        };
        if len > room {
            break;
        }
        let here = pos + run;
        let reach = here.min(f.window);
        let shift = if run == 0 { 1 } else { 0 };
        let rep = |k: usize| {
            if k + shift == 3 {
                f.reps[0].wrapping_sub(1)
            } else {
                f.reps[k + shift]
            }
        };
        let legal: Vec<usize> = (0..3).filter(|&k| (1..=reach).contains(&rep(k))).collect();
        let (value, off) = if !legal.is_empty() && rng.chance(2) {
            let k = legal[rng.below(legal.len())];
            (k + 1, rep(k))
        } else if reach > 0 {
            let off = if rng.chance(4) { reach } else { rng.skewed(1, reach) };
            (off + 3, off)
        } else {
            break;
        };
        let slot = if value > 3 { 3 } else { value - 1 + shift };
        f.reps = match slot {
            0 => f.reps,
            1 => [off, f.reps[0], f.reps[2]],
            _ => [off, f.reps[0], f.reps[1]],
        };
        lits -= run;
        room -= len;
        pos = here + len;
        v.push((run, value, len, off));
    }
    v
}

fn table(rng: &mut Rng, prev: &mut Option<Fse>, codes: &[usize], which: usize) -> (u8, Vec<u8>) {
    let covers = |t: &Fse| codes.iter().all(|&c| t.cells.iter().any(|x| x.0 == c));
    let (def, log, max_log, max_sym) = match which {
        0 => (LL_DEF.to_vec(), 6, 9, 35),
        1 => (OF_DEF.to_vec(), 5, 8, 31),
        _ => (ml_def(), 6, 9, 52),
    };
    loop {
        match rng.below(4) {
            0 => {
                let t = Fse::new(&def, log);
                if covers(&t) {
                    *prev = Some(t);
                    return (0, vec![]);
                }
            }
            1 if codes.iter().all(|&c| c == codes[0]) => {
                *prev = Some(Fse::rle(codes[0]));
                return (1, vec![codes[0] as u8]);
            }
            2 => {
                let mut need = codes.to_vec();
                need.sort();
                need.dedup();
                let (c, l) = random_counts(rng, &need, max_sym, max_log);
                *prev = Some(Fse::new(&c, l));
                return (2, describe(&c, l));
            }
            3 if prev.as_ref().is_some_and(covers) => return (3, vec![]),
            _ => {}
        }
    }
}

fn compressed(rng: &mut Rng, f: &mut Frame, out: &mut Vec<u8>, frame_start: usize) -> Vec<u8> {
    let n = [0, rng.below(20), rng.skewed(0, 3000)][rng.below(3)].min(f.block_max);
    let (mut s, lits) = literals(rng, f, n);
    let seqs = sequences(rng, f, out.len() - frame_start, n);
    match seqs.len() {
        0 => {
            s.push(0);
            out.extend(lits);
            return s;
        }
        k if k < 128 && !rng.chance(8) => s.push(k as u8),
        // The two-byte form may hold small numbers too.
        k => s.extend_from_slice(&[128 + (k >> 8) as u8, k as u8]),
    }
    let ll: Vec<(usize, usize)> = seqs.iter().map(|q| code(&LL_EXTRA, 0, q.0)).collect();
    let ml: Vec<(usize, usize)> = seqs.iter().map(|q| code(&ML_EXTRA, 3, q.2)).collect();
    let of: Vec<(usize, usize)> = seqs
        .iter()
        .map(|q| (q.1.ilog2() as usize, q.1 - (1 << q.1.ilog2())))
        .collect();
    let only = |v: &[(usize, usize)]| v.iter().map(|x| x.0).collect::<Vec<_>>();
    let (m0, d0) = table(rng, &mut f.fse[0], &only(&ll), 0);
    let (m1, d1) = table(rng, &mut f.fse[1], &only(&of), 1);
    let (m2, d2) = table(rng, &mut f.fse[2], &only(&ml), 2);
    s.push(m0 << 6 | m1 << 4 | m2 << 2);
    [d0, d1, d2].into_iter().for_each(|d| s.extend(d));
    let [Some(tl), Some(to), Some(tm)] = &f.fse else {
        unreachable!()
    };
    let mut b = Bits::default();
    let k = seqs.len() - 1;
    let mut st = (tl.any(rng, ll[k].0), to.any(rng, of[k].0), tm.any(rng, ml[k].0));
    for i in (0..seqs.len()).rev() {
        if i < k {
            // Decoders update LL, then ML, then offset, so write the reverse.
            let (ns, v, n) = to.back(of[i].0, st.1);
            b.put(v, n);
            st.1 = ns;
            let (ns, v, n) = tm.back(ml[i].0, st.2);
            b.put(v, n);
            st.2 = ns;
            let (ns, v, n) = tl.back(ll[i].0, st.0);
            b.put(v, n);
            st.0 = ns;
        }
        b.put(ll[i].1 as u64, LL_EXTRA[ll[i].0] as usize);
        b.put(ml[i].1 as u64, ML_EXTRA[ml[i].0] as usize);
        b.put(of[i].1 as u64, of[i].0);
    }
    b.put(st.2 as u64, tm.log);
    b.put(st.1 as u64, to.log);
    b.put(st.0 as u64, tl.log);
    b.put(1, 1);
    s.extend(b.bytes());
    let mut at = 0;
    for (run, _, len, off) in seqs {
        out.extend_from_slice(&lits[at..at + run]);
        at += run;
        copy(out, off, len);
    }
    out.extend_from_slice(&lits[at..]);
    s
}

fn frame(rng: &mut Rng, out: &mut Vec<u8>) -> Vec<u8> {
    let start = out.len();
    let single = rng.chance(3);
    let exp = rng.below(8);
    let mantissa = rng.below(8);
    // A single-segment frame's window is its content size, known only at the
    // end, so cap it at something large and write the true size afterwards.
    let window = if single {
        1 << 22
    } else {
        (1usize << (10 + exp)) / 8 * (8 + mantissa)
    };
    let mut f = Frame {
        window,
        block_max: if single { 1 << 17 } else { window.min(1 << 17) },
        reps: [1, 4, 8],
        huf: None,
        fse: [None, None, None],
    };
    let mut body = Vec::new();
    let blocks = rng.range(1, 7);
    let mut sizes = Vec::new();
    for i in 0..blocks {
        let before = out.len();
        let (kind, size, b) = match rng.below(6) {
            0 => {
                let n = [0, 1, rng.skewed(1, f.block_max)][rng.below(3)];
                let d = rng.bytes(n, 36);
                out.extend_from_slice(&d);
                (0, n, d)
            }
            1 => {
                let n = [0, 1, f.block_max, rng.skewed(1, f.block_max)][rng.below(4)];
                let v = rng.below(256) as u8;
                out.resize(out.len() + n, v);
                (1, n, vec![v])
            }
            _ => {
                let saved = (f.reps, f.huf.clone(), f.fse.clone());
                let b = compressed(rng, &mut f, out, start);
                if b.len() < f.block_max {
                    (2, b.len(), b)
                } else {
                    // Too big to be legal: store the same bytes instead.
                    (f.reps, f.huf, f.fse) = saved;
                    let raw = out[before..].to_vec();
                    (0, raw.len(), raw)
                }
            }
        };
        sizes.push((out.len() - before).max(if kind == 1 { 0 } else { size }));
        let h = (i + 1 == blocks) as u32 | kind << 1 | (size as u32) << 3;
        body.extend_from_slice(&h.to_le_bytes()[..3]);
        body.extend(b);
    }
    let n = out.len() - start;
    // With a small content size, single-segment block limits shrink too.
    if single && sizes.iter().any(|&s| s > n) {
        return frame_windowed(body, n);
    }
    let mut s = 0xFD2FB528u32.to_le_bytes().to_vec();
    let forms: Vec<usize> = [
        (0, !single || n < 256),
        (1, (256..65792).contains(&n)),
        (2, true),
        (3, true),
    ]
    .iter()
    .filter(|x| x.1)
    .map(|x| x.0)
    .collect();
    let form = forms[rng.below(forms.len())];
    s.push((form << 6) as u8 | (single as u8) << 5);
    if !single {
        s.push((exp << 3 | mantissa) as u8);
    }
    match form {
        0 if single => s.push(n as u8),
        0 => {}
        1 => s.extend_from_slice(&((n - 256) as u16).to_le_bytes()),
        2 => s.extend_from_slice(&(n as u32).to_le_bytes()),
        _ => s.extend_from_slice(&(n as u64).to_le_bytes()),
    }
    s.extend(body);
    s
}

/// The same blocks under a window descriptor of 4 MiB.
fn frame_windowed(body: Vec<u8>, n: usize) -> Vec<u8> {
    let mut s = 0xFD2FB528u32.to_le_bytes().to_vec();
    s.extend_from_slice(&[0x80, 12 << 3]);
    s.extend_from_slice(&(n as u32).to_le_bytes());
    s.extend(body);
    s
}

fn invalid(v: &mut Vec<Case>) {
    let head = [0x28u8, 0xB5, 0x2F, 0xFD, 0, 0x58];
    let mut bad = |name: &str, block: &[u8]| {
        let mut s = head.to_vec();
        s.extend_from_slice(block);
        v.push(Case {
            name: format!("zstd-bad-{name}"),
            format: "zstd",
            stream: s,
            want: None,
        });
    };
    let block = |kind: u32, body: &[u8]| {
        let mut b = (1 | kind << 1 | (body.len() as u32) << 3).to_le_bytes()[..3].to_vec();
        b.extend_from_slice(body);
        b
    };
    bad("reserved-block", &block(3, b"x"));
    bad("treeless-first", &block(2, &[0x03 | 4 << 4, 0, 0, 0]));
    bad("repeat-table-first", &block(2, &[0x08, b'a', 1, 0xFC, 1]));
    bad("reserved-mode-bits", &block(2, &[0x08, b'a', 1, 0x01, 1]));
    // One literal, then a predefined-table match with offset far past the start.
    bad("sequence-bits-missing", &block(2, &[0x08, b'a', 1, 0, 1]));
    bad("no-sequence-count", &block(2, &[0x08, b'a']));
    bad("literal-overrun", &block(2, &[0x10, b'a']));
    let mut s = head.to_vec();
    s[4] |= 8;
    s.extend(block(0, b"a"));
    v.push(Case {
        name: "zstd-bad-reserved-bit".into(),
        format: "zstd",
        stream: s,
        want: None,
    });
}

pub fn cases(rng: &mut Rng, v: &mut Vec<Case>) {
    for i in 0..24 {
        let mut want = Vec::new();
        let mut stream = Vec::new();
        for _ in 0..rng.range(1, 3) {
            if rng.chance(4) {
                stream.extend_from_slice(&(0x184D2A50u32 + rng.below(16) as u32).to_le_bytes());
                let n = rng.below(50);
                stream.extend_from_slice(&(n as u32).to_le_bytes());
                stream.extend(rng.bytes(n, 36));
            }
            stream.extend(frame(rng, &mut want));
        }
        v.push(Case {
            name: format!("zstd-{i}"),
            format: "zstd",
            stream,
            want: Some(want),
        });
    }
    invalid(v);
}
