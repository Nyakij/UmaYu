//! The system tray icon, its quick menu, and the close-to-tray behavior.
//!
//! Tray OS callbacks fire on the main thread while eframe's event loop pumps messages, so they
//! can't touch `App` directly: they push [`TrayCmd`]s into a shared queue and request a repaint.
//! eframe runs `App::logic` every tick - including while the window is hidden - so
//! `App::tray_logic` polls the queue; the app keeps running (music and all) until Quit.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use eframe::egui;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::App;
use crate::gameaudio::PlaybackState;
use crate::lang;
use crate::ui_util::ToastKind;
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

    /// Quit from the tray menu: the next close request goes through to the full cleanup in
    /// `on_exit` (stop the Ask processes, shut the Unity bridge down) like a normal close.
    fn tray_exit(&mut self, ctx: &egui::Context) {
        self.tray_allow_close = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// The close button hides the window to the tray (music keeps playing) unless a real exit
    /// was asked for, the setting is off, or there is no tray to restore the window from.
    pub(crate) fn tray_intercept_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.tray_allow_close
            || !self.tray_enabled
            || !self.tray_close_to_tray
            || self.tray.is_none()
        {
            return; // a real close: eframe closes and `on_exit` cleans up as before
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        self.tray_window_hidden = true;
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
    }
}
