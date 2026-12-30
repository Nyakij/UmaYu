//! In-game-style 3x2 support card deck widget shared by Ask and the Encyclopedia.
//!
//! Draws five own card slots and a highlighted Friend Borrow slot with full card artwork (no
//! top-left rarity overlay), LB diamonds, level, type accent bar, hover details and an optional
//! undoable "Apply to Planner" action. Missing card art is queued through the app's ArtQueue.

use eframe::egui::{
    self, Align2, CornerRadius, FontId, Margin, Rect, RichText, Sense, Stroke, StrokeKind, Vec2,
    pos2, vec2,
};

use crate::App;
use crate::agent::{DeckSetVisual, DeckSlotVisual};
use crate::data::Rarity;
use crate::theme::{pal, size};
use crate::ui_util::{
    draw_lb, lb_color, lb_label, lb_widget, paint_text_elided, placeholder, readable, semibold,
    truncate, type_color_str, type_icon,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeckSetAction {
    Apply,
    AdjustSlotLb {
        slot_index: usize,
        card_id: u32,
        new_lb: u8,
    },
}

/// Scale used by the Encyclopedia Umamusume detail modal's "Recommended decks" section.
pub(crate) const ENCYCLOPEDIA_DECK_SCALE: f32 = 0.60;

/// Scale used by the Ask chat cards' 3x2 deck widget.
pub(crate) const ASK_DECK_SCALE: f32 = 0.72;

const MIN_DECK_SCALE: f32 = 0.50;
const MAX_DECK_SCALE: f32 = 1.0;
const FRAME_STROKE: f32 = 1.0;
const MAX_CARD_W: f32 = 190.0;
const MIN_CARD_W: f32 = 72.0;
const BASE_GAP: f32 = 8.0;
const BASE_INFO_H: f32 = 56.0;
const CARD_ART_RATIO: f32 = 346.0 / 260.0;

fn font_px(base: f32, scale: f32, min: f32) -> f32 {
    (base * scale).max(min)
}

struct DeckGeometry {
    scale: f32,
    margin_x: f32,
    margin_y: f32,
    gap: f32,
    card_w: f32,
    grid_w: f32,
    info_h: f32,
    tile: Vec2,
}

impl DeckGeometry {
    fn new(avail: f32, scale: f32) -> Self {
        let scale = scale.clamp(MIN_DECK_SCALE, MAX_DECK_SCALE);
        let margin_x = (12.0 * scale).max(9.0);
        let margin_y = (10.0 * scale).max(7.0);
        let gap = (BASE_GAP * scale).max(5.0);
        let content_avail =
            (avail - 2.0 * margin_x - 2.0 * FRAME_STROKE).max(3.0 * MIN_CARD_W + 2.0 * gap);
        let card_w = ((content_avail - 2.0 * gap) / 3.0).clamp(MIN_CARD_W, MAX_CARD_W * scale);
        let grid_w = 3.0 * card_w + 2.0 * gap;
        let info_h = (BASE_INFO_H * scale).max(42.0);
        let tile = vec2(card_w, card_w * CARD_ART_RATIO + info_h);
        Self {
            scale,
            margin_x,
            margin_y,
            gap,
            card_w,
            grid_w,
            info_h,
            tile,
        }
    }

    fn frame_w(&self) -> f32 {
        self.grid_w + 2.0 * self.margin_x + 2.0 * FRAME_STROKE
    }
}

/// Outer width of one scaled deck frame when given `avail` px of horizontal space.
pub(crate) fn scaled_deck_width(avail: f32, scale: f32) -> f32 {
    DeckGeometry::new(avail, scale).frame_w()
}

/// Draw one recommended card set scaled by `scale` (clamped to 0.50–1.0), keeping the in-game
/// 3x2 layout proportional and legible at compact sizes.
pub(crate) fn draw_ingame_deck_set_scaled(
    ui: &mut egui::Ui,
    app: &mut App,
    set: &DeckSetVisual,
    allow_apply: bool,
    scale: f32,
) -> Option<DeckSetAction> {
    draw_ingame_deck_set_interactive(ui, app, set, allow_apply, false, scale)
}

/// Draw one recommended card set with optional clickable 4-diamond What-If LB adjustment per slot.
pub(crate) fn draw_ingame_deck_set_interactive(
    ui: &mut egui::Ui,
    app: &mut App,
    set: &DeckSetVisual,
    allow_apply: bool,
    allow_lb_adjust: bool,
    scale: f32,
) -> Option<DeckSetAction> {
    let mut missing = Vec::new();
    if set.uma_id != 0 && !app.uma_art.contains(&set.uma_id) {
        app.queue_uma_art([set.uma_id]);
    }
    let action = draw_set(
        ui,
        app,
        set,
        allow_apply,
        allow_lb_adjust,
        scale,
        &mut missing,
    );
    if !missing.is_empty() {
        app.queue_art(missing);
    }
    action
}

fn draw_set(
    ui: &mut egui::Ui,
    app: &App,
    set: &DeckSetVisual,
    allow_apply: bool,
    allow_lb_adjust: bool,
    scale: f32,
    missing: &mut Vec<u32>,
) -> Option<DeckSetAction> {
    let p = pal(ui);
    let geo = DeckGeometry::new(ui.available_width(), scale);
    let frame_radius = (12.0 * geo.scale).round().max(10.0) as u8;
    let small_font = font_px(size::XS, geo.scale, 9.0);
    let mut action = None;
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(FRAME_STROKE, p.border))
        .corner_radius(CornerRadius::same(frame_radius))
        .inner_margin(Margin::symmetric(
            geo.margin_x.round() as i8,
            geo.margin_y.round() as i8,
        ))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_width(geo.grid_w);
                header(ui, app, set, &p, geo.scale, geo.grid_w);
                let spacing = (8.0 * geo.scale).max(5.0);
                ui.add_space(spacing);
                for row in 0..2 {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = geo.gap;
                        for col in 0..3 {
                            let idx = row * 3 + col;
                            let slot = if idx < 5 {
                                set.cards.get(idx)
                            } else {
                                set.friend.as_ref()
                            };
                            draw_slot(
                                ui,
                                app,
                                idx,
                                slot,
                                idx == 5,
                                allow_lb_adjust,
                                &set.scenario,
                                &geo,
                                missing,
                                &mut action,
                            );
                        }
                    });
                    if row == 0 {
                        ui.add_space(geo.gap);
                    }
                }
                ui.add_space(spacing);
                ui.vertical(|ui| {
                    ui.set_width(geo.grid_w);
                    ui.spacing_mut().item_spacing.y = (4.0 * geo.scale).max(3.0);
                    if let Some(st) = set.expected_stats {
                        let mut text = format!(
                            "Spd {:.0} · Sta {:.0} · Pow {:.0} · Gut {:.0} · Wit {:.0}",
                            st[0], st[1], st[2], st[3], st[4]
                        );
                        if let Some(sp) = set.expected_sp {
                            text += &format!(" · SP {:.0}", sp);
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(tf!("Expected (simulation): {}", text))
                                    .size(small_font)
                                    .color(p.weak),
                            )
                            .wrap(),
                        );
                    }
                    if !set.claim_basis.is_empty() {
                        let basis: Vec<String> = set
                            .claim_basis
                            .split(" + ")
                            .map(|b| t!(b).to_string())
                            .collect();
                        ui.add(
                            egui::Label::new(
                                RichText::new(tf!("Basis: {}", basis.join(" · ")))
                                    .size(small_font)
                                    .color(p.weak),
                            )
                            .wrap(),
                        );
                    }
                    if allow_apply {
                        let button = crate::ui_util::primary_button(
                            ui,
                            t!("📋 Apply to Planner"),
                            font_px(12.5, geo.scale, 10.0),
                        )
                        .wrap_mode(egui::TextWrapMode::Wrap);
                        if ui
                            .add(button)
                            .on_hover_text(t!(
                                "Loads these 5 cards and the friend borrow into the working plan (undoable)"
                            ))
                            .clicked()
                        {
                            action = Some(DeckSetAction::Apply);
                        }
                    }
                });
            });
        });
    action
}

/// Single-widget rounded pill so `horizontal_wrapped` wraps whole badges instead of crushing
/// nested `Frame` + wrapping `Label` contents down to one character per line.
fn deck_pill(
    ui: &mut egui::Ui,
    text: &str,
    font_size: f32,
    color: egui::Color32,
    pad: Vec2,
    radius: u8,
    max_w: f32,
) -> egui::Response {
    let text_color = readable(ui, color);
    let font = FontId::proportional(font_size);
    let natural = ui
        .painter()
        .layout_no_wrap(text.to_owned(), font.clone(), text_color);
    let natural_w = natural.size().x + pad.x * 2.0;
    let pill_w = natural_w.min(max_w.max(pad.x * 2.0 + 4.0));
    let pill_h = natural.size().y + pad.y * 2.0;
    let overflowed = natural_w > pill_w + 0.5;
    let (rect, resp) = ui.allocate_exact_size(vec2(pill_w, pill_h), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter().rect(
            rect,
            CornerRadius::same(radius),
            color.gamma_multiply(0.16),
            Stroke::new(1.0, color.gamma_multiply(0.48)),
            StrokeKind::Inside,
        );
        if overflowed {
            let inner = Rect::from_min_max(
                pos2(rect.left() + pad.x, rect.top() + pad.y),
                pos2(rect.right() - pad.x, rect.bottom() - pad.y),
            );
            paint_text_elided(ui.painter(), inner, text, font, text_color);
        } else {
            ui.painter()
                .galley(rect.center() - natural.size() * 0.5, natural, text_color);
        }
    }
    if overflowed {
        resp.on_hover_text(text)
    } else {
        resp
    }
}

fn header(
    ui: &mut egui::Ui,
    app: &App,
    set: &DeckSetVisual,
    p: &crate::theme::Palette,
    scale: f32,
    grid_w: f32,
) {
    let small_font = font_px(size::XS, scale, 9.0);
    let name_size = font_px(14.0, scale, 11.5);
    let thumb = (32.0 * scale).max(22.0);
    let thumb_radius = (thumb * 0.5).round() as u8;
    let badge_radius = (9.0 * scale).round().max(6.0) as u8;
    let badge_pad = vec2(
        (7.0 * scale).max(4.0).round(),
        (2.0 * scale).max(2.0).round(),
    );
    let apt_pad = vec2(
        (6.0 * scale).max(4.0).round(),
        (2.0 * scale).max(2.0).round(),
    );
    let item_gap = (8.0 * scale).max(4.0);
    let pill_gap = (6.0 * scale).max(4.0);
    let row_gap = (3.0 * scale).max(2.0);
    let uma = (set.uma_id != 0)
        .then(|| app.kb.umas.get(&set.uma_id))
        .flatten();

    if let Some(uma) = uma {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = item_gap;
            let sz = vec2(thumb, thumb);
            match app.art_uri("umas", set.uma_id) {
                Some(uri) => {
                    ui.add(
                        egui::Image::new(uri)
                            .fit_to_exact_size(sz)
                            .corner_radius(CornerRadius::same(thumb_radius)),
                    );
                }
                None => {
                    let (rect, _) = ui.allocate_exact_size(sz, Sense::hover());
                    ui.painter().circle_filled(rect.center(), thumb / 2.0, p.raised);
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        "🐴",
                        FontId::proportional(font_px(15.0, scale, 11.0)),
                        p.text,
                    );
                }
            }
            let title_w = (grid_w - thumb - item_gap).max(40.0);
            ui.allocate_ui_with_layout(
                vec2(title_w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.add(
                        egui::Label::new(semibold(
                            format!("{} [{}]", uma.name, uma.outfit),
                            name_size,
                        ))
                        .wrap(),
                    );
                },
            );
        });
        ui.add_space(row_gap);
    }

    ui.horizontal_wrapped(|ui| {
        ui.set_max_width(grid_w);
        ui.spacing_mut().item_spacing = vec2(pill_gap, row_gap);
        deck_pill(
            ui,
            &set.title,
            small_font,
            p.accent,
            badge_pad,
            badge_radius,
            grid_w,
        );
        if !set.scenario.is_empty() {
            let label = tf!("Scenario: {}", set.scenario);
            deck_pill(
                ui,
                &label,
                small_font,
                p.sky,
                badge_pad,
                badge_radius,
                grid_w,
            );
        }
        if !set.engine_label.is_empty() {
            let col = if set.is_ai { p.good } else { p.accent };
            deck_pill(
                ui,
                &set.engine_label,
                small_font,
                col,
                badge_pad,
                badge_radius,
                grid_w,
            );
        }
        if let Some(uma) = uma {
            for (label, grade) in [
                (set.surface.label(), uma.aptitude.surface(set.surface)),
                (set.distance.label(), uma.aptitude.distance(set.distance)),
                (set.style.short(), uma.aptitude.style(set.style)),
            ] {
                let col = crate::ui_util::grade_color(grade);
                deck_pill(
                    ui,
                    &format!("{label} {grade}"),
                    small_font,
                    col,
                    apt_pad,
                    badge_radius,
                    grid_w,
                );
            }
        }
    });

    let mut meta_parts: Vec<String> = Vec::new();
    if uma.is_some() && set.inferred_goal {
        meta_parts.push(t!("(auto-selected)").to_string());
    }
    let tally = deck_tally(app, set);
    if !tally.is_empty() {
        meta_parts.push(tally);
    }
    if !meta_parts.is_empty() {
        ui.add_space(row_gap);
        ui.add(
            egui::Label::new(
                RichText::new(meta_parts.join(" · "))
                    .size(small_font)
                    .color(p.weak),
            )
            .wrap(),
        );
    }
}

fn deck_tally(app: &App, set: &DeckSetVisual) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for card in &set.cards {
        let Some(info) = app.kb.cards.get(&card.id) else {
            continue;
        };
        if let Some(entry) = counts.iter_mut().find(|(k, _)| *k == info.kind) {
            entry.1 += 1;
        } else {
            counts.push((info.kind.clone(), 1));
        }
    }
    let mut parts: Vec<String> = counts
        .iter()
        .map(|(kind, n)| format!("{} {} {}", type_icon(kind), n, kind))
        .collect();
    if set.friend.is_some() {
        parts.push(t!("+ 1 Friend").to_string());
    }
    parts.join(" · ")
}

#[allow(clippy::too_many_arguments)]
fn draw_slot(
    ui: &mut egui::Ui,
    app: &App,
    slot_index: usize,
    slot: Option<&DeckSlotVisual>,
    is_friend: bool,
    allow_lb_adjust: bool,
    scenario: &str,
    geo: &DeckGeometry,
    missing: &mut Vec<u32>,
    action: &mut Option<DeckSetAction>,
) {
    let p = pal(ui);
    let scale = geo.scale;
    let card_w = geo.card_w;
    let sense = if allow_lb_adjust && slot.is_some() {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(geo.tile, sense);
    let art = Rect::from_min_size(rect.min, vec2(card_w, geo.tile.y - geo.info_h));
    let info = Rect::from_min_max(pos2(rect.left(), art.bottom()), rect.max);
    let corner = (8.0 * scale).round().max(5.0) as u8;
    let pad_x = (6.0 * scale).max(4.0);
    let Some(slot) = slot else {
        if ui.is_rect_visible(rect) {
            ui.painter()
                .rect_filled(art, CornerRadius::same(corner), p.raised);
            ui.painter().rect_stroke(
                art,
                CornerRadius::same(corner),
                Stroke::new(1.0, p.border),
                StrokeKind::Inside,
            );
            ui.painter().text(
                art.center(),
                Align2::CENTER_CENTER,
                "—",
                FontId::proportional(font_px(18.0, scale, 12.0)),
                p.weak,
            );
        }
        return;
    };
    if !ui.is_rect_visible(rect) {
        return;
    }
    let info_card = app.kb.cards.get(&slot.id);
    let kind = info_card.map_or("", |c| c.kind.as_str());
    let top_round = CornerRadius {
        nw: corner,
        ne: corner,
        sw: 0,
        se: 0,
    };
    match app.art_uri("cards", slot.id) {
        Some(uri) => {
            egui::Image::new(uri)
                .corner_radius(top_round)
                .paint_at(ui, art);
        }
        None => {
            missing.push(slot.id);
            placeholder(
                ui.painter(),
                art,
                type_color_str(kind),
                info_card.map_or("", |c| c.uma.as_str()),
            );
        }
    }
    let bottom_round = CornerRadius {
        nw: 0,
        ne: 0,
        sw: corner,
        se: corner,
    };
    ui.painter().rect_filled(info, bottom_round, p.raised);
    ui.painter().rect_stroke(
        info,
        bottom_round,
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    let accent = type_color_str(kind);
    ui.painter().rect_filled(
        Rect::from_min_size(info.min, vec2(card_w, (3.0 * scale).max(2.0))),
        CornerRadius::same(1),
        accent,
    );
    if is_friend {
        let glow = p.good;
        ui.painter().rect_stroke(
            rect.expand((1.5 * scale).max(1.0)),
            CornerRadius::same((10.0 * scale).round().max(6.0) as u8),
            Stroke::new((2.5 * scale).max(1.5), glow),
            StrokeKind::Outside,
        );
        ui.painter().rect_stroke(
            art,
            CornerRadius::same(corner),
            Stroke::new(1.0, p.gold),
            StrokeKind::Inside,
        );
        let text_color = crate::charts::ink_on(glow);
        let galley = ui.painter().layout_no_wrap(
            t!("🤝 Friend").to_string(),
            FontId::proportional(font_px(10.5, scale, 9.0)),
            text_color,
        );
        let ribbon_size = galley.size() + vec2((10.0 * scale).max(6.0), (4.0 * scale).max(2.4));
        let ribbon = Rect::from_min_size(
            pos2(
                art.center().x - ribbon_size.x / 2.0,
                art.bottom() - ribbon_size.y - (3.0 * scale).max(2.0),
            ),
            ribbon_size,
        );
        ui.painter().rect_filled(
            ribbon,
            CornerRadius::same((7.0 * scale).round().max(4.0) as u8),
            glow,
        );
        ui.painter()
            .galley(ribbon.center() - galley.size() / 2.0, galley, text_color);
    } else {
        ui.painter().rect_stroke(
            art,
            CornerRadius::same(corner),
            Stroke::new(1.0, p.border.gamma_multiply(0.8)),
            StrokeKind::Inside,
        );
    }
    if slot.is_scenario_core {
        // Placed top-left so a borrowed scenario core card displays both badges cleanly.
        let text_color = crate::charts::ink_on(p.gold);
        let galley = ui.painter().layout_no_wrap(
            t!("⭐ Scenario").to_string(),
            FontId::proportional(font_px(9.5, scale, 8.0)),
            text_color,
        );
        let pad = vec2((7.0 * scale).max(4.5), (3.0 * scale).max(2.0));
        let badge_size = galley.size() + pad * 2.0;
        let offset = (4.0 * scale).max(2.5);
        let max_w = (art.width() - offset * 2.0).max(16.0);
        let badge_rect = Rect::from_min_size(
            pos2(art.left() + offset, art.top() + offset),
            vec2(badge_size.x.min(max_w), badge_size.y),
        );
        ui.painter().rect_filled(
            badge_rect,
            CornerRadius::same((6.0 * scale).round().max(4.0) as u8),
            p.gold,
        );
        if badge_size.x > max_w {
            let inner = Rect::from_min_max(
                pos2(badge_rect.left() + pad.x * 0.5, badge_rect.top()),
                pos2(badge_rect.right() - pad.x * 0.5, badge_rect.bottom()),
            );
            paint_text_elided(
                ui.painter(),
                inner,
                t!("⭐ Scenario"),
                FontId::proportional(font_px(9.5, scale, 8.0)),
                text_color,
            );
        } else {
            ui.painter().galley(
                badge_rect.center() - galley.size() / 2.0,
                galley,
                text_color,
            );
        }
    }
    if !is_friend && !slot.owned {
        // Subtle bottom-right cue so unowned preview slots stand apart from owned cards.
        let text_color = egui::Color32::WHITE;
        let tag_font = font_px(8.8, scale, 7.5);
        let galley = ui.painter().layout_no_wrap(
            t!("Unowned").to_string(),
            FontId::proportional(tag_font),
            text_color,
        );
        let pad = vec2((5.0 * scale).max(3.5), (2.2 * scale).max(1.6));
        let tag_size = galley.size() + pad * 2.0;
        let offset = (3.5 * scale).max(2.0);
        let tag_rect = Rect::from_min_size(
            pos2(
                art.right() - tag_size.x - offset,
                art.bottom() - tag_size.y - offset,
            ),
            tag_size,
        );
        ui.painter().rect_filled(
            tag_rect,
            CornerRadius::same((5.0 * scale).round().max(4.0) as u8),
            egui::Color32::from_black_alpha(190),
        );
        ui.painter()
            .galley(tag_rect.center() - galley.size() / 2.0, galley, text_color);
    }
    let icon_font = font_px(12.0, scale, 10.5);
    let level_font = font_px(9.2, scale, 8.0);
    let name_font = font_px(11.5, scale, 10.5);
    let title_font = font_px(9.5, scale, 8.5);
    let lb_r = font_px(4.3, scale, 3.2);
    let lb_step = 2.0 * lb_r + 2.5;
    let lb_left = (20.0 * scale).max(16.0);
    let line1 = info.top() + geo.info_h * (15.5 / BASE_INFO_H);
    let name_y = info.top() + geo.info_h * (33.0 / BASE_INFO_H);
    let title_y = info.top() + geo.info_h * (47.0 / BASE_INFO_H);
    ui.painter().text(
        pos2(info.left() + pad_x, line1),
        Align2::LEFT_CENTER,
        type_icon(kind),
        FontId::proportional(icon_font),
        accent,
    );
    let lb_rect = Rect::from_min_max(
        pos2(info.left() + lb_left - 2.0, info.top() + 2.0),
        pos2(
            info.left() + lb_left + 4.0 * lb_step + 2.0,
            line1 + lb_r + 6.0,
        ),
    );
    let mut display_lb = slot.lb.min(4);
    if allow_lb_adjust
        && let Some(pos) = resp.hover_pos()
        && lb_rect.contains(pos)
    {
        let idx = ((pos.x - (info.left() + lb_left)) / lb_step)
            .floor()
            .clamp(0.0, 3.0) as u8;
        let next = if slot.lb == idx + 1 { idx } else { idx + 1 };
        display_lb = next;
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        if resp.clicked() && next != slot.lb {
            *action = Some(DeckSetAction::AdjustSlotLb {
                slot_index,
                card_id: slot.id,
                new_lb: next,
            });
        }
    }
    draw_lb(
        ui.painter(),
        pos2(info.left() + lb_left, line1),
        display_lb,
        lb_r,
    );
    let lb_text = lb_label(slot.lb);
    let lvl = format!("{lb_text}·{}", slot.level);
    let lvl_color = if slot.lb >= 4 {
        readable(ui, p.gold)
    } else if is_friend {
        readable(ui, p.good)
    } else {
        lb_color(ui, slot.lb)
    };
    ui.painter().text(
        pos2(info.right() - pad_x, line1),
        Align2::RIGHT_CENTER,
        lvl,
        FontId::proportional(level_font),
        lvl_color,
    );
    let uma_name = info_card.map_or(format!("Card {}", slot.id), |c| c.uma.clone());
    ui.painter().text(
        pos2(info.left() + pad_x, name_y),
        Align2::LEFT_CENTER,
        truncate(&uma_name, (card_w / (name_font * 0.65)).max(1.0) as usize),
        FontId::proportional(name_font),
        p.text,
    );
    let title = info_card.map_or(String::new(), |c| format!("[{}]", c.title));
    ui.painter().text(
        pos2(info.left() + pad_x, title_y),
        Align2::LEFT_CENTER,
        truncate(&title, (card_w / (title_font * 0.7)).max(1.0) as usize),
        FontId::proportional(title_font),
        p.weak,
    );
    resp.on_hover_ui(|ui| slot_tooltip(ui, app, slot, is_friend, allow_lb_adjust, scenario));
}

fn card_effect_line(app: &App, id: u32, level: u32) -> String {
    let Some(info) = app.kb.cards.get(&id) else {
        return String::new();
    };
    crate::tab_cards::FX
        .iter()
        .filter(|f| f.5)
        .filter_map(|f| {
            let v = info.effect(f.0, level)?;
            (v != 0).then(|| format!("{} {v}{}", t!(f.2), f.4))
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn slot_tooltip(
    ui: &mut egui::Ui,
    app: &App,
    slot: &DeckSlotVisual,
    is_friend: bool,
    allow_lb_adjust: bool,
    scenario: &str,
) {
    let p = pal(ui);
    ui.set_max_width(360.0);
    let Some(info) = app.kb.cards.get(&slot.id) else {
        ui.label(format!("Card {}", slot.id));
        return;
    };
    ui.label(semibold(format!("{} [{}]", info.uma, info.title), size::MD));
    if slot.is_scenario_core {
        ui.label(
            RichText::new(t!("⭐ Mandatory scenario core card"))
                .size(size::SM)
                .color(readable(ui, p.gold)),
        );
        if !scenario.is_empty()
            && let Some((sc, _)) = app.kb.resolve_scenario_spec(scenario)
            && let Some(core) = sc.core_support_for(&info.uma, &info.kind)
            && !core.note.is_empty()
        {
            ui.label(
                RichText::new(&core.note)
                    .size(size::XS)
                    .color(p.weak),
            );
        }
    }
    let lb_txt = lb_label(slot.lb);
    let state = if is_friend {
        tf!("Borrowed from a friend · {} · Lv {}", lb_txt, slot.level)
    } else if slot.owned {
        tf!("Owned · {} · Lv {}", lb_txt, slot.level)
    } else {
        tf!("Not owned · {} · Lv {}", lb_txt, slot.level)
    };
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        lb_widget(ui, slot.lb, 5.5);
        ui.label(
            RichText::new(format!("{} {} · {state}", info.rarity, info.kind))
                .size(size::SM)
                .color(p.weak),
        );
    });
    if allow_lb_adjust {
        ui.label(
            RichText::new(t!("Click the diamonds on this card to preview What-If LB."))
                .size(size::XS)
                .color(readable(ui, p.accent)),
        );
    }
    let current = card_effect_line(app, slot.id, u32::from(slot.level));
    if !current.is_empty() {
        ui.label(RichText::new(current.clone()).size(size::SM));
    }
    if slot.lb < 4 {
        let max_level = Rarity::from_id(slot.id).map_or(50, |r| u32::from(r.max_level(4)));
        let mlb = card_effect_line(app, slot.id, max_level);
        if !mlb.is_empty() && mlb != current {
            ui.label(
                RichText::new(tf!("At MLB (Lv {}): {}", max_level, mlb))
                    .size(size::SM)
                    .color(readable(ui, p.good)),
            );
        }
    }
    if let Some(u) = &info.unique {
        let fx: Vec<String> = u
            .effects
            .iter()
            .map(|e| format!("{} {}", e.name, e.value))
            .collect();
        if u32::from(slot.level) >= u.level {
            ui.label(
                RichText::new(tf!("Unique effect (Lv {}+): {}", u.level, fx.join(", ")))
                    .size(size::SM)
                    .color(readable(ui, p.accent)),
            );
        } else {
            ui.label(
                RichText::new(tf!("Unique effect locked until Lv {}", u.level))
                    .size(size::SM)
                    .color(readable(ui, p.warn)),
            );
        }
    }
    if !info.hints.is_empty() {
        let names: Vec<String> = info
            .hints
            .iter()
            .map(|id| app.kb.skill_name(*id))
            .collect();
        ui.label(
            RichText::new(tf!("Skill hints: {}", names.join(" · ")))
                .size(size::SM)
                .color(p.weak),
        );
    }
    if !info.event_skills.is_empty() {
        let names: Vec<String> = info
            .event_skills
            .iter()
            .map(|id| app.kb.skill_name(*id))
            .collect();
        ui.label(
            RichText::new(tf!("Event skills: {}", names.join(" · ")))
                .size(size::SM)
                .color(p.weak),
        );
    }
    if !slot.role_reason.is_empty() {
        ui.label(
            RichText::new(tf!("Why: {}", slot.role_reason))
                .size(size::XS)
                .color(p.weak),
        );
    }
    if !slot.stat_summary.is_empty() {
        ui.label(RichText::new(tf!("Stats: {}", slot.stat_summary)).size(size::SM));
    }
    if !slot.skill_summary.is_empty() {
        ui.label(
            RichText::new(tf!("Skills: {}", slot.skill_summary))
                .size(size::SM)
                .color(p.weak),
        );
    }
    if let Some(score) = slot.card_score {
        ui.label(
            RichText::new(tf!("Card score: {}", format!("{:.0}", score)))
                .size(size::XS)
                .color(p.weak),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::{Distance, Style, Surface};
    use crate::theme::Mode;

    struct ResetLang;

    impl Drop for ResetLang {
        fn drop(&mut self) {
            crate::lang::set(crate::lang::Lang::En);
        }
    }

    fn sample_set(app: &App) -> DeckSetVisual {
        let slots: Vec<DeckSlotVisual> = app
            .kb
            .cards
            .values()
            .take(6)
            .map(|c| DeckSlotVisual {
                id: c.id,
                lb: 4,
                level: 50,
                owned: true,
                role_reason: String::new(),
                ..Default::default()
            })
            .collect();
        let mut iter = slots.into_iter();
        let cards: Vec<DeckSlotVisual> = iter.by_ref().take(5).collect();
        let friend = iter.next();
        DeckSetVisual {
            title: t!("Deck").to_string(),
            uma_id: 0,
            style: Style::Pace,
            surface: Surface::Turf,
            distance: Distance::Mile,
            scenario: String::new(),
            inferred_goal: false,
            cards,
            friend,
            expected_stats: None,
            expected_sp: None,
            claim_basis: String::new(),
            ..Default::default()
        }
    }

    #[test]
    fn encyclopedia_scale_shrinks_deck_by_40_percent() {
        let full = DeckGeometry::new(1080.0, 1.0);
        let compact = DeckGeometry::new(1080.0, ENCYCLOPEDIA_DECK_SCALE);
        assert!((full.card_w - 190.0).abs() < 0.5, "full card_w {}", full.card_w);
        assert!(
            (compact.card_w - 114.0).abs() < 0.5,
            "compact card_w {}",
            compact.card_w
        );
        assert!(
            (compact.card_w / full.card_w - 0.60).abs() < 0.01,
            "wrapper ratio {}",
            compact.card_w / full.card_w
        );
        let grid_h = |geo: &DeckGeometry| 2.0 * geo.tile.y + geo.gap;
        let shrink = 1.0 - grid_h(&compact) / grid_h(&full);
        assert!(
            (0.35..=0.40).contains(&shrink),
            "grid height shrink {shrink}"
        );
        assert!((scaled_deck_width(1080.0, ENCYCLOPEDIA_DECK_SCALE) - compact.frame_w()).abs() < 0.01);
        let narrow = DeckGeometry::new(300.0, ENCYCLOPEDIA_DECK_SCALE);
        assert!(
            narrow.frame_w() <= 300.0,
            "narrow frame width {}",
            narrow.frame_w()
        );
    }

    #[test]
    fn scaled_deck_renders_six_slots_ribbon_and_apply() {
        let _lang = ResetLang;
        crate::lang::set(crate::lang::Lang::En);
        let mut app = App::for_tests();
        let set = sample_set(&app);
        assert_eq!(set.cards.len(), 5);
        assert!(set.friend.is_some());
        for scale in [1.0f32, ENCYCLOPEDIA_DECK_SCALE] {
            for mode in [Mode::Dark, Mode::Light] {
                let ctx = egui::Context::default();
                crate::theme::install(&ctx, mode);
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        vec2(1200.0, 1000.0),
                    )),
                    ..Default::default()
                };
                let out = crate::ui_util::test_frame(&ctx, input, |ui| {
                    ui.set_width(1200.0);
                    let _ = draw_ingame_deck_set_scaled(ui, &mut app, &set, true, scale);
                });
                let context = format!("scale {scale} {mode:?}");
                let geo = DeckGeometry::new(1200.0, scale);
                let corner = (8.0 * scale).round().max(5.0) as u8;
                let frame_radius = (12.0 * scale).round().max(10.0) as u8;
                let mut info_rects = Vec::new();
                let mut frames = Vec::new();
                let mut texts = Vec::new();
                for s in &out.shapes {
                    match &s.shape {
                        egui::Shape::Rect(r) => {
                            if r.corner_radius.nw == 0
                                && r.corner_radius.ne == 0
                                && r.corner_radius.sw == corner
                                && r.corner_radius.se == corner
                                && r.stroke.width == 0.0
                            {
                                info_rects.push(r.rect);
                            }
                            if r.corner_radius == CornerRadius::same(frame_radius)
                                && r.stroke.width > 0.0
                            {
                                frames.push(r.rect);
                            }
                        }
                        egui::Shape::Text(t) => texts.push((
                            t.galley.text().to_string(),
                            Rect::from_min_size(t.pos, t.galley.size()),
                        )),
                        _ => {}
                    }
                }
                assert_eq!(info_rects.len(), 6, "{context}: six card slots");
                for rect in &info_rects {
                    assert!(
                        (rect.width() - geo.card_w).abs() < 0.5,
                        "{context}: slot width {} vs {}",
                        rect.width(),
                        geo.card_w
                    );
                }
                assert_eq!(frames.len(), 1, "{context}: one deck frame");
                assert!(
                    (frames[0].width() - geo.frame_w()).abs() < 6.0,
                    "{context}: frame width {} vs {}",
                    frames[0].width(),
                    geo.frame_w()
                );
                assert!(
                    texts.iter().any(|(t, _)| t == "🤝 Friend"),
                    "{context}: friend ribbon missing"
                );
                assert!(
                    texts.iter().any(|(t, _)| t == "📋 Apply to Planner"),
                    "{context}: apply button missing"
                );
                for (text, rect) in &texts {
                    assert!(
                        frames[0].expand(1.0).contains_rect(*rect),
                        "{context}: text '{text}' at {rect:?} escapes frame {:?}",
                        frames[0]
                    );
                }
            }
        }
    }

    #[test]
    fn decks_stack_vertically_inside_horizontal_row() {
        let _lang = ResetLang;
        crate::lang::set(crate::lang::Lang::En);
        let mut app = App::for_tests();
        let mut set = sample_set(&app);
        let uma = app
            .kb
            .umas
            .values()
            .find(|u| u.aptitude.surface(set.surface) == "A")
            .expect("knowledge has an uma with A surface aptitude");
        set.uma_id = uma.id;
        set.claim_basis = "data".to_string();
        let badges = [
            format!("{} {}", set.surface.label(), uma.aptitude.surface(set.surface)),
            format!("{} {}", set.distance.label(), uma.aptitude.distance(set.distance)),
            format!("{} {}", set.style.short(), uma.aptitude.style(set.style)),
        ];
        for count in [1usize, 2] {
            for scale in [ENCYCLOPEDIA_DECK_SCALE, ASK_DECK_SCALE] {
                for mode in [Mode::Dark, Mode::Light] {
                    let ctx = egui::Context::default();
                    crate::theme::install(&ctx, mode);
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(1200.0, 1000.0),
                        )),
                        ..Default::default()
                    };
                    let sets: Vec<DeckSetVisual> = (0..count)
                        .map(|i| {
                            let mut s = set.clone();
                            s.title = format!("Deck {i}");
                            s
                        })
                        .collect();
                    let out = crate::ui_util::test_frame(&ctx, input, |ui| {
                        ui.set_width(1200.0);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            for s in &sets {
                                let _ = draw_ingame_deck_set_scaled(ui, &mut app, s, true, scale);
                            }
                        });
                    });
                    let context = format!("count {count} scale {scale} {mode:?}");
                    let geo = DeckGeometry::new(1200.0, scale);
                    let art_h = geo.tile.y - geo.info_h;
                    let small_font = font_px(size::XS, scale, 9.0);
                    let corner = (8.0 * scale).round().max(5.0) as u8;
                    let frame_radius = (12.0 * scale).round().max(10.0) as u8;
                    let mut frames = Vec::new();
                    let mut info_rects = Vec::new();
                    let mut texts: Vec<(String, Rect)> = Vec::new();
                    for s in &out.shapes {
                        match &s.shape {
                            egui::Shape::Rect(r) => {
                                if r.corner_radius.nw == 0
                                    && r.corner_radius.ne == 0
                                    && r.corner_radius.sw == corner
                                    && r.corner_radius.se == corner
                                    && r.stroke.width == 0.0
                                {
                                    info_rects.push(r.rect);
                                }
                                if r.corner_radius == CornerRadius::same(frame_radius)
                                    && r.stroke.width > 0.0
                                {
                                    frames.push(r.rect);
                                }
                            }
                            egui::Shape::Text(t) => texts.push((
                                t.galley.text().to_string(),
                                Rect::from_min_size(t.pos, t.galley.size()),
                            )),
                            _ => {}
                        }
                    }
                    assert_eq!(frames.len(), count, "{context}: deck frames");
                    assert_eq!(info_rects.len(), 6 * count, "{context}: card slots");
                    frames.sort_by(|a, b| a.left().total_cmp(&b.left()));
                    for pair in frames.windows(2) {
                        assert!(
                            pair[0].right() <= pair[1].left() + 0.5,
                            "{context}: deck frames overlap horizontally"
                        );
                        assert!(
                            (pair[0].width() - pair[1].width()).abs() < 0.5,
                            "{context}: frame widths {} vs {}",
                            pair[0].width(),
                            pair[1].width()
                        );
                    }
                    for (i, frame) in frames.iter().enumerate() {
                        let mut slots: Vec<Rect> = info_rects
                            .iter()
                            .copied()
                            .filter(|r| frame.contains(r.center()))
                            .collect();
                        assert_eq!(slots.len(), 6, "{context}: frame {i} slots");
                        slots.sort_by(|a, b| {
                            a.top().total_cmp(&b.top()).then(a.left().total_cmp(&b.left()))
                        });
                        let row0 = &slots[..3];
                        let row1 = &slots[3..];
                        for row in [row0, row1] {
                            for r in row {
                                assert!(
                                    (r.top() - row[0].top()).abs() < 0.5,
                                    "{context}: frame {i} cards not on one row"
                                );
                            }
                            let xs: Vec<f32> = row.iter().map(|r| r.left()).collect();
                            assert!(
                                xs[1] - xs[0] > geo.card_w * 0.5
                                    && xs[2] - xs[1] > geo.card_w * 0.5,
                                "{context}: frame {i} cards overlap in one column"
                            );
                        }
                        let row0_bottom = row0.iter().map(|r| r.bottom()).fold(f32::MIN, f32::max);
                        let row1_bottom = row1.iter().map(|r| r.bottom()).fold(f32::MIN, f32::max);
                        assert!(
                            row0_bottom < row1[0].top(),
                            "{context}: frame {i} rows 0 and 1 share one line"
                        );
                        let frame_texts: Vec<(&str, Rect)> = texts
                            .iter()
                            .filter(|(_, r)| frame.contains(r.center()))
                            .map(|(t, r)| (t.as_str(), *r))
                            .collect();
                        let row0_tile_top = row0[0].top() - art_h;
                        let header_bottom = frame_texts
                            .iter()
                            .filter(|(_, r)| r.bottom() <= row0_tile_top + 0.5)
                            .map(|(_, r)| r.bottom())
                            .fold(f32::NEG_INFINITY, f32::max);
                        assert!(
                            header_bottom.is_finite() && header_bottom <= row0_tile_top + 0.5,
                            "{context}: frame {i} header bottom {header_bottom} vs row 0 top {row0_tile_top}"
                        );
                        let find = |needle: &str| {
                            frame_texts
                                .iter()
                                .find(|(t, _)| t.contains(needle))
                                .map(|(_, r)| *r)
                                .unwrap_or_else(|| {
                                    panic!("{context}: frame {i} missing text {needle:?}")
                                })
                        };
                        let basis = find("Basis: data");
                        let apply = find("📋 Apply to Planner");
                        for (name, rect) in [("basis", basis), ("apply", apply)] {
                            assert!(
                                rect.top() >= row1_bottom - 0.5,
                                "{context}: frame {i} {name} sits beside the grid"
                            );
                        }
                        for badge in &badges {
                            let rect = frame_texts
                                .iter()
                                .find(|(t, _)| t == badge)
                                .map(|(_, r)| *r)
                                .unwrap_or_else(|| {
                                    panic!("{context}: frame {i} missing badge {badge:?}")
                                });
                            assert!(
                                rect.height() < 2.2 * small_font && rect.width() > rect.height(),
                                "{context}: frame {i} badge {badge:?} squished to {:?}",
                                rect.size()
                            );
                        }
                        for (name, rect, line_h) in [
                            ("basis", basis, small_font),
                            ("apply", apply, font_px(12.5, scale, 10.0)),
                        ] {
                            assert!(
                                rect.height() < 2.2 * line_h && rect.width() > rect.height(),
                                "{context}: frame {i} {name} squished to {:?}",
                                rect.size()
                            );
                        }
                    }
                }
            }
        }
    }

    /// A deck carrying every Phase 6 deep-analysis field, for rendering checks.
    fn deep_sample_set(app: &App) -> DeckSetVisual {
        let mut set = sample_set(app);
        set.scenario = "URA Finale".to_string();
        set.engine_label = "AI Deep Analysis · Test provider".to_string();
        set.is_ai = true;
        set.ai_notice = Some(
            t!("No AI provider is configured; using the deep local analysis.").to_string(),
        );
        set.synergy_verdict = t!("Strong front-loaded speed deck").to_string();
        set.strengths = vec![t!("Three Speed cards").to_string()];
        set.warnings = vec![t!("Low Stamina").to_string()];
        set.top_skills = vec![t!("Corner Acceleration").to_string()];
        set.deck_score = Some(87.5);
        for slot in set.cards.iter_mut().chain(set.friend.iter_mut()) {
            slot.stat_summary = tf!("{} +42", t!("Speed"));
            slot.skill_summary = t!("Corner Acceleration").to_string();
            slot.card_score = Some(91.0);
        }
        set
    }

    #[test]
    fn legacy_deck_json_without_deep_fields_deserializes_with_defaults() {
        let set: DeckSetVisual = serde_json::from_str(
            r#"{"title":"Deck","cards":[{"id":30028,"lb":4,"level":50,"owned":true,"role_reason":""}],"friend":null}"#,
        )
        .expect("legacy deck JSON still deserializes");
        assert_eq!(set.title, "Deck");
        assert_eq!(set.cards.len(), 1);
        assert_eq!(set.cards[0].id, 30028);
        assert_eq!(set.cards[0].lb, 4);
        assert!(set.friend.is_none());
        assert!(set.engine_label.is_empty());
        assert!(!set.is_ai);
        assert!(set.ai_notice.is_none());
        assert!(set.synergy_verdict.is_empty());
        assert!(set.strengths.is_empty());
        assert!(set.warnings.is_empty());
        assert!(set.top_skills.is_empty());
        assert!(set.deck_score.is_none());
        assert!(set.cards[0].stat_summary.is_empty());
        assert!(set.cards[0].skill_summary.is_empty());
        assert!(set.cards[0].card_score.is_none());
    }

    #[test]
    fn deep_analysis_fields_render_inside_the_deck_frame() {
        let _lang = ResetLang;
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            crate::lang::set(lang);
            let mut app = App::for_tests();
            let set = deep_sample_set(&app);
            let engine_label = set.engine_label.clone();
            for scale in [ENCYCLOPEDIA_DECK_SCALE, ASK_DECK_SCALE] {
                for mode in [Mode::Dark, Mode::Light] {
                    let ctx = egui::Context::default();
                    crate::theme::install(&ctx, mode);
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(1200.0, 1000.0),
                        )),
                        ..Default::default()
                    };
                    let out = crate::ui_util::test_frame(&ctx, input, |ui| {
                        ui.set_width(1200.0);
                        let _ = draw_ingame_deck_set_scaled(ui, &mut app, &set, true, scale);
                    });
                    let context = format!("{lang:?} scale {scale} {mode:?}");
                    let frame_radius = (12.0 * scale).round().max(10.0) as u8;
                    let mut frames = Vec::new();
                    let mut texts: Vec<(String, Rect)> = Vec::new();
                    for s in &out.shapes {
                        match &s.shape {
                            egui::Shape::Rect(r) => {
                                if r.corner_radius == CornerRadius::same(frame_radius)
                                    && r.stroke.width > 0.0
                                {
                                    frames.push(r.rect);
                                }
                            }
                            egui::Shape::Text(t) => texts.push((
                                t.galley.text().to_string(),
                                Rect::from_min_size(t.pos, t.galley.size()),
                            )),
                            _ => {}
                        }
                    }
                    assert_eq!(frames.len(), 1, "{context}: one deck frame");
                    assert!(
                        texts.iter().any(|(t, _)| t == &engine_label),
                        "{context}: engine badge {engine_label:?} missing"
                    );
                    for (text, rect) in &texts {
                        assert!(
                            frames[0].expand(1.0).contains_rect(*rect),
                            "{context}: text '{text}' at {rect:?} escapes frame {:?}",
                            frames[0]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn full_header_wraps_whole_pills_without_vertical_collapse() {
        let _lang = ResetLang;
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            crate::lang::set(lang);
            let mut app = App::for_tests();
            let mut set = deep_sample_set(&app);
            let uma = app
                .kb
                .umas
                .values()
                .max_by_key(|u| u.name.len() + u.outfit.len())
                .expect("knowledge has at least one uma");
            set.uma_id = uma.id;
            set.title = "Set 1 · Best Overall".to_string();
            set.scenario = "Grandmasters".to_string();
            set.engine_label = "Deep Local Analysis".to_string();
            set.is_ai = false;
            set.inferred_goal = true;
            let expected_pills = [
                set.title.clone(),
                tf!("Scenario: {}", set.scenario),
                set.engine_label.clone(),
                format!("{} {}", set.surface.label(), uma.aptitude.surface(set.surface)),
                format!(
                    "{} {}",
                    set.distance.label(),
                    uma.aptitude.distance(set.distance)
                ),
                format!("{} {}", set.style.short(), uma.aptitude.style(set.style)),
            ];
            for scale in [ENCYCLOPEDIA_DECK_SCALE, ASK_DECK_SCALE] {
                for mode in [Mode::Dark, Mode::Light] {
                    let ctx = egui::Context::default();
                    crate::theme::install(&ctx, mode);
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(1200.0, 1000.0),
                        )),
                        ..Default::default()
                    };
                    let out = crate::ui_util::test_frame(&ctx, input, |ui| {
                        ui.set_width(1200.0);
                        let _ = draw_ingame_deck_set_scaled(ui, &mut app, &set, true, scale);
                    });
                    let context = format!("{lang:?} scale {scale} {mode:?}");
                    let geo = DeckGeometry::new(1200.0, scale);
                    let small_font = font_px(size::XS, scale, 9.0);
                    let art_h = geo.tile.y - geo.info_h;
                    let corner = (8.0 * scale).round().max(5.0) as u8;
                    let frame_radius = (12.0 * scale).round().max(10.0) as u8;
                    let mut frames = Vec::new();
                    let mut info_rects = Vec::new();
                    let mut texts: Vec<(String, Rect)> = Vec::new();
                    for s in &out.shapes {
                        match &s.shape {
                            egui::Shape::Rect(r) => {
                                if r.corner_radius == CornerRadius::same(frame_radius)
                                    && r.stroke.width > 0.0
                                {
                                    frames.push(r.rect);
                                }
                                if r.corner_radius.nw == 0
                                    && r.corner_radius.ne == 0
                                    && r.corner_radius.sw == corner
                                    && r.corner_radius.se == corner
                                    && r.stroke.width == 0.0
                                {
                                    info_rects.push(r.rect);
                                }
                            }
                            egui::Shape::Text(t) => texts.push((
                                t.galley.text().to_string(),
                                Rect::from_min_size(t.pos, t.galley.size()),
                            )),
                            _ => {}
                        }
                    }
                    assert_eq!(frames.len(), 1, "{context}: one deck frame");
                    let frame = frames[0];
                    assert!(
                        (frame.width() - geo.frame_w()).abs() < 6.0,
                        "{context}: frame width {} vs {}",
                        frame.width(),
                        geo.frame_w()
                    );
                    let row0_tile_top = info_rects
                        .iter()
                        .map(|r| r.top() - art_h)
                        .fold(f32::INFINITY, f32::min);
                    let header_h = row0_tile_top - frame.top();
                    assert!(
                        header_h > 0.0 && header_h < 120.0,
                        "{context}: header height {header_h} ballooned"
                    );
                    for pill in &expected_pills {
                        let rect = texts
                            .iter()
                            .find(|(t, _)| t == pill)
                            .map(|(_, r)| *r)
                            .unwrap_or_else(|| panic!("{context}: missing pill {pill:?}"));
                        assert!(
                            rect.height() < 2.2 * small_font && rect.width() > rect.height(),
                            "{context}: pill {pill:?} collapsed vertically: {:?}",
                            rect.size()
                        );
                    }
                    for (text, rect) in &texts {
                        assert!(
                            frame.expand(1.0).contains_rect(*rect),
                            "{context}: text '{text}' at {rect:?} escapes frame {frame:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn interactive_deck_cards_show_actual_lb_and_unowned_tag() {
        let mut app = App::for_tests();
        let ids: Vec<u32> = app.kb.cards.keys().copied().take(6).collect();
        let set = DeckSetVisual {
            title: "LB check".into(),
            uma_id: 0,
            cards: ids[..5]
                .iter()
                .enumerate()
                .map(|(i, &id)| DeckSlotVisual {
                    id,
                    lb: (i as u8).min(4),
                    level: 30 + (i as u8) * 5,
                    owned: i != 0,
                    ..Default::default()
                })
                .collect(),
            friend: Some(DeckSlotVisual {
                id: ids[5],
                lb: 1,
                level: 35,
                owned: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
            for scale in [ENCYCLOPEDIA_DECK_SCALE, ASK_DECK_SCALE] {
                let ctx = egui::Context::default();
                crate::theme::install(&ctx, mode);
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 900.0))),
                    ..Default::default()
                };
                let out = crate::ui_util::test_frame(&ctx, input, |ui| {
                    let _ = draw_ingame_deck_set_interactive(ui, &mut app, &set, true, true, scale);
                });
                let texts: Vec<String> = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                        _ => None,
                    })
                    .collect();
                assert!(texts.iter().any(|t| t == "1LB·35"), "{mode:?} {scale}: missing 1LB·35 friend label: {texts:?}");
                assert!(texts.iter().any(|t| t == "Unowned"), "{mode:?} {scale}: missing Unowned tag: {texts:?}");
                assert!(texts.iter().any(|t| t == "MLB·50"), "{mode:?} {scale}: missing MLB·50 label: {texts:?}");
            }
        }
    }
}
