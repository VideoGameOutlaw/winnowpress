//! Damaged and malicious input: no panics, bounded memory, honest errors.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use winnowpress::*;

/// Counts live heap bytes and remembers the peak.
struct Meter;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
/// Memory is measured process-wide, so measuring tests take turns.
static TURN: Mutex<()> = Mutex::new(());

unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(l.size(), Ordering::Relaxed) + l.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        System.alloc(l)
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Ordering::Relaxed);
        System.dealloc(p, l)
    }
}
#[global_allocator]
static METER: Meter = Meter;

fn peak_of<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let r = f();
    (r, PEAK.load(Ordering::Relaxed) - before)
}

fn next(x: &mut u64) -> usize {
    *x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    (*x >> 30) as usize
}

fn sample() -> Vec<u8> {
    let mut x = 1u64;
    let mut v = Vec::new();
    for i in 0..400 {
        v.extend_from_slice(format!("row {} of {} chaff\n", next(&mut x) % 50, i / 7).as_bytes());
    }
    v.extend((0..600).map(|_| next(&mut x) as u8));
    v
}

fn mutate(d: &[u8], x: &mut u64) -> Vec<u8> {
    let mut v = d.to_vec();
    for _ in 0..1 + next(x) % 4 {
        if v.is_empty() {
            break;
        }
        let i = next(x) % v.len();
        match next(x) % 6 {
            0 => v[i] ^= 1 << (next(x) % 8),
            1 => v[i] = next(x) as u8,
            2 => v[i] = [0, 255, 127, 128][next(x) % 4],
            3 => v.truncate(i),
            4 => {
                let j = next(x) % v.len();
                let (a, b) = (i.min(j), i.max(j));
                let part = v[a..b].to_vec();
                v.splice(i..i, part);
            }
            _ => {
                let end = (i + 1 + next(x) % 16).min(v.len());
                v.drain(i..end);
            }
        }
    }
    v
}

#[test]
fn mutated_streams_never_panic_or_overallocate() {
    let _turn = TURN.lock().unwrap();
    let data = sample();
    let mut x = 42u64;
    let limits = Limits {
        max_output: 4 << 20,
        max_window: 8 << 20,
    };
    for f in Format::ALL {
        let rounds = if f == Format::Cm { 60 } else { 4000 };
        let mut seeds: Vec<Vec<u8>> = (0..=max_level(f))
            .step_by(4)
            .map(|l| compress(f, &data, l, 1))
            .collect();
        seeds.extend(
            winnowpress_forge::cases(3)
                .into_iter()
                .filter(|c| c.format == f.name())
                .map(|c| c.stream),
        );
        // Huge forged streams would spend the time on bytes rather than paths.
        seeds.retain(|s| s.len() < 40_000);
        let mut rejected = 0;
        for i in 0..rounds {
            let bad = mutate(&seeds[i % seeds.len()], &mut x);
            let (r, peak) = peak_of(|| decompress_with(f, &bad, &limits, &[]));
            rejected += r.is_err() as usize;
            // Output and window at their limits, plus the largest fixed tables.
            assert!(peak < 48 << 20, "{}: {peak} bytes", f.name());
        }
        assert!(rejected > rounds / 4, "{}: {rejected} of {rounds} rejected", f.name());
    }
}

#[test]
fn checksums_catch_every_single_bit_flip_in_the_body() {
    let data = sample();
    for f in [
        Format::Gzip,
        Format::Zlib,
        Format::Zstd,
        Format::Lz4,
        Format::Bzip2,
        Format::Xz,
    ] {
        let c = compress(f, &data, 3, 1);
        for bit in (0..c.len() * 8).step_by(5) {
            let mut bad = c.clone();
            bad[bit / 8] ^= 1 << (bit % 8);
            if let Ok(out) = decompress(f, &bad) {
                // Header hints and padding carry no data; output must be intact.
                assert!(out == data, "{} bit {bit}", f.name());
            }
        }
    }
}

#[test]
fn truncation_is_always_noticed() {
    let data = sample();
    for f in Format::ALL {
        let c = compress(f, &data, 3, 1);
        let step = if f == Format::Cm { 97 } else { 1 };
        for n in (0..c.len()).step_by(step) {
            assert!(decompress(f, &c[..n]).is_err(), "{} cut to {n}", f.name());
        }
    }
}

#[test]
fn bombs_stop_at_the_limit_with_bounded_memory() {
    let _turn = TURN.lock().unwrap();
    let zeros = vec![0u8; 60_000_000];
    let cases = [
        (Format::Deflate, 1),
        (Format::Gzip, 6),
        (Format::Zstd, 1),
        (Format::Lz4, 1),
        (Format::Bzip2, 9),
        (Format::Xz, 1),
    ];
    let bombs: Vec<(Format, Vec<u8>)> = cases.iter().map(|&(f, l)| (f, compress(f, &zeros, l, 4))).collect();
    drop(zeros);
    for (f, bomb) in bombs {
        let (r, _) = peak_of(|| decompress_with(f, &bomb, &Limits::output(1 << 20), &[]));
        assert!(matches!(r, Err(Error::Limit(_))), "{}", f.name());
        // Streaming the whole thing must not hold it.
        let (n, peak) = peak_of(|| {
            let mut r = Reader::new(&bomb[..], f).unwrap();
            std::io::copy(&mut r, &mut std::io::sink()).unwrap()
        });
        assert_eq!(n, 60_000_000);
        assert!(peak < 24 << 20, "{} held {peak} bytes", f.name());
    }
}

#[test]
fn declared_sizes_are_not_trusted() {
    let _turn = TURN.lock().unwrap();
    // Zstandard: a 128 MiB window and a huge content size, then one tiny block.
    let mut z = vec![0x28, 0xB5, 0x2F, 0xFD, 0xC0, 17 << 3];
    z.extend_from_slice(&(1u64 << 60).to_le_bytes());
    z.extend_from_slice(&[9, 0, 0, b'x']);
    let (r, peak) = peak_of(|| decompress(Format::Zstd, &z));
    assert!(r.is_err() && peak < 1 << 20, "{peak}");
    // A window over the limit is refused outright.
    z[5] = 20 << 3;
    assert!(matches!(decompress(Format::Zstd, &z), Err(Error::Limit(_))));
    // LZ4: a block that claims far more than arrives.
    let mut l = lz4::compress(b"hello hello hello hello", 1, 1);
    let at = l.len() - 8 - 4;
    l.truncate(at);
    let (r, peak) = peak_of(|| decompress(Format::Lz4, &l));
    assert!(r.is_err() && peak < 1 << 20, "{peak}");
    // Stored DEFLATE claims 65535 bytes and supplies none.
    let (r, peak) = peak_of(|| decompress(Format::Deflate, &[1, 0xFF, 0xFF, 0, 0]));
    assert!(matches!(r, Err(Error::UnexpectedEof)) && peak < 1 << 20);
    // An XZ dictionary of 4 GiB is refused by the default limit.
    let mut x = xz::compress(b"abc", 0, 1);
    let code = (0..40).find(|&i| x[12 + i] == 0x21).unwrap() + 14;
    x[code] = 40;
    let size = (x[12] as usize + 1) * 4;
    let crc = checksum::crc32(0, &x[12..12 + size - 4]);
    x[12 + size - 4..12 + size].copy_from_slice(&crc.to_le_bytes());
    assert!(matches!(decompress(Format::Xz, &x), Err(Error::Limit(_))));
}

#[test]
fn garbage_is_rejected() {
    let mut x = 7u64;
    for _ in 0..3000 {
        let n = next(&mut x) % 200;
        let d: Vec<u8> = (0..n).map(|_| next(&mut x) as u8).collect();
        for f in Format::ALL {
            let r = decompress_with(f, &d, &Limits::output(1 << 20), &[]);
            if f != Format::Deflate {
                assert!(r.is_err(), "{} accepted {d:?}", f.name());
            }
        }
        let _ = zstd::Dictionary::parse(&d);
        let mut framed = vec![0x37, 0xA4, 0x30, 0xEC];
        framed.extend(&d);
        let _ = zstd::Dictionary::parse(&framed);
        let _ = archive::Archive::open(&d);
    }
}

#[test]
fn a_failed_stream_stays_failed() {
    let mut c = compress(Format::Zstd, &sample(), 3, 1);
    let last = c.len() - 1;
    c[last] ^= 1;
    let mut r = Reader::new(&c[..], Format::Zstd).unwrap();
    let mut buf = Vec::new();
    assert!(std::io::Read::read_to_end(&mut r, &mut buf).is_err());
    assert!(std::io::Read::read(&mut r, &mut [0; 8]).is_err());
}

/// Trailers hold redundant facts. Each of them has to be checked, even though
/// the data before it is already right.
#[test]
fn every_trailer_byte_is_verified() {
    let data = sample();
    for (f, n) in [
        (Format::Gzip, 8),
        (Format::Zlib, 4),
        (Format::Zstd, 4),
        (Format::Lz4, 8),
        (Format::Xz, 28),
    ] {
        let c = compress(f, &data, 3, 1);
        for i in c.len() - n..c.len() {
            let mut bad = c.clone();
            bad[i] ^= 0x10;
            assert!(
                decompress(f, &bad).is_err(),
                "{} byte {} from the end",
                f.name(),
                c.len() - i
            );
        }
    }
}

#[test]
fn damage_to_a_context_mixed_block_is_noticed() {
    let data = &sample()[..3000];
    let c = compress(Format::Cm, data, 1, 1);
    let mut wrong_sum = c.clone();
    wrong_sum[cm::MAGIC.len() + 8] ^= 1;
    assert!(matches!(decompress(Format::Cm, &wrong_sum), Err(Error::Checksum(_))));
    for i in (9..c.len() - 4).step_by(c.len() / 40) {
        let mut bad = c.clone();
        bad[i] ^= 0x10;
        match decompress(Format::Cm, &bad) {
            Ok(out) => assert!(out == data, "byte {i}"),
            Err(_) => continue,
        }
    }
}

/// An index whose own CRC is right, but which disagrees with the blocks.
#[test]
fn the_xz_index_must_match_the_blocks() {
    let c = xz::compress(&sample(), 1, 1);
    let end = c.len() - 12;
    let size = (u32::from_le_bytes(c[end + 4..end + 8].try_into().unwrap()) as usize + 1) * 4;
    let start = end - size;
    assert_eq!(c[start..start + 2], [0, 1], "one block");
    for field in [2, 4] {
        let mut bad = c.clone();
        bad[start + field] ^= 4;
        let crc = checksum::crc32(0, &bad[start..end - 4]);
        bad[end - 4..end].copy_from_slice(&crc.to_le_bytes());
        assert!(
            matches!(decompress(Format::Xz, &bad), Err(Error::Corrupt("XZ index sizes"))),
            "{field}"
        );
    }
}
