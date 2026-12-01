//! Round trips and structural properties over generated inputs.

use std::io::Read;
use winnowpress::zstd::{self, Dictionary, ZstdOptions};
use winnowpress::*;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 24
    }
    fn below(&mut self, n: usize) -> usize {
        self.next() as usize % n
    }
}

fn text(r: &mut Rng, n: usize) -> Vec<u8> {
    const W: [&str; 12] = [
        "grain", "chaff", "wind", "sieve", "the", "of", "harvest", "and", "a", "river", "stone", "field",
    ];
    let mut s = String::new();
    while s.len() < n {
        let i = r.below(12).min(r.below(12));
        s.push_str(W[i]);
        s.push(if r.below(9) == 0 { '\n' } else { ' ' });
        if r.below(5) == 0 {
            s.push_str(&r.below(1000).to_string());
        }
    }
    s.truncate(n);
    s.into_bytes()
}

fn inputs() -> Vec<Vec<u8>> {
    let mut r = Rng(11);
    let mut v: Vec<Vec<u8>> = vec![vec![], b"a".to_vec(), b"ab".to_vec(), b"aaaa".to_vec(), vec![0; 70_000]];
    for n in [
        5, 6, 7, 8, 12, 13, 31, 32, 255, 256, 1023, 1024, 65535, 65536, 65537, 131072, 131073, 200_001,
    ] {
        v.push(text(&mut r, n));
    }
    for n in [3, 100, 65536, 70_000, 140_000] {
        v.push((0..n).map(|_| r.next() as u8).collect());
    }
    // Structured noise: copies from random distances with random edits.
    for _ in 0..12 {
        let mut d: Vec<u8> = (0..64).map(|_| r.next() as u8).collect();
        let n = 1000 + r.below(90_000);
        while d.len() < n {
            let len = 1 + r.below(300);
            let dist = 1 + r.below(d.len());
            for _ in 0..len {
                d.push(d[d.len() - dist]);
            }
            for _ in 0..r.below(6) {
                d.push(r.below(1 + r.0 as usize % 256) as u8);
            }
        }
        v.push(d);
    }
    v
}

#[test]
fn every_format_and_level_round_trips() {
    for d in inputs() {
        for f in Format::ALL {
            let levels: Vec<u32> = match f {
                Format::Xz => vec![0, 2, 6, 9],
                Format::Zstd => vec![1, 2, 3, 4, 6, 8, 12, 13, 16, 19],
                Format::Cm => vec![1],
                _ => (0..=max_level(f)).step_by(3).chain([max_level(f)]).collect(),
            };
            if f == Format::Cm && d.len() > 80_000 {
                continue;
            }
            for l in levels {
                let c = compress(f, &d, l, 1);
                let got = decompress(f, &c).unwrap_or_else(|e| panic!("{} {l} len {}: {e}", f.name(), d.len()));
                assert!(got == d, "{} level {l} length {}", f.name(), d.len());
                if f != Format::Deflate {
                    assert_eq!(Format::detect(&c), Some(f));
                }
                // No format may expand noise by much; bzip2 spends the most on headers.
                assert!(
                    c.len() <= d.len() + d.len() / 64 + 200,
                    "{} {l}: {} -> {}",
                    f.name(),
                    d.len(),
                    c.len()
                );
            }
        }
    }
}

#[test]
fn thread_count_never_changes_the_output() {
    let mut r = Rng(5);
    let d = text(&mut r, 9_500_000);
    for (f, l) in [
        (Format::Gzip, 4),
        (Format::Zstd, 2),
        (Format::Bzip2, 1),
        (Format::Lz4, 3),
        (Format::Xz, 0),
    ] {
        let one = compress(f, &d, l, 1);
        assert!(one == compress(f, &d, l, 4), "{}", f.name());
        assert!(one == compress(f, &d, l, 3), "{}", f.name());
        assert!(decompress(f, &one).unwrap() == d);
    }
}

/// Text and noise in turn, long enough to cross every chunk, block and job size.
#[test]
fn large_mixed_input_round_trips() {
    let mut r = Rng(6);
    let mut d = Vec::new();
    while d.len() < 3_300_000 {
        let n = 1 + r.below(250_000);
        d.extend(text(&mut r, n));
        let n = 1 + r.below(180_000);
        d.extend((0..n).map(|_| r.next() as u8));
        let at = r.below(d.len());
        let n = r.below(40_000).min(d.len() - at);
        d.extend_from_within(at..at + n);
    }
    for (f, l) in [
        (Format::Gzip, 1),
        (Format::Gzip, 6),
        (Format::Gzip, 10),
        (Format::Zstd, 1),
        (Format::Zstd, 9),
        (Format::Zstd, 13),
        (Format::Zstd, 17),
        (Format::Lz4, 2),
        (Format::Lz4, 9),
        (Format::Bzip2, 9),
        (Format::Xz, 3),
    ] {
        let c = compress(f, &d, l, 4);
        let got = decompress(f, &c).unwrap_or_else(|e| panic!("{} {l}: {e}", f.name()));
        assert!(got == d, "{} level {l}", f.name());
    }
}

/// Hands out one byte, or a few, per call.
struct Drip<'a>(&'a [u8], Rng);
impl Read for Drip<'_> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let n = (1 + self.1.below(3)).min(b.len()).min(self.0.len());
        b[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

#[test]
fn input_and_output_granularity_do_not_matter() {
    let mut r = Rng(3);
    let mut d = text(&mut r, 150_000);
    d.extend((0..30_000).map(|_| r.next() as u8));
    for f in Format::ALL {
        let data = if f == Format::Cm { &d[..20_000] } else { &d };
        let c = compress(f, data, 5.min(max_level(f)), 1);
        let mut rd = Reader::new(Drip(&c, Rng(9)), f).unwrap();
        let mut out = Vec::new();
        let mut small = [0u8; 37];
        loop {
            let n = rd.read(&mut small).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&small[..n]);
        }
        assert!(out == data, "{}", f.name());
        assert_eq!(rd.read(&mut small).unwrap(), 0, "the end stays the end");
    }
}

#[test]
fn concatenated_streams_decode_in_sequence() {
    for f in [Format::Gzip, Format::Zstd, Format::Lz4, Format::Bzip2, Format::Xz] {
        let parts: [&[u8]; 4] = [b"first part, ", b"", b"second part, ", &[b'z'; 5000]];
        let joined: Vec<u8> = parts.iter().flat_map(|p| compress(f, p, 3, 1)).collect();
        assert!(decompress(f, &joined).unwrap() == parts.concat(), "{}", f.name());
    }
    let mut s = zstd::skippable(b"anything", 3);
    s.extend(zstd::compress(b"body", 3, 1));
    s.extend(zstd::skippable(b"", 15));
    assert_eq!(decompress(Format::Zstd, &s).unwrap(), b"body");
}

#[test]
fn higher_effort_is_worth_it() {
    let mut r = Rng(21);
    let d = text(&mut r, 400_000);
    let size = |f, l| compress(f, &d, l, 1).len();
    assert!(size(Format::Gzip, 10) < size(Format::Gzip, 9));
    assert!(size(Format::Gzip, 9) < size(Format::Gzip, 1));
    assert!(size(Format::Zstd, 19) < size(Format::Zstd, 9));
    assert!(size(Format::Zstd, 9) < size(Format::Zstd, 1));
    assert!(size(Format::Lz4, 9) < size(Format::Lz4, 3));
    assert!(size(Format::Xz, 9) <= size(Format::Xz, 0));
    let others = Format::ALL
        .iter()
        .filter(|f| **f != Format::Cm)
        .map(|&f| size(f, max_level(f)))
        .min()
        .unwrap();
    assert!(
        size(Format::Cm, 1) < others,
        "context mixing is the strongest model here"
    );
}

#[test]
fn long_distance_matching_reaches_past_the_level_window() {
    let mut r = Rng(77);
    let block: Vec<u8> = (0..300_000).map(|_| r.next() as u8).collect();
    let mut d = block.clone();
    d.extend((0..3_000_000).map(|_| r.next() as u8));
    d.extend_from_slice(&block);
    let o = ZstdOptions {
        level: 1,
        ..Default::default()
    };
    let plain = zstd::compress_with(&d, &o, None);
    let long = zstd::compress_with(&d, &ZstdOptions { long: Some(24), ..o }, None);
    assert!(decompress(Format::Zstd, &long).unwrap() == d);
    assert!(plain.len() - long.len() > 290_000, "{} {}", plain.len(), long.len());
}

#[test]
fn trained_dictionaries_help_small_records() {
    let mut r = Rng(8);
    let mut record = |i: usize| {
        format!(
            "{{\"id\":{},\"kind\":\"reading\",\"station\":\"field-{}\",\"moisture\":{}.{},\"status\":\"ok\"}}",
            i * 7919,
            r.below(40),
            r.below(100),
            r.below(10)
        )
        .into_bytes()
    };
    let samples: Vec<Vec<u8>> = (0..300).map(&mut record).collect();
    let refs: Vec<&[u8]> = samples.iter().map(|s| &s[..]).collect();
    let dict = zstd::train(&refs, 4096, 4242).unwrap();
    assert!(dict.len() <= 4096);
    let d = Dictionary::parse(&dict).unwrap();
    assert_eq!(d.id, 4242);
    let (mut with, mut without, mut raw) = (0, 0, 0);
    for i in 1000..1100 {
        let s = record(i);
        let c = zstd::compress_with(
            &s,
            &ZstdOptions {
                level: 9,
                ..Default::default()
            },
            Some(&d),
        );
        assert!(decompress_with(Format::Zstd, &c, &Limits::default(), &dict).unwrap() == s);
        assert!(
            matches!(decompress(Format::Zstd, &c), Err(Error::Dictionary(_))),
            "the frame names its dictionary"
        );
        with += c.len();
        without += zstd::compress(&s, 9, 1).len();
        raw += s.len();
    }
    assert!(with * 2 < without && without <= raw + 2000, "{with} {without} {raw}");
}

/// A model change that still round-trips would silently orphan old files.
#[test]
fn context_mixing_bitstream_is_pinned() {
    let d = b"winnow the grain, winnow the chaff; the wind takes the chaff. ".repeat(40);
    let c = cm::compress(&d, 1);
    assert_eq!((c.len(), checksum::xxh64(&c)), (77, 15863104834024449029));
}

#[test]
fn archives_read_ranges_without_decoding_everything() {
    let mut r = Rng(4);
    let files: Vec<(String, Vec<u8>)> = (0..9).map(|i| (format!("f{i}"), text(&mut r, i * 9000))).collect();
    let all: Vec<u8> = files.iter().flat_map(|f| f.1.clone()).collect();
    let a = archive::create(&files, 16 << 10, 5, 2);
    assert!(decompress(Format::Zstd, &a).unwrap() == all);
    let ar = archive::Archive::open(&a).unwrap();
    for (e, f) in ar.entries.iter().zip(&files) {
        assert_eq!(e.name, f.0);
        assert!(ar.read(e).unwrap() == f.1);
    }
    for _ in 0..200 {
        let x = r.below(all.len() + 1);
        let n = r.below(all.len() - x + 1).min(20_000);
        let (d, frames) = ar.read_at(x as u64, n as u64).unwrap();
        assert!(d == all[x..x + n]);
        assert!(frames <= n / (16 << 10) + 2);
    }
    for edge in (0..=all.len()).step_by(16 << 10) {
        for x in edge.saturating_sub(2)..(edge + 2).min(all.len()) {
            for n in 0..4.min(all.len() - x + 1) {
                assert!(ar.read_at(x as u64, n as u64).unwrap().0 == all[x..x + n], "{x} {n}");
            }
        }
    }
    assert!(ar.read_at(all.len() as u64, 1).is_err());
    for i in 0..a.len().min(4000) {
        let at = a.len() - 1 - i;
        let mut bad = a.clone();
        bad[at] ^= 1 << (i % 8);
        if let Ok(ar) = archive::Archive::open(&bad) {
            for (e, f) in ar.entries.iter().zip(&files) {
                if let Ok(d) = ar.read(e) {
                    assert!(d == f.1, "damage went unnoticed at {at}");
                }
            }
        }
    }
}

#[test]
fn inspection_accounts_for_every_byte() {
    let mut r = Rng(2);
    let d = text(&mut r, 30_000);
    for f in Format::ALL {
        let c = compress(f, &d, default_level(f), 1);
        let a = inspect::inspect(f, &c, &Limits::default(), &[], 1 << 20).unwrap();
        assert!(a.error.is_none() && a.output == d);
        let costs = a.record.bit_costs();
        assert_eq!(costs.len(), d.len(), "{}", f.name());
        // Charged bits never exceed the stream, and cover most of it.
        let total: f64 = costs.iter().map(|&x| x as f64).sum();
        let bits = c.len() as f64 * 8.0;
        assert!(
            total <= bits * 1.001 && total > bits * 0.85,
            "{}: {total} of {bits}",
            f.name()
        );
        for s in &a.record.sections {
            assert!(
                s.bit_start <= s.bit_end && s.bit_end <= bits as u64 && s.out_end <= d.len() as u64,
                "{s:?}"
            );
        }
        assert!(a.json(true).matches('{').count() == a.json(true).matches('}').count());
    }
}
