//! Hex, Base64URL as the web client reads it, and constant-time comparison.

const HEX: &[u8; 16] = b"0123456789abcdef";

pub fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// None unless `hex` is an even number of hex digits (either case).
pub fn from_hex(hex: &str) -> Option<Vec<u8>> {
    let digits = hex.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    digits
        .chunks_exact(2)
        .map(|pair| {
            let hi = (pair[0] as char).to_digit(16)?;
            let lo = (pair[1] as char).to_digit(16)?;
            Some(((hi << 4) | lo) as u8)
        })
        .collect()
}

/// Equality whose running time does not depend on where the inputs differ.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    // Keep the compiler from short-circuiting on `diff`.
    core::hint::black_box(diff) == 0
}

const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64URL without padding.
pub fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        out.push(URL[b0 >> 2] as char);
        out.push(URL[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(URL[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        }
        if chunk.len() > 2 {
            out.push(URL[b2 & 0x3f] as char);
        }
    }
    out
}

/// Decodes as the page's `fromBase64Url` does (it hands the text to `atob`), so
/// it also accepts the standard `+/` alphabet, `=` padding and non-zero trailing
/// bits. A link the page accepts must be accepted here, or the two clients would
/// disagree about which room it names. None where the page's decoder throws.
pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    // fromBase64Url: '-' -> '+', '_' -> '/', then '=' up to a multiple of four
    // (counted in UTF-16 units, as JavaScript counts string length).
    let mut padded: Vec<char> = text
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    let mut units: usize = padded.iter().map(|c| c.len_utf16()).sum();
    while !units.is_multiple_of(4) {
        padded.push('=');
        units += 1;
    }
    // atob: ASCII whitespace is dropped, then at most two '=' at the end of a
    // multiple-of-four string are padding.
    let mut data: Vec<char> = padded
        .into_iter()
        .filter(|c| !matches!(c, ' ' | '\t' | '\n' | '\u{000c}' | '\r'))
        .collect();
    if data.len().is_multiple_of(4) && data.last() == Some(&'=') {
        data.pop();
        if data.last() == Some(&'=') {
            data.pop();
        }
    }
    if data.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() * 6 / 8);
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for c in data {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '+' => 62,
            '/' => 63,
            _ => return None,
        };
        buffer = ((buffer << 6) | v) & 0xffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trip() {
        let bytes: Vec<u8> = (0..=255).collect();
        assert_eq!(from_hex(&to_hex(&bytes)).unwrap(), bytes);
        assert_eq!(from_hex("ABcd").unwrap(), vec![0xab, 0xcd]);
        assert!(from_hex("abc").is_none());
        assert!(from_hex("zz").is_none());
    }

    #[test]
    fn base64url_round_trip_and_page_leniency() {
        for n in 0..40 {
            let bytes: Vec<u8> = (0..n).map(|i| (i * 37 + 11) as u8).collect();
            let text = base64url_encode(&bytes);
            assert!(!text.contains('='));
            assert_eq!(base64url_decode(&text).unwrap(), bytes, "{n}");
        }
        // Standard alphabet, padding and whitespace, as atob takes them.
        assert_eq!(base64url_decode("+/8=").unwrap(), vec![0xfb, 0xff]);
        assert_eq!(base64url_decode("-_8").unwrap(), vec![0xfb, 0xff]);
        assert_eq!(base64url_decode("AQ I").unwrap(), vec![0x01, 0x02]);
        // Padding is added by length before atob drops the space, as on the page.
        assert!(base64url_decode("AQ I=").is_none());
        // Non-zero trailing bits are ignored.
        assert_eq!(base64url_decode("AR").unwrap(), vec![0x01]);
        assert!(base64url_decode("A").is_none());
        assert!(base64url_decode("AB*").is_none());
        assert!(base64url_decode("A===").is_none());
    }

    #[test]
    fn constant_time_equality() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }
}
