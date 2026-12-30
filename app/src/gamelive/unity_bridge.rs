//! IPC client + process manager for the external "UmaYuLive" Unity window (Winning Live renderer).
//!
//! The Unity fork lives outside this repository and runs as its own Windows process. It listens
//! on a loopback TCP port and speaks newline-delimited JSON (protocol v1, see `plan/Plan1.md`).
//! This module spawns or attaches to that process from background threads, keeps a 2-second
//! ping heartbeat (three missed windows count as a lost connection), converts Unity events into
//! typed values for the UI, and shuts the child process down when the Live tab or the app
//! closes. Only `std` + `serde_json` are used — no new dependencies.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::gamelive::devtools::{DevOverride, DevWindow};
use crate::gamelive::manifest::LiveManifest;
use crate::gamelive::subtitles::{SubtitleCue, SubtitleFontStyle, SubtitleSource};
use crate::ui_util::ToastKind;

/// Default loopback TCP port for the UmaYu ↔ UmaYuLive IPC (avoids common dev ports).
pub const DEFAULT_PORT: u16 = 49513;
/// How often a connected bridge pings Unity in steady state.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(2);
/// Ping cadence while a load is in flight: Unity's main thread is blocked on asset
/// decryption and shader warmup and cannot answer, so a 2 s ping only queues work it has to
/// chew through once the load finishes.
const LOADING_HEARTBEAT_EVERY: Duration = Duration::from_secs(5);
/// A missed-traffic window this long counts as a lost connection in steady state. Generous on
/// purpose: the Unity window is a heavy renderer whose main thread can stall for seconds while
/// switching scenes; a dead process is caught by the process liveness check, this clock only
/// covers silent hangs.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(30);
/// Missed-traffic window while a load is in flight ([`UnityBridge::loading_since`]). A cold
/// Unity boot plus a 10–18 member `LoadLive` blocks the main thread for 34–45 s on this
/// project's hardware, so the steady-state budget would declare `heartbeat lost` mid-load.
const LOADING_HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(180);
/// How long to keep retrying the TCP connect after spawning Unity (cold boots are slow).
const SPAWN_CONNECT_WINDOW: Duration = Duration::from_secs(180);
/// How long one silent re-attach may keep dialling a child that is known to be alive.
const REATTACH_WINDOW: Duration = Duration::from_secs(10);
/// Silent re-attach attempts allowed after a transient socket failure before the session is
/// declared lost and the manual Retry button takes over.
const MAX_AUTO_RECONNECT_ATTEMPTS: u8 = 3;
/// How far the mini-player may extrapolate the last `evt:state` position with wall-clock
/// while Unity is playing. States arrive every 250 ms, so this never engages during normal
/// playback — it only stops the bar from running away when the Unity main thread stalls
/// (e.g. while it rebuilds the stage) and stops sending updates.
const STATE_EXTRAPOLATION_MAX: Duration = Duration::from_millis(1500);
/// How long to retry when only attaching to an already-running window.
const ATTACH_CONNECT_WINDOW: Duration = Duration::from_secs(4);
/// TCP is up but Unity never said `ready` within this window → give up. Unity replays `ready`
/// only after its main thread returns from the first scene warmup, so this must outlast a cold
/// boot (bounded by [`SPAWN_CONNECT_WINDOW`]).
const HANDSHAKE_WINDOW: Duration = Duration::from_secs(90);
/// Grace period for the child to exit after a `quit` command before it is killed.
const QUIT_GRACE: Duration = Duration::from_secs(6);
/// Grace window after a `set_window_mode` command during which echoed `window_mode`/`window_w`/
/// `window_h` are held off so transient transition frames never overwrite saved windowed bounds.
const WINDOW_MODE_SWITCH_GRACE: Duration = Duration::from_millis(800);
/// Default client window dimensions used when saved `gamelive_window_w`/`gamelive_window_h`
/// values are missing or abnormal.
const DEFAULT_WINDOW_SIZE: (u32, u32) = (1280, 720);

/// Settings keys shared across Live control surfaces (`live_popup`, `live_dock`, `settings_page`).
pub const SETTING_BRIGHTNESS: &str = "gamelive_brightness";
pub const SETTING_SATURATION: &str = "gamelive_saturation";
pub const SETTING_BLOOM: &str = "gamelive_bloom";
pub const SETTING_COLOR_DEPTH: &str = "gamelive_color_depth";
pub const SETTING_WINDOW_MODE: &str = "gamelive_window_mode";
/// MSAA sample count requested for the Live 3D window (`0 | 2 | 4 | 8 | 16`).
pub const SETTING_MSAA: &str = "gamelive_msaa";
/// Optional Live 3D graphics effects: each has an on/off key and a continuous weight key.
/// Every feature defaults to off so the rendered frames stay identical to the JP URP baseline.
pub const SETTING_SMAA_ENABLED: &str = "gamelive_smaa_enabled";
pub const SETTING_SMAA_WEIGHT: &str = "gamelive_smaa_weight";
pub const SETTING_FXAA_ENABLED: &str = "gamelive_fxaa_enabled";
pub const SETTING_FXAA_WEIGHT: &str = "gamelive_fxaa_weight";
pub const SETTING_PLANAR_REFLECTION_ENABLED: &str = "gamelive_planar_reflection_enabled";
pub const SETTING_PLANAR_REFLECTION_WEIGHT: &str = "gamelive_planar_reflection_weight";
pub const SETTING_SSGI_ENABLED: &str = "gamelive_ssgi_enabled";
pub const SETTING_SSGI_WEIGHT: &str = "gamelive_ssgi_weight";
pub const SETTING_SSAO_ENABLED: &str = "gamelive_ssao_enabled";
pub const SETTING_SSAO_WEIGHT: &str = "gamelive_ssao_weight";
/// DevTools Post-Film color/vignette overlay toggle. Off by default, and only reachable while
/// the Live DevTools plug-in is enabled (see [`UnityBridge::configured_dev_postfilm_color`]).
pub const SETTING_DEV_POSTFILM_COLOR: &str = "gamelive_dev_postfilm_color";

/// Calibrated default weights of the optional graphics effects (`0%..100%` sliders and the
/// `↺` reset buttons), matching the Companion's own defaults.
pub const DEFAULT_SMAA_WEIGHT: f32 = 0.75;
pub const DEFAULT_FXAA_WEIGHT: f32 = 0.75;
pub const DEFAULT_PLANAR_REFLECTION_WEIGHT: f32 = 0.45;
pub const DEFAULT_SSGI_WEIGHT: f32 = 0.50;
pub const DEFAULT_SSAO_WEIGHT: f32 = 0.50;
/// MSAA fallback used when `gamelive_msaa` is missing or abnormal — the URP asset's own
/// sample count, so the default rendering is unchanged.
pub const DEFAULT_MSAA: u32 = 4;
/// Upper bound on undrained raw events (see [`UnityBridge::drain_raw_events`]): the race
/// session drains every frame, this only keeps a never-draining live session bounded.
const RAW_EVENT_CAP: usize = 4096;

/// Connection status of the bridge, shown as a badge in the Live tab.
#[derive(Debug, Clone, PartialEq)]
pub enum UnityBridgeStatus {
    /// No session (never started, or already shut down).
    Idle,
    /// Process spawned / socket dialling, waiting for the `ready` handshake.
    Starting,
    /// Handshake complete; commands and events flow both ways.
    Connected,
    /// The session died (window closed, heartbeat lost, spawn failed…). Carries the reason.
    Lost(String),
}

/// `evt:loaded` — the song Unity currently has on stage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnityLoaded {
    pub music_id: i64,
    pub duration_secs: f64,
    pub member_count: i64,
}

/// One object of the live DevTools inventory (`evt:dev_objects`): a stage object, hand-held
/// character prop, special song effect or a character, with its authored visibility windows.
#[derive(Debug, Clone, PartialEq)]
pub struct DevObjectInfo {
    /// Stable object id (stage object name without `(Clone)`, `prop{major}_{minor}@chara{i}@{joint}`
    /// for hand props, `chara{i}` for characters, `song1156_*` for the song specials).
    pub name: String,
    /// `stage` | `chara_prop` | `effect` | `chara`.
    pub kind: String,
    /// Whether Unity reports the object as currently visible on stage.
    pub active: bool,
    /// Authored visibility windows in seconds (`[start, end]`); empty = always/unknown.
    pub windows: Vec<(f64, f64)>,
    /// Whether Unity can render a thumbnail for this object.
    pub has_thumb: bool,
}

/// Which camera drives the Unity window's live render (`set_camera`; Unity owns the camera).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnityCameraMode {
    /// The song's own camera timeline drives the cut (intro, close-ups, wide shots).
    #[default]
    Auto,
    /// Mouse orbit around the stage: drag in the Unity window to rotate, wheel to zoom.
    Free,
    /// A fixed wide shot of the whole stage.
    Stage,
    /// Close-up framing facing the center umamusume with adjustable distance.
    Face,
    /// True first-person eye view from the center umamusume looking outward.
    Fov,
    /// Handheld-style livestream camera circling around the stage.
    Livestream,
}

impl UnityCameraMode {
    /// The wire value of the `set_camera` command and the `camera_mode` event field.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Free => "free",
            Self::Stage => "stage",
            Self::Face => "face",
            Self::Fov => "fov",
            Self::Livestream => "live",
        }
    }

    /// Parses a wire value (from the `camera_mode` field of `evt:state`).
    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "free" => Some(Self::Free),
            "stage" => Some(Self::Stage),
            "face" => Some(Self::Face),
            "fov" => Some(Self::Fov),
            "live" => Some(Self::Livestream),
            _ => None,
        }
    }
}

/// Color filter preset for the live 3D post-processing stage (`set_filter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnityColorFilter {
    #[default]
    None,
    Warm,
    Cool,
    Vivid,
    Pastel,
    Bw,
    Sepia,
    Cinematic,
}

impl UnityColorFilter {
    pub const ALL: [UnityColorFilter; 8] = [
        Self::None,
        Self::Warm,
        Self::Cool,
        Self::Vivid,
        Self::Pastel,
        Self::Bw,
        Self::Sepia,
        Self::Cinematic,
    ];

    /// The wire value of the `set_filter` command and the `color_filter` event field.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Warm => "warm",
            Self::Cool => "cool",
            Self::Vivid => "vivid",
            Self::Pastel => "pastel",
            Self::Bw => "bw",
            Self::Sepia => "sepia",
            Self::Cinematic => "cinematic",
        }
    }

    /// Parses a wire value (from the `color_filter` field of `evt:state`).
    pub fn from_wire(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "warm" => Some(Self::Warm),
            "cool" => Some(Self::Cool),
            "vivid" => Some(Self::Vivid),
            "pastel" => Some(Self::Pastel),
            "bw" => Some(Self::Bw),
            "sepia" => Some(Self::Sepia),
            "cinematic" => Some(Self::Cinematic),
            _ => None,
        }
    }

    /// Localized display label for UI pills and dropdowns.
    pub fn label(self) -> &'static str {
        match self {
            Self::None => t!("Default"),
            Self::Warm => t!("Warm"),
            Self::Cool => t!("Cool"),
            Self::Vivid => t!("Vivid"),
            Self::Pastel => t!("Pastel"),
            Self::Bw => t!("B&W"),
            Self::Sepia => t!("Sepia"),
            Self::Cinematic => t!("Cinematic"),
        }
    }

    /// Localized tooltip description for UI pills and dropdown items.
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::None => t!("Default natural colors"),
            Self::Warm => t!("Warm and sunny tone"),
            Self::Cool => t!("Cool and cinematic blue tone"),
            Self::Vivid => t!("Vibrant and punchy contrast"),
            Self::Pastel => t!("Soft and dreamy pastel tone"),
            Self::Bw => t!("Classic monochrome black and white"),
            Self::Sepia => t!("Nostalgic vintage sepia tone"),
            Self::Cinematic => t!("Teal & orange cinematic tone with subtle vignette"),
        }
    }
}

/// Window display mode for the external UmaYuLive 3D window (`set_window_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnityWindowMode {
    /// Standard window with title bar and borders (default).
    #[default]
    Windowed,
    /// Borderless window covering the entire screen.
    Borderless,
    /// Exclusive full-screen display.
    Fullscreen,
}

impl UnityWindowMode {
    pub const ALL: [Self; 3] = [Self::Windowed, Self::Borderless, Self::Fullscreen];

    /// The wire value of the `set_window_mode` command and the `window_mode` event field.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Windowed => "windowed",
            Self::Borderless => "borderless",
            Self::Fullscreen => "fullscreen",
        }
    }

    /// Parses a wire string from Unity.
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "windowed" => Some(Self::Windowed),
            "borderless" => Some(Self::Borderless),
            "fullscreen" => Some(Self::Fullscreen),
            _ => None,
        }
    }

    /// Compact icon glyph for space-constrained dock controls.
    pub fn icon(self) -> &'static str {
        match self {
            Self::Windowed => "🗔",
            Self::Borderless => "⬜",
            Self::Fullscreen => "⛶",
        }
    }

    /// Localized label matching Settings → Window mode.
    pub fn label(self) -> &'static str {
        match self {
            Self::Windowed => t!("🗔 Windowed"),
            Self::Borderless => t!("⬜ Borderless"),
            Self::Fullscreen => t!("⛶ Fullscreen"),
        }
    }

    /// Localized tooltip matching Settings → Window mode.
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Windowed => t!("Standard window with title bar and borders"),
            Self::Borderless => t!("Borderless window covering the full screen"),
            Self::Fullscreen => t!("Exclusive full-screen display"),
        }
    }
}

/// Render resolution preset for the external UmaYuLive 3D window (`set_resolution`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum UnityResolutionPreset {
    /// Native monitor resolution in Borderless/Fullscreen; `1280×720` default in Windowed.
    #[default]
    Auto,
    Hd720,
    Hd900,
    Fhd1080,
    Qhd1440,
    Uhd4k,
}

struct ResolutionPresetSpec {
    preset: UnityResolutionPreset,
    wire: &'static str,
    dimensions: Option<(u32, u32)>,
    label: &'static str,
    short_label: &'static str,
}

const RESOLUTION_PRESETS: &[ResolutionPresetSpec] = &[
    ResolutionPresetSpec {
        preset: UnityResolutionPreset::Auto,
        wire: "auto",
        dimensions: None,
        label: "Auto",
        short_label: "Auto",
    },
    ResolutionPresetSpec {
        preset: UnityResolutionPreset::Hd720,
        wire: "1280x720",
        dimensions: Some((1280, 720)),
        label: "1280 × 720 — 720p HD",
        short_label: "720p",
    },
    ResolutionPresetSpec {
        preset: UnityResolutionPreset::Hd900,
        wire: "1600x900",
        dimensions: Some((1600, 900)),
        label: "1600 × 900 — 900p HD+",
        short_label: "900p",
    },
    ResolutionPresetSpec {
        preset: UnityResolutionPreset::Fhd1080,
        wire: "1920x1080",
        dimensions: Some((1920, 1080)),
        label: "1920 × 1080 — 1080p Full HD",
        short_label: "1080p",
    },
    ResolutionPresetSpec {
        preset: UnityResolutionPreset::Qhd1440,
        wire: "2560x1440",
        dimensions: Some((2560, 1440)),
        label: "2560 × 1440 — 1440p QHD",
        short_label: "1440p",
    },
    ResolutionPresetSpec {
        preset: UnityResolutionPreset::Uhd4k,
        wire: "3840x2160",
        dimensions: Some((3840, 2160)),
        label: "3840 × 2160 — 4K UHD",
        short_label: "4K",
    },
];

impl UnityResolutionPreset {
    pub const ALL: [Self; 6] = [
        Self::Auto,
        Self::Hd720,
        Self::Hd900,
        Self::Fhd1080,
        Self::Qhd1440,
        Self::Uhd4k,
    ];

    fn spec(self) -> &'static ResolutionPresetSpec {
        RESOLUTION_PRESETS
            .iter()
            .find(|s| s.preset == self)
            .unwrap_or(&RESOLUTION_PRESETS[0])
    }

    /// Setting / CLI wire value (`"auto"`, `"1280x720"`, ...).
    pub fn as_str(self) -> &'static str {
        self.spec().wire
    }

    /// Explicit `(width, height)` for fixed presets, or `None` for `Auto`.
    pub fn dimensions(self) -> Option<(u32, u32)> {
        self.spec().dimensions
    }

    /// Dimensions sent in `set_resolution` (`(0, 0)` for `Auto`).
    pub fn wire_dimensions(self) -> (u32, u32) {
        self.dimensions().unwrap_or((0, 0))
    }

    /// Human-readable label shown in Settings and Live controls.
    pub fn label(self) -> &'static str {
        self.spec().label
    }

    /// Compact label for segmented dock controls (`"Auto"`, `"720p"`, `"900p"`, `"1080p"`, `"1440p"`, `"4K"`).
    pub fn short_label(self) -> &'static str {
        self.spec().short_label
    }

    /// Parses a persisted or CLI resolution string (case-insensitive, trimmed).
    pub fn from_str_opt(s: &str) -> Option<Self> {
        let norm = s.trim().to_ascii_lowercase();
        RESOLUTION_PRESETS
            .iter()
            .find(|spec| spec.wire == norm)
            .map(|spec| spec.preset)
    }

    /// Builds the `set_resolution` IPC command payload for this preset.
    pub fn set_resolution_payload(self) -> Value {
        let (width, height) = self.wire_dimensions();
        json!({
            "cmd": "set_resolution",
            "width": width,
            "height": height,
        })
    }
}

/// The four stage-FX layers the Unity window animates along the song's timeline (`set_fx`).
/// A freshly loaded song always starts with every layer on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnityFxState {
    /// Stage wash/blink spotlights following the song's timeline.
    pub stage: bool,
    /// Audience penlight wall changing colors with the song.
    pub cyalume: bool,
    /// Stage LED monitor screens following the song's monitor timeline.
    pub monitor: bool,
    /// Stage laser show following the song's timeline.
    pub laser: bool,
}

impl UnityFxState {
    /// Every layer on (a freshly loaded song's state).
    pub const ALL_ON: Self = Self {
        stage: true,
        cyalume: true,
        monitor: true,
        laser: true,
    };
}

/// `evt:state` — Unity's playback clock (Unity owns the clock in Unity Live mode).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnityState {
    pub playing: bool,
    pub pos_secs: f64,
    /// The camera mode Unity reports, when this state carries one (protocol extension).
    pub camera: Option<UnityCameraMode>,
    /// Whether Unity reports facial animation as enabled, when this state carries one
    /// (protocol extension).
    pub face: Option<bool>,
    /// Whether Unity reports the stage-lights layer as enabled, when this state carries one
    /// (protocol extension).
    pub stage: Option<bool>,
    /// Whether Unity reports the cyalume (penlight) layer as enabled, when this state carries
    /// one (protocol extension).
    pub cyalume: Option<bool>,
    /// Whether Unity reports the monitor-screens layer as enabled, when this state carries one
    /// (protocol extension).
    pub monitor: Option<bool>,
    /// Whether Unity reports the laser layer as enabled, when this state carries one
    /// (protocol extension).
    pub laser: Option<bool>,
    /// Target framerate reported by Unity (protocol extension).
    pub fps: Option<u32>,
    /// Whether 3D lyrics subtitle display is enabled (protocol extension).
    pub lyrics_enabled: Option<bool>,
    /// Whether the live audio is muted (protocol extension).
    pub muted: Option<bool>,
    /// FOV mode camera distance in meters (protocol extension).
    pub fov_dist: Option<f32>,
    /// Color filter reported by Unity (protocol extension).
    pub color_filter: Option<UnityColorFilter>,
    /// User brightness offset in EV reported by Unity (protocol extension).
    pub brightness: Option<f32>,
    /// User saturation offset reported by Unity (protocol extension).
    pub saturation: Option<f32>,
    /// User bloom rate multiplier reported by Unity (protocol extension).
    pub bloom_rate: Option<f32>,
    /// User color depth offset reported by Unity (protocol extension).
    pub color_depth: Option<f32>,
    /// Window display mode reported by Unity (protocol extension).
    pub window_mode: Option<UnityWindowMode>,
    /// Effective MSAA level reported by Unity (protocol extension; DevTools plug-in).
    pub msaa: Option<u32>,
    /// Whether Unity reports SMAA as enabled (protocol extension; default off).
    pub smaa_enabled: Option<bool>,
    /// SMAA strength reported by Unity (`0..1`, protocol extension).
    pub smaa_weight: Option<f32>,
    /// Whether Unity reports FXAA as enabled (protocol extension; default off).
    pub fxaa_enabled: Option<bool>,
    /// FXAA strength reported by Unity (`0..1`, protocol extension).
    pub fxaa_weight: Option<f32>,
    /// Whether Unity reports planar stage-floor reflection as enabled (protocol extension).
    pub planar_reflection_enabled: Option<bool>,
    /// Planar reflection strength reported by Unity (`0..1`, protocol extension).
    pub planar_reflection_weight: Option<f32>,
    /// Whether Unity reports screen-space GI as enabled (protocol extension).
    pub ssgi_enabled: Option<bool>,
    /// SSGI strength reported by Unity (`0..1`, protocol extension).
    pub ssgi_weight: Option<f32>,
    /// Whether Unity reports SSAO / contact shadows as enabled (protocol extension).
    pub ssao_enabled: Option<bool>,
    /// SSAO / contact shadow strength reported by Unity (`0..1`, protocol extension).
    pub ssao_weight: Option<f32>,
    /// Whether the DevTools Xray mode is enabled (protocol extension).
    pub xray_enabled: Option<bool>,
    /// Whether the DevTools skeleton overlay is enabled (protocol extension).
    pub skeleton_enabled: Option<bool>,
    /// Whether the DevTools Post-Film color/vignette overlay is enabled (protocol extension).
    pub postfilm_color_enabled: Option<bool>,
    /// Window client width reported by Unity in windowed mode (protocol extension).
    pub window_w: Option<u32>,
    /// Window client height reported by Unity in windowed mode (protocol extension).
    pub window_h: Option<u32>,
    /// Effective render backbuffer width reported by Unity across all window modes (protocol extension).
    pub render_w: Option<u32>,
    /// Effective render backbuffer height reported by Unity across all window modes (protocol extension).
    pub render_h: Option<u32>,
    /// Whether a video capture session is running (protocol extension).
    pub recording: Option<bool>,
    /// Whether the capture session stopped capturing and is muxing the final file (protocol extension).
    pub recording_finalizing: Option<bool>,
    /// Captured duration of the running session in seconds, from the audio-clock (protocol extension).
    pub recording_secs: Option<f64>,
    /// Video frames written by the running session (protocol extension).
    pub recording_frames: Option<u64>,
    /// Frames the running session had to drop because the encoder fell behind (protocol extension).
    pub recording_dropped: Option<u64>,
}

/// Live video-recording state: the additive `evt:state` echo fields plus the session transitions
/// Unity reports through `evt:recording_started` / `evt:recording_saved` / `evt:recording_error`.
/// Unity owns the capture clock; this snapshot only mirrors it for the Dock, Pop-up and Toolbar.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UnityRecordingState {
    /// Whether a capture session is running.
    pub active: bool,
    /// Whether the session stopped capturing and is muxing the final file.
    pub finalizing: bool,
    /// Captured duration in seconds of the running session.
    pub elapsed_secs: f64,
    /// Video frames written so far by the running session.
    pub frames: u64,
    /// Frames dropped because the encoder fell behind.
    pub dropped_frames: u64,
    /// Path the running session writes to.
    pub output_path: Option<PathBuf>,
    /// Path of the file the last finished session saved.
    pub last_saved: Option<PathBuf>,
    /// Message of the last recording failure.
    pub last_error: Option<String>,
}

impl UnityRecordingState {
    /// Whether the surfaces must show the recording transport state (running or saving).
    pub fn is_busy(&self) -> bool {
        self.active || self.finalizing
    }

    /// The elapsed capture time as `mm:ss`, for the Dock badge and the Toolbar pill.
    pub fn elapsed_label(&self) -> String {
        let total = self.elapsed_secs.max(0.0) as u64;
        format!("{:02}:{:02}", total / 60, total % 60)
    }

    /// Applies the additive `evt:state` echo fields; a missing field keeps the current value.
    fn apply_echo(&mut self, state: &UnityState) {
        if let Some(active) = state.recording {
            self.active = active;
            if !active && !self.finalizing {
                self.elapsed_secs = 0.0;
                self.frames = 0;
                self.dropped_frames = 0;
            }
        }
        if let Some(finalizing) = state.recording_finalizing {
            self.finalizing = finalizing;
        }
        if let Some(secs) = state.recording_secs {
            self.elapsed_secs = secs.max(0.0);
        }
        if let Some(frames) = state.recording_frames {
            self.frames = frames;
        }
        if let Some(dropped) = state.recording_dropped {
            self.dropped_frames = dropped;
        }
        if !self.active && !self.finalizing {
            self.output_path = None;
        }
    }
}

/// Additive `evt:state` subtitle echo. The seven custom-subtitle fields are strings, so they
/// travel in this side-car instead of inside [`UnityState`], which must stay `Copy`; a missing
/// field is simply absent from the payload and keeps the bridge's current mirror value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UnitySubtitleEcho {
    /// Subtitle source in effect (`game` / `custom`).
    pub source: Option<String>,
    /// Label of the custom track currently rendered (empty for the game track).
    pub track: Option<String>,
    /// Font family in effect on the Unity canvas.
    pub font_family: Option<String>,
    /// Font size on Unity's 800×600 CanvasScaler.
    pub font_size: Option<u32>,
    /// Bold weight flag.
    pub bold: Option<bool>,
    /// Italic slant flag.
    pub italic: Option<bool>,
    /// Text color as `#RRGGBB`.
    pub color: Option<String>,
}

impl UnitySubtitleEcho {
    /// Reads the seven additive keys out of one `evt:state` payload; `None` when the payload
    /// carries none of them, which is how Unity builds that predate custom subtitles answer.
    pub fn from_state(v: &Value) -> Option<Self> {
        const KEYS: [&str; 7] = [
            "subtitle_source",
            "subtitle_track",
            "subtitle_font",
            "subtitle_font_size",
            "subtitle_bold",
            "subtitle_italic",
            "subtitle_color",
        ];
        if !KEYS.iter().any(|key| v.get(*key).is_some()) {
            return None;
        }
        Some(Self {
            source: v
                .get("subtitle_source")
                .and_then(Value::as_str)
                .map(str::to_string),
            track: v
                .get("subtitle_track")
                .and_then(Value::as_str)
                .map(str::to_string),
            font_family: v
                .get("subtitle_font")
                .and_then(Value::as_str)
                .map(str::to_string),
            font_size: v
                .get("subtitle_font_size")
                .and_then(Value::as_u64)
                .map(|size| size as u32),
            bold: v.get("subtitle_bold").and_then(Value::as_bool),
            italic: v.get("subtitle_italic").and_then(Value::as_bool),
            color: v
                .get("subtitle_color")
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }
}

/// Parsed `evt` messages from Unity (protocol v1); unknown events are kept raw for forward compat.
#[derive(Debug, Clone)]
pub enum UnityEvt {
    Ready {
        version: String,
    },
    Pong {
        id: i64,
    },
    /// `evt:ack` — Unity finished applying one command (protocol extension).
    Ack {
        cmd_id: i64,
        ok: bool,
        error: Option<String>,
    },
    Loaded(UnityLoaded),
    /// `evt:manifest` — schema-v1 description of the song Unity just loaded, emitted before any
    /// prop or extra prefab is instantiated.
    Manifest(LiveManifest),
    State(UnityState),
    ScreenshotSaved {
        path: String,
    },
    /// `evt:report_saved` — Unity wrote a bug report (recent trace, live state and object
    /// inventory) to this path.
    ReportSaved {
        path: String,
    },
    /// `evt:dev_objects` — the live DevTools inventory of the loaded song.
    DevObjects {
        music_id: i64,
        objects: Vec<DevObjectInfo>,
    },
    /// `evt:dev_thumb` — one object thumbnail; an empty `png_b64` means no thumbnail.
    DevThumb {
        name: String,
        png_b64: String,
    },
    /// `evt:recording_started` — the capture engine accepted a `record_start` and is recording.
    RecordingStarted {
        session_id: String,
        path: String,
        width: u32,
        height: u32,
        fps: u32,
        encoder: String,
    },
    /// `evt:recording_saved` — the session finished and muxed its final file.
    RecordingSaved {
        path: String,
        duration_secs: f64,
        size_bytes: u64,
        width: u32,
        height: u32,
        fps: u32,
        encoder: String,
    },
    /// `evt:recording_error` — the capture session, or its final mux, failed.
    RecordingError {
        code: String,
        msg: String,
    },
    /// `evt:fonts` — the font families the Unity window can render: the families it bundles
    /// and, when it reports them, the OS families installed on this PC.
    Fonts {
        builtin: Vec<String>,
        system: Vec<String>,
    },
    /// `evt:shortcut` — a keyboard shortcut pressed in the 3D window that the app must carry
    /// out itself (Unity cannot start a recording: the parameters live in the app).
    Shortcut {
        key: String,
    },
    Error {
        id: Option<i64>,
        code: String,
        msg: String,
    },
    Exited,
    Other(Value),
}

/// One-line user-facing session transitions, surfaced as toasts by the UI layer.
#[derive(Debug, Clone)]
pub enum UnityNotice {
    Connected,
    Lost(String),
    Exited,
    ConnectFailed(String),
    Error {
        code: String,
        msg: String,
    },
    ScreenshotSaved(String),
    /// A recording finished; carries the final file, its size and its duration.
    RecordingSaved {
        path: String,
        size_bytes: u64,
        duration_secs: f64,
    },
    /// A recording failed; carries the machine-readable code and the reason.
    RecordingError {
        code: String,
        msg: String,
    },
}

impl UnityNotice {
    /// The toast text (translated here) and its kind.
    pub fn toast(&self) -> (String, ToastKind) {
        match self {
            UnityNotice::Connected => (
                t!("🟢 Unity Live connected").to_string(),
                ToastKind::Success,
            ),
            UnityNotice::Exited => (t!("Unity Live window closed.").to_string(), ToastKind::Info),
            UnityNotice::Lost(reason) => (
                tf!("🔴 Unity Live connection lost: {}", reason),
                ToastKind::Error,
            ),
            UnityNotice::ConnectFailed(reason) => (
                tf!("🔴 Unity Live didn't respond: {}", reason),
                ToastKind::Error,
            ),
            UnityNotice::Error { code, msg } => {
                (tf!("Unity Live error {0}: {1}", code, msg), ToastKind::Warn)
            }
            UnityNotice::ScreenshotSaved(path) => {
                let name = std::path::Path::new(path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                (tf!("📸 Screenshot saved: {}", name), ToastKind::Success)
            }
            UnityNotice::RecordingSaved {
                path,
                size_bytes,
                duration_secs,
            } => {
                let name = std::path::Path::new(path)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy();
                let size = crate::gamelive::format_byte_size(*size_bytes);
                (
                    tf!(
                        "🎬 Recording saved: {} ({} · {}s)",
                        name,
                        size,
                        *duration_secs as u64
                    ),
                    ToastKind::Success,
                )
            }
            UnityNotice::RecordingError { code, msg } => (
                tf!("🎬 Recording failed ({0}): {1}", code, msg),
                ToastKind::Error,
            ),
        }
    }
}

/// Messages from the background socket threads to the UI-side bridge.
enum ThreadEvt {
    /// The TCP connection was established.
    SocketUp,
    /// One parsed JSON event from Unity.
    Line(ParsedEvt),
    /// The socket closed or errored.
    SocketDown(String),
    /// The connect retries ran out.
    ConnectFailed(String),
}

/// One parsed `evt` line plus the session id it carries (protocol extension). Events emitted by
/// older Unity builds have no `session_id`; those are accepted as-is.
struct ParsedEvt {
    session_id: Option<String>,
    evt: UnityEvt,
    /// Additive subtitle fields of an `evt:state` line, side-carred out of [`UnityState`] so it
    /// can stay `Copy`; `None` for every other event.
    subtitle: Option<UnitySubtitleEcho>,
}

/// Launch parameters for the Unity window; every field is typed so the child command line is
/// assembled by [`UnityBridge::spawn`] itself, one argv token at a time (never a shell string).
pub struct UnityLaunch {
    /// Existing `UmaYuLive.exe` the user configured in Settings.
    pub exe: String,
    /// Loopback TCP port for the IPC protocol.
    pub port: u16,
    /// Game `Persistent` directory passed as `--data-path` (empty = Unity uses its own Config).
    pub data_path: String,
    /// `"Global"` or `"Jp"` — which game database the window should read.
    pub region: &'static str,
    /// Selected song passed as `--music-id` for the auto-boot.
    pub music_id: Option<i32>,
    /// Stage lineup passed as `--lineup` (`chara:dress:head,…`) so the boot load already
    /// builds the exact members instead of the random auto-fill.
    pub lineup: Option<String>,
    /// Window display mode passed as `--window-mode` (`windowed`, `borderless`, `fullscreen`).
    pub window_mode: Option<UnityWindowMode>,
    /// Saved window client dimensions passed as `--window-size WxH` (None = Unity default).
    pub window_size: Option<(u32, u32)>,
    /// Render resolution preset passed as `--resolution` (`None` = configured setting).
    pub resolution: Option<UnityResolutionPreset>,
    /// MSAA sample count passed as `--msaa` (0 = off, 2/4/8/16; 16 clamps to 8 in Unity).
    pub msaa: u32,
}

/// UI-side client for the UmaYuLive Unity process: spawn/attach, command sink, event pump,
/// heartbeat and child-process lifecycle. Poll it once per frame.
pub struct UnityBridge {
    status: UnityBridgeStatus,
    child: Option<Child>,
    next_id: u64,
    tx_writer: Option<Sender<String>>,
    rx_evt: Receiver<ThreadEvt>,
    socket_up_at: Option<Instant>,
    /// Port of the current session, kept so a transient socket failure can dial again without
    /// the caller re-declaring its launch parameters.
    last_port: u16,
    /// When the current load started — a `spawn()` cold boot, a queued `load_song` or a
    /// `race_load`; `None` in steady state. Selects the loading timeout budgets above.
    loading_since: Option<Instant>,
    /// Silent re-attach attempts made since the last successful `ready`/`loaded`.
    auto_reconnect_attempts: u8,
    /// A silent re-attach is dialling; the status stays `Starting` so the Live control
    /// surfaces stay armed instead of closing mid-load.
    reconnecting: bool,
    last_recv: Instant,
    last_ping: Instant,
    notice: Option<UnityNotice>,
    /// Commands sent while the handshake is still pending; flushed in order once Unity says
    /// `ready`, so callers may queue `set_lineup`/`load_song` immediately after connecting.
    pending: Vec<Value>,
    /// Latest `evt:loaded` (for badges and the mini-player).
    pub last_loaded: Option<UnityLoaded>,
    /// Latest `evt:manifest` of the loaded song; cleared when a different song loads or the
    /// session ends. Unity emits the manifest before `evt:loaded`, so it is only dropped when
    /// the newly loaded song does not match the manifest's `music_id`.
    pub last_manifest: Option<LiveManifest>,
    /// Load session Unity reported on its latest `manifest`/`loaded` event. Events carrying a
    /// different session id are stale (a previous song load) and are ignored — unless
    /// [`Self::own_protocol`] is on, because a session that speaks its own protocol owns every
    /// id on the socket and Unity stamps its `evt:ack` with the Live session id, not the
    /// caller's.
    active_session_id: Option<String>,
    /// Set by a bridge user that speaks its own protocol on this socket (the Race 3D session).
    /// It turns the Live session-id filter off, so `evt:race_ready` / `evt:race_trace_ack` /
    /// `evt:race_state` reach the caller and only the session filter in that caller applies.
    /// The Live path never sets it, so Live behaviour is unchanged.
    own_protocol: bool,
    /// Song and lineup of the latest load request, used to make `load_song` idempotent.
    load_key: Option<(i64, String)>,
    /// JSON of the slots last pushed through `set_lineup`; part of [`Self::load_key`].
    sent_lineup: String,
    /// Latest `evt:state` (for badges and the mini-player).
    pub last_state: Option<UnityState>,
    /// When [`Self::last_state`] arrived, for the mini-player's light clock extrapolation.
    last_state_at: Option<Instant>,
    /// Camera mode currently in effect: the last one sent or echoed by Unity (`camera_mode`).
    camera: UnityCameraMode,
    /// Whether facial animation/lipsync is on: the last value sent or echoed by Unity
    /// (`face_enabled`). A freshly loaded song always starts with faces on.
    face: bool,
    /// Stage-FX layers currently in effect: the last values sent or echoed by Unity
    /// (`stage_enabled` etc.). A freshly loaded song always starts with every layer on.
    fx: UnityFxState,
    /// Target framerate for the Unity window (30 / 60 / 120 FPS).
    pub fps: u32,
    /// Whether 3D lyrics subtitles are displayed on the live stage.
    pub lyrics_enabled: bool,
    /// Whether the live audio is muted: the last value sent or echoed by Unity
    /// (`muted`). Mute is a session toggle, not a saved preference.
    muted: bool,
    /// Camera distance from the center umamusume's face in FOV mode (meters).
    pub fov_dist: f32,
    /// Active post-processing color filter preset.
    pub color_filter: UnityColorFilter,
    /// User brightness offset in EV (−1…+1) layered on top of the color filter preset.
    pub brightness: f32,
    /// User saturation offset (−100…+100) layered on top of the color filter preset.
    pub saturation: f32,
    /// User bloom rate multiplier (0.0…2.0, default 1.0) scaling stage glow effects.
    pub bloom_rate: f32,
    /// User color depth offset (−100…+100) controlling scene contrast and depth.
    pub color_depth: f32,
    /// Window display mode currently in effect.
    pub window_mode: UnityWindowMode,
    /// Render resolution preset currently configured/active.
    pub resolution: UnityResolutionPreset,
    /// Latest effective render dimensions `(width, height)` reported by Unity.
    pub render_size: Option<(u32, u32)>,
    /// MSAA level requested for the Unity window (0 = off, 2/4/8/16): the last value sent
    /// or echoed by Unity (`msaa` on `evt:state` reports the effective level, clamped to 8).
    pub msaa: u32,
    /// Last non-zero MSAA level, restored when the MSAA toggle is switched back on. Session
    /// scoped: derived from `gamelive_msaa` when it is non-zero, otherwise [`DEFAULT_MSAA`].
    msaa_last_nonzero: u32,
    /// Whether morphological SMAA is enabled (default off; `smaa_enabled` echo).
    pub smaa_enabled: bool,
    /// SMAA strength `0..1` (default [`DEFAULT_SMAA_WEIGHT`]; `smaa_weight` echo).
    pub smaa_weight: f32,
    /// Whether FXAA is enabled (default off; `fxaa_enabled` echo).
    pub fxaa_enabled: bool,
    /// FXAA strength `0..1` (default [`DEFAULT_FXAA_WEIGHT`]; `fxaa_weight` echo).
    pub fxaa_weight: f32,
    /// Whether planar stage-floor reflection is enabled (default off).
    pub planar_reflection_enabled: bool,
    /// Planar reflection strength `0..1` (default [`DEFAULT_PLANAR_REFLECTION_WEIGHT`]).
    pub planar_reflection_weight: f32,
    /// Whether screen-space GI is enabled (default off).
    pub ssgi_enabled: bool,
    /// SSGI strength `0..1` (default [`DEFAULT_SSGI_WEIGHT`]).
    pub ssgi_weight: f32,
    /// Whether SSAO / contact shadows are enabled (default off).
    pub ssao_enabled: bool,
    /// SSAO / contact-shadow strength `0..1` (default [`DEFAULT_SSAO_WEIGHT`]).
    pub ssao_weight: f32,
    /// Path of the latest screenshot saved by Unity (`evt:screenshot_saved`).
    pub last_screenshot: Option<PathBuf>,
    /// Path of the latest bug report Unity wrote (`evt:report_saved`).
    pub last_report: Option<PathBuf>,
    /// Live video-recording state mirrored from Unity's echo fields and recording events.
    pub recording: UnityRecordingState,
    /// A "start / stop recording" request from the 3D window's F9 shortcut, waiting for the app
    /// to carry it out (`evt:shortcut`).
    pub record_toggle_requested: bool,
    /// Subtitle source currently in effect: the last one sent or echoed by Unity
    /// (`subtitle_source`).
    pub subtitle_source: SubtitleSource,
    /// Label of the custom subtitle track currently rendered; empty for the game track.
    pub subtitle_track: String,
    /// Font style currently in effect on the live stage: the last one sent or echoed by Unity
    /// (`subtitle_*`).
    pub subtitle_style: SubtitleFontStyle,
    /// Font families `UmaYuLive` bundles, as reported by `evt:fonts`.
    pub builtin_fonts: Vec<String>,
    /// OS font families Unity found installed on this PC, as reported by `evt:fonts`.
    pub system_fonts: Vec<String>,
    /// Whether `get_fonts` was already sent this session, so the discovery happens once.
    pub fonts_requested: bool,
    /// Latest additive subtitle echo carried by `evt:state`, kept whole for the subtitle controls.
    pub subtitle_echo: Option<UnitySubtitleEcho>,
    /// DevTools inventory of the loaded song (`evt:dev_objects`); cleared when a new song
    /// loads or the session ends.
    pub dev_objects: Vec<DevObjectInfo>,
    /// Pending `dev_thumb` payloads keyed by object name, waiting for the DevTools UI to
    /// decode them into textures (consumed by the DevTools plug-in).
    pub dev_thumbs: HashMap<String, String>,
    /// DevTools echo state: effective MSAA level (protocol extension).
    pub msaa_effective: Option<u32>,
    /// DevTools echo state: whether Xray mode is on.
    pub xray_enabled: bool,
    /// DevTools echo state: whether the skeleton overlay is on.
    pub skeleton_enabled: bool,
    /// DevTools echo state: whether the Post-Film color/vignette overlay is on.
    pub postfilm_color_enabled: bool,
    /// Whether a `dev_get_objects` request is in flight (avoids per-frame resends).
    pub dev_objects_requested: bool,
    /// Last window client dimensions saved to settings (avoids redundant disk writes).
    last_saved_window_size: Option<(u32, u32)>,
    /// Deadline until which an in-flight `set_window_mode` transition suppresses saving
    /// `window_w`/`window_h` or reverting `self.window_mode` from stale `evt:state` echoes.
    window_mode_switch_until: Option<Instant>,
    /// Window mode passed on the most recent `spawn()` (`--window-mode`), used to avoid
    /// redundantly re-sending `set_window_mode` on initial `evt:loaded` before first `evt:state`.
    last_launched_window_mode: Option<UnityWindowMode>,
    /// Raw JSON of events the typed layer has no consumer for (`evt:ack`, `evt:error` and any
    /// forward-compatible event), for a session that speaks its own protocol — the Race 3D
    /// session (`crate::race3d`). The Live path never drains it, which is harmless: it only
    /// receives ack/error lines there and the buffer is capped by [`RAW_EVENT_CAP`].
    raw_events: Vec<Value>,
}

impl Default for UnityBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl UnityBridge {
    pub fn new() -> Self {
        let (_, rx) = channel::<ThreadEvt>();
        Self {
            status: UnityBridgeStatus::Idle,
            child: None,
            next_id: 1,
            tx_writer: None,
            rx_evt: rx,
            socket_up_at: None,
            last_port: DEFAULT_PORT,
            loading_since: None,
            auto_reconnect_attempts: 0,
            reconnecting: false,
            last_recv: Instant::now(),
            last_ping: Instant::now(),
            notice: None,
            pending: Vec::new(),
            last_loaded: None,
            last_manifest: None,
            active_session_id: None,
            own_protocol: false,
            load_key: None,
            sent_lineup: String::new(),
            last_state: None,
            last_state_at: None,
            camera: Self::configured_camera_mode(),
            face: Self::configured_face(),
            fx: Self::configured_fx(),
            fps: 60,
            lyrics_enabled: true,
            muted: false,
            fov_dist: 0.75,
            color_filter: Self::configured_color_filter(),
            brightness: Self::configured_brightness(),
            saturation: Self::configured_saturation(),
            bloom_rate: Self::configured_bloom_rate(),
            color_depth: Self::configured_color_depth(),
            window_mode: Self::configured_window_mode(),
            resolution: Self::configured_resolution(),
            render_size: None,
            msaa: Self::configured_msaa(),
            msaa_last_nonzero: Self::configured_msaa_last_nonzero(),
            smaa_enabled: Self::configured_smaa_enabled(),
            smaa_weight: Self::configured_smaa_weight(),
            fxaa_enabled: Self::configured_fxaa_enabled(),
            fxaa_weight: Self::configured_fxaa_weight(),
            planar_reflection_enabled: Self::configured_planar_reflection_enabled(),
            planar_reflection_weight: Self::configured_planar_reflection_weight(),
            ssgi_enabled: Self::configured_ssgi_enabled(),
            ssgi_weight: Self::configured_ssgi_weight(),
            ssao_enabled: Self::configured_ssao_enabled(),
            ssao_weight: Self::configured_ssao_weight(),
            last_screenshot: None,
            last_report: None,
            recording: UnityRecordingState::default(),
            record_toggle_requested: false,
            subtitle_source: SubtitleSource::Game,
            subtitle_track: String::new(),
            subtitle_style: SubtitleFontStyle::default(),
            builtin_fonts: Vec::new(),
            system_fonts: Vec::new(),
            fonts_requested: false,
            subtitle_echo: None,
            dev_objects: Vec::new(),
            dev_thumbs: HashMap::new(),
            msaa_effective: None,
            xray_enabled: false,
            skeleton_enabled: false,
            postfilm_color_enabled: Self::configured_dev_postfilm_color(),
            dev_objects_requested: false,
            last_saved_window_size: Self::configured_window_size(),
            window_mode_switch_until: None,
            last_launched_window_mode: None,
            raw_events: Vec::new(),
        }
    }

    /// The IPC port from settings (`gamelive_unity_port`, default [`DEFAULT_PORT`]).
    pub fn configured_port() -> u16 {
        crate::settings::get("gamelive_unity_port")
            .and_then(|v| v.as_u64())
            .map(|v| v.clamp(1024, 65535) as u16)
            .unwrap_or(DEFAULT_PORT)
    }

    /// Whether the spawned Unity process should trace camera decisions (`gamelive_trace_camera`,
    /// default off). The key lives in `settings.json` only — no UI — and maps to the
    /// `UMAYU_TRACE_CAMERA=1` environment variable read by `LiveTimelineControl`.
    pub fn configured_trace_camera() -> bool {
        crate::settings::get("gamelive_trace_camera")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// Whether the spawned Unity process should trace FX layer decisions (`gamelive_trace_fx`,
    /// default off). The key lives in `settings.json` only — no UI — and maps to the
    /// `UMAYU_TRACE_FX=1` environment variable read by `Director`.
    pub fn configured_trace_fx() -> bool {
        crate::settings::get("gamelive_trace_fx")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// Spawns the Unity window and starts dialling its IPC port. The executable must be an
    /// existing file; the command line is a fixed `--flag value` argv list built here from
    /// typed fields via the crate's shared hidden-console launcher — no shell involved.
    pub fn spawn(&mut self, launch: &UnityLaunch) -> Result<(), String> {
        let exe = Path::new(launch.exe.trim());
        if !exe.is_file() {
            return Err(format!("file not found: {}", exe.display()));
        }
        self.kill_child();
        crate::gamelive::sync_unity_shared_config_from_settings();
        let mut command = crate::ask_opencode::command(exe);
        crate::ai_security::strip_sensitive_env(&mut command);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        command
            .arg("--port")
            .arg(launch.port.to_string())
            .arg("--region")
            .arg(launch.region);
        if !launch.data_path.is_empty() {
            command.arg("--data-path").arg(launch.data_path.trim());
        }
        if let Some(music_id) = launch.music_id {
            command.arg("--music-id").arg(music_id.to_string());
        }
        if let Some(lineup) = launch.lineup.as_deref().filter(|s| !s.trim().is_empty()) {
            command.arg("--lineup").arg(lineup);
        }
        let window_mode = launch
            .window_mode
            .unwrap_or_else(Self::configured_window_mode);
        let resolution = launch
            .resolution
            .unwrap_or_else(Self::configured_resolution);
        let launch_window_size = resolution.dimensions().or(launch.window_size);
        command.arg("--window-mode").arg(window_mode.as_str());
        if let Some((w, h)) = launch_window_size {
            command.arg("--window-size").arg(format!("{}x{}", w, h));
        }
        command.arg("--resolution").arg(resolution.as_str());
        command.arg("--msaa").arg(launch.msaa.to_string());
        self.append_graphics_args(&mut command);
        if Self::configured_trace_camera() {
            command.env("UMAYU_TRACE_CAMERA", "1");
        }
        if Self::configured_trace_fx() {
            command.env("UMAYU_TRACE_FX", "1");
        }
        let child = command.spawn().map_err(|e| e.to_string())?;
        // Hand the freshly spawned player the right to take the foreground: Unity reveals its
        // window from that background process once the preload finishes, and Windows would
        // otherwise deny the activation and leave it buried behind us.
        crate::win32::allow_set_foreground(child.id());
        self.child = Some(child);
        self.connect(launch.port, SPAWN_CONNECT_WINDOW);
        self.last_port = launch.port;
        // Cold boot: Unity reads the catalog and builds the first stage before it replays
        // `ready`, so the loading budget must be the one in force from here on.
        self.loading_since = Some(Instant::now());
        self.last_launched_window_mode = Some(window_mode);
        Ok(())
    }

    /// Appends the anti-aliasing and lighting-FX launch flags whose values differ from their
    /// defaults, so a freshly spawned player starts on the user's saved tuning before the first
    /// `evt:loaded` re-apply. Defaults are omitted to keep the command line short.
    fn append_graphics_args(&self, command: &mut std::process::Command) {
        let (smaa_on, fxaa_on) = (self.smaa_enabled, self.fxaa_enabled);
        let (planar_on, ssgi_on, ssao_on) = (
            self.planar_reflection_enabled,
            self.ssgi_enabled,
            self.ssao_enabled,
        );
        if smaa_on {
            command.arg("--smaa-enabled").arg("1");
        }
        if (self.smaa_weight - DEFAULT_SMAA_WEIGHT).abs() > f32::EPSILON {
            command
                .arg("--smaa-weight")
                .arg(self.smaa_weight.to_string());
        }
        if fxaa_on {
            command.arg("--fxaa-enabled").arg("1");
        }
        if (self.fxaa_weight - DEFAULT_FXAA_WEIGHT).abs() > f32::EPSILON {
            command
                .arg("--fxaa-weight")
                .arg(self.fxaa_weight.to_string());
        }
        if planar_on {
            command.arg("--planar-reflection-enabled").arg("1");
        }
        if (self.planar_reflection_weight - DEFAULT_PLANAR_REFLECTION_WEIGHT).abs() > f32::EPSILON {
            command
                .arg("--planar-reflection-weight")
                .arg(self.planar_reflection_weight.to_string());
        }
        if ssgi_on {
            command.arg("--ssgi-enabled").arg("1");
        }
        if (self.ssgi_weight - DEFAULT_SSGI_WEIGHT).abs() > f32::EPSILON {
            command
                .arg("--ssgi-weight")
                .arg(self.ssgi_weight.to_string());
        }
        if ssao_on {
            command.arg("--ssao-enabled").arg("1");
        }
        if (self.ssao_weight - DEFAULT_SSAO_WEIGHT).abs() > f32::EPSILON {
            command
                .arg("--ssao-weight")
                .arg(self.ssao_weight.to_string());
        }
        // The Post-Film overlay stays off by default: the flag is only passed when the DevTools
        // toggle is both reachable (plug-in enabled) and on.
        if crate::gamelive::devtools::devtools_enabled() && self.postfilm_color_enabled {
            command.arg("--postfilm-color-enabled").arg("1");
        }
    }

    /// Attaches to an already-running Unity window on `port` without spawning anything.
    pub fn connect_existing(&mut self, port: u16) {
        self.connect(port, ATTACH_CONNECT_WINDOW);
        self.last_port = port;
    }

    /// Declares that the caller speaks its own protocol on this socket, so the Live session-id
    /// filter stops applying and every event reaches [`Self::drain_raw_events`]. Only the Race 3D
    /// session sets this; the Live path keeps the filter.
    pub fn set_own_protocol(&mut self, own: bool) {
        self.own_protocol = own;
    }

    /// Whether the handshake succeeded and the session is live.
    pub fn is_connected(&self) -> bool {
        matches!(self.status, UnityBridgeStatus::Connected)
    }

    /// Whether the Unity bridge is active (either starting, connecting, or connected).
    pub fn is_active(&self) -> bool {
        matches!(
            self.status,
            UnityBridgeStatus::Starting | UnityBridgeStatus::Connected
        )
    }

    /// Whether a silent re-attach is running after a transient socket failure. The session
    /// stays active while it lasts, so the control surfaces hold and show a calm status
    /// instead of disarming.
    pub fn is_reconnecting(&self) -> bool {
        self.reconnecting
    }

    /// A snapshot of the connection status (for the Live tab badge).
    pub fn status(&self) -> UnityBridgeStatus {
        self.status.clone()
    }

    /// Whether the spawned Unity process is still running.
    pub fn child_is_alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// The OS process id of the spawned UmaYuLive window, if UmaYu spawned it. `None` in
    /// attach mode (the process belongs to someone else) or after a manual kill.
    pub fn child_pid(&self) -> Option<u32> {
        self.child.as_ref().map(|c| c.id())
    }

    /// Best-estimate playback clock for the mini-player: the last `evt:state` position,
    /// lightly advanced by wall-clock while Unity is playing (Unity owns the clock). Every
    /// incoming `evt:state` snaps the estimate back to Unity's own value, so the skew never
    /// accumulates, and it is clamped to the loaded song's duration when known. `None`
    /// before the first `evt:state` arrives.
    pub fn display_state(&self) -> Option<UnityState> {
        let state = self.last_state?;
        let dur = self.last_loaded.map_or(0.0, |l| l.duration_secs);
        let pos = if state.playing {
            let age = self
                .last_state_at
                .map_or(0.0, |at| at.elapsed().as_secs_f64())
                .min(STATE_EXTRAPOLATION_MAX.as_secs_f64());
            state.pos_secs + age
        } else {
            state.pos_secs
        };
        Some(UnityState {
            playing: state.playing,
            pos_secs: if dur > 0.0 {
                pos.clamp(0.0, dur)
            } else {
                pos.max(0.0)
            },
            camera: state.camera,
            face: state.face,
            stage: state.stage,
            cyalume: state.cyalume,
            monitor: state.monitor,
            laser: state.laser,
            fps: state.fps.or(Some(self.fps)),
            lyrics_enabled: state.lyrics_enabled.or(Some(self.lyrics_enabled)),
            muted: state.muted.or(Some(self.muted)),
            fov_dist: state.fov_dist.or(Some(self.fov_dist)),
            color_filter: state.color_filter.or(Some(self.color_filter)),
            brightness: state.brightness.or(Some(self.brightness)),
            saturation: state.saturation.or(Some(self.saturation)),
            bloom_rate: state.bloom_rate.or(Some(self.bloom_rate)),
            color_depth: state.color_depth.or(Some(self.color_depth)),
            window_mode: state.window_mode.or(Some(self.window_mode)),
            msaa: state.msaa.or(self.msaa_effective),
            smaa_enabled: state.smaa_enabled.or(Some(self.smaa_enabled)),
            smaa_weight: state.smaa_weight.or(Some(self.smaa_weight)),
            fxaa_enabled: state.fxaa_enabled.or(Some(self.fxaa_enabled)),
            fxaa_weight: state.fxaa_weight.or(Some(self.fxaa_weight)),
            planar_reflection_enabled: state
                .planar_reflection_enabled
                .or(Some(self.planar_reflection_enabled)),
            planar_reflection_weight: state
                .planar_reflection_weight
                .or(Some(self.planar_reflection_weight)),
            ssgi_enabled: state.ssgi_enabled.or(Some(self.ssgi_enabled)),
            ssgi_weight: state.ssgi_weight.or(Some(self.ssgi_weight)),
            ssao_enabled: state.ssao_enabled.or(Some(self.ssao_enabled)),
            ssao_weight: state.ssao_weight.or(Some(self.ssao_weight)),
            xray_enabled: state.xray_enabled.or(Some(self.xray_enabled)),
            skeleton_enabled: state.skeleton_enabled.or(Some(self.skeleton_enabled)),
            postfilm_color_enabled: state
                .postfilm_color_enabled
                .or(Some(self.postfilm_color_enabled)),
            window_w: state.window_w,
            window_h: state.window_h,
            render_w: state.render_w,
            render_h: state.render_h,
            recording: state.recording,
            recording_finalizing: state.recording_finalizing,
            recording_secs: state.recording_secs,
            recording_frames: state.recording_frames,
            recording_dropped: state.recording_dropped,
        })
    }

    /// The camera mode currently in effect: the last one sent by UmaYu or echoed back by
    /// Unity (`camera_mode` on `evt:state`). A freshly loaded song always starts in auto.
    pub fn camera(&self) -> UnityCameraMode {
        self.camera
    }

    /// Sets the camera mode locally without IPC, so headless layout tests can render the
    /// Face Cam row without a running Unity session.
    #[cfg(test)]
    pub(crate) fn set_camera_for_test(&mut self, mode: UnityCameraMode) {
        self.camera = mode;
    }

    /// Sends the `set_camera` command (`mode` = auto/free/stage). The local mode updates
    /// optimistically on success; Unity's `camera_mode` echo corrects it if they ever differ.
    pub fn send_camera(&mut self, mode: UnityCameraMode) -> bool {
        let sent = self.send(json!({ "cmd": "set_camera", "mode": mode.as_str() }));
        if sent {
            self.camera = mode;
            crate::settings::set(
                "gamelive_camera_mode",
                serde_json::Value::String(mode.as_str().to_string()),
            );
        }
        sent
    }

    /// The camera mode from settings (`gamelive_camera_mode`, default [`UnityCameraMode::Auto`]).
    pub fn configured_camera_mode() -> UnityCameraMode {
        crate::settings::get("gamelive_camera_mode")
            .and_then(|v| v.as_str().and_then(UnityCameraMode::from_wire))
            .unwrap_or(UnityCameraMode::Auto)
    }

    /// Whether facial animation/lipsync is currently on (the 😊 toggle): the last value sent
    /// by UmaYu or echoed back by Unity (`face_enabled` on `evt:state`). A freshly loaded
    /// song always starts with faces on.
    pub fn face(&self) -> bool {
        self.face
    }

    /// Sends the `set_fx` command toggling facial animation + lipsync in the Unity window
    /// (off holds every face at its neutral pose). The local flag updates optimistically on
    /// success; Unity's `face_enabled` echo corrects it if they ever differ.
    pub fn send_fx_face(&mut self, enabled: bool) -> bool {
        let sent = self.send(json!({ "cmd": "set_fx", "face": enabled }));
        if sent {
            self.face = enabled;
            crate::settings::set("gamelive_face", serde_json::Value::Bool(enabled));
        }
        sent
    }

    /// The facial animation toggle from settings (`gamelive_face`, default true).
    pub fn configured_face() -> bool {
        crate::settings::get("gamelive_face")
            .and_then(|v| v.as_bool())
            .unwrap_or(true)
    }

    /// The stage-FX layers currently in effect (the 🔦/📺/⚡/💡 toggles): the last values sent
    /// by UmaYu or echoed back by Unity (`stage_enabled` etc. on `evt:state`). A freshly loaded
    /// song starts with every layer on.
    pub fn fx(&self) -> UnityFxState {
        self.fx
    }

    /// Sends the `set_fx` command setting all four stage-FX layers at once (stage lights,
    /// cyalume penlights, monitor screens, lasers). The local state updates optimistically on
    /// success; Unity's `*_enabled` echoes correct it if they ever differ.
    pub fn send_fx(&mut self, fx: UnityFxState) -> bool {
        let sent = self.send(json!({
            "cmd": "set_fx",
            "stage": fx.stage,
            "cyalume": fx.cyalume,
            "monitor": fx.monitor,
            "laser": fx.laser,
        }));
        if sent {
            self.fx = fx;
            crate::settings::set("gamelive_fx_stage", serde_json::Value::Bool(fx.stage));
            crate::settings::set("gamelive_fx_cyalume", serde_json::Value::Bool(fx.cyalume));
            crate::settings::set("gamelive_fx_monitor", serde_json::Value::Bool(fx.monitor));
            crate::settings::set("gamelive_fx_laser", serde_json::Value::Bool(fx.laser));
        }
        sent
    }

    /// The stage-FX layers from settings (`gamelive_fx_*`, all default true).
    pub fn configured_fx() -> UnityFxState {
        UnityFxState {
            stage: crate::settings::get("gamelive_fx_stage")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            cyalume: crate::settings::get("gamelive_fx_cyalume")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            monitor: crate::settings::get("gamelive_fx_monitor")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            laser: crate::settings::get("gamelive_fx_laser")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
        }
    }

    /// Sets the target framerate (30 / 60 / 120 FPS) for the Unity window.
    pub fn set_fps(&mut self, fps: u32) -> bool {
        self.fps = fps;
        self.send(json!({ "cmd": "set_fps", "fps": fps }))
    }

    /// Toggles 3D karaoke lyrics subtitles on the live stage.
    pub fn set_lyrics(&mut self, enabled: bool) -> bool {
        self.lyrics_enabled = enabled;
        self.send(json!({ "cmd": "set_lyrics", "enabled": enabled }))
    }

    /// Requests the font families the Unity window can render (`get_fonts`); Unity answers
    /// `evt:fonts`, which fills [`Self::builtin_fonts`] and [`Self::system_fonts`].
    pub fn send_get_fonts(&mut self) -> bool {
        let sent = self.send(json!({ "cmd": "get_fonts" }));
        if sent {
            self.fonts_requested = true;
        }
        sent
    }

    /// Pushes the cue list the live stage must draw (`set_custom_lyrics`). A
    /// [`SubtitleSource::Game`] request travels with an empty cue list, so Unity goes back to
    /// the lyrics that ship with the song; the mirrors follow on a successful send.
    pub fn send_custom_lyrics(
        &mut self,
        music_id: i64,
        source: SubtitleSource,
        track_label: Option<&str>,
        cues: &[SubtitleCue],
    ) -> bool {
        let cues = if source == SubtitleSource::Game {
            &[][..]
        } else {
            cues
        };
        let cues: Vec<Value> = cues
            .iter()
            .map(|cue| {
                json!({
                    "start_ms": cue.start_ms,
                    "end_ms": cue.end_ms,
                    "text": cue.text,
                })
            })
            .collect();
        let mut payload = json!({
            "cmd": "set_custom_lyrics",
            "music_id": music_id,
            "source": source.key(),
            "cues": cues,
        });
        if let Some(label) = track_label {
            payload["track_label"] = json!(label);
        }
        let sent = self.send(payload);
        if sent {
            self.subtitle_source = source;
            self.subtitle_track = track_label.unwrap_or_default().to_string();
        }
        sent
    }

    /// Applies the custom subtitle look on the live stage (`set_lyrics_style`). The style is
    /// sanitized first, so a hand-edited family, size or color can never reach Unity out of
    /// range; the mirror follows on a successful send.
    pub fn send_lyrics_style(&mut self, style: &SubtitleFontStyle) -> bool {
        let style = style.clone().sanitized();
        let sent = self.send(json!({
            "cmd": "set_lyrics_style",
            "font_family": style.font_family,
            "font_size": style.font_size,
            "bold": style.bold,
            "italic": style.italic,
            "color": style.color_hex,
        }));
        if sent {
            self.subtitle_style = style;
        }
        sent
    }

    /// Whether the live audio is muted: the last value sent by UmaYu or echoed by Unity
    /// (`muted` on `evt:state`).
    pub fn muted(&self) -> bool {
        self.muted
    }

    /// Sends the `set_mute` command (`{"cmd": "set_mute", "muted": bool}`). The local flag
    /// updates optimistically; Unity's `muted` echo corrects it if they ever differ.
    pub fn set_mute(&mut self, muted: bool) -> bool {
        let sent = self.send(json!({ "cmd": "set_mute", "muted": muted }));
        if sent {
            self.muted = muted;
            if let Some(state) = &mut self.last_state {
                state.muted = Some(muted);
            }
        }
        sent
    }

    /// Length of the song on stage in seconds, for the minute jumps and relative seeks.
    pub fn live_duration(&self) -> Option<f64> {
        self.last_loaded.map(|loaded| loaded.duration_secs)
    }

    /// Sets the camera distance from the center umamusume's face in FOV mode (meters).
    pub fn set_fov_dist(&mut self, dist: f32) -> bool {
        let dist = dist.clamp(0.25, 2.0);
        self.fov_dist = dist;
        self.send(json!({ "cmd": "set_fov_dist", "dist": dist }))
    }

    /// Active post-processing color filter.
    pub fn color_filter(&self) -> UnityColorFilter {
        self.color_filter
    }

    /// Sets the color filter for the live 3D post-processing stage.
    pub fn set_color_filter(&mut self, filter: UnityColorFilter) -> bool {
        self.color_filter = filter;
        crate::settings::set(
            "gamelive_color_filter",
            serde_json::Value::String(filter.as_str().to_string()),
        );
        self.send(json!({ "cmd": "set_filter", "filter": filter.as_str() }))
    }

    /// The color filter preset from settings (`gamelive_color_filter`, default [`UnityColorFilter::None`]).
    pub fn configured_color_filter() -> UnityColorFilter {
        crate::settings::get("gamelive_color_filter")
            .and_then(|v| v.as_str().and_then(UnityColorFilter::from_wire))
            .unwrap_or(UnityColorFilter::None)
    }

    /// Sets the user brightness offset (EV, −1…+1) layered on top of the color filter
    /// preset. The local value updates optimistically on success; Unity's `brightness`
    /// echo corrects it if they ever differ.
    pub fn set_brightness(&mut self, ev: f32) -> bool {
        let ev = ev.clamp(-1.0, 1.0);
        self.brightness = ev;
        self.send(json!({ "cmd": "set_brightness", "ev": ev }))
    }

    /// The brightness offset from settings (`gamelive_brightness`, default 0.0 EV).
    pub fn configured_brightness() -> f32 {
        crate::settings::get(SETTING_BRIGHTNESS)
            .and_then(|v| v.as_f64())
            .map(|v| (v as f32).clamp(-1.0, 1.0))
            .unwrap_or(0.0)
    }

    /// Persists the current brightness offset to `settings.json`.
    pub fn persist_brightness(&self) {
        crate::settings::set(SETTING_BRIGHTNESS, serde_json::json!(self.brightness));
    }

    /// Resets brightness to 0.0 EV, sends `set_brightness`, and persists the default.
    pub fn reset_brightness(&mut self) {
        self.set_brightness(0.0);
        self.persist_brightness();
    }

    /// Sets the user saturation offset (−100…+100) layered on top of the color filter
    /// preset. The local value updates optimistically on success; Unity's `saturation`
    /// echo corrects it if they ever differ.
    pub fn set_saturation(&mut self, v: f32) -> bool {
        let v = v.clamp(-100.0, 100.0);
        self.saturation = v;
        self.send(json!({ "cmd": "set_saturation", "v": v }))
    }

    /// The saturation offset from settings (`gamelive_saturation`, default 0.0).
    pub fn configured_saturation() -> f32 {
        crate::settings::get(SETTING_SATURATION)
            .and_then(|v| v.as_f64())
            .map(|v| (v as f32).clamp(-100.0, 100.0))
            .unwrap_or(0.0)
    }

    /// Persists the current saturation offset to `settings.json`.
    pub fn persist_saturation(&self) {
        crate::settings::set(SETTING_SATURATION, serde_json::json!(self.saturation));
    }

    /// Resets saturation to 0.0, sends `set_saturation`, and persists the default.
    pub fn reset_saturation(&mut self) {
        self.set_saturation(0.0);
        self.persist_saturation();
    }

    /// Sets the user bloom rate multiplier (0.0…2.0) scaling stage glow effects.
    /// The local value updates optimistically on success; Unity's `bloom_rate`
    /// echo corrects it if they ever differ.
    pub fn set_bloom_rate(&mut self, rate: f32) -> bool {
        let rate = rate.clamp(0.0, 2.0);
        self.bloom_rate = rate;
        self.send(json!({ "cmd": "set_bloom", "rate": rate }))
    }

    /// The bloom rate multiplier from settings (`gamelive_bloom`, default 1.0).
    pub fn configured_bloom_rate() -> f32 {
        crate::settings::get(SETTING_BLOOM)
            .and_then(|v| v.as_f64())
            .map(|v| (v as f32).clamp(0.0, 2.0))
            .unwrap_or(1.0)
    }

    /// Persists the current bloom rate multiplier to `settings.json`.
    pub fn persist_bloom_rate(&self) {
        crate::settings::set(SETTING_BLOOM, serde_json::json!(self.bloom_rate));
    }

    /// Resets bloom rate to 1.0 (100%), sends `set_bloom`, and persists the default.
    pub fn reset_bloom_rate(&mut self) {
        self.set_bloom_rate(1.0);
        self.persist_bloom_rate();
    }

    /// Sets the user color depth offset (−100…+100) controlling scene contrast.
    /// The local value updates optimistically on success; Unity's `color_depth`
    /// echo corrects it if they ever differ.
    pub fn set_color_depth(&mut self, v: f32) -> bool {
        let v = v.clamp(-100.0, 100.0);
        self.color_depth = v;
        self.send(json!({ "cmd": "set_color_depth", "v": v }))
    }

    /// The color depth offset from settings (`gamelive_color_depth`, default 0.0).
    pub fn configured_color_depth() -> f32 {
        crate::settings::get(SETTING_COLOR_DEPTH)
            .and_then(|v| v.as_f64())
            .map(|v| (v as f32).clamp(-100.0, 100.0))
            .unwrap_or(0.0)
    }

    /// Persists the current color depth offset to `settings.json`.
    pub fn persist_color_depth(&self) {
        crate::settings::set(SETTING_COLOR_DEPTH, serde_json::json!(self.color_depth));
    }

    /// Resets color depth to 0.0, sends `set_color_depth`, and persists the default.
    pub fn reset_color_depth(&mut self) {
        self.set_color_depth(0.0);
        self.persist_color_depth();
    }

    /// Active window display mode.
    pub fn window_mode(&self) -> UnityWindowMode {
        self.window_mode
    }

    /// Sets the window display mode for the live 3D window.
    pub fn set_window_mode(&mut self, mode: UnityWindowMode) -> bool {
        self.window_mode = mode;
        let sent = self.send(json!({ "cmd": "set_window_mode", "mode": mode.as_str() }));
        if sent {
            self.window_mode_switch_until = Some(Instant::now() + WINDOW_MODE_SWITCH_GRACE);
        }
        sent
    }

    /// Persists `gamelive_window_mode` and applies the window mode to a running Unity session.
    pub fn set_window_mode_persisted(&mut self, mode: UnityWindowMode) -> bool {
        crate::settings::set(SETTING_WINDOW_MODE, serde_json::json!(mode.as_str()));
        self.set_window_mode(mode)
    }

    /// The window mode from settings (`gamelive_window_mode`, default [`UnityWindowMode::Windowed`]).
    pub fn configured_window_mode() -> UnityWindowMode {
        crate::settings::get(SETTING_WINDOW_MODE)
            .and_then(|v| v.as_str().and_then(UnityWindowMode::from_str_opt))
            .unwrap_or(UnityWindowMode::Windowed)
    }

    /// Returns true when `(w, h)` represent plausible windowed client dimensions
    /// (at least 320x180, at most 7680x4320, and non-extreme aspect ratio 1.15..=3.0).
    pub fn is_valid_window_size(w: u32, h: u32) -> bool {
        if !(320..=7680).contains(&w) || !(180..=4320).contains(&h) {
            return false;
        }
        let aspect = f64::from(w) / f64::from(h);
        (1.15..=3.0).contains(&aspect)
    }

    /// Sanitizes persisted or reported windowed client dimensions, falling back to
    /// `1280x720` when invalid or abnormally square/extreme.
    pub fn sanitize_window_size(w: u32, h: u32) -> (u32, u32) {
        if Self::is_valid_window_size(w, h) {
            (w, h)
        } else {
            DEFAULT_WINDOW_SIZE
        }
    }

    /// The saved window dimensions from settings (`gamelive_window_w`/`gamelive_window_h`, None if unconfigured).
    pub fn configured_window_size() -> Option<(u32, u32)> {
        let w = crate::settings::get("gamelive_window_w").and_then(|v| v.as_u64())? as u32;
        let h = crate::settings::get("gamelive_window_h").and_then(|v| v.as_u64())? as u32;
        Some(Self::sanitize_window_size(w, h))
    }

    /// The resolution preset from settings (`gamelive_resolution`, default [`UnityResolutionPreset::Auto`]).
    pub fn configured_resolution() -> UnityResolutionPreset {
        crate::settings::get("gamelive_resolution")
            .and_then(|v| v.as_str().and_then(UnityResolutionPreset::from_str_opt))
            .unwrap_or(UnityResolutionPreset::Auto)
    }

    /// Window size passed to `--window-size` on launch: explicit resolution preset if chosen,
    /// otherwise saved windowed dimensions.
    pub fn configured_launch_window_size() -> Option<(u32, u32)> {
        Self::configured_resolution()
            .dimensions()
            .or_else(Self::configured_window_size)
    }

    /// Active resolution preset.
    pub fn resolution(&self) -> UnityResolutionPreset {
        self.resolution
    }

    /// Latest effective render dimensions `(w, h)` echoed by Unity, or preset dimensions if fixed.
    pub fn active_render_size(&self) -> Option<(u32, u32)> {
        self.render_size
            .or_else(|| {
                self.last_state
                    .and_then(|s| match (s.render_w, s.render_h) {
                        (Some(w), Some(h)) if w >= 320 && h >= 180 => Some((w, h)),
                        _ => match (s.window_w, s.window_h) {
                            (Some(w), Some(h)) if w >= 320 && h >= 180 => Some((w, h)),
                            _ => None,
                        },
                    })
            })
            .or_else(|| self.resolution.dimensions())
    }

    /// Persists the resolution preset and sends `set_resolution` to Unity if connected.
    pub fn set_resolution(&mut self, preset: UnityResolutionPreset) -> bool {
        self.set_resolution_with_persist(preset, true)
    }

    fn set_resolution_with_persist(
        &mut self,
        preset: UnityResolutionPreset,
        persist: bool,
    ) -> bool {
        self.resolution = preset;
        let (w, h) = preset.dimensions().unwrap_or(DEFAULT_WINDOW_SIZE);
        self.last_saved_window_size = Some((w, h));
        if persist {
            crate::settings::set(
                "gamelive_resolution",
                serde_json::Value::String(preset.as_str().to_string()),
            );
            crate::settings::set("gamelive_window_w", serde_json::Value::from(w));
            crate::settings::set("gamelive_window_h", serde_json::Value::from(h));
        }

        if !self.is_active() {
            return false;
        }
        let sent = self.send(preset.set_resolution_payload());
        if sent {
            self.window_mode_switch_until = Some(Instant::now() + WINDOW_MODE_SWITCH_GRACE);
        }
        sent
    }

    /// The MSAA level from settings (`gamelive_msaa`, default [`DEFAULT_MSAA`] — the URP
    /// asset's own sample count, so the default rendering is unchanged).
    pub fn configured_msaa() -> u32 {
        match crate::settings::get(SETTING_MSAA).and_then(|v| v.as_u64()) {
            Some(n @ (0 | 2 | 4 | 8 | 16)) => n as u32,
            _ => DEFAULT_MSAA,
        }
    }

    /// The MSAA level restored when MSAA is switched back on after being off: the configured
    /// non-zero `gamelive_msaa`, else [`DEFAULT_MSAA`].
    pub fn configured_msaa_last_nonzero() -> u32 {
        match Self::configured_msaa() {
            0 => DEFAULT_MSAA,
            level => level,
        }
    }

    /// Sets the MSAA level (0 = off, 2/4/8/16; Unity clamps 16 to 8), remembers the last
    /// non-zero level for the off/on toggle, and persists `gamelive_msaa` so the Dock and the
    /// Popup survive a restart. The local value updates optimistically on success; Unity's
    /// `msaa` echo carries the effective level.
    pub fn set_msaa(&mut self, level: u32) -> bool {
        let level = match level {
            2 => 2,
            4 => 4,
            8 => 8,
            16 => 16,
            _ => 0,
        };
        self.msaa = level;
        if level != 0 {
            self.msaa_last_nonzero = level;
        }
        crate::settings::set(SETTING_MSAA, serde_json::json!(level));
        self.send(json!({ "cmd": "set_msaa", "level": level }))
    }

    /// Toggles MSAA from the Anti-Aliasing row: off sends `0`, on restores the last non-zero
    /// level so re-enabling keeps the user's preferred sample count.
    pub fn set_msaa_enabled(&mut self, enabled: bool) -> bool {
        let level = Self::msaa_toggle_level(self.msaa_last_nonzero, enabled);
        self.set_msaa(level)
    }

    /// The sample count the MSAA on/off toggle sends: the remembered level when switching on,
    /// `0` when switching off.
    pub fn msaa_toggle_level(last_nonzero: u32, enabled: bool) -> u32 {
        if enabled { last_nonzero } else { 0 }
    }

    /// The level the Anti-Aliasing row shows in its sample-count selector: the active level,
    /// or the level a toggle back on would restore while MSAA is off.
    pub fn msaa_armed_level(&self) -> u32 {
        if self.msaa != 0 {
            self.msaa
        } else {
            self.msaa_last_nonzero
        }
    }

    /// The full `set_aa` payload re-applied after every load (the Anti-Aliasing row state).
    fn aa_payload(&self) -> Value {
        json!({
            "cmd": "set_aa",
            "smaa_enabled": self.smaa_enabled,
            "smaa_weight": self.smaa_weight,
            "fxaa_enabled": self.fxaa_enabled,
            "fxaa_weight": self.fxaa_weight,
        })
    }

    /// The full `set_lighting_fx` payload re-applied after every load (the Lighting & FX row
    /// state: planar reflection, SSGI and SSAO / contact shadows).
    fn lighting_fx_payload(&self) -> Value {
        json!({
            "cmd": "set_lighting_fx",
            "planar_reflection_enabled": self.planar_reflection_enabled,
            "planar_reflection_weight": self.planar_reflection_weight,
            "ssgi_enabled": self.ssgi_enabled,
            "ssgi_weight": self.ssgi_weight,
            "ssao_enabled": self.ssao_enabled,
            "ssao_weight": self.ssao_weight,
        })
    }

    /// Whether SMAA is on in settings (`gamelive_smaa_enabled`, default false so the JP
    /// baseline stays pixel-identical).
    pub fn configured_smaa_enabled() -> bool {
        crate::settings::get(SETTING_SMAA_ENABLED)
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// The SMAA strength from settings (`gamelive_smaa_weight`, default [`DEFAULT_SMAA_WEIGHT`]).
    pub fn configured_smaa_weight() -> f32 {
        crate::settings::get(SETTING_SMAA_WEIGHT)
            .and_then(|v| v.as_f64())
            .map(|v| (v as f32).clamp(0.0, 1.0))
            .unwrap_or(DEFAULT_SMAA_WEIGHT)
    }

    /// Toggles SMAA through the `set_aa` command; the local flag updates optimistically and
    /// Unity's `smaa_enabled` echo corrects it if they ever differ.
    pub fn set_smaa_enabled(&mut self, enabled: bool) -> bool {
        self.smaa_enabled = enabled;
        self.send(json!({ "cmd": "set_aa", "smaa_enabled": enabled }))
    }

    /// Sets the continuous SMAA strength (`0..1`) through the `set_aa` command.
    pub fn set_smaa_weight(&mut self, weight: f32) -> bool {
        let weight = weight.clamp(0.0, 1.0);
        self.smaa_weight = weight;
        self.send(json!({ "cmd": "set_aa", "smaa_weight": weight }))
    }

    /// Persists the current SMAA toggle and strength to `settings.json`.
    pub fn persist_smaa(&self) {
        crate::settings::set(SETTING_SMAA_ENABLED, serde_json::json!(self.smaa_enabled));
        crate::settings::set(SETTING_SMAA_WEIGHT, serde_json::json!(self.smaa_weight));
    }

    /// Resets the SMAA strength to its calibrated default, sends it, and persists.
    pub fn reset_smaa(&mut self) {
        self.set_smaa_weight(DEFAULT_SMAA_WEIGHT);
        self.persist_smaa();
    }

    /// Whether FXAA is on in settings (`gamelive_fxaa_enabled`, default false).
    pub fn configured_fxaa_enabled() -> bool {
        crate::settings::get(SETTING_FXAA_ENABLED)
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// The FXAA strength from settings (`gamelive_fxaa_weight`, default [`DEFAULT_FXAA_WEIGHT`]).
    pub fn configured_fxaa_weight() -> f32 {
        crate::settings::get(SETTING_FXAA_WEIGHT)
            .and_then(|v| v.as_f64())
            .map(|v| (v as f32).clamp(0.0, 1.0))
            .unwrap_or(DEFAULT_FXAA_WEIGHT)
    }

    /// Toggles FXAA through the `set_aa` command.
    pub fn set_fxaa_enabled(&mut self, enabled: bool) -> bool {
        self.fxaa_enabled = enabled;
        self.send(json!({ "cmd": "set_aa", "fxaa_enabled": enabled }))
    }

    /// Sets the continuous FXAA strength (`0..1`) through the `set_aa` command.
    pub fn set_fxaa_weight(&mut self, weight: f32) -> bool {
        let weight = weight.clamp(0.0, 1.0);
        self.fxaa_weight = weight;
        self.send(json!({ "cmd": "set_aa", "fxaa_weight": weight }))
    }

    /// Persists the current FXAA toggle and strength to `settings.json`.
    pub fn persist_fxaa(&self) {
        crate::settings::set(SETTING_FXAA_ENABLED, serde_json::json!(self.fxaa_enabled));
        crate::settings::set(SETTING_FXAA_WEIGHT, serde_json::json!(self.fxaa_weight));
    }

    /// Resets the FXAA strength to its calibrated default, sends it, and persists.
    pub fn reset_fxaa(&mut self) {
        self.set_fxaa_weight(DEFAULT_FXAA_WEIGHT);
        self.persist_fxaa();
    }

    /// Whether planar stage-floor reflection is on in settings
    /// (`gamelive_planar_reflection_enabled`, default false).
    pub fn configured_planar_reflection_enabled() -> bool {
        crate::settings::get(SETTING_PLANAR_REFLECTION_ENABLED)
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// The planar reflection strength from settings (`gamelive_planar_reflection_weight`,
    /// default [`DEFAULT_PLANAR_REFLECTION_WEIGHT`]).
    pub fn configured_planar_reflection_weight() -> f32 {
        crate::settings::get(SETTING_PLANAR_REFLECTION_WEIGHT)
            .and_then(|v| v.as_f64())
            .map(|v| (v as f32).clamp(0.0, 1.0))
            .unwrap_or(DEFAULT_PLANAR_REFLECTION_WEIGHT)
    }

    /// Toggles planar reflection through the `set_lighting_fx` command.
    pub fn set_planar_reflection_enabled(&mut self, enabled: bool) -> bool {
        self.planar_reflection_enabled = enabled;
        self.send(json!({ "cmd": "set_lighting_fx", "planar_reflection_enabled": enabled }))
    }

    /// Sets the continuous planar reflection strength (`0..1`).
    pub fn set_planar_reflection_weight(&mut self, weight: f32) -> bool {
        let weight = weight.clamp(0.0, 1.0);
        self.planar_reflection_weight = weight;
        self.send(json!({ "cmd": "set_lighting_fx", "planar_reflection_weight": weight }))
    }

    /// Persists the current planar reflection toggle and strength to `settings.json`.
    pub fn persist_planar_reflection(&self) {
        crate::settings::set(
            SETTING_PLANAR_REFLECTION_ENABLED,
            serde_json::json!(self.planar_reflection_enabled),
        );
        crate::settings::set(
            SETTING_PLANAR_REFLECTION_WEIGHT,
            serde_json::json!(self.planar_reflection_weight),
        );
    }

    /// Resets the planar reflection strength to its calibrated default, sends it, and persists.
    pub fn reset_planar_reflection(&mut self) {
        self.set_planar_reflection_weight(DEFAULT_PLANAR_REFLECTION_WEIGHT);
        self.persist_planar_reflection();
    }

    /// Whether screen-space GI is on in settings (`gamelive_ssgi_enabled`, default false).
    pub fn configured_ssgi_enabled() -> bool {
        crate::settings::get(SETTING_SSGI_ENABLED)
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// The SSGI strength from settings (`gamelive_ssgi_weight`, default [`DEFAULT_SSGI_WEIGHT`]).
    pub fn configured_ssgi_weight() -> f32 {
        crate::settings::get(SETTING_SSGI_WEIGHT)
            .and_then(|v| v.as_f64())
            .map(|v| (v as f32).clamp(0.0, 1.0))
            .unwrap_or(DEFAULT_SSGI_WEIGHT)
    }

    /// Toggles screen-space GI through the `set_lighting_fx` command.
    pub fn set_ssgi_enabled(&mut self, enabled: bool) -> bool {
        self.ssgi_enabled = enabled;
        self.send(json!({ "cmd": "set_lighting_fx", "ssgi_enabled": enabled }))
    }

    /// Sets the continuous SSGI strength (`0..1`).
    pub fn set_ssgi_weight(&mut self, weight: f32) -> bool {
        let weight = weight.clamp(0.0, 1.0);
        self.ssgi_weight = weight;
        self.send(json!({ "cmd": "set_lighting_fx", "ssgi_weight": weight }))
    }

    /// Persists the current SSGI toggle and strength to `settings.json`.
    pub fn persist_ssgi(&self) {
        crate::settings::set(SETTING_SSGI_ENABLED, serde_json::json!(self.ssgi_enabled));
        crate::settings::set(SETTING_SSGI_WEIGHT, serde_json::json!(self.ssgi_weight));
    }

    /// Resets the SSGI strength to its calibrated default, sends it, and persists.
    pub fn reset_ssgi(&mut self) {
        self.set_ssgi_weight(DEFAULT_SSGI_WEIGHT);
        self.persist_ssgi();
    }

    /// Whether SSAO / contact shadows are on in settings (`gamelive_ssao_enabled`, default false).
    pub fn configured_ssao_enabled() -> bool {
        crate::settings::get(SETTING_SSAO_ENABLED)
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// The SSAO / contact shadow strength from settings (`gamelive_ssao_weight`,
    /// default [`DEFAULT_SSAO_WEIGHT`]).
    pub fn configured_ssao_weight() -> f32 {
        crate::settings::get(SETTING_SSAO_WEIGHT)
            .and_then(|v| v.as_f64())
            .map(|v| (v as f32).clamp(0.0, 1.0))
            .unwrap_or(DEFAULT_SSAO_WEIGHT)
    }

    /// Toggles SSAO / contact shadows through the `set_lighting_fx` command.
    pub fn set_ssao_enabled(&mut self, enabled: bool) -> bool {
        self.ssao_enabled = enabled;
        self.send(json!({ "cmd": "set_lighting_fx", "ssao_enabled": enabled }))
    }

    /// Sets the continuous SSAO / contact shadow strength (`0..1`).
    pub fn set_ssao_weight(&mut self, weight: f32) -> bool {
        let weight = weight.clamp(0.0, 1.0);
        self.ssao_weight = weight;
        self.send(json!({ "cmd": "set_lighting_fx", "ssao_weight": weight }))
    }

    /// Persists the current SSAO toggle and strength to `settings.json`.
    pub fn persist_ssao(&self) {
        crate::settings::set(SETTING_SSAO_ENABLED, serde_json::json!(self.ssao_enabled));
        crate::settings::set(SETTING_SSAO_WEIGHT, serde_json::json!(self.ssao_weight));
    }

    /// Resets the SSAO / contact shadow strength to its calibrated default, sends it, and persists.
    pub fn reset_ssao(&mut self) {
        self.set_ssao_weight(DEFAULT_SSAO_WEIGHT);
        self.persist_ssao();
    }

    /// Sends a screenshot capture request to Unity with the target output path and supersampling scale.
    pub fn send_screenshot(&mut self, path: &Path, scale: u32) -> bool {
        let path_str = path.to_string_lossy().to_string();
        self.send(json!({
            "cmd": "screenshot",
            "path": path_str,
            "scale": scale.max(1),
        }))
    }

    /// Starts a Live 3D video recording (`record_start`). The output path, the FFmpeg executable
    /// and the target size are validated first, so a bad request never reaches the Unity socket;
    /// Unity answers `evt:recording_started` on success and `evt:error` when it cannot record.
    pub fn send_record_start(
        &mut self,
        output_path: &Path,
        ffmpeg_path: &Path,
        config: &crate::gamelive::recording::VideoRecordingConfig,
    ) -> bool {
        match crate::gamelive::recording::record_start_payload(output_path, ffmpeg_path, config) {
            Ok(payload) => {
                let sent = self.send(payload);
                if sent {
                    self.recording.last_error = None;
                }
                sent
            }
            Err(err) => {
                self.recording.last_error = Some(err);
                false
            }
        }
    }

    /// Stops the running recording (`record_stop`). Unity finishes the pending frames, muxes the
    /// audio track and answers `evt:recording_saved` (or `evt:recording_error`).
    pub fn send_record_stop(&mut self) -> bool {
        if !self.is_connected() {
            return false;
        }
        self.send(json!({ "cmd": "record_stop" }))
    }

    /// Consumes the pending "start / stop recording" request that the 3D window's F9 shortcut
    /// reported (`evt:shortcut`), so one key press toggles exactly one session.
    pub fn take_record_toggle_request(&mut self) -> bool {
        std::mem::take(&mut self.record_toggle_requested)
    }

    /// Requests the DevTools inventory of the loaded live (`dev_get_objects`); Unity answers
    /// with `evt:dev_objects` into [`Self::dev_objects`].
    pub fn send_dev_get_objects(&mut self) -> bool {
        self.send(json!({ "cmd": "dev_get_objects" }))
    }

    /// Asks Unity to write a one-click bug report (recent trace, live state and object
    /// inventory); Unity answers `evt:report_saved` into [`Self::last_report`].
    pub fn send_dump_report(&mut self) -> bool {
        self.send(json!({ "cmd": "dump_report" }))
    }

    /// Requests thumbnail rendering for the given object names; results stream back as
    /// `evt:dev_thumb` into [`Self::dev_thumbs`]. Unity renders at most two per frame.
    pub fn send_dev_get_thumbs(&mut self, names: &[String]) -> bool {
        self.send(json!({ "cmd": "dev_get_thumbs", "names": names }))
    }

    /// Replaces the DevTools visibility-override table of the running Unity window with
    /// `overrides` for song `music_id` (`dev_set_object_overrides`; Unity clamps the
    /// windows to the song duration and sorts them).
    pub fn send_dev_overrides(&mut self, music_id: i64, overrides: &[DevOverride]) -> bool {
        let objects: Vec<Value> = overrides
            .iter()
            .map(|o| {
                json!({
                    "name": o.name,
                    "kind": o.kind,
                    "windows": o
                        .windows
                        .iter()
                        .map(|w| json!({"start": w.start, "end": w.end}))
                        .collect::<Vec<_>>(),
                    "forced": o.forced,
                })
            })
            .collect();
        self.send(json!({
            "cmd": "dev_set_object_overrides",
            "music_id": music_id,
            "objects": objects,
        }))
    }

    /// Removes DevTools visibility overrides in the running Unity window: the named
    /// objects, or every override when `names` is `None` (`dev_clear_object_overrides`).
    pub fn send_dev_clear_overrides(&mut self, names: Option<&[String]>) -> bool {
        let payload = match names {
            Some(names) => json!({ "cmd": "dev_clear_object_overrides", "names": names }),
            None => json!({ "cmd": "dev_clear_object_overrides" }),
        };
        self.send(payload)
    }

    /// Sends the `dev_set_xray` command toggling the DevTools Xray view in the running
    /// Unity window. The local flag updates optimistically on success; Unity's
    /// `xray_enabled` echo corrects it if they ever differ.
    pub fn send_dev_xray(&mut self, on: bool) -> bool {
        let sent = self.send(json!({ "cmd": "dev_set_xray", "on": on }));
        if sent {
            self.xray_enabled = on;
        }
        sent
    }

    /// Sends the `dev_set_skeleton` command toggling the DevTools skeleton overlay in the
    /// running Unity window. The local flag updates optimistically on success; Unity's
    /// `skeleton_enabled` echo corrects it if they ever differ.
    pub fn send_dev_skeleton(&mut self, on: bool) -> bool {
        let sent = self.send(json!({ "cmd": "dev_set_skeleton", "on": on }));
        if sent {
            self.skeleton_enabled = on;
        }
        sent
    }

    /// Whether the DevTools Post-Film color/vignette overlay should be on
    /// (`gamelive_dev_postfilm_color`, default off). It is always `false` while the Live
    /// DevTools plug-in is disabled, so no session can run the overlay with its toggle hidden.
    pub fn configured_dev_postfilm_color() -> bool {
        crate::gamelive::devtools::devtools_enabled()
            && crate::settings::get(SETTING_DEV_POSTFILM_COLOR)
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
    }

    /// Sends the `dev_set_postfilm_color` command toggling the authored CUTT post-film
    /// color/vignette overlay in the running Unity window. The choice is persisted (forced to
    /// `false` while the DevTools plug-in is disabled) and mirrored locally on success; Unity's
    /// `postfilm_color_enabled` echo corrects the mirror if they ever differ.
    pub fn send_dev_postfilm_color(&mut self, on: bool) -> bool {
        let effective = crate::gamelive::devtools::devtools_enabled() && on;
        crate::settings::set(SETTING_DEV_POSTFILM_COLOR, serde_json::json!(effective));
        self.postfilm_color_enabled = effective;
        self.send(json!({ "cmd": "dev_set_postfilm_color", "on": effective }))
    }

    /// Hard-kills the Unity child process right now. The headless transport script uses this
    /// to simulate the user closing the Unity window mid-playback; the socket EOF then flows
    /// through [`Self::poll`] exactly like a real window close.
    pub fn kill_window(&mut self) {
        self.kill_child();
    }

    /// Takes the pending user-facing notice, if any.
    pub fn take_notice(&mut self) -> Option<UnityNotice> {
        self.notice.take()
    }

    /// Drains the raw JSON of events without a typed consumer (`evt:ack`, `evt:error` and any
    /// event the typed layer does not know), for sessions that speak their own protocol on
    /// this same bridge. The Live path never calls it, so Live behaviour is unchanged.
    pub fn drain_raw_events(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.raw_events)
    }

    /// Buffers one raw event, dropping the oldest when the cap is reached.
    fn push_raw_event(&mut self, evt: Value) {
        if self.raw_events.len() >= RAW_EVENT_CAP {
            self.raw_events.remove(0);
        }
        self.raw_events.push(evt);
    }

    /// Sends a playback transport command (`play`/`pause`/`stop`/`seek`).
    /// For `seek`, updates `last_state.pos_secs` optimistically so UI sliders don't bounce
    /// while waiting for Unity's state echo.
    pub fn send_transport(&mut self, cmd: &str, secs: f64) -> bool {
        let payload = if cmd == "seek" {
            json!({ "cmd": cmd, "secs": secs })
        } else {
            json!({ "cmd": cmd })
        };
        let sent = self.send(payload);
        if sent {
            if cmd == "seek" {
                if let Some(state) = &mut self.last_state {
                    state.pos_secs = secs;
                }
                self.last_state_at = Some(Instant::now());
            } else if cmd == "play" {
                if let Some(state) = &mut self.last_state {
                    state.playing = true;
                }
                self.last_state_at = Some(Instant::now());
            } else if cmd == "pause" || cmd == "stop" {
                if let Some(state) = &mut self.last_state {
                    state.playing = false;
                    if cmd == "stop" {
                        state.pos_secs = 0.0;
                    }
                }
                self.last_state_at = Some(Instant::now());
            }
        }
        sent
    }

    /// Sends a command object (its `id`/`cmd_id` is assigned here). Commands sent while the
    /// handshake is still pending are queued and flushed on `ready`; `false` when there is no
    /// session. A `load_song` for the song and lineup already loaded is a no-op.
    pub fn send(&mut self, mut cmd: Value) -> bool {
        let id = self.next_id;
        self.next_id += 1;
        cmd["id"] = json!(id);
        cmd["cmd_id"] = json!(id);
        match cmd.get("cmd").and_then(Value::as_str) {
            Some("set_lineup") => {
                self.sent_lineup = cmd.get("slots").map(Value::to_string).unwrap_or_default();
            }
            Some("load_song") => {
                let music_id = cmd.get("music_id").and_then(Value::as_i64).unwrap_or(0);
                let key = (music_id, self.sent_lineup.clone());
                let already_loaded = matches!(self.status, UnityBridgeStatus::Connected)
                    && self
                        .last_loaded
                        .as_ref()
                        .is_some_and(|l| l.music_id == music_id);
                if already_loaded && self.load_key.as_ref() == Some(&key) {
                    return true;
                }
                self.load_key = Some(key);
                self.loading_since = Some(Instant::now());
            }
            Some("race_load") => self.loading_since = Some(Instant::now()),
            _ => {}
        }
        match self.status {
            UnityBridgeStatus::Connected => match &self.tx_writer {
                Some(tx) => tx.send(cmd.to_string()).is_ok(),
                None => false,
            },
            UnityBridgeStatus::Starting => {
                self.pending.push(cmd);
                true
            }
            _ => false,
        }
    }

    /// Pumps socket events and heartbeat bookkeeping; call once per frame.
    pub fn poll(&mut self) {
        let now = Instant::now();
        while let Ok(msg) = self.rx_evt.try_recv() {
            self.last_recv = now;
            match msg {
                ThreadEvt::SocketUp => self.socket_up_at = Some(now),
                ThreadEvt::Line(parsed) => {
                    if self.is_active() && self.accept_session(&parsed) {
                        self.handle_evt(parsed.evt, parsed.subtitle);
                    }
                }
                ThreadEvt::SocketDown(reason) => {
                    if self.is_active() && self.try_reattach(&reason) {
                        // Re-dialling a live child: the session stays `Starting` and the
                        // fresh channels own the next socket.
                    } else if self.is_active() {
                        self.lose(reason);
                    } else {
                        self.tx_writer = None;
                        self.socket_up_at = None;
                    }
                }
                ThreadEvt::ConnectFailed(reason) => {
                    if matches!(self.status, UnityBridgeStatus::Starting) {
                        self.status = UnityBridgeStatus::Lost(reason.clone());
                        self.notice = Some(UnityNotice::ConnectFailed(reason));
                    }
                    self.tx_writer = None;
                    self.socket_up_at = None;
                }
            }
        }
        // Process liveness comes before every timeout check: a real crash or window close is
        // caught within one frame even while the 180 s loading budget is running.
        if self
            .child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))))
        {
            self.child = None;
            if self.is_active() {
                self.lose("UmaYuLive closed".into());
            }
        }
        match self.status.clone() {
            UnityBridgeStatus::Starting => {
                // The handshake (`ready`) must arrive shortly after the socket opens.
                if self
                    .socket_up_at
                    .is_some_and(|t0| now - t0 > HANDSHAKE_WINDOW)
                    && !self.try_reattach("handshake timed out")
                {
                    self.lose("handshake timed out".into());
                }
            }
            UnityBridgeStatus::Connected => {
                let loading = self.loading_since.is_some();
                let ping_every = if loading {
                    LOADING_HEARTBEAT_EVERY
                } else {
                    HEARTBEAT_EVERY
                };
                if now - self.last_ping >= ping_every {
                    self.last_ping = now;
                    self.send(json!({ "cmd": "ping" }));
                }
                let budget = if loading {
                    LOADING_HEARTBEAT_TIMEOUT
                } else {
                    HEARTBEAT_TIMEOUT
                };
                if now - self.last_recv > budget && !self.try_reattach("heartbeat lost") {
                    self.lose("heartbeat lost".into());
                }
            }
            _ => {}
        }
    }

    /// Whether the bridge still owns a session or child process that shutdown must close.
    pub fn shutdown_needed(&self) -> bool {
        !matches!(self.status, UnityBridgeStatus::Idle)
            || self.child.is_some()
            || self.tx_writer.is_some()
    }

    /// Sends `quit` (best effort), detaches the child process for the shutdown worker and ends
    /// the session without blocking the caller.
    pub fn take_shutdown_handle(&mut self) -> Option<UnityChildShutdown> {
        if !self.shutdown_needed() {
            return None;
        }
        // Best-effort `quit`; if the socket is already gone this is a no-op.
        if let Some(tx) = &self.tx_writer {
            let id = self.next_id;
            self.next_id += 1;
            let _ = tx.send(json!({"id": id, "cmd": "quit"}).to_string());
        }
        let handle = self.child.take().map(|child| UnityChildShutdown {
            child,
            grace: QUIT_GRACE,
        });
        self.end_session();
        handle
    }

    /// Gracefully ends the session: asks Unity to quit, waits on a background thread, else kills.
    pub fn shutdown(&mut self) {
        if let Some(handle) = self.take_shutdown_handle() {
            thread::spawn(move || UnityChildShutdown::finish_all(vec![handle], QUIT_GRACE));
        }
    }

    /// Starts dialling `port`, retrying until `window` elapses; runs the event pump on success.
    fn connect(&mut self, port: u16, window: Duration) {
        let (tx_evt, rx_writer) = self.begin_session();
        thread::spawn(move || run_connect(port, window, tx_evt, rx_writer));
    }

    /// Tears down the current session's channels; background threads wind down on their own.
    fn end_session(&mut self) {
        self.tx_writer = None;
        self.socket_up_at = None;
        self.status = UnityBridgeStatus::Idle;
        self.pending.clear();
        self.last_manifest = None;
        self.active_session_id = None;
        self.load_key = None;
        self.window_mode_switch_until = None;
        self.last_launched_window_mode = None;
        self.raw_events.clear();
        self.loading_since = None;
        self.reconnecting = false;
        self.auto_reconnect_attempts = 0;
        // Leaving the live unmutes the 3D window, so the mirror follows.
        self.muted = false;
        // A session that ended cannot still be recording; Unity finalises the file itself.
        self.recording = UnityRecordingState::default();
        self.record_toggle_requested = false;
        // Subtitles are session state too: the next song starts on the game track with the
        // shipped style, and the font list is re-requested on the next `ready`.
        self.subtitle_source = SubtitleSource::Game;
        self.subtitle_track.clear();
        self.subtitle_style = SubtitleFontStyle::default();
        self.subtitle_echo = None;
        self.builtin_fonts.clear();
        self.system_fonts.clear();
        self.fonts_requested = false;
        // The DevTools overlays leave with the session: Post-Film falls back to its persisted
        // setting (off unless the plug-in is enabled and the user turned it on), so an idle UI
        // never shows a stale ON state.
        self.postfilm_color_enabled = Self::configured_dev_postfilm_color();
    }

    /// Handles a transient connection failure by re-dialling a child process that is still
    /// running, keeping the session armed (`Starting`) so the Live control surfaces never
    /// vanish mid-load. Returns `false` when the failure must be reported as a lost session.
    ///
    /// Only the Live path re-attaches: the Race 3D session owns the wire protocol on its socket
    /// and cannot resume without its own race state being replayed, so it keeps the old
    /// fail-fast behaviour.
    fn try_reattach(&mut self, reason: &str) -> bool {
        if self.own_protocol || !self.child_is_alive() {
            return false;
        }
        if self.auto_reconnect_attempts >= MAX_AUTO_RECONNECT_ATTEMPTS {
            return false;
        }
        self.auto_reconnect_attempts += 1;
        self.reconnecting = true;
        self.status = UnityBridgeStatus::Starting;
        eprintln!(
            "UmaYuLive auto_reconnect {}/{}: {reason}",
            self.auto_reconnect_attempts, MAX_AUTO_RECONNECT_ATTEMPTS
        );
        let port = self.last_port;
        let (tx_evt, rx_writer) = self.rearm_io();
        thread::spawn(move || run_connect(port, REATTACH_WINDOW, tx_evt, rx_writer));
        true
    }

    /// Rebuilds the session channels for a silent re-attach, keeping everything the UI shows
    /// (loaded song, playback clock, camera/FX) and the commands queued since the last
    /// handshake, so a slow load survives the gap. Unity's `PumpAccept` replays `ready` +
    /// `loaded` + `manifest` + `state` on the new socket.
    fn rearm_io(&mut self) -> (Sender<ThreadEvt>, Receiver<String>) {
        let (tx_evt, rx_evt) = channel();
        let (tx_writer, rx_writer) = channel();
        self.rx_evt = rx_evt;
        self.tx_writer = Some(tx_writer);
        self.socket_up_at = None;
        // The replayed events carry the session id Unity stamps on the new socket; the previous
        // socket's id would filter them out as stale.
        self.active_session_id = None;
        (tx_evt, rx_writer)
    }

    /// Prepares fresh channels for a new session and returns the thread endpoints to wire up.
    fn begin_session(&mut self) -> (Sender<ThreadEvt>, Receiver<String>) {
        self.end_session();
        let (tx_evt, rx_evt) = channel();
        let (tx_writer, rx_writer) = channel();
        self.rx_evt = rx_evt;
        self.tx_writer = Some(tx_writer);
        self.status = UnityBridgeStatus::Starting;
        self.last_loaded = None;
        self.last_manifest = None;
        self.active_session_id = None;
        self.load_key = None;
        self.sent_lineup.clear();
        self.last_state = None;
        self.last_state_at = None;
        self.camera = Self::configured_camera_mode();
        self.face = Self::configured_face();
        self.fx = Self::configured_fx();
        self.color_filter = Self::configured_color_filter();
        self.window_mode = Self::configured_window_mode();
        self.resolution = Self::configured_resolution();
        self.render_size = None;
        self.last_saved_window_size = Self::configured_window_size();
        self.last_screenshot = None;
        self.last_report = None;
        self.dev_objects.clear();
        self.dev_thumbs.clear();
        self.msaa_effective = None;
        self.xray_enabled = false;
        self.skeleton_enabled = false;
        self.dev_objects_requested = false;
        (tx_evt, rx_writer)
    }

    /// Kills any child process from a previous session right now.
    fn kill_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Decides whether an event belongs to the current load session. `manifest` and `loaded`
    /// mark a session boundary and adopt the reported id; every other event must match the
    /// active session or it is dropped as stale (logged once per event).
    fn accept_session(&mut self, parsed: &ParsedEvt) -> bool {
        // A protocol-owning session (Race 3D) filters by its own session id; the Live filter
        // would otherwise latch onto the id Unity stamps on `evt:ack` and drop every race event.
        if self.own_protocol {
            return true;
        }
        let Some(session_id) = parsed.session_id.as_deref() else {
            return true;
        };
        let boundary = matches!(&parsed.evt, UnityEvt::Loaded(_) | UnityEvt::Manifest(_));
        if boundary || self.active_session_id.is_none() {
            self.active_session_id = Some(session_id.to_string());
            return true;
        }
        if self.active_session_id.as_deref() == Some(session_id) {
            return true;
        }
        eprintln!(
            "UmaYuLive stale_session_ignored: event session {session_id} (active {})",
            self.active_session_id.as_deref().unwrap_or("")
        );
        false
    }

    /// Applies one parsed Unity event to the session state. `subtitle` carries the additive
    /// subtitle fields of an `evt:state` line (the side-car of [`ParsedEvt::subtitle`]).
    fn handle_evt(&mut self, evt: UnityEvt, subtitle: Option<UnitySubtitleEcho>) {
        match evt {
            UnityEvt::Ready { .. } => {
                self.status = UnityBridgeStatus::Connected;
                self.last_recv = Instant::now();
                self.last_ping = Instant::now() - HEARTBEAT_EVERY;
                self.auto_reconnect_attempts = 0;
                self.reconnecting = false;
                self.notice = Some(UnityNotice::Connected);
                // Flush commands that were queued while the handshake was pending.
                let queued = std::mem::take(&mut self.pending);
                for cmd in queued {
                    let _ = self.send(cmd);
                }
                // Font discovery is a per-session request: the OS font list only changes when
                // the window restarts, and the answer is one large line.
                if !self.fonts_requested {
                    self.send_get_fonts();
                }
            }
            UnityEvt::Loaded(loaded) => {
                self.last_loaded = Some(loaded);
                // The load this budget covered is over: back to the steady-state responsiveness
                // clock, and the re-attach allowance is fresh again.
                self.loading_since = None;
                self.auto_reconnect_attempts = 0;
                self.reconnecting = false;
                // The manifest of the song Unity is loading arrives before this event; keep it
                // only when it describes the same song, otherwise it belongs to a previous load.
                if self
                    .last_manifest
                    .as_ref()
                    .is_some_and(|m| i64::from(m.music_id) != loaded.music_id)
                {
                    self.last_manifest = None;
                }
                // A new song means a new DevTools inventory: drop the previous objects and
                // thumbnails so the DevTools plug-in re-requests them for this song.
                self.dev_objects.clear();
                self.dev_thumbs.clear();
                self.dev_objects_requested = false;
                // Re-apply the user's camera mode (if non-auto), facial animation and stage FX layers
                if self.camera != UnityCameraMode::Auto {
                    let _ = self.send(json!({ "cmd": "set_camera", "mode": self.camera.as_str() }));
                }
                let _ = self.send(json!({
                    "cmd": "set_fx",
                    "face": self.face,
                    "stage": self.fx.stage,
                    "cyalume": self.fx.cyalume,
                    "monitor": self.fx.monitor,
                    "laser": self.fx.laser,
                }));
                // Automatically sync current FPS, lyrics, FOV distance, color filter and window mode
                let _ = self.send(json!({ "cmd": "set_fps", "fps": self.fps }));
                let _ = self.send(json!({ "cmd": "set_lyrics", "enabled": self.lyrics_enabled }));
                let _ = self.send(json!({ "cmd": "set_fov_dist", "dist": self.fov_dist }));
                let _ =
                    self.send(json!({ "cmd": "set_filter", "filter": self.color_filter.as_str() }));
                let _ = self.send(json!({ "cmd": "set_brightness", "ev": self.brightness }));
                let _ = self.send(json!({ "cmd": "set_saturation", "v": self.saturation }));
                let _ = self.send(json!({ "cmd": "set_bloom", "rate": self.bloom_rate }));
                let _ = self.send(json!({ "cmd": "set_color_depth", "v": self.color_depth }));
                let unity_window_mode = self
                    .last_state
                    .and_then(|s| s.window_mode)
                    .or(self.last_launched_window_mode);
                if unity_window_mode != Some(self.window_mode) {
                    let sent = self.send(
                        json!({ "cmd": "set_window_mode", "mode": self.window_mode.as_str() }),
                    );
                    if sent {
                        self.window_mode_switch_until =
                            Some(Instant::now() + WINDOW_MODE_SWITCH_GRACE);
                    }
                }
                let _ = self.send(json!({ "cmd": "set_msaa", "level": self.msaa }));
                // Re-apply the optional graphics tuning so a song switch never loses the
                // Anti-Aliasing / Lighting rows the user already dialled in.
                let _ = self.send(self.aa_payload());
                let _ = self.send(self.lighting_fx_payload());
                // Re-apply the DevTools visibility overrides saved for this song (the file
                // lives outside the game install; Unity only receives values via IPC).
                if crate::gamelive::devtools::devtools_enabled() {
                    let overrides = crate::gamelive::devtools::song_overrides_for(loaded.music_id);
                    if !overrides.is_empty() {
                        let _ = self.send_dev_overrides(loaded.music_id, &overrides);
                    }
                    // The companion starts every load with Post-Film off, so the DevTools
                    // toggle is re-applied here and a song switch never drifts from the Rust
                    // source of truth.
                    let _ = self.send(json!({
                        "cmd": "dev_set_postfilm_color",
                        "on": self.postfilm_color_enabled,
                    }));
                }
            }
            UnityEvt::State(state) => {
                self.last_state = Some(state);
                self.last_state_at = Some(Instant::now());
                if let Some(mode) = state.camera {
                    self.camera = mode;
                }
                if let Some(face) = state.face {
                    self.face = face;
                }
                if let Some(on) = state.stage {
                    self.fx.stage = on;
                }
                if let Some(on) = state.cyalume {
                    self.fx.cyalume = on;
                }
                if let Some(on) = state.monitor {
                    self.fx.monitor = on;
                }
                if let Some(on) = state.laser {
                    self.fx.laser = on;
                }
                if let Some(fps) = state.fps {
                    self.fps = fps;
                }
                if let Some(lyrics) = state.lyrics_enabled {
                    self.lyrics_enabled = lyrics;
                }
                if let Some(muted) = state.muted {
                    self.muted = muted;
                }
                if let Some(dist) = state.fov_dist {
                    self.fov_dist = dist;
                }
                if let Some(cf) = state.color_filter {
                    self.color_filter = cf;
                    crate::settings::set(
                        "gamelive_color_filter",
                        serde_json::Value::String(cf.as_str().to_string()),
                    );
                }
                if let Some(b) = state.brightness {
                    self.brightness = b;
                }
                if let Some(s) = state.saturation {
                    self.saturation = s;
                }
                if let Some(br) = state.bloom_rate {
                    self.bloom_rate = br;
                }
                if let Some(cd) = state.color_depth {
                    self.color_depth = cd;
                }
                let switching_window_mode = self
                    .window_mode_switch_until
                    .is_some_and(|deadline| Instant::now() < deadline);
                if !switching_window_mode {
                    self.window_mode_switch_until = None;
                    if let Some(wm) = state.window_mode {
                        // A mode the user changed inside the Unity window (F11 / Alt+Enter) is
                        // their choice too: remember it so the next load keeps it.
                        if wm != self.window_mode && self.last_loaded.is_some() {
                            crate::settings::set(
                                SETTING_WINDOW_MODE,
                                serde_json::Value::String(wm.as_str().to_string()),
                            );
                        }
                        self.window_mode = wm;
                    }
                }
                if let Some(msaa) = state.msaa {
                    self.msaa_effective = Some(msaa);
                }
                if let Some(on) = state.smaa_enabled {
                    self.smaa_enabled = on;
                }
                if let Some(w) = state.smaa_weight {
                    self.smaa_weight = w.clamp(0.0, 1.0);
                }
                if let Some(on) = state.fxaa_enabled {
                    self.fxaa_enabled = on;
                }
                if let Some(w) = state.fxaa_weight {
                    self.fxaa_weight = w.clamp(0.0, 1.0);
                }
                if let Some(on) = state.planar_reflection_enabled {
                    self.planar_reflection_enabled = on;
                }
                if let Some(w) = state.planar_reflection_weight {
                    self.planar_reflection_weight = w.clamp(0.0, 1.0);
                }
                if let Some(on) = state.ssgi_enabled {
                    self.ssgi_enabled = on;
                }
                if let Some(w) = state.ssgi_weight {
                    self.ssgi_weight = w.clamp(0.0, 1.0);
                }
                if let Some(on) = state.ssao_enabled {
                    self.ssao_enabled = on;
                }
                if let Some(w) = state.ssao_weight {
                    self.ssao_weight = w.clamp(0.0, 1.0);
                }
                if let Some(on) = state.xray_enabled {
                    self.xray_enabled = on;
                }
                if let Some(on) = state.skeleton_enabled {
                    self.skeleton_enabled = on;
                }
                if let Some(on) = state.postfilm_color_enabled {
                    self.postfilm_color_enabled = on;
                }
                self.recording.apply_echo(&state);
                if !switching_window_mode
                    && self.window_mode == UnityWindowMode::Windowed
                    && state.window_mode.unwrap_or(self.window_mode) == UnityWindowMode::Windowed
                    && let (Some(w), Some(h)) = (state.window_w, state.window_h)
                    && Self::is_valid_window_size(w, h)
                    && self.last_saved_window_size != Some((w, h))
                    // While the layout engine arranges the stage, a windowed size echoed here is
                    // the engine's own doing: saving it would overwrite the size the user chose
                    // manually and bring it back the moment they turn auto-arrange off.
                    && !crate::window_layout::WindowLayoutConfig::load().auto_arrange
                {
                    self.last_saved_window_size = Some((w, h));
                    crate::settings::set("gamelive_window_w", serde_json::Value::from(w));
                    crate::settings::set("gamelive_window_h", serde_json::Value::from(h));
                }
                if let (Some(rw), Some(rh)) = (state.render_w, state.render_h)
                    && rw >= 320
                    && rh >= 180
                {
                    self.render_size = Some((rw, rh));
                } else if let (Some(w), Some(h)) = (state.window_w, state.window_h)
                    && w >= 320
                    && h >= 180
                {
                    self.render_size = Some((w, h));
                }
                // The custom-subtitle echo travels beside the state, not inside it.
                if let Some(echo) = subtitle {
                    self.apply_subtitle_echo(echo);
                }
            }
            UnityEvt::Manifest(manifest) => match manifest.validate() {
                Ok(()) => self.last_manifest = Some(manifest),
                Err(problems) => {
                    eprintln!("UmaYuLive manifest rejected: {}", problems.join("; "));
                }
            },
            UnityEvt::DevObjects { objects, .. } => {
                self.dev_objects = objects;
                self.dev_objects_requested = false;
            }
            UnityEvt::DevThumb { name, png_b64 } => {
                self.dev_thumbs.insert(name, png_b64);
            }
            UnityEvt::ScreenshotSaved { path } => {
                let pb = PathBuf::from(&path);
                self.last_screenshot = Some(pb);
                self.notice = Some(UnityNotice::ScreenshotSaved(path));
            }
            UnityEvt::ReportSaved { path } => {
                self.last_report = Some(PathBuf::from(path));
            }
            UnityEvt::RecordingStarted {
                path,
                width,
                height,
                fps,
                encoder,
                ..
            } => {
                let pb = PathBuf::from(&path);
                self.recording.active = true;
                self.recording.finalizing = false;
                self.recording.elapsed_secs = 0.0;
                self.recording.frames = 0;
                self.recording.dropped_frames = 0;
                self.recording.last_error = None;
                self.recording.output_path = Some(pb);
                eprintln!(
                    "UmaYuLive recording started: {path} ({width}x{height} @ {fps} fps, {encoder})"
                );
            }
            UnityEvt::RecordingSaved {
                path,
                duration_secs,
                size_bytes,
                ..
            } => {
                self.recording.active = false;
                self.recording.finalizing = false;
                self.recording.elapsed_secs = 0.0;
                self.recording.frames = 0;
                self.recording.dropped_frames = 0;
                self.recording.output_path = None;
                self.recording.last_saved = Some(PathBuf::from(&path));
                self.notice = Some(UnityNotice::RecordingSaved {
                    path,
                    size_bytes,
                    duration_secs,
                });
            }
            UnityEvt::RecordingError { code, msg } => {
                self.recording.active = false;
                self.recording.finalizing = false;
                self.recording.elapsed_secs = 0.0;
                self.recording.frames = 0;
                self.recording.dropped_frames = 0;
                self.recording.output_path = None;
                self.recording.last_error = Some(format!("{code}: {msg}"));
                self.notice = Some(UnityNotice::RecordingError { code, msg });
            }
            UnityEvt::Fonts { builtin, system } => {
                self.builtin_fonts = dedupe_names(builtin);
                self.system_fonts = dedupe_names(system);
            }
            UnityEvt::Shortcut { key } => {
                if key == "record_toggle" {
                    self.record_toggle_requested = true;
                }
                self.push_raw_event(json!({ "evt": "shortcut", "key": key }));
            }
            UnityEvt::Ack { cmd_id, ok, error } => {
                self.push_raw_event(json!({
                    "evt": "ack",
                    "cmd_id": cmd_id,
                    "ok": ok,
                    "error": error,
                }));
                if !ok {
                    eprintln!(
                        "UmaYuLive command {cmd_id} failed: {}",
                        error.as_deref().unwrap_or("no details")
                    );
                }
            }
            UnityEvt::Exited => {
                self.notice = Some(UnityNotice::Exited);
                self.end_session();
            }
            UnityEvt::Error { id, code, msg } => {
                self.push_raw_event(json!({
                    "evt": "error",
                    "id": id,
                    "code": code,
                    "msg": msg,
                }));
                self.load_key = None;
                self.loading_since = None;
                self.notice = Some(UnityNotice::Error { code, msg });
            }
            UnityEvt::Other(v) => {
                // `evt:race_ready` ends the Race 3D load; the Live path never sees it.
                if v.get("evt").and_then(Value::as_str) == Some("race_ready") {
                    self.loading_since = None;
                }
                self.push_raw_event(v);
            }
            UnityEvt::Pong { .. } => {}
        }
    }

    /// Adopts the additive `evt:state` subtitle echo into the mirrors. A missing field keeps the
    /// current value; the whole side-car is kept for the subtitle controls, and the style is
    /// sanitized so a stray wire value can never reach Unity out of range.
    fn apply_subtitle_echo(&mut self, echo: UnitySubtitleEcho) {
        let mut style = std::mem::take(&mut self.subtitle_style);
        if let Some(source) = echo.source.as_deref() {
            self.subtitle_source = SubtitleSource::from_key(source);
        }
        if let Some(track) = echo.track.as_deref() {
            self.subtitle_track = track.to_string();
        }
        if let Some(family) = echo.font_family.as_deref() {
            style.font_family = family.to_string();
        }
        if let Some(size) = echo.font_size {
            style.font_size = size;
        }
        if let Some(bold) = echo.bold {
            style.bold = bold;
        }
        if let Some(italic) = echo.italic {
            style.italic = italic;
        }
        if let Some(color) = echo.color.as_deref() {
            style.color_hex = color.to_string();
        }
        self.subtitle_style = style.sanitized();
        self.subtitle_echo = Some(echo);
    }

    /// Marks the session lost with a reason and drops the command sink.
    fn lose(&mut self, reason: String) {
        self.status = UnityBridgeStatus::Lost(reason.clone());
        self.notice = Some(UnityNotice::Lost(reason));
        self.tx_writer = None;
        self.socket_up_at = None;
        self.pending.clear();
        self.loading_since = None;
        self.reconnecting = false;
        self.auto_reconnect_attempts = 0;
    }
}

/// A Unity child process detached from its bridge so the shutdown worker can wait for it and
/// kill it off the UI thread.
pub struct UnityChildShutdown {
    child: Child,
    grace: Duration,
}

impl UnityChildShutdown {
    /// Waits for every detached child together within one shared `budget`, killing any survivor
    /// at the deadline instead of letting each one spend the whole budget in turn.
    pub fn finish_all(mut handles: Vec<Self>, budget: Duration) {
        let budget = handles
            .iter()
            .map(|handle| handle.grace)
            .min()
            .unwrap_or(budget)
            .min(budget);
        let deadline = Instant::now() + budget;
        loop {
            handles.retain_mut(|handle| {
                !matches!(handle.child.try_wait(), Ok(Some(_)) | Err(_))
            });
            if handles.is_empty() {
                return;
            }
            if Instant::now() >= deadline {
                for handle in &mut handles {
                    let _ = handle.child.kill();
                    let _ = handle.child.wait();
                }
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for UnityBridge {
    fn drop(&mut self) {
        // App teardown: the child process must never outlive UmaYu on a hard exit.
        if let Some(tx) = &self.tx_writer {
            let _ = tx.send("{\"cmd\":\"quit\",\"id\":0}".to_string());
        }
        if let Some(mut child) = self.child.take() {
            wait_or_kill(&mut child, Duration::from_secs(3));
        }
    }
}

/// Blocks up to `grace` for the child to exit on its own, then kills it.
fn wait_or_kill(child: &mut Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Ok(None) => thread::sleep(Duration::from_millis(100)),
        }
    }
}

/// Background: dial `port` until it answers or `window` elapses, then pump events; a sibling
/// writer thread drains the command channel so the UI thread never blocks on socket I/O.
fn run_connect(
    port: u16,
    window: Duration,
    tx_evt: Sender<ThreadEvt>,
    rx_writer: Receiver<String>,
) {
    let deadline = Instant::now() + window;
    let stream = loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => break s,
            Err(e) => {
                if Instant::now() >= deadline {
                    let _ = tx_evt.send(ThreadEvt::ConnectFailed(e.to_string()));
                    return;
                }
                thread::sleep(Duration::from_millis(400));
            }
        }
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let Ok(read_half) = stream.try_clone() else {
        let _ = tx_evt.send(ThreadEvt::ConnectFailed("could not split socket".into()));
        return;
    };
    let tx_writer_evt = tx_evt.clone();
    thread::spawn(move || {
        let mut stream = stream;
        while let Ok(line) = rx_writer.recv() {
            let mut buf = line.into_bytes();
            buf.push(b'\n');
            if stream.write_all(&buf).is_err() || stream.flush().is_err() {
                let _ = tx_writer_evt.send(ThreadEvt::SocketDown("write failed".into()));
                return;
            }
        }
        // The UI side hung up: half-close so Unity (and the reader below) can wind down.
        let _ = stream.shutdown(Shutdown::Write);
    });
    // This thread becomes the blocking reader; any traffic keeps the heartbeat alive.
    let _ = tx_evt.send(ThreadEvt::SocketUp);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                let _ = tx_evt.send(ThreadEvt::SocketDown("connection closed".into()));
                return;
            }
            Ok(_) => {
                if let Some(evt) = parse_evt(&line)
                    && tx_evt.send(ThreadEvt::Line(evt)).is_err()
                {
                    return; // The UI side is gone.
                }
            }
            Err(e) => {
                let _ = tx_evt.send(ThreadEvt::SocketDown(e.to_string()));
                return;
            }
        }
    }
}

/// Parses one `evt` line from Unity; `None` for blank or invalid lines.
fn parse_evt(line: &str) -> Option<ParsedEvt> {
    let v: Value = serde_json::from_str(line.trim()).ok()?;
    let evt = v.get("evt")?.as_str()?;
    let session_id = v
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut subtitle = None;
    let evt = match evt {
        "ready" => UnityEvt::Ready {
            version: v
                .get("version")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        "pong" => UnityEvt::Pong {
            id: v.get("id").and_then(Value::as_i64).unwrap_or(0),
        },
        "loaded" => UnityEvt::Loaded(UnityLoaded {
            music_id: v.get("music_id").and_then(Value::as_i64).unwrap_or(0),
            duration_secs: v
                .get("duration_secs")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            member_count: v.get("member_count").and_then(Value::as_i64).unwrap_or(0),
        }),
        "manifest" => match serde_json::from_value::<LiveManifest>(v.clone()) {
            Ok(manifest) => UnityEvt::Manifest(manifest),
            Err(err) => {
                eprintln!("UmaYuLive manifest parse failed: {err}");
                UnityEvt::Other(v)
            }
        },
        "state" => {
            subtitle = UnitySubtitleEcho::from_state(&v);
            UnityEvt::State(UnityState {
                playing: v.get("playing").and_then(Value::as_bool).unwrap_or(false),
                pos_secs: v.get("pos_secs").and_then(Value::as_f64).unwrap_or(0.0),
                camera: v
                    .get("camera_mode")
                    .and_then(Value::as_str)
                    .and_then(UnityCameraMode::from_wire),
                face: v.get("face_enabled").and_then(Value::as_bool),
                stage: v.get("stage_enabled").and_then(Value::as_bool),
                cyalume: v.get("cyalume_enabled").and_then(Value::as_bool),
                monitor: v.get("monitor_enabled").and_then(Value::as_bool),
                laser: v.get("laser_enabled").and_then(Value::as_bool),
                fps: v.get("fps").and_then(Value::as_u64).map(|n| n as u32),
                lyrics_enabled: v.get("lyrics_enabled").and_then(Value::as_bool),
                muted: v.get("muted").and_then(Value::as_bool),
                fov_dist: v.get("fov_dist").and_then(Value::as_f64).map(|d| d as f32),
                color_filter: v
                    .get("color_filter")
                    .and_then(Value::as_str)
                    .and_then(UnityColorFilter::from_wire),
                brightness: v
                    .get("brightness")
                    .and_then(Value::as_f64)
                    .map(|d| d as f32),
                saturation: v
                    .get("saturation")
                    .and_then(Value::as_f64)
                    .map(|d| d as f32),
                bloom_rate: v
                    .get("bloom_rate")
                    .and_then(Value::as_f64)
                    .map(|d| d as f32),
                color_depth: v
                    .get("color_depth")
                    .and_then(Value::as_f64)
                    .map(|d| d as f32),
                window_mode: v
                    .get("window_mode")
                    .and_then(Value::as_str)
                    .and_then(UnityWindowMode::from_str_opt),
                window_w: v.get("window_w").and_then(Value::as_u64).map(|n| n as u32),
                window_h: v.get("window_h").and_then(Value::as_u64).map(|n| n as u32),
                render_w: v.get("render_w").and_then(Value::as_u64).map(|n| n as u32),
                render_h: v.get("render_h").and_then(Value::as_u64).map(|n| n as u32),
                msaa: v.get("msaa").and_then(Value::as_u64).map(|n| n as u32),
                smaa_enabled: v.get("smaa_enabled").and_then(Value::as_bool),
                smaa_weight: v
                    .get("smaa_weight")
                    .and_then(Value::as_f64)
                    .map(|w| w as f32),
                fxaa_enabled: v.get("fxaa_enabled").and_then(Value::as_bool),
                fxaa_weight: v
                    .get("fxaa_weight")
                    .and_then(Value::as_f64)
                    .map(|w| w as f32),
                planar_reflection_enabled: v
                    .get("planar_reflection_enabled")
                    .and_then(Value::as_bool),
                planar_reflection_weight: v
                    .get("planar_reflection_weight")
                    .and_then(Value::as_f64)
                    .map(|w| w as f32),
                ssgi_enabled: v.get("ssgi_enabled").and_then(Value::as_bool),
                ssgi_weight: v
                    .get("ssgi_weight")
                    .and_then(Value::as_f64)
                    .map(|w| w as f32),
                ssao_enabled: v.get("ssao_enabled").and_then(Value::as_bool),
                ssao_weight: v
                    .get("ssao_weight")
                    .and_then(Value::as_f64)
                    .map(|w| w as f32),
                xray_enabled: v.get("xray_enabled").and_then(Value::as_bool),
                skeleton_enabled: v.get("skeleton_enabled").and_then(Value::as_bool),
                postfilm_color_enabled: v.get("postfilm_color_enabled").and_then(Value::as_bool),
                recording: v.get("recording").and_then(Value::as_bool),
                recording_finalizing: v.get("recording_finalizing").and_then(Value::as_bool),
                recording_secs: v.get("recording_secs").and_then(Value::as_f64),
                recording_frames: v.get("recording_frames").and_then(Value::as_u64),
                recording_dropped: v.get("recording_dropped").and_then(Value::as_u64),
            })
        }
        "dev_objects" => UnityEvt::DevObjects {
            music_id: v.get("music_id").and_then(Value::as_i64).unwrap_or(0),
            objects: v
                .get("objects")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|o| {
                            Some(DevObjectInfo {
                                name: o.get("name")?.as_str()?.to_string(),
                                kind: o
                                    .get("kind")
                                    .and_then(Value::as_str)
                                    .unwrap_or("stage")
                                    .to_string(),
                                active: o.get("active").and_then(Value::as_bool).unwrap_or(false),
                                windows: o
                                    .get("windows")
                                    .and_then(Value::as_array)
                                    .map(|ws| {
                                        ws.iter()
                                            .filter_map(|w| {
                                                Some((
                                                    w.get("start")?.as_f64()?,
                                                    w.get("end")?.as_f64()?,
                                                ))
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                                has_thumb: o
                                    .get("has_thumb")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default(),
        },
        "dev_thumb" => UnityEvt::DevThumb {
            name: v
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            png_b64: v
                .get("png_b64")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        },
        "screenshot_saved" => UnityEvt::ScreenshotSaved {
            path: v
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        "report_saved" => UnityEvt::ReportSaved {
            path: v
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        "fonts" => {
            // Older Unity builds answer with one flat `fonts` array; newer ones split the
            // bundled families from the OS ones.
            let mut builtin = name_list(&v, "builtin");
            if builtin.is_empty() {
                builtin = name_list(&v, "fonts");
            }
            UnityEvt::Fonts {
                builtin,
                system: name_list(&v, "system"),
            }
        }
        "recording_started" => UnityEvt::RecordingStarted {
            session_id: v
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            path: v
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            width: v.get("width").and_then(Value::as_u64).unwrap_or(0) as u32,
            height: v.get("height").and_then(Value::as_u64).unwrap_or(0) as u32,
            fps: v.get("fps").and_then(Value::as_u64).unwrap_or(0) as u32,
            encoder: v
                .get("encoder")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        "recording_saved" => UnityEvt::RecordingSaved {
            path: v
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            duration_secs: v
                .get("duration_secs")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            size_bytes: v.get("size_bytes").and_then(Value::as_u64).unwrap_or(0),
            width: v.get("width").and_then(Value::as_u64).unwrap_or(0) as u32,
            height: v.get("height").and_then(Value::as_u64).unwrap_or(0) as u32,
            fps: v.get("fps").and_then(Value::as_u64).unwrap_or(0) as u32,
            encoder: v
                .get("encoder")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        "recording_error" => UnityEvt::RecordingError {
            code: v
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            msg: v
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        "shortcut" => UnityEvt::Shortcut {
            key: v
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        "error" => UnityEvt::Error {
            id: v.get("id").and_then(Value::as_i64),
            code: v
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            msg: v
                .get("msg")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        },
        "exited" => UnityEvt::Exited,
        "ack" => UnityEvt::Ack {
            cmd_id: v.get("cmd_id").and_then(Value::as_i64).unwrap_or(0),
            ok: v.get("ok").and_then(Value::as_bool).unwrap_or(true),
            error: v.get("error").and_then(Value::as_str).map(str::to_string),
        },
        _ => UnityEvt::Other(v),
    };
    Some(ParsedEvt {
        session_id,
        evt,
        subtitle,
    })
}

/// Reads a JSON array of names into trimmed, non-empty strings, in payload order; a missing or
/// non-array key yields nothing.
fn name_list(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Trims, drops empties and removes repeats (case-insensitively) while keeping the payload
/// order, so the font pickers never list the same family twice.
fn dedupe_names(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for name in names {
        let name = name.trim();
        if name.is_empty() || kept.iter().any(|seen| seen.eq_ignore_ascii_case(name)) {
            continue;
        }
        kept.push(name.to_string());
    }
    kept
}

/// One-shot connection probe for the Settings "Test connection" button: dials a running Unity
/// window, sends `ping`, and reports the first reply (or the failure) over the returned channel.
/// The Unity server serves a single client at a time — only probe while no bridge session owns it.
pub fn start_probe(port: u16) -> Receiver<Result<String, String>> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let deadline = Instant::now() + ATTACH_CONNECT_WINDOW;
        let mut stream = loop {
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(s) => break s,
                Err(e) => {
                    if Instant::now() >= deadline {
                        let _ = tx.send(Err(e.to_string()));
                        return;
                    }
                    thread::sleep(Duration::from_millis(250));
                }
            }
        };
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let Ok(read_half) = stream.try_clone() else {
            let _ = tx.send(Err("could not split socket".into()));
            return;
        };
        let req = json!({"id": 1, "cmd": "ping"}).to_string();
        let mut buf = req.into_bytes();
        buf.push(b'\n');
        if stream.write_all(&buf).is_err() || stream.flush().is_err() {
            let _ = tx.send(Err("write failed".into()));
            return;
        }
        drop(stream);
        let mut reader = BufReader::new(read_half);
        let mut line = String::new();
        let result = match reader.read_line(&mut line) {
            Ok(0) => Err("connection closed".into()),
            Ok(_) => parse_evt(&line)
                .map(|parsed| Ok(describe_evt(&parsed.evt)))
                .unwrap_or_else(|| Err("invalid reply".into())),
            Err(e) => Err(e.to_string()),
        };
        let _ = tx.send(result);
    });
    rx
}

/// Short human description of a probe reply — any event proves the server is alive.
fn describe_evt(evt: &UnityEvt) -> String {
    match evt {
        UnityEvt::Ready { version } => format!("ready v{version}"),
        UnityEvt::Pong { id } => format!("pong #{id}"),
        UnityEvt::Loaded(l) => format!("live #{} ({}s)", l.music_id, l.duration_secs as u64),
        UnityEvt::Manifest(m) => format!("manifest #{}", m.music_id),
        UnityEvt::State(s) => format!(
            "{} @ {}s",
            if s.playing { "playing" } else { "paused" },
            s.pos_secs as u64
        ),
        _ => "alive".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected_bridge() -> (UnityBridge, Receiver<String>) {
        let mut bridge = UnityBridge::new();
        let (tx_writer, rx_writer) = channel();
        bridge.status = UnityBridgeStatus::Connected;
        bridge.tx_writer = Some(tx_writer);
        (bridge, rx_writer)
    }

    #[test]
    fn graphics_payloads_carry_every_toggle_and_weight() {
        let (mut bridge, _rx_writer) = connected_bridge();
        bridge.smaa_enabled = true;
        bridge.smaa_weight = 0.6;
        bridge.fxaa_enabled = true;
        bridge.fxaa_weight = 0.3;
        bridge.planar_reflection_enabled = true;
        bridge.planar_reflection_weight = 0.25;
        bridge.ssgi_enabled = true;
        bridge.ssgi_weight = 0.4;
        bridge.ssao_enabled = true;
        bridge.ssao_weight = 0.9;

        let aa = bridge.aa_payload();
        assert_eq!(aa.get("cmd").and_then(Value::as_str), Some("set_aa"));
        assert_eq!(aa.get("smaa_enabled").and_then(Value::as_bool), Some(true));
        assert_eq!(
            aa.get("smaa_weight").and_then(Value::as_f64),
            Some(f64::from(0.6_f32))
        );
        assert_eq!(aa.get("fxaa_enabled").and_then(Value::as_bool), Some(true));
        assert_eq!(
            aa.get("fxaa_weight").and_then(Value::as_f64),
            Some(f64::from(0.3_f32))
        );

        let fx = bridge.lighting_fx_payload();
        assert_eq!(
            fx.get("cmd").and_then(Value::as_str),
            Some("set_lighting_fx")
        );
        for (key, expected) in [
            ("planar_reflection_enabled", 1u8),
            ("ssgi_enabled", 1),
            ("ssao_enabled", 1),
        ] {
            assert_eq!(
                fx.get(key).and_then(Value::as_bool),
                Some(expected == 1),
                "{key} missing from the set_lighting_fx payload"
            );
        }
        assert_eq!(
            fx.get("planar_reflection_weight").and_then(Value::as_f64),
            Some(f64::from(0.25_f32))
        );
        assert_eq!(
            fx.get("ssgi_weight").and_then(Value::as_f64),
            Some(f64::from(0.4_f32))
        );
        assert_eq!(
            fx.get("ssao_weight").and_then(Value::as_f64),
            Some(f64::from(0.9_f32))
        );
    }

    #[test]
    fn weight_setters_clamp_and_send_partial_updates() {
        let (mut bridge, rx_writer) = connected_bridge();
        assert!(bridge.set_smaa_weight(4.5));
        assert_eq!(bridge.smaa_weight, 1.0);
        assert!(bridge.set_ssao_weight(-2.0));
        assert_eq!(bridge.ssao_weight, 0.0);

        let sent: Vec<Value> = rx_writer
            .try_iter()
            .filter_map(|line| serde_json::from_str(&line).ok())
            .collect();
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent[0].get("cmd").and_then(Value::as_str),
            Some("set_aa"),
            "the SMAA weight must travel in set_aa"
        );
        assert_eq!(sent[0]["smaa_weight"], json!(1.0));
        assert!(sent[0].get("fxaa_weight").is_none(), "partial update only");
        assert_eq!(
            sent[1].get("cmd").and_then(Value::as_str),
            Some("set_lighting_fx")
        );
        assert_eq!(sent[1]["ssao_weight"], json!(0.0));
    }

    #[test]
    fn msaa_toggle_restores_last_nonzero_level() {
        assert_eq!(UnityBridge::msaa_toggle_level(8, false), 0);
        assert_eq!(UnityBridge::msaa_toggle_level(8, true), 8);
        assert_eq!(UnityBridge::msaa_toggle_level(2, true), 2);
        assert_eq!(DEFAULT_MSAA, 4);
        assert_eq!(DEFAULT_SMAA_WEIGHT, 0.75);
        assert_eq!(DEFAULT_FXAA_WEIGHT, 0.75);
        assert_eq!(DEFAULT_PLANAR_REFLECTION_WEIGHT, 0.45);
        assert_eq!(DEFAULT_SSGI_WEIGHT, 0.50);
        assert_eq!(DEFAULT_SSAO_WEIGHT, 0.50);
    }

    #[test]
    fn sanitize_window_size_rejects_abnormal_and_square() {
        assert_eq!(UnityBridge::sanitize_window_size(1280, 720), (1280, 720));
        assert_eq!(UnityBridge::sanitize_window_size(1920, 1080), (1920, 1080));
        assert_eq!(UnityBridge::sanitize_window_size(200, 200), (1280, 720));
        assert_eq!(UnityBridge::sanitize_window_size(1000, 1000), (1280, 720));
        assert_eq!(UnityBridge::sanitize_window_size(300, 720), (1280, 720));
        assert_eq!(UnityBridge::sanitize_window_size(2560, 400), (1280, 720));
    }

    #[test]
    fn evt_loaded_skips_redundant_set_window_mode_when_already_synced() {
        let (mut bridge, rx_writer) = connected_bridge();
        bridge.window_mode = UnityWindowMode::Borderless;
        bridge.last_state = Some(UnityState {
            playing: false,
            pos_secs: 0.0,
            camera: None,
            face: None,
            stage: None,
            cyalume: None,
            monitor: None,
            laser: None,
            fps: None,
            lyrics_enabled: None,
            muted: None,
            fov_dist: None,
            color_filter: None,
            brightness: None,
            saturation: None,
            bloom_rate: None,
            color_depth: None,
            window_mode: Some(UnityWindowMode::Borderless),
            msaa: None,
            smaa_enabled: None,
            smaa_weight: None,
            fxaa_enabled: None,
            fxaa_weight: None,
            planar_reflection_enabled: None,
            planar_reflection_weight: None,
            ssgi_enabled: None,
            ssgi_weight: None,
            ssao_enabled: None,
            ssao_weight: None,
            xray_enabled: None,
            skeleton_enabled: None,
            postfilm_color_enabled: None,
            window_w: None,
            window_h: None,
            render_w: None,
            render_h: None,
            recording: None,
            recording_finalizing: None,
            recording_secs: None,
            recording_frames: None,
            recording_dropped: None,
        });

        bridge.handle_evt(
            UnityEvt::Loaded(UnityLoaded {
                music_id: 1001,
                duration_secs: 120.0,
                member_count: 3,
            }),
            None,
        );

        let sent_cmds: Vec<Value> = rx_writer
            .try_iter()
            .filter_map(|line| serde_json::from_str(&line).ok())
            .collect();
        assert!(
            !sent_cmds
                .iter()
                .any(|c| c.get("cmd").and_then(Value::as_str) == Some("set_window_mode")),
            "set_window_mode should not be re-sent when Unity already reports the matching mode"
        );
    }

    #[test]
    fn evt_state_during_switch_grace_does_not_overwrite_window_mode_or_size() {
        let (mut bridge, _rx_writer) = connected_bridge();
        bridge.window_mode = UnityWindowMode::Windowed;
        bridge.last_saved_window_size = Some((1280, 720));
        assert!(bridge.set_window_mode(UnityWindowMode::Borderless));
        assert!(bridge.window_mode_switch_until.is_some());

        // Simulate a stale in-flight evt:state arriving right after set_window_mode.
        bridge.handle_evt(
            UnityEvt::State(UnityState {
                playing: true,
                pos_secs: 1.0,
                camera: None,
                face: None,
                stage: None,
                cyalume: None,
                monitor: None,
                laser: None,
                fps: None,
                lyrics_enabled: None,
                muted: None,
                fov_dist: None,
                color_filter: None,
                brightness: None,
                saturation: None,
                bloom_rate: None,
                color_depth: None,
                window_mode: Some(UnityWindowMode::Windowed),
                msaa: None,
                smaa_enabled: None,
                smaa_weight: None,
                fxaa_enabled: None,
                fxaa_weight: None,
                planar_reflection_enabled: None,
                planar_reflection_weight: None,
                ssgi_enabled: None,
                ssgi_weight: None,
                ssao_enabled: None,
                ssao_weight: None,
                xray_enabled: None,
                skeleton_enabled: None,
                postfilm_color_enabled: None,
                window_w: Some(1920),
                window_h: Some(1009),
                render_w: None,
                render_h: None,
                recording: None,
                recording_finalizing: None,
                recording_secs: None,
                recording_frames: None,
                recording_dropped: None,
            }),
            None,
        );

        assert_eq!(bridge.window_mode, UnityWindowMode::Borderless);
        assert_eq!(bridge.last_saved_window_size, Some((1280, 720)));
    }

    #[test]
    fn resolution_preset_round_trip_and_payload_serialization() {
        for preset in UnityResolutionPreset::ALL {
            let wire = preset.as_str();
            assert_eq!(
                UnityResolutionPreset::from_str_opt(wire),
                Some(preset),
                "round-trip failed for {wire}"
            );
            assert_eq!(
                UnityResolutionPreset::from_str_opt(&format!("  {} ", wire.to_uppercase())),
                Some(preset)
            );
            assert!(!preset.short_label().is_empty());
        }
        for mode in UnityWindowMode::ALL {
            assert_eq!(UnityWindowMode::from_str_opt(mode.as_str()), Some(mode));
            assert!(!mode.icon().is_empty());
            assert!(!mode.label().is_empty());
            assert!(!mode.tooltip().is_empty());
        }
        assert_eq!(UnityResolutionPreset::from_str_opt("unknown"), None);

        assert_eq!(
            UnityResolutionPreset::Auto.set_resolution_payload(),
            json!({ "cmd": "set_resolution", "width": 0, "height": 0 })
        );
        assert_eq!(
            UnityResolutionPreset::Fhd1080.set_resolution_payload(),
            json!({ "cmd": "set_resolution", "width": 1920, "height": 1080 })
        );
        assert_eq!(
            UnityResolutionPreset::Uhd4k.set_resolution_payload(),
            json!({ "cmd": "set_resolution", "width": 3840, "height": 2160 })
        );
    }

    #[test]
    fn set_resolution_sends_command_and_updates_state() {
        let (mut bridge, rx_writer) = connected_bridge();
        assert!(bridge.set_resolution_with_persist(UnityResolutionPreset::Qhd1440, false));
        assert_eq!(bridge.resolution(), UnityResolutionPreset::Qhd1440);
        assert!(bridge.window_mode_switch_until.is_some());

        let sent_cmds: Vec<Value> = rx_writer
            .try_iter()
            .filter_map(|line| serde_json::from_str(&line).ok())
            .collect();
        let res_cmd = sent_cmds
            .iter()
            .find(|c| c.get("cmd").and_then(Value::as_str) == Some("set_resolution"))
            .expect("expected set_resolution IPC command");
        assert_eq!(res_cmd.get("width").and_then(Value::as_u64), Some(2560));
        assert_eq!(res_cmd.get("height").and_then(Value::as_u64), Some(1440));

        let parsed = parse_evt(
            r#"{"evt":"state","playing":true,"pos_secs":1.5,"window_mode":"borderless","render_w":2560,"render_h":1440}"#,
        )
        .expect("expected parsed evt:state");
        let subtitle = parsed.subtitle;
        if let UnityEvt::State(st) = parsed.evt {
            bridge.handle_evt(UnityEvt::State(st), subtitle);
        } else {
            panic!("expected State event");
        }
        assert_eq!(bridge.active_render_size(), Some((2560, 1440)));
    }

    #[test]
    fn state_parses_the_additive_muted_field() {
        // Unity builds from this phase report `muted`; older ones simply omit it.
        let with_field = parse_evt(r#"{"evt":"state","playing":true,"pos_secs":2.0,"muted":true}"#)
            .expect("expected parsed evt:state");
        match with_field.evt {
            UnityEvt::State(state) => assert_eq!(state.muted, Some(true)),
            other => panic!("expected State event, got {other:?}"),
        }

        let without_field = parse_evt(r#"{"evt":"state","playing":false,"pos_secs":0.0}"#)
            .expect("expected parsed evt:state");
        match without_field.evt {
            UnityEvt::State(state) => assert_eq!(state.muted, None),
            other => panic!("expected State event, got {other:?}"),
        }
    }

    #[test]
    fn set_mute_sends_the_command_and_keeps_the_flag_in_sync() {
        let (mut bridge, rx_writer) = connected_bridge();
        assert!(bridge.set_mute(true));
        assert!(bridge.muted());

        let sent: Vec<Value> = rx_writer
            .try_iter()
            .filter_map(|line| serde_json::from_str(&line).ok())
            .collect();
        let mute_cmd = sent
            .iter()
            .find(|c| c.get("cmd").and_then(Value::as_str) == Some("set_mute"))
            .expect("expected a set_mute command");
        assert_eq!(mute_cmd.get("muted").and_then(Value::as_bool), Some(true));

        // Unity's echo is authoritative if it disagrees.
        bridge.handle_evt(
            UnityEvt::State(UnityState {
                playing: true,
                pos_secs: 0.0,
                camera: None,
                face: None,
                stage: None,
                cyalume: None,
                monitor: None,
                laser: None,
                fps: None,
                lyrics_enabled: None,
                muted: Some(false),
                fov_dist: None,
                color_filter: None,
                brightness: None,
                saturation: None,
                bloom_rate: None,
                color_depth: None,
                window_mode: None,
                msaa: None,
                smaa_enabled: None,
                smaa_weight: None,
                fxaa_enabled: None,
                fxaa_weight: None,
                planar_reflection_enabled: None,
                planar_reflection_weight: None,
                ssgi_enabled: None,
                ssgi_weight: None,
                ssao_enabled: None,
                ssao_weight: None,
                xray_enabled: None,
                skeleton_enabled: None,
                postfilm_color_enabled: None,
                window_w: None,
                window_h: None,
                render_w: None,
                render_h: None,
                recording: None,
                recording_finalizing: None,
                recording_secs: None,
                recording_frames: None,
                recording_dropped: None,
            }),
            None,
        );
        assert!(!bridge.muted());
    }
    #[test]
    fn set_custom_lyrics_sends_the_documented_payload_and_mirrors_state() {
        let (mut bridge, rx_writer) = connected_bridge();
        let cues = vec![
            SubtitleCue::new(1_000, 2_500, "First line"),
            SubtitleCue::new(3_000, 4_000, "Second line"),
        ];
        assert!(bridge.send_custom_lyrics(1181, SubtitleSource::Custom, Some("vi (.srt)"), &cues));

        let sent: Vec<Value> = rx_writer
            .try_iter()
            .filter_map(|line| serde_json::from_str(&line).ok())
            .collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["cmd"], json!("set_custom_lyrics"));
        assert_eq!(sent[0]["music_id"], json!(1181));
        assert_eq!(sent[0]["source"], json!("custom"));
        assert_eq!(sent[0]["track_label"], json!("vi (.srt)"));
        assert_eq!(
            sent[0]["cues"],
            json!([
                { "start_ms": 1_000, "end_ms": 2_500, "text": "First line" },
                { "start_ms": 3_000, "end_ms": 4_000, "text": "Second line" },
            ])
        );
        assert_eq!(bridge.subtitle_source, SubtitleSource::Custom);
        assert_eq!(bridge.subtitle_track, "vi (.srt)");

        // The game track travels with an empty cue list, so Unity falls back to its own lyrics.
        assert!(bridge.send_custom_lyrics(1181, SubtitleSource::Game, None, &cues));
        let sent: Vec<Value> = rx_writer
            .try_iter()
            .filter_map(|line| serde_json::from_str(&line).ok())
            .collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["source"], json!("game"));
        assert_eq!(sent[0]["cues"], json!([]));
        assert!(sent[0].get("track_label").is_none(), "no label to send");
        assert_eq!(bridge.subtitle_source, SubtitleSource::Game);
        assert!(bridge.subtitle_track.is_empty());
    }

    #[test]
    fn set_lyrics_style_sends_the_sanitized_style_and_mirrors_it() {
        let (mut bridge, rx_writer) = connected_bridge();
        let style = SubtitleFontStyle {
            font_family: "Liberation Sans".to_string(),
            font_size: 99,
            bold: false,
            italic: true,
            color_hex: "ffd866".to_string(),
        };
        assert!(bridge.send_lyrics_style(&style));

        let sent: Vec<Value> = rx_writer
            .try_iter()
            .filter_map(|line| serde_json::from_str(&line).ok())
            .collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["cmd"], json!("set_lyrics_style"));
        assert_eq!(sent[0]["font_family"], json!("Liberation Sans"));
        assert_eq!(sent[0]["font_size"], json!(36));
        assert_eq!(sent[0]["bold"], json!(false));
        assert_eq!(sent[0]["italic"], json!(true));
        assert_eq!(sent[0]["color"], json!("#FFD866"));
        assert_eq!(bridge.subtitle_style.font_size, 36);
        assert_eq!(bridge.subtitle_style.color_hex, "#FFD866");
    }

    #[test]
    fn evt_fonts_fill_the_font_lists_and_evt_state_fills_the_subtitle_echo() {
        let (mut bridge, _rx_writer) = connected_bridge();
        let fonts = parse_evt(
            r#"{"evt":"fonts","builtin":["Noto Sans"," Noto Sans ","","Liberation Sans"],"system":["Segoe UI"]}"#,
        )
        .expect("expected parsed evt:fonts");
        match fonts.evt {
            UnityEvt::Fonts { builtin, system } => {
                bridge.handle_evt(UnityEvt::Fonts { builtin, system }, None);
            }
            other => panic!("expected a Fonts event, got {other:?}"),
        }
        assert_eq!(bridge.builtin_fonts, vec!["Noto Sans", "Liberation Sans"]);
        assert_eq!(bridge.system_fonts, vec!["Segoe UI"]);

        // Older builds answer with one flat `fonts` array instead of `builtin`.
        let flat = parse_evt(r#"{"evt":"fonts","fonts":["Segoe UI","Segoe UI","Consolas"]}"#)
            .expect("expected parsed evt:fonts");
        match flat.evt {
            UnityEvt::Fonts { builtin, system } => {
                bridge.handle_evt(UnityEvt::Fonts { builtin, system }, None);
            }
            other => panic!("expected a Fonts event, got {other:?}"),
        }
        assert_eq!(bridge.builtin_fonts, vec!["Segoe UI", "Consolas"]);
        assert!(bridge.system_fonts.is_empty());

        let state = parse_evt(
            r#"{"evt":"state","playing":true,"pos_secs":1.0,"subtitle_source":"custom","subtitle_track":"vi (.srt)","subtitle_font":"Noto Sans CJK","subtitle_font_size":22,"subtitle_bold":false,"subtitle_italic":true,"subtitle_color":"ffd866"}"#,
        )
        .expect("expected parsed evt:state");
        let subtitle = state.subtitle.expect("the echo must travel with the state");
        assert_eq!(subtitle.color.as_deref(), Some("ffd866"));
        match state.evt {
            UnityEvt::State(st) => bridge.handle_evt(UnityEvt::State(st), Some(subtitle)),
            other => panic!("expected State event, got {other:?}"),
        }

        assert_eq!(
            bridge.subtitle_echo,
            Some(UnitySubtitleEcho {
                source: Some("custom".to_string()),
                track: Some("vi (.srt)".to_string()),
                font_family: Some("Noto Sans CJK".to_string()),
                font_size: Some(22),
                bold: Some(false),
                italic: Some(true),
                color: Some("ffd866".to_string()),
            })
        );
        assert_eq!(bridge.subtitle_source, SubtitleSource::Custom);
        assert_eq!(bridge.subtitle_track, "vi (.srt)");
        assert_eq!(bridge.subtitle_style.font_family, "Noto Sans CJK");
        assert_eq!(bridge.subtitle_style.font_size, 22);
        assert!(!bridge.subtitle_style.bold);
        assert!(bridge.subtitle_style.italic);
        assert_eq!(bridge.subtitle_style.color_hex, "#FFD866");

        // A plain state carries no subtitle keys: the mirrors keep their values untouched.
        let plain = parse_evt(r#"{"evt":"state","playing":false,"pos_secs":0.0}"#)
            .expect("expected parsed evt:state");
        assert!(plain.subtitle.is_none());
        match plain.evt {
            UnityEvt::State(st) => bridge.handle_evt(UnityEvt::State(st), plain.subtitle),
            other => panic!("expected State event, got {other:?}"),
        }
        assert_eq!(bridge.subtitle_source, SubtitleSource::Custom);
        assert_eq!(bridge.subtitle_track, "vi (.srt)");
        assert_eq!(bridge.subtitle_style.font_size, 22);
    }

    #[test]
    fn end_session_clears_the_subtitle_mirrors_and_the_font_lists() {
        let (mut bridge, _rx_writer) = connected_bridge();
        bridge.subtitle_source = SubtitleSource::Custom;
        bridge.subtitle_track = "vi (.srt)".to_string();
        bridge.subtitle_style = SubtitleFontStyle {
            font_family: "Liberation Sans".to_string(),
            font_size: 30,
            bold: false,
            italic: true,
            color_hex: "#7DD3FC".to_string(),
        };
        bridge.subtitle_echo = Some(UnitySubtitleEcho {
            source: Some("custom".to_string()),
            ..UnitySubtitleEcho::default()
        });
        bridge.builtin_fonts = vec!["Noto Sans".to_string()];
        bridge.system_fonts = vec!["Segoe UI".to_string()];
        bridge.fonts_requested = true;

        bridge.end_session();

        assert_eq!(bridge.subtitle_source, SubtitleSource::Game);
        assert!(bridge.subtitle_track.is_empty());
        assert_eq!(bridge.subtitle_style, SubtitleFontStyle::default());
        assert!(bridge.subtitle_echo.is_none());
        assert!(bridge.builtin_fonts.is_empty());
        assert!(bridge.system_fonts.is_empty());
        assert!(!bridge.fonts_requested);
    }
}
