//! LZMA2 in an XZ container, with every chunk type, property change, and
//! distance slot an encoder might leave unused.

use crate::{copy, Case, Rng};

struct Model {
    lc: usize,
    lp: usize,
    pb: usize,
    state: usize,
    reps: [usize; 4],
    p: Vec<u16>,
    lit: Vec<u16>,
}

// Offsets into one flat probability array.
const IS_MATCH: usize = 0;
const IS_REP: usize = 192;
const IS_REP0: usize = 204;
const IS_REP1: usize = 216;
const IS_REP2: usize = 228;
const REP0_LONG: usize = 240;
const SLOT: usize = 432;
const SPECIAL: usize = 688;
const ALIGN: usize = 816;
const LEN: usize = 832;
const REP_LEN: usize = LEN + 514;

impl Model {
    fn new(lc: usize, lp: usize, pb: usize) -> Model {
        Model {
            lc,
            lp,
            pb,
            state: 0,
            reps: [1; 4],
            p: vec![1024; REP_LEN + 514],
            lit: vec![1024; 0x300 << (lc + lp)],
        }
    }
}

struct Coder {
    low: u64,
    range: u32,
    out: Vec<u8>,
}
impl Coder {
    fn new() -> Coder {
        Coder {
            low: 0,
            range: u32::MAX,
            out: vec![0],
        }
    }
    fn norm(&mut self) {
        while self.range < 1 << 24 {
            self.shift();
            self.range <<= 8;
        }
    }
    fn shift(&mut self) {
        if self.low >> 32 != 0 {
            for b in self.out.iter_mut().rev() {
                *b = b.wrapping_add(1);
                if *b != 0 {
                    break;
                }
            }
            self.low &= 0xFFFF_FFFF;
        }
        self.out.push((self.low >> 24) as u8);
        self.low = (self.low << 8) & 0xFFFF_FFFF;
    }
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
        self.norm();
    }
    fn tree(&mut self, p: &mut [u16], n: usize, v: usize) {
        let mut m = 1;
        for i in (0..n).rev() {
            let b = v >> i & 1;
            self.bit(&mut p[m], b);
            m = m * 2 + b;
        }
    }
    fn rev(&mut self, p: &mut [u16], n: usize, v: usize) {
        let mut m = 1;
        for i in 0..n {
            let b = v >> i & 1;
            self.bit(&mut p[m], b);
            m = m * 2 + b;
        }
    }
    fn direct(&mut self, n: usize, v: usize) {
        for i in (0..n).rev() {
            self.range >>= 1;
            if v >> i & 1 == 1 {
                self.low += self.range as u64;
            }
            self.norm();
        }
    }
    fn len(&mut self, p: &mut [u16], ps: usize, len: usize) {
        let l = len - 2;
        self.bit(&mut p[0], usize::from(l >= 8));
        if l < 8 {
            return self.tree(&mut p[2 + ps * 8..], 3, l);
        }
        self.bit(&mut p[1], usize::from(l >= 16));
        if l < 16 {
            return self.tree(&mut p[130 + ps * 8..], 3, l - 8);
        }
        self.tree(&mut p[258..], 8, l - 16)
    }
    fn finish(mut self) -> Vec<u8> {
        (0..4).for_each(|_| self.shift());
        self.out
    }
}

fn chunk(rng: &mut Rng, m: &mut Model, out: &mut Vec<u8>, base: usize, target: usize) -> Vec<u8> {
    let mut c = Coder::new();
    let start = out.len();
    while out.len() - start < target {
        let room = target - (out.len() - start);
        let pos = out.len() - base;
        let ps = pos & ((1 << m.pb) - 1);
        let s = m.state;
        let have = pos;
        let kind = if have == 0 { 0 } else { rng.below(4) };
        if kind == 0 || room < 2 {
            c.bit(&mut m.p[IS_MATCH + s * 16 + ps], 0);
            let prev = if have > 0 { out[out.len() - 1] as usize } else { 0 };
            let ctx = ((pos & ((1 << m.lp) - 1)) << m.lc) + (prev >> (8 - m.lc));
            let probs = &mut m.lit[ctx * 0x300..];
            let byte = rng.below(20) * 11;
            let mut sym = 1;
            if s >= 7 {
                let mut mb = out[out.len() - m.reps[0]] as usize;
                let mut same = true;
                for i in (0..8).rev() {
                    let b = byte >> i & 1;
                    mb <<= 1;
                    let mbit = mb >> 8 & 1;
                    if same {
                        c.bit(&mut probs[((1 + mbit) << 8) + sym], b);
                        same = mbit == b;
                    } else {
                        c.bit(&mut probs[sym], b);
                    }
                    sym = sym * 2 + b;
                }
            } else {
                c.tree(probs, 8, byte);
            }
            out.push(byte as u8);
            m.state = if s < 4 {
                0
            } else if s < 10 {
                s - 3
            } else {
                s - 6
            };
            continue;
        }
        c.bit(&mut m.p[IS_MATCH + s * 16 + ps], 1);
        let len = [2, 9, 10, 17, 18, 273, rng.skewed(2, 273)][rng.below(7)].min(room);
        let rep = rng.below(4);
        if kind == 1 && m.reps[rep] <= have {
            c.bit(&mut m.p[IS_REP + s], 1);
            c.bit(&mut m.p[IS_REP0 + s], usize::from(rep > 0));
            if rep == 0 {
                let short = rng.chance(2);
                c.bit(&mut m.p[REP0_LONG + s * 16 + ps], usize::from(!short));
                if short {
                    m.state = if s < 7 { 9 } else { 11 };
                    copy(out, m.reps[0], 1);
                    continue;
                }
            } else {
                c.bit(&mut m.p[IS_REP1 + s], usize::from(rep > 1));
                if rep > 1 {
                    c.bit(&mut m.p[IS_REP2 + s], rep - 2);
                }
                m.reps[..=rep].rotate_right(1);
            }
            c.len(&mut m.p[REP_LEN..], ps, len);
            m.state = if s < 7 { 8 } else { 11 };
        } else {
            c.bit(&mut m.p[IS_REP + s], 0);
            c.len(&mut m.p[LEN..], ps, len);
            let dist = if rng.chance(4) { have } else { rng.skewed(1, have) };
            let d = dist - 1;
            let slot = if d < 4 {
                d
            } else {
                let k = d.ilog2() as usize;
                2 * k + (d >> (k - 1) & 1)
            };
            c.tree(&mut m.p[SLOT + (len - 2).min(3) * 64..], 6, slot);
            if slot >= 4 {
                let k = (slot >> 1) - 1;
                let b = (2 | slot & 1) << k;
                if slot < 14 {
                    c.rev(&mut m.p[SPECIAL + b - slot..], k, d - b);
                } else {
                    c.direct(k - 4, (d - b) >> 4);
                    c.rev(&mut m.p[ALIGN..], 4, d & 15);
                }
            }
            m.reps.rotate_right(1);
            m.reps[0] = dist;
            m.state = if s < 7 { 7 } else { 10 };
        }
        copy(out, m.reps[0], len);
    }
    c.finish()
}

fn lzma2(rng: &mut Rng, out: &mut Vec<u8>) -> Vec<u8> {
    let mut s = Vec::new();
    let mut base = out.len();
    let mut model: Option<Model> = None;
    let props = |rng: &mut Rng| {
        let lc = rng.below(5);
        (lc, rng.below(5 - lc), rng.below(5))
    };
    for i in 0..rng.range(1, 7) {
        if rng.chance(3) {
            let reset = i == 0 || rng.chance(3);
            if reset {
                base = out.len();
                model = None;
            }
            let n = [1, 65536, rng.skewed(1, 5000)][rng.below(3)];
            s.push(if reset { 1 } else { 2 });
            s.extend_from_slice(&((n - 1) as u16).to_be_bytes());
            let d = rng.bytes(n, 36);
            s.extend_from_slice(&d);
            out.extend(d);
            continue;
        }
        let reset = match (&model, i) {
            (_, 0) => 3,
            (None, _) => rng.range(2, 3),
            _ => rng.below(4),
        };
        if reset == 3 {
            base = out.len();
        }
        let old = model.take();
        let mut m = match (reset, old) {
            (0, Some(m)) => m,
            (1, Some(m)) => Model::new(m.lc, m.lp, m.pb),
            _ => {
                let (lc, lp, pb) = props(rng);
                Model::new(lc, lp, pb)
            }
        };
        // Without a reset the state may demand history that a raw chunk provided.
        let n = rng.skewed(1, 4000);
        let body = chunk(rng, &mut m, out, base, n);
        s.push(0x80 | (reset as u8) << 5);
        s.extend_from_slice(&((n - 1) as u16).to_be_bytes());
        s.extend_from_slice(&((body.len() - 1) as u16).to_be_bytes());
        if reset >= 2 {
            s.push(((m.pb * 5 + m.lp) * 9 + m.lc) as u8);
        }
        s.extend(body);
        model = Some(m);
    }
    s.push(0);
    s
}

fn crc32(d: &[u8]) -> u32 {
    !d.iter().fold(!0u32, |c, &b| {
        (0..8).fold(
            c ^ b as u32,
            |c, _| if c & 1 == 1 { c >> 1 ^ 0xEDB88320 } else { c >> 1 },
        )
    })
}

fn vli(b: &mut Vec<u8>, mut v: usize) {
    while v >= 128 {
        b.push(v as u8 | 128);
        v >>= 7;
    }
    b.push(v as u8);
}

/// An XZ stream whose blocks carry optional sizes and oversized headers.
fn xz(rng: &mut Rng, out: &mut Vec<u8>) -> Vec<u8> {
    let check = [0u8, 1][rng.below(2)];
    let mut s = vec![0xFD, b'7', b'z', b'X', b'Z', 0, 0, check];
    s.extend_from_slice(&crc32(&[0, check]).to_le_bytes());
    let blocks = rng.below(4);
    let mut index = vec![0];
    vli(&mut index, blocks);
    for _ in 0..blocks {
        let from = out.len();
        let body = lzma2(rng, out);
        let n = out.len() - from;
        let (sized, unsized_) = (rng.chance(2), rng.chance(2));
        let mut h = vec![0, (sized as u8) << 6 | (unsized_ as u8) << 7];
        if sized {
            vli(&mut h, body.len());
        }
        if unsized_ {
            vli(&mut h, n);
        }
        h.extend_from_slice(&[0x21, 1, 16]);
        let pad = rng.below(5) * 4;
        while !h.len().is_multiple_of(4) {
            h.push(0);
        }
        h.resize(h.len() + pad, 0);
        h[0] = (h.len() / 4) as u8;
        let c = crc32(&h);
        h.extend_from_slice(&c.to_le_bytes());
        vli(&mut index, h.len() + body.len() + if check == 1 { 4 } else { 0 });
        vli(&mut index, n);
        s.extend(h);
        let fill = (4 - body.len() % 4) % 4;
        s.extend(body);
        s.resize(s.len() + fill, 0);
        if check == 1 {
            s.extend_from_slice(&crc32(&out[from..]).to_le_bytes());
        }
    }
    while !index.len().is_multiple_of(4) {
        index.push(0);
    }
    let c = crc32(&index);
    index.extend_from_slice(&c.to_le_bytes());
    s.extend_from_slice(&index);
    let mut f = ((index.len() / 4 - 1) as u32).to_le_bytes().to_vec();
    f.extend_from_slice(&[0, check]);
    s.extend_from_slice(&crc32(&f).to_le_bytes());
    s.extend(f);
    s.extend_from_slice(b"YZ");
    s
}

pub fn cases(rng: &mut Rng, v: &mut Vec<Case>) {
    for i in 0..10 {
        let mut want = Vec::new();
        let mut stream = xz(rng, &mut want);
        if rng.chance(3) {
            stream.extend(vec![0; 4 * rng.below(5)]);
            stream.extend(xz(rng, &mut want));
        }
        v.push(Case {
            name: format!("xz-{i}"),
            format: "xz",
            stream,
            want: Some(want),
        });
    }
}
