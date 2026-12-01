//! Match finders: hash chains for the fast parsers, binary trees for the
//! optimal ones. Positions are stored plus one so that zero means empty.

/// Length of the common prefix of `data[a..]` and `data[b..]`, capped at `max`.
#[inline]
pub fn match_len(data: &[u8], a: usize, b: usize, max: usize) -> usize {
    let (x, y) = (&data[a..a + max], &data[b..b + max]);
    let mut n = 0;
    for (p, q) in x.chunks_exact(8).zip(y.chunks_exact(8)) {
        let d = u64::from_le_bytes(p.try_into().unwrap()) ^ u64::from_le_bytes(q.try_into().unwrap());
        if d != 0 {
            return n + (d.trailing_zeros() / 8) as usize;
        }
        n += 8;
    }
    while n < max && x[n] == y[n] {
        n += 1;
    }
    n
}

#[inline]
fn hash(data: &[u8], p: usize, n: usize, bits: u32) -> usize {
    let v = if n == 3 {
        data[p] as u32 | (data[p + 1] as u32) << 8 | (data[p + 2] as u32) << 16
    } else {
        u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]])
    };
    (v.wrapping_mul(0x9E37_79B1) >> (32 - bits)) as usize
}

/// Table size suited to `n` positions.
fn table_bits(n: usize) -> u32 {
    (usize::BITS - n.leading_zeros()).clamp(8, 18)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    pub len: u32,
    pub dist: u32,
}

/// Hash chains over the first `min` (3 or 4) bytes.
pub struct Chain<'a> {
    data: &'a [u8],
    head: Vec<u32>,
    prev: Vec<u32>,
    bits: u32,
    min: usize,
    window: usize,
}

impl<'a> Chain<'a> {
    pub fn new(data: &'a [u8], min: usize, window: usize) -> Self {
        let bits = table_bits(data.len());
        Chain {
            data,
            head: vec![0; 1 << bits],
            prev: vec![0; data.len()],
            bits,
            min,
            window,
        }
    }
    #[inline]
    pub fn insert(&mut self, p: usize) {
        if p + self.min <= self.data.len() {
            let h = hash(self.data, p, self.min, self.bits);
            self.prev[p] = self.head[h];
            self.head[h] = p as u32 + 1;
        }
    }
    /// The longest match at `p` of at least `floor + 1` bytes, nearest on ties.
    pub fn best(&self, p: usize, floor: usize, max: usize, depth: usize) -> Option<Match> {
        let max = max.min(self.data.len() - p);
        if max < self.min || floor >= max {
            return None;
        }
        let mut best = floor.max(self.min - 1);
        if best >= max {
            return None;
        }
        let mut found = None;
        let mut cur = self.head[hash(self.data, p, self.min, self.bits)];
        for _ in 0..depth {
            if cur == 0 {
                break;
            }
            let c = cur as usize - 1;
            if p - c > self.window {
                break;
            }
            if self.data[c + best] == self.data[p + best] {
                let l = match_len(self.data, c, p, max);
                if l > best {
                    best = l;
                    found = Some(Match {
                        len: l as u32,
                        dist: (p - c) as u32,
                    });
                    if l == max {
                        break;
                    }
                }
            }
            cur = self.prev[c];
        }
        found
    }
}

/// Binary-tree match finder. `matches` inserts the position and reports, for
/// strictly increasing lengths, the nearest distance found. Every position has to
/// be visited in order, and `max` may only shrink as the end of the data nears:
/// the tree order is meaningless beyond the depth at which nodes were compared.
pub struct Tree<'a> {
    data: &'a [u8],
    h3: Vec<u32>,
    head: Vec<u32>,
    son: Vec<u32>,
    bits: u32,
    window: usize,
    depth: usize,
    nice: usize,
}

impl<'a> Tree<'a> {
    pub fn new(data: &'a [u8], window: usize, depth: usize, nice: usize) -> Self {
        let bits = table_bits(data.len()).max(10);
        Tree {
            data,
            h3: vec![0; 1 << bits],
            head: vec![0; 1 << bits],
            son: vec![0; data.len() * 2],
            bits,
            window,
            depth,
            nice,
        }
    }

    pub fn matches(&mut self, p: usize, max: usize, out: &mut Vec<Match>) {
        out.clear();
        let data = self.data;
        let avail = data.len() - p;
        if avail < 4 {
            return;
        }
        let max = max.min(avail);
        let limit = self.nice.min(max);
        let mut best = 2;
        let h3 = hash(data, p, 3, self.bits);
        let c3 = std::mem::replace(&mut self.h3[h3], p as u32 + 1);
        if c3 != 0 && p - (c3 as usize - 1) <= self.window {
            let c = c3 as usize - 1;
            let l = match_len(data, c, p, limit);
            if l >= 3 {
                best = l;
                out.push(Match {
                    len: l as u32,
                    dist: (p - c) as u32,
                });
            }
        }
        let h = hash(data, p, 4, self.bits);
        let mut cur = std::mem::replace(&mut self.head[h], p as u32 + 1);
        // `lo` collects smaller suffixes, `hi` larger ones.
        let (mut lo, mut hi) = (2 * p, 2 * p + 1);
        let (mut len_lo, mut len_hi) = (0usize, 0usize);
        let mut depth = self.depth;
        loop {
            if cur == 0 || depth == 0 || p - (cur as usize - 1) > self.window {
                self.son[lo] = 0;
                self.son[hi] = 0;
                break;
            }
            depth -= 1;
            let c = cur as usize - 1;
            let skip = len_lo.min(len_hi);
            let l = skip + match_len(data, c + skip, p + skip, limit - skip);
            if l > best {
                best = l;
                out.push(Match {
                    len: l as u32,
                    dist: (p - c) as u32,
                });
            }
            if l == limit {
                self.son[lo] = self.son[2 * c];
                self.son[hi] = self.son[2 * c + 1];
                break;
            }
            if data[c + l] < data[p + l] {
                self.son[lo] = cur;
                lo = 2 * c + 1;
                cur = self.son[lo];
                len_lo = l;
            } else {
                self.son[hi] = cur;
                hi = 2 * c;
                cur = self.son[hi];
                len_hi = l;
            }
        }
        if let Some(m) = out.last_mut() {
            if m.len as usize == limit && limit < max {
                let c = p - m.dist as usize;
                m.len += match_len(data, c + limit, p + limit, max - limit) as u32;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize, alphabet: u32) -> Vec<u8> {
        let mut x = 7u32;
        (0..n)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                ((x >> 16) % alphabet) as u8
            })
            .collect()
    }

    /// With unlimited depth, both finders must agree with brute force.
    #[test]
    fn finders_agree_with_brute_force() {
        for (alphabet, window) in [(2, 10_000), (3, 64), (20, 10_000)] {
            let d = noise(600, alphabet);
            let mut tree = Tree::new(&d, window, usize::MAX, 10_000);
            let mut chain = Chain::new(&d, 3, window);
            let mut out = Vec::new();
            for p in 0..d.len() {
                let max = d.len() - p;
                let mut longest = 0;
                for c in p.saturating_sub(window)..p {
                    longest = longest.max(match_len(&d, c, p, max));
                }
                let b = chain.best(p, 0, max, usize::MAX);
                chain.insert(p);
                assert_eq!(b.map_or(0, |m| m.len as usize), if longest >= 3 { longest } else { 0 });
                tree.matches(p, max, &mut out);
                if max >= 4 && longest >= 4 {
                    assert_eq!(out.last().unwrap().len as usize, longest, "p={p}");
                }
                for w in out.windows(2) {
                    assert!(w[0].len < w[1].len);
                }
                for m in &out {
                    assert!(m.dist as usize <= window.min(p));
                    let c = p - m.dist as usize;
                    assert!(match_len(&d, c, p, max) >= m.len as usize);
                }
            }
        }
    }
}
