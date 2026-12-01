use super::{fixed_lit, CL_ORDER, DIST, LEN, WINDOW};
use crate::checksum::{adler32, crc32};
use crate::error::{Error, Result};
use crate::huffman;
use crate::io::{Input, Window};
use crate::reader::Decode;
use crate::trace::{length_rows, Op, Tracer};
use std::io::Read;

const FAST: u32 = 10;
/// Output produced before a step yields to the reader.
const STEP: u64 = 64 * 1024;

/// Two-stage decoder: a direct table for codes up to ten bits, and canonical
/// counting (one bit at a time) for the rare longer ones.
struct Code {
    fast: Vec<u16>,
    count: [u16; 16],
    sorted: Vec<u16>,
}

impl Code {
    fn new(lens: &[u8]) -> Self {
        let mut count = [0u16; 16];
        for &l in lens {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut start = [0u16; 17];
        for l in 1..16 {
            start[l + 1] = start[l] + count[l];
        }
        let mut sorted = vec![0u16; lens.iter().filter(|&&l| l > 0).count()];
        let mut fast = vec![0u16; 1 << FAST];
        for (s, (&l, &c)) in lens.iter().zip(&huffman::codes_lsb(lens)).enumerate() {
            if l == 0 {
                continue;
            }
            sorted[start[l as usize] as usize] = s as u16;
            start[l as usize] += 1;
            if (l as u32) <= FAST {
                for i in (c as usize..1 << FAST).step_by(1 << l) {
                    fast[i] = (s as u16) << 4 | l as u16;
                }
            }
        }
        Code { fast, count, sorted }
    }

    #[inline]
    fn read<R: Read>(&self, inp: &mut Input<R>) -> Result<(usize, u32)> {
        let e = self.fast[inp.peek(FAST) as usize];
        if e != 0 {
            let l = (e & 15) as u32;
            inp.consume(l)?;
            return Ok(((e >> 4) as usize, l));
        }
        let bits = inp.peek(15);
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for l in 1..16 {
            code |= (bits >> (l - 1) & 1) as i32;
            let n = self.count[l] as i32;
            if code - n < first {
                inp.consume(l as u32)?;
                return Ok((self.sorted[(index + code - first) as usize] as usize, l as u32));
            }
            index += n;
            first = (first + n) << 1;
            code <<= 1;
        }
        Err(Error::Corrupt("bit pattern is not a code of this Huffman table"))
    }
}

/// Which container surrounds the DEFLATE data.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wrapper {
    Raw,
    Zlib,
    Gzip,
}

enum State {
    Header,
    Block,
    Stored(usize),
    Coded(Box<(Code, Code)>),
    Trailer,
    Done,
}

/// Streaming inflater for raw DEFLATE, zlib and (multi-member) gzip.
pub struct Inflate {
    wrapper: Wrapper,
    state: State,
    last: bool,
    check: u32,
    size: u64,
    members: u64,
    dict: Vec<u8>,
}

impl Inflate {
    pub fn new(wrapper: Wrapper, dict: &[u8]) -> Self {
        Inflate {
            wrapper,
            state: State::Header,
            last: false,
            check: 0,
            size: 0,
            members: 0,
            dict: dict.to_vec(),
        }
    }

    fn gzip_header<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, t: &mut T) -> Result<()> {
        let mut seen = Vec::new();
        let get = |inp: &mut Input<R>, seen: &mut Vec<u8>, n: usize| -> Result<()> {
            inp.read_into(seen, n)?;
            Ok(())
        };
        get(inp, &mut seen, 10)?;
        if seen[0] != 0x1F || seen[1] != 0x8B {
            return Err(Error::Corrupt("gzip magic bytes missing"));
        }
        if seen[2] != 8 {
            return Err(Error::Corrupt("gzip compression method is not DEFLATE"));
        }
        let flags = seen[3];
        if flags & 0xE0 != 0 {
            return Err(Error::Corrupt("reserved gzip flag set"));
        }
        // Header fields are skipped in a fixed amount of memory; the CRC runs along.
        let mut crc = crc32(0, &seen);
        let mut one = |inp: &mut Input<R>| -> Result<u8> {
            let b = inp.byte()?;
            crc = crc32(crc, &[b]);
            Ok(b)
        };
        if flags & 4 != 0 {
            let n = one(inp)? as usize | (one(inp)? as usize) << 8;
            for _ in 0..n {
                one(inp)?;
            }
            if T::ON {
                t.field("extra bytes", n.to_string());
            }
        }
        for (bit, label) in [(8, "name"), (16, "comment")] {
            if flags & bit != 0 {
                let mut text = String::new();
                loop {
                    let b = one(inp)?;
                    if b == 0 {
                        break;
                    }
                    if T::ON && text.len() < 200 {
                        text.push(b as char);
                    }
                }
                if T::ON {
                    t.field(label, text);
                }
            }
        }
        if flags & 2 != 0 {
            let want = crc as u16;
            if inp.u16le()? != want {
                return Err(Error::Checksum("gzip header CRC-16"));
            }
        }
        Ok(())
    }

    fn header<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<()> {
        w.begin(WINDOW);
        self.last = false;
        self.size = 0;
        match self.wrapper {
            Wrapper::Raw => {
                if !self.dict.is_empty() {
                    w.preload(&self.dict);
                }
            }
            Wrapper::Gzip => {
                self.check = 0;
                t.open("gzip header", inp.bit_pos(), w.total());
                self.gzip_header(inp, t)?;
                t.close(inp.bit_pos(), w.total());
            }
            Wrapper::Zlib => {
                self.check = 1;
                t.open("zlib header", inp.bit_pos(), w.total());
                let (cmf, flg) = (inp.byte()? as u32, inp.byte()? as u32);
                if (cmf << 8 | flg) % 31 != 0 {
                    return Err(Error::Corrupt("zlib header check bits"));
                }
                if cmf & 15 != 8 || cmf >> 4 > 7 {
                    return Err(Error::Corrupt("zlib method or window size"));
                }
                if flg & 32 != 0 {
                    let id = u32::from_be_bytes([inp.byte()?, inp.byte()?, inp.byte()?, inp.byte()?]);
                    if self.dict.is_empty() {
                        return Err(Error::Dictionary("the zlib stream needs a preset dictionary"));
                    }
                    if id != adler32(1, &self.dict) {
                        return Err(Error::Dictionary("preset dictionary has a different Adler-32"));
                    }
                    w.preload(&self.dict);
                }
                if T::ON {
                    t.field("window", (1u32 << ((cmf >> 4) + 8)).to_string());
                    t.field("level hint", (flg >> 6).to_string());
                }
                t.close(inp.bit_pos(), w.total());
            }
        }
        self.state = State::Block;
        Ok(())
    }

    fn block<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<()> {
        if self.last {
            self.state = State::Trailer;
            return Ok(());
        }
        let at = inp.bit_pos();
        self.last = inp.bits(1)? == 1;
        match inp.bits(2)? {
            0 => {
                t.open("stored block", at, w.total());
                inp.align();
                let (n, inv) = (inp.u16le()?, inp.u16le()?);
                if n != !inv {
                    return Err(Error::Corrupt("stored block length check"));
                }
                if T::ON {
                    t.field("length", n.to_string());
                }
                self.state = State::Stored(n as usize);
            }
            1 => {
                t.open("fixed Huffman block", at, w.total());
                self.state = State::Coded(Box::new((Code::new(&fixed_lit()), Code::new(&[5; 30]))));
            }
            2 => {
                t.open("dynamic Huffman block", at, w.total());
                let codes = Self::dynamic(inp, t)?;
                if T::ON {
                    t.field("header bits", (inp.bit_pos() - at).to_string());
                }
                self.state = State::Coded(Box::new(codes));
            }
            _ => return Err(Error::Corrupt("reserved DEFLATE block type")),
        }
        if T::ON {
            t.field("final", self.last.to_string());
        }
        Ok(())
    }

    fn dynamic<R: Read, T: Tracer>(inp: &mut Input<R>, t: &mut T) -> Result<(Code, Code)> {
        let nlit = inp.bits(5)? as usize + 257;
        let ndist = inp.bits(5)? as usize + 1;
        let ncl = inp.bits(4)? as usize + 4;
        if nlit > 286 || ndist > 30 {
            return Err(Error::Corrupt("too many length or distance codes"));
        }
        let mut cl = [0u8; 19];
        for &i in &CL_ORDER[..ncl] {
            cl[i] = inp.bits(3)? as u8;
        }
        if huffman::kraft_slack(&cl, 15) != 0 {
            return Err(Error::Corrupt("code length code is not complete"));
        }
        let code = Code::new(&cl);
        let mut lens = vec![0u8; nlit + ndist];
        let mut i = 0;
        while i < lens.len() {
            inp.refill()?;
            let (sym, _) = code.read(inp)?;
            if sym < 16 {
                lens[i] = sym as u8;
                i += 1;
                continue;
            }
            let (v, n) = match sym {
                16 if i == 0 => return Err(Error::Corrupt("length repeat with nothing to repeat")),
                16 => (lens[i - 1], 3 + inp.bits(2)?),
                17 => (0, 3 + inp.bits(3)?),
                _ => (0, 11 + inp.bits(7)?),
            };
            let end = i + n as usize;
            if end > lens.len() {
                return Err(Error::Corrupt("length repeat runs past the table"));
            }
            lens[i..end].fill(v);
            i = end;
        }
        let (lit, dist) = lens.split_at(nlit);
        if lit[256] == 0 {
            return Err(Error::Corrupt("end-of-block symbol has no code"));
        }
        for l in [lit, dist] {
            let slack = huffman::kraft_slack(l, 15);
            let used = l.iter().filter(|&&x| x > 0).count();
            // An incomplete code is allowed only for zero or one one-bit code.
            if slack < 0 || (slack > 0 && !(used == 0 || (used == 1 && l.contains(&1)))) {
                return Err(Error::Corrupt("Huffman code lengths do not form a code"));
            }
        }
        if T::ON {
            let log = |l: &[u8]| l.iter().copied().max().unwrap_or(0) as u32;
            t.table("code lengths", true, log(&cl), length_rows(&cl));
            t.table("literals and lengths", true, log(lit), length_rows(lit));
            t.table("distances", true, log(dist), length_rows(dist));
        }
        Ok((Code::new(lit), Code::new(dist)))
    }

    /// Returns true when the block ended.
    fn coded<R: Read, T: Tracer>(
        lit: &Code,
        dist: &Code,
        inp: &mut Input<R>,
        w: &mut Window,
        t: &mut T,
    ) -> Result<bool> {
        let stop = w.total() + STEP;
        while w.total() < stop {
            inp.refill()?;
            let (sym, bits) = lit.read(inp)?;
            if sym < 256 {
                w.push(sym as u8);
                if T::ON {
                    t.op(Op::Lit {
                        byte: sym as u8,
                        cost: bits as f32,
                    });
                }
                continue;
            }
            if sym == 256 {
                return Ok(true);
            }
            let &(base, extra) = LEN.get(sym - 257).ok_or(Error::Corrupt("length symbol out of range"))?;
            let len = base as usize + inp.peek(extra as u32) as usize;
            inp.consume(extra as u32)?;
            inp.refill()?;
            let (ds, dbits) = dist.read(inp)?;
            let &(dbase, dextra) = DIST.get(ds).ok_or(Error::Corrupt("distance symbol out of range"))?;
            let d = dbase as usize + inp.peek(dextra as u32) as usize;
            inp.consume(dextra as u32)?;
            w.copy(d, len)?;
            if T::ON {
                let cost = (bits + extra as u32 + dbits + dextra as u32) as f32;
                t.op(Op::Match {
                    len: len as u32,
                    dist: d as u32,
                    rep: false,
                    cost,
                });
            }
        }
        Ok(false)
    }

    fn trailer<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<()> {
        inp.align();
        match self.wrapper {
            Wrapper::Raw => {
                self.state = State::Done;
                return Ok(());
            }
            Wrapper::Zlib => {
                t.open("zlib trailer", inp.bit_pos(), w.total());
                let v = u32::from_be_bytes([inp.byte()?, inp.byte()?, inp.byte()?, inp.byte()?]);
                if v != self.check {
                    return Err(Error::Checksum("zlib Adler-32"));
                }
                self.state = State::Done;
                if T::ON {
                    t.field("adler32", format!("{v:08x}"));
                }
            }
            Wrapper::Gzip => {
                t.open("gzip trailer", inp.bit_pos(), w.total());
                let (crc, size) = (inp.u32le()?, inp.u32le()?);
                if crc != self.check {
                    return Err(Error::Checksum("gzip CRC-32"));
                }
                if size != self.size as u32 {
                    return Err(Error::Checksum("gzip length"));
                }
                self.state = State::Header;
                self.members += 1;
                if T::ON {
                    t.field("crc32", format!("{crc:08x}"));
                    t.field("size", size.to_string());
                }
            }
        }
        t.close(inp.bit_pos(), w.total());
        Ok(())
    }
}

impl Decode for Inflate {
    fn step<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<bool> {
        let before = w.total();
        let state = std::mem::replace(&mut self.state, State::Done);
        match state {
            State::Done => {
                if !inp.at_end()? {
                    return Err(Error::Corrupt("bytes after the end of the stream"));
                }
                return Ok(false);
            }
            State::Header => {
                // gzip members follow each other; zero padding between or after is customary.
                if self.members > 0 {
                    loop {
                        if inp.at_end()? {
                            return Ok(false);
                        }
                        inp.refill()?;
                        if inp.peek(8) != 0 {
                            break;
                        }
                        inp.byte()?;
                    }
                }
                self.header(inp, w, t)?;
            }
            State::Block => self.block(inp, w, t)?,
            State::Stored(n) => {
                let k = n.min(STEP as usize);
                w.read_from(inp, k)?;
                if T::ON && k > 0 {
                    t.op(Op::Raw {
                        len: k as u32,
                        cost: 8.0 * k as f32,
                    });
                }
                if k == n {
                    t.close(inp.bit_pos(), w.total());
                    self.state = State::Block;
                } else {
                    self.state = State::Stored(n - k);
                }
            }
            State::Coded(codes) => {
                if Self::coded(&codes.0, &codes.1, inp, w, t)? {
                    t.close(inp.bit_pos(), w.total());
                    self.state = State::Block;
                } else {
                    self.state = State::Coded(codes);
                }
            }
            State::Trailer => self.trailer(inp, w, t)?,
        }
        let fresh = w.tail((w.total() - before) as usize);
        self.size += fresh.len() as u64;
        match self.wrapper {
            Wrapper::Raw => {}
            Wrapper::Zlib => self.check = adler32(self.check, fresh),
            Wrapper::Gzip => self.check = crc32(self.check, fresh),
        }
        Ok(true)
    }
}
