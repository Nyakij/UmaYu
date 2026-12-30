//! Music tab: game audio library (Files browser, Jukebox, and Live music player).

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;

use eframe::egui::{self, Align, Color32, CornerRadius, Layout, Margin, RichText, Stroke, vec2};
use egui_extras::{Column, TableBuilder};

use crate::collection_kit as kit;
use crate::gameaudio::mixer::{CueInfo, PlaybackState};
use crate::gameaudio::{GameAudioState, JukeboxVersion, ManifestEntry, PlaybackSource};
use crate::theme::{Palette, pal};
use crate::ui_util::{card, empty_state, primary_button, segmented, semibold};
use crate::{App, Tab};

/// Pressing "previous" this far into a song rewinds it instead of moving a track back.
const REWIND_INSTEAD_OF_PREV_SECS: f32 = 3.0;

/// Width of the Jukebox filter sidebar, in points.
const SIDEBAR_WIDTH: f32 = 225.0;
/// Width of the Jukebox now-playing deck, in points.
const DECK_WIDTH: f32 = 350.0;
/// Below this available width the sidebar and the deck both shrink (down to 960 × 600 windows).
const COMPACT_LAYOUT_WIDTH: f32 = 1150.0;
/// Inner padding of each Jukebox panel frame, in points.
const PANEL_PADDING: f32 = 10.0;
/// The song table never shrinks below this width; the deck yields first.
const MIN_TABLE_WIDTH: f32 = 400.0;
/// The deck never shrinks below this width.
const MIN_DECK_WIDTH: f32 = 240.0;
/// Height of the deck column below which the player switches to its compact stack (matched to
/// the 960 × 600 minimum window, where a full-size stack would push the controls off screen).
const TIGHT_DECK_HEIGHT: f32 = 400.0;

/// Paints the rounded card a Music panel sits on (fill, border, corner radius).
fn paint_panel(ui: &egui::Ui, rect: egui::Rect, fill: Color32, border: Color32) {
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(10), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(10),
        Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
}

/// Paints the small active-accent "now playing" indicator over a track cover, so the row that
/// the mixer is really on is unmistakable in the list.
fn paint_now_playing_badge(ui: &egui::Ui, cover: egui::Rect, playing: bool) {
    let p = pal(ui);
    let size = vec2(13.0, 13.0);
    let badge = egui::Rect::from_min_size(
        cover.right_bottom() - vec2(size.x + 1.0, size.y + 1.0),
        size,
    );
    ui.painter()
        .rect_filled(badge, CornerRadius::same(3), p.accent);
    ui.painter().text(
        badge.center(),
        egui::Align2::CENTER_CENTER,
        if playing { "▶" } else { "⏸" },
        egui::FontId::proportional(9.0),
        p.on_accent,
    );
}

/// One `▶ S` / `▶ G` quick-play pill: dimmed while the version is missing on disk, accent-filled
/// while that is the version the mixer actually decoded for this song.
fn version_quick_button(
    label: &str,
    ready: bool,
    active: bool,
    p: Palette,
) -> egui::Button<'static> {
    let text = RichText::new(label.to_string())
        .size(11.0)
        .color(if active { p.on_accent } else { p.text });
    let fill = if active {
        p.accent
    } else if ready {
        p.raised
    } else {
        p.input.gamma_multiply(0.3)
    };
    egui::Button::new(text)
        .fill(fill)
        .corner_radius(CornerRadius::same(4))
        .min_size(vec2(28.0, 20.0))
}

/// The sub-tabs under the Music tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum MusicSubTab {
    Files,
    Jukebox,
}

/// Repeat behaviour of the Jukebox queue.
///
/// `One` hands the repeat to the mixer (the HCA/mixer loop is seamless), while `All` wraps the
/// queue when playback reaches its end.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum LoopMode {
    /// Stop when the queue runs out.
    #[default]
    Off,
    /// Wrap to the first song after the last one.
    All,
    /// Keep repeating the current song.
    One,
}

impl LoopMode {
    /// The next mode in the `Off → All → One → Off` cycle.
    fn next(self) -> Self {
        match self {
            LoopMode::Off => LoopMode::All,
            LoopMode::All => LoopMode::One,
            LoopMode::One => LoopMode::Off,
        }
    }
}

/// Which way playback moved, so the player can burst-spin and slide its labels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TrackDirection {
    Next,
    Prev,
}

/// Request sent to the background filtering thread.
struct FilterRequest {
    entries: Arc<Vec<ManifestEntry>>,
    search: String,
    category: String,
    only_downloaded: bool,
    game_dir: PathBuf,
}

/// Request sent to background cue inspection thread.
struct CueInspectRequest {
    entry: ManifestEntry,
    companion_awb: Option<ManifestEntry>,
    game_dir: PathBuf,
}

/// State for the Music tab.
pub(crate) struct MusicTabState {
    pub sub_tab: MusicSubTab,
    pub search: String,
    pub category: String,
    pub only_downloaded: bool,
    pub selected_entry: Option<ManifestEntry>,
    pub cues: Option<Vec<CueInfo>>,
    pub is_loading_cues: bool,
    pub cues_error: Option<String>,
    pub filtered_entries: Vec<ManifestEntry>,
    pub is_filtering: bool,
    pub juke_search: String,
    pub juke_only_downloaded: bool,
    pub juke_hide_hidden: bool,
    pub juke_selected_id: Option<i32>,
    pub juke_version: JukeboxVersion,
    /// Jukebox auto-advance queue: `(music_id, version)` pairs in the order
    /// the songs were shown when playback started.
    pub juke_queue: Vec<(i32, JukeboxVersion)>,
    /// Index into `juke_queue` of the song that is currently playing.
    pub juke_queue_pos: usize,
    /// One-shot request to scroll the playing row into view after playback moved on its own
    /// (auto-advance, tray skip). Cleared as soon as the list honours it.
    pub juke_scroll_to_playing: bool,
    /// Whether the queue order is shuffled.
    pub juke_shuffled: bool,
    /// Repeat mode of the queue.
    pub juke_loop_mode: LoopMode,
    /// The unshuffled queue, kept so turning shuffle off restores the original order.
    pub juke_natural_order: Vec<(i32, JukeboxVersion)>,
    /// Which way playback last moved (drives the player's burst spin and label slide).
    pub juke_last_direction: Option<TrackDirection>,
    /// Smooth animation state of the Jukebox hero player.
    pub player_anim: crate::music_player_ui::MusicPlayerAnimState,
    /// Whether the global persistent music bar is folded into its compact pill.
    pub player_collapsed: bool,
    /// Whether playback controls are detached into the floating mini-player viewport.
    pub detached_player: bool,
    /// Whether the detached viewport was shown on the previous frame.
    pub detached_viewport_open: bool,
    /// State handed to the deferred detached mini-player viewport pass.
    pub detached_shared: Arc<Mutex<crate::music_player_ui::DetachedPlayerShared>>,
    /// Music ids in the order the Jukebox table currently shows them; the
    /// snapshot source for rebuilding the auto-advance queue.
    juke_visible_ids: Vec<i32>,
    pub textures: crate::gameaudio::TextureManager,
    pub last_readiness_version: u64,
    last_filter_key: (String, String, bool, usize),
    tx_filter: Sender<FilterRequest>,
    rx_filter: Receiver<Vec<ManifestEntry>>,
    tx_cue: Sender<CueInspectRequest>,
    rx_cue: Receiver<(i64, Result<Vec<CueInfo>, String>)>,
}

impl Default for MusicTabState {
    fn default() -> Self {
        let (tx_filter, rx_filter_worker) = channel::<FilterRequest>();
        let (tx_filter_worker_out, rx_filter) = channel::<Vec<ManifestEntry>>();

        thread::spawn(move || {
            while let Ok(req) = rx_filter_worker.recv() {
                let search_lower = req.search.trim().to_lowercase();
                let cat = req.category.as_str();
                let only_dl = req.only_downloaded;
                let game_dir = req.game_dir;

                // Collect set of companion AWB names to avoid duplicate rows for ACB+AWB pairs
                let mut companion_awbs = std::collections::HashSet::new();
                for e in req.entries.iter() {
                    if let Some(base) = e.name.strip_suffix(".acb") {
                        companion_awbs.insert(format!("{base}.awb"));
                    }
                }

                let filtered: Vec<ManifestEntry> = req
                    .entries
                    .iter()
                    .filter(|e| {
                        // Only audio assets under sound/ in Files sub-tab
                        if !e.name.starts_with("sound/") {
                            return false;
                        }

                        // Hide companion AWB files from main list since their parent ACB wraps them
                        if companion_awbs.contains(&e.name) {
                            return false;
                        }

                        // Category filter
                        if cat != "all" {
                            let prefix = format!("sound/{cat}/");
                            if !e.name.starts_with(&prefix) {
                                return false;
                            }
                        }

                        // Download state filter
                        if only_dl && e.state != 1 && !e.exists_on_disk(&game_dir) {
                            return false;
                        }

                        // Text search
                        if !search_lower.is_empty() {
                            let name_lower = e.name.to_lowercase();
                            if !name_lower.contains(&search_lower) {
                                return false;
                            }
                        }

                        true
                    })
                    .cloned()
                    .collect();

                let _ = tx_filter_worker_out.send(filtered);
            }
        });

        let (tx_cue, rx_cue_worker) = channel::<CueInspectRequest>();
        let (tx_cue_worker_out, rx_cue) = channel::<(i64, Result<Vec<CueInfo>, String>)>();

        thread::spawn(move || {
            while let Ok(req) = rx_cue_worker.recv() {
                let entry_id = req.entry.id;
                let res = (|| -> Result<Vec<CueInfo>, String> {
                    if req.entry.name.ends_with(".acb") {
                        let prep = crate::gameaudio::mixer::prepare_acb_file(
                            &req.game_dir,
                            &req.entry,
                            req.companion_awb.as_ref(),
                        )?;
                        crate::gameaudio::mixer::inspect_audio_file(&prep)
                    } else {
                        let path = req.entry.file_path(&req.game_dir);
                        crate::gameaudio::mixer::inspect_audio_file(&path)
                    }
                })();
                let _ = tx_cue_worker_out.send((entry_id, res));
            }
        });

        Self {
            sub_tab: MusicSubTab::Files,
            search: String::new(),
            category: "all".to_string(),
            only_downloaded: false,
            selected_entry: None,
            cues: None,
            is_loading_cues: false,
            cues_error: None,
            filtered_entries: Vec::new(),
            is_filtering: false,
            juke_search: String::new(),
            juke_only_downloaded: false,
            juke_hide_hidden: true,
            juke_selected_id: None,
            juke_version: JukeboxVersion::Short,
            juke_queue: Vec::new(),
            juke_queue_pos: 0,
            juke_scroll_to_playing: false,
            juke_shuffled: false,
            juke_loop_mode: LoopMode::default(),
            juke_natural_order: Vec::new(),
            juke_last_direction: None,
            player_anim: crate::music_player_ui::MusicPlayerAnimState::new(),
            player_collapsed: crate::settings::get("music_player_collapsed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            detached_player: false,
            detached_viewport_open: false,
            detached_shared: Arc::new(Mutex::new(
                crate::music_player_ui::DetachedPlayerShared::default(),
            )),
            juke_visible_ids: Vec::new(),
            textures: crate::gameaudio::TextureManager::default(),
            last_readiness_version: 0,
            last_filter_key: (String::new(), String::new(), false, 0),
            tx_filter,
            rx_filter,
            tx_cue,
            rx_cue,
        }
    }
}

impl MusicTabState {
    /// Polls background channel messages once per frame.
    pub fn poll(&mut self) {
        while let Ok(filtered) = self.rx_filter.try_recv() {
            self.filtered_entries = filtered;
            self.is_filtering = false;
        }

        while let Ok((entry_id, res)) = self.rx_cue.try_recv() {
            if let Some(curr) = &self.selected_entry {
                if curr.id == entry_id {
                    self.is_loading_cues = false;
                    match res {
                        Ok(cues) => {
                            self.cues = Some(cues);
                            self.cues_error = None;
                        }
                        Err(e) => {
                            self.cues = None;
                            self.cues_error = Some(e);
                        }
                    }
                }
            }
        }
    }

    /// Triggers a background filtering task if query inputs changed.
    pub fn trigger_filter(&mut self, entries: Arc<Vec<ManifestEntry>>, game_path: &str) {
        let key = (
            self.search.clone(),
            self.category.clone(),
            self.only_downloaded,
            entries.len(),
        );

        if key != self.last_filter_key || (self.filtered_entries.is_empty() && !entries.is_empty())
        {
            self.last_filter_key = key;
            self.is_filtering = true;
            let _ = self.tx_filter.send(FilterRequest {
                entries,
                search: self.search.clone(),
                category: self.category.clone(),
                only_downloaded: self.only_downloaded,
                game_dir: PathBuf::from(game_path),
            });
        }
    }

    /// Selects an audio entry and triggers background cue inspection.
    pub fn select_entry(
        &mut self,
        entry: ManifestEntry,
        companion: Option<ManifestEntry>,
        game_path: &str,
    ) {
        self.selected_entry = Some(entry.clone());
        self.cues = None;
        self.cues_error = None;
        self.is_loading_cues = true;

        let _ = self.tx_cue.send(CueInspectRequest {
            entry,
            companion_awb: companion,
            game_dir: PathBuf::from(game_path),
        });
    }

    /// Whether the Jukebox table has published its visible rows yet, so a queue can be built.
    pub fn juke_rows_ready(&self) -> bool {
        !self.juke_visible_ids.is_empty()
    }

    /// Rebuilds the jukebox auto-advance queue from the songs the Jukebox
    /// table currently shows, starting at `music_id`, so that when the song
    /// finishes with Loop off the next visible song plays automatically.
    ///
    /// With shuffle on the played song is pinned first and the rest is shuffled, so the
    /// behaviour matches turning shuffle on from the player.
    pub fn start_juke_queue(&mut self, music_id: i32, version: JukeboxVersion) {
        let ordered: Vec<(i32, JukeboxVersion)> =
            match self.juke_visible_ids.iter().position(|&id| id == music_id) {
                Some(pos) => self.juke_visible_ids[pos..]
                    .iter()
                    .chain(self.juke_visible_ids[..pos].iter())
                    .map(|&id| (id, version))
                    .collect(),
                None => vec![(music_id, version)],
            };

        self.juke_natural_order = ordered;
        self.juke_queue = if self.juke_shuffled {
            Self::shuffled_with_pinned_first(&self.juke_natural_order, music_id)
        } else {
            self.juke_natural_order.clone()
        };
        self.juke_queue_pos = 0;
        self.juke_last_direction = None;
    }

    /// `pinned` first, then every other entry in a Fisher-Yates shuffled order.
    ///
    /// The seed comes from the system clock: stdlib only, no extra crate, and a fresh order on
    /// every toggle is what makes repeated shuffles feel random.
    fn shuffled_with_pinned_first(
        natural: &[(i32, JukeboxVersion)],
        pinned: i32,
    ) -> Vec<(i32, JukeboxVersion)> {
        let mut first = None;
        let mut rest: Vec<(i32, JukeboxVersion)> = Vec::with_capacity(natural.len());
        for entry in natural {
            if first.is_none() && entry.0 == pinned {
                first = Some(*entry);
            } else {
                rest.push(*entry);
            }
        }

        let mut seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15)
            | 1;
        for i in (1..rest.len()).rev() {
            // xorshift64*: tiny, deterministic given the seed, and good enough to shuffle.
            seed ^= seed >> 12;
            seed ^= seed << 25;
            seed ^= seed >> 27;
            let j = (seed.wrapping_mul(0x2545_F491_4F6C_DD1D) % (i as u64 + 1)) as usize;
            rest.swap(i, j);
        }

        match first {
            Some(pin) => std::iter::once(pin).chain(rest).collect(),
            None => rest,
        }
    }

    /// Turns shuffle on (pinning the song that is playing first) or off (restoring the order
    /// the list showed, with the playing song selected again).
    pub fn toggle_shuffle(&mut self) {
        self.juke_shuffled = !self.juke_shuffled;
        if self.juke_queue.is_empty() {
            return;
        }

        let current = self.current_queue_entry();
        if self.juke_shuffled {
            let pinned = current.map(|(id, _)| id).unwrap_or(self.juke_queue[0].0);
            let natural = if self.juke_natural_order.len() == self.juke_queue.len() {
                self.juke_natural_order.clone()
            } else {
                self.juke_queue.clone()
            };
            self.juke_natural_order = natural;
            self.juke_queue = Self::shuffled_with_pinned_first(&self.juke_natural_order, pinned);
            self.juke_queue_pos = 0;
        } else {
            if !self.juke_natural_order.is_empty() {
                self.juke_queue = self.juke_natural_order.clone();
            }
            self.juke_queue_pos = current
                .and_then(|(id, _)| self.juke_queue.iter().position(|e| e.0 == id))
                .unwrap_or(0);
        }
    }

    /// The queue entry playback is on, if any.
    fn current_queue_entry(&self) -> Option<(i32, JukeboxVersion)> {
        self.juke_queue.get(self.juke_queue_pos).copied()
    }

    /// Cycles `Off → All → One → Off` and hands the single-song repeat to the mixer, whose loop
    /// is sample-accurate.
    pub fn cycle_loop_mode(&mut self, gameaudio: &mut GameAudioState) {
        self.juke_loop_mode = self.juke_loop_mode.next();
        gameaudio.set_loop(self.juke_loop_mode == LoopMode::One);
    }

    /// Plays the first playable song at or after `start_idx` of the active queue.
    ///
    /// Walks forward past songs that were removed from the master data or have neither the
    /// Short nor the Game-size audio on disk, so one missing track never stalls the queue.
    /// On success it synchronizes `juke_queue_pos`, `juke_selected_id` (the table highlight and
    /// the right-hand inspector) and requests a one-shot scroll to the playing row. When the
    /// queue runs out it drops the queue and returns `None`; the caller decides whether the
    /// current playback source is still valid (a finished track is not, a manual skip is).
    pub fn play_juke_queue_at(
        &mut self,
        start_idx: usize,
        gameaudio: &mut GameAudioState,
    ) -> Option<String> {
        self.play_juke_queue_from(start_idx, TrackDirection::Next, gameaudio)
    }

    /// Same walk as [`Self::play_juke_queue_at`], also recording which way playback moved and
    /// ringing the transition chime on a successful switch.
    fn play_juke_queue_from(
        &mut self,
        start_idx: usize,
        direction: TrackDirection,
        gameaudio: &mut GameAudioState,
    ) -> Option<String> {
        let mut idx = start_idx;
        while let Some(&(music_id, version)) = self.juke_queue.get(idx) {
            let Some(song) = gameaudio
                .master
                .jukebox_songs
                .iter()
                .find(|s| s.music_id == music_id)
                .cloned()
            else {
                idx += 1;
                continue;
            };
            if let Some(actual) = gameaudio.play_jukebox_song(&song, version) {
                self.adopt_juke_position(idx, music_id, actual);
                self.juke_last_direction = Some(direction);
                gameaudio.trigger_transition_chime();
                return Some(tf!("Now playing: {}", song.title));
            }
            idx += 1;
        }

        self.juke_queue.clear();
        self.juke_queue_pos = 0;
        None
    }

    /// Makes `idx` of the queue the current position and pulls the rest of the Music tab with it:
    /// the table highlight, the right-hand inspector and a one-shot scroll request. Both the
    /// auto-advance path and the tray's "Next track" go through here, so they cannot drift apart.
    fn adopt_juke_position(&mut self, idx: usize, music_id: i32, actual: JukeboxVersion) {
        if let Some(entry) = self.juke_queue.get_mut(idx) {
            entry.1 = actual;
        }
        self.juke_queue_pos = idx;
        self.juke_selected_id = Some(music_id);
        self.juke_scroll_to_playing = true;
    }

    /// Advances the jukebox queue when the playing track finished (Loop off).
    /// Returns a "Now playing" toast message when the next song starts; does
    /// nothing while a queue is active but the current song keeps looping.
    pub fn check_jukebox_advance(&mut self, gameaudio: &mut GameAudioState) -> Option<String> {
        if self.last_readiness_version != gameaudio.readiness_version {
            self.last_readiness_version = gameaudio.readiness_version;
            self.textures.clear_failed();
        }

        if self.juke_queue.is_empty() || !gameaudio.take_track_ended() {
            return None;
        }

        // `LoopMode::One` loops inside the mixer, so a finished track here means the queue
        // should move on: wrap with `All`, stop otherwise.
        if self.juke_loop_mode == LoopMode::All && self.juke_queue_pos + 1 >= self.juke_queue.len()
        {
            if let Some(msg) = self.play_juke_queue_from(0, TrackDirection::Next, gameaudio) {
                return Some(msg);
            }
        }

        let msg = self.play_juke_queue_at(self.juke_queue_pos + 1, gameaudio);
        if msg.is_none() {
            // The finished track left nothing to play, so no row may stay marked as playing.
            gameaudio.stop();
            self.player_anim.reset_track();
        }
        msg
    }

    /// The tray's "Next track" command: play the next song of the active jukebox queue
    /// (None, so nothing happens, without a queue). Shares the auto-advance path, so the
    /// table highlight, the detail panel and the scroll position always follow playback.
    pub fn skip_next(&mut self, gameaudio: &mut GameAudioState) -> Option<String> {
        if self.juke_queue.is_empty() {
            return None;
        }
        if self.juke_loop_mode == LoopMode::All && self.juke_queue_pos + 1 >= self.juke_queue.len()
        {
            return self.play_juke_queue_from(0, TrackDirection::Next, gameaudio);
        }
        self.play_juke_queue_at(self.juke_queue_pos + 1, gameaudio)
    }

    /// Rewinds the current song when it is past three seconds (the reference player's rule),
    /// otherwise moves to the previous track, wrapping to the last one under `LoopMode::All`.
    pub fn skip_prev(&mut self, gameaudio: &mut GameAudioState) -> Option<String> {
        if gameaudio.position_secs() > REWIND_INSTEAD_OF_PREV_SECS {
            gameaudio.seek(0.0);
            return None;
        }

        if self.juke_queue.is_empty() {
            gameaudio.seek(0.0);
            return None;
        }

        if self.juke_queue_pos == 0 {
            return if self.juke_loop_mode == LoopMode::All {
                self.play_juke_queue_from(
                    self.juke_queue.len() - 1,
                    TrackDirection::Prev,
                    gameaudio,
                )
            } else {
                gameaudio.seek(0.0);
                None
            };
        }

        self.play_juke_queue_from(self.juke_queue_pos - 1, TrackDirection::Prev, gameaudio)
    }
}

impl App {
    /// Main entry point for rendering the Music tab.
    pub(crate) fn music_tab(&mut self, ui: &mut egui::Ui) {
        self.music.poll();

        // Ensure background filter runs when manifest is loaded
        let manifest_arc = Arc::clone(&self.gameaudio.manifest_entries);
        self.music
            .trigger_filter(manifest_arc, &self.gameaudio.game_path);

        egui::Panel::top("music_bar")
            .frame(egui::Frame::new().inner_margin(Margin {
                left: 14,
                right: 18,
                top: 12,
                bottom: 10,
            }))
            .show(ui, |ui| self.music_bar(ui));

        // Central area rendering current sub-tab
        egui::CentralPanel::default()
            .frame(crate::page_frame())
            .show(ui, |ui| {
                let p = pal(ui);
                if !self.gameaudio.active_catalog().is_configured() {
                    let reg_label = self.gameaudio.active_region.label();
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        ui.label(
                            RichText::new(format!("⚠ {reg_label} {}", t!("game directory is not configured.")))
                                .size(18.0)
                                .color(p.warn)
                                .strong(),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(t!("Please configure the game Persistent directory in Settings → Game audio."))
                                .color(p.weak),
                        );
                        ui.add_space(16.0);
                        if ui.button(t!("⚙ Open Settings")).clicked() {
                            self.open_settings(crate::settings_page::SettingsPage::GameAudio);
                        }
                    });
                } else if let crate::gameaudio::GameAudioStatus::Error(err) = &self.gameaudio.status {
                    let reg_label = self.gameaudio.active_region.label();
                    let err_msg = err.clone();
                    let mut reload_clicked = false;
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        ui.label(
                            RichText::new(format!("⚠ {reg_label} {}: {err_msg}", t!("Error")))
                                .size(16.0)
                                .color(p.warn)
                                .strong(),
                        );
                        ui.add_space(16.0);
                        if ui.button(t!("🔄 Reload")).clicked() {
                            reload_clicked = true;
                        }
                    });
                    if reload_clicked {
                        self.gameaudio.start_load();
                    }
                } else if self.gameaudio.status == crate::gameaudio::GameAudioStatus::Loading {
                    let reg_label = self.gameaudio.active_region.label();
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        ui.spinner();
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(format!("{}: {reg_label}...", t!("Loading game data")))
                                .size(16.0)
                                .color(p.accent),
                        );
                    });
                } else {
                    match self.music.sub_tab {
                        MusicSubTab::Files => self.music_files_tab(ui),
                        MusicSubTab::Jukebox => self.music_jukebox_tab(ui),
                    }
                }
            });
    }

    /// Switches the active Game Audio region and resets sub-tab selections.
    pub(crate) fn switch_gameaudio_region(&mut self, region: crate::gameaudio::GameRegion) {
        if self.gameaudio.active_region == region {
            return;
        }
        self.gameaudio.set_active_region(region);
        self.music.selected_entry = None;
        self.music.cues = None;
        self.music.cues_error = None;
        self.music.is_loading_cues = false;
        self.music.filtered_entries.clear();
        self.music.last_filter_key = (String::new(), String::new(), false, 0);
        self.music.juke_selected_id = None;
        self.music.juke_queue.clear();
        self.music.textures.clear();
        self.live_tab.selected_music_id = None;
        self.live_tab.textures.clear();
        self.music.trigger_filter(
            Arc::clone(&self.gameaudio.manifest_entries),
            &self.gameaudio.game_path,
        );

        if !self.gameaudio.active_catalog().is_configured() {
            let label = region.label();
            self.toast(
                format!(
                    "{label} {}: {}",
                    t!("game directory is not configured."),
                    t!("Please configure it in Settings → Game audio.")
                ),
                crate::ui_util::ToastKind::Warn,
            );
        }
    }

    /// Top bar with sub-tabs, region switch, and mascot chibi.
    fn music_bar(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            ui.label(semibold(t!("🎵 Music"), 22.0));
            ui.add_space(4.0);
            crate::ui_util::badge(ui, t!("Beta"), p.accent);
            ui.add_space(10.0);

            let options = [
                (
                    MusicSubTab::Files,
                    tf!("📁 Files  {}", self.music.filtered_entries.len()),
                    t!("Browse and play game audio files (ACB/AWB)"),
                ),
                (
                    MusicSubTab::Jukebox,
                    tf!("📻 Jukebox  {}", self.gameaudio.master.jukebox_songs.len()),
                    t!("Game jukebox songs collection"),
                ),
            ];
            segmented(ui, &mut self.music.sub_tab, &options);

            ui.add_space(10.0);

            let mut current_reg = self.gameaudio.active_region;
            let reg_options = [
                (
                    crate::gameaudio::GameRegion::Global,
                    "Global".to_string(),
                    t!("Switch to Global game data"),
                ),
                (
                    crate::gameaudio::GameRegion::Jp,
                    "JP".to_string(),
                    t!("Switch to JP game data"),
                ),
            ];
            segmented(ui, &mut current_reg, &reg_options);
            if current_reg != self.gameaudio.active_region {
                self.switch_gameaudio_region(current_reg);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                crate::ui_util::header_chibi(ui);
                if self.gameaudio.is_exporting {
                    ui.label(
                        RichText::new(t!("⏳ Exporting WAV..."))
                            .color(p.accent)
                            .size(13.0),
                    );
                }
                if self.gameaudio.readiness.is_scanning {
                    ui.label(
                        RichText::new(t!("↻ Scanning disk..."))
                            .color(p.weak)
                            .size(12.0),
                    );
                } else if self.gameaudio.status == crate::gameaudio::GameAudioStatus::Ready {
                    if ui
                        .small_button(t!("↻ Rescan"))
                        .on_hover_text(t!("Rescan game files on disk to update downloaded status"))
                        .clicked()
                    {
                        self.gameaudio.start_readiness_scan();
                    }
                }
                if ui
                    .small_button(t!("📂 Export folder"))
                    .on_hover_text(t!(
                        "Open the WAV audio export directory in Windows Explorer"
                    ))
                    .clicked()
                {
                    if let Err(e) = self.gameaudio.open_export_dir() {
                        self.toast(e, crate::ui_util::ToastKind::Warn);
                    }
                }
            });
        });

        let explain = match self.music.sub_tab {
            MusicSubTab::Files => t!(
                "Browse CRIWARE audio files from game storage (ACB cue sheets and AWB containers). Select a file to inspect cues, play, or export WAV."
            ),
            MusicSubTab::Jukebox => t!(
                "Jukebox music collection: short and game-size versions with cuesheet linkage and instant playback."
            ),
        };
        ui.label(RichText::new(explain).size(13.0).color(p.weak));

        ui.add_space(5.0);
        let reg_label = self.gameaudio.active_region.label();
        egui::Frame::new()
            .fill(p.warn.gamma_multiply(if ui.visuals().dark_mode { 0.10 } else { 0.06 }))
            .stroke(Stroke::new(1.0, p.warn.gamma_multiply(if ui.visuals().dark_mode { 0.45 } else { 0.35 })))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin { left: 8, right: 8, top: 4, bottom: 4 })
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("💡").color(p.warn).size(12.5));
                    ui.label(
                        RichText::new(tf!(
                            "Recommendation: Open the {} game and download full in-game data so audio tracks, vocals, lyrics, and jacket/character art are fully available.",
                            reg_label,
                        ))
                        .size(12.0)
                        .color(p.warn),
                    )
                    .on_hover_text(t!(
                        "Missing game assets may cause certain songs, vocals, lyrics, or jacket/character images to be unavailable in Music."
                    ));
                });
            });
    }

    /// Sub-tab Files: left filter sidebar, middle file table, right cue detail.
    fn music_files_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            // 1. Sidebar filters
            egui::Frame::new()
                .inner_margin(Margin::same(PANEL_PADDING as i8))
                .fill(pal(ui).input.gamma_multiply(0.4))
                .corner_radius(CornerRadius::same(10))
                .stroke(Stroke::new(1.0, pal(ui).border))
                .show(ui, |ui| {
                    ui.allocate_ui_with_layout(
                        vec2(250.0, ui.available_height()),
                        Layout::top_down(Align::Min),
                        |ui| {
                            self.music_files_sidebar(ui);
                        },
                    );
                });

            ui.add_space(8.0);

            // 2. Middle file list & Right cue panel
            let total_w = ui.available_width();
            let has_selection = self.music.selected_entry.is_some();
            let list_w = if has_selection {
                (total_w * 0.52).max(360.0)
            } else {
                total_w
            };

            ui.allocate_ui_with_layout(
                vec2(list_w, ui.available_height()),
                Layout::top_down(Align::Min),
                |ui| {
                    self.music_files_list(ui);
                },
            );

            if has_selection {
                ui.add_space(8.0);
                egui::Frame::new()
                    .inner_margin(Margin::same(12))
                    .fill(pal(ui).surface)
                    .corner_radius(CornerRadius::same(10))
                    .stroke(Stroke::new(1.0, pal(ui).border))
                    .show(ui, |ui| {
                        ui.allocate_ui_with_layout(
                            vec2(ui.available_width(), ui.available_height()),
                            Layout::top_down(Align::Min),
                            |ui| {
                                self.music_files_detail(ui);
                            },
                        );
                    });
            }
        });
    }

    /// Sidebar controls for search, category, and download filters.
    fn music_files_sidebar(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let focus = self.focus_search.take();

        ui.label(semibold(t!("Filters"), 14.0));
        ui.add_space(6.0);

        // Search box with Ctrl+F focus
        kit::search_box(
            ui,
            &mut self.music.search,
            t!("🔍 Search file name (Ctrl+F)"),
            focus,
        );

        ui.add_space(12.0);
        crate::ui_util::section_label(ui, "CATEGORY", "Filter by game audio folder category");
        ui.add_space(4.0);

        let categories = [
            ("all", "📋 All", "All sound files"),
            ("b", "🎵 BGM", "Background music"),
            ("c", "🎬 Cutin", "Cut-in scene sounds"),
            ("j", "🔔 Jingle", "Short jingles and fanfares"),
            ("l", "🎤 Live", "Live music archives"),
            ("s", "⚙ System", "System sound effects"),
            ("v", "🗣 Voice", "Character voice lines"),
        ];

        for (code, label, hover) in categories {
            let selected = self.music.category == code;
            let text =
                RichText::new(t!(label))
                    .size(13.5)
                    .color(if selected { p.text } else { p.weak });

            let btn = egui::Button::new(text)
                .fill(if selected {
                    p.raised
                } else {
                    Color32::TRANSPARENT
                })
                .stroke(if selected {
                    Stroke::new(1.0, p.accent.gamma_multiply(0.7))
                } else {
                    Stroke::NONE
                })
                .corner_radius(CornerRadius::same(6))
                .min_size(vec2(ui.available_width(), 26.0));

            if ui.add(btn).on_hover_text(t!(hover)).clicked() {
                self.music.category = code.to_string();
            }
        }

        ui.add_space(14.0);
        crate::ui_util::section_label(ui, "STORAGE", "Filter by local file download status");
        ui.add_space(4.0);

        ui.checkbox(&mut self.music.only_downloaded, t!("Downloaded files only"))
            .on_hover_text(t!(
                "Only show audio files that are downloaded and present on disk"
            ));

        ui.add_space(16.0);

        // Stats summary badge
        let matching = self.music.filtered_entries.len();
        let total = self.gameaudio.manifest_entries.len();
        let stats_text = tf!("Showing {} of {} files", matching, total);
        ui.label(RichText::new(stats_text).size(12.0).color(p.weak));

        if !self.music.search.is_empty()
            || self.music.category != "all"
            || self.music.only_downloaded
        {
            ui.add_space(8.0);
            if ui
                .button(
                    RichText::new(t!("✕ Reset filters"))
                        .size(12.5)
                        .color(p.accent),
                )
                .clicked()
            {
                self.music.search.clear();
                self.music.category = "all".to_string();
                self.music.only_downloaded = false;
            }
        }
    }

    /// Middle column: Table of matching audio files.
    fn music_files_list(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);

        if self.music.filtered_entries.is_empty() {
            if self.music.is_filtering {
                ui.vertical_centered(|ui| {
                    ui.add_space(40.0);
                    ui.spinner();
                    ui.add_space(8.0);
                    ui.label(t!("Filtering audio files..."));
                });
            } else {
                empty_state(
                    ui,
                    "🎵",
                    t!("No sound files found"),
                    t!("Try adjusting your search terms or clearing category filters."),
                );
            }
            return;
        }

        let selected_id = self.music.selected_entry.as_ref().map(|e| e.id);

        // The exact file + cue the mixer is on, so the right row and cue card can highlight it.
        let active_audio = matches!(
            self.gameaudio.playback_state(),
            PlaybackState::Playing | PlaybackState::Paused
        );
        let playing_file: Option<(i64, usize)> = match self.gameaudio.current_source() {
            crate::gameaudio::PlaybackSource::File {
                entry_id,
                cue_index,
            } if active_audio => Some((entry_id, cue_index)),
            _ => None,
        };

        let table = TableBuilder::new(ui)
            .striped(true)
            .resizable(false)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(56.0)) // Category tag
            .column(Column::remainder()) // Name
            .column(Column::exact(68.0)) // Size
            .column(Column::exact(92.0)); // Status

        table
            .header(24.0, |mut header| {
                header.col(|ui| {
                    ui.label(semibold(t!("Kind"), 12.0));
                });
                header.col(|ui| {
                    ui.label(semibold(t!("Asset Name"), 12.0));
                });
                header.col(|ui| {
                    ui.label(semibold(t!("Size"), 12.0));
                });
                header.col(|ui| {
                    ui.label(semibold(t!("Status"), 12.0));
                });
            })
            .body(|body| {
                let row_height = 30.0;
                let count = self.music.filtered_entries.len();

                body.rows(row_height, count, |mut row| {
                    let idx = row.index();
                    let entry = self.music.filtered_entries[idx].clone();
                    let is_selected = selected_id == Some(entry.id);
                    let playing_cue = playing_file
                        .filter(|(entry_id, _)| *entry_id == entry.id)
                        .map(|(_, cue)| cue);
                    let is_playing_row = playing_cue.is_some();
                    let is_playing_live =
                        is_playing_row && self.gameaudio.playback_state() == PlaybackState::Playing;

                    // Category tag code
                    let cat_tag = if entry.name.starts_with("sound/b/") {
                        "BGM"
                    } else if entry.name.starts_with("sound/c/") {
                        "CUT"
                    } else if entry.name.starts_with("sound/j/") {
                        "JNG"
                    } else if entry.name.starts_with("sound/l/") {
                        "LIVE"
                    } else if entry.name.starts_with("sound/s/") {
                        "SYS"
                    } else if entry.name.starts_with("sound/v/") {
                        "VOX"
                    } else {
                        "SND"
                    };

                    let file_stem = Path::new(&entry.name)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&entry.name);

                    let size_kb = entry.length as f64 / 1024.0;
                    let size_str = if size_kb >= 1024.0 {
                        format!("{:.1} MB", size_kb / 1024.0)
                    } else {
                        format!("{:.0} KB", size_kb)
                    };

                    let is_dl = entry.state == 1 || self.gameaudio.is_entry_on_disk(entry.id);

                    // Row column 1: Category Badge
                    row.col(|ui| {
                        let fill = if is_selected {
                            p.accent.gamma_multiply(0.2)
                        } else {
                            p.input
                        };
                        egui::Frame::new()
                            .fill(fill)
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(4, 2))
                            .show(ui, |ui| {
                                ui.label(RichText::new(cat_tag).size(10.5).color(if is_selected {
                                    p.accent
                                } else {
                                    p.weak
                                }));
                            });
                    });

                    // Row column 2: Asset Name
                    row.col(|ui| {
                        let text = if is_playing_row {
                            semibold(file_stem, 13.0)
                                .color(crate::theme::on_selection(p, ui.visuals().dark_mode))
                        } else {
                            RichText::new(file_stem).size(13.0).color(if is_selected {
                                p.accent
                            } else {
                                p.text
                            })
                        };
                        if ui
                            .selectable_label(is_selected || is_playing_row, text)
                            .on_hover_text(&entry.name)
                            .clicked()
                        {
                            let companion = self.gameaudio.find_companion_awb(&entry.name).cloned();
                            self.music.select_entry(
                                entry.clone(),
                                companion,
                                &self.gameaudio.game_path,
                            );
                        }
                    });

                    // Row column 3: Size
                    row.col(|ui| {
                        ui.label(RichText::new(size_str).size(11.5).color(p.weak));
                    });

                    // Row column 4: Download Status Badge & Quick play
                    row.col(|ui| {
                        ui.horizontal(|ui| {
                            if is_playing_row {
                                let (icon, color) = if is_playing_live {
                                    ("▶", p.accent)
                                } else {
                                    ("⏸", p.accent)
                                };
                                ui.label(RichText::new(icon).size(12.0).color(color))
                                    .on_hover_text(t!("Now playing"));
                            }
                            if is_dl {
                                ui.label(RichText::new(t!("✓ Ready")).size(11.5).color(p.good));
                                if ui
                                    .small_button("▶")
                                    .on_hover_text(t!("Play cue #0"))
                                    .clicked()
                                {
                                    self.music.juke_queue.clear();
                                    self.gameaudio.play_manifest_cue(&entry, 0);
                                }
                            } else {
                                ui.label(RichText::new(t!("⏳ Missing")).size(11.5).color(p.weak))
                                    .on_hover_text(t!(
                                        "Not downloaded in game. Download game data to play."
                                    ));
                            }
                        });
                    });
                });
            });
    }

    /// Right column: File information, Cues list, Play cue, Export WAV.
    fn music_files_detail(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let Some(entry) = self.music.selected_entry.clone() else {
            return;
        };

        let is_dl = entry.state == 1 || self.gameaudio.is_entry_on_disk(entry.id);

        // Header info
        ui.horizontal(|ui| {
            ui.label(semibold(t!("Track Details"), 16.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button(RichText::new("✕").size(14.0).color(p.weak))
                    .clicked()
                {
                    self.music.selected_entry = None;
                    self.music.cues = None;
                }
            });
        });

        ui.add_space(8.0);

        // Metadata Card
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(semibold(t!("Asset:"), 12.5));
                ui.label(RichText::new(&entry.name).size(12.5).color(p.text));
            });
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(semibold(t!("Length:"), 12.0));
                let kb = entry.length as f64 / 1024.0;
                ui.label(
                    RichText::new(format!("{kb:.1} KB ({})", entry.length))
                        .size(12.0)
                        .color(p.weak),
                );
            });
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.label(semibold(t!("Storage hash:"), 11.5));
                ui.label(RichText::new(&entry.hash_name).size(11.5).color(p.weak));
            });
        });

        ui.add_space(10.0);

        if !is_dl {
            // Not downloaded notice
            egui::Frame::new()
                .fill(p.surface.gamma_multiply(0.7))
                .stroke(Stroke::new(1.0, p.accent.gamma_multiply(0.4)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.label(RichText::new(t!("⚠️ File not downloaded in game")).size(14.0).color(p.accent));
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(t!(
                            "This audio file is registered in the game's manifest database but its data file is not present on your PC. Please download additional assets within the game to enable playback."
                        ))
                        .size(12.5)
                        .color(p.weak),
                    );
                });
            return;
        }

        // Action Toolbar
        ui.horizontal(|ui| {
            let play_btn = primary_button(ui, t!("▶ Play cue #0"), 13.0);
            if ui.add(play_btn).clicked() {
                self.music.juke_queue.clear();
                self.gameaudio.play_manifest_cue(&entry, 0);
            }

            if ui
                .button(RichText::new(t!("💾 Export all WAV")).size(13.0))
                .on_hover_text(t!("Export all waves in this file to exports/audio/files/"))
                .clicked()
            {
                if let Some(cues) = &self.music.cues {
                    let out_dir = self
                        .gameaudio
                        .export_category_dir(crate::gameaudio::ExportCategory::Files);
                    for cue in cues {
                        let base_name = Path::new(&entry.name)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("track");
                        let out_file = out_dir.join(format!("{}_{}.wav", base_name, cue.name));
                        self.gameaudio
                            .export_manifest_cue_wav(&entry, cue.index, out_file);
                    }
                    self.toast(
                        tf!("Queued all tracks for WAV export to {}.", out_dir.display()),
                        crate::ui_util::ToastKind::Success,
                    );
                }
            }
        });

        ui.add_space(12.0);
        ui.label(semibold(t!("Wave Cues"), 14.0));
        ui.add_space(4.0);

        // Cues List
        let cues_opt = self.music.cues.clone();
        if self.music.is_loading_cues {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add_space(6.0);
                ui.label(t!("Reading audio cues..."));
            });
        } else if let Some(err) = &self.music.cues_error {
            ui.label(
                RichText::new(format!("{}: {err}", t!("Cannot read cues")))
                    .size(12.5)
                    .color(p.bad),
            );
        } else if let Some(cues) = cues_opt {
            if cues.is_empty() {
                ui.label(t!("No audio waves inside this container."));
            } else {
                // The exact cue playing right now, so its card can show the active marker.
                let active_audio = matches!(
                    self.gameaudio.playback_state(),
                    PlaybackState::Playing | PlaybackState::Paused
                );
                let playing_cue = match self.gameaudio.current_source() {
                    crate::gameaudio::PlaybackSource::File {
                        entry_id,
                        cue_index,
                    } if active_audio && entry_id == entry.id => Some(cue_index),
                    _ => None,
                };
                let playing_live = self.gameaudio.playback_state() == PlaybackState::Playing;

                egui::ScrollArea::vertical()
                    .max_height(280.0)
                    .show(ui, |ui| {
                        for cue in cues {
                            let cue_idx = cue.index;
                            let cue_name = cue.name.clone();
                            let is_playing_cue = playing_cue == Some(cue_idx);

                            card(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("#{cue_idx}"))
                                            .size(13.0)
                                            .color(p.accent),
                                    );
                                    ui.add_space(4.0);
                                    if is_playing_cue {
                                        ui.label(
                                            RichText::new(if playing_live { "▶" } else { "⏸" })
                                                .size(12.0)
                                                .color(p.accent),
                                        )
                                        .on_hover_text(t!("Now playing"));
                                        ui.label(semibold(&cue_name, 13.0).color(p.accent_strong));
                                    } else {
                                        ui.label(RichText::new(&cue_name).size(13.0).color(p.text));
                                    }

                                    let kb = cue.size_bytes as f64 / 1024.0;
                                    ui.label(
                                        RichText::new(format!("{kb:.1} KB"))
                                            .size(11.5)
                                            .color(p.weak),
                                    );

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        // Export button
                                        if ui
                                            .button(RichText::new("💾").size(13.0))
                                            .on_hover_text(t!(
                                                "Export this track as 16-bit PCM WAV"
                                            ))
                                            .clicked()
                                        {
                                            let base_name = Path::new(&entry.name)
                                                .file_stem()
                                                .and_then(|s| s.to_str())
                                                .unwrap_or("track");
                                            let out_dir = self.gameaudio.export_category_dir(
                                                crate::gameaudio::ExportCategory::Files,
                                            );
                                            let out_file = out_dir
                                                .join(format!("{}_{}.wav", base_name, cue_name));
                                            self.gameaudio.export_manifest_cue_wav(
                                                &entry,
                                                cue_idx,
                                                out_file.clone(),
                                            );
                                            self.toast(
                                                tf!("Exporting to {}", out_file.display()),
                                                crate::ui_util::ToastKind::Info,
                                            );
                                        }

                                        // Play button
                                        if ui
                                            .button(RichText::new("▶").size(13.0))
                                            .on_hover_text(t!("Play this cue"))
                                            .clicked()
                                        {
                                            self.music.juke_queue.clear();
                                            self.gameaudio.play_manifest_cue(&entry, cue_idx);
                                        }
                                    });
                                });
                            });
                            ui.add_space(4.0);
                        }
                    });
            }
        }
    }

    /// Sub-tab Jukebox: left sidebar filters, middle song list, right detail & export panel.
    fn music_jukebox_tab(&mut self, ui: &mut egui::Ui) {
        // Balanced three-column studio layout: slim filters, the song table, and the hero deck
        // with the track inspector. The three panels are laid out from explicit rectangles
        // instead of a flowing horizontal row, so a wide table can never push the deck past the
        // window edge (the plain row overflowed the frame when the table's columns were wider
        // than their budget).
        let row = ui.available_rect_before_wrap().intersect(ui.clip_rect());
        let available = row.width();
        let compact = available < COMPACT_LAYOUT_WIDTH;
        let sidebar_w = if compact { 200.0 } else { SIDEBAR_WIDTH };
        let gap = 8.0;
        let frame_pad = 2.0 * PANEL_PADDING;
        // The deck never drops below MIN_DECK_WIDTH and the table never below MIN_TABLE_WIDTH;
        // the deck is squeezed first because the song list needs its columns.
        let deck_w = if compact { 300.0 } else { DECK_WIDTH }.min(
            (available - sidebar_w - frame_pad * 2.0 - gap * 2.0 - MIN_TABLE_WIDTH)
                .max(MIN_DECK_WIDTH),
        );
        let table_w =
            (available - sidebar_w - deck_w - frame_pad * 2.0 - gap * 2.0).max(MIN_TABLE_WIDTH);
        let body_h = row.height();

        let sidebar_rect = egui::Rect::from_min_size(row.min, vec2(sidebar_w + frame_pad, body_h));
        let table_rect = egui::Rect::from_min_size(
            egui::Pos2::new(sidebar_rect.right() + gap, row.top()),
            vec2(table_w, body_h),
        );
        let deck_rect = egui::Rect::from_min_size(
            egui::Pos2::new(table_rect.right() + gap, row.top()),
            vec2(deck_w + frame_pad, body_h),
        );

        let p = pal(ui);

        // Filters sidebar.
        paint_panel(ui, sidebar_rect, p.input.gamma_multiply(0.4), p.border);
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(sidebar_rect.shrink(PANEL_PADDING))
                .layout(Layout::top_down(Align::Min)),
            |ui| self.music_jukebox_sidebar(ui),
        );

        // Song table.
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(table_rect)
                .layout(Layout::top_down(Align::Min)),
            |ui| {
                ui.set_width(table_rect.width());
                self.music_jukebox_list(ui);
            },
        );

        // Hero deck: the player plus the selected song's inspector, scrolling if the column is
        // too short to show everything at once.
        paint_panel(ui, deck_rect, p.surface, p.border);
        let deck_inner_rect = deck_rect.shrink(PANEL_PADDING);
        let deck_height = deck_inner_rect.height();
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(deck_inner_rect)
                .layout(Layout::top_down(Align::Min)),
            |ui| {
                ui.set_width(deck_inner_rect.width());
                egui::ScrollArea::vertical()
                    .id_salt("music_jukebox_deck_scroll")
                    .auto_shrink([false, false])
                    .max_height(deck_height)
                    .show(ui, |ui| {
                        ui.set_width(deck_inner_rect.width());
                        self.music_jukebox_deck(ui, deck_height);
                    });
            },
        );

        // Consume the row so later content starts below the panels.
        ui.allocate_rect(row, egui::Sense::hover());
    }

    /// The hero now-playing deck plus the inspector of the selected song.
    ///
    /// `column_height` is the height of the deck column: on a short window the disc shrinks so
    /// the transport row and the volume bar stay on screen without scrolling.
    fn music_jukebox_deck(&mut self, ui: &mut egui::Ui, column_height: f32) {
        let selected_song = self.music.juke_selected_id.and_then(|id| {
            self.gameaudio
                .master
                .jukebox_songs
                .iter()
                .find(|s| s.music_id == id)
                .cloned()
        });
        let playing_id = match self.gameaudio.current_source() {
            crate::gameaudio::PlaybackSource::Jukebox { music_id, .. } => Some(music_id),
            _ => None,
        };

        // The deck follows playback first, then whatever the user selected in the table.
        let deck_id = playing_id.or(self.music.juke_selected_id);

        let (music_id, title, subtitle) = match deck_id {
            Some(id) => {
                let song = self
                    .gameaudio
                    .master
                    .jukebox_songs
                    .iter()
                    .find(|s| s.music_id == id);
                let title = song.map(|s| s.title.clone()).unwrap_or_default();
                let version = match self.gameaudio.current_source() {
                    crate::gameaudio::PlaybackSource::Jukebox {
                        music_id: src_id,
                        version,
                    } if src_id == id => Some(version),
                    _ => None,
                };
                let subtitle = match version {
                    Some(JukeboxVersion::Short) => t!("(Short)").to_string(),
                    Some(JukeboxVersion::GameSize) => t!("(Game-size)").to_string(),
                    None => self
                        .gameaudio
                        .current_title()
                        .filter(|_| playing_id == Some(id))
                        .unwrap_or_default(),
                };
                (id, title, subtitle)
            }
            None => (0, String::new(), String::new()),
        };

        let cover = self.music.textures.get_or_request_jacket_slot(
            &self.gameaudio.game_path,
            music_id,
            &self.gameaudio.manifest_entries,
        );
        let cover_tex = cover.ready();

        // The player sizes itself: the disc takes whatever height the fixed stack under it
        // (title, scrubber, transport, volume) leaves, so the controls are always on screen —
        // on the 960 × 600 window it switches to the compact stack.
        let tight = column_height < TIGHT_DECK_HEIGHT;
        let max_disc =
            crate::music_player_ui::disc_size(column_height, ui.available_width(), tight);
        let input = crate::music_player_ui::PlayerInput {
            music_id,
            title: &title,
            subtitle: &subtitle,
            cover: cover_tex,
            is_playing: self.gameaudio.playback_state() == PlaybackState::Playing,
            position_secs: self.gameaudio.position_secs(),
            duration_secs: self.gameaudio.duration_secs(),
            shuffled: self.music.juke_shuffled,
            loop_mode: self.music.juke_loop_mode,
            volume: self.gameaudio.volume(),
            muted: self.gameaudio.muted(),
            direction: self.music.juke_last_direction,
            max_disc,
            tight,
            collapsed: false,
        };

        let mut anim = std::mem::take(&mut self.music.player_anim);
        let actions = crate::music_player_ui::hero_player(ui, &mut anim, &input);
        self.music.player_anim = anim;
        self.apply_player_actions(actions);

        if let Some(song) = selected_song {
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            self.music_jukebox_detail(ui, &song);
        }
    }

    /// Applies what the player widget reported, keeping Phase 2's queue/selection sync intact.
    fn apply_player_actions(&mut self, actions: Vec<crate::music_player_ui::PlayerAction>) {
        use crate::music_player_ui::PlayerAction;
        for action in actions {
            match action {
                PlayerAction::TogglePlay => {
                    if self.gameaudio.playback_state() == PlaybackState::Playing {
                        self.gameaudio.pause();
                    } else {
                        self.gameaudio.play();
                    }
                }
                PlayerAction::Next => {
                    if let Some(msg) = self.music.skip_next(&mut self.gameaudio) {
                        self.toast(msg, crate::ui_util::ToastKind::Info);
                    }
                }
                PlayerAction::Prev => {
                    if let Some(msg) = self.music.skip_prev(&mut self.gameaudio) {
                        self.toast(msg, crate::ui_util::ToastKind::Info);
                    }
                }
                PlayerAction::ToggleShuffle => self.music.toggle_shuffle(),
                PlayerAction::CycleLoop => self.music.cycle_loop_mode(&mut self.gameaudio),
                PlayerAction::Seek(position) => self.gameaudio.seek(position),
                PlayerAction::VinylScrubStart { position_secs } => {
                    self.gameaudio.vinyl_scrub_start(position_secs);
                }
                PlayerAction::VinylScrubUpdate {
                    target_secs,
                    velocity,
                } => {
                    self.gameaudio.vinyl_scrub_update(target_secs, velocity);
                }
                PlayerAction::VinylScrubEnd { position_secs } => {
                    self.gameaudio.vinyl_scrub_end(position_secs);
                }
                PlayerAction::SetVolume(volume) => self.request_set_volume(volume),
                PlayerAction::ToggleMute => self.gameaudio.toggle_muted(),
                PlayerAction::Stop => {
                    self.gameaudio.stop();
                    self.music.player_anim.reset_track();
                }
                PlayerAction::OpenMusicTab => {
                    self.tab = Tab::Music;
                    self.music.sub_tab = MusicSubTab::Jukebox;
                }
                PlayerAction::ToggleDetach => {
                    self.music.detached_player = !self.music.detached_player;
                    let mut shared = self
                        .music
                        .detached_shared
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    shared.pending.clear();
                    if self.music.detached_player {
                        shared.snapshot = None;
                    }
                }
                PlayerAction::ToggleCollapse => {
                    self.music.player_collapsed = !self.music.player_collapsed;
                    crate::settings::set(
                        "music_player_collapsed",
                        serde_json::json!(self.music.player_collapsed),
                    );
                }
            }
        }
    }

    /// Whether the persistent music bar has playback to control.
    fn music_player_active(&self) -> bool {
        #[cfg(test)]
        if FORCE_MUSIC_PLAYER_ACTIVE.with(|flag| flag.get()) {
            return true;
        }
        self.gameaudio.current_title().is_some()
            || self.gameaudio.playback_state() != PlaybackState::Stopped
    }

    /// Whether the global music bar should be drawn on the current screen.
    pub(crate) fn global_music_bar_visible(&self) -> bool {
        self.gameaudio.enabled
            && self.music_player_active()
            && !self.music.detached_player
            && !matches!(self.gameaudio.current_source(), PlaybackSource::Live { .. })
            && !(self.tab == Tab::Music && self.music.sub_tab == MusicSubTab::Jukebox)
    }

    /// Renders the global persistent music bar in `App::frame()`, above the status bar.
    pub(crate) fn music_global_player(&mut self, ui: &mut egui::Ui) {
        self.music_dock_player(ui);
    }

    /// Plays the audio metadata the docked and detached compact players display.
    fn music_now_playing(&self) -> (i32, String, String) {
        match self.gameaudio.current_source() {
            PlaybackSource::Jukebox { music_id, version } => {
                let song = self
                    .gameaudio
                    .master
                    .jukebox_songs
                    .iter()
                    .find(|s| s.music_id == music_id);
                let suffix = match version {
                    JukeboxVersion::Short => t!("(Short)").to_string(),
                    JukeboxVersion::GameSize => t!("(Game-size)").to_string(),
                };
                (
                    music_id,
                    song.map(|s| s.title.clone())
                        .or_else(|| self.gameaudio.current_title())
                        .unwrap_or_default(),
                    suffix,
                )
            }
            _ => (
                0,
                self.gameaudio
                    .current_title()
                    .unwrap_or_else(|| t!("Music track").to_string()),
                String::new(),
            ),
        }
    }

    /// Builds the owned snapshot handed to the detached mini-player viewport.
    fn detached_player_snapshot(&mut self) -> crate::music_player_ui::DetachedPlayerSnapshot {
        let (music_id, title, subtitle) = self.music_now_playing();
        let cover = if music_id != 0 {
            self.music
                .textures
                .get_or_request_jacket_slot(
                    &self.gameaudio.game_path,
                    music_id,
                    &self.gameaudio.manifest_entries,
                )
                .ready()
                .cloned()
        } else {
            None
        };
        crate::music_player_ui::DetachedPlayerSnapshot {
            music_id,
            title,
            subtitle,
            cover,
            is_playing: self.gameaudio.playback_state() == PlaybackState::Playing,
            position_secs: self.gameaudio.position_secs(),
            duration_secs: self.gameaudio.duration_secs(),
            shuffled: self.music.juke_shuffled,
            loop_mode: self.music.juke_loop_mode,
            volume: self.gameaudio.volume(),
            muted: self.gameaudio.muted(),
            direction: self.music.juke_last_direction,
        }
    }

    /// Drains detached-player actions and renders or closes the floating viewport.
    pub(crate) fn sync_detached_music_player(&mut self, ctx: &egui::Context) {
        let pending = {
            let mut shared = self
                .music
                .detached_shared
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut shared.pending)
        };
        if !pending.is_empty() {
            self.apply_player_actions(pending);
        }
        if !self.gameaudio.enabled || !self.music_player_active() {
            self.music.detached_player = false;
        }
        if self.music.detached_player {
            let snapshot = self.detached_player_snapshot();
            {
                let mut shared = self
                    .music
                    .detached_shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                shared.snapshot = Some(snapshot);
            }
            crate::music_player_ui::show_detached_viewport(
                ctx,
                Arc::clone(&self.music.detached_shared),
            );
            self.music.detached_viewport_open = true;
        } else if self.music.detached_viewport_open {
            ctx.send_viewport_cmd_to(
                crate::music_player_ui::detached_viewport_id(),
                egui::ViewportCommand::Close,
            );
            self.music.detached_viewport_open = false;
            let mut shared = self
                .music
                .detached_shared
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            shared.snapshot = None;
            shared.anim.reset_track();
        }
    }

    /// Compact docked player for the persistent global bar: the same controls, one thin row,
    /// so the page keeps its height.
    fn music_dock_player(&mut self, ui: &mut egui::Ui) {
        let (music_id, title, subtitle) = self.music_now_playing();

        let cover = if music_id != 0 {
            self.music
                .textures
                .get_or_request_jacket_slot(
                    &self.gameaudio.game_path,
                    music_id,
                    &self.gameaudio.manifest_entries,
                )
                .ready()
        } else {
            None
        };

        let input = crate::music_player_ui::PlayerInput {
            music_id,
            title: &title,
            subtitle: &subtitle,
            cover,
            is_playing: self.gameaudio.playback_state() == PlaybackState::Playing,
            position_secs: self.gameaudio.position_secs(),
            duration_secs: self.gameaudio.duration_secs(),
            shuffled: self.music.juke_shuffled,
            loop_mode: self.music.juke_loop_mode,
            volume: self.gameaudio.volume(),
            muted: self.gameaudio.muted(),
            direction: self.music.juke_last_direction,
            max_disc: 32.0,
            tight: false,
            collapsed: self.music.player_collapsed,
        };

        let mut anim = std::mem::take(&mut self.music.player_anim);
        let actions = crate::music_player_ui::docked_player(ui, &mut anim, &input);
        self.music.player_anim = anim;
        self.apply_player_actions(actions);
    }

    /// Sidebar controls for Jukebox search, version preference, and download filters.
    fn music_jukebox_sidebar(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let focus = self.focus_search.take();

        ui.label(semibold(t!("Filters"), 14.0));
        ui.add_space(6.0);

        // Search box with Ctrl+F focus
        kit::search_box(
            ui,
            &mut self.music.juke_search,
            t!("🔍 Search title or cue (Ctrl+F)"),
            focus,
        );

        ui.add_space(12.0);
        crate::ui_util::section_label(
            ui,
            "DEFAULT VERSION",
            "Preferred playback version for quick-play",
        );
        ui.add_space(4.0);

        let versions = [
            (
                JukeboxVersion::Short,
                t!("⚡ Short"),
                t!("Shortened preview version (~20-35 seconds)"),
            ),
            (
                JukeboxVersion::GameSize,
                t!("🎼 Game-size"),
                t!("Full in-game length track version"),
            ),
        ];

        for (ver, label, hover) in versions {
            let selected = self.music.juke_version == ver;
            let text =
                RichText::new(label)
                    .size(13.0)
                    .color(if selected { p.text } else { p.weak });

            let btn = egui::Button::new(text)
                .fill(if selected {
                    p.raised
                } else {
                    Color32::TRANSPARENT
                })
                .stroke(if selected {
                    Stroke::new(1.0, p.accent.gamma_multiply(0.7))
                } else {
                    Stroke::NONE
                })
                .corner_radius(CornerRadius::same(6))
                .min_size(vec2(ui.available_width(), 26.0));

            if ui.add(btn).on_hover_text(hover).clicked() {
                self.music.juke_version = ver;
            }
        }

        ui.add_space(14.0);
        crate::ui_util::section_label(ui, "AVAILABILITY", "Filter by storage and visibility");
        ui.add_space(4.0);

        ui.checkbox(&mut self.music.juke_only_downloaded, t!("Downloaded only"))
            .on_hover_text(t!(
                "Only show songs that have at least one audio file downloaded on disk"
            ));

        ui.checkbox(&mut self.music.juke_hide_hidden, t!("Hide hidden tracks"))
            .on_hover_text(t!(
                "Hide unreleased or secret jukebox tracks flagged as hidden"
            ));

        ui.add_space(14.0);
        crate::ui_util::section_label(ui, "STATISTICS", "Loaded jukebox songs overview");
        ui.add_space(4.0);

        let total = self.gameaudio.master.jukebox_songs.len();

        let ready_count = self
            .gameaudio
            .master
            .jukebox_songs
            .iter()
            .filter(|s| {
                let (s_ok, g_ok) = self.gameaudio.is_jukebox_ready(s.music_id);
                s_ok || g_ok
            })
            .count();

        ui.label(
            RichText::new(tf!("Total songs: {}", total))
                .size(12.5)
                .color(p.text),
        );
        ui.label(
            RichText::new(tf!("Ready on disk: {}", ready_count))
                .size(12.5)
                .color(p.accent),
        );

        ui.add_space(12.0);
        if ui
            .button(RichText::new(t!("↺ Reset filters")).size(12.0))
            .on_hover_text(t!("Reset all search queries and filters to default"))
            .clicked()
        {
            self.music.juke_search.clear();
            self.music.juke_only_downloaded = false;
            self.music.juke_hide_hidden = true;
            self.music.juke_version = JukeboxVersion::Short;
        }

        ui.add_space(14.0);
        card(ui, |ui| {
            ui.label(
                RichText::new(t!("💡 Jukebox Tip"))
                    .size(12.0)
                    .color(p.accent),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(t!(
                    "If a Short version is not downloaded in the game yet, UmaYu will automatically fallback to the Game-size version, and vice-versa."
                ))
                .size(11.5)
                .color(p.weak),
            );
        });
    }

    /// List of Jukebox tracks formatted in a clean, interactive table.
    fn music_jukebox_list(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let search_lower = self.music.juke_search.trim().to_lowercase();
        let only_dl = self.music.juke_only_downloaded;
        let hide_hidden = self.music.juke_hide_hidden;

        let filtered_songs: Vec<crate::gameaudio::master::JukeboxMusicData> = self
            .gameaudio
            .master
            .jukebox_songs
            .iter()
            .filter(|s| {
                if hide_hidden && s.is_hidden != 0 {
                    return false;
                }
                if !search_lower.is_empty() {
                    let title_match = s.title.to_lowercase().contains(&search_lower);
                    let id_match = s.music_id.to_string().contains(&search_lower);
                    let cs_short_match = s
                        .bgm_cuesheet_name_short
                        .as_deref()
                        .map(|cs| cs.to_lowercase().contains(&search_lower))
                        .unwrap_or(false);
                    let cs_game_match = s
                        .bgm_cuesheet_name_gamesize
                        .as_deref()
                        .map(|cs| cs.to_lowercase().contains(&search_lower))
                        .unwrap_or(false);
                    if !title_match && !id_match && !cs_short_match && !cs_game_match {
                        return false;
                    }
                }
                if only_dl {
                    let (s_ok, g_ok) = self.gameaudio.is_jukebox_ready(s.music_id);
                    if !s_ok && !g_ok {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect();

        self.music.juke_visible_ids = filtered_songs.iter().map(|s| s.music_id).collect();

        if filtered_songs.is_empty() {
            empty_state(
                ui,
                "📻",
                t!("No jukebox songs found"),
                t!("Try adjusting your search terms or unchecking 'Downloaded only' filter."),
            );
            return;
        }

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(tf!("Showing {} songs", filtered_songs.len()))
                    .size(12.5)
                    .color(p.weak),
            );
        });
        ui.add_space(4.0);

        let mut action_select = None;
        let mut action_play = None;

        // What the mixer is playing, so the table can highlight the real playing row even when
        // playback advanced without the user touching the list.
        let active_audio = matches!(
            self.gameaudio.playback_state(),
            PlaybackState::Playing | PlaybackState::Paused
        );
        let playing_juke: Option<(i32, JukeboxVersion)> = match self.gameaudio.current_source() {
            crate::gameaudio::PlaybackSource::Jukebox { music_id, version } if active_audio => {
                Some((music_id, version))
            }
            _ => None,
        };
        let playing_row_idx = playing_juke
            .and_then(|(music_id, _)| filtered_songs.iter().position(|s| s.music_id == music_id));

        // Columns shrink with the table so a narrow window keeps every column on screen instead
        // of forcing the table (and the deck beside it) past the right edge.
        let table_w = ui.available_width();
        let (cover_w, sort_w, len_w, status_w) = if table_w < 470.0 {
            (28.0, 34.0, 46.0, 62.0)
        } else if table_w < 620.0 {
            (30.0, 40.0, 52.0, 72.0)
        } else {
            (34.0, 45.0, 60.0, 85.0)
        };
        let title_w =
            (table_w - cover_w - sort_w - len_w - status_w * 2.0 - 96.0).clamp(96.0, 360.0);

        let mut table = TableBuilder::new(ui)
            .striped(true)
            .resizable(true)
            .cell_layout(Layout::left_to_right(Align::Center))
            .column(Column::exact(cover_w)) // Cover
            .column(Column::exact(sort_w)) // Sort
            .column(Column::initial(title_w).range(96.0..=360.0)) // Title
            .column(Column::exact(len_w)) // Short Length
            .column(Column::exact(status_w)) // Short status
            .column(Column::exact(status_w)) // Game status
            .column(Column::remainder()); // Quick play buttons

        // One-shot: bring the newly started song into view, then never fight manual scrolling.
        if self.music.juke_scroll_to_playing {
            if let Some(idx) = playing_row_idx {
                table = table.scroll_to_row(idx, Some(Align::Center));
            }
            self.music.juke_scroll_to_playing = false;
        }

        table
            .header(26.0, |mut header| {
                header.col(|ui| {
                    ui.label(semibold(t!("Cover"), 11.5));
                });
                header.col(|ui| {
                    ui.label(semibold(t!("#"), 12.0));
                });
                header.col(|ui| {
                    ui.label(semibold(t!("Song Title"), 12.0));
                });
                header.col(|ui| {
                    ui.label(semibold(t!("Length"), 12.0));
                });
                header.col(|ui| {
                    ui.label(semibold(t!("Short"), 12.0));
                });
                header.col(|ui| {
                    let label = if table_w < 620.0 {
                        t!("Game")
                    } else {
                        t!("Game-size")
                    };
                    ui.label(semibold(label, 12.0));
                });
                header.col(|ui| {
                    ui.label(semibold(t!("Play"), 12.0));
                });
            })
            .body(|body| {
                let count = filtered_songs.len();
                body.rows(32.0, count, |mut row| {
                    let song = &filtered_songs[row.index()];
                    let is_selected = self.music.juke_selected_id == Some(song.music_id);
                    let playing_ver = playing_juke
                        .filter(|(id, _)| *id == song.music_id)
                        .map(|(_, ver)| ver);
                    let is_playing_row = playing_ver.is_some();
                    let is_playing_live =
                        is_playing_row && self.gameaudio.playback_state() == PlaybackState::Playing;
                    let (short_ready, game_ready) = self.gameaudio.is_jukebox_ready(song.music_id);

                    let tooltip_text = format!(
                        "ID: {}\nSort: {}\nShort Cue: {}\nGame Cue: {}\nHidden: {}",
                        song.music_id,
                        song.sort,
                        song.bgm_cuesheet_name_short.as_deref().unwrap_or("-"),
                        song.bgm_cuesheet_name_gamesize.as_deref().unwrap_or("-"),
                        if song.is_hidden != 0 { "Yes" } else { "No" },
                    );

                    // The playing row is always highlighted, whatever the selection is.
                    row.set_selected(is_selected || is_playing_row);

                    // 0. Cover
                    row.col(|ui| {
                        let (icon_rect, resp) =
                            ui.allocate_exact_size(vec2(24.0, 24.0), egui::Sense::click());
                        if resp.clicked() {
                            action_select = Some(song.music_id);
                        }
                        let jacket = self.music.textures.get_or_request_jacket_slot(
                            &self.gameaudio.game_path,
                            song.music_id,
                            &self.gameaudio.manifest_entries,
                        );
                        match jacket {
                            crate::gameaudio::JacketSlot::Ready(tex) => {
                                resp.on_hover_text(&tooltip_text);
                                egui::Image::from_texture(tex)
                                    .corner_radius(CornerRadius::same(4))
                                    .paint_at(ui, icon_rect);
                            }
                            slot => {
                                let reason_msg: std::borrow::Cow<'_, str> = match slot {
                                    crate::gameaudio::JacketSlot::NotDownloaded => {
                                        t!("Cover image not downloaded in game").into()
                                    }
                                    crate::gameaudio::JacketSlot::NotAvailable => {
                                        t!("No cover image available for this song").into()
                                    }
                                    crate::gameaudio::JacketSlot::Failed(ref err) => {
                                        format!("{}: {err}", t!("Cover image decode error")).into()
                                    }
                                    crate::gameaudio::JacketSlot::Loading => {
                                        t!("Loading cover image...").into()
                                    }
                                    crate::gameaudio::JacketSlot::Ready(_) => unreachable!(),
                                };
                                resp.on_hover_text(format!("{tooltip_text}\n({reason_msg})"));
                                ui.painter().rect_filled(
                                    icon_rect,
                                    CornerRadius::same(4),
                                    p.input.gamma_multiply(0.4),
                                );
                                ui.painter().text(
                                    icon_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "♫",
                                    egui::FontId::proportional(11.0),
                                    p.weak,
                                );
                            }
                        }
                        // Active accent pill on the cover marks which song the mixer is on.
                        if is_playing_row {
                            paint_now_playing_badge(ui, icon_rect, is_playing_live);
                        }
                    });

                    // 1. Sort
                    row.col(|ui| {
                        let resp = ui.label(
                            RichText::new(format!("{}", song.sort))
                                .size(12.0)
                                .color(p.weak),
                        );
                        if resp.on_hover_text(&tooltip_text).clicked() {
                            action_select = Some(song.music_id);
                        }
                    });

                    // 2. Title
                    row.col(|ui| {
                        let mut text = RichText::new(&song.title).size(13.0);
                        text = if is_playing_row {
                            semibold(&song.title, 13.0)
                                .color(crate::theme::on_selection(p, ui.visuals().dark_mode))
                        } else if is_selected {
                            text.color(p.accent)
                        } else {
                            text.color(p.text)
                        };
                        let resp = ui.add(egui::Label::new(text).truncate());
                        let hover = if is_playing_row {
                            format!("{tooltip_text}\n{}", t!("Now playing"))
                        } else {
                            tooltip_text.clone()
                        };
                        if resp.on_hover_text(&hover).clicked() {
                            action_select = Some(song.music_id);
                        }
                    });

                    // 3. Short Length
                    row.col(|ui| {
                        let dur_str = if song.short_length > 0 {
                            format!("{:.0}s", song.short_length as f32 / 1000.0)
                        } else {
                            "-".to_string()
                        };
                        let resp = ui.label(RichText::new(dur_str).size(12.0).color(p.weak));
                        if resp.on_hover_text(&tooltip_text).clicked() {
                            action_select = Some(song.music_id);
                        }
                    });

                    // 4. Short status
                    row.col(|ui| {
                        let (badge, color) = if short_ready {
                            (t!("✓ Ready"), p.accent)
                        } else {
                            (t!("⏳ Missing"), p.weak)
                        };
                        let resp = ui.label(RichText::new(badge).size(11.5).color(color));
                        if resp.on_hover_text(&tooltip_text).clicked() {
                            action_select = Some(song.music_id);
                        }
                    });

                    // 5. Game status
                    row.col(|ui| {
                        let (badge, color) = if game_ready {
                            (t!("✓ Ready"), p.accent)
                        } else {
                            (t!("⏳ Missing"), p.weak)
                        };
                        let resp = ui.label(RichText::new(badge).size(11.5).color(color));
                        if resp.on_hover_text(&tooltip_text).clicked() {
                            action_select = Some(song.music_id);
                        }
                    });

                    // 6. Action buttons
                    row.col(|ui| {
                        ui.horizontal(|ui| {
                            let short_active = playing_ver == Some(JukeboxVersion::Short);
                            let game_active = playing_ver == Some(JukeboxVersion::GameSize);

                            let btn_s =
                                version_quick_button(t!("▶ S"), short_ready, short_active, p);
                            if ui
                                .add(btn_s)
                                .on_hover_text(t!(
                                    "Play Short version (auto-fallback to Game-size)"
                                ))
                                .clicked()
                            {
                                action_select = Some(song.music_id);
                                action_play = Some((song.clone(), JukeboxVersion::Short));
                            }

                            let btn_g = version_quick_button(t!("▶ G"), game_ready, game_active, p);
                            if ui
                                .add(btn_g)
                                .on_hover_text(t!(
                                    "Play Game-size version (auto-fallback to Short)"
                                ))
                                .clicked()
                            {
                                action_select = Some(song.music_id);
                                action_play = Some((song.clone(), JukeboxVersion::GameSize));
                            }
                        });
                    });
                });
            });

        if let Some(id) = action_select {
            self.music.juke_selected_id = Some(id);
        }
        if let Some((song, ver)) = action_play {
            self.music.start_juke_queue(song.music_id, ver);
            self.gameaudio.play_jukebox_song(&song, ver);
            self.music.juke_selected_id = Some(song.music_id);
            self.music.juke_last_direction = None;
            self.gameaudio
                .set_loop(self.music.juke_loop_mode == LoopMode::One);
        }
    }

    /// Detail & export inspector panel for the selected Jukebox track.
    fn music_jukebox_detail(
        &mut self,
        ui: &mut egui::Ui,
        song: &crate::gameaudio::master::JukeboxMusicData,
    ) {
        let p = pal(ui);

        let short_entry = song
            .bgm_cuesheet_name_short
            .as_deref()
            .and_then(|cs| self.gameaudio.find_cuesheet_entry(cs))
            .cloned();

        let game_entry = song
            .bgm_cuesheet_name_gamesize
            .as_deref()
            .and_then(|cs| self.gameaudio.find_cuesheet_entry(cs))
            .cloned();

        let (short_ready, game_ready) = self.gameaudio.is_jukebox_ready(song.music_id);

        let mut deselect = false;
        let mut play_action = None;
        let mut export_action = None;

        let jacket = self.music.textures.get_or_request_jacket_slot(
            &self.gameaudio.game_path,
            song.music_id,
            &self.gameaudio.manifest_entries,
        );

        ui.horizontal(|ui| {
            let art_size = vec2(88.0, 88.0);
            let (art_rect, resp) = ui.allocate_exact_size(art_size, egui::Sense::hover());
            match jacket {
                crate::gameaudio::JacketSlot::Ready(tex) => {
                    egui::Image::from_texture(tex)
                        .corner_radius(CornerRadius::same(8))
                        .paint_at(ui, art_rect);
                    ui.painter().rect_stroke(
                        art_rect,
                        CornerRadius::same(8),
                        Stroke::new(1.0, p.border),
                        egui::StrokeKind::Inside,
                    );
                }
                slot => {
                    let reason_msg: std::borrow::Cow<'_, str> = match slot {
                        crate::gameaudio::JacketSlot::NotDownloaded => {
                            t!("Cover image not downloaded in game").into()
                        }
                        crate::gameaudio::JacketSlot::NotAvailable => {
                            t!("No cover image available for this song").into()
                        }
                        crate::gameaudio::JacketSlot::Failed(ref err) => {
                            format!("{}: {err}", t!("Cover image decode error")).into()
                        }
                        crate::gameaudio::JacketSlot::Loading => {
                            t!("Loading cover image...").into()
                        }
                        crate::gameaudio::JacketSlot::Ready(_) => unreachable!(),
                    };
                    resp.on_hover_text(reason_msg.as_ref());
                    ui.painter().rect_filled(
                        art_rect,
                        CornerRadius::same(8),
                        p.input.gamma_multiply(0.4),
                    );
                    ui.painter().rect_stroke(
                        art_rect,
                        CornerRadius::same(8),
                        Stroke::new(1.0, p.border),
                        egui::StrokeKind::Inside,
                    );
                    ui.painter().text(
                        art_rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "♫",
                        egui::FontId::proportional(30.0),
                        p.weak,
                    );
                }
            }

            ui.add_space(8.0);
            ui.vertical(|ui| {
                // The title takes whatever width the ✕ leaves, elided with an ellipsis rather
                // than wrapping into the deselect button on a compact deck.
                ui.horizontal(|ui| {
                    // The title takes the width the ✕ leaves and elides with an ellipsis instead
                    // of wrapping into the deselect button on a compact deck.
                    let title_w = (ui.available_width() - 30.0).max(60.0);
                    ui.add_sized(
                        vec2(title_w, 26.0),
                        egui::Label::new(semibold(&song.title, 18.0)).truncate(),
                    )
                    .on_hover_text(song.title.as_str());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .button(RichText::new("✕").size(13.0).color(p.weak))
                            .on_hover_text(t!("Deselect song"))
                            .clicked()
                        {
                            deselect = true;
                        }
                    });
                });

                ui.add_space(2.0);
                let hidden_str = if song.is_hidden != 0 {
                    t!("Yes")
                } else {
                    t!("No")
                };
                ui.label(
                    RichText::new(tf!(
                        "Music ID: #{} • Sort Order: {} • Hidden: {}",
                        song.music_id,
                        song.sort,
                        hidden_str
                    ))
                    .size(12.0)
                    .color(p.weak),
                );
            });
        });

        ui.add_space(14.0);

        // Card 1: Short Version
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(semibold(t!("⚡ Short Version"), 14.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if short_ready {
                        ui.label(
                            RichText::new(t!("✓ Ready on disk"))
                                .color(p.accent)
                                .size(12.0),
                        );
                    } else {
                        ui.label(
                            RichText::new(t!("⏳ Not downloaded in game"))
                                .color(p.weak)
                                .size(12.0),
                        );
                    }
                });
            });

            ui.add_space(4.0);
            let cs_short = song.bgm_cuesheet_name_short.as_deref().unwrap_or("-");
            ui.label(
                RichText::new(tf!("Cue sheet: {}", cs_short))
                    .size(12.0)
                    .color(p.text),
            );

            if let Some(entry) = &short_entry {
                ui.label(
                    RichText::new(tf!("Asset: {}", entry.name))
                        .size(11.5)
                        .color(p.weak),
                );
            }

            if song.short_length > 0 {
                let sec_str = format!("{:.1}s", song.short_length as f32 / 1000.0);
                ui.label(
                    RichText::new(tf!("Length: {}", sec_str))
                        .size(11.5)
                        .color(p.weak),
                );
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let can_play_short = short_ready || game_ready;
                let play_btn = egui::Button::new(RichText::new(t!("▶ Play Short")).size(12.0))
                    .fill(if short_ready {
                        p.accent.gamma_multiply(0.2)
                    } else {
                        p.input.gamma_multiply(0.3)
                    })
                    .stroke(Stroke::new(
                        1.0,
                        if short_ready { p.accent } else { p.border },
                    ))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(vec2(100.0, 26.0));

                if ui
                    .add_enabled(can_play_short, play_btn)
                    .on_hover_text(if short_ready {
                        t!("Play the Short version (wave 0)")
                    } else {
                        t!("Short version not downloaded — will auto-fallback to Game-size version")
                    })
                    .clicked()
                {
                    play_action = Some(JukeboxVersion::Short);
                }

                let export_btn = egui::Button::new(RichText::new(t!("💾 Export WAV")).size(12.0))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(vec2(90.0, 26.0));

                if ui
                    .add_enabled(short_ready && !self.gameaudio.is_exporting, export_btn)
                    .on_hover_text(t!("Export Short version to WAV (exports/audio/jukebox/)"))
                    .clicked()
                {
                    export_action = Some(JukeboxVersion::Short);
                }
            });
        });

        ui.add_space(12.0);

        // Card 2: Game-size Version
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(semibold(t!("🎼 Game-size Version"), 14.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if game_ready {
                        ui.label(
                            RichText::new(t!("✓ Ready on disk"))
                                .color(p.accent)
                                .size(12.0),
                        );
                    } else {
                        ui.label(
                            RichText::new(t!("⏳ Not downloaded in game"))
                                .color(p.weak)
                                .size(12.0),
                        );
                    }
                });
            });

            ui.add_space(4.0);
            let cs_game = song.bgm_cuesheet_name_gamesize.as_deref().unwrap_or("-");
            ui.label(
                RichText::new(tf!("Cue sheet: {}", cs_game))
                    .size(12.0)
                    .color(p.text),
            );

            if let Some(entry) = &game_entry {
                ui.label(
                    RichText::new(tf!("Asset: {}", entry.name))
                        .size(11.5)
                        .color(p.weak),
                );
            }

            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let can_play_game = game_ready || short_ready;
                let play_btn = egui::Button::new(RichText::new(t!("▶ Play Game-size")).size(12.0))
                    .fill(if game_ready {
                        p.accent.gamma_multiply(0.2)
                    } else {
                        p.input.gamma_multiply(0.3)
                    })
                    .stroke(Stroke::new(
                        1.0,
                        if game_ready { p.accent } else { p.border },
                    ))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(vec2(120.0, 26.0));

                if ui
                    .add_enabled(can_play_game, play_btn)
                    .on_hover_text(if game_ready {
                        t!("Play the Game-size version (wave 0)")
                    } else {
                        t!("Game-size version not downloaded — will auto-fallback to Short version")
                    })
                    .clicked()
                {
                    play_action = Some(JukeboxVersion::GameSize);
                }

                let export_btn = egui::Button::new(RichText::new(t!("💾 Export WAV")).size(12.0))
                    .corner_radius(CornerRadius::same(6))
                    .min_size(vec2(90.0, 26.0));

                if ui
                    .add_enabled(game_ready && !self.gameaudio.is_exporting, export_btn)
                    .on_hover_text(t!(
                        "Export Game-size version to WAV (exports/audio/jukebox/)"
                    ))
                    .clicked()
                {
                    export_action = Some(JukeboxVersion::GameSize);
                }
            });
        });

        ui.add_space(14.0);

        if deselect {
            self.music.juke_selected_id = None;
        }
        if let Some(ver) = play_action {
            self.music.juke_selected_id = Some(song.music_id);
            self.music.start_juke_queue(song.music_id, ver);
            self.gameaudio.play_jukebox_song(song, ver);
            self.music.juke_last_direction = None;
            self.gameaudio
                .set_loop(self.music.juke_loop_mode == LoopMode::One);
        }
        if let Some(ver) = export_action {
            self.gameaudio.export_jukebox_song_wav(song, ver);
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Lets headless layout tests show the global bar without starting an audio engine.
    pub(crate) static FORCE_MUSIC_PLAYER_ACTIVE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Advancing the queue must move the position, the selection and the scroll request together.
    /// `adopt_juke_position` is the single place that does it, and both the auto-advance path and
    /// the tray's "Next track" call it, so this pins the invariant they share.
    #[test]
    fn adopting_a_queue_position_syncs_selection_and_scroll() {
        let mut state = MusicTabState::default();
        state.juke_queue = vec![
            (1001, JukeboxVersion::Short),
            (1002, JukeboxVersion::Short),
            (1003, JukeboxVersion::GameSize),
        ];
        state.juke_queue_pos = 0;
        state.juke_selected_id = Some(1001);
        state.juke_scroll_to_playing = false;

        state.adopt_juke_position(2, 1003, JukeboxVersion::Short);

        assert_eq!(state.juke_queue_pos, 2);
        assert_eq!(state.juke_selected_id, Some(1003));
        assert!(state.juke_scroll_to_playing);
        // The queue keeps the version the mixer really decoded, not the one requested.
        assert_eq!(state.juke_queue[2], (1003, JukeboxVersion::Short));
        // Untouched neighbours stay as they were.
        assert_eq!(state.juke_queue[0], (1001, JukeboxVersion::Short));
    }

    /// An empty queue is the only state where the tray's "Next track" must do nothing at all.
    #[test]
    fn skipping_without_a_queue_changes_nothing() {
        let mut state = MusicTabState::default();
        let mut gameaudio = GameAudioState::new();

        assert!(state.juke_queue.is_empty());
        assert!(state.skip_next(&mut gameaudio).is_none());
        assert_eq!(state.juke_queue_pos, 0);
        assert_eq!(state.juke_selected_id, None);
        assert!(!state.juke_scroll_to_playing);
    }

    /// Open-Jukebox, detach and collapse actions update state and persist the collapse setting.
    #[test]
    fn player_actions_switch_tab_toggle_detach_and_collapse() {
        let dir = std::env::temp_dir().join(format!("umayu-player-actions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _settings = crate::settings::TestSettingsPath::redirect(&dir.join("settings.json"));
        let mut a = crate::App::for_tests();
        a.music.player_collapsed = false;
        a.music.detached_player = false;

        a.apply_player_actions(vec![crate::music_player_ui::PlayerAction::OpenMusicTab]);
        assert_eq!(a.tab, Tab::Music);
        assert_eq!(a.music.sub_tab, MusicSubTab::Jukebox);

        a.apply_player_actions(vec![crate::music_player_ui::PlayerAction::ToggleDetach]);
        assert!(a.music.detached_player);
        a.apply_player_actions(vec![crate::music_player_ui::PlayerAction::ToggleDetach]);
        assert!(!a.music.detached_player);

        a.apply_player_actions(vec![crate::music_player_ui::PlayerAction::ToggleCollapse]);
        assert!(a.music.player_collapsed);
        assert_eq!(
            crate::settings::get("music_player_collapsed").and_then(|v| v.as_bool()),
            Some(true)
        );
        a.apply_player_actions(vec![crate::music_player_ui::PlayerAction::ToggleCollapse]);
        assert!(!a.music.player_collapsed);
        assert_eq!(
            crate::settings::get("music_player_collapsed").and_then(|v| v.as_bool()),
            Some(false)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The global bar follows enabled/active/Live-stage/detached/Jukebox rules.
    #[test]
    fn global_music_bar_visibility_rules() {
        FORCE_MUSIC_PLAYER_ACTIVE.with(|flag| flag.set(true));
        let mut a = crate::App::for_tests();
        a.gameaudio.enabled = true;
        a.tab = Tab::Home;
        a.music.sub_tab = MusicSubTab::Files;
        a.gameaudio.current_source = PlaybackSource::Jukebox {
            music_id: 1,
            version: JukeboxVersion::Short,
        };
        assert!(a.global_music_bar_visible());
        a.music.detached_player = true;
        assert!(!a.global_music_bar_visible());
        a.music.detached_player = false;
        a.tab = Tab::Music;
        a.music.sub_tab = MusicSubTab::Jukebox;
        assert!(!a.global_music_bar_visible());
        a.music.sub_tab = MusicSubTab::Files;
        assert!(a.global_music_bar_visible());
        a.gameaudio.current_source = PlaybackSource::Live { music_id: 1 };
        assert!(!a.global_music_bar_visible());
        a.gameaudio.enabled = false;
        a.gameaudio.current_source = PlaybackSource::None;
        assert!(!a.global_music_bar_visible());
        FORCE_MUSIC_PLAYER_ACTIVE.with(|flag| flag.set(false));
    }

    /// The global bar renders headless across tabs and both themes at both target sizes.
    #[test]
    fn global_music_bar_renders_across_tabs_in_both_modes() {
        FORCE_MUSIC_PLAYER_ACTIVE.with(|flag| flag.set(true));
        let mut a = crate::App::for_tests();
        a.gameaudio.enabled = true;
        a.gameaudio.current_source = PlaybackSource::Jukebox {
            music_id: 1,
            version: JukeboxVersion::Short,
        };
        a.music.player_collapsed = false;
        a.music.detached_player = false;
        let ctx = egui::Context::default();
        for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
            crate::theme::install(&ctx, mode);
            for size in [vec2(960.0, 600.0), vec2(1400.0, 900.0)] {
                let input = || egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                };
                let pages = [Tab::Home, Tab::Career, Tab::Ask, Tab::Music];
                a.career_tab = crate::CareerTab::Plan;
                let mut expanded_out = None;
                for tab in pages {
                    a.tab = tab;
                    if tab == Tab::Music {
                        a.music.sub_tab = MusicSubTab::Files;
                    }
                    for _ in 0..2 {
                        expanded_out =
                            Some(crate::ui_util::test_frame(&ctx, input(), |ui| a.frame(ui)));
                    }
                }
                a.music.player_collapsed = true;
                a.tab = Tab::Home;
                let collapsed_out = crate::ui_util::test_frame(&ctx, input(), |ui| a.frame(ui));
                a.music.player_collapsed = false;
                for out in [expanded_out.unwrap(), collapsed_out] {
                    // Match the opaque backdrop color because egui 0.37 emits a transparent
                    // `CornerRadius::ZERO` rect for `CentralPanel`'s see-through `page_frame()`.
                    let page_bg = crate::theme::palette(a.dark).bg;
                    let background = out
                        .shapes
                        .iter()
                        .filter_map(|s| match &s.shape {
                            egui::Shape::Rect(r)
                                if r.corner_radius == CornerRadius::ZERO
                                    && r.fill == page_bg
                                    && r.rect.width() >= size.x - 1.0
                                    && r.rect.height() > size.y * 0.5 =>
                            {
                                Some(r.rect)
                            }
                            _ => None,
                        })
                        .next_back()
                        .expect("painted page background");
                    let card = out
                        .shapes
                        .iter()
                        .filter_map(|s| match &s.shape {
                            egui::Shape::Rect(r)
                                if r.corner_radius == CornerRadius::same(12)
                                    && r.rect.width() >= size.x - 50.0
                                    && r.rect.min.y > size.y * 0.5 =>
                            {
                                Some(r.rect)
                            }
                            _ => None,
                        })
                        .next_back()
                        .expect("docked music player card");
                    assert!(
                        background.contains_rect(card),
                        "page background {background:?} must cover music card {card:?}"
                    );
                }
            }
        }
        FORCE_MUSIC_PLAYER_ACTIVE.with(|flag| flag.set(false));
    }
}
