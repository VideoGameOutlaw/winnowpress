use std::fmt;

/// Everything that can go wrong while decoding. Encoders do not fail.
#[derive(Debug)]
pub enum Error {
    /// The input ended in the middle of a stream.
    UnexpectedEof,
    /// The bytes violate the format; the text names the rule that was broken.
    Corrupt(&'static str),
    /// A stored checksum does not match the decoded data.
    Checksum(&'static str),
    /// A caller-supplied limit was reached.
    Limit(&'static str),
    /// Valid, but uses a feature this crate does not implement.
    Unsupported(&'static str),
    /// The stream needs a dictionary that was not supplied, or a different one.
    Dictionary(&'static str),
    Io(std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnexpectedEof => write!(f, "unexpected end of input"),
            Error::Corrupt(s) => write!(f, "corrupt stream: {s}"),
            Error::Checksum(s) => write!(f, "checksum mismatch: {s}"),
            Error::Limit(s) => write!(f, "limit exceeded: {s}"),
            Error::Unsupported(s) => write!(f, "unsupported feature: {s}"),
            Error::Dictionary(s) => write!(f, "dictionary: {s}"),
            Error::Io(e) => write!(f, "i/o error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<Error> for std::io::Error {
    fn from(e: Error) -> Self {
        match e {
            Error::Io(e) => e,
            Error::UnexpectedEof => std::io::Error::new(std::io::ErrorKind::UnexpectedEof, e),
            e => std::io::Error::new(std::io::ErrorKind::InvalidData, e),
        }
    }
}
