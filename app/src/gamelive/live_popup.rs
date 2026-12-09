//! Native floating Multi-Viewport popup plug-in for controlling UmaYuLive 3D concerts.
//!
//! Provides a dedicated, always-on-top desktop window that automatically appears when
//! an UmaYuLive 3D concert starts playing and automatically closes when the session ends.
//! Houses camera mode switches, stage FX layers, framerate toggles, 3D lyrics, seek scrubbers,
//! screenshot capture tools, the custom-subtitle `📝 SUBTITLES & FONT` card (Game | Custom
//! source, track picker, `.srt` export and the font editor), and the anti-aliasing
//! (MSAA / SMAA / FXAA) and reflections & lighting (planar reflection, SSGI, SSAO) cards in a
//! compact, floating layout.
//! Closing the window (X) ends the live session, just like the ⏹ Close Live button.
//! The Live toolbar (live_toolbar.rs) can also hide/show the popup with its 🎛 toggle
//! while the session keeps running.

use eframe::egui::{
    self, Align, Color32, CornerRadius, Margin, RichText, Stroke, vec2,
};

use crate::gamelive::graphics_ui::{StrengthFx, msaa_row, strength_row};
use crate::gamelive::playback::format_time_display;
use crate::gamelive::unity_bridge::{
    UnityBridge, UnityCameraMode, UnityColorFilter, UnityResolutionPreset,
};
use crate::tab_live::LiveTabState;
use crate::theme::pal;
use crate::ui_util::{badge, card, segmented, semibold};
use crate::window_layout::{LIVE_POPUP_DEFAULT_LOGICAL, WindowPlacement};

/// Manages the floating Live 3D control window plug-in.
pub struct LiveControlPopupPlugin {
    /// Whether the floating popup window is open.
    pub is_open: bool,
    /// Whether the popup is hidden by the Live toolbar's 🎛 toggle: the viewport is not
    /// rendered and auto-open/song-change stay suspended until `show()`; the live session
    /// itself keeps running (`is_open` stays `true` so the session survives leaving the tab).
    pub hidden: bool,
    /// Whether the popup window stays always on top of other desktop windows.
    pub always_on_top: bool,
    /// Remembers the last loaded music_id to detect song changes.
    last_music_id: Option<i64>,
    /// Active scrub position while user is dragging or adjusting the timeline slider.
    scrub_secs: Option<f64>,
    /// Whether to bring the popup window to front on the next frame.
    bring_to_front: bool,
    /// Whether that re-front must also take the keyboard, i.e. the user asked for the window.
    ///
    /// Auto-open and song-change only need it visible above the 3D stage; focusing would pull
    /// `umayu.exe` to the foreground over `UmaYuLive.exe` right when that window reveals.
    focus_on_front: bool,
    /// Whether Unity had a song loaded in the previous frame.
    was_loaded: bool,
    /// Set when the user clicks the 🛠 button; consumed by `App` to open the DevTools popup.
    devtools_open_requested: bool,
    /// Last logical placement applied to the viewport, so a new plan repositions the open
    /// window exactly once instead of fighting a manual drag.
    last_placement: Option<(egui::Pos2, egui::Vec2)>,
}

impl Default for LiveControlPopupPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveControlPopupPlugin {
    /// Creates a new plug-in instance.
    pub fn new() -> Self {
        Self {
            is_open: false,
            hidden: false,
            always_on_top: true,
            last_music_id: None,
            scrub_secs: None,
            bring_to_front: false,
            focus_on_front: false,
            was_loaded: false,
            devtools_open_requested: false,
            last_placement: None,
        }
    }

    /// Resets the popup window state so it can reopen freshly for a new Live session.
    pub fn reset(&mut self) {
        self.is_open = false;
        self.hidden = false;
        self.last_music_id = None;
        self.scrub_secs = None;
        self.bring_to_front = false;
        self.focus_on_front = false;
        self.was_loaded = false;
        self.devtools_open_requested = false;
        self.last_placement = None;
    }

    /// Consumes the pending 🛠 request to open the Live DevTools popup, if any.
    pub fn take_devtools_open_request(&mut self) -> bool {
        std::mem::take(&mut self.devtools_open_requested)
    }

    /// Opens the popup window and brings it to front, taking the keyboard.
    ///
    /// This is the user-initiated path (▶ 3D Live in pop-up mode), so it may focus; the
    /// automatic re-front paths below only make the window visible on top.
    pub fn open(&mut self) {
        self.is_open = true;
        self.bring_to_front = true;
        self.focus_on_front = true;
    }

    /// Hides the popup viewport while the live session keeps running (the Live toolbar's
    /// 🎛 toggle); auto-open and song-change stay suspended until [`Self::show`].
    pub fn hide(&mut self, ctx: &egui::Context) {
        self.hidden = true;
        if self.is_open {
            let viewport_id = egui::ViewportId::from_hash_of("umayu_live_control_popup_viewport");
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
        }
    }

    /// Brings the popup back after [`Self::hide`] (the Live toolbar's 🎛 toggle).
    pub fn show(&mut self) {
        self.hidden = false;
        self.is_open = true;
        self.bring_to_front = true;
        self.focus_on_front = true;
    }

    /// Whether the popup is currently rendered (open and not hidden by the toolbar).
    pub fn is_visible(&self) -> bool {
        self.is_open && !self.hidden
    }

    /// Renders and updates the floating popup window via egui Multi-Viewport.
    /// Call this on every UI frame from `App::frame`.
    pub fn update(
        &mut self,
        ctx: &egui::Context,
        live_tab: &mut LiveTabState,
        unity: &mut UnityBridge,
        catalog: &crate::gamelive::LiveCatalog,
        gameaudio: &crate::gameaudio::GameAudioState,
        placement: Option<WindowPlacement>,
    ) {
        let unity_active = unity.is_active();
        let loaded = unity.last_loaded;
        let viewport_id = egui::ViewportId::from_hash_of("umayu_live_control_popup_viewport");

        // Automatically close popup when Unity Live is not active
        if !unity_active {
            if self.is_open {
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
                self.is_open = false;
            }
            self.last_music_id = None;
            self.scrub_secs = None;
            self.was_loaded = false;
            self.bring_to_front = false;
            self.hidden = false;
            self.last_placement = None;
            return;
        }

        // Hidden by the Live toolbar's 🎛 toggle: suspend rendering and auto-open until
        // `show()` (the toolbar's 🎛 is the only way back); the session keeps running.
        if self.hidden {
            return;
        }

        // When Unity Live is active, auto-open the popup; only closing via the
        // ⏹ Close Live button or the window X ends the session.
        if !self.is_open {
            self.is_open = true;
            self.bring_to_front = true;
        }

        // Detect song change or just_loaded event
        let is_loaded = loaded.is_some();
        let just_loaded = is_loaded && !self.was_loaded;
        self.was_loaded = is_loaded;

        if let Some(l) = loaded {
            if self.last_music_id != Some(l.music_id) {
                // New song loaded: auto-open popup
                self.last_music_id = Some(l.music_id);
                self.is_open = true;
                self.bring_to_front = true;
                self.scrub_secs = None;
            }
        }

        if just_loaded {
            // Unity just revealed its window and stole focus; bring popup back on top
            self.bring_to_front = true;
        }

        if !self.is_open {
            return;
        }

        let dur = loaded.map_or(0.0, |l| l.duration_secs);
        let title = match loaded {
            Some(l) => {
                let song_title = catalog
                    .song(l.music_id as i32)
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| format!("Live #{}", l.music_id));
                format!("UmaYu Live 3D — {song_title}")
            }
            None => t!("UmaYu Live 3D — Controls").to_string(),
        };

        let (pos, size) = placement.map_or(
            (
                None,
                egui::vec2(LIVE_POPUP_DEFAULT_LOGICAL.0, LIVE_POPUP_DEFAULT_LOGICAL.1),
            ),
            |p| {
                (
                    Some(egui::pos2(p.logical_rect.x, p.logical_rect.y)),
                    egui::vec2(p.logical_rect.width, p.logical_rect.height),
                )
            },
        );
        let mut builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size(size)
            .with_min_inner_size([380.0, 480.0]);
        if let Some(pos) = pos {
            builder = builder.with_position(pos);
        }

        if self.always_on_top {
            builder = builder.with_always_on_top();
        }

        if let Some(icon) = crate::window_icon() {
            builder = builder.with_icon(icon);
        }

        // One-shot reposition: follow a new plan, but never fight a manual drag.
        let target = pos.map(|pos| (pos, size));
        if target != self.last_placement {
            if let Some((pos, size)) = target {
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::OuterPosition(pos));
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::InnerSize(size));
            }
            self.last_placement = target;
        }

        let do_focus_now = self.bring_to_front;
        let focus_now = std::mem::take(&mut self.focus_on_front);
        if self.bring_to_front {
            self.bring_to_front = false;
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Visible(true));
            if self.always_on_top {
                ctx.send_viewport_cmd_to(
                    viewport_id,
                    egui::ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop),
                );
            }
            if focus_now {
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Focus);
            }
        }

        let mut close_requested = false;
        let mut toggle_always_on_top = false;
        let mut devtools_open_requested = false;
        let mut do_apply_lineup = false;
        let mut do_stop_live = false;
        let mut do_screenshot = None;
        let mut do_open_folder = false;
        let mut send_cmd = None;
        let mut scrub_secs = self.scrub_secs;

        let cur_always_on_top = self.always_on_top;

        ctx.show_viewport_immediate(viewport_id, builder, |ctx, _class| {
            if ctx.input(|i| i.viewport().close_requested()) {
                close_requested = true;
            }
            // Playback keys handled in this window when it holds the keyboard.
            crate::shortcuts::handle_live_3d_viewport(ctx, unity, live_tab);

            if do_focus_now {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                if cur_always_on_top {
                    ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                        egui::WindowLevel::AlwaysOnTop,
                    ));
                }
                if focus_now {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
            }

            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(pal(ctx).bg)
                        .inner_margin(Margin::symmetric(14, 12)),
                )
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        let p = pal(ui);
                        // 1. Header & Quick Actions Card
                        card(ui, |ui| {
                            // Row 1: Left info (Song title + #ID + Members), Right: Pin button
                            ui.horizontal(|ui| {
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    let pin_label = if cur_always_on_top {
                                        t!("📌 Pin")
                                    } else {
                                        t!("📌 Float")
                                    };
                                    let pin_btn = egui::Button::new(
                                        RichText::new(pin_label)
                                            .size(11.0)
                                            .color(if cur_always_on_top { p.accent } else { p.weak }),
                                    )
                                    .fill(if cur_always_on_top {
                                        p.accent.gamma_multiply(0.18)
                                    } else {
                                        Color32::TRANSPARENT
                                    });
                                    if ui
                                        .add(pin_btn)
                                        .on_hover_text(t!("Keep the control window always on top of the screen"))
                                        .clicked()
                                    {
                                        toggle_always_on_top = true;
                                    }

                                    if crate::gamelive::devtools_enabled() {
                                        let dev_btn = egui::Button::new(
                                            RichText::new("🛠").size(11.0).color(p.warn),
                                        )
                                        .fill(p.warn.gamma_multiply(0.12))
                                        .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.35)))
                                        .corner_radius(CornerRadius::same(6));
                                        if ui
                                            .add(dev_btn)
                                            .on_hover_text(t!("Open the Live DevTools popup"))
                                            .clicked()
                                        {
                                            devtools_open_requested = true;
                                        }
                                    }

                                    ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                                        if let Some(l) = loaded {
                                            let song_title = catalog
                                                .song(l.music_id as i32)
                                                .map(|s| s.title.clone())
                                                .unwrap_or_else(|| format!("Live #{}", l.music_id));
                                            let max_title_chars = if ui.available_width() > 340.0 { 28 } else { 20 };
                                            let display_title = crate::ui_util::truncate(&song_title, max_title_chars);
                                            ui.label(semibold(&display_title, 14.5))
                                                .on_hover_text(&song_title);
                                            badge(ui, format!("#{}", l.music_id), p.accent);
                                            badge(ui, format!("👥 {}", l.member_count), p.accent_strong);
                                        } else {
                                            ui.label(semibold(t!("UmaYu Live 3D"), 14.5));
                                            let badge_text = match unity.status() {
                                                crate::gamelive::unity_bridge::UnityBridgeStatus::Starting => {
                                                    t!("Starting")
                                                }
                                                _ => t!("Loading"),
                                            };
                                            badge(ui, badge_text, p.accent);
                                        }
                                    });
                                });
                            });

                            ui.add_space(8.0);

                            // Row 2: Live session action buttons aligned to the right
                            ui.horizontal(|ui| {
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    let close_btn = egui::Button::new(
                                        RichText::new(t!("⏹ Close Live"))
                                            .size(11.5)
                                            .color(p.warn),
                                    )
                                    .fill(p.warn.gamma_multiply(0.12))
                                    .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.35)))
                                    .corner_radius(CornerRadius::same(6));

                                    if ui
                                        .add(close_btn)
                                        .on_hover_text(t!("Stop the live session (the window X button also ends it)"))
                                        .clicked()
                                    {
                                        do_stop_live = true;
                                    }

                                    if loaded.is_some() {
                                        ui.add_space(6.0);

                                        let lineup_btn = egui::Button::new(
                                            RichText::new(t!("↻ Lineup"))
                                                .size(11.5)
                                                .color(p.text),
                                        )
                                        .fill(p.raised)
                                        .stroke(Stroke::new(1.0, p.border))
                                        .corner_radius(CornerRadius::same(6));

                                        if ui
                                            .add(lineup_btn)
                                            .on_hover_text(t!("Re-sync the lineup and outfits to the 3D stage"))
                                            .clicked()
                                        {
                                            do_apply_lineup = true;
                                        }
                                    }
                                });
                            });
                        });

                        if loaded.is_none() {
                            ui.add_space(12.0);
                            card(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.add_space(14.0);
                                    ui.spinner();
                                    ui.add_space(10.0);
                                    let status_text = match unity.status() {
                                        crate::gamelive::unity_bridge::UnityBridgeStatus::Starting => {
                                            t!("Launching UmaYuLive 3D engine...")
                                        }
                                        crate::gamelive::unity_bridge::UnityBridgeStatus::Connected => {
                                            t!("Loading 3D stage and character models...")
                                        }
                                        _ => t!("Initializing 3D concert..."),
                                    };
                                    ui.label(semibold(status_text, 13.5));
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(t!(
                                            "Controls will automatically unlock as soon as the stage is ready."
                                        ))
                                        .size(11.5)
                                        .color(p.weak),
                                    );
                                    ui.add_space(14.0);
                                });
                            });
                            return;
                        }

                        ui.add_space(6.0);

                        // 2. Playback Timeline & Scrubber
                        card(ui, |ui| {
                            let state = unity.display_state();
                            let is_playing = state.as_ref().is_some_and(|s| s.playing);
                            let pos = state.as_ref().map_or(0.0, |s| s.pos_secs);
                            let display_pos = scrub_secs.unwrap_or(pos);

                            ui.horizontal(|ui| {
                                let play_icon = if is_playing { "⏸" } else { "▶" };
                                let play_btn = egui::Button::new(
                                    RichText::new(play_icon).size(14.0).strong().color(p.on_accent),
                                )
                                .fill(p.accent)
                                .min_size(vec2(32.0, 26.0));
                                if ui
                                    .add(play_btn)
                                    .on_hover_text(if is_playing { t!("Pause") } else { t!("Play") })
                                    .clicked()
                                {
                                    send_cmd = Some((if is_playing { "pause" } else { "play" }, 0.0));
                                }

                                if ui
                                    .button(RichText::new("⏮").size(13.0).color(p.text))
                                    .on_hover_text(t!("Back to the start of the performance (0:00)"))
                                    .clicked()
                                {
                                    send_cmd = Some(("seek", 0.0));
                                    scrub_secs = None;
                                }

                                ui.add_space(4.0);

                                let time_text = format!(
                                    "{} / {}",
                                    format_time_display(display_pos as f32),
                                    format_time_display(dur as f32)
                                );
                                ui.label(
                                    RichText::new(time_text)
                                        .size(12.0)
                                        .color(if scrub_secs.is_some() { p.accent } else { p.weak }),
                                );

                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    let mut lyrics = unity.lyrics_enabled;
                                    if ui
                                        .checkbox(&mut lyrics, t!("🎤 Lyrics 3D"))
                                        .on_hover_text(t!("Toggle 3D karaoke subtitle lyrics display on stage"))
                                        .changed()
                                    {
                                        unity.set_lyrics(lyrics);
                                    }
                                });
                            });

                            ui.add_space(4.0);

                            // Precision scrubber row: [ -1s ] [ ======= Slider ======= ] [ +1s ]
                            ui.horizontal(|ui| {
                                let btn_size = vec2(32.0, 18.0);

                                if ui
                                    .add_sized(
                                        btn_size,
                                        egui::Button::new(RichText::new("−1s").size(11.0).color(p.text))
                                            .fill(p.raised)
                                            .stroke(Stroke::new(1.0, p.border))
                                            .corner_radius(CornerRadius::same(6)),
                                    )
                                    .on_hover_text(t!("Step back 1 second"))
                                    .clicked()
                                {
                                    let cur = scrub_secs.unwrap_or(pos);
                                    let new_pos = (cur - 1.0).clamp(0.0, dur.max(0.0)).round();
                                    send_cmd = Some(("seek", new_pos));
                                    scrub_secs = None;
                                }

                                let mut slider_val = scrub_secs.unwrap_or(pos);
                                let target_time_str = format_time_display(slider_val.round() as f32);
                                let slider_width = (ui.available_width() - btn_size.x - ui.spacing().item_spacing.x)
                                    .max(60.0);

                                let slider = egui::Slider::new(&mut slider_val, 0.0..=dur.max(0.1))
                                    .show_value(false)
                                    .trailing_fill(true);

                                let resp = ui.add_sized([slider_width, 16.0], slider)
                                    .on_hover_text(format!("⏱ {}", target_time_str));

                                if resp.drag_stopped() {
                                    let target = scrub_secs.unwrap_or(slider_val).round();
                                    send_cmd = Some(("seek", target));
                                    scrub_secs = None;
                                } else if resp.drag_started() || resp.dragged() {
                                    scrub_secs = Some(slider_val.round());
                                } else if resp.clicked() {
                                    let target = slider_val.round();
                                    send_cmd = Some(("seek", target));
                                    scrub_secs = None;
                                }

                                if ui
                                    .add_sized(
                                        btn_size,
                                        egui::Button::new(RichText::new("+1s").size(11.0).color(p.text))
                                            .fill(p.raised)
                                            .stroke(Stroke::new(1.0, p.border))
                                            .corner_radius(CornerRadius::same(6)),
                                    )
                                    .on_hover_text(t!("Step forward 1 second"))
                                    .clicked()
                                {
                                    let cur = scrub_secs.unwrap_or(pos);
                                    let new_pos = (cur + 1.0).clamp(0.0, dur.max(0.0)).round();
                                    send_cmd = Some(("seek", new_pos));
                                    scrub_secs = None;
                                }
                            });
                        });

                        ui.add_space(6.0);

                        // 3. Camera Modes
                        card(ui, |ui| {
                            ui.label(
                                RichText::new(t!("🎥 CAMERA VIEWS"))
                                    .size(11.0)
                                    .color(p.weak)
                                    .strong(),
                            );
                            ui.add_space(2.0);

                            let current_camera = unity.camera();
                            let camera_options = [
                                (
                                    UnityCameraMode::Auto,
                                    t!("🎥 Auto").to_string(),
                                    t!("Director's automatic camera cuts"),
                                ),
                                (
                                    UnityCameraMode::Free,
                                    t!("🖱 Free").to_string(),
                                    t!("Free fly camera: WASD to move, mouse drag/Tab to look, Q/E for up/down, Shift for fast"),
                                ),
                                (
                                    UnityCameraMode::Stage,
                                    t!("🏟 Stage").to_string(),
                                    t!("Fixed wide shot of the whole stage"),
                                ),
                                (
                                    UnityCameraMode::Face,
                                    t!("🤳 Face Cam").to_string(),
                                    t!("Close-up camera facing the center umamusume"),
                                ),
                                (
                                    UnityCameraMode::Fov,
                                    t!("👁 FOV").to_string(),
                                    t!("First-person view from the center umamusume"),
                                ),
                                (
                                    UnityCameraMode::Livestream,
                                    t!("🎤 Livestream").to_string(),
                                    t!("Handheld livestream style camera moving around the stage"),
                                ),
                            ];

                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                                for (mode, label, tooltip) in &camera_options {
                                    let is_active = current_camera == *mode;
                                    let btn = egui::Button::new(
                                        RichText::new(label)
                                            .size(11.5)
                                            .color(if is_active { p.on_accent } else { p.text }),
                                    )
                                    .fill(if is_active { p.accent } else { p.raised })
                                    .stroke(Stroke::new(1.0, if is_active { p.accent } else { p.border }))
                                    .corner_radius(CornerRadius::same(6));

                                    if ui.add(btn).on_hover_text(*tooltip).clicked() && !is_active {
                                        unity.send_camera(*mode);
                                    }
                                }
                            });

                            if current_camera == UnityCameraMode::Face {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(t!("Face Dist:")).size(11.5).color(p.weak));
                                    let mut fov_dist = unity.fov_dist;
                                    let slider = egui::Slider::new(&mut fov_dist, 0.25..=2.00)
                                        .step_by(0.05)
                                        .suffix("m");
                                    if ui
                                        .add(slider)
                                        .on_hover_text(t!("Adjust Face Cam distance from face (0.25m – 2.00m)"))
                                        .changed()
                                    {
                                        unity.set_fov_dist(fov_dist);
                                    }
                                });
                            }

                            if current_camera == UnityCameraMode::Free {
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(t!("WASD: Move | Mouse: Look | Q/E: Up/Down | Shift: Fast"))
                                            .size(11.0)
                                            .color(p.weak),
                                    );
                                });
                            }
                        });

                        ui.add_space(6.0);

                        // 4. Stage Effects & Facial Expressions
                        card(ui, |ui| {
                            ui.label(
                                RichText::new(t!("✨ STAGE EFFECTS & FACIAL EXPRESSIONS"))
                                    .size(11.0)
                                    .color(p.weak)
                                    .strong(),
                            );
                            ui.add_space(4.0);

                            ui.horizontal_wrapped(|ui| {
                                let mut face = unity.face();
                                if ui
                                    .checkbox(&mut face, t!("😊 Facial expressions"))
                                    .on_hover_text(t!("Toggle facial animation and lipsync"))
                                    .changed()
                                {
                                    unity.send_fx_face(face);
                                }

                                let mut fx = unity.fx();
                                let mut fx_changed = false;

                                if ui
                                    .checkbox(&mut fx.cyalume, t!("🔦 Cyalume"))
                                    .on_hover_text(t!("Audience penlight wall changing colors with the song"))
                                    .changed()
                                {
                                    fx_changed = true;
                                }
                                if ui
                                    .checkbox(&mut fx.monitor, t!("📺 Monitors"))
                                    .on_hover_text(t!("Stage LED monitor screens"))
                                    .changed()
                                {
                                    fx_changed = true;
                                }
                                if ui
                                    .checkbox(&mut fx.laser, t!("⚡ Lasers"))
                                    .on_hover_text(t!("Stage laser show"))
                                    .changed()
                                {
                                    fx_changed = true;
                                }
                                if ui
                                    .checkbox(&mut fx.stage, t!("💡 Stage lights"))
                                    .on_hover_text(t!("Main stage spotlight rig"))
                                    .changed()
                                {
                                    fx_changed = true;
                                }

                                if fx_changed {
                                    unity.send_fx(fx);
                                }
                            });
                        });

                        ui.add_space(6.0);

                        // 5. Color Filters & Brightness
                        card(ui, |ui| {
                            ui.label(
                                RichText::new(t!("🎨 COLOR & BRIGHTNESS"))
                                    .size(11.0)
                                    .color(p.weak)
                                    .strong(),
                            );
                            ui.add_space(4.0);

                            let current_filter = unity.color_filter();

                            ui.horizontal_wrapped(|ui| {
                                for filter in UnityColorFilter::ALL {
                                    let is_active = current_filter == filter;
                                    let btn = egui::Button::new(
                                        RichText::new(filter.label())
                                            .size(11.5)
                                            .color(if is_active { p.on_accent } else { p.text }),
                                    )
                                    .fill(if is_active { p.accent } else { p.raised })
                                    .stroke(Stroke::new(1.0, if is_active { p.accent } else { p.border }))
                                    .corner_radius(CornerRadius::same(6));

                                    if ui.add(btn).on_hover_text(filter.tooltip()).clicked() {
                                        unity.set_color_filter(filter);
                                    }
                                }
                            });

                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(4.0);

                            ui.horizontal(|ui| {
                                ui.label(RichText::new(t!("🔆 Brightness")).size(11.5).color(p.weak));
                                let mut brightness = unity.brightness;
                                let slider = egui::Slider::new(&mut brightness, -1.0..=1.0)
                                    .step_by(0.05)
                                    .custom_formatter(|v, _| format!("{:+.2} EV", v));
                                let resp = ui
                                    .add(slider)
                                    .on_hover_text(t!(
                                        "Live 3D brightness offset in EV, layered on top of the color filter (-1.0 EV – +1.0 EV)"
                                    ));
                                if resp.changed() {
                                    unity.set_brightness(brightness);
                                }
                                if resp.drag_stopped() || (resp.clicked() && resp.changed()) {
                                    unity.persist_brightness();
                                }
                                if ui
                                    .button(RichText::new("↺").size(12.0).color(p.weak))
                                    .on_hover_text(t!("Reset brightness to 0 EV"))
                                    .clicked()
                                {
                                    unity.reset_brightness();
                                }
                            });

                            ui.add_space(3.0);

                            ui.horizontal(|ui| {
                                ui.label(RichText::new(t!("🌈 Saturation")).size(11.5).color(p.weak));
                                let mut saturation = unity.saturation;
                                let slider = egui::Slider::new(&mut saturation, -100.0..=100.0)
                                    .step_by(5.0)
                                    .custom_formatter(|v, _| {
                                        if v.abs() < 0.1 {
                                            "0".to_string()
                                        } else {
                                            format!("{:+.0}", v)
                                        }
                                    });
                                let resp = ui
                                    .add(slider)
                                    .on_hover_text(t!(
                                        "Color saturation offset (-100 – +100)"
                                    ));
                                if resp.changed() {
                                    unity.set_saturation(saturation);
                                }
                                if resp.drag_stopped() || (resp.clicked() && resp.changed()) {
                                    unity.persist_saturation();
                                }
                                if ui
                                    .button(RichText::new("↺").size(12.0).color(p.weak))
                                    .on_hover_text(t!("Reset saturation to 0"))
                                    .clicked()
                                {
                                    unity.reset_saturation();
                                }
                            });

                            ui.add_space(3.0);

                            ui.horizontal(|ui| {
                                ui.label(RichText::new(t!("✨ Glow (Bloom)")).size(11.5).color(p.weak));
                                let mut bloom_rate = unity.bloom_rate;
                                let slider = egui::Slider::new(&mut bloom_rate, 0.0..=2.0)
                                    .step_by(0.05)
                                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0));
                                let resp = ui
                                    .add(slider)
                                    .on_hover_text(t!(
                                        "Overall glow/bloom intensity multiplier (0% – 200%)"
                                    ));
                                if resp.changed() {
                                    unity.set_bloom_rate(bloom_rate);
                                }
                                if resp.drag_stopped() || (resp.clicked() && resp.changed()) {
                                    unity.persist_bloom_rate();
                                }
                                if ui
                                    .button(RichText::new("↺").size(12.0).color(p.weak))
                                    .on_hover_text(t!("Reset glow to 100%"))
                                    .clicked()
                                {
                                    unity.reset_bloom_rate();
                                }
                            });

                            ui.add_space(3.0);

                            ui.horizontal(|ui| {
                                ui.label(RichText::new(t!("🎨 Color depth")).size(11.5).color(p.weak));
                                let mut color_depth = unity.color_depth;
                                let slider = egui::Slider::new(&mut color_depth, -100.0..=100.0)
                                    .step_by(5.0)
                                    .custom_formatter(|v, _| {
                                        if v.abs() < 0.1 {
                                            "0".to_string()
                                        } else {
                                            format!("{:+.0}", v)
                                        }
                                    });
                                let resp = ui
                                    .add(slider)
                                    .on_hover_text(t!(
                                        "Scene color depth and contrast offset (-100 – +100)"
                                    ));
                                if resp.changed() {
                                    unity.set_color_depth(color_depth);
                                }
                                if resp.drag_stopped() || (resp.clicked() && resp.changed()) {
                                    unity.persist_color_depth();
                                }
                                if ui
                                    .button(RichText::new("↺").size(12.0).color(p.weak))
                                    .on_hover_text(t!("Reset color depth to 0"))
                                    .clicked()
                                {
                                    unity.reset_color_depth();
                                }
                            });
                        });

                        ui.add_space(6.0);

                        // 6. Anti-Aliasing
                        card(ui, |ui| {
                            ui.label(
                                RichText::new(t!("🛡 ANTI-ALIASING"))
                                    .size(11.0)
                                    .color(p.weak)
                                    .strong(),
                            );
                            ui.add_space(4.0);

                            let card_w = ui.available_width();
                            msaa_row(ui, unity);
                            ui.add_space(4.0);
                            strength_row(ui, unity, StrengthFx::Smaa, card_w);
                            ui.add_space(3.0);
                            strength_row(ui, unity, StrengthFx::Fxaa, card_w);

                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(t!(
                                    "SMAA and FXAA stack with MSAA and stay OFF by default, so the JP rendering is unchanged until you switch them on."
                                ))
                                .size(10.5)
                                .color(p.weak),
                            );
                        });

                        ui.add_space(6.0);

                        // 7. Reflections & Lighting
                        card(ui, |ui| {
                            ui.label(
                                RichText::new(t!("✨ REFLECTIONS & LIGHTING (URP)"))
                                    .size(11.0)
                                    .color(p.weak)
                                    .strong(),
                            );
                            ui.add_space(4.0);

                            let card_w = ui.available_width();
                            strength_row(ui, unity, StrengthFx::PlanarReflection, card_w);
                            ui.add_space(3.0);
                            strength_row(ui, unity, StrengthFx::Ssgi, card_w);
                            ui.add_space(3.0);
                            strength_row(ui, unity, StrengthFx::Ssao, card_w);

                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(t!(
                                    "All three are OFF by default and only affect the Live 3D camera, never Race 3D or the monitor cameras."
                                ))
                                .size(10.5)
                                .color(p.weak),
                            );
                        });

                        ui.add_space(6.0);

                        // 8. Framerate & Screenshots
                        card(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(t!("Frame rate:")).size(11.5).color(p.weak));
                                let mut current_fps = unity.fps;
                                let fps_options = [
                                    (30u32, "30 FPS".to_string(), t!("Limit rendering to 30 FPS")),
                                    (60u32, "60 FPS".to_string(), t!("Limit rendering to 60 FPS")),
                                    (120u32, "120 FPS".to_string(), t!("Limit rendering to 120 FPS")),
                                ];
                                segmented(ui, &mut current_fps, &fps_options);
                                if current_fps != unity.fps {
                                    unity.set_fps(current_fps);
                                }
                            });

                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(4.0);

                            ui.horizontal(|ui| {
                                ui.label(RichText::new(t!("Resolution:")).size(11.5).color(p.weak));
                                let current_res = unity.resolution();
                                let selected_text = match unity.active_render_size() {
                                    Some((w, h)) => {
                                        format!("{} ({w}×{h})", t!(current_res.label()))
                                    }
                                    None => t!(current_res.label()).to_string(),
                                };
                                let mut picked_res = current_res;
                                egui::ComboBox::from_id_salt("live_popup_resolution_combo")
                                    .selected_text(RichText::new(selected_text).size(11.5))
                                    .width(230.0)
                                    .show_ui(ui, |ui| {
                                        for preset in UnityResolutionPreset::ALL {
                                            if ui
                                                .selectable_label(
                                                    picked_res == preset,
                                                    t!(preset.label()),
                                                )
                                                .clicked()
                                            {
                                                picked_res = preset;
                                            }
                                        }
                                    })
                                    .response
                                    .on_hover_text(t!(
                                        "Change the Live 3D window render resolution"
                                    ));
                                if picked_res != current_res {
                                    unity.set_resolution(picked_res);
                                }
                            });

                            ui.add_space(6.0);
                            ui.separator();
                            ui.add_space(4.0);

                            ui.horizontal(|ui| {
                                if ui
                                    .button(RichText::new(t!("📸 Screenshot")).size(12.0).color(p.accent))
                                    .on_hover_text(t!("Capture a high-quality PNG screenshot of the 3D stage"))
                                    .clicked()
                                {
                                    do_screenshot = Some(live_tab.screenshot_scale);
                                }

                                for s in [1u32, 2u32] {
                                    let is_active = live_tab.screenshot_scale == s;
                                    let btn = egui::Button::new(
                                        RichText::new(format!("{s}x"))
                                            .size(11.0)
                                            .color(if is_active { p.accent } else { p.weak }),
                                    )
                                    .fill(if is_active {
                                        p.accent.gamma_multiply(0.18)
                                    } else {
                                        Color32::TRANSPARENT
                                    });
                                    if ui
                                        .add(btn)
                                        .on_hover_text(tf!("Supersampling scale {}x", s))
                                        .clicked()
                                    {
                                        live_tab.screenshot_scale = s;
                                        crate::settings::set("gamelive_screenshot_scale", serde_json::json!(s));
                                        crate::gamelive::sync_unity_shared_config(live_tab.screenshot_dir.as_deref(), s);
                                    }
                                }

                                if ui
                                    .button(RichText::new(t!("📁 Folder")).size(11.5).color(p.text))
                                    .on_hover_text(t!("Open screenshots folder in Windows Explorer"))
                                    .clicked()
                                {
                                    do_open_folder = true;
                                }
                            });
                        });

                        ui.add_space(6.0);

                        // 9. Video Recording
                        card(ui, |ui| {
                            ui.label(
                                RichText::new(t!("🎬 VIDEO RECORDING"))
                                    .size(11.0)
                                    .color(p.weak)
                                    .strong(),
                            );
                            ui.add_space(4.0);
                            crate::gamelive::recording_ui::video_params_card_body(
                                ui,
                                unity,
                                &mut live_tab.recording,
                                loaded.map(|l| l.music_id),
                            );
                        });

                        ui.add_space(6.0);

                        // 10. Subtitles & Font
                        let sub_music_id = loaded.map_or(0, |l| l.music_id as i32);
                        let sub_duration_ms = loaded.map(|l| (l.duration_secs * 1000.0) as u32);
                        card(ui, |ui| {
                            ui.label(
                                RichText::new(t!("📝 SUBTITLES & FONT"))
                                    .size(11.0)
                                    .color(p.weak)
                                    .strong(),
                            );
                            ui.add_space(4.0);
                            crate::gamelive::subtitle_ui::subtitle_card_body(
                                ui,
                                &mut live_tab.subtitles,
                                unity,
                                gameaudio,
                                sub_music_id,
                                sub_duration_ms,
                            );
                        });

                        // 7. Real-time Live Subtitle Display
                        let music_id = loaded.map_or(0, |l| l.music_id);
                        let state = unity.display_state();
                        let pos_ms = state.as_ref().map_or(0, |s| (s.pos_secs * 1000.0) as u32);
                        // A custom subtitle track on stage wins over the game lyric stream.
                        let custom_lyric = live_tab.subtitles.preview_text(pos_ms);
                        let current_lyric = custom_lyric.or_else(|| {
                            gameaudio
                                .current_live_score
                                .as_ref()
                                .filter(|s| s.music_id == music_id as i32)
                                .and_then(|score| {
                                    let idx = score.lyrics_index_at(pos_ms)?;
                                    score.lyrics.get(idx).map(|t| t.text.as_str())
                                })
                        });

                        if let Some(lyric_text) = current_lyric {
                            ui.add_space(6.0);
                            egui::Frame::new()
                                .fill(p.accent.gamma_multiply(0.10))
                                .stroke(Stroke::new(1.0, p.accent.gamma_multiply(0.35)))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.vertical_centered(|ui| {
                                        ui.label(
                                            RichText::new(format!("♪ {lyric_text} ♪"))
                                                .size(13.0)
                                                .color(p.accent)
                                                .strong(),
                                        );
                                    });
                                });
                        }
                    });
                });
        });

        self.scrub_secs = scrub_secs;

        // Process side-effects outside the viewport closure
        if devtools_open_requested {
            self.devtools_open_requested = true;
        }

        if close_requested {
            // Closing the window (X) ends the live session, same as ⏹ Close Live.
            do_stop_live = true;
        }

        if toggle_always_on_top {
            self.always_on_top = !self.always_on_top;
            ctx.send_viewport_cmd_to(
                viewport_id,
                egui::ViewportCommand::WindowLevel(if self.always_on_top {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                }),
            );
        }

        if do_apply_lineup {
            if let Some(l) = loaded {
                let region = match gameaudio.active_region {
                    crate::gameaudio::GameRegion::Global => "Global",
                    crate::gameaudio::GameRegion::Jp => "Jp",
                };
                let _ = unity.send(serde_json::json!({
                    "cmd": "set_lineup",
                    "slots": live_tab.lineup.unity_slots(),
                }));
                let _ = unity.send(serde_json::json!({
                    "cmd": "load_song",
                    "music_id": l.music_id,
                    "region": region,
                }));
            }
        }

        if do_stop_live {
            unity.shutdown();
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
            self.reset();
        }

        if let Some((cmd, secs)) = send_cmd {
            unity.send_transport(cmd, secs);
        }

        if let Some(scale) = do_screenshot {
            if let Some(l) = loaded {
                let dir =
                    crate::gamelive::resolve_screenshot_dir(live_tab.screenshot_dir.as_deref());
                let filename =
                    crate::gamelive::screenshot::generate_screenshot_filename(l.music_id as i32);
                let output_path = dir.join(filename);
                unity.send_screenshot(&output_path, scale);
            }
        }

        if do_open_folder {
            let _ = crate::gamelive::open_screenshot_dir(live_tab.screenshot_dir.as_deref());
        }
    }
}
