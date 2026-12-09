//! Playback and audio synchronization coordination for Winning Live concerts.
//!
//! Provides functions to build multi-track live performer configurations from [`LiveLineup`],
//! launch multi-track audio playback through [`GameAudioState`], synchronize mixer controls
//! in real-time, and determine per-slot singing activity based on score part triggers.

use crate::gameaudio::master::MasterData;
use crate::gameaudio::mixer::{PerformerControlUpdate, SingingMode};
use crate::gameaudio::unity::LiveScore;
use crate::gameaudio::{GameAudioState, PerformerSlotConfig};
use crate::gamelive::lineup::{LiveLineup, LiveSlotConfig};

/// Converts a [`LiveLineup`] into a collection of [`PerformerSlotConfig`]
/// suitable for multi-track audio decoding and mixing in [`GameAudioState`].
pub fn build_performer_configs(
    lineup: &LiveLineup,
    master: &MasterData,
) -> Vec<PerformerSlotConfig> {
    let vocal_gain = if lineup.vocal_volume.is_finite() {
        lineup.vocal_volume.clamp(0.0, 1.0)
    } else {
        1.0
    };

    lineup
        .slots
        .iter()
        .map(|slot| {
            let name = master
                .chara_name(slot.chara_id)
                .map(String::from)
                .unwrap_or_else(|| format!("Chara #{}", slot.chara_id));

            let slot_vol = if slot.volume.is_finite() {
                slot.volume.clamp(0.0, 1.0)
            } else {
                1.0
            };

            PerformerSlotConfig {
                chara_id: slot.chara_id,
                name,
                mode: slot.mode,
                solo: slot.solo,
                volume: (slot_vol * vocal_gain).clamp(0.0, 1.0),
                main_vocal_enabled: slot.main_vocal_enabled,
            }
        })
        .collect()
}

/// Initiates multi-track playback for the current Winning Live song and lineup.
pub fn start_live_playback(gameaudio: &mut GameAudioState, lineup: &LiveLineup, title: &str) {
    let performers = build_performer_configs(lineup, &gameaudio.master);
    gameaudio.play_live_song(
        lineup.music_id,
        title.to_string(),
        lineup.sfx,
        performers,
        lineup.mute_oke,
        lineup.mute_vocals,
        true,
    );
}

/// Synchronizes real-time live mixer controls (modes, solo, volumes, mutes)
/// with the running audio engine without restarting playback.
pub fn sync_live_mixer(gameaudio: &GameAudioState, lineup: &LiveLineup) {
    let vocal_gain = if lineup.vocal_volume.is_finite() {
        lineup.vocal_volume.clamp(0.0, 1.0)
    } else {
        1.0
    };

    let controls: Vec<PerformerControlUpdate> = lineup
        .slots
        .iter()
        .map(|slot| {
            let slot_vol = if slot.volume.is_finite() {
                slot.volume.clamp(0.0, 1.0)
            } else {
                1.0
            };

            PerformerControlUpdate {
                slot: slot.slot_index,
                mode: slot.mode,
                solo: slot.solo,
                volume: (slot_vol * vocal_gain).clamp(0.0, 1.0),
                main_vocal_enabled: slot.main_vocal_enabled,
            }
        })
        .collect();

    gameaudio.update_live_mixer(lineup.mute_oke, lineup.mute_vocals, controls);
}

/// Determines whether a specific stage performer is actively singing at a given
/// playback position in milliseconds based on their singing mode, solo state, and score part triggers.
pub fn is_slot_active_singing(
    score: Option<&LiveScore>,
    slot: &LiveSlotConfig,
    pos_ms: u32,
    has_any_solo: bool,
) -> bool {
    if slot.mode == SingingMode::Mute {
        return false;
    }

    if has_any_solo && !slot.solo {
        return false;
    }

    match slot.mode {
        SingingMode::ForceMain | SingingMode::ForceExtra | SingingMode::ForceMerge => true,
        SingingMode::Mute => false,
        SingingMode::Auto => {
            if let Some(sc) = score {
                if let Some(trigger) = sc.part_at(pos_ms) {
                    if let Some(member) = trigger.members.get(slot.slot_index) {
                        return member.track > 0;
                    }
                }
                false
            } else {
                // If no score asset exists, default to active singing when not muted
                true
            }
        }
    }
}

/// Formats seconds into a standard `MM:SS` or `HH:MM:SS` time display string.
pub fn format_time_display(secs: f32) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "00:00".to_string();
    }
    let total_secs = secs as u64;
    let s = total_secs % 60;
    let m = (total_secs / 60) % 60;
    let h = total_secs / 3600;

    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}
