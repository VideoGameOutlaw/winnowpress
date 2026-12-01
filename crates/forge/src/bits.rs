/// Bits collected least significant first.
#[derive(Default, Clone)]
pub struct Bits(pub Vec<bool>);

impl Bits {
    pub fn put(&mut self, v: u64, n: usize) {
        (0..n).for_each(|i| self.0.push(v >> i & 1 == 1));
    }
    /// A prefix code, most significant bit first.
    pub fn code(&mut self, v: u32, n: usize) {
        (0..n).rev().for_each(|i| self.0.push(v >> i & 1 == 1));
    }
    pub fn align(&mut self) {
        while !self.0.len().is_multiple_of(8) {
            self.0.push(false);
        }
    }
    pub fn raw(&mut self, d: &[u8]) {
        self.align();
        d.iter().for_each(|&b| self.put(b as u64, 8));
    }
    pub fn bytes(&self) -> Vec<u8> {
        self.0
            .chunks(8)
            .map(|c| c.iter().enumerate().map(|(i, &b)| (b as u8) << i).sum())
            .collect()
    }
}

/// Canonical code values for a set of lengths.
pub fn canonical(lens: &[u8]) -> Vec<u32> {
    let mut code = 0u32;
    let mut out = vec![0; lens.len()];
    for l in 1..=*lens.iter().max().unwrap_or(&0) {
        for (i, _) in lens.iter().enumerate().filter(|(_, &x)| x == l) {
            out[i] = code;
            code += 1;
        }
        code <<= 1;
    }
    out
}

/// Random complete code lengths for `n` symbols, none longer than `max`.
pub fn random_lengths(rng: &mut crate::Rng, n: usize, max: u8) -> Vec<u8> {
    let mut leaves = vec![0u8];
    while leaves.len() < n {
        // Favouring the last leaf grows deep, lopsided trees.
        let k = leaves.len();
        let i = if rng.chance(3) { k - 1 } else { rng.below(k) };
        if leaves[i] < max {
            let l = leaves.remove(i) + 1;
            leaves.push(l);
            leaves.push(l);
        }
    }
    leaves
}
