use super::{BLOCK_MAGIC, END_MAGIC, GROUP};
use crate::checksum::crc32_bz;
use crate::error::{Error, Result};
use crate::huffman;
use crate::io::{Input, Window};
use crate::reader::Decode;
use crate::trace::{length_rows, Op, Tracer};
use std::io::Read;

const STEP: usize = 64 * 1024;

/// Canonical decoder limited to twenty-bit codes.
struct Code {
    /// `limit[l]`: one past the last code of length `l`, left-aligned to 20 bits.
    limit: [u32; 21],
    first: [i32; 21],
    sorted: Vec<u16>,
}

impl Code {
    fn new(lens: &[u8]) -> Result<Code> {
        if huffman::kraft_slack(lens, 20) < 0 {
            return Err(Error::Corrupt("bzip2 Huffman lengths oversubscribe the code"));
        }
        let mut sorted: Vec<u16> = (0..lens.len() as u16).collect();
        sorted.sort_by_key(|&s| lens[s as usize]);
        let mut c = Code {
            limit: [0; 21],
            first: [0; 21],
            sorted,
        };
        let (mut code, mut index) = (0u32, 0i32);
        for l in 1..=20usize {
            let n = lens.iter().filter(|&&x| x as usize == l).count() as u32;
            c.first[l] = index - code as i32;
            code += n;
            index += n as i32;
            c.limit[l] = code << (20 - l);
            code <<= 1;
        }
        Ok(c)
    }
    #[inline]
    fn read<R: Read>(&self, inp: &mut Input<R>) -> Result<(u16, u32)> {
        inp.refill_msb()?;
        let v = inp.peek_msb(20);
        for l in 1..=20usize {
            if v < self.limit[l] {
                inp.consume_msb(l as u32)?;
                let i = (v >> (20 - l)) as i32 + self.first[l];
                return Ok((self.sorted[i as usize], l as u32));
            }
        }
        Err(Error::Corrupt("bit pattern is not a code of this Huffman table"))
    }
}

/// Undoing the initial run-length code one BWT byte at a time.
struct Output {
    tt: Vec<u32>,
    pos: u32,
    left: usize,
    last: i32,
    run: u32,
    crc: u32,
    want: u32,
    /// Bits per BWT row, kept only while tracing.
    cost: Vec<f32>,
}

enum State {
    Magic,
    Block,
    Output(Box<Output>),
}

/// Streaming bzip2 decoder for single and concatenated streams.
pub struct Decoder {
    state: State,
    level: usize,
    combined: u32,
    streams: u64,
    spare: Vec<u32>,
}

impl Decoder {
    pub fn new() -> Self {
        Decoder {
            state: State::Magic,
            level: 0,
            combined: 0,
            streams: 0,
            spare: vec![],
        }
    }

    fn block<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<State> {
        let at = inp.bit_pos();
        let magic = (inp.bits_msb(24)? as u64) << 24 | inp.bits_msb(24)? as u64;
        let crc = inp.bits_msb(32)?;
        if magic == END_MAGIC {
            if crc != self.combined {
                return Err(Error::Checksum("bzip2 combined CRC"));
            }
            inp.align_msb();
            self.streams += 1;
            t.open("bzip2 stream end", at, w.total());
            if T::ON {
                t.field("combined crc", format!("{crc:08x}"));
            }
            t.close(inp.bit_pos(), w.total());
            return Ok(State::Magic);
        }
        if magic != BLOCK_MAGIC {
            return Err(Error::Corrupt("bzip2 block magic"));
        }
        t.open("bzip2 block", at, w.total());
        if inp.bits_msb(1)? != 0 {
            return Err(Error::Unsupported(
                "randomised bzip2 blocks (written by versions before 0.9.5)",
            ));
        }
        let origin = inp.bits_msb(24)? as usize;
        let map = inp.bits_msb(16)?;
        let mut used = Vec::with_capacity(256);
        for i in 0..16 {
            if map >> (15 - i) & 1 == 1 {
                let row = inp.bits_msb(16)?;
                for j in 0..16 {
                    if row >> (15 - j) & 1 == 1 {
                        used.push((i * 16 + j) as u8);
                    }
                }
            }
        }
        if used.is_empty() {
            return Err(Error::Corrupt("bzip2 block uses no symbols"));
        }
        let alpha = used.len() + 2;
        let groups = inp.bits_msb(3)? as usize;
        if !(2..=6).contains(&groups) {
            return Err(Error::Corrupt("bzip2 Huffman table count"));
        }
        let nsel = inp.bits_msb(15)? as usize;
        if nsel == 0 {
            return Err(Error::Corrupt("bzip2 block has no selectors"));
        }
        let mut mtf: Vec<u8> = (0..groups as u8).collect();
        let mut selectors = Vec::with_capacity(nsel.min(18002));
        for _ in 0..nsel {
            let mut j = 0;
            while inp.bits_msb(1)? == 1 {
                j += 1;
                if j >= groups {
                    return Err(Error::Corrupt("bzip2 selector out of range"));
                }
            }
            let v = mtf.remove(j);
            mtf.insert(0, v);
            // A block cannot use more; some encoders pad the list.
            if selectors.len() < 18002 {
                selectors.push(v);
            }
        }
        let mut codes = Vec::with_capacity(groups);
        for _ in 0..groups {
            let mut l = inp.bits_msb(5)? as i32;
            let mut lens = vec![0u8; alpha];
            for x in lens.iter_mut() {
                loop {
                    if !(1..=20).contains(&l) {
                        return Err(Error::Corrupt("bzip2 code length out of range"));
                    }
                    if inp.bits_msb(1)? == 0 {
                        break;
                    }
                    l += if inp.bits_msb(1)? == 0 { 1 } else { -1 };
                }
                *x = l as u8;
            }
            if T::ON {
                t.table(
                    "bzip2 symbols",
                    true,
                    lens.iter().copied().max().unwrap() as u32,
                    length_rows(&lens),
                );
            }
            codes.push(Code::new(&lens)?);
        }
        if T::ON {
            t.field("origin row", origin.to_string());
            t.field("byte values", used.len().to_string());
            t.field("tables", groups.to_string());
            t.field("selectors", nsel.to_string());
            t.field("header bits", (inp.bit_pos() - at).to_string());
        }

        // Entropy decoding, run-length of zeros and move-to-front, into BWT order.
        let cap = self.level * 100_000;
        let mut tt = std::mem::take(&mut self.spare);
        tt.clear();
        let mut cost: Vec<f32> = Vec::new();
        let mut counts = [0u32; 257];
        let mut order = used.clone();
        let (mut run, mut weight, mut run_bits) = (0usize, 1usize, 0u32);
        let eob = (alpha - 1) as u16;
        let mut in_group = 0;
        let mut sel = 0;
        let mut code = &codes[selectors[0] as usize];
        loop {
            if in_group == GROUP {
                in_group = 0;
                sel += 1;
                let s = *selectors
                    .get(sel)
                    .ok_or(Error::Corrupt("bzip2 block outruns its selectors"))?;
                code = &codes[s as usize];
            }
            in_group += 1;
            let (sym, bits) = code.read(inp)?;
            if sym <= 1 {
                // Bijective base two: RUNA adds the weight once, RUNB twice.
                run += weight << sym;
                weight <<= 1;
                run_bits += bits;
                if run > cap {
                    return Err(Error::Corrupt("bzip2 run longer than the block"));
                }
                continue;
            }
            if run > 0 {
                if tt.len() + run > cap {
                    return Err(Error::Corrupt("bzip2 block larger than its declared size"));
                }
                counts[order[0] as usize + 1] += run as u32;
                tt.resize(tt.len() + run, order[0] as u32);
                if T::ON {
                    cost.resize(tt.len(), run_bits as f32 / run as f32);
                }
                (run, weight, run_bits) = (0, 1, 0);
            }
            if sym == eob {
                break;
            }
            let i = sym as usize - 1;
            let v = order[i];
            order.copy_within(0..i, 1);
            order[0] = v;
            if tt.len() >= cap {
                return Err(Error::Corrupt("bzip2 block larger than its declared size"));
            }
            counts[v as usize + 1] += 1;
            tt.push(v as u32);
            if T::ON {
                cost.push(bits as f32);
            }
        }
        if origin >= tt.len() {
            return Err(Error::Corrupt("bzip2 origin row outside the block"));
        }
        for i in 1..257 {
            counts[i] += counts[i - 1];
        }
        // Low byte: the last column. High bits: the row that follows.
        for i in 0..tt.len() {
            let b = (tt[i] & 255) as usize;
            tt[counts[b] as usize] |= (i as u32) << 8;
            counts[b] += 1;
        }
        if T::ON {
            t.field("bwt bytes", tt.len().to_string());
        }
        let pos = tt[origin] >> 8;
        Ok(State::Output(Box::new(Output {
            left: tt.len(),
            pos,
            tt,
            last: -1,
            run: 0,
            crc: !0,
            want: crc,
            cost,
        })))
    }
}

impl Default for Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Decode for Decoder {
    fn step<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<bool> {
        match &mut self.state {
            State::Magic => {
                if self.streams > 0 && inp.at_end()? {
                    return Ok(false);
                }
                w.begin(0);
                let at = inp.bit_pos();
                inp.refill_msb()?;
                if inp.bits_msb(24)? != 0x42_5A68 {
                    return Err(Error::Corrupt("bzip2 magic missing"));
                }
                let l = inp.bits_msb(8)?;
                if !(0x31..=0x39).contains(&l) {
                    return Err(Error::Corrupt("bzip2 block size"));
                }
                self.level = (l - 0x30) as usize;
                self.combined = 0;
                self.state = State::Block;
                t.open("bzip2 stream header", at, w.total());
                if T::ON {
                    t.field("block size", (self.level * 100_000).to_string());
                }
                t.close(inp.bit_pos(), w.total());
            }
            State::Block => self.state = self.block(inp, w, t)?,
            State::Output(o) => {
                let before = w.total();
                let stop = before + STEP as u64;
                while o.left > 0 && w.total() < stop {
                    let e = o.tt[o.pos as usize];
                    let cost = if T::ON { o.cost[o.pos as usize] } else { 0.0 };
                    let b = (e & 255) as u8;
                    o.pos = e >> 8;
                    o.left -= 1;
                    if o.run == 4 {
                        // After four equal bytes comes a repeat count.
                        w.fill(o.last as u8, b as usize);
                        if T::ON && b > 0 {
                            t.op(Op::Raw { len: b as u32, cost });
                        }
                        o.run = 0;
                        continue;
                    }
                    if b as i32 == o.last {
                        o.run += 1;
                    } else {
                        o.run = 1;
                        o.last = b as i32;
                    }
                    w.push(b);
                    if T::ON {
                        t.op(Op::Lit { byte: b, cost });
                    }
                }
                o.crc = crc32_bz(o.crc, w.tail((w.total() - before) as usize));
                if o.left == 0 {
                    if !o.crc != o.want {
                        return Err(Error::Checksum("bzip2 block CRC"));
                    }
                    self.combined = self.combined.rotate_left(1) ^ !o.crc;
                    t.close(inp.bit_pos(), w.total());
                    self.spare = std::mem::take(&mut o.tt);
                    self.state = State::Block;
                }
            }
        }
        Ok(true)
    }
}
