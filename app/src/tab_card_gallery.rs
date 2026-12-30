//! Card gallery: browse all support card artwork (Global knowledge base plus optional local
//! Global/JP game install assets) with instant search, filters, a virtualized tile grid and a
//! keyboard-navigable preview lightbox.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Instant;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Margin, Rect, RichText, Sense, Stroke, Vec2, pos2,
    vec2,
};

use crate::agent::DeckSetVisual;
use crate::collection_kit as kit;
use crate::data::{self, CardType, Roster};
use crate::gameaudio::master::{MasterSuccessionRelations, MasterUmaProfile};
use crate::gameaudio::{
    self, ManifestEntry, MasterSupportCard, master, meta, texture::TextureManager,
};
use crate::inheritance::{self, InheritanceEngine, InheritanceResult, LegacyPick};
use crate::knowledge::{
    Aptitude, CardInfo, Distance, Knowledge, Style, Surface, UmaInfo, effect, grade_rank,
};
use crate::recommend::{
    DeckLbOptions, RecommendEnv, infer_best_goal_for_uma, suggest_decks_hybrid_with_lb,
};
use crate::settings_page::SettingsPage;
use crate::tab_planner::{Fit, Plan, skill_fit_for_kb};
use crate::theme::{pal, size};
use crate::ui_util::{
    self, UiExt, badge, empty_state, matches_query, placeholder, semibold, tile_ring, truncate,
    type_color_str, type_icon, web_link,
};
use crate::uma_profile::{UmaProfile, merge_uma_profile_with_sources, styles_at_least_b};
use crate::umamoe::{BorrowSource, BorrowableTrainer, UmaMoeCharacter, UmaMoeSnapshot};
use crate::{App, CollectionTab, Jump, Tab};

const GALLERY_CARD_W: f32 = 128.0;
const GALLERY_CARD_H: f32 = GALLERY_CARD_W * 346.0 / 260.0;
/// Maximum number of skill chips shown in each vertical column of "Skill hints".
const SKILL_HINTS_PER_COL: usize = 5;
/// Maximum number of suitable umamusume outfits listed in the preview modal.
const SUITABLE_UMA_LIMIT: usize = 8;
/// At most this many outfits of the same character are kept in "Suitable Umamusume".
const MAX_OUTFITS_PER_NAME: usize = 2;

/// Distinct 6-card sets the Umamusume detail modal can ask the deep analysis for.
const DECK_SET_COUNT_DEFAULT: usize = 1;
const DECK_SET_COUNT_MAX: usize = 3;
const DECK_SET_COUNT_CHOICES: [usize; 2] = [DECK_SET_COUNT_DEFAULT, DECK_SET_COUNT_MAX];
/// Settings key remembering whether the deep deck analysis may ask the AI model for a review.
const DECK_USE_AI_SETTING: &str = "deck_advisor_use_ai";
/// Settings key remembering which Umamusume encyclopedia data sources are toggled on.
const UMA_SOURCES_SETTING: &str = "encyclopedia_uma_sources";
/// Repaint interval while a deep deck analysis reports progress from its worker thread.
const DECK_PROGRESS_REPAINT_MS: u64 = 120;
/// Height caps of the inline AI refine chat transcript in compact and expanded modes.
const REFINE_CHAT_COMPACT_MAX_H: f32 = 340.0;
const REFINE_CHAT_EXPANDED_MAX_H: f32 = 560.0;
/// Reading-height floor of the refine transcript once messages exist.
const REFINE_CHAT_MIN_H: f32 = 220.0;
/// Horizontal space kept clear inside the refine transcript for its scrollbar.
const REFINE_CHAT_SCROLLBAR_RESERVE_X: f32 = 16.0;
/// Inner padding of each refine chat message bubble.
const REFINE_BUBBLE_PAD_X: i8 = 12;
const REFINE_BUBBLE_PAD_Y: i8 = 9;
/// Vertical gap between consecutive refine chat messages.
const REFINE_MESSAGE_GAP_Y: f32 = 8.0;
/// Minimum height of the multiline refine composer.
const REFINE_COMPOSER_MIN_H: f32 = 54.0;
/// Width below which the refine composer stacks its Send button under the input.
const REFINE_COMPOSER_INLINE_MIN_W: f32 = 300.0;
/// Horizontal gap between the deck grid and the analysis column of the wide detail modal.
const DECK_COLUMN_GAP: f32 = 10.0;
/// Widest share of the modal the deck grid column may take: one set, and several sets.
const DECK_GRID_SINGLE_SHARE: f32 = 0.45;
const DECK_GRID_MULTI_SHARE: f32 = 0.56;
/// Display names of the five trained stats, in stat-index order.
const STAT_NAMES: [&str; 5] = ["Speed", "Stamina", "Power", "Guts", "Wit"];

/// Uniform enlargement applied to both detail modal caps (+60%).
const DETAIL_MODAL_SCALE: f32 = 1.60;
/// Unscaled maximum widths of the Support Card and Umamusume detail modals.
const BASE_CARD_MODAL_MAX_W: f32 = 980.0;
const BASE_UMA_MODAL_MAX_W: f32 = 1080.0;
/// Minimum content widths of the two detail modals on compact viewports.
const CARD_MODAL_MIN_W: f32 = 680.0;
const UMA_MODAL_MIN_W: f32 = 760.0;
/// Total horizontal gutter kept between a detail modal and the viewport edges.
const DETAIL_MODAL_MARGIN_X: f32 = 36.0;
/// Horizontal chrome added by egui's modal popup frame (inner margins + stroke) on both sides.
const MODAL_FRAME_CHROME_X: f32 = 24.0;
/// Horizontal space kept clear inside the vertical detail scroll area for its scrollbar.
const MODAL_SCROLLBAR_RESERVE_X: f32 = 18.0;
/// Long badge or title text is elided to this character budget inside detail modal pills.
const MODAL_BADGE_MAX_CHARS: usize = 44;
/// Width reserved for the label column of the profile metadata grid.
const PROFILE_LABEL_COL_W: f32 = 96.0;
/// Minimum width of one support-effect cell in the deck summary grid.
const DECK_SUMMARY_CELL_MIN_W: f32 = 165.0;
const EFFECT_CELL_PAD_X: f32 = 8.0;
const EFFECT_CELL_PAD_Y: f32 = 4.0;
const EFFECT_CELL_VALUE_GAP: f32 = 8.0;
const EFFECT_CELL_MIN_H: f32 = 22.0;
/// Width below which the two Inheritance parent cards stack vertically.
const INHERIT_PARENT_STACK_W: f32 = 520.0;
/// Total vertical gutter kept above and below a detail modal.
const DETAIL_MODAL_MARGIN_Y: f32 = 36.0;
/// Header row plus popup frame chrome reserved outside each modal's scroll viewport.
const DETAIL_MODAL_CHROME_H: f32 = 110.0;
/// Floor for the modal width budget so tiny windows still get a usable dialog.
const DETAIL_MODAL_MIN_FIT_W: f32 = 360.0;
/// Floor for the modal scroll height on very short windows.
const DETAIL_MODAL_MIN_SCROLL_H: f32 = 240.0;
/// Support Card preview artwork width as a share of the modal and its pixel bounds.
const CARD_PREVIEW_ART_SHARE: f32 = 0.28;
const CARD_PREVIEW_ART_MIN_W: f32 = 320.0;
const CARD_PREVIEW_ART_MAX_W: f32 = 440.0;
/// Base Umamusume header portrait and its cap at the largest modal width.
const UMA_PORTRAIT_BASE_W: f32 = 170.0;
const UMA_PORTRAIT_BASE_H: f32 = 220.0;
const UMA_PORTRAIT_MAX_SCALE: f32 = 1.27;
/// Maximum number of Inheritance results kept per gallery session.
const INHERIT_CACHE_MAX_ENTRIES: usize = 24;
/// Height egui's Modal default area previously trapped the Umamusume detail modal at.
const UMA_MODAL_PREV_EFFECTIVE_H: f32 = 400.0;
/// Vertical enlargement applied to the Umamusume detail modal height.
const UMA_MODAL_HEIGHT_SCALE: f32 = 1.55;
/// Target share of the viewport height for the Umamusume detail modal on tall displays.
const UMA_MODAL_VIEWPORT_H_SHARE: f32 = 0.78;
/// Pinned top header, pinned bottom footer and popup frame margins outside the scroll viewport.
const UMA_MODAL_CHROME_H: f32 = 128.0;
/// Breakpoint above which the Umamusume detail modal lays its bands out in two columns.
const UMA_MODAL_WIDE_W: f32 = 900.0;

/// Target content width and scroll-viewport height for a detail modal inside `content`.
fn detail_modal_size(content: Rect, base_min_w: f32, base_max_w: f32) -> Vec2 {
    let max_fit_w = (content.width() - DETAIL_MODAL_MARGIN_X - MODAL_FRAME_CHROME_X)
        .max(DETAIL_MODAL_MIN_FIT_W);
    let min_w = base_min_w.min(max_fit_w);
    let width = (base_max_w * DETAIL_MODAL_SCALE).clamp(min_w, max_fit_w);
    let scroll_h = (content.height() - DETAIL_MODAL_MARGIN_Y - DETAIL_MODAL_CHROME_H)
        .max(DETAIL_MODAL_MIN_SCROLL_H);
    vec2(width, scroll_h)
}

/// Modal width, total height and scroll-viewport height for the Umamusume detail popup.
#[derive(Clone, Copy, Debug, PartialEq)]
struct UmaModalGeometry {
    width: f32,
    height: f32,
    scroll_h: f32,
}

/// Computes the Umamusume detail modal geometry inside `content`, at least +55% taller than the
/// old egui default-area height and clamped to fit compact viewports.
fn uma_detail_modal_geometry(content: Rect) -> UmaModalGeometry {
    let width = detail_modal_size(content, UMA_MODAL_MIN_W, BASE_UMA_MODAL_MAX_W).x;
    let max_fit_h = (content.height() - DETAIL_MODAL_MARGIN_Y)
        .max(DETAIL_MODAL_MIN_SCROLL_H + UMA_MODAL_CHROME_H);
    let height = (UMA_MODAL_PREV_EFFECTIVE_H * UMA_MODAL_HEIGHT_SCALE)
        .max(content.height() * UMA_MODAL_VIEWPORT_H_SHARE)
        .min(max_fit_h);
    let scroll_h = (height - UMA_MODAL_CHROME_H).max(DETAIL_MODAL_MIN_SCROLL_H);
    UmaModalGeometry {
        width,
        height,
        scroll_h,
    }
}

fn scenario_hover_text(kb: &Knowledge, name: &str) -> String {
    let Some((sc, approximated)) = kb.resolve_scenario_spec(name) else {
        return name.to_string();
    };
    let mut text = sc.card_note.clone();
    if approximated {
        text += &format!(
            "\n{}",
            t!("Modeled from the latest scenario until this one has its own data.")
        );
    }
    if !sc.link.is_empty() {
        text += &tf!("\nLinked: {}. {}", sc.link.join(", "), sc.link_note);
    }
    text
}

fn modal_card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

/// Draws `left` and `right` side by side on wide modals, stacked as full-width bands otherwise.
fn uma_two_columns(
    ui: &mut egui::Ui,
    wide: bool,
    left_share: f32,
    gap: f32,
    left: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) {
    if wide {
        let usable = (ui.available_width() - gap).max(0.0);
        let left_w = usable * left_share;
        let right_w = usable - left_w;
        let default_spacing_x = ui.spacing().item_spacing.x;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.allocate_ui_with_layout(
                vec2(left_w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = default_spacing_x;
                    left(ui);
                },
            );
            ui.add_space(gap);
            ui.allocate_ui_with_layout(
                vec2(right_w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = default_spacing_x;
                    right(ui);
                },
            );
        });
    } else {
        left(ui);
        ui.add_space(8.0);
        right(ui);
    }
}

fn modal_profile_card(
    ui: &mut egui::Ui,
    uma: &UmaInfo,
    profile: &UmaProfile,
    portrait: Vec2,
    portrait_uri: Option<&str>,
) {
    modal_card(ui, |ui| {
        let p = pal(ui);
        ui.label(semibold(t!("Profile"), size::MD));
        ui.add_space(4.0);
        if let Some(col) = profile.color_main.as_deref().and_then(parse_hex_color) {
            let bar = Rect::from_min_size(
                ui.cursor().left_top(),
                vec2(ui.available_width().min(260.0), 4.0),
            );
            ui.painter().rect_filled(bar, CornerRadius::same(2), col);
            ui.add_space(8.0);
        }
        ui.horizontal_top(|ui| {
            let (rect, _) = ui.allocate_exact_size(portrait, Sense::hover());
            match portrait_uri {
                Some(uri) => {
                    egui::Image::new(uri)
                        .corner_radius(CornerRadius::same(12))
                        .paint_at(ui, rect);
                }
                None => placeholder(ui.painter(), rect, p.accent, &uma.name),
            }
            ui.add_space(12.0);
            ui.vertical(|ui| {
                let meta_w = (ui.available_width() - 8.0).max(60.0);
                ui.set_max_width(meta_w);
                let value_w = (meta_w - PROFILE_LABEL_COL_W - 10.0).max(60.0);
                egui::Grid::new(("uma_profile_meta", uma.id))
                    .num_columns(2)
                    .max_col_width(value_w)
                    .spacing(vec2(10.0, 4.0))
                    .show(ui, |ui| {
                        let meta_row = |ui: &mut egui::Ui, label: &str, value: Option<String>| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(t!(label)).size(size::SM).color(p.weak),
                                )
                                .wrap(),
                            );
                            match value {
                                Some(value) => {
                                    ui.add(
                                        egui::Label::new(RichText::new(value).size(size::SM))
                                            .wrap(),
                                    );
                                }
                                None => {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(profile.missing_label())
                                                .size(size::XS)
                                                .color(p.weak),
                                        )
                                        .wrap(),
                                    );
                                }
                            }
                            ui.end_row();
                        };
                        meta_row(ui, "Height", profile.height_cm.map(|h| format!("{h} cm")));
                        meta_row(ui, "Weight", profile.weight.clone());
                        meta_row(ui, "Birthday", profile.birthday.clone());
                        meta_row(ui, "Measurements", profile.measurements.clone());
                        meta_row(
                            ui,
                            "Uma ID",
                            Some(format!("{} · chara {}", uma.id, uma.chara_id)),
                        );
                    });
            });
        });
    });
}

fn modal_story_card(ui: &mut egui::Ui, uma: &UmaInfo, profile: &UmaProfile) {
    modal_card(ui, |ui| {
        let p = pal(ui);
        ui.label(semibold(t!("Story & lore"), size::MD));
        ui.add_space(4.0);
        if let Some(catchphrase) = &profile.catchphrase {
            ui.label(
                RichText::new(format!("“{catchphrase}”"))
                    .italics()
                    .color(p.text),
            );
        }
        if let Some(bio) = &profile.bio {
            ui.label(RichText::new(bio).size(size::SM));
        } else if profile.catchphrase.is_none() {
            ui.label(
                RichText::new(profile.missing_label())
                    .size(size::SM)
                    .color(p.weak),
            );
        }
        ui.add_space(8.0);
        ui.label(RichText::new(t!("Best fit")).size(size::XS).color(p.weak));
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            let (surface, surface_grade) = best_surface_grade(&uma.aptitude);
            badge(
                ui,
                format!("{} {}", surface.label(), surface_grade),
                p.accent_strong,
            );
            let (distance, distance_grade) = best_distance_grade(&uma.aptitude);
            badge(
                ui,
                format!("{} {}", distance.label(), distance_grade),
                p.accent_strong,
            );
            let (style, style_grade) = best_style_grade(&uma.aptitude);
            badge(
                ui,
                format!("{} {}", style.short(), style_grade),
                p.accent_strong,
            );
            let stat_names = ["Speed", "Stamina", "Power", "Guts", "Wit"];
            for (i, growth) in uma.growth.iter().enumerate() {
                if *growth > 0 {
                    badge(ui, format!("{} +{}%", t!(stat_names[i]), growth), p.gold);
                }
            }
        });
    });
}

fn modal_unique_row(
    ui: &mut egui::Ui,
    kb: &Knowledge,
    sim: Option<&crate::sim::data::SimData>,
    unique: Option<u32>,
    jump_target: &mut Option<u32>,
) {
    let p = pal(ui);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        ui.label(RichText::new(t!("Unique")).size(size::XS).color(p.weak));
        match unique {
            Some(id) => uma_skill_chip(ui, kb, sim, id, false, false, jump_target),
            None => {
                ui.label(RichText::new("—").color(p.weak));
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn modal_skill_row(
    ui: &mut egui::Ui,
    label: &str,
    ids: &[u32],
    dim: bool,
    from_event: bool,
    kb: &Knowledge,
    sim: Option<&crate::sim::data::SimData>,
    jump_target: &mut Option<u32>,
) {
    if ids.is_empty() {
        return;
    }
    let p = pal(ui);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
        let label_color = if dim { p.weak.gamma_multiply(0.55) } else { p.weak };
        ui.label(RichText::new(label).size(size::XS).color(label_color));
        for id in ids {
            uma_skill_chip(ui, kb, sim, *id, dim, from_event, jump_target);
        }
    });
}

fn modal_potential_skill_ids(uma: &UmaInfo, potential: u8) -> Vec<u32> {
    uma.skills
        .iter()
        .filter(|s| s.potential == potential)
        .map(|s| s.id)
        .collect()
}

fn modal_skills_card(
    ui: &mut egui::Ui,
    kb: &Knowledge,
    sim: Option<&crate::sim::data::SimData>,
    uma: &UmaInfo,
    owned_potential: Option<u8>,
    preview_potential: &mut Option<(u32, u8)>,
    jump_target: &mut Option<u32>,
) {
    let default_p = owned_potential.unwrap_or(5).clamp(1, 5);
    let active_p = match *preview_potential {
        Some((id, p)) if id == uma.id => p.clamp(1, 5),
        _ => default_p,
    };
    modal_card(ui, |ui| {
        let p = pal(ui);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
            ui.label(semibold(t!("Skills"), size::MD));
            ui.label(RichText::new(t!("Potential")).size(size::XS).color(p.weak));
            for pot in 1..=5u8 {
                let on = active_p == pot;
                let lbl = format!("P{pot}");
                if ui_util::chip(ui, on, &lbl, None)
                    .on_hover_text(t!("Preview skills unlocked at this Potential level"))
                    .clicked()
                {
                    *preview_potential = Some((uma.id, pot));
                }
            }
            if owned_potential.is_some_and(|op| active_p != op)
                && ui.small_btn(t!("↺ Reset")).clicked()
            {
                *preview_potential = None;
            }
        });
        ui.add_space(4.0);
        let evolved: Vec<u32> = uma.evolved.iter().map(|e| e.evolved).collect();
        if ui.available_width() >= 420.0 {
            ui.columns(2, |cols| {
                modal_unique_row(&mut cols[0], kb, sim, uma.unique_skill, jump_target);
                let p1 = modal_potential_skill_ids(uma, 1);
                modal_skill_row(
                    &mut cols[0],
                    "P1",
                    &p1,
                    1 > active_p,
                    false,
                    kb,
                    sim,
                    jump_target,
                );
                modal_skill_row(
                    &mut cols[0],
                    t!("Evolved"),
                    &evolved,
                    false,
                    false,
                    kb,
                    sim,
                    jump_target,
                );
                for potential in 2..=5u8 {
                    let ids = modal_potential_skill_ids(uma, potential);
                    let lbl = if potential > active_p {
                        format!("🔒 P{potential}")
                    } else {
                        format!("P{potential}")
                    };
                    modal_skill_row(
                        &mut cols[1],
                        &lbl,
                        &ids,
                        potential > active_p,
                        false,
                        kb,
                        sim,
                        jump_target,
                    );
                }
                modal_skill_row(
                    &mut cols[1],
                    t!("Event"),
                    &uma.event_skills,
                    false,
                    true,
                    kb,
                    sim,
                    jump_target,
                );
            });
        } else {
            modal_unique_row(ui, kb, sim, uma.unique_skill, jump_target);
            for potential in 1..=5u8 {
                let ids = modal_potential_skill_ids(uma, potential);
                let lbl = if potential > active_p {
                    format!("🔒 P{potential}")
                } else {
                    format!("P{potential}")
                };
                modal_skill_row(
                    ui,
                    &lbl,
                    &ids,
                    potential > active_p,
                    false,
                    kb,
                    sim,
                    jump_target,
                );
            }
            modal_skill_row(
                ui,
                t!("Event"),
                &uma.event_skills,
                false,
                true,
                kb,
                sim,
                jump_target,
            );
            modal_skill_row(
                ui,
                t!("Evolved"),
                &evolved,
                false,
                false,
                kb,
                sim,
                jump_target,
            );
        }
    });
}

fn modal_career_card(ui: &mut egui::Ui, uma: &UmaInfo) {
    modal_card(ui, |ui| {
        let p = pal(ui);
        ui.label(semibold(t!("Career objectives & events"), size::MD));
        ui.add_space(2.0);
        if uma.objectives.is_empty() {
            ui.label(
                RichText::new(t!("No objectives data."))
                    .size(size::SM)
                    .color(p.weak),
            );
        } else {
            for objective in &uma.objectives {
                ui.label(
                    RichText::new(format!(
                        "{} · {} — {}",
                        objective.when, objective.race, objective.goal
                    ))
                    .size(size::SM),
                );
            }
        }
        ui.add_space(4.0);
        egui::CollapsingHeader::new(t!("Career events"))
            .id_salt(("uma_events", uma.id))
            .default_open(false)
            .show(ui, |ui| {
                if uma.events.is_empty() {
                    ui.label(
                        RichText::new(t!("No event data."))
                            .size(size::SM)
                            .color(p.weak),
                    );
                } else {
                    for event in &uma.events {
                        ui.label(semibold(event.name.clone(), size::SM));
                        if let Some(option) = event.options.first() {
                            ui.label(
                                RichText::new(format!(
                                    "{} — {}",
                                    option.label,
                                    option.outcomes.join(" / ")
                                ))
                                .size(size::XS)
                                .color(p.weak),
                            );
                        }
                    }
                }
            });
    });
}

fn modal_short_effect(kind: u32, name: &str) -> &str {
    match kind {
        effect::FRIENDSHIP => t!("Friendship"),
        effect::TRAINING => t!("Training"),
        effect::MOOD => t!("Mood"),
        effect::SPECIALTY => t!("Specialty"),
        effect::RACE => t!("Race bonus"),
        effect::HINT_FREQ => t!("Hint freq."),
        effect::HINT_LEVELS => t!("Hint levels"),
        effect::INIT_BOND => t!("Initial bond"),
        effect::FAIL_PROTECT => t!("Fail protect"),
        effect::ENERGY_COST => t!("Energy cost"),
        effect::SKILL_POINTS => t!("Skill points"),
        effect::WIT_RECOVERY => t!("Wit recovery"),
        _ => name,
    }
}

/// Quick totals of one recommended deck: type mix, summed support effects at actual levels,
/// expected career stats/SP and skill-hint fit.
struct DeckQuickSummary {
    type_counts: Vec<(String, usize)>,
    card_count: usize,
    friend_label: String,
    effects: Vec<(u32, &'static str, i32)>,
    stat_parts: Vec<String>,
    expected_stats: Option<[f64; 5]>,
    expected_sp: Option<f64>,
    hint_fits: (usize, usize, usize),
}

fn deck_quick_summary(kb: &Knowledge, set: &DeckSetVisual) -> DeckQuickSummary {
    let mut slots: Vec<&crate::agent::DeckSlotVisual> = set.cards.iter().collect();
    if let Some(friend) = &set.friend {
        slots.push(friend);
    }
    let mut type_counts: BTreeMap<String, usize> = BTreeMap::new();
    for slot in &slots {
        if let Some(info) = kb.cards.get(&slot.id) {
            *type_counts.entry(info.kind.clone()).or_default() += 1;
        }
    }
    let sum = |kind: u32| -> i32 {
        slots
            .iter()
            .filter_map(|slot| {
                kb.cards
                    .get(&slot.id)
                    .and_then(|info| info.effect(kind, u32::from(slot.level)))
            })
            .sum()
    };
    let effects = effect::KEY
        .iter()
        .map(|(kind, name)| (*kind, *name, sum(*kind)))
        .filter(|(_, _, value)| *value != 0)
        .collect();
    let stat_names = ["Speed", "Stamina", "Power", "Guts", "Wit"];
    let stat_parts = stat_names
        .iter()
        .enumerate()
        .filter_map(|(i, name)| {
            let bonus = sum(effect::SPEED + i as u32);
            let init = sum(effect::INIT_SPEED + i as u32);
            (bonus != 0 || init != 0).then(|| format!("{} +{bonus}/+{init}", t!(*name)))
        })
        .collect();
    let mut hint_ids: BTreeSet<u32> = BTreeSet::new();
    for slot in &slots {
        if let Some(info) = kb.cards.get(&slot.id) {
            hint_ids.extend(info.hints.iter().chain(&info.event_skills).copied());
        }
    }
    let mut plan = Plan::default();
    plan.style = set.style;
    plan.distance = set.distance;
    plan.surface = set.surface;
    let mut hint_fits = (0usize, 0usize, 0usize);
    for id in hint_ids {
        match skill_fit_for_kb(kb, &plan, id) {
            Fit::Target => hint_fits.0 += 1,
            Fit::General => hint_fits.1 += 1,
            Fit::Other => hint_fits.2 += 1,
        }
    }
    let friend_label = set
        .friend
        .as_ref()
        .map(|f| tf!(" · friend LB{} Lv{}", f.lb, f.level))
        .unwrap_or_default();
    DeckQuickSummary {
        type_counts: type_counts.into_iter().collect(),
        card_count: slots.len(),
        friend_label,
        effects,
        stat_parts,
        expected_stats: set.expected_stats,
        expected_sp: set.expected_sp,
        hint_fits,
    }
}

/// Draws one key-value tile inside "Deck summary" -> "Support effects" using exact painter
/// coordinates so the label and value never collide even when a parent tweaks `item_spacing`.
fn draw_effect_kv_cell(
    ui: &mut egui::Ui,
    width: f32,
    label: &str,
    full_name: &str,
    value: i32,
) {
    let p = pal(ui);
    let val_text = value.to_string();
    let val_galley = ui.painter().layout_no_wrap(
        val_text.clone(),
        FontId::new(
            size::SM,
            egui::FontFamily::Name(crate::theme::SEMIBOLD.into()),
        ),
        p.text,
    );
    let row_h = (val_galley.size().y + EFFECT_CELL_PAD_Y * 2.0).max(EFFECT_CELL_MIN_H);
    let (rect, resp) = ui.allocate_exact_size(vec2(width.max(40.0), row_h), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), p.raised);
        let val_w = val_galley.size().x;
        let val_pos = pos2(
            rect.right() - EFFECT_CELL_PAD_X - val_w,
            rect.center().y - val_galley.size().y * 0.5,
        );
        ui.painter().galley(val_pos, val_galley, p.text);
        let label_right = (val_pos.x - EFFECT_CELL_VALUE_GAP).max(rect.left() + EFFECT_CELL_PAD_X);
        let label_rect = Rect::from_min_max(
            pos2(rect.left() + EFFECT_CELL_PAD_X, rect.top()),
            pos2(label_right, rect.bottom()),
        );
        ui_util::paint_text_elided(
            ui.painter(),
            label_rect,
            label,
            FontId::proportional(size::XS),
            p.weak,
        );
    }
    resp.on_hover_text(format!("{full_name}: {val_text}"));
}

fn modal_deck_summary_panel(ui: &mut egui::Ui, summary: &DeckQuickSummary) {
    modal_card(ui, |ui| {
        let p = pal(ui);
        ui.label(semibold(t!("Deck summary"), size::MD));
        ui.add_space(4.0);
        ui.label(RichText::new(t!("Type mix")).size(size::XS).color(p.weak));
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            for (kind, count) in &summary.type_counts {
                badge(
                    ui,
                    format!("{} {} ×{}", type_icon(kind), t!(kind), count),
                    type_color_str(kind),
                );
            }
            ui.label(
                RichText::new(tf!("{} cards{}", summary.card_count, summary.friend_label))
                    .size(size::SM)
                    .color(p.weak),
            );
        });
        if !summary.effects.is_empty() {
            ui.add_space(5.0);
            ui.label(
                RichText::new(t!("Support effects"))
                    .size(size::XS)
                    .color(p.weak),
            )
            .on_hover_text(t!(
                "Sums of each card's effect at its level. Data, not a simulation."
            ));
            ui.add_space(2.0);
            let gap = 6.0;
            let cols = ((ui.available_width() + gap) / DECK_SUMMARY_CELL_MIN_W)
                .floor()
                .clamp(1.0, 4.0) as usize;
            let cell = (ui.available_width() - gap * (cols - 1) as f32) / cols as f32;
            ui.push_id("uma_deck_summary_effects", |ui| {
                egui::Grid::new("uma_deck_summary_effects_grid")
                    .num_columns(cols)
                    .spacing([gap, gap])
                    .show(ui, |ui| {
                        for (i, (kind, name, value)) in summary.effects.iter().enumerate() {
                            draw_effect_kv_cell(
                                ui,
                                cell,
                                modal_short_effect(*kind, name),
                                t!(*name),
                                *value,
                            );
                            if (i + 1) % cols == 0 {
                                ui.end_row();
                            }
                        }
                    });
            });
        }
        if !summary.stat_parts.is_empty() {
            ui.add_space(3.0);
            ui.add(
                egui::Label::new(
                    RichText::new(tf!(
                        "Stat bonus / initial:  {}",
                        summary.stat_parts.join("  ·  ")
                    ))
                    .size(size::XS)
                    .color(p.weak),
                )
                .wrap(),
            );
        }
        if let Some(stats) = summary.expected_stats {
            ui.add_space(5.0);
            ui.label(
                RichText::new(t!("Expected stats"))
                    .size(size::XS)
                    .color(p.weak),
            );
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (i, name) in ["Speed", "Stamina", "Power", "Guts", "Wit"]
                    .iter()
                    .enumerate()
                {
                    badge(
                        ui,
                        format!("{} {:.0}", t!(*name), stats[i]),
                        p.accent_strong,
                    );
                }
            });
        }
        if let Some(sp) = summary.expected_sp {
            ui.add_space(4.0);
            badge(ui, tf!("Expected SP: {}", format!("{:.0}", sp)), p.good);
        }
        let (fit, general, wrong) = summary.hint_fits;
        if fit + general + wrong > 0 {
            ui.add_space(5.0);
            ui.add(
                egui::Label::new(
                    RichText::new(tf!(
                        "💡 Skill hints from the deck: {} fit · {} anywhere · {} wrong",
                        fit,
                        general,
                        wrong
                    ))
                    .size(size::SM)
                    .color(p.weak),
                )
                .wrap(),
            );
        }
    });
}

/// Cheap `{:.0}` formatting for the numbers shown in badges and audit lines.
fn whole(value: f64) -> String {
    format!("{value:.0}")
}

/// Deep-analysis panel of one recommended deck: engine and AI notice, whole-deck synergy verdict,
/// deck score, expected stats against the scenario caps, strengths, warnings, key skills and a
/// collapsible per-card audit.
fn modal_deck_analysis_panel(ui: &mut egui::Ui, kb: &Knowledge, set: &DeckSetVisual) -> bool {
    let mut open_ai_settings = false;
    modal_card(ui, |ui| {
        let p = pal(ui);
        ui.label(semibold(t!("Deep analysis & 6-card synergy"), size::MD));
        if !set.engine_label.is_empty() || !set.scenario.is_empty() {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                if !set.engine_label.is_empty() {
                    let response = badge(
                        ui,
                        ui_util::truncate(&set.engine_label, MODAL_BADGE_MAX_CHARS),
                        if set.is_ai { p.good } else { p.accent_strong },
                    );
                    if set.engine_label.chars().count() > MODAL_BADGE_MAX_CHARS {
                        response.on_hover_text(&set.engine_label);
                    }
                }
                if !set.scenario.is_empty() {
                    let label = tf!("Scenario: {}", set.scenario);
                    let response = badge(
                        ui,
                        ui_util::truncate(&label, MODAL_BADGE_MAX_CHARS),
                        p.sky,
                    );
                    if label.chars().count() > MODAL_BADGE_MAX_CHARS {
                        response.on_hover_text(&label);
                    }
                }
                if set
                    .cards
                    .iter()
                    .chain(set.friend.iter())
                    .any(|slot| slot.is_scenario_core)
                {
                    badge(ui, t!("⭐ Scenario core reserved"), p.gold);
                }
            });
        }
        if let Some(notice) = &set.ai_notice {
            ui.add_space(4.0);
            egui::Frame::new()
                .fill(p.warn.gamma_multiply(0.12))
                .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.45)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::Label::new(RichText::new(notice).size(size::SM).color(p.warn))
                                .wrap(),
                        );
                        if ui.small_btn(t!("⚙ AI settings")).clicked() {
                            open_ai_settings = true;
                        }
                    });
                });
        }
        if !set.synergy_verdict.is_empty() {
            ui.add_space(5.0);
            ui.add(egui::Label::new(RichText::new(&set.synergy_verdict).size(size::SM)).wrap());
        }
        if let Some(score) = set.deck_score {
            ui.add_space(5.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                badge(ui, tf!("Deck score: {}", whole(f64::from(score))), p.gold);
            });
        }
        if !set.claim_basis.is_empty() {
            ui.add_space(if set.deck_score.is_some() { 3.0 } else { 5.0 });
            let basis: Vec<String> = set
                .claim_basis
                .split(" + ")
                .map(|b| t!(b).to_string())
                .collect();
            ui.add(
                egui::Label::new(
                    RichText::new(tf!("Basis: {}", basis.join(" · ")))
                        .size(size::XS)
                        .color(p.weak),
                )
                .wrap(),
            );
        }
        if let Some(stats) = set.expected_stats {
            ui.add_space(5.0);
            ui.label(
                RichText::new(t!("Expected stats"))
                    .size(size::XS)
                    .color(p.weak),
            );
            ui.add_space(2.0);
            let caps: Option<[f64; 5]> = if set.scenario.is_empty() {
                None
            } else {
                kb.resolve_scenario_spec(&set.scenario)
                    .map(|(spec, _)| spec.stat_caps)
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (i, name) in STAT_NAMES.iter().enumerate() {
                    let value = stats[i];
                    let cap = caps.map(|c| c[i]).filter(|c| *c > 0.0);
                    let label = match cap {
                        Some(cap) => tf!(
                            "{} {}/{}",
                            t!(*name),
                            whole(value),
                            whole(cap)
                        ),
                        None => tf!("{} {}", t!(*name), whole(value)),
                    };
                    let color = if cap.is_some_and(|cap| value >= cap) {
                        p.good
                    } else {
                        p.accent_strong
                    };
                    badge(ui, label, color);
                }
            });
        }
        if let Some(sp) = set.expected_sp {
            ui.add_space(4.0);
            badge(
                ui,
                tf!("Expected SP (simulation): {}", whole(sp)),
                p.good,
            );
        }
        if !set.strengths.is_empty() {
            ui.add_space(5.0);
            ui.label(RichText::new(t!("Strengths")).size(size::XS).color(p.weak));
            for line in &set.strengths {
                ui.add(
                    egui::Label::new(
                        RichText::new(tf!("✅ {}", line))
                            .size(size::SM)
                            .color(p.good),
                    )
                    .wrap(),
                );
            }
        }
        if !set.warnings.is_empty() {
            ui.add_space(5.0);
            ui.label(RichText::new(t!("Warnings")).size(size::XS).color(p.weak));
            for line in &set.warnings {
                ui.add(
                    egui::Label::new(
                        RichText::new(tf!("⚠ {}", line))
                            .size(size::SM)
                            .color(p.warn),
                    )
                    .wrap(),
                );
            }
        }
        if !set.top_skills.is_empty() {
            ui.add_space(5.0);
            ui.label(
                RichText::new(t!("Key skills from the deck"))
                    .size(size::XS)
                    .color(p.weak),
            );
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for name in &set.top_skills {
                    badge(ui, name.clone(), p.accent);
                }
            });
        }
        let mut slots: Vec<(&crate::agent::DeckSlotVisual, bool)> =
            set.cards.iter().map(|slot| (slot, false)).collect();
        if let Some(friend) = &set.friend {
            slots.push((friend, true));
        }
        if !slots.is_empty() {
            ui.add_space(6.0);
            egui::CollapsingHeader::new(t!("Card-by-card stat & skill audit"))
                .id_salt(("uma_deck_audit", set.uma_id, set.title.clone()))
                .default_open(false)
                .show(ui, |ui| {
                    for (slot, is_friend) in &slots {
                        let name = kb
                            .cards
                            .get(&slot.id)
                            .map(|info| format!("{} [{}]", info.uma, info.title))
                            .unwrap_or_else(|| tf!("Card {}", slot.id));
                        ui.add(
                            egui::Label::new(semibold(name, size::SM)).wrap(),
                        );
                        let lb_txt = ui_util::lb_label(slot.lb);
                        let state = if *is_friend {
                            tf!("🤝 Friend · {} · Lv {}", lb_txt, slot.level)
                        } else if slot.owned {
                            tf!("Owned · {} · Lv {}", lb_txt, slot.level)
                        } else {
                            tf!("Not owned · {} · Lv {}", lb_txt, slot.level)
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 2.0);
                            ui_util::lb_widget(ui, slot.lb, 4.5);
                            ui.label(
                                RichText::new(state)
                                    .size(size::XS)
                                    .color(ui_util::lb_color(ui, slot.lb)),
                            );
                            if slot.lb < 4 {
                                let max_lv = crate::data::Rarity::from_id(slot.id)
                                    .map_or(50, |r| r.max_level(4));
                                ui.label(
                                    RichText::new(tf!("(MLB Lv {})", max_lv))
                                        .size(size::XS)
                                        .color(p.weak),
                                );
                            }
                            if slot.is_scenario_core {
                                badge(ui, t!("⭐ Scenario"), p.gold);
                            }
                        });
                        if let Some(score) = slot.card_score {
                            ui.label(
                                RichText::new(tf!("Score {}", whole(f64::from(score))))
                                    .size(size::XS)
                                    .color(p.weak),
                            );
                        }
                        if !slot.stat_summary.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(tf!("Stats: {}", slot.stat_summary))
                                        .size(size::XS),
                                )
                                .wrap(),
                            );
                        }
                        if !slot.skill_summary.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(tf!("Skills: {}", slot.skill_summary))
                                        .size(size::XS)
                                        .color(p.weak),
                                )
                                .wrap(),
                            );
                        }
                        if !slot.role_reason.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(tf!("Why: {}", slot.role_reason))
                                        .size(size::XS)
                                        .color(p.weak),
                                )
                                .wrap(),
                            );
                        }
                        ui.add_space(4.0);
                    }
                });
        }
    });
    open_ai_settings
}

/// Umamusume detail header portrait scaled from its base size up to the capped size.
fn uma_portrait_size(modal_w: f32) -> Vec2 {
    let scale = (modal_w / BASE_UMA_MODAL_MAX_W).clamp(1.0, UMA_PORTRAIT_MAX_SCALE);
    vec2(UMA_PORTRAIT_BASE_W * scale, UMA_PORTRAIT_BASE_H * scale)
}

/// Where the gallery's card list comes from.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub(crate) enum GallerySource {
    /// Every card in `knowledge/data/cards.json` (uma.guide Global data).
    #[default]
    KnowledgeGlobal,
    /// Every card in the local Global game install (`master.mdb` + game bundles).
    LocalGlobal,
    /// Every card in the local JP game install (`master.mdb` + game bundles).
    LocalJp,
}

impl GallerySource {
    pub fn label(self) -> &'static str {
        match self {
            Self::KnowledgeGlobal => "Global DB",
            Self::LocalGlobal => "Local Global",
            Self::LocalJp => "Local JP",
        }
    }

    pub fn region(self) -> Option<gameaudio::GameRegion> {
        match self {
            Self::KnowledgeGlobal => None,
            Self::LocalGlobal => Some(gameaudio::GameRegion::Global),
            Self::LocalJp => Some(gameaudio::GameRegion::Jp),
        }
    }
}

/// How the gallery grid is ordered.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum GallerySort {
    #[default]
    NewestFirst,
    OldestFirst,
    NameAsc,
    RarityDesc,
    IdDesc,
}

impl GallerySort {
    pub const ALL: [GallerySort; 5] = [
        GallerySort::NewestFirst,
        GallerySort::OldestFirst,
        GallerySort::NameAsc,
        GallerySort::RarityDesc,
        GallerySort::IdDesc,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::NewestFirst => "Newest first",
            Self::OldestFirst => "Oldest first",
            Self::NameAsc => "Name (A–Z)",
            Self::RarityDesc => "Rarity (high to low)",
            Self::IdDesc => "ID (high to low)",
        }
    }
}

/// Top-level mode inside the renamed Encyclopedia tab.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum GalleryMode {
    #[default]
    SupportCards,
    Umamusume,
}

impl GalleryMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::SupportCards => "🃏 Support cards",
            Self::Umamusume => "🐴 Umamusume",
        }
    }
}

/// How the Umamusume catalog grid is ordered.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum UmaSort {
    #[default]
    NewestFirst,
    OldestFirst,
    NameAsc,
    IdAsc,
}

impl UmaSort {
    pub const ALL: [UmaSort; 4] = [
        UmaSort::NewestFirst,
        UmaSort::OldestFirst,
        UmaSort::NameAsc,
        UmaSort::IdAsc,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::NewestFirst => "Newest first",
            Self::OldestFirst => "Oldest first",
            Self::NameAsc => "Name (A–Z)",
            Self::IdAsc => "ID (low to high)",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum UmaSourceKind {
    GlobalDb,
    LocalGlobal,
    LocalJp,
    UmaMoe,
}

/// Persisted manual source toggles for `Encyclopedia → Umamusume`.
/// Only `Global DB` is enabled by default; optional sources must be toggled on explicitly.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct UmaSourceSelection {
    pub global_db: bool,
    pub local_global: bool,
    pub local_jp: bool,
    pub uma_moe: bool,
}

impl Default for UmaSourceSelection {
    fn default() -> Self {
        Self {
            global_db: true,
            local_global: false,
            local_jp: false,
            uma_moe: false,
        }
    }
}

impl UmaSourceSelection {
    pub fn load() -> Self {
        crate::settings::get(UMA_SOURCES_SETTING)
            .and_then(|value| serde_json::from_value::<Self>(value).ok())
            .map(Self::sanitized)
            .unwrap_or_default()
    }

    pub fn save(self) {
        crate::settings::set(UMA_SOURCES_SETTING, serde_json::json!(self));
    }

    fn sanitized(self) -> Self {
        if self.any_enabled() {
            self
        } else {
            Self::default()
        }
    }

    pub fn enabled_count(self) -> usize {
        usize::from(self.global_db)
            + usize::from(self.local_global)
            + usize::from(self.local_jp)
            + usize::from(self.uma_moe)
    }

    pub fn any_enabled(self) -> bool {
        self.enabled_count() > 0
    }

    pub fn is_enabled(self, kind: UmaSourceKind) -> bool {
        match kind {
            UmaSourceKind::GlobalDb => self.global_db,
            UmaSourceKind::LocalGlobal => self.local_global,
            UmaSourceKind::LocalJp => self.local_jp,
            UmaSourceKind::UmaMoe => self.uma_moe,
        }
    }

    pub fn region_enabled(self, region: gameaudio::GameRegion) -> bool {
        match region {
            gameaudio::GameRegion::Global => self.local_global,
            gameaudio::GameRegion::Jp => self.local_jp,
        }
    }

    /// Enabled local game regions in profile/affinity priority order (Global before JP).
    pub fn enabled_regions(self) -> Vec<gameaudio::GameRegion> {
        let mut out = Vec::with_capacity(2);
        if self.local_global {
            out.push(gameaudio::GameRegion::Global);
        }
        if self.local_jp {
            out.push(gameaudio::GameRegion::Jp);
        }
        out
    }

    fn slot_mut(&mut self, kind: UmaSourceKind) -> &mut bool {
        match kind {
            UmaSourceKind::GlobalDb => &mut self.global_db,
            UmaSourceKind::LocalGlobal => &mut self.local_global,
            UmaSourceKind::LocalJp => &mut self.local_jp,
            UmaSourceKind::UmaMoe => &mut self.uma_moe,
        }
    }

    /// Toggles `kind`, preventing the final active source from being turned off and refusing
    /// unconfigured local installs with an actionable settings hint.
    pub fn toggle(&mut self, kind: UmaSourceKind, available: bool) -> Result<bool, &'static str> {
        if self.is_enabled(kind) {
            if self.enabled_count() <= 1 {
                return Err("At least one source must stay enabled.");
            }
            *self.slot_mut(kind) = false;
            return Ok(false);
        }
        if !available {
            return Err(match kind {
                UmaSourceKind::LocalGlobal => {
                    "Configure the local Global game folder in Settings → Game audio first."
                }
                UmaSourceKind::LocalJp => {
                    "Configure the local JP game folder in Settings → Game audio first."
                }
                UmaSourceKind::GlobalDb | UmaSourceKind::UmaMoe => {
                    "At least one source must stay enabled."
                }
            });
        }
        *self.slot_mut(kind) = true;
        Ok(true)
    }
}

fn region_chip_label(region: gameaudio::GameRegion) -> &'static str {
    match region {
        gameaudio::GameRegion::Global => "Local Global",
        gameaudio::GameRegion::Jp => "Local JP",
    }
}

fn region_source_label(region: gameaudio::GameRegion) -> &'static str {
    match region {
        gameaudio::GameRegion::Global => "Local Global master.mdb",
        gameaudio::GameRegion::Jp => "Local JP master.mdb",
    }
}

#[derive(Clone, Default)]
pub(crate) struct MasterRegionBundle {
    pub profiles: HashMap<i32, MasterUmaProfile>,
    pub relations: MasterSuccessionRelations,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) struct DeckRecKey {
    pub uma_id: u32,
    pub style: Style,
    pub surface: Surface,
    pub distance: Distance,
    pub scenario: String,
    pub owned_only: bool,
    pub friend_lb: u8,
    pub unowned_lb: u8,
    /// How many distinct 6-card sets the deep analysis returns.
    pub set_count: usize,
    /// Whether the deep analysis may ask the configured AI model for a review.
    pub use_ai: bool,
    /// UI language the cached analysis and AI notice were produced in.
    pub lang: crate::lang::Lang,
    /// Detected AI provider label + model id (never credentials), so changing the provider in
    /// Settings invalidates stale cached analysis.
    pub ai_provider_sig: Option<(String, String)>,
    pub thinking_sig: (
        crate::ai_thinking::ThinkingMode,
        crate::ai_thinking::ThinkingDepth,
        bool,
    ),
    pub search_sig: (bool, bool, bool, bool),
    pub roster_hash: u64,
}

pub(crate) fn roster_hash(roster: &Roster) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for c in &roster.cards {
        (c.id, c.lb, c.level).hash(&mut h);
    }
    for u in &roster.umas {
        (u.id, u.stars, u.potential).hash(&mut h);
    }
    h.finish()
}

/// Identity of a card in the gallery (source + card id).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct GalleryCardKey {
    pub source: GallerySource,
    pub id: u32,
}

/// One skill shown in a card's "Skill hints" list.
#[derive(Clone, Debug)]
pub(crate) struct GalleryCardSkill {
    pub id: u32,
    /// True when the card grants the skill through a support event rather than a hint.
    pub from_event: bool,
}

/// Unified view record rendered by the gallery, independent of the underlying data source.
#[derive(Clone, Debug)]
pub(crate) struct GalleryCard {
    pub key: GalleryCardKey,
    pub id: u32,
    pub uma: String,
    pub title: String,
    pub rarity: String,
    pub kind: String,
    pub release: String,
    /// Lowercased skill hint names, for search matching.
    pub hints: String,
    /// Deduplicated skill hints followed by card event skills, for the preview columns.
    pub skill_items: Vec<GalleryCardSkill>,
    pub owned_lb: Option<u8>,
    pub source: GallerySource,
}

impl GalleryCard {
    pub fn display_name(&self) -> String {
        if self.title.is_empty() {
            format!("{} ({})", self.uma, self.id)
        } else {
            format!("{} [{}]", self.uma, self.title)
        }
    }
}

struct LocalCatalog {
    cards: Vec<MasterSupportCard>,
    manifest: Arc<Vec<ManifestEntry>>,
    game_path: String,
}

pub(crate) struct CardGalleryState {
    pub mode: GalleryMode,
    pub search: String,
    pub source: GallerySource,
    pub rarity: Option<String>,
    pub kind: Option<String>,
    pub sort: GallerySort,
    pub include_upcoming: bool,
    pub owned_only: bool,
    /// Optional LB filter (`0..=4`) applied when `owned_only` is active.
    pub owned_lb_filter: Option<u8>,
    /// Transient preview LB (`(card_id, lb)`) in the Support Card Preview modal.
    pub preview_lb: Option<(u32, u8)>,
    /// Transient preview level (`(card_id, level)`) in the Support Card Preview modal.
    pub preview_level: Option<(u32, u8)>,
    /// Transient Potential preview (`(uma_id, 1..=5)`) in the Umamusume detail modal.
    pub uma_preview_potential: Option<(u32, u8)>,
    /// Whether "Suitable Umamusume" in the preview shows only owned outfits.
    pub preview_owned_umas_only: bool,
    pub selected: Option<GalleryCardKey>,
    pub uma_search: String,
    pub uma_owned_only: bool,
    pub uma_surface_a: bool,
    pub uma_distance_a: bool,
    pub uma_style_b: bool,
    pub uma_sort: UmaSort,
    pub uma_sources: UmaSourceSelection,
    pub selected_uma: Option<u32>,
    master_regions: HashMap<gameaudio::GameRegion, MasterRegionBundle>,
    master_rx: Vec<(
        gameaudio::GameRegion,
        mpsc::Receiver<Result<MasterRegionBundle, String>>,
    )>,
    master_loading: HashSet<gameaudio::GameRegion>,
    master_attempted: HashSet<gameaudio::GameRegion>,
    master_errors: HashMap<gameaudio::GameRegion, String>,
    umamoe_rx: Option<mpsc::Receiver<Option<UmaMoeSnapshot>>>,
    umamoe_attempted: bool,
    deck_style: Option<Style>,
    deck_surface: Option<Surface>,
    deck_distance: Option<Distance>,
    deck_scenario: Option<String>,
    deck_owned_only: bool,
    /// Friend Borrow LB assumption (`0..=4`, default MLB).
    deck_friend_lb: u8,
    /// Unowned card LB assumption (`0..=4`, default MLB) when `deck_owned_only` is false.
    deck_unowned_lb: u8,
    /// Non-destructive per-slot What-If LB overrides keyed by `(DeckRecKey, slot_index, card_id)`.
    deck_lb_overrides: HashMap<(DeckRecKey, usize, u32), u8>,
    /// Background re-evaluation channel triggered by clicking a slot's LB diamonds.
    deck_reeval_rx: Option<(DeckRecKey, usize, mpsc::Receiver<DeckSetVisual>)>,
    /// Draft text in the inline AI deck refinement composer.
    deck_refine_input: String,
    /// Per-session AI refinement chat transcript keyed by `DeckRecKey`.
    deck_refine_history: HashMap<DeckRecKey, Vec<crate::deck_advisor::DeckRefineMessage>>,
    /// Original unrefined deck snapshot keyed by `DeckRecKey` (for `↺ Reset to original`).
    deck_refine_original: HashMap<DeckRecKey, Vec<DeckSetVisual>>,
    /// Undo stack of previous deck states keyed by `DeckRecKey`.
    deck_refine_undo: HashMap<DeckRecKey, Vec<Vec<DeckSetVisual>>>,
    /// Active background refinement worker receiver.
    deck_refine_rx: Option<(
        DeckRecKey,
        mpsc::Receiver<Result<crate::deck_advisor::DeckRefineOutcome, String>>,
    )>,
    /// Cooperative cancel handle for the active refinement worker.
    deck_refine_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Redacted error from the last refinement attempt (shown inline).
    deck_refine_error: Option<String>,
    /// Whether the refine chat transcript uses the expanded height cap.
    deck_refine_expanded: bool,
    /// Index and timestamp of the AI reply whose copy button last confirmed a copy.
    deck_refine_copied: Option<(usize, Instant)>,
    /// Markdown layout cache for AI replies in the refine transcript.
    deck_refine_md_cache: egui_commonmark::CommonMarkCache,
    /// How many distinct 6-card sets the detail modal asks the deep analysis for.
    deck_set_count: usize,
    /// Whether the deep analysis may use the configured AI model (persisted in Settings).
    deck_use_ai: bool,
    deck_cache: HashMap<DeckRecKey, Vec<DeckSetVisual>>,
    deck_rx: Option<(DeckRecKey, mpsc::Receiver<Vec<DeckSetVisual>>)>,
    deck_busy: Option<DeckRecKey>,
    /// Stage and counts of the deep analysis running on its worker thread.
    deck_progress: Option<Arc<crate::deck_advisor::DeckAnalysisProgress>>,
    /// Cancellation flag of the deep analysis running on its worker thread.
    deck_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    inherit_cache: HashMap<u64, InheritanceResult>,
    inherit_rx: Option<(u64, mpsc::Receiver<InheritanceResult>)>,
    inherit_busy: bool,
    /// Cancellation flag of the inheritance analysis running on its worker thread.
    inherit_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The User ID copied last, so its button can confirm the copy for a moment.
    copied_borrow: Option<(String, Instant)>,
    local_catalogs: HashMap<GallerySource, LocalCatalog>,
    local_rx: Option<(GallerySource, mpsc::Receiver<Result<LocalCatalog, String>>)>,
    local_loading: Option<GallerySource>,
    local_error: Option<String>,
    textures: Option<TextureManager>,
}

impl Default for CardGalleryState {
    fn default() -> Self {
        Self {
            mode: GalleryMode::SupportCards,
            search: String::new(),
            source: GallerySource::KnowledgeGlobal,
            rarity: None,
            kind: None,
            sort: GallerySort::NewestFirst,
            include_upcoming: true,
            owned_only: false,
            owned_lb_filter: None,
            preview_lb: None,
            preview_level: None,
            uma_preview_potential: None,
            preview_owned_umas_only: false,
            selected: None,
            uma_search: String::new(),
            uma_owned_only: false,
            uma_surface_a: false,
            uma_distance_a: false,
            uma_style_b: false,
            uma_sort: UmaSort::NewestFirst,
            uma_sources: UmaSourceSelection::load(),
            selected_uma: None,
            master_regions: HashMap::new(),
            master_rx: Vec::new(),
            master_loading: HashSet::new(),
            master_attempted: HashSet::new(),
            master_errors: HashMap::new(),
            umamoe_rx: None,
            umamoe_attempted: false,
            deck_style: None,
            deck_surface: None,
            deck_distance: None,
            deck_scenario: None,
            deck_owned_only: false,
            deck_friend_lb: 4,
            deck_unowned_lb: 4,
            deck_lb_overrides: HashMap::new(),
            deck_reeval_rx: None,
            deck_refine_input: String::new(),
            deck_refine_history: HashMap::new(),
            deck_refine_original: HashMap::new(),
            deck_refine_undo: HashMap::new(),
            deck_refine_rx: None,
            deck_refine_cancel: None,
            deck_refine_error: None,
            deck_refine_expanded: false,
            deck_refine_copied: None,
            deck_refine_md_cache: egui_commonmark::CommonMarkCache::default(),
            deck_set_count: DECK_SET_COUNT_DEFAULT,
            deck_use_ai: crate::settings::get(DECK_USE_AI_SETTING)
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            deck_cache: HashMap::new(),
            deck_rx: None,
            deck_busy: None,
            deck_progress: None,
            deck_cancel: None,
            inherit_cache: HashMap::new(),
            inherit_rx: None,
            inherit_busy: false,
            inherit_cancel: None,
            copied_borrow: None,
            local_catalogs: HashMap::new(),
            local_rx: None,
            local_loading: None,
            local_error: None,
            textures: None,
        }
    }
}

impl CardGalleryState {
    fn cancel_deck_job(&mut self) {
        if let Some(cancel) = self.deck_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.deck_progress = None;
        self.deck_rx = None;
        self.deck_busy = None;
    }

    fn cancel_inherit_job(&mut self) {
        if let Some(cancel) = self.inherit_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.inherit_rx = None;
        self.inherit_busy = false;
    }

    fn cancel_deck_refine_job(&mut self) {
        if let Some(cancel) = self.deck_refine_cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.deck_refine_rx = None;
    }

    fn reset_deck_refine_session(&mut self) {
        self.cancel_deck_refine_job();
        self.deck_refine_input.clear();
        self.deck_refine_history.clear();
        self.deck_refine_original.clear();
        self.deck_refine_undo.clear();
        self.deck_refine_error = None;
        self.deck_refine_copied = None;
    }

    fn remember_inheritance(&mut self, key: u64, result: InheritanceResult) {
        if !self.inherit_cache.contains_key(&key)
            && self.inherit_cache.len() >= INHERIT_CACHE_MAX_ENTRIES
            && let Some(oldest) = self.inherit_cache.keys().next().copied()
        {
            self.inherit_cache.remove(&oldest);
        }
        self.inherit_cache.insert(key, result);
    }
}

fn rarity_rank(rarity: &str) -> u8 {
    match rarity {
        "SSR" => 3,
        "SR" => 2,
        "R" => 1,
        _ => 0,
    }
}

fn rarity_color(ui: &egui::Ui, rarity: &str) -> Color32 {
    let p = pal(ui);
    match rarity {
        "SSR" => p.gold,
        "SR" => p.sky,
        _ => p.weak,
    }
}

fn compare_cards(a: &GalleryCard, b: &GalleryCard, sort: GallerySort) -> Ordering {
    match sort {
        GallerySort::NewestFirst => b.release.cmp(&a.release).then(b.id.cmp(&a.id)),
        GallerySort::OldestFirst => a.release.cmp(&b.release).then(a.id.cmp(&b.id)),
        GallerySort::NameAsc => a
            .uma
            .to_lowercase()
            .cmp(&b.uma.to_lowercase())
            .then(a.id.cmp(&b.id)),
        GallerySort::RarityDesc => rarity_rank(&b.rarity)
            .cmp(&rarity_rank(&a.rarity))
            .then(b.release.cmp(&a.release))
            .then(b.id.cmp(&a.id)),
        GallerySort::IdDesc => b.id.cmp(&a.id),
    }
}

/// A trainee suggestion for a card preview, with explainable reasons.
#[derive(Clone, Debug)]
pub(crate) struct UmaFit {
    pub id: u32,
    pub name: String,
    pub outfit: String,
    pub score: f32,
    pub owned: bool,
    pub meta: bool,
    pub reasons: Vec<String>,
}

pub(crate) fn skill_columns(items: &[GalleryCardSkill]) -> Vec<&[GalleryCardSkill]> {
    items.chunks(SKILL_HINTS_PER_COL).collect()
}

fn meta_tier_weight(tier: &str) -> f32 {
    match tier {
        "Whale" => 3.0,
        "Standard" => 2.0,
        _ => 1.0,
    }
}

fn apt_rank(grade: &str) -> f32 {
    match grade_rank(grade) {
        8 => 3.0,
        7 => 2.5,
        6 => 1.0,
        5 => -0.5,
        0 => 0.0,
        _ => -1.5,
    }
}

fn role_fit(card: &CardInfo, uma: &crate::knowledge::UmaInfo) -> (f32, Vec<String>) {
    let (pref_dists, pref_styles, pref_surface): (&[Distance], &[Style], Option<Surface>) =
        match card.kind.as_str() {
            "Speed" => (
                &[Distance::Sprint, Distance::Mile],
                &[Style::Front, Style::Pace],
                None,
            ),
            "Stamina" => (
                &[Distance::Medium, Distance::Long],
                &[Style::Front, Style::Pace, Style::Late],
                None,
            ),
            "Power" => (
                &[Distance::Sprint, Distance::Mile],
                &[Style::Late, Style::End],
                Some(Surface::Dirt),
            ),
            "Guts" => (
                &[Distance::Medium, Distance::Long],
                &[Style::Late, Style::End],
                None,
            ),
            "Wit" => (
                &[Distance::Medium, Distance::Mile],
                &[Style::Front, Style::Pace],
                None,
            ),
            _ => (&[], &[], None),
        };
    let mut score = 0.0f32;
    let mut tags: Vec<String> = Vec::new();
    if let Some((dist, grade)) = pref_dists
        .iter()
        .map(|d| (*d, uma.aptitude.distance(*d)))
        .max_by(|a, b| apt_rank(a.1).total_cmp(&apt_rank(b.1)))
    {
        let rank = apt_rank(grade);
        if rank >= 1.0 {
            score += rank * 0.5;
            tags.push(format!("{} {}", dist.label(), grade));
        }
    }
    if let Some((style, grade)) = pref_styles
        .iter()
        .map(|s| (*s, uma.aptitude.style(*s)))
        .max_by(|a, b| apt_rank(a.1).total_cmp(&apt_rank(b.1)))
    {
        let rank = apt_rank(grade);
        if rank >= 1.0 {
            score += rank * 0.5;
            tags.push(format!("{} {}", style.short(), grade));
        }
    }
    if let Some(surface) = pref_surface {
        let grade = uma.aptitude.surface(surface);
        let rank = apt_rank(grade);
        if rank >= 1.0 {
            score += rank * 0.4;
            tags.push(format!("{} {}", surface.label(), grade));
        }
    }
    let mut reasons = Vec::new();
    if !tags.is_empty() {
        reasons.push(tf!(
            "{} card fits her {} aptitudes",
            card.kind,
            tags.join(" · ")
        ));
    }
    (score, reasons)
}

/// Score and rank the trainees that fit a support card, excluding its own character.
pub(crate) fn suitable_umas_for_card(
    kb: &Knowledge,
    roster: &Roster,
    card_id: u32,
    owned_only: bool,
    limit: usize,
) -> Vec<UmaFit> {
    let Some(card) = kb.cards.get(&card_id) else {
        return Vec::new();
    };
    let mut meta_by_uma: HashMap<u32, (f32, String)> = HashMap::new();
    if let Some(meta) = &kb.pvp_meta {
        for ev in &meta.events {
            for (style_name, style) in &ev.styles {
                let mut weight = 0.0f32;
                let mut tiers: Vec<&str> = Vec::new();
                for tier in crate::meta::TIERS {
                    let Some(deck) = style.decks.get(tier) else {
                        continue;
                    };
                    let in_deck = deck.cards.iter().any(|c| c.id == Some(card_id))
                        || deck.borrow.as_ref().is_some_and(|b| b.id == Some(card_id));
                    if in_deck {
                        weight += meta_tier_weight(tier);
                        tiers.push(tier);
                    }
                }
                if style.honorable.iter().any(|c| c.id == Some(card_id)) {
                    weight += 0.5;
                    if tiers.is_empty() {
                        tiers.push(t!("honorable mention"));
                    }
                }
                if weight <= 0.0 {
                    continue;
                }
                let tiers_label = tiers.join(", ");
                let why = tf!(
                    "Community meta: {} {} {} · {} ({})",
                    ev.series,
                    ev.number,
                    ev.name,
                    style_name,
                    tiers_label
                );
                for meta_uma in &style.umas {
                    let uma_id = meta_uma.id.or_else(|| {
                        kb.umas
                            .values()
                            .find(|u| u.name.eq_ignore_ascii_case(&meta_uma.name))
                            .map(|u| u.id)
                    });
                    let Some(uma_id) = uma_id else {
                        continue;
                    };
                    let entry = meta_by_uma.entry(uma_id).or_insert((0.0, String::new()));
                    let old_weight = entry.0;
                    entry.0 += weight;
                    if weight >= old_weight {
                        entry.1 = why.clone();
                    }
                }
            }
        }
    }

    let mut skill_ids: Vec<(u32, f32)> = Vec::new();
    for &id in &card.hints {
        if !skill_ids.iter().any(|(sid, _)| *sid == id) {
            skill_ids.push((id, 1.0));
        }
    }
    for &id in &card.event_skills {
        if let Some((_, weight)) = skill_ids.iter_mut().find(|(sid, _)| *sid == id) {
            *weight = 2.0;
        } else {
            skill_ids.push((id, 2.0));
        }
    }
    let stat_idx = match card.kind.as_str() {
        "Speed" => Some(0),
        "Stamina" => Some(1),
        "Power" => Some(2),
        "Guts" => Some(3),
        "Wit" => Some(4),
        _ => None,
    };
    let pal_or_group = matches!(card.kind.as_str(), "Pal" | "Group");

    let mut fits = Vec::new();
    for uma in kb.umas.values() {
        if uma.name == card.uma {
            continue;
        }
        let owned = roster.umas.iter().any(|u| u.id == uma.id);
        if owned_only && !owned {
            continue;
        }
        let mut score = 0.0f32;
        let mut reasons = Vec::new();
        let mut meta = false;
        if let Some((weight, why)) = meta_by_uma.get(&uma.id) {
            score += weight * 2.0;
            meta = true;
            reasons.push(why.clone());
        }

        let mut skill_score = 0.0f32;
        let mut fit_count = 0usize;
        let mut matched_tags: Vec<String> = Vec::new();
        for &(skill_id, base_weight) in &skill_ids {
            let Some(skill) = kb.skills.get(&skill_id) else {
                continue;
            };
            let tags = skill.tags();
            if tags.is_general() {
                continue;
            }
            let mut ranks: Vec<f32> = Vec::new();
            if !tags.styles.is_empty()
                && let Some((style, grade)) = tags
                    .styles
                    .iter()
                    .map(|s| (*s, uma.aptitude.style(*s)))
                    .max_by(|a, b| apt_rank(a.1).total_cmp(&apt_rank(b.1)))
            {
                let rank = apt_rank(grade);
                ranks.push(rank);
                if rank >= 1.0 {
                    matched_tags.push(format!("{} {}", style.short(), grade));
                }
            }
            if !tags.distances.is_empty()
                && let Some((dist, grade)) = tags
                    .distances
                    .iter()
                    .map(|d| (*d, uma.aptitude.distance(*d)))
                    .max_by(|a, b| apt_rank(a.1).total_cmp(&apt_rank(b.1)))
            {
                let rank = apt_rank(grade);
                ranks.push(rank);
                if rank >= 1.0 {
                    matched_tags.push(format!("{} {}", dist.label(), grade));
                }
            }
            if !tags.surfaces.is_empty()
                && let Some((surface, grade)) = tags
                    .surfaces
                    .iter()
                    .map(|s| (*s, uma.aptitude.surface(*s)))
                    .max_by(|a, b| apt_rank(a.1).total_cmp(&apt_rank(b.1)))
            {
                let rank = apt_rank(grade);
                ranks.push(rank);
                if rank >= 1.0 {
                    matched_tags.push(format!("{} {}", surface.label(), grade));
                }
            }
            if ranks.is_empty() {
                continue;
            }
            let avg = ranks.iter().sum::<f32>() / ranks.len() as f32;
            let rarity_weight = if skill.rarity >= 2 { 2.0 } else { 1.0 };
            let innate = uma.unique_skill == Some(skill_id)
                || uma.skills.iter().any(|s| s.id == skill_id)
                || uma.event_skills.contains(&skill_id);
            let contribution = avg * base_weight * rarity_weight * if innate { 0.5 } else { 1.0 };
            skill_score += contribution;
            if avg > 0.0 {
                fit_count += 1;
            }
        }
        if skill_score != 0.0 {
            score += skill_score;
            if fit_count > 0 {
                let mut top: Vec<String> = Vec::new();
                for tag in matched_tags {
                    if !top.contains(&tag) {
                        top.push(tag);
                    }
                    if top.len() >= 3 {
                        break;
                    }
                }
                if top.is_empty() {
                    reasons.push(tf!("Skill hints: {} fit her aptitudes", fit_count));
                } else {
                    reasons.push(tf!("Skill hints: {} fit ({})", fit_count, top.join(", ")));
                }
            }
        }

        if let Some(idx) = stat_idx {
            let growth = uma.growth.get(idx).copied().unwrap_or(0);
            if growth > 0 {
                score += growth as f32 * 0.04;
                reasons.push(tf!("Growth: {} +{}%", card.kind, growth));
            }
        }
        let (role_score, role_reasons) = role_fit(card, uma);
        score += role_score;
        reasons.extend(role_reasons);

        if let Some(sc) = &kb.scenarios {
            if let Some(s) = sc.scenarios.iter().find(|s| s.is_linked(&uma.name)) {
                score += if pal_or_group { 1.5 } else { 0.25 };
                reasons.push(tf!("Scenario-linked character in {}", s.name));
            }
            if let Some(s) = sc.scenarios.iter().find(|s| s.is_linked(&card.uma)) {
                score += if pal_or_group { 1.0 } else { 0.5 };
                reasons.push(tf!("Scenario-linked card in {}", s.name));
            }
        }
        if pal_or_group {
            let strong_dists = Distance::ALL
                .iter()
                .filter(|d| apt_rank(uma.aptitude.distance(**d)) >= 2.5)
                .count();
            let strong_styles = Style::ALL
                .iter()
                .filter(|s| apt_rank(uma.aptitude.style(**s)) >= 2.5)
                .count();
            if strong_dists >= 2 || strong_styles >= 2 {
                score += 1.0;
                reasons.push(t!("Flexible trainee across distances and styles").to_string());
            }
        }

        fits.push(UmaFit {
            id: uma.id,
            name: uma.name.clone(),
            outfit: uma.outfit.clone(),
            score,
            owned,
            meta,
            reasons,
        });
    }
    fits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.owned.cmp(&a.owned))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut limited: Vec<UmaFit> = Vec::new();
    for fit in fits {
        if limited.iter().filter(|x| x.name == fit.name).count() >= MAX_OUTFITS_PER_NAME {
            continue;
        }
        limited.push(fit);
        if limited.len() >= limit {
            break;
        }
    }
    limited
}

fn uma_fit_chip(ui: &mut egui::Ui, fit: &UmaFit, uri: Option<&str>) -> egui::Response {
    let p = pal(ui);
    let name_galley =
        ui.painter()
            .layout_no_wrap(fit.name.clone(), FontId::proportional(size::SM), p.text);
    let outfit = truncate(&fit.outfit, 18);
    let sub_galley = (!outfit.is_empty()).then(|| {
        ui.painter()
            .layout_no_wrap(outfit, FontId::proportional(size::XS), p.weak)
    });
    let label_w = name_galley
        .size()
        .x
        .max(sub_galley.as_ref().map_or(0.0, |g| g.size().x));
    let pad = 8.0;
    let portrait = 26.0;
    let gap = 6.0;
    let extra_w = if fit.owned { 16.0 } else { 0.0 } + if fit.meta { 14.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(
        vec2(pad + portrait + gap + label_w + extra_w + pad, 38.0),
        Sense::click(),
    );
    if ui.is_rect_visible(rect) {
        let bg = if resp.hovered() { p.hover } else { p.raised };
        ui.painter().rect(
            rect,
            CornerRadius::same(10),
            bg,
            Stroke::new(1.0, p.border),
            egui::StrokeKind::Inside,
        );
        let img_rect = Rect::from_min_size(
            pos2(rect.left() + pad, rect.center().y - portrait / 2.0),
            vec2(portrait, portrait),
        );
        match uri {
            Some(uri) => {
                egui::Image::new(uri)
                    .corner_radius(CornerRadius::same(6))
                    .paint_at(ui, img_rect);
            }
            None => {
                ui.painter().rect_filled(
                    img_rect,
                    CornerRadius::same(6),
                    p.accent.gamma_multiply(0.35),
                );
                ui.painter().text(
                    img_rect.center(),
                    Align2::CENTER_CENTER,
                    "🐴",
                    FontId::proportional(14.0),
                    p.text,
                );
            }
        }
        let tx = img_rect.right() + gap;
        ui.painter().galley(
            pos2(tx, rect.center().y - 10.0 - name_galley.size().y / 2.0),
            name_galley,
            p.text,
        );
        if let Some(sub) = sub_galley {
            ui.painter().galley(
                pos2(tx, rect.center().y + 2.0 - sub.size().y / 2.0),
                sub,
                p.weak,
            );
        }
        let mut bx = tx + label_w + 4.0;
        if fit.owned {
            ui.painter().text(
                pos2(bx, rect.center().y),
                Align2::LEFT_CENTER,
                "✔",
                FontId::proportional(size::SM),
                p.good,
            );
            bx += 16.0;
        }
        if fit.meta {
            ui.painter().text(
                pos2(bx, rect.center().y),
                Align2::LEFT_CENTER,
                "★",
                FontId::proportional(size::SM),
                p.gold,
            );
        }
    }
    if fit.owned {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

fn best_surface_grade(a: &Aptitude) -> (Surface, &str) {
    Surface::ALL
        .into_iter()
        .map(|s| (s, a.surface(s)))
        .max_by_key(|(s, g)| (grade_rank(g), 1 - *s as i32))
        .unwrap_or((Surface::Turf, ""))
}

fn best_distance_grade(a: &Aptitude) -> (Distance, &str) {
    Distance::ALL
        .into_iter()
        .map(|d| (d, a.distance(d)))
        .max_by_key(|(d, g)| (grade_rank(g), 3 - *d as i32))
        .unwrap_or((Distance::Medium, ""))
}

fn best_style_grade(a: &Aptitude) -> (Style, &str) {
    Style::ALL
        .into_iter()
        .map(|s| (s, a.style(s)))
        .max_by_key(|(s, g)| (grade_rank(g), 3 - *s as i32))
        .unwrap_or((Style::Pace, ""))
}

fn uma_search_hay(kb: &Knowledge, uma: &UmaInfo) -> String {
    let mut parts: Vec<String> = vec![
        uma.id.to_string(),
        uma.chara_id.to_string(),
        uma.name.clone(),
        uma.outfit.clone(),
        uma.release.clone(),
    ];
    if let Some(skill) = uma.unique_skill {
        parts.push(kb.skill_name(skill));
    }
    for skill in &uma.skills {
        parts.push(kb.skill_name(skill.id));
    }
    for skill in &uma.event_skills {
        parts.push(kb.skill_name(*skill));
    }
    for evolved in &uma.evolved {
        parts.push(kb.skill_name(evolved.evolved));
        for branch in &evolved.conditions {
            parts.extend(branch.iter().cloned());
        }
    }
    for objective in &uma.objectives {
        parts.push(objective.when.clone());
        parts.push(objective.race.clone());
        parts.push(objective.goal.clone());
    }
    for event in &uma.events {
        parts.push(event.name.clone());
        for option in &event.options {
            parts.push(option.label.clone());
            parts.extend(option.outcomes.iter().cloned());
        }
    }
    parts.join(" ").to_lowercase()
}

fn uma_skill_chip(
    ui: &mut egui::Ui,
    kb: &Knowledge,
    sim: Option<&crate::sim::data::SimData>,
    id: u32,
    dim: bool,
    from_event: bool,
    jump_target: &mut Option<u32>,
) {
    let Some(sk) = kb.skills.get(&id) else {
        ui.label(
            RichText::new(format!("Skill {id}"))
                .size(size::SM)
                .color(pal(ui).weak),
        );
        return;
    };
    let color = ui_util::tier_color(ui, sk.tier());
    let color = if dim {
        color.gamma_multiply(0.45)
    } else {
        color
    };
    let label = if from_event {
        format!("★ {}", sk.name)
    } else {
        sk.name.clone()
    };
    let button = egui::Button::new(RichText::new(label).size(size::SM).color(color))
        .fill(color.gamma_multiply(0.10))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(8));
    let resp = ui
        .add(button)
        .on_hover_ui(|ui| crate::skill_text::show_skill_tooltip(ui, sk, from_event, sim, kb));
    if resp.clicked() {
        *jump_target = Some(id);
    }
}

fn parse_hex_color(hex: &str) -> Option<Color32> {
    let clean = hex.trim().trim_start_matches('#');
    let expanded = match clean.len() {
        6 => clean.to_string(),
        8 => clean[2..].to_string(),
        3 => clean.chars().flat_map(|c| [c, c]).collect(),
        _ => return None,
    };
    let parse = |slice: &str| u8::from_str_radix(slice, 16).ok();
    let r = parse(&expanded[0..2])?;
    let g = parse(&expanded[2..4])?;
    let b = parse(&expanded[4..6])?;
    Some(Color32::from_rgb(r, g, b))
}

impl App {
    fn gallery_card_from_info(&self, info: &CardInfo) -> GalleryCard {
        let mut skill_items: Vec<GalleryCardSkill> = Vec::new();
        for &id in &info.hints {
            if !skill_items.iter().any(|s| s.id == id) {
                skill_items.push(GalleryCardSkill {
                    id,
                    from_event: false,
                });
            }
        }
        for &id in &info.event_skills {
            if !skill_items.iter().any(|s| s.id == id) {
                skill_items.push(GalleryCardSkill {
                    id,
                    from_event: true,
                });
            }
        }
        let hints: Vec<String> = skill_items
            .iter()
            .map(|s| self.kb.skill_name(s.id))
            .collect();
        GalleryCard {
            key: GalleryCardKey {
                source: GallerySource::KnowledgeGlobal,
                id: info.id,
            },
            id: info.id,
            uma: info.uma.clone(),
            title: info.title.clone(),
            rarity: info.rarity.clone(),
            kind: info.kind.clone(),
            release: info.release.clone(),
            hints: hints.join(", ").to_lowercase(),
            skill_items,
            owned_lb: self.owned_card(info.id).map(|c| c.lb),
            source: GallerySource::KnowledgeGlobal,
        }
    }

    fn gallery_card_from_master(
        &self,
        m: &MasterSupportCard,
        source: GallerySource,
    ) -> GalleryCard {
        if let Some(info) = self.kb.cards.get(&m.id) {
            let mut card = self.gallery_card_from_info(info);
            card.key = GalleryCardKey { source, id: m.id };
            card.source = source;
            if !m.release.is_empty() {
                card.release = m.release.clone();
            }
            card
        } else {
            let uma = if m.chara_name.is_empty() {
                m.uma.clone()
            } else {
                m.chara_name.clone()
            };
            GalleryCard {
                key: GalleryCardKey { source, id: m.id },
                id: m.id,
                uma,
                title: m.title.clone(),
                rarity: m.rarity_label().to_string(),
                kind: m.kind.clone(),
                release: m.release.clone(),
                hints: String::new(),
                skill_items: Vec::new(),
                owned_lb: self.owned_card(m.id).map(|c| c.lb),
                source,
            }
        }
    }

    /// Every card for the selected gallery source, unfiltered.
    pub(crate) fn gallery_all_cards(&self) -> Vec<GalleryCard> {
        match self.gallery.source {
            GallerySource::KnowledgeGlobal => {
                let mut cards: Vec<GalleryCard> = self
                    .kb
                    .cards
                    .values()
                    .map(|info| self.gallery_card_from_info(info))
                    .collect();
                cards.sort_by(|a, b| compare_cards(a, b, GallerySort::NewestFirst));
                cards
            }
            GallerySource::LocalGlobal | GallerySource::LocalJp => self
                .gallery
                .local_catalogs
                .get(&self.gallery.source)
                .map(|cat| {
                    let source = self.gallery.source;
                    cat.cards
                        .iter()
                        .map(|m| self.gallery_card_from_master(m, source))
                        .collect()
                })
                .unwrap_or_default(),
        }
    }

    /// Indices of the cards matching the current search/filters, in the selected sort order.
    pub(crate) fn gallery_filtered(&self, all: &[GalleryCard]) -> Vec<usize> {
        let q = self.gallery.search.trim().to_lowercase();
        let today = ui_util::today();
        let mut list: Vec<usize> = (0..all.len())
            .filter(|&i| {
                let c = &all[i];
                if let Some(r) = &self.gallery.rarity
                    && c.rarity != *r
                {
                    return false;
                }
                if let Some(k) = &self.gallery.kind
                    && c.kind != *k
                {
                    return false;
                }
                if self.gallery.owned_only {
                    let Some(lb) = c.owned_lb else {
                        return false;
                    };
                    if let Some(want) = self.gallery.owned_lb_filter
                        && lb != want
                    {
                        return false;
                    }
                }
                if self.gallery.source == GallerySource::KnowledgeGlobal
                    && !self.gallery.include_upcoming
                    && !c.release.is_empty()
                    && c.release.as_str() > today.as_str()
                {
                    return false;
                }
                if !q.is_empty() {
                    let hay = format!(
                        "{} {} {} {} {} {} {}",
                        c.id, c.uma, c.title, c.rarity, c.kind, c.release, c.hints
                    );
                    if !matches_query(&hay, &q) {
                        return false;
                    }
                }
                true
            })
            .collect();
        let sort = self.gallery.sort;
        list.sort_by(|&a, &b| compare_cards(&all[a], &all[b], sort));
        list
    }

    fn pump_gallery_local(&mut self, ctx: &egui::Context) {
        if let Some((source, rx)) = self.gallery.local_rx.take() {
            match rx.try_recv() {
                Ok(Ok(cat)) => {
                    self.gallery.local_catalogs.insert(source, cat);
                    self.gallery.local_loading = None;
                    self.gallery.local_error = None;
                }
                Ok(Err(e)) => {
                    self.gallery.local_loading = None;
                    self.gallery.local_error = Some(e);
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.gallery.local_rx = Some((source, rx));
                    ctx.request_repaint_after(std::time::Duration::from_millis(100));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.gallery.local_loading = None;
                    self.gallery.local_error =
                        Some(t!("Local catalog worker stopped.").to_string());
                }
            }
        }
    }

    fn request_local_source(&mut self, source: GallerySource, ctx: &egui::Context) {
        if self.gallery.local_catalogs.contains_key(&source)
            || self.gallery.local_loading == Some(source)
        {
            return;
        }
        let Some(region) = source.region() else {
            return;
        };
        let game_path = self.gameaudio.catalog(region).game_path.clone();
        if game_path.is_empty() {
            self.gallery.local_error =
                Some(t!("No local game folder configured in Settings → Game audio.").to_string());
            return;
        }
        let custom_key =
            (!self.gameaudio.custom_key.is_empty()).then(|| self.gameaudio.custom_key.clone());
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let path_clone = game_path.clone();
        std::thread::spawn(move || {
            let base = PathBuf::from(&path_clone);
            let master_path = base.join("master").join("master.mdb");
            let meta_path = base.join("meta");
            let result = (|| -> Result<LocalCatalog, String> {
                let cards = master::load_support_cards_from_master(&master_path)?;
                let manifest = meta::load_manifest(
                    &meta_path,
                    custom_key.as_deref(),
                    Some("n LIKE 'supportcard/%'"),
                )
                .unwrap_or_default();
                Ok(LocalCatalog {
                    cards,
                    manifest: Arc::new(manifest),
                    game_path: path_clone,
                })
            })();
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.gallery.local_rx = Some((source, rx));
        self.gallery.local_loading = Some(source);
        self.gallery.local_error = None;
    }

    pub(crate) fn card_gallery_tab(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.pump_art(&ctx);
        self.pump_gallery_local(&ctx);
        self.pump_gallery_background(&ctx);
        if let Some(tm) = self.gallery.textures.as_mut() {
            tm.poll(&ctx);
        }
        let focus = self.focus_search.take();
        let available_sources: Vec<GallerySource> = [
            GallerySource::KnowledgeGlobal,
            GallerySource::LocalGlobal,
            GallerySource::LocalJp,
        ]
        .into_iter()
        .filter(|s| match s {
            GallerySource::KnowledgeGlobal => true,
            GallerySource::LocalGlobal => self.gameaudio.global.is_configured(),
            GallerySource::LocalJp => self.gameaudio.jp.is_configured(),
        })
        .collect();

        egui::CentralPanel::default()
            .frame(crate::page_frame())
            .show(ui, |ui| {
                let p = pal(ui);
                let pending_downloads = self.cards.art.in_flight();

                ui_util::page_header(
                    ui,
                    "Encyclopedia",
                    "Browse every support card and Umamusume profile, with Recommended decks (Beta) and Inheritance (Beta).",
                    |_ui| {},
                );

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                    for mode in [GalleryMode::SupportCards, GalleryMode::Umamusume] {
                        let on = self.gallery.mode == mode;
                        let label = t!(mode.label()).to_string();
                        if ui_util::chip(ui, on, &label, None).clicked() && !on {
                            self.gallery.mode = mode;
                        }
                    }
                });
                ui.add_space(8.0);

                if self.gallery.mode == GalleryMode::Umamusume {
                    self.uma_catalog_ui(ui, &ctx, focus);
                    return;
                }

                ui.horizontal(|ui| {
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.gallery.search)
                            .hint_text(t!("🔍 Search card, uma, ID or skill hint (Ctrl+F)"))
                            .desired_width(380.0),
                    );
                    if focus {
                        edit.request_focus();
                    }
                    if !self.gallery.search.is_empty()
                        && ui
                            .button(t!("✖ Clear"))
                            .on_hover_text(t!("Clear search"))
                            .clicked()
                    {
                        self.gallery.search.clear();
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        kit::tile_size_switch(ui);
                    });
                });
                ui.add_space(4.0);

                let mut next_source = None;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    ui.label(RichText::new(t!("Source")).size(size::XS).color(p.weak));
                    for src in &available_sources {
                        let on = self.gallery.source == *src;
                        let label = format!("{} {}", if on { "●" } else { "○" }, t!(src.label()));
                        if ui_util::chip(ui, on, &label, None).clicked() && !on {
                            next_source = Some(*src);
                        }
                    }
                    ui.separator();
                    ui.label(RichText::new(t!("Rarity")).size(size::XS).color(p.weak));
                    for r in [None, Some("SSR"), Some("SR"), Some("R")] {
                        let on = self.gallery.rarity.as_deref() == r;
                        let label = r.map_or_else(|| t!("All").to_string(), str::to_string);
                        if ui_util::chip(ui, on, &label, None).clicked() && !on {
                            self.gallery.rarity = r.map(str::to_string);
                        }
                    }
                    ui.separator();
                    ui.label(RichText::new(t!("Type")).size(size::XS).color(p.weak));
                    if ui_util::chip(ui, self.gallery.kind.is_none(), t!("All"), None).clicked() {
                        self.gallery.kind = None;
                    }
                    for kind in CardType::ALL {
                        let label_kind = kind.label();
                        let on = self.gallery.kind.as_deref() == Some(label_kind);
                        let label = format!("{} {}", type_icon(label_kind), t!(label_kind));
                        if kit::dot_chip(ui, on, &label, None, Some(type_color_str(label_kind)))
                            .clicked()
                        {
                            self.gallery.kind = if on {
                                None
                            } else {
                                Some(label_kind.to_string())
                            };
                        }
                    }
                });
                ui.add_space(4.0);

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                    ui.label(RichText::new(t!("Sort")).size(size::XS).color(p.weak));
                    egui::ComboBox::from_id_salt("gallery_sort")
                        .selected_text(t!(self.gallery.sort.label()))
                        .width(180.0)
                        .show_ui(ui, |ui| {
                            for s in GallerySort::ALL {
                                ui.selectable_value(&mut self.gallery.sort, s, t!(s.label()));
                            }
                        });
                    ui.tick(&mut self.gallery.owned_only, t!("Owned only"))
                        .on_hover_text(t!("Only cards you have on your account"));
                    if self.gallery.owned_only {
                        for opt in [None, Some(0u8), Some(1), Some(2), Some(3), Some(4)] {
                            let label = opt.map_or_else(
                                || t!("All").to_string(),
                                ui_util::lb_label,
                            );
                            if ui_util::chip(ui, self.gallery.owned_lb_filter == opt, &label, None)
                                .clicked()
                            {
                                self.gallery.owned_lb_filter = opt;
                            }
                        }
                    } else {
                        self.gallery.owned_lb_filter = None;
                    }
                    if self.gallery.source == GallerySource::KnowledgeGlobal {
                        ui.tick(&mut self.gallery.include_upcoming, t!("Include upcoming"))
                            .on_hover_text(t!(
                                "Show cards uma.guide lists ahead of their Global release"
                            ));
                    }
                });
                ui.add_space(8.0);

                if let Some(src) = next_source {
                    self.gallery.source = src;
                    self.gallery.selected = None;
                    if src.region().is_some() {
                        self.request_local_source(src, &ctx);
                    }
                }

                if self.gallery.source.region().is_some()
                    && !self
                        .gallery
                        .local_catalogs
                        .contains_key(&self.gallery.source)
                {
                    if self.gallery.local_loading == Some(self.gallery.source) {
                        ui.label(RichText::new(t!("Loading local game catalog…")).color(p.weak));
                    } else {
                        let msg = self.gallery.local_error.clone().unwrap_or_else(|| {
                            t!("No local game folder configured in Settings → Game audio.")
                                .to_string()
                        });
                        ui.label(RichText::new(msg).color(p.bad));
                        if ui.button(t!("Try again")).clicked() {
                            let src = self.gallery.source;
                            self.request_local_source(src, &ctx);
                        }
                    }
                    return;
                }

                let all = self.gallery_all_cards();
                let list = self.gallery_filtered(&all);
                let total = all.len();
                let with_art = if self.gallery.source == GallerySource::KnowledgeGlobal {
                    all.iter().filter(|c| self.card_art.contains(&c.id)).count()
                } else {
                    total
                };

                ui.horizontal_wrapped(|ui| {
                    ui.label(semibold(
                        tf!("Showing {} of {} cards", list.len(), total),
                        size::SM,
                    ));
                    if self.gallery.source == GallerySource::KnowledgeGlobal {
                        ui.label(
                            RichText::new(tf!("Downloaded {} / {}", with_art, total))
                                .size(size::SM)
                                .color(p.weak),
                        );
                        if pending_downloads > 0 {
                            ui.label(
                                RichText::new(tf!("Downloading {}…", pending_downloads))
                                    .size(size::SM)
                                    .color(p.weak),
                            );
                        }
                        if ui
                            .button(t!("🔄 Fetch missing art"))
                            .on_hover_text(t!("Download every missing card picture from uma.guide"))
                            .clicked()
                        {
                            let ids: Vec<u32> = all
                                .iter()
                                .filter(|c| !self.card_art.contains(&c.id))
                                .map(|c| c.id)
                                .collect();
                            if ids.is_empty() {
                                self.toast(
                                    t!("Every card picture is already downloaded."),
                                    ui_util::ToastKind::Info,
                                );
                            } else {
                                self.queue_art(ids);
                                self.toast(
                                    t!("Downloading missing card pictures in the background…"),
                                    ui_util::ToastKind::Info,
                                );
                            }
                        }
                    } else if let Some(cat) = self.gallery.local_catalogs.get(&self.gallery.source)
                    {
                        ui.label(
                            RichText::new(tf!("Local game catalog: {} cards", cat.cards.len()))
                                .size(size::SM)
                                .color(p.weak),
                        );
                    }
                });
                ui.add_space(4.0);

                if list.is_empty() {
                    empty_state(ui, "🖼", "No cards match", "Loosen or clear the filters.");
                    return;
                }

                let scale = kit::tile_size(&ctx).scale();
                let tile_w = GALLERY_CARD_W * scale;
                let tile_h = GALLERY_CARD_H * scale;
                let local_ctx: Option<(String, Arc<Vec<ManifestEntry>>)> = self
                    .gallery
                    .local_catalogs
                    .get(&self.gallery.source)
                    .map(|c| (c.game_path.clone(), Arc::clone(&c.manifest)));
                let mut clicked = None;
                let mut need_art: Vec<u32> = Vec::new();
                let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
                if let Some(y) = self.debug_scroll {
                    scroll = scroll.vertical_scroll_offset(y);
                }
                scroll.show(ui, |ui| {
                    ui_util::tile_grid(
                        ui,
                        list.len(),
                        vec2(tile_w, tile_h + 50.0),
                        12.0,
                        12.0,
                        |ui, k| {
                            let card = &all[list[k]];
                            let resp = self.gallery_tile(ui, card, tile_w, local_ctx.as_ref());
                            if ui.is_rect_visible(resp.rect)
                                && card.source == GallerySource::KnowledgeGlobal
                                && !self.card_art.contains(&card.id)
                                && !self.cards.art.is_queued(card.id)
                            {
                                need_art.push(card.id);
                            }
                            if resp.clicked() {
                                clicked = Some(card.key);
                            }
                        },
                    );
                    ui.add_space(24.0);
                });
                if !need_art.is_empty() {
                    self.queue_art(need_art);
                }
                if let Some(key) = clicked {
                    self.gallery.selected = Some(key);
                }

                if self.gallery.selected.is_some() {
                    self.gallery_preview_modal(&ctx, &all, &list, local_ctx.as_ref());
                }
            });
    }

    fn gallery_tile(
        &mut self,
        ui: &mut egui::Ui,
        card: &GalleryCard,
        w: f32,
        local: Option<&(String, Arc<Vec<ManifestEntry>>)>,
    ) -> egui::Response {
        let h = w * 346.0 / 260.0;
        let tile = vec2(w, h + 50.0);
        let (rect, resp) = ui.allocate_exact_size(tile, Sense::click());
        let img = Rect::from_min_size(rect.min, vec2(w, h));
        if ui.is_rect_visible(rect) {
            let p = pal(ui);
            match card.source {
                GallerySource::KnowledgeGlobal => match self.art_uri("cards", card.id) {
                    Some(uri) => {
                        egui::Image::new(uri)
                            .corner_radius(CornerRadius::same(8))
                            .paint_at(ui, img);
                    }
                    None => placeholder(ui.painter(), img, type_color_str(&card.kind), &card.uma),
                },
                GallerySource::LocalGlobal | GallerySource::LocalJp => {
                    let tex_id = if let Some((game_path, manifest)) = local {
                        let root = self.root.clone();
                        let tm = self
                            .gallery
                            .textures
                            .get_or_insert_with(|| TextureManager::new(128, "gallery_"));
                        tm.get_or_request_support_card(
                            game_path,
                            card.id,
                            manifest.as_slice(),
                            root.as_deref(),
                        )
                        .map(|h| h.id())
                    } else {
                        None
                    };
                    match tex_id {
                        Some(id) => {
                            egui::Image::new((id, vec2(w, h)))
                                .corner_radius(CornerRadius::same(8))
                                .paint_at(ui, img);
                        }
                        None => {
                            placeholder(ui.painter(), img, type_color_str(&card.kind), &card.uma)
                        }
                    }
                }
            }

            let painter = ui.painter();
            if let Some(lb) = card.owned_lb {
                let text = format!("✔ {}", tf!("LB{}", lb));
                let galley = painter.layout_no_wrap(
                    text,
                    FontId::proportional(10.0),
                    Color32::WHITE,
                );
                let lb_r = 3.0;
                let lb_w = 4.0 * (2.0 * lb_r + 2.5);
                let pill_size = vec2(lb_w + 4.0 + galley.size().x + 12.0, galley.size().y.max(10.0) + 5.0);
                let pill =
                    Rect::from_min_size(img.right_bottom() - pill_size - vec2(5.0, 5.0), pill_size);
                painter.rect_filled(pill, CornerRadius::same(9), Color32::from_black_alpha(190));
                ui_util::draw_lb(
                    painter,
                    pos2(pill.left() + 6.0, pill.center().y),
                    lb,
                    lb_r,
                );
                painter.galley(
                    pos2(
                        pill.right() - 6.0 - galley.size().x,
                        pill.center().y - galley.size().y / 2.0,
                    ),
                    galley,
                    Color32::WHITE,
                );
            }
            let top = img.bottom() + 10.0;
            painter.text(
                pos2(rect.left() + 2.0, top),
                Align2::LEFT_CENTER,
                truncate(&card.uma, (w / 7.6) as usize),
                FontId::proportional(12.5),
                p.text,
            );
            let title = if card.title.is_empty() {
                card.kind.clone()
            } else {
                format!("[{}]", card.title)
            };
            painter.text(
                pos2(rect.left() + 2.0, top + 15.0),
                Align2::LEFT_CENTER,
                truncate(&title, (w / 6.4) as usize),
                FontId::proportional(11.0),
                p.weak,
            );
            let sub = if card.release.is_empty() {
                format!("{} {}", type_icon(&card.kind), card.kind)
            } else {
                format!(
                    "{} {} · {}",
                    type_icon(&card.kind),
                    card.kind,
                    card.release.get(..7).unwrap_or(&card.release)
                )
            };
            painter.text(
                pos2(rect.left() + 2.0, top + 30.0),
                Align2::LEFT_CENTER,
                truncate(&sub, (w / 6.0) as usize),
                FontId::proportional(10.5),
                p.weak,
            );
            tile_ring(
                ui,
                img,
                self.gallery.selected == Some(card.key),
                resp.hovered(),
                10,
            );
        }
        let owned = match card.owned_lb {
            Some(lb) => tf!("Owned · LB{}", lb),
            None => t!("Not owned").to_string(),
        };
        resp.on_hover_text(tf!(
            "{} {} [{}]\n{} · released {}\n{}\nClick for the full preview",
            card.rarity,
            card.uma,
            card.title,
            card.kind,
            card.release,
            owned
        ))
    }

    fn gallery_preview_modal(
        &mut self,
        ctx: &egui::Context,
        all: &[GalleryCard],
        list: &[usize],
        local: Option<&(String, Arc<Vec<ManifestEntry>>)>,
    ) {
        let Some(sel) = self.gallery.selected else {
            return;
        };
        if sel.source != self.gallery.source {
            self.gallery.selected = None;
            return;
        }
        let Some(mut idx) = list.iter().position(|&i| all[i].key == sel) else {
            self.gallery.selected = None;
            return;
        };
        let len = list.len();
        let mut nav = 0i32;
        if ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
            nav -= 1;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
            nav += 1;
        }
        if nav != 0 && len > 0 {
            let len_i = len as i32;
            idx = ((idx as i32 + nav).rem_euclid(len_i)) as usize;
            self.gallery.selected = Some(all[list[idx]].key);
        }
        let card = all[list[idx]].clone();

        let preview_uri = match card.source {
            GallerySource::KnowledgeGlobal => self.art_uri("cards", card.id),
            _ => None,
        };
        let preview_tex = if preview_uri.is_none() {
            if let Some((game_path, manifest)) = local {
                let root = self.root.clone();
                let tm = self
                    .gallery
                    .textures
                    .get_or_insert_with(|| TextureManager::new(128, "gallery_"));
                tm.get_or_request_support_card(
                    game_path,
                    card.id,
                    manifest.as_slice(),
                    root.as_deref(),
                )
                .map(|h| h.id())
            } else {
                None
            }
        } else {
            None
        };

        let in_kb = self.kb.cards.contains_key(&card.id);
        let owned = self.owned_card(card.id).cloned();
        let mut owned_umas_only = self.gallery.preview_owned_umas_only;
        let fits_view: Vec<(UmaFit, Option<String>)> = if in_kb {
            suitable_umas_for_card(
                &self.kb,
                &self.roster,
                card.id,
                owned_umas_only,
                SUITABLE_UMA_LIMIT,
            )
            .into_iter()
            .map(|fit| {
                let uri = self.art_uri("umas", fit.id);
                (fit, uri)
            })
            .collect()
        } else {
            Vec::new()
        };
        let missing_fits: Vec<u32> = fits_view
            .iter()
            .filter(|(_, uri)| uri.is_none())
            .map(|(fit, _)| fit.id)
            .collect();
        self.queue_uma_art(missing_fits);
        let kb_ref = &self.kb;
        let sim_arc = self.sim_data.clone();
        let mut close = false;
        let mut copy_name = false;
        let mut add_roster = false;
        let mut add_prefill: Option<(u8, u8)> = None;
        let mut view_cards = false;
        let mut nav_click: i32 = 0;
        let mut jump_target: Option<Jump> = None;

        let modal_size =
            detail_modal_size(ctx.content_rect(), CARD_MODAL_MIN_W, BASE_CARD_MODAL_MAX_W);
        let modal = egui::Modal::new(egui::Id::unique("card_gallery_preview")).show(ctx, |ui| {
            let p = pal(ui);
            ui.set_width(modal_size.x);
            ui.horizontal(|ui| {
                ui.label(semibold(t!("Card preview"), size::XL));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button(t!("✖ Close")).clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(6.0);
            let img_w = (modal_size.x * CARD_PREVIEW_ART_SHARE)
                .clamp(CARD_PREVIEW_ART_MIN_W, CARD_PREVIEW_ART_MAX_W);
            let img_h = img_w * 346.0 / 260.0;
            ui.horizontal_top(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(img_w, img_h), Sense::hover());
                match (&preview_uri, preview_tex) {
                    (Some(uri), _) => {
                        egui::Image::new(uri.as_str())
                            .corner_radius(CornerRadius::same(12))
                            .paint_at(ui, rect);
                    }
                    (None, Some(id)) => {
                        egui::Image::new((id, vec2(img_w, img_h)))
                            .corner_radius(CornerRadius::same(12))
                            .paint_at(ui, rect);
                    }
                    (None, None) => {
                        placeholder(ui.painter(), rect, type_color_str(&card.kind), &card.uma)
                    }
                }
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.set_width((ui.available_width() - 8.0).max(240.0));
                    egui::ScrollArea::vertical()
                        .id_salt(("gallery_preview_detail", card.id, card.source as u8))
                        .max_height(modal_size.y)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.label(semibold(&card.uma, size::LG));
                            if !card.title.is_empty() {
                                ui.label(
                                    RichText::new(format!("[{}]", card.title))
                                        .italics()
                                        .color(p.weak),
                                );
                            }
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                badge(ui, &card.rarity, rarity_color(ui, &card.rarity));
                                badge(
                                    ui,
                                    format!("{} {}", type_icon(&card.kind), card.kind),
                                    type_color_str(&card.kind),
                                );
                                badge(ui, t!(card.source.label()), p.accent_strong);
                                match &owned {
                                    Some(c) => {
                                        badge(ui, tf!("Owned · LB{} · Lv {}", c.lb, c.level), p.good);
                                    }
                                    None => {
                                        badge(ui, t!("Not owned"), p.weak);
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            if !card.release.is_empty() {
                                ui.label(
                                    RichText::new(tf!("Released {}", card.release)).size(size::SM),
                                );
                            }
                            let mut preview_unique_active: Option<(bool, u32)> = None;
                            if let Some(kb_card) = self.kb.cards.get(&card.id)
                                && let Some(rar) =
                                    crate::data::Rarity::parse(&kb_card.rarity)
                                        .or_else(|| crate::data::Rarity::from_id(card.id))
                            {
                                let (default_lb, default_lv) = match &owned {
                                    Some(c) => (c.lb.min(4), c.level.max(1)),
                                    None => (4u8, rar.max_level(4)),
                                };
                                let mut pv_lb = match self.gallery.preview_lb {
                                    Some((id, lb)) if id == card.id => lb.min(4),
                                    _ => default_lb,
                                };
                                let pv_cap = rar.max_level(pv_lb);
                                let mut pv_lv = match self.gallery.preview_level {
                                    Some((id, lv)) if id == card.id => lv.clamp(1, pv_cap),
                                    _ => default_lv.clamp(1, pv_cap),
                                };
                                let prev_lb = pv_lb;
                                ui.add_space(8.0);
                                egui::Frame::new()
                                    .fill(p.surface)
                                    .stroke(Stroke::new(1.0, p.border))
                                    .corner_radius(CornerRadius::same(10))
                                    .inner_margin(egui::Margin::same(10))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                            ui.label(semibold(
                                                t!("Limit Break & Support effects"),
                                                size::SM,
                                            ));
                                            ui_util::lb_selector(
                                                ui,
                                                &mut pv_lb,
                                                Some(rar),
                                                5.2,
                                                ("gallery_preview_lb", card.id),
                                            );
                                        });
                                        ui.add_space(4.0);
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                                            for tier in 0..=4u8 {
                                                let lbl = ui_util::lb_label(tier);
                                                if ui_util::chip(ui, pv_lb == tier, &lbl, None)
                                                    .clicked()
                                                {
                                                    pv_lb = tier;
                                                }
                                            }
                                            if pv_lb != prev_lb {
                                                pv_lv = rar.max_level(pv_lb);
                                            }
                                            let cap = rar.max_level(pv_lb);
                                            pv_lv = pv_lv.clamp(1, cap);
                                            ui.label(
                                                RichText::new(t!("Lv"))
                                                    .size(size::XS)
                                                    .color(p.weak),
                                            );
                                            ui.add(
                                                egui::Slider::new(&mut pv_lv, 1..=cap)
                                                    .show_value(true),
                                            );
                                            if owned.is_some()
                                                && (pv_lb != default_lb || pv_lv != default_lv)
                                                && ui.small_btn(t!("↺ Reset to owned")).clicked()
                                            {
                                                pv_lb = default_lb;
                                                pv_lv = default_lv;
                                            }
                                        });
                                        ui.add_space(6.0);
                                        let sel_lv = u32::from(pv_lv);
                                        let max_lv = u32::from(rar.max_level(4));
                                        let sel_hdr = tf!(
                                            "{} · Lv {}",
                                            ui_util::lb_label(pv_lb),
                                            sel_lv
                                        );
                                        egui::Grid::new(("gallery_preview_fx", card.id))
                                            .num_columns(4)
                                            .striped(true)
                                            .spacing([12.0, 4.0])
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new(t!("Effect"))
                                                        .size(size::XS)
                                                        .color(p.weak),
                                                );
                                                ui.label(
                                                    RichText::new(sel_hdr)
                                                        .size(size::XS)
                                                        .color(p.weak),
                                                );
                                                ui.label(
                                                    RichText::new(tf!("MLB · Lv {}", max_lv))
                                                        .size(size::XS)
                                                        .color(p.weak),
                                                );
                                                ui.label(
                                                    RichText::new("Δ")
                                                        .size(size::XS)
                                                        .color(p.weak),
                                                );
                                                ui.end_row();
                                                for fx in &kb_card.effects {
                                                    let now =
                                                        crate::knowledge::effect_at(
                                                            &fx.points,
                                                            sel_lv,
                                                        );
                                                    let max =
                                                        crate::knowledge::effect_at(
                                                            &fx.points,
                                                            max_lv,
                                                        );
                                                    if now.unwrap_or(0) == 0
                                                        && max.unwrap_or(0) == 0
                                                    {
                                                        continue;
                                                    }
                                                    ui.label(
                                                        RichText::new(&fx.name).size(size::SM),
                                                    );
                                                    match now {
                                                        Some(v) if v != 0 => {
                                                            ui.label(semibold(
                                                                v.to_string(),
                                                                size::SM,
                                                            ));
                                                        }
                                                        _ => {
                                                            let unlock_hint = fx
                                                                .points
                                                                .iter()
                                                                .find(|(_, v)| *v != 0)
                                                                .map(|(lv, _)| {
                                                                    tf!("— (Lv {})", lv)
                                                                })
                                                                .unwrap_or_else(|| {
                                                                    "—".to_string()
                                                                });
                                                            ui.label(
                                                                RichText::new(unlock_hint)
                                                                    .size(size::XS)
                                                                    .color(p.weak),
                                                            );
                                                        }
                                                    }
                                                    let max_txt = max
                                                        .map_or("—".to_string(), |v| v.to_string());
                                                    ui.label(if max != now {
                                                        semibold(max_txt, size::SM)
                                                            .color(ui_util::readable(ui, p.good))
                                                    } else {
                                                        RichText::new(max_txt)
                                                            .size(size::SM)
                                                            .color(p.weak)
                                                    });
                                                    let delta =
                                                        max.unwrap_or(0) - now.unwrap_or(0);
                                                    if delta > 0 {
                                                        ui.label(
                                                            semibold(
                                                                format!("+{delta}"),
                                                                size::XS,
                                                            )
                                                            .color(ui_util::readable(ui, p.good)),
                                                        );
                                                    } else {
                                                        ui.label(
                                                            RichText::new("—")
                                                                .size(size::XS)
                                                                .color(p.weak),
                                                        );
                                                    }
                                                    ui.end_row();
                                                }
                                            });
                                        if let Some(u) = &kb_card.unique {
                                            ui.add_space(6.0);
                                            let active = sel_lv >= u.level;
                                            preview_unique_active = Some((active, u.level));
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label(semibold(
                                                    t!("Unique effect"),
                                                    size::XS,
                                                ));
                                                if active {
                                                    badge(
                                                        ui,
                                                        tf!("Active · from Lv {}", u.level),
                                                        p.accent,
                                                    );
                                                } else {
                                                    badge(
                                                        ui,
                                                        tf!("Locked until Lv {}", u.level),
                                                        p.warn,
                                                    );
                                                }
                                            });
                                            if !u.condition.is_empty() {
                                                ui.label(
                                                    RichText::new(format!("{}:", u.condition))
                                                        .size(size::XS)
                                                        .color(p.weak),
                                                );
                                            }
                                            for e in &u.effects {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "• {} {}",
                                                        e.name, e.value
                                                    ))
                                                    .size(size::XS),
                                                );
                                            }
                                        }
                                    });
                                self.gallery.preview_lb = Some((card.id, pv_lb));
                                self.gallery.preview_level = Some((card.id, pv_lv));
                                add_prefill = Some((pv_lb, pv_lv));
                            }
                            ui.label(
                                RichText::new(tf!("Card ID {}", card.id))
                                    .size(size::SM)
                                    .color(p.weak)
                                    .monospace(),
                            );
                            if !card.skill_items.is_empty() {
                                ui.add_space(6.0);
                                ui.label(RichText::new(t!("Skill hints")).color(p.weak));
                                egui::ScrollArea::horizontal()
                                    .id_salt(("gallery_skill_cols", card.id, card.source as u8))
                                    .auto_shrink([false, true])
                                    .show(ui, |ui| {
                                        ui.horizontal_top(|ui| {
                                            ui.spacing_mut().item_spacing = vec2(10.0, 4.0);
                                            for col in skill_columns(&card.skill_items) {
                                                ui.vertical(|ui| {
                                                    ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                                                    for item in col {
                                                        match kb_ref.skills.get(&item.id) {
                                                            Some(sk) => {
                                                                let color = ui_util::tier_color(
                                                                    ui,
                                                                    sk.tier(),
                                                                );
                                                                let label = if item.from_event {
                                                                    format!("★ {}", sk.name)
                                                                } else {
                                                                    sk.name.clone()
                                                                };
                                                                let button = egui::Button::new(
                                                                    RichText::new(label)
                                                                        .size(size::SM)
                                                                        .color(color),
                                                                )
                                                                .fill(color.gamma_multiply(0.10))
                                                                .stroke(Stroke::new(
                                                                    1.0,
                                                                    color.gamma_multiply(0.45),
                                                                ))
                                                                .corner_radius(CornerRadius::same(8));
                                                                let resp = ui.add(button);
                                                                let resp = resp
                                                                    .on_hover_ui(|ui| {
                                                                        crate::skill_text::show_skill_tooltip(
                                                                            ui,
                                                                            sk,
                                                                            item.from_event,
                                                                            sim_arc.as_deref(),
                                                                            kb_ref,
                                                                        );
                                                                    });
                                                                if resp.clicked() {
                                                                    jump_target =
                                                                        Some(Jump::Skill(item.id));
                                                                }
                                                            }
                                                            None => {
                                                                ui.label(
                                                                    RichText::new(format!(
                                                                        "Skill {}",
                                                                        item.id
                                                                    ))
                                                                    .size(size::SM)
                                                                    .color(p.weak),
                                                                );
                                                            }
                                                        }
                                                    }
                                                });
                                            }
                                        });
                                    });
                            }
                            ui.add_space(8.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(t!("Suitable Umamusume")).color(p.weak));
                                if ui_util::chip(ui, owned_umas_only, t!("Owned only"), None)
                                    .on_hover_text(t!("Only umas you own"))
                                    .clicked()
                                {
                                    owned_umas_only = !owned_umas_only;
                                }
                            });
                            if let Some((active, req_lv)) = preview_unique_active {
                                let note = if active {
                                    tf!("Unique effect active at previewed LB (Lv {}+).", req_lv)
                                } else {
                                    tf!(
                                        "Unique effect is locked at previewed LB (unlocks at Lv {}).",
                                        req_lv
                                    )
                                };
                                ui.label(
                                    RichText::new(note).size(size::XS).color(if active {
                                        ui_util::readable(ui, p.accent)
                                    } else {
                                        ui_util::readable(ui, p.warn)
                                    }),
                                );
                            }
                            ui.label(
                                RichText::new(tf!("Not usable when training {}.", card.uma))
                                    .size(size::XS)
                                    .color(p.weak),
                            );
                            ui.add_space(4.0);
                            if !in_kb {
                                ui.label(
                                    RichText::new(t!(
                                        "No knowledge data for this card yet. Rebuild knowledge/data."
                                    ))
                                    .size(size::SM)
                                    .color(p.weak),
                                );
                            } else if fits_view.is_empty() {
                                ui.label(
                                    RichText::new(t!("No suitable trainees found."))
                                        .size(size::SM)
                                        .color(p.weak),
                                );
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                    for (fit, uri) in &fits_view {
                                        let resp = uma_fit_chip(ui, fit, uri.as_deref());
                                        let resp = resp
                                            .on_hover_ui(|ui| {
                                                let p = pal(ui);
                                                ui.set_max_width(320.0);
                                                ui.label(semibold(
                                                    format!("{} [{}]", fit.name, fit.outfit),
                                                    size::BODY,
                                                ));
                                                ui.label(
                                                    RichText::new(if fit.owned {
                                                        t!("Owned")
                                                    } else {
                                                        t!("Not owned")
                                                    })
                                                    .size(size::XS)
                                                    .color(if fit.owned { p.good } else { p.weak }),
                                                );
                                                if fit.meta {
                                                    ui.label(
                                                        RichText::new(t!(
                                                            "Community meta: opinion, not game data"
                                                        ))
                                                        .size(size::XS)
                                                        .color(p.gold),
                                                    );
                                                }
                                                for reason in &fit.reasons {
                                                    ui.label(
                                                        RichText::new(format!("• {reason}"))
                                                            .size(size::SM),
                                                    );
                                                }
                                                if fit.owned {
                                                    ui.label(
                                                        RichText::new(t!(
                                                            "Click to open this uma in Collection → Umas"
                                                        ))
                                                        .size(size::XS)
                                                        .color(p.weak),
                                                    );
                                                }
                                            });
                                        if resp.clicked() && fit.owned {
                                            jump_target = Some(Jump::Uma(fit.id));
                                        }
                                    }
                                });
                            }
                            ui.add_space(10.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.button(t!("📋 Copy card name")).clicked() {
                                    copy_name = true;
                                }
                                if ui
                                    .add_enabled(
                                        in_kb,
                                        egui::Button::new(t!("➕ Add / Edit in Roster")),
                                    )
                                    .on_hover_text(if in_kb {
                                        t!("Open the Add cards dialog with this card preselected")
                                    } else {
                                        t!("This card isn't in the Global knowledge base yet")
                                    })
                                    .clicked()
                                {
                                    add_roster = true;
                                }
                                if owned.is_some()
                                    && ui.button(t!("🃏 View in Support Cards")).clicked()
                                {
                                    view_cards = true;
                                }
                                web_link(ui, "🌐 uma.guide", &data::card_url(card.id));
                            });
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(len > 1, egui::Button::new("←"))
                                    .on_hover_text(t!("Previous card (←)"))
                                    .clicked()
                                {
                                    nav_click -= 1;
                                }
                                ui.label(
                                    RichText::new(tf!("{} / {}", idx + 1, len))
                                        .size(size::SM)
                                        .color(p.weak),
                                );
                                if ui
                                    .add_enabled(len > 1, egui::Button::new("→"))
                                    .on_hover_text(t!("Next card (→)"))
                                    .clicked()
                                {
                                    nav_click += 1;
                                }
                            });
                        });
                });
            });
        });
        self.gallery.preview_owned_umas_only = owned_umas_only;

        if let Some(target) = jump_target {
            self.gallery.selected = None;
            self.jump.set(Some(target));
            return;
        }
        if nav_click != 0 && len > 0 {
            let len_i = len as i32;
            let next = ((idx as i32 + nav_click).rem_euclid(len_i)) as usize;
            self.gallery.selected = Some(all[list[next]].key);
        }
        if copy_name {
            ctx.copy_text(card.display_name());
            self.toast(t!("Copied card name."), ui_util::ToastKind::Info);
        }
        if add_roster {
            let mut a = std::mem::take(&mut self.cards.add);
            a.open = true;
            self.pick_add_card(&mut a, card.id);
            if owned.is_none()
                && let Some((pv_lb, pv_lv)) = add_prefill
            {
                a.lb = pv_lb;
                a.level = pv_lv;
            }
            self.cards.add = a;
            close = true;
        }
        if view_cards {
            self.tab = Tab::Collection;
            self.collection_tab = CollectionTab::Cards;
            self.cards.selected = Some(card.id);
            close = true;
        }
        if close || modal.should_close() {
            self.gallery.selected = None;
        }
    }

    fn select_uma(&mut self, id: u32) {
        if self.gallery.selected_uma == Some(id) {
            return;
        }
        self.gallery.selected_uma = Some(id);
        self.gallery.uma_preview_potential = None;
        self.gallery.deck_style = None;
        self.gallery.deck_surface = None;
        self.gallery.deck_distance = None;
        self.gallery.deck_scenario = None;
        self.gallery.deck_owned_only = false;
        self.gallery.deck_set_count = DECK_SET_COUNT_DEFAULT;
        self.gallery.deck_reeval_rx = None;
        self.gallery.reset_deck_refine_session();
        self.gallery.cancel_deck_job();
        self.gallery.cancel_inherit_job();
    }

    fn region_configured(&self, region: gameaudio::GameRegion) -> bool {
        match region {
            gameaudio::GameRegion::Global => self.gameaudio.global.is_configured(),
            gameaudio::GameRegion::Jp => self.gameaudio.jp.is_configured(),
        }
    }

    fn ensure_master_region(&mut self, ctx: &egui::Context, region: gameaudio::GameRegion) {
        if !self.gallery.uma_sources.region_enabled(region)
            || self.gallery.master_attempted.contains(&region)
            || self.gallery.master_loading.contains(&region)
        {
            return;
        }
        self.gallery.master_attempted.insert(region);
        if !self.region_configured(region) {
            self.gallery.master_errors.remove(&region);
            return;
        }
        let base = self.gameaudio.catalog(region).game_path.clone();
        if base.is_empty() {
            self.gallery.master_errors.remove(&region);
            return;
        }
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let master_path = PathBuf::from(&base).join("master").join("master.mdb");
            let mut bundle = MasterRegionBundle::default();
            let mut profile_error = None;
            match master::load_uma_profiles_from_master(&master_path) {
                Ok(profiles) => bundle.profiles = profiles,
                Err(error) => profile_error = Some(error),
            }
            if let Ok(relations) = master::load_succession_relations_from_master(&master_path) {
                bundle.relations = relations;
            }
            let result = if bundle.profiles.is_empty()
                && bundle.relations.pairs.is_empty()
                && let Some(error) = profile_error
            {
                Err(error)
            } else {
                Ok(bundle)
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.gallery.master_rx.push((region, rx));
        self.gallery.master_loading.insert(region);
        self.gallery.master_errors.remove(&region);
    }

    fn enabled_master_profile(&self, chara_id: u32) -> Option<(&'static str, MasterUmaProfile)> {
        if chara_id == 0 {
            return None;
        }
        for region in self.gallery.uma_sources.enabled_regions() {
            if let Some(profile) = self
                .gallery
                .master_regions
                .get(&region)
                .and_then(|bundle| bundle.profiles.get(&(chara_id as i32)))
            {
                return Some((region_source_label(region), profile.clone()));
            }
        }
        None
    }

    fn enabled_master_relations(&self) -> (Option<MasterSuccessionRelations>, Vec<&'static str>) {
        let mut combined = MasterSuccessionRelations::default();
        let mut labels = Vec::new();
        for region in self.gallery.uma_sources.enabled_regions() {
            let Some(bundle) = self.gallery.master_regions.get(&region) else {
                continue;
            };
            if bundle.relations.pairs.is_empty() {
                continue;
            }
            // Global takes precedence over JP for identical pairs to avoid double-counting.
            for (&pair, &score) in &bundle.relations.pairs {
                combined.pairs.entry(pair).or_insert(score);
            }
            labels.push(region_source_label(region));
        }
        if combined.pairs.is_empty() {
            (None, Vec::new())
        } else {
            (Some(combined), labels)
        }
    }

    fn uma_sources_ready(&self) -> bool {
        let local_ready = gameaudio::GameRegion::ALL.into_iter().all(|region| {
            !self.gallery.uma_sources.region_enabled(region)
                || (self.gallery.master_attempted.contains(&region)
                    && !self.gallery.master_loading.contains(&region))
        });
        let umamoe_ready = !self.gallery.uma_sources.uma_moe
            || (self.gallery.umamoe_attempted && self.gallery.umamoe_rx.is_none());
        local_ready && umamoe_ready
    }

    fn toggle_uma_source(&mut self, ctx: &egui::Context, kind: UmaSourceKind, available: bool) {
        match self.gallery.uma_sources.toggle(kind, available) {
            Ok(now_on) => {
                self.gallery.uma_sources.save();
                if !now_on {
                    return;
                }
                match kind {
                    UmaSourceKind::GlobalDb => {}
                    UmaSourceKind::LocalGlobal => {
                        let region = gameaudio::GameRegion::Global;
                        if !self.gallery.master_regions.contains_key(&region)
                            && !self.gallery.master_loading.contains(&region)
                        {
                            self.gallery.master_attempted.remove(&region);
                        }
                        self.ensure_master_region(ctx, region);
                    }
                    UmaSourceKind::LocalJp => {
                        let region = gameaudio::GameRegion::Jp;
                        if !self.gallery.master_regions.contains_key(&region)
                            && !self.gallery.master_loading.contains(&region)
                        {
                            self.gallery.master_attempted.remove(&region);
                        }
                        self.ensure_master_region(ctx, region);
                    }
                    UmaSourceKind::UmaMoe => {
                        if self.umamoe.snapshot.is_none() && self.gallery.umamoe_rx.is_none() {
                            self.gallery.umamoe_attempted = false;
                        }
                        self.ensure_umamoe_snapshot(ctx);
                    }
                }
            }
            Err(message) => {
                self.toast(t!(message), ui_util::ToastKind::Info);
            }
        }
    }

    fn uma_matches_enabled_sources(&self, uma: &UmaInfo) -> bool {
        if self.gallery.uma_sources.global_db {
            return true;
        }
        if uma.chara_id != 0
            && self
                .gallery
                .uma_sources
                .enabled_regions()
                .into_iter()
                .any(|region| {
                    self.gallery
                        .master_regions
                        .get(&region)
                        .is_some_and(|bundle| bundle.profiles.contains_key(&(uma.chara_id as i32)))
                })
        {
            return true;
        }
        self.gallery.uma_sources.uma_moe
            && self
                .umamoe
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.character_for(uma.id, uma.chara_id).is_some())
    }

    fn ensure_umamoe_snapshot(&mut self, ctx: &egui::Context) {
        if !self.gallery.uma_sources.uma_moe {
            return;
        }
        if self.umamoe.snapshot.is_some() {
            self.gallery.umamoe_attempted = true;
            return;
        }
        if self.gallery.umamoe_attempted || self.gallery.umamoe_rx.is_some() {
            return;
        }
        self.gallery.umamoe_attempted = true;
        self.gallery.umamoe_rx = Some(crate::umamoe::load_snapshot_async(ctx));
    }

    fn pump_gallery_background(&mut self, ctx: &egui::Context) {
        let mut pending_master = Vec::new();
        for (region, rx) in std::mem::take(&mut self.gallery.master_rx) {
            match rx.try_recv() {
                Ok(Ok(bundle)) => {
                    self.gallery.master_regions.insert(region, bundle);
                    self.gallery.master_loading.remove(&region);
                    self.gallery.master_errors.remove(&region);
                }
                Ok(Err(error)) => {
                    self.gallery.master_loading.remove(&region);
                    self.gallery.master_errors.insert(region, error);
                }
                Err(mpsc::TryRecvError::Empty) => {
                    pending_master.push((region, rx));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.gallery.master_loading.remove(&region);
                }
            }
        }
        if !pending_master.is_empty() {
            self.gallery.master_rx = pending_master;
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        if let Some(rx) = self.gallery.umamoe_rx.take() {
            match rx.try_recv() {
                Ok(snapshot) => {
                    if let Some(snapshot) = snapshot {
                        self.umamoe.snapshot = Some(snapshot);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.gallery.umamoe_rx = Some(rx);
                    ctx.request_repaint_after(std::time::Duration::from_millis(150));
                }
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if let Some((key, set_idx, rx)) = self.gallery.deck_reeval_rx.take() {
            match rx.try_recv() {
                Ok(updated) => {
                    if let Some(sets) = self.gallery.deck_cache.get_mut(&key)
                        && let Some(slot) = sets.get_mut(set_idx)
                    {
                        *slot = updated;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.gallery.deck_reeval_rx = Some((key, set_idx, rx));
                    ctx.request_repaint_after(std::time::Duration::from_millis(80));
                }
                Err(mpsc::TryRecvError::Disconnected) => {}
            }
        }
        if let Some((key, rx)) = self.gallery.deck_refine_rx.take() {
            match rx.try_recv() {
                Ok(Ok(outcome)) => {
                    self.gallery.deck_refine_cancel = None;
                    self.gallery.deck_refine_error = None;
                    if outcome.changed {
                        if let Some(prev) = self.gallery.deck_cache.get(&key).cloned() {
                            self.gallery
                                .deck_refine_original
                                .entry(key.clone())
                                .or_insert_with(|| prev.clone());
                            self.gallery
                                .deck_refine_undo
                                .entry(key.clone())
                                .or_default()
                                .push(prev);
                        }
                        self.gallery.deck_cache.insert(key.clone(), outcome.sets);
                    }
                    self.gallery
                        .deck_refine_history
                        .entry(key)
                        .or_default()
                        .push(crate::deck_advisor::DeckRefineMessage {
                            role: crate::deck_advisor::RefineRole::Assistant,
                            text: outcome.assistant_reply,
                        });
                    if let Some(notice) = outcome.notice {
                        self.toast(notice, ui_util::ToastKind::Warn);
                    } else if outcome.changed {
                        self.toast(
                            tf!(
                                "Refined decks updated and re-simulated ({}).",
                                outcome.engine_label
                            ),
                            ui_util::ToastKind::Success,
                        );
                    }
                }
                Ok(Err(error)) => {
                    self.gallery.deck_refine_cancel = None;
                    self.gallery.deck_refine_error =
                        Some(crate::ai_security::redact_secrets(&error));
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.gallery.deck_refine_rx = Some((key, rx));
                    ctx.request_repaint_after(std::time::Duration::from_millis(120));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.gallery.deck_refine_cancel = None;
                }
            }
        }
        if let Some((key, rx)) = self.gallery.deck_rx.take() {
            match rx.try_recv() {
                Ok(visuals) => {
                    self.gallery.deck_cache.insert(key.clone(), visuals);
                    if self.gallery.deck_busy == Some(key) {
                        self.gallery.deck_busy = None;
                        self.gallery.deck_progress = None;
                        self.gallery.deck_cancel = None;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    let busy = self.gallery.deck_busy == Some(key.clone());
                    self.gallery.deck_rx = Some((key, rx));
                    if busy {
                        ctx.request_repaint_after(std::time::Duration::from_millis(
                            DECK_PROGRESS_REPAINT_MS,
                        ));
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    if self.gallery.deck_busy == Some(key) {
                        self.gallery.deck_busy = None;
                        self.gallery.deck_progress = None;
                        self.gallery.deck_cancel = None;
                    }
                }
            }
        }
        if let Some((key, rx)) = self.gallery.inherit_rx.take() {
            match rx.try_recv() {
                Ok(result) => {
                    self.gallery.remember_inheritance(key, result);
                    self.gallery.inherit_busy = false;
                    self.gallery.inherit_cancel = None;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.gallery.inherit_rx = Some((key, rx));
                    ctx.request_repaint_after(std::time::Duration::from_millis(150));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.gallery.inherit_busy = false;
                    self.gallery.inherit_cancel = None;
                }
            }
        }
    }

    fn effective_deck_scenario(&self) -> String {
        let today = ui_util::today();
        let raw = self
            .gallery
            .deck_scenario
            .clone()
            .unwrap_or_else(|| self.kb.latest_active_scenario(&today));
        self.kb.canonical_scenario_name(&raw)
    }

    fn deck_rec_key(
        &self,
        uma_id: u32,
        style: Style,
        surface: Surface,
        distance: Distance,
    ) -> DeckRecKey {
        DeckRecKey {
            uma_id,
            style,
            surface,
            distance,
            scenario: self.effective_deck_scenario(),
            owned_only: self.gallery.deck_owned_only,
            friend_lb: self.gallery.deck_friend_lb.min(4),
            unowned_lb: self.gallery.deck_unowned_lb.min(4),
            set_count: self.gallery.deck_set_count,
            use_ai: self.gallery.deck_use_ai,
            lang: crate::lang::current(),
            ai_provider_sig: inheritance::detect_ai_provider(self)
                .map(|provider| provider.label()),
            thinking_sig: self.ask.thinking.advisor_sig(),
            search_sig: {
                let s = self.ask.search.advisor_sig();
                (s.0, s.1, s.2, self.ask.has_serpapi_key())
            },
            roster_hash: roster_hash(&self.roster),
        }
    }

    /// Starts the background deep deck analysis for one goal on its own worker thread, cancelling
    /// the job still running (if any). With `force` the cached result for the same key is dropped
    /// and recomputed.
    fn start_deck_recs(
        &mut self,
        ctx: &egui::Context,
        uma_id: u32,
        style: Style,
        surface: Surface,
        distance: Distance,
        force: bool,
    ) {
        let key = self.deck_rec_key(uma_id, style, surface, distance);
        let pending_same = self
            .gallery
            .deck_rx
            .as_ref()
            .is_some_and(|(pending, _)| pending == &key);
        if !force
            && (self.gallery.deck_cache.contains_key(&key)
                || self.gallery.deck_busy.as_ref() == Some(&key)
                || pending_same)
        {
            return;
        }
        if force {
            self.gallery.deck_cache.remove(&key);
        }
        self.gallery.cancel_deck_job();
        let kb = self.kb.clone();
        let roster = self.roster.clone();
        let sim_data = self.sim_data.clone();
        let owned_only = self.gallery.deck_owned_only;
        let lb_opts = DeckLbOptions {
            friend_lb: self.gallery.deck_friend_lb.min(4),
            unowned_lb: self.gallery.deck_unowned_lb.min(4),
        };
        let set_count = self.gallery.deck_set_count;
        let use_ai = self.gallery.deck_use_ai;
        let scenario_name = key.scenario.clone();
        let provider = inheritance::detect_ai_provider(self);
        let privacy = self.privacy_options();
        let thinking = self.ask.thinking;
        let search = self.ask.search;
        let serpapi_key = self.ask.serpapi_key();
        let progress = Arc::new(crate::deck_advisor::DeckAnalysisProgress::default());
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_progress = progress.clone();
        let worker_cancel = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let env = RecommendEnv {
                kb: &kb,
                roster: &roster,
                sim_data: sim_data.as_deref(),
            };
            let ai = crate::deck_advisor::DeckAiOptions {
                provider,
                privacy,
                use_ai,
                thinking,
                search,
                serpapi_key,
            };
            let sets = suggest_decks_hybrid_with_lb(
                &env,
                uma_id,
                Some(style),
                Some(surface),
                Some(distance),
                Some(scenario_name.as_str()),
                set_count,
                owned_only,
                crate::deck_advisor::AnalysisDepth::Deep,
                lb_opts,
                Some(&ai),
                Some(worker_progress),
                Some(worker_cancel),
            );
            let visuals: Vec<DeckSetVisual> = sets.iter().map(DeckSetVisual::from).collect();
            let _ = tx.send(visuals);
            ctx.request_repaint();
        });
        self.gallery.deck_rx = Some((key.clone(), rx));
        self.gallery.deck_busy = Some(key);
        self.gallery.deck_progress = Some(progress);
        self.gallery.deck_cancel = Some(cancel);
    }

    fn start_deck_reeval(&mut self, ctx: &egui::Context, key: DeckRecKey, set_idx: usize) {
        let Some(set) = self
            .gallery
            .deck_cache
            .get(&key)
            .and_then(|sets| sets.get(set_idx))
            .cloned()
        else {
            return;
        };
        let overrides: HashMap<(usize, u32), u8> = self
            .gallery
            .deck_lb_overrides
            .iter()
            .filter_map(|((k, slot, id), lb)| (k == &key).then_some(((*slot, *id), *lb)))
            .collect();
        let lb_opts = DeckLbOptions {
            friend_lb: key.friend_lb,
            unowned_lb: key.unowned_lb,
        };
        let kb = self.kb.clone();
        let roster = self.roster.clone();
        let sim_data = self.sim_data.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let env = RecommendEnv {
                kb: &kb,
                roster: &roster,
                sim_data: sim_data.as_deref(),
            };
            if let Some(updated) =
                crate::deck_advisor::reevaluate_deck_set_with_lb(&env, &set, lb_opts, &overrides)
            {
                let _ = tx.send(updated);
                ctx.request_repaint();
            }
        });
        self.gallery.deck_reeval_rx = Some((key, set_idx, rx));
    }

    fn start_deck_refine(&mut self, ctx: &egui::Context, key: DeckRecKey, prompt: String) {
        let prompt = prompt.trim().to_string();
        if prompt.is_empty() {
            return;
        }
        let Some(current_sets) = self.gallery.deck_cache.get(&key).cloned() else {
            return;
        };
        if current_sets.is_empty() {
            return;
        }
        if !self.gallery.deck_use_ai {
            self.gallery.deck_refine_error =
                Some(t!("Enable '🤖 Use AI' to refine recommended decks with AI.").to_string());
            return;
        }
        let Some(provider) = inheritance::detect_ai_provider(self) else {
            self.gallery.deck_refine_error =
                Some(t!("No AI provider is configured in Settings → AI assistant.").to_string());
            return;
        };
        self.gallery.cancel_deck_refine_job();
        self.gallery.deck_refine_error = None;
        self.gallery.deck_refine_input.clear();
        let history = self
            .gallery
            .deck_refine_history
            .get(&key)
            .cloned()
            .unwrap_or_default();
        self.gallery
            .deck_refine_history
            .entry(key.clone())
            .or_default()
            .push(crate::deck_advisor::DeckRefineMessage {
                role: crate::deck_advisor::RefineRole::User,
                text: prompt.clone(),
            });
        let lb_overrides: HashMap<(usize, u32), u8> = self
            .gallery
            .deck_lb_overrides
            .iter()
            .filter_map(|((k, slot, id), lb)| (k == &key).then_some(((*slot, *id), *lb)))
            .collect();
        let ai = crate::deck_advisor::DeckAiOptions {
            provider: Some(provider),
            privacy: self.privacy_options(),
            use_ai: true,
            thinking: self.ask.thinking,
            search: self.ask.search,
            serpapi_key: self.ask.serpapi_key(),
        };
        let req = crate::deck_advisor::DeckRefineRequest {
            uma_id: key.uma_id,
            style: key.style,
            surface: key.surface,
            distance: key.distance,
            scenario: key.scenario.clone(),
            owned_only_slots: key.owned_only,
            friend_lb: key.friend_lb,
            unowned_lb: key.unowned_lb,
            lb_overrides,
            current_sets,
            history,
            user_prompt: prompt,
            ai,
        };
        let kb = self.kb.clone();
        let roster = self.roster.clone();
        let sim_data = self.sim_data.clone();
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let env = RecommendEnv {
                kb: &kb,
                roster: &roster,
                sim_data: sim_data.as_deref(),
            };
            let result = crate::deck_advisor::refine_decks_with_ai(
                &env,
                &req,
                None,
                Some(worker_cancel),
            );
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.gallery.deck_refine_rx = Some((key, rx));
        self.gallery.deck_refine_cancel = Some(cancel);
    }

    fn draw_gallery_deck_sets(
        &mut self,
        ui: &mut egui::Ui,
        sets: &[DeckSetVisual],
        apply_set: &mut Option<DeckSetVisual>,
        adjust_lb: &mut Option<(usize, usize, u32, u8)>,
    ) {
        let scale = crate::deck_card_ui::ENCYCLOPEDIA_DECK_SCALE;
        let spacing = 8.0;
        let avail = ui.available_width();
        let frame_w = crate::deck_card_ui::scaled_deck_width(avail, scale);
        let cols = (((avail + spacing) / (frame_w + spacing)).floor() as usize).max(1);
        for (row_idx, row) in sets.chunks(cols).enumerate() {
            if row_idx > 0 {
                ui.add_space(spacing);
            }
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                for (col_idx, set) in row.iter().enumerate() {
                    let set_idx = row_idx * cols + col_idx;
                    let set_visual = set.clone();
                    let drawn = ui
                        .allocate_ui_with_layout(
                            vec2(frame_w, 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                crate::deck_card_ui::draw_ingame_deck_set_interactive(
                                    ui,
                                    self,
                                    &set_visual,
                                    true,
                                    true,
                                    scale,
                                )
                            },
                        )
                        .inner;
                    match drawn {
                        Some(crate::deck_card_ui::DeckSetAction::Apply) => {
                            *apply_set = Some(set_visual);
                        }
                        Some(crate::deck_card_ui::DeckSetAction::AdjustSlotLb {
                            slot_index,
                            card_id,
                            new_lb,
                        }) => {
                            *adjust_lb = Some((set_idx, slot_index, card_id, new_lb));
                        }
                        None => {}
                    }
                }
            });
        }
    }

    fn inheritance_key_for(
        &self,
        uma_id: u32,
        style: Style,
        surface: Surface,
        distance: Distance,
        deck_ids: &[u32],
    ) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        uma_id.hash(&mut h);
        (style as u8).hash(&mut h);
        (surface as u8).hash(&mut h);
        (distance as u8).hash(&mut h);
        (crate::lang::current() as u8).hash(&mut h);
        deck_ids.hash(&mut h);
        roster_hash(&self.roster).hash(&mut h);
        inheritance::detect_ai_provider(self)
            .map(|p| p.label())
            .hash(&mut h);
        self.ask.thinking.advisor_sig().hash(&mut h);
        (self.ask.search.advisor_sig(), self.ask.has_serpapi_key()).hash(&mut h);
        self.gallery.uma_sources.hash(&mut h);
        if self.gallery.uma_sources.uma_moe {
            self.umamoe
                .snapshot
                .as_ref()
                .map(|s| (s.characters.len(), s.affinity.len()))
                .hash(&mut h);
            self.umamoe.saved_key.is_some().hash(&mut h);
        }
        for region in self.gallery.uma_sources.enabled_regions() {
            let counts = self
                .gallery
                .master_regions
                .get(&region)
                .map(|b| (b.profiles.len(), b.relations.pairs.len()));
            (region, counts).hash(&mut h);
        }
        h.finish()
    }

    fn start_inheritance(
        &mut self,
        ctx: &egui::Context,
        uma_id: u32,
        style: Style,
        surface: Surface,
        distance: Distance,
        deck_ids: &[u32],
        force: bool,
    ) {
        let key = self.inheritance_key_for(uma_id, style, surface, distance, deck_ids);
        if !force
            && (self.gallery.inherit_cache.contains_key(&key)
                || self
                    .gallery
                    .inherit_rx
                    .as_ref()
                    .is_some_and(|(k, _)| *k == key))
        {
            return;
        }
        let use_umamoe = self.gallery.uma_sources.uma_moe;
        let (relations, master_labels) = self.enabled_master_relations();
        let Some(input) = inheritance::prepare_input(
            self,
            uma_id,
            style,
            surface,
            distance,
            deck_ids,
            use_umamoe,
            relations.as_ref(),
            &master_labels,
        ) else {
            return;
        };
        if force {
            self.gallery.inherit_cache.remove(&key);
        }
        let provider = inheritance::detect_ai_provider(self);
        let privacy = self.privacy_options();
        let umamoe_key = use_umamoe
            .then(|| self.umamoe.unsealed_key())
            .flatten();
        if let Some(old) = self.gallery.inherit_cancel.take() {
            old.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let rx = inheritance::start_analysis(
            ctx,
            input,
            provider,
            privacy,
            umamoe_key,
            self.ask.thinking,
            self.ask.search,
            self.ask.serpapi_key(),
            cancel.clone(),
        );
        self.gallery.inherit_rx = Some((key, rx));
        self.gallery.inherit_busy = true;
        self.gallery.inherit_cancel = Some(cancel);
    }

    fn uma_all(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.kb.umas.keys().copied().collect();
        ids.sort_by(|a, b| {
            let ua = &self.kb.umas[a];
            let ub = &self.kb.umas[b];
            ub.release.cmp(&ua.release).then_with(|| b.cmp(a))
        });
        ids
    }

    fn uma_filtered(&self, all: &[u32]) -> Vec<u32> {
        let q = self.gallery.uma_search.trim().to_lowercase();
        let owned: HashSet<u32> = self.roster.umas.iter().map(|u| u.id).collect();
        let mut list: Vec<u32> = all
            .iter()
            .copied()
            .filter(|id| {
                let Some(uma) = self.kb.umas.get(id) else {
                    return false;
                };
                if !self.uma_matches_enabled_sources(uma) {
                    return false;
                }
                let apt = &uma.aptitude;
                if self.gallery.uma_owned_only && !owned.contains(id) {
                    return false;
                }
                if self.gallery.uma_surface_a
                    && !Surface::ALL
                        .iter()
                        .any(|s| grade_rank(apt.surface(*s)) >= 7)
                {
                    return false;
                }
                if self.gallery.uma_distance_a
                    && !Distance::ALL
                        .iter()
                        .any(|d| grade_rank(apt.distance(*d)) >= 7)
                {
                    return false;
                }
                if self.gallery.uma_style_b
                    && !Style::ALL.iter().any(|s| grade_rank(apt.style(*s)) >= 6)
                {
                    return false;
                }
                if !q.is_empty() {
                    let hay = uma_search_hay(&self.kb, uma);
                    if !matches_query(&hay, &q) {
                        return false;
                    }
                }
                true
            })
            .collect();
        let sort = self.gallery.uma_sort;
        list.sort_by(|a, b| {
            let ua = &self.kb.umas[a];
            let ub = &self.kb.umas[b];
            match sort {
                UmaSort::NewestFirst => ub.release.cmp(&ua.release).then_with(|| b.cmp(a)),
                UmaSort::OldestFirst => ua.release.cmp(&ub.release).then_with(|| a.cmp(b)),
                UmaSort::NameAsc => ua
                    .name
                    .to_lowercase()
                    .cmp(&ub.name.to_lowercase())
                    .then_with(|| ua.outfit.to_lowercase().cmp(&ub.outfit.to_lowercase()))
                    .then_with(|| a.cmp(b)),
                UmaSort::IdAsc => a.cmp(b),
            }
        });
        list
    }

    fn uma_catalog_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, focus: bool) {
        for region in self.gallery.uma_sources.enabled_regions() {
            self.ensure_master_region(ctx, region);
        }
        if self.gallery.uma_sources.uma_moe {
            self.ensure_umamoe_snapshot(ctx);
        }
        let p = pal(ui);
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.gallery.uma_search)
                    .hint_text(t!("🔍 Search uma, outfit, ID, skill or objective (Ctrl+F)"))
                    .desired_width(380.0),
            );
            if focus {
                edit.request_focus();
            }
            if !self.gallery.uma_search.is_empty()
                && ui
                    .button(t!("✖ Clear"))
                    .on_hover_text(t!("Clear search"))
                    .clicked()
            {
                self.gallery.uma_search.clear();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                kit::tile_size_switch(ui);
            });
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            ui.label(RichText::new(t!("Filter")).size(size::XS).color(p.weak));
            ui.tick(&mut self.gallery.uma_owned_only, t!("Owned only"))
                .on_hover_text(t!("Only Umamusume you have on your account"));
            if ui_util::chip(ui, self.gallery.uma_surface_a, t!("Surface ≥ A"), None).clicked() {
                self.gallery.uma_surface_a = !self.gallery.uma_surface_a;
            }
            if ui_util::chip(ui, self.gallery.uma_distance_a, t!("Distance ≥ A"), None).clicked()
            {
                self.gallery.uma_distance_a = !self.gallery.uma_distance_a;
            }
            if ui_util::chip(ui, self.gallery.uma_style_b, t!("Style ≥ B"), None).clicked() {
                self.gallery.uma_style_b = !self.gallery.uma_style_b;
            }
            ui.separator();
            ui.label(RichText::new(t!("Sort")).size(size::XS).color(p.weak));
            egui::ComboBox::from_id_salt("uma_sort")
                .selected_text(t!(self.gallery.uma_sort.label()))
                .width(180.0)
                .show_ui(ui, |ui| {
                    for sort in UmaSort::ALL {
                        ui.selectable_value(&mut self.gallery.uma_sort, sort, t!(sort.label()));
                    }
                });
        });
        ui.add_space(4.0);
        let mut toggle_source: Option<(UmaSourceKind, bool)> = None;
        let local_global_ok = self.region_configured(gameaudio::GameRegion::Global);
        let local_jp_ok = self.region_configured(gameaudio::GameRegion::Jp);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
            ui.label(RichText::new(t!("Source")).size(size::XS).color(p.weak));
            let source_chip = |ui: &mut egui::Ui,
                               on: bool,
                               available: bool,
                               label: &str,
                               hover: &str| {
                let prefix = if on {
                    "●"
                } else if available {
                    "○"
                } else {
                    "⊘"
                };
                let text = format!("{prefix} {label}");
                let resp = if !on && !available {
                    ui.scope(|ui| {
                        ui.multiply_opacity(0.6);
                        ui_util::chip(ui, false, &text, None)
                    })
                    .inner
                } else {
                    ui_util::chip(ui, on, &text, None)
                };
                resp.on_hover_text(hover)
            };
            let global_on = self.gallery.uma_sources.global_db;
            if source_chip(
                ui,
                global_on,
                true,
                t!("Global DB"),
                t!("Global profile data from uma.guide"),
            )
            .clicked()
            {
                toggle_source = Some((UmaSourceKind::GlobalDb, true));
            }
            let local_global_on = self.gallery.uma_sources.local_global;
            let local_global_hover = if local_global_ok || local_global_on {
                t!("Local Global game install (master.mdb profiles when configured)")
            } else {
                t!("Configure the local Global game folder in Settings → Game audio first.")
            };
            if source_chip(
                ui,
                local_global_on,
                local_global_ok,
                t!("Local Global"),
                local_global_hover,
            )
            .clicked()
            {
                toggle_source = Some((UmaSourceKind::LocalGlobal, local_global_ok));
            }
            let local_jp_on = self.gallery.uma_sources.local_jp;
            let local_jp_hover = if local_jp_ok || local_jp_on {
                t!("Local JP game install (master.mdb profiles when configured)")
            } else {
                t!("Configure the local JP game folder in Settings → Game audio first.")
            };
            if source_chip(
                ui,
                local_jp_on,
                local_jp_ok,
                t!("Local JP"),
                local_jp_hover,
            )
            .clicked()
            {
                toggle_source = Some((UmaSourceKind::LocalJp, local_jp_ok));
            }
            let umamoe_on = self.gallery.uma_sources.uma_moe;
            let umamoe_hover = if self.umamoe.snapshot.is_some() {
                t!("Cached uma.moe resources (character, affinity, factors)")
            } else {
                t!("Sync uma.moe data in Settings → Data and updates to use this source.")
            };
            if source_chip(ui, umamoe_on, true, "uma.moe", umamoe_hover).clicked() {
                toggle_source = Some((UmaSourceKind::UmaMoe, true));
            }
        });
        if let Some((kind, available)) = toggle_source {
            self.toggle_uma_source(ctx, kind, available);
        }
        ui.add_space(4.0);

        let all = self.uma_all();
        let list = self.uma_filtered(&all);
        let total = all.len();
        let missing: Vec<u32> = list
            .iter()
            .copied()
            .filter(|id| !self.uma_art.contains(id))
            .collect();
        self.queue_uma_art(missing);
        ui.horizontal_wrapped(|ui| {
            ui.label(semibold(
                tf!("Showing {} of {} Umamusume", list.len(), total),
                size::SM,
            ));
            if self.gallery.uma_sources.uma_moe {
                if let Some(snapshot) = &self.umamoe.snapshot {
                    ui.label(
                        RichText::new(tf!(
                            "uma.moe: {} characters · {} affinity pairs · {} factors (v{})",
                            snapshot.characters.len(),
                            snapshot.affinity.len(),
                            snapshot.factors.len(),
                            snapshot.version
                        ))
                        .size(size::SM)
                        .color(p.weak),
                    );
                } else if self.gallery.umamoe_rx.is_some() {
                    ui.spinner();
                    ui.label(
                        RichText::new(t!("Syncing uma.moe…"))
                            .size(size::SM)
                            .color(p.weak),
                    );
                } else {
                    ui.label(
                        RichText::new(t!(
                            "uma.moe data not cached yet — sync in Settings → Data and updates → uma.moe API"
                        ))
                        .size(size::SM)
                        .color(p.weak),
                    );
                }
            }
            for region in self.gallery.uma_sources.enabled_regions() {
                let label = t!(region_chip_label(region));
                if let Some(bundle) = self.gallery.master_regions.get(&region)
                    && !bundle.profiles.is_empty()
                {
                    let status = match region {
                        gameaudio::GameRegion::Global => tf!(
                            "Local Global master.mdb: {} profiles",
                            bundle.profiles.len()
                        ),
                        gameaudio::GameRegion::Jp => tf!(
                            "Local JP master.mdb: {} profiles",
                            bundle.profiles.len()
                        ),
                    };
                    ui.label(RichText::new(status).size(size::SM).color(p.weak));
                } else if self.gallery.master_loading.contains(&region) {
                    ui.spinner();
                    ui.label(
                        RichText::new(tf!("Reading {} profiles…", label))
                            .size(size::SM)
                            .color(p.weak),
                    );
                } else if let Some(error) = self.gallery.master_errors.get(&region) {
                    ui.label(
                        RichText::new(format!("⚠ {label}: {error}"))
                            .size(size::SM)
                            .color(p.warn),
                    );
                } else if !self.region_configured(region) {
                    ui.label(
                        RichText::new(tf!("{}: not configured", label))
                            .size(size::SM)
                            .color(p.weak),
                    );
                }
            }
        });
        ui.add_space(4.0);

        if list.is_empty() {
            let any_loading = !self.gallery.master_loading.is_empty()
                || (self.gallery.uma_sources.uma_moe && self.gallery.umamoe_rx.is_some());
            let detail = if self.gallery.uma_sources.global_db {
                t!("Loosen or clear the filters.")
            } else if any_loading {
                t!("Waiting for enabled sources to finish loading, or re-enable Global DB.")
            } else {
                t!(
                    "No Umamusume match the enabled sources yet. Sync uma.moe, configure a local game folder, or enable Global DB."
                )
            };
            empty_state(ui, "🐴", t!("No Umamusume match"), detail);
            return;
        }

        let scale = kit::tile_size(ctx).scale();
        let tile_w = UMA_TILE_W * scale;
        let tile_h = (UMA_TILE_H * scale) + 50.0;
        let mut clicked = None;
        let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
        if let Some(y) = self.debug_scroll {
            scroll = scroll.vertical_scroll_offset(y);
        }
        scroll.show(ui, |ui| {
            ui_util::tile_grid(ui, list.len(), vec2(tile_w, tile_h), 12.0, 12.0, |ui, k| {
                let id = list[k];
                let resp = self.encyclopedia_uma_tile(ui, id, tile_w);
                if resp.clicked() {
                    clicked = Some(id);
                }
            });
            ui.add_space(24.0);
        });
        if let Some(id) = clicked {
            self.select_uma(id);
        }
        if self.gallery.selected_uma.is_some() {
            self.uma_detail_modal(ctx, &list);
        }
    }

    fn encyclopedia_uma_tile(&self, ui: &mut egui::Ui, id: u32, w: f32) -> egui::Response {
        const UMA_TILE_W: f32 = 112.0;
        let h = w * UMA_TILE_H / UMA_TILE_W;
        let tile = vec2(w, h + 50.0);
        let (rect, resp) = ui.allocate_exact_size(tile, Sense::click());
        let Some(uma) = self.kb.umas.get(&id) else {
            return resp;
        };
        let img = Rect::from_min_size(rect.min, vec2(w, h));
        if ui.is_rect_visible(rect) {
            let p = pal(ui);
            match self.art_uri("umas", id) {
                Some(uri) => {
                    egui::Image::new(uri)
                        .corner_radius(CornerRadius::same(8))
                        .paint_at(ui, img);
                }
                None => placeholder(ui.painter(), img, p.accent, &uma.name),
            }
            if let Some(owned) = self.owned_uma(id) {
                let pot_galley = ui.painter().layout_no_wrap(
                    format!("P{}", owned.potential),
                    FontId::proportional(9.5),
                    Color32::WHITE,
                );
                let star_r = 3.2;
                let stars_w = 5.0 * (2.0 * star_r + 1.5);
                let pill_size = vec2(
                    stars_w + 5.0 + pot_galley.size().x + 10.0,
                    pot_galley.size().y.max(9.0) + 5.0,
                );
                let pill =
                    Rect::from_min_size(img.right_bottom() - pill_size - vec2(4.0, 4.0), pill_size);
                ui.painter().rect_filled(
                    pill,
                    CornerRadius::same(8),
                    Color32::from_black_alpha(190),
                );
                ui_util::draw_stars(
                    ui.painter(),
                    pos2(pill.left() + 5.0 + stars_w * 0.5, pill.center().y),
                    owned.stars,
                    star_r,
                );
                ui.painter().galley(
                    pos2(
                        pill.right() - 5.0 - pot_galley.size().x,
                        pill.center().y - pot_galley.size().y / 2.0,
                    ),
                    pot_galley,
                    Color32::WHITE,
                );
            }
            let painter = ui.painter();
            let top = img.bottom() + 10.0;
            painter.text(
                pos2(rect.left() + 2.0, top),
                Align2::LEFT_CENTER,
                truncate(&uma.name, (w / 7.4) as usize),
                FontId::proportional(12.5),
                p.text,
            );
            painter.text(
                pos2(rect.left() + 2.0, top + 15.0),
                Align2::LEFT_CENTER,
                truncate(&format!("[{}]", uma.outfit), (w / 6.6) as usize),
                FontId::proportional(11.0),
                p.weak,
            );
            let (sf, sg) = best_surface_grade(&uma.aptitude);
            let (di, dg) = best_distance_grade(&uma.aptitude);
            let (st, stg) = best_style_grade(&uma.aptitude);
            let apt = format!(
                "{} {} · {} {} · {} {}",
                sf.label(),
                sg,
                di.label(),
                dg,
                st.short(),
                stg
            );
            painter.text(
                pos2(rect.left() + 2.0, top + 31.0),
                Align2::LEFT_CENTER,
                truncate(&apt, (w / 5.6) as usize),
                FontId::proportional(10.0),
                p.weak,
            );
            tile_ring(
                ui,
                img,
                self.gallery.selected_uma == Some(id),
                resp.hovered(),
                10,
            );
        }
        let owned_line = match self.owned_uma(id) {
            Some(owned) => tf!("Owned · ★{} · P{}", owned.stars, owned.potential),
            None => t!("Not owned").to_string(),
        };
        resp.on_hover_text(tf!(
            "{} [{}]\nID {}\nReleased {}\n{}\nClick for the full profile",
            uma.name,
            uma.outfit,
            uma.id,
            uma.release,
            owned_line
        ))
    }

    fn uma_detail_modal(&mut self, ctx: &egui::Context, list: &[u32]) {
        let Some(sel) = self.gallery.selected_uma else {
            return;
        };
        let Some(mut idx) = list.iter().position(|id| *id == sel) else {
            self.gallery.selected_uma = None;
            return;
        };
        let len = list.len();
        let mut nav = 0i32;
        if ctx.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
            nav -= 1;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
            nav += 1;
        }
        if nav != 0 && len > 0 {
            idx = ((idx as i32 + nav).rem_euclid(len as i32)) as usize;
            let id = list[idx];
            self.select_uma(id);
        }
        let uma_id = list[idx];
        let Some(uma) = self.kb.umas.get(&uma_id).cloned() else {
            self.gallery.selected_uma = None;
            return;
        };
        let master_hit = self.enabled_master_profile(uma.chara_id);
        let char_data: Option<UmaMoeCharacter> = self
            .gallery
            .uma_sources
            .uma_moe
            .then(|| {
                self.umamoe
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.character_for(uma_id, uma.chara_id))
                    .cloned()
            })
            .flatten();
        let profile = merge_uma_profile_with_sources(
            &uma,
            self.gallery.uma_sources.global_db,
            master_hit
                .as_ref()
                .map(|(label, profile)| (*label, profile)),
            char_data.as_ref(),
        );
        self.queue_uma_art([uma_id]);

        let styles_b = styles_at_least_b(&uma);
        let (inf_surface, inf_distance, inf_style) = infer_best_goal_for_uma(&self.kb, &uma);
        let eff_style = self
            .gallery
            .deck_style
            .filter(|s| grade_rank(uma.aptitude.style(*s)) >= 6)
            .unwrap_or_else(|| {
                if styles_b.iter().any(|(s, _)| *s == inf_style) {
                    inf_style
                } else {
                    styles_b.first().map(|(s, _)| *s).unwrap_or(inf_style)
                }
            });
        let eff_surface = self.gallery.deck_surface.unwrap_or(inf_surface);
        let eff_distance = self.gallery.deck_distance.unwrap_or(inf_distance);
        let today = ui_util::today();
        let scenario_options = self.kb.available_scenarios(&today);
        let latest_scenario = self.kb.latest_active_scenario(&today);
        let rec_key = self.deck_rec_key(uma_id, eff_style, eff_surface, eff_distance);
        let deck_recs: Option<Vec<DeckSetVisual>> = self.gallery.deck_cache.get(&rec_key).cloned();
        let deck_busy = self.gallery.deck_busy.as_ref() == Some(&rec_key);
        let deck_progress_label = if deck_busy {
            self.gallery
                .deck_progress
                .as_ref()
                .map(|progress| progress.label())
        } else {
            None
        };
        let active_deck: Option<Vec<u32>> = deck_recs.as_ref().and_then(|sets| {
            sets.first().map(|set| {
                let mut ids: Vec<u32> = set.cards.iter().map(|card| card.id).collect();
                if let Some(friend) = &set.friend {
                    ids.push(friend.id);
                }
                ids
            })
        });
        let active_deck_ids: &[u32] = active_deck.as_deref().unwrap_or(&[]);
        let sources_ready = self.uma_sources_ready();
        let inherit_key =
            self.inheritance_key_for(uma_id, eff_style, eff_surface, eff_distance, active_deck_ids);
        let inherit_view: Option<InheritanceResult> =
            self.gallery.inherit_cache.get(&inherit_key).cloned();
        let inherit_busy = self.gallery.inherit_busy;
        let provider_configured = inheritance::detect_ai_provider(self).is_some();
        let has_umamoe_key = self.umamoe.saved_key.is_some();
        let copied_borrow = self.gallery.copied_borrow.clone();

        let mut close = false;
        let mut inherit_art_missing: Vec<u32> = Vec::new();
        let mut nav_click = 0i32;
        let mut next_style: Option<Style> = None;
        let mut next_surface: Option<Surface> = None;
        let mut next_distance: Option<Distance> = None;
        let mut next_scenario: Option<Option<String>> = None;
        let mut next_owned: Option<bool> = None;
        let mut next_set_count: Option<usize> = None;
        let mut next_use_ai: Option<bool> = None;
        let mut fetch_decks: Option<bool> = None;
        let mut cancel_deck = false;
        let mut fetch_inherit: Option<bool> = None;
        let mut cancel_inherit = false;
        let mut open_settings: Option<SettingsPage> = None;
        let mut apply_set: Option<DeckSetVisual> = None;
        let mut adjust_slot_lb: Option<(usize, usize, u32, u8)> = None;
        let mut reset_lb_overrides = false;
        let mut next_friend_lb: Option<u8> = None;
        let mut next_unowned_lb: Option<u8> = None;
        let mut refine_send: Option<String> = None;
        let mut refine_cancel = false;
        let mut refine_undo = false;
        let mut refine_reset = false;
        let refine_busy = self
            .gallery
            .deck_refine_rx
            .as_ref()
            .is_some_and(|(k, _)| k == &rec_key);
        let refine_provider_label = inheritance::detect_ai_provider(self)
            .map(|prov| prov.label())
            .map(|(name, model)| format!("{name} · {model}"));
        let refine_can_undo = self
            .gallery
            .deck_refine_undo
            .get(&rec_key)
            .is_some_and(|stack| !stack.is_empty());
        let refine_can_reset = self.gallery.deck_refine_original.contains_key(&rec_key);
        let mut jump_target: Option<u32> = None;
        let mut copy_borrow: Option<String> = None;

        let geo = uma_detail_modal_geometry(ctx.content_rect());
        let wide = geo.width >= UMA_MODAL_WIDE_W;
        let portrait = uma_portrait_size(geo.width);
        let portrait_uri = self.art_uri("umas", uma_id);
        let deck_summary = deck_recs
            .as_ref()
            .and_then(|sets| sets.first())
            .map(|set| deck_quick_summary(&self.kb, set));
        let modal_id = egui::Id::unique(("uma_detail", uma_id));
        let modal = egui::Modal::new(modal_id)
            .area(
                egui::Modal::default_area(modal_id)
                    .default_size(vec2(geo.width, geo.height))
                    .constrain_to(ctx.content_rect()),
            )
            .show(ctx, |ui| {
                let p = pal(ui);
                ui.set_width(geo.width);
                ui.set_max_width(geo.width);
                ui.horizontal_top(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                        if ui.button(t!("✖ Close")).clicked() {
                            close = true;
                        }
                        ui.add_space(6.0);
                        let title_w = ui.available_width().max(0.0);
                        ui.allocate_ui_with_layout(
                            vec2(title_w, 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_max_width(title_w);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                    ui.add(
                                        egui::Label::new(semibold(
                                            tf!("{} [{}]", uma.name, uma.outfit),
                                            size::XL,
                                        ))
                                        .wrap(),
                                    );
                                    badge(ui, uma.release.clone(), p.accent_strong);
                                    match self.owned_uma(uma_id) {
                                        Some(owned) => {
                                            ui_util::stars_widget(ui, owned.stars, 5.5);
                                            badge(
                                                ui,
                                                tf!("Owned · P{}", owned.potential),
                                                p.good,
                                            );
                                        }
                                        None => {
                                            badge(ui, t!("Not owned"), p.weak);
                                        }
                                    }
                                    for source in &profile.sources {
                                        badge(ui, source.clone(), p.weak);
                                    }
                                });
                            },
                        );
                    });
                });
                ui.add_space(4.0);
                let scroll_inner_w = (geo.width - MODAL_SCROLLBAR_RESERVE_X).max(1.0);
                egui::ScrollArea::vertical()
                    .id_salt(("uma_detail_scroll", uma_id))
                    .max_width(geo.width)
                    .min_scrolled_height(geo.scroll_h)
                    .max_height(geo.scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_max_width(scroll_inner_w);
                        uma_two_columns(
                            ui,
                            wide,
                            0.44,
                            10.0,
                            |ui| {
                                modal_profile_card(
                                    ui,
                                    &uma,
                                    &profile,
                                    portrait,
                                    portrait_uri.as_deref(),
                                );
                            },
                            |ui| modal_story_card(ui, &uma, &profile),
                        );
                        ui.add_space(10.0);
                        track_aptitudes_stats_section(ui, &uma);
                        ui.add_space(10.0);
                        {
                            let owned_potential = self.owned_uma(uma_id).map(|o| o.potential);
                            let kb = &self.kb;
                            let sim = self.sim_data.as_deref();
                            let preview_potential = &mut self.gallery.uma_preview_potential;
                            uma_two_columns(
                                ui,
                                wide,
                                0.56,
                                10.0,
                                |ui| {
                                    modal_skills_card(
                                        ui,
                                        kb,
                                        sim,
                                        &uma,
                                        owned_potential,
                                        preview_potential,
                                        &mut jump_target,
                                    )
                                },
                                |ui| modal_career_card(ui, &uma),
                            );
                        }
                        ui.add_space(10.0);
                        modal_card(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                                ui.label(semibold(
                                    t!("Recommended decks (Aptitude ≥ B)"),
                                    size::MD,
                                ));
                                badge(ui, t!("Beta"), p.accent).on_hover_text(t!(
                                    "Recommended decks and AI deck refinement are currently in Beta. Simulation scoring, scenario heuristics, and AI suggestions are still being tuned."
                                ));
                            });
                            ui.label(
                                RichText::new(t!(
                                    "Beta: deck rankings and AI suggestions are experimental — double-check card LB, skills, and scenario targets before training."
                                ))
                                .size(size::XS)
                                .color(p.weak),
                            );
                            if styles_b.is_empty() {
                                ui.label(
                                    RichText::new(t!("No running style with aptitude B or higher."))
                                        .size(size::SM)
                                        .color(p.weak),
                                );
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                    for (style, grade) in &styles_b {
                                        let on = *style == eff_style;
                                        let label = format!("{} ({grade})", style.short());
                                        if ui_util::chip(ui, on, &label, None).clicked() && !on {
                                            next_style = Some(*style);
                                        }
                                    }
                                });
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(t!("Surface")).size(size::XS).color(p.weak),
                                    );
                                    egui::ComboBox::from_id_salt(("uma_deck_surface", uma_id))
                                        .selected_text(eff_surface.label())
                                        .width(96.0)
                                        .show_ui(ui, |ui| {
                                            for surface in Surface::ALL {
                                                if ui
                                                    .selectable_label(
                                                        eff_surface == surface,
                                                        surface.label(),
                                                    )
                                                    .clicked()
                                                    && eff_surface != surface
                                                {
                                                    next_surface = Some(surface);
                                                }
                                            }
                                        });
                                    ui.label(
                                        RichText::new(t!("Distance")).size(size::XS).color(p.weak),
                                    );
                                    egui::ComboBox::from_id_salt(("uma_deck_distance", uma_id))
                                        .selected_text(eff_distance.label())
                                        .width(96.0)
                                        .show_ui(ui, |ui| {
                                            for distance in Distance::ALL {
                                                if ui
                                                    .selectable_label(
                                                        eff_distance == distance,
                                                        distance.label(),
                                                    )
                                                    .clicked()
                                                    && eff_distance != distance
                                                {
                                                    next_distance = Some(distance);
                                                }
                                            }
                                        });
                                    ui.label(
                                        RichText::new(t!("Scenario")).size(size::XS).color(p.weak),
                                    );
                                    let scenario_text = match &self.gallery.deck_scenario {
                                        Some(sc) => self.kb.canonical_scenario_name(sc),
                                        None => tf!("✨ Auto (Latest: {})", latest_scenario),
                                    };
                                    egui::ComboBox::from_id_salt(("uma_deck_scenario", uma_id))
                                        .selected_text(scenario_text)
                                        .width(210.0)
                                        .show_ui(ui, |ui| {
                                            let auto_on = self.gallery.deck_scenario.is_none();
                                            if ui
                                                .selectable_label(
                                                    auto_on,
                                                    tf!("✨ Auto (Latest: {})", latest_scenario),
                                                )
                                                .on_hover_text(t!(
                                                    "Picked automatically: the latest active training scenario from game data."
                                                ))
                                                .clicked()
                                                && !auto_on
                                            {
                                                next_scenario = Some(None);
                                            }
                                            for name in &scenario_options {
                                                let on = self
                                                    .gallery
                                                    .deck_scenario
                                                    .as_deref()
                                                    .is_some_and(|sc| {
                                                        self.kb
                                                            .canonical_scenario_name(sc)
                                                            .eq_ignore_ascii_case(name)
                                                    });
                                                if ui
                                                    .selectable_label(on, name)
                                                    .on_hover_text(scenario_hover_text(
                                                        &self.kb,
                                                        name,
                                                    ))
                                                    .clicked()
                                                    && !on
                                                {
                                                    next_scenario = Some(Some(name.clone()));
                                                }
                                            }
                                        });
                                    let mut owned_flag = self.gallery.deck_owned_only;
                                    if ui
                                        .tick(&mut owned_flag, t!("Owned cards first"))
                                        .on_hover_text(t!(
                                            "Use only cards in your roster for the five own slots"
                                        ))
                                        .changed()
                                    {
                                        next_owned = Some(owned_flag);
                                    }
                                });
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                    ui.label(
                                        RichText::new(t!("Friend LB")).size(size::XS).color(p.weak),
                                    );
                                    let mut flb = self.gallery.deck_friend_lb;
                                    if ui_util::lb_selector(
                                        ui,
                                        &mut flb,
                                        Some(crate::data::Rarity::SSR),
                                        4.6,
                                        ("uma_deck_friend_lb", uma_id),
                                    ) {
                                        next_friend_lb = Some(flb);
                                    }
                                    if !self.gallery.deck_owned_only {
                                        ui.label(
                                            RichText::new(t!("Unowned LB"))
                                                .size(size::XS)
                                                .color(p.weak),
                                        );
                                        let mut ulb = self.gallery.deck_unowned_lb;
                                        if ui_util::lb_selector(
                                            ui,
                                            &mut ulb,
                                            Some(crate::data::Rarity::SSR),
                                            4.6,
                                            ("uma_deck_unowned_lb", uma_id),
                                        ) {
                                            next_unowned_lb = Some(ulb);
                                        }
                                    }
                                    let has_overrides = self
                                        .gallery
                                        .deck_lb_overrides
                                        .keys()
                                        .any(|(k, _, _)| k == &rec_key);
                                    if has_overrides
                                        && ui
                                            .small_btn(t!("↺ Reset LB"))
                                            .on_hover_text(t!(
                                                "Restore all slots to their original LB and re-evaluate"
                                            ))
                                            .clicked()
                                    {
                                        reset_lb_overrides = true;
                                    }
                                });
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                    ui.label(
                                        RichText::new(t!("Sets")).size(size::XS).color(p.weak),
                                    );
                                    let current_count = self.gallery.deck_set_count;
                                    for count in DECK_SET_COUNT_CHOICES {
                                        let on = current_count == count;
                                        let label = count.to_string();
                                        if ui_util::chip(ui, on, &label, None)
                                            .on_hover_text(t!(
                                                "How many distinct 6-card sets to analyze (1 or 3)"
                                            ))
                                            .clicked()
                                            && !on
                                        {
                                            next_set_count = Some(count);
                                        }
                                    }
                                    let mut ai_flag = self.gallery.deck_use_ai;
                                    if ui
                                        .tick(&mut ai_flag, t!("🤖 Use AI"))
                                        .on_hover_text(t!(
                                            "Let the configured AI model review the finished analysis. Without a provider, or when the AI call fails, the deep local analysis is used instead."
                                        ))
                                        .changed()
                                    {
                                        next_use_ai = Some(ai_flag);
                                    }
                                    if !provider_configured
                                        && self.gallery.deck_use_ai
                                        && (deck_recs.is_some() || deck_busy)
                                        && ui.small_btn(t!("⚙ AI settings")).clicked()
                                    {
                                        open_settings = Some(SettingsPage::Ai);
                                    }
                                    if deck_recs.is_some()
                                        && !deck_busy
                                        && ui
                                            .button(t!("↻ Re-analyze"))
                                            .on_hover_text(t!(
                                                "Restart the deep analysis for this Umamusume and ignore the cached result."
                                            ))
                                            .clicked()
                                    {
                                        fetch_decks = Some(true);
                                    }
                                });
                                if deck_busy {
                                    let label = deck_progress_label
                                        .as_deref()
                                        .unwrap_or_else(|| t!("Computing recommended deck…"));
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(RichText::new(label).size(size::SM).color(p.weak));
                                        if ui.small_btn(t!("✖ Cancel")).clicked() {
                                            cancel_deck = true;
                                        }
                                    });
                                }
                                ui.add_space(4.0);
                                if let Some(sets) = &deck_recs {
                                    if sets.is_empty() {
                                        ui.label(
                                            RichText::new(t!(
                                                "No recommended deck matches these filters."
                                            ))
                                            .size(size::SM)
                                            .color(p.weak),
                                        );
                                    } else if wide {
                                        let gap = DECK_COLUMN_GAP;
                                        let scale = crate::deck_card_ui::ENCYCLOPEDIA_DECK_SCALE;
                                        let avail = ui.available_width();
                                        let frame_w =
                                            crate::deck_card_ui::scaled_deck_width(avail, scale);
                                        let usable = (avail - gap).max(0.0);
                                        let (left_target, left_share) = if sets.len() > 1 {
                                            (frame_w * 2.0 + gap, DECK_GRID_MULTI_SHARE)
                                        } else {
                                            (frame_w, DECK_GRID_SINGLE_SHARE)
                                        };
                                        let left_w = left_target.min(usable * left_share).max(1.0);
                                        let right_w = (usable - left_w).max(1.0);
                                        let default_spacing_x = ui.spacing().item_spacing.x;
                                        ui.horizontal_top(|ui| {
                                            ui.spacing_mut().item_spacing.x = 0.0;
                                            ui.allocate_ui_with_layout(
                                                vec2(left_w, 0.0),
                                                egui::Layout::top_down(egui::Align::Min),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x =
                                                        default_spacing_x;
                                                    self.draw_gallery_deck_sets(
                                                        ui,
                                                        sets,
                                                        &mut apply_set,
                                                        &mut adjust_slot_lb,
                                                    );
                                                },
                                            );
                                            ui.add_space(gap);
                                            ui.allocate_ui_with_layout(
                                                vec2(right_w, 0.0),
                                                egui::Layout::top_down(egui::Align::Min),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.x =
                                                        default_spacing_x;
                                                    if let Some(summary) = &deck_summary {
                                                        modal_deck_summary_panel(ui, summary);
                                                    }
                                                    if let Some(set) = sets.first() {
                                                        ui.add_space(8.0);
                                                        if modal_deck_analysis_panel(
                                                            ui, &self.kb, set,
                                                        ) {
                                                            open_settings = Some(SettingsPage::Ai);
                                                        }
                                                    }
                                                },
                                            );
                                        });
                                    } else {
                                        self.draw_gallery_deck_sets(
                                            ui,
                                            sets,
                                            &mut apply_set,
                                            &mut adjust_slot_lb,
                                        );
                                        if let Some(summary) = &deck_summary {
                                            ui.add_space(8.0);
                                            modal_deck_summary_panel(ui, summary);
                                        }
                                        if let Some(set) = sets.first() {
                                            ui.add_space(8.0);
                                            if modal_deck_analysis_panel(ui, &self.kb, set) {
                                                open_settings = Some(SettingsPage::Ai);
                                            }
                                        }
                                    }
                                    if !sets.is_empty() {
                                        ui.add_space(10.0);
                                        let history = self
                                            .gallery
                                            .deck_refine_history
                                            .get(&rec_key)
                                            .map(Vec::as_slice)
                                            .unwrap_or(&[]);
                                        draw_deck_refine_panel(
                                            ui,
                                            uma_id,
                                            &mut self.gallery.deck_refine_input,
                                            history,
                                            refine_busy,
                                            self.gallery.deck_use_ai,
                                            refine_provider_label.as_deref(),
                                            self.gallery.deck_refine_error.as_deref(),
                                            refine_can_undo,
                                            refine_can_reset,
                                            &mut refine_send,
                                            &mut refine_cancel,
                                            &mut refine_undo,
                                            &mut refine_reset,
                                            &mut open_settings,
                                            &mut self.gallery.deck_refine_expanded,
                                            &mut self.gallery.deck_refine_copied,
                                            &mut self.gallery.deck_refine_md_cache,
                                            geo.scroll_h,
                                        );
                                    }
                                } else if !deck_busy {
                                    egui::Frame::new()
                                        .fill(p.surface)
                                        .stroke(Stroke::new(1.0, p.border))
                                        .corner_radius(CornerRadius::same(10))
                                        .inner_margin(egui::Margin::symmetric(10, 8))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(t!(
                                                        "Recommended deck analysis runs only when you ask. Opening an Umamusume or changing filters never runs heavy simulations or spends AI tokens automatically."
                                                    ))
                                                    .size(size::SM)
                                                    .color(p.weak),
                                                )
                                                .wrap(),
                                            );
                                            ui.add_space(4.0);
                                            ui.horizontal_wrapped(|ui| {
                                                let label = if self.gallery.deck_use_ai
                                                    && provider_configured
                                                {
                                                    t!("🔄 Recommend decks (AI + Deep)")
                                                } else {
                                                    t!("🔄 Recommend decks (Local Deep)")
                                                };
                                                if ui
                                                    .add(ui_util::primary_button(
                                                        ui,
                                                        label,
                                                        size::SM,
                                                    ))
                                                    .clicked()
                                                {
                                                    fetch_decks = Some(false);
                                                }
                                                if !provider_configured
                                                    && self.gallery.deck_use_ai
                                                    && ui.small_btn(t!("⚙ AI settings")).clicked()
                                                {
                                                    open_settings = Some(SettingsPage::Ai);
                                                }
                                            });
                                        });
                                }
                            }
                        });
                        ui.add_space(10.0);
                        modal_card(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                        ui.label(semibold(t!("Inheritance"), size::MD));
                        badge(ui, t!("Beta"), p.accent).on_hover_text(t!(
                            "The Inheritance advisor is currently in Beta. Compatibility scoring, spark plans, and AI/uma.moe recommendations may change as data and heuristics improve."
                        ));
                    });
                    ui.label(
                        RichText::new(t!(
                            "Beta: parent compatibility, spark plans, and AI picks are experimental and still being tuned."
                        ))
                        .size(size::XS)
                        .color(p.weak),
                    );
                    ui.label(
                        RichText::new(t!(
                            "◎ Excellent compatibility · ○ Good · △ Low | Blue = Stat · Pink = Aptitude · White = Skill"
                        ))
                        .size(size::XS)
                        .color(p.weak),
                    );
                    if styles_b.is_empty() {
                        ui.label(
                            RichText::new(t!("No running style with aptitude B or higher."))
                                .size(size::SM)
                                .color(p.weak),
                        );
                    } else {
                        let can_fetch = sources_ready;
                        if inherit_busy {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(t!("Analyzing inheritance…"))
                                        .size(size::SM)
                                        .color(p.weak),
                                );
                                if ui.small_btn(t!("✖ Cancel")).clicked() {
                                    cancel_inherit = true;
                                }
                            });
                        } else if let Some(result) = &inherit_view {
                            ui.horizontal_wrapped(|ui| {
                                let engine_text = match &result.engine {
                                    InheritanceEngine::Ai { provider, model } => tf!(
                                        "🤖 AI Analysis ({} · {}) + uma.moe",
                                        provider,
                                        model
                                    ),
                                    InheritanceEngine::LocalBaseline => {
                                        t!("⚙ Local baseline + uma.moe").to_string()
                                    }
                                };
                                badge(
                                    ui,
                                    engine_text,
                                    if result.engine.is_ai() {
                                        p.good
                                    } else {
                                        p.accent_strong
                                    },
                                );
                                if ui.button(t!("↻ Refresh")).clicked() {
                                    fetch_inherit = Some(true);
                                }
                                if !provider_configured
                                    && ui
                                        .button(t!("⚙ Add AI API / uma.moe key"))
                                        .clicked()
                                {
                                    open_settings = Some(SettingsPage::Ai);
                                }
                                if !has_umamoe_key
                                    && ui.small_btn(t!("⚙ uma.moe key")).clicked()
                                {
                                    open_settings = Some(SettingsPage::Data);
                                }
                            });
                        } else {
                            egui::Frame::new()
                                .fill(p.surface)
                                .stroke(Stroke::new(1.0, p.border))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(egui::Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(
                                        RichText::new(t!(
                                            "Inheritance analysis runs only when you ask. Opening an Umamusume never spends AI tokens or queries uma.moe automatically."
                                        ))
                                        .size(size::SM)
                                        .color(p.weak),
                                    );
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        let label = if provider_configured {
                                            t!("🔄 Fetch Inheritance (AI + uma.moe)")
                                        } else {
                                            t!("🔄 Fetch Inheritance (Local + uma.moe)")
                                        };
                                        let response = ui.add_enabled(
                                            can_fetch,
                                            ui_util::primary_button(ui, label, size::SM),
                                        );
                                        let response = if can_fetch {
                                            response
                                        } else {
                                            response.on_disabled_hover_text(
                                                t!("Loading profile sources…"),
                                            )
                                        };
                                        if response.clicked() {
                                            fetch_inherit = Some(false);
                                        }
                                        if !provider_configured
                                            && ui
                                                .button(t!("⚙ Add AI API / uma.moe key"))
                                                .clicked()
                                        {
                                            open_settings = Some(SettingsPage::Ai);
                                        }
                                        if !has_umamoe_key
                                            && ui.small_btn(t!("⚙ uma.moe key")).clicked()
                                        {
                                            open_settings = Some(SettingsPage::Data);
                                        }
                                    });
                                });
                        }
                        if let Some(result) = &inherit_view {
                            if let Some(notice) = &result.ai_notice {
                                egui::Frame::new()
                                    .fill(p.warn.gamma_multiply(0.12))
                                    .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.45)))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(8, 5))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_wrapped(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(notice)
                                                        .size(size::SM)
                                                        .color(p.warn),
                                                )
                                                .wrap(),
                                            );
                                            if ui.small_btn(t!("⚙ AI settings")).clicked() {
                                                open_settings = Some(SettingsPage::Ai);
                                            }
                                        });
                                    });
                            }
                            if let Some(notice) = &result.api_notice {
                                ui.label(
                                    RichText::new(tf!("uma.moe API: {}", notice))
                                        .size(size::SM)
                                        .color(p.warn),
                                );
                            }
                            if !result.data_sources.is_empty() {
                                let sources: Vec<String> = result
                                    .data_sources
                                    .iter()
                                    .map(|s| t!(s).to_string())
                                    .collect();
                                ui.label(
                                    RichText::new(tf!(
                                        "Data sources: {}",
                                        sources.join(" · ")
                                    ))
                                    .size(size::XS)
                                    .color(p.weak),
                                );
                            }
                            ui.add(
                                egui::Label::new(RichText::new(&result.summary).size(size::SM))
                                    .wrap(),
                            );
                            ui.horizontal_wrapped(|ui| {
                                badge(
                                    ui,
                                    tf!(
                                        "Pair compatibility {} ({})",
                                        result.pair_affinity_symbol,
                                        result.pair_affinity_score
                                    ),
                                    p.accent_strong,
                                );
                            });
                            ui.add_space(4.0);
                            if result.parents.is_empty() {
                                ui.label(
                                    RichText::new(t!("No eligible parent pair found."))
                                        .size(size::SM)
                                        .color(p.weak),
                                );
                            } else {
                                let gap = 12.0;
                                let avail = ui.available_width();
                                let stack = avail < INHERIT_PARENT_STACK_W;
                                let col_w = if stack {
                                    avail.max(1.0)
                                } else {
                                    ((avail - gap) / 2.0).max(1.0)
                                };
                                let default_spacing_x = ui.spacing().item_spacing.x;
                                let mut draw_parent = |ui: &mut egui::Ui,
                                                       i: usize,
                                                       pick: &LegacyPick| {
                                    ui.allocate_ui_with_layout(
                                        vec2(col_w, 0.0),
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = default_spacing_x;
                                            egui::Frame::new()
                                                .fill(p.surface)
                                                .stroke(Stroke::new(1.0, p.border))
                                                .corner_radius(CornerRadius::same(10))
                                                .inner_margin(egui::Margin::symmetric(10, 8))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width().max(1.0));
                                                    ui.horizontal_top(|ui| {
                                                        let (r, _) = ui.allocate_exact_size(
                                                            vec2(56.0, 72.0),
                                                            Sense::hover(),
                                                        );
                                                        match self.art_uri("umas", pick.uma_id) {
                                                            Some(uri) => {
                                                                egui::Image::new(uri)
                                                                    .corner_radius(
                                                                        CornerRadius::same(8),
                                                                    )
                                                                    .paint_at(ui, r);
                                                            }
                                                            None => {
                                                                inherit_art_missing
                                                                    .push(pick.uma_id);
                                                                placeholder(
                                                                    ui.painter(),
                                                                    r,
                                                                    p.accent,
                                                                    &pick.name,
                                                                );
                                                            }
                                                        }
                                                        ui.vertical(|ui| {
                                                            ui.add(
                                                                egui::Label::new(semibold(
                                                                    format!(
                                                                        "P{} · {} [{}]",
                                                                        i + 1,
                                                                        pick.name,
                                                                        pick.outfit
                                                                    ),
                                                                    size::BODY,
                                                                ))
                                                                .wrap(),
                                                            );
                                                            ui.horizontal_wrapped(|ui| {
                                                                badge(
                                                                    ui,
                                                                    tf!(
                                                                        "{} {}",
                                                                        pick.affinity_symbol,
                                                                        pick.affinity_score
                                                                    ),
                                                                    p.gold,
                                                                );
                                                                if pick.owned {
                                                                    badge(
                                                                        ui,
                                                                        t!("Owned"),
                                                                        p.good,
                                                                    );
                                                                }
                                                                if pick.saved {
                                                                    badge(
                                                                        ui,
                                                                        t!("Saved parent"),
                                                                        p.sky,
                                                                    );
                                                                }
                                                            });
                                                        });
                                                    });
                                                    if let Some(id) = pick.inherited_unique {
                                                        let kb = &self.kb;
                                                        let sim = self.sim_data.as_deref();
                                                        ui.horizontal_wrapped(|ui| {
                                                            ui.label(
                                                                RichText::new(
                                                                    t!("Inherited unique"),
                                                                )
                                                                .size(size::XS)
                                                                .color(p.weak),
                                                            );
                                                            uma_skill_chip(
                                                                ui,
                                                                kb,
                                                                sim,
                                                                id,
                                                                false,
                                                                false,
                                                                &mut jump_target,
                                                            );
                                                        });
                                                    }
                                                    for spark in &pick.sparks {
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(format!(
                                                                    "• {spark}"
                                                                ))
                                                                .size(size::XS),
                                                            )
                                                            .wrap(),
                                                        );
                                                    }
                                                    if !pick.reason.is_empty() {
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(&pick.reason)
                                                                    .size(size::XS)
                                                                    .color(p.weak),
                                                            )
                                                            .wrap(),
                                                        );
                                                    }
                                                    borrow_strip(
                                                        ui,
                                                        pick,
                                                        has_umamoe_key,
                                                        copied_borrow.as_ref(),
                                                        &mut copy_borrow,
                                                    );
                                                });
                                        },
                                    );
                                };
                                if stack {
                                    for (i, pick) in result.parents.iter().take(2).enumerate() {
                                        if i > 0 {
                                            ui.add_space(8.0);
                                        }
                                        draw_parent(ui, i, pick);
                                    }
                                } else {
                                    ui.horizontal_top(|ui| {
                                        ui.spacing_mut().item_spacing.x = 0.0;
                                        for (i, pick) in result.parents.iter().take(2).enumerate() {
                                            if i > 0 {
                                                ui.add_space(gap);
                                            }
                                            draw_parent(ui, i, pick);
                                        }
                                    });
                                }
                            }
                            if !result.spark_plan.is_empty() {
                                ui.add_space(4.0);
                                ui.label(semibold(t!("Recommended sparks"), size::SM));
                                for spark in &result.spark_plan {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!("• {spark}")).size(size::SM),
                                        )
                                        .wrap(),
                                    );
                                }
                            }
                        }
                    }
                    });
                });
                ui.add_space(4.0);
                ui.set_max_width(geo.width);
                ui.horizontal(|ui| {
                    web_link(ui, "🌐 uma.guide", &data::uma_url(uma_id));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(len > 1, egui::Button::new("→"))
                            .on_hover_text(t!("Next Umamusume (→)"))
                            .clicked()
                        {
                            nav_click += 1;
                        }
                        ui.label(
                            RichText::new(tf!("{} / {}", idx + 1, len))
                                .size(size::SM)
                                .color(p.weak),
                        );
                        if ui
                            .add_enabled(len > 1, egui::Button::new("←"))
                            .on_hover_text(t!("Previous Umamusume (←)"))
                            .clicked()
                        {
                            nav_click -= 1;
                        }
                    });
                });
            });

        self.queue_uma_art(inherit_art_missing);
        let deck_filters_changed = next_style.is_some()
            || next_surface.is_some()
            || next_distance.is_some()
            || next_owned.is_some()
            || next_scenario.is_some()
            || next_set_count.is_some()
            || next_use_ai.is_some()
            || next_friend_lb.is_some()
            || next_unowned_lb.is_some();
        if let Some(style) = next_style {
            self.gallery.deck_style = Some(style);
        }
        if let Some(surface) = next_surface {
            self.gallery.deck_surface = Some(surface);
        }
        if let Some(distance) = next_distance {
            self.gallery.deck_distance = Some(distance);
        }
        if let Some(owned_only) = next_owned {
            self.gallery.deck_owned_only = owned_only;
        }
        if let Some(flb) = next_friend_lb {
            self.gallery.deck_friend_lb = flb.min(4);
        }
        if let Some(ulb) = next_unowned_lb {
            self.gallery.deck_unowned_lb = ulb.min(4);
        }
        if let Some(scenario) = next_scenario {
            self.gallery.deck_scenario = scenario;
        }
        if let Some(count) = next_set_count {
            self.gallery.deck_set_count = count;
        }
        if let Some(use_ai) = next_use_ai {
            self.gallery.deck_use_ai = use_ai;
            crate::settings::set(DECK_USE_AI_SETTING, serde_json::json!(use_ai));
        }
        if cancel_deck || (deck_filters_changed && self.gallery.deck_busy.is_some()) {
            self.gallery.cancel_deck_job();
        }
        if deck_filters_changed || refine_cancel {
            self.gallery.cancel_deck_refine_job();
        }
        if refine_undo
            && let Some(prev) = self
                .gallery
                .deck_refine_undo
                .get_mut(&rec_key)
                .and_then(Vec::pop)
        {
            self.gallery.deck_cache.insert(rec_key.clone(), prev);
            self.gallery.deck_refine_error = None;
            self.toast(t!("Undid the last deck refinement."), ui_util::ToastKind::Info);
        }
        if refine_reset
            && let Some(orig) = self.gallery.deck_refine_original.remove(&rec_key)
        {
            self.gallery.deck_refine_undo.remove(&rec_key);
            self.gallery.deck_cache.insert(rec_key.clone(), orig);
            self.gallery.deck_refine_error = None;
            self.toast(
                t!("Restored the original recommended decks."),
                ui_util::ToastKind::Info,
            );
        }
        if let Some(prompt) = refine_send {
            self.start_deck_refine(ctx, rec_key.clone(), prompt);
        }
        if cancel_inherit {
            self.gallery.cancel_inherit_job();
        }
        if let Some(force) = fetch_decks
            && !styles_b.is_empty()
        {
            let start_style = self
                .gallery
                .deck_style
                .filter(|s| grade_rank(uma.aptitude.style(*s)) >= 6)
                .unwrap_or(eff_style);
            let start_surface = self.gallery.deck_surface.unwrap_or(eff_surface);
            let start_distance = self.gallery.deck_distance.unwrap_or(eff_distance);
            self.start_deck_recs(ctx, uma_id, start_style, start_surface, start_distance, force);
        }
        if let Some(force) = fetch_inherit {
            self.start_inheritance(
                ctx,
                uma_id,
                eff_style,
                eff_surface,
                eff_distance,
                active_deck_ids,
                force,
            );
        }
        if let Some(id) = copy_borrow {
            self.gallery.copied_borrow = Some((id.clone(), Instant::now()));
            self.toast(tf!("Copied User ID: {}", id), ui_util::ToastKind::Success);
        }
        if let Some((set_idx, slot_index, card_id, new_lb)) = adjust_slot_lb {
            let lb = new_lb.min(4);
            let level = crate::data::Rarity::from_id(card_id).map_or(50, |r| r.max_level(lb));
            self.gallery
                .deck_lb_overrides
                .insert((rec_key.clone(), slot_index, card_id), lb);
            if let Some(sets) = self.gallery.deck_cache.get_mut(&rec_key)
                && let Some(set) = sets.get_mut(set_idx)
            {
                let slot_opt = if slot_index == 5 {
                    set.friend.as_mut()
                } else {
                    set.cards.get_mut(slot_index)
                };
                if let Some(slot) = slot_opt
                    && slot.id == card_id
                {
                    slot.lb = lb;
                    slot.level = level;
                }
            }
            self.start_deck_reeval(ctx, rec_key.clone(), set_idx);
        }
        if reset_lb_overrides {
            self.gallery
                .deck_lb_overrides
                .retain(|(k, _, _), _| k != &rec_key);
            self.gallery.deck_reeval_rx = None;
            let start_style = self
                .gallery
                .deck_style
                .filter(|s| grade_rank(uma.aptitude.style(*s)) >= 6)
                .unwrap_or(eff_style);
            let start_surface = self.gallery.deck_surface.unwrap_or(eff_surface);
            let start_distance = self.gallery.deck_distance.unwrap_or(eff_distance);
            self.start_deck_recs(ctx, uma_id, start_style, start_surface, start_distance, true);
        }
        if let Some(set) = apply_set {
            match self.apply_deck_set(&set) {
                Ok(idx) => crate::ui_util::toast_action(
                    ctx,
                    t!("Loaded the card set into the Planner."),
                    ui_util::ToastKind::Success,
                    t!("↶ Undo"),
                    ui_util::ToastAction::AgentUndo(idx),
                ),
                Err(error) => self.toast(error, ui_util::ToastKind::Error),
            }
        }
        if let Some(page) = open_settings {
            self.gallery.cancel_deck_job();
            self.gallery.cancel_inherit_job();
            self.gallery.reset_deck_refine_session();
            self.gallery.selected_uma = None;
            self.open_settings(page);
            return;
        }
        if let Some(target) = jump_target {
            self.gallery.cancel_deck_job();
            self.gallery.cancel_inherit_job();
            self.gallery.reset_deck_refine_session();
            self.gallery.selected_uma = None;
            self.jump.set(Some(Jump::Skill(target)));
            return;
        }
        if nav_click != 0 && len > 0 {
            let len_i = len as i32;
            let next = ((idx as i32 + nav_click).rem_euclid(len_i)) as usize;
            let id = list[next];
            self.select_uma(id);
        }
        if close || modal.should_close() {
            self.gallery.cancel_deck_job();
            self.gallery.cancel_inherit_job();
            self.gallery.reset_deck_refine_session();
            self.gallery.selected_uma = None;
        }
    }
}

/// How long a copy button confirms the copy it just made.
const COPIED_FEEDBACK: std::time::Duration = std::time::Duration::from_secs(2);

const REFINE_QUICK_PROMPTS: [&str; 5] = [
    "More Stamina",
    "More Speed / Wit",
    "Focus Gold Recovery",
    "Owned cards only",
    "Swap Friend Borrow",
];

#[allow(clippy::too_many_arguments)]
fn draw_deck_refine_panel(
    ui: &mut egui::Ui,
    uma_id: u32,
    input: &mut String,
    history: &[crate::deck_advisor::DeckRefineMessage],
    busy: bool,
    use_ai: bool,
    provider_label: Option<&str>,
    error: Option<&str>,
    can_undo: bool,
    can_reset: bool,
    send_out: &mut Option<String>,
    cancel_out: &mut bool,
    undo_out: &mut bool,
    reset_out: &mut bool,
    open_settings: &mut Option<SettingsPage>,
    expanded: &mut bool,
    copied_reply: &mut Option<(usize, Instant)>,
    md_cache: &mut egui_commonmark::CommonMarkCache,
    modal_scroll_h: f32,
) {
    let p = pal(ui);
    let ai_ready = use_ai && provider_label.is_some();
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            let avail_w = ui.available_width().max(120.0);
            ui.set_width(avail_w);
            ui.set_max_width(avail_w);

            // Header row: title, AI provider pill / settings shortcut, Undo & Reset.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                ui.label(semibold(t!("✨ Refine recommended decks with AI"), size::SM));
                badge(ui, t!("Beta"), p.accent).on_hover_text(t!(
                    "Recommended decks and AI deck refinement are currently in Beta. Simulation scoring, scenario heuristics, and AI suggestions are still being tuned."
                ));
                if let Some(label) = provider_label {
                    if use_ai {
                        badge(ui, label.to_string(), p.accent_strong);
                    } else {
                        badge(ui, t!("AI off"), p.weak);
                    }
                } else if ui.small_btn(t!("⚙ AI settings")).clicked() {
                    *open_settings = Some(SettingsPage::Ai);
                }
                if can_undo && !busy && ui.small_btn(t!("↶ Undo")).clicked() {
                    *undo_out = true;
                }
                if can_reset && !busy && ui.small_btn(t!("↺ Reset to original")).clicked() {
                    *reset_out = true;
                }
                if !history.is_empty()
                    && ui
                        .small_btn(if *expanded {
                            t!("⤡ Compact")
                        } else {
                            t!("⤢ Expand")
                        })
                        .on_hover_text(if *expanded {
                            t!("Make the AI chat box compact")
                        } else {
                            t!("Expand the AI chat box")
                        })
                        .clicked()
                {
                    *expanded = !*expanded;
                }
            });

            ui.add_space(4.0);

            // Quick-prompt chips (1-click fill & send when AI is ready).
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                for key in REFINE_QUICK_PROMPTS {
                    let label = t!(key);
                    if ui_util::chip(ui, false, label, None)
                        .on_hover_text(t!("Apply this adjustment prompt to the current decks"))
                        .clicked()
                    {
                        if ai_ready && !busy {
                            *send_out = Some(label.to_string());
                        } else {
                            *input = label.to_string();
                        }
                    }
                }
            });

            // Scrollable per-session mini chat transcript.
            if !history.is_empty() {
                ui.add_space(6.0);
                let height_ceiling = (modal_scroll_h - REFINE_CHAT_MIN_H).max(REFINE_CHAT_MIN_H);
                let desired_max_h = if *expanded {
                    REFINE_CHAT_EXPANDED_MAX_H
                } else {
                    REFINE_CHAT_COMPACT_MAX_H
                };
                let max_h = desired_max_h.clamp(REFINE_CHAT_MIN_H, height_ceiling);
                let min_h = REFINE_CHAT_MIN_H.min(height_ceiling);
                egui::Frame::new()
                    .fill(p.raised)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(8, 8))
                    .show(ui, |ui| {
                        let inner_w = ui.available_width().max(80.0);
                        ui.set_width(inner_w);
                        ui.set_max_width(inner_w);
                        let bubble_w = (inner_w - REFINE_CHAT_SCROLLBAR_RESERVE_X).max(120.0);
                        egui::ScrollArea::vertical()
                            .id_salt(("deck_refine_history", uma_id))
                            .min_scrolled_height(min_h)
                            .max_height(max_h)
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                ui.set_width(bubble_w);
                                ui.set_max_width(bubble_w);
                                for (idx, msg) in history.iter().enumerate() {
                                    if idx > 0 {
                                        ui.add_space(REFINE_MESSAGE_GAP_Y);
                                    }
                                    let is_user =
                                        msg.role == crate::deck_advisor::RefineRole::User;
                                    let fill = if is_user {
                                        p.accent.gamma_multiply(0.16)
                                    } else {
                                        p.surface
                                    };
                                    let role_label = if is_user {
                                        t!("You")
                                    } else {
                                        t!("AI")
                                    };
                                    let role_color = if is_user {
                                        p.accent_strong
                                    } else {
                                        p.good
                                    };
                                    egui::Frame::new()
                                        .fill(fill)
                                        .stroke(Stroke::new(1.0, p.border))
                                        .corner_radius(CornerRadius::same(7))
                                        .inner_margin(egui::Margin::symmetric(
                                            REFINE_BUBBLE_PAD_X,
                                            REFINE_BUBBLE_PAD_Y,
                                        ))
                                        .show(ui, |ui| {
                                            let content_w = ui.available_width().max(80.0);
                                            ui.set_width(content_w);
                                            ui.set_max_width(content_w);
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(role_label)
                                                        .size(size::SM)
                                                        .strong()
                                                        .color(role_color),
                                                );
                                                if !is_user {
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            let copied_now = copied_reply
                                                                .is_some_and(|(i, at)| {
                                                                    i == idx
                                                                        && at.elapsed()
                                                                            < COPIED_FEEDBACK
                                                                });
                                                            let label = if copied_now {
                                                                t!("✔ Copied")
                                                            } else {
                                                                t!("📋 Copy")
                                                            };
                                                            if ui.small_btn(label).clicked() {
                                                                ui.ctx()
                                                                    .copy_text(msg.text.clone());
                                                                *copied_reply =
                                                                    Some((idx, Instant::now()));
                                                            }
                                                        },
                                                    );
                                                }
                                            });
                                            if is_user {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&msg.text)
                                                            .size(size::BODY)
                                                            .color(p.text),
                                                    )
                                                    .wrap(),
                                                );
                                            } else {
                                                let md_id =
                                                    ui.scope_id().with(("deck_refine_md", idx));
                                                let _ = egui_commonmark::CommonMarkViewer::new()
                                                    .show_with_id(
                                                        md_id,
                                                        ui,
                                                        md_cache,
                                                        &msg.text,
                                                    );
                                            }
                                        });
                                }
                            });
                    });
            }

            // Inline error notice (never leaks secrets).
            if let Some(err) = error {
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(p.bad.gamma_multiply(0.10))
                    .stroke(Stroke::new(1.0, p.bad.gamma_multiply(0.55)))
                    .corner_radius(CornerRadius::same(7))
                    .inner_margin(egui::Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.set_max_width(ui.available_width().max(60.0));
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(err).size(size::XS).color(p.bad),
                                )
                                .wrap(),
                            );
                            if ui.small_btn(t!("⚙ AI settings")).clicked() {
                                *open_settings = Some(SettingsPage::Ai);
                            }
                        });
                    });
            }

            ui.add_space(6.0);

            // Multi-line composer row (responsive: stacks Send button below on narrow widths).
            let send_label = t!("Send");
            let btn_w = 78.0;
            let gap = 6.0;
            let row_w = ui.available_width().max(80.0);
            let hint = t!(
                "Tell AI what to adjust (e.g., 'I have Kitasan 1LB, borrow Kitasan MLB, add Stamina for 3200m')…"
            );
            let submit_ready = !busy && !input.trim().is_empty();
            let edit_id = egui::Id::unique(("deck_refine_input", uma_id));
            let enter_pressed = ui.ctx().memory(|m| m.has_focus(edit_id))
                && ui.input_mut(|i| {
                    let before = i.events.len();
                    i.events.retain(|event| {
                        !matches!(
                            event,
                            egui::Event::Key {
                                key: egui::Key::Enter,
                                pressed: true,
                                modifiers,
                                ..
                            } if !modifiers.shift && !modifiers.alt && !modifiers.command
                        )
                    });
                    i.events.len() < before
                });
            if row_w >= REFINE_COMPOSER_INLINE_MIN_W {
                let edit_w = (row_w - btn_w - gap).max(80.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = vec2(gap, 4.0);
                    ui.add_sized(
                        vec2(edit_w, REFINE_COMPOSER_MIN_H),
                        egui::TextEdit::multiline(input)
                            .id(edit_id)
                            .hint_text(hint)
                            .desired_rows(2)
                            .interactive(!busy),
                    );
                    let clicked = ui
                        .add_enabled(submit_ready, ui_util::primary_button(ui, send_label, size::SM))
                        .clicked();
                    if (clicked || enter_pressed) && submit_ready {
                        *send_out = Some(input.trim().to_string());
                    }
                });
            } else {
                ui.add_sized(
                    vec2(row_w, REFINE_COMPOSER_MIN_H),
                    egui::TextEdit::multiline(input)
                        .id(edit_id)
                        .hint_text(hint)
                        .desired_rows(2)
                        .interactive(!busy),
                );
                ui.add_space(4.0);
                let clicked = ui
                    .add_enabled(submit_ready, ui_util::primary_button(ui, send_label, size::SM))
                    .clicked();
                if (clicked || enter_pressed) && submit_ready {
                    *send_out = Some(input.trim().to_string());
                }
            }
            ui.add_space(2.0);
            ui.label(
                RichText::new(t!("Enter to send · Shift+Enter for new line"))
                    .size(size::XS)
                    .color(p.weak),
            );

            if busy {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(t!("Refining decks and re-simulating…"))
                            .size(size::XS)
                            .color(p.weak),
                    );
                    if ui.small_btn(t!("✖ Cancel")).clicked() {
                        *cancel_out = true;
                    }
                });
            }
        });
}

/// The borrow strip under a recommended parent: the trainer's User ID with a one-click copy, or
/// how to get one when uma.moe returned no trainer for that parent.
fn borrow_strip(
    ui: &mut egui::Ui,
    pick: &LegacyPick,
    has_umamoe_key: bool,
    copied: Option<&(String, Instant)>,
    copy_to: &mut Option<String>,
) {
    let Some(first) = pick.borrow_trainers.first() else {
        ui.label(
            RichText::new(if has_umamoe_key {
                t!("No open-slot User ID returned by uma.moe")
            } else {
                t!("Add an uma.moe API key in Settings → Data to fetch borrowable User IDs")
            })
            .size(size::XS)
            .color(pal(ui).weak),
        );
        web_link(ui, t!("🌐 uma.moe"), crate::umamoe::INHERITANCE_URL);
        return;
    };
    ui.add_space(2.0);
    borrow_id_row(ui, first, copied, copy_to);
    let more = &pick.borrow_trainers[1..];
    if !more.is_empty() {
        egui::CollapsingHeader::new(tf!("More IDs (+{})", more.len()))
            .id_salt(("borrow_more", pick.uma_id))
            .default_open(false)
            .show(ui, |ui| {
                for trainer in more {
                    borrow_id_row(ui, trainer, copied, copy_to);
                }
            });
    }
}

/// One borrowable trainer: the monospace User ID pill, its copy button and the trainer's name.
fn borrow_id_row(
    ui: &mut egui::Ui,
    trainer: &BorrowableTrainer,
    copied: Option<&(String, Instant)>,
    copy_to: &mut Option<String>,
) {
    let p = pal(ui);
    let copied_now =
        copied.is_some_and(|(id, at)| id == &trainer.account_id && at.elapsed() < COPIED_FEEDBACK);
    ui.horizontal_wrapped(|ui| {
        egui::Frame::new()
            .fill(p.raised)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(8, 3))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(tf!("ID: {}", trainer.account_id))
                        .monospace()
                        .size(size::SM)
                        .color(p.text),
                );
            })
            .response
            .on_hover_text(borrow_details(trainer));
        let label = if copied_now {
            t!("✓ Copied")
        } else {
            t!("📋 Copy ID")
        };
        if ui
            .small_btn(label)
            .on_hover_text(t!(
                "Copy this trainer's User ID to follow her and borrow that parent"
            ))
            .clicked()
        {
            ui.ctx().copy_text(trainer.account_id.clone());
            *copy_to = Some(trainer.account_id.clone());
        }
        if !trainer.trainer_name.is_empty() {
            let name = match trainer.follower_num {
                Some(followers) => tf!("{} · {} followers", trainer.trainer_name, followers),
                None => trainer.trainer_name.clone(),
            };
            ui.label(RichText::new(name).size(size::XS).color(p.weak));
        }
    });
}

fn borrow_details(trainer: &BorrowableTrainer) -> String {
    let mut parts = match trainer.source {
        BorrowSource::UmaMoe => vec![tf!(
            "{} white · {} wins",
            trainer.white_count,
            trainer.win_count
        )],
        BorrowSource::SavedParents => vec![t!("User ID from account/parents.md").to_string()],
    };
    if let Some(affinity) = trainer.affinity_score {
        parts.push(tf!("affinity {}", affinity));
    }
    parts.join(" · ")
}

const UMA_TILE_W: f32 = 112.0;
const UMA_TILE_H: f32 = 146.0;

/// Draw the framed "Track, aptitudes & stats" section of the Encyclopaedia uma detail modal.
fn track_aptitudes_stats_section(ui: &mut egui::Ui, uma: &UmaInfo) {
    ui.label(semibold(t!("Track, aptitudes & stats"), size::MD));
    ui.add_space(4.0);
    let rows: [(&str, Vec<(&str, &str)>); 3] = [
        (
            "Track",
            vec![
                ("Turf", uma.aptitude.turf.as_str()),
                ("Dirt", uma.aptitude.dirt.as_str()),
            ],
        ),
        (
            "Distance",
            vec![
                ("Sprint", uma.aptitude.sprint.as_str()),
                ("Mile", uma.aptitude.mile.as_str()),
                ("Medium", uma.aptitude.medium.as_str()),
                ("Long", uma.aptitude.long.as_str()),
            ],
        ),
        (
            "Style",
            vec![
                ("Front", uma.aptitude.front.as_str()),
                ("Pace", uma.aptitude.pace.as_str()),
                ("Late", uma.aptitude.late.as_str()),
                ("End", uma.aptitude.end.as_str()),
            ],
        ),
    ];
    if ui.available_width() >= 720.0 {
        ui.columns(2, |cols| {
            aptitudes_card(&mut cols[0], &rows);
            stats_card(&mut cols[1], uma);
        });
    } else {
        aptitudes_card(ui, &rows);
        ui.add_space(8.0);
        stats_card(ui, uma);
    }
}

fn aptitudes_card(ui: &mut egui::Ui, rows: &[(&str, Vec<(&str, &str)>)]) {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(semibold(t!("Aptitudes"), size::MD));
            ui.add_space(4.0);
            ui.spacing_mut().item_spacing.y = 4.0;
            for (title, cells) in rows {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    ui.add_sized(
                        [68.0, 40.0],
                        egui::Label::new(RichText::new(t!(*title)).size(size::XS).color(p.weak)),
                    );
                    for (label, grade) in cells {
                        crate::ui_util::grade_badge(ui, t!(*label), *grade);
                    }
                });
            }
        });
}

fn stats_card(ui: &mut egui::Ui, uma: &UmaInfo) {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(semibold(t!("Stats"), size::MD));
            ui.add_space(4.0);
            let gap = 4.0;
            let inset = 5.0;
            let label_w = 74.0;
            let cell_h = 18.0;
            let value_w =
                ((ui.available_width() - 2.0 * inset - label_w - 5.0 * gap - 1.0) / 5.0).max(32.0);
            egui::Frame::new()
                .fill(p.raised)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(5, 3))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        ui.add_sized([label_w, cell_h], egui::Label::new(""));
                        for name in ["Speed", "Stamina", "Power", "Guts", "Wit"] {
                            ui.add_sized(
                                [value_w, cell_h],
                                egui::Label::new(
                                    RichText::new(t!(name)).size(size::XS).color(p.weak),
                                )
                                .truncate(),
                            );
                        }
                    });
                });
            for (row_label, values) in [("Base", uma.base), ("Growth", uma.growth)] {
                let is_growth = row_label == "Growth";
                egui::Frame::new()
                    .inner_margin(Margin::symmetric(5, 2))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            ui.add_sized(
                                [label_w, cell_h],
                                egui::Label::new(
                                    RichText::new(t!(row_label)).size(size::XS).color(p.weak),
                                )
                                .truncate(),
                            );
                            for value in values {
                                let (text, color) = if !is_growth {
                                    (value.to_string(), p.text)
                                } else if value > 0 {
                                    (format!("+{value}%"), p.gold)
                                } else if value == 0 {
                                    ("·".to_string(), p.weak)
                                } else {
                                    (format!("{value}%"), p.bad)
                                };
                                ui.add_sized(
                                    [value_w, cell_h],
                                    egui::Label::new(semibold(text, size::SM).color(color)),
                                );
                            }
                        });
                    });
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(t!(
                    "Base: her starting stats. Growth: a bonus to what training adds to that stat."
                ))
                .size(size::XS)
                .color(p.weak),
            )
            .on_hover_text(t!(
                "umas.json stores default-star base stats; higher star upgrades are not extrapolated."
            ));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gallery_lists_searches_and_sorts_cards() {
        let mut app = App::for_tests();
        let all = app.gallery_all_cards();
        assert_eq!(all.len(), app.kb.cards.len());
        let list = app.gallery_filtered(&all);
        assert_eq!(list.len(), all.len());
        assert!(
            list.windows(2)
                .all(|w| all[w[0]].release >= all[w[1]].release)
        );

        app.gallery.search = "Special Week".into();
        let filtered = app.gallery_filtered(&all);
        assert!(!filtered.is_empty());
        assert!(filtered.iter().all(|&i| {
            let c = &all[i];
            format!(
                "{} {} {} {} {} {} {}",
                c.id, c.uma, c.title, c.rarity, c.kind, c.release, c.hints
            )
            .to_lowercase()
            .contains("special week")
        }));

        app.gallery.search.clear();
        app.gallery.rarity = Some("SSR".into());
        let ssrs = app.gallery_filtered(&all);
        assert!(!ssrs.is_empty());
        assert!(ssrs.iter().all(|&i| all[i].rarity == "SSR"));

        app.gallery.rarity = None;
        app.gallery.kind = Some("Speed".into());
        let speeds = app.gallery_filtered(&all);
        assert!(!speeds.is_empty());
        assert!(speeds.iter().all(|&i| all[i].kind == "Speed"));

        app.gallery.kind = None;
        app.gallery.owned_only = true;
        let owned = app.gallery_filtered(&all);
        assert!(owned.iter().all(|&i| all[i].owned_lb.is_some()));
    }

    #[test]
    fn gallery_hint_search_matches_skill_names() {
        let mut app = App::for_tests();
        let all = app.gallery_all_cards();
        let Some(card) = all.iter().find(|c| !c.hints.is_empty()) else {
            return;
        };
        let hint = card
            .hints
            .split(',')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if hint.is_empty() {
            return;
        }
        app.gallery.search = hint;
        let list = app.gallery_filtered(&all);
        assert!(list.iter().any(|&i| all[i].id == card.id));
    }

    struct ResetLang;

    impl Drop for ResetLang {
        fn drop(&mut self) {
            crate::lang::set(crate::lang::Lang::En);
        }
    }

    #[test]
    fn skill_hint_columns_chunk_by_five() {
        let cases: [(usize, Vec<usize>); 5] = [
            (0, vec![]),
            (5, vec![5]),
            (6, vec![5, 1]),
            (14, vec![5, 5, 4]),
            (18, vec![5, 5, 5, 3]),
        ];
        for (n, expected) in cases {
            let items: Vec<GalleryCardSkill> = (0..n)
                .map(|i| GalleryCardSkill {
                    id: i as u32,
                    from_event: false,
                })
                .collect();
            let cols = skill_columns(&items);
            let lens: Vec<usize> = cols.iter().map(|col| col.len()).collect();
            assert_eq!(lens, expected, "n={n}");
            assert!(cols.iter().all(|col| col.len() <= SKILL_HINTS_PER_COL));
        }
    }

    #[test]
    fn skill_breakdown_classifies_effects_in_both_languages() {
        let app = App::for_tests();
        let sim = app.sim_data.clone();
        let breakdown = |name: &str| {
            let skill = app
                .kb
                .skills
                .values()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing skill {name}"));
            crate::skill_text::full_breakdown(skill, sim.as_deref(), &app.kb)
        };
        let _guard = ResetLang;

        crate::lang::set(crate::lang::Lang::En);
        let second_wind = breakdown("Second Wind");
        assert!(
            second_wind
                .benefits
                .iter()
                .any(|s| s.contains("Acceleration"))
        );
        assert!(second_wind.drawbacks.iter().any(|s| s.contains("HP")));
        assert!(second_wind.rival_debuffs.is_empty());

        let calm = breakdown("Of Calm Mind");
        assert!(calm.benefits.iter().any(|s| s.contains("HP")));
        assert!(calm.drawbacks.iter().any(|s| s.contains("Current Speed")));

        let keen = breakdown("Keen Eye");
        assert!(keen.benefits.iter().any(|s| s.contains("HP")));
        assert!(
            keen.rival_debuffs
                .iter()
                .any(|s| s.contains("Current Speed"))
        );
        assert!(keen.drawbacks.is_empty());

        let restraint = breakdown("Restraint");
        assert!(restraint.benefits.iter().any(|s| s.contains("Wit")));
        assert!(restraint.benefits.iter().any(|s| s.contains("Rushed")));

        let right_x = breakdown("Right-Handed ×");
        assert!(right_x.benefits.is_empty());
        assert!(right_x.drawbacks.iter().any(|s| s.contains("Speed")));

        crate::lang::set(crate::lang::Lang::Vi);
        let second_wind_vi = breakdown("Second Wind");
        assert!(second_wind_vi.benefits.iter().any(|s| s.contains("Tăng")));
        assert!(
            second_wind_vi
                .drawbacks
                .iter()
                .any(|s| s.contains("Tiêu hao"))
        );
        let calm_vi = breakdown("Of Calm Mind");
        assert!(calm_vi.benefits.iter().any(|s| s.contains("Hồi")));
        assert!(calm_vi.drawbacks.iter().any(|s| s.contains("Giảm")));
        let keen_vi = breakdown("Keen Eye");
        assert!(keen_vi.rival_debuffs.iter().any(|s| s.contains("đối thủ")));
        let restraint_vi = breakdown("Restraint");
        assert!(restraint_vi.benefits.iter().any(|s| s.contains("Giảm")));
        let right_vi = breakdown("Right-Handed ×");
        assert!(right_vi.drawbacks.iter().any(|s| s.contains("Giảm")));
    }

    #[test]
    fn suitable_umas_excludes_own_character_and_ranks_fit() {
        use crate::knowledge::{Aptitude, CardInfo, SkillEffect, SkillInfo, UmaInfo};

        let skill = SkillInfo {
            id: 1,
            name: "Front Speed".into(),
            desc: String::new(),
            category: "Speed Boost".into(),
            rarity: 1,
            sp: 100,
            wit_check: true,
            conditions: "running_style==1".into(),
            pre: String::new(),
            effects: vec![SkillEffect {
                kind: "Target Speed".into(),
                value: 0.35,
            }],
            duration: 2.4,
            cooldown: 30.0,
            alt: None,
            summary: String::new(),
            grade: 100,
        };
        let uma = |id: u32, name: &str, front: &str| {
            let aptitude = Aptitude {
                front: front.into(),
                ..Default::default()
            };
            UmaInfo {
                id,
                chara_id: id / 100,
                dress_id: None,
                name: name.into(),
                outfit: "Test".into(),
                release: String::new(),
                base: [0; 5],
                growth: [0; 5],
                aptitude,
                height_cm: None,
                weight: None,
                birthday: None,
                bio: None,
                unique_skill: None,
                skills: Vec::new(),
                event_skills: Vec::new(),
                evolved: Vec::new(),
                objectives: Vec::new(),
                events: Vec::new(),
            }
        };
        let card = CardInfo {
            id: 10,
            uma: "Card Uma".into(),
            title: "Test card".into(),
            rarity: "SSR".into(),
            kind: "Speed".into(),
            release: String::new(),
            effects: Vec::new(),
            unique: None,
            hints: vec![1],
            event_skills: Vec::new(),
            events: Vec::new(),
        };
        let kb = Knowledge::from_parts(
            vec![
                uma(100, "Good Runner", "S"),
                uma(101, "Bad Runner", "G"),
                uma(102, "Card Uma", "S"),
            ],
            vec![card],
            vec![skill],
            Vec::new(),
            Vec::new(),
            None,
        );
        let owned_uma = |id: u32, name: &str| crate::data::Uma {
            id,
            name: name.into(),
            outfit: "Test".into(),
            stars: 3,
            potential: 5,
            notes: String::new(),
            url: String::new(),
        };
        let roster = Roster {
            umas: vec![
                owned_uma(100, "Good Runner"),
                owned_uma(101, "Bad Runner"),
                owned_uma(102, "Card Uma"),
            ],
            ..Default::default()
        };
        let _guard = ResetLang;
        crate::lang::set(crate::lang::Lang::En);

        let fits = suitable_umas_for_card(&kb, &roster, 10, false, 50);
        assert!(fits.iter().all(|f| f.name != "Card Uma"));
        let good = fits.iter().position(|f| f.id == 100).expect("good");
        let bad = fits.iter().position(|f| f.id == 101).expect("bad");
        assert!(
            good < bad,
            "matching style aptitude should rank first: {fits:?}"
        );
        assert!(fits[good].score > fits[bad].score);
        assert!(!fits[good].reasons.is_empty());

        let owned_only = suitable_umas_for_card(
            &kb,
            &Roster {
                umas: roster.umas[..1].to_vec(),
                ..Default::default()
            },
            10,
            true,
            50,
        );
        assert_eq!(owned_only.len(), 1);
        assert_eq!(owned_only[0].id, 100);
        assert!(owned_only[0].owned);
    }

    #[test]
    fn gallery_tile_paints_no_top_left_rarity_badge() {
        let mut app = App::for_tests();
        let w = 128.0f32;
        let h = w * 346.0 / 260.0;
        let _guard = ResetLang;
        crate::lang::set(crate::lang::Lang::En);

        for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
            for rarity in ["SSR", "SR", "R"] {
                for owned_lb in [Some(4u8), None] {
                    let card = GalleryCard {
                        key: GalleryCardKey {
                            source: GallerySource::KnowledgeGlobal,
                            id: 9_999_999,
                        },
                        id: 9_999_999,
                        uma: "Test Uma".into(),
                        title: "Test card".into(),
                        rarity: rarity.into(),
                        kind: "Speed".into(),
                        release: "2025-01-01".into(),
                        hints: String::new(),
                        skill_items: Vec::new(),
                        owned_lb,
                        source: GallerySource::KnowledgeGlobal,
                    };
                    let ctx = egui::Context::default();
                    crate::theme::install(&ctx, mode);
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            egui::Pos2::ZERO,
                            vec2(w + 40.0, h + 80.0),
                        )),
                        ..Default::default()
                    };
                    let origin = std::cell::Cell::new(egui::Pos2::ZERO);
                    let out = crate::ui_util::test_frame(&ctx, input, |ui| {
                        origin.set(ui.cursor().min);
                        app.gallery_tile(ui, &card, w, None);
                    });
                    let ox = origin.get();
                    let texts: Vec<(String, egui::Pos2)> = out
                        .shapes
                        .iter()
                        .filter_map(|s| match &s.shape {
                            egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.pos)),
                            _ => None,
                        })
                        .collect();
                    assert!(
                        texts.iter().all(|(text, _)| text != rarity),
                        "{mode:?} {rarity} owned={owned_lb:?}: rarity badge painted on artwork: {texts:?}"
                    );
                    if let Some(lb) = owned_lb {
                        let label = format!("✔ LB{lb}");
                        let (_, pos) = texts
                            .iter()
                            .find(|(text, _)| text == &label)
                            .unwrap_or_else(|| {
                                panic!("{mode:?} {rarity}: missing owned pill '{label}': {texts:?}")
                            });
                        assert!(
                            pos.x > ox.x + w * 0.5 && pos.y > ox.y + h * 0.6,
                            "{mode:?} {rarity}: owned pill should sit bottom-right, got {pos:?}"
                        );
                        assert!(
                            pos.x < ox.x + w && pos.y < ox.y + h,
                            "{mode:?} {rarity}: owned pill should stay inside artwork, got {pos:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn encyclopedia_tab_keys_and_uma_filters() {
        assert_eq!(Tab::from_key("card_gallery"), Some(Tab::CardGallery));
        assert_eq!(Tab::from_key("gallery"), Some(Tab::CardGallery));
        assert_eq!(Tab::from_key("encyclopedia"), Some(Tab::CardGallery));

        let mut app = App::for_tests();
        let all = app.uma_all();
        assert_eq!(all.len(), app.kb.umas.len());
        let list = app.uma_filtered(&all);
        assert_eq!(list.len(), all.len());

        app.gallery.uma_style_b = true;
        let filtered = app.uma_filtered(&all);
        assert!(!filtered.is_empty());
        assert!(filtered.iter().all(|id| {
            let uma = &app.kb.umas[id];
            Style::ALL
                .iter()
                .any(|s| grade_rank(uma.aptitude.style(*s)) >= 6)
        }));

        app.gallery.uma_search = "Oguri Cap".into();
        let by_name = app.uma_filtered(&all);
        assert!(
            by_name
                .iter()
                .any(|id| app.kb.umas[id].name.contains("Oguri Cap"))
        );
    }

    fn detail_test_uma() -> UmaInfo {
        UmaInfo {
            id: 9_999_999,
            chara_id: 9_999,
            dress_id: None,
            name: "Test Uma".into(),
            outfit: "Test Outfit".into(),
            release: "2025-01-01".into(),
            base: [100, 90, 80, 70, 60],
            growth: [10, 0, 20, 0, 5],
            aptitude: Aptitude {
                turf: "A".into(),
                dirt: "E".into(),
                sprint: "C".into(),
                mile: "A".into(),
                medium: "A".into(),
                long: "C".into(),
                front: "A".into(),
                pace: "B".into(),
                late: "C".into(),
                end: "D".into(),
            },
            height_cm: None,
            weight: None,
            birthday: None,
            bio: None,
            unique_skill: None,
            skills: Vec::new(),
            event_skills: Vec::new(),
            evolved: Vec::new(),
            objectives: Vec::new(),
            events: Vec::new(),
        }
    }

    struct RestoreLook(crate::theme::Look);

    impl Drop for RestoreLook {
        fn drop(&mut self) {
            crate::theme::use_look(self.0);
        }
    }

    #[test]
    fn track_aptitudes_stats_section_is_framed_grouped_and_clean() {
        let _lang = ResetLang;
        let _look = RestoreLook(crate::theme::look());
        let uma = detail_test_uma();
        for look in crate::theme::Look::ALL {
            crate::theme::use_look(look);
            for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
                let p = crate::theme::palette_for(look, mode == crate::theme::Mode::Dark);
                for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
                    crate::lang::set(lang);
                    for width in [1000.0f32, 680.0f32] {
                        let ctx = egui::Context::default();
                        crate::theme::install(&ctx, mode);
                        let input = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                egui::Pos2::ZERO,
                                vec2(width, 900.0),
                            )),
                            ..Default::default()
                        };
                        let out = crate::ui_util::test_frame(&ctx, input, |ui| {
                            ui.set_width(width);
                            super::track_aptitudes_stats_section(ui, &uma);
                        });
                        let texts: Vec<(String, Rect)> = out
                            .shapes
                            .iter()
                            .filter_map(|s| match &s.shape {
                                egui::Shape::Text(t) => Some((
                                    t.galley.text().to_string(),
                                    Rect::from_min_size(t.pos, t.galley.size()),
                                )),
                                _ => None,
                            })
                            .collect();
                        let context = format!("{look:?} {mode:?} {lang:?} width {width}");
                        let find = |label: &str| -> Rect {
                            texts
                                .iter()
                                .find(|(text, _)| text == label)
                                .map(|(_, rect)| *rect)
                                .unwrap_or_else(|| {
                                    panic!(
                                        "{context}: missing label '{label}'; got {:?}",
                                        texts.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>()
                                    )
                                })
                        };
                        let (title, aptitudes, stats, track, distance, style, base, growth) =
                            match lang {
                                crate::lang::Lang::En => (
                                    "Track, aptitudes & stats",
                                    "Aptitudes",
                                    "Stats",
                                    "Track",
                                    "Distance",
                                    "Style",
                                    "Base",
                                    "Growth",
                                ),
                                crate::lang::Lang::Vi => (
                                    "Đường đua, aptitude & chỉ số",
                                    "Aptitude",
                                    "Chỉ số",
                                    "Đường đua",
                                    "Cự ly",
                                    "Style",
                                    "Gốc",
                                    "Tăng trưởng",
                                ),
                            };
                        find(title);
                        find(aptitudes);
                        find(stats);
                        find(track);
                        find(distance);
                        find(style);
                        find(base);
                        find(growth);
                        for label in [
                            "Turf", "Dirt", "Sprint", "Mile", "Medium", "Long", "Front", "Pace",
                            "Late", "End", "Speed", "Stamina", "Power", "Guts", "Wit",
                        ] {
                            find(label);
                        }
                        if lang == crate::lang::Lang::Vi {
                            assert!(
                                texts.iter().all(|(text, _)| text != "Bản nhạc"),
                                "{context}: aptitude Track must not use the music translation"
                            );
                        }
                        let y = |label: &str| find(label).center().y;
                        assert!(
                            y(track) < y(distance) && y(distance) < y(style),
                            "{context}"
                        );
                        assert!((y(track) - y("Turf")).abs() < 18.0, "{context}: Track row");
                        assert!(
                            (y(distance) - y("Sprint")).abs() < 18.0,
                            "{context}: Distance row"
                        );
                        assert!((y(style) - y("Front")).abs() < 18.0, "{context}: Style row");
                        for (group, cells) in [
                            ("Track", &["Turf", "Dirt"][..]),
                            ("Distance", &["Sprint", "Mile", "Medium", "Long"][..]),
                            ("Style", &["Front", "Pace", "Late", "End"][..]),
                        ] {
                            let y0 = y(cells[0]);
                            for cell in cells {
                                assert!(
                                    (y(cell) - y0).abs() < 2.0,
                                    "{context}: {group} cells should share a row: {cell}"
                                );
                            }
                        }
                        let apt_rect = find(aptitudes);
                        let stats_rect = find(stats);
                        if width >= 720.0 {
                            assert!(
                                (apt_rect.center().y - stats_rect.center().y).abs() < 4.0,
                                "{context}: sub-cards should sit side-by-side"
                            );
                            assert!(
                                stats_rect.min.x > apt_rect.max.x,
                                "{context}: Stats card should sit right of Aptitudes"
                            );
                        } else {
                            assert!(
                                stats_rect.min.y > y(style) + 10.0,
                                "{context}: Stats card should stack below Aptitudes"
                            );
                            assert!(
                                (stats_rect.min.x - apt_rect.min.x).abs() < 2.0,
                                "{context}: stacked cards should share the left edge"
                            );
                        }
                        let framed = out
                            .shapes
                            .iter()
                            .filter(|s| {
                                matches!(
                                    &s.shape,
                                    egui::Shape::Rect(r)
                                        if r.corner_radius == CornerRadius::same(10)
                                            && r.stroke.width > 0.0
                                )
                            })
                            .count();
                        assert!(
                            framed >= 2,
                            "{context}: expected two bordered sub-cards, got {framed}"
                        );
                        let raised = out
                            .shapes
                            .iter()
                            .filter(|s| {
                                matches!(
                                    &s.shape,
                                    egui::Shape::Rect(r)
                                        if r.corner_radius == CornerRadius::same(6)
                                            && r.fill == p.raised
                                )
                            })
                            .count();
                        assert!(
                            raised >= 1,
                            "{context}: expected a raised stats header strip, got {raised}"
                        );
                        for i in 0..texts.len() {
                            for j in i + 1..texts.len() {
                                let a = texts[i].1.shrink(0.5);
                                let b = texts[j].1.shrink(0.5);
                                assert!(
                                    !a.intersects(b),
                                    "{context}: overlapping text '{}' {:?} and '{}' {:?}",
                                    texts[i].0,
                                    texts[i].1,
                                    texts[j].0,
                                    texts[j].1
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    fn run_modal_frames(
        ctx: &egui::Context,
        size: egui::Vec2,
        mut draw: impl FnMut(),
    ) -> egui::FullOutput {
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        let mut warm = ctx.run_ui(input(), |_| draw());
        warm.textures_delta.clear();
        let mut out = ctx.run_ui(input(), |_| draw());
        out.textures_delta.clear();
        out
    }

    fn modal_render_metrics(
        out: &egui::FullOutput,
        screen: Rect,
        title: &str,
        close: &str,
    ) -> (f32, Rect) {
        let mut title_rect = None;
        let mut close_rect = None;
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for clipped in &out.shapes {
            let rect = match &clipped.shape {
                egui::Shape::Text(text) => {
                    let r = Rect::from_min_size(text.pos, text.galley.size());
                    if text.galley.text() == title {
                        title_rect = Some(r);
                    }
                    if text.galley.text() == close {
                        close_rect = Some(r);
                    }
                    r
                }
                egui::Shape::Rect(rect_shape) => rect_shape.rect,
                _ => continue,
            };
            // The full-window backdrop is expected; only the modal itself must stay inside.
            if rect.width() >= screen.width() - 0.5 && rect.height() >= screen.height() - 0.5 {
                continue;
            }
            // Horizontal bounds use the unclipped shape so content wider than the modal or its
            // scroll viewport is still caught.
            min_x = min_x.min(rect.min.x);
            max_x = max_x.max(rect.max.x);
            // Vertical bounds only count what the scroll viewport actually shows.
            let visible = rect.intersect(clipped.clip_rect);
            if visible.width() > 0.0 && visible.height() > 0.0 {
                min_y = min_y.min(visible.min.y);
                max_y = max_y.max(visible.max.y);
            }
        }
        let title_rect = title_rect.expect("modal title was not painted");
        let close_rect = close_rect.expect("modal close button was not painted");
        let width = close_rect.right() - title_rect.left();
        let bounds = Rect::from_min_max(pos2(min_x, min_y), pos2(max_x, max_y));
        (width, bounds)
    }

    #[test]
    fn detail_modal_size_scales_caps_and_fits_supported_viewports() {
        let viewport = |w: f32, h: f32| Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h));

        let large = viewport(1920.0, 1080.0);
        let card = detail_modal_size(large, CARD_MODAL_MIN_W, BASE_CARD_MODAL_MAX_W);
        let uma = detail_modal_size(large, UMA_MODAL_MIN_W, BASE_UMA_MODAL_MAX_W);
        assert!((card.x - 1568.0).abs() < 0.01, "card width: {}", card.x);
        assert!((uma.x - 1728.0).abs() < 0.01, "uma width: {}", uma.x);

        let medium = viewport(1400.0, 900.0);
        let card_mid = detail_modal_size(medium, CARD_MODAL_MIN_W, BASE_CARD_MODAL_MAX_W);
        let uma_mid = detail_modal_size(medium, UMA_MODAL_MIN_W, BASE_UMA_MODAL_MAX_W);
        let expected_mid = 1400.0 - DETAIL_MODAL_MARGIN_X - MODAL_FRAME_CHROME_X;
        assert!((card_mid.x - expected_mid).abs() < 0.01);
        assert!((uma_mid.x - expected_mid).abs() < 0.01);
        assert!(card_mid.x / BASE_CARD_MODAL_MAX_W > 1.36);
        assert!(uma_mid.x > BASE_UMA_MODAL_MAX_W);
        assert!(card_mid.y < medium.height() && uma_mid.y < medium.height());

        let compact = viewport(960.0, 700.0);
        let card_small = detail_modal_size(compact, CARD_MODAL_MIN_W, BASE_CARD_MODAL_MAX_W);
        let uma_small = detail_modal_size(compact, UMA_MODAL_MIN_W, BASE_UMA_MODAL_MAX_W);
        assert!(card_small.x <= compact.width() && card_small.y <= compact.height());
        assert!(uma_small.x <= compact.width() && uma_small.y <= compact.height());
        assert!(
            (card_small.x - (960.0 - DETAIL_MODAL_MARGIN_X - MODAL_FRAME_CHROME_X)).abs() < 0.01
        );

        let wide_portrait = uma_portrait_size(BASE_UMA_MODAL_MAX_W * DETAIL_MODAL_SCALE);
        assert!((wide_portrait.x - UMA_PORTRAIT_BASE_W * UMA_PORTRAIT_MAX_SCALE).abs() < 0.01);
        assert!((wide_portrait.y - UMA_PORTRAIT_BASE_H * UMA_PORTRAIT_MAX_SCALE).abs() < 0.01);
        let narrow_portrait = uma_portrait_size(960.0);
        assert!((narrow_portrait.x - UMA_PORTRAIT_BASE_W).abs() < 0.01);
    }

    #[test]
    fn uma_detail_modal_geometry_enlarges_vertically_and_fits_viewports() {
        let viewport = |w: f32, h: f32| Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h));
        for (w, h) in [(1920.0f32, 1080.0f32), (1400.0, 900.0), (960.0, 700.0)] {
            let content = viewport(w, h);
            let geo = uma_detail_modal_geometry(content);
            assert!(
                geo.height >= UMA_MODAL_PREV_EFFECTIVE_H * UMA_MODAL_HEIGHT_SCALE - 0.01,
                "{w}x{h}: modal height {} should be at least +55% over {}",
                geo.height,
                UMA_MODAL_PREV_EFFECTIVE_H
            );
            assert!(
                geo.width <= (w - DETAIL_MODAL_MARGIN_X).max(DETAIL_MODAL_MIN_FIT_W),
                "{w}x{h}: modal width {} overflows",
                geo.width
            );
            assert!(
                geo.height <= h,
                "{w}x{h}: modal height {} overflows",
                geo.height
            );
            assert!(geo.scroll_h >= DETAIL_MODAL_MIN_SCROLL_H);
            assert!(geo.scroll_h <= geo.height);
        }
        for (w, h) in [(800.0f32, 600.0f32), (700.0, 480.0), (640.0, 420.0)] {
            let geo = uma_detail_modal_geometry(viewport(w, h));
            assert!(
                geo.width <= w,
                "{w}x{h}: modal width {} overflows",
                geo.width
            );
            assert!(
                geo.height <= h,
                "{w}x{h}: modal height {} overflows",
                geo.height
            );
            assert!(geo.scroll_h <= geo.height);
        }
    }

    fn painted_text_rect(out: &egui::FullOutput, text: &str) -> Option<Rect> {
        out.shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(t) if t.galley.text() == text => {
                Some(Rect::from_min_size(t.pos, t.galley.size()))
            }
            _ => None,
        })
    }

    #[test]
    fn detail_modals_render_at_scaled_widths_without_overflow() {
        let _lang = ResetLang;
        crate::lang::set(crate::lang::Lang::En);
        let viewports = [(1920.0f32, 1080.0f32), (1400.0, 900.0), (960.0, 700.0)];

        for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
            for (vw, vh) in viewports {
                let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(vw, vh));

                let mut app = App::for_tests();
                let card_id = 9_999_997;
                let card = GalleryCard {
                    key: GalleryCardKey {
                        source: GallerySource::KnowledgeGlobal,
                        id: card_id,
                    },
                    id: card_id,
                    uma: "Test Uma".into(),
                    title: "Test card".into(),
                    rarity: "SSR".into(),
                    kind: "Speed".into(),
                    release: "2025-01-01".into(),
                    hints: String::new(),
                    skill_items: Vec::new(),
                    owned_lb: None,
                    source: GallerySource::KnowledgeGlobal,
                };
                app.gallery.selected = Some(card.key);
                let ctx = egui::Context::default();
                crate::theme::install(&ctx, mode);
                let draw_ctx = ctx.clone();
                let cards = [card];
                let list = [0usize];
                let out = run_modal_frames(&ctx, vec2(vw, vh), || {
                    app.gallery_preview_modal(&draw_ctx, &cards, &list, None);
                });
                let (width, bounds) =
                    modal_render_metrics(&out, screen, t!("Card preview"), "✖ Close");
                let expected = detail_modal_size(screen, CARD_MODAL_MIN_W, BASE_CARD_MODAL_MAX_W).x;
                assert!(
                    (width - expected).abs() <= 24.0,
                    "card modal {mode:?} {vw}x{vh}: painted width {width} vs {expected}"
                );
                assert!(
                    bounds.min.x >= -1.0
                        && bounds.min.y >= -1.0
                        && bounds.max.x <= vw + 1.0
                        && bounds.max.y <= vh + 1.0,
                    "card modal {mode:?} {vw}x{vh}: overflowed viewport: {bounds:?}"
                );

                let uma = detail_test_uma();
                let uma_id = uma.id;
                let mut app = App::for_tests();
                app.kb.umas.insert(uma_id, uma.clone());
                app.select_uma(uma_id);
                let styles_b = styles_at_least_b(&uma);
                let (inf_surface, inf_distance, inf_style) = infer_best_goal_for_uma(&app.kb, &uma);
                let eff_style = app
                    .gallery
                    .deck_style
                    .filter(|s| grade_rank(uma.aptitude.style(*s)) >= 6)
                    .unwrap_or_else(|| {
                        if styles_b.iter().any(|(s, _)| *s == inf_style) {
                            inf_style
                        } else {
                            styles_b.first().map(|(s, _)| *s).unwrap_or(inf_style)
                        }
                    });
                let eff_surface = app.gallery.deck_surface.unwrap_or(inf_surface);
                let eff_distance = app.gallery.deck_distance.unwrap_or(inf_distance);
                let rec_key = app.deck_rec_key(uma_id, eff_style, eff_surface, eff_distance);
                // Pre-populate the cache so the modal does not spawn recommendation workers here.
                app.gallery.deck_cache.insert(rec_key, Vec::new());
                let ctx = egui::Context::default();
                crate::theme::install(&ctx, mode);
                let draw_ctx = ctx.clone();
                let list = [uma_id];
                let out = run_modal_frames(&ctx, vec2(vw, vh), || {
                    app.uma_detail_modal(&draw_ctx, &list);
                });
                let title = format!("{} [{}]", uma.name, uma.outfit);
                let (width, bounds) = modal_render_metrics(&out, screen, &title, "✖ Close");
                let expected = detail_modal_size(screen, UMA_MODAL_MIN_W, BASE_UMA_MODAL_MAX_W).x;
                assert!(
                    (width - expected).abs() <= 24.0,
                    "uma modal {mode:?} {vw}x{vh}: painted width {width} vs {expected}"
                );
                assert!(
                    bounds.min.x >= -1.0
                        && bounds.min.y >= -1.0
                        && bounds.max.x <= vw + 1.0
                        && bounds.max.y <= vh + 1.0,
                    "uma modal {mode:?} {vw}x{vh}: overflowed viewport: {bounds:?}"
                );
                if vw >= 1400.0 {
                    assert!(
                        bounds.height() >= 600.0,
                        "uma modal {mode:?} {vw}x{vh}: height {} should be enlarged vertically",
                        bounds.height()
                    );
                }
                if expected >= UMA_MODAL_WIDE_W {
                    let profile = painted_text_rect(&out, t!("Profile")).unwrap_or_else(|| {
                        panic!("uma modal {mode:?} {vw}x{vh}: missing Profile card heading")
                    });
                    let story = painted_text_rect(&out, t!("Story & lore")).unwrap_or_else(|| {
                        panic!("uma modal {mode:?} {vw}x{vh}: missing Story & lore heading")
                    });
                    assert!(
                        story.min.x > profile.max.x,
                        "uma modal {mode:?} {vw}x{vh}: Story & lore should render right of Profile: {story:?} vs {profile:?}"
                    );
                    let tall_out = if vh >= 1080.0 {
                        out
                    } else {
                        run_modal_frames(&ctx, vec2(vw, 1800.0), || {
                            app.uma_detail_modal(&draw_ctx, &list);
                        })
                    };
                    let skills = painted_text_rect(&tall_out, t!("Skills")).unwrap_or_else(|| {
                        panic!("uma modal {mode:?} {vw}x{vh}: missing Skills card heading")
                    });
                    let career = painted_text_rect(&tall_out, t!("Career objectives & events"))
                        .unwrap_or_else(|| {
                            panic!(
                                "uma modal {mode:?} {vw}x{vh}: missing Career objectives & events heading"
                            )
                        });
                    assert!(
                        career.min.x > skills.max.x,
                        "uma modal {mode:?} {vw}x{vh}: Career card should render right of Skills: {career:?} vs {skills:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn inheritance_is_manual_trigger_only_and_renders_in_both_languages() {
        let _lang = ResetLang;
        let uma = detail_test_uma();
        let uma_id = uma.id;
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            crate::lang::set(lang);
            let mut app = App::for_tests();
            app.kb.umas.insert(uma_id, uma.clone());
            app.select_uma(uma_id);
            let styles_b = styles_at_least_b(&uma);
            let (inf_surface, inf_distance, inf_style) = infer_best_goal_for_uma(&app.kb, &uma);
            let eff_style = app
                .gallery
                .deck_style
                .filter(|s| grade_rank(uma.aptitude.style(*s)) >= 6)
                .unwrap_or_else(|| {
                    if styles_b.iter().any(|(s, _)| *s == inf_style) {
                        inf_style
                    } else {
                        styles_b.first().map(|(s, _)| *s).unwrap_or(inf_style)
                    }
                });
            let eff_surface = app.gallery.deck_surface.unwrap_or(inf_surface);
            let eff_distance = app.gallery.deck_distance.unwrap_or(inf_distance);
            let rec_key = app.deck_rec_key(uma_id, eff_style, eff_surface, eff_distance);
            let card_id = app.kb.cards.keys().next().copied().unwrap_or(1);
            app.gallery.deck_cache.insert(
                rec_key,
                vec![DeckSetVisual {
                    title: "Test deck".into(),
                    uma_id,
                    style: eff_style,
                    surface: eff_surface,
                    distance: eff_distance,
                    scenario: String::new(),
                    inferred_goal: false,
                    cards: vec![crate::agent::DeckSlotVisual {
                        id: card_id,
                        lb: 4,
                        level: 50,
                        owned: true,
                        role_reason: String::new(),
                        ..Default::default()
                    }],
                    friend: None,
                    expected_stats: None,
                    expected_sp: None,
                    claim_basis: String::new(),
                    ..Default::default()
                }],
            );
            app.gallery.master_attempted.clear();
            app.gallery.umamoe_attempted = true;

            let ctx = egui::Context::default();
            crate::theme::install(&ctx, crate::theme::Mode::Dark);
            let draw_ctx = ctx.clone();
            let list = [uma_id];
            let out = run_modal_frames(&ctx, vec2(1400.0, 6000.0), || {
                app.uma_detail_modal(&draw_ctx, &list);
            });
            assert!(
                app.gallery.inherit_rx.is_none(),
                "{lang:?}: opening the modal must not start an inheritance fetch"
            );
            assert!(
                !app.gallery.inherit_busy,
                "{lang:?}: opening the modal must leave inheritance idle"
            );
            let expected = t!("🔄 Fetch Inheritance (Local + uma.moe)");
            let painted = out.shapes.iter().any(|clipped| {
                matches!(
                    &clipped.shape,
                    egui::Shape::Text(text) if text.galley.text() == expected
                )
            });
            assert!(
                painted,
                "{lang:?}: manual inheritance trigger button was not painted"
            );
        }
    }

    #[test]
    fn deep_deck_analysis_panel_renders_in_both_languages_and_themes() {
        let _lang = ResetLang;
        let uma = detail_test_uma();
        let uma_id = uma.id;
        let verdict = "Strong front-loaded speed deck";
        let strength = "Three Speed cards";
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            crate::lang::set(lang);
            for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
                let mut app = App::for_tests();
                app.kb.umas.insert(uma_id, uma.clone());
                app.select_uma(uma_id);
                let styles_b = styles_at_least_b(&uma);
                let (inf_surface, inf_distance, inf_style) = infer_best_goal_for_uma(&app.kb, &uma);
                let eff_style = app
                    .gallery
                    .deck_style
                    .filter(|s| grade_rank(uma.aptitude.style(*s)) >= 6)
                    .unwrap_or_else(|| {
                        if styles_b.iter().any(|(s, _)| *s == inf_style) {
                            inf_style
                        } else {
                            styles_b.first().map(|(s, _)| *s).unwrap_or(inf_style)
                        }
                    });
                let eff_surface = app.gallery.deck_surface.unwrap_or(inf_surface);
                let eff_distance = app.gallery.deck_distance.unwrap_or(inf_distance);
                let rec_key = app.deck_rec_key(uma_id, eff_style, eff_surface, eff_distance);
                let card_id = app.kb.cards.keys().next().copied().unwrap_or(1);
                app.gallery.deck_cache.insert(
                    rec_key,
                    vec![DeckSetVisual {
                        title: "Deep deck".into(),
                        uma_id,
                        style: eff_style,
                        surface: eff_surface,
                        distance: eff_distance,
                        scenario: "URA Finale".into(),
                        inferred_goal: false,
                        cards: vec![crate::agent::DeckSlotVisual {
                            id: card_id,
                            lb: 4,
                            level: 50,
                            owned: true,
                            role_reason: "Speed filler".into(),
                            stat_summary: "Speed +42".into(),
                            skill_summary: "Corner Acceleration".into(),
                            card_score: Some(91.0),
                            is_scenario_core: false,
                        }],
                        friend: None,
                        expected_stats: Some([1200.0, 800.0, 900.0, 500.0, 1000.0]),
                        expected_sp: Some(2100.0),
                        claim_basis: "data + simulation".into(),
                        engine_label: "AI Deep Analysis · Test provider".into(),
                        is_ai: true,
                        ai_notice: Some("AI review unavailable; local analysis used.".into()),
                        synergy_verdict: verdict.into(),
                        strengths: vec![strength.into()],
                        warnings: vec!["Low Stamina".into()],
                        top_skills: vec!["Corner Acceleration".into()],
                        deck_score: Some(87.5),
                    }],
                );
                app.gallery.master_attempted.clear();
                app.gallery.umamoe_attempted = true;

                let ctx = egui::Context::default();
                crate::theme::install(&ctx, mode);
                let draw_ctx = ctx.clone();
                let list = [uma_id];
                // A viewport tall enough that the whole modal, Band 4 included, is on screen.
                let out = run_modal_frames(&ctx, vec2(1800.0, 6000.0), || {
                    app.uma_detail_modal(&draw_ctx, &list);
                });
                let context = format!("{lang:?} {mode:?}");
                assert!(
                    app.gallery.deck_rx.is_none() && app.gallery.deck_busy.is_none(),
                    "{context}: a cached deep analysis must not start a worker"
                );
                assert!(
                    painted_text_rect(&out, t!("Deep analysis & 6-card synergy")).is_some(),
                    "{context}: deep analysis heading was not painted"
                );
                assert!(
                    painted_text_rect(&out, verdict).is_some(),
                    "{context}: synergy verdict was not painted"
                );
                assert!(
                    painted_text_rect(&out, &tf!("✅ {}", strength)).is_some(),
                    "{context}: strength line was not painted"
                );
            }
        }
    }

    #[test]
    fn populated_detail_modal_stays_inside_viewport_in_both_languages_and_themes() {
        let _lang = ResetLang;
        let uma = detail_test_uma();
        let uma_id = uma.id;
        let long_notice = "Phân tích AI không khả dụng; dùng phân tích sâu cục bộ: mô hình đã cấu hình trả về câu trả lời rỗng sau các token suy nghĩ, nên bộ thẻ được xác minh lại bằng 160 lượt mô phỏng tất định — Stamina vẫn thấp hơn mục tiêu Grand Concert và các skill Wit cần được lược bớt cho bản build cuối.";
        let long_verdict = "Bộ thẻ Speed-Wit cân bằng với 2 Speed, 2 Power và 1 Wit: Stamina đạt ngưỡng full spurt nhờ hỗ trợ từ mục tiêu scenario, nhưng ba hint chồng chéo ở đoạn cuối đưa ra cảnh báo về hiệu quả SP biên.";
        let long_strength = "Ba thẻ Speed cộng dồn Race Bonus và mở đủ skill Corner Acceleration cho đoạn nước rút cuối.";
        let long_warning = "Stamina chỉ vừa đủ cho course 2400 m và không có dư địa cho debuff từ đối thủ mạnh.";
        let long_engine = "AI Deep Analysis · Google Gemini gemini-3.8-flash (extended thinking)";
        let long_audit = "Speed +12 · Power +10 · Wit +5 at MLB with link bonus across all three training types";
        let long_skills =
            "Corner Acceleration, Straightaway Spurt, Focus, Groundwork, Professor of Curvature";
        let long_role = "Primary Speed anchor for the build, stacking Race Bonus and delivering a strong late-race acceleration hint for the final corner.";
        let long_title = "Speed-Wit balanced set with maximum Race Bonus coverage across all scenarios";
        let long_spark = "Blue spark (stat): Speed +3% and Stamina +2% plus White spark: Corner Acceleration";
        let long_reason = "High affinity pair with matching Speed and Stamina stat sparks, owned and trained in the same scenario.";
        let long_summary = "Cặp cha mẹ có độ tương hợp cao, cùng sở hữu Speed spark và Stamina spark, phù hợp cho bản build Front Runner cự ly trung bình trên Grand Concert.";
        let viewports = [
            (1920.0f32, 1080.0f32),
            (1919.0, 753.0),
            (1400.0, 900.0),
            (960.0, 700.0),
        ];
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            crate::lang::set(lang);
            for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
                for (vw, vh) in viewports {
                    for set_count in [1usize, 3] {
                        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(vw, vh));
                        let mut app = App::for_tests();
                        app.kb.umas.insert(uma_id, uma.clone());
                        app.select_uma(uma_id);
                        app.gallery.deck_set_count = set_count;
                        let styles_b = styles_at_least_b(&uma);
                        let (inf_surface, inf_distance, inf_style) =
                            infer_best_goal_for_uma(&app.kb, &uma);
                        let eff_style = app
                            .gallery
                            .deck_style
                            .filter(|s| grade_rank(uma.aptitude.style(*s)) >= 6)
                            .unwrap_or_else(|| {
                                if styles_b.iter().any(|(s, _)| *s == inf_style) {
                                    inf_style
                                } else {
                                    styles_b.first().map(|(s, _)| *s).unwrap_or(inf_style)
                                }
                            });
                        let eff_surface = app.gallery.deck_surface.unwrap_or(inf_surface);
                        let eff_distance = app.gallery.deck_distance.unwrap_or(inf_distance);
                        let card_ids: Vec<u32> =
                            app.kb.cards.keys().copied().take(6).collect();
                        assert!(card_ids.len() >= 6, "test knowledge needs six support cards");
                        let build_set = |index: usize| DeckSetVisual {
                            title: format!("{long_title} #{index}"),
                            uma_id,
                            style: eff_style,
                            surface: eff_surface,
                            distance: eff_distance,
                            scenario: "Grand Concert".into(),
                            inferred_goal: false,
                            cards: (0..5)
                                .map(|slot| crate::agent::DeckSlotVisual {
                                    id: card_ids[slot],
                                    lb: 4,
                                    level: 50,
                                    owned: true,
                                    role_reason: long_role.into(),
                                    stat_summary: long_audit.into(),
                                    skill_summary: long_skills.into(),
                                    card_score: Some(90.0 - slot as f32),
                                    is_scenario_core: false,
                                })
                                .collect(),
                            friend: Some(crate::agent::DeckSlotVisual {
                                id: card_ids[5],
                                lb: 4,
                                level: 50,
                                owned: false,
                                role_reason: long_role.into(),
                                stat_summary: long_audit.into(),
                                skill_summary: long_skills.into(),
                                card_score: Some(95.0),
                                is_scenario_core: false,
                            }),
                            expected_stats: Some([1200.0, 800.0, 900.0, 500.0, 1000.0]),
                            expected_sp: Some(2100.0),
                            claim_basis: "data + simulation".into(),
                            engine_label: long_engine.into(),
                            is_ai: true,
                            ai_notice: Some(long_notice.into()),
                            synergy_verdict: long_verdict.into(),
                            strengths: vec![long_strength.into(), long_strength.into()],
                            warnings: vec![long_warning.into(), long_warning.into()],
                            top_skills: vec![
                                "Corner Acceleration".into(),
                                "Straightaway Spurt".into(),
                                "Focus".into(),
                            ],
                            deck_score: Some(87.5),
                        };
                        let sets: Vec<DeckSetVisual> = (0..set_count).map(build_set).collect();
                        let active_ids: Vec<u32> = sets[0]
                            .cards
                            .iter()
                            .map(|slot| slot.id)
                            .chain(sets[0].friend.iter().map(|slot| slot.id))
                            .collect();
                        let rec_key = app.deck_rec_key(
                            uma_id,
                            eff_style,
                            eff_surface,
                            eff_distance,
                        );
                        app.gallery.deck_cache.insert(rec_key, sets);
                        let inherit_key = app.inheritance_key_for(
                            uma_id,
                            eff_style,
                            eff_surface,
                            eff_distance,
                            &active_ids,
                        );
                        let trainer = BorrowableTrainer {
                            account_id: "123456789012".into(),
                            trainer_name: "A Long Trainer Name For Borrow Testing".into(),
                            follower_num: Some(123),
                            main_parent_id: 1,
                            white_count: 12,
                            win_count: 3,
                            affinity_score: Some(88),
                            source: BorrowSource::UmaMoe,
                        };
                        let build_pick = |index: usize| LegacyPick {
                            uma_id,
                            chara_id: 9999,
                            name: "A Very Long Umamusume Parent Name For Overflow Tests".into(),
                            outfit: "An Equally Long Outfit Name [Festival Edition]".into(),
                            affinity_score: 88,
                            affinity_symbol: "◎",
                            inherited_unique: None,
                            sparks: vec![long_spark.into(), long_spark.into()],
                            owned: true,
                            saved: index == 0,
                            reason: long_reason.into(),
                            borrow_trainers: vec![trainer.clone()],
                        };
                        app.gallery.inherit_cache.insert(
                            inherit_key,
                            InheritanceResult {
                                parents: vec![build_pick(0), build_pick(1)],
                                pair_affinity_score: 88,
                                pair_affinity_symbol: "◎",
                                engine: InheritanceEngine::Ai {
                                    provider: "Google Gemini".into(),
                                    model: "gemini-3.8-flash".into(),
                                },
                                data_sources: vec!["uma.moe".into()],
                                summary: long_summary.into(),
                                spark_plan: vec![long_spark.into()],
                                ai_notice: Some(long_notice.into()),
                                api_notice: None,
                            },
                        );
                        app.gallery.master_attempted.clear();
                        app.gallery.umamoe_attempted = true;

                        let ctx = egui::Context::default();
                        crate::theme::install(&ctx, mode);
                        let draw_ctx = ctx.clone();
                        let list = [uma_id];
                        let out = run_modal_frames(&ctx, vec2(vw, vh), || {
                            app.uma_detail_modal(&draw_ctx, &list);
                        });
                        let title = tf!("{} [{}]", uma.name, uma.outfit);
                        let close = t!("✖ Close");
                        let (width, bounds) = modal_render_metrics(&out, screen, &title, &close);
                        let expected =
                            detail_modal_size(screen, UMA_MODAL_MIN_W, BASE_UMA_MODAL_MAX_W).x;
                        let context = format!("{lang:?} {mode:?} {vw}x{vh} sets {set_count}");
                        assert!(
                            app.gallery.deck_rx.is_none() && app.gallery.deck_busy.is_none(),
                            "{context}: a cached deep analysis must not start a worker"
                        );
                        assert!(
                            (width - expected).abs() <= 24.0,
                            "{context}: painted width {width} vs {expected}"
                        );
                        assert!(
                            bounds.width() <= expected + MODAL_FRAME_CHROME_X + 2.0,
                            "{context}: content overflows the modal horizontally: {bounds:?}"
                        );
                        assert!(
                            bounds.min.x >= -1.0
                                && bounds.min.y >= -1.0
                                && bounds.max.x <= vw + 1.0
                                && bounds.max.y <= vh + 1.0,
                            "{context}: overflowed viewport: {bounds:?}"
                        );
                        let title_rect = painted_text_rect(&out, &title)
                            .unwrap_or_else(|| panic!("{context}: title was not painted"));
                        let close_rect = painted_text_rect(&out, &close)
                            .unwrap_or_else(|| panic!("{context}: close button was not painted"));
                        assert!(
                            title_rect.left() >= 0.0,
                            "{context}: title clipped on the left: {title_rect:?}"
                        );
                        assert!(
                            close_rect.right() <= vw,
                            "{context}: close button clipped on the right: {close_rect:?}"
                        );
                        let nav_right = out
                            .shapes
                            .iter()
                            .filter_map(|clipped| match &clipped.shape {
                                egui::Shape::Text(text) if text.galley.text() == "→" => {
                                    Some(
                                        Rect::from_min_size(text.pos, text.galley.size()).right(),
                                    )
                                }
                                _ => None,
                            })
                            .fold(0.0f32, f32::max);
                        assert!(
                            nav_right > 0.0 && nav_right <= vw,
                            "{context}: footer navigation clipped on the right: {nav_right} > {vw}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn deck_rec_key_tracks_language_and_ai_provider() {
        let _guard = ResetLang;
        crate::lang::set(crate::lang::Lang::En);
        let mut app = App::for_tests();
        app.gallery.deck_use_ai = true;
        app.ask.backend = crate::ask::Backend::GoogleApi;
        app.ask.google.model = "gemini-3.8-flash".into();
        app.ask.google.saved_key = crate::ai_security::SealedSecret::new(
            &crate::ai_security::SecretString::new(concat!("AIza", "-test-key-1234567890")),
        )
        .ok();
        let key = app.deck_rec_key(100601, Style::Pace, Surface::Turf, Distance::Medium);
        assert_eq!(
            key.ai_provider_sig
                .as_ref()
                .map(|(provider, _)| provider.as_str()),
            Some("Google Gemini")
        );

        crate::lang::set(crate::lang::Lang::Vi);
        let vi_key = app.deck_rec_key(100601, Style::Pace, Surface::Turf, Distance::Medium);
        assert_ne!(key, vi_key, "switching the UI language must invalidate the cache");
        assert_eq!(vi_key.lang, crate::lang::Lang::Vi);
        crate::lang::set(crate::lang::Lang::En);

        app.ask.google.model = "gemini-4-carbon".into();
        let model_key = app.deck_rec_key(100601, Style::Pace, Surface::Turf, Distance::Medium);
        assert_ne!(key, model_key, "switching the model must invalidate the cache");
        assert_ne!(
            key.ai_provider_sig, model_key.ai_provider_sig,
            "the detected model belongs in the provider signature"
        );

        app.ask.backend = crate::ask::Backend::Ollama;
        app.ask.ollama.base_url = "http://localhost:11434".into();
        app.ask.ollama.model = "qwen3:8b".into();
        let ollama_key = app.deck_rec_key(100601, Style::Pace, Surface::Turf, Distance::Medium);
        assert_ne!(
            model_key, ollama_key,
            "switching the provider must invalidate the cache"
        );
        assert_eq!(
            ollama_key
                .ai_provider_sig
                .as_ref()
                .map(|(provider, _)| provider.as_str()),
            Some("Ollama")
        );
    }

    #[test]
    fn support_effects_cells_keep_label_and_value_separated() {
        let _lang = ResetLang;
        let summary = DeckQuickSummary {
            type_counts: vec![("Speed".into(), 3), ("Wit".into(), 2)],
            card_count: 6,
            friend_label: " · friend LB4 Lv50".into(),
            effects: vec![
                (effect::FRIENDSHIP, "Friendship Bonus", 135),
                (effect::TRAINING, "Training Effectiveness", 60),
                (effect::MOOD, "Mood Effect", 120),
                (effect::SPECIALTY, "Specialty Priority", 345),
                (effect::RACE, "Race Bonus", 35),
                (effect::HINT_FREQ, "Hint Frequency", 140),
                (effect::HINT_LEVELS, "Hint Levels", 9),
                (effect::INIT_BOND, "Initial Friendship Gauge", 95),
                (effect::SKILL_POINTS, "Skill Point Bonus", 3),
                (effect::WIT_RECOVERY, "Wit Friendship Recovery", 5),
            ],
            stat_parts: vec!["Speed +4/+40".into(), "Wit +2/+20".into()],
            expected_stats: Some([1200.0, 800.0, 900.0, 500.0, 1000.0]),
            expected_sp: Some(2100.0),
            hint_fits: (8, 4, 2),
        };
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            crate::lang::set(lang);
            for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
                for (vw, vh) in [(1919.0f32, 753.0f32), (1400.0, 900.0), (960.0, 700.0)] {
                    let ctx = egui::Context::default();
                    crate::theme::install(&ctx, mode);
                    let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(vw, vh));
                    let modal_w =
                        detail_modal_size(screen, UMA_MODAL_MIN_W, BASE_UMA_MODAL_MAX_W).x;
                    let wide = modal_w >= 900.0;
                    let input = egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    };
                    let out = crate::ui_util::test_frame(&ctx, input, |ui| {
                        ui.set_width(modal_w);
                        uma_two_columns(
                            ui,
                            wide,
                            DECK_GRID_SINGLE_SHARE,
                            DECK_COLUMN_GAP,
                            |ui| {
                                // Verify zero spacing from the outer horizontal_top never leaks.
                                assert!(
                                    ui.spacing().item_spacing.x > 0.0,
                                    "left column spacing leaked as 0"
                                );
                                ui.label("Deck column");
                            },
                            |ui| {
                                assert!(
                                    ui.spacing().item_spacing.x > 0.0,
                                    "right column spacing leaked as 0"
                                );
                                modal_deck_summary_panel(ui, &summary);
                            },
                        );
                    });
                    let context = format!("{lang:?} {mode:?} {vw}x{vh}");
                    let tile_rects: Vec<Rect> = out
                        .shapes
                        .iter()
                        .filter_map(|s| match &s.shape {
                            egui::Shape::Rect(r)
                                if r.corner_radius == CornerRadius::same(6)
                                    && r.stroke.width == 0.0
                                    && r.rect.width() >= 40.0
                                    && r.rect.height() >= EFFECT_CELL_MIN_H - 0.5 =>
                            {
                                Some(r.rect)
                            }
                            _ => None,
                        })
                        .collect();
                    assert_eq!(
                        tile_rects.len(),
                        summary.effects.len(),
                        "{context}: expected {} effect tiles, got {}",
                        summary.effects.len(),
                        tile_rects.len()
                    );
                    let texts: Vec<(String, Rect)> = out
                        .shapes
                        .iter()
                        .filter_map(|s| match &s.shape {
                            egui::Shape::Text(t) => Some((
                                t.galley.text().to_string(),
                                Rect::from_min_size(t.pos, t.galley.size()),
                            )),
                            _ => None,
                        })
                        .collect();
                    for tile in &tile_rects {
                        let mut inside: Vec<&(String, Rect)> = texts
                            .iter()
                            .filter(|(_, r)| tile.contains(r.center()))
                            .collect();
                        inside.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
                        assert_eq!(
                            inside.len(),
                            2,
                            "{context}: tile {tile:?} should contain label + value, got {inside:?}"
                        );
                        let (label_text, label_rect) = inside[0];
                        let (val_text, val_rect) = inside[1];
                        assert!(
                            label_rect.right() + 6.0 <= val_rect.left(),
                            "{context}: '{label_text}' ({label_rect:?}) collides with '{val_text}' ({val_rect:?})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn recommended_decks_is_manual_trigger_only_and_renders_in_both_languages() {
        let _lang = ResetLang;
        let uma = detail_test_uma();
        let uma_id = uma.id;
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            crate::lang::set(lang);
            for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
                let mut app = App::for_tests();
                app.kb.umas.insert(uma_id, uma.clone());
                app.select_uma(uma_id);
                app.gallery.deck_use_ai = false;
                app.gallery.master_attempted.clear();
                app.gallery.umamoe_attempted = true;

                let ctx = egui::Context::default();
                crate::theme::install(&ctx, mode);
                let draw_ctx = ctx.clone();
                let list = [uma_id];
                let out = run_modal_frames(&ctx, vec2(1400.0, 6000.0), || {
                    app.uma_detail_modal(&draw_ctx, &list);
                });
                let context = format!("{lang:?} {mode:?}");
                assert!(
                    app.gallery.deck_rx.is_none() && app.gallery.deck_busy.is_none(),
                    "{context}: opening the modal must not start a deck recommendation worker"
                );
                assert!(
                    app.gallery.inherit_rx.is_none() && !app.gallery.inherit_busy,
                    "{context}: opening the modal must leave inheritance idle"
                );
                let deck_cta = t!("🔄 Recommend decks (Local Deep)");
                let deck_rect = painted_text_rect(&out, deck_cta)
                    .unwrap_or_else(|| panic!("{context}: manual deck CTA was not painted"));
                let inherit_cta = t!("🔄 Fetch Inheritance (Local + uma.moe)");
                let inherit_rect = painted_text_rect(&out, inherit_cta).unwrap_or_else(|| {
                    panic!("{context}: manual inheritance CTA was not painted")
                });
                let button_fill = |center: egui::Pos2| {
                    out.shapes
                        .iter()
                        .rev()
                        .find_map(|clipped| match &clipped.shape {
                            egui::Shape::Rect(r)
                                if r.rect.contains(center) && r.rect.height() < 60.0 =>
                            {
                                Some(r.fill)
                            }
                            _ => None,
                        })
                };
                let deck_fill = button_fill(deck_rect.center());
                let inherit_fill = button_fill(inherit_rect.center());
                assert!(
                    deck_fill.is_some() && inherit_fill == deck_fill,
                    "{context}: inheritance CTA should be enabled without a loaded deck (deck fill {deck_fill:?} vs inherit fill {inherit_fill:?})"
                );
            }
        }
    }

    #[test]
    fn uma_source_selection_defaults_toggles_and_sanitizes() {
        let mut sel = UmaSourceSelection::default();
        assert!(sel.global_db);
        assert!(!sel.local_global);
        assert!(!sel.local_jp);
        assert!(!sel.uma_moe);

        assert_eq!(
            sel.toggle(UmaSourceKind::GlobalDb, true),
            Err("At least one source must stay enabled.")
        );
        assert_eq!(
            sel.toggle(UmaSourceKind::LocalGlobal, false),
            Err("Configure the local Global game folder in Settings → Game audio first.")
        );
        assert_eq!(
            sel.toggle(UmaSourceKind::LocalJp, false),
            Err("Configure the local JP game folder in Settings → Game audio first.")
        );

        assert_eq!(sel.toggle(UmaSourceKind::UmaMoe, true), Ok(true));
        assert!(sel.uma_moe);
        assert_eq!(sel.toggle(UmaSourceKind::GlobalDb, true), Ok(false));
        assert!(!sel.global_db);
        assert_eq!(
            sel.toggle(UmaSourceKind::UmaMoe, true),
            Err("At least one source must stay enabled.")
        );

        let all_off: UmaSourceSelection = serde_json::from_str(
            r#"{"global_db":false,"local_global":false,"local_jp":false,"uma_moe":false}"#,
        )
        .unwrap();
        assert_eq!(all_off.sanitized(), UmaSourceSelection::default());
        assert_eq!(
            serde_json::from_str::<UmaSourceSelection>("{}").unwrap(),
            UmaSourceSelection::default()
        );
    }

    #[test]
    fn uma_source_selection_filters_grid_and_updates_inheritance_key() {
        let mut app = App::for_tests();
        let uma_a = detail_test_uma();
        let mut uma_b = detail_test_uma();
        uma_b.id = 9_999_998;
        uma_b.chara_id = 9_998;
        uma_b.name = "Second Test Uma".into();
        let mut uma_c = detail_test_uma();
        uma_c.id = 9_999_997;
        uma_c.chara_id = 9_997;
        uma_c.name = "Third Test Uma".into();
        app.kb.umas.insert(uma_a.id, uma_a.clone());
        app.kb.umas.insert(uma_b.id, uma_b.clone());
        app.kb.umas.insert(uma_c.id, uma_c.clone());

        let mut global_bundle = MasterRegionBundle::default();
        global_bundle.profiles.insert(
            uma_a.chara_id as i32,
            MasterUmaProfile {
                chara_id: uma_a.chara_id as i32,
                ..Default::default()
            },
        );
        global_bundle
            .relations
            .pairs
            .insert((uma_a.chara_id as i32, uma_b.chara_id as i32), 20);
        app.gallery
            .master_regions
            .insert(gameaudio::GameRegion::Global, global_bundle);

        let mut jp_bundle = MasterRegionBundle::default();
        jp_bundle.profiles.insert(
            uma_b.chara_id as i32,
            MasterUmaProfile {
                chara_id: uma_b.chara_id as i32,
                ..Default::default()
            },
        );
        jp_bundle
            .relations
            .pairs
            .insert((uma_a.chara_id as i32, uma_b.chara_id as i32), 99);
        app.gallery
            .master_regions
            .insert(gameaudio::GameRegion::Jp, jp_bundle);

        let mut chars = HashMap::new();
        chars.insert(
            uma_c.chara_id,
            UmaMoeCharacter {
                chara_id: uma_c.chara_id,
                name: uma_c.name.clone(),
                bio: None,
                catchphrase: None,
                birthday: None,
                height_cm: None,
                weight: None,
                image_url: None,
            },
        );
        app.umamoe.snapshot = Some(UmaMoeSnapshot {
            characters: chars,
            affinity: HashMap::new(),
            factors: HashMap::new(),
            fetched_at: 0,
            version: "1".into(),
        });

        let all = [uma_a.id, uma_b.id, uma_c.id];
        app.gallery.uma_sources = UmaSourceSelection {
            global_db: false,
            local_global: true,
            local_jp: false,
            uma_moe: false,
        };
        assert_eq!(app.uma_filtered(&all), vec![uma_a.id]);
        let key_global = app.inheritance_key_for(
            uma_a.id,
            Style::Pace,
            Surface::Turf,
            Distance::Medium,
            &[],
        );

        app.gallery.uma_sources = UmaSourceSelection {
            global_db: false,
            local_global: false,
            local_jp: true,
            uma_moe: false,
        };
        assert_eq!(app.uma_filtered(&all), vec![uma_b.id]);

        app.gallery.uma_sources = UmaSourceSelection {
            global_db: false,
            local_global: false,
            local_jp: false,
            uma_moe: true,
        };
        assert_eq!(app.uma_filtered(&all), vec![uma_c.id]);
        let key_moe = app.inheritance_key_for(
            uma_a.id,
            Style::Pace,
            Surface::Turf,
            Distance::Medium,
            &[],
        );
        assert_ne!(key_global, key_moe);

        app.gallery.uma_sources = UmaSourceSelection {
            global_db: false,
            local_global: true,
            local_jp: true,
            uma_moe: false,
        };
        let (combined, labels) = app.enabled_master_relations();
        let combined = combined.expect("combined local relations");
        assert_eq!(
            combined
                .pairs
                .get(&(uma_a.chara_id as i32, uma_b.chara_id as i32)),
            Some(&20),
            "Global takes precedence over JP without double-counting"
        );
        assert_eq!(labels, vec!["Local Global master.mdb", "Local JP master.mdb"]);
    }

    #[test]
    fn deck_refine_panel_fits_en_vi_dark_light_without_overflow() {
        let _guard = ResetLang;
        let history = vec![
            crate::deck_advisor::DeckRefineMessage {
                role: crate::deck_advisor::RefineRole::User,
                text: "I have Kitasan Black 1LB, please borrow Kitasan MLB and add more Stamina for 3200m.".into(),
            },
            crate::deck_advisor::DeckRefineMessage {
                role: crate::deck_advisor::RefineRole::Assistant,
                text: "**Updated the deck** to swap in a Stamina SSR and kept Kitasan Black MLB in the Friend Borrow slot (*simulation* + opinion).\n\n- Expected Stamina increased\n- Friend Borrow unchanged".into(),
            },
        ];
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            crate::lang::set(lang);
            for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
                for expanded_mode in [false, true] {
                    for width in [340.0f32, 620.0, 960.0, 1280.0] {
                        let ctx = egui::Context::default();
                        crate::theme::install(&ctx, mode);
                        let mut input = String::new();
                        let mut send_out = None;
                        let mut cancel_out = false;
                        let mut undo_out = false;
                        let mut reset_out = false;
                        let mut open_settings = None;
                        let mut expanded = expanded_mode;
                        let mut copied_reply = None;
                        let mut md_cache = egui_commonmark::CommonMarkCache::default();
                        let out = ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(Rect::from_min_size(
                                    egui::Pos2::ZERO,
                                    vec2(width, 1000.0),
                                )),
                                ..Default::default()
                            },
                            |ui| {
                                egui::CentralPanel::default().show(ui, |ui| {
                                    draw_deck_refine_panel(
                                        ui,
                                        100101,
                                        &mut input,
                                        &history,
                                        true,
                                        true,
                                        Some("Google Gemini · gemini-helium"),
                                        Some("API error 400: sample diagnostic notice"),
                                        true,
                                        true,
                                        &mut send_out,
                                        &mut cancel_out,
                                        &mut undo_out,
                                        &mut reset_out,
                                        &mut open_settings,
                                        &mut expanded,
                                        &mut copied_reply,
                                        &mut md_cache,
                                        900.0,
                                    );
                                });
                            },
                        );
                        let max_x = out
                            .shapes
                            .iter()
                            .map(|clipped| clipped.shape.visual_bounding_rect().right())
                            .fold(0.0f32, f32::max);
                        assert!(
                            max_x <= width + 2.0,
                            "{lang:?} {mode:?} expanded={expanded_mode} w={width}: deck refine panel overflowed horizontally ({max_x} > {width})"
                        );
                        let copy_label = t!("📋 Copy");
                        let copy_right = out
                            .shapes
                            .iter()
                            .find_map(|clipped| match &clipped.shape {
                                egui::Shape::Text(text)
                                    if text.galley.text().contains(copy_label) =>
                                {
                                    Some(text.pos.x + text.galley.size().x)
                                }
                                _ => None,
                            });
                        assert!(
                            copy_right.is_some_and(|right| right >= width * 0.6),
                            "{lang:?} {mode:?} expanded={expanded_mode} w={width}: AI message bubble did not span the available width (copy button right = {copy_right:?})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn recommended_decks_and_inheritance_show_beta_badges_in_en_vi_dark_light() {
        let _guard = ResetLang;
        let uma = detail_test_uma();
        let uma_id = uma.id;
        let beta = t!("Beta");
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            crate::lang::set(lang);
            for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
                let mut app = App::for_tests();
                app.kb.umas.insert(uma_id, uma.clone());
                app.select_uma(uma_id);
                app.gallery.deck_use_ai = false;
                app.gallery.master_attempted.clear();
                app.gallery.umamoe_attempted = true;

                let ctx = egui::Context::default();
                crate::theme::install(&ctx, mode);
                let draw_ctx = ctx.clone();
                let list = [uma_id];
                let out = run_modal_frames(&ctx, vec2(1400.0, 6000.0), || {
                    app.uma_detail_modal(&draw_ctx, &list);
                });
                let context = format!("{lang:?} {mode:?}");
                let max_x = out
                    .shapes
                    .iter()
                    .map(|clipped| clipped.shape.visual_bounding_rect().right())
                    .fold(0.0f32, f32::max);
                assert!(
                    max_x <= 1402.0,
                    "{context}: Beta badges overflowed horizontally ({max_x} > 1400)"
                );
                for heading in [t!("Recommended decks (Aptitude ≥ B)"), t!("Inheritance")] {
                    let heading_rect = painted_text_rect(&out, heading)
                        .unwrap_or_else(|| panic!("{context}: '{heading}' was not painted"));
                    let badge_on_row = out.shapes.iter().any(|clipped| match &clipped.shape {
                        egui::Shape::Text(text) if text.galley.text() == beta => {
                            let r = Rect::from_min_size(text.pos, text.galley.size());
                            r.left() >= heading_rect.right()
                                && (r.center().y - heading_rect.center().y).abs() <= 14.0
                        }
                        _ => false,
                    });
                    assert!(
                        badge_on_row,
                        "{context}: '{heading}' is missing its Beta badge on the heading row"
                    );
                }
            }
        }
    }
}
