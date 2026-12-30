//! Deep deterministic deck advisor: audits every candidate support card's individual stats
//! and skill kit, then searches and jointly verifies complete 6-card combinations (5 own + 1
//! Friend Borrow) against the goal's scenario, target stat curve, representative course, and
//! SP budget. Pure and worker-thread safe: the working plan is never mutated here.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::ai_security::PrivacyOptions;
use crate::career::{self, CardStats, CareerResult, Scenario};
use crate::data::{Rarity, Roster};
use crate::inheritance::AiProviderConfig;
use crate::knowledge::{CardInfo, Distance, Knowledge, SkillInfo, Style, Surface, effect};
use crate::lang::Lang;
use crate::recommend::{
    self, CardPick, DeckGoalInference, DeckSlotCard, GoalBias, RankContext, RecommendEnv,
    RecommendedDeckSet, SetVariant,
};
use crate::tab_planner::{Fit, Plan, plan_scenario_name_for_kb, skill_fit_for_kb};

/// How much work the advisor is allowed to spend: `Fast` keeps the synchronous tool path quick,
/// while `Deep` runs representative skill simulation and whole-deck combinatorial search.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum AnalysisDepth {
    Fast,
    #[default]
    Deep,
}

/// The engine that produced a deck analysis.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub(crate) enum DeckAnalysisEngine {
    #[default]
    LocalDeep,
    AiDeep {
        provider: String,
        model: String,
    },
}

impl DeckAnalysisEngine {
    pub(crate) fn is_ai(&self) -> bool {
        matches!(self, Self::AiDeep { .. })
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Self::LocalDeep => t!("Deep Local Analysis").to_string(),
            Self::AiDeep { provider, .. } => tf!("AI Deep Analysis · {}", provider),
        }
    }
}

/// Optional hybrid AI review settings for the deep deck advisor.
#[derive(Clone, Default)]
pub(crate) struct DeckAiOptions {
    pub provider: Option<AiProviderConfig>,
    pub privacy: PrivacyOptions,
    pub use_ai: bool,
    pub thinking: crate::ai_thinking::ThinkingConfig,
    pub search: crate::ai_search::SearchConfig,
    pub serpapi_key: Option<crate::ai_security::SecretString>,
}

/// Stages reported through `DeckAnalysisProgress` while a background analysis runs.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum DeckAnalysisStage {
    IndividualCardAudit = 0,
    SkillSimulation = 1,
    WholeDeckSearch = 2,
    FinalVerification = 3,
    AiReview = 4,
}

#[allow(dead_code)]
impl DeckAnalysisStage {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::IndividualCardAudit => t!("Auditing individual cards…"),
            Self::SkillSimulation => t!("Simulating skills…"),
            Self::WholeDeckSearch => t!("Optimizing 6-card synergy…"),
            Self::FinalVerification => t!("Final verification…"),
            Self::AiReview => t!("AI deep review…"),
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::SkillSimulation,
            2 => Self::WholeDeckSearch,
            3 => Self::FinalVerification,
            4 => Self::AiReview,
            _ => Self::IndividualCardAudit,
        }
    }
}

/// Live progress shared between the background deck worker and the UI thread.
#[derive(Default)]
pub(crate) struct DeckAnalysisProgress {
    stage: AtomicU8,
    done: AtomicUsize,
    total: AtomicUsize,
}

#[allow(dead_code)]
impl DeckAnalysisProgress {
    pub(crate) fn stage(&self) -> DeckAnalysisStage {
        DeckAnalysisStage::from_u8(self.stage.load(Ordering::Relaxed))
    }

    pub(crate) fn set_stage(&self, stage: DeckAnalysisStage) {
        self.stage.store(stage as u8, Ordering::Relaxed);
        self.done.store(0, Ordering::Relaxed);
        self.total.store(0, Ordering::Relaxed);
    }

    pub(crate) fn set_counts(&self, done: usize, total: usize) {
        self.done.store(done, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    pub(crate) fn done(&self) -> usize {
        self.done.load(Ordering::Relaxed)
    }

    pub(crate) fn total(&self) -> usize {
        self.total.load(Ordering::Relaxed)
    }

    pub(crate) fn fraction(&self) -> f32 {
        let total = self.total();
        if total == 0 {
            return 0.0;
        }
        (self.done().min(total) as f32 / total as f32).clamp(0.0, 1.0)
    }

    pub(crate) fn label(&self) -> String {
        let stage = self.stage().label();
        let total = self.total();
        if total > 0 {
            tf!("{} ({}/{})", stage, self.done().min(total), total)
        } else {
            stage.to_string()
        }
    }
}

/// Where a skill in a card's kit comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkillSourceKind {
    Hint,
    Event,
    LinkGold,
}

impl SkillSourceKind {
    fn priority(self) -> u8 {
        match self {
            Self::Hint => 0,
            Self::LinkGold => 1,
            Self::Event => 2,
        }
    }
}

/// The race role a skill plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SkillRole {
    Accel,
    Velocity,
    Recovery,
    Passive,
    Debuff,
}

impl SkillRole {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Accel => t!("Accel"),
            Self::Velocity => t!("Velocity"),
            Self::Recovery => t!("Recovery"),
            Self::Passive => t!("Passive"),
            Self::Debuff => t!("Debuff"),
        }
    }
}

/// One fitting skill from a card's kit, valued for the goal.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct FittingSkill {
    pub id: u32,
    pub name: String,
    pub source: SkillSourceKind,
    pub cm_tier: String,
    pub gain: f64,
    pub role: SkillRole,
    pub simulated: bool,
}

/// Individual stat/effect audit of one support card at its actual LB and level.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct CardStatAudit {
    pub card_id: u32,
    pub lb: u8,
    pub level: u8,
    pub owned: bool,
    pub friendship: f64,
    pub training: f64,
    pub mood: f64,
    pub specialty: f64,
    pub race_bonus: f64,
    pub init_bond: f64,
    pub sp_bonus: f64,
    pub stat_bonus: [f64; 5],
    pub hint_freq: f64,
    pub hint_levels: f64,
    pub energy_cut: f64,
    pub wit_recovery: f64,
    pub unique_active: bool,
    pub scenario_linked: bool,
    pub stat_effect_score: f64,
    pub highlights: Vec<String>,
}

/// Individual skill-kit audit of one support card.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct CardSkillAudit {
    pub fitting: Vec<FittingSkill>,
    pub off_fit_count: usize,
    pub hint_pool_efficiency: f32,
    pub trainee_overlap: usize,
    pub skill_kit_score: f64,
    pub verdict: String,
}

/// The combined per-card audit: stats + skills + scenario meta backing.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct CardAudit {
    pub card_id: u32,
    pub stat: CardStatAudit,
    pub skill: CardSkillAudit,
    pub meta_backing: f32,
    pub meta_note: String,
    pub individual_score: f64,
}

/// The verified 6-card whole-deck evaluation.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub(crate) struct WholeDeckEvaluation {
    pub score: f64,
    pub career: Option<CareerResult>,
    pub target: [f64; 5],
    pub target_achieved: [f64; 5],
    pub overflow_waste: f64,
    pub stamina_sufficient: Option<bool>,
    pub stamina_needed: Option<u32>,
    pub type_counts: HashMap<String, usize>,
    pub total_race_bonus: f64,
    pub scenario_link_synergy: f64,
    pub joint_skill_ids: Vec<u32>,
    pub joint_skill_lengths: f64,
    pub role_coverage: [bool; 3],
    pub strengths: Vec<String>,
    pub warnings: Vec<String>,
    pub verdict: String,
    pub audits: Vec<CardAudit>,
}

#[derive(Clone, Copy, Debug, Default)]
struct SkillGain {
    value: f64,
    simulated: bool,
}

#[derive(Clone, Copy, Debug)]
struct ScenarioWeights {
    race: f64,
    link: f64,
    event: f64,
}

#[derive(Clone)]
struct RepresentativeCourse {
    course: Arc<crate::sim::course::Course>,
    conditions: [u8; 4],
}

const SEARCH_RUNS: usize = 48;
const FAST_SEARCH_RUNS: usize = 24;
const VERIFY_RUNS: usize = 160;
const GREEDY_RUNS: usize = 20;
const MAX_SWAP_PASSES: usize = 2;
const DEEP_SWAP_CANDIDATES: usize = 10;
const FAST_SWAP_CANDIDATES: usize = 6;
const DEEP_SHORTLIST_OWN: usize = 28;
const DEEP_SHORTLIST_FRIEND: usize = 10;
const FAST_SHORTLIST_OWN: usize = 22;
const FAST_SHORTLIST_FRIEND: usize = 8;
const MAX_OWN_COVERAGE: usize = 36;
const MAX_FRIEND_COVERAGE: usize = 14;
const GREEDY_CANDIDATES: usize = 8;
const FRIEND_ANCHORS: usize = 3;
const MAX_REFINED_SEEDS: usize = 4;
const PAIR_CANDIDATES: usize = 3;
const MAX_FINALISTS: usize = 5;
const REPRESENTATIVE_SAMPLES: usize = 48;
const MAX_REPRESENTATIVE_SKILLS: usize = 24;
const REPRESENTATIVE_SEED: f64 = 1234.0;
const CAREER_SEED: f64 = 7.0;
const VERIFY_SEED: f64 = 11.0;

const META_AUDIT_BONUS: f64 = 20.0;
const META_DECK_BONUS: f64 = 60.0;
const DECK_AUDIT_WEIGHT: f64 = 0.15;
const RACE_BONUS_SCORE_WEIGHT: f64 = 4.0;
const SCENARIO_LINK_DECK_BONUS: f64 = 15.0;
const MISSING_SCENARIO_CORE_PENALTY: f64 = 1000.0;
const STAMINA_SHORT_PENALTY: f64 = 120.0;
const OVERFLOW_WEIGHT: f64 = 0.25;
const HINT_POOL_FLOOR: f64 = 0.55;
const SCORE_EPS: f64 = 1e-6;
const KIND_COVERAGE_PER_TYPE: usize = 4;

const AI_DECK_MAX_TOKENS: u32 = 8192;
const AI_DECK_TIMEOUT_SECS: u64 = 150;
const AI_DOSSIER_OWN_CARDS: usize = 16;
const AI_DOSSIER_FRIEND_CARDS: usize = 8;
const AI_DOSSIER_SKILLS_PER_CARD: usize = 5;
const AI_DOSSIER_DECKS: usize = 5;
const AI_SCORE_FLOOR: f64 = 0.88;

fn is_cancelled(cancel: Option<&Arc<AtomicBool>>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

fn fmt_num(value: f64) -> String {
    if (value - value.round()).abs() < 0.05 {
        format!("{:.0}", value)
    } else {
        format!("{:.1}", value)
    }
}

fn stat_name(i: usize) -> &'static str {
    ["Speed", "Stamina", "Power", "Guts", "Wit"][i.min(4)]
}

fn insert_source(map: &mut HashMap<u32, SkillSourceKind>, id: u32, source: SkillSourceKind) {
    match map.get(&id) {
        Some(existing) if existing.priority() >= source.priority() => {}
        _ => {
            map.insert(id, source);
        }
    }
}

fn skill_role(skill: &SkillInfo) -> SkillRole {
    if skill.category == "Debuff" {
        return SkillRole::Debuff;
    }
    let mut accel = true;
    let mut recovery = false;
    let mut velocity = false;
    for effect in &skill.effects {
        match effect.kind.as_str() {
            "Acceleration" | "Current Speed Surge" | "Start Reaction Time"
            | "Fixed Start Reaction Time" => {}
            "Stamina Recovery" => recovery = true,
            "Target Speed" | "Current Speed" | "Lane Change Speed" | "Field of View" => {
                velocity = true;
                accel = false;
            }
            _ => accel = false,
        }
    }
    if skill.category == "Acceleration" || accel {
        SkillRole::Accel
    } else if skill.category == "Recovery" || recovery {
        SkillRole::Recovery
    } else if velocity {
        SkillRole::Velocity
    } else {
        SkillRole::Passive
    }
}

fn skill_role_weight(
    role: SkillRole,
    goal: DeckGoalInference,
    scenario: Option<&Scenario>,
) -> f64 {
    let recovery = match goal.distance {
        Distance::Sprint => 0.55,
        Distance::Mile => 0.85,
        Distance::Medium => 1.2,
        Distance::Long => 1.45,
    };
    let accel = match goal.style {
        Style::Front => 1.25,
        Style::Pace => 1.3,
        Style::Late => 1.35,
        Style::End => 1.3,
    };
    let velocity = match goal.style {
        Style::Front => 1.15,
        Style::Pace => 1.0,
        Style::Late => 1.05,
        Style::End => 1.0,
    };
    let link = if scenario.is_some() { 1.05 } else { 1.0 };
    match role {
        SkillRole::Accel => accel * link,
        SkillRole::Velocity => velocity * link,
        SkillRole::Recovery => recovery * link,
        SkillRole::Passive => 0.55 * link,
        SkillRole::Debuff => 0.2,
    }
}

fn tier_multiplier(tier: &str) -> f64 {
    if tier.is_empty() {
        return 0.9;
    }
    match crate::notes::tier_rank(tier) {
        0 => 1.35,
        1 => 1.15,
        2 => 1.0,
        3 => 0.8,
        4 => 0.65,
        _ => 0.45,
    }
}

fn scenario_weights(ctx: &RankContext, scenario: Option<&Scenario>) -> ScenarioWeights {
    let race = match scenario {
        Some(sc) => {
            let optional = sc
                .optional_races
                .or_else(|| ctx.common.as_ref().map(|c| c.assumed.optional_races))
                .unwrap_or(0) as f64;
            (0.4 + 0.15 * optional).clamp(0.4, 2.0)
        }
        None => 0.6,
    };
    let has_link = scenario.is_some_and(|sc| {
        !sc.link.is_empty()
            || !sc.link_golds.is_empty()
            || sc.link_bonus.sp > 0.0
            || sc.link_bonus.stats > 0.0
    });
    let link = if has_link { 1.25 } else { 0.9 };
    let event = scenario
        .and_then(|sc| sc.event_chance_multiplier)
        .unwrap_or(1.0);
    ScenarioWeights { race, link, event }
}

fn unique_effect_score(
    kind: u32,
    value: f64,
    weights: &[f64; 5],
    avg_weight: f64,
    scenario: ScenarioWeights,
) -> f64 {
    if (effect::SPEED..=effect::SPEED + 4).contains(&kind) {
        let i = (kind - effect::SPEED) as usize;
        return value * weights[i] / avg_weight.max(0.01) * 1.5;
    }
    if (effect::INIT_SPEED..=effect::INIT_SPEED + 4).contains(&kind) {
        return value * 0.25;
    }
    match kind {
        effect::FRIENDSHIP => value * 0.8,
        effect::TRAINING => value * 1.5,
        effect::MOOD => value * 0.4,
        effect::SPECIALTY => value * 0.1,
        effect::RACE => value * scenario.race * 1.2,
        effect::INIT_BOND => value * 0.35,
        effect::SKILL_POINTS => value * 1.0,
        effect::HINT_FREQ => value * 0.15,
        effect::HINT_LEVELS => value * 0.6,
        effect::ENERGY_COST => value * 0.8,
        effect::WIT_RECOVERY => value * 0.2,
        _ => value * 0.2,
    }
}

fn card_level_lb(
    roster: &Roster,
    id: u32,
    borrowed: bool,
    lb_opts: recommend::DeckLbOptions,
) -> (u8, u8, bool) {
    match recommend::owned_card_in(roster, id) {
        Some(card) if !borrowed => (card.lb, card.level, true),
        Some(_) => {
            let lb = lb_opts.friend_lb.min(4);
            let level = Rarity::from_id(id).map_or(50, |r| r.max_level(lb));
            (lb, level, true)
        }
        None => {
            let lb = if borrowed {
                lb_opts.friend_lb
            } else {
                lb_opts.unowned_lb
            }
            .min(4);
            let level = Rarity::from_id(id).map_or(50, |r| r.max_level(lb));
            (lb, level, false)
        }
    }
}

fn baseline_curve(goal: DeckGoalInference) -> [f64; 5] {
    let mut target = match goal.distance {
        Distance::Sprint => [1500.0, 450.0, 1100.0, 800.0, 1100.0],
        Distance::Mile => [1500.0, 650.0, 1100.0, 700.0, 1100.0],
        Distance::Medium => [1450.0, 850.0, 1150.0, 650.0, 1100.0],
        Distance::Long => [1350.0, 1100.0, 1150.0, 650.0, 1000.0],
    };
    if goal.surface == Surface::Dirt {
        target[0] -= 50.0;
        target[2] += 100.0;
    }
    match goal.style {
        Style::Front => target[4] += 50.0,
        Style::Late | Style::End => {
            target[2] += 50.0;
            target[3] += 50.0;
        }
        Style::Pace => {}
    }
    target
}

/// Representative Umalator course for a goal: prefers the active/upcoming CM's course, then any
/// preset's course, then any matching course in the simulator data.
fn representative_course(
    kb: &Knowledge,
    data: &crate::sim::data::SimData,
    surface: Surface,
    distance: Distance,
) -> Option<RepresentativeCourse> {
    let today = crate::ui_util::today();
    let matching: Vec<&crate::knowledge::UmalatorCourse> = kb
        .umalator_courses
        .iter()
        .filter(|course| {
            Distance::of_metres(course.distance) == distance
                && course.surface.eq_ignore_ascii_case(surface.label())
                && data.courses.contains_key(&course.id)
        })
        .collect();
    let preset_for = |course_id: u32| kb.umalator_presets.iter().find(|p| p.course == course_id);
    let chosen = kb
        .upcoming_cms(&today)
        .into_iter()
        .find_map(|preset| {
            matching
                .iter()
                .copied()
                .find(|course| course.id == preset.course)
        })
        .or_else(|| {
            matching
                .iter()
                .copied()
                .find(|course| preset_for(course.id).is_some())
        })
        .or_else(|| matching.first().copied());
    if let Some(course) = chosen {
        let mut conditions = [1u8, 1, 1, 2];
        if let Some(preset) = preset_for(course.id) {
            conditions = [preset.ground, preset.weather, preset.season, preset.time];
        }
        if let Some(sim_course) = data.courses.get(&course.id) {
            return Some(RepresentativeCourse {
                course: Arc::new(sim_course.clone()),
                conditions,
            });
        }
    }
    let wanted_surface = match surface {
        Surface::Turf => 1,
        Surface::Dirt => 2,
    };
    data.courses
        .values()
        .find(|course| {
            Distance::of_metres(course.distance as u32) == distance
                && course.surface == wanted_surface
        })
        .map(|course| RepresentativeCourse {
            course: Arc::new(course.clone()),
            conditions: [1, 1, 1, 2],
        })
}

fn derive_target_curve(
    kb: &Knowledge,
    explicit: [u32; 5],
    scenario_name: &str,
    scenario: Option<&Scenario>,
    goal: DeckGoalInference,
    sim_data: Option<&crate::sim::data::SimData>,
) -> [f64; 5] {
    let has_explicit = explicit.iter().any(|v| *v > 0);
    let mut target = if has_explicit {
        explicit.map(f64::from)
    } else if let Some(stats) = crate::meta::scenario_meta_target_stats(
        kb,
        scenario_name,
        goal.distance,
        goal.surface,
    ) {
        stats
    } else {
        baseline_curve(goal)
    };
    if !has_explicit {
        if let (Some(data), Some(rep)) = (
            sim_data,
            sim_data.and_then(|data| {
                representative_course(kb, data, goal.surface, goal.distance)
            }),
        ) {
            let _ = data;
            let estimate = crate::sim::hpcalc::estimate(
                &rep.course,
                target[1],
                target[3],
                target[4],
                target[0],
                goal.style as usize,
                0.0,
            );
            target[1] = target[1].max(f64::from(estimate.adjusted_min_stamina));
        }
        if let Some(scenario) = scenario {
            for i in 0..5 {
                if scenario.stat_caps[i] > 0.0 {
                    target[i] = target[i].min(scenario.stat_caps[i]);
                }
            }
        }
    }
    target.map(|value| value.max(100.0).round())
}

struct AuditInput<'a> {
    env: RecommendEnv<'a>,
    roster: &'a Roster,
    plan: &'a Plan,
    ctx: &'a RankContext,
    goal: DeckGoalInference,
    weights: [f64; 5],
    scenario: Option<&'a Scenario>,
    scenario_weights: ScenarioWeights,
    gains: &'a HashMap<u32, SkillGain>,
    lb_opts: recommend::DeckLbOptions,
}

#[derive(Clone)]
struct SkillOffering {
    id: u32,
    source: SkillSourceKind,
    gain: SkillGain,
}

fn audit_card_skills(
    input: &AuditInput<'_>,
    info: &CardInfo,
    stats: &CardStats,
) -> CardSkillAudit {
    let kb = input.env.kb;
    let mut entries: HashMap<u32, SkillSourceKind> = HashMap::new();
    for &id in &info.hints {
        insert_source(&mut entries, id, SkillSourceKind::Hint);
    }
    if let Some(&gold) = input.ctx.link_gold.get(&info.uma) {
        insert_source(&mut entries, gold, SkillSourceKind::LinkGold);
    }
    for &id in &info.event_skills {
        insert_source(&mut entries, id, SkillSourceKind::Event);
    }
    let mut offered: Vec<(u32, SkillSourceKind)> = entries.into_iter().collect();
    offered.sort_by_key(|(id, _)| *id);

    let hint_reliability =
        (1.0 + stats.hint_freq / 200.0 + stats.hint_levels * 0.08).clamp(0.8, 1.8);
    let mut fitting_entries: Vec<(SkillOffering, SkillRole, String)> = Vec::new();
    let mut off_fit_count = 0usize;
    let mut fitting_hints = 0usize;
    let mut trainee_overlap = 0usize;
    for (id, source) in &offered {
        if input.ctx.trainee_skills.contains(id) {
            trainee_overlap += 1;
        }
        let Some(skill) = kb.skills.get(id) else {
            off_fit_count += 1;
            continue;
        };
        if skill_fit_for_kb(kb, input.plan, *id) == Fit::Other {
            off_fit_count += 1;
            continue;
        }
        if *source == SkillSourceKind::Hint {
            fitting_hints += 1;
        }
        let gain = input.gains.get(id).copied().unwrap_or_else(|| {
            let (value, simulated) =
                recommend::skill_lengths_in(kb, input.env.sim_data, input.plan, *id, None);
            SkillGain {
                value: value.max(0.0),
                simulated,
            }
        });
        let tier = kb
            .skill_tiers
            .as_ref()
            .and_then(|tiers| tiers.get(*id))
            .map(|tier| tier.cm.clone())
            .unwrap_or_default();
        let role = skill_role(skill);
        fitting_entries.push((
            SkillOffering {
                id: *id,
                source: *source,
                gain,
            },
            role,
            tier,
        ));
    }
    let hint_total = info.hints.len();
    let hint_pool_efficiency = if hint_total > 0 {
        fitting_hints as f32 / hint_total as f32
    } else if !fitting_entries.is_empty() {
        1.0
    } else {
        0.0
    };
    let dilution = HINT_POOL_FLOOR + (1.0 - HINT_POOL_FLOOR) * f64::from(hint_pool_efficiency);
    let mut skill_kit_score = 0.0;
    let mut fitting = Vec::with_capacity(fitting_entries.len());
    for (offering, role, tier) in fitting_entries {
        let source_weight = match offering.source {
            SkillSourceKind::Event => 1.0,
            SkillSourceKind::LinkGold => 0.95,
            SkillSourceKind::Hint => 0.55 * hint_reliability * dilution,
        };
        let value = offering.gain.value
            * skill_role_weight(role, input.goal, input.scenario)
            * tier_multiplier(&tier)
            * source_weight;
        skill_kit_score += value;
        fitting.push(FittingSkill {
            id: offering.id,
            name: kb.skill_name(offering.id),
            source: offering.source,
            cm_tier: tier,
            gain: offering.gain.value,
            role,
            simulated: offering.gain.simulated,
        });
    }
    fitting.sort_by(|a, b| {
        b.gain
            .total_cmp(&a.gain)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut role_names: Vec<&str> = Vec::new();
    for skill in &fitting {
        let label = skill.role.label();
        if !role_names.contains(&label) {
            role_names.push(label);
        }
    }
    let verdict = if fitting.is_empty() {
        t!("No fitting skills").to_string()
    } else {
        tf!(
            "{} fitting skill(s) ({}) · {} off-fit",
            fitting.len(),
            role_names.join("/"),
            off_fit_count
        )
    };
    CardSkillAudit {
        fitting,
        off_fit_count,
        hint_pool_efficiency,
        trainee_overlap,
        skill_kit_score,
        verdict,
    }
}

fn audit_card(input: &AuditInput<'_>, id: u32, friend: bool) -> Option<CardAudit> {
    let kb = input.env.kb;
    let info = kb.cards.get(&id)?;
    let stats = input.ctx.stats(id, friend)?;
    let (lb, level, owned) = card_level_lb(input.roster, id, friend, input.lb_opts);
    let avg_weight = (input.weights.iter().sum::<f64>() / 5.0).max(0.01);
    let fac_scale = stats
        .facility
        .map_or(0.8, |f| (input.weights[f] / avg_weight).clamp(0.5, 1.6));
    let mut stat_effect_score = 0.0;
    stat_effect_score += stats.friendship * 1.1 * fac_scale;
    stat_effect_score += stats.training * 1.5 * fac_scale;
    stat_effect_score += stats.mood * 0.4 * fac_scale;
    stat_effect_score += stats.specialty * 0.10 * fac_scale;
    stat_effect_score +=
        stats.race_bonus * 1.4 * input.scenario_weights.race;
    let event_gain: f64 = stats
        .events
        .iter()
        .map(|(_, gain)| gain.sp * 0.5 + gain.stats.iter().sum::<f64>())
        .sum();
    stat_effect_score += event_gain * 0.15 * input.scenario_weights.event;
    stat_effect_score += stats.init_bond * 0.35;
    stat_effect_score += stats.sp_bonus * 1.0;
    for i in 0..5 {
        stat_effect_score +=
            stats.stat_bonus[i] * input.weights[i] / avg_weight * 1.5;
    }
    stat_effect_score += stats.hint_freq * 0.15 + stats.hint_levels * 0.6;
    stat_effect_score += stats.energy_cut * 0.8;
    stat_effect_score += stats.wit_recovery
        * 0.2
        * match input.goal.distance {
            Distance::Long => 1.4,
            Distance::Medium => 1.15,
            Distance::Mile => 0.9,
            Distance::Sprint => 0.6,
        };
    for (kind, value) in &stats.unique {
        stat_effect_score += unique_effect_score(
            *kind,
            *value,
            &input.weights,
            avg_weight,
            input.scenario_weights,
        );
    }
    if stats.linked {
        stat_effect_score *= 1.0 + 0.08 * input.scenario_weights.link;
    }
    let unique_active = info
        .unique
        .as_ref()
        .is_some_and(|unique| u32::from(level) >= unique.level);
    let skill = audit_card_skills(input, info, stats);
    let kind = input.ctx.kinds.get(&id).cloned().unwrap_or_default();
    let (meta_backing, meta_note) = input.ctx.meta.of(id, friend, &kind);
    let individual_score = stat_effect_score
        + skill.skill_kit_score * input.ctx.stats_per_length
        + f64::from(meta_backing) * META_AUDIT_BONUS;
    let mut stat = CardStatAudit {
        card_id: id,
        lb,
        level,
        owned,
        friendship: stats.friendship,
        training: stats.training,
        mood: stats.mood,
        specialty: stats.specialty,
        race_bonus: stats.race_bonus,
        init_bond: stats.init_bond,
        sp_bonus: stats.sp_bonus,
        stat_bonus: stats.stat_bonus,
        hint_freq: stats.hint_freq,
        hint_levels: stats.hint_levels,
        energy_cut: stats.energy_cut,
        wit_recovery: stats.wit_recovery,
        unique_active,
        scenario_linked: stats.linked,
        stat_effect_score,
        highlights: Vec::new(),
    };
    stat.highlights = compose_highlight_summary(&stat);
    Some(CardAudit {
        card_id: id,
        stat,
        skill,
        meta_backing,
        meta_note,
        individual_score,
    })
}

fn compose_highlight_summary(stat: &CardStatAudit) -> Vec<String> {
    let mut out = Vec::new();
    if stat.training > 0.0 {
        out.push(format!("{} {}", t!("Training"), fmt_num(stat.training)));
    }
    if stat.specialty > 0.0 {
        out.push(format!("{} {}", t!("Specialty"), fmt_num(stat.specialty)));
    }
    if stat.race_bonus > 0.0 {
        out.push(format!("Race {}%", fmt_num(stat.race_bonus)));
    }
    if stat.friendship > 0.0 {
        out.push(format!("Friendship {}", fmt_num(stat.friendship)));
    }
    if stat.sp_bonus > 0.0 {
        out.push(format!("SP +{}", fmt_num(stat.sp_bonus)));
    }
    let bonus_sum: f64 = stat.stat_bonus.iter().sum();
    if bonus_sum > 0.0 {
        out.push(format!("{} {}", t!("Stat bonus"), fmt_num(bonus_sum)));
    }
    if stat.mood > 0.0 {
        out.push(format!("{} {}", t!("Mood"), fmt_num(stat.mood)));
    }
    if stat.init_bond > 0.0 {
        out.push(format!("{} {}", t!("Initial bond"), fmt_num(stat.init_bond)));
    }
    if stat.energy_cut > 0.0 {
        out.push(format!("{} {}", t!("Energy cost"), fmt_num(stat.energy_cut)));
    }
    if stat.hint_freq > 0.0 || stat.hint_levels > 0.0 || stat.wit_recovery > 0.0 {
        out.push(format!(
            "Hints {}/{}",
            fmt_num(stat.hint_freq),
            fmt_num(stat.hint_levels)
        ));
    }
    if stat.scenario_linked {
        out.push(t!("Scenario link").to_string());
    }
    if stat.unique_active {
        out.push(t!("Unique active").to_string());
    }
    out.truncate(6);
    if out.is_empty() {
        out.push(t!("No key effect").to_string());
    }
    out
}

fn skill_pool_entries(
    kb: &Knowledge,
    ctx: &RankContext,
    plan: &Plan,
    pool: &CandidatePool,
) -> Vec<u32> {
    let mut set: HashSet<u32> = HashSet::new();
    for (ids, friend) in [(&pool.own, false), (&pool.friend, true)] {
        for &id in ids {
            if let Some(info) = kb.cards.get(&id) {
                set.extend(info.hints.iter().copied());
                set.extend(info.event_skills.iter().copied());
            }
            if let Some(stats) = ctx.stats(id, friend)
                && let Some(&gold) = ctx.link_gold.get(&stats.uma)
            {
                set.insert(gold);
            }
        }
    }
    let mut ids: Vec<u32> = set
        .into_iter()
        .filter(|id| {
            let Some(skill) = kb.skills.get(id) else {
                return false;
            };
            if skill.sp == 0 || skill.category == "Unique" {
                return false;
            }
            skill_fit_for_kb(kb, plan, *id) != Fit::Other
        })
        .collect();
    ids.sort_by(|a, b| {
        let ra = kb.skills.get(a).map_or(0, |skill| skill.rarity);
        let rb = kb.skills.get(b).map_or(0, |skill| skill.rarity);
        rb.cmp(&ra).then_with(|| a.cmp(b))
    });
    ids.truncate(MAX_REPRESENTATIVE_SKILLS);
    ids
}

#[allow(clippy::too_many_arguments)]
fn simulate_skill_gains(
    kb: &Knowledge,
    data: &crate::sim::data::SimData,
    course: &RepresentativeCourse,
    goal: DeckGoalInference,
    target: [f64; 5],
    skills: &[u32],
    progress: Option<&Arc<DeckAnalysisProgress>>,
    cancel: Option<&Arc<AtomicBool>>,
) -> HashMap<u32, SkillGain> {
    let strategy = crate::tab_sim::strategy_of(goal.style);
    let eligible: Vec<u32> = skills
        .iter()
        .copied()
        .filter(|id| {
            if !data.skills.contains_key(id) {
                return false;
            }
            recommend::skill_can_activate(
                data,
                &course.course,
                course.conditions,
                target,
                strategy,
                *id,
            ) != Some(false)
        })
        .collect();
    if let Some(p) = progress {
        p.set_stage(DeckAnalysisStage::SkillSimulation);
        p.set_counts(0, eligible.len());
    }
    if eligible.is_empty() {
        return HashMap::new();
    }
    let desc = crate::sim::params::HorseDesc {
        speed: target[0],
        stamina: target[1],
        power: target[2],
        guts: target[3],
        wisdom: target[4],
        strategy,
        distance_apt: 1,
        surface_apt: 1,
        strategy_apt: 1,
        mood: 2,
    };
    let base = crate::sim::run::UmaBuild {
        outfit: None,
        stars: 2,
        unique_level: 1,
        desc,
        skills: Vec::new(),
        forced: HashMap::new(),
    };
    let [ground, weather, season, time] = course.conditions;
    let race = crate::sim::run::race_params(
        i32::from(ground),
        i32::from(weather),
        i32::from(season),
        i32::from(time),
        Some(strategy),
    );
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, 8);
    let chunk_size = eligible.len().div_ceil(threads).max(1);
    let eligible_len = eligible.len();
    let done = AtomicUsize::new(0);
    let collected: Vec<(u32, f64)> = std::thread::scope(|scope| {
        let handles: Vec<_> = eligible
            .chunks(chunk_size)
            .map(|chunk| {
                let base = &base;
                let race = &race;
                let course = &course.course;
                let done = &done;
                scope.spawn(move || {
                    let opts =
                        crate::sim::run::chart_options(REPRESENTATIVE_SEED, REPRESENTATIVE_SAMPLES);
                    let mut out = Vec::with_capacity(chunk.len());
                    for &id in chunk {
                        if is_cancelled(cancel) {
                            break;
                        }
                        let with = crate::sim::run::with_skill(data, base, id);
                        let result = crate::sim::run::run_comparison(
                            data,
                            course,
                            race,
                            base,
                            &with,
                            &opts,
                            false,
                            false,
                            None,
                        );
                        out.push((id, result.mean.max(0.0)));
                        let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
                        if let Some(p) = progress {
                            p.set_counts(finished, eligible_len);
                        }
                    }
                    out
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .flatten()
            .collect()
    });
    let _ = kb;
    collected
        .into_iter()
        .filter(|(_, value)| *value > 0.0)
        .map(|(id, value)| {
            (
                id,
                SkillGain {
                    value,
                    simulated: true,
                },
            )
        })
        .collect()
}

#[derive(Clone, Default)]
struct CandidatePool {
    own: Vec<u32>,
    friend: Vec<u32>,
}

/// Resolved candidates for one `ScenarioCoreSupport` requirement against the current roster.
#[derive(Clone, Debug)]
struct ResolvedScenarioCore {
    characters: Vec<String>,
    required: bool,
    note: String,
    own_candidates: Vec<u32>,
    friend_candidates: Vec<u32>,
}

impl ResolvedScenarioCore {
    fn has_candidates(&self) -> bool {
        !self.own_candidates.is_empty() || !self.friend_candidates.is_empty()
    }

    fn matched_card(&self, deck: &[Option<u32>; 6]) -> Option<u32> {
        for (slot, id) in deck.iter().enumerate() {
            let Some(id) = id else { continue };
            let matches = if slot == 5 {
                self.friend_candidates.contains(id)
            } else {
                self.own_candidates.contains(id)
            };
            if matches {
                return Some(*id);
            }
        }
        None
    }

    fn is_satisfied(&self, deck: &[Option<u32>; 6]) -> bool {
        !self.required || !self.has_candidates() || self.matched_card(deck).is_some()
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

#[allow(clippy::too_many_arguments)]
fn collect_core_candidates(
    kb: &Knowledge,
    roster: &Roster,
    core: &crate::career::ScenarioCoreSupport,
    trainee_name: Option<&str>,
    ids: impl Iterator<Item = u32>,
    friend: bool,
    lb_opts: recommend::DeckLbOptions,
) -> Vec<u32> {
    let mut found: Vec<((u8, u8, u8, std::cmp::Reverse<u32>), u32)> = ids
        .filter_map(|id| {
            let info = kb.cards.get(&id)?;
            if Some(info.uma.as_str()) == trainee_name {
                return None;
            }
            if !Scenario::core_support_matches(core, &info.uma, &info.kind) {
                return None;
            }
            let (lb, level, _) = card_level_lb(roster, id, friend, lb_opts);
            Some((
                (rarity_rank(&info.rarity), lb, level, std::cmp::Reverse(id)),
                id,
            ))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, id)| id).collect()
}

fn resolve_scenario_core_slots(
    kb: &Knowledge,
    ctx: &RankContext,
    roster: &Roster,
    scenario: Option<&Scenario>,
    trainee_name: Option<&str>,
    lb_opts: recommend::DeckLbOptions,
) -> Vec<ResolvedScenarioCore> {
    let Some(scenario) = scenario else {
        return Vec::new();
    };
    scenario
        .core_supports
        .iter()
        .map(|core| ResolvedScenarioCore {
            characters: core.characters.clone(),
            required: core.required,
            note: core.note.clone(),
            own_candidates: collect_core_candidates(
                kb,
                roster,
                core,
                trainee_name,
                ctx.owned.keys().copied(),
                false,
                lb_opts,
            ),
            friend_candidates: collect_core_candidates(
                kb,
                roster,
                core,
                trainee_name,
                ctx.friend.keys().copied(),
                true,
                lb_opts,
            ),
        })
        .collect()
}

fn ensure_core_candidates(pool: &mut CandidatePool, cores: &[ResolvedScenarioCore]) {
    for core in cores.iter().filter(|c| c.required) {
        for &id in &core.own_candidates {
            if !pool.own.contains(&id) {
                pool.own.push(id);
            }
        }
        for &id in &core.friend_candidates {
            if !pool.friend.contains(&id) {
                pool.friend.push(id);
            }
        }
    }
}

fn deck_satisfies_scenario_cores(deck: &[Option<u32>; 6], cores: &[ResolvedScenarioCore]) -> bool {
    cores.iter().all(|core| core.is_satisfied(deck))
}

fn required_core_card_ids(cores: &[ResolvedScenarioCore], friend: bool) -> Vec<u32> {
    let mut ids = Vec::new();
    for core in cores.iter().filter(|c| c.required) {
        let src = if friend {
            &core.friend_candidates
        } else {
            &core.own_candidates
        };
        for &id in src {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

fn card_sort_key(
    ctx: &RankContext,
    audit: Option<&CardAudit>,
    id: u32,
    friend: bool,
) -> (u8, f64, u32) {
    let kind = ctx.kinds.get(&id).cloned().unwrap_or_default();
    let (meta, _) = ctx.meta.of(id, friend, &kind);
    (
        crate::meta::meta_rank(meta),
        audit.map_or(0.0, |audit| audit.individual_score),
        id,
    )
}

fn ranked_candidates(
    ctx: &RankContext,
    audits: &HashMap<(u32, bool), CardAudit>,
    ids: &[u32],
    friend: bool,
) -> Vec<u32> {
    let mut ranked = ids.to_vec();
    ranked.sort_by(|a, b| {
        let ka = card_sort_key(ctx, audits.get(&(*a, friend)), *a, friend);
        let kb = card_sort_key(ctx, audits.get(&(*b, friend)), *b, friend);
        kb.0.cmp(&ka.0)
            .then_with(|| kb.1.total_cmp(&ka.1))
            .then_with(|| ka.2.cmp(&kb.2))
    });
    ranked
}

fn shortlist_candidates(
    kb: &Knowledge,
    ctx: &RankContext,
    audits: &HashMap<(u32, bool), CardAudit>,
    candidates: Vec<u32>,
    friend: bool,
    base_cap: usize,
    coverage_cap: usize,
) -> Vec<u32> {
    let _ = kb;
    let ranked = ranked_candidates(ctx, audits, &candidates, friend);
    let mut out: Vec<u32> = ranked.iter().take(base_cap).copied().collect();
    for &id in &ranked {
        if out.len() >= coverage_cap {
            break;
        }
        let stats = ctx.stats(id, friend);
        let kind = ctx.kinds.get(&id).map(String::as_str).unwrap_or("");
        let (meta, _) = ctx.meta.of(id, friend, kind);
        if (stats.is_some_and(|stats| stats.linked) || meta > 0.0) && !out.contains(&id) {
            out.push(id);
        }
    }
    for kind in ["Speed", "Stamina", "Power", "Guts", "Wit", "Pal", "Group"] {
        let mut taken = 0usize;
        for &id in &ranked {
            if out.len() >= coverage_cap {
                break;
            }
            if ctx.kinds.get(&id).is_some_and(|k| k == kind) {
                if !out.contains(&id) {
                    out.push(id);
                }
                taken += 1;
                if taken >= KIND_COVERAGE_PER_TYPE {
                    break;
                }
            }
        }
    }
    out
}

fn owned_candidate_ids(
    kb: &Knowledge,
    ctx: &RankContext,
    trainee_name: Option<&str>,
) -> Vec<u32> {
    let mut ids: Vec<u32> = ctx
        .owned
        .keys()
        .copied()
        .filter(|id| {
            kb.cards
                .get(id)
                .is_some_and(|info| Some(info.uma.as_str()) != trainee_name)
        })
        .collect();
    ids.sort_unstable();
    ids
}

fn friend_candidate_ids(
    kb: &Knowledge,
    ctx: &RankContext,
    trainee_name: Option<&str>,
) -> Vec<u32> {
    let mut ids: Vec<u32> = ctx
        .friend
        .keys()
        .copied()
        .filter(|id| {
            kb.cards
                .get(id)
                .is_some_and(|info| Some(info.uma.as_str()) != trainee_name)
        })
        .collect();
    ids.sort_unstable();
    ids
}

struct VariantContext {
    goal: DeckGoalInference,
    plan: Plan,
    ctx: RankContext,
    scenario_name: String,
    scenario_cores: Vec<ResolvedScenarioCore>,
    target: [f64; 5],
    scenario_weights: ScenarioWeights,
    skill_gains: HashMap<u32, SkillGain>,
    audits: HashMap<(u32, bool), CardAudit>,
    pool: CandidatePool,
    course: Option<RepresentativeCourse>,
    trainee_name: Option<String>,
    lb_opts: recommend::DeckLbOptions,
}

#[allow(clippy::too_many_arguments)]
fn prepare_variant(
    env: RecommendEnv<'_>,
    uma: &crate::knowledge::UmaInfo,
    goal: DeckGoalInference,
    scenario: Option<&str>,
    owned_only_slots: bool,
    depth: AnalysisDepth,
    lb_opts: recommend::DeckLbOptions,
    progress: Option<&Arc<DeckAnalysisProgress>>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Option<VariantContext> {
    let mut plan = Plan::default();
    plan.trainee = Some(uma.id);
    plan.style = goal.style;
    plan.surface = goal.surface;
    plan.distance = goal.distance;
    plan.friend_lb = lb_opts.friend_lb.min(4);
    if let Some(scenario_name) = scenario {
        plan.scenario = scenario_name.to_string();
    }
    prepare_plan_variant(
        env,
        plan,
        owned_only_slots,
        depth,
        lb_opts.unowned_lb,
        progress,
        cancel,
    )
}

/// Prepare a variant around an explicit plan: its trainee, goal, scenario and current deck slots
/// are kept, and so are explicit target stats (`plan.target` all zeros derives the goal's curve).
#[allow(clippy::too_many_arguments)]
fn prepare_plan_variant(
    env: RecommendEnv<'_>,
    mut plan: Plan,
    owned_only_slots: bool,
    depth: AnalysisDepth,
    unowned_lb: u8,
    progress: Option<&Arc<DeckAnalysisProgress>>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Option<VariantContext> {
    let lb_opts = recommend::DeckLbOptions {
        friend_lb: plan.friend_lb.min(4),
        unowned_lb: unowned_lb.min(4),
    };
    let kb = env.kb;
    let uma = plan.trainee.and_then(|id| kb.umas.get(&id))?;
    let goal = DeckGoalInference {
        surface: plan.surface,
        distance: plan.distance,
        style: plan.style,
    };
    let scenario_name = plan_scenario_name_for_kb(kb, &plan);
    let scenario_spec = kb.resolve_scenario_spec(&scenario_name).map(|(spec, _)| spec);
    let target = derive_target_curve(
        kb,
        plan.target,
        &scenario_name,
        scenario_spec.as_ref(),
        goal,
        env.sim_data,
    );
    plan.target = target.map(|value| value.max(0.0).round() as u32);
    let owned_chars: HashSet<&str> = env
        .roster
        .cards
        .iter()
        .filter_map(|card| kb.cards.get(&card.id))
        .filter(|info| info.uma != uma.name)
        .map(|info| info.uma.as_str())
        .collect();
    let include_unowned = !owned_only_slots && owned_chars.len() < 5;
    let mut ctx = recommend::rank_context_in_with_lb(
        &env,
        &plan,
        include_unowned,
        None,
        lb_opts.unowned_lb,
    );
    ctx.target = target;
    ctx.weights = recommend::weights_for(&plan);
    let scenario_weights = scenario_weights(&ctx, ctx.scenario.as_ref());
    let trainee_name = ctx.trainee.clone();
    let scenario_cores = resolve_scenario_core_slots(
        kb,
        &ctx,
        env.roster,
        ctx.scenario.as_ref(),
        trainee_name.as_deref(),
        lb_opts,
    );
    let course = env
        .sim_data
        .and_then(|data| representative_course(kb, data, goal.surface, goal.distance));
    let mut gains: HashMap<u32, SkillGain> = ctx
        .skill_lengths
        .iter()
        .map(|(id, value)| {
            (
                *id,
                SkillGain {
                    value: value.max(0.0),
                    simulated: false,
                },
            )
        })
        .collect();
    let own_ids = owned_candidate_ids(kb, &ctx, trainee_name.as_deref());
    let friend_ids = friend_candidate_ids(kb, &ctx, trainee_name.as_deref());
    let all_pairs: Vec<(u32, bool)> = own_ids
        .iter()
        .map(|id| (*id, false))
        .chain(friend_ids.iter().map(|id| (*id, true)))
        .collect();
    if let Some(p) = progress {
        p.set_stage(DeckAnalysisStage::IndividualCardAudit);
        p.set_counts(0, all_pairs.len());
    }
    let audit_all = |gains: &HashMap<u32, SkillGain>| -> HashMap<(u32, bool), CardAudit> {
        let input = AuditInput {
            env,
            roster: env.roster,
            plan: &plan,
            ctx: &ctx,
            goal,
            weights: ctx.weights,
            scenario: ctx.scenario.as_ref(),
            scenario_weights,
            gains,
            lb_opts,
        };
        let mut map = HashMap::new();
        for (index, (id, friend)) in all_pairs.iter().enumerate() {
            if is_cancelled(cancel) {
                break;
            }
            if let Some(audit) = audit_card(&input, *id, *friend) {
                map.insert((*id, *friend), audit);
            }
            if let Some(p) = progress {
                p.set_counts(index + 1, all_pairs.len());
            }
        }
        map
    };
    let mut all_audits = audit_all(&gains);
    let (own_base_cap, friend_base_cap) = match depth {
        AnalysisDepth::Deep => (DEEP_SHORTLIST_OWN, DEEP_SHORTLIST_FRIEND),
        AnalysisDepth::Fast => (FAST_SHORTLIST_OWN, FAST_SHORTLIST_FRIEND),
    };
    let mut provisional_pool = CandidatePool {
        own: shortlist_candidates(
            kb,
            &ctx,
            &all_audits,
            own_ids.clone(),
            false,
            own_base_cap,
            MAX_OWN_COVERAGE,
        ),
        friend: shortlist_candidates(
            kb,
            &ctx,
            &all_audits,
            friend_ids.clone(),
            true,
            friend_base_cap,
            MAX_FRIEND_COVERAGE,
        ),
    };
    ensure_core_candidates(&mut provisional_pool, &scenario_cores);
    if depth == AnalysisDepth::Deep
        && !is_cancelled(cancel)
        && let (Some(data), Some(course)) = (env.sim_data, course.as_ref())
    {
        let skills = skill_pool_entries(kb, &ctx, &plan, &provisional_pool);
        if !skills.is_empty() {
            let simulated = simulate_skill_gains(
                kb,
                data,
                course,
                goal,
                target,
                &skills,
                progress,
                cancel,
            );
            if !simulated.is_empty() {
                for (id, gain) in simulated {
                    gains.insert(id, gain);
                }
                all_audits = audit_all(&gains);
            }
        }
    }
    if is_cancelled(cancel) {
        return None;
    }
    let mut pool = CandidatePool {
        own: shortlist_candidates(
            kb,
            &ctx,
            &all_audits,
            own_ids,
            false,
            own_base_cap,
            MAX_OWN_COVERAGE,
        ),
        friend: shortlist_candidates(
            kb,
            &ctx,
            &all_audits,
            friend_ids,
            true,
            friend_base_cap,
            MAX_FRIEND_COVERAGE,
        ),
    };
    ensure_core_candidates(&mut pool, &scenario_cores);
    let mut audits = HashMap::new();
    for (id, friend) in pool
        .own
        .iter()
        .map(|id| (*id, false))
        .chain(pool.friend.iter().map(|id| (*id, true)))
    {
        if let Some(audit) = all_audits.get(&(id, friend)) {
            audits.insert((id, friend), audit.clone());
        }
    }
    Some(VariantContext {
        goal,
        plan,
        ctx,
        scenario_name,
        scenario_cores,
        target,
        scenario_weights,
        skill_gains: gains,
        audits,
        pool,
        course,
        trainee_name,
        lb_opts,
    })
}

#[derive(Clone, Copy)]
struct DeckInput<'a> {
    env: RecommendEnv<'a>,
    plan: &'a Plan,
    ctx: &'a RankContext,
    scenario_name: &'a str,
    scenario_cores: &'a [ResolvedScenarioCore],
    goal: DeckGoalInference,
    target: [f64; 5],
    weights: [f64; 5],
    gains: &'a HashMap<u32, SkillGain>,
    audits: &'a HashMap<(u32, bool), CardAudit>,
    course: Option<&'a RepresentativeCourse>,
    scenario_weights: ScenarioWeights,
    trainee: Option<&'a str>,
}

impl VariantContext {
    fn deck_input<'a>(&'a self, env: RecommendEnv<'a>) -> DeckInput<'a> {
        DeckInput {
            env,
            plan: &self.plan,
            ctx: &self.ctx,
            scenario_name: &self.scenario_name,
            scenario_cores: &self.scenario_cores,
            goal: self.goal,
            target: self.target,
            weights: self.ctx.weights,
            gains: &self.skill_gains,
            audits: &self.audits,
            course: self.course.as_ref(),
            scenario_weights: self.scenario_weights,
            trainee: self.trainee_name.as_deref(),
        }
    }
}

fn deck_stats<'a>(ctx: &'a RankContext, deck: &[Option<u32>; 6]) -> Vec<&'a CardStats> {
    let mut out = Vec::with_capacity(6);
    for (slot, id) in deck.iter().enumerate() {
        if let Some(id) = id
            && let Some(stats) = ctx.stats(*id, slot == 5)
        {
            out.push(stats);
        }
    }
    out
}

fn deck_legal(ctx: &RankContext, trainee: Option<&str>, deck: &[Option<u32>; 6]) -> bool {
    let mut chars: HashSet<&str> = HashSet::new();
    for (slot, id) in deck.iter().enumerate() {
        let Some(id) = id else { continue };
        let Some(stats) = ctx.stats(*id, slot == 5) else {
            return false;
        };
        if trainee.is_some_and(|name| name == stats.uma) {
            return false;
        }
        if !chars.insert(stats.uma.as_str()) {
            return false;
        }
    }
    true
}

fn candidate_legal(
    ctx: &RankContext,
    trainee: Option<&str>,
    deck: &[Option<u32>; 6],
    slot: usize,
    id: u32,
) -> bool {
    let friend = slot == 5;
    let Some(stats) = ctx.stats(id, friend) else {
        return false;
    };
    if trainee.is_some_and(|name| name == stats.uma) {
        return false;
    }
    for (other_slot, other_id) in deck.iter().enumerate() {
        if other_slot == slot {
            continue;
        }
        let Some(other_id) = other_id else {
            continue;
        };
        let Some(other) = ctx.stats(*other_id, other_slot == 5) else {
            continue;
        };
        if other.uma == stats.uma {
            return false;
        }
    }
    true
}

fn recovery_heal_pct(kb: &Knowledge, skill_ids: &[u32]) -> f64 {
    skill_ids
        .iter()
        .filter_map(|id| kb.skills.get(id))
        .filter(|skill| skill_role(skill) == SkillRole::Recovery)
        .flat_map(|skill| skill.effects.iter())
        .filter(|effect| effect.kind == "Stamina Recovery")
        .map(|effect| (effect.value * 100.0).clamp(0.0, 100.0))
        .sum()
}

#[derive(Default)]
struct RawEvaluation {
    score: f64,
    career: Option<CareerResult>,
    joint_ids: Vec<u32>,
    joint_lengths: f64,
    role_coverage: [bool; 3],
    total_race_bonus: f64,
    linked_count: usize,
    overflow_waste: f64,
    below_target: [f64; 5],
    stamina: Option<(bool, u32)>,
    meta_weight: f64,
    audit_score: f64,
}

fn raw_evaluate(
    input: &DeckInput<'_>,
    deck: &[Option<u32>; 6],
    runs: usize,
    seed: f64,
    weights: [f64; 5],
    skill_mult: f64,
) -> RawEvaluation {
    let kb = input.env.kb;
    let ctx = input.ctx;
    let stats = deck_stats(ctx, deck);
    let career = ctx.career_with(&stats, runs, seed);
    let mut out = RawEvaluation {
        career: career.clone(),
        ..Default::default()
    };
    if let Some(result) = &career {
        for i in 0..5 {
            let stat = result.stats_mean[i];
            let target = input.target[i];
            let value = if target > 0.0 {
                if stat < target {
                    out.below_target[i] = target - stat;
                } else {
                    out.overflow_waste += (stat - target) * OVERFLOW_WEIGHT;
                }
                stat.min(target) + (stat - target).max(0.0) * OVERFLOW_WEIGHT
            } else {
                stat
            };
            out.score += weights[i] * value;
        }
        out.score += result.sp_mean * ctx.sp_value;
    }
    for (slot, id) in deck.iter().enumerate() {
        let Some(id) = id else { continue };
        let friend = slot == 5;
        let kind = ctx.kinds.get(id).cloned().unwrap_or_default();
        let (meta, _) = ctx.meta.of(*id, friend, &kind);
        out.meta_weight += f64::from(meta);
        if let Some(audit) = input.audits.get(&(*id, friend)) {
            out.audit_score += audit.individual_score;
        }
        if let Some(card) = ctx.stats(*id, friend) {
            out.total_race_bonus += card.race_bonus;
            if card.linked {
                out.linked_count += 1;
            }
        }
    }
    out.score += out.meta_weight * META_DECK_BONUS;
    out.score += out.audit_score * DECK_AUDIT_WEIGHT;
    out.score +=
        out.total_race_bonus * input.scenario_weights.race * RACE_BONUS_SCORE_WEIGHT;
    out.score += out.linked_count as f64
        * input.scenario_weights.link
        * SCENARIO_LINK_DECK_BONUS;
    let missing_cores = input
        .scenario_cores
        .iter()
        .filter(|core| core.required && core.has_candidates() && core.matched_card(deck).is_none())
        .count();
    if missing_cores > 0 {
        out.score -= MISSING_SCENARIO_CORE_PENALTY * missing_cores as f64;
    }

    let mut offered: HashMap<u32, SkillSourceKind> = HashMap::new();
    for (slot, id) in deck.iter().enumerate() {
        let Some(id) = id else { continue };
        let friend = slot == 5;
        if let Some(info) = kb.cards.get(id) {
            for &skill in &info.hints {
                insert_source(&mut offered, skill, SkillSourceKind::Hint);
            }
            for &skill in &info.event_skills {
                insert_source(&mut offered, skill, SkillSourceKind::Event);
            }
        }
        if let Some(card) = ctx.stats(*id, friend)
            && let Some(&gold) = ctx.link_gold.get(&card.uma)
        {
            insert_source(&mut offered, gold, SkillSourceKind::LinkGold);
        }
    }
    let mut items: Vec<(u32, f64, f64)> = Vec::new();
    for (&id, _source) in &offered {
        if ctx.trainee_skills.contains(&id) {
            continue;
        }
        if skill_fit_for_kb(kb, input.plan, id) == Fit::Other {
            continue;
        }
        let Some(skill) = kb.skills.get(&id) else {
            continue;
        };
        if skill.sp == 0 || skill.category == "Unique" {
            continue;
        }
        let gain = input
            .gains
            .get(&id)
            .map(|gain| gain.value)
            .unwrap_or_else(|| ctx.skill_lengths.get(&id).copied().unwrap_or(0.0));
        if gain <= 0.0 {
            continue;
        }
        let hint_level = career
            .as_ref()
            .and_then(|result| result.hint_levels.get(&id).copied())
            .unwrap_or(0.0);
        let cost = f64::from(skill.sp) * (1.0 - career::hint_discount(hint_level)).max(0.05);
        items.push((id, gain, cost));
    }
    let budget = career.as_ref().map_or(1200.0, |result| result.sp_mean);
    let chosen = recommend::knapsack(&items, budget, |id| id / 10);
    for id in &chosen {
        if let Some((_, gain, _)) = items.iter().find(|(item, _, _)| item == id) {
            out.joint_lengths += *gain;
        }
        if let Some(skill) = kb.skills.get(id) {
            match skill_role(skill) {
                SkillRole::Accel => out.role_coverage[0] = true,
                SkillRole::Velocity => out.role_coverage[1] = true,
                SkillRole::Recovery => out.role_coverage[2] = true,
                SkillRole::Passive | SkillRole::Debuff => {}
            }
        }
    }
    out.joint_ids = chosen;
    out.score += out.joint_lengths * ctx.stats_per_length * skill_mult;
    if let (Some(result), Some(course)) = (&career, input.course) {
        let heal_pct = recovery_heal_pct(kb, &out.joint_ids);
        let estimate = crate::sim::hpcalc::estimate(
            &course.course,
            result.stats_mean[1],
            result.stats_mean[3],
            result.stats_mean[4],
            result.stats_mean[0],
            input.goal.style as usize,
            heal_pct,
        );
        let full = estimate.adjusted_full_spurt;
        if !full {
            out.score -= STAMINA_SHORT_PENALTY;
        }
        out.stamina = Some((full, estimate.adjusted_min_stamina));
    }
    out
}

fn evaluate_whole_deck(
    input: &DeckInput<'_>,
    deck: &[Option<u32>; 6],
    runs: usize,
    seed: f64,
) -> WholeDeckEvaluation {
    let raw = raw_evaluate(input, deck, runs, seed, input.weights, 1.0);
    let kb = input.env.kb;
    let mut type_counts: HashMap<String, usize> = HashMap::new();
    let mut audits = Vec::new();
    for (slot, id) in deck.iter().enumerate() {
        let Some(id) = id else { continue };
        let friend = slot == 5;
        let kind = input
            .ctx
            .kinds
            .get(id)
            .cloned()
            .or_else(|| kb.cards.get(id).map(|info| info.kind.clone()))
            .unwrap_or_default();
        if !kind.is_empty() {
            *type_counts.entry(kind).or_default() += 1;
        }
        if let Some(audit) = input.audits.get(&(*id, friend)) {
            audits.push(audit.clone());
        }
    }
    let mut strengths = Vec::new();
    let mut warnings = Vec::new();
    if let Some(career) = &raw.career {
        let met = (0..5).all(|i| {
            input.target[i] <= 0.0 || career.stats_mean[i] + 50.0 >= input.target[i]
        });
        if met {
            strengths.push(t!("Meets the target stat curve").to_string());
        }
        for i in 0..5 {
            if raw.below_target[i] > 60.0 {
                warnings.push(tf!(
                    "{} is {} below the target stat",
                    stat_name(i),
                    fmt_num(raw.below_target[i])
                ));
            }
        }
    }
    if raw.overflow_waste > 100.0 {
        warnings.push(tf!(
            "About {} stat points spill past the target (overflow)",
            fmt_num(raw.overflow_waste)
        ));
    }
    let mut roles = Vec::new();
    if raw.role_coverage[0] {
        roles.push(t!("Accel"));
    }
    if raw.role_coverage[1] {
        roles.push(t!("Velocity"));
    }
    if raw.role_coverage[2] {
        roles.push(t!("Recovery"));
    }
    if !roles.is_empty() {
        strengths.push(tf!("Skill pool covers {}", roles.join(" / ")));
    }
    if !raw.role_coverage[0] {
        warnings.push(t!("No fitting Accel skill in the 6-card pool").to_string());
    }
    if !raw.role_coverage[2]
        && matches!(input.goal.distance, Distance::Medium | Distance::Long)
    {
        warnings.push(tf!(
            "No Recovery skill in the pool for a {} race",
            input.goal.distance.label()
        ));
    }
    if raw.total_race_bonus > 0.0 {
        strengths.push(tf!("Race Bonus totals {}%", fmt_num(raw.total_race_bonus)));
    }
    if raw.linked_count > 0 {
        strengths.push(tf!(
            "{} scenario-linked card(s) match {}",
            raw.linked_count,
            input.scenario_name
        ));
    }
    for core in input.scenario_cores.iter().filter(|c| c.required) {
        if let Some(id) = core.matched_card(deck) {
            let label = kb
                .cards
                .get(&id)
                .map(|info| format!("{} [{}]", info.uma, info.title))
                .unwrap_or_else(|| format!("Card {id}"));
            strengths.push(tf!(
                "Includes mandatory {} core card: {}",
                input.scenario_name,
                label
            ));
        } else if core.has_candidates() {
            warnings.push(tf!(
                "Missing mandatory {} core card ({})",
                input.scenario_name,
                core.characters.join(" / ")
            ));
        }
    }
    if raw.meta_weight > 0.0 {
        strengths.push(t!("Backed by the community meta sheet").to_string());
    }
    if let Some((full, needed)) = raw.stamina {
        if full {
            strengths.push(tf!(
                "Stamina supports a full spurt (needs about {} Stamina)",
                needed
            ));
        } else {
            warnings.push(tf!(
                "Stamina falls short of a full spurt (needs about {} Stamina)",
                needed
            ));
        }
    }
    if strengths.is_empty() {
        strengths.push(t!("Balanced 6-card set").to_string());
    }
    let verdict = match &raw.career {
        Some(career) => tf!(
            "Verified 6-card deck: {} score · SP {} · {}% Race Bonus",
            fmt_num(raw.score),
            fmt_num(career.sp_mean),
            fmt_num(raw.total_race_bonus)
        ),
        None => tf!("Verified 6-card deck: {} score", fmt_num(raw.score)),
    };
    let target_achieved = raw
        .career
        .as_ref()
        .map_or([0.0; 5], |career| career.stats_mean);
    WholeDeckEvaluation {
        score: raw.score,
        career: raw.career,
        target: input.target,
        target_achieved,
        overflow_waste: raw.overflow_waste,
        stamina_sufficient: raw.stamina.map(|(full, _)| full),
        stamina_needed: raw.stamina.map(|(_, needed)| needed),
        type_counts,
        total_race_bonus: raw.total_race_bonus,
        scenario_link_synergy: raw.linked_count as f64 * input.scenario_weights.link,
        joint_skill_ids: raw.joint_ids,
        joint_skill_lengths: raw.joint_lengths,
        role_coverage: raw.role_coverage,
        strengths,
        warnings,
        verdict,
        audits,
    }
}

#[allow(clippy::too_many_arguments)]
fn score_decks_parallel(
    input: &DeckInput<'_>,
    decks: &[[Option<u32>; 6]],
    runs: usize,
    seed: f64,
    cancel: Option<&Arc<AtomicBool>>,
    override_weights: Option<([f64; 5], f64)>,
) -> Vec<f64> {
    let (weights, skill_mult) = override_weights.unwrap_or((input.weights, 1.0));
    if decks.len() <= 1 {
        return decks
            .iter()
            .map(|deck| {
                if is_cancelled(cancel) {
                    f64::NEG_INFINITY
                } else {
                    raw_evaluate(input, deck, runs, seed, weights, skill_mult).score
                }
            })
            .collect();
    }
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, 8);
    let chunk_size = decks.len().div_ceil(threads).max(1);
    let mut indexed: Vec<(usize, f64)> = std::thread::scope(|scope| {
        let handles: Vec<_> = decks
            .chunks(chunk_size)
            .enumerate()
            .map(|(chunk_index, chunk)| {
                let offset = chunk_index * chunk_size;
                scope.spawn(move || {
                    chunk
                        .iter()
                        .enumerate()
                        .map(|(i, deck)| {
                            let score = if is_cancelled(cancel) {
                                f64::NEG_INFINITY
                            } else {
                                raw_evaluate(input, deck, runs, seed, weights, skill_mult).score
                            };
                            (offset + i, score)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .flatten()
            .collect()
    });
    indexed.sort_by_key(|(index, _)| *index);
    indexed.into_iter().map(|(_, score)| score).collect()
}

fn best_index(scores: &[f64]) -> Option<usize> {
    let mut best_index = None;
    let mut best_score = f64::NEG_INFINITY;
    for (index, score) in scores.iter().enumerate() {
        if *score > best_score + SCORE_EPS {
            best_score = *score;
            best_index = Some(index);
        }
    }
    best_index
}

#[allow(clippy::too_many_arguments)]
fn build_seed(
    input: &DeckInput<'_>,
    own_order: &[u32],
    friend_order: &[u32],
    own_anchor: Option<(usize, u32)>,
    friend_anchor: Option<u32>,
    seed_weights: [f64; 5],
    skill_mult: f64,
    runs: usize,
    cancel: Option<&Arc<AtomicBool>>,
) -> Option<[Option<u32>; 6]> {
    let mut deck = [None; 6];
    if let Some(anchor) = friend_anchor
        && candidate_legal(input.ctx, input.trainee, &deck, 5, anchor)
    {
        deck[5] = Some(anchor);
    }
    if let Some((slot, anchor)) = own_anchor
        && slot < 5
        && candidate_legal(input.ctx, input.trainee, &deck, slot, anchor)
    {
        deck[slot] = Some(anchor);
    }
    for slot in 0..5 {
        if deck[slot].is_some() {
            continue;
        }
        if is_cancelled(cancel) {
            break;
        }
        let mut top: Vec<u32> = Vec::new();
        for &id in own_order {
            if !candidate_legal(input.ctx, input.trainee, &deck, slot, id) {
                continue;
            }
            top.push(id);
            if top.len() >= GREEDY_CANDIDATES {
                break;
            }
        }
        if top.is_empty() {
            continue;
        }
        let attempts: Vec<[Option<u32>; 6]> = top
            .iter()
            .map(|id| {
                let mut candidate = deck;
                candidate[slot] = Some(*id);
                candidate
            })
            .collect();
        let scores = score_decks_parallel(
            input,
            &attempts,
            runs,
            CAREER_SEED,
            cancel,
            Some((seed_weights, skill_mult)),
        );
        if let Some(index) = best_index(&scores) {
            deck[slot] = Some(top[index]);
        }
    }
    if deck[5].is_none() {
        let mut top: Vec<u32> = Vec::new();
        for &id in friend_order {
            if !candidate_legal(input.ctx, input.trainee, &deck, 5, id) {
                continue;
            }
            top.push(id);
            if top.len() >= GREEDY_CANDIDATES {
                break;
            }
        }
        if !top.is_empty() {
            let attempts: Vec<[Option<u32>; 6]> = top
                .iter()
                .map(|id| {
                    let mut candidate = deck;
                    candidate[5] = Some(*id);
                    candidate
                })
                .collect();
            let scores = score_decks_parallel(
                input,
                &attempts,
                runs,
                CAREER_SEED,
                cancel,
                Some((seed_weights, skill_mult)),
            );
            if let Some(index) = best_index(&scores) {
                deck[5] = Some(top[index]);
            }
        }
    }
    deck.iter().all(Option::is_some).then_some(deck)
}

struct RefinedDeck {
    deck: [Option<u32>; 6],
    #[allow(dead_code)]
    score: f64,
    #[allow(dead_code)]
    initial_score: f64,
}

#[allow(clippy::too_many_arguments)]
fn refine_deck(
    input: &DeckInput<'_>,
    own_order: &[u32],
    friend_order: &[u32],
    mut deck: [Option<u32>; 6],
    locked: [bool; 6],
    depth: AnalysisDepth,
    cancel: Option<&Arc<AtomicBool>>,
) -> RefinedDeck {
    let runs = match depth {
        AnalysisDepth::Deep => SEARCH_RUNS,
        AnalysisDepth::Fast => FAST_SEARCH_RUNS,
    };
    let candidates_per_slot = match depth {
        AnalysisDepth::Deep => DEEP_SWAP_CANDIDATES,
        AnalysisDepth::Fast => FAST_SWAP_CANDIDATES,
    };
    let mut best_score =
        score_decks_parallel(input, &[deck], runs, CAREER_SEED, cancel, None)[0];
    let initial_score = best_score;
    let enforce_cores = deck_satisfies_scenario_cores(&deck, input.scenario_cores);
    for _pass in 0..MAX_SWAP_PASSES {
        if is_cancelled(cancel) {
            break;
        }
        let mut improved = false;
        for slot in 0..6 {
            if locked[slot] {
                continue;
            }
            let order = if slot == 5 { friend_order } else { own_order };
            let legal: Vec<u32> = order
                .iter()
                .copied()
                .filter(|id| Some(*id) != deck[slot])
                .filter(|id| candidate_legal(input.ctx, input.trainee, &deck, slot, *id))
                .filter(|id| {
                    if !enforce_cores {
                        return true;
                    }
                    let mut candidate = deck;
                    candidate[slot] = Some(*id);
                    deck_satisfies_scenario_cores(&candidate, input.scenario_cores)
                })
                .take(candidates_per_slot)
                .collect();
            if legal.is_empty() {
                continue;
            }
            let attempts: Vec<[Option<u32>; 6]> = legal
                .iter()
                .map(|id| {
                    let mut candidate = deck;
                    candidate[slot] = Some(*id);
                    candidate
                })
                .collect();
            let scores = score_decks_parallel(input, &attempts, runs, CAREER_SEED, cancel, None);
            if let Some(index) = best_index(&scores)
                && scores[index] > best_score + SCORE_EPS
            {
                deck = attempts[index];
                best_score = scores[index];
                improved = true;
            }
        }
        if depth == AnalysisDepth::Deep && !improved && !is_cancelled(cancel) {
            let friend_candidates: Vec<u32> = friend_order
                .iter()
                .copied()
                .filter(|id| Some(*id) != deck[5])
                .filter(|id| candidate_legal(input.ctx, input.trainee, &deck, 5, *id))
                .take(PAIR_CANDIDATES)
                .collect();
            let mut best_pair: Option<([Option<u32>; 6], f64)> = None;
            for slot in 0..5 {
                if locked[slot] {
                    continue;
                }
                let own_candidates: Vec<u32> = own_order
                    .iter()
                    .copied()
                    .filter(|id| Some(*id) != deck[slot])
                    .filter(|id| candidate_legal(input.ctx, input.trainee, &deck, slot, *id))
                    .take(PAIR_CANDIDATES)
                    .collect();
                let mut attempts: Vec<[Option<u32>; 6]> = Vec::new();
                for own in &own_candidates {
                    for friend in &friend_candidates {
                        let mut candidate = deck;
                        candidate[slot] = Some(*own);
                        candidate[5] = Some(*friend);
                        if deck_legal(input.ctx, input.trainee, &candidate)
                            && (!enforce_cores
                                || deck_satisfies_scenario_cores(&candidate, input.scenario_cores))
                        {
                            attempts.push(candidate);
                        }
                    }
                }
                if attempts.is_empty() {
                    continue;
                }
                let scores = score_decks_parallel(input, &attempts, runs, CAREER_SEED, cancel, None);
                for (candidate, score) in attempts.into_iter().zip(scores) {
                    if score > best_score + SCORE_EPS
                        && best_pair
                            .as_ref()
                            .is_none_or(|(_, best)| score > *best)
                    {
                        best_pair = Some((candidate, score));
                    }
                }
            }
            if let Some((candidate, score)) = best_pair {
                deck = candidate;
                best_score = score;
                improved = true;
            }
        }
        if !improved {
            break;
        }
    }
    RefinedDeck {
        deck,
        score: best_score,
        initial_score,
    }
}

fn search_variant(
    env: RecommendEnv<'_>,
    variant: &VariantContext,
    depth: AnalysisDepth,
    progress: Option<&Arc<DeckAnalysisProgress>>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Vec<([Option<u32>; 6], f64)> {
    let input = variant.deck_input(env);
    let own_order = ranked_candidates(&variant.ctx, &variant.audits, &variant.pool.own, false);
    let friend_order =
        ranked_candidates(&variant.ctx, &variant.audits, &variant.pool.friend, true);
    if own_order.is_empty() || friend_order.is_empty() {
        return Vec::new();
    }
    let base_weights = variant.ctx.weights;
    let speed_wit = [
        base_weights[0] * 1.25,
        base_weights[1] * 0.8,
        base_weights[2] * 0.9,
        base_weights[3] * 0.7,
        base_weights[4] * 1.35,
    ];
    let stamina_skill = [
        base_weights[0] * 0.85,
        base_weights[1] * 1.35,
        base_weights[2] * 1.15,
        base_weights[3] * 0.85,
        base_weights[4] * 0.95,
    ];
    let mut seed_specs: Vec<(Option<(usize, u32)>, Option<u32>, [f64; 5], f64)> = Vec::new();
    // Always generate both Own-slot and Friend-Borrow placements for mandatory scenario core cards
    // so the whole-deck scorer picks whichever arrangement yields the stronger 6-card set.
    for core in variant.scenario_cores.iter().filter(|c| c.required) {
        if let Some(&own_core) = core.own_candidates.first() {
            seed_specs.push((Some((0, own_core)), None, base_weights, 1.0));
        }
        if let Some(&friend_core) = core.friend_candidates.first() {
            seed_specs.push((None, Some(friend_core), base_weights, 1.0));
        }
    }
    let anchor_count = if depth == AnalysisDepth::Deep {
        FRIEND_ANCHORS
    } else {
        1
    };
    for anchor in friend_order.iter().take(anchor_count) {
        seed_specs.push((None, Some(*anchor), base_weights, 1.0));
    }
    seed_specs.push((None, None, base_weights, 1.0));
    if depth == AnalysisDepth::Deep {
        seed_specs.push((None, None, speed_wit, 1.0));
        seed_specs.push((None, None, stamina_skill, 1.6));
    }
    let greedy_runs = match depth {
        AnalysisDepth::Deep => GREEDY_RUNS,
        AnalysisDepth::Fast => FAST_SEARCH_RUNS,
    };
    let mut seed_decks: Vec<[Option<u32>; 6]> = Vec::new();
    for (own_anchor, friend_anchor, weights, skill_mult) in seed_specs {
        if is_cancelled(cancel) {
            break;
        }
        if let Some(deck) = build_seed(
            &input,
            &own_order,
            &friend_order,
            own_anchor,
            friend_anchor,
            weights,
            skill_mult,
            greedy_runs,
            cancel,
        ) && !seed_decks.contains(&deck)
        {
            seed_decks.push(deck);
        }
    }
    if seed_decks.is_empty() {
        return Vec::new();
    }
    let seed_scores =
        score_decks_parallel(&input, &seed_decks, greedy_runs, CAREER_SEED, cancel, None);
    let mut ordered_seeds: Vec<([Option<u32>; 6], f64)> =
        seed_decks.into_iter().zip(seed_scores).collect();
    ordered_seeds.sort_by(|a, b| b.1.total_cmp(&a.1));
    let keep = match depth {
        AnalysisDepth::Deep => MAX_REFINED_SEEDS,
        AnalysisDepth::Fast => 2,
    };
    ordered_seeds.truncate(keep);
    if let Some(p) = progress {
        p.set_stage(DeckAnalysisStage::WholeDeckSearch);
        p.set_counts(0, ordered_seeds.len());
    }
    let mut refined: Vec<([Option<u32>; 6], f64)> = ordered_seeds
        .iter()
        .map(|(deck, score)| (*deck, *score))
        .collect();
    for (index, (seed, _)) in ordered_seeds.iter().enumerate() {
        if is_cancelled(cancel) {
            break;
        }
        let result = refine_deck(
            &input,
            &own_order,
            &friend_order,
            *seed,
            [false; 6],
            depth,
            cancel,
        );
        if refined.iter().all(|(deck, _)| *deck != result.deck) {
            refined.push((result.deck, result.score));
        }
        if let Some(p) = progress {
            p.set_counts(index + 1, keep);
        }
    }
    refined
}

fn deck_diff_count(a: &[Option<u32>; 6], b: &[Option<u32>; 6]) -> usize {
    let ids = |deck: &[Option<u32>; 6]| -> HashSet<u32> {
        deck.iter().flatten().copied().collect()
    };
    let left = ids(a);
    let right = ids(b);
    left.symmetric_difference(&right).count()
}

fn card_pick_from_audit(
    ctx: &RankContext,
    audits: &HashMap<(u32, bool), CardAudit>,
    id: u32,
    friend: bool,
) -> CardPick {
    let kind = ctx.kinds.get(&id).cloned().unwrap_or_default();
    let (meta, _) = ctx.meta.of(id, friend, &kind);
    let audit = audits.get(&(id, friend));
    let score = audit.map_or(0.0, |audit| audit.individual_score) as f32;
    let reason = if let Some(audit) = audit {
        let highlight = summarize_stat_audit(&audit.stat);
        let skill = audit.skill.verdict.clone();
        let mut parts = vec![format!("{} {}", recommend::rarity_label(id), kind)];
        if !highlight.is_empty() {
            parts.push(highlight);
        }
        if !skill.is_empty() {
            parts.push(skill);
        }
        parts.join(" · ")
    } else {
        format!("{} {}", recommend::rarity_label(id), kind)
    };
    CardPick {
        id,
        score,
        meta,
        reason,
    }
}

fn summarize_stat_audit(stat: &CardStatAudit) -> String {
    let highlights = compose_highlight_summary(stat);
    highlights.join(" · ")
}

fn slot_card(
    env: RecommendEnv<'_>,
    ctx: &RankContext,
    audits: &HashMap<(u32, bool), CardAudit>,
    id: u32,
    friend: bool,
    lb_opts: recommend::DeckLbOptions,
    override_lb: Option<u8>,
) -> DeckSlotCard {
    let kind = ctx.kinds.get(&id).cloned().unwrap_or_default();
    let (meta, why) = ctx.meta.of(id, friend, &kind);
    let audit = audits.get(&(id, friend));
    let stat_summary = audit
        .map(|audit| summarize_stat_audit(&audit.stat))
        .unwrap_or_default();
    let skill_summary = audit
        .map(|audit| audit.skill.verdict.clone())
        .unwrap_or_default();
    let card_score = audit.map(|audit| audit.individual_score as f32);
    let is_scenario_core = ctx.scenario.as_ref().is_some_and(|sc| {
        env.kb
            .cards
            .get(&id)
            .is_some_and(|info| sc.is_required_core_support(&info.uma, &info.kind))
    });
    let mut parts = Vec::new();
    if is_scenario_core {
        parts.push(t!("⭐ Scenario core").to_string());
    }
    if meta > 0.0 {
        parts.push(format!("{} {why}", crate::meta::stars(meta)));
    }
    parts.push(format!("{} {}", recommend::rarity_label(id), kind));
    if !stat_summary.is_empty() {
        parts.push(stat_summary.clone());
    }
    if !skill_summary.is_empty() {
        parts.push(skill_summary.clone());
    }
    let mut card = recommend::deck_slot_card_in_with_lb(
        env.roster,
        id,
        &parts.join(" · "),
        friend,
        lb_opts,
        override_lb,
    );
    card.stat_summary = stat_summary;
    card.skill_summary = skill_summary;
    card.card_score = card_score;
    card.is_scenario_core = is_scenario_core;
    card
}

fn finalize_set(mut set: RecommendedDeckSet) -> RecommendedDeckSet {
    let _engine_label = set.engine.label();
    if set.synergy_verdict.is_empty() {
        set.synergy_verdict = t!("Whole-deck synergy verified").to_string();
    }
    if set.strengths.is_empty() {
        set.strengths.push(t!("Balanced 6-card set").to_string());
    }
    let _top_skills = set.top_skills.len();
    let _ai_notice = set.ai_notice.is_some();
    if set.deck_score.is_none() {
        set.deck_score = Some(0.0);
    }
    let _warnings = set.warnings.len();
    for card in set.cards.iter_mut().chain(set.friend.iter_mut()) {
        if card.stat_summary.is_empty() {
            card.stat_summary = t!("No key effect").to_string();
        }
        if card.skill_summary.is_empty() {
            card.skill_summary = t!("No fitting skills").to_string();
        }
        if card.card_score.is_none() {
            card.card_score = Some(0.0);
        }
    }
    set
}

#[allow(clippy::too_many_arguments)]
fn build_set(
    env: RecommendEnv<'_>,
    variant: &VariantContext,
    deck: &[Option<u32>; 6],
    evaluation: &WholeDeckEvaluation,
    index: usize,
    primary: &DeckGoalInference,
    variant_kind: SetVariant,
    inferred_goal: bool,
) -> RecommendedDeckSet {
    let mut cards = Vec::with_capacity(5);
    for slot in 0..5 {
        if let Some(id) = deck[slot] {
            cards.push(slot_card(
                env,
                &variant.ctx,
                &variant.audits,
                id,
                false,
                variant.lb_opts,
                None,
            ));
        }
    }
    let friend = deck[5].map(|id| {
        slot_card(
            env,
            &variant.ctx,
            &variant.audits,
            id,
            true,
            variant.lb_opts,
            None,
        )
    });
    let mut basis = Vec::new();
    if variant.ctx.common.is_some() && variant.ctx.scenario.is_some() {
        basis.push("simulation");
    }
    if !variant.ctx.meta.owned.is_empty() || !variant.ctx.meta.friend.is_empty() {
        basis.push("community meta");
    }
    if basis.is_empty() {
        basis.push("data");
    }
    let title = match variant_kind {
        SetVariant::Goal(_) if index == 0 => tf!("Set {} · Best Overall", index + 1),
        SetVariant::Goal(goal) => {
            let dim = if goal.style != primary.style {
                goal.style.short()
            } else if goal.distance != primary.distance {
                goal.distance.label()
            } else {
                goal.surface.label()
            };
            tf!("Set {} · {} variant", index + 1, dim)
        }
        SetVariant::Archetype(a) if a % 2 == 0 => tf!("Set {} · Speed/Wit Tempo", index + 1),
        SetVariant::Archetype(_) => tf!("Set {} · Stamina/Skill Focus", index + 1),
    };
    let top_skills = evaluation
        .joint_skill_ids
        .iter()
        .take(6)
        .map(|id| env.kb.skill_name(*id))
        .collect();
    let set = RecommendedDeckSet {
        title,
        uma_id: variant.plan.trainee.unwrap_or(0),
        style: variant.goal.style,
        surface: variant.goal.surface,
        distance: variant.goal.distance,
        scenario: variant.scenario_name.clone(),
        inferred_goal,
        cards,
        friend,
        expected_stats: evaluation.career.as_ref().map(|career| career.stats_mean),
        expected_sp: evaluation.career.as_ref().map(|career| career.sp_mean),
        claim_basis: basis.join(" + "),
        deck_score: Some(evaluation.score as f32),
        synergy_verdict: evaluation.verdict.clone(),
        strengths: evaluation.strengths.clone(),
        warnings: evaluation.warnings.clone(),
        top_skills,
        engine: DeckAnalysisEngine::LocalDeep,
        ai_notice: None,
    };
    finalize_set(set)
}

struct VariantPlan {
    kind: SetVariant,
    vc: VariantContext,
}

#[derive(Clone)]
struct DeckCandidate {
    variant_index: usize,
    deck: [Option<u32>; 6],
    search_score: f64,
    verified: Option<WholeDeckEvaluation>,
}

struct StageOneFinalist {
    variant_index: usize,
    deck: [Option<u32>; 6],
    evaluation: WholeDeckEvaluation,
}

struct StageOne {
    variants: Vec<VariantPlan>,
    finalists: Vec<StageOneFinalist>,
    primary: DeckGoalInference,
    inferred_goal: bool,
}

#[allow(clippy::too_many_arguments)]
fn run_stage_one(
    env: &RecommendEnv<'_>,
    uma_id: u32,
    style: Option<Style>,
    surface: Option<Surface>,
    distance: Option<Distance>,
    scenario: Option<&str>,
    count: usize,
    owned_only_slots: bool,
    depth: AnalysisDepth,
    lb_opts: recommend::DeckLbOptions,
    progress: Option<&Arc<DeckAnalysisProgress>>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Option<StageOne> {
    if is_cancelled(cancel) {
        return None;
    }
    let kb = env.kb;
    let uma = kb.umas.get(&uma_id)?;
    let bias = GoalBias::for_uma(kb, uma);
    let inferred = recommend::infer_goal_for_uma(kb, uma);
    let inferred_goal = style.is_none() || surface.is_none() || distance.is_none();
    let primary = DeckGoalInference {
        surface: surface.unwrap_or(inferred.surface),
        distance: distance.unwrap_or(inferred.distance),
        style: style.unwrap_or(inferred.style),
    };
    let count = count.clamp(1, 3);
    let mut variant_specs: Vec<(SetVariant, DeckGoalInference)> =
        vec![(SetVariant::Goal(primary), primary)];
    if count > 1 {
        for goal in recommend::alternate_goals(
            uma,
            primary,
            &bias,
            style.is_none(),
            surface.is_none(),
            distance.is_none(),
        ) {
            if variant_specs.len() >= 3 {
                break;
            }
            if variant_specs.iter().all(|(_, existing)| *existing != goal) {
                variant_specs.push((SetVariant::Goal(goal), goal));
            }
        }
    }
    let wanted_variants = if count > 1 { 3 } else { 1 };
    let mut archetype = 0u8;
    while variant_specs.len() < wanted_variants {
        variant_specs.push((SetVariant::Archetype(archetype), primary));
        archetype += 1;
    }
    let mut variants: Vec<VariantPlan> = Vec::new();
    for (kind, goal) in variant_specs {
        if is_cancelled(cancel) {
            break;
        }
        if let Some(vc) = prepare_variant(
            *env,
            uma,
            goal,
            scenario,
            owned_only_slots,
            depth,
            lb_opts,
            progress,
            cancel,
        ) {
            variants.push(VariantPlan { kind, vc });
        }
    }
    if variants.is_empty() {
        return None;
    }
    let mut candidates: Vec<DeckCandidate> = Vec::new();
    for (variant_index, variant) in variants.iter().enumerate() {
        if is_cancelled(cancel) {
            break;
        }
        for (deck, search_score) in search_variant(*env, &variant.vc, depth, progress, cancel) {
            candidates.push(DeckCandidate {
                variant_index,
                deck,
                search_score,
                verified: None,
            });
        }
    }
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| b.search_score.total_cmp(&a.search_score));
    let mut unique_candidates: Vec<DeckCandidate> = Vec::new();
    for candidate in candidates {
        if let Some(existing) = unique_candidates
            .iter_mut()
            .find(|existing| existing.deck == candidate.deck)
        {
            if candidate.search_score > existing.search_score {
                *existing = candidate;
            }
        } else {
            unique_candidates.push(candidate);
        }
    }
    let mut finalists: Vec<DeckCandidate> = Vec::new();
    for candidate in &unique_candidates {
        if finalists.len() >= MAX_FINALISTS {
            break;
        }
        if finalists
            .iter()
            .all(|existing| deck_diff_count(&existing.deck, &candidate.deck) >= 2)
        {
            finalists.push(candidate.clone());
        }
    }
    let wanted_finalists = count.min(unique_candidates.len());
    if finalists.len() < wanted_finalists {
        for candidate in &unique_candidates {
            if finalists.len() >= wanted_finalists {
                break;
            }
            if finalists.iter().all(|existing| existing.deck != candidate.deck) {
                finalists.push(candidate.clone());
            }
        }
    }
    if let Some(p) = &progress {
        p.set_stage(DeckAnalysisStage::FinalVerification);
        p.set_counts(0, finalists.len());
    }
    let finalist_count = finalists.len();
    for (index, finalist) in finalists.iter_mut().enumerate() {
        if is_cancelled(cancel) {
            break;
        }
        let variant = &variants[finalist.variant_index];
        let input = variant.vc.deck_input(*env);
        finalist.verified = Some(evaluate_whole_deck(
            &input,
            &finalist.deck,
            VERIFY_RUNS,
            VERIFY_SEED,
        ));
        if let Some(p) = progress {
            p.set_counts(index + 1, finalist_count);
        }
    }
    finalists.retain(|finalist| finalist.verified.is_some());
    finalists.sort_by(|a, b| {
        let sa = a.verified.as_ref().map_or(f64::MIN, |eval| eval.score);
        let sb = b.verified.as_ref().map_or(f64::MIN, |eval| eval.score);
        sb.total_cmp(&sa)
            .then_with(|| b.search_score.total_cmp(&a.search_score))
            .then_with(|| a.deck.cmp(&b.deck))
    });
    let mut selected: Vec<&DeckCandidate> = Vec::new();
    for finalist in &finalists {
        if selected.len() >= count {
            break;
        }
        if selected
            .iter()
            .all(|existing| deck_diff_count(&existing.deck, &finalist.deck) >= 2)
        {
            selected.push(finalist);
        }
    }
    if selected.len() < count {
        for finalist in &finalists {
            if selected.len() >= count {
                break;
            }
            if selected.iter().all(|existing| existing.deck != finalist.deck) {
                selected.push(finalist);
            }
        }
    }
    let selected_finalists: Vec<StageOneFinalist> = selected
        .into_iter()
        .filter_map(|finalist| {
            let evaluation = finalist.verified.clone()?;
            Some(StageOneFinalist {
                variant_index: finalist.variant_index,
                deck: finalist.deck,
                evaluation,
            })
        })
        .collect();
    if selected_finalists.is_empty() {
        return None;
    }
    Some(StageOne {
        variants,
        finalists: selected_finalists,
        primary,
        inferred_goal,
    })
}

fn build_stage_sets(
    env: &RecommendEnv<'_>,
    stage: &StageOne,
    uma_id: u32,
) -> Vec<RecommendedDeckSet> {
    let mut sets = Vec::new();
    for (index, finalist) in stage.finalists.iter().enumerate() {
        let variant = &stage.variants[finalist.variant_index];
        let mut set = build_set(
            *env,
            &variant.vc,
            &finalist.deck,
            &finalist.evaluation,
            index,
            &stage.primary,
            variant.kind,
            stage.inferred_goal,
        );
        set.uma_id = uma_id;
        sets.push(set);
    }
    sets
}

/// Deterministic deep deck recommendation with depth, progress and cancellation hooks.
#[allow(clippy::too_many_arguments)]
pub(crate) fn suggest_decks_deep(
    env: &RecommendEnv<'_>,
    uma_id: u32,
    style: Option<Style>,
    surface: Option<Surface>,
    distance: Option<Distance>,
    scenario: Option<&str>,
    count: usize,
    owned_only_slots: bool,
    depth: AnalysisDepth,
    progress: Option<Arc<DeckAnalysisProgress>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<RecommendedDeckSet> {
    let Some(stage) = run_stage_one(
        env,
        uma_id,
        style,
        surface,
        distance,
        scenario,
        count,
        owned_only_slots,
        depth,
        recommend::DeckLbOptions::default(),
        progress.as_ref(),
        cancel.as_ref(),
    ) else {
        return Vec::new();
    };
    build_stage_sets(env, &stage, uma_id)
}

/// Re-evaluate an already-chosen 6-card deck with non-destructive What-If LB overrides
/// (never mutating `account/support_cards.md`), updating expected stats, SP, synergy,
/// warnings, and per-card audits from the real local career simulator.
pub(crate) fn reevaluate_deck_set_with_lb(
    env: &RecommendEnv<'_>,
    set: &crate::agent::DeckSetVisual,
    lb_opts: recommend::DeckLbOptions,
    overrides: &HashMap<(usize, u32), u8>,
) -> Option<crate::agent::DeckSetVisual> {
    let kb = env.kb;
    let goal = DeckGoalInference {
        surface: set.surface,
        distance: set.distance,
        style: set.style,
    };
    let mut plan = Plan::default();
    plan.trainee = (set.uma_id != 0).then_some(set.uma_id);
    plan.style = set.style;
    plan.surface = set.surface;
    plan.distance = set.distance;
    plan.friend_lb = lb_opts.friend_lb.min(4);
    plan.scenario = set.scenario.clone();
    let scenario_name = plan_scenario_name_for_kb(kb, &plan);
    let scenario_spec = kb.resolve_scenario_spec(&scenario_name).map(|(spec, _)| spec);
    let target = derive_target_curve(
        kb,
        plan.target,
        &scenario_name,
        scenario_spec.as_ref(),
        goal,
        env.sim_data,
    );
    plan.target = target.map(|value| value.max(0.0).round() as u32);
    let mut ctx = recommend::rank_context_in_with_lb(env, &plan, true, None, lb_opts.unowned_lb);
    ctx.target = target;
    ctx.weights = recommend::weights_for(&plan);
    let scenario_weights = scenario_weights(&ctx, ctx.scenario.as_ref());
    let trainee_name = ctx.trainee.clone();
    let scenario_cores = resolve_scenario_core_slots(
        kb,
        &ctx,
        env.roster,
        ctx.scenario.as_ref(),
        trainee_name.as_deref(),
        lb_opts,
    );
    let names = crate::career::effect_names(kb);
    let mut deck: [Option<u32>; 6] = [None; 6];
    let mut resolved_overrides: HashMap<(usize, u32), u8> = HashMap::new();
    for (slot, card) in set.cards.iter().take(5).enumerate() {
        deck[slot] = Some(card.id);
        let ov = overrides.get(&(slot, card.id)).copied().unwrap_or(card.lb).min(4);
        resolved_overrides.insert((slot, card.id), ov);
        if let Some(ci) = kb.cards.get(&card.id) {
            let level = Rarity::from_id(card.id).map_or(50, |r| u32::from(r.max_level(ov)));
            ctx.owned.insert(
                card.id,
                crate::career::card_stats(ci, level, &names, ctx.scenario.as_ref()),
            );
        }
    }
    if let Some(friend) = &set.friend {
        deck[5] = Some(friend.id);
        let ov = overrides
            .get(&(5, friend.id))
            .copied()
            .unwrap_or(friend.lb)
            .min(4);
        resolved_overrides.insert((5, friend.id), ov);
        if let Some(ci) = kb.cards.get(&friend.id) {
            let level = Rarity::from_id(friend.id).map_or(50, |r| u32::from(r.max_level(ov)));
            ctx.friend.insert(
                friend.id,
                crate::career::card_stats(ci, level, &names, ctx.scenario.as_ref()),
            );
        }
    }
    let course = env
        .sim_data
        .and_then(|data| representative_course(kb, data, goal.surface, goal.distance));
    let gains: HashMap<u32, SkillGain> = ctx
        .skill_lengths
        .iter()
        .map(|(id, value)| {
            (
                *id,
                SkillGain {
                    value: value.max(0.0),
                    simulated: false,
                },
            )
        })
        .collect();
    let audit_input = AuditInput {
        env: *env,
        roster: env.roster,
        plan: &plan,
        ctx: &ctx,
        goal,
        weights: ctx.weights,
        scenario: ctx.scenario.as_ref(),
        scenario_weights,
        gains: &gains,
        lb_opts,
    };
    let mut audits = HashMap::new();
    for (slot, id) in deck.iter().enumerate() {
        if let Some(id) = id {
            let friend = slot == 5;
            if let Some(mut audit) = audit_card(&audit_input, *id, friend) {
                if let Some(&ov) = resolved_overrides.get(&(slot, *id)) {
                    let level = Rarity::from_id(*id).map_or(50, |r| r.max_level(ov));
                    audit.stat.lb = ov;
                    audit.stat.level = level;
                    audit.stat.unique_active = kb
                        .cards
                        .get(id)
                        .and_then(|ci| ci.unique.as_ref())
                        .is_some_and(|u| u32::from(level) >= u.level);
                }
                audits.insert((*id, friend), audit);
            }
        }
    }
    let deck_input = DeckInput {
        env: *env,
        plan: &plan,
        ctx: &ctx,
        scenario_name: &scenario_name,
        scenario_cores: &scenario_cores,
        goal,
        target,
        weights: ctx.weights,
        gains: &gains,
        audits: &audits,
        course: course.as_ref(),
        scenario_weights,
        trainee: trainee_name.as_deref(),
    };
    let evaluation = evaluate_whole_deck(&deck_input, &deck, VERIFY_RUNS, VERIFY_SEED);
    let mut updated = set.clone();
    updated.cards = (0..5)
        .filter_map(|slot| {
            let id = deck[slot]?;
            let ov = resolved_overrides.get(&(slot, id)).copied();
            let card = slot_card(*env, &ctx, &audits, id, false, lb_opts, ov);
            Some(crate::agent::DeckSlotVisual::from(&card))
        })
        .collect();
    updated.friend = deck[5].map(|id| {
        let ov = resolved_overrides.get(&(5, id)).copied();
        let card = slot_card(*env, &ctx, &audits, id, true, lb_opts, ov);
        crate::agent::DeckSlotVisual::from(&card)
    });
    updated.expected_stats = evaluation.career.as_ref().map(|career| career.stats_mean);
    updated.expected_sp = evaluation.career.as_ref().map(|career| career.sp_mean);
    updated.deck_score = Some(evaluation.score as f32);
    updated.synergy_verdict = evaluation.verdict;
    updated.strengths = evaluation.strengths;
    updated.warnings = evaluation.warnings;
    updated.top_skills = evaluation
        .joint_skill_ids
        .iter()
        .take(6)
        .map(|id| kb.skill_name(*id))
        .collect();
    Some(updated)
}

/// Hybrid deep deck recommendation: runs the deterministic Stage 1 engine, then optionally
/// reviews and re-verifies the finalists with the configured AI model, falling back to the
/// equivalent deep local analysis with a localized notice on any failure.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn suggest_decks_hybrid(
    env: &RecommendEnv<'_>,
    uma_id: u32,
    style: Option<Style>,
    surface: Option<Surface>,
    distance: Option<Distance>,
    scenario: Option<&str>,
    count: usize,
    owned_only_slots: bool,
    depth: AnalysisDepth,
    ai: Option<&DeckAiOptions>,
    progress: Option<Arc<DeckAnalysisProgress>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<RecommendedDeckSet> {
    suggest_decks_hybrid_with_lb(
        env,
        uma_id,
        style,
        surface,
        distance,
        scenario,
        count,
        owned_only_slots,
        depth,
        recommend::DeckLbOptions::default(),
        ai,
        progress,
        cancel,
    )
}

/// Hybrid deep deck recommendation honoring custom Friend/Unowned LB levels.
#[allow(clippy::too_many_arguments)]
pub(crate) fn suggest_decks_hybrid_with_lb(
    env: &RecommendEnv<'_>,
    uma_id: u32,
    style: Option<Style>,
    surface: Option<Surface>,
    distance: Option<Distance>,
    scenario: Option<&str>,
    count: usize,
    owned_only_slots: bool,
    depth: AnalysisDepth,
    lb_opts: recommend::DeckLbOptions,
    ai: Option<&DeckAiOptions>,
    progress: Option<Arc<DeckAnalysisProgress>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<RecommendedDeckSet> {
    if is_cancelled(cancel.as_ref()) {
        return Vec::new();
    }
    let Some(stage) = run_stage_one(
        env,
        uma_id,
        style,
        surface,
        distance,
        scenario,
        count,
        owned_only_slots,
        depth,
        lb_opts,
        progress.as_ref(),
        cancel.as_ref(),
    ) else {
        return Vec::new();
    };
    let base_sets = build_stage_sets(env, &stage, uma_id);
    let Some(ai) = ai else {
        return base_sets;
    };
    if !ai.use_ai {
        return with_ai_notice(
            base_sets,
            t!("AI review is off; using the deep local analysis.").to_string(),
        );
    }
    let Some(provider) = ai.provider.as_ref() else {
        return with_ai_notice(
            base_sets,
            t!("No AI provider is configured; using the deep local analysis.").to_string(),
        );
    };
    if is_cancelled(cancel.as_ref()) {
        return base_sets;
    }
    if let Some(p) = &progress {
        p.set_stage(DeckAnalysisStage::AiReview);
        p.set_counts(0, 1);
    }
    let mut dossier = build_ai_dossier(env, &stage);
    let query = format!(
        "{} {} {} {} umamusume global support card deck meta",
        dossier["trainee"]["name"].as_str().unwrap_or_default(),
        dossier["goal"]["scenario"].as_str().unwrap_or_default(),
        dossier["goal"]["distance"].as_str().unwrap_or_default(),
        dossier["goal"]["style"].as_str().unwrap_or_default(),
    );
    let (use_native_search, online_ctx) = crate::inheritance::maybe_fetch_online_advisor_context(
        provider,
        ai.search,
        ai.serpapi_key.as_ref(),
        &query,
        crate::lang::current(),
        &ai.privacy,
    );
    if let Some(ctx_text) = online_ctx {
        dossier["online_meta_context"] = json!(ctx_text);
    }
    let (mut system, user) =
        build_ai_deck_prompt(&dossier, crate::lang::current(), Some(&ai.thinking));
    if use_native_search {
        system.push('\n');
        system.push_str(crate::ai_search::advisor_native_search_note());
    }
    let system = ai.privacy.apply(&system);
    let user = ai.privacy.apply(&user);
    let reply = crate::inheritance::ai_request_text_with_options(
        provider,
        &system,
        &user,
        AI_DECK_MAX_TOKENS,
        AI_DECK_TIMEOUT_SECS,
        Some(&ai.thinking),
        use_native_search,
        cancel.as_ref(),
    );
    if let Some(p) = &progress {
        p.set_counts(1, 1);
    }
    if is_cancelled(cancel.as_ref()) {
        return base_sets;
    }
    match reply {
        Ok(reply) => apply_ai_reply(env, &stage, base_sets, &reply, provider, owned_only_slots),
        Err(error) => {
            let error = crate::ai_security::redact_secrets(&error);
            with_ai_notice(base_sets, ai_fallback_notice(&error))
        }
    }
}

fn with_ai_notice(mut sets: Vec<RecommendedDeckSet>, notice: String) -> Vec<RecommendedDeckSet> {
    for set in &mut sets {
        set.engine = DeckAnalysisEngine::LocalDeep;
        set.ai_notice = Some(notice.clone());
    }
    sets
}

fn ai_fallback_notice(error: &str) -> String {
    tf!(
        "AI analysis unavailable; using the local deep analysis: {}",
        error
    )
}

fn round1(value: f64) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    (value * 10.0).round() / 10.0
}

fn skill_source_label(source: SkillSourceKind) -> &'static str {
    match source {
        SkillSourceKind::Hint => "Hint",
        SkillSourceKind::Event => "Event",
        SkillSourceKind::LinkGold => "LinkGold",
    }
}

fn push_nonzero_effect(map: &mut serde_json::Map<String, Value>, key: &str, value: f64) {
    if value.abs() >= 0.05 {
        map.insert(key.to_string(), json!(round1(value)));
    }
}

fn card_effects_dossier(stat: &CardStatAudit) -> Value {
    let mut effects = serde_json::Map::new();
    push_nonzero_effect(&mut effects, "friendship", stat.friendship);
    push_nonzero_effect(&mut effects, "training", stat.training);
    push_nonzero_effect(&mut effects, "mood", stat.mood);
    push_nonzero_effect(&mut effects, "specialty", stat.specialty);
    push_nonzero_effect(&mut effects, "race_bonus", stat.race_bonus);
    push_nonzero_effect(&mut effects, "init_bond", stat.init_bond);
    push_nonzero_effect(&mut effects, "sp_bonus", stat.sp_bonus);
    if stat.stat_bonus.iter().any(|value| value.abs() >= 0.05) {
        effects.insert("stat_bonus".to_string(), json!(stat.stat_bonus.map(round1)));
    }
    push_nonzero_effect(&mut effects, "hint_freq", stat.hint_freq);
    push_nonzero_effect(&mut effects, "hint_levels", stat.hint_levels);
    push_nonzero_effect(&mut effects, "energy_cut", stat.energy_cut);
    push_nonzero_effect(&mut effects, "wit_recovery", stat.wit_recovery);
    if stat.unique_active {
        effects.insert("unique_active".to_string(), json!(true));
    }
    if stat.scenario_linked {
        effects.insert("scenario_linked".to_string(), json!(true));
    }
    Value::Object(effects)
}

fn card_dossier_entry(kb: &Knowledge, ctx: &RankContext, audit: &CardAudit) -> Value {
    let info = kb.cards.get(&audit.card_id);
    let kind = ctx.kinds.get(&audit.card_id).cloned().unwrap_or_default();
    let skills: Vec<Value> = audit
        .skill
        .fitting
        .iter()
        .take(AI_DOSSIER_SKILLS_PER_CARD)
        .map(|skill| {
            let mut item = json!([
                skill.id,
                skill.name,
                skill.role.label(),
                skill_source_label(skill.source),
                round1(skill.gain),
                skill.cm_tier,
            ]);
            if skill.simulated {
                item.as_array_mut().expect("skill entry is an array").push(json!(true));
            }
            item
        })
        .collect();
    let mut entry = json!({
        "id": audit.card_id,
        "name": info.map(|item| item.title.clone()).unwrap_or_default(),
        "uma": info.map(|item| item.uma.clone()).unwrap_or_default(),
        "kind": kind,
        "rarity": info.map(|item| item.rarity.clone()).unwrap_or_default(),
        "lb": audit.stat.lb,
        "level": audit.stat.level,
        "effects": card_effects_dossier(&audit.stat),
        "score": round1(audit.individual_score),
        "skill_score": round1(audit.skill.skill_kit_score),
        "skills": skills,
    });
    if !audit.stat.owned {
        entry["owned"] = json!(false);
    }
    if audit.skill.off_fit_count > 0 {
        entry["off_fit"] = json!(audit.skill.off_fit_count);
    }
    let hint_efficiency = f64::from(audit.skill.hint_pool_efficiency);
    if hint_efficiency < 0.999 {
        entry["hint_efficiency"] = json!(round1(hint_efficiency));
    }
    if audit.meta_backing > 0.0 {
        entry["meta_backing"] = json!(round1(f64::from(audit.meta_backing)));
    }
    if !audit.meta_note.is_empty() {
        entry["meta_note"] = json!(audit.meta_note);
    }
    entry
}

/// Candidate cards exposed to the AI in the dossier for one slot kind: the verified finalist
/// deck cards first, then the deduplicated union of every finalist variant's shortlist ordered by
/// the engine's own ranking and capped like the dossier itself.
fn dossier_card_picks(stage: &StageOne, friend: bool, limit: usize) -> Vec<(usize, u32)> {
    let mut seen: HashSet<u32> = HashSet::new();
    let mut picks: Vec<(usize, u32)> = Vec::new();
    // Every card in the verified finalist decks comes first, so the AI can confirm or mix them.
    for finalist in &stage.finalists {
        let variant_index = finalist.variant_index;
        let vc = &stage.variants[variant_index].vc;
        let ids: Vec<u32> = if friend {
            finalist.deck[5].into_iter().collect()
        } else {
            finalist.deck.iter().take(5).flatten().copied().collect()
        };
        for id in ids {
            if seen.contains(&id) || !vc.audits.contains_key(&(id, friend)) {
                continue;
            }
            seen.insert(id);
            picks.push((variant_index, id));
        }
    }
    // Mandatory scenario core cards follow finalist cards so they are never truncated out of
    // the AI dossier or rejected by `validate_ai_card()`.
    for finalist in &stage.finalists {
        let variant_index = finalist.variant_index;
        let vc = &stage.variants[variant_index].vc;
        for id in required_core_card_ids(&vc.scenario_cores, friend) {
            if seen.contains(&id) || !vc.audits.contains_key(&(id, friend)) {
                continue;
            }
            seen.insert(id);
            picks.push((variant_index, id));
        }
    }
    // Then the remaining slots take the highest-ranked pool candidates across every variant.
    let mut items: Vec<((u8, f64, u32), usize, u32)> = Vec::new();
    for finalist in &stage.finalists {
        let variant_index = finalist.variant_index;
        let vc = &stage.variants[variant_index].vc;
        let ids = if friend { &vc.pool.friend } else { &vc.pool.own };
        for id in ids {
            if seen.contains(id) {
                continue;
            }
            if let Some(audit) = vc.audits.get(&(*id, friend)) {
                seen.insert(*id);
                items.push((
                    card_sort_key(&vc.ctx, Some(audit), *id, friend),
                    variant_index,
                    *id,
                ));
            }
        }
    }
    items.sort_by(|a, b| {
        b.0.0.cmp(&a.0.0)
            .then_with(|| b.0.1.total_cmp(&a.0.1))
            .then_with(|| a.0.2.cmp(&b.0.2))
            .then(a.1.cmp(&b.1))
            .then(a.2.cmp(&b.2))
    });
    let remaining = limit.saturating_sub(picks.len());
    picks.extend(
        items
            .into_iter()
            .take(remaining)
            .map(|(_, variant_index, id)| (variant_index, id)),
    );
    picks.truncate(limit);
    picks
}

fn dossier_exposed_sets(stage: &StageOne) -> (HashSet<u32>, HashSet<u32>) {
    let own = dossier_card_picks(stage, false, AI_DOSSIER_OWN_CARDS)
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    let friend = dossier_card_picks(stage, true, AI_DOSSIER_FRIEND_CARDS)
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    (own, friend)
}

fn build_ai_dossier(env: &RecommendEnv<'_>, stage: &StageOne) -> Value {
    let kb = env.kb;
    let primary_finalist = &stage.finalists[0];
    let primary = &stage.variants[primary_finalist.variant_index].vc;
    let trainee = primary.plan.trainee.and_then(|id| kb.umas.get(&id)).map(|uma| {
        let mut entry = json!({
            "id": uma.id,
            "name": uma.name,
            "outfit": uma.outfit,
            "base": uma.base,
            "growth": uma.growth,
            "aptitude": {
                "turf": uma.aptitude.turf,
                "dirt": uma.aptitude.dirt,
                "sprint": uma.aptitude.sprint,
                "mile": uma.aptitude.mile,
                "medium": uma.aptitude.medium,
                "long": uma.aptitude.long,
                "front": uma.aptitude.front,
                "pace": uma.aptitude.pace,
                "late": uma.aptitude.late,
                "end": uma.aptitude.end,
            },
            "innate_skills": uma
                .skills
                .iter()
                .map(|skill| {
                    let mut item = json!({"id": skill.id, "name": kb.skill_name(skill.id)});
                    if skill.potential > 0 {
                        item["potential"] = json!(skill.potential);
                    }
                    item
                })
                .collect::<Vec<_>>(),
        });
        if let Some(id) = uma.unique_skill {
            entry["unique_skill"] = json!({"id": id, "name": kb.skill_name(id)});
        }
        if !uma.evolved.is_empty() {
            entry["evolved_skills"] = json!(uma
                .evolved
                .iter()
                .map(|evolution| {
                    json!({
                        "base": evolution.base,
                        "evolved": evolution.evolved,
                        "name": kb.skill_name(evolution.evolved),
                    })
                })
                .collect::<Vec<_>>());
        }
        entry
    });
    let scenario = primary.ctx.scenario.as_ref().map(|scenario| {
        let mut entry = json!({
            "name": scenario.name,
            "stat_caps": scenario.stat_caps.map(round1),
        });
        if !scenario.card_note.is_empty() {
            entry["card_note"] = json!(scenario.card_note);
        }
        if !scenario.link.is_empty() {
            entry["link"] = json!(scenario.link);
        }
        if !scenario.link_golds.is_empty() {
            entry["link_golds"] = json!(scenario.link_golds);
        }
        if let Some(races) = scenario.optional_races {
            entry["optional_races"] = json!(races);
        }
        if !scenario.link_note.is_empty() {
            entry["link_note"] = json!(scenario.link_note);
        }
        entry
    });
    let target_stats: serde_json::Map<String, Value> = (0..5)
        .map(|i| (stat_name(i).to_string(), json!(round1(primary.target[i]))))
        .collect();
    let card_entries = |friend: bool, limit: usize| -> Vec<Value> {
        dossier_card_picks(stage, friend, limit)
            .into_iter()
            .filter_map(|(variant_index, id)| {
                let vc = &stage.variants[variant_index].vc;
                let audit = vc.audits.get(&(id, friend))?;
                Some(card_dossier_entry(kb, &vc.ctx, audit))
            })
            .collect()
    };
    let owned_cards = card_entries(false, AI_DOSSIER_OWN_CARDS);
    let friend_cards = card_entries(true, AI_DOSSIER_FRIEND_CARDS);
    let primary_target: Vec<f64> = (0..5).map(|i| round1(primary.target[i])).collect();
    let verified_decks = stage
        .finalists
        .iter()
        .take(AI_DOSSIER_DECKS)
        .map(|finalist| {
            let variant = &stage.variants[finalist.variant_index];
            let vc = &variant.vc;
            let evaluation = &finalist.evaluation;
            let cards: Vec<u32> = finalist
                .deck
                .iter()
                .take(5)
                .flatten()
                .copied()
                .collect();
            let mut deck = json!({
                "goal": {
                    "surface": vc.goal.surface.label(),
                    "distance": vc.goal.distance.label(),
                    "style": vc.goal.style.short(),
                },
                "cards": cards,
                "friend": finalist.deck[5],
                "expected_stats": evaluation
                    .career
                    .as_ref()
                    .map(|career| career.stats_mean.map(round1)),
                "expected_sp": evaluation
                    .career
                    .as_ref()
                    .map(|career| round1(career.sp_mean)),
                "score": round1(evaluation.score),
                "race_bonus": round1(evaluation.total_race_bonus),
                "joint_skill_lengths": round1(evaluation.joint_skill_lengths),
                "joint_skills": evaluation
                    .joint_skill_ids
                    .iter()
                    .map(|id| json!([id, kb.skill_name(*id)]))
                    .collect::<Vec<_>>(),
                "roles": {
                    "accel": evaluation.role_coverage[0],
                    "velocity": evaluation.role_coverage[1],
                    "recovery": evaluation.role_coverage[2],
                },
                "stamina_sufficient": evaluation.stamina_sufficient,
                "stamina_needed": evaluation.stamina_needed,
                "strengths": evaluation.strengths,
                "warnings": evaluation.warnings,
            });
            let target_check: Vec<f64> = (0..5).map(|i| round1(evaluation.target[i])).collect();
            if target_check != primary_target {
                deck["target_stats"] = json!(target_check);
            }
            deck
        })
        .collect::<Vec<_>>();
    let mandatory_scenario_cards: Vec<Value> = primary
        .scenario_cores
        .iter()
        .filter(|core| core.required && core.has_candidates())
        .map(|core| {
            json!({
                "characters": core.characters,
                "required": core.required,
                "note": core.note,
                "own_ids": core.own_candidates,
                "friend_ids": core.friend_candidates,
            })
        })
        .collect();
    json!({
        "trainee": trainee,
        "goal": {
            "surface": stage.primary.surface.label(),
            "distance": stage.primary.distance.label(),
            "style": stage.primary.style.short(),
            "scenario": primary.scenario_name,
        },
        "scenario": scenario,
        "mandatory_scenario_cards": mandatory_scenario_cards,
        "target_stats": target_stats,
        "requested_sets": stage.finalists.len(),
        "owned_cards": owned_cards,
        "friend_cards": friend_cards,
        "verified_decks": verified_decks,
    })
}

fn build_ai_deck_prompt(
    dossier: &Value,
    lang: Lang,
    thinking: Option<&crate::ai_thinking::ThinkingConfig>,
) -> (String, String) {
    let active_depth = thinking
        .filter(|cfg| cfg.advisor_active())
        .map(|cfg| cfg.depth);
    let schema = if active_depth.is_some() {
        r#"{"reasoning":{"goal_check":"...","card_tradeoffs":"...","stamina_synergy_check":"...","rule_check":"..."},"sets":[{"title":"short title","cards":[id1,id2,id3,id4,id5],"friend":friend_id,"slot_reasons":{"card_id":"short stat + skill reason"},"synergy_verdict":"whole-deck 6-card synergy analysis","strengths":["..."],"warnings":["..."]}]}"#
    } else {
        r#"{"sets":[{"title":"short title","cards":[id1,id2,id3,id4,id5],"friend":friend_id,"slot_reasons":{"card_id":"short stat + skill reason"},"synergy_verdict":"whole-deck 6-card synergy analysis","strengths":["..."],"warnings":["..."]}]}"#
    };
    let mut system = format!(
        "You are a senior Uma Musume: Pretty Derby (Global) training deck analyst. Critically compare the individually audited support cards and the verified 6-card decks in the dossier, then return ONLY a strict JSON object with this shape: {schema}. Each set must list exactly 5 distinct owned card ids in \"cards\" and 1 SSR Friend Borrow card id in \"friend\". Never pick the trainee's own character, never repeat a character across the six slots, and use only card ids that appear in owned_cards or friend_cards. If \"mandatory_scenario_cards\" is non-empty, every set MUST include at least one matching card for each required entry (in \"cards\" when owned, or in \"friend\" when unowned or stronger at MLB). Return at most the requested number of sets. Card entries show only non-zero effects at the owned LB/level; each card's \"skills\" entry is [id, name, role, source, gain, cm_tier] with a trailing true when the gain is simulated."
    );
    if let Some(depth) = active_depth {
        system.push(' ');
        system.push_str(&crate::ai_thinking::advisor_reasoning_directive(
            depth,
            r#"{"goal_check":"...","card_tradeoffs":"...","stamina_synergy_check":"...","rule_check":"..."}"#,
        ));
    }
    system.push(' ');
    system.push_str(match lang {
        Lang::Vi => "Write \"title\", every \"slot_reasons\" value, \"synergy_verdict\", \"strengths\" and \"warnings\" in natural Vietnamese, while keeping official Umamusume, outfit, support card, skill, race and scenario names along with community terms (Speed, Stamina, Power, Guts, Wit, Turf, Dirt, Front/Pace/Late/End, LB/MLB, SP, spark, meta) in English.",
        Lang::En => "Write \"title\", every \"slot_reasons\" value, \"synergy_verdict\", \"strengths\" and \"warnings\" in concise English.",
    });
    let user = format!(
        "Deck analysis dossier (grounded data and simulation):\n{}",
        serde_json::to_string(dossier).unwrap_or_else(|_| dossier.to_string())
    );
    (system, user)
}

struct VerifiedAiDeck {
    title: String,
    deck: [Option<u32>; 6],
    evaluation: WholeDeckEvaluation,
    slot_reasons: HashMap<u32, String>,
    synergy_verdict: String,
    strengths: Vec<String>,
    warnings: Vec<String>,
}

fn parse_card_id(value: Option<&Value>) -> Option<u32> {
    match value? {
        Value::Number(number) => number.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(text) => text.trim().parse::<u32>().ok(),
        Value::Object(map) => ["card_id", "id"].iter().find_map(|key| match map.get(*key)? {
            Value::Number(number) => number.as_u64().and_then(|n| u32::try_from(n).ok()),
            Value::String(text) => text.trim().parse::<u32>().ok(),
            _ => None,
        }),
        _ => None,
    }
}

fn require_owned_cards(
    env: &RecommendEnv<'_>,
    vc: &VariantContext,
    owned_only_slots: bool,
) -> bool {
    if owned_only_slots {
        return true;
    }
    let eligible: HashSet<&str> = env
        .roster
        .cards
        .iter()
        .filter_map(|card| env.kb.cards.get(&card.id))
        .filter(|info| vc.trainee_name.as_deref() != Some(info.uma.as_str()))
        .map(|info| info.uma.as_str())
        .collect();
    eligible.len() >= 5
}

#[allow(clippy::too_many_arguments)]
fn validate_ai_card(
    env: &RecommendEnv<'_>,
    vc: &VariantContext,
    exposed_own: &HashSet<u32>,
    exposed_friend: &HashSet<u32>,
    id: u32,
    friend: bool,
    require_owned: bool,
    seen_chars: &mut HashSet<String>,
    seen_ids: &mut HashSet<u32>,
) -> Result<(), String> {
    let kb = env.kb;
    let info = kb
        .cards
        .get(&id)
        .ok_or_else(|| tf!("The AI named unknown card id {}.", id))?;
    if vc
        .trainee_name
        .as_deref()
        .is_some_and(|name| name == info.uma)
    {
        return Err(t!("The AI picked the trainee's own character card.").to_string());
    }
    if !seen_ids.insert(id) {
        return Err(tf!("The AI repeated card id {}.", id));
    }
    if !seen_chars.insert(info.uma.clone()) {
        return Err(tf!(
            "The AI reused the character {} across deck slots.",
            info.uma
        ));
    }
    if friend {
        if info.rarity != "SSR" {
            return Err(tf!(
                "The AI picked a non-SSR Friend Borrow card ({}).",
                id
            ));
        }
        if !info.released(&crate::ui_util::today()) {
            return Err(tf!(
                "The AI picked an unreleased Friend Borrow card ({}).",
                id
            ));
        }
        if !exposed_friend.contains(&id) || !vc.ctx.friend.contains_key(&id) {
            return Err(tf!(
                "The AI picked Friend Borrow card {} outside the candidate pool.",
                id
            ));
        }
    } else {
        if require_owned
            && (recommend::owned_card_in(env.roster, id).is_none()
                || !vc.ctx.owned.contains_key(&id))
        {
            return Err(tf!("The AI picked unowned card id {}.", id));
        }
        if !exposed_own.contains(&id) || !vc.ctx.owned.contains_key(&id) {
            return Err(tf!(
                "The AI picked card id {} outside the candidate pool.",
                id
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn verify_ai_set(
    index: usize,
    raw: &Value,
    env: &RecommendEnv<'_>,
    stage: &StageOne,
    owned_only_slots: bool,
    exposed_own: &HashSet<u32>,
    exposed_friend: &HashSet<u32>,
) -> Result<VerifiedAiDeck, String> {
    let finalist = &stage.finalists[index];
    let variant = &stage.variants[finalist.variant_index];
    let vc = &variant.vc;
    let raw_cards = raw
        .get("cards")
        .and_then(Value::as_array)
        .ok_or_else(|| tf!("AI set {} is missing its cards list.", index + 1))?;
    if raw_cards.len() != 5 {
        return Err(tf!(
            "AI set {} must list exactly 5 own cards.",
            index + 1
        ));
    }
    let require_owned = require_owned_cards(env, vc, owned_only_slots);
    let mut deck: [Option<u32>; 6] = [None; 6];
    let mut seen_chars: HashSet<String> = HashSet::new();
    let mut seen_ids: HashSet<u32> = HashSet::new();
    for (slot, item) in raw_cards.iter().enumerate() {
        let id = parse_card_id(Some(item))
            .ok_or_else(|| tf!("AI set {} has a card without a valid id.", index + 1))?;
        validate_ai_card(
            env,
            vc,
            exposed_own,
            exposed_friend,
            id,
            false,
            require_owned,
            &mut seen_chars,
            &mut seen_ids,
        )?;
        deck[slot] = Some(id);
    }
    let friend_id = parse_card_id(raw.get("friend"))
        .ok_or_else(|| tf!("AI set {} is missing a valid Friend Borrow id.", index + 1))?;
    validate_ai_card(
        env,
        vc,
        exposed_own,
        exposed_friend,
        friend_id,
        true,
        require_owned,
        &mut seen_chars,
        &mut seen_ids,
    )?;
    deck[5] = Some(friend_id);
    if !deck_legal(&vc.ctx, vc.trainee_name.as_deref(), &deck) {
        return Err(tf!("AI set {} breaks the deck rules.", index + 1));
    }
    if !deck_satisfies_scenario_cores(&deck, &vc.scenario_cores) {
        return Err(tf!(
            "AI set {} is missing a mandatory {} core card.",
            index + 1,
            vc.scenario_name
        ));
    }
    let input = vc.deck_input(*env);
    let evaluation = evaluate_whole_deck(&input, &deck, VERIFY_RUNS, VERIFY_SEED);
    let floor = finalist.evaluation.score.max(0.0) * AI_SCORE_FLOOR;
    if evaluation.score + SCORE_EPS < floor {
        return Err(tf!(
            "AI set {} scored {}, below the verified baseline floor {}.",
            index + 1,
            fmt_num(evaluation.score),
            fmt_num(floor)
        ));
    }
    let title = raw
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_default();
    let synergy_verdict = raw
        .get("synergy_verdict")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_default();
    let string_list = |key: &str| -> Vec<String> {
        raw.get(key)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let strengths = string_list("strengths");
    let warnings = string_list("warnings");
    let mut slot_reasons = HashMap::new();
    if let Some(map) = raw.get("slot_reasons").and_then(Value::as_object) {
        let deck_names: Vec<(u32, String)> = deck
            .iter()
            .flatten()
            .filter_map(|id| {
                env.kb
                    .cards
                    .get(id)
                    .map(|info| (*id, info.title.clone()))
            })
            .collect();
        for (key, reason) in map {
            let Some(text) = reason
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let key = key.trim();
            let id = key.parse::<u32>().ok().or_else(|| {
                deck_names
                    .iter()
                    .find(|(_, title)| title.eq_ignore_ascii_case(key))
                    .map(|(id, _)| *id)
            });
            if let Some(id) = id {
                slot_reasons.insert(id, text.to_string());
            }
        }
    }
    Ok(VerifiedAiDeck {
        title,
        deck,
        evaluation,
        slot_reasons,
        synergy_verdict,
        strengths,
        warnings,
    })
}

fn parse_and_verify_ai_decks(
    text: &str,
    env: &RecommendEnv<'_>,
    stage: &StageOne,
    owned_only_slots: bool,
) -> Result<Vec<Option<VerifiedAiDeck>>, String> {
    let value = crate::inheritance::extract_json_object(text)?;
    let raw_sets = value
        .get("sets")
        .and_then(Value::as_array)
        .ok_or_else(|| t!("The AI reply is missing the sets list.").to_string())?;
    if raw_sets.is_empty() {
        return Err(t!("The AI reply listed no deck sets.").to_string());
    }
    let (exposed_own, exposed_friend) = dossier_exposed_sets(stage);
    let limit = raw_sets.len().min(stage.finalists.len());
    let mut verified: Vec<Option<VerifiedAiDeck>> = Vec::with_capacity(limit);
    for (index, raw) in raw_sets.iter().take(limit).enumerate() {
        match verify_ai_set(
            index,
            raw,
            env,
            stage,
            owned_only_slots,
            &exposed_own,
            &exposed_friend,
        ) {
            Ok(deck) => verified.push(Some(deck)),
            Err(error) if index == 0 => return Err(error),
            Err(_) => verified.push(None),
        }
    }
    if verified.first().and_then(Option::as_ref).is_none() {
        return Err(t!("The AI reply listed no usable deck sets.").to_string());
    }
    Ok(verified)
}

fn merge_ai_sets(
    env: &RecommendEnv<'_>,
    stage: &StageOne,
    base_sets: Vec<RecommendedDeckSet>,
    verified: Vec<Option<VerifiedAiDeck>>,
    provider: &AiProviderConfig,
) -> Vec<RecommendedDeckSet> {
    let (provider_name, model) = provider.label();
    let mut out = Vec::with_capacity(base_sets.len());
    for (index, base) in base_sets.into_iter().enumerate() {
        let Some(ai_deck) = verified.get(index).and_then(Option::as_ref) else {
            out.push(base);
            continue;
        };
        let finalist = &stage.finalists[index];
        let variant = &stage.variants[finalist.variant_index];
        let mut set = build_set(
            *env,
            &variant.vc,
            &ai_deck.deck,
            &ai_deck.evaluation,
            index,
            &stage.primary,
            variant.kind,
            stage.inferred_goal,
        );
        set.uma_id = base.uma_id;
        if !ai_deck.title.is_empty() {
            set.title = ai_deck.title.clone();
        }
        set.engine = DeckAnalysisEngine::AiDeep {
            provider: provider_name.clone(),
            model: model.clone(),
        };
        set.ai_notice = None;
        set.claim_basis = format!("{} + AI analysis", set.claim_basis);
        if !ai_deck.synergy_verdict.is_empty() {
            set.synergy_verdict = ai_deck.synergy_verdict.clone();
        }
        if !ai_deck.strengths.is_empty() {
            set.strengths = ai_deck.strengths.clone();
        }
        if !ai_deck.warnings.is_empty() {
            set.warnings = ai_deck.warnings.clone();
        }
        for slot in set.cards.iter_mut().chain(set.friend.iter_mut()) {
            if let Some(reason) = ai_deck.slot_reasons.get(&slot.id)
                && !reason.is_empty()
            {
                slot.role_reason = format!("{} · {}", slot.role_reason, tf!("AI: {}", reason));
            }
        }
        out.push(finalize_set(set));
    }
    out
}

fn apply_ai_reply(
    env: &RecommendEnv<'_>,
    stage: &StageOne,
    base_sets: Vec<RecommendedDeckSet>,
    reply: &str,
    provider: &AiProviderConfig,
    owned_only_slots: bool,
) -> Vec<RecommendedDeckSet> {
    match parse_and_verify_ai_decks(reply, env, stage, owned_only_slots) {
        Ok(verified) => merge_ai_sets(env, stage, base_sets, verified, provider),
        Err(error) => {
            let error = crate::ai_security::redact_secrets(&error);
            with_ai_notice(base_sets, ai_fallback_notice(&error))
        }
    }
}

const REFINE_DOSSIER_OWN_CAP: usize = 24;
const REFINE_DOSSIER_FRIEND_CAP: usize = 12;
const REFINE_HISTORY_CAP: usize = 6;
const REFINE_PROMPT_MATCH_CAP: usize = 10;

/// Speaker role for a temporary per-session deck refinement chat turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefineRole {
    User,
    Assistant,
}

/// One message in the inline AI deck refinement transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeckRefineMessage {
    pub role: RefineRole,
    pub text: String,
}

/// Request payload for conversational AI deck refinement in Encyclopedia → Umamusume.
pub(crate) struct DeckRefineRequest {
    pub uma_id: u32,
    pub style: Style,
    pub surface: Surface,
    pub distance: Distance,
    pub scenario: String,
    pub owned_only_slots: bool,
    pub friend_lb: u8,
    pub unowned_lb: u8,
    pub lb_overrides: HashMap<(usize, u32), u8>,
    pub current_sets: Vec<crate::agent::DeckSetVisual>,
    pub history: Vec<DeckRefineMessage>,
    pub user_prompt: String,
    pub ai: DeckAiOptions,
}

/// Result of a single refinement turn: explanation plus locally re-simulated deck sets.
pub(crate) struct DeckRefineOutcome {
    pub assistant_reply: String,
    pub sets: Vec<crate::agent::DeckSetVisual>,
    pub changed: bool,
    pub notice: Option<String>,
    pub engine_label: String,
}

fn match_cards_in_prompt(
    kb: &Knowledge,
    prompt: &str,
    exclude_uma: Option<&str>,
    limit: usize,
) -> Vec<u32> {
    if limit == 0 {
        return Vec::new();
    }
    let lowered = prompt.to_ascii_lowercase();
    // Collect explicit numeric card IDs (5+ digits) first.
    let mut id_hits: Vec<u32> = Vec::new();
    let mut token_start: Option<usize> = None;
    for (idx, ch) in prompt.char_indices().chain(std::iter::once((prompt.len(), ' '))) {
        if ch.is_ascii_digit() {
            token_start.get_or_insert(idx);
        } else if let Some(start) = token_start.take() {
            let digits = &prompt[start..idx];
            if digits.len() >= 5
                && let Ok(id) = digits.parse::<u32>()
                && kb.cards.get(&id).is_some_and(|ci| {
                    exclude_uma.is_none_or(|name| name != ci.uma)
                })
                && !id_hits.contains(&id)
            {
                id_hits.push(id);
            }
        }
    }

    // Score remaining cards by character/title substring matches and skill-name mentions.
    let words: Vec<&str> = lowered
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3)
        .collect();
    let mentioned_skills: HashSet<u32> = kb
        .skills
        .values()
        .filter(|skill| {
            let name = skill.name.to_ascii_lowercase();
            name.len() >= 5 && lowered.contains(&name)
        })
        .map(|skill| skill.id)
        .collect();
    let mut scored: Vec<(u32, u32)> = Vec::new();
    for (&id, info) in &kb.cards {
        if id_hits.contains(&id) {
            continue;
        }
        if exclude_uma.is_some_and(|name| name == info.uma) {
            continue;
        }
        let uma_lc = info.uma.to_ascii_lowercase();
        let title_lc = info.title.to_ascii_lowercase();
        let mut score = 0u32;
        if !title_lc.is_empty() && title_lc.len() >= 4 && lowered.contains(&title_lc) {
            score += 100;
        }
        if !uma_lc.is_empty() && uma_lc.len() >= 4 && lowered.contains(&uma_lc) {
            score += 60;
        } else if !uma_lc.is_empty() {
            let uma_parts: Vec<&str> = uma_lc
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() >= 4)
                .collect();
            let hit_parts = uma_parts
                .iter()
                .filter(|part| words.contains(part))
                .count() as u32;
            if hit_parts > 0 && (hit_parts == uma_parts.len() as u32 || hit_parts >= 2) {
                score += 25 * hit_parts;
            }
        }
        if !mentioned_skills.is_empty() {
            let skill_hits = info
                .hints
                .iter()
                .chain(info.event_skills.iter())
                .filter(|sid| mentioned_skills.contains(sid))
                .count() as u32;
            score += skill_hits * 20;
        }
        if score > 0 {
            let rarity_tie = match info.rarity.as_str() {
                "SSR" => 3,
                "SR" => 2,
                _ => 1,
            };
            scored.push((score * 10 + rarity_tie, id));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut out = id_hits;
    for (_, id) in scored {
        if out.len() >= limit {
            break;
        }
        out.push(id);
    }
    out.truncate(limit);
    out
}

fn ensure_card_in_context(
    kb: &Knowledge,
    ctx: &mut RankContext,
    names: &HashMap<String, u32>,
    id: u32,
    friend: bool,
    lb: u8,
) -> Option<u8> {
    let info = kb.cards.get(&id)?;
    let clamped_lb = lb.min(4);
    let level = Rarity::from_id(id).map_or(50, |r| r.max_level(clamped_lb));
    let stats = career::card_stats(info, u32::from(level), names, ctx.scenario.as_ref());
    if friend {
        ctx.friend.insert(id, stats);
    } else {
        ctx.owned.insert(id, stats);
    }
    ctx.kinds.entry(id).or_insert_with(|| info.kind.clone());
    ctx.card_skills
        .entry(id)
        .or_insert_with(|| (info.hints.clone(), info.event_skills.clone()));
    Some(level)
}

fn build_refine_dossier(
    env: &RecommendEnv<'_>,
    req: &DeckRefineRequest,
    ctx: &RankContext,
    scenario_name: &str,
    scenario_cores: &[ResolvedScenarioCore],
    target: [f64; 5],
    audits: &HashMap<(u32, bool), CardAudit>,
    own_ids: &[u32],
    friend_ids: &[u32],
    matched_ids: &[u32],
) -> Value {
    let kb = env.kb;
    let trainee = kb.umas.get(&req.uma_id).map(|uma| {
        let mut entry = json!({
            "id": uma.id,
            "name": uma.name,
            "outfit": uma.outfit,
            "base": uma.base,
            "growth": uma.growth,
            "aptitude": {
                "turf": uma.aptitude.turf,
                "dirt": uma.aptitude.dirt,
                "sprint": uma.aptitude.sprint,
                "mile": uma.aptitude.mile,
                "medium": uma.aptitude.medium,
                "long": uma.aptitude.long,
                "front": uma.aptitude.front,
                "pace": uma.aptitude.pace,
                "late": uma.aptitude.late,
                "end": uma.aptitude.end,
            },
        });
        if let Some(id) = uma.unique_skill {
            entry["unique_skill"] = json!({"id": id, "name": kb.skill_name(id)});
        }
        entry
    });
    let target_stats: serde_json::Map<String, Value> = (0..5)
        .map(|i| (stat_name(i).to_string(), json!(round1(target[i]))))
        .collect();
    let mandatory_scenario_cards: Vec<Value> = scenario_cores
        .iter()
        .filter(|core| core.required && core.has_candidates())
        .map(|core| {
            json!({
                "characters": core.characters,
                "note": core.note,
                "own_ids": core.own_candidates,
                "friend_ids": core.friend_candidates,
            })
        })
        .collect();
    let current_sets: Vec<Value> = req
        .current_sets
        .iter()
        .map(|set| {
            json!({
                "title": set.title,
                "cards": set.cards.iter().map(|c| {
                    let info = kb.cards.get(&c.id);
                    json!({
                        "id": c.id,
                        "name": info.map(|i| i.title.as_str()).unwrap_or(""),
                        "uma": info.map(|i| i.uma.as_str()).unwrap_or(""),
                        "kind": info.map(|i| i.kind.as_str()).unwrap_or(""),
                        "lb": c.lb,
                        "level": c.level,
                        "owned": c.owned,
                    })
                }).collect::<Vec<_>>(),
                "friend": set.friend.as_ref().map(|c| {
                    let info = kb.cards.get(&c.id);
                    json!({
                        "id": c.id,
                        "name": info.map(|i| i.title.as_str()).unwrap_or(""),
                        "uma": info.map(|i| i.uma.as_str()).unwrap_or(""),
                        "kind": info.map(|i| i.kind.as_str()).unwrap_or(""),
                        "lb": c.lb,
                        "level": c.level,
                    })
                }),
                "expected_stats": set.expected_stats.map(|s| s.map(round1)),
                "expected_sp": set.expected_sp.map(round1),
                "deck_score": set.deck_score.map(|v| round1(f64::from(v))),
                "warnings": set.warnings,
            })
        })
        .collect();
    let card_entries = |ids: &[u32], friend: bool| -> Vec<Value> {
        ids.iter()
            .filter_map(|id| {
                let audit = audits.get(&(*id, friend))?;
                Some(card_dossier_entry(kb, ctx, audit))
            })
            .collect()
    };
    let active_overrides: Vec<Value> = req
        .lb_overrides
        .iter()
        .map(|((slot, id), lb)| json!({"slot": slot, "card_id": id, "lb": lb}))
        .collect();
    let history_start = req.history.len().saturating_sub(REFINE_HISTORY_CAP);
    let history: Vec<Value> = req.history[history_start..]
        .iter()
        .map(|msg| {
            json!({
                "role": match msg.role {
                    RefineRole::User => "user",
                    RefineRole::Assistant => "assistant",
                },
                "text": msg.text,
            })
        })
        .collect();
    json!({
        "trainee": trainee,
        "goal": {
            "style": req.style.short(),
            "surface": req.surface.label(),
            "distance": req.distance.label(),
            "scenario": scenario_name,
            "owned_only_slots": req.owned_only_slots,
            "friend_lb": req.friend_lb.min(4),
            "unowned_lb": req.unowned_lb.min(4),
            "active_lb_overrides": active_overrides,
        },
        "target_stats": target_stats,
        "mandatory_scenario_cards": mandatory_scenario_cards,
        "current_sets": current_sets,
        "prompt_matched_card_ids": matched_ids,
        "candidate_own_cards": card_entries(own_ids, false),
        "candidate_friend_cards": card_entries(friend_ids, true),
        "history": history,
        "user_prompt": req.user_prompt,
    })
}

fn build_refine_prompt(
    dossier: &Value,
    lang: Lang,
    thinking: Option<&crate::ai_thinking::ThinkingConfig>,
) -> (String, String) {
    let active_depth = thinking
        .filter(|cfg| cfg.advisor_active())
        .map(|cfg| cfg.depth);
    let schema = if active_depth.is_some() {
        r#"{"reasoning":{"user_request":"...","card_changes":"...","rule_check":"..."},"assistant_reply":"concise reply explaining changes and trade-offs with claim labels","sets":[{"title":"short title","cards":[id1,id2,id3,id4,id5],"friend":friend_id,"slot_reasons":{"card_id":"short stat + skill reason"},"synergy_verdict":"whole-deck 6-card synergy analysis","strengths":["..."],"warnings":["..."]}]}"#
    } else {
        r#"{"assistant_reply":"concise reply explaining changes and trade-offs with claim labels","sets":[{"title":"short title","cards":[id1,id2,id3,id4,id5],"friend":friend_id,"slot_reasons":{"card_id":"short stat + skill reason"},"synergy_verdict":"whole-deck 6-card synergy analysis","strengths":["..."],"warnings":["..."]}]}"#
    };
    let mut system = format!(
        "You are a senior Uma Musume: Pretty Derby (Global) deck refinement assistant. The user already has recommended deck set(s) in current_sets and wants targeted adjustments described in user_prompt (plus history). Return ONLY a strict JSON object with shape: {schema}. Hard game rules you must NEVER break: each set must contain exactly 5 card ids in \"cards\" and 1 released SSR Friend Borrow id in \"friend\"; never pick the trainee's own character; never repeat a card id or character across the 6 slots. Prefer cards in candidate_own_cards / candidate_friend_cards (which already include cards matched from user_prompt). Honor explicit user overrides (e.g., swapping out a scenario core card or testing an unowned card) and mention the trade-off in \"assistant_reply\" and \"warnings\". If the user only asks a question without wanting deck changes, return \"sets\": [] and answer in \"assistant_reply\". Do not invent simulated stat numbers; UmaYu will re-simulate every returned set locally."
    );
    if let Some(depth) = active_depth {
        system.push(' ');
        system.push_str(&crate::ai_thinking::advisor_reasoning_directive(
            depth,
            r#"{"user_request":"...","card_changes":"...","rule_check":"..."}"#,
        ));
    }
    system.push(' ');
    system.push_str(match lang {
        Lang::Vi => "Write \"assistant_reply\", \"title\", every \"slot_reasons\" value, \"synergy_verdict\", \"strengths\" and \"warnings\" in natural Vietnamese, keeping official Umamusume, outfit, support card, skill, race and scenario names and community terms (Speed, Stamina, Power, Guts, Wit, Turf, Dirt, Front/Pace/Late/End, LB/MLB, SP, spark, meta) in English. Label claims (dữ liệu / mô phỏng / meta cộng đồng / nhận định).",
        Lang::En => "Write \"assistant_reply\", \"title\", every \"slot_reasons\" value, \"synergy_verdict\", \"strengths\" and \"warnings\" in concise English. Label claims (data / simulation / community meta / opinion).",
    });
    let user = format!(
        "Deck refinement dossier:\n{}",
        serde_json::to_string(dossier).unwrap_or_else(|_| dossier.to_string())
    );
    (system, user)
}

fn deck_signature(set: &crate::agent::DeckSetVisual) -> (Vec<u32>, Option<u32>) {
    let mut own: Vec<u32> = set.cards.iter().map(|c| c.id).collect();
    own.sort_unstable();
    (own, set.friend.as_ref().map(|f| f.id))
}

#[allow(clippy::too_many_arguments)]
fn parse_verify_resim_refined_sets(
    reply: &str,
    env: &RecommendEnv<'_>,
    req: &DeckRefineRequest,
    plan: &Plan,
    ctx: &mut RankContext,
    names: &HashMap<String, u32>,
    scenario_name: &str,
    scenario_cores: &[ResolvedScenarioCore],
    goal: DeckGoalInference,
    target: [f64; 5],
    gains: &HashMap<u32, SkillGain>,
    course: Option<&RepresentativeCourse>,
    scenario_weights: ScenarioWeights,
    trainee_name: Option<&str>,
    lb_opts: recommend::DeckLbOptions,
    provider_name: &str,
    model_name: &str,
) -> Result<(String, Vec<crate::agent::DeckSetVisual>, bool), String> {
    let value = crate::inheritance::extract_json_object(reply)?;
    let assistant_reply = value
        .get("assistant_reply")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| t!("Updated the recommended decks based on your request.").to_string());
    let Some(raw_sets) = value.get("sets").and_then(Value::as_array) else {
        return Ok((assistant_reply, req.current_sets.clone(), false));
    };
    if raw_sets.is_empty() {
        return Ok((assistant_reply, req.current_sets.clone(), false));
    }
    let today = crate::ui_util::today();
    let max_sets = req.current_sets.len().max(1);
    let mut out_sets: Vec<crate::agent::DeckSetVisual> = Vec::with_capacity(max_sets);
    for (index, raw) in raw_sets.iter().take(max_sets).enumerate() {
        let raw_cards = raw
            .get("cards")
            .and_then(Value::as_array)
            .ok_or_else(|| tf!("Refined set {} is missing its cards list.", index + 1))?;
        if raw_cards.len() != 5 {
            return Err(tf!(
                "Refined set {} must list exactly 5 own cards.",
                index + 1
            ));
        }
        let mut deck: [Option<u32>; 6] = [None; 6];
        let mut seen_chars: HashSet<String> = HashSet::new();
        let mut seen_ids: HashSet<u32> = HashSet::new();
        let mut unowned_titles: Vec<String> = Vec::new();
        let mut slot_override_lb: HashMap<(usize, u32), u8> = HashMap::new();
        for (slot, item) in raw_cards.iter().enumerate() {
            let id = parse_card_id(Some(item))
                .ok_or_else(|| tf!("Refined set {} has a card without a valid id.", index + 1))?;
            let info = env
                .kb
                .cards
                .get(&id)
                .ok_or_else(|| tf!("The AI named unknown card id {}.", id))?;
            if trainee_name.is_some_and(|name| name == info.uma) {
                return Err(t!("The AI picked the trainee's own character card.").to_string());
            }
            if !seen_ids.insert(id) {
                return Err(tf!("The AI repeated card id {}.", id));
            }
            if !seen_chars.insert(info.uma.clone()) {
                return Err(tf!(
                    "The AI reused the character {} across deck slots.",
                    info.uma
                ));
            }
            let owned_entry = recommend::owned_card_in(env.roster, id);
            if owned_entry.is_none() && req.owned_only_slots {
                unowned_titles.push(info.title.clone());
            }
            let ov = req.lb_overrides.get(&(slot, id)).copied();
            let lb = ov.unwrap_or_else(|| {
                owned_entry.map_or(lb_opts.unowned_lb, |c| c.lb).min(4)
            });
            if let Some(ov_lb) = ov {
                slot_override_lb.insert((slot, id), ov_lb);
            }
            ensure_card_in_context(env.kb, ctx, names, id, false, lb);
            deck[slot] = Some(id);
        }
        let friend_id = parse_card_id(raw.get("friend"))
            .ok_or_else(|| tf!("Refined set {} is missing a valid Friend Borrow id.", index + 1))?;
        let friend_info = env
            .kb
            .cards
            .get(&friend_id)
            .ok_or_else(|| tf!("The AI named unknown card id {}.", friend_id))?;
        if trainee_name.is_some_and(|name| name == friend_info.uma) {
            return Err(t!("The AI picked the trainee's own character card.").to_string());
        }
        if !seen_ids.insert(friend_id) {
            return Err(tf!("The AI repeated card id {}.", friend_id));
        }
        if !seen_chars.insert(friend_info.uma.clone()) {
            return Err(tf!(
                "The AI reused the character {} across deck slots.",
                friend_info.uma
            ));
        }
        if friend_info.rarity != "SSR" {
            return Err(tf!(
                "The AI picked a non-SSR Friend Borrow card ({}).",
                friend_id
            ));
        }
        if !friend_info.released(&today) {
            return Err(tf!(
                "The AI picked an unreleased Friend Borrow card ({}).",
                friend_id
            ));
        }
        let friend_ov = req.lb_overrides.get(&(5, friend_id)).copied();
        let friend_lb = friend_ov.unwrap_or(lb_opts.friend_lb).min(4);
        if let Some(ov_lb) = friend_ov {
            slot_override_lb.insert((5, friend_id), ov_lb);
        }
        ensure_card_in_context(env.kb, ctx, names, friend_id, true, friend_lb);
        deck[5] = Some(friend_id);
        if !deck_legal(ctx, trainee_name, &deck) {
            return Err(tf!("Refined set {} breaks the deck rules.", index + 1));
        }
        let audit_input = AuditInput {
            env: *env,
            roster: env.roster,
            plan,
            ctx,
            goal,
            weights: ctx.weights,
            scenario: ctx.scenario.as_ref(),
            scenario_weights,
            gains,
            lb_opts,
        };
        let mut audits = HashMap::new();
        for (slot, id_opt) in deck.iter().enumerate() {
            if let Some(id) = id_opt {
                let friend = slot == 5;
                if let Some(mut audit) = audit_card(&audit_input, *id, friend) {
                    if let Some(&ov_lb) = slot_override_lb.get(&(slot, *id)) {
                        let level = Rarity::from_id(*id).map_or(50, |r| r.max_level(ov_lb));
                        audit.stat.lb = ov_lb;
                        audit.stat.level = level;
                        audit.stat.unique_active = env
                            .kb
                            .cards
                            .get(id)
                            .and_then(|ci| ci.unique.as_ref())
                            .is_some_and(|u| u32::from(level) >= u.level);
                    }
                    audits.insert((*id, friend), audit);
                }
            }
        }
        let deck_input = DeckInput {
            env: *env,
            plan,
            ctx,
            scenario_name,
            scenario_cores,
            goal,
            target,
            weights: ctx.weights,
            gains,
            audits: &audits,
            course,
            scenario_weights,
            trainee: trainee_name,
        };
        let evaluation = evaluate_whole_deck(&deck_input, &deck, VERIFY_RUNS, VERIFY_SEED);
        let mut override_warnings: Vec<String> = Vec::new();
        if !deck_satisfies_scenario_cores(&deck, scenario_cores) {
            override_warnings.push(tf!(
                "⚠ Missing mandatory {} core card (kept per your request).",
                scenario_name
            ));
        }
        if !unowned_titles.is_empty() {
            override_warnings.push(tf!(
                "⚠ Uses unowned card(s) despite Owned-only filter: {} (kept per your request).",
                unowned_titles.join(", ")
            ));
        }
        let mut slot_reasons = HashMap::new();
        if let Some(map) = raw.get("slot_reasons").and_then(Value::as_object) {
            let deck_names: Vec<(u32, String)> = deck
                .iter()
                .flatten()
                .filter_map(|id| env.kb.cards.get(id).map(|info| (*id, info.title.clone())))
                .collect();
            for (key, reason) in map {
                let Some(text) = reason.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                let key = key.trim();
                let id = key.parse::<u32>().ok().or_else(|| {
                    deck_names
                        .iter()
                        .find(|(_, title)| title.eq_ignore_ascii_case(key))
                        .map(|(id, _)| *id)
                });
                if let Some(id) = id {
                    slot_reasons.insert(id, text.to_string());
                }
            }
        }
        let string_list = |key: &str| -> Vec<String> {
            raw.get(key)
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default()
        };
        let base_visual = req.current_sets.get(index);
        let title = raw
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| base_visual.map(|b| b.title.clone()))
            .unwrap_or_else(|| tf!("Refined Set {}", index + 1));
        let mut cards = Vec::with_capacity(5);
        for slot in 0..5 {
            if let Some(id) = deck[slot] {
                let ov = slot_override_lb.get(&(slot, id)).copied();
                let mut card = slot_card(*env, ctx, &audits, id, false, lb_opts, ov);
                if let Some(reason) = slot_reasons.get(&id) {
                    card.role_reason = format!("{} · {}", card.role_reason, tf!("AI: {}", reason));
                }
                cards.push(card);
            }
        }
        let friend = deck[5].map(|id| {
            let ov = slot_override_lb.get(&(5, id)).copied();
            let mut card = slot_card(*env, ctx, &audits, id, true, lb_opts, ov);
            if let Some(reason) = slot_reasons.get(&id) {
                card.role_reason = format!("{} · {}", card.role_reason, tf!("AI: {}", reason));
            }
            card
        });
        let synergy_verdict = raw
            .get("synergy_verdict")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| evaluation.verdict.clone());
        let mut strengths = string_list("strengths");
        if strengths.is_empty() {
            strengths = evaluation.strengths.clone();
        }
        let mut warnings = override_warnings;
        let ai_warnings = string_list("warnings");
        if ai_warnings.is_empty() {
            warnings.extend(evaluation.warnings.iter().cloned());
        } else {
            warnings.extend(ai_warnings);
        }
        let top_skills = evaluation
            .joint_skill_ids
            .iter()
            .take(6)
            .map(|id| env.kb.skill_name(*id))
            .collect();
        let engine = DeckAnalysisEngine::AiDeep {
            provider: provider_name.to_string(),
            model: model_name.to_string(),
        };
        let visual = crate::agent::DeckSetVisual {
            title,
            uma_id: req.uma_id,
            style: req.style,
            surface: req.surface,
            distance: req.distance,
            scenario: scenario_name.to_string(),
            inferred_goal: base_visual.is_some_and(|b| b.inferred_goal),
            cards: cards.iter().map(crate::agent::DeckSlotVisual::from).collect(),
            friend: friend.as_ref().map(crate::agent::DeckSlotVisual::from),
            expected_stats: evaluation.career.as_ref().map(|c| c.stats_mean),
            expected_sp: evaluation.career.as_ref().map(|c| c.sp_mean),
            claim_basis: base_visual
                .map(|b| {
                    if b.claim_basis.contains("AI refinement") {
                        b.claim_basis.clone()
                    } else {
                        format!("{} + AI refinement", b.claim_basis)
                    }
                })
                .unwrap_or_else(|| "simulation + AI refinement".to_string()),
            engine_label: engine.label(),
            is_ai: true,
            ai_notice: None,
            synergy_verdict,
            strengths,
            warnings,
            top_skills,
            deck_score: Some(evaluation.score as f32),
        };
        out_sets.push(visual);
    }
    let changed = out_sets.len() != req.current_sets.len()
        || out_sets
            .iter()
            .zip(req.current_sets.iter())
            .any(|(a, b)| deck_signature(a) != deck_signature(b));
    Ok((assistant_reply, out_sets, changed))
}

/// Conversational AI refinement for already-recommended deck sets. Honors explicit user
/// overrides with explicit `⚠` warnings while strictly enforcing hard in-game legality, then
/// re-simulates every returned set locally with `evaluate_whole_deck()`.
pub(crate) fn refine_decks_with_ai(
    env: &RecommendEnv<'_>,
    req: &DeckRefineRequest,
    progress: Option<Arc<DeckAnalysisProgress>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<DeckRefineOutcome, String> {
    if req.user_prompt.trim().is_empty() {
        return Err(t!("Enter a refinement request before sending.").to_string());
    }
    if is_cancelled(cancel.as_ref()) {
        return Err(t!("Refinement cancelled.").to_string());
    }
    if !req.ai.use_ai {
        return Err(t!("Enable '🤖 Use AI' to refine recommended decks with AI.").to_string());
    }
    let provider = req
        .ai
        .provider
        .as_ref()
        .ok_or_else(|| t!("No AI provider is configured in Settings → AI assistant.").to_string())?;
    let kb = env.kb;
    let lb_opts = recommend::DeckLbOptions {
        friend_lb: req.friend_lb.min(4),
        unowned_lb: req.unowned_lb.min(4),
    };
    let goal = DeckGoalInference {
        surface: req.surface,
        distance: req.distance,
        style: req.style,
    };
    let mut plan = Plan::default();
    plan.trainee = (req.uma_id != 0).then_some(req.uma_id);
    plan.style = req.style;
    plan.surface = req.surface;
    plan.distance = req.distance;
    plan.friend_lb = lb_opts.friend_lb;
    plan.scenario = req.scenario.clone();
    let scenario_name = plan_scenario_name_for_kb(kb, &plan);
    let scenario_spec = kb.resolve_scenario_spec(&scenario_name).map(|(spec, _)| spec);
    let target = derive_target_curve(
        kb,
        plan.target,
        &scenario_name,
        scenario_spec.as_ref(),
        goal,
        env.sim_data,
    );
    plan.target = target.map(|value| value.max(0.0).round() as u32);
    let mut ctx = recommend::rank_context_in_with_lb(env, &plan, true, None, lb_opts.unowned_lb);
    ctx.target = target;
    ctx.weights = recommend::weights_for(&plan);
    let scenario_weights = scenario_weights(&ctx, ctx.scenario.as_ref());
    let trainee_name = ctx.trainee.clone();
    let scenario_cores = resolve_scenario_core_slots(
        kb,
        &ctx,
        env.roster,
        ctx.scenario.as_ref(),
        trainee_name.as_deref(),
        lb_opts,
    );
    let names = career::effect_names(kb);
    let matched_ids = match_cards_in_prompt(
        kb,
        &req.user_prompt,
        trainee_name.as_deref(),
        REFINE_PROMPT_MATCH_CAP,
    );
    // Build prioritized candidate lists: current sets -> mandatory cores -> prompt matches -> ranked pool.
    let mut own_ids: Vec<u32> = Vec::new();
    let mut friend_ids: Vec<u32> = Vec::new();
    let push_unique = |list: &mut Vec<u32>, id: u32, cap: usize| {
        if list.len() < cap && !list.contains(&id) {
            list.push(id);
        }
    };
    for set in &req.current_sets {
        for (slot, card) in set.cards.iter().take(5).enumerate() {
            let ov = req.lb_overrides.get(&(slot, card.id)).copied();
            let lb = ov.unwrap_or(card.lb).min(4);
            ensure_card_in_context(kb, &mut ctx, &names, card.id, false, lb);
            push_unique(&mut own_ids, card.id, REFINE_DOSSIER_OWN_CAP);
        }
        if let Some(friend) = &set.friend {
            let ov = req.lb_overrides.get(&(5, friend.id)).copied();
            let lb = ov.unwrap_or(friend.lb).min(4);
            ensure_card_in_context(kb, &mut ctx, &names, friend.id, true, lb);
            push_unique(&mut friend_ids, friend.id, REFINE_DOSSIER_FRIEND_CAP);
        }
    }
    for id in required_core_card_ids(&scenario_cores, false) {
        push_unique(&mut own_ids, id, REFINE_DOSSIER_OWN_CAP);
    }
    for id in required_core_card_ids(&scenario_cores, true) {
        push_unique(&mut friend_ids, id, REFINE_DOSSIER_FRIEND_CAP);
    }
    let today = crate::ui_util::today();
    for &id in &matched_ids {
        let owned = recommend::owned_card_in(env.roster, id);
        let own_lb = owned.map_or(lb_opts.unowned_lb, |c| c.lb).min(4);
        ensure_card_in_context(kb, &mut ctx, &names, id, false, own_lb);
        push_unique(&mut own_ids, id, REFINE_DOSSIER_OWN_CAP);
        if let Some(ci) = kb.cards.get(&id)
            && ci.rarity == "SSR"
            && ci.released(&today)
        {
            ensure_card_in_context(kb, &mut ctx, &names, id, true, lb_opts.friend_lb);
            push_unique(&mut friend_ids, id, REFINE_DOSSIER_FRIEND_CAP);
        }
    }
    let gains: HashMap<u32, SkillGain> = ctx
        .skill_lengths
        .iter()
        .map(|(id, value)| {
            (
                *id,
                SkillGain {
                    value: value.max(0.0),
                    simulated: false,
                },
            )
        })
        .collect();
    let base_audit_input = AuditInput {
        env: *env,
        roster: env.roster,
        plan: &plan,
        ctx: &ctx,
        goal,
        weights: ctx.weights,
        scenario: ctx.scenario.as_ref(),
        scenario_weights,
        gains: &gains,
        lb_opts,
    };
    let mut owned_pool: Vec<u32> = ctx
        .owned
        .keys()
        .copied()
        .filter(|id| {
            kb.cards.get(id).is_some_and(|ci| {
                trainee_name.as_deref() != Some(ci.uma.as_str())
                    && (!req.owned_only_slots || recommend::owned_card_in(env.roster, *id).is_some())
            })
        })
        .collect();
    owned_pool.sort_by(|a, b| {
        let key = |id: u32| {
            let rar = kb
                .cards
                .get(&id)
                .map_or(0u8, |ci| rarity_rank(&ci.rarity));
            let lb = recommend::owned_card_in(env.roster, id).map_or(0u8, |c| c.lb);
            (rar, lb, std::cmp::Reverse(id))
        };
        key(*b).cmp(&key(*a))
    });
    let mut friend_pool: Vec<u32> = ctx
        .friend
        .keys()
        .copied()
        .filter(|id| {
            kb.cards.get(id).is_some_and(|ci| {
                trainee_name.as_deref() != Some(ci.uma.as_str())
                    && ci.rarity == "SSR"
                    && ci.released(&today)
            })
        })
        .collect();
    friend_pool.sort_by(|a, b| {
        let meta = |id: u32| {
            let kind = ctx.kinds.get(&id).map(String::as_str).unwrap_or("");
            ctx.meta.of(id, true, kind).0
        };
        meta(*b)
            .total_cmp(&meta(*a))
            .then_with(|| a.cmp(b))
    });
    let mut audits = HashMap::new();
    for id in own_ids.iter().chain(owned_pool.iter().take(64)) {
        if let Some(audit) = audit_card(&base_audit_input, *id, false) {
            audits.insert((*id, false), audit);
        }
    }
    for id in friend_ids.iter().chain(friend_pool.iter().take(32)) {
        if let Some(audit) = audit_card(&base_audit_input, *id, true) {
            audits.insert((*id, true), audit);
        }
    }
    let mut extra_own: Vec<(f64, u32)> = owned_pool
        .into_iter()
        .filter_map(|id| {
            audits
                .get(&(id, false))
                .map(|a| (a.individual_score, id))
        })
        .collect();
    extra_own.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, id) in extra_own {
        push_unique(&mut own_ids, id, REFINE_DOSSIER_OWN_CAP);
    }
    let mut extra_friend: Vec<(f64, u32)> = friend_pool
        .into_iter()
        .filter_map(|id| {
            audits
                .get(&(id, true))
                .map(|a| (a.individual_score, id))
        })
        .collect();
    extra_friend.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    for (_, id) in extra_friend {
        push_unique(&mut friend_ids, id, REFINE_DOSSIER_FRIEND_CAP);
    }
    if let Some(p) = &progress {
        p.set_stage(DeckAnalysisStage::AiReview);
        p.set_counts(0, 1);
    }
    let mut dossier = build_refine_dossier(
        env,
        req,
        &ctx,
        &scenario_name,
        &scenario_cores,
        target,
        &audits,
        &own_ids,
        &friend_ids,
        &matched_ids,
    );
    let query = format!(
        "{} {} {} {} {} umamusume global support card deck",
        dossier["trainee"]["name"].as_str().unwrap_or_default(),
        scenario_name,
        req.distance.label(),
        req.style.short(),
        req.user_prompt.chars().take(60).collect::<String>(),
    );
    let (use_native_search, online_ctx) = crate::inheritance::maybe_fetch_online_advisor_context(
        provider,
        req.ai.search,
        req.ai.serpapi_key.as_ref(),
        &query,
        crate::lang::current(),
        &req.ai.privacy,
    );
    if let Some(ctx_text) = online_ctx {
        dossier["online_meta_context"] = json!(ctx_text);
    }
    let (mut system, user) =
        build_refine_prompt(&dossier, crate::lang::current(), Some(&req.ai.thinking));
    if use_native_search {
        system.push('\n');
        system.push_str(crate::ai_search::advisor_native_search_note());
    }
    let system = req.ai.privacy.apply(&system);
    let user = req.ai.privacy.apply(&user);
    if is_cancelled(cancel.as_ref()) {
        return Err(t!("Refinement cancelled.").to_string());
    }
    let reply = crate::inheritance::ai_request_text_with_options(
        provider,
        &system,
        &user,
        AI_DECK_MAX_TOKENS,
        AI_DECK_TIMEOUT_SECS,
        Some(&req.ai.thinking),
        use_native_search,
        cancel.as_ref(),
    )
    .map_err(|err| crate::ai_security::redact_secrets(&err))?;
    if is_cancelled(cancel.as_ref()) {
        return Err(t!("Refinement cancelled.").to_string());
    }
    let (provider_name, model_name) = provider.label();
    let course = env
        .sim_data
        .and_then(|data| representative_course(kb, data, goal.surface, goal.distance));
    let (assistant_reply, sets, changed) = parse_verify_resim_refined_sets(
        &reply,
        env,
        req,
        &plan,
        &mut ctx,
        &names,
        &scenario_name,
        &scenario_cores,
        goal,
        target,
        &gains,
        course.as_ref(),
        scenario_weights,
        trainee_name.as_deref(),
        lb_opts,
        &provider_name,
        &model_name,
    )
    .map_err(|err| crate::ai_security::redact_secrets(&err))?;
    if let Some(p) = &progress {
        p.set_counts(1, 1);
    }
    let notice = if changed {
        let has_override_warn = sets
            .iter()
            .any(|s| s.warnings.iter().any(|w| w.starts_with('⚠')));
        has_override_warn.then(|| {
            t!("Kept your requested card override(s) — check the ⚠ warning(s) below.").to_string()
        })
    } else {
        None
    };
    Ok(DeckRefineOutcome {
        assistant_reply,
        sets,
        changed,
        notice,
        engine_label: format!("{provider_name} · {model_name}"),
    })
}

/// Deterministic deep deck recommendation (no AI, no progress handle).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn recommend_decks_deterministic(
    env: &RecommendEnv<'_>,
    uma_id: u32,
    style: Option<Style>,
    surface: Option<Surface>,
    distance: Option<Distance>,
    scenario: Option<&str>,
    count: usize,
    owned_only_slots: bool,
) -> Vec<RecommendedDeckSet> {
    suggest_decks_deep(
        env,
        uma_id,
        style,
        surface,
        distance,
        scenario,
        count,
        owned_only_slots,
        AnalysisDepth::Deep,
        None,
        None,
    )
}

/// Fast synchronous fill + 1-opt whole-deck refinement for the Planner's working deck and
/// `Kind::Draft` tool. Slots marked `locked` stay untouched.
pub(crate) fn fill_and_refine_fast(
    env: &RecommendEnv<'_>,
    plan: &Plan,
    mut deck: [Option<u32>; 6],
    locked: [bool; 6],
) -> ([Option<u32>; 6], [Option<CardPick>; 6]) {
    let kb = env.kb;
    let mut plan_eff = plan.clone();
    let scenario_name = plan_scenario_name_for_kb(kb, &plan_eff);
    let scenario_spec = kb.resolve_scenario_spec(&scenario_name).map(|(spec, _)| spec);
    let goal = DeckGoalInference {
        surface: plan_eff.surface,
        distance: plan_eff.distance,
        style: plan_eff.style,
    };
    if !plan_eff.target.iter().any(|value| *value > 0) {
        let target = derive_target_curve(
            kb,
            plan_eff.target,
            &scenario_name,
            scenario_spec.as_ref(),
            goal,
            env.sim_data,
        );
        plan_eff.target = target.map(|value| value.max(0.0).round() as u32);
    }
    let mut ctx = recommend::rank_context_in(env, &plan_eff, false, None);
    ctx.target = plan_eff.target.map(f64::from);
    ctx.weights = recommend::weights_for(&plan_eff);
    let target = ctx.target;
    let scenario_weights = scenario_weights(&ctx, ctx.scenario.as_ref());
    let trainee_name = ctx.trainee.clone();
    let scenario_cores = resolve_scenario_core_slots(
        kb,
        &ctx,
        env.roster,
        ctx.scenario.as_ref(),
        trainee_name.as_deref(),
        recommend::DeckLbOptions {
            friend_lb: plan_eff.friend_lb.min(4),
            unowned_lb: 4,
        },
    );
    let course = env
        .sim_data
        .and_then(|data| representative_course(kb, data, goal.surface, goal.distance));
    let gains: HashMap<u32, SkillGain> = ctx
        .skill_lengths
        .iter()
        .map(|(id, value)| {
            (
                *id,
                SkillGain {
                    value: value.max(0.0),
                    simulated: false,
                },
            )
        })
        .collect();
    let mut picks_by_slot: [Option<CardPick>; 6] = [None, None, None, None, None, None];
    // Place mandatory scenario core cards before general slot filling when unlocked space exists.
    for core in scenario_cores.iter().filter(|c| c.required) {
        if core.matched_card(&deck).is_some() {
            continue;
        }
        let mut placed = false;
        if let Some(&own_id) = core.own_candidates.first()
            && let Some(slot) = (0..5).find(|&s| {
                !locked[s]
                    && deck[s].is_none()
                    && candidate_legal(&ctx, trainee_name.as_deref(), &deck, s, own_id)
            })
        {
            deck[slot] = Some(own_id);
            placed = true;
        }
        if !placed
            && !locked[5]
            && deck[5].is_none()
            && let Some(&friend_id) = core.friend_candidates.first()
            && candidate_legal(&ctx, trainee_name.as_deref(), &deck, 5, friend_id)
        {
            deck[5] = Some(friend_id);
        }
    }
    for slot in 0..6 {
        if locked[slot] || deck[slot].is_some() {
            continue;
        }
        let ranked = recommend::rank_slot(&ctx, &deck, slot);
        if let Some(pick) = ranked.first() {
            deck[slot] = Some(pick.id);
            picks_by_slot[slot] = Some(pick.clone());
        }
    }
    let own_ids = owned_candidate_ids(kb, &ctx, trainee_name.as_deref());
    let friend_ids = friend_candidate_ids(kb, &ctx, trainee_name.as_deref());
    let audit_input = AuditInput {
        env: *env,
        roster: env.roster,
        plan: &plan_eff,
        ctx: &ctx,
        goal,
        weights: ctx.weights,
        scenario: ctx.scenario.as_ref(),
        scenario_weights,
        gains: &gains,
        lb_opts: recommend::DeckLbOptions {
            friend_lb: plan_eff.friend_lb.min(4),
            unowned_lb: 4,
        },
    };
    let mut all_audits: HashMap<(u32, bool), CardAudit> = HashMap::new();
    for (id, friend) in own_ids
        .iter()
        .map(|id| (*id, false))
        .chain(friend_ids.iter().map(|id| (*id, true)))
    {
        if let Some(audit) = audit_card(&audit_input, id, friend) {
            all_audits.insert((id, friend), audit);
        }
    }
    let mut pool = CandidatePool {
        own: shortlist_candidates(
            kb,
            &ctx,
            &all_audits,
            own_ids,
            false,
            FAST_SHORTLIST_OWN,
            MAX_OWN_COVERAGE,
        ),
        friend: shortlist_candidates(
            kb,
            &ctx,
            &all_audits,
            friend_ids,
            true,
            FAST_SHORTLIST_FRIEND,
            MAX_FRIEND_COVERAGE,
        ),
    };
    ensure_core_candidates(&mut pool, &scenario_cores);
    let mut audits: HashMap<(u32, bool), CardAudit> = HashMap::new();
    for (id, friend) in pool
        .own
        .iter()
        .map(|id| (*id, false))
        .chain(pool.friend.iter().map(|id| (*id, true)))
    {
        if let Some(audit) = all_audits.get(&(id, friend)) {
            audits.insert((id, friend), audit.clone());
        }
    }
    for (slot, id) in deck.iter().enumerate() {
        if let Some(id) = id {
            let key = (*id, slot == 5);
            if !audits.contains_key(&key)
                && let Some(audit) = audit_card(&audit_input, key.0, key.1)
            {
                audits.insert(key, audit);
            }
        }
    }
    let own_order = ranked_candidates(&ctx, &audits, &pool.own, false);
    let friend_order = ranked_candidates(&ctx, &audits, &pool.friend, true);
    let input = DeckInput {
        env: *env,
        plan: &plan_eff,
        ctx: &ctx,
        scenario_name: &scenario_name,
        scenario_cores: &scenario_cores,
        goal,
        target,
        weights: ctx.weights,
        gains: &gains,
        audits: &audits,
        course: course.as_ref(),
        scenario_weights,
        trainee: trainee_name.as_deref(),
    };
    let refined = refine_deck(
        &input,
        &own_order,
        &friend_order,
        deck,
        locked,
        AnalysisDepth::Fast,
        None,
    );
    let final_deck = refined.deck;
    let mut picks: [Option<CardPick>; 6] = [None, None, None, None, None, None];
    for slot in 0..6 {
        let Some(id) = final_deck[slot] else {
            continue;
        };
        if let Some(previous) = picks_by_slot[slot].as_ref()
            && previous.id == id
        {
            picks[slot] = Some(previous.clone());
        } else {
            picks[slot] = Some(card_pick_from_audit(&ctx, &audits, id, slot == 5));
        }
    }
    (final_deck, picks)
}

/// Deep 6-card analysis for the Planner's working plan. Cards in `locked` slots stay where they
/// are; every other slot is filled, refined and verified around the plan's trainee, goal,
/// scenario and target stats. With `ai`, the configured model may review and re-verify the deck,
/// falling back to the local deep analysis with a notice. Collects `progress` and honours `cancel`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn recommend_plan_deep(
    env: &RecommendEnv<'_>,
    plan: &Plan,
    locked: [bool; 6],
    depth: AnalysisDepth,
    ai: Option<&DeckAiOptions>,
    progress: Option<Arc<DeckAnalysisProgress>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Option<RecommendedDeckSet> {
    if is_cancelled(cancel.as_ref())
        || plan
            .trainee
            .and_then(|id| env.kb.umas.get(&id))
            .is_none()
    {
        return None;
    }
    let mut variant = prepare_plan_variant(
        *env,
        plan.clone(),
        false,
        depth,
        4,
        progress.as_ref(),
        cancel.as_ref(),
    )?;
    if is_cancelled(cancel.as_ref()) {
        return None;
    }
    let mut current: [Option<u32>; 6] = [None; 6];
    for slot in 0..5 {
        current[slot] = variant.plan.deck[slot];
    }
    current[5] = variant.plan.friend;
    // The plan's own cards may sit outside the candidate pool, so audit them for the final set.
    let missing: Vec<((u32, bool), CardAudit)> = {
        let audit_input = AuditInput {
            env: *env,
            roster: env.roster,
            plan: &variant.plan,
            ctx: &variant.ctx,
            goal: variant.goal,
            weights: variant.ctx.weights,
            scenario: variant.ctx.scenario.as_ref(),
            scenario_weights: variant.scenario_weights,
            gains: &variant.skill_gains,
            lb_opts: variant.lb_opts,
        };
        current
            .iter()
            .enumerate()
            .filter_map(|(slot, id)| {
                let id = (*id)?;
                let friend = slot == 5;
                if variant.audits.contains_key(&(id, friend)) {
                    return None;
                }
                audit_card(&audit_input, id, friend).map(|audit| ((id, friend), audit))
            })
            .collect()
    };
    for (key, audit) in missing {
        variant.audits.insert(key, audit);
    }

    let (best_deck, evaluation) = {
        let input = variant.deck_input(*env);
        let own_order = ranked_candidates(&variant.ctx, &variant.audits, &variant.pool.own, false);
        let friend_order =
            ranked_candidates(&variant.ctx, &variant.audits, &variant.pool.friend, true);
        let deck = if locked.iter().all(|slot| *slot) {
            // Every slot is locked: verify the deck as it stands.
            current
        } else {
            if own_order.is_empty() || friend_order.is_empty() {
                return None;
            }
            let base_weights = variant.ctx.weights;
            let speed_wit = [
                base_weights[0] * 1.25,
                base_weights[1] * 0.8,
                base_weights[2] * 0.9,
                base_weights[3] * 0.7,
                base_weights[4] * 1.35,
            ];
            let stamina_skill = [
                base_weights[0] * 0.85,
                base_weights[1] * 1.35,
                base_weights[2] * 1.15,
                base_weights[3] * 0.85,
                base_weights[4] * 0.95,
            ];
            let mut specs: Vec<(Option<(usize, u32)>, Option<u32>, [f64; 5], f64)> = Vec::new();
            let first_unlocked_own = (0..5).find(|&slot| !locked[slot]);
            for core in variant.scenario_cores.iter().filter(|c| c.required) {
                if let (Some(slot), Some(&own_core)) =
                    (first_unlocked_own, core.own_candidates.first())
                {
                    specs.push((Some((slot, own_core)), None, base_weights, 1.0));
                }
                if !locked[5]
                    && let Some(&friend_core) = core.friend_candidates.first()
                {
                    specs.push((None, Some(friend_core), base_weights, 1.0));
                }
            }
            let anchors = if depth == AnalysisDepth::Deep {
                FRIEND_ANCHORS
            } else {
                1
            };
            for anchor in friend_order.iter().take(anchors) {
                specs.push((None, Some(*anchor), base_weights, 1.0));
            }
            specs.push((None, None, base_weights, 1.0));
            if depth == AnalysisDepth::Deep {
                specs.push((None, None, speed_wit, 1.0));
                specs.push((None, None, stamina_skill, 1.6));
            }
            let greedy_runs = match depth {
                AnalysisDepth::Deep => GREEDY_RUNS,
                AnalysisDepth::Fast => FAST_SEARCH_RUNS,
            };
            let mut seeds: Vec<[Option<u32>; 6]> = Vec::new();
            // The plan's own deck first, with its empty slots filled greedily.
            let mut filled = current;
            for core in variant.scenario_cores.iter().filter(|c| c.required) {
                if core.matched_card(&filled).is_some() {
                    continue;
                }
                let mut placed = false;
                if let Some(&own_id) = core.own_candidates.first()
                    && let Some(slot) = (0..5).find(|&s| {
                        !locked[s]
                            && filled[s].is_none()
                            && candidate_legal(
                                &variant.ctx,
                                variant.trainee_name.as_deref(),
                                &filled,
                                s,
                                own_id,
                            )
                    })
                {
                    filled[slot] = Some(own_id);
                    placed = true;
                }
                if !placed
                    && !locked[5]
                    && filled[5].is_none()
                    && let Some(&friend_id) = core.friend_candidates.first()
                    && candidate_legal(
                        &variant.ctx,
                        variant.trainee_name.as_deref(),
                        &filled,
                        5,
                        friend_id,
                    )
                {
                    filled[5] = Some(friend_id);
                }
            }
            for slot in 0..6 {
                if filled[slot].is_some() {
                    continue;
                }
                let order = if slot == 5 {
                    &friend_order
                } else {
                    &own_order
                };
                if let Some(id) = order.iter().copied().find(|id| {
                    candidate_legal(
                        &variant.ctx,
                        variant.trainee_name.as_deref(),
                        &filled,
                        slot,
                        *id,
                    )
                }) {
                    filled[slot] = Some(id);
                }
            }
            if filled.iter().all(Option::is_some)
                && deck_legal(&variant.ctx, variant.trainee_name.as_deref(), &filled)
            {
                seeds.push(filled);
            }
            for (own_anchor, friend_anchor, weights, skill_mult) in specs {
                if is_cancelled(cancel.as_ref()) {
                    break;
                }
                let Some(mut deck) = build_seed(
                    &input,
                    &own_order,
                    &friend_order,
                    own_anchor,
                    friend_anchor,
                    weights,
                    skill_mult,
                    greedy_runs,
                    cancel.as_ref(),
                ) else {
                    continue;
                };
                // A greedy seed knows nothing of the locked slots, so put their cards back.
                for slot in 0..6 {
                    if locked[slot] && current[slot].is_some() {
                        deck[slot] = current[slot];
                    }
                }
                if deck_legal(&variant.ctx, variant.trainee_name.as_deref(), &deck)
                    && !seeds.contains(&deck)
                {
                    seeds.push(deck);
                }
            }
            if seeds.is_empty() {
                return None;
            }
            let scores =
                score_decks_parallel(&input, &seeds, GREEDY_RUNS, CAREER_SEED, cancel.as_ref(), None);
            let mut ordered: Vec<([Option<u32>; 6], f64)> = seeds.into_iter().zip(scores).collect();
            ordered.sort_by(|a, b| b.1.total_cmp(&a.1));
            ordered.truncate(MAX_REFINED_SEEDS);
            if let Some(p) = &progress {
                p.set_stage(DeckAnalysisStage::WholeDeckSearch);
                p.set_counts(0, ordered.len());
            }
            let mut refined: Vec<([Option<u32>; 6], f64)> = Vec::new();
            for (index, (seed, _)) in ordered.iter().enumerate() {
                if is_cancelled(cancel.as_ref()) {
                    break;
                }
                let result = refine_deck(
                    &input,
                    &own_order,
                    &friend_order,
                    *seed,
                    locked,
                    depth,
                    cancel.as_ref(),
                );
                if refined.iter().all(|(deck, _)| *deck != result.deck) {
                    refined.push((result.deck, result.score));
                }
                if let Some(p) = &progress {
                    p.set_counts(index + 1, ordered.len());
                }
            }
            let mut best: Option<[Option<u32>; 6]> = None;
            let mut best_score = f64::NEG_INFINITY;
            for (deck, score) in refined {
                if score > best_score + SCORE_EPS {
                    best_score = score;
                    best = Some(deck);
                }
            }
            best?
        };
        if is_cancelled(cancel.as_ref()) {
            return None;
        }
        if let Some(p) = &progress {
            p.set_stage(DeckAnalysisStage::FinalVerification);
            p.set_counts(0, 1);
        }
        let evaluation = evaluate_whole_deck(&input, &deck, VERIFY_RUNS, VERIFY_SEED);
        if let Some(p) = &progress {
            p.set_counts(1, 1);
        }
        (deck, evaluation)
    };
    if is_cancelled(cancel.as_ref()) {
        return None;
    }

    let uma_id = variant.plan.trainee.unwrap_or(0);
    let primary = variant.goal;
    let stage = StageOne {
        variants: vec![VariantPlan {
            kind: SetVariant::Goal(primary),
            vc: variant,
        }],
        finalists: vec![StageOneFinalist {
            variant_index: 0,
            deck: best_deck,
            evaluation,
        }],
        primary,
        inferred_goal: false,
    };
    let mut base_sets = build_stage_sets(env, &stage, uma_id);
    if let Some(set) = base_sets.first_mut() {
        set.title = t!("Deep deck analysis").to_string();
    }
    let Some(ai) = ai else {
        return base_sets.into_iter().next();
    };
    if !ai.use_ai {
        return with_ai_notice(
            base_sets,
            t!("AI review is off; using the deep local analysis.").to_string(),
        )
        .into_iter()
        .next();
    }
    let Some(provider) = ai.provider.as_ref() else {
        return with_ai_notice(
            base_sets,
            t!("No AI provider is configured; using the deep local analysis.").to_string(),
        )
        .into_iter()
        .next();
    };
    if is_cancelled(cancel.as_ref()) {
        return base_sets.into_iter().next();
    }
    let fallback_sets = base_sets.clone();
    if let Some(p) = &progress {
        p.set_stage(DeckAnalysisStage::AiReview);
        p.set_counts(0, 1);
    }
    let mut dossier = build_ai_dossier(env, &stage);
    let query = format!(
        "{} {} {} {} umamusume global support card deck meta",
        dossier["trainee"]["name"].as_str().unwrap_or_default(),
        dossier["goal"]["scenario"].as_str().unwrap_or_default(),
        dossier["goal"]["distance"].as_str().unwrap_or_default(),
        dossier["goal"]["style"].as_str().unwrap_or_default(),
    );
    let (use_native_search, online_ctx) = crate::inheritance::maybe_fetch_online_advisor_context(
        provider,
        ai.search,
        ai.serpapi_key.as_ref(),
        &query,
        crate::lang::current(),
        &ai.privacy,
    );
    if let Some(ctx_text) = online_ctx {
        dossier["online_meta_context"] = json!(ctx_text);
    }
    let (mut system, user) =
        build_ai_deck_prompt(&dossier, crate::lang::current(), Some(&ai.thinking));
    if use_native_search {
        system.push('\n');
        system.push_str(crate::ai_search::advisor_native_search_note());
    }
    let system = ai.privacy.apply(&system);
    let user = ai.privacy.apply(&user);
    let reply = crate::inheritance::ai_request_text_with_options(
        provider,
        &system,
        &user,
        AI_DECK_MAX_TOKENS,
        AI_DECK_TIMEOUT_SECS,
        Some(&ai.thinking),
        use_native_search,
        cancel.as_ref(),
    );
    if let Some(p) = &progress {
        p.set_counts(1, 1);
    }
    if is_cancelled(cancel.as_ref()) {
        return base_sets.into_iter().next();
    }
    let sets = match reply {
        Ok(reply) => apply_ai_reply(env, &stage, base_sets, &reply, provider, false),
        Err(error) => {
            let error = crate::ai_security::redact_secrets(&error);
            with_ai_notice(base_sets, ai_fallback_notice(&error))
        }
    };
    if let Some(set) = sets.first()
        && set.engine.is_ai()
        && locked.iter().any(|slot| *slot)
        && !ai_deck_keeps_locked(set, &current, &locked)
    {
        let notice = t!("The AI deck changed a locked slot; using the local deep analysis.")
            .to_string();
        return with_ai_notice(fallback_sets, notice).into_iter().next();
    }
    sets.into_iter().next()
}

/// True when every card the user locked (own cards and/or Friend Borrow) is still in `set`.
fn ai_deck_keeps_locked(
    set: &RecommendedDeckSet,
    current: &[Option<u32>; 6],
    locked: &[bool; 6],
) -> bool {
    let own: HashSet<u32> = set.cards.iter().map(|card| card.id).collect();
    let friend = set.friend.as_ref().map(|card| card.id);
    for slot in 0..6 {
        if !locked[slot] {
            continue;
        }
        let Some(id) = current[slot] else {
            continue;
        };
        let kept = if slot == 5 {
            friend == Some(id)
        } else {
            own.contains(&id)
        };
        if !kept {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::App;

    fn test_app() -> App {
        App::for_tests()
    }

    fn variant_for(
        app: &App,
        uma_id: u32,
        scenario: Option<&str>,
        goal: Option<DeckGoalInference>,
    ) -> VariantContext {
        let kb = &app.kb;
        let uma = &kb.umas[&uma_id];
        let goal = goal.unwrap_or_else(|| recommend::infer_goal_for_uma(kb, uma));
        let env = RecommendEnv {
            kb: &app.kb,
            roster: &app.roster,
            sim_data: app.sim_data.as_deref(),
        };
        prepare_variant(
            env,
            uma,
            goal,
            scenario,
            false,
            AnalysisDepth::Fast,
            recommend::DeckLbOptions::default(),
            None,
            None,
        )
        .expect("variant context")
    }

    fn audit_for(
        app: &App,
        variant: &VariantContext,
        id: u32,
        friend: bool,
    ) -> Option<CardAudit> {
        let env = RecommendEnv {
            kb: &app.kb,
            roster: &app.roster,
            sim_data: app.sim_data.as_deref(),
        };
        let input = AuditInput {
            env,
            roster: env.roster,
            plan: &variant.plan,
            ctx: &variant.ctx,
            goal: variant.goal,
            weights: variant.ctx.weights,
            scenario: variant.ctx.scenario.as_ref(),
            scenario_weights: variant.scenario_weights,
            gains: &variant.skill_gains,
            lb_opts: variant.lb_opts,
        };
        audit_card(&input, id, friend)
    }

    #[test]
    fn card_audit_produces_highlight_summary() {
        let app = test_app();
        let variant = variant_for(&app, 100601, None, None);
        let card = app
            .roster
            .cards
            .iter()
            .find(|card| app.kb.cards.contains_key(&card.id))
            .map(|card| card.id)
            .expect("an owned card");
        let audit = audit_for(&app, &variant, card, false).expect("audit");
        assert_eq!(audit.card_id, card);
        assert!(!audit.stat.highlights.is_empty());
    }

    #[test]
    fn deep_recommendations_follow_rules_and_are_ranked() {
        let app = test_app();
        let sets = recommend_decks_deterministic(
            &RecommendEnv {
                kb: &app.kb,
                roster: &app.roster,
                sim_data: app.sim_data.as_deref(),
            },
            100601,
            None,
            None,
            None,
            None,
            3,
            false,
        );
        assert_eq!(sets.len(), 3);
        for set in &sets {
            assert_eq!(set.cards.len(), 5, "{}", set.title);
            let friend = set.friend.as_ref().expect("a friend borrow slot");
            assert_eq!(friend.lb, 4);
            assert_eq!(friend.level, 50);
            let ids: Vec<u32> = set
                .cards
                .iter()
                .map(|card| card.id)
                .chain(std::iter::once(friend.id))
                .collect();
            let names: Vec<&str> = ids
                .iter()
                .map(|id| app.kb.cards[id].uma.as_str())
                .collect();
            let unique: HashSet<&str> = names.iter().copied().collect();
            assert_eq!(unique.len(), names.len(), "duplicate character in {}", set.title);
            assert!(
                !names.contains(&app.kb.umas[&100601].name.as_str()),
                "trainee's own card in {}",
                set.title
            );
            assert!(set.expected_stats.is_some());
            assert!(set.expected_sp.is_some());
            assert!(!set.synergy_verdict.is_empty());
            assert!(!set.strengths.is_empty());
            assert!(set.cards.iter().all(|card| !card.stat_summary.is_empty()));
        }
    }

    #[test]
    fn card_audit_scales_with_lb_and_locks_unique_effects() {
        let app = test_app();
        let variant = variant_for(&app, 100601, None, None);
        let card = app
            .roster
            .cards
            .iter()
            .filter(|card| {
                app.kb.cards.get(&card.id).is_some()
                    && app.kb.cards[&card.id].uma != app.kb.umas[&100601].name
                    && app.kb.cards[&card.id].unique.is_some()
            })
            .find(|card| {
                app.kb.cards[&card.id]
                    .unique
                    .as_ref()
                    .is_some_and(|unique| unique.level > 1)
            })
            .cloned()
            .expect("a card with a locked unique effect");
        let info = &app.kb.cards[&card.id];
        let names = career::effect_names(&app.kb);
        let max_level = Rarity::from_id(card.id).map_or(50, |rarity| rarity.max_level(4));
        let high = career::card_stats(info, u32::from(max_level), &names, variant.ctx.scenario.as_ref());
        let low = career::card_stats(info, 1, &names, variant.ctx.scenario.as_ref());
        let mut ctx_high = variant.ctx.clone();
        let mut ctx_low = variant.ctx.clone();
        ctx_high.owned.insert(card.id, high);
        ctx_low.owned.insert(card.id, low);
        let env = RecommendEnv {
            kb: &app.kb,
            roster: &app.roster,
            sim_data: app.sim_data.as_deref(),
        };
        let high_input = AuditInput {
            env,
            roster: env.roster,
            plan: &variant.plan,
            ctx: &ctx_high,
            goal: variant.goal,
            weights: ctx_high.weights,
            scenario: ctx_high.scenario.as_ref(),
            scenario_weights: variant.scenario_weights,
            gains: &variant.skill_gains,
            lb_opts: variant.lb_opts,
        };
        let low_input = AuditInput {
            env,
            roster: env.roster,
            plan: &variant.plan,
            ctx: &ctx_low,
            goal: variant.goal,
            weights: ctx_low.weights,
            scenario: ctx_low.scenario.as_ref(),
            scenario_weights: variant.scenario_weights,
            gains: &variant.skill_gains,
            lb_opts: variant.lb_opts,
        };
        let high_audit = audit_card(&high_input, card.id, false).expect("audit");
        let low_audit = audit_card(&low_input, card.id, false).expect("audit");
        assert!(
            high_audit.stat.stat_effect_score >= low_audit.stat.stat_effect_score,
            "higher level effects should not score lower"
        );
        let unique_level = info.unique.as_ref().map_or(0, |unique| unique.level);
        if unique_level > 1 {
            assert!(high_audit.stat.unique_active);
            assert!(!low_audit.stat.unique_active);
        }
    }

    #[test]
    fn clean_skill_pool_beats_diluted_pool() {
        let app = test_app();
        let variant = variant_for(&app, 100601, None, None);
        let mut kb = app.kb.clone();
        let fitting_skill = kb
            .skill_order
            .iter()
            .copied()
            .find(|id| {
                let skill = &kb.skills[id];
                skill.sp > 0
                    && skill.category != "Unique"
                    && skill_fit_for_kb(&kb, &variant.plan, *id) == Fit::Target
            })
            .expect("a fitting skill");
        let off_fit: Vec<u32> = kb
            .skill_order
            .iter()
            .copied()
            .filter(|id| {
                *id != fitting_skill
                    && kb.skills[id].sp > 0
                    && skill_fit_for_kb(&kb, &variant.plan, *id) == Fit::Other
            })
            .take(4)
            .collect();
        assert!(!off_fit.is_empty());
        let clean_hints = vec![fitting_skill];
        let mut clean = kb
            .cards
            .values()
            .next()
            .cloned()
            .expect("a card record");
        clean.id = 990_001;
        clean.hints = clean_hints;
        clean.event_skills.clear();
        let mut diluted = clean.clone();
        diluted.id = 990_002;
        diluted.hints = vec![fitting_skill];
        diluted.hints.extend(off_fit.iter().copied());
        kb.cards.insert(clean.id, clean);
        kb.cards.insert(diluted.id, diluted);
        let names = career::effect_names(&app.kb);
        let scenario = variant.ctx.scenario.as_ref();
        let clean_stats = career::card_stats(&kb.cards[&990_001], 50, &names, scenario);
        let diluted_stats = career::card_stats(&kb.cards[&990_002], 50, &names, scenario);
        let mut ctx_clean = variant.ctx.clone();
        let mut ctx_diluted = variant.ctx.clone();
        ctx_clean.owned.insert(990_001, clean_stats);
        ctx_diluted.owned.insert(990_002, diluted_stats);
        let env = RecommendEnv {
            kb: &kb,
            roster: &app.roster,
            sim_data: app.sim_data.as_deref(),
        };
        let clean_input = AuditInput {
            env,
            roster: env.roster,
            plan: &variant.plan,
            ctx: &ctx_clean,
            goal: variant.goal,
            weights: ctx_clean.weights,
            scenario: ctx_clean.scenario.as_ref(),
            scenario_weights: variant.scenario_weights,
            gains: &variant.skill_gains,
            lb_opts: variant.lb_opts,
        };
        let diluted_input = AuditInput {
            env,
            roster: env.roster,
            plan: &variant.plan,
            ctx: &ctx_diluted,
            goal: variant.goal,
            weights: ctx_diluted.weights,
            scenario: ctx_diluted.scenario.as_ref(),
            scenario_weights: variant.scenario_weights,
            gains: &variant.skill_gains,
            lb_opts: variant.lb_opts,
        };
        let clean_audit = audit_card(&clean_input, 990_001, false).expect("audit");
        let diluted_audit = audit_card(&diluted_input, 990_002, false).expect("audit");
        assert_eq!(clean_audit.skill.hint_pool_efficiency, 1.0);
        assert!(diluted_audit.skill.hint_pool_efficiency < 1.0);
        assert!(diluted_audit.skill.off_fit_count >= 4);
        assert!(
            clean_audit.skill.skill_kit_score >= diluted_audit.skill.skill_kit_score,
            "clean fitting pool should beat diluted pool"
        );
    }

    #[test]
    fn scenario_value_weights_match_goal_and_scenario() {
        let app = test_app();
        let trackblazer = variant_for(
            &app,
            100601,
            Some("Trackblazer"),
            Some(DeckGoalInference {
                surface: Surface::Turf,
                distance: Distance::Medium,
                style: Style::Pace,
            }),
        );
        let ura = variant_for(
            &app,
            100601,
            Some("URA Finale"),
            Some(DeckGoalInference {
                surface: Surface::Turf,
                distance: Distance::Medium,
                style: Style::Pace,
            }),
        );
        assert!(
            trackblazer.scenario_weights.race > ura.scenario_weights.race,
            "Trackblazer values Race Bonus more than URA Finale"
        );
        let grand_concert = variant_for(
            &app,
            100601,
            Some("Grand Concert"),
            Some(DeckGoalInference {
                surface: Surface::Turf,
                distance: Distance::Medium,
                style: Style::Pace,
            }),
        );
        assert!(
            grand_concert.scenario_weights.link > trackblazer.scenario_weights.link,
            "Grand Concert rewards scenario-linked cards more than an unlinked scenario"
        );
        assert!(
            skill_role_weight(SkillRole::Recovery, DeckGoalInference {
                surface: Surface::Turf,
                distance: Distance::Long,
                style: Style::Pace,
            }, ura.ctx.scenario.as_ref())
                > skill_role_weight(SkillRole::Recovery, DeckGoalInference {
                    surface: Surface::Turf,
                    distance: Distance::Sprint,
                    style: Style::Pace,
                }, ura.ctx.scenario.as_ref())
        );
    }

    #[test]
    fn swap_refinement_never_regresses() {
        let app = test_app();
        let variant = variant_for(&app, 100601, None, None);
        let env = RecommendEnv {
            kb: &app.kb,
            roster: &app.roster,
            sim_data: app.sim_data.as_deref(),
        };
        let input = variant.deck_input(env);
        let own_order = ranked_candidates(&variant.ctx, &variant.audits, &variant.pool.own, false);
        let friend_order =
            ranked_candidates(&variant.ctx, &variant.audits, &variant.pool.friend, true);
        let seed = build_seed(
            &input,
            &own_order,
            &friend_order,
            None,
            friend_order.first().copied(),
            variant.ctx.weights,
            1.0,
            GREEDY_RUNS,
            None,
        )
        .expect("seed deck");
        let refined = refine_deck(
            &input,
            &own_order,
            &friend_order,
            seed,
            [false; 6],
            AnalysisDepth::Fast,
            None,
        );
        assert!(refined.score + SCORE_EPS >= refined.initial_score);
        assert!(deck_legal(&variant.ctx, variant.trainee_name.as_deref(), &refined.deck));
    }

    struct RestoreLang(crate::lang::Lang);

    impl Drop for RestoreLang {
        fn drop(&mut self) {
            crate::lang::set(self.0);
        }
    }

    fn env_for(app: &App) -> RecommendEnv<'_> {
        RecommendEnv {
            kb: &app.kb,
            roster: &app.roster,
            sim_data: app.sim_data.as_deref(),
        }
    }

    fn stage_for(app: &App, uma_id: u32, count: usize, owned_only: bool) -> StageOne {
        let env = env_for(app);
        run_stage_one(
            &env,
            uma_id,
            None,
            None,
            None,
            None,
            count,
            owned_only,
            AnalysisDepth::Fast,
            recommend::DeckLbOptions::default(),
            None,
            None,
        )
        .expect("stage one result")
    }

    fn claude_provider() -> AiProviderConfig {
        AiProviderConfig::Claude {
            auth: crate::ask::Auth::ApiKey(crate::ai_security::SecretString::new(
                concat!("sk-", "ant-test-key-1234567890"),
            )),
            model: "claude-test".into(),
        }
    }

    fn uma_with_own_card(app: &App) -> u32 {
        let mut ids: Vec<u32> = app
            .kb
            .umas
            .values()
            .filter(|uma| {
                app.kb
                    .cards
                    .values()
                    .any(|card| card.uma == uma.name)
            })
            .map(|uma| uma.id)
            .collect();
        ids.sort_unstable();
        *ids.first().expect("a uma with a support card")
    }

    #[test]
    fn hybrid_falls_back_equivalently_when_no_provider_and_localizes() {
        let app = test_app();
        let _guard = RestoreLang(crate::lang::current());
        let cases = [
            (Lang::En, "No AI provider is configured"),
            (Lang::Vi, "Chưa cấu hình nhà cung cấp AI"),
        ];
        for (lang, expected_prefix) in cases {
            crate::lang::set(lang);
            let options = DeckAiOptions {
                provider: None,
                privacy: PrivacyOptions::default(),
                use_ai: true,
                thinking: crate::ai_thinking::ThinkingConfig::default(),
                ..Default::default()
            };
            let env = env_for(&app);
            let sets = suggest_decks_hybrid(
                &env,
                100601,
                None,
                None,
                None,
                None,
                1,
                false,
                AnalysisDepth::Fast,
                Some(&options),
                None,
                None,
            );
            assert_eq!(sets.len(), 1);
            let set = &sets[0];
            assert_eq!(set.engine, DeckAnalysisEngine::LocalDeep);
            assert!(!set.engine.is_ai());
            let notice = set.ai_notice.as_deref().expect("fallback notice");
            assert!(notice.starts_with(expected_prefix), "{lang:?}: {notice}");
            assert!(!set.synergy_verdict.is_empty());
            assert!(!set.strengths.is_empty());
            assert!(
                set.cards
                    .iter()
                    .chain(set.friend.iter())
                    .all(|card| !card.stat_summary.is_empty() && !card.skill_summary.is_empty())
            );
        }
    }

    #[test]
    fn ai_reply_is_validated_reverified_and_merges_ai_reasoning() {
        let app = test_app();
        let uma_id = uma_with_own_card(&app);
        let stage = stage_for(&app, uma_id, 1, false);
        let env = env_for(&app);
        let finalist = &stage.finalists[0];
        let variant = &stage.variants[finalist.variant_index];
        let vc = &variant.vc;
        let cards: Vec<u32> = finalist.deck.iter().take(5).flatten().copied().collect();
        let friend = finalist.deck[5].expect("friend slot");
        let provider = claude_provider();
        let confirmation = json!({
            "sets": [{
                "title": "AI confirmed",
                "cards": cards,
                "friend": friend,
                "slot_reasons": { cards[0].to_string(): "strong training and skills" },
                "synergy_verdict": "AI synergy verdict",
                "strengths": ["AI strength"],
                "warnings": ["AI warning"],
            }]
        })
        .to_string();
        let verified = parse_and_verify_ai_decks(&confirmation, &env, &stage, false)
            .expect("valid confirmation");
        assert_eq!(verified.len(), 1);
        let verified_set = verified[0].as_ref().expect("verified set");
        assert_eq!(verified_set.deck, finalist.deck);
        assert!(verified_set.evaluation.career.is_some());
        assert_eq!(
            verified_set.slot_reasons.get(&cards[0]).map(String::as_str),
            Some("strong training and skills")
        );

        let baseline = finalist.evaluation.score;
        let input = vc.deck_input(env);
        let find_swap = || -> Option<([Option<u32>; 6], WholeDeckEvaluation)> {
            for slot in 0..6 {
                let pool: &[u32] = if slot == 5 {
                    &vc.pool.friend
                } else {
                    &vc.pool.own
                };
                for candidate in pool.iter().copied() {
                    if finalist.deck.iter().flatten().any(|id| *id == candidate) {
                        continue;
                    }
                    if !candidate_legal(&vc.ctx, vc.trainee_name.as_deref(), &finalist.deck, slot, candidate) {
                        continue;
                    }
                    let mut swapped = finalist.deck;
                    swapped[slot] = Some(candidate);
                    if !deck_legal(&vc.ctx, vc.trainee_name.as_deref(), &swapped) {
                        continue;
                    }
                    let evaluation = evaluate_whole_deck(&input, &swapped, VERIFY_RUNS, VERIFY_SEED);
                    if evaluation.score + SCORE_EPS >= baseline.max(0.0) * AI_SCORE_FLOOR {
                        return Some((swapped, evaluation));
                    }
                }
            }
            None
        };
        let (swap_deck, expected_eval) = find_swap().expect("a legal swap above the score floor");
        let swap_cards: Vec<u32> = swap_deck.iter().take(5).flatten().copied().collect();
        let swap_reply = json!({
            "sets": [{
                "title": "AI swap",
                "cards": swap_cards,
                "friend": swap_deck[5],
                "slot_reasons": {},
                "synergy_verdict": "swap verdict",
                "strengths": ["swap strength"],
                "warnings": [],
            }]
        })
        .to_string();
        let base_sets = build_stage_sets(&env, &stage, uma_id);
        let merged = apply_ai_reply(&env, &stage, base_sets, &swap_reply, &provider, false);
        assert_eq!(merged.len(), 1);
        let set = &merged[0];
        assert_eq!(set.title, "AI swap");
        assert_eq!(set.cards[0].id, swap_cards[0]);
        assert_eq!(set.friend.as_ref().map(|card| card.id), swap_deck[5]);
        assert_eq!(
            set.engine,
            DeckAnalysisEngine::AiDeep {
                provider: "Claude API".into(),
                model: "claude-test".into(),
            }
        );
        assert!(set.engine.is_ai());
        assert!(set.claim_basis.contains("AI analysis"));
        assert_eq!(set.synergy_verdict, "swap verdict");
        assert_eq!(set.strengths, vec!["swap strength".to_string()]);
        assert_eq!(set.deck_score, Some(expected_eval.score as f32));
        assert_eq!(
            set.expected_stats,
            expected_eval.career.as_ref().map(|career| career.stats_mean)
        );
        assert!(set.ai_notice.is_none());
    }

    #[test]
    fn illegal_ai_replies_fall_back_to_local_with_notice() {
        let app = test_app();
        let uma_id = uma_with_own_card(&app);
        let stage = stage_for(&app, uma_id, 1, false);
        let env = env_for(&app);
        let finalist = &stage.finalists[0];
        let cards: Vec<u32> = finalist.deck.iter().take(5).flatten().copied().collect();
        let friend = finalist.deck[5].expect("friend slot");
        let provider = claude_provider();
        let trainee_card = app
            .kb
            .cards
            .values()
            .find(|info| info.uma == app.kb.umas[&uma_id].name)
            .map(|info| info.id)
            .expect("the trainee's own support card");

        let make_reply = |proposal: &[u32], borrower: u32| {
            json!({
                "sets": [{
                    "title": "Bad AI set",
                    "cards": proposal,
                    "friend": borrower,
                    "slot_reasons": {},
                    "synergy_verdict": "bad",
                    "strengths": [],
                    "warnings": [],
                }]
            })
            .to_string()
        };
        let mut own_card_case = cards.clone();
        own_card_case[0] = trainee_card;
        let mut repeated_case = cards.clone();
        repeated_case[1] = repeated_case[0];
        let mut unknown_case = cards.clone();
        unknown_case[0] = 999_999_999;
        let unowned_id = app
            .kb
            .cards
            .values()
            .find(|info| {
                info.id != trainee_card
                    && recommend::owned_card_in(&app.roster, info.id).is_none()
                    && info.uma != app.kb.umas[&uma_id].name
            })
            .map(|info| info.id)
            .expect("an unowned card record");
        let mut unowned_case = cards.clone();
        unowned_case[0] = unowned_id;

        let cases = [
            ("trainee own card", make_reply(&own_card_case, friend), false),
            ("duplicate card", make_reply(&repeated_case, friend), false),
            ("unknown id", make_reply(&unknown_case, friend), false),
            ("unowned card", make_reply(&unowned_case, friend), true),
            ("malformed json", "not json at all".to_string(), false),
        ];
        for (name, reply, owned_only) in cases {
            assert!(
                parse_and_verify_ai_decks(&reply, &env, &stage, owned_only).is_err(),
                "{name} should be rejected"
            );
            let base_sets = build_stage_sets(&env, &stage, uma_id);
            let sets = apply_ai_reply(&env, &stage, base_sets, &reply, &provider, owned_only);
            assert_eq!(sets.len(), 1, "{name}");
            let set = &sets[0];
            assert_eq!(set.engine, DeckAnalysisEngine::LocalDeep, "{name}");
            assert!(
                set.ai_notice
                    .as_deref()
                    .is_some_and(|notice| !notice.is_empty()),
                "{name}: missing fallback notice"
            );
            assert!(!set.synergy_verdict.is_empty(), "{name}");
            assert!(!set.strengths.is_empty(), "{name}");
            assert!(
                set.cards
                    .iter()
                    .chain(set.friend.iter())
                    .all(|card| !card.stat_summary.is_empty() && !card.skill_summary.is_empty()),
                "{name}"
            );
        }
    }

    #[test]
    fn fast_fill_keeps_locked_slots_and_returns_all_picks() {
        let mut app = test_app();
        app.planner.plan.trainee = Some(100601);
        app.planner.plan.style = Style::Pace;
        app.planner.plan.surface = Surface::Turf;
        app.planner.plan.distance = Distance::Medium;
        let locked_id = app
            .roster
            .cards
            .iter()
            .find(|card| {
                app.kb
                    .cards
                    .get(&card.id)
                    .is_some_and(|info| info.uma != app.kb.umas[&100601].name)
            })
            .map(|card| card.id)
            .expect("an owned card");
        app.planner.plan.deck[0] = Some(locked_id);
        let picks = app.recommend_deck(false);
        assert_eq!(app.planner.plan.deck[0], Some(locked_id));
        assert!(app.planner.plan.deck.iter().all(Option::is_some));
        assert!(!picks.is_empty());
    }

    #[test]
    fn plan_deep_keeps_locked_slots_and_audits_every_slot() {
        let app = test_app();
        let uma_id = 100601;
        let trainee_name = app.kb.umas[&uma_id].name.clone();
        let mut plan = Plan::default();
        plan.trainee = Some(uma_id);
        plan.style = Style::Pace;
        plan.surface = Surface::Turf;
        plan.distance = Distance::Medium;
        plan.target = [1200, 800, 1000, 600, 900];
        let today = crate::ui_util::today();
        let own_card = app
            .roster
            .cards
            .iter()
            .find(|card| {
                card.rarity == Rarity::SSR
                    && app.kb.cards.get(&card.id).is_some_and(|info| {
                        info.uma != trainee_name && info.released(&today)
                    })
            })
            .map(|card| card.id)
            .expect("an owned released SSR card");
        let own_char = app.kb.cards[&own_card].uma.clone();
        let friend_card = app
            .roster
            .cards
            .iter()
            .find(|card| {
                card.rarity == Rarity::SSR
                    && app.kb.cards.get(&card.id).is_some_and(|info| {
                        info.uma != trainee_name && info.uma != own_char && info.released(&today)
                    })
            })
            .map(|card| card.id)
            .expect("a second owned released SSR character");
        plan.deck[0] = Some(own_card);
        plan.friend = Some(friend_card);
        let env = RecommendEnv {
            kb: &app.kb,
            roster: &app.roster,
            sim_data: app.sim_data.as_deref(),
        };
        let set = recommend_plan_deep(
            &env,
            &plan,
            [true, false, false, false, false, true],
            AnalysisDepth::Fast,
            None,
            None,
            None,
        )
        .expect("plan deep recommendation");
        assert_eq!(set.cards.len(), 5);
        assert_eq!(set.cards[0].id, own_card);
        let friend = set.friend.as_ref().expect("a friend borrow card");
        assert_eq!(friend.id, friend_card);
        assert!(
            set.cards
                .iter()
                .chain(set.friend.iter())
                .all(|card| !card.stat_summary.is_empty() && !card.skill_summary.is_empty())
        );
        assert!(set.expected_stats.is_some());
        assert!(set.expected_sp.is_some());
        assert!(!set.synergy_verdict.is_empty());
        assert!(!set.title.is_empty());
        let ids: Vec<u32> = set
            .cards
            .iter()
            .map(|card| card.id)
            .chain(set.friend.iter().map(|card| card.id))
            .collect();
        let names: Vec<&str> = ids
            .iter()
            .map(|id| app.kb.cards[id].uma.as_str())
            .collect();
        let unique: HashSet<&str> = names.iter().copied().collect();
        assert_eq!(unique.len(), names.len(), "duplicate character in the deck");
        assert!(!names.contains(&trainee_name.as_str()));
    }

    #[test]
    fn ai_reply_accepts_wrapped_card_ids_and_name_keyed_slot_reasons() {
        let app = test_app();
        let uma_id = uma_with_own_card(&app);
        let stage = stage_for(&app, uma_id, 1, false);
        let env = env_for(&app);
        let finalist = &stage.finalists[0];
        let cards: Vec<u32> = finalist.deck.iter().take(5).flatten().copied().collect();
        let friend = finalist.deck[5].expect("friend slot");
        let card_name = app
            .kb
            .cards
            .get(&cards[0])
            .map(|info| info.title.clone())
            .expect("card record");
        let mut slot_reasons = serde_json::Map::new();
        slot_reasons.insert(card_name, json!("reason by name"));
        let reply = json!({
            "sets": [{
                "title": "Wrapped ids",
                "cards": cards.iter().map(|id| json!({"card_id": id})).collect::<Vec<_>>(),
                "friend": {"id": friend},
                "slot_reasons": Value::Object(slot_reasons),
                "synergy_verdict": "verdict",
                "strengths": ["strength"],
                "warnings": [],
            }]
        })
        .to_string();
        let verified = parse_and_verify_ai_decks(&reply, &env, &stage, false)
            .expect("object-wrapped ids should verify");
        let deck = verified[0].as_ref().expect("verified set");
        assert_eq!(deck.deck, finalist.deck);
        assert_eq!(
            deck.slot_reasons.get(&cards[0]).map(String::as_str),
            Some("reason by name")
        );
    }

    #[test]
    fn ai_partial_sets_keep_the_first_ai_set_and_local_backups() {
        let app = test_app();
        let uma_id = uma_with_own_card(&app);
        let mut stage = stage_for(&app, uma_id, 1, false);
        let first = stage.finalists.remove(0);
        let second = StageOneFinalist {
            variant_index: first.variant_index,
            deck: first.deck,
            evaluation: first.evaluation.clone(),
        };
        let third = StageOneFinalist {
            variant_index: first.variant_index,
            deck: first.deck,
            evaluation: first.evaluation.clone(),
        };
        stage.finalists = vec![first, second, third];
        let env = env_for(&app);
        let provider = claude_provider();
        let first_cards: Vec<u32> = stage.finalists[0]
            .deck
            .iter()
            .take(5)
            .flatten()
            .copied()
            .collect();
        let friend = stage.finalists[0].deck[5].expect("friend slot");
        let mut broken_cards = first_cards.clone();
        broken_cards[0] = 999_999_999;
        let valid_set = |title: &str| {
            json!({
                "title": title,
                "cards": first_cards.clone(),
                "friend": friend,
                "synergy_verdict": "verdict",
                "strengths": ["strength"],
                "warnings": [],
            })
        };
        let reply = json!({
            "sets": [
                valid_set("Set one"),
                {
                    "title": "Broken set",
                    "cards": broken_cards,
                    "friend": friend,
                },
                valid_set("Set three"),
            ]
        })
        .to_string();
        let verified = parse_and_verify_ai_decks(&reply, &env, &stage, false)
            .expect("set 1 and set 3 should verify despite the broken middle set");
        assert_eq!(verified.len(), 3);
        assert!(verified[0].is_some());
        assert!(verified[1].is_none());
        assert!(verified[2].is_some());
        let base_sets = build_stage_sets(&env, &stage, uma_id);
        let merged = apply_ai_reply(&env, &stage, base_sets, &reply, &provider, false);
        assert_eq!(merged.len(), 3);
        assert!(merged[0].engine.is_ai());
        assert!(merged[0].ai_notice.is_none());
        assert_eq!(merged[1].engine, DeckAnalysisEngine::LocalDeep);
        assert!(merged[1].ai_notice.is_none());
        assert!(merged[2].engine.is_ai());
        assert!(merged[2].ai_notice.is_none());
    }

    #[test]
    fn compact_dossier_is_small_and_covers_every_variant_pool() {
        let app = test_app();
        let _guard = RestoreLang(crate::lang::current());
        let mut stage = stage_for(&app, 100601, 3, false);
        assert!(
            stage.variants.len() >= 3,
            "fixture should prepare three variants"
        );
        while stage.finalists.len() < 3 {
            let last = stage.finalists.last().expect("at least one finalist");
            let extra = StageOneFinalist {
                variant_index: last.variant_index,
                deck: last.deck,
                evaluation: last.evaluation.clone(),
            };
            stage.finalists.push(extra);
        }
        for (index, finalist) in stage.finalists.iter_mut().take(3).enumerate() {
            finalist.variant_index = index;
        }
        let env = env_for(&app);
        let dossier = build_ai_dossier(&env, &stage);
        let (_, user) = build_ai_deck_prompt(&dossier, crate::lang::current(), None);
        assert!(
            user.len() < 25_000,
            "compact dossier grew to {} bytes",
            user.len()
        );
        let owned = dossier["owned_cards"].as_array().expect("owned cards");
        let friends = dossier["friend_cards"].as_array().expect("friend cards");
        assert!(owned.len() <= AI_DOSSIER_OWN_CARDS);
        assert!(friends.len() <= AI_DOSSIER_FRIEND_CARDS);
        assert!(owned.iter().all(|card| {
            card["effects"].as_object().is_some_and(|effects| {
                effects.values().all(|value| match value {
                    Value::Number(number) => number
                        .as_f64()
                        .is_some_and(|number| number.abs() >= 0.05),
                    _ => true,
                })
            })
        }));

        let union_own: HashSet<u32> = dossier_card_picks(&stage, false, usize::MAX)
            .into_iter()
            .map(|(_, id)| id)
            .collect();
        let union_friend: HashSet<u32> = dossier_card_picks(&stage, true, usize::MAX)
            .into_iter()
            .map(|(_, id)| id)
            .collect();
        let (mut exposed_own, exposed_friend) = dossier_exposed_sets(&stage);
        assert_eq!(exposed_own.len(), owned.len());
        assert_eq!(exposed_friend.len(), friends.len());
        for finalist in &stage.finalists {
            let vc = &stage.variants[finalist.variant_index].vc;
            assert!(vc.pool.own.iter().any(|id| union_own.contains(id)));
            assert!(vc.pool.friend.iter().any(|id| union_friend.contains(id)));
        }

        let vc = &stage.variants[stage.finalists[0].variant_index].vc;
        let require_owned = require_owned_cards(&env, vc, false);
        let extra = app
            .roster
            .cards
            .iter()
            .map(|card| card.id)
            .find(|id| {
                app.kb.cards.get(id).is_some()
                    && !vc.pool.own.contains(id)
                    && vc.ctx.owned.contains_key(id)
                    && vc
                        .trainee_name
                        .as_deref()
                        != app.kb.cards.get(id).map(|info| info.uma.as_str())
                    && (!require_owned || recommend::owned_card_in(&app.roster, *id).is_some())
            })
            .expect("an owned card outside the variant shortlist");
        exposed_own.insert(extra);
        let mut seen_chars = HashSet::new();
        let mut seen_ids = HashSet::new();
        validate_ai_card(
            &env,
            vc,
            &exposed_own,
            &exposed_friend,
            extra,
            false,
            require_owned,
            &mut seen_chars,
            &mut seen_ids,
        )
        .expect("an exposed card outside the shortlist must still validate when legal");
    }

    fn set_has_required_core(app: &App, scenario: &str, set: &RecommendedDeckSet) -> bool {
        let Some((sc, _)) = app.kb.resolve_scenario_spec(scenario) else {
            return false;
        };
        set.cards
            .iter()
            .chain(set.friend.iter())
            .any(|slot| {
                slot.is_scenario_core
                    && app.kb.cards.get(&slot.id).is_some_and(|info| {
                        sc.is_required_core_support(&info.uma, &info.kind)
                    })
            })
    }

    #[test]
    fn grand_concert_reserves_light_hello_owned_or_borrow() {
        let mut app = test_app();
        let (sc, _) = app
            .kb
            .resolve_scenario_spec("Grand Concert")
            .expect("Grand Concert scenario");
        // Without Light Hello owned, it should be reserved via Friend Borrow.
        app.roster.cards.retain(|card| {
            app.kb
                .cards
                .get(&card.id)
                .is_none_or(|info| !sc.is_required_core_support(&info.uma, &info.kind))
        });
        let sets_unowned = recommend_decks_deterministic(
            &env_for(&app),
            100601,
            None,
            None,
            None,
            Some("Grand Concert"),
            1,
            false,
        );
        let set_unowned = sets_unowned.first().expect("unowned set");
        assert!(
            set_unowned
                .friend
                .as_ref()
                .is_some_and(|slot| slot.is_scenario_core),
            "expected unowned Grand Concert core card in Friend Borrow slot"
        );
        assert!(set_has_required_core(&app, "Grand Concert", set_unowned));

        // With the core SSR owned at MLB, the deck must still reserve it (Own or Friend).
        let core_info = app
            .kb
            .cards
            .values()
            .find(|info| {
                info.rarity == "SSR"
                    && info.released(&crate::ui_util::today())
                    && sc.is_required_core_support(&info.uma, &info.kind)
            })
            .cloned()
            .expect("Grand Concert core SSR");
        app.roster.cards.push(crate::data::SupportCard {
            id: core_info.id,
            title: core_info.title.clone(),
            uma: core_info.uma.clone(),
            card_type: crate::data::CardType::parse(&core_info.kind)
                .unwrap_or(crate::data::CardType::Pal),
            rarity: crate::data::Rarity::SSR,
            lb: 4,
            level: 50,
            notes: String::new(),
            url: String::new(),
        });
        let sets_owned = recommend_decks_deterministic(
            &env_for(&app),
            100601,
            None,
            None,
            None,
            Some("Grand Concert"),
            1,
            false,
        );
        let set_owned = sets_owned.first().expect("owned set");
        assert!(
            set_has_required_core(&app, "Grand Concert", set_owned),
            "expected Grand Concert core card reserved when owned at MLB"
        );
    }

    #[test]
    fn grandmasters_reserves_three_goddesses_group_card() {
        let app = test_app();
        let sets = recommend_decks_deterministic(
            &env_for(&app),
            100601,
            None,
            None,
            None,
            Some("Grandmasters"),
            1,
            false,
        );
        let set = sets.first().expect("Grandmasters set");
        assert!(
            set_has_required_core(&app, "Grandmasters", set),
            "expected Grandmasters mandatory Group core card"
        );
    }

    #[test]
    fn unity_cup_reserves_riko_kashimoto() {
        let app = test_app();
        let sets = recommend_decks_deterministic(
            &env_for(&app),
            100601,
            None,
            None,
            None,
            Some("Unity Cup"),
            1,
            false,
        );
        let set = sets.first().expect("Unity Cup set");
        assert!(
            set_has_required_core(&app, "Unity Cup", set),
            "expected Unity Cup mandatory Pal core card"
        );
    }

    #[test]
    fn trackblazer_reserves_no_mandatory_core_slot() {
        let app = test_app();
        let sets = recommend_decks_deterministic(
            &env_for(&app),
            100601,
            None,
            None,
            None,
            Some("Trackblazer"),
            1,
            false,
        );
        let set = sets.first().expect("Trackblazer set");
        assert!(
            set.cards
                .iter()
                .chain(set.friend.iter())
                .all(|slot| !slot.is_scenario_core),
            "Trackblazer should not mark any mandatory scenario core card"
        );
    }

    #[test]
    fn recommend_plan_deep_never_overwrites_all_locked_slots_missing_core() {
        let app = test_app();
        let (sc, _) = app
            .kb
            .resolve_scenario_spec("Grand Concert")
            .expect("Grand Concert scenario");
        let trainee_name = app.kb.umas.get(&100601).map(|u| u.name.as_str());
        let mut seen_chars = HashSet::new();
        let mut non_core: Vec<u32> = Vec::new();
        for card in &app.roster.cards {
            let Some(info) = app.kb.cards.get(&card.id) else {
                continue;
            };
            if Some(info.uma.as_str()) == trainee_name
                || sc.is_required_core_support(&info.uma, &info.kind)
                || !seen_chars.insert(info.uma.clone())
            {
                continue;
            }
            non_core.push(card.id);
            if non_core.len() == 5 {
                break;
            }
        }
        assert_eq!(non_core.len(), 5, "need 5 non-core owned cards");
        let friend_id = app
            .kb
            .cards
            .values()
            .find(|info| {
                info.rarity == "SSR"
                    && info.released(&crate::ui_util::today())
                    && Some(info.uma.as_str()) != trainee_name
                    && !sc.is_required_core_support(&info.uma, &info.kind)
                    && !seen_chars.contains(&info.uma)
            })
            .map(|info| info.id)
            .expect("non-core friend SSR");
        let mut plan = Plan::default();
        plan.trainee = Some(100601);
        plan.scenario = "Grand Concert".into();
        for (slot, id) in non_core.iter().enumerate() {
            plan.deck[slot] = Some(*id);
        }
        plan.friend = Some(friend_id);
        let set = recommend_plan_deep(
            &env_for(&app),
            &plan,
            [true; 6],
            AnalysisDepth::Fast,
            None,
            None,
            None,
        )
        .expect("all-locked deck evaluation");
        let out_own: Vec<u32> = set.cards.iter().map(|slot| slot.id).collect();
        assert_eq!(out_own, non_core);
        assert_eq!(set.friend.as_ref().map(|slot| slot.id), Some(friend_id));
        assert!(
            set.warnings
                .iter()
                .any(|w| w.contains("Grand Concert") && w.contains("core")),
            "expected missing mandatory core warning, got {:?}",
            set.warnings
        );
    }

    #[test]
    fn reevaluate_deck_set_with_lb_honors_slot_override_without_mutating_roster() {
        let app = test_app();
        let uma_id = *app.kb.umas.keys().next().expect("at least one uma");
        let cards: Vec<u32> = app
            .kb
            .cards
            .values()
            .filter(|c| c.rarity == "SSR")
            .take(6)
            .map(|c| c.id)
            .collect();
        assert_eq!(cards.len(), 6);
        let roster_before = app.roster.cards.clone();
        let base_set = crate::agent::DeckSetVisual {
            title: "Test".into(),
            uma_id,
            cards: cards[..5]
                .iter()
                .map(|&id| crate::agent::DeckSlotVisual {
                    id,
                    lb: 4,
                    level: 50,
                    owned: false,
                    ..Default::default()
                })
                .collect(),
            friend: Some(crate::agent::DeckSlotVisual {
                id: cards[5],
                lb: 4,
                level: 50,
                owned: false,
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut overrides = HashMap::new();
        overrides.insert((0, cards[0]), 0u8);
        overrides.insert((5, cards[5]), 1u8);
        let updated = reevaluate_deck_set_with_lb(
            &env_for(&app),
            &base_set,
            recommend::DeckLbOptions {
                friend_lb: 2,
                unowned_lb: 3,
            },
            &overrides,
        )
        .expect("reevaluated set");
        assert_eq!(updated.cards[0].lb, 0);
        assert_eq!(updated.cards[0].level, 30);
        assert_eq!(updated.friend.as_ref().map(|f| (f.lb, f.level)), Some((1, 35)));
        assert_eq!(app.roster.cards.len(), roster_before.len());
    }

    #[test]
    fn refine_dossier_includes_user_mentioned_cards() {
        let app = test_app();
        let kb = &app.kb;
        let sample = kb
            .cards
            .values()
            .find(|c| c.rarity == "SSR" && !c.title.is_empty())
            .expect("at least one SSR card");
        let prompt = format!("Please swap in {} ({}) for more Stamina", sample.uma, sample.id);
        let matched = match_cards_in_prompt(kb, &prompt, None, REFINE_PROMPT_MATCH_CAP);
        assert!(
            matched.contains(&sample.id),
            "expected prompt-matched card {} in {:?}",
            sample.id,
            matched
        );
        // Trainee's own character cards must never be matched as deck candidates.
        let excluded = match_cards_in_prompt(kb, &prompt, Some(&sample.uma), REFINE_PROMPT_MATCH_CAP);
        assert!(
            !excluded.contains(&sample.id),
            "trainee's own character card must be excluded from prompt matches"
        );
    }

    #[test]
    fn refine_decks_honors_user_override_with_warning_and_blocks_illegal_duplicates() {
        let app = test_app();
        let env = env_for(&app);
        let kb = &app.kb;
        let today = crate::ui_util::today();
        let uma_id = *kb.umas.keys().next().expect("at least one uma");
        let trainee_name = kb.umas.get(&uma_id).map(|u| u.name.clone());
        let mut seen_chars = HashSet::new();
        let mut picks = Vec::new();
        for card in kb.cards.values() {
            if card.rarity != "SSR" || !card.released(&today) {
                continue;
            }
            if trainee_name.as_deref() == Some(card.uma.as_str()) {
                continue;
            }
            // Prefer non-core cards so missing scenario core triggers the override warning.
            if card.uma.contains("Light Hello") || card.uma.contains("Riko") {
                continue;
            }
            if seen_chars.insert(card.uma.clone()) {
                picks.push(card.id);
            }
            if picks.len() == 6 {
                break;
            }
        }
        assert_eq!(picks.len(), 6);
        let req = DeckRefineRequest {
            uma_id,
            style: Style::Pace,
            surface: Surface::Turf,
            distance: Distance::Medium,
            scenario: "Grand Concert".into(),
            owned_only_slots: true,
            friend_lb: 4,
            unowned_lb: 4,
            lb_overrides: HashMap::new(),
            current_sets: Vec::new(),
            history: Vec::new(),
            user_prompt: "Test explicit override".into(),
            ai: DeckAiOptions::default(),
        };
        let mut plan = Plan::default();
        plan.trainee = Some(uma_id);
        plan.style = req.style;
        plan.surface = req.surface;
        plan.distance = req.distance;
        plan.scenario = req.scenario.clone();
        let scenario_name = plan_scenario_name_for_kb(kb, &plan);
        let mut ctx = recommend::rank_context_in_with_lb(&env, &plan, true, None, 4);
        let target = [1200.0, 800.0, 1000.0, 600.0, 900.0];
        ctx.target = target;
        ctx.weights = recommend::weights_for(&plan);
        let scenario_weights = scenario_weights(&ctx, ctx.scenario.as_ref());
        let scenario_cores = resolve_scenario_core_slots(
            kb,
            &ctx,
            env.roster,
            ctx.scenario.as_ref(),
            trainee_name.as_deref(),
            recommend::DeckLbOptions::default(),
        );
        let names = career::effect_names(kb);
        let gains: HashMap<u32, SkillGain> = HashMap::new();
        let course = env
            .sim_data
            .and_then(|d| representative_course(kb, d, req.surface, req.distance));
        let ok_reply = serde_json::json!({
            "assistant_reply": "Swapped as requested.",
            "sets": [{
                "title": "Override Test",
                "cards": &picks[..5],
                "friend": picks[5],
                "slot_reasons": {},
                "synergy_verdict": "Override synergy",
                "strengths": ["Custom fit"],
                "warnings": []
            }]
        })
        .to_string();
        let (_reply, sets, changed) = parse_verify_resim_refined_sets(
            &ok_reply,
            &env,
            &req,
            &plan,
            &mut ctx,
            &names,
            &scenario_name,
            &scenario_cores,
            DeckGoalInference {
                surface: req.surface,
                distance: req.distance,
                style: req.style,
            },
            target,
            &gains,
            course.as_ref(),
            scenario_weights,
            trainee_name.as_deref(),
            recommend::DeckLbOptions::default(),
            "Google Gemini",
            "gemini-helium",
        )
        .expect("override set should be kept with warning");
        assert!(changed);
        assert_eq!(sets.len(), 1);
        assert!(
            sets[0].warnings.iter().any(|w| w.starts_with('⚠')),
            "expected override ⚠ warning, got {:?}",
            sets[0].warnings
        );

        let dup_reply = serde_json::json!({
            "assistant_reply": "Bad duplicate.",
            "sets": [{
                "title": "Illegal Dup",
                "cards": [picks[0], picks[0], picks[1], picks[2], picks[3]],
                "friend": picks[5],
                "slot_reasons": {}
            }]
        })
        .to_string();
        let err = parse_verify_resim_refined_sets(
            &dup_reply,
            &env,
            &req,
            &plan,
            &mut ctx,
            &names,
            &scenario_name,
            &scenario_cores,
            DeckGoalInference {
                surface: req.surface,
                distance: req.distance,
                style: req.style,
            },
            target,
            &gains,
            course.as_ref(),
            scenario_weights,
            trainee_name.as_deref(),
            recommend::DeckLbOptions::default(),
            "Google Gemini",
            "gemini-helium",
        )
        .unwrap_err();
        assert!(
            err.to_lowercase().contains("repeated") || err.to_lowercase().contains("duplicate"),
            "expected duplicate card error, got: {err}"
        );
    }
}
