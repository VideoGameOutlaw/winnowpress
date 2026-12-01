use super::lzma::{decode_chunk, Model};
use super::lzma_enc::{encode, Effort};
use super::{FOOTER_MAGIC, HEADER_MAGIC};
use crate::checksum::{crc32, crc64, Sha256};
use crate::error::{Error, Result};
use crate::io::{Input, Window};
use crate::parallel;
use crate::reader::Decode;
use crate::trace::{Op, Tracer};
use std::io::Read;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Check {
    None,
    Crc32,
    Crc64,
    Sha256,
}
impl Check {
    fn id(self) -> u8 {
        match self {
            Check::None => 0,
            Check::Crc32 => 1,
            Check::Crc64 => 4,
            Check::Sha256 => 10,
        }
    }
}

enum Hasher {
    None,
    Crc32(u32),
    Crc64(u64),
    Sha(Box<Sha256>),
}
impl Hasher {
    fn new(id: u8) -> Result<Hasher> {
        Ok(match id {
            0 => Hasher::None,
            1 => Hasher::Crc32(0),
            4 => Hasher::Crc64(0),
            10 => Hasher::Sha(Box::default()),
            _ => return Err(Error::Unsupported("XZ integrity check type")),
        })
    }
    fn update(&mut self, d: &[u8]) {
        match self {
            Hasher::None => {}
            Hasher::Crc32(c) => *c = crc32(*c, d),
            Hasher::Crc64(c) => *c = crc64(*c, d),
            Hasher::Sha(s) => s.update(d),
        }
    }
    fn bytes(&self) -> Vec<u8> {
        match self {
            Hasher::None => vec![],
            Hasher::Crc32(c) => c.to_le_bytes().to_vec(),
            Hasher::Crc64(c) => c.to_le_bytes().to_vec(),
            Hasher::Sha(s) => s.finish().to_vec(),
        }
    }
}

// ---------------------------------------------------------------- encoding

fn put_vli(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[derive(Clone, Debug)]
pub struct XzOptions {
    pub level: u32,
    pub check: Check,
    pub threads: usize,
    /// Input per XZ block; `0` picks three dictionaries, like `xz -T`.
    pub block: usize,
}
impl Default for XzOptions {
    fn default() -> Self {
        XzOptions {
            level: 6,
            check: Check::Crc64,
            threads: 1,
            block: 0,
        }
    }
}

/// `(dictionary log2, tree depth, nice length)` for levels 0..=9.
const LEVELS: [(u32, usize, usize); 10] = [
    (18, 4, 24),
    (20, 8, 32),
    (21, 16, 32),
    (22, 24, 48),
    (22, 32, 64),
    (23, 48, 96),
    (23, 64, 128),
    (24, 128, 192),
    (25, 256, 273),
    (26, 512, 273),
];

pub fn compress(data: &[u8], level: u32, threads: usize) -> Vec<u8> {
    compress_with(
        data,
        &XzOptions {
            level,
            threads,
            ..Default::default()
        },
    )
}

pub fn compress_with(data: &[u8], o: &XzOptions) -> Vec<u8> {
    let (dict_log, depth, nice) = LEVELS[o.level.min(9) as usize];
    let dict = 1usize << dict_log;
    let block = if o.block == 0 { 3 * dict } else { o.block };
    let flags = [0, o.check.id()];
    let mut out = HEADER_MAGIC.to_vec();
    out.extend_from_slice(&flags);
    out.extend_from_slice(&crc32(0, &flags).to_le_bytes());
    let jobs = data.len().div_ceil(block);
    let bodies = parallel::map(jobs, o.threads, |i| {
        let part = &data[i * block..data.len().min((i + 1) * block)];
        let mut h = Hasher::new(o.check.id()).expect("known check");
        h.update(part);
        (encode(part, dict, Effort { depth, nice }), part.len() as u64, h.bytes())
    });
    let mut index = vec![0u8];
    put_vli(&mut index, jobs as u64);
    for (body, n, check) in bodies {
        let mut head = vec![0u8, 0xC0];
        put_vli(&mut head, body.len() as u64);
        put_vli(&mut head, n);
        // LZMA2 filter, one property byte: the dictionary size code.
        head.extend_from_slice(&[0x21, 1, (dict_log as u8 - 12) * 2]);
        while !head.len().is_multiple_of(4) {
            head.push(0);
        }
        head[0] = (head.len() / 4) as u8;
        let c = crc32(0, &head);
        head.extend_from_slice(&c.to_le_bytes());
        put_vli(&mut index, (head.len() + body.len() + check.len()) as u64);
        put_vli(&mut index, n);
        out.extend(head);
        let pad = (4 - body.len() % 4) % 4;
        out.extend(body);
        out.resize(out.len() + pad, 0);
        out.extend(check);
    }
    while !index.len().is_multiple_of(4) {
        index.push(0);
    }
    let c = crc32(0, &index);
    index.extend_from_slice(&c.to_le_bytes());
    out.extend_from_slice(&index);
    let mut foot = ((index.len() / 4 - 1) as u32).to_le_bytes().to_vec();
    foot.extend_from_slice(&flags);
    out.extend_from_slice(&crc32(0, &foot).to_le_bytes());
    out.extend(foot);
    out.extend_from_slice(&FOOTER_MAGIC);
    out
}

// ---------------------------------------------------------------- decoding

struct Block {
    check: Hasher,
    start: u64,
    head: u64,
    produced: u64,
    packed: Option<u64>,
    unpacked: Option<u64>,
    model: Option<Model>,
    need_dict: bool,
    need_props: bool,
    origin: u64,
}

enum State {
    Header,
    Next,
    Chunk(Box<Block>),
}

/// Streaming XZ decoder: multiple blocks, concatenated streams, stream padding.
///
/// The index is verified by hash rather than stored, so memory does not grow
/// with the number of blocks.
pub struct Decoder {
    state: State,
    check: u8,
    streams: u64,
    max_window: u64,
    blocks: u64,
    sizes: Sha256,
    buf: Vec<u8>,
}

impl Decoder {
    pub fn new(max_window: u64) -> Self {
        Decoder {
            state: State::Header,
            check: 0,
            streams: 0,
            max_window,
            blocks: 0,
            sizes: Sha256::default(),
            buf: Vec::new(),
        }
    }

    fn vli<R: Read>(inp: &mut Input<R>, seen: &mut Vec<u8>) -> Result<u64> {
        let mut v = 0u64;
        for i in 0..9 {
            let b = inp.byte()?;
            seen.push(b);
            v |= ((b & 0x7F) as u64) << (7 * i);
            if b & 0x80 == 0 {
                if b == 0 && i > 0 {
                    break;
                }
                return Ok(v);
            }
        }
        Err(Error::Corrupt("XZ variable-length integer"))
    }

    fn header<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<bool> {
        if self.streams > 0 {
            // Padding between streams is a multiple of four zero bytes.
            let mut pad = 0u64;
            loop {
                if inp.at_end()? {
                    if !pad.is_multiple_of(4) {
                        return Err(Error::Corrupt("XZ stream padding"));
                    }
                    return Ok(false);
                }
                let b = inp.byte()?;
                if b != 0 {
                    if !pad.is_multiple_of(4) || b != HEADER_MAGIC[0] {
                        return Err(Error::Corrupt("XZ stream padding"));
                    }
                    break;
                }
                pad += 1;
            }
        } else if inp.byte()? != HEADER_MAGIC[0] {
            return Err(Error::Corrupt("XZ magic missing"));
        }
        t.open("xz stream header", inp.bit_pos() - 8, w.total());
        for &m in &HEADER_MAGIC[1..] {
            if inp.byte()? != m {
                return Err(Error::Corrupt("XZ magic missing"));
            }
        }
        let flags = [inp.byte()?, inp.byte()?];
        if inp.u32le()? != crc32(0, &flags) {
            return Err(Error::Checksum("XZ stream header"));
        }
        if flags[0] != 0 || flags[1] & 0xF0 != 0 {
            return Err(Error::Corrupt("reserved XZ stream flag set"));
        }
        self.check = flags[1];
        Hasher::new(self.check)?;
        if T::ON {
            let name = ["none", "CRC32", "", "", "CRC64", "", "", "", "", "", "SHA-256"][self.check as usize];
            t.field("integrity check", name.to_string());
        }
        t.close(inp.bit_pos(), w.total());
        self.blocks = 0;
        self.sizes = Sha256::default();
        self.state = State::Next;
        Ok(true)
    }

    fn block_header<R: Read, T: Tracer>(
        &mut self,
        inp: &mut Input<R>,
        w: &mut Window,
        size: u8,
        t: &mut T,
    ) -> Result<()> {
        let start = inp.byte_pos() - 1;
        t.open("xz block", start * 8, w.total());
        let real = (size as usize + 1) * 4;
        let mut head = vec![size];
        inp.read_into(&mut head, real - 1)?;
        let (body, crc) = head.split_at(real - 4);
        if crc32(0, body).to_le_bytes() != *crc {
            return Err(Error::Checksum("XZ block header"));
        }
        let flags = body[1];
        if flags & 0x3C != 0 {
            return Err(Error::Unsupported("reserved XZ block flag"));
        }
        if flags & 3 != 0 {
            return Err(Error::Unsupported("XZ filters other than LZMA2"));
        }
        let mut rest = Input::new(&body[2..]);
        let mut seen = vec![];
        let packed = if flags & 0x40 != 0 {
            Some(Self::vli(&mut rest, &mut seen)?)
        } else {
            None
        };
        let unpacked = if flags & 0x80 != 0 {
            Some(Self::vli(&mut rest, &mut seen)?)
        } else {
            None
        };
        if Self::vli(&mut rest, &mut seen)? != 0x21 {
            return Err(Error::Unsupported("XZ filters other than LZMA2"));
        }
        if Self::vli(&mut rest, &mut seen)? != 1 {
            return Err(Error::Corrupt("LZMA2 properties size"));
        }
        let code = rest.byte()?;
        if code > 40 {
            return Err(Error::Corrupt("LZMA2 dictionary size code"));
        }
        let dict = if code == 40 {
            u32::MAX as u64
        } else {
            (2 | (code & 1) as u64) << (code / 2 + 11)
        };
        if dict > self.max_window {
            return Err(Error::Limit("XZ dictionary size"));
        }
        while !rest.at_end()? {
            if rest.byte()? != 0 {
                return Err(Error::Corrupt("XZ block header padding"));
            }
        }
        w.begin(dict as usize);
        if T::ON {
            t.field("dictionary", dict.to_string());
            if let Some(n) = packed {
                t.field("compressed size", n.to_string());
            }
            if let Some(n) = unpacked {
                t.field("uncompressed size", n.to_string());
            }
        }
        self.state = State::Chunk(Box::new(Block {
            check: Hasher::new(self.check)?,
            start,
            head: real as u64,
            produced: 0,
            packed,
            unpacked,
            model: None,
            need_dict: true,
            need_props: true,
            origin: w.total(),
        }));
        Ok(())
    }

    fn block_end<R: Read>(&mut self, inp: &mut Input<R>, b: &Block) -> Result<()> {
        let packed = inp.byte_pos() - b.start - b.head;
        if b.packed.is_some_and(|n| n != packed) || b.unpacked.is_some_and(|n| n != b.produced) {
            return Err(Error::Corrupt("XZ block sizes do not match the block header"));
        }
        for _ in 0..(4 - packed % 4) % 4 {
            if inp.byte()? != 0 {
                return Err(Error::Corrupt("XZ block padding"));
            }
        }
        let want = b.check.bytes();
        let mut got = vec![];
        inp.read_into(&mut got, want.len())?;
        if want != got {
            return Err(Error::Checksum("XZ block"));
        }
        self.blocks += 1;
        self.sizes.update(&(b.head + packed + want.len() as u64).to_le_bytes());
        self.sizes.update(&b.produced.to_le_bytes());
        Ok(())
    }

    fn index<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<()> {
        let start = inp.byte_pos() - 1;
        t.open("xz index", start * 8, w.total());
        let mut crc = crc32(0, &[0]);
        let mut seen = vec![];
        let count = Self::vli(inp, &mut seen)?;
        if count != self.blocks {
            return Err(Error::Corrupt("XZ index block count"));
        }
        let mut sizes = Sha256::default();
        for _ in 0..count {
            let a = Self::vli(inp, &mut seen)?;
            let b = Self::vli(inp, &mut seen)?;
            crc = crc32(crc, &seen);
            seen.clear();
            sizes.update(&a.to_le_bytes());
            sizes.update(&b.to_le_bytes());
        }
        if sizes.finish() != self.sizes.finish() {
            return Err(Error::Corrupt("XZ index sizes"));
        }
        while !(inp.byte_pos() - start).is_multiple_of(4) {
            let b = inp.byte()?;
            if b != 0 {
                return Err(Error::Corrupt("XZ index padding"));
            }
            seen.push(b);
        }
        crc = crc32(crc, &seen);
        if inp.u32le()? != crc {
            return Err(Error::Checksum("XZ index"));
        }
        if T::ON {
            t.field("blocks", count.to_string());
        }
        t.close(inp.bit_pos(), w.total());
        let size = inp.byte_pos() - start;
        t.open("xz stream footer", inp.bit_pos(), w.total());
        let want = inp.u32le()?;
        let mut foot = vec![];
        inp.read_into(&mut foot, 6)?;
        if crc32(0, &foot) != want {
            return Err(Error::Checksum("XZ stream footer"));
        }
        let back = (u32::from_le_bytes([foot[0], foot[1], foot[2], foot[3]]) as u64 + 1) * 4;
        if back != size || foot[4] != 0 || foot[5] != self.check {
            return Err(Error::Corrupt("XZ stream footer does not match"));
        }
        if [inp.byte()?, inp.byte()?] != FOOTER_MAGIC {
            return Err(Error::Corrupt("XZ footer magic"));
        }
        t.close(inp.bit_pos(), w.total());
        self.streams += 1;
        self.state = State::Header;
        Ok(())
    }

    /// Decodes one LZMA2 chunk; returns true at the end marker.
    fn chunk<R: Read, T: Tracer>(
        buf: &mut Vec<u8>,
        b: &mut Block,
        inp: &mut Input<R>,
        w: &mut Window,
        t: &mut T,
    ) -> Result<bool> {
        let at = inp.bit_pos();
        let c = inp.byte()?;
        if c == 0 {
            return Ok(true);
        }
        let before = w.total();
        let reset_dict = c == 1 || c >= 0xE0;
        if reset_dict {
            w.cut();
            b.origin = before;
            b.need_dict = false;
            b.need_props = true;
        } else if b.need_dict {
            return Err(Error::Corrupt("first LZMA2 chunk does not reset the dictionary"));
        }
        if c < 0x80 {
            if c > 2 {
                return Err(Error::Corrupt("LZMA2 control byte"));
            }
            t.open("uncompressed chunk", at, before);
            let n = u16::from_be_bytes([inp.byte()?, inp.byte()?]) as usize + 1;
            w.read_from(inp, n)?;
            // The format keeps the model across raw chunks unless a reset follows.
            if T::ON {
                t.op(Op::Raw {
                    len: n as u32,
                    cost: 8.0 * n as f32,
                });
                t.field("dictionary reset", reset_dict.to_string());
            }
        } else {
            t.open("LZMA chunk", at, before);
            let n = ((c & 31) as usize) << 16 | (inp.byte()? as usize) << 8 | inp.byte()? as usize;
            let n = n + 1;
            let packed = u16::from_be_bytes([inp.byte()?, inp.byte()?]) as usize + 1;
            let reset = c >> 5 & 3;
            if reset >= 2 {
                let p = inp.byte()? as u32;
                let (lc, lp, pb) = (p % 9, p / 9 % 5, p / 45);
                if p >= 225 || lc + lp > 4 {
                    return Err(Error::Corrupt("LZMA properties"));
                }
                b.model = Some(Model::new(lc, lp, pb));
                b.need_props = false;
            } else if b.need_props {
                return Err(Error::Corrupt("LZMA2 chunk needs new properties"));
            } else if reset == 1 {
                if let Some(m) = &b.model {
                    b.model = Some(Model::new(m.lc, m.lp, m.pb));
                }
            }
            buf.clear();
            inp.read_into(buf, packed)?;
            let m = b
                .model
                .as_mut()
                .ok_or(Error::Corrupt("LZMA2 chunk needs new properties"))?;
            if T::ON {
                t.field(
                    "reset",
                    ["none", "state", "state and properties", "everything"][reset as usize].to_string(),
                );
                t.field("lc lp pb", format!("{} {} {}", m.lc, m.lp, m.pb));
                t.field("compressed", packed.to_string());
                t.field("decoded", n.to_string());
            }
            decode_chunk(m, buf, n, w, b.origin, t)?;
        }
        let fresh = w.tail((w.total() - before) as usize);
        b.check.update(fresh);
        b.produced += fresh.len() as u64;
        t.close(inp.bit_pos(), w.total());
        Ok(false)
    }
}

impl Decode for Decoder {
    fn step<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<bool> {
        match std::mem::replace(&mut self.state, State::Header) {
            State::Header => return self.header(inp, w, t),
            State::Next => match inp.byte()? {
                0 => self.index(inp, w, t)?,
                size => self.block_header(inp, w, size, t)?,
            },
            State::Chunk(mut b) => {
                if Self::chunk(&mut self.buf, &mut b, inp, w, t)? {
                    self.block_end(inp, &b)?;
                    t.close(inp.bit_pos(), w.total());
                    self.state = State::Next;
                } else {
                    self.state = State::Chunk(b);
                }
            }
        }
        Ok(true)
    }
}
