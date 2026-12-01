# The formats, and what is implemented

Every decoder runs behind `Reader`, which pulls input through a 64 KiB buffer
and writes into a sliding window. A decoder's `step` adds a bounded amount of
output: 64 KiB for DEFLATE and bzip2, one block for Zstandard (128 KiB) and LZ4
(up to 4 MiB), one LZMA2 chunk (2 MiB) for XZ, 16 KiB for WPCM. Window memory
grows with actual output up to about twice the declared window, and is never
allocated from a size field alone.

## DEFLATE, zlib, gzip

Decoder: stored, fixed and dynamic blocks; preset dictionaries (raw and zlib);
gzip members in sequence, header CRC, optional fields, zero padding between
members. Codes up to ten bits use a direct table; longer ones are found by
counting. Incomplete codes are refused except the single one-bit code zlib also
allows.

Encoder: level 0 stores. Levels 1 to 3 parse greedily and 4 to 9 with one step
of lazy matching, over hash chains. Levels 10 to 12 do this per megabyte:

1. Find every match candidate once with a binary tree.
2. Split a lazy parse into blocks where two Huffman codes beat one, probing nine
   points per range.
3. In each block, repeat 4 to 20 times: price symbols by the entropy of the last
   parse, find the cheapest parse by dynamic programming, count again. When two
   rounds agree, perturb the counts with a fixed random sequence.
4. Split the result again, iterate again, and write each block as the smallest
   of stored, fixed and dynamic. Dynamic headers try all eight subsets of the
   three repeat codes.

Code lengths come from package-merge, which is optimal under the length limit.
Megabyte chunks are independent jobs that see the 32 KiB before them, joined on
byte boundaries.

## Zstandard

Decoder: all block and literals types, all sequence table modes, repeat
offsets, dictionaries (raw and formatted), content checksum and size, skippable
and concatenated frames. Offsets are checked against the declared window.

Encoder: levels 1 to 3 greedy, 4 to 12 lazy over hash chains, 13 to 19 a
forward dynamic program over binary-tree candidates. Its nodes carry the repeat
offsets of the cheapest path; prices come from the statistics of earlier passes
and blocks. Each block picks among raw, RLE, Huffman and treeless literals and,
per table, among predefined, RLE, new FSE and repeated tables by computed cost.
`--long` adds a gear-hash index over the whole input for repeats up to 128 MiB
apart. Input is cut into 8 MiB jobs inside one frame; a job sees up to 2 MiB
before it and starts with unknown repeat offsets, so it never uses a repeat code
before it has sent its own offsets.

Training scores every segment of the samples by the total frequency of its
distinct eight-byte substrings, takes the best of each epoch, zeroes what it
covered, and goes on; five segment lengths are tried against the samples.

## LZ4

Blocks and frames: linked and independent blocks, all block sizes, header,
block and content checksums, content size, skippable and concatenated frames, a
preloaded dictionary. Level 9 minimizes output bytes by a backward dynamic
program. Legacy frames are not supported.

## bzip2

The Burrows-Wheeler transform sorts suffixes of the doubled block with SA-IS, so
it is linear for every input. Two to six Huffman tables are refined over five
rounds; level 9 tries every table count. Blocks are encoded in parallel.
Randomised blocks, which no encoder has written since 1999, are refused.

## XZ

Decoder: all four checks, several blocks and streams, stream padding, the index
(checked by hashing its records instead of storing them). Only the LZMA2 filter
is supported; delta and branch filters are reported as unsupported.

Encoder: LZMA2 with a dynamic program in which each node keeps the coder state
and four recent distances of its cheapest path, priced from the live model.
Multi-symbol lookahead such as "match, literal, repeat" is not searched as a
unit. Input beyond three dictionaries becomes further blocks.

## Archive

`archive create` writes ordinary Zstandard frames, then a skippable frame with
the file table, then a skippable frame with the seek table of the published
seekable format. `zstd -d` on an archive gives the concatenated files.
