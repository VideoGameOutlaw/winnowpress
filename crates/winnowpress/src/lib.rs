//! Winnowpress: compression codecs written from scratch.
//!
//! Every format has an encoder that works on slices and a bounded-memory
//! streaming decoder behind [`Reader`]:
//!
//! ```
//! use winnowpress::{deflate, decompress, Format};
//! let data = b"winnow, winnow, winnow the grain".repeat(20);
//! let packed = deflate::gzip(&data, 6, 1);
//! assert!(packed.len() < data.len() / 4);
//! assert_eq!(decompress(Format::Gzip, &packed).unwrap(), data);
//! ```
#![forbid(unsafe_code)]

pub mod archive;
pub mod bzip2;
pub mod checksum;
pub mod cm;
pub mod deflate;
mod error;
pub mod huffman;
pub mod inspect;
pub mod io;
pub mod lz4;
pub mod matcher;
pub mod parallel;
mod reader;
pub mod sais;
pub mod trace;
pub mod xz;
pub mod zstd;

pub use error::{Error, Result};
pub use reader::{decompress, decompress_with, Decode, Format, Limits, Reader};

/// Compresses with one interface for every format. Levels are clamped to what
/// the format understands.
pub fn compress(format: Format, data: &[u8], level: u32, threads: usize) -> Vec<u8> {
    match format {
        Format::Deflate => deflate::deflate(data, &[], level, threads),
        Format::Zlib => deflate::zlib(data, level, threads),
        Format::Gzip => deflate::gzip(data, level, threads),
        Format::Zstd => zstd::compress(data, level, threads),
        Format::Lz4 => lz4::compress(data, level.clamp(1, 12), threads),
        Format::Bzip2 => bzip2::compress(data, level, threads),
        Format::Xz => xz::compress(data, level, threads),
        Format::Cm => cm::compress(data, threads),
    }
}

/// The level used when the caller expresses no preference.
pub fn default_level(format: Format) -> u32 {
    match format {
        Format::Deflate | Format::Zlib | Format::Gzip | Format::Xz => 6,
        Format::Zstd | Format::Lz4 => 3,
        Format::Bzip2 => 9,
        Format::Cm => 1,
    }
}

/// Highest meaningful level.
pub fn max_level(format: Format) -> u32 {
    match format {
        Format::Deflate | Format::Zlib | Format::Gzip => 12,
        Format::Zstd => 19,
        Format::Lz4 | Format::Bzip2 | Format::Xz => 9,
        Format::Cm => 1,
    }
}
