//! Observation hooks. Decoders are generic over a [`Tracer`]; with [`NoTrace`]
//! every hook compiles away, so inspection costs normal decoding nothing.

/// One step of the reconstruction, with its cost in bits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Lit {
        byte: u8,
        cost: f32,
    },
    Match {
        len: u32,
        dist: u32,
        rep: bool,
        cost: f32,
    },
    /// Output that is not a literal or match (stored blocks, runs, entropy-coded
    /// bytes of the block-sorting and context-mixing formats).
    Raw {
        len: u32,
        cost: f32,
    },
}

/// A structural element of the compressed stream.
#[derive(Clone, Debug)]
pub struct Section {
    pub depth: u8,
    pub kind: &'static str,
    pub bit_start: u64,
    pub bit_end: u64,
    pub out_start: u64,
    pub out_end: u64,
    pub fields: Vec<(&'static str, String)>,
}

/// A prefix code or probability table met in the stream.
#[derive(Clone, Debug)]
pub struct Table {
    pub section: usize,
    pub name: &'static str,
    /// `(symbol, code length or normalized count)`
    pub rows: Vec<(u32, i32)>,
    /// `true` for Huffman code lengths, `false` for FSE counts.
    pub huffman: bool,
    /// log2 of the table size for FSE, longest code for Huffman.
    pub log: u32,
}

pub trait Tracer {
    const ON: bool;
    fn op(&mut self, _op: Op) {}
    fn open(&mut self, _kind: &'static str, _bit: u64, _out: u64) {}
    fn field(&mut self, _name: &'static str, _v: String) {}
    fn table(&mut self, _name: &'static str, _huffman: bool, _log: u32, _rows: Vec<(u32, i32)>) {}
    fn close(&mut self, _bit: u64, _out: u64) {}
}

pub struct NoTrace;
impl Tracer for NoTrace {
    const ON: bool = false;
}

/// Records everything, up to a cap on operations.
pub struct Recorder {
    pub ops: Vec<Op>,
    pub sections: Vec<Section>,
    pub tables: Vec<Table>,
    pub truncated: bool,
    stack: Vec<usize>,
    max_ops: usize,
}
impl Recorder {
    pub fn new(max_ops: usize) -> Self {
        Recorder {
            ops: vec![],
            sections: vec![],
            tables: vec![],
            truncated: false,
            stack: vec![],
            max_ops,
        }
    }
    /// Bits charged to each output byte; a match spreads its cost evenly.
    pub fn bit_costs(&self) -> Vec<f32> {
        let mut v = Vec::new();
        for op in &self.ops {
            match *op {
                Op::Lit { cost, .. } => v.push(cost),
                Op::Match { len, cost, .. } | Op::Raw { len, cost } => {
                    v.resize(v.len() + len as usize, cost / len.max(1) as f32)
                }
            }
        }
        v
    }
}
impl Tracer for Recorder {
    const ON: bool = true;
    fn op(&mut self, op: Op) {
        if self.ops.len() < self.max_ops {
            self.ops.push(op);
        } else {
            self.truncated = true;
        }
    }
    fn open(&mut self, kind: &'static str, bit: u64, out: u64) {
        if self.sections.len() >= 100_000 {
            self.truncated = true;
            self.stack.push(usize::MAX);
            return;
        }
        self.stack.push(self.sections.len());
        self.sections.push(Section {
            depth: self.stack.len() as u8 - 1,
            kind,
            bit_start: bit,
            bit_end: bit,
            out_start: out,
            out_end: out,
            fields: vec![],
        });
    }
    fn field(&mut self, name: &'static str, v: String) {
        if let Some(s) = self.stack.last().and_then(|&i| self.sections.get_mut(i)) {
            s.fields.push((name, v));
        }
    }
    fn table(&mut self, name: &'static str, huffman: bool, log: u32, rows: Vec<(u32, i32)>) {
        if let Some(&section) = self.stack.last() {
            if section != usize::MAX && self.tables.len() < 4096 {
                self.tables.push(Table {
                    section,
                    name,
                    rows,
                    huffman,
                    log,
                });
            }
        }
    }
    fn close(&mut self, bit: u64, out: u64) {
        if let Some(s) = self.stack.pop().and_then(|i| self.sections.get_mut(i)) {
            s.bit_end = bit;
            s.out_end = out;
        }
    }
}

/// Rows for a Huffman length table, skipping unused symbols.
pub fn length_rows(lens: &[u8]) -> Vec<(u32, i32)> {
    lens.iter()
        .enumerate()
        .filter(|(_, &l)| l > 0)
        .map(|(i, &l)| (i as u32, l as i32))
        .collect()
}
