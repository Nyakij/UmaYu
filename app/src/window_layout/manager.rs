//! Runtime window orchestration: the only place a [`LayoutPlan`] becomes real window geometry.
//!
//! The engine is event-driven by design. A plan is recomputed when the scene changes (a stage
//! appears or leaves, the control mode flips, DevTools opens, the resolution or window mode
//! changes), when the display topology changes, when the persisted layout preferences change,
//! or from the startup path. Between triggers nothing is sent to the OS, so a manual drag or
//! resize is never snapped back on a later frame.
//!
//! Floating control surfaces are not moved from here: they ask for their planned rect with
//! [`WindowLayoutManager::placement`] and reposition their own viewport once per new plan.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use eframe::egui::{Pos2, Vec2};

use crate::gamelive::LiveControlMode;
use crate::gamelive::unity_bridge::UnityWindowMode;
use crate::win32;
use crate::window_layout::{LayoutStrategy, PreferredStageMonitor, WindowLayoutConfig};
use crate::window_layout::solver::{
    LayoutPlan, LayoutRequest, MIN_STAGE_CLIENT, StageWindowSpec, WindowPlacement, WindowRole, solve,
};
use crate::window_layout::topology::{DisplayTopology, PixelRect};

/// How often the display topology is re-read while a 3D stage is on screen, so a monitor that
/// is plugged in, unplugged or re-scaled is noticed without polling on every frame.
pub const TOPOLOGY_RESCAN: Duration = Duration::from_millis(1500);

/// How long after its first placement a freshly revealed stage window gets one corrective
/// re-check. Covers Unity's own `VerifyWindowModeNextFrame` / `Screen.SetResolution` settle,
/// which can re-centre the window after the plan has already been applied.
pub const STAGE_SETTLE_DELAY: Duration = Duration::from_millis(250);

/// How often a stage window handle is looked up again while the window has not appeared yet.
const STAGE_SCAN_INTERVAL: Duration = Duration::from_millis(250);

/// Differences within this many pixels count as "the window is already there".
const RECT_TOLERANCE_PX: i32 = 2;

/// Title of the `UmaYu` main window, as [`win32::find_window`] matches it.
const MAIN_WINDOW_TITLE: &str = "UmaYu";

/// Title of the Unity player window, shared by `UmaYu Live 3D` and `UmaYu Race 3D`.
const STAGE_WINDOW_TITLE: &str = "UmaYu Live";

/// Everything about the current scene that the layout depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SceneState {
    /// The Live 3D stage, while its session exists (a preload counts: the plan must be ready
    /// before Unity reveals the window).
    pub live: Option<StageWindowSpec>,
    /// The Live 3D player process, while it exists.
    pub live_pid: Option<u32>,
    /// The Race 3D stage, while its session exists.
    pub race: Option<StageWindowSpec>,
    /// The Race 3D player process, while it exists.
    pub race_pid: Option<u32>,
    /// Whether the Live controls are docked into the stage or float beside it.
    pub control_mode: LiveControlMode,
    /// Whether the DevTools window is part of the arrangement.
    pub devtools_open: bool,
}

impl SceneState {
    /// Whether a 3D stage is part of the scene.
    fn has_stage(&self) -> bool {
        self.live.is_some() || self.race.is_some()
    }

    /// The stage configuration of `role`, when that stage is part of the scene.
    fn spec(&self, role: WindowRole) -> Option<StageWindowSpec> {
        match role {
            WindowRole::Live3d => self.live,
            WindowRole::Race3d => self.race,
            _ => None,
        }
    }

    /// The player process that owns `role`'s stage window.
    fn pid(&self, role: WindowRole) -> Option<u32> {
        match role {
            WindowRole::Live3d => self.live_pid,
            WindowRole::Race3d => self.race_pid,
            _ => None,
        }
    }
}

/// The single corrective re-placement a freshly revealed stage window is owed.
#[derive(Clone, Debug)]
struct Settle {
    /// The rect the plan wants the window on.
    placement: WindowPlacement,
    /// When the corrective check runs.
    at: Instant,
}

/// Owns the detected desktop, the layout preferences and every placement the app applies.
pub struct WindowLayoutManager {
    /// The classified desktop, refreshed on triggers and on the throttled cadence.
    topology: DisplayTopology,
    /// The persisted preferences; reloaded when they change on disk.
    config: WindowLayoutConfig,
    /// The plan currently in force, if any.
    plan: Option<LayoutPlan>,
    /// The scene the current plan was solved for.
    scene: Option<SceneState>,
    /// Stage windows whose placement waits for the window to actually reveal.
    awaiting_reveal: BTreeMap<WindowRole, WindowPlacement>,
    /// Corrective re-placements still owed to a stage window.
    settles: BTreeMap<WindowRole, Settle>,
    /// The rect last handed to a role, so an unchanged plan never issues another move.
    applied: BTreeMap<WindowRole, [i32; 4]>,
    /// Cached stage window handles and when each was last looked up.
    stage_hwnds: BTreeMap<WindowRole, (Option<win32::Hwnd>, Instant)>,
    /// When the display topology was last enumerated.
    last_scan: Instant,
    /// Whether the next frame must solve again (startup, or after the plan was dropped).
    dirty: bool,
    /// Whether the next solve must place every window again even if nothing else changed
    /// (a preference change, a manual ↻ on the detected displays, or "arrange now").
    full_pass_pending: bool,
    /// Whether the user asked for one immediate arrangement, which also runs while automatic
    /// arrangement is off (the Settings button and `Ctrl+Shift+L`).
    arrange_now: bool,
    /// Whether the current plan may move windows, i.e. automatic arrangement is on and no dev
    /// override owns the desktop.
    prescribed: bool,
}

impl Default for WindowLayoutManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowLayoutManager {
    /// Detects the desktop and loads the saved preferences.
    pub fn new() -> Self {
        Self {
            topology: DisplayTopology::detect(),
            config: WindowLayoutConfig::load(),
            plan: None,
            scene: None,
            awaiting_reveal: BTreeMap::new(),
            settles: BTreeMap::new(),
            applied: BTreeMap::new(),
            stage_hwnds: BTreeMap::new(),
            last_scan: Instant::now(),
            dirty: true,
            full_pass_pending: false,
            arrange_now: false,
            prescribed: true,
        }
    }

    /// Whether a dev override or the headless capture pipeline owns the desktop. `UMALORD_WINDOW`
    /// fixes the app's own start size and `UMALORD_SCREENSHOT` drives deterministic captures;
    /// neither may ever be re-arranged.
    fn overridden() -> bool {
        std::env::var_os("UMALORD_WINDOW").is_some()
            || std::env::var_os("UMALORD_SCREENSHOT").is_some()
    }

    /// The `UmaYu` window's startup geometry, outer position and inner size in logical points,
    /// derived from the detected desktop instead of a fixed size — so a 1366×768 laptop, a
    /// 1080p screen at 150 % DPI and an ultrawide all get a window that fits their work area.
    /// `None` when a dev override or a headless capture owns the window, or when automatic
    /// arrangement is off and the OS default should apply.
    pub fn initial_main_viewport() -> Option<(Vec2, Pos2)> {
        if Self::overridden() {
            return None;
        }
        let config = WindowLayoutConfig::load();
        if !config.auto_arrange {
            return None;
        }
        let topology = DisplayTopology::detect();
        let request = LayoutRequest {
            topology: &topology,
            config: &config,
            app_monitor_device: Some(topology.primary().device_name.as_str()),
            control_mode: LiveControlMode::Dock,
            live: None,
            race: None,
            devtools_open: false,
        };
        let rect = solve(&request)
            .placement(WindowRole::MainApp)?
            .logical_rect;
        Some((
            Vec2::new(rect.width, rect.height),
            Pos2::new(rect.x, rect.y),
        ))
    }

    /// The planned rect of one window, so a floating control surface can position itself.
    /// `None` while automatic arrangement is off, so a manual placement is never overridden.
    pub fn placement(&self, role: WindowRole) -> Option<WindowPlacement> {
        if !self.prescribed {
            return None;
        }
        self.plan.as_ref()?.placement(role).cloned()
    }

    /// The `--window-size` a stage window should launch at: the solver's exact 16:9 client
    /// size on its target display, so Unity spawns at the right dimensions and never has to
    /// resize (and re-centre) after the reveal.
    ///
    /// `None` when the user pinned a resolution preset or a non-windowed mode (both stay
    /// strictly untouched), and when automatic arrangement is off.
    pub fn suggested_stage_window_size(
        &self,
        role: WindowRole,
        spec: StageWindowSpec,
        control_mode: LiveControlMode,
    ) -> Option<(u32, u32)> {
        if !self.config.auto_arrange || Self::overridden() {
            return None;
        }
        if spec.window_mode != UnityWindowMode::Windowed || spec.fixed_resolution.is_some() {
            return None;
        }
        let (live, race) = match role {
            WindowRole::Live3d => (Some(spec), None),
            WindowRole::Race3d => (None, Some(spec)),
            _ => return None,
        };
        let request = LayoutRequest {
            topology: &self.topology,
            config: &self.config,
            app_monitor_device: None,
            control_mode,
            live,
            race,
            devtools_open: false,
        };
        let client = solve(&request).placement(role)?.client_px?;
        let width = client.width() as u32;
        let height = client.height() as u32;
        (width >= MIN_STAGE_CLIENT.0 as u32 && height >= MIN_STAGE_CLIENT.1 as u32)
            .then_some((width, height))
    }

    /// The classified desktop the engine arranges against. Cached, so the Settings UI reads it
    /// without enumerating displays on the UI thread.
    pub fn topology(&self) -> &DisplayTopology {
        &self.topology
    }

    /// The plan currently in force, if any. `None` while automatic arrangement is off, so the
    /// Settings UI can say which display hosts which window only when a plan exists.
    pub fn plan(&self) -> Option<&LayoutPlan> {
        self.plan.as_ref()
    }

    /// The persisted preferences currently in force.
    pub fn config(&self) -> &WindowLayoutConfig {
        &self.config
    }

    /// Re-reads the displays now and places every window again (the Settings ↻ button).
    pub fn refresh_topology(&mut self) {
        self.topology = DisplayTopology::detect();
        self.last_scan = Instant::now();
        self.full_pass_pending = true;
        self.dirty = true;
    }

    /// Asks for one immediate arrangement of every window. Unlike the automatic triggers this
    /// also runs while automatic arrangement is off and restores a maximized `UmaYu`, which is
    /// exactly what "arrange now" is for.
    pub fn request_arrange_now(&mut self) {
        self.arrange_now = true;
    }

    /// Persists the master switch; turning it back on re-arranges whatever is open.
    pub fn set_auto_arrange(&mut self, auto_arrange: bool) {
        if self.config.auto_arrange == auto_arrange {
            return;
        }
        self.config.auto_arrange = auto_arrange;
        self.config.save();
        self.full_pass_pending = true;
        self.dirty = true;
    }

    /// Persists the preferred strategy, which re-arranges the open windows.
    pub fn set_strategy(&mut self, strategy: LayoutStrategy) {
        if self.config.strategy == strategy {
            return;
        }
        self.config.strategy = strategy;
        self.config.save();
        self.full_pass_pending = true;
        self.dirty = true;
    }

    /// Persists the pinned 3D display, which re-arranges the open windows. A display that is not
    /// connected right now is still remembered: the solver falls back to `Auto` until it returns.
    pub fn set_preferred_stage_monitor(&mut self, monitor: PreferredStageMonitor) {
        if self.config.preferred_stage_monitor == monitor {
            return;
        }
        self.config.preferred_stage_monitor = monitor;
        self.config.save();
        self.full_pass_pending = true;
        self.dirty = true;
    }

    /// One frame's worth of orchestration: re-solve when a trigger fires, then place whatever
    /// is still waiting for its window to appear.
    pub fn sync(&mut self, scene: SceneState) {
        let now = Instant::now();
        // An explicit "arrange now" owns one frame even while automatic arrangement is off.
        let forced = std::mem::take(&mut self.arrange_now);
        if Self::overridden() || (!self.config.auto_arrange && !forced) {
            self.prescribed = false;
            self.drop_plan();
            self.scene = Some(scene);
            return;
        }
        self.prescribed = true;

        let scene_changed = self.scene != Some(scene);
        let config_changed = self.config != WindowLayoutConfig::load();
        let topology_due = now.duration_since(self.last_scan) >= TOPOLOGY_RESCAN
            && (scene_changed || scene.has_stage() || self.plan.is_none());
        let mut full_pass = forced || std::mem::take(&mut self.full_pass_pending);
        if topology_due || scene_changed {
            let fresh = DisplayTopology::detect();
            self.last_scan = now;
            if fresh.signature_hash != self.topology.signature_hash {
                self.topology = fresh;
                // A monitor came, went or changed: every window may be on a stale display, so
                // this pass places even a maximized app window.
                full_pass = true;
            }
        }
        if config_changed {
            self.config = WindowLayoutConfig::load();
            full_pass = true;
        }
        self.scene = Some(scene);

        if self.dirty || scene_changed || full_pass {
            self.solve_and_apply(&scene, full_pass);
        }
        self.drain_pending(&scene, now);
    }

    /// Forgets the current plan and everything still owed to it.
    fn drop_plan(&mut self) {
        self.plan = None;
        self.awaiting_reveal.clear();
        self.settles.clear();
        self.stage_hwnds.clear();
        self.dirty = true;
    }

    /// Solves the layout for the current scene and applies it.
    fn solve_and_apply(&mut self, scene: &SceneState, full_pass: bool) {
        let app_device = win32::find_window(Some(std::process::id()), MAIN_WINDOW_TITLE)
            .and_then(win32::window_monitor_device);
        let request = LayoutRequest {
            topology: &self.topology,
            config: &self.config,
            app_monitor_device: app_device.as_deref(),
            control_mode: scene.control_mode,
            live: scene.live,
            race: scene.race,
            devtools_open: scene.devtools_open,
        };
        let plan = solve(&request);
        self.settles.clear();
        self.awaiting_reveal.clear();
        // A full pass (the desktop or the preferences changed) places every window again, so the
        // record of what was applied before must not suppress any of it.
        if full_pass {
            self.applied.clear();
        }
        // The main window is only moved when the layout needs it to be: a 3D stage just joined
        // the scene (split, side-by-side or a dedicated display), the desktop itself changed, or
        // this is the first plan of the session. Closing a stage never drags the user's window
        // back to a "default" spot, and a manual drag between triggers is never undone.
        let first_plan = !self.applied.contains_key(&WindowRole::MainApp);
        let stage_present = scene.has_stage();
        if let Some(placement) = plan.placement(WindowRole::MainApp).cloned()
            && (stage_present || full_pass || first_plan)
        {
            self.place_main_app(&placement, full_pass);
        }
        for role in [WindowRole::Live3d, WindowRole::Race3d] {
            if let Some(placement) = plan.placement(role).cloned() {
                self.awaiting_reveal.insert(role, placement);
            }
        }
        self.plan = Some(plan);
        self.dirty = false;
    }

    /// Places the main window, respecting a maximized window the user chose.
    fn place_main_app(&mut self, placement: &WindowPlacement, full_pass: bool) {
        let Some(hwnd) = win32::find_window(Some(std::process::id()), MAIN_WINDOW_TITLE) else {
            return;
        };
        // A maximized window is the user's own choice; the stage simply sits on top of it. Only
        // a full pass (the desktop itself changed) restores it so the whole layout is visible.
        if win32::is_zoomed(hwnd) && !full_pass {
            return;
        }
        if !self.rect_changed(WindowRole::MainApp, placement.outer_px) {
            return;
        }
        if win32::window_rect(hwnd).is_some_and(|current| Self::near(current, placement.outer_px)) {
            self.applied
                .insert(WindowRole::MainApp, placement.outer_px.to_array());
            return;
        }
        if win32::set_window_outer_rect(hwnd, placement.outer_px.to_array(), false) {
            self.applied
                .insert(WindowRole::MainApp, placement.outer_px.to_array());
        }
    }

    /// Places every queued stage window the moment it is really on screen, then performs the
    /// single settle correction owed to it.
    fn drain_pending(&mut self, scene: &SceneState, now: Instant) {
        if self.awaiting_reveal.is_empty() && self.settles.is_empty() {
            return;
        }
        let roles: Vec<WindowRole> = self.awaiting_reveal.keys().copied().collect();
        for role in roles {
            let Some(placement) = self.awaiting_reveal.get(&role).cloned() else {
                continue;
            };
            let Some(spec) = scene.spec(role) else {
                // The session is gone: the next plan owns the arrangement.
                self.awaiting_reveal.remove(&role);
                continue;
            };
            if !placement.skip_os_move
                && let Some(hwnd) = self.stage_hwnd(role, scene.pid(role), now)
                && self.place_stage(role, hwnd, &placement, spec.window_mode)
            {
                self.settles.insert(
                    role,
                    Settle {
                        placement,
                        at: now + STAGE_SETTLE_DELAY,
                    },
                );
            }
            self.awaiting_reveal.remove(&role);
        }

        let due: Vec<WindowRole> = self
            .settles
            .iter()
            .filter(|(_, settle)| now >= settle.at)
            .map(|(role, _)| *role)
            .collect();
        for role in due {
            let Some(settle) = self.settles.remove(&role) else {
                continue;
            };
            let Some(spec) = scene.spec(role) else {
                continue;
            };
            if settle.placement.skip_os_move {
                continue;
            }
            let Some(hwnd) = self.stage_hwnd(role, scene.pid(role), now) else {
                continue;
            };
            if win32::window_rect(hwnd)
                .is_some_and(|current| Self::near(current, settle.placement.outer_px))
            {
                // Unity left the window exactly where the plan wanted it.
                continue;
            }
            self.place_stage(role, hwnd, &settle.placement, spec.window_mode);
        }
    }

    /// Moves one stage window onto its planned rect; `false` when the OS refused.
    fn place_stage(
        &mut self,
        role: WindowRole,
        hwnd: win32::Hwnd,
        placement: &WindowPlacement,
        mode: UnityWindowMode,
    ) -> bool {
        let target = placement.outer_px;
        if win32::window_rect(hwnd).is_some_and(|current| Self::near(current, target)) {
            self.applied.insert(role, target.to_array());
            return true;
        }
        let moved = match (mode, placement.client_px) {
            // A windowed stage is sized by its client area, so the 16:9 render sits
            // pixel-perfect inside the measured frame.
            (UnityWindowMode::Windowed, Some(client)) => {
                win32::set_window_client_rect(hwnd, client.to_array(), false)
            }
            _ => win32::set_window_outer_rect(hwnd, target.to_array(), false),
        };
        if moved {
            self.applied.insert(role, target.to_array());
        }
        moved
    }

    /// The revealed stage window of `role`, re-looked-up at most every
    /// [`STAGE_SCAN_INTERVAL`] while it has not appeared yet.
    fn stage_hwnd(
        &mut self,
        role: WindowRole,
        pid: Option<u32>,
        now: Instant,
    ) -> Option<win32::Hwnd> {
        let cached = self.stage_hwnds.get(&role).copied();
        if let Some((Some(hwnd), _)) = cached
            && win32::is_window(hwnd)
            && win32::is_window_revealed(hwnd)
        {
            return Some(hwnd);
        }
        if cached.is_some_and(|(_, at)| now.duration_since(at) < STAGE_SCAN_INTERVAL) {
            return None;
        }
        let pid = pid?;
        let found = win32::find_window(Some(pid), STAGE_WINDOW_TITLE);
        self.stage_hwnds.insert(role, (found, now));
        found.filter(|hwnd| win32::is_window(*hwnd) && win32::is_window_revealed(*hwnd))
    }

    /// Whether a role's planned rect is new, i.e. the plan changed since it was last applied.
    /// A window the user moved between triggers is never pulled back by this check.
    fn rect_changed(&self, role: WindowRole, rect: PixelRect) -> bool {
        self.applied
            .get(&role)
            .is_none_or(|last| !Self::near(*last, rect))
    }

    /// Whether a window rect already sits on a planned one, within [`RECT_TOLERANCE_PX`].
    fn near(current: [i32; 4], target: PixelRect) -> bool {
        let planned = target.to_array();
        current
            .iter()
            .zip(planned)
            .all(|(a, b)| (a - b).abs() <= RECT_TOLERANCE_PX)
    }
}
