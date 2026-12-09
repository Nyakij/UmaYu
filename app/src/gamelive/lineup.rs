//! Performer lineup and costume customization state for Winning Live concerts.
//!
//! Manages per-slot character selection (restricted to `live_chara_candidates` for the
//! active song), costume selection (`dress_data` / `default_main_dress`), and center-out
//! to left-to-right stage position mapping.

use crate::gameaudio::mixer::SingingMode;
use crate::gameaudio::unity::center_out_to_stage_pos;
use crate::gameaudio::{GameAudioCatalog, LiveCharaCandidate};
use crate::gamelive::catalog::LiveSongEntry;

/// Returns the candidate Uma list for a Winning Live song.
///
/// Uses `catalog.live_chara_candidates(music_id)` first (`live_permission_data` + manifest AWB
/// discovery). When a song is a universal concert (such as `1001` "Umapyoi Legend" or `1006`
/// "Make Debut!") that has no rows in `live_permission_data`, falls back to all playable Umas
/// from `chara_data` sorted by `chara_id`.
pub fn stage_chara_candidates(
    catalog: &GameAudioCatalog,
    music_id: i32,
) -> Vec<LiveCharaCandidate> {
    let explicit = catalog.live_chara_candidates(music_id);
    if !explicit.is_empty() {
        return explicit;
    }

    let mut all_ids: Vec<i32> = catalog
        .master
        .chara_body_info
        .keys()
        .copied()
        .filter(|&cid| (1000..2000).contains(&cid))
        .collect();
    if all_ids.is_empty() {
        all_ids = catalog
            .master
            .chara_names
            .keys()
            .copied()
            .filter(|&cid| (1000..2000).contains(&cid))
            .collect();
    }
    all_ids.sort_unstable();

    all_ids
        .into_iter()
        .map(|cid| LiveCharaCandidate {
            chara_id: cid,
            voice_ready: catalog.is_live_chara_ready(music_id, cid),
        })
        .collect()
}

/// Configuration of a single stage performer slot in a Winning Live concert.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveSlotConfig {
    /// Center-out performer slot index (`0` = Center, `1` = Left of Center, `2` = Right of Center, ...).
    pub slot_index: usize,
    /// Left-to-right physical stage position index (`0..member_count`).
    pub stage_pos: usize,
    /// Assigned character ID (`chara_id`).
    pub chara_id: i32,
    /// Assigned body costume ID (`dress_data.id`).
    pub costume_id: i32,
    /// Assigned head/hair accessory variant ID (`head_sub_id`).
    pub head_costume_id: i32,
    /// True if this character's vocal AWB for the current song is downloaded on disk.
    pub voice_ready: bool,
    /// Vocal performance mode (Auto, ForceMain, ForceExtra, Merge, Mute).
    pub mode: SingingMode,
    /// Solo singer toggle (when active on any slot, only solo slots produce audio).
    pub solo: bool,
    /// Individual volume multiplier in range [0.0, 1.0].
    pub volume: f32,
    /// Enables/disables main vocal component.
    pub main_vocal_enabled: bool,
}

impl LiveSlotConfig {
    /// Returns a human-readable role label for the center-out slot index.
    pub fn role_label(&self) -> String {
        if self.slot_index == 0 {
            "Center".to_string()
        } else {
            format!("Pos #{}", self.slot_index + 1)
        }
    }
}

/// Complete performer lineup and stage display configuration for a selected Winning Live song.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveLineup {
    /// Song identifier (`music_id`).
    pub music_id: i32,
    /// Number of performer slots on stage.
    pub member_count: usize,
    /// Song's default main dress ID (`live_data.default_main_dress`).
    pub default_main_dress: i32,
    /// Toggle for showing the stage environment backdrop (`Show Stage`).
    pub show_stage: bool,
    /// Ordered slots in center-out order (`0..member_count`).
    pub slots: Vec<LiveSlotConfig>,
    /// Mute accompaniment track (vocals only).
    pub mute_oke: bool,
    /// Mute all vocal tracks (instrumental only).
    pub mute_vocals: bool,
    /// Live audio SFX track selection (1 = cheer/sfx, 2 = clean).
    pub sfx: u8,
    /// Master vocal volume gain multiplier in range [0.0, 1.0].
    pub vocal_volume: f32,
    /// Toggle synchronized karaoke lyrics panel.
    pub show_lyrics: bool,
    /// Anchor cache tracking active lyrics scroll state `(music_id, active_line_index)`.
    pub lyrics_anchor: Option<(i32, Option<usize>)>,
    /// Simple deterministic PRNG state for "Randomize Lineup".
    rng_seed: u64,
}

impl Default for LiveLineup {
    fn default() -> Self {
        Self {
            music_id: 0,
            member_count: 0,
            default_main_dress: 101,
            show_stage: true,
            slots: Vec::new(),
            mute_oke: false,
            mute_vocals: false,
            sfx: 1,
            vocal_volume: 1.0,
            show_lyrics: true,
            lyrics_anchor: None,
            rng_seed: 0x9E37_79B9_7F4A_7C15,
        }
    }
}

impl LiveLineup {
    /// Creates the default lineup for a `LiveSongEntry` using `catalog.live_chara_candidates(music_id)`.
    pub fn for_song(song: &LiveSongEntry, catalog: &GameAudioCatalog) -> Self {
        let mut lineup = Self {
            music_id: song.music_id,
            member_count: song.member_count.max(1),
            default_main_dress: if song.default_main_dress > 0 {
                song.default_main_dress
            } else {
                101
            },
            show_stage: true,
            slots: Vec::new(),
            mute_oke: false,
            mute_vocals: false,
            sfx: 1,
            vocal_volume: 1.0,
            show_lyrics: true,
            lyrics_anchor: None,
            rng_seed: (song.music_id as u64)
                .wrapping_mul(0x517C_C1B7_2722_0A95)
                .wrapping_add(0x9E37_79B9_7F4A_7C15),
        };
        lineup.reset_to_default(catalog);
        lineup
    }

    /// Resets all slots to the song's default permitted character order and default concert costume.
    /// Prefers characters whose vocal AWB is downloaded on disk when filling default slots,
    /// while preserving table order within ready/unready groups.
    pub fn reset_to_default(&mut self, catalog: &GameAudioCatalog) {
        let candidates = stage_chara_candidates(catalog, self.music_id);
        let total = self.member_count.max(1);
        let default_dress = self.resolve_default_costume_id(catalog, 0);

        // Prioritize candidates with downloaded vocals first if any exist, while keeping table order
        let mut ordered: Vec<LiveCharaCandidate> = candidates
            .iter()
            .copied()
            .filter(|c| c.voice_ready)
            .collect();
        for c in &candidates {
            if !c.voice_ready {
                ordered.push(*c);
            }
        }

        let mut slots = Vec::with_capacity(total);
        for slot_index in 0..total {
            let stage_pos = center_out_to_stage_pos(slot_index, total);
            let cand = ordered.get(slot_index).copied().or_else(|| {
                if !ordered.is_empty() {
                    Some(ordered[slot_index % ordered.len()])
                } else {
                    None
                }
            });

            let (chara_id, voice_ready) = match cand {
                Some(c) => (c.chara_id, c.voice_ready),
                None => (1001 + slot_index as i32, false),
            };

            let costume_id = self.resolve_default_costume_id(catalog, chara_id);
            let head_costume_id = catalog
                .master
                .dress_for_id(costume_id)
                .map(|d| d.head_sub_id)
                .unwrap_or(0);

            slots.push(LiveSlotConfig {
                slot_index,
                stage_pos,
                chara_id,
                costume_id: if costume_id > 0 {
                    costume_id
                } else {
                    default_dress
                },
                head_costume_id,
                voice_ready,
                mode: SingingMode::Auto,
                solo: false,
                volume: 1.0,
                main_vocal_enabled: true,
            });
        }

        self.slots = slots;
    }

    /// Resets all slots' costumes to the song's default main dress (`default_main_dress`).
    pub fn apply_default_costumes(&mut self, catalog: &GameAudioCatalog) {
        for slot in &mut self.slots {
            let dress_id = if catalog
                .master
                .dress_by_id
                .contains_key(&self.default_main_dress)
            {
                self.default_main_dress
            } else {
                catalog
                    .master
                    .costumes_for_chara(slot.chara_id, self.default_main_dress)
                    .first()
                    .map(|d| d.id)
                    .unwrap_or(self.default_main_dress)
            };
            slot.costume_id = dress_id;
            slot.head_costume_id = catalog
                .master
                .dress_for_id(dress_id)
                .map(|d| d.head_sub_id)
                .unwrap_or(0);
        }
    }

    /// Randomizes character assignments across all slots from `live_chara_candidates`,
    /// avoiding duplicates when enough candidates exist.
    pub fn randomize(&mut self, catalog: &GameAudioCatalog) {
        let mut pool = stage_chara_candidates(catalog, self.music_id);
        if pool.is_empty() {
            return;
        }

        // Advance seed using current system time + xorshift
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        self.rng_seed = self.rng_seed.wrapping_add(nanos ^ 0xA5A5_5A5A_F0F0_0F0F);

        let mut next_u64 = || -> u64 {
            let mut x = self.rng_seed;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.rng_seed = x;
            x
        };

        // Fisher-Yates shuffle on candidate pool
        for i in (1..pool.len()).rev() {
            let j = (next_u64() as usize) % (i + 1);
            pool.swap(i, j);
        }

        for (i, slot) in self.slots.iter_mut().enumerate() {
            let cand = pool[i % pool.len()];
            slot.chara_id = cand.chara_id;
            slot.voice_ready = cand.voice_ready;

            // Keep current costume if general/compatible, otherwise switch to default or signature costume
            let available = catalog
                .master
                .costumes_for_chara(slot.chara_id, self.default_main_dress);
            if !available.iter().any(|d| d.id == slot.costume_id) {
                if let Some(first) = available.first() {
                    slot.costume_id = first.id;
                    slot.head_costume_id = first.head_sub_id;
                }
            }
        }
    }

    /// Updates the character assigned to `slot_index` and validates their costume.
    pub fn set_slot_chara(&mut self, slot_index: usize, chara_id: i32, catalog: &GameAudioCatalog) {
        let voice_ready = catalog.is_live_chara_ready(self.music_id, chara_id);
        let available = catalog
            .master
            .costumes_for_chara(chara_id, self.default_main_dress);

        if let Some(slot) = self.slots.get_mut(slot_index) {
            slot.chara_id = chara_id;
            slot.voice_ready = voice_ready;
            if !available.iter().any(|d| d.id == slot.costume_id) {
                let default_id = self.default_main_dress;
                if let Some(d) = available
                    .iter()
                    .find(|d| d.id == default_id)
                    .or_else(|| available.first())
                {
                    slot.costume_id = d.id;
                    slot.head_costume_id = d.head_sub_id;
                }
            }
        }
    }

    /// Updates the costume assigned to `slot_index`.
    pub fn set_slot_costume(
        &mut self,
        slot_index: usize,
        costume_id: i32,
        catalog: &GameAudioCatalog,
    ) {
        let head_sub_id = catalog
            .master
            .dress_for_id(costume_id)
            .map(|d| d.head_sub_id)
            .unwrap_or(0);
        if let Some(slot) = self.slots.get_mut(slot_index) {
            slot.costume_id = costume_id;
            slot.head_costume_id = head_sub_id;
        }
    }

    /// Updates only the head/hairstyle variant of `slot_index` (keeps the current dress).
    pub fn set_slot_head_costume(&mut self, slot_index: usize, head_costume_id: i32) {
        if let Some(slot) = self.slots.get_mut(slot_index) {
            slot.head_costume_id = head_costume_id;
        }
    }

    /// Refreshes `voice_ready` flags across all slots after a disk readiness scan finishes.
    pub fn refresh_voice_readiness(&mut self, catalog: &GameAudioCatalog) {
        for slot in &mut self.slots {
            slot.voice_ready = catalog.is_live_chara_ready(self.music_id, slot.chara_id);
        }
    }

    /// Returns `true` if any slot currently has solo enabled.
    pub fn has_solo(&self) -> bool {
        self.slots.iter().any(|s| s.solo)
    }

    /// Toggles solo on a specific slot; when enabling, clears solo on all other slots.
    pub fn set_single_solo(&mut self, slot_index: usize) {
        let current = self.slots.get(slot_index).map(|s| s.solo).unwrap_or(false);
        for slot in &mut self.slots {
            slot.solo = false;
        }
        if !current {
            if let Some(s) = self.slots.get_mut(slot_index) {
                s.solo = true;
                if s.mode == SingingMode::Mute {
                    s.mode = SingingMode::ForceMain;
                }
            }
        }
    }

    /// Resets all slots to `SingingMode::Auto` and clears all solo flags.
    pub fn set_all_auto(&mut self) {
        for slot in &mut self.slots {
            slot.mode = SingingMode::Auto;
            slot.solo = false;
        }
    }

    /// Sets all slots to `SingingMode::Mute` and clears all solo flags.
    pub fn set_all_mute(&mut self) {
        for slot in &mut self.slots {
            slot.mode = SingingMode::Mute;
            slot.solo = false;
        }
    }

    /// Sets a single slot as exclusive main singer (`ForceMain`) and mutes all others.
    pub fn set_single_main(&mut self, slot_index: usize) {
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if i == slot_index {
                slot.mode = SingingMode::ForceMain;
                slot.solo = false;
            } else {
                slot.mode = SingingMode::Mute;
                slot.solo = false;
            }
        }
    }

    /// Returns the lineup as `set_lineup` slots for the Unity bridge: one
    /// `{pos, chara_id, dress_id, head_id}` object per performer, ordered by the game's
    /// center-out member index (`pos` = `slot_index`, the index Unity's stage slots use).
    pub fn unity_slots(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.slots
                .iter()
                .filter(|s| s.chara_id > 0)
                .map(|s| {
                    serde_json::json!({
                        "pos": s.slot_index as i32,
                        "chara_id": s.chara_id,
                        "dress_id": s.costume_id,
                        "head_id": s.head_costume_id,
                    })
                })
                .collect(),
        )
    }

    /// Returns the compact `--lineup` boot payload for the Unity window
    /// (`chara:dress:head,…` triplets in [`Self::unity_slots`] order), or `None` while the
    /// lineup has no members yet.
    pub fn unity_argv(&self) -> Option<String> {
        let triplets: Vec<String> = self
            .slots
            .iter()
            .filter(|s| s.chara_id > 0)
            .map(|s| format!("{}:{}:{}", s.chara_id, s.costume_id, s.head_costume_id))
            .collect();
        if triplets.is_empty() {
            None
        } else {
            Some(triplets.join(","))
        }
    }

    fn resolve_default_costume_id(&self, catalog: &GameAudioCatalog, chara_id: i32) -> i32 {
        if catalog
            .master
            .dress_by_id
            .contains_key(&self.default_main_dress)
        {
            return self.default_main_dress;
        }
        if chara_id > 0 {
            if let Some(first) = catalog
                .master
                .costumes_for_chara(chara_id, self.default_main_dress)
                .first()
            {
                return first.id;
            }
        }
        self.default_main_dress
    }
}
