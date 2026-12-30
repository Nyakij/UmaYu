//! Animated music player widget for the Music tab.
//!
//! Everything here is drawn with `egui::Painter` / `egui::Mesh` and coloured from
//! [`crate::theme::pal`], so the player follows the Dark/Light mode and all six Looks without
//! a hard-coded colour anywhere. The visual language comes from the reference player widget:
//! a spinning textured vinyl disc with rotational inertia, a 620 ms cubic burst spin on a track
//! switch, 760 ms crossfading cover layers, a click-to-zoom upright easing, a directional
//! sliding track title, a painter-drawn scrubber and vector transport icons (so nothing depends
//! on the Windows emoji font).
//!
//! Animation state lives in [`MusicPlayerAnimState`], owned by the Music tab, and every step is
//! frame-rate independent (`dt = ctx.input(|i| i.stable_dt)`), so a 30 Hz and a 144 Hz display
//! run the same timeline. Repaints are only requested while something is actually moving
//! ([`MusicPlayerAnimState::needs_animation_frame`]), so a paused, settled player costs nothing.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, FontId, Galley, Layout, Pos2, Rect,
    Response, RichText, Sense, Stroke, StrokeKind, TextureHandle, Vec2,
};

use crate::tab_music::{LoopMode, TrackDirection};
use crate::theme::{self, Palette};

/// The disc settles at this angular velocity while playing (0.4375°/frame at 60 fps).
const SPIN_MAX_DEG_PER_SEC: f32 = 26.25;
/// Below this velocity the disc is considered still and stops asking for repaints.
const SPIN_EPSILON_DEG_PER_SEC: f32 = 0.05;
/// Per-second retention of the disc's angular velocity while paused (`0.96` per 60 fps frame).
const SPIN_DECAY_PER_SEC: f32 = 0.96;
/// Duration of the burst spin that marks a track switch.
const BURST_DURATION_SECS: f32 = 0.620;
/// Duration of the cover crossfade between two tracks.
const CROSSFADE_SECS: f32 = 0.760;
/// Duration of the title slide/crossfade.
const TRACK_INFO_SECS: f32 = 0.420;
/// Horizontal travel of the sliding title, in points.
const TRACK_INFO_SLIDE: f32 = 14.0;
/// Number of segments in the textured cover disc.
const DISC_SEGMENTS: usize = 64;
/// Largest applied `dt`, so a stalled frame cannot teleport the animations.
const MAX_DT: f32 = 0.05;

/// Pointer movement required before a disc press becomes a vinyl scrub instead of a click.
const VINYL_SCRUB_DRAG_THRESHOLD_PX: f32 = 4.0;
/// Seconds of audio covered by one full 360° turn of the vinyl disc.
const VINYL_SECS_PER_REV: f32 = 12.0;
/// Maximum absolute signed scrub speed multiplier (`±4×`).
const VINYL_MAX_SCRUB_RATE: f32 = 4.0;
/// Spindle deadzone multiplier relative to the center hole radius.
const VINYL_DEADZONE_RATIO: f32 = 1.4;
/// Minimum spindle deadzone radius in logical points to prevent `±PI` flips near center.
const VINYL_DEADZONE_MIN_PX: f32 = 12.0;
/// Fade-out duration of the scrub rim glow and floating speed HUD after releasing the disc.
const VINYL_RELEASE_SETTLE_SECS: f32 = 0.25;
/// Tonearm rest angle (radians, egui screen coords) parked clear of the vinyl rim.
const TONEARM_PARKED_RAD: f32 = 1.44;
/// Tonearm angle resting on the outer vinyl groove (`0%`).
const TONEARM_OUTER_RAD: f32 = 1.76;
/// Tonearm angle resting on the inner run-out groove (`100%`).
const TONEARM_INNER_RAD: f32 = 2.13;

/// Stable viewport id hash of the detached floating mini-player window.
const DETACHED_VIEWPORT_ID: &str = "umayu_music_detached_viewport";
/// Logical inner width of the detached floating mini-player viewport.
const DETACHED_WIDTH: f32 = 420.0;
/// Logical inner height of the detached floating mini-player viewport.
const DETACHED_HEIGHT: f32 = 88.0;

/// Height of the sliding title block at full size.
const TITLE_H: f32 = 44.0;
/// The same block on a short window.
const TIGHT_TITLE_H: f32 = 36.0;
/// Gap between the disc and the title block.
const DISC_GAP: f32 = 8.0;
/// The same gap on a short window.
const TIGHT_DISC_GAP: f32 = 4.0;
/// Gap between the title block and the seek bar.
const GAP_TITLE_SCRUB: f32 = 6.0;
/// The same gap on a short window.
const TIGHT_GAP_TITLE_SCRUB: f32 = 4.0;
/// Gap between the scrubber and the transport row.
const GAP_SCRUB_CTRL: f32 = 4.0;
/// The same gap on a short window.
const TIGHT_GAP_SCRUB_CTRL: f32 = 3.0;
/// Gap between the transport row and the volume row.
const GAP_CTRL_VOL: f32 = 4.0;
/// The same gap on a short window.
const TIGHT_GAP_CTRL_VOL: f32 = 3.0;
/// Height of the interactive seek-bar tier that wraps the 4 pt track.
const SCRUB_BAR_H: f32 = 20.0;
/// Explicit gap between the seek bar and its time readout.
const SCRUB_LABEL_GAP: f32 = 2.0;
/// Height of the elapsed/total time readout row.
const SCRUB_TIME_H: f32 = 14.0;
/// Whole scrubber block: seek bar, gap, time row.
const SCRUB_H: f32 = SCRUB_BAR_H + SCRUB_LABEL_GAP + SCRUB_TIME_H;
/// Horizontal inset of the track inside the seek bar, so the thumb never clips at 0 % or 100 %.
const SCRUB_THUMB_PAD: f32 = 6.0;
/// Width of the four side buttons of the transport row.
const SIDE_BTN: f32 = 32.0;
/// Diameter of the play/pause disc in the middle of the transport row.
const PLAY_BTN: f32 = 44.0;
/// Gap between two transport buttons.
const BTN_GAP: f32 = 10.0;
/// Width the transport row wants before it has to scale itself down.
const TRANSPORT_W: f32 = 4.0 * SIDE_BTN + PLAY_BTN + 4.0 * BTN_GAP;
/// Height of the transport band: the play disc plus breathing room.
const CONTROLS_H: f32 = PLAY_BTN + 4.0;
/// Height of the mute / volume bar / percentage row.
const VOLUME_H: f32 = 22.0;
/// Width of the mute toggle at the left edge of the volume row.
const MUTE_W: f32 = 24.0;
/// Width of the right-aligned percentage readout.
const VOLUME_PCT_W: f32 = 38.0;
/// Largest gain the engine accepts; the volume bar maps `0.0..=VOLUME_MAX`.
const VOLUME_MAX: f32 = 3.0;
/// Gain the bar marks with a tick, so unity is visible against the boost range.
const VOLUME_UNITY: f32 = 1.0;

/// Vertical space the stack under the disc needs at full size. Every block is measured and
/// the gaps are the same explicit `add_space` calls the stack makes, so the budget cannot
/// drift from what is drawn.
const STACK_HEIGHT: f32 = 2.0 * PLAYER_MARGIN_Y
    + DISC_GAP
    + TITLE_H
    + GAP_TITLE_SCRUB
    + SCRUB_H
    + GAP_SCRUB_CTRL
    + CONTROLS_H
    + GAP_CTRL_VOL
    + VOLUME_H;
/// The same budget for the compact stack used on a short window.
const TIGHT_STACK_HEIGHT: f32 = 2.0 * PLAYER_MARGIN_Y
    + TIGHT_DISC_GAP
    + TIGHT_TITLE_H
    + TIGHT_GAP_TITLE_SCRUB
    + SCRUB_H
    + TIGHT_GAP_SCRUB_CTRL
    + CONTROLS_H
    + TIGHT_GAP_CTRL_VOL
    + VOLUME_H;
/// Inner vertical margin of the player card.
const PLAYER_MARGIN_Y: f32 = 12.0;
/// Safety gap so a rounding pixel never pushes the volume row out of the card.
const STACK_SAFETY: f32 = 4.0;
/// Smallest disc the deck will draw; below this the player is unusable anyway.
const MIN_DISC_PX: f32 = 72.0;
/// Largest disc the deck will draw, so a tall window does not turn into a giant cover.
const MAX_DISC_PX: f32 = 210.0;

/// Height of the stack under the disc for the current deck mode. The caller sizes the disc
/// from `column_height - stack_height(tight)`, so the transport and volume rows always fit.
pub fn stack_height(tight: bool) -> f32 {
    if tight {
        TIGHT_STACK_HEIGHT + STACK_SAFETY
    } else {
        STACK_HEIGHT + STACK_SAFETY
    }
}

/// Disc diameter that fits a deck column of `column_height` and `available_width`.
pub fn disc_size(column_height: f32, available_width: f32, tight: bool) -> f32 {
    (available_width - 24.0)
        .min(column_height - stack_height(tight))
        .clamp(MIN_DISC_PX, MAX_DISC_PX)
}

/// One cover/title layer that is fading in or out.
#[derive(Clone)]
struct LayerSnapshot {
    title: String,
    subtitle: String,
    direction: Option<TrackDirection>,
    /// `ctx.input(|i| i.time)` when the layer appeared (seconds).
    started_at: f64,
}

impl LayerSnapshot {
    /// Progress of this layer's own animation in `0.0..=1.0`.
    fn progress(&self, now: f64, duration: f64) -> f32 {
        if duration <= 0.0 {
            return 1.0;
        }
        (((now - self.started_at) / duration).clamp(0.0, 1.0)) as f32
    }
}

/// All smooth-animation state of one player surface.
pub struct MusicPlayerAnimState {
    /// Disc rotation in degrees, kept as an unbounded accumulator.
    rot_deg: f32,
    /// Angular velocity in degrees per second (signed so reverse scrub inertia coasts back).
    velocity: f32,
    /// Burst spin: total travel in degrees, elapsed time and whether it is running.
    burst_from: f32,
    burst_elapsed: f32,
    burst_active: bool,
    /// Zoom: `0.0` normal, `1.0` expanded; `zoom_target` is what it eases toward.
    zoom: f32,
    zoom_target: f32,
    is_zoomed: bool,
    /// Cover/title layers, oldest first; the last entry is the current track.
    layers: Vec<LayerSnapshot>,
    /// Identity of the track the layers were last synchronized with.
    last_track_key: Option<i32>,
    /// Latched scrub position while the user drags the seek bar or vinyl disc.
    ///
    /// The thumb and the elapsed readout follow it, so dragging backward never fights the
    /// mixer's own position report.
    scrub_secs: Option<f32>,
    /// Interactive vintage vinyl turntable scrubbing and tonearm state.
    vinyl: VinylScrubUiState,
}

/// Zero-allocation UI state for interactive circular vinyl scrubbing and the tonearm.
#[derive(Clone, Copy, Debug)]
struct VinylScrubUiState {
    active: bool,
    pressing: bool,
    prev_angle_rad: Option<f32>,
    drag_accum_px: f32,
    scrub_rate: f32,
    raw_target_secs: f32,
    last_scrub_secs: f32,
    tonearm_angle_rad: f32,
    tonearm_target_rad: f32,
    stylus_jitter: f32,
    release_spinup_t: f32,
    handled_click_release: bool,
}

impl Default for VinylScrubUiState {
    fn default() -> Self {
        Self::new()
    }
}

impl VinylScrubUiState {
    const fn new() -> Self {
        Self {
            active: false,
            pressing: false,
            prev_angle_rad: None,
            drag_accum_px: 0.0,
            scrub_rate: 0.0,
            raw_target_secs: 0.0,
            last_scrub_secs: 0.0,
            tonearm_angle_rad: TONEARM_PARKED_RAD,
            tonearm_target_rad: TONEARM_PARKED_RAD,
            stylus_jitter: 0.0,
            release_spinup_t: 0.0,
            handled_click_release: false,
        }
    }

    fn cancel(&mut self) {
        self.active = false;
        self.pressing = false;
        self.prev_angle_rad = None;
        self.drag_accum_px = 0.0;
        self.scrub_rate = 0.0;
        self.release_spinup_t = 0.0;
        self.handled_click_release = false;
    }
}

/// Normalizes an angular delta from `prev_rad` to `next_rad` into `(-PI, PI]`.
///
/// In egui screen coordinates (`+x` right, `+y` down), positive deltas are clockwise
/// (forward playback) and negative deltas are counter-clockwise (reverse playback).
fn wrapped_angle_delta(prev_rad: f32, next_rad: f32) -> f32 {
    if !prev_rad.is_finite() || !next_rad.is_finite() {
        return 0.0;
    }
    let mut delta = next_rad - prev_rad;
    while delta > std::f32::consts::PI {
        delta -= std::f32::consts::TAU;
    }
    while delta <= -std::f32::consts::PI {
        delta += std::f32::consts::TAU;
    }
    delta
}

/// Computes the pointer angle relative to `center`, returning `None` inside the spindle deadzone.
fn vinyl_pointer_angle(center: Pos2, pos: Pos2, deadzone_radius: f32) -> Option<f32> {
    let v = pos - center;
    let dist = v.length();
    if !dist.is_finite() || dist < deadzone_radius {
        return None;
    }
    Some(v.y.atan2(v.x))
}

/// Converts a clockwise/counter-clockwise angle delta (radians) into a scrub time offset (seconds).
fn vinyl_angle_delta_to_secs(delta_rad: f32) -> f32 {
    if !delta_rad.is_finite() {
        return 0.0;
    }
    (delta_rad / std::f32::consts::TAU) * VINYL_SECS_PER_REV
}

/// Target tonearm angle in radians for the current track state and normalized progress.
fn tonearm_target_angle(has_track: bool, zoomed: bool, progress_01: f32) -> f32 {
    if !has_track || zoomed {
        return TONEARM_PARKED_RAD;
    }
    let t = if progress_01.is_finite() {
        progress_01.clamp(0.0, 1.0)
    } else {
        0.0
    };
    TONEARM_OUTER_RAD + (TONEARM_INNER_RAD - TONEARM_OUTER_RAD) * t
}

impl Default for MusicPlayerAnimState {
    fn default() -> Self {
        Self::new()
    }
}

impl MusicPlayerAnimState {
    /// A settled player showing nothing.
    pub fn new() -> Self {
        Self {
            rot_deg: 0.0,
            velocity: 0.0,
            burst_from: 0.0,
            burst_elapsed: BURST_DURATION_SECS,
            burst_active: false,
            zoom: 0.0,
            zoom_target: 0.0,
            is_zoomed: false,
            layers: Vec::new(),
            last_track_key: None,
            scrub_secs: None,
            vinyl: VinylScrubUiState::new(),
        }
    }

    /// Tells the player which track is on screen and which way playback moved.
    ///
    /// Call once per frame with the track the mixer is playing; a change pushes a new layer,
    /// starts the crossfade and — when a direction is known — the burst spin.
    pub fn sync_track(
        &mut self,
        music_id: i32,
        title: &str,
        subtitle: &str,
        direction: Option<TrackDirection>,
        now: f64,
    ) {
        if self.last_track_key == Some(music_id) {
            // Keep the newest layer's labels in sync (retranslation, version suffix changes).
            if let Some(layer) = self.layers.last_mut() {
                if layer.title != title {
                    layer.title = title.to_string();
                }
                if layer.subtitle != subtitle {
                    layer.subtitle = subtitle.to_string();
                }
            }
            return;
        }

        let first = self.last_track_key.is_none();
        self.last_track_key = Some(music_id);
        // A new track invalidates any scrub latch or active vinyl drag from the previous one.
        self.scrub_secs = None;
        self.vinyl.cancel();
        self.layers.push(LayerSnapshot {
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            direction: if first { None } else { direction },
            started_at: now,
        });
        if first {
            // Nothing to crossfade from: the first layer appears settled.
            if let Some(layer) = self.layers.last_mut() {
                layer.started_at = now - CROSSFADE_SECS as f64;
            }
        } else {
            // Keep the entering layer plus the one it replaces; anything older is long gone.
            if self.layers.len() > 2 {
                let drop = self.layers.len() - 2;
                self.layers.drain(0..drop);
            }
            if let Some(dir) = direction {
                self.burst_from = if dir == TrackDirection::Prev {
                    360.0
                } else {
                    -360.0
                };
                self.burst_elapsed = 0.0;
                self.burst_active = true;
            }
        }
    }

    /// Drops the track identity (stop / disable) so the next play animates from scratch.
    pub fn reset_track(&mut self) {
        self.layers.clear();
        self.last_track_key = None;
        self.burst_active = false;
        self.scrub_secs = None;
        self.vinyl.cancel();
        self.vinyl.tonearm_target_rad = TONEARM_PARKED_RAD;
    }

    /// Advances the disc, the burst, the zoom, and the tonearm by `dt` seconds.
    fn advance(&mut self, dt: f32, is_playing: bool) {
        let frames = dt * 60.0;
        let zooming = self.zoom_target > 0.5;

        if self.vinyl.active {
            // While scrubbing, rotation is driven 1:1 by the pointer angle.
            self.vinyl.stylus_jitter += dt * (12.0 + self.vinyl.scrub_rate.abs() * 24.0);
        } else if zooming {
            // An expanded disc stops spinning and eases to the nearest upright turn, so the
            // artwork ends up readable instead of drifting under the cursor.
            let target = (self.rot_deg / 360.0).round() * 360.0;
            let k = 1.0 - 0.92f32.powf(frames.max(f32::EPSILON));
            let next = self.rot_deg + (target - self.rot_deg) * k;
            self.rot_deg = if (target - next).abs() < 0.1 {
                target
            } else {
                next
            };
        } else if is_playing {
            let k = 1.0 - 0.8f32.powf(frames.max(f32::EPSILON));
            self.velocity += (SPIN_MAX_DEG_PER_SEC - self.velocity) * k;
            self.rot_deg += self.velocity * dt;
        } else {
            self.velocity *= SPIN_DECAY_PER_SEC.powf(frames);
            if self.velocity.abs() < SPIN_EPSILON_DEG_PER_SEC {
                self.velocity = 0.0;
            } else {
                // Coast gently down after releasing a paused vinyl scrub.
                self.rot_deg += self.velocity * dt;
            }
        }

        if !self.vinyl.active && self.vinyl.release_spinup_t > 0.0 {
            self.vinyl.release_spinup_t =
                (self.vinyl.release_spinup_t - dt / VINYL_RELEASE_SETTLE_SECS).max(0.0);
            let damp = 1.0 - (dt * 10.0).min(1.0);
            self.vinyl.scrub_rate *= damp;
            if self.vinyl.release_spinup_t <= 0.0 {
                self.vinyl.scrub_rate = 0.0;
            }
        }

        let arm_k = 1.0 - 0.84f32.powf(frames.max(f32::EPSILON));
        self.vinyl.tonearm_angle_rad +=
            (self.vinyl.tonearm_target_rad - self.vinyl.tonearm_angle_rad) * arm_k;
        if (self.vinyl.tonearm_target_rad - self.vinyl.tonearm_angle_rad).abs() < 0.0015 {
            self.vinyl.tonearm_angle_rad = self.vinyl.tonearm_target_rad;
        }

        if self.burst_active {
            self.burst_elapsed += dt;
            if self.burst_elapsed >= BURST_DURATION_SECS {
                self.burst_active = false;
            }
        }

        let zoom_k = 1.0 - 0.92f32.powf(frames.max(f32::EPSILON));
        self.zoom += (self.zoom_target - self.zoom) * zoom_k;
        if (self.zoom_target - self.zoom).abs() < 0.001 {
            self.zoom = self.zoom_target;
        }
    }

    /// Extra rotation from the burst spin, in degrees (0 when inactive).
    fn burst_deg(&self) -> f32 {
        if !self.burst_active {
            return 0.0;
        }
        let p = (self.burst_elapsed / BURST_DURATION_SECS).clamp(0.0, 1.0);
        // Cubic ease-out: the spin arrives fast and settles.
        self.burst_from * (1.0 - (1.0 - (1.0 - p).powi(3)))
    }

    /// Whether the player still has something to animate this frame.
    pub fn needs_animation_frame(&self, is_playing: bool, now: f64) -> bool {
        is_playing
            || self.velocity.abs() > SPIN_EPSILON_DEG_PER_SEC
            || self.burst_active
            || self.vinyl.active
            || self.vinyl.release_spinup_t > 0.0
            || (self.vinyl.tonearm_target_rad - self.vinyl.tonearm_angle_rad).abs() > 0.0015
            || (self.zoom_target - self.zoom).abs() > 0.001
            || self
                .layers
                .iter()
                .any(|l| l.progress(now, CROSSFADE_SECS as f64) < 1.0)
    }

    /// Whether the artwork is currently expanded.
    pub fn is_zoomed(&self) -> bool {
        self.is_zoomed
    }

    /// Expands or collapses the artwork.
    fn set_zoomed(&mut self, zoomed: bool) {
        self.is_zoomed = zoomed;
        self.zoom_target = if zoomed { 1.0 } else { 0.0 };
    }

    /// Toggles the expanded (upright, enlarged) cover state, as a click on the disc does.
    pub fn toggle_zoom(&mut self) {
        self.set_zoomed(!self.is_zoomed);
    }
}

/// One thing the user asked the player to do while it was drawn.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PlayerAction {
    TogglePlay,
    Next,
    Prev,
    ToggleShuffle,
    CycleLoop,
    Seek(f32),
    VinylScrubStart { position_secs: f32 },
    VinylScrubUpdate { target_secs: f32, velocity: f32 },
    VinylScrubEnd { position_secs: f32 },
    SetVolume(f32),
    ToggleMute,
    Stop,
    OpenMusicTab,
    ToggleDetach,
    ToggleCollapse,
}

/// Everything the player needs to draw one frame.
pub struct PlayerInput<'a> {
    /// Track identity, used to detect a switch.
    pub music_id: i32,
    pub title: &'a str,
    pub subtitle: &'a str,
    /// Cover texture of the current track, when the jacket is on disk.
    pub cover: Option<&'a TextureHandle>,
    pub is_playing: bool,
    pub position_secs: f32,
    pub duration_secs: f32,
    pub shuffled: bool,
    pub loop_mode: LoopMode,
    pub volume: f32,
    pub muted: bool,
    /// Which way playback last moved, when the caller knows.
    pub direction: Option<TrackDirection>,
    /// Diameter the disc may grow to, in points.
    pub max_disc: f32,
    /// Set by the caller when the column is short (small window): the fixed blocks under the
    /// disc (matrix, title, scrubber, transport, volume) shrink so the controls stay on screen.
    pub tight: bool,
    /// Whether the docked bar is folded into its compact pill.
    pub collapsed: bool,
}

/// Eased cubic-out ramp used by every slide/animation of the player.
fn cubic_out(p: f32) -> f32 {
    1.0 - (1.0 - p.clamp(0.0, 1.0)).powi(3)
}

/// `m:ss` clock text.
fn fmt_clock(secs: f32) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".to_string();
    }
    let total = secs as u32;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Multiplies a colour's alpha, keeping its premultiplied form valid.
fn with_alpha(color: Color32, alpha: f32) -> Color32 {
    let a = (color.a() as f32 * alpha.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

/// Draws the hero player card and returns everything the user clicked.
///
/// `state` carries the animation, `input` one frame of playback facts, and the return value is
/// the list of actions to apply — the widget never touches the mixer itself.
pub fn hero_player(
    ui: &mut egui::Ui,
    state: &mut MusicPlayerAnimState,
    input: &PlayerInput<'_>,
) -> Vec<PlayerAction> {
    let mut actions = Vec::new();
    let p = theme::pal(ui);
    let now = ui.input(|i| i.time);
    let dt = ui.input(|i| i.stable_dt).clamp(0.0, MAX_DT);

    state.sync_track(
        input.music_id,
        input.title,
        input.subtitle,
        input.direction,
        now,
    );
    state.advance(dt, input.is_playing);

    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(egui::Margin::symmetric(14, PLAYER_MARGIN_Y as i8))
        .show(ui, |ui| {
            // The card always spans the whole deck column, so every row centres on one axis.
            ui.set_width(ui.available_width());
            ui.vertical(|ui| {
                // Explicit gaps only: egui's default item spacing is switched off so the stack
                // height budget matches what this function really lays out.
                ui.spacing_mut().item_spacing.y = 0.0;

                // While the artwork is expanded, a click on the card background restores the
                // normal size, like the reference widget. The sensor is registered before the
                // controls, so it sits underneath them and can never steal their clicks; it is
                // also only registered while zoomed, so normal playback has no extra sensor.
                let body = ui.available_rect_before_wrap();
                let bg = if state.is_zoomed() {
                    Some(ui.interact(body, ui.scope_id().with("player_bg"), Sense::click()))
                } else {
                    None
                };

                if disc(ui, state, input, p, now, dt, &mut actions) {
                    state.set_zoomed(!state.is_zoomed());
                }

                ui.add_space(if input.tight {
                    TIGHT_DISC_GAP
                } else {
                    DISC_GAP
                });
                track_info(
                    ui,
                    state,
                    p,
                    now,
                    if input.tight { TIGHT_TITLE_H } else { TITLE_H },
                );
                ui.add_space(if input.tight {
                    TIGHT_GAP_TITLE_SCRUB
                } else {
                    GAP_TITLE_SCRUB
                });
                if let Some(seek) = scrubber(ui, state, input, p) {
                    actions.push(PlayerAction::Seek(seek));
                }
                ui.add_space(if input.tight {
                    TIGHT_GAP_SCRUB_CTRL
                } else {
                    GAP_SCRUB_CTRL
                });
                controls(ui, input, p, &mut actions);
                ui.add_space(if input.tight {
                    TIGHT_GAP_CTRL_VOL
                } else {
                    GAP_CTRL_VOL
                });
                volume_row(ui, input, p, &mut actions);

                if bg.is_some_and(|r| r.clicked()) {
                    state.set_zoomed(false);
                }
            });
        });

    // Repaint only while something is actually moving.
    if state.needs_animation_frame(input.is_playing, now) {
        ui.ctx().request_repaint();
    }
    actions
}

/// Draws the interactive vintage vinyl disc + tonearm; returns true on plain click-to-zoom.
fn disc(
    ui: &mut egui::Ui,
    state: &mut MusicPlayerAnimState,
    input: &PlayerInput<'_>,
    p: Palette,
    now: f64,
    dt: f32,
    actions: &mut Vec<PlayerAction>,
) -> bool {
    let available = ui.available_width();
    let base = input.max_disc.min(available - 8.0).max(64.0);
    // The expanded disc grows by a little over a quarter, clamped so it never reaches past the
    // card's left/right borders on a narrow deck.
    let zoomed = (base * 1.28).min(available - 4.0).max(base);
    let size = base + (zoomed - base) * state.zoom;
    // A full-width slot keeps the disc on the card's centre axis wherever it is drawn from; the
    // square itself is what the pointer interacts with.
    let (slot_rect, _) = ui.allocate_exact_size(Vec2::new(available, size), Sense::hover());
    let rect = Rect::from_center_size(slot_rect.center(), Vec2::splat(size));

    let duration = input.duration_secs.max(0.0);
    let has_track = input.music_id != 0 && duration > 0.0;
    let center = rect.center();
    let radius = size * 0.5 - 2.0;
    let hole = (radius * 0.11).max(5.0);
    let deadzone = (hole * VINYL_DEADZONE_RATIO).max(VINYL_DEADZONE_MIN_PX);

    let response = ui.interact(rect, ui.scope_id().with("hero_disc"), Sense::click_and_drag());
    let pointer_down = ui.input(|i| i.pointer.primary_down());

    // Handle press, circular CW/CCW drag scrubbing, brake, release inertia, and click-to-zoom.
    let mut toggle_zoom = false;
    let was_active = state.vinyl.active;
    if has_track {
        if response.drag_started() {
            state.vinyl.pressing = true;
            state.vinyl.drag_accum_px = 0.0;
            state.vinyl.handled_click_release = false;
            state.vinyl.raw_target_secs = state.scrub_secs.unwrap_or(input.position_secs);
            state.vinyl.prev_angle_rad = response
                .interact_pointer_pos()
                .and_then(|pos| vinyl_pointer_angle(center, pos, deadzone));
        }

        if response.dragged() {
            let move_len = ui.input(|i| i.pointer.delta().length());
            state.vinyl.drag_accum_px += move_len;

            if !state.vinyl.active && state.vinyl.drag_accum_px >= VINYL_SCRUB_DRAG_THRESHOLD_PX {
                let start_pos = state
                    .scrub_secs
                    .unwrap_or(input.position_secs)
                    .clamp(0.0, duration);
                state.vinyl.active = true;
                state.vinyl.raw_target_secs = start_pos;
                state.vinyl.last_scrub_secs = start_pos;
                state.vinyl.scrub_rate = 0.0;
                state.vinyl.release_spinup_t = 0.0;
                state.scrub_secs = Some(start_pos);
                state.burst_active = false;
                if state.is_zoomed() {
                    state.set_zoomed(false);
                }
                actions.push(PlayerAction::VinylScrubStart {
                    position_secs: start_pos,
                });
            }

            if state.vinyl.active {
                let mut inst_rate = 0.0f32;
                if let Some(pos) = response.interact_pointer_pos() {
                    if let Some(next_angle) = vinyl_pointer_angle(center, pos, deadzone) {
                        if let Some(prev_angle) = state.vinyl.prev_angle_rad {
                            let delta_rad = wrapped_angle_delta(prev_angle, next_angle);
                            let delta_secs = vinyl_angle_delta_to_secs(delta_rad);
                            let unclamped = state.vinyl.raw_target_secs + delta_secs;
                            let clamped = unclamped.clamp(0.0, duration);
                            let applied_delta_secs = clamped - state.vinyl.raw_target_secs;
                            state.vinyl.raw_target_secs = clamped;
                            state.scrub_secs = Some(clamped);
                            // Rotate platter 1:1 with finger around the spindle.
                            state.rot_deg += delta_rad.to_degrees();
                            if dt > 1e-4 {
                                inst_rate = (applied_delta_secs / dt)
                                    .clamp(-VINYL_MAX_SCRUB_RATE, VINYL_MAX_SCRUB_RATE);
                            }
                        }
                        state.vinyl.prev_angle_rad = Some(next_angle);
                    } else {
                        // Inside spindle deadzone: hold cleanly without ±PI flips.
                        state.vinyl.prev_angle_rad = None;
                    }
                }
                let rate_k = 1.0 - (-dt / 0.035).exp();
                state.vinyl.scrub_rate += (inst_rate - state.vinyl.scrub_rate) * rate_k;
                if state.vinyl.scrub_rate.abs() < 0.03 && inst_rate == 0.0 {
                    state.vinyl.scrub_rate = 0.0;
                }
                state.vinyl.last_scrub_secs = state.vinyl.raw_target_secs;
                actions.push(PlayerAction::VinylScrubUpdate {
                    target_secs: state.vinyl.raw_target_secs,
                    velocity: state.vinyl.scrub_rate,
                });
            }
        }

        if response.drag_stopped() || (state.vinyl.active && !pointer_down) {
            if state.vinyl.active {
                let end_pos = state
                    .scrub_secs
                    .take()
                    .unwrap_or(state.vinyl.raw_target_secs)
                    .clamp(0.0, duration);
                state.vinyl.active = false;
                state.vinyl.pressing = false;
                state.vinyl.prev_angle_rad = None;
                state.vinyl.release_spinup_t = 1.0;
                state.vinyl.last_scrub_secs = end_pos;
                state.velocity =
                    (state.vinyl.scrub_rate * SPIN_MAX_DEG_PER_SEC * 1.4).clamp(-260.0, 260.0);
                actions.push(PlayerAction::VinylScrubEnd {
                    position_secs: end_pos,
                });
                state.vinyl.handled_click_release = true;
            } else if state.vinyl.pressing && state.vinyl.drag_accum_px < VINYL_SCRUB_DRAG_THRESHOLD_PX
            {
                toggle_zoom = true;
                state.vinyl.pressing = false;
                state.vinyl.handled_click_release = true;
            } else {
                state.vinyl.pressing = false;
            }
        }
    } else if was_active {
        state.vinyl.cancel();
    }

    if response.clicked() && !was_active && !state.vinyl.handled_click_release {
        toggle_zoom = true;
    }
    if !response.dragged() && !pointer_down {
        state.vinyl.handled_click_release = false;
    }

    let cursor = if state.vinyl.active {
        CursorIcon::Grabbing
    } else if has_track {
        CursorIcon::Grab
    } else {
        CursorIcon::PointingHand
    };
    let is_hovered = response.hovered();
    let response = response.on_hover_cursor(cursor);
    if has_track && !state.vinyl.active {
        response.on_hover_text(t!(
            "Click to zoom artwork · Hold & drag clockwise/counter-clockwise to scrub vinyl"
        ));
    }

    // Keep tonearm target synchronized with current or scrubbed playback progress.
    let displayed_secs = state.scrub_secs.unwrap_or(input.position_secs);
    let progress = if duration > 0.0 {
        (displayed_secs / duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    state.vinyl.tonearm_target_rad = tonearm_target_angle(has_track, state.is_zoomed(), progress);

    let clip = slot_rect.union(rect).expand(8.0);
    let painter = ui.painter().with_clip_rect(clip);

    // Outer rim shadow, then the platter rim and disc body.
    painter.circle_filled(
        center + Vec2::new(0.0, 1.5),
        radius + 2.0,
        with_alpha(Color32::BLACK, 0.24),
    );
    painter.circle_filled(center, radius, p.raised);

    let rotation = state.rot_deg + state.burst_deg();

    // Cover layers: the leaving art shrinks and fades out behind the entering one.
    let mut drew_texture = false;
    for (idx, layer) in state.layers.iter().enumerate() {
        let is_newest = idx + 1 == state.layers.len();
        if !is_newest && layer.progress(now, CROSSFADE_SECS as f64) >= 1.0 {
            continue;
        }
        let alpha = if is_newest {
            if layer.direction.is_some() {
                cubic_out(layer.progress(now, CROSSFADE_SECS as f64))
            } else {
                1.0
            }
        } else {
            1.0 - layer.progress(now, CROSSFADE_SECS as f64)
        };
        let scale = if is_newest {
            let t = layer.progress(now, CROSSFADE_SECS as f64);
            1.0 + 0.08 * (1.0 - cubic_out(t))
        } else {
            let t = layer.progress(now, CROSSFADE_SECS as f64);
            1.0 - 0.1 * cubic_out(t)
        };
        if alpha <= 0.01 {
            continue;
        }

        // Only the current track's artwork is available as a texture; the outgoing layer fades
        // out its own (possibly stale) copy by scaling an untextured disc in its colour.
        let cover = if is_newest { input.cover } else { None };
        match cover {
            Some(tex) => {
                let tint = Color32::from_white_alpha((alpha * 255.0).round() as u8);
                paint_cover_disc(&painter, center, radius * scale, rotation, tex, tint);
                drew_texture = true;
            }
            None => {
                if is_newest {
                    paint_vinyl_fallback(
                        &painter,
                        center,
                        radius * scale,
                        p,
                        alpha,
                        input.cover.is_some(),
                    );
                } else {
                    painter.circle_filled(
                        center,
                        radius * scale,
                        with_alpha(p.border, alpha * 0.8),
                    );
                }
            }
        }
    }

    if state.layers.is_empty() {
        paint_vinyl_fallback(&painter, center, radius, p, 1.0, false);
    }

    // Vintage vinyl grooves and rotating specular sheen keep cover art crisp while reading as LP.
    let fx_alpha = if state.vinyl.active {
        1.0
    } else if is_hovered || state.hovered_or_fading() {
        0.72
    } else {
        0.42
    };
    paint_vinyl_grooves_and_sheen(&painter, center, radius, rotation, p, drew_texture, fx_alpha);

    // Outer platter rim stroke & spindle assembly.
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(
            if state.vinyl.active { 1.6 } else { 1.0 },
            if state.vinyl.active {
                with_alpha(p.accent, 0.9)
            } else {
                with_alpha(p.border, 1.0)
            },
        ),
    );
    painter.circle_filled(center, hole * 1.45, with_alpha(p.surface, 0.65));
    painter.circle_filled(center, hole, p.surface);
    painter.circle_stroke(center, hole, Stroke::new(1.0, p.border));
    painter.circle_filled(center, (hole * 0.34).max(1.5), p.weak);

    // Live scrub directional rim arc.
    let hud_alpha = if state.vinyl.active {
        1.0
    } else {
        state.vinyl.release_spinup_t
    };
    if hud_alpha > 0.02 {
        paint_scrub_rim_arc(
            &painter,
            center,
            radius + 3.5,
            state.vinyl.scrub_rate,
            state.vinyl.prev_angle_rad,
            p,
            hud_alpha,
        );
    }

    // Articulated vintage tonearm and stylus tracking the groove radius.
    paint_tonearm(
        &painter,
        slot_rect,
        center,
        radius,
        state.vinyl.tonearm_angle_rad,
        state.vinyl.active,
        state.vinyl.scrub_rate,
        state.vinyl.stylus_jitter,
        p,
    );

    // Compact live speed & timestamp HUD pill while scrubbing or fading after release.
    if hud_alpha > 0.02 {
        paint_scrub_hud_pill(
            &painter,
            Pos2::new(center.x, center.y + radius - 14.0),
            state.vinyl.scrub_rate,
            state.vinyl.last_scrub_secs,
            p,
            hud_alpha,
        );
    }

    toggle_zoom
}

impl MusicPlayerAnimState {
    fn hovered_or_fading(&self) -> bool {
        self.vinyl.release_spinup_t > 0.01
    }
}

/// Delicate concentric LP groove lines and a rotating specular light sheen across the disc.
fn paint_vinyl_grooves_and_sheen(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    rotation_deg: f32,
    p: Palette,
    drew_texture: bool,
    intensity: f32,
) {
    let groove_base = if drew_texture {
        Color32::from_black_alpha((32.0 * intensity).round() as u8)
    } else {
        with_alpha(p.border, 0.35 * intensity)
    };
    for frac in [0.36f32, 0.48, 0.60, 0.72, 0.84, 0.94] {
        painter.circle_stroke(center, radius * frac, Stroke::new(0.65, groove_base));
    }

    // Dual opposing specular wedges rotating with the record to convey classic LP sheen.
    let sheen_alpha = if drew_texture {
        (22.0 * intensity).round() as u8
    } else {
        (16.0 * intensity).round() as u8
    };
    let sheen_color = Color32::from_white_alpha(sheen_alpha);
    let rot = rotation_deg.to_radians();
    let half_span = 0.24f32;
    for offset in [0.0f32, std::f32::consts::PI] {
        let mut pts = Vec::with_capacity(9);
        pts.push(center);
        for i in 0..=7 {
            let t = -half_span + (2.0 * half_span) * (i as f32 / 7.0);
            let a = rot + offset + t;
            pts.push(center + Vec2::new(a.cos(), a.sin()) * radius * 0.97);
        }
        painter.add(egui::Shape::convex_polygon(pts, sheen_color, Stroke::NONE));
    }
}

/// Directional glowing arc around the outer rim showing CW forward / CCW reverse scrubbing.
fn paint_scrub_rim_arc(
    painter: &egui::Painter,
    center: Pos2,
    arc_radius: f32,
    scrub_rate: f32,
    pointer_angle: Option<f32>,
    p: Palette,
    alpha: f32,
) {
    painter.circle_stroke(
        center,
        arc_radius,
        Stroke::new(1.2, with_alpha(p.border, 0.38 * alpha)),
    );
    let norm = (scrub_rate.abs() / VINYL_MAX_SCRUB_RATE).clamp(0.08, 1.0);
    let span = 0.35 + norm * 1.45;
    let sign = if scrub_rate >= 0.0 { 1.0 } else { -1.0 };
    let head = pointer_angle.unwrap_or(-std::f32::consts::FRAC_PI_2);
    let steps = 20usize;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = head - sign * span * (1.0 - t);
        pts.push(center + Vec2::new(a.cos(), a.sin()) * arc_radius);
    }
    let arc_color = if scrub_rate < -0.05 { p.warn } else { p.accent };
    painter.add(egui::Shape::line(
        pts,
        Stroke::new(2.8, with_alpha(arc_color, 0.9 * alpha)),
    ));
    let tip = center + Vec2::new(head.cos(), head.sin()) * arc_radius;
    painter.circle_filled(tip, 3.6, with_alpha(p.accent_strong, alpha));
}

/// Articulated vintage tonearm, counterweight hub, angled headshell and speed-reactive stylus.
#[allow(clippy::too_many_arguments)]
fn paint_tonearm(
    painter: &egui::Painter,
    slot_rect: Rect,
    center: Pos2,
    radius: f32,
    angle_rad: f32,
    scrubbing: bool,
    scrub_rate: f32,
    jitter_phase: f32,
    p: Palette,
) {
    let hub_r = (radius * 0.105).clamp(5.5, 11.0);
    let pivot_x = (center.x + radius * 0.92).min(slot_rect.right() - hub_r - 2.0);
    let pivot_y = (center.y - radius * 0.82).max(slot_rect.top() + hub_r + 1.0);
    let pivot = Pos2::new(pivot_x, pivot_y);
    let arm_len = radius * 1.36;

    let dir = Vec2::new(angle_rad.cos(), angle_rad.sin());
    let perp = Vec2::new(-dir.y, dir.x);
    let speed_norm = (scrub_rate.abs() / VINYL_MAX_SCRUB_RATE).clamp(0.0, 1.0);
    let jitter_px = if scrubbing {
        jitter_phase.sin() * (0.2 + 0.9 * speed_norm)
    } else {
        0.0
    };

    let tail = pivot - dir * (hub_r * 1.9);
    let elbow = pivot + dir * (arm_len * 0.84) + perp * (jitter_px * 0.45);
    let tip_dir = (angle_rad + 0.22).cos();
    let tip_sin = (angle_rad + 0.22).sin();
    let tip = elbow + Vec2::new(tip_dir, tip_sin) * (arm_len * 0.18) + perp * jitter_px;

    // Soft cast shadow beneath the arm.
    let shadow_off = Vec2::new(1.2, 2.0);
    painter.line_segment(
        [tail + shadow_off, elbow + shadow_off],
        Stroke::new(3.2, with_alpha(Color32::BLACK, 0.26)),
    );
    painter.line_segment(
        [elbow + shadow_off, tip + shadow_off],
        Stroke::new(2.8, with_alpha(Color32::BLACK, 0.26)),
    );

    // Metallic arm tube & counterweight.
    let arm_color = with_alpha(p.text, 0.84);
    let arm_hi = with_alpha(Color32::WHITE, 0.28);
    painter.line_segment([tail, elbow], Stroke::new(2.6, arm_color));
    painter.line_segment([tail, elbow], Stroke::new(0.8, arm_hi));
    painter.circle_filled(tail, hub_r * 0.62, p.border);
    painter.circle_stroke(tail, hub_r * 0.62, Stroke::new(0.9, p.weak));

    // Angled headshell block and cartridge stylus.
    painter.line_segment([elbow, tip], Stroke::new(4.2, p.raised));
    painter.line_segment([elbow, tip], Stroke::new(2.2, arm_color));
    let glow_color = if scrub_rate < -0.05 { p.warn } else { p.accent };
    if scrubbing {
        painter.circle_filled(
            tip,
            (4.8 + 3.2 * speed_norm).min(9.0),
            with_alpha(glow_color, 0.34),
        );
    }
    painter.circle_filled(
        tip,
        if scrubbing { 2.6 } else { 2.0 },
        if scrubbing { p.accent_strong } else { p.weak },
    );

    // Gimbal pivot base.
    painter.circle_filled(pivot, hub_r, p.surface);
    painter.circle_stroke(pivot, hub_r, Stroke::new(1.3, p.border));
    painter.circle_filled(pivot, hub_r * 0.48, p.weak);
}

/// Compact floating pill showing scrub direction, signed speed multiplier, and live timestamp.
fn paint_scrub_hud_pill(
    painter: &egui::Painter,
    center: Pos2,
    scrub_rate: f32,
    secs: f32,
    p: Palette,
    alpha: f32,
) {
    let (glyph, accent) = if scrub_rate > 0.05 {
        ("⏩", p.accent_strong)
    } else if scrub_rate < -0.05 {
        ("⏪", p.warn)
    } else {
        ("⏸", p.text)
    };
    let sign = if scrub_rate > 0.05 { "+" } else { "" };
    let shown_rate = if scrub_rate.abs() <= 0.05 {
        0.0
    } else {
        scrub_rate
    };
    let label = format!("{glyph} {sign}{shown_rate:.1}× · {}", fmt_clock(secs));
    let galley = painter.layout_no_wrap(
        label,
        FontId::monospace(10.5),
        with_alpha(accent, alpha),
    );
    let pad = Vec2::new(8.0, 3.0);
    let pill_rect = Rect::from_center_size(center, galley.size() + pad * 2.0);
    painter.rect_filled(
        pill_rect,
        CornerRadius::same(10),
        with_alpha(p.surface, 0.92 * alpha),
    );
    painter.rect_stroke(
        pill_rect,
        CornerRadius::same(10),
        Stroke::new(1.0, with_alpha(p.accent, 0.72 * alpha)),
        StrokeKind::Inside,
    );
    painter.galley(
        pill_rect.center() - galley.size() * 0.5,
        galley,
        with_alpha(accent, alpha),
    );
}

/// Paints a circular textured disc with the artwork rotated by `rotation_deg`.
fn paint_cover_disc(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    rotation_deg: f32,
    tex: &TextureHandle,
    tint: Color32,
) {
    let mut mesh = egui::Mesh::with_texture(tex.id());
    let base = mesh.vertices.len() as u32;
    mesh.vertices.push(egui::epaint::Vertex {
        pos: center,
        uv: egui::Pos2::new(0.5, 0.5),
        color: tint,
    });

    let rot = rotation_deg.to_radians();
    for i in 0..DISC_SEGMENTS {
        let a = std::f32::consts::TAU * i as f32 / DISC_SEGMENTS as f32;
        mesh.vertices.push(egui::epaint::Vertex {
            pos: center + Vec2::new(a.cos(), a.sin()) * radius,
            // Rotating the UV instead of the geometry keeps the circle crisp at any DPI.
            uv: egui::Pos2::new(0.5 + 0.5 * (a - rot).cos(), 0.5 + 0.5 * (a - rot).sin()),
            color: tint,
        });
    }
    for i in 0..DISC_SEGMENTS {
        let a = base + 1 + i as u32;
        let b = base + 1 + ((i + 1) % DISC_SEGMENTS) as u32;
        mesh.add_triangle(base, a, b);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Themed vinyl disc shown when a song has no jacket art on disk.
fn paint_vinyl_fallback(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    p: Palette,
    alpha: f32,
    had_cover: bool,
) {
    let _ = had_cover;
    painter.circle_filled(center, radius, with_alpha(p.input, alpha));
    // Concentric grooves, evenly spaced in radius, thinning toward the label.
    let grooves = 7;
    for i in 1..=grooves {
        let r = radius * (i as f32 / (grooves as f32 + 1.0));
        painter.circle_stroke(
            center,
            r,
            Stroke::new(1.0, with_alpha(p.border, alpha * 0.7)),
        );
    }
    painter.text(
        center,
        Align2::CENTER_CENTER,
        "♫",
        FontId::proportional((radius * 0.42).max(12.0)),
        with_alpha(p.weak, alpha),
    );
}

/// Paints one row of `galley` centred on `x`, clipped to `max_width` with an ellipsis and
/// drawn at `top`. Returns whether the text had to be elided.
fn paint_centered_line(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    center_x: f32,
    top: f32,
    max_width: f32,
) -> bool {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping {
        max_width,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley: Arc<Galley> = painter.layout_job(job);
    let elided = galley.elided;
    painter.galley(
        Pos2::new(center_x - galley.size().x * 0.5, top),
        galley,
        color,
    );
    elided
}

/// Sliding title/subtitle block, centred on the card's axis and elided at the card border.
fn track_info(ui: &mut egui::Ui, state: &MusicPlayerAnimState, p: Palette, now: f64, height: f32) {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let painter = ui.painter().with_clip_rect(rect);
    let title_font = FontId::proportional(15.5);
    let sub_font = FontId::proportional(11.5);
    // Keep a hair of the track block free on both sides so a long title never touches the card
    // border, and keep the subtitle on its own line under the title.
    let text_width = (rect.width() - 8.0).max(24.0);
    let title_top = rect.top() + (height * 0.24 - 9.0).max(0.0);
    let sub_top = title_top + 20.0;

    if state.layers.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            t!("Nothing playing"),
            sub_font,
            p.weak,
        );
        return;
    }

    let mut hover_text: Option<String> = None;
    for (idx, layer) in state.layers.iter().enumerate() {
        let is_newest = idx + 1 == state.layers.len();
        let progress = layer.progress(now, TRACK_INFO_SECS as f64);
        let dir_sign = match layer.direction {
            Some(TrackDirection::Next) => 1.0,
            Some(TrackDirection::Prev) => -1.0,
            None => 0.0,
        };
        let eased = cubic_out(progress);
        let (alpha, dx) = if is_newest {
            (eased, TRACK_INFO_SLIDE * dir_sign * (1.0 - eased))
        } else {
            (1.0 - progress, -TRACK_INFO_SLIDE * dir_sign * (1.0 - eased))
        };
        if alpha <= 0.02 {
            continue;
        }

        let title_elided = paint_centered_line(
            &painter,
            &layer.title,
            title_font.clone(),
            with_alpha(p.text, alpha),
            rect.center().x + dx,
            title_top,
            text_width,
        );
        if title_elided && is_newest {
            hover_text = Some(layer.title.clone());
        }
        if !layer.subtitle.is_empty() {
            paint_centered_line(
                &painter,
                &layer.subtitle,
                sub_font.clone(),
                with_alpha(p.weak, alpha),
                rect.center().x + dx * 1.2,
                sub_top,
                text_width,
            );
        }
    }

    if let Some(full) = hover_text {
        response.on_hover_text(full);
    }
}

/// Painter-drawn progress bar with click/drag seeking and a tabular time readout underneath.
///
/// Two tiers: the interactive seek bar (`SCRUB_BAR_H`) and a dedicated `m:ss` row
/// (`SCRUB_TIME_H`) with the elapsed time on the left and the duration on the right, so the
/// readout can never collide with the track at any DPI or UI scale.
///
/// Dragging latches the target in `state.scrub_secs` and commits exactly one seek when the
/// pointer is released, so scrubbing backward never floods the mixer with `Seek` commands and
/// the thumb cannot snap back to the old position mid-drag. A plain click commits one seek
/// straight away.
fn scrubber(
    ui: &mut egui::Ui,
    state: &mut MusicPlayerAnimState,
    input: &PlayerInput<'_>,
    p: Palette,
) -> Option<f32> {
    let duration = input.duration_secs.max(0.0);
    let width = ui.available_width();
    let (bar_rect, response) =
        ui.allocate_exact_size(Vec2::new(width, SCRUB_BAR_H), Sense::click_and_drag());

    // The track stops `SCRUB_THUMB_PAD` short of both ends, so the thumb stays fully inside the
    // bar at 0 % and at 100 %.
    let track_area = bar_rect.shrink2(Vec2::new(SCRUB_THUMB_PAD, 0.0));
    let track_h = 4.0;
    let track_rect =
        Rect::from_center_size(track_area.center(), Vec2::new(track_area.width(), track_h));
    let painter = ui.painter();
    painter.rect_filled(track_rect, CornerRadius::same(2), p.raised);

    // What the pointer is over right now, in seconds; `None` when the pointer is elsewhere.
    let pointer_secs = |response: &Response| {
        (duration > 0.0)
            .then(|| {
                response.interact_pointer_pos().map(|pos| {
                    let k =
                        ((pos.x - track_rect.left()) / track_rect.width().max(1.0)).clamp(0.0, 1.0);
                    k * duration
                })
            })
            .flatten()
    };

    let mut commit = None;
    if let Some(target) = pointer_secs(&response) {
        if response.drag_started() || response.dragged() {
            state.scrub_secs = Some(target);
        } else if response.drag_stopped() {
            commit = Some(state.scrub_secs.unwrap_or(target));
            state.scrub_secs = None;
        } else if response.clicked() {
            commit = Some(target);
            state.scrub_secs = None;
        }
    } else if response.drag_stopped() {
        // The pointer left the bar mid-drag: commit whatever was latched.
        if let Some(secs) = state.scrub_secs.take() {
            commit = Some(secs);
        }
    }

    // While dragging, the thumb and the clock follow the latch; the mixer's own report is
    // ignored until the seek lands (the engine publishes the target immediately anyway).
    let displayed = state.scrub_secs.unwrap_or(input.position_secs);
    let frac = if duration > 0.0 {
        (displayed / duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dragging = state.scrub_secs.is_some();
    let fill = Rect::from_min_size(
        track_rect.min,
        Vec2::new(track_rect.width() * frac, track_h),
    );
    painter.rect_filled(fill, CornerRadius::same(2), p.accent);

    let thumb_x = track_rect.left() + track_rect.width() * frac;
    let active = response.hovered() || dragging;
    painter.circle_filled(
        Pos2::new(thumb_x, track_rect.center().y),
        if active { 5.5 } else { 4.0 },
        p.accent_strong,
    );

    // Tier 2: elapsed on the left, total on the right, both anchored to the track's edges so
    // they line up with the fill instead of floating at the card border. The elapsed clock is
    // accented while the user is scrubbing, so the pending target is obvious.
    let time_top = bar_rect.bottom() + SCRUB_LABEL_GAP;
    let time_font = FontId::monospace(11.0);
    painter.text(
        Pos2::new(track_rect.left(), time_top),
        Align2::LEFT_TOP,
        fmt_clock(displayed),
        time_font.clone(),
        if dragging { p.accent_strong } else { p.weak },
    );
    painter.text(
        Pos2::new(track_rect.right(), time_top),
        Align2::RIGHT_TOP,
        fmt_clock(duration),
        time_font,
        p.weak,
    );
    // The readout row is painted outside the allocated bar height, so claim its space back.
    ui.allocate_exact_size(
        Vec2::new(width, SCRUB_LABEL_GAP + SCRUB_TIME_H),
        Sense::hover(),
    );

    // Hover preview: show where a click would land without touching the latch.
    if !dragging && response.hovered() {
        if let Some(secs) = pointer_secs(&response) {
            response
                .clone()
                .on_hover_text(format!("⏱ {}", fmt_clock(secs)));
        }
        let _ = response.clone().on_hover_cursor(CursorIcon::PointingHand);
    } else if let Some(secs) = state.scrub_secs {
        response
            .clone()
            .on_hover_text(format!("⏱ {}", fmt_clock(secs)));
    }

    commit
}

/// Shuffle / previous / play-pause / next / loop row.
///
/// Every button is placed from exact geometry inside one full-width band, so the play disc sits
/// dead-centre on the card axis with two side buttons symmetrically on each side.
fn controls(
    ui: &mut egui::Ui,
    input: &PlayerInput<'_>,
    p: Palette,
    actions: &mut Vec<PlayerAction>,
) {
    let width = ui.available_width();
    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(width, CONTROLS_H), Sense::hover());

    // Shrink the whole row uniformly once the deck gets narrower than the ideal row.
    let scale = if width >= TRANSPORT_W {
        1.0
    } else {
        (width / TRANSPORT_W).clamp(0.6, 1.0)
    };
    let side = SIDE_BTN * scale;
    let play = PLAY_BTN * scale;
    let gap = BTN_GAP * scale;
    let total_w = 4.0 * side + play + 4.0 * gap;
    let x0 = row_rect.center().x - total_w * 0.5;
    let cy = row_rect.center().y;

    let slot = |offset: f32, size: f32| {
        Rect::from_min_size(Pos2::new(x0 + offset, cy - size * 0.5), Vec2::splat(size))
    };

    let mut x = 0.0;
    let shuffle_rect = slot(x, side);
    let shuffle = transport_button(ui, shuffle_rect, IconKind::Shuffle, input.shuffled, p);
    if shuffle.on_hover_text(t!("Shuffle")).clicked() {
        actions.push(PlayerAction::ToggleShuffle);
    }
    x += side + gap;

    let prev_rect = slot(x, side);
    let prev = transport_button(ui, prev_rect, IconKind::Prev, false, p);
    if prev.on_hover_text(t!("Previous")).clicked() {
        actions.push(PlayerAction::Prev);
    }
    x += side + gap;

    // The play/pause button is the focal point: an accent disc with its own hover glow.
    let play_rect = slot(x, play);
    let play_resp = ui
        .interact(play_rect, ui.scope_id().with("hero_play"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let hovered = play_resp.hovered();
    let radius = play * 0.5 + if hovered { 1.0 } else { 0.0 };
    let painter = ui.painter();
    if hovered {
        painter.circle_filled(play_rect.center(), radius + 3.0, with_alpha(p.accent, 0.18));
    }
    painter.circle_filled(play_rect.center(), radius, p.accent);
    paint_icon(
        painter,
        play_rect.center(),
        play * 0.32,
        if input.is_playing {
            IconKind::Pause
        } else {
            IconKind::Play
        },
        p.on_accent,
    );
    if play_resp.on_hover_text(t!("Play / Pause")).clicked() {
        actions.push(PlayerAction::TogglePlay);
    }
    x += play + gap;

    let next_rect = slot(x, side);
    let next = transport_button(ui, next_rect, IconKind::Next, false, p);
    if next.on_hover_text(t!("Next")).clicked() {
        actions.push(PlayerAction::Next);
    }
    x += side + gap;

    let loop_rect = slot(x, side);
    let loop_active = input.loop_mode != LoopMode::Off;
    let loop_resp = transport_button(ui, loop_rect, IconKind::Repeat, loop_active, p);
    if input.loop_mode == LoopMode::One {
        // A crisp "1" badge marks the single-track mode, exactly like the reference widget.
        let badge = loop_rect.right_top() + Vec2::new(-3.0, 1.0);
        ui.painter().circle_filled(badge, 6.0, p.accent);
        ui.painter().text(
            badge,
            Align2::CENTER_CENTER,
            "1",
            FontId::proportional(8.5),
            p.on_accent,
        );
    }
    if loop_resp
        .on_hover_text(t!("Loop: Off / All / One"))
        .clicked()
    {
        actions.push(PlayerAction::CycleLoop);
    }
}

/// A square vector-icon button drawn inside the caller-provided rect.
fn transport_button(
    ui: &mut egui::Ui,
    rect: Rect,
    icon: IconKind,
    active: bool,
    p: Palette,
) -> Response {
    let response = ui
        .interact(rect, ui.scope_id().with(icon.id_salt()), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let hovered = response.hovered();
    let painter = ui.painter();
    let radius = CornerRadius::same(7);
    if active {
        painter.rect_filled(rect, radius, with_alpha(p.accent, 0.20));
    } else if hovered {
        painter.rect_filled(rect, radius, with_alpha(p.hover, 0.55));
    }
    let color = if active {
        p.accent_strong
    } else if hovered {
        p.text
    } else {
        p.weak
    };
    paint_icon(painter, rect.center(), rect.width() * 0.34, icon, color);
    response
}

/// Mute toggle, full-width volume bar and percentage readout.
///
/// The bar takes every point between the mute button and the fixed-width percentage, so there is
/// no dead gap and no `egui::Slider` width mismatch.
fn volume_row(
    ui: &mut egui::Ui,
    input: &PlayerInput<'_>,
    p: Palette,
    actions: &mut Vec<PlayerAction>,
) {
    let width = ui.available_width();
    let (row_rect, _) = ui.allocate_exact_size(Vec2::new(width, VOLUME_H), Sense::hover());

    // Left: the mute toggle.
    let mute_rect = Rect::from_min_size(row_rect.min, Vec2::new(MUTE_W, VOLUME_H));
    let mute = ui
        .interact(mute_rect, ui.scope_id().with("hero_mute"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    paint_speaker(
        ui.painter(),
        mute_rect.center(),
        if input.muted {
            IconKind::Mute
        } else {
            IconKind::Volume
        },
        if input.muted { p.warn } else { p.weak },
    );
    if mute.on_hover_text(t!("Mute / unmute music")).clicked() {
        actions.push(PlayerAction::ToggleMute);
    }

    // Right: the percentage, always anchored at the card's right edge.
    let pct_rect = Rect::from_min_size(
        Pos2::new(row_rect.right() - VOLUME_PCT_W, row_rect.top()),
        Vec2::new(VOLUME_PCT_W, VOLUME_H),
    );
    let pct = (input.volume * 100.0).round() as u32;
    ui.painter().text(
        pct_rect.right_center(),
        Align2::RIGHT_CENTER,
        format!("{pct}%"),
        FontId::monospace(11.0),
        p.weak,
    );

    // Centre: a painter-drawn volume bar spanning the whole remaining width.
    let gap = 2.0;
    let bar_rect = Rect::from_min_max(
        Pos2::new(mute_rect.right() + gap, row_rect.top()),
        Pos2::new(pct_rect.left() - gap, row_rect.bottom()),
    );
    if bar_rect.width() < 12.0 {
        return;
    }
    let vol_resp = ui
        .interact(
            bar_rect,
            ui.scope_id().with("hero_volume"),
            Sense::click_and_drag(),
        )
        .on_hover_cursor(CursorIcon::PointingHand);
    let vol_frac = (input.volume / VOLUME_MAX).clamp(0.0, 1.0);
    let track_area = bar_rect.shrink2(Vec2::new(SCRUB_THUMB_PAD, 0.0));
    let track = Rect::from_center_size(track_area.center(), Vec2::new(track_area.width(), 4.0));
    let painter = ui.painter();
    painter.rect_filled(track, CornerRadius::same(2), p.raised);
    painter.rect_filled(
        Rect::from_min_size(track.min, Vec2::new(track.width() * vol_frac, 4.0)),
        CornerRadius::same(2),
        if input.muted { p.weak } else { p.accent },
    );
    // A faint tick at unity gain, so 100 % is visible inside the 0..300 % range.
    let unity_x = track.left() + track.width() * (VOLUME_UNITY / VOLUME_MAX);
    painter.line_segment(
        [
            Pos2::new(unity_x, track.center().y - 5.0),
            Pos2::new(unity_x, track.center().y + 5.0),
        ],
        Stroke::new(1.0, with_alpha(p.border, 0.9)),
    );
    painter.circle_filled(
        Pos2::new(track.left() + track.width() * vol_frac, track.center().y),
        if vol_resp.hovered() || vol_resp.dragged() {
            5.5
        } else {
            4.0
        },
        p.accent_strong,
    );

    if let Some(pos) = vol_resp.interact_pointer_pos() {
        if vol_resp.clicked() || vol_resp.dragged() {
            let k = ((pos.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
            actions.push(PlayerAction::SetVolume(k * VOLUME_MAX));
        }
    }
    vol_resp.on_hover_text(format!("{pct}%"));
}

/// The vector icons the transport row needs.
#[derive(Clone, Copy, PartialEq)]
enum IconKind {
    Play,
    Pause,
    Prev,
    Next,
    Shuffle,
    Repeat,
    Volume,
    Mute,
}

impl IconKind {
    /// Stable id salt for the interaction rect of this icon.
    fn id_salt(self) -> &'static str {
        match self {
            IconKind::Play => "icon_play",
            IconKind::Pause => "icon_pause",
            IconKind::Prev => "icon_prev",
            IconKind::Next => "icon_next",
            IconKind::Shuffle => "icon_shuffle",
            IconKind::Repeat => "icon_repeat",
            IconKind::Volume => "icon_volume",
            IconKind::Mute => "icon_mute",
        }
    }
}

/// Paints the speaker glyph of the mute toggle, with its sound waves or its mute cross.
fn paint_speaker(painter: &egui::Painter, center: Pos2, icon: IconKind, color: Color32) {
    let s = 5.0;
    // The cone: a small square body with a triangle opening to the right.
    painter.rect_filled(
        Rect::from_min_max(
            Pos2::new(center.x - s, center.y - s * 0.45),
            Pos2::new(center.x - s * 0.35, center.y + s * 0.45),
        ),
        CornerRadius::same(1),
        color,
    );
    painter.add(egui::Shape::convex_polygon(
        vec![
            Pos2::new(center.x - s * 0.4, center.y - s * 0.35),
            Pos2::new(center.x + s * 0.2, center.y - s),
            Pos2::new(center.x + s * 0.2, center.y + s),
            Pos2::new(center.x - s * 0.4, center.y + s * 0.35),
        ],
        color,
        Stroke::NONE,
    ));
    let stroke = Stroke::new(1.3, color);
    match icon {
        IconKind::Mute => {
            // A crisp cross where the waves would be.
            let x0 = center.x + s * 0.55;
            let x1 = center.x + s * 1.35;
            painter.line_segment(
                [Pos2::new(x0, center.y - 2.5), Pos2::new(x1, center.y + 2.5)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(x0, center.y + 2.5), Pos2::new(x1, center.y - 2.5)],
                stroke,
            );
        }
        _ => {
            // Two arcs stand in for the sound waves.
            for (i, r) in [s * 0.75, s * 1.25].into_iter().enumerate() {
                let start = -0.7 - i as f32 * 0.05;
                let end = 0.7 + i as f32 * 0.05;
                let mut pts = Vec::new();
                for step in 0..=10 {
                    let t = start + (end - start) * step as f32 / 10.0;
                    pts.push(Pos2::new(
                        center.x + s * 0.35 + r * t.cos(),
                        center.y + r * t.sin(),
                    ));
                }
                painter.add(egui::Shape::line(pts, stroke));
            }
        }
    }
}

/// Paints one transport glyph centred on `center`, roughly `r` points across.
fn paint_icon(painter: &egui::Painter, center: Pos2, r: f32, icon: IconKind, color: Color32) {
    match icon {
        IconKind::Play => {
            let pts = vec![
                Pos2::new(center.x - r * 0.55, center.y - r),
                Pos2::new(center.x + r * 0.75, center.y),
                Pos2::new(center.x - r * 0.55, center.y + r),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        IconKind::Pause => {
            let bar_w = r * 0.42;
            for sign in [-1.0f32, 1.0] {
                let cx = center.x + sign * r * 0.42;
                painter.rect_filled(
                    Rect::from_center_size(Pos2::new(cx, center.y), Vec2::new(bar_w, r * 1.9)),
                    CornerRadius::same(1),
                    color,
                );
            }
        }
        IconKind::Prev | IconKind::Next => {
            let dir = if icon == IconKind::Prev { -1.0 } else { 1.0 };
            let pts = vec![
                Pos2::new(center.x - dir * r * 0.75, center.y - r),
                Pos2::new(center.x + dir * r * 0.55, center.y),
                Pos2::new(center.x - dir * r * 0.75, center.y + r),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
            // The small end bar that turns a triangle into "previous/next track".
            painter.rect_filled(
                Rect::from_center_size(
                    Pos2::new(center.x + dir * r * 0.85, center.y),
                    Vec2::new(r * 0.3, r * 1.9),
                ),
                CornerRadius::same(1),
                color,
            );
        }
        IconKind::Shuffle => {
            let stroke = Stroke::new(1.6, color);
            let x0 = center.x - r;
            let x1 = center.x + r;
            let y_top = center.y - r * 0.55;
            let y_bot = center.y + r * 0.55;
            painter.line_segment([Pos2::new(x0, y_top), Pos2::new(x1, y_bot)], stroke);
            painter.line_segment([Pos2::new(x0, y_bot), Pos2::new(x1, y_top)], stroke);
            arrow_head(
                painter,
                Pos2::new(x1, y_bot),
                Vec2::new(1.0, 0.0),
                r * 0.45,
                color,
            );
            arrow_head(
                painter,
                Pos2::new(x1, y_top),
                Vec2::new(1.0, 0.0),
                r * 0.45,
                color,
            );
        }
        IconKind::Repeat => {
            let stroke = Stroke::new(1.6, color);
            let rect = Rect::from_center_size(center, Vec2::new(r * 2.2, r * 1.5));
            painter.rect_stroke(rect, CornerRadius::same(3), stroke, StrokeKind::Inside);
            arrow_head(
                painter,
                Pos2::new(rect.left() + r * 0.35, rect.top()),
                Vec2::new(-1.0, 0.0),
                r * 0.4,
                color,
            );
        }
        IconKind::Volume | IconKind::Mute => paint_speaker(painter, center, icon, color),
    }
}

/// A small filled triangle pointing along `dir`, used for the vector arrow heads.
fn arrow_head(painter: &egui::Painter, tip: Pos2, dir: Vec2, size: f32, color: Color32) {
    let perp = Vec2::new(-dir.y, dir.x);
    let pts = vec![
        tip,
        tip - dir * size + perp * size * 0.55,
        tip - dir * size - perp * size * 0.55,
    ];
    painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// Paints the small spinning cover disc shared by the compact players and returns its click.
fn mini_disc(
    ui: &mut egui::Ui,
    state: &MusicPlayerAnimState,
    input: &PlayerInput<'_>,
    p: Palette,
    size: f32,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let center = rect.center();
    let radius = (size * 0.5 - 1.0).max(6.0);
    match input.cover {
        Some(tex) => paint_cover_disc(
            ui.painter(),
            center,
            radius,
            state.rot_deg + state.burst_deg(),
            tex,
            Color32::WHITE,
        ),
        None => paint_vinyl_fallback(ui.painter(), center, radius, p, 1.0, false),
    }
    ui.painter().circle_filled(center, 3.0, p.surface);
    ui.painter()
        .circle_stroke(center, radius, Stroke::new(1.0, p.border));
    response.on_hover_cursor(CursorIcon::PointingHand)
}

/// The compact seek bar shared by the docked bar and the floating player.
fn mini_scrubber(
    ui: &mut egui::Ui,
    state: &mut MusicPlayerAnimState,
    input: &PlayerInput<'_>,
    p: Palette,
    width: f32,
    actions: &mut Vec<PlayerAction>,
) {
    let duration = input.duration_secs.max(0.0);
    let (bar_rect, resp) = ui.allocate_exact_size(Vec2::new(width, 8.0), Sense::click_and_drag());
    let painter = ui.painter();
    let track = Rect::from_center_size(bar_rect.center(), Vec2::new(bar_rect.width(), 3.0));
    painter.rect_filled(track, CornerRadius::same(2), p.raised);

    // Same latch as the hero scrubber: the mini bar follows the drag and commits one seek on
    // release, so a backward drag never snaps back.
    let pointer_secs = (duration > 0.0)
        .then(|| {
            resp.interact_pointer_pos().map(|pos| {
                let k = ((pos.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
                k * duration
            })
        })
        .flatten();
    if let Some(target) = pointer_secs {
        if resp.drag_started() || resp.dragged() {
            state.scrub_secs = Some(target);
        } else if resp.drag_stopped() {
            actions.push(PlayerAction::Seek(
                state.scrub_secs.take().unwrap_or(target),
            ));
        } else if resp.clicked() {
            state.scrub_secs = None;
            actions.push(PlayerAction::Seek(target));
        }
    } else if resp.drag_stopped() {
        if let Some(secs) = state.scrub_secs.take() {
            actions.push(PlayerAction::Seek(secs));
        }
    }
    if resp.hovered() {
        let _ = resp.clone().on_hover_cursor(CursorIcon::PointingHand);
    }

    let displayed = state.scrub_secs.unwrap_or(input.position_secs);
    let frac = if duration > 0.0 {
        (displayed / duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ui.painter().rect_filled(
        Rect::from_min_size(track.min, Vec2::new(track.width() * frac, 3.0)),
        CornerRadius::same(2),
        p.accent,
    );
}

/// A small frameless glyph button used by the compact players.
fn glyph_button(ui: &mut egui::Ui, glyph: &str, p: Palette) -> Response {
    ui.add(
        egui::Button::new(RichText::new(glyph).size(12.0).color(p.weak))
            .frame(false)
            .min_size(Vec2::splat(22.0)),
    )
}

/// The accent-filled play/pause disc used by the compact players.
fn mini_play_button(ui: &mut egui::Ui, input: &PlayerInput<'_>, p: Palette, size: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    let resp = resp
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_text(t!("Play / Pause"));
    ui.painter()
        .circle_filled(rect.center(), size * 0.46, p.accent);
    paint_icon(
        ui.painter(),
        rect.center(),
        size * 0.3,
        if input.is_playing {
            IconKind::Pause
        } else {
            IconKind::Play
        },
        p.on_accent,
    );
    resp
}

/// The persistent compact player rendered in `App::frame()` above the status bar.
///
/// It carries the same vector controls and a mini spinning artwork, sized to one thin row when
/// expanded and to a compact pill when collapsed. The widget never touches the mixer itself.
pub fn docked_player(
    ui: &mut egui::Ui,
    state: &mut MusicPlayerAnimState,
    input: &PlayerInput<'_>,
) -> Vec<PlayerAction> {
    let mut actions = Vec::new();
    let p = theme::pal(ui);
    let now = ui.input(|i| i.time);
    let dt = ui.input(|i| i.stable_dt).clamp(0.0, MAX_DT);

    state.sync_track(
        input.music_id,
        input.title,
        input.subtitle,
        input.direction,
        now,
    );
    state.advance(dt, input.is_playing);

    if input.collapsed {
        docked_collapsed(ui, state, input, p, &mut actions);
    } else {
        docked_expanded(ui, state, input, p, &mut actions);
    }

    if input.is_playing {
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    } else if state.needs_animation_frame(input.is_playing, now) {
        ui.ctx().request_repaint();
    }
    actions
}

/// Full-height docked row: artwork, title, seek bar, transport, volume and window controls.
fn docked_expanded(
    ui: &mut egui::Ui,
    state: &mut MusicPlayerAnimState,
    input: &PlayerInput<'_>,
    p: Palette,
    actions: &mut Vec<PlayerAction>,
) {
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(34.0);

                let disc = mini_disc(ui, state, input, p, 32.0);
                if disc.on_hover_text(t!("Open Jukebox")).clicked() {
                    actions.push(PlayerAction::OpenMusicTab);
                }

                ui.add_space(6.0);
                let title = if input.title.is_empty() {
                    t!("Nothing playing")
                } else {
                    input.title
                };
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let title_resp = ui
                        .add(
                            egui::Label::new(RichText::new(title).size(12.5).color(p.text))
                                .sense(Sense::click()),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(t!("Open Jukebox"));
                    if title_resp.clicked() {
                        actions.push(PlayerAction::OpenMusicTab);
                    }
                    mini_scrubber(ui, state, input, p, 150.0, actions);
                });

                ui.add_space(8.0);
                let displayed = state.scrub_secs.unwrap_or(input.position_secs);
                ui.label(
                    RichText::new(format!(
                        "{} / {}",
                        fmt_clock(displayed),
                        fmt_clock(input.duration_secs)
                    ))
                    .size(11.0)
                    .color(p.weak),
                );

                ui.add_space(6.0);
                let (prev_rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                if transport_button(ui, prev_rect, IconKind::Prev, false, p)
                    .on_hover_text(t!("Previous"))
                    .clicked()
                {
                    actions.push(PlayerAction::Prev);
                }
                if mini_play_button(ui, input, p, 30.0).clicked() {
                    actions.push(PlayerAction::TogglePlay);
                }
                let (next_rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                if transport_button(ui, next_rect, IconKind::Next, false, p)
                    .on_hover_text(t!("Next"))
                    .clicked()
                {
                    actions.push(PlayerAction::Next);
                }
                let (shuffle_rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                if transport_button(ui, shuffle_rect, IconKind::Shuffle, input.shuffled, p)
                    .on_hover_text(t!("Shuffle"))
                    .clicked()
                {
                    actions.push(PlayerAction::ToggleShuffle);
                }
                let (loop_rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                if transport_button(
                    ui,
                    loop_rect,
                    IconKind::Repeat,
                    input.loop_mode != LoopMode::Off,
                    p,
                )
                .on_hover_text(t!("Loop: Off / All / One"))
                .clicked()
                {
                    actions.push(PlayerAction::CycleLoop);
                }

                ui.add_space(6.0);
                let (mute_rect, mute) =
                    ui.allocate_exact_size(Vec2::new(MUTE_W, VOLUME_H), Sense::click());
                paint_speaker(
                    ui.painter(),
                    mute_rect.center(),
                    if input.muted {
                        IconKind::Mute
                    } else {
                        IconKind::Volume
                    },
                    if input.muted { p.warn } else { p.weak },
                );
                if mute.clicked() {
                    actions.push(PlayerAction::ToggleMute);
                }
                let mut vol = input.volume;
                let resp = ui.add_sized(
                    Vec2::new(64.0, 16.0),
                    egui::Slider::new(&mut vol, 0.0..=VOLUME_MAX)
                        .show_value(false)
                        .trailing_fill(true),
                );
                if resp.dragged() || resp.clicked() {
                    actions.push(PlayerAction::SetVolume(vol));
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if glyph_button(ui, "✕", p)
                        .on_hover_text(t!("Close player"))
                        .clicked()
                    {
                        actions.push(PlayerAction::Stop);
                    }
                    if glyph_button(ui, "🗗", p)
                        .on_hover_text(t!("Detach player"))
                        .clicked()
                    {
                        actions.push(PlayerAction::ToggleDetach);
                    }
                    if glyph_button(ui, "⌄", p)
                        .on_hover_text(t!("Collapse player"))
                        .clicked()
                    {
                        actions.push(PlayerAction::ToggleCollapse);
                    }
                });
            });
        });
}

/// Compact pill shown when the docked bar is collapsed for small screens.
fn docked_collapsed(
    ui: &mut egui::Ui,
    state: &mut MusicPlayerAnimState,
    input: &PlayerInput<'_>,
    p: Palette,
    actions: &mut Vec<PlayerAction>,
) {
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(12, 5))
        .show(ui, |ui| {
            let full_width = ui.available_width();
            let controls_width = 24.0 + 27.0 + 24.0 + 22.0 + 22.0 + 4.0 * 4.0;
            let title_width = (full_width - 24.0 - 8.0 - controls_width).max(48.0);
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 2.0);
            ui.horizontal(|ui| {
                ui.set_min_height(27.0);
                let disc = mini_disc(ui, state, input, p, 24.0);
                if disc.on_hover_text(t!("Open Jukebox")).clicked() {
                    actions.push(PlayerAction::OpenMusicTab);
                }
                let title = if input.title.is_empty() {
                    t!("Nothing playing")
                } else {
                    input.title
                };
                let title_resp = ui
                    .add_sized(
                        [title_width, 22.0],
                        egui::Label::new(RichText::new(title).size(12.0).color(p.text))
                            .truncate()
                            .sense(Sense::click()),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(t!("Open Jukebox"));
                if title_resp.clicked() {
                    actions.push(PlayerAction::OpenMusicTab);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if glyph_button(ui, "✕", p)
                        .on_hover_text(t!("Close player"))
                        .clicked()
                    {
                        actions.push(PlayerAction::Stop);
                    }
                    if glyph_button(ui, "▴", p)
                        .on_hover_text(t!("Expand player"))
                        .clicked()
                    {
                        actions.push(PlayerAction::ToggleCollapse);
                    }
                    let (next_rect, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                    if transport_button(ui, next_rect, IconKind::Next, false, p)
                        .on_hover_text(t!("Next"))
                        .clicked()
                    {
                        actions.push(PlayerAction::Next);
                    }
                    if mini_play_button(ui, input, p, 27.0).clicked() {
                        actions.push(PlayerAction::TogglePlay);
                    }
                    let (prev_rect, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                    if transport_button(ui, prev_rect, IconKind::Prev, false, p)
                        .on_hover_text(t!("Previous"))
                        .clicked()
                    {
                        actions.push(PlayerAction::Prev);
                    }
                });
            });
        });
}

/// The floating detached mini-player layout, sized for the 420 × 88 viewport.
pub fn detached_player(
    ui: &mut egui::Ui,
    state: &mut MusicPlayerAnimState,
    input: &PlayerInput<'_>,
) -> Vec<PlayerAction> {
    let mut actions = Vec::new();
    let p = theme::pal(ui);
    let dt = ui.input(|i| i.stable_dt).clamp(0.0, MAX_DT);
    let now = ui.input(|i| i.time);

    state.sync_track(
        input.music_id,
        input.title,
        input.subtitle,
        input.direction,
        now,
    );
    state.advance(dt, input.is_playing);

    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 2.0);
            ui.add_space(4.0);

            let row_width = ui.available_width();
            let row1_controls = 24.0 + 28.0 + 24.0 + 22.0 + 3.0 * 4.0;
            let title_width = (row_width - 30.0 - 8.0 - row1_controls).max(60.0);
            ui.horizontal(|ui| {
                let disc = mini_disc(ui, state, input, p, 30.0);
                if disc.on_hover_text(t!("Open Jukebox")).clicked() {
                    actions.push(PlayerAction::OpenMusicTab);
                }
                let title = if input.title.is_empty() {
                    t!("Nothing playing")
                } else {
                    input.title
                };
                ui.allocate_ui_with_layout(
                    Vec2::new(title_width, 32.0),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let title_resp = ui
                            .add(
                                egui::Label::new(RichText::new(title).size(12.5).color(p.text))
                                    .truncate()
                                    .sense(Sense::click()),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(t!("Open Jukebox"));
                        if title_resp.clicked() {
                            actions.push(PlayerAction::OpenMusicTab);
                        }
                        if !input.subtitle.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(input.subtitle).size(10.5).color(p.weak),
                                )
                                .truncate(),
                            );
                        }
                    },
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if glyph_button(ui, "↙", p)
                        .on_hover_text(t!("Re-dock player"))
                        .clicked()
                    {
                        actions.push(PlayerAction::ToggleDetach);
                    }
                    let (next_rect, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                    if transport_button(ui, next_rect, IconKind::Next, false, p)
                        .on_hover_text(t!("Next"))
                        .clicked()
                    {
                        actions.push(PlayerAction::Next);
                    }
                    if mini_play_button(ui, input, p, 28.0).clicked() {
                        actions.push(PlayerAction::TogglePlay);
                    }
                    let (prev_rect, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                    if transport_button(ui, prev_rect, IconKind::Prev, false, p)
                        .on_hover_text(t!("Previous"))
                        .clicked()
                    {
                        actions.push(PlayerAction::Prev);
                    }
                });
            });

            ui.add_space(2.0);

            let row_width = ui.available_width();
            let row2_fixed = 74.0 + 22.0 + 22.0 + 20.0 + 54.0 + 22.0;
            let seek_width = (row_width - row2_fixed - 6.0 * 4.0).max(40.0);
            ui.horizontal(|ui| {
                mini_scrubber(ui, state, input, p, seek_width, &mut actions);
                let displayed = state.scrub_secs.unwrap_or(input.position_secs);
                ui.add_sized(
                    [74.0, 18.0],
                    egui::Label::new(
                        RichText::new(format!(
                            "{} / {}",
                            fmt_clock(displayed),
                            fmt_clock(input.duration_secs)
                        ))
                        .size(10.5)
                        .color(p.weak),
                    )
                    .truncate(),
                );
                let (shuffle_rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                if transport_button(ui, shuffle_rect, IconKind::Shuffle, input.shuffled, p)
                    .on_hover_text(t!("Shuffle"))
                    .clicked()
                {
                    actions.push(PlayerAction::ToggleShuffle);
                }
                let (loop_rect, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                if transport_button(
                    ui,
                    loop_rect,
                    IconKind::Repeat,
                    input.loop_mode != LoopMode::Off,
                    p,
                )
                .on_hover_text(t!("Loop: Off / All / One"))
                .clicked()
                {
                    actions.push(PlayerAction::CycleLoop);
                }
                let (mute_rect, mute) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                paint_speaker(
                    ui.painter(),
                    mute_rect.center(),
                    if input.muted {
                        IconKind::Mute
                    } else {
                        IconKind::Volume
                    },
                    if input.muted { p.warn } else { p.weak },
                );
                if mute.clicked() {
                    actions.push(PlayerAction::ToggleMute);
                }
                let mut vol = input.volume;
                let vol_resp = ui.add_sized(
                    Vec2::new(54.0, 16.0),
                    egui::Slider::new(&mut vol, 0.0..=VOLUME_MAX)
                        .show_value(false)
                        .trailing_fill(true),
                );
                if vol_resp.dragged() || vol_resp.clicked() {
                    actions.push(PlayerAction::SetVolume(vol));
                }
                if glyph_button(ui, "✕", p)
                    .on_hover_text(t!("Close player"))
                    .clicked()
                {
                    actions.push(PlayerAction::Stop);
                }
            });
        });

    actions
}

/// Owned playback facts handed to the detached mini-player viewport each frame.
#[derive(Clone)]
pub struct DetachedPlayerSnapshot {
    pub music_id: i32,
    pub title: String,
    pub subtitle: String,
    pub cover: Option<TextureHandle>,
    pub is_playing: bool,
    pub position_secs: f32,
    pub duration_secs: f32,
    pub shuffled: bool,
    pub loop_mode: LoopMode,
    pub volume: f32,
    pub muted: bool,
    pub direction: Option<TrackDirection>,
}

impl DetachedPlayerSnapshot {
    fn input(&self) -> PlayerInput<'_> {
        PlayerInput {
            music_id: self.music_id,
            title: &self.title,
            subtitle: &self.subtitle,
            cover: self.cover.as_ref(),
            is_playing: self.is_playing,
            position_secs: self.position_secs,
            duration_secs: self.duration_secs,
            shuffled: self.shuffled,
            loop_mode: self.loop_mode,
            volume: self.volume,
            muted: self.muted,
            direction: self.direction,
            max_disc: 32.0,
            tight: false,
            collapsed: false,
        }
    }
}

/// State shared across the deferred detached mini-player viewport pass.
pub struct DetachedPlayerShared {
    pub snapshot: Option<DetachedPlayerSnapshot>,
    pub anim: MusicPlayerAnimState,
    pub pending: Vec<PlayerAction>,
}

impl Default for DetachedPlayerShared {
    fn default() -> Self {
        Self {
            snapshot: None,
            anim: MusicPlayerAnimState::new(),
            pending: Vec::new(),
        }
    }
}

/// The stable viewport id of the detached floating mini-player.
pub fn detached_viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of(DETACHED_VIEWPORT_ID)
}

/// Shows the detached mini-player as a deferred floating viewport for this frame.
pub fn show_detached_viewport(ctx: &egui::Context, shared: Arc<Mutex<DetachedPlayerShared>>) {
    let mut builder = egui::ViewportBuilder::default()
        .with_title(t!("UmaYu Music"))
        .with_always_on_top()
        .with_resizable(false)
        .with_inner_size([DETACHED_WIDTH, DETACHED_HEIGHT])
        .with_min_inner_size([DETACHED_WIDTH, DETACHED_HEIGHT]);
    if let Some(icon) = crate::window_icon() {
        builder = builder.with_icon(icon);
    }
    ctx.show_viewport_deferred(detached_viewport_id(), builder, move |ui, _class| {
        paint_detached_viewport(ui, &shared);
    });
}

/// Draws one deferred detached-player pass and hands its actions back to the app.
fn paint_detached_viewport(ui: &mut egui::Ui, shared: &Arc<Mutex<DetachedPlayerShared>>) {
    let viewport_id = detached_viewport_id();
    let close_requested = ui.ctx().input(|i| i.viewport().close_requested());
    let now = ui.input(|i| i.time);
    let (snapshot, mut anim) = {
        let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
        (state.snapshot.clone(), std::mem::take(&mut state.anim))
    };
    let mut actions = Vec::new();
    let mut needs_animation = false;
    let mut is_playing = false;
    if let Some(snapshot) = snapshot {
        is_playing = snapshot.is_playing;
        let p = crate::theme::pal(ui);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(p.bg))
            .show(ui, |ui| {
                actions.extend(detached_player(ui, &mut anim, &snapshot.input()));
            });
        needs_animation = anim.needs_animation_frame(is_playing, now);
    }
    if close_requested {
        actions.push(PlayerAction::ToggleDetach);
    }
    let interacted = close_requested || !actions.is_empty();
    {
        let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
        state.anim = anim;
        state.pending.extend(actions);
    }
    if interacted {
        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
    }
    if is_playing {
        ui.ctx()
            .request_repaint_after_for(Duration::from_millis(50), viewport_id);
    } else if needs_animation {
        ui.ctx().request_repaint_of(viewport_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_track_switch_starts_a_burst_in_the_travel_direction() {
        let mut state = MusicPlayerAnimState::new();
        state.sync_track(1, "A", "", None, 0.0);
        assert!(!state.burst_active);

        state.sync_track(2, "B", "", Some(TrackDirection::Next), 1.0);
        assert!(state.burst_active);
        // Next spins backwards, Prev forwards, matching the reference widget.
        assert!(state.burst_from < 0.0);

        let mut prev = MusicPlayerAnimState::new();
        prev.sync_track(1, "A", "", None, 0.0);
        prev.sync_track(2, "B", "", Some(TrackDirection::Prev), 1.0);
        assert!(prev.burst_from > 0.0);
    }

    #[test]
    fn the_burst_settles_after_its_duration() {
        let mut state = MusicPlayerAnimState::new();
        state.sync_track(1, "A", "", None, 0.0);
        state.sync_track(2, "B", "", Some(TrackDirection::Next), 0.0);
        // The offset starts at a whole turn (visually the same angle) and unwinds to zero,
        // which is what a full-revolution burst looks like.
        let start = state.burst_deg();
        assert!(
            (start + 360.0).abs() < 0.001,
            "a next-track burst starts a whole turn back: {start}"
        );

        state.burst_elapsed = BURST_DURATION_SECS * 0.5;
        let half = state.burst_deg();
        assert!(
            half > start && half < 0.0,
            "the burst must keep travelling: {start} -> {half}"
        );

        state.burst_elapsed = BURST_DURATION_SECS;
        state.advance(BURST_DURATION_SECS, true);
        assert!(!state.burst_active);
        assert_eq!(state.burst_deg(), 0.0);
    }

    #[test]
    fn a_paused_settled_player_asks_for_no_frames() {
        let mut state = MusicPlayerAnimState::new();
        state.sync_track(1, "A", "", None, 0.0);
        // Let every animation finish.
        for _ in 0..120 {
            state.advance(0.016, false);
        }
        assert!(state.velocity < SPIN_EPSILON_DEG_PER_SEC);
        assert!(!state.needs_animation_frame(false, 60.0));
        // Playing always animates.
        assert!(state.needs_animation_frame(true, 60.0));
    }

    #[test]
    fn zoom_eases_the_disc_to_an_upright_turn() {
        let mut state = MusicPlayerAnimState::new();
        state.sync_track(1, "A", "", None, 0.0);
        state.rot_deg = 100.0;
        state.set_zoomed(true);
        for _ in 0..240 {
            state.advance(0.016, true);
        }
        assert!(state.is_zoomed());
        let rem = state.rot_deg % 360.0;
        assert!(
            rem.abs() < 1.0 || (rem - 360.0).abs() < 1.0,
            "zoom must land on an upright turn, got {}",
            state.rot_deg
        );
    }

    #[test]
    fn clock_text_is_always_well_formed() {
        assert_eq!(fmt_clock(0.0), "0:00");
        assert_eq!(fmt_clock(65.0), "1:05");
        assert_eq!(fmt_clock(-3.0), "0:00");
        assert_eq!(fmt_clock(f32::NAN), "0:00");
    }

    #[test]
    fn a_track_change_or_stop_clears_a_latched_scrub() {
        // A drag latch belongs to one track: switching track or stopping must drop it, or the
        // thumb would keep showing a position from the previous song.
        let mut state = MusicPlayerAnimState::new();
        state.sync_track(1, "A", "", None, 0.0);
        state.scrub_secs = Some(42.0);
        state.sync_track(1, "A", "", None, 0.0);
        assert_eq!(
            state.scrub_secs,
            Some(42.0),
            "staying on the track keeps the latch"
        );

        state.sync_track(2, "B", "", Some(TrackDirection::Next), 1.0);
        assert_eq!(state.scrub_secs, None);

        state.scrub_secs = Some(7.5);
        state.reset_track();
        assert_eq!(state.scrub_secs, None);
    }

    #[test]
    fn wrapped_angle_delta_handles_pi_seam_cw_and_ccw() {
        use std::f32::consts::PI;
        // Clockwise step across +PI -> -PI must remain small and positive.
        let cw = wrapped_angle_delta(PI - 0.1, -PI + 0.15);
        assert!((cw - 0.25).abs() < 1e-4, "expected +0.25 rad CW, got {cw}");

        // Counter-clockwise step across -PI -> +PI must remain small and negative.
        let ccw = wrapped_angle_delta(-PI + 0.1, PI - 0.2);
        assert!((ccw + 0.30).abs() < 1e-4, "expected -0.30 rad CCW, got {ccw}");

        // Non-finite inputs return 0 cleanly.
        assert_eq!(wrapped_angle_delta(f32::NAN, 1.0), 0.0);
        assert_eq!(wrapped_angle_delta(0.0, f32::INFINITY), 0.0);
    }

    #[test]
    fn vinyl_pointer_angle_enforces_spindle_deadzone() {
        let center = Pos2::new(100.0, 100.0);
        assert_eq!(vinyl_pointer_angle(center, center, 12.0), None);
        assert_eq!(
            vinyl_pointer_angle(center, Pos2::new(111.0, 100.0), 12.0),
            None
        );
        let right = vinyl_pointer_angle(center, Pos2::new(140.0, 100.0), 12.0).unwrap();
        assert!(right.abs() < 1e-4);
        let bottom = vinyl_pointer_angle(center, Pos2::new(100.0, 140.0), 12.0).unwrap();
        assert!((bottom - std::f32::consts::FRAC_PI_2).abs() < 1e-4);
    }

    #[test]
    fn vinyl_angle_delta_converts_turns_to_seconds() {
        assert!((vinyl_angle_delta_to_secs(std::f32::consts::TAU) - VINYL_SECS_PER_REV).abs() < 1e-4);
        assert!((vinyl_angle_delta_to_secs(-std::f32::consts::PI) + VINYL_SECS_PER_REV * 0.5).abs() < 1e-4);
        assert_eq!(vinyl_angle_delta_to_secs(f32::NAN), 0.0);
    }

    #[test]
    fn tonearm_tracks_progress_and_parks_when_idle_or_zoomed() {
        assert_eq!(tonearm_target_angle(false, false, 0.5), TONEARM_PARKED_RAD);
        assert_eq!(tonearm_target_angle(true, true, 0.5), TONEARM_PARKED_RAD);
        assert_eq!(tonearm_target_angle(true, false, 0.0), TONEARM_OUTER_RAD);
        assert_eq!(tonearm_target_angle(true, false, 1.0), TONEARM_INNER_RAD);
        let mid = tonearm_target_angle(true, false, 0.5);
        assert!(mid > TONEARM_OUTER_RAD && mid < TONEARM_INNER_RAD);
    }

    #[test]
    fn vinyl_scrub_resets_cleanly_on_track_switch_and_stop() {
        let mut state = MusicPlayerAnimState::new();
        state.sync_track(1, "A", "", None, 0.0);
        state.vinyl.active = true;
        state.vinyl.scrub_rate = 2.5;
        state.scrub_secs = Some(25.0);

        state.sync_track(2, "B", "", Some(TrackDirection::Next), 1.0);
        assert!(!state.vinyl.active);
        assert_eq!(state.vinyl.scrub_rate, 0.0);
        assert_eq!(state.scrub_secs, None);

        state.vinyl.active = true;
        state.vinyl.scrub_rate = -1.8;
        state.reset_track();
        assert!(!state.vinyl.active);
        assert_eq!(state.vinyl.scrub_rate, 0.0);
        assert_eq!(state.vinyl.tonearm_target_rad, TONEARM_PARKED_RAD);
    }

    #[test]
    fn hero_disc_click_toggles_zoom_and_drag_scrubs_cw_ccw() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx, crate::theme::Mode::Dark);
        let mut state = MusicPlayerAnimState::new();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(360.0, 460.0));
        let make_input = |time: f64, events: Vec<egui::Event>| egui::RawInput {
            screen_rect: Some(screen),
            time: Some(time),
            predicted_dt: 1.0 / 60.0,
            events,
            ..Default::default()
        };
        let make_player = |pos: f32| PlayerInput {
            music_id: 42,
            title: "Vinyl Test",
            subtitle: "(Short)",
            cover: None,
            is_playing: true,
            position_secs: pos,
            duration_secs: 120.0,
            shuffled: false,
            loop_mode: LoopMode::Off,
            volume: 1.0,
            muted: false,
            direction: None,
            max_disc: 180.0,
            tight: false,
            collapsed: false,
        };

        let draw = |t: f64, events: Vec<egui::Event>, st: &mut MusicPlayerAnimState, pos: f32| {
            let mut acts = Vec::new();
            let _ = crate::ui_util::test_frame(&ctx, make_input(t, events), |ui| {
                acts = hero_player(ui, st, &make_player(pos));
            });
            acts
        };

        // Frame 1: settle layout.
        let _ = draw(0.0, vec![], &mut state, 30.0);
        let center = Pos2::new(180.0, 108.0);

        // Plain click toggles zoom without triggering scrub actions.
        let _ = draw(
            0.05,
            vec![
                egui::Event::PointerMoved(center + Vec2::new(50.0, 0.0)),
                egui::Event::PointerButton {
                    pos: center + Vec2::new(50.0, 0.0),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut state,
            30.0,
        );
        let click_acts = draw(
            0.10,
            vec![egui::Event::PointerButton {
                pos: center + Vec2::new(50.0, 0.0),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut state,
            30.0,
        );
        assert!(state.is_zoomed(), "plain click must toggle artwork zoom");
        assert!(click_acts.is_empty(), "plain click must not start vinyl scrub");

        // Circular clockwise drag starts scrubbing, un-zooms, emits positive rate, then ends.
        let p0 = center + Vec2::new(60.0, 0.0);
        let p1 = center + Vec2::new(42.0, 42.0); // ~45 deg CW in screen coords
        let p2 = center + Vec2::new(0.0, 60.0); // ~90 deg CW total
        let _ = draw(
            0.20,
            vec![
                egui::Event::PointerMoved(p0),
                egui::Event::PointerButton {
                    pos: p0,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            &mut state,
            30.0,
        );
        let mut saw_start = false;
        let mut saw_cw = false;
        for (t, pt) in [(0.22, p1), (0.24, p2)] {
            for act in draw(t, vec![egui::Event::PointerMoved(pt)], &mut state, 30.0) {
                match act {
                    PlayerAction::VinylScrubStart { .. } => saw_start = true,
                    PlayerAction::VinylScrubUpdate {
                        target_secs,
                        velocity,
                    } if target_secs > 30.0 && velocity > 0.0 => saw_cw = true,
                    _ => {}
                }
            }
        }
        let end_acts = draw(
            0.26,
            vec![egui::Event::PointerButton {
                pos: p2,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut state,
            30.0,
        );
        assert!(saw_start, "CW drag must emit VinylScrubStart");
        assert!(saw_cw, "CW drag must advance target and velocity forward");
        assert!(
            end_acts
                .iter()
                .any(|a| matches!(a, PlayerAction::VinylScrubEnd { .. })),
            "release must emit VinylScrubEnd"
        );
        assert!(!state.is_zoomed(), "starting a scrub must exit zoom mode");
    }

    /// Expanded, collapsed and detached players render without panicking in both modes and at
    /// the target sizes.
    #[test]
    fn compact_players_render_headless_in_both_modes() {
        let ctx = egui::Context::default();
        for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
            crate::theme::install(&ctx, mode);
            for (size, collapsed) in [
                (Vec2::new(960.0, 600.0), false),
                (Vec2::new(1400.0, 900.0), false),
                (Vec2::new(960.0, 600.0), true),
            ] {
                let mut state = MusicPlayerAnimState::new();
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                    ..Default::default()
                };
                let _ = crate::ui_util::test_frame(&ctx, input, |ui| {
                    let player = PlayerInput {
                        music_id: 1,
                        title: "Test Song",
                        subtitle: "(Short)",
                        cover: None,
                        is_playing: true,
                        position_secs: 12.0,
                        duration_secs: 120.0,
                        shuffled: false,
                        loop_mode: LoopMode::Off,
                        volume: 1.0,
                        muted: false,
                        direction: None,
                        max_disc: 32.0,
                        tight: false,
                        collapsed,
                    };
                    let actions = docked_player(ui, &mut state, &player);
                    assert!(actions.is_empty());
                });
            }

            let mut state = MusicPlayerAnimState::new();
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(DETACHED_WIDTH, DETACHED_HEIGHT),
                )),
                ..Default::default()
            };
            let _ = crate::ui_util::test_frame(&ctx, input, |ui| {
                let player = PlayerInput {
                    music_id: 1,
                    title: "Test Song",
                    subtitle: "(Short)",
                    cover: None,
                    is_playing: true,
                    position_secs: 12.0,
                    duration_secs: 120.0,
                    shuffled: false,
                    loop_mode: LoopMode::Off,
                    volume: 1.0,
                    muted: false,
                    direction: None,
                    max_disc: 32.0,
                    tight: false,
                    collapsed: false,
                };
                let actions = detached_player(ui, &mut state, &player);
                assert!(actions.is_empty());
            });
        }
    }
}
