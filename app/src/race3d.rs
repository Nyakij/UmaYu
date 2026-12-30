//! Race 3D session: the Rust half of the Race sim's 3D mode.
//!
//! The race itself is computed by [`crate::sim::field::run_field`] on the app's normal
//! background thread; this module only builds the `race_load` payload, spawns a second
//! UmaYuLive window on the race port, streams every uma's trace over the existing
//! [`UnityBridge`] transport (one slot in flight, ack-gated), and exposes the session state
//! the UI draws its controls from. The wire contract lives in `plan/race3d/ipc_race_v1.md`.
//!
//! No physics is duplicated here: Unity replays the samples this module sends, so the 3D
//! result is the 2D result by construction.

// The Race 3D UI (Phase 8A/8B) consumes the remaining getters; until then the module keeps its
// full surface available without a fake in-app consumer.
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::gamelive::unity_bridge::{UnityBridge, UnityBridgeStatus, UnityLaunch};
use crate::sim::course::Course;
use crate::sim::field::{FieldRaceResult, FieldUma, FieldUmaTrace};
use crate::sim::run::DT;

/// Loopback TCP port of the race session (`gamelive_race_port`); the Live window keeps 49513.
pub const DEFAULT_RACE_PORT: u16 = 49514;
/// Wire protocol version this build speaks (`race_load.protocol`, `race_ready.protocol`).
const PROTOCOL: i64 = 1;
/// Authored music times are game-clock seconds; the 2D app displays `GAME_CLOCK` (`tab_sim.rs`).
const DEFAULT_CLOCK_SCALE: f64 = 1.18;
/// One trace message must be acknowledged within this window before the session fails.
const TRACE_ACK_TIMEOUT: Duration = Duration::from_secs(10);
/// Floor of the `AfterStaging` hold (contract §9.1): even a pre-race moment with no measurable
/// duration keeps this window before `race_start` is sent anyway, so a dropped
/// `evt:race_state` can never hang a session.
pub const MIN_PRE_RACE_WAIT_TIMEOUT: Duration = Duration::from_secs(35);
/// Slack added on top of the measured intro + countdown when the hold deadline is computed, so a
/// full authored flyover and a full board never time out early.
const PRE_RACE_WAIT_MARGIN: Duration = Duration::from_secs(15);
/// Tick length of the simulator, in milliseconds (`DT = 1/15 s`).
const DT_MS: f64 = DT * 1000.0;

/// When the session sends `race_start` after the last trace is accepted (contract §9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RaceStartMode {
    /// Hold until Unity reports the pre-race moment finished, so the board is actually seen.
    #[default]
    AfterStaging,
    /// Never send automatically; the UI's Play button calls [`Race3dSession::start_race`].
    Manual,
}

impl RaceStartMode {
    /// The setting value (`gamelive_race_start_mode`) and the wire spelling.
    pub fn key(self) -> &'static str {
        match self {
            Self::AfterStaging => "after_staging",
            Self::Manual => "manual",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        [Self::AfterStaging, Self::Manual]
            .into_iter()
            .find(|mode| mode.key() == key.trim().to_ascii_lowercase())
    }
}

/// The start mode from settings (`gamelive_race_start_mode`, default `after_staging`).
///
/// An unknown value falls back to the default and is logged once, so a hand-edited
/// `settings.json` can never leave the session in an undefined mode.
pub fn configured_start_mode() -> RaceStartMode {
    let Some(value) = crate::settings::get("gamelive_race_start_mode") else {
        return RaceStartMode::default();
    };
    let Some(key) = value.as_str() else {
        log_unknown_start_mode(&value.to_string());
        return RaceStartMode::default();
    };
    match RaceStartMode::from_key(key) {
        Some(mode) => mode,
        None => {
            log_unknown_start_mode(key);
            RaceStartMode::default()
        }
    }
}

/// Records an unparsable `gamelive_race_start_mode` once per process.
fn log_unknown_start_mode(value: &str) {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "race3d: unknown gamelive_race_start_mode {value:?}; using {}",
            RaceStartMode::default().key()
        );
    }
}

/// Persists the start mode (`gamelive_race_start_mode`); the next session reads it back.
pub fn set_start_mode(mode: RaceStartMode) -> bool {
    crate::settings::set(
        "gamelive_race_start_mode",
        Value::String(mode.key().to_string()),
    )
}

/// Whether ▶ Run in Race sim offers the 2D/3D choice (`gamelive_race_enabled`, default on).
pub fn race_enabled() -> bool {
    crate::settings::get("gamelive_race_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// Whether Race 3D is currently available to the user: requires global Developer mode
/// (`developer_mode`) and the inner `gamelive_race_enabled` preference to both be on.
pub fn race_3d_available() -> bool {
    crate::settings::developer_mode() && race_enabled()
}

/// The field size the Run popup starts from (`gamelive_race_npc_count`, clamped to 2..=18).
pub fn configured_uma_count() -> usize {
    crate::settings::get("gamelive_race_npc_count")
        .and_then(|v| v.as_u64())
        .map(|v| v.clamp(2, 18) as usize)
        .unwrap_or(2)
}

/// Persists the field size (`gamelive_race_npc_count`), clamped to the contract's 2..=18.
pub fn set_uma_count(count: usize) -> bool {
    crate::settings::set("gamelive_race_npc_count", json!(count.clamp(2, 18)))
}

/// The pre-race level a new session asks for (`gamelive_race_staging`, default `entry`).
///
/// Phase 7A proved `paddock` always degrades on this install, so `entry` is the honest default;
/// an unknown value falls back to it instead of failing the session.
pub fn configured_staging() -> &'static str {
    let value = crate::settings::get("gamelive_race_staging")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    match value.trim().to_ascii_lowercase().as_str() {
        "paddock" => "paddock",
        "gate" => "gate",
        _ => "entry",
    }
}

/// Persists the preferred pre-race level; an unknown level is refused rather than stored.
pub fn set_staging(level: &str) -> bool {
    if !matches!(level, "paddock" | "entry" | "gate") {
        return false;
    }
    crate::settings::set("gamelive_race_staging", Value::String(level.to_string()))
}

/// The course-intro mode a new session asks for (`gamelive_race_intro`, default `camera`).
pub fn configured_intro() -> String {
    configured_intro_key().to_string()
}

/// The course-intro level as a static key, for the selectors that hold it by value.
pub fn configured_intro_key() -> &'static str {
    let value = crate::settings::get("gamelive_race_intro")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default();
    match value.trim().to_ascii_lowercase().as_str() {
        "movie" => "movie",
        "off" => "off",
        _ => "camera",
    }
}

/// Persists the course-intro mode; an unknown level is refused rather than stored.
pub fn set_intro(level: &str) -> bool {
    if !matches!(level, "camera" | "movie" | "off") {
        return false;
    }
    crate::settings::set("gamelive_race_intro", Value::String(level.to_string()))
}

/// Race-music defaults (`gamelive_race_audio`, `gamelive_race_volume`): on at 0.8.
pub fn configured_audio() -> (bool, f64) {
    let enabled = crate::settings::get("gamelive_race_audio")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let volume = crate::settings::get("gamelive_race_volume")
        .and_then(|v| v.as_f64())
        .map(|v| v.clamp(0.0, 1.0))
        .unwrap_or(0.8);
    (enabled, volume)
}

/// Race identity used by the `race_bgm` lookup (Phase 5C); all fields optional per contract.
#[derive(Debug, Clone, PartialEq)]
pub struct RaceRef {
    pub id: i64,
    pub instance_id: Option<i64>,
    pub grade: i32,
    pub group: i32,
}

/// One course's track geometry, sent so Unity can build the racing line without reading the
/// simulator's data files. It is the same `Course` the physics used, so the rendered path and
/// the 2D result cannot drift apart. Added in Phase 3C as an additive `race_load` field.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CourseLayout {
    /// Course distance in metres.
    pub distance: f64,
    /// Lane width in metres (`course.horse_lane`, 11.25 / 18).
    pub horse_lane: f64,
    /// Maximum lateral offset in metres (`course.max_lane_distance`).
    pub max_lane_distance: f64,
    /// `1` right, `2` left, other = straight (the course's overall direction).
    pub turn: i32,
    /// `(start, length)` in metres, in track order.
    pub corners: Vec<(f64, f64)>,
    /// `(start, end, front_type)` in metres, in track order.
    pub straights: Vec<(f64, f64, i32)>,
    /// `(start, length, slope)` where slope is in 1/10000 units.
    pub slopes: Vec<(f64, f64, f64)>,
}

impl CourseLayout {
    /// Copies the geometry a renderer needs out of the simulator's [`Course`].
    pub fn from_course(course: &Course) -> Self {
        Self {
            distance: course.distance,
            horse_lane: course.horse_lane,
            max_lane_distance: course.max_lane_distance,
            turn: course.turn,
            corners: course.corners.iter().map(|c| (c.start, c.length)).collect(),
            straights: course
                .straights
                .iter()
                .map(|s| (s.start, s.end, s.front_type))
                .collect(),
            slopes: course
                .slopes
                .iter()
                .map(|s| (s.start, s.length, s.slope))
                .collect(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "distance": round(self.distance, 3),
            "horse_lane": round(self.horse_lane, 4),
            "max_lane_distance": round(self.max_lane_distance, 4),
            "turn": self.turn,
            "corners": self
                .corners
                .iter()
                .map(|(start, length)| json!({
                    "start": round(*start, 3),
                    "length": round(*length, 3),
                }))
                .collect::<Vec<Value>>(),
            "straights": self
                .straights
                .iter()
                .map(|(start, end, front_type)| json!({
                    "start": round(*start, 3),
                    "end": round(*end, 3),
                    "front_type": front_type,
                }))
                .collect::<Vec<Value>>(),
            "slopes": self
                .slopes
                .iter()
                .map(|(start, length, slope)| json!({
                    "start": round(*start, 3),
                    "length": round(*length, 3),
                    "slope": round(*slope, 3),
                }))
                .collect::<Vec<Value>>(),
        })
    }
}

/// One displayed name per skill id, for the in-race skill callouts (contract §5.1).
pub type SkillNameMap = std::collections::BTreeMap<u32, String>;

/// UI localization and theme preferences forwarded to Race 3D overlays (`race_load.ui` / `race_ui`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaceUiPrefs {
    pub lang: String,
    pub theme: String,
    pub accent: String,
}

impl RaceUiPrefs {
    /// Captures the app's current language, Light/Dark state, and Look accent color as `#RRGGBB`.
    pub fn from_app(lang: crate::lang::Lang, dark: bool, look: crate::theme::Look) -> Self {
        let accent = crate::theme::palette_for(look, dark).accent;
        Self {
            lang: lang.key().to_string(),
            theme: if dark { "dark" } else { "light" }.to_string(),
            accent: format!("#{:02X}{:02X}{:02X}", accent.r(), accent.g(), accent.b()),
        }
    }
}

/// Everything `race_load` needs that does not come from the field itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Race3dSetup {
    /// `r3d-<unix_ms>-<counter>`; filled by [`Race3dSession::start`] when empty.
    pub session_id: String,
    pub course_id: u32,
    pub track_id: u32,
    /// Course distance in metres.
    pub distance: u32,
    /// `1` turf, `2` dirt.
    pub surface: i32,
    /// `[ground, weather, season, time]` in the UI's 1-based codes.
    pub conditions: [i32; 4],
    /// Whole field size, 2..=18.
    pub uma_count: usize,
    /// Leading slots that are the Race sim's own umas (2 in the app).
    pub player_count: usize,
    /// `"paddock" | "entry" | "gate"`.
    pub staging: String,
    /// `"camera" | "movie" | "off"`.
    pub intro: String,
    pub audio_enabled: bool,
    /// 0.0–1.0.
    pub audio_volume: f64,
    /// Game-clock ratio used to schedule authored music times; default 1.18.
    pub clock_scale: f64,
    /// Same seed the Rust simulation used.
    pub seed: f64,
    pub race: Option<RaceRef>,
    /// Human-readable course label (`Nakayama Turf 2500m (inner)`); empty leaves it out of the
    /// payload so Unity keeps its own `Course <id>` fallback.
    pub course_name: String,
    /// Track name alone (`Nakayama`); empty leaves it out.
    pub track_name: String,
    /// Display name of the authored race when one was resolved.
    pub race_name: String,
    /// Display names for the skills that activate in this race; empty leaves the map out.
    pub skill_names: SkillNameMap,
    /// Track geometry for the 3D racing line; `None` keeps the payload free of the field so
    /// callers that only need a course-less session stay unchanged.
    pub layout: Option<CourseLayout>,
    /// Optional UI language/theme preferences (`race_load.ui`); `None` keeps the payload
    /// identical to the v1 fixture while omitting the optional block.
    pub ui: Option<RaceUiPrefs>,
}

impl Default for Race3dSetup {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            course_id: 0,
            track_id: 0,
            distance: 0,
            surface: 1,
            conditions: [1, 1, 1, 2],
            uma_count: 2,
            player_count: 2,
            staging: "entry".to_string(),
            intro: "camera".to_string(),
            audio_enabled: true,
            audio_volume: 0.8,
            clock_scale: DEFAULT_CLOCK_SCALE,
            seed: 12345.0,
            race: None,
            course_name: String::new(),
            track_name: String::new(),
            race_name: String::new(),
            skill_names: SkillNameMap::new(),
            layout: None,
            ui: None,
        }
    }
}

/// Session lifecycle; `Failed` carries the reason shown by the UI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Race3dPhase {
    #[default]
    Idle,
    /// Unity process spawned, waiting for the socket handshake.
    Launching,
    /// Handshake done, `race_load` sent, waiting for `evt:race_ready`.
    Loading,
    /// Unity built the scene; traces may be streamed.
    Ready,
    /// Sending trace messages, one slot in flight; also the state a fully streamed field waits in
    /// while `race_start` is deliberately held (Phase 7D).
    Streaming,
    /// Every trace accepted, `race_start` sent.
    Playing,
    /// The field crossed the line but the window is still open, so every control stays usable.
    Finished,
    /// Unity reported `closed: true` (or `race_close` was sent): the race is over for good.
    Closed,
    Failed(String),
}

impl Race3dPhase {
    /// Whether a Unity process exists for this session and still needs polling/teardown.
    ///
    /// `Finished` counts as active: the winner shot, the Result Board and a replay all live in
    /// that state, so dropping it would kill every control the moment the field finishes.
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Launching
                | Self::Loading
                | Self::Ready
                | Self::Streaming
                | Self::Playing
                | Self::Finished
        )
    }

    /// Whether Unity still accepts control commands (`seek`, `camera`, `speed`, ...).
    pub fn accepts_controls(&self) -> bool {
        self.is_active()
    }

    /// Whether the race itself is in flight (a window is up but the field has already finished).
    ///
    /// The UI guards "you cannot start another 3D race" and "the 3D race is still running" with
    /// this, not [`Self::is_active`]: a finished race keeps its window and its controls, yet it is
    /// no longer racing, so the user may open a new one and leaving the page must not prompt.
    pub fn is_racing(&self) -> bool {
        matches!(
            self,
            Self::Launching | Self::Loading | Self::Ready | Self::Streaming | Self::Playing
        )
    }
}

/// Parsed `evt:race_ready` — what Unity actually managed to build.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Race3dReady {
    pub protocol: i64,
    pub uma_count: usize,
    pub staging: String,
    /// Contract D18; absent on a Unity build older than Phase 7A.
    pub staging_detail: Option<Race3dStagingDetail>,
    pub intro: String,
    /// Contract D20; absent on a Unity build older than Phase 7B.
    pub intro_detail: Option<Race3dIntroDetail>,
    pub duration_est_secs: f64,
    pub audio_pattern: Option<i64>,
    pub audio_pattern_second: Option<i64>,
    pub audio_segments: i64,
    pub audio_segments_second: Option<i64>,
    pub audio_muted_reason: Option<String>,
    pub assets_missing: Vec<String>,
}

/// The `staging_detail` block (contract D18): the pre-race moment's level and countdown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Race3dStagingDetail {
    /// Level in use (`entry`, `paddock`, ...).
    pub level: String,
    /// Level `race_load.staging` asked for.
    pub requested: String,
    /// Entries listed on the board.
    pub rows: i64,
    /// Countdown left before the gate, in milliseconds.
    pub remaining_ms: f64,
    /// Whether the pre-race moment is still running; `false` releases an `after_staging` hold.
    pub active: bool,
    /// The stage the moment is in (`paddock`, `entry`, `fading`, `gate`, `inactive`; contract D25).
    pub moment: String,
    /// Why a requested level was reduced, when it was.
    pub reason: Option<String>,
}

/// The `intro_detail` block (contract D20): the course intro's level, shot and progress.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Race3dIntroDetail {
    /// Level in use (`camera`, `movie`, `off`, or a future procedural level).
    pub level: String,
    /// Level `race_load.intro` asked for.
    pub requested: String,
    /// Whether the shot is still running; `false` means the intro is over.
    pub active: bool,
    /// Whether the shot is resolved and posed while the entry board still owns the screen (D25).
    pub prepared: bool,
    /// Authored clip that plays, when one resolved.
    pub clip: Option<String>,
    /// Length of the shot, in milliseconds.
    pub duration_ms: f64,
    /// How far into the shot Unity is, in milliseconds.
    pub elapsed_ms: f64,
    /// Why a requested level was reduced, when it was.
    pub reason: Option<String>,
}

impl Race3dIntroDetail {
    /// How long the shot still has to run, in milliseconds (`0` once it is over).
    fn remaining_ms(&self) -> f64 {
        if !self.active {
            return 0.0;
        }
        (self.duration_ms - self.elapsed_ms).max(0.0)
    }
}

/// Latest `evt:race_progress` (loading stages).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Race3dProgress {
    pub stage: String,
    pub pct: f32,
    pub detail: Option<String>,
}

/// Latest `evt:race_state` snapshot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Race3dStatus {
    pub phase: String,
    pub playing: bool,
    pub pos_ms: f64,
    pub duration_ms: f64,
    pub rate: f64,
    pub finished: bool,
    pub finished_count: i64,
    /// Whether the post-finish winner celebration window is running (contract D26).
    pub celebrating: bool,
    /// Whether the 2D Result Board overlay is actually on screen (contract D26, D27).
    pub result_visible: bool,
    /// Whether a result board exists that can be restored after being hidden (contract D27).
    pub result_open: bool,
    /// Wall-clock milliseconds since the finish was marked; the race clock freezes at the line.
    pub post_finish_ms: f64,
    /// Rank per slot, 1-based; 0 while unknown.
    pub order: Vec<i64>,
    pub staging: String,
    /// Contract D18; absent on a Unity build older than Phase 7A.
    pub staging_detail: Option<Race3dStagingDetail>,
    pub intro: String,
    /// Contract D20; absent on a Unity build older than Phase 7B.
    pub intro_detail: Option<Race3dIntroDetail>,
    pub camera_mode: String,
    pub camera_shot: String,
    pub camera_source: String,
    pub audio_cue: Option<String>,
    pub audio_muted: bool,
    pub audio_volume: f64,
    pub closed: bool,
}

/// A race session on its own UmaYuLive process: setup, bridge, stream cursor and the latest
/// state Unity reported. Poll it once per frame; the Race sim tab owns it.
pub struct Race3dSession {
    pub bridge: UnityBridge,
    pub setup: Race3dSetup,
    pub phase: Race3dPhase,
    /// When [`Self::start_race`] is called automatically after the last trace was accepted.
    pub start_mode: RaceStartMode,
    /// Filled by the sim worker thread once `run_field` returns.
    pub result: Option<FieldRaceResult>,
    /// Traces sent so far; the next one to send is `result.umas[sent]`.
    pub sent: usize,
    pub ready: Option<Race3dReady>,
    pub status: Option<Race3dStatus>,
    pub progress: Race3dProgress,
    /// Non-fatal problems (missing assets, rejected optional commands).
    pub warnings: Vec<String>,
    /// Slot awaiting `evt:race_trace_ack` and when it was sent.
    trace_in_flight: Option<(usize, Instant)>,
    /// When every trace was accepted while `race_start` is still held (`AfterStaging` waiting on
    /// the pre-race moment, or `Manual` waiting for the UI). `None` while not holding.
    staging_wait: Option<Instant>,
    /// Deadline of an `AfterStaging` hold, measured from Unity's own intro and countdown lengths
    /// when the hold was taken ([`Self::hold_timeout`]). `None` while not holding.
    staging_deadline: Option<Instant>,
    /// Why the hold was released without Unity's own `staging_detail.active: false`
    /// (`timeout`, `no_staging_detail`, `gate_staging`), recorded once as a warning.
    staging_release: Option<String>,
}

impl Default for Race3dSession {
    fn default() -> Self {
        Self {
            bridge: UnityBridge::new(),
            setup: Race3dSetup::default(),
            phase: Race3dPhase::Idle,
            start_mode: RaceStartMode::default(),
            result: None,
            sent: 0,
            ready: None,
            status: None,
            progress: Race3dProgress::default(),
            warnings: Vec::new(),
            trace_in_flight: None,
            staging_wait: None,
            staging_deadline: None,
            staging_release: None,
        }
    }
}

/// Read-only view of the start-timing state, so the Phase 8B control strip can show it without
/// reading the wire or trusting a stale `status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RaceStartState {
    pub mode: RaceStartMode,
    /// Every trace is loaded and `race_start` has not been sent yet.
    pub trace_loaded: bool,
    /// The session is deliberately not sending `race_start` yet.
    pub holding: bool,
}

/// The race port from settings (`gamelive_race_port`, default [`DEFAULT_RACE_PORT`]).
pub fn configured_race_port() -> u16 {
    crate::settings::get("gamelive_race_port")
        .and_then(|v| v.as_u64())
        .map(|v| v.clamp(1024, 65535) as u16)
        .unwrap_or(DEFAULT_RACE_PORT)
}

/// Fresh session id in the contract's `r3d-<unix_ms>-<counter>` shape.
pub fn new_session_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed) + 1;
    format!("r3d-{ms}-{n}")
}

/// Validates the parts of a setup the contract checks before a session starts.
pub fn validate_setup(setup: &Race3dSetup, umas: &[FieldUma]) -> Result<(), String> {
    if !(2..=18).contains(&setup.uma_count) || setup.uma_count != umas.len() {
        return Err(format!(
            "field size {} does not match {} umas (expected 2..=18)",
            setup.uma_count,
            umas.len()
        ));
    }
    if setup.player_count == 0 || setup.player_count > setup.uma_count {
        return Err(format!(
            "player count {} is outside 1..={}",
            setup.player_count, setup.uma_count
        ));
    }
    if !(1..=4).contains(&setup.conditions[0])
        || !(1..=4).contains(&setup.conditions[1])
        || !(1..=4).contains(&setup.conditions[2])
        || !(2..=4).contains(&setup.conditions[3])
    {
        return Err("conditions must be ground/weather/season 1..=4 and time 2..=4".to_string());
    }
    if !(1.0..=2.0).contains(&setup.clock_scale) {
        return Err("clock_scale must be inside 1.0..=2.0".to_string());
    }
    if !matches!(setup.staging.as_str(), "paddock" | "entry" | "gate") {
        return Err(format!("unknown staging level: {}", setup.staging));
    }
    if !matches!(setup.intro.as_str(), "camera" | "movie" | "off") {
        return Err(format!("unknown intro level: {}", setup.intro));
    }
    Ok(())
}

/// Builds the `race_load` command exactly as `plan/race3d/ipc_race_v1.md` §5.1 specifies.
///
/// Stats are sent as the Race sim holds them (before the simulator halves values above 1200);
/// aptitudes use the simulator's 0..7 scale. The first `player_count` slots are the Race sim's
/// own umas and carry `is_player: true`.
pub fn build_load_payload(setup: &Race3dSetup, umas: &[FieldUma]) -> Value {
    let uma_values: Vec<Value> = umas
        .iter()
        .enumerate()
        .map(|(slot, uma)| {
            let desc = &uma.build.desc;
            json!({
                "slot": slot,
                "chara_id": uma.chara_id,
                "dress_id": uma.dress_id,
                "head_id": uma.head_id,
                "name": truncate_name(&uma.name),
                "strategy": desc.strategy,
                "is_player": slot < setup.player_count,
                "speed": desc.speed,
                "stamina": desc.stamina,
                "power": desc.power,
                "guts": desc.guts,
                "wisdom": desc.wisdom,
                "distance_apt": desc.distance_apt,
                "surface_apt": desc.surface_apt,
                "strategy_apt": desc.strategy_apt,
                "mood": desc.mood,
            })
        })
        .collect();
    let mut load = json!({
        "cmd": "race_load",
        "protocol": PROTOCOL,
        "session_id": setup.session_id,
        "course_id": setup.course_id,
        "track_id": setup.track_id,
        "distance": setup.distance,
        "surface": setup.surface,
        "conditions": {
            "ground": setup.conditions[0],
            "weather": setup.conditions[1],
            "season": setup.conditions[2],
            "time": setup.conditions[3],
        },
        "clock_scale": setup.clock_scale,
        "staging": setup.staging,
        "intro": setup.intro,
        "audio": {
            "enabled": setup.audio_enabled,
            "volume": setup.audio_volume,
        },
        "seed": setup.seed,
        "uma_count": setup.uma_count,
        "umas": uma_values,
    });
    if let Some(race) = &setup.race {
        let mut value = json!({
            "id": race.id,
            "grade": race.grade,
            "group": race.group,
        });
        if let Some(instance_id) = race.instance_id {
            value["instance_id"] = json!(instance_id);
        }
        if !setup.race_name.is_empty() {
            value["name"] = json!(truncate_display(&setup.race_name, 96));
        }
        load["race"] = value;
    }
    // Additive display metadata (§5.1, Phase 9). Each part is left out entirely when the caller
    // has nothing to say, so a Unity build older than the field simply ignores them and an older
    // Rust build still produces the exact payload the fixture pins.
    if !setup.course_name.is_empty() {
        load["course_name"] = json!(truncate_display(&setup.course_name, 96));
    }
    if !setup.track_name.is_empty() {
        load["track_name"] = json!(truncate_display(&setup.track_name, 96));
    }
    if !setup.skill_names.is_empty() {
        let names: serde_json::Map<String, Value> = setup
            .skill_names
            .iter()
            .map(|(id, name)| (id.to_string(), json!(truncate_display(name, 48))))
            .collect();
        load["skill_names"] = Value::Object(names);
    }
    if let Some(layout) = &setup.layout {
        load["course_layout"] = layout.to_json();
    }
    if let Some(ui) = &setup.ui {
        load["ui"] = json!({
            "lang": ui.lang,
            "theme": ui.theme,
            "accent": ui.accent,
        });
    }
    load
}

/// Builds one `race_trace` command (§5.2) with the contract's 3-decimal sample rounding.
/// `rank` is this uma's 1-based finishing order.
///
/// `hp` is clamped at 0: the solver keeps draining a spent gauge below zero during the run-out,
/// while the contract's range is `0..=5000` and Unity rejects a trace that leaves it. Clamping
/// here rather than in the engine keeps `run_comparison` and the 2D dashboard bit-identical, and
/// nothing in the 3D view needs the negative overshoot (the gauge reads empty either way).
pub fn trace_payload(setup: &Race3dSetup, trace: &FieldUmaTrace, rank: usize) -> Value {
    json!({
        "cmd": "race_trace",
        "session_id": setup.session_id,
        "slot": trace.slot,
        "count": trace.pos.len(),
        "dt_ms": round(DT_MS, 4),
        "pos": rounded(&trace.pos),
        "speed": rounded(&trace.speed),
        "lane": rounded(&trace.lane),
        "hp": rounded(&trace.hp.iter().map(|v| v.max(0.0)).collect::<Vec<f32>>()),
        "gate_lane": trace.gate_lane,
        "start_delay_ms": round(trace.start_delay * 1000.0, 4),
        "skills": trace
            .skills
            .iter()
            .map(|(id, start, end)| {
                json!({
                    "id": id,
                    "start_m": round(f64::from(*start), 3),
                    "end_m": round(f64::from(*end), 3),
                })
            })
            .collect::<Vec<Value>>(),
        "finish_time_secs": round(trace.finish_time, 4),
        "order": rank,
    })
}

impl Race3dSession {
    /// Starts a race session: validates the setup, spawns UmaYuLive on the race port and sends
    /// `race_load`. The caller keeps computing the field and hands the result to
    /// [`Self::attach_result`]; traces are streamed once Unity answers `evt:race_ready`.
    pub fn start(
        &mut self,
        mut setup: Race3dSetup,
        umas: &[FieldUma],
        region: &'static str,
        data_path: &str,
        window_size: Option<(u32, u32)>,
    ) -> Result<(), String> {
        validate_setup(&setup, umas)?;
        let exe = crate::settings::get("gamelive_unity_exe")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if exe.trim().is_empty() || !std::path::Path::new(exe.trim()).is_file() {
            let reason = format!("file not found: {}", exe.trim());
            self.phase = Race3dPhase::Failed(reason.clone());
            return Err(reason);
        }
        if setup.session_id.is_empty() {
            setup.session_id = new_session_id();
        }
        self.result = None;
        self.sent = 0;
        self.ready = None;
        self.status = None;
        self.progress = Race3dProgress::default();
        self.warnings.clear();
        self.trace_in_flight = None;
        self.staging_wait = None;
        self.staging_deadline = None;
        self.staging_release = None;
        self.start_mode = configured_start_mode();
        let launch = UnityLaunch {
            exe,
            port: configured_race_port(),
            data_path: data_path.trim().to_string(),
            region,
            music_id: None,
            lineup: None,
            window_mode: Some(UnityBridge::configured_window_mode()),
            window_size: window_size.or_else(UnityBridge::configured_launch_window_size),
            resolution: Some(UnityBridge::configured_resolution()),
            msaa: UnityBridge::configured_msaa(),
        };
        if let Err(err) = self.bridge.spawn(&launch) {
            self.phase = Race3dPhase::Failed(err.clone());
            return Err(err);
        }
        // The race session owns the socket's protocol: Unity stamps its `evt:ack` with the Live
        // session id while the race events carry `r3d-…`, so the Live session filter must not
        // run here. `handle_event` already drops events from another race session.
        self.bridge.set_own_protocol(true);
        self.setup = setup;
        self.phase = Race3dPhase::Launching;
        self.bridge.send(build_load_payload(&self.setup, umas));
        Ok(())
    }

    /// Stores the finished field race. Called by the sim worker thread once `run_field` returns;
    /// streaming begins immediately when Unity is already ready.
    pub fn attach_result(&mut self, result: FieldRaceResult) {
        self.result = Some(result);
        if self.phase == Race3dPhase::Ready {
            self.send_next_trace();
        }
    }

    /// Polls the bridge, consumes race events, advances the state machine and enforces the
    /// trace-ack timeout. Call once per frame.
    pub fn poll(&mut self) {
        self.bridge.poll();
        for evt in self.bridge.drain_raw_events() {
            self.handle_event(&evt);
        }
        if self.phase == Race3dPhase::Launching && self.bridge.is_connected() {
            self.phase = Race3dPhase::Loading;
        }
        if self.phase == Race3dPhase::Ready && self.result.is_some() {
            self.send_next_trace();
        }
        self.advance_start_gate();
        if self.phase.is_active()
            && let UnityBridgeStatus::Lost(reason) = self.bridge.status()
        {
            self.fail(reason);
        }
        if let Some((_, sent_at)) = self.trace_in_flight
            && sent_at.elapsed() > TRACE_ACK_TIMEOUT
        {
            self.fail("trace ack timeout");
        }
    }

    /// `race_pause` — refused by Unity before `race_start`.
    pub fn pause(&mut self) -> bool {
        self.send_control(json!({ "cmd": "race_pause", "session_id": self.setup.session_id }))
    }

    /// `race_resume` — no-op when already playing.
    pub fn resume(&mut self) -> bool {
        self.send_control(json!({ "cmd": "race_resume", "session_id": self.setup.session_id }))
    }

    /// `race_seek` — `pos_ms` is clamped to the race length by Unity.
    pub fn seek(&mut self, pos_ms: f64) -> bool {
        self.send_control(json!({
            "cmd": "race_seek",
            "session_id": self.setup.session_id,
            "pos_ms": pos_ms.max(0.0),
        }))
    }

    /// `race_speed` — clamped to 0.25–4.0 here as well as in Unity.
    pub fn set_speed(&mut self, rate: f64) -> bool {
        self.send_control(json!({
            "cmd": "race_speed",
            "session_id": self.setup.session_id,
            "rate": rate.clamp(0.25, 4.0),
        }))
    }

    /// `race_audio` — at least one of `enabled`/`volume` must be given.
    pub fn set_audio(&mut self, enabled: Option<bool>, volume: Option<f64>) -> bool {
        if enabled.is_none() && volume.is_none() {
            return false;
        }
        let mut cmd = json!({ "cmd": "race_audio", "session_id": self.setup.session_id });
        if let Some(enabled) = enabled {
            cmd["enabled"] = json!(enabled);
        }
        if let Some(volume) = volume {
            cmd["volume"] = json!(volume.clamp(0.0, 1.0));
        }
        self.send_control(cmd)
    }

    /// `race_hud` — shows or hides the 2D Result Board (contract §5.9). Without arguments the
    /// board is toggled, which is what the dock's Hide/Show button sends.
    pub fn toggle_result_board(&mut self) -> bool {
        self.send_control(json!({
            "cmd": "race_hud",
            "session_id": self.setup.session_id,
            "board": !self.status.as_ref().is_some_and(|s| s.result_visible),
        }))
    }

    /// `race_camera` — `auto`, `chase`, `wide` or `free`.
    pub fn set_camera(&mut self, mode: &str) -> bool {
        if !matches!(mode, "auto" | "chase" | "wide" | "free") {
            return false;
        }
        self.send_control(json!({
            "cmd": "race_camera",
            "session_id": self.setup.session_id,
            "mode": mode,
        }))
    }

    /// `race_ui` — pushes updated language, Light/Dark mode, and Look accent to Unity.
    pub fn send_ui_prefs(
        &mut self,
        lang: crate::lang::Lang,
        dark: bool,
        look: crate::theme::Look,
    ) -> bool {
        let prefs = RaceUiPrefs::from_app(lang, dark, look);
        self.setup.ui = Some(prefs.clone());
        self.send_control(json!({
            "cmd": "race_ui",
            "session_id": self.setup.session_id,
            "lang": prefs.lang,
            "theme": prefs.theme,
            "accent": prefs.accent,
        }))
    }

    /// `race_close` — tears the race down inside Unity, which then reports `closed: true`.
    pub fn close(&mut self) -> bool {
        let sent = self.send_control(json!({
            "cmd": "race_close",
            "session_id": self.setup.session_id,
        }));
        if sent {
            self.trace_in_flight = None;
            self.phase = Race3dPhase::Closed;
        }
        sent
    }

    /// Replays a finished race from the gate in one click: `race_seek(0)` puts Unity in `Paused`
    /// (contract §5.5), so the resume that follows is what actually starts the replay.
    pub fn restart_race(&mut self) -> bool {
        if !self.traces_loaded() || !self.phase.accepts_controls() {
            return false;
        }
        if !self.seek(0.0) {
            return false;
        }
        self.resume()
    }

    /// App teardown: closes the race (best effort) and ends the Unity session.
    pub fn shutdown(&mut self) {
        if self.phase.is_active() {
            let _ = self.bridge.send(json!({
                "cmd": "race_close",
                "session_id": self.setup.session_id,
            }));
        }
        self.bridge.shutdown();
        self.trace_in_flight = None;
        self.phase = Race3dPhase::Idle;
    }

    /// Whether the race session or its Unity bridge still has work to shut down.
    pub fn shutdown_needed(&self) -> bool {
        self.phase.is_active() || self.bridge.shutdown_needed()
    }

    /// Sends `race_close` (best effort), detaches the Unity child for the shutdown worker and
    /// ends the session without blocking the caller.
    pub fn take_shutdown_handle(
        &mut self,
    ) -> Option<crate::gamelive::unity_bridge::UnityChildShutdown> {
        if !self.shutdown_needed() {
            return None;
        }
        if self.phase.is_active() {
            let _ = self.bridge.send(json!({
                "cmd": "race_close",
                "session_id": self.setup.session_id,
            }));
        }
        let handle = self.bridge.take_shutdown_handle();
        self.trace_in_flight = None;
        self.phase = Race3dPhase::Idle;
        handle
    }

    /// Sends a control command only while Unity still accepts one, so a stale control never
    /// reopens a closed session. A finished race stays controllable (seek, replay, camera),
    /// which is what the Race Dock needs once the field crosses the line.
    fn send_control(&mut self, cmd: Value) -> bool {
        if !self.phase.accepts_controls() {
            return false;
        }
        self.bridge.send(cmd)
    }

    /// Sends the trace of slot `sent`, then waits for its acknowledgement. Once every slot has
    /// been accepted, [`Self::begin_start_gate`] decides when `race_start` goes out.
    fn send_next_trace(&mut self) {
        let Some(result) = self.result.as_ref() else {
            return;
        };
        if self.trace_in_flight.is_some() {
            return;
        }
        let slot = self.sent;
        if slot >= result.umas.len() {
            if self.phase == Race3dPhase::Streaming {
                self.begin_start_gate();
            }
            return;
        }
        let rank = result
            .order
            .iter()
            .position(|s| *s == slot)
            .map_or(slot + 1, |position| position + 1);
        let payload = trace_payload(&self.setup, &result.umas[slot], rank);
        if !self.bridge.send(payload) {
            self.fail("could not send trace");
            return;
        }
        self.sent = slot + 1;
        self.trace_in_flight = Some((slot, Instant::now()));
        self.phase = Race3dPhase::Streaming;
    }

    /// Decides what happens after the last trace was accepted (contract §9.1): `race_start` now,
    /// or a hold until the intro and the pre-race moment Unity draws have finished.
    fn begin_start_gate(&mut self) {
        match self.start_mode {
            RaceStartMode::Manual => self.take_hold(None),
            RaceStartMode::AfterStaging => match self.start_hold_bypass() {
                Some(reason) => {
                    self.staging_release = Some(reason.to_string());
                    self.send_start();
                }
                None => {
                    let timeout = self.hold_timeout();
                    self.take_hold(Some(timeout));
                }
            },
        }
    }

    /// Starts holding `race_start`; `timeout` is the measured deadline for `AfterStaging` and
    /// `None` for a `Manual` hold, which waits for the UI with no deadline at all.
    fn take_hold(&mut self, timeout: Option<Duration>) {
        let now = Instant::now();
        self.staging_wait = Some(now);
        self.staging_deadline = timeout.map(|timeout| now + timeout);
    }

    /// Why an `after_staging` hold does not apply on this session, or `None` when it does.
    ///
    /// An active course intro always holds, whatever the staging level: the flyover is the first
    /// thing the user must see, so starting the race would cancel it on frame 1. Past the intro,
    /// a `gate` staging has nothing to watch and a Unity build older than Phase 7A sends no
    /// `staging_detail`, so both start immediately exactly as before Phase 7D. A board that
    /// already finished while the traces streamed also has nothing left to wait for.
    fn start_hold_bypass(&self) -> Option<&'static str> {
        if self.intro_is_active() {
            return None;
        }
        if self.setup.staging == "gate" {
            return Some("gate_staging");
        }
        match self.staging_detail() {
            None => Some("no_staging_detail"),
            Some(detail) if detail.level == "gate" => Some("gate_staging"),
            Some(detail) if !detail.active => Some("staging_already_done"),
            Some(_) => None,
        }
    }

    /// The freshest `staging_detail` block: the latest state's, else the one `race_ready` carried.
    fn staging_detail(&self) -> Option<&Race3dStagingDetail> {
        self.status
            .as_ref()
            .and_then(|status| status.staging_detail.as_ref())
            .or_else(|| {
                self.ready
                    .as_ref()
                    .and_then(|ready| ready.staging_detail.as_ref())
            })
    }

    /// The freshest `intro_detail` block: the latest state's, else the one `race_ready` carried.
    fn intro_detail(&self) -> Option<&Race3dIntroDetail> {
        self.status
            .as_ref()
            .and_then(|status| status.intro_detail.as_ref())
            .or_else(|| {
                self.ready
                    .as_ref()
                    .and_then(|ready| ready.intro_detail.as_ref())
            })
    }

    /// Whether Unity reports a course intro that is still running.
    fn intro_is_active(&self) -> bool {
        self.intro_detail().is_some_and(|detail| detail.active)
    }

    /// How long a fresh `after_staging` hold may last: the intro left to play plus the board
    /// countdown it has not started yet, plus a margin, never less than
    /// [`MIN_PRE_RACE_WAIT_TIMEOUT`]. Without it a full 15–25 s flyover would be cut off.
    fn hold_timeout(&self) -> Duration {
        let intro_left = self
            .intro_detail()
            .map_or(0.0, Race3dIntroDetail::remaining_ms);
        let board_left = self
            .staging_detail()
            .map_or(0.0, |detail| detail.remaining_ms.max(0.0));
        Duration::from_millis((intro_left + board_left) as u64)
            .saturating_add(PRE_RACE_WAIT_MARGIN)
            .max(MIN_PRE_RACE_WAIT_TIMEOUT)
    }

    /// Sends `race_start` and moves the session to `Playing`. A refused send ends the session
    /// instead of leaving it `Streaming` with nothing left to stream.
    fn send_start(&mut self) -> bool {
        self.staging_wait = None;
        self.staging_deadline = None;
        let sent = self.send_control(json!({
            "cmd": "race_start",
            "session_id": self.setup.session_id,
            "at_ms": 0,
        }));
        if sent {
            self.phase = Race3dPhase::Playing;
        } else {
            self.fail("could not send race_start");
        }
        sent
    }

    /// Whether a Unity process exists for this session and still needs polling.
    pub fn is_active(&self) -> bool {
        self.phase.is_active()
    }

    /// Whether the field race is still in flight; see [`Race3dPhase::is_racing`].
    pub fn is_racing(&self) -> bool {
        self.phase.is_racing()
    }

    /// Whether every uma's trace has been accepted by Unity.
    pub fn traces_loaded(&self) -> bool {
        self.result
            .as_ref()
            .is_some_and(|result| !result.umas.is_empty() && self.sent >= result.umas.len())
    }

    /// Sends `race_start` now. This is the Phase 8B Play button: the way a `Manual` session
    /// starts, and a "skip the pre-race moment" shortcut in `AfterStaging`.
    pub fn start_race(&mut self) -> bool {
        if self.phase != Race3dPhase::Streaming || !self.traces_loaded() {
            return false;
        }
        self.send_start()
    }

    /// The start-timing snapshot the Race 3D control strip shows without reading the wire.
    pub fn start_state(&self) -> RaceStartState {
        RaceStartState {
            mode: self.start_mode,
            trace_loaded: self.phase == Race3dPhase::Streaming && self.traces_loaded(),
            holding: self.phase == Race3dPhase::Streaming && self.staging_wait.is_some(),
        }
    }

    /// Why the start hold was released without Unity's own countdown ending, when it was.
    pub fn staging_release(&self) -> Option<&str> {
        self.staging_release.as_deref()
    }

    /// Applies the control strip's start-mode selector to a live session (`Phase 8B`).
    ///
    /// A `Manual` choice that arrives once every trace is loaded starts holding immediately, so
    /// the race waits for Play even when the selector is changed after streaming ended. An
    /// `AfterStaging` choice that arrives during a hold releases it at once when the session has
    /// nothing left to wait for (`gate` staging, a pre-7A Unity build, or a board that already
    /// finished), instead of leaving the session holding until the timeout.
    pub fn set_live_start_mode(&mut self, mode: RaceStartMode) -> bool {
        self.start_mode = mode;
        if self.phase != Race3dPhase::Streaming || !self.traces_loaded() {
            return true;
        }
        match mode {
            RaceStartMode::Manual => {
                if self.staging_wait.is_none() {
                    self.take_hold(None);
                }
            }
            RaceStartMode::AfterStaging => {
                if let Some(reason) = self.staging_wait.and_then(|_| self.start_hold_bypass()) {
                    self.staging_release = Some(reason.to_string());
                    self.send_start();
                } else if self.staging_wait.is_some() && self.staging_deadline.is_none() {
                    // Switching back to `AfterStaging` under a `Manual` hold gives the hold the
                    // deadline it would have had, so it cannot outlive the intro and the board.
                    let timeout = self.hold_timeout();
                    self.staging_deadline = Some(Instant::now() + timeout);
                }
            }
        }
        true
    }

    /// Advances an active start hold: an `AfterStaging` hold is released by Unity's own
    /// `staging_detail.active: false` (handled in [`Self::handle_event`]) or, if that state never
    /// arrives, by the deadline [`Self::hold_timeout`] measured. A `Manual` hold has no timeout —
    /// the user decides.
    fn advance_start_gate(&mut self) {
        let Some(waiting_since) = self.staging_wait else {
            return;
        };
        if self.phase != Race3dPhase::Streaming || self.start_mode != RaceStartMode::AfterStaging {
            return;
        }
        let deadline = self
            .staging_deadline
            .map_or_else(|| waiting_since + self.hold_timeout(), |deadline| deadline);
        if Instant::now() < deadline {
            return;
        }
        let reason = "staging_wait_timeout";
        self.staging_release = Some(reason.to_string());
        let waited = self.staging_deadline.map_or_else(
            || waiting_since.elapsed(),
            |deadline| deadline.saturating_duration_since(waiting_since),
        );
        self.warnings.push(format!(
            "the intro and the pre-race moment did not report finished within {} s; sent race_start anyway",
            waited.as_secs()
        ));
        self.send_start();
    }

    /// Releases an `AfterStaging` hold once Unity reports that both the course intro and the
    /// pre-race moment are over. A state whose `phase` is still `loading` describes the world
    /// being built, not the moment being finished, so it never releases the hold on its own.
    fn release_start_on_pre_race(&mut self) {
        if self.start_mode != RaceStartMode::AfterStaging
            || self.phase != Race3dPhase::Streaming
            || self.staging_wait.is_none()
        {
            return;
        }
        let Some(status) = self.status.as_ref() else {
            return;
        };
        if status.phase.eq_ignore_ascii_case("loading") {
            return;
        }
        if self.intro_is_active() {
            return;
        }
        let Some(detail) = status.staging_detail.as_ref() else {
            return;
        };
        if detail.active {
            return;
        }
        self.send_start();
    }

    /// Applies one raw Unity event to the session state; events for another session are ignored.
    fn handle_event(&mut self, evt: &Value) {
        let name = evt.get("evt").and_then(Value::as_str).unwrap_or_default();
        if let Some(session) = evt.get("session_id").and_then(Value::as_str)
            && !session.is_empty()
            && session != self.setup.session_id
            && self.phase != Race3dPhase::Idle
        {
            return;
        }
        match name {
            "race_ready" => {
                let ready = parse_ready(evt);
                self.warnings.extend(ready.assets_missing.iter().cloned());
                self.progress = Race3dProgress {
                    stage: "ready".to_string(),
                    pct: 100.0,
                    detail: Some(format!(
                        "{} umas, staging {}, intro {}",
                        ready.uma_count, ready.staging, ready.intro
                    )),
                };
                self.ready = Some(ready);
                if self.phase != Race3dPhase::Playing {
                    self.phase = Race3dPhase::Ready;
                }
            }
            "race_progress" => {
                self.progress = Race3dProgress {
                    stage: evt
                        .get("stage")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    pct: evt.get("pct").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                    detail: evt
                        .get("detail")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                };
            }
            "race_trace_ack" => {
                let slot = evt.get("slot").and_then(Value::as_u64).map(|v| v as usize);
                if slot == self.trace_in_flight.map(|(slot, _)| slot) {
                    self.trace_in_flight = None;
                    self.send_next_trace();
                }
            }
            "race_state" => {
                let status = parse_status(evt);
                if status.closed {
                    self.trace_in_flight = None;
                    self.staging_wait = None;
                    self.staging_deadline = None;
                    self.phase = Race3dPhase::Closed;
                } else if status.finished {
                    self.phase = Race3dPhase::Finished;
                } else if self.phase == Race3dPhase::Finished && status.playing {
                    // A seek backward or a replay turns the finished race back into a playing one.
                    self.phase = Race3dPhase::Playing;
                }
                self.status = Some(status);
                self.release_start_on_pre_race();
            }
            "error" => {
                let code = evt.get("code").and_then(Value::as_str).unwrap_or("unknown");
                let msg = evt.get("msg").and_then(Value::as_str).unwrap_or_default();
                if code == "unknown_session" {
                    self.warnings.push(format!("{code}: {msg}"));
                } else if matches!(
                    self.phase,
                    Race3dPhase::Launching | Race3dPhase::Loading | Race3dPhase::Streaming
                ) {
                    self.fail(format!("{code}: {msg}"));
                } else {
                    self.warnings.push(format!("{code}: {msg}"));
                }
            }
            "ack" => {
                if evt.get("ok").and_then(Value::as_bool) == Some(false) {
                    let error = evt
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("no details");
                    self.warnings.push(format!("command rejected: {error}"));
                }
            }
            _ => {}
        }
    }

    /// Marks the session failed once, keeping the reason for the UI.
    fn fail(&mut self, reason: impl Into<String>) {
        if matches!(self.phase, Race3dPhase::Failed(_)) {
            return;
        }
        let reason = reason.into();
        self.trace_in_flight = None;
        self.phase = Race3dPhase::Failed(reason);
    }
}

fn parse_ready(evt: &Value) -> Race3dReady {
    let audio = evt.get("audio");
    Race3dReady {
        protocol: evt
            .get("protocol")
            .and_then(Value::as_i64)
            .unwrap_or(PROTOCOL),
        uma_count: evt.get("uma_count").and_then(Value::as_u64).unwrap_or(0) as usize,
        staging: evt
            .get("staging")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        staging_detail: parse_staging_detail(evt),
        intro: evt
            .get("intro")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        intro_detail: parse_intro_detail(evt),
        duration_est_secs: evt
            .get("duration_est_secs")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        audio_pattern: audio.and_then(|a| a.get("pattern")).and_then(Value::as_i64),
        audio_pattern_second: audio
            .and_then(|a| a.get("pattern_second"))
            .and_then(Value::as_i64),
        audio_segments: audio
            .and_then(|a| a.get("segments"))
            .and_then(Value::as_i64)
            .unwrap_or(0),
        audio_segments_second: audio
            .and_then(|a| a.get("segments_second"))
            .and_then(Value::as_i64),
        audio_muted_reason: audio
            .and_then(|a| a.get("muted_reason"))
            .and_then(Value::as_str)
            .map(str::to_string),
        assets_missing: evt
            .get("assets_missing")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn parse_status(evt: &Value) -> Race3dStatus {
    let camera = evt.get("camera");
    let audio = evt.get("audio");
    Race3dStatus {
        phase: evt
            .get("phase")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        playing: evt.get("playing").and_then(Value::as_bool).unwrap_or(false),
        pos_ms: evt.get("pos_ms").and_then(Value::as_f64).unwrap_or(0.0),
        duration_ms: evt
            .get("duration_ms")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        rate: evt.get("rate").and_then(Value::as_f64).unwrap_or(1.0),
        finished: evt
            .get("finished")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        finished_count: evt
            .get("finished_count")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        celebrating: evt
            .get("celebrating")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        result_visible: evt
            .get("result_visible")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        result_open: evt
            .get("result")
            .and_then(|r| r.get("open"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        post_finish_ms: evt
            .get("post_finish_ms")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        order: evt
            .get("order")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default(),
        staging: evt
            .get("staging")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        staging_detail: parse_staging_detail(evt),
        intro: evt
            .get("intro")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        intro_detail: parse_intro_detail(evt),
        camera_mode: camera
            .and_then(|c| c.get("mode"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        camera_shot: camera
            .and_then(|c| c.get("shot"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        camera_source: camera
            .and_then(|c| c.get("source"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        audio_cue: audio
            .and_then(|a| a.get("cue"))
            .and_then(Value::as_str)
            .map(str::to_string),
        audio_muted: audio
            .and_then(|a| a.get("muted"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        audio_volume: audio
            .and_then(|a| a.get("volume"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        closed: evt.get("closed").and_then(Value::as_bool).unwrap_or(false),
    }
}

/// Parses the optional `staging_detail` block (contract D18); `None` on a pre-7A Unity build.
fn parse_staging_detail(evt: &Value) -> Option<Race3dStagingDetail> {
    let block = evt.get("staging_detail")?;
    if !block.is_object() {
        return None;
    }
    Some(Race3dStagingDetail {
        level: block
            .get("level")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        requested: block
            .get("requested")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        rows: block.get("rows").and_then(Value::as_i64).unwrap_or(0),
        remaining_ms: block
            .get("remaining_ms")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        active: block
            .get("active")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        moment: block
            .get("moment")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        reason: block
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// Parses the optional `intro_detail` block (contract D20); `None` on a pre-7B Unity build.
fn parse_intro_detail(evt: &Value) -> Option<Race3dIntroDetail> {
    let block = evt.get("intro_detail")?;
    if !block.is_object() {
        return None;
    }
    Some(Race3dIntroDetail {
        level: block
            .get("level")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        requested: block
            .get("requested")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        active: block
            .get("active")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        prepared: block
            .get("prepared")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        clip: block
            .get("clip")
            .and_then(Value::as_str)
            .map(str::to_string),
        duration_ms: block
            .get("duration_ms")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        elapsed_ms: block
            .get("elapsed_ms")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
        reason: block
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// The contract caps display names at 64 characters.
fn truncate_name(name: &str) -> String {
    name.chars().take(64).collect()
}

/// Caps an optional display string (course, track, race, skill) at `max` characters.
fn truncate_display(name: &str, max: usize) -> String {
    name.chars().take(max).collect()
}

/// Rounds to `decimals` places; `-0.0` is normalised to `0.0` so payloads stay canonical.
fn round(value: f64, decimals: i32) -> f64 {
    let factor = 10f64.powi(decimals);
    let rounded = (value * factor).round() / factor;
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// Rounds every sample of a trace array to the contract's 3 decimals.
fn rounded(values: &[f32]) -> Vec<f64> {
    values.iter().map(|v| round(f64::from(*v), 3)).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::sim::params::HorseDesc;
    use crate::sim::run::UmaBuild;

    fn uma(
        chara_id: i32,
        dress_id: i32,
        name: &str,
        strategy: i32,
        stats: [f64; 5],
        apts: [usize; 3],
    ) -> FieldUma {
        FieldUma {
            build: UmaBuild {
                outfit: Some(dress_id as u32),
                stars: 3,
                unique_level: 1,
                desc: HorseDesc {
                    speed: stats[0],
                    stamina: stats[1],
                    power: stats[2],
                    guts: stats[3],
                    wisdom: stats[4],
                    strategy,
                    distance_apt: apts[0],
                    surface_apt: apts[1],
                    strategy_apt: apts[2],
                    mood: 2,
                },
                skills: Vec::new(),
                forced: HashMap::new(),
            },
            chara_id,
            dress_id,
            head_id: 0,
            name: name.to_string(),
        }
    }

    /// Compares two JSON values structurally, tolerating integer/float number representations.
    fn assert_same_json(actual: &Value, expected: &Value, path: &str) {
        match (actual, expected) {
            (Value::Object(a), Value::Object(e)) => {
                let mut a_keys: Vec<&String> = a.keys().collect();
                let mut e_keys: Vec<&String> = e.keys().collect();
                a_keys.sort();
                e_keys.sort();
                assert_eq!(a_keys, e_keys, "key mismatch at {path}");
                for (key, value) in e {
                    assert_same_json(&a[key], value, &format!("{path}.{key}"));
                }
            }
            (Value::Array(a), Value::Array(e)) => {
                assert_eq!(a.len(), e.len(), "length mismatch at {path}");
                for (i, value) in e.iter().enumerate() {
                    assert_same_json(&a[i], value, &format!("{path}[{i}]"));
                }
            }
            (Value::Number(a), Value::Number(e)) => {
                let (a, e) = (a.as_f64().unwrap(), e.as_f64().unwrap());
                assert!(
                    (a - e).abs() < 1e-9,
                    "number mismatch at {path}: {a} != {e}"
                );
            }
            _ => assert_eq!(actual, expected, "value mismatch at {path}"),
        }
    }

    fn fixture(path: &str) -> Value {
        serde_json::from_str(path).expect("fixture is valid JSON")
    }

    #[test]
    fn load_payload_matches_fixture() {
        let setup = Race3dSetup {
            session_id: "r3d-1763512345678-1".to_string(),
            course_id: 10506,
            track_id: 10005,
            distance: 2500,
            surface: 1,
            conditions: [1, 1, 4, 2],
            uma_count: 9,
            player_count: 2,
            staging: "entry".to_string(),
            intro: "camera".to_string(),
            audio_enabled: true,
            audio_volume: 0.8,
            clock_scale: 1.18,
            seed: 12345.0,
            race: Some(RaceRef {
                id: 5051,
                instance_id: Some(505101),
                grade: 900,
                group: 6,
            }),
            layout: None,
            ..Race3dSetup::default()
        };
        let umas = [
            uma(
                1001,
                100101,
                "Special Week",
                2,
                [1200.0, 1200.0, 800.0, 400.0, 400.0],
                [1, 1, 0],
            ),
            uma(
                1002,
                100201,
                "Silence Suzuka",
                1,
                [1150.0, 1100.0, 750.0, 420.0, 380.0],
                [1, 1, 1],
            ),
            uma(
                1003,
                100301,
                "Maruzensky",
                3,
                [1180.0, 1080.0, 820.0, 460.0, 440.0],
                [1, 1, 1],
            ),
            uma(
                1004,
                100401,
                "Marvelous Sunday",
                4,
                [1100.0, 1250.0, 760.0, 520.0, 400.0],
                [1, 1, 1],
            ),
            uma(
                1005,
                100501,
                "Mr. C.B.",
                3,
                [1220.0, 1140.0, 840.0, 480.0, 420.0],
                [0, 1, 1],
            ),
            uma(
                1006,
                100601,
                "Air Groove",
                2,
                [1150.0, 1180.0, 800.0, 440.0, 460.0],
                [1, 1, 1],
            ),
            uma(
                1007,
                100701,
                "El Condor Pasa",
                2,
                [1190.0, 1160.0, 810.0, 450.0, 430.0],
                [1, 1, 0],
            ),
            uma(
                1008,
                100801,
                "Symboli Rudolf",
                4,
                [1120.0, 1220.0, 780.0, 500.0, 450.0],
                [1, 1, 1],
            ),
            uma(
                1009,
                100901,
                "T.M. Opera O",
                3,
                [1170.0, 1130.0, 830.0, 470.0, 410.0],
                [1, 1, 1],
            ),
        ];
        let actual = build_load_payload(&setup, &umas);
        let expected = fixture(include_str!("../tests/fixtures/race_load_v1.json"));
        assert_same_json(&actual, &expected, "race_load");
    }

    #[test]
    fn trace_payload_matches_fixture() {
        let setup = Race3dSetup {
            session_id: "r3d-1763512345678-1".to_string(),
            ..Race3dSetup::default()
        };
        let trace = FieldUmaTrace {
            slot: 0,
            gate_lane: 3,
            start_delay: 0.14,
            pos: vec![
                0.0, 0.0, 0.0, 0.083, 0.333, 0.746, 1.313, 2.016, 2.833, 3.74, 4.713, 5.733,
            ],
            speed: vec![
                0.0, 0.0, 0.0, 2.5, 5.0, 7.4, 9.6, 11.5, 13.0, 14.2, 15.0, 15.6,
            ],
            lane: vec![1.875; 12],
            hp: vec![
                1163.5, 1163.5, 1163.5, 1163.4, 1163.2, 1162.9, 1162.5, 1162.0, 1161.4, 1160.7,
                1159.9, 1159.0,
            ],
            recorded_ticks: 12,
            skills: vec![(200011, 0.0, -1.0)],
            finish_time: 148.2,
        };
        let actual = trace_payload(&setup, &trace, 3);
        let expected = fixture(include_str!("../tests/fixtures/race_trace_v1.json"));
        assert_same_json(&actual, &expected, "race_trace");
    }

    #[test]
    fn course_layout_is_additive_and_rounded() {
        let setup = Race3dSetup {
            layout: Some(CourseLayout {
                distance: 2500.0,
                horse_lane: 11.25 / 18.0,
                max_lane_distance: 13.5,
                turn: 1,
                corners: vec![(100.0, 146.0)],
                straights: vec![(0.0, 100.0, 2)],
                slopes: vec![(621.0, 110.0, 20000.0)],
            }),
            ..Race3dSetup::default()
        };
        let umas = [
            uma(1001, 100101, "A", 2, [1200.0; 5], [1, 1, 1]),
            uma(1002, 100201, "B", 2, [1200.0; 5], [1, 1, 1]),
        ];
        let payload = build_load_payload(&setup, &umas);
        let layout = &payload["course_layout"];
        assert_eq!(layout["distance"], json!(2500.0));
        assert_eq!(layout["horse_lane"], json!(0.625));
        assert_eq!(layout["max_lane_distance"], json!(13.5));
        assert_eq!(layout["turn"], json!(1));
        assert_eq!(layout["corners"][0]["start"], json!(100.0));
        assert_eq!(layout["corners"][0]["length"], json!(146.0));
        assert_eq!(layout["straights"][0]["end"], json!(100.0));
        assert_eq!(layout["straights"][0]["front_type"], json!(2));
        assert_eq!(layout["slopes"][0]["slope"], json!(20000.0));

        let mut without = setup;
        without.layout = None;
        assert!(
            build_load_payload(&without, &umas)
                .get("course_layout")
                .is_none()
        );
    }

    #[test]
    fn ui_prefs_in_load_payload_are_additive() {
        let umas = [
            uma(1001, 100101, "A", 2, [1200.0; 5], [1, 1, 1]),
            uma(1002, 100201, "B", 2, [1200.0; 5], [1, 1, 1]),
        ];
        let mut setup = Race3dSetup {
            ui: Some(RaceUiPrefs::from_app(
                crate::lang::Lang::Vi,
                false,
                crate::theme::Look::Sky,
            )),
            ..Race3dSetup::default()
        };
        let payload = build_load_payload(&setup, &umas);
        assert_eq!(payload["ui"]["lang"], json!("vi"));
        assert_eq!(payload["ui"]["theme"], json!("light"));
        let accent = payload["ui"]["accent"].as_str().expect("accent hex");
        assert!(accent.starts_with('#') && accent.len() == 7, "{accent}");

        setup.ui = None;
        assert!(build_load_payload(&setup, &umas).get("ui").is_none());
    }

    #[test]
    fn send_ui_prefs_requires_active_session() {
        let mut session = Race3dSession::default();
        assert!(!session.send_ui_prefs(crate::lang::Lang::En, true, crate::theme::Look::Sky));
        assert!(session.setup.ui.is_some());

        session.phase = Race3dPhase::Closed;
        assert!(!session.send_ui_prefs(crate::lang::Lang::Vi, false, crate::theme::Look::Sakura));
    }

    #[test]
    fn session_ids_are_unique_and_well_formed() {
        let first = new_session_id();
        let second = new_session_id();
        assert_ne!(first, second);
        for id in [first, second] {
            let parts: Vec<&str> = id.split('-').collect();
            assert_eq!(parts.len(), 3, "{id}");
            assert_eq!(parts[0], "r3d");
            assert!(parts[1].chars().all(|c| c.is_ascii_digit()));
            assert!(parts[2].chars().all(|c| c.is_ascii_digit()));
        }
    }

    #[test]
    fn setup_validation_rejects_a_bad_field() {
        let umas = [
            uma(1001, 100101, "A", 2, [1200.0; 5], [1, 1, 1]),
            uma(1002, 100201, "B", 2, [1200.0; 5], [1, 1, 1]),
        ];
        let mut setup = Race3dSetup {
            uma_count: 2,
            ..Race3dSetup::default()
        };
        assert!(validate_setup(&setup, &umas).is_ok());
        setup.uma_count = 3;
        assert!(validate_setup(&setup, &umas).is_err());
        setup.uma_count = 2;
        setup.conditions[3] = 1;
        assert!(validate_setup(&setup, &umas).is_err());
        setup.conditions[3] = 2;
        setup.staging = "unknown".to_string();
        assert!(validate_setup(&setup, &umas).is_err());
    }

    #[test]
    fn start_mode_keys_round_trip() {
        for mode in [RaceStartMode::AfterStaging, RaceStartMode::Manual] {
            assert_eq!(RaceStartMode::from_key(mode.key()), Some(mode));
            assert_eq!(
                RaceStartMode::from_key(&format!(" {} ", mode.key().to_uppercase())),
                Some(mode)
            );
        }
        assert_eq!(RaceStartMode::from_key("automatic"), None);
        assert_eq!(RaceStartMode::default(), RaceStartMode::AfterStaging);
    }

    /// One minimal trace, so `traces_loaded` can be exercised without a simulator run.
    fn one_trace() -> FieldUmaTrace {
        FieldUmaTrace {
            slot: 0,
            gate_lane: 0,
            start_delay: 0.0,
            pos: vec![0.0],
            speed: vec![0.0],
            lane: vec![1.0],
            hp: vec![1000.0],
            recorded_ticks: 1,
            skills: Vec::new(),
            finish_time: 1.0,
        }
    }

    /// A session parked in `Streaming` with every trace accepted, as `send_next_trace` leaves it.
    fn streaming_session(mode: RaceStartMode, staging: &str) -> Race3dSession {
        let mut session = Race3dSession {
            start_mode: mode,
            ..Race3dSession::default()
        };
        session.setup.staging = staging.to_string();
        session.setup.session_id = "r3d-test-1".to_string();
        session.result = Some(FieldRaceResult {
            umas: vec![one_trace()],
            order: vec![0],
            finish_times: vec![1.0],
            warnings: Vec::new(),
        });
        session.sent = 1;
        session.phase = Race3dPhase::Streaming;
        session
    }

    fn staging_detail(active: bool) -> Race3dStagingDetail {
        Race3dStagingDetail {
            level: "entry".to_string(),
            requested: "entry".to_string(),
            rows: 9,
            remaining_ms: if active { 6000.0 } else { 0.0 },
            active,
            moment: if active {
                "entry".to_string()
            } else {
                "inactive".to_string()
            },
            reason: None,
        }
    }

    fn intro_detail(active: bool, duration_ms: f64, elapsed_ms: f64) -> Race3dIntroDetail {
        Race3dIntroDetail {
            level: "camera".to_string(),
            requested: "camera".to_string(),
            active,
            prepared: false,
            clip: Some("anm_fan_race0000_cam".to_string()),
            duration_ms,
            elapsed_ms,
            reason: None,
        }
    }

    #[test]
    fn after_staging_holds_while_the_board_is_active() {
        let mut session = streaming_session(RaceStartMode::AfterStaging, "entry");
        session.ready = Some(Race3dReady {
            staging_detail: Some(staging_detail(true)),
            ..Race3dReady::default()
        });

        assert_eq!(session.start_hold_bypass(), None);
        session.begin_start_gate();
        assert!(session.staging_wait.is_some(), "the hold was not taken");
        assert_eq!(session.phase, Race3dPhase::Streaming);

        let state = session.start_state();
        assert!(state.trace_loaded);
        assert!(state.holding);
        assert_eq!(state.mode, RaceStartMode::AfterStaging);
        assert_eq!(session.staging_release(), None);
    }

    /// An active course intro holds `race_start` even under `gate` staging, which has no board of
    /// its own: the flyover must never be cancelled on frame 1.
    #[test]
    fn an_active_intro_holds_even_a_gate_session() {
        let mut session = streaming_session(RaceStartMode::AfterStaging, "gate");
        session.ready = Some(Race3dReady {
            staging_detail: Some(staging_detail(false)),
            intro_detail: Some(intro_detail(true, 14_000.0, 500.0)),
            ..Race3dReady::default()
        });

        assert_eq!(session.start_hold_bypass(), None);
        session.begin_start_gate();
        assert!(session.staging_wait.is_some(), "the intro did not hold");
        assert_eq!(session.staging_release(), None);

        // The intro ending releases the hold through the state stream, not a timeout.
        session.status = Some(Race3dStatus {
            phase: "ready".to_string(),
            staging_detail: Some(staging_detail(false)),
            intro_detail: Some(intro_detail(false, 14_000.0, 14_000.0)),
            ..Race3dStatus::default()
        });
        session.release_start_on_pre_race();
        assert!(session.staging_wait.is_none());
    }

    /// A `loading` state describes the world being built, so its empty details never release a
    /// hold that Unity has not finished reporting on.
    #[test]
    fn a_loading_state_never_releases_the_hold() {
        let mut session = streaming_session(RaceStartMode::AfterStaging, "entry");
        session.ready = Some(Race3dReady {
            staging_detail: Some(staging_detail(true)),
            ..Race3dReady::default()
        });
        session.begin_start_gate();
        assert!(session.staging_wait.is_some());

        session.status = Some(Race3dStatus {
            phase: "loading".to_string(),
            staging_detail: Some(staging_detail(false)),
            ..Race3dStatus::default()
        });
        session.release_start_on_pre_race();
        assert!(
            session.staging_wait.is_some(),
            "a loading state started the race"
        );
    }

    /// The hold deadline covers the intro and the countdown that follows it, so a 20 s flyover
    /// plus a 6 s board is never cut short by the old fixed 15 s window.
    #[test]
    fn the_hold_deadline_covers_the_intro_and_the_board() {
        let mut session = streaming_session(RaceStartMode::AfterStaging, "entry");
        session.ready = Some(Race3dReady {
            staging_detail: Some(staging_detail(true)),
            intro_detail: Some(intro_detail(true, 20_000.0, 2_000.0)),
            ..Race3dReady::default()
        });
        // 18 s of intro left + 6 s of countdown + 15 s margin.
        assert_eq!(session.hold_timeout(), Duration::from_secs(39));

        // Nothing to measure still leaves the documented floor.
        let empty = streaming_session(RaceStartMode::AfterStaging, "entry");
        assert_eq!(empty.hold_timeout(), MIN_PRE_RACE_WAIT_TIMEOUT);
    }

    #[test]
    fn after_staging_starts_immediately_when_nothing_waits() {
        for (staging, detail, reason) in [
            ("gate", Some(staging_detail(true)), "gate_staging"),
            ("entry", None, "no_staging_detail"),
            ("entry", Some(staging_detail(false)), "staging_already_done"),
        ] {
            let mut session = streaming_session(RaceStartMode::AfterStaging, staging);
            session.ready = Some(Race3dReady {
                staging_detail: detail,
                ..Race3dReady::default()
            });
            assert_eq!(session.start_hold_bypass(), Some(reason));
            // No bridge is connected, so the send itself is refused; what this test proves is
            // the decision to send at once, not the transport.
            session.begin_start_gate();
            assert_eq!(session.staging_release(), Some(reason));
            assert!(session.staging_wait.is_none(), "{reason}: still holding");
        }
    }

    #[test]
    fn manual_mode_never_takes_a_bypass() {
        let mut session = streaming_session(RaceStartMode::Manual, "gate");
        session.ready = Some(Race3dReady {
            staging_detail: Some(staging_detail(true)),
            ..Race3dReady::default()
        });
        session.begin_start_gate();
        assert!(session.staging_wait.is_some());
        assert!(
            session.staging_deadline.is_none(),
            "a manual hold has no deadline"
        );
        assert_eq!(session.staging_release(), None);
        assert_eq!(session.phase, Race3dPhase::Streaming);

        // A delivered countdown end must not start a manual session on its own.
        session.status = Some(Race3dStatus {
            staging_detail: Some(staging_detail(false)),
            ..Race3dStatus::default()
        });
        session.release_start_on_pre_race();
        assert!(session.staging_wait.is_some());
        assert_eq!(session.phase, Race3dPhase::Streaming);
    }

    #[test]
    fn a_pre_race_state_from_another_session_is_ignored() {
        let mut session = streaming_session(RaceStartMode::AfterStaging, "entry");
        session.ready = Some(Race3dReady {
            staging_detail: Some(staging_detail(true)),
            ..Race3dReady::default()
        });
        session.begin_start_gate();
        assert!(session.staging_wait.is_some());

        session.handle_event(&json!({
            "evt": "race_state",
            "session_id": "r3d-other-9",
            "staging_detail": { "level": "entry", "active": false },
        }));
        assert!(
            session.staging_wait.is_some(),
            "stale state released the hold"
        );
    }

    #[test]
    fn the_wait_timeout_releases_the_hold() {
        let mut session = streaming_session(RaceStartMode::AfterStaging, "entry");
        session.ready = Some(Race3dReady {
            staging_detail: Some(staging_detail(true)),
            ..Race3dReady::default()
        });
        session.begin_start_gate();
        assert!(session.staging_wait.is_some());

        session.staging_wait = Some(Instant::now() - MIN_PRE_RACE_WAIT_TIMEOUT);
        session.staging_deadline = Some(Instant::now());
        session.advance_start_gate();
        assert_eq!(session.staging_release(), Some("staging_wait_timeout"));
        assert!(session.staging_wait.is_none());
        assert!(
            session
                .warnings
                .iter()
                .any(|w| w.contains("sent race_start anyway")),
            "the fallback was not recorded: {:?}",
            session.warnings
        );
    }

    #[test]
    fn start_race_needs_every_trace_loaded() {
        let mut session = streaming_session(RaceStartMode::Manual, "entry");
        assert!(session.traces_loaded());
        // Still `false`: the bridge is not connected in this test, so the send is refused.
        assert!(!session.start_race());

        // A partially streamed field is not startable either.
        let mut partial = Race3dSession {
            start_mode: RaceStartMode::Manual,
            phase: Race3dPhase::Streaming,
            result: Some(FieldRaceResult {
                umas: vec![one_trace(), one_trace()],
                order: vec![0, 1],
                finish_times: vec![1.0, 1.0],
                warnings: Vec::new(),
            }),
            ..Race3dSession::default()
        };
        partial.sent = 1;
        assert!(!partial.traces_loaded());
        assert!(!partial.start_race());

        // An empty field has nothing to race.
        let mut empty = Race3dSession {
            start_mode: RaceStartMode::Manual,
            phase: Race3dPhase::Streaming,
            result: Some(FieldRaceResult::default()),
            ..Race3dSession::default()
        };
        assert!(!empty.traces_loaded());
        assert!(!empty.start_race());
    }

    /// A synthetic field for the end-to-end check: `count` slots, `ticks` samples each, every one
    /// finishing. The 3D view only replays these samples, so the start timing does not depend on
    /// them being physically exact.
    fn e2e_field(count: usize, ticks: usize) -> (Race3dSetup, Vec<FieldUma>, FieldRaceResult) {
        let umas: Vec<FieldUma> = (0..count)
            .map(|slot| {
                uma(
                    1001 + slot as i32,
                    100101 + slot as i32 * 100,
                    &format!("E2E Uma {}", slot + 1),
                    2,
                    [1200.0, 1200.0, 800.0, 400.0, 400.0],
                    [1, 1, 1],
                )
            })
            .collect();
        let setup = Race3dSetup {
            course_id: 10506,
            track_id: 10005,
            distance: 2500,
            surface: 1,
            conditions: [1, 1, 4, 2],
            uma_count: count,
            player_count: 2.min(count),
            staging: "entry".to_string(),
            intro: "off".to_string(),
            audio_enabled: false,
            ..Race3dSetup::default()
        };
        let step = 0.066_666_7f32;
        let umas_trace: Vec<FieldUmaTrace> = (0..count)
            .map(|slot| {
                let base = 15.0 + slot as f32 * 0.2;
                let pos: Vec<f32> = (0..ticks)
                    .map(|tick| (tick as f32 * step * base).min(2500.0))
                    .collect();
                let speed: Vec<f32> = pos.iter().map(|_| base).collect();
                FieldUmaTrace {
                    slot,
                    gate_lane: slot as i32,
                    start_delay: 0.1,
                    pos,
                    speed,
                    lane: vec![0.625 * (1 + slot) as f32; ticks],
                    hp: vec![1000.0; ticks],
                    recorded_ticks: ticks,
                    skills: Vec::new(),
                    finish_time: 2500.0 / f64::from(base),
                }
            })
            .collect();
        let order: Vec<usize> = (0..count).collect();
        let finish_times = umas_trace.iter().map(|t| t.finish_time).collect();
        let result = FieldRaceResult {
            umas: umas_trace,
            order,
            finish_times,
            warnings: Vec::new(),
        };
        (setup, umas, result)
    }

    /// Drives a real session against the configured UmaYuLive player and returns the phase
    /// timeline with the wall-clock offset of each change.
    fn run_e2e(mode: RaceStartMode) -> Option<Vec<(String, Duration)>> {
        let data_path = crate::settings::get("gameaudio_jp_path")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if data_path.trim().is_empty() || !std::path::Path::new(data_path.trim()).is_dir() {
            eprintln!("race3d e2e: no game data path configured; skipping");
            return None;
        }
        let (setup, umas, result) = e2e_field(9, 400);
        let mut session = Race3dSession::default();
        if let Err(err) = session.start(setup, &umas, "Jp", &data_path, None) {
            eprintln!("race3d e2e: could not start a session ({err}); skipping");
            return None;
        }
        session.start_mode = mode;
        session.attach_result(result);

        let t0 = Instant::now();
        let mut timeline: Vec<(String, Duration)> = Vec::new();
        let mut last = session.phase.clone();
        while t0.elapsed() < Duration::from_secs(90) {
            session.poll();
            if session.phase != last {
                timeline.push((format!("{:?}", session.phase), t0.elapsed()));
                last = session.phase.clone();
            }
            if session.phase == Race3dPhase::Failed("trace ack timeout".to_string()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        session.shutdown();
        Some(timeline)
    }

    fn at(timeline: &[(String, Duration)], phase: &str) -> Option<Duration> {
        timeline
            .iter()
            .find(|(name, _)| name == phase)
            .map(|(_, at)| *at)
    }

    /// Phase 7D proof on the real player: `after_staging` holds `race_start` until the pre-race
    /// board's own countdown ends, so the board is visible for its full duration.
    ///
    /// `cargo test --release race3d::tests::e2e -- --ignored --nocapture`
    #[test]
    #[ignore = "spawns the real UmaYuLive player"]
    fn e2e_after_staging_shows_the_whole_board() {
        let Some(timeline) = run_e2e(RaceStartMode::AfterStaging) else {
            return;
        };
        println!("after_staging timeline: {timeline:?}");
        let playing = at(&timeline, "Playing").expect("the race started");
        let streaming = at(&timeline, "Streaming").expect("the traces streamed");
        let held = playing.saturating_sub(streaming);
        assert!(
            held >= Duration::from_millis(4500),
            "the board was cut after {held:?}; the countdown is 6 s and Phase 7D must not shorten it"
        );
    }

    /// Phase 7D proof on the real player: `manual` sends no `race_start` at all until the UI
    /// calls `start_race`, and the board finishes on its own in the meantime.
    ///
    /// `cargo test --release race3d::tests::e2e -- --ignored --nocapture`
    #[test]
    #[ignore = "spawns the real UmaYuLive player"]
    fn e2e_manual_waits_for_play() {
        let Some(timeline) = run_e2e(RaceStartMode::Manual) else {
            return;
        };
        println!("manual timeline: {timeline:?}");
        assert!(
            at(&timeline, "Playing").is_none(),
            "a manual session started by itself: {timeline:?}"
        );
        assert!(
            at(&timeline, "Streaming").is_some(),
            "the traces never loaded: {timeline:?}"
        );
    }

    #[test]
    fn race_3d_available_requires_developer_mode_and_enabled() {
        let dir = std::env::temp_dir().join(format!(
            "umayu_race3d_gate_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let p = dir.join("settings.json");
        let _guard = crate::settings::TestSettingsPath::redirect(&p);

        assert!(!crate::settings::developer_mode());
        assert!(race_enabled());
        assert!(!race_3d_available());

        assert!(crate::settings::set_developer_mode(true));
        assert!(race_3d_available());

        assert!(crate::settings::set("gamelive_race_enabled", json!(false)));
        assert!(!race_3d_available());

        assert!(crate::settings::set("gamelive_race_enabled", json!(true)));
        assert!(crate::settings::set_developer_mode(false));
        assert!(!race_3d_available());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
