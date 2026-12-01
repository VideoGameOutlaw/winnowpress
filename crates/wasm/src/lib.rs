//! The browser binding: plain C exports over buffers owned by this side.
//!
//! JavaScript asks for an input buffer, fills it through the exported memory,
//! calls one function, and reads one of two output buffers. No raw pointer is
//! ever dereferenced here; addresses only travel outward.

use std::sync::Mutex;
use winnowpress::inspect::{inspect, Anatomy};
use winnowpress::{compress, default_level, max_level, Format, Limits};

struct Buffers {
    input: Vec<u8>,
    output: Vec<u8>,
    decoded: Vec<u8>,
}

static STATE: Mutex<Buffers> = Mutex::new(Buffers {
    input: Vec::new(),
    output: Vec::new(),
    decoded: Vec::new(),
});

const MAX_OPS: usize = 200_000;
const MAX_DECODED: u64 = 4 << 20;

fn state() -> std::sync::MutexGuard<'static, Buffers> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Resizes the input buffer and returns its address.
#[no_mangle]
pub extern "C" fn input_reserve(n: usize) -> *const u8 {
    let mut s = state();
    s.input.clear();
    s.input.resize(n, 0);
    s.input.as_ptr()
}
#[no_mangle]
pub extern "C" fn output_ptr() -> *const u8 {
    state().output.as_ptr()
}
#[no_mangle]
pub extern "C" fn output_len() -> usize {
    state().output.len()
}
#[no_mangle]
pub extern "C" fn decoded_ptr() -> *const u8 {
    state().decoded.as_ptr()
}
#[no_mangle]
pub extern "C" fn decoded_len() -> usize {
    state().decoded.len()
}

fn anatomy(f: Format, packed: &[u8]) -> Result<Anatomy, String> {
    let limits = Limits {
        max_output: MAX_DECODED,
        max_window: 64 << 20,
    };
    inspect(f, packed, &limits, &[], MAX_OPS).map_err(|e| e.to_string())
}

/// Compresses the input (format by index, level) into the output buffer.
#[no_mangle]
pub extern "C" fn pack(format: usize, level: u32) -> i32 {
    let Some(&f) = Format::ALL.get(format) else { return -1 };
    let mut s = state();
    s.output = compress(f, &s.input, level.min(max_level(f)), 1);
    0
}

/// Compresses the input, then reports the anatomy of the result as JSON.
#[no_mangle]
pub extern "C" fn analyze(format: usize, level: u32) -> i32 {
    let Some(&f) = Format::ALL.get(format) else { return -1 };
    let mut s = state();
    let packed = compress(f, &s.input, level.min(max_level(f)), 1);
    finish(&mut s, anatomy(f, &packed))
}

/// Reports the anatomy of an already compressed input, detecting its format.
#[no_mangle]
pub extern "C" fn analyze_packed() -> i32 {
    let mut s = state();
    let r = match Format::detect(&s.input) {
        Some(f) => anatomy(f, &s.input),
        None => Err("no known format signature".into()),
    };
    finish(&mut s, r)
}

fn finish(s: &mut Buffers, r: Result<Anatomy, String>) -> i32 {
    match r {
        Ok(a) => {
            s.output = a.json(true).into_bytes();
            s.decoded = a.output;
            0
        }
        Err(e) => {
            s.output = e.into_bytes();
            1
        }
    }
}

/// `[name, level, bytes]` for every format at its default and highest level.
#[no_mangle]
pub extern "C" fn compare() -> i32 {
    let mut s = state();
    let mut rows = Vec::new();
    for f in Format::ALL
        .into_iter()
        .filter(|f| !matches!(f, Format::Deflate | Format::Zlib))
    {
        let mut levels = vec![default_level(f), max_level(f)];
        levels.dedup();
        for l in levels {
            rows.push(format!("[\"{}\",{l},{}]", f.name(), compress(f, &s.input, l, 1).len()));
        }
    }
    s.output = format!("[{}]", rows.join(",")).into_bytes();
    0
}
