//! Beta AI Chat UI: a Prompt Bond-inspired `egui` chat surface for the Ask tab, now the default
//! layout with a one-time notice modal. The Classic `ask.rs` UI stays available from Settings.

use std::time::Duration;

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Pos2, Rect, RichText,
    Sense, Stroke, vec2,
};
use serde_json::json;

use crate::App;
use crate::agent::Card;
use crate::ask::{
    Backend, ChatAction, NoticeAction, SUGGESTIONS, ToolState, ToolTurn, Turn, WatchNotice,
};
use crate::ask_history::TurnEntry;
use crate::ask_media::{self, AttachmentMeta};
use crate::theme::{self, Palette, pal, size};
use crate::ui_util::{self, UiExt, badge, semibold, truncate};

/// Minimum number of user turns before earlier exchanges fold behind a pill.
const FOLD_MIN_USER_TURNS: usize = 3;

/// Uniform height of the composer's trailing controls (capability pill, attach, send/stop).
const COMPOSER_CTRL_H: f32 = 36.0;
/// Gap between controls in the composer trailing cluster.
const COMPOSER_GAP: f32 = 6.0;
/// Horizontal space reserved for the prompt chevron before the editor.
const COMPOSER_PROMPT_W: f32 = 18.0;
/// Width of one vector icon slot inside the capability pill.
const COMPOSER_ICON_SLOT: f32 = 18.0;
/// Horizontal padding inside the capability pill.
const COMPOSER_PILL_PAD: f32 = 9.0;
/// Gap between icon slots (or between the icon slot and the text-only label).
const COMPOSER_ICON_GAP: f32 = 4.0;
/// Fixed height of one history-rail thread card.
const HISTORY_ROW_H: f32 = 58.0;

/// The Beta tab entry point, called by `App::ask_tab` when `ask.beta_ui` is on.
pub(crate) fn beta_tab(app: &mut App, ui: &mut egui::Ui) {
    let caps = app.ask_capabilities();
    app.prune_pending_attachments(&caps);
    let busy = app.ask_busy();
    let narrow = ui.available_width() < 1040.0;
    if narrow && !app.ask.beta_sidebar_auto_collapsed {
        app.ask.beta_sidebar_open = false;
        app.ask.beta_sidebar_auto_collapsed = true;
    } else if !narrow && app.ask.beta_sidebar_auto_collapsed {
        app.ask.beta_sidebar_open = true;
        app.ask.beta_sidebar_auto_collapsed = false;
    }
    let rail_open = app.ask.beta_sidebar_open;
    let motion_on = app.ask.beta_motion;
    let mut motion_toggled = false;
    let mut toggle_rail = false;

    let p = pal(ui);
    if rail_open {
        egui::Panel::left("ask_beta_rail")
            .resizable(false)
            .exact_size(268.0)
            .frame(
                egui::Frame::new()
                    .fill(translucent(p.surface, 232))
                    .inner_margin(Margin::symmetric(12, 12)),
            )
            .show(ui, |ui| {
                let p = pal(ui);
                let panel_rect = ui.max_rect().expand(12.0);
                ui.painter().with_clip_rect(panel_rect).line_segment(
                    [
                        Pos2::new(panel_rect.right() - 0.5, panel_rect.top()),
                        Pos2::new(panel_rect.right() - 0.5, panel_rect.bottom()),
                    ],
                    Stroke::new(1.0, p.border),
                );
                history_rail(app, ui, &p, busy);
            });
    }

    egui::Panel::bottom("ask_beta_composer")
        .resizable(false)
        .frame(egui::Frame::new().inner_margin(Margin {
            left: 18,
            right: 18,
            top: 6,
            bottom: 10,
        }))
        .show(ui, |ui| {
            app.vault_locked_banner(ui);
            composer(app, ui, &p, &caps, busy);
        });

    let mut actions: Vec<ChatAction> = Vec::new();
    egui::CentralPanel::default()
        .frame(egui::Frame::new().inner_margin(Margin {
            left: 18,
            right: 18,
            top: 10,
            bottom: 8,
        }))
        .show(ui, |ui| {
            let rect = ui.max_rect();
            let time = if app.ask.beta_motion {
                ui.ctx().input(|i| i.time) as f32
            } else {
                0.0
            };
            paint_backdrop(ui, rect, &p, time, app.ask.beta_motion);
            header(app, ui, &p, &mut motion_toggled, &mut toggle_rail);
            ui.add_space(6.0);
            let turns = std::mem::take(&mut app.ask.turns);
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(!turns.is_empty())
                .show(ui, |ui| {
                    let avail = ui.available_width();
                    let col = avail.min(760.0);
                    ui.horizontal(|ui| {
                        ui.add_space(((avail - col) / 2.0).max(0.0));
                        ui.vertical(|ui| {
                            ui.set_width(col);
                            if turns.is_empty() {
                                empty_state(app, ui, &p);
                            } else {
                                conversation(app, ui, &p, &turns, busy, time, &mut actions);
                            }
                        });
                    });
                    ui.add_space(8.0);
                });
            app.ask.turns = turns;
        });

    if motion_toggled {
        app.ask.beta_motion = !app.ask.beta_motion;
        let _ = crate::settings::set("ask_beta_motion", json!(app.ask.beta_motion));
    }
    if toggle_rail {
        app.ask.beta_sidebar_open = !app.ask.beta_sidebar_open;
    }
    if motion_on && !app.tray_window_hidden {
        ui.ctx().request_repaint_after(Duration::from_millis(60));
    } else if busy {
        ui.ctx().request_repaint_after(Duration::from_millis(120));
    }
    let ctx = ui.ctx().clone();
    for a in actions {
        app.chat_action(&ctx, a);
    }
}

/// Settings -> AI assistant: the Beta toggle, explanation and motion preference.
pub(crate) fn beta_settings_ui(ui: &mut egui::Ui, s: &mut crate::ask::AskState) {
    let p = pal(ui);
    ui.separator();
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        crate::tab_umas::filter_heading(ui, t!("🧪 Beta AI Chat Interface"));
        badge(ui, "BETA", p.accent);
    });
    ui.label(
        RichText::new(t!(
            "A modern Prompt Bond-inspired chat layout with an ambient backdrop, collapsible history rail, structured tool work rows and a floating glass composer. It is the default Ask layout; uncheck below to use the Classic layout. Switching is instant and keeps your conversation."
        ))
        .size(size::SM)
        .color(p.weak),
    );
    let mut beta = s.beta_ui;
    if ui
        .tick(&mut beta, t!("Use the Beta AI Chat UI on the Ask tab"))
        .changed()
    {
        s.beta_ui = beta;
        let _ = crate::settings::set("ask_beta_ui", json!(beta));
    }
    let mut motion = s.beta_motion;
    let enabled = s.beta_ui;
    if ui
        .add_enabled(
            enabled,
            egui::Checkbox::new(
                &mut motion,
                t!("Animate the ambient backdrop (pause to save CPU/GPU)"),
            ),
        )
        .changed()
    {
        s.beta_motion = motion;
        let _ = crate::settings::set("ask_beta_motion", json!(motion));
    }
}

/// First-time notice introducing the Beta AI Chat UI as the default Ask layout.
pub(crate) fn beta_notice_modal(app: &mut App, ctx: &egui::Context) {
    if app.tab != crate::Tab::Ask
        || !app.ask.beta_ui
        || app.ask.beta_notice_seen
        || app.onboarding.open
        || app.settings.open
        || app.show_high_volume_modal
        || app.show_music_beta_modal
        || app.close_prompt_open
        || std::env::var_os("UMALORD_SCREENSHOT").is_some()
    {
        return;
    }
    let mut choice: Option<BetaNoticeChoice> = None;
    let modal = egui::Modal::new(egui::Id::unique("beta_notice_modal")).show(ctx, |ui| {
        ui.set_width(480.0);
        let p = pal(ui);
        ui.horizontal(|ui| {
            ui.label(semibold(t!("🧪 Beta AI Chat UI"), size::MD));
            ui.add_space(4.0);
            badge(ui, "BETA", p.accent);
        });
        ui.add_space(theme::space(theme::gap::XS));
        ui.label(t!(
            "The Beta AI Chat interface is now the default Ask layout, with an ambient backdrop, collapsible history sidebar, structured tool rows and a floating composer. It is still in Beta and may change."
        ));
        ui.add_space(theme::space(theme::gap::SM));
        egui::Frame::new()
            .fill(p.raised)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(theme::RADIUS))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(t!("To return to the Classic UI anytime:"))
                        .size(size::SM)
                        .color(p.weak),
                );
                ui.label(
                    RichText::new(t!(
                        "Settings → AI assistant → Beta AI Chat Interface, then uncheck “Use the Beta AI Chat UI on the Ask tab”. Switching is instant and keeps your conversation."
                    ))
                    .size(size::SM)
                    .color(p.text),
                );
            });
        ui.add_space(theme::space(theme::gap::MD));
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(t!("Got it, keep Beta UI")).color(p.on_accent),
                    )
                    .fill(p.accent),
                )
                .clicked()
            {
                choice = Some(BetaNoticeChoice::Dismiss);
            }
            if ui.button(t!("Switch to Classic UI")).clicked() {
                choice = Some(BetaNoticeChoice::SwitchClassic);
            }
            if ui
                .add(
                    egui::Button::new(
                        RichText::new(t!("⚙ Open AI settings"))
                            .size(size::SM)
                            .color(p.weak),
                    )
                    .frame(false),
                )
                .clicked()
            {
                choice = Some(BetaNoticeChoice::OpenSettings);
            }
        });
    });
    if let Some(choice) = choice {
        apply_beta_notice_choice(app, choice);
    } else if modal.should_close() {
        apply_beta_notice_choice(app, BetaNoticeChoice::Dismiss);
    }
}

#[derive(Clone, Copy)]
enum BetaNoticeChoice {
    Dismiss,
    SwitchClassic,
    OpenSettings,
}

fn apply_beta_notice_choice(app: &mut App, choice: BetaNoticeChoice) {
    app.ask.beta_notice_seen = true;
    let _ = crate::settings::set("ask_beta_notice_seen", json!(true));
    match choice {
        BetaNoticeChoice::Dismiss => {}
        BetaNoticeChoice::SwitchClassic => {
            app.ask.beta_ui = false;
            let _ = crate::settings::set("ask_beta_ui", json!(false));
            app.toast(
                t!("Switched to the Classic Ask UI. Re-enable Beta UI in Settings → AI assistant."),
                ui_util::ToastKind::Info,
            );
        }
        BetaNoticeChoice::OpenSettings => {
            app.open_settings(crate::settings_page::SettingsPage::Ai);
        }
    }
}

/// The minimal top header: title + BETA badge, model pill, token counter and toggles.
fn header(
    app: &mut App,
    ui: &mut egui::Ui,
    p: &Palette,
    motion_toggled: &mut bool,
    toggle_rail: &mut bool,
) {
    ui.horizontal(|ui| {
        ui.label(semibold("💬 Ask", size::XL));
        badge(ui, "BETA", p.accent).on_hover_text(t!(
            "Beta AI Chat UI is the default. Switch back to Classic UI in Settings → AI assistant."
        ));
        ui.add_space(8.0);
        let model = format!(
            "{} {}",
            backend_icon(app.ask.backend.key()),
            app.active_model_name()
        );
        let model_btn = egui::Button::new(RichText::new(model).size(size::SM).color(p.text))
            .fill(translucent(p.surface, 210))
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(14))
            .min_size(vec2(0.0, 28.0));
        if ui
            .add(model_btn)
            .on_hover_text(t!("Change model or backend in Settings → AI assistant"))
            .clicked()
        {
            app.open_settings(crate::settings_page::SettingsPage::Ai);
        }
        if let Some(id) = app.ask.history_id.clone() {
            let label = t!("ID");
            if ui_util::id_tag(ui, p, &id, Some(label), t!("Copy conversation ID")) {
                let short = crate::ask_history::short_id(&id);
                app.toast(
                    tf!("Copied conversation ID: {}", short),
                    ui_util::ToastKind::Success,
                );
            }
        }
        let think_cap = app.ask.active_thinking_capability();
        let eff_think = app.ask.thinking.resolve(think_cap);
        let think_on = eff_think != crate::ai_thinking::EffectiveThinking::Off;
        let think_hover = app.ask.thinking_pill_tooltip();
        let think_fill = if think_on {
            p.accent
                .gamma_multiply(if think_cap.is_always_on() { 0.16 } else { 0.10 })
        } else {
            translucent(p.surface, 200)
        };
        let think_stroke = Stroke::new(
            1.0,
            if think_cap.is_always_on() {
                p.accent.gamma_multiply(0.75)
            } else if think_on {
                p.accent.gamma_multiply(0.45)
            } else {
                p.border
            },
        );
        let think_btn = egui::Button::new(
            RichText::new(app.ask.thinking.pill_label(think_cap))
                .size(size::XS)
                .color(if think_on { p.text } else { p.weak }),
        )
        .fill(think_fill)
        .stroke(think_stroke)
        .corner_radius(CornerRadius::same(14))
        .min_size(vec2(0.0, 26.0));
        let think_resp = ui
            .add_enabled(!app.ask_busy(), think_btn)
            .on_hover_text(think_hover);
        if think_resp.secondary_clicked() {
            app.open_settings(crate::settings_page::SettingsPage::Ai);
        } else if think_resp.clicked() {
            let (handled, toast_msg) = app.ask.toggle_thinking_from_pill();
            if !handled {
                app.open_settings(crate::settings_page::SettingsPage::Ai);
            } else if let Some(msg) = toast_msg {
                app.toast(msg, ui_util::ToastKind::Info);
            }
        }
        let eff_search = app.ask.active_effective_search();
        let search_on = eff_search.is_active();
        let search_fill = if search_on {
            p.accent.gamma_multiply(0.10)
        } else {
            translucent(p.surface, 200)
        };
        let search_stroke = Stroke::new(
            1.0,
            if search_on {
                p.accent.gamma_multiply(0.55)
            } else if eff_search == crate::ai_search::EffectiveSearch::MissingThirdPartyKey {
                p.warn.gamma_multiply(0.65)
            } else {
                p.border
            },
        );
        let search_btn = egui::Button::new(
            RichText::new(app.ask.search_pill_label())
                .size(size::XS)
                .color(if search_on { p.text } else { p.weak }),
        )
        .fill(search_fill)
        .stroke(search_stroke)
        .corner_radius(CornerRadius::same(14))
        .min_size(vec2(0.0, 26.0));
        let search_resp = ui
            .add_enabled(!app.ask_busy(), search_btn)
            .on_hover_text(app.ask.search_pill_tooltip());
        if search_resp.secondary_clicked() {
            app.open_settings(crate::settings_page::SettingsPage::Ai);
        } else if search_resp.clicked() {
            let (handled, toast) = app.ask.toggle_search_from_pill();
            if !handled {
                app.open_settings(crate::settings_page::SettingsPage::Ai);
            }
            if let Some((msg, kind)) = toast {
                app.toast(msg, kind);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let motion_label = if app.ask.beta_motion {
                format!("⏸ {}", t!("Pause motion"))
            } else {
                format!("▶ {}", t!("Play motion"))
            };
            if ui
                .add(
                    egui::Button::new(RichText::new(motion_label).size(size::XS).color(p.weak))
                        .frame(false),
                )
                .on_hover_text(t!("Pause or resume the gentle ambient backdrop motion"))
                .clicked()
            {
                *motion_toggled = true;
            }
            if ui
                .add(egui::Button::new(RichText::new("☰").size(15.0).color(p.weak)).frame(false))
                .on_hover_text(t!("Toggle chat history sidebar"))
                .clicked()
            {
                *toggle_rail = true;
            }
            ui.label(
                RichText::new(tf!("{} in · {} out", app.ask.tokens_in, app.ask.tokens_out))
                    .size(size::XS)
                    .color(p.weak),
            );
        });
    });
}

/// Soft translucent painter-driven ambient orbs behind the conversation stream.
fn paint_backdrop(ui: &egui::Ui, rect: Rect, p: &Palette, time: f32, motion: bool) {
    let painter = ui.painter().with_clip_rect(rect);
    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let base = w.min(h);
    let drift = if motion { 1.0 } else { 0.0 };
    let orbs = [
        (
            0.20 + 0.05 * (time * 0.32).sin() * drift,
            0.24 + 0.04 * (time * 0.26).cos() * drift,
            base * 0.52,
            p.accent,
            26.0,
        ),
        (
            0.82 + 0.04 * (time * 0.21).cos() * drift,
            0.28 + 0.05 * (time * 0.31).sin() * drift,
            base * 0.42,
            p.good,
            18.0,
        ),
        (
            0.72 + 0.05 * (time * 0.27).sin() * drift,
            0.82 + 0.04 * (time * 0.23).cos() * drift,
            base * 0.48,
            p.sky,
            22.0,
        ),
        (
            0.16 + 0.04 * (time * 0.24).cos() * drift,
            0.78 + 0.05 * (time * 0.29).sin() * drift,
            base * 0.38,
            p.pink,
            14.0,
        ),
    ];
    for (fx, fy, radius, color, alpha) in orbs {
        let center = Pos2::new(rect.left() + w * fx, rect.top() + h * fy);
        let steps = 7;
        for step in 0..steps {
            let frac = 1.0 - step as f32 / steps as f32;
            let r = radius * frac;
            let a = ((alpha * frac * frac) as u8).max(1);
            painter.circle_filled(center, r, translucent(color, a));
        }
    }
}

/// Empty chat hero with emblem, headline, privacy subtitle and thought-pill suggestions.
fn empty_state(app: &mut App, ui: &mut egui::Ui, p: &Palette) {
    let needs_install =
        matches!(app.ask.backend, Backend::OpenCode | Backend::Ollama) && app.ask.oc.exe.is_none();
    if needs_install {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.set_max_width(ui.available_width().min(520.0));
            ui_util::card(ui, |ui| app.opencode_install_ui(ui));
        });
        return;
    }
    let w = (ui.available_width() - 12.0).clamp(260.0, 720.0);
    ui.vertical_centered(|ui| {
        ui.set_max_width(w);
        ui.add_space(34.0);
        if theme::chibi() == theme::Chibi::Off {
            emblem(ui, 54.0, &p.accent);
        } else {
            ui_util::chibi(ui, 5, 104.0);
        }
        ui.add_space(6.0);
        ui.label(semibold(t!("What would you like to plan today?"), 24.0));
        let who = switch_who(app.ask.backend);
        ui.label(
            RichText::new(tf!(
                "{} looks things up in your roster, the uma.guide data, your plans and results, labels what is data and what is opinion, and can build a plan and race it in the simulator. You can undo every change it makes.",
                who
            ))
            .size(size::SM)
            .color(p.weak),
        );
        if app.ask.backend == Backend::Ollama {
            let (line, local) = app.ask.ollama_privacy();
            ui.label(
                RichText::new(line)
                    .size(12.5)
                    .color(if local { p.good } else { p.warn }),
            );
        }
        let (posture, all_on) = app.ask.security_posture();
        ui.label(
            RichText::new(format!("🛡 {posture}"))
                .size(size::XS)
                .color(if all_on { p.good } else { p.warn }),
        );
        ui.add_space(18.0);
        ui.label(
            RichText::new(t!("Try one of these:"))
                .size(size::SM)
                .color(p.weak),
        );
        for s in SUGGESTIONS {
            let label = t!(s).to_string();
            let b = egui::Button::new(RichText::new(&label).size(13.5).color(p.text))
                .wrap()
                .fill(translucent(p.surface, 210))
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(16))
                .min_size(vec2(w, 38.0));
            if ui.add(b).clicked() {
                app.submit_question(ui.ctx(), label);
            }
        }
    });
}

fn emblem(ui: &mut egui::Ui, d: f32, color: &Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(d, d), Sense::hover());
    ui.painter()
        .circle_filled(rect.center(), d * 0.5, translucent(*color, 40));
    ui.painter().circle_stroke(
        rect.center(),
        d * 0.5 - 1.0,
        Stroke::new(1.0, translucent(*color, 120)),
    );
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        "✳",
        FontId::proportional(d * 0.42),
        *color,
    );
}

/// The bonded conversation stream with folded earlier exchanges.
fn conversation(
    app: &mut App,
    ui: &mut egui::Ui,
    p: &Palette,
    turns: &[TurnEntry],
    busy: bool,
    time: f32,
    actions: &mut Vec<ChatAction>,
) {
    let user_starts: Vec<usize> = turns
        .iter()
        .enumerate()
        .filter_map(|(i, entry)| matches!(entry.turn, Turn::User { .. }).then_some(i))
        .collect();
    let collapse_from = if user_starts.len() >= FOLD_MIN_USER_TURNS {
        Some(user_starts[user_starts.len() - 2])
    } else {
        None
    };
    if let Some(from) = collapse_from {
        let hidden_exchanges = user_starts.iter().filter(|&&idx| idx < from).count();
        let expanded = app.ask.beta_earlier_expanded;
        let label = if expanded {
            tf!("Earlier exchanges ({}) · Show less", hidden_exchanges)
        } else {
            tf!("Earlier exchanges ({}) · Show all", hidden_exchanges)
        };
        ui.horizontal(|ui| {
            let b = egui::Button::new(RichText::new(label).size(size::XS).color(p.accent))
                .fill(translucent(p.accent, 18))
                .stroke(Stroke::new(1.0, p.accent.gamma_multiply(0.45)))
                .corner_radius(CornerRadius::same(12));
            if ui.add(b).clicked() {
                app.ask.beta_earlier_expanded = !expanded;
            }
        });
    }
    let skip_before = collapse_from.filter(|_| !app.ask.beta_earlier_expanded);
    for (i, entry) in turns.iter().enumerate() {
        if let Some(from) = skip_before
            && i < from
        {
            continue;
        }
        let turn = &entry.turn;
        let id = entry.id.as_str();
        ui.add_space(
            if matches!(
                turn,
                Turn::Tool(_)
                    | Turn::Note(_)
                    | Turn::Thinking { .. }
                    | Turn::Notice(_)
                    | Turn::Sources(_)
            ) {
                5.0
            } else {
                12.0
            },
        );
        match turn {
            Turn::User { text, attachments } => user_bubble(ui, p, id, text, attachments),
            Turn::Note(text) => {
                ui.horizontal_top(|ui| {
                    ui.add_space(44.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(tf!("💭 {}", text.trim()))
                                .size(size::SM)
                                .italics()
                                .color(p.weak),
                        )
                        .wrap(),
                    );
                    if ui_util::id_tag(ui, p, id, None, t!("Copy message ID")) {
                        let short = crate::ask_history::short_id(id);
                        ui_util::toast(
                            ui.ctx(),
                            tf!("Copied message ID: {}", short),
                            ui_util::ToastKind::Success,
                        );
                    }
                });
            }
            Turn::Thinking { text, simulated } => {
                if app.ask.thinking.show_in_chat {
                    let streaming = busy && i + 1 == turns.len();
                    let expanded = app.ask.thinking_expanded.contains(id);
                    if crate::ask::thinking_accordion_ui(
                        ui,
                        p,
                        id,
                        text,
                        *simulated,
                        streaming,
                        expanded,
                        44.0,
                        visible(ui, 720.0),
                    ) {
                        app.ask.toggle_thinking_expanded(id);
                    }
                }
            }
            Turn::Assistant(text) => {
                let streaming = busy && i + 1 == turns.len();
                let verify = turns
                    .iter()
                    .skip(i + 1)
                    .any(|entry| matches!(entry.turn, Turn::Notice(WatchNotice::GroundingWarning { .. })));
                assistant_card(app, ui, p, id, text, streaming, verify, busy, time, actions);
            }
            Turn::Tool(t) => work_row(app, ui, p, i, t, id, actions, busy, time),
            Turn::Notice(notice) => notice_row(ui, p, notice, id, actions, !busy),
            Turn::Sources(sources) => crate::ask::sources_strip_ui(ui, p, sources, 44.0),
        }
    }
    if busy && !app.approval_showing() {
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(44.0);
            breathing_dots(ui, p.accent, time);
            let (line, frac) = app.busy_line();
            ui.label(RichText::new(line).color(p.weak));
            if let Some(f) = frac {
                ui.add(
                    egui::ProgressBar::new(f)
                        .desired_width(160.0)
                        .show_percentage(),
                );
            }
        });
    }
    let status = app.ask.status.clone();
    let status_id = app.ask.status_id.clone();
    if let Some((msg, err)) = status {
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(crate::ai_security::redact_secrets(&msg)).color(if err {
                    p.warn
                } else {
                    p.good
                }),
            );
            if err
                && let Some(id) = &status_id
                && ui_util::id_tag(ui, p, id, None, t!("Copy message ID"))
            {
                let short = crate::ask_history::short_id(id);
                ui_util::toast(
                    ui.ctx(),
                    tf!("Copied message ID: {}", short),
                    ui_util::ToastKind::Success,
                );
            }
        });
    }
    if !busy
        && app.ask.followups_enabled
        && (!app.ask.followups.is_empty() || app.ask.followups_rx.is_some())
    {
        crate::ask::followups_strip_ui(
            ui,
            p,
            &app.ask.followups,
            app.ask.followups_rx.is_some(),
            44.0,
            visible(ui, 720.0),
            true,
            actions,
        );
    }
}

/// Right-aligned asymmetric user bubble with attachment chips.
fn user_bubble(
    ui: &mut egui::Ui,
    p: &Palette,
    id: &str,
    text: &str,
    attachments: &[AttachmentMeta],
) {
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        egui::Frame::new()
            .fill(p.accent.gamma_multiply(0.16))
            .stroke(Stroke::new(1.0, p.accent.gamma_multiply(0.42)))
            .corner_radius(CornerRadius {
                nw: 18,
                ne: 6,
                sw: 18,
                se: 18,
            })
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_max_width(visible(ui, 620.0));
                ui.with_layout(Layout::top_down(Align::Max), |ui| {
                    ui.label(text);
                    if !attachments.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            for att in attachments {
                                let chip = format!(
                                    "{} {} · {}",
                                    att.kind.icon(),
                                    truncate(&att.name, 28),
                                    ask_media::human_size(att.bytes)
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(chip).size(size::XS).color(p.weak),
                                    )
                                    .sense(Sense::hover()),
                                )
                                .on_hover_text(&att.mime);
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        if ui_util::id_tag(ui, p, id, None, t!("Copy message ID")) {
                            let short = crate::ask_history::short_id(id);
                            ui_util::toast(
                                ui.ctx(),
                                tf!("Copied message ID: {}", short),
                                ui_util::ToastKind::Success,
                            );
                        }
                    });
                });
            });
    });
}

/// Assistant reply card: emblem badge, markdown body, streaming dots, copy and verify actions.
#[allow(clippy::too_many_arguments)]
fn assistant_card(
    app: &mut App,
    ui: &mut egui::Ui,
    p: &Palette,
    id: &str,
    text: &str,
    streaming: bool,
    verify: bool,
    busy: bool,
    time: f32,
    actions: &mut Vec<ChatAction>,
) {
    ui.horizontal_top(|ui| {
        emblem(ui, 28.0, &p.accent);
        egui::Frame::new()
            .fill(translucent(p.surface, 222))
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius {
                nw: 6,
                ne: 16,
                sw: 16,
                se: 16,
            })
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                let card_w = visible(ui, 720.0);
                ui.set_width(card_w);
                ui.vertical(|ui| {
                    crate::ask_rich::render_assistant_markdown(
                        app, ui, text, streaming, actions,
                    );
                    if streaming {
                        ui.add_space(4.0);
                        breathing_dots(ui, p.accent, time);
                    } else {
                        ui.add_space(2.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("✓").size(size::XS).color(p.good));
                            if ui
                                .small_btn("📋")
                                .on_hover_text(t!("Copy answer"))
                                .clicked()
                            {
                                let no_think = crate::ai_thinking::strip_simulated_thinking(text);
                                let clean =
                                    crate::ask_rich::strip_followups_for_display(&no_think, false);
                                ui.ctx().copy_text(clean.to_string());
                            }
                            if verify {
                                let b = egui::Button::new(
                                    RichText::new(t!("🔎 Verify with tools")).size(size::XS),
                                )
                                .fill(translucent(p.warn, 18))
                                .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.5)))
                                .corner_radius(CornerRadius::same(10));
                                if ui.add_enabled(!busy, b).clicked() {
                                    actions.push(ChatAction::Notice(NoticeAction::Verify));
                                }
                            }
                            if ui_util::id_tag(ui, p, id, None, t!("Copy message ID")) {
                                let short = crate::ask_history::short_id(id);
                                ui_util::toast(
                                    ui.ctx(),
                                    tf!("Copied message ID: {}", short),
                                    ui_util::ToastKind::Success,
                                );
                            }
                        });
                    }
                });
            });
    });
}

/// One structured lifecycle work row for a tool call.
#[allow(clippy::too_many_arguments)]
fn work_row(
    app: &mut App,
    ui: &mut egui::Ui,
    p: &Palette,
    i: usize,
    t: &ToolTurn,
    id: &str,
    actions: &mut Vec<ChatAction>,
    _busy: bool,
    time: f32,
) {
    let tone = match &t.state {
        ToolState::Running | ToolState::Asking(..) => p.accent,
        ToolState::Done(_) => p.good,
        ToolState::Failed(_) => p.warn,
    };
    ui.horizontal(|ui| {
        ui.add_space(44.0);
        egui::Frame::new()
            .fill(translucent(p.surface, 225))
            .stroke(Stroke::new(1.0, tone.gamma_multiply(0.45)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.set_width(visible(ui, 700.0));
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                        ui.painter()
                            .circle_filled(rect.center(), 13.0, translucent(tone, 38));
                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            &t.icon,
                            FontId::proportional(14.0),
                            tone,
                        );
                        ui.label(semibold(t!(&t.label), size::BODY));
                        match &t.state {
                            ToolState::Running => {
                                status_dot(ui, tone, true, time);
                                ui.spinner();
                            }
                            ToolState::Done(c) | ToolState::Failed(c) => {
                                let color = if matches!(t.state, ToolState::Failed(_)) {
                                    p.warn
                                } else {
                                    p.weak
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&c.summary).size(size::SM).color(color),
                                    )
                                    .truncate(),
                                );
                            }
                            ToolState::Asking(..) => {
                                badge(ui, t!("Approval"), tone);
                            }
                        }
                        if ui_util::id_tag(ui, p, id, None, t!("Copy message ID")) {
                            let short = crate::ask_history::short_id(id);
                            ui_util::toast(
                                ui.ctx(),
                                tf!("Copied message ID: {}", short),
                                ui_util::ToastKind::Success,
                            );
                        }
                    });
                    match &t.state {
                        ToolState::Asking(question, _) => {
                            ui.add(
                                egui::Label::new(RichText::new(question).size(size::BODY)).wrap(),
                            );
                            ui.horizontal_wrapped(|ui| {
                                if ui
                                    .add(ui_util::primary_button(ui, t!("✔ Approve"), 13.5))
                                    .clicked()
                                {
                                    actions.push(ChatAction::Answer(i, true));
                                }
                                if ui.button(t!("✖ Deny")).clicked() {
                                    actions.push(ChatAction::Answer(i, false));
                                }
                                ui.label(
                                    RichText::new(t!(
                                        "Settings → AI assistant can allow plan saves and result logs without asking."
                                    ))
                                    .size(size::XS)
                                    .color(p.weak),
                                );
                            });
                        }
                        ToolState::Done(c) | ToolState::Failed(c) => {
                            card_body(app, ui, p, i, c, actions);
                        }
                        ToolState::Running => {}
                    }
                });
            });
    });
}

fn card_body(
    app: &mut App,
    ui: &mut egui::Ui,
    p: &Palette,
    i: usize,
    c: &Card,
    actions: &mut Vec<ChatAction>,
) {
    let _ = p;
    if !c.visual.is_empty() {
        egui::CollapsingHeader::new(t!("Result"))
            .default_open(true)
            .id_salt(("beta_tool_visual", i))
            .show(ui, |ui| {
                app.card_visual(ui, &c.visual, actions);
            });
    }
    let undo = c.undo.filter(|u| *u < app.agent.undo.len());
    if !c.open.is_empty() || undo.is_some() {
        ui.horizontal_wrapped(|ui| {
            for at in &c.open {
                if ui.small_btn(at.label()).clicked() {
                    actions.push(ChatAction::Open(at.clone()));
                }
            }
            if let Some(u) = undo
                && ui
                    .small_btn(t!("↶ Undo"))
                    .on_hover_text(t!(
                        "Put back the plan and Race sim as they were before this step (and every later step)"
                    ))
                    .clicked()
            {
                actions.push(ChatAction::Undo(u));
            }
        });
    }
}

/// A structured watchdog notice work row with localized actions.
fn notice_row(
    ui: &mut egui::Ui,
    p: &Palette,
    notice: &WatchNotice,
    id: &str,
    actions: &mut Vec<ChatAction>,
    enabled: bool,
) {
    let view = crate::ask::notice_view(notice);
    let tone = match notice {
        WatchNotice::Slow { .. }
        | WatchNotice::LoopStopped { .. }
        | WatchNotice::ToolLoopBlocked { .. } => p.accent,
        WatchNotice::ApiError { .. } => p.bad,
        _ => p.warn,
    };
    let badge_label = if matches!(notice, WatchNotice::ApiError { .. }) {
        t!("Error")
    } else {
        t!("Watchdog")
    };
    ui.horizontal(|ui| {
        ui.add_space(44.0);
        egui::Frame::new()
            .fill(tone.gamma_multiply(0.08))
            .stroke(Stroke::new(1.0, tone.gamma_multiply(0.45)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.set_width(visible(ui, 700.0));
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        badge(ui, badge_label, tone);
                        ui.add(
                            egui::Label::new(RichText::new(&view.title).size(size::BODY)).wrap(),
                        );
                        if ui_util::id_tag(ui, p, id, None, t!("Copy message ID")) {
                            let short = crate::ask_history::short_id(id);
                            ui_util::toast(
                                ui.ctx(),
                                tf!("Copied message ID: {}", short),
                                ui_util::ToastKind::Success,
                            );
                        }
                    });
                    for line in &view.lines {
                        ui.add(
                            egui::Label::new(RichText::new(line).size(size::SM).color(p.weak))
                                .wrap(),
                        );
                    }
                    if view.show_retry || view.show_continue || view.show_verify {
                        ui.horizontal_wrapped(|ui| {
                            if view.show_retry
                                && ui
                                    .add_enabled(enabled, egui::Button::new(t!("↻ Retry")))
                                    .clicked()
                            {
                                actions.push(ChatAction::Notice(NoticeAction::Retry));
                            }
                            if view.show_continue
                                && ui
                                    .add_enabled(
                                        enabled,
                                        egui::Button::new(t!("▶ Continue cleanly")),
                                    )
                                    .clicked()
                            {
                                actions.push(ChatAction::Notice(NoticeAction::ContinueCleanly));
                            }
                            if view.show_verify
                                && ui
                                    .add_enabled(
                                        enabled,
                                        egui::Button::new(t!("🔍 Verify with tools")),
                                    )
                                    .clicked()
                            {
                                actions.push(ChatAction::Notice(NoticeAction::Verify));
                            }
                        });
                    }
                });
            });
    });
}

/// The left history rail: + New chat capsule CTA, Message history, and backend footer.
fn history_rail(app: &mut App, ui: &mut egui::Ui, p: &Palette, busy: bool) {
    let threads = crate::ask_history::list_threads();

    egui::Panel::bottom("ask_beta_rail_footer")
        .resizable(false)
        .frame(egui::Frame::new().outer_margin(Margin {
            left: 0,
            right: 0,
            top: 6,
            bottom: 0,
        }))
        .show(ui, |ui| {
            let (posture, all_on) = app.ask.security_posture();
            egui::Frame::new()
                .fill(translucent(p.surface, 225))
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(semibold(backend_heading(app.ask.backend), size::SM));
                    ui.label(
                        RichText::new(app.active_model_name())
                            .size(size::XS)
                            .color(p.weak),
                    );
                    let tone = if all_on { p.good } else { p.warn };
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("🛡 {posture}")).size(11.0).color(tone),
                            )
                            .frame(false),
                        )
                        .on_hover_text(t!(
                            "Privacy & security: what this backend does with your data"
                        ))
                        .clicked()
                    {
                        app.open_settings(crate::settings_page::SettingsPage::Ai);
                    }
                    if ui.small_btn(t!("⚙ Settings")).clicked() {
                        app.open_settings(crate::settings_page::SettingsPage::Ai);
                    }
                });
        });

    let new_chat = egui::Button::new(
        RichText::new(t!("✨ + New chat"))
            .strong()
            .color(p.on_accent),
    )
    .fill(p.accent)
    .corner_radius(CornerRadius::same(19))
    .min_size(vec2(ui.available_width(), 38.0));
    if ui
        .add_enabled(!busy, new_chat)
        .on_hover_text(t!("Start a new chat (Ctrl+N)"))
        .clicked()
    {
        app.start_new_chat();
    }
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(t!("Message history"))
                .size(size::XS)
                .color(p.weak),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let _ = badge(ui, threads.len().to_string(), p.accent);
        });
    });
    if !threads.is_empty() {
        ui.add_space(6.0);
        let filter = &mut app.ask.history_filter;
        egui::Frame::new()
            .fill(translucent(p.input, 210))
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(8, 3))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let clear_w = if filter.trim().is_empty() { 0.0 } else { 22.0 };
                    let edit_w = (ui.available_width() - clear_w).max(40.0);
                    ui.add(
                        egui::TextEdit::singleline(filter)
                            .hint_text(t!("Filter chats"))
                            .frame(egui::Frame::new())
                            .desired_width(edit_w),
                    );
                    if !filter.trim().is_empty()
                        && ui
                            .add(
                                egui::Button::new(RichText::new("✕").size(size::XS).color(p.weak))
                                    .frame(false)
                                    .min_size(vec2(20.0, 20.0)),
                            )
                            .on_hover_text(t!("Clear search"))
                            .clicked()
                    {
                        filter.clear();
                    }
                });
            });
    }
    ui.add_space(6.0);
    let list_h = (ui.available_height() - 6.0).max(80.0);
    egui::ScrollArea::vertical()
        .id_salt("beta_history_rail_scroll")
        .max_height(list_h)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if threads.is_empty() {
                ui.label(
                    RichText::new(t!(
                        "No saved chats yet. Answers are saved here automatically."
                    ))
                    .size(size::XS)
                    .color(p.weak),
                );
            } else {
                let needle = app.ask.history_filter.trim().to_lowercase();
                let active_id = app.ask.history_id.clone();
                let mut open: Option<String> = None;
                let mut remove: Option<String> = None;
                let mut shown = 0usize;
                for item in &threads {
                    if !needle.is_empty()
                        && !item.title.to_lowercase().contains(&needle)
                        && !item.preview.to_lowercase().contains(&needle)
                    {
                        continue;
                    }
                    shown += 1;
                    thread_row(
                        ui,
                        p,
                        item,
                        active_id.as_deref(),
                        busy,
                        &mut open,
                        &mut remove,
                    );
                }
                if shown == 0 && !needle.is_empty() {
                    ui.label(
                        RichText::new(t!("No chats match the filter."))
                            .size(size::XS)
                            .color(p.weak),
                    );
                }
                if let Some(id) = open {
                    app.open_history_thread(&id);
                }
                if let Some(id) = remove {
                    crate::ask_history::delete_thread(&id);
                    if app.ask.history_id.as_deref() == Some(id.as_str()) {
                        app.ask.history_id = None;
                        app.ask.history_title = None;
                    }
                }
            }
            if !app.ask.activity.is_empty() {
                ui.add_space(6.0);
                egui::CollapsingHeader::new(tf!("Lookups ({})", app.ask.activity.len()))
                    .id_salt("beta_lookups")
                    .show(ui, |ui| {
                        for a in &app.ask.activity {
                            ui.label(
                                RichText::new(truncate(&crate::ai_security::redact_secrets(a), 90))
                                    .size(size::XS)
                                    .monospace()
                                    .color(p.weak),
                            );
                        }
                    });
            }
        });
}

/// One full-row clickable two-line thread card in the history rail.
fn thread_row(
    ui: &mut egui::Ui,
    p: &Palette,
    item: &crate::ask_history::ThreadSummary,
    active_id: Option<&str>,
    busy: bool,
    open: &mut Option<String>,
    remove: &mut Option<String>,
) {
    let active = active_id == Some(item.id.as_str());
    let sense = if busy { Sense::hover() } else { Sense::click() };
    let row_w = ui.available_width();
    let card_rect = Rect::from_min_size(ui.cursor().min, vec2(row_w, HISTORY_ROW_H));
    ui.allocate_rect(card_rect, Sense::hover());
    let open_resp = ui.interact(
        card_rect,
        ui.make_persistent_id(("beta_history_thread", item.id.as_str())),
        sense,
    );
    let content = card_rect.shrink2(vec2(10.0, 6.0));
    let line1 = Rect::from_min_max(
        content.min,
        Pos2::new(content.right(), content.top() + 22.0),
    );
    let line2 = Rect::from_min_max(Pos2::new(content.left(), line1.bottom() + 2.0), content.max);
    let delete_w = 20.0;
    let delete_rect = Rect::from_min_max(
        Pos2::new(line1.right() - delete_w, line1.top()),
        Pos2::new(line1.right(), line1.bottom()),
    );
    let del_resp = ui
        .interact(
            delete_rect,
            ui.make_persistent_id(("beta_history_delete", item.id.as_str())),
            sense,
        )
        .on_hover_text(t!("Delete this chat"));
    let hovered = open_resp.hovered() || del_resp.hovered();
    let tint = if ui.visuals().dark_mode {
        theme::SELECTION_TINT.0
    } else {
        theme::SELECTION_TINT.1
    };
    let fill = if active {
        p.accent.gamma_multiply(tint)
    } else if hovered {
        translucent(p.hover, 180)
    } else {
        Color32::TRANSPARENT
    };
    if ui.is_rect_visible(card_rect) {
        let painter = ui.painter();
        painter.rect_filled(card_rect, CornerRadius::same(10), fill);
        if active {
            let bar = Rect::from_min_size(
                Pos2::new(card_rect.left() + 1.0, card_rect.top() + 7.0),
                vec2(3.0, card_rect.height() - 14.0),
            );
            painter.rect_filled(bar, CornerRadius::same(2), p.accent);
        }
    }
    let title_color = if active {
        theme::on_selection(*p, ui.visuals().dark_mode)
    } else {
        p.text
    };
    let icon_rect = Rect::from_min_size(
        Pos2::new(line1.left(), line1.center().y - 10.0),
        vec2(18.0, 20.0),
    );
    if ui.is_rect_visible(icon_rect) {
        ui.painter().text(
            icon_rect.center(),
            Align2::CENTER_CENTER,
            backend_icon(&item.backend),
            FontId::proportional(size::SM),
            title_color,
        );
    }
    let title_rect = Rect::from_min_max(
        Pos2::new(line1.left() + 20.0, line1.top()),
        Pos2::new(line1.right() - delete_w - 4.0, line1.bottom()),
    );
    ui_util::paint_text_elided(
        ui.painter(),
        title_rect,
        &item.title,
        FontId::proportional(size::SM),
        title_color,
    );
    if hovered && ui.is_rect_visible(delete_rect) {
        ui.painter().text(
            delete_rect.center(),
            Align2::CENTER_CENTER,
            "✕",
            FontId::proportional(size::XS),
            p.bad,
        );
    }
    let sub = if item.preview.trim().is_empty() {
        item.model.as_str()
    } else {
        item.preview.as_str()
    };
    let ts = age_text(item.updated_at);
    let ts_galley = ui
        .painter()
        .layout_no_wrap(ts, FontId::proportional(size::XS), p.weak);
    let ts_w = ts_galley.size().x;
    let preview_rect = Rect::from_min_max(
        line2.min,
        Pos2::new((line2.right() - ts_w - 8.0).max(line2.left() + 10.0), line2.bottom()),
    );
    ui_util::paint_text_elided(
        ui.painter(),
        preview_rect,
        sub,
        FontId::proportional(size::XS),
        p.weak,
    );
    let x = line2.right() - ts_w;
    let y = line2.center().y - ts_galley.size().y / 2.0;
    ui.painter()
        .galley(Pos2::new(x, y), ts_galley, p.weak);
    if !busy && open_resp.hovered() && !del_resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let pointer_on_delete = open_resp
        .interact_pointer_pos()
        .or(del_resp.interact_pointer_pos())
        .is_some_and(|pos| delete_rect.contains(pos));
    if !busy && del_resp.clicked() {
        *remove = Some(item.id.clone());
    } else if !busy && open_resp.clicked() && !pointer_on_delete {
        *open = Some(item.id.clone());
    } else if !busy && open_resp.clicked() && pointer_on_delete {
        *remove = Some(item.id.clone());
    }
    let _ = open_resp.on_hover_ui(|ui| {
        ui.set_max_width(280.0);
        ui.label(semibold(&item.title, size::SM));
        ui.label(
            RichText::new(format!(
                "{} · {}",
                backend_heading(Backend::from_key(&item.backend)),
                item.model
            ))
            .size(size::XS)
            .color(p.weak),
        );
        ui.label(
            RichText::new(format!(
                "{}: {}",
                t!("Conversation ID"),
                item.id
            ))
            .size(size::XS)
            .monospace()
            .color(p.weak),
        );
        ui.label(
            RichText::new(format!("{} {}", t!("Updated"), age_text(item.updated_at)))
                .size(size::XS)
                .color(p.weak),
        );
        if !item.preview.trim().is_empty() {
            ui.label(
                RichText::new(truncate(&item.preview, 160))
                    .size(size::XS)
                    .color(p.weak),
            );
        }
    });
}

/// The floating glass-capsule composer at the bottom of the Beta tab.
fn composer(
    app: &mut App,
    ui: &mut egui::Ui,
    p: &Palette,
    caps: &ask_media::ModelCapabilities,
    busy: bool,
) {
    let mut remove_index: Option<usize> = None;
    if !app.ask.attachments.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for (i, att) in app.ask.attachments.iter().enumerate() {
                egui::Frame::new()
                    .fill(translucent(p.surface, 230))
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if let Some(texture) = &att.texture {
                                ui.add(
                                    egui::Image::new((texture.id(), vec2(28.0, 28.0)))
                                        .corner_radius(CornerRadius::same(6)),
                                );
                            } else {
                                ui.label(RichText::new(att.meta.kind.icon()).size(17.0));
                            }
                            ui.label(RichText::new(truncate(&att.meta.name, 20)).size(size::SM));
                            ui.label(
                                RichText::new(ask_media::human_size(att.meta.bytes))
                                    .size(size::XS)
                                    .color(p.weak),
                            );
                            if ui
                                .small_btn("✕")
                                .on_hover_text(t!("Remove attachment"))
                                .clicked()
                            {
                                remove_index = Some(i);
                            }
                        });
                    });
            }
        });
        ui.add_space(4.0);
    }
    if let Some(i) = remove_index
        && i < app.ask.attachments.len()
    {
        app.ask.attachments.remove(i);
    }
    if let Some(err) = &app.ask.attach_error {
        ui.label(RichText::new(err).size(12.5).color(p.warn));
        ui.add_space(4.0);
    }
    if app.ask.backend == Backend::OpenCode
        && crate::ask_opencode::model_trains_on_data(&app.ask.oc.model)
    {
        ui.label(
            RichText::new(t!(
                "⚠ This model's provider may log or train on what you send: don't paste personal data."
            ))
            .size(12.5)
            .color(p.warn),
        );
        ui.add_space(4.0);
    }

    let avail = ui.available_width();
    let capsule_w = avail.min(780.0);
    let side = ((avail - capsule_w) / 2.0).max(0.0);
    ui.horizontal(|ui| {
        ui.add_space(side);
        ui.vertical(|ui| {
            ui.set_width(capsule_w);
            let caps_note = t!(caps.note);
            let model_name = app.active_model_name();
            let extensions = ask_media::supported_extensions(app.ask.backend, caps)
                .iter()
                .map(|ext| format!(".{ext}"))
                .collect::<Vec<_>>()
                .join(", ");
            let pill_tip = if caps.any_media() {
                tf!("{}: {} — accepts {}", model_name, caps_note, extensions)
            } else {
                tf!("{}: {} — text only", model_name, caps_note)
            };
            let pill_color = if caps.any_media() { p.accent } else { p.weak };
            let pill_fill = if caps.any_media() {
                p.accent.gamma_multiply(0.12)
            } else {
                translucent(p.surface, 210)
            };
            let pill_border = if caps.any_media() {
                p.accent.gamma_multiply(0.45)
            } else {
                p.border
            };
            let pill_icons: Vec<ComposerIcon> = if caps.any_media() {
                let mut icons = Vec::new();
                if caps.images {
                    icons.push(ComposerIcon::Camera);
                }
                if caps.video {
                    icons.push(ComposerIcon::Clapper);
                }
                if caps.documents {
                    icons.push(ComposerIcon::Document);
                }
                icons
            } else {
                vec![ComposerIcon::TextOnly]
            };
            let mut submitted = false;
            let mut focused = false;
            let mut edit_rect: Option<Rect> = None;
            let response = egui::Frame::new()
                .fill(translucent(p.surface, 238))
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(22))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    let pill_label = (!caps.any_media()).then(|| {
                        ui.painter().layout_no_wrap(
                            t!("Text only").to_string(),
                            FontId::proportional(size::SM),
                            pill_color,
                        )
                    });
                    let pill_w = if caps.any_media() {
                        COMPOSER_PILL_PAD * 2.0
                            + pill_icons.len() as f32 * COMPOSER_ICON_SLOT
                            + (pill_icons.len().saturating_sub(1)) as f32 * COMPOSER_ICON_GAP
                    } else {
                        COMPOSER_PILL_PAD * 2.0
                            + COMPOSER_ICON_SLOT
                            + COMPOSER_ICON_GAP
                            + pill_label.as_ref().map_or(0.0, |g| g.size().x)
                    };
                    let cluster_w = pill_w
                        + if caps.any_media() {
                            COMPOSER_GAP + COMPOSER_CTRL_H
                        } else {
                            0.0
                        }
                        + COMPOSER_GAP
                        + COMPOSER_CTRL_H;
                    let editor_w = (ui.available_width()
                        - COMPOSER_PROMPT_W
                        - COMPOSER_GAP
                        - cluster_w)
                        .max(120.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(COMPOSER_PROMPT_W);
                        let edit = ui.add(
                            egui::TextEdit::multiline(&mut app.ask.input)
                                .hint_text(t!(
                                    "Ask about your account, or ask it to plan and simulate a career…  (Enter to send, Shift+Enter for a new line)"
                                ))
                                .desired_width(editor_w)
                                .min_size(vec2(editor_w, COMPOSER_CTRL_H))
                                .desired_rows(1)
                                .frame(egui::Frame::new()),
                        );
                        focused = edit.has_focus();
                        edit_rect = Some(edit.rect);
                        let enter = focused
                            && ui.input(|i| {
                                i.key_pressed(egui::Key::Enter) && !i.modifiers.shift
                            });
                        ui.add_space(COMPOSER_GAP);
                        let row_h = edit.rect.height().max(COMPOSER_CTRL_H);
                        ui.allocate_ui_with_layout(
                            vec2(cluster_w, row_h),
                            Layout::left_to_right(Align::Center).with_cross_align(Align::Max),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                let (pill_rect, pill_resp) = ui.allocate_exact_size(
                                    vec2(pill_w, COMPOSER_CTRL_H),
                                    Sense::hover(),
                                );
                                if ui.is_rect_visible(pill_rect) {
                                    let painter = ui.painter();
                                    painter.rect(
                                        pill_rect,
                                        CornerRadius::same(18),
                                        pill_fill,
                                        Stroke::new(1.0, pill_border),
                                        egui::StrokeKind::Inside,
                                    );
                                    if caps.any_media() {
                                        let mut x = pill_rect.left() + COMPOSER_PILL_PAD;
                                        for icon in pill_icons {
                                            let center = Pos2::new(
                                                x + COMPOSER_ICON_SLOT / 2.0,
                                                pill_rect.center().y,
                                            );
                                            paint_composer_icon(
                                                painter, center, 18.0, icon, pill_color,
                                            );
                                            x += COMPOSER_ICON_SLOT + COMPOSER_ICON_GAP;
                                        }
                                    } else {
                                        let icon_center = Pos2::new(
                                            pill_rect.left()
                                                + COMPOSER_PILL_PAD
                                                + COMPOSER_ICON_SLOT / 2.0,
                                            pill_rect.center().y,
                                        );
                                        paint_composer_icon(
                                            painter,
                                            icon_center,
                                            18.0,
                                            ComposerIcon::TextOnly,
                                            pill_color,
                                        );
                                        if let Some(galley) = &pill_label {
                                            let x = pill_rect.left()
                                                + COMPOSER_PILL_PAD
                                                + COMPOSER_ICON_SLOT
                                                + COMPOSER_ICON_GAP;
                                            let y = pill_rect.center().y - galley.size().y / 2.0;
                                            painter.galley(
                                                Pos2::new(x, y),
                                                galley.clone(),
                                                pill_color,
                                            );
                                        }
                                    }
                                }
                                let _ = pill_resp.on_hover_text(pill_tip);
                                if caps.any_media() {
                                    ui.add_space(COMPOSER_GAP);
                                    let can_attach = !busy
                                        && app.ask.attach_rx.is_none()
                                        && app.ask.attachments.len() < ask_media::MAX_ATTACHMENTS;
                                    let attach = composer_icon_button(
                                        ui,
                                        can_attach,
                                        ComposerIcon::Paperclip,
                                        p,
                                    );
                                    if attach
                                        .on_hover_text(t!("Attach images, videos or documents"))
                                        .clicked()
                                    {
                                        let ctx = ui.ctx().clone();
                                        app.start_attach_pick(&ctx, caps);
                                    }
                                }
                                ui.add_space(COMPOSER_GAP);
                                let can_send = !app.ask.input.trim().is_empty();
                                let action =
                                    composer_action_button(ui, p, busy, can_send);
                                if busy {
                                    if action
                                        .on_hover_text(t!(
                                            "Stop the answer and any simulation it started"
                                        ))
                                        .clicked()
                                    {
                                        let ctx = ui.ctx().clone();
                                        app.stop_answer(&ctx);
                                    }
                                } else if (action.clicked() || enter) && can_send {
                                    submitted = true;
                                }
                            },
                        );
                    });
                });
            if focused {
                ui.painter().rect_stroke(
                    response.response.rect,
                    CornerRadius::same(22),
                    Stroke::new(1.5, p.accent.gamma_multiply(0.55)),
                    egui::StrokeKind::Inside,
                );
            }
            if let Some(edit_rect) = edit_rect {
                let line_h = ui
                    .painter()
                    .layout_no_wrap(
                        "Ag".to_string(),
                        FontId::proportional(size::BODY),
                        p.text,
                    )
                    .size()
                    .y;
                let y = if edit_rect.height() > COMPOSER_CTRL_H + 0.5 {
                    edit_rect.top() + line_h / 2.0
                } else {
                    edit_rect.center().y
                };
                paint_composer_icon(
                    ui.painter(),
                    Pos2::new(edit_rect.left() - COMPOSER_PROMPT_W / 2.0, y),
                    16.0,
                    ComposerIcon::Chevron,
                    p.weak,
                );
            }
            if submitted {
                let q = app.ask.input.trim().to_string();
                app.ask.input.clear();
                let ctx = ui.ctx().clone();
                app.submit_question(&ctx, q);
            }
        });
    });
}

/// The vector icons the Beta composer draws itself, avoiding emoji font baseline drift.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ComposerIcon {
    Camera,
    Clapper,
    Document,
    TextOnly,
    Paperclip,
    Send,
    Stop,
    Chevron,
}

/// Paints one composer vector icon centred on `center`, roughly `size` points across.
fn paint_composer_icon(
    painter: &egui::Painter,
    center: Pos2,
    size: f32,
    icon: ComposerIcon,
    color: Color32,
) {
    let r = size * 0.5;
    let stroke = Stroke::new(1.5, color);
    match icon {
        ComposerIcon::Camera => {
            let body = Rect::from_center_size(
                Pos2::new(center.x, center.y + r * 0.18),
                vec2(r * 1.62, r * 1.10),
            );
            painter.rect_stroke(
                body,
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            let bump = Rect::from_min_size(
                Pos2::new(center.x - r * 0.42, body.top() - r * 0.26),
                vec2(r * 0.64, r * 0.26),
            );
            painter.rect_filled(bump, CornerRadius::same(1), color);
            painter.circle_stroke(
                Pos2::new(center.x, body.center().y),
                r * 0.36,
                Stroke::new(1.4, color),
            );
        }
        ComposerIcon::Clapper => {
            let body = Rect::from_min_size(
                Pos2::new(center.x - r * 0.78, center.y - r * 0.12),
                vec2(r * 1.56, r * 0.86),
            );
            painter.rect_stroke(
                body,
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            let top = vec![
                Pos2::new(center.x - r * 0.78, center.y - r * 0.26),
                Pos2::new(center.x - r * 0.58, center.y - r * 0.64),
                Pos2::new(center.x + r * 0.88, center.y - r * 0.64),
                Pos2::new(center.x + r * 0.70, center.y - r * 0.26),
            ];
            painter.add(egui::Shape::convex_polygon(top, color, Stroke::NONE));
            let play = vec![
                Pos2::new(center.x - r * 0.18, body.center().y - r * 0.22),
                Pos2::new(center.x + r * 0.28, body.center().y),
                Pos2::new(center.x - r * 0.18, body.center().y + r * 0.22),
            ];
            painter.add(egui::Shape::convex_polygon(play, color, Stroke::NONE));
        }
        ComposerIcon::Document => {
            let left = center.x - r * 0.62;
            let top = center.y - r * 0.82;
            let w = r * 1.24;
            let h = r * 1.64;
            let fold = r * 0.42;
            let pts = vec![
                Pos2::new(left, top),
                Pos2::new(left + w - fold, top),
                Pos2::new(left + w, top + fold),
                Pos2::new(left + w, top + h),
                Pos2::new(left, top + h),
            ];
            painter.add(egui::Shape::closed_line(pts, stroke));
            painter.line_segment(
                [
                    Pos2::new(left + w - fold, top),
                    Pos2::new(left + w - fold, top + fold),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(left + w - fold, top + fold),
                    Pos2::new(left + w, top + fold),
                ],
                stroke,
            );
            for i in 0..2 {
                let y = top + h * 0.58 + i as f32 * r * 0.32;
                painter.line_segment(
                    [
                        Pos2::new(left + r * 0.26, y),
                        Pos2::new(left + w - r * 0.26, y),
                    ],
                    Stroke::new(1.2, color),
                );
            }
        }
        ComposerIcon::TextOnly => {
            for (dy, half) in [(-0.42f32, 0.62f32), (0.0, 0.62), (0.42, 0.40)] {
                let y = center.y + dy * r;
                painter.line_segment(
                    [
                        Pos2::new(center.x - half * r, y),
                        Pos2::new(center.x + half * r, y),
                    ],
                    stroke,
                );
            }
        }
        ComposerIcon::Paperclip => {
            let pts: Vec<Pos2> = [
                (0.50, -0.45),
                (0.50, 0.42),
                (0.38, 0.64),
                (0.14, 0.72),
                (-0.12, 0.64),
                (-0.30, 0.40),
                (-0.30, -0.34),
                (-0.20, -0.58),
                (0.02, -0.66),
                (0.24, -0.54),
                (0.34, -0.28),
                (0.34, 0.30),
                (0.22, 0.48),
                (0.04, 0.50),
                (-0.10, 0.36),
                (-0.10, -0.16),
            ]
            .into_iter()
            .map(|(x, y)| Pos2::new(center.x + x * r, center.y + y * r))
            .collect();
            painter.add(egui::Shape::line(pts, Stroke::new(1.5, color)));
        }
        ComposerIcon::Send => {
            let pts = vec![
                Pos2::new(center.x - r * 0.56, center.y - r * 0.70),
                Pos2::new(center.x + r * 0.72, center.y),
                Pos2::new(center.x - r * 0.56, center.y + r * 0.70),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        ComposerIcon::Stop => {
            painter.rect_filled(
                Rect::from_center_size(center, vec2(r * 1.05, r * 1.05)),
                CornerRadius::same(2),
                color,
            );
        }
        ComposerIcon::Chevron => {
            let stroke = Stroke::new(1.8, color);
            painter.line_segment(
                [
                    Pos2::new(center.x - r * 0.34, center.y - r * 0.62),
                    Pos2::new(center.x + r * 0.34, center.y),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(center.x + r * 0.34, center.y),
                    Pos2::new(center.x - r * 0.34, center.y + r * 0.62),
                ],
                stroke,
            );
        }
    }
}

/// A 36 px circular composer control (attach) with themed hover and disabled states.
fn composer_icon_button(
    ui: &mut egui::Ui,
    enabled: bool,
    icon: ComposerIcon,
    p: &Palette,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(COMPOSER_CTRL_H, COMPOSER_CTRL_H), sense);
    let hovered = enabled && resp.hovered();
    let fill = if !enabled {
        translucent(p.raised, 140)
    } else if hovered {
        p.hover
    } else {
        p.raised
    };
    let color = if !enabled {
        p.weak.gamma_multiply(0.55)
    } else if hovered {
        p.accent_strong
    } else {
        p.text
    };
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(18),
            fill,
            Stroke::new(1.0, p.border),
            egui::StrokeKind::Inside,
        );
        paint_composer_icon(painter, rect.center(), 17.0, icon, color);
    }
    resp
}

/// The 36 px circular send/stop action button.
fn composer_action_button(
    ui: &mut egui::Ui,
    p: &Palette,
    busy: bool,
    can_send: bool,
) -> egui::Response {
    let (rect, resp) =
        ui.allocate_exact_size(vec2(COMPOSER_CTRL_H, COMPOSER_CTRL_H), Sense::click());
    if ui.is_rect_visible(rect) {
        let hovered = resp.hovered();
        let (fill, stroke, color, icon) = if busy {
            (
                if hovered {
                    p.warn.gamma_multiply(0.9)
                } else {
                    p.warn
                },
                Stroke::new(1.0, p.warn.gamma_multiply(0.6)),
                p.on_accent,
                ComposerIcon::Stop,
            )
        } else if can_send {
            (
                if hovered { p.accent_strong } else { p.accent },
                Stroke::new(1.0, p.accent.gamma_multiply(0.4)),
                p.on_accent,
                ComposerIcon::Send,
            )
        } else {
            (
                p.weak.gamma_multiply(0.6),
                Stroke::new(1.0, p.accent.gamma_multiply(0.4)),
                p.on_accent,
                ComposerIcon::Send,
            )
        };
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(18),
            fill,
            stroke,
            egui::StrokeKind::Inside,
        );
        paint_composer_icon(painter, rect.center(), 17.0, icon, color);
    }
    resp
}

fn visible(ui: &egui::Ui, max: f32) -> f32 {
    (ui.clip_rect().right() - ui.cursor().min.x - 14.0).clamp(160.0, max)
}

fn translucent(c: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

fn backend_icon(key: &str) -> &'static str {
    match key {
        "ollama" => "🦙",
        "claude_api" => "🔑",
        "google_api" => "✨",
        "commandcode" | "command_code" | "command-code" => "⚡",
        _ => "🆓",
    }
}

fn backend_heading(backend: Backend) -> String {
    let key = match backend {
        Backend::OpenCode => "🆓 OpenCode · free model",
        Backend::Ollama => "🦙 Ollama · local model",
        Backend::ClaudeApi => "🔑 Claude API · your key",
        Backend::GoogleApi => "✨ Google Gemini API · your key",
        Backend::CommandCode => "⚡ Command Code API · your key",
    };
    t!(key).to_string()
}

fn switch_who(backend: Backend) -> String {
    match backend {
        Backend::OpenCode => t!("A free model (via OpenCode)").to_string(),
        Backend::Ollama => t!("A model on your own PC (via Ollama)").to_string(),
        Backend::ClaudeApi => "Claude".to_string(),
        Backend::GoogleApi => "Google Gemini".to_string(),
        Backend::CommandCode => "Command Code".to_string(),
    }
}

fn age_text(updated_at: u64) -> String {
    let age = crate::ask_history::now_secs().saturating_sub(updated_at);
    match age {
        0..=59 => t!("just now").to_string(),
        60..=3599 => tf!("{}m ago", age / 60),
        3600..=86399 => tf!("{}h ago", age / 3600),
        _ => tf!("{}d ago", age / 86400),
    }
}

fn status_dot(ui: &mut egui::Ui, color: Color32, pulsing: bool, time: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
    let alpha = if pulsing {
        150.0 + 90.0 * (time * 4.0).sin()
    } else {
        200.0
    };
    ui.painter().circle_filled(
        rect.center(),
        3.5,
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha as u8),
    );
}

fn breathing_dots(ui: &mut egui::Ui, color: Color32, time: f32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 5.0;
        for i in 0..3 {
            let phase = (time * 3.2 + i as f32 * 0.7).sin() * 0.5 + 0.5;
            let alpha = (60.0 + 160.0 * phase) as u8;
            let (rect, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
            ui.painter().circle_filled(
                rect.center(),
                3.0,
                Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Tab;
    use crate::agent::{OpenAt, Visual};
    use crate::ask::ToolState;
    use crate::ask_history::{SavedThread, SavedTurn, TestHistoryDir, ThreadSummary};
    use crate::ask_media::{Attachment, MediaKind};
    use crate::ask_watchdog::{GroundingIssue, LoopKind};
    use std::sync::mpsc;

    fn render_all_glyph_surfaces(a: &mut App) {
        let prev = theme::look();
        for look in theme::Look::ALL {
            theme::use_look(look);
            for mode in [theme::Mode::Dark, theme::Mode::Light] {
                let ctx = egui::Context::default();
                theme::install(&ctx, mode);
                for size in [vec2(1400.0, 900.0), vec2(960.0, 600.0)] {
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                        ..Default::default()
                    };
                    let _ = crate::ui_util::test_frame(&ctx, input, |ui| a.frame(ui));
                }
            }
        }
        theme::use_look(prev);
    }

    #[test]
    fn beta_ui_empty_state_draws() {
        let mut a = App::for_tests();
        a.tab = Tab::Ask;
        a.ask.backend = Backend::ClaudeApi;
        a.agent_snapshot("test");
        a.ask.beta_ui = true;
        a.ask.beta_motion = false;
        a.ask.turns.clear();
        render_all_glyph_surfaces(&mut a);
        assert!(a.ask.beta_ui);
    }

    #[test]
    fn beta_ui_conversation_draws_every_card() {
        let mut a = App::for_tests();
        a.tab = Tab::Ask;
        a.ask.backend = Backend::ClaudeApi;
        a.agent_snapshot("test");
        a.ask.beta_ui = true;
        a.ask.beta_motion = false;
        let meta = AttachmentMeta {
            name: "shot.png".into(),
            mime: "image/png".into(),
            bytes: 12_345,
            kind: MediaKind::Image,
        };
        a.ask.attachments.push(Attachment {
            id: 1,
            meta: meta.clone(),
            path: None,
            payload: ask_media::AttachmentPayload::Path,
            thumbnail: None,
            texture: None,
        });
        let card = |visual: Visual| Card {
            summary: "A result line".into(),
            visual,
            open: vec![OpenAt::Plan, OpenAt::Race],
            undo: Some(0),
        };
        let tool = |label: &str, state: ToolState| {
            Turn::Tool(ToolTurn {
                icon: "🏁".into(),
                label: label.into(),
                state,
            })
        };
        let turns: Vec<TurnEntry> = vec![
            Turn::User {
                text: "Earlier question.".into(),
                attachments: vec![],
            },
            Turn::Assistant("Earlier answer.".into()),
            Turn::User {
                text: "Second earlier question.".into(),
                attachments: vec![],
            },
            Turn::Assistant("Second earlier answer.".into()),
            Turn::User {
                text: "Plan the next CM and simulate it.".into(),
                attachments: vec![meta],
            },
            Turn::Note("Checking the schedule, then the meta sheet.".into()),
            tool(
                "Recommended a deck",
                ToolState::Done(card(Visual::Deck {
                    cards: vec![30028, 30052],
                    friend: Some(30076),
                })),
            ),
            tool(
                "Raced two builds",
                ToolState::Done(card(Visual::Verdict {
                    line: "Uma 2 wins 99% of 1000 races".into(),
                    gaps: (0..40).map(|i| f64::from(i) / 40.0 - 1.0).collect(),
                })),
            ),
            tool(
                "Auto-picked skills",
                ToolState::Done(card(Visual::Skills(vec![200512, 200532]))),
            ),
            tool(
                "Tested what matters",
                ToolState::Done(card(Visual::Bars(vec![
                    ("+50 Power".into(), 0.22),
                    ("+50 Wit".into(), -0.05),
                ]))),
            ),
            tool(
                "Loaded the plan",
                ToolState::Failed(Card {
                    summary: "Enter target stats first.".into(),
                    ..Default::default()
                }),
            ),
            tool("Simulated the skills on offer", ToolState::Running),
            Turn::User {
                text: "Save it?".into(),
                attachments: vec![],
            },
            Turn::Notice(WatchNotice::Slow { seconds: 45 }),
            Turn::Notice(WatchNotice::LoopStopped {
                kind: LoopKind::CyclicNgram,
            }),
            Turn::Notice(WatchNotice::GroundingWarning {
                issues: vec![
                    GroundingIssue::UnverifiedSimulationClaim,
                    GroundingIssue::UnknownIds(vec![99999]),
                ],
            }),
            Turn::Assistant("**Done.** A table:\n\n| a | b |\n|---|---|\n| 1 | 2 |".into()),
            tool(
                "Saved the plan",
                ToolState::Asking("Save plan 'X' to a new file in plans/?".into(), None),
            ),
        ]
        .into_iter()
        .map(TurnEntry::from)
        .collect();
        // Busy stream: last turn is an assistant reply, so the breathing dots render.
        let (tx, rx) = mpsc::channel::<crate::ask_opencode::OcEvent>();
        a.ask.oc.rx = Some(rx);
        a.ask.status = Some(("Working on it.".into(), false));
        a.ask.activity.push("looked up Oguri Cap".into());
        a.ask.turns = turns;
        render_all_glyph_surfaces(&mut a);
        // Expanded earlier-exchanges state renders every turn.
        a.ask.beta_earlier_expanded = true;
        render_all_glyph_surfaces(&mut a);
        drop(tx);
        assert!(a.approval_showing());
    }

    #[test]
    fn beta_ui_history_rail_lists_saved_threads() {
        let root = std::env::temp_dir().join(format!(
            "umayu-beta-ui-{}-{}",
            std::process::id(),
            crate::ask_history::now_secs()
        ));
        std::fs::create_dir_all(&root).expect("scratch dir");
        let _history = TestHistoryDir::redirect(&root);
        let settings_path = root.join("settings.json");
        let _settings = crate::settings::TestSettingsPath::redirect(&settings_path);
        for i in 0..6 {
            let id = crate::ask_history::new_id();
            let thread = SavedThread {
                version: crate::ask_history::CURRENT_VERSION,
                summary: ThreadSummary {
                    id,
                    title: format!("Chat {i}"),
                    created_at: crate::ask_history::now_secs(),
                    updated_at: crate::ask_history::now_secs(),
                    backend: "google_api".into(),
                    model: "gemini-2.5-flash".into(),
                    turn_count: 2,
                    preview: format!("Answer {i}"),
                },
                turns: vec![
                    SavedTurn::User {
                        text: format!("Question {i}"),
                        attachments: Vec::new(),
                    }
                    .into(),
                    SavedTurn::Assistant(format!("Answer {i}")).into(),
                ],
                tokens_in: 10,
                tokens_out: 20,
                followups: Vec::new(),
            };
            crate::ask_history::save_thread(thread).expect("save thread");
        }
        let mut a = App::for_tests();
        a.tab = Tab::Ask;
        a.ask.backend = Backend::ClaudeApi;
        a.agent_snapshot("test");
        a.ask.beta_ui = true;
        a.ask.beta_motion = false;
        a.ask.history_filter = "Chat".into();
        render_all_glyph_surfaces(&mut a);
        // The narrow 960 px frame auto-collapses the rail.
        assert!(a.ask.beta_sidebar_auto_collapsed);
        assert!(!a.ask.beta_sidebar_open);
        // A wide frame keeps it open again.
        a.ask.beta_sidebar_open = true;
        a.ask.beta_sidebar_auto_collapsed = false;
        let ctx = egui::Context::default();
        theme::install(&ctx, theme::Mode::Dark);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 900.0))),
            ..Default::default()
        };
        let _ = crate::ui_util::test_frame(&ctx, input, |ui| a.frame(ui));
        assert!(a.ask.beta_sidebar_open);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn beta_ui_composer_and_history_cover_modes_looks_widths_and_capabilities() {
        let root = std::env::temp_dir().join(format!(
            "umayu-beta-ui-matrix-{}-{}",
            std::process::id(),
            crate::ask_history::now_secs()
        ));
        std::fs::create_dir_all(&root).expect("scratch dir");
        let _history = TestHistoryDir::redirect(&root);
        let settings_path = root.join("settings.json");
        let _settings = crate::settings::TestSettingsPath::redirect(&settings_path);
        let now = crate::ask_history::now_secs();
        let updated_at = now.saturating_sub(660);
        let titles = [
            "chào bạn",
            "Một cuộc trò chuyện rất dài về kế hoạch Champions Meeting tháng tới với nhiều chi tiết",
        ];
        for (i, title) in titles.iter().enumerate() {
            let id = crate::ask_history::new_id();
            let thread = SavedThread {
                version: crate::ask_history::CURRENT_VERSION,
                summary: ThreadSummary {
                    id,
                    title: (*title).to_string(),
                    created_at: updated_at,
                    updated_at,
                    backend: if i == 0 { "claude_api".into() } else { "google_api".into() },
                    model: if i == 0 {
                        "claude-sonnet-5-5".into()
                    } else {
                        "gemini-2.5-flash".into()
                    },
                    turn_count: 2,
                    preview: "Câu trả lời mẫu rất dài để kiểm tra việc cắt chữ trong thanh lịch sử trò chuyện"
                        .into(),
                },
                turns: vec![
                    SavedTurn::User {
                        text: "Câu hỏi mẫu".into(),
                        attachments: Vec::new(),
                    }
                    .into(),
                    SavedTurn::Assistant("Câu trả lời mẫu".into()).into(),
                ],
                tokens_in: 10,
                tokens_out: 20,
                followups: Vec::new(),
            };
            crate::ask_history::save_thread(thread).expect("save thread");
        }

        let prev_lang = crate::lang::current();
        let prev_look = theme::look();
        crate::lang::set(crate::lang::Lang::Vi);
        assert_eq!(age_text(updated_at), "11 phút trước");

        let mut a = App::for_tests();
        a.tab = Tab::Ask;
        a.agent_snapshot("test");
        a.ask.beta_ui = true;
        a.ask.beta_motion = false;
        a.ask.input = "Hỏi một câu đủ dài để kiểm tra bố cục ô soạn tin nhắn".into();
        for lang in [crate::lang::Lang::Vi, crate::lang::Lang::En] {
            crate::lang::set(lang);
            for (backend, model) in [
                (Backend::ClaudeApi, None),
                (Backend::GoogleApi, Some("mystery-model")),
            ] {
                a.ask.backend = backend;
                if let Some(model) = model {
                    a.ask.google.model = model.to_string();
                }
                for look in theme::Look::ALL {
                    theme::use_look(look);
                    for mode in [theme::Mode::Dark, theme::Mode::Light] {
                        let ctx = egui::Context::default();
                        theme::install(&ctx, mode);
                        for size in [vec2(960.0, 600.0), vec2(1400.0, 900.0)] {
                            let narrow = size.x < 1040.0;
                            a.ask.beta_sidebar_auto_collapsed = narrow;
                            a.ask.beta_sidebar_open = !narrow;
                            let input = egui::RawInput {
                                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                                ..Default::default()
                            };
                            let _ = crate::ui_util::test_frame(&ctx, input, |ui| a.frame(ui));
                        }
                    }
                }
            }
        }
        // Multiline input expands the editor; the trailing controls stay 36 px and anchor
        // to its bottom edge without changing the composer height.
        a.ask.backend = Backend::ClaudeApi;
        a.ask.input = "Dòng đầu tiên\nDòng thứ hai\nDòng thứ ba".into();
        let ctx = egui::Context::default();
        theme::install(&ctx, theme::Mode::Dark);
        a.ask.beta_sidebar_open = true;
        a.ask.beta_sidebar_auto_collapsed = false;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 900.0))),
            ..Default::default()
        };
        let _ = crate::ui_util::test_frame(&ctx, input, |ui| a.frame(ui));

        crate::lang::set(prev_lang);
        theme::use_look(prev_look);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn beta_ui_is_default_and_respects_saved_choice() {
        let root = std::env::temp_dir().join(format!(
            "umayu-beta-default-{}-{}",
            std::process::id(),
            crate::ask_history::now_secs()
        ));
        std::fs::create_dir_all(&root).expect("scratch dir");
        let settings_path = root.join("settings.json");
        let _settings = crate::settings::TestSettingsPath::redirect(&settings_path);

        assert!(crate::ask::AskState::new(None).beta_ui);
        let _ = crate::settings::set("ask_beta_ui", json!(false));
        assert!(!crate::ask::AskState::new(None).beta_ui);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn beta_notice_modal_renders_in_every_language_and_mode() {
        let root = std::env::temp_dir().join(format!(
            "umayu-beta-notice-render-{}-{}",
            std::process::id(),
            crate::ask_history::now_secs()
        ));
        std::fs::create_dir_all(&root).expect("scratch dir");
        let settings_path = root.join("settings.json");
        let _settings = crate::settings::TestSettingsPath::redirect(&settings_path);
        let prev_lang = crate::lang::current();
        let prev_look = theme::look();

        let mut a = App::for_tests();
        a.tab = Tab::Ask;
        a.agent_snapshot("test");
        a.ask.beta_ui = true;
        a.ask.beta_motion = false;
        a.ask.beta_notice_seen = false;
        for lang in crate::lang::Lang::ALL {
            crate::lang::set(lang);
            for mode in [theme::Mode::Dark, theme::Mode::Light] {
                let ctx = egui::Context::default();
                theme::install(&ctx, mode);
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(960.0, 600.0))),
                    ..Default::default()
                };
                let _ = crate::ui_util::test_frame(&ctx, input, |ui| a.frame(ui));
            }
        }
        crate::lang::set(prev_lang);
        theme::use_look(prev_look);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn beta_notice_choices_update_state_and_settings() {
        let root = std::env::temp_dir().join(format!(
            "umayu-beta-notice-choices-{}-{}",
            std::process::id(),
            crate::ask_history::now_secs()
        ));
        std::fs::create_dir_all(&root).expect("scratch dir");
        let settings_path = root.join("settings.json");
        let _settings = crate::settings::TestSettingsPath::redirect(&settings_path);

        let mut a = App::for_tests();
        a.tab = Tab::Ask;
        a.ask.beta_ui = true;
        a.ask.beta_notice_seen = false;
        apply_beta_notice_choice(&mut a, BetaNoticeChoice::Dismiss);
        assert!(a.ask.beta_notice_seen);
        assert_eq!(
            crate::settings::get("ask_beta_notice_seen").and_then(|v| v.as_bool()),
            Some(true)
        );

        a.ask.beta_ui = true;
        a.ask.beta_notice_seen = false;
        apply_beta_notice_choice(&mut a, BetaNoticeChoice::SwitchClassic);
        assert!(!a.ask.beta_ui);
        assert!(a.ask.beta_notice_seen);
        assert_eq!(
            crate::settings::get("ask_beta_ui").and_then(|v| v.as_bool()),
            Some(false)
        );

        a.ask.beta_notice_seen = false;
        apply_beta_notice_choice(&mut a, BetaNoticeChoice::OpenSettings);
        assert!(a.ask.beta_notice_seen);
        assert!(a.settings.open);
        assert_eq!(a.settings.page, crate::settings_page::SettingsPage::Ai);

        let _ = std::fs::remove_dir_all(root);
    }

    fn text_rects(out: &egui::FullOutput) -> Vec<(String, Rect)> {
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some((
                    t.galley.text().to_string(),
                    Rect::from_min_size(t.pos, t.galley.size()),
                )),
                _ => None,
            })
            .collect()
    }

    fn text_named<'a>(texts: &'a [(String, Rect)], needle: &str) -> &'a (String, Rect) {
        texts
            .iter()
            .find(|(t, _)| t.contains(needle))
            .unwrap_or_else(|| panic!("missing text shape {needle:?} in {texts:?}"))
    }

    #[test]
    fn assistant_card_stacks_reply_blocks_vertically_with_verify_footer() {
        let prev_lang = crate::lang::current();
        crate::lang::set(crate::lang::Lang::En);
        let mut a = App::for_tests();
        let md = "Here is the build comparison for the next CM.\n\n| Uma | Build | Win rate |\n| :--- | :--- | ---: |\n| Oguri Cap | Speed 1200 | 92% |\n| Kitasan Black | Stamina 1100 | 88% |\n\nNotes:\n\n- Run the simulator with your own deck.\n- Check stamina before locking in skills.";
        for mode in [theme::Mode::Dark, theme::Mode::Light] {
            let ctx = egui::Context::default();
            theme::install(&ctx, mode);
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 900.0))),
                ..Default::default()
            };
            let mut actions = Vec::new();
            let out = crate::ui_util::test_frame(&ctx, input, |ui| {
                let p = pal(ui);
                assistant_card(&mut a, ui, &p, "msg-test", md, false, true, false, 0.0, &mut actions);
            });
            let texts = text_rects(&out);
            let context = format!("{mode:?}");
            let prose = text_named(&texts, "Here is the build comparison").1;
            let csv = text_named(&texts, "CSV").1;
            let table = text_named(&texts, "Oguri Cap").1;
            let notes = text_named(&texts, "Notes:").1;
            let verify = text_named(&texts, "Verify with tools").1;
            assert!(
                prose.top() < csv.top()
                    && csv.top() < table.top()
                    && table.top() < notes.top()
                    && notes.top() < verify.top(),
                "{context}: reply blocks stacked horizontally: prose {prose:?}, csv {csv:?}, table {table:?}, notes {notes:?}, verify {verify:?}"
            );
            assert!(
                notes.width() >= 24.0 && notes.height() <= 34.0,
                "{context}: Notes collapsed into a narrow column: {notes:?}"
            );
            assert!(
                verify.width() >= 80.0 && verify.height() <= 34.0,
                "{context}: Verify with tools collapsed into a narrow column: {verify:?}"
            );
            assert!(
                csv.bottom() <= table.top(),
                "{context}: CSV bar overlaps the table: csv {csv:?}, table {table:?}"
            );
            for (text, rect) in &texts {
                if text.contains("CSV") {
                    continue;
                }
                assert!(
                    !csv.expand(2.0).intersects(*rect),
                    "{context}: CSV overlaps {text:?} at {rect:?}"
                );
            }
        }
        crate::lang::set(prev_lang);
    }

    fn deck_slot_visual(id: u32) -> crate::agent::DeckSlotVisual {
        crate::agent::DeckSlotVisual {
            id,
            lb: 4,
            level: 50,
            owned: true,
            role_reason: String::new(),
            ..Default::default()
        }
    }

    fn deck_set_visual_for_tests() -> crate::agent::DeckSetVisual {
        crate::agent::DeckSetVisual {
            title: "Deck".into(),
            cards: vec![deck_slot_visual(30028), deck_slot_visual(30052)],
            friend: Some(deck_slot_visual(30076)),
            ..Default::default()
        }
    }

    fn work_row_texts(a: &mut App, turn: &ToolTurn, mode: theme::Mode) -> Vec<String> {
        let ctx = egui::Context::default();
        theme::install(&ctx, mode);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 900.0))),
            ..Default::default()
        };
        let mut actions = Vec::new();
        let out = crate::ui_util::test_frame(&ctx, input, |ui| {
            let p = pal(ui);
            work_row(a, ui, &p, 0, turn, "msg-test", &mut actions, false, 0.0);
        });
        text_rects(&out).into_iter().map(|(t, _)| t).collect()
    }

    #[test]
    fn beta_work_row_hides_empty_deck_visual() {
        let prev_lang = crate::lang::current();
        crate::lang::set(crate::lang::Lang::En);
        let mut a = App::for_tests();
        a.agent_snapshot("test");
        a.ask.backend = Backend::ClaudeApi;
        a.ask.beta_ui = true;
        a.ask.beta_motion = false;
        let turn = ToolTurn {
            icon: "📋".into(),
            label: "The assistant's working plan".into(),
            state: ToolState::Done(Card {
                summary: "Champions Meeting · no trainee yet · 0 cards · 0 skills".into(),
                visual: Visual::Deck {
                    cards: Vec::new(),
                    friend: None,
                },
                open: vec![OpenAt::Plan],
                undo: None,
            }),
        };
        for mode in [theme::Mode::Dark, theme::Mode::Light] {
            let context = format!("{mode:?}");
            let texts = work_row_texts(&mut a, &turn, mode);
            assert!(
                texts.iter().all(|t| !t.contains("Result")),
                "{context}: empty deck visual opened a Result panel: {texts:?}"
            );
            assert!(
                texts.iter().all(|t| t != "Deck"),
                "{context}: empty deck visual rendered a Deck pill: {texts:?}"
            );
            assert!(
                texts.iter().all(|t| t != "—"),
                "{context}: empty deck visual rendered blank card slots: {texts:?}"
            );
            assert!(
                texts.iter().any(|t| t.contains("0 cards")),
                "{context}: working-plan summary missing: {texts:?}"
            );
        }
        crate::lang::set(prev_lang);
    }

    #[test]
    fn beta_work_row_working_plan_deck_is_not_applicable_but_deck_sets_are() {
        let prev_lang = crate::lang::current();
        crate::lang::set(crate::lang::Lang::En);
        let mut a = App::for_tests();
        a.agent_snapshot("test");
        a.ask.backend = Backend::ClaudeApi;
        a.ask.beta_ui = true;
        a.ask.beta_motion = false;
        let working = ToolTurn {
            icon: "📋".into(),
            label: "The assistant's working plan".into(),
            state: ToolState::Done(Card {
                summary: "Deck set: 2 cards + friend".into(),
                visual: Visual::Deck {
                    cards: vec![30028, 30052],
                    friend: Some(30076),
                },
                open: vec![OpenAt::Plan],
                undo: None,
            }),
        };
        let sets = ToolTurn {
            icon: "🃏".into(),
            label: "Recommended a deck".into(),
            state: ToolState::Done(Card {
                summary: "Picked 2 cards + friend".into(),
                visual: Visual::DeckSets(vec![deck_set_visual_for_tests()]),
                open: vec![OpenAt::Plan],
                undo: Some(0),
            }),
        };
        for mode in [theme::Mode::Dark, theme::Mode::Light] {
            let context = format!("{mode:?}");
            let texts = work_row_texts(&mut a, &working, mode);
            assert!(
                texts.iter().any(|t| t == "Deck"),
                "{context}: working-plan deck header missing: {texts:?}"
            );
            assert!(
                texts.iter().all(|t| !t.contains("Apply to Planner")),
                "{context}: working-plan deck shows a dead Apply button: {texts:?}"
            );
            let texts = work_row_texts(&mut a, &sets, mode);
            assert!(
                texts.iter().any(|t| t.contains("Apply to Planner")),
                "{context}: recommended deck sets lost the Apply button: {texts:?}"
            );
        }
        crate::lang::set(prev_lang);
    }

    #[test]
    fn beta_history_rows_open_on_title_and_preview_click_and_delete_exclusively() {
        let prev_lang = crate::lang::current();
        crate::lang::set(crate::lang::Lang::En);
        let root = std::env::temp_dir().join(format!(
            "umayu-beta-history-click-{}-{}",
            std::process::id(),
            crate::ask_history::now_secs()
        ));
        std::fs::create_dir_all(&root).expect("scratch dir");
        let _history = TestHistoryDir::redirect(&root);
        let settings_path = root.join("settings.json");
        let _settings = crate::settings::TestSettingsPath::redirect(&settings_path);
        let now = crate::ask_history::now_secs();
        let save = |id: &str, title: &str, preview: &str, updated_at: u64| {
            let thread = SavedThread {
                version: crate::ask_history::CURRENT_VERSION,
                summary: ThreadSummary {
                    id: id.into(),
                    title: title.into(),
                    created_at: updated_at,
                    updated_at,
                    backend: "google_api".into(),
                    model: "gemini-2.5-flash".into(),
                    turn_count: 2,
                    preview: preview.into(),
                },
                turns: vec![
                    SavedTurn::User {
                        text: format!("{title} question"),
                        attachments: Vec::new(),
                    }
                    .into(),
                    SavedTurn::Assistant(format!("{preview} answer")).into(),
                ],
                tokens_in: 10,
                tokens_out: 20,
                followups: Vec::new(),
            };
            crate::ask_history::save_thread(thread).expect("save thread");
        };
        let first = crate::ask_history::new_id();
        let second = crate::ask_history::new_id();
        save(&first, "First chat", "First preview", now);
        save(&second, "Second chat", "Second preview", now.saturating_sub(120));
        let mut a = App::for_tests();
        a.tab = Tab::Ask;
        a.ask.backend = Backend::ClaudeApi;
        a.agent_snapshot("test");
        a.ask.beta_ui = true;
        a.ask.beta_motion = false;
        a.ask.history_filter = "chat".into();
        a.ask.beta_sidebar_open = true;
        a.ask.beta_sidebar_auto_collapsed = false;
        let ctx = egui::Context::default();
        theme::install(&ctx, theme::Mode::Dark);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1400.0, 900.0));
        let frame = |ctx: &egui::Context, a: &mut App, events: Vec<egui::Event>| {
            crate::ui_util::test_frame(
                ctx,
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| a.frame(ui),
            )
        };
        let _ = frame(&ctx, &mut a, Vec::new());
        let warm = frame(&ctx, &mut a, Vec::new());
        let second_title = crate::ui_util::painted_text_center(&warm, "Second chat")
            .expect("second title painted");
        // `save_thread` derives the stored preview from the last assistant turn.
        let first_preview = crate::ui_util::painted_text_center(&warm, "First preview answer")
            .expect("first preview painted");
        let second_preview = crate::ui_util::painted_text_center(&warm, "Second preview answer")
            .expect("second preview painted");
        crate::ui_util::click_at(&ctx, screen, second_title, |ui| a.frame(ui));
        assert_eq!(a.ask.history_id.as_deref(), Some(second.as_str()));
        crate::ui_util::click_at(&ctx, screen, first_preview, |ui| a.frame(ui));
        assert_eq!(a.ask.history_id.as_deref(), Some(first.as_str()));
        let hovered = frame(
            &ctx,
            &mut a,
            vec![egui::Event::PointerMoved(second_preview)],
        );
        // Find the delete "✕" on the hovered second row (skipping the search filter clear "✕").
        let find_row_delete = |shape: &egui::epaint::Shape, min_y: f32, max_y: f32| -> Option<Pos2> {
            fn walk(shape: &egui::epaint::Shape, min_y: f32, max_y: f32) -> Option<Pos2> {
                match shape {
                    egui::epaint::Shape::Text(t) if t.galley.text() == "✕" => {
                        let center = Rect::from_min_size(t.pos, t.galley.size()).center();
                        (center.y >= min_y && center.y <= max_y).then_some(center)
                    }
                    egui::epaint::Shape::Vec(shapes) => {
                        shapes.iter().find_map(|s| walk(s, min_y, max_y))
                    }
                    _ => None,
                }
            }
            walk(shape, min_y, max_y)
        };
        let row_min_y = second_title.y - 16.0;
        let row_max_y = second_preview.y + 16.0;
        let delete_pos = hovered
            .shapes
            .iter()
            .find_map(|clipped| find_row_delete(&clipped.shape, row_min_y, row_max_y))
            .expect("delete control painted on hovered row");
        crate::ui_util::click_at(&ctx, screen, delete_pos, |ui| a.frame(ui));
        let ids: Vec<String> = crate::ask_history::list_threads()
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert!(
            !ids.contains(&second),
            "the delete click must remove the second chat: {ids:?}"
        );
        assert!(
            ids.contains(&first),
            "the other chat must stay: {ids:?}"
        );
        assert_eq!(
            a.ask.history_id.as_deref(),
            Some(first.as_str()),
            "the delete click must not open the deleted chat"
        );
        let _ = std::fs::remove_dir_all(root);
        crate::lang::set(prev_lang);
    }

    #[test]
    fn id_tag_copy_returns_true_and_shows_toast_en_and_vi() {
        let prev_lang = crate::lang::current();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 820.0));
        let conv_id = "conv-1797714171-2a67c0898672";
        let msg_id = "msg-1797714390-a8e2a7dd2204";
        let conv_short = crate::ask_history::short_id(conv_id);
        let msg_short = crate::ask_history::short_id(msg_id);

        for (lang_mode, expected_conv, expected_msg) in [
            (
                crate::lang::Lang::En,
                format!("Copied conversation ID: {conv_short}"),
                format!("Copied message ID: {msg_short}"),
            ),
            (
                crate::lang::Lang::Vi,
                format!("Đã sao chép ID hội thoại: {conv_short}"),
                format!("Đã sao chép ID tin nhắn: {msg_short}"),
            ),
        ] {
            crate::lang::set(lang_mode);
            let ctx = egui::Context::default();
            theme::install(&ctx, theme::Mode::Dark);

            // 1. Direct id_tag returns true on click and paints ✔ feedback on the next frame.
            let mut direct_clicked = false;
            let warm = crate::ui_util::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.0),
                    ..Default::default()
                },
                |ui| {
                    let p = pal(ui);
                    direct_clicked = ui_util::id_tag(ui, &p, msg_id, None, t!("Copy message ID"));
                },
            );
            assert!(!direct_clicked);
            let tag_text = format!("#{msg_short}");
            let tag_pos = crate::ui_util::painted_text_center(&warm, &tag_text)
                .expect("direct id_tag painted");
            let press = egui::Event::PointerButton {
                pos: tag_pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            };
            let release = egui::Event::PointerButton {
                pos: tag_pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            };
            crate::ui_util::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.0),
                    events: vec![press],
                    ..Default::default()
                },
                |ui| {
                    let p = pal(ui);
                    let _ = ui_util::id_tag(ui, &p, msg_id, None, t!("Copy message ID"));
                },
            );
            crate::ui_util::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.0),
                    events: vec![release],
                    ..Default::default()
                },
                |ui| {
                    let p = pal(ui);
                    direct_clicked = ui_util::id_tag(ui, &p, msg_id, None, t!("Copy message ID"));
                },
            );
            assert!(direct_clicked, "clicking id_tag must return true");
            let after = crate::ui_util::test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(1.1),
                    ..Default::default()
                },
                |ui| {
                    let p = pal(ui);
                    direct_clicked = ui_util::id_tag(ui, &p, msg_id, None, t!("Copy message ID"));
                },
            );
            assert!(!direct_clicked);
            assert!(
                crate::ui_util::painted_text_center(&after, &format!("✔ {tag_text}")).is_some(),
                "id_tag should briefly display inline checkmark feedback"
            );

            // 2. Beta Ask conversation ID and message ID pills trigger localized Success toasts.
            let mut a = App::for_tests();
            // Restore the loop language because `App::for_tests()` resets `lang` to English.
            crate::lang::set(lang_mode);
            a.tab = Tab::Ask;
            a.ask.backend = Backend::ClaudeApi;
            a.ask.beta_ui = true;
            a.ask.beta_motion = false;
            a.ask.history_id = Some(conv_id.to_string());
            a.ask.turns = vec![TurnEntry {
                id: msg_id.to_string(),
                created_at: 1_797_714_390,
                turn: Turn::Note("Sample note".into()),
            }];
            let ctx = egui::Context::default();
            theme::install(&ctx, theme::Mode::Dark);
            let frame = |ctx: &egui::Context, a: &mut App, events: Vec<egui::Event>| {
                crate::ui_util::test_frame(
                    ctx,
                    egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ui| a.frame(ui),
                )
            };
            let _ = frame(&ctx, &mut a, Vec::new());
            let warm = frame(&ctx, &mut a, Vec::new());
            let conv_label = format!("{} {conv_short}", t!("ID"));
            let conv_pos = crate::ui_util::painted_text_center(&warm, &conv_label)
                .expect("conversation id pill painted");
            crate::ui_util::click_at(&ctx, screen, conv_pos, |ui| a.frame(ui));
            let after_conv = frame(&ctx, &mut a, Vec::new());
            let msg_pos = crate::ui_util::painted_text_center(&after_conv, &format!("#{msg_short}"))
                .expect("message id tag painted");
            crate::ui_util::click_at(&ctx, screen, msg_pos, |ui| a.frame(ui));
            let _ = frame(&ctx, &mut a, Vec::new());
            let toasts = crate::ui_util::toasts_now(&ctx);
            assert!(
                toasts.contains(&(expected_conv.clone(), ui_util::ToastKind::Success)),
                "{lang_mode:?}: missing conversation toast {expected_conv:?} in {toasts:?}"
            );
            assert!(
                toasts.contains(&(expected_msg.clone(), ui_util::ToastKind::Success)),
                "{lang_mode:?}: missing message toast {expected_msg:?} in {toasts:?}"
            );
        }
        crate::lang::set(prev_lang);
    }
}
