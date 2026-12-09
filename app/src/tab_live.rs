//! Live tab: Winning Live concert viewer and stage lineup customizer (Studio and Songs sub-tabs).

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontFamily, FontId, Layout, Margin, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, Vec2, pos2, vec2,
};
use egui_extras::{Column, TableBuilder};

use crate::App;
use crate::gameaudio::mixer::{PlaybackState, SingingMode};
use crate::gameaudio::unity::LyricsLoadState;
use crate::gamelive::manifest::{
    AssetPreflightKey, LiveManifest, MissingAsset, preflight_missing_assets,
};
use crate::gamelive::{
    LiveLineup, LiveSongEntry, LiveStageData, UnityBridge, UnityBridgeStatus, UnityCameraMode,
    UnityColorFilter, UnityLaunch, format_time_display, is_slot_active_singing,
};
use crate::theme::{self, pal};
use crate::ui_util::{badge, card, empty_state, empty_state_action, segmented, semibold};

/// The sub-tabs under the Live tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum LiveSubTab {
    #[default]
    Studio,
    Songs,
}

/// Tracks an active preview snippet (capped at ~20 seconds).
#[derive(Clone, Debug)]
pub(crate) struct LivePreviewTimer {
    pub music_id: i32,
    pub started_at: std::time::Instant,
    pub duration_secs: f32,
    pub playback_started: bool,
}

/// State for the Live tab.
pub(crate) struct LiveTabState {
    pub sub_tab: LiveSubTab,
    pub sidebar_open: bool,
    pub search: String,
    pub only_downloaded: bool,
    pub only_has_vocals: bool,
    pub selected_music_id: Option<i32>,
    pub selected_slot_index: usize,
    pub lineup: LiveLineup,
    pub textures: crate::gameaudio::TextureManager,
    pub time_secs: f32,
    /// Custom screenshot export directory.
    pub screenshot_dir: Option<String>,
    /// Supersampling scale factor for screenshots (1 = native, 2 = 2x resolution).
    pub screenshot_scale: u32,
    /// Render mode for concerts: the external UmaYuLive Unity window (true) or the built-in
    /// Lite 2D preview with Rust audio (false). Persisted as `gamelive_unity_mode`.
    pub unity_mode: bool,
    /// Last seen `gameaudio.readiness_version` so failed textures are cleared on rescan.
    pub last_readiness_version: u64,
    /// Active 20-second live audio preview timer.
    pub preview: Option<LivePreviewTimer>,
    /// Video-recording parameters, FFmpeg probe and pending toasts shared by the Live 3D
    /// surfaces (dock, pop-up, toolbar, F9) and Settings.
    pub recording: crate::gamelive::recording_ui::RecordingHub,
    /// Custom-subtitle session shared by the Live 3D surfaces and the Studio: the discovered
    /// tracks, the parsed cues, the chosen source and the persisted font style.
    pub subtitles: crate::gamelive::subtitle_ui::SubtitleHub,
    /// Active scrub position while user is dragging or adjusting the timeline seek bar.
    pub scrub_secs: Option<f32>,
    /// Cached asset preflight for the current Unity manifest session and catalog generation.
    /// The disk checks run once per song load and are redone when the catalog generation
    /// changes, so an early empty-catalog result never sticks for the rest of the session.
    pub asset_preflight: Option<(AssetPreflightKey, Vec<MissingAsset>)>,
}

impl Default for LiveTabState {
    fn default() -> Self {
        let screenshot_dir = crate::settings::get("gamelive_screenshot_dir")
            .and_then(|v| v.as_str().map(String::from));
        let screenshot_scale = crate::settings::get("gamelive_screenshot_scale")
            .and_then(|v| v.as_u64())
            .map(|v| v.clamp(1, 4) as u32)
            .unwrap_or(1);
        let unity_mode = crate::settings::get("gamelive_unity_mode")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Seed the editable runtime certification file so the Live badges always have an
        // on-disk source the user can inspect and change between runs.
        certification();

        Self {
            sub_tab: LiveSubTab::Studio,
            sidebar_open: true,
            search: String::new(),
            only_downloaded: false,
            only_has_vocals: false,
            selected_music_id: None,
            selected_slot_index: 0,
            lineup: LiveLineup::default(),
            textures: crate::gameaudio::TextureManager::new(512, "live_"),
            time_secs: 0.0,
            screenshot_dir,
            screenshot_scale,
            unity_mode,
            last_readiness_version: 0,
            preview: None,
            recording: crate::gamelive::recording_ui::RecordingHub::new(),
            subtitles: crate::gamelive::subtitle_ui::SubtitleHub::new(),
            scrub_secs: None,
            asset_preflight: None,
        }
    }
}

impl LiveTabState {
    /// Polls background channel messages and texture uploads once per frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        self.textures.poll(ctx);
        self.recording.poll();
        let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.2);
        self.time_secs += dt;
    }

    /// Returns whether the specified song is currently running a live preview.
    pub fn is_previewing(&self, music_id: i32) -> bool {
        self.preview
            .as_ref()
            .map(|p| p.music_id == music_id)
            .unwrap_or(false)
    }

    /// Evaluates and caches Live 3D asset preflight only when DEV mode is enabled.
    ///
    /// Clears any cached preflight when `dev_enabled` is false so toggling DEV mode off and
    /// back on re-evaluates cleanly without showing missing-asset diagnostics to regular users.
    /// Returns `Some(missing_count)` once per `(session_id, generation)` when a warning toast
    /// should be emitted.
    fn sync_asset_preflight(
        &mut self,
        dev_enabled: bool,
        manifest: &LiveManifest,
        entries: &[crate::gameaudio::meta::ManifestEntry],
        game_dir: &std::path::Path,
        generation: (u64, u64),
    ) -> Option<usize> {
        if !dev_enabled {
            self.asset_preflight = None;
            return None;
        }
        if game_dir.as_os_str().is_empty() || manifest.assets.is_empty() || entries.is_empty() {
            return None;
        }
        let cached = self
            .asset_preflight
            .as_ref()
            .is_some_and(|(key, _)| key.matches(&manifest.session_id, generation));
        if cached {
            return None;
        }
        let (key, missing) =
            preflight_missing_assets(manifest, entries, game_dir, generation)?;
        let toast_count = (!missing.is_empty()).then_some(missing.len());
        self.asset_preflight = Some((key, missing));
        toast_count
    }
}

/// Parses a 6-character hex RGB color string (e.g., `"FCA7FF"`) into an [`egui::Color32`].
fn parse_hex_color(hex: &str) -> Option<Color32> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() < 6 {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some(Color32::from_rgb(r, g, b))
}

/// Whether pressing ▶ 3D Live should spawn the Unity process (`gamelive_unity_autolaunch`,
/// default on); when off, UmaYu only attaches to an already-running window.
fn unity_autolaunch() -> bool {
    crate::settings::get("gamelive_unity_autolaunch")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Certification state of a 3D Live song, as declared by `live_certification.json` (§7.5).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LiveSongStatus {
    /// Accepted regression baseline with no open Live 3D bug.
    Verified,
    /// Regression checkpoints pass, but known issues remain; this is not a fidelity claim.
    Partial,
    /// Not listed in the certification file.
    Unknown,
}

/// One song entry of the certification file.
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct CertifiedSong {
    pub music_id: i32,
    #[serde(default)]
    status: String,
    pub data_version: String,
    pub checkpoints: u32,
    pub baseline: String,
    #[serde(default)]
    pub known_issues: Vec<String>,
}

impl CertifiedSong {
    /// The status keyword of the entry (`verified`, `partial`, anything else = unknown).
    fn level(&self) -> LiveSongStatus {
        match self.status.trim().to_ascii_lowercase().as_str() {
            "verified" => LiveSongStatus::Verified,
            "partial" => LiveSongStatus::Partial,
            _ => LiveSongStatus::Unknown,
        }
    }
}

/// The certification table of `live_certification.json`.
#[derive(Debug, Clone, serde::Deserialize)]
struct LiveCertification {
    version: u32,
    #[serde(default)]
    songs: Vec<CertifiedSong>,
}

/// Schema version the app understands; a file with another version falls back to the default.
const CERTIFICATION_VERSION: u32 = 1;

/// Default certification shipped with the app, used when the runtime file is missing or invalid.
const DEFAULT_CERTIFICATION: &str = include_str!("../assets/live_certification.json");

/// Path of the editable runtime certification file (`%APPDATA%\UmaYu\live_certification.json`).
fn certification_path() -> Option<std::path::PathBuf> {
    std::env::var_os("APPDATA").map(|dir| {
        std::path::PathBuf::from(dir)
            .join("UmaYu")
            .join("live_certification.json")
    })
}

/// Parses the embedded default; an unreadable default yields an empty table (no badge).
fn fallback_certification() -> LiveCertification {
    serde_json::from_str(DEFAULT_CERTIFICATION).unwrap_or_else(|err| {
        eprintln!("live_certification: embedded default is invalid: {err}");
        LiveCertification {
            version: CERTIFICATION_VERSION,
            songs: Vec::new(),
        }
    })
}

/// Loads the runtime certification file, writing the embedded default there when it is missing.
///
/// A file that cannot be read, parsed, or carries an unsupported `version` is reported on stderr
/// and the default table is used instead; the user's file is left untouched in that case.
fn load_certification() -> LiveCertification {
    let Some(path) = certification_path() else {
        eprintln!("live_certification: APPDATA not found, using the embedded default");
        return fallback_certification();
    };

    if !path.exists() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(err) = std::fs::write(&path, DEFAULT_CERTIFICATION) {
            eprintln!("live_certification: cannot write {}: {err}", path.display());
        }
        return fallback_certification();
    }

    let parsed = std::fs::read_to_string(&path)
        .map_err(|err| format!("cannot read {}: {err}", path.display()))
        .and_then(|text| {
            serde_json::from_str::<LiveCertification>(&text)
                .map_err(|err| format!("invalid {}: {err}", path.display()))
        });

    match parsed {
        Ok(table) if table.version == CERTIFICATION_VERSION => table,
        Ok(table) => {
            eprintln!(
                "live_certification: unsupported version {} in {}, using the embedded default",
                table.version,
                path.display()
            );
            fallback_certification()
        }
        Err(err) => {
            eprintln!("live_certification: {err}; using the embedded default");
            fallback_certification()
        }
    }
}

/// The certification table, loaded once on first use and kept for the session.
fn certification() -> &'static LiveCertification {
    static TABLE: std::sync::OnceLock<LiveCertification> = std::sync::OnceLock::new();
    TABLE.get_or_init(load_certification)
}

/// Certification entry of a song, or `None` when the file does not list it.
pub(crate) fn live_song_certification(music_id: i32) -> Option<&'static CertifiedSong> {
    certification()
        .songs
        .iter()
        .find(|song| song.music_id == music_id)
}

/// Certification status of a song for the Live tab badge.
pub(crate) fn live_song_status(music_id: i32) -> LiveSongStatus {
    live_song_certification(music_id)
        .map(CertifiedSong::level)
        .unwrap_or(LiveSongStatus::Unknown)
}

/// Returns whether the specified concert song has been verified with 3D Live stage & camera bugs fixed.
pub(crate) fn is_verified_live_song(music_id: i32) -> bool {
    live_song_status(music_id) == LiveSongStatus::Verified
}

/// Prefix marking a song's certification in compact labels (`✓ `, `◐ `, or nothing).
fn certification_prefix(music_id: i32) -> &'static str {
    match live_song_status(music_id) {
        LiveSongStatus::Verified => "✓ ",
        LiveSongStatus::Partial => "◐ ",
        LiveSongStatus::Unknown => "",
    }
}

/// Draws the certification badge of a song: green for verified, warn for partial, nothing when
/// the song is not listed. The verified tooltip states the accepted-baseline meaning; partial
/// lists its baseline data and known issues.
pub(crate) fn draw_song_certification_badge(
    ui: &mut egui::Ui,
    p: &crate::theme::Palette,
    music_id: i32,
    compact: bool,
) -> Option<egui::Response> {
    let certified = live_song_certification(music_id)?;
    let status = certified.level();
    let (color, text) = match status {
        LiveSongStatus::Verified => (p.good, if compact { "✓" } else { t!("✓ Verified") }),
        LiveSongStatus::Partial => (p.warn, if compact { "◐" } else { t!("◐ Partial") }),
        LiveSongStatus::Unknown => return None,
    };
    let rich = RichText::new(text)
        .color(color)
        .strong()
        .size(if compact { 11.5 } else { 11.0 });
    let galley = egui::WidgetText::from(rich).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    );
    let pad = vec2(if compact { 8.0 } else { 12.0 }, 3.0);
    let size = galley.size() + pad;
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect(
            rect,
            CornerRadius::same(10),
            color.gamma_multiply(0.18),
            Stroke::new(1.0, color.gamma_multiply(0.65)),
            StrokeKind::Inside,
        );
        ui.painter()
            .galley(rect.center() - galley.size() / 2.0, galley, color);
    }
    let tooltip = match status {
        LiveSongStatus::Verified => {
            t!("This song has an accepted baseline and no open 3D Live bug.").to_string()
        }
        _ => {
            let mut text = t!(
                "This song is partially certified: its regression checkpoints pass, but known issues remain."
            )
            .to_string();
            text.push('\n');
            text.push_str(&tf!(
                "Baseline {} · {} checkpoints · data {}",
                certified.baseline,
                certified.checkpoints,
                certified.data_version
            ));
            if !certified.known_issues.is_empty() {
                text.push('\n');
                text.push_str(&tf!("Known issues: {}", certified.known_issues.join("; ")));
            }
            text
        }
    };
    Some(resp.on_hover_text(tooltip))
}

impl App {
    /// Selects a Winning Live song by `music_id` and initializes its default stage lineup.
    pub(crate) fn select_winning_live_song(&mut self, music_id: i32) {
        self.live_tab.selected_music_id = Some(music_id);
        self.live_tab.selected_slot_index = 0;

        let catalog = self.gameaudio.active_catalog().clone();
        if let Some(song) = self.gamelive.catalog.song(music_id).cloned() {
            self.live_tab.lineup = LiveLineup::for_song(&song, &catalog);
        } else if let Some(live_row) = catalog
            .master
            .live_songs
            .iter()
            .find(|s| s.music_id == music_id && s.has_live != 0)
        {
            let fallback_entry = LiveSongEntry {
                music_id,
                title: live_row.title.clone(),
                member_count: (live_row.live_member_number.max(1)) as usize,
                default_main_dress: live_row.default_main_dress,
                stage_env_id: None,
                cutt_name: Some(format!("Cutt_son{music_id}")),
                oke_ready: catalog.is_live_ready(music_id),
                ready_vocal_count: 0,
                permitted_chara_count: 0,
                has_livesettings: false,
                song_color: crate::gamelive::catalog::song_accent_rgb(music_id),
            };
            self.live_tab.lineup = LiveLineup::for_song(&fallback_entry, &catalog);
        }
    }

    /// User explicitly clicked a song row: toggles preview if already running,
    /// otherwise selects the song and starts a 20-second preview.
    pub(crate) fn user_select_live_song(&mut self, music_id: i32) {
        if self.live_tab.selected_music_id == Some(music_id)
            && self.live_tab.is_previewing(music_id)
        {
            self.stop_live_preview();
        } else {
            self.select_winning_live_song(music_id);
            self.start_live_preview(music_id);
        }
    }

    /// Starts a 20-second live audio preview for `music_id`.
    pub(crate) fn start_live_preview(&mut self, music_id: i32) {
        let Some(song) = self.gamelive.catalog.song(music_id).cloned() else {
            return;
        };

        if !song.oke_ready {
            self.live_tab.preview = None;
            self.toast(
                t!("Instrumental track (oke) is missing. Download in-game data to preview this concert."),
                crate::ui_util::ToastKind::Warn,
            );
            return;
        }

        self.live_tab.preview = Some(LivePreviewTimer {
            music_id,
            started_at: std::time::Instant::now(),
            duration_secs: 20.0,
            playback_started: false,
        });

        self.music.juke_queue.clear();

        if self.live_tab.unity_mode && self.gamelive.unity.is_connected() {
            self.gameaudio.stop();
            self.sync_unity_live();
            self.unity_send_transport("play", 0.0);
        } else {
            if self.gamelive.unity.is_connected() {
                self.unity_send_transport("stop", 0.0);
            }
            crate::gamelive::start_live_playback(
                &mut self.gameaudio,
                &self.live_tab.lineup,
                &song.title,
            );
        }
    }

    /// Stops any active live audio preview and pauses audio playback.
    pub(crate) fn stop_live_preview(&mut self) {
        if self.live_tab.preview.is_none() {
            return;
        }
        self.live_tab.preview = None;
        if self.live_tab.unity_mode && self.gamelive.unity.is_connected() {
            self.unity_send_transport("pause", 0.0);
        } else {
            self.gameaudio.pause();
        }
    }

    /// Promotes an active preview into full playback by discarding the 20s timeout.
    pub(crate) fn promote_live_preview_to_full(&mut self) {
        self.live_tab.preview = None;
    }

    /// Per-frame polling of the live preview timer. Call on each frame in App::update.
    pub(crate) fn poll_live_preview(&mut self) {
        let Some(preview) = &mut self.live_tab.preview else {
            return;
        };

        let mid = preview.music_id;

        let is_playing = if self.live_tab.unity_mode && self.gamelive.unity.is_connected() {
            self.gamelive
                .unity
                .last_loaded
                .as_ref()
                .map(|l| l.music_id == (mid as i64))
                .unwrap_or(false)
                && self
                    .gamelive
                    .unity
                    .display_state()
                    .map(|s| s.playing)
                    .unwrap_or(false)
        } else {
            self.gameaudio
                .current_live_score
                .as_ref()
                .map(|s| s.music_id == mid)
                .unwrap_or(false)
                && self.gameaudio.playback_state()
                    == crate::gameaudio::mixer::PlaybackState::Playing
        };

        if is_playing {
            if !preview.playback_started {
                preview.playback_started = true;
                preview.started_at = std::time::Instant::now();
            }

            if preview.started_at.elapsed().as_secs_f32() >= preview.duration_secs {
                self.live_tab.preview = None;
                if self.live_tab.unity_mode && self.gamelive.unity.is_connected() {
                    self.unity_send_transport("pause", 0.0);
                } else {
                    self.gameaudio.pause();
                }
            }
        } else if preview.started_at.elapsed().as_secs_f32() >= 25.0 {
            self.live_tab.preview = None;
        }
    }

    /// Switches the Live render mode (external Unity window vs built-in Lite) and persists it;
    /// turning Unity Live on launches the window, turning it off closes it.
    pub(crate) fn set_live_unity_mode(&mut self, on: bool) {
        if self.live_tab.unity_mode == on {
            return;
        }
        self.live_tab.unity_mode = on;
        crate::settings::set("gamelive_unity_mode", serde_json::json!(on));
        if on {
            self.start_unity_live();
        } else {
            self.stop_unity_live();
        }
    }

    /// Launches (or attaches to) the UmaYuLive Unity window for the selected song. The spawn
    /// arguments are all typed values; the bridge itself assembles the fixed argv list — the
    /// stage lineup rides along as `--lineup` so the boot load already builds the exact members.
    pub(crate) fn start_unity_live(&mut self) {
        // Re-clicking ▶ 3D Live on a covered window must bring it back: the raise fires as soon
        // as the window is (or already is) revealed, whether this launches or re-attaches.
        self.live_stage_raise.request(std::time::Instant::now());
        if crate::gamelive::control_mode() == crate::gamelive::LiveControlMode::Dock {
            self.live_dock_plugin.reset();
        } else {
            self.live_popup_plugin.reset();
            self.live_popup_plugin.open();
        }
        let exe = crate::settings::get("gamelive_unity_exe")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let port = UnityBridge::configured_port();
        if exe.trim().is_empty() || !std::path::Path::new(exe.trim()).is_file() {
            self.toast(
                t!("Unity Live executable is not configured. Set the path to UmaYuLive.exe in Settings → Game audio."),
                crate::ui_util::ToastKind::Warn,
            );
            return;
        }
        // In Unity mode the external window plays the audio; silence the built-in mixer.
        self.gameaudio.stop();
        if self.gamelive.unity.child_is_alive() || !unity_autolaunch() {
            // Re-attach instead of relaunching: Unity replays `ready` + `loaded` + `manifest` +
            // `state` on accept, so a song and lineup that are already on stage are never
            // reloaded (which would restart playback from zero).
            let already_staged = self.live_tab.selected_music_id.is_some_and(|id| {
                self.gamelive
                    .unity
                    .last_loaded
                    .is_some_and(|l| l.music_id == i64::from(id))
            });
            self.gamelive.unity.connect_existing(port);
            if !already_staged {
                self.sync_unity_live();
            }
            return;
        }
        let region = match self.gameaudio.active_region {
            crate::gameaudio::GameRegion::Global => "Global",
            crate::gameaudio::GameRegion::Jp => "Jp",
        };
        let window_mode = crate::gamelive::UnityBridge::configured_window_mode();
        let resolution = crate::gamelive::UnityBridge::configured_resolution();
        // Launch at the layout engine's exact 16:9 client size so Unity never has to resize (and
        // re-centre) after its reveal. A pinned resolution preset or a non-windowed mode keeps
        // the user's own values untouched.
        let stage_spec = crate::window_layout::StageWindowSpec::from_preset(window_mode, resolution);
        let launch = UnityLaunch {
            exe,
            port,
            data_path: self.gameaudio.game_path.trim().to_string(),
            region,
            music_id: self.live_tab.selected_music_id,
            lineup: self.live_tab.lineup.unity_argv(),
            window_mode: Some(window_mode),
            window_size: self
                .window_layout
                .suggested_stage_window_size(
                    crate::window_layout::WindowRole::Live3d,
                    stage_spec,
                    crate::gamelive::control_mode(),
                )
                .or_else(UnityBridge::configured_launch_window_size),
            resolution: Some(resolution),
            msaa: crate::gamelive::UnityBridge::configured_msaa(),
        };
        if let Err(e) = self.gamelive.unity.spawn(&launch) {
            self.toast(
                tf!("Couldn't launch Unity Live: {}", e),
                crate::ui_util::ToastKind::Error,
            );
        }
    }

    /// Pushes the selected song and the current stage lineup to the Unity window
    /// (`set_lineup` + `load_song`). The bridge queues the commands until the handshake
    /// completes, so this is safe to call right after connecting.
    pub(crate) fn sync_unity_live(&mut self) {
        let Some(music_id) = self.live_tab.selected_music_id else {
            return;
        };
        // A new song reloads the stage and re-centres the window: raise it again on reveal.
        self.live_stage_raise.request(std::time::Instant::now());
        let _ = self.gamelive.unity.send(serde_json::json!({
            "cmd": "set_lineup",
            "slots": self.live_tab.lineup.unity_slots(),
        }));
        let region = match self.gameaudio.active_region {
            crate::gameaudio::GameRegion::Global => "Global",
            crate::gameaudio::GameRegion::Jp => "Jp",
        };
        let _ = self.gamelive.unity.send(serde_json::json!({
            "cmd": "load_song",
            "music_id": music_id,
            "region": region,
        }));
    }

    /// Closes the Unity window and ends the bridge session.
    pub(crate) fn stop_unity_live(&mut self) {
        self.gamelive.unity.shutdown();
        self.live_popup_plugin.reset();
        self.live_dock_plugin.reset();
    }

    /// Sends the Unity window a playback command from the mini-player's remote transport
    /// (`play`/`pause`/`stop`/`seek`; `secs` only matters for `seek`). The bridge queues it
    /// while the handshake is still pending and drops it when there is no session.
    pub(crate) fn unity_send_transport(&mut self, cmd: &str, secs: f64) {
        self.gamelive.unity.send_transport(cmd, secs);
    }

    /// Sends a screenshot request to Unity with the current screenshot folder and chosen scale.
    pub(crate) fn unity_take_screenshot(&mut self, scale: Option<u32>) -> bool {
        if let Some(scale) = scale {
            self.live_tab.screenshot_scale = scale.max(1);
        }
        crate::gamelive::take_live_screenshot(&mut self.gamelive.unity, &mut self.live_tab)
    }

    /// Render-mode cluster (built-in Lite vs the external Unity window) with the connection
    /// badge, plus Stop/Retry depending on the bridge status.
    fn unity_live_cluster(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let mut mode = self.live_tab.unity_mode;
        let options = [
            (
                false,
                t!("🎬 Lite 2D").to_string(),
                t!("Built-in 2D formation diagram and 3D viewport, with audio played by UmaYu"),
            ),
            (
                true,
                t!("▶ 3D Live").to_string(),
                t!(
                    "Open the concert in the external UmaYuLive (Unity) window — it renders the stage and plays the song there"
                ),
            ),
        ];
        segmented(ui, &mut mode, &options);
        if mode != self.live_tab.unity_mode {
            self.set_live_unity_mode(mode);
        }

        ui.add_space(6.0);
        match self.gamelive.unity.status() {
            UnityBridgeStatus::Idle => {
                if mode {
                    let exe = crate::settings::get("gamelive_unity_exe")
                        .and_then(|v| v.as_str().map(str::to_string))
                        .unwrap_or_default();
                    let is_configured =
                        !exe.trim().is_empty() && std::path::Path::new(exe.trim()).is_file();
                    if is_configured {
                        badge(ui, t!("⚪ Not running"), p.weak)
                            .on_hover_text(t!("Press ▶ 3D Live to launch the Unity window"));
                        if ui
                            .small_button(t!("▶ Launch"))
                            .on_hover_text(t!("Launch the Unity Live window now"))
                            .clicked()
                        {
                            self.start_unity_live();
                        }
                    } else {
                        badge(ui, t!("⚠️ Not configured"), p.warn).on_hover_text(t!(
                            "Unity Live executable is not configured or not found on disk"
                        ));
                    }
                }
            }
            UnityBridgeStatus::Starting => {
                if self.gamelive.unity.is_reconnecting() {
                    badge(ui, t!("🔄 Reconnecting to UmaYuLive…"), p.warn).on_hover_text(t!(
                        "The socket dropped while the stage was loading; UmaYu is re-attaching to the running window without reloading the song"
                    ));
                } else {
                    badge(ui, t!("⏳ Starting Unity…"), p.accent).on_hover_text(t!(
                        "The Unity window is booting; this can take up to a minute"
                    ));
                }
                ui.label(
                    egui::RichText::new(t!(
                        "⏳ Preloading 3D Live data & models in background… The UmaYu Live window will open automatically when ready"
                    ))
                    .size(11.5)
                        .color(p.accent),
                );
                if ui
                    .small_button(t!("⏹ Cancel"))
                    .on_hover_text(t!("Stop waiting and cancel Unity startup"))
                    .clicked()
                {
                    self.stop_unity_live();
                }
            }
            UnityBridgeStatus::Connected => {
                let r = badge(ui, t!("🟢 Connected"), p.good);
                let hover = match self.gamelive.unity.last_loaded {
                    Some(l) => tf!(
                        "Live #{} · {}s · {} members",
                        l.music_id,
                        l.duration_secs as u32,
                        l.member_count
                    ),
                    None => t!("The Unity window is connected").to_string(),
                };
                r.on_hover_text(hover);
                if self.gamelive.unity.last_loaded.is_none() {
                    ui.label(
                        egui::RichText::new(t!(
                            "⏳ Preloading 3D Live data & models in background… The UmaYu Live window will open automatically when ready"
                        ))
                        .size(11.5)
                            .color(p.accent),
                    );
                }
                if ui
                    .small_button(t!("↻ Apply"))
                    .on_hover_text(t!(
                        "Send the selected song and stage lineup to the Unity window (rebuilds the stage there)"
                    ))
                    .clicked()
                {
                    self.sync_unity_live();
                }
                if ui
                    .small_button(t!("⏹ Stop"))
                    .on_hover_text(t!("Close the Unity window"))
                    .clicked()
                {
                    self.stop_unity_live();
                }
                // The 🗗 button belongs to pop-up mode; the dock replaces it in dock mode.
                if crate::gamelive::control_mode() == crate::gamelive::LiveControlMode::Popup {
                    let popup_btn_label = if self.live_popup_plugin.is_open {
                        "🗗 Pop-up ✓"
                    } else {
                        "🗗 Pop-up"
                    };
                    if ui
                        .small_button(popup_btn_label)
                        .on_hover_text(t!(
                            "Open or focus the floating 3D Live control pop-up window"
                        ))
                        .clicked()
                    {
                        self.live_popup_plugin.open();
                    }
                }
                ui.add_space(6.0);
                // Camera mode picker: live once Unity has a stage on screen (the command is
                // rejected with `no_song_loaded` before that). The active mode mirrors Unity's
                // `camera_mode` echo, so it stays truthful across re-connects and song reloads.
                if self.gamelive.unity.last_loaded.is_some() {
                    let mut camera = self.gamelive.unity.camera();
                    let camera_options = [
                        (
                            UnityCameraMode::Auto,
                            t!("🎥 Auto").to_string(),
                            t!("The song's own camera timeline (close-ups, wide shots)"),
                        ),
                        (
                            UnityCameraMode::Free,
                            t!("🖱 Free").to_string(),
                            t!(
                                "Free fly camera: WASD to move, mouse drag/Tab to look, Q/E for up/down, Shift for fast"
                            ),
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
                    segmented(ui, &mut camera, &camera_options);
                    if camera != self.gamelive.unity.camera() {
                        self.gamelive.unity.send_camera(camera);
                    }
                    if camera == UnityCameraMode::Face {
                        ui.add_space(4.0);
                        let mut fov_dist = self.gamelive.unity.fov_dist;
                        let slider = egui::Slider::new(&mut fov_dist, 0.25..=2.0)
                            .step_by(0.05)
                            .suffix("m")
                            .text(t!("Face Dist"));
                        if ui
                            .add(slider)
                            .on_hover_text(t!("Adjust Face Cam distance from face (0.25m – 2.00m)"))
                            .changed()
                        {
                            self.gamelive.unity.set_fov_dist(fov_dist);
                        }
                    }
                    if camera == UnityCameraMode::Free {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(t!(
                                "WASD: Move | Mouse: Look | Q/E: Up/Down | Shift: Fast"
                            ))
                            .size(11.0)
                            .color(p.weak),
                        );
                    }

                    ui.add_space(6.0);
                    let mut current_fps = self.gamelive.unity.fps;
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
                    if current_fps != self.gamelive.unity.fps {
                        self.gamelive.unity.set_fps(current_fps);
                    }

                    let mut lyrics = self.gamelive.unity.lyrics_enabled;
                    if ui
                        .checkbox(&mut lyrics, t!("🎤 Lyrics"))
                        .on_hover_text(t!("Toggle 3D karaoke subtitle lyrics display on stage"))
                        .changed()
                    {
                        self.gamelive.unity.set_lyrics(lyrics);
                    }

                    ui.add_space(4.0);
                    let mut current_filter = self.gamelive.unity.color_filter();
                    egui::ComboBox::from_id_salt("tab_live_color_filter_combo")
                        .selected_text(format!("🎨 {}", current_filter.label()))
                        .show_ui(ui, |ui| {
                            for filter in UnityColorFilter::ALL {
                                if ui
                                    .selectable_value(&mut current_filter, filter, filter.label())
                                    .clicked()
                                {
                                    self.gamelive.unity.set_color_filter(filter);
                                }
                            }
                        });

                    if let Some(state) = self.gamelive.unity.display_state() {
                        ui.add_space(6.0);
                        let dur = self
                            .gamelive
                            .unity
                            .last_loaded
                            .map_or(0.0, |l| l.duration_secs);
                        let play_pause_icon = if state.playing { "⏸" } else { "▶" };
                        if ui
                            .small_button(play_pause_icon)
                            .on_hover_text(if state.playing {
                                t!("Pause")
                            } else {
                                t!("Play")
                            })
                            .clicked()
                        {
                            self.unity_send_transport(
                                if state.playing { "pause" } else { "play" },
                                0.0,
                            );
                        }

                        if dur > 0.0 {
                            let mut seek_pos = self
                                .live_tab
                                .scrub_secs
                                .map_or(state.pos_secs, |s| s as f64);
                            let time_str = format!(
                                "{}:{:02} / {}:{:02}",
                                (seek_pos.round() as u64) / 60,
                                (seek_pos.round() as u64) % 60,
                                (dur.round() as u64) / 60,
                                (dur.round() as u64) % 60
                            );
                            ui.label(RichText::new(time_str).size(11.0).color(
                                if self.live_tab.scrub_secs.is_some() {
                                    p.accent
                                } else {
                                    p.weak
                                },
                            ));
                            let target_time_str = format_time_display(seek_pos.round() as f32);
                            let slider =
                                egui::Slider::new(&mut seek_pos, 0.0..=dur).show_value(false);
                            let resp = ui
                                .add_sized([100.0, 18.0], slider)
                                .on_hover_text(format!("⏱ {}", target_time_str));
                            if resp.drag_stopped() {
                                let target = self
                                    .live_tab
                                    .scrub_secs
                                    .map_or(seek_pos, |s| s as f64)
                                    .round();
                                self.unity_send_transport("seek", target);
                                self.live_tab.scrub_secs = None;
                            } else if resp.drag_started() || resp.dragged() {
                                self.live_tab.scrub_secs = Some(seek_pos.round() as f32);
                            } else if resp.clicked() {
                                self.unity_send_transport("seek", seek_pos.round());
                                self.live_tab.scrub_secs = None;
                            }
                        }
                    }
                    // Facial-expression toggle: faces come from the song's own timeline
                    // (mouth shapes + expressions); off holds every face at its neutral
                    // pose. The checkbox mirrors Unity's `face_enabled` echo.
                    let mut face = self.gamelive.unity.face();
                    ui.checkbox(&mut face, t!("😊 Facial expressions")).on_hover_text(t!(
                        "Toggle facial animation and lipsync in the Unity window (off = neutral faces)"
                    ));
                    if face != self.gamelive.unity.face() {
                        self.gamelive.unity.send_fx_face(face);
                    }
                    // Stage-FX toggles: four effect layers Unity animates along the song's
                    // own timeline. Each checkbox mirrors Unity's `*_enabled` echo.
                    let mut fx = self.gamelive.unity.fx();
                    ui.checkbox(&mut fx.cyalume, t!("🔦 Cyalume")).on_hover_text(t!(
                        "Audience penlight wall changing colors with the song (off = penlights go dark)"
                    ));
                    ui.checkbox(&mut fx.monitor, t!("📺 Monitors")).on_hover_text(t!(
                        "Stage LED monitor screens following the song's monitor timeline (off = screens go still)"
                    ));
                    ui.checkbox(&mut fx.laser, t!("⚡ Lasers"))
                        .on_hover_text(t!(
                            "Stage laser show following the song's timeline (off = lasers go dark)"
                        ));
                    ui.checkbox(&mut fx.stage, t!("💡 Stage lights")).on_hover_text(t!(
                        "Stage wash/blink spotlights following the song's timeline (off = plain stage lighting)"
                    ));
                    if fx != self.gamelive.unity.fx() {
                        self.gamelive.unity.send_fx(fx);
                    }
                    ui.add_space(6.0);
                    let snap_btn = ui.small_button(t!("📸 Screenshot"));
                    if snap_btn
                        .on_hover_text(t!(
                            "Capture high-quality lossless PNG screenshot from the Unity window"
                        ))
                        .clicked()
                    {
                        self.unity_take_screenshot(None);
                    }
                    for s in [1u32, 2u32] {
                        let is_active = self.live_tab.screenshot_scale == s;
                        let label = format!("{s}x");
                        let btn = if is_active {
                            egui::Button::new(RichText::new(label).size(10.5).color(p.accent))
                                .fill(p.accent.gamma_multiply(0.18))
                        } else {
                            egui::Button::new(RichText::new(label).size(10.5).color(p.weak))
                        };
                        if ui
                            .add(btn)
                            .on_hover_text(tf!("Screenshot resolution scale factor: {}x", s))
                            .clicked()
                        {
                            self.live_tab.screenshot_scale = s;
                            crate::settings::set("gamelive_screenshot_scale", serde_json::json!(s));
                            crate::gamelive::sync_unity_shared_config(
                                self.live_tab.screenshot_dir.as_deref(),
                                s,
                            );
                        }
                    }
                    let folder_btn = ui.small_button(t!("📁 Folder"));
                    if folder_btn
                        .on_hover_text(t!("Open screenshots folder in Windows Explorer"))
                        .clicked()
                    {
                        if let Err(e) = crate::gamelive::open_screenshot_dir(
                            self.live_tab.screenshot_dir.as_deref(),
                        ) {
                            self.toast(e, crate::ui_util::ToastKind::Warn);
                        }
                    }
                }
            }
            UnityBridgeStatus::Lost(ref reason) => {
                badge(ui, t!("🔴 Disconnected"), p.bad)
                    .on_hover_text(tf!("Unity Live disconnected: {}", reason));
                if ui
                    .small_button(t!("🔁 Retry"))
                    .on_hover_text(t!("Start the Unity window again"))
                    .clicked()
                {
                    self.start_unity_live();
                }
                if ui
                    .small_button(t!("🎬 Switch to Lite 2D"))
                    .on_hover_text(t!("Switch back to the built-in 2D/3D renderer"))
                    .clicked()
                {
                    self.set_live_unity_mode(false);
                }
            }
        }
    }

    /// Banner shown when Unity Live mode is turned on but the executable has not been configured.
    fn live_unity_unconfigured_banner(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("⚠️").size(22.0).color(p.warn));
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(semibold(t!("Unity Live is not configured"), 14.5));
                    ui.label(
                        RichText::new(t!(
                            "To watch concerts in 3D with authentic stage lighting, dynamic camera timeline, and facial animations, set the path to UmaYuLive.exe (built from the Unity project)."
                        ))
                        .size(12.5)
                        .color(p.weak),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button(t!("📁 Select UmaYuLive.exe…")).clicked() {
                            let mut dialog = rfd::FileDialog::new()
                                .set_title(t!("Select the UmaYuLive executable"))
                                .add_filter("Executable", &["exe"]);
                            let cur = crate::settings::get("gamelive_unity_exe")
                                .and_then(|v| v.as_str().map(str::to_string))
                                .unwrap_or_default();
                            if !cur.trim().is_empty() {
                                let path = std::path::Path::new(cur.trim());
                                if let Some(parent) = path.parent() {
                                    if parent.is_dir() {
                                        dialog = dialog.set_directory(parent);
                                    }
                                }
                            }
                            if let Some(file) = dialog.pick_file() {
                                let p_str = file.display().to_string();
                                crate::settings::set("gamelive_unity_exe", serde_json::json!(p_str));
                                self.start_unity_live();
                            }
                        }
                        if ui
                            .button(t!("⚙ Open Setup & Auto-Build in Settings"))
                            .on_hover_text(t!(
                                "Build tools check, the setup guide and the automatic build live in Settings → Game audio"
                            ))
                            .clicked()
                        {
                            self.open_settings(crate::settings_page::SettingsPage::GameAudio);
                        }
                        if ui.button(t!("🎬 Switch to Lite 2D mode")).clicked() {
                            self.set_live_unity_mode(false);
                        }
                    });
                });
            });
        });
        ui.add_space(8.0);
    }

    /// Banner shown when the Unity Live session disconnected unexpectedly.
    fn live_unity_lost_banner(&mut self, ui: &mut egui::Ui, reason: &str) {
        let p = pal(ui);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("🔴").size(22.0).color(p.bad));
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(semibold(t!("Unity Live window disconnected"), 14.5));
                    ui.label(
                        RichText::new(tf!("Reason: {}", reason))
                            .size(12.5)
                            .color(p.weak),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button(t!("🔁 Reconnect / Restart")).clicked() {
                            self.start_unity_live();
                        }
                        if ui.button(t!("🎬 Switch to Lite 2D mode")).clicked() {
                            self.set_live_unity_mode(false);
                        }
                        if ui.button(t!("⚙ Check Settings")).clicked() {
                            self.open_settings(crate::settings_page::SettingsPage::GameAudio);
                        }
                    });
                });
            });
        });
        ui.add_space(8.0);
    }

    /// Banner shown while the Unity Live process is booting.
    fn live_unity_starting_banner(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(semibold(t!("Starting Unity Live window…"), 14.5));
                    ui.label(
                        RichText::new(t!(
                            "⏳ Preloading 3D Live data & models in background… The UmaYu Live window will open automatically when ready"
                        ))
                        .size(12.5)
                            .color(p.accent),
                    );
                    ui.add_space(6.0);
                    if ui.button(t!("⏹ Cancel")).clicked() {
                        self.stop_unity_live();
                    }
                });
            });
        });
        ui.add_space(8.0);
    }

    /// Banner shown while the bridge silently re-attaches to a Unity window that is still
    /// running (the song keeps loading there; no reload is triggered).
    fn live_unity_reconnecting_banner(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(semibold(t!("🔄 Reconnecting to UmaYuLive…"), 14.5));
                    ui.label(
                        RichText::new(t!(
                            "The Unity window is still loading the stage; UmaYu is re-attaching automatically and keeps your controls ready"
                        ))
                        .size(12.5)
                        .color(p.warn),
                    );
                    ui.add_space(6.0);
                    if ui.button(t!("⏹ Stop")).clicked() {
                        self.stop_unity_live();
                    }
                });
            });
        });
        ui.add_space(8.0);
    }

    /// Banner shown while Unity is connected but still preloading the stage/song models in background.
    fn live_unity_preloading_banner(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.add_space(4.0);
                ui.vertical(|ui| {
                    ui.label(semibold(t!("Preparing 3D Live stage…"), 14.5));
                    ui.label(
                        RichText::new(t!(
                            "⏳ Preloading 3D Live data & models in background… The UmaYu Live window will open automatically when ready"
                        ))
                        .size(12.5)
                            .color(p.accent),
                    );
                    ui.add_space(6.0);
                    if ui.button(t!("⏹ Stop")).clicked() {
                        self.stop_unity_live();
                    }
                });
            });
        });
        ui.add_space(8.0);
    }

    /// Card "📦 Assets": checks the loaded song's manifest assets against the local game data.
    ///
    /// Only rendered and evaluated when Live DevTools (DEV mode) is enabled. The disk check is
    /// cached per manifest session and catalog generation, so it runs once per song load and is
    /// recomputed when the catalog finishes loading.
    fn live_assets_panel(&mut self, ui: &mut egui::Ui, manifest: &LiveManifest) {
        let dev_enabled = crate::gamelive::devtools_enabled();
        if !dev_enabled {
            self.live_tab.asset_preflight = None;
            return;
        }

        let (game_path, entries, generation) = {
            let catalog = self.gameaudio.active_catalog();
            (
                catalog.game_path.trim().to_string(),
                std::sync::Arc::clone(&catalog.manifest_entries),
                (catalog.load_generation, catalog.scan_generation),
            )
        };
        if let Some(missing_count) = self.live_tab.sync_asset_preflight(
            dev_enabled,
            manifest,
            &entries,
            std::path::Path::new(&game_path),
            generation,
        ) {
            self.toast(
                tf!(
                    "⚠️ {} asset(s) missing for song #{}",
                    missing_count,
                    manifest.music_id
                ),
                crate::ui_util::ToastKind::Warn,
            );
        }

        let Some((_, missing)) = self.live_tab.asset_preflight.as_ref() else {
            return;
        };
        let total = manifest.assets.len();
        let p = pal(ui);

        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t!("📦 ASSETS"))
                        .size(11.5)
                        .color(p.accent)
                        .strong(),
                );
                ui.add_space(8.0);
                if missing.is_empty() {
                    badge(ui, tf!("All {} available", total), p.good);
                } else {
                    badge(ui, tf!("{} missing", missing.len()), p.warn);
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(tf!(
                            "{}/{} resolved",
                            total.saturating_sub(missing.len()),
                            total
                        ))
                        .size(11.0)
                        .color(p.weak),
                    );
                });
            });

            if missing.is_empty() {
                return;
            }

            ui.add_space(4.0);
            ui.label(
                RichText::new(tf!(
                    "{} asset(s) referenced by this song are unavailable:",
                    missing.len()
                ))
                .size(11.5)
                .color(p.warn),
            );
            ui.add_space(2.0);
            egui::ScrollArea::vertical()
                .id_salt("live_assets_missing_scroll")
                .max_height(132.0)
                .show(ui, |ui| {
                    for item in missing {
                        let label = match &item.dependency_of {
                            Some(parent) => tf!("{} (required by {})", item.name, parent),
                            None => item.name.clone(),
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("•").size(11.5).color(p.warn));
                            ui.label(
                                RichText::new(tf!("{} — {}", label, t!(item.reason.label())))
                                    .size(11.5)
                                    .color(p.text),
                            );
                        })
                        .response
                        .on_hover_text(&item.name);
                    }
                });
        });
        ui.add_space(8.0);
    }

    /// Main entry point for rendering the Live tab.
    pub(crate) fn live_tab(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.live_tab.poll(&ctx);

        if self.live_tab.last_readiness_version != self.gameaudio.readiness_version {
            self.live_tab.last_readiness_version = self.gameaudio.readiness_version;
            self.live_tab.textures.clear_failed();
        }

        let is_configured = self.gameaudio.active_catalog().is_configured();
        let cat_status = self.gameaudio.active_catalog().status.clone();
        self.gamelive
            .sync_with_gameaudio(&cat_status, is_configured);

        if cat_status == crate::gameaudio::GameAudioStatus::Ready {
            let active_cat = self.gameaudio.active_catalog().clone();
            self.gamelive.ensure_catalog_loaded(&active_cat);
        }

        // Auto-select the first available song once the catalog is ready
        if self.live_tab.selected_music_id.is_none() && !self.gamelive.catalog.songs.is_empty() {
            let preferred_id = self
                .gamelive
                .catalog
                .songs
                .iter()
                .find(|s| s.oke_ready && s.ready_vocal_count > 0)
                .or_else(|| self.gamelive.catalog.songs.iter().find(|s| s.oke_ready))
                .or_else(|| self.gamelive.catalog.songs.first())
                .map(|s| s.music_id);
            if let Some(mid) = preferred_id {
                self.select_winning_live_song(mid);
            }
        } else if let Some(mid) = self.live_tab.selected_music_id {
            if self.gamelive.catalog.song(mid).is_none() {
                let fallback_id = self
                    .gamelive
                    .catalog
                    .songs
                    .iter()
                    .find(|s| s.oke_ready && s.ready_vocal_count > 0)
                    .or_else(|| self.gamelive.catalog.songs.iter().find(|s| s.oke_ready))
                    .or_else(|| self.gamelive.catalog.songs.first())
                    .map(|s| s.music_id);
                if let Some(new_mid) = fallback_id {
                    self.select_winning_live_song(new_mid);
                } else {
                    self.live_tab.selected_music_id = None;
                }
            } else if self.live_tab.lineup.music_id != mid {
                self.select_winning_live_song(mid);
            }
        }

        egui::Panel::top("live_bar")
            .frame(egui::Frame::new().inner_margin(Margin {
                left: 14,
                right: 18,
                top: 12,
                bottom: 10,
            }))
            .show(ui, |ui| self.live_bar(ui));

        if cat_status == crate::gameaudio::GameAudioStatus::Ready {
            egui::Panel::bottom("live_player_bar")
                .frame(
                    egui::Frame::new()
                        .fill(pal(ui).surface)
                        .stroke(Stroke::new(1.0, pal(ui).border))
                        .inner_margin(Margin::symmetric(14, 8)),
                )
                .show(ui, |ui| self.live_player_bar(ui));
        }

        egui::CentralPanel::default()
            .frame(crate::page_frame())
            .show(ui, |ui| {
                let p = pal(ui);
                if !is_configured {
                    let reg_label = self.gameaudio.active_region.label();
                    ui.vertical_centered(|ui| {
                        ui.add_space(16.0);
                        ui.label(
                            RichText::new(format!(
                                "⚠ {reg_label} {}",
                                t!("game directory is not configured.")
                            ))
                            .size(16.0)
                            .color(p.warn)
                            .strong(),
                        );
                    });
                    if empty_state_action(
                        ui,
                        "🎬",
                        "Set up your game folder for Winning Live",
                        "Winning Live uses the same local game Persistent directory as Game audio. Configure it in Settings → Game audio to load live concerts.",
                        Some("⚙ Open Settings"),
                    ) {
                        self.open_settings(crate::settings_page::SettingsPage::GameAudio);
                    }
                } else if let crate::gameaudio::GameAudioStatus::Error(err) = &cat_status {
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
                } else if matches!(
                    cat_status,
                    crate::gameaudio::GameAudioStatus::Loading
                        | crate::gameaudio::GameAudioStatus::Scanning
                ) || self.gameaudio.status == crate::gameaudio::GameAudioStatus::Scanning
                    || (self.gamelive.is_building_catalog && self.gamelive.catalog.songs.is_empty())
                {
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
                } else if matches!(
                    cat_status,
                    crate::gameaudio::GameAudioStatus::Disabled
                        | crate::gameaudio::GameAudioStatus::Idle
                ) {
                    if empty_state_action(
                        ui,
                        "🎬",
                        "Game data is ready to load",
                        "Load the local game manifest and master database to browse Winning Live songs and stage formations.",
                        Some("🔄 Load game data"),
                    ) {
                        self.gameaudio.start_load_region(self.gameaudio.active_region);
                    }
                } else {
                    match self.live_tab.sub_tab {
                        LiveSubTab::Studio => self.live_studio_tab(ui),
                        LiveSubTab::Songs => self.live_songs_tab(ui),
                    }
                }
            });
    }

    /// Top bar for the Live tab with sub-tabs, region switch, and quick actions.
    fn live_bar(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            ui.label(semibold(t!("🎬 Live"), 22.0));
            ui.add_space(4.0);
            badge(ui, t!("Beta"), p.accent);
            ui.add_space(10.0);

            let live_count = if !self.gamelive.catalog.songs.is_empty() {
                self.gamelive.catalog.songs.len()
            } else {
                self.gameaudio
                    .master
                    .live_songs
                    .iter()
                    .filter(|s| s.has_live != 0)
                    .count()
            };
            let options = [
                (
                    LiveSubTab::Studio,
                    t!("🎭 Studio").to_string(),
                    t!("Customize stage lineup, costumes, and watch the Winning Live performance"),
                ),
                (
                    LiveSubTab::Songs,
                    if live_count > 0 {
                        tf!("🎶 Songs  {}", live_count)
                    } else {
                        t!("🎶 Songs").to_string()
                    },
                    t!("Browse live concert catalog and select a song to perform"),
                ),
            ];
            segmented(ui, &mut self.live_tab.sub_tab, &options);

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
                self.live_tab.textures.clear();
                self.live_tab.selected_music_id = None;
                self.switch_gameaudio_region(current_reg);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                crate::ui_util::header_chibi(ui);
                if ui
                    .small_button(t!("⚙ Settings"))
                    .on_hover_text(t!("Open Game audio & Winning Live settings"))
                    .clicked()
                {
                    self.open_settings(crate::settings_page::SettingsPage::GameAudio);
                }
                if self.gameaudio.readiness.is_scanning {
                    ui.label(
                        RichText::new(t!("↻ Scanning disk..."))
                            .color(p.weak)
                            .size(12.0),
                    );
                } else if self.gameaudio.active_catalog().is_ready()
                    && ui
                        .small_button(t!("↻ Rescan"))
                        .on_hover_text(t!("Rescan game files on disk to update downloaded status"))
                        .clicked()
                {
                    self.gameaudio.start_readiness_scan();
                }
            });
        });

        let explain = match self.live_tab.sub_tab {
            LiveSubTab::Studio => t!(
                "Winning Live stage studio: customize performer lineup, outfits, and watch synchronized concert performances."
            ),
            LiveSubTab::Songs => t!(
                "Concert song catalog: browse available live tracks from local game data and inspect member formations."
            ),
        };
        ui.label(RichText::new(explain).size(13.0).color(p.weak));

        ui.add_space(5.0);
        let reg_label = self.gameaudio.active_region.label();
        egui::Frame::new()
            .fill(p.warn.gamma_multiply(if ui.visuals().dark_mode { 0.10 } else { 0.06 }))
            .stroke(Stroke::new(
                1.0,
                p.warn.gamma_multiply(if ui.visuals().dark_mode { 0.45 } else { 0.35 }),
            ))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin {
                left: 8,
                right: 8,
                top: 4,
                bottom: 4,
            })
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

    /// Filters the `LiveCatalog` songs according to current search and availability checkboxes.
    fn filtered_live_songs(&self) -> Vec<LiveSongEntry> {
        let q = self.live_tab.search.trim().to_lowercase();
        let only_dl = self.live_tab.only_downloaded;
        let only_vocals = self.live_tab.only_has_vocals;

        self.gamelive
            .catalog
            .songs
            .iter()
            .filter(|s| {
                if only_dl && !s.oke_ready {
                    return false;
                }
                if only_vocals && s.ready_vocal_count == 0 {
                    return false;
                }
                if !q.is_empty() {
                    let id_str = s.music_id.to_string();
                    let title_lower = s.title.to_lowercase();
                    let stage_str = s.stage_env_id.map(|id| id.to_string()).unwrap_or_default();
                    if !id_str.contains(&q) && !title_lower.contains(&q) && !stage_str.contains(&q)
                    {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect()
    }

    /// Studio sub-tab: Left collapsible song selector sidebar + Right stage formation diagram & lineup customizer.
    fn live_studio_tab(&mut self, ui: &mut egui::Ui) {
        let filtered = self.filtered_live_songs();
        let avail_w = ui.available_width();

        if avail_w < 780.0 {
            self.live_studio_compact_bar(ui, &filtered);
            ui.add_space(6.0);
            self.live_studio_main_panel(ui);
            return;
        }

        ui.horizontal_top(|ui| {
            if self.live_tab.sidebar_open {
                let sidebar_w = (avail_w * 0.28).clamp(240.0, 320.0);
                egui::Frame::new()
                    .inner_margin(Margin::same(10))
                    .fill(pal(ui).input.gamma_multiply(0.35))
                    .corner_radius(CornerRadius::same(10))
                    .stroke(Stroke::new(1.0, pal(ui).border))
                    .show(ui, |ui| {
                        ui.allocate_ui_with_layout(
                            vec2(sidebar_w, ui.available_height()),
                            Layout::top_down(Align::Min),
                            |ui| {
                                self.live_studio_sidebar(ui, &filtered);
                            },
                        );
                    });
                ui.add_space(8.0);
            }

            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), ui.available_height()),
                Layout::top_down(Align::Min),
                |ui| {
                    if !self.live_tab.sidebar_open {
                        self.live_studio_compact_bar(ui, &filtered);
                        ui.add_space(6.0);
                    }
                    self.live_studio_main_panel(ui);
                },
            );
        });
    }

    /// Left sidebar in Studio sub-tab: search, filters, and scrollable song list with jackets.
    fn live_studio_sidebar(&mut self, ui: &mut egui::Ui, filtered: &[LiveSongEntry]) {
        let p = pal(ui);

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(t!("CONCERT TRACKS"))
                    .size(11.0)
                    .color(p.weak)
                    .strong(),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .small_button("◀")
                    .on_hover_text(t!("Fold the song list away for more stage room"))
                    .clicked()
                {
                    self.live_tab.sidebar_open = false;
                }
            });
        });
        ui.add_space(4.0);

        let search_resp = ui.add(
            egui::TextEdit::singleline(&mut self.live_tab.search)
                .hint_text(t!("Search song title or ID (Ctrl+F)"))
                .desired_width(f32::INFINITY),
        );
        if self.focus_search.get() {
            search_resp.request_focus();
            self.focus_search.set(false);
        }

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.live_tab.only_downloaded, t!("Downloaded only"));
            ui.checkbox(&mut self.live_tab.only_has_vocals, t!("Has vocals"));
            if !self.live_tab.search.is_empty()
                || self.live_tab.only_downloaded
                || self.live_tab.only_has_vocals
            {
                if ui
                    .small_button("↺")
                    .on_hover_text(t!("Reset all search queries and filters to default"))
                    .clicked()
                {
                    self.live_tab.search.clear();
                    self.live_tab.only_downloaded = false;
                    self.live_tab.only_has_vocals = false;
                }
            }
        });

        ui.add_space(4.0);
        ui.label(
            RichText::new(tf!(
                "Showing {} / {} concerts",
                filtered.len(),
                self.gamelive.catalog.songs.len()
            ))
            .size(11.5)
            .color(p.weak),
        );
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(4.0);

        let mut pick_song = None;
        let game_path = self.gameaudio.game_path.clone();
        let manifest = self.gameaudio.manifest_entries.clone();

        let mut sorted_songs: Vec<&LiveSongEntry> = filtered.iter().collect();
        sorted_songs.sort_by_key(|s| {
            if is_verified_live_song(s.music_id) {
                0
            } else {
                1
            }
        });

        egui::ScrollArea::vertical()
            .id_salt("live_studio_sidebar_songs")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for song in sorted_songs {
                    let is_sel = self.live_tab.selected_music_id == Some(song.music_id);
                    let is_ver = is_verified_live_song(song.music_id);
                    let row_fill = if is_sel && is_ver {
                        p.good.gamma_multiply(0.24)
                    } else if is_sel {
                        p.accent.gamma_multiply(0.18)
                    } else if is_ver {
                        p.good.gamma_multiply(0.14)
                    } else {
                        p.surface.gamma_multiply(0.65)
                    };
                    let row_stroke = if is_ver {
                        Stroke::new(1.5, p.good.gamma_multiply(0.85))
                    } else {
                        Stroke::new(
                            if is_sel { 1.5 } else { 1.0 },
                            if is_sel {
                                p.accent
                            } else {
                                p.border.gamma_multiply(0.6)
                            },
                        )
                    };

                    let frame_resp = egui::Frame::new()
                        .fill(row_fill)
                        .stroke(row_stroke)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                // Jacket thumbnail (36x36)
                                let (j_rect, _) =
                                    ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
                                if let Some(tex) = self.live_tab.textures.get_or_request_jacket(
                                    &game_path,
                                    song.music_id,
                                    &manifest,
                                ) {
                                    egui::Image::from_texture(tex)
                                        .corner_radius(CornerRadius::same(5))
                                        .paint_at(ui, j_rect);
                                } else {
                                    let (r, g, b) = song.song_color;
                                    ui.painter().rect_filled(
                                        j_rect,
                                        CornerRadius::same(5),
                                        Color32::from_rgb(r, g, b).gamma_multiply(0.35),
                                    );
                                    ui.painter().text(
                                        j_rect.center(),
                                        Align2::CENTER_CENTER,
                                        "🎵",
                                        FontId::proportional(14.0),
                                        p.text,
                                    );
                                }

                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    let title_color = if is_ver {
                                        p.good
                                    } else if is_sel {
                                        p.accent
                                    } else {
                                        p.text
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&song.title)
                                                .size(12.5)
                                                .color(title_color)
                                                .strong(),
                                        )
                                        .truncate(),
                                    );
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!("#{}", song.music_id))
                                                .size(10.5)
                                                .color(if is_ver { p.good } else { p.weak })
                                                .strong(),
                                        );
                                        draw_song_certification_badge(ui, &p, song.music_id, false);
                                        ui.label(
                                            RichText::new(format!("👥 {}", song.member_count))
                                                .size(10.5)
                                                .color(p.weak),
                                        );
                                        if song.oke_ready {
                                            ui.label(
                                                RichText::new(format!(
                                                    "✓ 🎤 {}/{}",
                                                    song.ready_vocal_count,
                                                    song.permitted_chara_count
                                                ))
                                                .size(10.5)
                                                .color(p.good),
                                            );
                                        } else {
                                            ui.label(
                                                RichText::new(t!("⏳ Missing"))
                                                    .size(10.5)
                                                    .color(p.weak),
                                            );
                                        }
                                    });
                                });
                            });
                        });

                    if frame_resp
                        .response
                        .interact(Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        pick_song = Some(song.music_id);
                    }
                    ui.add_space(4.0);
                }
            });

        if let Some(mid) = pick_song {
            self.select_winning_live_song(mid);
        }
    }

    /// Compact top bar shown when the sidebar is collapsed or on narrow screens.
    fn live_studio_compact_bar(&mut self, ui: &mut egui::Ui, filtered: &[LiveSongEntry]) {
        let p = pal(ui);
        let mut pick_song = None;

        ui.horizontal_wrapped(|ui| {
            if !self.live_tab.sidebar_open {
                if ui
                    .button(RichText::new(format!("▶ {}", t!("Songs"))).size(12.0))
                    .on_hover_text(t!("Show the song list sidebar"))
                    .clicked()
                {
                    self.live_tab.sidebar_open = true;
                }
            }

            let curr_title = self
                .live_tab
                .selected_music_id
                .and_then(|mid| self.gamelive.catalog.song(mid))
                .map(|s| {
                    let prefix = certification_prefix(s.music_id);
                    format!(
                        "{prefix}#{} — {} (👥 {})",
                        s.music_id, s.title, s.member_count
                    )
                })
                .unwrap_or_else(|| t!("Select a concert song…").to_string());

            let curr_color = self
                .live_tab
                .selected_music_id
                .map(|mid| match live_song_status(mid) {
                    LiveSongStatus::Verified => p.good,
                    LiveSongStatus::Partial => p.warn,
                    LiveSongStatus::Unknown => p.text,
                })
                .unwrap_or(p.text);

            egui::ComboBox::from_id_salt("live_compact_song_combo")
                .selected_text(RichText::new(curr_title).size(12.5).color(curr_color))
                .width(280.0)
                .show_ui(ui, |ui| {
                    let mut sorted: Vec<&LiveSongEntry> = filtered.iter().collect();
                    sorted.sort_by_key(|s| {
                        if is_verified_live_song(s.music_id) {
                            0
                        } else {
                            1
                        }
                    });
                    for s in sorted {
                        let is_sel = self.live_tab.selected_music_id == Some(s.music_id);
                        let prefix = certification_prefix(s.music_id);
                        let label = format!(
                            "{prefix}#{} — {} (👥 {})",
                            s.music_id, s.title, s.member_count
                        );
                        let rich_text =
                            RichText::new(label).color(match live_song_status(s.music_id) {
                                LiveSongStatus::Verified => p.good,
                                LiveSongStatus::Partial => p.warn,
                                LiveSongStatus::Unknown if is_sel => p.accent,
                                LiveSongStatus::Unknown => p.text,
                            });
                        if ui.selectable_label(is_sel, rich_text).clicked() {
                            pick_song = Some(s.music_id);
                        }
                    }
                });

            ui.checkbox(&mut self.live_tab.only_downloaded, t!("Downloaded only"));
            ui.checkbox(&mut self.live_tab.only_has_vocals, t!("Has vocals"));
        });

        if let Some(mid) = pick_song {
            self.select_winning_live_song(mid);
        }
    }

    /// Main right area of Studio sub-tab: Song header + 2D Stage Formation Diagram + Slot Lineup Customizer.
    fn live_studio_main_panel(&mut self, ui: &mut egui::Ui) {
        let Some(music_id) = self.live_tab.selected_music_id else {
            card(ui, |ui| {
                empty_state(
                    ui,
                    "🎭",
                    "Winning Live Studio",
                    "Select a concert track from the song list to preview its stage formation and customize performers.",
                );
            });
            return;
        };

        let Some(song) = self.gamelive.catalog.song(music_id).cloned() else {
            return;
        };
        let stage_data = self
            .gamelive
            .catalog
            .stage(music_id)
            .cloned()
            .unwrap_or_else(|| {
                LiveStageData::fallback_for_song(music_id, song.member_count as i32)
            });

        let p = pal(ui);
        let mut do_randomize = false;
        let mut do_default_costumes = false;
        let mut do_reset = false;
        let mut do_export_wav = false;

        // 1. Song Header & Stage Controls Card
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let (j_rect, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
                if let Some(tex) = self.live_tab.textures.get_or_request_jacket(
                    &self.gameaudio.game_path,
                    song.music_id,
                    &self.gameaudio.manifest_entries,
                ) {
                    egui::Image::from_texture(tex)
                        .corner_radius(CornerRadius::same(8))
                        .paint_at(ui, j_rect);
                } else {
                    let (r, g, b) = song.song_color;
                    ui.painter().rect_filled(
                        j_rect,
                        CornerRadius::same(8),
                        Color32::from_rgb(r, g, b).gamma_multiply(0.4),
                    );
                    ui.painter().text(
                        j_rect.center(),
                        Align2::CENTER_CENTER,
                        "🎬",
                        FontId::proportional(20.0),
                        p.text,
                    );
                }

                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(semibold(&song.title, 18.0));
                        draw_song_certification_badge(ui, &p, song.music_id, false);
                        badge(ui, &format!("#{}", song.music_id), p.accent);
                        badge(
                            ui,
                            &tf!("👥 {} Performers", song.member_count),
                            p.accent_strong,
                        );
                        if let Some(env_id) = stage_data.stage_env_id {
                            badge(ui, &tf!("🏟 Stage {}", env_id), p.weak);
                        }
                        if let Some(cutt) = &stage_data.cutt_name {
                            badge(ui, &format!("🎥 {cutt}"), p.weak);
                        }
                    });

                    ui.add_space(3.0);
                    let default_dress_name = self
                        .gameaudio
                        .master
                        .dress_name(song.default_main_dress)
                        .to_string();
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(tf!(
                                "👗 Default Outfit: {} (#{})",
                                default_dress_name,
                                song.default_main_dress
                            ))
                            .size(12.0)
                            .color(p.weak),
                        );
                        ui.label(RichText::new("•").size(12.0).color(p.weak));
                        ui.label(
                            RichText::new(tf!(
                                "🎤 Vocals ready: {} / {}",
                                song.ready_vocal_count,
                                song.permitted_chara_count
                            ))
                            .size(12.0)
                            .color(if song.ready_vocal_count > 0 {
                                p.good
                            } else {
                                p.weak
                            }),
                        );
                        if !stage_data.uv_movies.is_empty()
                            || !stage_data.projector_textures.is_empty()
                        {
                            ui.label(RichText::new("•").size(12.0).color(p.weak));
                            ui.label(
                                RichText::new(tf!(
                                    "📺 {} Monitors · 🔦 {} Projectors",
                                    stage_data.uv_movies.len(),
                                    stage_data.projector_textures.len()
                                ))
                                .size(11.5)
                                .color(p.weak),
                            );
                        }
                    });
                });
            });

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);

            // Stage & Lineup Toolbar
            ui.horizontal_wrapped(|ui| {
                if self.live_tab.unity_mode {
                    // Unity Live owns rendering and audio; the bridge cluster replaces the
                    // built-in transport here.
                    self.unity_live_cluster(ui);
                } else {
                    let is_current_song = self
                        .gameaudio
                        .current_live_score
                        .as_ref()
                        .map(|s| s.music_id)
                        == Some(song.music_id);
                    let state = self.gameaudio.playback_state();
                    let is_playing = state == PlaybackState::Playing && is_current_song;
                    let is_loading = self.gameaudio.loading_live_id == Some(song.music_id);

                    if is_loading {
                        ui.spinner();
                        ui.label(
                            RichText::new(t!("Decoding live audio..."))
                                .size(12.5)
                                .color(p.accent),
                        );
                    } else {
                        let play_label = if is_playing {
                            t!("⏸ Pause Concert")
                        } else {
                            t!("▶ Play Concert")
                        };
                        let play_btn = egui::Button::new(
                            RichText::new(play_label)
                                .size(12.5)
                                .strong()
                                .color(p.on_accent),
                        )
                        .fill(p.accent);

                        if ui.add(play_btn).clicked() {
                            if is_playing {
                                self.gameaudio.pause();
                            } else if is_current_song {
                                self.gameaudio.play();
                            } else {
                                self.music.juke_queue.clear();
                                crate::gamelive::start_live_playback(
                                    &mut self.gameaudio,
                                    &self.live_tab.lineup,
                                    &song.title,
                                );
                            }
                        }

                        if is_current_song && state != PlaybackState::Stopped {
                            if ui
                                .button(RichText::new("⏹").size(12.5).color(p.text))
                                .on_hover_text(t!("Stop"))
                                .clicked()
                            {
                                self.gameaudio.stop();
                            }
                        }
                    }

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(6.0);
                    self.unity_live_cluster(ui);
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                if ui
                    .button(RichText::new(t!("🎲 Randomize Lineup")).size(12.5))
                    .on_hover_text(t!(
                        "Randomly assign permitted characters across all stage slots"
                    ))
                    .clicked()
                {
                    do_randomize = true;
                }
                if ui
                    .button(RichText::new(t!("👗 Default Costumes")).size(12.5))
                    .on_hover_text(t!(
                        "Reset all performers to the song's default concert outfit"
                    ))
                    .clicked()
                {
                    do_default_costumes = true;
                }
                if ui
                    .button(RichText::new(t!("🔄 Reset Lineup")).size(12.5))
                    .on_hover_text(t!(
                        "Restore default character formation and costumes for this song"
                    ))
                    .clicked()
                {
                    do_reset = true;
                }

                ui.add_space(8.0);
                ui.checkbox(&mut self.live_tab.lineup.show_stage, t!("🏟 Show Stage"))
                    .on_hover_text(t!(
                        "Toggle stage backdrop, monitors, spotlights, and formation arcs"
                    ));

                ui.checkbox(&mut self.live_tab.lineup.show_lyrics, t!("🎤 Lyrics"))
                    .on_hover_text(t!("Toggle synchronized karaoke lyrics display"));

                if self.gameaudio.enabled {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let is_exporting = self.gameaudio.is_exporting;
                        let export_btn = egui::Button::new(
                            RichText::new(if is_exporting {
                                t!("⏳ Exporting...")
                            } else {
                                t!("💾 Export Live WAV")
                            })
                            .size(12.0)
                            .color(if is_exporting {
                                p.weak
                            } else {
                                p.accent
                            }),
                        );
                        if ui
                            .add_enabled(!is_exporting, export_btn)
                            .on_hover_text(t!(
                                "Export full multi-track live mix to exports/audio/live/"
                            ))
                            .clicked()
                        {
                            do_export_wav = true;
                        }
                    });
                }
            });
        });

        if do_randomize {
            let cat = self.gameaudio.active_catalog().clone();
            self.live_tab.lineup.randomize(&cat);
            if self
                .gameaudio
                .current_live_score
                .as_ref()
                .map(|s| s.music_id)
                == Some(song.music_id)
            {
                crate::gamelive::sync_live_mixer(&self.gameaudio, &self.live_tab.lineup);
            }
        }
        if do_default_costumes {
            let cat = self.gameaudio.active_catalog().clone();
            self.live_tab.lineup.apply_default_costumes(&cat);
        }
        if do_reset {
            let cat = self.gameaudio.active_catalog().clone();
            self.live_tab.lineup.reset_to_default(&cat);
            if self
                .gameaudio
                .current_live_score
                .as_ref()
                .map(|s| s.music_id)
                == Some(song.music_id)
            {
                crate::gamelive::sync_live_mixer(&self.gameaudio, &self.live_tab.lineup);
            }
        }
        if do_export_wav {
            let performers = crate::gamelive::playback::build_performer_configs(
                &self.live_tab.lineup,
                &self.gameaudio.master,
            );
            self.gameaudio.export_live_song_wav(
                song.music_id,
                song.title.clone(),
                self.live_tab.lineup.sfx,
                performers,
                self.live_tab.lineup.mute_oke,
                self.live_tab.lineup.mute_vocals,
            );
        }

        ui.add_space(6.0);

        // 2. Scrollable content: 3D Stage Viewport (or 2D Stage Formation Diagram) + Karaoke Lyrics + Lineup & Costume Customizer
        egui::ScrollArea::vertical()
            .id_salt("live_studio_main_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.live_tab.unity_mode {
                    let unity_status = self.gamelive.unity.status().clone();
                    match unity_status {
                        UnityBridgeStatus::Idle => {
                            let exe = crate::settings::get("gamelive_unity_exe")
                                .and_then(|v| v.as_str().map(str::to_string))
                                .unwrap_or_default();
                            if exe.trim().is_empty() || !std::path::Path::new(exe.trim()).is_file()
                            {
                                self.live_unity_unconfigured_banner(ui);
                            }
                        }
                        UnityBridgeStatus::Starting => {
                            if self.gamelive.unity.is_reconnecting() {
                                self.live_unity_reconnecting_banner(ui);
                            } else {
                                self.live_unity_starting_banner(ui);
                            }
                        }
                        UnityBridgeStatus::Lost(reason) => {
                            self.live_unity_lost_banner(ui, &reason);
                        }
                        UnityBridgeStatus::Connected => {
                            if self.gamelive.unity.last_loaded.is_none() {
                                self.live_unity_preloading_banner(ui);
                            }
                        }
                    }
                    if crate::gamelive::devtools_enabled() {
                        if let Some(manifest) = self.gamelive.unity.last_manifest.clone() {
                            self.live_assets_panel(ui, &manifest);
                        }
                    } else {
                        self.live_tab.asset_preflight = None;
                    }
                }
                self.live_stage_formation_diagram(ui, &song, &stage_data);
                ui.add_space(8.0);
                if self.live_tab.lineup.show_lyrics {
                    self.live_lyrics_panel(ui, &song);
                    ui.add_space(8.0);
                }
                self.live_lineup_customizer_panel(ui, &song);
            });
    }
    /// Renders the interactive 2D Stage Formation Diagram (`ui.painter()`) showing performer positions
    /// from left to right (`center_out_to_stage_pos`), depth arc, spotlights, character avatars,
    /// theme color rings, costume badges, and vocal readiness indicators.
    fn live_stage_formation_diagram(
        &mut self,
        ui: &mut egui::Ui,
        song: &LiveSongEntry,
        stage_data: &LiveStageData,
    ) {
        let p = pal(ui);
        let dark = ui.visuals().dark_mode;
        let show_stage = self.live_tab.lineup.show_stage;

        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t!("🏟 2D STAGE FORMATION DIAGRAM"))
                        .size(11.5)
                        .color(p.accent)
                        .strong(),
                );

                ui.add_space(8.0);
                let folder_btn = ui.button(
                    RichText::new(t!("📂 Screenshots"))
                        .size(11.0)
                        .color(p.weak),
                );
                if folder_btn
                    .on_hover_text(t!("Open screenshot directory in Windows Explorer"))
                    .clicked()
                {
                    if let Err(e) = crate::gamelive::open_screenshot_dir(self.live_tab.screenshot_dir.as_deref()) {
                        self.toast(e, crate::ui_util::ToastKind::Warn);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(t!(
                            "Click any performer on stage to customize their character & outfit below"
                        ))
                        .size(11.5)
                        .color(p.weak),
                    );
                });
            });
            ui.add_space(4.0);

            let canvas_w = ui.available_width().max(320.0);
            let canvas_h = if self.live_tab.lineup.slots.len() > 9 {
                270.0
            } else {
                235.0
            };
            let (rect, _) = ui.allocate_exact_size(vec2(canvas_w, canvas_h), Sense::hover());
            let painter = ui.painter_at(rect);

            let (sr, sg, sb) = song.song_color;
            let song_tint = Color32::from_rgb(sr, sg, sb);

            // Stage floor background
            let bg_fill = if dark {
                Color32::from_rgb(18, 20, 30)
            } else {
                Color32::from_rgb(236, 240, 248)
            };
            painter.rect_filled(rect, CornerRadius::same(10), bg_fill);

            if show_stage {
                // Stage backdrop monitors & spotlights at the top
                let monitor_w = (canvas_w * 0.52).clamp(180.0, 420.0);
                let monitor_rect = Rect::from_center_size(
                    pos2(rect.center().x, rect.top() + 24.0),
                    vec2(monitor_w, 28.0),
                );
                painter.rect_filled(
                    monitor_rect,
                    CornerRadius::same(6),
                    song_tint.gamma_multiply(if dark { 0.25 } else { 0.18 }),
                );
                painter.rect_stroke(
                    monitor_rect,
                    CornerRadius::same(6),
                    Stroke::new(1.2, song_tint.gamma_multiply(0.65)),
                    StrokeKind::Inside,
                );
                let stage_title = match stage_data.stage_env_id {
                    Some(env_id) => tf!("STAGE #{}  •  {}", env_id, &song.title),
                    None => tf!("LIVE STAGE  •  {}", &song.title),
                };
                painter.text(
                    monitor_rect.center(),
                    Align2::CENTER_CENTER,
                    stage_title,
                    FontId::new(11.5, FontFamily::Name(theme::SEMIBOLD.into())),
                    if dark { Color32::WHITE } else { p.text },
                );

                // Stage formation arc lines (Back Row & Front Center Line)
                let arc_center = pos2(rect.center().x, rect.top() - canvas_h * 0.65);
                for (radius_mult, alpha) in [(1.12f32, 0.22f32), (1.35f32, 0.30f32)] {
                    let r_y = canvas_h * radius_mult;
                    let r_x = canvas_w * 0.56;
                    let pts: Vec<Pos2> = (0..=32)
                        .map(|i| {
                            let angle = std::f32::consts::PI * (0.22 + 0.56 * (i as f32 / 32.0));
                            pos2(
                                arc_center.x + angle.cos() * r_x,
                                arc_center.y + angle.sin() * r_y,
                            )
                        })
                        .filter(|pt| rect.shrink(6.0).contains(*pt))
                        .collect();
                    if pts.len() >= 2 {
                        painter.add(egui::Shape::line(
                            pts,
                            Stroke::new(1.2, p.accent.gamma_multiply(alpha)),
                        ));
                    }
                }

                // Audience edge label at bottom
                painter.text(
                    pos2(rect.center().x, rect.bottom() - 10.0),
                    Align2::CENTER_CENTER,
                    t!("▲  AUDIENCE / FRONT OF STAGE  ▲"),
                    FontId::proportional(10.5),
                    p.weak.gamma_multiply(0.75),
                );
            }

            painter.rect_stroke(
                rect,
                CornerRadius::same(10),
                Stroke::new(1.0, p.border),
                StrokeKind::Inside,
            );

            // Compute coordinates for each performer slot ordered left-to-right by stage_pos
            let total = self.live_tab.lineup.slots.len().max(1);
            let avatar_radius = if total <= 5 {
                28.0
            } else if total <= 9 {
                23.0
            } else {
                18.0
            };

            let usable_w = (canvas_w - avatar_radius * 3.2).max(160.0);
            let left_x = rect.center().x - usable_w * 0.5;

            let game_path = self.gameaudio.game_path.clone();
            let manifest = self.gameaudio.manifest_entries.clone();
            let root_path = self.root.clone();

            let is_current_song = self
                .gameaudio
                .current_live_score
                .as_ref()
                .map(|s| s.music_id)
                == Some(song.music_id);
            let state = self.gameaudio.playback_state();
            let is_playing = state == PlaybackState::Playing && is_current_song;
            let pos_ms = (self.gameaudio.position_secs() * 1000.0).max(0.0) as u32;
            let live_score = self.gameaudio.current_live_score.as_ref();
            let has_any_solo = self.live_tab.lineup.has_solo();

            let mut clicked_slot = None;

            for slot in &self.live_tab.lineup.slots {
                let stage_pos = slot.stage_pos.min(total.saturating_sub(1));
                let x_frac = if total <= 1 {
                    0.5
                } else {
                    stage_pos as f32 / (total - 1) as f32
                };
                let cx = left_x + x_frac * usable_w;

                // Center performer (slot_index == 0) stands closest to the front; outer wings curve back
                // For large formations (> 9), alternate front/back rows for clarity
                let dist_from_center = (x_frac - 0.5).abs() * 2.0; // 0.0 at center, 1.0 at edges
                let cy = if total > 9 {
                    let is_back_row = slot.slot_index >= (total + 1) / 2;
                    let base_y = if is_back_row {
                        rect.top() + 86.0
                    } else {
                        rect.top() + 158.0
                    };
                    base_y - dist_from_center * 14.0
                } else {
                    let front_y = rect.top() + 128.0;
                    front_y - dist_from_center.powf(1.35) * 38.0
                };

                let center = pos2(cx, cy);
                let node_rect = Rect::from_center_size(center, Vec2::splat(avatar_radius * 2.25));
                let resp = ui.interact(
                    node_rect,
                    ui.make_persistent_id(("stage_node", slot.slot_index)),
                    Sense::click(),
                );

                let is_selected = self.live_tab.selected_slot_index == slot.slot_index;
                let is_center = slot.slot_index == 0;
                let is_singing =
                    is_playing && is_slot_active_singing(live_score, slot, pos_ms, has_any_solo);

                let ring_color = self
                    .gameaudio
                    .master
                    .chara_body_info
                    .get(&slot.chara_id)
                    .and_then(|info| parse_hex_color(&info.color_main))
                    .unwrap_or(if is_center { p.accent } else { p.border });

                // Spotlight cone if Show Stage is enabled
                if show_stage && (is_center || is_selected || is_singing) {
                    let glow_col = if is_singing {
                        Color32::from_rgb(255, 215, 0).gamma_multiply(0.25)
                    } else {
                        ring_color.gamma_multiply(if is_selected { 0.18 } else { 0.10 })
                    };
                    painter.circle_filled(center, avatar_radius + 9.0, glow_col);
                }

                // Singing halo animation
                if is_singing {
                    let pulse = (pos_ms as f32 * 0.012).sin() * 2.0;
                    painter.circle_stroke(
                        center,
                        avatar_radius + 4.0 + pulse,
                        Stroke::new(2.6, Color32::from_rgb(255, 215, 0)),
                    );
                    let note_y = center.y - avatar_radius - 12.0 + pulse;
                    painter.text(
                        pos2(center.x, note_y),
                        Align2::CENTER_CENTER,
                        "♪",
                        FontId::new(13.5, FontFamily::Name(theme::SEMIBOLD.into())),
                        Color32::from_rgb(255, 215, 0),
                    );
                }

                // Avatar circle / rounded box
                let img_rect = Rect::from_center_size(center, Vec2::splat(avatar_radius * 2.0));
                if let Some(tex) = self.live_tab.textures.get_or_request_avatar(
                    &game_path,
                    slot.chara_id,
                    &manifest,
                    root_path.as_deref(),
                ) {
                    egui::Image::from_texture(tex)
                        .corner_radius(CornerRadius::same(avatar_radius as u8))
                        .paint_at(ui, img_rect);
                } else {
                    painter.circle_filled(center, avatar_radius, ring_color.gamma_multiply(0.28));
                    painter.text(
                        center,
                        Align2::CENTER_CENTER,
                        "👤",
                        FontId::proportional(avatar_radius * 0.8),
                        p.text,
                    );
                }

                // Selection & character color border ring
                let stroke_w = if is_selected {
                    3.0
                } else if is_singing {
                    2.8
                } else if is_center {
                    2.2
                } else {
                    1.5
                };
                let stroke_col = if is_singing {
                    Color32::from_rgb(255, 215, 0)
                } else if is_selected {
                    p.accent
                } else {
                    ring_color
                };
                painter.circle_stroke(center, avatar_radius, Stroke::new(stroke_w, stroke_col));

                // Top-left slot role badge ("★ C" for Center or "#2", "#3", ...)
                let badge_text = if is_center {
                    "★ C".to_string()
                } else {
                    format!("#{}", slot.slot_index + 1)
                };
                let badge_pos = center + vec2(-avatar_radius * 0.72, -avatar_radius * 0.78);
                let badge_rect = Rect::from_center_size(badge_pos, vec2(26.0, 15.0));
                painter.rect_filled(
                    badge_rect,
                    CornerRadius::same(4),
                    if is_singing {
                        Color32::from_rgb(255, 215, 0)
                    } else if is_center {
                        p.accent
                    } else {
                        p.raised
                    },
                );
                painter.text(
                    badge_rect.center(),
                    Align2::CENTER_CENTER,
                    badge_text,
                    FontId::new(9.5, FontFamily::Name(theme::SEMIBOLD.into())),
                    if is_singing {
                        Color32::BLACK
                    } else if is_center {
                        p.on_accent
                    } else {
                        p.text
                    },
                );

                // Top-right vocal ready badge (bright gold if currently singing)
                let mic_pos = center + vec2(avatar_radius * 0.75, -avatar_radius * 0.75);
                let mic_bg = if is_singing {
                    Color32::from_rgb(255, 215, 0)
                } else if slot.voice_ready {
                    p.good
                } else {
                    p.surface.gamma_multiply(0.9)
                };
                painter.circle_filled(mic_pos, 8.5, mic_bg);
                painter.text(
                    mic_pos,
                    Align2::CENTER_CENTER,
                    if slot.voice_ready { "🎤" } else { "⏳" },
                    FontId::proportional(9.0),
                    if is_singing {
                        Color32::BLACK
                    } else {
                        Color32::WHITE
                    },
                );

                // Performer name + costume label underneath
                let chara_name = self
                    .gameaudio
                    .master
                    .chara_name(slot.chara_id)
                    .unwrap_or("Unknown");
                let short_name: String = if chara_name.chars().count() > 12 {
                    let s: String = chara_name.chars().take(11).collect();
                    format!("{s}…")
                } else {
                    chara_name.to_string()
                };
                let name_color = if is_singing {
                    Color32::from_rgb(255, 215, 0)
                } else if is_selected {
                    p.accent
                } else {
                    p.text
                };
                painter.text(
                    pos2(center.x, center.y + avatar_radius + 10.0),
                    Align2::CENTER_CENTER,
                    &short_name,
                    FontId::new(11.0, FontFamily::Name(theme::SEMIBOLD.into())),
                    name_color,
                );

                let dress_name = self.gameaudio.master.dress_name(slot.costume_id);
                let short_dress: String = if dress_name.chars().count() > 14 {
                    let s: String = dress_name.chars().take(13).collect();
                    format!("{s}…")
                } else {
                    dress_name.to_string()
                };
                painter.text(
                    pos2(center.x, center.y + avatar_radius + 23.0),
                    Align2::CENTER_CENTER,
                    format!("👗 {short_dress}"),
                    FontId::proportional(9.5),
                    p.weak,
                );

                let mode_desc = match slot.mode {
                    SingingMode::Auto => t!("Auto Part"),
                    SingingMode::ForceMain => t!("Force Main"),
                    SingingMode::ForceExtra => t!("Force Extra"),
                    SingingMode::ForceMerge => t!("Merge Vocals"),
                    SingingMode::Mute => t!("Muted"),
                };
                let solo_desc = if slot.solo {
                    format!(" · {}", t!("SOLO"))
                } else {
                    String::new()
                };

                if resp
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(tf!(
                        "{} — {}\n👗 {} (#{})\n🎤 Vocal: {} ({}{})\n🔊 Volume: {}%",
                        slot.role_label(),
                        chara_name,
                        dress_name,
                        slot.costume_id,
                        if slot.voice_ready {
                            t!("✓ Ready")
                        } else {
                            t!("⏳ Missing")
                        },
                        mode_desc,
                        solo_desc,
                        (slot.volume * 100.0).round() as u32
                    ))
                    .clicked()
                {
                    clicked_slot = Some(slot.slot_index);
                }
            }

            if let Some(idx) = clicked_slot {
                self.live_tab.selected_slot_index = idx;
            }
        });
    }

    /// Renders the synchronized karaoke lyrics panel tracking playback time.
    fn live_lyrics_panel(&mut self, ui: &mut egui::Ui, song: &LiveSongEntry) {
        let p = pal(ui);
        let is_current_song = self
            .gameaudio
            .current_live_score
            .as_ref()
            .map(|s| s.music_id)
            == Some(song.music_id);
        let pos_ms = (self.gameaudio.position_secs() * 1000.0).max(0.0) as u32;

        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t!("🎤 SYNCHRONIZED KARAOKE LYRICS"))
                        .size(11.5)
                        .color(p.accent)
                        .strong(),
                );
                if let Some(score) = self.gameaudio.current_live_score.as_ref() {
                    if is_current_song {
                        if let Some(trig) = score.part_at(pos_ms) {
                            let active_count = trig.members.iter().filter(|m| m.track > 0).count();
                            ui.label(
                                RichText::new(tf!("Active voices: {}", active_count))
                                    .size(11.0)
                                    .color(p.good),
                            );
                        }
                    }
                }
                let music_id = song.music_id;
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let exporting = self.live_tab.subtitles.is_exporting();
                    ui.add_enabled_ui(!exporting, |ui| {
                        if ui
                            .button(t!("📝 Export Sub (.srt)"))
                            .on_hover_text(t!(
                                "Export this song's lyrics as an .srt subtitle file"
                            ))
                            .clicked()
                        {
                            self.live_tab
                                .subtitles
                                .request_export(&self.gameaudio, music_id, None);
                        }
                    });
                    if exporting {
                        ui.spinner();
                    }
                    if ui
                        .button(t!("📁"))
                        .on_hover_text(t!("Open the exported subtitles folder"))
                        .clicked()
                    {
                        self.live_tab.subtitles.open_folder();
                    }
                    ui.checkbox(&mut self.live_tab.lineup.show_lyrics, t!("Show lyrics"));
                });
            });

            ui.add_space(4.0);

            if !is_current_song {
                ui.label(
                    RichText::new(t!(
                        "Play this Winning Live performance to see synchronized lyrics."
                    ))
                    .size(12.5)
                    .color(p.weak),
                );
                return;
            }

            let Some(score) = self.gameaudio.current_live_score.as_ref() else {
                ui.label(
                    RichText::new(t!(
                        "Play this Winning Live performance to see synchronized lyrics."
                    ))
                    .size(12.5)
                    .color(p.weak),
                );
                return;
            };

            match &score.lyrics_status {
                LyricsLoadState::Failed(reason) => {
                    ui.label(
                        RichText::new(tf!("⚠ {}: {}", t!("Could not read lyrics data"), reason))
                            .size(12.5)
                            .color(p.warn),
                    );
                }
                LyricsLoadState::NoScoreAsset => {
                    ui.label(
                        RichText::new(t!("This song has no lyrics data in the game files."))
                            .size(12.5)
                            .color(p.weak),
                    );
                }
                LyricsLoadState::NotDownloaded => {
                    ui.label(
                        RichText::new(t!("Lyrics data is not downloaded in game yet."))
                            .size(12.5)
                            .color(p.weak),
                    );
                }
                LyricsLoadState::NotLoaded | LyricsLoadState::Loaded { lyric_lines: 0 } => {
                    ui.label(
                        RichText::new(t!("This song has no lyrics (instrumental)."))
                            .size(12.5)
                            .color(p.weak),
                    );
                }
                LyricsLoadState::Loaded { .. } => {
                    let active_idx = score.lyrics_index_at(pos_ms);

                    if let Some(idx) = active_idx {
                        ui.label(
                            RichText::new(tf!("Line {}/{}", idx + 1, score.lyrics.len()))
                                .size(11.0)
                                .color(p.weak),
                        );
                        ui.add_space(2.0);
                    }

                    let anchor_now = (score.music_id, active_idx);
                    let scroll_now = self.live_tab.lineup.lyrics_anchor != Some(anchor_now);
                    let scroll_line = match self.live_tab.lineup.lyrics_anchor {
                        None => active_idx,
                        Some((mid, _)) if mid != score.music_id => None,
                        Some(_) => active_idx,
                    };
                    self.live_tab.lineup.lyrics_anchor = Some(anchor_now);

                    egui::ScrollArea::vertical()
                        .id_salt("live_studio_lyrics_list")
                        .max_height(160.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            for (idx, trig) in score.lyrics.iter().enumerate() {
                                let is_active = Some(idx) == active_idx;
                                let near_active = active_idx.is_some_and(|a| idx.abs_diff(a) <= 2);
                                let text = if is_active {
                                    RichText::new(&trig.text)
                                        .size(15.0)
                                        .color(p.accent)
                                        .strong()
                                } else if near_active {
                                    RichText::new(&trig.text).size(12.5).color(p.text)
                                } else {
                                    RichText::new(&trig.text).size(12.0).color(p.weak)
                                };
                                let resp = ui.label(text);
                                if scroll_now {
                                    if scroll_line == Some(idx) {
                                        resp.scroll_to_me(Some(Align::Center));
                                    } else if scroll_line.is_none() && idx == 0 {
                                        resp.scroll_to_me(Some(Align::Min));
                                    }
                                }
                            }
                        });
                }
            }
        });
    }

    /// Renders a rich hover preview tooltip for an outfit / costume.
    fn render_costume_preview_popup(
        ui: &mut egui::Ui,
        p: &crate::theme::Palette,
        dress_name: &str,
        dress_id: i32,
        tag: &str,
        is_song_default: bool,
        ready_3d: Option<bool>,
        icon: Option<&egui::TextureHandle>,
        is_loading: bool,
    ) {
        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
        let popup_size = vec2(144.0, 144.0);

        // 1. Outfit Preview Image or Placeholder
        if let Some(tex) = icon {
            ui.add(
                egui::Image::from_texture(tex)
                    .fit_to_exact_size(popup_size)
                    .corner_radius(CornerRadius::same(8)),
            );
        } else {
            let (rect, _) = ui.allocate_exact_size(popup_size, Sense::hover());
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), p.surface);
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(8),
                Stroke::new(1.0, p.border),
                egui::StrokeKind::Inside,
            );
            ui.painter().text(
                pos2(rect.center().x, rect.center().y - 12.0),
                Align2::CENTER_CENTER,
                "👗",
                FontId::proportional(32.0),
                if is_loading { p.accent } else { p.weak },
            );
            let status_lbl = if is_loading {
                t!("Loading costume preview...")
            } else {
                t!("No preview image available")
            };
            ui.painter().text(
                pos2(rect.center().x, rect.center().y + 18.0),
                Align2::CENTER_CENTER,
                status_lbl,
                FontId::proportional(10.5),
                p.weak,
            );
        }

        ui.add_space(2.0);

        // 2. Dress Name & ID
        ui.label(RichText::new(dress_name).size(12.5).color(p.text).strong());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("#{dress_id}"))
                    .size(11.0)
                    .color(p.weak),
            );
            ui.label(RichText::new(tag).size(10.5).color(if is_song_default {
                p.accent
            } else {
                p.weak
            }));
        });

        // 3. 3D Model Readiness Status
        match ready_3d {
            Some(true) => {
                ui.label(
                    RichText::new(t!("✅ 3D Model: Ready"))
                        .size(10.5)
                        .color(p.good)
                        .strong(),
                );
            }
            Some(false) => {
                ui.label(
                    RichText::new(t!("⏳ 3D Model: Missing (fallback)"))
                        .size(10.5)
                        .color(p.weak),
                );
            }
            None => {
                ui.label(
                    RichText::new(t!("⏳ 3D Model: Checking..."))
                        .size(10.5)
                        .color(p.weak),
                );
            }
        }
    }

    /// Renders the per-slot Lineup & Costume customizer panel below the 2D stage diagram.
    fn live_lineup_customizer_panel(&mut self, ui: &mut egui::Ui, song: &LiveSongEntry) {
        let p = pal(ui);
        let candidates = crate::gamelive::lineup::stage_chara_candidates(
            self.gameaudio.active_catalog(),
            song.music_id,
        );

        let mut select_slot = None;
        let mut change_chara: Option<(usize, i32)> = None;
        let mut change_costume: Option<(usize, i32)> = None;
        let mut change_head: Option<(usize, i32)> = None;
        let mut change_mode: Option<(usize, SingingMode)> = None;
        let mut toggle_solo: Option<usize> = None;
        let mut change_vol: Option<(usize, f32)> = None;
        let mut preset_action = false;
        let mut costumes_loading = false;

        let game_path = self.gameaudio.game_path.clone();
        let manifest = self.gameaudio.manifest_entries.clone();
        let root_path = self.root.clone();

        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(t!("👥 PERFORMER LINEUP & COSTUME CUSTOMIZER"))
                        .size(11.5)
                        .color(p.accent)
                        .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(tf!(
                            "{} permitted characters for this song",
                            candidates.len()
                        ))
                        .size(11.5)
                        .color(p.weak),
                    );
                });
            });
            ui.add_space(6.0);

            // Vocal Mode & Lineup Preset Bar
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(t!("Vocal mode:"))
                        .size(12.0)
                        .color(p.text)
                        .strong(),
                );
                if ui
                    .button(RichText::new(t!("🎤 Solo Center")).size(12.0))
                    .on_hover_text(t!(
                        "Set Center as exclusive main singer; mute all other slots"
                    ))
                    .clicked()
                {
                    self.live_tab.lineup.set_single_main(0);
                    preset_action = true;
                }
                if ui
                    .button(RichText::new(t!("👥 Full Cast (Auto Part)")).size(12.0))
                    .on_hover_text(t!("Perform original stage score triggers across all slots"))
                    .clicked()
                {
                    self.live_tab.lineup.set_all_auto();
                    preset_action = true;
                }
                if ui
                    .button(RichText::new(t!("🔇 Mute Vocals")).size(12.0))
                    .on_hover_text(t!(
                        "Mute all vocal channels to listen to the karaoke instrumental"
                    ))
                    .clicked()
                {
                    self.live_tab.lineup.set_all_mute();
                    preset_action = true;
                }
            });
            ui.add_space(6.0);

            for slot in &self.live_tab.lineup.slots {
                let slot_idx = slot.slot_index;
                let is_center = slot_idx == 0;
                let is_selected = self.live_tab.selected_slot_index == slot_idx;

                let chara_name = self
                    .gameaudio
                    .master
                    .chara_name(slot.chara_id)
                    .map(String::from)
                    .unwrap_or_else(|| tf!("Chara #{}", slot.chara_id));
                let costumes = self
                    .gameaudio
                    .master
                    .costumes_for_chara(slot.chara_id, song.default_main_dress);
                let curr_dress_name = self
                    .gameaudio
                    .master
                    .dress_name(slot.costume_id)
                    .to_string();

                // Manifest-enriched costume info (body/head 3D readiness + head variants),
                // built on a background worker thread and cached per character.
                let active_cat = self.gameaudio.active_catalog();
                let costume_info = self.gamelive.costumes.get_or_request(
                    slot.chara_id,
                    song.default_main_dress,
                    &active_cat.master,
                    &active_cat.manifest_entries,
                    &active_cat.game_path,
                );
                if costume_info.is_none() {
                    costumes_loading = true;
                }
                let costume_rows: Vec<(crate::gameaudio::master::DressData, Option<bool>)> =
                    match &costume_info {
                        Some(info) => info
                            .costumes
                            .iter()
                            .map(|o| (o.dress.clone(), Some(o.body_ready && o.head_ready)))
                            .collect(),
                        None => costumes.iter().map(|d| (d.clone(), None)).collect(),
                    };
                let mut dress_previews: Vec<(Option<egui::TextureHandle>, bool)> =
                    Vec::with_capacity(costume_rows.len());
                for (d, _) in &costume_rows {
                    let slot_state = self
                        .live_tab
                        .textures
                        .get_or_request_dress_slot(&game_path, d.id, &manifest);
                    let loading =
                        matches!(slot_state, crate::gameaudio::texture::DressSlot::Loading);
                    if loading {
                        costumes_loading = true;
                    }
                    dress_previews.push((slot_state.ready().cloned(), loading));
                }

                let (cur_dress_tex, cur_dress_loading) = {
                    let slot_state = self.live_tab.textures.get_or_request_dress_slot(
                        &game_path,
                        slot.costume_id,
                        &manifest,
                    );
                    let loading =
                        matches!(slot_state, crate::gameaudio::texture::DressSlot::Loading);
                    if loading {
                        costumes_loading = true;
                    }
                    (slot_state.ready().cloned(), loading)
                };

                let paired_head_sub = self
                    .gameaudio
                    .master
                    .dress_for_id(slot.costume_id)
                    .map(|d| d.head_sub_id)
                    .unwrap_or(slot.head_costume_id);

                let cur_tag = if slot.costume_id == song.default_main_dress {
                    t!("★ Song Default")
                } else {
                    let is_sig = costume_rows
                        .iter()
                        .find(|(d, _)| d.id == slot.costume_id)
                        .map(|(d, _)| d.chara_id > 0)
                        .unwrap_or(false);
                    if is_sig {
                        t!("Signature")
                    } else {
                        t!("Common")
                    }
                };
                let cur_ready_3d = costume_rows
                    .iter()
                    .find(|(d, _)| d.id == slot.costume_id)
                    .and_then(|(_, r)| *r);

                let fill = if is_selected {
                    p.accent.gamma_multiply(0.12)
                } else if is_center {
                    p.accent.gamma_multiply(0.06)
                } else {
                    p.input.gamma_multiply(0.22)
                };
                let stroke = Stroke::new(
                    if is_selected { 1.6 } else { 1.0 },
                    if is_selected || is_center {
                        p.accent
                    } else {
                        p.border
                    },
                );

                egui::Frame::new()
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            // 1. Slot position pill
                            let role_str = if is_center {
                                t!("★ Center (Pos #1)").to_string()
                            } else {
                                tf!("Pos #{} (Stage L→R #{})", slot_idx + 1, slot.stage_pos + 1)
                            };
                            if ui
                                .selectable_label(
                                    is_selected,
                                    RichText::new(role_str)
                                        .size(12.0)
                                        .color(if is_center || is_selected {
                                            p.accent
                                        } else {
                                            p.text
                                        })
                                        .strong(),
                                )
                                .clicked()
                            {
                                select_slot = Some(slot_idx);
                            }

                            // 2. Performer Avatar
                            let (ava_rect, _) =
                                ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                            if let Some(tex) = self.live_tab.textures.get_or_request_avatar(
                                &game_path,
                                slot.chara_id,
                                &manifest,
                                root_path.as_deref(),
                            ) {
                                egui::Image::from_texture(tex)
                                    .corner_radius(CornerRadius::same(6))
                                    .paint_at(ui, ava_rect);
                            } else {
                                ui.painter().rect_filled(
                                    ava_rect,
                                    CornerRadius::same(6),
                                    p.surface,
                                );
                                ui.painter().text(
                                    ava_rect.center(),
                                    Align2::CENTER_CENTER,
                                    "👤",
                                    FontId::proportional(13.0),
                                    p.weak,
                                );
                            }

                            // 3. Character Selector (restricted to song's permitted candidates)
                            ui.label(RichText::new(t!("Uma:")).size(11.5).color(p.weak));
                            egui::ComboBox::from_id_salt(format!("live_slot_chara_{slot_idx}"))
                                .selected_text(
                                    RichText::new(format!("{} (#{})", &chara_name, slot.chara_id))
                                        .size(12.0),
                                )
                                .width(185.0)
                                .show_ui(ui, |ui| {
                                    for cand in &candidates {
                                        let cname = self
                                            .gameaudio
                                            .master
                                            .chara_name(cand.chara_id)
                                            .map(String::from)
                                            .unwrap_or_else(|| tf!("Chara #{}", cand.chara_id));
                                        let is_cur = cand.chara_id == slot.chara_id;
                                        ui.horizontal(|ui| {
                                            if ui
                                                .selectable_label(
                                                    is_cur,
                                                    format!("{cname} (#{})", cand.chara_id),
                                                )
                                                .clicked()
                                            {
                                                change_chara = Some((slot_idx, cand.chara_id));
                                            }
                                            if cand.voice_ready {
                                                ui.label(
                                                    RichText::new(t!("🎤 Ready"))
                                                        .size(10.5)
                                                        .color(p.good),
                                                );
                                            } else {
                                                ui.label(
                                                    RichText::new(t!("⏳ Missing"))
                                                        .size(10.5)
                                                        .color(p.weak),
                                                );
                                            }
                                        });
                                    }
                                });

                            // 4. Vocal Readiness Status Badge
                            if slot.voice_ready {
                                ui.label(
                                    RichText::new(t!("🎤 Vocal Ready"))
                                        .size(11.0)
                                        .color(p.good),
                                );
                            } else {
                                ui.label(
                                    RichText::new(t!("⏳ No Vocal File"))
                                        .size(11.0)
                                        .color(p.weak),
                                )
                                .on_hover_text(t!(
                                    "Vocal track AWB for this character is not downloaded on disk yet"
                                ));
                            }

                            ui.add_space(4.0);

                            // 5. Costume / Outfit Selector (`dress_data` + manifest 3D readiness)
                            ui.label(RichText::new(t!("👗 Outfit:")).size(11.5).color(p.weak));

                            // Selected outfit thumbnail preview
                            let (thumb_rect, thumb_resp) =
                                ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
                            if let Some(ref tex) = cur_dress_tex {
                                egui::Image::from_texture(tex)
                                    .corner_radius(CornerRadius::same(4))
                                    .paint_at(ui, thumb_rect);
                            } else {
                                ui.painter().rect_filled(
                                    thumb_rect,
                                    CornerRadius::same(4),
                                    p.surface,
                                );
                                ui.painter().rect_stroke(
                                    thumb_rect,
                                    CornerRadius::same(4),
                                    Stroke::new(1.0, p.border),
                                    egui::StrokeKind::Inside,
                                );
                                ui.painter().text(
                                    thumb_rect.center(),
                                    Align2::CENTER_CENTER,
                                    "👗",
                                    FontId::proportional(12.0),
                                    if cur_dress_loading { p.accent } else { p.weak },
                                );
                            }
                            let thumb_resp = thumb_resp.on_hover_ui(|ui| {
                                Self::render_costume_preview_popup(
                                    ui,
                                    &p,
                                    &curr_dress_name,
                                    slot.costume_id,
                                    cur_tag,
                                    slot.costume_id == song.default_main_dress,
                                    cur_ready_3d,
                                    cur_dress_tex.as_ref(),
                                    cur_dress_loading,
                                );
                            });
                            if thumb_resp.clicked() {
                                select_slot = Some(slot_idx);
                            }

                            egui::ComboBox::from_id_salt(format!("live_slot_dress_{slot_idx}"))
                                .selected_text(
                                    RichText::new(format!(
                                        "{} (#{})",
                                        &curr_dress_name, slot.costume_id
                                    ))
                                    .size(12.0),
                                )
                                .width(210.0)
                                .show_ui(ui, |ui| {
                                    for ((dress, ready_3d), (icon, is_loading)) in
                                        costume_rows.iter().zip(dress_previews.iter())
                                    {
                                        let is_cur = dress.id == slot.costume_id;
                                        let tag = if dress.id == song.default_main_dress {
                                            t!("★ Song Default")
                                        } else if dress.chara_id > 0 {
                                            t!("Signature")
                                        } else {
                                            t!("Common")
                                        };
                                        let row_resp = ui.horizontal(|ui| {
                                            if let Some(tex) = icon {
                                                ui.add(
                                                    egui::Image::from_texture(tex)
                                                        .fit_to_exact_size(vec2(20.0, 20.0))
                                                        .corner_radius(CornerRadius::same(3)),
                                                );
                                            }
                                            if ui
                                                .selectable_label(
                                                    is_cur,
                                                    format!("{} (#{})", dress.dress_name, dress.id),
                                                )
                                                .clicked()
                                            {
                                                change_costume = Some((slot_idx, dress.id));
                                            }
                                            ui.label(
                                                RichText::new(tag).size(10.0).color(
                                                    if dress.id == song.default_main_dress {
                                                        p.accent
                                                    } else {
                                                        p.weak
                                                    },
                                                ),
                                            );
                                            match ready_3d {
                                                Some(true) => {
                                                    ui.label(
                                                        RichText::new(t!("✅ 3D Ready"))
                                                            .size(10.0)
                                                            .color(p.good),
                                                    );
                                                }
                                                Some(false) => {
                                                    ui.label(
                                                        RichText::new(t!("⏳ 3D Not Downloaded"))
                                                            .size(10.0)
                                                            .color(p.weak),
                                                    )
                                                    .on_hover_text(t!(
                                                        "Body or head 3D bundle for this outfit is not downloaded yet; the stage falls back to a default body"
                                                    ));
                                                }
                                                None => {}
                                            }
                                        });
                                        row_resp.response.on_hover_ui(|ui| {
                                            Self::render_costume_preview_popup(
                                                ui,
                                                &p,
                                                &dress.dress_name,
                                                dress.id,
                                                tag,
                                                dress.id == song.default_main_dress,
                                                *ready_3d,
                                                icon.as_ref(),
                                                *is_loading,
                                            );
                                        });
                                    }
                                });

                            // 5b. Head / Hairstyle variant picker
                            ui.label(RichText::new(t!("💇 Head:")).size(11.5).color(p.weak));
                            let paired_head_sub = self
                                .gameaudio
                                .master
                                .dress_for_id(slot.costume_id)
                                .map(|d| d.head_sub_id)
                                .unwrap_or(slot.head_costume_id);
                            let head_choices: Vec<crate::gamelive::HeadVariant> = match
                                &costume_info
                            {
                                Some(info) if !info.heads.is_empty() => info.heads.clone(),
                                _ => vec![crate::gamelive::HeadVariant {
                                    sub_id: slot.head_costume_id,
                                    on_disk: false,
                                }],
                            };
                            egui::ComboBox::from_id_salt(format!("live_slot_head_{slot_idx}"))
                                .selected_text(
                                    RichText::new(format!("✂ #{:02}", slot.head_costume_id))
                                        .size(12.0),
                                )
                                .width(110.0)
                                .show_ui(ui, |ui| {
                                    for h in &head_choices {
                                        let is_cur = h.sub_id == slot.head_costume_id;
                                        ui.horizontal(|ui| {
                                            if ui
                                                .selectable_label(is_cur, format!("#{:02}", h.sub_id))
                                                .clicked()
                                            {
                                                change_head = Some((slot_idx, h.sub_id));
                                            }
                                            if h.sub_id == paired_head_sub {
                                                ui.label(
                                                    RichText::new(t!("★ Outfit Pair"))
                                                        .size(10.0)
                                                        .color(p.accent),
                                                );
                                            }
                                            if !h.on_disk {
                                                ui.label(
                                                    RichText::new(t!("⏳ Missing"))
                                                        .size(10.0)
                                                        .color(p.weak),
                                                );
                                            }
                                        });
                                    }
                                })
                                .response
                                .on_hover_text(t!(
                                    "Hairstyle / head variant for this performer (pairs automatically with the selected outfit)"
                                ));

                            // 6. Singing Mode, Solo & Volume controls
                            ui.add_space(6.0);
                            ui.label(RichText::new(t!("Mode:")).size(11.5).color(p.weak));
                            let mode_opts = [
                                (SingingMode::Auto, t!("Auto (Score)")),
                                (SingingMode::ForceMain, t!("Main")),
                                (SingingMode::ForceExtra, t!("Extra")),
                                (SingingMode::ForceMerge, t!("Merge")),
                                (SingingMode::Mute, t!("Mute")),
                            ];
                            let curr_mode_label = match slot.mode {
                                SingingMode::Auto => t!("Auto (Score)"),
                                SingingMode::ForceMain => t!("Main"),
                                SingingMode::ForceExtra => t!("Extra"),
                                SingingMode::ForceMerge => t!("Merge"),
                                SingingMode::Mute => t!("Mute"),
                            };

                            let mut mode_val = slot.mode;
                            egui::ComboBox::from_id_salt(format!("live_slot_mode_{slot_idx}"))
                                .selected_text(RichText::new(curr_mode_label).size(11.5))
                                .width(105.0)
                                .show_ui(ui, |ui| {
                                    for (m, lbl) in mode_opts {
                                        if ui.selectable_label(mode_val == m, lbl).clicked() {
                                            mode_val = m;
                                        }
                                    }
                                });
                            if mode_val != slot.mode {
                                change_mode = Some((slot_idx, mode_val));
                            }

                            // Solo toggle
                            let solo_btn = if slot.solo {
                                egui::Button::new(
                                    RichText::new(t!("★ Solo"))
                                        .size(11.5)
                                        .color(p.on_accent)
                                        .strong(),
                                )
                                .fill(p.accent)
                            } else {
                                egui::Button::new(RichText::new(t!("Solo")).size(11.5).color(p.text))
                            };
                            if ui
                                .add(solo_btn)
                                .on_hover_text(t!("Solo singer toggle (mutes other performers)"))
                                .clicked()
                            {
                                toggle_solo = Some(slot_idx);
                            }

                            // Slot Volume Slider
                            ui.label(RichText::new(t!("Vol:")).size(11.0).color(p.weak));
                            let mut s_vol_pct = (slot.volume * 100.0).round() as u32;
                            let s_slider = egui::Slider::new(&mut s_vol_pct, 0..=100)
                                .suffix("%")
                                .show_value(false);
                            let s_resp = ui.add_sized(vec2(55.0, 16.0), s_slider);
                            if s_resp.dragged() || s_resp.changed() {
                                change_vol = Some((slot_idx, (s_vol_pct as f32 / 100.0).clamp(0.0, 1.0)));
                            }
                            s_resp.on_hover_text(tf!("Performer volume: {}%", s_vol_pct));

                            let is_current_song = self
                                .gameaudio
                                .current_live_score
                                .as_ref()
                                .map(|s| s.music_id)
                                == Some(song.music_id);
                            let is_playing = self.gameaudio.playback_state() == PlaybackState::Playing && is_current_song;
                            let pos_ms = (self.gameaudio.position_secs() * 1000.0).max(0.0) as u32;
                            let live_score = self.gameaudio.current_live_score.as_ref();
                            let has_any_solo = self.live_tab.lineup.has_solo();
                            let is_singing = is_playing && is_slot_active_singing(live_score, slot, pos_ms, has_any_solo);

                            if is_singing {
                                ui.label(
                                    RichText::new(t!("🎤 SINGING"))
                                        .size(10.5)
                                        .color(Color32::from_rgb(255, 215, 0))
                                        .strong(),
                                );
                            }
                        });

                        // Selected Slot Detail Inspector: Keeps the selected outfit preview visible after the dropdown closes.
                        if is_selected {
                            ui.add_space(5.0);
                            ui.separator();
                            ui.add_space(5.0);

                            ui.horizontal(|ui| {
                                let preview_size = vec2(132.0, 132.0);
                                if let Some(ref tex) = cur_dress_tex {
                                    let img = egui::Image::from_texture(tex)
                                        .fit_to_exact_size(preview_size)
                                        .corner_radius(CornerRadius::same(8));
                                    let img_resp = ui.add(img);
                                    img_resp.on_hover_ui(|ui| {
                                        Self::render_costume_preview_popup(
                                            ui,
                                            &p,
                                            &curr_dress_name,
                                            slot.costume_id,
                                            cur_tag,
                                            slot.costume_id == song.default_main_dress,
                                            cur_ready_3d,
                                            Some(tex),
                                            false,
                                        );
                                    });
                                } else {
                                    let (rect, resp) =
                                        ui.allocate_exact_size(preview_size, Sense::hover());
                                    ui.painter().rect_filled(
                                        rect,
                                        CornerRadius::same(8),
                                        p.surface,
                                    );
                                    ui.painter().rect_stroke(
                                        rect,
                                        CornerRadius::same(8),
                                        Stroke::new(1.0, p.border),
                                        egui::StrokeKind::Inside,
                                    );
                                    ui.painter().text(
                                        pos2(rect.center().x, rect.center().y - 12.0),
                                        Align2::CENTER_CENTER,
                                        "👗",
                                        FontId::proportional(32.0),
                                        if cur_dress_loading { p.accent } else { p.weak },
                                    );
                                    let placeholder_msg = if cur_dress_loading {
                                        t!("Loading costume preview...")
                                    } else {
                                        t!("No preview image available")
                                    };
                                    ui.painter().text(
                                        pos2(rect.center().x, rect.center().y + 16.0),
                                        Align2::CENTER_CENTER,
                                        placeholder_msg,
                                        FontId::proportional(10.5),
                                        p.weak,
                                    );
                                    resp.on_hover_ui(|ui| {
                                        Self::render_costume_preview_popup(
                                            ui,
                                            &p,
                                            &curr_dress_name,
                                            slot.costume_id,
                                            cur_tag,
                                            slot.costume_id == song.default_main_dress,
                                            cur_ready_3d,
                                            None,
                                            cur_dress_loading,
                                        );
                                    });
                                }

                                ui.add_space(10.0);

                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(t!("Selected Outfit Preview"))
                                                .size(11.5)
                                                .color(p.accent)
                                                .strong(),
                                        );
                                        ui.label(
                                            RichText::new(format!("({})", cur_tag))
                                                .size(11.0)
                                                .color(if slot.costume_id == song.default_main_dress {
                                                    p.accent
                                                } else {
                                                    p.weak
                                                }),
                                        );
                                    });

                                    ui.add_space(2.0);

                                    ui.label(
                                        RichText::new(format!("👗 {}", &curr_dress_name))
                                            .size(13.0)
                                            .color(p.text)
                                            .strong(),
                                    );
                                    ui.label(
                                        RichText::new(tf!("Dress ID: #{}", slot.costume_id))
                                            .size(11.0)
                                            .color(p.weak),
                                    );

                                    ui.add_space(4.0);

                                    match cur_ready_3d {
                                        Some(true) => {
                                            ui.label(
                                                RichText::new(t!("✅ 3D Model: Ready"))
                                                    .size(11.0)
                                                    .color(p.good)
                                                    .strong(),
                                            );
                                        }
                                        Some(false) => {
                                            ui.label(
                                                RichText::new(t!("⏳ 3D Model: Missing (fallback)"))
                                                    .size(11.0)
                                                    .color(p.weak),
                                            );
                                        }
                                        None => {
                                            ui.label(
                                                RichText::new(t!("⏳ 3D Model: Checking..."))
                                                    .size(11.0)
                                                    .color(p.weak),
                                            );
                                        }
                                    }

                                    ui.add_space(2.0);

                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(t!("Hairstyle / Head Pair:"))
                                                .size(11.0)
                                                .color(p.weak),
                                        );
                                        ui.label(
                                            RichText::new(tf!("#{:02}", slot.head_costume_id))
                                                .size(11.0)
                                                .color(p.text)
                                                .strong(),
                                        );
                                        if slot.head_costume_id == paired_head_sub {
                                            ui.label(
                                                RichText::new(format!("({})", t!("Sync with outfit")))
                                                    .size(10.5)
                                                    .color(p.accent),
                                            );
                                        }
                                    });
                                });
                            });
                        }
                    });
                ui.add_space(4.0);
            }
        });

        if let Some(idx) = select_slot {
            self.live_tab.selected_slot_index = idx;
        }
        if let Some((slot_idx, chara_id)) = change_chara {
            self.live_tab.selected_slot_index = slot_idx;
            let cat = self.gameaudio.active_catalog().clone();
            self.live_tab
                .lineup
                .set_slot_chara(slot_idx, chara_id, &cat);
        }
        if let Some((slot_idx, costume_id)) = change_costume {
            self.live_tab.selected_slot_index = slot_idx;
            let cat = self.gameaudio.active_catalog().clone();
            self.live_tab
                .lineup
                .set_slot_costume(slot_idx, costume_id, &cat);
        }
        if let Some((slot_idx, head_id)) = change_head {
            self.live_tab.selected_slot_index = slot_idx;
            self.live_tab
                .lineup
                .set_slot_head_costume(slot_idx, head_id);
        }

        if costumes_loading {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(50));
        }

        let mut controls_updated = preset_action;
        if let Some((idx, mode)) = change_mode {
            if let Some(s) = self.live_tab.lineup.slots.get_mut(idx) {
                s.mode = mode;
                controls_updated = true;
            }
        }
        if let Some(idx) = toggle_solo {
            self.live_tab.lineup.set_single_solo(idx);
            controls_updated = true;
        }
        if let Some((idx, vol)) = change_vol {
            if let Some(s) = self.live_tab.lineup.slots.get_mut(idx) {
                s.volume = vol;
                controls_updated = true;
            }
        }

        if controls_updated {
            let is_current_song = self
                .gameaudio
                .current_live_score
                .as_ref()
                .map(|s| s.music_id)
                == Some(song.music_id);
            if is_current_song {
                crate::gamelive::sync_live_mixer(&self.gameaudio, &self.live_tab.lineup);
            }
        }
    }

    /// Songs sub-tab: Full concert catalog table with search, filters, stage & dress info,
    /// live audio preview, and selected song inspector.
    fn live_songs_tab(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let filtered = self.filtered_live_songs();

        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let search_resp = ui.add(
                    egui::TextEdit::singleline(&mut self.live_tab.search)
                        .hint_text(t!("Search song title, music ID, or stage ID (Ctrl+F)"))
                        .desired_width(260.0),
                );
                if self.focus_search.get() {
                    search_resp.request_focus();
                    self.focus_search.set(false);
                }

                ui.checkbox(&mut self.live_tab.only_downloaded, t!("Downloaded only"));
                ui.checkbox(&mut self.live_tab.only_has_vocals, t!("Has vocals"));

                if !self.live_tab.search.is_empty()
                    || self.live_tab.only_downloaded
                    || self.live_tab.only_has_vocals
                {
                    if ui.button(t!("↺ Reset filters")).clicked() {
                        self.live_tab.search.clear();
                        self.live_tab.only_downloaded = false;
                        self.live_tab.only_has_vocals = false;
                    }
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let ready_count = self
                        .gamelive
                        .catalog
                        .songs
                        .iter()
                        .filter(|s| s.oke_ready)
                        .count();
                    ui.label(
                        RichText::new(tf!(
                            "Showing {} / {} concerts  •  {} ready on disk",
                            filtered.len(),
                            self.gamelive.catalog.songs.len(),
                            ready_count
                        ))
                        .size(12.0)
                        .color(p.weak),
                    );
                });
            });
        });

        ui.add_space(6.0);

        if filtered.is_empty() {
            card(ui, |ui| {
                empty_state(
                    ui,
                    "🎶",
                    t!("No concert tracks match your filters"),
                    t!("Try clearing the search query or unchecking 'Downloaded only'."),
                );
            });
            return;
        }

        let mut action_select_song = None;
        let mut action_open_studio = None;
        let avail_w = ui.available_width();
        let is_wide = avail_w >= 840.0;

        if is_wide {
            let inspector_w = 290.0;
            let table_w = (avail_w - inspector_w - ui.spacing().item_spacing.x).max(460.0);

            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    vec2(table_w, ui.available_height()),
                    Layout::top_down(Align::Min),
                    |ui| {
                        self.render_live_songs_table(
                            ui,
                            &filtered,
                            &mut action_select_song,
                            &mut action_open_studio,
                        );
                    },
                );

                ui.allocate_ui_with_layout(
                    vec2(inspector_w, ui.available_height()),
                    Layout::top_down(Align::Min),
                    |ui| {
                        self.render_live_song_inspector(ui, &mut action_open_studio);
                    },
                );
            });
        } else {
            self.render_live_songs_table(
                ui,
                &filtered,
                &mut action_select_song,
                &mut action_open_studio,
            );
            ui.add_space(8.0);
            self.render_live_song_inspector(ui, &mut action_open_studio);
        }

        if let Some(mid) = action_select_song {
            self.user_select_live_song(mid);
        }
        if let Some(mid) = action_open_studio {
            self.select_winning_live_song(mid);
            self.live_tab.sub_tab = LiveSubTab::Studio;
        }
    }

    fn render_live_songs_table(
        &mut self,
        ui: &mut egui::Ui,
        filtered: &[crate::gamelive::catalog::LiveSongEntry],
        action_select_song: &mut Option<i32>,
        action_open_studio: &mut Option<i32>,
    ) {
        let p = pal(ui);
        let game_path = self.gameaudio.game_path.clone();
        let manifest = self.gameaudio.manifest_entries.clone();

        card(ui, |ui| {
            let table = TableBuilder::new(ui)
                .striped(true)
                .cell_layout(Layout::left_to_right(Align::Center))
                .column(Column::exact(38.0)) // Jacket
                .column(Column::exact(46.0)) // ID
                .column(Column::remainder().clip(true)) // Title
                .column(Column::exact(54.0)) // Members
                .column(Column::exact(130.0).clip(true)) // Default Outfit
                .column(Column::exact(60.0)) // Stage ID
                .column(Column::exact(80.0)) // Vocals Ready
                .column(Column::exact(72.0)); // Action (Studio)

            table
                .header(26.0, |mut header| {
                    header.col(|ui| {
                        ui.label(RichText::new("💿").size(12.0).color(p.weak));
                    });
                    header.col(|ui| {
                        ui.label(RichText::new("#").size(12.0).color(p.weak));
                    });
                    header.col(|ui| {
                        ui.label(RichText::new(t!("Song Title")).size(12.0).color(p.weak));
                    });
                    header.col(|ui| {
                        ui.label(RichText::new(t!("Members")).size(12.0).color(p.weak));
                    });
                    header.col(|ui| {
                        ui.label(RichText::new(t!("Default Outfit")).size(12.0).color(p.weak));
                    });
                    header.col(|ui| {
                        ui.label(RichText::new(t!("Stage")).size(12.0).color(p.weak));
                    });
                    header.col(|ui| {
                        ui.label(RichText::new(t!("Vocals")).size(12.0).color(p.weak));
                    });
                    header.col(|ui| {
                        ui.label(RichText::new(t!("Studio")).size(12.0).color(p.weak));
                    });
                })
                .body(|body| {
                    body.rows(36.0, filtered.len(), |mut row| {
                        let song = &filtered[row.index()];
                        let is_sel = self.live_tab.selected_music_id == Some(song.music_id);
                        let is_prev = self.live_tab.is_previewing(song.music_id);
                        let is_ver = is_verified_live_song(song.music_id);
                        row.set_selected(is_sel);

                        // Col 0: Jacket (clickable to select & preview)
                        row.col(|ui| {
                            if is_ver && !is_sel {
                                ui.painter().rect_filled(
                                    ui.max_rect(),
                                    CornerRadius::ZERO,
                                    p.good.gamma_multiply(0.12),
                                );
                            }
                            if is_ver {
                                let r = ui.max_rect();
                                let bar = Rect::from_min_max(
                                    pos2(r.left() - 4.0, r.top() + 3.0),
                                    pos2(r.left() - 1.0, r.bottom() - 3.0),
                                );
                                ui.painter().rect_filled(bar, CornerRadius::same(2), p.good);
                            }
                            let (j_rect, j_resp) =
                                ui.allocate_exact_size(vec2(30.0, 30.0), Sense::click());
                            if let Some(tex) = self.live_tab.textures.get_or_request_jacket(
                                &game_path,
                                song.music_id,
                                &manifest,
                            ) {
                                egui::Image::from_texture(tex)
                                    .corner_radius(CornerRadius::same(4))
                                    .paint_at(ui, j_rect);
                            } else {
                                let (r, g, b) = song.song_color;
                                ui.painter().rect_filled(
                                    j_rect,
                                    CornerRadius::same(4),
                                    Color32::from_rgb(r, g, b).gamma_multiply(0.35),
                                );
                            }
                            if j_resp.clicked() {
                                *action_select_song = Some(song.music_id);
                            }
                        });

                        // Col 1: ID
                        row.col(|ui| {
                            if is_ver && !is_sel {
                                ui.painter().rect_filled(
                                    ui.max_rect(),
                                    CornerRadius::ZERO,
                                    p.good.gamma_multiply(0.12),
                                );
                            }
                            let id_resp = ui.selectable_label(
                                is_sel,
                                RichText::new(song.music_id.to_string())
                                    .size(12.0)
                                    .color(if is_ver { p.good } else { p.weak })
                                    .strong(),
                            );
                            if id_resp.clicked() {
                                *action_select_song = Some(song.music_id);
                            }
                        });

                        // Col 2: Title
                        row.col(|ui| {
                            if is_ver && !is_sel {
                                ui.painter().rect_filled(
                                    ui.max_rect(),
                                    CornerRadius::ZERO,
                                    p.good.gamma_multiply(0.12),
                                );
                            }
                            ui.horizontal(|ui| {
                                if is_ver {
                                    draw_song_certification_badge(ui, &p, song.music_id, true);
                                }
                                let resp = ui.selectable_label(
                                    is_sel,
                                    RichText::new(&song.title)
                                        .size(13.0)
                                        .color(if is_ver { p.good } else if is_sel { p.accent } else { p.text })
                                        .strong(),
                                );
                                if is_prev {
                                    ui.label(RichText::new("🎧").size(11.0).color(p.accent))
                                        .on_hover_text(t!("Previewing (20s)"));
                                }
                                if resp.clicked() {
                                    *action_select_song = Some(song.music_id);
                                }
                            });
                        });

                        // Col 3: Members
                        row.col(|ui| {
                            if is_ver && !is_sel {
                                ui.painter().rect_filled(
                                    ui.max_rect(),
                                    CornerRadius::ZERO,
                                    p.good.gamma_multiply(0.12),
                                );
                            }
                            ui.label(
                                RichText::new(format!("👥 {}", song.member_count))
                                    .size(12.0)
                                    .color(p.text),
                            );
                        });

                        // Col 4: Default Outfit
                        row.col(|ui| {
                            if is_ver && !is_sel {
                                ui.painter().rect_filled(
                                    ui.max_rect(),
                                    CornerRadius::ZERO,
                                    p.good.gamma_multiply(0.12),
                                );
                            }
                            let dname = self
                                .gameaudio
                                .master
                                .dress_name(song.default_main_dress)
                                .to_string();
                            ui.label(
                                RichText::new(format!("👗 {dname}"))
                                    .size(11.5)
                                    .color(p.weak),
                            );
                        });

                        // Col 5: Stage ID
                        row.col(|ui| {
                            if is_ver && !is_sel {
                                ui.painter().rect_filled(
                                    ui.max_rect(),
                                    CornerRadius::ZERO,
                                    p.good.gamma_multiply(0.12),
                                );
                            }
                            let stg = song
                                .stage_env_id
                                .map(|id| format!("#{id}"))
                                .unwrap_or_else(|| "—".to_string());
                            ui.label(RichText::new(stg).size(11.5).color(p.weak));
                        });

                        // Col 6: Vocals Ready
                        row.col(|ui| {
                            if is_ver && !is_sel {
                                ui.painter().rect_filled(
                                    ui.max_rect(),
                                    CornerRadius::ZERO,
                                    p.good.gamma_multiply(0.12),
                                );
                            }
                            if song.oke_ready {
                                ui.label(
                                    RichText::new(format!(
                                        "✓ 🎤 {}/{}",
                                        song.ready_vocal_count, song.permitted_chara_count
                                    ))
                                    .size(11.5)
                                    .color(p.good),
                                );
                            } else {
                                ui.label(
                                    RichText::new(t!("⏳ Missing"))
                                        .size(11.5)
                                        .color(p.weak),
                                );
                            }
                        });

                        // Col 7: Open Studio button
                        row.col(|ui| {
                            if is_ver && !is_sel {
                                ui.painter().rect_filled(
                                    ui.max_rect(),
                                    CornerRadius::ZERO,
                                    p.good.gamma_multiply(0.12),
                                );
                            }
                            if ui
                                .small_button(t!("🎭 Studio"))
                                .on_hover_text(t!(
                                    "Open this concert in Studio to customize stage formation and outfits"
                                ))
                                .clicked()
                            {
                                *action_open_studio = Some(song.music_id);
                            }
                        });
                    });
                });
        });
    }

    fn render_live_song_inspector(
        &mut self,
        ui: &mut egui::Ui,
        action_open_studio: &mut Option<i32>,
    ) {
        let p = pal(ui);
        let selected_id = self.live_tab.selected_music_id;

        card(ui, |ui| {
            ui.set_width(ui.available_width());

            let Some(mid) = selected_id else {
                ui.vertical_centered(|ui| {
                    ui.add_space(30.0);
                    ui.label(RichText::new("💿").size(36.0).color(p.weak));
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(t!(
                            "Select a concert track to inspect details and preview audio"
                        ))
                        .size(13.0)
                        .color(p.weak),
                    );
                    ui.add_space(30.0);
                });
                return;
            };

            let song = self.gamelive.catalog.song(mid).cloned();
            let game_path = self.gameaudio.game_path.clone();
            let manifest = self.gameaudio.manifest_entries.clone();

            let title = song
                .as_ref()
                .map(|s| s.title.clone())
                .unwrap_or_else(|| format!("Concert #{mid}"));
            let is_oke_ready = song.as_ref().map(|s| s.oke_ready).unwrap_or(false);
            let member_count = song.as_ref().map(|s| s.member_count).unwrap_or(1);
            let default_dress = song.as_ref().map(|s| s.default_main_dress).unwrap_or(0);
            let dress_name = self.gameaudio.master.dress_name(default_dress).to_string();
            let stage_env = song
                .as_ref()
                .and_then(|s| s.stage_env_id)
                .map(|id| format!("#{id}"))
                .unwrap_or_else(|| "—".to_string());
            let (ready_voc, perm_voc) = song
                .as_ref()
                .map(|s| (s.ready_vocal_count, s.permitted_chara_count))
                .unwrap_or((0, 0));
            let song_color = song
                .as_ref()
                .map(|s| s.song_color)
                .unwrap_or((120, 120, 120));

            // 1. Large Jacket Display (140x140)
            ui.vertical_centered(|ui| {
                ui.add_space(4.0);
                let (rect, _) = ui.allocate_exact_size(vec2(140.0, 140.0), Sense::hover());

                if let Some(tex) = self
                    .live_tab
                    .textures
                    .get_or_request_jacket(&game_path, mid, &manifest)
                {
                    egui::Image::from_texture(tex)
                        .corner_radius(CornerRadius::same(8))
                        .paint_at(ui, rect);
                } else {
                    let (r, g, b) = song_color;
                    ui.painter().rect_filled(
                        rect,
                        CornerRadius::same(8),
                        Color32::from_rgb(r, g, b).gamma_multiply(0.35),
                    );
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        "💿",
                        FontId::proportional(48.0),
                        p.weak,
                    );
                }

                ui.add_space(8.0);
                let is_ver = is_verified_live_song(mid);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&title).size(15.0).strong().color(if is_ver {
                        p.good
                    } else {
                        p.text
                    }));
                    if is_ver {
                        draw_song_certification_badge(ui, &p, mid, false);
                    }
                });

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("#{mid}"))
                            .size(12.0)
                            .color(if is_ver { p.good } else { p.weak })
                            .strong(),
                    );
                    ui.label(RichText::new("•").size(11.0).color(p.weak));
                    ui.label(
                        RichText::new(format!("👥 {member_count}"))
                            .size(12.0)
                            .color(p.weak),
                    );
                    ui.label(RichText::new("•").size(11.0).color(p.weak));
                    ui.label(
                        RichText::new(format!("Stage {stage_env}"))
                            .size(12.0)
                            .color(p.weak),
                    );
                });
            });

            let cert_status = live_song_status(mid);
            if cert_status != LiveSongStatus::Unknown {
                let (cert_color, cert_text) = match cert_status {
                    LiveSongStatus::Verified => (
                        p.good,
                        t!("This song has an accepted baseline and no open 3D Live bug."),
                    ),
                    _ => (
                        p.warn,
                        t!(
                            "This song is partially certified: its regression checkpoints pass, but known issues remain."
                        ),
                    ),
                };
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(cert_color.gamma_multiply(0.12))
                    .stroke(Stroke::new(1.0, cert_color.gamma_multiply(0.60)))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            draw_song_certification_badge(ui, &p, mid, false);
                            ui.label(
                                RichText::new(cert_text)
                                    .size(11.5)
                                    .color(cert_color)
                                    .strong(),
                            );
                        });
                        if cert_status == LiveSongStatus::Partial {
                            if let Some(song) = live_song_certification(mid) {
                                for issue in song.known_issues.iter().take(3) {
                                    ui.label(
                                        RichText::new(format!("• {issue}"))
                                            .size(10.5)
                                            .color(p.weak),
                                    );
                                }
                            }
                        }
                    });
            }

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);

            // 2. Metadata details
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t!("Default Outfit:"))
                        .size(12.0)
                        .color(p.weak),
                );
                ui.label(
                    RichText::new(format!("👗 {dress_name}"))
                        .size(12.0)
                        .color(p.text),
                );
            });

            ui.horizontal(|ui| {
                ui.label(RichText::new(t!("Vocals:")).size(12.0).color(p.weak));
                ui.label(
                    RichText::new(tf!("{}/{} vocal tracks available", ready_voc, perm_voc))
                        .size(12.0)
                        .color(if ready_voc > 0 { p.good } else { p.weak }),
                );
            });

            ui.horizontal(|ui| {
                ui.label(RichText::new(t!("Instrumental:")).size(12.0).color(p.weak));
                if is_oke_ready {
                    ui.label(RichText::new(t!("✓ Instrumental (oke) ready")).size(12.0).color(p.good));
                } else {
                    ui.label(
                        RichText::new(t!("⚠️ Missing"))
                            .size(12.0)
                            .color(p.warn),
                    )
                    .on_hover_text(t!(
                        "Instrumental track (oke) is missing. Download in-game data to preview this concert."
                    ));
                }
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(8.0);

            // 3. Audio Preview & Playback section
            let is_previewing = self.live_tab.is_previewing(mid);
            let is_current_full_audio = self
                .gameaudio
                .current_live_score
                .as_ref()
                .map(|s| s.music_id == mid)
                .unwrap_or(false)
                && self.gameaudio.playback_state()
                    == crate::gameaudio::mixer::PlaybackState::Playing
                && !is_previewing;

            if is_previewing {
                let elapsed = self
                    .live_tab
                    .preview
                    .as_ref()
                    .map(|pr| pr.started_at.elapsed().as_secs_f32().min(20.0))
                    .unwrap_or(0.0);
                let progress = (elapsed / 20.0).clamp(0.0, 1.0);

                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(t!("🎧 Previewing (20s)"))
                            .size(13.0)
                            .color(p.accent)
                            .strong(),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::ProgressBar::new(progress)
                            .text(format!("{:.0}s / 20s", elapsed))
                            .animate(true),
                    );
                    ui.add_space(6.0);

                    ui.horizontal(|ui| {
                        if ui.button(t!("⏹ Stop Preview")).clicked() {
                            self.stop_live_preview();
                        }
                        if ui.button(t!("▶ Play Full")).clicked() {
                            self.promote_live_preview_to_full();
                        }
                    });
                });
            } else if is_current_full_audio {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(t!("🎶 Playing Full Track"))
                            .size(13.0)
                            .color(p.good)
                            .strong(),
                    );
                    ui.add_space(6.0);
                    if ui.button(t!("⏹ Stop")).clicked() {
                        self.gameaudio.stop();
                    }
                });
            } else {
                ui.vertical_centered(|ui| {
                    let preview_btn = egui::Button::new(
                        RichText::new(t!("▶ Preview (20s)"))
                            .size(13.0)
                            .color(if is_oke_ready { p.accent } else { p.weak }),
                    );
                    let resp = ui.add_enabled(is_oke_ready, preview_btn);
                    if !is_oke_ready {
                        resp.on_disabled_hover_text(t!(
                            "Instrumental track (oke) is missing. Download in-game data to preview this concert."
                        ));
                    } else if resp.clicked() {
                        self.start_live_preview(mid);
                    }
                });
            }

            ui.add_space(10.0);
            ui.vertical_centered(|ui| {
                if ui
                    .button(RichText::new(t!("🎭 Open Studio")).size(13.0).color(p.text))
                    .on_hover_text(t!(
                        "Open this concert in Studio to customize stage formation and outfits"
                    ))
                    .clicked()
                {
                    *action_open_studio = Some(mid);
                }
            });
            ui.add_space(4.0);
        });
    }

    /// Bottom mini-player bar for the Live tab providing playback controls, seek slider,
    /// track duration, audio FX, vocal/master volume sliders, and mute toggles.
    fn live_player_bar(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let state = self.gameaudio.playback_state();
        let is_loop = self.gameaudio.is_loop();

        // Unity Live mode: the external window owns the clock, so the transport and the seek
        // bar mirror the latest `evt:state`/`evt:loaded` instead of the built-in Rust mixer.
        let unity_mode = self.live_tab.unity_mode;
        let unity_connected = unity_mode && self.gamelive.unity.is_connected();
        let unity_ready = unity_connected && self.gamelive.unity.last_loaded.is_some();
        let unity_state = if unity_connected {
            self.gamelive.unity.display_state()
        } else {
            None
        };
        let unity_dur = if unity_connected {
            self.gamelive
                .unity
                .last_loaded
                .map_or(0.0, |l| l.duration_secs as f32)
        } else {
            0.0
        };
        let pos = unity_state.map_or(self.gameaudio.position_secs(), |s| s.pos_secs as f32);
        let dur = if unity_mode {
            unity_dur
        } else {
            self.gameaudio.duration_secs()
        };

        if state == PlaybackState::Playing || unity_state.is_some_and(|s| s.playing) {
            ui.ctx().request_repaint();
        }

        let curr_song_title = self
            .live_tab
            .selected_music_id
            .and_then(|mid| self.gamelive.catalog.song(mid))
            .map(|s| s.title.clone())
            .or_else(|| self.gameaudio.current_title())
            .unwrap_or_else(|| t!("Winning Live Concert").to_string());

        let is_loading = self.gameaudio.loading_live_id.is_some();
        let current_music_id = self.live_tab.selected_music_id.unwrap_or(0);
        let is_current_song = self
            .gameaudio
            .current_live_score
            .as_ref()
            .map(|s| s.music_id)
            == Some(current_music_id);

        let mut mixer_changed = false;

        ui.horizontal(|ui| {
            ui.set_min_height(36.0);

            // 1. Play / Pause / Loading button
            if unity_mode {
                let playing = unity_state.is_some_and(|s| s.playing);
                let blocked = if unity_connected {
                    t!("The Unity window is still preparing the stage…")
                } else {
                    t!("The Unity Live window is not connected")
                };
                badge(ui, t!("🎬 Unity"), p.accent).on_hover_text(t!(
                    "The transport controls here play the song in the UmaYuLive window"
                ));
                if ui
                    .add_enabled(
                        unity_ready,
                        egui::Button::new(
                            RichText::new(if playing { "⏸" } else { "▶" })
                                .size(15.0)
                                .color(p.accent),
                        ),
                    )
                    .on_hover_text(if playing { t!("Pause") } else { t!("Play") })
                    .on_disabled_hover_text(blocked)
                    .clicked()
                {
                    self.live_tab.preview = None;
                    self.unity_send_transport(if playing { "pause" } else { "play" }, 0.0);
                }

                if ui
                    .add_enabled(
                        unity_ready,
                        egui::Button::new(RichText::new("⏹").size(13.0).color(p.text)),
                    )
                    .on_hover_text(t!("Stop"))
                    .on_disabled_hover_text(blocked)
                    .clicked()
                {
                    self.live_tab.preview = None;
                    self.unity_send_transport("stop", 0.0);
                }
            } else if is_loading {
                ui.spinner();
                ui.label(
                    RichText::new(t!("Loading audio..."))
                        .size(12.0)
                        .color(p.accent),
                );
            } else {
                let play_icon = if state == PlaybackState::Playing {
                    "⏸"
                } else {
                    "▶"
                };
                if ui
                    .button(RichText::new(play_icon).size(15.0).color(p.accent))
                    .on_hover_text(if state == PlaybackState::Playing {
                        t!("Pause")
                    } else {
                        t!("Play")
                    })
                    .clicked()
                {
                    self.live_tab.preview = None;
                    if state == PlaybackState::Playing {
                        self.gameaudio.pause();
                    } else if is_current_song {
                        self.gameaudio.play();
                    } else if let Some(mid) = self.live_tab.selected_music_id {
                        let title = self
                            .gamelive
                            .catalog
                            .song(mid)
                            .map(|s| s.title.clone())
                            .unwrap_or_else(|| format!("Live #{mid}"));
                        self.music.juke_queue.clear();
                        crate::gamelive::start_live_playback(
                            &mut self.gameaudio,
                            &self.live_tab.lineup,
                            &title,
                        );
                    }
                }

                if ui
                    .button(RichText::new("⏹").size(13.0).color(p.text))
                    .on_hover_text(t!("Stop"))
                    .clicked()
                {
                    self.live_tab.preview = None;
                    self.gameaudio.stop();
                }
            }

            ui.add_space(4.0);

            // 2. Track Title
            ui.add(
                egui::Label::new(
                    RichText::new(&curr_song_title)
                        .size(12.5)
                        .strong()
                        .color(p.text),
                )
                .truncate(),
            )
            .on_hover_text(&curr_song_title);

            ui.add_space(6.0);

            // 3. Time display (Position / Duration)
            let effective_pos = self.live_tab.scrub_secs.unwrap_or(pos);
            let time_str = format!(
                "{} / {}",
                format_time_display(effective_pos),
                format_time_display(dur)
            );
            ui.label(RichText::new(time_str).size(11.5).color(
                if self.live_tab.scrub_secs.is_some() {
                    p.accent
                } else {
                    p.weak
                },
            ));

            // 4. Seek Bar Slider
            let mut seek_pos = self.live_tab.scrub_secs.unwrap_or(pos);
            let target_time_str = format_time_display(seek_pos.round());
            let seek_slider = egui::Slider::new(&mut seek_pos, 0.0..=dur.max(0.1))
                .show_value(false)
                .trailing_fill(true);
            let seek_w = (ui.available_width() * 0.22).clamp(90.0, 200.0);
            let seek_resp = ui
                .add_enabled_ui(!unity_mode || unity_ready, |ui| {
                    ui.add_sized(vec2(seek_w, 16.0), seek_slider)
                        .on_hover_text(format!("⏱ {}", target_time_str))
                })
                .inner;
            if unity_mode {
                if unity_ready {
                    if seek_resp.drag_stopped() {
                        let target = self.live_tab.scrub_secs.unwrap_or(seek_pos).round();
                        self.unity_send_transport("seek", target as f64);
                        self.live_tab.scrub_secs = None;
                    } else if seek_resp.drag_started() || seek_resp.dragged() {
                        self.live_tab.scrub_secs = Some(seek_pos.round());
                    } else if seek_resp.clicked() {
                        let target = seek_pos.round();
                        self.unity_send_transport("seek", target as f64);
                        self.live_tab.scrub_secs = None;
                    }
                }
            } else if seek_resp.drag_stopped() {
                let target = self.live_tab.scrub_secs.unwrap_or(seek_pos);
                self.gameaudio.seek(target);
                self.live_tab.scrub_secs = None;
            } else if seek_resp.drag_started() || seek_resp.dragged() {
                self.live_tab.scrub_secs = Some(seek_pos);
            } else if seek_resp.clicked() {
                self.gameaudio.seek(seek_pos);
                self.live_tab.scrub_secs = None;
            }
            // 5.–10. Rust-mixer controls (loop, SFX track, mutes, volumes, 2D lyrics) — the
            // Unity window plays its own mix in Unity Live mode, so they are Lite-only.
            if !unity_mode {
                // 5. Loop Toggle
                let loop_btn = if is_loop {
                    egui::Button::new(RichText::new("🔁").size(12.0).color(p.accent))
                        .fill(p.accent.gamma_multiply(0.18))
                } else {
                    egui::Button::new(RichText::new("🔁").size(12.0).color(p.weak))
                };
                if ui
                    .add(loop_btn)
                    .on_hover_text(t!("Seamless track loop"))
                    .clicked()
                {
                    self.gameaudio.set_loop(!is_loop);
                }

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                // 6. Audio FX (SFX 1 vs SFX 2)
                let sfx_opts = [
                    (
                        1u8,
                        t!("🔊 SFX 01").to_string(),
                        t!("Cheering & sound effects track"),
                    ),
                    (
                        2u8,
                        t!("🎵 SFX 02").to_string(),
                        t!("Clean instrumental track without audience cheer"),
                    ),
                ];
                let prev_sfx = self.live_tab.lineup.sfx;
                segmented(ui, &mut self.live_tab.lineup.sfx, &sfx_opts);
                if self.live_tab.lineup.sfx != prev_sfx && is_current_song {
                    let title = self
                        .gamelive
                        .catalog
                        .song(current_music_id)
                        .map(|s| s.title.clone())
                        .unwrap_or_default();
                    self.music.juke_queue.clear();
                    crate::gamelive::start_live_playback(
                        &mut self.gameaudio,
                        &self.live_tab.lineup,
                        &title,
                    );
                }

                ui.add_space(4.0);

                // 7. Mute Oke & Mute Vocals
                let mut mute_oke = self.live_tab.lineup.mute_oke;
                if ui.checkbox(&mut mute_oke, t!("🔇 Oke")).changed() {
                    self.live_tab.lineup.mute_oke = mute_oke;
                    mixer_changed = true;
                }

                let mut mute_vocals = self.live_tab.lineup.mute_vocals;
                if ui.checkbox(&mut mute_vocals, t!("🔇 Vocals")).changed() {
                    self.live_tab.lineup.mute_vocals = mute_vocals;
                    mixer_changed = true;
                }

                ui.add_space(4.0);

                // 8. Vocal Volume Slider
                ui.label(RichText::new(t!("Vocals:")).size(11.0).color(p.weak));
                let mut vocal_pct = (self.live_tab.lineup.vocal_volume * 100.0).round() as u32;
                let vocal_slider = egui::Slider::new(&mut vocal_pct, 0..=100)
                    .suffix("%")
                    .show_value(false);
                let v_resp = ui.add_sized(vec2(55.0, 16.0), vocal_slider);
                if v_resp.dragged() || v_resp.changed() {
                    self.live_tab.lineup.vocal_volume = (vocal_pct as f32 / 100.0).clamp(0.0, 1.0);
                    mixer_changed = true;
                }
                v_resp.on_hover_text(tf!("Vocal volume: {}%", vocal_pct));

                // 9. Master Volume Slider
                ui.label(RichText::new(t!("Vol:")).size(11.0).color(p.weak));
                let mut master_vol = self.gameaudio.volume();
                let mut vol_pct = (master_vol * 100.0).round() as u32;
                let vol_slider = egui::Slider::new(&mut vol_pct, 0..=100)
                    .suffix("%")
                    .show_value(false);
                let vol_resp = ui.add_sized(vec2(55.0, 16.0), vol_slider);
                if vol_resp.dragged() || vol_resp.changed() {
                    master_vol = (vol_pct as f32 / 100.0).clamp(0.0, 3.0);
                    self.gameaudio.set_volume(master_vol);
                }
                vol_resp.on_hover_text(tf!("Master volume: {}%", vol_pct));

                // 10. Toggle lyrics
                ui.add_space(4.0);
                ui.checkbox(&mut self.live_tab.lineup.show_lyrics, t!("Lyrics"))
                    .on_hover_text(t!("Toggle synchronized karaoke lyrics display"));

                // 11. Export Live WAV
                ui.add_space(4.0);
                let is_exporting = self.gameaudio.is_exporting;
                let export_btn = egui::Button::new(
                    RichText::new(if is_exporting {
                        t!("⏳ Exporting...")
                    } else {
                        t!("💾 Export WAV")
                    })
                    .size(11.0)
                    .color(if is_exporting { p.weak } else { p.accent }),
                );
                if ui
                    .add_enabled(!is_exporting && current_music_id > 0, export_btn)
                    .on_hover_text(t!(
                        "Export full multi-track live mix to exports/audio/live/"
                    ))
                    .clicked()
                {
                    let title = self
                        .gamelive
                        .catalog
                        .song(current_music_id)
                        .map(|s| s.title.clone())
                        .unwrap_or_else(|| format!("Live #{current_music_id}"));
                    let performers = crate::gamelive::playback::build_performer_configs(
                        &self.live_tab.lineup,
                        &self.gameaudio.master,
                    );
                    self.gameaudio.export_live_song_wav(
                        current_music_id,
                        title,
                        self.live_tab.lineup.sfx,
                        performers,
                        self.live_tab.lineup.mute_oke,
                        self.live_tab.lineup.mute_vocals,
                    );
                }
            }
        });

        if mixer_changed && is_current_song {
            crate::gamelive::sync_live_mixer(&self.gameaudio, &self.live_tab.lineup);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(music_id: i32, status: &str) -> CertifiedSong {
        CertifiedSong {
            music_id,
            status: status.to_string(),
            data_version: "test".to_string(),
            checkpoints: 1,
            baseline: "accepted_test".to_string(),
            known_issues: Vec::new(),
        }
    }

    #[test]
    fn certification_status_mapping() {
        assert_eq!(song(1, "verified").level(), LiveSongStatus::Verified);
        assert_eq!(song(1, " PARTIAL ").level(), LiveSongStatus::Partial);
        assert_eq!(song(1, "unknown").level(), LiveSongStatus::Unknown);
        assert_eq!(song(1, "").level(), LiveSongStatus::Unknown);
    }

    #[test]
    fn embedded_default_certification_is_loadable() {
        let table = fallback_certification();
        assert_eq!(table.version, CERTIFICATION_VERSION);
        let ids: Vec<i32> = table.songs.iter().map(|entry| entry.music_id).collect();
        assert_eq!(ids, vec![1156, 1195, 1181]);
        for entry in &table.songs {
            assert_eq!(
                entry.level(),
                LiveSongStatus::Partial,
                "#{} must stay partial while its known issues are open",
                entry.music_id
            );
            assert!(!entry.baseline.is_empty());
            assert!(entry.checkpoints > 0);
            assert!(!entry.known_issues.is_empty());
        }
    }

    fn test_manifest(session_id: &str, assets: &[&str]) -> LiveManifest {
        LiveManifest {
            manifest_version: crate::gamelive::manifest::MANIFEST_VERSION,
            session_id: session_id.to_string(),
            music_id: 1195,
            cutt_name: "cutt_son1195".to_string(),
            stage_env_id: 10155,
            member_count: 5,
            props: Vec::new(),
            effect_tracks: Vec::new(),
            assets: assets.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn test_entry(name: &str) -> crate::gameaudio::meta::ManifestEntry {
        crate::gameaudio::meta::ManifestEntry {
            id: 1,
            name: name.to_string(),
            dependencies: None,
            group: 0,
            length: 0,
            checksum: 0,
            hash_name: "0123456789ABCDEF0123456789ABCDEF".to_string(),
            kind: 0,
            state: 1,
            priority: 0,
            encryption_key: 0,
        }
    }

    #[test]
    fn sync_asset_preflight_is_gated_behind_dev_mode() {
        let mut state = LiveTabState::default();
        let manifest = test_manifest("s1", &["missing/bundle"]);
        let entries = [test_entry("other/bundle")];
        let game_dir = std::path::Path::new("Z:\\unused_game_dir");

        // DEV mode OFF: preflight never runs, no toast, cache stays empty.
        assert_eq!(
            state.sync_asset_preflight(false, &manifest, &entries, game_dir, (1, 1)),
            None
        );
        assert!(state.asset_preflight.is_none());

        // DEV mode ON: preflight runs once and requests a single toast for 1 missing asset.
        assert_eq!(
            state.sync_asset_preflight(true, &manifest, &entries, game_dir, (1, 1)),
            Some(1)
        );
        assert!(state.asset_preflight.is_some());

        // Subsequent frame with same session/generation does not re-toast.
        assert_eq!(
            state.sync_asset_preflight(true, &manifest, &entries, game_dir, (1, 1)),
            None
        );

        // Toggling DEV mode OFF clears cached preflight; toggling back ON re-evaluates cleanly.
        assert_eq!(
            state.sync_asset_preflight(false, &manifest, &entries, game_dir, (1, 1)),
            None
        );
        assert!(state.asset_preflight.is_none());
        assert_eq!(
            state.sync_asset_preflight(true, &manifest, &entries, game_dir, (1, 1)),
            Some(1)
        );
    }
}
