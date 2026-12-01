use crate::bits::{canonical, random_lengths, Bits};
use crate::{copy, Case, Rng};

const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
];

fn len_base(c: usize) -> usize {
    if c == 28 {
        return 258;
    }
    3 + LEN_EXTRA[..c].iter().map(|&e| 1usize << e).sum::<usize>()
}
fn dist_base(c: usize) -> usize {
    1 + DIST_EXTRA[..c].iter().map(|&e| 1usize << e).sum::<usize>()
}

struct Codes {
    lit: Vec<u8>,
    dist: Vec<u8>,
}

/// Random symbols under the given codes, only using symbols that have one.
fn body(rng: &mut Rng, b: &mut Bits, c: &Codes, out: &mut Vec<u8>, n: usize) {
    let (lc, dc) = (canonical(&c.lit), canonical(&c.dist));
    let lits: Vec<usize> = (0..256).filter(|&s| c.lit[s] > 0).collect();
    let lens: Vec<usize> = (257..c.lit.len().min(286)).filter(|&s| c.lit[s] > 0).collect();
    let dists: Vec<usize> = (0..c.dist.len().min(30)).filter(|&s| c.dist[s] > 0).collect();
    for _ in 0..n {
        let ok: Vec<usize> = dists.iter().copied().filter(|&d| dist_base(d) <= out.len()).collect();
        if !ok.is_empty() && !lens.is_empty() && rng.chance(2) {
            let s = lens[rng.below(lens.len())];
            let k = s - 257;
            // Code 284 with all extra bits set also means 258.
            let e = if rng.chance(3) {
                (1 << LEN_EXTRA[k]) - 1
            } else {
                rng.below(1 << LEN_EXTRA[k])
            };
            let d = if rng.chance(3) {
                *ok.last().unwrap()
            } else {
                ok[rng.below(ok.len())]
            };
            let room = (out.len() - dist_base(d)).min((1 << DIST_EXTRA[d]) - 1);
            // The farthest reachable byte is a favourite place for mistakes.
            let x = if rng.chance(3) { room } else { rng.below(room + 1) };
            b.code(lc[s], c.lit[s] as usize);
            b.put(e as u64, LEN_EXTRA[k] as usize);
            b.code(dc[d], c.dist[d] as usize);
            b.put(x as u64, DIST_EXTRA[d] as usize);
            copy(out, dist_base(d) + x, len_base(k) + e);
        } else if !lits.is_empty() {
            let s = lits[rng.below(lits.len())];
            b.code(lc[s], c.lit[s] as usize);
            out.push(s as u8);
        }
    }
    b.code(lc[256], c.lit[256] as usize);
}

fn fixed() -> Codes {
    let lit = (0..288).map(|i| [8, 9, 7, 8][usize::from(i > 143) + usize::from(i > 255) + usize::from(i > 279)]);
    Codes {
        lit: lit.collect(),
        dist: vec![5; 30],
    }
}

fn scatter(rng: &mut Rng, size: usize, must: &[usize], count: usize, max: u8) -> Vec<u8> {
    let mut syms: Vec<usize> = must.to_vec();
    while syms.len() < count {
        let s = rng.below(size);
        if !syms.contains(&s) {
            syms.push(s);
        }
    }
    let lens = random_lengths(rng, syms.len(), max);
    let mut v = vec![0; size];
    for (s, l) in syms.iter().zip(lens) {
        v[*s] = l;
    }
    v
}

/// Writes the header of a dynamic block, coding lengths with random repeats.
fn dynamic_header(rng: &mut Rng, b: &mut Bits, c: &Codes) {
    let all: Vec<u8> = c.lit.iter().chain(&c.dist).copied().collect();
    let mut ops: Vec<(u8, u64, usize)> = Vec::new();
    let mut i = 0;
    while i < all.len() {
        let run = all[i..].iter().take_while(|&&x| x == all[i]).count();
        // A repeat may cross from the literal lengths into the distance lengths.
        if all[i] == 0 && run >= 11 && !rng.chance(8) {
            let n = run.min(138);
            ops.push((18, n as u64 - 11, 7));
            i += n;
        } else if all[i] == 0 && run >= 3 && rng.chance(2) {
            let n = run.min(10);
            ops.push((17, n as u64 - 3, 3));
            i += n;
        } else if i > 0 && all[i] == all[i - 1] && run >= 3 && rng.chance(2) {
            let n = run.min(6);
            ops.push((16, n as u64 - 3, 2));
            i += n;
        } else {
            ops.push((all[i], 0, 0));
            i += 1;
        }
    }
    let mut used: Vec<usize> = ops.iter().map(|o| o.0 as usize).collect();
    used.sort();
    used.dedup();
    let extra = used.len().max(2) + rng.below(20 - used.len().max(2));
    let cl = scatter(rng, 19, &used, extra.min(19), 7);
    let order = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let need = order.iter().rposition(|&s| cl[s] > 0).unwrap() + 1;
    let ncl = rng.range(need.max(4), 19);
    b.put(c.lit.len() as u64 - 257, 5);
    b.put(c.dist.len() as u64 - 1, 5);
    b.put(ncl as u64 - 4, 4);
    order[..ncl].iter().for_each(|&s| b.put(cl[s] as u64, 3));
    let codes = canonical(&cl);
    for (s, v, n) in ops {
        b.code(codes[s as usize], cl[s as usize] as usize);
        b.put(v, n);
    }
}

fn stream(rng: &mut Rng, blocks: usize) -> (Vec<u8>, Vec<u8>) {
    let (mut b, mut out) = (Bits::default(), Vec::new());
    for k in 0..blocks {
        b.put((k + 1 == blocks) as u64, 1);
        match rng.below(4) {
            0 => {
                b.put(0, 2);
                let n = [0, 1, rng.below(300), rng.skewed(0, 65535)][rng.below(4)];
                let d = rng.bytes(n, 30);
                b.align();
                b.put(n as u64, 16);
                b.put(!(n as u16) as u64, 16);
                b.raw(&d);
                out.extend(d);
            }
            1 => {
                b.put(1, 2);
                let n = rng.below(200);
                body(rng, &mut b, &fixed(), &mut out, n);
            }
            _ => {
                b.put(2, 2);
                let count = rng.skewed(2, 280);
                let hlit = rng.range(257, 286);
                let mut lit = scatter(rng, hlit, &[256], count.min(hlit), 15);
                let dist = match rng.below(4) {
                    // No distance codes at all: literals only.
                    0 => vec![0; rng.range(1, 30)],
                    // A single one-bit code, the one incomplete code allowed.
                    1 => {
                        let mut v = vec![0; rng.range(1, 30)];
                        let i = rng.below(v.len());
                        v[i] = 1;
                        v
                    }
                    _ => {
                        let n = rng.range(2, 30);
                        let k = rng.range(2, n);
                        scatter(rng, n, &[], k, 15)
                    }
                };
                // Only end-of-block: a single one-bit literal code.
                if rng.chance(10) {
                    lit = vec![0; 257];
                    lit[256] = 1;
                }
                let c = Codes { lit, dist };
                dynamic_header(rng, &mut b, &c);
                let n = rng.below(300);
                body(rng, &mut b, &c, &mut out, n);
            }
        }
    }
    (b.bytes(), out)
}

fn invalid(v: &mut Vec<Case>) {
    let mut bad = |name: &str, f: &dyn Fn(&mut Bits)| {
        let mut b = Bits::default();
        b.put(1, 1);
        f(&mut b);
        b.align();
        v.push(Case {
            name: format!("deflate-bad-{name}"),
            format: "deflate",
            stream: b.bytes(),
            want: None,
        });
    };
    bad("reserved-type", &|b| b.put(3, 2));
    bad("stored-length", &|b| {
        b.put(0, 2);
        b.align();
        b.put(5, 16);
        b.put(5, 16);
        b.raw(b"hello");
    });
    bad("distance-before-start", &|b| {
        b.put(1, 2);
        b.code(0x30 + 65, 8);
        b.code(1, 7);
        b.code(1, 5);
        b.code(0, 7);
    });
    bad("length-286", &|b| {
        b.put(1, 2);
        b.code(0x30 + 65, 8);
        b.code(0xC0 + 6, 8);
        b.code(0, 5);
        b.code(0, 7);
    });
    bad("distance-30", &|b| {
        b.put(1, 2);
        (0..40).for_each(|_| b.code(0x30 + 65, 8));
        b.code(1, 7);
        b.code(30, 5);
        b.code(0, 7);
    });
    bad("hlit-287", &|b| {
        b.put(2, 2);
        b.put(30, 5);
        b.put(0, 14);
    });
    bad("no-end-of-block", &|b| {
        b.put(2, 2);
        b.put(0, 10);
        b.put(15 - 1, 4); // eighteen code length codes
        let order = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1];
        order
            .iter()
            .for_each(|&s| b.put(if s == 1 || s == 18 { 1 } else { 0 }, 3));
        // Symbols 0 and 1 get one bit; everything else zero, 256 included.
        b.code(0, 1);
        b.code(0, 1);
        (0..2).for_each(|_| {
            b.code(1, 1);
            b.put(116, 7);
        });
        b.code(1, 1);
        b.put(0, 7);
    });
    bad("oversubscribed-lengths", &|b| {
        b.put(2, 2);
        b.put(0, 14);
        (0..4).for_each(|_| b.put(1, 3));
    });
}

pub fn cases(rng: &mut Rng, v: &mut Vec<Case>) {
    for i in 0..12 {
        let blocks = rng.range(1, 6);
        let (stream, want) = stream(rng, blocks);
        v.push(Case {
            name: format!("deflate-{i}"),
            format: "deflate",
            stream,
            want: Some(want),
        });
    }
    invalid(v);
}
