//! The Ask tab's free backend: OpenCode (opencode.ai) run in the UmaYu folder, read-only.
//!
//! Each question runs `opencode run --format json`, which prints one JSON event per line:
//! `tool_use` (a file read or search, or one of UmaYu's tools), `text` (part of the answer),
//! `step_finish` (token counts) and `error`. Follow-up questions pass `--session <id>` so OpenCode
//! keeps the conversation. OpenCode reads knowledge/digest/owned.md for the roster,
//! and gets UmaYu's agent tools from this exe run as an MCP server (`opencode_config`,
//! passed in `OPENCODE_CONFIG_CONTENT`).

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

/// How long to wait after a fatal live stderr error before killing a hung OpenCode tree.
const FATAL_STDOUT_GRACE: Duration = Duration::from_secs(2);
/// Cap for the buffered stderr kept for the final error summary.
const MAX_STDERR_BYTES: usize = 32 * 1024;

/// A spawned OpenCode process paired with a Windows Job Object so terminating it also stops
/// descendant processes (such as `umayu.exe --mcp`) holding inherited stdout/stderr pipes.
pub struct OcProcess {
    child: Child,
    job: Option<crate::win32::ProcessJob>,
}

impl OcProcess {
    pub fn from_child(child: Child) -> Self {
        let job = crate::win32::ProcessJob::assign_child(&child);
        Self { child, job }
    }

    pub fn terminate(&mut self) {
        if let Some(job) = &self.job {
            job.terminate();
        }
        let _ = self.child.kill();
    }

    pub fn terminate_and_wait(&mut self) {
        self.terminate();
        let _ = self.child.wait();
    }

    pub fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child.wait()
    }
}

/// Permissions for every Ask chat run: it may read and search files, nothing else.
pub const READ_ONLY: &str = r#"{"edit":"deny","bash":"deny","webfetch":"deny","websearch":"deny","external_directory":"deny"}"#;

/// Permissions for one-shot background advisor runs: payload arrives via stdin inside an empty
/// sandbox directory, so every tool (including subagents and filesystem search) is denied.
pub const ADVISOR_DENY_ALL: &str = r#"{"*":"deny","read":"deny","glob":"deny","grep":"deny","list":"deny","task":"deny","edit":"deny","bash":"deny","webfetch":"deny","websearch":"deny","external_directory":"deny"}"#;

pub const DEFAULT_MODEL: &str = "opencode/deepseek-v4.1-flash-free";

/// The variable the MCP server reads its language from (`main.rs`), so the tools answer in the
/// same language as the window while their names and schemas stay English.
pub const LANG_ENV: &str = "UMALORD_LANG";

/// The database files OpenCode keeps in its data folder; `-wal` and `-shm` belong to the same
/// SQLite database and are useless (or harmful) without it.
const DB_FILES: [&str; 3] = ["opencode.db", "opencode.db-wal", "opencode.db-shm"];

/// OpenCode keeps sessions in a local SQLite database; two processes at once can fail with
/// "database is locked". Every OpenCode process the app starts holds this lock while it runs.
static RUN_LOCK: Mutex<()> = Mutex::new(());

fn run_lock() -> std::sync::MutexGuard<'static, ()> {
    RUN_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// Strip terminal colour codes (ESC [ ... letter) from OpenCode's error output.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// One readable line from OpenCode's stderr, with anything credential-shaped redacted: a failing
/// provider can echo the key it was handed.
fn error_summary(stderr: &str) -> String {
    let text = strip_ansi(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        t!("OpenCode stopped with an error").to_string()
    } else {
        crate::ai_security::redact_secrets(&lines.join(" "))
    }
}

/// Extracts a quoted `key="..."` value from a structured OpenCode log line, handling `\"` and `\\`.
fn extract_kv_quoted(line: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let mut offset = 0;
    while let Some(rel) = line[offset..].find(&needle) {
        let idx = offset + rel;
        let boundary_ok = idx == 0
            || line[..idx]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace);
        if !boundary_ok {
            offset = idx + needle.len();
            continue;
        }
        let mut out = String::new();
        let mut chars = line[idx + needle.len()..].chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                }
                '"' => return Some(out),
                other => out.push(other),
            }
        }
        return Some(out);
    }
    None
}

fn is_fatal_stderr_message(msg: &str, full_line: &str) -> bool {
    let lower_msg = msg.to_ascii_lowercase();
    let lower_line = full_line.to_ascii_lowercase();
    const FATAL_TERMS: [&str; 11] = [
        "ai_apicallerror",
        "free usage limit reached",
        "quota exceeded",
        "insufficient_quota",
        "rate limit",
        "too many requests",
        "unauthorized",
        "invalid api key",
        "forbidden",
        "payment required",
        "billing",
    ];
    if FATAL_TERMS
        .iter()
        .any(|term| lower_msg.contains(term) || lower_line.contains(term))
    {
        return true;
    }
    if lower_line.contains("level=error") && lower_line.contains("stream error") {
        return ["401", "402", "403", "429"].iter().any(|code| {
            let status_key = format!("statuscode={code}");
            let status_word = format!("status {code}");
            let http_word = format!("http {code}");
            lower_line.contains(&status_key)
                || lower_msg.contains(&status_word)
                || lower_msg.contains(&http_word)
        });
    }
    false
}

/// Parses one live OpenCode stderr log line (from `--print-logs --log-level ERROR`) and returns
/// a redacted error string when it represents a terminal provider/stream/quota refusal.
/// Database schema errors return `None` so the existing auto-reset retry path still runs.
pub fn extract_live_stderr_error(line: &str) -> Option<String> {
    let clean = strip_ansi(line);
    let trimmed = clean.trim();
    if trimmed.is_empty() || is_db_schema_error(trimmed) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let candidate = extract_kv_quoted(trimmed, "error.error")
        .or_else(|| {
            (lower.contains("level=error") || lower.contains("stream error"))
                .then(|| extract_kv_quoted(trimmed, "error"))
                .flatten()
        })
        .unwrap_or_else(|| trimmed.to_string());
    if !is_fatal_stderr_message(&candidate, trimmed) {
        return None;
    }
    Some(crate::ai_security::redact_secrets(candidate.trim()))
}

/// Whether an OpenCode error string is the free-tier usage limit refusal.
pub fn is_free_limit_error(msg: &str) -> bool {
    msg.to_ascii_lowercase()
        .contains("free usage limit reached")
}

/// Formats a fatal live OpenCode error into a concise, actionable localized message.
pub fn format_fatal_error(msg: &str) -> String {
    if is_free_limit_error(msg) {
        t!("OpenCode free-tier limit reached. Switch to another model or backend in Settings → AI assistant.")
            .to_string()
    } else {
        tf!("OpenCode error: {}", crate::ai_security::redact_secrets(msg))
    }
}

/// Data-use notes for OpenCode's free models, from opencode.ai/docs/zen (checked 2026-10-16).
pub fn model_note(model: &str) -> &'static str {
    let m = model.strip_prefix("opencode/").unwrap_or(model);
    match m {
        "deepseek-v4.1-flash-free"
        | "glm-5.3-flash-free"
        | "space-bunny-free"
        | "longcat-2.5-preview-free" => "keeps nothing, not used for training",
        "beam-free" => "not used for training; kept 30 days",
        "ll-alpha-free" => "may be used to improve the model; kept 30 days",
        "big-pickle" | "exo-free" | "mimo-v2.6-flash-free" | "mimo-v2.5-free" => {
            "may be used to improve the model"
        }
        m if m.starts_with("nemotron") => "NVIDIA trial: use is logged",
        "muse-spark-1.3-contributor-free" => "used to train Meta models",
        _ if m.starts_with("ollama/") => {
            "local Ollama model — runs on your PC, nothing sent online"
        }
        _ if model.starts_with("opencode/") => "no data policy listed",
        _ => "your own provider",
    }
}

pub fn is_free(model: &str) -> bool {
    model.starts_with("opencode/") && (model.ends_with("-free") || model == "opencode/big-pickle")
}

/// One finished tool call: the tool ("read", or "umalord_run_compare" for umaLord's own), what it
/// looked at, its full JSON arguments, and what it returned.
#[derive(Debug, PartialEq, Default)]
pub struct ToolEvent {
    pub tool: String,
    pub target: String,
    pub input: Value,
    pub output: String,
    pub error: bool,
}

#[derive(Debug, PartialEq)]
pub enum OcEvent {
    Session(String),
    /// The isolated database was moved aside before a retry, so the next `Session` starts fresh.
    SessionReset,
    /// Native reasoning / thinking text emitted by OpenCode `"reasoning"` events.
    Thinking(String),
    Text(String),
    Tool(ToolEvent),
    Tokens(u64, u64),
    Error(String),
    /// Terminal provider/quota/stream error detected live on stderr before stdout closed.
    FatalError(String),
    Done(Result<(), String>),
}

/// The bundled tools/opencode/opencode.exe, else `opencode` on PATH.
pub fn find_exe(root: Option<&Path>) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "opencode.exe"
    } else {
        "opencode"
    };
    if let Some(p) = root.map(|r| r.join("tools").join("opencode").join(name))
        && p.is_file()
    {
        return Some(p);
    }
    std::env::var_os("PATH")?
        .to_str()?
        .split(if cfg!(windows) { ';' } else { ':' })
        .map(|d| Path::new(d).join(name))
        .find(|p| p.is_file())
}

/// Shared hidden-console launcher for external tools: a plain argv list (no shell, no assembled
/// command string), null stdin and the CREATE_NO_WINDOW flag on Windows.
pub(crate) fn command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::ask::hidden(&mut cmd);
    cmd
}

/// UmaYu's own OpenCode runtime folder: `%APPDATA%\UmaYu\opencode`, next to `settings.json`, so
/// every OpenCode process the app starts keeps its database inside the app's own data. Without
/// `APPDATA` the temporary folder stands in.
pub fn opencode_runtime_root() -> PathBuf {
    crate::settings::path()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(std::env::temp_dir)
        .join("opencode")
}

/// The `XDG_DATA_HOME` and `XDG_STATE_HOME` OpenCode must be given so its database, logs, repos
/// and locks stay inside `base`: OpenCode appends its own `opencode` folder to each.
pub fn isolated_xdg_paths(base: &Path) -> (PathBuf, PathBuf) {
    (base.join("data"), base.join("state"))
}

/// OpenCode's database folder under the isolated data home (`<base>\data\opencode`).
fn isolated_db_dir(base: &Path) -> PathBuf {
    isolated_xdg_paths(base).0.join("opencode")
}

/// Environment variables an OpenCode child must never inherit: delegated to the shared list
/// in `ai_security::strip_sensitive_env`.
fn opencode_command_inner(exe: &Path, base: &Path, harden: bool) -> Command {
    let (data, state) = isolated_xdg_paths(base);
    for dir in [&data, &state] {
        let _ = std::fs::create_dir_all(dir);
    }
    if harden {
        harden_runtime_dir(base);
    }
    let mut cmd = command(exe);
    cmd.env("XDG_DATA_HOME", &data)
        .env("XDG_STATE_HOME", &state);
    crate::ai_security::strip_sensitive_env(&mut cmd);
    cmd
}

pub fn opencode_command(exe: &Path, base: &Path) -> Command {
    opencode_command_inner(exe, base, true)
}

/// Applies an owner-only ACL to UmaYu's OpenCode folder, once per process: the isolated database
/// holds whole conversations, and another Windows account on a shared PC has no business reading
/// them.
fn harden_runtime_dir(base: &Path) {
    use std::sync::{Mutex, OnceLock};
    static DONE: OnceLock<Mutex<Vec<PathBuf>>> = OnceLock::new();
    let done = DONE.get_or_init(|| Mutex::new(Vec::new()));
    let mut seen = done.lock().unwrap_or_else(|p| p.into_inner());
    if seen.iter().any(|p| p == base) || crate::win32::is_reparse_point(base) {
        return;
    }
    if crate::win32::restrict_dir_to_current_user(base).is_ok() {
        seen.push(base.to_path_buf());
    }
}

/// Whether OpenCode's error text is its "the database on disk has an unexpected schema" failure,
/// which a fresh database fixes.
pub fn is_db_schema_error(text: &str) -> bool {
    let lower = strip_ansi(text).to_ascii_lowercase();
    lower.contains("has no session table") || lower.contains("database is not empty")
}

/// Clear UmaYu's own OpenCode database. With `backup`, the files are renamed to
/// `*.broken-<unix secs>` so nothing is lost; otherwise they are deleted. Returns whether any
/// file was touched. It only ever works inside `base`: the user's global OpenCode data is never
/// read, modified or removed.
pub fn reset_isolated_db(base: &Path, backup: bool) -> Result<bool, String> {
    let dir = isolated_db_dir(base);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut touched = false;
    for name in DB_FILES {
        let path = dir.join(name);
        if !path.is_file() {
            continue;
        }
        if backup {
            let target = path.with_file_name(format!("{name}.broken-{stamp}"));
            std::fs::rename(&path, &target)
                .map_err(|e| tf!("couldn't move {} aside: {}", path.display(), e))?;
        } else {
            std::fs::remove_file(&path)
                .map_err(|e| tf!("couldn't delete {}: {}", path.display(), e))?;
        }
        touched = true;
    }
    Ok(touched)
}

/// Clear UmaYu's own OpenCode database while no OpenCode process is running. `backup` is false
/// here: this is the user's explicit "reset" button, not an automatic recovery.
pub fn reset_session_db() -> Result<bool, String> {
    let _lock = run_lock();
    reset_isolated_db(&opencode_runtime_root(), false)
}

/// Models OpenCode can use right now (`opencode models`), free ones first. It runs in the app
/// folder so the project's own `opencode.json` providers (the local Ollama one) are listed too.
pub fn list_models(exe: PathBuf, root: PathBuf) -> Receiver<Result<Vec<String>, String>> {
    let base = opencode_runtime_root();
    list_models_at(exe, root, base)
}

/// `list_models` over a given runtime folder, so tests can use a temp directory.
pub fn list_models_at(
    exe: PathBuf,
    root: PathBuf,
    base: PathBuf,
) -> Receiver<Result<Vec<String>, String>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        // Another OpenCode (say, one the user runs) may hold the database; try again shortly.
        let mut result = run_models(&exe, &root, &base);
        for attempt in 0..4 {
            // A database left by an older or newer OpenCode is moved aside once, then retried.
            if result.as_ref().is_err_and(|e| is_db_schema_error(e))
                && reset_isolated_db(&base, true).unwrap_or(false)
            {
                result = run_models(&exe, &root, &base);
            }
            if !result.as_ref().is_err_and(|e| e.contains("locked")) || attempt == 3 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1500));
            result = run_models(&exe, &root, &base);
        }
        let _ = tx.send(result);
    });
    rx
}

/// One `opencode models` run in UmaYu's own runtime folder.
fn run_models(exe: &Path, root: &Path, base: &Path) -> Result<Vec<String>, String> {
    let _lock = run_lock();
    opencode_command(exe, base)
        .arg("models")
        .current_dir(root)
        .output()
        .map_err(|e| e.to_string())
        .and_then(|out| {
            let mut models: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| l.contains('/') && !l.contains(' '))
                .map(String::from)
                .collect();
            models.sort_by_key(|m| (!is_free(m), m.clone()));
            if models.is_empty() {
                Err(error_summary(&String::from_utf8_lossy(&out.stderr)))
            } else {
                Ok(models)
            }
        })
}

/// Turn one line of `--format json` output into events.
pub fn parse_line(line: &str) -> Vec<OcEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(s) = v["sessionID"].as_str() {
        out.push(OcEvent::Session(s.to_string()));
    }
    let part = &v["part"];
    match v["type"].as_str().unwrap_or_default() {
        "reasoning" => {
            if let Some(t) = part["text"]
                .as_str()
                .or_else(|| part["reasoning"].as_str())
                .or_else(|| v["text"].as_str())
                .filter(|t| !t.trim().is_empty())
            {
                out.push(OcEvent::Thinking(t.to_string()));
            }
        }
        "text" => {
            if let Some(t) = part["text"].as_str().filter(|t| !t.trim().is_empty()) {
                out.push(OcEvent::Text(t.to_string()));
            }
        }
        "tool_use" => {
            let state = &part["state"];
            let input = &state["input"];
            let target = ["filePath", "pattern", "path", "description", "query"]
                .iter()
                .find_map(|k| input[k].as_str())
                .unwrap_or_default();
            let output = state["output"]
                .as_str()
                .or_else(|| state["error"].as_str())
                .unwrap_or_default();
            out.push(OcEvent::Tool(ToolEvent {
                tool: part["tool"].as_str().unwrap_or("tool").to_string(),
                target: target.to_string(),
                input: if input.is_null() {
                    Value::Null
                } else {
                    input.clone()
                },
                output: output.to_string(),
                error: state["status"] == "error",
            }));
        }
        "step_finish" => {
            let t = &part["tokens"];
            let input = t["input"].as_u64().unwrap_or(0)
                + t["cache"]["read"].as_u64().unwrap_or(0)
                + t["cache"]["write"].as_u64().unwrap_or(0);
            out.push(OcEvent::Tokens(
                input,
                t["output"].as_u64().unwrap_or(0) + t["reasoning"].as_u64().unwrap_or(0),
            ));
        }
        "error" => {
            let e = &v["error"];
            let msg = e["data"]["message"]
                .as_str()
                .or_else(|| e["message"].as_str())
                .or_else(|| e["name"].as_str())
                .unwrap_or(t!("OpenCode reported an error"));
            out.push(OcEvent::Error(msg.to_string()));
        }
        _ => {}
    }
    out
}

/// The local Ollama model OpenCode should run.
pub struct OllamaUse<'a> {
    /// The server's base URL, as the user typed it (normalized here).
    pub base_url: &'a str,
    /// The bare Ollama tag, e.g. `qwen3:8b`.
    pub model: &'a str,
    /// The context window to ask for; `0` means the model's own default.
    pub num_ctx: u32,
}

/// OpenCode's config for UmaYu's tools: this exe as a local MCP server on the folder, with the
/// bridge folder the window watches for approvals (opencode.ai/docs/mcp-servers, checked
/// 2026-10-18: `mcp.<name>` = `{type: "local", command, environment, timeout}`; inline config
/// from `OPENCODE_CONFIG_CONTENT` overrides opencode.json). `lang` reaches the MCP server through
/// `LANG_ENV`, so its answers follow the window's language. With `ollama`, the same config also
/// declares the local provider and points both `model` and `small_model` at it, so OpenCode's
/// title and compaction helpers stay local instead of falling back to a cloud model.
pub fn opencode_config(
    exe: &Path,
    root: &Path,
    bridge: Option<&Path>,
    ollama: Option<&OllamaUse>,
    lang: crate::lang::Lang,
) -> String {
    let mut env = serde_json::Map::new();
    if let Some(b) = bridge {
        env.insert(
            crate::agent::bridge::ENV.into(),
            Value::String(b.display().to_string()),
        );
    }
    // The MCP server is a separate process: it only knows the window's language from here, and
    // only this session's bridge token lets it sign the files the window will accept.
    env.insert(LANG_ENV.into(), Value::String(lang.key().to_string()));
    env.insert(
        crate::ai_security::BRIDGE_TOKEN_ENV.into(),
        Value::String(crate::ai_security::session_token().to_string()),
    );
    let mut config = serde_json::json!({
        // The same read-only rules the app passes in OPENCODE_PERMISSION, inlined so a run that
        // loses the environment variable keeps them.
        "permission": serde_json::from_str::<Value>(READ_ONLY).unwrap_or_default(),
        "mcp": {"umalord": {
            "type": "local",
            "command": [exe.display().to_string(), "--mcp", root.display().to_string()],
            "environment": env,
            "enabled": true,
            // Loading the game data takes a moment; the tool list itself doesn't wait for it.
            "timeout": 20000,
        }}
    });
    if let Some(o) = ollama {
        let tag = ollama_tag(o.model);
        let ctx = effective_num_ctx(o.num_ctx);
        let id = format!("ollama/{tag}");
        let mut models = serde_json::Map::new();
        models.insert(
            tag.to_string(),
            serde_json::json!({
                "name": tag,
                "tool_call": true,
                "limit": {"context": ctx, "output": OLLAMA_OUTPUT_TOKENS.min(ctx)},
            }),
        );
        config["provider"] = serde_json::json!({"ollama": {
            "npm": "@ai-sdk/openai-compatible",
            "name": "Ollama (local)",
            "options": {"baseURL": openai_base_url(o.base_url)},
            "models": Value::Object(models),
        }});
        config["model"] = Value::String(id.clone());
        config["small_model"] = Value::String(id);
    }
    config.to_string()
}

/// `opencode_config` with no local provider: the free OpenCode models.
#[cfg(test)]
pub fn mcp_config(
    exe: &Path,
    root: &Path,
    bridge: Option<&Path>,
    lang: crate::lang::Lang,
) -> String {
    opencode_config(exe, root, bridge, None, lang)
}

/// The prompt `opencode run` receives: the app's response-language directive first, then the
/// user's question exactly as they typed it. The directive travels with every turn instead of the
/// session, so switching Settings → Appearance → Language changes the answer language at once,
/// and `Turn::User` keeps the clean question for the chat.
#[cfg(test)]
pub fn format_prompt_for_lang(question: &str, lang: crate::lang::Lang) -> String {
    format!(
        "[UmaYu App Language: {} — {}]\n\n{}",
        crate::ask::response_language_label(lang),
        crate::ask::ai_language_instruction(lang),
        question
    )
}

/// Wire prompt for one OpenCode/Ollama turn, pairing the active response-language directive with
/// optional thinking/reasoning, hybrid search, and follow-up suggestions instructions so Settings
/// toggles take effect immediately.
pub fn format_prompt_for_turn(
    question: &str,
    lang: crate::lang::Lang,
    include_followups: bool,
    thinking_directive: Option<&str>,
    search_directive: Option<&str>,
) -> String {
    let directive = crate::ask::followups_prompt_directive(lang, include_followups);
    let mut header = format!(
        "[UmaYu App Language: {} — {}]\n[{}]",
        crate::ask::response_language_label(lang),
        crate::ask::ai_language_instruction(lang),
        directive
    );
    if let Some(thinking) = thinking_directive.filter(|s| !s.trim().is_empty()) {
        header.push('\n');
        header.push_str(thinking.trim());
    }
    if let Some(search) = search_directive.filter(|s| !s.trim().is_empty()) {
        header.push('\n');
        header.push_str(search.trim());
    }
    format!("{header}\n\n{question}")
}

// ---------------------------------------------------------------------------
// Ollama (local models)

/// Where Ollama's Windows installer leaves its server listening.
pub const OLLAMA_DEFAULT_URL: &str = "http://localhost:11434";
/// The context window asked for when Auto is picked and `/api/show` reports none.
pub const OLLAMA_DEFAULT_NUM_CTX: u32 = 32768;
/// Tokens the provider reserves for each answer.
const OLLAMA_OUTPUT_TOKENS: u32 = 8192;
/// The context-window picker: label and tokens (`0` = the model's own default).
pub const OLLAMA_NUM_CTX_CHOICES: [(&str, u32); 4] = [
    ("Auto", 0),
    ("16K", 16_384),
    ("32K", 32_768),
    ("64K", 65_536),
];
const OLLAMA_NUM_CTX_MIN: u32 = 4096;
const OLLAMA_NUM_CTX_MAX: u32 = 262_144;
/// The server is local, so a slow answer means it isn't running rather than a slow network.
const OLLAMA_PROBE_SECS: u32 = 5;

/// Hosts that mean "this machine": a name, an address, or its IPv6 form.
const LOOPBACK_HOSTS: [&str; 4] = ["localhost", "127.0.0.1", "[::1]", "::1"];

/// Checks an Ollama server URL before anything probes it or hands it to OpenCode.
///
/// Returns the normalized base URL and whether it points at this machine. A URL with embedded
/// credentials, whitespace or a control character, a query/fragment, a non-HTTP scheme, or a
/// non-loopback host while `allow_remote` is off (the default) is refused: the "nothing is sent
/// online" badge stays true unless the user has explicitly said otherwise.
pub fn validate_ollama_url(raw: &str, allow_remote: bool) -> Result<(String, bool), String> {
    let url = normalize_base_url(raw);
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(t!("The Ollama URL has a space or a hidden character in it.").into());
    }
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => return Err(t!("The Ollama URL must start with http:// or https://.").into()),
    };
    if scheme != "http" && scheme != "https" {
        return Err(t!("The Ollama URL must start with http:// or https://.").into());
    }
    if rest.is_empty() || rest.starts_with('/') {
        return Err(t!("The Ollama URL has no server address in it.").into());
    }
    if rest.contains('@') {
        return Err(t!(
            "The Ollama URL must not carry a user name or password; use the server address only."
        )
        .into());
    }
    if rest.contains('?') || rest.contains('#') {
        return Err(t!("The Ollama URL must not have a query or a fragment.").into());
    }
    // The authority ends at the first slash; a bracketed IPv6 literal keeps its colons.
    let authority = rest.split('/').next().unwrap_or(rest);
    let host = if authority.starts_with('[') {
        match authority.find(']') {
            Some(end) => authority[..=end].to_string(),
            None => authority.to_string(),
        }
    } else {
        authority.split(':').next().unwrap_or(authority).to_string()
    };
    let host = host.to_ascii_lowercase();
    let local = LOOPBACK_HOSTS.contains(&host.trim_end_matches('.'));
    if !local && !allow_remote {
        return Err(t!(
            "A server that isn't on this PC needs \"Allow a non-localhost Ollama server\" turned on in Settings → AI assistant."
        )
        .into());
    }
    Ok((url, local))
}

/// Whether a model's own data policy says its prompts may be logged or used for training.
pub fn model_trains_on_data(model: &str) -> bool {
    let note = model_note(model).to_ascii_lowercase();
    [
        "may be used",
        "used to train",
        "logged",
        "improve the model",
    ]
    .iter()
    .any(|needle| note.contains(needle))
}

/// The native API base: no trailing `/`, no `/v1`, because Ollama's own endpoints are `/api/…`.
/// A pasted OpenAI-compatible URL is accepted and trimmed back, and an empty box means the default.
pub fn normalize_base_url(input: &str) -> String {
    let mut s = input.trim().trim_end_matches('/').to_string();
    if s.len() > 3 && s.to_ascii_lowercase().ends_with("/v1") {
        s.truncate(s.len() - 3);
        s = s.trim_end_matches('/').to_string();
    }
    if s.is_empty() {
        s = OLLAMA_DEFAULT_URL.to_string();
    }
    s
}

/// The OpenAI-compatible base OpenCode's `@ai-sdk/openai-compatible` provider appends its paths to.
pub fn openai_base_url(base_url: &str) -> String {
    format!("{}/v1", normalize_base_url(base_url))
}

/// The bare tag Ollama's own API and OpenCode's model list use, without OpenCode's `ollama/`.
pub fn ollama_tag(model: &str) -> &str {
    let m = model.trim();
    m.strip_prefix("ollama/").unwrap_or(m)
}

/// A context window outside the usable range is clamped rather than rejected; `0` stays Auto.
pub fn effective_num_ctx(num_ctx: u32) -> u32 {
    match num_ctx {
        0 => OLLAMA_DEFAULT_NUM_CTX,
        n => n.clamp(OLLAMA_NUM_CTX_MIN, OLLAMA_NUM_CTX_MAX),
    }
}

/// One installed model, as `/api/tags` describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OllamaModelInfo {
    pub name: String,
    pub size: u64,
    pub parameters: String,
    pub quantization: String,
}

impl OllamaModelInfo {
    /// "7.6 GB · 8.2B · Q4_K_M", skipping whatever the server didn't report.
    pub fn detail(&self) -> String {
        let mut parts = Vec::new();
        if self.size > 0 {
            parts.push(format!("{:.1} GB", self.size as f64 / 1_073_741_824.0));
        }
        if !self.parameters.is_empty() {
            parts.push(self.parameters.clone());
        }
        if !self.quantization.is_empty() {
            parts.push(self.quantization.clone());
        }
        parts.join(" · ")
    }
}

/// What `/api/show` says about a model: whether it can call tools, see images, emit native
/// thinking tokens, and its context window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OllamaCapabilities {
    pub tools: bool,
    pub vision: bool,
    pub thinking: bool,
    pub context_length: Option<u32>,
}

/// One probe of the local server.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OllamaProbeResult {
    /// Installed models, alphabetically; empty when the server couldn't be reached.
    pub models: Vec<OllamaModelInfo>,
    /// The selected model's capabilities, when the probe asked about one.
    pub capabilities: Option<OllamaCapabilities>,
    /// Why the probe failed, if it did.
    pub error: Option<String>,
}

/// Probe the local server on a background thread: its models, plus the selected model's
/// capabilities when `model` is given. `wake` repaints the window when the answer lands.
pub fn probe(
    base_url: String,
    model: Option<String>,
    wake: impl Fn() + Send + 'static,
) -> Receiver<OllamaProbeResult> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(probe_blocking(&base_url, model.as_deref()));
        wake();
    });
    rx
}

fn probe_blocking(base_url: &str, model: Option<&str>) -> OllamaProbeResult {
    let base = normalize_base_url(base_url);
    let mut result = OllamaProbeResult::default();
    match curl_json(&format!("{base}/api/tags"), None) {
        Ok(v) => result.models = parse_tags(&v),
        Err(e) => {
            result.error = Some(e);
            return result;
        }
    }
    if let Some(tag) = model.map(ollama_tag).filter(|m| !m.is_empty()) {
        let body = serde_json::json!({"model": tag}).to_string();
        // An older server without /api/show still lists its models; no hint, but no error either.
        if let Ok(v) = curl_json(&format!("{base}/api/show"), Some(&body)) {
            result.capabilities = Some(parse_show(&v));
        }
    }
    result
}

/// `GET /api/tags`, or `POST /api/show` with a JSON body, through Windows' curl.exe. Redirects are
/// disabled and only HTTP(S) is allowed, so a hostile server on the LAN cannot bounce the probe
/// somewhere else (or to `file://`).
fn curl_json(url: &str, body: Option<&str>) -> Result<Value, String> {
    let mut cmd = command(Path::new("curl.exe"));
    let seconds = OLLAMA_PROBE_SECS.to_string();
    cmd.args([
        "--silent",
        "--show-error",
        "--fail",
        "--proto",
        "=http,https",
        "--max-redirs",
        "0",
        "--connect-timeout",
        "3",
    ])
    .arg("--max-time")
    .arg(&seconds)
    .args(["-H", "Content-Type: application/json"]);
    if let Some(b) = body {
        cmd.args(["-X", "POST", "-d"]).arg(b);
    }
    let out = cmd
        .arg(url)
        .output()
        .map_err(|e| tf!("couldn't run curl.exe, so Ollama can't be reached: {}", e))?;
    if !out.status.success() {
        let err = strip_ansi(&String::from_utf8_lossy(&out.stderr))
            .trim()
            .to_string();
        return Err(if err.is_empty() {
            t!("Ollama isn't running on this server URL").to_string()
        } else {
            err
        });
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|e| tf!("Ollama sent something that isn't JSON: {}", e))
}

fn parse_tags(v: &Value) -> Vec<OllamaModelInfo> {
    let mut models: Vec<OllamaModelInfo> = v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let name = m["name"]
                .as_str()
                .or_else(|| m["model"].as_str())?
                .trim()
                .to_string();
            let details = &m["details"];
            Some(OllamaModelInfo {
                size: m["size"].as_u64().unwrap_or(0),
                parameters: details["parameter_size"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                quantization: details["quantization_level"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
                name,
            })
        })
        .collect();
    models.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    models
}

fn parse_show(v: &Value) -> OllamaCapabilities {
    let tools = v["capabilities"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c.as_str() == Some("tools"));
    let vision = v["capabilities"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c.as_str() == Some("vision"))
        || v["model_info"]
            .as_object()
            .is_some_and(|info| info.keys().any(|k| is_projector_key(k)))
        || v["projector_info"]
            .as_object()
            .is_some_and(|info| !info.is_empty());
    let thinking = v["capabilities"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|c| c.as_str() == Some("thinking"));
    let context_length = v["model_info"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| k.ends_with(".context_length"))
        .find_map(|(_, n)| n.as_u64())
        .map(|n| n.min(u64::from(u32::MAX)) as u32);
    OllamaCapabilities {
        tools,
        vision,
        thinking,
        context_length,
    }
}

/// Ollama reports a vision projector in `model_info` as an mmproj/clip projector tensor.
fn is_projector_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.contains("mmproj") || key.contains("projector") || key.contains("clip.vision")
}

/// Run one question. Events arrive on the returned channel, ending with `Done`.
/// `child` holds the running process so the UI can stop it. `mcp` is `mcp_config`'s JSON.
#[allow(clippy::too_many_arguments)]
pub fn ask(
    exe: PathBuf,
    root: PathBuf,
    model: String,
    session: Option<String>,
    question: String,
    files: Vec<PathBuf>,
    mcp: Option<String>,
    show_thinking: bool,
    child: Arc<Mutex<Option<OcProcess>>>,
    wake: impl Fn() + Send + Sync + 'static,
) -> Receiver<OcEvent> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let send: Arc<dyn Fn(OcEvent) + Send + Sync> = Arc::new(move |e: OcEvent| {
            let _ = tx.send(e);
            wake();
        });
        let base = opencode_runtime_root();
        let first = run_opencode(
            RunOptions {
                exe: &exe,
                base: &base,
                root: &root,
                model: &model,
                session: session.as_deref(),
                question: &question,
                stdin_payload: None,
                files: &files,
                permission: READ_ONLY,
                mcp: mcp.as_deref(),
                pure: false,
                show_thinking,
                take_run_lock: true,
                harden_base: true,
            },
            &child,
            &send,
        );
        // A database left by another OpenCode version is quarantined once and the run retried
        // without `--session`, because the session it named belonged to the broken database.
        let result = if !first.answer
            && is_db_schema_error(&first.error)
            && reset_isolated_db(&base, true).unwrap_or(false)
        {
            send(OcEvent::SessionReset);
            run_opencode(
                RunOptions {
                    exe: &exe,
                    base: &base,
                    root: &root,
                    model: &model,
                    session: None,
                    question: &question,
                    stdin_payload: None,
                    files: &files,
                    permission: READ_ONLY,
                    mcp: mcp.as_deref(),
                    pure: false,
                    show_thinking,
                    take_run_lock: true,
                    harden_base: true,
                },
                &child,
                &send,
            )
            .result
        } else {
            first.result
        };
        send(OcEvent::Done(result));
    });
    rx
}

/// Minimal JSON-only config for one-shot advisor runs: denies every tool (including `task`
/// subagents, `read`, `glob`, `grep`, `list`, `bash`, `edit`, web tools and external directories),
/// clears repository instructions, and disables MCP so OpenCode answers in a single JSON step.
pub fn advisor_config() -> String {
    serde_json::json!({
        "permission": serde_json::from_str::<Value>(ADVISOR_DENY_ALL).unwrap_or_default(),
        "instructions": [],
        "mcp": {},
    })
    .to_string()
}

/// One-shot structured completion for background advisors. Runs OpenCode in `--pure` mode inside
/// an isolated empty per-request `sandbox_dir` with its own XDG data/state directory (so
/// concurrent advisor runs never contend with Ask chat or each other on `RUN_LOCK` / `opencode.db`)
/// and delivers the full prompt + dossier via piped stdin with all tools denied.
pub fn advisor_ask(
    exe: PathBuf,
    sandbox_dir: PathBuf,
    model: String,
    stdin_payload: String,
    child: Arc<Mutex<Option<OcProcess>>>,
    wake: impl Fn() + Send + Sync + 'static,
) -> Receiver<OcEvent> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let send: Arc<dyn Fn(OcEvent) + Send + Sync> = Arc::new(move |e: OcEvent| {
            let _ = tx.send(e);
            wake();
        });
        // `sandbox_dir` already carries an owner-only ACL; its child `xdg` inherits it.
        let xdg_base = sandbox_dir.join("xdg");
        let config = advisor_config();
        let outcome = run_opencode(
            RunOptions {
                exe: &exe,
                base: &xdg_base,
                root: &sandbox_dir,
                model: &model,
                session: None,
                question: "",
                stdin_payload: Some(&stdin_payload),
                files: &[],
                permission: ADVISOR_DENY_ALL,
                mcp: Some(&config),
                pure: true,
                show_thinking: false,
                take_run_lock: false,
                harden_base: false,
            },
            &child,
            &send,
        );
        send(OcEvent::Done(outcome.result));
    });
    rx
}

struct RunOptions<'a> {
    exe: &'a Path,
    base: &'a Path,
    root: &'a Path,
    model: &'a str,
    session: Option<&'a str>,
    question: &'a str,
    stdin_payload: Option<&'a str>,
    files: &'a [PathBuf],
    permission: &'a str,
    mcp: Option<&'a str>,
    pure: bool,
    show_thinking: bool,
    take_run_lock: bool,
    harden_base: bool,
}

/// One `opencode run` process, streamed as events. `answer` says whether any answer text
/// arrived; `error` is every error line the run produced (event or stderr), for the retry check.
struct RunOutcome {
    answer: bool,
    error: String,
    result: Result<(), String>,
}

fn run_opencode(
    opts: RunOptions<'_>,
    child: &Arc<Mutex<Option<OcProcess>>>,
    send: &Arc<dyn Fn(OcEvent) + Send + Sync>,
) -> RunOutcome {
    let mut cmd = opencode_command_inner(opts.exe, opts.base, opts.harden_base);
    cmd.current_dir(opts.root)
        .env("OPENCODE_PERMISSION", opts.permission)
        .arg("run")
        .args(["--print-logs", "--log-level", "ERROR"]);
    if opts.pure {
        cmd.arg("--pure");
    }
    if opts.show_thinking {
        cmd.arg("--thinking");
    }
    cmd.args(["--format", "json", "--model", opts.model, "--dir"])
        .arg(opts.root);
    if let Some(m) = opts.mcp {
        cmd.env("OPENCODE_CONFIG_CONTENT", m);
    }
    if let Some(s) = opts.session {
        cmd.args(["--session", s]);
    }
    for file in opts.files {
        cmd.arg("--file").arg(file);
    }
    if opts.stdin_payload.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.arg("--").arg(opts.question);
    }
    let _lock = opts.take_run_lock.then(run_lock);
    let mut proc = match cmd.spawn() {
        Ok(p) => p,
        Err(e) => {
            let error = tf!("couldn't start OpenCode: {}", e);
            return RunOutcome {
                answer: false,
                error: error.clone(),
                result: Err(error),
            };
        }
    };
    let stdin_writer = opts.stdin_payload.and_then(|payload| {
        let mut stdin = proc.stdin.take()?;
        let bytes = payload.as_bytes().to_vec();
        Some(std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&bytes);
        }))
    });
    let stdout = proc.stdout.take();
    let stderr = proc.stderr.take();
    let oc_proc = OcProcess::from_child(proc);
    *child.lock().unwrap_or_else(|p| p.into_inner()) = Some(oc_proc);

    let progress_seq = Arc::new(AtomicU64::new(0));
    let this_run_done = Arc::new(AtomicBool::new(false));
    let fatal_seen: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let err_child = child.clone();
    let err_send = send.clone();
    let err_progress = progress_seq.clone();
    let err_done = this_run_done.clone();
    let err_fatal = fatal_seen.clone();
    let err_text = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = stderr {
            for line in BufReader::new(e).lines().map_while(Result::ok) {
                let redacted = crate::ai_security::redact_secrets(&strip_ansi(&line));
                if s.len() < MAX_STDERR_BYTES {
                    let room = MAX_STDERR_BYTES - s.len();
                    if redacted.len() + 1 <= room {
                        s.push_str(&redacted);
                        s.push('\n');
                    } else {
                        let mut end = room.min(redacted.len());
                        while end > 0 && !redacted.is_char_boundary(end) {
                            end -= 1;
                        }
                        s.push_str(&redacted[..end]);
                    }
                }
                if let Some(fatal_msg) = extract_live_stderr_error(&line) {
                    let is_first = {
                        let mut slot = err_fatal.lock().unwrap_or_else(|p| p.into_inner());
                        if slot.is_none() {
                            *slot = Some(fatal_msg.clone());
                            true
                        } else {
                            false
                        }
                    };
                    if is_first {
                        err_send(OcEvent::FatalError(fatal_msg));
                        let seq_at_fatal = err_progress.load(Ordering::Acquire);
                        let kill_child = err_child.clone();
                        let kill_progress = err_progress.clone();
                        let kill_done = err_done.clone();
                        // Keep draining stderr while waiting briefly for stdout to exit or recover;
                        // OpenCode v1.19.3 logs stream errors and can stay alive silently.
                        std::thread::spawn(move || {
                            let deadline = Instant::now() + FATAL_STDOUT_GRACE;
                            while Instant::now() < deadline {
                                if kill_done.load(Ordering::Acquire)
                                    || kill_progress.load(Ordering::Acquire) > seq_at_fatal
                                {
                                    return;
                                }
                                std::thread::sleep(Duration::from_millis(50));
                            }
                            let mut guard = kill_child.lock().unwrap_or_else(|p| p.into_inner());
                            if !kill_done.load(Ordering::Acquire)
                                && kill_progress.load(Ordering::Acquire) == seq_at_fatal
                                && let Some(proc) = guard.as_mut()
                            {
                                proc.terminate();
                            }
                        });
                    }
                }
            }
        }
        s
    });

    let mut saw_error = false;
    let mut answer = false;
    let mut events_error = String::new();
    if let Some(out) = stdout {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            for e in parse_line(&line) {
                match &e {
                    OcEvent::Error(msg) => {
                        saw_error = true;
                        events_error.push_str(msg);
                        events_error.push(' ');
                    }
                    OcEvent::Text(_) => {
                        answer = true;
                        progress_seq.fetch_add(1, Ordering::Release);
                    }
                    OcEvent::Thinking(_) => {
                        progress_seq.fetch_add(1, Ordering::Release);
                    }
                    _ => {}
                }
                send(e);
            }
        }
    }
    let taken = {
        let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
        this_run_done.store(true, Ordering::Release);
        guard.take()
    };
    let status = taken.and_then(|mut p| p.wait().ok());
    if let Some(writer) = stdin_writer {
        let _ = writer.join();
    }
    let err = err_text.join().unwrap_or_default();
    let fatal_opt = fatal_seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let result = if let Some(ref fatal) = fatal_opt
        && !matches!(status, Some(s) if s.success() && answer)
    {
        Err(format_fatal_error(fatal))
    } else {
        match status {
            Some(s) if s.success() || saw_error => Ok(()),
            Some(_) => Err(error_summary(&err)),
            None => Err(t!("Stopped.").to_string()),
        }
    };
    let fatal_prefix = fatal_opt.as_deref().unwrap_or_default();
    RunOutcome {
        answer,
        error: format!("{fatal_prefix} {events_error}{err}"),
        result,
    }
}

// ---------------------------------------------------------------------------
// Install

/// The OpenCode release the app installs, pinned with the SHA-256 GitHub publishes for it.
/// To update: take the new release's `opencode-windows-x64.zip` URL, size and `digest` from
/// https://api.github.com/repos/anomalyco/opencode/releases/latest.
pub const RELEASE: &str = "v1.19.3";
/// The open-source project, so the download card can name where the binary comes from.
pub const REPO_SLUG: &str = "anomalyco/opencode";
/// Its releases page, for users who would rather download and check the file themselves.
pub const RELEASE_PAGE_URL: &str = "https://github.com/anomalyco/opencode/releases";
/// The asset name inside the release.
pub const ZIP_NAME: &str = "opencode-windows-x64.zip";
pub const ZIP_URL: &str =
    "https://github.com/anomalyco/opencode/releases/download/v1.19.3/opencode-windows-x64.zip";
pub const ZIP_SHA256: &str = "e4ce9117f55fc068414513789f8c7d1049f855d7518bb4e350b9170a3a20d8c3";
pub const ZIP_SIZE: u64 = 62_204_138;

/// The exact release page the app's pinned build comes from.
pub fn release_tag_url() -> String {
    format!("{RELEASE_PAGE_URL}/tag/{RELEASE}")
}

pub enum InstallEvent {
    /// Bytes downloaded so far.
    Progress(u64),
    Done(Result<PathBuf, String>),
}

pub fn install_dir(root: &Path) -> PathBuf {
    root.join("tools").join("opencode")
}

fn sha256_file(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Download the pinned release with Windows' curl.exe, check its size and SHA-256, and extract
/// opencode.exe into `dir`. Nothing is extracted unless the checksum matches.
pub fn install_blocking(dir: &Path, progress: impl Fn(u64)) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| tf!("couldn't create {}: {}", dir.display(), e))?;
    let part = dir.join("opencode-download.zip.part");
    let _ = std::fs::remove_file(&part);
    let mut cmd = Command::new("curl.exe");
    crate::ai_security::strip_sensitive_env(&mut cmd);
    // HTTPS only, TLS 1.2 or newer, and a bounded redirect chain: a redirected download cannot
    // downgrade the transport or land on `file://`. The zip's exact size and SHA-256 are still
    // checked before anything is extracted.
    cmd.args([
        "-L",
        "--fail",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--tlsv1.2",
        "--max-redirs",
        "5",
        "--connect-timeout",
        "15",
        "-o",
    ])
    .arg(&part)
    .arg(ZIP_URL);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    crate::ask::hidden(&mut cmd);
    let mut curl = cmd
        .spawn()
        .map_err(|e| tf!("couldn't start curl.exe: {}", e))?;
    let status = loop {
        if let Some(s) = curl.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        progress(std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0));
        std::thread::sleep(std::time::Duration::from_millis(250));
    };
    if !status.success() {
        let mut err = String::new();
        if let Some(mut e) = curl.stderr.take() {
            let _ = e.read_to_string(&mut err);
        }
        let _ = std::fs::remove_file(&part);
        return Err(tf!("Download failed: {}", err.trim()));
    }
    let size = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
    progress(size);
    let hash = sha256_file(&part).map_err(|e| e.to_string())?;
    if size != ZIP_SIZE || hash != ZIP_SHA256 {
        let _ = std::fs::remove_file(&part);
        return Err(tf!(
            "The download didn't match the published checksum ({} bytes, sha256 {}), so nothing was installed.",
            size,
            hash
        ));
    }
    let extracted = (|| -> Result<PathBuf, String> {
        let file = std::fs::File::open(&part).map_err(|e| e.to_string())?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
        let mut entry = zip
            .by_name("opencode.exe")
            .map_err(|e| tf!("opencode.exe not found in the download: {}", e))?;
        let tmp = dir.join("opencode.exe.part");
        let mut out = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
        drop(out);
        let exe = dir.join("opencode.exe");
        let _ = std::fs::remove_file(&exe);
        std::fs::rename(&tmp, &exe).map_err(|e| e.to_string())?;
        Ok(exe)
    })();
    let _ = std::fs::remove_file(&part);
    extracted
}

pub fn install(dir: PathBuf, wake: impl Fn() + Send + 'static) -> Receiver<InstallEvent> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let result = install_blocking(&dir, |n| {
            let _ = tx.send(InstallEvent::Progress(n));
            wake();
        });
        let _ = tx.send(InstallEvent::Done(result));
        wake();
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Downloads ~59 MB. Run with: cargo test install_downloads -- --ignored --nocapture
    #[test]
    #[ignore]
    fn install_downloads_and_verifies() {
        let dir = std::env::temp_dir().join(format!("umalord-oc-test-{}", std::process::id()));
        let exe = install_blocking(&dir, |_| {}).expect("install");
        let out = Command::new(&exe).arg("--version").output().expect("run");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            RELEASE.trim_start_matches('v')
        );
        eprintln!("installed and ran {}", exe.display());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn errors_are_readable() {
        assert_eq!(
            strip_ansi("\u{1b}[91m\u{1b}[1mError: \u{1b}[0mUnexpected error"),
            "Error: Unexpected error"
        );
        assert_eq!(
            error_summary("\u{1b}[91mError:\u{1b}[0m Unexpected error\n\ndatabase is locked\n"),
            "Error: Unexpected error database is locked"
        );
    }

    #[test]
    fn sha256_known_answer() {
        let path = std::env::temp_dir().join(format!("umalord-sha-{}.txt", std::process::id()));
        std::fs::write(&path, "abc").unwrap();
        assert_eq!(
            sha256_file(&path).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn parses_opencode_events() {
        let text =
            r#"{"type":"text","sessionID":"ses_1","part":{"type":"text","text":"OK umaLord"}}"#;
        assert_eq!(
            parse_line(text),
            vec![
                OcEvent::Session("ses_1".into()),
                OcEvent::Text("OK umaLord".into())
            ]
        );
        let tool = r#"{"type":"tool_use","sessionID":"ses_1","part":{"type":"tool","tool":"read","state":{"status":"completed","input":{"filePath":"notes.txt"}}}}"#;
        assert_eq!(
            parse_line(tool)[1],
            OcEvent::Tool(ToolEvent {
                tool: "read".into(),
                target: "notes.txt".into(),
                input: serde_json::json!({"filePath": "notes.txt"}),
                ..Default::default()
            })
        );
        let mcp = r#"{"type":"tool_use","part":{"type":"tool","tool":"umalord_run_compare","state":{"status":"completed","input":{},"output":"Compare (simulation output)"}}}"#;
        assert_eq!(
            parse_line(mcp)[0],
            OcEvent::Tool(ToolEvent {
                tool: "umalord_run_compare".into(),
                input: serde_json::json!({}),
                output: "Compare (simulation output)".into(),
                ..Default::default()
            })
        );
        let cfg: Value = serde_json::from_str(&mcp_config(
            Path::new("C:/u/umalord.exe"),
            Path::new("C:/u"),
            Some(Path::new("C:/a")),
            crate::lang::Lang::En,
        ))
        .unwrap();
        assert_eq!(
            cfg["mcp"]["umalord"]["command"],
            serde_json::json!(["C:/u/umalord.exe", "--mcp", "C:/u"])
        );
        assert_eq!(
            cfg["mcp"]["umalord"]["environment"][crate::agent::bridge::ENV],
            "C:/a"
        );
        let fin = r#"{"type":"step_finish","sessionID":"ses_1","part":{"tokens":{"input":972,"output":39,"reasoning":10,"cache":{"read":4096,"write":0}},"cost":0}}"#;
        assert_eq!(parse_line(fin)[1], OcEvent::Tokens(5068, 49));
        assert!(parse_line("not json").is_empty());
    }

    #[test]
    fn free_model_notes() {
        assert!(is_free("opencode/deepseek-v4.1-flash-free") && is_free("opencode/big-pickle"));
        assert!(!is_free("anthropic/claude-opus-5-5"));
        assert_eq!(
            model_note(DEFAULT_MODEL),
            "keeps nothing, not used for training"
        );
        assert_eq!(
            model_note("ollama/qwen3:8b"),
            "local Ollama model — runs on your PC, nothing sent online"
        );
    }

    /// The database-schema failure is recognised however OpenCode colours and wraps it.
    #[test]
    fn database_schema_errors_are_detected() {
        assert!(is_db_schema_error(
            "Error: Unexpected error\n\nDatabase is not empty and has no session table"
        ));
        assert!(is_db_schema_error(
            "\u{1b}[91mError:\u{1b}[0m Unexpected error  
\n database is not empty  "
        ));
        assert!(!is_db_schema_error("database is locked"));
        assert!(!is_db_schema_error(""));
    }

    /// Isolation keeps data and state under the app's folder and adds OpenCode's own subfolder.
    #[test]
    fn isolation_points_at_the_apps_own_folders() {
        let base = Path::new("C:/AppData/UmaYu/opencode");
        let (data, state) = isolated_xdg_paths(base);
        assert_eq!(data, Path::new("C:/AppData/UmaYu/opencode/data"));
        assert_eq!(state, Path::new("C:/AppData/UmaYu/opencode/state"));
        assert_eq!(isolated_db_dir(base), data.join("opencode"));
        assert!(opencode_runtime_root().ends_with("opencode"));
    }

    /// Resetting only touches the database files, quarantines when asked, and leaves the rest.
    #[test]
    fn reset_isolated_db_only_touches_its_own_database() {
        let base = std::env::temp_dir().join(format!("umayu-oc-reset-{}", std::process::id()));
        let dir = isolated_db_dir(&base);
        std::fs::create_dir_all(&dir).unwrap();
        let keep = dir.join("log").join("opencode.log");
        std::fs::create_dir_all(keep.parent().unwrap()).unwrap();
        std::fs::write(&keep, "kept").unwrap();
        for name in DB_FILES {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        assert!(reset_isolated_db(&base, false).unwrap());
        for name in DB_FILES {
            assert!(!dir.join(name).exists(), "{name} should be gone");
        }
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "kept");
        assert!(!reset_isolated_db(&base, false).unwrap());

        std::fs::write(dir.join("opencode.db"), "x").unwrap();
        assert!(reset_isolated_db(&base, true).unwrap());
        assert!(!dir.join("opencode.db").exists());
        let quarantined = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("opencode.db.broken-")
            })
            .count();
        assert_eq!(quarantined, 1);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The local provider joins the MCP config and both model fields point at it.
    #[test]
    fn ollama_provider_is_added_to_the_config() {
        let cfg: Value = serde_json::from_str(&opencode_config(
            Path::new("C:/u/umayu.exe"),
            Path::new("C:/u"),
            None,
            Some(&OllamaUse {
                base_url: "http://localhost:11434/v1/",
                model: "qwen3:8b",
                num_ctx: 0,
            }),
            crate::lang::Lang::En,
        ))
        .unwrap();
        assert_eq!(cfg["model"], "ollama/qwen3:8b");
        assert_eq!(cfg["small_model"], "ollama/qwen3:8b");
        assert_eq!(
            cfg["provider"]["ollama"]["npm"],
            "@ai-sdk/openai-compatible"
        );
        assert_eq!(
            cfg["provider"]["ollama"]["options"]["baseURL"],
            "http://localhost:11434/v1"
        );
        let model = &cfg["provider"]["ollama"]["models"]["qwen3:8b"];
        assert_eq!(model["tool_call"], true);
        assert_eq!(model["limit"]["context"], 32768);
        assert_eq!(cfg["permission"]["edit"], "deny");
        assert!(cfg["mcp"]["umalord"]["command"].is_array());
        assert_eq!(cfg["mcp"]["umalord"]["environment"][LANG_ENV], "en");
        // Without the local provider, the config is the plain MCP one again.
        let plain: Value = serde_json::from_str(&mcp_config(
            Path::new("C:/u/umayu.exe"),
            Path::new("C:/u"),
            None,
            crate::lang::Lang::En,
        ))
        .unwrap();
        assert!(plain.get("provider").is_none() && plain.get("model").is_none());
    }

    #[test]
    fn ollama_urls_and_context_are_normalized() {
        assert_eq!(
            normalize_base_url("  http://localhost:11434/v1/ "),
            "http://localhost:11434"
        );
        assert_eq!(
            normalize_base_url("http://localhost:11434/"),
            "http://localhost:11434"
        );
        assert_eq!(normalize_base_url(""), OLLAMA_DEFAULT_URL);
        assert_eq!(openai_base_url("http://box:11434"), "http://box:11434/v1");
        assert_eq!(ollama_tag("ollama/qwen3:8b"), "qwen3:8b");
        assert_eq!(ollama_tag(" qwen3:8b "), "qwen3:8b");
        assert_eq!(effective_num_ctx(0), OLLAMA_DEFAULT_NUM_CTX);
        assert_eq!(effective_num_ctx(1000), 4096);
        assert_eq!(effective_num_ctx(65_536), 65_536);
    }

    /// `/api/tags` and `/api/show` answers as the server sends them.
    #[test]
    fn ollama_probe_parses_models_and_capabilities() {
        let tags = serde_json::json!({"models": [
            {"name": "qwen3:14b", "size": 9_000_000_000_u64,
             "details": {"parameter_size": "14.8B", "quantization_level": "Q4_K_M"}},
            {"name": "qwen3:8b", "size": 8_000_000_000_u64, "details": {}},
        ]});
        let models = parse_tags(&tags);
        assert_eq!(
            models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["qwen3:14b", "qwen3:8b"]
        );
        assert!(models[0].detail().contains("14.8B"));
        let show = serde_json::json!({
            "capabilities": ["completion", "tools", "vision", "thinking"],
            "model_info": {"qwen3.context_length": 40960_u64},
        });
        let caps = parse_show(&show);
        assert!(caps.tools);
        assert!(caps.vision);
        assert!(caps.thinking);
        assert_eq!(caps.context_length, Some(40960));
        let no_tools = parse_show(&serde_json::json!({"capabilities": ["completion"]}));
        assert!(!no_tools.tools);
        assert!(!no_tools.vision);
        assert!(!no_tools.thinking);
        assert_eq!(no_tools.context_length, None);
        let reasoning_line = r#"{"type":"reasoning","part":{"text":"Check stamina first."}}"#;
        assert_eq!(
            parse_line(reasoning_line),
            vec![OcEvent::Thinking("Check stamina first.".into())]
        );
        let projector = parse_show(&serde_json::json!({
            "capabilities": ["completion", "tools"],
            "model_info": {"vision.clip.mmproj": "sha256"},
        }));
        assert!(projector.vision);
        assert!(projector.tools);
    }

    /// The language directive rides on the wire prompt and leaves the question itself untouched.
    #[test]
    fn prompt_carries_the_response_language() {
        let vi = format_prompt_for_lang("Giải thích skill này", crate::lang::Lang::Vi);
        assert!(vi.starts_with("[UmaYu App Language: Vietnamese (Tiếng Việt) — "));
        assert!(vi.ends_with("\n\nGiải thích skill này"));
        assert!(vi.contains("dữ liệu"));
        let en = format_prompt_for_lang("Explain this skill", crate::lang::Lang::En);
        assert!(en.starts_with("[UmaYu App Language: English — "));
        assert!(en.ends_with("\n\nExplain this skill"));
        assert_eq!(
            format_prompt_for_lang("", crate::lang::Lang::Vi)
                .matches("App Language")
                .count(),
            1
        );
        // The MCP server is told the same language.
        let cfg: Value = serde_json::from_str(&opencode_config(
            Path::new("C:/u/umayu.exe"),
            Path::new("C:/u"),
            None,
            None,
            crate::lang::Lang::Vi,
        ))
        .unwrap();
        assert_eq!(cfg["mcp"]["umalord"]["environment"][LANG_ENV], "vi");
    }

    #[test]
    fn parse_line_preserves_full_tool_input_for_sim_builds() {
        let call_a = r#"{"type":"tool_use","part":{"type":"tool","tool":"umalord_set_sim_build","state":{"status":"completed","input":{"slot":1,"uma":"Oguri Cap","style":"Pace"},"output":"ok"}}}"#;
        let call_b = r#"{"type":"tool_use","part":{"type":"tool","tool":"umalord_set_sim_build","state":{"status":"completed","input":{"slot":2,"uma":"Gold Ship","style":"End"},"output":"ok"}}}"#;
        let OcEvent::Tool(a) = &parse_line(call_a)[0] else {
            panic!("expected tool event A");
        };
        let OcEvent::Tool(b) = &parse_line(call_b)[0] else {
            panic!("expected tool event B");
        };
        assert_eq!(a.target, "");
        assert_eq!(b.target, "");
        assert_ne!(a.input, b.input);
        assert_eq!(a.input["slot"], 1);
        assert_eq!(b.input["slot"], 2);
    }

    #[test]
    fn live_stderr_error_extracts_and_redacts_fatal_stream_errors() {
        let quota = r#"timestamp=2026-12-19T21:04:32.166Z level=ERROR run=548d63aa message="stream error" providerID=opencode modelID=flint-v1.1-free session.id=ses_1 error.error="AI_APICallError: Free usage limit reached. Free models work in OpenCode (https://opencode.ai); subscribe to OpenCode Go""#;
        let msg = extract_live_stderr_error(quota).expect("quota line is fatal");
        assert!(msg.starts_with("AI_APICallError: Free usage limit reached."));
        assert!(is_free_limit_error(&msg));

        let fake_key = concat!("sk-", "ant-api03-abcdefghijklmnopqrstuvwxyz012345");
        let with_secret = format!(
            r#"timestamp=2026-12-19T21:04:32.166Z level=ERROR message="stream error" error.error="AI_APICallError: invalid api key {fake_key}""#
        );
        let redacted = extract_live_stderr_error(&with_secret).expect("auth line is fatal");
        assert!(!redacted.contains(fake_key));

        let db_err = r#"timestamp=2026-12-19T21:04:32.166Z level=ERROR error.error="Database is not empty and has no session table""#;
        assert!(extract_live_stderr_error(db_err).is_none());

        let info = r#"timestamp=2026-12-19T21:04:32.166Z level=INFO message="cleanup" prune=7.days"#;
        assert!(extract_live_stderr_error(info).is_none());
    }

    #[test]
    fn advisor_config_denies_all_tools_and_clears_instructions_and_mcp() {
        let cfg: Value = serde_json::from_str(&advisor_config()).unwrap();
        let perm = cfg["permission"].as_object().expect("permission map");
        for key in [
            "*",
            "read",
            "glob",
            "grep",
            "list",
            "task",
            "edit",
            "bash",
            "webfetch",
            "websearch",
            "external_directory",
        ] {
            assert_eq!(perm.get(key).and_then(Value::as_str), Some("deny"), "{key}");
        }
        assert_eq!(cfg["instructions"], serde_json::json!([]));
        assert_eq!(cfg["mcp"], serde_json::json!({}));
    }
}
