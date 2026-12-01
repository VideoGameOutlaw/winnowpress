use super::blockenc::{self, State};
use super::dict::Dictionary;
use super::ldm;
use super::parse::{strategy, Long, Parser, Seq};
use super::{BLOCK_MAX, MAGIC};
use crate::checksum::xxh64;
use crate::parallel;

/// Input per parallel job. Jobs share one frame; each can see the overlap before it.
const JOB: usize = 8 << 20;
const OVERLAP: usize = 2 << 20;

#[derive(Clone, Debug)]
pub struct ZstdOptions {
    /// 1 to 19.
    pub level: u32,
    pub checksum: bool,
    /// Write the decoded size into the frame header.
    pub content_size: bool,
    pub threads: usize,
    /// Enables long-distance matching with a window of `1 << n` bytes.
    pub long: Option<u32>,
}
impl Default for ZstdOptions {
    fn default() -> Self {
        ZstdOptions {
            level: 3,
            checksum: true,
            content_size: true,
            threads: 1,
            long: None,
        }
    }
}

pub fn compress(data: &[u8], level: u32, threads: usize) -> Vec<u8> {
    compress_with(
        data,
        &ZstdOptions {
            level,
            threads,
            ..Default::default()
        },
        None,
    )
}

/// A skippable frame holding arbitrary bytes; decoders step over it.
pub fn skippable(payload: &[u8], variant: u8) -> Vec<u8> {
    let mut out = (0x184D_2A50u32 | variant as u32 & 15).to_le_bytes().to_vec();
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn frame_header(len: usize, window_log: u32, o: &ZstdOptions, dict_id: u32) -> (Vec<u8>, usize) {
    let mut out = MAGIC.to_le_bytes().to_vec();
    let single = o.content_size && len <= 1 << window_log;
    let id_code = match dict_id {
        0 => 0u8,
        1..=0xFF => 1,
        0x100..=0xFFFF => 2,
        _ => 3,
    };
    let size_code = if !o.content_size {
        0u8
    } else {
        match len as u64 {
            0..=255 if single => 0,
            256..=65791 => 1,
            0..=0xFFFF_FFFF => 2,
            _ => 3,
        }
    };
    out.push(size_code << 6 | (single as u8) << 5 | (o.checksum as u8) << 2 | id_code);
    if !single {
        out.push(((window_log - 10) << 3) as u8);
    }
    out.extend_from_slice(&dict_id.to_le_bytes()[..[0, 1, 2, 4][id_code as usize]]);
    if o.content_size {
        let n = len as u64;
        match size_code {
            0 => out.push(n as u8),
            1 => out.extend_from_slice(&((n - 256) as u16).to_le_bytes()),
            2 => out.extend_from_slice(&(n as u32).to_le_bytes()),
            _ => out.extend_from_slice(&n.to_le_bytes()),
        }
    }
    (out, if single { len } else { 1 << window_log })
}

fn put_block(out: &mut Vec<u8>, raw: &[u8], seqs: &[Seq], st: &mut State, last: bool) {
    let head = |kind: usize, size: usize| ((last as usize | kind << 1 | size << 3) as u32).to_le_bytes();
    if raw.len() > 1 && raw.iter().all(|&b| b == raw[0]) {
        out.extend_from_slice(&head(1, raw.len())[..3]);
        out.push(raw[0]);
        return;
    }
    let mut next = st.clone();
    let body = blockenc::encode(raw, seqs, &mut next);
    if body.len() < raw.len() {
        out.extend_from_slice(&head(2, body.len())[..3]);
        out.extend(body);
        *st = next;
    } else {
        // A raw block leaves the decoder's history and tables alone.
        out.extend_from_slice(&head(0, raw.len())[..3]);
        out.extend_from_slice(raw);
    }
}

/// Compresses into one frame. The output does not depend on `threads`.
pub fn compress_with(data: &[u8], o: &ZstdOptions, dict: Option<&Dictionary>) -> Vec<u8> {
    let mut strat = strategy(o.level);
    let mut window_log = strat.window_log;
    if let Some(n) = o.long {
        window_log = n.clamp(window_log, 27);
    }
    let local = 1usize << strat.window_log;
    let content = dict.map_or(&[][..], |d| &d.content);
    let (mut out, window) = frame_header(data.len(), window_log, o, dict.map_or(0, |d| d.id));
    // Dictionary bytes stay reachable only while the whole frame fits the window.
    let reach = if data.len() <= window {
        data.len() + content.len()
    } else {
        local.min(window)
    };
    let jumps: Vec<Long> = if o.long.is_some() {
        ldm::find(data, window)
    } else {
        vec![]
    };
    if data.len() < 1 << 14 && strat.optimal {
        // Small inputs give statistics little time to settle; spend more passes.
        strat.passes += 1;
    }
    let jobs = data.len().div_ceil(JOB).max(1);
    let parts = parallel::map(jobs, o.threads, |j| {
        let (a, b) = (j * JOB, data.len().min((j + 1) * JOB));
        let mut joined = Vec::new();
        let (buf, start): (&[u8], usize) = if j == 0 && !content.is_empty() {
            joined.extend_from_slice(content);
            joined.extend_from_slice(&data[..b]);
            (&joined, content.len())
        } else {
            let h = a.min(OVERLAP).min(local);
            (&data[a - h..b], h)
        };
        let shift = a as i64 - start as i64;
        let long: Vec<Long> = jumps
            .iter()
            .filter(|l| l.at < b && l.at + l.len > a)
            .map(|l| {
                let at = l.at.max(a);
                Long {
                    at: (at as i64 - shift) as usize,
                    len: (l.at + l.len).min(b) - at,
                    off: l.off,
                }
            })
            .collect();
        let mut st = match (j, dict) {
            (0, Some(d)) => d.state(),
            (0, None) => State::new([1, 4, 8]),
            _ => State::new([0; 3]),
        };
        let mut parser = Parser::new(buf, start, strat, reach, &long);
        let mut out = Vec::new();
        let block = BLOCK_MAX.min(window.max(1));
        let mut p = start;
        loop {
            let e = buf.len().min(p + block);
            let seqs = if e - p < 8 { vec![] } else { parser.block(p, e, st.reps) };
            put_block(&mut out, &buf[p..e], &seqs, &mut st, j + 1 == jobs && e == buf.len());
            p = e;
            if p >= buf.len() {
                break;
            }
        }
        out
    });
    parts.into_iter().for_each(|p| out.extend(p));
    if o.checksum {
        out.extend_from_slice(&(xxh64(data) as u32).to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_block_stored_raw_leaves_the_coder_state_alone() {
        let mut x = 9u32;
        let mut d: Vec<u8> = (0..1000)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 16) as u8
            })
            .collect();
        d.copy_within(100..103, 600);
        // One three-byte match in noise costs more than it saves.
        let seqs = [Seq {
            run: 600,
            len: 3,
            off: 500,
        }];
        let (mut st, mut out) = (State::new([1, 4, 8]), Vec::new());
        put_block(&mut out, &d, &seqs, &mut st, true);
        assert_eq!(out[0] >> 1 & 3, 0, "stored raw");
        assert_eq!(st.reps, [1, 4, 8]);
        assert!(st.fse.iter().all(|t| t.is_none()));
    }
}
