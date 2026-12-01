//! bzip2: run-length coding, the Burrows-Wheeler transform, move-to-front and
//! up to six interleaved Huffman codes.

mod decode;
mod encode;

pub use decode::Decoder;
pub use encode::compress;

pub(crate) const BLOCK_MAGIC: u64 = 0x3141_5926_5359;
pub(crate) const END_MAGIC: u64 = 0x1772_4538_5090;
pub(crate) const GROUP: usize = 50;
