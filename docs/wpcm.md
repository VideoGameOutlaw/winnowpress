# WPCM, the context-mixing format

WPCM is a research format of this project. It has no other implementation and
its bitstream is not promised to stay the same between versions; the fifth
magic byte is a version number.

## Container

| Field | Size | Meaning |
|---|---|---|
| magic | 5 | `WPCM` then `0x01` |
| block | repeated | see below |
| end | 4 | a zero length |

Each block stands alone, so blocks are coded in parallel and decoding needs
memory for one block only.

| Field | Size | Meaning |
|---|---|---|
| decoded length | 4, little endian | 1 to 4,194,304 |
| coded length | 4, little endian | bytes of arithmetic code |
| CRC-32 | 4, little endian | of the decoded bytes |
| code | coded length | 32-bit binary arithmetic code |

## Model

Bytes are coded one bit at a time, most significant bit first. For each bit:

1. Seven contexts each select a 32-bit slot: the last 1, 2, 3, 4 and 6 bytes,
   the letters of the current word (case folded), and the two bytes before the
   last. Slots live in one hash table of `2^k` entries, `k = floor(log2 n) + 5`
   held between 16 and 24. A row of sixteen slots serves one half byte and
   carries an 8-bit check; on a mismatch the row is reset.
2. A slot holds a 22-bit probability and a 10-bit hit count. It moves toward
   the coded bit by `error * 2 / (2n + 3)`, with `n` capped at 250, so it starts
   as a frequency count and becomes an exponential average.
3. Each slot gives the mixer two inputs: `stretch(p) = ln(p / (1 - p))`, and a
   confidence term `(p - 1/2) * min(n, 30) / 32`. Slots never seen give zero.
4. Order 0 gives one input. The match model gives one: it finds the last place
   the current six bytes occurred, predicts the byte that followed, and looks up
   how often such a prediction held for this match length. A constant bias is
   the last input.
5. The mixer computes `squash(sum(w * input))` with a weight set chosen by the
   bits of the current byte and by match length (none, short, 16 or more, 32 or
   more), and after the bit moves each weight by `input * error`.
6. Two adaptive probability maps (secondary symbol estimation), indexed by order
   0 and order 1, refine the result by interpolating between 33 buckets. The
   final probability is half the mixer and a quarter of each map.

All arithmetic is integer. The one table built with floating point is the
logistic function with 4096 entries, rounded to 12 bits.

## What it does and does not do

It is the strongest compressor in this repository on text, code and logs, and
by far the slowest; decoding costs the same as encoding. It is a compact
demonstration next to paq8 or cmix: one mixer layer, no state machines, no
models for images, executables or tables. Measured numbers are in
[benchmarks.md](benchmarks.md).
