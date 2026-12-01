#!/usr/bin/env python3
"""Plants one bug at a time in a copy of the tree and checks that tests notice.

Usage: mutants.py SCRATCH_DIR [FILTER]. Builds in SCRATCH_DIR, never in the usual
target directory: cargo would take a mutant's artifacts for the real ones.
"""
import os
import shutil
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = "crates/winnowpress/src/"
MUTANTS = [
    ("zstd-rep-shift", "zstd/decode.rs", "let k = value as usize - 1 + usize::from(run == 0);", "let k = value as usize - 1;"),
    ("zstd-rep3-minus-one", "zstd/decode.rs", "reps[0].wrapping_sub(1)\n", "reps[0]\n"),
    ("zstd-rep-order", "zstd/mod.rs", "1 => *reps = [off, reps[0], reps[2]],", "1 => *reps = [off, reps[0], reps[1]],"),
    ("zstd-state-order", "zstd/decode.rs", "s[2] = mc.base as usize + r.read(mc.bits as u32) as usize;\n                    s[1] = oc.base as usize + r.read(oc.bits as u32) as usize;",
     "s[1] = oc.base as usize + r.read(oc.bits as u32) as usize;\n                    s[2] = mc.base as usize + r.read(mc.bits as u32) as usize;"),
    ("zstd-window-edge", "zstd/decode.rs", "if off as u64 > reach {", "if off as u64 >= reach {"),
    ("zstd-treeless-forgets", "zstd/decode.rs", "f.huf = Some(tree);", "f.huf.get_or_insert(tree);"),
    ("zstd-checksum-ignored", "zstd/decode.rs", "if inp.u32le()? != c.finish() as u32 {", "if inp.u32le()? != c.finish() as u32 && false {"),
    ("zstd-raw-keeps-state", "zstd/encode.rs", "        // A raw block leaves the decoder's history and tables alone.\n", "        *st = next;\n"),
    ("zstd-tree-depth", "zstd/parse.rs", "t.matches(p, usize::MAX, &mut found);", "t.matches(p, b - p, &mut found);"),
    ("fse-zero-run", "zstd/fse.rs", "if r < 3 || counts.len() > max_sym + 1 {", "if r < 2 || counts.len() > max_sym + 1 {"),
    ("huf-weight-log", "zstd/huf.rs", "let log = sum.ilog2() + 1;", "let log = (sum - 1).ilog2() + 1;"),
    ("deflate-258", "deflate/mod.rs", "(227, 5),", "(227, 4),"),
    ("deflate-long-code", "deflate/decode.rs", "for l in 1..16 {\n            code |=", "for l in 1..14 {\n            code |="),
    ("deflate-repeat-cross", "deflate/decode.rs", "if end > lens.len() {", "if end > nlit && i < nlit {"),
    ("deflate-part-align", "deflate/encode.rs", "if !last && !w.bit_len().is_multiple_of(8) {", "if false {"),
    ("gzip-size-ignored", "deflate/decode.rs", "if size != self.size as u32 {", "if false {"),
    ("window-unbounded", "io.rs", "if first > self.keep.max(1 << 17) {", "if first > self.keep.max(1 << 28) {"),
    ("window-reach", "io.rs", "if dist == 0 || dist > self.history() || dist > self.keep {\n            return Err", "if dist == 0 {\n            return Err"),
    ("limit-ignored", "reader.rs", "if self.win.total() > self.limits.max_output {", "if false {"),
    ("lz4-length-255", "lz4.rs", "if b != 255 {\n                return Ok(n);", "if b < 254 {\n                return Ok(n);"),
    ("lz4-last-literals", "lz4.rs", "const LAST_LITERALS: usize = 5;", "const LAST_LITERALS: usize = 2;"),
    ("bzip2-run-reset", "bzip2/decode.rs", "o.run = 0;\n                        continue;", "o.run = 1;\n                        continue;"),
    ("bzip2-mtf", "bzip2/decode.rs", "order.copy_within(0..i, 1);\n            order[0] = v;", "order.swap(0, i);"),
    ("sais-type", "sais.rs", "s[i] < s[i + 1] || (s[i] == s[i + 1] && stype[i + 1])", "s[i] < s[i + 1]"),
    ("xz-index-ignored", "xz/container.rs", "if sizes.finish() != self.sizes.finish() {", "if false {"),
    ("lzma-short-rep-state", "xz/lzma.rs", "        9\n    } else {\n        11", "        9\n    } else {\n        10"),
    ("lzma-align", "xz/lzma.rs", "(rc.direct(k - 4)? << 4)", "(rc.direct(k - 4)? << 3)"),
    ("matched-literal", "xz/lzma.rs", "offs &= if b == 1 { mbit } else { !mbit };", "offs &= if b == 1 { mbit } else { mbit };"),
    ("cm-crc-ignored", "cm.rs", "if b.crc != b.want {", "if false {"),
    ("cm-match-unchecked", "cm.rs", "if predicted >> (8 - self.bit_pos) == self.c0 {", "if predicted >> (8 - self.bit_pos) != self.c0 {"),
    ("package-merge", "huffman.rs", "let mut take = 2 * n - 2;", "let mut take = 2 * n - 3;"),
    ("archive-range", "archive.rs", "f.start + f.size as u64 <= offset", "f.start + f.size as u64 <= offset + 1"),
    ("thread-order", "parallel.rs", "*slots[i].lock().unwrap() = Some(r);", "*slots[jobs - 1 - i].lock().unwrap() = Some(r);"),
]


def main():
    scratch = os.path.join(sys.argv[1], "mutant")
    only = sys.argv[2] if len(sys.argv) > 2 else ""
    survivors = []
    ran = 0
    for name, path, old, new in MUTANTS:
        if only not in name:
            continue
        shutil.rmtree(scratch, ignore_errors=True)
        shutil.copytree(ROOT, scratch, ignore=shutil.ignore_patterns("target", "node_modules", ".git", "web"))
        file = os.path.join(scratch, SRC, path)
        text = open(file).read()
        if text.count(old) < 1:
            raise SystemExit(f"{name}: pattern not found in {path}")
        open(file, "w").write(text.replace(old, new))
        r = subprocess.run(["cargo", "test", "-q", "-p", "winnowpress"], cwd=scratch, capture_output=True, text=True,
                           env={**os.environ, "CARGO_TARGET_DIR": scratch + "-target", "RUST_TEST_THREADS": os.environ.get("RUST_TEST_THREADS", "3")})
        out = r.stdout + r.stderr
        ran += 1
        if "could not compile" in out:
            verdict = "DOES NOT COMPILE"
            survivors.append(name)
        elif r.returncode:
            failed = sorted({line.strip() for line in out.splitlines()
                             if line.startswith("    ") and line.strip().replace("_", "").replace("::", "").isalnum()})
            verdict = "caught by " + (", ".join(failed[:3]) or "a crash")
        else:
            verdict = "SURVIVED"
            survivors.append(name)
        print(f"{name}: {verdict}", flush=True)
    shutil.rmtree(scratch, ignore_errors=True)
    print(f"{ran} planted bugs, {ran - len(survivors)} caught")
    sys.exit(bool(survivors))


if __name__ == "__main__":
    main()
