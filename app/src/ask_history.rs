//! Local chat history for the Ask tab: owner-only JSON under
//! `%APPDATA%\UmaYu\chat_history\`, with atomic writes and FIFO pruning.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::agent::{Card, OpenAt, Visual};
use crate::ask::{ToolState, ToolTurn, Turn, WatchNotice};
use crate::ask_media::AttachmentMeta;

pub(crate) const CURRENT_VERSION: u32 = 1;
pub(crate) const INDEX_FILE: &str = "index.json";
pub(crate) const DEFAULT_HISTORY_MAX: u64 = 20;
pub(crate) const MIN_HISTORY_MAX: u64 = 5;
pub(crate) const MAX_HISTORY_MAX: u64 = 200;

#[cfg(test)]
thread_local! {
    static TEST_DIR_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Redirects chat history I/O on the current test thread to `dir` until dropped.
#[cfg(test)]
pub(crate) struct TestHistoryDir {
    previous: Option<PathBuf>,
}

#[cfg(test)]
impl TestHistoryDir {
    pub(crate) fn redirect(dir: &Path) -> Self {
        let previous = TEST_DIR_OVERRIDE.with(|slot| slot.replace(Some(dir.to_path_buf())));
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for TestHistoryDir {
    fn drop(&mut self) {
        TEST_DIR_OVERRIDE.with(|slot| *slot.borrow_mut() = self.previous.take());
    }
}

/// The `%APPDATA%\UmaYu\chat_history` directory, or the test override.
pub(crate) fn dir() -> Option<PathBuf> {
    #[cfg(test)]
    {
        return TEST_DIR_OVERRIDE.with(|slot| slot.borrow().clone());
    }
    #[cfg(not(test))]
    {
        crate::settings::migrate_appdata();
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("UmaYu").join("chat_history"))
    }
}

fn current_version() -> u32 {
    CURRENT_VERSION
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

pub(crate) fn history_max() -> usize {
    crate::settings::get("ask_history_max")
        .and_then(|v| v.as_u64())
        .map_or(DEFAULT_HISTORY_MAX as usize, |n| {
            n.clamp(MIN_HISTORY_MAX, MAX_HISTORY_MAX) as usize
        })
}

/// 48 bits of CSPRNG output as 12 lowercase hex characters.
fn random_suffix() -> String {
    let mut bytes = [0u8; 6];
    if crate::win32::random_bytes(&mut bytes).is_err() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = (nanos >> (i * 8)) as u8;
        }
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A legacy thread id: unix seconds plus 48 CSPRNG bits, safe as a file name.
#[cfg(test)]
pub(crate) fn new_id() -> String {
    format!("{}-{}", now_secs(), random_suffix())
}

/// A new conversation id: `conv-<unix_secs>-<12hex>`, safe as a file name.
pub(crate) fn new_conversation_id() -> String {
    format!("conv-{}-{}", now_secs(), random_suffix())
}

/// A new per-message turn id: `msg-<unix_secs>-<12hex>`.
pub(crate) fn new_turn_id() -> String {
    format!("msg-{}-{}", now_secs(), random_suffix())
}

/// Short display form of a conversation or message id, for compact UI tags.
pub(crate) fn short_id(id: &str) -> String {
    let chars: Vec<char> = id.chars().collect();
    if chars.len() <= 16 {
        id.to_string()
    } else {
        let tail: String = chars[chars.len() - 12..].iter().collect();
        format!("…{tail}")
    }
}

pub(crate) fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// One in-memory chat turn paired with its stable unique message id.
pub(crate) struct TurnEntry {
    pub id: String,
    pub created_at: u64,
    pub turn: Turn,
}

impl TurnEntry {
    pub(crate) fn new(turn: Turn) -> Self {
        Self {
            id: new_turn_id(),
            created_at: now_secs(),
            turn,
        }
    }

    /// Restores an in-memory turn from saved history, backfilling a deterministic id for legacy
    /// entries saved before per-message ids existed.
    pub(crate) fn from_saved(entry: SavedTurnEntry, index: usize, fallback_created: u64) -> Self {
        let id = if entry.turn_id.is_empty() {
            format!("legacy-{index}")
        } else {
            entry.turn_id
        };
        let created_at = if entry.created_at == 0 {
            fallback_created
        } else {
            entry.created_at
        };
        Self {
            id,
            created_at,
            turn: entry.turn.into_turn(),
        }
    }
}

impl From<Turn> for TurnEntry {
    fn from(turn: Turn) -> Self {
        Self::new(turn)
    }
}

/// One saved thread in the index.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ThreadSummary {
    pub id: String,
    pub title: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub backend: String,
    pub model: String,
    #[serde(default)]
    pub turn_count: u64,
    #[serde(default)]
    pub preview: String,
}

/// The lightweight card snapshot persisted in a saved tool turn.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedCard {
    pub summary: String,
    #[serde(default)]
    pub visual: Visual,
    #[serde(default)]
    pub open: Vec<OpenAt>,
}

impl SavedCard {
    fn from_card(card: &Card) -> Self {
        Self {
            summary: card.summary.clone(),
            visual: card.visual.clone(),
            open: card.open.clone(),
        }
    }

    fn into_card(self) -> Card {
        Card {
            summary: self.summary,
            visual: self.visual,
            open: self.open,
            // History never carries undo snapshots: the snapshots die with the session.
            undo: None,
        }
    }
}

/// A saved tool card's state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum SavedToolState {
    Running,
    Asking {
        question: String,
        bridge_id: Option<u64>,
    },
    Done(SavedCard),
    Failed(SavedCard),
}

/// A saved tool turn: the icon glyph is kept as text and restored from the registry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedToolTurn {
    pub icon: String,
    pub label: String,
    pub state: SavedToolState,
}

/// One persisted chat turn. Never stores raw media payloads.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum SavedTurn {
    User {
        text: String,
        #[serde(default)]
        attachments: Vec<AttachmentMeta>,
    },
    Assistant(String),
    Note(String),
    /// Collapsible native or simulated reasoning scratchpad.
    Thinking {
        text: String,
        #[serde(default)]
        simulated: bool,
    },
    Tool(SavedToolTurn),
    Notice(WatchNotice),
    /// Verified clickable web search citations shown beneath an assistant reply.
    Sources(Vec<crate::ai_search::WebSource>),
}

impl SavedTurn {
    pub(crate) fn from_turn(turn: &Turn) -> Self {
        match turn {
            Turn::User { text, attachments } => Self::User {
                text: text.clone(),
                attachments: attachments.clone(),
            },
            Turn::Assistant(text) => Self::Assistant(text.clone()),
            Turn::Note(text) => Self::Note(text.clone()),
            Turn::Thinking { text, simulated } => Self::Thinking {
                text: text.clone(),
                simulated: *simulated,
            },
            Turn::Tool(tool) => Self::Tool(SavedToolTurn {
                icon: tool.icon.clone(),
                label: tool.label.clone(),
                state: match &tool.state {
                    ToolState::Running => SavedToolState::Running,
                    ToolState::Asking(question, bridge_id) => SavedToolState::Asking {
                        question: question.clone(),
                        bridge_id: *bridge_id,
                    },
                    ToolState::Done(card) => SavedToolState::Done(SavedCard::from_card(card)),
                    ToolState::Failed(card) => SavedToolState::Failed(SavedCard::from_card(card)),
                },
            }),
            Turn::Notice(notice) => Self::Notice(notice.clone()),
            Turn::Sources(sources) => Self::Sources(sources.clone()),
        }
    }

    pub(crate) fn into_turn(self) -> Turn {
        match self {
            Self::User { text, attachments } => Turn::User { text, attachments },
            Self::Assistant(text) => Turn::Assistant(text),
            Self::Note(text) => Turn::Note(text),
            Self::Thinking { text, simulated } => Turn::Thinking { text, simulated },
            Self::Tool(tool) => Turn::Tool(ToolTurn {
                icon: tool.icon,
                label: tool.label,
                state: match tool.state {
                    SavedToolState::Done(card) => ToolState::Done(card.into_card()),
                    SavedToolState::Failed(card) => ToolState::Failed(card.into_card()),
                    // In-flight tool cards cannot resume after a reload.
                    SavedToolState::Running | SavedToolState::Asking { .. } => {
                        ToolState::Failed(Card {
                            summary: t!("Stopped.").into(),
                            ..Default::default()
                        })
                    }
                },
            }),
            Self::Notice(notice) => Turn::Notice(notice),
            Self::Sources(sources) => Turn::Sources(crate::ai_search::cap_display_sources(sources)),
        }
    }
}

/// One persisted chat turn together with its message id and timestamp.
///
/// It serializes as the turn's own map with `turn_id` and `created_at` merged in, so files from
/// builds before per-message ids (no `turn_id`) still deserialize seamlessly.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SavedTurnEntry {
    pub turn_id: String,
    pub created_at: u64,
    pub turn: SavedTurn,
}

impl SavedTurnEntry {
    pub(crate) fn from_entry(entry: &TurnEntry) -> Self {
        Self {
            turn_id: entry.id.clone(),
            created_at: entry.created_at,
            turn: SavedTurn::from_turn(&entry.turn),
        }
    }
}

impl From<SavedTurn> for SavedTurnEntry {
    fn from(turn: SavedTurn) -> Self {
        Self {
            turn_id: new_turn_id(),
            created_at: now_secs(),
            turn,
        }
    }
}

impl Serialize for SavedTurnEntry {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut map = match serde_json::to_value(&self.turn).map_err(serde::ser::Error::custom)? {
            Value::Object(map) => map,
            _ => return Err(serde::ser::Error::custom("chat turn must serialize to an object")),
        };
        map.insert("turn_id".into(), Value::String(self.turn_id.clone()));
        map.insert("created_at".into(), Value::from(self.created_at));
        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for SavedTurnEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let Value::Object(mut map) = value else {
            return Err(serde::de::Error::custom("chat turn must be an object"));
        };
        let turn_id = map
            .remove("turn_id")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        let created_at = map.remove("created_at").and_then(|v| v.as_u64()).unwrap_or(0);
        let turn: SavedTurn = serde_json::from_value(Value::Object(map))
            .map_err(serde::de::Error::custom)?;
        Ok(Self {
            turn_id,
            created_at,
            turn,
        })
    }
}

/// Gives legacy turns deterministic ids/timestamps so saved files always round-trip cleanly.
fn normalize_saved_turns(turns: &mut [SavedTurnEntry], fallback_created: u64) {
    for (index, entry) in turns.iter_mut().enumerate() {
        if entry.turn_id.is_empty() {
            entry.turn_id = format!("legacy-{index}");
        }
        if entry.created_at == 0 {
            entry.created_at = fallback_created;
        }
    }
}

/// A full saved conversation file (`<id>.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SavedThread {
    #[serde(default = "current_version")]
    pub version: u32,
    pub summary: ThreadSummary,
    #[serde(default)]
    pub turns: Vec<SavedTurnEntry>,
    #[serde(default)]
    pub tokens_in: u64,
    #[serde(default)]
    pub tokens_out: u64,
    #[serde(default)]
    pub followups: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct HistoryIndex {
    #[serde(default = "current_version")]
    version: u32,
    #[serde(default)]
    threads: Vec<ThreadSummary>,
}

impl Default for HistoryIndex {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            threads: Vec::new(),
        }
    }
}

/// Collapse whitespace and truncate the first user prompt to a short title.
pub(crate) fn title_from_prompt(text: &str) -> Option<String> {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return None;
    }
    let mut title: String = clean.chars().take(60).collect();
    if clean.chars().count() > 60 {
        title.push('…');
    }
    Some(title)
}

fn preview_of(turns: &[SavedTurnEntry]) -> String {
    let source = turns
        .iter()
        .rev()
        .find_map(|entry| match &entry.turn {
            SavedTurn::Assistant(text) if !text.trim().is_empty() => Some(text.as_str()),
            _ => None,
        })
        .or_else(|| {
            turns.iter().find_map(|entry| match &entry.turn {
                SavedTurn::User { text, .. } if !text.trim().is_empty() => Some(text.as_str()),
                _ => None,
            })
        });
    source.map_or_else(String::new, |text| {
        let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut preview: String = clean.chars().take(110).collect();
        if clean.chars().count() > 110 {
            preview.push('…');
        }
        preview
    })
}

/// Build the reduced API transcript for Claude/Gemini from saved history turns.
/// Only user and assistant text is replayed; secrets and paths are scrubbed on the way out.
pub(crate) fn transcript_messages(
    turns: &[SavedTurnEntry],
    scrub: impl Fn(&str) -> String,
) -> Vec<Value> {
    let mut messages: Vec<Value> = Vec::new();
    for entry in turns {
        let (role, text) = match &entry.turn {
            SavedTurn::User { text, .. } => ("user", text),
            SavedTurn::Assistant(text) => ("assistant", text),
            _ => continue,
        };
        let text = scrub(text);
        if text.trim().is_empty() {
            continue;
        }
        if let Some(last) = messages.last_mut()
            && last["role"] == role
            && let Some(content) = last["content"].as_array_mut()
        {
            content.push(json!({"type": "text", "text": text}));
            continue;
        }
        messages.push(json!({"role": role, "content": [{"type": "text", "text": text}]}));
    }
    messages
}

fn ensure_dir(dir: &Path) -> Result<(), String> {
    if crate::win32::is_reparse_point(dir) {
        return Err("chat history folder is a link or reparse point".into());
    }
    std::fs::create_dir_all(dir).map_err(|err| format!("create folder: {err}"))?;
    crate::win32::restrict_dir_to_current_user(dir).map_err(|err| format!("ACL: {err}"))?;
    Ok(())
}

fn read_thread_file(path: &Path) -> Option<SavedThread> {
    if crate::win32::is_reparse_point(path) {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let mut thread: SavedThread = serde_json::from_str(&text).ok()?;
    normalize_saved_turns(&mut thread.turns, thread.summary.created_at);
    Some(thread)
}

fn rebuild_index(dir: &Path) -> HistoryIndex {
    let mut threads = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == INDEX_FILE || !name.ends_with(".json") {
                continue;
            }
            let Some(thread) = read_thread_file(&path) else {
                continue;
            };
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem == thread.summary.id && is_safe_id(&thread.summary.id) {
                threads.push(thread.summary);
            }
        }
    }
    threads.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    HistoryIndex {
        version: CURRENT_VERSION,
        threads,
    }
}

fn load_index(dir: &Path) -> HistoryIndex {
    let path = dir.join(INDEX_FILE);
    if !crate::win32::is_reparse_point(&path)
        && let Ok(text) = std::fs::read_to_string(&path)
        && let Ok(mut index) = serde_json::from_str::<HistoryIndex>(&text)
    {
        index.version = CURRENT_VERSION;
        index.threads.retain(|summary| is_safe_id(&summary.id));
        return index;
    }
    rebuild_index(dir)
}

fn write_index(dir: &Path, index: &HistoryIndex) -> Result<(), String> {
    let bytes = serde_json::to_vec(index).map_err(|err| err.to_string())?;
    crate::settings::write_atomic_bytes(&dir.join(INDEX_FILE), &bytes)
}

/// List saved threads newest first.
pub(crate) fn list_threads() -> Vec<ThreadSummary> {
    let Some(dir) = dir() else {
        return Vec::new();
    };
    load_index(&dir).threads
}

/// Load one saved thread, or `None` when it is missing or corrupt.
pub(crate) fn load_thread(id: &str) -> Option<SavedThread> {
    if !is_safe_id(id) {
        return None;
    }
    let dir = dir()?;
    let path = dir.join(format!("{id}.json"));
    let thread = read_thread_file(&path)?;
    (thread.summary.id == id).then_some(thread)
}

/// Save one thread, update the index and prune oldest entries beyond the configured cap.
pub(crate) fn save_thread(mut thread: SavedThread) -> Result<bool, String> {
    if thread.turns.is_empty() {
        return Ok(false);
    }
    let Some(dir) = dir() else {
        return Ok(false);
    };
    if !is_safe_id(&thread.summary.id) {
        return Err("invalid chat id".into());
    }
    ensure_dir(&dir)?;
    thread.version = CURRENT_VERSION;
    normalize_saved_turns(&mut thread.turns, thread.summary.created_at);
    let active = crate::ai_security::active_turn_secret_vault(&[]);
    if !active.is_empty() {
        for entry in &mut thread.turns {
            match &mut entry.turn {
                SavedTurn::User { text, .. }
                | SavedTurn::Assistant(text)
                | SavedTurn::Note(text)
                | SavedTurn::Thinking { text, .. } => {
                    *text = crate::ai_security::redact_with_active_secrets(text, &active);
                }
                SavedTurn::Tool(tool) => {
                    if let SavedToolState::Done(card) | SavedToolState::Failed(card) =
                        &mut tool.state
                    {
                        card.summary =
                            crate::ai_security::redact_with_active_secrets(&card.summary, &active);
                    }
                }
                SavedTurn::Notice(crate::ask::WatchNotice::ApiError { message }) => {
                    *message = crate::ai_security::redact_with_active_secrets(message, &active);
                }
                _ => {}
            }
        }
    }
    thread.summary.turn_count = thread.turns.len() as u64;
    thread.summary.updated_at = now_secs();
    thread.summary.preview = preview_of(&thread.turns);
    if thread.summary.title.trim().is_empty() {
        thread.summary.title =
            turns_title(&thread.turns).unwrap_or_else(|| t!("New chat").to_string());
    }
    let bytes = serde_json::to_vec(&thread).map_err(|err| err.to_string())?;
    crate::settings::write_atomic_bytes(&dir.join(format!("{}.json", thread.summary.id)), &bytes)?;
    let mut index = load_index(&dir);
    index
        .threads
        .retain(|summary| summary.id != thread.summary.id);
    index.threads.insert(0, thread.summary);
    let keep = history_max().max(1);
    let dropped = if index.threads.len() > keep {
        index.threads.split_off(keep)
    } else {
        Vec::new()
    };
    write_index(&dir, &index)?;
    for summary in dropped {
        if is_safe_id(&summary.id) {
            let _ = std::fs::remove_file(dir.join(format!("{}.json", summary.id)));
        }
    }
    Ok(true)
}

fn turns_title(turns: &[SavedTurnEntry]) -> Option<String> {
    turns.iter().find_map(|entry| match &entry.turn {
        SavedTurn::User { text, .. } => title_from_prompt(text),
        _ => None,
    })
}

/// Prune saved threads to `max`, deleting the oldest files.
pub(crate) fn prune_to(max: usize) -> bool {
    let Some(dir) = dir() else {
        return false;
    };
    if max == 0 {
        return false;
    }
    let mut index = load_index(&dir);
    if index.threads.len() <= max {
        return true;
    }
    let dropped = index.threads.split_off(max);
    if write_index(&dir, &index).is_err() {
        return false;
    }
    for summary in dropped {
        if is_safe_id(&summary.id) {
            let _ = std::fs::remove_file(dir.join(format!("{}.json", summary.id)));
        }
    }
    true
}

/// Delete one saved thread and its file.
pub(crate) fn delete_thread(id: &str) -> bool {
    if !is_safe_id(id) {
        return false;
    }
    let Some(dir) = dir() else {
        return false;
    };
    let mut index = load_index(&dir);
    let before = index.threads.len();
    index.threads.retain(|summary| summary.id != id);
    let removed_from_index = index.threads.len() != before;
    if write_index(&dir, &index).is_err() {
        return false;
    }
    let removed_file = std::fs::remove_file(dir.join(format!("{id}.json"))).is_ok();
    removed_from_index || removed_file
}

/// Delete every saved thread file and reset the index.
pub(crate) fn clear_all() -> bool {
    let Some(dir) = dir() else {
        return false;
    };
    if !dir.exists() {
        return true;
    }
    if crate::win32::is_reparse_point(&dir) {
        return false;
    }
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.ends_with(".json") && name != INDEX_FILE {
                let _ = std::fs::remove_file(path);
            }
        }
    }
    write_index(&dir, &HistoryIndex::default()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask_watchdog::{GroundingIssue, LoopKind, ToolLoopReason};
    use serde_json::json;
    use std::collections::HashSet;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "umayu_chat_history_{tag}_{}_{}",
            std::process::id(),
            now_secs()
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn sample_thread(turns: Vec<SavedTurn>) -> SavedThread {
        let turns: Vec<SavedTurnEntry> = turns.into_iter().map(SavedTurnEntry::from).collect();
        SavedThread {
            version: CURRENT_VERSION,
            summary: ThreadSummary {
                id: new_id(),
                title: String::new(),
                created_at: now_secs(),
                updated_at: 0,
                backend: "google_api".into(),
                model: "gemini-2.5-flash".into(),
                turn_count: 0,
                preview: String::new(),
            },
            turns,
            tokens_in: 123,
            tokens_out: 45,
            followups: Vec::new(),
        }
    }

    #[test]
    fn conversation_and_turn_ids_are_unique_and_safe() {
        let conversations: HashSet<String> = (0..64).map(|_| new_conversation_id()).collect();
        assert_eq!(conversations.len(), 64);
        let turns: HashSet<String> = (0..64).map(|_| new_turn_id()).collect();
        assert_eq!(turns.len(), 64);
        for id in conversations.iter().chain(turns.iter()) {
            assert!(is_safe_id(id), "{id}");
        }
        assert!(conversations.iter().all(|id| id.starts_with("conv-")));
        assert!(turns.iter().all(|id| id.starts_with("msg-")));
        assert!(short_id("conv-1797587545-a1b2c3d4e5f6").ends_with("a1b2c3d4e5f6"));
    }

    #[test]
    fn legacy_saved_turns_without_turn_id_load_with_fallback_ids() {
        let root = scratch("legacy");
        let _history = TestHistoryDir::redirect(&root);
        let legacy_id = "1730000000-abcdef123456";
        let legacy_json = json!({
            "version": 1,
            "summary": {
                "id": legacy_id,
                "title": "Legacy chat",
                "created_at": 1_730_000_000u64,
                "updated_at": 1_730_000_010u64,
                "backend": "claude_api",
                "model": "claude-sonnet-5-5",
                "turn_count": 2,
                "preview": "Older answer"
            },
            "turns": [
                {"User": {"text": "Older question", "attachments": []}},
                {"Assistant": "Older answer"}
            ],
            "tokens_in": 3,
            "tokens_out": 4
        });
        std::fs::write(
            root.join(format!("{legacy_id}.json")),
            serde_json::to_vec(&legacy_json).unwrap(),
        )
        .unwrap();

        let thread = load_thread(legacy_id).expect("legacy thread loads");
        assert_eq!(thread.turns.len(), 2);
        assert_eq!(thread.turns[0].turn_id, "legacy-0");
        assert_eq!(thread.turns[1].turn_id, "legacy-1");
        assert!(thread.turns.iter().all(|entry| entry.created_at == 1_730_000_000));
        assert_eq!(
            transcript_messages(&thread.turns, |text| text.to_string()).len(),
            2
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn saved_turn_variants_round_trip() {
        let meta = AttachmentMeta {
            name: "shot.png".into(),
            mime: "image/png".into(),
            bytes: 12_345,
            kind: crate::ask_media::MediaKind::Image,
        };
        let card = SavedCard {
            summary: "Recommended a deck".into(),
            visual: Visual::Deck {
                cards: vec![30028, 30052],
                friend: Some(30076),
            },
            open: vec![OpenAt::Plan, OpenAt::Race],
        };
        let turns = vec![
            SavedTurn::User {
                text: "Plan the next CM.".into(),
                attachments: vec![meta],
            },
            SavedTurn::Note("Checking the schedule.".into()),
            SavedTurn::Thinking {
                text: "Goal: CM prep. Check owned LB and stamina.".into(),
                simulated: true,
            },
            SavedTurn::Tool(SavedToolTurn {
                icon: "🏁".into(),
                label: "Raced two builds".into(),
                state: SavedToolState::Done(card.clone()),
            }),
            SavedTurn::Tool(SavedToolTurn {
                icon: "💾".into(),
                label: "Saved the plan".into(),
                state: SavedToolState::Failed(SavedCard {
                    summary: "Missing target stats.".into(),
                    ..Default::default()
                }),
            }),
            SavedTurn::Tool(SavedToolTurn {
                icon: "📋".into(),
                label: "Drafted".into(),
                state: SavedToolState::Asking {
                    question: "Save?".into(),
                    bridge_id: Some(7),
                },
            }),
            SavedTurn::Notice(WatchNotice::Slow { seconds: 45 }),
            SavedTurn::Notice(WatchNotice::HardStall {
                seconds: 120,
                auto_retrying: false,
            }),
            SavedTurn::Notice(WatchNotice::LoopStopped {
                kind: LoopKind::CyclicNgram,
            }),
            SavedTurn::Notice(WatchNotice::ToolLoopStopped {
                tool: "run_compare".into(),
                repeats: 4,
                reason: ToolLoopReason::ConsecutiveErrors,
            }),
            SavedTurn::Notice(WatchNotice::GroundingWarning {
                issues: vec![
                    GroundingIssue::UnverifiedSimulationClaim,
                    GroundingIssue::UnknownIds(vec![99999]),
                ],
            }),
            SavedTurn::Assistant("**Done.**".into()),
        ];
        let thread = sample_thread(turns);
        let encoded = serde_json::to_string(&thread).unwrap();
        let decoded: SavedThread = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, thread);

        let restored: Vec<TurnEntry> = thread
            .turns
            .iter()
            .enumerate()
            .map(|(index, entry)| TurnEntry::from_saved(entry.clone(), index, 0))
            .collect();
        let mut encoded_again: Vec<SavedTurnEntry> = restored
            .iter()
            .map(SavedTurnEntry::from_entry)
            .collect();
        // In-flight approval state becomes a stopped card after reload.
        let asking_idx = thread
            .turns
            .iter()
            .position(|entry| {
                matches!(
                    &entry.turn,
                    SavedTurn::Tool(SavedToolTurn {
                        state: SavedToolState::Asking { .. },
                        ..
                    })
                )
            })
            .expect("fixture contains an Asking tool turn");
        assert!(matches!(
            &encoded_again[asking_idx],
            SavedTurnEntry {
                turn: SavedTurn::Tool(SavedToolTurn {
                    state: SavedToolState::Failed(_),
                    ..
                }),
                ..
            }
        ));
        encoded_again[asking_idx] = thread.turns[asking_idx].clone();
        assert_eq!(encoded_again, thread.turns);
        let card_after_reload = restored.iter().find_map(|entry| match &entry.turn {
            Turn::Tool(ToolTurn {
                state: ToolState::Done(card),
                ..
            }) => Some(card),
            _ => None,
        });
        assert!(card_after_reload.and_then(|card| card.undo).is_none());
    }

    #[test]
    fn fifo_pruning_respects_default_and_custom_cap() {
        let root = scratch("prune");
        let _history = TestHistoryDir::redirect(&root);
        let settings_path = root.join("settings.json");
        let _settings = crate::settings::TestSettingsPath::redirect(&settings_path);

        for i in 0..23 {
            let thread = sample_thread(vec![
                SavedTurn::User {
                    text: format!("Question {i}"),
                    attachments: Vec::new(),
                },
                SavedTurn::Assistant(format!("Answer {i}")),
            ]);
            save_thread(thread).unwrap();
        }
        let listed = list_threads();
        assert_eq!(listed.len(), DEFAULT_HISTORY_MAX as usize);
        assert_eq!(listed[0].title, "Question 22");
        assert!(!listed.iter().any(|entry| entry.title == "Question 0"));

        crate::settings::set("ask_history_max", json!(5));
        assert!(prune_to(5));
        let listed = list_threads();
        assert_eq!(listed.len(), 5);
        assert_eq!(listed[0].title, "Question 22");
        assert_eq!(listed[4].title, "Question 18");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn title_generation_cleans_and_truncates() {
        assert_eq!(
            title_from_prompt("  Hello\n\nworld  "),
            Some("Hello world".into())
        );
        assert_eq!(title_from_prompt("   "), None);
        let long = "a".repeat(100);
        let title = title_from_prompt(&long).unwrap();
        assert_eq!(title.chars().count(), 61);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn corrupt_or_missing_files_are_handled_safely() {
        let root = scratch("corrupt");
        let _history = TestHistoryDir::redirect(&root);
        let _settings = crate::settings::TestSettingsPath::redirect(&root.join("settings.json"));

        assert!(list_threads().is_empty());
        assert!(load_thread("missing").is_none());
        assert!(load_thread("../../escape").is_none());

        let thread = sample_thread(vec![
            SavedTurn::User {
                text: "Keep this".into(),
                attachments: Vec::new(),
            },
            SavedTurn::Assistant("Kept".into()),
        ]);
        let id = thread.summary.id.clone();
        save_thread(thread).unwrap();
        std::fs::write(root.join("broken.json"), "{not json").unwrap();
        std::fs::write(root.join(INDEX_FILE), "{not json").unwrap();

        let listed = list_threads();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, id);
        assert!(load_thread(&id).is_some());
        assert!(load_thread("broken").is_none());

        assert!(delete_thread(&id));
        assert!(load_thread(&id).is_none());
        assert!(clear_all());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn saved_thread_deserializes_without_followups_field() {
        let legacy = json!({
            "version": 1,
            "summary": {
                "id": "conv-123-abcdef012345",
                "title": "Legacy chat",
                "created_at": 100,
                "updated_at": 200,
                "backend": "claude_api",
                "model": "claude-sonnet-5-5",
                "turn_count": 1,
                "preview": "Hello"
            },
            "turns": [{"User": {"text": "Hello", "attachments": []}}],
            "tokens_in": 10,
            "tokens_out": 20
        });
        let parsed: SavedThread = serde_json::from_value(legacy).expect("legacy thread loads");
        assert!(parsed.followups.is_empty());
    }
}
