//! Zstandard (RFC 8878).

mod blockenc;
mod decode;
mod dict;
mod encode;
mod fse;
mod huf;
mod ldm;
mod parse;

pub use decode::Decoder;
pub use dict::{train, Dictionary};
pub use encode::{compress, compress_with, skippable, ZstdOptions};

pub const MAGIC: u32 = 0xFD2F_B528;
pub(crate) const DICT_MAGIC: u32 = 0xEC30_A437;
pub(crate) const BLOCK_MAX: usize = 128 * 1024;

/// `(base, extra bits)` for literal length codes.
pub(crate) const LL: [(u32, u8); 36] = [
    (0, 0),
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 0),
    (12, 0),
    (13, 0),
    (14, 0),
    (15, 0),
    (16, 1),
    (18, 1),
    (20, 1),
    (22, 1),
    (24, 2),
    (28, 2),
    (32, 3),
    (40, 3),
    (48, 4),
    (64, 6),
    (128, 7),
    (256, 8),
    (512, 9),
    (1024, 10),
    (2048, 11),
    (4096, 12),
    (8192, 13),
    (16384, 14),
    (32768, 15),
    (65536, 16),
];
/// `(base, extra bits)` for match length codes.
pub(crate) const ML: [(u32, u8); 53] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 0),
    (12, 0),
    (13, 0),
    (14, 0),
    (15, 0),
    (16, 0),
    (17, 0),
    (18, 0),
    (19, 0),
    (20, 0),
    (21, 0),
    (22, 0),
    (23, 0),
    (24, 0),
    (25, 0),
    (26, 0),
    (27, 0),
    (28, 0),
    (29, 0),
    (30, 0),
    (31, 0),
    (32, 0),
    (33, 0),
    (34, 0),
    (35, 1),
    (37, 1),
    (39, 1),
    (41, 1),
    (43, 2),
    (47, 2),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 5),
    (131, 7),
    (259, 8),
    (515, 9),
    (1027, 10),
    (2051, 11),
    (4099, 12),
    (8195, 13),
    (16387, 14),
    (32771, 15),
    (65539, 16),
];
pub(crate) const LL_DEFAULT: [i16; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1, -1, -1, -1, -1,
];
pub(crate) const ML_DEFAULT: [i16; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
pub(crate) const OF_DEFAULT: [i16; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

pub(crate) fn code_of(table: &[(u32, u8)], v: u32) -> usize {
    table.partition_point(|&(b, _)| b <= v) - 1
}

/// The repeat code (1 to 3) that would reproduce `off`, if any. With no literals
/// before the match the codes shift, and code 3 means the newest offset minus one.
pub(crate) fn rep_code(reps: &[u32; 3], run: u32, off: u32) -> Option<u32> {
    let table = if run > 0 {
        *reps
    } else {
        [reps[1], reps[2], reps[0].saturating_sub(1)]
    };
    table.iter().position(|&r| r == off && r != 0).map(|i| i as u32 + 1)
}

/// Offset history after a sequence with this offset value (`off + 3` when new).
pub(crate) fn push_rep(reps: &mut [u32; 3], run: u32, value: u32, off: u32) {
    let slot = if value > 3 { 3 } else { value - 1 + u32::from(run == 0) };
    match slot {
        0 => {}
        1 => *reps = [off, reps[0], reps[2]],
        _ => *reps = [off, reps[0], reps[1]],
    }
}
