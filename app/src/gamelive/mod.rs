//! Winning Live concert viewer subsystem for UmaYu.
//!
//! Provides state management, background worker coordination, catalog building (`catalog`),
//! `livesettings` bundle parsing (`livesettings`), stage lineup/costume customization (`lineup`),
//! per-character dress/head catalogs (`costume`), and the control surfaces for the UmaYuLive
//! Unity window: the bottom-edge dock overlay (`live_dock`) and the floating pop-ups
//! (`live_popup`, `live_toolbar`), picked by the `gamelive_control_mode` setting. The Race 3D
//! session's own control strip (`race_dock`) follows the same setting for its own window.

#![allow(dead_code, unused_imports)]

pub mod catalog;
pub mod costume;
pub mod devtools;
pub mod graphics_ui;
pub mod installer;
pub mod lineup;
pub mod live_dock;
pub mod live_popup;
pub mod live_toolbar;
pub mod livesettings;
pub mod manifest;
pub mod playback;
pub mod race_dock;
pub mod recording;
pub mod recording_ui;
pub mod screenshot;
pub mod subtitle_ui;
pub mod subtitles;
pub mod unity_bridge;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

pub use catalog::{LiveCatalog, LiveSongEntry, build_live_catalog};
pub use costume::{CharaCostumeInfo, CostumeCatalog, CostumeOption, HeadVariant};
pub use devtools::{LiveDevToolsPlugin, devtools_enabled};
pub use lineup::{LiveLineup, LiveSlotConfig};
pub use live_dock::{LiveDockPlugin, VIEWPORT_ID as LIVE_DOCK_VIEWPORT_ID};
pub use live_popup::LiveControlPopupPlugin;
pub use live_toolbar::LiveToolbarPlugin;
pub use livesettings::LiveStageData;
pub use race_dock::RaceDockPlugin;

/// Which UI surface hosts the Live 3D controls: the bottom-edge dock overlay built into
/// the Unity window (`Dock`, the default) or the legacy floating pop-up + toolbar
/// windows (`Popup`). Saved as `gamelive_control_mode` in settings.json.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LiveControlMode {
    #[default]
    Dock,
    Popup,
}

impl LiveControlMode {
    /// The wire value saved in settings.json.
    pub fn key(self) -> &'static str {
        match self {
            Self::Dock => "dock",
            Self::Popup => "popup",
        }
    }

    /// Parses the saved setting value; a missing or unknown value means [`Self::Dock`].
    pub fn from_key(key: &str) -> Self {
        match key.trim() {
            "popup" => Self::Popup,
            _ => Self::Dock,
        }
    }
}

/// Reads the Live 3D control display mode from settings.json (`gamelive_control_mode`).
pub fn control_mode() -> LiveControlMode {
    LiveControlMode::from_key(
        &crate::settings::get("gamelive_control_mode")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default(),
    )
}

/// Saves the Live 3D control display mode to settings.json (`gamelive_control_mode`).
pub fn set_control_mode(mode: LiveControlMode) {
    crate::settings::set("gamelive_control_mode", serde_json::json!(mode.key()));
}
pub use playback::{
    build_performer_configs, format_time_display, is_slot_active_singing, start_live_playback,
    sync_live_mixer,
};
pub use recording::{
    FfmpegProbeResult, VideoEncoder, VideoFormat, VideoFps, VideoQuality, VideoRecordingConfig,
    VideoResolution,
};
pub use screenshot::{
    calculate_live_cache_footprint, clear_live_cache, default_screenshot_dir, format_byte_size,
    open_screenshot_dir, resolve_screenshot_dir, save_screenshot_png, sync_unity_shared_config,
    sync_unity_shared_config_from_settings,
};
pub use unity_bridge::{
    UnityBridge, UnityBridgeStatus, UnityCameraMode, UnityColorFilter, UnityFxState, UnityLaunch,
    UnityLoaded, UnityRecordingState, UnityResolutionPreset, UnityState, UnityWindowMode,
};

use crate::tab_live::LiveTabState;

/// Sends a Live 3D screenshot request with the folder and supersampling scale the Live tab
/// holds. Returns false when no song is on stage to capture.
pub fn take_live_screenshot(unity: &mut UnityBridge, live_tab: &mut LiveTabState) -> bool {
    if !unity.is_connected() || unity.last_loaded.is_none() {
        return false;
    }
    let dir = resolve_screenshot_dir(live_tab.screenshot_dir.as_deref());
    let music_id = unity.last_loaded.map(|l| l.music_id).unwrap_or(0);
    let filename = screenshot::generate_screenshot_filename(music_id as i32);
    let scale = live_tab.screenshot_scale.max(1);
    unity.send_screenshot(&dir.join(filename), scale)
}

use crate::gameaudio::{GameAudioCatalog, GameAudioStatus, GameRegion};

/// Status of the Winning Live subsystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GameLiveStatus {
    Disabled,
    Idle,
    Loading,
    Ready,
    Error(String),
}

/// Messages sent from background worker threads to the main UI thread.
pub enum GameLiveMsg {
    StatusChanged(GameLiveStatus),
    CatalogLoaded(LiveCatalog),
    ScreenshotSaved(PathBuf),
    /// A subtitle export finished: the file that was written, and whether an existing translation
    /// was left untouched.
    SubtitleExported {
        path: PathBuf,
        preserved_existing: bool,
    },
    /// A subtitle export failed, with a reason the toast can show.
    SubtitleExportFailed(String),
    Toast(String),
}

/// Consolidated state of the Winning Live subsystem within the App.
pub struct GameLiveState {
    pub enabled: bool,
    pub status: GameLiveStatus,
    pub catalog: LiveCatalog,
    /// Lazily built per-character costume/head catalogs for the lineup pickers.
    pub costumes: CostumeCatalog,
    pub is_building_catalog: bool,
    building_key: Option<(GameRegion, u64, u64)>,
    pub toast_msg: Option<String>,
    pub last_saved_screenshot: Option<PathBuf>,
    pub last_error: Option<String>,
    /// Bridge to the external UmaYuLive Unity window (spawn/IPC/heartbeat/lifecycle).
    pub unity: UnityBridge,
    /// Catalog generation whose `livesettings` warnings were already surfaced to the user.
    warned_catalog_generation: Option<(GameRegion, u64, u64)>,
    /// Manifest session whose fields were already cross-checked against `livesettings`.
    manifest_cross_checked: Option<String>,
    tx: Sender<GameLiveMsg>,
    rx: Receiver<GameLiveMsg>,
}

impl Default for GameLiveState {
    fn default() -> Self {
        Self::new()
    }
}

impl GameLiveState {
    /// Initializes `GameLiveState` from saved settings (`gamelive_enabled`, default `false`).
    pub fn new() -> Self {
        let enabled = crate::settings::get("gamelive_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let (tx, rx) = channel();
        Self {
            enabled,
            status: if enabled {
                GameLiveStatus::Idle
            } else {
                GameLiveStatus::Disabled
            },
            catalog: LiveCatalog::default(),
            costumes: CostumeCatalog::default(),
            is_building_catalog: false,
            building_key: None,
            toast_msg: None,
            last_saved_screenshot: None,
            last_error: None,
            unity: UnityBridge::new(),
            warned_catalog_generation: None,
            manifest_cross_checked: None,
            tx,
            rx,
        }
    }

    /// Sets the enabled state of the Winning Live plug-in and persists it to `settings.json`.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        crate::settings::set("gamelive_enabled", serde_json::Value::Bool(enabled));
        self.status = if enabled {
            GameLiveStatus::Idle
        } else {
            GameLiveStatus::Disabled
        };
        if !enabled {
            self.unity.shutdown();
            self.last_error = None;
        }
    }

    /// Returns a sender handle for background worker threads.
    pub fn sender(&self) -> Sender<GameLiveMsg> {
        self.tx.clone()
    }

    /// Synchronizes status with the shared `GameAudioState` catalog status.
    pub fn sync_with_gameaudio(&mut self, audio_status: &GameAudioStatus, is_configured: bool) {
        if !self.enabled {
            self.status = GameLiveStatus::Disabled;
            return;
        }
        if !is_configured {
            self.status = GameLiveStatus::Idle;
            return;
        }
        self.status = match audio_status {
            GameAudioStatus::Disabled | GameAudioStatus::Idle => GameLiveStatus::Idle,
            GameAudioStatus::Scanning | GameAudioStatus::Loading => GameLiveStatus::Loading,
            GameAudioStatus::Ready => {
                if self.is_building_catalog && self.catalog.songs.is_empty() {
                    GameLiveStatus::Loading
                } else {
                    GameLiveStatus::Ready
                }
            }
            GameAudioStatus::Error(err) => {
                self.last_error = Some(err.clone());
                GameLiveStatus::Error(err.clone())
            }
        };
    }

    /// Ensures the [`LiveCatalog`] is built or refreshed in a background thread whenever
    /// the active `GameAudioCatalog` region, load generation, or readiness scan generation changes.
    pub fn ensure_catalog_loaded(&mut self, audio_cat: &GameAudioCatalog) {
        if !self.enabled || audio_cat.status != GameAudioStatus::Ready {
            return;
        }

        let target_key = (
            audio_cat.region,
            audio_cat.load_generation,
            audio_cat.scan_generation,
        );

        let already_current = self.catalog.region == audio_cat.region
            && self.catalog.generation == (audio_cat.load_generation, audio_cat.scan_generation)
            && !self.catalog.songs.is_empty();

        if already_current || self.building_key == Some(target_key) {
            return;
        }

        self.is_building_catalog = true;
        self.building_key = Some(target_key);

        let region = audio_cat.region;
        let gen_pair = (audio_cat.load_generation, audio_cat.scan_generation);
        let game_dir = PathBuf::from(&audio_cat.game_path);
        let manifest = Arc::clone(&audio_cat.manifest_entries);
        let master = audio_cat.master.clone();
        let readiness = audio_cat.readiness.clone();
        let tx = self.tx.clone();

        thread::spawn(move || {
            let built =
                build_live_catalog(region, gen_pair, &game_dir, &manifest, &master, &readiness);
            let _ = tx.send(GameLiveMsg::CatalogLoaded(built));
        });
    }

    /// Polls background channel messages once per frame without blocking the UI thread.
    /// Returns `true` if a new [`LiveCatalog`] was received this frame.
    pub fn poll(&mut self) -> bool {
        self.unity.poll();
        if let Some(notice) = self.unity.take_notice() {
            match notice {
                unity_bridge::UnityNotice::ScreenshotSaved(path) => {
                    let pb = PathBuf::from(&path);
                    let name = pb
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    self.toast_msg = Some(format!("📸 Screenshot saved: {name}"));
                    self.last_saved_screenshot = Some(pb);
                }
                unity_bridge::UnityNotice::Error { code, msg } => {
                    self.toast_msg = Some(format!("⚠️ Unity error ({code}): {msg}"));
                    self.last_error = Some(format!("{code}: {msg}"));
                }
                unity_bridge::UnityNotice::RecordingSaved {
                    path,
                    size_bytes,
                    duration_secs,
                } => {
                    let pb = PathBuf::from(&path);
                    let name = pb
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    self.toast_msg = Some(tf!(
                        "🎬 Recording saved: {} ({} · {}s)",
                        name,
                        format_byte_size(size_bytes),
                        duration_secs as u64
                    ));
                }
                unity_bridge::UnityNotice::RecordingError { code, msg } => {
                    self.toast_msg = Some(tf!("🎬 Recording failed ({0}): {1}", code, msg));
                    self.last_error = Some(format!("{code}: {msg}"));
                }
                _ => {}
            }
        }
        let _ = self.costumes.poll();
        let mut catalog_updated = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                GameLiveMsg::StatusChanged(status) => {
                    if let GameLiveStatus::Error(ref err) = status {
                        self.last_error = Some(err.clone());
                    }
                    self.status = status;
                }
                GameLiveMsg::CatalogLoaded(cat) => {
                    let key = (cat.region, cat.generation.0, cat.generation.1);
                    if self.building_key == Some(key) {
                        self.is_building_catalog = false;
                    }
                    if !cat.warnings.is_empty() && self.warned_catalog_generation != Some(key) {
                        self.warned_catalog_generation = Some(key);
                        for warning in &cat.warnings {
                            eprintln!("livesettings warning: {warning}");
                        }
                        self.toast_msg = Some(tf!(
                            "⚠️ {} live settings warning(s) — see log for details",
                            cat.warnings.len()
                        ));
                    }
                    self.catalog = cat;
                    catalog_updated = true;
                }
                GameLiveMsg::ScreenshotSaved(path) => {
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    self.toast_msg = Some(format!("📸 Screenshot saved: {name}"));
                    self.last_saved_screenshot = Some(path);
                }
                GameLiveMsg::SubtitleExported {
                    path,
                    preserved_existing,
                } => {
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string();
                    self.toast_msg = Some(if preserved_existing {
                        tf!(
                            "📝 Subtitles exported: {} (existing translation kept)",
                            name
                        )
                    } else {
                        tf!("📝 Subtitles exported: {}", name)
                    });
                }
                GameLiveMsg::SubtitleExportFailed(reason) => {
                    self.last_error = Some(reason.clone());
                    self.toast_msg = Some(tf!("⚠️ Subtitle export failed: {}", reason));
                }
                GameLiveMsg::Toast(text) => {
                    self.toast_msg = Some(text);
                }
            }
        }
        self.cross_check_manifest();
        catalog_updated
    }

    /// Compares the loaded Unity manifest with the parsed `livesettings` entry of the same song.
    ///
    /// Runs once per manifest session and only when bundle-sourced stage data exists, so the
    /// fallback entry of songs absent from `livesettings` cannot raise false warnings. A
    /// mismatch is logged line by line and reported with a single warning toast.
    fn cross_check_manifest(&mut self) {
        let Some(manifest) = self.unity.last_manifest.clone() else {
            return;
        };
        if self.manifest_cross_checked.as_deref() == Some(manifest.session_id.as_str()) {
            return;
        }

        let mismatches = {
            let Some(stage) = self.catalog.stage(manifest.music_id) else {
                return;
            };
            let mut mismatches = Vec::new();
            if stage.from_bundle {
                if let Some(cutt) = stage.cutt_name.as_deref() {
                    if !cutt.eq_ignore_ascii_case(&manifest.cutt_name) {
                        mismatches.push(format!(
                            "cutt_name '{}' (manifest) != '{}' (livesettings)",
                            manifest.cutt_name, cutt
                        ));
                    }
                }
                if let Some(env) = stage.stage_env_id {
                    if env != manifest.stage_env_id {
                        mismatches.push(format!(
                            "stage_env_id {} (manifest) != {} (livesettings)",
                            manifest.stage_env_id, env
                        ));
                    }
                }
                if stage.member_count as u64 != u64::from(manifest.member_count) {
                    mismatches.push(format!(
                        "member_count {} (manifest) != {} (livesettings)",
                        manifest.member_count, stage.member_count
                    ));
                }
            }
            mismatches
        };

        if !mismatches.is_empty() {
            for mismatch in &mismatches {
                eprintln!("manifest cross-check #{}: {mismatch}", manifest.music_id);
            }
            self.toast_msg = Some(tf!(
                "⚠️ Live data mismatch for song #{} ({} issue(s))",
                manifest.music_id,
                mismatches.len()
            ));
        }
        self.manifest_cross_checked = Some(manifest.session_id.clone());
    }
}
