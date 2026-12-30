//! Shared Live 3D custom-subtitle controls: the source switch, the track picker, the export
//! buttons and the font editor that the dock, the pop-up, the toolbar and the Studio draw.
//!
//! [`SubtitleHub`] owns the session state — the tracks discovered for the loaded song, the
//! parsed cue cache, the chosen source and the persisted font style. Every filesystem scan,
//! cue parse and export runs on a worker thread and is collected through `mpsc`, so a surface
//! never blocks egui; persistence and the Rust → Unity push live here as well, which keeps the
//! Dock, the Pop-up, the Toolbar, the Studio and Settings from ever disagreeing.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, vec2};

use crate::gameaudio::GameAudioState;
use crate::gamelive::subtitles::{
    self, COLOR_PRESETS, CustomSubtitleTrack, MAX_FONT_SIZE, MIN_FONT_SIZE, SubtitleCue,
    SubtitleFontStyle, SubtitleSource, active_text_at, configured_subtitles_dir,
    discover_custom_subtitles, open_subtitles_dir, parse_subtitle_file, pick_track_with,
    remember_track_file, resolve_subtitles_dir, set_preferred_source,
};
use crate::gamelive::unity_bridge::UnityBridge;
use crate::theme::pal;
use crate::ui_util::ToastKind;

/// Height of one compact control row inside a dock cell.
const COMPACT_ROW_HEIGHT: f32 = 17.0;

/// Height of the scrollable system-font list inside the font menu.
const FONT_MENU_MAX_HEIGHT: f32 = 240.0;

/// The tracks discovered for a loaded song, with the track to open and its parsed cues.
struct SongTracks {
    tracks: Vec<CustomSubtitleTrack>,
    selected: Option<usize>,
    cues: Vec<SubtitleCue>,
}

/// Reads the subtitles folder and resolves the track (and cues) a song should open with.
///
/// Runs on a worker thread: it lists the folder and parses every candidate to count its cues.
fn scan_song(music_id: i32, remembered: Option<&str>) -> SongTracks {
    let dir = resolve_subtitles_dir(configured_subtitles_dir().as_deref());
    let tracks = discover_custom_subtitles(&dir, music_id);
    let selected = pick_track_with(&tracks, remembered)
        .and_then(|track| tracks.iter().position(|candidate| candidate.id == track.id));
    let cues = selected
        .and_then(|index| tracks.get(index))
        .and_then(|track| parse_subtitle_file(&track.path).ok())
        .unwrap_or_default();
    SongTracks {
        tracks,
        selected,
        cues,
    }
}

/// What a finished [`SubtitleHub`] scan delivers to the UI thread.
struct ScanOutcome {
    music_id: i32,
    tracks: Vec<CustomSubtitleTrack>,
    selected: Option<usize>,
    cues: Vec<SubtitleCue>,
    error: Option<String>,
}

/// What a finished track selection delivers to the UI thread.
struct LoadOutcome {
    music_id: i32,
    selected: Option<usize>,
    cues: Vec<SubtitleCue>,
    error: Option<String>,
}

/// What a finished export delivers to the UI thread.
struct ExportOutcome {
    music_id: i32,
    result: Result<subtitles::SubtitleExportOutcome, String>,
}

/// The source, track and style last pushed to Unity, so the push runs once per change.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AppliedKey {
    music_id: i32,
    source: SubtitleSource,
    track: Option<String>,
}

/// The custom-subtitle session shared by every Live 3D surface.
pub struct SubtitleHub {
    /// The subtitle source the user prefers (persisted; clamped while the song has no file).
    pub source: SubtitleSource,
    /// The custom subtitle look (persisted through `gamelive_sub_font_*`).
    pub style: SubtitleFontStyle,
    /// Every custom track discovered for [`Self::music_id`].
    pub tracks: Vec<CustomSubtitleTrack>,
    /// Index of the selected track in [`Self::tracks`].
    pub selected: Option<usize>,
    /// Parsed cues of the selected track (`None`/empty means nothing to draw).
    pub cues: Vec<SubtitleCue>,
    /// The song the cache belongs to.
    music_id: Option<i32>,
    /// What was last accepted by Unity, so a push happens once per change.
    applied: Option<AppliedKey>,
    /// In-flight folder scan.
    scan_rx: Option<Receiver<ScanOutcome>>,
    /// In-flight cue parse of one selected track.
    load_rx: Option<Receiver<LoadOutcome>>,
    /// In-flight export.
    export_rx: Option<Receiver<ExportOutcome>>,
    /// A toast the app should show on this frame.
    pending_toast: Option<(String, ToastKind)>,
}

impl Default for SubtitleHub {
    fn default() -> Self {
        Self::new()
    }
}

impl SubtitleHub {
    /// Loads the persisted source and font style; the folder is scanned once a song loads.
    pub fn new() -> Self {
        Self {
            source: subtitles::preferred_source(),
            style: SubtitleFontStyle::load(),
            tracks: Vec::new(),
            selected: None,
            cues: Vec::new(),
            music_id: None,
            applied: None,
            scan_rx: None,
            load_rx: None,
            export_rx: None,
            pending_toast: None,
        }
    }

    /// Collects finished worker results and pushes the source to Unity when it changed.
    ///
    /// Called once per frame by `App`, never by a surface: the scan and the push must happen
    /// exactly once per song/connection change no matter which control window is open.
    pub fn poll(&mut self, unity: &mut UnityBridge) {
        self.collect();
        let loaded = unity.last_loaded.map(|loaded| loaded.music_id as i32);
        if loaded != self.music_id {
            self.music_id = loaded;
            self.applied = None;
            self.tracks.clear();
            self.cues.clear();
            self.selected = None;
            self.scan_rx = None;
            self.load_rx = None;
            if let Some(music_id) = loaded {
                self.start_scan(music_id);
            }
        }
        self.apply(unity);
    }

    /// Drains the three worker channels without blocking.
    fn collect(&mut self) {
        if let Some(rx) = self.scan_rx.as_ref() {
            match rx.try_recv() {
                Ok(outcome) => {
                    self.scan_rx = None;
                    if Some(outcome.music_id) == self.music_id {
                        self.tracks = outcome.tracks;
                        self.selected = outcome.selected;
                        self.cues = outcome.cues;
                        self.applied = None;
                        if let Some(error) = outcome.error {
                            self.push_toast(error, ToastKind::Warn);
                        }
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.scan_rx = None,
            }
        }
        if let Some(rx) = self.load_rx.as_ref() {
            match rx.try_recv() {
                Ok(outcome) => {
                    self.load_rx = None;
                    if Some(outcome.music_id) == self.music_id {
                        self.selected = outcome.selected;
                        self.cues = outcome.cues;
                        self.applied = None;
                        if let Some(error) = outcome.error {
                            self.push_toast(error, ToastKind::Warn);
                        }
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.load_rx = None,
            }
        }
        if let Some(rx) = self.export_rx.as_ref() {
            match rx.try_recv() {
                Ok(outcome) => {
                    self.export_rx = None;
                    self.report_export(&outcome);
                    if Some(outcome.music_id) == self.music_id {
                        self.start_scan(outcome.music_id);
                    }
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.export_rx = None,
            }
        }
    }

    /// Turns an export outcome into the toast the user sees.
    fn report_export(&mut self, outcome: &ExportOutcome) {
        match &outcome.result {
            Ok(done) => {
                let name = done
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string();
                let text = if done.preserved_existing {
                    tf!(
                        "📝 Subtitles exported: {} (existing translation kept)",
                        name
                    )
                } else {
                    tf!("📝 Subtitles exported: {}", name)
                };
                self.push_toast(text, ToastKind::Success);
            }
            Err(reason) => {
                let text = tf!("⚠️ Subtitle export failed: {}", reason);
                self.push_toast(text, ToastKind::Warn);
            }
        }
    }

    /// Starts the background scan of `music_id`'s files.
    fn start_scan(&mut self, music_id: i32) {
        if self.scan_rx.is_some() {
            return;
        }
        let remembered = subtitles::saved_track_file(music_id);
        let (tx, rx) = channel();
        self.scan_rx = Some(rx);
        thread::spawn(move || {
            let songs = scan_song(music_id, remembered.as_deref());
            let _ = tx.send(ScanOutcome {
                music_id,
                tracks: songs.tracks,
                selected: songs.selected,
                cues: songs.cues,
                error: None,
            });
        });
    }

    /// Parses the cues of the track at `index` on a worker thread.
    fn start_load(&mut self, music_id: i32, index: usize) {
        let Some(track) = self.tracks.get(index) else {
            return;
        };
        if self.load_rx.is_some() {
            return;
        }
        let path: PathBuf = track.path.clone();
        let (tx, rx) = channel();
        self.load_rx = Some(rx);
        thread::spawn(move || {
            let (cues, error) = match parse_subtitle_file(&path) {
                Ok(cues) if !cues.is_empty() => (cues, None),
                Ok(_) => (
                    Vec::new(),
                    Some(t!("That subtitle file has no cues.").to_string()),
                ),
                Err(error) => (Vec::new(), Some(error)),
            };
            let _ = tx.send(LoadOutcome {
                music_id,
                selected: Some(index),
                cues,
                error,
            });
        });
    }

    /// Pushes the current source (and, for custom, the style) to Unity once per change.
    fn apply(&mut self, unity: &mut UnityBridge) {
        if !unity.is_active() {
            self.applied = None;
            return;
        }
        let Some(music_id) = self.music_id else {
            return;
        };
        let source = self.effective_source();
        let track = (source == SubtitleSource::Custom)
            .then(|| self.selected_track().map(|track| track.id.clone()))
            .flatten();
        let key = AppliedKey {
            music_id,
            source,
            track,
        };
        if self.applied.as_ref() == Some(&key) {
            return;
        }
        let sent = match source {
            SubtitleSource::Custom => {
                let label = self.track_label();
                unity.send_custom_lyrics(
                    music_id as i64,
                    SubtitleSource::Custom,
                    label.as_deref(),
                    &self.cues,
                )
            }
            SubtitleSource::Game => {
                unity.send_custom_lyrics(music_id as i64, SubtitleSource::Game, None, &[])
            }
        };
        if sent {
            self.applied = Some(key);
            if source == SubtitleSource::Custom {
                unity.send_lyrics_style(&self.style);
            }
        }
    }

    /// The song whose subtitles are cached, when one is loaded.
    pub fn music_id(&self) -> Option<i32> {
        self.music_id
    }

    /// The track the user chose for the loaded song.
    pub fn selected_track(&self) -> Option<&CustomSubtitleTrack> {
        self.selected.and_then(|index| self.tracks.get(index))
    }

    /// Whether this song has any custom subtitle file to pick.
    pub fn has_custom_tracks(&self) -> bool {
        !self.tracks.is_empty()
    }

    /// The source that is really on stage: `Custom` falls back to `Game` without a file.
    pub fn effective_source(&self) -> SubtitleSource {
        match self.source {
            SubtitleSource::Custom if self.has_custom_tracks() && !self.cues.is_empty() => {
                SubtitleSource::Custom
            }
            _ => SubtitleSource::Game,
        }
    }

    /// Whether a folder scan is running (the rescan button shows a spinner).
    pub fn is_scanning(&self) -> bool {
        self.scan_rx.is_some()
    }

    /// Whether an export is running.
    pub fn is_exporting(&self) -> bool {
        self.export_rx.is_some()
    }

    /// The label Unity echoes for the selected track (`vi (.srt)`).
    pub fn track_label(&self) -> Option<String> {
        self.selected_track()
            .map(|track| track.display_name.clone())
    }

    /// Queues a toast for the app to show.
    pub fn push_toast(&mut self, text: String, kind: ToastKind) {
        self.pending_toast = Some((text, kind));
    }

    /// Takes the pending toast, if any.
    pub fn take_toast(&mut self) -> Option<(String, ToastKind)> {
        self.pending_toast.take()
    }

    /// Switches the source, persists the preference and pushes it to Unity.
    pub fn set_source(&mut self, unity: &mut UnityBridge, source: SubtitleSource) {
        if source == SubtitleSource::Custom && !self.has_custom_tracks() {
            self.push_toast(
                t!("Export and translate a subtitle file first.").to_string(),
                ToastKind::Warn,
            );
            return;
        }
        self.source = source;
        set_preferred_source(source);
        self.applied = None;
        self.apply(unity);
    }

    /// Flips between the game subtitles and the selected custom track.
    pub fn toggle_source(&mut self, unity: &mut UnityBridge) {
        let target = match self.effective_source() {
            SubtitleSource::Custom => SubtitleSource::Game,
            SubtitleSource::Game => SubtitleSource::Custom,
        };
        self.set_source(unity, target);
    }

    /// Selects a discovered track, remembers it for this song and re-parses its cues.
    pub fn select_track(&mut self, unity: &mut UnityBridge, index: usize) {
        let Some(track) = self.tracks.get(index) else {
            return;
        };
        let id = track.id.clone();
        self.selected = Some(index);
        self.cues.clear();
        self.applied = None;
        if let Some(music_id) = self.music_id {
            remember_track_file(music_id, Some(&id));
            self.load_rx = None;
            self.start_load(music_id, index);
        }
        self.apply(unity);
    }

    /// Re-reads the subtitles folder for the loaded song (the `↻` button).
    pub fn rescan(&mut self, _unity: &mut UnityBridge) {
        if let Some(music_id) = self.music_id {
            self.scan_rx = None;
            self.start_scan(music_id);
        }
    }

    /// Sanitizes, persists and pushes the edited style.
    pub fn commit_style(&mut self, unity: &mut UnityBridge) {
        self.style = self.style.clone().sanitized();
        self.style.save();
        if self.effective_source() == SubtitleSource::Custom {
            unity.send_lyrics_style(&self.style);
        }
    }

    /// Restores the default custom-subtitle look and pushes it.
    pub fn reset_style(&mut self, unity: &mut UnityBridge) {
        self.style.reset();
        self.commit_style(unity);
    }

    /// Opens the subtitles folder in Windows Explorer.
    pub fn open_folder(&mut self) {
        if let Err(error) = open_subtitles_dir(configured_subtitles_dir().as_deref()) {
            self.push_toast(error, ToastKind::Warn);
        }
    }

    /// Exports `music_id`'s game lyrics as an `.srt` on a worker thread.
    ///
    /// The game folder is only read; the file lands in the subtitles folder, and a finished
    /// export re-scans it so the new file shows up in the picker straight away.
    pub fn request_export(
        &mut self,
        game: &GameAudioState,
        music_id: i32,
        duration_ms: Option<u32>,
    ) {
        if self.export_rx.is_some() {
            self.push_toast(
                t!("An export is already running.").to_string(),
                ToastKind::Info,
            );
            return;
        }
        if game.game_path.trim().is_empty() {
            self.push_toast(
                t!("Set the game folder in Settings → Game Audio first.").to_string(),
                ToastKind::Warn,
            );
            return;
        }
        let game_dir = PathBuf::from(&game.game_path);
        let manifest = std::sync::Arc::clone(&game.manifest_entries);
        let dir = resolve_subtitles_dir(configured_subtitles_dir().as_deref());
        let (tx, rx) = channel();
        self.export_rx = Some(rx);
        thread::spawn(move || {
            let result = subtitles::export_song_subtitles_from_game(
                &game_dir,
                &dir,
                music_id,
                &manifest,
                duration_ms,
            );
            let _ = tx.send(ExportOutcome { music_id, result });
        });
    }

    /// The custom subtitle text shown at `pos_ms`, or `None` for the game lyric / a gap.
    pub fn preview_text(&self, pos_ms: u32) -> Option<&str> {
        if self.effective_source() != SubtitleSource::Custom {
            return None;
        }
        active_text_at(&self.cues, pos_ms)
    }

    /// The bundled (SIL OFL 1.1) font families Unity reports, with a static fallback.
    pub fn builtin_fonts(&self, unity: &UnityBridge) -> Vec<String> {
        if unity.builtin_fonts.is_empty() {
            subtitles::BUILTIN_FONTS
                .iter()
                .map(|family| (*family).to_string())
                .collect()
        } else {
            unity.builtin_fonts.clone()
        }
    }

    /// The OS font families offered after the bundled ones.
    pub fn system_fonts(&self, unity: &UnityBridge) -> Vec<String> {
        unity.system_fonts.clone()
    }

    /// Whether the selected track is the auto-written `_original` export.
    pub fn selected_is_original(&self) -> bool {
        self.selected_track()
            .is_some_and(CustomSubtitleTrack::is_original_export)
    }

    /// The subtitles folder shown in tooltips and the Settings row.
    pub fn folder(&self) -> PathBuf {
        resolve_subtitles_dir(configured_subtitles_dir().as_deref())
    }
}

/// The shared `Game | Custom` switch with its `↻` rescan button.
///
/// `Custom` is disabled (with an explanatory tooltip) until the loaded song has a subtitle
/// file, so the switch never selects a source that would draw nothing.
pub fn subtitle_source_row(
    ui: &mut egui::Ui,
    hub: &mut SubtitleHub,
    unity: &mut UnityBridge,
    compact: bool,
) {
    let p = pal(ui);
    let has_tracks = hub.has_custom_tracks();
    let height = if compact { COMPACT_ROW_HEIGHT } else { 22.0 };
    let text_size = if compact { 9.5 } else { 11.5 };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        let rescan_w = if compact { 20.0 } else { 24.0 };
        let slot = if compact {
            ((ui.available_width() - rescan_w - 6.0) / 2.0).max(34.0)
        } else {
            78.0
        };
        for source in SubtitleSource::ALL {
            let active = hub.source == source;
            let enabled = source != SubtitleSource::Custom || has_tracks;
            let button = egui::Button::new(
                RichText::new(source.label())
                    .size(text_size)
                    .color(if active { p.on_accent } else { p.text }),
            )
            .truncate()
            .fill(if active { p.accent } else { p.input })
            .stroke(Stroke::new(1.0, if active { p.accent } else { p.border }))
            .min_size(vec2(slot, height))
            .corner_radius(CornerRadius::same(5));
            let response = ui.add_enabled(enabled, button).on_hover_text(if enabled {
                source.tooltip()
            } else {
                t!("Export and translate a subtitle file first.")
            });
            if response.clicked() && !active {
                hub.set_source(unity, source);
            }
        }
        let rescan = egui::Button::new(RichText::new("↻").size(text_size).color(p.weak))
            .min_size(vec2(rescan_w, height))
            .corner_radius(CornerRadius::same(5));
        if ui
            .add_enabled(!hub.is_scanning(), rescan)
            .on_hover_text(t!("Rescan the subtitles folder for this song"))
            .clicked()
        {
            hub.rescan(unity);
        }
    });
}

/// The custom-track picker, or a muted hint when the song has no file yet.
pub fn subtitle_track_combo(
    ui: &mut egui::Ui,
    hub: &mut SubtitleHub,
    unity: &mut UnityBridge,
    width: f32,
    compact: bool,
) {
    let p = pal(ui);
    let size = if compact { 9.5 } else { 11.5 };
    if !hub.has_custom_tracks() {
        ui.label(RichText::new(t!("No custom sub")).size(size).color(p.weak))
            .on_hover_text(t!(
                "Export this song's lyrics, translate the file, then press ↻"
            ));
        return;
    }
    let selected = hub
        .selected_track()
        .map(|track| track.display_name.clone())
        .unwrap_or_default();
    let mut picked = hub.selected;
    egui::ComboBox::from_id_salt(if compact {
        "live_subtitle_track_combo_compact"
    } else {
        "live_subtitle_track_combo_full"
    })
    .selected_text(RichText::new(crate::ui_util::truncate(&selected, 22)).size(size))
    .width(width)
    .show_ui(ui, |ui| {
        for (index, track) in hub.tracks.iter().enumerate() {
            let label = format!("{} · {} cues", track.display_name, track.cue_count);
            if ui
                .selectable_label(picked == Some(index), label)
                .on_hover_text(track.path.display().to_string())
                .clicked()
            {
                picked = Some(index);
            }
        }
    });
    if picked != hub.selected {
        if let Some(index) = picked {
            hub.select_track(unity, index);
        }
    }
}

/// The `📝 Export` and `📁` buttons of the subtitle controls.
pub fn subtitle_export_row(
    ui: &mut egui::Ui,
    hub: &mut SubtitleHub,
    game: &GameAudioState,
    music_id: i32,
    duration_ms: Option<u32>,
    compact: bool,
) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        let height = if compact { COMPACT_ROW_HEIGHT } else { 22.0 };
        let size = if compact { 9.5 } else { 11.5 };
        let label = if compact { "📝" } else { "📝 Export Sub" };
        let export = egui::Button::new(RichText::new(t!(label)).size(size).color(p.accent))
            .min_size(vec2(if compact { 44.0 } else { 118.0 }, height))
            .corner_radius(CornerRadius::same(5));
        if ui
            .add_enabled(!hub.is_exporting(), export)
            .on_hover_text(t!(
                "Export this song's lyrics as an editable .srt in the subtitles folder"
            ))
            .clicked()
        {
            hub.request_export(game, music_id, duration_ms);
        }
        let folder = egui::Button::new(RichText::new("📁").size(size).color(p.text))
            .min_size(vec2(24.0, height))
            .corner_radius(CornerRadius::same(5));
        if ui
            .add(folder)
            .on_hover_text(t!("Open the subtitles folder in Windows Explorer"))
            .clicked()
        {
            hub.open_folder();
        }
        if hub.is_exporting() {
            ui.spinner();
        }
    });
}

/// The custom-subtitle font editor: family, size, weight, slant, colour and reset.
///
/// The controls stay dimmed while the game subtitles are on stage, because that style belongs
/// to the scene and must stay pixel-identical to the original.
pub fn subtitle_font_controls(
    ui: &mut egui::Ui,
    hub: &mut SubtitleHub,
    unity: &mut UnityBridge,
    compact: bool,
    width: f32,
) {
    let p = pal(ui);
    let active = hub.effective_source() == SubtitleSource::Custom;
    let tooltip = if active {
        t!("Font used by the custom subtitles")
    } else {
        t!("Switch to Custom subtitles to change their font")
    };
    ui.add_enabled_ui(active, |ui| {
        ui.spacing_mut().button_padding = vec2(4.0, 1.0);
        ui.spacing_mut().item_spacing.x = 3.0;
        let height = if compact { COMPACT_ROW_HEIGHT } else { 22.0 };
        let size = if compact { 9.5 } else { 11.5 };

        font_combo(ui, hub, unity, width, height, size, compact).on_hover_text(tooltip);

        if compact {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let mut changed = false;
                let step = egui::Button::new(RichText::new("−").size(size).color(p.text))
                    .min_size(vec2(20.0, height))
                    .corner_radius(CornerRadius::same(5));
                if ui
                    .add(step)
                    .on_hover_text(t!("Smaller subtitles"))
                    .clicked()
                {
                    hub.style.font_size = hub.style.font_size.saturating_sub(1).max(MIN_FONT_SIZE);
                    changed = true;
                }
                ui.label(
                    RichText::new(hub.style.font_size.to_string())
                        .size(size)
                        .color(p.text),
                )
                .on_hover_text(t!("Custom subtitle size (10 – 36)"));
                let plus = egui::Button::new(RichText::new("+").size(size).color(p.text))
                    .min_size(vec2(20.0, height))
                    .corner_radius(CornerRadius::same(5));
                if ui.add(plus).on_hover_text(t!("Larger subtitles")).clicked() {
                    hub.style.font_size = (hub.style.font_size + 1).min(MAX_FONT_SIZE);
                    changed = true;
                }

                let bold = toggle_button(ui, "B", hub.style.bold, height, size, p.accent);
                if bold.clicked() {
                    hub.style.bold = !hub.style.bold;
                    changed = true;
                }
                let italic = toggle_button(ui, "I", hub.style.italic, height, size, p.accent);
                if italic.clicked() {
                    hub.style.italic = !hub.style.italic;
                    changed = true;
                }
                if color_swatch(ui, hub, height, size) {
                    changed = true;
                }
                let reset = egui::Button::new(RichText::new("↺").size(size).color(p.weak))
                    .min_size(vec2(20.0, height))
                    .corner_radius(CornerRadius::same(5));
                if ui
                    .add(reset)
                    .on_hover_text(t!("Reset the custom subtitle font"))
                    .clicked()
                {
                    hub.reset_style(unity);
                }
                if changed {
                    hub.commit_style(unity);
                }
            });
        } else {
            ui.horizontal(|ui| {
                ui.label(RichText::new(t!("Size:")).size(size).color(p.weak));
                let mut font_size = hub.style.font_size as f32;
                let slider =
                    egui::Slider::new(&mut font_size, MIN_FONT_SIZE as f32..=MAX_FONT_SIZE as f32)
                        .step_by(1.0)
                        .show_value(true);
                if ui.add_sized(vec2(150.0, height), slider).changed() {
                    hub.style.font_size = font_size
                        .round()
                        .clamp(MIN_FONT_SIZE as f32, MAX_FONT_SIZE as f32)
                        as u32;
                    hub.commit_style(unity);
                }
                let bold = toggle_button(ui, "B", hub.style.bold, height, size, p.accent);
                if bold.clicked() {
                    hub.style.bold = !hub.style.bold;
                    hub.commit_style(unity);
                }
                let italic = toggle_button(ui, "I", hub.style.italic, height, size, p.accent);
                if italic.clicked() {
                    hub.style.italic = !hub.style.italic;
                    hub.commit_style(unity);
                }
            });
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(t!("Color:")).size(size).color(p.weak));
                if color_swatch(ui, hub, height, size) {
                    hub.commit_style(unity);
                }
                let reset =
                    egui::Button::new(RichText::new(t!("↺ Reset style")).size(size).color(p.weak))
                        .min_size(vec2(0.0, height))
                        .corner_radius(CornerRadius::same(5));
                if ui
                    .add(reset)
                    .on_hover_text(t!("Reset the custom subtitle font and colour"))
                    .clicked()
                {
                    hub.reset_style(unity);
                }
            });
        }
    });
}

/// The pop-up's full `📝 SUBTITLES & FONT` card body.
pub fn subtitle_card_body(
    ui: &mut egui::Ui,
    hub: &mut SubtitleHub,
    unity: &mut UnityBridge,
    game: &GameAudioState,
    music_id: i32,
    duration_ms: Option<u32>,
) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        let (text, color) = match hub.effective_source() {
            SubtitleSource::Custom => (
                tf!("Custom · {}", hub.track_label().unwrap_or_default()),
                p.accent,
            ),
            SubtitleSource::Game => (t!("Game subtitles").to_string(), p.weak),
        };
        ui.label(RichText::new(text).size(12.0).color(color).strong());
        if hub.is_scanning() || hub.is_exporting() {
            ui.spinner();
        }
    });

    ui.add_space(5.0);
    subtitle_source_row(ui, hub, unity, false);
    ui.add_space(3.0);
    subtitle_track_combo(ui, hub, unity, 300.0, false);
    ui.add_space(4.0);
    subtitle_export_row(ui, hub, game, music_id, duration_ms, false);

    if hub.selected_is_original() {
        ui.add_space(4.0);
        ui.label(
            RichText::new(t!(
                "This file is the exported game lyrics. Translate it, save it, then press ↻."
            ))
            .size(11.0)
            .color(p.warn),
        );
    }

    ui.add_space(6.0);
    ui.separator();
    ui.add_space(4.0);
    subtitle_font_controls(ui, hub, unity, false, 260.0);

    ui.add_space(4.0);
    ui.label(
        RichText::new(tf!("Subtitle files: {}", hub.folder().display()))
            .size(10.5)
            .color(p.weak),
    )
    .on_hover_text(t!(
        "Custom subtitle files are never written into the game folder."
    ));
}

/// The toolbar's compact `Game/Custom` pill; drawn only while the song has a subtitle file.
pub fn subtitle_pill(ui: &mut egui::Ui, hub: &mut SubtitleHub, unity: &mut UnityBridge) {
    if !hub.has_custom_tracks() {
        return;
    }
    let p = pal(ui);
    let custom = hub.effective_source() == SubtitleSource::Custom;
    let button = egui::Button::new(RichText::new(t!("Sub")).size(12.5).color(if custom {
        p.accent
    } else {
        p.weak
    }))
    .fill(if custom {
        p.accent.gamma_multiply(0.18)
    } else {
        Color32::TRANSPARENT
    })
    .corner_radius(CornerRadius::same(6));
    if ui
        .add(button)
        .on_hover_text(if custom {
            t!("Show the game subtitles again")
        } else {
            t!("Show the custom subtitle file on the 3D stage")
        })
        .clicked()
    {
        hub.toggle_source(unity);
    }
}

/// A small font-family menu: the bundled SIL OFL 1.1 families first, then the OS fonts.
fn font_combo(
    ui: &mut egui::Ui,
    hub: &mut SubtitleHub,
    unity: &mut UnityBridge,
    width: f32,
    height: f32,
    size: f32,
    compact: bool,
) -> egui::Response {
    let p = pal(ui);
    let builtin = hub.builtin_fonts(unity);
    let system: Vec<String> = hub.system_fonts(unity).to_vec();
    let mut picked = hub.style.font_family.clone();
    let button = egui::Button::new(
        RichText::new(format!(
            "{} {}",
            if compact { "Font:" } else { "" },
            crate::ui_util::truncate(&hub.style.font_family, if compact { 12 } else { 24 })
        ))
        .size(size)
        .color(p.text),
    )
    .truncate()
    .fill(p.input)
    .stroke(Stroke::new(1.0, p.border))
    .min_size(vec2(width, height))
    .corner_radius(CornerRadius::same(5));
    let mut response = ui.add_sized(vec2(width, height), button);
    egui::Popup::menu(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .show(|ui| {
            ui.set_min_width(180.0);
            ui.label(
                RichText::new(t!("Bundled (free licenses)"))
                    .size(10.5)
                    .color(p.weak),
            );
            for family in &builtin {
                if ui
                    .selectable_label(picked == *family, family.as_str())
                    .clicked()
                {
                    picked = family.clone();
                }
            }
            if !system.is_empty() {
                ui.separator();
                ui.label(
                    RichText::new(t!("Installed on this PC"))
                        .size(10.5)
                        .color(p.weak),
                );
                egui::ScrollArea::vertical()
                    .max_height(FONT_MENU_MAX_HEIGHT)
                    .show(ui, |ui| {
                        for family in &system {
                            if ui
                                .selectable_label(picked == *family, family.as_str())
                                .clicked()
                            {
                                picked = family.clone();
                            }
                        }
                    });
            }
        });
    if picked != hub.style.font_family {
        hub.style.font_family = picked;
        hub.commit_style(unity);
        response.mark_changed();
    }
    response
}

/// A `B` / `I` latch button, lit in the accent colour while its flag is on.
fn toggle_button(
    ui: &mut egui::Ui,
    label: &str,
    on: bool,
    height: f32,
    size: f32,
    accent: Color32,
) -> egui::Response {
    let p = pal(ui);
    let text = RichText::new(label)
        .size(size)
        .strong()
        .color(if on { accent } else { p.weak });
    let text = if label == "I" { text.italics() } else { text };
    ui.add(
        egui::Button::new(text)
            .fill(if on {
                accent.gamma_multiply(0.16)
            } else {
                Color32::TRANSPARENT
            })
            .stroke(Stroke::new(
                1.0,
                if on {
                    accent.gamma_multiply(0.6)
                } else {
                    p.border
                },
            ))
            .min_size(vec2(20.0, height))
            .corner_radius(CornerRadius::same(5)),
    )
}

/// The `●▾` colour swatch of the font editor; returns `true` when the colour changed.
fn color_swatch(ui: &mut egui::Ui, hub: &mut SubtitleHub, height: f32, size: f32) -> bool {
    let p = pal(ui);
    let current = hub.style.color_hex.clone();
    let swatch = subtitles::parse_hex_color(&current)
        .map(|(r, g, b)| Color32::from_rgb(r, g, b))
        .unwrap_or(p.text);
    let button = egui::Button::new(RichText::new("●▾").size(size).color(swatch))
        .fill(p.input)
        .stroke(Stroke::new(1.0, p.border))
        .min_size(vec2(30.0, height))
        .corner_radius(CornerRadius::same(5));
    let response = ui
        .add(button)
        .on_hover_text(t!("Custom subtitle text color"));
    let mut picked: Option<String> = None;
    egui::Popup::menu(&response)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .show(|ui| {
            ui.set_min_width(140.0);
            for preset in COLOR_PRESETS {
                let color = subtitles::parse_hex_color(preset.hex)
                    .map(|(r, g, b)| Color32::from_rgb(r, g, b))
                    .unwrap_or(p.text);
                let label = format!("● {}", preset.label());
                if ui
                    .selectable_label(
                        current.eq_ignore_ascii_case(preset.hex),
                        RichText::new(label).color(color),
                    )
                    .clicked()
                {
                    picked = Some(preset.hex.to_string());
                }
            }
        });
    match picked {
        Some(hex) => {
            hub.style.color_hex = hex;
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(dir: &Path, name: &str, body: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, body).unwrap();
        path
    }

    /// A tiny unique temp folder for the scan tests.
    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("umayu_sub_ui_{tag}_{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn hub_defaults_start_on_game_with_the_plan_style() {
        let default_style = SubtitleFontStyle::default();
        assert_eq!(default_style.font_family, subtitles::DEFAULT_FONT_FAMILY);
        assert_eq!(default_style.font_size, subtitles::DEFAULT_FONT_SIZE);

        let hub = SubtitleHub::new();
        assert_eq!(hub.effective_source(), SubtitleSource::Game);
        assert!(!hub.has_custom_tracks());
        assert!(hub.preview_text(1_000).is_none());
        assert_eq!(hub.style, SubtitleFontStyle::load());
    }

    #[test]
    fn custom_without_cues_falls_back_to_game() {
        let mut hub = SubtitleHub::new();
        hub.source = SubtitleSource::Custom;
        hub.tracks.push(CustomSubtitleTrack {
            id: "m1181_vi.srt".to_string(),
            display_name: "vi (.srt)".to_string(),
            path: PathBuf::from("m1181_vi.srt"),
            format: subtitles::SubtitleFormat::Srt,
            cue_count: 0,
            modified_secs: 0,
        });
        assert_eq!(hub.effective_source(), SubtitleSource::Game);
        hub.cues.push(SubtitleCue::new(1_000, 2_000, "line"));
        assert_eq!(hub.effective_source(), SubtitleSource::Custom);
        assert_eq!(hub.preview_text(1_500), Some("line"));
        assert!(hub.preview_text(2_500).is_none());
    }

    #[test]
    fn scan_finds_the_song_file_and_its_cues() {
        let dir = temp_dir("scan");
        write_file(
            &dir,
            "m1181_vi.srt",
            "1\r\n00:00:01,000 --> 00:00:03,000\r\nXin chào\r\n",
        );
        write_file(
            &dir,
            "m1010_vi.srt",
            "1\r\n00:00:01,000 --> 00:00:02,000\r\nx\r\n",
        );
        let songs = scan_song_in(&dir, 1181, None);
        assert_eq!(songs.tracks.len(), 1);
        assert_eq!(songs.tracks[0].id, "m1181_vi.srt");
        assert_eq!(songs.selected, Some(0));
        assert_eq!(songs.cues.len(), 1);
        assert_eq!(songs.cues[0].text, "Xin chào");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn scan_prefers_the_remembered_track() {
        let dir = temp_dir("remembered");
        write_file(
            &dir,
            "m1181_vi.srt",
            "1\r\n00:00:01,000 --> 00:00:02,000\r\nvi\r\n",
        );
        write_file(
            &dir,
            "m1181_en.srt",
            "1\r\n00:00:01,000 --> 00:00:02,000\r\nen\r\n",
        );
        let songs = scan_song_in(&dir, 1181, Some("m1181_en.srt"));
        let index = songs.selected.expect("a track must be selected");
        assert_eq!(songs.tracks[index].id, "m1181_en.srt");
        assert_eq!(songs.cues[0].text, "en");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Runs the same discovery pipeline the worker thread runs, against an explicit folder.
    fn scan_song_in(dir: &Path, music_id: i32, remembered: Option<&str>) -> SongTracks {
        let tracks = discover_custom_subtitles(dir, music_id);
        let selected = pick_track_with(&tracks, remembered)
            .and_then(|track| tracks.iter().position(|candidate| candidate.id == track.id));
        let cues = selected
            .and_then(|index| tracks.get(index))
            .and_then(|track| parse_subtitle_file(&track.path).ok())
            .unwrap_or_default();
        SongTracks {
            tracks,
            selected,
            cues,
        }
    }

    /// Exports one song into the real `exports/subtitles` folder, the way the Export button does.
    ///
    /// Ignored by default: it needs the game installed and writes into the user's own subtitles
    /// folder (which is gitignored). `UMAYU_SUBTITLE_SONG` picks the song; 1181 is only the
    /// default target the phase's end-to-end script records.
    #[test]
    #[ignore = "writes into the real exports/subtitles folder and needs the game installed"]
    fn real_song_export_writes_into_the_subtitles_folder() {
        let music_id: i32 = std::env::var("UMAYU_SUBTITLE_SONG")
            .ok()
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(1181);
        // Pick the installation that actually ships this song's lyrics asset: the machine can
        // have several (Global, Steam JP, DMM JP) and only one of them carries a given song.
        let asset = format!("live/musicscores/m{music_id}/m{music_id}_lyrics");
        let mut found = None;
        for install in crate::gameaudio::gamedir::detect_installations()
            .into_iter()
            .filter(|install| install.is_valid())
        {
            let Ok(entries) = crate::gameaudio::meta::load_manifest(
                &install.path.join("meta"),
                None,
                Some(crate::gameaudio::MANIFEST_SQL_FILTER),
            ) else {
                continue;
            };
            if entries.iter().any(|entry| entry.name == asset) {
                found = Some((install, entries));
                break;
            }
        }
        let (install, entries) =
            found.expect("no detected installation carries this song's lyrics asset");

        let dir = resolve_subtitles_dir(configured_subtitles_dir().as_deref());
        let outcome = subtitles::export_song_subtitles_from_game(
            &install.path,
            &dir,
            music_id,
            &entries,
            None,
        )
        .expect("export the song's lyrics");
        assert!(outcome.path.exists(), "the export must exist on disk");
        assert!(outcome.cue_count > 0, "the export must carry cues");
        let text = std::fs::read_to_string(&outcome.path).expect("read the export back");
        assert!(text.contains("-->"), "the export must be SubRip");
        assert_eq!(
            parse_subtitle_file(&outcome.path)
                .expect("re-parse the export")
                .len(),
            outcome.cue_count,
            "the export must round-trip"
        );
        eprintln!(
            "#{music_id}: exported {} ({} cues, preserved_existing = {})",
            outcome.path.display(),
            outcome.cue_count,
            outcome.preserved_existing
        );
    }
}
