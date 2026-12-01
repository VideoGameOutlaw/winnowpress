#!/usr/bin/env python3
"""Writes the deterministic test corpus. Usage: corpus.py OUTDIR [--large]"""
import math
import os
import random
import struct
import sys


def words(rng, n):
    base = ("grain chaff wind sieve field harvest press barrel river stone meadow orchard copper lantern "
            "winter signal paper thread window pattern ledger market engine valley").split()
    vocab = base + ["".join(rng.choice("abcdefghilmnoprstuvw") for _ in range(rng.randint(2, 9))) for _ in range(1500)]
    weights = [1 / (i + 2) for i in range(len(vocab))]
    out, size = [], 0
    while size < n:
        k = rng.randint(5, 16)
        s = " ".join(rng.choices(vocab, weights, k=k))
        s = s[0].upper() + s[1:] + rng.choice([". ", ". ", "? ", ", and ", ".\n"])
        out.append(s)
        size += len(s)
    return "".join(out).encode()[:n]


def code(rng, n):
    names = ["index", "count", "buffer", "offset", "length", "symbol", "state", "table", "result", "input"]
    out, size = [], 0
    while size < n:
        a, b, c = rng.sample(names, 3)
        s = (f"    fn {a}_{b}(&mut self, {c}: usize) -> Result<u{rng.choice([8, 16, 32])}> {{\n"
             f"        let {b} = self.{a}.get({c} + {rng.randint(0, 64)}).ok_or(Error::{c.title()})?;\n"
             f"        if {b} > {rng.randint(1, 9999)} {{\n            return Err(Error::Corrupt(\"{a} {c}\"));\n        }}\n"
             f"        Ok({b} as _)\n    }}\n\n")
        out.append(s)
        size += len(s)
    return "".join(out).encode()[:n]


def logs(rng, n):
    out, size, t = [], 0, 1700000000
    while size < n:
        t += rng.randint(0, 5)
        s = (f"{t} {rng.choice(['INFO', 'WARN', 'INFO', 'DEBUG'])} svc-{rng.randint(1, 9)} "
             f"req={rng.getrandbits(48):012x} path=/api/v{rng.randint(1, 3)}/items/{rng.randint(1, 5000)} "
             f"status={rng.choice([200, 200, 200, 404, 500])} ms={rng.expovariate(0.05):.1f}\n")
        out.append(s)
        size += len(s)
    return "".join(out).encode()[:n]


def binary(rng, n):
    out = bytearray()
    x = y = 0.0
    while len(out) < n:
        x += rng.gauss(0, 1)
        y = y * 0.99 + rng.gauss(0, 0.2)
        out += struct.pack("<IHhf", len(out) // 12, rng.randint(0, 7), int(x * 10) % 30000, round(y, 3))
    return bytes(out[:n])


def records(rng):
    users = []
    for i in range(400):
        users.append((f'{{"id":{rng.randint(1, 10**6)},"name":"user{rng.randint(1, 9999)}","email":'
                      f'"user{rng.randint(1, 9999)}@example.com","active":{rng.choice(["true", "false"])},'
                      f'"roles":["{rng.choice(["reader", "writer", "admin"])}"],"created":"2026-'
                      f'{rng.randint(1, 12):02}-{rng.randint(1, 28):02}T{rng.randint(0, 23):02}:00:00Z"}}').encode())
    return users


def build(large=False):
    rng = random.Random(20261130)
    k = 8 if large else 1
    c = {
        "empty": b"", "one": b"A", "two": b"AB", "abc": b"abc" * 5,
        "text": words(rng, 400_000 * k), "code": code(rng, 300_000 * k), "logs": logs(rng, 400_000 * k),
        "binary": binary(rng, 300_000 * k), "random": rng.randbytes(200_000 * k),
        "runs": b"".join(bytes([rng.randrange(4)]) * rng.randint(1, 3000) for _ in range(300)),
        "zeros": bytes(1_000_000), "sine": bytes(int(128 + 100 * math.sin(i / 9)) for i in range(100_000)),
        "period3": b"xyz" * 70_000, "two-symbols": bytes(rng.choice(b"01") for _ in range(50_000)),
        "all-bytes": bytes(range(256)) * 40,
    }
    noise = rng.randbytes(90_000)
    c["distant"] = noise + words(rng, 70_000) + noise + words(rng, 300_000) + noise
    c["mixed"] = c["text"][:60_000] + rng.randbytes(60_000) + c["code"][:60_000] + bytes(60_000) + c["binary"][:60_000]
    for edge in (255, 256, 257, 4095, 4096, 32767, 32768, 32769, 65535, 65536, 65537, 131071, 131072, 131073, 262144):
        c[f"edge-{edge}"] = (c["text"] + c["code"])[:edge]
    for edge in (65535, 65536, 131072, 131073):
        c[f"noise-{edge}"] = rng.randbytes(edge)
    c["rle1-edge"] = b"".join(b"q" * n + b"r" for n in (3, 4, 5, 254, 255, 256, 258, 259, 260, 518, 519))
    c["bz-block"] = rng.randbytes(99_981) + b"z" * 300 + rng.randbytes(100_000)
    return c


if __name__ == "__main__":
    out = sys.argv[1]
    os.makedirs(os.path.join(out, "records"), exist_ok=True)
    for name, d in build("--large" in sys.argv).items():
        with open(os.path.join(out, name), "wb") as f:
            f.write(d)
    for i, r in enumerate(records(random.Random(7))):
        with open(os.path.join(out, "records", f"{i:03}.json"), "wb") as f:
            f.write(r)
