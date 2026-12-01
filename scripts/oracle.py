#!/usr/bin/env python3
"""Cross-checks every codec against independent implementations, both directions.

Oracles: Python's zlib, gzip, bz2, lzma and compression.zstd (3.14 or later), and
the lz4 command when installed. Usage: oracle.py PATH_TO_WINNOWPRESS [--quick]
"""
import bz2
import gzip
import lzma
import os
import shutil
import subprocess
import sys
import tempfile
import zlib
from compression import zstd

sys.path.insert(0, os.path.dirname(__file__))
import corpus  # noqa: E402

BIN = sys.argv[1]
QUICK = "--quick" in sys.argv
LZ4 = shutil.which("lz4")
checks = 0
failures = []


def wp(*args, data=b""):
    r = subprocess.run([BIN, *map(str, args)], input=data, capture_output=True)
    if r.returncode != 0:
        raise RuntimeError(r.stderr.decode()[:300])
    return r.stdout


def lz4(*args, data):
    return subprocess.run([LZ4, *args], input=data, capture_output=True, check=True).stdout


def expect(label, f, want):
    global checks
    checks += 1
    try:
        got = f()
        if got != want:
            failures.append(f"{label}: {len(got)} bytes instead of {len(want)}, or different content")
    except Exception as e:
        failures.append(f"{label}: {type(e).__name__}: {e}")


def raw_inflate(d):
    o = zlib.decompressobj(-15)
    out = o.decompress(d) + o.flush()
    assert o.eof and not o.unused_data
    return out


def raw_deflate(d, level, strategy):
    o = zlib.compressobj(level, zlib.DEFLATED, -15, 8, strategy)
    return o.compress(d) + o.flush()


DECODE = {
    "deflate": raw_inflate, "zlib": zlib.decompress, "gzip": gzip.decompress, "zstd": zstd.decompress,
    "bzip2": bz2.decompress, "xz": lzma.decompress,
}
if LZ4:
    DECODE["lz4"] = lambda d: lz4("-dc", data=d)
LEVELS = {
    "deflate": [0, 1, 6, 10], "zlib": [1, 4, 9], "gzip": [2, 6, 9, 11], "zstd": [1, 2, 3, 5, 7, 9, 12, 15, 17, 19],
    "lz4": [1, 3, 6, 9], "bzip2": [1, 9], "xz": [0, 3, 6, 9],
}


def zstd_opts(**kw):
    return {getattr(zstd.CompressionParameter, k): v for k, v in kw.items()}


def encoders():
    yield from ((f"zlib-{n}", "zlib", lambda d, n=n: zlib.compress(d, n)) for n in (0, 1, 6, 9))
    for s, name in ((zlib.Z_HUFFMAN_ONLY, "huffman"), (zlib.Z_RLE, "rle"), (zlib.Z_FIXED, "fixed")):
        yield f"deflate-{name}", "deflate", lambda d, s=s: raw_deflate(d, 9, s)
    yield "gzip-9", "gzip", lambda d: gzip.compress(d, 9)
    yield "gzip-members", "gzip", lambda d: gzip.compress(d[:100]) + gzip.compress(b"") + gzip.compress(d[100:])
    for n in (-5, 1, 3, 7, 12, 16, 19, 22):
        yield f"zstd-{n}", "zstd", lambda d, n=n: zstd.compress(d, n)
    yield "zstd-checksum", "zstd", lambda d: zstd.compress(d, options=zstd_opts(checksum_flag=1, compression_level=5))
    yield "zstd-nosize", "zstd", lambda d: zstd.compress(d, options=zstd_opts(content_size_flag=0, window_log=12))
    yield "zstd-long", "zstd", lambda d: zstd.compress(
        d, options=zstd_opts(enable_long_distance_matching=1, window_log=24))
    yield "zstd-frames", "zstd", lambda d: zstd.compress(d[:777], 3) + b"\x5f\x2a\x4d\x18\x03\x00\x00\x00abc" + \
        zstd.compress(b"", 1) + zstd.compress(d[777:], 9)
    yield from ((f"bz2-{n}", "bzip2", lambda d, n=n: bz2.compress(d, n)) for n in (1, 9))
    yield "bz2-streams", "bzip2", lambda d: bz2.compress(d[:50_000]) + bz2.compress(b"") + bz2.compress(d[50_000:])
    for n in (0, 4, 9):
        yield f"xz-{n}", "xz", lambda d, n=n: lzma.compress(d, preset=n)
    for c in (lzma.CHECK_NONE, lzma.CHECK_CRC32, lzma.CHECK_SHA256):
        yield f"xz-check{c}", "xz", lambda d, c=c: lzma.compress(d, check=c)
    for lc, lp, pb in ((0, 0, 0), (4, 0, 4), (0, 4, 0), (2, 2, 3)):
        f = [{"id": lzma.FILTER_LZMA2, "preset": 6, "lc": lc, "lp": lp, "pb": pb, "dict_size": 1 << 16}]
        yield f"xz-{lc}{lp}{pb}", "xz", lambda d, f=f: lzma.compress(d, filters=f)
    yield "xz-streams", "xz", lambda d: lzma.compress(d[:9]) + bytes(8) + lzma.compress(d[9:]) + bytes(4)
    if LZ4:
        for opts in (["-1"], ["-9"], ["-12", "-BD"], ["-1", "-B4", "-BX"], ["-3", "-B5", "--content-size"],
                     ["-1", "--no-frame-crc"]):
            yield "lz4" + "".join(opts), "lz4", lambda d, opts=opts: lz4("-c", *opts, data=d)


def main():
    data = corpus.build()
    if QUICK:
        keep = ("empty", "one", "text", "binary", "random", "runs", "mixed", "edge-131073")
        data = {k: v[:150_000] for k, v in data.items() if k in keep}
    for name, d in data.items():
        for fmt, levels in LEVELS.items():
            for n in levels:
                packed = wp("compress", "-f", fmt, "-l", n, data=d)
                label = f"{fmt}-{n} {name}"
                if fmt in DECODE:
                    expect(f"oracle decodes {label}", lambda: DECODE[fmt](packed), d)
                expect(f"self decodes {label}", lambda: wp("decompress", "-f", fmt, data=packed), d)
        for label, fmt, enc in encoders():
            packed = enc(d)
            expect(f"decodes {label} {name}", lambda: wp("decompress", "-f", fmt, data=packed), d)
        packed = wp("compress", "-f", "cm", data=d[:60_000])
        expect(f"self decodes cm {name}", lambda: wp("decompress", data=packed), d[:60_000])
        for extra in (["--no-checksum"], ["--no-size"], ["--long", 24], ["--no-size", "--no-checksum", "-l", 19]):
            packed = wp("compress", "-f", "zstd", *extra, data=d)
            expect(f"oracle decodes zstd {extra} {name}", lambda: zstd.decompress(packed), d)

    # Threads must not change a byte, and the result must still be valid.
    big = corpus.build(large=True)
    big = b"".join(big[k] for k in ("text", "code", "logs", "binary", "random"))[: 2_000_000 if QUICK else 13_000_000]
    for fmt, n in (("gzip", 6), ("zstd", 3), ("zstd", 7), ("bzip2", 5), ("lz4", 3), ("xz", 0)):
        one = wp("compress", "-f", fmt, "-l", n, "-t", 1, data=big)
        expect(f"{fmt}-{n} threads", lambda: wp("compress", "-f", fmt, "-l", n, "-t", 3, data=big), one)
        if fmt in DECODE:
            expect(f"oracle decodes big {fmt}-{n}", lambda: DECODE[fmt](one), big)

    with tempfile.TemporaryDirectory() as tmp:
        # zlib preset dictionaries.
        zd = data["text"][:20_000]
        sample = data["text"][10_000:40_000]
        p = os.path.join(tmp, "zdict")
        open(p, "wb").write(zd)
        for n in (1, 6, 10):
            packed = wp("compress", "-f", "zlib", "-l", n, "-D", p, data=sample)
            expect(f"oracle zlib dict {n}", lambda: zlib.decompressobj(zdict=zd).decompress(packed), sample)
        o = zlib.compressobj(9, zdict=zd)
        packed = o.compress(sample) + o.flush()
        expect("decodes zlib dict", lambda: wp("decompress", "-f", "zlib", "-D", p, data=packed), sample)

        # Zstandard dictionaries: ours, the oracle's, and raw content.
        recs = corpus.records(__import__("random").Random(7))
        paths = []
        for i, r in enumerate(recs):
            paths.append(os.path.join(tmp, f"r{i}"))
            open(paths[-1], "wb").write(r)
        mine = os.path.join(tmp, "mine.dict")
        wp("train", *paths, "-o", mine, "--size", 8192)
        theirs = os.path.join(tmp, "theirs.dict")
        zdict_obj = zstd.train_dict(recs, 8192)
        open(theirs, "wb").write(zdict_obj.dict_content)
        raw = os.path.join(tmp, "raw.dict")
        open(raw, "wb").write(b"".join(recs[:20]))
        fresh = corpus.records(__import__("random").Random(8))[:40]
        fresh += [b"".join(fresh) * 12, data["text"][:200_000], b"", b"x"]
        for label, path in (("mine", mine), ("theirs", theirs), ("raw", raw)):
            content = open(path, "rb").read()
            zd = zstd.ZstdDict(content, is_raw=label == "raw")
            for n in (1, 5, 19):
                for i, r in enumerate(fresh):
                    packed = wp("compress", "-f", "zstd", "-l", n, "-D", path, data=r)
                    expect(f"oracle {label} dict {n} #{i}", lambda: zstd.decompress(packed, zd), r)
                    theirs_packed = zstd.compress(r, n, zstd_dict=zd)
                    expect(f"decodes {label} dict {n} #{i}",
                           lambda: wp("decompress", "-f", "zstd", "-D", path, data=theirs_packed), r)

        # An archive is a valid Zstandard stream of the concatenated files.
        ar = os.path.join(tmp, "a.zst")
        wp("archive", "create", *paths[:50], "-o", ar, "--frame", 2048)
        joined = b"".join(recs[:50])
        expect("archive as zstd", lambda: zstd.decompress(open(ar, "rb").read()), joined)
        expect("archive range", lambda: wp("archive", "read", ar, "--range", "3000:2500"), joined[3000:5500])
        expect("archive extract", lambda: wp("archive", "extract", ar, paths[7]), recs[7])

    for f in failures[:40]:
        print("FAIL", f)
    print(f"{checks} checks, {len(failures)} failures"
          f"{'' if LZ4 else ' (lz4 command not found, so LZ4 was not cross-checked)'}")
    sys.exit(bool(failures))


if __name__ == "__main__":
    main()
