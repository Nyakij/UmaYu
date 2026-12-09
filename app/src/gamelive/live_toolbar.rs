//! Compact floating toolbar viewport for the running UmaYuLive 3D concert.
//!
//! A small always-on-top desktop window that auto-opens with the live session and packs
//! the basic controls in two rows: a video-player style seek bar with play/pause and a
//! time readout, plus quick toggles for the 3D lyrics, the Game | Custom custom-subtitle
//! pill (only drawn while the loaded song has a subtitle file), the Live 3D control popup
//! (the only place to bring it back after hiding it from here) and the DevTools window (only
//! rendered when DevTools is enabled in Settings), and an FPS selector. Closing it (X)
//! ends the live session, consistent with the Live 3D control popup.

use eframe::egui::{
    self, Align, Color32, CornerRadius, Margin, RichText, Sense, Stroke, pos2, vec2,
};

use crate::gamelive::playback::format_time_display;
use crate::gamelive::unity_bridge::UnityBridge;
use crate::gamelive::{LiveControlPopupPlugin, LiveDevToolsPlugin};
use crate::theme::pal;
use crate::ui_util::{badge, segmented, semibold};
use crate::window_layout::{LIVE_TOOLBAR_DEFAULT_LOGICAL, WindowPlacement};

/// Manages the compact Live toolbar window plug-in.
pub struct LiveToolbarPlugin {
    /// Whether the toolbar window is open.
    pub is_open: bool,
    /// Remembers the last loaded music_id to detect song changes.
    last_music_id: Option<i64>,
    /// Active scrub position while the user drags the seek bar (snap 1 s on release).
    scrub_secs: Option<f64>,
    /// Whether to bring the toolbar to front on the next frame.
    bring_to_front: bool,
    /// Whether Unity had a song loaded in the previous frame.
    was_loaded: bool,
    /// Last logical placement applied to the viewport, so a new plan repositions the open
    /// window exactly once instead of fighting a manual drag.
    last_placement: Option<(egui::Pos2, egui::Vec2)>,
}

impl Default for LiveToolbarPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveToolbarPlugin {
    /// Creates a new plug-in instance.
    pub fn new() -> Self {
        Self {
            is_open: false,
            last_music_id: None,
            scrub_secs: None,
            bring_to_front: false,
            was_loaded: false,
            last_placement: None,
        }
    }

    /// Resets the toolbar state so it can reopen freshly for a new Live session.
    pub fn reset(&mut self) {
        self.is_open = false;
        self.last_music_id = None;
        self.scrub_secs = None;
        self.bring_to_front = false;
        self.was_loaded = false;
        self.last_placement = None;
    }

    /// Renders and updates the compact toolbar window via egui Multi-Viewport.
    /// Call this on every UI frame from `App::frame`, after the popup/devtools plugins'
    /// `update` so it reads their freshest state.
    pub fn update(
        &mut self,
        ctx: &egui::Context,
        live_tab: &mut crate::tab_live::LiveTabState,
        unity: &mut UnityBridge,
        catalog: &crate::gamelive::LiveCatalog,
        live_popup: &mut LiveControlPopupPlugin,
        devtools: &mut LiveDevToolsPlugin,
        placement: Option<WindowPlacement>,
    ) {
        let unity_active = unity.is_active();
        let loaded = unity.last_loaded;
        let viewport_id = egui::ViewportId::from_hash_of("umayu_live_toolbar_viewport");

        // Automatically close the toolbar when the live session ends.
        if !unity_active {
            if self.is_open {
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
                self.is_open = false;
            }
            self.last_music_id = None;
            self.scrub_secs = None;
            self.was_loaded = false;
            self.bring_to_front = false;
            self.last_placement = None;
            return;
        }

        // Auto-open with the session; the only exit is ending the session itself (X).
        if !self.is_open {
            self.is_open = true;
            self.bring_to_front = true;
        }

        // Song change: re-front the toolbar and drop any stale scrub latch.
        let is_loaded = loaded.is_some();
        let just_loaded = is_loaded && !self.was_loaded;
        self.was_loaded = is_loaded;

        if let Some(l) = loaded {
            if self.last_music_id != Some(l.music_id) {
                self.last_music_id = Some(l.music_id);
                self.bring_to_front = true;
                self.scrub_secs = None;
            }
        }

        if just_loaded {
            // Unity just revealed its window and stole focus; bring the toolbar back on top.
            self.bring_to_front = true;
        }

        let dur = loaded.map_or(0.0, |l| l.duration_secs);
        let title = match loaded {
            Some(l) => {
                let song_title = catalog
                    .song(l.music_id as i32)
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| format!("Live #{}", l.music_id));
                format!("UmaYu Live — {song_title}")
            }
            None => t!("UmaYu Live").to_string(),
        };

        let (pos, size) = placement.map_or(
            (
                None,
                egui::vec2(
                    LIVE_TOOLBAR_DEFAULT_LOGICAL.0,
                    LIVE_TOOLBAR_DEFAULT_LOGICAL.1,
                ),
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
            .with_min_inner_size([420.0, 76.0])
            .with_always_on_top();
        if let Some(pos) = pos {
            builder = builder.with_position(pos);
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

        let do_front_now = self.bring_to_front;
        if self.bring_to_front {
            self.bring_to_front = false;
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd_to(
                viewport_id,
                egui::ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop),
            );
            // No `ViewportCommand::Focus` here: the toolbar re-fronts itself automatically when
            // Unity's window reveals or a song loads, and focusing would pull `umayu.exe` back
            // over `UmaYuLive.exe` — the very window it is supposed to sit on top of.
        }

        let mut close_requested = false;
        let mut send_cmd = None;
        let mut rec_toggle = None;
        let mut do_toggle_popup = false;
        let mut do_toggle_devtools = false;
        let mut scrub_secs = self.scrub_secs;

        ctx.show_viewport_immediate(viewport_id, builder, |ctx, _class| {
            if ctx.input(|i| i.viewport().close_requested()) {
                close_requested = true;
            }
            // Playback keys handled in this window when it holds the keyboard.
            crate::shortcuts::handle_live_3d_toolbar(ctx, unity, live_tab);

            if do_front_now {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
            }

            egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(pal(ctx).bg)
                        .inner_margin(Margin::symmetric(12, 8)),
                )
                .show(ctx, |ui| {
                    let p = pal(ui);

                    // Row 1: song title + #id badge (left) — FPS selector (right).
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            let mut current_fps = unity.fps;
                            let fps_options = [
                                (30u32, "30 FPS".to_string(), t!("Limit rendering to 30 FPS")),
                                (60u32, "60 FPS".to_string(), t!("Limit rendering to 60 FPS")),
                                (
                                    120u32,
                                    "120 FPS".to_string(),
                                    t!("Limit rendering to 120 FPS"),
                                ),
                            ];
                            segmented(ui, &mut current_fps, &fps_options);
                            if current_fps != unity.fps {
                                unity.set_fps(current_fps);
                            }

                            ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                                if let Some(l) = loaded {
                                    let song_title = catalog
                                        .song(l.music_id as i32)
                                        .map(|s| s.title.clone())
                                        .unwrap_or_else(|| format!("Live #{}", l.music_id));
                                    let max_title_chars =
                                        if ui.available_width() > 300.0 { 28 } else { 18 };
                                    let display_title =
                                        crate::ui_util::truncate(&song_title, max_title_chars);
                                    ui.label(semibold(&display_title, 13.5))
                                        .on_hover_text(&song_title);
                                    badge(ui, format!("#{}", l.music_id), p.accent);
                                } else {
                                    ui.label(semibold(t!("UmaYu Live 3D"), 13.5));
                                }
                            });
                        });
                    });

                    ui.add_space(2.0);

                    // Row 2: transport row. Before `evt:loaded` the seek bar, play/pause
                    // and lyric toggles stay locked behind a spinner; the FPS selector
                    // above is already adjustable.
                    ui.horizontal(|ui| {
                        if loaded.is_none() {
                            ui.add_space(2.0);
                            ui.spinner();
                            ui.label(RichText::new(t!("⏳ Loading…")).size(12.0).color(p.weak));
                            return;
                        }
                        // ▶/⏸ round accent button.
                        let state = unity.display_state();
                        let is_playing = state.as_ref().is_some_and(|s| s.playing);
                        let pos = state.as_ref().map_or(0.0, |s| s.pos_secs);
                        let display_pos = scrub_secs.unwrap_or(pos);
                        let play_icon = if is_playing { "⏸" } else { "▶" };
                        let play_btn = egui::Button::new(
                            RichText::new(play_icon)
                                .size(14.0)
                                .strong()
                                .color(p.on_accent),
                        )
                        .fill(p.accent)
                        .min_size(vec2(40.0, 26.0));
                        if ui
                            .add(play_btn)
                            .on_hover_text(if is_playing { t!("Pause") } else { t!("Play") })
                            .clicked()
                        {
                            send_cmd = Some((if is_playing { "pause" } else { "play" }, 0.0));
                        }

                        ui.add_space(2.0);

                        // Video-player style seek bar: thin rounded track, accent trailing
                        // fill up to the play position, round thumb; drag latches against
                        // clock jitter and seeks snapped to 1 s on release, click seeks
                        // straight to the clicked second. Reserve the width of the trailing
                        // widgets (time readout + pills) so the bar doesn't push them out.
                        let bar_h = 18.0;
                        let pill_count = if crate::gamelive::devtools_enabled() {
                            3.0
                        } else {
                            2.0
                        };
                        // The Sub pill only exists while the song has a subtitle file.
                        let sub_pill = if live_tab.subtitles.has_custom_tracks() {
                            34.0
                        } else {
                            0.0
                        };
                        let trailing_reserve = 82.0 + pill_count * 34.0 + 46.0 + sub_pill;
                        let bar_width = (ui.available_width() - trailing_reserve).max(60.0);
                        let (bar_rect, resp) =
                            ui.allocate_exact_size(vec2(bar_width, bar_h), Sense::click_and_drag());
                        let track_h = 5.0;
                        let track_rect = egui::Rect::from_min_max(
                            pos2(bar_rect.left(), bar_rect.center().y - track_h / 2.0),
                            pos2(bar_rect.right(), bar_rect.center().y + track_h / 2.0),
                        );
                        let painter = ui.painter();
                        painter.rect_filled(track_rect, CornerRadius::same(2), p.raised);
                        let frac: f32 = if dur > 0.0 {
                            (display_pos / dur).clamp(0.0, 1.0) as f32
                        } else {
                            0.0
                        };
                        if frac > 0.0 {
                            let fill = egui::Rect::from_min_max(
                                track_rect.min,
                                pos2(
                                    track_rect.left() + frac * track_rect.width(),
                                    track_rect.max.y,
                                ),
                            );
                            painter.rect_filled(fill, CornerRadius::same(2), p.accent);
                        }
                        let thumb_center = pos2(
                            track_rect.left() + frac * track_rect.width(),
                            bar_rect.center().y,
                        );
                        painter.circle_filled(thumb_center, 6.0, Color32::WHITE);
                        painter.circle_stroke(thumb_center, 6.0, Stroke::new(1.5, p.accent));

                        let frac_at = |x: f32| {
                            (((x - track_rect.left()) / track_rect.width()).clamp(0.0, 1.0) as f64)
                                * dur
                        };
                        if resp.drag_stopped() {
                            let target = scrub_secs.unwrap_or(display_pos).round();
                            send_cmd = Some(("seek", target));
                            scrub_secs = None;
                        } else if resp.drag_started() || resp.dragged() {
                            scrub_secs = Some(
                                resp.interact_pointer_pos()
                                    .map(|pp| frac_at(pp.x))
                                    .unwrap_or(display_pos)
                                    .round(),
                            );
                        } else if resp.clicked() {
                            let target = resp
                                .interact_pointer_pos()
                                .map(|pp| frac_at(pp.x))
                                .unwrap_or(display_pos)
                                .round();
                            send_cmd = Some(("seek", target));
                            scrub_secs = None;
                        }

                        let hover_target = scrub_secs.unwrap_or(display_pos).round();
                        resp.on_hover_text(format!(
                            "⏱ {}",
                            format_time_display(hover_target as f32)
                        ));

                        // Time readout.
                        let time_text = format!(
                            "{} / {}",
                            format_time_display(display_pos as f32),
                            format_time_display(dur as f32)
                        );
                        ui.label(RichText::new(time_text).size(11.5).color(
                            if scrub_secs.is_some() {
                                p.accent
                            } else {
                                p.weak
                            },
                        ));

                        // 🎤 lyric toggle pill.
                        let lyrics_on = unity.lyrics_enabled;
                        let lyric_btn =
                            egui::Button::new(RichText::new("🎤").size(12.5).color(if lyrics_on {
                                p.accent
                            } else {
                                p.weak
                            }))
                            .fill(if lyrics_on {
                                p.accent.gamma_multiply(0.18)
                            } else {
                                Color32::TRANSPARENT
                            })
                            .corner_radius(CornerRadius::same(6));
                        if ui
                            .add(lyric_btn)
                            .on_hover_text(t!("Toggle 3D karaoke subtitle lyrics display on stage"))
                            .clicked()
                        {
                            unity.set_lyrics(!lyrics_on);
                        }

                        // Sub pill (Game | Custom): lit while the custom track is on stage;
                        // draws nothing when the song has no subtitle file.
                        crate::gamelive::subtitle_ui::subtitle_pill(
                            ui,
                            &mut live_tab.subtitles,
                            unity,
                        );

                        // ⏺/⏹ video-recording pill: red while a capture runs, with its live
                        // mm:ss readout; disabled when FFmpeg is unavailable.
                        live_tab.recording.ensure_probe();
                        let ready = live_tab.recording.probe.is_ready();
                        if let Some(start) =
                            crate::gamelive::recording_ui::record_pill(ui, &unity.recording, ready)
                        {
                            rec_toggle = Some(start);
                        }

                        // 🎛 popup hide/show pill: lit while the Live 3D control popup is
                        // visible; the only way to bring it back after hiding it from here.
                        let popup_shown = live_popup.is_visible();
                        let popup_btn = egui::Button::new(
                            RichText::new("🎛").size(12.5).color(if popup_shown {
                                p.accent
                            } else {
                                p.weak
                            }),
                        )
                        .fill(if popup_shown {
                            p.accent.gamma_multiply(0.18)
                        } else {
                            Color32::TRANSPARENT
                        })
                        .corner_radius(CornerRadius::same(6));
                        if ui
                            .add(popup_btn)
                            .on_hover_text(t!("Show or hide the Live 3D control window"))
                            .clicked()
                        {
                            do_toggle_popup = true;
                        }

                        // 🛠 DevTools toggle pill, only when enabled in Settings.
                        if crate::gamelive::devtools_enabled() {
                            let dev_shown = devtools.is_open;
                            let dev_btn = egui::Button::new(
                                RichText::new("🛠").size(12.5).color(if dev_shown {
                                    p.warn
                                } else {
                                    p.weak
                                }),
                            )
                            .fill(if dev_shown {
                                p.warn.gamma_multiply(0.12)
                            } else {
                                Color32::TRANSPARENT
                            })
                            .corner_radius(CornerRadius::same(6));
                            if ui
                                .add(dev_btn)
                                .on_hover_text(t!("Show or hide the Live DevTools window"))
                                .clicked()
                            {
                                do_toggle_devtools = true;
                            }
                        }
                    });
                });
        });

        self.scrub_secs = scrub_secs;

        // Process side-effects outside the viewport closure.
        if do_toggle_popup {
            if live_popup.is_visible() {
                live_popup.hide(ctx);
            } else {
                live_popup.show();
            }
        }

        if do_toggle_devtools {
            if devtools.is_open {
                devtools.dismiss(ctx);
            } else {
                devtools.open();
            }
        }

        if close_requested {
            // Closing the toolbar (X) ends the live session, same as the popup's X.
            unity.shutdown();
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
            self.reset();
        }

        if let Some((cmd, secs)) = send_cmd {
            unity.send_transport(cmd, secs);
        }

        if let Some(start) = rec_toggle {
            let music_id = loaded.map_or(0, |l| l.music_id);
            if start {
                let _ = crate::gamelive::recording_ui::start_recording(
                    unity,
                    &mut live_tab.recording,
                    music_id,
                );
            } else {
                crate::gamelive::recording_ui::stop_recording(unity);
            }
        }
    }
}
