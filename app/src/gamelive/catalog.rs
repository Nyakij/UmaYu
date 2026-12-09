//! Winning Live song catalog and background metadata builder.
//!
//! Aggregates song entries from `live_data` (`master.mdb`), stage formation parameters
//! from the `livesettings` bundle, and local disk readiness (instrumental accompaniment
//! and character vocal availability).

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::gameaudio::master::LiveData;
use crate::gameaudio::{AudioReadinessCache, GameRegion, ManifestEntry, MasterData};
use crate::gamelive::livesettings::{
    LiveStageData, chara_motion_asset_candidates, load_all_livesettings,
};

/// Deterministic pleasant stage accent RGB color from `music_id`.
pub fn song_accent_rgb(music_id: i32) -> (u8, u8, u8) {
    const PALETTE: [(u8, u8, u8); 8] = [
        (236, 112, 158), // Pink
        (96, 165, 250),  // Sky Blue
        (167, 139, 250), // Violet
        (52, 211, 153),  // Emerald
        (251, 146, 60),  // Sunset Orange
        (250, 204, 21),  // Gold
        (56, 189, 248),  // Cyan
        (244, 114, 182), // Rose
    ];
    PALETTE[(music_id.unsigned_abs() as usize) % PALETTE.len()]
}

/// A single concert song entry in the Winning Live catalog.
#[derive(Debug, Clone)]
pub struct LiveSongEntry {
    /// Song identifier (`music_id`).
    pub music_id: i32,
    /// Localized or original song title.
    pub title: String,
    /// Active stage performer slot count (from `livesettings` `type = 5` rows or `live_member_number`).
    pub member_count: usize,
    /// Default concert costume ID (`live_data.default_main_dress`, e.g., `101`).
    pub default_main_dress: i32,
    /// Stage environment 3D ID if present in `livesettings` (`type = 1`).
    pub stage_env_id: Option<i32>,
    /// Camera timeline (`cutt`) asset name (`type = 0`).
    pub cutt_name: Option<String>,
    /// True when the instrumental accompaniment (`oke` AWB) is downloaded on disk.
    pub oke_ready: bool,
    /// Number of permitted/candidate characters whose vocal track is downloaded on disk.
    pub ready_vocal_count: usize,
    /// Total number of permitted/candidate characters for this song.
    pub permitted_chara_count: usize,
    /// True when stage formation data was loaded from the `livesettings` bundle on disk.
    pub has_livesettings: bool,
    /// Song color RGB tuple from `live_data`.
    pub song_color: (u8, u8, u8),
}

/// Complete Winning Live catalog for a game region.
#[derive(Debug, Clone, Default)]
pub struct LiveCatalog {
    /// Region this catalog belongs to.
    pub region: GameRegion,
    /// Generation counter matching `GameAudioCatalog::load_generation` and `scan_generation`.
    pub generation: (u64, u64),
    /// Ordered list of concert songs.
    pub songs: Vec<LiveSongEntry>,
    /// Fast lookup map: `music_id` -> index in `songs`.
    pub song_index: HashMap<i32, usize>,
    /// Parsed `LiveStageData` keyed by `music_id`.
    pub stage_data: HashMap<i32, LiveStageData>,
    /// Whether the `livesettings` bundle was found and parsed from disk.
    pub bundle_loaded: bool,
    /// Deduplicated `livesettings` anomalies across songs, prefixed with `#music_id`
    /// (unknown row types, missing required fields, formation fallbacks).
    pub warnings: Vec<String>,
}

impl LiveCatalog {
    /// Looks up a song entry by `music_id`.
    pub fn song(&self, music_id: i32) -> Option<&LiveSongEntry> {
        self.song_index
            .get(&music_id)
            .and_then(|&idx| self.songs.get(idx))
    }

    /// Looks up stage formation metadata by `music_id`.
    pub fn stage(&self, music_id: i32) -> Option<&LiveStageData> {
        self.stage_data.get(&music_id)
    }
}

/// Builds a [`LiveCatalog`] on a background worker thread from the loaded manifest,
/// master database, and readiness cache.
pub fn build_live_catalog(
    region: GameRegion,
    generation: (u64, u64),
    game_dir: &Path,
    manifest: &Arc<Vec<ManifestEntry>>,
    master: &MasterData,
    readiness: &AudioReadinessCache,
) -> LiveCatalog {
    let valid_live_songs: Vec<LiveData> = master
        .live_songs
        .iter()
        .filter(|s| s.has_live != 0)
        .cloned()
        .collect();
    let valid_live_ids: std::collections::HashSet<i32> =
        valid_live_songs.iter().map(|s| s.music_id).collect();

    let mut stage_data = load_all_livesettings(game_dir, manifest, &valid_live_songs);
    stage_data.retain(|music_id, _| valid_live_ids.contains(music_id));
    let bundle_loaded = stage_data.values().any(|s| s.from_bundle);

    // Surface every parsed-data anomaly once, sorted so the toast/diagnostics are stable.
    let mut warnings: Vec<String> = stage_data
        .iter()
        .flat_map(|(music_id, stage)| {
            stage
                .warnings
                .iter()
                .map(move |warning| format!("#{music_id}: {warning}"))
        })
        .collect();
    warnings.sort();

    // Resolve each song's chara dance motion worksheet (intro → 1st → 2nd → 3rd) from the manifest.
    for (music_id, stage) in stage_data.iter_mut() {
        stage.motion_sequence_assets = chara_motion_asset_candidates(*music_id, manifest);
    }

    // Discover any manifest-only character vocal tracks per music_id
    let mut manifest_charas: HashMap<i32, Vec<i32>> = HashMap::new();
    for entry in manifest.iter() {
        if let Some((mid, cid)) = crate::gameaudio::parse_live_chara_entry_name(&entry.name) {
            if valid_live_ids.contains(&mid) {
                manifest_charas.entry(mid).or_default().push(cid);
            }
        }
    }

    let mut songs = Vec::with_capacity(valid_live_songs.len());
    let mut song_index = HashMap::with_capacity(valid_live_songs.len());

    for live in &valid_live_songs {
        let mid = live.music_id;
        let stage = stage_data.get(&mid);

        let member_count = stage
            .map(|s| s.member_count)
            .unwrap_or_else(|| (live.live_member_number.max(1)) as usize);
        let stage_env_id = stage.and_then(|s| s.stage_env_id);
        let cutt_name = stage.and_then(|s| s.cutt_name.clone());
        let has_livesettings = stage.is_some_and(|s| s.from_bundle);

        let mut chara_ids: Vec<i32> = master
            .live_perm_index
            .get(&mid)
            .cloned()
            .unwrap_or_default();
        if let Some(extra) = manifest_charas.get(&mid) {
            for &cid in extra {
                if !chara_ids.contains(&cid) {
                    chara_ids.push(cid);
                }
            }
        }

        if chara_ids.is_empty() {
            let mut universal_ids: Vec<i32> = master
                .chara_body_info
                .keys()
                .copied()
                .filter(|&cid| (1000..2000).contains(&cid))
                .collect();
            universal_ids.sort_unstable();
            chara_ids = universal_ids;
        }

        let permitted_chara_count = chara_ids.len();
        let ready_vocal_count = if readiness.is_ready {
            chara_ids
                .iter()
                .filter(|&&cid| {
                    readiness
                        .live_chara_ready
                        .get(&(mid, cid))
                        .copied()
                        .unwrap_or(false)
                })
                .count()
        } else {
            0
        };

        let oke_ready = if readiness.is_ready {
            readiness.live_ready.contains(&mid)
        } else {
            false
        };

        let idx = songs.len();
        song_index.insert(mid, idx);
        songs.push(LiveSongEntry {
            music_id: mid,
            title: live.title.clone(),
            member_count,
            default_main_dress: live.default_main_dress,
            stage_env_id,
            cutt_name,
            oke_ready,
            ready_vocal_count,
            permitted_chara_count,
            has_livesettings,
            song_color: song_accent_rgb(mid),
        });
    }

    LiveCatalog {
        region,
        generation,
        songs,
        song_index,
        stage_data,
        bundle_loaded,
        warnings,
    }
}
