use crate::{copy, Case, Rng};

fn put_len(b: &mut Vec<u8>, mut n: usize) {
    while n >= 255 {
        b.push(255);
        n -= 255;
    }
    b.push(n as u8);
}

/// One block, appended to `out`; matches may reach `floor` and beyond.
fn block(rng: &mut Rng, out: &mut Vec<u8>, floor: usize, cap: usize) -> Vec<u8> {
    let mut b = Vec::new();
    let start = out.len();
    loop {
        let lits = [0, 1, 14, 15, 16, 269, 270, 271, rng.skewed(0, 2000)][rng.below(9)];
        let room = cap - (out.len() - start);
        let reach = (out.len() + lits - floor).min(65535);
        let len = [4, 5, 18, 19, 20, 273, 274, 275, rng.skewed(4, 5000)][rng.below(9)];
        // Keep the closing literals legal: at least twelve.
        if rng.chance(12) || reach == 0 || lits + len + 12 > room {
            let n = rng.range(12, 40).min(room);
            b.push((n.min(15) << 4) as u8);
            if n >= 15 {
                put_len(&mut b, n - 15);
            }
            let d = rng.bytes(n, 20);
            b.extend_from_slice(&d);
            out.extend(d);
            return b;
        }
        let dist = match rng.below(4) {
            0 => 1,
            1 => reach,
            _ => rng.skewed(1, reach),
        };
        b.push((lits.min(15) << 4 | (len - 4).min(15)) as u8);
        if lits >= 15 {
            put_len(&mut b, lits - 15);
        }
        let d = rng.bytes(lits, 20);
        b.extend_from_slice(&d);
        out.extend(d);
        b.extend_from_slice(&(dist as u16).to_le_bytes());
        if len >= 19 {
            put_len(&mut b, len - 19);
        }
        copy(out, dist, len);
    }
}

fn rotl(x: u32, n: u32) -> u32 {
    x.rotate_left(n)
}
/// xxHash-32 for short inputs, enough for frame headers.
fn xxh32_short(d: &[u8]) -> u32 {
    assert!(d.len() < 16);
    let (p1, p2, p3, p4, p5) = (
        0x9E3779B1u32,
        0x85EBCA77u32,
        0xC2B2AE3Du32,
        0x27D4EB2Fu32,
        0x165667B1u32,
    );
    let mut h = p5.wrapping_add(d.len() as u32);
    let words = d.len() / 4;
    for c in d.chunks_exact(4) {
        let w = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
        h = rotl(h.wrapping_add(w.wrapping_mul(p3)), 17).wrapping_mul(p4);
    }
    for &b in &d[words * 4..] {
        h = rotl(h.wrapping_add((b as u32).wrapping_mul(p5)), 11).wrapping_mul(p1);
    }
    h = (h ^ h >> 15).wrapping_mul(p2);
    h = (h ^ h >> 13).wrapping_mul(p3);
    h ^ h >> 16
}

fn frame(rng: &mut Rng, out: &mut Vec<u8>) -> Vec<u8> {
    let linked = rng.chance(2);
    let code = rng.range(4, 7);
    let cap = 1usize << (8 + 2 * code);
    let start = out.len();
    let mut blocks = Vec::new();
    for _ in 0..rng.below(5) {
        if rng.chance(4) {
            let n = rng.skewed(1, 3000);
            let d = rng.bytes(n, 36);
            blocks.extend_from_slice(&(n as u32 | 1 << 31).to_le_bytes());
            blocks.extend_from_slice(&d);
            out.extend(d);
        } else {
            let floor = if linked { start } else { out.len() };
            let b = block(rng, out, floor, cap);
            blocks.extend_from_slice(&(b.len() as u32).to_le_bytes());
            blocks.extend(b);
        }
    }
    let mut head = vec![0x40 | (!linked as u8) << 5, (code as u8) << 4];
    if rng.chance(2) {
        head[0] |= 8;
        head.extend_from_slice(&((out.len() - start) as u64).to_le_bytes());
    }
    let mut s = 0x184D2204u32.to_le_bytes().to_vec();
    s.extend_from_slice(&head);
    s.push((xxh32_short(&head) >> 8) as u8);
    s.extend(blocks);
    s.extend_from_slice(&[0; 4]);
    s
}

pub fn cases(rng: &mut Rng, v: &mut Vec<Case>) {
    for i in 0..10 {
        let mut want = Vec::new();
        let mut stream = Vec::new();
        for _ in 0..rng.range(1, 3) {
            if rng.chance(3) {
                stream.extend_from_slice(&(0x184D2A50u32 + rng.below(16) as u32).to_le_bytes());
                let n = rng.below(50);
                stream.extend_from_slice(&(n as u32).to_le_bytes());
                stream.extend(rng.bytes(n, 36));
            }
            stream.extend(frame(rng, &mut want));
        }
        v.push(Case {
            name: format!("lz4-{i}"),
            format: "lz4",
            stream,
            want: Some(want),
        });
    }
    // An offset of zero, and one past the start.
    for (name, off) in [("zero-offset", 0u16), ("far-offset", 2)] {
        let head = [0x60u8, 0x40];
        let mut s = 0x184D2204u32.to_le_bytes().to_vec();
        s.extend_from_slice(&head);
        s.push((xxh32_short(&head) >> 8) as u8);
        let mut b = vec![0x10, b'a'];
        b.extend_from_slice(&off.to_le_bytes());
        b.extend_from_slice(b"\xC0abcdefghijkl");
        s.extend_from_slice(&(b.len() as u32).to_le_bytes());
        s.extend(b);
        s.extend_from_slice(&[0; 4]);
        v.push(Case {
            name: format!("lz4-bad-{name}"),
            format: "lz4",
            stream: s,
            want: None,
        });
    }
}
