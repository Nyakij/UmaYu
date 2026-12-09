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

use std::sync::Arc;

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
    /// Angular velocity in degrees per second.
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
    /// Latched scrub position while the user drags the seek bar (`None` outside a drag).
    ///
    /// The thumb and the elapsed readout follow it, so dragging backward never fights the
    /// mixer's own position report; exactly one seek is committed when the drag ends.
    scrub_secs: Option<f32>,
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
        // A new track invalidates any scrub latch left over from the previous one.
        self.scrub_secs = None;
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
    }

    /// Advances the disc, the burst and the zoom by `dt` seconds.
    fn advance(&mut self, dt: f32, is_playing: bool) {
        let frames = dt * 60.0;
        let zooming = self.zoom_target > 0.5;

        if zooming {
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
            if self.velocity < SPIN_EPSILON_DEG_PER_SEC {
                self.velocity = 0.0;
            }
            // A paused disc keeps its resting angle: no drift, no residual motion.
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
            || self.velocity > SPIN_EPSILON_DEG_PER_SEC
            || self.burst_active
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
    SetVolume(f32),
    ToggleMute,
    Stop,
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

                if disc(ui, state, input, p, now) {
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

/// Draws the vinyl disc; returns true when it was clicked.
fn disc(
    ui: &mut egui::Ui,
    state: &mut MusicPlayerAnimState,
    input: &PlayerInput<'_>,
    p: Palette,
    now: f64,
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
    let response = ui
        .interact(rect, ui.scope_id().with("hero_disc"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);

    let center = rect.center();
    let radius = size * 0.5 - 2.0;
    let painter = ui.painter().with_clip_rect(rect.expand(2.0));

    // Outer rim shadow, then the disc body.
    painter.circle_filled(
        center + Vec2::new(0.0, 1.5),
        radius + 1.0,
        with_alpha(Color32::BLACK, 0.22),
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

    // Vinyl chrome: rim stroke, a soft diagonal sheen and the spindle.
    painter.circle_stroke(center, radius, Stroke::new(1.0, with_alpha(p.border, 1.0)));
    if drew_texture {
        // A translucent highlight that keeps the artwork legible in both modes.
        let sheen = Rect::from_center_size(center, Vec2::splat(radius * 1.5));
        painter.rect_filled(
            sheen,
            CornerRadius::same((radius * 0.75) as u8),
            Color32::from_white_alpha(10),
        );
    }
    let hole = (radius * 0.11).max(5.0);
    painter.circle_filled(center, hole, p.surface);
    painter.circle_stroke(center, hole, Stroke::new(1.0, p.border));
    painter.circle_filled(center, (hole * 0.34).max(1.5), p.weak);

    response.clicked()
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

/// The compact docked player used at the bottom of the Files sub-tab.
///
/// Same vector controls and a mini spinning artwork, sized to one thin row so the file table
/// keeps its height.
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

    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(12, 7))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.set_min_height(34.0);

                // Mini artwork, rotating with the same physics as the hero disc.
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
                let center = rect.center();
                let radius = 15.0;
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

                ui.add_space(6.0);

                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(
                        RichText::new(if input.title.is_empty() {
                            t!("Nothing playing")
                        } else {
                            input.title
                        })
                        .size(12.5)
                        .color(p.text),
                    );
                    let duration = input.duration_secs.max(0.0);
                    let (bar_rect, resp) =
                        ui.allocate_exact_size(Vec2::new(150.0, 8.0), Sense::click_and_drag());
                    let painter = ui.painter();
                    let track =
                        Rect::from_center_size(bar_rect.center(), Vec2::new(bar_rect.width(), 3.0));
                    painter.rect_filled(track, CornerRadius::same(2), p.raised);

                    // Same latch as the hero scrubber: the mini bar follows the drag and
                    // commits one seek on release, so a backward drag never snaps back.
                    let pointer_secs = (duration > 0.0)
                        .then(|| {
                            resp.interact_pointer_pos().map(|pos| {
                                let k = ((pos.x - track.left()) / track.width().max(1.0))
                                    .clamp(0.0, 1.0);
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
                    painter.rect_filled(
                        Rect::from_min_size(track.min, Vec2::new(track.width() * frac, 3.0)),
                        CornerRadius::same(2),
                        p.accent,
                    );
                });

                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "{} / {}",
                        fmt_clock(input.position_secs),
                        fmt_clock(input.duration_secs)
                    ))
                    .size(11.0)
                    .color(p.weak),
                );

                ui.add_space(6.0);
                let (prev_rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                if transport_button(ui, prev_rect, IconKind::Prev, false, p).clicked() {
                    actions.push(PlayerAction::Prev);
                }
                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                ui.painter().circle_filled(rect.center(), 14.0, p.accent);
                paint_icon(
                    ui.painter(),
                    rect.center(),
                    9.0,
                    if input.is_playing {
                        IconKind::Pause
                    } else {
                        IconKind::Play
                    },
                    p.on_accent,
                );
                if resp.clicked() {
                    actions.push(PlayerAction::TogglePlay);
                }
                let (next_rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                if transport_button(ui, next_rect, IconKind::Next, false, p).clicked() {
                    actions.push(PlayerAction::Next);
                }
                let (loop_rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                if transport_button(
                    ui,
                    loop_rect,
                    IconKind::Repeat,
                    input.loop_mode != LoopMode::Off,
                    p,
                )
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
                    if ui
                        .add(
                            egui::Button::new(RichText::new("✕").size(12.0).color(p.weak))
                                .frame(false),
                        )
                        .on_hover_text(t!("Close player"))
                        .clicked()
                    {
                        actions.push(PlayerAction::Stop);
                    }
                });
            });
        });

    if state.needs_animation_frame(input.is_playing, now) {
        ui.ctx().request_repaint();
    }
    actions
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
}
