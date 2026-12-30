//! Inheritance advisor: picks the two compatible legacy Umamusume for one trainee, running
//! style and active deck. Uses uma.moe affinity data + local master.mdb relations when available,
//! an aptitude heuristic otherwise, and an AI model API (when configured) with strict response
//! validation and an automatic deterministic local baseline fallback.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::App;
use crate::ai_security::{
    self, AuthKind, PrivacyOptions, ProviderHost, Request, SecretString, WinHttpCancelHandle,
};
use crate::ask::Backend;
use crate::ask_opencode::OcEvent;
use crate::gameaudio::master::MasterSuccessionRelations;
use crate::knowledge::{Aptitude, Distance, Style, Surface, grade_rank};
use crate::umamoe::{BorrowSource, BorrowableTrainer};

const AFFINITY_EXCELLENT: i32 = 13;
const AFFINITY_GOOD: i32 = 7;
const AI_CANDIDATE_LIMIT: usize = 20;
const AI_MAX_TOKENS: u32 = 1400;
const AI_DEFAULT_TIMEOUT_SECS: u64 = 120;
/// Gemini thinking models spend part of the output budget on reasoning, so ask for enough room
/// for both the thoughts and the JSON answer.
const AI_GEMINI_MIN_OUTPUT_TOKENS: u32 = 16_384;
const AI_GEMINI_JSON_MIME: &str = "application/json";
const OPENCODE_ADVISOR_PROMPT: &str = "Follow the JSON \"instructions\" below and answer the JSON \"request\" with ONLY the requested JSON object in a single step, with no commentary and zero tool or subagent calls.";
const OPENCODE_ADVISOR_POLL_INTERVAL: Duration = Duration::from_millis(250);
const OPENCODE_ADVISOR_MAX_TOOLS: usize = 2;
/// At most this many borrowable trainers are listed under one recommended parent.
const BORROW_TRAINERS_PER_PARENT: usize = 3;

#[derive(Clone, Debug, Default)]
pub(crate) struct AffinityData {
    /// uma.moe `affinity.json` pairs (keyed by character or outfit ids).
    pub uma_moe: HashMap<(u32, u32), i32>,
    /// Local `master.mdb` succession relation pairs (character ids).
    pub master: HashMap<(i32, i32), i32>,
}

impl AffinityData {
    fn lookup(&self, a_chara: u32, a_id: u32, b_chara: u32, b_id: u32) -> Option<i32> {
        for (a, b) in [
            (a_chara, b_chara),
            (a_chara, b_id),
            (a_id, b_chara),
            (a_id, b_id),
        ] {
            if a == 0 || b == 0 || a == b {
                continue;
            }
            let key = if a < b { (a, b) } else { (b, a) };
            if let Some(score) = self.uma_moe.get(&key) {
                return Some(*score);
            }
            let (ai, bi) = (a as i32, b as i32);
            let key_i = if ai < bi { (ai, bi) } else { (bi, ai) };
            if let Some(score) = self.master.get(&key_i) {
                return Some(*score);
            }
        }
        None
    }

    fn has_uma_moe(&self) -> bool {
        !self.uma_moe.is_empty()
    }

    fn has_master(&self) -> bool {
        !self.master.is_empty()
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct InheritanceCandidate {
    pub uma_id: u32,
    pub chara_id: u32,
    pub name: String,
    pub outfit: String,
    pub unique_skill: Option<u32>,
    pub unique_fit: i32,
    pub affinity: i32,
    pub total_score: i32,
    pub spark_labels: Vec<String>,
    pub reasons: Vec<String>,
    pub owned: bool,
    pub saved: bool,
    pub aptitude: Aptitude,
}

/// Precomputed, `Send` inheritance context built on the UI thread and fed to a background worker.
#[derive(Clone, Debug, Default)]
pub(crate) struct InheritanceInput {
    pub trainee_id: u32,
    pub trainee_chara_id: u32,
    pub trainee_name: String,
    pub trainee_outfit: String,
    pub style: Style,
    pub surface: Surface,
    pub distance: Distance,
    pub lang: crate::lang::Lang,
    pub deck_ids: Vec<u32>,
    pub deck_summary: String,
    pub missing_aptitudes: Vec<String>,
    pub deck_stat_gaps: Vec<String>,
    pub data_sources: Vec<String>,
    pub affinity: AffinityData,
    pub candidates: Vec<InheritanceCandidate>,
    pub valid_uma_ids: HashSet<u32>,
    pub uma_chara_ids: HashMap<u32, u32>,
    /// Rows of `account/parents.md`, which may carry a trainer's User ID in any cell.
    pub saved_parent_rows: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InheritanceEngine {
    Ai { provider: String, model: String },
    LocalBaseline,
}

impl InheritanceEngine {
    pub fn is_ai(&self) -> bool {
        matches!(self, Self::Ai { .. })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LegacyPick {
    pub uma_id: u32,
    pub chara_id: u32,
    pub name: String,
    pub outfit: String,
    pub affinity_score: i32,
    pub affinity_symbol: &'static str,
    pub inherited_unique: Option<u32>,
    pub sparks: Vec<String>,
    pub owned: bool,
    pub saved: bool,
    pub reason: String,
    pub borrow_trainers: Vec<BorrowableTrainer>,
}

#[derive(Clone, Debug)]
pub(crate) struct InheritanceResult {
    pub parents: Vec<LegacyPick>,
    pub pair_affinity_score: i32,
    pub pair_affinity_symbol: &'static str,
    pub engine: InheritanceEngine,
    pub data_sources: Vec<String>,
    pub summary: String,
    pub spark_plan: Vec<String>,
    pub ai_notice: Option<String>,
    pub api_notice: Option<String>,
}

#[derive(Clone)]
pub(crate) enum AiProviderConfig {
    Claude {
        auth: crate::ask::Auth,
        model: String,
    },
    Google {
        key: SecretString,
        model: String,
    },
    CommandCode {
        key: SecretString,
        model: String,
        supported_endpoints: Vec<String>,
    },
    Ollama {
        base_url: String,
        model: String,
        num_ctx: u32,
    },
    OpenCode {
        exe: PathBuf,
        model: String,
    },
}

impl AiProviderConfig {
    pub fn label(&self) -> (String, String) {
        match self {
            Self::Claude { model, .. } => ("Claude API".to_string(), model.clone()),
            Self::Google { model, .. } => ("Google Gemini".to_string(), model.clone()),
            Self::CommandCode { model, .. } => ("Command Code".to_string(), model.clone()),
            Self::Ollama { model, .. } => ("Ollama".to_string(), model.clone()),
            Self::OpenCode { model, .. } => ("OpenCode".to_string(), model.clone()),
        }
    }
}

pub(crate) fn affinity_symbol(score: i32) -> &'static str {
    if score >= AFFINITY_EXCELLENT {
        "◎"
    } else if score >= AFFINITY_GOOD {
        "○"
    } else {
        "△"
    }
}

fn aptitude_affinity(a: &Aptitude, b: &Aptitude) -> i32 {
    let mut score = 0;
    for style in Style::ALL {
        if grade_rank(a.style(style)) >= 6 && grade_rank(b.style(style)) >= 6 {
            score += 1;
        }
    }
    for distance in Distance::ALL {
        if grade_rank(a.distance(distance)) >= 6 && grade_rank(b.distance(distance)) >= 6 {
            score += 1;
        }
    }
    for surface in Surface::ALL {
        if grade_rank(a.surface(surface)) >= 6 && grade_rank(b.surface(surface)) >= 6 {
            score += 1;
        }
    }
    if a.best_style() == b.best_style() {
        score += 1;
    }
    score
}

fn unique_fit_score(
    kb: &crate::knowledge::Knowledge,
    unique_skill: Option<u32>,
    style: Style,
    surface: Surface,
    distance: Distance,
) -> i32 {
    let Some(skill) = unique_skill.and_then(|id| kb.skills.get(&id)) else {
        return 0;
    };
    let tags = skill.tags();
    if !tags.fits(Some(style), Some(distance), Some(surface)) {
        return 0;
    }
    let mut score = 1;
    if tags.styles.contains(&style) {
        score += 1;
    }
    if tags.distances.contains(&distance) {
        score += 1;
    }
    if tags.surfaces.contains(&surface) {
        score += 1;
    }
    if tags.is_general() {
        score = 1;
    }
    score
}

/// Builds the inheritance context for the modal. `deck_cards` is the selected 6-card deck.
/// Only sources explicitly enabled by the caller contribute affinity data and provenance labels.
pub(crate) fn prepare_input(
    app: &App,
    uma_id: u32,
    style: Style,
    surface: Surface,
    distance: Distance,
    deck_cards: &[u32],
    use_umamoe: bool,
    relations: Option<&MasterSuccessionRelations>,
    master_source_labels: &[&str],
) -> Option<InheritanceInput> {
    let uma = app.kb.umas.get(&uma_id)?;
    let mut affinity = AffinityData::default();
    if use_umamoe && let Some(snapshot) = &app.umamoe.snapshot {
        affinity.uma_moe = snapshot.affinity.clone();
    }
    if let Some(relations) = relations {
        affinity.master = relations.pairs.clone();
    }

    let deck_summary = if deck_cards.is_empty() {
        "none (no deck loaded yet)".to_string()
    } else {
        let mut kind_counts: HashMap<String, usize> = HashMap::new();
        for id in deck_cards {
            if let Some(card) = app.kb.cards.get(id) {
                *kind_counts.entry(card.kind.clone()).or_default() += 1;
            }
        }
        let mut kind_list: Vec<(String, usize)> = kind_counts.into_iter().collect();
        kind_list.sort_by(|a, b| a.0.cmp(&b.0));
        kind_list
            .into_iter()
            .map(|(kind, count)| format!("{count} {kind}"))
            .collect::<Vec<_>>()
            .join(" · ")
    };

    let stat_kinds = ["Speed", "Stamina", "Power", "Guts", "Wit"];
    let mut stat_priority: Vec<(i32, usize, String)> = stat_kinds
        .iter()
        .enumerate()
        .map(|(i, kind)| {
            let metric = if deck_cards.is_empty() {
                uma.growth.get(i).copied().unwrap_or(0)
            } else {
                deck_cards
                    .iter()
                    .filter_map(|id| app.kb.cards.get(id))
                    .filter(|c| c.kind == *kind)
                    .count() as i32
            };
            (metric, i, (*kind).to_string())
        })
        .collect();
    stat_priority.sort_by_key(|(metric, i, _)| (*metric, *i));
    let stat_gaps: Vec<(String, usize)> = stat_priority
        .iter()
        .take(2)
        .map(|(_, i, kind)| (kind.clone(), *i))
        .collect();

    struct MissingDim {
        label: String,
        kind: u8,
    }
    let mut missing_aptitudes: Vec<String> = Vec::new();
    let mut missing_dims: Vec<MissingDim> = Vec::new();
    let mut check_dim = |label: &str, grade: &str, kind: u8| {
        if grade_rank(grade) < 7 {
            let text = format!("{label} ({grade} → A)");
            missing_aptitudes.push(text.clone());
            missing_dims.push(MissingDim {
                label: text,
                kind,
            });
        }
    };
    check_dim(t!("Surface"), uma.aptitude.surface(surface), 0);
    check_dim(t!("Distance"), uma.aptitude.distance(distance), 1);
    check_dim(t!("Style"), uma.aptitude.style(style), 2);

    let saved_parents = app.saved_parents();
    let owned_ids: HashSet<u32> = app.roster.umas.iter().map(|u| u.id).collect();
    let mut used_heuristic = false;
    let mut candidates: Vec<InheritanceCandidate> = Vec::new();
    for other in app.kb.umas.values() {
        if other.id == uma_id {
            continue;
        }
        if uma.chara_id != 0 && other.chara_id == uma.chara_id {
            continue;
        }
        let affinity_score_from_snapshot = use_umamoe
            .then_some(app.umamoe.snapshot.as_ref())
            .flatten()
            .and_then(|s| {
                s.affinity(uma.chara_id, other.chara_id)
                    .or_else(|| s.affinity(uma.id, other.id))
            });
        let exact = affinity_score_from_snapshot
            .or_else(|| affinity.lookup(uma.chara_id, uma.id, other.chara_id, other.id));
        let (affinity_score, affinity_exact) = match exact {
            Some(score) => (score, true),
            None => {
                used_heuristic = true;
                (aptitude_affinity(&uma.aptitude, &other.aptitude), false)
            }
        };
        let unique_fit = unique_fit_score(
            &app.kb,
            other.unique_skill,
            style,
            surface,
            distance,
        );
        let mut spark_labels: Vec<String> = Vec::new();
        let mut spark_score = 0;
        for missing in &missing_dims {
            let grade = match missing.kind {
                0 => other.aptitude.surface(surface),
                1 => other.aptitude.distance(distance),
                _ => other.aptitude.style(style),
            };
            if grade_rank(grade) >= 7 {
                let dimension = missing.label.split(" (").next().unwrap_or("Aptitude");
                spark_labels.push(tf!("Pink spark (aptitude): {} {}", dimension, grade));
                spark_score += 3;
            }
        }
        for (kind, idx) in &stat_gaps {
            let growth = other.growth.get(*idx).copied().unwrap_or(0);
            if growth > 0 {
                let label = tf!("Blue spark (stat): {} +{}%", kind, growth);
                if !spark_labels.contains(&label) {
                    spark_labels.push(label);
                }
                spark_score += (growth / 5).max(1);
            }
        }
        if unique_fit > 0
            && let Some(skill) = other.unique_skill
        {
            spark_labels.push(tf!("White spark (skill): {}", app.kb.skill_name(skill)));
        }
        let owned = owned_ids.contains(&other.id);
        let saved = saved_parents.iter().any(|line| line.contains(&other.name));
        let total_score = affinity_score * 10
            + unique_fit * 2
            + spark_score * 4
            + if owned { 2 } else { 0 }
            + if saved { 6 } else { 0 };
        let mut reasons = vec![tf!(
            "Affinity {} ({})",
            affinity_symbol(affinity_score),
            if affinity_exact { t!("data") } else { t!("heuristic") }
        )];
        if unique_fit > 0
            && let Some(skill) = other.unique_skill
        {
            reasons.push(tf!("Unique skill fits: {}", app.kb.skill_name(skill)));
        }
        for spark in spark_labels.iter().take(3) {
            if !reasons.contains(spark) {
                reasons.push(spark.clone());
            }
        }
        if saved {
            reasons.push(t!("Saved parent").to_string());
        } else if owned {
            reasons.push(t!("Owned").to_string());
        }
        candidates.push(InheritanceCandidate {
            uma_id: other.id,
            chara_id: other.chara_id,
            name: other.name.clone(),
            outfit: other.outfit.clone(),
            unique_skill: other.unique_skill,
            unique_fit,
            affinity: affinity_score,
            total_score,
            spark_labels,
            reasons,
            owned,
            saved,
            aptitude: other.aptitude.clone(),
        });
    }
    candidates.sort_by(|a, b| {
        b.total_score
            .cmp(&a.total_score)
            .then(a.uma_id.cmp(&b.uma_id))
    });
    let mut seen_chars: HashSet<u32> = HashSet::new();
    candidates.retain(|c| {
        let key = if c.chara_id != 0 { c.chara_id } else { c.uma_id };
        seen_chars.insert(key)
    });

    let mut data_sources: Vec<String> = Vec::new();
    if affinity.has_uma_moe() {
        data_sources.push("uma.moe affinity".to_string());
    }
    if affinity.has_master() {
        if master_source_labels.is_empty() {
            data_sources.push("master.mdb relations".to_string());
        } else {
            for label in master_source_labels {
                data_sources.push((*label).to_string());
            }
        }
    }
    if used_heuristic {
        data_sources.push("aptitude heuristic".to_string());
    }
    if !saved_parents.is_empty() {
        data_sources.push("account/parents.md".to_string());
    }
    if !deck_cards.is_empty() {
        data_sources.push("active deck".to_string());
    }

    let valid_uma_ids = app.kb.umas.keys().copied().collect();
    let uma_chara_ids = app
        .kb
        .umas
        .iter()
        .map(|(id, info)| (*id, info.chara_id))
        .collect();

    Some(InheritanceInput {
        trainee_id: uma_id,
        trainee_chara_id: uma.chara_id,
        trainee_name: uma.name.clone(),
        trainee_outfit: uma.outfit.clone(),
        style,
        surface,
        distance,
        lang: crate::lang::current(),
        deck_ids: deck_cards.to_vec(),
        deck_summary,
        missing_aptitudes,
        deck_stat_gaps: stat_gaps.into_iter().map(|(kind, _)| kind).collect(),
        data_sources,
        affinity,
        candidates,
        valid_uma_ids,
        uma_chara_ids,
        saved_parent_rows: saved_parents.clone(),
    })
}

fn pair_affinity(input: &InheritanceInput, a: &InheritanceCandidate, b: &InheritanceCandidate) -> i32 {
    input
        .affinity
        .lookup(a.chara_id, a.uma_id, b.chara_id, b.uma_id)
        .unwrap_or_else(|| aptitude_affinity(&a.aptitude, &b.aptitude))
}

fn pick_for(
    candidate: &InheritanceCandidate,
    trainee_id: u32,
    trainee_chara_id: u32,
    affinity: &AffinityData,
    reason_override: Option<&str>,
) -> LegacyPick {
    let score = affinity
        .lookup(
            trainee_chara_id,
            trainee_id,
            candidate.chara_id,
            candidate.uma_id,
        )
        .unwrap_or(candidate.affinity);
    LegacyPick {
        uma_id: candidate.uma_id,
        chara_id: candidate.chara_id,
        name: candidate.name.clone(),
        outfit: candidate.outfit.clone(),
        affinity_score: score,
        affinity_symbol: affinity_symbol(score),
        inherited_unique: candidate.unique_skill,
        sparks: candidate.spark_labels.clone(),
        owned: candidate.owned,
        saved: candidate.saved,
        reason: reason_override
            .map(str::to_string)
            .unwrap_or_else(|| candidate.reasons.join(" · ")),
        borrow_trainers: Vec::new(),
    }
}

fn local_baseline(input: &InheritanceInput) -> InheritanceResult {
    let limited = &input.candidates[..input.candidates.len().min(30)];
    let mut best: Option<(i32, usize, usize)> = None;
    for i in 0..limited.len() {
        for j in (i + 1)..limited.len() {
            let a = &limited[i];
            let b = &limited[j];
            if a.uma_id == b.uma_id {
                continue;
            }
            if a.chara_id != 0 && a.chara_id == b.chara_id {
                continue;
            }
            if a.uma_id == input.trainee_id || b.uma_id == input.trainee_id {
                continue;
            }
            let total = a.total_score
                + b.total_score
                + pair_affinity(input, a, b) * 10;
            if best.is_none_or(|(score, _, _)| total > score) {
                best = Some((total, i, j));
            }
        }
    }
    let mut parents = Vec::new();
    let mut pair_score = 0;
    let mut spark_plan: Vec<String> = Vec::new();
    if let Some((_, i, j)) = best {
        let a = &limited[i];
        let b = &limited[j];
        let mut picks = [
            pick_for(a, input.trainee_id, input.trainee_chara_id, &input.affinity, None),
            pick_for(b, input.trainee_id, input.trainee_chara_id, &input.affinity, None),
        ]
        .to_vec();
        picks.sort_by(|x, y| y.affinity_score.cmp(&x.affinity_score));
        pair_score = picks[0].affinity_score
            + picks[1].affinity_score
            + pair_affinity(input, a, b);
        for pick in &picks {
            for spark in &pick.sparks {
                if !spark_plan.contains(spark) {
                    spark_plan.push(spark.clone());
                }
            }
        }
        parents = picks;
    }
    let summary = if let (Some(p1), Some(p2)) = (parents.first(), parents.get(1)) {
        tf!(
            "Top legacy picks for {} [{}] at {} {} {}: {} [{}] and {} [{}]. Pair compatibility {} ({}).",
            input.trainee_name,
            input.trainee_outfit,
            input.distance.label(),
            input.surface.label(),
            input.style.short(),
            p1.name,
            p1.outfit,
            p2.name,
            p2.outfit,
            affinity_symbol(pair_score),
            pair_score
        )
    } else {
        t!("Not enough eligible parents to build a pair.").to_string()
    };
    InheritanceResult {
        parents,
        pair_affinity_score: pair_score,
        pair_affinity_symbol: affinity_symbol(pair_score),
        engine: InheritanceEngine::LocalBaseline,
        data_sources: input.data_sources.clone(),
        summary,
        spark_plan,
        ai_notice: None,
        api_notice: None,
    }
}

fn build_prompt(
    input: &InheritanceInput,
    thinking: Option<&crate::ai_thinking::ThinkingConfig>,
) -> (String, String) {
    let active_depth = thinking
        .filter(|cfg| cfg.advisor_active())
        .map(|cfg| cfg.depth);
    let schema = if active_depth.is_some() {
        r#"{"reasoning":{"gaps":"...","affinity_and_uniques":"...","pair_rule_check":"..."},"parents":[{"uma_id":123456,"reason":"short reason"},{"uma_id":123457,"reason":"short reason"}],"summary":"one paragraph","sparks":["Blue: ...","Pink: ..."]}"#
    } else {
        r#"{"parents":[{"uma_id":123456,"reason":"short reason"},{"uma_id":123457,"reason":"short reason"}],"summary":"one paragraph","sparks":["Blue: ...","Pink: ..."]}"#
    };
    let mut system = format!(
        "You are an Uma Musume inheritance advisor. Pick exactly two legacy Umamusume parents from the candidate list provided. Return ONLY a JSON object with this shape: {schema}. Never pick the trainee; pick two different characters; use only uma_id values from the candidate list."
    );
    if let Some(depth) = active_depth {
        system.push(' ');
        system.push_str(&crate::ai_thinking::advisor_reasoning_directive(
            depth,
            r#"{"gaps":"...","affinity_and_uniques":"...","pair_rule_check":"..."}"#,
        ));
    }
    system.push(' ');
    system.push_str(match input.lang {
        crate::lang::Lang::Vi => "Write \"summary\", every parent \"reason\", and the explanatory text in \"sparks\" in natural Vietnamese, while keeping official Umamusume, outfit, skill and race names along with community terms (Speed, Stamina, Power, Guts, Wit, Turf, Dirt, Front/Pace/Late/End, Blue/Pink/White spark, aptitude) in English.",
        crate::lang::Lang::En => "Write \"summary\", every parent \"reason\", and the explanatory text in \"sparks\" in concise English.",
    });
    let candidates: Vec<Value> = input
        .candidates
        .iter()
        .take(AI_CANDIDATE_LIMIT)
        .map(|c| {
            json!({
                "uma_id": c.uma_id,
                "name": c.name,
                "outfit": c.outfit,
                "affinity": c.affinity,
                "unique_fit": c.unique_fit,
                "sparks": c.spark_labels,
                "owned": c.owned,
                "saved": c.saved,
            })
        })
        .collect();
    let user = format!(
        "Trainee: {} [{}] (uma_id {}, chara_id {})\nGoal: style {} · surface {} · distance {}\nDeck: {} (ids {:?})\nAptitude gaps: {:?}\nDeck stat gaps: {:?}\nCandidates: {}",
        input.trainee_name,
        input.trainee_outfit,
        input.trainee_id,
        input.trainee_chara_id,
        input.style.short(),
        input.surface.label(),
        input.distance.label(),
        input.deck_summary,
        input.deck_ids,
        input.missing_aptitudes,
        input.deck_stat_gaps,
        serde_json::to_string(&candidates).unwrap_or_default()
    );
    (system, user)
}

fn claude_text(body: &Value) -> Option<String> {
    let blocks = body["content"].as_array()?;
    let mut text = String::new();
    for block in blocks {
        if block["type"].as_str() == Some("text")
            && let Some(part) = block["text"].as_str()
        {
            text.push_str(part);
        }
    }
    (!text.is_empty()).then_some(text)
}

fn google_text(body: &Value) -> Option<String> {
    let parts = body["candidates"][0]["content"]["parts"].as_array()?;
    let mut text = String::new();
    for part in parts {
        if part["thought"].as_bool() == Some(true) {
            continue;
        }
        if let Some(part) = part["text"].as_str() {
            text.push_str(part);
        }
    }
    (!text.trim().is_empty()).then_some(text)
}

fn google_response_text(body: &Value) -> Result<String, String> {
    if let Some(reason) = body["promptFeedback"]["blockReason"].as_str() {
        return Err(tf!("Gemini blocked the request ({}).", reason));
    }
    let finish = body["candidates"]
        .as_array()
        .and_then(|candidates| candidates.first())
        .and_then(|candidate| candidate["finishReason"].as_str());
    if let Some(reason) = finish {
        match reason {
            "MAX_TOKENS" => {
                return Err(t!(
                    "Gemini ran out of output tokens (MAX_TOKENS) before finishing its answer."
                )
                .to_string());
            }
            "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
            | "IMAGE_SAFETY" => {
                return Err(tf!("Gemini blocked the answer ({}).", reason));
            }
            _ => {}
        }
    }
    match google_text(body) {
        Some(text) => Ok(text),
        None => match finish {
            Some(reason) => Err(tf!("Gemini returned no text (finish reason: {}).", reason)),
            None => Err(t!("The AI returned no text.").to_string()),
        },
    }
}

fn gemini_rejected_json_mime(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("responsemimetype")
        || lower.contains("response_mime_type")
        || lower.contains("response mime type")
}

fn ollama_empty_response_error(value: &Value, max_tokens: u32) -> String {
    if value["done_reason"]
        .as_str()
        .is_some_and(|reason| reason.eq_ignore_ascii_case("length"))
    {
        return tf!(
            "Ollama ran out of output tokens (num_predict {}) before finishing its answer.",
            max_tokens
        );
    }
    if value["message"]["thinking"]
        .as_str()
        .is_some_and(|thinking| !thinking.trim().is_empty())
    {
        return t!("Ollama returned only reasoning and no answer text.").to_string();
    }
    t!("Ollama returned no message text.").to_string()
}

/// Provider-aware output budget: Gemini thinking models get a floor that leaves room for both
/// reasoning tokens and the JSON answer.
pub(crate) fn effective_max_tokens(provider: &AiProviderConfig, requested: u32) -> u32 {
    match provider {
        AiProviderConfig::Google { .. } => requested.max(AI_GEMINI_MIN_OUTPUT_TOKENS),
        _ => requested,
    }
}

fn api_error(status: u32, body: &str) -> String {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .map(str::to_string)
                .or_else(|| v["error"].as_str().map(str::to_string))
        })
        .unwrap_or_else(|| "unknown error".to_string());
    tf!(
        "API error {}: {}",
        status,
        ai_security::redact_secrets(&message)
    )
}

/// One single-turn completion request against a configured provider with an explicit token
/// budget and timeout in seconds. Shared by the inheritance and deep deck advisors.
pub(crate) fn ai_request_text_with_limit(
    provider: &AiProviderConfig,
    system: &str,
    user: &str,
    max_tokens: u32,
    timeout_secs: u64,
) -> Result<String, String> {
    ai_request_text_with_thinking(provider, system, user, max_tokens, timeout_secs, None)
}

/// Thinking-aware single-turn completion request used by logic-heavy background advisors.
pub(crate) fn ai_request_text_with_thinking(
    provider: &AiProviderConfig,
    system: &str,
    user: &str,
    max_tokens: u32,
    timeout_secs: u64,
    thinking: Option<&crate::ai_thinking::ThinkingConfig>,
) -> Result<String, String> {
    ai_request_text_with_options(
        provider,
        system,
        user,
        max_tokens,
        timeout_secs,
        thinking,
        false,
        None,
    )
}

/// Web search capability for an advisor `AiProviderConfig`.
pub(crate) fn provider_search_capability(
    provider: &AiProviderConfig,
) -> crate::ai_search::SearchCapability {
    match provider {
        AiProviderConfig::Claude { model, .. } => crate::ai_search::claude_search_capability(model),
        AiProviderConfig::Google { model, .. } => crate::ai_search::gemini_search_capability(model),
        AiProviderConfig::CommandCode { model, .. } => {
            crate::ai_search::commandcode_search_capability(model)
        }
        AiProviderConfig::Ollama { model, .. } => crate::ai_search::ollama_search_capability(model),
        AiProviderConfig::OpenCode { model, .. } => {
            crate::ai_search::opencode_search_capability(model)
        }
    }
}

/// Resolves native search vs. one focused privacy-scrubbed SerpAPI query for AI advisors.
pub(crate) fn maybe_fetch_online_advisor_context(
    provider: &AiProviderConfig,
    search: crate::ai_search::SearchConfig,
    serpapi_key: Option<&SecretString>,
    query: &str,
    lang: crate::lang::Lang,
    privacy: &PrivacyOptions,
) -> (bool, Option<String>) {
    let cap = provider_search_capability(provider);
    let effective = search.resolve_for_advisor(cap, serpapi_key.is_some());
    match effective {
        crate::ai_search::EffectiveSearch::Native => (true, None),
        crate::ai_search::EffectiveSearch::SerpApi => {
            let Some(key) = serpapi_key else {
                return (false, None);
            };
            let cancel = WinHttpCancelHandle::default();
            let context = crate::ai_search::serpapi_search(query, lang, 4, key, privacy, &cancel)
                .ok()
                .filter(|items| !items.is_empty())
                .map(|items| crate::ai_search::format_results_for_advisor(&items));
            (false, context)
        }
        crate::ai_search::EffectiveSearch::MissingThirdPartyKey
        | crate::ai_search::EffectiveSearch::Off => (false, None),
    }
}

/// Thinking-, search-, and cancellation-aware single-turn completion request for background
/// advisors.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ai_request_text_with_options(
    provider: &AiProviderConfig,
    system: &str,
    user: &str,
    max_tokens: u32,
    timeout_secs: u64,
    thinking: Option<&crate::ai_thinking::ThinkingConfig>,
    use_native_search: bool,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<String, String> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(t!("Analysis cancelled.").to_string());
    }
    let timeout_secs = timeout_secs.max(1);
    let timeout_secs_u32 = timeout_secs.min(u64::from(u32::MAX)) as u32;
    let active_depth = thinking
        .filter(|cfg| cfg.advisor_active())
        .map(|cfg| cfg.depth);
    let explicit_off = thinking.is_some_and(|cfg| !cfg.advisor_active());
    let max_tokens = effective_max_tokens(provider, max_tokens);
    match provider {
        AiProviderConfig::Claude { auth, model } => {
            let native = crate::ask::MODELS
                .iter()
                .find(|(id, _, _, _)| *id == model)
                .is_some_and(|(_, _, _, updates)| *updates);
            let mut token_budget = max_tokens;
            let mut body = json!({
                "model": model,
                "max_tokens": token_budget,
                "system": system,
                "messages": [{"role": "user", "content": user}],
            });
            if native && let Some(depth) = active_depth {
                token_budget =
                    token_budget.saturating_add(crate::ai_thinking::advisor_reasoning_room(depth));
                body["max_tokens"] = json!(token_budget);
                body["thinking"] = json!({"type": "adaptive"});
            }
            let mut send_search = use_native_search;
            if send_search {
                body["tools"] = json!([{
                    "type": "web_search_20250305",
                    "name": "web_search",
                    "max_uses": 3
                }]);
            }
            loop {
                let request = Request {
                    host: ProviderHost::Anthropic,
                    path: ai_security::PATH_MESSAGES.to_string(),
                    body: Some(body.to_string()),
                    auth: auth.kind(),
                    betas: Vec::new(),
                    extra_headers: Vec::new(),
                };
                let cancel = WinHttpCancelHandle::default();
                let (response, response_body) = ai_security::fetch(request, &cancel)?;
                if response.ok() {
                    let parsed: Value = serde_json::from_str(&response_body)
                        .map_err(|e| tf!("invalid Claude API JSON: {}", e))?;
                    return claude_text(&parsed)
                        .ok_or_else(|| t!("The AI returned no text.").to_string());
                }
                if send_search && response.status == 400 {
                    let lower = response_body.to_ascii_lowercase();
                    if lower.contains("web_search") || lower.contains("web search") {
                        if let Some(obj) = body.as_object_mut() {
                            obj.remove("tools");
                        }
                        send_search = false;
                        continue;
                    }
                }
                return Err(api_error(response.status, &response_body));
            }
        }
        AiProviderConfig::Google { key, model } => {
            let id = crate::ask_gemini::sanitize_model(model)?;
            if let Some(spec) = crate::ask_gemini::catalog_spec(&id)
                && let crate::ask_gemini::ModelLifecycle::Retired {
                    shutdown,
                    replacement,
                } = spec.lifecycle
            {
                return Err(tf!(
                    "{} was shut down in {} and no longer works on the Google API (HTTP 404). Switch to {} in Settings → AI assistant.",
                    spec.id,
                    shutdown,
                    replacement
                ));
            }
            let path = format!("/v1beta/models/{id}:generateContent");
            let mut json_mime = true;
            let mut send_search = use_native_search;
            let cap = crate::ai_thinking::gemini_thinking_capability(&id);
            let mut send_thinking: Option<Option<crate::ai_thinking::ThinkingDepth>> =
                match (cap, active_depth, explicit_off) {
                    (crate::ai_thinking::ThinkingCapability::AlwaysOn, depth, _) => {
                        Some(Some(depth.unwrap_or_default()))
                    }
                    (crate::ai_thinking::ThinkingCapability::OptionalNative, Some(depth), _) => {
                        Some(Some(depth))
                    }
                    (crate::ai_thinking::ThinkingCapability::OptionalNative, None, true) => {
                        Some(None)
                    }
                    _ => None,
                };
            let token_budget = match send_thinking {
                Some(Some(depth)) => {
                    crate::ai_thinking::gemini_advisor_max_tokens(depth, max_tokens)
                }
                _ => max_tokens,
            };
            loop {
                let mut generation = json!({"maxOutputTokens": token_budget});
                if json_mime {
                    generation["responseMimeType"] = json!(AI_GEMINI_JSON_MIME);
                }
                let thinking_req = match send_thinking {
                    Some(Some(depth)) => crate::ask_gemini::GeminiThinkingRequest::Enabled(depth),
                    Some(None) => crate::ask_gemini::GeminiThinkingRequest::Disabled,
                    None => crate::ask_gemini::GeminiThinkingRequest::Omit,
                };
                if let Some(cfg) = crate::ask_gemini::build_thinking_config(&id, thinking_req, false)
                {
                    generation["thinkingConfig"] = cfg;
                }
                let mut body = json!({
                    "systemInstruction": {"parts": [{"text": system}]},
                    "contents": [{"role": "user", "parts": [{"text": user}]}],
                    "generationConfig": generation,
                });
                if send_search {
                    body["tools"] = json!([{"google_search": {}}]);
                }
                let request = Request {
                    host: ProviderHost::Google,
                    path: path.clone(),
                    body: Some(body.to_string()),
                    auth: AuthKind::GoogleApiKey(key.clone()),
                    betas: Vec::new(),
                    extra_headers: Vec::new(),
                };
                let cancel = WinHttpCancelHandle::default();
                let (response, response_body) = ai_security::fetch(request, &cancel)?;
                if response.ok() {
                    let parsed: Value = serde_json::from_str(&response_body)
                        .map_err(|e| tf!("invalid Gemini API JSON: {}", e))?;
                    return google_response_text(&parsed);
                }
                if send_search
                    && response.status == 400
                    && crate::ask_gemini::gemini_rejected_combined_search(&response_body)
                {
                    send_search = false;
                    continue;
                }
                if response.status == 400
                    && send_thinking.is_some()
                    && crate::ask_gemini::gemini_rejected_thinking_config(&response_body)
                {
                    send_thinking = None;
                    continue;
                }
                if json_mime
                    && response.status == 400
                    && gemini_rejected_json_mime(&response_body)
                {
                    json_mime = false;
                    continue;
                }
                return Err(api_error(response.status, &response_body));
            }
        }
        AiProviderConfig::CommandCode {
            key,
            model,
            supported_endpoints,
        } => {
            let cap = crate::ai_thinking::commandcode_thinking_capability(model);
            let thinking_depth = match (cap, active_depth) {
                (crate::ai_thinking::ThinkingCapability::AlwaysOn, depth) => {
                    Some(depth.unwrap_or_default())
                }
                (crate::ai_thinking::ThinkingCapability::OptionalNative, Some(depth)) => {
                    Some(depth)
                }
                _ => None,
            };
            let budget = if let Some(depth) = thinking_depth {
                max_tokens.saturating_add(crate::ai_thinking::advisor_reasoning_room(depth))
            } else {
                max_tokens
            };
            crate::ask_commandcode::request_text(
                key,
                model,
                supported_endpoints,
                system,
                user,
                budget,
                thinking_depth,
                cancel,
            )
        }
        AiProviderConfig::Ollama {
            base_url,
            model,
            num_ctx,
        } => {
            let tag = crate::ask_opencode::ollama_tag(model);
            let ctx = crate::ask_opencode::effective_num_ctx(*num_ctx);
            let cap = crate::ai_thinking::ollama_thinking_capability(None, &tag);
            let native = cap.supports_native();
            let token_budget = if native && let Some(depth) = active_depth {
                max_tokens.saturating_add(crate::ai_thinking::advisor_reasoning_room(depth))
            } else if cap.is_always_on() {
                max_tokens.saturating_add(crate::ai_thinking::advisor_reasoning_room(
                    crate::ai_thinking::ThinkingDepth::default(),
                ))
            } else {
                max_tokens
            };
            let mut body = json!({
                "model": tag,
                "stream": false,
                "format": "json",
                "options": {"num_ctx": ctx, "num_predict": token_budget},
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": user}
                ],
            });
            match cap {
                crate::ai_thinking::ThinkingCapability::AlwaysOn => {
                    body["think"] = json!(true);
                }
                crate::ai_thinking::ThinkingCapability::OptionalNative => {
                    if active_depth.is_some() {
                        body["think"] = json!(true);
                    } else if explicit_off {
                        body["think"] = json!(false);
                    }
                }
                crate::ai_thinking::ThinkingCapability::SimulatedOnly => {}
            }
            let base = crate::ask_opencode::normalize_base_url(base_url);
            let value = curl_json_post(
                &format!("{base}/api/chat"),
                &body.to_string(),
                timeout_secs_u32,
            )?;
            let content = value["message"]["content"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match content {
                Some(text) => Ok(text.to_string()),
                None => Err(ollama_empty_response_error(&value, token_budget)),
            }
        }
        AiProviderConfig::OpenCode { exe, model, .. } => {
            run_opencode_blocking(exe, model, system, user, timeout_secs, cancel)
        }
    }
}

fn curl_json_post(url: &str, body: &str, max_secs: u32) -> Result<Value, String> {
    use std::io::Write;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(t!("The Ollama URL must use http or https.").to_string());
    }
    let mut cmd = std::process::Command::new("curl.exe");
    cmd.args([
        "--silent",
        "--show-error",
        "--fail",
        "--proto",
        "=http,https",
        "--max-redirs",
        "0",
        "--connect-timeout",
        "4",
        "--max-time",
    ])
    .arg(max_secs.to_string())
    .args([
        "-H",
        "Content-Type: application/json",
        "-X",
        "POST",
        "--data-binary",
        "@-",
    ])
    .arg(url);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    crate::ask::hidden(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| tf!("couldn't run curl.exe for Ollama: {}", e))?;
    let stdin_error = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(body.as_bytes()).err(),
        None => None,
    };
    let out = child
        .wait_with_output()
        .map_err(|e| tf!("couldn't run curl.exe for Ollama: {}", e))?;
    if !out.status.success() {
        let err = crate::ask_opencode::strip_ansi(&String::from_utf8_lossy(&out.stderr))
            .trim()
            .to_string();
        return Err(if err.is_empty() {
            t!("Ollama isn't running on this server URL").to_string()
        } else {
            err
        });
    }
    if let Some(error) = stdin_error {
        return Err(tf!("couldn't run curl.exe for Ollama: {}", error));
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|e| tf!("Ollama returned invalid JSON: {}", e))
}

/// RAII empty per-request sandbox directory under `%APPDATA%\UmaYu\cache\ai_req\run-<hex>\`,
/// secured with an owner-only ACL and removed recursively when the advisor call ends.
struct TempAdvisorSandbox(PathBuf);

impl TempAdvisorSandbox {
    fn create() -> Result<Self, String> {
        let base = crate::settings::path()
            .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir);
        Self::create_in(&base.join("cache").join("ai_req"))
    }

    fn create_in(parent: &std::path::Path) -> Result<Self, String> {
        let dir = parent.join(format!("run-{}", crate::ai_security::random_hex(8)));
        std::fs::create_dir_all(&dir)
            .map_err(|e| tf!("couldn't create the AI request folder: {}", e))?;
        let guard = Self(dir);
        crate::win32::restrict_dir_to_current_user(&guard.0)
            .map_err(|e| tf!("couldn't secure the AI request folder: {}", e))?;
        Ok(guard)
    }

    fn dir(&self) -> &std::path::Path {
        &self.0
    }

    #[cfg(test)]
    fn write_request_file(&self, payload: &str) -> Result<PathBuf, String> {
        let path = self.0.join("request.json");
        std::fs::write(&path, payload.as_bytes())
            .map_err(|e| tf!("couldn't write the AI request file: {}", e))?;
        Ok(path)
    }
}

impl Drop for TempAdvisorSandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn stop_opencode_process(child: &Arc<Mutex<Option<crate::ask_opencode::OcProcess>>>) {
    if let Ok(mut guard) = child.lock()
        && let Some(mut proc) = guard.take()
    {
        proc.terminate_and_wait();
    }
}

fn drain_opencode_advisor_events(
    rx: &Receiver<OcEvent>,
    deadline: Instant,
    cancel: Option<&Arc<AtomicBool>>,
    on_stop: impl FnOnce(),
) -> Result<String, String> {
    let mut text = String::new();
    let mut errors = String::new();
    let mut tool_calls = 0usize;
    let is_cancelled = || cancel.is_some_and(|flag| flag.load(Ordering::Relaxed));
    loop {
        if is_cancelled() {
            on_stop();
            return Err(t!("Analysis cancelled.").to_string());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            on_stop();
            return Err(t!("OpenCode timed out.").to_string());
        }
        match rx.recv_timeout(left.min(OPENCODE_ADVISOR_POLL_INTERVAL)) {
            Ok(OcEvent::Text(part)) => text.push_str(&part),
            Ok(OcEvent::Tool(_)) => {
                tool_calls += 1;
                if tool_calls > OPENCODE_ADVISOR_MAX_TOOLS {
                    on_stop();
                    return Err(t!(
                        "OpenCode tried to call tools during a one-shot analysis and was stopped."
                    )
                    .to_string());
                }
            }
            Ok(OcEvent::Error(err)) => errors.push_str(&err),
            Ok(OcEvent::FatalError(err)) => {
                on_stop();
                return Err(crate::ask_opencode::format_fatal_error(&err));
            }
            Ok(OcEvent::Done(result)) => {
                return match result {
                    Ok(()) if !text.trim().is_empty() => Ok(text),
                    Ok(()) => Err(t!("OpenCode returned no text.").to_string()),
                    Err(err) if errors.is_empty() => Err(err),
                    Err(err) => Err(format!("{errors} {err}")),
                };
            }
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(t!("OpenCode stopped.").to_string());
            }
        }
    }
}

fn run_opencode_blocking(
    exe: &std::path::Path,
    model: &str,
    system: &str,
    user: &str,
    timeout_secs: u64,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<String, String> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(t!("Analysis cancelled.").to_string());
    }
    let payload = serde_json::to_string(&json!({
        "instructions": system,
        "request": user,
    }))
    .map_err(|e| tf!("couldn't prepare the AI request file: {}", e))?;
    let stdin_payload = format!("{OPENCODE_ADVISOR_PROMPT}\n\n{payload}");
    // Declare `sandbox` before `child` so Rust drops/stops the process tree before removing files.
    let sandbox = TempAdvisorSandbox::create()?;
    let child = Arc::new(Mutex::new(None));
    let rx = crate::ask_opencode::advisor_ask(
        exe.to_path_buf(),
        sandbox.dir().to_path_buf(),
        model.to_string(),
        stdin_payload,
        child.clone(),
        || {},
    );
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    drain_opencode_advisor_events(&rx, deadline, cancel, || stop_opencode_process(&child))
}

fn fenced_blocks(text: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let body = match after.find('\n') {
            Some(line_end) if !after[..line_end].contains('{') => &after[line_end + 1..],
            _ => after,
        };
        let Some(end) = body.find("```") else {
            break;
        };
        blocks.push(&body[..end]);
        rest = &body[end + 3..];
    }
    blocks
}

fn balanced_objects(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        let start = i;
        let mut depth = 0i32;
        let mut in_string = false;
        let mut escaped = false;
        let mut end = None;
        let mut j = i;
        while j < bytes.len() {
            let byte = bytes[j];
            if in_string {
                if escaped {
                    escaped = false;
                } else if byte == b'\\' {
                    escaped = true;
                } else if byte == b'"' {
                    in_string = false;
                }
            } else {
                match byte {
                    b'"' => in_string = true,
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(j);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            j += 1;
        }
        match end {
            Some(end) => {
                ranges.push((start, end));
                i = end + 1;
            }
            None => i = start + 1,
        }
    }
    ranges
}

pub(crate) fn extract_json_object(text: &str) -> Result<Value, String> {
    let trimmed = text.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed)
        && value.is_object()
    {
        return Ok(value);
    }
    let mut last_error: Option<String> = None;
    for candidate in fenced_blocks(text).into_iter().chain(std::iter::once(text)) {
        for (start, end) in balanced_objects(candidate) {
            match serde_json::from_str::<Value>(&candidate[start..=end]) {
                Ok(value) if value.is_object() => return Ok(value),
                Ok(_) => {}
                Err(error) => {
                    if last_error.is_none() {
                        last_error = Some(error.to_string());
                    }
                }
            }
        }
    }
    if let Some(error) = last_error {
        return Err(tf!("The AI reply was not valid JSON: {}", error));
    }
    if text.contains('{') {
        return Err(t!("The AI reply did not contain a complete JSON object.").to_string());
    }
    Err(t!("The AI reply did not contain a JSON object.").to_string())
}

fn reply_parent_ids(value: &Value) -> Result<Vec<(u32, Option<String>)>, String> {
    let parents = value
        .get("parents")
        .and_then(Value::as_array)
        .ok_or_else(|| t!("The AI reply is missing the parents list.").to_string())?;
    let mut out = Vec::new();
    for item in parents {
        let (id, reason) = match item {
            Value::Number(n) => (n.as_u64().and_then(|v| u32::try_from(v).ok()), None),
            Value::String(s) => (s.trim().parse::<u32>().ok(), None),
            Value::Object(map) => {
                let id = ["uma_id", "chara_id", "id", "outfit_id"]
                    .iter()
                    .find_map(|key| {
                        map.get(*key).and_then(|v| {
                            v.as_u64()
                                .and_then(|n| u32::try_from(n).ok())
                                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u32>().ok()))
                        })
                    });
                let reason = map
                    .get("reason")
                    .or_else(|| map.get("note"))
                    .or_else(|| map.get("why"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                (id, reason)
            }
            _ => (None, None),
        };
        let id = id.ok_or_else(|| t!("The AI reply has a parent without an id.").to_string())?;
        out.push((id, reason));
    }
    Ok(out)
}

fn parse_ai_reply(
    text: &str,
    input: &InheritanceInput,
    provider: &AiProviderConfig,
    baseline: &InheritanceResult,
) -> Result<InheritanceResult, String> {
    let value = extract_json_object(text)?;
    let raw_parents = reply_parent_ids(&value)?;
    if raw_parents.len() < 2 {
        return Err(t!("The AI reply must name exactly two parents.").to_string());
    }
    let mut picks: Vec<LegacyPick> = Vec::new();
    let mut chosen_chars: HashSet<u32> = HashSet::new();
    let mut chosen_ids: HashSet<u32> = HashSet::new();
    for (id, reason) in raw_parents.into_iter().take(2) {
        if id == input.trainee_id {
            return Err(t!("The AI picked the trainee herself.").to_string());
        }
        if !input.valid_uma_ids.contains(&id) {
            return Err(tf!("The AI named unknown uma_id {}.", id));
        }
        let chara_from_kb = input.uma_chara_ids.get(&id).copied().unwrap_or(0);
        if input.trainee_chara_id != 0 && chara_from_kb == input.trainee_chara_id {
            return Err(t!("The AI picked the trainee's own character.").to_string());
        }
        if !chosen_ids.insert(id) {
            return Err(t!("The AI named the same parent twice.").to_string());
        }
        let candidate = input
            .candidates
            .iter()
            .find(|c| c.uma_id == id)
            .or_else(|| {
                input
                    .candidates
                    .iter()
                    .find(|c| c.chara_id != 0 && c.chara_id == chara_from_kb)
            })
            .ok_or_else(|| tf!("The AI named unknown uma_id {}.", id))?;
        if candidate.chara_id != 0 && !chosen_chars.insert(candidate.chara_id) {
            return Err(t!("The AI picked two outfits of one character.").to_string());
        }
        picks.push(pick_for(
            candidate,
            input.trainee_id,
            input.trainee_chara_id,
            &input.affinity,
            reason.as_deref(),
        ));
    }
    if picks.len() != 2 {
        return Err(t!("The AI reply must name exactly two parents.").to_string());
    }
    let (p1, p2) = (&picks[0], &picks[1]);
    let pair = input
        .affinity
        .lookup(p1.chara_id, p1.uma_id, p2.chara_id, p2.uma_id)
        .unwrap_or(baseline.pair_affinity_score
            - baseline_parent_sum(baseline));
    let pair_score = p1.affinity_score + p2.affinity_score + pair;
    let summary = value
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| baseline.summary.clone());
    let ai_sparks: Vec<String> = value
        .get("sparks")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let spark_plan = if ai_sparks.is_empty() {
        baseline.spark_plan.clone()
    } else {
        ai_sparks
    };
    let (provider_name, model) = provider.label();
    let mut data_sources = input.data_sources.clone();
    data_sources.push("AI analysis".to_string());
    Ok(InheritanceResult {
        parents: picks,
        pair_affinity_score: pair_score,
        pair_affinity_symbol: affinity_symbol(pair_score),
        engine: InheritanceEngine::Ai {
            provider: provider_name,
            model,
        },
        data_sources,
        summary,
        spark_plan,
        ai_notice: None,
        api_notice: baseline.api_notice.clone(),
    })
}

fn baseline_parent_sum(result: &InheritanceResult) -> i32 {
    result
        .parents
        .iter()
        .map(|p| p.affinity_score)
        .sum::<i32>()
}

fn fallback_result(mut baseline: InheritanceResult, error: String) -> InheritanceResult {
    baseline.engine = InheritanceEngine::LocalBaseline;
    baseline.ai_notice = Some(tf!(
        "AI analysis unavailable; using the local baseline: {}",
        error
    ));
    baseline
}

fn matches_parent(candidate: &InheritanceCandidate, parent_id: u32) -> bool {
    candidate.uma_id == parent_id || (candidate.chara_id != 0 && candidate.chara_id == parent_id)
}

/// The 4-digit character id the uma.moe search filters on, from the 6-digit outfit id when the
/// knowledge data has no character id.
fn trainee_chara_id(input: &InheritanceInput) -> u32 {
    if input.trainee_chara_id != 0 {
        input.trainee_chara_id
    } else {
        input.trainee_id / 100
    }
}

/// Lists up to three trainers under each parent: the exact outfit first, then the highest
/// affinity and white-spark count. `account/parents.md` supplies one when uma.moe has none.
fn attach_borrow_trainers(
    picks: &mut [LegacyPick],
    pool: &[BorrowableTrainer],
    saved_rows: &[String],
) {
    for pick in picks.iter_mut() {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut trainers: Vec<BorrowableTrainer> = pool
            .iter()
            .filter(|t| t.main_parent_id == pick.uma_id
                || (pick.chara_id != 0 && t.main_parent_id == pick.chara_id))
            .filter(|t| seen.insert(t.account_id.as_str()))
            .cloned()
            .collect();
        trainers.sort_by(|a, b| {
            let exact = |t: &BorrowableTrainer| t.main_parent_id == pick.uma_id;
            exact(b)
                .cmp(&exact(a))
                .then(
                    b.affinity_score
                        .unwrap_or(0)
                        .cmp(&a.affinity_score.unwrap_or(0)),
                )
                .then(b.white_count.cmp(&a.white_count))
                .then(a.account_id.cmp(&b.account_id))
        });
        trainers.truncate(BORROW_TRAINERS_PER_PARENT);
        if trainers.is_empty()
            && let Some(account_id) = saved_rows
                .iter()
                .find(|row| row.contains(&pick.name))
                .and_then(|row| crate::umamoe::trainer_id_from_text(row))
        {
            trainers.push(BorrowableTrainer {
                account_id,
                main_parent_id: pick.uma_id,
                source: BorrowSource::SavedParents,
                ..Default::default()
            });
        }
        pick.borrow_trainers = trainers;
    }
}

/// Runs the advisor on a background thread: local baseline first, then the configured AI model
/// when present. Invalid AI replies, HTTP errors and timeouts fall back cleanly to the baseline.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_analysis(
    ctx: &eframe::egui::Context,
    input: InheritanceInput,
    provider: Option<AiProviderConfig>,
    privacy: PrivacyOptions,
    umamoe_key: Option<SecretString>,
    thinking: crate::ai_thinking::ThinkingConfig,
    search: crate::ai_search::SearchConfig,
    serpapi_key: Option<SecretString>,
    cancel: Arc<AtomicBool>,
) -> Receiver<InheritanceResult> {
    let (tx, rx) = std::sync::mpsc::channel();
    let wake = ctx.clone();
    std::thread::spawn(move || {
        let mut input = input;
        let mut api_notice: Option<String> = None;
        let mut borrow_pool: Vec<BorrowableTrainer> = Vec::new();
        if let Some(key) = &umamoe_key {
            match crate::umamoe::fetch_parent_candidates(key, trainee_chara_id(&input)) {
                Ok(candidates) if !candidates.is_empty() => {
                    let mut matched = 0;
                    for candidate in &candidates {
                        let Some(entry) = input
                            .candidates
                            .iter_mut()
                            .find(|c| matches_parent(c, candidate.uma_id))
                        else {
                            continue;
                        };
                        entry.total_score += candidate.score.clamp(-5, 20) * 3;
                        let note = if candidate.note.is_empty() {
                            tf!("uma.moe API candidate (score {})", candidate.score)
                        } else {
                            tf!(
                                "uma.moe API candidate (score {}): {}",
                                candidate.score,
                                candidate.note
                            )
                        };
                        if !entry.reasons.contains(&note) {
                            entry.reasons.push(note);
                        }
                        matched += 1;
                    }
                    borrow_pool.extend(candidates.iter().filter_map(|c| c.trainer()));
                    if matched > 0 {
                        input.candidates.sort_by(|a, b| {
                            b.total_score
                                .cmp(&a.total_score)
                                .then(a.uma_id.cmp(&b.uma_id))
                        });
                        let label = "uma.moe API".to_string();
                        if !input.data_sources.contains(&label) {
                            input.data_sources.push(label);
                        }
                    }
                }
                Ok(_) => {}
                Err(error) => api_notice = Some(error),
            }
        }
        let mut baseline = local_baseline(&input);
        baseline.api_notice = api_notice;
        let mut result = if cancel.load(Ordering::Relaxed) {
            fallback_result(baseline, t!("Analysis cancelled.").to_string())
        } else if let Some(provider) = provider {
            let query = format!(
                "{} umamusume global inheritance parents sparks {} {}",
                input.trainee_name,
                input.distance.label(),
                input.style.label()
            );
            let (use_native_search, online_ctx) = maybe_fetch_online_advisor_context(
                &provider,
                search,
                serpapi_key.as_ref(),
                &query,
                input.lang,
                &privacy,
            );
            let (mut system, mut user) = build_prompt(&input, Some(&thinking));
            if use_native_search {
                system.push('\n');
                system.push_str(crate::ai_search::advisor_native_search_note());
            } else if let Some(ctx_text) = online_ctx {
                user.push_str("\n\nOnline meta context (online search, verify against candidates):\n");
                user.push_str(&ctx_text);
            }
            let system = privacy.apply(&system);
            let user = privacy.apply(&user);
            match ai_request_text_with_options(
                &provider,
                &system,
                &user,
                AI_MAX_TOKENS,
                AI_DEFAULT_TIMEOUT_SECS,
                Some(&thinking),
                use_native_search,
                Some(&cancel),
            ) {
                Ok(text) => match parse_ai_reply(&text, &input, &provider, &baseline) {
                    Ok(result) => result,
                    Err(error) => fallback_result(baseline, error),
                },
                Err(error) => fallback_result(baseline, error),
            }
        } else {
            baseline
        };
        attach_borrow_trainers(
            &mut result.parents,
            &borrow_pool,
            &input.saved_parent_rows,
        );
        if let Some(key) = &umamoe_key
            && result.parents.iter().any(|p| p.borrow_trainers.is_empty())
        {
            let chara_ids: Vec<u32> = result
                .parents
                .iter()
                .filter(|p| p.borrow_trainers.is_empty())
                .map(|p| p.chara_id)
                .collect();
            let uma_ids: Vec<u32> = result
                .parents
                .iter()
                .filter(|p| p.borrow_trainers.is_empty())
                .map(|p| p.uma_id)
                .collect();
            match crate::umamoe::fetch_trainers_for_parents(
                key,
                trainee_chara_id(&input),
                &chara_ids,
                &uma_ids,
            ) {
                Ok(trainers) => {
                    borrow_pool.extend(trainers);
                    attach_borrow_trainers(
                        &mut result.parents,
                        &borrow_pool,
                        &input.saved_parent_rows,
                    );
                }
                Err(error) => {
                    if result.api_notice.is_none() {
                        result.api_notice = Some(error);
                    }
                }
            }
        }
        let _ = tx.send(result);
        wake.request_repaint();
    });
    rx
}

/// Chooses the AI provider automatically: the active Ask backend first, then any configured
/// Claude API, Google Gemini API, Ollama or OpenCode backend.
pub(crate) fn detect_ai_provider(app: &App) -> Option<AiProviderConfig> {
    let claude = || {
        app.ask.claude_auth().map(|auth| AiProviderConfig::Claude {
            auth,
            model: app.ask.claude_model_id().to_string(),
        })
    };
    let google = || {
        app.ask.google_key().map(|key| AiProviderConfig::Google {
            key,
            model: app.ask.google.model.clone(),
        })
    };
    let commandcode = || {
        app.ask.commandcode_key().map(|key| {
            let model = app.ask.commandcode.model.clone();
            let supported_endpoints = app
                .ask
                .commandcode
                .discovered_models
                .iter()
                .find(|m| m.id == model)
                .map(|m| m.supported_endpoints.clone())
                .unwrap_or_default();
            AiProviderConfig::CommandCode {
                key,
                model,
                supported_endpoints,
            }
        })
    };
    let ollama = || {
        let model = crate::ask_opencode::ollama_tag(&app.ask.ollama.model).to_string();
        if model.is_empty() {
            return None;
        }
        let (base_url, _) = crate::ask_opencode::validate_ollama_url(
            &app.ask.ollama.base_url,
            ai_security::ollama_allow_remote(),
        )
        .ok()?;
        Some(AiProviderConfig::Ollama {
            base_url,
            model,
            num_ctx: app.ask.ollama_num_ctx(),
        })
    };
    let opencode = || {
        let _ = app.root.as_ref()?;
        let exe = app.ask.oc.exe.clone()?;
        let model = app.ask.oc.model.trim().to_string();
        let model = if model.is_empty() {
            crate::ask_opencode::DEFAULT_MODEL.to_string()
        } else {
            model
        };
        Some(AiProviderConfig::OpenCode { exe, model })
    };
    let candidates: [Box<dyn Fn() -> Option<AiProviderConfig>>; 5] = [
        Box::new(claude),
        Box::new(google),
        Box::new(ollama),
        Box::new(opencode),
        Box::new(commandcode),
    ];
    let order: [usize; 5] = match app.ask.backend {
        Backend::ClaudeApi => [0, 1, 4, 2, 3],
        Backend::GoogleApi => [1, 0, 4, 2, 3],
        Backend::CommandCode => [4, 0, 1, 2, 3],
        Backend::Ollama => [2, 0, 1, 4, 3],
        Backend::OpenCode => [3, 0, 1, 4, 2],
    };
    order.into_iter().find_map(|i| candidates[i]())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(id: u32, chara: u32, name: &str, total: i32) -> InheritanceCandidate {
        InheritanceCandidate {
            uma_id: id,
            chara_id: chara,
            name: name.to_string(),
            outfit: "Outfit".to_string(),
            unique_skill: None,
            unique_fit: 0,
            affinity: total / 10,
            total_score: total,
            spark_labels: vec![format!("Blue: Speed +10%")],
            reasons: vec!["test".to_string()],
            owned: false,
            saved: false,
            aptitude: Aptitude::default(),
        }
    }

    fn test_input(candidates: Vec<InheritanceCandidate>) -> InheritanceInput {
        let mut valid_uma_ids = HashSet::new();
        let mut uma_chara_ids = HashMap::new();
        valid_uma_ids.insert(100101);
        uma_chara_ids.insert(100101, 1001);
        for c in &candidates {
            valid_uma_ids.insert(c.uma_id);
            uma_chara_ids.insert(c.uma_id, c.chara_id);
        }
        InheritanceInput {
            trainee_id: 100101,
            trainee_chara_id: 1001,
            trainee_name: "Trainee".into(),
            trainee_outfit: "Base".into(),
            style: Style::Pace,
            surface: Surface::Turf,
            distance: Distance::Medium,
            lang: crate::lang::Lang::En,
            deck_ids: vec![10001, 10002],
            deck_summary: "1 Speed · 1 Stamina".into(),
            missing_aptitudes: vec!["Style (B → A)".into()],
            deck_stat_gaps: vec!["Power".into()],
            data_sources: vec!["aptitude heuristic".into()],
            affinity: AffinityData::default(),
            candidates,
            valid_uma_ids,
            uma_chara_ids,
            saved_parent_rows: Vec::new(),
        }
    }

    #[test]
    fn local_baseline_never_picks_trainee_or_duplicate_character() {
        let input = test_input(vec![
            candidate(100101, 1001, "Trainee", 999),
            candidate(100201, 1002, "Parent A", 40),
            candidate(100202, 1003, "Parent B", 35),
            candidate(100203, 1002, "Duplicate A", 30),
        ]);
        let result = local_baseline(&input);
        assert_eq!(result.parents.len(), 2);
        assert!(result.parents.iter().all(|p| p.uma_id != input.trainee_id));
        assert_ne!(result.parents[0].chara_id, result.parents[1].chara_id);
        assert_ne!(result.parents[0].uma_id, result.parents[1].uma_id);
        assert!(!result.engine.is_ai());
    }

    #[test]
    fn ai_reply_is_validated_and_invalid_falls_back() {
        let input = test_input(vec![
            candidate(100201, 1002, "Parent A", 40),
            candidate(100202, 1003, "Parent B", 35),
        ]);
        let baseline = local_baseline(&input);
        let provider = AiProviderConfig::Claude {
            auth: crate::ask::Auth::ApiKey(SecretString::new(concat!("sk-", "ant-test-key-1234567890"))),
            model: "claude-test".into(),
        };
        let valid_reply = "```json\n{\"parents\":[{\"uma_id\":100202,\"reason\":\"spark fit\"},{\"uma_id\":100201,\"reason\":\"affinity\"}],\"summary\":\"AI summary\",\"sparks\":[\"Blue: Power\"]}\n```";
        let result = parse_ai_reply(valid_reply, &input, &provider, &baseline).unwrap();
        assert!(result.engine.is_ai());
        assert_eq!(result.parents[0].uma_id, 100202);
        assert_eq!(result.parents[1].uma_id, 100201);
        assert_eq!(result.summary, "AI summary");
        assert_eq!(result.spark_plan, vec!["Blue: Power".to_string()]);

        // Trainee as parent: invalid and falls back with a notice.
        let own = "{\"parents\":[{\"uma_id\":100101},{\"uma_id\":100201}]}";
        let err = parse_ai_reply(own, &input, &provider, &baseline).unwrap_err();
        assert!(err.contains("trainee"));
        let fallback = fallback_result(baseline.clone(), err);
        assert!(!fallback.engine.is_ai());
        assert!(fallback.ai_notice.is_some());
        assert_eq!(fallback.parents.len(), 2);

        // Unknown id and duplicate character are rejected.
        let unknown = "{\"parents\":[{\"uma_id\":999999},{\"uma_id\":100201}]}";
        assert!(parse_ai_reply(unknown, &input, &provider, &baseline).is_err());
        let dup = "{\"parents\":[{\"uma_id\":100201},{\"uma_id\":100201}]}";
        assert!(parse_ai_reply(dup, &input, &provider, &baseline).is_err());
        let bad_json = "not json at all";
        assert!(parse_ai_reply(bad_json, &input, &provider, &baseline).is_err());
    }

    #[test]
    fn borrow_trainers_attach_by_outfit_then_character_with_saved_parent_fallback() {
        let input = test_input(vec![
            candidate(100201, 1002, "Parent A", 40),
            candidate(100202, 1003, "Parent B", 35),
        ]);
        let mut picks = vec![
            pick_for(
                &input.candidates[0],
                input.trainee_id,
                input.trainee_chara_id,
                &input.affinity,
                None,
            ),
            pick_for(
                &input.candidates[1],
                input.trainee_id,
                input.trainee_chara_id,
                &input.affinity,
                None,
            ),
        ];
        let pool = vec![
            BorrowableTrainer {
                account_id: "111111111".into(),
                main_parent_id: 1002,
                affinity_score: Some(90),
                white_count: 4,
                ..Default::default()
            },
            BorrowableTrainer {
                account_id: "222222222".into(),
                main_parent_id: 100201,
                affinity_score: Some(10),
                white_count: 9,
                ..Default::default()
            },
            BorrowableTrainer {
                account_id: "333333333".into(),
                main_parent_id: 100201,
                affinity_score: Some(150),
                white_count: 1,
                ..Default::default()
            },
        ];
        let rows = vec!["Parent B — Speed 3★ — 987654321".to_string()];
        attach_borrow_trainers(&mut picks, &pool, &rows);
        assert_eq!(
            picks[0]
                .borrow_trainers
                .iter()
                .map(|t| t.account_id.as_str())
                .collect::<Vec<_>>(),
            vec!["333333333", "222222222", "111111111"]
        );
        assert_eq!(picks[0].borrow_trainers[0].source, BorrowSource::UmaMoe);
        assert_eq!(picks[1].borrow_trainers.len(), 1);
        assert_eq!(picks[1].borrow_trainers[0].account_id, "987654321");
        assert_eq!(
            picks[1].borrow_trainers[0].source,
            BorrowSource::SavedParents
        );
    }

    struct RestoreLang(crate::lang::Lang);

    impl Drop for RestoreLang {
        fn drop(&mut self) {
            crate::lang::set(self.0);
        }
    }

    #[test]
    fn build_prompt_requests_output_in_the_input_language() {
        let _guard = RestoreLang(crate::lang::current());
        let mut input = test_input(vec![candidate(100201, 1002, "Parent A", 40)]);

        input.lang = crate::lang::Lang::En;
        let (system_en, _) = build_prompt(&input, None);
        assert!(system_en.contains("concise English"));
        assert!(!system_en.contains("natural Vietnamese"));

        input.lang = crate::lang::Lang::Vi;
        let (system_vi, _) = build_prompt(&input, None);
        assert!(system_vi.contains("natural Vietnamese"));
        assert!(system_vi.contains("Blue/Pink/White spark"));
    }

    #[test]
    fn baseline_output_follows_the_active_language() {
        let _guard = RestoreLang(crate::lang::current());
        let app = App::for_tests();
        let mut ids: Vec<u32> = app.kb.umas.keys().copied().collect();
        ids.sort();
        let (uma_id, style) = ids
            .iter()
            .find_map(|&id| {
                let uma = &app.kb.umas[&id];
                Style::ALL.into_iter().find(|s| {
                    grade_rank(uma.aptitude.style(*s)) < 7
                        && app.kb.umas.values().any(|other| {
                            other.id != id
                                && other.chara_id != uma.chara_id
                                && grade_rank(other.aptitude.style(*s)) >= 7
                        })
                })
                .map(|style| (id, style))
            })
            .expect("test data needs a uma below A in a style another uma has at A or better");

        let cases = [
            (
                crate::lang::Lang::En,
                "Affinity",
                "Pink spark (aptitude): ",
                "Top legacy picks for",
                "Blue spark (stat): ",
                "White spark (skill): ",
            ),
            (
                crate::lang::Lang::Vi,
                "Độ hợp",
                "Spark hồng (aptitude): ",
                "Gợi ý legacy hàng đầu cho",
                "Spark xanh dương (chỉ số): ",
                "Spark trắng (skill): ",
            ),
        ];
        for (lang, reason_prefix, pink_prefix, summary_prefix, blue_prefix, white_prefix) in cases {
            crate::lang::set(lang);
            let input = prepare_input(
                &app,
                uma_id,
                style,
                Surface::Turf,
                Distance::Medium,
                &[],
                false,
                None,
                &[],
            )
            .expect("prepare_input for test uma");
            assert_eq!(input.lang, lang);
            assert!(
                input.candidates.iter().all(|c| {
                    c.reasons
                        .first()
                        .is_some_and(|r| r.starts_with(reason_prefix))
                }),
                "{lang:?}: reasons should start with {reason_prefix}"
            );
            let sparks: Vec<&str> = input
                .candidates
                .iter()
                .flat_map(|c| c.spark_labels.iter().map(String::as_str))
                .collect();
            assert!(
                sparks.iter().any(|s| s.starts_with(pink_prefix)),
                "{lang:?}: expected a localized pink spark label"
            );
            assert!(
                crate::lang::tr("Blue spark (stat): {} +{}%").starts_with(blue_prefix),
                "{lang:?}: missing blue spark template translation"
            );
            assert!(
                crate::lang::tr("White spark (skill): {}").starts_with(white_prefix),
                "{lang:?}: missing white spark template translation"
            );
            let result = local_baseline(&input);
            assert_eq!(result.parents.len(), 2);
            assert!(
                result.summary.starts_with(summary_prefix),
                "{lang:?}: summary was {}",
                result.summary
            );
            assert!(
                result.parents.iter().all(|p| p.sparks.iter().all(|s| {
                    s.starts_with(pink_prefix)
                        || s.starts_with(blue_prefix)
                        || s.starts_with(white_prefix)
                })),
                "{lang:?}: picked parent sparks should use the localized templates"
            );
        }
    }

    #[test]
    fn google_text_skips_thought_parts_and_surfaces_finish_reasons() {
        let body = json!({
            "candidates": [{
                "content": {"parts": [
                    {"thought": true, "text": "...{broken reasoning"},
                    {"text": "{\"parents\":[]}"},
                ]},
                "finishReason": "STOP",
            }],
        });
        assert_eq!(google_text(&body).as_deref(), Some("{\"parents\":[]}"));
        assert_eq!(
            google_response_text(&body).unwrap(),
            "{\"parents\":[]}"
        );

        let only_thought = json!({
            "candidates": [{
                "content": {"parts": [{"thought": true, "text": "reasoning only"}]},
                "finishReason": "STOP",
            }],
        });
        assert!(google_text(&only_thought).is_none());
        let error = google_response_text(&only_thought).unwrap_err();
        assert!(error.contains("STOP"), "{error}");

        let truncated = json!({
            "candidates": [{
                "content": {"parts": [{"text": "{\"parents\":["}]},
                "finishReason": "MAX_TOKENS",
            }],
        });
        let error = google_response_text(&truncated).unwrap_err();
        assert!(error.contains("MAX_TOKENS"), "{error}");

        let blocked = json!({"promptFeedback": {"blockReason": "SAFETY"}});
        let error = google_response_text(&blocked).unwrap_err();
        assert!(error.contains("SAFETY"), "{error}");
    }

    #[test]
    fn extract_json_object_finds_fenced_blocks_and_balances_braces() {
        let fenced = "Leading prose with {braces} that are not JSON.\n```json\n{\"parents\":[{\"uma_id\":100201,\"reason\":\"a } b\"}]}\n```\nTrailing prose.";
        let value = extract_json_object(fenced).unwrap();
        assert_eq!(value["parents"][0]["uma_id"], 100201);
        assert_eq!(value["parents"][0]["reason"], "a } b");

        let plain = "pre {not json} {\"summary\":\"ok\"} post";
        let value = extract_json_object(plain).unwrap();
        assert_eq!(value["summary"], "ok");

        assert!(extract_json_object("no json here").is_err());
        assert!(extract_json_object("{\"unfinished\": ").is_err());
    }

    #[test]
    fn prepare_input_handles_empty_deck_using_trainee_growth() {
        let mut app = App::for_tests();
        let mut ids: Vec<u32> = app.kb.umas.keys().copied().collect();
        ids.sort();
        let uma_id = ids[0];
        // Set explicit distinct growth values so the two lowest stats are unambiguous (Guts, Wit).
        app.kb.umas.get_mut(&uma_id).unwrap().growth = [20, 10, 15, 0, 5];

        let input = prepare_input(
            &app,
            uma_id,
            Style::Pace,
            Surface::Turf,
            Distance::Medium,
            &[],
            false,
            None,
            &[],
        )
        .expect("prepare_input should succeed without a loaded deck");

        assert_eq!(input.deck_summary, "none (no deck loaded yet)");
        assert_eq!(
            input.deck_stat_gaps,
            vec!["Guts".to_string(), "Wit".to_string()]
        );
        assert!(input.deck_ids.is_empty());
        assert!(!input.candidates.is_empty());
        assert!(
            !input.data_sources.iter().any(|s| s == "active deck"),
            "data_sources should omit active deck when no deck is loaded: {:?}",
            input.data_sources
        );
    }

    #[test]
    fn prepare_input_respects_source_toggles() {
        let mut app = App::for_tests();
        let mut ids: Vec<u32> = app.kb.umas.keys().copied().collect();
        ids.sort();
        let uma_id = ids[0];
        let other_id = ids
            .iter()
            .copied()
            .find(|id| {
                *id != uma_id
                    && app.kb.umas[id].chara_id != app.kb.umas[&uma_id].chara_id
            })
            .expect("second distinct character");
        let a_chara = app.kb.umas[&uma_id].chara_id;
        let b_chara = app.kb.umas[&other_id].chara_id;

        let mut moe_affinity = HashMap::new();
        moe_affinity.insert((a_chara, b_chara), 42);
        moe_affinity.insert((b_chara, a_chara), 42);
        app.umamoe.snapshot = Some(crate::umamoe::UmaMoeSnapshot {
            characters: HashMap::new(),
            affinity: moe_affinity,
            factors: HashMap::new(),
            fetched_at: 0,
            version: "test".into(),
        });

        let mut master = MasterSuccessionRelations::default();
        master.pairs.insert((a_chara as i32, b_chara as i32), 19);

        let without_moe = prepare_input(
            &app,
            uma_id,
            Style::Pace,
            Surface::Turf,
            Distance::Medium,
            &[],
            false,
            None,
            &[],
        )
        .unwrap();
        assert!(!without_moe.affinity.has_uma_moe());
        assert!(!without_moe.affinity.has_master());
        assert!(
            !without_moe
                .data_sources
                .iter()
                .any(|s| s == "uma.moe affinity" || s.contains("master.mdb"))
        );

        let with_all = prepare_input(
            &app,
            uma_id,
            Style::Pace,
            Surface::Turf,
            Distance::Medium,
            &[],
            true,
            Some(&master),
            &["Local Global master.mdb"],
        )
        .unwrap();
        assert!(with_all.affinity.has_uma_moe());
        assert!(with_all.affinity.has_master());
        assert!(
            with_all
                .data_sources
                .iter()
                .any(|s| s == "uma.moe affinity")
        );
        assert!(
            with_all
                .data_sources
                .iter()
                .any(|s| s == "Local Global master.mdb")
        );
    }

    #[test]
    fn temp_advisor_sandbox_creates_owner_only_dir_and_cleans_on_drop() {
        let parent =
            std::env::temp_dir().join(format!("umayu-advisor-sbx-test-{}", std::process::id()));
        let sandbox = TempAdvisorSandbox::create_in(&parent).unwrap();
        let dir = sandbox.dir().to_path_buf();
        assert!(dir.is_dir());
        assert!(dir.starts_with(&parent));
        let req = sandbox.write_request_file(r#"{"ok":true}"#).unwrap();
        assert!(req.is_file());
        let nested = dir.join("xdg").join("data").join("opencode");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("opencode.db"), b"tmp").unwrap();
        drop(sandbox);
        assert!(!dir.exists());
        let _ = std::fs::remove_dir_all(&parent);
    }

    #[test]
    fn opencode_advisor_loop_aborts_on_cancel_fatal_error_and_tool_loop() {
        // Pre-cancelled run stops immediately without waiting for deadline.
        let (_tx, rx) = std::sync::mpsc::channel::<OcEvent>();
        let cancel = Arc::new(AtomicBool::new(true));
        let stopped = Arc::new(AtomicBool::new(false));
        let stop_flag = stopped.clone();
        let err = drain_opencode_advisor_events(
            &rx,
            Instant::now() + Duration::from_secs(30),
            Some(&cancel),
            || stop_flag.store(true, Ordering::Relaxed),
        )
        .unwrap_err();
        assert!(stopped.load(Ordering::Relaxed));
        assert_eq!(err, t!("Analysis cancelled."));

        // Live FatalError surfaces the formatted quota message instead of timing out.
        let (tx, rx) = std::sync::mpsc::channel::<OcEvent>();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop_flag = stopped.clone();
        tx.send(OcEvent::FatalError(
            "AI_APICallError: Free usage limit reached.".into(),
        ))
        .unwrap();
        let err = drain_opencode_advisor_events(
            &rx,
            Instant::now() + Duration::from_secs(30),
            None,
            || stop_flag.store(true, Ordering::Relaxed),
        )
        .unwrap_err();
        assert!(stopped.load(Ordering::Relaxed));
        assert!(err.contains("limit reached") || err.contains("hạn mức"));

        // Runaway tool loop (> OPENCODE_ADVISOR_MAX_TOOLS) aborts promptly.
        let (tx, rx) = std::sync::mpsc::channel::<OcEvent>();
        let stopped = Arc::new(AtomicBool::new(false));
        let stop_flag = stopped.clone();
        for i in 0..=OPENCODE_ADVISOR_MAX_TOOLS {
            tx.send(OcEvent::Tool(crate::ask_opencode::ToolEvent {
                tool: format!("read_{i}"),
                ..Default::default()
            }))
            .unwrap();
        }
        let err = drain_opencode_advisor_events(
            &rx,
            Instant::now() + Duration::from_secs(30),
            None,
            || stop_flag.store(true, Ordering::Relaxed),
        )
        .unwrap_err();
        assert!(stopped.load(Ordering::Relaxed));
        assert!(err.contains("tools") || err.contains("công cụ"));
    }
}
