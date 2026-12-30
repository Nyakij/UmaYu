//! The Live 3D control dock: a frameless, always-on-top egui viewport that hugs the bottom
//! edge of the UmaYuLive (Unity) window and behaves like a video player's control bar —
//! it reveals when the cursor hovers the bottom band of the Unity window (or the dock
//! itself), and auto-hides when the cursor leaves for a moment or rests still for a while.
//!
//! Body layout (`DOCK_HEIGHT = 182.0` pt, +30% over the original 140 pt):
//! - a slim top transport strip: song info, play/pause, back-to-start, ±1 s, the seek bar,
//!   the time readout, `🎤 Lyrics 3D`, the `📌 Pin` latch, DevTools and `⏹`;
//! - six equal-width, equal-height rounded cells laid out left to right — Camera & FX,
//!   Color & Tone, Anti-Aliasing, Lighting & FX, Display & Capture and Subtitles;
//! - an optional karaoke lyric strip underneath.
//!
//! The dock never steals focus from the Unity window (no Focus command, created inactive)
//! so WASD free-fly and other Unity input keep working.
//!
//! Win32 tracking (cursor, Unity window rect, DPI) lives in `crate::win32`.

use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Margin, RichText, Sense, Stroke, pos2, vec2,
};

use crate::gamelive::LiveCatalog;
use crate::gamelive::graphics_ui::{StrengthFx, compact_segmented, msaa_row, strength_row};
use crate::gamelive::playback::format_time_display;
use crate::gamelive::recording_ui::{
    record_badge, record_toggle_button, start_recording, stop_recording, video_params_compact_row,
};
use crate::gamelive::unity_bridge::{
    UnityBridge, UnityCameraMode, UnityColorFilter, UnityResolutionPreset, UnityWindowMode,
};
use crate::tab_live::LiveTabState;
use crate::theme::pal;
use crate::ui_util::badge;
use crate::win32;

/// The dock's viewport id hash (public so `App` can close it when switching control modes).
pub const VIEWPORT_ID: &str = "umayu_live_dock_viewport";

/// The dock window height in points: the original 140 pt bar expanded by exactly +30%.
pub const DOCK_HEIGHT: f32 = 182.0;

/// Height of the top transport strip, in points.
const TRANSPORT_ROW_HEIGHT: f32 = 22.0;

/// Number of equal-width functional cells in the band.
const CELL_COUNT: usize = 6;

/// Height of the six-cell functional band, in points.
const CELL_HEIGHT: f32 = 132.0;

/// Content height inside a cell: the cell height minus its 5 pt top and bottom margins and
/// the 1 pt stroke the frame paints on each side.
const CELL_INNER_HEIGHT: f32 = CELL_HEIGHT - 12.0;

/// Horizontal padding inside a cell: the 7 pt margin plus the 1 pt stroke, on each side.
const CELL_PADDING: f32 = 8.0;

/// Height of the optional karaoke lyric strip, in points.
const LYRIC_ROW_HEIGHT: f32 = 15.0;

/// Horizontal gap between the six cells, in points.
const CELL_GAP: f32 = 6.0;

/// The narrowest a cell may be drawn before the band scrolls sideways, in points.
const MIN_CELL_WIDTH: f32 = 186.0;

/// Padding inside the dock frame, in points: 12 pt sides, 3 pt top and bottom.
const DOCK_FRAME_MARGIN_X: i8 = 12;
const DOCK_FRAME_MARGIN_Y: i8 = 3;

/// Vertical gap between the transport strip, the cell band and the lyric strip, in points.
const DOCK_ROW_SPACING: f32 = 3.0;

/// Minimum dock width in points when the Unity window is unusually narrow.
pub const DOCK_MIN_WIDTH: f32 = 480.0;

/// Horizontal side margin ratio relative to the Unity client area (0.035 = ~3.5% each side -> ~93% dock width).
const DOCK_SIDE_MARGIN_RATIO: f32 = 0.035;

/// Distance floating above the bottom edge of the client area (points).
const DOCK_BOTTOM_MARGIN: f32 = 16.0;

/// Corner radius in points for both egui frame and Win32 window clipping.
const DOCK_CORNER_RADIUS: f32 = 8.0;

/// How long the cursor may rest outside the reveal band + dock before the dock hides.
const OUT_DELAY: Duration = Duration::from_millis(400);

/// How long without any cursor movement before the dock auto-hides even inside the band.
const IDLE_TIMEOUT: Duration = Duration::from_secs(3);

/// How often the Unity window is re-located while its handle is unknown.
const RESCAN_INTERVAL: Duration = Duration::from_secs(1);

/// Computes the dock's outer position and inner size in logical points from a physical-px
/// `[left, top, right, bottom]` client rectangle and DPI scale `ppp`.
pub(crate) fn dock_rect_pts(client_rect_px: [i32; 4], ppp: f32) -> (egui::Pos2, egui::Vec2) {
    let ppp = ppp.max(0.5);
    let client_w_pts = ((client_rect_px[2] - client_rect_px[0]) as f32 / ppp).max(100.0);
    let dock_w_pts = (client_w_pts * (1.0 - 2.0 * DOCK_SIDE_MARGIN_RATIO))
        .max(DOCK_MIN_WIDTH)
        .min(client_w_pts);
    let dock_x_pts = (client_rect_px[0] as f32 / ppp) + (client_w_pts - dock_w_pts) / 2.0;
    let dock_y_pts = (client_rect_px[3] as f32 / ppp) - DOCK_HEIGHT - DOCK_BOTTOM_MARGIN;
    (pos2(dock_x_pts, dock_y_pts), vec2(dock_w_pts, DOCK_HEIGHT))
}

/// The equal width every one of the six cells gets from the band's available inner width.
pub(crate) fn cell_width_pts(avail_width: f32) -> f32 {
    ((avail_width - (CELL_COUNT - 1) as f32 * CELL_GAP) / CELL_COUNT as f32).max(MIN_CELL_WIDTH)
}

/// Whether the six minimum-width cells no longer fit, so the band scrolls sideways instead
/// of clipping the last cell.
pub(crate) fn cells_need_scroll(avail_width: f32) -> bool {
    CELL_COUNT as f32 * MIN_CELL_WIDTH + (CELL_COUNT - 1) as f32 * CELL_GAP > avail_width + 0.5
}

/// Maximum character count for the song title in the transport strip given its width.
pub(crate) fn title_char_limit(avail_width: f32) -> usize {
    if avail_width >= 1350.0 {
        34
    } else if avail_width >= 1050.0 {
        24
    } else if avail_width >= 820.0 {
        16
    } else if avail_width >= 680.0 {
        10
    } else {
        0
    }
}

/// Whether the transport strip can spell the `🎤 Lyrics 3D` toggle out instead of the icon.
pub(crate) fn lyrics_label_limit(avail_width: f32) -> bool {
    avail_width >= 1150.0
}

/// Whether the transport strip can spell the `📌 Pin` / `📌 Auto` latch out.
pub(crate) fn pin_label_limit(avail_width: f32) -> bool {
    avail_width >= 1080.0
}

/// Descriptor for a color-tuning slider row item, shared across all 4 adjustments.
struct ColorSliderSpec {
    label: &'static str,
    compact_label: &'static str,
    tooltip: &'static str,
    reset_tooltip: &'static str,
    range: std::ops::RangeInclusive<f32>,
    step: f64,
    value: f32,
    formatter: fn(f64, std::ops::RangeInclusive<usize>) -> String,
}

/// Manages the Live 3D control dock plug-in.
pub struct LiveDockPlugin {
    /// Whether the dock is armed for the current live session (a session is active and the
    /// control mode is `dock`); the viewport is rendered (possibly hidden) while armed.
    pub is_open: bool,
    /// Whether the dock window is currently revealed on top of the Unity window's bottom.
    pub revealed: bool,
    /// Cached Unity window handle, re-located by exact title/pid when it goes stale.
    hwnd: Option<win32::Hwnd>,
    /// When the Unity window was last re-located (rescan throttle).
    last_scan: Instant,
    /// Last cursor position seen (physical screen px), for movement/idle detection.
    last_cursor: Option<(i32, i32)>,
    /// When the cursor was last seen moving (or a scrub drag was in progress).
    last_activity: Instant,
    /// When the cursor was last seen inside the reveal band or over the dock.
    last_inside: Instant,
    /// Whether the dock was hidden by the 3 s idle rule (only cursor movement re-reveals).
    idle_hidden: bool,
    /// Active scrub position while the user drags the seek bar (snap 1 s on release).
    scrub_secs: Option<f64>,
    /// Whether a dock widget was hovered or dragged on the last frame (auto-hide is paused).
    interacting: bool,
    /// Whether the user pinned the dock so it stays revealed instead of auto-hiding.
    pinned: bool,
    /// Whether the dock OS window was visible in the previous frame.
    was_visible: bool,
    /// Whether to re-show the dock on the next frame after a song change re-fronts it.
    bring_to_front: bool,
    /// Whether Unity had a song loaded in the previous frame.
    was_loaded: bool,
    /// Set when the user clicks the 🛠 button; consumed by `App` to open the DevTools popup.
    devtools_open_requested: bool,
    /// Handle to the dock's own viewport window, found via title & pid to apply Win32 glass/corners.
    dock_hwnd: Option<win32::Hwnd>,
    /// Last pixel dimensions `(w_px, h_px)` for which Win32 glass & corners were applied.
    last_dock_size: Option<(i32, i32)>,
    /// Last target position and size sent to the viewport, to avoid redundant command spam.
    last_rect_pts: Option<(egui::Pos2, egui::Vec2)>,
    /// Last physical rect applied with `SetWindowPos` on a mixed-DPI monitor, to avoid spam.
    last_outer_px: Option<[i32; 4]>,
}

impl Default for LiveDockPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveDockPlugin {
    /// Creates a new plug-in instance.
    pub fn new() -> Self {
        Self {
            is_open: false,
            revealed: false,
            hwnd: None,
            last_scan: Instant::now(),
            last_cursor: None,
            last_activity: Instant::now(),
            last_inside: Instant::now(),
            idle_hidden: false,
            scrub_secs: None,
            interacting: false,
            pinned: false,
            was_visible: false,
            bring_to_front: false,
            was_loaded: false,
            devtools_open_requested: false,
            dock_hwnd: None,
            last_dock_size: None,
            last_rect_pts: None,
            last_outer_px: None,
        }
    }

    /// Resets the dock state so it can arm freshly for a new Live session.
    pub fn reset(&mut self) {
        self.is_open = false;
        self.revealed = false;
        self.hwnd = None;
        self.last_scan = Instant::now();
        self.last_cursor = None;
        self.last_activity = Instant::now();
        self.last_inside = Instant::now();
        self.idle_hidden = false;
        self.scrub_secs = None;
        self.interacting = false;
        self.pinned = false;
        self.was_visible = false;
        self.bring_to_front = false;
        self.was_loaded = false;
        self.devtools_open_requested = false;
        self.dock_hwnd = None;
        self.last_dock_size = None;
        self.last_rect_pts = None;
        self.last_outer_px = None;
    }

    /// Consumes the pending 🛠 request to open the Live DevTools popup, if any.
    pub fn take_devtools_open_request(&mut self) -> bool {
        std::mem::take(&mut self.devtools_open_requested)
    }

    /// Whether the user is currently dragging the seek bar (the dock must not auto-hide).
    pub fn is_scrubbing(&self) -> bool {
        self.scrub_secs.is_some()
    }

    /// Renders and updates the Live 3D control dock via egui Multi-Viewport.
    /// Call this on every UI frame from `App::frame` while the control mode is `dock`.
    pub fn update(
        &mut self,
        ctx: &egui::Context,
        live_tab: &mut LiveTabState,
        unity: &mut UnityBridge,
        catalog: &LiveCatalog,
        gameaudio: &crate::gameaudio::GameAudioState,
    ) {
        let viewport_id = egui::ViewportId::from_hash_of(VIEWPORT_ID);

        // Automatically disarm and close the dock when the live session ends.
        if !unity.is_active() {
            if self.is_open {
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
                self.is_open = false;
                self.revealed = false;
                self.hwnd = None;
                self.scrub_secs = None;
                self.was_loaded = false;
                self.bring_to_front = false;
                self.devtools_open_requested = false;
                self.dock_hwnd = None;
                self.last_dock_size = None;
            }
            return;
        }

        // Armed while the session runs; the viewport renders (hidden or revealed).
        self.is_open = true;
        let loaded = unity.last_loaded;

        // --- Unity window tracking ---
        let mut lost = false;
        if let Some(h) = self.hwnd {
            if !win32::is_window(h) {
                self.hwnd = None;
                lost = true;
            }
        }
        if self.hwnd.is_none() && self.last_scan.elapsed() >= RESCAN_INTERVAL {
            self.hwnd = win32::find_window(unity.child_pid(), "UmaYu Live");
            // Unity preloads the window with `LWA_ALPHA = 0` and tool-window styles, so a dock
            // that latches on now would hug an invisible surface. Wait for the real reveal, the
            // same way the Race 3D dock does.
            if self.hwnd.is_some_and(|h| !win32::is_window_revealed(h)) {
                self.hwnd = None;
            }
            self.last_scan = Instant::now();
        }
        if lost {
            // The Unity window was closed externally: end the session like Stop does.
            unity.shutdown();
            return;
        }

        let rect = self
            .hwnd
            .and_then(win32::window_client_rect_screen)
            .or_else(|| self.hwnd.and_then(win32::window_rect));
        let iconic = self.hwnd.is_some_and(win32::is_iconic);
        if self.hwnd.is_none() || iconic {
            // Minimized or not yet located: keep armed but fully hidden.
            if self.revealed {
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Visible(false));
            }
            self.revealed = false;
            self.was_loaded = false;
            self.scrub_secs = None;
            return;
        }
        let Some(r) = rect else {
            return;
        };

        // --- Cursor, movement and reveal/hide rules ---
        let now = Instant::now();
        let cursor = win32::cursor_pos();
        let moved = cursor.is_some() && cursor != self.last_cursor;
        if moved {
            self.last_activity = now;
            self.idle_hidden = false;
        }
        self.last_cursor = cursor;

        // The dock hugs the Unity window, so its geometry converts with that window's own
        // per-monitor DPI: the root `pixels_per_point()` is the app window's scale factor and is
        // a few pixels wrong whenever the stage sits on a mixed-DPI monitor.
        let ppp = self
            .hwnd
            .map_or_else(|| ctx.pixels_per_point(), win32::dpi_scale)
            .max(0.5);
        let (pos_pts, size_pts) = dock_rect_pts(r, ppp);

        let dock_top_px = (pos_pts.y * ppp) as i32;
        let band = [
            r[0],
            dock_top_px.min(r[3] - win32::REVEAL_BAND_PX),
            r[2],
            r[3],
        ];
        let inside = cursor.is_some_and(|c| in_rect(c, band));
        if inside {
            self.last_inside = now;
            if !self.idle_hidden {
                self.revealed = true;
            }
        }
        let scrubbing = self.scrub_secs.is_some();
        let interacting = self.interacting;
        if scrubbing || interacting {
            self.last_activity = now;
        }
        let idle = now.duration_since(self.last_activity) > IDLE_TIMEOUT;
        let away = now.duration_since(self.last_inside) > OUT_DELAY;
        if self.pinned {
            // The pinned latch keeps the dock on screen while the user tunes colors or reads
            // the lyrics; it still never takes keyboard focus from the 3D view.
            self.revealed = true;
            self.idle_hidden = false;
        } else if self.revealed && !(scrubbing || interacting) && (idle || away) {
            self.revealed = false;
            self.idle_hidden = idle && !away;
        }

        // A song that just finished loading re-fronts the dock (it stays revealed only if
        // the cursor is still in the reveal zone).
        let is_loaded = loaded.is_some();
        let just_loaded = is_loaded && !self.was_loaded;
        self.was_loaded = is_loaded;
        if just_loaded {
            self.bring_to_front = true;
            self.scrub_secs = None;
        }
        let dur = loaded.map_or(0.0, |l| l.duration_secs);
        let music_id = loaded.map_or(0, |l| l.music_id as i32);
        let duration_ms = loaded.map(|l| (l.duration_secs * 1000.0) as u32);

        // --- Desired dock rect in points, inset and floating above the Unity client bottom edge ---
        let mut builder = egui::ViewportBuilder::default()
            .with_title("UmaYu Live Dock")
            .with_decorations(false)
            .with_transparent(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_active(false)
            .with_position(pos_pts)
            .with_inner_size(size_pts)
            .with_min_inner_size([DOCK_MIN_WIDTH, DOCK_HEIGHT]);
        if let Some(icon) = crate::window_icon() {
            builder = builder.with_icon(icon);
        }

        // OS visibility transitions only (never Focus — Unity keeps its input focus).
        if self.revealed && !self.was_visible {
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd_to(
                viewport_id,
                egui::ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop),
            );
        } else if !self.revealed && self.was_visible {
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Visible(false));
        }
        self.was_visible = self.revealed;
        if self.bring_to_front {
            self.bring_to_front = false;
            if self.revealed {
                ctx.send_viewport_cmd_to(
                    viewport_id,
                    egui::ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnTop),
                );
            }
        }

        // Keep dock position and size in sync when the host window is moved or resized
        if self.revealed && self.last_rect_pts != Some((pos_pts, size_pts)) {
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::OuterPosition(pos_pts));
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::InnerSize(size_pts));
            self.last_rect_pts = Some((pos_pts, size_pts));
        }

        // Apply Win32 DWM rounded corners & layered window alpha to the dock HWND
        if self.revealed {
            if self.dock_hwnd.is_none() || !self.dock_hwnd.is_some_and(win32::is_window) {
                self.dock_hwnd = win32::find_window(Some(std::process::id()), "UmaYu Live Dock");
            }
            if let Some(dock_h) = self.dock_hwnd {
                // Glass and corners are measured on the dock's own window, so they follow its
                // per-monitor DPI rather than the Unity window's.
                let dock_dpi = win32::dpi_scale(dock_h);
                let w_px = (size_pts.x * dock_dpi).round() as i32;
                let h_px = (size_pts.y * dock_dpi).round() as i32;
                let radius_px = (DOCK_CORNER_RADIUS * dock_dpi).round() as i32;
                // Mixed DPI: `OuterPosition`/`InnerSize` travel in the app's logical points, so
                // on a monitor with a different scale they land a few pixels off. Place the dock
                // with exact physical pixels instead, straight from the Unity client rect.
                if (dock_dpi - ctx.pixels_per_point()).abs() > 0.01 {
                    let left = (pos_pts.x * ppp).round() as i32;
                    let top = (pos_pts.y * ppp).round() as i32;
                    let rect = [
                        left,
                        top,
                        left + (size_pts.x * ppp).round() as i32,
                        top + (size_pts.y * ppp).round() as i32,
                    ];
                    if self.last_outer_px != Some(rect) {
                        win32::set_window_outer_rect(dock_h, rect, false);
                        self.last_outer_px = Some(rect);
                    }
                }
                if self.last_dock_size != Some((w_px, h_px)) {
                    win32::apply_dock_glass_and_corners(dock_h, w_px, h_px, radius_px);
                    self.last_dock_size = Some((w_px, h_px));
                }
            }
        }

        let mut close_requested = false;
        let mut send_cmd = None;
        let mut do_stop_live = false;
        let mut do_apply_lineup = false;
        let mut do_screenshot = None;
        let mut do_open_folder = false;
        let mut devtools_requested = false;
        let mut toggle_pin = false;
        let mut scrub_secs = self.scrub_secs;
        let mut interacting = false;

        ctx.show_viewport_immediate(viewport_id, builder, |ctx, _class| {
            if ctx.input(|i| i.viewport().close_requested()) {
                close_requested = true;
            }
            // Playback keys handled in this window when it holds the keyboard.
            crate::shortcuts::handle_live_3d_viewport(ctx, unity, live_tab);

            let p = crate::theme::palette(ctx.style().visuals.dark_mode);
            let dock_frame = egui::Frame::new()
                .fill(p.bg)
                .stroke(Stroke::new(1.0, p.border.gamma_multiply(0.80)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin {
                    left: DOCK_FRAME_MARGIN_X,
                    right: DOCK_FRAME_MARGIN_X,
                    top: DOCK_FRAME_MARGIN_Y,
                    bottom: DOCK_FRAME_MARGIN_Y,
                });

            egui::CentralPanel::default()
                .frame(dock_frame)
                .show(ctx, |ui| {
                    ui.set_min_size(ui.available_size());
                    ui.spacing_mut().item_spacing = vec2(4.0, DOCK_ROW_SPACING);
                    ui.spacing_mut().button_padding = vec2(6.0, 2.0);
                    ui.spacing_mut().interact_size.y = 20.0;
                    ui.style_mut()
                        .text_styles
                        .insert(egui::TextStyle::Body, egui::FontId::proportional(11.5));
                    ui.style_mut()
                        .text_styles
                        .insert(egui::TextStyle::Button, egui::FontId::proportional(11.0));

                    egui::ScrollArea::vertical()
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            // Transport strip — song info, playback and the seek bar (or the
                            // loading status before `evt:loaded`).
                            ui.horizontal(|ui| {
                                if loaded.is_none() {
                                    self.paint_loading_row(ui, unity, &mut do_stop_live);
                                    return;
                                }
                                ui.set_min_height(TRANSPORT_ROW_HEIGHT);
                                self.paint_transport_row(
                                    ui,
                                    unity,
                                    catalog,
                                    dur,
                                    &mut send_cmd,
                                    &mut scrub_secs,
                                    &mut do_stop_live,
                                    &mut devtools_requested,
                                    &mut toggle_pin,
                                );
                            });

                            if loaded.is_some() {
                                // Six equal-width functional cells, left to right.
                                paint_cell_band(
                                    ui,
                                    unity,
                                    live_tab,
                                    gameaudio,
                                    music_id,
                                    duration_ms,
                                    &mut do_apply_lineup,
                                    &mut do_screenshot,
                                    &mut do_open_folder,
                                );

                                // Optional real-time karaoke lyric line when available.
                                self.paint_lyric_line(ui, unity, live_tab, gameaudio);
                            }
                        });
                });

            // A hovered or dragged dock widget, or an open drop-down, pauses the auto-hide
            // rules so the dock never vanishes mid-interaction.
            interacting = ctx.egui_wants_pointer_input()
                || ctx.egui_is_using_pointer()
                || ctx.any_popup_open();
        });

        self.scrub_secs = scrub_secs;
        self.interacting = interacting;

        // A clicked 📌 latch flips the pin and keeps the dock on screen right away.
        if toggle_pin {
            self.pinned = !self.pinned;
            if self.pinned {
                self.revealed = true;
                self.idle_hidden = false;
            }
        }

        // Process side-effects outside the viewport closure.
        if devtools_requested {
            self.devtools_open_requested = true;
        }

        if close_requested || do_stop_live {
            unity.shutdown();
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
            self.reset();
        }

        if let Some((cmd, secs)) = send_cmd {
            unity.send_transport(cmd, secs);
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

    /// Loading-state transport strip shown before `evt:loaded`: title badge, spinner, FPS, and Stop.
    fn paint_loading_row(
        &self,
        ui: &mut egui::Ui,
        unity: &mut UnityBridge,
        do_stop_live: &mut bool,
    ) {
        let p = pal(ui);
        let badge_text = match unity.status() {
            crate::gamelive::unity_bridge::UnityBridgeStatus::Starting => t!("Starting"),
            _ => t!("Loading"),
        };
        badge(ui, badge_text, p.accent);
        ui.spinner();
        let status_text = match unity.status() {
            crate::gamelive::unity_bridge::UnityBridgeStatus::Starting => {
                t!("Launching UmaYuLive 3D engine...")
            }
            crate::gamelive::unity_bridge::UnityBridgeStatus::Connected => {
                t!("Loading 3D stage and character models...")
            }
            _ => t!("Initializing 3D concert..."),
        };
        ui.label(RichText::new(status_text).size(11.5).color(p.weak));
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            self.paint_close_button(ui, do_stop_live);
            ui.add_space(2.0);
            self.paint_fps(ui, unity);
        });
    }

    /// Compact FPS segmented selector (30/60/120).
    fn paint_fps(&self, ui: &mut egui::Ui, unity: &mut UnityBridge) {
        let mut current_fps = unity.fps;
        let fps_options = [
            (30u32, "30", t!("Limit rendering to 30 FPS")),
            (60u32, "60", t!("Limit rendering to 60 FPS")),
            (120u32, "120", t!("Limit rendering to 120 FPS")),
        ];
        compact_segmented(ui, &mut current_fps, &fps_options);
        if current_fps != unity.fps {
            unity.set_fps(current_fps);
        }
    }

    /// Red ⏹ Close Live button shared between loading and loaded states.
    fn paint_close_button(&self, ui: &mut egui::Ui, do_stop_live: &mut bool) {
        let p = pal(ui);
        let close_btn = egui::Button::new(RichText::new("⏹").size(11.5).color(p.warn))
            .fill(p.warn.gamma_multiply(0.12))
            .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.35)))
            .min_size(vec2(22.0, 20.0))
            .corner_radius(CornerRadius::same(6));
        if ui
            .add(close_btn)
            .on_hover_text(t!(
                "Stop the live session (the window X button also ends it)"
            ))
            .clicked()
        {
            *do_stop_live = true;
        }
    }

    /// Transport strip — song info (`title`, `#id`, `👥 members`), transport (`▶/⏸`, `⏮`, seek
    /// bar, `±1s`, time readout), `🎤 Lyrics 3D`, the `📌 Pin` dock latch, `🛠` DevTools (when
    /// enabled), and `⏹` Close Live. Every rendering and capture control lives in the cells
    /// below so the seek bar keeps most of the width.
    #[allow(clippy::too_many_arguments)]
    fn paint_transport_row(
        &self,
        ui: &mut egui::Ui,
        unity: &mut UnityBridge,
        catalog: &LiveCatalog,
        dur: f64,
        send_cmd: &mut Option<(&str, f64)>,
        scrub_secs: &mut Option<f64>,
        do_stop_live: &mut bool,
        devtools_requested: &mut bool,
        toggle_pin: &mut bool,
    ) {
        let p = pal(ui);
        let avail = ui.available_width();
        let state = unity.display_state();
        let is_playing = state.as_ref().is_some_and(|s| s.playing);
        let pos = state.as_ref().map_or(0.0, |s| s.pos_secs);
        let display_pos = scrub_secs.unwrap_or(pos);

        // Song title + #music_id + 👥 member_count badges (matching live_popup.rs).
        if let Some(l) = unity.last_loaded {
            let song_title = catalog
                .song(l.music_id as i32)
                .map(|s| s.title.clone())
                .unwrap_or_else(|| format!("Live #{}", l.music_id));
            let max_chars = title_char_limit(avail);
            if max_chars > 0 {
                let display_title = crate::ui_util::truncate(&song_title, max_chars);
                ui.label(
                    RichText::new(display_title)
                        .size(11.5)
                        .strong()
                        .color(p.text),
                )
                .on_hover_text(&song_title);
            }
            badge(ui, format!("#{}", l.music_id), p.accent).on_hover_text(&song_title);
            if unity.recording.is_busy() {
                record_badge(ui, &unity.recording);
            }
            badge(ui, format!("👥 {}", l.member_count), p.accent_strong);
        }

        // ▶/⏸ round accent button.
        let play_icon = if is_playing { "⏸" } else { "▶" };
        let play_btn = egui::Button::new(
            RichText::new(play_icon)
                .size(12.5)
                .strong()
                .color(p.on_accent),
        )
        .fill(p.accent)
        .min_size(vec2(32.0, 20.0))
        .corner_radius(CornerRadius::same(6));
        if ui
            .add(play_btn)
            .on_hover_text(if is_playing { t!("Pause") } else { t!("Play") })
            .clicked()
        {
            *send_cmd = Some((if is_playing { "pause" } else { "play" }, 0.0));
        }

        // ⏮ back to 0:00.
        if ui
            .add(
                egui::Button::new(RichText::new("⏮").size(11.5).color(p.text))
                    .min_size(vec2(22.0, 20.0))
                    .corner_radius(CornerRadius::same(6)),
            )
            .on_hover_text(t!("Back to the start of the performance (0:00)"))
            .clicked()
        {
            *send_cmd = Some(("seek", 0.0));
            *scrub_secs = None;
        }

        // Right-aligned control group (drawn right-to-left to anchor flush to the right edge).
        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            self.paint_close_button(ui, do_stop_live);

            // 🛠 DevTools pill, only when enabled in Settings.
            if crate::gamelive::devtools_enabled() {
                let dev_btn = egui::Button::new(RichText::new("🛠").size(11.5).color(p.warn))
                    .fill(p.warn.gamma_multiply(0.12))
                    .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.35)))
                    .min_size(vec2(22.0, 20.0))
                    .corner_radius(CornerRadius::same(6));
                if ui
                    .add(dev_btn)
                    .on_hover_text(t!("Open the Live DevTools popup"))
                    .clicked()
                {
                    *devtools_requested = true;
                }
            }

            // 📌 Pin / 📌 Auto latch: keeps the dock revealed instead of auto-hiding.
            let pinned = self.pinned;
            let pin_text = if pin_label_limit(avail) {
                if pinned {
                    t!("📌 Pin")
                } else {
                    t!("📌 Auto")
                }
            } else {
                "📌"
            };
            let pin_btn = egui::Button::new(RichText::new(pin_text).size(11.0).color(if pinned {
                p.accent
            } else {
                p.weak
            }))
            .fill(if pinned {
                p.accent.gamma_multiply(0.18)
            } else {
                Color32::TRANSPARENT
            })
            .stroke(Stroke::new(
                1.0,
                if pinned {
                    p.accent.gamma_multiply(0.70)
                } else {
                    p.border
                },
            ))
            .min_size(vec2(22.0, 20.0))
            .corner_radius(CornerRadius::same(6));
            if ui
                .add(pin_btn)
                .on_hover_text(if pinned {
                    t!("Let the dock auto-hide when the cursor leaves")
                } else {
                    t!("Keep the dock on screen while you adjust colors and lyrics")
                })
                .clicked()
            {
                *toggle_pin = true;
            }

            // 🎤 Lyrics 3D toggle, labelled while the strip is wide enough to spell it out.
            let lyrics_on = unity.lyrics_enabled;
            let lyric_text = if lyrics_label_limit(avail) {
                t!("🎤 Lyrics 3D")
            } else {
                "🎤"
            };
            let lyric_btn =
                egui::Button::new(RichText::new(lyric_text).size(11.0).color(if lyrics_on {
                    p.accent
                } else {
                    p.weak
                }))
                .fill(if lyrics_on {
                    p.accent.gamma_multiply(0.18)
                } else {
                    Color32::TRANSPARENT
                })
                .min_size(vec2(22.0, 20.0))
                .corner_radius(CornerRadius::same(6));
            if ui
                .add(lyric_btn)
                .on_hover_text(t!("Toggle 3D karaoke subtitle lyrics display on stage"))
                .clicked()
            {
                unity.set_lyrics(!lyrics_on);
            }

            // Time readout.
            let time_text = format!(
                "{} / {}",
                format_time_display(display_pos as f32),
                format_time_display(dur as f32)
            );
            ui.label(
                RichText::new(time_text)
                    .size(10.5)
                    .color(if scrub_secs.is_some() {
                        p.accent
                    } else {
                        p.weak
                    }),
            );

            // +1s / −1s precision step buttons.
            if ui
                .add_sized(
                    vec2(26.0, 18.0),
                    egui::Button::new(RichText::new("+1s").size(10.0).color(p.text))
                        .fill(p.raised)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(CornerRadius::same(6)),
                )
                .on_hover_text(t!("Step forward 1 second"))
                .clicked()
            {
                let cur = scrub_secs.unwrap_or(pos);
                let new_pos = (cur + 1.0).clamp(0.0, dur.max(0.0)).round();
                *send_cmd = Some(("seek", new_pos));
                *scrub_secs = None;
            }
            if ui
                .add_sized(
                    vec2(26.0, 18.0),
                    egui::Button::new(RichText::new("−1s").size(10.0).color(p.text))
                        .fill(p.raised)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(CornerRadius::same(6)),
                )
                .on_hover_text(t!("Step back 1 second"))
                .clicked()
            {
                let cur = scrub_secs.unwrap_or(pos);
                let new_pos = (cur - 1.0).clamp(0.0, dur.max(0.0)).round();
                *send_cmd = Some(("seek", new_pos));
                *scrub_secs = None;
            }

            // Video-player style seek bar filling the remaining middle space.
            let bar_h = 16.0;
            let bar_width = (ui.available_width() - 4.0).max(40.0);
            let (bar_rect, resp) =
                ui.allocate_exact_size(vec2(bar_width, bar_h), Sense::click_and_drag());
            let track_h = 4.0;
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
            painter.circle_filled(thumb_center, 4.5, Color32::WHITE);
            painter.circle_stroke(thumb_center, 4.5, Stroke::new(1.5, p.accent));

            let frac_at = |x: f32| {
                (((x - track_rect.left()) / track_rect.width()).clamp(0.0, 1.0) as f64) * dur
            };
            if resp.drag_stopped() {
                let target = scrub_secs.unwrap_or(display_pos).round();
                *send_cmd = Some(("seek", target));
                *scrub_secs = None;
            } else if resp.drag_started() || resp.dragged() {
                *scrub_secs = Some(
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
                *send_cmd = Some(("seek", target));
                *scrub_secs = None;
            }

            let hover_target = scrub_secs.unwrap_or(display_pos).round();
            resp.on_hover_text(format!("⏱ {}", format_time_display(hover_target as f32)));
        });
    }

    /// Optional karaoke lyric strip: the custom subtitle cue at the play head when the Custom
    /// source is on stage, otherwise the game's score cue.
    fn paint_lyric_line(
        &self,
        ui: &mut egui::Ui,
        unity: &UnityBridge,
        live_tab: &LiveTabState,
        gameaudio: &crate::gameaudio::GameAudioState,
    ) {
        let music_id = unity.last_loaded.map_or(0, |l| l.music_id);
        let state = unity.display_state();
        let pos_ms = state.as_ref().map_or(0, |s| (s.pos_secs * 1000.0) as u32);
        // A custom track on stage wins over the game's own score line.
        let custom = live_tab.subtitles.preview_text(pos_ms);
        let current_lyric = custom.or_else(|| {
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
            ui.vertical_centered(|ui| {
                ui.label(
                    RichText::new(format!("♪ {lyric_text} ♪"))
                        .size(10.5)
                        .color(pal(ui).accent)
                        .strong(),
                );
            });
        }
    }
}

/// Paints the six equal-width cells left to right inside the functional band. When the dock
/// is too narrow for six minimum-width cells the band scrolls sideways instead of clipping.
#[allow(clippy::too_many_arguments)]
fn paint_cell_band(
    ui: &mut egui::Ui,
    unity: &mut UnityBridge,
    live_tab: &mut LiveTabState,
    game: &crate::gameaudio::GameAudioState,
    music_id: i32,
    duration_ms: Option<u32>,
    do_apply_lineup: &mut bool,
    do_screenshot: &mut Option<u32>,
    do_open_folder: &mut bool,
) {
    let avail = ui.available_width();
    let cell_w = cell_width_pts(avail);

    if cells_need_scroll(avail) {
        egui::ScrollArea::horizontal()
            .id_salt("live_dock_cell_band")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                paint_cell_row(
                    ui,
                    unity,
                    live_tab,
                    game,
                    music_id,
                    duration_ms,
                    cell_w,
                    do_apply_lineup,
                    do_screenshot,
                    do_open_folder,
                );
            });
    } else {
        paint_cell_row(
            ui,
            unity,
            live_tab,
            game,
            music_id,
            duration_ms,
            cell_w,
            do_apply_lineup,
            do_screenshot,
            do_open_folder,
        );
    }
}

/// Draws the six cells at `cell_w` inside one strictly left-to-right row.
#[allow(clippy::too_many_arguments)]
fn paint_cell_row(
    ui: &mut egui::Ui,
    unity: &mut UnityBridge,
    live_tab: &mut LiveTabState,
    game: &crate::gameaudio::GameAudioState,
    music_id: i32,
    duration_ms: Option<u32>,
    cell_w: f32,
    do_apply_lineup: &mut bool,
    do_screenshot: &mut Option<u32>,
    do_open_folder: &mut bool,
) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = CELL_GAP;
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.spacing_mut().interact_size.y = 18.0;

        paint_cell(ui, cell_w, "🎥 CAMERA & FX", |ui, w| {
            paint_camera_cell(ui, unity, w, do_apply_lineup);
        });
        paint_cell(ui, cell_w, "🎨 COLOR & TONE", |ui, w| {
            paint_color_cell(ui, unity, w);
        });
        paint_cell(ui, cell_w, "🛡 ANTI-ALIASING", |ui, w| {
            paint_aa_cell(ui, unity, w);
        });
        paint_cell(ui, cell_w, "✨ LIGHTING & FX", |ui, w| {
            paint_lighting_cell(ui, unity, w);
        });
        paint_cell(ui, cell_w, "🖥 DISPLAY & CAPTURE", |ui, w| {
            paint_display_cell(ui, unity, w, live_tab, do_screenshot, do_open_folder);
        });
        paint_cell(ui, cell_w, "📝 SUBTITLES", |ui, w| {
            paint_subtitle_cell(
                ui,
                &mut live_tab.subtitles,
                unity,
                w,
                game,
                music_id,
                duration_ms,
            );
        });
    });
}

/// Paints one equal-size rounded cell: a themed sub-card with a small uppercase header and
/// `add` drawing the controls inside it. Every cell is padded to [`CELL_HEIGHT`] so the six
/// read as one row of equal height even when their content is shorter.
fn paint_cell(ui: &mut egui::Ui, cell_w: f32, title: &str, add: impl FnOnce(&mut egui::Ui, f32)) {
    let p = pal(ui);
    let inner_w = cell_w - 2.0 * CELL_PADDING;
    egui::Frame::new()
        .fill(p.raised)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(7, 5))
        .show(ui, |ui| {
            // Reserve the exact cell box up front: the cells keep one width and one height no
            // matter what their content does, and the band never drifts sideways. The content is
            // laid out against `inner_w`, never against egui's own available width.
            ui.allocate_ui_with_layout(
                vec2(inner_w, CELL_INNER_HEIGHT),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(t!(title)).size(9.5).strong().color(p.weak));
                    add(ui, inner_w);
                },
            );
        });
}

/// Cell 1 — the six camera presets, the Face Cam distance (or the free-fly keys hint), the
/// five stage FX / facial checkboxes and the lineup re-sync.
fn paint_camera_cell(
    ui: &mut egui::Ui,
    unity: &mut UnityBridge,
    cell_w: f32,
    do_apply_lineup: &mut bool,
) {
    let p = pal(ui);
    let gap = 3.0;
    let pill_w = ((cell_w - 2.0 * gap) / 3.0).max(28.0);
    let current_camera = unity.camera();
    let options = [
        (
            UnityCameraMode::Auto,
            t!("Auto"),
            t!("Director's automatic camera cuts"),
        ),
        (
            UnityCameraMode::Free,
            t!("Free"),
            t!(
                "Free fly camera: WASD to move, mouse drag/Tab to look, Q/E for up/down, Shift for fast"
            ),
        ),
        (
            UnityCameraMode::Stage,
            t!("Stage"),
            t!("Fixed wide shot of the whole stage"),
        ),
        (
            UnityCameraMode::Face,
            t!("Face"),
            t!("Close-up camera facing the center umamusume"),
        ),
        (
            UnityCameraMode::Fov,
            t!("FOV"),
            t!("First-person view from the center umamusume"),
        ),
        (
            UnityCameraMode::Livestream,
            t!("Live"),
            t!("Handheld livestream style camera moving around the stage"),
        ),
    ];

    for chunk in options.chunks(3) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (mode, label, tooltip) in chunk {
                let is_active = current_camera == *mode;
                let btn = egui::Button::new(RichText::new(*label).size(9.5).color(if is_active {
                    p.on_accent
                } else {
                    p.text
                }))
                .fill(if is_active { p.accent } else { p.input })
                .stroke(Stroke::new(
                    1.0,
                    if is_active { p.accent } else { p.border },
                ))
                .corner_radius(CornerRadius::same(5));
                if ui
                    .add_sized(vec2(pill_w, 17.0), btn)
                    .on_hover_text(*tooltip)
                    .clicked()
                    && !is_active
                {
                    unity.send_camera(*mode);
                }
            }
        });
    }

    // Inline camera context: Face Cam distance, the free-fly keys reminder, or the current
    // mode's wire name for the fixed cameras.
    ui.horizontal(|ui| {
        if current_camera == UnityCameraMode::Face {
            ui.label(RichText::new(t!("Face Dist:")).size(9.5).color(p.weak));
            // The rail takes whatever the label and the metre readout leave, so the row fits;
            // the readout is drawn by us so its width is measured, not guessed.
            let gap = ui.spacing().item_spacing.x;
            let used = ui.min_rect().width();
            let mut fov_dist = unity.fov_dist;
            let readout = format!("{fov_dist:.2}m");
            let readout_w = ui
                .painter()
                .layout_no_wrap(readout.clone(), egui::FontId::proportional(11.0), p.text)
                .size()
                .x;
            ui.spacing_mut().slider_width = (cell_w - used - readout_w - 2.0 * gap).max(40.0);
            let slider = egui::Slider::new(&mut fov_dist, 0.25..=2.00)
                .step_by(0.05)
                .show_value(false);
            if ui
                .add(slider)
                .on_hover_text(t!("Adjust Face Cam distance from face (0.25m – 2.00m)"))
                .changed()
            {
                unity.set_fov_dist(fov_dist);
            }
            ui.label(RichText::new(readout).size(11.0).color(p.weak));
        } else if current_camera == UnityCameraMode::Free {
            ui.label(RichText::new("WASD").size(9.5).color(p.accent).strong())
                .on_hover_text(t!("WASD: Move | Mouse: Look | Q/E: Up/Down | Shift: Fast"));
        } else {
            ui.label(RichText::new(t!("Camera:")).size(9.5).color(p.weak));
            ui.label(
                RichText::new(current_camera.as_str())
                    .size(9.5)
                    .color(p.text),
            );
        }
    });

    // ☑ facial expressions and the 4 stage FX layers as icon checkboxes; the tooltips keep
    // their meaning at cell width.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 1.0;
        ui.spacing_mut().icon_width = 12.0;
        ui.spacing_mut().icon_spacing = 3.0;
        let mut face = unity.face();
        if ui
            .checkbox(&mut face, "😊")
            .on_hover_text(t!("Toggle facial animation and lipsync"))
            .changed()
        {
            unity.send_fx_face(face);
        }
        let mut fx = unity.fx();
        let mut fx_changed = false;
        if ui
            .checkbox(&mut fx.cyalume, "🔦")
            .on_hover_text(t!("Audience penlight wall changing colors with the song"))
            .changed()
        {
            fx_changed = true;
        }
        if ui
            .checkbox(&mut fx.monitor, "📺")
            .on_hover_text(t!("Stage LED monitor screens"))
            .changed()
        {
            fx_changed = true;
        }
        if ui
            .checkbox(&mut fx.laser, "⚡")
            .on_hover_text(t!("Stage laser show"))
            .changed()
        {
            fx_changed = true;
        }
        if ui
            .checkbox(&mut fx.stage, "💡")
            .on_hover_text(t!("Main stage spotlight rig"))
            .changed()
        {
            fx_changed = true;
        }
        if fx_changed {
            unity.send_fx(fx);
        }
    });

    // ↻ Lineup re-sync.
    if ui
        .add(egui::Button::new(
            RichText::new(t!("↻ Lineup")).size(9.5).color(p.text),
        ))
        .on_hover_text(t!("Re-sync the lineup and outfits to the 3D stage"))
        .clicked()
    {
        *do_apply_lineup = true;
    }
}

/// Cell 2 — the 8 color filter pills (2×4 compact grid) and the four color / brightness
/// sliders with their readouts and `↺` resets.
fn paint_color_cell(ui: &mut egui::Ui, unity: &mut UnityBridge, cell_w: f32) {
    let p = pal(ui);
    // Four pills per row plus four controlled rows inside one 132 pt cell: the tighter padding,
    // 2 pt gaps and 8 pt type keep every filter name whole in a six-cell band (a 189 pt cell
    // leaves 173 pt of content, so each pill gets ~42 pt) without wrapping or overflowing.
    ui.spacing_mut().button_padding = vec2(1.0, 1.0);
    ui.spacing_mut().item_spacing.y = 1.0;
    ui.spacing_mut().interact_size.y = 16.0;
    let gap = 2.0;
    let pill_w = ((cell_w - 3.0 * gap) / 4.0).max(28.0);
    let current_filter = unity.color_filter();

    for chunk in UnityColorFilter::ALL.chunks(4) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for filter in chunk {
                let is_active = current_filter == *filter;
                let btn = egui::Button::new(
                    RichText::new(filter.label()).size(8.0).color(if is_active {
                        p.on_accent
                    } else {
                        p.text
                    }),
                )
                .fill(if is_active { p.accent } else { p.input })
                .stroke(Stroke::new(
                    1.0,
                    if is_active { p.accent } else { p.border },
                ))
                .corner_radius(CornerRadius::same(5));
                if ui
                    .add_sized(vec2(pill_w, 16.0), btn)
                    .on_hover_text(filter.tooltip())
                    .clicked()
                {
                    unity.set_color_filter(*filter);
                }
            }
        });
    }

    let rail = (cell_w - 84.0).max(36.0);
    let specs = [
        (
            0u8,
            ColorSliderSpec {
                label: t!("🔆 Brightness"),
                compact_label: "🔆",
                tooltip: t!(
                    "Live 3D brightness offset in EV, layered on top of the color filter (-1.0 EV – +1.0 EV)"
                ),
                reset_tooltip: t!("Reset brightness to 0 EV"),
                range: -1.0..=1.0,
                step: 0.05,
                value: unity.brightness,
                formatter: |v, _| format!("{v:+.2} EV"),
            },
        ),
        (
            1u8,
            ColorSliderSpec {
                label: t!("🌈 Saturation"),
                compact_label: "🌈",
                tooltip: t!("Color saturation offset (-100 – +100)"),
                reset_tooltip: t!("Reset saturation to 0"),
                range: -100.0..=100.0,
                step: 5.0,
                value: unity.saturation,
                formatter: format_signed_int,
            },
        ),
        (
            2u8,
            ColorSliderSpec {
                label: t!("✨ Glow"),
                compact_label: "✨",
                tooltip: t!("Overall glow/bloom intensity multiplier (0% – 200%)"),
                reset_tooltip: t!("Reset glow to 100%"),
                range: 0.0..=2.0,
                step: 0.05,
                value: unity.bloom_rate,
                formatter: |v, _| format!("{:.0}%", v * 100.0),
            },
        ),
        (
            3u8,
            ColorSliderSpec {
                label: t!("🎨 Depth"),
                compact_label: "🎨",
                tooltip: t!("Scene color depth and contrast offset (-100 – +100)"),
                reset_tooltip: t!("Reset color depth to 0"),
                range: -100.0..=100.0,
                step: 5.0,
                value: unity.color_depth,
                formatter: format_signed_int,
            },
        ),
    ];

    for (kind, spec) in specs {
        let mut val = spec.value;
        let (changed, committed, reset) = paint_color_slider(ui, &spec, rail, &mut val);
        match kind {
            0 => {
                if changed {
                    unity.set_brightness(val);
                }
                if committed {
                    unity.persist_brightness();
                }
                if reset {
                    unity.reset_brightness();
                }
            }
            1 => {
                if changed {
                    unity.set_saturation(val);
                }
                if committed {
                    unity.persist_saturation();
                }
                if reset {
                    unity.reset_saturation();
                }
            }
            2 => {
                if changed {
                    unity.set_bloom_rate(val);
                }
                if committed {
                    unity.persist_bloom_rate();
                }
                if reset {
                    unity.reset_bloom_rate();
                }
            }
            3 => {
                if changed {
                    unity.set_color_depth(val);
                }
                if committed {
                    unity.persist_color_depth();
                }
                if reset {
                    unity.reset_color_depth();
                }
            }
            _ => {}
        }
    }
}

/// Cell 3 — MSAA (on/off + sample count), then SMAA and FXAA with their strengths.
fn paint_aa_cell(ui: &mut egui::Ui, unity: &mut UnityBridge, cell_w: f32) {
    compact_effect_cell(ui);
    msaa_row(ui, unity);
    ui.add_space(1.0);
    strength_row(ui, unity, StrengthFx::Smaa, cell_w);
    ui.add_space(1.0);
    strength_row(ui, unity, StrengthFx::Fxaa, cell_w);
}

/// Cell 4 — planar stage-floor reflection, SSGI and SSAO / contact shadows with their
/// strengths (all OFF by default so the JP rendering stays untouched).
fn paint_lighting_cell(ui: &mut egui::Ui, unity: &mut UnityBridge, cell_w: f32) {
    compact_effect_cell(ui);
    strength_row(ui, unity, StrengthFx::PlanarReflection, cell_w);
    ui.add_space(1.0);
    strength_row(ui, unity, StrengthFx::Ssgi, cell_w);
    ui.add_space(1.0);
    strength_row(ui, unity, StrengthFx::Ssao, cell_w);
}

/// The AA and lighting cells reuse the pop-up's `graphics_ui` rows: their checkboxes carry the
/// full effect names, so the band's six-cell width (189 pt) needs the smaller latch type and
/// the tighter icon/gap metrics to keep every row inside the cell instead of widening it.
fn compact_effect_cell(ui: &mut egui::Ui) {
    ui.spacing_mut().item_spacing.x = 2.0;
    ui.spacing_mut().icon_width = 10.0;
    ui.spacing_mut().icon_spacing = 2.0;
    ui.spacing_mut().button_padding = vec2(1.0, 1.0);
    // `ui.checkbox` latches its text with `TextStyle::Body`; the segmented rows use `Button`.
    ui.style_mut()
        .text_styles
        .insert(egui::TextStyle::Body, egui::FontId::proportional(8.0));
    ui.style_mut()
        .text_styles
        .insert(egui::TextStyle::Button, egui::FontId::proportional(8.0));
}

/// Cell 5 — frame-rate cap and window mode on one row, the render resolution, the screenshot
/// group, the video-recording transport and the compact basic video parameter strip. The
/// recording controls lock while a session runs, so a parameter can never change mid-file.
fn paint_display_cell(
    ui: &mut egui::Ui,
    unity: &mut UnityBridge,
    cell_w: f32,
    live_tab: &mut LiveTabState,
    do_screenshot: &mut Option<u32>,
    do_open_folder: &mut bool,
) {
    let p = pal(ui);
    let music_id = unity.last_loaded.map_or(0, |l| l.music_id);
    let busy = unity.recording.is_busy();
    ui.spacing_mut().button_padding = vec2(4.0, 1.0);

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        paint_fps_group(ui, unity);
        let current_mode = unity.window_mode();
        let mut picked_mode = current_mode;
        let wm_options = [
            (
                UnityWindowMode::Windowed,
                UnityWindowMode::Windowed.icon(),
                UnityWindowMode::Windowed.tooltip(),
            ),
            (
                UnityWindowMode::Borderless,
                UnityWindowMode::Borderless.icon(),
                UnityWindowMode::Borderless.tooltip(),
            ),
            (
                UnityWindowMode::Fullscreen,
                UnityWindowMode::Fullscreen.icon(),
                UnityWindowMode::Fullscreen.tooltip(),
            ),
        ];
        compact_segmented(ui, &mut picked_mode, &wm_options);
        if picked_mode != current_mode {
            unity.set_window_mode_persisted(picked_mode);
        }
    });

    ui.horizontal(|ui| {
        ui.label(RichText::new(t!("Resolution:")).size(9.5).color(p.weak));
        let current_res = unity.resolution();
        let mut picked_res = current_res;
        let selected_text = match unity.active_render_size() {
            Some((w, h)) => format!("{} ({w}×{h})", t!(current_res.short_label())),
            None => t!(current_res.short_label()).to_string(),
        };
        let gap = ui.spacing().item_spacing.x;
        let avail = ui.available_width();
        let used = ui.min_rect().width();
        egui::ComboBox::from_id_salt("live_dock_resolution_combo")
            .selected_text(RichText::new(selected_text).size(9.5))
            .width((avail - used - gap).max(60.0))
            .show_ui(ui, |ui| {
                for preset in UnityResolutionPreset::ALL {
                    if ui
                        .selectable_label(picked_res == preset, t!(preset.label()))
                        .clicked()
                    {
                        picked_res = preset;
                    }
                }
            })
            .response
            .on_hover_text(t!("Change the Live 3D window render resolution"));
        if picked_res != current_res {
            unity.set_resolution(picked_res);
        }
    });

    ui.horizontal(|ui| {
        paint_capture_group(ui, live_tab, do_screenshot, do_open_folder);
    });

    // Video recording: ⏺ Rec / ⏹ mm:ss, the audio latch and the videos folder.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        live_tab.recording.ensure_probe();
        let ready = live_tab.recording.probe.is_ready();
        if let Some(start) = record_toggle_button(ui, &unity.recording, ready, true) {
            if start {
                let _ = start_recording(unity, &mut live_tab.recording, music_id);
            } else {
                stop_recording(unity);
            }
        }
        ui.add_enabled_ui(!busy, |ui| {
            let audio = live_tab.recording.config.include_audio;
            let audio_btn = egui::Button::new(
                RichText::new(if audio { "🔊" } else { "🔇" })
                    .size(10.0)
                    .color(if audio { p.good } else { p.weak }),
            )
            .fill(if audio {
                p.good.gamma_multiply(0.14)
            } else {
                Color32::TRANSPARENT
            })
            .min_size(vec2(24.0, 17.0))
            .corner_radius(CornerRadius::same(5));
            if ui
                .add(audio_btn)
                .on_hover_text(t!("Record the Live 3D audio track (AAC)"))
                .clicked()
            {
                live_tab.recording.config.include_audio = !audio;
                live_tab.recording.save();
            }
        });
        if ui
            .add(
                egui::Button::new(RichText::new("📁").size(10.0).color(p.text))
                    .min_size(vec2(24.0, 17.0))
                    .corner_radius(CornerRadius::same(5)),
            )
            .on_hover_text(t!("Open the recorded-videos folder in Windows Explorer"))
            .clicked()
        {
            live_tab.recording.open_folder();
        }
    });

    // Basic video parameters: resolution, fps, quality and container, locked while recording.
    if video_params_compact_row(ui, &mut live_tab.recording.config, busy, cell_w) {
        live_tab.recording.save();
    }
}

/// Cell 6 — the shared custom-subtitle controls in exactly five compact rows: the `Game |
/// Custom` source switch with `↻`, the track picker, the `📝 Export` / `📁` row and the font
/// editor (family, then `− 18 + B I ●▾ ↺`). `cell_w` is the cell's content width that
/// [`paint_cell`] hands down (the cell width minus its padding on both sides). The hub itself
/// is polled by `App` once per frame.
fn paint_subtitle_cell(
    ui: &mut egui::Ui,
    hub: &mut crate::gamelive::subtitle_ui::SubtitleHub,
    unity: &mut UnityBridge,
    cell_w: f32,
    game: &crate::gameaudio::GameAudioState,
    music_id: i32,
    duration_ms: Option<u32>,
) {
    use crate::gamelive::subtitle_ui;

    ui.spacing_mut().button_padding = vec2(4.0, 1.0);
    ui.spacing_mut().item_spacing.y = 2.0;
    ui.spacing_mut().interact_size.y = 17.0;

    subtitle_ui::subtitle_source_row(ui, hub, unity, true);
    subtitle_ui::subtitle_track_combo(ui, hub, unity, cell_w, true);
    subtitle_ui::subtitle_export_row(ui, hub, game, music_id, duration_ms, true);
    // Draws the font-family button, then the size / B / I / colour / reset row.
    subtitle_ui::subtitle_font_controls(ui, hub, unity, true, cell_w);
}

/// Compact FPS segmented selector (`30 / 60 / 120 FPS`) for a dock cell.
fn paint_fps_group(ui: &mut egui::Ui, unity: &mut UnityBridge) {
    let mut current_fps = unity.fps;
    let fps_options = [
        (30u32, "30", t!("Limit rendering to 30 FPS")),
        (60u32, "60", t!("Limit rendering to 60 FPS")),
        (120u32, "120", t!("Limit rendering to 120 FPS")),
    ];
    compact_segmented(ui, &mut current_fps, &fps_options);
    if current_fps != unity.fps {
        unity.set_fps(current_fps);
    }
}

/// Capture group: the 📸 screenshot button, 1x/2x supersampling and the 📁 folder shortcut.
/// The icons keep the group inside one dock cell; the tooltips spell them out.
fn paint_capture_group(
    ui: &mut egui::Ui,
    live_tab: &mut LiveTabState,
    do_screenshot: &mut Option<u32>,
    do_open_folder: &mut bool,
) {
    let p = pal(ui);
    if ui
        .add(
            egui::Button::new(RichText::new("📸").size(10.0).color(p.accent))
                .min_size(vec2(22.0, 17.0))
                .corner_radius(CornerRadius::same(5)),
        )
        .on_hover_text(t!("Capture a high-quality PNG screenshot of the 3D stage"))
        .clicked()
    {
        *do_screenshot = Some(live_tab.screenshot_scale);
    }
    for s in [1u32, 2u32] {
        let is_active = live_tab.screenshot_scale == s;
        let btn = egui::Button::new(
            RichText::new(format!("{s}x"))
                .size(9.5)
                .color(if is_active { p.accent } else { p.weak }),
        )
        .fill(if is_active {
            p.accent.gamma_multiply(0.18)
        } else {
            Color32::TRANSPARENT
        })
        .min_size(vec2(20.0, 17.0))
        .corner_radius(CornerRadius::same(5));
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
        .add(
            egui::Button::new(RichText::new("📁").size(10.0).color(p.text))
                .min_size(vec2(22.0, 17.0))
                .corner_radius(CornerRadius::same(5)),
        )
        .on_hover_text(t!("Open screenshots folder in Windows Explorer"))
        .clicked()
    {
        *do_open_folder = true;
    }
}

/// Renders one color-tuning row (icon + slider at `rail` + `↺` reset) and returns
/// `(changed, committed, reset_clicked)`.
fn paint_color_slider(
    ui: &mut egui::Ui,
    spec: &ColorSliderSpec,
    rail: f32,
    val: &mut f32,
) -> (bool, bool, bool) {
    let p = pal(ui);
    let mut out = (false, false, false);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        ui.label(RichText::new(spec.compact_label).size(9.5).color(p.weak))
            .on_hover_text(spec.label);
        ui.spacing_mut().slider_width = rail;
        let slider = egui::Slider::new(val, spec.range.clone())
            .step_by(spec.step)
            .custom_formatter(spec.formatter);
        let resp = ui.add(slider).on_hover_text(spec.tooltip);
        out.0 = resp.changed();
        out.1 = resp.drag_stopped() || (resp.clicked() && resp.changed());
        out.2 = ui
            .add(
                egui::Button::new(RichText::new("↺").size(10.0).color(p.weak))
                    .min_size(vec2(16.0, 16.0))
                    .corner_radius(CornerRadius::same(5)),
            )
            .on_hover_text(spec.reset_tooltip)
            .clicked();
    });
    out
}

fn format_signed_int(v: f64, _: std::ops::RangeInclusive<usize>) -> String {
    if v.abs() < 0.1 {
        "0".to_string()
    } else {
        format!("{v:+.0}")
    }
}

/// Whether a physical-px point `(x, y)` lies inside a `[left, top, right, bottom]` rect.
fn in_rect(p: (i32, i32), rect: [i32; 4]) -> bool {
    p.0 >= rect[0] && p.0 <= rect[2] && p.1 >= rect[1] && p.1 <= rect[3]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_height_is_expanded_by_30_percent() {
        assert!((DOCK_HEIGHT - 182.0).abs() < f32::EPSILON);
        assert!((DOCK_HEIGHT - 140.0 * 1.30).abs() < f32::EPSILON);
    }

    #[test]
    fn transport_band_and_lyric_strip_fit_inside_the_expanded_dock() {
        // Transport strip + cell band + optional lyric strip, their gaps and the frame margins.
        let with_lyric = TRANSPORT_ROW_HEIGHT
            + CELL_HEIGHT
            + LYRIC_ROW_HEIGHT
            + 2.0 * DOCK_ROW_SPACING
            + 2.0 * f32::from(DOCK_FRAME_MARGIN_Y);
        assert!(
            with_lyric <= DOCK_HEIGHT,
            "content needs {with_lyric} pt of {DOCK_HEIGHT} pt"
        );
    }

    #[test]
    fn six_cells_get_equal_widths_and_never_overlap() {
        for avail in [1166.0f32, 1617.0, 1766.0, 2381.0] {
            let w = cell_width_pts(avail);
            assert!(!cells_need_scroll(avail), "{avail} pt should not scroll");
            assert!((w - (avail - 5.0 * CELL_GAP) / 6.0).abs() < 0.01);
            assert!(6.0 * w + 5.0 * CELL_GAP <= avail + 0.5);
        }

        // Narrower than six minimum-width cells: the band scrolls instead of clipping.
        let narrow = 900.0;
        assert!(cells_need_scroll(narrow));
        assert_eq!(cell_width_pts(narrow), MIN_CELL_WIDTH);
        assert!(
            6.0 * MIN_CELL_WIDTH + 5.0 * CELL_GAP > narrow,
            "the narrow case must really need the scroll fallback"
        );
    }

    #[test]
    fn dock_rect_scales_cleanly_at_720p_1080p_and_1440p() {
        for (w, h) in [(1280, 720), (1765, 993), (1920, 1080), (2560, 1440)] {
            let (pos, size) = dock_rect_pts([0, 0, w, h], 1.0);
            assert_eq!(size.y, DOCK_HEIGHT);
            assert!((size.x - (w as f32 * 0.93)).abs() < 0.01);
            assert!((pos.y - (h as f32 - DOCK_HEIGHT - DOCK_BOTTOM_MARGIN)).abs() < 0.01);
            assert!(pos.x > 0.0 && pos.x + size.x < w as f32);
        }
    }

    #[test]
    fn dock_rect_clamps_to_min_width_when_narrow() {
        let (_pos, size) = dock_rect_pts([0, 0, 500, 360], 1.0);
        assert_eq!(size.x, DOCK_MIN_WIDTH);
        assert_eq!(size.y, DOCK_HEIGHT);

        let (_pos_400, size_400) = dock_rect_pts([0, 0, 400, 300], 1.0);
        assert_eq!(size_400.x, 400.0);
        assert_eq!(size_400.y, DOCK_HEIGHT);

        let (_pos_tiny, size_tiny) = dock_rect_pts([0, 0, 360, 240], 1.0);
        assert_eq!(size_tiny.x, 360.0);
        assert_eq!(size_tiny.y, DOCK_HEIGHT);
    }

    #[test]
    fn responsive_title_and_strip_label_widths_stay_bounded() {
        assert!(title_char_limit(1400.0) >= 24);
        assert!(title_char_limit(1150.0) >= 16);
        assert_eq!(title_char_limit(480.0), 0);

        // The transport strip spells the lyrics and pin labels out from 720p upward and falls
        // back to the bare icons on narrow windows.
        assert!(lyrics_label_limit(1166.0));
        assert!(lyrics_label_limit(1785.0));
        assert!(!lyrics_label_limit(900.0));
        assert!(pin_label_limit(1166.0));
        assert!(!pin_label_limit(900.0));
    }

    /// Serializes tests that switch the app-wide display language.
    static LANG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Runs `f` with the UI drawn in `lang`, restoring English afterwards.
    fn with_lang<T>(lang: crate::lang::Lang, f: impl FnOnce() -> T) -> T {
        let _guard = LANG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::lang::set(lang);
        let out = f();
        crate::lang::set(crate::lang::Lang::En);
        out
    }

    #[test]
    fn six_cells_render_without_wrapping_at_720p_1080p_1440p_and_windowed() {
        for lang in crate::lang::Lang::ALL {
            for (w, h) in [
                (1280.0f32, 720.0f32),
                (1765.0, 993.0),
                (1920.0, 1080.0),
                (2560.0, 1440.0),
            ] {
                for face_cam in [false, true] {
                    with_lang(lang, || assert_cells_fit(w, h, face_cam));
                }
            }
        }
    }

    /// Renders the transport strip and the six cells at `w`×`h` and asserts the cells stay
    /// inside `CELL_HEIGHT`, share one width and the strip never overflows sideways.
    fn assert_cells_fit(w: f32, h: f32, face_cam: bool) {
        use crate::gamelive::unity_bridge::UnityLoaded;

        let dock = LiveDockPlugin::new();
        let ctx = egui::Context::default();
        let mut unity = UnityBridge::new();
        unity.last_loaded = Some(UnityLoaded {
            music_id: 1195,
            duration_secs: 131.0,
            member_count: 15,
        });
        if face_cam {
            unity.set_camera_for_test(UnityCameraMode::Face);
        }
        // The worst state: 16x MSAA requested with Unity echoing the 8x clamp, every new
        // effect switched on so their sliders and resets are drawn too.
        unity.msaa = 16;
        unity.msaa_effective = Some(8);
        unity.smaa_enabled = true;
        unity.fxaa_enabled = true;
        unity.planar_reflection_enabled = true;
        unity.ssgi_enabled = true;
        unity.ssao_enabled = true;
        let mut live_tab = LiveTabState::default();
        let game = crate::gameaudio::GameAudioState::default();
        let catalog = LiveCatalog::default();
        let mut send_cmd = None;
        let mut scrub_secs = None;
        let mut stop = false;
        let mut devtools = false;
        let mut screenshot = None;
        let mut folder = false;
        let mut lineup = false;
        let mut pin = false;
        let mut strip_width = 0.0f32;
        let mut band_height = 0.0f32;
        let mut band_width = 0.0f32;

        let dock_width =
            w * (1.0 - 2.0 * DOCK_SIDE_MARGIN_RATIO) - 2.0 * f32::from(DOCK_FRAME_MARGIN_X);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(dock_width, DOCK_HEIGHT),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, DOCK_ROW_SPACING);
            ui.spacing_mut().button_padding = vec2(6.0, 2.0);
            ui.spacing_mut().interact_size.y = 20.0;
            ui.style_mut()
                .text_styles
                .insert(egui::TextStyle::Body, egui::FontId::proportional(11.5));
            ui.style_mut()
                .text_styles
                .insert(egui::TextStyle::Button, egui::FontId::proportional(11.0));

            let transport = ui
                .horizontal(|ui| {
                    dock.paint_transport_row(
                        ui,
                        &mut unity,
                        &catalog,
                        131.0,
                        &mut send_cmd,
                        &mut scrub_secs,
                        &mut stop,
                        &mut devtools,
                        &mut pin,
                    );
                    strip_width = ui.min_rect().width();
                })
                .response
                .rect;
            assert!(
                transport.height() <= TRANSPORT_ROW_HEIGHT + 4.0,
                "transport strip is {} pt at {w}×{h}",
                transport.height()
            );

            let top = ui.cursor().top();
            paint_cell_band(
                ui,
                &mut unity,
                &mut live_tab,
                &game,
                1195,
                Some(131_000),
                &mut lineup,
                &mut screenshot,
                &mut folder,
            );
            band_height = ui.min_rect().bottom() - top;
            band_width = ui.min_rect().width();
        });
        output.textures_delta.clear();

        let lang = crate::lang::current();
        assert!(h > DOCK_HEIGHT);
        assert_eq!(
            cell_width_pts(dock_width),
            (dock_width - 5.0 * CELL_GAP) / 6.0
        );
        let cell_w = cell_width_pts(dock_width);
        assert!(
            (band_width - (6.0 * cell_w + 5.0 * CELL_GAP)).abs() <= 1.0,
            "cell band is {band_width:.1} pt wide, six equal cells need {:.1} pt at {w}×{h} ({lang:?})",
            6.0 * cell_w + 5.0 * CELL_GAP
        );
        assert!(
            band_height <= CELL_HEIGHT + 0.5,
            "cell band needs {band_height} pt of {CELL_HEIGHT} pt at {w}×{h} ({lang:?}, face_cam = {face_cam})"
        );
        assert!(
            strip_width <= dock_width + 1.0,
            "transport strip needs {strip_width} pt of {dock_width} pt at {w}×{h} ({lang:?})"
        );
    }

    /// The widest label of each pill row must still fit the narrowest supported cell (1280×720),
    /// so the text never wraps or clips inside the fixed-size buttons.
    #[test]
    fn pill_labels_fit_the_narrowest_cell() {
        let width_1280 =
            1280.0 * (1.0 - 2.0 * DOCK_SIDE_MARGIN_RATIO) - 2.0 * f32::from(DOCK_FRAME_MARGIN_X);
        // `paint_cell` hands every cell this exact content width.
        let inner = cell_width_pts(width_1280) - 2.0 * CELL_PADDING;
        let color_pill = (inner - 3.0 * 2.0) / 4.0;
        let camera_pill = (inner - 2.0 * 3.0) / 3.0;

        let mut output = egui::Context::default().run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(width_1280, DOCK_HEIGHT),
                )),
                ..Default::default()
            },
            |ui| {
                let text_width = |text: &str, size: f32| {
                    ui.painter()
                        .layout_no_wrap(
                            text.to_string(),
                            egui::FontId::proportional(size),
                            Color32::WHITE,
                        )
                        .size()
                        .x
                };
                for lang in crate::lang::Lang::ALL {
                    with_lang(lang, || {
                        // Button padding (1 pt each side for the filter pills, 6 pt for the
                        // camera pills) plus the 1 pt stroke on each side.
                        let filter_chrome = 2.0 * 1.0 + 2.0;
                        let chrome = 2.0 * 6.0 + 2.0;
                        for filter in UnityColorFilter::ALL {
                            let need = text_width(filter.label(), 8.0) + filter_chrome;
                            assert!(
                                need <= color_pill,
                                "color pill '{}' needs {need:.1} pt of {color_pill:.1} pt ({lang:?})",
                                filter.label()
                            );
                        }
                        for label in [t!("Auto"), t!("Free"), t!("Stage"), t!("Face"), t!("FOV"), t!("Live")] {
                            let need = text_width(label, 9.5) + chrome;
                            assert!(
                                need <= camera_pill,
                                "camera pill '{label}' needs {need:.1} pt of {camera_pill:.1} pt ({lang:?})"
                            );
                        }
                    });
                }
            },
        );
        output.textures_delta.clear();
    }
}
