#!/usr/bin/env python3
"""Asks independent decoders to judge the forged streams.

Usage: forged_oracle.py DIR, where DIR was written by winnowpress-forge.
"""
import lzma
import os
import shutil
import subprocess
import sys
import zlib
from compression import zstd

LZ4 = shutil.which("lz4")


def inflate(d):
    o = zlib.decompressobj(-15)
    out = o.decompress(d) + o.flush()
    if not o.eof:
        raise ValueError("truncated")
    return out


def lz4(d):
    r = subprocess.run([LZ4, "-dc"], input=d, capture_output=True)
    if r.returncode:
        raise ValueError(r.stderr)
    return r.stdout


def xz(d):
    """lzma.decompress stops at stream padding, so streams are taken one by one."""
    out = b""
    while d:
        o = lzma.LZMADecompressor(lzma.FORMAT_XZ)
        out += o.decompress(d)
        if not o.eof:
            raise ValueError("truncated")
        d = o.unused_data.lstrip(b"\0")
    return out


DECODE = {"deflate": inflate, "zstd": zstd.decompress, "xz": xz}
if LZ4:
    DECODE["lz4"] = lz4
root = sys.argv[1]
checked = bad = 0
for name in sorted(os.listdir(root)):
    stem, fmt = os.path.splitext(name)
    fmt = fmt[1:]
    if fmt not in DECODE:
        continue
    data = open(os.path.join(root, name), "rb").read()
    want = os.path.join(root, stem + ".want")
    checked += 1
    try:
        got = DECODE[fmt](data)
    except Exception as e:
        if os.path.exists(want):
            bad += 1
            print("oracle rejects", name, type(e).__name__, str(e)[:100])
        continue
    if not os.path.exists(want) and "lz4-bad-zero-offset" in name:
        # The format calls offset zero invalid; the lz4 command lets it through.
        continue
    if not os.path.exists(want):
        bad += 1
        print("oracle accepts invalid", name, len(got), "bytes")
    elif got != open(want, "rb").read():
        bad += 1
        print("oracle decodes", name, "differently")
print(f"{checked} forged streams judged, {bad} disagreements")
sys.exit(bool(bad))
