//! Length-limited prefix codes by package-merge, plus canonical numbering.

/// Optimal code lengths no longer than `limit`. Symbols with zero frequency get
/// length 0; a lone symbol gets length 1.
///
/// This is package-merge (Larmore and Hirschberg) in its counting form: at each
/// of `limit` levels, pair up the cheapest items of the level below and merge
/// the pairs with the sorted leaves. Walking back from the top level, the number
/// of leaves among the chosen items says how many of the rarest symbols gain
/// one bit. Only a leaf/package flag per item is stored.
pub fn lengths(freq: &[u32], limit: usize) -> Vec<u8> {
    let mut out = vec![0u8; freq.len()];
    let mut leaves: Vec<(u64, usize)> = freq
        .iter()
        .enumerate()
        .filter(|(_, &f)| f > 0)
        .map(|(i, &f)| (f as u64, i))
        .collect();
    let n = leaves.len();
    if n == 0 {
        return out;
    }
    if n == 1 {
        out[leaves[0].1] = 1;
        return out;
    }
    assert!(n <= 1usize << limit, "alphabet too large for the length limit");
    leaves.sort_unstable();
    let mut flags: Vec<Vec<bool>> = Vec::with_capacity(limit);
    let mut prev: Vec<u64> = Vec::new();
    for _ in 0..limit {
        let mut cur = Vec::with_capacity(2 * n);
        let mut is_leaf = Vec::with_capacity(2 * n);
        let (mut i, mut j) = (0, 0);
        while i < n || j + 1 < prev.len() {
            let pack = if j + 1 < prev.len() {
                prev[j] + prev[j + 1]
            } else {
                u64::MAX
            };
            if i < n && leaves[i].0 <= pack {
                cur.push(leaves[i].0);
                is_leaf.push(true);
                i += 1;
            } else {
                cur.push(pack);
                is_leaf.push(false);
                j += 2;
            }
        }
        flags.push(is_leaf);
        prev = cur;
    }
    let mut take = 2 * n - 2;
    for level in flags.iter().rev() {
        let leaf_count = level[..take].iter().filter(|&&l| l).count();
        for &(_, s) in &leaves[..leaf_count] {
            out[s] += 1;
        }
        take = (take - leaf_count) * 2;
    }
    out
}

/// Canonical code values, numbered by (length, symbol), most significant bit first.
pub fn codes(lens: &[u8]) -> Vec<u32> {
    let mut count = [0u32; 33];
    for &l in lens {
        count[l as usize] += 1;
    }
    count[0] = 0;
    let mut next = [0u32; 34];
    for l in 1..33 {
        next[l + 1] = (next[l] + count[l]) << 1;
    }
    lens.iter()
        .map(|&l| {
            if l == 0 {
                return 0;
            }
            let c = next[l as usize];
            next[l as usize] += 1;
            c
        })
        .collect()
}

/// Canonical codes with their bits reversed, as DEFLATE stores them.
pub fn codes_lsb(lens: &[u8]) -> Vec<u32> {
    codes(lens)
        .iter()
        .zip(lens)
        .map(|(&c, &l)| if l == 0 { 0 } else { c.reverse_bits() >> (32 - l as u32) })
        .collect()
}

/// `2^limit - sum(2^(limit-len))`: zero for a complete code, negative when the
/// lengths oversubscribe the code space.
pub fn kraft_slack(lens: &[u8], limit: u32) -> i64 {
    (1i64 << limit)
        - lens
            .iter()
            .filter(|&&l| l > 0)
            .map(|&l| 1i64 << (limit - l as u32))
            .sum::<i64>()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unlimited_cost(freq: &[u32]) -> u64 {
        // Textbook Huffman: the cost is the sum of all internal node weights.
        let mut v: Vec<u64> = freq.iter().filter(|&&f| f > 0).map(|&f| f as u64).collect();
        let mut cost = 0;
        while v.len() > 1 {
            v.sort_unstable_by(|a, b| b.cmp(a));
            let s = v.pop().unwrap() + v.pop().unwrap();
            cost += s;
            v.push(s);
        }
        cost
    }

    #[test]
    fn matches_textbook_huffman_when_the_limit_is_loose() {
        let mut x = 12345u32;
        for n in 2..60usize {
            let f: Vec<u32> = (0..n)
                .map(|_| {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    (x >> 20) % 500
                })
                .collect();
            if f.iter().filter(|&&v| v > 0).count() < 2 {
                continue;
            }
            let l = lengths(&f, 31);
            let cost: u64 = f.iter().zip(&l).map(|(&f, &l)| f as u64 * l as u64).sum();
            assert_eq!(cost, unlimited_cost(&f));
            assert_eq!(kraft_slack(&l, 31), 0);
        }
    }

    #[test]
    fn respects_the_limit_on_fibonacci_weights() {
        let mut f = vec![1u32, 1];
        for i in 2..30 {
            f.push(f[i - 1] + f[i - 2]);
        }
        for limit in [5, 7, 11, 15] {
            let l = lengths(&f, limit);
            assert!(l.iter().all(|&x| x >= 1 && x as usize <= limit));
            assert_eq!(kraft_slack(&l, limit as u32), 0);
        }
        // Brute force on a small alphabet: the best lengths under a limit of 3.
        let f = [1u32, 1, 2, 4, 8];
        let l = lengths(&f, 3);
        let cost: u32 = f.iter().zip(&l).map(|(f, &l)| f * l as u32).sum();
        let mut best = u32::MAX;
        for m in 0..3usize.pow(5) {
            let v: Vec<u8> = (0..5).map(|i| (m / 3usize.pow(i) % 3 + 1) as u8).collect();
            if kraft_slack(&v, 3) >= 0 {
                best = best.min(f.iter().zip(&v).map(|(f, &l)| f * l as u32).sum());
            }
        }
        assert_eq!(cost, best);
    }

    #[test]
    fn canonical_codes_follow_rfc1951() {
        assert_eq!(codes(&[3, 3, 3, 3, 3, 2, 4, 4]), [2, 3, 4, 5, 6, 0, 14, 15]);
        assert_eq!(codes_lsb(&[1, 2, 2]), [0, 1, 3]);
    }
}
