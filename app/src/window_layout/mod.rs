//! Adaptive multi-monitor window layout engine (data-driven, zero hard-coded coordinates).
//!
//! `topology` turns one Win32 enumeration into a classified [`DisplayTopology`]; `solver` turns a
//! topology plus the user's configuration into a [`LayoutPlan`] mapping every window role to an
//! exact physical rect. Both are pure, so the whole engine is testable without a desktop.
//!
//! `manager` applies a plan to the live windows: it owns the cached topology, the persisted
//! preferences and the event-driven placement of `UmaYu`, both 3D stages and the floating
//! control surfaces.

// The runtime orchestrator consumes the solver and the topology, and the Settings UI consumes
// the preference writers and the per-monitor summaries, so the whole documented surface has a
// live caller.

pub mod manager;
pub mod solver;
pub mod topology;

#[allow(unused_imports)]
pub use manager::{SceneState, WindowLayoutManager};
#[allow(unused_imports)]
pub use solver::{
    DEVTOOLS_DEFAULT_LOGICAL, LIVE_POPUP_DEFAULT_LOGICAL, LIVE_TOOLBAR_DEFAULT_LOGICAL,
    LayoutPlan, LayoutRequest, MAIN_APP_MAX_LOGICAL, MAIN_APP_MIN_LOGICAL, MAX_STAGE_CLIENT,
    MIN_STAGE_CLIENT, OUTER_MARGIN_PX, RACE_POPUP_DEFAULT_LOGICAL, STAGE_ASPECT_16_9,
    STAGE_FRAME_ESTIMATE_PX, StageWindowSpec, WINDOW_GAP_PX, WindowPlacement, WindowRole,
    assign_monitors, solve,
};
#[allow(unused_imports)]
pub use topology::{
    AspectClass, DisplayTopology, LogicalRect, MonitorInfo, PixelRect, SizeTier, TopologyClass,
};

use crate::settings;

/// `settings.json` key: master switch for automatic arrangement.
pub const SETTING_AUTO: &str = "window_layout_auto";
/// `settings.json` key: the preferred layout strategy.
pub const SETTING_STRATEGY: &str = "window_layout_strategy";
/// `settings.json` key: the preferred 3D stage display (device name, or `auto`).
pub const SETTING_STAGE_MONITOR: &str = "window_layout_3d_monitor";

/// The value of [`PreferredStageMonitor::Auto`] in `settings.json`.
pub const STAGE_MONITOR_AUTO: &str = "auto";

/// How the engine prefers to use the available displays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayoutStrategy {
    /// Adapt to monitor count, resolution, DPI and aspect ratio (the default).
    #[default]
    Auto,
    /// Give the 16:9 stage as much room as possible and tuck the controls beside/below it.
    CinemaFocus,
    /// Keep UmaYu and the 3D stage visible at the same time on one display.
    SideBySide,
    /// Dedicate a secondary landscape display to the 3D stage.
    MultiMonitorDedicated,
}

impl LayoutStrategy {
    /// Every strategy, in settings order.
    pub const ALL: [Self; 4] = [
        Self::Auto,
        Self::CinemaFocus,
        Self::SideBySide,
        Self::MultiMonitorDedicated,
    ];

    /// The value saved in `settings.json`.
    pub fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::CinemaFocus => "cinema",
            Self::SideBySide => "side_by_side",
            Self::MultiMonitorDedicated => "multi_monitor",
        }
    }

    /// Parses a saved value, falling back to [`Self::Auto`] for anything unknown.
    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|strategy| strategy.key() == key)
            .unwrap_or(Self::Auto)
    }
}

/// Which display the 3D stage should use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PreferredStageMonitor {
    /// Let the solver pick the best landscape display (the default).
    #[default]
    Auto,
    /// A specific display, saved by OS device name so it survives a restart; a disconnected
    /// display simply falls back to `Auto` without forgetting the choice.
    Device(String),
}

impl PreferredStageMonitor {
    /// Parses a saved value (`auto` or an OS device name).
    pub fn from_key(key: &str) -> Self {
        if key.is_empty() || key == STAGE_MONITOR_AUTO {
            Self::Auto
        } else {
            Self::Device(key.to_string())
        }
    }

    /// The value saved in `settings.json`.
    pub fn key(&self) -> String {
        match self {
            Self::Auto => STAGE_MONITOR_AUTO.to_string(),
            Self::Device(device) => device.clone(),
        }
    }

    /// The preferred device name, when one is pinned.
    pub fn device(&self) -> Option<&str> {
        match self {
            Self::Auto => None,
            Self::Device(device) => Some(device),
        }
    }
}

/// The persisted layout preferences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowLayoutConfig {
    /// Whether the engine may arrange windows automatically (`window_layout_auto`).
    pub auto_arrange: bool,
    /// The preferred strategy (`window_layout_strategy`).
    pub strategy: LayoutStrategy,
    /// The pinned 3D display (`window_layout_3d_monitor`).
    pub preferred_stage_monitor: PreferredStageMonitor,
}

impl Default for WindowLayoutConfig {
    fn default() -> Self {
        Self {
            auto_arrange: true,
            strategy: LayoutStrategy::default(),
            preferred_stage_monitor: PreferredStageMonitor::default(),
        }
    }
}

impl WindowLayoutConfig {
    /// Reads the three keys, defaulting every missing or malformed value — the settings file is
    /// backward compatible by construction, no migration step exists.
    pub fn load() -> Self {
        let defaults = Self::default();
        Self {
            auto_arrange: settings::get(SETTING_AUTO)
                .and_then(|value| value.as_bool())
                .unwrap_or(defaults.auto_arrange),
            strategy: settings::get(SETTING_STRATEGY)
                .and_then(|value| value.as_str().map(LayoutStrategy::from_key))
                .unwrap_or(defaults.strategy),
            preferred_stage_monitor: settings::get(SETTING_STAGE_MONITOR)
                .and_then(|value| {
                    value
                        .as_str()
                        .map(PreferredStageMonitor::from_key)
                })
                .unwrap_or(defaults.preferred_stage_monitor),
        }
    }

    /// Persists the three keys in one pass each, keeping every other setting untouched.
    pub fn save(&self) -> bool {
        let auto = settings::set(SETTING_AUTO, serde_json::Value::Bool(self.auto_arrange));
        let strategy = settings::set(
            SETTING_STRATEGY,
            serde_json::Value::String(self.strategy.key().to_string()),
        );
        let monitor = settings::set(
            SETTING_STAGE_MONITOR,
            serde_json::Value::String(self.preferred_stage_monitor.key()),
        );
        auto && strategy && monitor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strategies_round_trip_through_their_settings_key() {
        for strategy in LayoutStrategy::ALL {
            assert_eq!(LayoutStrategy::from_key(strategy.key()), strategy);
        }
        assert_eq!(LayoutStrategy::from_key("nonsense"), LayoutStrategy::Auto);
    }

    #[test]
    fn stage_monitor_preference_round_trips() {
        assert_eq!(
            PreferredStageMonitor::from_key(STAGE_MONITOR_AUTO),
            PreferredStageMonitor::Auto
        );
        assert_eq!(
            PreferredStageMonitor::from_key("\\\\.\\DISPLAY2"),
            PreferredStageMonitor::Device("\\\\.\\DISPLAY2".to_string())
        );
        assert_eq!(
            PreferredStageMonitor::Device("\\\\.\\DISPLAY2".to_string()).key(),
            "\\\\.\\DISPLAY2"
        );
        assert_eq!(
            PreferredStageMonitor::Device("x".to_string()).device(),
            Some("x")
        );
        assert_eq!(PreferredStageMonitor::Auto.device(), None);
    }

    #[test]
    fn defaults_match_the_documented_settings_contract() {
        let config = WindowLayoutConfig::default();
        assert!(config.auto_arrange);
        assert_eq!(config.strategy, LayoutStrategy::Auto);
        assert_eq!(config.preferred_stage_monitor, PreferredStageMonitor::Auto);
    }
}
