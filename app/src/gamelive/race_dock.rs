//! The Race 3D control surface: one compact strip that drives the race Unity replays.
//!
//! It follows the same "one control surface" rule as the Live 3D controls and the same
//! `gamelive_control_mode` setting: in `dock` mode it is a frameless, always-on-top strip
//! hugging the bottom edge of the race's own UmaYuLive window; in `popup` mode it is a
//! floating desktop window. Either way it never covers the Race sim page, because it lives
//! in the race window's rectangle or in its own viewport, not over the app.
//!
//! It carries the transport (Play/Pause, restart, a seek bar in `mm:ss`, 0.25×–4× speed,
//! camera mode, mute, stop), the load/stream progress, the failure reason and the start-mode
//! selector, and it forwards every one of them to the Rust session, which owns the wire.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, CornerRadius, Margin, RichText, Sense, Stroke, pos2, vec2,
};

use crate::gamelive::LiveControlMode;
use crate::gamelive::playback::format_time_display;
use crate::race3d::{Race3dPhase, Race3dSession, RaceStartMode};
use crate::theme::pal;
use crate::ui_util::{badge, segmented};
use crate::win32;
use crate::window_layout::RACE_POPUP_DEFAULT_LOGICAL;

/// The dock strip's viewport id hash. Its builder is immutable: frameless, no taskbar entry,
/// never activated by the app, always on top.
pub const DOCK_VIEWPORT_ID: &str = "umayu_race_dock_viewport";

/// The pop-up strip's viewport id hash. Its builder is immutable too: a standard floating
/// always-on-top window with decorations.
pub const POPUP_VIEWPORT_ID: &str = "umayu_race_popup_viewport";

/// The race window's title (Unity `productName`), used to locate it for dock placement.
const UNITY_WINDOW_TITLE: &str = "UmaYu Live";

/// The strip's own window title; distinct from both the Unity window and the Live dock so
/// [`win32::find_window`] can never confuse them.
const DOCK_WINDOW_TITLE: &str = "UmaYu Race Dock";

/// Dock height in points: two rows plus margins, with a hidden scroll area as a guard.
const DOCK_HEIGHT: f32 = 104.0;

/// Minimum dock width when the race window is unusually narrow.
const DOCK_MIN_WIDTH: f32 = 620.0;

/// Horizontal side margin ratio relative to the race window's client area.
const DOCK_SIDE_MARGIN_RATIO: f32 = 0.03;

/// Distance floating above the bottom edge of the client area (points).
const DOCK_BOTTOM_MARGIN: f32 = 14.0;

/// How often the race window is re-located while its handle is unknown.
const RESCAN_INTERVAL: Duration = Duration::from_secs(1);

/// Speeds offered by the speed selector; Unity clamps to the same 0.25–4.0 range.
const SPEEDS: [f64; 5] = [0.25, 0.5, 1.0, 2.0, 4.0];

/// Camera modes the race protocol accepts (contract §5.7).
const CAMERAS: [&str; 4] = ["auto", "chase", "wide", "free"];

/// One control the user asked for, applied after the viewport closure so the session is
/// borrowed exactly once.
enum RaceAction {
    Start,
    Pause,
    Resume,
    Restart,
    Seek(f64),
    Speed(f64),
    Camera(&'static str),
    ToggleAudio(bool),
    ToggleBoard,
    Close,
}

/// Everything the strip draws, captured in one immutable read of the session.
#[derive(Clone)]
struct RaceSnapshot {
    phase: Race3dPhase,
    /// Unity's own phase word (`Loading`/`Ready`/`Playing`/`Paused`/`Finished`/`Closed`).
    unity_phase: String,
    session_id: String,
    uma_count: usize,
    distance: u32,
    playing: bool,
    pos_ms: f64,
    duration_ms: f64,
    rate: f64,
    finished: bool,
    finished_count: i64,
    /// Whether the post-finish winner celebration window is running (contract D26).
    celebrating: bool,
    /// Whether the Result Board is actually on screen (contract D26/D27).
    result_visible: bool,
    /// Whether a result board exists that can be restored after being hidden (contract D27).
    result_open: bool,
    audio_muted: bool,
    camera_mode: String,
    staging: String,
    /// The pre-race stage Unity is in (`paddock`/`entry`/`fading`/`gate`/`inactive`).
    staging_moment: String,
    /// Whether the pre-race moment is still running.
    staging_active: bool,
    /// Whether the course intro is still running.
    intro_active: bool,
    /// Whether the intro shot is resolved and posed behind the entry board (contract D25).
    intro_prepared: bool,
    /// The intro level in use (`camera`/`movie`/`procedural`/`off`).
    intro_level: String,
    progress_stage: String,
    progress_pct: f32,
    progress_detail: Option<String>,
    loaded_slots: usize,
    total_slots: usize,
    start_mode: RaceStartMode,
    trace_loaded: bool,
    holding: bool,
    release: Option<String>,
    warnings: Vec<String>,
}

/// The stage the strip names on its badge, derived from Unity's own state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RaceStage {
    Loading,
    Entry,
    Intro,
    Gate,
    Racing,
    Celebration,
    Finished,
}

impl RaceStage {
    /// The English label, translated through `lang.rs` when drawn.
    fn label(self) -> &'static str {
        match self {
            Self::Loading => "Loading",
            Self::Entry => "Entry board",
            Self::Intro => "Intro",
            Self::Gate => "On the gate",
            Self::Racing => "Racing",
            Self::Celebration => "Celebration",
            Self::Finished => "Finished",
        }
    }
}

impl RaceSnapshot {
    fn capture(session: &Race3dSession) -> Self {
        let status = session.status.clone().unwrap_or_default();
        let start = session.start_state();
        let total_slots = session
            .result
            .as_ref()
            .map_or(session.setup.uma_count, |r| r.umas.len());
        let duration_ms = if status.duration_ms > 0.0 {
            status.duration_ms
        } else {
            session
                .ready
                .as_ref()
                .map_or(0.0, |r| r.duration_est_secs * 1000.0)
        };
        let staging_detail = status
            .staging_detail
            .clone()
            .or_else(|| session.ready.as_ref().and_then(|r| r.staging_detail.clone()));
        let intro_detail = status
            .intro_detail
            .clone()
            .or_else(|| session.ready.as_ref().and_then(|r| r.intro_detail.clone()));
        Self {
            phase: session.phase.clone(),
            unity_phase: status.phase.clone(),
            session_id: session.setup.session_id.clone(),
            uma_count: session.setup.uma_count,
            distance: session.setup.distance,
            playing: status.playing,
            pos_ms: status.pos_ms,
            duration_ms,
            rate: if status.rate > 0.0 { status.rate } else { 1.0 },
            finished: status.finished,
            finished_count: status.finished_count,
            celebrating: status.celebrating,
            result_visible: status.result_visible,
            result_open: status.result_open,
            audio_muted: status.audio_muted,
            camera_mode: status.camera_mode,
            staging: if status.staging.is_empty() {
                session.setup.staging.clone()
            } else {
                status.staging
            },
            staging_moment: staging_detail
                .as_ref()
                .map_or_else(String::new, |d| d.moment.clone()),
            staging_active: staging_detail.as_ref().is_some_and(|d| d.active),
            intro_active: intro_detail.as_ref().is_some_and(|d| d.active),
            intro_prepared: intro_detail
                .as_ref()
                .is_some_and(|d| d.active && d.prepared),
            intro_level: intro_detail
                .map_or_else(String::new, |d| d.level),
            progress_stage: session.progress.stage.clone(),
            progress_pct: session.progress.pct,
            progress_detail: session.progress.detail.clone(),
            loaded_slots: session.sent.min(total_slots),
            total_slots,
            start_mode: start.mode,
            trace_loaded: start.trace_loaded,
            holding: start.holding,
            release: session.staging_release().map(str::to_string),
            warnings: session.warnings.clone(),
        }
    }

    /// The stage badge: what Unity is showing right now, not just what phase the session is in.
    fn stage(&self) -> RaceStage {
        match &self.phase {
            Race3dPhase::Idle
            | Race3dPhase::Launching
            | Race3dPhase::Loading
            | Race3dPhase::Ready
            | Race3dPhase::Failed(_) => RaceStage::Loading,
            Race3dPhase::Closed => RaceStage::Finished,
            Race3dPhase::Streaming => {
                if !self.trace_loaded {
                    RaceStage::Loading
                } else if self.intro_active && !self.intro_prepared {
                    RaceStage::Intro
                } else if self.staging_active && self.staging_moment != "gate" {
                    RaceStage::Entry
                } else {
                    RaceStage::Gate
                }
            }
            Race3dPhase::Playing | Race3dPhase::Finished => {
                if self.celebrating {
                    RaceStage::Celebration
                } else if self.finished || self.phase == Race3dPhase::Finished {
                    RaceStage::Finished
                } else {
                    RaceStage::Racing
                }
            }
        }
    }

    /// The phase as one short badge label.
    fn phase_label(&self) -> String {
        match &self.phase {
            Race3dPhase::Failed(_) => t!("Failed").to_string(),
            Race3dPhase::Closed => t!("Closed").to_string(),
            _ => t!(self.stage().label()).to_string(),
        }
    }

    /// Whether the pre-race sequence still owns the screen: the intro or the board is running.
    fn pre_race_active(&self) -> bool {
        self.phase == Race3dPhase::Streaming && (self.intro_active || self.staging_active)
    }

    /// A one-line description of what the race window is showing, for the status row.
    fn stage_detail(&self) -> String {
        match self.stage() {
            RaceStage::Loading => String::new(),
            RaceStage::Entry => {
                let moment = if self.staging_moment.is_empty() {
                    self.staging.as_str()
                } else {
                    self.staging_moment.as_str()
                };
                tf!("pre-race: {}", moment)
            }
            RaceStage::Intro => {
                let level = if self.intro_level.is_empty() {
                    self.staging.as_str()
                } else {
                    self.intro_level.as_str()
                };
                tf!("intro: {}", level)
            }
            RaceStage::Gate => t!("Lined up on the gate").to_string(),
            RaceStage::Racing => t!("Race in progress").to_string(),
            RaceStage::Celebration => t!("Winner celebration").to_string(),
            RaceStage::Finished => {
                if self.result_visible {
                    t!("Result board open").to_string()
                } else if self.result_open {
                    t!("Result board hidden").to_string()
                } else {
                    t!("Winner on the track").to_string()
                }
            }
        }
    }

    /// Whether the session is still assembling (no clock to seek yet).
    fn is_preparing(&self) -> bool {
        matches!(
            self.phase,
            Race3dPhase::Launching | Race3dPhase::Loading | Race3dPhase::Ready
        )
    }

    /// Whether Unity is answering state at all: the camera and speed selectors have nothing to
    /// echo until the session reports a mode, and sending them earlier floods the socket.
    fn has_state(&self) -> bool {
        !self.camera_mode.is_empty()
    }

    /// Whether the camera and speed selectors may send a command.
    fn can_retune(&self) -> bool {
        !self.is_preparing() && self.has_state() && self.phase.accepts_controls()
    }

    /// Whether the Play button starts the race (manual start or skip the pre-race moment).
    fn can_start(&self) -> bool {
        self.phase == Race3dPhase::Streaming && self.trace_loaded
    }

    /// Whether the transport may drive the clock (play, pause, seek, replay).
    fn can_transport(&self) -> bool {
        !self.is_preparing() && self.phase.accepts_controls()
    }
}

/// The control surface a frame should render into, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Surface {
    /// The frameless strip hugging the bottom edge of the race window.
    Dock,
    /// The floating desktop window (pop-up mode).
    Popup,
}

impl Surface {
    /// The stable `ViewportId` of this surface. Each surface owns an immutable builder, so
    /// switching surfaces closes one viewport and opens the other: no builder field ever flips
    /// on a live `ViewportId`, which is what makes `egui-wgpu` clear every surface (ROOT
    /// included) when `active`/`taskbar` change under a running window.
    fn viewport_id(self) -> egui::ViewportId {
        egui::ViewportId::from_hash_of(match self {
            Self::Dock => DOCK_VIEWPORT_ID,
            Self::Popup => POPUP_VIEWPORT_ID,
        })
    }
}

/// One request the deferred surface raises for the session, applied by the next `App::frame`.
enum RaceUiEvent {
    CloseRequested,
    Action(RaceAction),
    StartMode(RaceStartMode),
}

/// What the deferred surface draws and what it reports back, shared across the viewport pass.
#[derive(Default)]
struct RaceDockShared {
    /// The latest owned read of the session, captured by the host every frame.
    snapshot: Option<RaceSnapshot>,
    /// Seek position held while the user drags the bar, in milliseconds.
    scrub_ms: Option<f64>,
    /// Requests raised by the surface pass, drained by the host on the next tick.
    pending: Vec<RaceUiEvent>,
}

/// Manages the Race 3D control strip.
pub struct RaceDockPlugin {
    /// Whether a control surface is currently on screen for the race session.
    pub is_open: bool,
    /// The race window's handle, re-located by exact title/pid when it goes stale.
    hwnd: Option<win32::Hwnd>,
    /// When the race window was last re-located (rescan throttle).
    last_scan: Instant,
    /// Seek position held while the user drags the bar, in milliseconds.
    scrub_ms: Option<f64>,
    /// The strip's own window handle, for Win32 glass/corners in dock mode.
    dock_hwnd: Option<win32::Hwnd>,
    /// Last pixel dimensions for which Win32 glass and corners were applied.
    last_dock_size: Option<(i32, i32)>,
    /// Last position and size sent to the viewport, to avoid redundant command spam.
    last_rect_pts: Option<(egui::Pos2, egui::Vec2)>,
    /// State handed to (and handed back by) the deferred viewport pass.
    shared: Arc<Mutex<RaceDockShared>>,
    /// Which surface's viewport is open right now.
    shown: Option<Surface>,
    /// Last physical dock rect applied with `SetWindowPos` on a mixed-DPI monitor.
    last_outer_px: Option<[i32; 4]>,
    /// Last pop-up geometry taken from the layout plan, so a new plan repositions exactly once.
    last_placement: Option<(egui::Pos2, egui::Vec2)>,
}

impl Default for RaceDockPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl RaceDockPlugin {
    /// Creates a new plug-in instance.
    pub fn new() -> Self {
        Self {
            is_open: false,
            hwnd: None,
            last_scan: Instant::now(),
            scrub_ms: None,
            dock_hwnd: None,
            last_dock_size: None,
            last_rect_pts: None,
            shared: Arc::new(Mutex::new(RaceDockShared::default())),
            shown: None,
            last_outer_px: None,
            last_placement: None,
        }
    }

    /// Locks the shared surface state, recovering from a poisoned lock instead of panicking.
    fn lock(&self) -> std::sync::MutexGuard<'_, RaceDockShared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Closes whichever surface viewport is open, if any.
    fn close_surface(&mut self, ctx: &egui::Context) {
        if let Some(surface) = self.shown.take() {
            ctx.send_viewport_cmd_to(surface.viewport_id(), egui::ViewportCommand::Close);
        }
    }

    /// Resets the strip so it can arm freshly for a new session.
    pub fn reset(&mut self) {
        self.is_open = false;
        self.hwnd = None;
        self.last_scan = Instant::now();
        self.scrub_ms = None;
        self.dock_hwnd = None;
        self.last_dock_size = None;
        self.last_rect_pts = None;
        self.shown = None;
        self.last_outer_px = None;
        self.last_placement = None;
        let mut shared = self.lock();
        shared.snapshot = None;
        shared.scrub_ms = None;
        shared.pending.clear();
    }

    /// Whether the user is dragging the seek bar (the strip must not be closed under them).
    pub fn is_scrubbing(&self) -> bool {
        self.scrub_ms.is_some()
    }

    /// Renders and updates the strip. Call once per frame from `App::frame`.
    ///
    /// The strip lives in a deferred viewport: it never creates an OS window, swapchain or
    /// surface inside the ROOT frame, so the Race sim page keeps ticking while Unity boots, and
    /// it never flips a builder flag on a live `ViewportId` (dock and pop-up own separate ids).
    pub fn update(
        &mut self,
        ctx: &egui::Context,
        session: &mut Race3dSession,
        placement: Option<crate::window_layout::WindowPlacement>,
    ) {
        // 1. Apply whatever the surface asked for on the previous tick.
        let (pending, scrub) = {
            let mut shared = self.lock();
            (std::mem::take(&mut shared.pending), shared.scrub_ms)
        };
        self.scrub_ms = scrub;
        for event in pending {
            match event {
                RaceUiEvent::CloseRequested => {
                    session.shutdown();
                    self.close_surface(ctx);
                    self.reset();
                    return;
                }
                RaceUiEvent::StartMode(mode) => {
                    session.set_live_start_mode(mode);
                    crate::race3d::set_start_mode(mode);
                }
                RaceUiEvent::Action(action) => {
                    if self.apply_action(ctx, session, action) {
                        return;
                    }
                }
            }
        }

        // 2. A session that ended has no surface: the inline Race sim banner shows the outcome.
        if !session.phase.is_active() {
            self.close_surface(ctx);
            self.reset();
            return;
        }

        let snapshot = RaceSnapshot::capture(session);
        let dock_mode = crate::gamelive::control_mode() == LiveControlMode::Dock;

        // 3. Where the strip goes: Unity's bottom edge (dock) or its own window (pop-up). A dock
        // whose Unity window is still hidden stays unopened — the Race sim tab shows the inline
        // launch/loading status instead of a temporary floating window.
        //
        // Two independent gates, both data-driven: Unity only has a race window once it built the
        // scene (`Launching`/`Loading` still run behind its bootstrap), and its preload window is
        // only *revealed* once the stealth styles are gone (see `win32::is_window_revealed`).
        let scene_built = matches!(
            session.phase,
            Race3dPhase::Ready
                | Race3dPhase::Streaming
                | Race3dPhase::Playing
                | Race3dPhase::Finished
        );
        let mut dock_rect: Option<(egui::Pos2, egui::Vec2)> = None;
        // The same rect in screen pixels, for the mixed-DPI placement below.
        let mut dock_px: Option<[i32; 4]> = None;
        if dock_mode && scene_built {
            if self.hwnd.is_some_and(|h| !win32::is_window(h)) {
                self.hwnd = None;
            }
            if self.hwnd.is_none() && self.last_scan.elapsed() >= RESCAN_INTERVAL {
                self.hwnd = win32::find_window(session.bridge.child_pid(), UNITY_WINDOW_TITLE);
                self.last_scan = Instant::now();
            }
            if self.hwnd.is_some_and(|h| !win32::is_window_revealed(h)) {
                self.hwnd = None;
            }
            if let Some(hwnd) = self.hwnd
                && let Some(r) = win32::window_client_rect_screen(hwnd)
            {
                // The strip hugs the race window, so its geometry converts with that window's
                // own per-monitor DPI: the root `pixels_per_point()` is the app window's scale
                // factor and would misplace the strip on a mixed-DPI monitor.
                let ppp = win32::dpi_scale(hwnd).max(0.5);
                let client_w = ((r[2] - r[0]) as f32 / ppp).max(100.0);
                let width = (client_w * (1.0 - 2.0 * DOCK_SIDE_MARGIN_RATIO))
                    .clamp(DOCK_MIN_WIDTH.min(client_w), client_w);
                let x = r[0] as f32 / ppp + (client_w - width) / 2.0;
                let y = r[3] as f32 / ppp - DOCK_HEIGHT - DOCK_BOTTOM_MARGIN;
                dock_rect = Some((pos2(x, y), vec2(width, DOCK_HEIGHT)));
                let (left, top) = ((x * ppp).round() as i32, (y * ppp).round() as i32);
                dock_px = Some([
                    left,
                    top,
                    left + (width * ppp).round() as i32,
                    top + (DOCK_HEIGHT * ppp).round() as i32,
                ]);
            }
        }
        let surface = if dock_mode {
            dock_rect.map(|_| Surface::Dock)
        } else {
            Some(Surface::Popup)
        };
        let Some(surface) = surface else {
            self.close_surface(ctx);
            self.is_open = false;
            self.last_rect_pts = None;
            return;
        };

        // 4. Switching dock <-> pop-up closes one viewport and opens the other; the builders are
        // immutable per id, so `ViewportBuilder::patch` never asks for a window recreation.
        if self.shown != Some(surface) {
            self.close_surface(ctx);
            self.last_rect_pts = None;
            self.dock_hwnd = None;
            self.last_dock_size = None;
            self.scrub_ms = None;
            self.shown = Some(surface);
        }
        self.is_open = true;
        let viewport_id = surface.viewport_id();
        {
            let mut shared = self.lock();
            shared.snapshot = Some(snapshot.clone());
            shared.scrub_ms = self.scrub_ms;
        }

        // Where the plan puts the pop-up, in its own logical points.
        let popup_target = placement.map(|p| {
            (
                pos2(p.logical_rect.x, p.logical_rect.y),
                vec2(p.logical_rect.width, p.logical_rect.height),
            )
        });
        let mut builder = match surface {
            Surface::Dock => {
                let Some((pos, size)) = dock_rect else {
                    // A dock only exists while the race window's rect is known.
                    self.close_surface(ctx);
                    self.is_open = false;
                    self.last_rect_pts = None;
                    return;
                };
                egui::ViewportBuilder::default()
                    .with_title(DOCK_WINDOW_TITLE)
                    .with_decorations(false)
                    .with_always_on_top()
                    .with_taskbar(false)
                    .with_active(false)
                    .with_position(pos)
                    .with_inner_size(size)
                    .with_min_inner_size([DOCK_MIN_WIDTH, DOCK_HEIGHT])
            }
            Surface::Popup => {
                let mut builder = egui::ViewportBuilder::default()
                    .with_title(tf!(
                        "Race 3D — {} umas, {} m",
                        snapshot.uma_count,
                        snapshot.distance
                    ))
                    .with_always_on_top()
                    .with_inner_size([RACE_POPUP_DEFAULT_LOGICAL.0, RACE_POPUP_DEFAULT_LOGICAL.1])
                    .with_min_inner_size([420.0, 210.0]);
                if let Some((pos, size)) = popup_target {
                    builder = builder.with_position(pos).with_inner_size(size);
                }
                builder
            }
        };
        if let Some(icon) = crate::window_icon() {
            builder = builder.with_icon(icon);
        }

        // A pop-up follows a new plan exactly once, then a manual drag is never fought.
        if surface == Surface::Popup && popup_target != self.last_placement {
            if let Some((pos, size)) = popup_target {
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::OuterPosition(pos));
                ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::InnerSize(size));
            }
            self.last_placement = popup_target;
        }
        // A dock never takes focus from the race window: position and size only.
        if let Some((pos, size)) = dock_rect
            && self.last_rect_pts != Some((pos, size))
        {
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::OuterPosition(pos));
            ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::InnerSize(size));
            self.last_rect_pts = Some((pos, size));
        }
        if let Some((_, size)) = dock_rect {
            if self.dock_hwnd.is_none_or(|h| !win32::is_window(h)) {
                self.dock_hwnd = win32::find_window(Some(std::process::id()), DOCK_WINDOW_TITLE);
            }
            if let Some(h) = self.dock_hwnd {
                // Glass and corners follow the dock's own per-monitor DPI.
                let dpi = win32::dpi_scale(h);
                let dims = ((size.x * dpi).round() as i32, (size.y * dpi).round() as i32);
                // Mixed DPI: the viewport commands travel in logical points, so on a monitor
                // whose scale differs from the root they land a few pixels off. Place the strip
                // with exact physical pixels instead.
                if (dpi - ctx.pixels_per_point()).abs() > 0.01
                    && let Some(rect) = dock_px
                    && self.last_outer_px != Some(rect)
                {
                    win32::set_window_outer_rect(h, rect, false);
                    self.last_outer_px = Some(rect);
                }
                if self.last_dock_size != Some(dims) {
                    win32::apply_dock_glass_and_corners(
                        h,
                        dims.0,
                        dims.1,
                        (8.0 * dpi).round() as i32,
                    );
                    self.last_dock_size = Some(dims);
                }
            }
        }

        // 5. The surface itself: deferred, so its pass runs outside the ROOT frame.
        let shared = Arc::clone(&self.shared);
        let docked = surface == Surface::Dock;
        ctx.show_viewport_deferred(viewport_id, builder, move |ui, _class| {
            paint_surface(ui, &shared, docked);
        });
    }

    /// Applies one control raised by the surface; `true` when it ended the session.
    fn apply_action(
        &mut self,
        ctx: &egui::Context,
        session: &mut Race3dSession,
        action: RaceAction,
    ) -> bool {
        match action {
            RaceAction::Start => {
                session.start_race();
            }
            RaceAction::Pause => {
                if !session.pause() {
                    session
                        .warnings
                        .push(t!("Unity refused the pause command").to_string());
                }
            }
            RaceAction::Resume => {
                if !session.resume() {
                    session
                        .warnings
                        .push(t!("Unity refused the resume command").to_string());
                }
            }
            RaceAction::Restart => {
                if !session.restart_race() {
                    session
                        .warnings
                        .push(t!("Unity refused the replay command").to_string());
                }
            }
            RaceAction::Seek(ms) => {
                session.seek(ms);
            }
            RaceAction::Speed(rate) => {
                session.set_speed(rate);
            }
            RaceAction::Camera(mode) => {
                session.set_camera(mode);
            }
            RaceAction::ToggleAudio(enabled) => {
                session.set_audio(Some(enabled), None);
            }
            RaceAction::ToggleBoard => {
                if !session.toggle_result_board() {
                    session
                        .warnings
                        .push(t!("Unity refused the result board command").to_string());
                }
            }
            RaceAction::Close => {
                session.shutdown();
                self.close_surface(ctx);
                self.reset();
                return true;
            }
        }
        false
    }
}

/// Draws one deferred surface pass and hands its requests back to the host.
fn paint_surface(ui: &mut egui::Ui, shared: &Arc<Mutex<RaceDockShared>>, docked: bool) {
    let close_requested = ui.ctx().input(|i| i.viewport().close_requested());
    let (snapshot, mut scrub_ms) = {
        let state = shared.lock().unwrap_or_else(|e| e.into_inner());
        (state.snapshot.clone(), state.scrub_ms)
    };
    let Some(snapshot) = snapshot else {
        return;
    };
    let prev_scrub_ms = scrub_ms;

    let p = pal(ui);
    let frame = if docked {
        egui::Frame::new()
            .fill(p.bg)
            .stroke(Stroke::new(1.0, p.border.gamma_multiply(0.80)))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(12, 8))
    } else {
        egui::Frame::new()
            .fill(p.bg)
            .inner_margin(Margin::symmetric(12, 10))
    };

    let mut action: Option<RaceAction> = None;
    let mut new_mode: Option<RaceStartMode> = None;
    egui::CentralPanel::default().frame(frame).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        egui::ScrollArea::vertical()
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                paint_strip(ui, &snapshot, &mut action, &mut new_mode, &mut scrub_ms);
            });
    });

    // The surface expresses its state changes as data; only a real interaction needs the host's
    // next tick immediately. An idle repaint must never wake ROOT (that was a cross-viewport
    // repaint ping-pong: every dock paint re-requested the host, which repainted the dock).
    let interacted =
        close_requested || new_mode.is_some() || action.is_some() || scrub_ms != prev_scrub_ms;
    {
        let mut state = shared.lock().unwrap_or_else(|e| e.into_inner());
        state.scrub_ms = scrub_ms;
        if close_requested {
            state.pending.push(RaceUiEvent::CloseRequested);
        }
        if let Some(mode) = new_mode {
            state.pending.push(RaceUiEvent::StartMode(mode));
        }
        if let Some(action) = action {
            state.pending.push(RaceUiEvent::Action(action));
        }
    }
    // The host owns the session, so it applies these on the very next tick.
    if interacted {
        ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
    }
}

/// The whole strip: the transport row and, below it, the status and start-mode row.
fn paint_strip(
    ui: &mut egui::Ui,
    snap: &RaceSnapshot,
    action: &mut Option<RaceAction>,
    new_mode: &mut Option<RaceStartMode>,
    scrub_ms: &mut Option<f64>,
) {
    paint_transport_row(ui, snap, action, scrub_ms);
    ui.add_space(4.0);
    paint_status_row(ui, snap, new_mode);
}

/// Row 1: the session badge, transport, seek bar, time, speed, camera and mute.
fn paint_transport_row(
    ui: &mut egui::Ui,
    snap: &RaceSnapshot,
    action: &mut Option<RaceAction>,
    scrub_ms: &mut Option<f64>,
) {
    let p = pal(ui);
    let accent = match &snap.phase {
        Race3dPhase::Failed(_) => p.bad,
        Race3dPhase::Closed => p.weak,
        _ => match snap.stage() {
            RaceStage::Loading => p.weak,
            RaceStage::Entry => p.gold,
            RaceStage::Intro => p.accent,
            RaceStage::Gate => p.warn,
            RaceStage::Racing => p.accent,
            RaceStage::Celebration => p.good,
            RaceStage::Finished => p.good,
        },
    };
    ui.horizontal(|ui| {
        badge(ui, snap.phase_label(), accent);
        if snap.uma_count > 0 {
            ui.label(
                RichText::new(tf!("{} umas", snap.uma_count))
                    .size(11.0)
                    .color(p.weak),
            );
        }
        if !snap.session_id.is_empty() {
            ui.label(
                RichText::new(short_session_id(&snap.session_id))
                    .size(10.0)
                    .color(p.weak.gamma_multiply(0.8)),
            )
            .on_hover_text(snap.session_id.clone());
        }

        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("⏹").size(12.0).color(p.warn))
                        .fill(p.warn.gamma_multiply(0.12))
                        .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.35)))
                        .min_size(vec2(26.0, 24.0))
                        .corner_radius(CornerRadius::same(6)),
                )
                .on_hover_text(t!("Stop the 3D race"))
                .clicked()
            {
                *action = Some(RaceAction::Close);
            }

            let muted = snap.audio_muted;
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(if muted { "🔇" } else { "🔊" })
                            .size(12.0)
                            .color(if muted { p.warn } else { p.text }),
                    )
                    .fill(if muted {
                        p.warn.gamma_multiply(0.12)
                    } else {
                        Color32::TRANSPARENT
                    })
                    .min_size(vec2(26.0, 24.0))
                    .corner_radius(CornerRadius::same(6)),
                )
                .on_hover_text(if muted {
                    t!("Turn the race music back on")
                } else {
                    t!("Mute the race music")
                })
                .clicked()
            {
                *action = Some(RaceAction::ToggleAudio(muted));
            }

            // The Result Board can only be toggled once Unity has one to toggle.
            if snap.result_open || snap.result_visible {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(if snap.result_visible { "▤" } else { "▥" })
                                .size(12.0)
                                .color(p.text),
                        )
                        .fill(if snap.result_visible {
                            p.accent.gamma_multiply(0.16)
                        } else {
                            Color32::TRANSPARENT
                        })
                        .min_size(vec2(26.0, 24.0))
                        .corner_radius(CornerRadius::same(6)),
                    )
                    .on_hover_text(if snap.result_visible {
                        t!("Hide the result board")
                    } else {
                        t!("Show the result board")
                    })
                    .clicked()
                {
                    *action = Some(RaceAction::ToggleBoard);
                }
            }

            // The selectors only speak when the user actually picks a different value: comparing
            // against the reported state alone would re-send `race_camera` on every frame while
            // Unity has not echoed a mode yet (the loading flood the plan set out to fix).
            let retune = snap.can_retune();
            let mut camera = CAMERAS
                .iter()
                .copied()
                .find(|m| *m == snap.camera_mode)
                .unwrap_or("auto");
            let camera_before = camera;
            let camera_options = [
                (
                    "auto",
                    t!("🎥 Auto").to_string(),
                    t!("Follow the authored camera direction"),
                ),
                (
                    "chase",
                    t!("Chase").to_string(),
                    t!("Follow the leading uma from behind"),
                ),
                (
                    "wide",
                    t!("Wide").to_string(),
                    t!("The whole field in one shot"),
                ),
                (
                    "free",
                    t!("🖱 Free").to_string(),
                    t!("A free camera you move yourself"),
                ),
            ];
            ui.add_enabled_ui(retune, |ui| {
                segmented(ui, &mut camera, &camera_options);
            });
            if camera != camera_before {
                *action = Some(RaceAction::Camera(camera));
            }

            let mut rate = snap.rate;
            let rate_before = rate;
            let speed_options: Vec<(f64, String, &str)> = SPEEDS
                .iter()
                .map(|v| {
                    (
                        *v,
                        format!("{v}×"),
                        if *v == 1.0 {
                            t!("Real time")
                        } else {
                            t!("Playback speed")
                        },
                    )
                })
                .collect();
            ui.add_enabled_ui(retune, |ui| {
                segmented(ui, &mut rate, &speed_options);
            });
            if (rate - rate_before).abs() > 1e-9 {
                *action = Some(RaceAction::Speed(rate));
            }
        });
    });

    ui.add_space(4.0);

    ui.horizontal(|ui| {
        let settle = !snap.can_transport();
        // The primary button follows the stage: Skip while the intro or the board still owns the
        // screen, Pause while racing, Replay once the field has crossed the line.
        let skip = snap.pre_race_active();
        let replay = !skip && !snap.playing && snap.phase == Race3dPhase::Finished;
        let play_icon = if skip {
            "⏭"
        } else if snap.playing {
            "⏸"
        } else if replay {
            "↺"
        } else {
            "▶"
        };
        let play_tip = if skip {
            t!("Skip intro and start race")
        } else if snap.playing {
            t!("Pause")
        } else if replay {
            t!("Replay the race from the gate")
        } else if snap.can_start() {
            t!("Start the race")
        } else {
            t!("Play")
        };
        ui.add_enabled_ui(!settle, |ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(play_icon)
                            .size(13.0)
                            .strong()
                            .color(p.on_accent),
                    )
                    .fill(p.accent)
                    .min_size(vec2(38.0, 24.0))
                    .corner_radius(CornerRadius::same(6)),
                )
                .on_hover_text(play_tip)
                .clicked()
            {
                *action = Some(if skip || snap.can_start() {
                    // Unity cancels the running intro and board on `race_start`, which is exactly
                    // the skip the user asked for.
                    RaceAction::Start
                } else if snap.playing {
                    RaceAction::Pause
                } else if replay {
                    RaceAction::Restart
                } else if snap.unity_phase.eq_ignore_ascii_case("paused") {
                    RaceAction::Resume
                } else {
                    RaceAction::Restart
                });
            }
        });

        ui.add_enabled_ui(!settle, |ui| {
            if ui
                .add(
                    egui::Button::new(RichText::new("⏮").size(12.0).color(p.text))
                        .min_size(vec2(26.0, 24.0))
                        .corner_radius(CornerRadius::same(6)),
                )
                .on_hover_text(t!("Back to the start of the race"))
                .clicked()
            {
                *action = Some(RaceAction::Restart);
                *scrub_ms = None;
            }
        });

        ui.add_space(4.0);
        paint_seek_bar(ui, snap, action, scrub_ms, settle);
    });
}

/// The video-player style seek bar: `mm:ss` clock, latch while dragging, snap to 100 ms.
fn paint_seek_bar(
    ui: &mut egui::Ui,
    snap: &RaceSnapshot,
    action: &mut Option<RaceAction>,
    scrub_ms: &mut Option<f64>,
    disabled: bool,
) {
    let p = pal(ui);
    let dur_ms = snap.duration_ms.max(0.0);
    let pos_ms = scrub_ms.unwrap_or(snap.pos_ms).clamp(0.0, dur_ms.max(0.0));
    let time_text = format!(
        "{} / {}",
        format_time_display((pos_ms / 1000.0) as f32),
        format_time_display((dur_ms / 1000.0) as f32)
    );
    let enabled = dur_ms > 0.0 && !disabled && !snap.is_preparing();

    let bar_width = (ui.available_width() - 104.0).max(60.0);
    let (bar_rect, resp) = ui.allocate_exact_size(vec2(bar_width, 20.0), Sense::click_and_drag());
    let track_h = 5.0;
    let track_rect = egui::Rect::from_min_max(
        pos2(bar_rect.left(), bar_rect.center().y - track_h / 2.0),
        pos2(bar_rect.right(), bar_rect.center().y + track_h / 2.0),
    );
    let painter = ui.painter();
    painter.rect_filled(track_rect, CornerRadius::same(2), p.raised);
    let frac = if dur_ms > 0.0 {
        (pos_ms / dur_ms).clamp(0.0, 1.0) as f32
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
    let thumb = pos2(
        track_rect.left() + frac * track_rect.width(),
        bar_rect.center().y,
    );
    painter.circle_filled(thumb, 5.5, Color32::WHITE);
    painter.circle_stroke(thumb, 5.5, Stroke::new(1.5, p.accent));

    if enabled {
        let target_at = |x: f32| {
            let f = ((x - track_rect.left()) / track_rect.width()).clamp(0.0, 1.0) as f64;
            (f * dur_ms / 100.0).round() * 100.0
        };
        if resp.drag_stopped() {
            let target = scrub_ms.unwrap_or(pos_ms);
            *action = Some(RaceAction::Seek(target));
            *scrub_ms = None;
        } else if resp.drag_started() || resp.dragged() {
            *scrub_ms = Some(
                resp.interact_pointer_pos()
                    .map_or(pos_ms, |pp| target_at(pp.x)),
            );
        } else if resp.clicked() {
            *action = Some(RaceAction::Seek(
                resp.interact_pointer_pos()
                    .map_or(pos_ms, |pp| target_at(pp.x)),
            ));
            *scrub_ms = None;
        }
    }
    let hover = scrub_ms.unwrap_or(pos_ms);
    resp.on_hover_text(format!(
        "⏱ {}",
        format_time_display((hover / 1000.0) as f32)
    ));

    ui.label(
        RichText::new(time_text)
            .size(11.0)
            .color(if scrub_ms.is_some() { p.accent } else { p.weak }),
    );
}

/// Row 2: progress while assembling, or the result/error line, then the start-mode selector.
fn paint_status_row(ui: &mut egui::Ui, snap: &RaceSnapshot, new_mode: &mut Option<RaceStartMode>) {
    let p = pal(ui);

    ui.horizontal(|ui| {
        match &snap.phase {
            Race3dPhase::Failed(reason) => {
                ui.label(RichText::new("⚠").size(13.0).color(p.bad));
                ui.label(
                    RichText::new(tf!("Race 3D stopped: {}", reason))
                        .size(11.5)
                        .color(p.bad),
                );
            }
            _ if snap.is_preparing() => {
                ui.spinner();
                let detail = snap
                    .progress_detail
                    .as_deref()
                    .map(|d| format!(" · {d}"))
                    .unwrap_or_default();
                let stage = if snap.progress_stage.is_empty() {
                    t!("Preparing the race").to_string()
                } else {
                    snap.progress_stage.clone()
                };
                ui.add(
                    egui::ProgressBar::new((snap.progress_pct / 100.0).clamp(0.0, 1.0))
                        .desired_width(150.0)
                        .text(format!("{stage}{detail}")),
                );
            }
            _ => {
                let field = tf!("{}/{} traces", snap.loaded_slots, snap.total_slots);
                ui.label(RichText::new(field).size(11.0).color(p.weak));
                if snap.finished {
                    badge(
                        ui,
                        tf!("{}/{} finished", snap.finished_count, snap.total_slots),
                        p.good,
                    );
                }
                if snap.result_visible {
                    badge(ui, t!("Result board"), p.good);
                }
                ui.label(
                    RichText::new(snap.stage_detail())
                        .size(11.0)
                        .color(p.weak),
                );
            }
        }

        if !snap.warnings.is_empty() {
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                badge(ui, tf!("⚠ {} missing", snap.warnings.len()), p.warn)
                    .on_hover_text(snap.warnings.join("\n"));
            });
        }
    });

    ui.add_space(3.0);

    ui.horizontal(|ui| {
        let mut mode = snap.start_mode;
        let options = [
            (
                RaceStartMode::AfterStaging,
                t!("Automatic after the pre-race moment").to_string(),
                t!("The entry board and its countdown play out, then the race starts on its own"),
            ),
            (
                RaceStartMode::Manual,
                t!("Wait for Play").to_string(),
                t!("Every trace loads first and the pre-race moment stays up until you press Play"),
            ),
        ];
        segmented(ui, &mut mode, &options);
        if mode != snap.start_mode {
            *new_mode = Some(mode);
        }

        let hint = if snap.holding {
            match snap.start_mode {
                RaceStartMode::Manual => t!("Waiting for Play").to_string(),
                RaceStartMode::AfterStaging => t!("Waiting for the pre-race moment").to_string(),
            }
        } else if let Some(reason) = snap.release.as_deref() {
            tf!("started without the pre-race moment ({})", reason)
        } else {
            t!("The race starts on its own after the pre-race moment").to_string()
        };
        ui.label(RichText::new(hint).size(10.5).color(p.weak));
    });
}

/// A short session id for the strip: the last two dash-separated parts of `r3d-<ms>-<n>`.
fn short_session_id(id: &str) -> String {
    let parts: Vec<&str> = id.split('-').collect();
    parts[parts.len().saturating_sub(2)..].join("-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::race3d::Race3dStatus;
    use crate::race3d::{Race3dIntroDetail, Race3dStagingDetail};
    use crate::sim::field::{FieldRaceResult, FieldUmaTrace};

    fn session_in_playing() -> Race3dSession {
        let mut session = Race3dSession::default();
        session.setup.session_id = "r3d-1763600000000-7".to_string();
        session.setup.uma_count = 9;
        session.setup.distance = 2500;
        session.setup.staging = "entry".to_string();
        session.phase = Race3dPhase::Playing;
        session.status = Some(Race3dStatus {
            phase: "Playing".to_string(),
            playing: true,
            pos_ms: 62_500.0,
            duration_ms: 148_200.0,
            rate: 1.0,
            camera_mode: "auto".to_string(),
            staging: "entry".to_string(),
            audio_volume: 0.8,
            ..Race3dStatus::default()
        });
        session.result = Some(FieldRaceResult {
            umas: (0..9)
                .map(|slot| FieldUmaTrace {
                    slot,
                    gate_lane: slot as i32,
                    start_delay: 0.1,
                    pos: vec![0.0],
                    speed: vec![0.0],
                    lane: vec![0.0],
                    hp: vec![1000.0],
                    recorded_ticks: 1,
                    skills: Vec::new(),
                    finish_time: 148.0,
                })
                .collect(),
            order: (0..9).collect(),
            finish_times: vec![148.0; 9],
            warnings: Vec::new(),
        });
        session.sent = 9;
        session
    }

    #[test]
    fn snapshot_reads_the_session() {
        let snap = RaceSnapshot::capture(&session_in_playing());
        assert_eq!(snap.phase_label(), "Racing");
        assert!(snap.playing);
        assert_eq!(snap.duration_ms, 148_200.0);
        assert_eq!(snap.loaded_slots, 9);
        assert_eq!(snap.total_slots, 9);
        assert!(!snap.can_start(), "a playing race is not waiting to start");
        assert!(!snap.is_preparing());
    }

    #[test]
    fn a_failed_session_keeps_its_reason() {
        let mut session = session_in_playing();
        session.phase = Race3dPhase::Failed("trace ack timeout".to_string());
        let snap = RaceSnapshot::capture(&session);
        assert_eq!(snap.phase_label(), "Failed");
        assert!(matches!(snap.phase, Race3dPhase::Failed(ref r) if r == "trace ack timeout"));
    }

    #[test]
    fn a_streamed_field_can_be_started() {
        let mut session = session_in_playing();
        session.phase = Race3dPhase::Streaming;
        session.status = None;
        let snap = RaceSnapshot::capture(&session);
        assert!(snap.can_start());
        assert_eq!(snap.loaded_slots, snap.total_slots);
    }

    #[test]
    fn short_session_id_keeps_the_tail() {
        assert_eq!(short_session_id("r3d-1763600000000-7"), "1763600000000-7");
        assert_eq!(short_session_id("plain"), "plain");
    }

    /// The strip's start-mode selector persists, so the choice survives an app restart.
    #[test]
    fn start_mode_choice_persists() {
        let saved = crate::settings::get("gamelive_race_start_mode");
        assert!(crate::race3d::set_start_mode(RaceStartMode::Manual));
        assert_eq!(
            crate::race3d::configured_start_mode(),
            RaceStartMode::Manual
        );
        assert!(crate::race3d::set_start_mode(RaceStartMode::AfterStaging));
        assert_eq!(
            crate::race3d::configured_start_mode(),
            RaceStartMode::AfterStaging
        );
        crate::settings::set(
            "gamelive_race_start_mode",
            saved.unwrap_or(serde_json::Value::Null),
        );
    }

    /// Switching to `manual` after the traces loaded holds the start; switching back to
    /// `after_staging` with nothing left to wait for releases it at once.
    #[test]
    fn switching_modes_releases_or_holds_the_start() {
        let mut session = session_in_playing();
        session.phase = Race3dPhase::Streaming;
        session.status = None;
        session.setup.staging = "gate".to_string();
        assert!(session.set_live_start_mode(RaceStartMode::Manual));
        assert!(session.start_state().holding, "manual holds the start");

        session.set_live_start_mode(RaceStartMode::AfterStaging);
        assert_eq!(
            session.staging_release(),
            Some("gate_staging"),
            "gate staging has nothing to wait for"
        );
    }

    /// The strip draws in both themes for the states the user can actually reach: preparing,
    /// streaming, playing, finishing, finished and failed, in dock and in pop-up mode.
    #[test]
    fn strip_draws_in_both_themes() {
        let ctx = egui::Context::default();
        let saved_mode = crate::settings::get("gamelive_control_mode");
        for control in ["dock", "popup"] {
            crate::settings::set(
                "gamelive_control_mode",
                serde_json::Value::String(control.to_string()),
            );
            for theme_mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
                crate::theme::install(&ctx, theme_mode);
                for phase in [
                    Race3dPhase::Loading,
                    Race3dPhase::Streaming,
                    Race3dPhase::Playing,
                    Race3dPhase::Finished,
                    Race3dPhase::Failed("trace ack timeout".to_string()),
                ] {
                    let mut plugin = RaceDockPlugin::new();
                    let mut session = session_in_playing();
                    session.phase = phase;
                    if session.phase == Race3dPhase::Loading {
                        session.progress = crate::race3d::Race3dProgress {
                            stage: "environment".to_string(),
                            pct: 40.0,
                            detail: Some("track".to_string()),
                        };
                    }
                    if session.phase == Race3dPhase::Streaming {
                        // A streamed field that is still waiting has no reported camera mode
                        // yet, which is exactly the state the selectors must stay quiet in.
                        session.status = None;
                    }
                    let input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(900.0, 700.0),
                        )),
                        ..Default::default()
                    };
                    let _ = crate::ui_util::test_frame(&ctx, input, |ui| {
                        // The headless context has no multi-viewport backend: pop-up mode arms a
                        // surface directly, while dock mode stays closed until Unity reveals an OS
                        // window. Paint the surface body directly as well so both dock and pop-up
                        // layouts are exercised in both themes for every phase.
                        plugin.update(ui.ctx(), &mut session, None);
                        let shared = Arc::new(Mutex::new(RaceDockShared {
                            snapshot: Some(RaceSnapshot::capture(&session)),
                            ..RaceDockShared::default()
                        }));
                        paint_surface(ui, &shared, control == "dock");
                    });
                    if control == "popup" && session.phase.is_active() {
                        assert!(plugin.is_open, "popup strip armed for an active session");
                    } else {
                        assert!(
                            !plugin.is_open,
                            "{control} strip stays closed for an ended session or hidden Unity window"
                        );
                    }
                    plugin.reset();
                }
            }
        }
        crate::settings::set(
            "gamelive_control_mode",
            saved_mode.unwrap_or(serde_json::Value::Null),
        );
    }

    /// The camera and speed selectors never send anything until Unity reports a mode, which is
    /// what kept `race_camera` flooding the socket during loading.
    #[test]
    fn selectors_stay_quiet_until_unity_reports_a_mode() {
        let mut session = session_in_playing();
        session.phase = Race3dPhase::Streaming;
        session.status = None;
        let snap = RaceSnapshot::capture(&session);
        assert!(!snap.has_state());
        assert!(!snap.can_retune(), "a stateless session must not retune");
        assert!(
            snap.can_transport(),
            "the transport still works once streamed"
        );

        let loading = {
            let mut s = session_in_playing();
            s.phase = Race3dPhase::Loading;
            RaceSnapshot::capture(&s)
        };
        assert!(!loading.can_retune());
        assert!(!loading.can_transport());
    }

    /// A finished session keeps every control: the winner shot, the Result Board and a replay
    /// all live after the field crosses the line. Only `closed` ends that.
    #[test]
    fn a_finished_session_keeps_its_controls() {
        let mut session = session_in_playing();
        session.phase = Race3dPhase::Finished;
        let snap = RaceSnapshot::capture(&session);
        assert!(snap.can_retune());
        assert!(snap.can_transport());
        assert_eq!(snap.phase_label(), "Finished");

        session.phase = Race3dPhase::Closed;
        let closed = RaceSnapshot::capture(&session);
        assert!(!closed.can_retune());
        assert!(!closed.can_transport());
    }

    /// The badge names the stage Unity is showing, so a streamed session reads Entry, Intro or
    /// Gate instead of a single "loading the field", and a finished one reads Celebration before
    /// the board opens.
    #[test]
    fn the_badge_names_the_stage_unity_shows() {
        let intro = |active: bool, prepared: bool| Race3dIntroDetail {
            level: "camera".to_string(),
            requested: "camera".to_string(),
            active,
            prepared,
            clip: None,
            duration_ms: 14_000.0,
            elapsed_ms: 2_000.0,
            reason: None,
        };
        let board = |active: bool, moment: &str| Race3dStagingDetail {
            level: "entry".to_string(),
            requested: "entry".to_string(),
            rows: 9,
            remaining_ms: 4_000.0,
            active,
            moment: moment.to_string(),
            reason: None,
        };

        let mut session = session_in_playing();
        session.phase = Race3dPhase::Streaming;
        session.status = Some(Race3dStatus {
            phase: "loading".to_string(),
            staging_detail: Some(board(true, "entry")),
            intro_detail: Some(intro(false, false)),
            ..Race3dStatus::default()
        });
        assert_eq!(RaceSnapshot::capture(&session).stage(), RaceStage::Entry);

        // A posed shot behind the board does not take the badge from the board.
        session.status.as_mut().unwrap().intro_detail = Some(intro(true, true));
        assert_eq!(RaceSnapshot::capture(&session).stage(), RaceStage::Entry);

        // A running flyover owns the screen.
        session.status.as_mut().unwrap().staging_detail = Some(board(false, "inactive"));
        session.status.as_mut().unwrap().intro_detail = Some(intro(true, false));
        assert_eq!(RaceSnapshot::capture(&session).stage(), RaceStage::Intro);

        // Past the flyover the gate beat is all that is left.
        session.status.as_mut().unwrap().intro_detail = Some(intro(false, false));
        assert_eq!(RaceSnapshot::capture(&session).stage(), RaceStage::Gate);

        // Racing, then the celebration window, then the board.
        session.phase = Race3dPhase::Playing;
        session.status.as_mut().unwrap().celebrating = false;
        assert_eq!(RaceSnapshot::capture(&session).stage(), RaceStage::Racing);
        session.status.as_mut().unwrap().celebrating = true;
        assert_eq!(RaceSnapshot::capture(&session).stage(), RaceStage::Celebration);
        session.phase = Race3dPhase::Finished;
        session.status.as_mut().unwrap().celebrating = false;
        session.status.as_mut().unwrap().finished = true;
        session.status.as_mut().unwrap().result_visible = true;
        assert_eq!(RaceSnapshot::capture(&session).stage(), RaceStage::Finished);
    }

    /// The intro choice persists, so the flyover preference survives an app restart.
    #[test]
    fn the_intro_choice_persists() {
        let saved = crate::settings::get("gamelive_race_intro");
        assert!(crate::race3d::set_intro("off"));
        assert_eq!(crate::race3d::configured_intro_key(), "off");
        assert!(!crate::race3d::set_intro("bogus"), "an unknown level is refused");
        assert_eq!(crate::race3d::configured_intro_key(), "off");
        assert!(crate::race3d::set_intro("camera"));
        assert_eq!(crate::race3d::configured_intro(), "camera");
        crate::settings::set(
            "gamelive_race_intro",
            saved.unwrap_or(serde_json::Value::Null),
        );
    }

    /// An idle session closes the strip instead of drawing an empty one.
    #[test]
    fn an_idle_session_disarms_the_strip() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx, crate::theme::Mode::Dark);
        let mut plugin = RaceDockPlugin::new();
        let mut session = session_in_playing();
        session.phase = Race3dPhase::Idle;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(900.0, 700.0),
            )),
            ..Default::default()
        };
        let _ = crate::ui_util::test_frame(&ctx, input, |ui| {
            plugin.update(ui.ctx(), &mut session, None);
        });
        assert!(!plugin.is_open);
    }

    /// Leaving Career → Race sim while a race runs asks before stopping it, and the race keeps
    /// running until the prompt is answered (`main.rs::race_leave_modal`).
    #[test]
    fn leaving_the_page_asks_before_stopping_the_race() {
        let mut a = crate::App::for_tests();
        a.tab = crate::Tab::Career;
        a.career_tab = crate::CareerTab::Race;
        a.race_was_on_page = true;
        let ctx = egui::Context::default();
        crate::theme::install(&ctx, crate::theme::Mode::Dark);
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(1200.0, 800.0),
            )),
            ..Default::default()
        };

        // Still on the page: no prompt.
        let _ = crate::ui_util::test_frame(&ctx, input(), |ui| a.frame(ui));
        assert!(!a.race_leave_prompt, "staying on the page must not prompt");

        // Leaving while a race runs: prompt, and the race is untouched until answered.
        let mut session = session_in_playing();
        session.phase = Race3dPhase::Playing;
        a.race3d = session;
        a.tab = crate::Tab::Home;
        let _ = crate::ui_util::test_frame(&ctx, input(), |ui| a.frame(ui));
        assert!(a.race_leave_prompt, "leaving a running race must prompt");
        assert_eq!(
            a.race3d.phase,
            Race3dPhase::Playing,
            "the race keeps running while the prompt is up"
        );

        // Answering "keep racing" clears the prompt and leaves the race alone.
        a.race_leave_prompt = false;
        let _ = crate::ui_util::test_frame(&ctx, input(), |ui| a.frame(ui));
        assert_eq!(a.race3d.phase, Race3dPhase::Playing);
        assert!(!a.race_leave_prompt);
    }

    /// Every control the strip offers round-trips through Unity and comes back in
    /// `evt:race_state`, on the real player.
    ///
    /// `cargo test --release race_dock::tests::e2e -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "spawns the real UmaYuLive player"]
    fn e2e_controls_round_trip_through_race_state() {
        let data_path = crate::settings::get("gameaudio_jp_path")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        if data_path.trim().is_empty() || !std::path::Path::new(data_path.trim()).is_dir() {
            eprintln!("race_dock e2e: no game data path configured; skipping");
            return;
        }
        let umas: Vec<crate::sim::field::FieldUma> = (0..2)
            .map(|slot| {
                let outfit = 100101 + slot * 100;
                crate::sim::field::FieldUma {
                    build: crate::sim::run::UmaBuild {
                        outfit: Some(outfit),
                        stars: 3,
                        unique_level: 1,
                        desc: crate::sim::params::HorseDesc {
                            speed: 1200.0,
                            stamina: 1200.0,
                            power: 800.0,
                            guts: 400.0,
                            wisdom: 400.0,
                            strategy: 2,
                            distance_apt: 1,
                            surface_apt: 1,
                            strategy_apt: 1,
                            mood: 2,
                        },
                        skills: Vec::new(),
                        forced: std::collections::HashMap::new(),
                    },
                    chara_id: (outfit / 100) as i32,
                    dress_id: outfit as i32,
                    head_id: 0,
                    name: format!("Dock Uma {}", slot + 1),
                }
            })
            .collect();
        let setup = crate::race3d::Race3dSetup {
            course_id: 10506,
            track_id: 10005,
            distance: 2500,
            surface: 1,
            conditions: [1, 1, 4, 2],
            uma_count: 2,
            player_count: 2,
            staging: "gate".to_string(),
            intro: "off".to_string(),
            audio_enabled: true,
            ..crate::race3d::Race3dSetup::default()
        };
        let mut session = Race3dSession::default();
        if let Err(err) = session.start(setup, &umas, "Jp", &data_path, None) {
            eprintln!("race_dock e2e: could not start a session ({err}); skipping");
            return;
        }
        session.start_mode = RaceStartMode::AfterStaging;

        // A 2-uma field at 15 Hz for 2500 m is ~2000 ticks; the real run is not needed here,
        // only enough samples for Unity to accept a trace and start.
        let ticks = 2400usize;
        let step = 0.066_666_7f32;
        let traces: Vec<crate::sim::field::FieldUmaTrace> = (0..2)
            .map(|slot| {
                let base = 15.0 + slot as f32 * 0.4;
                crate::sim::field::FieldUmaTrace {
                    slot,
                    gate_lane: slot as i32,
                    start_delay: 0.1,
                    pos: (0..ticks)
                        .map(|t| (t as f32 * step * base).min(2500.0))
                        .collect(),
                    speed: vec![base; ticks],
                    lane: vec![0.625 * (slot + 1) as f32; ticks],
                    hp: vec![1000.0; ticks],
                    recorded_ticks: ticks,
                    skills: Vec::new(),
                    finish_time: 2500.0 / f64::from(base),
                }
            })
            .collect();
        session.attach_result(crate::sim::field::FieldRaceResult {
            finish_times: traces.iter().map(|t| t.finish_time).collect(),
            umas: traces,
            order: vec![0, 1],
            warnings: Vec::new(),
        });

        let wait = |session: &mut Race3dSession, want: &dyn Fn(&Race3dSession) -> bool| {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(60) {
                session.poll();
                if want(session) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            false
        };

        let ready = wait(&mut session, &|s| {
            matches!(
                s.phase,
                Race3dPhase::Streaming | Race3dPhase::Playing | Race3dPhase::Finished
            )
        });
        assert!(ready, "the field never streamed: {:?}", session.phase);
        assert!(
            wait(&mut session, &|s| s.traces_loaded()),
            "not every trace was accepted: {:?}",
            session.warnings
        );
        assert!(
            wait(&mut session, &|s| s.phase == Race3dPhase::Playing),
            "the race never started: {:?}",
            session.phase
        );

        // pause → resume
        assert!(session.pause(), "pause was not sent");
        assert!(
            wait(&mut session, &|s| {
                s.status
                    .as_ref()
                    .is_some_and(|st| st.phase.eq_ignore_ascii_case("paused"))
            }),
            "Unity never reported Paused: {:?}",
            session.status.as_ref().map(|s| s.phase.clone())
        );
        assert!(session.resume(), "resume was not sent");
        assert!(
            wait(&mut session, &|s| {
                s.status
                    .as_ref()
                    .is_some_and(|st| st.phase.eq_ignore_ascii_case("playing"))
            }),
            "Unity never reported Playing again"
        );

        // speed 2.0 → echo
        assert!(session.set_speed(2.0), "speed was not sent");
        assert!(
            wait(&mut session, &|s| {
                s.status
                    .as_ref()
                    .is_some_and(|st| (st.rate - 2.0).abs() < 1e-6)
            }),
            "Unity never echoed rate 2.0"
        );

        // seek → echo a position near the target
        assert!(session.seek(30_000.0), "seek was not sent");
        assert!(
            wait(&mut session, &|s| {
                s.status
                    .as_ref()
                    .is_some_and(|st| (st.pos_ms - 30_000.0).abs() < 1500.0)
            }),
            "Unity never reported the seeked position: {:?}",
            session.status.as_ref().map(|s| s.pos_ms)
        );

        // camera mode → echo
        assert!(session.set_camera("wide"), "camera was not sent");
        assert!(
            wait(&mut session, &|s| {
                s.status.as_ref().is_some_and(|st| st.camera_mode == "wide")
            }),
            "Unity never echoed camera mode wide"
        );

        // audio → echo the volume, then disable without a rejection
        assert!(
            session.set_audio(Some(true), Some(0.55)),
            "audio was not sent"
        );
        assert!(
            wait(&mut session, &|s| {
                s.status
                    .as_ref()
                    .is_some_and(|st| (st.audio_volume - 0.55).abs() < 1e-6)
            }),
            "Unity never echoed volume 0.55: {:?}",
            session.status.as_ref().map(|s| s.audio_volume)
        );
        assert!(session.set_audio(Some(false), None), "mute was not sent");
        assert!(
            wait(&mut session, &|s| {
                s.status.as_ref().is_some_and(|st| st.audio_muted)
            }),
            "Unity never reported the race music as silent"
        );
        assert!(
            !session
                .warnings
                .iter()
                .any(|w| w.contains("command rejected")),
            "a control was rejected: {:?}",
            session.warnings
        );

        // close → the session ends and the strip disarms
        assert!(session.close(), "close was not sent");
        assert!(
            wait(&mut session, &|s| s.phase == Race3dPhase::Closed),
            "the session never closed after close"
        );
        session.shutdown();
        println!(
            "race_dock e2e: every control round-tripped; warnings {:?}",
            session.warnings
        );
    }
}
