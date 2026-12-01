use super::{BLOCK_MAGIC, END_MAGIC, GROUP};
use crate::checksum::crc32_bz;
use crate::huffman;
use crate::io::MsbWriter;
use crate::parallel;
use crate::sais::bwt_cyclic;

/// Splits the input into blocks whose run-length coded form fits, and encodes
/// the runs: four equal bytes are followed by a count of 0 to 255 more.
fn split_runs(data: &[u8], cap: usize) -> Vec<(Vec<u8>, std::ops::Range<usize>)> {
    let mut blocks = Vec::new();
    let mut cur = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < data.len() {
        let b = data[i];
        let run = data[i..].iter().take(259).take_while(|&&x| x == b).count();
        let need = run.min(4) + usize::from(run >= 4);
        if cur.len() + need > cap {
            blocks.push((std::mem::take(&mut cur), start..i));
            start = i;
            continue;
        }
        cur.resize(cur.len() + run.min(4), b);
        if run >= 4 {
            cur.push((run - 4) as u8);
        }
        i += run;
    }
    if !cur.is_empty() {
        blocks.push((cur, start..data.len()));
    }
    blocks
}

/// Move-to-front followed by bijective base-two coding of zero runs.
/// Returns symbols ending with end-of-block, and the sorted byte values in use.
fn mtf_rle(last: &[u8]) -> (Vec<u16>, Vec<u8>) {
    let mut seen = [false; 256];
    for &b in last {
        seen[b as usize] = true;
    }
    let used: Vec<u8> = (0..=255u8).filter(|&b| seen[b as usize]).collect();
    let mut order = used.clone();
    let mut out = Vec::with_capacity(last.len() / 2);
    let mut zeros = 0usize;
    let flush = |zeros: &mut usize, out: &mut Vec<u16>| {
        while *zeros > 0 {
            let bit = (*zeros + 1) & 1;
            out.push(bit as u16);
            *zeros = (*zeros - 1 - bit) / 2;
        }
    };
    for &b in last {
        if order[0] == b {
            zeros += 1;
            continue;
        }
        flush(&mut zeros, &mut out);
        let i = order.iter().position(|&x| x == b).unwrap();
        order.copy_within(0..i, 1);
        order[0] = b;
        out.push(i as u16 + 1);
    }
    flush(&mut zeros, &mut out);
    out.push(used.len() as u16 + 1);
    (out, used)
}

/// Chooses Huffman tables and a table per group of fifty symbols by alternating
/// assignment and re-estimation, starting from frequency bands.
fn choose_tables(syms: &[u16], alpha: usize, tables: usize, rounds: usize) -> (Vec<Vec<u8>>, Vec<u8>) {
    let mut freq = vec![0u32; alpha];
    for &s in syms {
        freq[s as usize] += 1;
    }
    let mut lens: Vec<Vec<u8>> = Vec::new();
    let (mut lo, mut left) = (0, syms.len() as u32);
    for t in 0..tables {
        let target = left / (tables - t) as u32;
        let (mut hi, mut got) = (lo, 0);
        while hi < alpha && (got < target || t + 1 == tables) {
            got += freq[hi];
            hi += 1;
        }
        lens.push((0..alpha).map(|s| if (lo..hi).contains(&s) { 1 } else { 15 }).collect());
        left -= got;
        lo = hi;
    }
    let mut selectors = Vec::new();
    for round in 0..=rounds {
        selectors.clear();
        let mut counts = vec![vec![0u32; alpha]; tables];
        for g in syms.chunks(GROUP) {
            let cost = |l: &Vec<u8>| g.iter().map(|&s| l[s as usize] as u32).sum::<u32>();
            let best = (0..tables).min_by_key(|&t| cost(&lens[t])).unwrap();
            selectors.push(best as u8);
            for &s in g {
                counts[best][s as usize] += 1;
            }
        }
        if round == rounds {
            break;
        }
        for (l, c) in lens.iter_mut().zip(&mut counts) {
            // Every symbol needs a code in every table.
            for x in c.iter_mut() {
                *x = (*x * 16).max(1);
            }
            *l = huffman::lengths(c, 17);
        }
    }
    (lens, selectors)
}

fn table_bits(l: &[u8]) -> u32 {
    5 + l.windows(2).map(|w| 1 + 2 * w[0].abs_diff(w[1]) as u32).sum::<u32>() + 1
}

fn encode_block(rle: &[u8], crc: u32, effort: u32) -> MsbWriter {
    let (last, origin) = bwt_cyclic(rle);
    let (syms, used) = mtf_rle(&last);
    let alpha = used.len() + 2;
    // Try neighbouring table counts and keep the smallest result.
    let guess = match syms.len() {
        0..=199 => 2,
        200..=599 => 3,
        600..=1199 => 4,
        1200..=2399 => 5,
        _ => 6,
    };
    let candidates: Vec<usize> = if effort >= 9 { (2..=6).collect() } else { vec![guess] };
    let (lens, selectors) = candidates
        .into_iter()
        .map(|n| choose_tables(&syms, alpha, n, 5))
        .min_by_key(|(lens, sel)| {
            let body: u64 = syms
                .chunks(GROUP)
                .zip(sel)
                .map(|(g, &s)| g.iter().map(|&x| lens[s as usize][x as usize] as u64).sum::<u64>())
                .sum();
            body + lens.iter().map(|l| table_bits(l) as u64).sum::<u64>() + sel.len() as u64 * 2
        })
        .unwrap();

    let mut w = MsbWriter::default();
    w.put(BLOCK_MAGIC >> 24, 24);
    w.put(BLOCK_MAGIC & 0xFF_FFFF, 24);
    w.put(crc as u64, 32);
    w.put(0, 1);
    w.put(origin as u64, 24);
    let has = |b: usize| used.binary_search(&(b as u8)).is_ok();
    let row_used: Vec<bool> = (0..16).map(|i| (0..16).any(|j| has(i * 16 + j))).collect();
    for &r in &row_used {
        w.put(r as u64, 1);
    }
    for i in (0..16).filter(|&i| row_used[i]) {
        for j in 0..16 {
            w.put(has(i * 16 + j) as u64, 1);
        }
    }
    w.put(lens.len() as u64, 3);
    w.put(selectors.len() as u64, 15);
    let mut order: Vec<u8> = (0..lens.len() as u8).collect();
    for &s in &selectors {
        let i = order.iter().position(|&x| x == s).unwrap();
        order.remove(i);
        order.insert(0, s);
        for _ in 0..i {
            w.put(1, 1);
        }
        w.put(0, 1);
    }
    for l in &lens {
        let mut cur = l[0];
        w.put(cur as u64, 5);
        for &x in l {
            while cur < x {
                w.put(2, 2);
                cur += 1;
            }
            while cur > x {
                w.put(3, 2);
                cur -= 1;
            }
            w.put(0, 1);
        }
    }
    let codes: Vec<Vec<u32>> = lens.iter().map(|l| huffman::codes(l)).collect();
    for (g, &s) in syms.chunks(GROUP).zip(&selectors) {
        for &x in g {
            w.put(
                codes[s as usize][x as usize] as u64,
                lens[s as usize][x as usize] as u32,
            );
        }
    }
    w
}

/// Compresses with a block size of `level` times 100 kB (1 to 9).
/// Blocks are independent, so they are encoded in parallel.
pub fn compress(data: &[u8], level: u32, threads: usize) -> Vec<u8> {
    let level = level.clamp(1, 9);
    let blocks = split_runs(data, level as usize * 100_000 - 19);
    let done = parallel::map(blocks.len(), threads, |i| {
        let (rle, range) = &blocks[i];
        let crc = !crc32_bz(!0, &data[range.clone()]);
        (encode_block(rle, crc, level), crc)
    });
    let mut w = MsbWriter::default();
    w.put(0x42_5A68, 24);
    w.put(0x30 + level as u64, 8);
    let mut combined = 0u32;
    for (block, crc) in &done {
        w.append(block);
        combined = combined.rotate_left(1) ^ crc;
    }
    w.put(END_MAGIC >> 24, 24);
    w.put(END_MAGIC & 0xFF_FFFF, 24);
    w.put(combined as u64, 32);
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_runs_are_bijective_base_two() {
        // Run lengths 1..=6 spell A, B, AA, BA, AB, BB (A = 0, B = 1, low digit first).
        let want: [&[u16]; 6] = [&[0], &[1], &[0, 0], &[1, 0], &[0, 1], &[1, 1]];
        for (n, w) in want.iter().enumerate() {
            let (syms, _) = mtf_rle(&vec![b'x'; n + 1]);
            assert_eq!(&syms[..syms.len() - 1], *w);
        }
    }

    #[test]
    fn runs_never_split_a_count_from_its_bytes() {
        let d = vec![7u8; 1000];
        for cap in 5..20 {
            let b = split_runs(&d, cap);
            assert!(b.iter().all(|(r, _)| r.len() <= cap && r.len() % 5 == 0 || r.len() < 5));
            assert_eq!(b.iter().map(|(_, r)| r.len()).sum::<usize>(), 1000);
        }
    }
}
