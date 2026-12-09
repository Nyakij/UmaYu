//! Home, the hub: a greeting with quick actions, the next Champions Meeting as a command centre,
//! the month of events ahead, where you left off, your stable at a glance, and a few daily picks.
//! Its data comes from `home.rs`, rebuilt only when something changes.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke, StrokeKind, pos2,
    vec2,
};

use crate::charts;
use crate::data::{CardType, Rarity, Uma};
use crate::home::{Cat, DateColumn, HomeCache, TimelineItem, TimelineLayout, TimelineStatus};
use crate::knowledge::{Distance, EventPreset, Style, grade_rank};
use crate::tab_planner::Plan;
use crate::theme::{Palette, pal, size};
use crate::ui_util::UiExt;
use crate::ui_util::{badge, semibold, today, type_color, type_icon};
use crate::{App, CareerTab, CollectionTab, Jump, Tab};

/// Segments of a type's bar: SSR MLB, other SSR, SR MLB, other SR.
const SEGMENTS: [(&str, f32); 4] = [
    ("SSR, maxed", 1.0),
    ("SSR", 0.6),
    ("SR, maxed", 0.38),
    ("SR", 0.2),
];

/// The gap between cards in the vertical layout.
const COLUMN_GAP: f32 = 12.0;
/// Height of an event card's banner strip (a ~3.2:1 crop at the column width).
const EVENT_BANNER_HEIGHT: f32 = 84.0;
/// The day-by-day calendar: the month band, the day header under it, and how tall one swimlane of
/// event bars is.
const MONTH_BAND_H: f32 = 19.0;
const DAY_HEADER_H: f32 = 28.0;
const LANE_H: f32 = 52.0;
const LANE_GAP: f32 = 8.0;
/// A bar's inline details drawer: how tall it is when open, and one line of it.
const EXPANDED_H: f32 = 84.0;
const DRAWER_ROW_H: f32 = 15.0;
/// The padding inside a bar, and the narrowest a bar is drawn so a short event stays legible.
const BAR_PAD: f32 = 9.0;
const MIN_EVENT_CARD_W: f32 = 172.0;
/// Quick-search field width, and how far left of the viewport the `Today` line is parked.
const TIMELINE_SEARCH_W: f32 = 220.0;
const TODAY_LEAD: f32 = 0.35;
/// The calendar rail is scrolled by the wheel at this multiplier, and faster while Shift is held.
const WHEEL_HSCROLL_SPEED: f32 = 2.6;
const WHEEL_HSCROLL_FAST: f32 = 4.8;
/// Dragging with the middle button pans this much faster than the pointer moves.
const MIDDLE_DRAG_SPEED: f32 = 2.5;
/// How close to an end of the rail counts as sitting on it, which is what pages two more months.
const EDGE_EPS: f32 = 1.0;
/// The band at each end where the rail draws its paging pill: wide enough that parking the view at
/// an end by wheel or scrollbar leaves the pill visible and clickable, rather than showing it for
/// the single frame between reaching the end and the chunk it already started.
const EDGE_PILL_BAND: f32 = crate::home::DAY_COL_W;
/// An edge pill's height, and the gap above the strip it sits in.
const EDGE_PILL_H: f32 = 22.0;
const EDGE_STRIP_GAP: f32 = 10.0;
/// The strip under the day headers the pill sits in, reserved whether or not it is drawn.
const EDGE_PILL_STRIP: f32 = EDGE_PILL_H + EDGE_STRIP_GAP;
/// A card's footer row height and the gap between its pieces.
const FOOTER_H: f32 = 24.0;
const FOOTER_GAP: f32 = 6.0;
/// The narrowest a card may get in the vertical layout's wrapped rows.
const SECTION_CARD_MIN: f32 = 262.0;

/// How an edge pill of the calendar rail behaves: it pages the window, it is waiting on older
/// pages, or it reports that there is nothing more at that end.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EdgePill {
    Action,
    Loading,
    Note,
}

/// Draws one pill at a rail's end and returns its response. `anchor` is the pill's outer corner:
/// its top-left when `right_aligned` is false, its top-right when it is.
fn edge_pill(
    ui: &egui::Ui,
    anchor: egui::Pos2,
    right_aligned: bool,
    label: &str,
    state: EdgePill,
    p: Palette,
) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), FontId::proportional(size::XS), p.text);
    let width = galley.size().x + 18.0;
    let left = if right_aligned { anchor.x - width } else { anchor.x };
    let rect = Rect::from_min_size(pos2(left, anchor.y), vec2(width, EDGE_PILL_H));
    let resp = ui.interact(
        rect,
        ui.scope_id().with(("timeline_edge", label)),
        Sense::click(),
    );
    if state != EdgePill::Note {
        let (fill, stroke) = match state {
            EdgePill::Action => (p.raised, Stroke::new(1.0, p.border)),
            _ => (p.surface, Stroke::new(1.0, p.border.gamma_multiply(0.6))),
        };
        ui.painter()
            .rect(rect, CornerRadius::same(11), fill, stroke, StrokeKind::Inside);
    }
    let color = if state == EdgePill::Action {
        p.text
    } else {
        p.weak
    };
    ui.painter()
        .galley(rect.center() - galley.size() * 0.5, galley, color);
    if state == EdgePill::Action {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// The widgets below the timeline, in pairs on wide windows.
#[derive(Clone, Copy, PartialEq)]
enum Widget {
    Continue,
    Stable,
    Strength,
    Aptitude,
    UmaOfDay,
    Trainer,
    Showcase,
    Wishlist,
    Tip,
}

impl Widget {
    fn title(self) -> &'static str {
        match self {
            Widget::Continue => "Continue where you left off",
            Widget::Stable => "Your stable",
            Widget::Strength => "Support cards by type",
            Widget::Aptitude => "Who can run where",
            Widget::UmaOfDay => "Uma of the day",
            Widget::Trainer => "Trainer card",
            Widget::Showcase => "Your best cards for the next CM",
            Widget::Wishlist => "Missing pieces",
            Widget::Tip => "Did you know?",
        }
    }

    fn explain(self) -> &'static str {
        match self {
            Widget::Continue => "Your latest plans, race and results.",
            Widget::Stable => {
                "How much of the game you own, and who still has potential to unlock."
            }
            Widget::Strength => {
                "Cards for each stat; brighter segments are stronger, maxed (MLB) SSRs first."
            }
            Widget::Aptitude => {
                "Owned umas with A or better at a distance and a running style. Gaps show at a glance."
            }
            Widget::UmaOfDay => "A different one of yours each day.",
            Widget::Trainer => "Badges for what you've done here.",
            Widget::Showcase => {
                "Owned cards the community meta sheet backs most for the next CM's top style. Community meta: opinion, not game data."
            }
            Widget::Wishlist => {
                "Cards in the community meta sheet's decks for the next CM that you don't own yet. Community meta: opinion, not game data."
            }
            Widget::Tip => "A game fact or term, with where it comes from. A new one each day.",
        }
    }
}

/// A titled card that lifts (shadow and accent border) while the pointer is over it, and with
/// `Some(bottom)` reaches down to that y (for `equal_columns`). Returns where it would end on its own.
fn widget_card(
    ui: &mut egui::Ui,
    title: &str,
    explain: &str,
    bottom: Option<f32>,
    add: impl FnOnce(&mut egui::Ui),
) -> f32 {
    let p = pal(ui);
    let id = ui.make_persistent_id(("lift", title));
    let hovered = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let shadow = if hovered {
        egui::Shadow {
            offset: [0, 4],
            blur: 16,
            spread: 0,
            color: Color32::from_black_alpha(55),
        }
    } else {
        egui::Shadow::NONE
    };
    let mut natural = 0.0;
    let resp = egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(
            1.0,
            if hovered {
                p.accent.gamma_multiply(0.6)
            } else {
                p.border
            },
        ))
        .corner_radius(CornerRadius::same(crate::theme::RADIUS))
        .inner_margin(egui::Margin::same(14))
        .shadow(shadow)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // `ui.columns` lays out justified, which would also justify wrapped text; cards read
            // the same in columns as stacked.
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                if !title.is_empty() {
                    ui.label(semibold(title, size::MD));
                }
                if !explain.is_empty() {
                    ui.add(
                        egui::Label::new(RichText::new(explain).size(size::SM).color(p.weak))
                            .wrap(),
                    );
                }
                if !title.is_empty() {
                    ui.add_space(6.0);
                }
                add(ui);
                natural = ui.min_rect().bottom() + 15.0;
                // Screen coordinates: a card scrolled above the window has a negative bottom, so only a
                // real target stretches it.
                if let Some(bottom) = bottom {
                    let extra = bottom - natural - ui.spacing().item_spacing.y;
                    if extra > 0.5 {
                        ui.allocate_space(vec2(0.0, extra));
                    }
                }
            });
        });
    let now = resp.response.contains_pointer();
    if now != hovered {
        ui.data_mut(|d| d.insert_temp(id, now));
        ui.ctx().request_repaint();
    }
    ui.add_space(12.0);
    natural
}

/// A small clickable pill for the timeline's category filters: an optional series dot, the
/// label, and whether it is the active filter.
fn filter_pill(ui: &mut egui::Ui, label: &str, dot: Option<Color32>, on: bool) -> egui::Response {
    let p = pal(ui);
    let text = RichText::new(label.to_string())
        .size(size::SM)
        .color(if on { p.text } else { p.weak });
    let galley = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    );
    let dot_w = if dot.is_some() { 12.0 } else { 0.0 };
    let desired = vec2(galley.size().x + 20.0 + dot_w, 26.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect(
            rect,
            CornerRadius::same(13),
            if on {
                p.accent.gamma_multiply(if ui.visuals().dark_mode { 0.24 } else { 0.15 })
            } else if resp.hovered() {
                p.hover
            } else {
                p.raised
            },
            Stroke::new(1.0, if on { p.accent_strong } else { p.border }),
            StrokeKind::Inside,
        );
        let mut x = rect.left() + 10.0;
        if let Some(color) = dot {
            painter.circle_filled(pos2(x + 4.0, rect.center().y), 4.0, color);
            x += dot_w;
        }
        painter.galley(
            pos2(x, rect.center().y - galley.size().y / 2.0),
            galley,
            p.text,
        );
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Paints `tex` into `rect` cropped to fill it (no stretching, no letterboxing), through a
/// textured rounded rect so the corners stay clean.
fn paint_cover(ui: &egui::Ui, rect: Rect, tex: &egui::TextureHandle, radius: CornerRadius) {
    let src = tex.size_vec2();
    if src.x <= 0.0 || src.y <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let target = rect.width() / rect.height();
    let source = src.x / src.y;
    let uv = if source > target {
        // Wider than the slot: keep the height, crop the sides.
        let keep = target / source;
        Rect::from_center_size(pos2(0.5, 0.5), vec2(keep, 1.0))
    } else {
        let keep = source / target;
        Rect::from_center_size(pos2(0.5, 0.5), vec2(1.0, keep))
    };
    let shape = egui::epaint::RectShape::filled(rect, radius, Color32::WHITE)
        .with_texture(tex.id(), uv);
    ui.painter().add(egui::Shape::Rect(shape));
}

/// Paints a banner the way a card header wants it: filling the strip when the aspect is close,
/// otherwise the whole artwork centered on a themed strip (so its title is never sliced off).
fn paint_banner(
    ui: &egui::Ui,
    rect: Rect,
    tex: &egui::TextureHandle,
    radius: CornerRadius,
    backdrop: Color32,
) {
    let src = tex.size_vec2();
    if src.x <= 0.0 || src.y <= 0.0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let target = rect.width() / rect.height();
    let source = src.x / src.y;
    if target <= source * 1.25 {
        paint_cover(ui, rect, tex, radius);
        return;
    }
    ui.painter().rect_filled(rect, radius, backdrop);
    let scale = (rect.width() / src.x).min(rect.height() / src.y) * 0.96;
    let size = src * scale;
    let image = Rect::from_center_size(rect.center(), size);
    paint_cover(ui, image, tex, CornerRadius::same(4));
}

/// The banner an event without cached artwork gets: a two-tone strip in its category colour with
/// the category icon and name, so an estimated CM or an offline start still reads as a card.
fn paint_fallback_banner(
    ui: &egui::Ui,
    rect: Rect,
    item: &TimelineItem,
    radius: CornerRadius,
    dark: bool,
) {
    let p = pal(ui);
    let color = charts::series(item.cat.slot(), dark);
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        radius,
        color.gamma_multiply(if dark { 0.22 } else { 0.14 }),
    );
    let top = Rect::from_min_max(rect.left_top(), pos2(rect.right(), rect.center().y));
    painter.rect_filled(
        top,
        CornerRadius {
            nw: radius.nw,
            ne: radius.ne,
            sw: 0,
            se: 0,
        },
        color.gamma_multiply(if dark { 0.30 } else { 0.20 }),
    );
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0, color.gamma_multiply(0.55)),
        StrokeKind::Inside,
    );
    let icon_font = FontId::proportional(22.0);
    painter.text(
        rect.left_center() + vec2(14.0, 0.0),
        Align2::LEFT_CENTER,
        item.cat.icon(),
        icon_font,
        color,
    );
    painter.text(
        rect.left_center() + vec2(44.0, 0.0),
        Align2::LEFT_CENTER,
        t!(item.cat.label()),
        FontId::proportional(12.5),
        p.text,
    );
}

/// A card's identity across frames: its announcement, its name and when it starts.
fn timeline_key(item: &TimelineItem) -> String {
    format!(
        "{}|{}|{}",
        item.article.map_or_else(String::new, |id| id.to_string()),
        item.name,
        item.start
    )
}

/// Whether a timeline entry matches the quick search: its title, category or details.
fn timeline_matches(item: &TimelineItem, query: &str) -> bool {
    let hit = |text: &str| text.to_lowercase().contains(query);
    hit(&item.name)
        || hit(&item.full_title)
        || hit(&item.detail)
        || hit(item.cat.label())
        || hit(t!(item.cat.label()))
}

/// "Starts in 5 days" / "Ends in 3 h 20 min" / "Ended 2 days ago" for a timeline entry.
fn timeline_timing(item: &TimelineItem, now: i64) -> String {
    if item.estimated {
        tf!("Starts {}", crate::live::fmt_until(item.start - now))
    } else if item.end <= now {
        tf!("Ended {}", crate::live::fmt_until(item.end - now))
    } else if item.start <= now {
        tf!("Ends {}", crate::live::fmt_until(item.end - now))
    } else {
        tf!("Starts {}", crate::live::fmt_until(item.start - now))
    }
}

/// A card's date row hover: the exact local and UTC window, then the countdown.
fn timeline_date_tooltip(item: &TimelineItem, now: i64) -> String {
    format!(
        "{} → {}\n{} → {} (UTC)\n{}",
        crate::live::fmt_local(item.start),
        crate::live::fmt_local(item.end),
        crate::live::fmt_utc(item.start),
        crate::live::fmt_utc(item.end),
        timeline_timing(item, now)
    )
}

/// "Tue, Dec 1" for a date column's header.
fn column_title(col: &DateColumn) -> String {
    let (y, m, d) = col.local_ymd;
    crate::live::fmt_column_header(y, m, d, col.weekday)
}

/// "3 events" or "1 event", plus " · 5d later" when the column follows a gap.
fn column_subtitle(col: &DateColumn) -> String {
    let mut text = if col.items.len() == 1 {
        t!("1 event").to_string()
    } else {
        tf!("{} events", col.items.len())
    };
    if let Some(days) = col.gap_days_from_prev
        && days > 0
    {
        text.push_str(" · ");
        text.push_str(&tf!("{}d later", days));
    }
    text
}

/// A calendar day's serial (days since 1970-01-01) in this computer's time zone.
fn local_day_serial(t: i64) -> i64 {
    let (y, m, d, ..) = crate::live::local(t);
    crate::live::days_from_civil(y, m, d)
}

/// Where a moment sits on the day-by-day canvas.
fn time_to_x(t: i64, window_start: i64, day_w: f32) -> f32 {
    ((t - window_start) as f64 / 86_400.0 * f64::from(day_w)) as f32
}

/// The month band and the per-day ticks over the canvas: each month labelled once, each day
/// column numbered, weekends shaded, today's column lifted, and every day's gridline carried down
/// through all the swimlanes.
fn paint_calendar_header(
    painter: &egui::Painter,
    canvas: Rect,
    clip: Rect,
    first_serial: i64,
    days: usize,
    day_w: f32,
    today_serial: i64,
    today_x: f32,
    p: Palette,
) {
    let month_top = canvas.top();
    let day_top = month_top + MONTH_BAND_H;
    let mut i = 0;
    while i < days {
        let (y, m, _) = crate::live::civil_from_days(first_serial + i as i64);
        let mut j = i + 1;
        while j < days {
            let (_, m2, _) = crate::live::civil_from_days(first_serial + j as i64);
            if m2 != m {
                break;
            }
            j += 1;
        }
        let x = canvas.left() + i as f32 * day_w;
        let run_end = canvas.left() + j as f32 * day_w;
        if i > 0 {
            painter.line_segment(
                [pos2(x, month_top), pos2(x, canvas.bottom())],
                Stroke::new(1.0, p.border.gamma_multiply(0.7)),
            );
        }
        // The label holds at the viewport's left edge while its month spans it, so the band always
        // says which month is being read. It steps aside for the `Today` pill.
        let label_x = x.max(clip.left()) + 6.0;
        if run_end > clip.left() && x < clip.right() && (label_x - today_x).abs() > 90.0 {
            painter.text(
                pos2(label_x, month_top + 2.0),
                Align2::LEFT_TOP,
                crate::live::fmt_month_banner(y, m),
                FontId::proportional(11.5),
                p.weak,
            );
        }
        i = j;
    }
    for i in 0..days {
        let serial = first_serial + i as i64;
        let (_, _, d) = crate::live::civil_from_days(serial);
        let weekday = (serial + 4).rem_euclid(7) as u32;
        let x = canvas.left() + i as f32 * day_w;
        if weekday == 0 || weekday == 6 {
            painter.rect_filled(
                Rect::from_min_max(pos2(x, day_top), pos2(x + day_w, canvas.bottom())),
                0,
                p.hover.gamma_multiply(0.5),
            );
        }
        if serial == today_serial {
            painter.rect_filled(
                Rect::from_min_max(pos2(x, month_top), pos2(x + day_w, canvas.bottom())),
                0,
                Color32::from_rgba_unmultiplied(
                    p.accent_strong.r(),
                    p.accent_strong.g(),
                    p.accent_strong.b(),
                    22,
                ),
            );
        }
        painter.line_segment(
            [pos2(x, day_top), pos2(x, canvas.bottom())],
            Stroke::new(1.0, p.border.gamma_multiply(0.35)),
        );
        let tick = crate::live::fmt_day_tick(weekday, d);
        if serial == today_serial {
            let galley =
                painter.layout_no_wrap(tick, FontId::proportional(11.5), p.on_accent);
            let pill = Rect::from_center_size(
                pos2(x + day_w * 0.5, day_top + 12.0),
                vec2(
                    (galley.size().x + 14.0).min(day_w - 8.0),
                    (galley.size().y + 6.0).min(DAY_HEADER_H - 6.0),
                ),
            );
            painter.rect_filled(pill, CornerRadius::same(9), p.accent);
            painter.galley(
                pos2(
                    pill.center().x - galley.size().x * 0.5,
                    pill.center().y - galley.size().y * 0.5,
                ),
                galley,
                p.on_accent,
            );
        } else {
            painter.text(
                pos2(x + day_w * 0.5, day_top + 5.0),
                Align2::CENTER_TOP,
                tick,
                FontId::proportional(11.5),
                p.text,
            );
        }
    }
    for y in [day_top, day_top + DAY_HEADER_H] {
        painter.line_segment(
            [pos2(canvas.left(), y), pos2(canvas.right(), y)],
            Stroke::new(1.0, p.border),
        );
    }
}

/// Paints `text` on one line inside `rect`, elided with `…` when it does not fit, and returns the
/// rect it covered so the caller can attach hover or click behaviour.
fn paint_text_elided(
    painter: &egui::Painter,
    rect: Rect,
    text: &str,
    font: FontId,
    color: Color32,
) -> Rect {
    if rect.width() <= 1.0 {
        return rect;
    }
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping {
        max_width: rect.width(),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = painter.layout_job(job);
    let pos = pos2(rect.left(), rect.center().y - galley.size().y * 0.5);
    painter.galley(pos, galley.clone(), color);
    Rect::from_min_size(pos, galley.size())
}

/// One event bar of the day-by-day canvas, from its exact start to its exact end: its title, its
/// exact times, where it stands (ended, live with its elapsed progress, or upcoming) and a tick per
/// milestone. Its content is held inside the viewport when the bar is wider than it, and `reserved`
/// is the width its buttons will take out of the second line.
fn paint_timeline_bar(
    painter: &egui::Painter,
    item: &TimelineItem,
    rect: Rect,
    clip: Rect,
    now: i64,
    dark: bool,
    p: Palette,
    window_start: i64,
    day_w: f32,
    reserved: f32,
    span_frac: f32,
) {
    let status = item.status(now);
    let color = charts::series(item.cat.slot(), dark);
    let radius = CornerRadius::same(8);
    let ended = status == TimelineStatus::Ended;
    painter.rect_filled(rect, radius, if ended { p.surface } else { p.raised });
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(
            1.0,
            if ended {
                p.border.gamma_multiply(0.55)
            } else {
                p.border
            },
        ),
        StrokeKind::Inside,
    );
    // The category's colour down the leading edge: dim once it ended, the accent while it runs.
    painter.rect_filled(
        Rect::from_min_size(
            rect.min + vec2(0.0, 3.0),
            vec2(3.0, (rect.height() - 6.0).max(0.0)),
        ),
        CornerRadius::same(2),
        match status {
            TimelineStatus::Ended => color.gamma_multiply(0.4),
            TimelineStatus::Live => p.accent,
            TimelineStatus::Upcoming => color,
        },
    );
    // A live bar fills up to now, so its progress is read at a glance.
    if status == TimelineStatus::Live && item.end > item.start {
        let frac =
            ((now - item.start) as f32 / (item.end - item.start) as f32).clamp(0.0, 1.0);
        painter.rect_filled(
            Rect::from_min_size(
                pos2(rect.left(), rect.bottom() - 3.0),
                vec2(rect.width() * frac, 3.0),
            ),
            CornerRadius::same(2),
            color,
        );
    }
    // A bar narrower than its card is widened so it stays legible; its exact run is underlined.
    if span_frac < 0.99 {
        painter.line_segment(
            [
                pos2(rect.left() + 5.0, rect.bottom() - 1.5),
                pos2(
                    rect.left() + (rect.width() * span_frac).max(8.0) - 1.0,
                    rect.bottom() - 1.5,
                ),
            ],
            Stroke::new(2.0, color),
        );
    }
    for (_, at) in &item.milestones {
        let x = rect.left() + time_to_x(*at, window_start, day_w);
        if x > rect.left() + 5.0 && x < rect.right() - 5.0 {
            painter.line_segment(
                [pos2(x, rect.bottom() - 9.0), pos2(x, rect.bottom() - 3.0)],
                Stroke::new(1.5, p.accent.gamma_multiply(0.75)),
            );
        }
    }
    let vis = rect.intersect(clip);
    if vis.width() < 40.0 {
        return;
    }
    // Sticky content: the text, the chip and the buttons stay inside the viewport however long the
    // bar is, so a two-month event is still readable from the middle of it.
    let left = vis.left() + BAR_PAD;
    let right = vis.right() - BAR_PAD;
    if right <= left {
        return;
    }
    let chip = match status {
        TimelineStatus::Ended => (format!("✓ {}", t!("Ended")), p.weak),
        TimelineStatus::Live => (format!("● {}", t!("Live now")), p.good),
        TimelineStatus::Upcoming if item.estimated => (format!("≈ {}", t!("Estimated")), p.warn),
        TimelineStatus::Upcoming => (timeline_timing(item, now), p.weak),
    };
    let galley = painter.layout_no_wrap(chip.0.clone(), FontId::proportional(10.0), chip.1);
    let chip_w = galley.size().x + 12.0;
    let mut chip_right = right;
    if chip_w < right - left {
        let pill = Rect::from_min_size(
            pos2(right - chip_w, rect.top() + 5.0),
            vec2(chip_w, 15.0),
        );
        painter.rect_filled(
            pill,
            CornerRadius::same(7),
            Color32::from_rgba_unmultiplied(chip.1.r(), chip.1.g(), chip.1.b(), 30),
        );
        painter.galley(
            pos2(
                pill.center().x - galley.size().x * 0.5,
                pill.center().y - galley.size().y * 0.5,
            ),
            galley,
            chip.1,
        );
        chip_right = pill.left() - 6.0;
    }
    paint_text_elided(
        painter,
        Rect::from_min_max(pos2(left, rect.top() + 3.0), pos2(chip_right, rect.top() + 21.0)),
        &item.name,
        FontId::proportional(12.5),
        if ended { p.weak } else { p.text },
    );
    let times = format!(
        "{} – {}",
        crate::live::fmt_short_date_time(item.start),
        crate::live::fmt_short_date_time(item.end)
    );
    paint_text_elided(
        painter,
        Rect::from_min_max(
            pos2(left, rect.top() + 23.0),
            pos2((right - reserved - 4.0).max(left), rect.top() + 39.0),
        ),
        &times,
        FontId::proportional(10.0),
        p.weak,
    );
}

/// The inline drawer under an open bar: its full title, its exact local and UTC window, its
/// conditions and its milestones, in a block whose height is settled before anything is drawn so
/// the swimlanes never shift under the pointer.
fn paint_bar_drawer(
    painter: &egui::Painter,
    item: &TimelineItem,
    rect: Rect,
    clip: Rect,
    now: i64,
    p: Palette,
) {
    // The drawer is held inside the viewport like the bar's own text, so a bar that starts before
    // the visible range still opens something readable.
    let rect = rect.intersect(clip);
    if rect.width() < 40.0 || rect.height() < 18.0 {
        return;
    }
    painter.rect_filled(rect, CornerRadius::same(8), p.surface);
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(1.0, p.border.gamma_multiply(0.85)),
        StrokeKind::Inside,
    );
    let mut lines: Vec<(String, Color32)> = Vec::new();
    if item.full_title != item.name {
        lines.push((item.full_title.clone(), p.text));
    }
    lines.push((
        format!(
            "{} → {}",
            crate::live::fmt_day_time(item.start),
            crate::live::fmt_day_time(item.end)
        ),
        p.weak,
    ));
    lines.push((
        format!(
            "{} → {} (UTC)",
            crate::live::fmt_utc(item.start),
            crate::live::fmt_utc(item.end)
        ),
        p.weak,
    ));
    if !item.detail.is_empty() {
        lines.push((item.detail.trim().to_string(), p.weak));
    }
    if !item.milestones.is_empty() {
        let text = item
            .milestones
            .iter()
            .map(|(label, at)| format!("{label}: {}", crate::live::fmt_short_date_time(*at)))
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push((text, p.accent_strong));
    }
    lines.push((
        format!(
            "{} · {}",
            item.status(now).label(),
            timeline_timing(item, now)
        ),
        if item.status(now) == TimelineStatus::Live {
            p.good
        } else {
            p.weak
        },
    ));
    let inner = rect.shrink2(vec2(BAR_PAD, 5.0));
    for (i, (text, color)) in lines.iter().enumerate().take(5) {
        let top = inner.top() + i as f32 * DRAWER_ROW_H;
        if top + DRAWER_ROW_H > inner.bottom() + 0.5 {
            break;
        }
        paint_text_elided(
            painter,
            Rect::from_min_max(pos2(inner.left(), top), pos2(inner.right(), top + DRAWER_ROW_H)),
            text,
            FontId::proportional(11.0),
            *color,
        );
    }
}

/// A small status chip in a banner's corner, on a scrim in the theme's background colour so the
/// artwork underneath stays legible.
fn paint_banner_chip(ui: &egui::Ui, banner: Rect, label: &str, color: Color32) {
    let p = pal(ui);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::proportional(10.5), color);
    let size = vec2(galley.size().x + 14.0, 17.0);
    let pill = Rect::from_min_size(pos2(banner.right() - size.x - 6.0, banner.top() + 6.0), size);
    let scrim = Color32::from_rgba_unmultiplied(p.bg.r(), p.bg.g(), p.bg.b(), 205);
    ui.painter().rect_filled(pill, CornerRadius::same(8), scrim);
    ui.painter()
        .galley(pill.center() - galley.size() * 0.5, galley, color);
}

/// Paints `text` on one line inside `rect`, elided with `…` when it does not fit, and returns the
/// rect it covered so the caller can attach hover or click behaviour.
fn paint_line_elided(
    ui: &egui::Ui,
    rect: Rect,
    text: &str,
    font: FontId,
    color: Color32,
) -> Rect {
    paint_text_elided(ui.painter(), rect, text, font, color)
}

/// The width a card footer's button needs for `text`: its label plus the button's own padding and
/// border, so the label never wraps.
fn footer_button_width(ui: &egui::Ui, text: &str) -> f32 {
    let pad = ui.spacing().button_padding.x * 2.0 + 4.0;
    ui.painter()
        .layout_no_wrap(
            text.to_owned(),
            FontId::proportional(size::XS),
            pal(ui).text,
        )
        .size()
        .x
        + pad
}

impl App {
    pub(crate) fn overview(&mut self, ui: &mut egui::Ui) {
        let cache = self.home_cache();
        let now_t = ui.input(|i| i.time);
        // The first frame parks the timeline on today, like the reference screenshot.
        if self.home.shown_at.is_none() {
            self.home.timeline_jump_today = true;
        }
        let shown = *self.home.shown_at.get_or_insert(now_t);
        // Numbers count up once a session, over 0.9 s.
        let t = (((now_t - shown) / 0.9) as f32).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - t).powi(3);
        if t < 1.0 {
            ui.ctx().request_repaint();
        }
        // Countdowns tick while Home is open.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(30));
        let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
        // UMALORD_SCROLL holds it scrolled down, for screenshots of the lower widgets.
        if let Some(y) = self.debug_scroll {
            scroll = scroll.vertical_scroll_offset(y);
        }
        scroll.show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(1240.0));
            self.home_hero(ui);
            if self.roster.is_empty() {
                self.home_empty(ui);
            }
            self.home_cm(ui, &cache);
            self.home_timeline(ui, &cache);
            let wide = ui.available_width() >= 1100.0;
            let rows = [
                (Widget::Continue, Widget::Stable),
                (Widget::Strength, Widget::Aptitude),
                (Widget::UmaOfDay, Widget::Trainer),
                (Widget::Showcase, Widget::Wishlist),
            ];
            for (k, (a, b)) in rows.into_iter().enumerate() {
                if wide {
                    crate::ui_util::equal_columns(
                        ui,
                        &format!("home_row_{k}"),
                        2,
                        |col, i, bottom| {
                            let w = if i == 0 { a } else { b };
                            widget_card(col, t!(w.title()), t!(w.explain()), Some(bottom), |ui| {
                                self.home_widget(ui, w, &cache, ease)
                            })
                        },
                    );
                } else {
                    for w in [a, b] {
                        widget_card(ui, t!(w.title()), t!(w.explain()), None, |ui| {
                            self.home_widget(ui, w, &cache, ease)
                        });
                    }
                }
            }
            widget_card(
                ui,
                t!(Widget::Tip.title()),
                t!(Widget::Tip.explain()),
                None,
                |ui| self.home_widget(ui, Widget::Tip, &cache, ease),
            );
        });
    }

    fn home_widget(&mut self, ui: &mut egui::Ui, w: Widget, c: &HomeCache, ease: f32) {
        match w {
            Widget::Continue => self.home_continue(ui, c),
            Widget::Stable => self.home_stable(ui, c, ease),
            Widget::Strength => self.cards_by_type(ui),
            Widget::Aptitude => self.home_aptitude(ui, c),
            Widget::UmaOfDay => self.home_uma_of_day(ui),
            Widget::Trainer => self.home_trainer(ui, c),
            Widget::Showcase => self.home_showcase(ui, c),
            Widget::Wishlist => self.home_wishlist(ui, c),
            Widget::Tip => self.home_tip(ui, c),
        }
    }

    /// "Good evening, Sam", today's date, quick actions, and Seiun Sky in a pose for the hour.
    fn home_hero(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let (_, month, day, hour, _, weekday) = crate::live::local(crate::live::now());
        let (greeting, pose) = match hour {
            5..=11 => (t!("Good morning"), 0),
            12..=16 => (t!("Good afternoon"), 1),
            17..=21 => (t!("Good evening"), 3),
            _ => (t!("Hello, night owl"), 5),
        };
        const DAYS: [&str; 7] = [
            "Sunday",
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
        ];
        const MONTHS: [&str; 12] = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let date = {
            let month = t!(MONTHS[(month as usize).clamp(1, 12) - 1]);
            let month = if crate::lang::current() == crate::lang::Lang::Vi {
                month.to_lowercase()
            } else {
                month.to_string()
            };
            tf!("{0}, {1} {2}", t!(DAYS[weekday as usize % 7]), month, day)
        };
        let name = self
            .roster
            .profile
            .clone()
            .unwrap_or_else(|| t!("Trainer").into());
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(w, 150.0), Sense::hover());
        crate::ui_util::gradient_rect(ui.painter(), rect, 16.0, p.surface, p.sky);
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(16),
            Stroke::new(1.0, p.border),
            StrokeKind::Inside,
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(vec2(22.0, 16.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let mut go = None;
        child.vertical(|ui| {
            ui.set_max_width(rect.width() - 190.0);
            ui.label(semibold(format!("{greeting}, {name}"), size::XXL));
            ui.label(
                RichText::new(tf!(
                    "{0} · {1} umas · {2} support cards",
                    date,
                    self.roster.umas.len(),
                    self.roster.cards.len()
                ))
                .color(p.weak),
            );
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                for (k, (icon, label, hover)) in [
                    ("📋", t!("Plan a career"), t!("Career → Plan")),
                    (
                        "🏁",
                        t!("Race sim"),
                        t!("Race two builds against each other"),
                    ),
                    (
                        "＋",
                        t!("Add pulls"),
                        t!("Add new cards, or a card's new limit break"),
                    ),
                    ("🔍", t!("Look up a skill"), t!("Collection → Skills")),
                    (
                        "💬",
                        t!("Ask"),
                        t!("Questions about your account in plain English"),
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    let b = egui::Button::new(
                        RichText::new(format!("{icon} {label}")).size(size::BODY),
                    )
                    .fill(p.surface)
                    .corner_radius(CornerRadius::same(10))
                    .min_size(vec2(0.0, 32.0));
                    if ui.add(b).on_hover_text(hover).clicked() {
                        go = Some(k);
                    }
                }
            });
        });
        child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if crate::theme::chibi() != crate::theme::Chibi::Off {
                crate::ui_util::chibi(ui, pose, 118.0)
                    .on_hover_text(t!("Seiun Sky. ⚙ Settings moves or hides her."));
            }
        });
        match go {
            Some(0) => self.go_career(CareerTab::Plan),
            Some(1) => self.go_career(CareerTab::Race),
            Some(2) => {
                self.tab = Tab::Collection;
                self.collection_tab = CollectionTab::Cards;
                self.cards.add.open = true;
            }
            Some(3) => {
                self.tab = Tab::Collection;
                self.collection_tab = CollectionTab::Skills;
                self.focus_search.set(true);
            }
            Some(4) => self.tab = Tab::Ask,
            _ => {}
        }
        ui.add_space(14.0);
    }

    fn home_empty(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        crate::ui_util::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(semibold(t!("Your collection is empty"), 16.0));
                ui.label(RichText::new(t!("Load a saved profile, or click the umas and cards you own. Plans and picks need them.")).color(p.weak));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(crate::ui_util::primary_button(ui, t!("✨ Set up"), 14.0)).clicked() {
                        self.open_setup(crate::onboarding::Step::Welcome);
                    }
                });
            });
        });
        ui.add_space(12.0);
    }

    /// The next Champions Meeting: dates and countdowns, the course strip, conditions, the skills
    /// it turns off, the community meta, your best trainees for it, and your plan's progress.
    fn home_cm(&mut self, ui: &mut egui::Ui, c: &HomeCache) {
        let Some(cm) = c.cm.clone() else { return };
        let p = pal(ui);
        let now = crate::live::now();
        let mut action: Option<CmAction> = None;
        widget_card(ui, "", "", None, |ui| {
            // Header: name, status, the buttons.
            ui.horizontal(|ui| {
                let running =
                    cm.round1.is_some_and(|t| t <= now) && cm.ends.is_none_or(|e| e > now);
                ui.label(RichText::new("🏆").size(22.0));
                ui.label(semibold(
                    format!(
                        "{}: {}",
                        if running {
                            t!("Champions Meeting on now")
                        } else {
                            t!("Next Champions Meeting")
                        },
                        cm.name
                    ),
                    size::LG + 1.0,
                ));
                if cm.announced {
                    badge(ui, t!("✔ Announced"), p.good).on_hover_text(cm.status_explained());
                } else {
                    badge(ui, t!("≈ Estimated"), p.warn).on_hover_text(cm.status_explained());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(plan) = &c.plan {
                        if ui
                            .add(egui::Button::new(t!("▶ Simulate")).min_size(vec2(0.0, 32.0)))
                            .on_hover_text(t!(
                                "Race your plan's trainee with and without her skills to buy"
                            ))
                            .clicked()
                        {
                            action = Some(CmAction::Simulate(plan.path.clone()));
                        }
                        if ui
                            .add(
                                crate::ui_util::primary_button(
                                    ui,
                                    t!("📋 Continue plan"),
                                    size::BODY,
                                )
                                .min_size(vec2(0.0, 32.0)),
                            )
                            .on_hover_text(&plan.title)
                            .clicked()
                        {
                            action = Some(CmAction::Open(plan.path.clone()));
                        }
                    } else if ui
                        .add(
                            crate::ui_util::primary_button(ui, t!("📋 Plan for it"), size::BODY)
                                .min_size(vec2(0.0, 32.0)),
                        )
                        .on_hover_text(t!(
                            "Start a new plan with this course and its conditions filled in"
                        ))
                        .clicked()
                    {
                        action = Some(CmAction::New);
                    }
                    if let Some(id) = cm.article {
                        crate::ui_util::web_link(
                            ui,
                            t!("Announcement"),
                            &crate::live::article_url(id),
                        );
                    }
                });
            });
            ui.horizontal_wrapped(|ui| {
                let course = ui.label(RichText::new(&cm.course_name).strong());
                if let Some(text) = &cm.official_conditions {
                    course.on_hover_text(tf!("As announced: {}", text));
                }
                ui.label(RichText::new(format!("· {}", cm.conditions)).color(p.weak));
                if let Some(sc) = self.kb.cm_scenario(&cm) {
                    ui.label(RichText::new(tf!("· trained in {}", sc)).color(p.weak));
                }
            });
            ui.add_space(6.0);
            self.cm_milestones(ui, &cm, now);
            if let Some(course) = self
                .sim_data
                .as_ref()
                .and_then(|d| d.courses.get(&cm.course))
            {
                ui.add_space(8.0);
                charts::course_strip(ui, course, 76.0, &[]);
            }
            if !cm.disabled_skills.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.label(RichText::new(t!("Won't activate:")).size(12.5).color(p.weak))
                        .on_hover_text(t!("The official announcement turns these skills off for this Champions Meeting. Auto-pick never buys them for it."));
                    for (base, marks) in disabled_groups(&self.kb, &cm.disabled_skills) {
                        crate::ui_util::pill(ui, RichText::new(format!("{base} {marks}")).size(12.5).strikethrough().color(p.weak), p.raised, Stroke::NONE);
                    }
                });
            }
            ui.add_space(10.0);
            let cols = if ui.available_width() >= 860.0 { 3 } else { 1 };
            let mut parts = |ui: &mut egui::Ui, k: usize| match k {
                0 => self.cm_meta_part(ui, c),
                1 => {
                    if let Some(a) = self.cm_best_part(ui, c, &cm) {
                        action = Some(a);
                    }
                }
                _ => self.cm_plan_part(ui, c),
            };
            if cols == 3 {
                ui.columns(3, |cols| {
                    for (k, col) in cols.iter_mut().enumerate() {
                        parts(col, k);
                    }
                });
            } else {
                for k in 0..3 {
                    parts(ui, k);
                    ui.add_space(8.0);
                }
            }
        });
        match action {
            Some(CmAction::New) => self.plan_for_cm(&cm),
            Some(CmAction::Open(path)) => {
                if self.open_plan_file(&path) {
                    self.go_career(CareerTab::Plan);
                }
            }
            Some(CmAction::Simulate(path)) => {
                if self.open_plan_file(&path) {
                    let ctx = ui.ctx().clone();
                    if let Err(e) = self.simulate_plan(&ctx) {
                        self.toast(t!(&e).to_string(), crate::ui_util::ToastKind::Warn);
                        self.go_career(CareerTab::Plan);
                    }
                }
            }
            Some(CmAction::Trainee(id)) => {
                self.plan_for_cm(&cm);
                self.planner.plan.trainee = Some(id);
                if let Some(m) = &c.meta {
                    self.planner.plan.style = m.top;
                }
            }
            None => {}
        }
    }

    /// League selection, Round 1 and the end, as countdown chips (local time; UTC on hover).
    fn cm_milestones(&self, ui: &mut egui::Ui, cm: &EventPreset, now: i64) {
        let p = pal(ui);
        let milestones: Vec<(&str, i64)> = [
            (t!("League selection"), cm.league_selection),
            (t!("Round 1"), cm.round1),
            (t!("Ends"), cm.ends),
        ]
        .into_iter()
        .filter_map(|(l, t)| Some((l, t?)))
        .collect();
        if milestones.is_empty() {
            let est = crate::live::date_epoch(&cm.date)
                .map(|t| format!(" ({})", crate::live::fmt_until(t - now)))
                .unwrap_or_default();
            ui.label(RichText::new(tf!("Round 1 around {}{}, by Umalator's estimate. The official dates come with the announcement.", crate::live::short_day(&cm.date), est)).color(p.weak));
            return;
        }
        let next = milestones.iter().position(|(_, t)| *t > now);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            for (i, (label, t)) in milestones.iter().enumerate() {
                let past = *t <= now;
                let on = Some(i) == next;
                egui::Frame::new()
                    .fill(if on {
                        p.accent
                            .gamma_multiply(if ui.visuals().dark_mode { 0.22 } else { 0.12 })
                    } else {
                        p.raised
                    })
                    .stroke(Stroke::new(
                        1.0,
                        if on { p.accent_strong } else { p.border },
                    ))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(*label).size(11.5).color(p.weak));
                            ui.label(semibold(crate::live::fmt_local(*t), 14.0).color(if past {
                                p.weak
                            } else {
                                p.text
                            }));
                            let when = if past {
                                format!("✔ {}", crate::live::fmt_until(t - now))
                            } else {
                                crate::live::fmt_until(t - now)
                            };
                            ui.label(RichText::new(when).size(12.0).color(if on {
                                p.accent_strong
                            } else {
                                p.weak
                            }));
                        });
                    })
                    .response
                    .on_hover_text(tf!(
                        "{}\nShown in your computer's time zone.",
                        crate::live::fmt_utc(*t)
                    ));
            }
        });
    }

    /// The community meta's style ranking and recommended stats.
    fn cm_meta_part(&self, ui: &mut egui::Ui, c: &HomeCache) {
        let p = pal(ui);
        ui.label(semibold(t!("Community meta"), size::BODY))
            .on_hover_text(self.kb.pvp_meta.as_ref().map_or(String::new(), |m| {
                tf!(
                    "{}\n{}\nOpinion, not game data. Read {}.",
                    m.source,
                    m.authors,
                    m.fetched
                )
            }));
        let Some(m) = &c.meta else {
            ui.label(
                RichText::new(t!("The community sheet has nothing for this CM yet."))
                    .size(size::SM)
                    .color(p.weak),
            );
            return;
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (i, s) in m.ranking.iter().enumerate() {
                if i > 0 {
                    ui.label(RichText::new("›").color(p.weak));
                }
                let label = Style::ALL
                    .into_iter()
                    .find(|st| crate::meta::style_key(*st) == s)
                    .map_or(s.as_str(), |st| st.label());
                if i == 0 {
                    badge(ui, label, p.accent_strong);
                } else {
                    ui.label(RichText::new(label).size(size::SM));
                }
            }
        });
        if m.stats.iter().any(|s| !s.is_empty()) {
            ui.add_space(4.0);
            ui.label(
                RichText::new(t!("Recommended stats"))
                    .size(size::SM)
                    .color(p.weak),
            );
            egui::Grid::new("home_meta_stats")
                .spacing([10.0, 2.0])
                .show(ui, |ui| {
                    for name in ["Spd", "Sta", "Pow", "Gut", "Wit"] {
                        ui.label(RichText::new(name).size(size::XS).color(p.weak));
                    }
                    ui.end_row();
                    for v in m.stats.iter().take(5) {
                        ui.label(semibold(
                            if v.is_empty() { "—" } else { v.as_str() },
                            size::SM,
                        ));
                    }
                    ui.end_row();
                });
        }
    }

    /// Your three best trainees for the CM's top style; a click starts a plan with her.
    fn cm_best_part(&self, ui: &mut egui::Ui, c: &HomeCache, cm: &EventPreset) -> Option<CmAction> {
        let p = pal(ui);
        let style = c.meta.as_ref().map_or(Style::Pace, |m| m.top);
        ui.label(semibold(tf!("Your best {}s for it", style.label()), size::BODY))
            .on_hover_text(t!("The community sheet's picks you own first (★), then your umas with the best aptitudes for this course and style."));
        if c.best.is_empty() {
            ui.label(
                RichText::new(t!("Add umas in Collection to see who fits."))
                    .size(size::SM)
                    .color(p.weak),
            );
            return None;
        }
        let meta_ids: Vec<u32> = self
            .kb
            .pvp_meta
            .as_ref()
            .and_then(|m| {
                m.events
                    .iter()
                    .find(|e| e.series == "CM" && e.number == cm.id)
            })
            .and_then(|e| e.styles.get(crate::meta::style_key(style)))
            .map(|s| s.umas.iter().filter_map(|u| u.id).collect())
            .unwrap_or_default();
        let course = self.kb.umalator_courses.iter().find(|u| u.id == cm.course);
        let distance = course.map_or(Distance::Medium, |u| Distance::of_metres(u.distance));
        let mut picked = None;
        ui.horizontal(|ui| {
            for id in &c.best {
                let Some(info) = self.kb.umas.get(id) else {
                    continue;
                };
                let (rect, resp) = ui.allocate_exact_size(vec2(84.0, 96.0), Sense::click());
                let img =
                    Rect::from_min_size(pos2(rect.center().x - 26.0, rect.top()), vec2(52.0, 52.0));
                if resp.hovered() {
                    ui.painter()
                        .rect_filled(rect, CornerRadius::same(8), p.hover);
                }
                if let Some(uri) = self.art_uri("umas", *id) {
                    egui::Image::new(uri)
                        .corner_radius(CornerRadius::same(8))
                        .paint_at(ui, img);
                }
                let star = if meta_ids.contains(id) { "★ " } else { "" };
                ui.painter().text(
                    pos2(rect.center().x, img.bottom() + 11.0),
                    Align2::CENTER_CENTER,
                    format!("{star}{}", crate::ui_util::truncate(&info.name, 12)),
                    FontId::proportional(12.0),
                    p.text,
                );
                let a = &info.aptitude;
                let (dg, sg) = (a.distance(distance), a.style(style));
                let weak = grade_rank(dg) < 6 || grade_rank(sg) < 6;
                ui.painter().text(
                    pos2(rect.center().x, img.bottom() + 26.0),
                    Align2::CENTER_CENTER,
                    format!(
                        "{} {dg} · {} {sg}",
                        distance.label(),
                        style.label().split(' ').next().unwrap_or("")
                    ),
                    FontId::proportional(10.5),
                    if weak { p.warn } else { p.weak },
                );
                let warn = if weak {
                    t!("\n⚠ Below B here: she'd be slow without pink sparks from parents.")
                } else {
                    ""
                };
                if resp
                    .on_hover_text(tf!(
                        "{} [{}]{}\nClick to plan the CM with her",
                        info.name,
                        info.outfit,
                        warn
                    ))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    picked = Some(CmAction::Trainee(*id));
                }
            }
        });
        picked
    }

    /// How far your plan for this CM has got.
    fn cm_plan_part(&self, ui: &mut egui::Ui, c: &HomeCache) {
        let p = pal(ui);
        ui.label(semibold(t!("Your plan"), size::BODY));
        let Some(plan) = &c.plan else {
            ui.label(
                RichText::new(t!(
                    "No plan for this CM yet. Plan for it fills in the course and conditions."
                ))
                .size(size::SM)
                .color(p.weak),
            );
            return;
        };
        ui.label(
            RichText::new(crate::ui_util::truncate(&plan.title, 40))
                .size(size::SM)
                .color(p.weak),
        )
        .on_hover_text(&plan.title);
        let trainee = plan
            .trainee
            .and_then(|t| self.kb.umas.get(&t))
            .map(|u| u.name.clone());
        for (done, text) in [
            (
                trainee.is_some(),
                trainee.map_or(t!("Pick a trainee").to_string(), |n| tf!("Trainee: {}", n)),
            ),
            (plan.deck >= 6, tf!("Deck: {} of 6 cards", plan.deck)),
            (
                plan.skills > 0,
                if plan.skills > 0 {
                    tf!("{} skills to buy", plan.skills)
                } else {
                    t!("Pick skills to buy").into()
                },
            ),
            (
                plan.simulated,
                if plan.simulated {
                    t!("Simulated").into()
                } else {
                    t!("Not simulated yet").into()
                },
            ),
        ] {
            ui.horizontal(|ui| {
                ui.label(RichText::new(if done { "✔" } else { "○" }).color(if done {
                    p.good
                } else {
                    p.weak
                }));
                ui.label(RichText::new(text).size(size::SM).color(if done {
                    p.text
                } else {
                    p.weak
                }));
            });
        }
    }

    /// The month ahead as a horizontal date-column timeline (or stacked date sections): a toolbar,
    /// category pills, then one column per start day with stacked banner cards (`home.rs` groups
    /// the data). Returns the CM whose `📋 Plan` was pressed, applied by the caller.
    fn home_timeline(&mut self, ui: &mut egui::Ui, c: &HomeCache) {
        let p = pal(ui);
        let dark = ui.visuals().dark_mode;
        // The window's edges page two more months in on demand: take what finished, start what the
        // last frame's pills, wheel overscroll or steppers asked for.
        self.timeline_chunk_poll(ui.ctx());
        let loading = self.live.rx.is_some() && self.live.data.is_none();
        // A "📋 Plan" press, applied after the card is drawn (it changes tab and the draft plan).
        let mut plan_cm: Option<EventPreset> = None;
        widget_card(
            ui,
            t!("Coming up"),
            t!("The two months around today, day by day: each event runs from its exact start to its exact end, an accent line marks the current time, and every card opens into its dates, conditions and announcement."),
            None,
            |ui| {
                if loading {
                    crate::ui_util::skeleton_lines(ui, 4);
                    return;
                }
                if c.timeline.is_empty() {
                    let why = if self.live.data.is_some() {
                        t!("Nothing announced for the month ahead yet.")
                    } else {
                        t!("The news hasn't been fetched yet (Settings → Data and updates).")
                    };
                    ui.label(RichText::new(why).color(p.weak));
                    return;
                }
                let now = crate::live::now();
                let (y, m, d, _, _, _) = crate::live::local(now);
                let today_serial = crate::live::days_from_civil(y, m, d);
                self.timeline_clock_bar(ui, now);
                ui.add_space(8.0);
                let shown = self.timeline_shown(c);
                let columns = crate::home::group_by_local_day(&c.timeline, &shown);
                let viewport = ui.available_width();
                self.timeline_toolbar(ui, shown.len(), c.timeline.len());
                ui.add_space(6.0);
                self.timeline_filter_row(ui, c, dark);
                ui.add_space(8.0);
                if shown.is_empty() {
                    ui.label(
                        RichText::new(t!("No matching events."))
                            .size(size::SM)
                            .color(p.weak),
                    );
                    return;
                }
                let (window_start, window_end) = (
                    self.home.timeline_window_start,
                    self.home.timeline_window_end,
                );
                plan_cm = match self.home.timeline_layout {
                    TimelineLayout::Horizontal => self.timeline_canvas(
                        ui,
                        c,
                        &shown,
                        now,
                        window_start,
                        window_end,
                        viewport,
                    ),
                    TimelineLayout::Vertical => {
                        self.timeline_sections(ui, c, &columns, today_serial, now, dark)
                    }
                };
            },
        );
        if let Some(cm) = plan_cm {
            self.plan_for_cm(&cm);
        }
    }

    /// Advances "Coming up"'s 2-month pagination: starts the chunks its edges asked for, takes the
    /// ones that finished, and keeps the rail anchored when earlier days are prepended.
    fn timeline_chunk_poll(&mut self, ctx: &egui::Context) {
        if std::mem::take(&mut self.home.timeline_want_past) {
            self.timeline_start_past(ctx);
        }
        if std::mem::take(&mut self.home.timeline_want_future) {
            self.timeline_start_future();
        }
        self.timeline_poll_past(ctx);
        self.timeline_poll_future(ctx);
    }

    /// Starts paging the official feed back by two more months. The window itself only grows once
    /// the batch lands, so nothing jumps while the pages are in flight, and a feed that has already
    /// run out ends the range instead of asking for a page that cannot exist.
    fn timeline_start_past(&mut self, ctx: &egui::Context) {
        if self.home.loading_past.is_some() || self.home.past_exhausted {
            return;
        }
        let Some(d) = self.live.data.as_ref() else {
            self.home.past_exhausted = true;
            return;
        };
        if d.news_exhausted {
            self.home.past_exhausted = true;
            return;
        }
        // A cache written before pagination existed holds whole pages from offset 0, so its item
        // count is the offset the next page starts at.
        let offset = d.news_offset.max(d.announcements.len());
        let added = crate::home::WINDOW_CHUNK_DAYS;
        let target = self.home.timeline_window_start - added * 86_400;
        let rx = crate::live::spawn_fetch_older_news(offset, target, Some(ctx.clone()));
        self.home.loading_past = Some(crate::home::ChunkLoadJob {
            rx: Some(rx),
            started_at: std::time::Instant::now(),
            target,
            added_days: added,
        });
        ctx.request_repaint_after(std::time::Duration::from_millis(120));
    }

    /// Takes the older pages once the worker hands them over, then prepends the two months.
    fn timeline_poll_past(&mut self, ctx: &egui::Context) {
        let Some(job) = self.home.loading_past.take() else {
            return;
        };
        let Some(received) = job.rx.as_ref().map(|rx| rx.try_recv()) else {
            return;
        };
        match received {
            Ok(Ok(chunk)) => {
                self.merge_older_news(&chunk);
                self.home.timeline_window_start = job.target;
                self.home.timeline_anchor_days += job.added_days;
                self.home_dirty();
                ctx.request_repaint();
            }
            Ok(Err(e)) => {
                use crate::ui_util::ToastKind;
                self.toast(tf!("Couldn't load earlier events: {}", e), ToastKind::Warn);
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.home.loading_past = Some(job);
                ctx.request_repaint_after(std::time::Duration::from_millis(120));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // The worker died without an answer: the feed is the only thing that could have
                // filled the new months, so this end is done.
                self.home.past_exhausted = true;
                ctx.request_repaint();
            }
        }
    }

    /// Grows the window two months further right. A schedule that has gone stale is quietly
    /// checked again first, so the new months are not blank for want of a refresh.
    fn timeline_start_future(&mut self) {
        if self.home.loading_future.is_some() || self.home.future_exhausted {
            return;
        }
        let chunk = crate::home::WINDOW_CHUNK_DAYS * 86_400;
        let latest = self.timeline_known_end();
        if latest <= 0 || self.home.timeline_window_end >= latest + chunk {
            self.home.future_exhausted = true;
            return;
        }
        let stale = self
            .live
            .data
            .as_ref()
            .is_none_or(|d| crate::live::now() - d.checked_at > crate::live::STALE_SECS);
        if stale {
            self.refresh_live(false);
        }
        self.home.loading_future = Some(crate::home::ChunkLoadJob {
            rx: None,
            started_at: std::time::Instant::now(),
            target: self.home.timeline_window_end + chunk,
            added_days: crate::home::WINDOW_CHUNK_DAYS,
        });
    }

    /// Adopts the future chunk once its settle delay has passed, so even a window that grows from
    /// data already in hand reads as a step rather than a jump.
    fn timeline_poll_future(&mut self, ctx: &egui::Context) {
        let Some(job) = self.home.loading_future.take() else {
            return;
        };
        let settle = std::time::Duration::from_millis(crate::home::MIN_CHUNK_TRANSITION_MS);
        if job.started_at.elapsed() < settle {
            self.home.loading_future = Some(job);
            ctx.request_repaint_after(settle);
            return;
        }
        self.home.timeline_window_end = job.target;
        self.home_dirty();
        ctx.request_repaint();
    }

    /// The furthest moment any known event reaches: the end of the latest Champions Meeting or the
    /// last announcement's window. `0` when nothing is known at all.
    fn timeline_known_end(&self) -> i64 {
        let mut latest = 0;
        for e in &self.kb.umalator_presets {
            let end = e
                .ends
                .or(e.round1)
                .or_else(|| crate::live::date_epoch(&e.date).map(|d| d + 6 * 86_400));
            if let Some(end) = end {
                latest = latest.max(end);
            }
        }
        if let Some(d) = &self.live.data {
            for a in &d.announcements {
                if let Some(end) = a.ends {
                    latest = latest.max(end);
                }
                for (_, end) in &a.periods {
                    latest = latest.max(*end);
                }
            }
        }
        latest
    }

    /// One end of the stacked layout: the pill that pages two more months in, or the state of the
    /// chunk being loaded, or the note that nothing further exists.
    fn timeline_edge_row(&mut self, ui: &mut egui::Ui, past: bool) {
        let p = pal(ui);
        let loading = if past {
            self.home.loading_past.is_some()
        } else {
            self.home.loading_future.is_some()
        };
        let exhausted = if past {
            self.home.past_exhausted
        } else {
            self.home.future_exhausted
        };
        let (action, note) = if past {
            (
                t!("← Previous 2 months"),
                t!("Reached the earliest recorded news"),
            )
        } else {
            (
                t!("Next 2 months →"),
                t!("No further events announced or estimated yet"),
            )
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
            if loading {
                ui.label(
                    RichText::new(t!("⏳ Loading the next two months…"))
                        .size(size::XS)
                        .color(p.weak),
                );
            } else if exhausted {
                ui.label(RichText::new(note).size(size::XS).color(p.weak));
            } else if ui.button(action).clicked() {
                if past {
                    self.home.timeline_want_past = true;
                } else {
                    self.home.timeline_want_future = true;
                }
                ui.ctx().request_repaint();
            }
        });
        ui.add_space(6.0);
    }

    /// The timeline entries that pass the category pill and the quick search, in start order.
    fn timeline_shown(&self, c: &HomeCache) -> Vec<usize> {
        let filter = self.home.timeline_filter;
        let query = self.home.timeline_search.trim().to_lowercase();
        c.timeline
            .iter()
            .enumerate()
            .filter(|(_, i)| filter.is_none_or(|f| i.cat == f))
            .filter(|(_, i)| query.is_empty() || timeline_matches(i, &query))
            .map(|(k, _)| k)
            .collect()
    }

    /// The live clock strip over the calendar: this computer's date and time with its UTC offset,
    /// the Global server's UTC clock beside it, and what the three card states look like.
    fn timeline_clock_bar(&self, ui: &mut egui::Ui, now: i64) {
        let p = pal(ui);
        let (local, utc) = crate::live::fmt_live_clock_strip(now);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
            badge(ui, format!("🕒 {local}"), p.accent_strong);
            badge(ui, tf!("Server: {} UTC", utc), p.weak);
            ui.label(
                RichText::new(format!(
                    "{} · {} · {}",
                    t!("Ended"),
                    t!("● Live"),
                    t!("Upcoming")
                ))
                .size(size::XS)
                .color(p.weak),
            );
        });
        // The clock and the `Today` line only need to move every half minute, not every frame.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(30));
    }

    /// The "Coming up" toolbar: the event count, the quick search, the layout switch, `📅 Today`
    /// and the `◀`/`▶` column steppers.
    fn timeline_toolbar(&mut self, ui: &mut egui::Ui, shown: usize, total: usize) {
        let p = pal(ui);
        let mut jump = false;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            badge(ui, tf!("{} / {} events", shown, total), p.accent_strong);
            ui.add(
                egui::TextEdit::singleline(&mut self.home.timeline_search)
                    .hint_text(t!("Search events…"))
                    .desired_width(TIMELINE_SEARCH_W)
                    .margin(vec2(8.0, 5.0)),
            );
            if !self.home.timeline_search.is_empty()
                && ui
                    .small_button("✕")
                    .on_hover_text(t!("Clear the search"))
                    .clicked()
            {
                self.home.timeline_search.clear();
            }
            crate::ui_util::segmented(
                ui,
                &mut self.home.timeline_layout,
                &[
                    (TimelineLayout::Horizontal, t!("Horizontal").to_string(), ""),
                    (TimelineLayout::Vertical, t!("Vertical").to_string(), ""),
                ],
            );
            if ui
                .button(t!("📅 Today"))
                .on_hover_text(t!("Jump to today's date"))
                .clicked()
            {
                jump = true;
            }
            if self.home.timeline_layout == TimelineLayout::Horizontal {
                let stride = crate::home::DAY_COL_W;
                if ui
                    .button("◀")
                    .on_hover_text(t!("Earlier dates"))
                    .clicked()
                {
                    if self.home.timeline_offset <= EDGE_EPS {
                        self.home.timeline_want_past = true;
                    } else {
                        self.home.timeline_scroll_x =
                            Some((self.home.timeline_offset - stride).max(0.0));
                    }
                }
                if ui
                    .button("▶")
                    .on_hover_text(t!("Later dates"))
                    .clicked()
                {
                    let max = self.home.timeline_max_offset;
                    if max > 0.0 && self.home.timeline_offset >= max - EDGE_EPS {
                        self.home.timeline_want_future = true;
                    } else {
                        self.home.timeline_scroll_x = Some(self.home.timeline_offset + stride);
                    }
                }
            }
        });
        if jump {
            self.home.timeline_jump_today = true;
        }
    }

    /// "All (N)" and one pill per kind present, with its series colour and count.
    fn timeline_filter_row(&mut self, ui: &mut egui::Ui, c: &HomeCache, dark: bool) {
        let mut picked = self.home.timeline_filter;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            let all = picked.is_none();
            if filter_pill(ui, &tf!("All ({})", c.timeline.len()), None, all).clicked() {
                picked = None;
            }
            for cat in Cat::ALL {
                let n = c.timeline.iter().filter(|i| i.cat == cat).count();
                if n == 0 {
                    continue;
                }
                let on = picked == Some(cat);
                let color = charts::series(cat.slot(), dark);
                let label = format!("{} ({n})", t!(cat.label()));
                if filter_pill(ui, &label, Some(color), on).clicked() {
                    picked = if on { None } else { Some(cat) };
                }
            }
        });
        self.home.timeline_filter = picked;
    }

    /// The horizontal day-by-day calendar: a month band and one column per civil day in the window,
    /// then every event drawn from its exact start time to its exact end time in a swimlane, with
    /// the accent `Today` line cutting the header and all the rows at the current time of day.
    /// Returns the CM whose `📋 Plan` was pressed.
    fn timeline_canvas(
        &mut self,
        ui: &mut egui::Ui,
        c: &HomeCache,
        shown: &[usize],
        now: i64,
        window_start: i64,
        window_end: i64,
        viewport: f32,
    ) -> Option<EventPreset> {
        let p = pal(ui);
        let dark = ui.visuals().dark_mode;
        let day_w = crate::home::DAY_COL_W;
        let days = ((window_end - window_start) / 86_400).max(1) as usize;
        let content_w = days as f32 * day_w;
        let first_serial = local_day_serial(window_start);
        let today_serial = local_day_serial(now);
        let bars = crate::home::pack_swimlanes(
            &c.timeline,
            shown,
            window_start,
            day_w,
            MIN_EVENT_CARD_W,
        );
        let lanes = bars.iter().map(|b| b.lane + 1).max().unwrap_or(0);
        // Every open drawer is measured in before anything is drawn, so the swimlanes keep their
        // places while the pointer moves over them.
        let mut drawer_slot = vec![None; bars.len()];
        let mut lane_drawers = vec![0usize; lanes];
        for (i, b) in bars.iter().enumerate() {
            let open = c.timeline.get(b.idx).is_some_and(|item| {
                self.home
                    .timeline_expanded
                    .contains(&timeline_key(item))
            });
            if open {
                drawer_slot[i] = Some(lane_drawers[b.lane]);
                lane_drawers[b.lane] += 1;
            }
        }
        let mut lane_tops = Vec::with_capacity(lanes);
        let mut height = MONTH_BAND_H + DAY_HEADER_H + EDGE_PILL_STRIP;
        for (lane, drawers) in lane_drawers.iter().enumerate() {
            lane_tops.push(height);
            height += LANE_H + *drawers as f32 * (EXPANDED_H + LANE_GAP);
            if lane + 1 < lanes {
                height += LANE_GAP;
            }
        }
        // A rail end shows a pill or a note in a strip of its own under the day headers: the left
        // end of the first lane is where a long bar's sticky title sits, so a pill there would
        // print on top of that text. The strip is always reserved, so lanes never move when it
        // fills in.
        let edge_left = self.home.timeline_offset <= EDGE_PILL_BAND;
        let edge_right = self.home.timeline_offset
            >= (content_w - viewport).max(0.0) - EDGE_PILL_BAND;
        let total_h = height.max(MONTH_BAND_H + DAY_HEADER_H + LANE_H);
        let max_offset = (content_w - viewport).max(0.0);
        self.home.timeline_max_offset = max_offset;
        // A prepended chunk widened the rail on the left: shift the viewport by that width, less a
        // sliver of the new days, so the events under the pointer stay under it.
        if self.home.timeline_anchor_days != 0 {
            let added = self.home.timeline_anchor_days as f32 * day_w;
            let peek = crate::home::PEEK_PX.min(added);
            self.home.timeline_scroll_x =
                Some((self.home.timeline_offset + added - peek).clamp(0.0, max_offset));
            self.home.timeline_anchor_days = 0;
        }
        if self.home.timeline_jump_today {
            self.home.timeline_jump_today = false;
            let today_x = time_to_x(now, window_start, day_w);
            self.home.timeline_scroll_x =
                Some((today_x - viewport * TODAY_LEAD).clamp(0.0, max_offset));
        }
        let mut scroll = egui::ScrollArea::horizontal()
            .id_salt("home_coming_up_hscroll")
            .auto_shrink([false, true]);
        if let Some(x) = self.home.timeline_scroll_x.take() {
            scroll = scroll.horizontal_scroll_offset(x.clamp(0.0, max_offset));
        }
        let mut plan = None;
        let mut toggle: Option<usize> = None;
        // Where the rail was scrolled to last frame: the viewport of sticky content is the window
        // of content between this and one viewport further right.
        let scrolled = self.home.timeline_offset;
        // Wheel and middle-drag travel collected this frame, applied as a scroll target next frame.
        let mut pan_px = 0.0f32;
        let mut want_past = false;
        let mut want_future = false;
        let out = scroll.show(ui, |ui| {
            ui.set_width(content_w);
            let (canvas, _) = ui.allocate_exact_size(vec2(content_w, total_h), Sense::hover());
            let painter = ui.painter_at(canvas);
            let clip = Rect::from_min_max(
                pos2(canvas.left() + scrolled, canvas.top()),
                pos2(canvas.left() + scrolled + viewport, canvas.bottom()),
            );
            // The rail takes the wheel and a middle-button drag in its own viewport: a notch moves
            // it sideways quickly, and the page below never moves with the same input. The middle
            // button is read straight from the pointer state: a drag-sensing widget would lose the
            // press to the scroll area's own drag-to-scroll handler.
            let (middle_down, pointer_delta) =
                ui.input(|i| (i.pointer.button_down(egui::PointerButton::Middle), i.pointer.delta()));
            let over_rail = ui.rect_contains_pointer(clip);
            if middle_down && over_rail {
                self.home.timeline_panning = true;
            } else if !middle_down {
                self.home.timeline_panning = false;
            }
            if self.home.timeline_panning && middle_down && pointer_delta.x != 0.0 {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                pan_px -= pointer_delta.x * MIDDLE_DRAG_SPEED;
            }
            // Only a rail that can actually move takes the wheel; when the window fits, the page
            // below keeps scrolling normally.
            if max_offset > 0.0 && over_rail {
                let (dy, dx, shift) = ui.input(|i| {
                    (
                        i.smooth_scroll_delta.y,
                        i.smooth_scroll_delta.x,
                        i.modifiers.shift,
                    )
                });
                let wheel = if shift { dx } else { dy };
                if wheel != 0.0 {
                    let speed = if shift {
                        WHEEL_HSCROLL_FAST
                    } else {
                        WHEEL_HSCROLL_SPEED
                    };
                    pan_px -= wheel * speed;
                }
                ui.input_mut(|i| {
                    i.smooth_scroll_delta = egui::Vec2::ZERO;
                });
            }
            let today_x = canvas.left() + time_to_x(now, window_start, day_w);
            paint_calendar_header(
                &painter,
                canvas,
                clip,
                first_serial,
                days,
                day_w,
                today_serial,
                today_x,
                p,
            );
            for (i, b) in bars.iter().enumerate() {
                let Some(item) = c.timeline.get(b.idx) else {
                    continue;
                };
                let lane_top = canvas.top() + lane_tops[b.lane];
                let card = Rect::from_min_max(
                    pos2(canvas.left() + b.x0, lane_top + 1.0),
                    pos2(canvas.left() + b.card_x1, lane_top + LANE_H),
                );
                if card.right() < clip.left() - 40.0 || card.left() > clip.right() + 40.0 {
                    continue;
                }
                // The buttons the bar carries are measured first, so its time line gives way.
                let has_info = !item.detail.is_empty()
                    || item.periods.len() > 1
                    || item.full_title != item.name
                    || !item.milestones.is_empty();
                let mut reserved = 0.0;
                if item.cat == Cat::Cm {
                    reserved += footer_button_width(ui, t!("📋 Plan")) + FOOTER_GAP;
                }
                if has_info {
                    reserved += footer_button_width(ui, t!("Info ⌄")) + FOOTER_GAP;
                }
                paint_timeline_bar(
                    &painter,
                    item,
                    card,
                    clip,
                    now,
                    dark,
                    p,
                    window_start,
                    day_w,
                    reserved,
                    (b.x1 - b.x0) / (b.card_x1 - b.x0).max(1.0),
                );
                if let Some(slot) = drawer_slot[i] {
                    let top = card.bottom() + 2.0 + slot as f32 * (EXPANDED_H + LANE_GAP);
                    paint_bar_drawer(
                        &painter,
                        item,
                        Rect::from_min_max(
                            pos2(card.left(), top),
                            pos2(
                                card.right().max(card.left() + MIN_EVENT_CARD_W * 1.6),
                                top + EXPANDED_H,
                            ),
                        ),
                        clip,
                        now,
                        p,
                    );
                }
                let resp = ui
                    .interact(card, ui.scope_id().with(("tl_bar", b.idx)), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_ui(|ui| self.timeline_preview(ui, item, now));
                if resp.clicked()
                    && let Some(id) = item.article
                {
                    crate::ui_util::open_url(&crate::live::article_url(id));
                }
                let mut right = card.right().min(clip.right()) - 4.0;
                let left_limit = card.left().max(clip.left());
                if item.cat == Cat::Cm {
                    let label = t!("📋 Plan");
                    let w = footer_button_width(ui, label);
                    let rect =
                        Rect::from_min_size(pos2(right - w, card.top() + 22.0), vec2(w, 18.0));
                    if rect.left() >= left_limit
                        && ui
                            .put(
                                rect,
                                egui::Button::new(
                                    RichText::new(label).size(size::XS).color(p.accent_strong),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::new(
                                    1.0,
                                    p.accent_strong.gamma_multiply(0.7),
                                ))
                                .corner_radius(CornerRadius::same(6))
                                .wrap_mode(egui::TextWrapMode::Extend),
                            )
                            .on_hover_text(t!(
                                "Start a new plan with this course and its conditions filled in"
                            ))
                            .clicked()
                    {
                        plan = self.cm_for_item(item);
                    }
                    right -= w + FOOTER_GAP;
                }
                if has_info {
                    let label = if drawer_slot[i].is_some() {
                        tf!("Info ⌃")
                    } else {
                        tf!("Info ⌄")
                    };
                    let w = footer_button_width(ui, &label);
                    let rect =
                        Rect::from_min_size(pos2(right - w, card.top() + 22.0), vec2(w, 18.0));
                    if rect.left() >= left_limit
                        && ui
                            .put(
                                rect,
                                egui::Button::new(RichText::new(label).size(size::XS).color(p.weak))
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                    {
                        toggle = Some(b.idx);
                    }
                }
            }
            // The rail's ends: a pill that pages two more months in, the state of the chunk being
            // loaded, or the honest note that there is nothing further.
            let edge_y = canvas.top() + MONTH_BAND_H + DAY_HEADER_H + EDGE_STRIP_GAP * 0.5;
            if edge_left {
                let (label, state) = if self.home.loading_past.is_some() {
                    (t!("⏳ Loading previous 2 months…").to_string(), EdgePill::Loading)
                } else if self.home.past_exhausted {
                    (
                        t!("Reached the earliest recorded news").to_string(),
                        EdgePill::Note,
                    )
                } else {
                    (t!("← Previous 2 months").to_string(), EdgePill::Action)
                };
                let pill = edge_pill(ui, pos2(clip.left() + 10.0, edge_y), false, &label, state, p);
                let pill = if state == EdgePill::Action {
                    pill.on_hover_text(t!("Load the two months before this window"))
                } else {
                    pill
                };
                if pill.clicked() {
                    want_past = true;
                }
            }
            if edge_right {
                let (label, state) = if self.home.loading_future.is_some() {
                    (t!("⏳ Loading next 2 months…").to_string(), EdgePill::Loading)
                } else if self.home.future_exhausted {
                    (
                        t!("No further events announced or estimated yet").to_string(),
                        EdgePill::Note,
                    )
                } else {
                    (t!("Next 2 months →").to_string(), EdgePill::Action)
                };
                let pill = edge_pill(ui, pos2(clip.right() - 10.0, edge_y), true, &label, state, p);
                let pill = if state == EdgePill::Action {
                    pill.on_hover_text(t!("Load the two months after this window"))
                } else {
                    pill
                };
                if pill.clicked() {
                    want_future = true;
                }
            }
            // Last, so the line cuts through the header axis and every swimlane on top of them.
            if today_x >= canvas.left() && today_x <= canvas.right() {
                painter.line_segment(
                    [pos2(today_x, canvas.top()), pos2(today_x, canvas.bottom())],
                    Stroke::new(1.5, p.accent),
                );
                let label = tf!("Today · {}", crate::live::fmt_short_date_time(now));
                let galley = painter.layout_no_wrap(
                    label,
                    FontId::proportional(10.5),
                    p.on_accent,
                );
                let half = galley.size().x * 0.5;
                let cx = today_x.clamp(
                    (canvas.left() + half + 6.0).max(clip.left() + half + 6.0),
                    (canvas.right() - half - 6.0).min(clip.right() - half - 6.0),
                );
                let pill = Rect::from_center_size(
                    pos2(cx, canvas.top() + MONTH_BAND_H * 0.5),
                    vec2(galley.size().x + 16.0, 16.0),
                );
                painter.rect_filled(pill, CornerRadius::same(8), p.accent);
                painter.galley(pill.center() - galley.size() * 0.5, galley, p.on_accent);
            }
        });
        self.home.timeline_offset = out.state.clamped_offset().x;
        if pan_px != 0.0 {
            let target = (self.home.timeline_offset + pan_px).clamp(0.0, max_offset);
            self.home.timeline_scroll_x = Some(target);
            // Rolling past an end is what asks for the next two months.
            if target <= EDGE_EPS && pan_px < 0.0 {
                want_past = true;
            }
            if target >= max_offset - EDGE_EPS && pan_px > 0.0 {
                want_future = true;
            }
            ui.ctx().request_repaint();
        }
        self.home.timeline_want_past |= want_past;
        self.home.timeline_want_future |= want_future;
        if let Some(k) = toggle {
            let key = timeline_key(&c.timeline[k]);
            if self.home.timeline_expanded.contains(&key) {
                self.home.timeline_expanded.remove(&key);
            } else {
                self.home.timeline_expanded.insert(key);
            }
        }
        plan
    }

    /// The vertical layout: one section per date (its header bar, then its cards wrapped across the
    /// window), with the chronological `Today` divider where the past and the future meet, so
    /// nothing has to be scrolled sideways.
    fn timeline_sections(
        &mut self,
        ui: &mut egui::Ui,
        c: &HomeCache,
        columns: &[DateColumn],
        today_serial: i64,
        now: i64,
        dark: bool,
    ) -> Option<EventPreset> {
        let p = pal(ui);
        let mut plan = None;
        let mut divider_drawn = false;
        let width = ui.available_width();
        let per_row = (((width + COLUMN_GAP) / (SECTION_CARD_MIN + COLUMN_GAP)).floor() as usize).max(1);
        let card_w = ((width - COLUMN_GAP * (per_row.saturating_sub(1)) as f32) / per_row as f32)
            .min(width)
            .max(1.0);
        self.timeline_edge_row(ui, true);
        for col in columns {
            let is_today = col.day_serial == today_serial;
            if !divider_drawn && col.day_serial >= today_serial {
                divider_drawn = true;
                self.timeline_today_divider(ui, now);
            }
            let header = ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                let dot = if is_today { p.accent } else { p.weak };
                ui.label(RichText::new("●").size(size::XS).color(dot));
                ui.label(semibold(&column_title(col), size::BODY));
                ui.label(
                    RichText::new(column_subtitle(col))
                        .size(size::XS)
                        .color(p.weak),
                );
                if is_today {
                    badge(ui, t!("Today"), p.accent_strong);
                }
            });
            if is_today && self.home.timeline_jump_today {
                self.home.timeline_jump_today = false;
                header.response.scroll_to_me(Some(egui::Align::Center));
            }
            ui.add_space(6.0);
            for chunk in col.items.chunks(per_row) {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = COLUMN_GAP;
                    for k in chunk {
                        if let Some(cm) = self.timeline_event_card(ui, c, *k, now, dark, card_w) {
                            plan = Some(cm);
                        }
                    }
                });
                ui.add_space(10.0);
            }
            ui.add_space(4.0);
        }
        self.timeline_edge_row(ui, false);
        self.home.timeline_jump_today = false;
        plan
    }

    /// The stacked layout's chronological divider: a rule across the card column labelled with
    /// today's date and time and the server clock, between what ended and what is still ahead.
    fn timeline_today_divider(&mut self, ui: &mut egui::Ui, now: i64) {
        let p = pal(ui);
        let (_, utc) = crate::live::fmt_live_clock_strip(now);
        let label = format!(
            "● {} · {} (Server: {} UTC)",
            t!("Today"),
            crate::live::fmt_short_date_time(now),
            utc
        );
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
        let painter = ui.painter();
        let galley = painter.layout_no_wrap(label, FontId::proportional(11.5), p.accent_strong);
        let y = rect.center().y;
        let half = galley.size().x * 0.5;
        let gap = 10.0;
        let cx = rect.center().x;
        painter.line_segment(
            [pos2(rect.left(), y), pos2((cx - half - gap).max(rect.left()), y)],
            Stroke::new(1.5, p.accent),
        );
        painter.line_segment(
            [
                pos2((cx + half + gap).min(rect.right()), y),
                pos2(rect.right(), y),
            ],
            Stroke::new(1.5, p.accent),
        );
        painter.galley(pos2(cx - half, y - galley.size().y * 0.5), galley, p.accent_strong);
        if self.home.timeline_jump_today {
            self.home.timeline_jump_today = false;
            resp.scroll_to_me(Some(egui::Align::Center));
        }
        ui.add_space(4.0);
    }

    /// The hover menu of a card's banner: the artwork thumbnail when it is cached, then the
    /// details.
    fn timeline_preview(&mut self, ui: &mut egui::Ui, item: &TimelineItem, now: i64) {
        let p = pal(ui);
        ui.set_max_width(320.0);
        if let Some(url) = item.image.clone()
            && let crate::event_banners::BannerSlot::Ready(tex) = self.event_banners.slot(&url)
        {
            ui.add(
                egui::Image::new(&tex)
                    .fit_to_exact_size(vec2(300.0, 73.0))
                    .corner_radius(CornerRadius::same(6)),
            );
            ui.add_space(4.0);
        }
        ui.label(semibold(&item.full_title, size::SM));
        ui.label(
            RichText::new(format!(
                "{} → {}",
                crate::live::fmt_local(item.start),
                crate::live::fmt_local(item.end)
            ))
            .size(size::XS)
            .color(p.weak),
        );
        if item.end <= now {
            ui.label(
                RichText::new(tf!("Ended {}", crate::live::fmt_until(item.end - now)))
                    .size(size::XS)
                    .color(p.weak),
            );
        } else if item.start <= now {
            ui.label(
                RichText::new(tf!("Ends {}", crate::live::fmt_until(item.end - now)))
                    .size(size::XS)
                    .color(p.good),
            );
        } else {
            ui.label(
                RichText::new(tf!("Starts {}", crate::live::fmt_until(item.start - now)))
                    .size(size::XS)
                    .color(p.weak),
            );
        }
        if !item.detail.is_empty() {
            ui.label(RichText::new(item.detail.trim()).size(size::XS).color(p.weak));
        }
        if item.article.is_some() {
            ui.label(
                RichText::new(t!("Click to read the announcement."))
                    .size(size::XS)
                    .color(p.weak),
            );
        }
    }

    /// One event card, shared by both layouts: banner strip with a live/estimated chip, category
    /// eyebrow, wrapped title, calendar date range, a progress bar while it runs, an inline
    /// expandable details drawer, and the announcement / `Info` / `📋 Plan` footer. Returns the CM
    /// to start a plan for when its button was pressed.
    fn timeline_event_card(
        &mut self,
        ui: &mut egui::Ui,
        c: &HomeCache,
        k: usize,
        now: i64,
        dark: bool,
        card_width: f32,
    ) -> Option<EventPreset> {
        let p = pal(ui);
        let item = &c.timeline[k];
        let key = timeline_key(item);
        let expanded = self.home.timeline_expanded.contains(&key);
        let live = now >= item.start && now < item.end;
        let ended = item.end <= now;
        let has_info = !item.detail.is_empty() || item.periods.len() > 1
            || item.full_title != item.name
            || !item.milestones.is_empty();
        let mut plan = None;
        let mut toggle = false;
        let frame = egui::Frame::new()
            .fill(if ended { p.surface } else { p.raised })
            .stroke(Stroke::new(
                1.0,
                if ended {
                    p.border.gamma_multiply(0.6)
                } else {
                    p.border
                },
            ))
            .corner_radius(CornerRadius::same(10));
        let outer = frame.show(ui, |ui| {
            ui.set_width(card_width);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let top_only = CornerRadius {
                    nw: 10,
                    ne: 10,
                    sw: 0,
                    se: 0,
                };
                let (banner, resp) = ui.allocate_exact_size(
                    vec2(ui.available_width(), EVENT_BANNER_HEIGHT),
                    Sense::click(),
                );
                match item
                    .image
                    .as_deref()
                    .map(|url| self.event_banners.slot(url))
                {
                    Some(crate::event_banners::BannerSlot::Ready(tex)) => {
                        paint_banner(ui, banner, &tex, top_only, p.hover);
                    }
                    Some(crate::event_banners::BannerSlot::Loading) => {
                        let color = charts::series(item.cat.slot(), dark);
                        ui.painter().rect_filled(banner, top_only, p.hover);
                        egui::Spinner::new().size(18.0).color(color).paint_at(
                            ui,
                            Rect::from_center_size(banner.center(), vec2(20.0, 20.0)),
                        );
                    }
                    _ => paint_fallback_banner(ui, banner, item, top_only, dark),
                }
                // Only what the card cannot say twice: it runs now, it already ended, or its date
                // is a guess.
                let chip = if item.estimated {
                    Some((t!("≈ Est."), p.warn))
                } else if live {
                    Some((t!("● Live"), p.good))
                } else if ended {
                    Some((t!("✓ Ended"), p.weak))
                } else {
                    None
                };
                if let Some((label, color)) = chip {
                    paint_banner_chip(ui, banner, label, color);
                }
                if resp.clicked()
                    && let Some(id) = item.article
                {
                    crate::ui_util::open_url(&crate::live::article_url(id));
                }
                resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_ui(|ui| self.timeline_preview(ui, item, now));
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width((card_width - 20.0).max(1.0));
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(5.0, 3.0);
                            let color = charts::series(item.cat.slot(), dark);
                            ui.label(RichText::new(item.cat.icon()).size(size::XS).color(color));
                            ui.label(
                                semibold(t!(item.cat.label()), size::XS).color(color),
                            );
                            let mut meta = String::new();
                            if item.estimated {
                                meta.push_str(" · ");
                                meta.push_str(t!("Estimated"));
                            }
                            if item.periods.len() > 1 {
                                meta.push_str(" · ");
                                meta.push_str(&tf!("{} parts", item.periods.len()));
                            }
                            if !meta.is_empty() {
                                ui.label(RichText::new(meta).size(size::XS).color(p.weak));
                            }
                        });
                        let title_text = semibold(item.name.as_str(), size::BODY);
                        let title = ui.add(
                            egui::Label::new(if ended {
                                title_text.color(p.weak)
                            } else {
                                title_text
                            })
                            .wrap(),
                        );
                        if item.full_title != item.name {
                            title.on_hover_text(&item.full_title);
                        }
                        let dates = format!(
                            "📅 {} – {}",
                            crate::live::fmt_day_time(item.start),
                            crate::live::fmt_day_time(item.end)
                        );
                        ui.add(egui::Label::new(
                            RichText::new(dates).size(size::XS).color(p.weak),
                        ))
                        .on_hover_text(timeline_date_tooltip(item, now));
                        if live && item.end > item.start {
                            let frac = ((now - item.start) as f32
                                / (item.end - item.start) as f32)
                                .clamp(0.0, 1.0);
                            ui.add_space(5.0);
                            let (track, _) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 3.5),
                                Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                track,
                                CornerRadius::same(2),
                                p.border.gamma_multiply(0.8),
                            );
                            ui.painter().rect_filled(
                                Rect::from_min_size(
                                    track.min,
                                    vec2(track.width() * frac, track.height()),
                                ),
                                CornerRadius::same(2),
                                charts::series(item.cat.slot(), dark),
                            );
                        }
                        if expanded {
                            ui.add_space(5.0);
                            if item.full_title != item.name {
                                ui.add(egui::Label::new(
                                    RichText::new(&item.full_title)
                                        .size(size::XS)
                                        .color(p.weak),
                                ).wrap());
                            }
                            ui.add(egui::Label::new(
                                RichText::new(timeline_timing(item, now))
                                    .size(size::XS)
                                    .color(if live { p.good } else { p.weak }),
                            ).wrap());
                            if !item.detail.is_empty() {
                                ui.add(egui::Label::new(
                                    RichText::new(item.detail.trim())
                                        .size(size::XS)
                                        .color(p.weak),
                                ).wrap());
                            }
                            if item.periods.len() > 1 {
                                ui.add_space(3.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                    for (i, (s, e)) in item.periods.iter().enumerate() {
                                        badge(
                                            ui,
                                            tf!(
                                                "Part {}: {} – {}",
                                                i + 1,
                                                crate::live::fmt_short_calendar_date(*s),
                                                crate::live::fmt_short_calendar_date(*e)
                                            ),
                                            p.weak,
                                        );
                                    }
                                });
                            }
                            if !item.milestones.is_empty() {
                                ui.add_space(3.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                    for (label, at) in &item.milestones {
                                        badge(
                                            ui,
                                            format!(
                                                "{}: {}",
                                                label,
                                                crate::live::fmt_short_date_time(*at)
                                            ),
                                            p.accent_strong,
                                        );
                                    }
                                });
                            }
                        }
                        ui.add_space(6.0);
                        // Laid out from measured geometry, not nested layouts: a nested
                        // right-to-left row claims the whole remaining height, which would
                        // stretch the card.
                        let (row, _) = ui.allocate_exact_size(
                            vec2(ui.available_width(), FOOTER_H),
                            Sense::hover(),
                        );
                        let mut right = row.right();
                        if item.cat == Cat::Cm {
                            let w = footer_button_width(ui, t!("📋 Plan"));
                            let rect = Rect::from_min_size(
                                pos2(right - w, row.top()),
                                vec2(w, FOOTER_H),
                            );
                            if ui
                                .put(
                                    rect,
                                    egui::Button::new(
                                        RichText::new(t!("📋 Plan"))
                                            .size(size::XS)
                                            .color(p.accent_strong),
                                    )
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::new(
                                        1.0,
                                        p.accent_strong.gamma_multiply(0.7),
                                    ))
                                    .corner_radius(CornerRadius::same(7))
                                    .wrap_mode(egui::TextWrapMode::Extend),
                                )
                                .on_hover_text(t!(
                                    "Start a new plan with this course and its conditions filled in"
                                ))
                                .clicked()
                            {
                                plan = self.cm_for_item(item);
                            }
                            right -= w + FOOTER_GAP;
                        }
                        if has_info {
                            let label = if expanded {
                                tf!("Info ⌃")
                            } else {
                                tf!("Info ⌄")
                            };
                            let w = footer_button_width(ui, &label);
                            let rect = Rect::from_min_size(
                                pos2(right - w, row.top()),
                                vec2(w, FOOTER_H),
                            );
                            if ui
                                .put(
                                    rect,
                                    egui::Button::new(
                                        RichText::new(label).size(size::XS).color(p.weak),
                                    )
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                toggle = true;
                            }
                            right -= w + FOOTER_GAP;
                        }
                        // Whatever is left of the row: the announcement link, or how soon it
                        // starts, elided so a long countdown never reaches the buttons.
                        let left = Rect::from_min_max(
                            row.left_top(),
                            pos2((right - FOOTER_GAP).max(row.left() + 1.0), row.bottom()),
                        );
                        if let Some(id) = item.article {
                            let hit = paint_line_elided(
                                ui,
                                left,
                                t!("Event details →"),
                                FontId::proportional(size::XS),
                                p.link,
                            );
                            if ui
                                .interact(
                                    hit,
                                    ui.scope_id().with(("tl_link", k)),
                                    Sense::click(),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                crate::ui_util::open_url(&crate::live::article_url(id));
                            }
                        } else {
                            let text = timeline_timing(item, now);
                            let hit = paint_line_elided(
                                ui,
                                left,
                                &text,
                                FontId::proportional(size::XS),
                                p.weak,
                            );
                            ui.interact(
                                hit,
                                ui.scope_id().with(("tl_when", k)),
                                Sense::hover(),
                            )
                            .on_hover_text(text);
                        }
                    });
            });
        });
        if outer.response.contains_pointer() {
            ui.painter().rect_stroke(
                outer.response.rect,
                CornerRadius::same(10),
                Stroke::new(1.0, p.accent.gamma_multiply(0.75)),
                StrokeKind::Inside,
            );
        }
        if toggle && expanded {
            self.home.timeline_expanded.remove(&key);
        } else if toggle {
            self.home.timeline_expanded.insert(key);
        }
        plan
    }
    /// The `EventPreset` a "CM: …" timeline item stands for.
    fn cm_for_item(&self, item: &TimelineItem) -> Option<EventPreset> {
        let name = item.name.strip_prefix("CM: ")?;
        self.kb
            .umalator_presets
            .iter()
            .find(|e| {
                e.is_cm()
                    && e.name == name
                    && (item.article.is_none() || e.article == item.article)
            })
            .cloned()
    }

    fn home_continue(&mut self, ui: &mut egui::Ui, c: &HomeCache) {
        let p = pal(ui);
        let now = crate::live::now();
        let mut open = None;
        if c.recent_plans.is_empty() && self.sim.compare.is_none() && c.recent_results.is_empty() {
            ui.label(RichText::new(t!("Nothing to pick up yet. Plans you save, races you simulate and results you log show up here.")).size(size::SM).color(p.weak));
            ui.add_space(6.0);
            if ui.button(t!("📋 Plan a career")).clicked() {
                self.go_career(CareerTab::Plan);
            }
        } else if c.recent_plans.is_empty() {
            ui.label(
                RichText::new(t!("No saved plans yet: Career → Plan makes one."))
                    .size(size::SM)
                    .color(p.weak),
            );
        }
        for (path, title, modified) in c.recent_plans.iter().take(3) {
            ui.horizontal(|ui| {
                if ui
                    .link(format!("📋 {}", crate::ui_util::truncate(title, 44)))
                    .on_hover_text(title)
                    .clicked()
                {
                    open = Some(path.clone());
                }
                ui.label(
                    RichText::new(tf!("saved {}", crate::live::fmt_ago(now - modified)))
                        .size(size::XS)
                        .color(p.weak),
                );
            });
        }
        if let Some(path) = open
            && self.open_plan_file(&path)
        {
            self.go_career(CareerTab::Plan);
        }
        if let Some(r) = &self.sim.compare {
            ui.add_space(6.0);
            let lead = r.mean.abs();
            let who = if r.mean >= 0.0 { "Uma 2" } else { "Uma 1" };
            let runs = r.gaps.len();
            let mut open_sim = false;
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t!("🏁 Last race:")).color(p.weak));
                ui.label(tf!(
                    "{} won by {} L on average over {} runs.",
                    who,
                    format!("{lead:.2}"),
                    runs
                ));
                open_sim = ui.link(t!("Open")).clicked();
            });
            if open_sim {
                self.go_career(CareerTab::Race);
            }
        }
        if !c.recent_results.is_empty() {
            ui.add_space(6.0);
            ui.label(
                RichText::new(t!("Latest results"))
                    .size(size::SM)
                    .color(p.weak),
            );
            for (log, date, summary) in c.recent_results.iter().take(3) {
                ui.horizontal_wrapped(|ui| {
                    ui.label(semibold(*log, size::SM));
                    ui.label(
                        RichText::new(format!("{date} · {summary}"))
                            .size(size::SM)
                            .color(p.weak),
                    );
                });
            }
        }
    }

    fn home_stable(&mut self, ui: &mut egui::Ui, c: &HomeCache, ease: f32) {
        let p = pal(ui);
        let dark = ui.visuals().dark_mode;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            for (k, (label, (owned, total))) in ["Umas", "SSR cards", "SR cards"]
                .into_iter()
                .zip(c.completion)
                .enumerate()
            {
                let shown = (owned as f32 * ease).round();
                charts::ring(
                    ui,
                    92.0,
                    shown,
                    total as f32,
                    charts::series([0, 4, 2][k], dark),
                    &format!("{shown:.0}"),
                    &tf!("{0} of {1}", t!(label), total),
                )
                .on_hover_text(tf!(
                    "You own {} of the {} {} released on Global ({}%).",
                    owned,
                    total,
                    t!(label),
                    format!("{:.0}", owned as f32 / total.max(1) as f32 * 100.0)
                ));
            }
        });
        let mut below: Vec<Uma> = self
            .roster
            .umas
            .iter()
            .filter(|u| u.potential < 5)
            .cloned()
            .collect();
        below.sort_by(|a, b| {
            b.stars
                .cmp(&a.stars)
                .then(a.potential.cmp(&b.potential))
                .then(a.name.cmp(&b.name))
        });
        ui.add_space(8.0);
        ui.label(semibold(tf!("Potential to raise ({})", below.len()), size::SM)).on_hover_text(t!("Umas with skills still locked behind potential, highest stars first. Click one to see which."));
        if below.is_empty() {
            ui.label(RichText::new(t!("Every uma is at P5. Nice!")).color(p.good));
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for u in below.iter().take(5) {
                let (rect, resp) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::click());
                if let Some(uri) = self.art_uri("umas", u.id) {
                    egui::Image::new(uri)
                        .corner_radius(CornerRadius::same(8))
                        .paint_at(ui, rect);
                }
                crate::ui_util::potential_badge(ui.painter(), rect.right_bottom(), u.potential);
                if resp
                    .on_hover_text(format!(
                        "{} {}★ P{}",
                        u.display_name(),
                        u.stars,
                        u.potential
                    ))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.jump.set(Some(Jump::Uma(u.id)));
                }
            }
            if below.len() > 5 {
                ui.label(RichText::new(tf!("+{} more", below.len() - 5)).color(p.weak));
            }
        });
    }

    fn cards_by_type(&self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let cards = &self.roster.cards;
        let rows: Vec<(CardType, [usize; 4])> = CardType::ALL
            .into_iter()
            .map(|t| {
                let of = |r: Rarity, mlb: bool| {
                    cards
                        .iter()
                        .filter(|c| c.card_type == t && c.rarity == r && c.is_mlb() == mlb)
                        .count()
                };
                (
                    t,
                    [
                        of(Rarity::SSR, true),
                        of(Rarity::SSR, false),
                        of(Rarity::SR, true),
                        of(Rarity::SR, false),
                    ],
                )
            })
            .filter(|(_, n)| n.iter().sum::<usize>() > 0)
            .collect();
        if rows.is_empty() {
            ui.label(RichText::new(t!("No support cards yet.")).color(p.weak));
            return;
        }
        let max = rows
            .iter()
            .map(|(_, n)| n.iter().sum::<usize>())
            .max()
            .unwrap_or(1)
            .max(1);
        for (t, n) in &rows {
            ui.horizontal(|ui| {
                ui.add_sized(
                    [86.0, 18.0],
                    egui::Label::new(
                        RichText::new(format!("{} {}", type_icon(t.label()), t.label()))
                            .size(size::SM)
                            .color(crate::ui_util::type_text(ui, t.label())),
                    ),
                );
                let width = (ui.available_width() - 52.0).max(100.0);
                let (rect, resp) = ui.allocate_exact_size(vec2(width, 14.0), Sense::hover());
                let painter = ui.painter();
                painter.rect_filled(rect, CornerRadius::same(4), p.raised);
                let color = type_color(*t);
                let mut x = rect.left();
                for (i, &k) in n.iter().enumerate() {
                    if k == 0 {
                        continue;
                    }
                    let w = width * k as f32 / max as f32;
                    let seg = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
                    let fill = color.gamma_multiply(SEGMENTS[i].1);
                    // A 2 px gap between segments.
                    painter.rect_filled(
                        Rect::from_min_max(seg.min, pos2(seg.right() - 2.0, seg.bottom())),
                        CornerRadius::same(3),
                        fill,
                    );
                    if w > 18.0 {
                        painter.text(
                            seg.center() - vec2(1.0, 0.0),
                            Align2::CENTER_CENTER,
                            k.to_string(),
                            FontId::proportional(10.5),
                            charts::ink_on(fill),
                        );
                    }
                    x += w;
                }
                resp.on_hover_text(tf!(
                    "{}: SSR maxed {} · other SSR {} · SR maxed {} · other SR {}",
                    t.label(),
                    n[0],
                    n[1],
                    n[2],
                    n[3]
                ));
                ui.label(
                    RichText::new(n.iter().sum::<usize>().to_string())
                        .size(size::SM)
                        .color(p.weak),
                );
            });
        }
        ui.add_space(4.0);
        // The legend: each segment's shade, on one neutral colour.
        let items: Vec<(Color32, &str)> = SEGMENTS
            .iter()
            .map(|(label, a)| (p.accent.gamma_multiply(*a), t!(*label)))
            .collect();
        charts::legend(ui, &items);
    }

    fn home_aptitude(&self, ui: &mut egui::Ui, c: &HomeCache) {
        let p = pal(ui);
        let rows: Vec<&str> = Distance::ALL.iter().map(|d| d.label()).collect();
        let cols = ["Front", "Pace", "Late", "End"];
        let w = ((ui.available_width() - 70.0) / 4.0).clamp(48.0, 110.0);
        charts::heat_grid(ui, &rows, &cols, &c.aptitude, vec2(w, 28.0), |i, j| {
            let names = &c.aptitude_names[i][j];
            format!(
                "{} {}: {}",
                Distance::ALL[i].label(),
                Style::ALL[j].label(),
                if names.is_empty() {
                    t!("nobody with A or better yet").to_string()
                } else {
                    names.clone()
                }
            )
        });
        let gaps: Vec<String> = (0..4)
            .flat_map(|i| (0..4).map(move |j| (i, j)))
            .filter(|(i, j)| c.aptitude[*i][*j] == 0)
            .map(|(i, j)| format!("{} {}", Distance::ALL[i].label(), Style::ALL[j].label()))
            .collect();
        if !gaps.is_empty() {
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(
                    RichText::new(tf!(
                        "No one yet for: {}. Pink sparks from parents can raise an aptitude.",
                        gaps.join(", ")
                    ))
                    .size(size::SM)
                    .color(p.weak),
                )
                .wrap(),
            );
        }
    }

    /// Today's uma: seeded by the date, ↻ shows another.
    fn home_uma_of_day(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let mut umas: Vec<Uma> = self.roster.umas.clone();
        if umas.is_empty() {
            ui.label(RichText::new(t!("Add umas to meet one each day.")).color(p.weak));
            return;
        }
        umas.sort_by_key(|u| u.id);
        let day = crate::tab_planner::day_number(&today()).max(0) as usize;
        let u = umas[(day.wrapping_mul(2_654_435_761) + self.home.uma_offset) % umas.len()].clone();
        let Some(info) = self.kb.umas.get(&u.id).cloned() else {
            return;
        };
        let mut plan = false;
        ui.horizontal(|ui| {
            if let Some(uri) = self.art_uri("umas", u.id) {
                ui.add(
                    egui::Image::new(uri)
                        .fit_to_exact_size(vec2(84.0, 84.0))
                        .corner_radius(CornerRadius::same(12)),
                );
            }
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    ui.label(semibold(&u.name, size::LG));
                    if ui.small_btn("↻").on_hover_text(t!("Another one")).clicked() {
                        self.home.uma_offset += 1;
                    }
                });
                ui.label(
                    RichText::new(format!("{} · {}★ P{}", u.outfit, u.stars, u.potential))
                        .color(p.weak),
                );
                // Her best aptitudes.
                let a = &info.aptitude;
                let mut best: Vec<(String, String)> = Distance::ALL
                    .iter()
                    .map(|d| (d.label().to_string(), a.distance(*d).to_string()))
                    .chain(
                        Style::ALL
                            .iter()
                            .map(|s| (s.label().to_string(), a.style(*s).to_string())),
                    )
                    .collect();
                best.sort_by_key(|(_, g)| std::cmp::Reverse(grade_rank(g)));
                let top: Vec<String> = best
                    .iter()
                    .take(2)
                    .map(|(n, g)| format!("{n} {g}"))
                    .collect();
                ui.label(RichText::new(tf!("Best at {}", top.join(" · "))).size(size::SM));
                if let Some(unique) = info.skills.iter().find(|s| {
                    self.kb
                        .skills
                        .get(&s.id)
                        .is_some_and(|k| k.tier() == "Unique")
                }) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t!("Unique")).size(size::SM).color(p.weak));
                        self.skill_link(ui, unique.id, false);
                    });
                }
                plan = ui.add(egui::Button::new(t!("📋 Plan with her"))).clicked();
            });
        });
        if plan {
            match self.kb.upcoming_cms(&today()).first().copied().cloned() {
                Some(cm) => self.plan_for_cm(&cm),
                None => {
                    self.planner.plan = Plan::default();
                    self.planner.open_file = None;
                    self.go_career(CareerTab::Plan);
                }
            }
            self.planner.plan.trainee = Some(u.id);
        }
    }

    fn home_trainer(&self, ui: &mut egui::Ui, c: &HomeCache) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            ui.label(semibold(
                self.roster
                    .profile
                    .clone()
                    .unwrap_or_else(|| t!("Trainer").into()),
                size::LG,
            ));
            if let Some(since) = &c.trainer_since {
                ui.label(
                    RichText::new(tf!("trainer since {}", since))
                        .size(size::SM)
                        .color(p.weak),
                );
            }
        });
        let earned = c.badges.iter().filter(|b| b.3).count();
        ui.label(
            RichText::new(tf!("{0} of {1} badges", earned, c.badges.len()))
                .size(size::SM)
                .color(p.weak),
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (icon, name, how, got) in &c.badges {
                let fill = if *got {
                    p.accent
                        .gamma_multiply(if ui.visuals().dark_mode { 0.22 } else { 0.12 })
                } else {
                    p.raised
                };
                let stroke = Stroke::new(1.0, if *got { p.accent_strong } else { p.border });
                let text = RichText::new(format!("{icon} {}", t!(*name)))
                    .size(size::SM)
                    .color(if *got { p.text } else { p.weak });
                crate::ui_util::pill(ui, text, fill, stroke).on_hover_text(if *got {
                    tf!("Earned: {}", t!(*how))
                } else {
                    tf!("To earn it: {}", t!(*how))
                });
            }
        });
    }

    /// Card art tiles with a caption; a click opens the card.
    fn art_tiles(&self, ui: &mut egui::Ui, ids: &[(u32, String)]) {
        let p = pal(ui);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            for (id, caption) in ids {
                let Some(info) = self.kb.cards.get(id) else {
                    continue;
                };
                let (rect, resp) = ui.allocate_exact_size(vec2(60.0, 98.0), Sense::click());
                let img = Rect::from_min_size(rect.min, vec2(60.0, 80.0));
                if resp.hovered() {
                    ui.painter().add(
                        egui::Shadow {
                            offset: [0, 3],
                            blur: 10,
                            spread: 0,
                            color: Color32::from_black_alpha(60),
                        }
                        .as_shape(img, CornerRadius::same(6)),
                    );
                }
                match self.art_uri("cards", *id) {
                    Some(uri) => egui::Image::new(uri)
                        .corner_radius(CornerRadius::same(6))
                        .paint_at(ui, img),
                    None => crate::ui_util::placeholder(
                        ui.painter(),
                        img,
                        crate::ui_util::type_color_str(&info.kind),
                        &info.uma,
                    ),
                }
                ui.painter().text(
                    pos2(img.center().x, img.bottom() + 9.0),
                    Align2::CENTER_CENTER,
                    caption,
                    FontId::proportional(10.5),
                    p.weak,
                );
                if resp
                    .on_hover_text(format!(
                        "{} {} [{}] ({})",
                        info.rarity, info.uma, info.title, info.kind
                    ))
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.jump.set(Some(Jump::Card(*id)));
                }
            }
        });
    }

    fn home_showcase(&self, ui: &mut egui::Ui, c: &HomeCache) {
        let p = pal(ui);
        let (Some(cm), Some(m)) = (&c.cm, &c.meta) else {
            ui.label(
                RichText::new(t!("The community sheet has nothing for the next CM yet."))
                    .color(p.weak),
            );
            return;
        };
        ui.label(
            RichText::new(tf!("For the {} as a {}", cm.name, m.top.label()))
                .size(size::SM)
                .color(p.weak),
        );
        if c.showcase.is_empty() {
            ui.label(RichText::new(t!("None of the sheet's core cards for it are in your collection yet: see Missing pieces.")).color(p.weak));
            return;
        }
        let ids: Vec<(u32, String)> = c
            .showcase
            .iter()
            .take(8)
            .map(|(id, _)| (*id, "★★★".to_string()))
            .collect();
        self.art_tiles(ui, &ids);
    }

    fn home_wishlist(&self, ui: &mut egui::Ui, c: &HomeCache) {
        let p = pal(ui);
        let Some(cm) = &c.cm else { return };
        if c.meta.is_none() {
            ui.label(
                RichText::new(t!("The community sheet has nothing for the next CM yet."))
                    .color(p.weak),
            );
            return;
        }
        if c.wishlist.is_empty() {
            ui.label(
                RichText::new(tf!(
                    "You own every card in the sheet's decks for the {}.",
                    cm.name
                ))
                .color(p.good),
            );
            return;
        }
        let ids: Vec<(u32, String)> = c
            .wishlist
            .iter()
            .take(8)
            .map(|(id, tier)| (*id, tier.to_string()))
            .collect();
        self.art_tiles(ui, &ids);
        if c.wishlist.len() > 8 {
            ui.label(
                RichText::new(tf!("+{} more", c.wishlist.len() - 8))
                    .size(size::SM)
                    .color(p.weak),
            );
        }
    }

    fn home_tip(&mut self, ui: &mut egui::Ui, c: &HomeCache) {
        let p = pal(ui);
        if c.tips.is_empty() {
            return;
        }
        let day = crate::tab_planner::day_number(&today()).max(0) as usize;
        let (term, text, source) =
            &c.tips[(day.wrapping_mul(40_503) + self.home.tip_offset) % c.tips.len()];
        ui.horizontal(|ui| {
            // A fact from knowledge/mechanics.md has no term: it reads as the headline itself.
            if term.is_empty() {
                ui.label(RichText::new("💡").size(size::MD));
            } else {
                ui.label(semibold(t!(term), size::MD));
            }
            if ui.small_btn("↻").on_hover_text(t!("Another one")).clicked() {
                self.home.tip_offset += 1;
            }
        });
        ui.add(
            egui::Label::new(if term.is_empty() {
                semibold(t!(text), size::BODY)
            } else {
                RichText::new(t!(text))
            })
            .wrap(),
        );
        ui.label(
            RichText::new(tf!("Source: {}", source))
                .size(size::XS)
                .color(p.weak),
        );
    }

    /// A new plan for a Champions Meeting, opened in the Planner.
    pub(crate) fn plan_for_cm(&mut self, cm: &EventPreset) {
        self.planner.plan = Plan::default();
        self.planner.open_file = None;
        let msg = match self.planner.plan.apply_cm(&self.kb, cm) {
            Some(note) => (tf!("New plan for the {}; {}.", cm.name, note), true),
            None => (
                tf!(
                    "New plan for the {} ({}): course and conditions filled in. Next, pick a trainee.",
                    cm.name,
                    cm.date
                ),
                false,
            ),
        };
        self.toast_flag(msg);
        self.go_career(CareerTab::Plan);
    }
}

/// What the CM card's buttons ask for.
enum CmAction {
    New,
    Open(std::path::PathBuf),
    Simulate(std::path::PathBuf),
    Trainee(u32),
}

/// Disabled skills grouped by name: ("Night Races", "◎ ○ ×").
pub(crate) fn disabled_groups(
    kb: &crate::knowledge::Knowledge,
    ids: &[u32],
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for id in ids {
        let name = kb.skill_name(*id);
        let (base, mark) = match name.trim_end().char_indices().last() {
            Some((i, c)) if matches!(c, '◎' | '○' | '×') => {
                (name[..i].trim().to_string(), c.to_string())
            }
            _ => (name.clone(), String::new()),
        };
        match out.iter_mut().find(|(b, _)| *b == base) {
            Some((_, marks)) => {
                if !mark.is_empty() {
                    marks.push(' ');
                    marks.push_str(&mark);
                }
            }
            None => out.push((base, mark)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use eframe::egui;

    /// Every widget title draws on a tall screen.
    #[test]
    fn every_home_widget_draws() {
        let mut a = crate::App::for_tests();
        let ctx = egui::Context::default();
        crate::theme::install(&ctx, crate::theme::Mode::Dark);
        let mut texts: Vec<String> = Vec::new();
        for _ in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1400.0, 4000.0),
                )),
                ..Default::default()
            };
            let out = crate::ui_util::test_frame(&ctx, input, |ui| a.frame(ui));
            texts = out
                .shapes
                .iter()
                .filter_map(|s| {
                    if let egui::Shape::Text(t) = &s.shape {
                        Some(t.galley.text().to_string())
                    } else {
                        None
                    }
                })
                .collect();
        }
        for (english, vietnamese) in [
            ("Coming up", "Sắp diễn ra"),
            ("Continue where you left off", "Tiếp tục nơi bạn dừng lại"),
            ("Your stable", "Đội uma của bạn"),
            ("Support cards by type", "Support card theo loại"),
            ("Who can run where", "Ai có thể chạy ở đâu"),
            ("Uma of the day", "Uma trong ngày"),
            ("Trainer card", "Thẻ trainer"),
            ("Missing pieces", "Mảnh ghép còn thiếu"),
            ("Did you know?", "Bạn có biết?"),
        ] {
            assert!(
                texts
                    .iter()
                    .any(|t| t.as_str() == english || t.as_str() == vietnamese),
                "{english} missing"
            );
        }
    }

    /// Scrolling doesn't change the layout: a card scrolled above the window once padded itself
    /// by its negative screen position, so Home couldn't scroll to its last rows.
    #[test]
    fn layout_does_not_depend_on_scroll() {
        let place = |offset: f32| {
            let mut a = crate::App::for_tests();
            a.debug_scroll = Some(offset);
            let ctx = egui::Context::default();
            crate::theme::install(&ctx, crate::theme::Mode::Dark);
            let mut y = None;
            for f in 0..4 {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1400.0, 1600.0),
                    )),
                    time: Some(f64::from(f) * 0.1),
                    ..Default::default()
                };
                let out = crate::ui_util::test_frame(&ctx, input, |ui| a.frame(ui));
                y = out.shapes.iter().find_map(|s| {
                    if let egui::Shape::Text(t) = &s.shape {
                        (t.galley.text() == "Your stable" || t.galley.text() == "Đội uma của bạn")
                            .then_some(t.pos.y + offset)
                    } else {
                        None
                    }
                });
            }
            y.expect("Your stable on screen")
        };
        let (top, scrolled) = (place(0.0), place(700.0));
        assert!(
            (top - scrolled).abs() < 1.0,
            "Your stable moved from {top} to {scrolled} when scrolling"
        );
    }
}
