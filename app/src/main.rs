#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! UmaYu: account-aware Uma Musume knowledge base, planner and results log.
//!
//! Usage: `umayu [path-to-UmaYu-folder]`. Without a path it searches upward from the
//! current dir and the exe for `account/support_cards.md`.

#[macro_use]
mod lang;
mod agent;
mod ai_search;
mod ai_security;
mod ai_thinking;
mod ask;
mod ask_beta_ui;
mod ask_commandcode;
mod ask_gemini;
mod ask_history;
mod ask_log;
mod ask_media;
mod ask_opencode;
mod ask_rich;
mod ask_watchdog;
mod base64_util;
mod career;
mod charts;
mod collection_kit;
mod course_notes;
mod data;
mod deck_advisor;
mod deck_card_ui;
mod digest;
mod event_banners;
mod factory_reset;
mod gameaudio;
mod gamelive;
mod home;
mod inheritance;
mod knowledge;
mod lifecycle;
mod live;
mod meta;
mod notes;
mod notifications;
mod onboarding;
mod onboarding_grid;
mod paste;
mod plan_sim;
mod plugin_gate;
mod profile;
mod process_hardening;
mod race3d;
mod recommend;
mod secret_vault;
mod settings;
mod settings_page;
#[macro_use]
mod music_player_ui;
mod shortcuts;
mod sim;
mod single_instance;
mod skill_opt;
mod skill_pick;
mod skill_text;
mod tab_card_gallery;
mod tab_cards;
mod tab_career;
mod tab_collection;
mod tab_live;
mod tab_music;
mod tab_overview;
mod tab_planner;
mod tab_results;
mod tab_sim;
mod tab_skills;
mod tab_umas;
mod theme;
mod time_sync;
mod tray;
mod ui_util;
mod uma_profile;
mod umamoe;
mod win32;
mod window_layout;

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use data::{Roster, Source, SupportCard, Uma};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, vec2};
use knowledge::{Knowledge, SkillSource};
use ui_util::{semibold, tier_color};

/// Window icon: Special Week's portrait, embedded so the exe has it anywhere.
/// The app icon, decoded once per process.
///
/// The `Arc` identity matters: `egui` compares icons with `Arc::ptr_eq` every frame, so a fresh
/// decode would fire `ViewportCommand::Icon` (a Win32 `CreateIcon` + `WM_SETICON`) on every
/// window every frame.
pub(crate) fn window_icon() -> Option<std::sync::Arc<egui::IconData>> {
    static ICON: std::sync::OnceLock<Option<std::sync::Arc<egui::IconData>>> =
        std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        let img = image::load_from_memory_with_format(
            include_bytes!("../assets/umas/100101.webp"),
            image::ImageFormat::WebP,
        )
        .ok()?;
        let rgba = img.into_rgba8();
        Some(std::sync::Arc::new(egui::IconData {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        }))
    })
    .clone()
}

/// Whether this launch asked to start hidden in the system tray (`--background` / `--tray`),
/// which is what the Windows login entry passes.
fn background_launch(args: &[std::ffi::OsString]) -> bool {
    args.iter().any(|a| {
        let arg = a.to_string_lossy();
        arg == win32::BACKGROUND_ARG || arg == win32::BACKGROUND_ARG_ALIAS
    })
}

/// Rewrites the Windows startup entry when the setting is on but the registered command no
/// longer matches this executable (a portable copy that moved, a new install path).
fn repair_startup_entry() {
    if settings::get("autostart_background").and_then(|v| v.as_bool()) != Some(true) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let expected = win32::startup_command(&exe);
    if win32::startup_registry_read().as_deref() != Some(expected.as_str()) {
        let _ = win32::startup_registry_set(&exe);
    }
}

fn main() -> eframe::Result {
    let _ = process_hardening::apply_startup_hardening();
    settings::migrate_appdata();

    // `umayu --simulate plans/<plan>.md`: race the plan (1000 runs, same setup as the Planner's
    // Simulate button), write its ## Simulation section, and exit without opening a window.
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "--simulate") {
        let plan = args.get(1).map(PathBuf::from);
        let root = data::find_root(
            plan.as_ref()
                .and_then(|p| p.parent().map(Path::to_path_buf)),
        );
        let result = plan
            .ok_or_else(|| "usage: umayu --simulate <plan.md>".to_string())
            .and_then(|p| App::new(root).simulate_plan_file(&p));
        let (msg, code) = match result {
            Ok(m) => (m, 0),
            Err(e) => (e, 1),
        };
        // A windowed exe has no console; leave the outcome next to the plan as well.
        if let Some(p) = args.get(1) {
            let _ = std::fs::write(Path::new(p).with_extension("simulate.log"), &msg);
        }
        println!("{msg}");
        std::process::exit(code);
    }
    // `umayu --mcp [folder]`: the assistant's tools as an MCP server on stdin/stdout, for
    // OpenCode (the Ask tab starts it), Claude Code or Claude Desktop. No window.
    if args.first().is_some_and(|a| a == "--mcp") {
        let root = data::find_root(args.get(1).map(PathBuf::from));
        let stdin = std::io::stdin();
        let result = agent::mcp::serve(stdin.lock(), std::io::stdout(), move || {
            agent::mcp::headless_app(root)
        });
        std::process::exit(i32::from(result.is_err()));
    }
    // `umayu --export-profile [name]`: save the account to profiles/<name>-<date>.umalord.json.
    // `umayu --start-over [name]`: back the account up to profiles/backups/, then empty it.
    if let Some(cmd) = args
        .first()
        .and_then(|a| a.to_str())
        .filter(|a| matches!(*a, "--export-profile" | "--start-over"))
    {
        let name = args.get(1).map(|a| a.to_string_lossy().to_string());
        let result = data::find_root(None)
            .ok_or_else(|| "UmaYu folder not found.".to_string())
            .and_then(|root| {
                let current = Roster::load(Some(&root))
                    .0
                    .profile
                    .unwrap_or_else(|| "My account".into());
                if cmd == "--export-profile" {
                    profile::export(
                        &root,
                        name.as_deref().unwrap_or(&current),
                        &ui_util::local_today(),
                    )
                    .map(|p| format!("Saved {}", p.display()))
                } else {
                    profile::start_over(&root, name.as_deref().unwrap_or(""), &profile::stamp())
                        .map(|b| {
                            b.map_or(
                                "Nothing to back up; the account is empty now.".into(),
                                |p| {
                                    format!(
                                        "Backed up to {}; the account is empty now.",
                                        p.display()
                                    )
                                },
                            )
                        })
                }
            });
        let (msg, code) = match result {
            Ok(m) => (m, 0),
            Err(e) => (e, 1),
        };
        println!("{msg}");
        std::process::exit(code);
    }
    // Single-instance guard, GUI path only: the submodes above exited already, and the
    // headless screenshot pipeline (UMALORD_SCREENSHOT) must run next to a live app. The
    // first copy keeps the mutex for its lifetime and listens for activate requests; a
    // second copy wakes the running one, tells the user and exits before any tray icon.
    // A login launch is the exception: it leaves silently, so Windows never shows a dialog at
    // sign-in and a running copy is not dragged to the front.
    let background = background_launch(&args);
    let activate_flag = if std::env::var_os("UMALORD_SCREENSHOT").is_some() {
        None
    } else if single_instance::acquire() {
        Some(single_instance::spawn_activate_listener())
    } else if background {
        std::process::exit(0);
    } else {
        let signaled = single_instance::notify_existing();
        single_instance::alert_already_running(signaled);
        std::process::exit(0);
    };
    // A portable copy that moved keeps its login entry valid.
    if std::env::var_os("UMALORD_SCREENSHOT").is_none() {
        repair_startup_entry();
    }
    let first_arg_path = args.first().and_then(|a| {
        let s = a.to_string_lossy();
        if s.starts_with('?') || s.starts_with("umayu:") || s.starts_with("--") {
            None
        } else {
            Some(PathBuf::from(a))
        }
    });
    let root = data::find_root(first_arg_path);
    // UMALORD_WINDOW=WxH overrides the start size (dev aid for full-page screenshots). Otherwise
    // the window layout engine sizes and centres the window for the detected desktop, so a
    // 1366×768 laptop, a 1080p screen at 150 % DPI and an ultrawide all get a fitting window.
    let override_size = std::env::var("UMALORD_WINDOW").ok().and_then(|s| {
        s.split_once('x')
            .and_then(|(w, h)| Some([w.trim().parse().ok()?, h.trim().parse().ok()?]))
    });
    let arranged = window_layout::WindowLayoutManager::initial_main_viewport();
    let size = override_size
        .or_else(|| arranged.map(|(size, _)| [size.x, size.y]))
        .unwrap_or([1400.0, 900.0]);
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("UmaYu")
        .with_inner_size(size)
        .with_min_inner_size([
            window_layout::MAIN_APP_MIN_LOGICAL.0,
            window_layout::MAIN_APP_MIN_LOGICAL.1,
        ]);
    if let Some((_, pos)) = arranged {
        viewport = viewport.with_position(pos);
    }
    if let Some(icon) = window_icon() {
        viewport = viewport.with_icon(icon);
    }
    // A login launch has no window to show: it opens straight into the tray.
    let start_hidden = background && std::env::var_os("UMALORD_SCREENSHOT").is_none();
    if start_hidden {
        viewport = viewport.with_visible(false);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "UmaYu",
        options,
        Box::new(move |cc| {
            egui_extras::install_image_loaders(&cc.egui_ctx);
            let interactive = std::env::var_os("UMALORD_SCREENSHOT").is_none();
            let mut app = if interactive {
                App::new_shell(root)
            } else {
                App::new(root)
            };
            app.single_instance_flag = activate_flag;
            // A profile shown with UMALORD_PROFILE isn't the account: keep the digest of the real one.
            // The interactive splash-shell boot writes it on its background worker instead.
            if !interactive && std::env::var_os("UMALORD_PROFILE").is_none() {
                app.write_digest();
            }
            theme::install(&cc.egui_ctx, app.mode);
            theme::set_compact(&cc.egui_ctx, app.compact);
            // Windows attributes UmaYu's toasts through this per-user AppUserModelId.
            if app.screenshot_to.is_none() {
                notifications::register_identity();
            }
            if (app.ui_scale - 1.0).abs() > 0.001 {
                cc.egui_ctx.set_zoom_factor(app.ui_scale);
            }
            // The tray icon, unless the headless screenshot pipeline runs (its Close must go
            // through instead of being intercepted as a hide-to-tray). A login launch always
            // gets one, even with the tray switched off, so the hidden app stays reachable.
            if app.screenshot_to.is_none() && (app.tray_enabled || start_hidden) {
                app.init_tray(&cc.egui_ctx);
            }
            // The window was created hidden: the app is already in the tray.
            if start_hidden {
                app.tray_window_hidden = true;
                app.startup_hide_pending = true;
            }
            Ok(Box::new(app))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app() -> App {
        App::for_tests()
    }

    #[test]
    fn art_uri_falls_back_to_appdata_uma_cache() {
        let mut a = app();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "umayu-art-uri-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        a.uma_art.insert(100101);
        let bundled = a.art_uri_with_cache("umas", 100101, Some(&dir)).unwrap();
        assert!(bundled.ends_with("/app/assets/umas/100101.webp"), "{bundled}");
        std::fs::write(dir.join("106501.webp"), b"x").unwrap();
        a.uma_art.insert(106501);
        let cached = a.art_uri_with_cache("umas", 106501, Some(&dir)).unwrap();
        assert!(cached.starts_with("file:///") && cached.ends_with("/106501.webp"), "{cached}");
        a.uma_art.remove(&106501);
        assert!(a.art_uri_with_cache("umas", 106501, Some(&dir)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every Ask tool runs against the real files and returns something useful.
    #[test]
    fn ask_tools_answer_from_real_data() {
        let a = app();
        let ok = |name: &str, input: serde_json::Value| {
            a.run_tool(name, &input)
                .unwrap_or_else(|e| panic!("{name}: {e}"))
        };
        let long = ok("find_umas", json!({"distance": "Long", "style": "Pace"}));
        assert!(long.contains("Narita Brian"), "{long}");
        let oguri = ok("get_uma", json!({"query": "Oguri Cap [Starlight Beat]"}));
        assert!(
            oguri.contains("Owned: yes, 5★, potential 5") && oguri.contains("Unique:"),
            "{oguri}"
        );
        let kita = ok("get_card", json!({"query": "Kitasan Black"}));
        assert!(
            kita.contains("Owned: yes, LB4 Lv50") && kita.contains("Skill hints"),
            "{kita}"
        );
        let skills = ok(
            "search_skills",
            json!({"query": "corner", "owned_only": true}),
        );
        assert!(skills.contains("[available to you]"), "{skills}");
        assert!(ok("get_skill", json!({"query": "Homestretch Haste"})).contains("Sources:"));
        assert!(ok("find_races", json!({"query": "Arima"})).contains("Nakayama"));
        assert!(ok("list_notes", json!({})).contains("insights.md"));
        assert!(ok("read_note", json!({"path": "insights.md"})).contains("Current opinions"));
        assert!(
            a.run_tool("read_note", &json!({"path": "../secret.md"}))
                .is_err()
        );
        // Two Fuji Kiseki outfits are owned: single-ID lookup errors while get_uma lists candidates.
        let fuji_err = a.find_uma_id("Fuji Kiseki").unwrap_err();
        assert!(
            fuji_err.contains("Shooting Star Revue") && fuji_err.contains("Succès Étoilé"),
            "{fuji_err}"
        );
        let fuji = ok("get_uma", json!({"query": "Fuji Kiseki"}));
        assert!(
            fuji.contains("Multiple trainees match 'Fuji Kiseki'")
                && fuji.contains("Shooting Star Revue")
                && fuji.contains("Succès Étoilé"),
            "{fuji}"
        );
    }

    /// A saved plan's markdown carries its data block, which loads back into the same plan.
    /// Auto-pick always picks: without a course (so no skill simulation) it uses estimates and
    /// says why; with one it picks at once, then again from the simulated gains.
    #[test]
    fn auto_pick_picks_with_or_without_a_simulation() {
        let ctx = egui::Context::default();
        let mut a = app();
        a.planner.demo(&a.roster, &a.kb, 100601);
        assert!(
            a.plan_race_setup().course.is_none(),
            "the demo plan has no course"
        );
        assert!(
            a.start_skill_values(&ctx, true).is_err(),
            "no course, so the skill simulation can't run"
        );
        let msg = a.auto_pick_skills();
        assert!(!a.planner.plan.skills.is_empty(), "{msg}");
        let cm =
            a.kb.upcoming_cms("2026-10-17")
                .first()
                .copied()
                .cloned()
                .expect("an upcoming CM");
        a.planner.plan.apply_cm(&a.kb, &cm);
        a.planner.plan.skills.clear();
        a.start_skill_values(&ctx, true).unwrap();
        let start = std::time::Instant::now();
        while a.planner.skill_job.is_some() {
            assert!(
                start.elapsed().as_secs() < 120,
                "skill simulation never finished"
            );
            a.planner_poll(&ctx);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (msg, warn) = a
            .planner
            .skill_status
            .clone()
            .expect("a status line under Step 5");
        assert!(!warn && msg.contains("Picked"), "{msg}");
        assert!(!a.planner.plan.skills.is_empty(), "{msg}");
        assert!(
            a.chosen_cost(&a.planner.plan.skills, a.plan_career().as_ref())
                <= a.sp_budget().unwrap() + 5.0
        );
        // ✨ Auto-pick: a quick pick at once, then the optimiser in the background.
        a.auto_pick(&ctx);
        assert!(a.planner.pick_job.is_some(), "{:?}", a.planner.skill_status);
        let start = std::time::Instant::now();
        while a.planner.pick_job.is_some() {
            assert!(start.elapsed().as_secs() < 120, "auto-pick never finished");
            a.pick_poll(&ctx);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (msg, warn) = a
            .planner
            .skill_status
            .clone()
            .expect("a status line under Step 5");
        assert!(!warn && msg.contains("Picked"), "{msg}");
        let out = a
            .current_pick()
            .expect("the result is for this plan")
            .clone();
        assert_eq!(a.planner.plan.skills, out.chosen);
        assert!(out.verify.is_some() && !out.marginal.is_empty());
        assert!(
            a.chosen_cost(&a.planner.plan.skills, a.plan_career().as_ref())
                <= a.pick_budget().unwrap() + 5.0
        );
    }

    /// For CM 21 the meta sheet's cards and skills come first.
    #[test]
    fn meta_sheet_picks_come_first() {
        let mut a = app();
        a.planner.demo(&a.roster, &a.kb, 100601); // Oguri Cap, Pace
        let cm =
            a.kb.umalator_presets
                .iter()
                .find(|e| e.is_cm() && e.id == 21)
                .cloned()
                .expect("CM 21 preset");
        a.planner.plan.apply_cm(&a.kb, &cm);
        a.planner.plan.style = knowledge::Style::Pace;
        let label = a.plan_meta_label().expect("pvp_meta.json has CM 21");
        assert_eq!(label, "CM 21 Capricorn Cup · Pace");
        // Light Hello is in every CM 21 Pace deck.
        let meta = a.plan_card_meta();
        assert!(
            meta.owned
                .get(&30052)
                .is_some_and(|(w, _)| meta::meta_rank(*w) == 3),
            "{:?}",
            meta.owned.get(&30052)
        );
        // The sheet's owned Pace trainees for CM 21 lead the best fits.
        let first = a.trainee_candidates()[0];
        assert!(
            a.plan_meta_trainees().contains(&first),
            "best fit {first} isn't one of the sheet's"
        );
        let picks = a.recommend_deck(true);
        for p in &picks {
            eprintln!(
                "{:4.1} {:6.0} {} — {}",
                p.meta, p.score, a.kb.cards[&p.id].uma, p.reason
            );
        }
        // In every slot's ranking the sheet's picks come first, strongest backing first.
        for slot in 0..6 {
            let ranks: Vec<u8> = a
                .slot_candidates(slot)
                .iter()
                .map(|c| meta::meta_rank(c.meta))
                .collect();
            assert!(
                ranks.windows(2).all(|w| w[0] >= w[1]),
                "slot {slot}: {ranks:?}"
            );
        }
        assert!(
            picks.iter().filter(|p| p.meta > 0.0).count() >= 4,
            "most of the deck should come from the sheet's CM 21 Pace decks"
        );
        let skills = a.plan_meta_skills();
        let ids: Vec<u32> = a.plan_skill_candidates().into_keys().collect();
        let offered: Vec<u32> = ids
            .iter()
            .copied()
            .filter(|s| skills.get(s).is_some_and(|(w, _)| *w >= 1.0))
            .collect();
        // ★ skills come first only with the meta influence at Strong (the default is a tie-break).
        a.planner.plan.meta_influence = skill_opt::MetaInfluence::Strong;
        let chosen = a.recommend_skills(&ids);
        eprintln!(
            "meta skills on offer: {:?}",
            offered
                .iter()
                .map(|s| a.kb.skill_name(*s))
                .collect::<Vec<_>>()
        );
        eprintln!(
            "chosen: {:?}",
            chosen
                .iter()
                .map(|s| a.kb.skill_name(*s))
                .collect::<Vec<_>>()
        );
        for s in &offered {
            // Skills the simulator can't value (debuffs, position skills) are left to the user.
            if a.can_activate_on_plan(*s) != Some(false) && a.skill_unsimulated(*s).is_none() {
                let gold_or_white = chosen.iter().any(|c| c / 10 == s / 10);
                assert!(
                    gold_or_white,
                    "{} is recommended and on offer but wasn't picked",
                    a.kb.skill_name(*s)
                );
            }
        }
        // Off: the sheet doesn't count at all.
        a.planner.plan.meta_influence = skill_opt::MetaInfluence::Off;
        assert_eq!(a.recommend_skills(&ids), a.recommend_skills_with(&ids, 0.0));
    }

    #[test]
    fn plan_markdown_round_trips() {
        let mut a = app();
        a.planner.demo(&a.roster, &a.kb, 101601);
        a.planner.plan.title = "Test plan".into();
        let md = a.plan_markdown(None);
        for section in [
            "## Goal",
            "## Trainee",
            "## Deck",
            "## Skills to buy",
            "## Simulation",
            "## Recommendation",
        ] {
            assert!(md.contains(section), "missing {section}");
        }
        let json = md
            .split("<!-- umalord-plan")
            .nth(1)
            .and_then(|t| t.split("-->").next())
            .unwrap();
        let back: tab_planner::Plan = serde_json::from_str(json).unwrap();
        assert_eq!(back.trainee, Some(101601));
        assert_eq!(back.deck, a.planner.plan.deck);
    }

    /// `umalord --simulate <plan>` races a saved plan and fills its ## Simulation section.
    #[test]
    fn simulates_a_saved_plan() {
        let mut a = app();
        a.planner.demo(&a.roster, &a.kb, 100601);
        let cm =
            a.kb.umalator_presets
                .iter()
                .find(|e| e.course == 10506)
                .cloned()
                .expect("a Nakayama 2500 preset");
        a.planner.plan.apply_cm(&a.kb, &cm);
        a.planner.plan.skills = vec![200512];
        a.planner.plan.title = "Headless test".into();
        let path = std::env::temp_dir().join(format!("umalord-test-{}.md", std::process::id()));
        std::fs::write(&path, a.plan_markdown(None)).unwrap();
        let msg = app().simulate_plan_file(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(msg.contains("Gap"), "{msg}");
        assert!(
            text.contains("Gap, Uma 2 ahead of Uma 1 in lengths")
                && text.contains("https://umalator.app/#"),
            "{text}"
        );
        assert!(
            text.contains("## Recommendation") && text.contains("<!-- umalord-plan"),
            "the rest of the plan stays"
        );
        assert!(!text.contains("Not run yet"));
    }

    /// The Umalator build only carries skill ids Umalator knows.
    #[test]
    fn umalator_build_is_pasteable() {
        let mut a = app();
        a.planner.demo(&a.roster, &a.kb, 101601);
        // 300011 is a scenario skill that umalator.app doesn't have.
        a.planner.plan.skills = vec![200512, 101601111, 300011];
        let (json, dropped) = a.umalator_build().unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["outfitId"], "101601");
        assert_eq!(v["strategy"], "Senkou");
        let skills: Vec<&str> = v["skills"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s.as_str())
            .collect();
        assert!(skills.contains(&"200512"));
        assert!(
            skills.contains(&"101601111"),
            "umalator.app loads evolved skills"
        );
        assert!(!skills.contains(&"300011"));
        assert_eq!(dropped.len(), 1);
    }

    /// The state inside a umalator.app share link.
    fn decode_link(link: &str) -> serde_json::Value {
        use std::io::Read;
        let hash = link
            .strip_prefix("https://umalator.app/#")
            .expect("umalator.app link");
        let b64 = hash
            .replace("%2B", "+")
            .replace("%2F", "/")
            .replace("%3D", "=");
        const B64: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let sextets: Vec<u32> = b64
            .trim_end_matches('=')
            .bytes()
            .map(|c| B64.find(c as char).unwrap() as u32)
            .collect();
        let mut gz = Vec::new();
        for q in sextets.chunks(4) {
            let n = q
                .iter()
                .enumerate()
                .fold(0, |n, (i, s)| n | s << (18 - 6 * i));
            gz.extend((0..q.len() - 1).map(|i| (n >> (16 - 8 * i)) as u8));
        }
        let mut text = String::new();
        flate2::read::GzDecoder::new(&gz[..])
            .read_to_string(&mut text)
            .unwrap();
        serde_json::from_str(&text).unwrap()
    }

    /// Frame times per tab, headless: `cargo test --release frame_times -- --ignored --nocapture`.
    /// The planner runs with a full recommended deck, the case that used to be slowest.
    #[test]
    #[ignore]
    fn frame_times() {
        let t0 = std::time::Instant::now();
        let mut a = app();
        eprintln!("App::new {:>7.1} ms", t0.elapsed().as_secs_f64() * 1e3);
        let ctx = egui::Context::default();
        theme::install(&ctx, theme::Mode::Dark);
        a.planner.demo(&a.roster, &a.kb, 101601);
        a.recommend_deck(true);
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(1400.0, 900.0),
            )),
            ..Default::default()
        };
        let pages = [
            (Tab::Home, None, None),
            (Tab::Collection, Some(CollectionTab::Umas), None),
            (Tab::Collection, Some(CollectionTab::Cards), None),
            (Tab::Collection, Some(CollectionTab::Skills), None),
            (Tab::Career, None, Some(CareerTab::Plan)),
            (Tab::Career, None, Some(CareerTab::Race)),
            (Tab::Career, None, Some(CareerTab::Results)),
            (Tab::Ask, None, None),
        ];
        for (tab, sub, career) in pages {
            a.tab = tab;
            if let Some(sub) = sub {
                a.collection_tab = sub;
            }
            if let Some(career) = career {
                a.career_tab = career;
            }
            let mut times = Vec::new();
            for _ in 0..6 {
                let t = std::time::Instant::now();
                let _ = crate::ui_util::test_frame(&ctx, input(), |ui| a.frame(ui));
                times.push(t.elapsed().as_secs_f64() * 1e3);
            }
            let steady = times[1..].iter().sum::<f64>() / (times.len() - 1) as f64;
            let name = sub
                .map(|s| format!("{s:?}"))
                .or(career.map(|c| format!("{c:?}")))
                .unwrap_or(format!("{tab:?}"));
            eprintln!(
                "{name:<10} first {:>7.1} ms · then {:>6.2} ms/frame",
                times[0], steady
            );
        }
        a.planner.plan.target[0] += 10;
        let t = std::time::Instant::now();
        let _ = a.plan_career();
        eprintln!(
            "plan_career after a target edit {:>7.1} ms",
            t.elapsed().as_secs_f64() * 1e3
        );
        let t = std::time::Instant::now();
        let _ = a.slot_candidates(0);
        eprintln!(
            "one slot ranking {:>7.1} ms",
            t.elapsed().as_secs_f64() * 1e3
        );
    }

    /// Searching a Collection list and then clearing the search brings the whole list back.
    #[test]
    fn clearing_a_search_restores_the_list() {
        let mut a = app();
        let ctx = egui::Context::default();
        theme::install(&ctx, theme::Mode::Dark);
        a.tab = Tab::Collection;
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                vec2(1400.0, 900.0),
            )),
            ..Default::default()
        };
        // Text drawn on screen, as a rough count of what the list shows.
        let texts = |a: &mut App| {
            let mut n = 0;
            for _ in 0..3 {
                let out = crate::ui_util::test_frame(&ctx, input(), |ui| a.frame(ui));
                n = out
                    .shapes
                    .iter()
                    .filter(|s| matches!(s.shape, egui::Shape::Text(_)))
                    .count();
            }
            n
        };
        for sub in [
            CollectionTab::Umas,
            CollectionTab::Cards,
            CollectionTab::Skills,
        ] {
            a.collection_tab = sub;
            let before = texts(&mut a);
            let set = |a: &mut App, q: &str| match sub {
                CollectionTab::Umas => a.umas.search = q.into(),
                CollectionTab::Cards => a.cards.search = q.into(),
                CollectionTab::Skills => a.skills.search = q.into(),
            };
            for q in ["o", "og", "ogu", "og", "o", ""] {
                set(&mut a, q);
                texts(&mut a);
            }
            let after = texts(&mut a);
            eprintln!("{sub:?}: {before} texts before, {after} after");
            assert_eq!(
                before, after,
                "{sub:?} list didn't come back after clearing the search"
            );
        }
    }

    /// A plan saved against Umalator's guess (2026-10-25, course 10701, no cup name) still links
    /// to the Capricorn Cup once the official news moves it to 2026-10-31, and the skills that CM
    /// turns off can't activate and are never picked.
    #[test]
    fn old_plans_find_their_cm_after_live_data() {
        let mut a = app();
        let fixture = |n: &str| {
            std::fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures")
                    .join(n),
            )
            .unwrap()
        };
        a.live.data = Some(live::LiveData {
            announcements: live::parse_news(&fixture("news_sample.json")).unwrap(),
            umalator_presets: live::parse_umalator_presets(&fixture("umalator_presets_sample.js")),
            ..Default::default()
        });
        a.apply_live();
        a.planner.demo(&a.roster, &a.kb, 100601);
        let old: tab_planner::Plan = serde_json::from_str(
            r#"{"title":"old","cm_date":"2026-10-25","umalator_course":10701,"conditions":"Firm"}"#,
        )
        .unwrap();
        assert_eq!(old.cm_name, None, "plans saved before cm_name existed load");
        a.planner.plan.cm_date = old.cm_date;
        a.planner.plan.umalator_course = old.umalator_course;
        a.planner.plan.cm_name = None;
        let cm = a.plan_cm().cloned().expect("still linked");
        assert_eq!(
            (cm.name.as_str(), cm.date.as_str(), cm.announced),
            ("Capricorn Cup", "2026-10-31", true)
        );
        assert!(a.plan_disabled_for(&a.planner.plan, 202231), "Night Races ◎");
        assert_eq!(a.can_activate_on_plan(202231), Some(false));
        let picks = a.recommend_skills(&[202231, 202232, 202233, 200512]);
        assert!(
            picks.iter().all(|s| !cm.disabled_skills.contains(s)),
            "{picks:?}"
        );
        a.planner.plan.apply_cm(&a.kb, &cm);
        assert_eq!(a.planner.plan.cm_name.as_deref(), Some("Capricorn Cup"));
        assert!(
            a.plan_markdown(None)
                .contains("- Won't activate in this CM: Night Races ◎")
        );
        // Home shows it as the next CM in the week before.
        assert_eq!(
            a.kb.upcoming_cms("2026-10-20")
                .first()
                .map(|e| e.name.as_str()),
            Some("Capricorn Cup")
        );
        // And while it runs: Sagittarius started 2026-10-10 and ends 2026-10-16.
        assert_eq!(
            a.kb.upcoming_cms("2026-10-13")
                .first()
                .map(|e| e.name.as_str()),
            Some("Sagittarius Cup")
        );
    }

    /// The umalator.app link decodes back to both builds, the course and the plan's conditions.
    #[test]
    fn umalator_link_round_trips() {
        let mut a = app();
        a.planner.demo(&a.roster, &a.kb, 101601);
        // Mile Championship: Kyoto 1600m has inner and outer layouts.
        a.planner.plan.course =
            a.kb.races
                .iter()
                .find(|r| r.name == "Mile Championship")
                .map(|r| r.id);
        a.planner.plan.conditions = "Soft · Rainy".into();
        let (link, notes) = a.umalator_link().unwrap();
        let v = decode_link(&link);
        assert_eq!(v["uma1"]["outfitId"], "101601");
        assert_eq!(v["uma1"], v["uma2"]);
        assert!(
            [10804, 10805].contains(&v["courseId"].as_u64().unwrap()),
            "a Kyoto 1600m course"
        );
        assert!(
            notes.iter().any(|n| n.contains("layout")),
            "inner/outer is flagged: {notes:?}"
        );
        assert_eq!(
            (v["ground"].as_u64(), v["weather"].as_u64()),
            (Some(3), Some(3))
        );
        // An exact Umalator course id (as a CM preset sets) wins over the guess.
        a.planner.plan.umalator_course = Some(10805);
        let (link, notes) = a.umalator_link().unwrap();
        assert_eq!(decode_link(&link)["courseId"], 10805);
        assert!(!notes.iter().any(|n| n.contains("layout")), "{notes:?}");
    }

    /// Picking a Champions Meeting preset fills the goal, and Open Umalator uses its exact course.
    #[test]
    fn cm_preset_fills_the_plan() {
        let mut a = app();
        a.planner.demo(&a.roster, &a.kb, 101601);
        // Sagittarius Cup 2026-10-04: Nakayama Turf 2500m (inner), Good · Cloudy · Winter.
        let upcoming = a.kb.upcoming_cms("2026-10-01");
        let e = upcoming
            .first()
            .copied()
            .cloned()
            .expect("CM presets in umalator.json");
        assert_eq!(
            (e.name.as_str(), e.date.as_str(), e.course),
            ("Sagittarius Cup", "2026-10-04", 10506)
        );
        assert!(
            upcoming.windows(2).all(|w| w[0].date <= w[1].date),
            "soonest first"
        );
        assert!(
            upcoming
                .iter()
                .all(|u| u.is_cm() && !u.course_name.is_empty() && !u.conditions.is_empty())
        );

        a.planner.plan.conditions = "Heavy · night race".into();
        a.planner.plan.distance = knowledge::Distance::Sprint;
        assert_eq!(a.planner.plan.apply_cm(&a.kb, &e), None);
        let p = &a.planner.plan;
        assert_eq!(
            p.conditions, "Good · Cloudy · Winter · night race",
            "chip format, free text kept"
        );
        assert_eq!(
            (p.distance, p.surface),
            (knowledge::Distance::Long, knowledge::Surface::Turf)
        );
        assert_eq!(
            (p.cm_date.as_deref(), p.umalator_course),
            (Some("2026-10-04"), Some(10506))
        );
        let race =
            a.kb.races
                .iter()
                .find(|r| Some(r.id) == p.course)
                .expect("a race on the CM course");
        assert_eq!(
            (race.track.as_str(), race.distance, race.surface.as_str()),
            ("Nakayama", 2500, "Turf")
        );
        assert!(
            race.name.contains("Sagittarius Cup") && !race.name.contains("Finals"),
            "{}",
            race.name
        );
        // Picking it again doesn't toggle the conditions off.
        a.planner.plan.apply_cm(&a.kb, &e);
        assert_eq!(
            a.planner.plan.conditions,
            "Good · Cloudy · Winter · night race"
        );

        let (link, notes) = a.umalator_link().unwrap();
        let v = decode_link(&link);
        assert_eq!(v["courseId"], 10506);
        assert_eq!(
            (
                v["ground"].as_u64(),
                v["weather"].as_u64(),
                v["season"].as_u64(),
                v["time"].as_u64()
            ),
            (Some(2), Some(2), Some(4), Some(2))
        );
        assert!(!notes.iter().any(|n| n.contains("layout")), "{notes:?}");
        assert!(
            a.plan_markdown(None)
                .contains("- Champions Meeting: Sagittarius Cup (2026-10-04)")
        );

        // Plans saved before these fields existed still load.
        let old: tab_planner::Plan =
            serde_json::from_str(r#"{"title":"old","course":1023,"conditions":"Firm"}"#).unwrap();
        assert_eq!(
            (old.cm_date, old.umalator_course, old.course),
            (None, None, Some(1023))
        );
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Tab {
    Home,
    /// Umas, support cards and skills, as sub-tabs.
    Collection,
    /// The renamed Encyclopedia tab: every support card and Umamusume profile with instant search.
    CardGallery,
    /// Planner, race sim and results, as sub-tabs.
    Career,
    Ask,
    /// The notes and data files: not in the top bar, opened from Settings (`App::open_notes`).
    Notes,
    /// Game audio library: Files browser, Jukebox, and Live player.
    Music,
    /// Winning Live concert viewer: Studio and Songs sub-tabs.
    Live,
}

/// The Career tab's sub-tabs, in the order a career goes: plan it, race it, log it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum CareerTab {
    Plan,
    Race,
    Results,
}

impl CareerTab {
    /// Icon, label and what the page is for.
    pub(crate) fn info(self) -> (&'static str, &'static str, &'static str) {
        match self {
            CareerTab::Plan => (
                "📋",
                "Plan",
                "Plan a career step by step: goal, trainee, deck of support cards, and skills to buy.",
            ),
            CareerTab::Race => (
                "🏁",
                "Race sim",
                "Race two builds against each other many times to see which one wins, and by how much.",
            ),
            CareerTab::Results => (
                "🏆",
                "Results",
                "Write down what really happened in careers and events, so plans can be checked against it.",
            ),
        }
    }
}
impl Tab {
    /// Identifier string for settings serialization and persistence.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Tab::Home => "home",
            Tab::Collection => "collection",
            Tab::CardGallery => "card_gallery",
            Tab::Career => "career",
            Tab::Ask => "ask",
            Tab::Notes => "notes",
            Tab::Music => "music",
            Tab::Live => "live",
        }
    }

    /// Resolve a tab from its settings key.
    pub(crate) fn from_key(k: &str) -> Option<Tab> {
        match k {
            "home" => Some(Tab::Home),
            "collection" => Some(Tab::Collection),
            "card_gallery" | "gallery" | "encyclopedia" => Some(Tab::CardGallery),
            "career" => Some(Tab::Career),
            "ask" => Some(Tab::Ask),
            "music" => Some(Tab::Music),
            "live" => Some(Tab::Live),
            _ => None,
        }
    }

    /// Icon, label and what the page is for, as the top bar and Help show them.
    pub(crate) fn info(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Tab::Home => (
                "🏠",
                "Home",
                "Your stable at a glance, the next Champions Meeting, and shortcuts to common jobs.",
            ),
            Tab::Collection => (
                "📚",
                "Collection",
                "Everything you own: umas and support cards, plus every skill in the game and where you can get it.",
            ),
            Tab::CardGallery => (
                "📖",
                "Encyclopedia",
                "Browse every support card and Umamusume profile, with deck recommendations and the inheritance advisor.",
            ),
            Tab::Career => (
                "🏇",
                "Career",
                "Plan a career, race the build against others in the simulator, and log what really happened.",
            ),
            Tab::Ask => (
                "💬",
                "Ask",
                "Ask questions about your account in plain English and get answers from your own data.",
            ),
            Tab::Notes => (
                "📝",
                "Notes",
                "Read the notes, plans and insights saved in this folder.",
            ),
            Tab::Music => (
                "🎵",
                "Music",
                "Game audio library: browse sound files, jukebox songs, and live music.",
            ),
            Tab::Live => (
                "🎬",
                "Live",
                "Winning Live concert viewer: customize stage lineup and costumes, and watch synchronized live performances.",
            ),
        }
    }
}

/// Game words the app uses, for the Help window. General terms only; numbers come from the data.
pub(crate) const GLOSSARY: &[(&str, &str)] = &[
    (
        "Uma, trainee",
        "A horse girl. You train one in each career; that uma is the trainee.",
    ),
    (
        "Outfit",
        "A version of an uma, like [Reeling in the Big One]. Each outfit has its own unique skill and aptitudes.",
    ),
    (
        "Stars ★",
        "An uma's star rank, 1 to 5. You raise it with shards, and it makes her stronger, including her unique skill.",
    ),
    (
        "Potential (P1–P5)",
        "Unlocks an uma's own skills in steps. At P5 all of them are available to buy.",
    ),
    (
        "Aptitude",
        "A letter grade, S down to G, for how well an uma runs on a surface (turf, dirt), a distance and a running style. A or better is what you want; lower grades slow her down.",
    ),
    (
        "Running style",
        "Front Runner leads from the start. Pace Chaser runs just behind the leaders. Late Surger waits mid-pack and moves up late. End Closer stays at the back and sprints at the end.",
    ),
    (
        "Stats",
        "Speed, Stamina, Power, Guts and Wit (wisdom). Training raises them during a career.",
    ),
    (
        "Growth",
        "A trainee's bonus to training gains in some stats, like Wit +20%.",
    ),
    (
        "Support card",
        "Up to six cards go with you into a career: five of yours and one borrowed. They boost training and teach skills.",
    ),
    (
        "Card types",
        "Speed, Stamina, Power, Guts and Wit cards help train that stat. Pal and Group cards work differently.",
    ),
    ("SSR, SR, R", "Card rarity, best first."),
    (
        "LB, limit break",
        "Merging copies of a card raises its level cap. LB0 is one copy; LB4, also called MLB, is fully limit broken.",
    ),
    ("MLB", "Max limit break (LB4): the card at full strength."),
    (
        "Card level",
        "Higher levels make a card's effects stronger, up to the cap its LB allows.",
    ),
    (
        "Friend card",
        "A card borrowed from another player for one career. It can be any card, at their LB.",
    ),
    (
        "Hint",
        "A card or event offering a skill at a discount. More hints for the same skill mean a bigger discount.",
    ),
    (
        "SP, skill points",
        "Earned during a career and spent on skills at the end.",
    ),
    (
        "White, gold skills",
        "Ordinary and stronger skills. A gold skill usually needs its white version first.",
    ),
    (
        "Unique skill",
        "Each outfit's own skill. As a parent, an uma can pass a weaker copy on.",
    ),
    (
        "Evolved skill",
        "A stronger version of a skill some umas can unlock during a career by meeting its conditions.",
    ),
    (
        "Sparks",
        "What a parent passes to the next trainee: blue for stats, pink for aptitudes, green for her unique skill, white for skills and races.",
    ),
    (
        "Parent",
        "A saved, finished uma used as a legacy for a new career. Two parents give their sparks.",
    ),
    (
        "Scenario",
        "The career's training mode, like URA Finale or Unity Cup. Each one trains differently.",
    ),
    (
        "Champions Meeting (CM)",
        "A monthly player-versus-player event on one course with set conditions.",
    ),
    (
        "Team Trials",
        "Races of your team of umas against other players' teams.",
    ),
    ("League of Heroes", "A ranked player-versus-player event."),
    (
        "Meta",
        "What most strong players currently run. The app's ★ marks come from a community sheet of PvP decks, umas and skills per Champions Meeting.",
    ),
    (
        "Lengths (L)",
        "How far ahead one uma finishes. One length is 2.5 m.",
    ),
    (
        "Full spurt",
        "Running the last stretch at top speed. It needs enough HP, which comes from Stamina.",
    ),
    (
        "Rushed",
        "When an uma gets over-eager mid-race and burns HP. Wit lowers the chance.",
    ),
    (
        "Conditions",
        "The ground (Firm to Heavy), weather and season of a race. Some skills only work in some conditions.",
    ),
    (
        "Unity Live",
        "External 3D concert renderer for Winning Live performances, featuring full dance choreography, camera timeline, lipsync, and stage effects.",
    ),
];

/// Every keyboard shortcut the app and the Live player understand lives in
/// [`shortcuts`], which Settings and Help both render.
///
/// The Collection tab's sub-tabs.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum CollectionTab {
    Umas,
    Cards,
    Skills,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum View {
    Grid,
    Table,
}

/// Navigation requested from inside a borrowed UI closure; applied at the end of the frame.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Jump {
    Uma(u32),
    Card(u32),
    Skill(u32),
}

/// Window title of the companion's single stage window, shared by Live 3D and Race 3D.
const STAGE_WINDOW_TITLE: &str = "UmaYu Live";
/// How long a requested raise keeps waiting for Unity to reveal its preloaded window.
///
/// The reveal happens 5–15 s after the spawn, so the request is made on the launch/reveal
/// transition rather than on a timer; this budget only bounds a request whose window never
/// arrives (a failed launch), after which the raise is dropped instead of retried forever.
const STAGE_RAISE_WAIT: std::time::Duration = std::time::Duration::from_millis(2_500);
/// Delay of the single settle raise after the first one lands.
///
/// Unity re-applies its window mode one frame after reveal (`VerifyWindowModeNextFrame` →
/// `Screen.SetResolution` + `SetWindowPos(SWP_NOZORDER)`), which can push the window back
/// behind the foreground app; one follow-up raise covers it and then the Z-order is untouched.
const STAGE_RAISE_SETTLE: std::time::Duration = std::time::Duration::from_millis(220);
/// Minimum gap between stage-window scans while a raise is waiting for the reveal.
const STAGE_RAISE_RESCAN: std::time::Duration = std::time::Duration::from_millis(120);

/// One-shot foreground raise of a Unity stage window.
///
/// Unity preloads its window invisible (`LWA_ALPHA = 0`, `WS_EX_TOOLWINDOW`) and then reveals it
/// from a background process, which Windows' foreground lock refuses to activate — the window
/// stays buried behind whatever the user switched to during the preload. The app therefore
/// raises the revealed window itself, exactly once per request plus one settle follow-up, so
/// Alt-Tab and manual window switching keep working afterwards.
#[derive(Default)]
struct StageRaise {
    /// While set, the raise is waiting for the reveal until this instant.
    pending_until: Option<std::time::Instant>,
    /// The follow-up raise scheduled at this instant, once the first one landed.
    settle_at: Option<std::time::Instant>,
    /// When the stage window may be scanned again while the raise is in flight.
    next_scan: Option<std::time::Instant>,
    /// The stage window handle, kept for the settle follow-up.
    hwnd: Option<win32::Hwnd>,
}

impl StageRaise {
    /// Requests a raise: it fires on this frame when the window is already revealed, otherwise
    /// as soon as the reveal is observed.
    fn request(&mut self, now: std::time::Instant) {
        self.pending_until = Some(now + STAGE_RAISE_WAIT);
        self.settle_at = None;
        self.next_scan = None;
    }

    /// Drops any pending raise; `UMALORD_SCREENSHOT` runs must never move the Z-order.
    fn cancel(&mut self) {
        self.pending_until = None;
        self.settle_at = None;
        self.next_scan = None;
        self.hwnd = None;
    }
}

/// Advances one stage window's raise for this frame: locates the window, raises it the moment it
/// is genuinely revealed, then fires the single settle follow-up and goes idle.
fn step_stage_raise(latch: &mut StageRaise, pid: Option<u32>, now: std::time::Instant) {
    if latch.pending_until.is_none() && latch.settle_at.is_none() {
        latch.hwnd = None;
        return;
    }
    if latch.hwnd.is_some_and(|h| !win32::is_window(h)) {
        latch.hwnd = None;
    }
    if latch.hwnd.is_none() && latch.next_scan.map_or(true, |at| now >= at) {
        latch.hwnd = win32::find_window(pid, STAGE_WINDOW_TITLE);
        latch.next_scan = Some(now + STAGE_RAISE_RESCAN);
    }
    let revealed = latch.hwnd.is_some_and(win32::is_window_revealed);
    let raise = |hwnd: win32::Hwnd| {
        if let Some(pid) = pid {
            win32::allow_set_foreground(pid);
        }
        win32::bring_window_to_front(hwnd);
    };
    if let Some(hwnd) = latch.hwnd.filter(|_| revealed) {
        raise(hwnd);
        latch.pending_until = None;
        latch.settle_at = Some(now + STAGE_RAISE_SETTLE);
    } else if latch.pending_until.is_some_and(|until| now >= until) {
        // The window never surfaced (failed launch): stop waiting instead of retrying forever.
        latch.pending_until = None;
    }
    if latch.settle_at.is_some_and(|at| now >= at) {
        latch.settle_at = None;
        if let Some(hwnd) = latch.hwnd.filter(|_| revealed) {
            raise(hwnd);
        }
    }
}

pub(crate) struct App {
    pub root: Option<PathBuf>,
    pub roster: Roster,
    pub source: Source,
    pub kb: Knowledge,
    pub card_art: HashSet<u32>,
    pub uma_art: HashSet<u32>,
    /// Shared background queue for missing Umamusume avatars.
    pub uma_art_queue: crate::uma_profile::UmaArtQueue,
    pub tab: Tab,
    pub collection_tab: CollectionTab,
    pub career_tab: CareerTab,
    pub view: View,
    pub jump: Cell<Option<Jump>>,
    /// Skills the account can get now; rebuilt after the roster changes.
    pub available_skills: std::cell::RefCell<Option<HashSet<u32>>>,
    /// The Help window is open.
    pub help_open: bool,
    /// The sky gradient and the theme's decorations behind the pages; `mascot` in settings.json
    /// (the name it had when it also drew Seiun Sky). Where she shows is `theme::chibi()`.
    pub mascot: bool,
    /// Dark, light or System; saved as `theme` in settings.json. `dark` is what it resolves to.
    pub mode: theme::Mode,
    /// Zoom for the whole window (0.9–1.25); `ui_scale` in settings.json.
    pub ui_scale: f32,
    /// Compact spacing; `density` in settings.json.
    pub compact: bool,
    /// Toasts asked for this frame, shown by `App::frame` (code without a `Context` can ask too).
    pub pending_toasts: std::cell::RefCell<
        Vec<(
            String,
            ui_util::ToastKind,
            Option<(String, ui_util::ToastAction)>,
        )>,
    >,
    /// Ctrl+F was pressed: the page's search box takes focus when it's drawn.
    pub focus_search: Cell<bool>,
    pub umas: tab_umas::UmasState,
    pub cards: tab_cards::CardsState,
    pub gallery: tab_card_gallery::CardGalleryState,
    /// Optional uma.moe key vault, sync state and cached snapshot.
    pub umamoe: umamoe::UmaMoeState,
    pub skills: tab_skills::SkillsState,
    pub planner: tab_planner::PlannerState,
    pub results: tab_results::ResultsState,
    pub notes: tab_results::NotesState,
    /// The tab to go back to from the notes page.
    pub notes_back: Tab,
    pub sim: tab_sim::SimState,
    /// Moomoolator's data for the native simulator (`knowledge/data/sim/`).
    pub sim_data: Option<std::sync::Arc<sim::data::SimData>>,
    pub sim_error: Option<String>,
    pub ask: ask::AskState,
    /// The assistant's undo snapshots and pending page (`agent/`).
    pub agent: agent::AgentState,
    pub md_cache: egui_commonmark::CommonMarkCache,
    /// Dark mode (default) or light; saved in settings.json.
    pub dark: bool,
    /// The colour theme (accent and background); saved in settings.json.
    pub look: theme::Look,
    /// The Settings window and the Full Factory Reset confirmation/progress modal.
    pub factory_reset: factory_reset::FactoryResetUi,
    /// The Settings window.
    pub settings: settings_page::SettingsState,
    /// The unofficial `UmaYuChi` plug-in gate: the `TEST` switch and its arrow-key pass.
    pub gate: plugin_gate::PluginGate,
    /// The in-app `UmaYuLive` setup pipeline; polled from `App::logic` so it survives closing
    /// Settings or switching tabs.
    pub setup: settings_page::UnitySetupState,
    /// The live Champions Meeting schedule (official news and Umalator), refreshed in the background.
    pub live: live::LiveState,
    /// Home's derived data and daily picks.
    pub home: home::HomeState,
    /// Home's "Coming up" banner images: decoded once, kept in `%APPDATA%\UmaYu\cache\event_banners`.
    pub event_banners: event_banners::EventBannerCache,
    /// The synced UTC clock and the user's living timezone, shared by every clock in the app.
    pub time_sync: time_sync::TimeSyncState,
    /// The daily Windows 11 schedule notification: settings, digest preview and scheduler.
    pub notifications: notifications::NotificationState,
    /// Game audio subsystem: local music player, live music, and jukebox.
    pub gameaudio: gameaudio::GameAudioState,
    /// Music tab state.
    pub music: tab_music::MusicTabState,
    /// Winning Live concert viewer subsystem.
    pub gamelive: gamelive::GameLiveState,
    /// Race 3D session: the second UmaYuLive window that replays the Race sim's field.
    pub race3d: race3d::Race3dSession,
    /// Race 3D control strip: the transport and status surface for that session.
    pub race_dock_plugin: gamelive::RaceDockPlugin,
    /// Whether the previous frame was on Career → Race sim, to notice leaving it.
    pub(crate) race_was_on_page: bool,
    /// Whether the "the race is still running" confirmation is showing.
    pub race_leave_prompt: bool,
    /// Live tab state (`self.live` is already used by `live::LiveState` for CM schedules).
    pub live_tab: tab_live::LiveTabState,
    /// Dedicated floating popup window plug-in for Live 3D playback controls.
    pub live_popup_plugin: gamelive::LiveControlPopupPlugin,
    /// Dedicated floating toolbar window plug-in for Live 3D basic controls.
    pub live_toolbar_plugin: gamelive::LiveToolbarPlugin,
    /// Live 3D control dock plug-in: a hover-revealed bar hugging the Unity window's bottom
    /// edge, active when the `gamelive_control_mode` setting is `dock` (the default).
    pub live_dock_plugin: gamelive::LiveDockPlugin,
    /// Which Live 3D control mode was active last frame, to apply mode switches.
    last_control_mode: gamelive::LiveControlMode,
    pub devtools_plugin: gamelive::LiveDevToolsPlugin,
    /// One-shot foreground raise for the Live 3D stage window (`UmaYu Live`).
    live_stage_raise: StageRaise,
    /// One-shot foreground raise for the Race 3D stage window (same executable).
    race_stage_raise: StageRaise,
    /// Display topology, layout preferences and the placement of every window the adaptive
    /// window layout engine arranges.
    pub window_layout: window_layout::WindowLayoutManager,
    /// UMALORD_RAIL: start with the Collection filters folded, for screenshots.
    pub debug_rail: bool,
    /// UMALORD_EXTRA: after a Compare, also run "what each skill is worth" and "where training points matter".
    pub debug_extra: bool,
    /// UMALORD_REPLAY: the replay's position once the run finishes.
    pub debug_replay: Option<f32>,
    /// First-run setup, and Settings → Profile's actions.
    pub onboarding: onboarding::OnboardingState,
    screenshot_to: Option<PathBuf>,
    screenshot_requested: bool,
    debug_question: Option<String>,
    pub debug_asked: bool,
    /// `UMALORD_VERIFY_KEY=1`: run the `Verify key & TLS` check on launch, so the result can be
    /// captured without a mouse.
    debug_verify_key: bool,
    /// When an approval card first showed (UMALORD_APPROVE=ask).
    debug_approval_at: Option<f64>,
    debug_install: bool,
    /// `UMALORD_SCROLL=<px>`: hold the planner scrolled this far down, for screenshots.
    pub debug_scroll: Option<f32>,
    /// `UMALORD_RUN=1`: start the Race sim run (or the planner's skill simulation) on launch.
    debug_run: bool,
    /// `UMALORD_SHOT_EVERY=<ms>` with `UMALORD_SCREENSHOT=<path>` and `UMALORD_SHOTS=<n>`:
    /// save `path`, `path-2` … every <ms> instead of one shot at 2.5 s, so an animation can be
    /// verified frame by frame in a single headless run.
    debug_shot_every: Option<std::time::Duration>,
    /// How many timed shots to take (`UMALORD_SHOTS`, default 4).
    debug_shots_left: u32,
    /// When the next timed shot is due.
    debug_shot_next: std::time::Instant,
    /// `UMALORD_JUKEBOX=<music_id>[:S|G][,<action>...]`: once the Jukebox catalog is loaded,
    /// start that song as if its quick-play pill had been pressed, then apply the actions in
    /// order (`next`, `prev`, `pause`, `play`, `shuffle`, `loop`, `loop`, `seek:<secs>`,
    /// `stop`), 1.5 s apart, for headless end-to-end runs of the Music player.
    debug_jukebox: Option<(i32, crate::gameaudio::JukeboxVersion, VecDeque<String>)>,
    /// When the next `UMALORD_JUKEBOX` step may run.
    debug_juke_next: std::time::Instant,
    /// Whether the `UMALORD_JUKEBOX` first step (starting the song) has run.
    debug_juke_started: bool,
    /// `UMALORD_UNITY=1` (optionally `UMALORD_UNITY_SONG=<music_id>`): once the Live catalog
    /// is ready, select that song and start Unity Live as if ▶ 3D Live had been pressed.
    debug_unity: Option<i32>,
    /// `UMALORD_RACE3D=1`: once the Race sim has data and two outfits, take the 3D branch of
    /// the Run popup (18 umas, paddock, course camera) as if it had been picked.
    debug_race3d: bool,
    /// `UMALORD_UNITY_TRANSPORT="pause,seek:90,play,kill"`: once the Unity window is connected
    /// and a song is loaded, drive the mini-player's remote transport steps 2 s apart
    /// (`kill` simulates the user closing the Unity window), for headless end-to-end runs.
    debug_unity_transport: Option<VecDeque<String>>,
    /// When the next `UMALORD_UNITY_TRANSPORT` step may run.
    debug_transport_next: std::time::Instant,
    /// `UMALORD_UNITY_CAMERA="stage,free,auto"`: once the Unity window is connected and a song
    /// is loaded, press the toolbar's camera-mode buttons in order, 2 s apart, for headless
    /// end-to-end runs.
    debug_unity_camera: Option<VecDeque<String>>,
    /// When the next `UMALORD_UNITY_CAMERA` step may run.
    debug_camera_next: std::time::Instant,
    /// `UMALORD_UNITY_FACE="on,off,on"`: once the Unity window is connected and a song is
    /// loaded, toggle the toolbar's facial-expression checkbox in order, 2 s apart, for
    /// headless end-to-end runs.
    debug_unity_face: Option<VecDeque<String>>,
    /// When the next `UMALORD_UNITY_FACE` step may run.
    debug_face_next: std::time::Instant,
    /// `UMALORD_UNITY_FX="cyalume:off,monitor:off,laser:on"`: once the Unity window is
    /// connected and a song is loaded, flip the toolbar's stage-FX checkboxes in order,
    /// 2 s apart (steps are `layer:on|off` with layers stage/cyalume/monitor/laser), for
    /// headless end-to-end runs.
    debug_unity_fx: Option<VecDeque<(String, bool)>>,
    /// When the next `UMALORD_UNITY_FX` step may run.
    debug_fx_next: std::time::Instant,
    /// `UMALORD_UNITY_SNAP="1,2"`: once the Unity window is connected and a song is loaded,
    /// trigger Unity screenshot requests with the given supersampling scales, 2 s apart,
    /// for headless end-to-end runs.
    debug_unity_snap: Option<VecDeque<u32>>,
    /// When the next `UMALORD_UNITY_SNAP` step may run.
    debug_snap_next: std::time::Instant,
    /// `UMALORD_HOVER=<id>`: draw that setup tile as if the mouse were on it, for screenshots.
    pub debug_hover: Option<u32>,
    /// Volume requested above 200% awaiting user confirmation.
    pub pending_high_volume: Option<f32>,
    /// Whether high volume confirmation modal is shown.
    pub show_high_volume_modal: bool,
    /// Whether the one-time Music beta notice modal is shown.
    pub show_music_beta_modal: bool,
    /// Tabs hidden from the top bar navigation (persisted in settings.json).
    pub hidden_tabs: HashSet<String>,
    /// Currently pinned favorite tab (persisted in settings.json).
    pub pinned_tab: Option<Tab>,
    /// Whether to open the pinned tab on startup instead of Home (persisted in settings.json).
    pub open_pinned_tab_on_start: bool,
    /// The system tray icon and menu; created in main's creator closure (None without one).
    pub tray: Option<tray::Tray>,
    /// The tray icon is shown; `tray_enabled` in settings.json (default on).
    pub tray_enabled: bool,
    /// Closing the window hides it to the tray; kept in sync with `close_action` for older builds.
    pub tray_close_to_tray: bool,
    /// What the window's close button does; `close_action` in settings.json (default ask).
    pub close_behavior: tray::CloseBehavior,
    /// Whether the close confirmation modal is currently displayed.
    pub close_prompt_open: bool,
    /// The close prompt's choice: `false` = just this once, `true` = remember in Settings.
    pub close_prompt_remember: bool,
    /// Windows opens UmaYu hidden in the tray at login; `autostart_background` in settings.json.
    pub autostart_background: bool,
    /// When the background tick last looked at how old the schedule is (`live_stale_poll`).
    live_stale_check: std::time::Instant,
    /// A real exit was asked for (tray menu Quit): the next close request goes through.
    tray_allow_close: bool,
    /// The window is hidden to the tray (we sent Visible(false)).
    tray_window_hidden: bool,
    /// A login launch still has to hide the window eframe shows after its first painted frame.
    startup_hide_pending: bool,
    /// Set by the single-instance activate listener (`single_instance.rs`): a second copy
    /// asked this one to show its window. None in the screenshot pipeline and headless runs.
    single_instance_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Startup splash screen progress and the background boot worker's payload channel.
    pub startup: lifecycle::StartupState,
    /// Graceful shutdown progress and the background teardown worker's event channel.
    pub shutdown: lifecycle::ShutdownState,
}

/// The frame every page's central panel uses: see-through, with the same margins everywhere.
pub(crate) fn page_frame() -> egui::Frame {
    egui::Frame::new().inner_margin(Margin {
        left: 18,
        right: 18,
        top: 14,
        bottom: 8,
    })
}

/// The frame of a page's side panel (filters, lists): see-through, a hairline on its inner edge
/// comes from the panel itself.
pub(crate) fn side_frame() -> egui::Frame {
    egui::Frame::new().inner_margin(Margin {
        left: 14,
        right: 12,
        top: 14,
        bottom: 8,
    })
}

fn load_sim(root: Option<&Path>) -> (Option<std::sync::Arc<sim::data::SimData>>, Option<String>) {
    let Some(root) = root else {
        return (None, Some("UmaYu folder not found".into()));
    };
    match sim::data::SimData::load(root) {
        Ok(d) => (Some(std::sync::Arc::new(d)), None),
        Err(e) => (None, Some(format!("Simulator data missing: {e}"))),
    }
}

/// `%APPDATA%\UmaYu\cache\uma_art`: writable cache for avatars absent from the install folder.
pub(crate) fn uma_art_cache_dir() -> Option<PathBuf> {
    let app_dir = crate::settings::path()?.parent()?.to_path_buf();
    let cache = app_dir.join("cache");
    if crate::win32::is_reparse_point(&app_dir) || crate::win32::is_reparse_point(&cache) {
        return None;
    }
    let dir = cache.join("uma_art");
    if crate::win32::is_reparse_point(&dir) {
        return None;
    }
    Some(dir)
}

fn collect_art_ids(ids: &mut HashSet<u32>, dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let supported = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("webp") || ext.eq_ignore_ascii_case("png")
            });
        if supported
            && path.is_file()
            && let Some(id) = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(|stem| stem.parse::<u32>().ok())
        {
            ids.insert(id);
        }
    }
}

/// IDs of the `.webp`/`.png` files in `<root>/app/assets/<sub>/`, plus the writable
/// `%APPDATA%\UmaYu\cache\uma_art/` cache for Umamusume avatars.
fn scan_art(root: Option<&Path>, sub: &str) -> HashSet<u32> {
    let mut ids = HashSet::new();
    if let Some(root) = root {
        collect_art_ids(&mut ids, &root.join("app").join("assets").join(sub));
    }
    if sub == "umas"
        && let Some(cache) = uma_art_cache_dir()
    {
        collect_art_ids(&mut ids, &cache);
    }
    ids
}

fn file_uri(path: &Path) -> String {
    format!("file:///{}", path.to_string_lossy().replace('\\', "/"))
}

/// Parses `UMALORD_JUKEBOX`: `<music_id>[:S|G][,<action>...]` into the song, the version to
/// ask for, and the actions to apply afterwards. Invalid specs yield `None`, so a typo never
/// starts playback.
fn parse_jukebox_spec(
    spec: &str,
) -> Option<(i32, crate::gameaudio::JukeboxVersion, VecDeque<String>)> {
    let mut parts = spec.split(',');
    let head = parts.next()?.trim();
    let (id_text, version) = match head.split_once(':') {
        Some((id, "G" | "g")) => (id, crate::gameaudio::JukeboxVersion::GameSize),
        Some((id, "S" | "s")) => (id, crate::gameaudio::JukeboxVersion::Short),
        Some((id, _)) => (id, crate::gameaudio::JukeboxVersion::Short),
        None => (head, crate::gameaudio::JukeboxVersion::Short),
    };
    let music_id = id_text.trim().parse::<i32>().ok()?;
    let actions = parts
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();
    Some((music_id, version, actions))
}

#[derive(Clone, Copy)]
pub(crate) struct UiPrefs {
    mascot: bool,
    mode: theme::Mode,
    ui_scale: f32,
    compact: bool,
    look: theme::Look,
}

impl App {
    /// Reads the saved UI preferences and applies the process-wide language, look and chibi
    /// globals, without touching heavy data. Shared by the synchronous and splash-shell boots.
    pub(crate) fn read_ui_prefs() -> UiPrefs {
        let env = |key: &str| std::env::var(key).ok();
        let saved = |key: &str| settings::get(key).and_then(|v| v.as_str().map(String::from));
        let mascot = env("UMALORD_MASCOT")
            .map(|v| v == "1")
            .or_else(|| settings::get("mascot").and_then(|v| v.as_bool()))
            .unwrap_or(true);
        let mode = theme::Mode::from_key(
            &env("UMALORD_THEME")
                .or_else(|| saved("theme"))
                .unwrap_or_default(),
        );
        // Before `chibi` existed, `mascot: false` hid her too; keep her hidden for those users.
        let chibi_default = if settings::get("mascot").and_then(|v| v.as_bool()) == Some(false) {
            theme::Chibi::Off
        } else {
            theme::Chibi::Home
        };
        theme::use_chibi(
            env("UMALORD_CHIBI")
                .or_else(|| saved("chibi"))
                .and_then(|k| theme::Chibi::from_key(&k))
                .unwrap_or(chibi_default),
        );
        let ui_scale = env("UMALORD_SCALE")
            .and_then(|s| s.parse::<f32>().ok())
            .or_else(|| {
                settings::get("ui_scale")
                    .and_then(|v| v.as_f64())
                    .map(|v| v as f32)
            })
            .unwrap_or(1.0)
            .clamp(*theme::UI_SCALE.start(), *theme::UI_SCALE.end());
        let compact = env("UMALORD_DENSITY")
            .or_else(|| saved("density"))
            .as_deref()
            == Some("compact");
        lang::set(
            env("UMALORD_LANG")
                .or_else(|| saved("lang"))
                .and_then(|k| lang::Lang::from_key(&k))
                .unwrap_or_default(),
        );
        let look = theme::Look::from_key(
            &env("UMALORD_LOOK")
                .or_else(|| saved("look"))
                .unwrap_or_default(),
        );
        theme::use_look(look);
        UiPrefs {
            mascot,
            mode,
            ui_scale,
            compact,
            look,
        }
    }

    /// Builds the app from preloaded heavy state, using only the saved UI preferences. The
    /// splash-shell boot starts here and the boot worker hands a filled [`lifecycle::StartupPayload`] back.
    pub(crate) fn assemble(
        root: Option<PathBuf>,
        prefs: UiPrefs,
        boot: lifecycle::StartupPayload,
    ) -> Self {
        let env = |key: &str| std::env::var(key).ok();
        let lifecycle::StartupPayload {
            roster,
            source,
            kb,
            card_art,
            uma_art,
            sim_data,
            sim_error,
            ask,
            planner,
            gameaudio,
            umamoe,
            live,
            gamelive,
            home,
        } = boot;
        let app = Self {
            sim: Default::default(),
            sim_data,
            sim_error,
            card_art,
            uma_art,
            uma_art_queue: Default::default(),
            kb,
            ask,
            agent: Default::default(),
            planner,
            notes: tab_results::NotesState::default(),
            notes_back: Tab::Home,
            root,
            roster,
            source,
            tab: Tab::Home,
            collection_tab: CollectionTab::Umas,
            career_tab: CareerTab::Plan,
            view: View::Grid,
            jump: Cell::new(None),
            available_skills: std::cell::RefCell::new(None),
            help_open: false,
            mascot: prefs.mascot,
            mode: prefs.mode,
            ui_scale: prefs.ui_scale,
            compact: prefs.compact,
            pending_toasts: Default::default(),
            focus_search: Cell::new(false),
            umas: Default::default(),
            cards: Default::default(),
            gallery: Default::default(),
            umamoe,
            skills: Default::default(),
            results: Default::default(),
            md_cache: Default::default(),
            // System resolves once the window knows Windows' theme (`App::frame`).
            dark: prefs.mode != theme::Mode::Light,
            look: prefs.look,
            onboarding: Default::default(),
            factory_reset: Default::default(),
            settings: Default::default(),
            gate: plugin_gate::PluginGate::load(),
            setup: Default::default(),
            live,
            home,
            event_banners: Default::default(),
            time_sync: Default::default(),
            notifications: Default::default(),
            gameaudio,
            music: Default::default(),
            gamelive,
            race3d: race3d::Race3dSession::default(),
            race_dock_plugin: gamelive::RaceDockPlugin::new(),
            race_was_on_page: false,
            race_leave_prompt: false,
            live_tab: Default::default(),
            live_popup_plugin: gamelive::LiveControlPopupPlugin::new(),
            live_toolbar_plugin: gamelive::LiveToolbarPlugin::new(),
            live_dock_plugin: gamelive::LiveDockPlugin::new(),
            last_control_mode: gamelive::control_mode(),
            devtools_plugin: gamelive::LiveDevToolsPlugin::new(),
            live_stage_raise: StageRaise::default(),
            race_stage_raise: StageRaise::default(),
            window_layout: window_layout::WindowLayoutManager::new(),
            debug_rail: false,
            debug_extra: false,
            debug_replay: None,
            screenshot_to: env("UMALORD_SCREENSHOT").map(PathBuf::from),
            screenshot_requested: false,
            debug_question: env("UMALORD_ASK").filter(|q| !q.trim().is_empty()),
            debug_asked: false,
            debug_verify_key: env("UMALORD_VERIFY_KEY").is_some_and(|v| v == "1"),
            debug_approval_at: None,
            debug_install: env("UMALORD_INSTALL").is_some_and(|v| v == "1"),
            debug_scroll: env("UMALORD_SCROLL").and_then(|s| s.parse().ok()),
            debug_run: env("UMALORD_RUN").is_some_and(|v| v == "1"),
            debug_shot_every: env("UMALORD_SHOT_EVERY")
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|ms| *ms > 0)
                .map(std::time::Duration::from_millis),
            debug_shots_left: env("UMALORD_SHOTS")
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|n| *n > 0)
                .unwrap_or(4),
            debug_shot_next: std::time::Instant::now(),
            debug_jukebox: env("UMALORD_JUKEBOX").and_then(|spec| parse_jukebox_spec(&spec)),
            debug_juke_next: std::time::Instant::now(),
            debug_juke_started: false,
            debug_unity: env("UMALORD_UNITY").is_some_and(|v| v == "1").then(|| {
                env("UMALORD_UNITY_SONG")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0)
            }),
            debug_race3d: env("UMALORD_RACE3D").is_some_and(|v| v == "1"),
            debug_unity_transport: env("UMALORD_UNITY_TRANSPORT").map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            }),
            debug_transport_next: std::time::Instant::now(),
            debug_unity_camera: env("UMALORD_UNITY_CAMERA").map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            }),
            debug_camera_next: std::time::Instant::now(),
            debug_unity_face: env("UMALORD_UNITY_FACE").map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            }),
            debug_face_next: std::time::Instant::now(),
            debug_unity_fx: env("UMALORD_UNITY_FX").map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| match s.split_once(':') {
                        Some((layer, "on")) => (layer.trim().to_owned(), true),
                        Some((layer, "off")) => (layer.trim().to_owned(), false),
                        // Unparseable steps keep their raw text so execution reports them.
                        _ => (s.to_owned(), false),
                    })
                    .collect()
            }),
            debug_fx_next: std::time::Instant::now(),
            debug_unity_snap: env("UMALORD_UNITY_SNAP").map(|v| {
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| s.parse::<u32>().ok())
                    .collect()
            }),
            debug_snap_next: std::time::Instant::now(),
            debug_hover: env("UMALORD_HOVER").and_then(|s| s.parse().ok()),
            pending_high_volume: None,
            show_high_volume_modal: false,
            show_music_beta_modal: !settings::get("music_beta_notice_seen")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            hidden_tabs: settings::get("hidden_tabs")
                .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
                .map(|vec| {
                    vec.into_iter()
                        .filter(|k| {
                            matches!(
                                k.as_str(),
                                "collection" | "career" | "ask" | "music" | "live"
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            pinned_tab: settings::get("pinned_tab")
                .and_then(|v| v.as_str().and_then(Tab::from_key)),
            open_pinned_tab_on_start: settings::get("open_pinned_tab_on_start")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            tray: None,
            tray_enabled: settings::get("tray_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            tray_close_to_tray: settings::get("tray_close_to_tray")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            close_behavior: settings::get("close_action")
                .and_then(|v| v.as_str().and_then(tray::CloseBehavior::from_key))
                .unwrap_or_default(),
            close_prompt_open: false,
            close_prompt_remember: false,
            autostart_background: settings::get("autostart_background")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            live_stale_check: std::time::Instant::now(),
            tray_allow_close: false,
            tray_window_hidden: false,
            startup_hide_pending: false,
            single_instance_flag: None,
            startup: lifecycle::StartupState::inactive(),
            shutdown: lifecycle::ShutdownState::idle(),
        };
        app
    }

    fn new(root: Option<PathBuf>) -> Self {
        let prefs = Self::read_ui_prefs();
        let boot = lifecycle::StartupPayload::load_sync(root.as_deref());
        let mut app = Self::assemble(root, prefs, boot);
        app.finish_boot(false);
        app
    }

    fn new_shell(root: Option<PathBuf>) -> Self {
        let prefs = Self::read_ui_prefs();
        let mut app = Self::assemble(
            root.clone(),
            prefs,
            lifecycle::StartupPayload::placeholder(),
        );
        app.startup = lifecycle::StartupState::spawn_worker(root);
        app
    }

    fn finish_boot(&mut self, preloaded_services: bool) {
        let app = self;
        let env = |key: &str| std::env::var(key).ok();
        app.live_tab.lineup.vocal_volume = app.gameaudio.live_vocal_default_volume;
        if !preloaded_services {
        if env("UMALORD_LIVE_SUBTAB").is_some()
            || matches!(
                env("UMALORD_TAB").as_deref(),
                Some("?tab=live" | "tab=live" | "gamelive" | "concert" | "winning_live")
            )
        {
            app.gamelive.enabled = true;
            if app.gamelive.status == gamelive::GameLiveStatus::Disabled {
                app.gamelive.status = gamelive::GameLiveStatus::Idle;
            }
        }
        if app.gamelive.enabled && !app.gameaudio.enabled {
            let mut any_loaded = false;
            if app.gameaudio.global.is_configured() {
                app.gameaudio
                    .start_load_region(gameaudio::GameRegion::Global);
                any_loaded = true;
            }
            if app.gameaudio.jp.is_configured() {
                app.gameaudio.start_load_region(gameaudio::GameRegion::Jp);
                any_loaded = true;
            }
            if !any_loaded {
                app.gameaudio.start_detection();
            }
        }
        // The live CM schedule: the cache now, a refresh on the first frame if it's stale. Tests
        // stay on the bundled data, so they don't depend on the network or this PC's cache.
        let live_mode = if cfg!(test) {
            Some("off".to_string())
        } else {
            env("UMALORD_LIVE")
        };
        app.live_start(live_mode.as_deref());
        }
        let startup_tab = if app.open_pinned_tab_on_start {
            match app.pinned_tab {
                Some(Tab::Collection) if !app.is_tab_hidden(Tab::Collection) => Tab::Collection,
                Some(Tab::CardGallery) if !app.is_tab_hidden(Tab::CardGallery) => Tab::CardGallery,
                Some(Tab::Career) if !app.is_tab_hidden(Tab::Career) => Tab::Career,
                Some(Tab::Ask) if !app.is_tab_hidden(Tab::Ask) => Tab::Ask,
                Some(Tab::Music) if app.gameaudio.enabled && !app.is_tab_hidden(Tab::Music) => {
                    Tab::Music
                }
                Some(Tab::Live) if app.gamelive.enabled && !app.is_tab_hidden(Tab::Live) => {
                    Tab::Live
                }
                Some(Tab::Home) => Tab::Home,
                _ => Tab::Home,
            }
        } else {
            Tab::Home
        };
        app.tab = match env("UMALORD_TAB").as_deref() {
            Some("umas" | "cards" | "skills" | "collection") => Tab::Collection,
            Some("gallery" | "card_gallery" | "encyclopedia") => Tab::CardGallery,
            Some("planner" | "sim" | "results" | "career") => Tab::Career,
            Some("notes") => Tab::Notes,
            Some("ask") => Tab::Ask,
            Some("?tab=live" | "tab=live" | "gamelive" | "concert" | "winning_live")
                if app.gamelive.enabled =>
            {
                Tab::Live
            }
            Some("live") if app.gamelive.enabled => Tab::Live,
            Some("music" | "audio" | "jukebox") if app.gameaudio.enabled => Tab::Music,
            _ => startup_tab,
        };
        if let Some(tab_arg) = env("UMALORD_TAB") {
            let _ = app.open_deep_link(&tab_arg);
        }
        if app.debug_unity.is_some() {
            app.gamelive.enabled = true;
            app.tab = Tab::Live;
        }
        if !cfg!(test) {
            for arg in std::env::args().skip(1) {
                if arg.contains("tab=") {
                    let _ = app.open_deep_link(&arg);
                }
            }
        }
        app.music.sub_tab = match env("UMALORD_TAB").as_deref() {
            Some("jukebox") => tab_music::MusicSubTab::Jukebox,
            _ => match env("UMALORD_MUSIC_SUBTAB").as_deref() {
                Some("jukebox" | "juke") => tab_music::MusicSubTab::Jukebox,
                _ => tab_music::MusicSubTab::Files,
            },
        };
        app.live_tab.sub_tab = match env("UMALORD_LIVE_SUBTAB").as_deref() {
            Some("songs" | "catalog") => tab_live::LiveSubTab::Songs,
            _ => tab_live::LiveSubTab::Studio,
        };
        app.collection_tab = match env("UMALORD_TAB").as_deref() {
            Some("cards") => CollectionTab::Cards,
            Some("skills") => CollectionTab::Skills,
            _ => CollectionTab::Umas,
        };
        app.career_tab = match env("UMALORD_TAB").as_deref() {
            Some("sim") => CareerTab::Race,
            Some("results") => CareerTab::Results,
            _ => CareerTab::Plan,
        };
        // UMALORD_TIMELINE=vertical starts Home's "Coming up" in the stacked layout.
        app.home.timeline_layout = if env("UMALORD_TIMELINE").as_deref() == Some("vertical") {
            crate::home::TimelineLayout::Vertical
        } else {
            crate::home::TimelineLayout::Horizontal
        };
        app.help_open = env("UMALORD_HELP").is_some_and(|v| v == "1");
        // UMALORD_SETTINGS=1 opens Settings; UMALORD_SETTINGS_PAGE=<section> picks the section.
        if env("UMALORD_SETTINGS").is_some_and(|v| v == "1") {
            let page = env("UMALORD_SETTINGS_PAGE")
                .and_then(|k| settings_page::SettingsPage::from_key(&k))
                .unwrap_or_default();
            app.open_settings(page);
        }
        theme::use_look(app.look);
        // UMALORD_LIVE_SETUP=prepare|build runs the UmaYuLive setup pipeline on launch, exactly as
        // the automatic setup card's buttons do, for headless end-to-end runs.
        if let Some(mode) = env("UMALORD_LIVE_SETUP") {
            app.start_unity_setup(mode != "prepare");
        }
        // A new install (or after Start over): setup opens by itself. UMALORD_SETUP=<step> forces a step.
        if app.roster.is_empty() && matches!(app.source, Source::Folder(_)) {
            app.open_setup(onboarding::Step::Welcome);
        }
        let step = match env("UMALORD_SETUP").as_deref() {
            Some("welcome") => Some(onboarding::Step::Welcome),
            Some("import") => Some(onboarding::Step::Import),
            Some("you") => Some(onboarding::Step::You),
            Some("umas") => Some(onboarding::Step::Umas),
            Some("cards") => Some(onboarding::Step::Cards),
            Some("done") => Some(onboarding::Step::Done),
            Some(_) => {
                app.onboarding.open = false;
                None
            }
            None => None,
        };
        if let Some(step) = step {
            app.open_setup(step);
        }
        // UMALORD_PROFILE=<file.umalord.json>: show that profile's roster without importing it
        // (for checking a profile, and for screenshots after Start over).
        if let Some(path) = env("UMALORD_PROFILE") {
            match profile::read(Path::new(&path)) {
                Ok(p) => {
                    let get = |k: &str| p.files.get(k).cloned().unwrap_or_default();
                    app.roster =
                        Roster::parse(&get("account/support_cards.md"), &get("account/umas.md"));
                    app.onboarding.open = step.is_some();
                }
                Err(e) => eprintln!("{e}"),
            }
        }
        // UMALORD_ADD=<card id>: open the Cards tab's Add cards dialog with that card picked.
        if let Some(id) = env("UMALORD_ADD").and_then(|s| s.parse::<u32>().ok()) {
            app.tab = Tab::Collection;
            app.collection_tab = CollectionTab::Cards;
            let mut a = std::mem::take(&mut app.cards.add);
            a.open = true;
            app.pick_add_card(&mut a, id);
            app.cards.add = a;
        }
        if env("UMALORD_VIEW").as_deref() == Some("table") {
            app.view = View::Table;
        }
        // UMALORD_COMPARE=<card id>,<card id>: open the Compare cards window.
        if let Some(ids) = env("UMALORD_COMPARE") {
            for id in ids.split(',').filter_map(|s| s.trim().parse::<u32>().ok()) {
                app.toggle_compare(id);
            }
        }
        // UMALORD_COURSE=cm: the Skills course filter on the next Champions Meeting.
        if env("UMALORD_COURSE").as_deref() == Some("cm")
            && let Some(e) = app
                .kb
                .upcoming_cms(&ui_util::today())
                .first()
                .copied()
                .cloned()
        {
            app.skills.course = Some(tab_skills::CourseCheck {
                course: e.course,
                conditions: [e.ground, e.weather, e.season, e.time],
                cm: Some(e.name.clone()),
                disabled: e.disabled_skills.clone(),
                label: format!("the {}", e.name),
            });
        }
        // UMALORD_RESULTS=overview|race|skills|stamina|runs: the Race sim dashboard's tab.
        if let Some(t) = env("UMALORD_RESULTS") {
            app.sim.result_tab = match t.as_str() {
                "race" => tab_sim::ResultTab::Race,
                "skills" => tab_sim::ResultTab::Skills,
                "stamina" => tab_sim::ResultTab::Stamina,
                "runs" => tab_sim::ResultTab::Runs,
                _ => tab_sim::ResultTab::Overview,
            };
        }
        // UMALORD_EXTRA=1: also run the Skills tab's two background runs after the Compare.
        app.debug_extra = env("UMALORD_EXTRA").as_deref() == Some("1");
        // UMALORD_REPLAY=<seconds>: hold the replay at that point of the median race.
        app.debug_replay = env("UMALORD_REPLAY").and_then(|s| s.parse::<f32>().ok());
        // UMALORD_RAIL=1: fold the Collection filters into the rail (in memory only).
        if env("UMALORD_RAIL").as_deref() == Some("1") {
            app.debug_rail = true;
        }
        if let Some(id) = env("UMALORD_SELECT").and_then(|s| s.parse::<u32>().ok()) {
            match (app.tab, app.career_tab) {
                (Tab::Collection, _) if app.collection_tab == CollectionTab::Skills => {
                    app.skills.selected = Some(id)
                }
                (Tab::Music, _) => {
                    app.music.juke_selected_id = Some(id as i32);
                }
                (Tab::Live, _) => {
                    app.live_tab.selected_music_id = Some(id as i32);
                }
                (Tab::Career, CareerTab::Plan) => {
                    app.planner.demo(&app.roster, &app.kb, id);
                    if app.debug_run
                        && let Some(cm) = app
                            .kb
                            .upcoming_cms(&ui_util::today())
                            .first()
                            .copied()
                            .cloned()
                    {
                        app.planner.plan.apply_cm(&app.kb, &cm);
                    }
                    app.recommend_deck(true);
                    if let Some(slot) = env("UMALORD_PICKER").and_then(|s| s.parse().ok()) {
                        app.planner.open_picker(slot);
                    }
                }
                (Tab::Career, CareerTab::Race) => {
                    // The demo plan for this trainee, with its upcoming CM and auto-picked skills.
                    app.planner.demo(&app.roster, &app.kb, id);
                    if let Some(cm) = app
                        .kb
                        .upcoming_cms(&ui_util::today())
                        .first()
                        .copied()
                        .cloned()
                    {
                        app.planner.plan.apply_cm(&app.kb, &cm);
                    }
                    app.recommend_deck(true);
                    let ids: Vec<u32> = app.plan_skill_candidates().into_keys().collect();
                    app.planner.plan.skills = app.recommend_skills(&ids);
                    if let Err(e) = app.load_plan_into_sim() {
                        eprintln!("{e}");
                    }
                }
                _ if id >= 100_000 => {
                    app.tab = Tab::Collection;
                    app.collection_tab = CollectionTab::Umas;
                    app.umas.selected = Some(id);
                }
                _ => {
                    app.tab = Tab::Collection;
                    app.collection_tab = CollectionTab::Cards;
                    app.cards.selected = Some(id);
                }
            }
        }
        // UMALORD_SHOP=1: the planner's skill shop mode, with the demo plan's stats, 1800 SP and its
        // first dozen skills on offer at hint levels 0–3.
        if env("UMALORD_SHOP").as_deref() == Some("1") {
            let offered: Vec<u32> = app.pick_rows().into_keys().take(12).collect();
            let p = &mut app.planner.plan;
            p.shop.on = true;
            p.shop.stats = p.target;
            p.shop.sp = 1800;
            p.shop.offered = offered
                .into_iter()
                .enumerate()
                .map(|(i, id)| (id, (i % 4) as u8))
                .collect();
        }
        // UMALORD_ASK_THREAD=<id>: open a saved chat history thread on launch, for screenshots.
        if let Some(id) = env("UMALORD_ASK_THREAD").filter(|s| !s.trim().is_empty()) {
            app.tab = Tab::Ask;
            let _ = app.open_history_thread(id.trim());
        }
    }

    /// Moves the heavy loaded state out of a temporary app built on the startup worker.
    pub(crate) fn into_startup_payload(self) -> lifecycle::StartupPayload {
        let Self {
            roster,
            source,
            kb,
            card_art,
            uma_art,
            sim_data,
            sim_error,
            ask,
            planner,
            gameaudio,
            umamoe,
            live,
            gamelive,
            home,
            ..
        } = self;
        lifecycle::StartupPayload {
            roster,
            source,
            kb,
            card_art,
            uma_art,
            sim_data,
            sim_error,
            ask,
            planner,
            gameaudio,
            umamoe,
            live,
            gamelive,
            home,
        }
    }

    /// Adopts the background boot worker's loaded state and finishes the boot wiring.
    fn apply_startup_payload(&mut self, payload: lifecycle::StartupPayload) {
        let lifecycle::StartupPayload {
            roster,
            source,
            kb,
            card_art,
            uma_art,
            sim_data,
            sim_error,
            ask,
            planner,
            gameaudio,
            umamoe,
            live,
            gamelive,
            home,
        } = payload;
        self.roster = roster;
        self.source = source;
        self.kb = kb;
        self.card_art = card_art;
        self.uma_art = uma_art;
        self.sim_data = sim_data;
        self.sim_error = sim_error;
        self.ask = ask;
        self.planner = planner;
        self.gameaudio = gameaudio;
        self.umamoe = umamoe;
        self.live = live;
        self.gamelive = gamelive;
        self.home = home;
        self.finish_boot(true);
    }

    fn startup_poll(&mut self, ctx: &egui::Context) {
        match self.startup.poll() {
            lifecycle::StartupUpdate::Idle => {}
            lifecycle::StartupUpdate::Ready(payload) => {
                self.apply_startup_payload(*payload);
                ctx.request_repaint();
            }
            lifecycle::StartupUpdate::Failed(message) => {
                eprintln!("{message}");
                self.toast(
                    t!("UmaYu startup worker stopped unexpectedly.").to_string(),
                    ui_util::ToastKind::Error,
                );
                ctx.request_repaint();
            }
        }
    }

    /// The app on this folder's game data, with the test roster (`app/tests/fixtures/`) in place
    /// of the account files, which may be empty. The UI is in English, whatever this PC chose.
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_path_buf();
        let mut app = App::new(Some(root));
        lang::set(lang::Lang::En);
        app.roster = Roster::sample();
        app.onboarding.open = false;
        // Dismiss first-run notices so tests on clean/redirected settings aren't occluded.
        app.show_music_beta_modal = false;
        app
    }

    fn reload(&mut self) {
        self.kb = Knowledge::load(self.root.as_deref());
        self.live.bundled = self.kb.umalator_presets.clone();
        self.apply_live();
        self.reload_roster();
        (self.sim_data, self.sim_error) = load_sim(self.root.as_deref());
        self.card_art = scan_art(self.root.as_deref(), "cards");
        self.uma_art = scan_art(self.root.as_deref(), "umas");
        self.planner.refresh_files(self.root.as_deref());
        self.planner.key_memo.set(None);
        self.planner.parent_sparks.replace(None);
        self.home_dirty();
        self.planner.rank_cache.borrow_mut().clear();
        self.notes.loaded = None;
        self.hidden_tabs = settings::get("hidden_tabs")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
            .map(|vec| {
                vec.into_iter()
                    .filter(|k| {
                        matches!(
                            k.as_str(),
                            "collection" | "card_gallery" | "career" | "ask" | "music" | "live"
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.pinned_tab =
            settings::get("pinned_tab").and_then(|v| v.as_str().and_then(Tab::from_key));
        self.open_pinned_tab_on_start = settings::get("open_pinned_tab_on_start")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let default_vocal_vol = settings::get("live_vocal_default_volume")
            .and_then(|v| v.as_f64().map(|f| f as f32))
            .filter(|v| v.is_finite())
            .unwrap_or(1.0f32)
            .clamp(0.0, 1.0);
        self.gameaudio.live_vocal_default_volume = default_vocal_vol;
        self.live_tab.lineup.vocal_volume = default_vocal_vol;
        self.write_digest();
    }

    pub fn art_uri(&self, sub: &str, id: u32) -> Option<String> {
        let cache = (sub == "umas").then(uma_art_cache_dir).flatten();
        self.art_uri_with_cache(sub, id, cache.as_deref())
    }

    fn art_uri_with_cache(&self, sub: &str, id: u32, uma_cache: Option<&Path>) -> Option<String> {
        if sub == "umas" {
            if !self.uma_art.contains(&id) {
                return None;
            }
            let bundled = self
                .root
                .as_ref()
                .map(|root| root.join("app").join("assets").join("umas"));
            let path =
                crate::uma_profile::resolve_uma_art_file(bundled.as_deref(), uma_cache, id)?;
            return Some(file_uri(&path));
        }
        let set = if sub == "cards" {
            &self.card_art
        } else {
            &self.uma_art
        };
        if !set.contains(&id) {
            return None;
        }
        let path = self
            .root
            .as_ref()?
            .join("app")
            .join("assets")
            .join(sub)
            .join(format!("{id}.webp"));
        Some(file_uri(&path))
    }

    /// Queues missing Umamusume outfit avatars for background extraction/download.
    /// Skipped in tests and screenshot runs, and ignored for unknown ids.
    pub(crate) fn queue_uma_art(&mut self, ids: impl IntoIterator<Item = u32>) {
        if cfg!(test) || std::env::var_os("UMALORD_SCREENSHOT").is_some() {
            return;
        }
        let Some(cache_dir) = uma_art_cache_dir() else {
            return;
        };
        let now = std::time::Instant::now();
        let local = self.local_uma_art_source();
        for id in ids {
            if id == 0
                || self.uma_art.contains(&id)
                || self.uma_art_queue.is_active(id)
            {
                continue;
            }
            let Some(info) = self.kb.umas.get(&id) else {
                continue;
            };
            let chara_id = if info.chara_id != 0 {
                info.chara_id
            } else {
                id / 100
            };
            let uma_moe_image = self
                .umamoe
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.character_for(id, chara_id))
                .and_then(|character| character.image_url.clone());
            let task = crate::uma_profile::UmaArtTask {
                uma_id: id,
                chara_id,
                dress_id: info.dress_id,
                uma_moe_image,
                cache_dir: cache_dir.clone(),
                local: local.clone(),
            };
            self.uma_art_queue.enqueue(task, now);
        }
    }

    /// First configured local game install as an avatar extraction source.
    fn local_uma_art_source(&self) -> Option<crate::uma_profile::LocalUmaArtSource> {
        for region in [
            gameaudio::GameRegion::Global,
            gameaudio::GameRegion::Jp,
        ] {
            let catalog = self.gameaudio.catalog(region);
            if catalog.game_path.is_empty() {
                continue;
            }
            let game_dir = PathBuf::from(&catalog.game_path);
            if !game_dir.is_dir() {
                continue;
            }
            return Some(crate::uma_profile::LocalUmaArtSource {
                master_path: game_dir.join("master").join("master.mdb"),
                game_dir,
                manifest: Arc::clone(&catalog.manifest_entries),
            });
        }
        None
    }

    /// Polls finished avatar workers and starts up to four queued ones.
    pub(crate) fn pump_uma_art(&mut self, ctx: &egui::Context) {
        let now = std::time::Instant::now();
        for (id, ok) in self.uma_art_queue.poll() {
            if ok {
                self.uma_art.insert(id);
            }
            self.uma_art_queue.finish(id, ok, now);
        }
        while self.uma_art_queue.running_count() < crate::uma_profile::UMA_ART_MAX_WORKERS {
            let Some(task) = self.uma_art_queue.next_task(now) else {
                break;
            };
            let id = task.uma_id;
            let retry_task = task.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let ok = crate::uma_profile::fetch_uma_art(&task);
                let _ = tx.send((id, ok));
                ctx.request_repaint();
            });
            self.uma_art_queue.push_running(id, retry_task, rx);
        }
        if self.uma_art_queue.running_count() > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
    }

    pub fn owned_card(&self, id: u32) -> Option<&SupportCard> {
        self.roster.cards.iter().find(|c| c.id == id)
    }

    pub fn owned_uma(&self, id: u32) -> Option<&Uma> {
        self.roster.umas.iter().find(|u| u.id == id)
    }

    /// Whether the user can get a skill from this source right now (potential skills need the
    /// potential level unlocked).
    pub fn source_available(&self, src: SkillSource) -> bool {
        match src {
            SkillSource::Potential(u, level) => {
                self.owned_uma(u).is_some_and(|o| o.potential >= level)
            }
            s => {
                s.uma().is_some_and(|u| self.owned_uma(u).is_some())
                    || s.card().is_some_and(|c| self.owned_card(c).is_some())
            }
        }
    }

    pub fn skill_available(&self, id: u32) -> bool {
        let mut cache = self.available_skills.borrow_mut();
        let set = cache.get_or_insert_with(|| {
            self.kb
                .sources
                .iter()
                .filter(|(_, srcs)| srcs.iter().any(|s| self.source_available(*s)))
                .map(|(id, _)| *id)
                .collect()
        });
        set.contains(&id)
    }

    /// Re-read the roster files (after the app itself edits them).
    pub fn reload_roster(&mut self) {
        let (roster, source) = Roster::load(self.root.as_deref());
        self.roster = roster;
        self.source = source;
        *self.available_skills.borrow_mut() = None;
    }

    /// A skill as a chip coloured by tier (white, gold, unique), with its summary on hover;
    /// clicking opens it in the Skills tab. `dim` is for locked or off-target skills.
    pub fn skill_link(&self, ui: &mut egui::Ui, id: u32, dim: bool) {
        let Some(s) = self.kb.skills.get(&id) else {
            ui.label(format!("Skill {id}"));
            return;
        };
        let color = tier_color(ui, s.tier());
        let color = if dim {
            color.gamma_multiply(0.45)
        } else {
            color
        };
        let button = egui::Button::new(RichText::new(&s.name).size(13.0).color(color))
            .fill(color.gamma_multiply(0.10))
            .stroke(Stroke::new(1.0, color.gamma_multiply(0.45)))
            .corner_radius(CornerRadius::same(12))
            .small();
        let hover = format!(
            "{} · {} SP\n{}",
            t!(s.tier()),
            s.sp,
            crate::skill_text::summary_line(s, self.sim_data.as_deref(), &self.kb)
        );
        if ui.add(button).on_hover_text(hover).clicked() {
            self.jump.set(Some(Jump::Skill(id)));
        }
    }

    /// Open one of the Career tab's pages.
    pub fn go_career(&mut self, page: CareerTab) {
        self.tab = Tab::Career;
        self.career_tab = page;
    }

    fn apply_jump(&mut self) {
        match self.jump.take() {
            Some(Jump::Uma(id)) => {
                self.tab = Tab::Collection;
                self.collection_tab = CollectionTab::Umas;
                self.umas.selected = Some(id);
            }
            Some(Jump::Card(id)) => {
                self.tab = Tab::Collection;
                self.collection_tab = CollectionTab::Cards;
                self.cards.selected = Some(id);
            }
            Some(Jump::Skill(id)) => {
                self.tab = Tab::Collection;
                self.collection_tab = CollectionTab::Skills;
                self.skills.selected = Some(id);
                self.skills.available_only = false;
                self.skills.scroll_to = true;
            }
            None => {}
        }
    }

    /// Whether a tab is currently configured to be hidden from the top bar. Home can never be hidden.
    pub(crate) fn is_tab_hidden(&self, tab: Tab) -> bool {
        match tab {
            Tab::Home => false,
            Tab::Collection => self.hidden_tabs.contains("collection"),
            Tab::CardGallery => self.hidden_tabs.contains("card_gallery"),
            Tab::Career => self.hidden_tabs.contains("career"),
            Tab::Ask => self.hidden_tabs.contains("ask"),
            Tab::Music => self.hidden_tabs.contains("music"),
            Tab::Live => self.hidden_tabs.contains("live"),
            Tab::Notes => true,
        }
    }

    /// Hide or show a tab on the top bar and save the choice to settings.json.
    pub(crate) fn set_tab_hidden(&mut self, key: &str, hidden: bool) {
        if !matches!(
            key,
            "collection" | "card_gallery" | "career" | "ask" | "music" | "live"
        ) {
            return;
        }
        if hidden {
            self.hidden_tabs.insert(key.to_string());
        } else {
            self.hidden_tabs.remove(key);
        }
        let mut list: Vec<String> = self.hidden_tabs.iter().cloned().collect();
        list.sort();
        settings::set("hidden_tabs", serde_json::json!(list));
    }

    /// Enables or disables the Winning Live viewer plug-in, persists to settings.json,
    /// and ensures shared game catalogs are loaded if configured.
    pub(crate) fn set_gamelive_enabled(&mut self, enabled: bool) {
        self.gamelive.set_enabled(enabled);
        if enabled {
            let mut any_loaded = false;
            if self.gameaudio.global.is_configured() {
                if !self.gameaudio.global.is_ready()
                    && self.gameaudio.global.status != gameaudio::GameAudioStatus::Loading
                {
                    self.gameaudio
                        .start_load_region(gameaudio::GameRegion::Global);
                }
                any_loaded = true;
            }
            if self.gameaudio.jp.is_configured() {
                if !self.gameaudio.jp.is_ready()
                    && self.gameaudio.jp.status != gameaudio::GameAudioStatus::Loading
                {
                    self.gameaudio.start_load_region(gameaudio::GameRegion::Jp);
                }
                any_loaded = true;
            }
            if !any_loaded && self.gameaudio.detected_installs.is_empty() {
                self.gameaudio.start_detection();
            }
        } else if self.tab == Tab::Live {
            self.tab = Tab::Home;
        }
    }

    /// Navigates to a tab or sub-tab from a deep-link query string such as `?tab=live`.
    pub(crate) fn open_deep_link(&mut self, link: &str) -> bool {
        let query = link
            .split_once('?')
            .map(|(_, q)| q)
            .unwrap_or_else(|| link.trim_start_matches('/'));
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k.trim().eq_ignore_ascii_case("tab")
            {
                match v.trim().to_lowercase().as_str() {
                    "home" => {
                        self.tab = Tab::Home;
                        self.close_setup();
                        return true;
                    }
                    "collection" => {
                        self.tab = Tab::Collection;
                        self.close_setup();
                        return true;
                    }
                    "gallery" | "card_gallery" | "encyclopedia" => {
                        self.tab = Tab::CardGallery;
                        self.close_setup();
                        return true;
                    }
                    "career" => {
                        self.tab = Tab::Career;
                        self.close_setup();
                        return true;
                    }
                    "ask" => {
                        self.tab = Tab::Ask;
                        self.close_setup();
                        return true;
                    }
                    "music" if self.gameaudio.enabled => {
                        self.tab = Tab::Music;
                        self.close_setup();
                        return true;
                    }
                    "live" if self.gamelive.enabled => {
                        self.tab = Tab::Live;
                        self.close_setup();
                        return true;
                    }
                    _ => {}
                }
            }
        }
        false
    }

    /// Pin or unpin a tab, saving to settings.json.
    pub(crate) fn set_pinned_tab(&mut self, tab: Option<Tab>) {
        self.pinned_tab = tab;
        if let Some(t) = tab {
            settings::set("pinned_tab", serde_json::json!(t.key()));
        } else {
            settings::set("pinned_tab", serde_json::Value::Null);
        }
    }

    /// Toggle or set whether the pinned tab opens on startup, saving to settings.json.
    pub(crate) fn set_open_pinned_tab_on_start(&mut self, open: bool) {
        self.open_pinned_tab_on_start = open;
        settings::set("open_pinned_tab_on_start", serde_json::json!(open));
    }

    /// Sets default vocal volume for Live and persists to settings.
    pub(crate) fn set_live_vocal_default_volume(&mut self, volume: f32) {
        self.gameaudio.set_live_vocal_default_volume(volume);
        self.live_tab.lineup.vocal_volume = self.gameaudio.live_vocal_default_volume;
        if self.live_tab.selected_music_id.is_some() {
            crate::gamelive::sync_live_mixer(&self.gameaudio, &self.live_tab.lineup);
        }
    }

    /// The list of tabs to display in the top navigation bar, respecting hidden settings.
    pub(crate) fn visible_tabs(&self) -> Vec<Tab> {
        let mut tabs = vec![Tab::Home];
        if !self.is_tab_hidden(Tab::Collection) {
            tabs.push(Tab::Collection);
        }
        if !self.is_tab_hidden(Tab::CardGallery) {
            tabs.push(Tab::CardGallery);
        }
        if !self.is_tab_hidden(Tab::Career) {
            tabs.push(Tab::Career);
        }
        if !self.is_tab_hidden(Tab::Ask) {
            tabs.push(Tab::Ask);
        }
        if self.gameaudio.enabled && !self.is_tab_hidden(Tab::Music) {
            tabs.push(Tab::Music);
        }
        if self.gamelive.enabled && !self.is_tab_hidden(Tab::Live) {
            tabs.push(Tab::Live);
        }
        tabs
    }

    // -----------------------------------------------------------------------
    // Chrome

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        let p = theme::pal(ui);
        ui.horizontal(|ui| {
            ui.set_min_height(34.0);
            // The mascot's head as the logo.
            let logo = egui::Image::new(egui::include_image!("../assets/chibi/seiun_102001_0010.png"))
                .uv(egui::Rect::from_min_max(egui::pos2(0.22, 0.08), egui::pos2(0.78, 0.56)))
                .fit_to_exact_size(vec2(34.0, 34.0));
            ui.add(logo);
            ui.label(semibold("UmaYu", 21.0));
            ui.add_space(14.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            let mut pin_action: Option<Option<Tab>> = None;
            for tab in self.visible_tabs() {
                let (icon, label, what) = tab.info();
                let is_pinned = self.pinned_tab == Some(tab);
                let label_text = if matches!(tab, Tab::Music | Tab::Live) {
                    if is_pinned {
                        format!("{icon} {} {} 📌", t!(label), t!("(Beta)"))
                    } else {
                        format!("{icon} {} {}", t!(label), t!("(Beta)"))
                    }
                } else if is_pinned {
                    format!("{icon} {} 📌", t!(label))
                } else {
                    format!("{icon} {}", t!(label))
                };
                let text = RichText::new(label_text).size(14.5);
                let on = self.tab == tab && !self.onboarding.open;
                let hover_text = if is_pinned {
                    format!("{} • {}", t!(what), t!("Pinned favorite (Right-click to unpin)"))
                } else {
                    format!("{} • {}", t!(what), t!("Right-click to pin"))
                };
                let resp = ui.add(egui::Button::selectable(on, text).min_size(vec2(0.0, 30.0))).on_hover_text(hover_text);
                if resp.clicked() {
                    self.tab = tab;
                    self.close_setup();
                }
                resp.context_menu(|ui| {
                    if is_pinned {
                        ui.label(semibold(t!("📌 Pinned favorite tab"), 13.0));
                        ui.add_space(2.0);
                        if ui.button(t!("Unpin tab")).clicked() {
                            pin_action = Some(None);
                            ui.close();
                        }
                    } else if ui.button(t!("📌 Pin as favorite")).clicked() {
                        pin_action = Some(Some(tab));
                        ui.close();
                    }
                });
            }
            if let Some(new_pin) = pin_action {
                self.set_pinned_tab(new_pin);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let cog = egui::Button::new(RichText::new("⚙").size(17.0).color(p.text)).min_size(vec2(32.0, 30.0));
                if ui.add(cog).on_hover_text(t!("Settings (Ctrl+,): your profile, language, look and theme, game data, the AI assistant")).clicked() {
                    self.open_settings(self.settings.page);
                }
                let help = egui::Button::new(RichText::new("?").size(16.0).color(p.text)).min_size(vec2(32.0, 30.0));
                if ui.add(help).on_hover_text(t!("Help (?): what each tab does, how to plan a career, and the game's words")).clicked() {
                    self.help_open = true;
                }
                if ui.add(egui::Button::new("🔄").min_size(vec2(32.0, 30.0))).on_hover_text(t!("Reload (F5): re-read your roster, game data and plans from disk")).clicked() {
                    self.reload();
                    self.toast(t!("Reloaded your roster, game data and plans."), ui_util::ToastKind::Success);
                }
                // Quick access to the window layout engine while a 3D session is on screen; the
                // same action sits in Settings → Appearance and on Ctrl+Shift+L.
                if self.gamelive.unity.is_active() || self.race3d.is_active() {
                    let arrange = egui::Button::new(RichText::new("⊞").size(17.0).color(p.text))
                        .min_size(vec2(32.0, 30.0));
                    if ui
                        .add(arrange)
                        .on_hover_text(t!("Arrange UmaYu, 3D windows and control pop-ups (Ctrl+Shift+L)"))
                        .clicked()
                    {
                        self.arrange_windows_now();
                    }
                }
            });
        });
    }

    /// Re-arranges every window on demand: the top-bar ⊞ button, `Ctrl+Shift+L` and the Settings
    /// button all come through here.
    pub(crate) fn arrange_windows_now(&mut self) {
        self.window_layout.request_arrange_now();
        self.toast(
            t!("Arranged UmaYu, the 3D windows and the control windows."),
            ui_util::ToastKind::Success,
        );
    }

    /// Open the notes page; its Back button returns to the page you were on.
    pub fn open_notes(&mut self) {
        if self.tab != Tab::Notes {
            self.notes_back = self.tab;
        }
        self.tab = Tab::Notes;
        self.onboarding.open = false;
    }

    /// Switch dark, light or System, and save it.
    fn set_mode(&mut self, ctx: &egui::Context, mode: theme::Mode) {
        self.mode = mode;
        theme::set_mode(ctx, mode);
        self.dark = theme::is_dark(ctx);
        settings::set("theme", serde_json::json!(mode.key()));
        self.sync_race3d_ui();
    }

    /// Pushes UmaYu's current language, Light/Dark mode, and Look accent to an active Race 3D session.
    pub(crate) fn sync_race3d_ui(&mut self) {
        self.race3d
            .send_ui_prefs(lang::current(), self.dark, self.look);
    }

    /// Stops any active Race 3D session and clears Race 3D prompts/jobs when Developer mode is disabled.
    /// Returns `true` if a Race 3D run, job, or prompt was actually active.
    pub(crate) fn stop_developer_race3d(&mut self) -> bool {
        let was_active = self.race3d.is_active()
            || self.sim.field_job.is_some()
            || self.sim.run_choice.is_some()
            || self.race_dock_plugin.is_open
            || self.race_leave_prompt;
        self.sim.run_choice = None;
        if let Some(job) = self.sim.field_job.take() {
            job.progress
                .cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.race3d.shutdown();
        self.race_dock_plugin.reset();
        self.race_leave_prompt = false;
        was_active
    }

    /// Show a short message at the bottom of the window (from code without a `Context`).
    pub fn toast(&self, text: impl Into<String>, kind: ui_util::ToastKind) {
        self.pending_toasts
            .borrow_mut()
            .push((text.into(), kind, None));
    }

    /// A toast with a button, e.g. "Show" for a saved file.
    pub fn toast_action(
        &self,
        text: impl Into<String>,
        kind: ui_util::ToastKind,
        label: &str,
        action: ui_util::ToastAction,
    ) {
        self.pending_toasts
            .borrow_mut()
            .push((text.into(), kind, Some((label.into(), action))));
    }

    /// A message with a flag for "this is a warning" (the old status-line pair), as a toast.
    pub fn toast_flag(&self, (text, warn): (String, bool)) {
        self.toast(
            text,
            if warn {
                ui_util::ToastKind::Warn
            } else {
                ui_util::ToastKind::Success
            },
        );
    }

    /// A success or an error, as a toast.
    pub fn toast_result(&self, result: Result<String, String>) {
        match result {
            Ok(m) => self.toast(m, ui_util::ToastKind::Success),
            Err(e) => self.toast(e, ui_util::ToastKind::Error),
        }
    }

    /// Hand this frame's toasts to egui, draw them, and carry out a clicked button.
    fn show_toasts(&mut self, ctx: &egui::Context) {
        for (text, kind, action) in self.pending_toasts.borrow_mut().drain(..) {
            match action {
                Some((label, a)) => ui_util::toast_action(ctx, text, kind, &label, a),
                None => ui_util::toast(ctx, text, kind),
            }
        }
        match ui_util::show_toasts(ctx) {
            // Show the file selected in Explorer (or open a folder).
            Some(ui_util::ToastAction::Open(path)) => {
                let result = if path.is_dir() {
                    std::process::Command::new("explorer").arg(&path).spawn()
                } else {
                    std::process::Command::new("explorer")
                        .arg(format!("/select,{}", path.display()))
                        .spawn()
                };
                if let Err(e) = result {
                    self.toast(
                        tf!("Couldn't open {}: {}", path.display(), e),
                        ui_util::ToastKind::Error,
                    );
                }
            }
            Some(ui_util::ToastAction::Undo) => self.undo_setup(),
            Some(ui_util::ToastAction::OpenPlan(path)) => {
                if self.open_plan_file(&path) {
                    self.go_career(CareerTab::Plan);
                }
            }
            Some(ui_util::ToastAction::AgentUndo(idx)) => {
                let r = self.agent_undo(idx);
                self.toast_result(r);
            }
            None => {}
        }
    }

    /// Keyboard shortcuts: Ctrl+1…4 tabs, Ctrl+F search, Ctrl+S save the plan, F5 reload,
    /// Ctrl+Shift+L arrange the windows, Esc close, ? help. Listed in Help and Settings → About
    /// from [`crate::shortcuts::APP_SHORTCUTS`].
    fn shortcuts(&mut self, ctx: &egui::Context) {
        use egui::{Key, KeyboardShortcut, Modifiers};
        let typing = ctx.egui_wants_keyboard_input();
        if self.factory_reset.is_active() {
            if self.factory_reset.confirm_open
                && !typing
                && ctx.input(|i| i.key_pressed(Key::Escape))
            {
                self.factory_reset.confirm_open = false;
                self.factory_reset.typed.clear();
            }
            return;
        }
        let mut tabs = vec![
            Tab::Home,
            Tab::Collection,
            Tab::CardGallery,
            Tab::Career,
            Tab::Ask,
        ];
        if self.gameaudio.enabled {
            tabs.push(Tab::Music);
        }
        if self.gamelive.enabled {
            tabs.push(Tab::Live);
        }
        for (i, tab) in tabs.iter().enumerate() {
            let key = [
                Key::Num1,
                Key::Num2,
                Key::Num3,
                Key::Num4,
                Key::Num5,
                Key::Num6,
                Key::Num7,
            ][i];
            if ctx.input_mut(|inp| {
                inp.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, key))
            }) {
                self.tab = *tab;
                self.close_setup();
            }
        }
        if ctx.input_mut(|i| {
            i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::Comma))
        }) {
            self.open_settings(self.settings.page);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::F)))
        {
            self.focus_search.set(true);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::N)))
        {
            if self.tab == Tab::Ask
                && !self.settings.open
                && !self.onboarding.open
                && !self.onboarding.paste.open
                && !self.onboarding.confirm_start_over
                && !self.help_open
                && !self.show_high_volume_modal
                && !self.show_music_beta_modal
                && !self.race_leave_prompt
            {
                self.start_new_chat();
            }
        }
        if ctx.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::S)))
        {
            if (self.tab, self.career_tab) == (Tab::Career, CareerTab::Plan)
                && !self.onboarding.open
            {
                self.save_plan();
            } else {
                self.toast(
                    t!("Ctrl+S saves the plan on Career → Plan."),
                    ui_util::ToastKind::Info,
                );
            }
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F5)) {
            self.reload();
            self.toast(
                t!("Reloaded your roster, game data and plans."),
                ui_util::ToastKind::Success,
            );
        }
        // Ctrl+Shift+L re-arranges every window on demand, the keyboard twin of the top-bar ⊞
        // button and the Settings button.
        if !typing
            && ctx.input_mut(|i| {
                i.consume_shortcut(&KeyboardShortcut::new(
                    Modifiers::COMMAND | Modifiers::SHIFT,
                    Key::L,
                ))
            })
        {
            self.arrange_windows_now();
        }
        // `?` opens Help, unless a text box is taking the keys.
        if !typing
            && ctx.input(|i| {
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Text(t) if t == "?"))
            })
        {
            self.help_open = true;
        }
        // Esc closes the topmost thing: a dropdown or text box handles its own, then Help, a
        // dialog, then the detail panel.
        if !typing && !egui::Popup::is_any_open(ctx) && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.close_topmost();
        }
        // Live playback keys (Space, 0-9, Home, arrows, M, L, C, F11, F12) while the Live tab is
        // open or a 3D session is running; the 3D window handles the same table natively.
        self.live_shortcuts(ctx);
        // Music playback keys (Space, arrows, S, L, M) on the Music tab only.
        self.music_shortcuts(ctx);
    }

    /// The Music playback shortcut layer: only while the Music tab is open, never while a modal
    /// or text field owns the keyboard, and never while Live 3D is claiming the same keys.
    fn music_shortcuts(&mut self, ctx: &egui::Context) {
        if self.tab != Tab::Music
            || self.settings.open
            || self.onboarding.open
            || self.onboarding.paste.open
            || self.factory_reset.is_active()
            || self.show_high_volume_modal
            || self.show_music_beta_modal
        {
            return;
        }
        if self.live_shortcut_target().armed {
            return;
        }
        for key in crate::shortcuts::music_keys(ctx) {
            self.apply_music_key(key);
        }
    }

    /// Carries out one Music shortcut against the built-in mixer.
    fn apply_music_key(&mut self, key: crate::shortcuts::MusicKey) {
        use crate::shortcuts::MusicKey;
        match key {
            MusicKey::TogglePlay => {
                if self.gameaudio.playback_state() == crate::gameaudio::PlaybackState::Playing {
                    self.gameaudio.pause();
                } else {
                    self.gameaudio.play();
                }
            }
            MusicKey::SeekRelative(delta) => {
                let from = f64::from(self.gameaudio.position_secs());
                let duration = f64::from(self.gameaudio.duration_secs());
                let target = crate::shortcuts::seek_target(from, delta, Some(duration));
                self.gameaudio.seek(target as f32);
            }
            MusicKey::Next => {
                if let Some(msg) = self.music.skip_next(&mut self.gameaudio) {
                    self.toast(msg, ui_util::ToastKind::Info);
                }
            }
            MusicKey::Prev => {
                if let Some(msg) = self.music.skip_prev(&mut self.gameaudio) {
                    self.toast(msg, ui_util::ToastKind::Info);
                }
            }
            MusicKey::ToggleShuffle => self.music.toggle_shuffle(),
            MusicKey::CycleLoop => self.music.cycle_loop_mode(&mut self.gameaudio),
            MusicKey::ToggleMute => self.gameaudio.toggle_muted(),
        }
    }

    /// The Live playback shortcut layer in this window. A modal dialog owns the keyboard while
    /// it is open, and typing is handled inside [`crate::shortcuts::live_keys`].
    fn live_shortcuts(&mut self, ctx: &egui::Context) {
        if self.settings.open
            || self.onboarding.open
            || self.onboarding.paste.open
            || self.factory_reset.is_active()
            || self.show_high_volume_modal
            || self.show_music_beta_modal
        {
            return;
        }
        let target = self.live_shortcut_target();
        for key in crate::shortcuts::live_keys(ctx, target) {
            self.apply_live_key(key);
        }
    }

    /// What the Live playback keys can drive in this window right now: the 3D session while it
    /// runs, otherwise the built-in Lite 2D mixer on the Live tab.
    fn live_shortcut_target(&self) -> crate::shortcuts::LiveShortcutTarget {
        let live_3d = self.gamelive.unity.is_active();
        let lite_2d = self.lite_2d_loaded();
        crate::shortcuts::LiveShortcutTarget {
            armed: live_3d || (self.tab == Tab::Live && lite_2d),
            free_camera: self.gamelive.unity.camera() == crate::gamelive::UnityCameraMode::Free,
        }
    }

    /// Runs one step of `UMALORD_JUKEBOX` per call: start the requested song once the Jukebox
    /// catalog is loaded, then apply the queued actions 1.5 s apart. Returns whether it did
    /// anything, so the caller can keep repainting through the animation.
    fn debug_jukebox_step(&mut self) -> bool {
        let Some((music_id, version, _)) = self.debug_jukebox.as_mut() else {
            return false;
        };
        let music_id = *music_id;
        let version = *version;

        if !self.debug_juke_started {
            // Wait for the song table to publish its visible rows, so the queue this starts is
            // the same one a click on the row would build (the table populates a frame later).
            // On the Files sub-tab the Jukebox table never renders, so the queue falls back to
            // the single requested song — enough to capture the docked player.
            let jukebox_table_visible = self.music.sub_tab == tab_music::MusicSubTab::Jukebox;
            if jukebox_table_visible && !self.music.juke_rows_ready() {
                return true;
            }
            let Some(song) = self
                .gameaudio
                .master
                .jukebox_songs
                .iter()
                .find(|s| s.music_id == music_id)
                .cloned()
            else {
                return false;
            };
            self.debug_juke_started = true;
            self.tab = Tab::Music;
            self.music.juke_selected_id = Some(music_id);
            self.music.start_juke_queue(music_id, version);
            self.gameaudio.play_jukebox_song(&song, version);
            self.gameaudio
                .set_loop(self.music.juke_loop_mode == tab_music::LoopMode::One);
            self.debug_juke_next =
                std::time::Instant::now() + std::time::Duration::from_millis(1500);
            return true;
        }

        if std::time::Instant::now() < self.debug_juke_next {
            return true;
        }

        let Some(action) = self
            .debug_jukebox
            .as_mut()
            .and_then(|(_, _, a)| a.pop_front())
        else {
            self.debug_jukebox = None;
            return false;
        };
        self.debug_juke_next = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        match action.as_str() {
            "next" => {
                self.music.skip_next(&mut self.gameaudio);
            }
            "prev" => {
                self.music.skip_prev(&mut self.gameaudio);
            }
            "pause" => self.gameaudio.pause(),
            "play" => self.gameaudio.play(),
            "stop" => {
                self.gameaudio.stop();
                self.music.player_anim.reset_track();
            }
            "shuffle" => self.music.toggle_shuffle(),
            "loop" => self.music.cycle_loop_mode(&mut self.gameaudio),
            "zoom" => self.music.player_anim.toggle_zoom(),
            other => {
                if let Some(secs) = other.strip_prefix("seek:") {
                    if let Ok(target) = secs.trim().parse::<f32>() {
                        self.gameaudio.seek(target);
                    }
                }
            }
        }
        true
    }

    /// Whether a Lite 2D performance is loaded in the built-in mixer.
    fn lite_2d_loaded(&self) -> bool {
        !self.live_tab.unity_mode && self.gameaudio.current_live_score.is_some()
    }

    /// Carries out one Live playback shortcut: over IPC to the 3D window when it is running,
    /// otherwise against the built-in Lite 2D mixer.
    fn apply_live_key(&mut self, key: crate::shortcuts::LiveKey) {
        use crate::shortcuts::LiveKey;
        if self.gamelive.unity.is_active() {
            crate::shortcuts::apply_live_3d_key(key, &mut self.gamelive.unity, &mut self.live_tab);
            return;
        }
        if !self.lite_2d_loaded() {
            return;
        }
        match key {
            LiveKey::TogglePlay => {
                if self.gameaudio.playback_state() == crate::gameaudio::PlaybackState::Playing {
                    self.gameaudio.pause();
                } else {
                    self.gameaudio.play();
                }
            }
            LiveKey::SeekStart => self.lite_seek(0.0),
            LiveKey::SeekMinute(minute) => {
                let target = crate::shortcuts::minute_seek_target(
                    minute,
                    Some(f64::from(self.gameaudio.duration_secs())),
                );
                self.lite_seek(target as f32);
            }
            LiveKey::SeekRelative(delta) => {
                let from = f64::from(self.gameaudio.position_secs());
                let target = crate::shortcuts::seek_target(
                    from,
                    delta,
                    Some(f64::from(self.gameaudio.duration_secs())),
                );
                self.lite_seek(target as f32);
            }
            LiveKey::ToggleMute => self.gameaudio.toggle_muted(),
            LiveKey::ToggleLyrics => {
                self.live_tab.lineup.show_lyrics = !self.live_tab.lineup.show_lyrics;
            }
            // Camera, window mode, capture and recording exist only in the 3D window.
            LiveKey::CycleCamera
            | LiveKey::ToggleWindowMode
            | LiveKey::Screenshot
            | LiveKey::ToggleRecording => {}
        }
    }

    /// Seeks the built-in Lite 2D mixer, kept short of the end of the track.
    fn lite_seek(&mut self, secs: f32) {
        let max = (self.gameaudio.duration_secs() - 0.5).max(0.0);
        self.gameaudio.seek(secs.clamp(0.0, max));
    }

    /// Esc: close Help, an open dialog, or the selection's detail panel, in that order.
    fn close_topmost(&mut self) {
        if self.close_prompt_open {
            self.cancel_close_prompt();
        } else if self.settings.open || self.onboarding.paste.open {
            // Modals close themselves on Esc.
        } else if self.show_high_volume_modal {
            self.show_high_volume_modal = false;
            self.pending_high_volume = None;
        } else if self.show_music_beta_modal {
            self.show_music_beta_modal = false;
            settings::set("music_beta_notice_seen", serde_json::json!(true));
        } else if self.tab == Tab::Ask && self.ask.beta_ui && !self.ask.beta_notice_seen {
            self.ask.beta_notice_seen = true;
            settings::set("ask_beta_notice_seen", serde_json::json!(true));
        } else if self.help_open {
            self.help_open = false;
        } else if self.onboarding.confirm_start_over {
            self.onboarding.confirm_start_over = false;
        } else if self.cards.add.open {
            self.cards.add.open = false;
        } else if self.planner.picker.is_some() {
            self.planner.picker = None;
        } else if self.onboarding.open {
            // Setup: unpick the picked tiles, then close the editor.
            if !self.onboarding.multi.is_empty() {
                self.onboarding.multi.clear();
            } else {
                self.onboarding.selected = None;
            }
        } else if self.tab == Tab::CardGallery && self.gallery.selected.is_some() {
            self.gallery.selected = None;
        } else if self.tab == Tab::Collection {
            match self.collection_tab {
                CollectionTab::Umas => self.umas.selected = None,
                CollectionTab::Cards => self.cards.selected = None,
                CollectionTab::Skills => self.skills.selected = None,
            }
        }
    }

    /// The chibi pose for the page that's open (see `ui_util::chibi_image`).
    fn pose(&self) -> u8 {
        match self.tab {
            Tab::Home => 0,
            Tab::Collection | Tab::CardGallery => 1,
            Tab::Career => match self.career_tab {
                CareerTab::Plan => 2,
                CareerTab::Race => 3,
                CareerTab::Results => 4,
            },
            Tab::Ask | Tab::Notes | Tab::Music | Tab::Live => 5,
        }
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        let weak = theme::pal(ui).weak;
        ui.style_mut().override_text_style = Some(egui::TextStyle::Small);
        ui.style_mut().visuals.override_text_color = Some(weak);
        // On a narrow window the labels shorten and the full text moves to the hover, so the
        // line never runs off the edge.
        let narrow = ui.available_width() < 1250.0;
        ui.horizontal(|ui| {
            if let Some(name) = &self.roster.profile {
                ui.label(format!("👤 {name}")).on_hover_text(t!("Whose account this is. ⚙ Settings → Profile renames it or switches accounts."));
                ui.separator();
            }
            if let Some(server) = &self.roster.server {
                let short = server.split(" (").next().unwrap_or(server);
                ui.label(if narrow { format!("🌐 {short}") } else { format!("🌐 Server: {server}") }).on_hover_text(format!("Server: {server}"));
                ui.separator();
            }
            match &self.source {
                Source::Folder(p) => ui.label(if narrow { t!("📁 Data folder") } else { t!("📁 Your data folder") }).on_hover_text(p.display().to_string()),
                Source::Embedded => ui.label(RichText::new(t!("⚠ Using a built-in snapshot: the UmaYu folder wasn't found")).color(theme::pal(ui).warn)),
            };
            if let Some(d) = &self.roster.cards_updated {
                ui.separator();
                ui.label(if narrow { format!("Roster {d}") } else { tf!("Roster last updated {}", d) }).on_hover_text(tf!("Your roster files were last updated {}.", d));
            }
            ui.separator();
            match (&self.kb.error, &self.kb.built) {
                (Some(e), _) => {
                    ui.label(RichText::new(t!("⚠ Game data missing: run tools/update_knowledge.py")).color(theme::pal(ui).warn)).on_hover_text(e);
                }
                (None, built) => {
                    let day = built.as_ref().map(|b| b[..10.min(b.len())].to_string());
                    let text = match (&day, narrow) {
                        (Some(d), true) => format!("uma.guide {d}"),
                        (Some(d), false) => tf!("Game data from uma.guide, {}", d),
                        (None, _) => t!("Game data from uma.guide").to_string(),
                    };
                    ui.label(text).on_hover_text(tf!(
                        "Game data from uma.guide{}. Global server: {} umas · {} support cards · {} skills",
                        day.map(|d| format!(", {d}")).unwrap_or_default(),
                        self.kb.umas.len(),
                        self.kb.cards.len(),
                        self.kb.skills.len()
                    ));
                }
            }
            ui.separator();
            let (text, hover, warn) = self.live_status();
            let text = if narrow { text.replace(" (umamusume.com)", "") } else { text };
            let r = ui.label(if warn { RichText::new(text).color(theme::pal(ui).warn) } else { RichText::new(text) });
            if !hover.is_empty() {
                r.on_hover_text(hover);
            }
            if !self.roster.warnings.is_empty() {
                ui.separator();
                let n = self.roster.warnings.len();
                let text = if narrow { tf!("⚠ {} unread lines", n) } else { tf!("⚠ {} lines in your roster files couldn't be read", n) };
                ui.label(RichText::new(text).color(theme::pal(ui).warn)).on_hover_text(tf!("{} lines in your roster files couldn't be read:\n{}", n, self.roster.warnings.join("\n")));
            }
        });
    }

    /// A soft sky behind the pages, with the theme's decorations toward the bottom right. Painted
    /// before the pages, whose panels are see-through. Chibi Seiun Sky isn't painted here: she's
    /// laid out where nothing else is (`ui_util::chibi`), so she never covers content.
    fn paint_background(&self, ui: &egui::Ui, rect: egui::Rect) {
        let p = theme::palette(self.dark);
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, CornerRadius::ZERO, p.bg);
        // Ink is high contrast: the plain page colour, nothing behind the content.
        if !self.mascot || theme::look() == theme::Look::Ink {
            return;
        }
        // Sky: the page colour at the top, fading toward the theme's colour at the bottom.
        let sky = p.sky;
        let mut mesh = egui::Mesh::default();
        mesh.colored_vertex(rect.left_top(), p.bg);
        mesh.colored_vertex(rect.right_top(), p.bg);
        mesh.colored_vertex(rect.right_bottom(), sky);
        mesh.colored_vertex(rect.left_bottom(), p.bg.lerp_to_gamma(sky, 0.45));
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(egui::Shape::mesh(mesh));
        let size = (rect.height() * 0.36).clamp(170.0, 270.0);
        let base = rect.right_bottom() - vec2(size * 0.62, 18.0);
        // Fixed scatter positions (0..1 across the page), so the decorations don't move between frames.
        let scatter = |n: usize, seed: u32| {
            let mut s = seed;
            (0..n).map(move |_| {
                let mut next = || {
                    s ^= s << 13;
                    s ^= s >> 17;
                    s ^= s << 5;
                    (s % 10_000) as f32 / 10_000.0
                };
                (next(), next(), next())
            })
        };
        match theme::look() {
            theme::Look::Sky | theme::Look::Sakura => {
                // Soft clouds in the corner.
                let cloud = egui::Color32::from_white_alpha(if self.dark { 10 } else { 70 });
                for (dx, dy, r) in [
                    (-0.95, -0.12, 0.30),
                    (-0.62, -0.22, 0.38),
                    (-0.25, -0.12, 0.30),
                    (-1.6, -0.75, 0.16),
                    (-1.36, -0.82, 0.20),
                    (-1.12, -0.74, 0.15),
                ] {
                    painter.circle_filled(base + vec2(dx * size, dy * size), r * size, cloud);
                }
            }
            theme::Look::Sunset => {
                // A low evening sun with a soft glow, behind her.
                let sun = rect.right_bottom() - vec2(size * 1.05, size * 0.55);
                let glow = if self.dark {
                    egui::Color32::from_rgb(251, 146, 60)
                } else {
                    egui::Color32::from_rgb(253, 186, 116)
                };
                for (r, a) in [(1.0, 0.05), (0.75, 0.08), (0.52, 0.14)] {
                    painter.circle_filled(sun, size * r, glow.gamma_multiply(a));
                }
                painter.circle_filled(
                    sun,
                    size * 0.34,
                    glow.gamma_multiply(if self.dark { 0.35 } else { 0.6 }),
                );
                let cloud = egui::Color32::from_white_alpha(if self.dark { 8 } else { 60 });
                for (dx, dy, r) in [
                    (-0.4, -0.08, 0.26),
                    (-0.08, -0.14, 0.32),
                    (-1.7, -0.5, 0.14),
                    (-1.5, -0.56, 0.18),
                ] {
                    painter.circle_filled(base + vec2(dx * size, dy * size), r * size, cloud);
                }
            }
            theme::Look::Night => {
                // Stars over the upper page, brighter ones bigger, and a moon.
                let star = if self.dark {
                    egui::Color32::from_rgb(226, 222, 255)
                } else {
                    egui::Color32::from_rgb(124, 92, 220)
                };
                for (x, y, b) in scatter(70, 0x9e37_79b9) {
                    let pos = rect.left_top() + vec2(x * rect.width(), y * y * rect.height() * 0.9);
                    painter.circle_filled(
                        pos,
                        0.8 + b * 1.6,
                        star.gamma_multiply(if self.dark {
                            0.25 + b * 0.45
                        } else {
                            0.18 + b * 0.3
                        }),
                    );
                }
                let moon = rect.right_bottom() - vec2(size * 1.25, size * 1.05);
                let light = if self.dark {
                    egui::Color32::from_rgb(240, 236, 210)
                } else {
                    egui::Color32::WHITE
                };
                painter.circle_filled(moon, size * 0.36, light.gamma_multiply(0.05));
                painter.circle_filled(
                    moon,
                    size * 0.2,
                    light.gamma_multiply(if self.dark { 0.55 } else { 0.9 }),
                );
            }
            theme::Look::Track => {
                // The rails of a racetrack's far turn, sweeping across the bottom of the page.
                let rail = if self.dark {
                    egui::Color32::from_white_alpha(22)
                } else {
                    egui::Color32::from_rgb(146, 100, 0).gamma_multiply(0.22)
                };
                let center = rect.right_bottom() + vec2(-size * 0.2, size * 1.9);
                for (r, w) in [(size * 2.3, 2.0), (size * 2.55, 1.2)] {
                    let pts: Vec<egui::Pos2> = (0..=48)
                        .map(|i| {
                            let a = std::f32::consts::PI * (1.0 + 0.5 * i as f32 / 48.0);
                            center + vec2(a.cos() * r * 1.6, a.sin() * r)
                        })
                        .collect();
                    painter.add(egui::Shape::line(pts, egui::Stroke::new(w, rail)));
                }
                // Furlong posts on the inner rail.
                for i in 0..7 {
                    let a = std::f32::consts::PI * (1.0 + 0.5 * (i as f32 + 0.5) / 7.0);
                    let at = center + vec2(a.cos() * size * 2.3 * 1.6, a.sin() * size * 2.3);
                    painter.line_segment([at, at - vec2(0.0, 14.0)], egui::Stroke::new(2.0, rail));
                }
            }
            theme::Look::Ink => {}
        }
        if theme::look() == theme::Look::Sakura {
            // Petals drifting down the page.
            let petal = if self.dark {
                egui::Color32::from_rgb(244, 143, 177)
            } else {
                egui::Color32::from_rgb(236, 112, 158)
            };
            for (x, y, b) in scatter(34, 0x85eb_ca6b) {
                let pos = rect.left_top() + vec2(x * rect.width(), y * rect.height());
                let r = 3.0 + b * 4.0;
                painter.add(egui::Shape::ellipse_filled(
                    pos,
                    vec2(r, r * 0.6),
                    petal.gamma_multiply(if self.dark {
                        0.16 + b * 0.18
                    } else {
                        0.18 + b * 0.22
                    }),
                ));
            }
        }
    }

    /// What each tab is for, how to get started, and the game words the app uses.
    fn help_window(&mut self, ctx: &egui::Context) {
        let mut open = self.help_open;
        let screen = ctx.content_rect();
        let win_width = (screen.width() - 48.0).clamp(520.0, 800.0);
        let win_height = (screen.height() - 80.0).clamp(360.0, 780.0);

        enum HelpJump {
            Tab(Tab),
            Collection(CollectionTab),
            Career(CareerTab),
            Music(tab_music::MusicSubTab),
            Live(tab_live::LiveSubTab),
            Notes,
        }
        let mut go: Option<HelpJump> = None;

        egui::Window::new(semibold(t!("❓ Help"), 18.0))
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .default_size([win_width, win_height])
            .min_width(460.0)
            .min_height(320.0)
            .max_width((screen.width() - 20.0).max(460.0))
            .max_height((screen.height() - 30.0).max(320.0))
            .collapsible(false)
            .resizable(true)
            .show(ctx, |ui| {
                let p = theme::pal(ui);

                // Top section pills for rapid scanning
                let sec_id = ui.make_persistent_id("help_active_section");
                let mut active_section: usize = ui.data(|d| d.get_temp(sec_id)).unwrap_or(0);

                let search_id = ui.make_persistent_id("help_glossary_search");
                let mut search_query: String = ui.data(|d| d.get_temp(search_id)).unwrap_or_default();

                ui.horizontal_wrapped(|ui| {
                    let sections = [
                        t!("All"),
                        t!("Pages & tabs"),
                        t!("Career workflow"),
                        t!("Shortcuts"),
                        t!("Glossary"),
                    ];
                    for (idx, label) in sections.iter().enumerate() {
                        let selected = active_section == idx;
                        let text = if selected {
                            semibold(*label, 13.0).color(p.on_accent)
                        } else {
                            RichText::new(*label).size(13.0).color(p.weak)
                        };
                        let fill = if selected { p.accent } else { p.raised };
                        let stroke = if selected {
                            Stroke::new(1.0, p.accent_strong)
                        } else {
                            Stroke::new(1.0, p.border)
                        };
                        let btn = egui::Button::new(text)
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(6));
                        if ui.add(btn).clicked() {
                            active_section = idx;
                            ui.data_mut(|d| d.insert_temp(sec_id, active_section));
                        }
                    }
                });
                ui.add_space(8.0);

                let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
                if let Some(y) = self.debug_scroll {
                    area = area.vertical_scroll_offset(y);
                }
                area.show(ui, |ui| {
                    let avail_w = ui.available_width();
                    let term_col_w = (avail_w * 0.28).clamp(115.0, 185.0);

                    // Reusable row with responsive columns
                    let row = |ui: &mut egui::Ui, term: &mut dyn FnMut(&mut egui::Ui), text: RichText| {
                        ui.horizontal_top(|ui| {
                            ui.allocate_ui_with_layout(vec2(term_col_w, 18.0), egui::Layout::left_to_right(egui::Align::Min), |ui| {
                                ui.set_min_width(term_col_w);
                                term(ui);
                            });
                            ui.add(egui::Label::new(text).wrap());
                        });
                        ui.add_space(4.0);
                    };

                    // SECTION 1: Pages & Tabs
                    if active_section == 0 || active_section == 1 {
                        ui_util::card_explained(
                            ui,
                            "What each tab is for",
                            "Overview of UmaYu's main features and navigation.",
                            |ui| {
                                let mut tabs = vec![
                                    Tab::Home,
                                    Tab::Collection,
                                    Tab::CardGallery,
                                    Tab::Career,
                                    Tab::Ask,
                                ];
                                if self.gameaudio.enabled {
                                    tabs.push(Tab::Music);
                                }
                                if self.gamelive.enabled {
                                    tabs.push(Tab::Live);
                                }
                                for tab in tabs {
                                    let (icon, label, what) = tab.info();
                                    let mut open_tab = |ui: &mut egui::Ui| {
                                        let btn_label = if tab == Tab::Music {
                                            semibold(format!("{icon} {}", t!("Music (Beta)")), 14.0)
                                        } else if tab == Tab::Live {
                                            semibold(format!("{icon} {}", t!("Live (Beta)")), 14.0)
                                        } else {
                                            semibold(format!("{icon} {}", t!(label)), 14.0)
                                        };
                                        if ui.link(btn_label).on_hover_text(t!("Go there")).clicked() {
                                            go = Some(HelpJump::Tab(tab));
                                        }
                                    };
                                    row(ui, &mut open_tab, RichText::new(t!(what)).color(p.weak));

                                    // Sub-pages breakdown
                                    match tab {
                                        Tab::Collection => {
                                            let sub_pages = [
                                                (CollectionTab::Umas, "Umas", "Owned umas, outfits, star ranks and awakened potential levels."),
                                                (CollectionTab::Cards, "Support cards", "Owned support cards, limit break levels and training effects."),
                                                (CollectionTab::Skills, "Skills", "Complete skill catalog, SP costs, and acquisition sources."),
                                            ];
                                            for (sub, name, desc) in sub_pages {
                                                let mut open_sub = |ui: &mut egui::Ui| {
                                                    ui.add_space(16.0);
                                                    if ui.link(format!("• {}", t!(name))).on_hover_text(t!("Go there")).clicked() {
                                                        go = Some(HelpJump::Collection(sub));
                                                    }
                                                };
                                                row(ui, &mut open_sub, RichText::new(t!(desc)).size(12.5).color(p.weak));
                                            }
                                        }
                                        Tab::Career => {
                                            for page in [CareerTab::Plan, CareerTab::Race, CareerTab::Results] {
                                                let (icon, name, desc) = page.info();
                                                let mut open_sub = |ui: &mut egui::Ui| {
                                                    ui.add_space(16.0);
                                                    if ui.link(format!("{icon} {}", t!(name))).on_hover_text(t!("Go there")).clicked() {
                                                        go = Some(HelpJump::Career(page));
                                                    }
                                                };
                                                row(ui, &mut open_sub, RichText::new(t!(desc)).size(12.5).color(p.weak));
                                            }
                                        }
                                        Tab::Music => {
                                            let sub_pages = [
                                                (tab_music::MusicSubTab::Files, "Files", "Browse and inspect local CRIWARE audio archives (ACB/AWB), play wave cues, and export WAV."),
                                                (tab_music::MusicSubTab::Jukebox, "Jukebox", "In-game jukebox catalog with short preview and full game-size playback."),
                                            ];
                                            for (sub, name, desc) in sub_pages {
                                                let mut open_sub = |ui: &mut egui::Ui| {
                                                    ui.add_space(16.0);
                                                    if ui.link(format!("• {}", t!(name))).on_hover_text(t!("Go there")).clicked() {
                                                        go = Some(HelpJump::Music(sub));
                                                    }
                                                };
                                                row(ui, &mut open_sub, RichText::new(t!(desc)).size(12.5).color(p.weak));
                                            }
                                        }
                                        Tab::Live => {
                                            let sub_pages = [
                                                (tab_live::LiveSubTab::Studio, "Studio", "Stage preview, camera modes, and performer lineup controls."),
                                                (tab_live::LiveSubTab::Songs, "Songs", "Winning Live song catalog with multi-track vocal parts and performer lineup."),
                                            ];
                                            for (sub, name, desc) in sub_pages {
                                                let mut open_sub = |ui: &mut egui::Ui| {
                                                    ui.add_space(16.0);
                                                    if ui.link(format!("• {}", t!(name))).on_hover_text(t!("Go there")).clicked() {
                                                        go = Some(HelpJump::Live(sub));
                                                    }
                                                };
                                                row(ui, &mut open_sub, RichText::new(t!(desc)).size(12.5).color(p.weak));
                                            }
                                            let mut open_unity_help = |ui: &mut egui::Ui| {
                                                ui.add_space(16.0);
                                                if ui.link(format!("• {}", t!("Unity Live 3D"))).on_hover_text(t!("Go there")).clicked() {
                                                    go = Some(HelpJump::Live(tab_live::LiveSubTab::Studio));
                                                }
                                            };
                                            row(
                                                ui,
                                                &mut open_unity_help,
                                                RichText::new(t!(
                                                    "High-fidelity 3D concert playback via an external Unity window (fork of UmaViewer). Includes official dance motions, dynamic camera timelines, facial expressions, and stage lighting effects. Configure in Settings → Game audio."
                                                ))
                                                .size(12.5)
                                                .color(p.weak),
                                            );
                                        }
                                        _ => {}
                                    }
                                }

                                // Notes and files entry
                                let mut open_notes = |ui: &mut egui::Ui| {
                                    if ui.link(semibold(t!("📝 Notes and files"), 14.0)).on_hover_text(t!("Go there")).clicked() {
                                        go = Some(HelpJump::Notes);
                                    }
                                };
                                row(
                                    ui,
                                    &mut open_notes,
                                    RichText::new(t!("Read the markdown files in this folder: insights, plans, results and your roster files. It's in ⚙ Settings → Data and updates.")).color(p.weak),
                                );
                            },
                        );
                    }

                    // SECTION 2: Career Workflow
                    if active_section == 0 || active_section == 2 {
                        ui_util::card_explained(
                            ui,
                            "Planning a career, start to finish",
                            "Recommended step-by-step workflow from goal setting to result logging.",
                            |ui| {
                                let steps = [
                                    "Open 🏇 Career → 📋 Plan and pick a goal. For a Champions Meeting, click the upcoming one and the course fills in, and the 📈 Meta card shows what the community's PvP sheet recommends for it.",
                                    "Pick a trainee. The ✨ suggestions are the sheet's picks you own (★), then your umas with the best aptitudes for that course.",
                                    "Press ✨ Recommend whole deck, or click each slot to choose cards yourself. The sheet's cards come first (★); hover a card to see why it was picked.",
                                    "Under Skills to buy, press ✨ Auto-pick. It buys the sheet's skills first, then the ones that gain the most on the course, within your skill points.",
                                    "Press 💾 Save plan. ▶ Simulate races the plan on the 🏁 Race sim page.",
                                    "After the career, log what happened on the 🏆 Results page.",
                                ];
                                for (n, step) in steps.iter().enumerate() {
                                    ui.horizontal_top(|ui| {
                                        let badge = RichText::new(format!("{:02}", n + 1))
                                            .family(egui::FontFamily::Name(theme::SEMIBOLD.into()))
                                            .size(13.0)
                                            .color(p.accent);
                                        ui.allocate_ui_with_layout(vec2(26.0, 18.0), egui::Layout::left_to_right(egui::Align::Min), |ui| {
                                            ui.label(badge);
                                        });
                                        ui.add(egui::Label::new(t!(*step)).wrap());
                                    });
                                    ui.add_space(5.0);
                                }
                            },
                        );
                    }

                    // SECTION 3: Keyboard Shortcuts
                    if active_section == 0 || active_section == 3 {
                        ui_util::card_explained(
                            ui,
                            "Keyboard shortcuts",
                            "Every shortcut the app and the Live 3D player understand.",
                            |ui| {
                                let groups = crate::shortcuts::shortcut_groups(
                                    self.gameaudio.enabled,
                                    self.gamelive.enabled,
                                );
                                crate::shortcuts::draw_reference(ui, &groups);
                            },
                        );
                    }

                    // SECTION 4: Glossary
                    if active_section == 0 || active_section == 4 {
                        ui_util::card_explained(
                            ui,
                            "Words you'll see",
                            "General game terms, in short, from knowledge/mechanics.md. Hover a term to see where it comes from.",
                            |ui| {
                                ui.horizontal(|ui| {
                                    let resp = ui.add(
                                        egui::TextEdit::singleline(&mut search_query)
                                            .hint_text(t!("Search terms…"))
                                            .desired_width(ui.available_width().min(320.0)),
                                    );
                                    if resp.changed() {
                                        ui.data_mut(|d| d.insert_temp(search_id, search_query.clone()));
                                    }
                                    if !search_query.is_empty() && ui.button("✖").on_hover_text(t!("Clear search")).clicked() {
                                        search_query.clear();
                                        ui.data_mut(|d| d.insert_temp(search_id, String::new()));
                                    }
                                });
                                ui.add_space(8.0);

                                let q = search_query.trim().to_lowercase();
                                let mut rendered_count = 0;

                                if self.kb.terms.is_empty() {
                                    for (term, meaning) in GLOSSARY {
                                        let trans_meaning = t!(*meaning);
                                        if !q.is_empty() && !term.to_lowercase().contains(&q) && !trans_meaning.to_lowercase().contains(&q) {
                                            continue;
                                        }
                                        rendered_count += 1;
                                        row(ui, &mut |ui| _ = ui.label(semibold(*term, 13.5)), RichText::new(trans_meaning));
                                    }
                                } else {
                                    for t in &self.kb.terms {
                                        let source = if t.source == "general" {
                                            t!("General knowledge of the game").to_string()
                                        } else {
                                            tf!("Source: {}", t.source)
                                        };
                                        let trans_meaning = t!(&t.meaning);
                                        if !q.is_empty()
                                            && !t.term.to_lowercase().contains(&q)
                                            && !t.meaning.to_lowercase().contains(&q)
                                            && !trans_meaning.to_lowercase().contains(&q)
                                        {
                                            continue;
                                        }
                                        rendered_count += 1;
                                        row(
                                            ui,
                                            &mut |ui| _ = ui.label(semibold(&t.term, 13.5)).on_hover_text(&source),
                                            RichText::new(trans_meaning),
                                        );
                                    }
                                }

                                if rendered_count == 0 && !q.is_empty() {
                                    ui.add_space(4.0);
                                    ui.label(RichText::new(t!("No terms match your search.")).italics().color(p.weak));
                                }
                            },
                        );
                    }
                });
            });
        if let Some(jump) = go {
            match jump {
                HelpJump::Tab(tab) => {
                    self.tab = tab;
                    self.close_setup();
                }
                HelpJump::Collection(sub) => {
                    self.tab = Tab::Collection;
                    self.collection_tab = sub;
                    self.close_setup();
                }
                HelpJump::Career(page) => {
                    self.tab = Tab::Career;
                    self.career_tab = page;
                    self.close_setup();
                }
                HelpJump::Music(sub) => {
                    self.tab = Tab::Music;
                    self.music.sub_tab = sub;
                    self.close_setup();
                }
                HelpJump::Live(sub) => {
                    self.tab = Tab::Live;
                    self.live_tab.sub_tab = sub;
                    self.close_setup();
                }
                HelpJump::Notes => {
                    self.open_notes();
                }
            }
        }
        self.help_open = open;
    }

    /// Dev aid for checking the UI without a person at the screen: with
    /// `UMALORD_SCREENSHOT=out.png` the app saves the window ~2.5 s after start, then quits.
    /// `UMALORD_TAB=<tab>`, `UMALORD_VIEW=table` and `UMALORD_SELECT=<id>` set the view;
    /// `UMALORD_SCROLL=<px>` holds the planner scrolled down.
    fn debug_screenshot(&mut self, ctx: &egui::Context) {
        // UMALORD_INSTALL=1: install OpenCode on start if it's missing (before any UMALORD_ASK).
        if self.debug_install {
            self.debug_install = false;
            if self.ask.oc.exe.is_none() {
                self.tab = Tab::Ask;
                self.start_opencode_install(ctx);
            }
        }
        // UMALORD_RACE3D=1: take the 3D branch of the Run popup once the Race page is ready.
        if self.debug_race3d {
            self.race3d_harness(ctx);
        }
        if self.debug_run {
            self.debug_run = false;
            match (self.tab, self.career_tab) {
                (Tab::Career, CareerTab::Race) => self.sim_start(ctx),
                // The planner: ✨ Auto-pick, as if pressed (the optimiser, held until it finishes).
                (Tab::Career, CareerTab::Plan) => self.auto_pick(ctx),
                _ => {}
            }
        }
        // UMALORD_UNITY=1: once the Live catalog and default lineup exist, select the
        // requested song (if any) and launch the UmaYuLive window from the Live tab,
        // as if ▶ 3D Live had been pressed.
        if let Some(song) = self.debug_unity
            && self.tab == Tab::Live
            && !self.gamelive.catalog.songs.is_empty()
        {
            if song > 0 {
                self.select_winning_live_song(song);
            }
            if self.live_tab.selected_music_id.is_some() && !self.live_tab.lineup.slots.is_empty() {
                self.start_unity_live();
                self.debug_unity = None;
            }
        }
        // UMALORD_UNITY_TRANSPORT: drive the mini-player's remote transport steps (see the
        // `debug_unity_transport` doc) through the exact commands the mini-player sends.
        if self.debug_unity_transport.is_some()
            && self.gamelive.unity.is_connected()
            && self.gamelive.unity.last_loaded.is_some()
        {
            let now = std::time::Instant::now();
            if now >= self.debug_transport_next {
                let step = self
                    .debug_unity_transport
                    .as_mut()
                    .and_then(|queue| queue.pop_front());
                self.debug_transport_next = now + std::time::Duration::from_secs(2);
                match step {
                    Some(step) => {
                        let (cmd, arg) = step.split_once(':').unwrap_or((step.as_str(), ""));
                        match cmd {
                            "play" => self.unity_send_transport("play", 0.0),
                            "pause" => self.unity_send_transport("pause", 0.0),
                            "stop" => self.unity_send_transport("stop", 0.0),
                            "seek" => self.unity_send_transport("seek", arg.parse().unwrap_or(0.0)),
                            "kill" => self.gamelive.unity.kill_window(),
                            _ => {}
                        }
                    }
                    None => self.debug_unity_transport = None,
                }
            }
        }
        // UMALORD_UNITY_CAMERA: press the toolbar's camera-mode buttons in order (see the
        // `debug_unity_camera` doc) through the exact code path those buttons use.
        if self.debug_unity_camera.is_some()
            && self.gamelive.unity.is_connected()
            && self.gamelive.unity.last_loaded.is_some()
        {
            let now = std::time::Instant::now();
            if now >= self.debug_camera_next {
                self.debug_camera_next = now + std::time::Duration::from_secs(2);
                let step = self
                    .debug_unity_camera
                    .as_mut()
                    .and_then(|queue| queue.pop_front());
                match step.map(|s| (crate::gamelive::UnityCameraMode::from_wire(&s), s)) {
                    Some((Some(mode), _)) => {
                        self.gamelive.unity.send_camera(mode);
                    }
                    Some((None, bad)) => eprintln!("unknown UMALORD_UNITY_CAMERA step: {bad}"),
                    None => self.debug_unity_camera = None,
                }
            }
        }
        // UMALORD_UNITY_FACE: toggle the toolbar's facial-expression checkbox in order (see
        // the `debug_unity_face` doc) through the exact code path that checkbox uses.
        if self.debug_unity_face.is_some()
            && self.gamelive.unity.is_connected()
            && self.gamelive.unity.last_loaded.is_some()
        {
            let now = std::time::Instant::now();
            if now >= self.debug_face_next {
                self.debug_face_next = now + std::time::Duration::from_secs(2);
                let step = self
                    .debug_unity_face
                    .as_mut()
                    .and_then(|queue| queue.pop_front());
                match step.as_deref() {
                    Some("on") => {
                        self.gamelive.unity.send_fx_face(true);
                    }
                    Some("off") => {
                        self.gamelive.unity.send_fx_face(false);
                    }
                    Some(bad) => eprintln!("unknown UMALORD_UNITY_FACE step: {bad}"),
                    None => self.debug_unity_face = None,
                }
            }
        }
        // UMALORD_UNITY_FX: flip the toolbar's stage-FX checkboxes in order (see the
        // `debug_unity_fx` doc) through the exact code path those checkboxes use.
        if self.debug_unity_fx.is_some()
            && self.gamelive.unity.is_connected()
            && self.gamelive.unity.last_loaded.is_some()
        {
            let now = std::time::Instant::now();
            if now >= self.debug_fx_next {
                self.debug_fx_next = now + std::time::Duration::from_secs(2);
                let step = self
                    .debug_unity_fx
                    .as_mut()
                    .and_then(|queue| queue.pop_front());
                match step {
                    Some((layer, on)) => {
                        let mut fx = self.gamelive.unity.fx();
                        let known = match layer.as_str() {
                            "stage" => {
                                fx.stage = on;
                                true
                            }
                            "cyalume" => {
                                fx.cyalume = on;
                                true
                            }
                            "monitor" => {
                                fx.monitor = on;
                                true
                            }
                            "laser" => {
                                fx.laser = on;
                                true
                            }
                            _ => false,
                        };
                        if known {
                            self.gamelive.unity.send_fx(fx);
                        } else {
                            eprintln!("unknown UMALORD_UNITY_FX step: {layer}");
                        }
                    }
                    None => self.debug_unity_fx = None,
                }
            }
        }
        // UMALORD_UNITY_SNAP: trigger screenshot requests at each specified supersampling scale
        // through the exact code path used by the toolbar screenshot button.
        if self.debug_unity_snap.is_some()
            && self.gamelive.unity.is_connected()
            && self.gamelive.unity.last_loaded.is_some()
        {
            let now = std::time::Instant::now();
            if now >= self.debug_snap_next {
                self.debug_snap_next = now + std::time::Duration::from_secs(2);
                let scale = self.debug_unity_snap.as_mut().and_then(|q| q.pop_front());
                match scale {
                    Some(s) => {
                        self.unity_take_screenshot(Some(s));
                    }
                    None => self.debug_unity_snap = None,
                }
            }
        }
        if self.sim.job.is_none()
            && self.sim.compare.is_some()
            && let Some(t) = self.debug_replay.take()
        {
            self.sim.replay.t = t;
        }
        if self.debug_extra
            && self.sim.job.is_none()
            && self.sim.extra.is_none()
            && self.sim.compare.is_some()
        {
            if self.sim.contribution.is_none() {
                self.start_extra(ctx, tab_sim::ExtraKind::Contribution);
            } else if self.sim.sensitivity.is_none() {
                self.start_extra(ctx, tab_sim::ExtraKind::Sensitivity);
            } else {
                self.debug_extra = false;
            }
        }
        let simulating = self.sim.job.is_some()
            || self.planner.skill_job.is_some()
            || self.planner.pick_job.is_some()
            || self.sim.extra.is_some()
            || self.debug_extra;
        let installing = self.ask.oc.install_rx.is_some() || simulating;
        if self.debug_verify_key {
            self.debug_verify_key = false;
            ask::start_key_verification(ctx, &mut self.ask);
        }
        // UMALORD_ASK=<question>: ask it on start, and hold the screenshot until it's answered.
        if !installing && let Some(q) = self.debug_question.take() {
            self.tab = Tab::Ask;
            self.debug_asked = true;
            self.submit_question(ctx, q);
        }
        if self.debug_jukebox_step() {
            // Playback is animating; keep frames coming so the captures show it moving.
            ctx.request_repaint();
        }
        let Some(path) = self.screenshot_to.clone() else {
            return;
        };
        // No tooltips from wherever the real mouse happens to be over the window.
        if ctx.input(|i| i.time) < 0.5 {
            ctx.all_styles_mut(|s| s.interaction.tooltip_delay = f32::INFINITY);
        }
        // UMALORD_APPROVE=ask: the shot once an approval card has shown for a second (the chat
        // scrolls down to it first).
        if self.ask.shot_on_approval && self.approval_showing() && self.debug_approval_at.is_none()
        {
            self.debug_approval_at = Some(ctx.input(|i| i.time));
        }
        let card_shown = self
            .debug_approval_at
            .is_some_and(|t| ctx.input(|i| i.time) - t > 1.0);
        let asking = self.debug_asked && self.ask_busy() && !card_shown;
        let waiting = (installing
            || asking
            || self.debug_unity_transport.is_some()
            || self.debug_unity_camera.is_some()
            || self.debug_unity_face.is_some()
            || self.debug_unity_fx.is_some()
            || self.debug_unity_snap.is_some())
            && ctx.input(|i| i.time) < 300.0;
        // Timed multi-shot mode (`UMALORD_SHOT_EVERY`): one capture per interval, numbered, so a
        // moving player can be compared frame by frame from a single run.
        if let Some(every) = self.debug_shot_every
            && !waiting
            && ctx.input(|i| i.time) >= 2.5
            && std::time::Instant::now() >= self.debug_shot_next
            && self.debug_shots_left > 0
        {
            self.debug_shots_left -= 1;
            self.debug_shot_next = std::time::Instant::now() + every;
            let take = self.debug_shots_left;
            let shot_path = if take + 1 == 1 {
                path.clone()
            } else {
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("shot");
                let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("png");
                path.with_file_name(format!("{stem}_{take:02}.{ext}"))
            };
            ctx.request_screenshot(move |img| {
                let [w, h] = img.size;
                let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
                    let _ = buf.save(&shot_path);
                }
            });
            // Keep the frame loop alive until the next capture is due: a screenshot request
            // only guarantees the one repaint it needs.
            ctx.request_repaint_after(every);
            if take > 0 {
                return;
            }
        }

        // The timed run quits once its last capture is queued, so a scripted run ends by itself.
        if self.debug_shot_every.is_some() && !waiting && self.debug_shots_left == 0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
            return;
        }

        // The single-shot path must stand aside in timed multi-shot mode, or it would take an
        // extra capture and close the window before the sequence finishes.
        if self.debug_shot_every.is_none()
            && !self.screenshot_requested
            && !waiting
            && ctx.input(|i| i.time) >= 2.5
        {
            self.screenshot_requested = true;
            let ctx2 = ctx.clone();
            ctx.request_screenshot(move |img| {
                let [w, h] = img.size;
                let bytes: Vec<u8> = img.pixels.iter().flat_map(|c| c.to_array()).collect();
                if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bytes)
                    && let Err(err) = buf.save(&path)
                {
                    eprintln!("couldn't save screenshot: {err}");
                }
                ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
                ctx2.request_repaint();
            });
        }
        ctx.request_repaint();
    }
}

impl eframe::App for App {
    /// Tray duty and the background tick, on every eframe tick (even hidden): the schedule
    /// refreshes, the clock keeps resolving and the daily notification fires while the window
    /// sits in the tray after a Windows login.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // eframe shows the window once, right after its first painted frame; a login launch
        // hides it again in that same frame, before Windows composites anything.
        if std::mem::take(&mut self.startup_hide_pending) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        }
        self.shutdown_poll(ctx);
        if self.shutdown.is_running() {
            self.tray_intercept_close(ctx);
            ctx.request_repaint_after(lifecycle::SHUTDOWN_REPAINT_INTERVAL);
            return;
        }
        if self.shutdown.is_done() {
            return;
        }
        self.startup_poll(ctx);
        if self.factory_reset.is_running() {
            self.factory_reset_poll(ctx);
            if self.factory_reset.is_running() {
                ctx.request_repaint_after(factory_reset::FACTORY_RESET_REPAINT_INTERVAL);
                return;
            }
        }
        self.activate_poll(ctx);
        self.tray_logic(ctx);
        if self.shutdown.is_running() || self.shutdown.is_done() {
            ctx.request_repaint_after(lifecycle::SHUTDOWN_REPAINT_INTERVAL);
            return;
        }
        if self.startup.is_loading() {
            ctx.request_repaint_after(lifecycle::STARTUP_REPAINT_INTERVAL);
            return;
        }
        self.live_poll(ctx);
        self.live_stale_poll(ctx);
        self.time_sync.poll(ctx);
        self.notifications_poll(ctx);
        // The UmaYuLive setup pipeline keeps running (and reporting) here, not in the Settings
        // window, so closing Settings or changing tabs never interrupts a download or a build.
        self.unity_setup_poll(ctx);
        if let Some((message, ok)) = self.umamoe.poll(ctx) {
            self.toast(
                message,
                if ok {
                    ui_util::ToastKind::Success
                } else {
                    ui_util::ToastKind::Warn
                },
            );
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.frame(ui);
    }

    /// Closing the window mid-answer stops OpenCode (and the tools server it started) and the
    /// Claude request, rather than leaving them running. When the graceful shutdown pipeline
    /// already ran, this is an instant no-op safety net.
    fn on_exit(&mut self) {
        if self.shutdown.is_done() {
            return;
        }
        self.flush_settings_paths();
        self.save_ask_history();
        self.music.detached_player = false;
        self.music.detached_viewport_open = false;
        {
            let mut shared = self
                .music
                .detached_shared
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            shared.snapshot = None;
            shared.pending.clear();
        }
        self.stop_ask_processes();
        // A setup download or Unity batch build still running here would outlive the window.
        self.setup.cancel();
        self.gamelive.unity.shutdown();
        self.race3d.shutdown();
        self.live_popup_plugin.reset();
        self.live_toolbar_plugin.reset();
        self.live_dock_plugin.reset();
        self.devtools_plugin.reset();
    }
}

impl App {
    /// Commit user-edited Settings path buffers before the window closes or hides.
    pub(crate) fn flush_settings_paths(&mut self) {
        self.commit_gameaudio_paths_if_changed();
    }

    /// Starts the non-blocking shutdown pipeline. Idempotent: repeated calls while a teardown
    /// is running (or after it finished) do nothing.
    pub(crate) fn begin_shutdown(&mut self, ctx: &egui::Context) {
        if self.shutdown.is_running() || self.shutdown.is_done() {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.close_prompt_open = false;
        self.tray_allow_close = false;
        self.flush_settings_paths();
        let privacy = self.privacy_options();
        self.ask.reconcile_status(&privacy);
        self.ask.sync_chat_log(&privacy);

        let pending_history = self.pending_history_thread();
        let ai_active = self.ask.ai_shutdown_active();
        let ai_shutdown = if ai_active {
            Some(self.ask.begin_ai_shutdown())
        } else {
            self.ask.wipe_secrets();
            None
        };
        let setup_active = self
            .setup
            .job
            .as_ref()
            .is_some_and(crate::gamelive::installer::SetupJob::is_running);
        let setup_job = if setup_active {
            self.setup.job.take()
        } else {
            None
        };
        let companions_active =
            self.gamelive.unity.shutdown_needed() || self.race3d.shutdown_needed();
        let mut companion_handles: Vec<crate::gamelive::unity_bridge::UnityChildShutdown> =
            Vec::new();
        if let Some(handle) = self.gamelive.unity.take_shutdown_handle() {
            companion_handles.push(handle);
        }
        if let Some(handle) = self.race3d.take_shutdown_handle() {
            companion_handles.push(handle);
        }
        let audio_engine = self.gameaudio.take_engine();
        let audio_active = audio_engine.is_some();

        // Floating Live/Race/Music viewports are UI state: reset them before the overlay takes over.
        self.music.detached_player = false;
        self.music.detached_viewport_open = false;
        {
            let mut shared = self
                .music
                .detached_shared
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            shared.snapshot = None;
            shared.pending.clear();
        }
        self.live_popup_plugin.reset();
        self.live_toolbar_plugin.reset();
        self.live_dock_plugin.reset();
        self.devtools_plugin.reset();

        let activity = lifecycle::ServiceActivity {
            ai: ai_active,
            setup: setup_active,
            companions: companions_active,
            audio: audio_active,
        };
        let services = activity.active_ids();
        let silent = self.tray_window_hidden && !activity.has_heavy_services();
        if !silent && self.tray_window_hidden {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.tray_window_hidden = false;
        }
        self.shutdown = lifecycle::ShutdownState::spawn_worker(
            services,
            silent,
            move |reporter| {
                let log_flush_budget = reporter
                    .remaining()
                    .min(crate::ask_log::FLUSH_TIMEOUT);
                reporter.step(lifecycle::ShutdownServiceId::FlushSettings, || {
                    crate::ask_log::flush_blocking(log_flush_budget);
                    if let Some(thread) = pending_history
                        && let Err(error) = crate::ask_history::save_thread(thread)
                    {
                        eprintln!("UmaYu shutdown: could not save chat history: {error}");
                    }
                });
                if let Some(ai) = ai_shutdown {
                    reporter.step(lifecycle::ShutdownServiceId::StopAi, || ai.finish());
                }
                if let Some(job) = setup_job {
                    reporter.step(lifecycle::ShutdownServiceId::StopSetup, || job.cancel());
                }
                if companions_active {
                    let budget = reporter.remaining();
                    reporter.step(lifecycle::ShutdownServiceId::Stop3dCompanions, || {
                        crate::gamelive::unity_bridge::UnityChildShutdown::finish_all(
                            companion_handles,
                            budget,
                        );
                    });
                }
                if let Some(engine) = audio_engine {
                    reporter.step(lifecycle::ShutdownServiceId::StopAudio, || {
                        engine.stop();
                        drop(engine);
                    });
                }
            },
        );
        ctx.request_repaint();
    }

    fn shutdown_poll(&mut self, ctx: &egui::Context) {
        match self.shutdown.poll() {
            lifecycle::ShutdownUpdate::Finished { forced } => {
                if forced {
                    eprintln!("UmaYu shutdown: worker timed out or stopped; closing anyway.");
                }
                self.complete_shutdown(ctx);
            }
            lifecycle::ShutdownUpdate::Idle | lifecycle::ShutdownUpdate::Running => {}
        }
    }

    /// Removes the tray icon cleanly, marks shutdown complete and lets the window close. The
    /// following `on_exit` call is an instant no-op.
    pub(crate) fn complete_shutdown(&mut self, ctx: &egui::Context) {
        if self.shutdown.is_done() && self.tray_allow_close {
            return;
        }
        if !self.shutdown.is_done() {
            self.shutdown.mark_done();
        }
        self.tray_allow_close = true;
        if let Some(tray) = self.tray.as_ref() {
            tray.set_visible(false);
        }
        self.tray = None;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        ctx.request_repaint();
    }

    /// Starts the background Full Factory Reset. All blocking service stops and disk deletion run
    /// on the worker thread; the modal shows progress until `factory_reset_poll` completes it.
    pub(crate) fn begin_factory_reset(&mut self, ctx: &egui::Context) {
        if self.factory_reset.is_running() {
            return;
        }
        self.close_prompt_open = false;
        self.close_prompt_remember = false;
        self.onboarding.confirm_start_over = false;
        self.settings.open = false;
        self.help_open = false;
        self.race_leave_prompt = false;
        self.show_high_volume_modal = false;
        self.pending_high_volume = None;

        let mut companion_handles = Vec::new();
        if let Some(handle) = self.gamelive.unity.take_shutdown_handle() {
            companion_handles.push(handle);
        }
        if let Some(handle) = self.race3d.take_shutdown_handle() {
            companion_handles.push(handle);
        }
        self.setup.cancel();
        let setup_job = self.setup.job.take();
        let ai_shutdown = self.ask.begin_ai_shutdown();
        self.ask = ask::AskState::placeholder();
        self.gameaudio.stop();
        let audio_engine = self.gameaudio.take_engine();
        self.music.detached_player = false;
        self.music.detached_viewport_open = false;
        {
            let mut shared = self
                .music
                .detached_shared
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            shared.snapshot = None;
            shared.pending.clear();
        }
        self.live_popup_plugin.reset();
        self.live_toolbar_plugin.reset();
        self.live_dock_plugin.reset();
        self.devtools_plugin.reset();
        self.race_dock_plugin.reset();

        let root = self.root.clone();
        let appdata_base = std::env::var_os("APPDATA").map(PathBuf::from);
        let job = factory_reset::FactoryResetJob::spawn(root, appdata_base, move || {
            crate::ask_log::flush_blocking(crate::ask_log::FLUSH_TIMEOUT);
            drop(setup_job);
            ai_shutdown.finish();
            if let Some(engine) = audio_engine {
                engine.stop();
                drop(engine);
            }
            if !companion_handles.is_empty() {
                crate::gamelive::unity_bridge::UnityChildShutdown::finish_all(
                    companion_handles,
                    factory_reset::CHILD_SHUTDOWN_GRACE,
                );
            }
        });
        self.factory_reset.job = Some(job);
        self.factory_reset.confirm_open = false;
        self.factory_reset.typed.clear();
        ctx.request_repaint();
    }

    fn factory_reset_poll(&mut self, ctx: &egui::Context) {
        match self.factory_reset.job.as_mut().map(factory_reset::FactoryResetJob::poll) {
            Some(factory_reset::FactoryResetPoll::Running) => {
                ctx.request_repaint_after(factory_reset::FACTORY_RESET_REPAINT_INTERVAL);
            }
            Some(factory_reset::FactoryResetPoll::Done(report)) => {
                self.factory_reset.job = None;
                eprintln!("UmaYu factory reset: {}", report.summary());
                for error in &report.errors {
                    eprintln!("UmaYu factory reset: {error}");
                }
                let errors = report.errors.len();
                let succeeded = report.succeeded();
                self.apply_factory_reset(ctx);
                if succeeded {
                    self.toast(
                        t!("Factory reset complete. UmaYu is back to its first-launch state."),
                        ui_util::ToastKind::Success,
                    );
                } else {
                    self.toast(
                        tf!(
                            "Factory reset finished with {} issue(s). Some files may not have been removed.",
                            errors
                        ),
                        ui_util::ToastKind::Warn,
                    );
                }
                ctx.request_repaint();
            }
            None => {}
        }
    }

    /// Resets every in-memory user preference and state back to first-launch defaults after the
    /// worker wiped disk state, then opens the first-launch Welcome setup.
    fn apply_factory_reset(&mut self, ctx: &egui::Context) {
        crate::settings::clear_cache();

        self.mode = theme::Mode::System;
        self.look = theme::Look::Sky;
        self.ui_scale = 1.0;
        self.compact = false;
        self.mascot = true;
        lang::set(lang::Lang::En);
        theme::use_look(self.look);
        theme::use_chibi(theme::Chibi::Home);
        theme::install(ctx, self.mode);
        theme::set_compact(ctx, false);
        ctx.set_zoom_factor(1.0);
        self.dark = theme::is_dark(ctx);

        self.tray_enabled = true;
        self.tray_close_to_tray = true;
        self.close_behavior = tray::CloseBehavior::Ask;
        self.autostart_background = false;
        self.close_prompt_open = false;
        self.close_prompt_remember = false;
        self.tray_allow_close = false;
        self.tray_window_hidden = false;
        self.hidden_tabs.clear();
        self.pinned_tab = None;
        self.open_pinned_tab_on_start = false;
        self.show_high_volume_modal = false;
        self.pending_high_volume = None;
        self.show_music_beta_modal = true;
        self.help_open = false;
        self.focus_search.set(false);
        self.available_skills.replace(None);
        self.pending_toasts.borrow_mut().clear();

        self.tab = Tab::Home;
        self.collection_tab = CollectionTab::Umas;
        self.career_tab = CareerTab::Plan;
        self.view = View::Grid;
        self.notes_back = Tab::Home;
        self.jump.set(None);
        self.race_was_on_page = false;
        self.race_leave_prompt = false;

        self.settings = Default::default();
        self.setup = Default::default();
        self.factory_reset.confirm_open = false;
        self.factory_reset.typed.clear();
        self.gate = plugin_gate::PluginGate::load();
        self.md_cache = Default::default();

        self.umas = Default::default();
        self.cards = Default::default();
        self.gallery = Default::default();
        self.skills = Default::default();
        self.results = Default::default();
        self.notes = Default::default();
        self.sim = Default::default();
        self.agent = Default::default();
        self.umamoe = umamoe::UmaMoeState::placeholder();
        self.home = Default::default();
        self.event_banners = Default::default();
        self.time_sync = Default::default();
        self.notifications = Default::default();
        self.gameaudio = gameaudio::GameAudioState::placeholder();
        self.music = Default::default();
        self.gamelive = gamelive::GameLiveState::default();
        self.race3d = race3d::Race3dSession::default();
        self.live_tab = Default::default();
        self.window_layout = window_layout::WindowLayoutManager::new();
        self.live_popup_plugin.reset();
        self.live_toolbar_plugin.reset();
        self.live_dock_plugin.reset();
        self.devtools_plugin.reset();
        self.race_dock_plugin.reset();

        let (roster, source) = Roster::load(self.root.as_deref());
        self.roster = roster;
        self.source = source;
        self.planner = tab_planner::PlannerState::new(self.root.as_deref());
        self.ask = ask::AskState::new(self.root.as_deref());
        self.live = live::LiveState::default();
        self.live_start(None);
        self.write_digest();

        self.onboarding = Default::default();
        self.open_setup(onboarding::Step::Welcome);
        if self.tray.is_none() && self.screenshot_to.is_none() {
            self.init_tray(ctx);
        }
        self.sync_race3d_ui();
    }


    /// The single-instance activate flag (`single_instance.rs`): a second copy asked this
    /// one to come back — show the window, focus it, clear the hidden-to-tray state, tell
    /// the user with a toast. The window may idle without ticks when nothing animates, so
    /// keep a slow repaint going while the flag channel exists.
    fn activate_poll(&mut self, ctx: &egui::Context) {
        let Some(flag) = self.single_instance_flag.as_ref() else {
            return;
        };
        if flag.swap(false, std::sync::atomic::Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.tray_window_hidden = false;
            self.toast(
                t!("UmaYu was already running — this window was brought back to the front."),
                ui_util::ToastKind::Info,
            );
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }

    /// One frame of the whole window; separate from eframe so tests can time it headless.
    fn frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        // The close button may mean "hide to the tray" (the tray itself also checks this in
        // `App::logic`, which covers the hidden window's close requests).
        self.tray_intercept_close(&ctx);
        if self.shutdown.is_running() {
            if !self.shutdown.is_silent() {
                let rect = ui.available_rect_before_wrap();
                self.paint_background(ui, rect);
                if lifecycle::draw_shutdown_overlay(ui, &self.shutdown) {
                    self.complete_shutdown(&ctx);
                }
            }
            ctx.request_repaint_after(lifecycle::SHUTDOWN_REPAINT_INTERVAL);
            return;
        }
        if self.shutdown.is_done() {
            let rect = ui.available_rect_before_wrap();
            self.paint_background(ui, rect);
            ctx.request_repaint_after(lifecycle::SHUTDOWN_REPAINT_INTERVAL);
            return;
        }
        if self.factory_reset.is_running() {
            let rect = ui.available_rect_before_wrap();
            self.paint_background(ui, rect);
            self.factory_reset_dialog(&ctx);
            ctx.request_repaint_after(factory_reset::FACTORY_RESET_REPAINT_INTERVAL);
            return;
        }
        // System mode follows Windows, so what "dark" means can change while the app runs.
        let dark_now = theme::is_dark(&ctx);
        if dark_now != self.dark {
            self.dark = dark_now;
            if !self.startup.is_loading() {
                self.sync_race3d_ui();
            }
        }
        if self.startup.is_loading() {
            if !self.tray_window_hidden && !self.startup_hide_pending {
                let rect = ui.available_rect_before_wrap();
                self.paint_background(ui, rect);
                lifecycle::draw_startup_screen(ui, &self.startup);
                if self.close_prompt_open {
                    self.close_prompt_modal(&ctx);
                }
            }
            ctx.request_repaint_after(lifecycle::STARTUP_REPAINT_INTERVAL);
            return;
        }
        ui_util::set_pose(self.pose());
        self.shortcuts(&ctx);
        self.event_banners.poll(&ctx);
        self.pump_uma_art(&ctx);
        if self.gameaudio.enabled {
            self.music.textures.poll(&ctx);
        }
        let p = theme::palette(self.dark);
        egui::Panel::top("top_bar")
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .inner_margin(Margin::symmetric(14, 9)),
            )
            .show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("status_bar")
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .inner_margin(Margin::symmetric(14, 5)),
            )
            .show(ui, |ui| self.status_bar(ui));
        // The pages' panels are see-through (theme.rs), so this shows behind all of them,
        // including the transparent corners of the floating global music player below.
        self.paint_background(ui, ui.available_rect_before_wrap());
        if self.global_music_bar_visible() {
            egui::Panel::bottom("global_music_player")
                .show_separator_line(false)
                .frame(egui::Frame::new().inner_margin(Margin {
                    left: 14,
                    right: 18,
                    top: 2,
                    bottom: 8,
                }))
                .show(ui, |ui| self.music_global_player(ui));
        }
        self.take_dropped_profile(&ctx);
        if !self.gameaudio.enabled && self.tab == Tab::Music {
            self.tab = Tab::Home;
        }
        if !self.gamelive.enabled && self.tab == Tab::Live {
            self.tab = Tab::Home;
        }
        // The Unity Live window belongs to the Live tab; leaving the tab closes it, unless
        // a control surface is actively keeping the concert alive (the floating pop-up in
        // pop-up mode, or the bottom dock — armed the whole session — in dock mode).
        let control_mode = gamelive::control_mode();
        if self.tab != Tab::Live
            && !self.live_popup_plugin.is_open
            && !(control_mode == gamelive::LiveControlMode::Dock && self.live_dock_plugin.is_open)
        {
            self.gamelive.unity.shutdown();
        }
        if self.onboarding.open {
            self.onboarding_page(ui);
        } else {
            match self.tab {
                Tab::Home => {
                    egui::CentralPanel::default()
                        .frame(page_frame())
                        .show(ui, |ui| self.overview(ui));
                }
                Tab::Collection => self.collection_tab(ui),
                Tab::CardGallery => self.card_gallery_tab(ui),
                Tab::Career => self.career_page(ui),
                Tab::Notes => self.notes_tab(ui),
                Tab::Ask => self.ask_tab(ui),
                Tab::Music => self.music_tab(ui),
                Tab::Live => self.live_tab(ui),
            }
        }
        if self.help_open {
            self.help_window(&ctx);
        }
        self.poll_folder_picker(&ctx);
        self.settings_window(&ctx);
        self.start_over_dialog(&ctx);
        self.factory_reset_dialog(&ctx);
        self.high_volume_warning_modal(&ctx);
        self.music_beta_notice_modal(&ctx);
        crate::ask_beta_ui::beta_notice_modal(self, &ctx);
        self.close_prompt_modal(&ctx);
        self.apply_jump();
        // Background simulations finish even while another tab is open.
        if (self.tab, self.career_tab) != (Tab::Career, CareerTab::Race) {
            self.sim_poll(&ctx);
        }
        self.planner_poll(&ctx);
        self.pick_poll(&ctx);
        self.suggest_poll(&ctx);
        self.ask_poll(&ctx);
        self.gameaudio.poll();
        self.poll_live_preview();
        if let Some(msg) = self.music.check_jukebox_advance(&mut self.gameaudio) {
            self.toast(msg, ui_util::ToastKind::Info);
        }
        self.sync_detached_music_player(&ctx);
        if self.gameaudio.playback_state() == crate::gameaudio::PlaybackState::Playing
            && !self.tray_window_hidden
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        if self.gamelive.poll() {
            let cat = self.gameaudio.active_catalog().clone();
            self.live_tab.lineup.refresh_voice_readiness(&cat);
        }
        self.race3d.poll();
        if let Some(msg) = self.gamelive.toast_msg.take() {
            self.toast(msg, ui_util::ToastKind::Info);
        }
        if let Some(notice) = self.gamelive.unity.take_notice() {
            let (msg, kind) = notice.toast();
            self.toast(msg, kind);
        }
        // Live 3D control surfaces follow the `gamelive_control_mode` setting: in dock mode
        // only the bottom-edge dock runs; in pop-up mode the legacy pop-up + toolbar do.
        // Stopping the other mode's update closes its viewport (egui drops viewports that
        // aren't rendered in a pass), and its reset keeps state fresh for switching back.
        if control_mode != self.last_control_mode {
            self.last_control_mode = control_mode;
            if control_mode == gamelive::LiveControlMode::Dock {
                self.live_popup_plugin.reset();
                self.live_toolbar_plugin.reset();
            } else {
                self.live_dock_plugin.reset();
            }
        }
        // Adaptive window layout: re-solve only on a lifecycle trigger (a stage appearing or
        // leaving, a control-mode or resolution switch, DevTools, a display change, a settings
        // change), then hand every window its planned rect. Between triggers nothing is sent to
        // the OS, so a manual drag or resize is never snapped back.
        let scene = window_layout::SceneState {
            live: self.gamelive.unity.is_active().then(|| {
                window_layout::StageWindowSpec::from_preset(
                    self.gamelive.unity.window_mode(),
                    self.gamelive.unity.resolution(),
                )
            }),
            live_pid: self.gamelive.unity.child_pid(),
            race: self.race3d.is_active().then(|| {
                window_layout::StageWindowSpec::from_preset(
                    self.race3d.bridge.window_mode(),
                    self.race3d.bridge.resolution(),
                )
            }),
            race_pid: self.race3d.bridge.child_pid(),
            control_mode,
            devtools_open: self.devtools_plugin.is_open,
        };
        self.window_layout.sync(scene);
        let live_popup_rect = self
            .window_layout
            .placement(window_layout::WindowRole::LivePopup);
        let live_toolbar_rect = self
            .window_layout
            .placement(window_layout::WindowRole::LiveToolbar);
        let live_devtools_rect = self
            .window_layout
            .placement(window_layout::WindowRole::LiveDevTools);
        let race_popup_rect = self
            .window_layout
            .placement(window_layout::WindowRole::RacePopup);
        // Custom subtitles: discover the loaded song's files once, then push the source and the
        // style the moment they change. Keeping this here (not inside a surface) means the Dock,
        // the Pop-up and the Toolbar can never disagree about what Unity should draw.
        self.live_tab.subtitles.poll(&mut self.gamelive.unity);
        if let Some((msg, kind)) = self.live_tab.subtitles.take_toast() {
            self.toast(msg, kind);
        }
        // 🛠 requests are drained every frame whatever the gate says, so a stale click can
        // never open the DevTools window later; only an enabled plug-in acts on them.
        let devtools_enabled = gamelive::devtools_enabled();
        if control_mode == gamelive::LiveControlMode::Dock {
            self.live_dock_plugin.update(
                &ctx,
                &mut self.live_tab,
                &mut self.gamelive.unity,
                &self.gamelive.catalog,
                &self.gameaudio,
            );
            if self.live_dock_plugin.take_devtools_open_request() && devtools_enabled {
                self.devtools_plugin.open();
            }
            self.devtools_plugin.update(
                &ctx,
                &mut self.gamelive.unity,
                &self.gamelive.catalog,
                live_devtools_rect.clone(),
            );
        } else {
            self.live_popup_plugin.update(
                &ctx,
                &mut self.live_tab,
                &mut self.gamelive.unity,
                &self.gamelive.catalog,
                &self.gameaudio,
                live_popup_rect.clone(),
            );
            if self.live_popup_plugin.take_devtools_open_request() && devtools_enabled {
                self.devtools_plugin.open();
            }
            self.devtools_plugin.update(
                &ctx,
                &mut self.gamelive.unity,
                &self.gamelive.catalog,
                live_devtools_rect.clone(),
            );
            self.live_toolbar_plugin.update(
                &ctx,
                &mut self.live_tab,
                &mut self.gamelive.unity,
                &self.gamelive.catalog,
                &mut self.live_popup_plugin,
                &mut self.devtools_plugin,
                live_toolbar_rect.clone(),
            );
        }
        // F9 pressed inside the Unity window arrives as an `evt:shortcut`; the app owns the
        // parameters and the FFmpeg probe, so it is the one that starts or stops the capture.
        if self.gamelive.unity.take_record_toggle_request() {
            let music_id = self.gamelive.unity.last_loaded.map_or(0, |l| l.music_id);
            crate::gamelive::recording_ui::toggle_recording(
                &mut self.gamelive.unity,
                &mut self.live_tab.recording,
                music_id,
            );
        }
        if let Some(msg) = self.live_tab.recording.take_toast() {
            self.toast(msg, ui_util::ToastKind::Warn);
        }
        // Race 3D control strip: it follows the same `gamelive_control_mode` setting as the
        // Live surfaces, but drives the race session's own window.
        let on_race_page = self.tab == Tab::Career && self.career_tab == CareerTab::Race;
        if self.race_was_on_page && !on_race_page && self.race3d.is_racing() {
            self.race_leave_prompt = true;
        }
        self.race_was_on_page = on_race_page;
        self.race_dock_plugin
            .update(&ctx, &mut self.race3d, race_popup_rect.clone());
        self.race_leave_modal(&ctx);
        // Foreground reveal: hand the keyboard to a Unity stage window the moment it is genuinely
        // on screen. Unity reveals from its background preload process, which Windows' foreground
        // lock refuses to activate, so without this the window stays buried behind UmaYu or the
        // app the user switched to while waiting. `UMALORD_SCREENSHOT` runs never move Z-order.
        let now = std::time::Instant::now();
        if self.screenshot_to.is_some() {
            self.live_stage_raise.cancel();
            self.race_stage_raise.cancel();
        } else {
            step_stage_raise(
                &mut self.live_stage_raise,
                self.gamelive.unity.child_pid(),
                now,
            );
            step_stage_raise(
                &mut self.race_stage_raise,
                self.race3d.bridge.child_pid(),
                now,
            );
        }
        if self.gamelive.unity.is_active()
            || self.live_popup_plugin.is_open
            || self.live_toolbar_plugin.is_open
            || self.live_dock_plugin.is_open
            || self.devtools_plugin.is_open
            || self.race3d.is_active()
            || self.race_dock_plugin.is_open
            || self.sim.field_job.is_some()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.show_toasts(&ctx);
        self.debug_screenshot(&ctx);
    }

    /// Asks once whether to stop the race after leaving Career → Race sim. The 3D race runs in
    /// its own window, so it is not stopped behind the user's back.
    pub(crate) fn race_leave_modal(&mut self, ctx: &egui::Context) {
        if !self.race_leave_prompt || !self.race3d.is_racing() {
            self.race_leave_prompt = false;
            return;
        }
        let mut keep = false;
        let mut stop = false;
        let modal = egui::Modal::new(egui::Id::unique("race_leave_modal")).show(ctx, |ui| {
            let p = theme::pal(ui);
            ui.set_width(420.0);
            ui.label(semibold(t!("The 3D race is still running"), theme::size::MD));
            ui.add_space(theme::space(theme::gap::XS));
            ui.label(
                RichText::new(t!("It plays on in its own UmaYuLive window and you can steer it from the Race 3D controls. Stop it now?"))
                    .size(theme::size::SM)
                    .color(p.weak),
            );
            ui.add_space(theme::space(theme::gap::MD));
            ui.horizontal(|ui| {
                if ui
                    .add(egui::Button::new(RichText::new(t!("Keep racing")).color(p.on_accent)).fill(p.accent))
                    .clicked()
                {
                    keep = true;
                }
                if ui
                    .add(egui::Button::new(RichText::new(t!("Stop the race")).color(Color32::WHITE)).fill(p.warn))
                    .clicked()
                {
                    stop = true;
                }
            });
        });
        if stop {
            self.race3d.shutdown();
            self.race_dock_plugin.reset();
            self.race_leave_prompt = false;
        } else if keep || modal.should_close() {
            self.race_leave_prompt = false;
        }
    }

    /// Requests setting game audio volume. If volume exceeds 200% (2.0) and the user has not yet
    /// acknowledged the warning, volume is clamped to 200% and a confirmation modal is shown.
    pub(crate) fn request_set_volume(&mut self, target: f32) {
        let clamped = target.clamp(0.0, 3.0);
        if clamped > 2.0 && !self.gameaudio.high_volume_warning_acknowledged {
            self.gameaudio.set_volume(2.0);
            self.pending_high_volume = Some(clamped);
            self.show_high_volume_modal = true;
        } else {
            self.gameaudio.set_volume(clamped);
        }
    }

    /// Renders confirmation modal for volumes exceeding 200%.
    pub(crate) fn high_volume_warning_modal(&mut self, ctx: &egui::Context) {
        if !self.show_high_volume_modal {
            return;
        }
        let mut confirmed = false;
        let mut cancelled = false;
        let modal = egui::Modal::new(egui::Id::unique("high_volume_warning_modal")).show(ctx, |ui| {
            ui.set_width(420.0);
            let p = theme::pal(ui);
            ui.label(semibold(t!("High volume warning"), theme::size::MD));
            ui.add_space(theme::space(theme::gap::XS));
            ui.label(t!("Setting volume above 200% may cause excessive loudness, audio clipping, and risk hearing damage. Do you want to continue?"));
            ui.add_space(theme::space(theme::gap::MD));
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(RichText::new(t!("Continue")).color(Color32::WHITE)).fill(p.warn)).clicked() {
                    confirmed = true;
                }
                if ui.button(t!("Cancel")).clicked() {
                    cancelled = true;
                }
            });
        });

        if confirmed {
            self.gameaudio.acknowledge_high_volume_warning();
            if let Some(target) = self.pending_high_volume.take() {
                self.gameaudio.set_volume(target);
            }
            self.show_high_volume_modal = false;
        } else if cancelled || modal.should_close() {
            self.pending_high_volume = None;
            self.show_high_volume_modal = false;
        }
    }

    /// Renders the one-time advisory modal introducing the Music (Beta) feature.
    pub(crate) fn music_beta_notice_modal(&mut self, ctx: &egui::Context) {
        if !self.show_music_beta_modal
            || self.onboarding.open
            || self.settings.open
            || self.show_high_volume_modal
            || self.close_prompt_open
        {
            return;
        }
        let mut confirmed = false;
        let modal = egui::Modal::new(egui::Id::unique("music_beta_notice_modal")).show(ctx, |ui| {
            ui.set_width(460.0);
            let p = theme::pal(ui);
            ui.horizontal(|ui| {
                ui.label(semibold(t!("🎵 Music Feature (Beta)"), theme::size::MD));
                ui.add_space(4.0);
                crate::ui_util::badge(ui, t!("Beta"), p.accent);
            });
            ui.add_space(theme::space(theme::gap::XS));
            ui.label(t!("The Music and Game audio player is currently in Beta. It reads local game files offline to provide audio preview, Jukebox songs, and multi-track Live performances."));
            ui.add_space(theme::space(theme::gap::XS));
            ui.label(
                RichText::new(t!("Compatibility and available tracks depend on your locally downloaded game assets. You can always review this information in Settings → Game audio."))
                    .size(theme::size::SM)
                    .color(p.weak),
            );
            ui.add_space(theme::space(theme::gap::MD));
            ui.horizontal(|ui| {
                if ui
                    .add(egui::Button::new(RichText::new(t!("Got it")).color(Color32::WHITE)).fill(p.accent))
                    .clicked()
                {
                    confirmed = true;
                }
            });
        });

        if confirmed || modal.should_close() {
            self.show_music_beta_modal = false;
            settings::set("music_beta_notice_seen", serde_json::json!(true));
        }
    }
}
