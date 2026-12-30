//! Display topology: pure, allocation-light geometry plus monitor classification.
//!
//! Everything here is plain data derived from one Win32 enumeration pass, so the layout solver
//! (and its tests) never touch the OS again. `DisplayTopology::signature_hash` folds the whole
//! snapshot into one integer, which is how the runtime manager detects a monitor hot-plug,
//! resolution change or DPI change with a single comparison per frame.

use crate::win32::RawMonitor;

/// A rectangle in physical screen pixels, edges inclusive-of-origin and exclusive-of-far-edge.
///
/// Screen coordinates are signed on purpose: a monitor placed left of or above the primary one
/// has negative `left`/`top`, and every placement helper preserves that.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PixelRect {
    /// Left edge in physical screen px.
    pub left: i32,
    /// Top edge in physical screen px.
    pub top: i32,
    /// Right edge (exclusive) in physical screen px.
    pub right: i32,
    /// Bottom edge (exclusive) in physical screen px.
    pub bottom: i32,
}

impl PixelRect {
    /// Builds a rect from its edges.
    pub fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Builds a rect from Win32's `[left, top, right, bottom]` array form.
    pub fn from_array(edges: [i32; 4]) -> Self {
        Self::new(edges[0], edges[1], edges[2], edges[3])
    }

    /// The Win32 array form, ready for `SetWindowPos`.
    pub fn to_array(self) -> [i32; 4] {
        [self.left, self.top, self.right, self.bottom]
    }

    /// Pixel width, never negative.
    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    /// Pixel height, never negative.
    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    /// Area in square pixels.
    pub fn area(self) -> i64 {
        self.width() as i64 * self.height() as i64
    }

    /// Whether the rect has no pixels in either axis.
    pub fn is_empty(self) -> bool {
        self.width() <= 0 || self.height() <= 0
    }

    /// The centre point in physical screen px.
    pub fn center(self) -> (f32, f32) {
        (
            (self.left + self.right) as f32 / 2.0,
            (self.top + self.bottom) as f32 / 2.0,
        )
    }

    /// Shrinks the rect by `pad` px on every side; collapses instead of inverting when the pad is
    /// larger than the rect, so a caller can never produce a negative-size window.
    pub fn inset(self, pad: i32) -> Self {
        let pad = pad.max(0);
        let mid_x = (self.left + self.right) / 2;
        let mid_y = (self.top + self.bottom) / 2;
        Self {
            left: (self.left + pad).min(mid_x),
            top: (self.top + pad).min(mid_y),
            right: (self.right - pad).max(mid_x),
            bottom: (self.bottom - pad).max(mid_y),
        }
    }

    /// Shrinks the rect by a per-side inset `[left, top, right, bottom]`, collapsing rather than
    /// inverting when the insets exceed the rect.
    pub fn inset_by(self, insets: [i32; 4]) -> Self {
        let mid_x = (self.left + self.right) / 2;
        let mid_y = (self.top + self.bottom) / 2;
        Self {
            left: (self.left + insets[0].max(0)).min(mid_x),
            top: (self.top + insets[1].max(0)).min(mid_y),
            right: (self.right - insets[2].max(0)).max(mid_x),
            bottom: (self.bottom - insets[3].max(0)).max(mid_y),
        }
    }

    /// Expands the rect by a per-side frame `[left, top, right, bottom]`.
    pub fn expand_by(self, frame: [i32; 4]) -> Self {
        Self {
            left: self.left - frame[0].max(0),
            top: self.top - frame[1].max(0),
            right: self.right + frame[2].max(0),
            bottom: self.bottom + frame[3].max(0),
        }
    }

    /// Moves `inner` so it lies completely inside `self`, shrinking it first when it cannot fit.
    ///
    /// This is the single safety clamp every placement goes through, so no window can ever be
    /// dragged off-screen or under the taskbar by the layout engine.
    pub fn clamp_rect(self, inner: PixelRect) -> PixelRect {
        let width = inner.width().min(self.width()).max(0);
        let height = inner.height().min(self.height()).max(0);
        let left = inner
            .left
            .clamp(self.left, (self.right - width).max(self.left));
        let top = inner
            .top
            .clamp(self.top, (self.bottom - height).max(self.top));
        PixelRect {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    /// Whether the two rects share any pixel (touching edges do not count).
    #[cfg(test)]
    pub fn intersects(self, other: PixelRect) -> bool {
        self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }

    /// Width divided by height; 0.0 for a degenerate rect.
    pub fn aspect_ratio(self) -> f32 {
        let height = self.height();
        if height == 0 {
            return 0.0;
        }
        self.width() as f32 / height as f32
    }

    /// The rect expressed in logical points for a monitor at `dpi` (1.0 = 96 dpi).
    pub fn to_logical(self, dpi: f32) -> LogicalRect {
        let dpi = if dpi > 0.0 { dpi } else { 1.0 };
        LogicalRect {
            x: self.left as f32 / dpi,
            y: self.top as f32 / dpi,
            width: self.width() as f32 / dpi,
            height: self.height() as f32 / dpi,
        }
    }
}

/// A rectangle in logical points, the unit `egui`'s `ViewportBuilder`/`ViewportCommand` take.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LogicalRect {
    /// Left edge in logical points.
    pub x: f32,
    /// Top edge in logical points.
    pub y: f32,
    /// Width in logical points.
    pub width: f32,
    /// Height in logical points.
    pub height: f32,
}

/// The shape of a display, folded into the handful of classes the solver reasons about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AspectClass {
    /// Taller than wide (`aspect < 0.90`), e.g. a 9:16 portrait monitor.
    Portrait,
    /// `0.90 <= aspect < 1.52`, e.g. 4:3, 3:2 or a square display.
    Compact,
    /// `1.52 <= aspect < 2.05`, e.g. 16:10 and 16:9 — the stage-friendly majority.
    Standard,
    /// `2.05 <= aspect < 2.85`, e.g. 21:9.
    Ultrawide,
    /// `aspect >= 2.85`, e.g. 32:9.
    SuperUltrawide,
}

impl AspectClass {
    /// Upper bounds of every class below `SuperUltrawide`, in order.
    const BOUNDS: [(f32, AspectClass); 4] = [
        (0.90, AspectClass::Portrait),
        (1.52, AspectClass::Compact),
        (2.05, AspectClass::Standard),
        (2.85, AspectClass::Ultrawide),
    ];

    /// Classifies a width/height ratio.
    pub fn classify(aspect: f32) -> Self {
        for (bound, class) in Self::BOUNDS {
            if aspect < bound {
                return class;
            }
        }
        Self::SuperUltrawide
    }

    /// A display wide enough to host a 16:9 stage and controls side by side.
    pub fn is_wide(self) -> bool {
        matches!(
            self,
            Self::Standard | Self::Ultrawide | Self::SuperUltrawide
        )
    }
}

/// How much logical room a display offers, independent of its physical resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeTier {
    /// Narrower than 1360 or shorter than 740 logical points (1366×768, 1280×720 at 150 %).
    Small,
    /// At least `Small` but narrower than 2100 logical points (1080p, 1440p).
    Medium,
    /// 2100 logical points or wider (4K at 100 %, 5K, ultrawides).
    Large,
}

impl SizeTier {
    /// Narrowest logical width of the `Small` band's upper edge.
    const SMALL_MAX_WIDTH: f32 = 1360.0;
    /// Shortest logical height of the `Small` band's upper edge.
    const SMALL_MAX_HEIGHT: f32 = 740.0;
    /// Narrowest logical width of the `Large` band.
    const LARGE_MIN_WIDTH: f32 = 2100.0;

    /// Classifies a monitor's *logical* work area.
    pub fn classify(logical_width: f32, logical_height: f32) -> Self {
        if logical_width < Self::SMALL_MAX_WIDTH || logical_height < Self::SMALL_MAX_HEIGHT {
            Self::Small
        } else if logical_width < Self::LARGE_MIN_WIDTH {
            Self::Medium
        } else {
            Self::Large
        }
    }
}

/// How many displays the desktop currently has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TopologyClass {
    /// Exactly one display.
    SingleMonitor,
    /// Exactly two displays.
    DualMonitor,
    /// Three or more displays.
    TriplePlusMonitor,
}

impl TopologyClass {
    /// Classifies a monitor count (0 and 1 both mean a single display).
    pub fn classify(count: usize) -> Self {
        match count {
            0 | 1 => Self::SingleMonitor,
            2 => Self::DualMonitor,
            _ => Self::TriplePlusMonitor,
        }
    }

    /// Whether more than one display is available.
    pub fn is_multi(self) -> bool {
        self != Self::SingleMonitor
    }
}

/// The aspect ratios a desktop display realistically ships with, used only for the human-readable
/// summary (`3440×1440` reduces to the odd `43:18`, but the panel is sold as 21:9).
const COMMON_ASPECTS: [(&str, f32); 8] = [
    ("9:16", 9.0 / 16.0),
    ("10:16", 10.0 / 16.0),
    ("4:3", 4.0 / 3.0),
    ("3:2", 1.5),
    ("16:10", 1.6),
    ("16:9", 16.0 / 9.0),
    ("21:9", 21.0 / 9.0),
    ("32:9", 32.0 / 9.0),
];

/// The closest common aspect label for a ratio, e.g. `16:9` for 1.777.
fn aspect_label(aspect: f32) -> &'static str {
    let mut best = ("16:9", f32::MAX);
    for (label, ratio) in COMMON_ASPECTS {
        let distance = (aspect - ratio).abs();
        if distance < best.1 {
            best = (label, distance);
        }
    }
    best.0
}

/// One display, resolved into everything the solver needs to reason about it.
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorInfo {
    /// Index in [`DisplayTopology::monitors`] — the stable handle placements carry.
    pub index: usize,
    /// OS device name (`\\.\DISPLAY2`), the key a saved monitor preference uses.
    pub device_name: String,
    /// Full display bounds in physical px.
    pub monitor_rect: PixelRect,
    /// Usable area excluding taskbar/app bars, in physical px.
    pub work_rect: PixelRect,
    /// Effective DPI scale (1.0 = 96 dpi).
    pub dpi_scale: f32,
    /// Whether Windows flagged this display as primary.
    pub is_primary: bool,
    /// Physical width divided by physical height.
    pub aspect_ratio: f32,
    /// The aspect band this display falls into.
    pub aspect_class: AspectClass,
    /// The amount of logical room this display offers.
    pub size_tier: SizeTier,
}

impl MonitorInfo {
    /// The physical resolution as `(width, height)`.
    pub fn physical_size(&self) -> (i32, i32) {
        (self.monitor_rect.width(), self.monitor_rect.height())
    }

    /// A one-line human summary such as `1920×1080 · 16:9 · 100%`.
    pub fn summary(&self) -> String {
        let (width, height) = self.physical_size();
        format!(
            "{width}×{height} · {} · {:.0}%",
            aspect_label(self.aspect_ratio),
            self.dpi_scale * 100.0
        )
    }

    /// Builds a monitor from one Win32 enumeration entry.
    fn from_raw(index: usize, raw: &RawMonitor) -> Self {
        let monitor_rect = PixelRect::from_array(raw.monitor_rect);
        let work_rect = PixelRect::from_array(raw.work_rect);
        let aspect_ratio = monitor_rect.aspect_ratio();
        let dpi_scale = if raw.dpi_scale > 0.0 {
            raw.dpi_scale
        } else {
            1.0
        };
        let logical = (
            work_rect.width() as f32 / dpi_scale,
            work_rect.height() as f32 / dpi_scale,
        );
        Self {
            index,
            device_name: raw.device_name.clone(),
            monitor_rect,
            work_rect,
            dpi_scale,
            is_primary: raw.is_primary,
            aspect_ratio,
            aspect_class: AspectClass::classify(aspect_ratio),
            size_tier: SizeTier::classify(logical.0, logical.1),
        }
    }
}

/// A snapshot of every display, classified once and comparable by hash.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayTopology {
    /// Displays in enumeration order: primary first, then left-to-right, top-to-bottom.
    pub monitors: Vec<MonitorInfo>,
    /// How many displays there are.
    pub topology_class: TopologyClass,
    /// Fold of count, device names, rects and quantised DPI — equal hash means nothing moved.
    pub signature_hash: u64,
}

impl DisplayTopology {
    /// The display assumed when the OS reports none (a headless session, a stubbed build).
    const SYNTHETIC_RESOLUTION: (i32, i32) = (1920, 1080);
    /// Height of the synthetic taskbar strip subtracted from the synthetic work area.
    const SYNTHETIC_TASKBAR_PX: i32 = 40;
    /// Device name given to the synthetic display.
    const SYNTHETIC_DEVICE: &'static str = "synthetic";

    /// Classifies a raw enumeration result.
    ///
    /// An empty result never yields an empty topology: the solver and the settings card both
    /// assume at least one display, so a synthetic 1920×1080 primary stands in.
    pub fn from_raw(raw: Vec<RawMonitor>) -> Self {
        let mut raw = raw;
        if raw.is_empty() {
            let (width, height) = Self::SYNTHETIC_RESOLUTION;
            raw.push(RawMonitor {
                device_name: Self::SYNTHETIC_DEVICE.to_string(),
                monitor_rect: [0, 0, width, height],
                work_rect: [0, 0, width, height - Self::SYNTHETIC_TASKBAR_PX],
                dpi_scale: 1.0,
                is_primary: true,
            });
        }
        let monitors: Vec<MonitorInfo> = raw
            .iter()
            .enumerate()
            .map(|(index, monitor)| MonitorInfo::from_raw(index, monitor))
            .collect();
        let topology_class = TopologyClass::classify(monitors.len());
        let signature_hash = Self::hash(&monitors);
        Self {
            monitors,
            topology_class,
            signature_hash,
        }
    }

    /// Enumerates the live desktop through Win32 and classifies it.
    pub fn detect() -> Self {
        Self::from_raw(crate::win32::enumerate_monitors())
    }

    /// A single synthetic display, the fallback when an enumeration finds none. Test-only: the
    /// live path always goes through [`Self::from_raw`], which builds the same fallback.
    #[cfg(test)]
    pub fn synthetic() -> Self {
        Self::from_raw(Vec::new())
    }

    /// FNV-1a over everything that changes a layout decision, with DPI quantised to 1/100 so a
    /// float round-trip can never flap the hash between two identical frames.
    fn hash(monitors: &[MonitorInfo]) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
        fn fold(mut hash: u64, bytes: &[u8]) -> u64 {
            for byte in bytes {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(FNV_PRIME);
            }
            hash
        }
        let mut hash = fold(FNV_OFFSET, &(monitors.len() as u32).to_le_bytes());
        for monitor in monitors {
            hash = fold(hash, monitor.device_name.as_bytes());
            for edge in monitor.monitor_rect.to_array() {
                hash = fold(hash, &edge.to_le_bytes());
            }
            for edge in monitor.work_rect.to_array() {
                hash = fold(hash, &edge.to_le_bytes());
            }
            let dpi = (monitor.dpi_scale * 100.0).round() as u32;
            hash = fold(hash, &dpi.to_le_bytes());
            hash = fold(hash, &[u8::from(monitor.is_primary)]);
        }
        hash
    }

    /// The primary display, or the first one when the OS flagged none.
    pub fn primary(&self) -> &MonitorInfo {
        self.monitors
            .iter()
            .find(|monitor| monitor.is_primary)
            .unwrap_or(&self.monitors[0])
    }

    /// One display by index.
    #[cfg(test)]
    pub fn monitor(&self, index: usize) -> Option<&MonitorInfo> {
        self.monitors.get(index)
    }

    /// One display by OS device name, e.g. a saved `window_layout_3d_monitor` value.
    pub fn monitor_by_device(&self, device_name: &str) -> Option<&MonitorInfo> {
        self.monitors
            .iter()
            .find(|monitor| monitor.device_name == device_name)
    }

    /// The display hosting a physical point, falling back to the primary one.
    #[cfg(test)]
    pub fn monitor_at_point(&self, x: i32, y: i32) -> &MonitorInfo {
        self.monitors
            .iter()
            .find(|monitor| {
                x >= monitor.monitor_rect.left
                    && x < monitor.monitor_rect.right
                    && y >= monitor.monitor_rect.top
                    && y < monitor.monitor_rect.bottom
            })
            .unwrap_or_else(|| self.primary())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(device: &str, rect: [i32; 4], dpi: f32, primary: bool) -> RawMonitor {
        RawMonitor {
            device_name: device.to_string(),
            monitor_rect: rect,
            work_rect: [rect[0], rect[1], rect[2], rect[3] - 40],
            dpi_scale: dpi,
            is_primary: primary,
        }
    }

    #[test]
    fn classifies_aspect_bands() {
        assert_eq!(AspectClass::classify(0.5625), AspectClass::Portrait);
        assert_eq!(AspectClass::classify(1.333), AspectClass::Compact);
        assert_eq!(AspectClass::classify(1.6), AspectClass::Standard);
        assert_eq!(AspectClass::classify(16.0 / 9.0), AspectClass::Standard);
        assert_eq!(AspectClass::classify(21.0 / 9.0), AspectClass::Ultrawide);
        assert_eq!(
            AspectClass::classify(32.0 / 9.0),
            AspectClass::SuperUltrawide
        );
    }

    #[test]
    fn classifies_size_tiers_from_logical_area() {
        assert_eq!(SizeTier::classify(1366.0, 728.0), SizeTier::Small);
        assert_eq!(SizeTier::classify(1280.0, 680.0), SizeTier::Small);
        assert_eq!(SizeTier::classify(1920.0, 1040.0), SizeTier::Medium);
        assert_eq!(SizeTier::classify(3840.0, 2120.0), SizeTier::Large);
    }

    #[test]
    fn empty_enumeration_yields_one_synthetic_display() {
        let topology = DisplayTopology::synthetic();
        assert_eq!(topology.monitors.len(), 1);
        assert_eq!(topology.topology_class, TopologyClass::SingleMonitor);
        assert!(topology.monitors[0].is_primary);
        assert_eq!(topology.monitors[0].physical_size(), (1920, 1080));
    }

    #[test]
    fn signature_is_stable_and_changes_with_geometry() {
        let a = DisplayTopology::from_raw(vec![raw("A", [0, 0, 1920, 1080], 1.0, true)]);
        let b = DisplayTopology::from_raw(vec![raw("A", [0, 0, 1920, 1080], 1.0, true)]);
        let c = DisplayTopology::from_raw(vec![raw("A", [0, 0, 2560, 1440], 1.0, true)]);
        assert_eq!(a.signature_hash, b.signature_hash);
        assert_ne!(a.signature_hash, c.signature_hash);
    }

    #[test]
    fn monitors_are_addressable_by_index_device_and_point() {
        let topology = DisplayTopology::from_raw(vec![
            raw("\\\\.\\DISPLAY1", [0, 0, 1920, 1080], 1.0, true),
            raw("\\\\.\\DISPLAY2", [-2560, 0, 0, 1440], 1.5, false),
        ]);
        assert_eq!(topology.topology_class, TopologyClass::DualMonitor);
        assert_eq!(topology.primary().device_name, "\\\\.\\DISPLAY1");
        assert_eq!(
            topology
                .monitor_by_device("\\\\.\\DISPLAY2")
                .map(|m| m.index),
            Some(1)
        );
        assert_eq!(topology.monitor_at_point(-10, 100).index, 1);
        assert_eq!(topology.monitor_at_point(5000, 5000).index, 0);
        assert_eq!(topology.monitor(7), None);
    }

    #[test]
    fn summary_reads_like_the_settings_card() {
        let topology = DisplayTopology::from_raw(vec![raw("A", [0, 0, 3440, 1440], 1.25, true)]);
        assert_eq!(topology.monitors[0].summary(), "3440×1440 · 21:9 · 125%");
    }

    #[test]
    fn geometry_helpers_never_invert() {
        let rect = PixelRect::new(100, 50, 500, 350);
        assert_eq!(rect.width(), 400);
        assert_eq!(rect.height(), 300);
        assert_eq!(rect.center(), (300.0, 200.0));
        let collapsed = rect.inset(1000);
        assert!(!collapsed.is_empty() || collapsed.width() == 0);
        assert_eq!(rect.inset(10).to_array(), [110, 60, 490, 340]);
        assert_eq!(rect.expand_by([4, 8, 4, 8]).to_array(), [96, 42, 504, 358]);
        assert_eq!(rect.inset_by([1, 2, 3, 4]).to_array(), [101, 52, 497, 346]);
    }

    #[test]
    fn clamp_rect_keeps_a_window_inside_and_shrinks_oversize() {
        let work = PixelRect::new(0, 0, 1000, 700);
        let outside = work.clamp_rect(PixelRect::new(900, 600, 1400, 1000));
        assert_eq!(outside.to_array(), [500, 300, 1000, 700]);
        let oversize = work.clamp_rect(PixelRect::new(-100, -100, 2000, 1600));
        assert_eq!(oversize.to_array(), [0, 0, 1000, 700]);
    }

    #[test]
    fn intersects_treats_touching_edges_as_disjoint() {
        let a = PixelRect::new(0, 0, 100, 100);
        assert!(a.intersects(PixelRect::new(99, 99, 200, 200)));
        assert!(!a.intersects(PixelRect::new(100, 0, 200, 100)));
    }

    #[test]
    fn negative_coordinates_survive_logical_conversion() {
        let rect = PixelRect::new(-1920, -200, 0, 880);
        let logical = rect.to_logical(1.5);
        assert_eq!(logical.x, -1280.0);
        assert!((logical.width - 1280.0).abs() < 0.01);
        assert!((logical.height - 720.0).abs() < 0.01);
    }
}
