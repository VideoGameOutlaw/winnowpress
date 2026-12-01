//! Input buffering with bit access, and the bounded sliding output window that
//! every decoder in this crate writes into.

use crate::error::{Error, Result};
use std::io::Read;

const IN_BUF: usize = 64 * 1024;

/// A buffered byte source with a 64-bit bit accumulator.
///
/// One stream uses either the LSB-first accessors (DEFLATE) or the MSB-first
/// ones (bzip2). Byte reads drain whole bytes left in the accumulator first.
pub struct Input<R> {
    r: R,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    eof: bool,
    base: u64,
    acc: u64,
    nbits: u32,
}

impl<R: Read> Input<R> {
    pub fn new(r: R) -> Self {
        Input {
            r,
            buf: vec![0; IN_BUF],
            pos: 0,
            len: 0,
            eof: false,
            base: 0,
            acc: 0,
            nbits: 0,
        }
    }

    /// Bit offset of the next unread bit.
    pub fn bit_pos(&self) -> u64 {
        (self.base + self.pos as u64) * 8 - self.nbits as u64
    }
    pub fn byte_pos(&self) -> u64 {
        self.bit_pos().div_ceil(8)
    }

    fn fill(&mut self) -> Result<bool> {
        if self.pos < self.len {
            return Ok(true);
        }
        if self.eof {
            return Ok(false);
        }
        self.base += self.len as u64;
        self.pos = 0;
        self.len = 0;
        loop {
            match self.r.read(&mut self.buf) {
                Ok(0) => {
                    self.eof = true;
                    return Ok(false);
                }
                Ok(n) => {
                    self.len = n;
                    return Ok(true);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// True once no byte remains.
    pub fn at_end(&mut self) -> Result<bool> {
        Ok(self.nbits < 8 && !self.fill()?)
    }

    pub fn byte(&mut self) -> Result<u8> {
        if self.nbits >= 8 {
            let b = self.acc as u8;
            self.acc >>= 8;
            self.nbits -= 8;
            return Ok(b);
        }
        self.raw_byte()
    }

    fn raw_byte(&mut self) -> Result<u8> {
        if self.pos == self.len && !self.fill()? {
            return Err(Error::UnexpectedEof);
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    pub fn u16le(&mut self) -> Result<u16> {
        Ok(self.byte()? as u16 | (self.byte()? as u16) << 8)
    }
    pub fn u32le(&mut self) -> Result<u32> {
        Ok(self.u16le()? as u32 | (self.u16le()? as u32) << 16)
    }
    pub fn u64le(&mut self) -> Result<u64> {
        Ok(self.u32le()? as u64 | (self.u32le()? as u64) << 32)
    }

    /// Appends exactly `n` bytes to `out`, growing it only as bytes arrive.
    pub fn read_into(&mut self, out: &mut Vec<u8>, mut n: usize) -> Result<()> {
        while n > 0 && self.nbits >= 8 {
            out.push(self.byte()?);
            n -= 1;
        }
        while n > 0 {
            if !self.fill()? {
                return Err(Error::UnexpectedEof);
            }
            let k = n.min(self.len - self.pos);
            out.extend_from_slice(&self.buf[self.pos..self.pos + k]);
            self.pos += k;
            n -= k;
        }
        Ok(())
    }

    pub fn skip(&mut self, mut n: u64) -> Result<()> {
        while n > 0 && self.nbits >= 8 {
            self.byte()?;
            n -= 1;
        }
        while n > 0 {
            if !self.fill()? {
                return Err(Error::UnexpectedEof);
            }
            let k = n.min((self.len - self.pos) as u64);
            self.pos += k as usize;
            n -= k;
        }
        Ok(())
    }

    // ---- LSB-first bits ----

    /// Tops the accumulator up to at least 32 bits when input allows.
    #[inline]
    pub fn refill(&mut self) -> Result<()> {
        if self.nbits >= 48 {
            return Ok(());
        }
        if self.len - self.pos >= 8 {
            let n = ((63 - self.nbits) / 8) as usize;
            let w = u64::from_le_bytes(self.buf[self.pos..self.pos + 8].try_into().unwrap());
            let keep = if n == 8 { w } else { w & ((1u64 << (n * 8)) - 1) };
            self.acc |= keep << self.nbits;
            self.nbits += n as u32 * 8;
            self.pos += n;
            return Ok(());
        }
        while self.nbits <= 55 {
            if !self.fill()? {
                break;
            }
            self.acc |= (self.buf[self.pos] as u64) << self.nbits;
            self.pos += 1;
            self.nbits += 8;
        }
        Ok(())
    }
    /// The next `n` bits without consuming them; zero-padded past the end.
    #[inline]
    pub fn peek(&self, n: u32) -> u32 {
        (self.acc & ((1u64 << n) - 1)) as u32
    }
    #[inline]
    pub fn consume(&mut self, n: u32) -> Result<()> {
        if n > self.nbits {
            return Err(Error::UnexpectedEof);
        }
        self.acc >>= n;
        self.nbits -= n;
        Ok(())
    }
    #[inline]
    pub fn bits(&mut self, n: u32) -> Result<u32> {
        if self.nbits < n {
            self.refill()?;
        }
        let v = self.peek(n);
        self.consume(n)?;
        Ok(v)
    }
    pub fn align(&mut self) {
        let k = self.nbits % 8;
        self.acc >>= k;
        self.nbits -= k;
    }

    // ---- MSB-first bits ----

    #[inline]
    pub fn refill_msb(&mut self) -> Result<()> {
        while self.nbits <= 48 {
            if !self.fill()? {
                break;
            }
            self.acc = self.acc << 8 | self.buf[self.pos] as u64;
            self.pos += 1;
            self.nbits += 8;
        }
        Ok(())
    }
    #[inline]
    pub fn peek_msb(&self, n: u32) -> u32 {
        let m = (1u64 << n) - 1;
        if self.nbits >= n {
            ((self.acc >> (self.nbits - n)) & m) as u32
        } else {
            ((self.acc << (n - self.nbits)) & m) as u32
        }
    }
    #[inline]
    pub fn consume_msb(&mut self, n: u32) -> Result<()> {
        if n > self.nbits {
            return Err(Error::UnexpectedEof);
        }
        self.nbits -= n;
        self.acc &= (1u64 << self.nbits) - 1;
        Ok(())
    }
    #[inline]
    pub fn bits_msb(&mut self, n: u32) -> Result<u32> {
        if self.nbits < n {
            self.refill_msb()?;
        }
        let v = self.peek_msb(n);
        self.consume_msb(n)?;
        Ok(v)
    }
    pub fn align_msb(&mut self) {
        self.nbits -= self.nbits % 8;
        self.acc &= (1u64 << self.nbits) - 1;
    }
}

/// Decoded output plus the history that back-references may still reach.
///
/// Memory is bounded by twice the history size plus one decode step, and grows
/// with actual output, never with a size field read from the stream.
pub struct Window {
    buf: Vec<u8>,
    rd: usize,
    start: usize,
    keep: usize,
    total: u64,
}

impl Window {
    pub fn new() -> Self {
        Window {
            buf: Vec::new(),
            rd: 0,
            start: 0,
            keep: 0,
            total: 0,
        }
    }
    /// Starts an independent stream whose matches may reach back `keep` bytes.
    pub fn begin(&mut self, keep: usize) {
        self.keep = keep;
        self.start = self.buf.len();
    }
    /// Places dictionary bytes in front of the next output byte.
    pub fn preload(&mut self, dict: &[u8]) {
        // Decoders only call this between streams, once output was drained.
        debug_assert!(self.pending().is_empty());
        self.start = self.buf.len();
        self.buf.extend_from_slice(dict);
        self.rd = self.buf.len();
    }
    /// Forbids references to anything before this point.
    pub fn cut(&mut self) {
        self.start = self.buf.len();
    }
    pub fn pending(&self) -> &[u8] {
        &self.buf[self.rd..]
    }
    /// Marks pending bytes as delivered and drops history beyond reach.
    pub fn drained(&mut self, n: usize) {
        self.rd += n;
        let first = self.rd.saturating_sub(self.keep);
        if first > self.keep.max(1 << 17) {
            self.buf.drain(..first);
            self.rd -= first;
            self.start = self.start.saturating_sub(first);
        }
    }
    /// Bytes decoded since the reader was created.
    pub fn total(&self) -> u64 {
        self.total
    }
    pub fn history(&self) -> usize {
        self.buf.len() - self.start
    }
    /// The last `n` bytes written.
    pub fn tail(&self, n: usize) -> &[u8] {
        &self.buf[self.buf.len() - n..]
    }
    #[inline]
    pub fn push(&mut self, b: u8) {
        self.buf.push(b);
        self.total += 1;
    }
    pub fn extend(&mut self, d: &[u8]) {
        self.buf.extend_from_slice(d);
        self.total += d.len() as u64;
    }
    pub fn fill(&mut self, b: u8, n: usize) {
        self.buf.resize(self.buf.len() + n, b);
        self.total += n as u64;
    }
    pub fn read_from<R: Read>(&mut self, inp: &mut Input<R>, n: usize) -> Result<()> {
        inp.read_into(&mut self.buf, n)?;
        self.total += n as u64;
        Ok(())
    }
    #[inline]
    pub fn back(&self, dist: usize) -> Option<u8> {
        if dist == 0 || dist > self.history() || dist > self.keep {
            return None;
        }
        Some(self.buf[self.buf.len() - dist])
    }
    #[inline]
    pub fn copy(&mut self, dist: usize, len: usize) -> Result<()> {
        if dist == 0 || dist > self.history() || dist > self.keep {
            return Err(Error::Corrupt("match distance reaches before the start of the data"));
        }
        let from = self.buf.len() - dist;
        if dist >= len {
            self.buf.extend_from_within(from..from + len);
        } else if dist == 1 {
            let b = self.buf[from];
            self.buf.resize(self.buf.len() + len, b);
        } else {
            self.buf.reserve(len);
            let mut left = len;
            // Each pass doubles the copied span, which stays a multiple of dist.
            let mut span = dist;
            while left > 0 {
                let k = span.min(left);
                self.buf.extend_from_within(from..from + k);
                left -= k;
                span += k;
            }
        }
        self.total += len as u64;
        Ok(())
    }
}

impl Default for Window {
    fn default() -> Self {
        Self::new()
    }
}

/// LSB-first bit writer (DEFLATE, Zstandard, FSE).
#[derive(Default, Clone)]
pub struct BitWriter {
    pub out: Vec<u8>,
    acc: u64,
    n: u32,
}
impl BitWriter {
    #[inline]
    pub fn put(&mut self, v: u64, n: u32) {
        debug_assert!(n <= 32 && (v >> n == 0));
        self.acc |= v << self.n;
        self.n += n;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }
    pub fn bit_len(&self) -> u64 {
        self.out.len() as u64 * 8 + self.n as u64
    }
    pub fn align(&mut self) {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
    }
    pub fn finish(mut self) -> Vec<u8> {
        self.align();
        self.out
    }
}

/// MSB-first bit writer (bzip2).
#[derive(Default, Clone)]
pub struct MsbWriter {
    out: Vec<u8>,
    acc: u64,
    n: u32,
}
impl MsbWriter {
    #[inline]
    pub fn put(&mut self, v: u64, n: u32) {
        debug_assert!(n <= 32 && (v >> n == 0));
        self.acc = self.acc << n | v;
        self.n += n;
        while self.n >= 8 {
            self.n -= 8;
            self.out.push((self.acc >> self.n) as u8);
        }
        self.acc &= (1 << self.n) - 1;
    }
    pub fn append(&mut self, other: &MsbWriter) {
        for &b in &other.out {
            self.put(b as u64, 8);
        }
        if other.n > 0 {
            self.put(other.acc, other.n);
        }
    }
    pub fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            self.put(0, 8 - self.n);
        }
        self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_copies_repeat_the_period() {
        for dist in 1..9usize {
            for len in 1..40usize {
                let mut w = Window::new();
                w.begin(1 << 16);
                w.extend(&b"abcdefgh"[..dist]);
                w.copy(dist, len).unwrap();
                let want: Vec<u8> = (0..dist + len).map(|i| b"abcdefgh"[i % dist]).collect();
                assert_eq!(w.pending(), &want[..]);
            }
        }
    }

    #[test]
    fn window_memory_stays_bounded() {
        let mut w = Window::new();
        w.begin(1000);
        for i in 0..5_000_000u32 {
            w.push(i as u8);
            if i % 4096 == 0 {
                let n = w.pending().len();
                w.drained(n);
            }
        }
        assert!(w.buf.capacity() < 600_000, "{}", w.buf.capacity());
        assert!(w.copy(1000, 1).is_ok() && w.copy(1001, 1).is_err());
    }

    #[test]
    fn appended_bits_are_seamless() {
        let (mut a, mut b, mut whole) = (MsbWriter::default(), MsbWriter::default(), MsbWriter::default());
        for i in 0..50u64 {
            let n = (i % 13 + 1) as u32;
            let v = (i * 2654435761) & ((1 << n) - 1);
            whole.put(v, n);
            if i < 23 { &mut a } else { &mut b }.put(v, n);
        }
        a.append(&b);
        assert_eq!(a.finish(), whole.finish());
    }
}
