//! Unity Texture2D extraction and decoding for game UI assets (album jackets and icons).
//!
//! Extracts serialized `Texture2D` objects from UnityFS LZ4 containers by walking the
//! SerializedFile object table (no blind scanning), parses the full Texture2D typetree
//! including `m_StreamData` (exact `.resS` offset/size windows), picks the largest
//! texture when a bundle contains several, decodes common PC and mobile texture
//! compression formats (BC1/DXT1, BC3/DXT5, BC7, ASTC, ETC2, RGBA32, UnityCrunch),
//! flips pixel orientation for egui, and manages an asynchronous background loader
//! with a bounded cache.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::Instant;

use eframe::egui;

use crate::gameaudio::meta::ManifestEntry;

/// A raw decoded RGBA8 image buffer with width and height.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Flips an RGBA image buffer vertically in-place.
pub fn flip_vertical(rgba: &mut [u8], width: usize, height: usize) {
    if width == 0 || height <= 1 {
        return;
    }
    let row_stride = width * 4;
    let half_h = height / 2;
    for y in 0..half_h {
        let top_idx = y * row_stride;
        let bot_idx = (height - 1 - y) * row_stride;
        if top_idx + row_stride <= rgba.len() && bot_idx + row_stride <= rgba.len() {
            for i in 0..row_stride {
                rgba.swap(top_idx + i, bot_idx + i);
            }
        }
    }
}

/// Converts a slice of packed BGRA `u32` integers into an RGBA8 byte vector.
fn u32_bgra_to_rgba_bytes(pixels: &[u32]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(pixels.len() * 4);
    for &p in pixels {
        let b = (p & 0xFF) as u8;
        let g = ((p >> 8) & 0xFF) as u8;
        let r = ((p >> 16) & 0xFF) as u8;
        let a = ((p >> 24) & 0xFF) as u8;
        rgba.extend_from_slice(&[r, g, b, a]);
    }
    rgba
}

/// Returns the `(block_width, block_height)` for a Unity ASTC `TextureFormat` ID.
fn astc_block_dims(format: i32) -> Option<(usize, usize)> {
    match format {
        48 | 54 | 66 => Some((4, 4)),
        49 | 55 | 67 => Some((5, 5)),
        50 | 56 | 68 => Some((6, 6)),
        51 | 57 | 69 => Some((8, 8)),
        52 | 58 | 70 => Some((10, 10)),
        53 | 59 | 71 => Some((12, 12)),
        _ => None,
    }
}

/// Decodes raw pixel bytes according to Unity `TextureFormat` integer ID.
pub fn decode_texture_data(
    raw_bytes: &[u8],
    width: u32,
    height: u32,
    format: i32,
) -> Result<DecodedImage, String> {
    if width == 0 || height == 0 {
        return Err("Texture dimensions must be non-zero".to_string());
    }

    if let Some(expected) = expected_texture_size(width, height, format) {
        if raw_bytes.len() < expected {
            return Err(format!(
                "Texture buffer too small for format {format}: got {} bytes, expected at least {expected}",
                raw_bytes.len()
            ));
        }
    }

    let w = width as usize;
    let h = height as usize;
    let pixel_count = w * h;

    let mut rgba = match format {
        // Alpha8
        1 => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &a in &raw_bytes[..pixel_count] {
                out.extend_from_slice(&[255, 255, 255, a]);
            }
            out
        }
        // ARGB4444
        2 => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for i in 0..pixel_count {
                let val = u16::from_le_bytes(raw_bytes[i * 2..i * 2 + 2].try_into().unwrap());
                let a = (((val >> 12) & 0xF) * 17) as u8;
                let r = (((val >> 8) & 0xF) * 17) as u8;
                let g = (((val >> 4) & 0xF) * 17) as u8;
                let b = ((val & 0xF) * 17) as u8;
                out.extend_from_slice(&[r, g, b, a]);
            }
            out
        }
        // RGB24
        3 => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for i in 0..pixel_count {
                let r = raw_bytes[i * 3];
                let g = raw_bytes[i * 3 + 1];
                let b = raw_bytes[i * 3 + 2];
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        // RGBA32
        4 => raw_bytes[..pixel_count * 4].to_vec(),
        // ARGB32
        5 => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for i in 0..pixel_count {
                let a = raw_bytes[i * 4];
                let r = raw_bytes[i * 4 + 1];
                let g = raw_bytes[i * 4 + 2];
                let b = raw_bytes[i * 4 + 3];
                out.extend_from_slice(&[r, g, b, a]);
            }
            out
        }
        // RGB565
        7 => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for i in 0..pixel_count {
                let val = u16::from_le_bytes(raw_bytes[i * 2..i * 2 + 2].try_into().unwrap());
                let r = ((((val >> 11) & 0x1F) as u32 * 255) / 31) as u8;
                let g = ((((val >> 5) & 0x3F) as u32 * 255) / 63) as u8;
                let b = (((val & 0x1F) as u32 * 255) / 31) as u8;
                out.extend_from_slice(&[r, g, b, 255]);
            }
            out
        }
        // DXT1 / BC1
        10 => {
            let mut buf = vec![0u32; pixel_count];
            texture2ddecoder::decode_bc1(raw_bytes, w, h, &mut buf)
                .map_err(|e| format!("BC1 decode error: {e}"))?;
            u32_bgra_to_rgba_bytes(&buf)
        }
        // DXT5 / BC3
        12 => {
            let mut buf = vec![0u32; pixel_count];
            texture2ddecoder::decode_bc3(raw_bytes, w, h, &mut buf)
                .map_err(|e| format!("BC3 decode error: {e}"))?;
            u32_bgra_to_rgba_bytes(&buf)
        }
        // RGBA4444
        13 => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for i in 0..pixel_count {
                let val = u16::from_le_bytes(raw_bytes[i * 2..i * 2 + 2].try_into().unwrap());
                let r = (((val >> 12) & 0xF) * 17) as u8;
                let g = (((val >> 8) & 0xF) * 17) as u8;
                let b = (((val >> 4) & 0xF) * 17) as u8;
                let a = ((val & 0xF) * 17) as u8;
                out.extend_from_slice(&[r, g, b, a]);
            }
            out
        }
        // BGRA32
        14 => {
            let mut out = raw_bytes[..pixel_count * 4].to_vec();
            for chunk in out.chunks_exact_mut(4) {
                chunk.swap(0, 2);
            }
            out
        }
        // BC7
        25 => {
            let mut buf = vec![0u32; pixel_count];
            texture2ddecoder::decode_bc7(raw_bytes, w, h, &mut buf)
                .map_err(|e| format!("BC7 decode error: {e}"))?;
            u32_bgra_to_rgba_bytes(&buf)
        }
        // ETC2_RGB
        45 => {
            let mut buf = vec![0u32; pixel_count];
            texture2ddecoder::decode_etc2_rgb(raw_bytes, w, h, &mut buf)
                .map_err(|e| format!("ETC2 RGB decode error: {e}"))?;
            u32_bgra_to_rgba_bytes(&buf)
        }
        // ETC2_RGBA8
        47 => {
            let mut buf = vec![0u32; pixel_count];
            texture2ddecoder::decode_etc2_rgba8(raw_bytes, w, h, &mut buf)
                .map_err(|e| format!("ETC2 RGBA8 decode error: {e}"))?;
            u32_bgra_to_rgba_bytes(&buf)
        }
        // ASTC_RGB_4x4..12x12 (48..=53), ASTC_RGBA_4x4..12x12 (54..=59), ASTC_HDR_4x4..12x12 (66..=71)
        48..=59 | 66..=71 => {
            let (bw, bh) = astc_block_dims(format).unwrap();
            let mut buf = vec![0u32; pixel_count];
            texture2ddecoder::decode_astc(raw_bytes, w, h, bw, bh, &mut buf)
                .map_err(|e| format!("ASTC {bw}x{bh} decode error: {e}"))?;
            u32_bgra_to_rgba_bytes(&buf)
        }
        // DXT1Crunched / DXT5Crunched / ETC_RGB4Crunched / ETC2_RGBA8Crunched
        28 | 29 | 64 | 65 => {
            let mut buf = vec![0u32; pixel_count];
            texture2ddecoder::decode_unity_crunch(raw_bytes, w, h, &mut buf)
                .map_err(|e| format!("UnityCrunch decode error: {e}"))?;
            u32_bgra_to_rgba_bytes(&buf)
        }
        _ => return Err(format!("Unsupported texture format: {format}")),
    };

    flip_vertical(&mut rgba, w, h);

    Ok(DecodedImage {
        width,
        height,
        rgba,
    })
}

/// Reads a null-terminated string from raw bytes starting at the given cursor.
fn read_null_terminated_string(bytes: &[u8], cursor: &mut usize) -> Result<String, String> {
    let start = *cursor;
    while *cursor < bytes.len() && bytes[*cursor] != 0 {
        *cursor += 1;
    }
    if *cursor >= bytes.len() {
        return Err("Unterminated string in UnityFS header".to_string());
    }
    let s = String::from_utf8_lossy(&bytes[start..*cursor]).into_owned();
    *cursor += 1;
    Ok(s)
}

/// Extracts and decodes a `Texture2D` from a UnityFS asset bundle archive.
pub fn extract_texture_from_bundle(bundle_bytes: &[u8]) -> Result<DecodedImage, String> {
    if bundle_bytes.len() < 16 || &bundle_bytes[0..7] != b"UnityFS" {
        return Err("Not a valid UnityFS bundle header".to_string());
    }

    let mut cursor = 8usize;
    if cursor + 4 > bundle_bytes.len() {
        return Err("Unexpected EOF reading version".to_string());
    }
    let version = u32::from_be_bytes(bundle_bytes[cursor..cursor + 4].try_into().unwrap());
    cursor += 4;

    let unity_ver = read_null_terminated_string(bundle_bytes, &mut cursor)?;
    let unity_rev = read_null_terminated_string(bundle_bytes, &mut cursor)?;

    if cursor + 20 > bundle_bytes.len() {
        return Err("Unexpected EOF reading header sizes".to_string());
    }
    let file_size = i64::from_be_bytes(bundle_bytes[cursor..cursor + 8].try_into().unwrap());
    cursor += 8;

    let compressed_metadata_size =
        u32::from_be_bytes(bundle_bytes[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4;
    let uncompressed_metadata_size =
        u32::from_be_bytes(bundle_bytes[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4;
    let flags = u32::from_be_bytes(bundle_bytes[cursor..cursor + 4].try_into().unwrap());
    cursor += 4;

    if version >= 7 || (flags & 0x300) != 0 {
        cursor = (cursor + 15) & !15;
    }

    let meta_offset = if (flags & 0x80) != 0 {
        (file_size as usize).saturating_sub(compressed_metadata_size)
    } else {
        cursor
    };

    let mut data_offset_start = if (flags & 0x80) != 0 {
        cursor
    } else {
        meta_offset + compressed_metadata_size
    };
    if (flags & 0x300) != 0 && (flags & 0x80) == 0 {
        data_offset_start = (data_offset_start + 15) & !15;
    }

    if meta_offset + compressed_metadata_size > bundle_bytes.len() {
        return Err("Metadata block exceeds file length".to_string());
    }

    let comp_type = flags & 0x3F;
    let meta_bytes = match comp_type {
        0 => bundle_bytes[meta_offset..meta_offset + compressed_metadata_size].to_vec(),
        2 | 3 => lz4_flex::decompress(
            &bundle_bytes[meta_offset..meta_offset + compressed_metadata_size],
            uncompressed_metadata_size,
        )
        .map_err(|e| format!("LZ4 metadata decompression error: {e}"))?,
        _ => {
            return Err(format!(
                "Unsupported metadata compression type: {comp_type}"
            ));
        }
    };

    let mut m_cursor = 16usize; // Skip 16-byte GUID
    if m_cursor + 4 > meta_bytes.len() {
        return Err("Invalid metadata block length".to_string());
    }
    let num_blocks =
        i32::from_be_bytes(meta_bytes[m_cursor..m_cursor + 4].try_into().unwrap()) as usize;
    m_cursor += 4;

    let mut blocks = Vec::with_capacity(num_blocks);
    for _ in 0..num_blocks {
        if m_cursor + 10 > meta_bytes.len() {
            return Err("Invalid block entry".to_string());
        }
        let uncompressed_sz =
            u32::from_be_bytes(meta_bytes[m_cursor..m_cursor + 4].try_into().unwrap()) as usize;
        m_cursor += 4;
        let compressed_sz =
            u32::from_be_bytes(meta_bytes[m_cursor..m_cursor + 4].try_into().unwrap()) as usize;
        m_cursor += 4;
        let b_flags = u16::from_be_bytes(meta_bytes[m_cursor..m_cursor + 2].try_into().unwrap());
        m_cursor += 2;
        blocks.push((uncompressed_sz, compressed_sz, b_flags));
    }

    if m_cursor + 4 > meta_bytes.len() {
        return Err("Invalid directory count in metadata".to_string());
    }
    let num_nodes =
        i32::from_be_bytes(meta_bytes[m_cursor..m_cursor + 4].try_into().unwrap()) as usize;
    m_cursor += 4;

    let mut nodes = Vec::with_capacity(num_nodes);
    for _ in 0..num_nodes {
        if m_cursor + 20 > meta_bytes.len() {
            return Err("Invalid directory entry in metadata".to_string());
        }
        let node_offset =
            i64::from_be_bytes(meta_bytes[m_cursor..m_cursor + 8].try_into().unwrap()) as usize;
        m_cursor += 8;
        let node_size =
            i64::from_be_bytes(meta_bytes[m_cursor..m_cursor + 8].try_into().unwrap()) as usize;
        m_cursor += 8;
        let node_flags = u32::from_be_bytes(meta_bytes[m_cursor..m_cursor + 4].try_into().unwrap());
        m_cursor += 4;
        let node_path = read_null_terminated_string(&meta_bytes, &mut m_cursor)?;
        nodes.push((node_offset, node_size, node_flags, node_path));
    }

    let mut block_stream_cursor = data_offset_start;
    let mut uncompressed_data = Vec::new();
    for (uncomp_sz, comp_sz, b_flags) in blocks {
        if block_stream_cursor + comp_sz > bundle_bytes.len() {
            return Err("Data block out of bounds in bundle".to_string());
        }
        let block_slice = &bundle_bytes[block_stream_cursor..block_stream_cursor + comp_sz];
        let block_comp = b_flags & 0x3F;
        match block_comp {
            0 => {
                uncompressed_data.extend_from_slice(block_slice);
            }
            2 | 3 => {
                let decomp = lz4_flex::decompress(block_slice, uncomp_sz)
                    .map_err(|e| format!("LZ4 data block decompression error: {e}"))?;
                uncompressed_data.extend_from_slice(&decomp);
            }
            _ => {
                return Err(format!(
                    "Unsupported block compression format: {block_comp}"
                ));
            }
        }
        block_stream_cursor += comp_sz;
    }

    // Companion .resS streaming resource nodes, keyed by file basename
    let mut ress_slices: Vec<(String, &[u8])> = Vec::new();
    for &(offset, size, _, ref path) in &nodes {
        if path.ends_with(".resS") && offset + size <= uncompressed_data.len() {
            let base = path.rsplit('/').next().unwrap_or(path).to_string();
            ress_slices.push((base, &uncompressed_data[offset..offset + size]));
        }
    }

    // In UnityFS headers, `unity_ver` is typically "5.x.x" while `unity_rev` holds the
    // actual engine revision (e.g. "2022.3.62f1").
    let ver_source = if !unity_rev.is_empty() && unity_rev.as_bytes()[0].is_ascii_digit() {
        &unity_rev
    } else {
        &unity_ver
    };
    let (major, minor) = parse_unity_version(ver_source);

    // Collect the largest decoded Texture2D across all SerializedFile nodes in the bundle.
    let mut best_img: Option<(u64, DecodedImage)> = None;
    let mut last_err: Option<String> = None;
    for &(offset, size, _, ref path) in &nodes {
        if path.ends_with(".resS") || offset + size > uncompressed_data.len() {
            continue;
        }
        let file_bytes = &uncompressed_data[offset..offset + size];
        match extract_texture_from_serialized_file(file_bytes, major, minor, &ress_slices) {
            Ok(img) => {
                let area = img.width as u64 * img.height as u64;
                if best_img
                    .as_ref()
                    .is_none_or(|(best_area, _)| area > *best_area)
                {
                    best_img = Some((area, img));
                }
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }

    if let Some((_, img)) = best_img {
        return Ok(img);
    }

    // Fallback heuristic scan strictly within individual non-.resS nodes so that a size
    // field inside a SerializedFile header can never read across into a .resS stream node.
    for &(offset, size, _, ref path) in &nodes {
        if path.ends_with(".resS") || offset + size > uncompressed_data.len() {
            continue;
        }
        let file_bytes = &uncompressed_data[offset..offset + size];
        if let Ok(img) = extract_texture_heuristic(file_bytes) {
            return Ok(img);
        }
    }

    Err(last_err.unwrap_or_else(|| "No decodable Texture2D found in bundle".to_string()))
}

/// Parses the major and minor numbers from a Unity version string like "2020.3.24f1".
fn parse_unity_version(ver_str: &str) -> (u32, u32) {
    let mut parts = ver_str.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(2020);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(3);
    (major, minor)
}

/// Reads a little-endian `u32` at the cursor and advances it.
fn read_u32_le(bytes: &[u8], cursor: &mut usize) -> Result<u32, String> {
    if *cursor + 4 > bytes.len() {
        return Err("Unexpected EOF reading u32".to_string());
    }
    let v = u32::from_le_bytes(bytes[*cursor..*cursor + 4].try_into().unwrap());
    *cursor += 4;
    Ok(v)
}

/// Reads a little-endian `i32` at the cursor and advances it.
fn read_i32_le(bytes: &[u8], cursor: &mut usize) -> Result<i32, String> {
    if *cursor + 4 > bytes.len() {
        return Err("Unexpected EOF reading i32".to_string());
    }
    let v = i32::from_le_bytes(bytes[*cursor..*cursor + 4].try_into().unwrap());
    *cursor += 4;
    Ok(v)
}

/// Reads a little-endian `i64` at the cursor and advances it.
fn read_i64_le(bytes: &[u8], cursor: &mut usize) -> Result<i64, String> {
    if *cursor + 8 > bytes.len() {
        return Err("Unexpected EOF reading i64".to_string());
    }
    let v = i64::from_le_bytes(bytes[*cursor..*cursor + 8].try_into().unwrap());
    *cursor += 8;
    Ok(v)
}

/// Reads a big-endian `i32` at the cursor and advances it.
fn read_be_i32(bytes: &[u8], cursor: &mut usize) -> Result<i32, String> {
    if *cursor + 4 > bytes.len() {
        return Err("Unexpected EOF reading metadata i32".to_string());
    }
    let v = i32::from_be_bytes(bytes[*cursor..*cursor + 4].try_into().unwrap());
    *cursor += 4;
    Ok(v)
}

/// Reads a big-endian `u32` at the cursor and advances it.
fn read_be_u32(bytes: &[u8], cursor: &mut usize) -> Result<u32, String> {
    if *cursor + 4 > bytes.len() {
        return Err("Unexpected EOF reading metadata u32".to_string());
    }
    let v = u32::from_be_bytes(bytes[*cursor..*cursor + 4].try_into().unwrap());
    *cursor += 4;
    Ok(v)
}

/// Reads a big-endian `i64` at the cursor and advances it.
fn read_be_i64(bytes: &[u8], cursor: &mut usize) -> Result<i64, String> {
    if *cursor + 8 > bytes.len() {
        return Err("Unexpected EOF reading metadata i64".to_string());
    }
    let v = i64::from_be_bytes(bytes[*cursor..*cursor + 8].try_into().unwrap());
    *cursor += 8;
    Ok(v)
}

/// Reads an `i32` using the SerializedFile's endianness (`le == true` for little-endian).
fn read_endian_i32(bytes: &[u8], cursor: &mut usize, le: bool) -> Result<i32, String> {
    if le {
        read_i32_le(bytes, cursor)
    } else {
        read_be_i32(bytes, cursor)
    }
}

/// Reads a `u32` using the SerializedFile's endianness (`le == true` for little-endian).
fn read_endian_u32(bytes: &[u8], cursor: &mut usize, le: bool) -> Result<u32, String> {
    if le {
        read_u32_le(bytes, cursor)
    } else {
        read_be_u32(bytes, cursor)
    }
}

/// Reads an `i64` using the SerializedFile's endianness (`le == true` for little-endian).
fn read_endian_i64(bytes: &[u8], cursor: &mut usize, le: bool) -> Result<i64, String> {
    if le {
        read_i64_le(bytes, cursor)
    } else {
        read_be_i64(bytes, cursor)
    }
}

/// Aligns a cursor up to the next 4-byte boundary.
fn align4(cursor: usize) -> usize {
    (cursor + 3) & !3
}

/// Reads an aligned string: u32 length, UTF-8 bytes, then padding to a 4-byte boundary.
fn read_aligned_string(bytes: &[u8], cursor: &mut usize) -> Result<String, String> {
    let len = read_u32_le(bytes, cursor)? as usize;
    if len > 1_048_576 || *cursor + len > bytes.len() {
        return Err("Invalid string length".to_string());
    }
    let s = String::from_utf8_lossy(&bytes[*cursor..*cursor + len]).into_owned();
    *cursor += len;
    *cursor = align4(*cursor);
    Ok(s)
}

/// Minimal record of one object in a serialized file's object table.
struct SerializedObjectInfo {
    /// Absolute start offset of the object payload within the serialized file bytes.
    byte_start: usize,
    /// Byte size of the object payload.
    byte_size: usize,
    /// Unity class ID (28 = Texture2D).
    class_id: i32,
}

/// Header fields of a serialized Texture2D needed to locate and decode pixel data.
struct ParsedTexture2D {
    name: String,
    width: u32,
    height: u32,
    format: i32,
    /// Inline pixel data as a (start, length) range within the object payload.
    inline: Option<(usize, usize)>,
    /// Streamed pixel data: `.resS` offset, byte size, and resource path.
    stream: Option<(u64, u32, String)>,
}

/// Expected byte size of a texture's top mip level for uncompressed block formats.
///
/// Returns `None` for crunch formats and unknown format IDs, where the stored size
/// cannot be predicted from dimensions alone.
fn expected_texture_size(w: u32, h: u32, format: i32) -> Option<usize> {
    let (w, h) = (w as usize, h as usize);
    if let Some((bw, bh)) = astc_block_dims(format) {
        return Some(w.div_ceil(bw) * h.div_ceil(bh) * 16);
    }
    let blocks = w.div_ceil(4) * h.div_ceil(4);
    Some(match format {
        1 => w * h,
        2 | 7 | 13 => w * h * 2,
        3 => w * h * 3,
        4 | 5 | 14 => w * h * 4,
        10 => blocks * 8,
        12 | 25 => blocks * 16,
        45 => blocks * 8,
        47 => blocks * 16,
        _ => return None,
    })
}

/// Returns `true` for texture format IDs that exist in the Unity format enum.
fn is_known_texture_format(format: i32) -> bool {
    (1..=36).contains(&format) || (41..=74).contains(&format)
}

/// Skips an embedded TypeTree blob inside a SerializedFile type entry (`version >= 12`).
fn skip_type_tree_blob(
    file_bytes: &[u8],
    cur: &mut usize,
    version: u32,
    le: bool,
) -> Result<(), String> {
    let num_nodes = read_endian_i32(file_bytes, cur, le)?;
    let string_buffer_size = read_endian_i32(file_bytes, cur, le)?;
    if num_nodes < 0
        || num_nodes > 100_000
        || string_buffer_size < 0
        || string_buffer_size > 10_000_000
    {
        return Err("Unreasonable TypeTree blob size".to_string());
    }
    let node_size = if version >= 19 { 32usize } else { 24usize };
    let skip_bytes = (num_nodes as usize)
        .checked_mul(node_size)
        .and_then(|n| n.checked_add(string_buffer_size as usize))
        .ok_or_else(|| "TypeTree blob size overflow".to_string())?;
    if *cur + skip_bytes > file_bytes.len() {
        return Err("TypeTree blob exceeds SerializedFile bounds".to_string());
    }
    *cur += skip_bytes;

    if version >= 21 {
        let dep_count = read_endian_i32(file_bytes, cur, le)?;
        if dep_count < 0 || dep_count > 100_000 {
            return Err("Unreasonable TypeTree dependency count".to_string());
        }
        let dep_bytes = (dep_count as usize) * 4;
        if *cur + dep_bytes > file_bytes.len() {
            return Err("TypeTree dependencies exceed SerializedFile bounds".to_string());
        }
        *cur += dep_bytes;
    }

    Ok(())
}

/// Parses the object table of a Unity SerializedFile (supporting both stripped and
/// embedded type trees, and honoring `endian_flag` for post-header metadata).
///
/// Returns the parsed `(major, minor)` Unity version from the SerializedFile header (if
/// present) along with the byte range and class ID of every object.
fn parse_serialized_objects(
    file_bytes: &[u8],
) -> Result<(Option<(u32, u32)>, Vec<SerializedObjectInfo>), String> {
    if file_bytes.len() < 20 {
        return Err("Serialized file too short".to_string());
    }
    let _metadata_size = u32::from_be_bytes(file_bytes[0..4].try_into().unwrap());
    let _file_size = u32::from_be_bytes(file_bytes[4..8].try_into().unwrap());
    let version = u32::from_be_bytes(file_bytes[8..12].try_into().unwrap());
    let mut data_offset = u32::from_be_bytes(file_bytes[12..16].try_into().unwrap()) as u64;

    if version < 14 {
        return Err("Unsupported serialized file version".to_string());
    }

    let endian_flag = file_bytes[16];
    let le = endian_flag == 0;
    let mut cur = 20usize; // endian byte + 3 reserved bytes

    if version >= 22 {
        cur += 4; // metadata size re-read (u32 BE)
        let _file_size_v22 = read_be_i64(file_bytes, &mut cur)?;
        data_offset = read_be_i64(file_bytes, &mut cur)? as u64;
        let _unknown = read_be_i64(file_bytes, &mut cur)?;
    }

    let unity_version = read_null_terminated_string(file_bytes, &mut cur)?;
    let parsed_ver = (!unity_version.is_empty() && unity_version.as_bytes()[0].is_ascii_digit())
        .then(|| parse_unity_version(&unity_version));

    let _target_platform = read_endian_i32(file_bytes, &mut cur, le)?;
    if cur >= file_bytes.len() {
        return Err("Unexpected EOF reading enable_type_tree".to_string());
    }
    let enable_type_tree = file_bytes[cur] != 0;
    cur += 1;

    let type_count = read_endian_i32(file_bytes, &mut cur, le)?;
    if type_count < 0 || type_count > 100_000 {
        return Err("Unreasonable type table size".to_string());
    }
    let mut type_classes = Vec::with_capacity(type_count as usize);
    for _ in 0..type_count {
        let class_id = read_endian_i32(file_bytes, &mut cur, le)?;
        type_classes.push(class_id);
        if version >= 16 {
            cur += 1; // m_IsStrippedType (bool)
        }
        if version >= 17 {
            cur += 2; // m_ScriptTypeIndex (i16)
        }
        if (version >= 16 && class_id == 114) || (version < 16 && class_id < 0) {
            cur += 16; // m_ScriptID (Hash128)
        }
        cur += 16; // m_OldTypeHash (Hash128)
        if cur > file_bytes.len() {
            return Err("Unexpected EOF in SerializedFile type entry".to_string());
        }
        if enable_type_tree {
            skip_type_tree_blob(file_bytes, &mut cur, version, le)?;
        }
    }

    let object_count = read_endian_i32(file_bytes, &mut cur, le)?;
    if object_count < 0 || object_count > 100_000 {
        return Err("Unreasonable object table size".to_string());
    }
    let mut objects = Vec::with_capacity(object_count as usize);
    for _ in 0..object_count {
        cur = align4(cur);
        let _path_id = read_endian_i64(file_bytes, &mut cur, le)?;
        let byte_start = if version >= 22 {
            read_endian_i64(file_bytes, &mut cur, le)? as u64 as usize
        } else {
            read_endian_u32(file_bytes, &mut cur, le)? as usize
        };
        let byte_size = read_endian_u32(file_bytes, &mut cur, le)?;
        let type_id = read_endian_i32(file_bytes, &mut cur, le)?;
        if version == 15 || version == 16 {
            cur += 1; // is_stripped byte per object (v15/16 only)
        }
        let class_id = type_classes
            .get(type_id as usize)
            .copied()
            .ok_or_else(|| format!("typeID {type_id} out of range"))?;
        objects.push(SerializedObjectInfo {
            byte_start: byte_start + data_offset as usize,
            byte_size: byte_size as usize,
            class_id,
        });
    }

    Ok((parsed_ver, objects))
}

/// Parses a Texture2D object payload following the full Unity typetree field order
/// (2019.3–2022.3+): aligned name → base fields → dimensions → format → flags →
/// mipmap/streaming fields → texture settings → color space → platform blob →
/// image data location.
fn parse_texture2d_payload(
    payload: &[u8],
    major: u32,
    minor: u32,
) -> Result<ParsedTexture2D, String> {
    if payload.len() < 32 {
        return Err("Serialized payload too small".to_string());
    }
    let mut cur = 0usize;

    // m_Name (aligned string)
    let name = read_aligned_string(payload, &mut cur)?;
    if name.is_empty() || name.len() > 256 {
        return Err("Invalid texture name".to_string());
    }

    // Texture base (2017.3+): ForcedFallbackFormat i32, DownscaleFallback bool,
    // IsAlphaChannelOptional bool (2020.2+), then align
    cur += 4;
    cur += 1;
    if major > 2020 || (major == 2020 && minor >= 2) {
        cur += 1; // m_IsAlphaChannelOptional
    }
    cur = align4(cur);

    // Width / Height / CompleteImageSize
    let width = read_i32_le(payload, &mut cur)? as u32;
    let height = read_i32_le(payload, &mut cur)? as u32;
    let _complete_image_size = read_i32_le(payload, &mut cur)?;
    if major >= 2020 {
        cur += 4; // m_MipsStripped
    }
    let format = read_i32_le(payload, &mut cur)?;
    if !is_known_texture_format(format) {
        return Err(format!("Unknown texture format: {format}"));
    }

    // m_MipCount (5.2+), m_IsReadable
    let _mip_count = read_i32_le(payload, &mut cur)?;
    cur += 1; // m_IsReadable
    if major >= 2020 {
        cur += 1; // m_IsPreProcessed
    }
    // In Unity 2022.2+, m_IgnoreMipmapLimit (bool, align4) is followed unconditionally
    // by m_MipmapLimitGroupName (aligned string). In 2019.3..2022.1, only the bool
    // m_IgnoreMasterTextureLimit is present.
    if major > 2022 || (major == 2022 && minor >= 2) {
        if cur >= payload.len() {
            return Err("Unexpected EOF reading m_IgnoreMipmapLimit".to_string());
        }
        cur += 1; // m_IgnoreMipmapLimit
        cur = align4(cur);
        let _group = read_aligned_string(payload, &mut cur)?; // m_MipmapLimitGroupName
    } else if major > 2019 || (major == 2019 && minor >= 3) {
        if cur >= payload.len() {
            return Err("Unexpected EOF reading m_IgnoreMasterTextureLimit".to_string());
        }
        cur += 1; // m_IgnoreMasterTextureLimit
    }

    // m_StreamingMipmaps (2018.2+), unconditional align, priority (2018.2+)
    if major > 2018 || (major == 2018 && minor >= 2) {
        if cur >= payload.len() {
            return Err("Unexpected EOF reading texture flags".to_string());
        }
        let _streaming = payload[cur] != 0;
        cur += 1;
    }
    cur = align4(cur);
    if major > 2018 || (major == 2018 && minor >= 2) {
        cur += 4; // m_StreamingMipmapsPriority
    }

    // ImageCount / TextureDimension / TextureSettings (6 fields) / LightmapFormat / ColorSpace
    let _image_count = read_i32_le(payload, &mut cur)?;
    let _dimension = read_i32_le(payload, &mut cur)?;
    cur += 24; // TextureSettings: FilterMode, Aniso, MipBias(f32), WrapU, WrapV, WrapW
    cur += 4; // m_LightmapFormat
    let _color_space = read_i32_le(payload, &mut cur)?;

    // m_PlatformBlob (2020.2+): u32 length + bytes + align
    if major > 2020 || (major == 2020 && minor >= 2) {
        let blob_len = read_u32_le(payload, &mut cur)? as usize;
        if cur + blob_len + 4 > payload.len() {
            return Err("PlatformBlob out of bounds".to_string());
        }
        cur += blob_len;
        cur = align4(cur);
    }

    // image_data_size; zero means pixels are streamed from a .resS resource
    let image_data_size = read_i32_le(payload, &mut cur)?;
    if image_data_size > 0 {
        let size = image_data_size as usize;
        if cur + size > payload.len() {
            return Err("Inline image data out of bounds".to_string());
        }
        Ok(ParsedTexture2D {
            name,
            width,
            height,
            format,
            inline: Some((cur, size)),
            stream: None,
        })
    } else {
        // 5.3+: StreamData (offset i64 at 2020+, size u32, path aligned string)
        let offset = if major >= 2020 {
            read_i64_le(payload, &mut cur)? as u64
        } else {
            read_u32_le(payload, &mut cur)? as u64
        };
        let size = read_u32_le(payload, &mut cur)?;
        let path = read_aligned_string(payload, &mut cur)?;
        if path.is_empty() || size == 0 {
            return Err("Texture has neither inline nor streamed pixel data".to_string());
        }
        Ok(ParsedTexture2D {
            name,
            width,
            height,
            format,
            inline: None,
            stream: Some((offset, size, path)),
        })
    }
}

/// Parses a Unity SerializedFile node and extracts its largest Texture2D.
///
/// Walks the object table, parses every Texture2D-class object, and decodes the
/// texture with the greatest pixel area (jacket bundles may contain the `_l`, `_m`,
/// and `_s` variants of an image). Streamed pixels are resolved from the companion
/// `.resS` slice matching `m_StreamData.path`'s basename.
fn extract_texture_from_serialized_file(
    file_bytes: &[u8],
    fallback_major: u32,
    fallback_minor: u32,
    ress_slices: &[(String, &[u8])],
) -> Result<DecodedImage, String> {
    let (sf_ver, objects) = parse_serialized_objects(file_bytes)?;
    let (major, minor) = sf_ver.unwrap_or((fallback_major, fallback_minor));
    let mut best: Option<(u64, usize, ParsedTexture2D)> = None;
    for (idx, obj) in objects.iter().enumerate() {
        if obj.class_id != 28 {
            continue;
        }
        if obj.byte_start + obj.byte_size > file_bytes.len() {
            continue;
        }
        let payload = &file_bytes[obj.byte_start..obj.byte_start + obj.byte_size];
        let Ok(parsed) = parse_texture2d_payload(payload, major, minor) else {
            continue;
        };
        let area = parsed.width as u64 * parsed.height as u64;
        if best.as_ref().is_none_or(|(a, _, _)| area > *a) {
            best = Some((area, idx, parsed));
        }
    }

    let (_, idx, parsed) =
        best.ok_or_else(|| "No Texture2D object found in SerializedFile".to_string())?;
    let obj = &objects[idx];
    let payload = &file_bytes[obj.byte_start..obj.byte_start + obj.byte_size];

    // Resolve the raw pixel bytes: inline within the payload, or the exact
    // offset/size window inside the companion .resS resource.
    let raw: &[u8] = if let Some((start, len)) = parsed.inline {
        if start + len > payload.len() {
            return Err("Inline image data out of bounds".to_string());
        }
        &payload[start..start + len]
    } else if let Some((offset, size, path)) = &parsed.stream {
        let base = path.rsplit('/').next().unwrap_or(path);
        let start = *offset as usize;
        let end = start
            .checked_add(*size as usize)
            .ok_or_else(|| "Streamed image range overflow".to_string())?;
        let (_, ress) = ress_slices
            .iter()
            .find(|(name, _)| *name == base)
            .or_else(|| {
                (ress_slices.len() == 1 && end <= ress_slices[0].1.len()).then(|| &ress_slices[0])
            })
            .ok_or_else(|| format!("Streamed texture data not found in bundle: {path}"))?;
        if end > ress.len() {
            return Err("Streamed image data out of bounds".to_string());
        }
        &ress[start..end]
    } else {
        return Err("Texture has no pixel data".to_string());
    };
    decode_texture_data(raw, parsed.width, parsed.height, parsed.format)
}

/// Fallback heuristic scanner, used only within a single non-`.resS` node when strict
/// structural parsing fails completely.
///
/// Candidate `w`/`h` pairs are limited to common power-of-two sizes, the format ID must
/// be decodable, and the inline pixel slice (`check + 4 .. check + 4 + sz`) must fit
/// completely inside `node_bytes` so a `m_StreamData.size` field can never cross into
/// a `.resS` companion resource.
fn extract_texture_heuristic(node_bytes: &[u8]) -> Result<DecodedImage, String> {
    let mut i = 0;
    while i + 32 < node_bytes.len() {
        let w = u32::from_le_bytes(node_bytes[i..i + 4].try_into().unwrap());
        let h = u32::from_le_bytes(node_bytes[i + 4..i + 8].try_into().unwrap());

        if matches!(w, 64 | 128 | 256 | 512 | 1024) && matches!(h, 64 | 128 | 256 | 512 | 1024) {
            for offset in [12usize, 16] {
                if i + offset + 4 > node_bytes.len() {
                    continue;
                }
                let fmt =
                    i32::from_le_bytes(node_bytes[i + offset..i + offset + 4].try_into().unwrap());
                let Some(expected) = expected_texture_size(w, h, fmt) else {
                    continue;
                };
                // The inline pixel data follows a size field within 128 bytes of the format ID;
                // accept only sizes matching the format's expected top-level size that fit
                // completely within this node.
                let mut check = i + offset + 4;
                while check + 4 <= node_bytes.len() && check <= i + 128 {
                    let sz = u32::from_le_bytes(node_bytes[check..check + 4].try_into().unwrap())
                        as usize;
                    let mip_expansion = expected + expected / 2;
                    if sz >= expected && sz <= mip_expansion && check + 4 + sz <= node_bytes.len() {
                        let pixel_slice = &node_bytes[check + 4..check + 4 + sz];
                        if let Ok(img) = decode_texture_data(pixel_slice, w, h, fmt) {
                            return Ok(img);
                        }
                    }
                    check += 4;
                }
            }
        }
        i += 4;
    }

    Err("Texture2D pattern not found in decompressed bundle".to_string())
}

/// Checks whether `entry_name` ends with the exact path component `candidate`.
fn matches_jacket_candidate(entry_name: &str, candidate: &str) -> bool {
    let n = entry_name.to_ascii_lowercase();
    if n == candidate {
        return true;
    }
    if let Some(prefix) = n.strip_suffix(candidate) {
        return prefix.ends_with('/');
    }
    false
}

/// Finds a matching jacket manifest entry for `candidate`, preferring `live/jacket/` over
/// secondary locations such as `3d/env/home/jukebox/jacket/`.
fn find_jacket_candidate<'a>(
    candidate: &str,
    manifest: &'a [ManifestEntry],
    on_disk_dir: Option<&Path>,
) -> Option<&'a ManifestEntry> {
    let exact_live = format!("live/jacket/{candidate}");
    if let Some(entry) = manifest.iter().find(|e| {
        e.name.eq_ignore_ascii_case(&exact_live)
            && on_disk_dir.is_none_or(|dir| e.exists_on_disk(dir))
    }) {
        return Some(entry);
    }
    manifest.iter().find(|e| {
        matches_jacket_candidate(&e.name, candidate)
            && on_disk_dir.is_none_or(|dir| e.exists_on_disk(dir))
    })
}

/// Finds the most relevant album jacket asset entry in the game manifest for a given music ID.
///
/// Priority order:
/// 1. `jacket_icon_l_{id:04}`
/// 2. `jacket_icon_l_{id}`
/// 3. `jacket_icon_m_{id:04}`
/// 4. `jacket_icon_m_{id}`
/// 5. `jacket_icon_s_{id:04}`
/// 6. `jacket_icon_s_{id}`
/// 7. Generic fallback: `jacket_icon_l_0000`, `jacket_icon_m_0000`, `jacket_icon_0000`
pub fn find_jacket_entry<'a>(
    music_id: i32,
    manifest: &'a [ManifestEntry],
) -> Option<&'a ManifestEntry> {
    let id_4 = format!("{music_id:04}");
    let id_str = music_id.to_string();

    let candidates = [
        format!("jacket_icon_l_{id_4}"),
        format!("jacket_icon_l_{id_str}"),
        format!("jacket_icon_m_{id_4}"),
        format!("jacket_icon_m_{id_str}"),
        format!("jacket_icon_s_{id_4}"),
        format!("jacket_icon_s_{id_str}"),
        "jacket_icon_l_0000".to_string(),
        "jacket_icon_m_0000".to_string(),
        "jacket_icon_0000".to_string(),
    ];

    for candidate in &candidates {
        if let Some(entry) = find_jacket_candidate(candidate, manifest, None) {
            return Some(entry);
        }
    }

    None
}

/// Finds the highest-priority album jacket entry for `music_id`, preferring a song-specific
/// variant (`_l_`, `_m_`, `_s_`) that physically exists on disk before falling back to an
/// undownloaded song-specific entry or the generic `_0000` placeholder.
pub fn find_jacket_entry_on_disk<'a>(
    music_id: i32,
    manifest: &'a [ManifestEntry],
    game_dir: &Path,
) -> Option<&'a ManifestEntry> {
    let id_4 = format!("{music_id:04}");
    let id_str = music_id.to_string();

    let song_candidates = [
        format!("jacket_icon_l_{id_4}"),
        format!("jacket_icon_l_{id_str}"),
        format!("jacket_icon_m_{id_4}"),
        format!("jacket_icon_m_{id_str}"),
        format!("jacket_icon_s_{id_4}"),
        format!("jacket_icon_s_{id_str}"),
    ];

    for candidate in &song_candidates {
        if let Some(entry) = find_jacket_candidate(candidate, manifest, Some(game_dir)) {
            return Some(entry);
        }
    }
    for candidate in &song_candidates {
        if let Some(entry) = find_jacket_candidate(candidate, manifest, None) {
            return Some(entry);
        }
    }

    let fallback_candidates = [
        "jacket_icon_l_0000",
        "jacket_icon_m_0000",
        "jacket_icon_0000",
    ];
    for candidate in &fallback_candidates {
        if let Some(entry) = find_jacket_candidate(candidate, manifest, Some(game_dir)) {
            return Some(entry);
        }
    }
    for candidate in &fallback_candidates {
        if let Some(entry) = find_jacket_candidate(candidate, manifest, None) {
            return Some(entry);
        }
    }

    None
}

/// Finds the outgame dress icon bundle entry (`outgame/dress/dress_{id:06}_0_{colorset:02}`),
/// preferring colorset `00`.
pub fn find_dress_icon_entry<'a>(
    dress_id: i32,
    manifest: &'a [ManifestEntry],
) -> Option<&'a ManifestEntry> {
    let candidates = [
        format!("outgame/dress/dress_{dress_id:06}_0_00"),
        format!("outgame/dress/dress_{dress_id:06}_0_01"),
        format!("outgame/dress/dress_{dress_id:06}_0_02"),
        format!("outgame/dress/dress_{dress_id:06}_0_03"),
        format!("outgame/dress/dress_{dress_id:06}_0"),
    ];
    candidates
        .iter()
        .find_map(|cand| manifest.iter().find(|e| e.name == *cand))
}

/// Finds the highest-priority outgame dress icon bundle entry that physically exists on disk,
/// falling back to manifest-only lookup if none are verified on disk.
pub fn find_dress_icon_entry_on_disk<'a>(
    dress_id: i32,
    manifest: &'a [ManifestEntry],
    game_dir: &Path,
) -> Option<&'a ManifestEntry> {
    let candidates = [
        format!("outgame/dress/dress_{dress_id:06}_0_00"),
        format!("outgame/dress/dress_{dress_id:06}_0_01"),
        format!("outgame/dress/dress_{dress_id:06}_0_02"),
        format!("outgame/dress/dress_{dress_id:06}_0_03"),
        format!("outgame/dress/dress_{dress_id:06}_0"),
    ];
    for cand in &candidates {
        if let Some(entry) = manifest
            .iter()
            .find(|e| e.name == *cand && e.exists_on_disk(game_dir))
        {
            return Some(entry);
        }
    }
    find_dress_icon_entry(dress_id, manifest)
}

/// Discriminator key for caching textures, keeping album jackets and character avatars isolated.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TextureKey {
    Jacket { game_path: String, music_id: i32 },
    Avatar { game_path: String, chara_id: i32 },
    Dress { game_path: String, dress_id: i32 },
    SupportCard { game_path: String, card_id: u32 },
}

impl TextureKey {
    /// Produces a unique identifier for the egui texture registry.
    pub fn texture_name(&self) -> String {
        match self {
            Self::Jacket {
                game_path,
                music_id,
            } => format!("tex_jkt_{game_path}_{music_id}"),
            Self::Avatar {
                game_path,
                chara_id,
            } => format!("tex_ava_{game_path}_{chara_id}"),
            Self::Dress {
                game_path,
                dress_id,
            } => format!("tex_drs_{game_path}_{dress_id}"),
            Self::SupportCard { game_path, card_id } => format!("tex_gcd_{game_path}_{card_id}"),
        }
    }
}

/// Request sent to the background texture decoding worker thread.
struct TextureLoadRequest {
    key: TextureKey,
    file_path: PathBuf,
    encryption_key: i64,
    generation: u64,
}

/// Response returned from the background texture decoding worker thread.
struct TextureLoadResponse {
    key: TextureKey,
    result: Result<DecodedImage, String>,
    generation: u64,
}

/// Current state of a cached texture entry in the UI.
#[derive(Clone)]
pub enum TextureSlot {
    Loading,
    Ready(egui::TextureHandle),
    Failed(String),
}

/// Slot state for album jacket textures with detailed failure classification.
#[derive(Clone)]
pub enum JacketSlot<'a> {
    Ready(&'a egui::TextureHandle),
    Loading,
    NotDownloaded,
    NotAvailable,
    Failed(String),
}

impl<'a> JacketSlot<'a> {
    pub fn ready(self) -> Option<&'a egui::TextureHandle> {
        match self {
            Self::Ready(h) => Some(h),
            _ => None,
        }
    }
}

/// Slot state for outfit/dress textures with failure classification.
#[derive(Clone)]
pub enum DressSlot<'a> {
    Ready(&'a egui::TextureHandle),
    Loading,
    NotFound,
    Failed(String),
}

impl<'a> DressSlot<'a> {
    pub fn ready(self) -> Option<&'a egui::TextureHandle> {
        match self {
            Self::Ready(h) => Some(h),
            _ => None,
        }
    }
}

/// How long a failed texture load stays cached before expiring so the next
/// request retries it (e.g. after a game download completes).
const FAILED_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// Manages asynchronous loading, decoding, and LRU bounded caching for jacket/icon textures.
pub struct TextureManager {
    cache: HashMap<TextureKey, TextureSlot>,
    lru_order: VecDeque<TextureKey>,
    in_flight: HashSet<TextureKey>,
    /// When each `Failed` cache entry was recorded, used to expire and retry them.
    failed_since: HashMap<TextureKey, Instant>,
    /// Prefix prepended to every egui texture name so multiple managers on the
    /// same `egui::Context` (Music and Live tabs) never share texture slots.
    name_prefix: String,
    tx_req: Sender<TextureLoadRequest>,
    rx_resp: Receiver<TextureLoadResponse>,
    max_capacity: usize,
    generation: u64,
}

impl Default for TextureManager {
    fn default() -> Self {
        Self::new(128, "music_")
    }
}

impl TextureManager {
    /// Creates a new TextureManager with the specified maximum cached texture capacity
    /// and a unique egui texture-name prefix.
    pub fn new(max_capacity: usize, name_prefix: &str) -> Self {
        let (tx_req, rx_req) = channel::<TextureLoadRequest>();
        let (tx_resp, rx_resp) = channel::<TextureLoadResponse>();

        thread::spawn(move || {
            while let Ok(req) = rx_req.recv() {
                let result = match File::open(&req.file_path) {
                    Ok(mut f) => {
                        let mut bytes = Vec::new();
                        if f.read_to_end(&mut bytes).is_ok() {
                            let is_webp = req
                                .file_path
                                .extension()
                                .and_then(|ext| ext.to_str())
                                .map(|s| s.eq_ignore_ascii_case("webp"))
                                .unwrap_or(false);

                            if is_webp {
                                match image::load_from_memory_with_format(
                                    &bytes,
                                    image::ImageFormat::WebP,
                                ) {
                                    Ok(dyn_img) => {
                                        let rgba = dyn_img.to_rgba8();
                                        let (w, h) = rgba.dimensions();
                                        Ok(DecodedImage {
                                            width: w,
                                            height: h,
                                            rgba: rgba.into_raw(),
                                        })
                                    }
                                    Err(e) => Err(format!("WebP decode failed: {e}")),
                                }
                            } else {
                                crate::gameaudio::meta::decrypt_bundle_in_place(
                                    &mut bytes,
                                    req.encryption_key,
                                );
                                extract_texture_from_bundle(&bytes)
                            }
                        } else {
                            Err("Failed to read texture asset file".to_string())
                        }
                    }
                    Err(e) => Err(format!("Could not open texture file: {e}")),
                };

                let _ = tx_resp.send(TextureLoadResponse {
                    key: req.key,
                    result,
                    generation: req.generation,
                });
            }
        });

        Self {
            cache: HashMap::new(),
            lru_order: VecDeque::new(),
            in_flight: HashSet::new(),
            failed_since: HashMap::new(),
            name_prefix: name_prefix.to_string(),
            tx_req,
            rx_resp,
            max_capacity,
            generation: 0,
        }
    }

    /// Polls completed background texture decodes and uploads them to GPU texture handles.
    pub fn poll(&mut self, ctx: &egui::Context) {
        let mut loaded_any = false;
        while let Ok(resp) = self.rx_resp.try_recv() {
            if resp.generation != self.generation {
                continue;
            }
            self.in_flight.remove(&resp.key);

            match resp.result {
                Ok(img) => {
                    let color_img = egui::ColorImage::from_rgba_unmultiplied(
                        [img.width as usize, img.height as usize],
                        &img.rgba,
                    );
                    let handle = ctx.load_texture(
                        format!("{}{}", self.name_prefix, resp.key.texture_name()),
                        color_img,
                        egui::TextureOptions::LINEAR,
                    );
                    self.insert_ready(resp.key, handle);
                    loaded_any = true;
                }
                Err(err) => {
                    self.mark_failed(resp.key, err);
                }
            }
        }

        // Expire failed entries after a while so the next request retries them
        // (e.g. a `not_downloaded` jacket after the game finishes downloading).
        let expired: Vec<TextureKey> = self
            .failed_since
            .iter()
            .filter(|(_, since)| since.elapsed() >= FAILED_RETRY_INTERVAL)
            .map(|(key, _)| key.clone())
            .collect();
        for key in &expired {
            self.failed_since.remove(key);
            self.cache.remove(key);
        }

        if loaded_any {
            ctx.request_repaint();
        } else if !self.in_flight.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    /// Records a failed load so it can expire and be retried after [`FAILED_RETRY_INTERVAL`].
    fn mark_failed(&mut self, key: TextureKey, reason: String) {
        self.failed_since.insert(key.clone(), Instant::now());
        self.cache.insert(key, TextureSlot::Failed(reason));
    }

    /// Moves a cache-hit key to the back of the LRU order so visible textures are evicted last.
    fn touch_lru(&mut self, key: &TextureKey) {
        if let Some(pos) = self.lru_order.iter().position(|k| k == key) {
            if let Some(k) = self.lru_order.remove(pos) {
                self.lru_order.push_back(k);
            }
        }
    }

    /// Inserts a ready texture handle into the bounded LRU cache.
    ///
    /// Eviction is driven by the number of `Ready` entries (`lru_order.len()`), so
    /// `Loading`/`Failed` entries never push a displayed texture out of the cache.
    fn insert_ready(&mut self, key: TextureKey, handle: egui::TextureHandle) {
        while self.lru_order.len() >= self.max_capacity {
            while let Some(old_key) = self.lru_order.pop_front() {
                if self.cache.remove(&old_key).is_some() {
                    break;
                }
            }
        }
        self.lru_order.push_back(key.clone());
        self.cache.insert(key, TextureSlot::Ready(handle));
    }

    /// Retrieves album jacket status, or queues an asynchronous background load.
    pub fn get_or_request_jacket_slot<'a>(
        &'a mut self,
        game_path: &str,
        music_id: i32,
        manifest: &[ManifestEntry],
    ) -> JacketSlot<'a> {
        let key = TextureKey::Jacket {
            game_path: game_path.to_string(),
            music_id,
        };

        if self.cache.contains_key(&key) {
            self.touch_lru(&key);
            return match self.cache.get(&key) {
                Some(TextureSlot::Ready(handle)) => JacketSlot::Ready(handle),
                Some(TextureSlot::Loading) => JacketSlot::Loading,
                Some(TextureSlot::Failed(reason)) => match reason.as_str() {
                    "not_downloaded" => JacketSlot::NotDownloaded,
                    "not_available" => JacketSlot::NotAvailable,
                    err => JacketSlot::Failed(err.to_string()),
                },
                None => JacketSlot::NotAvailable,
            };
        }

        if self.in_flight.contains(&key) {
            return JacketSlot::Loading;
        }

        // Locate jacket file in manifest (preferring an on-disk variant)
        let game_dir = Path::new(game_path);
        if let Some(entry) = find_jacket_entry_on_disk(music_id, manifest, game_dir) {
            let path = entry.file_path(game_dir);
            if path.is_file() {
                self.in_flight.insert(key.clone());
                self.cache.insert(key.clone(), TextureSlot::Loading);
                let _ = self.tx_req.send(TextureLoadRequest {
                    key,
                    file_path: path,
                    encryption_key: entry.encryption_key,
                    generation: self.generation,
                });
                return JacketSlot::Loading;
            } else {
                self.mark_failed(key, "not_downloaded".to_string());
                return JacketSlot::NotDownloaded;
            }
        }

        self.mark_failed(key, "not_available".to_string());
        JacketSlot::NotAvailable
    }

    /// Retrieves an already-loaded album jacket handle, or queues a non-blocking background load.
    pub fn get_or_request_jacket<'a>(
        &'a mut self,
        game_path: &str,
        music_id: i32,
        manifest: &[ManifestEntry],
    ) -> Option<&'a egui::TextureHandle> {
        self.get_or_request_jacket_slot(game_path, music_id, manifest)
            .ready()
    }

    /// Retrieves the slot state for an outfit dress icon, or queues a background load.
    pub fn get_or_request_dress_slot<'a>(
        &'a mut self,
        game_path: &str,
        dress_id: i32,
        manifest: &[ManifestEntry],
    ) -> DressSlot<'a> {
        if dress_id <= 0 {
            return DressSlot::NotFound;
        }

        let key = TextureKey::Dress {
            game_path: game_path.to_string(),
            dress_id,
        };

        if self.cache.contains_key(&key) {
            self.touch_lru(&key);
            return match self.cache.get(&key) {
                Some(TextureSlot::Ready(handle)) => DressSlot::Ready(handle),
                Some(TextureSlot::Loading) => DressSlot::Loading,
                Some(TextureSlot::Failed(reason)) => match reason.as_str() {
                    "not_found" => DressSlot::NotFound,
                    err => DressSlot::Failed(err.to_string()),
                },
                None => DressSlot::NotFound,
            };
        }

        if self.in_flight.contains(&key) {
            return DressSlot::Loading;
        }

        let game_dir = Path::new(game_path);
        let entry = find_dress_icon_entry_on_disk(dress_id, manifest, game_dir);
        if let Some(entry) = entry {
            let path = entry.file_path(game_dir);
            if path.is_file() {
                self.in_flight.insert(key.clone());
                self.cache.insert(key.clone(), TextureSlot::Loading);
                let _ = self.tx_req.send(TextureLoadRequest {
                    key,
                    file_path: path,
                    encryption_key: entry.encryption_key,
                    generation: self.generation,
                });
                return DressSlot::Loading;
            }
        }

        self.mark_failed(key, "not_found".to_string());
        DressSlot::NotFound
    }

    /// Retrieves an already-loaded dress icon handle, or queues a non-blocking background load.
    ///
    /// Resolves the outgame dress icon bundle (`outgame/dress/dress_{id:06}_0_{colorset:02}`,
    /// colorset `00` preferred) that exists on disk. Dresses without an icon bundle resolve to
    /// `None` (UI renders a placeholder).
    pub fn get_or_request_dress(
        &mut self,
        game_path: &str,
        dress_id: i32,
        manifest: &[ManifestEntry],
    ) -> Option<&egui::TextureHandle> {
        self.get_or_request_dress_slot(game_path, dress_id, manifest)
            .ready()
    }

    /// Retrieves an already-loaded character avatar handle, or queues an asynchronous background load.
    ///
    /// Priority order:
    /// 1. Game installation asset bundle matching `chr_icon_####` that exists on disk
    /// 2. Packaged asset fallback in `app/assets/umas/`
    /// 3. Returns `None` (triggers UI placeholder rendering)
    pub fn get_or_request_avatar(
        &mut self,
        game_path: &str,
        chara_id: i32,
        manifest: &[ManifestEntry],
        packaged_root: Option<&Path>,
    ) -> Option<&egui::TextureHandle> {
        if chara_id <= 0 {
            return None;
        }

        let key = TextureKey::Avatar {
            game_path: game_path.to_string(),
            chara_id,
        };

        if self.cache.contains_key(&key) {
            self.touch_lru(&key);
            return match self.cache.get(&key) {
                Some(TextureSlot::Ready(handle)) => Some(handle),
                _ => None,
            };
        }

        if self.in_flight.contains(&key) {
            return None;
        }

        // 1. Check if game asset exists in manifest and physically on disk
        if !game_path.is_empty() {
            let game_dir = Path::new(game_path);
            if let Some(entry) = find_chara_icon_entry_on_disk(chara_id, manifest, game_dir) {
                let path = entry.file_path(game_dir);
                if path.is_file() {
                    self.in_flight.insert(key.clone());
                    self.cache.insert(key.clone(), TextureSlot::Loading);
                    let _ = self.tx_req.send(TextureLoadRequest {
                        key,
                        file_path: path,
                        encryption_key: entry.encryption_key,
                        generation: self.generation,
                    });
                    return None;
                }
            }
        }

        // 2. Fallback to packaged webp assets in app/assets/umas/
        if let Some(fallback_path) = find_packaged_uma_art(chara_id, packaged_root) {
            if fallback_path.is_file() {
                self.in_flight.insert(key.clone());
                self.cache.insert(key.clone(), TextureSlot::Loading);
                let _ = self.tx_req.send(TextureLoadRequest {
                    key,
                    file_path: fallback_path,
                    encryption_key: 0,
                    generation: self.generation,
                });
                return None;
            }
        }

        // 3. Neither game asset nor packaged art found
        self.mark_failed(key, "not_found".to_string());
        None
    }

    /// Retrieves an already-loaded support card artwork handle, or queues a non-blocking
    /// background decode. Prefers full/standard card art bundles under `supportcard/` and falls
    /// back to packaged WebP art in `app/assets/cards/{id}.webp`.
    pub fn get_or_request_support_card(
        &mut self,
        game_path: &str,
        card_id: u32,
        manifest: &[ManifestEntry],
        packaged_root: Option<&Path>,
    ) -> Option<&egui::TextureHandle> {
        if card_id == 0 {
            return None;
        }
        let key = TextureKey::SupportCard {
            game_path: game_path.to_string(),
            card_id,
        };
        if self.cache.contains_key(&key) {
            self.touch_lru(&key);
            return match self.cache.get(&key) {
                Some(TextureSlot::Ready(handle)) => Some(handle),
                _ => None,
            };
        }
        if self.in_flight.contains(&key) {
            return None;
        }

        if !game_path.is_empty() {
            let game_dir = Path::new(game_path);
            if let Some(entry) = find_support_card_entry_on_disk(card_id, manifest, game_dir) {
                let path = entry.file_path(game_dir);
                if path.is_file() {
                    self.in_flight.insert(key.clone());
                    self.cache.insert(key.clone(), TextureSlot::Loading);
                    let _ = self.tx_req.send(TextureLoadRequest {
                        key,
                        file_path: path,
                        encryption_key: entry.encryption_key,
                        generation: self.generation,
                    });
                    return None;
                }
            }
        }

        if let Some(path) = find_packaged_card_art(card_id, packaged_root)
            && path.is_file()
        {
            self.in_flight.insert(key.clone());
            self.cache.insert(key.clone(), TextureSlot::Loading);
            let _ = self.tx_req.send(TextureLoadRequest {
                key,
                file_path: path,
                encryption_key: 0,
                generation: self.generation,
            });
            return None;
        }

        self.mark_failed(key, "not_found".to_string());
        None
    }

    /// Clears cached failed jacket entries to allow retry after game readiness scan or download.
    pub fn clear_failed_jackets(&mut self) {
        self.failed_since
            .retain(|k, _| !matches!(k, TextureKey::Jacket { .. }));
        self.cache.retain(|k, v| {
            if matches!(k, TextureKey::Jacket { .. }) {
                !matches!(v, TextureSlot::Failed(_))
            } else {
                true
            }
        });
    }

    /// Clears all cached failed texture entries (jackets, avatars, and dress icons)
    /// to allow retry after a game readiness scan or download.
    pub fn clear_failed(&mut self) {
        self.failed_since.clear();
        self.cache
            .retain(|_, v| !matches!(v, TextureSlot::Failed(_)));
    }

    /// Clears cached textures (useful when switching game directories or active regions).
    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.cache.clear();
        self.lru_order.clear();
        self.in_flight.clear();
        self.failed_since.clear();
    }
}

/// Checks if an entry name matches an icon candidate without picking unwanted variants
/// (such as trained icons, mob icons for normal umas, plushies, push pins, or skills).
fn is_valid_chara_icon_entry(entry_name: &str, candidate: &str, chara_id: i32) -> bool {
    let n = entry_name.to_ascii_lowercase();
    if n.contains("trained_")
        || n.contains("generate_")
        || n.contains("plushie_")
        || n.contains("push_")
        || n.contains("course_")
        || n.contains("skill")
    {
        return false;
    }
    if chara_id < 8000 && (n.contains("mob/") || n.contains("mob_")) {
        return false;
    }
    n.match_indices(candidate).any(|(pos, _)| {
        let end = pos + candidate.len();
        let starts_component = pos == 0 || n.as_bytes()[pos - 1] == b'/';
        let ends_component = end == n.len() || matches!(n.as_bytes()[end], b'/' | b'.');
        starts_component && ends_component
    })
}

/// Returns ordered search candidate patterns for locating a character icon.
pub fn chara_icon_candidate_patterns(chara_id: i32) -> Vec<String> {
    let id_4 = format!("{chara_id:04}");
    let id_str = chara_id.to_string();

    vec![
        format!("chr_icon_{id_4}"),
        format!("chr_icon_{id_4}_{id_4}01_01"),
        format!("chr_icon_{id_4}_{id_4}01"),
        format!("chr_icon_{id_4}_{id_4}02_01"),
        format!("chr_icon_{id_4}_{id_4}02"),
        format!("chr_icon_{id_4}_000001_01"),
        format!("chr_icon_{id_4}_000101_01"),
        format!("chr_icon_{id_4}01"),
        format!("chr_icon_{id_4}_00"),
        format!("chr_icon_{id_4}_01"),
        format!("chr_icon_{id_4}_"),
        format!("chr_icon_{id_str}"),
        format!("chr_icon_{id_str}_{id_str}01_01"),
        format!("chr_icon_{id_str}01"),
        format!("chr_icon_{id_str}_"),
    ]
}

/// Finds the most relevant character icon asset entry in the game manifest for a given chara ID.
pub fn find_chara_icon_entry<'a>(
    chara_id: i32,
    manifest: &'a [ManifestEntry],
) -> Option<&'a ManifestEntry> {
    if chara_id <= 0 {
        return None;
    }

    let candidates = chara_icon_candidate_patterns(chara_id);
    for candidate in &candidates {
        if let Some(entry) = manifest
            .iter()
            .find(|e| is_valid_chara_icon_entry(&e.name, candidate, chara_id))
        {
            return Some(entry);
        }
    }

    None
}

/// Finds the highest-priority character icon asset entry that physically exists on disk.
/// Falls back to manifest-only lookup if none are verified on disk.
pub fn find_chara_icon_entry_on_disk<'a>(
    chara_id: i32,
    manifest: &'a [ManifestEntry],
    game_dir: &Path,
) -> Option<&'a ManifestEntry> {
    if chara_id <= 0 {
        return None;
    }

    let candidates = chara_icon_candidate_patterns(chara_id);
    for candidate in &candidates {
        for entry in manifest
            .iter()
            .filter(|e| is_valid_chara_icon_entry(&e.name, candidate, chara_id))
        {
            if entry.exists_on_disk(game_dir) {
                return Some(entry);
            }
        }
    }

    find_chara_icon_entry(chara_id, manifest)
}

/// Finds an outfit icon bundle for `chara_id` + `dress_id` on disk (`chr_icon_####_######_02`,
/// `_01`, then the base character icon).
pub fn find_chara_icon_entry_for_dress_on_disk<'a>(
    chara_id: i32,
    dress_id: i32,
    manifest: &'a [ManifestEntry],
    game_dir: &Path,
) -> Option<&'a ManifestEntry> {
    if chara_id <= 0 {
        return None;
    }
    let id_4 = format!("{chara_id:04}");
    if dress_id > 0 {
        for candidate in [
            format!("chr_icon_{id_4}_{dress_id}_02"),
            format!("chr_icon_{id_4}_{dress_id}_01"),
            format!("chr_icon_{id_4}_{dress_id}"),
        ] {
            for entry in manifest
                .iter()
                .filter(|entry| is_valid_chara_icon_entry(&entry.name, &candidate, chara_id))
            {
                if entry.exists_on_disk(game_dir) {
                    return Some(entry);
                }
            }
        }
    }
    find_chara_icon_entry_on_disk(chara_id, manifest, game_dir)
}

fn decode_chara_icon_entry(
    entry: &ManifestEntry,
    game_dir: &Path,
) -> Result<DecodedImage, String> {
    let path = entry.file_path(game_dir);
    let mut bytes = std::fs::read(&path)
        .map_err(|e| format!("Could not read character icon {}: {e}", path.display()))?;
    crate::gameaudio::meta::decrypt_bundle_in_place(&mut bytes, entry.encryption_key);
    extract_texture_from_bundle(&bytes)
}

/// Extracts an outfit icon from the local game install and writes it atomically to
/// `<cache_dir>/<uma_id>.png` for the UI's offline avatar cache.
pub fn extract_uma_icon_to_cache(
    chara_id: i32,
    dress_id: i32,
    manifest: &[ManifestEntry],
    game_dir: &Path,
    cache_dir: &Path,
    uma_id: u32,
) -> Result<PathBuf, String> {
    if uma_id == 0 {
        return Err("invalid uma id".to_string());
    }
    let entry = find_chara_icon_entry_for_dress_on_disk(chara_id, dress_id, manifest, game_dir)
        .ok_or_else(|| "character icon not found in game assets".to_string())?;
    let img = decode_chara_icon_entry(entry, game_dir)?;
    let rgba = image::RgbaImage::from_raw(img.width, img.height, img.rgba)
        .ok_or_else(|| "character icon dimensions do not match its pixels".to_string())?;
    let mut encoded = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(rgba)
        .write_to(&mut encoded, image::ImageFormat::Png)
        .map_err(|e| format!("encode character icon: {e}"))?;
    let path = cache_dir.join(format!("{uma_id}.png"));
    crate::settings::write_atomic_bytes(&path, encoded.get_ref())?;
    Ok(path)
}

/// Returns support card art bundle candidates for `card_id`, best first
/// (`support_card_s_*` full art, `tex_support_card_*`, then `support_thumb_*`).
fn support_card_file_candidates(card_id: u32) -> [String; 3] {
    [
        format!("support_card_s_{card_id}"),
        format!("tex_support_card_{card_id}"),
        format!("support_thumb_{card_id}"),
    ]
}

fn find_support_card_entry_matching<'a>(
    card_id: u32,
    manifest: &'a [ManifestEntry],
    game_dir: Option<&Path>,
) -> Option<&'a ManifestEntry> {
    if card_id == 0 {
        return None;
    }
    let dirs = [format!("support{card_id:05}"), format!("support{card_id}")];
    for name in support_card_file_candidates(card_id) {
        for dir in &dirs {
            let exact = format!("supportcard/{dir}/{name}");
            if let Some(entry) = manifest.iter().find(|e| {
                e.name.eq_ignore_ascii_case(&exact) && game_dir.is_none_or(|d| e.exists_on_disk(d))
            }) {
                return Some(entry);
            }
        }
        let suffix = format!("/{name}");
        if let Some(entry) = manifest.iter().find(|e| {
            let n = e.name.to_ascii_lowercase();
            n.starts_with("supportcard/")
                && (n == name || n.ends_with(&suffix))
                && game_dir.is_none_or(|d| e.exists_on_disk(d))
        }) {
            return Some(entry);
        }
    }
    None
}

/// Finds the preferred support card artwork bundle in the game manifest for `card_id`.
pub fn find_support_card_entry<'a>(
    card_id: u32,
    manifest: &'a [ManifestEntry],
) -> Option<&'a ManifestEntry> {
    find_support_card_entry_matching(card_id, manifest, None)
}

/// Finds the preferred support card artwork bundle that physically exists on disk, falling back
/// to a manifest-only match when no file is present.
pub fn find_support_card_entry_on_disk<'a>(
    card_id: u32,
    manifest: &'a [ManifestEntry],
    game_dir: &Path,
) -> Option<&'a ManifestEntry> {
    if let Some(entry) = find_support_card_entry_matching(card_id, manifest, Some(game_dir)) {
        return Some(entry);
    }
    find_support_card_entry(card_id, manifest)
}

/// Locates packaged support card art in `app/assets/cards/{id}.webp` for fallback display.
pub fn find_packaged_card_art(card_id: u32, root: Option<&Path>) -> Option<PathBuf> {
    if card_id == 0 {
        return None;
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let base_dirs = [
        root.map(|r| r.join("app").join("assets").join("cards")),
        root.map(|r| r.join("assets").join("cards")),
        crate::data::find_root(None).map(|r| r.join("app").join("assets").join("cards")),
        crate::data::find_root(None).map(|r| r.join("assets").join("cards")),
        exe_dir
            .as_ref()
            .map(|d| d.join("app").join("assets").join("cards")),
        exe_dir.as_ref().map(|d| d.join("assets").join("cards")),
        Some(PathBuf::from("app/assets/cards")),
        Some(PathBuf::from("assets/cards")),
    ];
    let file = format!("{card_id}.webp");
    base_dirs
        .iter()
        .flatten()
        .map(|dir| dir.join(&file))
        .find(|path| path.is_file())
}

/// Locates a packaged character art image in `app/assets/umas/` for fallback display.
pub fn find_packaged_uma_art(chara_id: i32, root: Option<&Path>) -> Option<PathBuf> {
    if chara_id <= 0 {
        return None;
    }

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let base_dirs = [
        root.map(|r| r.join("app").join("assets").join("umas")),
        root.map(|r| r.join("assets").join("umas")),
        crate::data::find_root(None).map(|r| r.join("app").join("assets").join("umas")),
        crate::data::find_root(None).map(|r| r.join("assets").join("umas")),
        exe_dir
            .as_ref()
            .map(|d| d.join("app").join("assets").join("umas")),
        exe_dir.as_ref().map(|d| d.join("assets").join("umas")),
        Some(PathBuf::from("app/assets/umas")),
        Some(PathBuf::from("assets/umas")),
    ];

    let candidates = [
        format!("{chara_id:04}01.webp"),
        format!("{chara_id}01.webp"),
        format!("{chara_id:04}02.webp"),
        format!("{chara_id}02.webp"),
        format!("{chara_id:04}03.webp"),
        format!("{chara_id}03.webp"),
    ];

    for base_opt in &base_dirs {
        if let Some(base) = base_opt {
            if base.is_dir() {
                for cand in &candidates {
                    let path = base.join(cand);
                    if path.is_file() {
                        return Some(path);
                    }
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_manifest_entry(name: &str, hash: &str) -> ManifestEntry {
        ManifestEntry {
            id: 1,
            name: name.to_string(),
            dependencies: None,
            group: 1,
            length: 1024,
            checksum: 12345,
            hash_name: hash.to_string(),
            kind: 1,
            state: 1,
            priority: 0,
            encryption_key: 0,
        }
    }

    #[test]
    fn test_chara_icon_filtering_excludes_unwanted() {
        assert!(!is_valid_chara_icon_entry(
            "chara/chr1001/trained_chr_icon_1001",
            "chr_icon_1001",
            1001
        ));
        assert!(!is_valid_chara_icon_entry(
            "chara/chr1001/generate_chr_icon_1001",
            "chr_icon_1001",
            1001
        ));
        assert!(!is_valid_chara_icon_entry(
            "mob/mob_chr_icon_1001",
            "chr_icon_1001",
            1001
        ));
        assert!(!is_valid_chara_icon_entry(
            "outgame/skillicon/utx_ico_skill_1001",
            "chr_icon_1001",
            1001
        ));
        assert!(is_valid_chara_icon_entry(
            "chara/chr1001/chr_icon_1001",
            "chr_icon_1001",
            1001
        ));
        assert!(is_valid_chara_icon_entry(
            "chara/chr1001/chr_icon_1001_100101_01",
            "chr_icon_1001_100101_01",
            1001
        ));
    }

    #[test]
    fn test_chara_icon_candidate_priority() {
        let manifest = vec![
            make_test_manifest_entry("chara/chr1001/chr_icon_1001_100101_01", "HASH_COSTUME"),
            make_test_manifest_entry("chara/chr1001/chr_icon_1001", "HASH_BASE"),
        ];

        let found = find_chara_icon_entry(1001, &manifest);
        assert!(found.is_some());
        // Base icon has higher priority than costume icon
        assert_eq!(found.unwrap().hash_name, "HASH_BASE");
    }

    #[test]
    fn test_texture_key_isolation() {
        let key_global = TextureKey::Avatar {
            game_path: "C:\\Game\\Global".to_string(),
            chara_id: 1001,
        };
        let key_jp = TextureKey::Avatar {
            game_path: "D:\\Game\\JP".to_string(),
            chara_id: 1001,
        };
        let key_other = TextureKey::Avatar {
            game_path: "C:\\Game\\Global".to_string(),
            chara_id: 1002,
        };

        assert_ne!(key_global, key_jp);
        assert_ne!(key_global, key_other);
        assert_ne!(key_global.texture_name(), key_jp.texture_name());
    }

    #[test]
    fn test_packaged_uma_art_invalid_id() {
        assert!(find_packaged_uma_art(0, None).is_none());
        assert!(find_packaged_uma_art(-1, None).is_none());
    }
}
