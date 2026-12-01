#!/usr/bin/env python3
"""Size and speed next to the reference implementations, as Markdown.

Usage: bench.py PATH_TO_WINNOWPRESS. One thread on both sides; best of three
runs. Reference speeds exclude process start; ours come from `bench --json`,
which times in-process as well.
"""
import bz2
import json
import lzma
import os
import subprocess
import sys
import tempfile
import time
import zlib
from compression import zstd

sys.path.insert(0, os.path.dirname(__file__))
import corpus  # noqa: E402

BIN = sys.argv[1]
REF = {
    ("gzip", 1): ("zlib 1", lambda d: zlib.compress(d, 1), zlib.decompress),
    ("gzip", 6): ("zlib 6", lambda d: zlib.compress(d, 6), zlib.decompress),
    ("gzip", 9): ("zlib 9", lambda d: zlib.compress(d, 9), zlib.decompress),
    ("zstd", 1): ("zstd 1", lambda d: zstd.compress(d, 1), zstd.decompress),
    ("zstd", 3): ("zstd 3", lambda d: zstd.compress(d, 3), zstd.decompress),
    ("zstd", 9): ("zstd 9", lambda d: zstd.compress(d, 9), zstd.decompress),
    ("zstd", 15): ("zstd 15", lambda d: zstd.compress(d, 15), zstd.decompress),
    ("zstd", 19): ("zstd 19", lambda d: zstd.compress(d, 19), zstd.decompress),
    ("bzip2", 9): ("libbz2 9", lambda d: bz2.compress(d, 9), bz2.decompress),
    ("xz", 1): ("liblzma 1", lambda d: lzma.compress(d, preset=1), lzma.decompress),
    ("xz", 6): ("liblzma 6", lambda d: lzma.compress(d, preset=6), lzma.decompress),
    ("xz", 9): ("liblzma 9", lambda d: lzma.compress(d, preset=9), lzma.decompress),
}


def best(f, *a):
    t = []
    for _ in range(3):
        s = time.perf_counter()
        r = f(*a)
        t.append(time.perf_counter() - s)
    return r, min(t)


def main():
    data = corpus.build(large=True)
    data = {k: data[k] for k in ("text", "code", "logs", "binary")}
    total = sum(map(len, data.values()))
    print(f"Corpus: {', '.join(f'{k} {len(v):,}' for k, v in data.items())} bytes; {total:,} in all.\n")
    rows = {}
    with tempfile.TemporaryDirectory() as tmp:
        for name, d in data.items():
            p = os.path.join(tmp, name)
            open(p, "wb").write(d)
            runs = [json.loads(subprocess.run([BIN, "bench", p, "--json"], capture_output=True, check=True).stdout)
                    for _ in range(3)]
            for trio in zip(*runs):
                r = trio[0]
                row = rows.setdefault((r["format"], r["level"]), [0, 0.0, 0.0])
                row[0] += r["packed"]
                row[1] += len(d) / 1e6 / max(x["compressMBs"] for x in trio)
                row[2] += len(d) / 1e6 / max(x["decompressMBs"] for x in trio)
    print("| Format, level | Bytes | Reference bytes | Size vs reference | Compress MB/s | Reference | Decompress MB/s | Reference |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|")
    for key, (size, ct, dt) in rows.items():
        line = f"| {key[0]} {key[1]} | {size:,} | "
        ref = REF.get(key)
        if ref:
            rs = rc = rd = 0
            for d in data.values():
                packed, t = best(ref[1], d)
                rc += t
                rs += len(packed)
                rd += best(ref[2], packed)[1]
            line += (f"{rs:,} ({ref[0]}) | {100 * (size / rs - 1):+.1f}% | {total / 1e6 / ct:.2f} | "
                     f"{total / 1e6 / rc:.1f} | {total / 1e6 / dt:.0f} | {total / 1e6 / rd:.0f} |")
        else:
            line += f"- | - | {total / 1e6 / ct:.2f} | - | {total / 1e6 / dt:.1f} | - |"
        print(line, flush=True)


if __name__ == "__main__":
    main()
