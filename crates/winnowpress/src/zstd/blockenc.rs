//! Entropy coding of one block: literals section and sequences section.

use super::fse::{normalize, pick_log, write_counts, Enc};
use super::huf;
use super::parse::Seq;
use super::{code_of, push_rep, rep_code, LL, LL_DEFAULT, ML, ML_DEFAULT, OF_DEFAULT};
use crate::io::BitWriter;

/// Tables the next block may reuse, and the offset history.
#[derive(Clone)]
pub(super) struct State {
    pub reps: [u32; 3],
    pub huf: Option<huf::Encode>,
    /// Literal lengths, offsets, match lengths.
    pub fse: [Option<Enc>; 3],
}

impl State {
    /// `reps` of zero are unknown to the encoder and never match anything; jobs
    /// that start mid-frame begin that way.
    pub fn new(reps: [u32; 3]) -> State {
        State {
            reps,
            huf: None,
            fse: [None, None, None],
        }
    }
}

fn literals(lits: &[u8], st: &mut State, out: &mut Vec<u8>) {
    let n = lits.len();
    let plain = |kind: u64, out: &mut Vec<u8>| {
        let v = n as u64;
        match n {
            0..=31 => out.push((kind | v << 3) as u8),
            32..=4095 => out.extend_from_slice(&((kind | 1 << 2 | v << 4) as u16).to_le_bytes()),
            _ => out.extend_from_slice(&(kind | 3 << 2 | v << 4).to_le_bytes()[..3]),
        }
    };
    if n > 1 && lits.iter().all(|&b| b == lits[0]) {
        plain(1, out);
        out.push(lits[0]);
        return;
    }
    let mut freq = [0u32; 256];
    lits.iter().for_each(|&b| freq[b as usize] += 1);
    let streams = if n < 256 { 1 } else { 4 };
    let body = |e: &huf::Encode| -> Option<Vec<u8>> {
        if streams == 1 {
            return Some(e.stream(lits));
        }
        let parts: Vec<Vec<u8>> = lits.chunks(n.div_ceil(4)).map(|c| e.stream(c)).collect();
        let mut v = Vec::new();
        for p in &parts[..3] {
            v.extend_from_slice(&u16::try_from(p.len()).ok()?.to_le_bytes());
        }
        parts.iter().for_each(|p| v.extend_from_slice(p));
        Some(v)
    };
    let reuse = st.huf.as_ref().and_then(|h| h.bits(&freq));
    // Very small sections rarely pay for a tree, but a repeated tree is free.
    let fresh = if n >= 32 { huf::Encode::build(&freq) } else { None };
    let fresh_bits = fresh
        .as_ref()
        .and_then(|e| Some(e.bits(&freq)? + e.desc.len() as u64 * 8));
    let (kind, table, desc) = match (fresh_bits, reuse) {
        (Some(f), Some(r)) if r <= f => (3u64, None, vec![]),
        (None, Some(_)) => (3, None, vec![]),
        (Some(_), _) => {
            let e = fresh.unwrap();
            let d = e.desc.clone();
            (2, Some(e), d)
        }
        (None, None) => (0, None, vec![]),
    };
    if kind != 0 {
        let e = table.as_ref().or(st.huf.as_ref()).unwrap();
        if let Some(b) = body(e) {
            let packed = desc.len() + b.len();
            let head = if streams == 1 || n.max(packed) < 1024 {
                3
            } else if n.max(packed) < 16384 {
                4
            } else {
                5
            };
            if packed + head < n && (streams == 4 || packed < 1024) {
                let (fmt, bits) = match (streams, head) {
                    (1, _) => (0u64, 10),
                    (_, 3) => (1, 10),
                    (_, 4) => (2, 14),
                    _ => (3, 18),
                };
                let v = kind | fmt << 2 | (n as u64) << 4 | (packed as u64) << (4 + bits);
                out.extend_from_slice(&v.to_le_bytes()[..head]);
                out.extend(desc);
                out.extend(b);
                if table.is_some() {
                    st.huf = table;
                }
                return;
            }
        }
    }
    plain(0, out);
    out.extend_from_slice(lits);
}

/// Picks the cheapest of the four table modes; writes any description.
fn choose(codes: &[u8], prev: &mut Option<Enc>, default: &[i16], default_log: u32, max_log: u32) -> (u8, Vec<u8>) {
    let mut freq = [0u32; 64];
    codes.iter().for_each(|&c| freq[c as usize] += 1);
    let len = freq.iter().rposition(|&f| f > 0).unwrap() + 1;
    let freq = &freq[..len];
    let distinct = freq.iter().filter(|&&f| f > 0).count();
    let preset = Enc::new(default, default_log);
    let preset_cost = preset.cost(freq);
    let repeat_cost = prev.as_ref().and_then(|e| e.cost(freq));
    let mut best = (f64::INFINITY, 0u8, vec![], None);
    if let Some(c) = preset_cost {
        best = (c, 0, vec![], Some(preset));
    }
    if let Some(c) = repeat_cost {
        if c < best.0 {
            best = (c, 3, vec![], None);
        }
    }
    if distinct == 1 {
        if 8.0 < best.0 {
            let s = (len - 1) as u8;
            best = (8.0, 1, vec![s], Some(Enc::rle(s)));
        }
    } else {
        let top = pick_log(codes.len(), distinct, max_log);
        for log in top.saturating_sub(1).max(5)..=top {
            if 1usize << log < distinct {
                continue;
            }
            let counts = normalize(freq, log);
            let e = Enc::new(&counts, log);
            let desc = write_counts(&counts, log);
            if let Some(c) = e.cost(freq) {
                let c = c + desc.len() as f64 * 8.0;
                if c < best.0 {
                    best = (c, 2, desc, Some(e));
                }
            }
        }
    }
    if best.3.is_some() {
        *prev = best.3;
    }
    (best.1, best.2)
}

/// Encodes a block, updating `st` as a decoder would. The caller keeps the old
/// state if it decides to store the block raw instead.
pub(super) fn encode(data: &[u8], seqs: &[Seq], st: &mut State) -> Vec<u8> {
    let mut lits = Vec::with_capacity(data.len());
    let mut p = 0;
    for s in seqs {
        lits.extend_from_slice(&data[p..p + s.run as usize]);
        p += (s.run + s.len) as usize;
    }
    lits.extend_from_slice(&data[p..]);
    let mut out = Vec::new();
    literals(&lits, st, &mut out);
    let n = seqs.len();
    match n {
        0..=127 => out.push(n as u8),
        128..=0x7EFF => out.extend_from_slice(&[(n >> 8) as u8 + 128, n as u8]),
        _ => {
            out.push(255);
            out.extend_from_slice(&((n - 0x7F00) as u16).to_le_bytes());
        }
    }
    if n == 0 {
        return out;
    }
    let values: Vec<u32> = seqs
        .iter()
        .map(|s| {
            let v = rep_code(&st.reps, s.run, s.off).unwrap_or(s.off + 3);
            push_rep(&mut st.reps, s.run, v, s.off);
            v
        })
        .collect();
    let ll: Vec<u8> = seqs.iter().map(|s| code_of(&LL, s.run) as u8).collect();
    let ml: Vec<u8> = seqs.iter().map(|s| code_of(&ML, s.len) as u8).collect();
    let of: Vec<u8> = values.iter().map(|v| v.ilog2() as u8).collect();
    let (m0, d0) = choose(&ll, &mut st.fse[0], &LL_DEFAULT, 6, 9);
    let (m1, d1) = choose(&of, &mut st.fse[1], &OF_DEFAULT, 5, 8);
    let (m2, d2) = choose(&ml, &mut st.fse[2], &ML_DEFAULT, 6, 9);
    out.push(m0 << 6 | m1 << 4 | m2 << 2);
    for d in [d0, d1, d2] {
        out.extend(d);
    }
    let [Some(el), Some(eo), Some(em)] = &st.fse else {
        unreachable!("tables were just chosen")
    };
    let mut w = BitWriter::default();
    let last = n - 1;
    let (mut sm, mut so, mut sl) = (
        em.start(ml[last] as usize),
        eo.start(of[last] as usize),
        el.start(ll[last] as usize),
    );
    for i in (0..n).rev() {
        if i != last {
            eo.put(&mut w, &mut so, of[i] as usize);
            em.put(&mut w, &mut sm, ml[i] as usize);
            el.put(&mut w, &mut sl, ll[i] as usize);
        }
        let (lb, ln) = LL[ll[i] as usize];
        let (mb, mn) = ML[ml[i] as usize];
        w.put((seqs[i].run - lb) as u64, ln as u32);
        w.put((seqs[i].len - mb) as u64, mn as u32);
        w.put((values[i] - (1 << of[i])) as u64, of[i] as u32);
    }
    em.flush(&mut w, sm);
    eo.flush(&mut w, so);
    el.flush(&mut w, sl);
    w.put(1, 1);
    out.extend(w.finish());
    out
}
