//! The LZMA model shared by encoder and decoder, and the range decoder.

use crate::error::{Error, Result};
use crate::io::Window;
use crate::trace::{Op, Tracer};

pub(super) const HALF: u16 = 1024;
pub(super) const TOP: u32 = 1 << 24;
pub(super) const MATCH_MIN: usize = 2;
pub(super) const MATCH_MAX: usize = 273;

/// After a literal, match, repeated match, or one-byte repeat.
pub(super) fn next_lit(s: usize) -> usize {
    match s {
        0..=3 => 0,
        4..=9 => s - 3,
        _ => s - 6,
    }
}
pub(super) fn next_match(s: usize) -> usize {
    if s < 7 {
        7
    } else {
        10
    }
}
pub(super) fn next_rep(s: usize) -> usize {
    if s < 7 {
        8
    } else {
        11
    }
}
pub(super) fn next_short(s: usize) -> usize {
    if s < 7 {
        9
    } else {
        11
    }
}

#[derive(Clone)]
pub(super) struct LenModel {
    pub choice: [u16; 2],
    pub low: [[u16; 8]; 16],
    pub mid: [[u16; 8]; 16],
    pub high: [u16; 256],
}
impl LenModel {
    fn new() -> Self {
        LenModel {
            choice: [HALF; 2],
            low: [[HALF; 8]; 16],
            mid: [[HALF; 8]; 16],
            high: [HALF; 256],
        }
    }
}

/// Every adaptive probability, plus the coder state and recent distances.
#[derive(Clone)]
pub(super) struct Model {
    pub lc: u32,
    pub lp: u32,
    pub pb: u32,
    pub state: usize,
    /// Distances minus one, most recent first.
    pub reps: [u32; 4],
    pub is_match: [[u16; 16]; 12],
    pub is_rep: [u16; 12],
    pub is_rep0: [u16; 12],
    pub is_rep1: [u16; 12],
    pub is_rep2: [u16; 12],
    pub is_rep0_long: [[u16; 16]; 12],
    pub slot: [[u16; 64]; 4],
    pub special: [u16; 128],
    pub align: [u16; 16],
    pub len: LenModel,
    pub rep_len: LenModel,
    pub lit: Vec<[u16; 0x300]>,
}

impl Model {
    pub fn new(lc: u32, lp: u32, pb: u32) -> Self {
        Model {
            lc,
            lp,
            pb,
            state: 0,
            reps: [0; 4],
            is_match: [[HALF; 16]; 12],
            is_rep: [HALF; 12],
            is_rep0: [HALF; 12],
            is_rep1: [HALF; 12],
            is_rep2: [HALF; 12],
            is_rep0_long: [[HALF; 16]; 12],
            slot: [[HALF; 64]; 4],
            special: [HALF; 128],
            align: [HALF; 16],
            len: LenModel::new(),
            rep_len: LenModel::new(),
            lit: vec![[HALF; 0x300]; 1 << (lc + lp)],
        }
    }
    #[inline]
    pub fn lit_ctx(&self, pos: u64, prev: u8) -> usize {
        let low = (pos & ((1 << self.lp) - 1)) as usize;
        (low << self.lc) + (prev as usize >> (8 - self.lc))
    }
    #[inline]
    pub fn pos_state(&self, pos: u64) -> usize {
        (pos & ((1 << self.pb) - 1)) as usize
    }
}

/// `log2(2048 / p)` in bits, for tracing.
fn bits_of(p: u16) -> f32 {
    11.0 - (p as f32).log2()
}

/// Binary adaptive range decoder over one LZMA2 chunk.
struct Range<'a, const T: bool> {
    src: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
    cost: f32,
}

impl<const T: bool> Range<'_, T> {
    #[inline]
    fn normalize(&mut self) -> Result<()> {
        if self.range < TOP {
            let b = *self.src.get(self.pos).ok_or(Error::Corrupt("LZMA chunk ends early"))?;
            self.pos += 1;
            self.range <<= 8;
            self.code = self.code << 8 | b as u32;
        }
        Ok(())
    }
    #[inline]
    fn bit(&mut self, p: &mut u16) -> Result<usize> {
        self.normalize()?;
        let bound = (self.range >> 11) * *p as u32;
        if self.code < bound {
            if T {
                self.cost += bits_of(*p);
            }
            self.range = bound;
            *p += (2048 - *p) >> 5;
            Ok(0)
        } else {
            if T {
                self.cost += bits_of(2048 - *p);
            }
            self.range -= bound;
            self.code -= bound;
            *p -= *p >> 5;
            Ok(1)
        }
    }
    fn direct(&mut self, n: u32) -> Result<u32> {
        let mut v = 0;
        for _ in 0..n {
            self.normalize()?;
            self.range >>= 1;
            let one = self.code >= self.range;
            if one {
                self.code -= self.range;
            }
            v = v << 1 | one as u32;
        }
        if T {
            self.cost += n as f32;
        }
        Ok(v)
    }
    /// Most significant bit first.
    fn tree(&mut self, p: &mut [u16], bits: u32) -> Result<usize> {
        let mut m = 1;
        for _ in 0..bits {
            m = m << 1 | self.bit(&mut p[m])?;
        }
        Ok(m - (1 << bits))
    }
    /// Least significant bit first.
    fn tree_rev(&mut self, p: &mut [u16], bits: u32) -> Result<usize> {
        let (mut m, mut v) = (1, 0);
        for i in 0..bits {
            let b = self.bit(&mut p[m])?;
            m = m << 1 | b;
            v |= b << i;
        }
        Ok(v)
    }
    fn length(&mut self, m: &mut LenModel, ps: usize) -> Result<usize> {
        if self.bit(&mut m.choice[0])? == 0 {
            return Ok(MATCH_MIN + self.tree(&mut m.low[ps], 3)?);
        }
        if self.bit(&mut m.choice[1])? == 0 {
            return Ok(MATCH_MIN + 8 + self.tree(&mut m.mid[ps], 3)?);
        }
        Ok(MATCH_MIN + 16 + self.tree(&mut m.high, 8)?)
    }
}

/// Decodes one LZMA2 chunk of exactly `n` output bytes from `src`.
/// `origin` is the output total at the last dictionary reset, which positions
/// in the model are counted from.
pub(super) fn decode_chunk<T: Tracer>(
    m: &mut Model,
    src: &[u8],
    n: usize,
    w: &mut Window,
    origin: u64,
    t: &mut T,
) -> Result<()> {
    if T::ON {
        decode::<T, true>(m, src, n, w, origin, t)
    } else {
        decode::<T, false>(m, src, n, w, origin, t)
    }
}

fn decode<T: Tracer, const ON: bool>(
    m: &mut Model,
    src: &[u8],
    n: usize,
    w: &mut Window,
    origin: u64,
    t: &mut T,
) -> Result<()> {
    if src.len() < 5 || src[0] != 0 {
        return Err(Error::Corrupt("LZMA range coder initial bytes"));
    }
    let code = u32::from_be_bytes([src[1], src[2], src[3], src[4]]);
    let mut rc = Range::<ON> {
        src,
        pos: 5,
        range: u32::MAX,
        code,
        cost: 0.0,
    };
    let end = w.total() + n as u64;
    while w.total() < end {
        let pos = w.total() - origin;
        let ps = m.pos_state(pos);
        let s = m.state;
        rc.cost = 0.0;
        if rc.bit(&mut m.is_match[s][ps])? == 0 {
            let ctx = m.lit_ctx(pos, w.back(1).unwrap_or(0));
            let probs = &mut m.lit[ctx];
            let mut sym = 1usize;
            if s >= 7 {
                // The byte at the last distance predicts this one, until it fails.
                let mut mb = w
                    .back(m.reps[0] as usize + 1)
                    .ok_or(Error::Corrupt("LZMA distance before start"))? as usize;
                let mut offs = 0x100;
                while sym < 0x100 {
                    mb <<= 1;
                    let mbit = mb & offs;
                    let b = rc.bit(&mut probs[offs + mbit + sym])?;
                    sym = sym << 1 | b;
                    offs &= if b == 1 { mbit } else { !mbit };
                }
            } else {
                while sym < 0x100 {
                    sym = sym << 1 | rc.bit(&mut probs[sym])?;
                }
            }
            w.push(sym as u8);
            m.state = next_lit(s);
            if ON {
                t.op(Op::Lit {
                    byte: sym as u8,
                    cost: rc.cost,
                });
            }
            continue;
        }
        let rep = rc.bit(&mut m.is_rep[s])? == 1;
        let len;
        if rep {
            if rc.bit(&mut m.is_rep0[s])? == 0 {
                if rc.bit(&mut m.is_rep0_long[s][ps])? == 0 {
                    m.state = next_short(s);
                    w.copy(m.reps[0] as usize + 1, 1)?;
                    if ON {
                        t.op(Op::Match {
                            len: 1,
                            dist: m.reps[0] + 1,
                            rep: true,
                            cost: rc.cost,
                        });
                    }
                    continue;
                }
            } else if rc.bit(&mut m.is_rep1[s])? == 0 {
                m.reps.swap(0, 1);
            } else if rc.bit(&mut m.is_rep2[s])? == 0 {
                m.reps[..3].rotate_right(1);
            } else {
                m.reps.rotate_right(1);
            }
            len = rc.length(&mut m.rep_len, ps)?;
            m.state = next_rep(s);
        } else {
            len = rc.length(&mut m.len, ps)?;
            m.state = next_match(s);
            let slot = rc.tree(&mut m.slot[(len - MATCH_MIN).min(3)], 6)? as u32;
            let dist = if slot < 4 {
                slot
            } else {
                let k = (slot >> 1) - 1;
                let base = (2 | slot & 1) << k;
                if slot < 14 {
                    base + rc.tree_rev(&mut m.special[(base - slot) as usize..], k)? as u32
                } else {
                    base + (rc.direct(k - 4)? << 4) + rc.tree_rev(&mut m.align, 4)? as u32
                }
            };
            if dist == u32::MAX {
                return Err(Error::Corrupt("end marker inside an LZMA2 chunk"));
            }
            m.reps.rotate_right(1);
            m.reps[0] = dist;
        }
        if w.total() + len as u64 > end {
            return Err(Error::Corrupt("LZMA match crosses the chunk boundary"));
        }
        w.copy(m.reps[0] as usize + 1, len)?;
        if ON {
            t.op(Op::Match {
                len: len as u32,
                dist: m.reps[0] + 1,
                rep,
                cost: rc.cost,
            });
        }
    }
    rc.normalize()?;
    if rc.pos != src.len() || rc.code != 0 {
        return Err(Error::Corrupt("LZMA chunk has bytes left over"));
    }
    Ok(())
}
