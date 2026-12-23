//! DEFLATE codecs for the three formats of the Compression Standard.

use std::fmt;
use std::io::{self, Read, Write};

use flate2::bufread::{DeflateDecoder, GzDecoder, ZlibDecoder};
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use flate2::Compression;

/// Why a codec call failed. Both cases are a `TypeError` to a script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompressionError {
    /// The format name is not `gzip`, `deflate` or `deflate-raw`.
    UnsupportedFormat(String),
    /// The input is corrupt, truncated, or followed by trailing bytes.
    InvalidData,
}

impl fmt::Display for CompressionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormat(name) => {
                write!(f, "Unsupported compression format: '{name}'")
            }
            Self::InvalidData => f.write_str("The compressed data was not valid"),
        }
    }
}

impl From<io::Error> for CompressionError {
    fn from(_: io::Error) -> Self {
        Self::InvalidData
    }
}

/// Compress `bytes` as `"gzip"` (RFC 1952), `"deflate"` (zlib, RFC 1950) or
/// `"deflate-raw"` (RFC 1951).
pub fn compress(format: &str, bytes: &[u8]) -> Result<Vec<u8>, CompressionError> {
    let level = Compression::default();
    let out = match format {
        "gzip" => {
            let mut encoder = GzEncoder::new(Vec::new(), level);
            encoder.write_all(bytes)?;
            encoder.finish()?
        }
        "deflate" => {
            let mut encoder = ZlibEncoder::new(Vec::new(), level);
            encoder.write_all(bytes)?;
            encoder.finish()?
        }
        "deflate-raw" => {
            let mut encoder = DeflateEncoder::new(Vec::new(), level);
            encoder.write_all(bytes)?;
            encoder.finish()?
        }
        other => return Err(CompressionError::UnsupportedFormat(other.to_string())),
    };
    Ok(out)
}

/// Decompress one complete stream in `format` (see [`compress`]). Bytes left
/// over after the end of the stream are an error, as the standard requires.
pub fn decompress(format: &str, bytes: &[u8]) -> Result<Vec<u8>, CompressionError> {
    let mut out = Vec::new();
    let rest = match format {
        "gzip" => {
            let mut decoder = GzDecoder::new(bytes);
            decoder.read_to_end(&mut out)?;
            decoder.into_inner()
        }
        "deflate" => {
            let mut decoder = ZlibDecoder::new(bytes);
            decoder.read_to_end(&mut out)?;
            decoder.into_inner()
        }
        "deflate-raw" => {
            let mut decoder = DeflateDecoder::new(bytes);
            decoder.read_to_end(&mut out)?;
            decoder.into_inner()
        }
        other => return Err(CompressionError::UnsupportedFormat(other.to_string())),
    };
    if !rest.is_empty() {
        return Err(CompressionError::InvalidData);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMATS: [&str; 3] = ["gzip", "deflate", "deflate-raw"];

    #[test]
    fn every_format_round_trips() {
        for format in FORMATS {
            for input in [&b""[..], b"hello hello"] {
                let packed = compress(format, input).unwrap();
                assert_eq!(decompress(format, &packed).unwrap(), input, "{format}");
            }
        }
    }

    #[test]
    fn truncated_and_trailing_input_is_rejected() {
        for format in FORMATS {
            let mut packed = compress(format, b"hello hello").unwrap();
            let cut = &packed[..packed.len() - 1];
            assert_eq!(decompress(format, cut), Err(CompressionError::InvalidData));
            assert_eq!(decompress(format, b""), Err(CompressionError::InvalidData));
            packed.push(0);
            assert_eq!(decompress(format, &packed), Err(CompressionError::InvalidData));
        }
    }

    #[test]
    fn unknown_format_is_rejected() {
        let error = Err(CompressionError::UnsupportedFormat("brotli".to_string()));
        assert_eq!(compress("brotli", b""), error);
        assert_eq!(decompress("brotli", b""), error);
    }
}
