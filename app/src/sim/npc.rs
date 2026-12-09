//! The extra runners behind the two Race sim umas: a deterministic NPC roster for a field race.
//!
//! The generator is pure data work — knowledge roster in, `FieldUma` builds out — so a race with
//! 9 or 18 umas needs no authored opponents. Outfits come from the roster entries whose distance
//! and surface aptitudes suit the course, stats follow the caller's target (the meta sheet's
//! numbers, else the plan target) with a small seeded jitter, styles cover the four running styles
//! so the field is legal, and every NPC carries 6–12 real buyable skills that can trigger on this
//! course. Everything derives from `seed`, so the same seed always produces the same field.

use std::collections::{HashMap, HashSet};

use super::builder::build_skill_data;
use super::course::Course;
use super::data::SimData;
use super::field::FieldUma;
use super::params::{
    HorseDesc, NIGE, OIKOMI, OONIGE, RaceParams, SASI, SENKOU, Strategy, base_stats, parse_aptitude,
};
use super::rng::Rng;
use super::run::UmaBuild;
use super::solver::Perspective;
use crate::knowledge::{Aptitude, Distance, Knowledge, Style, Surface, UmaInfo, grade_rank};

/// Stats an NPC uses when the caller has no target: the Race sim's own defaults.
const DEFAULT_STATS: [f64; 5] = [1200.0, 1200.0, 800.0, 400.0, 400.0];

/// Aptitude grade an NPC needs on both distance and surface (B, relaxed to D when the roster is
/// too thin to fill the field).
const APTITUDE_TARGET: u8 = 6;
const APTITUDE_FALLBACK: u8 = 4;

const SKILLS_MIN: usize = 6;
const SKILLS_MAX: usize = 12;

/// Generate the NPCs that fill slots 2..`count` of a field race.
///
/// `count` is the whole field including Uma 1 and Uma 2, so it is clamped to 2..=18 and the
/// result holds `count - 2` builds. `players` are the two Race sim outfits: neither their outfits
/// nor their characters are drawn, so the field reads as "the two umas, then the rest of the
/// roster". `target_stats` is the five displayed stats (speed, stamina, power, guts, wisdom) the
/// NPCs aim at, each jittered by up to ±8% from `seed`. Returns an empty list when the knowledge
/// roster is empty or the field is only the two umas.
pub fn generate_npcs(
    kb: &Knowledge,
    data: &SimData,
    course: &Course,
    count: usize,
    seed: f64,
    target_stats: Option<[f64; 5]>,
    players: &[u32],
) -> Vec<FieldUma> {
    let wanted = count.clamp(2, 18) - 2;
    if wanted == 0 || kb.umas.is_empty() {
        return Vec::new();
    }
    let mut rng = Rng::new(seed);
    let target = target_stats.unwrap_or(DEFAULT_STATS);
    let pool = candidate_pool(kb, course, wanted, players);
    let outfits = pick_outfits(&pool, wanted, players, &mut rng);

    let mut entries: Vec<(UmaInfo, HorseDesc)> = outfits
        .into_iter()
        .map(|outfit| {
            let info = kb
                .umas
                .get(&outfit)
                .expect("outfits are drawn from the knowledge roster");
            let strategy = strategy_of_style(info.aptitude.best_style());
            (
                info.clone(),
                new_desc(&info.aptitude, course, strategy, jitter(target, &mut rng)),
            )
        })
        .collect();
    balance_styles(&mut entries);

    // One activatable-skill pool per running style: the scan is the expensive part, so every NPC
    // of the same style reuses it. Conditions read the field size, so the race carries it.
    let race = RaceParams {
        num_umas: Some(count.clamp(2, 18) as i32),
        ..RaceParams::default()
    };
    let mut pools: HashMap<Strategy, Vec<u32>> = HashMap::new();
    entries
        .into_iter()
        .map(|(info, desc)| {
            let pool = pools
                .entry(desc.strategy)
                .or_insert_with(|| activatable_skills(kb, data, course, &race, &desc));
            let mut skills = pool.clone();
            shuffle(&mut skills, &mut rng);
            let want = SKILLS_MIN + rng.uniform((SKILLS_MAX - SKILLS_MIN + 1) as f64) as usize;
            skills.truncate(want.min(skills.len()));
            FieldUma {
                build: UmaBuild {
                    outfit: Some(info.id),
                    stars: 3,
                    unique_level: 1,
                    desc,
                    skills,
                    forced: HashMap::new(),
                },
                chara_id: chara_of(info.id),
                dress_id: info.id as i32,
                head_id: 0,
                name: info.name,
            }
        })
        .collect()
}

/// The roster entries whose distance and surface aptitudes suit the course.
///
/// The best grade accepted starts at B and is relaxed to D while that leaves too few entries,
/// then the rest of the roster is appended so a thin course still fills the field; the weaker
/// outsiders are ranked last, so they only appear in big fields.
fn candidate_pool(kb: &Knowledge, course: &Course, wanted: usize, players: &[u32]) -> Vec<u32> {
    let skipped: HashSet<u32> = players.iter().copied().collect();
    let mut ids: Vec<u32> = kb
        .umas
        .keys()
        .copied()
        .filter(|id| !skipped.contains(id))
        .collect();
    ids.sort_unstable();
    let surface = surface_of(course);
    let distance = distance_of(course);
    let mut best: Vec<u32> = Vec::new();
    for rank in (APTITUDE_FALLBACK..=APTITUDE_TARGET).rev() {
        let pool: Vec<u32> = ids
            .iter()
            .copied()
            .filter(|id| {
                let a = &kb.umas[id].aptitude;
                grade_rank(a.surface(surface)) >= rank && grade_rank(a.distance(distance)) >= rank
            })
            .collect();
        if pool.len() >= wanted {
            return pool;
        }
        if pool.len() > best.len() {
            best = pool;
        }
    }
    let taken: HashSet<u32> = best.iter().copied().collect();
    best.extend(ids.into_iter().filter(|id| !taken.contains(id)));
    best
}

/// Take `wanted` outfits, one per character while the roster allows it, then second outfits of
/// characters already in the field, so the size is always met.
fn pick_outfits(pool: &[u32], wanted: usize, players: &[u32], rng: &mut Rng) -> Vec<u32> {
    let mut shuffled = pool.to_vec();
    shuffle(&mut shuffled, rng);
    let mut used_charas: HashSet<u32> = players.iter().map(|id| id / 100).collect();
    let mut used: HashSet<u32> = HashSet::new();
    let mut out: Vec<u32> = Vec::with_capacity(wanted);
    for &id in &shuffled {
        if out.len() == wanted {
            break;
        }
        if used_charas.insert(id / 100) {
            used.insert(id);
            out.push(id);
        }
    }
    for &id in &shuffled {
        if out.len() == wanted {
            break;
        }
        if used.insert(id) {
            out.push(id);
        }
    }
    out
}

/// Give the field a legal spread: cover front, pace, late and end when the roster allows it, then
/// allow at most one runaway, and never the only front runner.
fn balance_styles(entries: &mut [(UmaInfo, HorseDesc)]) {
    for style in Style::ALL {
        if entries.iter().any(|(_, d)| style_of(d.strategy) == style) {
            continue;
        }
        let counts = style_counts(entries);
        let pick = entries
            .iter()
            .enumerate()
            .filter(|(_, (_, d))| counts[style_index(style_of(d.strategy))] > 1)
            .max_by_key(|(_, (info, _))| grade_rank(info.aptitude.style(style)))
            .map(|(i, _)| i);
        if let Some(i) = pick {
            let (info, desc) = &mut entries[i];
            desc.strategy = strategy_of_style(style);
            desc.strategy_apt = parse_aptitude(info.aptitude.style(style));
        }
    }
    // A runaway is only legal in a full field, and only beside another front runner.
    let counts = style_counts(entries);
    if entries.len() < 4 || counts[style_index(Style::Front)] < 2 {
        return;
    }
    let pick = entries
        .iter()
        .enumerate()
        .filter(|(_, (_, d))| d.strategy == NIGE)
        .max_by_key(|(_, (info, _))| grade_rank(&info.aptitude.front))
        .map(|(i, _)| i);
    if let Some(i) = pick {
        entries[i].1.strategy = OONIGE;
    }
}

fn style_counts(entries: &[(UmaInfo, HorseDesc)]) -> [usize; 4] {
    let mut counts = [0; 4];
    for (_, d) in entries {
        counts[style_index(style_of(d.strategy))] += 1;
    }
    counts
}

fn style_index(style: Style) -> usize {
    Style::ALL.iter().position(|s| *s == style).unwrap_or(0)
}

/// Buyable skills (rarity 1–2, on Global, with an SP cost) that can trigger on this course for
/// this horse, at most one per skill group — the engine keeps one per group anyway.
fn activatable_skills(
    kb: &Knowledge,
    data: &SimData,
    course: &Course,
    race: &RaceParams,
    desc: &HorseDesc,
) -> Vec<u32> {
    let horse = base_stats(desc);
    let mut ids: Vec<u32> = data
        .skills
        .iter()
        .filter(|(id, def)| {
            (1..=2).contains(&def.rarity)
                && !data.not_in_game.contains(id)
                && kb.skills.get(id).is_none_or(|s| s.sp > 0)
        })
        .map(|(id, _)| *id)
        .collect();
    ids.sort_unstable();
    let mut groups: HashSet<u32> = HashSet::new();
    ids.into_iter()
        .filter(|id| {
            let triggers = build_skill_data(data, &horse, race, course, *id, Perspective::Mine, 1)
                .is_ok_and(|v| {
                    v.iter()
                        .any(|s| s.regions.first().is_some_and(|r| r.start < 9999.0))
                });
            triggers && groups.insert(data.group_of(*id))
        })
        .collect()
}

/// The build's horse parameters: jittered stats plus the aptitudes and style aptitude that come
/// from the roster entry and the chosen style.
fn new_desc(apt: &Aptitude, course: &Course, strategy: Strategy, stats: [f64; 5]) -> HorseDesc {
    HorseDesc {
        speed: stats[0],
        stamina: stats[1],
        power: stats[2],
        guts: stats[3],
        wisdom: stats[4],
        strategy,
        distance_apt: parse_aptitude(apt.distance(distance_of(course))),
        surface_apt: parse_aptitude(apt.surface(surface_of(course))),
        strategy_apt: parse_aptitude(apt.style(style_of(strategy))),
        mood: 2,
    }
}

/// Five stats jittered by up to ±8%, clamped to the game's displayed 1..=1200 range.
fn jitter(target: [f64; 5], rng: &mut Rng) -> [f64; 5] {
    target.map(|v| ((v * (1.0 + rng.random() * 0.16 - 0.08)).round()).clamp(1.0, 1200.0))
}

/// Fisher–Yates driven by the simulator's RNG, so a seed reproduces the field exactly.
fn shuffle<T>(items: &mut [T], rng: &mut Rng) {
    for i in (1..items.len()).rev() {
        let j = rng.uniform((i + 1) as f64) as usize;
        items.swap(i, j);
    }
}

/// A card id (`100101`) is the character (`1001`) plus the outfit number (`01`).
fn chara_of(card: u32) -> i32 {
    (card / 100) as i32
}

fn surface_of(course: &Course) -> Surface {
    if course.surface == 2 {
        Surface::Dirt
    } else {
        Surface::Turf
    }
}

fn distance_of(course: &Course) -> Distance {
    match course.distance_type {
        1 => Distance::Sprint,
        2 => Distance::Mile,
        3 => Distance::Medium,
        _ => Distance::Long,
    }
}

fn style_of(strategy: Strategy) -> Style {
    match strategy {
        NIGE | OONIGE => Style::Front,
        SENKOU => Style::Pace,
        SASI => Style::Late,
        _ => Style::End,
    }
}

fn strategy_of_style(style: Style) -> Strategy {
    match style {
        Style::Front => NIGE,
        Style::Pace => SENKOU,
        Style::Late => SASI,
        Style::End => OIKOMI,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::*;

    fn setup() -> (Knowledge, SimData) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        (
            Knowledge::load(Some(root)),
            SimData::load(root).expect("knowledge/data/sim present"),
        )
    }

    /// Everything a determinism check compares about one generated build.
    fn key(u: &FieldUma) -> (u32, i32, i32, [i64; 5], Strategy, Vec<u32>) {
        let d = &u.build.desc;
        (
            u.build.outfit.unwrap_or(0),
            u.chara_id,
            u.dress_id,
            [
                d.speed as i64,
                d.stamina as i64,
                d.power as i64,
                d.guts as i64,
                d.wisdom as i64,
            ],
            d.strategy,
            u.build.skills.clone(),
        )
    }

    /// Every field size from 3 to 18 returns `count - 2` legal builds; a 2-uma race has none.
    #[test]
    fn field_size_and_validity() {
        let (kb, data) = setup();
        let course = Arc::new(data.courses[&10506].clone());
        let players = [100101, 100201];
        assert!(generate_npcs(&kb, &data, &course, 2, 12345.0, None, &players).is_empty());
        for count in 3..=18 {
            let umas = generate_npcs(&kb, &data, &course, count, 12345.0, None, &players);
            assert_eq!(umas.len(), count - 2, "{count}-uma field");
            for u in &umas {
                let d = &u.build.desc;
                for v in [d.speed, d.stamina, d.power, d.guts, d.wisdom] {
                    assert!((1.0..=1200.0).contains(&v), "{} stat {v}", u.name);
                }
                assert!((0..=7).contains(&d.distance_apt));
                assert!((0..=7).contains(&d.surface_apt));
                assert!((0..=7).contains(&d.strategy_apt));
                assert!(!u.name.is_empty());
                assert_eq!(u.chara_id, u.build.outfit.unwrap() as i32 / 100);
                assert_eq!(u.dress_id, u.build.outfit.unwrap() as i32);
                assert!(
                    (SKILLS_MIN..=SKILLS_MAX).contains(&u.build.skills.len()),
                    "{} has {} skills",
                    u.name,
                    u.build.skills.len()
                );
                for id in &u.build.skills {
                    assert!(data.skills.contains_key(id), "skill {id} is engine data");
                }
                assert!(
                    !players.contains(&u.build.outfit.unwrap()),
                    "player outfit drawn"
                );
            }
        }
    }

    /// A nine-uma field has nine different characters and covers the four styles, with at most
    /// one runaway.
    #[test]
    fn field_is_distinct_and_balanced() {
        let (kb, data) = setup();
        let course = Arc::new(data.courses[&10506].clone());
        let players = [100101, 100201];
        let umas = generate_npcs(&kb, &data, &course, 9, 12345.0, None, &players);
        let chars: HashSet<i32> = umas.iter().map(|u| u.chara_id).collect();
        assert_eq!(chars.len(), umas.len(), "one character per slot");
        assert!(
            !chars.contains(&1001) && !chars.contains(&1002),
            "players excluded"
        );
        for style in Style::ALL {
            assert!(
                umas.iter()
                    .any(|u| style_of(u.build.desc.strategy) == style),
                "no {} in the field",
                style.label()
            );
        }
        let runaways = umas
            .iter()
            .filter(|u| u.build.desc.strategy == OONIGE)
            .count();
        assert!(runaways <= 1, "{runaways} runaways");
        if runaways == 1 {
            assert!(
                umas.iter().any(|u| u.build.desc.strategy == NIGE),
                "a runaway needs a front runner beside her"
            );
        }
    }

    /// The same seed reproduces the field exactly; a different seed does not.
    #[test]
    fn same_seed_same_field() {
        let (kb, data) = setup();
        let course = Arc::new(data.courses[&10506].clone());
        let players = [100101, 100201];
        let run = |seed: f64| -> Vec<_> {
            generate_npcs(&kb, &data, &course, 9, seed, None, &players)
                .iter()
                .map(key)
                .collect()
        };
        let a = run(12345.0);
        assert_eq!(a, run(12345.0), "the same seed reuses the same field");
        assert_ne!(a, run(999.0), "a new seed draws a different field");
    }

    /// A course with a thin roster still fills an 18-uma field.
    #[test]
    fn thin_course_still_fills_the_field() {
        let (kb, data) = setup();
        // Dirt sprint 1000 m: the thinnest roster in the Global data.
        let course = Arc::new(data.courses[&10106].clone());
        let umas = generate_npcs(&kb, &data, &course, 18, 7.0, None, &[]);
        assert_eq!(umas.len(), 16);
        assert!(umas.iter().all(|u| u.chara_id > 0 && u.dress_id > 0));
    }

    /// Asked-for stats are the centre of the ±8% jitter.
    #[test]
    fn target_stats_are_used() {
        let (kb, data) = setup();
        let course = Arc::new(data.courses[&10506].clone());
        let target = [1150.0, 1050.0, 900.0, 500.0, 450.0];
        let umas = generate_npcs(&kb, &data, &course, 9, 3.0, Some(target), &[]);
        for u in &umas {
            let d = &u.build.desc;
            let got = [d.speed, d.stamina, d.power, d.guts, d.wisdom];
            for (i, v) in got.iter().enumerate() {
                let lo = target[i] * 0.92;
                let hi = target[i] * 1.08;
                assert!(
                    (lo..=hi).contains(v),
                    "stat {i} is {v}, target {}",
                    target[i]
                );
            }
        }
    }
}
