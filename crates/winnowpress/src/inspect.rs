//! Block-by-block anatomy of a compressed stream, as text or JSON.

use crate::error::{Error, Result};
use crate::reader::{Format, Limits, Reader};
use crate::trace::{Op, Recorder};
use std::fmt::Write;

/// Everything learned from decoding a stream once.
pub struct Anatomy {
    pub format: Format,
    pub packed: usize,
    pub output: Vec<u8>,
    pub record: Recorder,
    /// Set when decoding stopped early; earlier parts are still reported.
    pub error: Option<Error>,
}

/// Decodes `data` while recording up to `max_ops` literals and matches.
pub fn inspect(format: Format, data: &[u8], limits: &Limits, dict: &[u8], max_ops: usize) -> Result<Anatomy> {
    let mut r = Reader::with(data, format, limits.clone(), dict, Recorder::new(max_ops))?;
    let mut output = Vec::new();
    let error = r.drain_into(&mut output).err();
    Ok(Anatomy {
        format,
        packed: data.len(),
        output,
        record: r.into_tracer(),
        error,
    })
}

/// Escapes a string for JSON.
pub fn json_string(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Totals over all recorded operations.
#[derive(Default, Debug, Clone, Copy)]
pub struct Summary {
    pub literals: u64,
    pub literal_bits: f64,
    pub matches: u64,
    pub match_bytes: u64,
    pub match_bits: f64,
    pub repeats: u64,
    pub other_bytes: u64,
    pub other_bits: f64,
}

impl Anatomy {
    pub fn summary(&self) -> Summary {
        let mut s = Summary::default();
        for op in &self.record.ops {
            match *op {
                Op::Lit { cost, .. } => {
                    s.literals += 1;
                    s.literal_bits += cost as f64;
                }
                Op::Match { len, rep, cost, .. } => {
                    s.matches += 1;
                    s.match_bytes += len as u64;
                    s.match_bits += cost as f64;
                    s.repeats += rep as u64;
                }
                Op::Raw { len, cost } => {
                    s.other_bytes += len as u64;
                    s.other_bits += cost as f64;
                }
            }
        }
        s
    }

    pub fn text(&self) -> String {
        let mut o = String::new();
        let pct = 100.0 * self.packed as f64 / self.output.len().max(1) as f64;
        let _ = writeln!(
            o,
            "{}: {} -> {} bytes ({pct:.2}%)",
            self.format.name(),
            self.output.len(),
            self.packed
        );
        for (i, s) in self.record.sections.iter().enumerate() {
            let _ = write!(
                o,
                "{:indent$}{} [bits {}..{}, output {}..{}]",
                "",
                s.kind,
                s.bit_start,
                s.bit_end,
                s.out_start,
                s.out_end,
                indent = 2 + 2 * s.depth as usize
            );
            for (k, v) in &s.fields {
                let _ = write!(o, " {k}={v}");
            }
            o.push('\n');
            for t in self.record.tables.iter().filter(|t| t.section == i) {
                let kind = if t.huffman { "Huffman" } else { "FSE" };
                let _ = write!(o, "{:indent$}{kind} table, {}, log {}:", "", t.name, t.log, indent = 6);
                for (sym, v) in &t.rows {
                    let _ = write!(o, " {sym}:{v}");
                }
                o.push('\n');
            }
        }
        let s = self.summary();
        let _ = writeln!(o, "  literals: {} ({:.0} bits)", s.literals, s.literal_bits);
        let _ = writeln!(
            o,
            "  matches: {} covering {} bytes ({:.0} bits), {} at a repeated offset",
            s.matches, s.match_bytes, s.match_bits, s.repeats
        );
        if s.other_bytes > 0 {
            let _ = writeln!(o, "  stored or run bytes: {} ({:.0} bits)", s.other_bytes, s.other_bits);
        }
        if self.record.truncated {
            o.push_str("  (recording stopped at its limit)\n");
        }
        if let Some(e) = &self.error {
            let _ = writeln!(o, "  stopped: {e}");
        }
        o
    }

    /// Machine-readable form. Operations are arrays to keep it small:
    /// `[0, byte, bits]`, `[1, length, distance, repeated, bits]`, `[2, length, bits]`.
    pub fn json(&self, with_ops: bool) -> String {
        let mut o = String::new();
        let _ = write!(
            o,
            "{{\"format\":\"{}\",\"packed\":{},\"size\":{}",
            self.format.name(),
            self.packed,
            self.output.len()
        );
        match &self.error {
            Some(e) => {
                let _ = write!(o, ",\"error\":{}", json_string(&e.to_string()));
            }
            None => o.push_str(",\"error\":null"),
        }
        let _ = write!(o, ",\"truncated\":{}", self.record.truncated);
        let s = self.summary();
        let _ = write!(
            o,
            ",\"summary\":{{\"literals\":{},\"literalBits\":{:.2},\"matches\":{},\"matchBytes\":{},\"matchBits\":{:.2},\"repeats\":{},\"otherBytes\":{},\"otherBits\":{:.2}}}",
            s.literals, s.literal_bits, s.matches, s.match_bytes, s.match_bits, s.repeats, s.other_bytes, s.other_bits
        );
        o.push_str(",\"sections\":[");
        for (i, s) in self.record.sections.iter().enumerate() {
            let _ = write!(
                o,
                "{}{{\"depth\":{},\"kind\":{},\"bits\":[{},{}],\"output\":[{},{}],\"fields\":[",
                if i > 0 { "," } else { "" },
                s.depth,
                json_string(s.kind),
                s.bit_start,
                s.bit_end,
                s.out_start,
                s.out_end
            );
            for (j, (k, v)) in s.fields.iter().enumerate() {
                let _ = write!(
                    o,
                    "{}[{},{}]",
                    if j > 0 { "," } else { "" },
                    json_string(k),
                    json_string(v)
                );
            }
            o.push_str("]}");
        }
        o.push_str("],\"tables\":[");
        for (i, t) in self.record.tables.iter().enumerate() {
            let _ = write!(
                o,
                "{}{{\"section\":{},\"name\":{},\"type\":\"{}\",\"log\":{},\"rows\":[",
                if i > 0 { "," } else { "" },
                t.section,
                json_string(t.name),
                if t.huffman { "huffman" } else { "fse" },
                t.log
            );
            for (j, (s, v)) in t.rows.iter().enumerate() {
                let _ = write!(o, "{}[{s},{v}]", if j > 0 { "," } else { "" });
            }
            o.push_str("]}");
        }
        o.push(']');
        if with_ops {
            o.push_str(",\"ops\":[");
            for (i, op) in self.record.ops.iter().enumerate() {
                if i > 0 {
                    o.push(',');
                }
                let _ = match *op {
                    Op::Lit { byte, cost } => write!(o, "[0,{byte},{cost:.2}]"),
                    Op::Match { len, dist, rep, cost } => write!(o, "[1,{len},{dist},{},{cost:.2}]", rep as u8),
                    Op::Raw { len, cost } => write!(o, "[2,{len},{cost:.2}]"),
                };
            }
            o.push(']');
        }
        o.push('}');
        o
    }
}
