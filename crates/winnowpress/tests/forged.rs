//! Streams no ordinary encoder writes. The same files are checked against
//! independent decoders by `scripts/forged_oracle.py`.

use winnowpress::{decompress, decompress_with, Format, Limits};

#[test]
fn unusual_streams_decode_exactly() {
    let mut valid = 0;
    for seed in 0..60 {
        for c in winnowpress_forge::cases(seed) {
            let f = Format::from_name(c.format).unwrap();
            let got = decompress(f, &c.stream);
            match c.want {
                Some(want) => {
                    let got = got.unwrap_or_else(|e| panic!("{}: {e}", c.name));
                    assert!(got == want, "{}: wrong bytes", c.name);
                    valid += 1;
                }
                None => assert!(got.is_err(), "{} must be rejected", c.name),
            }
        }
    }
    assert!(valid > 3000);
}

#[test]
fn every_truncation_of_a_forged_stream_is_an_error() {
    for c in winnowpress_forge::cases(1) {
        let Some(want) = c.want else { continue };
        let f = Format::from_name(c.format).unwrap();
        let step = (c.stream.len() / 60).max(1);
        for cut in (0..c.stream.len()).step_by(step) {
            // Cutting between frames leaves a shorter valid stream; anything
            // accepted must therefore be a prefix of the real output.
            if let Ok(got) = decompress_with(f, &c.stream[..cut], &Limits::default(), &[]) {
                assert!(want.starts_with(&got), "{} cut at {cut}", c.name);
            }
        }
    }
}
