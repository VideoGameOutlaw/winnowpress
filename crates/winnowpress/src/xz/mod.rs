//! XZ containers around LZMA2.

mod container;
mod lzma;
mod lzma_enc;

pub use container::{compress, compress_with, Check, Decoder, XzOptions};

pub(crate) const HEADER_MAGIC: [u8; 6] = [0xFD, b'7', b'z', b'X', b'Z', 0];
pub(crate) const FOOTER_MAGIC: [u8; 2] = *b"YZ";
