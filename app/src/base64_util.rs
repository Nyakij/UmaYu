//! Canonical RFC 4648 base64 helpers shared by the settings vault, thumbnail decoding and
//! Ask media attachments.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode_with(bytes: &[u8], alphabet: &[u8; 64]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut block = [0u8; 3];
        block[..chunk.len()].copy_from_slice(chunk);
        let packed = u32::from_be_bytes([0, block[0], block[1], block[2]]);
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(alphabet[((packed >> (18 - 6 * index)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Standard base64 of `bytes`, with `=` padding.
pub(crate) fn encode(bytes: &[u8]) -> String {
    encode_with(bytes, ALPHABET)
}

/// URL-safe RFC 4648 base64 (`-` and `_`) of `bytes`, with `=` padding.
pub(crate) fn encode_url_safe(bytes: &[u8]) -> String {
    encode_with(bytes, URL_SAFE_ALPHABET)
}

/// Standard base64 as a byte encoding: one symbol's six-bit value, or `None` when `symbol` is
/// outside the RFC 4648 alphabet.
fn symbol_value(symbol: u8) -> Option<u32> {
    match symbol {
        b'A'..=b'Z' => Some(u32::from(symbol - b'A')),
        b'a'..=b'z' => Some(u32::from(symbol - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(symbol - b'0') + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// The bytes of a canonical standard base64 string, or `None` when `text` is not one.
///
/// `max_bytes` caps the input text length so a hostile payload cannot force a huge allocation.
/// The text is walked as bytes on purpose: a `char`-wise walk truncates `'Ł'` (`U+0141`) to
/// `b'A'`, so a hand-edited token would decode to a different blob than the one DPAPI sealed.
pub(crate) fn decode(text: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() > max_bytes || !bytes.len().is_multiple_of(4) {
        return None;
    }
    let blocks = bytes.len() / 4;
    let mut out = Vec::with_capacity(blocks * 3);
    for (index, block) in bytes.chunks_exact(4).enumerate() {
        let padding = block
            .iter()
            .rev()
            .take_while(|symbol| **symbol == b'=')
            .count();
        if padding > 2 || (padding > 0 && index + 1 != blocks) {
            return None;
        }
        let mut packed = 0u32;
        for (position, symbol) in block.iter().enumerate() {
            let value = if position + padding < 4 {
                symbol_value(*symbol)?
            } else {
                0
            };
            packed = (packed << 6) | value;
        }
        out.push((packed >> 16) as u8);
        if padding < 2 {
            out.push((packed >> 8) as u8);
        }
        if padding < 1 {
            out.push(packed as u8);
        }
    }
    Some(out)
}
