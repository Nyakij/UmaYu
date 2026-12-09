//! Parser for the `livesettings` UnityFS bundle containing Winning Live stage configuration CSVs.
//!
//! ## Clean-room Reverse-Engineered `livesettings` Bundle & CSV Specification
//!
//! ### 1. Bundle Location in `meta` Manifest
//! - In the SQLite `meta` manifest (`table a`), the bundle has exact asset path `n = 'livesettings'`.
//! - On disk under `{game_dir}/dat/{hash[0..2]}/{hash}`, it is a UnityFS version 7/8 archive
//!   (Unity `2022.3.x`, flags `0x243`: LZ4-compressed block info at header end + 16-byte block
//!   alignment).
//!
//! ### 2. Serialized `TextAsset` Layout Inside Decompressed Bundle Stream
//! Each Winning Live song's stage configuration is stored as a Unity `TextAsset` whose `m_Name`
//! is the numeric `music_id` string (e.g., `"1001"`, `"1004"`, `"1026"`):
//! - `m_Name`: 4-byte little-endian `u32` byte length, followed by UTF-8 characters (`"1001"`),
//!   padded to a 4-byte boundary.
//! - `m_Script`: 4-byte little-endian `u32` byte length, followed by UTF-8 CSV text, padded to a
//!   4-byte boundary.
//!
//! ### 3. CSV Columns & Row Types (`id,type,param1,param2,param3,param4,param5`)
//! Each CSV starts with the header `id,type,param1,param2,param3,param4,param5`.
//! Subsequent rows have integer `id` (row sequence index) and `type` (setting category):
//! - `type = 0`: Camera/directing timeline (`cutt`) asset name in `param1` (e.g., `Cutt_son1001`).
//! - `type = 1`: Stage environment 3D asset ID in `param1` (e.g., `10102`, `20001`), variant in `param2`.
//! - `type = 2`: Stage setting flag in `param1` (e.g., `0`).
//! - `type = 4`: Stage monitor UV movie asset name in `param1` (e.g., `gal_UVmovie_1001_00`).
//! - `type = 5`: Performer motion sequence slot index in `param1` (`0, 1, 2, ...`). The count of
//!   `type = 5` rows equals the active stage performer formation count for that song.
//! - `type = 10`: Audience animation clip name in `param1` (e.g., `anm_env_live_cmn_audience00_...`).
//! - `type = 11`: Stage projector texture name in `param1` (`tex_env_live_cmn_projector...`),
//!   projector slot index in `param2`.

use std::collections::HashMap;
use std::path::Path;

use crate::gameaudio::ManifestEntry;
use crate::gameaudio::master::LiveData;
use crate::gameaudio::unity::center_out_to_stage_pos;

/// Parsed stage and performer formation metadata for a single Winning Live song (`music_id`).
#[derive(Debug, Clone, Default)]
pub struct LiveStageData {
    /// Song identifier (`music_id`).
    pub music_id: i32,
    /// Camera & timeline asset name (`type = 0`, e.g., `"Cutt_son1001"`).
    pub cutt_name: Option<String>,
    /// Stage environment 3D ID (`type = 1`, e.g., 10102).
    pub stage_env_id: Option<i32>,
    /// Stage environment variant (`type = 1`, `param2`).
    pub stage_variant: i32,
    /// Motion sequence indices for each performer slot (`type = 5`).
    pub motion_seq_indices: Vec<i32>,
    /// Ordered chara dance motion clip asset names for the song's motion worksheet
    /// (intro → verse 1 → verse 2 → final chorus), resolved from the manifest.
    pub motion_sequence_assets: Vec<String>,
    /// Stage monitor UV movie asset names (`type = 4`).
    pub uv_movies: Vec<String>,
    /// Audience animation clip names (`type = 10`).
    pub audience_clips: Vec<String>,
    /// Stage projector texture names and slot indices (`type = 11`).
    pub projector_textures: Vec<(String, i32)>,
    /// Number of performer slots on stage (derived from `type = 5` rows or fallback `live_member_number`).
    pub member_count: usize,
    /// Left-to-right stage position indices (`0..member_count`) for each center-out slot `0..member_count`.
    pub stage_positions: Vec<usize>,
    /// Whether this entry was populated from the `livesettings` bundle (`true`) or fallback DB (`false`).
    pub from_bundle: bool,
    /// Anomalies found while parsing or validating this entry (unknown row types, missing
    /// required fields); empty when the authored data matches the known schema.
    pub warnings: Vec<String>,
}

impl LiveStageData {
    /// Constructs a fallback `LiveStageData` from `live_data` when `livesettings` has no entry.
    pub fn fallback_for_song(music_id: i32, live_member_number: i32) -> Self {
        let member_count = if live_member_number > 0 {
            live_member_number as usize
        } else {
            3
        };
        let stage_positions = (0..member_count)
            .map(|slot| center_out_to_stage_pos(slot, member_count))
            .collect();
        Self {
            music_id,
            cutt_name: Some(format!("Cutt_son{music_id}")),
            stage_env_id: None,
            stage_variant: 0,
            motion_seq_indices: (0..member_count as i32).collect(),
            motion_sequence_assets: Vec::new(),
            uv_movies: Vec::new(),
            audience_clips: Vec::new(),
            projector_textures: Vec::new(),
            member_count,
            stage_positions,
            from_bundle: false,
            warnings: Vec::new(),
        }
    }
}

/// Ordered chara motion worksheet sections for a Winning Live song.
///
/// The `livesettings` CSV itself only stores per-slot motion-sequence *indices* (`type = 5`);
/// the actual per-character dance clips live under `3d/motion/live/body/son{music_id}/` named
/// `anm_liv_son{music_id}_{section}`. The canonical concert progression is
/// intro (`1st_int_all`) → `1st` → `2nd` → `3rd`, so the worksheet is reconstructed by
/// resolving those section names against the manifest in this order, skipping missing ones.
pub fn chara_motion_asset_candidates(music_id: i32, manifest: &[ManifestEntry]) -> Vec<String> {
    const SECTIONS: [&str; 4] = ["1st_int_all", "1st", "2nd", "3rd"];
    let base = format!("3d/motion/live/body/son{music_id}/anm_liv_son{music_id}_");

    SECTIONS
        .iter()
        .filter_map(|sec| {
            let full = format!("{base}{sec}");
            manifest.iter().any(|e| e.name == full).then_some(full)
        })
        .collect()
}

/// Decompresses all storage blocks from a UnityFS bundle (versions 6, 7, and 8),
/// honoring the 16-byte alignment flags used by Unity 2020+ / 2022.3 bundles.
pub fn decompress_unityfs_bundle(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 32 || &data[0..7] != b"UnityFS" {
        return Err("Not a valid UnityFS bundle".to_string());
    }

    let mut pos = 0usize;
    let read_cstr = |p: &mut usize| -> Option<()> {
        while *p < data.len() && data[*p] != 0 {
            *p += 1;
        }
        if *p < data.len() {
            *p += 1;
            Some(())
        } else {
            None
        }
    };

    read_cstr(&mut pos).ok_or_else(|| "Truncated UnityFS signature".to_string())?;
    if pos + 4 > data.len() {
        return Err("Truncated UnityFS version".to_string());
    }
    let version = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
    pos += 4;
    read_cstr(&mut pos).ok_or_else(|| "Truncated UnityFS player version".to_string())?;
    read_cstr(&mut pos).ok_or_else(|| "Truncated UnityFS engine version".to_string())?;

    if pos + 20 > data.len() {
        return Err("Truncated UnityFS header sizes".to_string());
    }
    let _bundle_size = u64::from_be_bytes([
        data[pos],
        data[pos + 1],
        data[pos + 2],
        data[pos + 3],
        data[pos + 4],
        data[pos + 5],
        data[pos + 6],
        data[pos + 7],
    ]);
    let comp_meta_size =
        u32::from_be_bytes([data[pos + 8], data[pos + 9], data[pos + 10], data[pos + 11]]) as usize;
    let uncomp_meta_size = u32::from_be_bytes([
        data[pos + 12],
        data[pos + 13],
        data[pos + 14],
        data[pos + 15],
    ]) as usize;
    let flags = u32::from_be_bytes([
        data[pos + 16],
        data[pos + 17],
        data[pos + 18],
        data[pos + 19],
    ]);
    pos += 20;

    // UnityFS v7+ or flag 0x100 aligns cursor to 16 bytes after the 20-byte header block.
    if version >= 7 || (flags & 0x100) != 0 {
        pos = (pos + 15) & !15;
    }

    let (meta_offset, mut data_offset_start) = if (flags & 0x80) != 0 {
        if data.len() < comp_meta_size {
            return Err("UnityFS metadata size exceeds bundle length".to_string());
        }
        (data.len() - comp_meta_size, pos)
    } else {
        (pos, pos + comp_meta_size)
    };

    // Flag 0x200 aligns the start of the data blocks to a 16-byte boundary.
    if (flags & 0x200) != 0 {
        data_offset_start = (data_offset_start + 15) & !15;
    }

    if meta_offset + comp_meta_size > data.len() {
        return Err("UnityFS metadata range out of bounds".to_string());
    }

    let comp_meta = &data[meta_offset..meta_offset + comp_meta_size];
    let meta_bytes = match flags & 0x3F {
        0 => comp_meta.to_vec(),
        2 | 3 => lz4_flex::block::decompress(comp_meta, uncomp_meta_size)
            .map_err(|e| format!("UnityFS metadata LZ4 error: {e}"))?,
        other => return Err(format!("Unsupported UnityFS metadata compression: {other}")),
    };

    if meta_bytes.len() < 20 {
        return Err("UnityFS metadata too short".to_string());
    }
    let block_count = u32::from_be_bytes([
        meta_bytes[16],
        meta_bytes[17],
        meta_bytes[18],
        meta_bytes[19],
    ]) as usize;

    let mut mpos = 20usize;
    let mut dpos = data_offset_start;
    let mut decompressed = Vec::new();

    for _ in 0..block_count {
        if mpos + 10 > meta_bytes.len() {
            break;
        }
        let u_size = u32::from_be_bytes([
            meta_bytes[mpos],
            meta_bytes[mpos + 1],
            meta_bytes[mpos + 2],
            meta_bytes[mpos + 3],
        ]) as usize;
        let c_size = u32::from_be_bytes([
            meta_bytes[mpos + 4],
            meta_bytes[mpos + 5],
            meta_bytes[mpos + 6],
            meta_bytes[mpos + 7],
        ]) as usize;
        let b_flags = u16::from_be_bytes([meta_bytes[mpos + 8], meta_bytes[mpos + 9]]);
        mpos += 10;

        if dpos + c_size > data.len() {
            return Err("UnityFS data block exceeds bundle length".to_string());
        }
        let block_slice = &data[dpos..dpos + c_size];
        dpos += c_size;

        match b_flags & 0x3F {
            0 => decompressed.extend_from_slice(block_slice),
            2 | 3 => {
                let dec = lz4_flex::block::decompress(block_slice, u_size)
                    .map_err(|e| format!("UnityFS block LZ4 error: {e}"))?;
                decompressed.extend_from_slice(&dec);
            }
            _ => {}
        }
    }

    Ok(decompressed)
}

/// Scans decompressed `livesettings` bundle bytes for all serialized `TextAsset` CSV scripts
/// keyed by numeric `music_id` (e.g., `"1001" -> "id,type,param1,..."`).
pub fn extract_all_livesettings_csvs(bundle_bytes: &[u8]) -> Result<HashMap<i32, String>, String> {
    let raw = decompress_unityfs_bundle(bundle_bytes)?;
    let mut out = HashMap::new();

    if raw.len() < 16 {
        return Ok(out);
    }

    let mut idx = 0usize;
    while idx + 12 <= raw.len() {
        let name_len =
            u32::from_le_bytes([raw[idx], raw[idx + 1], raw[idx + 2], raw[idx + 3]]) as usize;

        if (3..=6).contains(&name_len) && idx + 4 + name_len <= raw.len() {
            let name_slice = &raw[idx + 4..idx + 4 + name_len];
            if name_slice.iter().all(|b| b.is_ascii_digit()) {
                let aligned_name = (name_len + 3) & !3;
                let script_pos = idx + 4 + aligned_name;

                if script_pos + 4 <= raw.len() {
                    let script_len = u32::from_le_bytes([
                        raw[script_pos],
                        raw[script_pos + 1],
                        raw[script_pos + 2],
                        raw[script_pos + 3],
                    ]) as usize;

                    if (20..=200_000).contains(&script_len)
                        && script_pos + 4 + script_len <= raw.len()
                    {
                        let script_bytes = &raw[script_pos + 4..script_pos + 4 + script_len];
                        if script_bytes.starts_with(b"id,type") {
                            if let (Ok(name_str), Ok(csv_text)) = (
                                std::str::from_utf8(name_slice),
                                std::str::from_utf8(script_bytes),
                            ) {
                                if let Ok(music_id) = name_str.parse::<i32>() {
                                    out.insert(music_id, csv_text.to_string());
                                    let aligned_script = (script_len + 3) & !3;
                                    idx = script_pos + 4 + aligned_script;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }
        }
        idx += 4;
    }

    Ok(out)
}

/// Parses a single `livesettings` CSV (`id,type,param1,param2,param3,param4,param5`) into [`LiveStageData`].
pub fn parse_livesettings_csv(
    music_id: i32,
    csv_text: &str,
    fallback_member_count: usize,
) -> LiveStageData {
    let mut cutt_name = None;
    let mut stage_env_id = None;
    let mut stage_variant = 0;
    let mut motion_seq_indices = Vec::new();
    let mut uv_movies = Vec::new();
    let mut audience_clips = Vec::new();
    let mut projector_textures = Vec::new();
    let mut warnings = Vec::new();

    for (line_idx, raw_line) in csv_text.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || (line_idx == 0 && line.starts_with("id,")) {
            continue;
        }
        let cols: Vec<&str> = line.split(',').collect();
        if cols.len() < 3 {
            continue;
        }
        let Ok(row_type) = cols[1].trim().parse::<i32>() else {
            continue;
        };
        let param1 = cols[2].trim();
        let param2 = cols.get(3).map(|s| s.trim()).unwrap_or("");

        match row_type {
            0 => {
                if !param1.is_empty() {
                    cutt_name = Some(param1.to_string());
                }
            }
            1 => {
                if let Ok(env_id) = param1.parse::<i32>() {
                    stage_env_id = Some(env_id);
                } else {
                    warnings.push(format!(
                        "invalid stage_env_id '{param1}' at line {}",
                        line_idx + 1
                    ));
                }
                if let Ok(var) = param2.parse::<i32>() {
                    stage_variant = var;
                }
            }
            4 => {
                if !param1.is_empty() {
                    uv_movies.push(param1.to_string());
                }
            }
            5 => {
                if let Ok(seq_idx) = param1.parse::<i32>() {
                    motion_seq_indices.push(seq_idx);
                }
            }
            10 => {
                if !param1.is_empty() {
                    audience_clips.push(param1.to_string());
                }
            }
            11 => {
                if !param1.is_empty() {
                    let slot = param2.parse::<i32>().unwrap_or(0);
                    projector_textures.push((param1.to_string(), slot));
                }
            }
            other => warnings.push(format!("unknown row type {other} at line {}", line_idx + 1)),
        }
    }

    if cutt_name.is_none() {
        warnings.push("missing cutt_name row (type 0)".to_string());
    }
    if stage_env_id.is_none() {
        warnings.push("missing stage_env_id row (type 1)".to_string());
    }

    let member_count = if !motion_seq_indices.is_empty() {
        motion_seq_indices.len()
    } else if fallback_member_count > 0 {
        fallback_member_count
    } else {
        3
    };

    if motion_seq_indices.is_empty() {
        warnings.push(format!(
            "no performer rows (type 5); member_count {member_count} taken from live_data fallback"
        ));
        motion_seq_indices = (0..member_count as i32).collect();
    }

    let stage_positions = (0..member_count)
        .map(|slot| center_out_to_stage_pos(slot, member_count))
        .collect();

    LiveStageData {
        music_id,
        cutt_name,
        stage_env_id,
        stage_variant,
        motion_seq_indices,
        motion_sequence_assets: Vec::new(),
        uv_movies,
        audience_clips,
        projector_textures,
        member_count,
        stage_positions,
        from_bundle: true,
        warnings,
    }
}

/// Loads and parses `LiveStageData` for all songs in `live_songs`, reading the `livesettings`
/// UnityFS bundle if present on disk and falling back to `live_data.live_member_number` otherwise.
pub fn load_all_livesettings(
    game_dir: &Path,
    manifest: &[ManifestEntry],
    live_songs: &[LiveData],
) -> HashMap<i32, LiveStageData> {
    let mut csv_map = HashMap::new();

    if let Some(entry) = manifest
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case("livesettings") || e.name.ends_with("/livesettings"))
    {
        let bundle_path = entry.file_path(game_dir);
        if let Ok(bytes) = std::fs::read(&bundle_path) {
            if let Ok(extracted) = extract_all_livesettings_csvs(&bytes) {
                csv_map = extracted;
            }
        }
    }

    let mut result = HashMap::with_capacity(live_songs.len().max(csv_map.len()));

    for song in live_songs {
        let fallback_members = if song.live_member_number > 0 {
            song.live_member_number as usize
        } else {
            3
        };
        if let Some(csv) = csv_map.remove(&song.music_id) {
            result.insert(
                song.music_id,
                parse_livesettings_csv(song.music_id, &csv, fallback_members),
            );
        } else {
            result.insert(
                song.music_id,
                LiveStageData::fallback_for_song(song.music_id, song.live_member_number),
            );
        }
    }

    for (music_id, csv) in csv_map {
        result
            .entry(music_id)
            .or_insert_with(|| parse_livesettings_csv(music_id, &csv, 3));
    }

    result
}
