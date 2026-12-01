//! Dictionaries: parsing, and COVER-style training.

use super::blockenc::State;
use super::fse::{normalize, read_counts, write_counts, Enc, Table};
use super::huf;
use super::parse::{strategy, Parser};
use super::{code_of, push_rep, rep_code, DICT_MAGIC, LL, ML};
use crate::error::{Error, Result};

/// Window content plus, for formatted dictionaries, entropy tables to start from.
#[derive(Clone, Debug)]
pub struct Dictionary {
    pub id: u32,
    pub content: Vec<u8>,
    pub(super) reps: [u32; 3],
    pub(super) huf: Option<huf::Decode>,
    pub(super) fse: [Option<Table>; 3],
}

impl Dictionary {
    /// Anything without the dictionary magic is raw content with ID zero.
    pub fn parse(d: &[u8]) -> Result<Dictionary> {
        if d.len() < 8 || d[..4] != DICT_MAGIC.to_le_bytes() {
            return Ok(Dictionary {
                id: 0,
                content: d.to_vec(),
                reps: [1, 4, 8],
                huf: None,
                fse: [None, None, None],
            });
        }
        let id = u32::from_le_bytes([d[4], d[5], d[6], d[7]]);
        let mut p = 8;
        let (tree, used) = huf::read_tree(&d[p..])?;
        p += used;
        let mut table = |max_sym, max_log| -> Result<Table> {
            let (c, log, used) = read_counts(&d[p..], max_sym, max_log)?;
            p += used;
            Ok(Table::new(&c, log))
        };
        let of = table(31, 8)?;
        let ml = table(52, 9)?;
        let ll = table(35, 9)?;
        let r = d.get(p..p + 12).ok_or(Error::Dictionary("dictionary ends early"))?;
        let content = d[p + 12..].to_vec();
        let reps: [u32; 3] = std::array::from_fn(|i| u32::from_le_bytes(r[i * 4..i * 4 + 4].try_into().unwrap()));
        if reps.iter().any(|&r| r == 0 || r as usize > content.len()) {
            return Err(Error::Dictionary("repeat offset outside the dictionary"));
        }
        Ok(Dictionary {
            id,
            content,
            reps,
            huf: Some(tree),
            fse: [Some(ll), Some(of), Some(ml)],
        })
    }

    pub(super) fn state(&self) -> State {
        let mut st = State::new(self.reps);
        st.huf = self.huf.as_ref().and_then(|h| huf::Encode::from_lens(h.lens.clone()));
        for (e, t) in st.fse.iter_mut().zip(&self.fse) {
            *e = t.as_ref().map(|t| Enc::new(&t.counts, t.log));
        }
        st
    }
}

/// Length of the substrings whose coverage is counted.
const DMER: usize = 8;

fn dmer_hash(d: &[u8], bits: u32) -> usize {
    (u64::from_le_bytes(d[..8].try_into().unwrap()).wrapping_mul(0x9E37_79B1_85EB_CA87) >> (64 - bits)) as usize
}

/// Picks the content by covering frequent eight-byte substrings.
///
/// The samples are cut into as many epochs as segments fit in the dictionary.
/// From each epoch comes the segment of `k` bytes whose distinct substrings have
/// the highest total count; those counts then drop to zero, so later segments
/// must bring something new. The best segments end up last, nearest the data.
fn cover(samples: &[u8], size: usize, k: usize) -> Vec<u8> {
    let bits = 18;
    let mut freq = vec![0u32; 1 << bits];
    if samples.len() < k + DMER {
        return samples[samples.len().saturating_sub(size)..].to_vec();
    }
    let n = samples.len() - DMER + 1;
    let hashes: Vec<u32> = (0..n).map(|i| dmer_hash(&samples[i..], bits) as u32).collect();
    for &h in &hashes {
        freq[h as usize] += 1;
    }
    // A substring seen once saves nothing.
    freq.iter_mut().filter(|f| **f == 1).for_each(|f| *f = 0);
    let epochs = (size / k).max(1).min(n / k).max(1);
    let epoch = n / epochs;
    let mut dict = vec![0u8; size];
    let mut tail = size;
    let mut barren = 0;
    let mut active = vec![0u16; 1 << bits];
    let span = k - DMER + 1;
    for e in (0..epochs).cycle() {
        if tail == 0 || barren > epochs {
            break;
        }
        let (a, b) = (e * epoch, ((e + 1) * epoch).min(n));
        let (mut score, mut best, mut best_at) = (0u64, 0u64, a);
        for i in a..b {
            let h = hashes[i] as usize;
            if active[h] == 0 {
                score += freq[h] as u64;
            }
            active[h] += 1;
            if i >= a + span {
                let o = hashes[i - span] as usize;
                active[o] -= 1;
                if active[o] == 0 {
                    score -= freq[o] as u64;
                }
            }
            if score > best {
                best = score;
                best_at = (i + 1).saturating_sub(span).max(a);
            }
        }
        for &h in &hashes[a..b] {
            active[h as usize] = 0;
        }
        if best == 0 {
            barren += 1;
            continue;
        }
        barren = 0;
        // Trim ends that cover nothing.
        let (mut lo, mut hi) = (best_at, (best_at + span).min(b));
        while lo < hi && freq[hashes[lo] as usize] == 0 {
            lo += 1;
        }
        while hi > lo && freq[hashes[hi - 1] as usize] == 0 {
            hi -= 1;
        }
        for &h in &hashes[lo..hi] {
            freq[h as usize] = 0;
        }
        let seg = &samples[lo..hi + DMER - 1];
        let take = seg.len().min(tail);
        tail -= take;
        dict[tail..tail + take].copy_from_slice(&seg[seg.len() - take..]);
    }
    dict.split_off(tail)
}

/// Trains a Zstandard dictionary of at most `size` bytes from `samples`.
///
/// Several segment lengths are tried and the one that compresses the samples
/// best is kept, then entropy tables are measured with that content in place.
pub fn train(samples: &[&[u8]], size: usize, id: u32) -> Result<Vec<u8>> {
    let all: Vec<u8> = samples.iter().flat_map(|s| s.iter().copied()).collect();
    if all.len() < 256 || size < 512 {
        return Err(Error::Dictionary("too little data to train on"));
    }
    let room = size - 300.min(size / 2);
    let strat = strategy(9);
    let mut best: Option<(u64, Vec<u8>)> = None;
    for k in [32, 64, 128, 256, 512] {
        let content = cover(&all, room, k);
        if content.len() < 8 {
            continue;
        }
        let mut total = 0u64;
        // A bounded, evenly spread selection keeps tuning affordable.
        let stride = samples.len().div_ceil(200);
        for s in samples.iter().step_by(stride) {
            let s = &s[..s.len().min(16 << 10)];
            let mut buf = content.clone();
            buf.extend_from_slice(s);
            let seqs =
                Parser::new(&buf, content.len(), strat, buf.len(), &[]).block(content.len(), buf.len(), [1, 4, 8]);
            let mut st = State::new([1, 4, 8]);
            total += super::blockenc::encode(s, &seqs, &mut st).len() as u64;
        }
        if best.as_ref().is_none_or(|b| total < b.0) {
            best = Some((total, content));
        }
    }
    let content = best.ok_or(Error::Dictionary("samples have nothing in common"))?.1;

    // Every symbol must be representable, since later data is unknown.
    let mut lit = [1u32; 256];
    let (mut ll, mut ml, mut of) = ([1u32; 36], [1u32; 53], [1u32; 30]);
    for s in samples.iter().step_by(samples.len().div_ceil(1000)) {
        let s = &s[..s.len().min(super::BLOCK_MAX)];
        let mut buf = content.clone();
        buf.extend_from_slice(s);
        let seqs = Parser::new(&buf, content.len(), strat, buf.len(), &[]).block(content.len(), buf.len(), [1, 4, 8]);
        let mut reps = [1, 4, 8];
        let mut p = 0;
        for q in &seqs {
            for &b in &s[p..p + q.run as usize] {
                lit[b as usize] += 8;
            }
            p += (q.run + q.len) as usize;
            let v = rep_code(&reps, q.run, q.off).unwrap_or(q.off + 3);
            push_rep(&mut reps, q.run, v, q.off);
            ll[code_of(&LL, q.run)] += 8;
            ml[code_of(&ML, q.len)] += 8;
            of[(v.ilog2() as usize).min(29)] += 8;
        }
        for &b in &s[p..] {
            lit[b as usize] += 8;
        }
    }
    let tree = huf::Encode::build(&lit).ok_or(Error::Dictionary("literals cannot be described"))?;
    let mut out = DICT_MAGIC.to_le_bytes().to_vec();
    out.extend_from_slice(&id.to_le_bytes());
    out.extend(tree.desc);
    for (f, log) in [(&of[..], 8), (&ml[..], 9), (&ll[..], 9)] {
        out.extend(write_counts(&normalize(f, log), log));
    }
    for r in [1u32, 4, 8] {
        out.extend_from_slice(&r.to_le_bytes());
    }
    out.extend(content);
    Ok(out)
}
