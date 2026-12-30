//! Pure geometric layout solver: a classified topology plus the user's preferences in, exact
//! per-window physical rects out.
//!
//! Nothing here touches Win32, egui or the filesystem, so every rule is testable on synthetic
//! topologies (768p laptop, 150 % HiDPI, 21:9, 32:9, portrait, mixed-DPI dual, negative-coordinate
//! secondary, triple). The runtime orchestrator applies the resulting [`LayoutPlan`] verbatim.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use crate::gamelive::LiveControlMode;
use crate::gamelive::unity_bridge::{UnityResolutionPreset, UnityWindowMode};
use crate::window_layout::topology::{
    AspectClass, DisplayTopology, LogicalRect, MonitorInfo, PixelRect, SizeTier, TopologyClass,
};
use crate::window_layout::{LayoutStrategy, WindowLayoutConfig};

/// Free space kept between the work-area edge and the outermost window, at 100 % DPI.
pub const OUTER_MARGIN_PX: i32 = 24;
/// Gap kept between two adjacent windows, at 100 % DPI.
pub const WINDOW_GAP_PX: i32 = 12;
/// The 16:9 stage aspect every windowed 3D window is fitted to.
pub const STAGE_ASPECT_16_9: f32 = 16.0 / 9.0;
/// Smallest usable 3D client size; below this the stage would be unreadable.
pub const MIN_STAGE_CLIENT: (i32, i32) = (320, 180);
/// Largest 3D client size the solver will ever request (8K).
pub const MAX_STAGE_CLIENT: (i32, i32) = (7680, 4320);
/// Estimated window frame `[left, top, right, bottom]` around a Unity windowed stage, at 100 %
/// DPI: 8 px borders and a ~31 px title bar. It only has to be close — the manager replaces it
/// with the measured `win32::window_chrome_insets` before resizing a live window.
pub const STAGE_FRAME_ESTIMATE_PX: [i32; 4] = [8, 31, 8, 8];
/// Smallest comfortable UmaYu window, in logical points.
pub const MAIN_APP_MIN_LOGICAL: (f32, f32) = (880.0, 600.0);
/// Preferred UmaYu window size at 100 % DPI; larger displays get a wider window, never a huge one.
pub const MAIN_APP_MAX_LOGICAL: (f32, f32) = (1600.0, 1000.0);
/// Default Live control pop-up size in logical points.
pub const LIVE_POPUP_DEFAULT_LOGICAL: (f32, f32) = (460.0, 680.0);
/// Default Live toolbar size in logical points.
pub const LIVE_TOOLBAR_DEFAULT_LOGICAL: (f32, f32) = (600.0, 88.0);
/// Default Live DevTools size in logical points.
pub const DEVTOOLS_DEFAULT_LOGICAL: (f32, f32) = (520.0, 640.0);
/// Default Race control pop-up size in logical points.
pub const RACE_POPUP_DEFAULT_LOGICAL: (f32, f32) = (520.0, 236.0);

/// Below this logical height the controls column cannot hold the pop-up and DevTools stacked, so
/// DevTools takes its own rail on the opposite side instead.
const CONTROLS_COLUMN_MIN_STACK_LOGICAL: f32 = 560.0;
/// Share of the width the UmaYu column keeps on an ultrawide display.
const ULTRAWIDE_APP_SHARE: f32 = 0.36;
/// Share of the width the UmaYu column keeps on a super-ultrawide display.
const SUPER_ULTRAWIDE_APP_SHARE: f32 = 0.24;
/// Share of the width the UmaYu column keeps on a large wide display (4K, 1440p).
const LARGE_APP_SHARE: f32 = 0.40;
/// Share of the height the 3D stage keeps at the top of a portrait display.
const PORTRAIT_STAGE_SHARE: f32 = 0.42;

/// Every window the layout engine can place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WindowRole {
    /// The `UmaYu` main window.
    MainApp,
    /// The `UmaYu Live 3D` stage window (`UmaYuLive.exe`).
    Live3d,
    /// The `UmaYu Race 3D` stage window (the same executable).
    Race3d,
    /// The floating Live control pop-up.
    LivePopup,
    /// The floating Live toolbar.
    LiveToolbar,
    /// The floating Live DevTools window.
    LiveDevTools,
    /// The floating Race control pop-up.
    RacePopup,
}

/// How a 3D stage window is configured to display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StageWindowSpec {
    /// Windowed, borderless or exclusive full screen.
    pub window_mode: UnityWindowMode,
    /// A user-pinned render resolution; `None` means `Auto` (fit the free slot at 16:9).
    pub fixed_resolution: Option<(u32, u32)>,
}

impl StageWindowSpec {
    /// Builds a spec from the app's own settings, so the solver and the launch path agree.
    pub fn from_preset(window_mode: UnityWindowMode, preset: UnityResolutionPreset) -> Self {
        Self {
            window_mode,
            fixed_resolution: preset.dimensions(),
        }
    }
}

/// Everything the solver needs to produce one plan.
#[derive(Debug)]
pub struct LayoutRequest<'a> {
    /// The classified desktop.
    pub topology: &'a DisplayTopology,
    /// The persisted layout preferences.
    pub config: &'a WindowLayoutConfig,
    /// The OS device name of the display currently hosting `UmaYu`, when known.
    pub app_monitor_device: Option<&'a str>,
    /// Whether the Live controls live inside the stage (dock) or float beside it (pop-up).
    pub control_mode: LiveControlMode,
    /// The Live 3D stage, when a Live session is active or preloading.
    pub live: Option<StageWindowSpec>,
    /// The Race 3D stage, when a race session is active.
    pub race: Option<StageWindowSpec>,
    /// Whether the DevTools window should be taken into account.
    pub devtools_open: bool,
}

/// One window's resolved destination.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowPlacement {
    /// Index into [`DisplayTopology::monitors`] of the display that hosts the window.
    pub monitor_index: usize,
    /// The hosting display's effective DPI scale.
    pub dpi_scale: f32,
    /// Exact physical screen rect for `SetWindowPos`.
    pub outer_px: PixelRect,
    /// Exact physical *client* rect, for 16:9 stages and their `--window-size` launch hint.
    pub client_px: Option<PixelRect>,
    /// The same rect in logical points, for `egui`'s `ViewportBuilder`/`ViewportCommand`.
    pub logical_rect: LogicalRect,
    /// Set for an exclusive full-screen stage: the OS owns its geometry, never move it.
    pub skip_os_move: bool,
}

/// The full arrangement produced for one moment in time.
#[derive(Clone, Debug, PartialEq)]
pub struct LayoutPlan {
    /// One placement per window that should be on screen.
    pub placements: BTreeMap<WindowRole, WindowPlacement>,
    /// The display hosting `UmaYu`.
    pub app_monitor_index: usize,
    /// The display hosting the Live 3D stage, when a Live session exists.
    pub live_monitor_index: Option<usize>,
    /// The display hosting the Race 3D stage, when a race session exists.
    pub race_monitor_index: Option<usize>,
    /// Diagnostic label of the rule that produced this plan (e.g. `single_ultrawide_split`).
    pub summary_tag: &'static str,
}

impl LayoutPlan {
    /// The placement planned for one role, when that window is part of the layout.
    pub fn placement(&self, role: WindowRole) -> Option<&WindowPlacement> {
        self.placements.get(&role)
    }
}

/// Which display each window group belongs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorAssignment {
    /// Display hosting `UmaYu` and the floating controls.
    pub app: usize,
    /// Display hosting the Live 3D stage, when a Live session exists.
    pub live: Option<usize>,
    /// Display hosting the Race 3D stage, when a race session exists.
    pub race: Option<usize>,
    /// Diagnostic label of the assignment rule.
    pub tag: &'static str,
}

/// A display's fitness as a 3D stage: landscape first, then closeness to 16:9, then sheer area.
fn stage_fitness(monitor: &MonitorInfo) -> f32 {
    let landscape = if monitor.aspect_class.is_wide() {
        3.0
    } else {
        0.0
    };
    let closeness = (1.0 - (monitor.aspect_ratio - STAGE_ASPECT_16_9).abs() / 2.0).max(0.0);
    let area = (monitor.monitor_rect.area() as f32 / 1.0e7).min(1.0) * 0.5;
    landscape + closeness + area
}

/// The best-scoring display outside `exclude`. A tie prefers a secondary display, so the stage
/// moves off the primary and `UmaYu` keeps it.
fn best_stage_monitor(topology: &DisplayTopology, exclude: &[usize]) -> Option<usize> {
    topology
        .monitors
        .iter()
        .filter(|monitor| !exclude.contains(&monitor.index))
        .max_by(|a, b| {
            stage_fitness(*a)
                .partial_cmp(&stage_fitness(*b))
                .unwrap_or(Ordering::Equal)
                .then_with(|| b.is_primary.cmp(&a.is_primary))
                .then_with(|| b.index.cmp(&a.index))
        })
        .map(|monitor| monitor.index)
}

/// The worst-scoring display outside `exclude`, i.e. the one least suited to a 3D stage.
fn worst_stage_monitor(topology: &DisplayTopology, exclude: &[usize]) -> Option<usize> {
    topology
        .monitors
        .iter()
        .filter(|monitor| !exclude.contains(&monitor.index))
        .min_by(|a, b| {
            stage_fitness(*a)
                .partial_cmp(&stage_fitness(*b))
                .unwrap_or(Ordering::Equal)
                .then_with(|| a.index.cmp(&b.index))
        })
        .map(|monitor| monitor.index)
}

/// Chooses the display for each window group.
///
/// A pinned, still-connected display wins for the stage; otherwise the best landscape display
/// takes it and `UmaYu` moves to the display that is least useful as a stage (a portrait panel,
/// or the smaller of two landscape ones). A third display hosts Race 3D when both sessions run.
pub fn assign_monitors(req: &LayoutRequest) -> MonitorAssignment {
    let topology = req.topology;
    let count = topology.monitors.len();
    let primary = topology.primary().index;
    let pinned_stage = req
        .config
        .preferred_stage_monitor
        .device()
        .and_then(|device| topology.monitor_by_device(device))
        .map(|monitor| monitor.index);
    let pinned_app = req
        .app_monitor_device
        .and_then(|device| topology.monitor_by_device(device))
        .map(|monitor| monitor.index);

    let stage = match pinned_stage {
        Some(index) => index,
        None if count <= 1 => primary,
        None => best_stage_monitor(topology, &[]).unwrap_or(primary),
    };
    let app = match pinned_app {
        Some(index) => index,
        None if count <= 1 || stage != primary => primary,
        None => worst_stage_monitor(topology, &[stage]).unwrap_or(primary),
    };
    let race_monitor = if req.race.is_none() {
        None
    } else if count >= 3 {
        Some(
            best_stage_monitor(topology, &[app, stage])
                .or_else(|| best_stage_monitor(topology, &[app]))
                .unwrap_or(stage),
        )
    } else {
        Some(stage)
    };

    MonitorAssignment {
        app,
        live: req.live.map(|_| stage),
        race: race_monitor,
        tag: match count {
            0 | 1 => "single",
            2 => "dual",
            _ => "triple_plus",
        },
    }
}

/// Converts a logical point count to physical pixels on a display at `dpi`.
fn scaled(value: f32, dpi: f32) -> i32 {
    (value * dpi).round().max(1.0) as i32
}

/// Converts a logical point count to physical pixels, allowing zero.
fn scaled_allow_zero(value: f32, dpi: f32) -> i32 {
    (value * dpi).round().max(0.0) as i32
}

/// Converts a logical size to physical pixels.
fn scaled_size(size: (f32, f32), dpi: f32) -> (i32, i32) {
    (scaled(size.0, dpi), scaled(size.1, dpi))
}

/// The estimated frame `[left, top, right, bottom]` of a windowed Unity stage at `dpi`.
fn stage_frame(dpi: f32) -> [i32; 4] {
    STAGE_FRAME_ESTIMATE_PX.map(|edge| scaled_allow_zero(edge as f32, dpi))
}

/// Splits `zone` into a left band `left_w` wide and everything right of the gap.
fn split_horizontal(zone: PixelRect, left_w: i32, gap: i32) -> (PixelRect, PixelRect) {
    let left_w = left_w.clamp(0, zone.width());
    let left = PixelRect::new(zone.left, zone.top, zone.left + left_w, zone.bottom);
    let right = PixelRect::new(
        (zone.left + left_w + gap).min(zone.right),
        zone.top,
        zone.right,
        zone.bottom,
    );
    (left, right)
}

/// Splits `zone` into everything left of the gap and a right band `right_w` wide.
fn split_off_right(zone: PixelRect, right_w: i32, gap: i32) -> (PixelRect, PixelRect) {
    let right_w = right_w.clamp(0, zone.width());
    let right = PixelRect::new(zone.right - right_w, zone.top, zone.right, zone.bottom);
    let rest = PixelRect::new(
        zone.left,
        zone.top,
        (right.left - gap).max(zone.left),
        zone.bottom,
    );
    (rest, right)
}

/// Splits `zone` into everything right of the gap and a left band `left_w` wide.
fn split_off_left(zone: PixelRect, left_w: i32, gap: i32) -> (PixelRect, PixelRect) {
    let left_w = left_w.clamp(0, zone.width());
    let left = PixelRect::new(zone.left, zone.top, zone.left + left_w, zone.bottom);
    let rest = PixelRect::new(
        (left.right + gap).min(zone.right),
        zone.top,
        zone.right,
        zone.bottom,
    );
    (left, rest)
}

/// Splits `zone` into a top band `top_h` tall and everything below the gap.
fn split_vertical(zone: PixelRect, top_h: i32, gap: i32) -> (PixelRect, PixelRect) {
    let top_h = top_h.clamp(0, zone.height());
    let top = PixelRect::new(zone.left, zone.top, zone.right, zone.top + top_h);
    let bottom = PixelRect::new(
        zone.left,
        (zone.top + top_h + gap).min(zone.bottom),
        zone.right,
        zone.bottom,
    );
    (top, bottom)
}

/// Stacks bands inside `zone` top to bottom: each keeps its requested height and the last absorbs
/// the remainder, so a column always fills its zone exactly.
fn stack_vertical(zone: PixelRect, desired: &[i32], gap: i32) -> Vec<PixelRect> {
    let count = desired.len();
    let mut out = Vec::with_capacity(count);
    let mut cursor = zone.top;
    for (index, want) in desired.iter().enumerate() {
        let remaining_bands = (count - index - 1) as i32;
        let limit = (zone.bottom - cursor - remaining_bands * gap).max(0);
        let height = if index + 1 == count {
            limit
        } else {
            (*want).clamp(0, limit)
        };
        out.push(PixelRect::new(
            zone.left,
            cursor,
            zone.right,
            cursor + height,
        ));
        cursor += height + gap;
    }
    out
}

/// Stacks bands inside `zone` left to right: each keeps its requested width and the last absorbs
/// the remainder.
fn stack_horizontal(zone: PixelRect, desired: &[i32], gap: i32) -> Vec<PixelRect> {
    let count = desired.len();
    let mut out = Vec::with_capacity(count);
    let mut cursor = zone.left;
    for (index, want) in desired.iter().enumerate() {
        let remaining_bands = (count - index - 1) as i32;
        let limit = (zone.right - cursor - remaining_bands * gap).max(0);
        let width = if index + 1 == count {
            limit
        } else {
            (*want).clamp(0, limit)
        };
        out.push(PixelRect::new(
            cursor,
            zone.top,
            cursor + width,
            zone.bottom,
        ));
        cursor += width + gap;
    }
    out
}

/// The largest even client rect (16:9 by default, or a pinned preset clamped proportionally) that
/// fits `slot` after subtracting the estimated frame.
fn fit_stage_client(slot: PixelRect, fixed: Option<(u32, u32)>, dpi: f32) -> (i32, i32) {
    let content = slot.inset_by(stage_frame(dpi));
    let available_width = content.width();
    let available_height = content.height();
    if available_width < 2 || available_height < 2 {
        return MIN_STAGE_CLIENT;
    }
    let (width, height) = match fixed {
        Some((width, height)) if width > 0 && height > 0 => {
            let scale = (available_width as f32 / width as f32)
                .min(available_height as f32 / height as f32)
                .min(1.0);
            (
                (width as f32 * scale) as i32,
                (height as f32 * scale) as i32,
            )
        }
        _ => {
            let height = available_height.min((available_width as f32 / STAGE_ASPECT_16_9) as i32);
            (((height as f32) * STAGE_ASPECT_16_9) as i32, height)
        }
    };
    let mut width = width.clamp(2, available_width.max(2));
    let mut height = height.clamp(2, available_height.max(2));
    if width < MIN_STAGE_CLIENT.0 && available_width >= MIN_STAGE_CLIENT.0 {
        width = MIN_STAGE_CLIENT.0;
    }
    if height < MIN_STAGE_CLIENT.1 && available_height >= MIN_STAGE_CLIENT.1 {
        height = MIN_STAGE_CLIENT.1;
    }
    width = width.min(MAX_STAGE_CLIENT.0) & !1;
    height = height.min(MAX_STAGE_CLIENT.1) & !1;
    (width.max(2), height.max(2))
}

/// Resolves one 3D stage window inside `slot` on `monitor`.
///
/// Borderless covers the whole display, exclusive full screen is left entirely to the OS, and a
/// windowed stage is the largest (or pinned) 16:9 client rect centred in the slot.
fn stage_placement(
    spec: &StageWindowSpec,
    monitor: &MonitorInfo,
    slot: PixelRect,
) -> WindowPlacement {
    let dpi = monitor.dpi_scale;
    if spec.window_mode == UnityWindowMode::Fullscreen {
        return WindowPlacement {
            monitor_index: monitor.index,
            dpi_scale: dpi,
            outer_px: monitor.monitor_rect,
            client_px: None,
            logical_rect: monitor.monitor_rect.to_logical(dpi),
            skip_os_move: true,
        };
    }
    if spec.window_mode == UnityWindowMode::Borderless {
        return WindowPlacement {
            monitor_index: monitor.index,
            dpi_scale: dpi,
            outer_px: monitor.monitor_rect,
            client_px: Some(monitor.monitor_rect),
            logical_rect: monitor.monitor_rect.to_logical(dpi),
            skip_os_move: false,
        };
    }
    let (width, height) = fit_stage_client(slot, spec.fixed_resolution, dpi);
    let frame = stage_frame(dpi);
    let content = slot.inset_by(frame);
    let left = content.left + (content.width() - width).max(0) / 2;
    let top = content.top + (content.height() - height).max(0) / 2;
    let client = PixelRect::new(left, top, left + width, top + height);
    let outer = client.expand_by(frame);
    WindowPlacement {
        monitor_index: monitor.index,
        dpi_scale: dpi,
        outer_px: outer,
        client_px: Some(client),
        logical_rect: outer.to_logical(dpi),
        skip_os_move: false,
    }
}

/// A comfortable `UmaYu` window centred inside `zone`.
fn main_app_placement(monitor: &MonitorInfo, zone: PixelRect) -> WindowPlacement {
    let dpi = monitor.dpi_scale;
    let (max_width, max_height) = scaled_size(MAIN_APP_MAX_LOGICAL, dpi);
    let (min_width, min_height) = scaled_size(MAIN_APP_MIN_LOGICAL, dpi);
    let width = zone
        .width()
        .min(max_width)
        .max(min_width.min(zone.width()))
        .clamp(0, zone.width());
    let height = zone
        .height()
        .min(max_height)
        .max(min_height.min(zone.height()))
        .clamp(0, zone.height());
    let left = zone.left + (zone.width() - width) / 2;
    let top = zone.top + (zone.height() - height) / 2;
    let rect = PixelRect::new(left, top, left + width, top + height);
    WindowPlacement {
        monitor_index: monitor.index,
        dpi_scale: dpi,
        outer_px: rect,
        client_px: None,
        logical_rect: rect.to_logical(dpi),
        skip_os_move: false,
    }
}

/// The default logical size of a floating control surface; `None` for non-control roles.
fn control_size(role: WindowRole) -> Option<(f32, f32)> {
    match role {
        WindowRole::LivePopup => Some(LIVE_POPUP_DEFAULT_LOGICAL),
        WindowRole::LiveToolbar => Some(LIVE_TOOLBAR_DEFAULT_LOGICAL),
        WindowRole::LiveDevTools => Some(DEVTOOLS_DEFAULT_LOGICAL),
        WindowRole::RacePopup => Some(RACE_POPUP_DEFAULT_LOGICAL),
        _ => None,
    }
}

/// Places a floating control surface at `rect` (clamped into `zone`).
fn control_placement(
    role: WindowRole,
    monitor: &MonitorInfo,
    zone: PixelRect,
    rect: PixelRect,
) -> Option<WindowPlacement> {
    control_size(role)?;
    let rect = zone.clamp_rect(rect);
    if rect.is_empty() {
        return None;
    }
    Some(WindowPlacement {
        monitor_index: monitor.index,
        dpi_scale: monitor.dpi_scale,
        outer_px: rect,
        client_px: None,
        logical_rect: rect.to_logical(monitor.dpi_scale),
        skip_os_move: false,
    })
}

/// A control surface of its default size, anchored at the zone's top-left corner.
fn control_at_origin(
    role: WindowRole,
    monitor: &MonitorInfo,
    zone: PixelRect,
) -> Option<WindowPlacement> {
    let (width, height) = scaled_size(control_size(role)?, monitor.dpi_scale);
    let rect = PixelRect::new(zone.left, zone.top, zone.left + width, zone.top + height);
    control_placement(role, monitor, zone, rect)
}

/// Places the 3D stage(s) inside `zone`, plus the toolbar centred under a single stage.
///
/// Two stages in one zone (Live and Race sharing a display) are tiled side by side; a single stage
/// reserves a toolbar band underneath so the controls never cover the render.
fn place_stages(
    monitor: &MonitorInfo,
    zone: PixelRect,
    stages: &[(WindowRole, &StageWindowSpec)],
    with_toolbar: bool,
    gap: i32,
    placements: &mut BTreeMap<WindowRole, WindowPlacement>,
) {
    match stages {
        [] => {}
        [(role, spec)] => {
            let toolbar_height = if with_toolbar {
                scaled(LIVE_TOOLBAR_DEFAULT_LOGICAL.1, monitor.dpi_scale)
            } else {
                0
            };
            let reserve = if toolbar_height > 0 {
                (toolbar_height + gap).min(zone.height() / 2)
            } else {
                0
            };
            let stage_zone = PixelRect::new(
                zone.left,
                zone.top,
                zone.right,
                (zone.bottom - reserve).max(zone.top),
            );
            let placement = stage_placement(spec, monitor, stage_zone);
            let outer = placement.outer_px;
            let movable = !placement.skip_os_move;
            placements.insert(*role, placement);
            if toolbar_height > 0 && movable {
                let (default_width, _) =
                    scaled_size(LIVE_TOOLBAR_DEFAULT_LOGICAL, monitor.dpi_scale);
                let width = outer.width().min(default_width);
                let left = outer.left + (outer.width() - width) / 2;
                let rect = PixelRect::new(
                    left,
                    outer.bottom + gap,
                    left + width,
                    outer.bottom + gap + toolbar_height,
                );
                if let Some(placement) =
                    control_placement(WindowRole::LiveToolbar, monitor, zone, rect)
                {
                    placements.insert(WindowRole::LiveToolbar, placement);
                }
            }
        }
        _ => {
            let band =
                (zone.width() - gap * (stages.len() as i32 - 1)).max(0) / stages.len() as i32;
            let bands = stack_horizontal(zone, &vec![band; stages.len()], gap);
            for ((role, spec), slot) in stages.iter().zip(bands) {
                placements.insert(*role, stage_placement(spec, monitor, slot));
            }
        }
    }
}

/// Stacks control surfaces down `column`: pop-up first, then the race pop-up, DevTools last.
fn place_controls_column(
    monitor: &MonitorInfo,
    column: PixelRect,
    roles: &[WindowRole],
    gap: i32,
    placements: &mut BTreeMap<WindowRole, WindowPlacement>,
) {
    if roles.is_empty() || column.is_empty() {
        return;
    }
    let desired: Vec<i32> = roles
        .iter()
        .filter_map(|role| control_size(*role))
        .map(|size| scaled(size.1, monitor.dpi_scale))
        .collect();
    if desired.len() != roles.len() {
        return;
    }
    let bands = stack_vertical(column, &desired, gap);
    for (role, band) in roles.iter().zip(bands) {
        let (width, height) = scaled_size(
            control_size(*role).unwrap_or((320.0, 200.0)),
            monitor.dpi_scale,
        );
        let rect = PixelRect::new(band.left, band.top, band.left + width, band.top + height);
        if let Some(placement) = control_placement(*role, monitor, column, rect) {
            placements.insert(*role, placement);
        }
    }
}

/// Lays out a single-display desktop.
fn layout_single(
    req: &LayoutRequest,
    monitor: &MonitorInfo,
    placements: &mut BTreeMap<WindowRole, WindowPlacement>,
) -> &'static str {
    let dpi = monitor.dpi_scale;
    let margin = scaled(OUTER_MARGIN_PX as f32, dpi);
    let gap = scaled(WINDOW_GAP_PX as f32, dpi);
    let work = monitor.work_rect.inset(margin);
    let popup_mode = req.control_mode == LiveControlMode::Popup;
    let has_live = req.live.is_some();
    let has_race = req.race.is_some();

    if !has_live && !has_race {
        placements.insert(WindowRole::MainApp, main_app_placement(monitor, work));
        return "single_app_only";
    }

    let mut stages: Vec<(WindowRole, &StageWindowSpec)> = Vec::new();
    if let Some(spec) = req.live.as_ref() {
        stages.push((WindowRole::Live3d, spec));
    }
    if let Some(spec) = req.race.as_ref() {
        stages.push((WindowRole::Race3d, spec));
    }

    let (popup_width, popup_height) = scaled_size(LIVE_POPUP_DEFAULT_LOGICAL, dpi);
    let (_, devtools_height) = scaled_size(DEVTOOLS_DEFAULT_LOGICAL, dpi);
    let (devtools_width, _) = scaled_size(DEVTOOLS_DEFAULT_LOGICAL, dpi);
    let wants_popup = popup_mode && has_live;
    let wants_race_popup = popup_mode && has_race;
    let wants_toolbar = popup_mode && has_live;
    let wants_devtools = req.devtools_open && has_live;
    let strategy = req.config.strategy;

    // A dock-mode stage on a narrow display is deliberately prominent: UmaYu sits behind it, so
    // the stage only gives up room to a column it would otherwise cover.
    let needs_column = wants_popup || wants_race_popup || wants_devtools;

    match monitor.aspect_class {
        AspectClass::SuperUltrawide => {
            let app_width = (work.width() as f32 * SUPER_ULTRAWIDE_APP_SHARE) as i32;
            let mut control_roles = Vec::new();
            if wants_popup {
                control_roles.push(WindowRole::LivePopup);
            }
            if wants_race_popup {
                control_roles.push(WindowRole::RacePopup);
            }
            if wants_devtools {
                control_roles.push(WindowRole::LiveDevTools);
            }
            let column_width = if control_roles.is_empty() {
                0
            } else {
                popup_width
            };
            let (app_zone, rest) = split_horizontal(work, app_width, gap);
            let (stage_zone, column) = split_off_right(rest, column_width, gap);
            placements.insert(WindowRole::MainApp, main_app_placement(monitor, app_zone));
            place_stages(monitor, stage_zone, &stages, wants_toolbar, gap, placements);
            place_controls_column(monitor, column, &control_roles, gap, placements);
            "single_super_ultrawide_3col"
        }
        AspectClass::Ultrawide => {
            let mut control_roles = Vec::new();
            if wants_popup {
                control_roles.push(WindowRole::LivePopup);
            }
            if wants_race_popup {
                control_roles.push(WindowRole::RacePopup);
            }
            if wants_devtools && work.height() >= scaled(CONTROLS_COLUMN_MIN_STACK_LOGICAL, dpi) {
                control_roles.push(WindowRole::LiveDevTools);
            }
            let column_width = if control_roles.is_empty() {
                0
            } else {
                popup_width
            };
            let app_width = (work.width() as f32 * ULTRAWIDE_APP_SHARE) as i32;
            let (app_zone, rest) = split_horizontal(work, app_width, gap);
            let (stage_zone, column) = split_off_right(rest, column_width, gap);
            placements.insert(WindowRole::MainApp, main_app_placement(monitor, app_zone));
            place_stages(monitor, stage_zone, &stages, wants_toolbar, gap, placements);
            place_controls_column(monitor, column, &control_roles, gap, placements);
            if wants_devtools && !control_roles.contains(&WindowRole::LiveDevTools) {
                if let Some(placement) =
                    control_at_origin(WindowRole::LiveDevTools, monitor, app_zone.inset(gap))
                {
                    placements.insert(WindowRole::LiveDevTools, placement);
                }
            }
            "single_ultrawide_split"
        }
        AspectClass::Portrait => {
            let stage_band = (work.height() as f32 * PORTRAIT_STAGE_SHARE) as i32;
            let (top, below) = split_vertical(work, stage_band, gap);
            place_stages(monitor, top, &stages, wants_toolbar, gap, placements);
            let mut control_roles = Vec::new();
            if wants_popup {
                control_roles.push(WindowRole::LivePopup);
            }
            if wants_race_popup {
                control_roles.push(WindowRole::RacePopup);
            }
            if wants_devtools {
                control_roles.push(WindowRole::LiveDevTools);
            }
            let app_share = if control_roles.is_empty() { 1.0 } else { 0.56 };
            let (app_zone, column) =
                split_horizontal(below, (below.width() as f32 * app_share) as i32, gap);
            placements.insert(WindowRole::MainApp, main_app_placement(monitor, app_zone));
            place_controls_column(monitor, column, &control_roles, gap, placements);
            "single_portrait_stack"
        }
        AspectClass::Standard | AspectClass::Compact => {
            let split_with_app = monitor.size_tier == SizeTier::Large
                || (strategy == LayoutStrategy::SideBySide && !needs_column);

            if split_with_app {
                let app_width = (work.width() as f32 * LARGE_APP_SHARE) as i32;
                let (app_zone, stage_zone_raw) = split_horizontal(work, app_width, gap);
                let mut control_roles = Vec::new();
                if wants_popup {
                    control_roles.push(WindowRole::LivePopup);
                }
                if wants_race_popup {
                    control_roles.push(WindowRole::RacePopup);
                }
                if wants_devtools {
                    control_roles.push(WindowRole::LiveDevTools);
                }
                let (stage_zone, column) = split_off_right(
                    stage_zone_raw,
                    if control_roles.is_empty() {
                        0
                    } else {
                        popup_width
                    },
                    gap,
                );
                placements.insert(WindowRole::MainApp, main_app_placement(monitor, app_zone));
                place_stages(monitor, stage_zone, &stages, wants_toolbar, gap, placements);
                place_controls_column(monitor, column, &control_roles, gap, placements);
                return "single_large_split";
            }

            if strategy == LayoutStrategy::CinemaFocus && !needs_column {
                place_stages(monitor, work, &stages, wants_toolbar, gap, placements);
                placements.insert(WindowRole::MainApp, main_app_placement(monitor, work));
                return "single_cinema_stage";
            }

            if !needs_column {
                place_stages(monitor, work, &stages, wants_toolbar, gap, placements);
                placements.insert(WindowRole::MainApp, main_app_placement(monitor, work));
                return "single_small_centered_stage";
            }

            // Narrow display with floating controls: stage left, controls right, toolbar under.
            let mut control_roles = Vec::new();
            if wants_popup {
                control_roles.push(WindowRole::LivePopup);
            }
            if wants_race_popup {
                control_roles.push(WindowRole::RacePopup);
            }
            let column_can_stack = work.height()
                >= popup_height
                    + scaled(CONTROLS_COLUMN_MIN_STACK_LOGICAL, dpi).min(devtools_height);
            let mut zone = work;
            if wants_devtools && !column_can_stack {
                let (rail, rest) = split_off_left(zone, devtools_width.min(zone.width() / 3), gap);
                if let Some(placement) =
                    control_at_origin(WindowRole::LiveDevTools, monitor, rail.inset(gap / 2))
                {
                    placements.insert(WindowRole::LiveDevTools, placement);
                }
                zone = rest;
            } else if wants_devtools {
                control_roles.push(WindowRole::LiveDevTools);
            }
            let (stage_zone, column) =
                split_off_right(zone, popup_width.min(zone.width() / 2), gap);
            place_stages(monitor, stage_zone, &stages, wants_toolbar, gap, placements);
            place_controls_column(monitor, column, &control_roles, gap, placements);
            placements.insert(WindowRole::MainApp, main_app_placement(monitor, work));
            "single_standard_popup_split"
        }
    }
}

/// Lays out a multi-display desktop: the 3D stage owns its display, UmaYu and the floating
/// controls share the other one.
fn layout_multi(
    req: &LayoutRequest,
    assignment: &MonitorAssignment,
    placements: &mut BTreeMap<WindowRole, WindowPlacement>,
) -> &'static str {
    let topology = req.topology;
    let app_monitor = &topology.monitors[assignment.app];
    let gap = scaled(WINDOW_GAP_PX as f32, app_monitor.dpi_scale);
    let stage_index = assignment.live.or(assignment.race);

    if let Some(index) = stage_index {
        let monitor = &topology.monitors[index];
        let stage_gap = scaled(WINDOW_GAP_PX as f32, monitor.dpi_scale);
        let slot = monitor
            .work_rect
            .inset(scaled(OUTER_MARGIN_PX as f32, monitor.dpi_scale));
        let live_here = req.live.as_ref().filter(|_| assignment.live == Some(index));
        let race_here = req.race.as_ref().filter(|_| assignment.race == Some(index));
        match (live_here, race_here) {
            (Some(live), Some(race)) => {
                let band = (slot.width() - stage_gap) / 2;
                let bands = stack_horizontal(slot, &[band, band], stage_gap);
                placements.insert(WindowRole::Live3d, stage_placement(live, monitor, bands[0]));
                placements.insert(WindowRole::Race3d, stage_placement(race, monitor, bands[1]));
            }
            (Some(live), None) => {
                placements.insert(WindowRole::Live3d, stage_placement(live, monitor, slot));
            }
            (None, Some(race)) => {
                placements.insert(WindowRole::Race3d, stage_placement(race, monitor, slot));
            }
            (None, None) => {}
        }
    }

    if let (Some(index), Some(race)) = (assignment.race, req.race.as_ref())
        && Some(index) != stage_index
    {
        let monitor = &topology.monitors[index];
        let slot = monitor
            .work_rect
            .inset(scaled(OUTER_MARGIN_PX as f32, monitor.dpi_scale));
        placements.insert(WindowRole::Race3d, stage_placement(race, monitor, slot));
    }

    let popup_mode = req.control_mode == LiveControlMode::Popup;
    let mut control_roles = Vec::new();
    if popup_mode && req.live.is_some() {
        control_roles.push(WindowRole::LivePopup);
    }
    if popup_mode && req.race.is_some() {
        control_roles.push(WindowRole::RacePopup);
    }
    if req.devtools_open && req.live.is_some() {
        control_roles.push(WindowRole::LiveDevTools);
    }

    let app_zone_full = app_monitor
        .work_rect
        .inset(scaled(OUTER_MARGIN_PX as f32, app_monitor.dpi_scale));
    if control_roles.is_empty() {
        placements.insert(
            WindowRole::MainApp,
            main_app_placement(app_monitor, app_zone_full),
        );
        return if topology.topology_class == TopologyClass::TriplePlusMonitor {
            "multi_triple_dedicated_stage"
        } else {
            "multi_dedicated_stage"
        };
    }

    // Hug the edge that faces the stage display so the mouse travels the shortest distance.
    let stage_is_right = stage_index
        .map(|index| {
            topology.monitors[index].monitor_rect.center().0 > app_monitor.monitor_rect.center().0
        })
        .unwrap_or(false);
    let (popup_width, _) = scaled_size(LIVE_POPUP_DEFAULT_LOGICAL, app_monitor.dpi_scale);
    let column_width = popup_width.min(app_zone_full.width() / 2);
    let (app_zone, column) = if stage_is_right {
        split_off_right(app_zone_full, column_width, gap)
    } else {
        let (rail, rest) = split_off_left(app_zone_full, column_width, gap);
        (rest, rail)
    };
    placements.insert(
        WindowRole::MainApp,
        main_app_placement(app_monitor, app_zone),
    );
    place_controls_column(app_monitor, column, &control_roles, gap, placements);
    match topology.topology_class {
        TopologyClass::TriplePlusMonitor => "multi_triple_popup_column",
        _ => "multi_dual_popup_column",
    }
}

/// Produces the arrangement for the current moment.
///
/// The strategy only ever *biases* the choice: `MultiMonitorDedicated` forces the pinned display
/// to be used as the stage, `SideBySide` prefers a split on one display, `CinemaFocus` prefers a
/// stage fill. Whatever the strategy, every placement is clamped inside its display's work area.
pub fn solve(req: &LayoutRequest) -> LayoutPlan {
    let assignment = assign_monitors(req);
    let mut placements: BTreeMap<WindowRole, WindowPlacement> = BTreeMap::new();
    let tag = if req.topology.topology_class == TopologyClass::SingleMonitor {
        let monitor = &req.topology.monitors[assignment.app];
        layout_single(req, monitor, &mut placements)
    } else {
        layout_multi(req, &assignment, &mut placements)
    };

    LayoutPlan {
        placements,
        app_monitor_index: assignment.app,
        live_monitor_index: assignment.live,
        race_monitor_index: assignment.race,
        summary_tag: tag,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::RawMonitor;

    /// A monitor whose work area loses 40 px to a taskbar, like a real Windows desktop.
    fn raw(device: &str, rect: [i32; 4], dpi: f32, primary: bool) -> RawMonitor {
        RawMonitor {
            device_name: device.to_string(),
            monitor_rect: rect,
            work_rect: [rect[0], rect[1], rect[2], rect[3] - 40],
            dpi_scale: dpi,
            is_primary: primary,
        }
    }

    fn topology(monitors: Vec<RawMonitor>) -> DisplayTopology {
        DisplayTopology::from_raw(monitors)
    }

    fn single(rect: [i32; 4], dpi: f32) -> DisplayTopology {
        topology(vec![raw("\\\\.\\DISPLAY1", rect, dpi, true)])
    }

    fn config() -> WindowLayoutConfig {
        WindowLayoutConfig::default()
    }

    fn windowed() -> StageWindowSpec {
        StageWindowSpec::from_preset(UnityWindowMode::Windowed, UnityResolutionPreset::Auto)
    }

    fn live_only<'a>(
        topology: &'a DisplayTopology,
        config: &'a WindowLayoutConfig,
        mode: LiveControlMode,
    ) -> LayoutRequest<'a> {
        LayoutRequest {
            topology,
            config,
            app_monitor_device: None,
            control_mode: mode,
            live: Some(windowed()),
            race: None,
            devtools_open: false,
        }
    }

    /// Every window that is actually moved lands completely inside its display's usable area.
    fn assert_inside(plan: &LayoutPlan, topology: &DisplayTopology) {
        for (role, placement) in &plan.placements {
            if placement.skip_os_move {
                continue;
            }
            let monitor = &topology.monitors[placement.monitor_index];
            let outer = placement.outer_px;
            assert!(!outer.is_empty(), "{role:?} is empty");
            let bounds = if outer.width() >= monitor.monitor_rect.width()
                && outer.height() >= monitor.monitor_rect.height()
            {
                monitor.monitor_rect
            } else {
                monitor.work_rect
            };
            assert!(
                outer.left >= bounds.left
                    && outer.top >= bounds.top
                    && outer.right <= bounds.right
                    && outer.bottom <= bounds.bottom,
                "{role:?} {outer:?} escapes {bounds:?} in {}",
                plan.summary_tag
            );
        }
    }

    /// A windowed 3D stage keeps a strict 16:9 client rect with even edges.
    fn assert_stage_is_16x9(plan: &LayoutPlan) {
        for role in [WindowRole::Live3d, WindowRole::Race3d] {
            let Some(placement) = plan.placement(role) else {
                continue;
            };
            if placement.skip_os_move {
                continue;
            }
            let Some(client) = placement.client_px else {
                continue;
            };
            assert_eq!(client.width() % 2, 0, "{role:?} width is odd");
            assert_eq!(client.height() % 2, 0, "{role:?} height is odd");
            let ratio = client.aspect_ratio();
            assert!(
                (ratio - STAGE_ASPECT_16_9).abs() < 0.02,
                "{role:?} client {client:?} is {ratio}, not 16:9"
            );
            assert!(client.width() >= MIN_STAGE_CLIENT.0);
            assert!(client.height() >= MIN_STAGE_CLIENT.1);
        }
    }

    #[test]
    fn single_768p_dock_keeps_a_large_stage_and_fits_the_work_area() {
        let topology = single([0, 0, 1366, 768], 1.0);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Dock);
        let plan = solve(&req);
        assert_eq!(plan.summary_tag, "single_small_centered_stage");
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
        let stage = plan.placement(WindowRole::Live3d).unwrap();
        let client = stage.client_px.unwrap();
        // ~80 % of the work area, as promised for a small display in dock mode.
        assert!(client.area() > (1366 * 728) as i64 * 55 / 100);
        assert!(!plan.placements.contains_key(&WindowRole::LivePopup));
    }

    #[test]
    fn single_1080p_popup_mode_has_zero_stage_control_overlap() {
        let topology = single([0, 0, 1920, 1080], 1.0);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Popup);
        let plan = solve(&req);
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
        let stage = plan
            .placement(WindowRole::Live3d)
            .map(|placement| placement.outer_px)
            .unwrap();
        let popup = plan
            .placement(WindowRole::LivePopup)
            .map(|placement| placement.outer_px)
            .unwrap();
        let toolbar = plan
            .placement(WindowRole::LiveToolbar)
            .map(|placement| placement.outer_px)
            .unwrap();
        assert!(!stage.intersects(popup), "stage covers the pop-up");
        assert!(!stage.intersects(toolbar), "stage covers the toolbar");
        assert!(!popup.intersects(toolbar), "pop-up covers the toolbar");
        assert!(
            toolbar.top >= stage.bottom - 1,
            "toolbar must sit under the stage"
        );
    }

    #[test]
    fn half_scaled_hidpi_1080p_still_fits_and_keeps_16x9() {
        let topology = single([0, 0, 1920, 1080], 1.5);
        let config = config();
        for mode in [LiveControlMode::Dock, LiveControlMode::Popup] {
            let req = live_only(&topology, &config, mode);
            let plan = solve(&req);
            assert_inside(&plan, &topology);
            assert_stage_is_16x9(&plan);
        }
    }

    #[test]
    fn single_1440p_large_display_splits_app_and_stage() {
        let topology = single([0, 0, 2560, 1440], 1.0);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Dock);
        let plan = solve(&req);
        assert_eq!(plan.summary_tag, "single_large_split");
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
        let app = plan.placement(WindowRole::MainApp).unwrap().outer_px;
        let stage = plan.placement(WindowRole::Live3d).unwrap().outer_px;
        assert!(!app.intersects(stage), "app and stage must not overlap");
    }

    #[test]
    fn four_k_at_150_percent_is_classified_large_and_stays_sane() {
        let topology = single([0, 0, 3840, 2160], 1.5);
        assert_eq!(topology.monitors[0].size_tier, SizeTier::Large);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Popup);
        let plan = solve(&req);
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
    }

    #[test]
    fn ultrawide_uses_two_zones() {
        let topology = single([0, 0, 3440, 1440], 1.0);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Popup);
        let plan = solve(&req);
        assert_eq!(plan.summary_tag, "single_ultrawide_split");
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
        let app = plan.placement(WindowRole::MainApp).unwrap().outer_px;
        let stage = plan.placement(WindowRole::Live3d).unwrap().outer_px;
        assert!(!app.intersects(stage));
    }

    #[test]
    fn super_ultrawide_uses_three_columns() {
        let topology = single([0, 0, 5120, 1440], 1.0);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Popup);
        let plan = solve(&req);
        assert_eq!(plan.summary_tag, "single_super_ultrawide_3col");
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
        let app = plan.placement(WindowRole::MainApp).unwrap().outer_px;
        let stage = plan.placement(WindowRole::Live3d).unwrap().outer_px;
        let popup = plan.placement(WindowRole::LivePopup).unwrap().outer_px;
        assert!(
            app.right <= stage.left,
            "app column must be left of the stage"
        );
        assert!(!stage.intersects(popup));
    }

    #[test]
    fn portrait_display_stacks_stage_above_the_app() {
        let topology = single([0, 0, 1080, 1920], 1.0);
        assert_eq!(topology.monitors[0].aspect_class, AspectClass::Portrait);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Popup);
        let plan = solve(&req);
        assert_eq!(plan.summary_tag, "single_portrait_stack");
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
        let stage = plan.placement(WindowRole::Live3d).unwrap().outer_px;
        let app = plan.placement(WindowRole::MainApp).unwrap().outer_px;
        assert!(app.top >= stage.bottom - 1, "app must sit below the stage");
    }

    #[test]
    fn app_only_is_centered_and_comfortable() {
        let topology = single([0, 0, 1920, 1080], 1.0);
        let config = config();
        let req = LayoutRequest {
            topology: &topology,
            config: &config,
            app_monitor_device: None,
            control_mode: LiveControlMode::Dock,
            live: None,
            race: None,
            devtools_open: false,
        };
        let plan = solve(&req);
        assert_eq!(plan.summary_tag, "single_app_only");
        assert_inside(&plan, &topology);
        let app = plan.placement(WindowRole::MainApp).unwrap().outer_px;
        assert_eq!(app.width(), MAIN_APP_MAX_LOGICAL.0 as i32);
        assert!(plan.placement(WindowRole::Live3d).is_none());
    }

    #[test]
    fn dual_landscape_dedicates_the_second_display_to_the_stage() {
        let topology = topology(vec![
            raw("\\\\.\\DISPLAY1", [0, 0, 1920, 1080], 1.0, true),
            raw("\\\\.\\DISPLAY2", [1920, 0, 4480, 1440], 1.0, false),
        ]);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Popup);
        let plan = solve(&req);
        assert_eq!(plan.app_monitor_index, 0);
        assert_eq!(plan.live_monitor_index, Some(1));
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
        let stage = plan.placement(WindowRole::Live3d).unwrap();
        assert_eq!(stage.monitor_index, 1);
        // Controls hug the edge facing the stage display: the right edge of display 1.
        let popup = plan.placement(WindowRole::LivePopup).unwrap().outer_px;
        assert!(popup.left > 1920 / 2);
    }

    #[test]
    fn mixed_dpi_dual_places_the_stage_by_physical_pixels() {
        let topology = topology(vec![
            raw("\\\\.\\DISPLAY1", [0, 0, 1920, 1080], 1.5, true),
            raw("\\\\.\\DISPLAY2", [1920, 0, 4480, 1440], 1.0, false),
        ]);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Dock);
        let plan = solve(&req);
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
        let stage = plan.placement(WindowRole::Live3d).unwrap();
        assert_eq!(stage.monitor_index, 1);
        assert_eq!(stage.dpi_scale, 1.0);
        let app = plan.placement(WindowRole::MainApp).unwrap();
        assert_eq!(app.monitor_index, 0);
        assert_eq!(app.dpi_scale, 1.5);
    }

    #[test]
    fn landscape_and_portrait_dual_puts_the_stage_on_the_landscape_panel() {
        let topology = topology(vec![
            raw("\\\\.\\DISPLAY1", [0, 0, 1080, 1920], 1.0, true),
            raw("\\\\.\\DISPLAY2", [-2560, 0, 0, 1440], 1.0, false),
        ]);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Popup);
        let plan = solve(&req);
        assert_eq!(plan.live_monitor_index, Some(1));
        assert_eq!(plan.app_monitor_index, 0);
        assert_inside(&plan, &topology);
    }

    #[test]
    fn negative_coordinate_secondary_monitor_is_handled() {
        let topology = topology(vec![
            raw("\\\\.\\DISPLAY1", [0, 0, 1920, 1080], 1.0, true),
            raw("\\\\.\\DISPLAY2", [-1920, 0, 0, 1080], 1.0, false),
        ]);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Popup);
        let plan = solve(&req);
        assert_inside(&plan, &topology);
        let stage = plan.placement(WindowRole::Live3d).unwrap();
        assert!(
            stage.outer_px.left < 0,
            "stage must sit on the left display"
        );
    }

    #[test]
    fn triple_monitor_gives_live_and_race_their_own_displays() {
        let topology = topology(vec![
            raw("\\\\.\\DISPLAY1", [0, 0, 1920, 1080], 1.0, true),
            raw("\\\\.\\DISPLAY2", [1920, 0, 4480, 1440], 1.0, false),
            raw("\\\\.\\DISPLAY3", [4480, 0, 7040, 1440], 1.0, false),
        ]);
        let config = config();
        let req = LayoutRequest {
            topology: &topology,
            config: &config,
            app_monitor_device: None,
            control_mode: LiveControlMode::Popup,
            live: Some(windowed()),
            race: Some(windowed()),
            devtools_open: false,
        };
        let plan = solve(&req);
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
        assert_eq!(plan.app_monitor_index, 0);
        assert_eq!(plan.live_monitor_index, Some(1));
        assert_eq!(plan.race_monitor_index, Some(2));
        assert_eq!(plan.placement(WindowRole::Race3d).unwrap().monitor_index, 2);
    }

    #[test]
    fn dual_with_both_sessions_tiles_the_stages_without_overlap() {
        let topology = topology(vec![
            raw("\\\\.\\DISPLAY1", [0, 0, 1920, 1080], 1.0, true),
            raw("\\\\.\\DISPLAY2", [1920, 0, 4480, 1440], 1.0, false),
        ]);
        let config = config();
        let req = LayoutRequest {
            topology: &topology,
            config: &config,
            app_monitor_device: None,
            control_mode: LiveControlMode::Dock,
            live: Some(windowed()),
            race: Some(windowed()),
            devtools_open: false,
        };
        let plan = solve(&req);
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
        let live = plan.placement(WindowRole::Live3d).unwrap().outer_px;
        let race = plan.placement(WindowRole::Race3d).unwrap().outer_px;
        assert!(
            !live.intersects(race),
            "the two stages must not cover each other"
        );
    }

    #[test]
    fn fixed_resolution_preset_is_honoured_and_clamped() {
        let topology = single([0, 0, 1920, 1080], 1.0);
        let config = config();
        let spec =
            StageWindowSpec::from_preset(UnityWindowMode::Windowed, UnityResolutionPreset::Uhd4k);
        assert_eq!(spec.fixed_resolution, Some((3840, 2160)));
        let req = LayoutRequest {
            topology: &topology,
            config: &config,
            app_monitor_device: None,
            control_mode: LiveControlMode::Dock,
            live: Some(spec),
            race: None,
            devtools_open: false,
        };
        let plan = solve(&req);
        assert_inside(&plan, &topology);
        let client = plan
            .placement(WindowRole::Live3d)
            .unwrap()
            .client_px
            .unwrap();
        let ratio = client.width() as f32 / client.height() as f32;
        assert!((ratio - STAGE_ASPECT_16_9).abs() < 0.01);
        assert!(
            client.width() < 3840,
            "4K must be clamped into a 1080p window"
        );
    }

    #[test]
    fn exclusive_fullscreen_is_never_moved() {
        let topology = single([0, 0, 1920, 1080], 1.0);
        let config = config();
        let req = LayoutRequest {
            topology: &topology,
            config: &config,
            app_monitor_device: None,
            control_mode: LiveControlMode::Dock,
            live: Some(StageWindowSpec::from_preset(
                UnityWindowMode::Fullscreen,
                UnityResolutionPreset::Auto,
            )),
            race: None,
            devtools_open: false,
        };
        let plan = solve(&req);
        let stage = plan.placement(WindowRole::Live3d).unwrap();
        assert!(stage.skip_os_move);
        assert!(stage.client_px.is_none());
        assert_eq!(stage.outer_px, topology.monitors[0].monitor_rect);
    }

    #[test]
    fn borderless_covers_the_monitor_rect() {
        let topology = single([0, 0, 1920, 1080], 1.0);
        let config = config();
        let req = LayoutRequest {
            topology: &topology,
            config: &config,
            app_monitor_device: None,
            control_mode: LiveControlMode::Dock,
            live: Some(StageWindowSpec::from_preset(
                UnityWindowMode::Borderless,
                UnityResolutionPreset::Auto,
            )),
            race: None,
            devtools_open: false,
        };
        let plan = solve(&req);
        let stage = plan.placement(WindowRole::Live3d).unwrap();
        assert!(!stage.skip_os_move);
        assert_eq!(stage.outer_px, topology.monitors[0].monitor_rect);
    }

    #[test]
    fn devtools_gets_a_place_in_both_control_modes() {
        let topology = single([0, 0, 1920, 1080], 1.0);
        let config = config();
        for mode in [LiveControlMode::Dock, LiveControlMode::Popup] {
            let req = LayoutRequest {
                topology: &topology,
                config: &config,
                app_monitor_device: None,
                control_mode: mode,
                live: Some(windowed()),
                race: None,
                devtools_open: true,
            };
            let plan = solve(&req);
            assert_inside(&plan, &topology);
            let devtools = plan
                .placement(WindowRole::LiveDevTools)
                .unwrap_or_else(|| panic!("DevTools missing in {mode:?}"));
            assert!(!devtools.outer_px.is_empty());
        }
    }

    #[test]
    fn pinned_stage_monitor_wins_over_automatic_fitness() {
        let topology = topology(vec![
            raw("\\\\.\\DISPLAY1", [0, 0, 2560, 1440], 1.0, true),
            raw("\\\\.\\DISPLAY2", [2560, 0, 4480, 1080], 1.0, false),
        ]);
        let mut config = config();
        config.preferred_stage_monitor =
            crate::window_layout::PreferredStageMonitor::Device("\\\\.\\DISPLAY2".to_string());
        let req = live_only(&topology, &config, LiveControlMode::Dock);
        let plan = solve(&req);
        assert_eq!(plan.live_monitor_index, Some(1));
        assert_inside(&plan, &topology);
    }

    #[test]
    fn disconnected_pinned_monitor_falls_back_to_auto() {
        let topology = single([0, 0, 1920, 1080], 1.0);
        let mut config = config();
        config.preferred_stage_monitor =
            crate::window_layout::PreferredStageMonitor::Device("\\\\.\\DISPLAY9".to_string());
        let req = live_only(&topology, &config, LiveControlMode::Dock);
        let plan = solve(&req);
        assert_eq!(plan.live_monitor_index, Some(0));
        assert_inside(&plan, &topology);
    }

    #[test]
    fn side_by_side_strategy_splits_a_medium_display() {
        let topology = single([0, 0, 1920, 1080], 1.0);
        let mut config = config();
        config.strategy = LayoutStrategy::SideBySide;
        let req = live_only(&topology, &config, LiveControlMode::Dock);
        let plan = solve(&req);
        assert_eq!(plan.summary_tag, "single_large_split");
        assert_inside(&plan, &topology);
        let app = plan.placement(WindowRole::MainApp).unwrap().outer_px;
        let stage = plan.placement(WindowRole::Live3d).unwrap().outer_px;
        assert!(!app.intersects(stage));
    }

    #[test]
    fn cinema_focus_strategy_maximises_the_stage() {
        let topology = single([0, 0, 1920, 1080], 1.0);
        let mut config = config();
        config.strategy = LayoutStrategy::CinemaFocus;
        let req = live_only(&topology, &config, LiveControlMode::Dock);
        let plan = solve(&req);
        assert_eq!(plan.summary_tag, "single_cinema_stage");
        assert_stage_is_16x9(&plan);
        assert_inside(&plan, &topology);
    }

    #[test]
    fn solver_is_deterministic() {
        let topology = single([0, 0, 1920, 1080], 1.0);
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Popup);
        assert_eq!(solve(&req), solve(&req));
    }

    #[test]
    fn synthetic_topology_still_produces_a_plan() {
        let topology = DisplayTopology::synthetic();
        let config = config();
        let req = live_only(&topology, &config, LiveControlMode::Popup);
        let plan = solve(&req);
        assert_inside(&plan, &topology);
        assert_stage_is_16x9(&plan);
    }

    #[test]
    fn assignment_tags_follow_the_monitor_count() {
        let single_topo = single([0, 0, 1920, 1080], 1.0);
        let dual_topo = topology(vec![
            raw("\\\\.\\DISPLAY1", [0, 0, 1920, 1080], 1.0, true),
            raw("\\\\.\\DISPLAY2", [1920, 0, 3840, 1080], 1.0, false),
        ]);
        let config = config();
        assert_eq!(
            assign_monitors(&live_only(&single_topo, &config, LiveControlMode::Dock)).tag,
            "single"
        );
        assert_eq!(
            assign_monitors(&live_only(&dual_topo, &config, LiveControlMode::Dock)).tag,
            "dual"
        );
    }
}
