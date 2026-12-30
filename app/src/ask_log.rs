//! Opt-in local Ask chat logs (Phases 8–9): structured, secret-scrubbed records written off
//! the UI thread under `%APPDATA%\UmaYu\chat_logs\<conv_id>.umalog.json`, sealed with DPAPI,
//! authenticated by HMAC-SHA256 and pruned FIFO.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ai_security::PrivacyOptions;
use crate::ask_history::{is_safe_id, now_secs};

pub(crate) const CURRENT_VERSION: u32 = 1;
pub(crate) const DEFAULT_MAX_FILES: u64 = 50;
pub(crate) const MIN_MAX_FILES: u64 = 10;
pub(crate) const MAX_MAX_FILES: u64 = 500;
pub(crate) const MAX_TOTAL_BYTES: u64 = 25 * 1024 * 1024;
const MAX_ENTRY_CHARS: usize = 64 * 1024;
const FILE_SUFFIX: &str = ".umalog.json";
pub(crate) const FLUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// Versioned sealed on-disk format. Everything sensitive lives encrypted in `payload_b64`.
pub(crate) const SEALED_FORMAT: &str = "umayu-chat-log-sealed";
pub(crate) const SEALED_VERSION: u32 = 1;
pub(crate) const SEALED_CIPHER: &str = "dpapi-current-user-v1";
/// Fixed DPAPI entropy: another app on this Windows user cannot decrypt the payload even if it
/// copies the file.
const CHAT_LOG_DPAPI_ENTROPY: &[u8] = b"UmaYu::ChatLog::v1";
/// Upper bound on a base64 payload accepted from disk; the log directory is capped at 25 MB.
const MAX_PAYLOAD_B64_BYTES: usize = 48 * 1024 * 1024;

const SETTING_ENABLED: &str = "ask_chat_log_enabled";
const SETTING_MAX_FILES: &str = "ask_chat_log_max_files";

#[cfg(test)]
thread_local! {
    static TEST_DIR_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Redirects chat log I/O on the current test thread to `dir` until dropped.
#[cfg(test)]
pub(crate) struct TestLogDir {
    previous: Option<PathBuf>,
}

#[cfg(test)]
impl TestLogDir {
    pub(crate) fn redirect(dir: &Path) -> Self {
        let previous = TEST_DIR_OVERRIDE.with(|slot| slot.replace(Some(dir.to_path_buf())));
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for TestLogDir {
    fn drop(&mut self) {
        TEST_DIR_OVERRIDE.with(|slot| *slot.borrow_mut() = self.previous.take());
    }
}

/// The `%APPDATA%\UmaYu\chat_logs` directory, or the test override.
pub(crate) fn dir() -> Option<PathBuf> {
    #[cfg(test)]
    {
        return TEST_DIR_OVERRIDE.with(|slot| slot.borrow().clone());
    }
    #[cfg(not(test))]
    {
        crate::settings::migrate_appdata();
        std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("UmaYu").join("chat_logs"))
    }
}

/// Whether the user opted into local chat logging. OFF by default.
pub(crate) fn enabled() -> bool {
    crate::settings::get(SETTING_ENABLED)
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
}

/// Configured maximum number of saved log files, clamped to the supported range.
pub(crate) fn max_files() -> usize {
    crate::settings::get(SETTING_MAX_FILES)
        .and_then(|value| value.as_u64())
        .map_or(DEFAULT_MAX_FILES as usize, |value| {
            value.clamp(MIN_MAX_FILES, MAX_MAX_FILES) as usize
        })
}

/// Why a sealed chat log could not be trusted or opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChatLogSecurityError {
    ReparsePointRejected,
    UnsupportedFormat,
    Tampered,
    DecryptFailed,
}

impl std::fmt::Display for ChatLogSecurityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ReparsePointRejected => "chat log path is a link or reparse point",
            Self::UnsupportedFormat => "chat log file is not a sealed UmaYu chat log",
            Self::Tampered => "chat log failed its integrity check",
            Self::DecryptFailed => "chat log could not be decrypted on this Windows user",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatLogExportMode {
    IdsAndErrorsOnly,
    FullRedactedTranscript,
}

impl ChatLogExportMode {
    fn key(self) -> &'static str {
        match self {
            Self::IdsAndErrorsOnly => "ids_and_errors_only",
            Self::FullRedactedTranscript => "full_redacted_transcript",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SealedChatLogEnvelope {
    pub format: String,
    pub version: u32,
    pub conv_id: String,
    pub updated_at: u64,
    pub cipher: String,
    pub payload_b64: String,
    pub mac: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChatLogKind {
    User,
    Assistant,
    Note,
    ToolCall,
    ToolResult,
    Notice,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ChatLogAttachment {
    pub name: String,
    pub mime: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ChatLogEntry {
    pub turn_id: String,
    pub timestamp_utc: u64,
    pub kind: ChatLogKind,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ChatLogAttachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_detail: Option<String>,
}

impl ChatLogEntry {
    pub(crate) fn new(turn_id: &str, kind: ChatLogKind, text: impl Into<String>) -> Self {
        Self {
            turn_id: turn_id.to_string(),
            timestamp_utc: now_secs(),
            kind,
            text: text.into(),
            attachments: Vec::new(),
            tool_name: None,
            error_code: None,
            error_detail: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ChatLogRecord {
    pub version: u32,
    pub conv_id: String,
    pub created_at: u64,
    pub updated_at: u64,
    pub app_version: String,
    pub backend: String,
    pub model: String,
    #[serde(default)]
    pub entries: Vec<ChatLogEntry>,
}

struct AppendArgs {
    dir: PathBuf,
    conv_id: String,
    created_at: u64,
    backend: String,
    model: String,
    entry: ChatLogEntry,
    max_files: usize,
    privacy: PrivacyOptions,
}

enum LogEvent {
    Append(Box<AppendArgs>),
    Prune { dir: PathBuf, max_files: usize },
    Flush(SyncSender<()>),
}

static WRITER: OnceLock<Sender<LogEvent>> = OnceLock::new();

fn writer() -> &'static Sender<LogEvent> {
    WRITER.get_or_init(|| {
        let (tx, rx) = channel::<LogEvent>();
        if let Err(err) = std::thread::Builder::new()
            .name("umayu-chat-log".to_string())
            .spawn(move || run_log_worker(rx))
        {
            eprintln!("UmaYu chat log worker failed to start: {err}");
        }
        tx
    })
}

fn run_log_worker(rx: Receiver<LogEvent>) {
    for event in rx {
        match event {
            LogEvent::Append(args) => {
                if let Err(error) = append_entry(&args) {
                    eprintln!("UmaYu chat log: {error}");
                }
            }
            LogEvent::Prune { dir, max_files } => prune_dir(&dir, max_files),
            LogEvent::Flush(ack) => {
                let _ = ack.send(());
            }
        }
    }
}

fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: volatile write into this buffer's own allocation.
        unsafe { std::ptr::write_volatile(byte, 0u8) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Mandatory secret scrubbing, the active privacy options (local paths, optional trainer name)
/// and a 64 KiB cap, applied before anything reaches the sealed payload.
fn scrub_text(text: &str, privacy: &PrivacyOptions) -> String {
    let active = crate::ai_security::active_turn_secret_vault(&[]);
    let redacted = crate::ai_security::redact_with_active_secrets(text, &active);
    let cleaned = privacy.apply(&redacted);
    if cleaned.chars().count() <= MAX_ENTRY_CHARS {
        cleaned
    } else {
        let mut truncated: String = cleaned.chars().take(MAX_ENTRY_CHARS).collect();
        truncated.push('…');
        truncated
    }
}

fn scrub_entry(entry: &mut ChatLogEntry, privacy: &PrivacyOptions) {
    entry.text = scrub_text(&entry.text, privacy);
    if let Some(detail) = entry.error_detail.as_mut() {
        *detail = scrub_text(detail, privacy);
    }
    if let Some(tool) = entry.tool_name.as_mut() {
        *tool = scrub_text(tool, privacy);
    }
    if let Some(code) = entry.error_code.as_mut() {
        *code = scrub_text(code, privacy);
    }
    for attachment in &mut entry.attachments {
        attachment.name = scrub_text(&attachment.name, privacy);
        attachment.mime = scrub_text(&attachment.mime, privacy);
    }
}

fn ensure_dir(dir: &Path) -> Result<(), String> {
    if crate::win32::is_reparse_point(dir) {
        return Err("chat log folder is a link or reparse point".into());
    }
    std::fs::create_dir_all(dir).map_err(|err| format!("create folder: {err}"))?;
    crate::win32::restrict_dir_to_current_user(dir).map_err(|err| format!("ACL: {err}"))?;
    Ok(())
}

fn new_record(args: &AppendArgs) -> ChatLogRecord {
    let timestamp = args.entry.timestamp_utc;
    ChatLogRecord {
        version: CURRENT_VERSION,
        conv_id: args.conv_id.clone(),
        created_at: if args.created_at > 0 {
            args.created_at
        } else {
            timestamp
        },
        updated_at: timestamp,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        backend: args.backend.clone(),
        model: args.model.clone(),
        entries: Vec::new(),
    }
}

fn mac_input(conv_id: &str, updated_at: u64, payload_b64: &str) -> String {
    format!(
        "{SEALED_FORMAT}\n{SEALED_VERSION}\n{SEALED_CIPHER}\n{conv_id}\n{updated_at}\n{payload_b64}"
    )
}

fn compute_mac(mac_key: &[u8], conv_id: &str, updated_at: u64, payload_b64: &str) -> String {
    crate::ai_security::hmac_sha256_hex(
        mac_key,
        mac_input(conv_id, updated_at, payload_b64).as_bytes(),
    )
}

/// Seals the plaintext JSON with the current Windows user's DPAPI key, authenticates the
/// envelope with HMAC-SHA256 and zeroizes the plaintext. The caller scrubs the record first.
fn seal_record(record: &ChatLogRecord) -> Result<SealedChatLogEnvelope, String> {
    let mut mac_key = crate::ai_security::chat_log_mac_key()?;
    let mut plain = serde_json::to_vec(record).map_err(|err| err.to_string())?;
    let sealed = crate::win32::protect_secret(&plain, CHAT_LOG_DPAPI_ENTROPY);
    zeroize_bytes(&mut plain);
    let sealed = sealed?;
    let payload_b64 = crate::base64_util::encode(&sealed);
    let mac = compute_mac(&mac_key, &record.conv_id, record.updated_at, &payload_b64);
    zeroize_bytes(&mut mac_key);
    Ok(SealedChatLogEnvelope {
        format: SEALED_FORMAT.to_string(),
        version: SEALED_VERSION,
        conv_id: record.conv_id.clone(),
        updated_at: record.updated_at,
        cipher: SEALED_CIPHER.to_string(),
        payload_b64,
        mac,
    })
}

/// Verifies the format, version, cipher and HMAC (in constant time) before spending DPAPI on the
/// payload, then decrypts, parses and zeroizes the plaintext buffer.
fn open_envelope(
    envelope: &SealedChatLogEnvelope,
    expected_conv_id: Option<&str>,
) -> Result<ChatLogRecord, ChatLogSecurityError> {
    if envelope.format != SEALED_FORMAT
        || envelope.version != SEALED_VERSION
        || envelope.cipher != SEALED_CIPHER
    {
        return Err(ChatLogSecurityError::UnsupportedFormat);
    }
    let mut mac_key = crate::ai_security::chat_log_mac_key()
        .map_err(|_| ChatLogSecurityError::DecryptFailed)?;
    let expected_mac =
        compute_mac(&mac_key, &envelope.conv_id, envelope.updated_at, &envelope.payload_b64);
    zeroize_bytes(&mut mac_key);
    if !crate::ai_security::ct_eq(expected_mac.as_bytes(), envelope.mac.as_bytes()) {
        return Err(ChatLogSecurityError::Tampered);
    }
    if let Some(expected) = expected_conv_id
        && envelope.conv_id != expected
    {
        return Err(ChatLogSecurityError::Tampered);
    }
    let blob = crate::base64_util::decode(&envelope.payload_b64, MAX_PAYLOAD_B64_BYTES)
        .ok_or(ChatLogSecurityError::DecryptFailed)?;
    let mut plain = crate::win32::unprotect_secret(&blob, CHAT_LOG_DPAPI_ENTROPY)
        .map_err(|_| ChatLogSecurityError::DecryptFailed)?;
    let parsed = serde_json::from_slice::<ChatLogRecord>(&plain);
    zeroize_bytes(&mut plain);
    let record = parsed.map_err(|_| ChatLogSecurityError::DecryptFailed)?;
    if record.conv_id != envelope.conv_id {
        return Err(ChatLogSecurityError::Tampered);
    }
    Ok(record)
}

fn load_for_append(path: &Path, args: &AppendArgs) -> Result<ChatLogRecord, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(new_record(args));
        }
        Err(error) => return Err(format!("read chat log: {error}")),
    };
    match serde_json::from_str::<SealedChatLogEnvelope>(&text) {
        Ok(envelope) => open_envelope(&envelope, Some(&args.conv_id))
            .map_err(|error| format!("refused chat log: {error}")),
        Err(_) => {
            // Legacy Phase 8 plaintext records are never trusted on read, but the next append
            // migrates one into the sealed format after scrubbing every entry.
            let mut legacy: ChatLogRecord = serde_json::from_str(&text)
                .map_err(|_| "chat log file is not a sealed log or a legacy record".to_string())?;
            if legacy.conv_id != args.conv_id {
                return Err("chat log id mismatch".into());
            }
            for entry in &mut legacy.entries {
                scrub_entry(entry, &args.privacy);
            }
            Ok(legacy)
        }
    }
}

fn append_entry(args: &AppendArgs) -> Result<(), String> {
    if !is_safe_id(&args.conv_id) {
        return Err("invalid conversation id".into());
    }
    let dir = &args.dir;
    ensure_dir(dir)?;
    let path = dir.join(format!("{}{FILE_SUFFIX}", args.conv_id));
    if crate::win32::is_reparse_point(&path) {
        return Err("chat log file is a link or reparse point".into());
    }
    let mut record = load_for_append(&path, args)?;
    if record.conv_id != args.conv_id {
        return Err("chat log id mismatch".into());
    }
    if !args.backend.is_empty() {
        record.backend = args.backend.clone();
    }
    if !args.model.is_empty() {
        record.model = args.model.clone();
    }
    let mut entry = args.entry.clone();
    scrub_entry(&mut entry, &args.privacy);
    record.updated_at = record.updated_at.max(entry.timestamp_utc);
    record.entries.push(entry);
    let envelope = seal_record(&record)?;
    let bytes = serde_json::to_vec(&envelope).map_err(|err| err.to_string())?;
    crate::settings::write_atomic_bytes(&path, &bytes)?;
    prune_dir(dir, args.max_files);
    Ok(())
}

fn read_updated_at(path: &Path) -> u64 {
    let Ok(text) = std::fs::read_to_string(path) else {
        return 0;
    };
    if let Ok(envelope) = serde_json::from_str::<SealedChatLogEnvelope>(&text) {
        return if envelope.format == SEALED_FORMAT {
            envelope.updated_at
        } else {
            0
        };
    }
    serde_json::from_str::<ChatLogRecord>(&text).map_or(0, |record| record.updated_at)
}

fn collect_log_files(dir: &Path) -> Vec<(PathBuf, u64, u64)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if crate::win32::is_reparse_point(&path) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.ends_with(FILE_SUFFIX) {
            continue;
        }
        let len = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
        out.push((path.clone(), read_updated_at(&path), len));
    }
    out
}

fn prune_dir(dir: &Path, max_files: usize) {
    if crate::win32::is_reparse_point(dir) || !dir.exists() {
        return;
    }
    let max_files = max_files.max(1) as usize;
    let mut files = collect_log_files(dir);
    files.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let mut total: u64 = files.iter().map(|(_, _, len)| *len).sum();
    while !files.is_empty() && (files.len() > max_files || total > MAX_TOTAL_BYTES) {
        let (path, _, len) = files.remove(0);
        if std::fs::remove_file(&path).is_err() {
            break;
        }
        total = total.saturating_sub(len);
    }
}

/// Queues one log entry for the background writer. No-op (and zero disk I/O) unless the user
/// enabled local chat logging in Settings.
pub(crate) fn log_entry(
    conv_id: &str,
    created_at: u64,
    backend: &str,
    model: &str,
    entry: ChatLogEntry,
    privacy: &PrivacyOptions,
) {
    if !enabled() {
        return;
    }
    let Some(dir) = dir() else {
        return;
    };
    let args = AppendArgs {
        dir,
        conv_id: conv_id.to_string(),
        created_at,
        backend: backend.to_string(),
        model: model.to_string(),
        entry,
        max_files: max_files(),
        privacy: privacy.clone(),
    };
    let _ = writer().send(LogEvent::Append(Box::new(args)));
}

/// Asks the background writer to prune saved logs to `max_files`.
pub(crate) fn prune_now(max_files: usize) {
    if let Some(dir) = dir() {
        let _ = writer().send(LogEvent::Prune {
            dir,
            max_files: max_files.max(1) as usize,
        });
    }
}

/// Waits (bounded) until every log event sent before this call has been written.
pub(crate) fn flush_blocking(timeout: Duration) {
    let Some(tx) = WRITER.get() else {
        return;
    };
    let (ack_tx, ack_rx) = sync_channel::<()>(0);
    if tx.send(LogEvent::Flush(ack_tx)).is_ok() {
        let _ = ack_rx.recv_timeout(timeout);
    }
}

/// Reads one sealed log record, rejecting unsafe ids, links, plaintext legacy files and tampered
/// envelopes. `Ok(None)` means no such log exists yet.
fn read_record_checked(conv_id: &str) -> Result<Option<ChatLogRecord>, ChatLogSecurityError> {
    if !is_safe_id(conv_id) {
        return Ok(None);
    }
    let Some(dir) = dir() else {
        return Ok(None);
    };
    if crate::win32::is_reparse_point(&dir) {
        return Err(ChatLogSecurityError::ReparsePointRejected);
    }
    let path = dir.join(format!("{conv_id}{FILE_SUFFIX}"));
    if crate::win32::is_reparse_point(&path) {
        return Err(ChatLogSecurityError::ReparsePointRejected);
    }
    if !path.exists() {
        return Ok(None);
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Ok(None),
    };
    let envelope: SealedChatLogEnvelope = serde_json::from_str(&text)
        .map_err(|_| ChatLogSecurityError::UnsupportedFormat)?;
    open_envelope(&envelope, Some(conv_id)).map(Some)
}

/// Reads one saved log record, rejecting unsafe ids, links and tampered files.
#[cfg(test)]
pub(crate) fn read_record(conv_id: &str) -> Option<ChatLogRecord> {
    read_record_checked(conv_id).ok().flatten()
}

#[derive(Serialize)]
struct ChatLogExport<'a> {
    export_mode: &'static str,
    #[serde(flatten)]
    record: &'a ChatLogRecord,
}

/// Strips every chat message body while keeping ids, timestamps, backend/model, tool names and
/// scrubbed error diagnostics for public bug reports.
fn ids_and_errors_record(record: &ChatLogRecord, privacy: &PrivacyOptions) -> ChatLogRecord {
    let mut out = record.clone();
    for entry in &mut out.entries {
        if entry.kind == ChatLogKind::Error {
            entry.text = scrub_text(&entry.text, privacy);
        } else {
            entry.text.clear();
        }
        entry.attachments.clear();
        if let Some(tool) = entry.tool_name.as_mut() {
            *tool = scrub_text(tool, privacy);
        }
        if let Some(code) = entry.error_code.as_mut() {
            *code = scrub_text(code, privacy);
        }
        if let Some(detail) = entry.error_detail.as_mut() {
            *detail = scrub_text(detail, privacy);
        }
    }
    out
}

fn full_redacted_record(record: &ChatLogRecord, privacy: &PrivacyOptions) -> ChatLogRecord {
    let mut out = record.clone();
    for entry in &mut out.entries {
        scrub_entry(entry, privacy);
    }
    out
}

/// A readable JSON report of one conversation's sealed log under `mode`. `Ok(None)` means no log
/// exists yet; `Err` reports tampering, a link or a file that cannot be authenticated/decrypted.
pub(crate) fn export_report(
    conv_id: &str,
    mode: ChatLogExportMode,
    privacy: &PrivacyOptions,
) -> Result<Option<String>, ChatLogSecurityError> {
    let Some(record) = read_record_checked(conv_id)? else {
        return Ok(None);
    };
    let prepared = match mode {
        ChatLogExportMode::IdsAndErrorsOnly => ids_and_errors_record(&record, privacy),
        ChatLogExportMode::FullRedactedTranscript => full_redacted_record(&record, privacy),
    };
    let export = ChatLogExport {
        export_mode: mode.key(),
        record: &prepared,
    };
    Ok(serde_json::to_string_pretty(&export).ok())
}

/// Replaces the chat log integrity key and deletes the old logs, which can no longer verify.
pub(crate) fn rotate_key_and_clear() -> Result<usize, String> {
    let (removed, _) = stats();
    if !clear_all() {
        return Err("could not delete the old chat logs".into());
    }
    crate::ai_security::rotate_chat_log_mac_key()?;
    Ok(removed)
}

/// Number of saved log files and their combined size in bytes.
pub(crate) fn stats() -> (usize, u64) {
    let Some(dir) = dir() else {
        return (0, 0);
    };
    let files = collect_log_files(&dir);
    let bytes = files.iter().map(|(_, _, len)| *len).sum();
    (files.len(), bytes)
}

/// Deletes every saved chat log file in the chat log folder.
pub(crate) fn clear_all() -> bool {
    let Some(dir) = dir() else {
        return true;
    };
    if !dir.exists() {
        return true;
    }
    if crate::win32::is_reparse_point(&dir) {
        return false;
    }
    let files = collect_log_files(&dir);
    let mut ok = true;
    for (path, _, _) in files {
        if std::fs::remove_file(path).is_err() {
            ok = false;
        }
    }
    ok
}

/// Creates (and restricts) the chat log directory for UI actions and returns its path.
pub(crate) fn ensure_dir_for_ui() -> Result<PathBuf, String> {
    let dir = dir().ok_or_else(|| "chat log folder is unavailable".to_string())?;
    ensure_dir(&dir)?;
    Ok(dir)
}

/// The chat log directory for display/session helpers, without requiring it to exist.
pub(crate) fn display_dir() -> String {
    dir()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "%APPDATA%\\UmaYu\\chat_logs".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "umayu_chat_log_{tag}_{}_{}",
            std::process::id(),
            now_secs()
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn strict_privacy() -> PrivacyOptions {
        PrivacyOptions {
            secrets: true,
            local_paths: true,
            trainer_name: Some("Sam Trainer".into()),
        }
    }

    fn log_path(logs: &Path, conv_id: &str) -> PathBuf {
        logs.join(format!("{conv_id}{FILE_SUFFIX}"))
    }

    fn read_envelope(path: &Path) -> SealedChatLogEnvelope {
        serde_json::from_str(&std::fs::read_to_string(path).expect("sealed file")).expect("envelope")
    }

    fn write_envelope(path: &Path, envelope: &SealedChatLogEnvelope) {
        std::fs::write(path, serde_json::to_vec(envelope).unwrap()).unwrap();
    }

    fn flip_char(text: &str) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        if let Some(last) = chars.last_mut() {
            *last = if *last == 'A' { 'B' } else { 'A' };
        }
        chars.into_iter().collect()
    }

    #[test]
    fn disabled_logging_writes_nothing() {
        let root = scratch("disabled");
        let logs = root.join("chat_logs");
        let _logs_dir = TestLogDir::redirect(&logs);
        let _settings = crate::settings::TestSettingsPath::redirect(&root.join("settings.json"));

        assert!(!enabled());
        log_entry(
            &crate::ask_history::new_conversation_id(),
            0,
            "claude_api",
            "claude-sonnet-5-5",
            ChatLogEntry::new("msg-1", ChatLogKind::User, "Should never be written"),
            &PrivacyOptions::default(),
        );
        flush_blocking(Duration::from_secs(1));
        assert_eq!(stats(), (0, 0));
        assert!(!logs.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn captures_scrubbed_entries_and_prunes_fifo() {
        let root = scratch("enabled");
        let logs = root.join("chat_logs");
        let _logs_dir = TestLogDir::redirect(&logs);
        let _settings = crate::settings::TestSettingsPath::redirect(&root.join("settings.json"));
        assert!(crate::settings::set(SETTING_ENABLED, json!(true)));
        assert!(crate::settings::set(SETTING_MAX_FILES, json!(10)));

        let fake_claude_a = concat!("sk-", "ant-abcdefghijklmnopqrstuvwxyz0123456789");
        let fake_claude_b = concat!("sk-", "ant-secretsecretsecretsecretsecret123456789");
        let fake_google = concat!("AIza", "SyA1234567890abcdefghijklmnopqrs");
        let base = now_secs().saturating_sub(200);
        let conv_id = "conv-1797587545-a1b2c3d4e5f6";
        let mut user = ChatLogEntry::new(
            "msg-1797587545-010203040506",
            ChatLogKind::User,
            format!("Plan for Sam Trainer from %USERPROFILE%\\notes with key {fake_claude_a} and Bearer abcdef0123456789"),
        );
        user.timestamp_utc = base + 100;
        user.attachments.push(ChatLogAttachment {
            name: "deck.png".into(),
            mime: "image/png".into(),
            bytes: 48_210,
        });
        log_entry(conv_id, base, "google_api", "gemini-3.8-flash", user, &strict_privacy());

        let mut error = ChatLogEntry::new(
            "msg-1797587552-0708090a0b0c",
            ChatLogKind::Error,
            format!("HTTP 429: {fake_google} refused"),
        );
        error.timestamp_utc = base + 101;
        error.error_code = Some("http_429".into());
        error.error_detail = Some(format!("token {fake_claude_b}"));
        log_entry(conv_id, base, "google_api", "gemini-3.8-flash", error, &strict_privacy());

        // Overflow the cap with older conversations; only the 10 newest files survive.
        for i in 0..12u64 {
            let id = crate::ask_history::new_conversation_id();
            let mut entry = ChatLogEntry::new(
                &crate::ask_history::new_turn_id(),
                ChatLogKind::Assistant,
                format!("Answer {i}"),
            );
            entry.timestamp_utc = base + i;
            log_entry(&id, base + i, "claude_api", "claude-sonnet-5-5", entry, &strict_privacy());
        }
        flush_blocking(Duration::from_secs(2));

        let (count, bytes) = stats();
        assert_eq!(count, 10);
        assert!(bytes > 0);

        let record = read_record(conv_id).expect("newest conversation survives pruning");
        assert_eq!(record.version, CURRENT_VERSION);
        assert_eq!(record.conv_id, conv_id);
        assert_eq!(record.backend, "google_api");
        assert_eq!(record.model, "gemini-3.8-flash");
        assert_eq!(record.entries.len(), 2);
        assert_eq!(record.entries[0].turn_id, "msg-1797587545-010203040506");
        assert_eq!(record.entries[0].kind, ChatLogKind::User);
        assert_eq!(record.entries[0].attachments.len(), 1);
        assert!(record.entries[0].text.contains("[REDACTED_SECRET]"));
        assert!(record.entries[0].text.contains("[TRAINER]"));
        assert!(record.entries[0].text.contains("<USER_HOME>"));
        assert!(record.entries[0].text.contains("\\notes"));
        assert_eq!(record.entries[1].kind, ChatLogKind::Error);
        assert_eq!(record.entries[1].error_code.as_deref(), Some("http_429"));

        let raw_file = std::fs::read_to_string(log_path(&logs, conv_id)).expect("sealed file");
        assert!(raw_file.contains(SEALED_FORMAT));
        assert!(raw_file.contains(SEALED_CIPHER));
        for leaked in [
            "Plan for Sam Trainer",
            "Sam Trainer",
            fake_claude_a,
            "Bearer abcdef0123456789",
            fake_google,
            fake_claude_b,
        ] {
            assert!(!raw_file.contains(leaked), "plaintext leaked to disk: {leaked}");
        }

        for mode in [
            ChatLogExportMode::IdsAndErrorsOnly,
            ChatLogExportMode::FullRedactedTranscript,
        ] {
            let report = export_report(conv_id, mode, &strict_privacy())
                .expect("export succeeds")
                .expect("report exports");
            for leaked in [
                fake_claude_a,
                "Bearer abcdef0123456789",
                fake_google,
                fake_claude_b,
                "Sam Trainer",
            ] {
                assert!(!report.contains(leaked), "secret leaked into report: {leaked}");
            }
        }
        let full = export_report(conv_id, ChatLogExportMode::FullRedactedTranscript, &strict_privacy())
            .expect("export succeeds")
            .expect("report exports");
        assert!(full.contains("[REDACTED_SECRET]"));
        assert!(full.contains("[TRAINER]"));
        assert!(full.contains("<USER_HOME>"));

        assert!(clear_all());
        assert_eq!(stats(), (0, 0));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prune_now_enforces_the_custom_cap() {
        let root = scratch("prune");
        let logs = root.join("chat_logs");
        let _logs_dir = TestLogDir::redirect(&logs);
        let _settings = crate::settings::TestSettingsPath::redirect(&root.join("settings.json"));

        for i in 0..12u64 {
            let id = crate::ask_history::new_conversation_id();
            let mut entry = ChatLogEntry::new(
                &crate::ask_history::new_turn_id(),
                ChatLogKind::Assistant,
                format!("Answer {i}"),
            );
            entry.timestamp_utc = 1_000 + i;
            let _ = writer().send(LogEvent::Append(Box::new(AppendArgs {
                dir: logs.clone(),
                conv_id: id,
                created_at: 1_000 + i,
                backend: "claude_api".into(),
                model: "claude-sonnet-5-5".into(),
                entry,
                max_files: 12,
                privacy: PrivacyOptions::default(),
            })));
        }
        flush_blocking(Duration::from_secs(2));
        assert_eq!(stats().0, 12);
        prune_now(4);
        flush_blocking(Duration::from_secs(2));
        assert_eq!(stats().0, 4);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn sealed_log_round_trips_and_hides_plaintext_on_disk() {
        let root = scratch("sealed");
        let logs = root.join("chat_logs");
        let _logs_dir = TestLogDir::redirect(&logs);
        let _settings = crate::settings::TestSettingsPath::redirect(&root.join("settings.json"));
        assert!(crate::settings::set(SETTING_ENABLED, json!(true)));

        let conv_id = "conv-1797587600-aa11bb22cc33";
        let mut user = ChatLogEntry::new(
            "msg-1797587600-111122223333",
            ChatLogKind::User,
            "My hidden prompt alpha-omega-42",
        );
        user.timestamp_utc = 1_000;
        let mut reply = ChatLogEntry::new(
            "msg-1797587601-444455556666",
            ChatLogKind::Assistant,
            "The secret reply zeta-980",
        );
        reply.timestamp_utc = 1_001;
        log_entry(conv_id, 1_000, "claude_api", "claude-sonnet-5-5", user, &strict_privacy());
        log_entry(conv_id, 1_000, "claude_api", "claude-sonnet-5-5", reply, &strict_privacy());
        flush_blocking(Duration::from_secs(2));

        let path = log_path(&logs, conv_id);
        let raw = std::fs::read_to_string(&path).expect("sealed file");
        for plaintext in ["My hidden prompt", "alpha-omega-42", "secret reply", "zeta-980"] {
            assert!(!raw.contains(plaintext), "plaintext on disk: {plaintext}");
        }
        let envelope = read_envelope(&path);
        assert_eq!(envelope.format, SEALED_FORMAT);
        assert_eq!(envelope.version, SEALED_VERSION);
        assert_eq!(envelope.conv_id, conv_id);
        assert_eq!(envelope.cipher, SEALED_CIPHER);
        assert_eq!(envelope.updated_at, 1_001);
        assert!(!envelope.mac.is_empty());

        let record = read_record(conv_id).expect("round trip decrypts");
        assert_eq!(record.entries.len(), 2);
        assert_eq!(record.entries[0].turn_id, "msg-1797587600-111122223333");
        assert_eq!(record.entries[0].text, "My hidden prompt alpha-omega-42");
        assert_eq!(record.entries[1].kind, ChatLogKind::Assistant);
        assert_eq!(record.entries[1].text, "The secret reply zeta-980");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn tampered_envelopes_fail_authentication_before_decryption() {
        let root = scratch("tamper");
        let logs = root.join("chat_logs");
        let _logs_dir = TestLogDir::redirect(&logs);
        let _settings = crate::settings::TestSettingsPath::redirect(&root.join("settings.json"));
        assert!(crate::settings::set(SETTING_ENABLED, json!(true)));

        let conv_id = "conv-1797587700-deadbeef1234";
        let entry = ChatLogEntry::new(
            "msg-1797587700-abcdefabcdef",
            ChatLogKind::Assistant,
            "Original reply",
        );
        log_entry(conv_id, 1_000, "claude_api", "claude-sonnet-5-5", entry, &strict_privacy());
        flush_blocking(Duration::from_secs(2));

        let path = log_path(&logs, conv_id);
        let original = read_envelope(&path);

        let mut bad_payload = original.clone();
        bad_payload.payload_b64 = flip_char(&bad_payload.payload_b64);
        write_envelope(&path, &bad_payload);
        assert_eq!(
            read_record_checked(conv_id),
            Err(ChatLogSecurityError::Tampered)
        );

        let mut bad_conv = original.clone();
        bad_conv.conv_id = "conv-1797587700-ffffffffffff".into();
        write_envelope(&path, &bad_conv);
        assert_eq!(
            read_record_checked(conv_id),
            Err(ChatLogSecurityError::Tampered)
        );

        let mut bad_mac = original.clone();
        bad_mac.mac = flip_char(&bad_mac.mac);
        write_envelope(&path, &bad_mac);
        assert_eq!(
            read_record_checked(conv_id),
            Err(ChatLogSecurityError::Tampered)
        );

        // A well-authenticated envelope whose DPAPI blob is garbage reaches DPAPI and fails there.
        let key = crate::ai_security::chat_log_mac_key().expect("test key");
        let garbage_b64 = crate::base64_util::encode(b"not a dpapi blob");
        let garbage = SealedChatLogEnvelope {
            format: SEALED_FORMAT.into(),
            version: SEALED_VERSION,
            conv_id: conv_id.into(),
            updated_at: 1_000,
            cipher: SEALED_CIPHER.into(),
            mac: compute_mac(&key, conv_id, 1_000, &garbage_b64),
            payload_b64: garbage_b64,
        };
        write_envelope(&path, &garbage);
        assert_eq!(
            read_record_checked(conv_id),
            Err(ChatLogSecurityError::DecryptFailed)
        );

        write_envelope(&path, &original);
        assert!(read_record_checked(conv_id).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_plaintext_logs_are_rejected_and_migrated_on_append() {
        let root = scratch("legacy");
        let logs = root.join("chat_logs");
        let _logs_dir = TestLogDir::redirect(&logs);
        let _settings = crate::settings::TestSettingsPath::redirect(&root.join("settings.json"));
        assert!(crate::settings::set(SETTING_ENABLED, json!(true)));
        std::fs::create_dir_all(&logs).unwrap();

        let conv_id = "conv-1797587800-0a1b2c3d4e5f";
        let legacy = ChatLogRecord {
            version: CURRENT_VERSION,
            conv_id: conv_id.into(),
            created_at: 1_000,
            updated_at: 1_001,
            app_version: "0.8.2".into(),
            backend: "claude_api".into(),
            model: "claude-sonnet-5-5".into(),
            entries: vec![ChatLogEntry::new(
                "msg-legacy-1",
                ChatLogKind::User,
                concat!("old plaintext with key ", "sk-", "ant-abcdefghijklmnopqrstuvwxyz0123456789"),
            )],
        };
        let path = log_path(&logs, conv_id);
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();

        assert_eq!(
            read_record_checked(conv_id),
            Err(ChatLogSecurityError::UnsupportedFormat)
        );

        let fresh = ChatLogEntry::new("msg-fresh-1", ChatLogKind::Assistant, "new reply");
        log_entry(conv_id, 1_000, "claude_api", "claude-sonnet-5-5", fresh, &strict_privacy());
        flush_blocking(Duration::from_secs(2));

        let envelope = read_envelope(&path);
        assert_eq!(envelope.format, SEALED_FORMAT);
        let record = read_record(conv_id).expect("migrated and sealed");
        assert_eq!(record.entries.len(), 2);
        assert_eq!(record.entries[0].turn_id, "msg-legacy-1");
        assert!(record.entries[0].text.contains("[REDACTED_SECRET]"));
        assert_eq!(record.entries[1].text, "new reply");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ids_and_errors_export_strips_transcripts_but_keeps_diagnostics() {
        let root = scratch("export");
        let logs = root.join("chat_logs");
        let _logs_dir = TestLogDir::redirect(&logs);
        let _settings = crate::settings::TestSettingsPath::redirect(&root.join("settings.json"));
        assert!(crate::settings::set(SETTING_ENABLED, json!(true)));

        let conv_id = "conv-1797587900-112233445566";
        let mut user = ChatLogEntry::new(
            "msg-1797587900-aaaaaaaabbbb",
            ChatLogKind::User,
            "Private question text QQQ",
        );
        user.timestamp_utc = 2_000;
        let mut reply = ChatLogEntry::new(
            "msg-1797587901-ccccccccdddd",
            ChatLogKind::Assistant,
            "Private reply text RRR",
        );
        reply.timestamp_utc = 2_001;
        let fake_claude = concat!("sk-", "ant-abcdefghijklmnopqrstuvwxyz0123456789");
        let mut error = ChatLogEntry::new(
            "msg-1797587902-eeeeeeeeffff",
            ChatLogKind::Error,
            format!("HTTP 500: upstream exploded {fake_claude}"),
        );
        error.timestamp_utc = 2_002;
        error.error_code = Some("http_500".into());
        error.error_detail = Some("stack details".into());
        log_entry(conv_id, 2_000, "claude_api", "claude-sonnet-5-5", user, &strict_privacy());
        log_entry(conv_id, 2_000, "claude_api", "claude-sonnet-5-5", reply, &strict_privacy());
        log_entry(conv_id, 2_000, "claude_api", "claude-sonnet-5-5", error, &strict_privacy());
        flush_blocking(Duration::from_secs(2));

        let public = export_report(conv_id, ChatLogExportMode::IdsAndErrorsOnly, &strict_privacy())
            .expect("export succeeds")
            .expect("report exports");
        let parsed: serde_json::Value = serde_json::from_str(&public).unwrap();
        assert_eq!(parsed["export_mode"], "ids_and_errors_only");
        assert_eq!(parsed["conv_id"], conv_id);
        assert_eq!(parsed["backend"], "claude_api");
        assert_eq!(parsed["model"], "claude-sonnet-5-5");
        assert!(!public.contains("Private question text"));
        assert!(!public.contains("Private reply text"));
        assert!(!public.contains(fake_claude));
        assert!(public.contains("msg-1797587900-aaaaaaaabbbb"));
        assert!(public.contains("msg-1797587901-ccccccccdddd"));
        assert!(public.contains("msg-1797587902-eeeeeeeeffff"));
        assert!(public.contains("http_500"));
        assert!(public.contains("HTTP 500: upstream exploded"));
        assert!(public.contains("[REDACTED_SECRET]"));
        let entries = parsed["entries"].as_array().unwrap();
        assert_eq!(entries[0]["text"], "");
        assert_eq!(entries[1]["text"], "");
        assert_eq!(entries[2]["kind"], "error");

        let full = export_report(conv_id, ChatLogExportMode::FullRedactedTranscript, &strict_privacy())
            .expect("export succeeds")
            .expect("report exports");
        assert!(full.contains("Private question text QQQ"));
        assert!(full.contains("Private reply text RRR"));
        assert!(!full.contains(fake_claude));
        let _ = std::fs::remove_dir_all(root);
    }
}
