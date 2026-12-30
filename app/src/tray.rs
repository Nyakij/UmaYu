//! The system tray icon, its quick menu, and the close-to-tray behavior.
//!
//! Tray OS callbacks fire on the main thread while eframe's event loop pumps messages, so they
//! can't touch `App` directly: they push [`TrayCmd`]s into a shared queue and request a repaint.
//! eframe runs `App::logic` every tick - including while the window is hidden - so
//! `App::tray_logic` polls the queue; the app keeps running (music and all) until Quit.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, RichText};
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::App;
use crate::gameaudio::PlaybackState;
use crate::lang;
use crate::theme;
use crate::ui_util::{self, ToastKind};
use crate::window_icon;

/// A command from the tray icon or its menu, consumed by the app loop each tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayCmd {
    /// Click on the icon or the menu item: show the window if hidden, hide it if shown.
    ToggleWindow,
    /// Play or pause the current track.
    PlayPause,
    /// Advance to the next song of the active jukebox queue.
    NextTrack,
    /// Stop playback.
    Stop,
    /// Quit the app for real, with the same cleanup as a normal close.
    Exit,
}

/// Menu item ids, matched against the arriving `MenuEvent.id`.
const ID_SHOW_HIDE: &str = "umayu_show_hide";
const ID_PLAY_PAUSE: &str = "umayu_play_pause";
const ID_NEXT: &str = "umayu_next";
const ID_STOP: &str = "umayu_stop";
const ID_QUIT: &str = "umayu_quit";

/// How often the background tick runs while the window is hidden (low CPU, responsive tray).
const HIDDEN_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// What the window's close button does, saved as `close_action` in settings.json.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum CloseBehavior {
    /// Show the close prompt every time.
    #[default]
    Ask,
    /// Hide the window to the system tray.
    HideToTray,
    /// Exit the app completely.
    ExitApp,
}

impl CloseBehavior {
    /// The value saved under `"close_action"`.
    pub(crate) fn key(self) -> &'static str {
        match self {
            CloseBehavior::Ask => "ask",
            CloseBehavior::HideToTray => "tray",
            CloseBehavior::ExitApp => "exit",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "ask" => Some(CloseBehavior::Ask),
            "tray" => Some(CloseBehavior::HideToTray),
            "exit" => Some(CloseBehavior::ExitApp),
            _ => None,
        }
    }
}

/// The system tray icon, its menu, and the shared command queue from the OS callbacks.
pub(crate) struct Tray {
    icon: TrayIcon,
    queue: Arc<Mutex<VecDeque<TrayCmd>>>,
    show_hide: MenuItem,
    play_pause: MenuItem,
    next: MenuItem,
    stop: MenuItem,
    quit: MenuItem,
    /// The OS state already applied; `update` only calls Win32 when something changed.
    applied_hidden: bool,
    applied_playing: bool,
    applied_lang: lang::Lang,
    applied_tooltip: Option<String>,
}

impl Tray {
    /// Creates the tray icon and menu; returns None when the OS refuses (the app runs on
    /// without a tray). `icon_data` is the window icon, reused for the tray.
    pub(crate) fn new(ctx: egui::Context, icon_data: Option<egui::IconData>) -> Option<Self> {
        let d = icon_data?;
        let icon = Icon::from_rgba(d.rgba, d.width, d.height).ok()?;
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        // Labels start true to the applied_* caches below.
        let show_hide = MenuItem::with_id(MenuId::new(ID_SHOW_HIDE), t!("Hide window"), true, None);
        let play_pause = MenuItem::with_id(MenuId::new(ID_PLAY_PAUSE), t!("Play"), true, None);
        let next = MenuItem::with_id(MenuId::new(ID_NEXT), t!("Next track"), true, None);
        let stop = MenuItem::with_id(MenuId::new(ID_STOP), t!("Stop"), true, None);
        let quit = MenuItem::with_id(MenuId::new(ID_QUIT), t!("Quit"), true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &show_hide,
            &PredefinedMenuItem::separator(),
            &play_pause,
            &next,
            &stop,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .ok()?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_icon(icon)
            .with_tooltip("UmaYu")
            .with_menu_on_left_click(false)
            .with_menu_on_right_click(true)
            .build()
            .ok()?;

        // Icon clicks: a left click toggles the window; the right click opens the menu itself.
        let clicks = queue.clone();
        let click_ctx = ctx.clone();
        TrayIconEvent::set_event_handler(Some(move |ev| match ev {
            TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                ..
            } => {
                clicks
                    .lock()
                    .map(|mut q| q.push_back(TrayCmd::ToggleWindow))
                    .ok();
                click_ctx.request_repaint();
            }
            _ => {}
        }));

        // Menu clicks: match the item id to a command.
        let menu_cmds = queue.clone();
        let menu_ctx = ctx.clone();
        MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
            let cmd = match ev.id.as_ref() {
                ID_SHOW_HIDE => Some(TrayCmd::ToggleWindow),
                ID_PLAY_PAUSE => Some(TrayCmd::PlayPause),
                ID_NEXT => Some(TrayCmd::NextTrack),
                ID_STOP => Some(TrayCmd::Stop),
                ID_QUIT => Some(TrayCmd::Exit),
                _ => None,
            };
            if let Some(cmd) = cmd {
                menu_cmds.lock().map(|mut q| q.push_back(cmd)).ok();
                menu_ctx.request_repaint();
            }
        }));

        Some(Self {
            icon: tray,
            queue,
            show_hide,
            play_pause,
            next,
            stop,
            quit,
            applied_hidden: false,
            applied_playing: false,
            applied_lang: lang::current(),
            applied_tooltip: None,
        })
    }

    /// Drains the queue of tray commands.
    pub(crate) fn take_commands(&self) -> Vec<TrayCmd> {
        self.queue
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default()
    }

    /// Shows or hides the tray icon itself (the Settings toggle).
    pub(crate) fn set_visible(&self, visible: bool) {
        let _ = self.icon.set_visible(visible);
    }

    /// Refreshes the OS-visible state (menu labels, tooltip) when something changed. Re-reads
    /// the language on every call, so a language switch restyles the menu too.
    pub(crate) fn update(&mut self, hidden: bool, playing: bool, title: Option<&str>) {
        // A language switch re-applies every label, so the menu follows the app's language.
        let lang_changed = self.applied_lang != lang::current();
        if lang_changed {
            self.next.set_text(t!("Next track"));
            self.stop.set_text(t!("Stop"));
            self.quit.set_text(t!("Quit"));
            self.applied_lang = lang::current();
        }
        if lang_changed || self.applied_hidden != hidden {
            self.show_hide.set_text(if hidden {
                t!("Show window")
            } else {
                t!("Hide window")
            });
            self.applied_hidden = hidden;
        }
        if lang_changed || self.applied_playing != playing {
            self.play_pause
                .set_text(if playing { t!("Pause") } else { t!("Play") });
            self.applied_playing = playing;
        }
        // The tooltip follows the track title; a language switch re-applies it too.
        let tooltip = match title {
            Some(title) => tf!("UmaYu — {}", title),
            None => "UmaYu".to_string(),
        };
        if lang_changed || self.applied_tooltip.as_deref() != Some(tooltip.as_str()) {
            let _ = self.icon.set_tooltip(Some(tooltip.as_str()));
            self.applied_tooltip = Some(tooltip);
        }
    }
}

impl App {
    /// Creates the tray icon and menu; main's creator closure calls this once the window is up.
    pub(crate) fn init_tray(&mut self, ctx: &egui::Context) {
        if self.tray.is_none() {
            self.tray = Tray::new(ctx.clone(), window_icon().map(|i| (*i).clone()));
        }
    }

    /// One tick of tray duty: run the queued tray commands, then refresh the tray's OS state.
    /// eframe calls `App::logic` every tick, including while the window is hidden, so the tray
    /// keeps working and the jukebox queue keeps advancing in the background.
    pub(crate) fn tray_logic(&mut self, ctx: &egui::Context) {
        if self.tray.is_none() {
            return;
        }
        self.tray_intercept_close(ctx);
        for cmd in self.tray.as_ref().unwrap().take_commands() {
            match cmd {
                TrayCmd::ToggleWindow => self.tray_toggle_window(ctx),
                TrayCmd::PlayPause => {
                    self.tray_play_pause();
                }
                TrayCmd::NextTrack => {
                    if let Some(msg) = self.music.skip_next(&mut self.gameaudio) {
                        self.toast(msg, ToastKind::Info);
                    }
                }
                TrayCmd::Stop => self.gameaudio.stop(),
                TrayCmd::Exit => self.tray_exit(ctx),
            }
        }
        if self.tray_window_hidden {
            // The jukebox queue keeps advancing while the window is hidden.
            if let Some(msg) = self.music.check_jukebox_advance(&mut self.gameaudio) {
                self.toast(msg, ToastKind::Info);
            }
            // A slow background tick: cheap, but still responsive to tray clicks.
            ctx.request_repaint_after(HIDDEN_TICK);
        }
        let playing = self.gameaudio.playback_state() == PlaybackState::Playing;
        let title = self.gameaudio.current_title();
        if let Some(tray) = self.tray.as_mut() {
            tray.update(self.tray_window_hidden, playing, title.as_deref());
        }
    }

    /// Show/Hide from the tray menu or a left click on the tray icon.
    fn tray_toggle_window(&mut self, ctx: &egui::Context) {
        if self.tray_window_hidden {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.tray_window_hidden = false;
        } else {
            self.commit_gameaudio_paths_if_changed();
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.tray_window_hidden = true;
        }
    }

    /// Play/Pause from the tray menu: pause while playing, play otherwise (paused or stopped).
    fn tray_play_pause(&mut self) {
        if self.gameaudio.playback_state() == PlaybackState::Playing {
            self.gameaudio.pause();
        } else {
            self.gameaudio.play();
        }
    }

    /// Quit from the tray menu: run the same graceful teardown as a normal exit, off the UI thread.
    fn tray_exit(&mut self, ctx: &egui::Context) {
        if self.factory_reset.is_active() {
            return;
        }
        self.close_prompt_open = false;
        self.begin_shutdown(ctx);
    }

    /// Whether a close request still needs the app's own handling: a real exit was asked for,
    /// the window is already hidden, or a headless screenshot run is closing the app.
    fn close_intercept_active(&self) -> bool {
        !self.tray_allow_close
            && !self.tray_window_hidden
            && std::env::var_os("UMALORD_SCREENSHOT").is_none()
    }

    /// Saves a close policy and keeps the legacy `tray_close_to_tray` key synchronized.
    pub(crate) fn remember_close_behavior(&mut self, behavior: CloseBehavior) {
        self.close_behavior = behavior;
        let _ = crate::settings::set("close_action", serde_json::json!(behavior.key()));
        self.tray_close_to_tray = behavior == CloseBehavior::HideToTray;
        let _ = crate::settings::set(
            "tray_close_to_tray",
            serde_json::json!(self.tray_close_to_tray),
        );
    }

    /// Closes the close prompt without exiting or hiding the window.
    pub(crate) fn cancel_close_prompt(&mut self) {
        self.close_prompt_open = false;
    }

    /// Hides the window to the tray, creating and showing the tray icon on demand. Answers
    /// `false` when the OS refuses a tray icon, so the caller can keep the window visible
    /// instead of stranding an invisible app.
    fn hide_to_tray(&mut self, ctx: &egui::Context) -> bool {
        if !self.tray_enabled {
            self.tray_enabled = true;
            let _ = crate::settings::set("tray_enabled", serde_json::json!(true));
        }
        if self.tray.is_none() {
            self.init_tray(ctx);
        }
        let Some(tray) = self.tray.as_ref() else {
            return false;
        };
        tray.set_visible(true);
        self.commit_gameaudio_paths_if_changed();
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        self.tray_window_hidden = true;
        self.close_prompt_open = false;
        // The one-time hint toast queues here and shows when the window is shown again.
        let seen = crate::settings::get("tray_toast_seen")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !seen {
            crate::settings::set("tray_toast_seen", serde_json::json!(true));
            self.toast(
                t!("UmaYu still runs in the system tray; use its icon to bring the window back or to quit."),
                ToastKind::Info,
            );
        }
        true
    }

    /// The window close request: exit, hide to the tray, or show the close prompt, following
    /// `close_behavior`. Runs from both `App::logic` and `App::frame`, so it must be idempotent
    /// while the prompt is open, and must never trap an invisible window in a modal.
    pub(crate) fn tray_intercept_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.shutdown.is_done() || self.tray_allow_close {
            return;
        }
        if self.shutdown.is_running() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            return;
        }
        if self.factory_reset.is_active() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            return;
        }
        if std::env::var_os("UMALORD_SCREENSHOT").is_some() {
            return;
        }
        if self.close_prompt_open {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            return;
        }
        if self.tray_window_hidden {
            // A close request on a hidden-to-tray window is a real exit: the shutdown pipeline
            // runs silently unless a heavy service keeps the UI on screen.
            self.begin_shutdown(ctx);
            return;
        }
        if !self.close_intercept_active() {
            return;
        }
        match self.close_behavior {
            CloseBehavior::ExitApp => self.begin_shutdown(ctx),
            CloseBehavior::HideToTray => {
                // Without a tray icon there is no way back, so this stays a real exit.
                if !self.tray_enabled || self.tray.is_none() {
                    self.begin_shutdown(ctx);
                    return;
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.hide_to_tray(ctx);
            }
            CloseBehavior::Ask => {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.close_prompt_open = true;
                self.close_prompt_remember = false;
            }
        }
    }

    /// The first-time close confirmation modal: exit completely or hide to the tray, either
    /// just this once or remembered in Settings.
    pub(crate) fn close_prompt_modal(&mut self, ctx: &egui::Context) {
        if !self.close_prompt_open
            || self.tray_window_hidden
            || std::env::var_os("UMALORD_SCREENSHOT").is_some()
        {
            return;
        }
        let mut choice: Option<ClosePromptChoice> = None;
        let modal = egui::Modal::new(egui::Id::unique("close_prompt_modal")).show(ctx, |ui| {
            ui.set_width(460.0);
            let p = theme::pal(ui);
            ui.label(ui_util::semibold(t!("⏻ Close UmaYu?"), theme::size::MD));
            ui.add_space(theme::space(theme::gap::XS));
            ui.label(t!(
                "What should the close button do? Exit UmaYu completely, or hide it to the system tray (taskbar notification area) so music and daily schedule notifications keep running."
            ));
            ui.add_space(theme::space(theme::gap::SM));
            ui.radio_value(
                &mut self.close_prompt_remember,
                false,
                t!("Just this once"),
            );
            ui.radio_value(
                &mut self.close_prompt_remember,
                true,
                t!("Always (remember my choice)"),
            );
            ui.add_space(theme::space(theme::gap::XS));
            ui.label(
                RichText::new(t!(
                    "You can change this anytime in Settings → Appearance → System tray & Startup."
                ))
                .size(theme::size::SM)
                .color(p.weak),
            );
            ui.add_space(theme::space(theme::gap::MD));
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(t!("🔽 Hide to system tray")).color(p.on_accent),
                        )
                        .fill(p.accent),
                    )
                    .clicked()
                {
                    choice = Some(ClosePromptChoice::HideToTray);
                }
                if ui.button(t!("✖ Exit app")).clicked() {
                    choice = Some(ClosePromptChoice::ExitApp);
                }
                if ui.button(t!("Cancel")).clicked() {
                    choice = Some(ClosePromptChoice::Cancel);
                }
            });
        });
        if let Some(choice) = choice {
            self.apply_close_choice(ctx, choice);
        } else if modal.should_close() {
            self.cancel_close_prompt();
        }
    }

    /// Carries out the close prompt's choice, saving the policy only when "Always" is picked.
    fn apply_close_choice(&mut self, ctx: &egui::Context, choice: ClosePromptChoice) {
        match choice {
            ClosePromptChoice::Cancel => self.cancel_close_prompt(),
            ClosePromptChoice::HideToTray => {
                if self.close_prompt_remember {
                    self.remember_close_behavior(CloseBehavior::HideToTray);
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if self.hide_to_tray(ctx) {
                    return;
                }
                self.close_prompt_open = false;
                self.toast(
                    t!("UmaYu couldn't create the system tray icon, so the window stays open."),
                    ToastKind::Warn,
                );
            }
            ClosePromptChoice::ExitApp => {
                if self.close_prompt_remember {
                    self.remember_close_behavior(CloseBehavior::ExitApp);
                }
                self.close_prompt_open = false;
                self.begin_shutdown(ctx);
            }
        }
    }
}

/// The action picked in the close prompt modal.
#[derive(Clone, Copy)]
enum ClosePromptChoice {
    HideToTray,
    ExitApp,
    Cancel,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{self, TestSettingsPath};

    fn scratch() -> std::path::PathBuf {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "umayu-close-behavior-{}-{}-{id}",
            std::process::id(),
            crate::ask_history::now_secs()
        ));
        std::fs::create_dir_all(&root).expect("scratch dir");
        root
    }

    #[test]
    fn close_behavior_keys_round_trip() {
        assert_eq!(CloseBehavior::default(), CloseBehavior::Ask);
        for behavior in [
            CloseBehavior::Ask,
            CloseBehavior::HideToTray,
            CloseBehavior::ExitApp,
        ] {
            assert_eq!(CloseBehavior::from_key(behavior.key()), Some(behavior));
        }
        assert_eq!(CloseBehavior::from_key(" nope "), None);
    }

    #[test]
    fn remembering_a_choice_persists_both_keys() {
        let root = scratch();
        let _redirect = TestSettingsPath::redirect(&root.join("settings.json"));
        let mut a = App::for_tests();

        a.remember_close_behavior(CloseBehavior::HideToTray);
        assert_eq!(a.close_behavior, CloseBehavior::HideToTray);
        assert!(a.tray_close_to_tray);
        assert_eq!(
            settings::get("close_action").and_then(|v| v.as_str().map(str::to_owned)),
            Some("tray".to_string())
        );
        assert_eq!(
            settings::get("tray_close_to_tray").and_then(|v| v.as_bool()),
            Some(true)
        );

        a.remember_close_behavior(CloseBehavior::ExitApp);
        assert_eq!(a.close_behavior, CloseBehavior::ExitApp);
        assert!(!a.tray_close_to_tray);
        assert_eq!(
            settings::get("close_action").and_then(|v| v.as_str().map(str::to_owned)),
            Some("exit".to_string())
        );
        assert_eq!(
            settings::get("tray_close_to_tray").and_then(|v| v.as_bool()),
            Some(false)
        );

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cancel_and_just_this_once_keep_the_saved_policy() {
        let root = scratch();
        let _redirect = TestSettingsPath::redirect(&root.join("settings.json"));
        let ctx = egui::Context::default();
        let mut a = App::for_tests();
        a.close_prompt_open = true;
        a.close_prompt_remember = false;
        a.apply_close_choice(&ctx, ClosePromptChoice::Cancel);

        assert!(!a.close_prompt_open);
        assert_eq!(a.close_behavior, CloseBehavior::Ask);
        assert_eq!(settings::get("close_action"), None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn exit_always_persists_and_starts_the_graceful_close() {
        let root = scratch();
        let _redirect = TestSettingsPath::redirect(&root.join("settings.json"));
        let ctx = egui::Context::default();
        let mut a = App::for_tests();
        a.close_prompt_open = true;
        a.close_prompt_remember = true;
        a.apply_close_choice(&ctx, ClosePromptChoice::ExitApp);

        assert!(!a.close_prompt_open);
        assert!(!a.tray_allow_close);
        assert!(a.shutdown.is_running());
        assert_eq!(a.close_behavior, CloseBehavior::ExitApp);
        assert_eq!(
            settings::get("close_action").and_then(|v| v.as_str().map(str::to_owned)),
            Some("exit".to_string())
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn hidden_or_quitting_windows_never_open_a_prompt() {
        let mut a = App::for_tests();
        assert!(a.close_intercept_active());

        a.tray_window_hidden = true;
        assert!(!a.close_intercept_active());

        a.tray_window_hidden = false;
        a.tray_allow_close = true;
        assert!(!a.close_intercept_active());
    }
}
