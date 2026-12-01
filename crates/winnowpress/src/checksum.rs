//! The checksums used by the container formats.

const fn crc32_tables() -> [[u32; 256]; 8] {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut s = 1;
    while s < 8 {
        let mut i = 0;
        while i < 256 {
            t[s][i] = (t[s - 1][i] >> 8) ^ t[0][(t[s - 1][i] & 255) as usize];
            i += 1;
        }
        s += 1;
    }
    t
}
static CRC32: [[u32; 256]; 8] = crc32_tables();

/// Reflected CRC-32 (gzip, zip, xz). Start from `0`.
pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    let mut c = !crc;
    let mut it = data.chunks_exact(8);
    for b in &mut it {
        let lo = c ^ u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        c = CRC32[7][(lo & 255) as usize]
            ^ CRC32[6][(lo >> 8 & 255) as usize]
            ^ CRC32[5][(lo >> 16 & 255) as usize]
            ^ CRC32[4][(lo >> 24) as usize]
            ^ CRC32[3][b[4] as usize]
            ^ CRC32[2][b[5] as usize]
            ^ CRC32[1][b[6] as usize]
            ^ CRC32[0][b[7] as usize];
    }
    for &b in it.remainder() {
        c = CRC32[0][((c ^ b as u32) & 255) as usize] ^ (c >> 8);
    }
    !c
}

const fn crc32_be_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut k = 0;
        while k < 8 {
            c = if c >> 31 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static CRC32_BE: [u32; 256] = crc32_be_table();

/// bzip2's CRC-32: same polynomial, bits fed most significant first.
/// State starts at `!0` and is complemented at the end.
pub fn crc32_bz(mut c: u32, data: &[u8]) -> u32 {
    for &b in data {
        c = (c << 8) ^ CRC32_BE[(c >> 24) as usize ^ b as usize];
    }
    c
}

const fn crc64_table() -> [u64; 256] {
    let mut t = [0u64; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u64;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xC96C_5795_D787_0F42
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static CRC64: [u64; 256] = crc64_table();

/// CRC-64/XZ. Start from `0`.
pub fn crc64(crc: u64, data: &[u8]) -> u64 {
    let mut c = !crc;
    for &b in data {
        c = CRC64[((c ^ b as u64) & 255) as usize] ^ (c >> 8);
    }
    !c
}

/// Adler-32 (zlib). Start from `1`.
pub fn adler32(adler: u32, data: &[u8]) -> u32 {
    let (mut a, mut b) = (adler & 0xFFFF, adler >> 16);
    // 5552 is the most bytes that keep both sums below 2^32.
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += x as u32;
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}
fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

const P32: [u32; 5] = [0x9E37_79B1, 0x85EB_CA77, 0xC2B2_AE3D, 0x27D4_EB2F, 0x1656_67B1];
const P64: [u64; 5] = [
    0x9E37_79B1_85EB_CA87,
    0xC2B2_AE3D_27D4_EB4F,
    0x1656_67B1_9E37_79F9,
    0x85EB_CA77_C2B2_AE63,
    0x27D4_EB2F_1656_67C5,
];

/// Streaming xxHash-32 with seed 0 (LZ4 frames).
#[derive(Clone)]
pub struct Xxh32 {
    v: [u32; 4],
    buf: Vec<u8>,
    total: u64,
}
impl Default for Xxh32 {
    fn default() -> Self {
        Xxh32 {
            v: [P32[0].wrapping_add(P32[1]), P32[1], 0, 0u32.wrapping_sub(P32[0])],
            buf: Vec::with_capacity(16),
            total: 0,
        }
    }
}
impl Xxh32 {
    fn stripe(v: &mut [u32; 4], s: &[u8]) {
        for (i, v) in v.iter_mut().enumerate() {
            *v = v
                .wrapping_add(le32(&s[i * 4..]).wrapping_mul(P32[1]))
                .rotate_left(13)
                .wrapping_mul(P32[0]);
        }
    }
    pub fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        if !self.buf.is_empty() {
            let n = (16 - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.buf.len() < 16 {
                return;
            }
            Self::stripe(&mut self.v, &self.buf);
            self.buf.clear();
        }
        let mut it = data.chunks_exact(16);
        for s in &mut it {
            Self::stripe(&mut self.v, s);
        }
        self.buf.extend_from_slice(it.remainder());
    }
    pub fn finish(&self) -> u32 {
        let mut h = if self.total >= 16 {
            self.v[0]
                .rotate_left(1)
                .wrapping_add(self.v[1].rotate_left(7))
                .wrapping_add(self.v[2].rotate_left(12))
                .wrapping_add(self.v[3].rotate_left(18))
        } else {
            P32[4]
        };
        h = h.wrapping_add(self.total as u32);
        let mut it = self.buf.chunks_exact(4);
        for w in &mut it {
            h = h
                .wrapping_add(le32(w).wrapping_mul(P32[2]))
                .rotate_left(17)
                .wrapping_mul(P32[3]);
        }
        for &b in it.remainder() {
            h = h
                .wrapping_add((b as u32).wrapping_mul(P32[4]))
                .rotate_left(11)
                .wrapping_mul(P32[0]);
        }
        h = (h ^ h >> 15).wrapping_mul(P32[1]);
        h = (h ^ h >> 13).wrapping_mul(P32[2]);
        h ^ h >> 16
    }
}

pub fn xxh32(data: &[u8]) -> u32 {
    let mut h = Xxh32::default();
    h.update(data);
    h.finish()
}

/// Streaming xxHash-64 with seed 0 (Zstandard frames).
#[derive(Clone)]
pub struct Xxh64 {
    v: [u64; 4],
    buf: Vec<u8>,
    total: u64,
}
impl Default for Xxh64 {
    fn default() -> Self {
        Xxh64 {
            v: [P64[0].wrapping_add(P64[1]), P64[1], 0, 0u64.wrapping_sub(P64[0])],
            buf: Vec::with_capacity(32),
            total: 0,
        }
    }
}
impl Xxh64 {
    fn round(acc: u64, w: u64) -> u64 {
        acc.wrapping_add(w.wrapping_mul(P64[1]))
            .rotate_left(31)
            .wrapping_mul(P64[0])
    }
    fn stripe(v: &mut [u64; 4], s: &[u8]) {
        for (i, v) in v.iter_mut().enumerate() {
            *v = Self::round(*v, le64(&s[i * 8..]));
        }
    }
    pub fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        if !self.buf.is_empty() {
            let n = (32 - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.buf.len() < 32 {
                return;
            }
            Self::stripe(&mut self.v, &self.buf);
            self.buf.clear();
        }
        let mut it = data.chunks_exact(32);
        for s in &mut it {
            Self::stripe(&mut self.v, s);
        }
        self.buf.extend_from_slice(it.remainder());
    }
    pub fn finish(&self) -> u64 {
        let mut h = if self.total >= 32 {
            let v = &self.v;
            let mut h = v[0]
                .rotate_left(1)
                .wrapping_add(v[1].rotate_left(7))
                .wrapping_add(v[2].rotate_left(12))
                .wrapping_add(v[3].rotate_left(18));
            for &x in v {
                h = (h ^ Self::round(0, x)).wrapping_mul(P64[0]).wrapping_add(P64[3]);
            }
            h
        } else {
            P64[4]
        };
        h = h.wrapping_add(self.total);
        let mut d = &self.buf[..];
        while d.len() >= 8 {
            h = (h ^ Self::round(0, le64(d)))
                .rotate_left(27)
                .wrapping_mul(P64[0])
                .wrapping_add(P64[3]);
            d = &d[8..];
        }
        if d.len() >= 4 {
            h = (h ^ (le32(d) as u64).wrapping_mul(P64[0]))
                .rotate_left(23)
                .wrapping_mul(P64[1])
                .wrapping_add(P64[2]);
            d = &d[4..];
        }
        for &b in d {
            h = (h ^ (b as u64).wrapping_mul(P64[4]))
                .rotate_left(11)
                .wrapping_mul(P64[0]);
        }
        h = (h ^ h >> 33).wrapping_mul(P64[1]);
        h = (h ^ h >> 29).wrapping_mul(P64[2]);
        h ^ h >> 32
    }
}

pub fn xxh64(data: &[u8]) -> u64 {
    let mut h = Xxh64::default();
    h.update(data);
    h.finish()
}

/// Round constants derived at compile time: the first 32 fractional bits of
/// the cube roots of the first 64 primes, found by integer bisection.
const fn sha_k() -> [u32; 64] {
    let mut k = [0u32; 64];
    let mut n = 0;
    let mut p: u128 = 2;
    while n < 64 {
        let mut prime = true;
        let mut d = 2;
        while d * d <= p {
            if p.is_multiple_of(d) {
                prime = false;
            }
            d += 1;
        }
        if prime {
            // floor(cbrt(p) * 2^32) = floor(cbrt(p * 2^96))
            let target = p << 96;
            let (mut lo, mut hi) = (0u128, 1u128 << 36);
            while hi - lo > 1 {
                let mid = (lo + hi) / 2;
                if mid * mid * mid <= target {
                    lo = mid
                } else {
                    hi = mid
                }
            }
            k[n] = lo as u32;
            n += 1;
        }
        p += 1;
    }
    k
}
static SHA_K: [u32; 64] = sha_k();

/// Streaming SHA-256 (an XZ integrity check).
#[derive(Clone)]
pub struct Sha256 {
    h: [u32; 8],
    buf: Vec<u8>,
    total: u64,
}
impl Default for Sha256 {
    fn default() -> Self {
        Sha256 {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: Vec::with_capacity(64),
            total: 0,
        }
    }
}
impl Sha256 {
    fn block(h: &mut [u32; 8], b: &[u8]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ w[i - 15] >> 3;
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ w[i - 2] >> 10;
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let mut v = *h;
        for i in 0..64 {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let ch = v[4] & v[5] ^ !v[4] & v[6];
            let t1 = v[7]
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA_K[i])
                .wrapping_add(w[i]);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let t2 = s0.wrapping_add(v[0] & v[1] ^ v[0] & v[2] ^ v[1] & v[2]);
            v = [
                t1.wrapping_add(t2),
                v[0],
                v[1],
                v[2],
                v[3].wrapping_add(t1),
                v[4],
                v[5],
                v[6],
            ];
        }
        for (h, v) in h.iter_mut().zip(v) {
            *h = h.wrapping_add(v);
        }
    }
    pub fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        if !self.buf.is_empty() {
            let n = (64 - self.buf.len()).min(data.len());
            self.buf.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.buf.len() < 64 {
                return;
            }
            Self::block(&mut self.h, &self.buf);
            self.buf.clear();
        }
        let mut it = data.chunks_exact(64);
        for b in &mut it {
            Self::block(&mut self.h, b);
        }
        self.buf.extend_from_slice(it.remainder());
    }
    pub fn finish(&self) -> [u8; 32] {
        let mut s = self.clone();
        let bits = s.total * 8;
        let mut pad = vec![0x80u8];
        while (s.buf.len() + pad.len()) % 64 != 56 {
            pad.push(0);
        }
        pad.extend_from_slice(&bits.to_be_bytes());
        s.update(&pad);
        let mut out = [0u8; 32];
        for (o, h) in out.chunks_exact_mut(4).zip(s.h) {
            o.copy_from_slice(&h.to_be_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const NINE: &[u8] = b"123456789";

    #[test]
    fn published_check_values() {
        assert_eq!(crc32(0, NINE), 0xCBF4_3926);
        assert_eq!(!crc32_bz(!0, NINE), 0xFC89_1918);
        assert_eq!(crc64(0, NINE), 0x995D_C9BB_DF19_39FA);
        assert_eq!(adler32(1, b"Wikipedia"), 0x11E6_0398);
        assert_eq!(xxh32(b""), 0x02CC_5D05);
        assert_eq!(xxh64(b""), 0xEF46_DB37_51D8_E999);
        assert_eq!(xxh64(b"abc"), 0x44BC_2CF5_AD77_0999);
        assert_eq!(xxh32(b"abc"), 0x32D1_53FF);
        let hex = |d: [u8; 32]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let mut s = Sha256::default();
        s.update(b"abc");
        assert_eq!(
            hex(s.finish()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn streaming_equals_one_shot() {
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 + i / 13) as u8).collect();
        for cut in [0, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 500, 999] {
            let (a, b) = data.split_at(cut);
            let (mut x, mut y, mut z) = (Xxh32::default(), Xxh64::default(), Sha256::default());
            for p in [a, b] {
                x.update(p);
                y.update(p);
                z.update(p);
            }
            let mut whole = Sha256::default();
            whole.update(&data);
            assert_eq!(x.finish(), xxh32(&data));
            assert_eq!(y.finish(), xxh64(&data));
            assert_eq!(z.finish(), whole.finish());
            assert_eq!(crc32(crc32(0, a), b), crc32(0, &data));
            assert_eq!(adler32(adler32(1, a), b), adler32(1, &data));
        }
    }
}
