//! The canonical dump text, shared by `dump` and `expect`.
use std::io::{self, Write};

/// CRC-32C (Castagnoli): reflected polynomial 0x82f63b78, initial and final value 0xffffffff.
pub fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0x82f6_3b78 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// Lowercase hex, or `-` for no bytes.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    if bytes.is_empty() {
        return "-".into();
    }
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 15)] as char);
    }
    out
}

pub fn watermark(out: &mut impl Write, watermark: u64) -> io::Result<()> {
    writeln!(out, "watermark {watermark}")
}

pub fn record(
    out: &mut impl Write,
    digest: bool,
    offset: u64,
    revision: u64,
    stream: &[u8],
    key: Option<&[u8]>,
    payload: &[u8],
) -> io::Result<()> {
    let body = if digest {
        format!("{:08x}", crc32c(payload))
    } else {
        hex(payload)
    };
    writeln!(
        out,
        "record {offset} {revision} {} {} {} {body}",
        hex(stream),
        hex(key.unwrap_or_default()),
        payload.len()
    )
}

pub fn head(out: &mut impl Write, stream: &[u8], revision: u64, offset: u64) -> io::Result<()> {
    writeln!(out, "head {} {revision} {offset}", hex(stream))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CRC-32C check value.
    #[test]
    fn crc32c_matches_the_check_value() {
        assert_eq!(crc32c(b"123456789"), 0xe306_9283);
        assert_eq!(crc32c(b""), 0);
    }
}
