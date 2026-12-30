//! Keyboard shortcuts: one registry of key bindings, drawn by Settings and Help, and the
//! Live playback layer that both this window and the 3D window understand.
//!
//! The registry is the single source of truth for what the app shows: the Help window's
//! Shortcuts section and Settings → About both render the same [`ShortcutGroup`]s, so a
//! binding can never be documented twice with different keys. The Live playback layer is the
//! Rust half of the bindings: [`live_keys`] reads them from whichever Live window owns the
//! keyboard (the main window, the pop-up or the toolbar), and [`apply_live_3d_key`] drives the
//! Unity window over the existing IPC protocol. `UmaYuLiveShortcuts.cs` implements the same
//! table inside the Unity window, so playback keys work with either window focused.

use eframe::egui::{self, Context, Key, Modifiers, RichText, Stroke};

use crate::gamelive::{UnityBridge, UnityCameraMode, UnityWindowMode};
use crate::theme;

/// Two seconds of headroom kept when a seek lands on the song's end, so "jump to 9:00" on a
/// three-minute song pauses just short of the end instead of tripping the end-of-song reset.
const SEEK_END_MARGIN_SECS: f64 = 0.5;

/// Seconds per arrow-key seek, and the Shift (fine) step.
const SEEK_STEP_SECS: f64 = 5.0;
const SEEK_STEP_FINE_SECS: f64 = 1.0;

/// One keycap/description pair of the shortcut reference.
#[derive(Clone, Copy)]
pub struct Shortcut {
    /// What the user presses, as a keycap badge: `"Ctrl+F"`, `"← →"`.
    pub keys: &'static str,
    /// What it does, in English (the `lang.rs` lookup key).
    pub what: &'static str,
}

impl Shortcut {
    const fn new(keys: &'static str, what: &'static str) -> Self {
        Self { keys, what }
    }
}

/// A titled block of shortcuts, with optional plain-language notes under it.
pub struct ShortcutGroup {
    /// Group heading: `"App navigation"`, `"Live playback"`, `"Live 3D free camera"`.
    pub title: &'static str,
    pub entries: Vec<Shortcut>,
    /// Caveats and scope, one line each (English, translated through `lang.rs`).
    pub notes: &'static [&'static str],
}

/// Shortcuts that work anywhere in the app.
pub const APP_SHORTCUTS: &[Shortcut] = &[
    Shortcut::new("Ctrl+,", "Open Settings"),
    Shortcut::new("Ctrl+F", "Jump to the page's search box"),
    Shortcut::new("Ctrl+S", "Save the plan (on Career → Plan)"),
    Shortcut::new("Ctrl+N", "Start a new chat (on the Ask tab)"),
    Shortcut::new(
        "Ctrl+Shift+L",
        "Arrange UmaYu, the 3D windows and the control windows",
    ),
    Shortcut::new("F5", "Reload your roster, game data and plans from disk"),
    Shortcut::new("Esc", "Close Help, a dialog, or the details panel"),
    Shortcut::new("?", "Open this Help"),
];

/// Live playback shortcuts, identical in the app window and the Unity 3D window.
pub const LIVE_SHORTCUTS: &[Shortcut] = &[
    Shortcut::new("Space", "Play / Pause Live"),
    Shortcut::new("1 … 9", "Jump to minute 1:00 – 9:00"),
    Shortcut::new("0", "Jump to the start (0:00)"),
    Shortcut::new("← →", "Seek -5 s / +5 s (Shift: -1 s / +1 s)"),
    Shortcut::new("M", "Mute / unmute the live audio"),
    Shortcut::new("L", "Toggle the lyrics overlay"),
    Shortcut::new("C", "Cycle the 3D camera presets"),
    Shortcut::new("F11", "Toggle borderless fullscreen / windowed"),
    Shortcut::new("F12", "Capture a Live 3D screenshot (PNG)"),
    Shortcut::new("F9", "Start / stop Live 3D video recording"),
];

/// Notes under the Live playback group.
const LIVE_NOTES: &[&str] = &[
    "Playback keys work while either the UmaYu window or the Live 3D window has focus; the two stay in sync.",
    "Bare keys only, and never while typing in a text box. In free camera mode Space and the arrow keys belong to the camera, so playback seeking is paused.",
];

/// The Live 3D free-camera flight keys (`Director`'s own free-camera mode).
pub const FREECAM_SHORTCUTS: &[Shortcut] = &[
    Shortcut::new("W A S D", "Fly through the stage (arrow keys work too)"),
    Shortcut::new("E / Space", "Rise"),
    Shortcut::new("Q / Ctrl", "Descend"),
    Shortcut::new("Shift", "Fly faster"),
    Shortcut::new("Tab / right-drag", "Look around"),
    Shortcut::new("Mouse wheel", "Change the fly speed"),
];

/// Notes under the free-camera group.
const FREECAM_NOTES: &[&str] = &["Move, roll, up/down, fast move and look around"];

/// Music tab playback shortcuts: only the Music tab owns these keys.
pub const MUSIC_SHORTCUTS: &[Shortcut] = &[
    Shortcut::new("Space", "Play / Pause music"),
    Shortcut::new("← →", "Seek -5 s / +5 s"),
    Shortcut::new("Shift+← →", "Previous / next track"),
    Shortcut::new("S", "Toggle shuffle"),
    Shortcut::new("L", "Cycle loop mode (Off / All / One)"),
    Shortcut::new("M", "Mute / unmute music"),
];

/// Notes under the Music playback group.
const MUSIC_NOTES: &[&str] = &[
    "Music keys work only while the Music tab is open, and never while typing in a search box.",
    "While a Live 3D session is running the Live playback keys keep those keys, so the two never fight.",
];

/// The `Ctrl+1…N` row, matching the tabs that are enabled.
fn tab_switch_shortcut(gameaudio: bool, gamelive: bool) -> Shortcut {
    match (gameaudio, gamelive) {
        (true, true) => Shortcut::new(
            "Ctrl+1 … Ctrl+7",
            "Switch tabs: Home, Collection, Encyclopedia, Career, Ask, Music, Live",
        ),
        (true, false) => Shortcut::new(
            "Ctrl+1 … Ctrl+6",
            "Switch tabs: Home, Collection, Encyclopedia, Career, Ask, Music",
        ),
        (false, true) => Shortcut::new(
            "Ctrl+1 … Ctrl+6",
            "Switch tabs: Home, Collection, Encyclopedia, Career, Ask, Live",
        ),
        (false, false) => Shortcut::new(
            "Ctrl+1 … Ctrl+5",
            "Switch tabs: Home, Collection, Encyclopedia, Career, Ask",
        ),
    }
}

/// Every group the reference shows, in display order: app navigation first, then Music
/// playback when the built-in mixer is enabled, then Live playback and the free-camera keys.
pub fn shortcut_groups(gameaudio: bool, gamelive: bool) -> Vec<ShortcutGroup> {
    let mut app = vec![tab_switch_shortcut(gameaudio, gamelive)];
    app.extend_from_slice(APP_SHORTCUTS);

    let mut groups = vec![ShortcutGroup {
        title: "App navigation",
        entries: app,
        notes: &[],
    }];
    if gameaudio {
        groups.push(ShortcutGroup {
            title: "Music playback",
            entries: MUSIC_SHORTCUTS.to_vec(),
            notes: MUSIC_NOTES,
        });
    }
    if gamelive {
        groups.push(ShortcutGroup {
            title: "Live playback",
            entries: LIVE_SHORTCUTS.to_vec(),
            notes: LIVE_NOTES,
        });
        groups.push(ShortcutGroup {
            title: "Live 3D free camera",
            entries: FREECAM_SHORTCUTS.to_vec(),
            notes: FREECAM_NOTES,
        });
    }
    groups
}

/// Draws the shortcut reference: one heading per group, keycap badges in a two-column grid,
/// notes under each group. Used by both Settings → About and the Help window.
pub fn draw_reference(ui: &mut egui::Ui, groups: &[ShortcutGroup]) {
    let p = theme::pal(ui);
    for (i, group) in groups.iter().enumerate() {
        if i > 0 {
            ui.add_space(8.0);
        }
        ui.label(crate::ui_util::semibold(crate::lang::tr(group.title), 13.5));
        ui.add_space(2.0);
        egui::Grid::new(("shortcut_grid", group.title))
            .num_columns(2)
            .spacing([18.0, 6.0])
            .show(ui, |ui| {
                for shortcut in &group.entries {
                    egui::Frame::new()
                        .fill(p.raised)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(egui::CornerRadius::same(4))
                        .inner_margin(egui::Margin::symmetric(6, 2))
                        .show(ui, |ui| {
                            ui.label(RichText::new(shortcut.keys).monospace().size(12.0));
                        });
                    ui.label(crate::lang::tr(shortcut.what));
                    ui.end_row();
                }
            });
        for note in group.notes {
            ui.label(
                RichText::new(crate::lang::tr(note))
                    .size(12.0)
                    .color(p.weak),
            );
        }
    }
}

/// What the Live playback layer can act on in the window that owns the keyboard.
#[derive(Clone, Copy, Default)]
pub struct LiveShortcutTarget {
    /// A Live performance is loaded or loading, so playback keys have something to drive.
    pub armed: bool,
    /// The 3D window is in free-camera mode, where Space and the arrow keys fly the camera.
    pub free_camera: bool,
}

/// One action a Live playback shortcut asks for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum LiveKey {
    TogglePlay,
    SeekStart,
    /// Jump to a whole minute: `1` is `1:00`, `9` is `9:00`.
    SeekMinute(u32),
    /// Seek relative to the current position (negative goes back).
    SeekRelative(f64),
    ToggleMute,
    ToggleLyrics,
    CycleCamera,
    ToggleWindowMode,
    Screenshot,
    /// Start a Live 3D video recording, or stop the one that is running.
    ToggleRecording,
}

/// Reads this frame's Live playback shortcuts from `ctx`, consuming them so nothing else acts
/// on the same press. Bare keys only: with Ctrl, Cmd or Alt held the layer stays out of the way
/// (the app's own `Ctrl+…` bindings, text fields and the free camera keep working), and it
/// stops entirely while an egui text field owns the keyboard.
pub fn live_keys(ctx: &Context, target: LiveShortcutTarget) -> Vec<LiveKey> {
    let mut keys = Vec::new();
    if !target.armed || ctx.egui_wants_keyboard_input() || egui::Popup::is_any_open(ctx) {
        return keys;
    }

    // F11 / Alt+Enter first: they carry Alt/plain modifiers the bare-key block skips.
    if ctx.input_mut(|i| {
        i.consume_key(Modifiers::NONE, Key::F11) || i.consume_key(Modifiers::ALT, Key::Enter)
    }) {
        keys.push(LiveKey::ToggleWindowMode);
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F12)) {
        keys.push(LiveKey::Screenshot);
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F9)) {
        keys.push(LiveKey::ToggleRecording);
    }

    let modifiers = ctx.input(|i| i.modifiers);
    if modifiers.ctrl || modifiers.command || modifiers.alt {
        return keys;
    }

    // Shift+arrow (fine scrub) is matched before the bare arrows: egui ignores a stray Shift
    // when matching `Modifiers::NONE`, so the order decides which step runs.
    if !target.free_camera {
        if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::ArrowLeft)) {
            keys.push(LiveKey::SeekRelative(-SEEK_STEP_FINE_SECS));
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::ArrowRight)) {
            keys.push(LiveKey::SeekRelative(SEEK_STEP_FINE_SECS));
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowLeft)) {
            keys.push(LiveKey::SeekRelative(-SEEK_STEP_SECS));
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowRight)) {
            keys.push(LiveKey::SeekRelative(SEEK_STEP_SECS));
        }
    }

    // Space pauses and resumes, except in free-camera mode where it is "rise".
    if !target.free_camera && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space)) {
        keys.push(LiveKey::TogglePlay);
    }

    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Home)) {
        keys.push(LiveKey::SeekStart);
    }

    if let Some(minute) = pressed_minute_digit(ctx) {
        keys.push(LiveKey::SeekMinute(minute));
    }

    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::M)) {
        keys.push(LiveKey::ToggleMute);
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::L)) {
        keys.push(LiveKey::ToggleLyrics);
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::C)) {
        keys.push(LiveKey::CycleCamera);
    }
    keys
}

/// The minute a `0…9` press asks for (top row or numpad, which egui reports as the same keys).
fn pressed_minute_digit(ctx: &Context) -> Option<u32> {
    const DIGITS: [Key; 10] = [
        Key::Num0,
        Key::Num1,
        Key::Num2,
        Key::Num3,
        Key::Num4,
        Key::Num5,
        Key::Num6,
        Key::Num7,
        Key::Num8,
        Key::Num9,
    ];
    DIGITS.iter().enumerate().find_map(|(digit, key)| {
        ctx.input_mut(|i| i.consume_key(Modifiers::NONE, *key))
            .then_some(digit as u32)
    })
}

/// One action a Music playback shortcut asks for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MusicKey {
    TogglePlay,
    /// Seek relative to the current position (negative goes back).
    SeekRelative(f64),
    Next,
    Prev,
    ToggleShuffle,
    CycleLoop,
    ToggleMute,
}

/// Reads this frame's Music playback shortcuts, consuming them so nothing else acts on the
/// same press. The Music tab is the only owner: a bare `Space`, arrows, `S`, `L` and `M` are
/// consumed here only while that tab is open, and never while a text box has the keyboard.
pub fn music_keys(ctx: &Context) -> Vec<MusicKey> {
    let mut keys = Vec::new();
    if ctx.egui_wants_keyboard_input() || egui::Popup::is_any_open(ctx) {
        return keys;
    }
    let modifiers = ctx.input(|i| i.modifiers);
    if modifiers.ctrl || modifiers.command || modifiers.alt {
        return keys;
    }

    // Shift+arrow is matched before the bare arrows, exactly like the Live layer.
    if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::ArrowLeft)) {
        keys.push(MusicKey::Prev);
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::ArrowRight)) {
        keys.push(MusicKey::Next);
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowLeft)) {
        keys.push(MusicKey::SeekRelative(-SEEK_STEP_SECS));
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowRight)) {
        keys.push(MusicKey::SeekRelative(SEEK_STEP_SECS));
    }

    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space)) {
        keys.push(MusicKey::TogglePlay);
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::S)) {
        keys.push(MusicKey::ToggleShuffle);
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::L)) {
        keys.push(MusicKey::CycleLoop);
    }
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::M)) {
        keys.push(MusicKey::ToggleMute);
    }
    keys
}

/// Where "jump to minute `minute`" lands: the minute itself, clamped so it never overshoots a
/// song shorter than the target and never yields a negative or non-finite position.
pub fn minute_seek_target(minute: u32, duration_secs: Option<f64>) -> f64 {
    seek_target(f64::from(minute) * 60.0, 0.0, duration_secs)
}

/// `from + delta`, floored at the start and clamped just short of `duration` when it is a
/// finite, known length (a 0-length song lands at its start).
pub fn seek_target(from: f64, delta: f64, duration_secs: Option<f64>) -> f64 {
    let target = (from + delta).max(0.0);
    if !target.is_finite() {
        return 0.0;
    }
    match duration_secs {
        Some(duration) if duration.is_finite() => {
            target.min((duration - SEEK_END_MARGIN_SECS).max(0.0))
        }
        _ => target,
    }
}

/// The camera the `C` shortcut moves to: the five presets in order, and free camera (which is
/// not part of the cycle) hands control back to the song's own timeline.
pub fn next_camera_mode(current: UnityCameraMode) -> UnityCameraMode {
    match current {
        UnityCameraMode::Auto => UnityCameraMode::Stage,
        UnityCameraMode::Stage => UnityCameraMode::Face,
        UnityCameraMode::Face => UnityCameraMode::Fov,
        UnityCameraMode::Fov => UnityCameraMode::Livestream,
        UnityCameraMode::Livestream | UnityCameraMode::Free => UnityCameraMode::Auto,
    }
}

/// The window mode `F11` / `Alt+Enter` toggles to: borderless fullscreen and windowed swap,
/// and any other state (a custom fullscreen) lands on borderless.
pub fn toggled_window_mode(current: UnityWindowMode) -> UnityWindowMode {
    match current {
        UnityWindowMode::Borderless => UnityWindowMode::Windowed,
        _ => UnityWindowMode::Borderless,
    }
}

/// Applies one Live playback shortcut to the 3D window over IPC. The Live tab only supplies
/// the screenshot folder and supersampling scale.
pub fn apply_live_3d_key(
    key: LiveKey,
    unity: &mut UnityBridge,
    live_tab: &mut crate::tab_live::LiveTabState,
) {
    match key {
        LiveKey::Screenshot => {
            crate::gamelive::take_live_screenshot(unity, live_tab);
        }
        LiveKey::ToggleRecording => {
            let music_id = unity.last_loaded.map_or(0, |l| l.music_id);
            crate::gamelive::recording_ui::toggle_recording(
                unity,
                &mut live_tab.recording,
                music_id,
            );
        }
        other => apply_live_3d_transport_key(other, unity),
    }
}

/// Applies one Live playback shortcut that only needs the 3D window: transport, camera,
/// lyrics, mute and window mode.
pub fn apply_live_3d_transport_key(key: LiveKey, unity: &mut UnityBridge) {
    let duration = unity.live_duration();
    let position = unity.display_state().map_or(0.0, |s| s.pos_secs);
    match key {
        LiveKey::TogglePlay => {
            let playing = unity.display_state().is_some_and(|s| s.playing);
            unity.send_transport(if playing { "pause" } else { "play" }, 0.0);
        }
        LiveKey::SeekStart => {
            unity.send_transport("seek", 0.0);
        }
        LiveKey::SeekMinute(minute) => {
            unity.send_transport("seek", minute_seek_target(minute, duration));
        }
        LiveKey::SeekRelative(delta) => {
            unity.send_transport("seek", seek_target(position, delta, duration));
        }
        LiveKey::ToggleMute => {
            let muted = !unity.muted();
            unity.set_mute(muted);
        }
        LiveKey::ToggleLyrics => {
            let enabled = !unity.lyrics_enabled;
            unity.set_lyrics(enabled);
        }
        LiveKey::CycleCamera => {
            let next = next_camera_mode(unity.camera());
            unity.send_camera(next);
        }
        LiveKey::ToggleWindowMode => {
            let next = toggled_window_mode(unity.window_mode());
            unity.set_window_mode_persisted(next);
        }
        LiveKey::Screenshot => {}
        // Recording needs the Live tab's parameters and FFmpeg probe; only
        // `apply_live_3d_key` can carry it out.
        LiveKey::ToggleRecording => {}
    }
}

/// The Live playback layer in a secondary Live window that owns the 3D bridge (the dock and
/// the floating pop-up): reads the keys in that window's viewport and applies them, capture
/// included.
pub fn handle_live_3d_viewport(
    ctx: &Context,
    unity: &mut UnityBridge,
    live_tab: &mut crate::tab_live::LiveTabState,
) {
    for key in live_keys(ctx, live_3d_target(unity)) {
        apply_live_3d_key(key, unity, live_tab);
    }
}

/// The Live playback layer in the compact toolbar, which does not own the screenshot folder:
/// the capture key is left to the dock, the pop-up and the main window.
pub fn handle_live_3d_toolbar(
    ctx: &Context,
    unity: &mut UnityBridge,
    live_tab: &mut crate::tab_live::LiveTabState,
) {
    for key in live_keys(ctx, live_3d_target(unity)) {
        if key != LiveKey::Screenshot {
            apply_live_3d_key(key, unity, live_tab);
        }
    }
}

/// The target the secondary Live viewports report: a live is on stage there by construction.
fn live_3d_target(unity: &UnityBridge) -> LiveShortcutTarget {
    LiveShortcutTarget {
        armed: unity.is_active(),
        free_camera: unity.camera() == UnityCameraMode::Free,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minute_jumps_clamp_to_the_song() {
        assert_eq!(minute_seek_target(0, None), 0.0);
        assert_eq!(minute_seek_target(1, None), 60.0);
        assert_eq!(minute_seek_target(1, Some(134.0)), 60.0);

        let end = minute_seek_target(9, Some(134.0));
        assert!(end.is_finite());
        assert!(end <= 134.0, "minute jump overshot the song: {end}");
        assert!(end > 130.0, "minute jump should land near the end: {end}");

        // A duration that makes no sense (0, negative, NaN) cannot produce a bad seek.
        assert_eq!(minute_seek_target(9, Some(0.0)), 0.0);
        assert_eq!(minute_seek_target(9, Some(f64::NAN)), 540.0);
    }

    #[test]
    fn relative_seeks_stay_inside_the_song() {
        assert_eq!(seek_target(3.0, -5.0, Some(134.0)), 0.0);
        assert_eq!(seek_target(60.0, 5.0, Some(134.0)), 65.0);
        assert_eq!(seek_target(133.0, 5.0, Some(134.0)), 133.5);
        assert_eq!(seek_target(10.0, 1.0, None), 11.0);
        assert_eq!(seek_target(f64::INFINITY, -1.0, None), 0.0);
    }

    #[test]
    fn camera_cycle_matches_the_documented_order() {
        let mut mode = UnityCameraMode::Auto;
        let mut seen = Vec::new();
        for _ in 0..5 {
            mode = next_camera_mode(mode);
            seen.push(mode.as_str());
        }
        assert_eq!(seen, ["stage", "face", "fov", "live", "auto"]);
        // Free camera is not part of the cycle; pressing C returns to the song's timeline.
        assert_eq!(
            next_camera_mode(UnityCameraMode::Free),
            UnityCameraMode::Auto
        );
    }

    #[test]
    fn window_mode_toggle_swaps_borderless_and_windowed() {
        assert_eq!(
            toggled_window_mode(UnityWindowMode::Borderless),
            UnityWindowMode::Windowed
        );
        assert_eq!(
            toggled_window_mode(UnityWindowMode::Windowed),
            UnityWindowMode::Borderless
        );
        assert_eq!(
            toggled_window_mode(UnityWindowMode::Fullscreen),
            UnityWindowMode::Borderless
        );
    }

    #[test]
    fn every_listed_shortcut_is_readable_in_both_languages() {
        for group in shortcut_groups(true, true) {
            assert!(!group.title.trim().is_empty());
            assert!(!group.entries.is_empty(), "{} has no entries", group.title);
            for shortcut in &group.entries {
                assert!(!shortcut.keys.trim().is_empty());
                assert!(!shortcut.what.trim().is_empty());
                assert!(
                    crate::lang::vi_text(shortcut.keys).is_none(),
                    "a keycap ({}) must not be translated",
                    shortcut.keys
                );
                assert!(
                    crate::lang::vi_text(shortcut.what).is_some(),
                    "no Vietnamese translation for {:?}",
                    shortcut.what
                );
            }
            assert!(
                crate::lang::vi_text(group.title).is_some(),
                "no Vietnamese translation for group {:?}",
                group.title
            );
        }
    }

    #[test]
    fn disabled_live_hides_the_live_groups() {
        let groups = shortcut_groups(false, false);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].title, "App navigation");
        assert_eq!(groups[0].entries[0].keys, "Ctrl+1 … Ctrl+5");
    }
}
