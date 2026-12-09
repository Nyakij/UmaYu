//! N-uma field race: the engine loop behind the 3D view. One solver per uma plus a shared
//! position-keep pacemaker, stepped at the simulator's 15 Hz exactly as `run_comparison` steps
//! its two builds, recording the trace the 3D playback replays.
//!
//! The pacemaker sits at index `n` and is never rendered: it is the same virtual front runner
//! `run_comparison` adds, kept so a field race is the comparison loop generalised to N umas
//! rather than a second engine. With two umas the solvers, their `umas` index lists, the step
//! order and the pacemaker therefore match `run_comparison` exactly, which is what the
//! two-uma parity check asserts.

use std::collections::HashSet;
use std::sync::Arc;

use super::builder::{Builder, Built};
use super::course::Course;
use super::data::SimData;
use super::params::{RaceParams, adjusted_stats, base_stats};
use super::rng::Rng;
use super::run::{DT, Progress, SimOptions, UmaBuild};
use super::solver::{Perspective, PosKeepMode, Solver, get_pacer, step, update_first_in_late_race};

/// One uma entered in a field race: the build the engine simulates plus the identity the 3D
/// view uses to load her character.
#[derive(Clone, Debug)]
pub struct FieldUma {
    pub build: UmaBuild,
    pub chara_id: i32,
    pub dress_id: i32,
    pub head_id: i32,
    pub name: String,
}

/// One uma's replayable trace: 15 Hz samples of the engine state from the start to the finish.
#[derive(Clone, Debug, Default)]
pub struct FieldUmaTrace {
    pub slot: usize,
    /// Gate block the engine started her from (0–8, `Solver::current_lane / horse_lane` at t=0).
    pub gate_lane: i32,
    /// Start delay in seconds (`Solver::start_delay`, 0–0.1 s).
    pub start_delay: f64,
    pub pos: Vec<f32>,
    pub speed: Vec<f32>,
    pub lane: Vec<f32>,
    pub hp: Vec<f32>,
    /// Samples recorded from the gate until this uma crossed the line. The arrays are padded to
    /// the field's longest trace so playback has one duration; past this index she has finished.
    pub recorded_ticks: usize,
    /// Own skill activations: (skill, start m, end m or -1).
    pub skills: Vec<(u32, f32, f32)>,
    /// Extrapolated finish time in seconds.
    pub finish_time: f64,
}

/// The whole field's result for one race.
#[derive(Clone, Debug, Default)]
pub struct FieldRaceResult {
    /// One trace per slot, every trace the same length (a finished uma is padded with her final
    /// position and zero speed until the last uma crosses the line).
    pub umas: Vec<FieldUmaTrace>,
    /// Slots in finishing order, winner first.
    pub order: Vec<usize>,
    /// Extrapolated finish time per slot.
    pub finish_times: Vec<f64>,
    pub warnings: Vec<String>,
}

/// Skill group keys as `run_comparison` builds them: the group id, or `group-n` for debuffs.
fn group_keys(data: &SimData, skills: &[u32]) -> Vec<String> {
    let mut n = 0;
    skills
        .iter()
        .map(|id| {
            let g = data.group_of(*id);
            if data.is_debuff(*id) {
                n += 1;
                format!("{g}-{}", n - 1)
            } else {
                g.to_string()
            }
        })
        .collect()
}

/// Slots ranked by finish: every uma that crossed the line first, by time, then the rest by
/// slot while a cancelled run leaves some of them unfinished.
fn ranking(finish_times: &[f64], finished: &[bool]) -> Vec<usize> {
    let mut slots: Vec<usize> = (0..finish_times.len()).collect();
    slots.sort_by(|a, b| {
        finished[*b]
            .cmp(&finished[*a])
            .then(finish_times[*a].total_cmp(&finish_times[*b]))
    });
    slots
}

/// Extend every trace to the longest one, so the 3D playback has a single duration.
fn pad_traces(traces: &mut [FieldUmaTrace]) {
    let len = traces.iter().map(|t| t.pos.len()).max().unwrap_or(0);
    for t in traces.iter_mut() {
        let (Some(&pos), Some(&lane), Some(&hp)) = (t.pos.last(), t.lane.last(), t.hp.last())
        else {
            continue;
        };
        while t.pos.len() < len {
            t.pos.push(pos);
            t.speed.push(0.0);
            t.lane.push(lane);
            t.hp.push(hp);
        }
    }
}

/// Race `umas` as one field and record every uma's trace.
///
/// Seeding follows `SimOptions::sync_rng`: on (the compare-mode default) every uma draws from
/// `opts.seed`; off desyncs all but the last from that stream, as `run_comparison` desyncs its
/// first builder. `opts.samples` races are run and the last one is returned, so a 3D race should
/// pass `samples: 1`. `race.num_umas` is filled with the field size only when unset; that value
/// feeds the `order_rate` conditions, so a field race knows its own field size where
/// `run_comparison` leaves it to the caller.
pub fn run_field(
    data: &SimData,
    course: &Arc<Course>,
    race: &RaceParams,
    umas: &[FieldUma],
    opts: &SimOptions,
    progress: Option<&Progress>,
) -> FieldRaceResult {
    let n = umas.len();
    if n == 0 {
        return FieldRaceResult::default();
    }
    let mut race = race.clone();
    if race.num_umas.is_none() {
        race.num_umas = Some(n as i32);
    }
    let runs = opts.samples.max(1);

    // Shared skill groups go first in the same order for every uma, so their activation rolls
    // stay in sync (`run_comparison`'s rule for its two builds).
    let keys: Vec<Vec<String>> = umas
        .iter()
        .map(|u| group_keys(data, &u.build.skills))
        .collect();
    let mut common: Vec<String> = keys[0].clone();
    for k in &keys[1..] {
        common.retain(|g| k.contains(g));
    }
    common.sort_by(|a, b| match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => x.total_cmp(&y),
        _ => std::cmp::Ordering::Equal,
    });
    let common_idx = |id: u32| {
        common
            .iter()
            .position(|g| *g == data.group_of(id).to_string())
            .unwrap_or(common.len())
    };
    let sorted: Vec<Vec<u32>> = umas
        .iter()
        .map(|u| {
            let mut v = u.build.skills.clone();
            v.sort_by(|a, b| common_idx(*a).cmp(&common_idx(*b)).then(a.cmp(b)));
            v
        })
        .collect();
    let wisdom: Vec<f64> = umas
        .iter()
        .map(|u| adjusted_stats(&base_stats(&u.build.desc), course, race.ground).wisdom)
        .collect();
    let unique: Vec<Option<u32>> = umas
        .iter()
        .map(|u| {
            u.build
                .outfit
                .and_then(|o| data.unique_skill(o, u.build.stars))
        })
        .collect();
    let level = |slot: usize, id: u32| {
        if Some(id) == unique[slot] {
            umas[slot].build.unique_level.max(1)
        } else {
            1
        }
    };

    let seeds: Vec<f64> = if opts.sync_rng {
        vec![opts.seed; n]
    } else {
        // `run_comparison` desyncs its first builder from the seed stream and leaves the second
        // on `opts.seed`; a field keeps the same rule, last uma seeded, the rest desynced.
        let mut desync = Rng::new(opts.seed);
        (0..n)
            .map(|slot| {
                if slot + 1 == n {
                    opts.seed
                } else {
                    desync.int32()
                }
            })
            .collect()
    };

    let mut builders: Vec<Builder> = umas
        .iter()
        .enumerate()
        .map(|(slot, u)| {
            let mut b = Builder::new(runs, course.clone(), race.clone(), seeds[slot]);
            b.pos_keep = PosKeepMode::Approximate;
            b.wit_check = opts.wit_check;
            b.rushed = opts.rushed;
            b.compete_fight = opts.compete_fight;
            b.dueling = opts.dueling;
            b.lead_competition = opts.lead_competition;
            b.lane_movement = opts.lane_movement;
            b.horse(u.build.desc.clone());
            b
        })
        .collect();

    for (slot, b) in builders.iter_mut().enumerate() {
        for &id in &sorted[slot] {
            b.add_skill(
                id,
                Perspective::Mine,
                None,
                level(slot, id),
                umas[slot].build.forced.get(&id).copied(),
            );
        }
        for other in (0..n).filter(|j| *j != slot) {
            for &id in &sorted[other] {
                b.add_skill(
                    id,
                    Perspective::Other,
                    Some(wisdom[other]),
                    level(other, id),
                    umas[other].build.forced.get(&id).copied(),
                );
            }
        }
        b.with_asitame();
    }

    let pacer_horse = builders[0].use_default_pacer(data, &sorted[0]);
    let mut built: Vec<Built> = builders.iter().map(|b| b.build(data)).collect();
    let mut warnings: Vec<String> = Vec::new();
    for b in &built {
        for w in &b.warnings {
            if !warnings.contains(w) {
                warnings.push(w.clone());
            }
        }
    }

    let d = course.distance;
    let mut pacer_rng = Rng::new(opts.seed + 1.0);
    let mut result = FieldRaceResult {
        warnings,
        ..Default::default()
    };
    for run in 0..runs {
        if progress.is_some_and(Progress::cancelled) {
            break;
        }
        let pacer = builders[0].build_pacer(&pacer_horse, run, Rng::new(pacer_rng.int32()));
        let mut solvers: Vec<Solver> = built.iter_mut().map(|b| b.next_solver()).collect();
        solvers.push(pacer);
        // Index n is the shared pacemaker: every uma's list is the rest of the field plus self
        // last, which for two umas is exactly `run_comparison`'s [1, 2, 0] / [0, 2, 1] / [0, 1, 2].
        for i in 0..=n {
            solvers[i].umas = (0..=n)
                .filter(|j| *j != i)
                .chain([i])
                .collect::<Vec<usize>>();
            if i < n {
                solvers[i].record = true;
            }
        }
        solvers[n].umas = (0..=n).collect();

        let mut traces: Vec<FieldUmaTrace> = (0..n)
            .map(|slot| FieldUmaTrace {
                slot,
                gate_lane: (solvers[slot].current_lane / course.horse_lane).round() as i32,
                start_delay: solvers[slot].start_delay,
                ..Default::default()
            })
            .collect();
        let mut finish_times = vec![0.0f64; n];
        let mut finished = vec![false; n];

        while finished.iter().any(|f| !*f) {
            if progress.is_some_and(Progress::cancelled) {
                break;
            }
            let current = get_pacer(&mut solvers, n);
            for u in solvers[n].umas.clone() {
                solvers[u].pacer = current;
            }
            if solvers[n].pos < d {
                step(&mut solvers, n, DT);
            }
            // Backwards like `run_comparison`, which advances the second uma before the first.
            for idx in (0..n).rev() {
                if solvers[idx].pos < d {
                    step(&mut solvers, idx, DT);
                    let s = &solvers[idx];
                    let t = &mut traces[idx];
                    t.pos.push(s.pos as f32);
                    t.speed.push(s.displayed_speed() as f32);
                    t.lane.push(s.current_lane as f32);
                    t.hp.push(s.hp.value() as f32);
                    if s.pos >= d {
                        finish_times[idx] = s.time() - (s.pos - d) / s.displayed_speed().max(0.1);
                        finished[idx] = true;
                    }
                } else if !finished[idx] {
                    finished[idx] = true;
                }
            }
            update_first_in_late_race(&mut solvers, n - 1);
        }

        for i in 0..n {
            solvers[i].cleanup();
            // `Solver::record` already keeps own `Perspective::Mine` activations only, so the
            // list is this uma's own skills; the 3D view needs each skill once.
            let mut seen = HashSet::new();
            traces[i].skills = solvers[i]
                .activations
                .iter()
                .filter(|a| seen.insert(a.id))
                .map(|a| (a.id, a.start as f32, a.end as f32))
                .collect();
            traces[i].finish_time = finish_times[i];
            traces[i].recorded_ticks = traces[i].pos.len();
        }
        pad_traces(&mut traces);
        result.order = ranking(&finish_times, &finished);
        result.finish_times = finish_times;
        result.umas = traces;
        if let Some(p) = progress {
            p.tick();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::sim::params::{HorseDesc, parse_aptitude};
    use crate::sim::run::{race_params, run_comparison};

    fn data() -> SimData {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap();
        SimData::load(root).expect("knowledge/data/sim present")
    }

    fn build(stamina: f64, skills: Vec<u32>) -> UmaBuild {
        UmaBuild {
            outfit: Some(100101),
            stars: 5,
            unique_level: 4,
            desc: HorseDesc {
                speed: 1200.0,
                stamina,
                power: 900.0,
                guts: 400.0,
                wisdom: 600.0,
                strategy: 3,
                distance_apt: parse_aptitude("A"),
                surface_apt: parse_aptitude("A"),
                strategy_apt: parse_aptitude("A"),
                mood: 2,
            },
            skills,
            forced: Default::default(),
        }
    }

    fn uma(slot: usize, build: UmaBuild) -> FieldUma {
        FieldUma {
            build,
            chara_id: 1001 + slot as i32,
            dress_id: 100101,
            head_id: 0,
            name: format!("Uma {slot}"),
        }
    }

    /// Two umas must reproduce the compare mode's single run: same solvers, same pacemaker, same
    /// step order, same extrapolated finish times.
    #[test]
    fn two_uma_field_matches_comparison() {
        let d = data();
        let course = Arc::new(d.courses[&10506].clone());
        // `num_umas` feeds the `order_rate` conditions, so both sides must see the same field
        // size; `run_field` only fills it when the caller leaves it unset.
        let race = race_params(1, 1, 4, 2, None);
        let race = RaceParams {
            num_umas: Some(2),
            ..race
        };
        let a = build(900.0, vec![100011]);
        let mut b = a.clone();
        b.skills.extend([202471, 200351]);
        let opts = SimOptions {
            samples: 1,
            seed: 12345.0,
            ..Default::default()
        };
        let cmp = run_comparison(&d, &course, &race, &a, &b, &opts, true, true, None);
        let field = run_field(&d, &course, &race, &[uma(0, a), uma(1, b)], &opts, None);
        let (t0, t1) = (&field.umas[0], &field.umas[1]);
        // `run_comparison` measures the gap at the shorter of the two recorded runs, before any
        // padding to a common length.
        let m = t0.recorded_ticks.min(t1.recorded_ticks);
        assert!(m > 0, "traces recorded");
        let gap = (t1.pos[m - 1] - t0.pos[m - 1]) as f64 / 2.5;
        assert!(
            (gap - cmp.gaps[0]).abs() < 1e-3,
            "gap {gap:.6} vs comparison {:.6}",
            cmp.gaps[0]
        );
        assert!(
            (field.finish_times[0] - cmp.umas[0].mean_time).abs() < 1e-9
                && (field.finish_times[1] - cmp.umas[1].mean_time).abs() < 1e-9,
            "finish times {:?} vs {:?}",
            field.finish_times,
            [cmp.umas[0].mean_time, cmp.umas[1].mean_time]
        );
    }

    /// A nine-uma field produces nine equally long, finite, monotone traces and an order that
    /// agrees with the finish times.
    #[test]
    fn nine_uma_field_is_consistent() {
        let d = data();
        let course = Arc::new(d.courses[&10506].clone());
        let race = race_params(1, 1, 4, 2, None);
        let field: Vec<FieldUma> = (0..9)
            .map(|i| {
                let mut u = build(900.0, Vec::new());
                u.outfit = None;
                u.desc.speed = 1000.0 + 20.0 * i as f64;
                u.desc.strategy = 1 + (i % 4) as i32;
                uma(i, u)
            })
            .collect();
        let opts = SimOptions {
            samples: 1,
            seed: 12345.0,
            ..Default::default()
        };
        let r = run_field(&d, &course, &race, &field, &opts, None);
        assert_eq!(r.umas.len(), 9);
        let len = r.umas[0].pos.len();
        assert!(len > 100, "one race of {len} ticks");
        for t in &r.umas {
            assert_eq!(t.pos.len(), len);
            assert_eq!(t.speed.len(), len);
            assert_eq!(t.lane.len(), len);
            assert_eq!(t.hp.len(), len);
            assert!(t.pos.iter().all(|p| p.is_finite()));
            assert!(t.pos.windows(2).all(|w| w[0] <= w[1]));
            assert!(t.speed.iter().all(|s| s.is_finite() && *s >= 0.0));
            assert!(t.lane.iter().all(|l| l.is_finite() && *l >= 0.0));
            assert!((0..=8).contains(&t.gate_lane));
            assert!(t.finish_time > 0.0);
        }
        assert_eq!(r.order.len(), 9);
        let mut slots = r.order.clone();
        slots.sort_unstable();
        assert_eq!(slots, (0..9).collect::<Vec<_>>());
        let times: Vec<f64> = r.order.iter().map(|&s| r.finish_times[s]).collect();
        assert!(times.windows(2).all(|w| w[0] <= w[1]));
    }
}
