//! Recommendations for the planner: support cards, trainee and skills for the plan's goal.
//!
//! Cards: each candidate is scored by what it adds to a simulated career in the plan's scenario
//! (`career.rs`: stats toward the target, skill points, scenario link), plus the value of the
//! skills it can teach on the target course, style and conditions. That skill value comes from
//! the race simulator's skill chart when it has run for this goal, otherwise from whether the
//! skill's conditions fit the target. Everything converts to stat points: a length (2.5 m) is
//! worth what +Speed would buy on this course in the simulator. These are suggestions built on
//! the assumptions listed in knowledge/scenarios.json, not a solved optimum.
//!
//! Skills: a knapsack over the plan's skill candidates, maximising simulated lengths gained within
//! the skill points the career simulation expects, with hint discounts.
//!
//! Both put the community meta sheet's picks for the plan's Champions Meeting and style first
//! (`meta.rs`); the simulation orders everything else.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use crate::App;
use crate::career::{
    self, CardStats, CareerInput, CareerResult, Common, Scenario, card_stats, effect_names,
    hint_discount,
};
use crate::data::{Rarity, Roster};
use crate::knowledge::{Distance, Knowledge, Style, Surface, UmaInfo, grade_rank};
use crate::tab_planner::{Fit, Plan};

#[derive(Clone, Debug)]
pub(crate) struct CardPick {
    pub id: u32,
    pub score: f32,
    /// How strongly the meta sheet backs it for this plan (0 = not at all); ranks before `score`.
    pub meta: f32,
    pub reason: String,
}

/// The goal inferred from one trainee's aptitudes when the user names no style, surface or distance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeckGoalInference {
    pub surface: Surface,
    pub distance: Distance,
    pub style: Style,
}

impl DeckGoalInference {
    pub(crate) fn into_tuple(self) -> (Surface, Distance, Style) {
        (self.surface, self.distance, self.style)
    }
}

/// One card slot of a recommended set: owned cards at their real level, or a Global pick at MLB.
#[derive(Clone, Debug)]
pub(crate) struct DeckSlotCard {
    pub id: u32,
    pub lb: u8,
    pub level: u8,
    pub owned: bool,
    pub role_reason: String,
    pub stat_summary: String,
    pub skill_summary: String,
    pub card_score: Option<f32>,
    pub is_scenario_core: bool,
}

/// A complete 5 own cards + 1 Friend Borrow deck set for one trainee and goal.
#[derive(Clone, Debug)]
pub(crate) struct RecommendedDeckSet {
    pub title: String,
    pub uma_id: u32,
    pub style: Style,
    pub surface: Surface,
    pub distance: Distance,
    pub scenario: String,
    pub inferred_goal: bool,
    pub cards: Vec<DeckSlotCard>,
    pub friend: Option<DeckSlotCard>,
    pub expected_stats: Option<[f64; 5]>,
    pub expected_sp: Option<f64>,
    pub claim_basis: String,
    pub deck_score: Option<f32>,
    pub synergy_verdict: String,
    pub strengths: Vec<String>,
    pub warnings: Vec<String>,
    pub top_skills: Vec<String>,
    pub engine: crate::deck_advisor::DeckAnalysisEngine,
    pub ai_notice: Option<String>,
}

/// Stat points a length is worth when nothing better is known (≈ +60 Speed per length).
const DEFAULT_STATS_PER_LENGTH: f64 = 60.0;
/// Stat points a skill point is worth when nothing better is known.
const DEFAULT_SP_VALUE: f64 = 0.2;
/// Career runs per candidate. Candidates share random numbers, so differences are stable.
const RUNS: usize = 32;

/// Everything the card ranking needs, copied out of the app so it can run anywhere.
#[derive(Clone)]
pub(crate) struct RankContext {
    pub scenario: Option<Scenario>,
    pub common: Option<Common>,
    pub weights: [f64; 5],
    pub target: [f64; 5],
    pub growth: [f64; 5],
    pub base: [f64; 5],
    pub objectives: Vec<(usize, String)>,
    pub uma_events: Vec<career::Gain>,
    pub trainee: Option<String>,
    pub trainee_skills: HashSet<u32>,
    /// Card stats at the level each would be used at: owned cards, and the friend pool.
    pub owned: HashMap<u32, CardStats>,
    pub friend: HashMap<u32, CardStats>,
    pub kinds: HashMap<u32, String>,
    pub card_skills: HashMap<u32, (Vec<u32>, Vec<u32>)>,
    /// Lengths each skill gains on the target (simulated or estimated).
    pub skill_lengths: HashMap<u32, f64>,
    pub simulated: bool,
    pub stats_per_length: f64,
    pub sp_value: f64,
    pub link_gold: HashMap<String, u32>,
    pub skill_names: HashMap<u32, String>,
    /// What the meta sheet recommends for the plan's CM and style.
    pub meta: crate::meta::CardMeta,
}

impl RankContext {
    pub(crate) fn stats(&self, id: u32, friend: bool) -> Option<&CardStats> {
        if friend {
            self.friend.get(&id)
        } else {
            self.owned.get(&id)
        }
    }

    fn career(&self, deck: &[&CardStats]) -> Option<CareerResult> {
        self.career_with(deck, RUNS, 7.0)
    }

    pub(crate) fn career_with(
        &self,
        deck: &[&CardStats],
        runs: usize,
        seed: f64,
    ) -> Option<CareerResult> {
        let (common, scenario) = (self.common.as_ref()?, self.scenario.as_ref()?);
        Some(career::simulate(&CareerInput {
            common,
            scenario,
            growth: self.growth,
            base_stats: self.base,
            deck: deck.iter().map(|c| (*c).clone()).collect(),
            weights: self.weights,
            target: self.target,
            objectives: self.objectives.clone(),
            uma_events: self.uma_events.clone(),
            runs,
            seed,
        }))
    }
}

/// Default stat weights when the plan has no target stats: by distance, nudged by style.
fn default_weights(distance: Distance, surface: Surface, style: Style) -> [f64; 5] {
    let stamina = match distance {
        Distance::Sprint => 0.35,
        Distance::Mile => 0.5,
        Distance::Medium => 0.75,
        Distance::Long => 0.95,
    };
    let power = match distance {
        Distance::Sprint => 0.85,
        Distance::Mile => 0.8,
        Distance::Medium => 0.65,
        Distance::Long => 0.55,
    } + if surface == Surface::Dirt { 0.1 } else { 0.0 }
        + if matches!(style, Style::Late | Style::End) {
            0.1
        } else {
            0.0
        };
    let wit = 0.7 + if style == Style::Front { 0.1 } else { 0.0 };
    [1.0, stamina, power, 0.45, wit]
}

impl App {
    /// The plan's stat priorities: its target stats, else defaults for its distance and style.
    pub(crate) fn plan_weights(&self) -> [f64; 5] {
        self.plan_weights_for(&self.planner.plan)
    }

    pub(crate) fn plan_weights_for(&self, p: &Plan) -> [f64; 5] {
        weights_for(p)
    }

    /// The plan's scenario rules, if knowledge/scenarios.json has them. Unmodeled scenarios get a
    /// model copied from the latest Global scenario so simulation stays enabled.
    pub(crate) fn plan_scenario(&self) -> Option<Scenario> {
        self.plan_scenario_for(&self.planner.plan)
    }

    pub(crate) fn plan_scenario_for(&self, p: &Plan) -> Option<Scenario> {
        self.kb
            .resolve_scenario_spec(&self.plan_scenario_name_for(p))
            .map(|(scenario, _)| scenario)
    }

    /// Lengths a skill gains for this plan: simulated if the skill chart ran for it, else an
    /// estimate from how its conditions fit (gold 0.6 L, white 0.25 L if it fits; less if generic).
    pub(crate) fn skill_lengths(&self, id: u32) -> (f64, bool) {
        let key = self.plan_key();
        self.skill_lengths_with_key(&self.planner.plan, key, id)
    }

    fn skill_lengths_with_key(&self, p: &Plan, key: u64, id: u32) -> (f64, bool) {
        skill_lengths_in(
            &self.kb,
            self.sim_data.as_deref(),
            p,
            id,
            self.planner.current_skill_values(key),
        )
    }

    /// Whether a skill's conditions can be met on the plan's course and conditions, by the
    /// simulator's condition engine. `None` when the plan has no course or the simulator lacks the skill.
    pub(crate) fn can_activate_on_plan(&self, id: u32) -> Option<bool> {
        let key = self.plan_key();
        {
            let cache = self.planner.activation_cache.borrow();
            if cache.0 == key
                && let Some(v) = cache.1.get(&id)
            {
                return *v;
            }
        }
        let result = self.can_activate_for_plan(&self.planner.plan, id);
        let mut cache = self.planner.activation_cache.borrow_mut();
        if cache.0 != key {
            *cache = (key, HashMap::new());
        }
        cache.1.insert(id, result);
        result
    }

    fn can_activate_for_plan(&self, p: &Plan, id: u32) -> Option<bool> {
        can_activate_in(&self.kb, self.sim_data.as_deref(), p, id)
    }

    pub(crate) fn rank_context(&self) -> RankContext {
        self.rank_context_for_plan(&self.planner.plan, false)
    }

    fn rank_context_for_plan(&self, p: &Plan, include_unowned: bool) -> RankContext {
        let key = self.plan_key_for(p);
        let env = RecommendEnv {
            kb: &self.kb,
            roster: &self.roster,
            sim_data: self.sim_data.as_deref(),
        };
        rank_context_in(
            &env,
            p,
            include_unowned,
            self.planner.current_skill_values(key),
        )
    }

    fn deck6(&self) -> [Option<u32>; 6] {
        let p = &self.planner.plan;
        [
            p.deck[0], p.deck[1], p.deck[2], p.deck[3], p.deck[4], p.friend,
        ]
    }

    fn rank_cache_key(&self) -> RankKey {
        (self.plan_key(), self.rank_key(), self.deck6())
    }

    /// Ranked candidates for one deck slot (0..=4 owned, 5 friend), given the rest of the deck.
    /// Computes it now if no cached ranking matches; the UI uses `slot_candidates_ready` instead.
    #[cfg(test)]
    pub(crate) fn slot_candidates(&self, slot: usize) -> Vec<CardPick> {
        let key = self.rank_cache_key();
        if let Some(picks) = self.planner.rank_cache.borrow().get(key, slot) {
            return picks.clone();
        }
        let picks = rank_slot(&self.rank_context(), &key.2, slot);
        self.planner
            .rank_cache
            .borrow_mut()
            .insert(key, slot, picks.clone());
        picks
    }

    /// The slot's ranking if it's ready; otherwise starts ranking every slot in the background
    /// (this slot first) and returns None. The UI stays responsive while it runs.
    pub(crate) fn slot_candidates_ready(
        &self,
        slot: usize,
        ctx: &eframe::egui::Context,
    ) -> Option<Vec<CardPick>> {
        let key = self.rank_cache_key();
        let mut cache = self.planner.rank_cache.borrow_mut();
        cache.drain(key);
        if let Some(picks) = cache.get(key, slot) {
            return Some(picks.clone());
        }
        if !cache.running(key) {
            let rank = self.rank_context();
            cache.start(key, slot, rank, ctx.clone());
        }
        None
    }

    /// Whether a background ranking is still running for the current deck.
    pub(crate) fn ranking_busy(&self) -> bool {
        let key = self.rank_cache_key();
        let mut cache = self.planner.rank_cache.borrow_mut();
        cache.drain(key);
        cache.running(key)
    }

    /// Hash of what card values depend on besides the plan key: scenario, deck LBs, friend LB.
    fn rank_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.plan_scenario_name().hash(&mut h);
        self.planner.plan.friend_lb.hash(&mut h);
        for c in &self.roster.cards {
            (c.id, c.lb, c.level).hash(&mut h);
        }
        self.planner
            .current_skill_values(self.plan_key())
            .map(|v| v.rows.len())
            .hash(&mut h);
        h.finish()
    }

    /// Score and reason for one card in the current deck, from the slot ranking. `Err(())` while
    /// the ranking is still running in the background.
    pub(crate) fn card_value(
        &self,
        id: u32,
        ctx: &eframe::egui::Context,
    ) -> Result<Option<(f32, String)>, ()> {
        let p = &self.planner.plan;
        let Some(slot) = (if p.friend == Some(id) {
            Some(5)
        } else {
            p.deck.iter().position(|d| *d == Some(id))
        }) else {
            return Ok(None);
        };
        let picks = self.slot_candidates_ready(slot, ctx).ok_or(())?;
        Ok(picks
            .into_iter()
            .find(|c| c.id == id)
            .map(|c| (c.score, c.reason)))
    }

    /// Fill the deck's empty slots (or all of them) with the best candidates, then refine the
    /// resulting 6-card deck with a fast 1-opt whole-deck swap search. Slots the user already
    /// filled stay locked unless `replace_all` is set. Returns the cards it put in.
    pub(crate) fn recommend_deck(&mut self, replace_all: bool) -> Vec<CardPick> {
        let mut plan = self.planner.plan.clone();
        if replace_all {
            plan.deck = [None; 5];
            plan.friend = None;
        }
        let deck = [
            plan.deck[0],
            plan.deck[1],
            plan.deck[2],
            plan.deck[3],
            plan.deck[4],
            plan.friend,
        ];
        let report_slots: [bool; 6] =
            std::array::from_fn(|i| replace_all || deck[i].is_none());
        let locked: [bool; 6] = std::array::from_fn(|i| !report_slots[i]);
        let env = RecommendEnv {
            kb: &self.kb,
            roster: &self.roster,
            sim_data: self.sim_data.as_deref(),
        };
        let (final_deck, picks) =
            crate::deck_advisor::fill_and_refine_fast(&env, &plan, deck, locked);
        let plan = &mut self.planner.plan;
        plan.deck = [
            final_deck[0],
            final_deck[1],
            final_deck[2],
            final_deck[3],
            final_deck[4],
        ];
        if plan.friend.is_none() && final_deck[5].is_some() {
            plan.friend_lb = 4;
        }
        plan.friend = final_deck[5];
        picks
            .into_iter()
            .enumerate()
            .filter_map(|(slot, pick)| (report_slots[slot]).then_some(pick).flatten())
            .collect()
    }

    /// Recommend 1–3 distinct 5 own cards + 1 Friend Borrow decks for any Global trainee, owned
    /// or not. Missing style, surface or distance are inferred from her aptitudes. Pure: the
    /// working plan is never changed.
    #[cfg(test)]
    pub(crate) fn suggest_decks_for_uma(
        &self,
        uma_id: u32,
        style: Option<Style>,
        surface: Option<Surface>,
        distance: Option<Distance>,
        scenario: Option<&str>,
        count: usize,
        owned_only_slots: bool,
    ) -> Vec<RecommendedDeckSet> {
        let env = RecommendEnv {
            kb: &self.kb,
            roster: &self.roster,
            sim_data: self.sim_data.as_deref(),
        };
        suggest_decks_in(
            &env,
            uma_id,
            style,
            surface,
            distance,
            scenario,
            count,
            owned_only_slots,
        )
    }

    /// Saved parents from account/parents.md, one line each: "Uma — blue · pink · green".
    pub(crate) fn saved_parents(&self) -> Vec<String> {
        let Some(root) = &self.root else {
            return Vec::new();
        };
        let text =
            std::fs::read_to_string(root.join("account").join("parents.md")).unwrap_or_default();
        let Some(table) = crate::data::tables(&text).into_iter().next() else {
            return Vec::new();
        };
        let col = |prefix: &str| table.headers.iter().position(|h| h.starts_with(prefix));
        let (uma, blue, pink, green) = (col("Uma"), col("Blue"), col("Pink"), col("Green"));
        let cell = |row: &[String], i: Option<usize>| {
            i.and_then(|i| row.get(i))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        table
            .rows
            .iter()
            .filter_map(|row| {
                let name = cell(row, uma)?;
                let sparks: Vec<String> = [blue, pink, green]
                    .into_iter()
                    .filter_map(|i| cell(row, i))
                    .collect();
                Some(if sparks.is_empty() {
                    name
                } else {
                    format!("{name} — {}", sparks.join(" · "))
                })
            })
            .collect()
    }

    /// The trainee's aptitudes for the goal that are below A: pink sparks from parents raise them.
    pub(crate) fn pink_sparks_wanted(&self) -> Vec<String> {
        let p = &self.planner.plan;
        let Some(info) = p.trainee.and_then(|t| self.kb.umas.get(&t)) else {
            return Vec::new();
        };
        let a = &info.aptitude;
        [
            (p.distance.label(), a.distance(p.distance)),
            (p.surface.label(), a.surface(p.surface)),
            (p.style.label(), a.style(p.style)),
        ]
        .into_iter()
        .filter(|(_, g)| grade_rank(g) < 7)
        .map(|(label, g)| format!("{label} (now {g})"))
        .collect()
    }

    /// Owned umas the meta sheet recommends for the plan's CM and style (in its order), then the
    /// rest ranked by aptitude fit for the goal, stars and potential.
    pub(crate) fn trainee_candidates(&self) -> Vec<u32> {
        let p = &self.planner.plan;
        let meta = self.plan_meta_trainees();
        let mut ids: Vec<(u32, u32)> = self
            .roster
            .umas
            .iter()
            .filter_map(|u| {
                let a = &self.kb.umas.get(&u.id)?.aptitude;
                let fit = u32::from(grade_rank(a.distance(p.distance))) * 3
                    + u32::from(grade_rank(a.surface(p.surface))) * 3
                    + u32::from(grade_rank(a.style(p.style))) * 2;
                let sheet = meta
                    .iter()
                    .position(|m| *m == u.id)
                    .map_or(0, |i| (20 - i.min(19) as u32) * 100_000);
                Some((
                    u.id,
                    sheet + fit * 100 + u32::from(u.stars) * 10 + u32::from(u.potential),
                ))
            })
            .collect();
        ids.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        ids.into_iter().map(|(id, _)| id).collect()
    }

    /// The career simulation of the current plan (deck as chosen), cached.
    pub(crate) fn plan_career(&self) -> Option<CareerResult> {
        let key = (
            self.plan_key(),
            self.rank_key(),
            self.planner.plan.deck,
            self.planner.plan.friend,
        );
        if let Some((k, r)) = self.planner.career_cache.borrow().as_ref()
            && *k == key
        {
            return Some(r.clone());
        }
        let ctx = self.rank_context();
        let p = &self.planner.plan;
        let mut deck: Vec<&CardStats> = p
            .deck
            .iter()
            .flatten()
            .filter_map(|id| ctx.owned.get(id))
            .collect();
        if let Some(f) = p.friend.and_then(|id| ctx.friend.get(&id)) {
            deck.push(f);
        }
        let (common, scenario) = (ctx.common.as_ref()?, ctx.scenario.as_ref()?);
        let r = career::simulate(&CareerInput {
            common,
            scenario,
            growth: ctx.growth,
            base_stats: ctx.base,
            deck: deck.into_iter().cloned().collect(),
            weights: ctx.weights,
            target: ctx.target,
            objectives: ctx.objectives.clone(),
            uma_events: ctx.uma_events.clone(),
            runs: 400,
            seed: 11.0,
        });
        *self.planner.career_cache.borrow_mut() = Some((key, r.clone()));
        Some(r)
    }

    /// The SP available for skills: the plan's own budget if set, else the career estimate.
    pub(crate) fn sp_budget(&self) -> Option<f64> {
        self.planner
            .plan
            .sp_budget
            .map(f64::from)
            .or_else(|| self.plan_career().map(|c| c.sp_mean))
    }

    /// A skill's cost after the hints this deck is expected to give, including the lower version
    /// a gold or ◎ skill needs if the plan doesn't already have it.
    pub(crate) fn skill_cost(&self, id: u32, career: Option<&CareerResult>) -> f64 {
        self.own_price(id, career)
            + self
                .lower_version(id)
                .map_or(0.0, |l| self.own_price(l, career))
    }

    /// One skill's price, without the lower version: base SP less the hint discount (the shop's
    /// hint level in skill shop mode, else the level this deck is expected to give), less 10% of
    /// the base with Fast Learner (uma.guide glossary: "10% of its base cost").
    pub(crate) fn own_price(&self, id: u32, career: Option<&CareerResult>) -> f64 {
        let p = &self.planner.plan;
        let sp = self.kb.skills.get(&id).map_or(0.0, |s| f64::from(s.sp));
        let lv = if p.shop.on {
            p.shop.offered.get(&id).map_or(0.0, |l| f64::from(*l))
        } else {
            career
                .and_then(|c| c.hint_levels.get(&id))
                .copied()
                .unwrap_or(0.0)
        };
        let fast = if p.fast_learner { 0.1 } else { 0.0 };
        sp * (1.0 - hint_discount(lv) - fast).max(0.0)
    }

    /// The ○/white skill a ◎/gold skill upgrades (same group, the id ending in 2 for one ending in 1).
    pub(crate) fn lower_version(&self, id: u32) -> Option<u32> {
        if id % 10 != 1 || id >= 1_000_000 {
            return None;
        }
        let lower = id + 1;
        let (s, l) = (self.kb.skills.get(&id)?, self.kb.skills.get(&lower)?);
        (s.category != "Unique" && l.sp > 0 && l.rarity <= s.rarity).then_some(lower)
    }

    /// Skills to buy from the candidates: the meta sheet's recommendations for the plan's CM and
    /// style first, then the set that gains the most lengths on the target, all within the SP
    /// budget (simulated gains if the skill chart ran for this goal, estimates otherwise).
    pub(crate) fn recommend_skills(&self, candidates: &[u32]) -> Vec<u32> {
        self.recommend_skills_with(candidates, self.planner.plan.meta_influence.lengths())
    }

    /// The quick pick at a given weight for the meta sheet's advice (lengths per unit of backing):
    /// a knapsack over each skill's single gain, which treats gains as if they added up. Pinned
    /// skills are always in; banned ones, those the plan's CM turns off, and those auto-pick
    /// leaves to you (`pick_excluded`) never.
    pub(crate) fn recommend_skills_with(&self, candidates: &[u32], meta_lengths: f64) -> Vec<u32> {
        let career = self.plan_career();
        let budget = self.pick_budget().unwrap_or(1200.0);
        let meta = self.plan_meta_skills();
        let pinned = &self.planner.plan.pinned_skills;
        let ctx = self.pick_context();
        let items: Vec<(u32, f64, f64)> = candidates
            .iter()
            .filter(|id| pinned.contains(id) || self.pick_excluded_in(&ctx, **id).is_none())
            .filter_map(|id| {
                let s = self.kb.skills.get(id)?;
                if s.sp == 0 || s.category == "Unique" {
                    return None;
                }
                let (gain, _) = self.skill_lengths(*id);
                // A recommended skill that can't trigger on this course isn't worth buying.
                let boost = match meta.get(id) {
                    Some((w, _)) if self.can_activate_on_plan(*id) != Some(false) => {
                        f64::from(*w) * meta_lengths
                    }
                    _ => 0.0,
                };
                let pin = if pinned.contains(id) { 1000.0 } else { 0.0 };
                (gain + boost + pin > 0.0).then(|| {
                    (
                        *id,
                        gain + boost + pin,
                        self.skill_cost(*id, career.as_ref()),
                    )
                })
            })
            .collect();
        knapsack(&items, budget, |id| id / 10)
    }

    /// Rating / parent: the skills worth the most evaluation points within the budget (a knapsack
    /// on `grade`). Whether a skill fires on the course doesn't matter for rating, so only bans,
    /// the shop's offer and parents' sparks (which may never pass on) limit it; pins always go in.
    /// Returns the skills and their points.
    pub(crate) fn rating_pick(&self) -> (Vec<u32>, i64) {
        let p = &self.planner.plan;
        let career = self.plan_career();
        let budget = self.pick_budget().unwrap_or(1200.0);
        let ctx = self.pick_context();
        let items: Vec<(u32, f64, f64)> = ctx
            .rows
            .keys()
            .filter_map(|id| {
                let s = self.kb.skills.get(id)?;
                let pinned = p.pinned_skills.contains(id);
                let excluded = p.banned_skills.contains(id)
                    || (p.shop.on && !p.shop.offered.contains_key(id))
                    || (!p.shop.on && ctx.parent_only.contains(id));
                if !pinned && (excluded || s.grade <= 0) {
                    return None;
                }
                let value = f64::from(s.grade.max(1)) + if pinned { 100_000.0 } else { 0.0 };
                Some((*id, value, self.skill_cost(*id, career.as_ref())))
            })
            .collect();
        let chosen = knapsack(&items, budget, |id| id / 10);
        let points = chosen
            .iter()
            .map(|id| i64::from(self.kb.skills.get(id).map_or(0, |s| s.grade)))
            .sum();
        (chosen, points)
    }

    /// The old auto-pick, kept to compare against: the meta sheet's skills first (2 L per unit).
    #[cfg(test)]
    pub(crate) fn recommend_skills_v1(&self, candidates: &[u32]) -> Vec<u32> {
        let career = self.plan_career();
        let budget = self.sp_budget().unwrap_or(1200.0);
        let meta = self.plan_meta_skills();
        let items: Vec<(u32, f64, f64)> = candidates
            .iter()
            .filter(|id| !self.plan_disabled_for(&self.planner.plan, **id))
            .filter_map(|id| {
                let s = self.kb.skills.get(id)?;
                if s.sp == 0 || s.category == "Unique" {
                    return None;
                }
                let (gain, _) = self.skill_lengths(*id);
                let boost = match meta.get(id) {
                    Some((w, _)) if self.can_activate_on_plan(*id) != Some(false) => {
                        f64::from(*w) * crate::meta::META_SKILL_LENGTHS
                    }
                    _ => 0.0,
                };
                (gain + boost > 0.0)
                    .then(|| (*id, gain + boost, self.skill_cost(*id, career.as_ref())))
            })
            .collect();
        knapsack(&items, budget, |id| id / 10)
    }
}

/// Multiple-choice knapsack: at most one skill per group (a gold and its white share a group),
/// maximising total gain within `budget` SP. Costs and budget are rounded to 5 SP.
pub(crate) fn knapsack(
    items: &[(u32, f64, f64)],
    budget: f64,
    group: impl Fn(u32) -> u32,
) -> Vec<u32> {
    let step = 5.0;
    let cap = (budget / step).floor().max(0.0) as usize;
    let mut groups: Vec<(u32, Vec<(u32, f64, usize)>)> = Vec::new();
    for &(id, gain, cost) in items {
        let g = group(id);
        let w = (cost / step).ceil() as usize;
        match groups.iter_mut().find(|(k, _)| *k == g) {
            Some((_, v)) => v.push((id, gain, w)),
            None => groups.push((g, vec![(id, gain, w)])),
        }
    }
    let n = groups.len();
    let mut best = vec![vec![0.0f64; cap + 1]; n + 1];
    let mut choice = vec![vec![usize::MAX; cap + 1]; n + 1];
    for (gi, (_, opts)) in groups.iter().enumerate() {
        for c in 0..=cap {
            best[gi + 1][c] = best[gi][c];
            for (oi, (_, gain, w)) in opts.iter().enumerate() {
                if *w <= c && best[gi][c - w] + gain > best[gi + 1][c] {
                    best[gi + 1][c] = best[gi][c - w] + gain;
                    choice[gi + 1][c] = oi;
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut c = cap;
    for gi in (1..=n).rev() {
        let oi = choice[gi][c];
        if oi != usize::MAX {
            let (id, _, w) = groups[gi - 1].1[oi];
            out.push(id);
            c -= w;
        }
    }
    out.reverse();
    out
}

fn fmt_stats(d: &[f64; 5]) -> String {
    let names = ["Spd", "Sta", "Pow", "Gut", "Wit"];
    let parts: Vec<String> = d
        .iter()
        .zip(names)
        .filter(|(v, _)| v.abs() >= 1.0)
        .map(|(v, n)| format!("{n} {v:+.0}"))
        .collect();
    if parts.is_empty() {
        t!("no stats").into()
    } else {
        parts.join(" ")
    }
}

/// Rank every card that can go in `slot` (0..=4 owned, 5 friend) given the rest of the deck.
pub(crate) fn rank_slot(ctx: &RankContext, deck: &[Option<u32>; 6], slot: usize) -> Vec<CardPick> {
    let friend = slot == 5;
    let others: Vec<(u32, bool)> = (0..6)
        .filter(|s| *s != slot)
        .filter_map(|s| deck[s].map(|id| (id, s == 5)))
        .collect();
    let taken: Vec<String> = others
        .iter()
        .filter_map(|(id, f)| ctx.stats(*id, *f).map(|c| c.uma.clone()))
        .collect();
    let other_stats: Vec<&CardStats> = others
        .iter()
        .filter_map(|(id, f)| ctx.stats(*id, *f))
        .collect();
    // Skills the rest of the deck or the trainee already offer don't count twice.
    let mut offered: HashSet<u32> = ctx.trainee_skills.clone();
    for (id, _) in &others {
        if let Some((h, e)) = ctx.card_skills.get(id) {
            offered.extend(h.iter().chain(e));
        }
    }
    let pool: Vec<u32> = {
        let map = if friend { &ctx.friend } else { &ctx.owned };
        let mut v: Vec<u32> = map
            .values()
            .filter(|c| ctx.trainee.as_deref() != Some(c.uma.as_str()) && !taken.contains(&c.uma))
            .map(|c| c.id)
            .collect();
        v.sort_unstable();
        v
    };
    let base = ctx.career(&other_stats);
    let score_one = |id: u32| -> Option<CardPick> {
        let c = ctx.stats(id, friend)?;
        let kind = ctx.kinds.get(&id).cloned().unwrap_or_default();
        let mut reason = Vec::new();
        let mut score = 0.0;
        // Career: stats toward the target (less once a stat passes it) and skill points.
        if let (Some(base), Some(with)) = (&base, {
            let mut d = other_stats.clone();
            d.push(c);
            ctx.career(&d)
        }) {
            let mut delta = [0.0; 5];
            for i in 0..5 {
                delta[i] = with.stats_mean[i] - base.stats_mean[i];
                let worth = if ctx.target[i] > 0.0 {
                    career::need_value(base.stats_mean[i], delta[i], ctx.target[i], 0.3)
                } else {
                    delta[i]
                };
                score += ctx.weights[i] * worth;
            }
            let dsp = with.sp_mean - base.sp_mean;
            score += dsp * ctx.sp_value;
            reason.push(tf!(
                "career {} · SP {}",
                fmt_stats(&delta),
                format!("{dsp:+.0}")
            ));
        } else {
            // No scenario data: its own-stat training effects, weighted by the goal.
            let fac = career::facility_of(&kind);
            let w = fac.map_or(0.75, |f| ctx.weights[f]);
            let v = c.friendship
                + c.training * 1.5
                + fac.map_or(0.0, |f| c.stat_bonus[f] * 6.0)
                + c.specialty * 0.12
                + c.race_bonus * 0.5;
            score += v * w;
            reason.push(tf!(
                "Friendship {} · Training {}",
                format!("{:.0}", c.friendship),
                format!("{:.0}", c.training)
            ));
        }
        // Skills it teaches, valued on the target course; the best ones count most.
        let (hints, events) = ctx.card_skills.get(&id).cloned().unwrap_or_default();
        let mut vals: Vec<(f64, u32)> = hints
            .iter()
            .map(|s| (0.55, *s))
            .chain(events.iter().map(|s| (0.8, *s)))
            .filter(|(_, s)| !offered.contains(s))
            .map(|(p, s)| (ctx.skill_lengths.get(&s).copied().unwrap_or(0.0) * p, s))
            .filter(|(v, _)| *v > 0.0)
            .collect();
        vals.sort_by(|a, b| b.0.total_cmp(&a.0));
        vals.dedup_by_key(|v| v.1);
        let decay = [1.0, 0.6, 0.4, 0.3, 0.2, 0.15];
        let lengths: f64 = vals.iter().zip(decay).map(|((v, _), d)| v * d).sum();
        score += lengths * ctx.stats_per_length;
        if let Some((v, s)) = vals.first() {
            let name = ctx.skill_names.get(s).cloned().unwrap_or_default();
            let how = if ctx.simulated {
                t!("simulated")
            } else {
                t!("estimated")
            };
            reason.push(tf!(
                "skills ≈ {} L ({}; best: {} {} L)",
                format!("{:+.2}", lengths),
                how,
                name,
                format!("{:+.2}", v)
            ));
        }
        // Scenario link.
        if c.linked {
            let mut note = t!("Scenario link").to_string();
            if let Some(gold) = ctx.link_gold.get(&c.uma) {
                let v = ctx.skill_lengths.get(gold).copied().unwrap_or(0.0) * 0.7;
                score += v * ctx.stats_per_length;
                note += &tf!(
                    " (+{} hint {} L)",
                    ctx.skill_names.get(gold).cloned().unwrap_or_default(),
                    format!("{v:+.2}")
                );
            }
            reason.push(note);
        }
        let (meta, why) = ctx.meta.of(id, friend, &kind);
        if meta > 0.0 {
            reason.insert(0, format!("{} {why}", crate::meta::stars(meta)));
        }
        Some(CardPick {
            id,
            score: score as f32,
            meta,
            reason: format!("{} {kind} · {}", rarity_label(id), reason.join(" · ")),
        })
    };
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, 12);
    let chunk = pool.len().div_ceil(threads).max(1);
    let mut picks: Vec<CardPick> = std::thread::scope(|scope| {
        let handles: Vec<_> = pool
            .chunks(chunk)
            .map(|ids| {
                scope.spawn(move || {
                    ids.iter()
                        .filter_map(|id| score_one(*id))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });
    // The meta sheet's picks first, by how strongly it backs them; the simulation orders cards it
    // backs about equally, and the rest.
    let rank = |c: &CardPick| crate::meta::meta_rank(c.meta);
    picks.sort_by(|a, b| {
        rank(b)
            .cmp(&rank(a))
            .then(b.score.total_cmp(&a.score))
            .then(b.id.cmp(&a.id))
    });
    picks
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetVariant {
    Goal(DeckGoalInference),
    Archetype(u8),
}

#[derive(Default)]
pub(crate) struct GoalBias {
    pub(crate) skill_styles: [u32; 4],
    pub(crate) skill_distances: [u32; 4],
    pub(crate) skill_surfaces: [u32; 2],
    pub(crate) obj_distances: [u32; 4],
    pub(crate) obj_surfaces: [u32; 2],
    pub(crate) meta_styles: [u32; 4],
}

impl GoalBias {
    pub(crate) fn for_uma(kb: &Knowledge, uma: &UmaInfo) -> Self {
        let mut b = Self::default();
        let mut ids: Vec<u32> = uma
            .skills
            .iter()
            .filter(|s| s.potential <= 1)
            .map(|s| s.id)
            .collect();
        if let Some(u) = uma.unique_skill {
            ids.push(u);
        }
        for id in ids {
            let Some(s) = kb.skills.get(&id) else {
                continue;
            };
            let tags = s.tags();
            for (i, st) in Style::ALL.iter().enumerate() {
                if tags.styles.contains(st) {
                    b.skill_styles[i] += 2;
                }
            }
            for (i, d) in Distance::ALL.iter().enumerate() {
                if tags.distances.contains(d) {
                    b.skill_distances[i] += 2;
                }
            }
            for (i, sf) in Surface::ALL.iter().enumerate() {
                if tags.surfaces.contains(sf) {
                    b.skill_surfaces[i] += 2;
                }
            }
        }
        for obj in &uma.objectives {
            let Some(race_id) = obj.race_id else {
                continue;
            };
            let Some(r) = kb.races.iter().find(|r| r.id == race_id) else {
                continue;
            };
            let d = crate::tab_planner::race_distance(&r.category, r.distance);
            b.obj_distances[d as usize] += 3;
            let sf = if r.surface == "Dirt" {
                Surface::Dirt
            } else {
                Surface::Turf
            };
            b.obj_surfaces[sf as usize] += 3;
        }
        if let Some(meta) = &kb.pvp_meta {
            for ev in &meta.events {
                for (key, ms) in &ev.styles {
                    if ms.umas.iter().any(|u| u.id == Some(uma.id)) {
                        for (i, st) in Style::ALL.iter().enumerate() {
                            if key.eq_ignore_ascii_case(st.short()) {
                                b.meta_styles[i] += 1;
                            }
                        }
                    }
                }
            }
        }
        b
    }

    fn style_score(&self, s: Style) -> u32 {
        self.meta_styles[s as usize] + self.skill_styles[s as usize]
    }

    fn distance_score(&self, d: Distance) -> u32 {
        self.obj_distances[d as usize] + self.skill_distances[d as usize]
    }

    fn surface_score(&self, s: Surface) -> u32 {
        self.obj_surfaces[s as usize] + self.skill_surfaces[s as usize]
    }
}

fn infer_goal_with_bias(uma: &UmaInfo, bias: &GoalBias) -> DeckGoalInference {
    let apt = &uma.aptitude;
    let surface = Surface::ALL
        .into_iter()
        .max_by_key(|s| {
            (
                grade_rank(apt.surface(*s)),
                bias.surface_score(*s),
                1u8 - *s as u8,
            )
        })
        .unwrap_or(Surface::Turf);
    let distance = Distance::ALL
        .into_iter()
        .max_by_key(|d| {
            (
                grade_rank(apt.distance(*d)),
                bias.distance_score(*d),
                3u8 - *d as u8,
            )
        })
        .unwrap_or(Distance::Medium);
    let style = Style::ALL
        .into_iter()
        .max_by_key(|s| {
            (
                grade_rank(apt.style(*s)),
                bias.style_score(*s),
                3u8 - *s as u8,
            )
        })
        .unwrap_or(Style::Pace);
    DeckGoalInference {
        surface,
        distance,
        style,
    }
}

/// Best surface, distance and style for one trainee from her aptitudes and career context.
pub(crate) fn infer_goal_for_uma(kb: &Knowledge, uma: &UmaInfo) -> DeckGoalInference {
    infer_goal_with_bias(uma, &GoalBias::for_uma(kb, uma))
}

/// Best surface, distance and style for one trainee from her aptitudes and career context.
pub(crate) fn infer_best_goal_for_uma(kb: &Knowledge, uma: &UmaInfo) -> (Surface, Distance, Style) {
    infer_goal_for_uma(kb, uma).into_tuple()
}

pub(crate) fn alternate_goals(
    uma: &UmaInfo,
    primary: DeckGoalInference,
    bias: &GoalBias,
    allow_style: bool,
    allow_surface: bool,
    allow_distance: bool,
) -> Vec<DeckGoalInference> {
    let apt = &uma.aptitude;
    let mut cands: Vec<(u32, DeckGoalInference)> = Vec::new();
    if allow_style {
        for s in Style::ALL {
            if s == primary.style {
                continue;
            }
            let rank = grade_rank(apt.style(s));
            if rank >= 7 {
                let score = u32::from(rank) * 10 + bias.style_score(s);
                cands.push((score, DeckGoalInference { style: s, ..primary }));
            }
        }
    }
    if allow_distance {
        for d in Distance::ALL {
            if d == primary.distance {
                continue;
            }
            let rank = grade_rank(apt.distance(d));
            if rank >= 7 {
                let score = u32::from(rank) * 10 + bias.distance_score(d);
                cands.push((score, DeckGoalInference { distance: d, ..primary }));
            }
        }
    }
    if allow_surface {
        for sf in Surface::ALL {
            if sf == primary.surface {
                continue;
            }
            let rank = grade_rank(apt.surface(sf));
            if rank >= 7 {
                let score = u32::from(rank) * 10 + bias.surface_score(sf);
                cands.push((score, DeckGoalInference { surface: sf, ..primary }));
            }
        }
    }
    cands.sort_by(|a, b| b.0.cmp(&a.0));
    let mut out = Vec::new();
    for (_, g) in cands {
        if g != primary && !out.contains(&g) {
            out.push(g);
        }
    }
    out
}

pub(crate) fn rarity_label(id: u32) -> &'static str {
    Rarity::from_id(id).map_or("", |r| r.label())
}

/// Plan key, rank key and the six deck slots: what a slot ranking depends on.
pub(crate) type RankKey = (u64, u64, [Option<u32>; 6]);

/// Slot rankings for one deck, filled synchronously or by a background job.
#[derive(Default)]
pub(crate) struct RankCache {
    key: Option<RankKey>,
    slots: HashMap<usize, Vec<CardPick>>,
    job: Option<RankJob>,
}

struct RankJob {
    key: RankKey,
    rx: mpsc::Receiver<(usize, Vec<CardPick>)>,
    cancel: Arc<AtomicBool>,
}

impl RankCache {
    /// Forget every ranking, e.g. after the roster or the skill values change.
    pub(crate) fn clear(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
        }
        self.key = None;
        self.slots.clear();
    }

    fn get(&self, key: RankKey, slot: usize) -> Option<&Vec<CardPick>> {
        (self.key == Some(key))
            .then(|| self.slots.get(&slot))
            .flatten()
    }

    fn insert(&mut self, key: RankKey, slot: usize, picks: Vec<CardPick>) {
        if self.key != Some(key) {
            self.key = Some(key);
            self.slots.clear();
        }
        self.slots.insert(slot, picks);
    }

    fn running(&self, key: RankKey) -> bool {
        self.job.as_ref().is_some_and(|j| j.key == key)
    }

    /// Collect finished slots from the background job; drop a job for an outdated deck.
    fn drain(&mut self, key: RankKey) {
        let Some(job) = self.job.take() else { return };
        if job.key != key {
            job.cancel.store(true, Ordering::Relaxed);
            return;
        }
        let mut done = false;
        loop {
            match job.rx.try_recv() {
                Ok((slot, picks)) => self.insert(job.key, slot, picks),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        // Every slot ranked: the job is finished, even if its thread hasn't quite exited yet.
        if self.key == Some(job.key) && self.slots.len() == 6 {
            done = true;
        }
        if !done {
            self.job = Some(job);
        }
    }

    /// Rank every slot on a background thread, `first` first, skipping slots already cached.
    fn start(
        &mut self,
        key: RankKey,
        first: usize,
        ctx: RankContext,
        repaint: eframe::egui::Context,
    ) {
        if let Some(old) = self.job.take() {
            old.cancel.store(true, Ordering::Relaxed);
        }
        let cached: Vec<usize> = if self.key == Some(key) {
            self.slots.keys().copied().collect()
        } else {
            Vec::new()
        };
        let order: Vec<usize> = std::iter::once(first)
            .chain((0..6).filter(|s| *s != first))
            .filter(|s| !cached.contains(s))
            .collect();
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        std::thread::spawn(move || {
            for slot in order {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let picks = rank_slot(&ctx, &key.2, slot);
                if tx.send((slot, picks)).is_err() {
                    return;
                }
                repaint.request_repaint();
            }
        });
        self.job = Some(RankJob { key, rx, cancel });
    }
}

/// Whether a skill's conditions can be met on a course under these conditions (ground, weather,
/// season, time of day, as the simulator numbers them) for one running style, by the simulator's
/// condition engine. `None` when the simulator lacks the skill (mostly scenario skills).
pub(crate) fn skill_can_activate(
    data: &crate::sim::data::SimData,
    course: &crate::sim::course::Course,
    conditions: [u8; 4],
    stats: [f64; 5],
    strategy: i32,
    id: u32,
) -> Option<bool> {
    if !data.skills.contains_key(&id) {
        return None;
    }
    let [ground, weather, season, time] = conditions.map(i32::from);
    let race = crate::sim::run::race_params(ground, weather, season, time, Some(strategy));
    let desc = crate::sim::params::HorseDesc {
        speed: stats[0],
        stamina: stats[1],
        power: stats[2],
        guts: stats[3],
        wisdom: stats[4],
        strategy,
        distance_apt: 1,
        surface_apt: 1,
        strategy_apt: 1,
        mood: 2,
    };
    let horse = crate::sim::params::base_stats(&desc);
    let built = crate::sim::builder::build_skill_data(
        data,
        &horse,
        &race,
        course,
        id,
        crate::sim::solver::Perspective::Mine,
        1,
    )
    .ok()?;
    Some(
        built
            .iter()
            .any(|sd| sd.regions.first().is_some_and(|r| r.start < 9999.0)),
    )
}

/// Pure data slice used by recommendation helpers and background deck workers.
#[derive(Clone, Copy)]
pub(crate) struct RecommendEnv<'a> {
    pub kb: &'a Knowledge,
    pub roster: &'a Roster,
    pub sim_data: Option<&'a crate::sim::data::SimData>,
}

/// The plan's stat priorities: its target stats, else defaults for its distance and style.
pub(crate) fn weights_for(p: &Plan) -> [f64; 5] {
    if p.target.iter().any(|v| *v > 0) {
        let sum: f64 = p.target.iter().map(|v| f64::from(*v)).sum();
        p.target.map(|v| f64::from(v) / sum * 5.0)
    } else {
        default_weights(p.distance, p.surface, p.style)
    }
}

fn owned_card<'a>(roster: &'a Roster, id: u32) -> Option<&'a crate::data::SupportCard> {
    roster.cards.iter().find(|c| c.id == id)
}

pub(crate) fn owned_card_in(roster: &Roster, id: u32) -> Option<&crate::data::SupportCard> {
    owned_card(roster, id)
}

fn can_activate_in(
    kb: &Knowledge,
    sim_data: Option<&crate::sim::data::SimData>,
    p: &Plan,
    id: u32,
) -> Option<bool> {
    if crate::tab_planner::plan_disabled_for_kb(kb, p, id) {
        return Some(false);
    }
    let data = sim_data?;
    let setup = crate::tab_planner::plan_race_setup_for_kb(kb, p);
    let course = data.courses.get(&setup.course?)?;
    let conditions = [
        setup.ground.unwrap_or(1),
        setup.weather.unwrap_or(1),
        setup.season.unwrap_or(1),
        setup.time.unwrap_or(2),
    ];
    let stats = if p.target.iter().any(|v| *v > 0) {
        p.target.map(f64::from)
    } else {
        [1000.0; 5]
    };
    skill_can_activate(
        data,
        course,
        conditions,
        stats,
        crate::tab_sim::strategy_of(p.style),
        id,
    )
}

pub(crate) fn skill_lengths_in(
    kb: &Knowledge,
    sim_data: Option<&crate::sim::data::SimData>,
    p: &Plan,
    id: u32,
    values: Option<&crate::tab_planner::SkillValues>,
) -> (f64, bool) {
    if let Some(v) = values.and_then(|v| v.rows.get(&id)) {
        return (v.mean.max(0.0), true);
    }
    let Some(s) = kb.skills.get(&id) else {
        return (0.0, false);
    };
    if can_activate_in(kb, sim_data, p, id) == Some(false) {
        return (0.0, false);
    }
    let gold = s.rarity >= 2;
    let v = match crate::tab_planner::skill_fit_for_kb(kb, p, id) {
        Fit::Target => {
            if gold {
                0.6
            } else {
                0.25
            }
        }
        Fit::General => {
            if gold {
                0.35
            } else {
                0.12
            }
        }
        Fit::Other => 0.0,
    };
    (v, false)
}

/// Configurable Limit Break assumptions for Friend Borrow and unowned Support Card slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DeckLbOptions {
    pub friend_lb: u8,
    pub unowned_lb: u8,
}

impl Default for DeckLbOptions {
    fn default() -> Self {
        Self {
            friend_lb: 4,
            unowned_lb: 4,
        }
    }
}

pub(crate) fn rank_context_in(
    env: &RecommendEnv,
    p: &Plan,
    include_unowned: bool,
    values: Option<&crate::tab_planner::SkillValues>,
) -> RankContext {
    rank_context_in_with_lb(env, p, include_unowned, values, 4)
}

pub(crate) fn rank_context_in_with_lb(
    env: &RecommendEnv,
    p: &Plan,
    include_unowned: bool,
    values: Option<&crate::tab_planner::SkillValues>,
    unowned_lb: u8,
) -> RankContext {
    let kb = env.kb;
    let names = effect_names(kb);
    let scenario_name = crate::tab_planner::plan_scenario_name_for_kb(kb, p);
    let scenario = kb.resolve_scenario_spec(&scenario_name).map(|(s, _)| s);
    let info = p.trainee.and_then(|t| kb.umas.get(&t));
    let (objectives, uma_events) = info
        .map(|u| career::trainee_inputs(kb, u))
        .unwrap_or_default();
    let friend_lb = p.friend_lb.min(4);
    let unowned_lb = unowned_lb.min(4);
    let today = crate::ui_util::today();
    let mut owned = HashMap::new();
    let mut friend = HashMap::new();
    let mut kinds = HashMap::new();
    let mut card_skills = HashMap::new();
    let mut all_skills: BTreeSet<u32> = BTreeSet::new();
    for c in &env.roster.cards {
        if let Some(ci) = kb.cards.get(&c.id) {
            owned.insert(
                c.id,
                card_stats(ci, u32::from(c.level), &names, scenario.as_ref()),
            );
        }
    }
    if include_unowned {
        let trainee_name = info.map(|u| u.name.as_str());
        for ci in kb
            .cards
            .values()
            .filter(|c| {
                c.released(&today)
                    && matches!(c.rarity.as_str(), "SSR" | "SR")
                    && Some(c.uma.as_str()) != trainee_name
            })
        {
            if owned.contains_key(&ci.id) {
                continue;
            }
            let level = Rarity::from_id(ci.id).map_or(50, |r| u32::from(r.max_level(unowned_lb)));
            owned.insert(ci.id, card_stats(ci, level, &names, scenario.as_ref()));
        }
    }
    for ci in kb
        .cards
        .values()
        .filter(|c| c.rarity == "SSR" && c.released(&today))
    {
        let level = u32::from(Rarity::SSR.max_level(friend_lb));
        friend.insert(ci.id, card_stats(ci, level, &names, scenario.as_ref()));
    }
    for ci in kb.cards.values() {
        kinds.insert(ci.id, ci.kind.clone());
        card_skills.insert(ci.id, (ci.hints.clone(), ci.event_skills.clone()));
        if owned.contains_key(&ci.id) || friend.contains_key(&ci.id) {
            all_skills.extend(ci.hints.iter().chain(&ci.event_skills).copied());
        }
    }
    let mut trainee_skills = HashSet::new();
    if let (Some(i), Some(o)) = (
        info,
        p.trainee
            .and_then(|t| env.roster.umas.iter().find(|u| u.id == t)),
    ) {
        trainee_skills.extend(
            i.skills
                .iter()
                .filter(|s| s.potential <= o.potential)
                .map(|s| s.id),
        );
        trainee_skills.extend(i.event_skills.iter().copied());
    }
    let mut link_gold = HashMap::new();
    if let Some(sc) = &scenario {
        for (uma, skill) in &sc.link_golds {
            if let Some(id) = kb
                .skill_order
                .iter()
                .find(|id| kb.skills[*id].name == *skill && kb.skills[*id].rarity >= 2)
            {
                link_gold.insert(uma.clone(), *id);
                all_skills.insert(*id);
            }
        }
    }
    let stats_per_length = values
        .and_then(|v| v.stats_per_length)
        .unwrap_or(DEFAULT_STATS_PER_LENGTH);
    let sp_value = values.and_then(|v| v.sp_value).unwrap_or(DEFAULT_SP_VALUE);
    let mut skill_lengths = HashMap::new();
    let mut simulated = false;
    for id in &all_skills {
        let (v, sim) = skill_lengths_in(kb, env.sim_data, p, *id, values);
        simulated |= sim;
        skill_lengths.insert(*id, v);
    }
    let skill_names = all_skills
        .iter()
        .map(|id| (*id, kb.skill_name(*id)))
        .collect();
    RankContext {
        common: kb.scenarios.as_ref().map(|s| s.common.clone()),
        scenario,
        weights: weights_for(p),
        target: p.target.map(f64::from),
        growth: info.map_or([0.0; 5], |u| u.growth.map(f64::from)),
        base: info.map_or([100.0; 5], |u| u.base.map(f64::from)),
        objectives,
        uma_events,
        trainee: info.map(|u| u.name.clone()),
        trainee_skills,
        owned,
        friend,
        kinds,
        card_skills,
        skill_lengths,
        simulated,
        stats_per_length,
        sp_value,
        link_gold,
        skill_names,
        meta: if crate::meta::plan_cm_number_for_kb(kb, p).is_some() {
            crate::meta::plan_card_meta_for_kb(kb, env.roster, p)
        } else {
            crate::meta::scenario_card_meta_for_kb(
                kb,
                env.roster,
                &scenario_name,
                p.style,
                p.surface,
                p.distance,
            )
            .0
        },
    }
}

#[cfg(test)]
pub(crate) fn deck_slot_card_in(
    roster: &Roster,
    id: u32,
    reason: &str,
    borrowed: bool,
) -> DeckSlotCard {
    deck_slot_card_in_with_lb(roster, id, reason, borrowed, DeckLbOptions::default(), None)
}

pub(crate) fn deck_slot_card_in_with_lb(
    roster: &Roster,
    id: u32,
    reason: &str,
    borrowed: bool,
    lb_opts: DeckLbOptions,
    override_lb: Option<u8>,
) -> DeckSlotCard {
    let (lb, level, owned) = match owned_card(roster, id) {
        Some(c) if !borrowed => {
            if let Some(ov) = override_lb {
                let lb = ov.min(4);
                let level = Rarity::from_id(id).map_or(50, |r| r.max_level(lb));
                (lb, level, true)
            } else {
                (c.lb, c.level, true)
            }
        }
        Some(_) => {
            let lb = override_lb.unwrap_or(lb_opts.friend_lb).min(4);
            let level = Rarity::from_id(id).map_or(50, |r| r.max_level(lb));
            (lb, level, true)
        }
        None => {
            let default_lb = if borrowed {
                lb_opts.friend_lb
            } else {
                lb_opts.unowned_lb
            };
            let lb = override_lb.unwrap_or(default_lb).min(4);
            let level = Rarity::from_id(id).map_or(50, |r| r.max_level(lb));
            (lb, level, false)
        }
    };
    let role_reason = if borrowed {
        tf!("{} · {}", t!("Borrowed from a friend"), reason)
    } else if owned {
        reason.to_string()
    } else {
        tf!("{} · {}", t!("Not owned"), reason)
    };
    DeckSlotCard {
        id,
        lb,
        level,
        owned,
        role_reason,
        stat_summary: String::new(),
        skill_summary: String::new(),
        card_score: None,
        is_scenario_core: false,
    }
}

/// Recommend 1–3 distinct 5 own cards + 1 Friend Borrow decks for any Global trainee, owned
/// or not. Pure: the working plan is never changed, so background workers can call it.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn suggest_decks_in(
    env: &RecommendEnv,
    uma_id: u32,
    style: Option<Style>,
    surface: Option<Surface>,
    distance: Option<Distance>,
    scenario: Option<&str>,
    count: usize,
    owned_only_slots: bool,
) -> Vec<RecommendedDeckSet> {
    crate::deck_advisor::recommend_decks_deterministic(
        env,
        uma_id,
        style,
        surface,
        distance,
        scenario,
        count,
        owned_only_slots,
    )
}

/// Deep deterministic deck analysis with progress and cooperative cancellation hooks.
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn suggest_decks_deep(
    env: &RecommendEnv,
    uma_id: u32,
    style: Option<Style>,
    surface: Option<Surface>,
    distance: Option<Distance>,
    scenario: Option<&str>,
    count: usize,
    owned_only_slots: bool,
    depth: crate::deck_advisor::AnalysisDepth,
    progress: Option<Arc<crate::deck_advisor::DeckAnalysisProgress>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<RecommendedDeckSet> {
    crate::deck_advisor::suggest_decks_deep(
        env,
        uma_id,
        style,
        surface,
        distance,
        scenario,
        count,
        owned_only_slots,
        depth,
        progress,
        cancel,
    )
}

/// Hybrid deep deterministic + AI deck analysis with progress, AI options and cancel hooks.
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn suggest_decks_hybrid(
    env: &RecommendEnv,
    uma_id: u32,
    style: Option<Style>,
    surface: Option<Surface>,
    distance: Option<Distance>,
    scenario: Option<&str>,
    count: usize,
    owned_only_slots: bool,
    depth: crate::deck_advisor::AnalysisDepth,
    ai: Option<&crate::deck_advisor::DeckAiOptions>,
    progress: Option<Arc<crate::deck_advisor::DeckAnalysisProgress>>,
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
        DeckLbOptions::default(),
        ai,
        progress,
        cancel,
    )
}

/// Hybrid deep deterministic + AI deck analysis honoring custom Friend/Unowned LB levels.
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn suggest_decks_hybrid_with_lb(
    env: &RecommendEnv,
    uma_id: u32,
    style: Option<Style>,
    surface: Option<Surface>,
    distance: Option<Distance>,
    scenario: Option<&str>,
    count: usize,
    owned_only_slots: bool,
    depth: crate::deck_advisor::AnalysisDepth,
    lb_opts: DeckLbOptions,
    ai: Option<&crate::deck_advisor::DeckAiOptions>,
    progress: Option<Arc<crate::deck_advisor::DeckAnalysisProgress>>,
    cancel: Option<Arc<AtomicBool>>,
) -> Vec<RecommendedDeckSet> {
    crate::deck_advisor::suggest_decks_hybrid_with_lb(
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
        ai,
        progress,
        cancel,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use crate::App;
    use crate::knowledge::{Distance, Style, Surface, grade_rank};

    fn app_for(trainee: u32, distance: Distance, style: Style) -> App {
        let mut a = App::for_tests();
        a.planner.plan.trainee = Some(trainee);
        a.planner.plan.distance = distance;
        a.planner.plan.surface = Surface::Turf;
        a.planner.plan.style = style;
        a
    }

    #[test]
    fn recommended_deck_follows_the_rules() {
        let mut a = app_for(101601, Distance::Long, Style::Pace); // Narita Brian [Maverick]
        a.planner.plan.target = [1200, 1000, 1000, 500, 900];
        let picks = a.recommend_deck(true);
        assert_eq!(picks.len(), 6);
        for pick in &picks {
            eprintln!(
                "{:5.1} {} [{}]: {}",
                pick.score, a.kb.cards[&pick.id].uma, a.kb.cards[&pick.id].title, pick.reason
            );
        }
        let deck: Vec<u32> = a.planner.plan.deck.iter().flatten().copied().collect();
        assert_eq!(deck.len(), 5);
        let mut names: Vec<String> = deck
            .iter()
            .chain(a.planner.plan.friend.iter())
            .map(|id| a.kb.cards[id].uma.clone())
            .collect();
        assert!(
            !names.contains(&"Narita Brian".to_string()),
            "trainee's own card in deck: {names:?}"
        );
        names.sort();
        let n = names.len();
        names.dedup();
        assert_eq!(names.len(), n, "two cards of one character");
        assert!(
            deck.iter().all(|id| a.owned_card(*id).is_some()),
            "deck slots must be owned cards"
        );
        assert_eq!(a.planner.plan.friend_lb, 4);
    }

    #[test]
    fn stamina_cards_rank_higher_for_long_targets() {
        // Where the best owned Stamina card lands in an empty deck's first-slot ranking.
        let stamina_rank = |distance: Distance, target: [u32; 5]| {
            let mut a = app_for(101601, distance, Style::Pace);
            a.planner.plan.target = target;
            let picks = a.slot_candidates(0);
            picks
                .iter()
                .position(|p| a.kb.cards[&p.id].kind == "Stamina")
                .unwrap_or(picks.len())
        };
        let long = stamina_rank(Distance::Long, [1200, 1000, 1000, 500, 900]);
        let sprint = stamina_rank(Distance::Sprint, [1600, 450, 1100, 900, 1100]);
        eprintln!(
            "best Stamina card: #{} for Long, #{} for Sprint",
            long + 1,
            sprint + 1
        );
        assert!(
            long < sprint,
            "Stamina cards should rank higher for a Long target"
        );
    }

    /// The UI's background ranking gives the same order as ranking on the spot, and fills every slot.
    #[test]
    fn background_ranking_matches_direct() {
        let mut a = app_for(101601, Distance::Long, Style::Pace);
        a.planner.plan.target = [1200, 1000, 1000, 500, 900];
        a.recommend_deck(true);
        let ctx = eframe::egui::Context::default();
        let wait = |slot: usize| {
            let start = std::time::Instant::now();
            loop {
                if let Some(picks) = a.slot_candidates_ready(slot, &ctx) {
                    return picks;
                }
                assert!(
                    start.elapsed().as_secs() < 120,
                    "background ranking never finished"
                );
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        let background: Vec<u32> = wait(2).iter().map(|p| p.id).collect();
        // Every other slot gets ranked by the same job.
        for slot in 0..6 {
            assert!(!wait(slot).is_empty(), "slot {slot}");
        }
        assert!(!a.ranking_busy());
        a.planner.rank_cache.borrow_mut().clear();
        let direct: Vec<u32> = a.slot_candidates(2).iter().map(|p| p.id).collect();
        assert_eq!(background, direct);
    }

    /// Debug aid: `cargo test --release explain_ranking -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn explain_ranking() {
        let mut a = app_for(101601, Distance::Long, Style::Pace);
        a.planner.plan.target = [1200, 1000, 1000, 500, 900];
        eprintln!("scenario {}", a.plan_scenario_name());
        for p in a.slot_candidates(0).iter().take(25) {
            eprintln!(
                "{:6.1} {:8} {} [{}]: {}",
                p.score,
                a.kb.cards[&p.id].kind,
                a.kb.cards[&p.id].uma,
                a.kb.cards[&p.id].title,
                p.reason
            );
        }
        a.recommend_deck(true);
        let c = a.plan_career().unwrap();
        eprintln!(
            "deck stats {:?} sp {:.0} trainings {:.0} races {:.0}",
            c.stats_mean.map(|v| v.round()),
            c.sp_mean,
            c.trainings_mean,
            c.races_mean
        );
    }

    #[test]
    fn sprint_target_skips_stamina() {
        // Sprint with 450 Stamina wanted (as the CM 21 guide's line): no stamina card should lead.
        let mut a = app_for(100601, Distance::Sprint, Style::Pace);
        a.planner.plan.target = [1600, 450, 1100, 900, 1100];
        let picks = a.recommend_deck(true);
        let stamina = picks
            .iter()
            .filter(|p| a.kb.cards[&p.id].kind == "Stamina")
            .count();
        assert!(stamina <= 1, "sprint deck with {stamina} stamina cards");
    }

    #[test]
    fn scenario_changes_the_value_of_race_bonus() {
        // Marginal score gain from +15% Race Bonus on the exact same card, by scenario.
        // Isolating a single card pair keeps the check independent of future card additions.
        let race_bonus_gain = |scenario: &str| {
            let mut a = app_for(100601, Distance::Mile, Style::Pace);
            a.planner.plan.target = [1200, 800, 1000, 600, 900];
            a.planner.plan.scenario = scenario.into();
            let mut ctx = a.rank_context();
            let base_id = 999_998;
            let boosted_id = 999_999;
            let mut low = ctx.friend[&30028].clone();
            low.id = base_id;
            low.race_bonus = 0.0;
            let mut high = low.clone();
            high.id = boosted_id;
            high.race_bonus = 15.0;
            let kind = ctx.kinds.get(&30028).cloned().unwrap_or_default();
            let skills = ctx.card_skills.get(&30028).cloned().unwrap_or_default();
            ctx.friend.clear();
            ctx.friend.insert(base_id, low);
            ctx.friend.insert(boosted_id, high);
            ctx.kinds.insert(base_id, kind.clone());
            ctx.kinds.insert(boosted_id, kind);
            ctx.card_skills.insert(base_id, skills.clone());
            ctx.card_skills.insert(boosted_id, skills);

            let deck = a.rank_cache_key().2;
            let picks = super::rank_slot(&ctx, &deck, 5);
            let score_of = |id: u32| picks.iter().find(|p| p.id == id).unwrap().score;
            score_of(boosted_id) - score_of(base_id)
        };
        let (tb, ura) = (
            race_bonus_gain("Trackblazer"),
            race_bonus_gain("URA Finale"),
        );
        eprintln!("+15% race bonus score gain: Trackblazer {tb:.2}, URA {ura:.2}");
        assert!(tb > ura, "race bonus counts for more in Trackblazer");
    }

    #[test]
    fn filling_keeps_chosen_cards() {
        let mut a = app_for(100601, Distance::Mile, Style::Pace);
        a.planner.plan.deck[0] = Some(30019); // Haru Urara Guts card, picked by hand
        a.recommend_deck(false);
        assert_eq!(a.planner.plan.deck[0], Some(30019));
        assert!(a.planner.plan.deck.iter().all(Option::is_some));
    }

    #[test]
    fn trainee_suggestions_fit_the_goal() {
        let a = app_for(100601, Distance::Long, Style::Pace);
        let best = a.trainee_candidates()[0];
        let apt = &a.kb.umas[&best].aptitude;
        let at_least_a = |g: &str| crate::knowledge::grade_rank(g) >= 7;
        assert!(
            at_least_a(&apt.long) && at_least_a(&apt.turf) && at_least_a(&apt.pace),
            "best Long Turf Pace fit is {best}"
        );
    }

    #[test]
    fn knapsack_respects_budget_and_groups() {
        // Gold 201 (gain 1.0, cost 300) and its white 202 (0.4, 150) share a group.
        let items = [
            (201, 1.0, 300.0),
            (202, 0.4, 150.0),
            (301, 0.5, 160.0),
            (401, 0.2, 200.0),
        ];
        let picked = super::knapsack(&items, 470.0, |id| id / 10);
        assert_eq!(picked, vec![201, 301]);
        // 1.0 L alone beats the white plus the other skill (0.9 L) when 320 SP fits only one pair.
        let picked = super::knapsack(&items, 320.0, |id| id / 10);
        assert_eq!(picked, vec![201]);
        let picked = super::knapsack(&items, 160.0, |id| id / 10);
        assert_eq!(picked, vec![301]);
    }

    #[test]
    fn goal_inference_picks_best_aptitudes() {
        let a = App::for_tests();
        let uma = &a.kb.umas[&100601];
        let goal = super::infer_goal_for_uma(&a.kb, uma);
        let apt = &uma.aptitude;
        let max_grade = |vals: &[&str]| vals.iter().map(|g| grade_rank(g)).max().unwrap_or(0);
        assert_eq!(
            grade_rank(apt.surface(goal.surface)),
            max_grade(&[&apt.turf, &apt.dirt])
        );
        assert_eq!(
            grade_rank(apt.distance(goal.distance)),
            max_grade(&[&apt.sprint, &apt.mile, &apt.medium, &apt.long])
        );
        assert_eq!(
            grade_rank(apt.style(goal.style)),
            max_grade(&[&apt.front, &apt.pace, &apt.late, &apt.end])
        );
        assert_eq!(
            super::infer_best_goal_for_uma(&a.kb, uma),
            (goal.surface, goal.distance, goal.style)
        );
    }

    #[test]
    fn suggested_card_sets_follow_rules_and_differ() {
        let a = App::for_tests();
        let uma = &a.kb.umas[&100601];
        let sets = a.suggest_decks_for_uma(100601, None, None, None, None, 3, false);
        assert_eq!(sets.len(), 3);
        for set in &sets {
            assert!(set.inferred_goal);
            assert_eq!(set.uma_id, 100601);
            assert_eq!(set.cards.len(), 5, "{}", set.title);
            let friend = set.friend.as_ref().expect("a friend borrow slot");
            assert_eq!(friend.lb, 4);
            assert_eq!(friend.level, 50);
            let ids: Vec<u32> = set
                .cards
                .iter()
                .map(|c| c.id)
                .chain(std::iter::once(friend.id))
                .collect();
            let names: Vec<&str> = ids
                .iter()
                .map(|id| a.kb.cards[id].uma.as_str())
                .collect();
            assert!(
                !names.contains(&uma.name.as_str()),
                "{} has her own card",
                set.title
            );
            let unique: HashSet<&str> = names.iter().copied().collect();
            assert_eq!(unique.len(), names.len(), "duplicate character in {}", set.title);
            assert!(set.expected_stats.is_some());
            assert!(set.expected_sp.is_some());
        }
        let ids = |s: &super::RecommendedDeckSet| -> HashSet<u32> {
            s.cards
                .iter()
                .map(|c| c.id)
                .chain(s.friend.iter().map(|f| f.id))
                .collect()
        };
        for i in 0..sets.len() {
            for j in i + 1..sets.len() {
                let (x, y) = (ids(&sets[i]), ids(&sets[j]));
                assert!(
                    x.symmetric_difference(&y).count() >= 2,
                    "sets {i} and {j} are near-clones"
                );
            }
        }
        let one = a.suggest_decks_for_uma(
            100601,
            Some(Style::Pace),
            Some(Surface::Turf),
            Some(Distance::Medium),
            None,
            1,
            false,
        );
        assert_eq!(one.len(), 1);
        assert_eq!(
            (one[0].style, one[0].surface, one[0].distance),
            (Style::Pace, Surface::Turf, Distance::Medium)
        );
        assert!(!one[0].inferred_goal);
    }
}
