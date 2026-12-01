//! Writes valid but unusual compressed streams together with what they must
//! decode to. Encoders avoid most of what a format allows; a decoder must not.
//!
//! This crate shares no code with the codecs it tests.
#![forbid(unsafe_code)]

pub mod bits;
pub mod deflate;
pub mod lz4;
pub mod lzma2;
pub mod zstd;

/// One forged stream. `want` is `None` when every decoder must reject it.
pub struct Case {
    pub name: String,
    pub format: &'static str,
    pub stream: Vec<u8>,
    pub want: Option<Vec<u8>>,
}

/// xorshift64*, seeded for reproducible cases.
pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    pub fn u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 8
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.u64() % n as u64) as usize
    }
    pub fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo + 1)
    }
    pub fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
    /// Uniform in the exponent, so both small and large values appear.
    pub fn skewed(&mut self, lo: usize, hi: usize) -> usize {
        let span = hi - lo + 1;
        let top = 1 + self.below(span.ilog2() as usize + 1);
        lo + self.below((1 << top).min(span))
    }
    pub fn bytes(&mut self, n: usize, alphabet: usize) -> Vec<u8> {
        (0..n).map(|_| (self.below(alphabet) * 7) as u8).collect()
    }
}

/// Appends `len` bytes copied from `dist` back, byte by byte.
pub(crate) fn copy(out: &mut Vec<u8>, dist: usize, len: usize) {
    for _ in 0..len {
        out.push(out[out.len() - dist]);
    }
}

/// Every case for one seed.
pub fn cases(seed: u64) -> Vec<Case> {
    let mut v = Vec::new();
    let mut rng = Rng::new(seed);
    deflate::cases(&mut rng, &mut v);
    zstd::cases(&mut rng, &mut v);
    lz4::cases(&mut rng, &mut v);
    lzma2::cases(&mut rng, &mut v);
    for c in &mut v {
        c.name = format!("{}-{seed}", c.name);
    }
    v
}
