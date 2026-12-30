//! Ask: an assistant that answers questions about this account and works the app with the tools
//! in `agent/`: it drafts plans, picks decks and skills, runs the race simulator, and saves plans
//! and results once the user approves.
//!
//! Two backends. The Claude API: native WinHTTP over SChannel (see `ai_security`), streamed over
//! SSE in memory — no `curl.exe`, no temporary files, and the key never leaves the process; the UI
//! thread runs the tools (they read and change App state) and a worker thread only does HTTP.
//! OpenCode: `opencode run` with the same tools over MCP (`umayu.exe --mcp`), which writes its
//! approvals, page requests and draft to the bridge folder this tab watches (`agent/bridge.rs`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Margin, RichText, Stroke, vec2};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::App;
use crate::agent::{Approval, Card, Exec, OpenAt, ToolOut, Visual, Wait};
use crate::ask_history::{SavedThread, SavedTurn, SavedTurnEntry, ThreadSummary, TurnEntry};
use crate::ask_watchdog::{
    AskWatchdog, GroundingIssue, LoopKind, TextLoopHit, ToolLoopReason, ToolLoopVerdict,
    WatchdogSignal,
};
use crate::tab_umas::filter_heading;
use crate::theme::{pal, size};
use crate::ui_util::UiExt;
use crate::ui_util::{badge, semibold, truncate};

/// Tool rounds per question: enough for plan → deck → skills → simulations → save.
const MAX_TOOL_ROUNDS: u32 = 30;
/// Wall-clock limit per question.
const QUESTION_LIMIT: Duration = Duration::from_secs(15 * 60);

/// (model id, label, supports server-side refusal fallbacks, supports `thinking.display: "updates"`)
pub const MODELS: [(&str, &str, bool, bool); 3] = [
    ("claude-opus-5-5", "Claude Opus 5.5", true, true),
    ("claude-sonnet-5-5", "Claude Sonnet 5.5", true, true),
    ("claude-haiku-5-5", "Claude Haiku 5.5", false, false),
];
pub const EFFORTS: [&str; 4] = ["low", "medium", "high", "xhigh"];

/// A Claude credential: an API key (`x-api-key`) or an opt-in OAuth token (`Bearer`).
#[derive(Clone)]
pub(crate) enum Auth {
    ApiKey(crate::ai_security::SecretString),
    /// OAuth access token from `ant auth print-credentials --access-token`, when the user
    /// explicitly allowed that fallback.
    Bearer(crate::ai_security::SecretString),
}

impl Auth {
    /// The header kind this credential travels in.
    pub(crate) fn kind(&self) -> crate::ai_security::AuthKind {
        match self {
            Auth::ApiKey(key) => crate::ai_security::AuthKind::ApiKey(key.clone()),
            Auth::Bearer(token) => crate::ai_security::AuthKind::Bearer(token.clone()),
        }
    }
}

/// One line of the chat.
pub(crate) enum Turn {
    User {
        text: String,
        attachments: Vec<crate::ask_media::AttachmentMeta>,
    },
    Assistant(String),
    /// A short progress note the model wrote between tool calls.
    Note(String),
    /// Native or simulated reasoning scratchpad rendered inside a collapsible accordion.
    Thinking {
        text: String,
        simulated: bool,
    },
    Tool(ToolTurn),
    /// A watchdog/recovery banner shown inline in the conversation.
    Notice(WatchNotice),
    /// Verified clickable web search citations displayed beneath an assistant reply.
    Sources(Vec<crate::ai_search::WebSource>),
}

/// A concise watchdog banner attached to the conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum WatchNotice {
    Slow {
        seconds: u64,
    },
    HardStall {
        seconds: u64,
        auto_retrying: bool,
    },
    LoopStopped {
        kind: LoopKind,
    },
    ToolLoopBlocked {
        tool: String,
        repeats: u32,
        reason: ToolLoopReason,
    },
    ToolLoopStopped {
        tool: String,
        repeats: u32,
        reason: ToolLoopReason,
    },
    GroundingWarning {
        issues: Vec<GroundingIssue>,
    },
    ApiError {
        message: String,
    },
}

pub(crate) struct ToolTurn {
    pub icon: String,
    pub label: String,
    pub state: ToolState,
}

pub(crate) enum ToolState {
    Running,
    /// A Write tool waiting for Approve or Deny; with a bridge id when OpenCode's server asked.
    Asking(String, Option<u64>),
    Done(Card),
    Failed(Card),
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Backend {
    /// OpenCode with a free model: no key, no cost.
    OpenCode,
    /// A model on the user's own PC, run through Ollama by OpenCode: nothing goes online.
    Ollama,
    /// The Claude API with the user's key.
    ClaudeApi,
    /// The Google AI (Gemini) API with the user's key.
    GoogleApi,
    /// Command Code Provider API (`api.commandcode.ai/provider/v1`) with the user's key.
    CommandCode,
}

impl Backend {
    /// The value kept in `ask_backend` in settings.json.
    pub fn key(self) -> &'static str {
        match self {
            Backend::OpenCode => "opencode",
            Backend::Ollama => "ollama",
            Backend::ClaudeApi => "claude_api",
            Backend::GoogleApi => "google_api",
            Backend::CommandCode => "commandcode",
        }
    }

    /// The backend a saved `ask_backend` names; anything unknown is the free one.
    pub fn from_key(key: &str) -> Backend {
        match key {
            "ollama" => Backend::Ollama,
            "claude_api" => Backend::ClaudeApi,
            "google_api" => Backend::GoogleApi,
            "commandcode" | "command_code" | "command-code" => Backend::CommandCode,
            _ => Backend::OpenCode,
        }
    }
}

/// The local Ollama server, from Settings → AI assistant.
pub(crate) struct OllamaState {
    /// The native API base, normalized: no trailing `/` and no `/v1`.
    pub base_url: String,
    /// The URL box's text, saved when it loses focus.
    pub url_input: String,
    /// The bare tag, e.g. `qwen3:8b`.
    pub model: String,
    /// The context window to ask for; `0` is the model's own default (Auto).
    pub num_ctx: u32,
    /// What Test & Refresh found.
    pub models: Vec<crate::ask_opencode::OllamaModelInfo>,
    /// The probe Test & Refresh started.
    pub probe_rx: Option<Receiver<crate::ask_opencode::OllamaProbeResult>>,
    /// A capability probe for the model it was started for, so a stale answer is ignored.
    pub caps_rx: Option<(String, Receiver<crate::ask_opencode::OllamaProbeResult>)>,
    pub caps: Option<crate::ask_opencode::OllamaCapabilities>,
    /// The model the last capability probe or refresh was started for.
    pub caps_for: Option<String>,
    /// Why the last probe failed.
    pub error: Option<String>,
    /// A probe has finished once, so "no models" can be told apart from "not tested yet".
    pub probed: bool,
}

impl OllamaState {
    /// Probe the server in the background: its models, and the selected model's capabilities.
    fn refresh(&mut self, ctx: &egui::Context) {
        self.error = None;
        self.probed = false;
        let model = (!self.model.is_empty()).then(|| self.model.clone());
        let wake = ctx.clone();
        self.probe_rx = Some(crate::ask_opencode::probe(
            self.base_url.clone(),
            model,
            move || wake.request_repaint(),
        ));
    }

    /// Learn whether the selected model can call tools and see images, once per model.
    fn probe_caps(&mut self, ctx: &egui::Context) {
        if self.model.is_empty()
            || self.caps_rx.is_some()
            || self.caps_for.as_deref() == Some(self.model.as_str())
        {
            return;
        }
        self.caps_for = Some(self.model.clone());
        let wake = ctx.clone();
        self.caps_rx = Some((
            self.model.clone(),
            crate::ask_opencode::probe(
                self.base_url.clone(),
                Some(self.model.clone()),
                move || wake.request_repaint(),
            ),
        ));
    }

    /// The local model as OpenCode must be told about it.
    fn caller(&self) -> crate::ask_opencode::OllamaUse<'_> {
        crate::ask_opencode::OllamaUse {
            base_url: &self.base_url,
            model: &self.model,
            num_ctx: self.num_ctx,
        }
    }
}

/// Start clearing UmaYu's own OpenCode session database on a background thread, because the run
/// lock may be held by an OpenCode process that is still finishing. `%APPDATA%\UmaYu\opencode\
/// data\opencode` is the only place touched.
pub fn reset_session_db_async(wake: impl Fn() + Send + 'static) -> Receiver<Result<bool, String>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let _ = tx.send(crate::ask_opencode::reset_session_db());
        wake();
    });
    rx
}

pub(crate) struct OcState {
    pub exe: Option<std::path::PathBuf>,
    pub models: Vec<String>,
    pub models_rx: Option<Receiver<Result<Vec<String>, String>>>,
    pub model: String,
    /// OpenCode's session id, so follow-up questions keep the conversation.
    pub session: Option<String>,
    pub rx: Option<Receiver<crate::ask_opencode::OcEvent>>,
    pub child: Arc<Mutex<Option<crate::ask_opencode::OcProcess>>>,
    /// The current answer already has a turn that new text parts append to.
    pub answer_open: bool,
    pub install_rx: Option<Receiver<crate::ask_opencode::InstallEvent>>,
    pub install_progress: u64,
    pub install_error: Option<String>,
    /// The session-database reset running on a background thread, so the frame never waits.
    pub reset_rx: Option<Receiver<Result<bool, String>>>,
    /// The bridge folder: when it was last scanned, the approvals already shown, the draft's
    /// time, and the plans/ files' times when the question started.
    pub scanned: Option<Instant>,
    pub plans_scanned: Option<Instant>,
    pub shown: HashSet<u64>,
    pub draft_seen: Option<SystemTime>,
    pub plans_before: HashMap<PathBuf, SystemTime>,
}

/// One tool call of the current round.
struct Call {
    id: String,
    name: String,
    input: Value,
    /// Index of its card in `turns`.
    turn: usize,
    state: CallState,
}

enum CallState {
    Queued,
    Waiting(Wait),
    /// The card shows the question; Approve or Deny answers it.
    Asking,
    /// The `tool_result` block.
    Ready(Value),
}

/// The response being streamed.
struct Stream {
    rx: Receiver<StreamEvent>,
    /// Aborts the live TLS request when the user clicks Stop or the window closes.
    cancel: crate::ai_security::WinHttpCancelHandle,
    /// Content block index → its turn (text or note).
    turns: HashMap<usize, usize>,
}

/// Handles detached for the shutdown worker: the live HTTP cancel handle and the OpenCode child
/// process. Key buffers are zeroized immediately in [`AskState::begin_ai_shutdown`].
pub(crate) struct AiShutdown {
    cancel: Option<crate::ai_security::WinHttpCancelHandle>,
    child: Option<crate::ask_opencode::OcProcess>,
}

impl AiShutdown {
    pub(crate) fn finish(self) {
        if let Some(cancel) = self.cancel {
            cancel.cancel();
        }
        if let Some(mut child) = self.child {
            child.terminate_and_wait();
        }
    }
}

/// Temporary reveal duration for password-masked API keys and passphrases.
pub(crate) const SECRET_REVEAL_TTL: Duration = Duration::from_secs(15);

/// All secret text-edit widget ids whose egui undo buffers must be cleared on save/lock/close.
pub(crate) const SECRET_INPUT_IDS: [&str; 9] = [
    "claude_api_key_input",
    "google_api_key_input",
    "commandcode_api_key_input",
    "serpapi_api_key_input",
    "umamoe_api_key_input",
    "vault_current_pass",
    "vault_new_pass",
    "vault_confirm_pass",
    "vault_unlock_pass",
];

/// Clears the egui undo/redo buffer of a secret `TextEdit` so `Ctrl+Z` cannot resurrect cleared keys.
pub(crate) fn clear_text_edit_undoer(ctx: &egui::Context, id: &str) {
    let widget_id = egui::Id::unique(id);
    if let Some(mut state) = egui::text_edit::TextEditState::load(ctx, widget_id) {
        state.clear_undoer();
        state.store(ctx, widget_id);
    }
}

/// Completion outcome of a background vault passphrase KDF operation.
pub(crate) enum VaultOpDone {
    Unlocked,
    PassphraseSet,
    PassphraseRemoved,
}

/// UI state for the encrypted `vault.dat` Master Passphrase card and lock/unlock prompts.
#[derive(Default)]
pub(crate) struct VaultUiState {
    pub current_pass: String,
    pub current_revealed: bool,
    pub current_revealed_until: Option<Instant>,
    pub new_pass: String,
    pub new_revealed: bool,
    pub new_revealed_until: Option<Instant>,
    pub confirm_pass: String,
    pub confirm_revealed: bool,
    pub confirm_revealed_until: Option<Instant>,
    pub unlock_pass: String,
    pub unlock_revealed: bool,
    pub unlock_revealed_until: Option<Instant>,
    pub op_rx: Option<Receiver<Result<VaultOpDone, String>>>,
    pub status_note: Option<(String, bool)>,
    pub info_cache: Option<(crate::ai_security::VaultSecurityInfo, Instant)>,
}

impl VaultUiState {
    pub fn wipe_drafts(&mut self) {
        crate::ai_security::SecretString::zeroize_string(&mut self.current_pass);
        crate::ai_security::SecretString::zeroize_string(&mut self.new_pass);
        crate::ai_security::SecretString::zeroize_string(&mut self.confirm_pass);
        crate::ai_security::SecretString::zeroize_string(&mut self.unlock_pass);
        self.current_revealed = false;
        self.current_revealed_until = None;
        self.new_revealed = false;
        self.new_revealed_until = None;
        self.confirm_revealed = false;
        self.confirm_revealed_until = None;
        self.unlock_revealed = false;
        self.unlock_revealed_until = None;
    }

    pub fn security_info(&mut self) -> crate::ai_security::VaultSecurityInfo {
        if let Some((info, at)) = self.info_cache
            && at.elapsed() < Duration::from_secs(1)
        {
            return info;
        }
        let info = crate::ai_security::vault_security_info().unwrap_or(
            crate::ai_security::VaultSecurityInfo {
                protection: crate::ai_security::VaultProtectionMode::DpapiEntropy,
                locked: false,
                exists: false,
            },
        );
        self.info_cache = Some((info, Instant::now()));
        info
    }

    pub fn invalidate_info(&mut self) {
        self.info_cache = None;
    }
}

impl Drop for VaultUiState {
    fn drop(&mut self) {
        self.wipe_drafts();
    }
}

/// The Google AI (Gemini) key, model and verification state, from Settings → AI assistant.
pub(crate) struct GoogleState {
    /// The selected Gemini model ID.
    pub model: String,
    /// The key box's text, saved to the vault when the user clicks Save.
    pub key_input: String,
    /// The key from the encrypted vault, sealed in RAM via `CryptProtectMemory`.
    pub saved_key: Option<crate::ai_security::SealedSecret>,
    /// Where the key in use came from, for the Settings badge.
    pub key_source: crate::ai_security::KeySource,
    /// Why the vault refused a key, when it did.
    pub key_error: Option<String>,
    /// The `Verify key & TLS` job in flight.
    pub verify_rx: Option<Receiver<crate::ai_security::GoogleVerify>>,
    /// The last `Verify key & TLS` result, shown under its button in Settings.
    pub verify_note: Option<(String, bool)>,
    /// What TLS the last request negotiated.
    pub last_tls: Option<crate::ai_security::TlsInfo>,
    /// Every model the last successful Verify listed, with its live details.
    pub discovered_models: Vec<crate::ai_security::DiscoveredGoogleModel>,
    /// Whether a Verify has succeeded, so live availability can be shown.
    pub models_verified: bool,
    /// Settings model directory: search text.
    pub model_filter: String,
    /// Settings model directory: lifecycle chip (`0` all, `1` active, `2` preview, `3`
    /// deprecated, `4` retired, `5` specialized).
    pub model_status: usize,
    /// Temporary reveal toggle for the password-masked API key input (never persisted).
    pub key_revealed: bool,
    /// Deadline after which `key_revealed` automatically re-masks.
    pub key_revealed_until: Option<Instant>,
    /// Inline feedback shown directly beneath Save in Settings `(message, is_error)`.
    pub save_feedback: Option<(String, bool)>,
}

/// Optional third-party SerpAPI key state (Settings → AI assistant → Web Search).
pub(crate) struct SerpApiState {
    pub key_input: String,
    pub key_revealed: bool,
    pub key_revealed_until: Option<Instant>,
    pub saved_key: Option<crate::ai_security::SealedSecret>,
    pub key_source: crate::ai_security::KeySource,
    pub key_error: Option<String>,
    pub save_feedback: Option<(String, bool)>,
    pub verify_rx: Option<Receiver<crate::ai_security::SerpApiVerify>>,
    pub verify_note: Option<(String, bool)>,
    pub last_tls: Option<crate::ai_security::TlsInfo>,
}

/// Command Code Provider API key, model catalog and verification state.
pub(crate) struct CommandCodeState {
    pub model: String,
    pub model_input: String,
    pub key_input: String,
    pub saved_key: Option<crate::ai_security::SealedSecret>,
    pub key_source: crate::ai_security::KeySource,
    pub key_error: Option<String>,
    pub key_revealed: bool,
    pub key_revealed_until: Option<Instant>,
    pub save_feedback: Option<(String, bool)>,
    pub discovered_models: Vec<crate::ai_security::CommandCodeModelInfo>,
    pub models_verified: bool,
    pub verify_rx: Option<Receiver<crate::ai_security::CommandCodeVerify>>,
    pub verify_note: Option<(String, bool)>,
    pub last_tls: Option<crate::ai_security::TlsInfo>,
}

impl CommandCodeState {
    pub fn supported_endpoints_for(&self, model: &str) -> Vec<String> {
        self.discovered_models
            .iter()
            .find(|m| m.id == model)
            .map(|m| m.supported_endpoints.clone())
            .unwrap_or_default()
    }

    pub fn model_label(&self) -> String {
        self.discovered_models
            .iter()
            .find(|m| m.id == self.model)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| self.model.clone())
    }
}

pub(crate) struct AskState {
    pub backend: Backend,
    pub oc: OcState,
    pub ollama: OllamaState,
    pub google: GoogleState,
    pub commandcode: CommandCodeState,
    pub vault_ui: VaultUiState,
    /// Full API transcript, append-only (thinking blocks stay valid).
    messages: Vec<Value>,
    pub(crate) turns: Vec<TurnEntry>,
    pub(crate) input: String,
    stream: Option<Stream>,
    calls: Vec<Call>,
    rounds: u32,
    started: Option<Instant>,
    /// The system prompt, fixed for the conversation: thinking blocks are tied to it.
    system: Option<String>,
    pub(crate) model: usize,
    pub(crate) effort: usize,
    key_input: String,
    key_revealed: bool,
    key_revealed_until: Option<Instant>,
    key_save_feedback: Option<(String, bool)>,
    remember: bool,
    /// The key from the encrypted vault, sealed in RAM via `CryptProtectMemory`.
    saved_key: Option<crate::ai_security::SealedSecret>,
    /// Where the key in use came from, for the Settings badge.
    pub key_source: crate::ai_security::KeySource,
    /// Why the vault refused a key, when it did: shown rather than swallowed.
    pub key_error: Option<String>,
    /// What TLS the last request negotiated.
    pub last_tls: Option<crate::ai_security::TlsInfo>,
    /// The `Verify key & TLS` job in flight.
    pub verify_rx: Option<
        Receiver<
            Result<(crate::ai_security::TlsInfo, String), (crate::ai_security::TlsInfo, String)>,
        >,
    >,
    /// The last `Verify key & TLS` result, shown under its button in Settings.
    pub verify_note: Option<(String, bool)>,
    pub(crate) status: Option<(String, bool)>,
    pub(crate) tokens_in: u64,
    pub(crate) tokens_out: u64,
    pub(crate) cache_read: u64,
    /// Gemini `thoughtSignature` values per tool-call id, echoed on the next request.
    gemini_signatures: HashMap<String, String>,
    pub(crate) activity: Vec<String>,
    /// Approve (true) or Deny clicked on the card at this turn.
    answer: Option<(usize, bool)>,
    /// Settings → AI assistant: Write tools that may run without asking.
    pub auto_save: bool,
    pub auto_log: bool,
    /// `UMALORD_APPROVE=ask`: take the screenshot when an approval card shows.
    pub shot_on_approval: bool,
    /// Per-question stall, repetition, tool-loop and grounding guardrails.
    pub(crate) watchdog: AskWatchdog,
    /// The last user question, so a stalled or loop-stopped turn can be retried.
    last_question: Option<String>,
    /// Files queued for the next message, and the background picker loading more.
    pub attachments: Vec<crate::ask_media::Attachment>,
    pub(crate) attach_rx: Option<Receiver<Result<Vec<crate::ask_media::Attachment>, String>>>,
    /// A localized warning shown above the composer when a file is rejected.
    pub attach_error: Option<String>,
    /// The last question's attachment paths, so an OpenCode retry resends them.
    last_files: Vec<PathBuf>,
    /// The saved thread this conversation belongs to, once it has been saved once.
    pub(crate) history_id: Option<String>,
    history_created_at: u64,
    pub(crate) history_title: Option<String>,
    pub(crate) history_filter: String,
    history_clear_confirm: bool,
    /// Stable message id of the currently displayed error status, when it has one.
    pub(crate) status_id: Option<String>,
    /// Last observed `(message, is_error)` status, so distinct errors get one log entry / id each.
    last_status: Option<(String, bool)>,
    /// Turn ids already written to the opt-in local chat log for this conversation.
    logged_turn_ids: HashSet<String>,
    /// Inline confirmation state for "Clear all chat logs".
    pub(crate) chat_log_clear_confirm: bool,
    /// Inline confirmation state for "Rotate log integrity key & clear old logs".
    pub(crate) chat_log_rotate_confirm: bool,
    /// What a bug report export includes for the active conversation.
    pub(crate) chat_log_export_mode: crate::ask_log::ChatLogExportMode,
    /// Cached local chat log statistics (files, bytes) and when they were last read.
    pub(crate) chat_log_stats: (usize, u64),
    pub(crate) chat_log_stats_at: Option<Instant>,
    /// Beta AI Chat UI (Prompt Bond–inspired): toggle, motion preference and rail/page state.
    pub(crate) beta_ui: bool,
    pub(crate) beta_motion: bool,
    pub(crate) beta_sidebar_open: bool,
    pub(crate) beta_sidebar_auto_collapsed: bool,
    pub(crate) beta_earlier_expanded: bool,
    /// Whether the first-time Beta AI Chat notice has been dismissed.
    pub(crate) beta_notice_seen: bool,
    /// Settings → AI assistant: show 3 clickable follow-up prompts after each completed reply.
    pub(crate) followups_enabled: bool,
    /// Follow-up suggestions attached to the latest completed assistant turn.
    pub(crate) followups: Vec<String>,
    /// In-flight Tier 2a background suggestion request, tagged with `followups_gen`.
    pub(crate) followups_rx: Option<(u64, Receiver<Vec<String>>)>,
    /// Monotonic generation counter to discard stale background follow-up responses.
    followups_gen: u64,
    /// Settings → AI assistant: unified Thinking & Reasoning configuration.
    pub(crate) thinking: crate::ai_thinking::ThinkingConfig,
    /// Incremental `<think>...</think>` parser active during the current reply stream.
    think_parser: crate::ai_thinking::ThinkStreamParser,
    /// Turn index of the active `Turn::Thinking` block receiving streamed chunks.
    stream_thinking_turn: Option<usize>,
    /// Turn IDs whose collapsible thought-process panel is currently expanded.
    pub(crate) thinking_expanded: HashSet<String>,
    /// Settings → AI assistant: hybrid local + online Web Search preferences.
    pub(crate) search: crate::ai_search::SearchConfig,
    /// DPAPI-vaulted SerpAPI key state for opt-in non-native web search.
    pub(crate) serpapi: SerpApiState,
    /// Deduplicated sources gathered during the active turn (merged into `Turn::Sources`).
    pub(crate) pending_turn_sources: Vec<crate::ai_search::WebSource>,
    /// Rollback marker `(messages_len_before, last_user_blocks_before)` for the active cloud turn.
    pending_user_rollback: Option<(usize, usize)>,
    /// Scrubbed cloud content blocks for the active question so `↻ Retry` works after rollback.
    last_cloud_blocks: Option<Vec<Value>>,
}

/// The OpenCode assistant's draft, as its card in the chat.
const DRAFT_CARD: &str = "The assistant's working plan";

/// Example questions shown on an empty chat.
pub(crate) const SUGGESTIONS: [&str; 4] = [
    "Plan the next Champions Meeting for my best Pace uma and simulate it.",
    "Build me a Speed-heavy deck from my MLB SSRs for a Medium Turf race.",
    "Which of my support cards give a hint for a corner recovery skill?",
    "Which of my umas should I raise to Potential 5 first, and why?",
];

/// The in-app Ollama guide's model suggestions: graphics memory, then what to pull. Guide text,
/// not logic: the server's own models are discovered at runtime.
const OLLAMA_GUIDE_MODELS: [(&str, &str); 3] = [
    ("8 GB", "qwen3:8b"),
    ("12–16 GB", "qwen3:14b or gpt-oss:20b"),
    ("24 GB+", "qwen3:32b"),
];

impl Drop for AskState {
    fn drop(&mut self) {
        crate::ai_security::SecretString::zeroize_string(&mut self.key_input);
        crate::ai_security::SecretString::zeroize_string(&mut self.google.key_input);
        crate::ai_security::SecretString::zeroize_string(&mut self.commandcode.key_input);
        crate::ai_security::SecretString::zeroize_string(&mut self.serpapi.key_input);
        self.vault_ui.wipe_drafts();
    }
}

impl AskState {
    pub fn new(root: Option<&Path>) -> Self {
        // Migrate any legacy plaintext/CredMan key into encrypted `vault.dat` before loading.
        let stored = crate::ai_security::startup_key();
        let saved_key = stored
            .key
            .and_then(|k| crate::ai_security::SealedSecret::new(&k).ok());
        let key_source = stored.source;
        let exe = crate::ask_opencode::find_exe(root);
        let saved = |k: &str| crate::settings::get(k).and_then(|v| v.as_str().map(str::to_string));
        let flag = |k: &str| {
            !cfg!(test)
                && crate::settings::get(k)
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
        };
        let backend = Backend::from_key(&saved("ask_backend").unwrap_or_default());
        let ollama_base_url =
            crate::ask_opencode::normalize_base_url(&saved("ollama_base_url").unwrap_or_default());
        let ollama_saved_model = saved("ollama_model").unwrap_or_default();
        let ollama_model = crate::ask_opencode::ollama_tag(&ollama_saved_model).to_string();
        let ollama_num_ctx = crate::settings::get("ollama_num_ctx")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(crate::ask_opencode::OLLAMA_DEFAULT_NUM_CTX);
        let (google_saved, google_key_source, google_key_error) =
            match crate::ai_security::load_google_key() {
                Ok(Some(key)) if !key.is_empty() => match crate::ai_security::SealedSecret::new(&key) {
                    Ok(sealed) => (Some(sealed), crate::ai_security::KeySource::Vault, None),
                    Err(e) => (None, crate::ai_security::KeySource::Vault, Some(e)),
                },
                Ok(_) => (None, crate::ai_security::KeySource::None, None),
                Err(e) => (None, crate::ai_security::KeySource::None, Some(e)),
            };
        let (cc_saved, cc_key_source, cc_key_error) =
            match crate::ai_security::load_commandcode_key() {
                Ok(Some(key)) if !key.is_empty() => match crate::ai_security::SealedSecret::new(&key) {
                    Ok(sealed) => (Some(sealed), crate::ai_security::KeySource::Vault, None),
                    Err(e) => (None, crate::ai_security::KeySource::Vault, Some(e)),
                },
                Ok(_) if crate::ai_security::commandcode_env_key().is_some() => {
                    (None, crate::ai_security::KeySource::Environment, None)
                }
                Ok(_) => (None, crate::ai_security::KeySource::None, None),
                Err(e) => (None, crate::ai_security::KeySource::None, Some(e)),
            };
        let commandcode_model = saved("commandcode_model")
            .and_then(|m| crate::ask_commandcode::sanitize_model(&m).ok())
            .unwrap_or_else(|| crate::ask_commandcode::DEFAULT_MODEL.to_string());
        let (serpapi_saved, serpapi_key_source, serpapi_key_error) =
            match crate::ai_security::load_serpapi_key() {
                Ok(Some(key)) if !key.is_empty() => match crate::ai_security::SealedSecret::new(&key) {
                    Ok(sealed) => (Some(sealed), crate::ai_security::KeySource::Vault, None),
                    Err(e) => (None, crate::ai_security::KeySource::Vault, Some(e)),
                },
                Ok(_) if crate::ai_security::serpapi_env_key().is_some() => {
                    (None, crate::ai_security::KeySource::Environment, None)
                }
                Ok(_) => (None, crate::ai_security::KeySource::None, None),
                Err(e) => (None, crate::ai_security::KeySource::None, Some(e)),
            };
        let google_model = saved("google_model")
            .and_then(|m| crate::ask_gemini::sanitize_model(&m).ok())
            .unwrap_or_else(|| crate::ask_gemini::DEFAULT_MODEL.to_string());
        Self {
            backend,
            vault_ui: VaultUiState::default(),
            ollama: OllamaState {
                url_input: ollama_base_url.clone(),
                base_url: ollama_base_url,
                model: ollama_model,
                num_ctx: ollama_num_ctx,
                models: Vec::new(),
                probe_rx: None,
                caps_rx: None,
                caps: None,
                caps_for: None,
                error: None,
                probed: false,
            },
            google: GoogleState {
                model: google_model,
                key_input: String::new(),
                saved_key: google_saved,
                key_source: google_key_source,
                key_error: google_key_error,
                verify_rx: None,
                verify_note: None,
                last_tls: None,
                discovered_models: Vec::new(),
                models_verified: false,
                model_filter: String::new(),
                model_status: 0,
                key_revealed: false,
                key_revealed_until: None,
                save_feedback: None,
            },
            commandcode: CommandCodeState {
                model_input: commandcode_model.clone(),
                model: commandcode_model,
                key_input: String::new(),
                saved_key: cc_saved,
                key_source: cc_key_source,
                key_error: cc_key_error,
                key_revealed: false,
                key_revealed_until: None,
                save_feedback: None,
                discovered_models: Vec::new(),
                models_verified: false,
                verify_rx: None,
                verify_note: None,
                last_tls: None,
            },
            oc: OcState {
                exe,
                models: Vec::new(),
                models_rx: None,
                model: saved("opencode_model")
                    .unwrap_or_else(|| crate::ask_opencode::DEFAULT_MODEL.to_string()),
                session: None,
                rx: None,
                child: Default::default(),
                answer_open: false,
                install_rx: None,
                install_progress: 0,
                install_error: None,
                reset_rx: None,
                scanned: None,
                plans_scanned: None,
                shown: HashSet::new(),
                draft_seen: None,
                plans_before: HashMap::new(),
            },
            messages: Vec::new(),
            turns: Vec::new(),
            input: String::new(),
            stream: None,
            calls: Vec::new(),
            rounds: 0,
            started: None,
            system: None,
            model: 0,
            effort: 1,
            key_input: String::new(),
            key_revealed: false,
            key_revealed_until: None,
            key_save_feedback: None,
            remember: false,
            saved_key,
            key_source,
            key_error: stored.error,
            last_tls: None,
            verify_rx: None,
            verify_note: None,
            status: None,
            tokens_in: 0,
            tokens_out: 0,
            cache_read: 0,
            gemini_signatures: HashMap::new(),
            activity: Vec::new(),
            answer: None,
            // UMALORD_APPROVE=1 allows plan saves and result logs without asking (unattended runs).
            auto_save: flag("agent_auto_save_plan")
                || std::env::var("UMALORD_APPROVE").is_ok_and(|v| v == "1"),
            auto_log: flag("agent_auto_log_result")
                || std::env::var("UMALORD_APPROVE").is_ok_and(|v| v == "1"),
            shot_on_approval: std::env::var("UMALORD_APPROVE").is_ok_and(|v| v == "ask"),
            watchdog: AskWatchdog::new(),
            last_question: None,
            attachments: Vec::new(),
            attach_rx: None,
            attach_error: None,
            last_files: Vec::new(),
            history_id: None,
            history_created_at: 0,
            history_title: None,
            history_filter: String::new(),
            history_clear_confirm: false,
            status_id: None,
            last_status: None,
            logged_turn_ids: HashSet::new(),
            chat_log_clear_confirm: false,
            chat_log_rotate_confirm: false,
            chat_log_export_mode: crate::ask_log::ChatLogExportMode::IdsAndErrorsOnly,
            chat_log_stats: (0, 0),
            chat_log_stats_at: None,
            beta_ui: crate::settings::get("ask_beta_ui")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            beta_motion: cfg!(test)
                || crate::settings::get("ask_beta_motion")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            beta_sidebar_open: true,
            beta_sidebar_auto_collapsed: false,
            beta_earlier_expanded: false,
            beta_notice_seen: cfg!(test)
                || crate::settings::get("ask_beta_notice_seen")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            followups_enabled: crate::settings::get("ask_followups_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            followups: Vec::new(),
            followups_rx: None,
            followups_gen: 0,
            thinking: crate::ai_thinking::ThinkingConfig::load(),
            think_parser: crate::ai_thinking::ThinkStreamParser::new(),
            stream_thinking_turn: None,
            thinking_expanded: HashSet::new(),
            search: crate::ai_search::SearchConfig::load(),
            serpapi: SerpApiState {
                key_input: String::new(),
                key_revealed: false,
                key_revealed_until: None,
                saved_key: serpapi_saved,
                key_source: serpapi_key_source,
                key_error: serpapi_key_error,
                save_feedback: None,
                verify_rx: None,
                verify_note: None,
                last_tls: None,
            },
            pending_turn_sources: Vec::new(),
            pending_user_rollback: None,
            last_cloud_blocks: None,
        }
    }

    /// A blank state for the startup splash screen, replaced by the loaded state when boot
    /// finishes. It touches no vault, vault key, executable or disk index.
    pub(crate) fn placeholder() -> Self {
        Self {
            backend: Backend::OpenCode,
            ollama: OllamaState {
                url_input: String::new(),
                base_url: String::new(),
                model: String::new(),
                num_ctx: crate::ask_opencode::OLLAMA_DEFAULT_NUM_CTX,
                models: Vec::new(),
                probe_rx: None,
                caps_rx: None,
                caps: None,
                caps_for: None,
                error: None,
                probed: false,
            },
            google: GoogleState {
                model: String::new(),
                key_input: String::new(),
                saved_key: None,
                key_source: crate::ai_security::KeySource::None,
                key_error: None,
                verify_rx: None,
                verify_note: None,
                last_tls: None,
                discovered_models: Vec::new(),
                models_verified: false,
                model_filter: String::new(),
                model_status: 0,
                key_revealed: false,
                key_revealed_until: None,
                save_feedback: None,
            },
            commandcode: CommandCodeState {
                model: String::new(),
                model_input: String::new(),
                key_input: String::new(),
                saved_key: None,
                key_source: crate::ai_security::KeySource::None,
                key_error: None,
                key_revealed: false,
                key_revealed_until: None,
                save_feedback: None,
                discovered_models: Vec::new(),
                models_verified: false,
                verify_rx: None,
                verify_note: None,
                last_tls: None,
            },
            serpapi: SerpApiState {
                key_input: String::new(),
                key_revealed: false,
                key_revealed_until: None,
                saved_key: None,
                key_source: crate::ai_security::KeySource::None,
                key_error: None,
                save_feedback: None,
                verify_rx: None,
                verify_note: None,
                last_tls: None,
            },
            vault_ui: VaultUiState::default(),
            search: crate::ai_search::SearchConfig::default(),
            pending_turn_sources: Vec::new(),
            pending_user_rollback: None,
            last_cloud_blocks: None,
            oc: OcState {
                exe: None,
                models: Vec::new(),
                models_rx: None,
                model: String::new(),
                session: None,
                rx: None,
                child: Default::default(),
                answer_open: false,
                install_rx: None,
                install_progress: 0,
                install_error: None,
                reset_rx: None,
                scanned: None,
                plans_scanned: None,
                shown: HashSet::new(),
                draft_seen: None,
                plans_before: HashMap::new(),
            },
            messages: Vec::new(),
            turns: Vec::new(),
            input: String::new(),
            stream: None,
            calls: Vec::new(),
            rounds: 0,
            started: None,
            system: None,
            model: 0,
            effort: 1,
            key_input: String::new(),
            key_revealed: false,
            key_revealed_until: None,
            key_save_feedback: None,
            remember: false,
            saved_key: None,
            key_source: crate::ai_security::KeySource::None,
            key_error: None,
            last_tls: None,
            verify_rx: None,
            verify_note: None,
            status: None,
            tokens_in: 0,
            tokens_out: 0,
            cache_read: 0,
            gemini_signatures: HashMap::new(),
            activity: Vec::new(),
            answer: None,
            auto_save: false,
            auto_log: false,
            shot_on_approval: false,
            watchdog: AskWatchdog::new(),
            last_question: None,
            attachments: Vec::new(),
            attach_rx: None,
            attach_error: None,
            last_files: Vec::new(),
            history_id: None,
            history_created_at: 0,
            history_title: None,
            history_filter: String::new(),
            history_clear_confirm: false,
            status_id: None,
            last_status: None,
            logged_turn_ids: HashSet::new(),
            chat_log_clear_confirm: false,
            chat_log_rotate_confirm: false,
            chat_log_export_mode: crate::ask_log::ChatLogExportMode::IdsAndErrorsOnly,
            chat_log_stats: (0, 0),
            chat_log_stats_at: None,
            beta_ui: true,
            beta_motion: true,
            beta_sidebar_open: true,
            beta_sidebar_auto_collapsed: false,
            beta_earlier_expanded: false,
            beta_notice_seen: true,
            followups_enabled: true,
            followups: Vec::new(),
            followups_rx: None,
            followups_gen: 0,
            thinking: crate::ai_thinking::ThinkingConfig::default(),
            think_parser: crate::ai_thinking::ThinkStreamParser::new(),
            stream_thinking_turn: None,
            thinking_expanded: HashSet::new(),
        }
    }

    /// The Claude credential this tab would use right now: environment key, typed box, vault key,
    /// or the opt-in `ant` CLI Bearer fallback. Shared with the background advisors.
    pub(crate) fn claude_auth(&self) -> Option<Auth> {
        if let Ok(k) = std::env::var("ANTHROPIC_API_KEY")
            && !k.trim().is_empty()
        {
            return Some(Auth::ApiKey(crate::ai_security::SecretString::new(
                k.trim(),
            )));
        }
        if let Ok(key) = crate::ai_security::validate_claude_api_key_input(&self.key_input) {
            return Some(Auth::ApiKey(key));
        }
        if let Some(k) = &self.saved_key
            && let Ok(unsealed) = k.unseal()
        {
            return Some(Auth::ApiKey(unsealed));
        }
        // Shelling out to another program is opt-in: not something this layer does behind the
        // user's back.
        if crate::ai_security::allow_ant_cli() {
            return ant_token().map(|t| Auth::Bearer(crate::ai_security::SecretString::new(t)));
        }
        None
    }

    /// The Google AI key this tab would use right now, without touching the transcript.
    fn google_auth(&self) -> Option<crate::ai_security::SecretString> {
        if let Ok(key) = crate::ai_security::validate_google_api_key_input(&self.google.key_input) {
            return Some(key);
        }
        self.google.saved_key.as_ref().and_then(|k| k.unseal().ok())
    }

    /// The Command Code API key this tab would use right now, without touching the transcript.
    fn commandcode_auth(&self) -> Option<crate::ai_security::SecretString> {
        if let Ok(key) =
            crate::ai_security::validate_commandcode_api_key_input(&self.commandcode.key_input)
        {
            return Some(key);
        }
        self.commandcode
            .saved_key
            .as_ref()
            .and_then(|k| k.unseal().ok())
            .or_else(crate::ai_security::commandcode_env_key)
    }

    /// The Command Code API key for background advisors, including env-key fallback.
    pub(crate) fn commandcode_key(&self) -> Option<crate::ai_security::SecretString> {
        self.commandcode_auth()
    }

    /// Reloads all cached RAM-sealed API keys from `vault.dat` after unlocking.
    pub(crate) fn reload_vault_keys(&mut self) {
        self.vault_ui.invalidate_info();
        match crate::ai_security::load_key() {
            Ok(Some(key)) if !key.is_empty() => {
                self.saved_key = crate::ai_security::SealedSecret::new(&key).ok();
                self.key_source = crate::ai_security::KeySource::Vault;
                self.key_error = None;
            }
            Ok(_) => {
                self.saved_key = None;
                self.key_source = crate::ai_security::KeySource::None;
                self.key_error = None;
            }
            Err(e) => {
                self.saved_key = None;
                self.key_source = crate::ai_security::KeySource::None;
                self.key_error = Some(e);
            }
        }
        match crate::ai_security::load_google_key() {
            Ok(Some(key)) if !key.is_empty() => {
                self.google.saved_key = crate::ai_security::SealedSecret::new(&key).ok();
                self.google.key_source = crate::ai_security::KeySource::Vault;
                self.google.key_error = None;
            }
            Ok(_) => {
                self.google.saved_key = None;
                self.google.key_source = crate::ai_security::KeySource::None;
                self.google.key_error = None;
            }
            Err(e) => {
                self.google.saved_key = None;
                self.google.key_source = crate::ai_security::KeySource::None;
                self.google.key_error = Some(e);
            }
        }
        match crate::ai_security::load_commandcode_key() {
            Ok(Some(key)) if !key.is_empty() => {
                self.commandcode.saved_key = crate::ai_security::SealedSecret::new(&key).ok();
                self.commandcode.key_source = crate::ai_security::KeySource::Vault;
                self.commandcode.key_error = None;
            }
            Ok(_) if crate::ai_security::commandcode_env_key().is_some() => {
                self.commandcode.saved_key = None;
                self.commandcode.key_source = crate::ai_security::KeySource::Environment;
                self.commandcode.key_error = None;
            }
            Ok(_) => {
                self.commandcode.saved_key = None;
                self.commandcode.key_source = crate::ai_security::KeySource::None;
                self.commandcode.key_error = None;
            }
            Err(e) => {
                self.commandcode.saved_key = None;
                self.commandcode.key_source = crate::ai_security::KeySource::None;
                self.commandcode.key_error = Some(e);
            }
        }
        match crate::ai_security::load_serpapi_key() {
            Ok(Some(key)) if !key.is_empty() => {
                self.serpapi.saved_key = crate::ai_security::SealedSecret::new(&key).ok();
                self.serpapi.key_source = crate::ai_security::KeySource::Vault;
                self.serpapi.key_error = None;
            }
            Ok(_) if crate::ai_security::serpapi_env_key().is_some() => {
                self.serpapi.saved_key = None;
                self.serpapi.key_source = crate::ai_security::KeySource::Environment;
                self.serpapi.key_error = None;
            }
            Ok(_) => {
                self.serpapi.saved_key = None;
                self.serpapi.key_source = crate::ai_security::KeySource::None;
                self.serpapi.key_error = None;
            }
            Err(e) => {
                self.serpapi.saved_key = None;
                self.serpapi.key_source = crate::ai_security::KeySource::None;
                self.serpapi.key_error = Some(e);
            }
        }
    }

    /// The Google Gemini key for background advisors, including env-key fallbacks.
    pub(crate) fn google_key(&self) -> Option<crate::ai_security::SecretString> {
        for name in ["GOOGLE_API_KEY", "GEMINI_API_KEY"] {
            if let Ok(k) = std::env::var(name) {
                let trimmed = k.trim();
                if !trimmed.is_empty() {
                    return Some(
                        crate::ai_security::validate_google_api_key_input(trimmed)
                            .unwrap_or_else(|_| {
                                crate::ai_security::SecretString::new(trimmed)
                            }),
                    );
                }
            }
        }
        self.google_auth()
    }

    /// The active Claude model id, for background advisors.
    pub(crate) fn claude_model_id(&self) -> &'static str {
        MODELS[self.model].0
    }

    /// The Ollama context window setting (`0` = Auto), for background advisors.
    pub(crate) fn ollama_num_ctx(&self) -> u32 {
        self.ollama.num_ctx
    }

    /// The key's masked fingerprint for the vault badge: `sk-ant-…a9f2`.
    pub fn key_hint(&self) -> Option<String> {
        self.saved_key.as_ref().map(|k| k.masked_hint())
    }

    /// What the Ollama backend can honestly claim about privacy right now, and whether the model
    /// still runs on this machine.
    pub(crate) fn ollama_privacy(&self) -> (String, bool) {
        // The shape check alone decides where the server is; `allow_remote` decides whether it may
        // be used, not whether it is remote. A blocked address must never read as "local".
        let local = crate::ask_opencode::validate_ollama_url(&self.ollama.base_url, true)
            .map_or(false, |(_, local)| local);
        if local {
            return (
                t!("🔒 Local: the model runs on this PC and nothing is sent online.").to_string(),
                true,
            );
        }
        let allow_remote = crate::ai_security::ollama_allow_remote();
        if !allow_remote {
            (
                tf!(
                    "🌐 Remote Ollama at {} is blocked until you allow it in Settings → AI assistant.",
                    self.ollama.base_url
                ),
                false,
            )
        } else if self.ollama.base_url.starts_with("https://") {
            (
                tf!(
                    "🌐 Remote Ollama (HTTPS): {} — your prompts leave this PC.",
                    self.ollama.base_url
                ),
                false,
            )
        } else {
            (
                tf!(
                    "🌐 LAN / remote Ollama over HTTP: {} — unencrypted, and your prompts leave this PC.",
                    self.ollama.base_url
                ),
                false,
            )
        }
    }

    /// One line naming what protects the active backend right now, and whether every switch is on.
    pub(crate) fn security_posture(&self) -> (String, bool) {
        let redaction = if crate::ai_security::redact_cloud_secrets() {
            t!("secret redaction ON")
        } else {
            t!("secret redaction OFF")
        };
        match self.backend {
            Backend::ClaudeApi => {
                let storage = if self.saved_key.is_some()
                    || self.key_source != crate::ai_security::KeySource::None
                {
                    t!("DPAPI Credential Vault")
                } else {
                    t!("key in RAM only")
                };
                let tls = self
                    .last_tls
                    .as_ref()
                    .map(|t| t.protocol.clone())
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| "WinHTTP TLS 1.3/1.2".to_string());
                (
                    tf!("{} · {} · zero temp files · {}", storage, tls, redaction),
                    crate::ai_security::redact_cloud_secrets(),
                )
            }
            Backend::Ollama => {
                let (_, local) = self.ollama_privacy();
                if local {
                    (t!("Loopback-only local isolation").to_string(), true)
                } else {
                    (tf!("Remote Ollama server · {}", redaction), false)
                }
            }
            Backend::OpenCode => (
                tf!(
                    "Read-only sandbox · env keys scrubbed · signed MCP bridge · {}",
                    redaction
                ),
                crate::ai_security::redact_cloud_secrets(),
            ),
            Backend::GoogleApi => {
                let storage = if self.google.saved_key.is_some()
                    || self.google.key_source != crate::ai_security::KeySource::None
                {
                    t!("DPAPI Credential Vault")
                } else {
                    t!("key in RAM only")
                };
                let tls = self
                    .google
                    .last_tls
                    .as_ref()
                    .map(|t| t.protocol.clone())
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| "WinHTTP TLS 1.3/1.2".to_string());
                (
                    tf!("{} · {} · zero temp files · {}", storage, tls, redaction),
                    crate::ai_security::redact_cloud_secrets(),
                )
            }
            Backend::CommandCode => {
                let storage = if self.commandcode.saved_key.is_some()
                    || self.commandcode.key_source != crate::ai_security::KeySource::None
                {
                    t!("DPAPI Credential Vault")
                } else {
                    t!("key in RAM only")
                };
                let tls = self
                    .commandcode
                    .last_tls
                    .as_ref()
                    .map(|t| t.protocol.clone())
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| "WinHTTP TLS 1.3/1.2".to_string());
                (
                    tf!("{} · {} · zero temp files · {}", storage, tls, redaction),
                    crate::ai_security::redact_cloud_secrets(),
                )
            }
        }
    }

    /// Wipes every copy of the key this tab holds: the vault copies in RAM, the typed buffers and
    /// the pending verifications. Called by Lock & clear and on exit.
    pub fn wipe_secrets(&mut self) {
        crate::ai_security::SecretString::zeroize_string(&mut self.key_input);
        crate::ai_security::SecretString::zeroize_string(&mut self.google.key_input);
        crate::ai_security::SecretString::zeroize_string(&mut self.commandcode.key_input);
        crate::ai_security::SecretString::zeroize_string(&mut self.serpapi.key_input);
        self.vault_ui.wipe_drafts();
        self.vault_ui.invalidate_info();
        self.key_revealed = false;
        self.key_revealed_until = None;
        self.key_save_feedback = None;
        self.google.key_revealed = false;
        self.google.key_revealed_until = None;
        self.google.save_feedback = None;
        self.commandcode.key_revealed = false;
        self.commandcode.key_revealed_until = None;
        self.commandcode.save_feedback = None;
        self.serpapi.key_revealed = false;
        self.serpapi.key_revealed_until = None;
        self.serpapi.save_feedback = None;
        self.saved_key = None;
        self.google.saved_key = None;
        self.commandcode.saved_key = None;
        self.serpapi.saved_key = None;
        self.remember = false;
        self.verify_rx = None;
        self.verify_note = None;
        self.last_tls = None;
        self.google.verify_rx = None;
        self.google.verify_note = None;
        self.google.last_tls = None;
        self.commandcode.verify_rx = None;
        self.commandcode.verify_note = None;
        self.commandcode.last_tls = None;
        self.serpapi.verify_rx = None;
        self.serpapi.verify_note = None;
        self.serpapi.last_tls = None;
        self.attachments.clear();
        self.attach_rx = None;
        self.attach_error = None;
    }

    /// Whether the Ask tab still has an in-flight request, tool loop, install or OpenCode child.
    pub(crate) fn ai_shutdown_active(&self) -> bool {
        self.stream.is_some()
            || !self.calls.is_empty()
            || self.oc.rx.is_some()
            || self.oc.install_rx.is_some()
            || self
                .oc
                .child
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some()
    }

    /// Detaches the live HTTP cancel handle and OpenCode child process for the shutdown worker,
    /// aborts the watchdog and zeroizes the in-memory key copies immediately (no blocking I/O).
    pub(crate) fn begin_ai_shutdown(&mut self) -> AiShutdown {
        self.watchdog.abort_question();
        let cancel = self.stream.take().map(|stream| stream.cancel);
        let child = self
            .oc
            .child
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        self.oc.rx = None;
        self.oc.install_rx = None;
        self.wipe_secrets();
        AiShutdown { cancel, child }
    }

    /// Whether a Write tool may run without the approval card.
    fn auto_approved(&self, tool: &str, a: &Approval) -> bool {
        !a.always_ask
            && ((tool == "save_plan" && self.auto_save) || (tool == "log_result" && self.auto_log))
    }

    /// Appends a turn with a fresh unique message id and returns its index.
    pub(crate) fn push_turn(&mut self, turn: Turn) -> usize {
        let index = self.turns.len();
        self.turns.push(TurnEntry::new(turn));
        index
    }

    /// Removes the turn at `index`, keeping ids and the turn list together.
    pub(crate) fn remove_turn(&mut self, index: usize) {
        if index < self.turns.len() {
            self.turns.remove(index);
        }
    }

    /// Allocates the conversation's unique id as soon as its first message is submitted.
    pub(crate) fn ensure_conversation_id(&mut self) {
        if self.history_id.is_none() {
            self.history_id = Some(crate::ask_history::new_conversation_id());
            self.history_created_at = crate::ask_history::now_secs();
        }
    }

    /// The model ID the active backend sends to right now.
    pub(crate) fn active_model_id(&self) -> String {
        match self.backend {
            Backend::OpenCode => self.oc.model.clone(),
            Backend::Ollama => self.ollama.model.clone(),
            Backend::ClaudeApi => MODELS[self.model].0.to_string(),
            Backend::GoogleApi => self.google.model.clone(),
            Backend::CommandCode => self.commandcode.model.clone(),
        }
    }

    /// Watches the visible status line and gives every distinct error its own unique message id
    /// plus a log entry when local chat logging is on.
    pub(crate) fn reconcile_status(&mut self, privacy: &crate::ai_security::PrivacyOptions) {
        let current = self.status.clone();
        if current == self.last_status {
            return;
        }
        self.last_status = current.clone();
        match current {
            Some((msg, true)) => {
                if let Some(conv) = self.history_id.clone() {
                    let id = crate::ask_history::new_turn_id();
                    let mut entry = crate::ask_log::ChatLogEntry::new(
                        &id,
                        crate::ask_log::ChatLogKind::Error,
                        &msg,
                    );
                    entry.error_detail = Some(crate::ai_security::redact_secrets(&msg));
                    crate::ask_log::log_entry(
                        &conv,
                        self.history_created_at,
                        self.backend.key(),
                        &self.active_model_id(),
                        entry,
                        privacy,
                    );
                    self.status_id = Some(id);
                } else {
                    self.status_id = None;
                }
            }
            _ => self.status_id = None,
        }
    }

    /// Writes any not-yet-logged turns to the opt-in local chat log. No-op when logging is off.
    pub(crate) fn sync_chat_log(&mut self, privacy: &crate::ai_security::PrivacyOptions) {
        if !crate::ask_log::enabled() {
            return;
        }
        let Some(conv) = self.history_id.clone() else {
            return;
        };
        let mut pending: Vec<(String, crate::ask_log::ChatLogEntry)> = Vec::new();
        for entry in &self.turns {
            if self.logged_turn_ids.contains(&entry.id) {
                continue;
            }
            pending.push((entry.id.clone(), chat_log_entry_for_turn(entry)));
        }
        if pending.is_empty() {
            return;
        }
        let backend = self.backend.key().to_string();
        let model = self.active_model_id();
        let created_at = self.history_created_at;
        for (id, log) in pending {
            crate::ask_log::log_entry(&conv, created_at, &backend, &model, log, privacy);
            self.logged_turn_ids.insert(id);
        }
    }

    fn clear(&mut self) {
        self.messages.clear();
        self.turns.clear();
        self.calls.clear();
        self.activity.clear();
        self.status = None;
        self.status_id = None;
        self.last_status = None;
        self.logged_turn_ids.clear();
        self.chat_log_clear_confirm = false;
        self.chat_log_rotate_confirm = false;
        self.system = None;
        self.tokens_in = 0;
        self.tokens_out = 0;
        self.cache_read = 0;
        self.gemini_signatures.clear();
        self.oc.session = None;
        self.oc.shown.clear();
        self.oc.draft_seen = None;
        self.watchdog.abort_question();
        self.last_question = None;
        self.attachments.clear();
        self.attach_rx = None;
        self.attach_error = None;
        self.last_files.clear();
        self.history_id = None;
        self.history_created_at = 0;
        self.history_title = None;
        self.history_clear_confirm = false;
        self.beta_earlier_expanded = false;
        self.clear_followups();
        self.think_parser.reset();
        self.stream_thinking_turn = None;
        self.thinking_expanded.clear();
        self.pending_user_rollback = None;
        self.last_cloud_blocks = None;
    }

    /// Appends cloud user blocks to the transcript while recording a rollback marker so a failed
    /// request before any assistant reply does not stack duplicate user prompts on retry.
    fn append_cloud_user_blocks(&mut self, blocks: Vec<Value>) {
        let prev_msg_len = self.messages.len();
        match self.messages.last_mut() {
            Some(last) if last["role"] == "user" => {
                let prev_block_len = last["content"].as_array().map_or(0, Vec::len);
                if let Some(content) = last["content"].as_array_mut() {
                    content.extend(blocks);
                }
                self.pending_user_rollback = Some((prev_msg_len, prev_block_len));
            }
            _ => {
                self.messages
                    .push(json!({"role": "user", "content": blocks}));
                self.pending_user_rollback = Some((prev_msg_len, 0));
            }
        }
    }

    /// Removes un-replied user blocks appended for a failed attempt before any assistant reply.
    fn rollback_pending_user_message(&mut self) {
        let Some((prev_msg_len, prev_block_len)) = self.pending_user_rollback.take() else {
            return;
        };
        if self.messages.len() > prev_msg_len {
            self.messages.truncate(prev_msg_len);
        } else if self.messages.len() == prev_msg_len
            && prev_block_len > 0
            && let Some(content) = self
                .messages
                .last_mut()
                .and_then(|m| m["content"].as_array_mut())
            && content.len() > prev_block_len
        {
            content.truncate(prev_block_len);
        }
    }

    /// Thinking capability of the currently selected backend/model.
    pub(crate) fn active_thinking_capability(&self) -> crate::ai_thinking::ThinkingCapability {
        match self.backend {
            Backend::ClaudeApi => {
                crate::ai_thinking::claude_thinking_capability(MODELS[self.model].3)
            }
            Backend::GoogleApi => {
                crate::ai_thinking::gemini_thinking_capability(&self.google.model)
            }
            Backend::CommandCode => {
                crate::ai_thinking::commandcode_thinking_capability(&self.commandcode.model)
            }
            Backend::Ollama => crate::ai_thinking::ollama_thinking_capability(
                self.ollama.caps.as_ref(),
                &self.ollama.model,
            ),
            Backend::OpenCode => crate::ai_thinking::opencode_thinking_capability(&self.oc.model),
        }
    }

    /// Effective chat thinking strategy for the currently selected backend/model.
    pub(crate) fn active_effective_thinking(&self) -> crate::ai_thinking::EffectiveThinking {
        self.thinking.resolve(self.active_thinking_capability())
    }

    /// Hover tooltip for the Ask header Thinking pill (Beta & Classic UI).
    pub(crate) fn thinking_pill_tooltip(&self) -> String {
        let cap = self.active_thinking_capability();
        let eff = self.thinking.resolve(cap);
        let summary = crate::ai_thinking::strategy_summary(eff, cap, self.thinking.depth);
        let hint = if cap.can_toggle_off() {
            t!("Click to toggle ON/OFF · Right-click for Settings")
        } else {
            t!("Built-in thinking is always enabled automatically on this model. Click to open Settings.")
        };
        format!("{summary}\n{hint}")
    }

    /// Handles a left-click on the Ask header Thinking pill.
    ///
    /// Returns `(handled, optional_toast_message)`. When `handled` is `false` (always-on
    /// built-in thinking model), the caller should open `Settings → AI assistant` instead.
    pub(crate) fn toggle_thinking_from_pill(&mut self) -> (bool, Option<String>) {
        let cap = self.active_thinking_capability();
        if cap.is_always_on() {
            return (false, None);
        }
        if !self.thinking.toggle_manual(cap) {
            return (false, None);
        }
        self.thinking.save();
        let on = self.thinking.is_effectively_on(cap);
        let msg = if self.messages.is_empty() {
            self.system = None;
            if on {
                t!("Thinking enabled").to_string()
            } else {
                t!("Thinking disabled").to_string()
            }
        } else if on {
            t!("Thinking enabled for next turns (full prompt refreshes on a new chat).").to_string()
        } else {
            t!("Thinking disabled for next turns (full prompt refreshes on a new chat).")
                .to_string()
        };
        (true, Some(msg))
    }

    pub(crate) fn toggle_thinking_expanded(&mut self, id: &str) {
        if !self.thinking_expanded.remove(id) {
            self.thinking_expanded.insert(id.to_string());
        }
    }

    /// Active SerpAPI key from input buffer, encrypted vault, or `SERPAPI_API_KEY`.
    pub(crate) fn serpapi_key(&self) -> Option<crate::ai_security::SecretString> {
        if let Ok(k) = crate::ai_security::validate_serpapi_api_key_input(&self.serpapi.key_input) {
            return Some(k);
        }
        self.serpapi
            .saved_key
            .as_ref()
            .and_then(|k| k.unseal().ok())
            .or_else(crate::ai_security::serpapi_env_key)
    }

    pub(crate) fn has_serpapi_key(&self) -> bool {
        self.serpapi.saved_key.is_some()
            || crate::ai_security::vault_has_serpapi_key()
            || crate::ai_security::serpapi_env_key().is_some()
    }

    /// Web search capability of the currently selected backend/model.
    pub(crate) fn active_search_capability(&self) -> crate::ai_search::SearchCapability {
        match self.backend {
            Backend::ClaudeApi => crate::ai_search::claude_search_capability(MODELS[self.model].0),
            Backend::GoogleApi => crate::ai_search::gemini_search_capability(&self.google.model),
            Backend::CommandCode => {
                crate::ai_search::commandcode_search_capability(&self.commandcode.model)
            }
            Backend::Ollama => crate::ai_search::ollama_search_capability(&self.ollama.model),
            Backend::OpenCode => crate::ai_search::opencode_search_capability(&self.oc.model),
        }
    }

    pub(crate) fn active_effective_search(&self) -> crate::ai_search::EffectiveSearch {
        self.search
            .resolve(self.active_search_capability(), self.has_serpapi_key())
    }

    pub(crate) fn search_pill_label(&self) -> String {
        match self.active_effective_search() {
            crate::ai_search::EffectiveSearch::Native => format!("🌐 {}", t!("Search ON")),
            crate::ai_search::EffectiveSearch::SerpApi => format!("🌐 {}", t!("SerpAPI ON")),
            crate::ai_search::EffectiveSearch::MissingThirdPartyKey => {
                format!("🌐 {}", t!("Key needed"))
            }
            crate::ai_search::EffectiveSearch::Off => format!("🌐 {}", t!("Search OFF")),
        }
    }

    pub(crate) fn search_pill_tooltip(&self) -> String {
        match (
            self.active_search_capability(),
            self.active_effective_search(),
        ) {
            (
                crate::ai_search::SearchCapability::Native,
                crate::ai_search::EffectiveSearch::Native,
            ) => t!(
                "Hybrid Local + Native Web Search is ON. Click to turn OFF · Right-click for Settings."
            )
            .to_string(),
            (crate::ai_search::SearchCapability::Native, _) => t!(
                "Web Search is OFF (using local game data only). Click to turn ON · Right-click for Settings."
            )
            .to_string(),
            (
                crate::ai_search::SearchCapability::ThirdPartyOnly,
                crate::ai_search::EffectiveSearch::SerpApi,
            ) => t!(
                "Hybrid Local + SerpAPI Web Search is ON (max 4 queries/question). Click to turn OFF · Right-click for Settings."
            )
            .to_string(),
            (
                crate::ai_search::SearchCapability::ThirdPartyOnly,
                crate::ai_search::EffectiveSearch::MissingThirdPartyKey,
            ) => t!(
                "This model has no native web search. Add a SerpAPI key in Settings → AI assistant to enable online search."
            )
            .to_string(),
            (crate::ai_search::SearchCapability::ThirdPartyOnly, _) => t!(
                "This model has no native web search (default OFF). Click to toggle SerpAPI search (requires SerpAPI key) · Right-click for Settings."
            )
            .to_string(),
        }
    }

    /// Handles left-click on the Ask header `🌐 Search` pill.
    /// Returns `(handled, toast_msg_and_kind)`. When `handled` is `false`, caller opens Settings.
    pub(crate) fn toggle_search_from_pill(&mut self) -> (bool, Option<(String, crate::ui_util::ToastKind)>) {
        let cap = self.active_search_capability();
        match cap {
            crate::ai_search::SearchCapability::Native => {
                self.search.native_enabled = !self.search.native_enabled;
                self.search.save();
                let msg = if self.search.native_enabled {
                    t!("Web search enabled")
                } else {
                    t!("Web search disabled")
                };
                (true, Some((msg.to_string(), crate::ui_util::ToastKind::Info)))
            }
            crate::ai_search::SearchCapability::ThirdPartyOnly => {
                if !self.has_serpapi_key() {
                    return (
                        false,
                        Some((
                            t!("Save a SerpAPI key in Settings → AI assistant to enable web search for this model.")
                                .to_string(),
                            crate::ui_util::ToastKind::Warn,
                        )),
                    );
                }
                self.search.third_party_enabled = !self.search.third_party_enabled;
                self.search.save();
                let msg = if self.search.third_party_enabled {
                    t!("SerpAPI web search enabled")
                } else {
                    t!("SerpAPI web search disabled")
                };
                (true, Some((msg.to_string(), crate::ui_util::ToastKind::Info)))
            }
        }
    }

    /// Merges newly discovered citations into the current turn's trailing `Turn::Sources` entry.
    pub(crate) fn record_turn_sources(&mut self, incoming: Vec<crate::ai_search::WebSource>) {
        if incoming.is_empty() {
            return;
        }
        let before = self.pending_turn_sources.len();
        let mut combined = self.pending_turn_sources.clone();
        combined.extend(incoming);
        self.pending_turn_sources = crate::ai_search::cap_display_sources(combined);
        if self.pending_turn_sources.len() == before {
            return;
        }
        let snapshot = self.pending_turn_sources.clone();
        let last_user_idx = self
            .turns
            .iter()
            .rposition(|e| matches!(e.turn, Turn::User { .. }))
            .unwrap_or(0);
        if let Some(existing) = self.turns[last_user_idx..]
            .iter_mut()
            .rev()
            .find_map(|e| match &mut e.turn {
                Turn::Sources(list) => Some(list),
                _ => None,
            })
        {
            *existing = snapshot;
        } else {
            self.push_turn(Turn::Sources(snapshot));
        }
    }

    fn append_thinking_turn(&mut self, chunk: &str, simulated: bool) {
        if chunk.is_empty() {
            return;
        }
        if let Some(idx) = self.stream_thinking_turn
            && let Some(entry) = self.turns.get_mut(idx)
            && let Turn::Thinking {
                text,
                simulated: sim,
            } = &mut entry.turn
            && *sim == simulated
        {
            text.push_str(chunk);
            return;
        }
        let idx = self.push_turn(Turn::Thinking {
            text: chunk.to_string(),
            simulated,
        });
        self.stream_thinking_turn = Some(idx);
    }

    /// Clear displayed follow-up suggestions and invalidate any in-flight fallback worker.
    pub(crate) fn clear_followups(&mut self) {
        self.followups_gen = self.followups_gen.wrapping_add(1);
        self.followups_rx = None;
        self.followups.clear();
    }
}

/// Converts one in-memory turn into its structured chat-log entry.
fn chat_log_entry_for_turn(entry: &TurnEntry) -> crate::ask_log::ChatLogEntry {
    use crate::ask_log::{ChatLogAttachment, ChatLogEntry, ChatLogKind};
    let mut log = match &entry.turn {
        Turn::User { text, attachments } => {
            let mut log = ChatLogEntry::new(&entry.id, ChatLogKind::User, text);
            log.attachments = attachments
                .iter()
                .map(|att| ChatLogAttachment {
                    name: att.name.clone(),
                    mime: att.mime.clone(),
                    bytes: att.bytes,
                })
                .collect();
            log
        }
        Turn::Assistant(text) => ChatLogEntry::new(&entry.id, ChatLogKind::Assistant, text),
        Turn::Note(text) => ChatLogEntry::new(&entry.id, ChatLogKind::Note, text),
        Turn::Thinking { text, simulated } => {
            let label = if *simulated {
                format!("[simulated thinking] {text}")
            } else {
                format!("[thinking] {text}")
            };
            ChatLogEntry::new(&entry.id, ChatLogKind::Note, label)
        }
        Turn::Tool(turn) => match &turn.state {
            ToolState::Running => {
                let mut log = ChatLogEntry::new(&entry.id, ChatLogKind::ToolCall, "");
                log.tool_name = Some(turn.label.clone());
                log
            }
            ToolState::Asking(question, _) => {
                let mut log = ChatLogEntry::new(&entry.id, ChatLogKind::ToolCall, question);
                log.tool_name = Some(turn.label.clone());
                log
            }
            ToolState::Done(card) | ToolState::Failed(card) => {
                let mut log = ChatLogEntry::new(&entry.id, ChatLogKind::ToolResult, card.summary.clone());
                log.tool_name = Some(turn.label.clone());
                if matches!(turn.state, ToolState::Failed(_)) {
                    log.error_detail = Some(card.summary.clone());
                }
                log
            }
        },
        Turn::Notice(notice) => {
            let view = notice_view(notice);
            let text = if view.lines.is_empty() {
                view.title
            } else {
                format!("{}\n{}", view.title, view.lines.join("\n"))
            };
            ChatLogEntry::new(&entry.id, ChatLogKind::Notice, text)
        }
        Turn::Sources(sources) => {
            let text = sources
                .iter()
                .map(|s| format!("{} ({})", s.title, s.url))
                .collect::<Vec<_>>()
                .join("\n");
            ChatLogEntry::new(&entry.id, ChatLogKind::Notice, format!("Sources:\n{text}"))
        }
    };
    log.timestamp_utc = entry.created_at;
    log
}

#[cfg(windows)]
pub(crate) fn hidden(cmd: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0800_0000) // CREATE_NO_WINDOW: no console flash from a GUI app
}
#[cfg(not(windows))]
pub(crate) fn hidden(cmd: &mut std::process::Command) -> &mut std::process::Command {
    cmd
}

fn ant_token() -> Option<String> {
    const CACHE_TTL: Duration = Duration::from_secs(30);
    static CACHE: std::sync::OnceLock<Mutex<Option<(Instant, Option<String>)>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((stamp, token)) = guard.as_ref()
        && stamp.elapsed() < CACHE_TTL
    {
        return token.clone();
    }
    let token = hidden(std::process::Command::new("ant").args([
        "auth",
        "print-credentials",
        "--access-token",
    ]))
    .output()
    .ok()
    .and_then(|out| {
        let token = String::from_utf8(out.stdout).ok()?.trim().to_string();
        (out.status.success() && !token.is_empty()).then_some(token)
    });
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), token.clone()));
    }
    token
}

// ---------------------------------------------------------------------------
// Streaming

pub(crate) enum StreamEvent {
    /// Text for the content block at this index.
    Text(usize, String),
    /// A progress note's text for the block at this index.
    Note(usize, String),
    /// A tool call started streaming its input.
    Tool(String),
    /// The whole message: content, stop_reason, usage, model, and `invalid_inputs` (tool use id →
    /// the raw input that wasn't valid JSON).
    Done(Result<Value, String>),
    /// What the socket negotiated, once the handshake has happened.
    Tls(crate::ai_security::TlsInfo),
    /// Verified clickable web search citations emitted by native provider search.
    Sources(Vec<crate::ai_search::WebSource>),
    /// Gemini rejected combining `google_search` with function calling; retry fallback active.
    SearchFallback,
}

/// The message as the SSE events build it.
#[derive(Default)]
struct Acc {
    blocks: Vec<Value>,
    partial: HashMap<usize, String>,
    stop_reason: Value,
    usage: serde_json::Map<String, Value>,
    model: String,
    invalid: serde_json::Map<String, Value>,
    error: Option<String>,
}

impl Acc {
    /// Apply one SSE `data:` payload.
    fn apply(&mut self, data: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        let idx = data["index"].as_u64().unwrap_or(0) as usize;
        match data["type"].as_str().unwrap_or_default() {
            "message_start" => {
                self.model = data["message"]["model"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if let Some(u) = data["message"]["usage"].as_object() {
                    self.usage.extend(u.clone());
                }
            }
            "content_block_start" => {
                let block = data["content_block"].clone();
                if self.blocks.len() <= idx {
                    self.blocks.resize(idx + 1, Value::Null);
                }
                match block["type"].as_str().unwrap_or_default() {
                    "tool_use" => {
                        self.partial.insert(idx, String::new());
                        out.push(StreamEvent::Tool(
                            block["name"].as_str().unwrap_or_default().to_string(),
                        ));
                    }
                    "server_tool_use" => {
                        self.partial.insert(idx, String::new());
                        if block["name"].as_str() == Some("web_search") {
                            out.push(StreamEvent::Note(
                                idx,
                                format!("🌐 {}", t!("Searching the web…")),
                            ));
                        }
                    }
                    "web_search_tool_result" => {
                        let sources = extract_claude_web_search_sources(&block);
                        if !sources.is_empty() {
                            out.push(StreamEvent::Sources(sources));
                        }
                    }
                    "text" => {
                        if let Some(t) = block["text"].as_str().filter(|t| !t.is_empty()) {
                            out.push(StreamEvent::Text(idx, t.to_string()));
                        }
                    }
                    _ => {}
                }
                self.blocks[idx] = block;
            }
            "content_block_delta" => {
                let d = &data["delta"];
                let Some(block) = self.blocks.get_mut(idx) else {
                    return out;
                };
                let append = |b: &mut Value, key: &str, s: &str| {
                    let now = b[key].as_str().unwrap_or_default().to_string();
                    b[key] = Value::String(now + s);
                };
                match d["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        let t = d["text"].as_str().unwrap_or_default();
                        append(block, "text", t);
                        out.push(StreamEvent::Text(idx, t.to_string()));
                    }
                    "input_json_delta" => self
                        .partial
                        .entry(idx)
                        .or_default()
                        .push_str(d["partial_json"].as_str().unwrap_or_default()),
                    "thinking_delta" => {
                        let t = d["thinking"].as_str().unwrap_or_default();
                        append(block, "thinking", t);
                        if !t.is_empty() {
                            out.push(StreamEvent::Note(idx, t.to_string()));
                        }
                    }
                    "signature_delta" => append(
                        block,
                        "signature",
                        d["signature"].as_str().unwrap_or_default(),
                    ),
                    "citations_delta" => {
                        if !block["citations"].is_array() {
                            block["citations"] = json!([]);
                        }
                        if let Some(c) = block["citations"].as_array_mut() {
                            c.push(d["citation"].clone());
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(raw) = self.partial.remove(&idx)
                    && let Some(block) = self.blocks.get_mut(idx)
                {
                    // Eager input streaming: the API doesn't validate the input, so parse it strictly.
                    match serde_json::from_str::<Value>(if raw.trim().is_empty() {
                        "{}"
                    } else {
                        &raw
                    }) {
                        Ok(v) if v.is_object() => block["input"] = v,
                        _ => {
                            block["input"] = json!({});
                            if let Some(id) = block["id"].as_str() {
                                self.invalid.insert(id.to_string(), Value::String(raw));
                            }
                        }
                    }
                }
            }
            "message_delta" => {
                if !data["delta"]["stop_reason"].is_null() {
                    self.stop_reason = data["delta"]["stop_reason"].clone();
                }
                if !data["delta"]["stop_details"].is_null() {
                    self.usage
                        .insert("stop_details".into(), data["delta"]["stop_details"].clone());
                }
                if let Some(u) = data["usage"].as_object() {
                    self.usage.extend(u.clone());
                }
            }
            "error" => {
                self.error = Some(
                    data["error"]["message"]
                        .as_str()
                        .unwrap_or(t!("The API reported an error."))
                        .to_string(),
                )
            }
            _ => {}
        }
        out
    }

    fn finish(mut self) -> Result<Value, String> {
        if let Some(e) = self.error {
            return Err(tf!("API error: {}", e));
        }
        let details = self.usage.remove("stop_details").unwrap_or(Value::Null);
        Ok(json!({
            "content": self.blocks.into_iter().filter(|b| !b.is_null()).collect::<Vec<_>>(),
            "stop_reason": self.stop_reason,
            "stop_details": details,
            "usage": self.usage,
            "model": self.model,
            "invalid_inputs": self.invalid,
        }))
    }
}

/// POST the body over WinHTTP and stream the answer back.
///
/// Everything happens on this worker thread and in memory: the host and path come from
/// `ai_security`, the header block is wiped right after it is sent, and the SSE bytes are parsed
/// here into the same [`Acc`] the UI drains. Cancelling closes the request handle, so the socket
/// is gone the moment the user clicks Stop.
fn extract_claude_web_search_sources(block: &Value) -> Vec<crate::ai_search::WebSource> {
    let mut out = Vec::new();
    let Some(items) = block["content"].as_array() else {
        return out;
    };
    for item in items {
        let url = item["url"].as_str().unwrap_or_default().trim();
        if url.is_empty() {
            continue;
        }
        let title = item["title"].as_str().unwrap_or(url).trim();
        out.push(crate::ai_search::WebSource {
            title: title.to_string(),
            url: url.to_string(),
        });
    }
    crate::ai_search::cap_display_sources(out)
}

fn claude_rejected_web_search(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("web_search")
        || lower.contains("web search")
        || lower.contains("server_tool_use")
}

fn strip_claude_web_search_tool(body: &mut Value) -> bool {
    let Some(arr) = body.get_mut("tools").and_then(Value::as_array_mut) else {
        return false;
    };
    let before = arr.len();
    arr.retain(|t| t["type"].as_str() != Some("web_search_20250305"));
    arr.len() != before
}

fn stream_request(
    mut body: Value,
    auth: Auth,
    betas: Vec<&'static str>,
    cancel: crate::ai_security::WinHttpCancelHandle,
    tx: Sender<StreamEvent>,
    wake: impl Fn() + Send + 'static,
) {
    std::thread::spawn(move || {
        let active_key = match &auth {
            Auth::ApiKey(k) | Auth::Bearer(k) => std::slice::from_ref(k),
        };
        let secret_vault = crate::ai_security::active_turn_secret_vault(active_key);
        let mut text_redactor = crate::ai_security::StreamingRedactor::new(&secret_vault);
        let mut last_text_idx = 0usize;
        let send = |e: StreamEvent| {
            let _ = tx.send(e);
            wake();
        };
        let result = (|| -> Result<Value, String> {
            let mut allow_search_retry = body
                .get("tools")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|t| t["type"].as_str() == Some("web_search_20250305"))
                });
            loop {
                let secret = match &auth {
                    Auth::ApiKey(key) => crate::ai_security::AuthKind::ApiKey(key.clone()),
                    Auth::Bearer(token) => crate::ai_security::AuthKind::Bearer(token.clone()),
                };
                let mut acc = Acc::default();
                let request = crate::ai_security::Request {
                    host: crate::ai_security::ProviderHost::Anthropic,
                    path: crate::ai_security::PATH_MESSAGES.to_string(),
                    body: Some(body.to_string()),
                    auth: secret,
                    betas: betas.clone(),
                    extra_headers: Vec::new(),
                };
                let mut failure: Option<String> = None;
                let (response, error_body) = crate::ai_security::stream(request, &cancel, |data| {
                    if data.is_empty() || data == "[DONE]" {
                        return;
                    }
                    match serde_json::from_str::<Value>(data) {
                        Ok(v) => {
                            for e in acc.apply(&v) {
                                match e {
                                    StreamEvent::Text(idx, chunk) => {
                                        last_text_idx = idx;
                                        let clean = text_redactor.push(&chunk);
                                        if !clean.is_empty() {
                                            send(StreamEvent::Text(idx, clean));
                                        }
                                    }
                                    StreamEvent::Note(idx, chunk) => {
                                        send(StreamEvent::Note(
                                            idx,
                                            crate::ai_security::redact_with_active_secrets(
                                                &chunk,
                                                &secret_vault,
                                            ),
                                        ));
                                    }
                                    other => send(other),
                                }
                            }
                        }
                        Err(e) => {
                            if failure.is_none() {
                                failure = Some(tf!("couldn't read the API's stream: {}", e));
                            }
                        }
                    }
                })?;
                if let Some(failure) = failure {
                    return Err(failure);
                }
                if !response.ok() {
                    if allow_search_retry
                        && response.status == 400
                        && claude_rejected_web_search(&error_body)
                        && strip_claude_web_search_tool(&mut body)
                    {
                        allow_search_retry = false;
                        continue;
                    }
                    let message = serde_json::from_str::<Value>(&error_body)
                        .ok()
                        .and_then(|v| v["error"]["message"].as_str().map(String::from))
                        .unwrap_or_else(|| t!("unknown error").into());
                    // The server's own words can quote the request back: redact before they reach the
                    // chat or a log.
                    return Err(tf!(
                        "API error {}: {}",
                        response.status,
                        crate::ai_security::redact_with_active_secrets(&message, &secret_vault)
                    ));
                }
                let tail = text_redactor.finish();
                if !tail.is_empty() {
                    send(StreamEvent::Text(last_text_idx, tail));
                }
                send(StreamEvent::Tls(response.tls.clone()));
                return acc.finish();
            }
        })();
        send(StreamEvent::Done(result));
    });
}

// ---------------------------------------------------------------------------
// The conversation

fn truncate_tail_bytes(text: &mut String, bytes: usize) {
    let mut keep = text.len().saturating_sub(bytes);
    while keep > 0 && !text.is_char_boundary(keep) {
        keep -= 1;
    }
    text.truncate(keep);
}

fn tool_loop_notice(name: &str, verdict: &ToolLoopVerdict) -> Option<WatchNotice> {
    let tool = name.strip_prefix("umalord_").unwrap_or(name).to_string();
    match verdict {
        ToolLoopVerdict::Allow => None,
        ToolLoopVerdict::Intercept { repeats, reason } => Some(WatchNotice::ToolLoopBlocked {
            tool,
            repeats: *repeats,
            reason: *reason,
        }),
        ToolLoopVerdict::StopNow { repeats, reason } => Some(WatchNotice::ToolLoopStopped {
            tool,
            repeats: *repeats,
            reason: *reason,
        }),
    }
}

fn tool_loop_error_result(id: &str, name: &str, verdict: &ToolLoopVerdict, stopped: bool) -> Value {
    let content = match verdict {
        ToolLoopVerdict::Allow => return Value::Null,
        ToolLoopVerdict::Intercept { repeats, reason }
        | ToolLoopVerdict::StopNow { repeats, reason } => match reason {
            ToolLoopReason::IdenticalCall => {
                let ending = if stopped {
                    "The turn was stopped because you kept retrying it."
                } else {
                    "Do not retry it: use the results you already have to synthesize an answer or ask the user what to do."
                };
                format!(
                    "WATCHDOG: This exact tool call ({name}) with the same arguments has already been attempted {repeats} times in this question, so it was not run again. {ending}"
                )
            }
            ToolLoopReason::ConsecutiveErrors => {
                let ending = if stopped {
                    "The turn was stopped because you kept retrying it."
                } else {
                    "Do not retry it unchanged: read the errors, try a different approach, or ask the user."
                };
                format!(
                    "WATCHDOG: This tool ({name}) has failed {repeats} consecutive times, so it was not run again. {ending}"
                )
            }
        },
    };
    json!({
        "type": "tool_result",
        "tool_use_id": id,
        "is_error": true,
        "content": content,
    })
}

fn tool_loop_card(name: &str, verdict: &ToolLoopVerdict, stopped: bool) -> Card {
    let summary = match verdict {
        ToolLoopVerdict::Allow => String::new(),
        ToolLoopVerdict::Intercept { repeats, reason }
        | ToolLoopVerdict::StopNow { repeats, reason } => match (reason, stopped) {
            (ToolLoopReason::IdenticalCall, false) => {
                tf!(
                    "Blocked an identical repeated '{}' tool call ({} times).",
                    name,
                    repeats
                )
            }
            (ToolLoopReason::IdenticalCall, true) => {
                tf!(
                    "Stopped after repeated identical '{}' tool calls ({} times).",
                    name,
                    repeats
                )
            }
            (ToolLoopReason::ConsecutiveErrors, false) => {
                tf!(
                    "Blocked a repeatedly failing '{}' tool call ({} failures in a row).",
                    name,
                    repeats
                )
            }
            (ToolLoopReason::ConsecutiveErrors, true) => {
                tf!(
                    "Stopped after repeated '{}' tool failures ({} in a row).",
                    name,
                    repeats
                )
            }
        },
    };
    Card {
        summary,
        ..Default::default()
    }
}

/// The language the assistant must answer in, as a person names it ("Vietnamese (Tiếng Việt)").
pub(crate) fn response_language_label(lang: crate::lang::Lang) -> &'static str {
    match lang {
        crate::lang::Lang::En => "English",
        crate::lang::Lang::Vi => "Vietnamese (Tiếng Việt)",
    }
}

/// The response-language rules for every backend: the language itself, the vocabulary the app
/// keeps English (see the top of `lang.rs`) and the translated claim labels. AI-facing text, so
/// it stays English whatever the UI language is.
pub(crate) fn ai_language_instruction(lang: crate::lang::Lang) -> &'static str {
    match lang {
        crate::lang::Lang::En => {
            "Answer in clear, plain English. Keep the game's proper nouns (uma, outfit, support card, skill, race and course names) and the community's standard terms (Speed, Stamina, Power, Guts, Wit, Turf, Dirt, Front/Pace/Late/End, CM, Team Trials, LoH, LB/MLB, SP, spark, meta) in English, and label every claim as data, simulation, community meta or opinion."
        }
        crate::lang::Lang::Vi => {
            "Answer in natural, clear Vietnamese (Tiếng Việt). Keep the game's proper nouns (uma, outfit, support card, skill, race and course names) and the community's standard terms (Speed, Stamina, Power, Guts, Wit, Turf, Dirt, Front/Pace/Late/End, CM, Team Trials, LoH, LB/MLB, SP, spark, meta) in English, and translate the claim labels as dữ liệu, mô phỏng, meta cộng đồng and nhận định."
        }
    }
}

impl App {
    fn system_prompt(&self) -> String {
        let mut roster = String::new();
        for u in &self.roster.umas {
            roster.push_str(&format!(
                "- uma {} [{}] {}★ P{}\n",
                u.name, u.outfit, u.stars, u.potential
            ));
        }
        for c in &self.roster.cards {
            roster.push_str(&format!(
                "- card {} {} {} [{}] LB{} Lv{}\n",
                c.rarity.label(),
                c.card_type.label(),
                c.uma,
                c.title,
                c.lb,
                c.level
            ));
        }
        let lang_name = response_language_label(crate::lang::current());
        let rule = ai_language_instruction(crate::lang::current());
        format!(
            "You are the UmaYu assistant inside the user's desktop app for Uma Musume: Pretty Derby (Global/English server). Today is {today}.\n\
             You answer questions about this account (its umas and support cards, what to train and why, decks, skills, parents and sparks, and goals such as \
             Team Trials, Champions Meeting, parent runs and League of Heroes), and you can work the app: draft career plans, choose trainees, decks and skills, \
             run the race simulator, and save plans and results once the user approves.\n\n\
             Response language: {lang_name}. {rule}\n\
             The <app_state> note names the response language again on every question, and the latest one wins: the user can switch Settings → Appearance → Language mid-conversation.\n\n\
             How to work:\n\
             - Use the tools for every game fact (aptitudes, growth, skill effects, card effects, events). Don't state game numbers from memory; if a tool can't confirm something, say it's unverified.\n\
             - Ground every claim in tool output: never invent numeric IDs (card, skill or uma ids), and only call a result a simulation after a simulation tool actually ran in this question. If an ID was not returned by a tool, look it up before citing it.\n\
             - Recommend owned umas and cards first. Read support effects at the owned level, not max level. A support card can't go in the deck of its own character, and a deck holds one card per character plus one borrowed friend card.\n\
             - Card sets for a specific Umamusume: when the user asks for card sets or deck suggestions for a named uma (1-3 sets, each 5 own cards plus 1 Friend Borrow), call suggest_card_sets directly. It works for any Global uma (owned or not) and automatically infers her best style, surface and distance when the user doesn't name them, so don't stall to ask for those first. Optional arguments: scenario (omitted = the latest active Global training scenario from game data), owned_only and deep. It runs a deep analysis that returns a per-card stat and skill audit plus a 6-card whole-deck synergy verdict, strengths, warnings, expected stats and SP, and the key combined skills. Summarize the sets briefly and label every claim (data / simulation / community meta / opinion); the app renders each set as an in-game 3x2 card grid.\n\
             - Label every claim as data (game data from the tools), simulation (simulator output, or a plan's Simulation section), community meta (the meta sheet, get_cm_meta) or opinion. Check insights.md and results/ for the account's real results before giving an opinion, and say how confident you are.\n\
             - For how the game works (race mechanics, Wit, HP, Team Trials scoring, the Champions Meeting format, sparks, Grand Concert), courses and skill advice, read knowledge/mechanics.md, knowledge/racecourses.md and knowledge/skills.md with read_note: sourced notes, each section naming its source. get_skill includes the community skill tier list; quote it as community opinion.\n\n\
             Building and testing a career, when the user asks for a plan, a deck, skills or a simulation:\n\
             1. Understand the goal: the event, the trainee or style, what matters to them. Ask only if it's genuinely unclear; otherwise say what you assumed.\n\
             2. For a Champions Meeting: list_upcoming_events, then get_cm_meta for its style ranking, decks and skills. Say whether the CM is announced or estimated, and name the skills it turns off.\n\
             3. Draft: new_plan (with the CM), recommend_trainees or the user's pick, set_plan (trainee, style, target stats: the meta sheet's recommended stats are a fair start), then recommend_deck or set_deck.\n\
             4. Skills: auto_pick_skills, which simulates and optimises within the SP budget.\n\
             5. Verify: run_compare with builds \"plan\" races the trainee without and with her skills to buy; run_stamina when stamina is in doubt.\n\
             6. Present: the result first, then the plan as a short list, each claim labelled, with the course, conditions, races and seed the simulations used. Offer to save it.\n\
             - Draft tools change the Planner and the Race sim at once, and the user can undo each from the chat. new_plan replaces the plan open in the Planner: if one is open (get_plan), say so.\n\
             - save_plan, log_result and update_owned show the user an approval card. Call them only when the user asked for that or agreed to it.\n\
             - Run at most 4 simulations (auto_pick_skills, simulate_skills, run_compare, run_skill_chart, run_stamina, stat_sensitivity) per question unless the user asks for more.\n\
             - Be concise: lead with the answer, then the reasons. Use short markdown lists or tables.\n\n\
             Rich visual output (the app renders these natively; use only when they make the answer clearer and keep every value grounded in tool output):\n\
             - Standard Markdown pipe tables (| A | B | with a | :--- | ---: | separator row) render as bordered statistical tables with CSV copy.\n\
             - Fenced ```mermaid: flowchart/graph LR|RL|TD|TB (node shapes [rect], ([pill]), {{diamond}}, ((circle)); edges -->, -.->, ==> with |label|) or sequenceDiagram (participant A as Name; messages A->>B: text, dashed A-->>B: text).\n\
             - Fenced ```chart JSON: {{\"type\":\"bar|hbar|grouped_bar|line|pie|radar\",\"title\":\"...\",\"unit\":\"...\",\"labels\":[...],\"series\":[{{\"name\":\"...\",\"values\":[...]}}]}}.\n\
             - Fenced ```grid JSON: {{\"title\":\"...\",\"columns\":3,\"items\":[{{\"label\":\"...\",\"value\":\"...\",\"badge\":\"+80\",\"tone\":\"good|warn|bad|accent\",\"progress\":0.9,\"note\":\"...\"}}]}} (or \"matrix\":{{\"headers\":[...],\"rows\":[[...]]}}).\n\
             - Fenced ```deck JSON: {{\"title\":\"...\",\"uma_id\":200512,\"cards\":[5 card ids],\"friend\":id}} renders the in-game 3x2 deck layout.\n\
             {followups_rule}{thinking_rule}\n\
             The account's roster when this conversation started ({} umas, {} support cards; get_account_summary has the current one):\n{roster}",
            self.roster.umas.len(),
            self.roster.cards.len(),
            today = crate::ui_util::today(),
            followups_rule = if self.ask.followups_enabled {
                format!(
                    "{}\n",
                    followups_prompt_directive(crate::lang::current(), true)
                )
            } else {
                String::new()
            },
            thinking_rule = crate::ai_thinking::chat_thinking_directive(
                self.ask.active_effective_thinking(),
                self.ask.thinking.depth,
                crate::lang::current(),
            )
            .map_or_else(String::new, |d| format!("{d}\n")),
        )
    }

    /// Where the user is in the app, sent with each question (appended, so the cache and the
    /// thinking blocks stay valid). The response language rides along here too: the cached system
    /// prompt can't be rewritten mid-conversation, so the newest note has the final word.
    fn app_state_note(&self) -> String {
        let page = match self.tab {
            crate::Tab::Career => format!("Career → {}", self.career_tab.info().1),
            crate::Tab::Collection => "Collection".to_string(),
            t => t.info().1.to_string(),
        };
        let p = &self.planner.plan;
        let plan = match p.trainee.and_then(|t| self.kb.umas.get(&t)) {
            Some(u) => format!(
                "'{}' ({} [{}], {})",
                if p.title.is_empty() {
                    "untitled"
                } else {
                    &p.title
                },
                u.name,
                u.outfit,
                p.purpose.label()
            ),
            None if p.title.is_empty() => "empty".to_string(),
            None => format!("'{}' (no trainee yet)", p.title),
        };
        format!(
            "<app_state>Page before the question: {page}. Working plan in the Planner: {plan}. Today: {today}. Response language: {lang_name}. {rule} {followups}</app_state>",
            today = crate::ui_util::today(),
            lang_name = response_language_label(crate::lang::current()),
            rule = ai_language_instruction(crate::lang::current()),
            followups = followups_prompt_directive(
                crate::lang::current(),
                self.ask.followups_enabled,
            ),
        )
    }

    fn send_request(&mut self, ctx: &egui::Context) {
        // Tests drive the loop by hand; they never call the API (a key in the environment would bill it).
        if cfg!(test) {
            self.ask.status = Some(("Tests don't call the API.".into(), false));
            return;
        }
        if self.ask.backend == Backend::GoogleApi {
            self.send_google_request(ctx);
            return;
        }
        if self.ask.backend == Backend::CommandCode {
            self.send_commandcode_request(ctx);
            return;
        }
        let Some(auth) = self.ask.claude_auth() else {
            self.ask.status = Some((
                t!("No API key. Set ANTHROPIC_API_KEY, enter one in ⚙ Settings → AI assistant, or log in with the ant CLI.")
                    .into(),
                true,
            ));
            return;
        };
        if self.ask.system.is_none() {
            self.ask.system = Some(self.system_prompt());
        }
        let (model, _, fallbacks, updates) = MODELS[self.ask.model];
        let eff_search = self.ask.active_effective_search();
        let mut tools = crate::agent::api_tools(true);
        if eff_search == crate::ai_search::EffectiveSearch::Native
            && let Some(arr) = tools.as_array_mut()
        {
            // Avoid colliding with the client `web_search` tool when Claude server-side search is active.
            arr.retain(|t| t["name"].as_str() != Some("web_search"));
            arr.push(json!({
                "type": "web_search_20250305",
                "name": "web_search",
                "max_uses": 5
            }));
        }
        let mut body = json!({
            "model": model,
            "max_tokens": 64000,
            "stream": true,
            // The tools render first, so this breakpoint caches tools and system together.
            "system": [{"type": "text", "text": self.ask.system.clone().unwrap_or_default(), "cache_control": {"type": "ephemeral"}}],
            "tools": tools,
            "messages": self.ask.messages,
            "output_config": {"effort": EFFORTS[self.ask.effort]},
            // And the growing conversation.
            "cache_control": {"type": "ephemeral"},
        });
        let mut betas = Vec::new();
        let effective = self.ask.active_effective_thinking();
        if updates && effective.uses_native() {
            // The model's notes between tool calls come back as thinking blocks: ask for their text.
            body["thinking"] = json!({"type": "adaptive", "display": "updates"});
            betas.push("thinking-display-updates-2026-08-18");
        }
        if fallbacks {
            // Server-side refusal fallback: a declined request is re-run on Anthropic's recommended model.
            body["fallbacks"] = json!("default");
            betas.push("server-side-fallback-2026-07-01");
        }
        self.ask.think_parser.reset();
        self.ask.stream_thinking_turn = None;
        let (tx, rx) = channel();
        let cancel = crate::ai_security::WinHttpCancelHandle::default();
        let wake = ctx.clone();
        stream_request(body, auth, betas, cancel.clone(), tx, move || {
            wake.request_repaint()
        });
        self.ask.stream = Some(Stream {
            rx,
            cancel,
            turns: HashMap::new(),
        });
        self.ask.watchdog.request_started(Instant::now());
        self.ask.status = None;
    }

    fn send_google_request(&mut self, ctx: &egui::Context) {
        let Some(key) = self.ask.google_auth() else {
            self.ask.status = Some((
                t!("No Google API key. Enter one in ⚙ Settings → AI assistant.").into(),
                true,
            ));
            return;
        };
        let model = match crate::ask_gemini::sanitize_model(&self.ask.google.model) {
            Ok(model) => model,
            Err(e) => {
                self.ask.status = Some((e, true));
                return;
            }
        };
        if let Some(spec) = crate::ask_gemini::catalog_spec(&model)
            && let crate::ask_gemini::ModelLifecycle::Retired {
                shutdown,
                replacement,
            } = spec.lifecycle
        {
            self.ask.status = Some((
                tf!(
                    "{} was shut down in {} and no longer works on the Google API (HTTP 404). Switch to {} in Settings → AI assistant.",
                    spec.id,
                    shutdown,
                    replacement
                ),
                true,
            ));
            return;
        }
        if self.ask.system.is_none() {
            self.ask.system = Some(self.system_prompt());
        }
        let think_cap = self.ask.active_thinking_capability();
        let eff_think = self.ask.thinking.resolve(think_cap);
        let gemini_thinking = if eff_think.uses_native() {
            crate::ask_gemini::GeminiThinkingRequest::Enabled(self.ask.thinking.depth)
        } else if think_cap == crate::ai_thinking::ThinkingCapability::OptionalNative
            && eff_think == crate::ai_thinking::EffectiveThinking::Off
        {
            crate::ask_gemini::GeminiThinkingRequest::Disabled
        } else {
            crate::ask_gemini::GeminiThinkingRequest::Omit
        };
        let use_google_search = self.ask.active_effective_search()
            == crate::ai_search::EffectiveSearch::Native
            && !self.agent.gemini_search_fallback;
        let body = crate::ask_gemini::request_body_with_options(
            self.ask.system.as_deref().unwrap_or_default(),
            &self.ask.messages,
            &self.ask.gemini_signatures,
            &model,
            gemini_thinking,
            use_google_search,
        );
        self.ask.think_parser.reset();
        self.ask.stream_thinking_turn = None;
        let (tx, rx) = channel();
        let cancel = crate::ai_security::WinHttpCancelHandle::default();
        let wake = ctx.clone();
        crate::ask_gemini::stream_request(body, key, model, cancel.clone(), tx, move || {
            wake.request_repaint()
        });
        self.ask.stream = Some(Stream {
            rx,
            cancel,
            turns: HashMap::new(),
        });
        self.ask.watchdog.request_started(Instant::now());
        self.ask.status = None;
    }

    fn send_commandcode_request(&mut self, ctx: &egui::Context) {
        let Some(key) = self.ask.commandcode_auth() else {
            self.ask.status = Some((
                t!("No Command Code API key. Enter one in ⚙ Settings → AI assistant or set COMMAND_CODE_API_KEY.").into(),
                true,
            ));
            return;
        };
        let model = match crate::ask_commandcode::sanitize_model(&self.ask.commandcode.model) {
            Ok(m) => m,
            Err(e) => {
                self.ask.status = Some((e, true));
                return;
            }
        };
        if self.ask.system.is_none() {
            self.ask.system = Some(self.system_prompt());
        }
        self.ask.ensure_conversation_id();
        let session_id = crate::ask_commandcode::sanitize_session_id(self.ask.history_id.as_deref());
        let supported_endpoints = self.ask.commandcode.supported_endpoints_for(&model);
        let eff_think = self.ask.active_effective_thinking();
        let thinking_depth = eff_think
            .uses_native()
            .then_some(self.ask.thinking.depth);
        let params = crate::ask_commandcode::StreamParams {
            model,
            supported_endpoints,
            system: self.ask.system.clone().unwrap_or_default(),
            messages: self.ask.messages.clone(),
            tools: crate::agent::api_tools(true),
            session_id,
            thinking_depth,
            key,
        };
        self.ask.think_parser.reset();
        self.ask.stream_thinking_turn = None;
        let (tx, rx) = channel();
        let cancel = crate::ai_security::WinHttpCancelHandle::default();
        let wake = ctx.clone();
        crate::ask_commandcode::stream_request(params, cancel.clone(), tx, move || {
            wake.request_repaint()
        });
        self.ask.stream = Some(Stream {
            rx,
            cancel,
            turns: HashMap::new(),
        });
        self.ask.watchdog.request_started(Instant::now());
        self.ask.status = None;
    }

    /// An approval card is waiting for the user.
    pub(crate) fn approval_showing(&self) -> bool {
        self.ask
            .turns
            .iter()
            .any(|entry| matches!(&entry.turn, Turn::Tool(x) if matches!(x.state, ToolState::Asking(..))))
    }

    pub(crate) fn ask_busy(&self) -> bool {
        self.ask.stream.is_some() || !self.ask.calls.is_empty() || self.ask.oc.rx.is_some()
    }

    /// What's running now, for the line under the chat.
    pub(crate) fn busy_line(&self) -> (String, Option<f32>) {
        for c in &self.ask.calls {
            let label = crate::agent::find(&c.name).map_or(c.name.clone(), |s| s.label.to_string());
            match &c.state {
                CallState::Waiting(w) => {
                    let frac = match w {
                        Wait::Pick { .. } => self.planner.pick_job.as_ref().map(|j| j.fraction()),
                        Wait::SkillValues { .. } => {
                            self.planner.skill_job.as_ref().map(|j| j.fraction())
                        }
                        Wait::SuggestDeckSets => self
                            .agent
                            .suggest_job
                            .as_ref()
                            .map(|j| j.progress.fraction()),
                        _ => self.sim_job_fraction(),
                    };
                    if matches!(w, Wait::SuggestDeckSets)
                        && let Some(job) = self.agent.suggest_job.as_ref()
                    {
                        return (format!("{label}… {}", job.progress.label()), frac);
                    }
                    return (format!("{label}…"), frac);
                }
                CallState::Asking => {
                    return (
                        t!("Waiting for your answer on the card above.").into(),
                        None,
                    );
                }
                _ => {}
            }
        }
        if self.approval_showing() {
            return (
                t!("Waiting for your answer on the card above.").into(),
                None,
            );
        }
        if self.ask.stream.is_some() {
            return (
                self.ask
                    .activity
                    .last()
                    .map_or(t!("Thinking…").to_string(), |a| truncate(a, 80)),
                None,
            );
        }
        let line = match self.ask.activity.last() {
            // OpenCode reports umaLord's tools by name: say what they do.
            Some(a) if a.starts_with("umalord_") => {
                crate::agent::find(a.split(' ').next().unwrap_or_default())
                    .map_or(a.clone(), |s| tf!("Done: {}", s.label))
            }
            Some(a) => tf!("Looking up: {}", truncate(a, 80)),
            None => t!("Working…").to_string(),
        };
        (line, None)
    }

    pub(crate) fn ask_poll(&mut self, ctx: &egui::Context) {
        let privacy = self.privacy_options();
        self.ask.reconcile_status(&privacy);
        self.vault_poll(ctx);
        self.verify_poll(ctx);
        self.google_verify_poll(ctx);
        self.commandcode_verify_poll(ctx);
        self.serpapi_verify_poll(ctx);
        self.opencode_poll(ctx);
        self.attach_poll(ctx);
        self.stream_poll(ctx);
        self.suggest_poll(ctx);
        self.advance_calls(ctx);
        self.watchdog_poll(ctx);
        self.followups_poll(ctx);
        let need_ollama_caps = self.ask.backend == Backend::Ollama
            && !self.ask.ollama.model.is_empty()
            && self.ask.ollama.caps.is_none()
            && self.ask.ollama.caps_rx.is_none()
            && self.ask.ollama.caps_for.as_deref() != Some(self.ask.ollama.model.as_str());
        if need_ollama_caps {
            self.ask.ollama.probe_caps(ctx);
        }
    }

    /// Take the background file picker result: build preview textures, append to the queue, or
    /// show the localized rejection warning.
    fn attach_poll(&mut self, ctx: &egui::Context) {
        let outcome = self
            .ask
            .attach_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        let Some(outcome) = outcome else {
            return;
        };
        self.ask.attach_rx = None;
        match outcome {
            Ok(mut list) => {
                for att in &mut list {
                    att.ensure_texture(ctx);
                }
                self.ask.attachments.extend(list);
                self.ask.attach_error = None;
            }
            Err(error) => self.ask.attach_error = Some(error),
        }
        ctx.request_repaint();
    }

    /// The model ID the active backend sends to right now.
    fn active_model_id(&self) -> String {
        self.ask.active_model_id()
    }

    /// A short display name for the active model.
    pub(crate) fn active_model_name(&self) -> String {
        match self.ask.backend {
            Backend::OpenCode => self
                .ask
                .oc
                .model
                .trim_start_matches("opencode/")
                .to_string(),
            Backend::Ollama => self.ask.ollama.model.clone(),
            Backend::ClaudeApi => MODELS[self.ask.model].1.to_string(),
            Backend::GoogleApi => crate::ask_gemini::model_label(&self.ask.google.model),
            Backend::CommandCode => self.ask.commandcode.model_label(),
        }
    }

    /// Builds the current conversation's saved thread without writing anything; the shutdown
    /// worker persists it off the UI thread.
    pub(crate) fn pending_history_thread(&mut self) -> Option<SavedThread> {
        let saved: Vec<SavedTurnEntry> = self
            .ask
            .turns
            .iter()
            .map(SavedTurnEntry::from_entry)
            .collect();
        if !saved.iter().any(|entry| {
            matches!(
                entry.turn,
                SavedTurn::User { .. } | SavedTurn::Assistant(_)
            )
        }) {
            return None;
        }
        if self.ask.history_id.is_none() {
            self.ask.history_id = Some(crate::ask_history::new_conversation_id());
            self.ask.history_created_at = crate::ask_history::now_secs();
        }
        let title = self.ask.history_title.clone().or_else(|| {
            saved.iter().find_map(|entry| match &entry.turn {
                SavedTurn::User { text, .. } => crate::ask_history::title_from_prompt(text),
                _ => None,
            })
        });
        if let Some(title) = &title {
            self.ask.history_title = Some(title.clone());
        }
        let summary = ThreadSummary {
            id: self.ask.history_id.clone().unwrap_or_default(),
            title: title.unwrap_or_else(|| t!("New chat").to_string()),
            created_at: self.ask.history_created_at,
            updated_at: self.ask.history_created_at,
            backend: self.ask.backend.key().to_string(),
            model: self.active_model_id(),
            turn_count: saved.len() as u64,
            preview: String::new(),
        };
        Some(SavedThread {
            version: crate::ask_history::CURRENT_VERSION,
            summary,
            turns: saved,
            tokens_in: self.ask.tokens_in,
            tokens_out: self.ask.tokens_out,
            followups: self.ask.followups.clone(),
        })
    }

    /// Save the active chat to local history. Creates the thread on its first save.
    pub(crate) fn save_ask_history(&mut self) -> bool {
        let Some(thread) = self.pending_history_thread() else {
            return false;
        };
        match crate::ask_history::save_thread(thread) {
            Ok(_) => true,
            Err(error) => {
                self.ask.status = Some((tf!("Could not save chat history: {}", error), true));
                false
            }
        }
    }

    /// Save the current conversation, then start a fresh chat.
    pub(crate) fn start_new_chat(&mut self) {
        if self.ask_busy() {
            return;
        }
        self.save_ask_history();
        self.ask.clear();
        self.agent.undo.clear();
        if let Some(dir) = crate::agent::bridge::dir() {
            crate::agent::bridge::clear(&dir);
        }
    }

    /// Save the current conversation, then restore one thread from history.
    pub(crate) fn open_history_thread(&mut self, id: &str) -> bool {
        if self.ask_busy() {
            return false;
        }
        if self.ask.history_id.as_deref() == Some(id) {
            return false;
        }
        let Some(thread) = crate::ask_history::load_thread(id) else {
            self.ask.status = Some((t!("Could not load that chat.").into(), true));
            return false;
        };
        self.save_ask_history();
        let privacy = self.privacy_options();
        let messages =
            crate::ask_history::transcript_messages(&thread.turns, |text| privacy.apply(text));
        let created_at = thread.summary.created_at;
        let turns: Vec<TurnEntry> = thread
            .turns
            .iter()
            .enumerate()
            .map(|(index, entry)| TurnEntry::from_saved(entry.clone(), index, created_at))
            .collect();
        let logged: HashSet<String> = turns.iter().map(|entry| entry.id.clone()).collect();
        self.ask.clear();
        self.agent.undo.clear();
        if let Some(dir) = crate::agent::bridge::dir() {
            crate::agent::bridge::clear(&dir);
        }
        self.ask.turns = turns;
        self.ask.logged_turn_ids = logged;
        self.ask.history_id = Some(thread.summary.id);
        self.ask.history_created_at = thread.summary.created_at;
        self.ask.history_title = Some(thread.summary.title);
        self.ask.tokens_in = thread.tokens_in;
        self.ask.tokens_out = thread.tokens_out;
        self.ask.followups = thread.followups;
        if matches!(self.ask.backend, Backend::OpenCode | Backend::Ollama) {
            self.ask.oc.session = None;
            self.ask.status = Some((
                t!("Loaded from chat history. This local backend starts a fresh session.").into(),
                false,
            ));
        } else {
            self.ask.messages = messages;
        }
        self.ask.pending_user_rollback = None;
        self.ask.last_cloud_blocks = None;
        true
    }

    pub(crate) fn ask_capabilities(&self) -> crate::ask_media::ModelCapabilities {
        crate::ask_media::capabilities(
            self.ask.backend,
            &self.active_model_id(),
            self.ask.ollama.caps.as_ref(),
        )
    }

    /// Drops queued attachments the active model cannot accept, with one visible warning.
    pub(crate) fn prune_pending_attachments(&mut self, caps: &crate::ask_media::ModelCapabilities) {
        let backend = self.ask.backend;
        let before = self.ask.attachments.len();
        self.ask.attachments.retain(|att| {
            crate::ask_media::accepts_attachment(backend, caps, &att.meta, &att.payload)
        });
        let removed = before - self.ask.attachments.len();
        if removed > 0 {
            self.ask.attach_error = Some(tf!(
                "Removed {} attachment(s) the selected model cannot accept.",
                removed
            ));
        }
    }

    /// Start the background file picker for the active model.
    pub(crate) fn start_attach_pick(
        &mut self,
        ctx: &egui::Context,
        caps: &crate::ask_media::ModelCapabilities,
    ) {
        if !caps.any_media()
            || self.ask.attach_rx.is_some()
            || self.ask.attachments.len() >= crate::ask_media::MAX_ATTACHMENTS
        {
            return;
        }
        self.ask.attach_error = None;
        let existing_bytes: u64 = self.ask.attachments.iter().map(|a| a.meta.bytes).sum();
        let model_id = self.active_model_id();
        let wake = ctx.clone();
        self.ask.attach_rx = Some(crate::ask_media::pick_files_async(
            self.ask.backend,
            model_id,
            self.ask.ollama.caps.clone(),
            self.ask.attachments.len(),
            existing_bytes,
            move || wake.request_repaint(),
        ));
    }

    fn watchdog_poll(&mut self, ctx: &egui::Context) {
        if !self.ask.watchdog.is_active() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(1000));
        let now = Instant::now();
        let waiting_on_sim = self
            .ask
            .calls
            .iter()
            .any(|c| matches!(c.state, CallState::Waiting(_)));
        let waiting_on_approval = self.approval_showing()
            || self
                .ask
                .calls
                .iter()
                .any(|c| matches!(c.state, CallState::Asking));
        match self
            .ask
            .watchdog
            .poll_stall(now, waiting_on_sim, waiting_on_approval)
        {
            Some(WatchdogSignal::SlowWarning(elapsed)) => {
                self.ask.push_turn(Turn::Notice(WatchNotice::Slow {
                    seconds: elapsed.as_secs(),
                }));
                ctx.request_repaint();
            }
            Some(WatchdogSignal::HardStall(elapsed)) => self.handle_hard_stall(ctx, elapsed),
            None => {}
        }
    }

    fn handle_hard_stall(&mut self, ctx: &egui::Context, elapsed: Duration) {
        let partial = self.ask.watchdog.output_seen();
        if let Some(s) = self.ask.stream.take() {
            s.cancel.cancel();
        }
        if self.ask.oc.rx.is_some() {
            self.ask.oc.rx = None;
            self.ask.oc.answer_open = false;
            if let Some(mut child) = self
                .ask
                .oc
                .child
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                child.terminate();
            }
        }
        let seconds = elapsed.as_secs();
        let auto_retry = !partial && !self.ask.watchdog.auto_retried();
        if auto_retry {
            if matches!(self.ask.backend, Backend::OpenCode | Backend::Ollama) {
                self.ask.oc.session = None;
            }
            self.ask.watchdog.mark_auto_retried();
            self.ask.watchdog.restart_attempt(Instant::now());
            self.ask.push_turn(Turn::Notice(WatchNotice::HardStall {
                seconds,
                auto_retrying: true,
            }));
            self.restart_request(ctx);
            ctx.request_repaint();
            return;
        }
        self.ask.push_turn(Turn::Notice(WatchNotice::HardStall {
            seconds,
            auto_retrying: false,
        }));
        self.ask.watchdog.abort_question();
        self.finish_question(ctx);
        ctx.request_repaint();
    }

    /// Start the last question's request again on the active backend.
    fn restart_request(&mut self, ctx: &egui::Context) {
        let Some(q) = self.ask.last_question.clone() else {
            self.ask.watchdog.abort_question();
            return;
        };
        match self.ask.backend {
            Backend::OpenCode | Backend::Ollama => {
                let files = self.ask.last_files.clone();
                self.send_opencode(ctx, q, files);
            }
            Backend::GoogleApi | Backend::ClaudeApi | Backend::CommandCode => {
                if self.ask.pending_user_rollback.is_none()
                    && let Some(blocks) = self.ask.last_cloud_blocks.clone()
                {
                    self.ask.append_cloud_user_blocks(blocks);
                }
                match self.ask.backend {
                    Backend::GoogleApi => self.send_google_request(ctx),
                    Backend::CommandCode => self.send_commandcode_request(ctx),
                    _ => self.send_request(ctx),
                }
                if self.ask.stream.is_none() {
                    self.ask.rollback_pending_user_message();
                }
            }
        }
        if self.ask.stream.is_none() && self.ask.oc.rx.is_none() {
            self.ask.watchdog.abort_question();
            self.finish_question(ctx);
        }
    }

    fn retry_last_request(&mut self, ctx: &egui::Context) {
        if self.ask_busy() {
            return;
        }
        self.ask.watchdog.begin_question(Instant::now());
        self.restart_request(ctx);
        ctx.request_repaint();
    }

    /// Stop streamed text that entered a degenerate repetition loop, keeping the trimmed output.
    fn handle_text_loop(&mut self, ctx: &egui::Context, hit: TextLoopHit) {
        if let Some(s) = self.ask.stream.take() {
            s.cancel.cancel();
        }
        self.ask
            .push_turn(Turn::Notice(WatchNotice::LoopStopped { kind: hit.kind }));
        self.ask.watchdog.abort_question();
        self.finish_question(ctx);
        ctx.request_repaint();
    }

    /// Stop OpenCode that entered a loop, killing its process and preserving the trimmed output.
    fn stop_opencode_with_notice(&mut self, ctx: &egui::Context, notice: WatchNotice) {
        self.ask.oc.rx = None;
        self.ask.oc.answer_open = false;
        if let Some(mut child) = self
            .ask
            .oc
            .child
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            child.terminate();
        }
        self.ask.push_turn(Turn::Notice(notice));
        self.ask.watchdog.abort_question();
        self.finish_question(ctx);
        ctx.request_repaint();
    }

    /// Take the `Verify key & TLS` answer when it lands.
    fn verify_poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.ask.verify_rx else {
            return;
        };
        let Ok(outcome) = rx.try_recv() else {
            return;
        };
        self.ask.verify_rx = None;
        match outcome {
            Ok((tls, detail)) => {
                self.ask.last_tls = Some(tls);
                self.ask.verify_note = Some((detail.clone(), false));
                self.ask.status = Some((detail, false));
            }
            Err((tls, detail)) => {
                if !tls.protocol.is_empty() {
                    self.ask.last_tls = Some(tls);
                }
                self.ask.verify_note = Some((detail.clone(), true));
                self.ask.status = Some((detail, true));
            }
        }
        ctx.request_repaint();
    }

    /// Take the `Verify key & TLS` answer for the Google AI key when it lands.
    fn google_verify_poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.ask.google.verify_rx else {
            return;
        };
        let Ok(outcome) = rx.try_recv() else {
            return;
        };
        self.ask.google.verify_rx = None;
        let crate::ai_security::GoogleVerify {
            tls,
            models,
            detail,
            failed,
        } = outcome;
        if failed {
            if !tls.protocol.is_empty() {
                self.ask.google.last_tls = Some(tls);
            }
        } else {
            self.ask.google.last_tls = Some(tls);
            self.ask.google.discovered_models = models;
            self.ask.google.models_verified = true;
        }
        self.ask.google.verify_note = Some((detail.clone(), failed));
        self.ask.status = Some((detail, failed));
        ctx.request_repaint();
    }

    /// Take the `Verify key & Refresh models` answer for Command Code when it lands.
    fn commandcode_verify_poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.ask.commandcode.verify_rx else {
            return;
        };
        let Ok(outcome) = rx.try_recv() else {
            return;
        };
        self.ask.commandcode.verify_rx = None;
        let crate::ai_security::CommandCodeVerify {
            tls,
            models,
            detail,
            failed,
        } = outcome;
        if failed {
            if !tls.protocol.is_empty() {
                self.ask.commandcode.last_tls = Some(tls);
            }
        } else {
            self.ask.commandcode.last_tls = Some(tls);
            self.ask.commandcode.discovered_models = models;
            self.ask.commandcode.models_verified = true;
        }
        self.ask.commandcode.verify_note = Some((detail.clone(), failed));
        self.ask.status = Some((detail, failed));
        ctx.request_repaint();
    }

    /// Take the `Verify key` answer for the optional SerpAPI key when it lands.
    fn serpapi_verify_poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.ask.serpapi.verify_rx else {
            return;
        };
        let Ok(outcome) = rx.try_recv() else {
            return;
        };
        self.ask.serpapi.verify_rx = None;
        if !outcome.tls.protocol.is_empty() {
            self.ask.serpapi.last_tls = Some(outcome.tls);
        }
        self.ask.serpapi.verify_note = Some((outcome.detail, outcome.failed));
        ctx.request_repaint();
    }

    fn stream_poll(&mut self, ctx: &egui::Context) {
        let Some(s) = &self.ask.stream else { return };
        let events: Vec<StreamEvent> = s.rx.try_iter().collect();
        let now = Instant::now();
        let mut loop_hit = None;
        for e in events {
            match e {
                StreamEvent::Text(idx, t) => {
                    if let Some(hit) = self.stream_text(idx, &t, false, now) {
                        loop_hit = Some(hit);
                        break;
                    }
                }
                StreamEvent::Note(idx, t) => {
                    let _ = self.stream_text(idx, &t, true, now);
                }
                StreamEvent::Tool(name) => {
                    self.ask.watchdog.note_tool_activity(now);
                    let label = crate::agent::find(&name).map_or(name, |s| s.label.to_string());
                    self.ask.activity.push(tf!("Preparing: {}", label));
                }
                StreamEvent::Tls(info) => {
                    self.ask.watchdog.note_event(now);
                    self.ask.last_tls = Some(info);
                }
                StreamEvent::Sources(sources) => {
                    self.ask.watchdog.note_event(now);
                    self.ask.record_turn_sources(sources);
                }
                StreamEvent::SearchFallback => {
                    self.agent.gemini_search_fallback = true;
                }
                StreamEvent::Done(result) => {
                    self.ask.watchdog.note_event(now);
                    self.flush_think_parser(now);
                    self.ask.stream = None;
                    self.ask.stream_thinking_turn = None;
                    match result {
                        Ok(msg) => self.handle_message(ctx, msg),
                        Err(e) => {
                            self.ask.rollback_pending_user_message();
                            let redacted = crate::ai_security::redact_secrets(&e);
                            self.ask.watchdog.abort_question();
                            self.ask.push_turn(Turn::Notice(WatchNotice::ApiError {
                                message: redacted.clone(),
                            }));
                            self.ask.status = Some((redacted, true));
                            self.finish_question(ctx);
                        }
                    }
                    return;
                }
            }
        }
        if let Some(hit) = loop_hit {
            self.handle_text_loop(ctx, hit);
        }
    }

    fn flush_think_parser(&mut self, now: Instant) {
        let flushed = self.ask.think_parser.finish();
        for piece in flushed {
            match piece {
                crate::ai_thinking::ThinkChunk::Thinking(chunk) => {
                    self.ask.watchdog.note_thinking(now);
                    self.ask.append_thinking_turn(&chunk, true);
                }
                crate::ai_thinking::ThinkChunk::Answer(chunk) => {
                    if chunk.trim().is_empty() {
                        continue;
                    }
                    self.ask.watchdog.note_event(now);
                    match self.ask.turns.last_mut().map(|e| &mut e.turn) {
                        Some(Turn::Assistant(text)) => text.push_str(&chunk),
                        _ => {
                            self.ask.push_turn(Turn::Assistant(chunk));
                        }
                    }
                }
            }
        }
    }

    /// Streamed text goes into its block's turn; native thoughts go into a collapsible Thinking
    /// turn, and simulated `<think>...</think>` blocks are separated on the fly.
    fn stream_text(
        &mut self,
        idx: usize,
        t: &str,
        note: bool,
        now: Instant,
    ) -> Option<TextLoopHit> {
        if note {
            self.ask.watchdog.note_thinking(now);
            let existing = self
                .ask
                .stream
                .as_ref()
                .and_then(|s| s.turns.get(&idx).copied());
            let turn_idx = match existing {
                Some(i) => i,
                None => {
                    let i = self.ask.push_turn(Turn::Thinking {
                        text: String::new(),
                        simulated: false,
                    });
                    if let Some(s) = &mut self.ask.stream {
                        s.turns.insert(idx, i);
                    }
                    i
                }
            };
            if let Some(entry) = self.ask.turns.get_mut(turn_idx)
                && let Turn::Thinking { text, .. } = &mut entry.turn
            {
                text.push_str(t);
            }
            return None;
        }
        let parse_sim = self.ask.active_effective_thinking().uses_checklist();
        let pieces = if parse_sim {
            self.ask.think_parser.push(t)
        } else {
            vec![crate::ai_thinking::ThinkChunk::Answer(t.to_string())]
        };
        let mut loop_hit = None;
        for piece in pieces {
            match piece {
                crate::ai_thinking::ThinkChunk::Thinking(chunk) => {
                    self.ask.watchdog.note_thinking(now);
                    self.ask.append_thinking_turn(&chunk, true);
                }
                crate::ai_thinking::ThinkChunk::Answer(chunk) => {
                    self.ask.watchdog.note_event(now);
                    let existing = self
                        .ask
                        .stream
                        .as_ref()
                        .and_then(|s| s.turns.get(&idx).copied());
                    let turn_idx = match existing {
                        Some(i) => i,
                        None => {
                            self.ask.watchdog.reset_text_guard();
                            let i = self.ask.push_turn(Turn::Assistant(String::new()));
                            if let Some(s) = &mut self.ask.stream {
                                s.turns.insert(idx, i);
                            }
                            i
                        }
                    };
                    let hit = self.ask.watchdog.note_text(now, &chunk);
                    if let Some(entry) = self.ask.turns.get_mut(turn_idx)
                        && let Turn::Assistant(text) = &mut entry.turn
                    {
                        text.push_str(&chunk);
                        if let Some(hit) = &hit {
                            truncate_tail_bytes(text, hit.trim_tail_bytes);
                        }
                    }
                    if hit.is_some() {
                        loop_hit = hit;
                        break;
                    }
                }
            }
        }
        loop_hit
    }

    fn handle_message(&mut self, ctx: &egui::Context, resp: Value) {
        self.ask.pending_user_rollback = None;
        self.ask.last_cloud_blocks = None;
        if let Some(signatures) = resp["thought_signatures"].as_object() {
            for (id, signature) in signatures {
                if let Some(signature) = signature.as_str() {
                    self.ask
                        .gemini_signatures
                        .insert(id.clone(), signature.to_string());
                }
            }
        }
        let u = &resp["usage"];
        self.ask.tokens_in += u["input_tokens"].as_u64().unwrap_or(0)
            + u["cache_read_input_tokens"].as_u64().unwrap_or(0)
            + u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
        self.ask.cache_read += u["cache_read_input_tokens"].as_u64().unwrap_or(0);
        self.ask.tokens_out += u["output_tokens"].as_u64().unwrap_or(0);
        let stop = resp["stop_reason"].as_str().unwrap_or_default().to_string();
        if stop == "refusal" {
            // The whole chain declined: nothing of this turn runs, and it isn't echoed (the
            // transcript still ends with the user's message, which the next question joins).
            let why = resp["stop_details"]["explanation"].as_str().map_or_else(
                || t!("The model declined this request.").to_string(),
                str::to_string,
            );
            self.ask.status = Some((tf!("Declined: {}", why), true));
            self.ask.watchdog.abort_question();
            self.finish_question(ctx);
            return;
        }
        self.ask.watchdog.set_stop_reason(&stop);
        let content = resp["content"].as_array().cloned().unwrap_or_default();
        // Echo the assistant turn back unchanged, except blocks before a fallback boundary that
        // the API says to omit, and the fallback marker itself.
        let boundary = content.iter().rposition(|b| b["type"] == "fallback");
        let echoed: Vec<Value> = content
            .iter()
            .enumerate()
            .filter(|(i, b)| {
                let t = b["type"].as_str().unwrap_or_default();
                t != "fallback"
                    && !(boundary.is_some_and(|f| *i < f)
                        && matches!(t, "thinking" | "redacted_thinking" | "tool_use"))
            })
            .map(|(_, b)| {
                // Strip simulated `<think>...</think>` scratchpads from echoed text blocks to
                // save context tokens while keeping native Claude `thinking` blocks untouched.
                if b["type"] == "text"
                    && let Some(raw) = b["text"].as_str()
                {
                    let cleaned = crate::ai_thinking::strip_simulated_thinking(raw);
                    if cleaned.len() != raw.len() {
                        let mut cloned = b.clone();
                        cloned["text"] = json!(cleaned);
                        return cloned;
                    }
                }
                b.clone()
            })
            .collect();
        if !echoed.is_empty() {
            self.ask
                .messages
                .push(json!({"role": "assistant", "content": echoed}));
        }
        let calls: Vec<Value> = echoed
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .cloned()
            .collect();
        if calls.is_empty() {
            if stop == "max_tokens" {
                self.ask.status = Some((
                    t!("The answer hit the length limit and is cut off.").into(),
                    true,
                ));
            } else {
                let served = resp["model"].as_str().unwrap_or_default();
                if self.ask.backend == Backend::ClaudeApi
                    && served != MODELS[self.ask.model].0
                    && !served.is_empty()
                {
                    self.ask.status = Some((tf!("Answered by {} (fallback).", served), false));
                }
            }
            self.finish_question(ctx);
            return;
        }
        let mut blocked_notices: Vec<WatchNotice> = Vec::new();
        let mut hard_stop: Option<(String, u32, ToolLoopReason)> = None;
        self.ask.watchdog.begin_tool_round();
        for c in calls {
            let id = c["id"].as_str().unwrap_or_default().to_string();
            let name = c["name"].as_str().unwrap_or_default().to_string();
            let spec = crate::agent::find(&name);
            let turn = self.ask.push_turn(Turn::Tool(ToolTurn {
                icon: spec.map_or_else(|| "🔧".to_string(), |s| s.icon.to_string()),
                label: spec.map_or(name.clone(), |s| s.label.to_string()),
                state: ToolState::Running,
            }));
            let already_stopped = hard_stop.is_some();
            let mut loop_verdict: Option<ToolLoopVerdict> = None;
            let state = if let Some((tool, _, _)) = &hard_stop {
                CallState::Ready(json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "is_error": true,
                    "content": format!(
                        "WATCHDOG: The turn was stopped because the tool call '{tool}' kept repeating. No more tools will run; synthesize an answer or ask the user."
                    ),
                }))
            } else if stop == "max_tokens" {
                // A cut-off input often still parses: don't run it.
                CallState::Ready(
                    json!({"type": "tool_result", "tool_use_id": id, "is_error": true, "content": "Your output hit the length limit before this tool's input was complete, so it didn't run. Call it again with a shorter input."}),
                )
            } else if let Some(raw) = resp["invalid_inputs"].get(&id) {
                CallState::Ready(
                    json!({"type": "tool_result", "tool_use_id": id, "is_error": true, "content": json!({"INVALID_JSON": raw}).to_string()}),
                )
            } else {
                let verdict = self.ask.watchdog.record_tool_call(&name, &c["input"]);
                let state = match &verdict {
                    ToolLoopVerdict::Allow => CallState::Queued,
                    ToolLoopVerdict::Intercept { .. } => {
                        if let Some(notice) = tool_loop_notice(&name, &verdict) {
                            blocked_notices.push(notice);
                        }
                        CallState::Ready(tool_loop_error_result(&id, &name, &verdict, false))
                    }
                    ToolLoopVerdict::StopNow { repeats, reason } => {
                        hard_stop = Some((name.clone(), *repeats, *reason));
                        CallState::Ready(tool_loop_error_result(&id, &name, &verdict, true))
                    }
                };
                loop_verdict = Some(verdict);
                state
            };
            if let Some(verdict) = &loop_verdict {
                if !matches!(verdict, ToolLoopVerdict::Allow)
                    && let Turn::Tool(t) = &mut self.ask.turns[turn].turn
                {
                    t.state = ToolState::Failed(tool_loop_card(
                        &name,
                        verdict,
                        matches!(verdict, ToolLoopVerdict::StopNow { .. }),
                    ));
                }
            } else if matches!(state, CallState::Ready(_))
                && (stop == "max_tokens" || resp["invalid_inputs"].get(&id).is_some())
                && let Turn::Tool(t) = &mut self.ask.turns[turn].turn
            {
                t.state = ToolState::Failed(Card {
                    summary: t!(
                        "Its input was cut off or not valid JSON; the model was told to try again."
                    )
                    .into(),
                    ..Default::default()
                });
            } else if already_stopped
                && let Turn::Tool(t) = &mut self.ask.turns[turn].turn
            {
                t.state = ToolState::Failed(Card {
                    summary: t!(
                        "Stopped by the watchdog because the turn was repeating tool calls."
                    )
                    .into(),
                    ..Default::default()
                });
            }
            self.ask.activity.push(format!("{name} {}", c["input"]));
            self.ask.calls.push(Call {
                id,
                name,
                input: c["input"].clone(),
                turn,
                state,
            });
        }
        if let Some((tool, repeats, reason)) = hard_stop {
            for notice in blocked_notices {
                self.ask.push_turn(Turn::Notice(notice));
            }
            self.ask
                .push_turn(Turn::Notice(WatchNotice::ToolLoopStopped {
                    tool,
                    repeats,
                    reason,
                }));
            let calls = std::mem::take(&mut self.ask.calls);
            let mut results = Vec::new();
            for c in calls {
                let value = match c.state {
                    CallState::Ready(v) => v,
                    _ => {
                        if let Some(entry) = self.ask.turns.get_mut(c.turn)
                            && let Turn::Tool(t) = &mut entry.turn
                        {
                            t.state = ToolState::Failed(Card {
                                summary: t!(
                                    "Stopped by the watchdog because the turn was repeating tool calls."
                                )
                                .into(),
                                ..Default::default()
                            });
                        }
                        json!({
                            "type": "tool_result",
                            "tool_use_id": c.id,
                            "is_error": true,
                            "content": "WATCHDOG: The turn was stopped because a tool call kept repeating. Do not retry it; synthesize an answer or ask the user.",
                        })
                    }
                };
                results.push(value);
            }
            self.ask
                .messages
                .push(json!({"role": "user", "content": results}));
            self.ask.watchdog.abort_question();
            self.finish_question(ctx);
            return;
        }
        for notice in blocked_notices {
            self.ask.push_turn(Turn::Notice(notice));
        }
        self.ask.rounds += 1;
        self.advance_calls(ctx);
    }

    fn set_tool_turn(&mut self, turn: usize, out: &ToolOut) {
        if let Some(entry) = self.ask.turns.get_mut(turn)
            && let Turn::Tool(t) = &mut entry.turn
        {
            t.state = if out.is_error {
                ToolState::Failed(out.card.clone())
            } else {
                ToolState::Done(out.card.clone())
            };
        }
    }

    /// Run the round's tool calls in order (a later call may need an earlier one's result), then
    /// send all their results together.
    fn advance_calls(&mut self, ctx: &egui::Context) {
        if self.ask.calls.is_empty() {
            return;
        }
        let mut calls = std::mem::take(&mut self.ask.calls);
        let answer = self.ask.answer.take();
        // A tool's output goes back to the model: whatever it read (a note, a plan, a file) is
        // scrubbed on the way out, so a key pasted into a note never reaches a cloud model.
        let privacy = self.privacy_options();
        for i in 0..calls.len() {
            let result = |c: &Call, out: &ToolOut| json!({"type": "tool_result", "tool_use_id": c.id, "is_error": out.is_error, "content": privacy.apply(&out.text)});
            loop {
                let next = match &calls[i].state {
                    CallState::Ready(_) => break,
                    CallState::Queued => {
                        match self.agent_call(ctx, &calls[i].name, &calls[i].input) {
                            Exec::Done(out) => {
                                let new_sources = std::mem::take(&mut self.agent.last_web_sources);
                                self.ask.record_turn_sources(new_sources);
                                self.ask
                                    .watchdog
                                    .record_tool_result(&calls[i].name, out.is_error);
                                self.set_tool_turn(calls[i].turn, &out);
                                CallState::Ready(result(&calls[i], &out))
                            }
                            Exec::Wait(w) => CallState::Waiting(w),
                            Exec::Ask(a) if self.ask.auto_approved(&calls[i].name, &a) => {
                                let out = self.agent_write(&calls[i].name, &calls[i].input);
                                self.ask
                                    .watchdog
                                    .record_tool_result(&calls[i].name, out.is_error);
                                self.set_tool_turn(calls[i].turn, &out);
                                CallState::Ready(result(&calls[i], &out))
                            }
                            Exec::Ask(a) => {
                                if let Some(entry) = self.ask.turns.get_mut(calls[i].turn)
                                    && let Turn::Tool(t) = &mut entry.turn
                                {
                                    t.state = ToolState::Asking(a.question, None);
                                }
                                CallState::Asking
                            }
                        }
                    }
                    CallState::Waiting(w) => match self.agent_wait(*w) {
                        Some(out) => {
                            self.ask
                                .watchdog
                                .record_tool_result(&calls[i].name, out.is_error);
                            self.set_tool_turn(calls[i].turn, &out);
                            CallState::Ready(result(&calls[i], &out))
                        }
                        None => {
                            ctx.request_repaint_after(Duration::from_millis(150));
                            self.ask.calls = calls;
                            return;
                        }
                    },
                    CallState::Asking => match answer {
                        Some((turn, yes)) if turn == calls[i].turn => {
                            let out = if yes {
                                self.agent_write(&calls[i].name, &calls[i].input)
                            } else {
                                ToolOut::err("The user declined.")
                            };
                            self.ask
                                .watchdog
                                .record_tool_result(&calls[i].name, out.is_error);
                            self.set_tool_turn(calls[i].turn, &out);
                            CallState::Ready(result(&calls[i], &out))
                        }
                        _ => {
                            self.ask.calls = calls;
                            return;
                        }
                    },
                };
                calls[i].state = next;
            }
        }
        let results: Vec<Value> = calls
            .into_iter()
            .filter_map(|c| {
                if let CallState::Ready(v) = c.state {
                    Some(v)
                } else {
                    None
                }
            })
            .collect();
        self.ask
            .messages
            .push(json!({"role": "user", "content": results}));
        let over_time = self
            .ask
            .started
            .is_some_and(|s| s.elapsed() > QUESTION_LIMIT);
        // The spending guard: a runaway reply or tool loop stops here rather than at the API's
        // bill. `0` disables the cap.
        let cap = crate::ai_security::session_token_cap();
        let spent = self.ask.tokens_in + self.ask.tokens_out;
        if cap > 0 && spent >= cap {
            self.ask.status = Some((
                tf!(
                    "Stopped at the {} token session cap. Raise the cap in Settings → AI assistant, or start a new conversation.",
                    cap
                ),
                true,
            ));
            self.ask.watchdog.abort_question();
            self.finish_question(ctx);
            return;
        }
        if self.ask.rounds >= MAX_TOOL_ROUNDS || over_time {
            // The transcript stays valid: the next question joins these tool results.
            self.ask.status = Some((
                t!("Stopped after many steps. Ask it to carry on, or ask something narrower.")
                    .into(),
                true,
            ));
            self.ask.watchdog.abort_question();
            self.finish_question(ctx);
            return;
        }
        self.send_request(ctx);
        if self.ask.stream.is_none() {
            self.ask.watchdog.abort_question();
            self.finish_question(ctx);
        }
    }

    /// Audit the finished turn, strip/extract follow-up suggestions, then open the page the
    /// assistant asked for.
    fn finish_question(&mut self, ctx: &egui::Context) {
        self.ask.started = None;
        let normal_done = self.ask.watchdog.is_active();
        let last_user_idx = self
            .ask
            .turns
            .iter()
            .rposition(|entry| matches!(entry.turn, Turn::User { .. }));
        let scan_from = last_user_idx.map_or(0, |idx| idx + 1);
        let mut tier1_followups: Vec<String> = Vec::new();
        let mut last_assistant_text = String::new();
        let mut tool_labels: Vec<String> = Vec::new();
        for entry in &mut self.ask.turns[scan_from..] {
            match &mut entry.turn {
                Turn::Assistant(text) => {
                    let no_think = crate::ai_thinking::strip_simulated_thinking(text);
                    let (cleaned, extracted) = extract_followups(&no_think);
                    *text = cleaned;
                    if !extracted.is_empty() {
                        tier1_followups = extracted;
                    }
                    if !text.trim().is_empty() {
                        last_assistant_text = text.clone();
                    }
                }
                Turn::Tool(tool) => tool_labels.push(tool.label.clone()),
                _ => {}
            }
        }
        let user_prompt = last_user_idx
            .and_then(|idx| match &self.ask.turns[idx].turn {
                Turn::User { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap_or_default();
        if normal_done {
            self.record_grounding_warning();
            self.ask.watchdog.end_question();
        }
        let privacy = self.privacy_options();
        self.ask.reconcile_status(&privacy);
        self.ask.sync_chat_log(&privacy);
        let is_error = matches!(self.ask.status, Some((_, true)));
        if normal_done
            && self.ask.followups_enabled
            && !is_error
            && last_user_idx.is_some()
            && !last_assistant_text.trim().is_empty()
        {
            self.populate_followups(
                ctx,
                &user_prompt,
                &last_assistant_text,
                &tool_labels,
                tier1_followups,
                &privacy,
            );
        }
        if let Some(at) = self.agent.open_after.take()
            // A screenshot of a question (UMALORD_ASK) shows the chat.
            && !self.debug_asked
        {
            self.open_at(ctx, &at);
        }
        self.save_ask_history();
    }

    fn populate_followups(
        &mut self,
        ctx: &egui::Context,
        user_prompt: &str,
        assistant_text: &str,
        tool_labels: &[String],
        tier1: Vec<String>,
        privacy: &crate::ai_security::PrivacyOptions,
    ) {
        self.ask.clear_followups();
        if tier1.len() >= FOLLOWUP_MAX_COUNT {
            self.ask.followups = tier1.into_iter().take(FOLLOWUP_MAX_COUNT).collect();
            return;
        }
        let lang = crate::lang::current();
        let fallback =
            deterministic_followups(user_prompt, assistant_text, tool_labels, &self.kb, lang);
        let cap = crate::ai_security::session_token_cap();
        let spent = self.ask.tokens_in + self.ask.tokens_out;
        let cap_ok = cap == 0 || spent < cap;
        let provider = if !cfg!(test) && cap_ok {
            crate::inheritance::detect_ai_provider(self)
        } else {
            None
        };
        let Some(provider) = provider else {
            self.ask.followups = merge_followups(tier1, Vec::new(), fallback);
            return;
        };
        let is_loopback_ollama = match &provider {
            crate::inheritance::AiProviderConfig::Ollama { base_url, .. } => {
                crate::ask_opencode::validate_ollama_url(base_url, false).is_ok()
            }
            _ => false,
        };
        let scrub = |raw: &str| {
            if is_loopback_ollama {
                raw.to_string()
            } else {
                privacy.apply(raw)
            }
        };
        let user_excerpt = truncate_chars_clean(&scrub(user_prompt), FOLLOWUP_USER_EXCERPT_CHARS);
        let answer_excerpt =
            truncate_chars_clean(&scrub(assistant_text), FOLLOWUP_ANSWER_EXCERPT_CHARS);
        let lang_name = response_language_label(lang);
        let system = format!(
            "Generate exactly 3 short, specific follow-up prompts for an Uma Musume assistant chat in {lang_name}. Respond with strict JSON only: {{\"suggestions\":[\"...\",\"...\",\"...\"]}}. Each item must be <= 120 characters, actionable, directly tied to the user's last question and assistant answer, and keep official Uma Musume names and standard game terms in English."
        );
        let user = format!(
            "Last user question:\n{user_excerpt}\n\nLast assistant answer:\n{answer_excerpt}"
        );
        let generation = self.ask.followups_gen;
        let (tx, rx) = channel();
        let wake = ctx.clone();
        self.ask.followups_rx = Some((generation, rx));
        let tier1_bg = tier1.clone();
        let fallback_bg = fallback.clone();
        let spawned = std::thread::Builder::new()
            .name("umayu-followups".into())
            .spawn(move || {
                let ai_items = crate::inheritance::ai_request_text_with_limit(
                    &provider,
                    &system,
                    &user,
                    FOLLOWUP_MAX_TOKENS,
                    FOLLOWUP_TIMEOUT_SECS,
                )
                .ok()
                .map(|raw| parse_followups_body(&raw))
                .unwrap_or_default();
                let merged = merge_followups(tier1_bg, ai_items, fallback_bg);
                let _ = tx.send(merged);
                wake.request_repaint();
            });
        if spawned.is_err() {
            self.ask.followups_rx = None;
            self.ask.followups = merge_followups(tier1, Vec::new(), fallback);
        }
    }

    fn followups_poll(&mut self, ctx: &egui::Context) {
        let Some((generation, rx)) = self.ask.followups_rx.as_ref() else {
            return;
        };
        let generation = *generation;
        match rx.try_recv() {
            Ok(items) => {
                self.ask.followups_rx = None;
                if generation == self.ask.followups_gen && self.ask.followups_enabled {
                    self.ask.followups = items.into_iter().take(FOLLOWUP_MAX_COUNT).collect();
                    self.save_ask_history();
                    ctx.request_repaint();
                }
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.ask.followups_rx = None;
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
    }

    /// Deterministic post-turn grounding check: flags unverified simulation claims, unknown IDs,
    /// truncated replies and empty replies after tool rounds.
    fn record_grounding_warning(&mut self) {
        let since = self
            .ask
            .turns
            .iter()
            .rposition(|entry| matches!(entry.turn, Turn::User { .. }))
            .map_or(0, |i| i + 1);
        let mut text = String::new();
        for entry in &self.ask.turns[since..] {
            if let Turn::Assistant(chunk) = &entry.turn {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(chunk);
            }
        }
        let facts = self.ask.watchdog.grounding_facts(&text);
        let kb = &self.kb;
        let issues = crate::ask_watchdog::audit_grounding(&facts, |id| {
            kb.umas.contains_key(&id) || kb.cards.contains_key(&id) || kb.skills.contains_key(&id)
        });
        if !issues.is_empty() {
            self.ask
                .push_turn(Turn::Notice(WatchNotice::GroundingWarning { issues }));
        }
    }

    /// Stop the answer: the stream, the running jobs, and the tool calls left (they get "Stopped"
    /// results, so the transcript stays valid).
    pub(crate) fn stop_answer(&mut self, ctx: &egui::Context) {
        if let Some(s) = self.ask.stream.take() {
            s.cancel.cancel();
            // Drop what streamed of the unfinished turn: it never reached the transcript.
            let mut gone: Vec<usize> = s.turns.values().copied().collect();
            gone.sort_unstable();
            for i in gone.into_iter().rev() {
                if i < self.ask.turns.len() {
                    self.ask.remove_turn(i);
                }
            }
        }
        let calls = std::mem::take(&mut self.ask.calls);
        if !calls.is_empty() {
            let mut results = Vec::new();
            for c in calls {
                if let CallState::Waiting(w) = c.state {
                    self.agent_cancel(w);
                }
                let v = match c.state {
                    CallState::Ready(v) => v,
                    _ => {
                        if let Some(entry) = self.ask.turns.get_mut(c.turn)
                            && let Turn::Tool(t) = &mut entry.turn
                        {
                            t.state = ToolState::Failed(Card {
                                summary: t!("Stopped.").into(),
                                ..Default::default()
                            });
                        }
                        json!({"type": "tool_result", "tool_use_id": c.id, "is_error": true, "content": "Stopped by the user."})
                    }
                };
                results.push(v);
            }
            self.ask
                .messages
                .push(json!({"role": "user", "content": results}));
        }
        if let Some(mut child) = self
            .ask
            .oc
            .child
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            child.terminate();
        }
        self.ask.status = Some((t!("Stopped.").into(), true));
        self.ask.clear_followups();
        self.ask.think_parser.reset();
        self.ask.stream_thinking_turn = None;
        self.ask.watchdog.abort_question();
        self.finish_question(ctx);
    }

    /// Abort the request in flight and kill OpenCode, if running (the window is closing).
    pub(crate) fn stop_ask_processes(&mut self) {
        self.ask.begin_ai_shutdown().finish();
    }

    /// What a cloud model may be told, from Settings → AI assistant: secrets and local paths
    /// scrubbed before anything leaves the app, plus the trainer's name when asked to hide it.
    pub(crate) fn privacy_options(&self) -> crate::ai_security::PrivacyOptions {
        crate::ai_security::PrivacyOptions::from_settings(|| self.profile_name())
    }

    pub(crate) fn submit_question(&mut self, ctx: &egui::Context, q: String) {
        let caps = self.ask_capabilities();
        self.prune_pending_attachments(&caps);
        let attachments = std::mem::take(&mut self.ask.attachments);
        let metas: Vec<crate::ask_media::AttachmentMeta> =
            attachments.iter().map(|a| a.meta.clone()).collect();
        let paths: Vec<PathBuf> = attachments.iter().filter_map(|a| a.path.clone()).collect();
        let local_backend = matches!(self.ask.backend, Backend::OpenCode | Backend::Ollama);
        let privacy = self.privacy_options();
        let media_blocks = if local_backend {
            Vec::new()
        } else {
            match crate::ask_media::transcript_blocks(&attachments, |text| privacy.apply(text)) {
                Ok(blocks) => blocks,
                Err(error) => {
                    self.ask.attach_error = Some(error);
                    self.ask.attachments = attachments;
                    return;
                }
            }
        };
        self.ask.clear_followups();
        self.ask.last_question = Some(q.clone());
        self.ask.last_files = paths.clone();
        self.ask.watchdog.begin_question(Instant::now());
        self.ask.ensure_conversation_id();
        self.ask.push_turn(Turn::User {
            text: q.clone(),
            attachments: metas,
        });
        self.ask.sync_chat_log(&privacy);
        self.ask.activity.clear();
        self.ask.status = None;
        self.agent.sims = 0;
        self.agent.web_searches = 0;
        self.agent.last_web_sources.clear();
        self.agent.gemini_search_fallback = false;
        self.ask.pending_turn_sources.clear();
        self.agent.open_after = None;
        if local_backend {
            self.ask.pending_user_rollback = None;
            self.ask.last_cloud_blocks = None;
            self.send_opencode(ctx, q, paths);
            if self.ask.oc.rx.is_none() {
                self.ask.watchdog.abort_question();
            }
            return;
        }
        // The question travels scrubbed; the chat keeps exactly what the user typed.
        let mut blocks = media_blocks;
        blocks.push(json!({"type": "text", "text": privacy.apply(&q)}));
        blocks.push(json!({
            "type": "text",
            "text": privacy.apply(&self.app_state_note())
        }));
        self.ask.last_cloud_blocks = Some(blocks.clone());
        // After a refusal or a stopped tool loop the transcript already ends with a user message;
        // add the question to it rather than starting a second one.
        self.ask.append_cloud_user_blocks(blocks);
        self.ask.rounds = 0;
        self.ask.started = Some(Instant::now());
        self.send_request(ctx);
        if self.ask.stream.is_none() {
            self.ask.rollback_pending_user_message();
            self.ask.watchdog.abort_question();
        }
    }

    /// Open a page from a chat card or `open_page`.
    pub(crate) fn open_at(&mut self, ctx: &egui::Context, at: &OpenAt) {
        use crate::{CareerTab, CollectionTab, Jump, Tab};
        match at {
            OpenAt::Home => self.tab = Tab::Home,
            OpenAt::Plan => self.go_career(CareerTab::Plan),
            OpenAt::Race => self.go_career(CareerTab::Race),
            OpenAt::Results(i) => {
                self.show_results_log(*i);
                self.go_career(CareerTab::Results);
            }
            OpenAt::Uma(id) => self.jump.set(Some(Jump::Uma(*id))),
            OpenAt::Card(id) => self.jump.set(Some(Jump::Card(*id))),
            OpenAt::Skill(id) => self.jump.set(Some(Jump::Skill(*id))),
            OpenAt::Umas | OpenAt::Cards | OpenAt::Skills => {
                self.tab = Tab::Collection;
                self.collection_tab = match at {
                    OpenAt::Umas => CollectionTab::Umas,
                    OpenAt::Cards => CollectionTab::Cards,
                    _ => CollectionTab::Skills,
                };
            }
            OpenAt::CardGallery => self.tab = Tab::CardGallery,
            OpenAt::DraftPlan | OpenAt::DraftRace => {
                let r = self.open_bridge_draft(ctx, *at == OpenAt::DraftRace);
                self.toast_result(r);
            }
        }
    }

    // -----------------------------------------------------------------------
    // OpenCode

    fn send_opencode(&mut self, ctx: &egui::Context, q: String, files: Vec<PathBuf>) {
        let (Some(exe), Some(root)) = (self.ask.oc.exe.clone(), self.root.clone()) else {
            self.ask.status = Some((
                t!("OpenCode isn't installed: tools/opencode/opencode.exe is missing.").into(),
                true,
            ));
            return;
        };
        // A local model is only reachable through OpenCode, which needs to be told which one.
        let local = self.ask.backend == Backend::Ollama;
        if local && self.ask.ollama.model.trim().is_empty() {
            self.ask.status = Some((
                t!("No Ollama model selected yet: open Settings → AI assistant, then Test & Refresh models.")
                    .into(),
                true,
            ));
            return;
        }
        // Whether the model actually runs here: a saved URL is re-checked before every question,
        // so a server that isn't this machine never receives the prompt unless the user opted in.
        let mut loopback = true;
        if local {
            match crate::ask_opencode::validate_ollama_url(
                &self.ask.ollama.base_url,
                crate::ai_security::ollama_allow_remote(),
            ) {
                Ok((url, is_loopback)) => {
                    loopback = is_loopback;
                    if url != self.ask.ollama.base_url {
                        crate::settings::set("ollama_base_url", json!(url));
                        self.ask.ollama.base_url = url;
                    }
                }
                Err(e) => {
                    self.ask.status = Some((e, true));
                    return;
                }
            }
        }
        self.write_digest();
        let bridge = crate::agent::bridge::dir();
        if let Some(dir) = &bridge {
            if self.ask.oc.session.is_none() {
                // A new conversation starts without the last one's draft.
                crate::agent::bridge::clear(dir);
            }
            let _ = std::fs::create_dir_all(dir);
        }
        self.ask.oc.draft_seen = bridge.as_deref().and_then(crate::agent::bridge::draft_time);
        self.ask.oc.plans_before = self.plan_times();
        let ctx = ctx.clone();
        self.ask.oc.answer_open = false;
        self.ask.think_parser.reset();
        self.ask.stream_thinking_turn = None;
        let lang = crate::lang::current();
        let local_config = local.then(|| self.ask.ollama.caller());
        // A loopback Ollama is the one backend whose prompt leaves the app unchanged; OpenCode's
        // free models are cloud models, and so is an Ollama server the user pointed elsewhere.
        let question = if local && loopback {
            q
        } else {
            self.privacy_options().apply(&q)
        };
        let mcp = std::env::current_exe().ok().map(|exe| {
            crate::ask_opencode::opencode_config(
                &exe,
                &root,
                bridge.as_deref(),
                local_config.as_ref(),
                lang,
            )
        });
        let model = if local {
            format!(
                "ollama/{}",
                crate::ask_opencode::ollama_tag(&self.ask.ollama.model)
            )
        } else {
            self.ask.oc.model.clone()
        };
        let eff_think = self.ask.active_effective_thinking();
        let thinking_directive = crate::ai_thinking::chat_thinking_directive(
            eff_think,
            self.ask.thinking.depth,
            lang,
        );
        let search_directive = crate::ai_search::hybrid_search_prompt_directive(
            self.ask.active_effective_search(),
            lang,
        );
        self.ask.oc.rx = Some(crate::ask_opencode::ask(
            exe,
            root,
            model,
            self.ask.oc.session.clone(),
            // The language directive travels with the turn, so `Turn::User` keeps the clean text.
            crate::ask_opencode::format_prompt_for_turn(
                &question,
                lang,
                self.ask.followups_enabled,
                thinking_directive.as_deref(),
                search_directive.as_deref(),
            ),
            files,
            mcp,
            eff_think.uses_native(),
            self.ask.oc.child.clone(),
            move || ctx.request_repaint(),
        ));
        self.ask.status = None;
    }

    /// When each plan in plans/ was last written.
    fn plan_times(&self) -> HashMap<PathBuf, SystemTime> {
        let Some(root) = &self.root else {
            return HashMap::new();
        };
        std::fs::read_dir(root.join("plans"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
            .filter(|(p, _)| {
                p.extension().is_some_and(|x| x == "md")
                    && !p
                        .file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with('_'))
            })
            .collect()
    }

    /// Plans the assistant saved since the question started: a toast with Open for each.
    fn check_saved_plans(&mut self) {
        let now = self.plan_times();
        let mut changed: Vec<PathBuf> = now
            .iter()
            .filter(|(p, t)| self.ask.oc.plans_before.get(*p) != Some(*t))
            .map(|(p, _)| p.clone())
            .collect();
        if changed.is_empty() {
            return;
        }
        changed.sort();
        for path in changed {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let title = text
                .lines()
                .find_map(|l| l.strip_prefix("# "))
                .unwrap_or_default()
                .to_string();
            self.toast_action(
                tf!("The assistant saved '{}'", title),
                crate::ui_util::ToastKind::Success,
                t!("Open"),
                crate::ui_util::ToastAction::OpenPlan(path),
            );
        }
        self.ask.oc.plans_before = now;
        self.planner.refresh_files(self.root.as_deref());
        self.home_dirty();
    }

    /// While OpenCode answers: show the server's approval questions, collect its page requests,
    /// note a new draft, and toast plans it saved.
    fn bridge_poll(&mut self, ctx: &egui::Context, done: bool) {
        let Some(dir) = crate::agent::bridge::dir() else {
            return;
        };
        if !done
            && self
                .ask
                .oc
                .scanned
                .is_some_and(|t| t.elapsed() < Duration::from_millis(300))
        {
            return;
        }
        self.ask.oc.scanned = Some(Instant::now());
        for p in crate::agent::bridge::pending_approvals(&dir) {
            if !self.ask.oc.shown.insert(p.id) {
                continue;
            }
            let spec = crate::agent::find(&p.tool);
            let auto = (p.tool == "save_plan" && self.ask.auto_save)
                || (p.tool == "log_result" && self.ask.auto_log);
            let state = if auto {
                crate::agent::bridge::answer(&dir, p.id, true);
                ToolState::Done(Card {
                    summary: tf!("{} (allowed in Settings)", p.question.trim_end_matches('?')),
                    ..Default::default()
                })
            } else {
                ToolState::Asking(p.question.clone(), Some(p.id))
            };
            self.ask.push_turn(Turn::Tool(ToolTurn {
                icon: spec.map_or_else(|| "✏".to_string(), |s| s.icon.to_string()),
                label: spec.map_or(p.tool.clone(), |s| s.label.to_string()),
                state,
            }));
        }
        for at in crate::agent::bridge::take_ui_requests(&dir) {
            self.agent.open_after = Some(at);
        }
        let draft = crate::agent::bridge::draft_time(&dir);
        if draft.is_some() && draft != self.ask.oc.draft_seen {
            self.ask.oc.draft_seen = draft;
            if let Some(d) = crate::agent::bridge::read_draft(&dir) {
                let trainee = d
                    .plan
                    .trainee
                    .and_then(|t| self.kb.umas.get(&t))
                    .map_or(t!("no trainee yet").to_string(), |u| {
                        format!("{} [{}]", u.name, u.outfit)
                    });
                let title = if d.plan.title.is_empty() {
                    d.plan.purpose.label().to_string()
                } else {
                    d.plan.title.clone()
                };
                let mut card = Card {
                    summary: tf!(
                        "{} · {} · {} cards · {} skills",
                        title,
                        trainee,
                        d.plan.deck.iter().flatten().count() + usize::from(d.plan.friend.is_some()),
                        d.plan.skills.len()
                    ),
                    ..Default::default()
                };
                card.visual = {
                    let cards: Vec<u32> = d.plan.deck.iter().flatten().copied().collect();
                    let friend = d.plan.friend;
                    if cards.is_empty() && friend.is_none() {
                        Visual::None
                    } else {
                        Visual::Deck { cards, friend }
                    }
                };
                card.open.push(OpenAt::DraftPlan);
                if d.compared {
                    card.open.push(OpenAt::DraftRace);
                }
                // One card for the draft in this answer, kept last: the newest replaces it.
                let since = self
                    .ask
                    .turns
                    .iter()
                    .rposition(|entry| matches!(entry.turn, Turn::User { .. }))
                    .map_or(0, |i| i + 1);
                if let Some(old) = self.ask.turns[since..]
                    .iter()
                    .position(|entry| {
                        matches!(&entry.turn, Turn::Tool(x) if x.label == DRAFT_CARD)
                    })
                {
                    self.ask.remove_turn(since + old);
                }
                self.ask.push_turn(Turn::Tool(ToolTurn {
                    icon: "📋".into(),
                    label: DRAFT_CARD.into(),
                    state: ToolState::Done(card),
                }));
            }
        }
        if done
            || self
                .ask
                .oc
                .plans_scanned
                .is_none_or(|t| t.elapsed() > Duration::from_secs(2))
        {
            self.ask.oc.plans_scanned = Some(Instant::now());
            self.check_saved_plans();
        }
        ctx.request_repaint_after(Duration::from_millis(300));
    }

    pub(crate) fn start_opencode_install(&mut self, ctx: &egui::Context) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let ctx = ctx.clone();
        self.ask.oc.install_error = None;
        self.ask.oc.install_progress = 0;
        self.ask.oc.install_rx = Some(crate::ask_opencode::install(
            crate::ask_opencode::install_dir(&root),
            move || ctx.request_repaint(),
        ));
    }

    /// Download card shown while OpenCode isn't installed.
    pub(crate) fn opencode_install_ui(&mut self, ui: &mut egui::Ui) {
        use crate::ask_opencode::{RELEASE, REPO_SLUG, ZIP_NAME, ZIP_SHA256, ZIP_SIZE};
        let p = pal(ui);
        let mb = |b: u64| b as f32 / 1_048_576.0;
        ui.label(semibold(t!("OpenCode isn't installed yet"), 16.0));
        ui.label(
            RichText::new(t!(
                "It answers your questions for free, with no key and no account, and it is what runs a local Ollama model with UmaYu's own tools."
            ))
            .color(p.weak),
        );
        ui.add_space(6.0);
        if self.ask.oc.install_rx.is_some() {
            let done = self.ask.oc.install_progress;
            let bar = egui::ProgressBar::new((done as f32 / ZIP_SIZE as f32).min(1.0))
                .text(tf!(
                    "Downloading… {} / {} MB",
                    format!("{:.1}", mb(done)),
                    format!("{:.1}", mb(ZIP_SIZE))
                ))
                .desired_width(ui.available_width().min(420.0));
            ui.add(bar);
        } else {
            let button = crate::ui_util::primary_button(
                ui,
                tf!(
                    "⬇ Download OpenCode ({} MB)",
                    format!("{:.0}", mb(ZIP_SIZE))
                ),
                14.0,
            )
            .min_size(vec2(240.0, 36.0));
            if ui.add_enabled(self.root.is_some(), button).clicked() {
                let ctx = ui.ctx().clone();
                self.start_opencode_install(&ctx);
            }
        }
        if let Some(err) = &self.ask.oc.install_error {
            ui.label(RichText::new(err).color(pal(ui).warn));
        }
        ui.add_space(4.0);
        egui::CollapsingHeader::new(t!("📦 Download source & integrity"))
            .default_open(true)
            .show(ui, |ui| {
                ui.label(
                    RichText::new(tf!(
                        "OpenCode CLI {} — the open-source runner behind opencode.ai, from github.com/{}. UmaYu uses it for the free OpenCode models and for local Ollama models.",
                        RELEASE,
                        REPO_SLUG
                    ))
                    .size(11.5)
                    .color(p.weak),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(t!("Release page:")).size(11.5).color(p.weak));
                    let url = crate::ask_opencode::release_tag_url();
                    crate::ui_util::web_link(ui, &format!("anomalyco/opencode {RELEASE}"), &url);
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(t!("Asset:")).size(11.5).color(p.weak));
                    ui.label(RichText::new(ZIP_NAME).monospace().size(11.0));
                    ui.label(RichText::new("·").size(11.5).color(p.weak));
                    ui.label(RichText::new(t!("Installs to:")).size(11.5).color(p.weak));
                    ui.label(RichText::new("tools\\opencode\\opencode.exe").monospace().size(11.0));
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t!("SHA-256:")).size(11.5).color(p.weak));
                    let short: String = ZIP_SHA256.chars().take(16).collect();
                    ui.label(RichText::new(format!("{short}…")).monospace().size(11.0))
                        .on_hover_text(ZIP_SHA256);
                    if ui
                        .small_btn(t!("📋 Copy"))
                        .on_hover_text(t!("Copy the full hash"))
                        .clicked()
                    {
                        ui.ctx().copy_text(ZIP_SHA256.to_string());
                    }
                });
                ui.label(
                    RichText::new(t!("The download is checked against this hash and size before opencode.exe is written: a mismatch installs nothing."))
                        .size(11.0)
                        .color(p.weak),
                );
            });
        ui.add_space(4.0);
        if ui
            .small_btn(t!("🔄 Check again"))
            .on_hover_text(t!(
                "For an opencode.exe you downloaded from GitHub yourself, into tools\\opencode or onto PATH."
            ))
            .clicked()
        {
            let exe = crate::ask_opencode::find_exe(self.root.as_deref());
            let found = exe.is_some();
            self.ask.oc.exe = exe.clone();
            if let (Some(exe), Some(root)) = (exe, self.root.clone()) {
                self.ask.oc.models_rx = Some(crate::ask_opencode::list_models(exe, root));
            }
            self.ask.status = Some(if found {
                (t!("OpenCode is installed. Ask away.").into(), false)
            } else {
                (
                    t!("Still no opencode.exe in tools\\opencode or on PATH.").into(),
                    true,
                )
            });
        }
    }

    fn opencode_poll(&mut self, ctx: &egui::Context) {
        use crate::ask_opencode::{InstallEvent, OcEvent};
        self.ollama_poll(ctx);
        if let Some(rx) = &self.ask.oc.install_rx {
            for e in rx.try_iter().collect::<Vec<_>>() {
                match e {
                    InstallEvent::Progress(n) => self.ask.oc.install_progress = n,
                    InstallEvent::Done(Ok(exe)) => {
                        self.ask.oc.install_rx = None;
                        if let Some(root) = self.root.clone() {
                            self.ask.oc.models_rx =
                                Some(crate::ask_opencode::list_models(exe.clone(), root));
                        }
                        self.ask.oc.exe = Some(exe);
                        self.ask.status =
                            Some((t!("OpenCode is installed. Ask away.").into(), false));
                    }
                    InstallEvent::Done(Err(e)) => {
                        self.ask.oc.install_rx = None;
                        self.ask.oc.install_error = Some(e);
                    }
                }
            }
        }
        if let Some(rx) = &self.ask.oc.reset_rx
            && let Ok(result) = rx.try_recv()
        {
            self.ask.oc.reset_rx = None;
            self.ask.status = Some(match result {
                Ok(true) => (
                    t!("OpenCode session database reset. The next question starts a fresh conversation.")
                        .to_string(),
                    false,
                ),
                Ok(false) => (
                    t!("OpenCode session database is already empty; nothing to reset.").to_string(),
                    false,
                ),
                Err(e) => (e, true),
            });
        }
        if let Some(rx) = &self.ask.oc.models_rx
            && let Ok(result) = rx.try_recv()
        {
            self.ask.oc.models_rx = None;
            match result {
                Ok(models) => {
                    if !models.contains(&self.ask.oc.model) {
                        let fallback = models
                            .iter()
                            .find(|m| m.as_str() == crate::ask_opencode::DEFAULT_MODEL)
                            .or(models.first());
                        self.ask.oc.model = fallback.cloned().unwrap_or_default();
                    }
                    self.ask.oc.models = models;
                }
                Err(e) => {
                    self.ask.status = Some((tf!("Couldn't list OpenCode models: {}", e), true))
                }
            }
        }
        let Some(rx) = &self.ask.oc.rx else { return };
        let events: Vec<OcEvent> = rx.try_iter().collect();
        let now = Instant::now();
        for e in events {
            match e {
                OcEvent::Session(s) => {
                    self.ask.watchdog.note_event(now);
                    self.ask.oc.session = Some(s);
                }
                OcEvent::SessionReset => {
                    self.ask.watchdog.note_event(now);
                    // The isolated database was moved aside, so the old session id is gone.
                    self.ask.oc.session = None;
                    self.ask.status = Some((
                        t!("UmaYu's OpenCode session database was reset. The question ran again on a fresh database.")
                            .into(),
                        false,
                    ));
                }
                OcEvent::Tool(t) => {
                    self.ask.watchdog.note_tool_activity(now);
                    let fallback;
                    let input = if t.input.is_object() {
                        &t.input
                    } else {
                        fallback = json!({"target": &t.target});
                        &fallback
                    };
                    let verdict = self.ask.watchdog.record_tool_call(&t.tool, input);
                    self.ask.watchdog.record_tool_result(&t.tool, t.error);
                    if let Some(notice) = tool_loop_notice(&t.tool, &verdict) {
                        if matches!(notice, WatchNotice::ToolLoopBlocked { .. }) {
                            self.ask.push_turn(Turn::Notice(notice));
                        } else {
                            self.stop_opencode_with_notice(ctx, notice);
                            return;
                        }
                    }
                    self.ask
                        .activity
                        .push(format!("{} {}", t.tool, t.target).trim().to_string());
                    // The app's own tools get a card; file reads stay in the Lookups list.
                    if let Some(spec) =
                        crate::agent::find(&t.tool).filter(|_| t.tool.starts_with("umalord_"))
                    {
                        let summary = t
                            .output
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .map(|l| truncate(l, 110))
                            .unwrap_or_default();
                        let card = Card {
                            summary,
                            ..Default::default()
                        };
                        let state = if t.error {
                            ToolState::Failed(card)
                        } else {
                            ToolState::Done(card)
                        };
                        self.ask.push_turn(Turn::Tool(ToolTurn {
                            icon: spec.icon.to_string(),
                            label: spec.label.to_string(),
                            state,
                        }));
                        self.ask.oc.answer_open = false;
                        self.ask.stream_thinking_turn = None;
                    }
                }
                OcEvent::Thinking(t) => {
                    self.ask.watchdog.note_thinking(now);
                    self.ask.append_thinking_turn(&t, false);
                }
                OcEvent::Tokens(i, o) => {
                    self.ask.watchdog.note_event(now);
                    self.ask.tokens_in += i;
                    self.ask.tokens_out += o;
                }
                OcEvent::Text(t) => {
                    let pieces = if self.ask.active_effective_thinking()
                        != crate::ai_thinking::EffectiveThinking::Off
                    {
                        self.ask.think_parser.push(&t)
                    } else {
                        vec![crate::ai_thinking::ThinkChunk::Answer(t)]
                    };
                    let mut first_answer = true;
                    for piece in pieces {
                        match piece {
                            crate::ai_thinking::ThinkChunk::Thinking(chunk) => {
                                self.ask.watchdog.note_thinking(now);
                                self.ask.append_thinking_turn(&chunk, true);
                            }
                            crate::ai_thinking::ThinkChunk::Answer(chunk) => {
                                let append = self.ask.oc.answer_open
                                    && matches!(
                                        self.ask.turns.last().map(|entry| &entry.turn),
                                        Some(Turn::Assistant(_))
                                    );
                                let sep = if append && first_answer { "\n\n" } else { "" };
                                let feed = if !sep.is_empty() {
                                    format!("{sep}{chunk}")
                                } else {
                                    if !append {
                                        self.ask.watchdog.reset_text_guard();
                                    }
                                    chunk
                                };
                                first_answer = false;
                                let hit = self.ask.watchdog.note_text(now, &feed);
                                match self.ask.turns.last_mut().map(|entry| &mut entry.turn) {
                                    Some(Turn::Assistant(last)) if append => last.push_str(&feed),
                                    _ => {
                                        self.ask.push_turn(Turn::Assistant(feed));
                                        self.ask.oc.answer_open = true;
                                    }
                                }
                                if let Some(hit) = hit {
                                    if let Some(Turn::Assistant(last)) =
                                        self.ask.turns.last_mut().map(|entry| &mut entry.turn)
                                    {
                                        truncate_tail_bytes(last, hit.trim_tail_bytes);
                                    }
                                    self.stop_opencode_with_notice(
                                        ctx,
                                        WatchNotice::LoopStopped { kind: hit.kind },
                                    );
                                    return;
                                }
                            }
                        }
                    }
                }
                OcEvent::Error(msg) => {
                    self.ask.watchdog.note_event(now);
                    self.ask.status = Some((tf!("OpenCode: {}", msg), true));
                }
                OcEvent::FatalError(msg) => {
                    self.ask.watchdog.note_event(now);
                    self.flush_think_parser(now);
                    self.ask.stream_thinking_turn = None;
                    self.ask.oc.rx = None;
                    self.ask.oc.answer_open = false;
                    if let Some(mut child) = self
                        .ask
                        .oc
                        .child
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .take()
                    {
                        child.terminate();
                    }
                    self.bridge_poll(ctx, true);
                    self.ask.watchdog.abort_question();
                    self.ask.status = Some((crate::ask_opencode::format_fatal_error(&msg), true));
                    self.finish_question(ctx);
                    ctx.request_repaint();
                    return;
                }
                OcEvent::Done(result) => {
                    self.ask.watchdog.note_event(now);
                    self.flush_think_parser(now);
                    self.ask.stream_thinking_turn = None;
                    self.ask.oc.rx = None;
                    self.bridge_poll(ctx, true);
                    if let Err(msg) = result {
                        self.ask.watchdog.abort_question();
                        self.ask.status = Some((msg, true));
                    } else if !self
                        .ask
                        .turns
                        .iter()
                        .rev()
                        .take_while(|entry| !matches!(entry.turn, Turn::User { .. }))
                        .any(|entry| matches!(entry.turn, Turn::Assistant(_)))
                        && self.ask.status.is_none()
                    {
                        self.ask.status = Some((t!("OpenCode finished without an answer. Try again or pick another model.").into(), true));
                    }
                    // Questions the server asked and nobody answered are moot now.
                    for entry in &mut self.ask.turns {
                        if let Turn::Tool(x) = &mut entry.turn
                            && matches!(x.state, ToolState::Asking(..))
                        {
                            x.state = ToolState::Failed(Card {
                                summary: t!("Not answered in time.").into(),
                                ..Default::default()
                            });
                        }
                    }
                    self.finish_question(ctx);
                    ctx.request_repaint();
                    return;
                }
            }
        }
        self.bridge_poll(ctx, false);
    }

    /// Take the Ollama probe's answer when it lands: the models found, or why none answered.
    fn ollama_poll(&mut self, ctx: &egui::Context) {
        let probed = self
            .ask
            .ollama
            .probe_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        if let Some(result) = probed {
            let o = &mut self.ask.ollama;
            o.probe_rx = None;
            o.probed = true;
            o.error = result.error;
            o.models = result.models;
            o.caps = result.capabilities;
            if !o.models.iter().any(|m| m.name == o.model) {
                o.model = o.models.first().map(|m| m.name.clone()).unwrap_or_default();
            }
            ctx.request_repaint();
        }
        let caps = self
            .ask
            .ollama
            .caps_rx
            .as_ref()
            .and_then(|(tag, rx)| rx.try_recv().ok().map(|r| (tag.clone(), r)));
        if let Some((tag, result)) = caps {
            let o = &mut self.ask.ollama;
            o.caps_rx = None;
            if tag == o.model {
                o.caps = result.capabilities;
            }
            ctx.request_repaint();
        }
    }

    // -----------------------------------------------------------------------
    // The tab

    pub(crate) fn ask_tab(&mut self, ui: &mut egui::Ui) {
        if self.ask.beta_ui {
            crate::ask_beta_ui::beta_tab(self, ui);
            return;
        }
        let p = pal(ui);
        let caps = self.ask_capabilities();
        self.prune_pending_attachments(&caps);
        egui::Panel::right("ask_settings")
            .resizable(false)
            .exact_size(if ui.available_width() < 1100.0 {
                240.0
            } else {
                300.0
            })
            .frame(crate::side_frame())
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.ask_settings(ui));
            });
        egui::Panel::bottom("ask_input").resizable(false).frame(egui::Frame::new().inner_margin(Margin::symmetric(18, 10))).show(ui, |ui| {
            self.vault_locked_banner(ui);
            let busy = self.ask_busy();
            let mut remove_index: Option<usize> = None;
            if !self.ask.attachments.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for (i, att) in self.ask.attachments.iter().enumerate() {
                        egui::Frame::new()
                            .fill(p.surface)
                            .stroke(Stroke::new(1.0, p.border))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(6, 4))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if let Some(texture) = &att.texture {
                                        ui.add(
                                            egui::Image::new((texture.id(), vec2(36.0, 36.0)))
                                                .corner_radius(CornerRadius::same(4)),
                                        );
                                    } else {
                                        ui.label(RichText::new(att.meta.kind.icon()).size(20.0));
                                    }
                                    ui.vertical(|ui| {
                                        ui.label(RichText::new(truncate(&att.meta.name, 22)).size(size::SM));
                                        ui.label(
                                            RichText::new(format!(
                                                "{} · {}",
                                                crate::ask_media::human_size(att.meta.bytes),
                                                t!(att.meta.kind.label())
                                            ))
                                            .size(size::XS)
                                            .color(p.weak),
                                        );
                                    });
                                    if ui
                                        .small_btn("✕")
                                        .on_hover_text(t!("Remove attachment"))
                                        .clicked()
                                    {
                                        remove_index = Some(i);
                                    }
                                });
                            });
                    }
                });
                ui.add_space(4.0);
            }
            if let Some(i) = remove_index && i < self.ask.attachments.len() {
                self.ask.attachments.remove(i);
            }
            if let Some(err) = &self.ask.attach_error {
                ui.label(RichText::new(err).size(12.5).color(p.warn));
                ui.add_space(4.0);
            }
            // A free model whose provider logs or trains on prompts gets a warning right where the
            // text is typed, not buried in Settings.
            if self.ask.backend == Backend::OpenCode
                && crate::ask_opencode::model_trains_on_data(&self.ask.oc.model)
            {
                ui.label(
                    RichText::new(t!(
                        "⚠ This model's provider may log or train on what you send: don't paste personal data."
                    ))
                    .size(12.5)
                    .color(p.warn),
                );
                ui.add_space(4.0);
            }
            egui::Frame::new().fill(p.surface).stroke(Stroke::new(1.0, p.border)).corner_radius(CornerRadius::same(14)).inner_margin(Margin::same(8)).show(ui, |ui| {
                let caps_note = t!(caps.note);
                let model_name = self.active_model_name();
                let extensions = crate::ask_media::supported_extensions(self.ask.backend, &caps)
                    .iter()
                    .map(|ext| format!(".{ext}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let pill_tip = if caps.any_media() {
                    tf!("{}: {} — accepts {}", model_name, caps_note, extensions)
                } else {
                    tf!("{}: {} — text only", model_name, caps_note)
                };
                let pill_text = if caps.any_media() {
                    let mut glyphs: Vec<&str> = Vec::new();
                    if caps.images {
                        glyphs.push("📷");
                    }
                    if caps.video {
                        glyphs.push("🎬");
                    }
                    if caps.documents {
                        glyphs.push("📄");
                    }
                    glyphs.join(" ")
                } else {
                    format!("📝 {}", t!("Text only"))
                };
                let pill_w = if caps.any_media() {
                    let count = [caps.images, caps.video, caps.documents]
                        .iter()
                        .filter(|on| **on)
                        .count() as f32;
                    count * 26.0 + 12.0
                } else {
                    92.0
                };
                let attach_w = if caps.any_media() { 34.0 } else { 0.0 };
                let trailing = 84.0 + pill_w + attach_w + 16.0;
                ui.horizontal(|ui| {
                    let editor_w = (ui.available_width() - trailing).max(100.0);
                    let edit = ui.add_sized(
                        [editor_w, 56.0],
                        egui::TextEdit::multiline(&mut self.ask.input).hint_text(t!("Ask about your account, or ask it to plan and simulate a career…  (Enter to send, Shift+Enter for a new line)")).frame(egui::Frame::new()),
                    );
                    let enter = edit.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                    let pill_fill = if caps.any_media() { p.accent.gamma_multiply(0.12) } else { p.surface };
                    let pill_border = if caps.any_media() { p.accent.gamma_multiply(0.45) } else { p.border };
                    let pill_color = if caps.any_media() { p.accent } else { p.weak };
                    egui::Frame::new()
                        .fill(pill_fill)
                        .stroke(Stroke::new(1.0, pill_border))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(&pill_text).size(13.0).color(pill_color))
                                    .sense(egui::Sense::hover()),
                            )
                        })
                        .inner
                        .on_hover_text(pill_tip);
                    if caps.any_media() {
                        let attach = ui.add_enabled(
                            !busy
                                && self.ask.attach_rx.is_none()
                                && self.ask.attachments.len() < crate::ask_media::MAX_ATTACHMENTS,
                            egui::Button::new(RichText::new("📎").size(16.0)).min_size(vec2(32.0, 40.0)),
                        );
                        if attach
                            .on_hover_text(t!("Attach images, videos or documents"))
                            .clicked()
                        {
                            let ctx = ui.ctx().clone();
                            self.start_attach_pick(&ctx, &caps);
                        }
                    }
                    if busy {
                        let stop = egui::Button::new(semibold(t!("■ Stop"), 14.0)).min_size(vec2(84.0, 40.0));
                        if ui.add(stop).on_hover_text(t!("Stop the answer and any simulation it started")).clicked() {
                            let ctx = ui.ctx().clone();
                            self.stop_answer(&ctx);
                        }
                        return;
                    }
                    let send = crate::ui_util::primary_button(ui, t!("Send ➤"), 14.0).min_size(vec2(84.0, 40.0));
                    if (ui.add(send).clicked() || enter) && !self.ask.input.trim().is_empty() {
                        let q = self.ask.input.trim().to_string();
                        self.ask.input.clear();
                        let ctx = ui.ctx().clone();
                        self.submit_question(&ctx, q);
                    }
                });
            });
        });
        let mut actions: Vec<ChatAction> = Vec::new();
        let turns = std::mem::take(&mut self.ask.turns);
        egui::CentralPanel::default().frame(crate::page_frame()).show(ui, |ui| {
            crate::ui_util::page_header(
                ui,
                t!("💬 Ask"),
                t!("Ask in plain English, like you'd ask a friend who knows the game. It answers from your roster and the game data, and can plan and simulate careers for you."),
                |_| {},
            );
            // An empty chat starts at the top; a conversation follows its newest line.
            egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(!turns.is_empty()).show(ui, |ui| {
                // Cap, never widen: set_max_width alone can make the column wider than the
                // panel, and everything centred or wrapped in it then runs off screen.
                ui.set_max_width(ui.available_width().min(920.0));
                let needs_install = matches!(self.ask.backend, Backend::OpenCode | Backend::Ollama)
                    && self.ask.oc.exe.is_none();
                if turns.is_empty() && needs_install {
                    ui.add_space(40.0);
                    ui.vertical_centered(|ui| {
                        ui.set_max_width(ui.available_width().min(520.0));
                        crate::ui_util::card(ui, |ui| self.opencode_install_ui(ui));
                    });
                } else if turns.is_empty() {
                    // Fit the visible width: a long suggestion would widen the column off screen.
                    let w = (ui.clip_rect().width() - 24.0).clamp(280.0, 620.0);
                    ui.vertical_centered(|ui| {
                        ui.set_max_width(w);
                        ui.add_space(24.0);
                        if crate::theme::chibi() == crate::theme::Chibi::Off {
                            ui.label(RichText::new("💬").size(44.0).color(p.weak));
                        } else {
                            crate::ui_util::chibi(ui, 5, 110.0);
                        }
                        ui.label(semibold(t!("What do you want to know?"), 20.0));
                        let who = match self.ask.backend {
                            Backend::OpenCode => t!("A free model (via OpenCode)"),
                            Backend::Ollama => t!("A model on your own PC (via Ollama)"),
                            Backend::ClaudeApi => "Claude",
                            Backend::GoogleApi => "Google Gemini",
                            Backend::CommandCode => "Command Code",
                        };
                        ui.label(
                            RichText::new(tf!(
                                "{} looks things up in your roster, the uma.guide data, your plans and results, labels what is data and what is opinion, and can build a plan and race it in the simulator. You can undo every change it makes.",
                                who
                            ))
                            .color(p.weak),
                        );
                        if self.ask.backend == Backend::Ollama {
                            let (line, local) = self.ask.ollama_privacy();
                            ui.label(
                                RichText::new(line)
                                    .size(12.5)
                                    .color(if local { p.good } else { p.warn }),
                            );
                        }
                        ui.add_space(16.0);
                        ui.label(RichText::new(t!("Try one of these:")).size(12.5).color(p.weak));
                        for s in SUGGESTIONS {
                            let b = egui::Button::new(RichText::new(t!(s)).size(13.5)).wrap().corner_radius(CornerRadius::same(12)).min_size(vec2(w, 34.0));
                            if ui.add(b).clicked() {
                                // Send the text the user sees and clicked, not the English key.
                                actions.push(ChatAction::Ask(t!(s).to_string()));
                            }
                        }
                    });
                }
                let busy = self.ask_busy();
                for (i, entry) in turns.iter().enumerate() {
                    let turn = &entry.turn;
                    let id = entry.id.as_str();
                    ui.add_space(if matches!(turn, Turn::Tool(_) | Turn::Note(_) | Turn::Thinking { .. } | Turn::Notice(_)) { 4.0 } else { 10.0 });
                    match turn {
                        Turn::User { text, attachments } => {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                                egui::Frame::new()
                                    .fill(p.accent.gamma_multiply(0.18))
                                    .stroke(Stroke::new(1.0, p.accent.gamma_multiply(0.45)))
                                    .corner_radius(CornerRadius { nw: 14, ne: 4, sw: 14, se: 14 })
                                    .inner_margin(Margin::symmetric(14, 10))
                                    .show(ui, |ui| {
                                        ui.set_max_width(visible(ui, 620.0));
                                        ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                                            ui.label(text);
                                            if !attachments.is_empty() {
                                                ui.horizontal_wrapped(|ui| {
                                                    for att in attachments {
                                                        let chip = format!(
                                                            "{} {} · {}",
                                                            att.kind.icon(),
                                                            truncate(&att.name, 28),
                                                            crate::ask_media::human_size(att.bytes)
                                                        );
                                                        let chip_resp = ui.add(
                                                            egui::Label::new(
                                                                RichText::new(chip).size(size::XS).color(p.weak),
                                                            )
                                                            .sense(egui::Sense::hover()),
                                                        );
                                                        chip_resp.on_hover_text(&att.mime);
                                                    }
                                                });
                                            }
                                            ui.horizontal(|ui| {
                                                if crate::ui_util::id_tag(
                                                    ui,
                                                    &p,
                                                    id,
                                                    None,
                                                    t!("Copy message ID"),
                                                ) {
                                                    let short = crate::ask_history::short_id(id);
                                                    crate::ui_util::toast(
                                                        ui.ctx(),
                                                        tf!("Copied message ID: {}", short),
                                                        crate::ui_util::ToastKind::Success,
                                                    );
                                                }
                                            });
                                        });
                                    });
                            });
                        }
                        Turn::Assistant(text) => {
                            ui.horizontal_top(|ui| {
                                ui.label(RichText::new("✳").size(20.0).color(Color32::from_rgb(217, 119, 87)));
                                egui::Frame::new()
                                    .fill(p.surface)
                                    .stroke(Stroke::new(1.0, p.border))
                                    .corner_radius(CornerRadius { nw: 4, ne: 14, sw: 14, se: 14 })
                                    .inner_margin(Margin::symmetric(16, 12))
                                    .show(ui, |ui| {
                                        ui.set_width(visible(ui, 780.0));
                                        ui.vertical(|ui| {
                                            crate::ask_rich::render_assistant_markdown(
                                                self, ui, text, false, &mut actions,
                                            );
                                            ui.horizontal(|ui| {
                                                if crate::ui_util::id_tag(
                                                    ui,
                                                    &p,
                                                    id,
                                                    None,
                                                    t!("Copy message ID"),
                                                ) {
                                                    let short = crate::ask_history::short_id(id);
                                                    crate::ui_util::toast(
                                                        ui.ctx(),
                                                        tf!("Copied message ID: {}", short),
                                                        crate::ui_util::ToastKind::Success,
                                                    );
                                                }
                                            });
                                        });
                                    });
                            });
                        }
                        Turn::Note(text) => {
                            ui.horizontal_top(|ui| {
                                ui.add_space(30.0);
                                ui.add(egui::Label::new(RichText::new(tf!("💭 {}", text.trim())).size(size::SM).italics().color(p.weak)).wrap());
                                if crate::ui_util::id_tag(ui, &p, id, None, t!("Copy message ID")) {
                                    let short = crate::ask_history::short_id(id);
                                    crate::ui_util::toast(
                                        ui.ctx(),
                                        tf!("Copied message ID: {}", short),
                                        crate::ui_util::ToastKind::Success,
                                    );
                                }
                            });
                        }
                        Turn::Thinking { text, simulated } => {
                            if self.ask.thinking.show_in_chat {
                                let streaming = busy && i + 1 == turns.len();
                                let expanded = self.ask.thinking_expanded.contains(id);
                                if thinking_accordion_ui(
                                    ui,
                                    &p,
                                    id,
                                    text,
                                    *simulated,
                                    streaming,
                                    expanded,
                                    30.0,
                                    visible(ui, 780.0),
                                ) {
                                    self.ask.toggle_thinking_expanded(id);
                                }
                            }
                        }
                        Turn::Tool(t) => self.tool_card(ui, i, t, id, &mut actions),
                        Turn::Notice(notice) => {
                            watch_notice_ui(ui, notice, id, &mut actions, !busy);
                        }
                        Turn::Sources(sources) => {
                            sources_strip_ui(ui, &p, sources, 30.0);
                        }
                    }
                }
                if self.ask_busy() && !self.ask.calls.iter().any(|c| matches!(c.state, CallState::Asking)) {
                    ui.add_space(10.0);
                    let (line, frac) = self.busy_line();
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(line).color(p.weak));
                        if let Some(f) = frac {
                            ui.add(egui::ProgressBar::new(f).desired_width(160.0).show_percentage());
                        }
                    });
                }
                let status = self.ask.status.clone();
                let status_id = self.ask.status_id.clone();
                if let Some((msg, err)) = status {
                    ui.add_space(8.0);
                    // Every status line is redacted on the way out: an error from a provider can
                    // quote the request, and a key must never appear in the chat.
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(crate::ai_security::redact_secrets(&msg))
                                .color(if err { pal(ui).warn } else { pal(ui).good }),
                        );
                        if err
                            && let Some(id) = &status_id
                            && crate::ui_util::id_tag(ui, &p, id, None, t!("Copy message ID"))
                        {
                            let short = crate::ask_history::short_id(id);
                            crate::ui_util::toast(
                                ui.ctx(),
                                tf!("Copied message ID: {}", short),
                                crate::ui_util::ToastKind::Success,
                            );
                        }
                    });
                }
                if !busy
                    && self.ask.followups_enabled
                    && (!self.ask.followups.is_empty() || self.ask.followups_rx.is_some())
                {
                    followups_strip_ui(
                        ui,
                        &p,
                        &self.ask.followups,
                        self.ask.followups_rx.is_some(),
                        30.0,
                        visible(ui, 780.0),
                        false,
                        &mut actions,
                    );
                }
                ui.add_space(8.0);
            });
        });
        self.ask.turns = turns;
        let ctx = ui.ctx().clone();
        for a in actions {
            self.chat_action(&ctx, a);
        }
    }

    /// One tool call in the chat: what ran, a small picture of the result, and its buttons.
    fn tool_card(&mut self, ui: &mut egui::Ui, i: usize, t: &ToolTurn, id: &str, actions: &mut Vec<ChatAction>) {
        let p = pal(ui);
        let (border, fill) = match &t.state {
            ToolState::Asking(..) => (p.accent, p.accent.gamma_multiply(0.10)),
            ToolState::Failed(_) => (p.warn.gamma_multiply(0.6), p.surface),
            _ => (p.border, p.surface),
        };
        ui.horizontal_top(|ui| {
            ui.add_space(30.0);
            egui::Frame::new().fill(fill).stroke(Stroke::new(1.0, border)).corner_radius(CornerRadius::same(10)).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                // A set width: inside a row, a frame shrinks to its content, and the summary
                // (which truncates) and the buttons (which wrap) would squeeze to nothing.
                ui.set_width(visible(ui, 740.0));
                // The frame sits in a row: stack its contents.
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&t.icon).size(15.0));
                        ui.label(semibold(t!(&t.label), size::BODY));
                        match &t.state {
                            ToolState::Running => {
                                ui.spinner();
                            }
                            ToolState::Done(c) | ToolState::Failed(c) => {
                                let color = if matches!(t.state, ToolState::Failed(_)) { p.warn } else { p.weak };
                                ui.add(egui::Label::new(RichText::new(&c.summary).size(size::SM).color(color)).truncate());
                            }
                            ToolState::Asking(..) => {}
                        }
                        if crate::ui_util::id_tag(ui, &p, id, None, t!("Copy message ID")) {
                            let short = crate::ask_history::short_id(id);
                            crate::ui_util::toast(
                                ui.ctx(),
                                tf!("Copied message ID: {}", short),
                                crate::ui_util::ToastKind::Success,
                            );
                        }
                    });
                    match &t.state {
                        ToolState::Asking(question, _) => {
                            ui.add(egui::Label::new(RichText::new(question).size(size::BODY)).wrap());
                            ui.horizontal(|ui| {
                                if ui.add(crate::ui_util::primary_button(ui, t!("✔ Approve"), 13.5)).clicked() {
                                    actions.push(ChatAction::Answer(i, true));
                                }
                                if ui.button(t!("✖ Deny")).clicked() {
                                    actions.push(ChatAction::Answer(i, false));
                                }
                                ui.label(RichText::new(t!("Settings → AI assistant can allow plan saves and result logs without asking.")).size(size::XS).color(p.weak));
                            });
                        }
                        ToolState::Done(c) | ToolState::Failed(c) => {
                            if !c.visual.is_empty() {
                                self.card_visual(ui, &c.visual, actions);
                            }
                            let undo = c.undo.filter(|u| *u < self.agent.undo.len());
                            if !c.open.is_empty() || undo.is_some() {
                                ui.horizontal_wrapped(|ui| {
                                    for at in &c.open {
                                        if ui.small_btn(at.label()).clicked() {
                                            actions.push(ChatAction::Open(at.clone()));
                                        }
                                    }
                                    if let Some(u) = undo
                                        && ui.small_btn(t!("↶ Undo")).on_hover_text(t!("Put back the plan and Race sim as they were before this step (and every later step)")).clicked()
                                    {
                                        actions.push(ChatAction::Undo(u));
                                    }
                                });
                            }
                        }
                        ToolState::Running => {}
                    }
                });
            });
        });
    }

    fn deck_set_from_visual(
        &self,
        cards: &[u32],
        friend: Option<u32>,
    ) -> crate::agent::DeckSetVisual {
        use crate::agent::{DeckSetVisual, DeckSlotVisual};
        let p = &self.planner.plan;
        let slot = |id: u32, borrowed: bool| -> DeckSlotVisual {
            let owned = self.owned_card(id);
            let (lb, level, owned_flag) = match owned {
                Some(c) if !borrowed => (c.lb, c.level, true),
                Some(_) => {
                    let lb = 4u8;
                    let level = crate::data::Rarity::from_id(id).map_or(50, |r| r.max_level(lb));
                    (lb, level, true)
                }
                None => {
                    let lb = 4u8;
                    let level = crate::data::Rarity::from_id(id).map_or(50, |r| r.max_level(lb));
                    (lb, level, false)
                }
            };
            DeckSlotVisual {
                id,
                lb,
                level,
                owned: owned_flag,
                role_reason: String::new(),
                ..Default::default()
            }
        };
        DeckSetVisual {
            title: t!("Deck").to_string(),
            uma_id: p.trainee.unwrap_or(0),
            style: p.style,
            surface: p.surface,
            distance: p.distance,
            scenario: String::new(),
            inferred_goal: false,
            cards: cards.iter().map(|id| slot(*id, false)).collect(),
            friend: friend.map(|id| slot(id, true)),
            expected_stats: None,
            expected_sp: None,
            claim_basis: String::new(),
            ..Default::default()
        }
    }

    pub(crate) fn card_visual(
        &mut self,
        ui: &mut egui::Ui,
        v: &Visual,
        actions: &mut Vec<ChatAction>,
    ) {
        let p = pal(ui);
        match v {
            Visual::None => {}
            Visual::Deck { cards, friend } => {
                if cards.is_empty() && friend.is_none() {
                    return;
                }
                let set = self.deck_set_from_visual(cards, *friend);
                let _ = crate::deck_card_ui::draw_ingame_deck_set_scaled(
                    ui,
                    self,
                    &set,
                    false,
                    crate::deck_card_ui::ASK_DECK_SCALE,
                );
            }
            Visual::DeckSets(sets) => {
                for (i, set) in sets.iter().enumerate() {
                    if i > 0 {
                        ui.add_space(10.0);
                    }
                    if let Some(crate::deck_card_ui::DeckSetAction::Apply) =
                        crate::deck_card_ui::draw_ingame_deck_set_scaled(
                            ui,
                            self,
                            set,
                            true,
                            crate::deck_card_ui::ASK_DECK_SCALE,
                        )
                    {
                        actions.push(ChatAction::ApplyDeckSet(set.clone()));
                    }
                }
            }
            Visual::Verdict { line, gaps } => {
                ui.label(semibold(line, size::MD));
                let mut sorted = gaps.clone();
                sorted.sort_by(f64::total_cmp);
                ui.allocate_ui(vec2(360.0, 40.0), |ui| {
                    crate::charts::mini_hist(
                        ui,
                        &sorted,
                        crate::charts::uma_color(1, ui.visuals().dark_mode),
                        "L",
                        36.0,
                    )
                    .on_hover_text(t!("Uma 2's lead in every race, in lengths (simulation)"));
                });
            }
            Visual::Skills(ids) => {
                ui.horizontal_wrapped(|ui| {
                    for id in ids.iter().take(14) {
                        self.skill_link(ui, *id, false);
                    }
                    if ids.len() > 14 {
                        ui.label(
                            RichText::new(tf!("+{} more", ids.len() - 14))
                                .size(size::SM)
                                .color(p.weak),
                        );
                    }
                });
            }
            Visual::Bars(items) => {
                let items: Vec<(String, f64)> = items.iter().take(8).cloned().collect();
                ui.allocate_ui(vec2(520.0, 22.0 * items.len() as f32 + 6.0), |ui| {
                    crate::charts::hbars(ui, &items, "L", p.good, p.bad);
                });
            }
        }
    }

    pub(crate) fn chat_action(&mut self, ctx: &egui::Context, a: ChatAction) {
        match a {
            ChatAction::Ask(q) => self.submit_question(ctx, q),
            ChatAction::Open(at) => self.open_at(ctx, &at),
            ChatAction::Undo(u) => {
                let r = self.agent_undo(u);
                self.toast_result(r);
            }
            ChatAction::ApplyDeckSet(set) => match self.apply_deck_set(&set) {
                Ok(idx) => {
                    self.toast_action(
                        tf!("Applied {} to the Planner", set.title),
                        crate::ui_util::ToastKind::Success,
                        t!("↶ Undo"),
                        crate::ui_util::ToastAction::AgentUndo(idx),
                    );
                    self.go_career(crate::CareerTab::Plan);
                }
                Err(e) => self.toast(e, crate::ui_util::ToastKind::Error),
            },
            ChatAction::Answer(turn, yes) => {
                if let Some(entry) = self.ask.turns.get(turn)
                    && let Turn::Tool(t) = &entry.turn
                    && let ToolState::Asking(question, bridge) = &t.state
                {
                    if let (Some(id), Some(dir)) = (*bridge, crate::agent::bridge::dir()) {
                        // OpenCode's server waits for this file.
                        crate::agent::bridge::answer(&dir, id, yes);
                        let summary = if yes {
                            tf!("Approved: {}", question.trim_end_matches('?'))
                        } else {
                            t!("You declined.").to_string()
                        };
                        let card = Card {
                            summary,
                            ..Default::default()
                        };
                        if let Some(entry) = self.ask.turns.get_mut(turn)
                            && let Turn::Tool(t) = &mut entry.turn
                        {
                            t.state = if yes {
                                ToolState::Done(card)
                            } else {
                                ToolState::Failed(card)
                            };
                        }
                    } else {
                        self.ask.answer = Some((turn, yes));
                        self.advance_calls(ctx);
                    }
                }
            }
            ChatAction::Notice(action) => {
                if self.ask_busy() {
                    return;
                }
                match action {
                    NoticeAction::Retry => self.retry_last_request(ctx),
                    NoticeAction::ContinueCleanly => self.submit_question(
                        ctx,
                        t!("Continue from where you stopped. Do not repeat anything you already wrote.")
                            .to_string(),
                    ),
                    NoticeAction::Verify => self.submit_question(
                        ctx,
                        t!("Verify your previous answer with the tools: check every numeric ID against the game data, and run the relevant simulation before keeping any simulation claim. Correct anything that is not grounded.")
                            .to_string(),
                    ),
                }
            }
        }
    }

    /// The Ask tab's side panel: who answers (changed in Settings → AI assistant) and this
    /// conversation.
    fn ask_settings(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let busy = self.ask_busy();
        let new_chat = egui::Button::new(
            RichText::new(t!("✨ + New chat"))
                .strong()
                .color(p.on_accent),
        )
        .fill(p.accent)
        .min_size(vec2(ui.available_width(), 34.0));
        if ui
            .add_enabled(!busy, new_chat)
            .on_hover_text(t!("Start a new chat (Ctrl+N)"))
            .clicked()
        {
            self.start_new_chat();
        }
        ui.add_space(6.0);
        filter_heading(ui, t!("Answered by"));
        let (who, detail) = match self.ask.backend {
            Backend::OpenCode => (
                t!("🆓 OpenCode · free model"),
                self.ask
                    .oc
                    .model
                    .trim_start_matches("opencode/")
                    .to_string(),
            ),
            Backend::Ollama => (
                t!("🦙 Ollama · local model"),
                if self.ask.ollama.model.is_empty() {
                    t!("No Ollama model selected yet").to_string()
                } else {
                    self.ask.ollama.model.clone()
                },
            ),
            Backend::ClaudeApi => (
                t!("🔑 Claude API · your key"),
                MODELS[self.ask.model].1.to_string(),
            ),
            Backend::GoogleApi => (
                t!("✨ Google Gemini API · your key"),
                crate::ask_gemini::model_label(&self.ask.google.model),
            ),
            Backend::CommandCode => (
                t!("⚡ Command Code API · your key"),
                self.ask.commandcode.model_label(),
            ),
        };
        ui.label(semibold(who, 14.0));
        ui.label(RichText::new(detail).size(12.5).color(p.weak));
        if matches!(self.ask.backend, Backend::OpenCode | Backend::Ollama)
            && self.ask.oc.exe.is_none()
        {
            ui.label(
                RichText::new(t!(
                    "OpenCode isn't installed yet: the download is in the chat area."
                ))
                .size(12.5)
                .color(p.warn),
            );
        }
        if self.ask.backend == Backend::Ollama && self.ask.ollama.model.is_empty() {
            ui.label(
                RichText::new(t!(
                    "Pick a local model in Settings → AI assistant, then Test & Refresh models."
                ))
                .size(12.5)
                .color(p.warn),
            );
        }
        if ui
            .add(
                egui::Button::new(t!("⚙ Change model, key or permissions"))
                    .min_size(vec2(0.0, 28.0)),
            )
            .on_hover_text(t!("Settings → AI assistant"))
            .clicked()
        {
            self.open_settings(crate::settings_page::SettingsPage::Ai);
        }
        let think_cap = self.ask.active_thinking_capability();
        let eff_think = self.ask.thinking.resolve(think_cap);
        let think_on = eff_think != crate::ai_thinking::EffectiveThinking::Off;
        let think_hover = self.ask.thinking_pill_tooltip();
        let think_stroke = if think_cap.is_always_on() {
            Stroke::new(1.0, p.accent.gamma_multiply(0.75))
        } else if think_on {
            Stroke::new(1.0, p.accent.gamma_multiply(0.45))
        } else {
            Stroke::new(1.0, p.border)
        };
        let think_fill = if think_on {
            p.accent.gamma_multiply(if think_cap.is_always_on() { 0.14 } else { 0.08 })
        } else {
            p.surface
        };
        let think_resp = ui
            .add_enabled(
                !self.ask_busy(),
                egui::Button::new(
                    RichText::new(self.ask.thinking.pill_label(think_cap))
                        .size(11.5)
                        .color(if think_on { p.text } else { p.weak }),
                )
                .fill(think_fill)
                .stroke(think_stroke)
                .corner_radius(CornerRadius::same(12))
                .min_size(vec2(0.0, 24.0)),
            )
            .on_hover_text(think_hover);
        if think_resp.secondary_clicked() {
            self.open_settings(crate::settings_page::SettingsPage::Ai);
        } else if think_resp.clicked() {
            let (handled, toast_msg) = self.ask.toggle_thinking_from_pill();
            if !handled {
                self.open_settings(crate::settings_page::SettingsPage::Ai);
            } else if let Some(msg) = toast_msg {
                self.toast(msg, crate::ui_util::ToastKind::Info);
            }
        }
        let eff_search = self.ask.active_effective_search();
        let search_on = eff_search.is_active();
        let search_stroke = if search_on {
            Stroke::new(1.0, p.accent.gamma_multiply(0.55))
        } else if eff_search == crate::ai_search::EffectiveSearch::MissingThirdPartyKey {
            Stroke::new(1.0, p.warn.gamma_multiply(0.65))
        } else {
            Stroke::new(1.0, p.border)
        };
        let search_fill = if search_on {
            p.accent.gamma_multiply(0.10)
        } else {
            p.surface
        };
        let search_resp = ui
            .add_enabled(
                !self.ask_busy(),
                egui::Button::new(
                    RichText::new(self.ask.search_pill_label())
                        .size(11.5)
                        .color(if search_on { p.text } else { p.weak }),
                )
                .fill(search_fill)
                .stroke(search_stroke)
                .corner_radius(CornerRadius::same(12))
                .min_size(vec2(0.0, 24.0)),
            )
            .on_hover_text(self.ask.search_pill_tooltip());
        if search_resp.secondary_clicked() {
            self.open_settings(crate::settings_page::SettingsPage::Ai);
        } else if search_resp.clicked() {
            let (handled, toast) = self.ask.toggle_search_from_pill();
            if !handled {
                self.open_settings(crate::settings_page::SettingsPage::Ai);
            }
            if let Some((msg, kind)) = toast {
                self.toast(msg, kind);
            }
        }
        // The live security posture of the backend in use: one line, clickable into Settings.
        let (posture, all_on) = self.ask.security_posture();
        let tone = if all_on { p.good } else { p.warn };
        if ui
            .add(
                egui::Button::new(RichText::new(format!("🛡 {posture}")).size(11.5).color(tone))
                    .frame(false),
            )
            .on_hover_text(t!(
                "Privacy & security: what this backend does with your data"
            ))
            .clicked()
        {
            self.open_settings(crate::settings_page::SettingsPage::Ai);
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new(tf!(
                "🌐 Response language: {}",
                crate::lang::current().label()
            ))
            .size(12.5)
            .color(p.weak),
        )
        .on_hover_text(t!("Follows Settings → Appearance → Language"));
        filter_heading(ui, t!("What it can do"));
        for line in [
            "📋 Draft plans, decks and skills: undo each from the chat",
            "🏁 Run the race simulator: at most 4 runs a question unless you ask",
            "💾 Save plans and log results: asks first",
            "✏ Change your roster: always asks",
        ] {
            ui.label(RichText::new(t!(line)).size(12.5).color(p.weak));
        }
        let s = &mut self.ask;
        filter_heading(ui, t!("This conversation"));
        if let Some(id) = s.history_id.clone() {
            let label = t!("ID");
            if crate::ui_util::id_tag(ui, &p, &id, Some(label), t!("Copy conversation ID")) {
                let short = crate::ask_history::short_id(&id);
                crate::ui_util::toast(
                    ui.ctx(),
                    tf!("Copied conversation ID: {}", short),
                    crate::ui_util::ToastKind::Success,
                );
            }
        }
        ui.label(
            RichText::new(tf!("{} tokens in · {} out", s.tokens_in, s.tokens_out))
                .size(12.5)
                .color(p.weak),
        );
        if s.cache_read > 0 {
            ui.label(
                RichText::new(tf!("{} read from the prompt cache (cheaper)", s.cache_read))
                    .size(11.5)
                    .color(p.weak),
            );
        }
        if s.backend == Backend::OpenCode {
            ui.label(
                RichText::new(t!("Free models cost nothing; the count is for interest."))
                    .size(11.5)
                    .color(p.weak),
            );
        } else if s.backend == Backend::Ollama {
            let (line, local) = s.ollama_privacy();
            ui.label(
                RichText::new(line)
                    .size(11.5)
                    .color(if local { p.weak } else { p.warn }),
            );
        }
        self.ask_history_section(ui, busy);
        if !self.ask.activity.is_empty() {
            ui.add_space(10.0);
            egui::CollapsingHeader::new(tf!("Lookups ({})", self.ask.activity.len())).show(
                ui,
                |ui| {
                    for a in &self.ask.activity {
                        ui.label(
                            RichText::new(truncate(&crate::ai_security::redact_secrets(a), 120))
                                .small()
                                .monospace(),
                        );
                    }
                },
            );
        }
    }

    /// The Message History list under the Ask sidebar.
    fn ask_history_section(&mut self, ui: &mut egui::Ui, busy: bool) {
        let p = pal(ui);
        filter_heading(ui, t!("Message history"));
        let threads = crate::ask_history::list_threads();
        if threads.is_empty() {
            ui.label(
                RichText::new(t!(
                    "No saved chats yet. Answers are saved here automatically."
                ))
                .size(size::XS)
                .color(p.weak),
            );
            return;
        }
        if threads.len() > 5 {
            ui.add(
                egui::TextEdit::singleline(&mut self.ask.history_filter)
                    .hint_text(t!("Filter chats"))
                    .desired_width(f32::INFINITY),
            );
        }
        let needle = self.ask.history_filter.trim().to_lowercase();
        let shown: Vec<ThreadSummary> = threads
            .into_iter()
            .filter(|item| {
                needle.is_empty()
                    || item.title.to_lowercase().contains(&needle)
                    || item.preview.to_lowercase().contains(&needle)
            })
            .collect();
        if shown.is_empty() {
            ui.label(
                RichText::new(t!("No chats match the filter."))
                    .size(size::XS)
                    .color(p.weak),
            );
            return;
        }
        let active_id = self.ask.history_id.clone();
        let mut open: Option<String> = None;
        let mut remove: Option<String> = None;
        for item in shown {
            let active = active_id.as_deref() == Some(item.id.as_str());
            let row_rect =
                egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 40.0));
            let hovered = ui
                .ctx()
                .pointer_hover_pos()
                .is_some_and(|pos| row_rect.contains(pos));
            let fill = if active {
                p.accent.gamma_multiply(crate::theme::SELECTION_TINT.0)
            } else if hovered {
                p.hover
            } else {
                Color32::TRANSPARENT
            };
            let age = crate::ask_history::now_secs().saturating_sub(item.updated_at);
            let age_text = match age {
                0..=59 => t!("just now").to_string(),
                60..=3599 => tf!("{}m ago", age / 60),
                3600..=86399 => tf!("{}h ago", age / 3600),
                _ => tf!("{}d ago", age / 86400),
            };
            egui::Frame::new()
                .fill(fill)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    let (inner, _) = ui
                        .allocate_exact_size(vec2(ui.available_width(), 32.0), egui::Sense::hover());
                    let sense = if busy {
                        egui::Sense::hover()
                    } else {
                        egui::Sense::click()
                    };
                    let open_resp = ui.interact(
                        inner,
                        ui.make_persistent_id(("classic_history_thread", item.id.as_str())),
                        sense,
                    );
                    let del_w = 20.0;
                    let del_rect = egui::Rect::from_min_max(
                        egui::Pos2::new(inner.right() - del_w, inner.center().y - 10.0),
                        egui::Pos2::new(inner.right(), inner.center().y + 10.0),
                    );
                    let del_resp = ui
                        .interact(
                            del_rect,
                            ui.make_persistent_id(("classic_history_delete", item.id.as_str())),
                            sense,
                        )
                        .on_hover_text(t!("Delete this chat"));
                    let row_hovered = open_resp.hovered() || del_resp.hovered();
                    let icon = match item.backend.as_str() {
                        "ollama" => "🦙",
                        "claude_api" => "🔑",
                        "google_api" => "✨",
                        _ => "🆓",
                    };
                    let title_color = if active {
                        crate::theme::on_selection(p, ui.visuals().dark_mode)
                    } else {
                        p.text
                    };
                    let age_galley = ui.painter().layout_no_wrap(
                        age_text.clone(),
                        FontId::proportional(size::XS),
                        p.weak,
                    );
                    let age_w = age_galley.size().x;
                    let title_rect = egui::Rect::from_min_max(
                        inner.min,
                        egui::Pos2::new(
                            (inner.right() - age_w - 8.0 - del_w - 4.0).max(inner.left() + 60.0),
                            inner.bottom(),
                        ),
                    );
                    let title = format!("{icon} {}", truncate(&item.title, 30));
                    crate::ui_util::paint_text_elided(
                        ui.painter(),
                        title_rect,
                        &title,
                        FontId::proportional(size::SM),
                        title_color,
                    );
                    let age_pos = egui::Pos2::new(
                        inner.right() - del_w - 4.0 - age_w,
                        inner.center().y - age_galley.size().y / 2.0,
                    );
                    ui.painter().galley(age_pos, age_galley, p.weak);
                    if row_hovered && ui.is_rect_visible(del_rect) {
                        ui.painter().text(
                            del_rect.center(),
                            Align2::CENTER_CENTER,
                            "✕",
                            FontId::proportional(size::XS),
                            p.bad,
                        );
                    }
                    if !busy && open_resp.hovered() && !del_resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let pointer_on_delete = open_resp
                        .interact_pointer_pos()
                        .or(del_resp.interact_pointer_pos())
                        .is_some_and(|pos| del_rect.contains(pos));
                    let delete_clicked =
                        del_resp.clicked() || (open_resp.clicked() && pointer_on_delete);
                    if !busy && delete_clicked {
                        remove = Some(item.id.clone());
                    } else if !busy && open_resp.clicked() {
                        open = Some(item.id.clone());
                    }
                    let _ = open_resp.on_hover_text(&item.preview);
                });
        }
        if let Some(id) = open {
            self.open_history_thread(&id);
        }
        if let Some(id) = remove {
            crate::ask_history::delete_thread(&id);
            if self.ask.history_id.as_deref() == Some(id.as_str()) {
                self.ask.history_id = None;
                self.ask.history_title = None;
            }
        }
    }

    /// Settings → AI assistant, OpenCode backend: the free model's picker and data note. `root`
    /// is the app folder, where `opencode models` must run to see the project's own providers.
    /// `busy` is the Ask tab's state, so the session-database reset waits for the current answer.
    pub(crate) fn opencode_settings(
        ui: &mut egui::Ui,
        s: &mut AskState,
        root: Option<&Path>,
        busy: bool,
    ) {
        let p = pal(ui);
        let Some(exe) = s.oc.exe.clone() else { return };
        if s.oc.models.is_empty() && s.oc.models_rx.is_none() {
            s.oc.models_rx = Some(crate::ask_opencode::list_models(
                exe.clone(),
                root.unwrap_or(Path::new(".")).to_path_buf(),
            ));
        }
        filter_heading(ui, t!("Model"));
        if s.oc.models_rx.is_some() && s.oc.models.is_empty() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new(t!("Loading models…")).color(p.weak));
            });
        }
        let before = s.oc.model.clone();
        let models = &s.oc.models;
        let items = || {
            models
                .iter()
                .map(|m| {
                    let text = format!(
                        "{}{}",
                        if crate::ask_opencode::is_free(m) {
                            "🆓 "
                        } else {
                            ""
                        },
                        m.trim_start_matches("opencode/")
                    );
                    (
                        Some(m.clone()),
                        text,
                        crate::ask_opencode::model_note(m).to_string(),
                    )
                })
                .collect()
        };
        let current = s.oc.model.clone();
        if let Some(m) = crate::ui_util::search_combo(
            ui,
            "oc_model",
            current.trim_start_matches("opencode/"),
            250.0,
            items,
            Some(&current),
        ) {
            s.oc.model = m;
        }
        if s.oc.model != before {
            crate::settings::set("opencode_model", json!(s.oc.model));
        }
        let note = crate::ask_opencode::model_note(&s.oc.model);
        let safe = note.starts_with("keeps nothing");
        badge(
            ui,
            format!("{} {}", if safe { "🔒" } else { "ℹ" }, t!(note)),
            if safe { p.accent } else { pal(ui).warn },
        );
        ui.add_space(4.0);
        if ui.small_btn(t!("🔄 Refresh models")).clicked() && s.oc.models_rx.is_none() {
            s.oc.models.clear();
            s.oc.models_rx = Some(crate::ask_opencode::list_models(
                exe,
                root.unwrap_or(Path::new(".")).to_path_buf(),
            ));
        }
        ui.add_space(6.0);
        ui.label(
            RichText::new(t!(
                "OpenCode (opencode.ai) reads your files (the roster digest, uma.guide data, plans and results) and uses UmaYu's own tools to draft plans and run the simulator. \
                 It can't edit files or run commands; plans and results it saves go through the approval cards. Free models are offered for a limited time and are weaker than Claude."
            ))
            .size(11.5)
            .color(p.weak),
        );
        if opencode_session_db_action(ui, busy) {
            report_session_db_reset(s, ui.ctx());
        }
    }

    /// Settings → AI assistant, Ollama backend: the server, its models, the context window, and
    /// the connection guide. Every probe runs on a background thread and reports through
    /// `ollama_poll`, so nothing here blocks a frame.
    pub(crate) fn ollama_settings(ui: &mut egui::Ui, s: &mut AskState, busy: bool) {
        let p = pal(ui);
        let ctx = ui.ctx().clone();
        // Read before the URL is drawn: the guard below decides whether the address may be saved.
        let allow_remote = crate::ai_security::ollama_allow_remote();
        let o = &mut s.ollama;
        filter_heading(ui, t!("Server"));
        ui.label(
            RichText::new(t!(
                "Ollama runs the model on this PC. UmaYu still uses OpenCode as its bridge, so your questions and the game data never go online."
            ))
            .size(12.0)
            .color(p.weak),
        );
        ui.add_space(4.0);
        let mut commit = false;
        let mut test = false;
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut o.url_input)
                    .hint_text(crate::ask_opencode::OLLAMA_DEFAULT_URL)
                    .desired_width(230.0),
            );
            commit = r.lost_focus() && !ui.input(|i| i.key_pressed(egui::Key::Escape));
            let busy = o.probe_rx.is_some();
            if ui
                .add_enabled(!busy, egui::Button::new(t!("🔌 Test & Refresh models")))
                .on_hover_text(t!("Lists the models installed on this server."))
                .clicked()
            {
                test = true;
            }
            if ui
                .small_btn(t!("↺ Reset"))
                .on_hover_text(t!("Back to http://localhost:11434"))
                .clicked()
            {
                o.url_input = crate::ask_opencode::OLLAMA_DEFAULT_URL.to_string();
                commit = true;
            }
        });
        if commit || test {
            // A server URL is only accepted when it passes the guard: HTTP(S), no credentials, no
            // query, and loopback unless the user has explicitly allowed a remote server.
            match crate::ask_opencode::validate_ollama_url(&o.url_input, allow_remote) {
                Ok((url, _loopback)) => {
                    let changed = url != o.base_url || o.url_input != url;
                    o.base_url = url.clone();
                    o.url_input = url;
                    if changed {
                        crate::settings::set("ollama_base_url", json!(o.base_url));
                        o.models.clear();
                        o.caps = None;
                    }
                    if test || changed {
                        o.refresh(&ctx);
                    }
                }
                Err(e) => {
                    o.url_input = o.base_url.clone();
                    o.error = Some(e);
                    o.probed = false;
                }
            }
        }
        ui.add_space(4.0);
        let mut allow = allow_remote;
        if ui
            .checkbox(
                &mut allow,
                t!("Allow a non-localhost Ollama server (LAN or remote)"),
            )
            .on_hover_text(t!(
                "Off by default: the model runs on this PC and nothing is sent online."
            ))
            .changed()
        {
            crate::ai_security::set_ollama_allow_remote(allow);
            o.models.clear();
            o.caps = None;
            o.probe_rx = None;
            o.probed = false;
            o.error = None;
        }
        if !allow {
            ui.label(
                RichText::new(t!(
                    "Only localhost, 127.0.0.1 and [::1] are accepted while this is off."
                ))
                .size(11.5)
                .color(p.weak),
            );
        } else if !o.base_url.contains("localhost") {
            ui.label(
                RichText::new(t!(
                    "⚠ A remote server receives your questions and your roster: allow it only on a machine you trust."
                ))
                .size(11.5)
                .color(p.warn),
            );
        }
        ui.add_space(6.0);
        if o.probe_rx.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(t!("Contacting Ollama…"))
                        .size(12.5)
                        .color(p.weak),
                );
            });
        } else if let Some(err) = o.error.as_deref() {
            badge(ui, format!("✖ {}", truncate(err, 110)), p.bad);
            ui.label(
                RichText::new(t!(
                    "Is Ollama installed and its server running? The guide below has the steps."
                ))
                .size(11.5)
                .color(p.weak),
            );
        } else if o.probed {
            badge(ui, tf!("✔ Connected · {} models", o.models.len()), p.good);
        }
        filter_heading(ui, t!("Model"));
        if o.models.is_empty() {
            ui.label(
                RichText::new(if o.probed {
                    t!("No models installed yet: pull one in a terminal (ollama pull qwen3:8b), then Test again.")
                } else {
                    t!("Test the server to list the models installed on it.")
                })
                .size(12.0)
                .color(p.weak),
            );
        } else {
            let rows: Vec<(String, String)> = o
                .models
                .iter()
                .map(|m| (m.name.clone(), m.detail()))
                .collect();
            let current = (!o.model.is_empty()).then(|| o.model.clone());
            let items = move || {
                rows.into_iter()
                    .map(|(name, detail)| (Some(name.clone()), name, detail))
                    .collect()
            };
            let picked = crate::ui_util::search_combo(
                ui,
                "ollama_model",
                o.model.clone(),
                240.0,
                items,
                current.as_ref(),
            );
            if let Some(m) = picked {
                if m != o.model {
                    o.model = m;
                    crate::settings::set("ollama_model", json!(o.model));
                    o.caps = None;
                    // A different model can't continue OpenCode's session.
                    s.oc.session = None;
                    o.probe_caps(&ctx);
                }
            }
        }
        if o.caps_rx.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(t!("Checking what this model can do…"))
                        .size(12.0)
                        .color(p.weak),
                );
            });
        } else if let Some(caps) = &o.caps {
            if caps.tools {
                badge(ui, t!("🔧 Tool calling: it can run UmaYu's tools"), p.good);
            } else {
                badge(
                    ui,
                    t!("⚠ No tool calling: it can answer, but not with UmaYu's tools"),
                    p.warn,
                );
                ui.label(
                    RichText::new(t!(
                        "A model without tool calling can't look up your roster or run the simulator."
                    ))
                    .size(11.5)
                    .color(p.weak),
                );
            }
            if caps.thinking {
                badge(
                    ui,
                    t!("🧠 Thinking: native reasoning tokens supported"),
                    p.accent,
                );
            }
        }
        filter_heading(ui, t!("Context window"));
        let before = o.num_ctx;
        let choices: Vec<(u32, String, &str)> = crate::ask_opencode::OLLAMA_NUM_CTX_CHOICES
            .iter()
            .map(|(label, tokens)| (*tokens, (*label).to_string(), ""))
            .collect();
        crate::ui_util::segmented(ui, &mut o.num_ctx, &choices);
        if o.num_ctx != before {
            crate::settings::set("ollama_num_ctx", json!(o.num_ctx));
            s.oc.session = None;
        }
        ui.label(
            RichText::new(if o.num_ctx == 0 {
                t!("Auto: whatever the model was built with. A bigger window needs more memory.")
            } else {
                t!("A bigger window holds more of your plans and data, and needs more memory.")
            })
            .size(11.5)
            .color(p.weak),
        );
        ui.add_space(10.0);
        egui::CollapsingHeader::new(t!("📖 Guide: Connect Ollama to UmaYu")).show(ui, ollama_guide);
        if opencode_session_db_action(ui, busy) {
            report_session_db_reset(s, ui.ctx());
        }
    }

    pub(crate) fn claude_api_settings(
        ui: &mut egui::Ui,
        s: &mut AskState,
    ) -> Option<(String, crate::ui_util::ToastKind)> {
        let p = pal(ui);
        let mut toast = None;
        filter_heading(ui, t!("Model"));
        for (i, (_, label, _, _)) in MODELS.iter().enumerate() {
            ui.radio_value(&mut s.model, i, *label);
        }
        filter_heading(ui, t!("Effort"));
        ui.horizontal(|ui| {
            for (i, e) in EFFORTS.iter().enumerate() {
                ui.selectable_value(&mut s.effort, i, t!(*e));
            }
        });
        ui.label(
            RichText::new(t!("Higher effort thinks longer and costs more."))
                .size(12.0)
                .color(p.weak),
        );

        filter_heading(ui, t!("API key"));
        // The badge names where the key really is, never the key itself.
        let source = if std::env::var("ANTHROPIC_API_KEY").is_ok_and(|k| !k.trim().is_empty()) {
            crate::ai_security::KeySource::Environment
        } else {
            s.key_source.clone()
        };
        let has_key =
            s.saved_key.is_some() || !matches!(source, crate::ai_security::KeySource::None);
        badge(
            ui,
            format!(
                "{} {}",
                if has_key { "✔" } else { "✖" },
                t!(source.describe())
            ),
            if has_key { p.good } else { p.warn },
        );
        if let Some(hint) = s.key_hint() {
            ui.label(
                RichText::new(tf!("Key in the vault: {}", hint))
                    .size(11.5)
                    .color(p.weak),
            );
        }
        if let Some(error) = &s.key_error {
            ui.label(
                RichText::new(tf!("The vault refused the saved key: {}", error))
                    .size(11.5)
                    .color(p.warn),
            );
        }
        ui.add_space(4.0);
        let (changed, enter_pressed) = secret_input_row(
            ui,
            "claude_api_key_input",
            "sk-ant-…",
            &mut s.key_input,
            &mut s.key_revealed,
            &mut s.key_revealed_until,
        );
        if changed {
            s.key_save_feedback = None;
        }
        let can_save = !s.key_input.trim().is_empty();
        ui.horizontal(|ui| {
            let save_clicked = ui
                .add_enabled(can_save, egui::Button::new(t!("💾 Save key")))
                .on_disabled_hover_text(t!("Paste your API key above first"))
                .clicked();
            if can_save && (save_clicked || enter_pressed) {
                match crate::ai_security::validate_claude_api_key_input(&s.key_input) {
                    Ok(key) => {
                        match crate::ai_security::store_key(&key) {
                            // The typed copy has done its job: it does not stay in the widget.
                            Ok(()) => {
                                let msg = t!("Key saved to encrypted vault.dat (DPAPI).").to_string();
                                s.saved_key = crate::ai_security::SealedSecret::new(&key).ok();
                                s.key_source = crate::ai_security::KeySource::Vault;
                                s.key_error = None;
                                s.key_revealed = false;
                                s.key_revealed_until = None;
                                s.key_save_feedback = Some((msg.clone(), false));
                                s.status = Some((msg.clone(), false));
                                toast = Some((msg, crate::ui_util::ToastKind::Success));
                            }
                            Err(e) => {
                                // No plaintext fallback: a vault that refuses the key is reported,
                                // never worked around by writing the key to a file.
                                let msg = tf!("Couldn't save the key: {}", e);
                                s.key_error = Some(e);
                                s.key_save_feedback = Some((msg.clone(), true));
                                s.status = Some((msg.clone(), true));
                                toast = Some((msg, crate::ui_util::ToastKind::Warn));
                            }
                        }
                        crate::ai_security::SecretString::zeroize_string(&mut s.key_input);
                        clear_text_edit_undoer(ui.ctx(), "claude_api_key_input");
                    }
                    Err(problem) => {
                        let msg = tf!("That isn't a usable key: {}", t!(problem.0));
                        s.key_save_feedback = Some((msg.clone(), true));
                        s.status = Some((msg.clone(), true));
                        toast = Some((msg, crate::ui_util::ToastKind::Warn));
                    }
                }
            }
            if (s.saved_key.is_some() || crate::ai_security::vault_has_key())
                && ui.small_btn(t!("Forget saved key")).clicked()
            {
                match crate::ai_security::forget_key() {
                    Ok(()) => {
                        let msg = t!("Key removed from the vault.").to_string();
                        s.saved_key = None;
                        s.key_source = crate::ai_security::KeySource::None;
                        s.key_save_feedback = Some((msg.clone(), false));
                        s.status = Some((msg.clone(), false));
                        toast = Some((msg, crate::ui_util::ToastKind::Info));
                    }
                    Err(e) => {
                        s.key_save_feedback = Some((e.clone(), true));
                        s.status = Some((e.clone(), true));
                        toast = Some((e, crate::ui_util::ToastKind::Warn));
                    }
                }
            }
        });
        save_feedback_label(ui, &s.key_save_feedback);
        ui.horizontal(|ui| {
            let busy = s.verify_rx.is_some();
            if ui
                .add_enabled(!busy, egui::Button::new(t!("🔌 Verify key & TLS")))
                .on_hover_text(t!(
                    "Asks the API which models this key may use: it checks the key and the TLS connection without spending chat tokens."
                ))
                .clicked()
            {
                start_key_verification(ui.ctx(), s);
            }
            if busy {
                ui.spinner();
            }
            if ui
                .button(t!("🔒 Lock & clear session"))
                .on_hover_text(t!("Forget the key held in RAM and empty this conversation."))
                .clicked()
            {
                let msg = t!("Key and conversation cleared.").to_string();
                s.clear();
                s.wipe_secrets();
                s.key_save_feedback = Some((msg.clone(), false));
                s.status = Some((msg.clone(), false));
                toast = Some((msg, crate::ui_util::ToastKind::Info));
            }
        });
        // The socket is reported even when the key was refused: that is what proves the
        // connection itself is hardened (TLS 1.3, no redirect, revocation checked).
        if let Some(tls) = &s.last_tls {
            ui.label(
                RichText::new(tf!("Connection: {}", tls.summary(t!(tls.route()))))
                    .size(12.0)
                    .color(p.good),
            );
            if !tls.cipher_suite.is_empty() {
                ui.label(
                    RichText::new(tf!("Cipher suite: {}", tls.cipher_suite))
                        .size(11.5)
                        .color(p.weak),
                );
            }
        }
        if let Some((note, failed)) = &s.verify_note {
            ui.label(RichText::new(note.as_str()).size(12.0).color(if *failed {
                p.bad
            } else {
                p.good
            }));
        }
        ui.label(
            RichText::new(t!(
                "Get a key at console.anthropic.com. It is encrypted with Windows DPAPI for this user and kept in Windows Credential Manager; UmaYu never writes it to a file."
            ))
            .size(11.5)
            .color(p.weak),
        );

        api_connection_security(ui);
        spending_guard(ui);
        let mut ant = crate::ai_security::allow_ant_cli();
        if ui
            .tick(
                &mut ant,
                t!("Allow the ant CLI fallback for an OAuth token"),
            )
            .on_hover_text(t!(
                "UmaYu can run the Anthropic ant CLI to borrow its logged-in access token. Off by default: nothing else runs behind your back."
            ))
            .changed()
        {
            crate::ai_security::set_allow_ant_cli(ant);
        }
        toast
    }

    /// Settings → AI assistant, Google AI (Gemini) backend: the model, the encrypted key vault,
    /// the TLS verification and the same connection/spending guards as the Claude backend.
    pub(crate) fn google_api_settings(
        ui: &mut egui::Ui,
        s: &mut AskState,
    ) -> Option<(String, crate::ui_util::ToastKind)> {
        let p = pal(ui);
        let mut toast = None;
        filter_heading(ui, t!("Model"));
        let catalog = crate::ask_gemini::merged_catalog(
            &s.google.discovered_models,
            s.google.models_verified,
        );
        let current = s.google.model.clone();
        let rows_catalog = &catalog;
        let items = move || {
            let mut rows: crate::ui_util::ComboItems<String> = Vec::new();
            let groups: [(&str, fn(crate::ask_gemini::ModelLifecycle) -> bool); 3] = [
                (t!("Active"), |l| {
                    matches!(l, crate::ask_gemini::ModelLifecycle::Active)
                }),
                (t!("Preview"), |l| {
                    matches!(l, crate::ask_gemini::ModelLifecycle::Preview)
                }),
                (t!("Deprecated"), |l| {
                    matches!(l, crate::ask_gemini::ModelLifecycle::Deprecated { .. })
                }),
            ];
            for (title, keep) in groups {
                let mut heading = false;
                for model in rows_catalog.iter().filter(|m| keep(m.lifecycle)) {
                    if !heading {
                        rows.push((None, title.to_string(), String::new()));
                        heading = true;
                    }
                    rows.push((
                        Some(model.id.clone()),
                        format!("{} · {}", model.label, lifecycle_tag(model.lifecycle)),
                        model.description.clone(),
                    ));
                }
            }
            let extras: Vec<_> = rows_catalog
                .iter()
                .filter(|m| m.is_chat() && crate::ask_gemini::catalog_spec(&m.id).is_none())
                .collect();
            if !extras.is_empty() {
                rows.push((None, t!("Live from your key").to_string(), String::new()));
                for model in extras {
                    rows.push((
                        Some(model.id.clone()),
                        model.label.clone(),
                        model.description.clone(),
                    ));
                }
            }
            rows
        };
        let picked = crate::ui_util::search_combo(
            ui,
            "google_model",
            crate::ask_gemini::model_label(&current),
            240.0,
            items,
            Some(&current),
        );
        if let Some(picked) = picked
            && let Ok(id) = crate::ask_gemini::sanitize_model(&picked)
            && id != s.google.model
        {
            s.google.model = id;
            crate::settings::set("google_model", json!(s.google.model));
        }
        if let Some(spec) = crate::ask_gemini::catalog_spec(&s.google.model) {
            match spec.lifecycle {
                crate::ask_gemini::ModelLifecycle::Deprecated {
                    since,
                    replacement,
                    auto_routed,
                } => {
                    egui::Frame::new()
                        .fill(p.warn.gamma_multiply(0.12))
                        .stroke(Stroke::new(1.0, p.warn))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(tf!("⚠ This model is deprecated (since {}).", since))
                                    .strong()
                                    .color(p.warn),
                            );
                            ui.label(
                                RichText::new(if auto_routed {
                                    tf!("Google automatically routes requests to {}.", replacement)
                                } else {
                                    tf!("Google recommends switching to {}.", replacement)
                                })
                                .size(11.5)
                                .color(p.weak),
                            );
                            if ui.button(tf!("Switch to {}", replacement)).clicked() {
                                s.google.model = replacement.to_string();
                                crate::settings::set("google_model", json!(s.google.model));
                            }
                        });
                }
                crate::ask_gemini::ModelLifecycle::Retired {
                    shutdown,
                    replacement,
                } => {
                    egui::Frame::new()
                        .fill(p.bad.gamma_multiply(0.12))
                        .stroke(Stroke::new(1.0, p.bad))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(tf!(
                                    "⛔ This model was shut down in {} and no longer works on the Google API (HTTP 404).",
                                    shutdown
                                ))
                                .strong()
                                .color(p.bad),
                            );
                            if ui.button(tf!("Switch to {}", replacement)).clicked() {
                                s.google.model = replacement.to_string();
                                crate::settings::set("google_model", json!(s.google.model));
                            }
                        });
                }
                _ => {}
            }
        }
        ui.label(
            RichText::new(t!(
                "Gemini models run on Google's servers with your own API key; use is billed to that key."
            ))
            .size(11.5)
            .color(p.weak),
        );

        egui::CollapsingHeader::new(
            RichText::new(t!("All Google Gemini API models"))
                .strong()
                .size(13.5),
        )
        .id_salt("google_model_directory")
        .default_open(false)
        .show(ui, |ui| {
            let live_note = if s.google.models_verified {
                tf!(
                    "Synced with your API key ({} models)",
                    s.google.discovered_models.len()
                )
            } else {
                t!("Showing Dec 20, 2026 reference list — verify your key to sync live availability")
                    .to_string()
            };
            ui.label(
                RichText::new(live_note)
                    .size(11.5)
                    .color(if s.google.models_verified {
                        p.good
                    } else {
                        p.weak
                    }),
            );
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut s.google.model_filter)
                        .hint_text(t!("🔍 Search model name or ID"))
                        .desired_width(220.0),
                );
                if !s.google.model_filter.is_empty() && ui.small_btn(t!("✖ Clear")).clicked() {
                    s.google.model_filter.clear();
                }
            });
            let filter_labels = [
                t!("All"),
                t!("Active"),
                t!("Preview"),
                t!("Deprecated"),
                t!("Retired"),
                t!("Specialized"),
            ];
            ui.horizontal_wrapped(|ui| {
                for (index, label) in filter_labels.iter().enumerate() {
                    let count = catalog
                        .iter()
                        .filter(|m| index == 0 || lifecycle_index(m.lifecycle) == index)
                        .count();
                    if crate::ui_util::chip(ui, s.google.model_status == index, label, Some(count))
                        .clicked()
                    {
                        s.google.model_status = index;
                    }
                }
            });
            let query = s.google.model_filter.trim().to_lowercase();
            let shown: Vec<&crate::ask_gemini::ResolvedGoogleModel> = catalog
                .iter()
                .filter(|m| {
                    let category_ok = s.google.model_status == 0
                        || s.google.model_status == lifecycle_index(m.lifecycle);
                    category_ok
                        && (query.is_empty()
                            || m.id.to_lowercase().contains(&query)
                            || m.label.to_lowercase().contains(&query)
                            || t!(m.family.label()).to_lowercase().contains(&query))
                })
                .collect();
            if shown.is_empty() {
                ui.label(
                    RichText::new(t!("No models match the search or filter."))
                        .size(12.0)
                        .color(p.weak),
                );
            }
            let mut picked_model: Option<String> = None;
            egui::ScrollArea::vertical()
                .max_height(360.0)
                .id_salt("google_model_directory_list")
                .show(ui, |ui| {
                    for model in shown {
                        let tone = match model.lifecycle {
                            crate::ask_gemini::ModelLifecycle::Active => p.good,
                            crate::ask_gemini::ModelLifecycle::Preview => p.sky,
                            crate::ask_gemini::ModelLifecycle::Deprecated { .. } => p.warn,
                            crate::ask_gemini::ModelLifecycle::Retired { .. } => p.bad,
                            crate::ask_gemini::ModelLifecycle::Specialized { .. } => p.weak,
                        };
                        egui::Frame::new()
                            .fill(p.surface)
                            .stroke(Stroke::new(1.0, p.border))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(&model.label).strong().color(p.text));
                                    ui.label(
                                        RichText::new(&model.id)
                                            .monospace()
                                            .size(11.5)
                                            .color(p.weak),
                                    );
                                    crate::ui_util::badge(ui, lifecycle_tag(model.lifecycle), tone);
                                    crate::ui_util::badge(ui, t!(model.family.label()), p.weak);
                                });
                                if let Some(in_limit) = model.input_token_limit {
                                    let limit = match model.output_token_limit {
                                        Some(out_limit) => tf!(
                                            "Context: {} in · {} out tokens",
                                            in_limit,
                                            out_limit
                                        ),
                                        None => tf!("Context: {} input tokens", in_limit),
                                    };
                                    ui.label(RichText::new(limit).size(11.0).color(p.weak));
                                }
                                if !model.description.is_empty() {
                                    ui.label(
                                        RichText::new(&model.description).size(11.0).color(p.weak),
                                    );
                                }
                                let mut note = String::new();
                                match model.lifecycle {
                                    crate::ask_gemini::ModelLifecycle::Deprecated {
                                        since,
                                        replacement,
                                        auto_routed,
                                    } => {
                                        note = if auto_routed {
                                            tf!(
                                                "Deprecated since {} · auto-routes to {}",
                                                since,
                                                replacement
                                            )
                                        } else {
                                            tf!(
                                                "Deprecated since {} · replacement: {}",
                                                since,
                                                replacement
                                            )
                                        };
                                    }
                                    crate::ask_gemini::ModelLifecycle::Retired {
                                        shutdown,
                                        replacement,
                                    } => {
                                        note = tf!("Shut down {} · use {}", shutdown, replacement);
                                    }
                                    crate::ask_gemini::ModelLifecycle::Specialized {
                                        capability,
                                    } => {
                                        note = tf!("Non-chat API: {}", t!(capability));
                                    }
                                    _ => {}
                                }
                                if let Some(live) = model.live {
                                    if !note.is_empty() {
                                        note.push_str(" · ");
                                    }
                                    note.push_str(if live {
                                        t!("Live on your key")
                                    } else {
                                        t!("Not returned by your key")
                                    });
                                }
                                if !note.is_empty() {
                                    ui.label(RichText::new(note).size(11.0).color(p.weak));
                                }
                                ui.horizontal(|ui| {
                                    if model.id == s.google.model {
                                        crate::ui_util::badge(ui, t!("Selected"), p.accent);
                                    } else if model.is_chat() {
                                        if ui.small_btn(t!("Use")).clicked() {
                                            picked_model = Some(model.id.clone());
                                        }
                                    } else if matches!(
                                        model.lifecycle,
                                        crate::ask_gemini::ModelLifecycle::Retired { .. }
                                    ) {
                                        crate::ui_util::badge(ui, t!("Unavailable"), p.bad);
                                    } else {
                                        crate::ui_util::badge(ui, t!("Non-chat API"), p.weak);
                                    }
                                });
                            });
                        ui.add_space(6.0);
                    }
                });
            if let Some(id) = picked_model {
                s.google.model = id;
                crate::settings::set("google_model", json!(s.google.model));
            }
        });

        filter_heading(ui, t!("API key"));
        let source = s.google.key_source.clone();
        let has_key =
            s.google.saved_key.is_some() || !matches!(source, crate::ai_security::KeySource::None);
        badge(
            ui,
            format!(
                "{} {}",
                if has_key { "✔" } else { "✖" },
                t!(source.describe())
            ),
            if has_key { p.good } else { p.warn },
        );
        if let Some(hint) = s.google.saved_key.as_ref().map(|k| k.masked_hint()) {
            ui.label(
                RichText::new(tf!("Key in the vault: {}", hint))
                    .size(11.5)
                    .color(p.weak),
            );
        }
        if let Some(error) = &s.google.key_error {
            ui.label(
                RichText::new(tf!("The vault refused the saved key: {}", error))
                    .size(11.5)
                    .color(p.warn),
            );
        }
        ui.add_space(4.0);
        let (changed, enter_pressed) = secret_input_row(
            ui,
            "google_api_key_input",
            "AIza…",
            &mut s.google.key_input,
            &mut s.google.key_revealed,
            &mut s.google.key_revealed_until,
        );
        if changed {
            s.google.save_feedback = None;
        }
        let can_save = !s.google.key_input.trim().is_empty();
        ui.horizontal(|ui| {
            let save_clicked = ui
                .add_enabled(can_save, egui::Button::new(t!("💾 Save key")))
                .on_disabled_hover_text(t!("Paste your API key above first"))
                .clicked();
            if can_save && (save_clicked || enter_pressed) {
                match crate::ai_security::validate_google_api_key_input(&s.google.key_input) {
                    Ok(key) => {
                        match crate::ai_security::store_google_key(&key) {
                            Ok(()) => {
                                let msg = t!("Key saved to encrypted vault.dat (DPAPI).").to_string();
                                s.google.saved_key = crate::ai_security::SealedSecret::new(&key).ok();
                                s.google.key_source = crate::ai_security::KeySource::Vault;
                                s.google.key_error = None;
                                s.google.key_revealed = false;
                                s.google.key_revealed_until = None;
                                s.google.save_feedback = Some((msg.clone(), false));
                                s.status = Some((msg.clone(), false));
                                toast = Some((msg, crate::ui_util::ToastKind::Success));
                            }
                            Err(e) => {
                                let msg = tf!("Couldn't save the key: {}", e);
                                s.google.key_error = Some(e);
                                s.google.save_feedback = Some((msg.clone(), true));
                                s.status = Some((msg.clone(), true));
                                toast = Some((msg, crate::ui_util::ToastKind::Warn));
                            }
                        }
                        crate::ai_security::SecretString::zeroize_string(&mut s.google.key_input);
                        clear_text_edit_undoer(ui.ctx(), "google_api_key_input");
                    }
                    Err(problem) => {
                        let msg = tf!("That isn't a usable key: {}", t!(problem.0));
                        s.google.save_feedback = Some((msg.clone(), true));
                        s.status = Some((msg.clone(), true));
                        toast = Some((msg, crate::ui_util::ToastKind::Warn));
                    }
                }
            }
            if (s.google.saved_key.is_some() || crate::ai_security::vault_has_google_key())
                && ui.small_btn(t!("Forget saved key")).clicked()
            {
                match crate::ai_security::forget_google_key() {
                    Ok(()) => {
                        let msg = t!("Key removed from the vault.").to_string();
                        s.google.saved_key = None;
                        s.google.key_source = crate::ai_security::KeySource::None;
                        s.google.save_feedback = Some((msg.clone(), false));
                        s.status = Some((msg.clone(), false));
                        toast = Some((msg, crate::ui_util::ToastKind::Info));
                    }
                    Err(e) => {
                        s.google.save_feedback = Some((e.clone(), true));
                        s.status = Some((e.clone(), true));
                        toast = Some((e, crate::ui_util::ToastKind::Warn));
                    }
                }
            }
        });
        save_feedback_label(ui, &s.google.save_feedback);
        ui.horizontal(|ui| {
            let busy = s.google.verify_rx.is_some();
            if ui
                .add_enabled(!busy, egui::Button::new(t!("🔌 Verify key & TLS")))
                .on_hover_text(t!(
                    "Asks Gemini which models this key may use: it checks the key and the TLS connection without spending chat tokens."
                ))
                .clicked()
            {
                start_google_key_verification(ui.ctx(), s);
            }
            if busy {
                ui.spinner();
            }
            if ui
                .button(t!("🔒 Lock & clear session"))
                .on_hover_text(t!("Forget the key held in RAM and empty this conversation."))
                .clicked()
            {
                let msg = t!("Key and conversation cleared.").to_string();
                s.clear();
                s.wipe_secrets();
                s.google.save_feedback = Some((msg.clone(), false));
                s.status = Some((msg.clone(), false));
                toast = Some((msg, crate::ui_util::ToastKind::Info));
            }
        });
        if let Some(tls) = &s.google.last_tls {
            ui.label(
                RichText::new(tf!("Connection: {}", tls.summary(t!(tls.route()))))
                    .size(12.0)
                    .color(p.good),
            );
            if !tls.cipher_suite.is_empty() {
                ui.label(
                    RichText::new(tf!("Cipher suite: {}", tls.cipher_suite))
                        .size(11.5)
                        .color(p.weak),
                );
            }
        }
        if let Some((note, failed)) = &s.google.verify_note {
            ui.label(RichText::new(note.as_str()).size(12.0).color(if *failed {
                p.bad
            } else {
                p.good
            }));
        }
        ui.label(
            RichText::new(t!(
                "Get a key at aistudio.google.com. It is encrypted with Windows DPAPI for this user and kept in Windows Credential Manager; UmaYu never writes it to a file. Gemini requests send the key only in the x-goog-api-key header, never in the URL."
            ))
            .size(11.5)
            .color(p.weak),
        );

        api_connection_security(ui);
        spending_guard(ui);
        toast
    }

    /// Settings → AI assistant, Command Code Provider API backend.
    pub(crate) fn commandcode_api_settings(
        ui: &mut egui::Ui,
        s: &mut AskState,
    ) -> Option<(String, crate::ui_util::ToastKind)> {
        let p = pal(ui);
        let mut toast = None;
        filter_heading(ui, t!("Model"));
        let current = s.commandcode.model.clone();
        let discovered = &s.commandcode.discovered_models;
        if !discovered.is_empty() {
            let items = move || {
                discovered
                    .iter()
                    .map(|m| {
                        let mut meta_parts = Vec::new();
                        if !m.owned_by.is_empty() {
                            meta_parts.push(m.owned_by.clone());
                        }
                        if let Some(ctx_len) = m.context_length {
                            meta_parts.push(format!("{}k ctx", ctx_len / 1000));
                        }
                        if !m.supported_endpoints.is_empty() {
                            meta_parts.push(m.supported_endpoints.join(", "));
                        }
                        let label = if m.name == m.id {
                            m.id.clone()
                        } else {
                            format!("{} ({})", m.name, m.id)
                        };
                        (Some(m.id.clone()), label, meta_parts.join(" · "))
                    })
                    .collect::<crate::ui_util::ComboItems<String>>()
            };
            if let Some(picked) = crate::ui_util::search_combo(
                ui,
                "commandcode_model",
                s.commandcode.model_label(),
                300.0,
                items,
                Some(&current),
            ) && let Ok(id) = crate::ask_commandcode::sanitize_model(&picked)
                && id != s.commandcode.model
            {
                s.commandcode.model = id.clone();
                s.commandcode.model_input = id;
                crate::settings::set("commandcode_model", json!(s.commandcode.model));
            }
            if let Some(info) = s
                .commandcode
                .discovered_models
                .iter()
                .find(|m| m.id == s.commandcode.model)
            {
                ui.horizontal_wrapped(|ui| {
                    let route = crate::ask_commandcode::pick_endpoint_segment(
                        &info.id,
                        &info.supported_endpoints,
                    );
                    badge(ui, format!("/provider/v1/{route}"), p.sky);
                    if let Some(ctx_len) = info.context_length {
                        badge(ui, tf!("{} tokens", ctx_len), p.weak);
                    }
                    if !info.owned_by.is_empty() {
                        badge(ui, &info.owned_by, p.weak);
                    }
                });
            }
        } else {
            ui.label(
                RichText::new(t!(
                    "Save your key and click Verify key & Refresh models to load the live Command Code model list, or enter a model ID below."
                ))
                .size(11.5)
                .color(p.weak),
            );
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(t!("Custom model ID:")).size(12.0).color(p.weak));
            let resp = ui.add(
                egui::TextEdit::singleline(&mut s.commandcode.model_input)
                    .hint_text(crate::ask_commandcode::DEFAULT_MODEL)
                    .desired_width(240.0),
            );
            let apply_clicked = ui.small_btn(t!("Use")).clicked();
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (apply_clicked || enter)
                && let Ok(id) = crate::ask_commandcode::sanitize_model(&s.commandcode.model_input)
            {
                s.commandcode.model = id.clone();
                s.commandcode.model_input = id;
                crate::settings::set("commandcode_model", json!(s.commandcode.model));
            }
        });
        ui.horizontal_wrapped(|ui| {
            badge(
                ui,
                t!("🛡 Automatically sends CommandCode-Session-Id per conversation"),
                p.good,
            );
        });

        filter_heading(ui, t!("API key"));
        let source = s.commandcode.key_source.clone();
        let has_key = s.commandcode.saved_key.is_some()
            || !matches!(source, crate::ai_security::KeySource::None);
        badge(
            ui,
            format!(
                "{} {}",
                if has_key { "✔" } else { "✖" },
                t!(source.describe())
            ),
            if has_key { p.good } else { p.warn },
        );
        if let Some(hint) = s.commandcode.saved_key.as_ref().map(|k| k.masked_hint()) {
            ui.label(
                RichText::new(tf!("Key in the vault: {}", hint))
                    .size(11.5)
                    .color(p.weak),
            );
        }
        if let Some(error) = &s.commandcode.key_error {
            ui.label(
                RichText::new(tf!("The vault refused the saved key: {}", error))
                    .size(11.5)
                    .color(p.warn),
            );
        }
        ui.add_space(4.0);
        let (changed, enter_pressed) = secret_input_row(
            ui,
            "commandcode_api_key_input",
            "cc-…",
            &mut s.commandcode.key_input,
            &mut s.commandcode.key_revealed,
            &mut s.commandcode.key_revealed_until,
        );
        if changed {
            s.commandcode.save_feedback = None;
        }
        let can_save = !s.commandcode.key_input.trim().is_empty();
        ui.horizontal(|ui| {
            let save_clicked = ui
                .add_enabled(can_save, egui::Button::new(t!("💾 Save key")))
                .on_disabled_hover_text(t!("Paste your API key above first"))
                .clicked();
            if can_save && (save_clicked || enter_pressed) {
                match crate::ai_security::validate_commandcode_api_key_input(&s.commandcode.key_input)
                {
                    Ok(key) => {
                        match crate::ai_security::store_commandcode_key(&key) {
                            Ok(()) => {
                                let msg =
                                    t!("Key saved to encrypted vault.dat (DPAPI).").to_string();
                                s.commandcode.saved_key =
                                    crate::ai_security::SealedSecret::new(&key).ok();
                                s.commandcode.key_source = crate::ai_security::KeySource::Vault;
                                s.commandcode.key_error = None;
                                s.commandcode.key_revealed = false;
                                s.commandcode.key_revealed_until = None;
                                s.commandcode.save_feedback = Some((msg.clone(), false));
                                s.status = Some((msg.clone(), false));
                                toast = Some((msg, crate::ui_util::ToastKind::Success));
                            }
                            Err(e) => {
                                let msg = tf!("Couldn't save the key: {}", e);
                                s.commandcode.key_error = Some(e);
                                s.commandcode.save_feedback = Some((msg.clone(), true));
                                s.status = Some((msg.clone(), true));
                                toast = Some((msg, crate::ui_util::ToastKind::Warn));
                            }
                        }
                        crate::ai_security::SecretString::zeroize_string(
                            &mut s.commandcode.key_input,
                        );
                        clear_text_edit_undoer(ui.ctx(), "commandcode_api_key_input");
                    }
                    Err(problem) => {
                        let msg = tf!("That isn't a usable key: {}", t!(problem.0));
                        s.commandcode.save_feedback = Some((msg.clone(), true));
                        s.status = Some((msg.clone(), true));
                        toast = Some((msg, crate::ui_util::ToastKind::Warn));
                    }
                }
            }
            if (s.commandcode.saved_key.is_some()
                || crate::ai_security::vault_has_commandcode_key())
                && ui.small_btn(t!("Forget saved key")).clicked()
            {
                match crate::ai_security::forget_commandcode_key() {
                    Ok(()) => {
                        let msg = t!("Key removed from the vault.").to_string();
                        s.commandcode.saved_key = None;
                        s.commandcode.key_source = if crate::ai_security::commandcode_env_key()
                            .is_some()
                        {
                            crate::ai_security::KeySource::Environment
                        } else {
                            crate::ai_security::KeySource::None
                        };
                        s.commandcode.save_feedback = Some((msg.clone(), false));
                        s.status = Some((msg.clone(), false));
                        toast = Some((msg, crate::ui_util::ToastKind::Info));
                    }
                    Err(e) => {
                        s.commandcode.save_feedback = Some((e.clone(), true));
                        s.status = Some((e.clone(), true));
                        toast = Some((e, crate::ui_util::ToastKind::Warn));
                    }
                }
            }
        });
        save_feedback_label(ui, &s.commandcode.save_feedback);
        ui.horizontal(|ui| {
            let busy = s.commandcode.verify_rx.is_some();
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(t!("🔌 Verify key & Refresh models")),
                )
                .on_hover_text(t!(
                    "Calls GET /provider/v1/models on api.commandcode.ai to verify TLS and load live models without spending chat tokens."
                ))
                .clicked()
            {
                start_commandcode_key_verification(ui.ctx(), s);
            }
            if busy {
                ui.spinner();
            }
            if ui
                .button(t!("🔒 Lock & clear session"))
                .on_hover_text(t!("Forget the key held in RAM and empty this conversation."))
                .clicked()
            {
                let msg = t!("Key and conversation cleared.").to_string();
                s.clear();
                s.wipe_secrets();
                s.commandcode.save_feedback = Some((msg.clone(), false));
                s.status = Some((msg.clone(), false));
                toast = Some((msg, crate::ui_util::ToastKind::Info));
            }
        });
        if let Some(tls) = &s.commandcode.last_tls {
            ui.label(
                RichText::new(tf!("Connection: {}", tls.summary(t!(tls.route()))))
                    .size(12.0)
                    .color(p.good),
            );
            if !tls.cipher_suite.is_empty() {
                ui.label(
                    RichText::new(tf!("Cipher suite: {}", tls.cipher_suite))
                        .size(11.5)
                        .color(p.weak),
                );
            }
        }
        if let Some((note, failed)) = &s.commandcode.verify_note {
            ui.label(RichText::new(note.as_str()).size(12.0).color(if *failed {
                p.bad
            } else {
                p.good
            }));
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(t!(
                    "Requests connect only to api.commandcode.ai/provider/v1 over TLS 1.3/1.2. You can also supply COMMAND_CODE_API_KEY via environment variable. Docs:"
                ))
                .size(11.5)
                .color(p.weak),
            );
            crate::ui_util::web_link(ui, "commandcode.ai/docs", "https://commandcode.ai/docs");
        });

        api_connection_security(ui);
        spending_guard(ui);
        toast
    }

    /// Settings → AI assistant: which writes may happen without the approval card.
    pub(crate) fn agent_permissions(ui: &mut egui::Ui, s: &mut AskState) {
        let p = pal(ui);
        filter_heading(ui, t!("What the assistant may do without asking"));
        ui.label(RichText::new(t!("Drafts (the working plan, the Race sim's builds) always change at once and can be undone from the chat. Writing files asks first, unless you allow it here.")).size(12.0).color(p.weak));
        if ui
            .tick(&mut s.auto_save, t!("Save plans to the plans folder"))
            .changed()
        {
            crate::settings::set("agent_auto_save_plan", json!(s.auto_save));
        }
        if ui
            .tick(&mut s.auto_log, t!("Add entries to the results logs"))
            .changed()
        {
            crate::settings::set("agent_auto_log_result", json!(s.auto_log));
        }
        ui.add_enabled(
            false,
            egui::Checkbox::new(
                &mut false,
                t!("Change your roster (limit breaks, stars, potential)"),
            ),
        );
        ui.label(
            RichText::new(t!("Roster changes always ask."))
                .size(11.5)
                .color(p.weak),
        );
    }

    /// Settings → AI assistant: unified Thinking & Reasoning configuration for all backends.
    pub(crate) fn thinking_settings_ui(ui: &mut egui::Ui, s: &mut AskState) {
        let p = pal(ui);
        ui.separator();
        ui.add_space(6.0);
        filter_heading(ui, t!("🧠 Thinking & Reasoning"));
        ui.label(
            RichText::new(t!(
                "Gives non-thinking models structured simulated thinking (<think>…</think>) and lets thinking models optionally layer UmaYu's verification checklist for higher accuracy. Also adds leading \"reasoning\" deliberation to Deck and Inheritance AI advisors."
            ))
            .size(size::SM)
            .color(p.weak),
        );
        ui.add_space(4.0);
        let cap = s.active_thinking_capability();
        let before = s.thinking;
        let mut enabled = s.thinking.is_effectively_on(cap);
        ui.horizontal_wrapped(|ui| {
            if cap.is_always_on() {
                ui.add_enabled_ui(false, |ui| {
                    ui.tick(&mut enabled, t!("Enable Thinking & Reasoning"));
                });
                badge(ui, t!("🔒 Always on automatically for this model"), p.accent)
                    .on_hover_text(t!(
                        "Built-in thinking is always enabled automatically on this model and cannot be turned off."
                    ));
            } else if ui
                .tick(&mut enabled, t!("Enable Thinking & Reasoning"))
                .changed()
            {
                s.thinking.toggle_manual(cap);
            }
        });
        ui.add_space(4.0);
        let mode_choices: Vec<(crate::ai_thinking::ThinkingMode, String, &str)> = vec![
            (
                crate::ai_thinking::ThinkingMode::Auto,
                t!("Auto").to_string(),
                t!("Use native thinking when supported, or simulated thinking automatically when not"),
            ),
            (
                crate::ai_thinking::ThinkingMode::Enhanced,
                t!("Enhanced").to_string(),
                t!("Always layer UmaYu's structured verification checklist (all models)"),
            ),
            (
                crate::ai_thinking::ThinkingMode::Off,
                t!("Off").to_string(),
                t!("Disable thinking directives and advisor reasoning config"),
            ),
        ];
        if cap.is_always_on() {
            let display_mode = match s.thinking.mode {
                crate::ai_thinking::ThinkingMode::Off => crate::ai_thinking::ThinkingMode::Auto,
                other => other,
            };
            egui::Frame::new()
                .fill(p.input)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(3))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        for (mode, label, hover) in &mode_choices {
                            let is_off = *mode == crate::ai_thinking::ThinkingMode::Off;
                            let on = display_mode == *mode;
                            let btn = egui::Button::new(
                                RichText::new(t!(label))
                                    .size(14.0)
                                    .color(if on { p.text } else { p.weak }),
                            )
                            .fill(if on { p.raised } else { Color32::TRANSPARENT })
                            .stroke(if on {
                                Stroke::new(1.0, p.accent.gamma_multiply(0.7))
                            } else {
                                Stroke::NONE
                            })
                            .corner_radius(CornerRadius::same(8))
                            .min_size(vec2(0.0, 28.0));
                            let resp = if is_off {
                                ui.add_enabled(false, btn).on_disabled_hover_text(t!(
                                    "Built-in thinking is always enabled automatically on this model and cannot be turned off."
                                ))
                            } else {
                                ui.add(btn).on_hover_text(*hover)
                            };
                            if !is_off && resp.clicked() {
                                s.thinking.mode = *mode;
                                s.thinking.sync_last_on();
                            }
                        }
                    });
                });
        } else {
            let prev_mode = s.thinking.mode;
            crate::ui_util::segmented(ui, &mut s.thinking.mode, &mode_choices);
            if s.thinking.mode != prev_mode {
                s.thinking.sync_last_on();
            }
        }
        ui.add_space(4.0);
        let depth_choices: Vec<(crate::ai_thinking::ThinkingDepth, String, &str)> = vec![
            (
                crate::ai_thinking::ThinkingDepth::Low,
                t!("Low").to_string(),
                t!("Concise 3-bullet check and smaller reasoning budget"),
            ),
            (
                crate::ai_thinking::ThinkingDepth::Standard,
                t!("Standard").to_string(),
                t!("Balanced 4-step Uma Musume verification"),
            ),
            (
                crate::ai_thinking::ThinkingDepth::Deep,
                t!("Deep").to_string(),
                t!("Thorough analysis with explicit legality self-critique"),
            ),
        ];
        ui.add_enabled_ui(s.thinking.is_effectively_on(cap), |ui| {
            crate::ui_util::segmented(ui, &mut s.thinking.depth, &depth_choices);
        });
        ui.add_space(4.0);
        let effective = s.thinking.resolve(cap);
        let summary = crate::ai_thinking::strategy_summary(effective, cap, s.thinking.depth);
        let tone = match effective {
            crate::ai_thinking::EffectiveThinking::NativeOnly
            | crate::ai_thinking::EffectiveThinking::NativePlusChecklist => p.accent,
            crate::ai_thinking::EffectiveThinking::Simulated => p.good,
            crate::ai_thinking::EffectiveThinking::Off => p.weak,
        };
        badge(ui, summary, tone);
        ui.add_space(4.0);
        ui.tick(
            &mut s.thinking.show_in_chat,
            t!("Show collapsible thought process in Ask chat"),
        );
        ui.tick(
            &mut s.thinking.apply_to_advisors,
            t!("Use structured reasoning in Deck & Inheritance AI advisors"),
        );
        if s.thinking != before {
            s.thinking.save();
            // Refresh cached system prompt only before the first message so live Claude
            // thinking block signatures remain valid mid-conversation.
            if s.messages.is_empty() {
                s.system = None;
            }
        }
    }

    /// Settings → AI assistant: toggle the 3 contextual follow-up suggestions beneath replies.
    pub(crate) fn followups_settings_ui(ui: &mut egui::Ui, s: &mut AskState) {
        let p = pal(ui);
        ui.separator();
        ui.add_space(6.0);
        filter_heading(ui, t!("💡 Follow-up suggestions"));
        ui.label(
            RichText::new(t!(
                "After each completed reply, show 3 clickable follow-up prompts based on the last question and answer. Uses zero extra tokens when the model includes them inline; falls back cleanly to a short background request or local suggestions."
            ))
            .size(size::SM)
            .color(p.weak),
        );
        let mut enabled = s.followups_enabled;
        if ui
            .tick(
                &mut enabled,
                t!("Show 3 follow-up suggestions after each reply"),
            )
            .changed()
        {
            s.followups_enabled = enabled;
            let _ = crate::settings::set("ask_followups_enabled", json!(enabled));
            if !enabled {
                s.clear_followups();
            }
        }
    }

    /// Settings → AI assistant: Hybrid Local + Online Web Search and opt-in SerpAPI vault.
    pub(crate) fn search_settings_ui(
        ui: &mut egui::Ui,
        s: &mut AskState,
    ) -> Option<(String, crate::ui_util::ToastKind)> {
        let p = pal(ui);
        let mut toast: Option<(String, crate::ui_util::ToastKind)> = None;
        ui.separator();
        ui.add_space(6.0);
        filter_heading(ui, t!("🌐 Web Search"));
        ui.label(
            RichText::new(t!(
                "Combine UmaYu's local game data with live web search for recent banners, new scenarios, and meta shifts. Local game data always takes priority; web-sourced facts are labeled as online search."
            ))
            .size(size::SM)
            .color(p.weak),
        );
        ui.add_space(4.0);
        let mut changed = false;
        changed |= ui
            .tick(
                &mut s.search.native_enabled,
                t!("Enable native web search on supported models (Gemini, Claude) — default ON"),
            )
            .changed();
        changed |= ui
            .tick(
                &mut s.search.third_party_enabled,
                t!("Enable third-party SerpAPI search on non-native models (Ollama, OpenCode) — default OFF"),
            )
            .changed();
        changed |= ui
            .tick(
                &mut s.search.advisors_enabled,
                t!("Use online search in Deck & Inheritance AI advisors"),
            )
            .changed();
        if changed {
            s.search.save();
        }
        if s.search.third_party_enabled && s.backend == Backend::Ollama {
            ui.label(
                RichText::new(t!(
                    "Privacy notice: Ollama stays local, but SerpAPI search queries leave your PC to serpapi.com (personal paths, trainer name, and secrets are scrubbed)."
                ))
                .size(11.5)
                .color(p.warn),
            );
        }
        ui.add_space(4.0);
        let has_key = s.has_serpapi_key();
        let badge_text = if s.serpapi.saved_key.is_some() || crate::ai_security::vault_has_serpapi_key() {
            (t!("SerpAPI key stored in Windows Credential Vault (DPAPI)"), p.good)
        } else if crate::ai_security::serpapi_env_key().is_some() {
            (t!("SerpAPI key loaded from SERPAPI_API_KEY"), p.good)
        } else if s.search.third_party_enabled {
            (t!("No SerpAPI key configured — third-party search will stay inactive"), p.warn)
        } else {
            (t!("Optional: add a SerpAPI key for Ollama / OpenCode web search"), p.weak)
        };
        ui.label(RichText::new(badge_text.0).size(12.0).color(badge_text.1));
        if let Some(err) = &s.serpapi.key_error {
            ui.label(RichText::new(err).size(11.5).color(p.bad));
        }
        let (input_changed, enter_save) = secret_input_row(
            ui,
            "serpapi_api_key_input",
            t!("Paste your SerpAPI key from serpapi.com"),
            &mut s.serpapi.key_input,
            &mut s.serpapi.key_revealed,
            &mut s.serpapi.key_revealed_until,
        );
        if input_changed {
            s.serpapi.save_feedback = None;
        }
        ui.horizontal(|ui| {
            let can_save = !s.serpapi.key_input.trim().is_empty();
            let clicked_save = ui
                .add_enabled(can_save, egui::Button::new(t!("💾 Save key")))
                .on_disabled_hover_text(t!("Paste your API key above first"))
                .clicked();
            if can_save && (clicked_save || enter_save) {
                match crate::ai_security::validate_serpapi_api_key_input(&s.serpapi.key_input) {
                    Ok(key) => match crate::ai_security::store_serpapi_key(&key) {
                        Ok(()) => {
                            let msg = t!("Key saved to encrypted vault.dat (DPAPI).").to_string();
                            s.serpapi.saved_key = crate::ai_security::SealedSecret::new(&key).ok();
                            s.serpapi.key_source = crate::ai_security::KeySource::Vault;
                            s.serpapi.key_error = None;
                            s.serpapi.verify_note = None;
                            s.serpapi.save_feedback = Some((msg.clone(), false));
                            crate::ai_security::SecretString::zeroize_string(
                                &mut s.serpapi.key_input,
                            );
                            clear_text_edit_undoer(ui.ctx(), "serpapi_api_key_input");
                            s.serpapi.key_revealed = false;
                            s.serpapi.key_revealed_until = None;
                            toast = Some((msg, crate::ui_util::ToastKind::Success));
                        }
                        Err(e) => {
                            s.serpapi.save_feedback = Some((e.clone(), true));
                            toast = Some((e, crate::ui_util::ToastKind::Warn));
                        }
                    },
                    Err(problem) => {
                        let msg = t!(problem.0).to_string();
                        s.serpapi.save_feedback = Some((msg.clone(), true));
                        toast = Some((msg, crate::ui_util::ToastKind::Warn));
                    }
                }
            }
            if (s.serpapi.saved_key.is_some() || crate::ai_security::vault_has_serpapi_key())
                && ui.small_btn(t!("Forget saved key")).clicked()
            {
                match crate::ai_security::forget_serpapi_key() {
                    Ok(()) => {
                        let msg = t!("Key removed from the vault.").to_string();
                        s.serpapi.saved_key = None;
                        s.serpapi.key_source = crate::ai_security::KeySource::None;
                        s.serpapi.verify_note = None;
                        s.serpapi.save_feedback = Some((msg.clone(), false));
                        toast = Some((msg, crate::ui_util::ToastKind::Info));
                    }
                    Err(e) => {
                        s.serpapi.save_feedback = Some((e.clone(), true));
                        toast = Some((e, crate::ui_util::ToastKind::Warn));
                    }
                }
            }
            let busy = s.serpapi.verify_rx.is_some();
            if ui
                .add_enabled(has_key && !busy, egui::Button::new(t!("🔌 Verify key")))
                .on_hover_text(t!(
                    "Checks GET /account.json on serpapi.com without consuming search credits."
                ))
                .clicked()
            {
                start_serpapi_key_verification(ui.ctx(), s);
            }
            if busy {
                ui.spinner();
            }
            if ui
                .small_btn(t!("Get key at serpapi.com"))
                .on_hover_text("https://serpapi.com/manage-api-key")
                .clicked()
            {
                ui.ctx()
                    .open_url(egui::OpenUrl::new_tab("https://serpapi.com/manage-api-key"));
            }
        });
        save_feedback_label(ui, &s.serpapi.save_feedback);
        if let Some((note, failed)) = &s.serpapi.verify_note {
            ui.label(RichText::new(note.as_str()).size(12.0).color(if *failed {
                p.bad
            } else {
                p.good
            }));
        }
        toast
    }

    /// Settings → AI assistant: the saved chat history limit and clear-all action.
    pub(crate) fn chat_history_settings(ui: &mut egui::Ui, s: &mut AskState) {
        let p = pal(ui);
        ui.separator();
        ui.add_space(6.0);
        filter_heading(ui, t!("💬 Chat history"));
        ui.label(
            RichText::new(t!(
                "Saved chats are kept on this PC in %APPDATA%\\UmaYu\\chat_history with owner-only permissions; no API keys or raw media are stored."
            ))
            .size(size::SM)
            .color(p.weak),
        );
        ui.horizontal(|ui| {
            ui.label(RichText::new(t!("Maximum saved chats")).color(p.text));
            let mut max = crate::ask_history::history_max() as u64;
            let changed = ui
                .add(
                    egui::DragValue::new(&mut max)
                        .range(
                            crate::ask_history::MIN_HISTORY_MAX
                                ..=crate::ask_history::MAX_HISTORY_MAX,
                        )
                        .speed(1.0),
                )
                .changed();
            if changed {
                let max = max.clamp(
                    crate::ask_history::MIN_HISTORY_MAX,
                    crate::ask_history::MAX_HISTORY_MAX,
                );
                crate::settings::set("ask_history_max", json!(max));
                crate::ask_history::prune_to(max as usize);
            }
        });
        ui.label(
            RichText::new(t!(
                "Oldest chats are removed automatically when the limit is reached."
            ))
            .size(size::XS)
            .color(p.weak),
        );
        ui.add_space(6.0);
        if s.history_clear_confirm {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(t!("Delete every saved chat? This cannot be undone."))
                        .size(size::SM)
                        .color(p.warn),
                );
                if ui
                    .add(
                        egui::Button::new(RichText::new(t!("⚠ Clear all")).color(Color32::WHITE))
                            .fill(p.bad),
                    )
                    .clicked()
                {
                    crate::ask_history::clear_all();
                    s.history_clear_confirm = false;
                    s.history_id = None;
                    s.history_title = None;
                }
                if ui.button(t!("Cancel")).clicked() {
                    s.history_clear_confirm = false;
                }
            });
        } else if ui.button(t!("🗑 Clear all chat history")).clicked() {
            s.history_clear_confirm = true;
        }
    }

    /// Settings → AI assistant: opt-in local chat logs (OFF by default) for debugging and
    /// bug reports, sealed with DPAPI, authenticated by HMAC-SHA256 and privacy-safe to export.
    pub(crate) fn chat_log_settings(
        ui: &mut egui::Ui,
        s: &mut AskState,
        privacy: &crate::ai_security::PrivacyOptions,
    ) {
        let p = pal(ui);
        ui.separator();
        ui.add_space(6.0);
        filter_heading(ui, t!("📝 Local chat logs (for debugging & bug reports)"));
        let mut enabled = crate::ask_log::enabled();
        if ui
            .tick(&mut enabled, t!("Enable local chat logging"))
            .on_hover_text(t!(
                "Logs are stored only on this PC and never leave it unless you export or copy them yourself."
            ))
            .changed()
        {
            crate::settings::set("ask_chat_log_enabled", json!(enabled));
        }
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 9))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(tf!(
                        "Logs are saved strictly on this PC in {}. They are never sent anywhere automatically. Each log keeps the conversation ID, message/reply IDs, chat text, and error details to help diagnose issues or attach to a bug report.",
                        crate::ask_log::display_dir()
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );
            });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            badge(
                ui,
                t!("🔒 DPAPI encrypted (this Windows user only)"),
                p.good,
            );
            badge(ui, t!("✓ HMAC-SHA256 tamper-checked"), p.good);
            badge(
                ui,
                t!("🛡 Owner-only ACL · Secrets auto-scrubbed"),
                p.good,
            );
        });
        if !enabled {
            ui.label(
                RichText::new(t!(
                    "Local chat logging is off. No chat content is written to disk."
                ))
                .size(size::XS)
                .color(p.weak),
            );
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t!("Maximum saved log files")).color(p.text));
            let mut max = crate::ask_log::max_files() as u64;
            let changed = ui
                .add(
                    egui::DragValue::new(&mut max)
                        .range(
                            crate::ask_log::MIN_MAX_FILES
                                ..=crate::ask_log::MAX_MAX_FILES,
                        )
                        .speed(1.0),
                )
                .changed();
            if changed {
                let max = max.clamp(
                    crate::ask_log::MIN_MAX_FILES,
                    crate::ask_log::MAX_MAX_FILES,
                );
                crate::settings::set("ask_chat_log_max_files", json!(max));
                crate::ask_log::prune_now(max as usize);
                s.chat_log_stats_at = None;
            }
        });
        if s
            .chat_log_stats_at
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
        {
            s.chat_log_stats = crate::ask_log::stats();
            s.chat_log_stats_at = Some(Instant::now());
        }
        let (count, bytes) = s.chat_log_stats;
        let kb = bytes.div_ceil(1024);
        ui.label(
            RichText::new(tf!(
                "{} log files · {} KB",
                count,
                kb
            ))
            .size(size::XS)
            .color(p.weak),
        );
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(t!("Bug report contents"))
                    .size(size::SM)
                    .color(p.text),
            );
            ui.radio_value(
                &mut s.chat_log_export_mode,
                crate::ask_log::ChatLogExportMode::IdsAndErrorsOnly,
                t!("IDs & Errors only (Recommended for public issues)"),
            )
            .on_hover_text(t!(
                "Exports conversation and message IDs, timestamps, backend and model, tool names and error details, with all chat text removed."
            ));
            ui.radio_value(
                &mut s.chat_log_export_mode,
                crate::ask_log::ChatLogExportMode::FullRedactedTranscript,
                t!("Full redacted transcript"),
            )
            .on_hover_text(t!(
                "Decrypts in memory and exports the transcript with secrets, local paths and trainer name redacted."
            ));
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .small_btn(t!("📂 Open log folder"))
                .on_hover_text(t!("Open %APPDATA%\\UmaYu\\chat_logs\\ in File Explorer."))
                .clicked()
            {
                match crate::ask_log::ensure_dir_for_ui()
                    .and_then(|dir| crate::gameaudio::export::open_folder_in_explorer(&dir))
                {
                    Ok(()) => {}
                    Err(error) => {
                        s.status = Some((tf!("Open log folder failed: {}", error), true));
                    }
                }
            }
            if ui
                .small_btn(t!("📋 Copy active conversation diagnostic report"))
                .on_hover_text(t!(
                    "A redacted copy of this conversation's log in JSON, ready to paste into a bug report."
                ))
                .clicked()
            {
                let mode = s.chat_log_export_mode;
                let outcome = match s.history_id.clone() {
                    Some(id) => crate::ask_log::export_report(&id, mode, privacy),
                    None => Ok(None),
                };
                match outcome {
                    Ok(Some(report)) => {
                        ui.ctx().copy_text(report);
                        s.status = Some((
                            t!("Copied the diagnostic report for this conversation.").into(),
                            false,
                        ));
                    }
                    Ok(None) => {
                        s.status = Some((
                            t!("No local chat log for this conversation yet.").into(),
                            false,
                        ));
                    }
                    Err(error) => {
                        s.status = Some((tf!("Could not export chat log: {}", error), true));
                    }
                }
            }
            if ui
                .small_btn(t!("📤 Export bug report"))
                .on_hover_text(t!(
                    "Save a local JSON copy of the current conversation log to a file you choose."
                ))
                .clicked()
            {
                let mode = s.chat_log_export_mode;
                let outcome = match s.history_id.clone() {
                    Some(id) => crate::ask_log::export_report(&id, mode, privacy),
                    None => Ok(None),
                };
                match outcome {
                    Ok(Some(report)) => {
                        let suggested = format!(
                            "umayu-chatlog-{}.json",
                            s.history_id.as_deref().unwrap_or("chat")
                        );
                        let picked = rfd::FileDialog::new()
                            .set_title(t!("Export chat log"))
                            .set_file_name(&suggested)
                            .add_filter("JSON", &["json"])
                            .save_file();
                        if let Some(path) = picked {
                            match std::fs::write(&path, report.as_bytes()) {
                                Ok(()) => {
                                    s.status = Some((
                                        tf!("Exported chat log to {}", path.display()),
                                        false,
                                    ));
                                }
                                Err(error) => {
                                    s.status = Some((
                                        tf!("Could not export chat log: {}", error),
                                        true,
                                    ));
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        s.status = Some((
                            t!("No local chat log for this conversation yet.").into(),
                            false,
                        ));
                    }
                    Err(error) => {
                        s.status = Some((tf!("Could not export chat log: {}", error), true));
                    }
                }
            }
        });
        ui.add_space(4.0);
        if s.chat_log_clear_confirm {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(t!("Delete every local chat log? This cannot be undone."))
                        .size(size::SM)
                        .color(p.warn),
                );
                if ui
                    .add(
                        egui::Button::new(RichText::new(t!("⚠ Clear all")).color(Color32::WHITE))
                            .fill(p.bad),
                    )
                    .clicked()
                {
                    let (removed, _) = crate::ask_log::stats();
                    crate::ask_log::clear_all();
                    s.chat_log_clear_confirm = false;
                    s.chat_log_stats_at = None;
                    s.status = Some((
                        tf!("Cleared {} local chat log file(s).", removed),
                        false,
                    ));
                }
                if ui.button(t!("Cancel")).clicked() {
                    s.chat_log_clear_confirm = false;
                }
            });
        } else if ui
            .button(t!("🗑 Clear all chat logs"))
            .on_hover_text(t!("Delete all saved chat logs from %APPDATA%\\UmaYu\\chat_logs\\."))
            .clicked()
        {
            s.chat_log_clear_confirm = true;
        }
        ui.add_space(4.0);
        if s.chat_log_rotate_confirm {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(t!(
                        "Rotate the log integrity key? Every existing chat log will be deleted because old logs can no longer be verified."
                    ))
                    .size(size::SM)
                    .color(p.warn),
                );
                if ui
                    .add(
                        egui::Button::new(RichText::new(t!("⚠ Rotate & clear")).color(Color32::WHITE))
                            .fill(p.bad),
                    )
                    .clicked()
                {
                    match crate::ask_log::rotate_key_and_clear() {
                        Ok(removed) => {
                            s.chat_log_rotate_confirm = false;
                            s.chat_log_stats_at = None;
                            s.status = Some((
                                tf!(
                                    "Rotated the log integrity key and cleared {} old log file(s).",
                                    removed
                                ),
                                false,
                            ));
                        }
                        Err(error) => {
                            s.chat_log_rotate_confirm = false;
                            s.status =
                                Some((tf!("Rotate key failed: {}", error), true));
                        }
                    }
                }
                if ui.button(t!("Cancel")).clicked() {
                    s.chat_log_rotate_confirm = false;
                }
            });
        } else if ui
            .button(t!("🔄 Rotate log integrity key & clear old logs"))
            .on_hover_text(t!(
                "Creates a new HMAC-SHA256 key in Windows Credential Manager and deletes the old logs, which can no longer be verified."
            ))
            .clicked()
        {
            s.chat_log_rotate_confirm = true;
        }
    }
}

/// Runs `GET /v1/models` over the hardened transport on a worker thread: it proves the key works
/// and reports what TLS the socket negotiated, without spending chat tokens.
pub(crate) fn start_key_verification(ctx: &egui::Context, s: &mut AskState) {
    if s.verify_rx.is_some() {
        return;
    }
    let Some(auth) = pick_auth(s) else {
        s.status = Some((t!("No API key to verify. Save one first.").into(), true));
        return;
    };
    let (tx, rx) = channel();
    let wake = ctx.clone();
    std::thread::spawn(move || {
        let secret = match auth {
            Auth::ApiKey(key) => crate::ai_security::AuthKind::ApiKey(key),
            Auth::Bearer(token) => crate::ai_security::AuthKind::Bearer(token),
        };
        let request = crate::ai_security::Request {
            host: crate::ai_security::ProviderHost::Anthropic,
            path: crate::ai_security::PATH_MODELS.to_string(),
            body: None,
            auth: secret,
            betas: Vec::new(),
            extra_headers: Vec::new(),
        };
        let cancel = crate::ai_security::WinHttpCancelHandle::default();
        let outcome = match crate::ai_security::stream(request, &cancel, |_| {}) {
            Ok((response, body)) if response.ok() => {
                let count = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|v| v["data"].as_array().map(Vec::len));
                let detail = match count {
                    Some(n) => tf!(
                        "✔ Verified · {} · {} models available",
                        response.tls.summary(t!(response.tls.route())),
                        n
                    ),
                    None => tf!(
                        "✔ Verified · {}",
                        response.tls.summary(t!(response.tls.route()))
                    ),
                };
                Ok((response.tls, detail))
            }
            Ok((response, body)) => {
                let message = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|v| v["error"]["message"].as_str().map(String::from))
                    .unwrap_or_else(|| t!("the key was refused").into());
                // The refusal still carried a handshake: keep it for the status badges.
                Err((response.tls, tf!("✖ {} ({})", message, response.status)))
            }
            Err(e) => Err((crate::ai_security::TlsInfo::default(), format!("✖ {e}"))),
        };
        let _ = tx.send(outcome);
        wake.request_repaint();
    });
    s.verify_rx = Some(rx);
    s.verify_note = Some((t!("Checking the key and the connection…").into(), false));
    s.status = Some((t!("Checking the key and the connection…").into(), false));
}

/// The secret this tab would use right now, without touching the transcript.
fn pick_auth(s: &AskState) -> Option<Auth> {
    if let Ok(k) = std::env::var("ANTHROPIC_API_KEY")
        && !k.trim().is_empty()
    {
        return Some(Auth::ApiKey(crate::ai_security::SecretString::new(
            k.trim(),
        )));
    }
    if let Ok(key) = crate::ai_security::validate_claude_api_key_input(&s.key_input) {
        return Some(Auth::ApiKey(key));
    }
    s.saved_key
        .as_ref()
        .and_then(|k| k.unseal().ok())
        .map(Auth::ApiKey)
}

/// The Google AI key this tab would use for verification, without touching the transcript.
fn pick_google_auth(s: &AskState) -> Option<crate::ai_security::SecretString> {
    if let Ok(key) = crate::ai_security::validate_google_api_key_input(&s.google.key_input) {
        return Some(key);
    }
    s.google.saved_key.as_ref().and_then(|k| k.unseal().ok())
}

/// Runs `GET /v1beta/models` over the hardened transport on a worker thread: it proves the Google
/// key works, lists its models and reports what TLS the socket negotiated.
pub(crate) fn start_google_key_verification(ctx: &egui::Context, s: &mut AskState) {
    if s.google.verify_rx.is_some() {
        return;
    }
    let Some(key) = pick_google_auth(s) else {
        s.status = Some((t!("No API key to verify. Save one first.").into(), true));
        return;
    };
    let (tx, rx) = channel();
    let wake = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(crate::ai_security::verify_google_key(&key));
        wake.request_repaint();
    });
    s.google.verify_rx = Some(rx);
    let note = t!("Checking the key and the connection…").to_string();
    s.google.verify_note = Some((note.clone(), false));
    s.status = Some((note, false));
}

/// Runs `GET /provider/v1/models` on `api.commandcode.ai` over a worker thread.
pub(crate) fn start_commandcode_key_verification(ctx: &egui::Context, s: &mut AskState) {
    if s.commandcode.verify_rx.is_some() {
        return;
    }
    let Some(key) = s.commandcode_auth() else {
        s.status = Some((t!("No API key to verify. Save one first.").into(), true));
        return;
    };
    let (tx, rx) = channel();
    let wake = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(crate::ai_security::verify_commandcode_key(&key));
        wake.request_repaint();
    });
    s.commandcode.verify_rx = Some(rx);
    let note = t!("Checking the key and the connection…").to_string();
    s.commandcode.verify_note = Some((note.clone(), false));
    s.status = Some((note, false));
}

/// Checks the optional SerpAPI key via `GET /account.json` (zero search credits consumed).
pub(crate) fn start_serpapi_key_verification(ctx: &egui::Context, s: &mut AskState) {
    if s.serpapi.verify_rx.is_some() {
        return;
    }
    let Some(key) = s.serpapi_key() else {
        s.serpapi.verify_note = Some((t!("No API key to verify. Save one first.").into(), true));
        return;
    };
    let (tx, rx) = channel();
    let wake = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(crate::ai_security::verify_serpapi_key(&key));
        wake.request_repaint();
    });
    s.serpapi.verify_rx = Some(rx);
    s.serpapi.verify_note = Some((t!("Checking the key and the connection…").into(), false));
}

/// Hardened masked secret input row with explicit `egui::Id`, bounded width, 15-second
/// auto-remask TTL, Show/Hide toggle and Enter submit detection. Returns `(changed, enter_pressed)`.
pub(crate) fn secret_input_row(
    ui: &mut egui::Ui,
    id: &str,
    hint: &str,
    input: &mut String,
    revealed: &mut bool,
    revealed_until: &mut Option<Instant>,
) -> (bool, bool) {
    if *revealed
        && let Some(deadline) = *revealed_until
    {
        let now = Instant::now();
        if now >= deadline {
            *revealed = false;
            *revealed_until = None;
        } else {
            ui.ctx()
                .request_repaint_after((deadline - now).min(Duration::from_secs(1)));
        }
    }
    let mut changed = false;
    let mut enter_pressed = false;
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 44.0).clamp(180.0, 460.0);
        let resp = ui.add(
            egui::TextEdit::singleline(input)
                .id(egui::Id::unique(id))
                .password(!*revealed)
                .hint_text(hint)
                .desired_width(width),
        );
        changed = resp.changed();
        enter_pressed = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let hover = if *revealed {
            t!("Hide key (auto-hides after 15 s)")
        } else {
            t!("Show key (auto-hides after 15 s)")
        };
        if ui
            .add(egui::Button::new("👁").selected(*revealed))
            .on_hover_text(hover)
            .clicked()
        {
            *revealed = !*revealed;
            *revealed_until = (*revealed).then(|| Instant::now() + SECRET_REVEAL_TTL);
        }
    });
    (changed, enter_pressed)
}

impl App {
    /// Polls background vault passphrase operations (PBKDF2 210k iterations) and reloads keys.
    fn vault_poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.ask.vault_ui.op_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(done)) => {
                self.ask.vault_ui.op_rx = None;
                self.ask.vault_ui.wipe_drafts();
                for id in [
                    "vault_current_pass",
                    "vault_new_pass",
                    "vault_confirm_pass",
                    "vault_unlock_pass",
                ] {
                    clear_text_edit_undoer(ctx, id);
                }
                self.ask.reload_vault_keys();
                self.umamoe.reload_from_vault();
                let msg = match done {
                    VaultOpDone::Unlocked => t!("Vault unlocked. Saved API keys are ready."),
                    VaultOpDone::PassphraseSet => {
                        t!("Master passphrase saved (AES-256-GCM).")
                    }
                    VaultOpDone::PassphraseRemoved => {
                        t!("Master passphrase removed. Vault now uses DPAPI + domain entropy.")
                    }
                };
                self.ask.vault_ui.status_note = Some((msg.to_string(), false));
                self.toast(msg, crate::ui_util::ToastKind::Success);
            }
            Ok(Err(err)) => {
                self.ask.vault_ui.op_rx = None;
                self.ask.vault_ui.invalidate_info();
                self.ask.vault_ui.status_note = Some((err.clone(), true));
                self.toast(err, crate::ui_util::ToastKind::Warn);
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.ask.vault_ui.op_rx = None;
            }
        }
    }

    /// Wipes all unsaved API key/passphrase drafts, hides revealed fields, and clears undoers.
    pub(crate) fn clear_secret_input_drafts(&mut self, ctx: &egui::Context) {
        crate::ai_security::SecretString::zeroize_string(&mut self.ask.key_input);
        crate::ai_security::SecretString::zeroize_string(&mut self.ask.google.key_input);
        crate::ai_security::SecretString::zeroize_string(&mut self.ask.commandcode.key_input);
        crate::ai_security::SecretString::zeroize_string(&mut self.ask.serpapi.key_input);
        crate::ai_security::SecretString::zeroize_string(&mut self.umamoe.key_input);
        self.ask.key_revealed = false;
        self.ask.key_revealed_until = None;
        self.ask.google.key_revealed = false;
        self.ask.google.key_revealed_until = None;
        self.ask.commandcode.key_revealed = false;
        self.ask.commandcode.key_revealed_until = None;
        self.ask.serpapi.key_revealed = false;
        self.ask.serpapi.key_revealed_until = None;
        self.umamoe.key_revealed = false;
        self.umamoe.key_revealed_until = None;
        self.ask.vault_ui.wipe_drafts();
        for id in SECRET_INPUT_IDS {
            clear_text_edit_undoer(ctx, id);
        }
    }

    /// Inline unlock banner shown in Classic & Beta Ask when a locked vault protects a cloud backend.
    pub(crate) fn vault_locked_banner(&mut self, ui: &mut egui::Ui) {
        if !matches!(
            self.ask.backend,
            Backend::ClaudeApi | Backend::GoogleApi | Backend::CommandCode
        ) {
            return;
        }
        let info = self.ask.vault_ui.security_info();
        if !info.locked {
            return;
        }
        let p = pal(ui);
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.warn))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(t!("🔒 Vault is locked — unlock it to use saved API keys."))
                            .size(size::SM)
                            .color(p.warn),
                    );
                    if ui.small_btn(t!("🔒 Unlock vault")).clicked() {
                        self.open_settings(crate::settings_page::SettingsPage::Ai);
                    }
                });
            });
    }

    /// Settings → AI assistant → Privacy & Security: Encrypted Vault & Master Passphrase card.
    pub(crate) fn vault_security_settings(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let info = self.ask.vault_ui.security_info();
        let (ram_ok, ram_locked) = *RAM_SEAL_HEALTH
            .get_or_init(crate::secret_vault::probe_ram_sealing_health);
        let hardening = crate::process_hardening::current_report();
        let busy = self.ask.vault_ui.op_rx.is_some();

        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(semibold(t!("🔐 Encrypted Vault & Master Passphrase"), size::SM));
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let tier = match info.protection {
                        crate::ai_security::VaultProtectionMode::DpapiEntropy => {
                            t!("DPAPI + Domain Entropy")
                        }
                        crate::ai_security::VaultProtectionMode::PassphraseAesGcm => {
                            t!("Master Passphrase · AES-256-GCM")
                        }
                    };
                    badge(
                        ui,
                        tier,
                        if info.protection
                            == crate::ai_security::VaultProtectionMode::PassphraseAesGcm
                        {
                            p.good
                        } else {
                            p.accent
                        },
                    );
                    if info.locked {
                        badge(ui, t!("🔒 Locked"), p.warn);
                    } else {
                        badge(ui, t!("🔓 Unlocked"), p.good);
                    }
                    let ram_label = if ram_ok && ram_locked {
                        t!("RAM sealed + VirtualLock")
                    } else if ram_ok {
                        t!("RAM sealed")
                    } else {
                        t!("RAM sealing unavailable")
                    };
                    badge(ui, ram_label, if ram_ok { p.good } else { p.warn });
                    badge(
                        ui,
                        tf!(
                            "Process hardening {}/{}",
                            hardening.active_count(),
                            hardening.total_count()
                        ),
                        if hardening.active_count() >= 4 {
                            p.good
                        } else {
                            p.warn
                        },
                    );
                });
                ui.add_space(6.0);

                if info.protection == crate::ai_security::VaultProtectionMode::PassphraseAesGcm {
                    if info.locked {
                        ui.label(
                            RichText::new(t!(
                                "Enter your master passphrase to unlock saved API keys."
                            ))
                            .size(size::SM)
                            .color(p.weak),
                        );
                        let (_, enter) = secret_input_row(
                            ui,
                            "vault_unlock_pass",
                            t!("Master passphrase"),
                            &mut self.ask.vault_ui.unlock_pass,
                            &mut self.ask.vault_ui.unlock_revealed,
                            &mut self.ask.vault_ui.unlock_revealed_until,
                        );
                        let can_unlock = !busy && !self.ask.vault_ui.unlock_pass.is_empty();
                        if ui
                            .add_enabled(can_unlock, egui::Button::new(t!("🔓 Unlock vault")))
                            .clicked()
                            || (can_unlock && enter)
                        {
                            let mut pass = std::mem::take(&mut self.ask.vault_ui.unlock_pass);
                            clear_text_edit_undoer(ui.ctx(), "vault_unlock_pass");
                            let (tx, rx) = channel();
                            let wake = ui.ctx().clone();
                            self.ask.vault_ui.op_rx = Some(rx);
                            std::thread::spawn(move || {
                                let res = crate::ai_security::unlock_vault(&pass)
                                    .map(|()| VaultOpDone::Unlocked);
                                crate::ai_security::SecretString::zeroize_string(&mut pass);
                                let _ = tx.send(res);
                                wake.request_repaint();
                            });
                        }
                    } else {
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!busy, egui::Button::new(t!("🔒 Lock vault now")))
                                .clicked()
                            {
                                crate::ai_security::lock_vault();
                                self.ask.wipe_secrets();
                                self.umamoe.wipe_ram_key();
                                self.ask.vault_ui.invalidate_info();
                                self.ask.vault_ui.status_note =
                                    Some((t!("Vault locked and RAM keys wiped.").to_string(), false));
                            }
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(t!(
                                "Change or remove your master passphrase (requires your current passphrase):"
                            ))
                            .size(size::SM)
                            .color(p.weak),
                        );
                        secret_input_row(
                            ui,
                            "vault_current_pass",
                            t!("Current passphrase"),
                            &mut self.ask.vault_ui.current_pass,
                            &mut self.ask.vault_ui.current_revealed,
                            &mut self.ask.vault_ui.current_revealed_until,
                        );
                        secret_input_row(
                            ui,
                            "vault_new_pass",
                            t!("New passphrase (min 8 chars)"),
                            &mut self.ask.vault_ui.new_pass,
                            &mut self.ask.vault_ui.new_revealed,
                            &mut self.ask.vault_ui.new_revealed_until,
                        );
                        secret_input_row(
                            ui,
                            "vault_confirm_pass",
                            t!("Confirm new passphrase"),
                            &mut self.ask.vault_ui.confirm_pass,
                            &mut self.ask.vault_ui.confirm_revealed,
                            &mut self.ask.vault_ui.confirm_revealed_until,
                        );
                        ui.horizontal_wrapped(|ui| {
                            let can_change = !busy
                                && !self.ask.vault_ui.current_pass.is_empty()
                                && self.ask.vault_ui.new_pass.chars().count()
                                    >= crate::secret_vault::MIN_VAULT_PASSPHRASE_LEN
                                && self.ask.vault_ui.new_pass == self.ask.vault_ui.confirm_pass;
                            if ui
                                .add_enabled(
                                    can_change,
                                    egui::Button::new(t!("Change master passphrase")),
                                )
                                .clicked()
                            {
                                let mut cur = std::mem::take(&mut self.ask.vault_ui.current_pass);
                                let mut next = std::mem::take(&mut self.ask.vault_ui.new_pass);
                                crate::ai_security::SecretString::zeroize_string(
                                    &mut self.ask.vault_ui.confirm_pass,
                                );
                                for id in [
                                    "vault_current_pass",
                                    "vault_new_pass",
                                    "vault_confirm_pass",
                                ] {
                                    clear_text_edit_undoer(ui.ctx(), id);
                                }
                                let (tx, rx) = channel();
                                let wake = ui.ctx().clone();
                                self.ask.vault_ui.op_rx = Some(rx);
                                std::thread::spawn(move || {
                                    let res =
                                        crate::ai_security::set_vault_passphrase(&next, Some(&cur))
                                            .map(|()| VaultOpDone::PassphraseSet);
                                    crate::ai_security::SecretString::zeroize_string(&mut cur);
                                    crate::ai_security::SecretString::zeroize_string(&mut next);
                                    let _ = tx.send(res);
                                    wake.request_repaint();
                                });
                            }
                            let can_remove = !busy && !self.ask.vault_ui.current_pass.is_empty();
                            if ui
                                .add_enabled(
                                    can_remove,
                                    egui::Button::new(t!("Remove master passphrase")),
                                )
                                .clicked()
                            {
                                let mut cur = std::mem::take(&mut self.ask.vault_ui.current_pass);
                                crate::ai_security::SecretString::zeroize_string(
                                    &mut self.ask.vault_ui.new_pass,
                                );
                                crate::ai_security::SecretString::zeroize_string(
                                    &mut self.ask.vault_ui.confirm_pass,
                                );
                                for id in [
                                    "vault_current_pass",
                                    "vault_new_pass",
                                    "vault_confirm_pass",
                                ] {
                                    clear_text_edit_undoer(ui.ctx(), id);
                                }
                                let (tx, rx) = channel();
                                let wake = ui.ctx().clone();
                                self.ask.vault_ui.op_rx = Some(rx);
                                std::thread::spawn(move || {
                                    let res =
                                        crate::ai_security::remove_vault_passphrase(Some(&cur))
                                            .map(|()| VaultOpDone::PassphraseRemoved);
                                    crate::ai_security::SecretString::zeroize_string(&mut cur);
                                    let _ = tx.send(res);
                                    wake.request_repaint();
                                });
                            }
                        });
                    }
                } else {
                    ui.label(
                        RichText::new(t!(
                            "Optional: add a master passphrase (PBKDF2-HMAC-SHA256 210k + AES-256-GCM) on top of DPAPI so other processes under your Windows account cannot read saved keys."
                        ))
                        .size(size::SM)
                        .color(p.weak),
                    );
                    secret_input_row(
                        ui,
                        "vault_new_pass",
                        t!("New passphrase (min 8 chars)"),
                        &mut self.ask.vault_ui.new_pass,
                        &mut self.ask.vault_ui.new_revealed,
                        &mut self.ask.vault_ui.new_revealed_until,
                    );
                    secret_input_row(
                        ui,
                        "vault_confirm_pass",
                        t!("Confirm new passphrase"),
                        &mut self.ask.vault_ui.confirm_pass,
                        &mut self.ask.vault_ui.confirm_revealed,
                        &mut self.ask.vault_ui.confirm_revealed_until,
                    );
                    let can_set = !busy
                        && self.ask.vault_ui.new_pass.chars().count()
                            >= crate::secret_vault::MIN_VAULT_PASSPHRASE_LEN
                        && self.ask.vault_ui.new_pass == self.ask.vault_ui.confirm_pass;
                    if ui
                        .add_enabled(can_set, egui::Button::new(t!("Set master passphrase")))
                        .clicked()
                    {
                        let mut next = std::mem::take(&mut self.ask.vault_ui.new_pass);
                        crate::ai_security::SecretString::zeroize_string(
                            &mut self.ask.vault_ui.confirm_pass,
                        );
                        clear_text_edit_undoer(ui.ctx(), "vault_new_pass");
                        clear_text_edit_undoer(ui.ctx(), "vault_confirm_pass");
                        let (tx, rx) = channel();
                        let wake = ui.ctx().clone();
                        self.ask.vault_ui.op_rx = Some(rx);
                        std::thread::spawn(move || {
                            let res = crate::ai_security::set_vault_passphrase(&next, None)
                                .map(|()| VaultOpDone::PassphraseSet);
                            crate::ai_security::SecretString::zeroize_string(&mut next);
                            let _ = tx.send(res);
                            wake.request_repaint();
                        });
                    }
                }
                if busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(t!("Deriving vault key…")).size(size::SM).color(p.weak));
                    });
                }
                save_feedback_label(ui, &self.ask.vault_ui.status_note);
            });
    }
}

static RAM_SEAL_HEALTH: std::sync::OnceLock<(bool, bool)> = std::sync::OnceLock::new();

/// Renders inline save/validation feedback right beneath the API key Save row.
fn save_feedback_label(ui: &mut egui::Ui, feedback: &Option<(String, bool)>) {
    if let Some((note, is_err)) = feedback {
        let p = pal(ui);
        ui.label(RichText::new(note.as_str()).size(12.0).color(if *is_err {
            p.bad
        } else {
            p.good
        }));
    }
}

/// Settings → AI assistant: the connection-security switches shared by the key-based backends.
fn api_connection_security(ui: &mut egui::Ui) {
    filter_heading(ui, t!("Connection security"));
    let mut revocation = crate::ai_security::strict_revocation();
    if ui
        .tick(
            &mut revocation,
            t!("Check the certificate's revocation status (OCSP/CRL)"),
        )
        .on_hover_text(t!(
            "Refuses a certificate that has been revoked, and one whose revocation status cannot be checked."
        ))
        .changed()
    {
        crate::ai_security::set_strict_revocation(revocation);
    }
    let mut bypass = crate::ai_security::bypass_proxy();
    if ui
        .tick(
            &mut bypass,
            t!("Direct TLS connection (bypass the Windows proxy)"),
        )
        .on_hover_text(t!(
            "Connects straight to api.anthropic.com, generativelanguage.googleapis.com or api.commandcode.ai instead of through the system proxy. Turn it on when you do not trust what sits between this PC and the internet."
        ))
        .changed()
    {
        crate::ai_security::set_bypass_proxy(bypass);
    }
}

/// Settings → AI assistant: the session token ceiling shared by the key-based backends.
fn spending_guard(ui: &mut egui::Ui) {
    filter_heading(ui, t!("Spending guard"));
    let cap = crate::ai_security::session_token_cap();
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(t!("Session token cap:"))
                .size(12.5)
                .color(pal(ui).weak),
        );
        for (value, label) in crate::ai_security::TOKEN_CAP_CHOICES {
            let on = cap == value;
            let text = if value == 0 {
                t!("Off").to_string()
            } else {
                label.to_string()
            };
            if ui.selectable_label(on, text).clicked() {
                crate::ai_security::set_session_token_cap(value);
            }
        }
    });
    ui.label(
        RichText::new(t!(
            "Stops a runaway reply or tool loop before it drains the key's balance. Raising it, or starting a new conversation, resets the count."
        ))
        .size(11.5)
        .color(pal(ui).weak),
    );
}

/// The maintenance action both AI backends share in Settings → AI assistant. Returns whether the
/// user asked for a reset; `report_session_db_reset` then runs it and reports the result.
fn opencode_session_db_action(ui: &mut egui::Ui, busy: bool) -> bool {
    let p = pal(ui);
    filter_heading(ui, t!("Maintenance"));
    let mut reset = false;
    ui.horizontal(|ui| {
        if ui
            .add_enabled(!busy, egui::Button::new(t!("🧹 Reset OpenCode session DB")))
            .on_hover_text(t!(
                "UmaYu keeps its own OpenCode session database, separate from any OpenCode you use elsewhere. Resetting it clears this chat's history on OpenCode's side and fixes a database error after an OpenCode upgrade."
            ))
            .clicked()
        {
            reset = true;
        }
        if busy {
            ui.label(
                RichText::new(t!("A question is being answered."))
                    .size(11.5)
                    .color(p.weak),
            );
        }
    });
    ui.label(
        RichText::new(t!(
            "Only UmaYu's own database is cleared; an OpenCode installed elsewhere on this PC keeps its own."
        ))
        .size(11.5)
        .color(p.weak),
    );
    reset
}

/// Reset UmaYu's own OpenCode session database on a background thread and show the result in the
/// status line once it lands.
fn report_session_db_reset(s: &mut AskState, ctx: &egui::Context) {
    s.oc.session = None;
    if s.oc.reset_rx.is_some() {
        return;
    }
    let wake = ctx.clone();
    s.oc.reset_rx = Some(reset_session_db_async(move || wake.request_repaint()));
    s.status = Some((
        t!("Resetting OpenCode's session database…").to_string(),
        false,
    ));
}

/// The in-app Ollama guide: install it, pull a model, point UmaYu at it, and the usual snags.
fn ollama_guide(ui: &mut egui::Ui) {
    let p = pal(ui);
    ui.label(
        RichText::new(t!(
            "Ollama is a free, open-source app that runs AI models on your own PC. Once its server is running, UmaYu can use those models offline."
        ))
        .size(12.0)
        .color(p.weak),
    );
    ui.add_space(6.0);
    ui.label(semibold(t!("1. Install Ollama"), 13.0));
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(t!("Download the Windows installer from"))
                .size(12.0)
                .color(p.weak),
        );
        crate::ui_util::web_link(ui, "ollama.com/download", "https://ollama.com/download");
    });
    ui.label(semibold(t!("2. Pull a model"), 13.0));
    crate::settings_page::command_line(ui, "ollama pull qwen3:8b");
    ui.label(
        RichText::new(t!(
            "The Windows app starts the server itself; ollama serve starts it by hand. To give the models a bigger window, set this before starting it:"
        ))
        .size(12.0)
        .color(p.weak),
    );
    crate::settings_page::command_line(ui, "$env:OLLAMA_CONTEXT_LENGTH=\"32768\"");
    ui.label(semibold(t!("3. Point UmaYu at it"), 13.0));
    ui.label(
        RichText::new(t!(
            "Keep the server URL above, click Test & Refresh models, pick a model, then ask on the Ask tab."
        ))
        .size(12.0)
        .color(p.weak),
    );
    ui.label(semibold(t!("Models by graphics-card memory"), 13.0));
    for (vram, models) in OLLAMA_GUIDE_MODELS {
        ui.label(
            RichText::new(format!("{vram}: {models}"))
                .size(12.0)
                .color(p.weak),
        );
    }
    ui.label(
        RichText::new(t!(
            "The model must support tool calling. Smaller models are weaker than Claude and get fine numbers wrong."
        ))
        .size(11.5)
        .color(p.weak),
    );
    ui.label(semibold(t!("If something goes wrong"), 13.0));
    for line in [
        "Cannot reach Ollama: start it (ollama serve) and check the URL above.",
        "No models listed: pull one with ollama pull, then Test again.",
        "Answers without your data: pick a larger model that supports tool calling.",
        "Very slow: use a smaller model or a smaller context window.",
        "A database error after an OpenCode upgrade: click Reset OpenCode session DB above. UmaYu keeps its own session database, so the OpenCode you use elsewhere is unaffected.",
    ] {
        ui.label(
            RichText::new(format!("• {}", t!(line)))
                .size(12.0)
                .color(p.weak),
        );
    }
}

/// The width left to the right edge of what's visible, at most `max`: a vertical scroll area lets
/// one wide line widen everything, and the rest would then run under the side panel.
fn visible(ui: &egui::Ui, max: f32) -> f32 {
    (ui.clip_rect().right() - ui.cursor().min.x - 14.0).clamp(160.0, max)
}

/// Localized copy and available actions for a watchdog notice, shared by the Classic and Beta UIs.
pub(crate) struct NoticeView {
    pub title: String,
    pub lines: Vec<String>,
    pub show_retry: bool,
    pub show_continue: bool,
    pub show_verify: bool,
}

pub(crate) fn notice_view(notice: &WatchNotice) -> NoticeView {
    let mut lines: Vec<String> = Vec::new();
    let mut show_retry = false;
    let mut show_continue = false;
    let mut show_verify = false;
    let title = match notice {
        WatchNotice::Slow { seconds } => {
            lines.push(t!("Race simulations and approval cards pause this timer.").to_string());
            tf!("⌛ Still waiting after {}s — no response yet.", seconds)
        }
        WatchNotice::HardStall {
            seconds,
            auto_retrying,
        } => {
            if *auto_retrying {
                tf!(
                    "⏱ No response for {}s: the request was cancelled and retried once automatically.",
                    seconds
                )
            } else {
                show_retry = true;
                tf!(
                    "⏱ No response for {}s: the request was cancelled. Partial output is kept.",
                    seconds
                )
            }
        }
        WatchNotice::LoopStopped { kind } => {
            show_retry = true;
            show_continue = true;
            let what = match kind {
                LoopKind::RepeatedSentence => t!("sentences"),
                LoopKind::RepeatedLine => t!("lines"),
                LoopKind::CyclicNgram => t!("a repeating pattern"),
            };
            tf!(
                "🔁 The answer started repeating {}; it was stopped and trimmed.",
                what
            )
        }
        WatchNotice::ToolLoopBlocked {
            tool,
            repeats,
            reason,
        } => match reason {
            ToolLoopReason::IdenticalCall => tf!(
                "🔁 Blocked an identical repeated '{}' tool call ({} times). The assistant was told to use the result it already has.",
                tool,
                repeats
            ),
            ToolLoopReason::ConsecutiveErrors => tf!(
                "🔁 Blocked a repeatedly failing '{}' tool call ({} failures in a row). The assistant was told to use the error and try another approach.",
                tool,
                repeats
            ),
        },
        WatchNotice::ToolLoopStopped {
            tool,
            repeats,
            reason,
        } => {
            show_retry = true;
            match reason {
                ToolLoopReason::IdenticalCall => tf!(
                    "🛑 Stopped after repeated identical '{}' tool calls ({} times).",
                    tool,
                    repeats
                ),
                ToolLoopReason::ConsecutiveErrors => tf!(
                    "🛑 Stopped after repeated failing '{}' tool calls ({} failures in a row).",
                    tool,
                    repeats
                ),
            }
        }
        WatchNotice::GroundingWarning { issues } => {
            show_verify = true;
            for issue in issues {
                lines.push(match issue {
                    GroundingIssue::UnverifiedSimulationClaim => t!(
                        "• It claims a simulation result, but no simulation tool ran in this question."
                    )
                    .to_string(),
                    GroundingIssue::UnknownIds(ids) => tf!(
                        "• It cites IDs that are not in the game data: {}",
                        ids.iter()
                            .map(u32::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    GroundingIssue::TruncatedReply => {
                        t!("• It was cut off by the length limit.").to_string()
                    }
                    GroundingIssue::EmptyAfterTools => {
                        t!("• It ended without an answer after using tools.").to_string()
                    }
                });
            }
            t!("🔎 Check this answer with tools:").to_string()
        }
        WatchNotice::ApiError { message } => {
            show_retry = true;
            lines.push(message.clone());
            t!("⚠ Request failed:").to_string()
        }
    };
    NoticeView {
        title,
        lines,
        show_retry,
        show_continue,
        show_verify,
    }
}

/// Maximum number of contextual follow-up suggestions shown beneath the latest reply.
pub(crate) const FOLLOWUP_MAX_COUNT: usize = 3;
const FOLLOWUP_MAX_CHARS: usize = 140;
const FOLLOWUP_USER_EXCERPT_CHARS: usize = 400;
const FOLLOWUP_ANSWER_EXCERPT_CHARS: usize = 1200;
const FOLLOWUP_MAX_TOKENS: u32 = 256;
const FOLLOWUP_TIMEOUT_SECS: u64 = 20;

/// Instruction directing the model to include (or omit) the trailing ```` ```followups ```` block.
pub(crate) fn followups_prompt_directive(lang: crate::lang::Lang, enabled: bool) -> String {
    if !enabled {
        return "Do not append a ```followups``` block to your answer.".to_string();
    }
    let lang_name = response_language_label(lang);
    format!(
        "At the very end of your final user-facing answer (never on intermediate tool-calling turns), append a fenced ```followups block containing a JSON array of exactly {FOLLOWUP_MAX_COUNT} short, specific follow-up prompts in {lang_name} (<= 120 characters each), directly building on the last question, answer and tool outputs: [\"...\", \"...\", \"...\"]."
    )
}

fn followup_fence_open(line: &str) -> Option<(usize, String)> {
    let trimmed = line.trim_start();
    let ticks = trimmed.bytes().take_while(|b| *b == b'`').count();
    if ticks < 3 {
        return None;
    }
    let info = trimmed[ticks..].trim();
    if info.contains('`') {
        return None;
    }
    let lang = info
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    Some((ticks, lang))
}

fn followup_fence_close(line: &str, ticks: usize) -> bool {
    let trimmed = line.trim_start();
    let n = trimmed.bytes().take_while(|b| *b == b'`').count();
    n >= ticks && trimmed[n..].trim().is_empty()
}

/// Remove every ```` ```followups ```` block from an assistant message while respecting unrelated
/// code fences, and parse up to 3 suggestions from the last one found.
pub(crate) fn extract_followups(text: &str) -> (String, Vec<String>) {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut kept: Vec<&str> = Vec::with_capacity(lines.len());
    let mut last_body: Option<String> = None;
    let mut open_fence: Option<usize> = None;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        if let Some(ticks) = open_fence {
            if followup_fence_close(line, ticks) {
                open_fence = None;
            }
            kept.push(lines[i]);
            i += 1;
            continue;
        }
        if let Some((ticks, lang)) = followup_fence_open(line) {
            if lang == "followups" {
                let mut j = i + 1;
                let mut closed = false;
                while j < lines.len() {
                    if followup_fence_close(lines[j].trim_end_matches('\r'), ticks) {
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                last_body = Some(lines[i + 1..j].join("\n"));
                while kept
                    .last()
                    .is_some_and(|prev| prev.trim().is_empty())
                    && kept.len() >= 2
                    && kept[kept.len() - 2].trim().is_empty()
                {
                    kept.pop();
                }
                i = if closed { j + 1 } else { lines.len() };
                while i < lines.len()
                    && kept.last().is_some_and(|prev| prev.trim().is_empty())
                    && lines[i].trim().is_empty()
                {
                    i += 1;
                }
                continue;
            }
            open_fence = Some(ticks);
        }
        kept.push(lines[i]);
        i += 1;
    }
    let cleaned = kept.join("\n").trim_end().to_string();
    let suggestions = last_body
        .map(|body| parse_followups_body(&body))
        .unwrap_or_default();
    (cleaned, suggestions)
}

fn parse_followups_body(body: &str) -> Vec<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(items) = serde_json::from_str::<Vec<String>>(trimmed) {
        return collect_followups(items);
    }
    if let Ok(obj) = crate::inheritance::extract_json_object(trimmed) {
        for key in ["suggestions", "followups"] {
            if let Some(arr) = obj.get(key).and_then(Value::as_array) {
                let items: Vec<String> = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let parsed = collect_followups(items);
                if !parsed.is_empty() {
                    return parsed;
                }
            }
        }
    }
    if let (Some(start), Some(end)) = (trimmed.find('['), trimmed.rfind(']'))
        && start < end
        && let Ok(items) = serde_json::from_str::<Vec<String>>(&trimmed[start..=end])
    {
        return collect_followups(items);
    }
    let lines = trimmed.lines().filter_map(|line| {
        let mut s = line.trim();
        for prefix in ["- ", "* ", "• ", "↳ "] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim();
                break;
            }
        }
        if let Some(pos) = s.find(['.', ')'])
            && pos > 0
            && pos <= 2
            && s[..pos].bytes().all(|b| b.is_ascii_digit())
        {
            s = s[pos + 1..].trim();
        }
        let s = s.trim_end_matches(',').trim();
        (!s.is_empty()).then(|| s.to_string())
    });
    collect_followups(lines)
}

fn collect_followups(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in items {
        if let Some(clean) = normalize_followup_item(&raw) {
            push_unique_followup(&mut out, clean);
        }
        if out.len() >= FOLLOWUP_MAX_COUNT {
            break;
        }
    }
    out
}

fn normalize_followup_item(raw: &str) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut s = collapsed.as_str();
    loop {
        let stripped = s
            .strip_prefix('"')
            .and_then(|inner| inner.strip_suffix('"'))
            .or_else(|| {
                s.strip_prefix('\'')
                    .and_then(|inner| inner.strip_suffix('\''))
            })
            .or_else(|| {
                s.strip_prefix('“')
                    .and_then(|inner| inner.strip_suffix('”'))
            });
        match stripped {
            Some(inner) => s = inner.trim(),
            None => break,
        }
    }
    let s = s.trim_matches('`').trim();
    if s.is_empty() || s == "[" || s == "]" || s == "{" || s == "}" {
        return None;
    }
    Some(truncate_chars_clean(s, FOLLOWUP_MAX_CHARS))
}

fn push_unique_followup(out: &mut Vec<String>, candidate: String) {
    if out.len() >= FOLLOWUP_MAX_COUNT {
        return;
    }
    let key = candidate.to_lowercase();
    if !out.iter().any(|existing| existing.to_lowercase() == key) {
        out.push(candidate);
    }
}

fn merge_followups(
    primary: Vec<String>,
    secondary: Vec<String>,
    fallback: Vec<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    for group in [primary, secondary, fallback] {
        for item in group {
            if let Some(clean) = normalize_followup_item(&item) {
                push_unique_followup(&mut out, clean);
            }
            if out.len() >= FOLLOWUP_MAX_COUNT {
                return out;
            }
        }
    }
    out
}

fn truncate_chars_clean(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = text.chars().take(keep).collect();
    if let Some(pos) = prefix.rfind(char::is_whitespace)
        && pos > prefix.len() / 2
    {
        return format!("{}…", prefix[..pos].trim_end());
    }
    format!("{}…", prefix.trim_end())
}

fn contains_term_ci(haystack_lower: &str, needle: &str) -> bool {
    let needle_lower = needle.trim().to_lowercase();
    if needle_lower.chars().count() < 4 {
        return false;
    }
    let mut start = 0;
    while let Some(rel) = haystack_lower[start..].find(&needle_lower) {
        let abs = start + rel;
        let end = abs + needle_lower.len();
        let left_ok = haystack_lower[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = haystack_lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        start = abs + needle_lower.chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn matched_kb_entities(
    user_prompt: &str,
    assistant_text: &str,
    kb: &crate::knowledge::Knowledge,
) -> (Option<String>, Option<String>, Option<String>) {
    let haystack = format!("{user_prompt}\n{assistant_text}").to_lowercase();
    let cm = kb
        .umalator_presets
        .iter()
        .map(|preset| preset.name.as_str())
        .filter(|name| contains_term_ci(&haystack, name))
        .max_by_key(|name| name.len())
        .map(str::to_string);
    let uma = kb
        .umas
        .values()
        .map(|u| u.name.as_str())
        .filter(|name| contains_term_ci(&haystack, name))
        .max_by_key(|name| name.len())
        .map(str::to_string);
    let card = kb
        .cards
        .values()
        .filter_map(|c| {
            let full = format!("{} [{}]", c.uma, c.title);
            if contains_term_ci(&haystack, &c.title) && c.title.len() >= 5 {
                Some(full)
            } else if uma.as_deref() != Some(c.uma.as_str()) && contains_term_ci(&haystack, &c.uma)
            {
                Some(c.uma.clone())
            } else {
                None
            }
        })
        .max_by_key(|name| name.len());
    (uma, card, cm)
}

/// Deterministic context-aware fallback yielding 3 distinct localized prompts grounded in the last
/// turn's entities and invoked tools.
pub(crate) fn deterministic_followups(
    user_prompt: &str,
    assistant_text: &str,
    tool_labels: &[String],
    kb: &crate::knowledge::Knowledge,
    lang: crate::lang::Lang,
) -> Vec<String> {
    let (uma, card, cm) = matched_kb_entities(user_prompt, assistant_text, kb);
    let tools_lower = tool_labels.join(" ").to_lowercase();
    let mut pool = Vec::new();
    let tr = |s: &str| crate::lang::tr_in(lang, s).to_string();
    let tf_one = |tpl: &str, val: &str| crate::lang::fill_in(lang, tpl, &[&val]);

    if let Some(name) = &cm {
        pool.push(tf_one("Show the best style ranking and decks for {}.", name));
        pool.push(tf_one(
            "Check the stamina requirement and key accel skills for {}.",
            name,
        ));
        pool.push(tf_one("Which of my owned umas fits {} best?", name));
    }
    if let Some(name) = &uma {
        pool.push(tf_one(
            "Suggest the best support card deck I own for {}.",
            name,
        ));
        pool.push(tf_one(
            "Run a quick simulation to compare builds for {}.",
            name,
        ));
        pool.push(tf_one(
            "Which skills and sparks should I prioritize for {}?",
            name,
        ));
    }
    if let Some(name) = &card {
        pool.push(tf_one("Compare {} with another strong card I own.", name));
        pool.push(tf_one(
            "Which Umamusume use {} best in the current scenario?",
            name,
        ));
        pool.push(tf_one(
            "Check {}'s key effects at my owned LB and level.",
            name,
        ));
    }
    if tools_lower.contains("deck") || tools_lower.contains("card set") {
        pool.push(tr("Verify these recommendations with a race simulation."));
        pool.push(tr("Compare these decks with my owned LB/level effects."));
    }
    if tools_lower.contains("skill") || tools_lower.contains("simulat") || tools_lower.contains("race")
    {
        pool.push(tr("Check stamina safety and possible skill swaps."));
        pool.push(tr(
            "Turn this recommendation into a saved career plan draft.",
        ));
    }
    if tools_lower.contains("plan") {
        pool.push(tr(
            "List the highest-value skills and SP priorities for this build.",
        ));
        pool.push(tr("Check what would improve this build most next."));
    }
    for generic in [
        "Compare the top 2 alternatives and explain the trade-offs.",
        "Verify these recommendations with a race simulation.",
        "Which owned cards or umas should I prioritize next?",
        "List the highest-value skills and SP priorities for this build.",
    ] {
        pool.push(tr(generic));
    }
    collect_followups(pool)
}

/// Shared clickable strip showing 3 contextual follow-up suggestions below the latest reply.
#[allow(clippy::too_many_arguments)]
pub(crate) fn followups_strip_ui(
    ui: &mut egui::Ui,
    p: &crate::theme::Palette,
    followups: &[String],
    loading: bool,
    left_indent: f32,
    max_w: f32,
    beta_style: bool,
    actions: &mut Vec<ChatAction>,
) {
    ui.add_space(6.0);
    ui.horizontal_top(|ui| {
        ui.add_space(left_indent);
        ui.vertical(|ui| {
            ui.set_max_width(max_w);
            ui.label(
                RichText::new(tf!("✨ {}", t!("Suggested next")))
                    .size(size::XS)
                    .color(p.weak),
            );
            ui.add_space(4.0);
            if followups.is_empty() && loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(t!("Generating follow-up suggestions…"))
                            .size(size::SM)
                            .color(p.weak),
                    );
                });
                return;
            }
            let base_fill = if beta_style {
                Color32::from_rgba_unmultiplied(p.surface.r(), p.surface.g(), p.surface.b(), 210)
            } else {
                p.surface
            };
            let hover_fill = p.accent.gamma_multiply(0.10);
            let btn_w = max_w.max(120.0);
            for (idx, suggestion) in followups.iter().take(FOLLOWUP_MAX_COUNT).enumerate() {
                let id = ui
                    .scope_id()
                    .with(("ask_followup", idx, suggestion.as_str()));
                let hovered = ui.ctx().read_response(id).is_some_and(|r| r.hovered());
                let fill = if hovered { hover_fill } else { base_fill };
                let stroke = if hovered {
                    Stroke::new(1.0, p.accent)
                } else {
                    Stroke::new(1.0, p.border)
                };
                let label = format!("↳ {suggestion}");
                let btn = egui::Button::new(RichText::new(label).size(13.0).color(p.text))
                    .wrap()
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(CornerRadius::same(12))
                    .min_size(vec2(btn_w, 32.0));
                let mut resp = ui.add(btn);
                let _ = ui.interact(resp.rect, id, egui::Sense::hover());
                if resp.hovered() {
                    resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    actions.push(ChatAction::Ask(suggestion.clone()));
                }
                ui.add_space(4.0);
            }
        });
    });
}

/// Compact clickable citation strip rendered beneath Ask replies (Beta & Classic UIs).
pub(crate) fn sources_strip_ui(
    ui: &mut egui::Ui,
    p: &crate::theme::Palette,
    sources: &[crate::ai_search::WebSource],
    indent: f32,
) {
    if sources.is_empty() {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        ui.add_space(indent);
        ui.label(
            RichText::new(format!("🌐 {}:", t!("Sources")))
                .size(size::XS)
                .strong()
                .color(p.weak),
        );
        for src in sources {
            if !crate::ai_search::is_safe_http_url(&src.url) {
                continue;
            }
            let title = if src.title.chars().count() > 36 {
                let short: String = src.title.chars().take(35).collect();
                format!("{short}…")
            } else {
                src.title.clone()
            };
            let btn = egui::Button::new(RichText::new(title).size(size::XS).color(p.accent))
                .fill(p.raised)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(10))
                .min_size(vec2(0.0, 20.0));
            if ui
                .add(btn)
                .on_hover_text(format!("{}\n{}", src.title, src.url))
                .clicked()
            {
                ui.ctx().open_url(egui::OpenUrl::new_tab(&src.url));
            }
        }
    });
}

/// Shared collapsible thought-process accordion used by both Beta and Classic Ask UIs.
///
/// Returns `true` when the user clicked the header to toggle expansion.
#[allow(clippy::too_many_arguments)]
pub(crate) fn thinking_accordion_ui(
    ui: &mut egui::Ui,
    p: &crate::theme::Palette,
    id: &str,
    text: &str,
    simulated: bool,
    streaming: bool,
    expanded: bool,
    indent: f32,
    max_w: f32,
) -> bool {
    let mut toggled = false;
    let arrow = if expanded { "⌃" } else { "⌄" };
    let header_text = if streaming {
        if simulated {
            tf!("💭 {} {}", t!("Reasoning (Simulated)…"), arrow)
        } else {
            tf!("💭 {} {}", t!("Thinking…"), arrow)
        }
    } else if simulated {
        tf!("💭 {} {}", t!("Thought process · Simulated"), arrow)
    } else {
        tf!("💭 {} {}", t!("Thought process"), arrow)
    };
    let header_color = if streaming {
        crate::ui_util::readable(ui, p.accent)
    } else {
        p.weak
    };
    ui.horizontal_top(|ui| {
        ui.add_space(indent);
        ui.vertical(|ui| {
            ui.set_max_width(max_w);
            ui.horizontal(|ui| {
                let btn = egui::Button::new(
                    RichText::new(header_text)
                        .size(size::SM)
                        .color(header_color),
                )
                .fill(p.surface.gamma_multiply(0.82))
                .stroke(Stroke::new(
                    1.0,
                    if streaming {
                        p.accent.gamma_multiply(0.45)
                    } else {
                        p.border
                    },
                ))
                .corner_radius(CornerRadius::same(10))
                .min_size(vec2(0.0, 24.0));
                let mut resp = ui.add(btn);
                if resp.hovered() {
                    resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                }
                if resp
                    .on_hover_text(if expanded {
                        t!("Collapse thought process")
                    } else {
                        t!("Expand thought process")
                    })
                    .clicked()
                {
                    toggled = true;
                }
                if crate::ui_util::id_tag(ui, p, id, None, t!("Copy message ID")) {
                    let short = crate::ask_history::short_id(id);
                    crate::ui_util::toast(
                        ui.ctx(),
                        tf!("Copied message ID: {}", short),
                        crate::ui_util::ToastKind::Success,
                    );
                }
            });
            if expanded {
                ui.add_space(4.0);
                egui::Frame::new()
                    .fill(p.raised)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_max_width((max_w - 24.0).max(160.0));
                        let body = text.trim();
                        if body.is_empty() && streaming {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(t!("Deliberating…"))
                                        .size(size::SM)
                                        .italics()
                                        .color(p.weak),
                                );
                            });
                        } else {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(body).size(size::SM).color(p.weak),
                                )
                                .wrap(),
                            );
                        }
                    });
            }
        });
    });
    toggled
}

fn watch_notice_ui(
    ui: &mut egui::Ui,
    notice: &WatchNotice,
    id: &str,
    actions: &mut Vec<ChatAction>,
    enabled: bool,
) {
    let p = pal(ui);
    let view = notice_view(notice);
    let title = &view.title;
    let lines = &view.lines;
    let show_retry = view.show_retry;
    let show_continue = view.show_continue;
    let show_verify = view.show_verify;
    let tone = match notice {
        WatchNotice::Slow { .. }
        | WatchNotice::LoopStopped { .. }
        | WatchNotice::ToolLoopBlocked { .. } => p.accent,
        WatchNotice::ApiError { .. } => p.bad,
        _ => p.warn,
    };
    ui.horizontal_top(|ui| {
        ui.add_space(30.0);
        egui::Frame::new()
            .fill(tone.gamma_multiply(0.08))
            .stroke(Stroke::new(1.0, tone.gamma_multiply(0.5)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(visible(ui, 740.0));
                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(egui::Label::new(RichText::new(title).size(size::BODY)).wrap());
                        if crate::ui_util::id_tag(ui, &p, id, None, t!("Copy message ID")) {
                            let short = crate::ask_history::short_id(id);
                            crate::ui_util::toast(
                                ui.ctx(),
                                tf!("Copied message ID: {}", short),
                                crate::ui_util::ToastKind::Success,
                            );
                        }
                    });
                    for line in lines {
                        ui.add(
                            egui::Label::new(RichText::new(line).size(size::SM).color(p.weak))
                                .wrap(),
                        );
                    }
                    if show_retry || show_continue || show_verify {
                        ui.horizontal_wrapped(|ui| {
                            if show_retry
                                && ui
                                    .add_enabled(enabled, egui::Button::new(t!("↻ Retry")))
                                    .clicked()
                            {
                                actions.push(ChatAction::Notice(NoticeAction::Retry));
                            }
                            if show_continue
                                && ui
                                    .add_enabled(
                                        enabled,
                                        egui::Button::new(t!("▶ Continue cleanly")),
                                    )
                                    .clicked()
                            {
                                actions.push(ChatAction::Notice(NoticeAction::ContinueCleanly));
                            }
                            if show_verify
                                && ui
                                    .add_enabled(
                                        enabled,
                                        egui::Button::new(t!("🔍 Verify with tools")),
                                    )
                                    .clicked()
                            {
                                actions.push(ChatAction::Notice(NoticeAction::Verify));
                            }
                        });
                    }
                });
            });
    });
}

/// Actions offered by an inline watchdog notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeAction {
    Retry,
    ContinueCleanly,
    Verify,
}

/// A click in the chat, carried out after drawing.
pub(crate) enum ChatAction {
    Ask(String),
    Open(OpenAt),
    Undo(usize),
    Answer(usize, bool),
    Notice(NoticeAction),
    ApplyDeckSet(crate::agent::DeckSetVisual),
}

/// A short lifecycle label for a Google model row in Settings.
fn lifecycle_tag(lifecycle: crate::ask_gemini::ModelLifecycle) -> String {
    use crate::ask_gemini::ModelLifecycle;
    match lifecycle {
        ModelLifecycle::Active => t!("Active").to_string(),
        ModelLifecycle::Preview => t!("Preview").to_string(),
        ModelLifecycle::Deprecated { replacement, .. } => tf!("Deprecated → {}", replacement),
        ModelLifecycle::Retired { .. } => t!("Retired").to_string(),
        ModelLifecycle::Specialized { capability } => tf!("Specialized · {}", t!(capability)),
    }
}

/// The Settings directory status-chip index for a lifecycle (`0` is "All").
fn lifecycle_index(lifecycle: crate::ask_gemini::ModelLifecycle) -> usize {
    use crate::ask_gemini::ModelLifecycle;
    match lifecycle {
        ModelLifecycle::Active => 1,
        ModelLifecycle::Preview => 2,
        ModelLifecycle::Deprecated { .. } => 3,
        ModelLifecycle::Retired { .. } => 4,
        ModelLifecycle::Specialized { .. } => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A streamed answer with a progress note, text and a tool call builds the same message the
    /// non-streaming API returns; bad tool input is caught.
    #[test]
    fn sse_events_build_the_message() {
        let events = [
            json!({"type": "message_start", "message": {"model": "claude-opus-5-5", "usage": {"input_tokens": 10, "cache_read_input_tokens": 500}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Checking the schedule."}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Let me "}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "look."}}),
            json!({"type": "content_block_stop", "index": 1}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "find_umas", "input": {}}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"distance\": "}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "\"Long\"}"}}),
            json!({"type": "content_block_stop", "index": 2}),
            json!({"type": "content_block_start", "index": 3, "content_block": {"type": "tool_use", "id": "toolu_2", "name": "get_uma", "input": {}}}),
            json!({"type": "content_block_delta", "index": 3, "delta": {"type": "input_json_delta", "partial_json": "{\"query\": \"Oguri"}}),
            json!({"type": "content_block_stop", "index": 3}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 42}}),
            json!({"type": "message_stop"}),
        ];
        let mut acc = Acc::default();
        let mut text = String::new();
        let mut notes = String::new();
        for e in &events {
            for ev in acc.apply(e) {
                match ev {
                    StreamEvent::Text(_, t) => text += &t,
                    StreamEvent::Note(_, t) => notes += &t,
                    _ => {}
                }
            }
        }
        assert_eq!(
            (text.as_str(), notes.as_str()),
            ("Let me look.", "Checking the schedule.")
        );
        let m = acc.finish().unwrap();
        let c = m["content"].as_array().unwrap();
        assert_eq!(c.len(), 4);
        assert_eq!(
            c[0],
            json!({"type": "thinking", "thinking": "Checking the schedule.", "signature": "sig"})
        );
        assert_eq!(c[1]["text"], "Let me look.");
        assert_eq!(c[2]["input"], json!({"distance": "Long"}));
        assert_eq!(
            c[3]["input"],
            json!({}),
            "an unparseable input is echoed as an empty object"
        );
        assert_eq!(m["invalid_inputs"]["toolu_2"], "{\"query\": \"Oguri");
        assert_eq!(
            (
                m["stop_reason"].as_str(),
                m["usage"]["output_tokens"].as_u64(),
                m["usage"]["cache_read_input_tokens"].as_u64()
            ),
            (Some("tool_use"), Some(42), Some(500))
        );
        let mut err = Acc::default();
        err.apply(&json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}));
        assert!(err.finish().unwrap_err().contains("Overloaded"));
    }

    /// Every kind of chat line draws, in both modes and at both window sizes.
    #[test]
    fn chat_draws_every_card() {
        let ctx = egui::Context::default();
        let mut a = App::for_tests();
        a.tab = crate::Tab::Ask;
        a.ask.beta_ui = false;
        a.ask.backend = Backend::ClaudeApi;
        a.agent_snapshot("test");
        let meta = crate::ask_media::AttachmentMeta {
            name: "shot.png".into(),
            mime: "image/png".into(),
            bytes: 12_345,
            kind: crate::ask_media::MediaKind::Image,
        };
        a.ask.attachments.push(crate::ask_media::Attachment {
            id: 1,
            meta: meta.clone(),
            path: None,
            payload: crate::ask_media::AttachmentPayload::Path,
            thumbnail: None,
            texture: None,
        });
        let card = |visual: Visual| Card {
            summary: "A result line".into(),
            visual,
            open: vec![OpenAt::Plan, OpenAt::Race],
            undo: Some(0),
        };
        let tool = |label: &str, state: ToolState| {
            Turn::Tool(ToolTurn {
                icon: "🏁".into(),
                label: label.into(),
                state,
            })
        };
        let turns: Vec<TurnEntry> = vec![
            Turn::User {
                text: "Plan the next CM and simulate it.".into(),
                attachments: vec![meta],
            },
            Turn::Note("Checking the schedule, then the meta sheet.".into()),
            tool(
                "Recommended a deck",
                ToolState::Done(card(Visual::Deck {
                    cards: vec![30028, 30052],
                    friend: Some(30076),
                })),
            ),
            tool(
                "Raced two builds",
                ToolState::Done(card(Visual::Verdict {
                    line: "Uma 2 wins 99% of 1000 races, by 3.29 L on average".into(),
                    gaps: (0..200).map(|i| f64::from(i) / 40.0 - 1.0).collect(),
                })),
            ),
            tool(
                "Auto-picked skills",
                ToolState::Done(card(Visual::Skills(vec![200512, 200532]))),
            ),
            tool(
                "Tested what matters",
                ToolState::Done(card(Visual::Bars(vec![
                    ("+50 Power".into(), 0.22),
                    ("+50 Wit".into(), -0.05),
                ]))),
            ),
            tool(
                "Loaded the plan",
                ToolState::Failed(Card {
                    summary: "Enter target stats first.".into(),
                    ..Default::default()
                }),
            ),
            tool("Simulated the skills on offer", ToolState::Running),
            Turn::Notice(WatchNotice::Slow { seconds: 45 }),
            Turn::Notice(WatchNotice::HardStall {
                seconds: 120,
                auto_retrying: false,
            }),
            Turn::Notice(WatchNotice::LoopStopped {
                kind: LoopKind::CyclicNgram,
            }),
            Turn::Notice(WatchNotice::ToolLoopBlocked {
                tool: "run_compare".into(),
                repeats: 3,
                reason: ToolLoopReason::IdenticalCall,
            }),
            Turn::Notice(WatchNotice::ToolLoopStopped {
                tool: "run_compare".into(),
                repeats: 4,
                reason: ToolLoopReason::ConsecutiveErrors,
            }),
            Turn::Notice(WatchNotice::GroundingWarning {
                issues: vec![
                    GroundingIssue::UnverifiedSimulationClaim,
                    GroundingIssue::UnknownIds(vec![99999]),
                    GroundingIssue::TruncatedReply,
                    GroundingIssue::EmptyAfterTools,
                ],
            }),
            Turn::Notice(WatchNotice::ApiError {
                message: "API error 400: Invalid schema".into(),
            }),
            Turn::Assistant("**Done.** A table:\n\n| a | b |\n|---|---|\n| 1 | 2 |".into()),
            tool(
                "Saved the plan",
                ToolState::Asking("Save plan 'X' to a new file in plans/?".into(), None),
            ),
        ]
        .into_iter()
        .map(TurnEntry::from)
        .collect();
        a.ask.turns = turns;
        for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
            crate::theme::install(&ctx, mode);
            for size in [egui::vec2(1400.0, 900.0), egui::vec2(960.0, 600.0)] {
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                };
                let _ = crate::ui_util::test_frame(&ctx, input, |ui| a.frame(ui));
            }
        }
        assert!(a.approval_showing());
    }

    #[test]
    fn failed_cloud_turn_rollback_prevents_duplicate_user_stacking() {
        let mut state = AskState::placeholder();
        state.append_cloud_user_blocks(vec![json!({"type": "text", "text": "First try"})]);
        assert_eq!(state.messages.len(), 1);
        state.rollback_pending_user_message();
        assert!(state.messages.is_empty());

        // Rolling back an appended follow-up onto an existing user message trims only added blocks.
        state.messages.push(json!({
            "role": "user",
            "content": [{"type": "text", "text": "Kept"}]
        }));
        state.append_cloud_user_blocks(vec![
            json!({"type": "text", "text": "Retry q"}),
            json!({"type": "text", "text": "State note"}),
        ]);
        assert_eq!(state.messages[0]["content"].as_array().unwrap().len(), 3);
        state.rollback_pending_user_message();
        assert_eq!(state.messages.len(), 1);
        assert_eq!(state.messages[0]["content"].as_array().unwrap().len(), 1);
        assert_eq!(state.messages[0]["content"][0]["text"], "Kept");
    }

    /// A model turn with a Draft, a Long and a Write call: the Draft runs at once, the turn holds
    /// while the simulation runs, the Write waits for Approve, and then all three results go back
    /// together in order. Deny returns "The user declined".
    #[test]
    fn tool_rounds_hold_for_jobs_and_approvals() {
        let ctx = egui::Context::default();
        let (mut a, dir) = crate::onboarding::tests::scratch_app("agent-round");
        a.roster = crate::data::Roster::sample();
        a.ask.backend = Backend::ClaudeApi;
        let msg = json!({
            "content": [
                {"type": "tool_use", "id": "t1", "name": "new_plan", "input": {"goal": "Champions Meeting", "cm": "21", "trainee": "Oguri Cap [Starlight Beat]"}},
                {"type": "tool_use", "id": "t2", "name": "run_stamina", "input": {"runs": 100, "race": {"course": "Nakayama Turf 2500m"}}},
                {"type": "tool_use", "id": "t3", "name": "save_plan", "input": {"title": "Agent test"}},
            ],
            "stop_reason": "tool_use", "usage": {}, "model": "claude-opus-5-5", "invalid_inputs": {},
        });
        a.handle_message(&ctx, msg);
        assert_eq!(a.ask.calls.len(), 3);
        assert!(
            matches!(a.ask.calls[0].state, CallState::Ready(_)),
            "the Draft ran at once"
        );
        assert!(
            matches!(a.ask.calls[1].state, CallState::Waiting(_)),
            "the Long tool waits for its job"
        );
        let start = Instant::now();
        while matches!(
            a.ask.calls.get(1).map(|c| &c.state),
            Some(CallState::Waiting(_))
        ) {
            assert!(
                start.elapsed().as_secs() < 60,
                "the stamina run never finished"
            );
            a.agent_poll_jobs(&ctx);
            a.advance_calls(&ctx);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(a.ask.calls[2].state, CallState::Asking),
            "the Write tool waits for the user"
        );
        for _ in 0..5 {
            a.advance_calls(&ctx);
        }
        assert!(
            matches!(a.ask.calls[2].state, CallState::Asking),
            "still waiting: nothing is written without Approve"
        );
        assert!(a.plan_times().is_empty(), "no plan file yet");
        let turn = a.ask.calls[2].turn;
        // Deny: the call gets an error result and nothing is written.
        a.chat_action(&ctx, ChatAction::Answer(turn, false));
        assert!(a.ask.calls.is_empty(), "all three results went back");
        let results = a.ask.messages.last().unwrap()["content"]
            .as_array()
            .unwrap()
            .clone();
        let ids: Vec<&str> = results
            .iter()
            .map(|r| r["tool_use_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["t1", "t2", "t3"]);
        assert_eq!(results[2]["is_error"], true);
        assert_eq!(results[2]["content"], "The user declined.");
        assert!(
            results[1]["content"]
                .as_str()
                .unwrap()
                .contains("full spurt"),
            "{}",
            results[1]["content"]
        );
        assert!(a.plan_times().is_empty());
        // Approve a save this time.
        let msg = json!({"content": [{"type": "tool_use", "id": "t4", "name": "save_plan", "input": {"title": "Agent test"}}], "stop_reason": "tool_use", "usage": {}, "model": "m", "invalid_inputs": {}});
        a.handle_message(&ctx, msg);
        let turn = a.ask.calls[0].turn;
        a.chat_action(&ctx, ChatAction::Answer(turn, true));
        let saved = a.plan_times();
        assert_eq!(saved.len(), 1, "approved: the plan is saved");
        let text = std::fs::read_to_string(saved.keys().next().unwrap()).unwrap();
        assert!(text.starts_with("# Agent test"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The tool-loop watchdog intercepts the third identical call and hard-stops the fourth.
    #[test]
    fn tool_loop_watchdog_intercepts_repeated_calls() {
        let ctx = egui::Context::default();
        let (mut a, dir) = crate::onboarding::tests::scratch_app("watchdog-tool-loop");
        a.ask.backend = Backend::ClaudeApi;
        a.ask.watchdog.begin_question(Instant::now());
        let message = |id: &str| {
            json!({
                "content": [{"type": "tool_use", "id": id, "name": "get_account_summary", "input": {}}],
                "stop_reason": "tool_use",
                "usage": {},
                "model": "claude-opus-5-5",
                "invalid_inputs": {},
            })
        };
        a.handle_message(&ctx, message("t1"));
        a.handle_message(&ctx, message("t2"));
        a.handle_message(&ctx, message("t3"));
        assert!(
            a.ask.turns.iter().any(|entry| matches!(
                &entry.turn,
                Turn::Notice(WatchNotice::ToolLoopBlocked { repeats: 3, .. })
            )),
            "the third identical call is blocked"
        );
        let results = a.ask.messages.last().unwrap()["content"]
            .as_array()
            .unwrap();
        assert!(
            results[0]["content"].as_str().unwrap().contains("WATCHDOG"),
            "{}",
            results[0]
        );
        a.handle_message(&ctx, message("t4"));
        assert!(
            a.ask.turns.iter().any(|entry| matches!(
                &entry.turn,
                Turn::Notice(WatchNotice::ToolLoopStopped { repeats: 4, .. })
            )),
            "the fourth identical call hard-stops the turn"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Replays the parallel `get_uma` disambiguation batch from
    /// `msg-1797762254-bdaf0d47b8fe`: ambiguous queries answer with candidate lists, and the
    /// corrected outfit batch in the next round finishes without watchdog interruption.
    #[test]
    fn parallel_get_uma_disambiguation_batch_never_false_stops() {
        let ctx = egui::Context::default();
        let (mut a, dir) = crate::onboarding::tests::scratch_app("watchdog-parallel-uma");
        a.ask.backend = Backend::ClaudeApi;
        a.ask.watchdog.begin_question(Instant::now());
        let batch = |ids: &[&str], queries: &[&str]| {
            let content: Vec<Value> = ids
                .iter()
                .zip(queries)
                .map(|(id, query)| {
                    json!({"type": "tool_use", "id": id, "name": "get_uma", "input": {"query": query}})
                })
                .collect();
            json!({
                "content": content,
                "stop_reason": "tool_use",
                "usage": {},
                "model": "gemini-helium",
                "invalid_inputs": {},
            })
        };

        let fuzzy = [
            "Kitasan Black New Year",
            "Ines Fujin Valentine",
            "Mihono Bourbon Valentine",
            "Oguri Cap Christmas",
            "Tokai Teio",
        ];
        a.handle_message(&ctx, batch(&["f1", "f2", "f3", "f4", "f5"], &fuzzy));
        assert!(a.ask.calls.is_empty(), "the disambiguation batch completed");
        let results = a.ask.messages.last().unwrap()["content"]
            .as_array()
            .unwrap();
        assert_eq!(results.len(), 5);
        for (result, query) in results.iter().zip(fuzzy) {
            assert_eq!(result["is_error"], false, "{result}");
            let text = result["content"].as_str().unwrap();
            assert!(
                text.contains("Multiple trainees match")
                    && text.contains("id ")
                    && text.contains("released ")
                    && text.contains("unique: "),
                "{query}: {text}"
            );
        }

        let exact = [
            "Kitasan Black [Crane's Ambition]",
            "Ines Fujin [Melt Your Heart]",
            "Mihono Bourbon [CODE: ICING]",
            "Oguri Cap [Starlight Beat]",
            "Tokai Teio [Peak Joy]",
        ];
        let before = a.ask.turns.len();
        a.handle_message(&ctx, batch(&["e1", "e2", "e3", "e4", "e5"], &exact));
        assert!(a.ask.calls.is_empty(), "the corrected outfit batch completed");
        let results = a.ask.messages.last().unwrap()["content"]
            .as_array()
            .unwrap();
        assert_eq!(results.len(), 5);
        for result in results {
            assert_eq!(result["is_error"], false, "{result}");
        }
        assert!(
            !a.ask.turns.iter().any(|entry| matches!(
                &entry.turn,
                Turn::Notice(
                    WatchNotice::ToolLoopBlocked { .. } | WatchNotice::ToolLoopStopped { .. }
                )
            )),
            "parallel get_uma batches must not trigger the tool-loop watchdog"
        );
        let done = a.ask.turns[before..]
            .iter()
            .filter(|entry| matches!(
                &entry.turn,
                Turn::Tool(t) if matches!(t.state, ToolState::Done(_))
            ))
            .count();
        assert_eq!(done, 5, "all five follow-up lookups finished as Done cards");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `suggest_card_sets` paired with a sibling tool call must finish through `ask_poll` alone
    /// (never `agent_poll_jobs`), so the live Ask tab can never hang on `Wait::SuggestDeckSets`.
    #[test]
    fn ask_poll_completes_suggest_card_sets_with_sibling_tool() {
        let ctx = egui::Context::default();
        let (mut a, dir) = crate::onboarding::tests::scratch_app("ask-suggest-poll");
        a.roster = crate::data::Roster::sample();
        a.ask.backend = Backend::ClaudeApi;
        a.ask.watchdog.begin_question(Instant::now());
        let msg = json!({
            "content": [
                {"type": "tool_use", "id": "s1", "name": "suggest_card_sets", "input": {"uma": "Oguri Cap", "count": 1, "deep": false}},
                {"type": "tool_use", "id": "u1", "name": "get_uma", "input": {"query": "Oguri Cap [Starlight Beat]"}},
            ],
            "stop_reason": "tool_use",
            "usage": {},
            "model": "gemini-helium",
            "invalid_inputs": {},
        });
        a.handle_message(&ctx, msg);
        let start = Instant::now();
        while !a.ask.calls.is_empty() {
            assert!(
                start.elapsed().as_secs() < 120,
                "suggest_card_sets never finished through ask_poll"
            );
            a.ask_poll(&ctx);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(a.ask.calls.is_empty(), "both tool calls completed");
        let results = a.ask.messages.last().unwrap()["content"]
            .as_array()
            .unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0]["tool_use_id"].as_str(), Some("s1"));
        assert_eq!(results[0]["is_error"], false, "{}", results[0]);
        assert!(
            results[0]["content"].as_str().unwrap().contains("Card sets for"),
            "{}",
            results[0]
        );
        assert_eq!(results[1]["tool_use_id"].as_str(), Some("u1"));
        assert_eq!(results[1]["is_error"], false, "{}", results[1]);
        let mut deck_sets_visual = false;
        let mut done = 0;
        for entry in &a.ask.turns {
            if let Turn::Tool(t) = &entry.turn
                && let ToolState::Done(card) = &t.state
            {
                done += 1;
                if matches!(card.visual, Visual::DeckSets(_)) {
                    deck_sets_visual = true;
                }
            }
        }
        assert_eq!(done, 2, "both tool calls finished as Done cards");
        assert!(
            deck_sets_visual,
            "suggest_card_sets emitted a deck-set visual"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Distinct OpenCode MCP calls without a `target` field (e.g. `umalord_set_sim_build`)
    /// must be hashed by their full JSON input rather than falsely stopped as identical loops.
    #[test]
    fn opencode_distinct_tool_inputs_never_false_stop() {
        let ctx = egui::Context::default();
        let (mut a, dir) = crate::onboarding::tests::scratch_app("watchdog-oc-distinct");
        a.ask.backend = Backend::OpenCode;
        a.ask.watchdog.begin_question(Instant::now());
        let (tx, rx) = channel();
        for (slot, uma, stats) in [
            (1, "Oguri Cap", json!({"speed": 1200})),
            (2, "Gold Ship", json!({"speed": 1150})),
            (1, "Oguri Cap", json!({"speed": 1250})),
            (2, "Gold Ship", json!({"speed": 1200})),
        ] {
            tx.send(crate::ask_opencode::OcEvent::Tool(
                crate::ask_opencode::ToolEvent {
                    tool: "umalord_set_sim_build".into(),
                    target: String::new(),
                    input: json!({"slot": slot, "uma": uma, "stats": stats}),
                    output: "Updated".into(),
                    error: false,
                },
            ))
            .unwrap();
        }
        drop(tx);
        a.ask.oc.rx = Some(rx);
        a.opencode_poll(&ctx);
        assert!(
            !a.ask.turns.iter().any(|entry| matches!(
                &entry.turn,
                Turn::Notice(
                    WatchNotice::ToolLoopBlocked { .. } | WatchNotice::ToolLoopStopped { .. }
                )
            )),
            "distinct set_sim_build payloads must not trigger tool-loop protection"
        );
        assert!(a.ask.oc.rx.is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A fatal live stderr error terminates the OpenCode turn cleanly with an actionable message
    /// instead of hanging until HardStall.
    #[test]
    fn opencode_fatal_error_aborts_cleanly_without_hard_stall() {
        let ctx = egui::Context::default();
        let (mut a, dir) = crate::onboarding::tests::scratch_app("watchdog-oc-fatal");
        a.ask.backend = Backend::OpenCode;
        a.ask.watchdog.begin_question(Instant::now());
        let (tx, rx) = channel();
        tx.send(crate::ask_opencode::OcEvent::FatalError(
            "AI_APICallError: Free usage limit reached.".into(),
        ))
        .unwrap();
        drop(tx);
        a.ask.oc.rx = Some(rx);
        a.opencode_poll(&ctx);
        assert!(a.ask.oc.rx.is_none());
        assert!(!a.ask.watchdog.is_active());
        let (msg, is_err) = a.ask.status.as_ref().expect("status message set");
        assert!(*is_err);
        assert!(msg.contains("free-tier limit") || msg.contains("hạn mức miễn phí"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A finished turn with an ungrounded simulation claim gets an inline grounding notice.
    #[test]
    fn grounding_warning_notice_appears_after_ungrounded_reply() {
        let ctx = egui::Context::default();
        let (mut a, dir) = crate::onboarding::tests::scratch_app("watchdog-grounding");
        a.ask.push_turn(Turn::User {
            text: "Simulate it.".into(),
            attachments: Vec::new(),
        });
        a.ask.push_turn(Turn::Assistant(
            "Uma 2 wins 99% of 1000 races (*simulation*).".into(),
        ));
        a.ask.watchdog.begin_question(Instant::now());
        a.finish_question(&ctx);
        assert!(a.ask.turns.iter().any(|entry| matches!(
            &entry.turn,
            Turn::Notice(WatchNotice::GroundingWarning { issues })
                if issues.contains(&GroundingIssue::UnverifiedSimulationClaim)
        )));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn deck_slot_visual(id: u32) -> crate::agent::DeckSlotVisual {
        crate::agent::DeckSlotVisual {
            id,
            lb: 4,
            level: 50,
            owned: true,
            role_reason: String::new(),
            ..Default::default()
        }
    }

    fn deck_set_visual_for_tests() -> crate::agent::DeckSetVisual {
        crate::agent::DeckSetVisual {
            title: "Deck".into(),
            cards: vec![deck_slot_visual(30028), deck_slot_visual(30052)],
            friend: Some(deck_slot_visual(30076)),
            ..Default::default()
        }
    }

    fn classic_tool_card_texts(
        a: &mut App,
        turn: &ToolTurn,
        mode: crate::theme::Mode,
    ) -> Vec<String> {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx, mode);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1400.0, 900.0),
            )),
            ..Default::default()
        };
        let mut actions = Vec::new();
        let out = crate::ui_util::test_frame(&ctx, input, |ui| {
            a.tool_card(ui, 0, turn, "msg-test", &mut actions);
        });
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn classic_tool_card_hides_empty_deck_visual_and_dead_apply_button() {
        let prev_lang = crate::lang::current();
        crate::lang::set(crate::lang::Lang::En);
        let mut a = App::for_tests();
        a.agent_snapshot("test");
        a.ask.beta_ui = false;
        a.ask.backend = Backend::ClaudeApi;
        let empty = ToolTurn {
            icon: "📋".into(),
            label: super::DRAFT_CARD.into(),
            state: ToolState::Done(Card {
                summary: "Champions Meeting · no trainee yet · 0 cards · 0 skills".into(),
                visual: Visual::Deck {
                    cards: Vec::new(),
                    friend: None,
                },
                open: vec![OpenAt::Plan],
                undo: None,
            }),
        };
        let working = ToolTurn {
            icon: "📋".into(),
            label: super::DRAFT_CARD.into(),
            state: ToolState::Done(Card {
                summary: "Deck set: 2 cards + friend".into(),
                visual: Visual::Deck {
                    cards: vec![30028, 30052],
                    friend: Some(30076),
                },
                open: vec![OpenAt::Plan],
                undo: None,
            }),
        };
        let sets = ToolTurn {
            icon: "🃏".into(),
            label: "Recommended a deck".into(),
            state: ToolState::Done(Card {
                summary: "Picked 2 cards + friend".into(),
                visual: Visual::DeckSets(vec![deck_set_visual_for_tests()]),
                open: vec![OpenAt::Plan],
                undo: Some(0),
            }),
        };
        for mode in [crate::theme::Mode::Dark, crate::theme::Mode::Light] {
            let context = format!("{mode:?}");
            let texts = classic_tool_card_texts(&mut a, &empty, mode);
            assert!(
                texts.iter().all(|t| t != "Deck"),
                "{context}: empty deck visual rendered a Deck pill: {texts:?}"
            );
            assert!(
                texts.iter().all(|t| t != "—"),
                "{context}: empty deck visual rendered blank card slots: {texts:?}"
            );
            let texts = classic_tool_card_texts(&mut a, &working, mode);
            assert!(
                texts.iter().any(|t| t == "Deck"),
                "{context}: working-plan deck header missing: {texts:?}"
            );
            assert!(
                texts.iter().all(|t| !t.contains("Apply to Planner")),
                "{context}: working-plan deck shows a dead Apply button: {texts:?}"
            );
            let texts = classic_tool_card_texts(&mut a, &sets, mode);
            assert!(
                texts.iter().any(|t| t.contains("Apply to Planner")),
                "{context}: recommended deck sets lost the Apply button: {texts:?}"
            );
        }
        crate::lang::set(prev_lang);
    }

    #[test]
    fn classic_history_rows_open_from_title_or_timestamp_and_delete_exclusively() {
        let prev_lang = crate::lang::current();
        crate::lang::set(crate::lang::Lang::En);
        let root = std::env::temp_dir().join(format!(
            "umayu-classic-history-click-{}-{}",
            std::process::id(),
            crate::ask_history::now_secs()
        ));
        std::fs::create_dir_all(&root).expect("scratch dir");
        let _history = crate::ask_history::TestHistoryDir::redirect(&root);
        let settings_path = root.join("settings.json");
        let _settings = crate::settings::TestSettingsPath::redirect(&settings_path);
        let now = crate::ask_history::now_secs();
        let save = |id: &str, title: &str, preview: &str, updated_at: u64| {
            let thread = SavedThread {
                version: crate::ask_history::CURRENT_VERSION,
                summary: ThreadSummary {
                    id: id.into(),
                    title: title.into(),
                    created_at: updated_at,
                    updated_at,
                    backend: "google_api".into(),
                    model: "gemini-2.5-flash".into(),
                    turn_count: 2,
                    preview: preview.into(),
                },
                turns: vec![
                    SavedTurn::User {
                        text: format!("{title} question"),
                        attachments: Vec::new(),
                    }
                    .into(),
                    SavedTurn::Assistant(format!("{preview} answer")).into(),
                ],
                tokens_in: 10,
                tokens_out: 20,
                followups: Vec::new(),
            };
            std::fs::write(
                root.join(format!("{id}.json")),
                serde_json::to_vec(&thread).expect("serialize thread"),
            )
            .expect("write thread");
            let _ = std::fs::remove_file(root.join(crate::ask_history::INDEX_FILE));
        };
        let first = crate::ask_history::new_id();
        let second = crate::ask_history::new_id();
        save(&first, "First chat", "First preview", now);
        save(&second, "Second chat", "Second preview", now.saturating_sub(120));
        let mut a = App::for_tests();
        a.tab = crate::Tab::Ask;
        a.ask.beta_ui = false;
        a.ask.backend = Backend::GoogleApi;
        a.agent_snapshot("test");
        let ctx = egui::Context::default();
        crate::theme::install(&ctx, crate::theme::Mode::Dark);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 900.0));
        let frame = |ctx: &egui::Context, a: &mut App, events: Vec<egui::Event>| {
            crate::ui_util::test_frame(
                ctx,
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ui| a.frame(ui),
            )
        };
        let _ = frame(&ctx, &mut a, Vec::new());
        let warm = frame(&ctx, &mut a, Vec::new());
        let second_title = crate::ui_util::painted_text_center(&warm, "✨ Second chat")
            .expect("second title painted");
        crate::ui_util::click_at(&ctx, screen, second_title, |ui| a.frame(ui));
        assert_eq!(a.ask.history_id.as_deref(), Some(second.as_str()));
        // Re-measure after opening a thread because the active conversation ID row appears above the list.
        let after_second = frame(&ctx, &mut a, Vec::new());
        let first_age = crate::ui_util::painted_text_center(&after_second, "just now")
            .expect("first timestamp painted");
        crate::ui_util::click_at(&ctx, screen, first_age, |ui| a.frame(ui));
        assert_eq!(a.ask.history_id.as_deref(), Some(first.as_str()));
        let after_first = frame(&ctx, &mut a, Vec::new());
        let second_title = crate::ui_util::painted_text_center(&after_first, "✨ Second chat")
            .expect("second title painted");
        let hovered = frame(
            &ctx,
            &mut a,
            vec![egui::Event::PointerMoved(second_title)],
        );
        let delete_pos = crate::ui_util::painted_text_center(&hovered, "✕")
            .expect("delete control painted on hover");
        crate::ui_util::click_at(&ctx, screen, delete_pos, |ui| a.frame(ui));
        let ids: Vec<String> = crate::ask_history::list_threads()
            .into_iter()
            .map(|item| item.id)
            .collect();
        assert!(
            !ids.contains(&second),
            "the delete click must remove the second chat: {ids:?}"
        );
        assert!(
            ids.contains(&first),
            "the other chat must stay: {ids:?}"
        );
        assert_eq!(
            a.ask.history_id.as_deref(),
            Some(first.as_str()),
            "the delete click must not open the deleted chat"
        );
        let _ = std::fs::remove_dir_all(root);
        crate::lang::set(prev_lang);
    }

    #[test]
    fn ask_conversation_turn_and_error_ids_and_local_log_capture() {
        let root = std::env::temp_dir().join(format!(
            "umayu-ask-ids-{}-{}",
            std::process::id(),
            crate::ask_history::now_secs()
        ));
        std::fs::create_dir_all(&root).expect("scratch dir");
        let logs = root.join("chat_logs");
        let _logs_dir = crate::ask_log::TestLogDir::redirect(&logs);
        let _history = crate::ask_history::TestHistoryDir::redirect(&root.join("history"));
        let _settings = crate::settings::TestSettingsPath::redirect(&root.join("settings.json"));
        assert!(crate::settings::set("ask_chat_log_enabled", json!(true)));

        let ctx = egui::Context::default();
        let (mut a, app_dir) = crate::onboarding::tests::scratch_app("ask-ids");
        a.ask.backend = Backend::ClaudeApi;
        a.submit_question(&ctx, "First question".into());
        let conv = a
            .ask
            .history_id
            .clone()
            .expect("conversation id allocated on submit");
        assert!(conv.starts_with("conv-"), "{conv}");
        assert!(crate::ask_history::is_safe_id(&conv));
        let first_id = a.ask.turns.last().expect("user turn").id.clone();
        assert!(first_id.starts_with("msg-"), "{first_id}");

        a.ask.status = None;
        a.submit_question(&ctx, "Second question".into());
        assert_eq!(a.ask.history_id.as_deref(), Some(conv.as_str()));
        let second_id = a.ask.turns.last().expect("second user turn").id.clone();
        assert_ne!(first_id, second_id);

        let fake_claude_key = concat!("sk-", "ant-abcdefghijklmnopqrstuvwxyz0123456789");
        a.ask.status = Some((
            format!("Something failed with key {fake_claude_key}"),
            true,
        ));
        let privacy = a.privacy_options();
        a.ask.reconcile_status(&privacy);
        let error_id = a.ask.status_id.clone().expect("error turn id");
        assert!(error_id.starts_with("msg-"), "{error_id}");
        assert_ne!(error_id, first_id);
        assert_ne!(error_id, second_id);

        crate::ask_log::flush_blocking(crate::ask_log::FLUSH_TIMEOUT);
        let record = crate::ask_log::read_record(&conv).expect("conversation log written");
        assert_eq!(record.conv_id, conv);
        assert_eq!(record.backend, "claude_api");
        assert!(record.entries.iter().any(|entry| {
            entry.kind == crate::ask_log::ChatLogKind::User
                && entry.turn_id == first_id
                && entry.text == "First question"
        }));
        assert!(record.entries.iter().any(|entry| {
            entry.kind == crate::ask_log::ChatLogKind::User
                && entry.turn_id == second_id
                && entry.text == "Second question"
        }));
        let error = record
            .entries
            .iter()
            .find(|entry| entry.kind == crate::ask_log::ChatLogKind::Error)
            .expect("error entry captured");
        assert_eq!(error.turn_id, error_id);
        let serialized = serde_json::to_string(&record).unwrap();
        assert!(!serialized.contains(fake_claude_key));
        assert!(serialized.contains("[REDACTED_SECRET]"));

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&app_dir);
    }

    #[test]
    fn extract_followups_handles_json_bullets_unclosed_and_code_fences() {
        let json_arr = "Answer text.\n\n```followups\n[\"Compare builds\", \"Check stamina\", \"Plan CM\"]\n```";
        let (clean, items) = extract_followups(json_arr);
        assert_eq!(clean, "Answer text.");
        assert_eq!(items, vec!["Compare builds", "Check stamina", "Plan CM"]);

        let json_obj = "Body.\n```followups\n{\"suggestions\":[\"One\",\"Two\",\"Two\",\"Three\",\"Four\"]}\n```";
        let (clean, items) = extract_followups(json_obj);
        assert_eq!(clean, "Body.");
        assert_eq!(items, vec!["One", "Two", "Three"]);

        let bullets = "Body.\n```followups\n- First prompt?\n2. Second prompt?\n* \"Third prompt?\"\n```";
        let (clean, items) = extract_followups(bullets);
        assert_eq!(clean, "Body.");
        assert_eq!(items, vec!["First prompt?", "Second prompt?", "Third prompt?"]);

        let unclosed = "Body.\n```followups\n[\"Only one\", \"And two\"]";
        let (clean, items) = extract_followups(unclosed);
        assert_eq!(clean, "Body.");
        assert_eq!(items, vec!["Only one", "And two"]);

        let unrelated = "```rust\nfn main() {}\n```\nDone.";
        let (clean, items) = extract_followups(unrelated);
        assert_eq!(clean, unrelated);
        assert!(items.is_empty());
    }

    #[test]
    fn deterministic_followups_always_returns_three_localized_prompts() {
        let app = App::for_tests();
        for lang in [crate::lang::Lang::En, crate::lang::Lang::Vi] {
            let items = deterministic_followups(
                "What deck works best?",
                "Try a Speed/Wit deck.",
                &["Suggest card sets".into(), "Simulate skills".into()],
                &app.kb,
                lang,
            );
            assert_eq!(items.len(), FOLLOWUP_MAX_COUNT);
            assert!(items.iter().all(|s| !s.is_empty() && s.chars().count() <= FOLLOWUP_MAX_CHARS));
            let unique: HashSet<String> = items.iter().map(|s| s.to_lowercase()).collect();
            assert_eq!(unique.len(), FOLLOWUP_MAX_COUNT);
        }
        let vi = deterministic_followups("Deck nào?", "Dùng deck Speed.", &[], &app.kb, crate::lang::Lang::Vi);
        assert!(vi.iter().any(|s| s.contains("phương án") || s.contains("mô phỏng") || s.contains("card")));
    }

    #[test]
    fn followups_poll_ignores_stale_generation() {
        let ctx = egui::Context::default();
        let mut a = App::for_tests();
        let (tx, rx) = channel();
        a.ask.followups_gen = 5;
        a.ask.followups_rx = Some((4, rx));
        tx.send(vec!["Stale 1".into(), "Stale 2".into(), "Stale 3".into()])
            .unwrap();
        a.followups_poll(&ctx);
        assert!(a.ask.followups.is_empty());
        assert!(a.ask.followups_rx.is_none());
    }

    #[test]
    fn google_api_settings_surfaces_inline_and_toast_feedback_on_invalid_save() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(700.0, 900.0));
        let mut s = AskState::placeholder();
        s.google.key_input = "AIza short key with spaces 0123456789".to_string();
        let mut last_toast = None;

        let out = crate::ui_util::test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    last_toast = App::google_api_settings(ui, &mut s);
                });
            },
        );
        let save_pos = crate::ui_util::painted_text_center(&out, t!("💾 Save key"))
            .expect("Save key button rendered");
        crate::ui_util::click_at(&ctx, screen, save_pos, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                let got = App::google_api_settings(ui, &mut s);
                if got.is_some() {
                    last_toast = got;
                }
            });
        });

        let (inline, is_err) = s
            .google
            .save_feedback
            .as_ref()
            .expect("inline feedback shown directly in Settings");
        assert!(*is_err);
        assert!(inline.contains("space") || inline.contains("khoảng trắng"), "{inline}");
        let (toast_msg, toast_kind) = last_toast.expect("toast emitted for Settings save error");
        assert_eq!(toast_kind, crate::ui_util::ToastKind::Warn);
        assert_eq!(&toast_msg, inline);

        // A pasted valid key with trailing whitespace is accepted by auth lookup without touching
        // the real Windows Credential Vault.
        s.google.key_input = concat!("  ", "AIza", "SyAbCdEfGhIjKlMnOpQrStUvWxYz0123 \r\n").to_string();
        assert!(pick_google_auth(&s).is_some());
    }

    #[test]
    fn claude_acc_parses_server_web_search_without_client_tool_execution() {
        let mut acc = Acc::default();
        let ev1 = acc.apply(&json!({
            "type": "content_block_start",
            "index": 0,
            "content_block": {
                "type": "server_tool_use",
                "id": "srvtoolu_1",
                "name": "web_search",
                "input": {}
            }
        }));
        assert!(ev1.iter().any(|e| matches!(e, StreamEvent::Note(_, _))));
        assert!(!ev1.iter().any(|e| matches!(e, StreamEvent::Tool(_))));

        let ev2 = acc.apply(&json!({
            "type": "content_block_start",
            "index": 1,
            "content_block": {
                "type": "web_search_tool_result",
                "tool_use_id": "srvtoolu_1",
                "content": [
                    {"type": "web_search_result", "title": "GameTora", "url": "https://gametora.com/umamusume"},
                    {"type": "web_search_result", "title": "Unsafe", "url": "javascript:alert(1)"}
                ]
            }
        }));
        assert!(ev2.iter().any(|e| matches!(
            e,
            StreamEvent::Sources(list) if list.len() == 1 && list[0].url == "https://gametora.com/umamusume"
        )));
    }
}
