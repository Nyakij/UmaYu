//! Shared skill wording for every Collection view: natural effect breakdowns, compact summaries
//! and the activation-condition parser that turns the raw condition language into readable
//! Vietnamese or English prose.

use eframe::egui::{self, RichText};

use crate::knowledge::{Distance, Knowledge, SkillEffect, SkillInfo, Style, Surface};
use crate::sim::data::SimData;
use crate::theme::{pal, size};
use crate::ui_util::{badge, semibold};

/// Skill effects split into self benefits, rival debuffs and self drawbacks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SkillBreakdown {
    pub benefits: Vec<String>,
    pub rival_debuffs: Vec<String>,
    pub drawbacks: Vec<String>,
}

fn num_text(value: f64, decimals: usize) -> String {
    if decimals == 0 {
        return format!("{}", value.round() as i64);
    }
    let mut s = format!("{:.*}", decimals, value);
    while s.contains('.') && s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" { "0".to_string() } else { s }
}

fn signed_text(value: f64, decimals: usize) -> String {
    let text = num_text(value, decimals);
    if value > 0.0 && !text.starts_with('+') {
        format!("+{text}")
    } else {
        text
    }
}

fn stat_display_name(kind: &str) -> &str {
    match kind {
        "Speed Stat" => "Speed",
        "Stamina Stat" => "Stamina",
        "Power Stat" => "Power",
        "Guts Stat" => "Guts",
        "Intelligence Stat" => "Wit",
        other => other,
    }
}

fn rival_effect_flags(skill: &SkillInfo, sim_data: Option<&SimData>) -> Vec<bool> {
    let n = skill.effects.len();
    if let Some(def) = sim_data.and_then(|d| d.skills.get(&skill.id))
        && let Some(alt) = def.alternatives.first()
        && alt.effects.len() == n
    {
        return alt.effects.iter().map(|e| e.target != 1).collect();
    }
    let fallback =
        skill.grade >= 0 && (skill.category == "Debuff" || skill.summary.contains(" to "));
    vec![fallback; n]
}

fn effect_label(kind: &str) -> String {
    match kind {
        "Target Speed" => t!("Target Speed").to_string(),
        "Current Speed" => t!("Current Speed").to_string(),
        "Current Speed Surge" => t!("Current Speed Surge").to_string(),
        "Acceleration" => t!("Acceleration effect").to_string(),
        "Stamina Recovery" => t!("HP recovery").to_string(),
        "Lane Change Speed" => t!("Lane change speed").to_string(),
        "Field of View" => t!("Field of view").to_string(),
        "Start Reaction Time" => t!("Start reaction").to_string(),
        "Fixed Start Reaction Time" => t!("Start delay").to_string(),
        "Rushed Chance" => t!("Rushed chance").to_string(),
        "Rushed Duration" => t!("Rushed duration").to_string(),
        "Racing Carnival Bonus" => t!("Racing Carnival bonus").to_string(),
        "Activate Rare Skills" => t!("Rare skill activations").to_string(),
        "Avoid Being Surrounded" => t!("Avoid surrounded").to_string(),
        "All Stats Up" => t!("All stats").to_string(),
        "Runaway" => "Runaway".to_string(),
        other if other.ends_with(" Stat") => stat_display_name(other).to_string(),
        other => other.to_string(),
    }
}

fn classify_effect(
    effect: &SkillEffect,
    to_rival: bool,
    skill: &SkillInfo,
    out: &mut SkillBreakdown,
) {
    let v = effect.value;
    match effect.kind.as_str() {
        "Target Speed" => {
            if to_rival {
                if v < 0.0 {
                    out.rival_debuffs.push(tf!(
                        "Slows rivals' Target Speed by {} m/s",
                        num_text(v.abs(), 2)
                    ));
                } else {
                    out.drawbacks
                        .push(tf!("Raises rivals' Target Speed by {} m/s", num_text(v, 2)));
                }
            } else if v >= 0.0 {
                out.benefits
                    .push(tf!("Raises Target Speed by {} m/s", num_text(v, 2)));
            } else {
                out.drawbacks.push(tf!(
                    "Lowers own Target Speed by {} m/s",
                    num_text(v.abs(), 2)
                ));
            }
        }
        "Acceleration" => {
            if to_rival {
                if v < 0.0 {
                    out.rival_debuffs.push(tf!(
                        "Lowers rivals' Acceleration by {} m/s²",
                        num_text(v.abs(), 2)
                    ));
                } else {
                    out.drawbacks.push(tf!(
                        "Raises rivals' Acceleration by {} m/s²",
                        num_text(v, 2)
                    ));
                }
            } else if v >= 0.0 {
                out.benefits
                    .push(tf!("Raises Acceleration by {} m/s²", num_text(v, 2)));
            } else {
                out.drawbacks.push(tf!(
                    "Lowers own Acceleration by {} m/s²",
                    num_text(v.abs(), 2)
                ));
            }
        }
        "Stamina Recovery" => {
            let pct = num_text((v * 100.0 * 10.0).round() / 10.0, 1);
            let abs_pct = num_text((v.abs() * 100.0 * 10.0).round() / 10.0, 1);
            if to_rival {
                if v < 0.0 {
                    out.rival_debuffs
                        .push(tf!("Drains rivals' HP by {}%", abs_pct));
                } else {
                    out.drawbacks.push(tf!("Restores rivals' HP by {}%", pct));
                }
            } else if v >= 0.0 {
                out.benefits.push(tf!("Restores {}% HP", pct));
            } else {
                out.drawbacks.push(tf!("Drains own HP by {}%", abs_pct));
            }
        }
        "Speed Stat" | "Stamina Stat" | "Power Stat" | "Guts Stat" | "Intelligence Stat" => {
            let stat = stat_display_name(&effect.kind);
            if to_rival {
                if v < 0.0 {
                    out.rival_debuffs.push(tf!(
                        "Lowers rivals' {} by {}",
                        stat,
                        num_text(v.abs(), 0)
                    ));
                } else {
                    out.drawbacks
                        .push(tf!("Raises rivals' {} by {}", stat, num_text(v, 0)));
                }
            } else if v >= 0.0 {
                out.benefits
                    .push(tf!("Raises {} by {}", stat, num_text(v, 0)));
            } else {
                out.drawbacks
                    .push(tf!("Lowers own {} by {}", stat, num_text(v.abs(), 0)));
            }
        }
        "Current Speed" => {
            if to_rival {
                if v < 0.0 {
                    out.rival_debuffs.push(tf!(
                        "Lowers rivals' Current Speed by {} m/s",
                        num_text(v.abs(), 2)
                    ));
                } else {
                    out.drawbacks.push(tf!(
                        "Raises rivals' Current Speed by {} m/s",
                        num_text(v, 2)
                    ));
                }
            } else if v >= 0.0 {
                out.benefits
                    .push(tf!("Raises Current Speed by {} m/s", num_text(v, 2)));
            } else {
                out.drawbacks.push(tf!(
                    "Lowers own Current Speed by {} m/s",
                    num_text(v.abs(), 2)
                ));
            }
        }
        "Current Speed Surge" => {
            if to_rival {
                if v < 0.0 {
                    out.rival_debuffs.push(tf!(
                        "Lowers rivals' Current Speed Surge by {} m/s",
                        num_text(v.abs(), 2)
                    ));
                } else {
                    out.drawbacks.push(tf!(
                        "Raises rivals' Current Speed Surge by {} m/s",
                        num_text(v, 2)
                    ));
                }
            } else if v >= 0.0 {
                out.benefits
                    .push(tf!("Raises Current Speed Surge by {} m/s", num_text(v, 2)));
            } else {
                out.drawbacks.push(tf!(
                    "Lowers own Current Speed Surge by {} m/s",
                    num_text(v.abs(), 2)
                ));
            }
        }
        "Lane Change Speed" => {
            let pct = num_text((v * 100.0).abs(), 1);
            if to_rival {
                if v < 0.0 {
                    out.rival_debuffs
                        .push(tf!("Slows rivals' lane changes ({}%)", pct));
                } else {
                    out.drawbacks
                        .push(tf!("Speeds up rivals' lane changes (+{}%)", pct));
                }
            } else if v >= 0.0 {
                out.benefits.push(tf!("Faster lane changes (+{}%)", pct));
            } else {
                out.drawbacks.push(tf!("Slows own lane changes ({}%)", pct));
            }
        }
        "Field of View" => {
            let abs = num_text(v.abs(), 0);
            if to_rival {
                if v < 0.0 {
                    out.rival_debuffs
                        .push(tf!("Narrows rivals' vision (-{})", abs));
                } else {
                    out.drawbacks
                        .push(tf!("Widens rivals' field of view (+{})", abs));
                }
            } else if v >= 0.0 {
                out.benefits.push(tf!("Wider field of view (+{})", abs));
            } else {
                out.drawbacks
                    .push(tf!("Narrows own field of view (-{})", abs));
            }
        }
        "Start Reaction Time" => {
            let pct = (v - 1.0) * 100.0;
            if to_rival {
                if pct > 0.0 {
                    out.rival_debuffs
                        .push(tf!("Slows rivals' start reaction (+{}%)", num_text(pct, 0)));
                } else if pct < 0.0 {
                    out.drawbacks.push(tf!(
                        "Speeds up rivals' start reaction ({}%)",
                        signed_text(pct, 0)
                    ));
                }
            } else if pct < 0.0 {
                out.benefits
                    .push(tf!("Faster start reaction ({}%)", signed_text(pct, 0)));
            } else if pct > 0.0 {
                out.drawbacks
                    .push(tf!("Slower start reaction (+{}%)", num_text(pct, 0)));
            }
        }
        "Fixed Start Reaction Time" => {
            let secs = num_text(v.abs(), 3);
            if to_rival {
                if v > 0.0 {
                    out.rival_debuffs
                        .push(tf!("Delays rivals' start by +{} s", secs));
                } else if v < 0.0 {
                    out.drawbacks
                        .push(tf!("Reduces rivals' start delay ({} s)", secs));
                }
            } else if v > 0.0 {
                out.drawbacks.push(tf!("Fixes start delay (+{} s)", secs));
            } else if v < 0.0 {
                out.benefits.push(tf!("Shortens start delay ({} s)", secs));
            }
        }
        "Rushed Chance" => {
            if to_rival {
                if v > 0.0 {
                    out.rival_debuffs.push(tf!(
                        "Makes rivals more likely to rush (+{}%)",
                        num_text(v, 0)
                    ));
                } else if v < 0.0 {
                    out.drawbacks.push(tf!(
                        "Lowers rivals' Rushed chance by {}%",
                        num_text(v.abs(), 0)
                    ));
                }
            } else if v <= 0.0 {
                out.benefits
                    .push(tf!("Lowers Rushed chance by {}%", num_text(v.abs(), 0)));
            } else {
                out.drawbacks
                    .push(tf!("Raises Rushed chance by {}%", num_text(v, 0)));
            }
        }
        "Rushed Duration" => {
            let secs = num_text(v.abs(), 1);
            if to_rival {
                if v > 0.0 {
                    out.rival_debuffs
                        .push(tf!("Extends rivals' Rushed time by {} s", secs));
                } else if v < 0.0 {
                    out.drawbacks
                        .push(tf!("Shortens rivals' Rushed time by {} s", secs));
                }
            } else if v > 0.0 {
                out.drawbacks
                    .push(tf!("Extends own Rushed time by {} s", secs));
            } else if v < 0.0 {
                out.benefits
                    .push(tf!("Shortens own Rushed time by {} s", secs));
            }
        }
        "Racing Carnival Bonus" => {
            out.benefits
                .push(tf!("Racing Carnival bonus +{}", num_text(v, 0)));
        }
        "Activate Rare Skills" => {
            out.benefits
                .push(tf!("Activates {} rare skill(s)", num_text(v, 0)));
        }
        "Avoid Being Surrounded" => {
            out.benefits.push(tf!(
                "Easier to avoid being surrounded (+{})",
                num_text(v, 1)
            ));
        }
        "All Stats Up" => {
            out.benefits.push(tf!("All stats +{}", num_text(v, 0)));
        }
        "Runaway" => {
            out.drawbacks.push(
                t!("Runaway: a very aggressive strategy that drains HP much faster").to_string(),
            );
        }
        _ => {
            let detail = format!("{} {}", effect.kind, signed_text(v, 2));
            if to_rival {
                if v < 0.0 {
                    out.rival_debuffs.push(detail);
                } else {
                    out.drawbacks.push(detail);
                }
            } else if v < 0.0 || skill.grade < 0 {
                out.drawbacks.push(detail);
            } else {
                out.benefits.push(detail);
            }
        }
    }
}

/// Split a skill's effects into benefits, rival debuffs and self drawbacks.
pub(crate) fn full_breakdown(
    skill: &SkillInfo,
    sim_data: Option<&SimData>,
    _kb: &Knowledge,
) -> SkillBreakdown {
    let mut out = SkillBreakdown::default();
    let flags = rival_effect_flags(skill, sim_data);
    for (i, effect) in skill.effects.iter().enumerate() {
        let to_rival = flags.get(i).copied().unwrap_or(false);
        classify_effect(effect, to_rival, skill, &mut out);
    }
    out
}

fn compact_effect(effect: &SkillEffect, to_rival: bool) -> String {
    let v = effect.value;
    let label = effect_label(&effect.kind);
    let body = match effect.kind.as_str() {
        "Target Speed" | "Current Speed" | "Current Speed Surge" => {
            tf!("{} {} m/s", label, signed_text(v, 2))
        }
        "Acceleration" => tf!("{} {} m/s²", label, signed_text(v, 2)),
        "Stamina Recovery" => {
            let pct = num_text((v * 100.0 * 10.0).round() / 10.0, 1);
            let abs = num_text((v.abs() * 100.0 * 10.0).round() / 10.0, 1);
            if to_rival {
                if v < 0.0 {
                    tf!("Drains rivals' HP by {}%", abs)
                } else {
                    tf!("Restores rivals' HP by {}%", pct)
                }
            } else if v >= 0.0 {
                tf!("Restores {}% HP", pct)
            } else {
                tf!("Drains own HP by {}%", abs)
            }
        }
        kind if kind.ends_with(" Stat") => {
            tf!("{} {}", stat_display_name(kind), signed_text(v, 0))
        }
        "Lane Change Speed" => tf!("{} {}%", label, signed_text(v * 100.0, 1)),
        "Field of View" => tf!("{} {}", label, signed_text(v, 0)),
        "Start Reaction Time" => {
            tf!("{} {}%", label, signed_text((v - 1.0) * 100.0, 0))
        }
        "Fixed Start Reaction Time" => tf!("{} {} s", label, signed_text(v, 3)),
        "Rushed Chance" => tf!("{} {}%", label, signed_text(v, 0)),
        "Rushed Duration" => tf!("{} {} s", label, signed_text(v, 1)),
        "Racing Carnival Bonus" | "Activate Rare Skills" | "All Stats Up" => {
            tf!("{} {}", label, signed_text(v, 0))
        }
        "Avoid Being Surrounded" => tf!("{} {}", label, signed_text(v, 1)),
        "Runaway" => {
            t!("Runaway: a very aggressive strategy that drains HP much faster").to_string()
        }
        _ => tf!("{} {}", label, signed_text(v, 2)),
    };
    if to_rival && effect.kind != "Stamina Recovery" {
        tf!("Rivals: {}", body)
    } else {
        body
    }
}

/// Concise one-line effect summary for table cells and chips.
pub(crate) fn effect_compact(skill: &SkillInfo, sim_data: Option<&SimData>) -> String {
    let flags = rival_effect_flags(skill, sim_data);
    let parts: Vec<String> = skill
        .effects
        .iter()
        .enumerate()
        .map(|(i, effect)| compact_effect(effect, flags.get(i).copied().unwrap_or(false)))
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        t!("No effect").to_string()
    } else {
        parts.join(" · ")
    }
}

/// Compact effect list for a second activation's effects.
pub(crate) fn compact_effects(effects: &[SkillEffect]) -> String {
    effects
        .iter()
        .map(|e| compact_effect(e, false))
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Trigger timing lines rendered from a skill's structured conditions.
pub(crate) fn trigger_phrases(skill: &SkillInfo, kb: &Knowledge) -> Vec<String> {
    let mut out = Vec::new();
    for (i, branch) in condition_branches(&skill.conditions, kb)
        .into_iter()
        .enumerate()
    {
        if i == 0 {
            out.push(branch);
        } else {
            out.push(tf!("Or: {}", branch));
        }
    }
    if let Some(pre) = translate_condition_expr(&skill.pre, kb) {
        out.push(tf!("After: {}", pre));
    }
    if let Some(alt) = &skill.alt
        && !alt.effects.is_empty()
        && let Some(text) = translate_condition_expr(&alt.conditions, kb)
    {
        out.push(tf!("Alternative activation: {}", text));
    }
    out
}

/// Concise single-line trigger text for table rows and skill-chip subtitles.
pub(crate) fn trigger_one_line(skill: &SkillInfo, kb: &Knowledge) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(cond) = translate_condition_expr(&skill.conditions, kb) {
        parts.push(cond);
    }
    if let Some(pre) = translate_condition_expr(&skill.pre, kb) {
        parts.push(tf!("after {}", pre));
    }
    if let Some(alt) = &skill.alt
        && !alt.effects.is_empty()
        && let Some(text) = translate_condition_expr(&alt.conditions, kb)
    {
        parts.push(tf!("or {}", text));
    }
    parts.join(", ")
}

/// Concise one-line summary of a skill: its effect plus when it triggers.
pub(crate) fn summary_line(
    skill: &SkillInfo,
    sim_data: Option<&SimData>,
    kb: &Knowledge,
) -> String {
    let effect = effect_compact(skill, sim_data);
    let trigger = trigger_one_line(skill, kb);
    if trigger.is_empty() {
        effect
    } else {
        tf!("{0} · When: {1}", effect, trigger)
    }
}

pub(crate) fn scope_line(skill: &SkillInfo, kb: &Knowledge) -> Option<String> {
    let tags = skill.tags();
    if tags.is_general() {
        return None;
    }
    let mut parts = Vec::new();
    if !tags.styles.is_empty() {
        let names: Vec<&str> = tags.styles.iter().map(|s| s.label()).collect();
        parts.push(format!("{}: {}", t!("Style"), names.join(" / ")));
    }
    if !tags.distances.is_empty() {
        let names: Vec<&str> = tags.distances.iter().map(|d| d.label()).collect();
        parts.push(format!("{}: {}", t!("Distance"), names.join(" / ")));
    }
    if !tags.surfaces.is_empty() {
        let names: Vec<&str> = tags.surfaces.iter().map(|s| s.label()).collect();
        parts.push(format!("{}: {}", t!("Surface"), names.join(" / ")));
    }
    if !tags.tracks.is_empty() {
        let names: Vec<String> = tags.tracks.iter().map(|t| kb.track_name(*t)).collect();
        parts.push(format!("{}: {}", t!("Track"), names.join(" / ")));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Op {
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
}

#[derive(Clone, Copy, Debug)]
struct Atom<'a> {
    key: &'a str,
    op: Op,
    value: i64,
}

fn parse_atom(atom: &str) -> Option<Atom<'_>> {
    let atom = atom.trim();
    for (op_text, op) in [
        ("==", Op::Eq),
        ("!=", Op::Neq),
        (">=", Op::Gte),
        ("<=", Op::Lte),
        (">", Op::Gt),
        ("<", Op::Lt),
    ] {
        if let Some((key, value)) = atom.split_once(op_text) {
            return value.trim().parse::<i64>().ok().map(|value| Atom {
                key: key.trim(),
                op,
                value,
            });
        }
    }
    None
}

fn cmp_text(op: Op, value: i64) -> String {
    match op {
        Op::Eq => format!("{value}"),
        Op::Neq => format!("≠{value}"),
        Op::Gt => format!(">{value}"),
        Op::Gte => format!("≥{value}"),
        Op::Lt => format!("<{value}"),
        Op::Lte => format!("≤{value}"),
    }
}

fn phase_phrase(value: i64) -> String {
    match value {
        0 => t!("opening leg").to_string(),
        1 => t!("middle leg").to_string(),
        2 => t!("final leg").to_string(),
        3 => t!("last spurt phase").to_string(),
        _ => tf!("phase {}", value),
    }
}

fn phase_bound(atom: Atom<'_>) -> String {
    let phase = phase_phrase(atom.value);
    match atom.op {
        Op::Eq => tf!("the {0}", phase),
        Op::Gt => tf!("after the {0}", phase),
        Op::Gte => tf!("the {0} or later", phase),
        Op::Lt => tf!("before the {0}", phase),
        Op::Lte => tf!("the {0} or earlier", phase),
        Op::Neq => tf!("any phase except the {0}", phase),
    }
}

fn style_name(value: i64) -> Option<Style> {
    Style::ALL
        .get(value.checked_sub(1)? as usize)
        .copied()
}

fn distance_name(value: i64) -> Option<Distance> {
    Distance::ALL
        .get(value.checked_sub(1)? as usize)
        .copied()
}

fn surface_name(value: i64) -> Option<Surface> {
    Surface::ALL
        .get(value.checked_sub(1)? as usize)
        .copied()
}

fn style_by_umalator_name(name: &str) -> Option<Style> {
    match name {
        "nige" => Some(Style::Front),
        "senko" => Some(Style::Pace),
        "sashi" => Some(Style::Late),
        "oikomi" => Some(Style::End),
        _ => None,
    }
}

fn uma_name_by_chara(kb: &Knowledge, chara_id: i64) -> Option<String> {
    let chara = chara_id as u32;
    kb.umas
        .values()
        .find(|u| u.id / 100 == chara || u.id == chara)
        .map(|u| u.name.clone())
}

fn grade_label(value: i64) -> String {
    match value {
        100 => t!("G1").to_string(),
        200 => t!("G2").to_string(),
        300 => t!("G3").to_string(),
        400 => t!("OP").to_string(),
        500 => t!("Pre-OP").to_string(),
        other => tf!("grade {}", other),
    }
}

fn motivation_label(value: i64) -> Option<String> {
    match value {
        1 => Some(t!("very bad").to_string()),
        2 => Some(t!("bad").to_string()),
        3 => Some(t!("normal").to_string()),
        4 => Some(t!("good").to_string()),
        5 => Some(t!("great").to_string()),
        _ => None,
    }
}

fn season_label(value: i64) -> Option<String> {
    match value {
        1 => Some(t!("spring season").to_string()),
        2 => Some(t!("summer season").to_string()),
        3 => Some(t!("autumn season").to_string()),
        4 => Some(t!("winter season").to_string()),
        5 => Some(t!("Sakura season").to_string()),
        _ => None,
    }
}

fn time_label(value: i64) -> Option<String> {
    match value {
        1 => Some(t!("in the morning").to_string()),
        2 => Some(t!("at midday").to_string()),
        3 => Some(t!("in the evening").to_string()),
        4 => Some(t!("at night").to_string()),
        _ => None,
    }
}

fn single_phrase(atom: Atom<'_>, kb: &Knowledge) -> Option<String> {
    let (key, op, value) = (atom.key, atom.op, atom.value);
    let cmp = || cmp_text(op, value);
    let phrase = match key {
        "always" if value == 1 => t!("always active").to_string(),
        "running_style" => tf!("as {}", style_name(value)?.label()),
        "distance_type" => {
            let d = distance_name(value)?;
            match op {
                Op::Eq => tf!("{0} distance", d.label()),
                Op::Neq => tf!("not {0} distance", d.label()),
                _ => return None,
            }
        }
        "ground_type" => {
            let s = surface_name(value)?;
            match op {
                Op::Eq => tf!("{0} surface", s.label()),
                Op::Neq => tf!("not {0} surface", s.label()),
                _ => return None,
            }
        }
        "track_id" => tf!(
            "at {}",
            kb.track_name(u32::try_from(value).ok()?)
        ),
        "rotation" => match value {
            1 => t!("right-handed course (CW)").to_string(),
            2 => t!("left-handed course (CCW)").to_string(),
            _ => return None,
        },
        "ground_condition" => {
            let g = crate::tab_sim::GROUNDS.get(value.checked_sub(1)? as usize)?;
            tf!("{} ground", g)
        }
        "weather" => {
            let w = crate::tab_sim::WEATHERS.get(value.checked_sub(1)? as usize)?;
            tf!("{} weather", w)
        }
        "season" => season_label(value)?,
        "time" => time_label(value)?,
        "grade" => tf!("in a {} race", grade_label(value)),
        "motivation" => tf!("motivation {} or higher", motivation_label(value)?),
        "rotation_" => return None,
        "phase" => match op {
            Op::Eq => tf!("in the {}", phase_phrase(value)),
            Op::Gt => tf!("after the {}", phase_phrase(value)),
            Op::Gte => tf!("from the {} onward", phase_phrase(value)),
            Op::Lt => tf!("before the {}", phase_phrase(value)),
            Op::Lte => tf!("up to the {}", phase_phrase(value)),
            Op::Neq => tf!("not in the {}", phase_phrase(value)),
        },
        "phase_random" => tf!("{} (random)", phase_phrase(value)),
        "phase_firsthalf_random" | "phase_firsthalf" => {
            tf!("first half of the {} (random)", phase_phrase(value))
        }
        "phase_laterhalf_random" | "phase_laterhalf" => {
            tf!("second half of the {} (random)", phase_phrase(value))
        }
        "phase_firstquarter_random" | "phase_firstquarter" => {
            tf!("first quarter of the {} (random)", phase_phrase(value))
        }
        "phase_corner_random" => tf!("at a corner in the {} (random)", phase_phrase(value)),
        "phase_first_half_straight_random" => {
            tf!("on a straight in the first half of the {} (random)", phase_phrase(value))
        }
        "phase_latter_half_straight_random" => {
            tf!("on a straight in the second half of the {} (random)", phase_phrase(value))
        }
        "phase_straight_random" => tf!("on a straight in the {} (random)", phase_phrase(value)),
        "corner" => match (op, value) {
            (Op::Eq, 0) | (Op::Neq, 1) => t!("not in a corner").to_string(),
            (Op::Neq, 0) | (Op::Eq, 1) => t!("in a corner").to_string(),
            (Op::Eq, n) => tf!("at corner {}", n),
            (Op::Neq, n) => tf!("not at corner {}", n),
            _ => return None,
        },
        "corner_random" => t!("at corner (random)").to_string(),
        "all_corner_random" => t!("at any corner").to_string(),
        "straight_random" => t!("on a straight (random)").to_string(),
        "is_finalcorner" => match value {
            0 => t!("before the final corner/straight").to_string(),
            1 => t!("at the final corner/straight").to_string(),
            _ => return None,
        },
        "is_finalcorner_random" if value == 1 => t!("at the final corner (random)").to_string(),
        "is_finalcorner_laterhalf" if value == 1 => {
            t!("second half of the final corner").to_string()
        }
        "straight_front_type" if value == 2 => t!("on the back straight").to_string(),
        "straight_front_type" => tf!("on straight type {}", value),
        "is_last_straight_onetime" if value == 1 => {
            t!("just entered the final straight").to_string()
        }
        "is_last_straight_onetime" => t!("has not entered the final straight").to_string(),
        "last_straight_random" if value == 1 => {
            t!("on the final straight (random)").to_string()
        }
        "is_last_straight" if value == 1 => t!("on the final straight").to_string(),
        "is_lastspurt" => match value {
            0 => t!("not in Last Spurt").to_string(),
            1 => t!("in Last Spurt").to_string(),
            _ => return None,
        },
        "lastspurt" => match value {
            2 => t!("Last spurt endurance good").to_string(),
            1 => t!("Last spurt endurance poor").to_string(),
            _ => return None,
        },
        "order" => match op {
            Op::Eq => tf!("in position {}", value),
            Op::Gte => tf!("in position {} or worse", value),
            Op::Gt => tf!("in position {} or worse", value + 1),
            Op::Lte => tf!("in the top {}", value),
            Op::Lt if value > 0 => tf!("in the top {}", value - 1),
            Op::Neq => tf!("not in position {}", value),
            Op::Lt => return None,
        },
        "order_rate" => match op {
            Op::Lte | Op::Eq => tf!("in the top {}% of the field", value),
            Op::Lt => tf!("in the top under {}% of the field", value),
            Op::Gte => tf!("in the bottom {}% of the field", 100i64.saturating_sub(value)),
            Op::Gt => tf!(
                "in the bottom under {}% of the field",
                100i64.saturating_sub(value)
            ),
            Op::Neq => tf!("not in the top {}% of the field", value),
        },
        "distance_rate" => match op {
            Op::Eq => tf!("at {}% of the race", value),
            Op::Gte | Op::Gt => tf!("after {}% of the race", value),
            Op::Lte | Op::Lt => tf!("before {}% of the race", value),
            Op::Neq => tf!("not at {}% of the race", value),
        },
        "distance_rate_after_random" => tf!("after {}% of the race (random)", value),
        "remain_distance" => match op {
            Op::Eq => tf!("{} m remaining", value),
            Op::Lte => tf!("{} m or less remaining", value),
            Op::Lt => tf!("less than {} m remaining", value),
            Op::Gte => tf!("{} m or more remaining", value),
            Op::Gt => tf!("more than {} m remaining", value),
            Op::Neq => tf!("not at {} m remaining", value),
        },
        "remain_distance_viewer_id" => match op {
            Op::Eq => tf!("{} m remaining (player)", value),
            Op::Lte => tf!("{} m or less remaining (player)", value),
            Op::Lt => tf!("less than {} m remaining (player)", value),
            Op::Gte => tf!("{} m or more remaining (player)", value),
            Op::Gt => tf!("more than {} m remaining (player)", value),
            Op::Neq => tf!("not at {} m remaining (player)", value),
        },
        "accumulatetime" => tf!("{} s passed", value),
        "hp_per" => match op {
            Op::Eq => tf!("at {}% HP", value),
            Op::Lte | Op::Lt => tf!("HP {}% or less", value),
            Op::Gte | Op::Gt => tf!("HP {}% or more", value),
            Op::Neq => tf!("HP not at {}%", value),
        },
        "is_overtake" => match value {
            0 => t!("not overtaking").to_string(),
            1 => t!("overtaking a rival").to_string(),
            _ => return None,
        },
        "is_surrounded" => match value {
            0 => t!("not boxed in").to_string(),
            1 => t!("boxed in").to_string(),
            _ => return None,
        },
        "is_badstart" => match value {
            0 => t!("not a bad start").to_string(),
            1 => t!("bad start").to_string(),
            _ => return None,
        },
        "is_basis_distance" => match value {
            0 => t!("non-standard distance").to_string(),
            1 => t!("standard distance").to_string(),
            _ => return None,
        },
        "is_dirtgrade" => match value {
            0 => t!("not a Dirt graded race").to_string(),
            1 => t!("Dirt graded race").to_string(),
            _ => return None,
        },
        "bashin_diff_behind" => match op {
            Op::Lte | Op::Lt => tf!("within {} body lengths of the rival behind", value),
            Op::Gte | Op::Gt => tf!("{} body lengths from the rival behind", value),
            Op::Eq => tf!("{} body lengths from the rival behind", value),
            Op::Neq => tf!("not within {} body lengths of the rival behind", value),
        },
        "bashin_diff_infront" => match op {
            Op::Lte | Op::Lt => tf!("within {} body lengths of the rival ahead", value),
            Op::Gte | Op::Gt => tf!("{} body lengths behind the rival ahead", value),
            Op::Eq => tf!("{} body lengths behind the rival ahead", value),
            Op::Neq => tf!("not within {} body lengths of the rival ahead", value),
        },
        "distance_diff_rate" => match op {
            Op::Lte | Op::Lt => tf!("within {}% of the leader", value),
            Op::Gte | Op::Gt => tf!("{}% or more behind the leader", value),
            Op::Eq => tf!("{}% behind the leader", value),
            Op::Neq => tf!("not within {}% of the leader", value),
        },
        "distance_diff_top" => match op {
            Op::Lte | Op::Lt => tf!("within {} m of the leader", value),
            Op::Gte | Op::Gt => tf!("{} m or more behind the leader", value),
            Op::Eq => tf!("{} m behind the leader", value),
            Op::Neq => tf!("not within {} m of the leader", value),
        },
        "is_behind_in" => match value {
            0 => t!("no rival behind on the inside").to_string(),
            1 => t!("a rival behind on the inside").to_string(),
            _ => return None,
        },
        "is_move_lane" => match value {
            1 => t!("moved closer to the rail").to_string(),
            2 => t!("moved further from the rail").to_string(),
            _ => return None,
        },
        "lane_type" => match value {
            0 => t!("in the inner lane").to_string(),
            1 => t!("in the middle lane").to_string(),
            2 => t!("in the outer lane").to_string(),
            _ => tf!("in lane {}", value),
        },
        "slope" => match value {
            0 => t!("on flat ground").to_string(),
            1 => t!("on an uphill").to_string(),
            2 => t!("on a downhill").to_string(),
            _ => return None,
        },
        "up_slope_random" if value == 1 => t!("on an uphill (random)").to_string(),
        "down_slope_random" if value == 1 => t!("on a downhill (random)").to_string(),
        "compete_fight_count" => tf!("{} showdowns with rivals", cmp()),
        "near_count" => tf!("{} nearby rivals", cmp()),
        "popularity" => tf!("favorite rank {}", cmp()),
        "post_number" => tf!("starting gate {}", cmp()),
        "random_lot" => tf!("{}% random chance", value),
        "same_skill_horse_count" => tf!("{} rivals have this skill", cmp()),
        "is_activate_any_skill" => match value {
            0 => t!("no skill has activated yet").to_string(),
            1 => t!("any skill has activated").to_string(),
            _ => return None,
        },
        "is_activate_other_skill_detail" => match value {
            0 => t!("the linked skill has not activated").to_string(),
            1 => t!("the linked skill has activated").to_string(),
            _ => return None,
        },
        "is_other_character_activate_advantage_skill" => match value {
            9 => t!("a rival used an HP recovery skill").to_string(),
            _ => t!("a rival used an advantage skill").to_string(),
        },
        "is_exist_chara_id" => {
            let name = uma_name_by_chara(kb, value)?;
            tf!("{} is in the race", name)
        }
        "is_temptation" => match value {
            0 => t!("not Rushed").to_string(),
            1 => t!("Rushed").to_string(),
            _ => return None,
        },
        "temptation_count" => {
            if op == Op::Eq && value == 0 {
                t!("not Rushed").to_string()
            } else {
                tf!("Rushed {} times", cmp())
            }
        }
        "temptation_opponent_count_behind" => {
            tf!("{} Rushed rivals behind", cmp())
        }
        "temptation_opponent_count_infront" => {
            tf!("{} Rushed rivals ahead", cmp())
        }
        "temptation_count_behind" => tf!("{} times Rushed with a rival behind", cmp()),
        "temptation_count_infront" => tf!("{} times Rushed with a rival ahead", cmp()),
        "accumulate_time" => return None,
        "blocked_front" => match value {
            0 => t!("not blocked in front").to_string(),
            1 => t!("blocked in front").to_string(),
            _ => return None,
        },
        "blocked_front_continuetime" => {
            tf!("blocked in front for at least {} s", value)
        }
        "blocked_side_continuetime" => {
            tf!("blocked from the side for at least {} s", value)
        }
        "blocked_all_continuetime" => {
            tf!("blocked from all sides for at least {} s", value)
        }
        "infront_near_lane_time" => {
            tf!("a rival stays close ahead for at least {} s", value)
        }
        "behind_near_lane_time" | "behind_near_lane_time_set1" => {
            tf!("a rival stays close behind for at least {} s", value)
        }
        "change_order_onetime" => match (op, value) {
            (Op::Lt, 0) => t!("just overtook a rival").to_string(),
            (Op::Gt, 0) => t!("just got overtaken").to_string(),
            _ => tf!("position changed {}", cmp()),
        },
        "change_order_up_end_after" => {
            tf!("overtook at least {} rivals in the final leg", value)
        }
        "change_order_up_finalcorner_after" => {
            tf!("overtook at least {} rivals after the final corner", value)
        }
        "change_order_up_middle" => {
            tf!("overtook at least {} rivals in the middle leg", value)
        }
        "overtake_target_time" => tf!("targeted for overtaking for {} s", cmp()),
        "overtake_target_no_order_up_time" => {
            tf!("targeted for overtaking for {} s without advancing", cmp())
        }
        "activate_count_all" => tf!("used {} skills total", cmp()),
        "activate_count_start" => tf!("used {} skills in the opening leg", cmp()),
        "activate_count_middle" => tf!("used {} skills in the middle leg", cmp()),
        "activate_count_end_after" => tf!("used {} skills from the final leg", cmp()),
        "activate_count_later_half" => tf!("used {} skills in the second half", cmp()),
        "activate_count_heal" => tf!("used {} HP recovery skills", cmp()),
        "running_style_count_same" => {
            tf!("{} rivals share your running style", cmp())
        }
        "running_style_count_same_rate" => {
            tf!("{}% of rivals share your running style", cmp())
        }
        "running_style_equal_popularity_one" => match value {
            0 => t!("the favorite has a different running style").to_string(),
            1 => t!("the favorite shares your running style").to_string(),
            _ => return None,
        },
        "base_power" => tf!("base Power {}", cmp()),
        "base_speed" => tf!("base Speed {}", cmp()),
        "base_stamina" => tf!("base Stamina {}", cmp()),
        "base_guts" => tf!("base Guts {}", cmp()),
        "base_wiz" => tf!("base Wit {}", cmp()),
        "corner_count" => tf!("{} corners on the course", cmp()),
        "course_distance" => tf!("{} m course", value),
        "visiblehorse" => t!("a rival is visible").to_string(),
        "is_hp_empty_onetime" if value == 1 => t!("HP just hit zero").to_string(),
        "is_used_skill_id" => tf!("skill {} was used", value),
        "activate_count_heals" => return None,
        _ => {
            if let Some(rest) = key
                .strip_prefix("order_rate_in")
                .and_then(|s| s.strip_suffix("_continue"))
                && let Ok(percent) = rest.parse::<u32>()
            {
                tf!("stayed in the top {}% of the field", percent)
            } else if let Some(rest) = key
                .strip_prefix("order_rate_out")
                .and_then(|s| s.strip_suffix("_continue"))
                && let Ok(percent) = rest.parse::<u32>()
            {
                tf!(
                    "stayed in the bottom {}% of the field",
                    100u32.saturating_sub(percent)
                )
            } else if let Some(style_key) = key.strip_prefix("running_style_count_")
                && let Some(style_key) = style_key.strip_suffix("_otherself")
                && let Some(style) = style_by_umalator_name(style_key)
            {
                tf!("{} other {} in the race", cmp(), style.label())
            } else if let Some(style_key) =
                key.strip_prefix("running_style_temptation_opponent_count_")
                && let Some(style) = style_by_umalator_name(style_key)
            {
                tf!("{} Rushed {} rivals", cmp(), style.label())
            } else if let Some(style_key) = key.strip_prefix("running_style_temptation_count_")
                && let Some(style) = style_by_umalator_name(style_key)
            {
                tf!("{} times Rushed as {}", cmp(), style.label())
            } else {
                return None;
            }
        }
    };
    Some(phrase)
}

fn truthy_zero(atom: Atom<'_>) -> bool {
    atom.value == 0
}

fn is_range_key(key: &str) -> bool {
    matches!(
        key,
        "distance_rate"
            | "order"
            | "order_rate"
            | "remain_distance"
            | "remain_distance_viewer_id"
            | "hp_per"
    )
}

fn bound_is_lower(atom: Atom<'_>) -> bool {
    matches!(atom.op, Op::Gte | Op::Gt)
}

fn bound_is_upper(atom: Atom<'_>) -> bool {
    matches!(atom.op, Op::Lte | Op::Lt)
}

fn pair_phrase(a: Atom<'_>, b: Atom<'_>) -> Option<String> {
    if a.key != b.key || !is_range_key(a.key) {
        return None;
    }
    let (lo, hi) = if bound_is_lower(a) && bound_is_upper(b) {
        (a, b)
    } else if bound_is_lower(b) && bound_is_upper(a) {
        (b, a)
    } else {
        return None;
    };
    Some(match a.key {
        "distance_rate" => tf!("from {0}% to {1}% of the race", lo.value, hi.value),
        "order" => tf!("in positions {0}–{1}", lo.value, hi.value),
        "order_rate" => tf!(
            "in the top {0}%–{1}% of the field",
            lo.value,
            hi.value
        ),
        "remain_distance" => {
            tf!("between {0} m and {1} m remaining", lo.value, hi.value)
        }
        "remain_distance_viewer_id" => tf!(
            "between {0} m and {1} m remaining (player)",
            lo.value,
            hi.value
        ),
        "hp_per" => tf!("HP between {0}% and {1}%", lo.value, hi.value),
        _ => return None,
    })
}

fn phase_corner_phrase(phase: Atom<'_>, corner: Atom<'_>) -> Option<String> {
    let bound = phase_bound(phase);
    if corner.op == Op::Eq && corner.value == 0 || corner.op == Op::Neq {
        Some(tf!("on a straight in {0}", bound))
    } else {
        Some(tf!("at a corner in {0}", bound))
    }
}

fn finalcorner_pair_phrase(finalcorner: Atom<'_>, corner: Atom<'_>) -> Option<String> {
    if finalcorner.op != Op::Eq {
        return None;
    }
    let corner_zero = (corner.op == Op::Eq && corner.value == 0) || corner.op == Op::Neq;
    Some(match finalcorner.value {
        1 if corner_zero => t!("on the final straight").to_string(),
        1 => t!("on the final corner").to_string(),
        0 if corner_zero => t!("on a straight before the final corner").to_string(),
        0 => t!("in a corner before the final corner").to_string(),
        _ => return None,
    })
}

fn try_fuse_pair(
    atoms: &[Atom<'_>],
    used: &mut [bool],
    i: usize,
    _kb: &Knowledge,
) -> Option<(usize, String)> {
    let a = atoms[i];
    for j in 0..atoms.len() {
        if j == i || used[j] {
            continue;
        }
        let b = atoms[j];
        if let Some(text) = pair_phrase(a, b) {
            return Some((j, text));
        }
    }
    if a.key == "is_finalcorner" {
        for j in 0..atoms.len() {
            if j != i && !used[j] && atoms[j].key == "corner" {
                if let Some(text) = finalcorner_pair_phrase(a, atoms[j]) {
                    return Some((j, text));
                }
            }
        }
    }
    if a.key == "corner" {
        for j in 0..atoms.len() {
            if j != i && !used[j] && atoms[j].key == "is_finalcorner" {
                if let Some(text) = finalcorner_pair_phrase(atoms[j], a) {
                    return Some((j, text));
                }
            }
        }
    }
    if matches!(a.key, "phase" | "corner") {
        let other_key = if a.key == "phase" { "corner" } else { "phase" };
        for j in 0..atoms.len() {
            if j != i && !used[j] && atoms[j].key == other_key {
                let (phase, corner) = if a.key == "phase" {
                    (a, atoms[j])
                } else {
                    (atoms[j], a)
                };
                if let Some(text) = phase_corner_phrase(phase, corner) {
                    return Some((j, text));
                }
            }
        }
    }
    None
}

fn join_and(parts: Vec<String>) -> String {
    match parts.len() {
        0 => String::new(),
        1 => parts.into_iter().next().unwrap_or_default(),
        _ => {
            let mut parts = parts;
            let last = parts.pop().unwrap_or_default();
            format!("{} {} {}", parts.join(", "), t!("and"), last)
        }
    }
}

fn join_or(parts: &[String]) -> String {
    match parts.len() {
        0 => String::new(),
        1 => parts[0].clone(),
        _ => parts.join(&format!(" {} ", t!("or"))),
    }
}

fn condition_branch(cond: &str, kb: &Knowledge) -> Option<String> {
    let atoms: Vec<Atom<'_>> = cond
        .split(|c| c == '&' || c == '\n')
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0")
        .filter_map(parse_atom)
        .collect();
    if atoms.is_empty() {
        return None;
    }
    let has_finalcorner = atoms
        .iter()
        .any(|a| a.key == "is_finalcorner" && a.op == Op::Eq && a.value == 1);
    let mut used = vec![false; atoms.len()];
    let mut clauses = Vec::new();
    for i in 0..atoms.len() {
        if used[i] {
            continue;
        }
        let atom = atoms[i];
        used[i] = true;
        if atom.key == "phase"
            && has_finalcorner
            && matches!(atom.op, Op::Eq | Op::Gte | Op::Gt)
            && atom.value >= 2
        {
            continue;
        }
        if let Some((j, text)) = try_fuse_pair(&atoms, &mut used, i, kb) {
            used[j] = true;
            clauses.push(text);
            continue;
        }
        if let Some(text) = single_phrase(atom, kb) {
            clauses.push(text);
        } else if truthy_zero(atom) {
            continue;
        } else {
            clauses.push(t!("special race condition").to_string());
        }
    }
    let text = join_and(clauses);
    (!text.is_empty()).then_some(text)
}

fn condition_branches(cond: &str, kb: &Knowledge) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for branch in cond.split('@').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(text) = condition_branch(branch, kb)
            && !out.contains(&text)
        {
            out.push(text);
        }
    }
    out
}

fn translate_condition_expr(cond: &str, kb: &Knowledge) -> Option<String> {
    let branches = condition_branches(cond, kb);
    if branches.is_empty() {
        None
    } else {
        Some(join_or(&branches))
    }
}

/// Hover tooltip for a skill chip: localized breakdown, trigger conditions, scope and timings.
pub(crate) fn show_skill_tooltip(
    ui: &mut egui::Ui,
    skill: &SkillInfo,
    from_event: bool,
    sim_data: Option<&SimData>,
    kb: &Knowledge,
) {
    let p = pal(ui);
    let breakdown = full_breakdown(skill, sim_data, kb);
    ui.set_max_width(340.0);
    ui.label(semibold(&skill.name, size::BODY).color(crate::ui_util::tier_color(ui, skill.tier())));
    ui.horizontal_wrapped(|ui| {
        badge(ui, t!(skill.tier()), crate::ui_util::tier_color(ui, skill.tier()));
        badge(ui, t!(skill.category.as_str()), p.link);
        if skill.sp > 0 {
            badge(ui, format!("{} SP", skill.sp), p.text);
        }
        if from_event {
            badge(ui, t!("From card event"), p.accent_strong);
        } else {
            badge(ui, t!("From skill hint"), p.weak);
        }
    });
    ui.add_space(4.0);
    ui.label(semibold(t!("✔ Benefits"), size::SM).color(p.good));
    if breakdown.benefits.is_empty() {
        ui.label(RichText::new("• —").size(size::SM).color(p.weak));
    } else {
        for line in &breakdown.benefits {
            ui.label(RichText::new(format!("• {line}")).size(size::SM));
        }
    }
    if !breakdown.rival_debuffs.is_empty() {
        ui.add_space(3.0);
        ui.label(semibold(t!("⚡ Rival debuffs"), size::SM).color(p.sky));
        for line in &breakdown.rival_debuffs {
            ui.label(RichText::new(format!("• {line}")).size(size::SM));
        }
    }
    ui.add_space(3.0);
    ui.label(semibold(t!("⚠ Drawbacks / Trade-offs"), size::SM).color(p.bad));
    if breakdown.drawbacks.is_empty() {
        ui.label(
            RichText::new(t!("• No self-drawbacks"))
                .size(size::SM)
                .color(p.weak),
        );
    } else {
        for line in &breakdown.drawbacks {
            ui.label(
                RichText::new(format!("• {line}"))
                    .size(size::SM)
                    .color(p.warn),
            );
        }
    }
    ui.add_space(4.0);
    ui.label(
        RichText::new(t!("When it triggers"))
            .size(size::SM)
            .color(p.weak),
    );
    let triggers = trigger_phrases(skill, kb);
    if triggers.is_empty() {
        ui.label(RichText::new("• —").size(size::SM));
    } else {
        for line in &triggers {
            ui.label(RichText::new(format!("• {line}")).size(size::SM));
        }
    }
    if let Some(scope) = scope_line(skill, kb) {
        ui.label(
            RichText::new(tf!("Only for: {}", scope))
                .size(size::SM)
                .color(p.gold),
        );
    }
    if skill.duration > 0.0 {
        ui.label(
            RichText::new(tf!(
                "Duration: {} s per 1000 m",
                num_text(skill.duration, 2)
            ))
            .size(size::SM)
            .color(p.weak),
        );
    }
    if skill.cooldown > 0.0 {
        let cd = if skill.cooldown >= 500.0 {
            t!("Once per race").to_string()
        } else {
            tf!("Cooldown: {} s", num_text(skill.cooldown, 1))
        };
        ui.label(RichText::new(cd).size(size::SM).color(p.weak));
    }
    if skill.wit_check {
        ui.label(
            RichText::new(t!("Wit check: activation depends partly on Wit"))
                .size(size::SM)
                .color(p.weak),
        );
    }
    if !skill.desc.is_empty() {
        ui.add_space(3.0);
        match crate::lang::current() {
            crate::lang::Lang::En => {
                ui.label(
                    RichText::new(&skill.desc)
                        .italics()
                        .size(size::XS)
                        .color(p.weak),
                );
            }
            crate::lang::Lang::Vi => {
                ui.label(
                    RichText::new(t!("Original in-game text (EN)"))
                        .size(size::XS)
                        .color(p.weak),
                );
                ui.label(
                    RichText::new(&skill.desc)
                        .italics()
                        .size(size::XS)
                        .color(p.weak),
                );
            }
        }
    }
    ui.add_space(3.0);
    ui.label(
        RichText::new(t!("Click to open this skill in Collection → Skills"))
            .size(size::XS)
            .color(p.weak),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ResetLang;

    impl Drop for ResetLang {
        fn drop(&mut self) {
            crate::lang::set(crate::lang::Lang::En);
        }
    }

    fn raw_keys(skill: &SkillInfo) -> Vec<String> {
        let mut conds = vec![skill.conditions.as_str(), skill.pre.as_str()];
        if let Some(alt) = &skill.alt {
            conds.push(alt.conditions.as_str());
        }
        let mut keys = Vec::new();
        for cond in conds {
            for alt in cond.split('@') {
                for atom in alt.split(['&', '\n']) {
                    let atom = atom.trim();
                    if atom.is_empty() || atom == "0" {
                        continue;
                    }
                    if let Some(parsed) = parse_atom(atom) {
                        keys.push(parsed.key.to_string());
                    }
                }
            }
        }
        keys.sort();
        keys.dedup();
        keys
    }

    #[test]
    fn all_skills_produce_clean_localized_text() {
        let app = crate::App::for_tests();
        let sim = app.sim_data.clone();
        let _guard = ResetLang;
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            crate::lang::set(lang);
            let fallback = crate::lang::tr("special race condition").to_string();
            for skill in app.kb.skills.values() {
                let texts = [
                    effect_compact(skill, sim.as_deref()),
                    trigger_one_line(skill, &app.kb),
                    summary_line(skill, sim.as_deref(), &app.kb),
                    trigger_phrases(skill, &app.kb).join(" | "),
                ];
                for text in texts {
                    assert!(
                        !text.contains(&fallback),
                        "{:?} {} kept the fallback condition phrase: {text}",
                        lang,
                        skill.name
                    );
                    assert!(
                        !text.contains("==")
                            && !text.contains(">=")
                            && !text.contains("<=")
                            && !text.contains("!=")
                            && !text.contains('&')
                            && !text.contains('@'),
                        "{:?} {} leaked raw condition syntax: {text}",
                        lang,
                        skill.name
                    );
                    for key in raw_keys(skill) {
                        if !key.contains('_') {
                            continue;
                        }
                        assert!(
                            !text.contains(&key),
                            "{:?} {} leaked condition key '{key}': {text}",
                            lang,
                            skill.name
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn representative_skills_read_naturally_in_vietnamese() {
        let app = crate::App::for_tests();
        let _guard = ResetLang;
        crate::lang::set(crate::lang::Lang::Vi);
        let text = |name: &str| {
            let skill = app
                .kb
                .skills
                .values()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("missing skill {name}"));
            (
                trigger_one_line(skill, &app.kb),
                effect_compact(skill, app.sim_data.as_deref()),
            )
        };

        let (warning, _) = text("Warning Shot!");
        assert!(
            warning.contains("từ 50% đến 60% quãng đường"),
            "Warning Shot! should fuse the distance range: {warning}"
        );
        assert!(
            warning.contains("nhóm cuối"),
            "Warning Shot! should describe trailing: {warning}"
        );

        let (focused, _) = text("Focused Mind");
        assert!(
            focused.contains("trên đoạn thẳng về đích"),
            "Focused Mind should fuse the final straight: {focused}"
        );
        assert!(
            focused.contains("vừa vượt qua đối thủ"),
            "Focused Mind should mention the overtake: {focused}"
        );

        let (xcel, _) = text("Xceleration");
        assert!(
            xcel.contains("cách đối thủ phía trước ≤1 thân ngựa"),
            "Xceleration should phrase body lengths naturally: {xcel}"
        );
        assert!(
            xcel.contains("cách đối thủ phía sau ≤1 thân ngựa"),
            "Xceleration should fuse its second branch: {xcel}"
        );

        let (red, _) = text("Red Ace");
        assert!(red.contains("đang vượt qua đối thủ"), "{red}");

        let (calm, calm_effect) = text("Of Calm Mind");
        assert!(calm.contains("trong nhóm top 40%–80% đoàn đua"), "{calm}");
        assert!(calm_effect.contains("Hồi"), "{calm_effect}");

        let (swing, swing_effect) = text("Swinging Maestro");
        assert!(swing.contains("tại một khúc cua (ngẫu nhiên)"), "{swing}");
        assert!(swing_effect.contains("Hồi 5.5% HP"), "{swing_effect}");
    }
}
