# Winnowpress

Winnowpress is a data-compression toolkit written from scratch in Rust, with encoders and decoders for DEFLATE, Zstandard, LZ4, bzip2 and XZ, a context-mixing format of its own, and a browser page that shows what is inside a compressed stream.

[Open the live demo](https://videogameoutlaw.github.io/winnowpress/)

![The parse view: literals underlined in red, matches in blue boxes, and the source of the chosen match in gold](docs/parse.png)

> Built by Claude Opus 5.5, published as an experiment.

## What it does

- Reads and writes DEFLATE, zlib, gzip, Zstandard, LZ4 frames and blocks, bzip2, and XZ. No dependencies and no `unsafe` in the library or the command line.
- Streams: every decoder is an `std::io::Read` with bounded memory and caller-set limits on output and window size.
- Encodes in parallel with output that does not depend on the thread count.
- Parses optimally where it pays: Zopfli-style DEFLATE with block splitting, a dynamic program over prices for Zstandard and LZMA, a size-optimal LZ4 level, and Zstandard long-distance matching.
- Builds its suffix arrays with SA-IS, its length-limited Huffman codes with package-merge, and Zstandard dictionaries with a COVER-style trainer.
- Packs files into an archive with random access that is also a plain Zstandard stream.
- Takes streams apart: blocks, tables, literals, matches and the bits each one costs, as text, JSON, or in the browser.

## Try it

```sh
cargo build --release
alias wp=target/release/winnowpress

wp compress notes.txt -f zstd -l 19 -o notes.zst     # zstd -d reads it
wp decompress notes.zst -o notes.copy                # format is detected
wp inspect notes.zst                                 # block by block
wp inspect notes.zst --json --ops                    # every literal and match
wp compress big.log -f gzip -l 11 -t 4 -o big.log.gz # optimal parsing, 4 threads
wp train records/*.json -o records.dict --size 8192
wp compress one.json -f zstd -D records.dict -o one.zst
wp archive create src/*.rs -o src.zst
wp archive read src.zst --range 100000:500
wp decompress suspicious.gz --max-output 10000000
wp bench notes.txt
```

Formats are `deflate zlib gzip zstd lz4 bzip2 xz cm`. `wp help` lists everything.

As a library:

```rust
use winnowpress::{decompress, zstd, Format, Reader};

let packed = zstd::compress(b"some bytes", 9, 1);
let plain = decompress(Format::Zstd, &packed)?;
let mut stream = Reader::new(std::fs::File::open("big.xz")?, Format::Xz)?;
std::io::copy(&mut stream, &mut std::io::sink())?;
```

## How it works

A dictionary coder replaces repeats with `(length, distance)` pairs, and an entropy coder then gives frequent symbols short codes. The two depend on each other: the cheapest parse depends on the code, and the code depends on the parse. The strong levels here break that circle by iteration. They price every symbol from the statistics of the previous parse, find the cheapest path through the text with dynamic programming, measure again, and keep the best.

The formats differ in what a path must carry. For DEFLATE a position is enough. Zstandard and LZMA have cheap codes for recently used distances, so each node also carries the distances its cheapest path leaves behind, and for LZMA the coder state. bzip2 has no matches: it sorts all rotations of a block, which the encoder does in linear time with SA-IS, and codes the resulting runs.

The context mixer predicts each bit from nine models at once and learns online how much to trust each of them. [docs/wpcm.md](docs/wpcm.md) specifies it.

Decoders share one sliding window that grows with real output only. They are generic over an observer; the inspection code is the same decoder with an observer that records, so what you see is what was decoded, and normal decoding pays nothing for it.

[docs/formats.md](docs/formats.md) says precisely what each codec implements.

## How it is tested

- `cargo test --workspace`: unit tests against brute force and published vectors, round trips over every format and level, any input and output granularity, thread-count determinism, inspected bit costs that cover every byte and add up to the stream, truncation at every byte (sampled for the slow context mixer), sampled single-bit damage, mutation fuzzing with a peak-memory meter, and decompression bombs. Overflow checks are on in release builds too.
- `winnowpress-forge` shares no code with the codecs and writes valid streams that ordinary encoders never produce: over-long Huffman codes, every literals and sequence mode, odd header spellings, repeat codes with and without literals, matches at the exact window edge, LZMA2 chunk resets. `scripts/forged_oracle.py` has the reference decoders confirm them.
- `scripts/oracle.py` checks both directions against Python 3.14's `zlib`, `gzip`, `bz2`, `lzma` and `compression.zstd`, and the `lz4` command.
- `scripts/mutants.py` plants bugs and checks that the tests catch them.

Measured on the development machine, an x86-64 Mac: 4,915 oracle checks in both directions with no failure, and 1,480 forged streams on which the independent decoders and the forge agree (one exception is known: the `lz4` command accepts an offset of zero, which the format calls invalid and this decoder rejects). Of 34 bugs planted at first, 25 were caught. One of the nine survivors turned out to change nothing (the decoder is indifferent to it), another had been planted where it changed nothing and was moved, and the tests were extended for the rest; all 33 now listed are caught.

Sizes on 11.2 MB of generated text, code, logs and binary records:

| | Winnowpress | Reference |
|---|---:|---:|
| gzip 9 | 3,440,668 | 3,439,318 (zlib) |
| gzip 11, optimal parsing | 3,219,274 | - |
| zstd 3 | 3,504,399 | 3,506,638 (libzstd) |
| zstd 19 | 2,866,700 | 2,827,377 (libzstd) |
| bzip2 9 | 2,550,437 | 2,551,579 (libbz2) |
| xz 9 | 2,419,068 | 2,464,760 (liblzma) |
| context mixing | 2,214,227 | - |

The corpus is synthetic, so these say how the encoders compare on one input, not how real files compress. Speeds and caveats are in [docs/benchmarks.md](docs/benchmarks.md).

## The page

```sh
node web/build.mjs            # builds web/winnowpress.wasm
node web/serve.mjs            # http://127.0.0.1:4319/winnowpress/
cd web && npm ci && npm test  # Playwright
```

It is plain HTML, CSS and JavaScript over a hand-written WebAssembly interface, and runs from static files.

## Limitations

- Speed is that of plain safe Rust: no SIMD, no unrolled multi-stream decoding. zlib decodes two to four times faster in the benchmark, and the context mixer runs at 0.4 MB/s; see [docs/benchmarks.md](docs/benchmarks.md).
- Encoders work on whole buffers in memory. Only decoding streams.
- The XZ encoder uses 8 bytes of match-finder memory per input byte of a block, and its parser does not search multi-symbol sequences as liblzma's does.
- Not supported: XZ filters other than LZMA2, `.lzma` and `.lz` files, legacy LZ4 frames, randomised bzip2 blocks, DEFLATE64.
- Zstandard jobs of 8 MiB see at most 2 MiB of history, which costs a little ratio on large inputs at high levels.
- WPCM is slow in both directions and not a stable format.
- The page analyses at most 64 KiB of plain input and takes one format parameter, the level.

## License

MIT
