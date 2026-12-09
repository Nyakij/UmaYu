//! Developer tools pop-up plug-in for UmaYuLive 3D concerts.
//!
//! A floating desktop window that opens while an UmaYuLive 3D concert runs, only when enabled
//! in Settings. The window shell (lifecycle, pin, header) mirrors the Live control popup; the
//! "📦 Objects" card lists every object of the loaded song with its kind, live active state,
//! authored visibility windows and a streamed PNG thumbnail (Phase 2). The visibility editor
//! (Phase 3), plus the Xray/Skeleton toggles over the running live (Phase 4), the MSAA
//! mirror (Phase 5) and the one-click bug report (Phase B6).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use eframe::egui::{
    self, Align, Color32, CornerRadius, Margin, RichText, Stroke, TextureHandle, pos2, vec2,
};
use serde::{Deserialize, Serialize};

use crate::gamelive::unity_bridge::{DevObjectInfo, UnityBridge, UnityLoaded};
use crate::theme::pal;
use crate::ui_util::{ToastKind, badge, card, segmented, semibold, toast};
use crate::window_layout::DEVTOOLS_DEFAULT_LOGICAL;

/// The DevTools enable setting key (`settings.json`), hidden by default.
const DEVTOOLS_ENABLED_KEY: &str = "gamelive_devtools_enabled";
/// EgUI viewport identifier for the floating Live DevTools window.
const DEVTOOLS_VIEWPORT_ID: &str = "umayu_live_devtools_popup_viewport";

fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of(DEVTOOLS_VIEWPORT_ID)
}

/// Returns whether the Live DevTools plug-in is enabled in Settings.
pub fn devtools_enabled() -> bool {
    crate::settings::get(DEVTOOLS_ENABLED_KEY)
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// One visibility window in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DevWindow {
    pub start: f64,
    pub end: f64,
}

/// One visibility override of a live object (`live_dev_overrides.json` record).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DevOverride {
    /// Stable object id (same format as `DevObjectInfo::name`).
    pub name: String,
    /// Object kind (`stage`/`chara_prop`/`effect`/`chara`), kept for round-tripping.
    #[serde(default)]
    pub kind: String,
    /// Visibility windows in seconds; the object shows inside them, hidden outside.
    #[serde(default)]
    pub windows: Vec<DevWindow>,
    /// Force switch on top of the windows: `Some("on"|"off")`, `None` = follow windows.
    #[serde(default)]
    pub forced: Option<String>,
}

/// The persisted overrides of one song.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DevSongOverrides {
    #[serde(default)]
    objects: Vec<DevOverride>,
}

/// Persisted DevTools visibility overrides (`%APPDATA%\UmaYu\live_dev_overrides.json`),
/// owned by UmaYu — the Unity side only receives the values through IPC and never touches
/// game files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DevOverridesFile {
    version: u32,
    #[serde(default)]
    songs: HashMap<String, DevSongOverrides>,
}

/// Path of the DevTools overrides file (`%APPDATA%\UmaYu\live_dev_overrides.json`).
fn overrides_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| {
        PathBuf::from(d)
            .join("UmaYu")
            .join("live_dev_overrides.json")
    })
}

/// Loads the DevTools overrides file; a missing or corrupt file reads as empty (forward
/// compatible).
pub fn load_overrides() -> DevOverridesFile {
    let Some(path) = overrides_path() else {
        return DevOverridesFile::default();
    };
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Saves the DevTools overrides file (pretty-printed so users can hand-edit it).
fn save_overrides(file: &DevOverridesFile) -> Result<(), String> {
    let Some(path) = overrides_path() else {
        return Err("APPDATA directory not found".into());
    };
    let json = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| e.to_string())
}

/// The override list of one song (empty when the song has none); used to auto-apply
/// overrides right after Unity reports a song loaded.
pub fn song_overrides_for(music_id: i64) -> Vec<DevOverride> {
    load_overrides()
        .songs
        .remove(&music_id.to_string())
        .map(|s| s.objects)
        .unwrap_or_default()
}

/// Manages the floating Live DevTools window plug-in.
pub struct LiveDevToolsPlugin {
    /// Whether the floating popup window is open.
    pub is_open: bool,
    /// Whether the OS viewport was actually rendered by `show_viewport_immediate` and has not
    /// been closed yet; the enable-gate uses it to close the window even after `is_open` flips.
    viewport_shown: bool,
    /// Whether the popup window stays always on top of other desktop windows.
    pub always_on_top: bool,
    /// Tracks if the user intentionally closed the window in the current concert session.
    pub user_dismissed_for_current_session: bool,
    /// Remembers the last loaded music_id to detect song changes.
    last_music_id: Option<i64>,
    /// Whether to bring the popup window to front on the next frame.
    bring_to_front: bool,
    /// Whether that re-front must also take the keyboard, i.e. the user asked for the window.
    ///
    /// Auto-open and song-change only need it visible above the 3D stage; focusing would pull
    /// `umayu.exe` to the foreground over `UmaYuLive.exe` right when that window reveals.
    focus_on_front: bool,
    /// Whether Unity had a song loaded in the previous frame.
    was_loaded: bool,
    /// Thumbnail textures keyed by object name, decoded from `dev_thumb` events.
    thumbs: HashMap<String, TextureHandle>,
    /// Object names whose thumbnail arrived empty or failed to decode (never re-requested).
    thumbs_failed: HashSet<String>,
    /// Whether thumbnails have been requested for the current inventory.
    thumbs_requested: bool,
    /// Music id whose DevTools data is cached, for resets on song change.
    dev_music_id: Option<i64>,
    /// Object selected in the ⏱ Visibility editor.
    selected: Option<String>,
    /// Kind of the selected object (kept for the saved override record).
    selected_kind: String,
    /// Draft visibility windows of the selected object (seconds), edited live.
    draft_windows: Vec<(f64, f64)>,
    /// Draft force mode: `None` = follow windows, `Some("on"|"off")` = force.
    draft_forced: Option<String>,
    /// Object the current draft was loaded for (reload when the selection changes).
    draft_loaded_for: Option<String>,
    /// Bug report file already announced (toast + Explorer), so a report is reported once.
    seen_report: Option<PathBuf>,
    /// Top-left position and inner size last requested for the OS window, from a layout
    /// placement; a changed plan re-applies it once, so a manual drag is never fought.
    last_placement: Option<(egui::Pos2, egui::Vec2)>,
}

impl Default for LiveDevToolsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveDevToolsPlugin {
    /// Creates a new plug-in instance.
    pub fn new() -> Self {
        Self {
            is_open: false,
            viewport_shown: false,
            always_on_top: true,
            user_dismissed_for_current_session: false,
            last_music_id: None,
            bring_to_front: false,
            focus_on_front: false,
            was_loaded: false,
            thumbs: HashMap::new(),
            thumbs_failed: HashSet::new(),
            thumbs_requested: false,
            dev_music_id: None,
            selected: None,
            selected_kind: String::new(),
            draft_windows: Vec::new(),
            draft_forced: None,
            draft_loaded_for: None,
            seen_report: None,
            last_placement: None,
        }
    }

    /// Resets the popup window state so it can reopen freshly for a new Live session.
    pub fn reset(&mut self) {
        self.is_open = false;
        self.viewport_shown = false;
        self.user_dismissed_for_current_session = false;
        self.last_music_id = None;
        self.bring_to_front = false;
        self.focus_on_front = false;
        self.was_loaded = false;
        self.thumbs.clear();
        self.thumbs_failed.clear();
        self.thumbs_requested = false;
        self.dev_music_id = None;
        self.selected = None;
        self.selected_kind.clear();
        self.draft_windows.clear();
        self.draft_forced = None;
        self.draft_loaded_for = None;
        self.seen_report = None;
        self.last_placement = None;
    }

    /// Opens the popup window and brings it to front when DevTools is enabled.
    pub fn open(&mut self) {
        self.open_with_enabled(devtools_enabled());
    }

    fn open_with_enabled(&mut self, enabled: bool) {
        if !enabled {
            self.is_open = false;
            self.bring_to_front = false;
            self.focus_on_front = false;
            return;
        }
        self.is_open = true;
        self.user_dismissed_for_current_session = false;
        self.bring_to_front = true;
        // The 🛠 toggle is user-initiated, so it may take the keyboard; the automatic re-front
        // paths never do (they would pull `umayu.exe` over the revealing 3D window).
        self.focus_on_front = true;
    }

    /// Dismisses the DevTools window for the current session (same as its X button;
    /// used by the Live toolbar's 🛠 toggle and Settings disable toggle).
    pub fn dismiss(&mut self, ctx: &egui::Context) {
        self.is_open = false;
        self.viewport_shown = false;
        self.bring_to_front = false;
        self.focus_on_front = false;
        self.user_dismissed_for_current_session = true;
        ctx.send_viewport_cmd_to(viewport_id(), egui::ViewportCommand::Close);
    }

    /// Synchronizes session, song-change, and enable-gate state.
    /// Returns `(should_close_viewport, should_continue_update)`.
    fn sync_session_state(
        &mut self,
        unity_active: bool,
        loaded: Option<UnityLoaded>,
        enabled: bool,
    ) -> (bool, bool) {
        // Automatically close the popup when Unity Live is not active.
        if !unity_active {
            let should_close = self.is_open || self.viewport_shown;
            self.is_open = false;
            self.viewport_shown = false;
            self.user_dismissed_for_current_session = false;
            self.last_music_id = None;
            self.was_loaded = false;
            self.bring_to_front = false;
            return (should_close, false);
        }

        // Never open, keep open, or pump DevTools data while disabled in Settings.
        if !enabled {
            let should_close = self.is_open || self.viewport_shown;
            self.is_open = false;
            self.viewport_shown = false;
            self.bring_to_front = false;
            self.user_dismissed_for_current_session = false;
            self.thumbs.clear();
            self.thumbs_failed.clear();
            self.thumbs_requested = false;
            self.dev_music_id = None;
            self.was_loaded = loaded.is_some();
            if let Some(l) = loaded {
                self.last_music_id = Some(l.music_id);
            }
            return (should_close, false);
        }

        // Auto-open while Unity Live is active and the plug-in is enabled, unless the user
        // explicitly dismissed it this session.
        if !self.user_dismissed_for_current_session && !self.is_open {
            self.is_open = true;
            self.bring_to_front = true;
        }

        // Detect song change: reset dismissal and re-open while enabled.
        let is_loaded = loaded.is_some();
        let just_loaded = is_loaded && !self.was_loaded;
        self.was_loaded = is_loaded;

        if let Some(l) = loaded
            && self.last_music_id != Some(l.music_id)
        {
            self.last_music_id = Some(l.music_id);
            self.user_dismissed_for_current_session = false;
            self.is_open = true;
            self.bring_to_front = true;
        }

        if just_loaded {
            // Unity just revealed its window and stole focus; bring the popup back on top.
            self.bring_to_front = true;
        }

        (false, true)
    }

    /// Renders and updates the floating DevTools window via egui Multi-Viewport.
    /// Call this on every UI frame from `App::frame`.
    pub fn update(
        &mut self,
        ctx: &egui::Context,
        unity: &mut UnityBridge,
        catalog: &crate::gamelive::LiveCatalog,
        placement: Option<crate::window_layout::WindowPlacement>,
    ) {
        let enabled = devtools_enabled();
        let unity_active = unity.is_active();
        let loaded: Option<UnityLoaded> = unity.last_loaded;
        let viewport_id = viewport_id();

        let (should_close, should_continue) =
            self.sync_session_state(unity_active, loaded, enabled);
        if should_close {
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
        }
        if !should_continue {
            if !enabled {
                unity.dev_objects.clear();
                unity.dev_thumbs.clear();
                unity.dev_objects_requested = false;
                // Belt and suspenders: a session that outlived the plug-in must never keep the
                // Post-Film overlay running while its toggle is hidden.
                if unity_active && unity.postfilm_color_enabled {
                    unity.send_dev_postfilm_color(false);
                }
            }
            return;
        }

        self.pump_devtools_data(ctx, unity);

        // Announce a bug report Unity just wrote (Phase B6): toast with the file name and
        // open the reports folder in Explorer, once per report.
        if let Some(path) = unity.last_report.clone()
            && self.seen_report.as_deref() != Some(path.as_path())
        {
            if let Some(dir) = path.parent() {
                let _ = crate::gameaudio::export::open_folder_in_explorer(dir);
            }
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            toast(
                ctx,
                tf!("📋 Bug report saved: {}", name),
                ToastKind::Success,
            );
            self.seen_report = Some(path);
        }

        // Load the visibility draft whenever the selection changes: an existing override
        // wins, otherwise the draft starts from the authored windows of the inventory.
        if self.selected.is_some() && self.draft_loaded_for != self.selected {
            let name = self.selected.clone().unwrap_or_default();
            let music_id = unity.last_loaded.map(|l| l.music_id).unwrap_or(0);
            let obj = unity.dev_objects.iter().find(|o| o.name == name);
            let existing = song_overrides_for(music_id)
                .into_iter()
                .find(|o| o.name == name);
            self.draft_windows = existing
                .as_ref()
                .map(|o| o.windows.iter().map(|w| (w.start, w.end)).collect())
                .unwrap_or_else(|| obj.map(|o| o.windows.clone()).unwrap_or_default());
            self.draft_forced = existing.and_then(|o| o.forced);
            self.draft_loaded_for = Some(name);
        }

        if !self.is_open {
            // A viewport the gate already closed but that is still on screen gets one more
            // explicit close, so the OS window can never linger behind a disabled plug-in.
            if self.viewport_shown {
                self.viewport_shown = false;
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
            }
            self.last_placement = None;
            return;
        }

        let mut save_requested = false;
        let mut reset_requested = false;
        let mut clear_song_requested = false;
        let mut report_requested = false;
        let mut reports_folder_requested = false;

        let title = match loaded {
            Some(l) => {
                let song_title = catalog
                    .song(l.music_id as i32)
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| format!("Live #{}", l.music_id));
                format!("UmaYu Live DevTools — {song_title}")
            }
            None => t!("UmaYu Live DevTools").to_string(),
        };

        // Size and position come from the layout plan; without one, the DevTools default size
        // keeps the window usable and the OS picks where it lands.
        let target = placement.as_ref().map(|p| {
            (
                pos2(p.logical_rect.x, p.logical_rect.y),
                vec2(p.logical_rect.width, p.logical_rect.height),
            )
        });
        let size = target.map_or(
            vec2(DEVTOOLS_DEFAULT_LOGICAL.0, DEVTOOLS_DEFAULT_LOGICAL.1),
            |(_, size)| size,
        );
        let mut builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_inner_size(size)
            .with_min_inner_size([420.0, 480.0]);
        if let Some((pos, _)) = target {
            builder = builder.with_position(pos);
        }

        if self.always_on_top {
            builder = builder.with_always_on_top();
        }

        if let Some(icon) = crate::window_icon() {
            builder = builder.with_icon(icon);
        }

        // One-shot move: an open window follows a new plan, while a manual drag (which leaves
        // the plan untouched) is never overridden. Never focuses, so umaYu stays behind the 3D
        // stage.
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

        let cur_always_on_top = self.always_on_top;

        self.viewport_shown = true;
        ctx.show_viewport_immediate(viewport_id, builder, |ctx, _class| {
            if ctx.input(|i| i.viewport().close_requested()) {
                close_requested = true;
            }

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
                        // Header card: song info + pin toggle.
                        card(ui, |ui| {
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
                                        .on_hover_text(t!(
                                            "Keep the DevTools window always on top of the screen"
                                        ))
                                        .clicked()
                                    {
                                        toggle_always_on_top = true;
                                    }

                                    ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                                        if let Some(l) = loaded {
                                            let song_title = catalog
                                                .song(l.music_id as i32)
                                                .map(|s| s.title.clone())
                                                .unwrap_or_else(|| format!("Live #{}", l.music_id));
                                            let max_title_chars =
                                                if ui.available_width() > 380.0 { 28 } else { 20 };
                                            let display_title =
                                                crate::ui_util::truncate(&song_title, max_title_chars);
                                            ui.label(semibold(&display_title, 14.5))
                                                .on_hover_text(&song_title);
                                            badge(ui, format!("#{}", l.music_id), p.accent);
                                        } else {
                                            ui.label(semibold(t!("UmaYu Live DevTools"), 14.5));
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
                        });

                        // Developer warning line.
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(t!(
                                "🔧 Developer tools — for research purposes only, use with care"
                            ))
                            .size(11.0)
                            .color(p.warn),
                        );
                        ui.add_space(6.0);

                        // Card: object inventory + streamed thumbnails (Phase 2).
                        card(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(t!("📦 OBJECTS"))
                                        .size(11.0)
                                        .color(p.weak)
                                        .strong(),
                                );
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .small_button(RichText::new("↻").size(12.0))
                                        .on_hover_text(t!(
                                            "Re-scan the objects of the currently loaded live song"
                                        ))
                                        .clicked()
                                    {
                                        unity.dev_objects.clear();
                                        unity.dev_objects_requested = false;
                                    }
                                    if !unity.dev_objects.is_empty() {
                                        badge(ui, unity.dev_objects.len().to_string(), p.accent);
                                    }
                                });
                            });
                            ui.add_space(4.0);

                            if loaded.is_none() {
                                ui.label(
                                    RichText::new(t!("Start Live 3D to scan the song's objects"))
                                        .size(11.5)
                                        .color(p.weak),
                                );
                            } else if unity.dev_objects.is_empty() {
                                ui.label(
                                    RichText::new(t!("⏳ Scanning objects…"))
                                        .size(11.5)
                                        .color(p.weak),
                                );
                            } else {
                                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                                    egui::Grid::new("devtools_objects_grid")
                                        .num_columns(2)
                                        .spacing([8.0, 8.0])
                                        .show(ui, |ui| {
                                            for pair in unity.dev_objects.chunks(2) {
                                                for obj in pair {
                                                    let selected =
                                                        self.selected.as_deref() == Some(obj.name.as_str());
                                                    if self.object_cell(ui, obj, selected, &p) {
                                                        self.selected = Some(obj.name.clone());
                                                        self.selected_kind = obj.kind.clone();
                                                    }
                                                }
                                                if pair.len() == 1 {
                                                    ui.end_row();
                                                }
                                            }
                                        });
                                });
                            }
                        });

                        ui.add_space(6.0);

                        // Card: visibility editor (Phase 3) — windows, force mode and actions
                        // for the object selected in the 📦 Objects card.
                        card(ui, |ui| {
                            ui.label(
                                RichText::new(t!("⏱ VISIBILITY"))
                                    .size(11.0)
                                    .color(p.weak)
                                    .strong(),
                            );
                            ui.add_space(4.0);

                            let Some(name) = self.selected.clone() else {
                                ui.label(
                                    RichText::new(t!(
                                        "Select an object in 📦 Objects to edit its visibility windows"
                                    ))
                                    .size(11.5)
                                    .color(p.weak),
                                );
                                return;
                            };
                            ui.label(
                                RichText::new(crate::ui_util::truncate(&name, 40))
                                    .size(12.0)
                                    .strong(),
                            )
                            .on_hover_text(&name);

                            // Force pills: always on / always off / follow the song's windows.
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(t!("Force")).size(11.0).color(p.weak));
                                let modes = [
                                    (Some("on"), t!("🟢 Always on"), t!("Force visible the whole song")),
                                    (Some("off"), t!("⚫ Always off"), t!("Force hidden the whole song")),
                                    (None, t!("✖ Per windows"), t!("Show only inside the visibility windows below")),
                                ];
                                for (mode, label, tooltip) in modes {
                                    let active = self.draft_forced.as_deref() == mode;
                                    let btn = egui::Button::new(RichText::new(label).size(10.5))
                                        .fill(if active {
                                            p.accent.gamma_multiply(0.18)
                                        } else {
                                            Color32::TRANSPARENT
                                        });
                                    if ui.add(btn).on_hover_text(tooltip).clicked() {
                                        self.draft_forced = mode.map(str::to_string);
                                    }
                                }
                            });
                            ui.add_space(4.0);

                            // One editor row per visibility window.
                            ui.label(
                                RichText::new(t!("Visibility windows (seconds)"))
                                    .size(11.0)
                                    .color(p.weak),
                            );
                            let mut remove_idx: Option<usize> = None;
                            let mut add_window = false;
                            ui.indent("devtools_visibility_windows", |ui| {
                                for i in 0..self.draft_windows.len() {
                                    ui.horizontal(|ui| {
                                        let (mut s, mut e) = self.draft_windows[i];
                                        ui.add(
                                            egui::DragValue::new(&mut s)
                                                .speed(1.0 / 60.0)
                                                .range(0.0..=3600.0)
                                                .suffix("s"),
                                        )
                                        .on_hover_text(tf!(
                                            "Start time in seconds (frame {0})",
                                            (s * 60.0).round() as i64
                                        ));
                                        ui.label("→");
                                        ui.add(
                                            egui::DragValue::new(&mut e)
                                                .speed(1.0 / 60.0)
                                                .range(0.0..=3600.0)
                                                .suffix("s"),
                                        )
                                        .on_hover_text(tf!(
                                            "End time in seconds (frame {0})",
                                            (e * 60.0).round() as i64
                                        ));
                                        // Never let a window invert itself while dragging.
                                        self.draft_windows[i] = (s.min(e), e.max(s));
                                        if ui
                                            .small_button(RichText::new("🗑").size(10.0))
                                            .on_hover_text(t!("Remove this visibility window"))
                                            .clicked()
                                        {
                                            remove_idx = Some(i);
                                        }
                                    });
                                }
                                if ui
                                    .small_button(RichText::new(t!("➕ Add window")).size(10.5))
                                    .on_hover_text(t!("Add a visibility window"))
                                    .clicked()
                                {
                                    add_window = true;
                                }
                            });
                            if let Some(i) = remove_idx.take() {
                                self.draft_windows.remove(i);
                            }
                            if add_window {
                                let start = self
                                    .draft_windows
                                    .last()
                                    .map(|(_, e)| *e)
                                    .unwrap_or(0.0);
                                self.draft_windows.push((start, start + 5.0));
                            }

                            // Mini timeline: song duration bar with the draft windows as bands
                            // and a playback cursor (drawn by hand, pattern `charts.rs`).
                            let duration = loaded.map_or(0.1, |l| l.duration_secs).max(0.1);
                            let (rect, _) = ui
                                .allocate_exact_size(
                                    vec2(ui.available_width(), 14.0),
                                    egui::Sense::hover(),
                                );
                            let painter = ui.painter();
                            painter.rect_filled(rect, CornerRadius::same(3), p.raised);
                            for (s, e) in &self.draft_windows {
                                let x0 = rect.left() + (*s / duration) as f32 * rect.width();
                                let x1 = rect.left() + (*e / duration) as f32 * rect.width();
                                let band = egui::Rect::from_min_max(
                                    pos2(x0, rect.top() + 1.0),
                                    pos2(x1.max(x0 + 1.0), rect.bottom() - 1.0),
                                );
                                painter.rect_filled(band, CornerRadius::same(2), p.accent.gamma_multiply(0.55));
                            }
                            if let Some(state) = unity.display_state() {
                                let x = rect.left() + (state.pos_secs / duration) as f32 * rect.width();
                                painter.line_segment(
                                    [pos2(x, rect.top()), pos2(x, rect.bottom())],
                                    Stroke::new(1.0, p.warn),
                                );
                            }

                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .small_button(RichText::new(t!("💾 Save")).size(10.5))
                                    .on_hover_text(t!(
                                        "Apply now to the running live and re-apply automatically the next time this song loads"
                                    ))
                                    .clicked()
                                {
                                    save_requested = true;
                                }
                                if ui
                                    .small_button(RichText::new(t!("↺ Reset")).size(10.5))
                                    .on_hover_text(t!(
                                        "Remove the override of this object and return to the authored windows"
                                    ))
                                    .clicked()
                                {
                                    reset_requested = true;
                                }
                                if ui
                                    .small_button(RichText::new(t!("🧹 Clear song")).size(10.5))
                                    .on_hover_text(t!("Remove every override of this song"))
                                    .clicked()
                                {
                                    clear_song_requested = true;
                                }
                            });
                        });

                        ui.add_space(6.0);

                        // Card: Xray & skeleton (Phase 4). Both toggles update the bridge
                        // optimistically; Unity's xray_enabled/skeleton_enabled echoes on
                        // `evt:state` correct them if they ever differ (pattern `face`).
                        card(ui, |ui| {
                            ui.label(
                                RichText::new(t!("🦴 XRAY & SKELETON"))
                                    .size(11.0)
                                    .color(p.weak)
                                    .strong(),
                            );
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                let xray_on = unity.xray_enabled;
                                let xray_btn = egui::Button::new(
                                    RichText::new(t!("👁 Xray"))
                                        .size(13.0)
                                        .color(if xray_on { p.accent } else { p.weak }),
                                )
                                .fill(if xray_on {
                                    p.accent.gamma_multiply(0.18)
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .min_size(vec2(110.0, 30.0));
                                if ui
                                    .add(xray_btn)
                                    .on_hover_text(t!(
                                        "See through characters, props and the stage (tinted by object kind)"
                                    ))
                                    .clicked()
                                {
                                    unity.send_dev_xray(!xray_on);
                                }

                                let skel_on = unity.skeleton_enabled;
                                let skel_btn = egui::Button::new(
                                    RichText::new(t!("🦴 Skeleton"))
                                        .size(13.0)
                                        .color(if skel_on { p.accent } else { p.weak }),
                                )
                                .fill(if skel_on {
                                    p.accent.gamma_multiply(0.18)
                                } else {
                                    Color32::TRANSPARENT
                                })
                                .min_size(vec2(110.0, 30.0));
                                if ui
                                    .add(skel_btn)
                                    .on_hover_text(t!(
                                        "Draw the bone frames of characters and boned props over the running live"
                                    ))
                                    .clicked()
                                {
                                    unity.send_dev_skeleton(!skel_on);
                                }
                            });

                            ui.add_space(4.0);
                            ui.separator();
                            ui.add_space(4.0);

                            // MSAA mirror (Phase 5): the same cluster as the Live popup, driven
                            // by the single state on UnityBridge (optimistic + echo-corrected).
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(t!("MSAA:")).size(11.5).color(p.weak));
                                let mut current_msaa = unity.msaa;
                                let msaa_options = [
                                    (
                                        0u32,
                                        t!("Off").to_string(),
                                        t!("No anti-aliasing"),
                                    ),
                                    (
                                        2u32,
                                        "2x".to_string(),
                                        t!("2x multisampling"),
                                    ),
                                    (
                                        4u32,
                                        "4x".to_string(),
                                        t!("4x multisampling (default)"),
                                    ),
                                    (
                                        8u32,
                                        "8x".to_string(),
                                        t!("8x multisampling"),
                                    ),
                                    (
                                        16u32,
                                        "16x".to_string(),
                                        t!("16x multisampling (Unity URP clamps it to 8x)"),
                                    ),
                                ];
                                segmented(ui, &mut current_msaa, &msaa_options);
                                if current_msaa != unity.msaa {
                                    unity.set_msaa(current_msaa);
                                }
                                if let Some(effective) = unity.msaa_effective
                                    && effective != unity.msaa
                                {
                                    ui.label(
                                        RichText::new(tf!("→ {}x", effective))
                                        .size(11.0)
                                        .color(p.warn),
                                    );
                                }
                            });
                        });

                        ui.add_space(6.0);

                        // Card: Post-Film color/vignette (Phase 2). The authored CUTT
                        // `postFilm*Keys` overlay is OFF by default because its radial masks can
                        // stamp random circles on some Live 3D songs; the toggle drives the
                        // companion through `dev_set_postfilm_color` and is persisted.
                        card(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(t!("🎞 POST-FILM"))
                                        .size(11.0)
                                        .color(p.weak)
                                        .strong(),
                                );
                                let (label, color) = if unity.postfilm_color_enabled {
                                    (t!("On"), p.warn)
                                } else {
                                    (t!("Off"), p.weak)
                                };
                                badge(ui, label, color);
                            });
                            ui.add_space(4.0);
                            let postfilm_on = unity.postfilm_color_enabled;
                            let postfilm_btn = egui::Button::new(
                                RichText::new(t!("🎞 Post-Film Color / Vignette"))
                                    .size(13.0)
                                    .color(if postfilm_on { p.accent } else { p.weak }),
                            )
                            .fill(if postfilm_on {
                                p.accent.gamma_multiply(0.18)
                            } else {
                                Color32::TRANSPARENT
                            })
                            .min_size(vec2(190.0, 30.0));
                            if ui
                                .add(postfilm_btn)
                                .on_hover_text(t!(
                                    "Toggle the authored post-film colour/vignette overlay (CUTT postFilm*Keys) on the running live"
                                ))
                                .clicked()
                            {
                                unity.send_dev_postfilm_color(!postfilm_on);
                            }
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(t!(
                                    "Disabled by default to prevent random circle artifacts in Live 3D."
                                ))
                                .size(10.5)
                                .color(p.weak),
                            );
                        });

                        ui.add_space(6.0);

                        // Card: one-click bug report (Phase B6) — Unity writes the recent
                        // trace plus the current state and inventory; the folder opens here.
                        card(ui, |ui| {
                            ui.label(
                                RichText::new(t!("📋 BUG REPORT"))
                                    .size(11.0)
                                    .color(p.weak)
                                    .strong(),
                            );
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                let report_btn = egui::Button::new(
                                    RichText::new(t!("📋 Bug report")).size(13.0).color(p.accent),
                                )
                                .fill(p.accent.gamma_multiply(0.18))
                                .min_size(vec2(150.0, 30.0));
                                if ui
                                    .add_enabled(loaded.is_some(), report_btn)
                                    .on_hover_text(t!(
                                        "Write the recent trace, the live state and the object inventory to a report file, then open the reports folder"
                                    ))
                                    .clicked()
                                {
                                    report_requested = true;
                                }
                                if let Some(report) = &unity.last_report {
                                    let name = report
                                        .file_name()
                                        .unwrap_or_default()
                                        .to_string_lossy()
                                        .to_string();
                                    if ui
                                        .small_button(RichText::new(t!("📁 Folder")).size(10.5))
                                        .on_hover_text(t!("Open the reports folder in Explorer"))
                                        .clicked()
                                    {
                                        reports_folder_requested = true;
                                    }
                                    ui.label(
                                        RichText::new(crate::ui_util::truncate(&name, 30))
                                            .size(10.5)
                                            .color(p.weak),
                                    )
                                    .on_hover_text(report.display().to_string());
                                }
                            });
                        });
                    });
                });
        });

        // Process side-effects outside the viewport closure.
        if close_requested {
            self.is_open = false;
            self.viewport_shown = false;
            self.user_dismissed_for_current_session = true;
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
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

        if save_requested {
            self.save_selected_override(unity);
        }
        if reset_requested {
            self.reset_selected_override(unity);
        }
        if clear_song_requested {
            self.clear_song_overrides(unity);
        }
        if report_requested {
            unity.send_dump_report();
        }
        if reports_folder_requested
            && let Some(dir) = unity.last_report.as_ref().and_then(|p| p.parent())
        {
            let _ = crate::gameaudio::export::open_folder_in_explorer(dir);
        }
    }

    /// Pumps the DevTools data flow: consumes pending `dev_thumb` payloads into GPU
    /// textures, requests the object inventory right after a song loads (or a rescan),
    /// and requests thumbnails for the objects that are only missing one.
    fn pump_devtools_data(&mut self, ctx: &egui::Context, unity: &mut UnityBridge) {
        let Some(loaded) = unity.last_loaded else {
            return;
        };
        let unity_active = unity.is_active();

        // Song change: drop the texture cache and re-request everything for the new song.
        if self.dev_music_id != Some(loaded.music_id) {
            self.dev_music_id = Some(loaded.music_id);
            self.thumbs.clear();
            self.thumbs_failed.clear();
            self.thumbs_requested = false;
            unity.dev_objects_requested = false;
        }

        // Consume pending `dev_thumb` payloads into GPU textures.
        let pending: Vec<String> = unity.dev_thumbs.keys().cloned().collect();
        for name in pending {
            let Some(png_b64) = unity.dev_thumbs.remove(&name) else {
                continue;
            };
            match png_b64
                .is_empty()
                .then_some(())
                .map(|_| None::<Vec<u8>>)
                .unwrap_or_else(|| base64_decode(&png_b64))
                .and_then(|bytes| image::load_from_memory(&bytes).ok())
                .map(|img| img.to_rgba8())
            {
                Some(rgba) => {
                    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
                    let color = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                    self.thumbs.insert(
                        name.clone(),
                        ctx.load_texture(
                            format!("devtools_thumb_{name}"),
                            color,
                            egui::TextureOptions::LINEAR,
                        ),
                    );
                }
                None => {
                    self.thumbs_failed.insert(name);
                }
            }
        }

        if !unity_active || !unity.is_connected() {
            return;
        }

        // Request the inventory once per song (or after a manual rescan).
        if unity.dev_objects.is_empty() && !unity.dev_objects_requested {
            if unity.send_dev_get_objects() {
                unity.dev_objects_requested = true;
            }
        }

        // Request thumbnails for the objects that are still missing one.
        if !unity.dev_objects.is_empty() && !self.thumbs_requested {
            let missing: Vec<String> = unity
                .dev_objects
                .iter()
                .filter(|o| {
                    o.has_thumb
                        && !self.thumbs.contains_key(&o.name)
                        && !self.thumbs_failed.contains(&o.name)
                })
                .map(|o| o.name.clone())
                .collect();
            if missing.is_empty() {
                self.thumbs_requested = true;
            } else if unity.send_dev_get_thumbs(&missing) {
                self.thumbs_requested = true;
            }
        }
    }

    /// Persists the draft of the selected object into the overrides file and pushes the
    /// whole song list to the running Unity session (`dev_set_object_overrides`).
    fn save_selected_override(&mut self, unity: &mut UnityBridge) {
        let Some(loaded) = unity.last_loaded else {
            return;
        };
        let Some(name) = self.selected.clone() else {
            return;
        };
        let kind = self.selected_kind.clone();
        let windows: Vec<DevWindow> = self
            .draft_windows
            .iter()
            .map(|(s, e)| DevWindow { start: *s, end: *e })
            .collect();
        let forced = self.draft_forced.clone();
        let mut file = load_overrides();
        let updated: Vec<DevOverride> = {
            let song = file.songs.entry(loaded.music_id.to_string()).or_default();
            song.objects.retain(|o| o.name != name);
            // An empty override (no windows, no force) means "follow the song" — drop it.
            if !windows.is_empty() || forced.is_some() {
                song.objects.push(DevOverride {
                    name,
                    kind,
                    windows,
                    forced,
                });
            }
            song.objects.clone()
        };
        if save_overrides(&file).is_ok() {
            let _ = unity.send_dev_overrides(loaded.music_id, &updated);
        }
    }

    /// Removes the override of the selected object from the file, asks Unity to clear it
    /// on the running live and reloads the draft from the authored windows.
    fn reset_selected_override(&mut self, unity: &mut UnityBridge) {
        let Some(loaded) = unity.last_loaded else {
            return;
        };
        let Some(name) = self.selected.clone() else {
            return;
        };
        let mut file = load_overrides();
        let song_key = loaded.music_id.to_string();
        if let Some(song) = file.songs.get_mut(&song_key) {
            song.objects.retain(|o| o.name != name);
            if song.objects.is_empty() {
                file.songs.remove(&song_key);
            }
        }
        let _ = save_overrides(&file);
        let _ = unity.send_dev_clear_overrides(Some(&[name.clone()]));
        // Fall back to the authored windows of the inventory.
        self.draft_windows = unity
            .dev_objects
            .iter()
            .find(|o| o.name == name)
            .map(|o| o.windows.clone())
            .unwrap_or_default();
        self.draft_forced = None;
    }

    /// Removes every override of the loaded song from the file and clears them in Unity.
    fn clear_song_overrides(&mut self, unity: &mut UnityBridge) {
        let Some(loaded) = unity.last_loaded else {
            return;
        };
        let mut file = load_overrides();
        file.songs.remove(&loaded.music_id.to_string());
        let _ = save_overrides(&file);
        let _ = unity.send_dev_clear_overrides(None);
        self.draft_windows.clear();
        self.draft_forced = None;
        self.draft_loaded_for = None;
    }

    /// Renders one grid cell of the 📦 Objects card: thumbnail (or placeholder frame), the
    /// object name as a select button, its kind badge, the live active-state dot and the
    /// authored window list. Returns whether the object was just selected.
    fn object_cell(
        &self,
        ui: &mut egui::Ui,
        obj: &DevObjectInfo,
        selected: bool,
        p: &crate::theme::Palette,
    ) -> bool {
        let thumb_size = vec2(64.0, 64.0);
        let mut clicked = false;
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                match self.thumbs.get(&obj.name) {
                    Some(tex) => {
                        ui.add(
                            egui::Image::new(tex)
                                .fit_to_exact_size(thumb_size)
                                .corner_radius(CornerRadius::same(4)),
                        );
                    }
                    None => {
                        let (rect, _) = ui.allocate_exact_size(thumb_size, egui::Sense::hover());
                        ui.painter().rect_stroke(
                            rect,
                            CornerRadius::same(4),
                            Stroke::new(1.0, p.border),
                            egui::StrokeKind::Inside,
                        );
                    }
                }

                ui.vertical(|ui| {
                    let name_btn =
                        egui::Button::new(semibold(crate::ui_util::truncate(&obj.name, 24), 12.0))
                            .fill(if selected {
                                p.accent.gamma_multiply(0.18)
                            } else {
                                Color32::TRANSPARENT
                            });
                    if ui
                        .add(name_btn)
                        .on_hover_text(tf!("Select {0} for visibility editing", obj.name))
                        .clicked()
                    {
                        clicked = true;
                    }
                    ui.horizontal(|ui| {
                        let (icon, label) = kind_label(&obj.kind);
                        badge(ui, format!("{icon} {label}"), p.accent);
                        let dot_color = if obj.active { p.good } else { p.bad };
                        ui.label(RichText::new("●").size(10.0).color(dot_color))
                            .on_hover_text(if obj.active {
                                t!("Visible on stage right now")
                            } else {
                                t!("Hidden on stage right now")
                            });
                    });
                    if !obj.windows.is_empty() {
                        let summary = obj
                            .windows
                            .iter()
                            .map(|(s, e)| format!("{} → {}", fmt_sec(*s), fmt_sec(*e)))
                            .collect::<Vec<_>>()
                            .join(", ");
                        ui.label(RichText::new(summary).size(10.0).color(p.weak));
                    }
                });
            });
        });
        clicked
    }
}

/// Icon + localized label for a DevTools object kind.
fn kind_label(kind: &str) -> (&'static str, String) {
    match kind {
        "chara_prop" => ("✋", t!("Prop").to_string()),
        "effect" => ("✨", t!("Effect").to_string()),
        "chara" => ("👤", t!("Chara").to_string()),
        _ => ("🎨", t!("Stage").to_string()),
    }
}

/// Formats seconds compactly for the window summary (`48.2s`).
fn fmt_sec(secs: f64) -> String {
    if (secs - secs.round()).abs() < 0.05 {
        format!("{}s", secs.round() as i64)
    } else {
        format!("{:.1}s", secs)
    }
}

/// Tiny streaming base64 decoder (standard alphabet) for the DevTools thumbnails — a
/// decode-only helper that avoids pulling in a dedicated crate for one direction.
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &b in input.as_bytes() {
        let v = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_loaded(music_id: i64) -> UnityLoaded {
        UnityLoaded {
            music_id,
            duration_secs: 120.0,
            member_count: 5,
        }
    }

    #[test]
    fn disabled_devtools_never_opens_on_start_or_song_change() {
        let mut plugin = LiveDevToolsPlugin::new();

        plugin.open_with_enabled(false);
        assert!(!plugin.is_open);
        assert!(!plugin.bring_to_front);

        // Unity session starts with no song loaded yet.
        assert_eq!(plugin.sync_session_state(true, None, false), (false, false));
        assert!(!plugin.is_open);
        assert!(!plugin.bring_to_front);

        // First song loads.
        assert_eq!(
            plugin.sync_session_state(true, Some(sample_loaded(1156)), false),
            (false, false)
        );
        assert!(!plugin.is_open);
        assert!(!plugin.bring_to_front);
        assert_eq!(plugin.last_music_id, Some(1156));

        // Switching to another song while still disabled must stay closed.
        assert_eq!(
            plugin.sync_session_state(true, Some(sample_loaded(1195)), false),
            (false, false)
        );
        assert!(!plugin.is_open);
        assert!(!plugin.bring_to_front);
        assert_eq!(plugin.last_music_id, Some(1195));
    }

    #[test]
    fn disabling_mid_session_closes_open_devtools_and_clears_pending_state() {
        let mut plugin = LiveDevToolsPlugin::new();
        assert_eq!(
            plugin.sync_session_state(true, Some(sample_loaded(1156)), true),
            (false, true)
        );
        assert!(plugin.is_open);

        plugin.thumbs_requested = true;
        plugin.thumbs_failed.insert("stage_prop".to_string());
        plugin.dev_music_id = Some(1156);

        let (should_close, should_continue) =
            plugin.sync_session_state(true, Some(sample_loaded(1156)), false);
        assert!(should_close);
        assert!(!should_continue);
        assert!(!plugin.is_open);
        assert!(!plugin.bring_to_front);
        assert!(!plugin.user_dismissed_for_current_session);
        assert!(!plugin.thumbs_requested);
        assert!(plugin.thumbs_failed.is_empty());
        assert_eq!(plugin.dev_music_id, None);
    }

    #[test]
    fn enabled_devtools_opens_on_song_change_after_dismiss() {
        let mut plugin = LiveDevToolsPlugin::new();
        assert_eq!(
            plugin.sync_session_state(true, Some(sample_loaded(1156)), true),
            (false, true)
        );
        assert!(plugin.is_open);

        plugin.is_open = false;
        plugin.user_dismissed_for_current_session = true;
        plugin.bring_to_front = false;

        // Same song stays dismissed.
        assert_eq!(
            plugin.sync_session_state(true, Some(sample_loaded(1156)), true),
            (false, true)
        );
        assert!(!plugin.is_open);

        // New song reopens when enabled.
        assert_eq!(
            plugin.sync_session_state(true, Some(sample_loaded(1195)), true),
            (false, true)
        );
        assert!(plugin.is_open);
        assert!(!plugin.user_dismissed_for_current_session);
        assert!(plugin.bring_to_front);
    }
}
