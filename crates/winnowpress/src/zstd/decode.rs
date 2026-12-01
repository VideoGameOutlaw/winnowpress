use super::dict::Dictionary;
use super::fse::{read_counts, Back, Table};
use super::huf::{self, read_tree};
use super::{push_rep, BLOCK_MAX, LL, LL_DEFAULT, MAGIC, ML, ML_DEFAULT, OF_DEFAULT};
use crate::checksum::Xxh64;
use crate::error::{Error, Result};
use crate::io::{Input, Window};
use crate::reader::Decode;
use crate::trace::{length_rows, Op, Tracer};
use std::io::Read;

struct Frame {
    window: u64,
    block_max: usize,
    content: Option<u64>,
    checksum: Option<Xxh64>,
    produced: u64,
    dict_len: u64,
    reps: [u32; 3],
    huf: Option<huf::Decode>,
    /// Tables a block may repeat: literal lengths, offsets, match lengths.
    fse: [Option<Table>; 3],
}

/// Streaming Zstandard decoder: concatenated and skippable frames, dictionaries.
pub struct Decoder {
    max_window: u64,
    dict: Option<Dictionary>,
    frame: Option<Box<Frame>>,
    frames: u64,
    block: Vec<u8>,
    lits: Vec<u8>,
}

impl Decoder {
    pub fn new(max_window: u64, dict: &[u8]) -> Result<Self> {
        let dict = if dict.is_empty() {
            None
        } else {
            Some(Dictionary::parse(dict)?)
        };
        Ok(Decoder {
            max_window,
            dict,
            frame: None,
            frames: 0,
            block: Vec::new(),
            lits: Vec::new(),
        })
    }

    fn header<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<()> {
        let at = inp.bit_pos();
        let magic = inp.u32le()?;
        if magic & 0xFFFF_FFF0 == 0x184D_2A50 {
            t.open("skippable frame", at, w.total());
            let n = inp.u32le()?;
            inp.skip(n as u64)?;
            if T::ON {
                t.field("size", n.to_string());
            }
            t.close(inp.bit_pos(), w.total());
            self.frames += 1;
            return Ok(());
        }
        if magic != MAGIC {
            return Err(Error::Corrupt("Zstandard magic missing"));
        }
        t.open("zstd frame header", at, w.total());
        let d = inp.byte()?;
        if d & 8 != 0 {
            return Err(Error::Corrupt("reserved Zstandard frame bit set"));
        }
        let single = d & 32 != 0;
        let mut window = 0u64;
        if !single {
            let b = inp.byte()? as u64;
            let base = 1u64 << (10 + (b >> 3));
            window = base + base / 8 * (b & 7);
        }
        let id = match d & 3 {
            0 => 0,
            1 => inp.byte()? as u32,
            2 => inp.u16le()? as u32,
            _ => inp.u32le()?,
        };
        let content = match (d >> 6, single) {
            (0, false) => None,
            (0, true) => Some(inp.byte()? as u64),
            (1, _) => Some(inp.u16le()? as u64 + 256),
            (2, _) => Some(inp.u32le()? as u64),
            _ => Some(inp.u64le()?),
        };
        if single {
            window = content.unwrap_or(0);
        }
        if window > self.max_window {
            return Err(Error::Limit("Zstandard window size"));
        }
        if id != 0 && self.dict.as_ref().is_none_or(|x| x.id != id) {
            return Err(Error::Dictionary(
                "the Zstandard frame names a dictionary that was not supplied",
            ));
        }
        let dict_len = self.dict.as_ref().map_or(0, |x| x.content.len());
        w.begin(window as usize + dict_len);
        let mut f = Frame {
            window,
            block_max: (window as usize).clamp(1, BLOCK_MAX),
            content,
            checksum: (d & 4 != 0).then(Xxh64::default),
            produced: 0,
            dict_len: dict_len as u64,
            reps: [1, 4, 8],
            huf: None,
            fse: [None, None, None],
        };
        if let Some(x) = &self.dict {
            w.preload(&x.content);
            f.reps = x.reps;
            f.huf = x.huf.clone();
            f.fse = x.fse.clone();
        }
        if T::ON {
            t.field("window", window.to_string());
            t.field("single segment", single.to_string());
            t.field("content size", content.map_or("unknown".into(), |n| n.to_string()));
            t.field("dictionary", id.to_string());
            t.field("checksum", (d & 4 != 0).to_string());
        }
        t.close(inp.bit_pos(), w.total());
        self.frame = Some(Box::new(f));
        Ok(())
    }

    fn literals<'a, T: Tracer>(
        f: &mut Frame,
        d: &'a [u8],
        out: &mut Vec<u8>,
        costs: &mut [f32; 256],
        t: &mut T,
    ) -> Result<&'a [u8]> {
        let short = || Error::Corrupt("literals section ends early");
        out.clear();
        let b = *d.first().ok_or_else(short)? as usize;
        let (kind, fmt) = (b & 3, b >> 2 & 3);
        let le = |n: usize| -> Result<u64> {
            Ok(d.get(..n)
                .ok_or_else(short)?
                .iter()
                .rev()
                .fold(0u64, |v, &x| v << 8 | x as u64))
        };
        if kind < 2 {
            let (n, used) = match fmt {
                0 | 2 => (b >> 3, 1),
                1 => ((le(2)? >> 4) as usize, 2),
                _ => ((le(3)? >> 4) as usize, 3),
            };
            if n > f.block_max {
                return Err(Error::Corrupt("more literals than a block may hold"));
            }
            let rest = &d[used..];
            if T::ON {
                t.field("literals", format!("{n} {}", ["raw", "RLE"][kind]));
            }
            if kind == 0 {
                out.extend_from_slice(rest.get(..n).ok_or_else(short)?);
                return Ok(&rest[n..]);
            }
            let v = *rest.first().ok_or_else(short)?;
            out.resize(n, v);
            if T::ON {
                *costs = [8.0 / n.max(1) as f32; 256];
            }
            return Ok(&rest[1..]);
        }
        let (head, bits) = [(3, 10), (3, 10), (4, 14), (5, 18)][fmt];
        let v = le(head)? >> 4;
        let n = (v & ((1 << bits) - 1)) as usize;
        let packed = (v >> bits & ((1 << bits) - 1)) as usize;
        if n > f.block_max {
            return Err(Error::Corrupt("more literals than a block may hold"));
        }
        let mut body = d.get(head..head + packed).ok_or_else(short)?;
        let rest = &d[head + packed..];
        if kind == 2 {
            let (tree, used) = read_tree(body)?;
            body = &body[used..];
            if T::ON {
                t.table("literal Huffman", true, tree.log, length_rows(&tree.lens));
            }
            f.huf = Some(tree);
        }
        let h = f
            .huf
            .as_ref()
            .ok_or(Error::Corrupt("treeless literals without an earlier tree"))?;
        if T::ON {
            let streams = if fmt == 0 { 1 } else { 4 };
            let how = if kind == 2 { "Huffman" } else { "treeless Huffman" };
            t.field("literals", format!("{n} {how}, {streams} streams, {packed} bytes"));
            for (c, &l) in costs.iter_mut().zip(&h.lens) {
                *c = l as f32;
            }
        }
        if fmt == 0 {
            h.stream(body, n, out)?;
            return Ok(rest);
        }
        if body.len() < 6 || n < 6 {
            return Err(Error::Corrupt("four-stream literals too short"));
        }
        let size = |i: usize| body[i * 2] as usize | (body[i * 2 + 1] as usize) << 8;
        let each = n.div_ceil(4);
        let mut p = 6;
        for i in 0..4 {
            let end = if i < 3 { p + size(i) } else { body.len() };
            let count = if i < 3 {
                each
            } else {
                n.checked_sub(3 * each).ok_or_else(short)?
            };
            h.stream(body.get(p..end).ok_or_else(short)?, count, out)?;
            p = end;
        }
        Ok(rest)
    }

    /// Reads one of the three sequence tables. `which`: 0 LL, 1 offset, 2 ML.
    fn table<T: Tracer>(f: &mut Frame, which: usize, mode: u8, d: &mut &[u8], t: &mut T) -> Result<()> {
        let names = ["literal lengths", "offsets", "match lengths"];
        let (default, log, max_log, max_sym): (&[i16], u32, u32, usize) = match which {
            0 => (&LL_DEFAULT, 6, 9, 35),
            1 => (&OF_DEFAULT, 5, 8, 31),
            _ => (&ML_DEFAULT, 6, 9, 52),
        };
        let table = match mode {
            0 => Table::new(default, log),
            1 => {
                let s = *d.first().ok_or(Error::Corrupt("sequence table ends early"))?;
                if s as usize > max_sym {
                    return Err(Error::Corrupt("sequence code out of range"));
                }
                *d = &d[1..];
                Table::rle(s)
            }
            2 => {
                let (counts, log, used) = read_counts(d, max_sym, max_log)?;
                *d = &d[used..];
                Table::new(&counts, log)
            }
            _ => {
                if f.fse[which].is_none() {
                    return Err(Error::Corrupt("repeated sequence table without an earlier one"));
                }
                return Ok(());
            }
        };
        if T::ON {
            let rows = table
                .counts
                .iter()
                .enumerate()
                .filter(|(_, &c)| c != 0)
                .map(|(i, &c)| (i as u32, c as i32));
            t.table(names[which], false, table.log, rows.collect());
        }
        f.fse[which] = Some(table);
        Ok(())
    }

    fn compressed<T: Tracer>(f: &mut Frame, d: &[u8], lits: &mut Vec<u8>, w: &mut Window, t: &mut T) -> Result<()> {
        let mut costs = [8.0f32; 256];
        let mut d = Self::literals(f, d, lits, &mut costs, t)?;
        let short = || Error::Corrupt("sequences section ends early");
        let b0 = *d.first().ok_or_else(short)? as usize;
        let (n, used) = match b0 {
            0..=127 => (b0, 1),
            128..=254 => ((b0 - 128) << 8 | *d.get(1).ok_or_else(short)? as usize, 2),
            _ => {
                let x = d.get(1..3).ok_or_else(short)?;
                ((x[0] as usize | (x[1] as usize) << 8) + 0x7F00, 3)
            }
        };
        d = &d[used..];
        if T::ON {
            t.field("sequences", n.to_string());
        }
        let block_end = w.total() + f.block_max as u64;
        let mut at = 0;
        let put = |w: &mut Window, t: &mut T, part: &[u8]| {
            w.extend(part);
            if T::ON {
                for &b in part {
                    t.op(Op::Lit {
                        byte: b,
                        cost: costs[b as usize],
                    });
                }
            }
        };
        if n > 0 {
            let modes = *d.first().ok_or_else(short)?;
            d = &d[1..];
            if modes & 3 != 0 {
                return Err(Error::Corrupt("reserved sequence mode bits set"));
            }
            if T::ON {
                let m = |i: u8| ["predefined", "RLE", "FSE", "repeat"][(modes >> i & 3) as usize];
                t.field("table modes", format!("LL {}, OF {}, ML {}", m(6), m(4), m(2)));
            }
            Self::table(f, 0, modes >> 6, &mut d, t)?;
            Self::table(f, 1, modes >> 4 & 3, &mut d, t)?;
            Self::table(f, 2, modes >> 2 & 3, &mut d, t)?;
            let Frame {
                fse: [Some(ll), Some(of), Some(ml)],
                reps,
                produced,
                window,
                dict_len,
                ..
            } = f
            else {
                return Err(Error::Corrupt("missing sequence table"));
            };
            let mut r = Back::new(d)?;
            let mut s = [
                r.read(ll.log) as usize,
                r.read(of.log) as usize,
                r.read(ml.log) as usize,
            ];
            let mut bits_before = r.left() + (ll.log + of.log + ml.log) as i64;
            for i in 0..n {
                let (lc, oc, mc) = (ll.cells[s[0]], of.cells[s[1]], ml.cells[s[2]]);
                let value = (1u64 << oc.sym) + r.read(oc.sym as u32);
                let (mbase, mbits) = ML[mc.sym as usize];
                let len = mbase as usize + r.read(mbits as u32) as usize;
                let (lbase, lbits) = LL[lc.sym as usize];
                let run = lbase as usize + r.read(lbits as u32) as usize;
                if i + 1 < n {
                    s[0] = lc.base as usize + r.read(lc.bits as u32) as usize;
                    s[2] = mc.base as usize + r.read(mc.bits as u32) as usize;
                    s[1] = oc.base as usize + r.read(oc.bits as u32) as usize;
                }
                if r.left() < 0 {
                    return Err(Error::Corrupt("sequence bitstream ends early"));
                }
                let off = if value > 3 {
                    u32::try_from(value - 3).map_err(|_| Error::Corrupt("offset too large"))?
                } else {
                    let k = value as usize - 1 + usize::from(run == 0);
                    if k == 3 {
                        reps[0].wrapping_sub(1)
                    } else {
                        reps[k]
                    }
                };
                if off == 0 {
                    return Err(Error::Corrupt("repeat offset of zero"));
                }
                push_rep(reps, run as u32, value.min(4) as u32, off);
                let lit = lits
                    .get(at..at + run)
                    .ok_or(Error::Corrupt("sequence uses more literals than exist"))?;
                at += run;
                if w.total() + (run + len) as u64 > block_end {
                    return Err(Error::Corrupt("block decodes to more than its maximum size"));
                }
                put(w, t, lit);
                *produced += run as u64;
                let reach = if *produced <= *window {
                    *produced + *dict_len
                } else {
                    *window
                };
                if off as u64 > reach {
                    return Err(Error::Corrupt("match offset outside the window"));
                }
                w.copy(off as usize, len)?;
                *produced += len as u64;
                if T::ON {
                    let cost = (bits_before - r.left()) as f32;
                    bits_before = r.left();
                    t.op(Op::Match {
                        len: len as u32,
                        dist: off,
                        rep: value <= 3,
                        cost,
                    });
                }
            }
            if r.left() != 0 {
                return Err(Error::Corrupt("sequence bitstream has bits left over"));
            }
        } else if !d.is_empty() {
            return Err(Error::Corrupt("bytes after an empty sequences section"));
        }
        let tail = &lits[at..];
        if w.total() + tail.len() as u64 > block_end {
            return Err(Error::Corrupt("block decodes to more than its maximum size"));
        }
        put(w, t, tail);
        f.produced += tail.len() as u64;
        Ok(())
    }
}

impl Decode for Decoder {
    fn step<R: Read, T: Tracer>(&mut self, inp: &mut Input<R>, w: &mut Window, t: &mut T) -> Result<bool> {
        let Some(f) = &mut self.frame else {
            if self.frames > 0 && inp.at_end()? {
                return Ok(false);
            }
            self.header(inp, w, t)?;
            return Ok(true);
        };
        let at = inp.bit_pos();
        let h = inp.byte()? as usize | (inp.byte()? as usize) << 8 | (inp.byte()? as usize) << 16;
        let (last, kind, size) = (h & 1 == 1, h >> 1 & 3, h >> 3);
        let before = w.total();
        if size > f.block_max {
            return Err(Error::Corrupt("block larger than the frame allows"));
        }
        match kind {
            0 => {
                t.open("raw block", at, before);
                w.read_from(inp, size)?;
                f.produced += size as u64;
                if T::ON && size > 0 {
                    t.op(Op::Raw {
                        len: size as u32,
                        cost: 8.0 * size as f32,
                    });
                }
            }
            1 => {
                t.open("RLE block", at, before);
                let b = inp.byte()?;
                w.fill(b, size);
                f.produced += size as u64;
                if T::ON && size > 0 {
                    t.op(Op::Raw {
                        len: size as u32,
                        cost: 8.0,
                    });
                }
            }
            2 => {
                t.open("compressed block", at, before);
                self.block.clear();
                inp.read_into(&mut self.block, size)?;
                Self::compressed(f, &self.block, &mut self.lits, w, t)?;
            }
            _ => return Err(Error::Corrupt("reserved Zstandard block type")),
        }
        if T::ON {
            t.field("size", size.to_string());
            t.field("last", last.to_string());
        }
        let made = (w.total() - before) as usize;
        if let Some(c) = &mut f.checksum {
            c.update(w.tail(made));
        }
        if f.content.is_some_and(|n| f.produced > n || (last && f.produced != n)) {
            return Err(Error::Corrupt("content size does not match"));
        }
        t.close(inp.bit_pos(), w.total());
        if last {
            if let Some(c) = &f.checksum {
                t.open("zstd checksum", inp.bit_pos(), w.total());
                if inp.u32le()? != c.finish() as u32 {
                    return Err(Error::Checksum("Zstandard content"));
                }
                t.close(inp.bit_pos(), w.total());
            }
            self.frame = None;
            self.frames += 1;
        }
        Ok(true)
    }
}
