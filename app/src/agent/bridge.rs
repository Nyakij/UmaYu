//! Files the MCP server (`umayu.exe --mcp`, started by OpenCode) and the UmaYu window share,
//! in one folder (`%APPDATA%\UmaYu\agent`, passed to the server as `UMALORD_AGENT_DIR`):
//!
//! - `approval-<n>.json`: a Write tool's question. The window shows it in the chat and writes
//!   `approval-<n>.answer` ("yes" or "no"); the server waits for that file (up to 50 s, under
//!   OpenCode's MCP request timeout).
//! - `ui-<n>.json`: a page `open_page` or `select` asked for; the window opens it when the answer
//!   finishes.
//! - `draft.json`: the server's working plan and Race sim setup after every change, so the window
//!   can open the assistant's draft in the Planner or rerun its Compare (same seed, same result),
//!   and so the next question's server (one per `opencode run`) carries on from it.
//!
//! Every value read back is checked: a plan must parse as a `Plan`, builds must have five stats.
//!
//! **Authentication.** When UmaYu starts the server it hands it this session's 256-bit token
//! (`UMAYU_BRIDGE_TOKEN`, in the MCP `environment` map, never on the command line), and every file
//! written in either direction is a v2 envelope — version, nonce, HMAC-SHA256 over
//! `v2|filename|nonce|payload`, payload — so a file dropped into the folder by something else is
//! ignored rather than acted on. A standalone `umayu --mcp` server that no window started has no
//! token and keeps the plain files an external client (Claude Code, Claude Desktop) expects.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{OpenAt, SimSetup};
use crate::App;
use crate::sim::run::{SimOptions, UmaBuild};

pub(crate) const ENV: &str = "UMALORD_AGENT_DIR";
const ANSWER_WAIT: Duration = Duration::from_secs(50);
/// The envelope version written and read when a session token is active.
const ENVELOPE_VERSION: u64 = 2;
/// The MAC's leading field: the envelope version, so an old MAC can never verify a new envelope.
const MAC_PREFIX: &str = "v2";
/// A 256-bit token written as hex.
const TOKEN_HEX_LEN: usize = 64;

/// This process is a standalone MCP server (no window, so no session token): set once, before
/// anything touches the folder.
static STANDALONE: AtomicBool = AtomicBool::new(false);

/// Records that this process serves an external MCP client rather than UmaYu's window, so the
/// bridge keeps its legacy plain files instead of demanding signatures.
pub(crate) fn init_session() {
    if std::env::var_os(crate::ai_security::BRIDGE_TOKEN_ENV).is_none() {
        STANDALONE.store(true, Ordering::Relaxed);
    }
}

/// The bridge's HMAC key for this process: the window's own session token, or the one it passed in
/// the environment when it started this server. None in a standalone server or a test.
fn token() -> Option<&'static str> {
    static TOKEN: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    TOKEN
        .get_or_init(|| {
            if let Ok(t) = std::env::var(crate::ai_security::BRIDGE_TOKEN_ENV)
                && t.len() == TOKEN_HEX_LEN
                && t.chars().all(|c| c.is_ascii_hexdigit())
            {
                return Some(t);
            }
            if STANDALONE.load(Ordering::Relaxed) || cfg!(test) {
                return None;
            }
            Some(crate::ai_security::session_token().to_string())
        })
        .as_deref()
}

/// `v2|filename|nonce|payload` under the session key.
fn mac_for(token: &str, name: &str, nonce: &str, payload: &str) -> String {
    let message = format!("{MAC_PREFIX}|{name}|{nonce}|{payload}");
    crate::ai_security::hmac_sha256_hex(&crate::ai_security::token_key(token), message.as_bytes())
}

/// `payload` as the text of `name`: a signed envelope when a token is active, the bare JSON the
/// bridge has always written otherwise.
fn seal_with(token: Option<&str>, name: &str, payload: &Value) -> String {
    let Some(token) = token else {
        return payload.to_string();
    };
    let nonce = crate::ai_security::random_hex(16);
    let body = payload.to_string();
    let mac = mac_for(token, name, &nonce, &body);
    json!({"v": ENVELOPE_VERSION, "nonce": nonce, "mac": mac, "payload": payload}).to_string()
}

/// The payload `name`'s text carries, or None when this session requires a signature and the file
/// has none, carries another key's MAC, or was edited after signing.
fn open_with(token: Option<&str>, name: &str, text: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(text).ok()?;
    let Some(token) = token else {
        return Some(value);
    };
    if value["v"].as_u64() != Some(ENVELOPE_VERSION) {
        return None;
    }
    let nonce = value["nonce"].as_str()?;
    let mac = value["mac"].as_str()?;
    let payload = value.get("payload")?.clone();
    let want = mac_for(token, name, nonce, &payload.to_string());
    crate::ai_security::ct_eq(want.as_bytes(), mac.as_bytes()).then_some(payload)
}

/// Reads one bridge file, refusing a reparse point (a junction would lead somewhere else) and a
/// file that fails this session's signature check.
fn read_signed(dir: &Path, name: &str) -> Option<Value> {
    let path = dir.join(name);
    if crate::win32::is_reparse_point(&path) {
        return None;
    }
    open_with(token(), name, &std::fs::read_to_string(path).ok()?)
}

/// Writes one bridge file, never through a reparse point.
fn write_signed(dir: &Path, name: &str, payload: &Value) -> bool {
    let path = dir.join(name);
    if crate::win32::is_reparse_point(&path) {
        return false;
    }
    std::fs::write(path, seal_with(token(), name, payload)).is_ok()
}

/// The window's folder for the bridge. A junction or symlink where the folder should be is refused
/// outright: the whole point of the folder is that only this app and its server write to it.
pub(crate) fn dir() -> Option<PathBuf> {
    crate::settings::migrate_appdata();
    let dir = std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("UmaYu").join("agent"))?;
    if crate::win32::is_reparse_point(&dir) {
        return None;
    }
    restrict_once(&dir);
    Some(dir)
}

/// Applies the owner-only ACL to a bridge folder, once per process.
fn restrict_once(dir: &Path) {
    use std::sync::{Mutex, OnceLock};
    static DONE: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    let done = DONE.get_or_init(|| Mutex::new(Vec::new()));
    let mut seen = done.lock().unwrap_or_else(|p| p.into_inner());
    if seen.iter().any(|p| p == dir) {
        return;
    }
    if crate::win32::restrict_dir_to_current_user(dir).is_ok() {
        seen.push(dir.to_path_buf());
    }
}

/// An id that cannot be guessed: the second it was made in (so the folder still sorts by age) and
/// 32 random bits from the OS CSPRNG.
fn unique_id() -> u64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut bytes = [0u8; 4];
    let low = match crate::win32::random_bytes(&mut bytes) {
        Ok(()) => u32::from_le_bytes(bytes),
        Err(_) => secs as u32,
    };
    ((secs & 0xFFFF_FFFF) << 32) | u64::from(low)
}

fn build_json(u: &UmaBuild) -> Value {
    let d = &u.desc;
    json!({
        "outfit": u.outfit, "stars": u.stars, "unique_level": u.unique_level,
        "stats": [d.speed, d.stamina, d.power, d.guts, d.wisdom],
        "strategy": d.strategy, "apt": [d.distance_apt, d.surface_apt, d.strategy_apt], "mood": d.mood,
        "skills": u.skills,
    })
}

fn build_from(v: &Value) -> Option<UmaBuild> {
    let mut b = crate::tab_sim::default_uma();
    b.outfit = v["outfit"].as_u64().map(|o| o as u32);
    b.stars = v["stars"].as_u64()?.clamp(1, 5) as u8;
    b.unique_level = v["unique_level"].as_u64().unwrap_or(1) as u32;
    let s: Vec<f64> = v["stats"]
        .as_array()?
        .iter()
        .filter_map(Value::as_f64)
        .collect();
    if s.len() != 5 {
        return None;
    }
    let d = &mut b.desc;
    (d.speed, d.stamina, d.power, d.guts, d.wisdom) = (s[0], s[1], s[2], s[3], s[4]);
    d.strategy = v["strategy"].as_i64()? as i32;
    let apt: Vec<usize> = v["apt"]
        .as_array()?
        .iter()
        .filter_map(|x| x.as_u64().map(|a| (a as usize).min(7)))
        .collect();
    if apt.len() != 3 {
        return None;
    }
    (d.distance_apt, d.surface_apt, d.strategy_apt) = (apt[0], apt[1], apt[2]);
    d.mood = v["mood"].as_i64().unwrap_or(0).clamp(-2, 2) as i32;
    b.skills = v["skills"]
        .as_array()?
        .iter()
        .filter_map(|x| x.as_u64().map(|s| s as u32))
        .collect();
    Some(b)
}

fn setup_json(s: &SimSetup) -> Value {
    json!({
        "course": s.course, "ground": s.ground, "weather": s.weather, "season": s.season, "time": s.time,
        "umas": [build_json(&s.umas[0]), build_json(&s.umas[1])],
        "samples": s.opts.samples, "seed": s.opts.seed, "from_plan": s.from_plan,
    })
}

fn setup_from(v: &Value) -> Option<SimSetup> {
    let umas = v["umas"].as_array()?;
    let code = |k: &str| v[k].as_i64().map(|c| c.clamp(1, 4) as i32);
    Some(SimSetup {
        course: v["course"].as_u64()? as u32,
        ground: code("ground")?,
        weather: code("weather")?,
        season: code("season")?,
        time: v["time"].as_i64().map_or(2, |t| t.clamp(2, 4) as i32),
        umas: [build_from(umas.first()?)?, build_from(umas.get(1)?)?],
        opts: SimOptions {
            samples: v["samples"].as_u64().unwrap_or(1000).clamp(10, 5000) as usize,
            seed: v["seed"].as_f64().unwrap_or(12345.0),
            ..Default::default()
        },
        from_plan: v["from_plan"].as_bool().unwrap_or(false),
    })
}

/// The assistant's draft as the window reads it.
pub(crate) struct Draft {
    pub plan: crate::tab_planner::Plan,
    pub open_file: Option<PathBuf>,
    pub sim: Option<SimSetup>,
    /// A Compare ran on this setup (so "Open in Race sim" reruns it).
    pub compared: bool,
}

pub(crate) fn read_draft(dir: &Path) -> Option<Draft> {
    let v: Value = read_signed(dir, "draft.json")?;
    let plan = serde_json::from_value(v["plan"].clone()).ok()?;
    // Only a plan file inside plans/ counts.
    let open_file = v["open_file"].as_str().map(PathBuf::from).filter(|p| {
        p.parent()
            .and_then(|d| d.file_name())
            .is_some_and(|d| d == "plans")
    });
    Some(Draft {
        plan,
        open_file,
        sim: setup_from(&v["sim"]),
        compared: v["compared"].as_bool().unwrap_or(false),
    })
}

/// When the draft last changed.
pub(crate) fn draft_time(dir: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(dir.join("draft.json"))
        .and_then(|m| m.modified())
        .ok()
}

/// Forget the last conversation's draft and anything left unanswered.
pub(crate) fn clear(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name == "draft.json" || name.starts_with("approval-") || name.starts_with("ui-") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// A question waiting in the folder for the window.
#[derive(Clone, Debug)]
pub(crate) struct Pending {
    pub id: u64,
    pub tool: String,
    pub question: String,
}

/// Questions the server asked that have no answer yet, oldest first.
pub(crate) fn pending_approvals(dir: &Path) -> Vec<Pending> {
    let mut out: Vec<Pending> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let id: u64 = name
                .strip_prefix("approval-")?
                .strip_suffix(".json")?
                .parse()
                .ok()?;
            if read_answer(dir, id).is_some() {
                return None;
            }
            let v = read_signed(dir, &name)?;
            Some(Pending {
                id,
                tool: v["tool"].as_str()?.to_string(),
                question: v["question"].as_str()?.to_string(),
            })
        })
        .collect();
    out.sort_by_key(|p| p.id);
    out
}

/// Writes the window's answer to `approval-<id>.answer`.
pub(crate) fn answer(dir: &Path, id: u64, yes: bool) {
    let name = format!("approval-{id}.answer");
    write_signed(dir, &name, &json!(if yes { "yes" } else { "no" }));
}

/// The window's answer, when one is there and this session accepts it.
fn read_answer(dir: &Path, id: u64) -> Option<bool> {
    let name = format!("approval-{id}.answer");
    read_signed(dir, &name).map(|v| v.as_str() == Some("yes"))
}

/// Server side: ask the window and wait for the answer. Err when nobody answered in time.
pub(crate) fn ask_window(dir: &Path, tool: &str, question: &str) -> Result<bool, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let id = unique_id();
    let req = format!("approval-{id}.json");
    if !write_signed(dir, &req, &json!({"tool": tool, "question": question})) {
        return Err("The bridge folder refused the approval card.".to_string());
    }
    let start = Instant::now();
    let result = loop {
        if let Some(yes) = read_answer(dir, id) {
            break Ok(yes);
        }
        if start.elapsed() > ANSWER_WAIT {
            break Err("The user didn't answer the approval card in time. Ask them in chat whether to go ahead, then call the tool again.".to_string());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let _ = std::fs::remove_file(dir.join(&req));
    let _ = std::fs::remove_file(dir.join(format!("approval-{id}.answer")));
    result
}

fn open_key(at: &OpenAt) -> Value {
    match at {
        OpenAt::Home => json!({"page": "home"}),
        OpenAt::Plan | OpenAt::DraftPlan => json!({"page": "plan"}),
        OpenAt::Race | OpenAt::DraftRace => json!({"page": "race"}),
        OpenAt::Results(i) => json!({"page": "results", "log": i}),
        OpenAt::Umas => json!({"page": "umas"}),
        OpenAt::Cards => json!({"page": "cards"}),
        OpenAt::Skills => json!({"page": "skills"}),
        OpenAt::CardGallery => json!({"page": "card_gallery"}),
        OpenAt::Uma(id) => json!({"page": "umas", "id": id}),
        OpenAt::Card(id) => json!({"page": "cards", "id": id}),
        OpenAt::Skill(id) => json!({"page": "skills", "id": id}),
    }
}

fn open_from(v: &Value) -> Option<OpenAt> {
    let id = v["id"].as_u64().map(|i| i as u32);
    Some(match (v["page"].as_str()?, id) {
        ("home", _) => OpenAt::Home,
        // The server's plan is its own: the window opens the draft.
        ("plan", _) => OpenAt::DraftPlan,
        ("race", _) => OpenAt::DraftRace,
        ("results", _) => OpenAt::Results(v["log"].as_u64().unwrap_or(0).min(4) as usize),
        ("umas", Some(i)) => OpenAt::Uma(i),
        ("cards", Some(i)) => OpenAt::Card(i),
        ("skills", Some(i)) => OpenAt::Skill(i),
        ("card_gallery", _) => OpenAt::CardGallery,
        ("umas", None) => OpenAt::Umas,
        ("cards", None) => OpenAt::Cards,
        ("skills", None) => OpenAt::Skills,
        _ => return None,
    })
}

/// Window side: take the pages the server asked for.
pub(crate) fn take_ui_requests(dir: &Path) -> Vec<OpenAt> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().is_some_and(|n| {
                let name = n.to_string_lossy();
                name.starts_with("ui-") && name.ends_with(".json")
            })
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|p| {
            let name = p.file_name()?.to_string_lossy().to_string();
            let at = read_signed(dir, &name).and_then(|v| open_from(&v));
            let _ = std::fs::remove_file(&p);
            at
        })
        .collect()
}

impl App {
    /// Server side: write the working plan and the sim setup for the window.
    pub(crate) fn write_bridge_draft(&self) {
        let Some(dir) = &self.agent.bridge else {
            return;
        };
        let s = &self.sim;
        let setup = SimSetup {
            course: s.course,
            ground: s.ground,
            weather: s.weather,
            season: s.season,
            time: s.time,
            umas: s.umas.clone(),
            opts: s.opts.clone(),
            from_plan: s.from_plan,
        };
        let v = json!({
            "plan": self.planner.plan,
            "open_file": self.planner.open_file,
            "sim": setup_json(&setup),
            "compared": self.sim.compare.is_some(),
        });
        let _ = std::fs::create_dir_all(dir);
        write_signed(dir, "draft.json", &v);
    }

    /// Server side: carry on from the last question's draft.
    pub(crate) fn load_bridge_draft(&mut self) {
        let Some(d) = self.agent.bridge.as_deref().and_then(read_draft) else {
            return;
        };
        self.planner.plan = d.plan;
        self.planner.open_file = d.open_file;
        if let Some(s) = d.sim {
            self.restore_sim(s);
        }
    }

    /// Server side: ask the window to open a page.
    pub(crate) fn bridge_ui_request(&self, at: &OpenAt) {
        let Some(dir) = &self.agent.bridge else {
            return;
        };
        let _ = std::fs::create_dir_all(dir);
        write_signed(dir, &format!("ui-{}.json", unique_id()), &open_key(at));
    }

    /// Window side: open the assistant's draft plan in the Planner (undoable from the chat).
    pub(crate) fn open_bridge_draft(
        &mut self,
        ctx: &eframe::egui::Context,
        race: bool,
    ) -> Result<String, String> {
        let dir = dir().ok_or("No settings folder.")?;
        let d = read_draft(&dir).ok_or("The assistant hasn't drafted anything yet.")?;
        self.agent_snapshot("opened the assistant's draft");
        self.planner.plan = d.plan;
        self.planner.open_file = d.open_file;
        self.planner.skill_status = None;
        if !race {
            self.go_career(crate::CareerTab::Plan);
            return Ok("Opened the assistant's plan in the Planner.".into());
        }
        let s = d.sim.ok_or("The draft has no Race sim setup.")?;
        self.restore_sim(s);
        self.sim.mode = crate::tab_sim::Mode::Compare;
        self.sim.auto_seed = false;
        self.go_career(crate::CareerTab::Race);
        if d.compared {
            self.sim_start(ctx);
            return Ok(
                "Opened the assistant's Race sim setup and raced it again with the same seed."
                    .into(),
            );
        }
        Ok("Opened the assistant's Race sim setup.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_and_setups_round_trip() {
        let mut u = crate::tab_sim::default_uma();
        u.outfit = Some(100601);
        u.skills = vec![100611, 200012];
        let s = SimSetup {
            course: 10506,
            ground: 2,
            weather: 3,
            season: 4,
            time: 3,
            umas: [u.clone(), crate::tab_sim::default_uma()],
            opts: SimOptions {
                samples: 700,
                seed: 99.0,
                ..Default::default()
            },
            from_plan: true,
        };
        let back = setup_from(&setup_json(&s)).expect("parses");
        assert_eq!(back.umas[0], u);
        assert_eq!(
            (
                back.course,
                back.ground,
                back.weather,
                back.season,
                back.time,
                back.opts.samples,
                back.opts.seed,
                back.from_plan
            ),
            (10506, 2, 3, 4, 3, 700, 99.0, true)
        );
        assert!(setup_from(&json!({"course": 1})).is_none());
    }

    #[test]
    fn approvals_and_page_requests_go_through_the_folder() {
        let dir = std::env::temp_dir().join(format!("umalord-bridge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let d2 = dir.clone();
        // The "window" answers yes as soon as the question shows up.
        let window = std::thread::spawn(move || {
            for _ in 0..200 {
                if let Some(p) = pending_approvals(&d2).first() {
                    assert_eq!(p.tool, "save_plan");
                    answer(&d2, p.id, true);
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("no question appeared");
        });
        assert_eq!(ask_window(&dir, "save_plan", "Save plan 'X'?"), Ok(true));
        window.join().unwrap();
        assert!(
            pending_approvals(&dir).is_empty(),
            "answered questions are cleaned up"
        );
        std::fs::write(
            dir.join("ui-1.json"),
            open_key(&OpenAt::Card(30052)).to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("ui-2.json"), open_key(&OpenAt::Plan).to_string()).unwrap();
        assert_eq!(
            take_ui_requests(&dir),
            vec![OpenAt::Card(30052), OpenAt::DraftPlan]
        );
        assert!(take_ui_requests(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A signed envelope verifies only for its own file name, its own payload and this session's
    /// key; without a token the bridge writes the bare JSON it always has.
    #[test]
    fn envelopes_are_signed_and_bound_to_their_file() {
        let key = "a".repeat(TOKEN_HEX_LEN);
        let token = Some(key.as_str());
        let payload = json!({"tool": "save_plan", "question": "Save plan 'X'?"});
        let text = seal_with(token, "approval-1.json", &payload);
        assert_ne!(text, payload.to_string(), "the payload is wrapped");
        assert_eq!(
            open_with(token, "approval-1.json", &text),
            Some(payload.clone())
        );
        assert_eq!(
            open_with(token, "approval-2.json", &text),
            None,
            "the file name is part of the MAC"
        );
        let other = "b".repeat(TOKEN_HEX_LEN);
        assert_eq!(
            open_with(Some(other.as_str()), "approval-1.json", &text),
            None,
            "another session's key must not verify"
        );
        let tampered = text.replace("save_plan", "update_owned");
        assert_eq!(
            open_with(token, "approval-1.json", &tampered),
            None,
            "an edited payload must not verify"
        );
        assert_eq!(
            open_with(token, "approval-1.json", &payload.to_string()),
            None,
            "an unsigned file is refused while a token is active"
        );
        assert_eq!(
            seal_with(None, "draft.json", &payload),
            payload.to_string(),
            "a standalone server keeps the legacy format"
        );
        assert_eq!(
            open_with(None, "draft.json", &payload.to_string()),
            Some(payload)
        );
    }
}
