//! Linear-time suffix array construction by induced sorting (SA-IS,
//! Nong, Zhang and Chan 2009), and the Burrows-Wheeler transform built on it.

const EMPTY: u32 = u32::MAX;

/// Suffix array of `s`: the start of every suffix in lexicographic order, with
/// a shorter suffix before any suffix it is a prefix of.
pub fn suffix_array(s: &[u8]) -> Vec<u32> {
    // Shift by one and append the unique smallest sentinel SA-IS needs.
    let mut t: Vec<u32> = s.iter().map(|&b| b as u32 + 1).collect();
    t.push(0);
    let mut sa = vec![EMPTY; t.len()];
    sais(&t, &mut sa, 257);
    sa.remove(0);
    sa
}

fn bucket_bounds(s: &[u32], k: usize, ends: bool) -> Vec<u32> {
    let mut b = vec![0u32; k];
    for &c in s {
        b[c as usize] += 1;
    }
    let mut sum = 0;
    for x in b.iter_mut() {
        let n = *x;
        *x = if ends { sum + n } else { sum };
        sum += n;
    }
    b
}

fn induce(s: &[u32], sa: &mut [u32], stype: &[bool], k: usize) {
    let mut heads = bucket_bounds(s, k, false);
    for i in 0..sa.len() {
        let j = sa[i];
        if j != EMPTY && j > 0 && !stype[j as usize - 1] {
            let c = s[j as usize - 1] as usize;
            sa[heads[c] as usize] = j - 1;
            heads[c] += 1;
        }
    }
    let mut tails = bucket_bounds(s, k, true);
    for i in (0..sa.len()).rev() {
        let j = sa[i];
        if j != EMPTY && j > 0 && stype[j as usize - 1] {
            let c = s[j as usize - 1] as usize;
            tails[c] -= 1;
            sa[tails[c] as usize] = j - 1;
        }
    }
}

fn sais(s: &[u32], sa: &mut [u32], k: usize) {
    let n = s.len();
    if n == 1 {
        sa[0] = 0;
        return;
    }
    // A suffix is S-type when it is smaller than its right neighbour.
    let mut stype = vec![false; n];
    stype[n - 1] = true;
    for i in (0..n - 1).rev() {
        stype[i] = s[i] < s[i + 1] || (s[i] == s[i + 1] && stype[i + 1]);
    }
    let is_lms = |i: usize| i > 0 && stype[i] && !stype[i - 1];
    let lms: Vec<u32> = (1..n).filter(|&i| is_lms(i)).map(|i| i as u32).collect();

    // Sort the LMS substrings by inducing from an arbitrary bucket order.
    sa.fill(EMPTY);
    let mut tails = bucket_bounds(s, k, true);
    for &i in lms.iter().rev() {
        let c = s[i as usize] as usize;
        tails[c] -= 1;
        sa[tails[c] as usize] = i;
    }
    induce(s, sa, &stype, k);

    // Name them; equal substrings share a name.
    let order: Vec<u32> = sa.iter().copied().filter(|&i| is_lms(i as usize)).collect();
    let mut names = vec![EMPTY; n];
    let mut count = 0u32;
    let mut prev: Option<usize> = None;
    for &i in &order {
        let i = i as usize;
        if let Some(p) = prev {
            let mut d = 0;
            let differ = loop {
                if s[p + d] != s[i + d] || stype[p + d] != stype[i + d] {
                    break true;
                }
                if d > 0 && (is_lms(p + d) || is_lms(i + d)) {
                    break is_lms(p + d) != is_lms(i + d);
                }
                d += 1;
            };
            if differ {
                count += 1;
            }
        }
        names[i] = count;
        prev = Some(i);
    }

    let sorted: Vec<u32> = if count as usize + 1 == lms.len() {
        order
    } else {
        let reduced: Vec<u32> = lms.iter().map(|&i| names[i as usize]).collect();
        let mut sub = vec![EMPTY; reduced.len()];
        sais(&reduced, &mut sub, count as usize + 1);
        sub.iter().map(|&r| lms[r as usize]).collect()
    };

    sa.fill(EMPTY);
    let mut tails = bucket_bounds(s, k, true);
    for &i in sorted.iter().rev() {
        let c = s[i as usize] as usize;
        tails[c] -= 1;
        sa[tails[c] as usize] = i;
    }
    induce(s, sa, &stype, k);
}

/// The Burrows-Wheeler transform over cyclic rotations, as bzip2 defines it:
/// the last column, and the row holding the original string.
///
/// Rotations of `s` order like suffixes of `s` doubled, so one linear-time
/// suffix sort of `2n` bytes replaces bzip2's comparison sort and has no bad
/// inputs.
pub fn bwt_cyclic(s: &[u8]) -> (Vec<u8>, u32) {
    let n = s.len();
    let mut twice = Vec::with_capacity(2 * n);
    twice.extend_from_slice(s);
    twice.extend_from_slice(s);
    let sa = suffix_array(&twice);
    let mut last = Vec::with_capacity(n);
    let mut origin = 0;
    for &i in sa.iter().filter(|&&i| (i as usize) < n) {
        if i == 0 {
            origin = last.len() as u32;
        }
        last.push(s[(i as usize + n - 1) % n]);
    }
    (last, origin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive(s: &[u8]) -> Vec<u32> {
        let mut v: Vec<u32> = (0..s.len() as u32).collect();
        v.sort_by(|&a, &b| s[a as usize..].cmp(&s[b as usize..]));
        v
    }

    #[test]
    fn equals_naive_sort() {
        assert_eq!(suffix_array(b"mississippi"), [10, 7, 4, 1, 0, 9, 8, 6, 3, 5, 2]);
        let mut x = 99u32;
        for round in 0..400usize {
            let n = round % 120;
            let alphabet = [1, 2, 3, 5, 256][round % 5];
            let s: Vec<u8> = (0..n)
                .map(|_| {
                    x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                    ((x >> 16) % alphabet) as u8
                })
                .collect();
            assert_eq!(suffix_array(&s), naive(&s), "{s:?}");
        }
    }

    #[test]
    fn exhaustive_short_binary_strings() {
        for n in 0..13 {
            for bits in 0..1u32 << n {
                let s: Vec<u8> = (0..n).map(|i| (bits >> i & 1) as u8).collect();
                assert_eq!(suffix_array(&s), naive(&s));
            }
        }
    }

    #[test]
    fn bwt_of_banana() {
        let (l, o) = bwt_cyclic(b"banana");
        assert_eq!((&l[..], o), (&b"nnbaaa"[..], 3));
    }
}
