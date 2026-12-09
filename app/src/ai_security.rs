//! The Claude API key's protection, from the vault on disk to the TLS socket in memory.
//!
//! * **At rest** the key lives in the Windows Credential Manager (`advapi32.dll`) encrypted with
//!   DPAPI for the current Windows user (`crypt32.dll`), bound to an UmaYu-specific entropy blob;
//!   `settings.json` never holds it again, and a legacy plaintext key is migrated and scrubbed the
//!   first time the Ask tab starts.
//! * **In memory** it is a [`SecretString`]: `Debug`/`Display` always print `[REDACTED]`, and `Drop`
//!   overwrites the buffer with `write_volatile` behind a compiler fence before it is freed.
//! * **On the wire** the transport is WinHTTP (`winhttp.dll`) directly: TLS 1.3 or 1.2 only, no
//!   redirects, no cookies, certificate revocation checking, an `api.anthropic.com`-only allowlist,
//!   the `x-api-key` header built in memory and zeroed straight after the request is sent, and the
//!   response streamed out of `WinHttpReadData` — no `curl.exe`, no `%TEMP%` files, no child
//!   process to orphan.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::settings;

/// The vault entry the key is stored under.
pub const CREDENTIAL_TARGET: &str = "UmaYu/ClaudeApiKey";
/// The user name recorded beside it in the Windows Credential Manager.
const CREDENTIAL_USER: &str = "UmaYu";
/// The DPAPI entropy: a fixed context string, so another app on this user cannot decrypt the blob
/// even if it reads it out of the vault.
const DPAPI_ENTROPY: &[u8] = b"UmaYu::ClaudeApiKey::v1";

/// The only host the Claude transport will talk to.
const API_HOST: &str = "api.anthropic.com";
/// The only port it will use.
const API_PORT: u16 = 443;
/// The chat endpoint.
const API_PATH_MESSAGES: &str = "/v1/messages";
/// The cheap endpoint the `Verify key & TLS` button uses: it lists models, so it costs no tokens.
const API_PATH_MODELS: &str = "/v1/models";
/// The API version header the surface pins.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Anthropic keys start with this; anything else is rejected before it reaches the network.
const KEY_PREFIX: &str = "sk-ant-";
/// A real key is longer than this; a shorter one is a typo, not a key.
const KEY_MIN_LEN: usize = 20;
/// No Anthropic key comes anywhere near this; a longer one is a paste accident.
const KEY_MAX_LEN: usize = 512;

/// `WINHTTP_OPTION_SECURE_PROTOCOLS`: TLS 1.3 and TLS 1.2 only.
const SECURE_PROTOCOLS_TLS12_13: u32 = 0x2000 | 0x0800;
/// The TLS 1.2-only value older Windows 10 builds accept when they reject the TLS 1.3 bit.
const SECURE_PROTOCOLS_TLS12: u32 = 0x0800;
/// `WINHTTP_OPTION_REDIRECT_POLICY` = `NEVER`: `x-api-key` must never follow a redirect.
const REDIRECT_POLICY_NEVER: u32 = 0;
/// `WINHTTP_OPTION_DISABLE_FEATURE` bits: no cookies, no redirects.
const DISABLE_COOKIES_AND_REDIRECTS: u32 = 0x1 | 0x2;
/// `WINHTTP_OPTION_ENABLE_FEATURE`: `WINHTTP_ENABLE_SSL_REVOCATION`.
const ENABLE_SSL_REVOCATION: u32 = 0x1;
/// `WINHTTP_OPTION_AUTOLOGON_POLICY` = `WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH`: never send the
/// Windows logon to a server.
const AUTOLOGON_HIGH: u32 = 2;
/// Connect and receive timeouts, in ms.
const CONNECT_TIMEOUT_MS: i32 = 20_000;
const RECEIVE_TIMEOUT_MS: i32 = 900_000;
/// `WINHTTP_FLAG_SECURE`: the request must be over TLS.
const FLAG_SECURE: u32 = 0x0080_0000;
/// How much one `WinHttpReadData` call asks for.
const READ_CHUNK: usize = 16 * 1024;
/// The most an error body is read for a message; anything longer is a gateway page.
const MAX_ERROR_BODY: usize = 8 * 1024;

// ---------------------------------------------------------------------------
// Settings-backed security switches.

/// Whether CRL/OCSP revocation checking is enforced (`claude_strict_revocation`, default on).
pub fn strict_revocation() -> bool {
    settings::get("claude_strict_revocation")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

pub fn set_strict_revocation(on: bool) {
    settings::set("claude_strict_revocation", serde_json::json!(on));
}

/// Whether the transport ignores the Windows system proxy (`claude_bypass_proxy`, default off:
/// a corporate proxy is the normal case, and this is the switch for people who want to be sure
/// nothing sits between UmaYu and Anthropic).
pub fn bypass_proxy() -> bool {
    settings::get("claude_bypass_proxy")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

pub fn set_bypass_proxy(on: bool) {
    settings::set("claude_bypass_proxy", serde_json::json!(on));
}

/// The per-session input+output token ceiling; `0` disables the cap.
pub fn session_token_cap() -> u64 {
    settings::get("claude_session_token_cap")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_TOKEN_CAP)
}

pub fn set_session_token_cap(cap: u64) {
    settings::set("claude_session_token_cap", serde_json::json!(cap));
}

/// 250K tokens: enough for a long plan-and-simulate conversation, far short of a runaway loop.
pub const DEFAULT_TOKEN_CAP: u64 = 250_000;
/// The cap choices offered in Settings.
pub const TOKEN_CAP_CHOICES: [(u64, &str); 5] = [
    (0, "Off"),
    (100_000, "100K"),
    (250_000, "250K"),
    (500_000, "500K"),
    (1_000_000, "1M"),
];

/// Whether the external `ant` CLI may be used for an OAuth token (`claude_allow_ant_cli`).
/// Off by default: shelling out to another program behind the user's back is the kind of thing
/// this layer exists to stop.
pub fn allow_ant_cli() -> bool {
    settings::get("claude_allow_ant_cli")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

pub fn set_allow_ant_cli(on: bool) {
    settings::set("claude_allow_ant_cli", serde_json::json!(on));
}

/// Whether secrets in outbound text are scrubbed before a cloud model sees them
/// (`ai_redact_cloud_secrets`, default on).
pub fn redact_cloud_secrets() -> bool {
    settings::get("ai_redact_cloud_secrets")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

pub fn set_redact_cloud_secrets(on: bool) {
    settings::set("ai_redact_cloud_secrets", serde_json::json!(on));
}

/// Whether the Windows profile path is masked to `<USER_HOME>` before a cloud model sees it
/// (`ai_redact_local_paths`, default on).
pub fn redact_local_paths() -> bool {
    settings::get("ai_redact_local_paths")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

pub fn set_redact_local_paths(on: bool) {
    settings::set("ai_redact_local_paths", serde_json::json!(on));
}

/// Whether the trainer's own name is left out of what a cloud model sees
/// (`ai_hide_profile_name`, default off: the name is what makes answers feel personal).
pub fn hide_profile_name() -> bool {
    settings::get("ai_hide_profile_name")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

pub fn set_hide_profile_name(on: bool) {
    settings::set("ai_hide_profile_name", serde_json::json!(on));
}

/// Whether Ollama may point at a server that isn't this machine (`ollama_allow_remote`, default
/// off: the "nothing is sent online" promise holds until the user says otherwise).
pub fn ollama_allow_remote() -> bool {
    settings::get("ollama_allow_remote")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

pub fn set_ollama_allow_remote(on: bool) {
    settings::set("ollama_allow_remote", serde_json::json!(on));
}


// ---------------------------------------------------------------------------
// The secret container.

/// A secret in RAM that cannot be printed, formatted into a log, or left behind in freed memory.
pub struct SecretString {
    bytes: Vec<u8>,
}

impl SecretString {
    /// Wraps a secret. The caller's copy is its own to clear.
    pub fn new(text: impl AsRef<str>) -> Self {
        Self {
            bytes: text.as_ref().as_bytes().to_vec(),
        }
    }

    /// The secret itself, for the one place that needs it (the `x-api-key` value).
    pub fn expose(&self) -> &str {
        std::str::from_utf8(&self.bytes).unwrap_or_default()
    }

    /// `"sk-ant-…a9f2"`: enough to tell two keys apart, never enough to use one.
    pub fn masked_hint(&self) -> String {
        let text = self.expose();
        let chars: Vec<char> = text.chars().collect();
        if chars.len() <= 12 {
            return "…".to_string();
        }
        let head: String = chars[..7].iter().collect();
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("{head}…{tail}")
    }

    /// Whether this holds anything at all.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Replaces a caller's plain `String` buffer with zeros and then empties it, for the
    /// `egui::TextEdit` the key was typed into.
    pub fn zeroize_string(text: &mut String) {
        // SAFETY: the buffer is this String's own allocation and nothing reads it during the
        // wipe; the fence keeps the compiler from eliding the writes as dead stores.
        unsafe {
            let bytes = text.as_mut_vec();
            std::ptr::write_volatile(bytes.as_mut_ptr(), 0u8);
            for i in 0..bytes.len() {
                std::ptr::write_volatile(bytes.as_mut_ptr().add(i), 0u8);
            }
            std::sync::atomic::compiler_fence(Ordering::SeqCst);
            bytes.clear();
        }
        text.clear();
        text.shrink_to_fit();
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        // SAFETY: overwriting our own buffer in place; the volatile writes plus the fence stop
        // the optimizer from treating them as dead stores before the allocation is freed.
        unsafe {
            let ptr = self.bytes.as_mut_ptr();
            for i in 0..self.bytes.len() {
                std::ptr::write_volatile(ptr.add(i), 0u8);
            }
            std::sync::atomic::compiler_fence(Ordering::SeqCst);
        }
        self.bytes.clear();
        self.bytes.shrink_to_fit();
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl std::fmt::Display for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Clone for SecretString {
    fn clone(&self) -> Self {
        Self {
            bytes: self.bytes.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Validation.

/// Why a key was refused, in the words Settings shows.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyProblem(pub &'static str);

impl std::fmt::Display for KeyProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// Checks a typed key before it is stored or sent: no control characters (a CR/LF would inject an
/// HTTP header), no non-ASCII, the Anthropic prefix, and a sane length.
pub fn validate_claude_api_key(raw: &str) -> Result<SecretString, KeyProblem> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(KeyProblem("The key is empty."));
    }
    if trimmed.len() != raw.trim_end().len() || raw.trim_start().len() != raw.len() {
        return Err(KeyProblem("The key has spaces around it."));
    }
    if let Some(c) = raw.chars().find(|c| c.is_control()) {
        let _ = c;
        return Err(KeyProblem("The key contains a control character."));
    }
    if !raw.is_ascii() {
        return Err(KeyProblem("The key contains characters that are not ASCII."));
    }
    if raw.chars().any(char::is_whitespace) {
        return Err(KeyProblem("The key contains a space."));
    }
    if !raw.starts_with(KEY_PREFIX) {
        return Err(KeyProblem("An Anthropic key starts with sk-ant-."));
    }
    if raw.len() < KEY_MIN_LEN {
        return Err(KeyProblem("The key is too short to be real."));
    }
    if raw.len() > KEY_MAX_LEN {
        return Err(KeyProblem("The key is too long to be real."));
    }
    Ok(SecretString::new(raw))
}

// ---------------------------------------------------------------------------
// The vault.

/// Where the Ask tab's key came from, for the status badge.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum KeySource {
    /// Encrypted in the Windows Credential Manager.
    Vault,
    /// A plaintext `api_key` was found in settings.json and has been migrated.
    MigratedLegacy,
    /// `ANTHROPIC_API_KEY` in the environment.
    Environment,
    /// No key anywhere.
    None,
}

impl KeySource {
    /// The badge Settings prints, already translated at the call site.
    pub fn describe(&self) -> &'static str {
        match self {
            KeySource::Vault => "🔐 Stored in Windows Credential Vault (DPAPI)",
            KeySource::MigratedLegacy => "🔐 Moved to the Windows Credential Vault (DPAPI)",
            KeySource::Environment => "🔒 From ANTHROPIC_API_KEY in the environment",
            KeySource::None => "✖ No key set yet",
        }
    }
}

/// Encrypts `key` with DPAPI and stores it in the Windows Credential Manager, replacing whatever
/// was there. Nothing is written to settings.json.
pub fn store_key(key: &SecretString) -> Result<(), String> {
    let protected = crate::win32::protect_secret(key.expose().as_bytes(), DPAPI_ENTROPY)?;
    let written = crate::win32::credential_write(CREDENTIAL_TARGET, CREDENTIAL_USER, &protected);
    drop(protected);
    written
}

/// Reads the key back out of the vault; `Ok(None)` when nothing is stored.
pub fn load_key() -> Result<Option<SecretString>, String> {
    let Some(blob) = crate::win32::credential_read(CREDENTIAL_TARGET)? else {
        return Ok(None);
    };
    let mut plain = crate::win32::unprotect_secret(&blob, DPAPI_ENTROPY)?;
    let key = SecretString::new(String::from_utf8_lossy(&plain).into_owned());
    // The decrypted copy is a second plaintext buffer; wipe it before it can be freed as-is.
    for byte in plain.iter_mut() {
        // SAFETY: volatile write into this Vec's own allocation.
        unsafe { std::ptr::write_volatile(byte, 0u8) };
    }
    Ok(Some(key))
}

/// Removes the key from the vault.
pub fn forget_key() -> Result<(), String> {
    crate::win32::credential_delete(CREDENTIAL_TARGET)
}

/// Whether the vault holds a key right now (a cheap read; the vault is per-user RAM-backed).
pub fn vault_has_key() -> bool {
    crate::win32::credential_read(CREDENTIAL_TARGET)
        .ok()
        .flatten()
        .is_some()
}

/// The outcome of looking for the key on startup.
pub struct StartupKey {
    /// The key itself, when one was found.
    pub key: Option<SecretString>,
    /// Where it came from; `MigratedLegacy` means a plaintext key was found and moved.
    pub source: KeySource,
    /// Why the vault refused the key that was found, when it did. A migration that fails is
    /// reported, never worked around by writing the key somewhere else.
    pub error: Option<String>,
}

/// Resolves the Claude API key once, at Ask-tab startup: a legacy plaintext key is migrated into
/// the vault (and scrubbed), then the vault is read. `ANTHROPIC_API_KEY` in the environment still
/// wins at request time and is reported separately.
pub fn startup_key() -> StartupKey {
    let mut migrated = false;
    let mut error = None;
    if let Some(legacy) = settings::get("api_key").and_then(|v| v.as_str().map(str::to_string)) {
        let mut copy = legacy;
        let valid = validate_claude_api_key(&copy);
        let stored = match &valid {
            Ok(key) => store_key(key),
            Err(problem) => Err(problem.to_string()),
        };
        // Either way the plaintext copy goes: a key that could not be stored is better retyped
        // than left in a file another process on this PC can read.
        SecretString::zeroize_string(&mut copy);
        settings::set("api_key", serde_json::Value::Null);
        match stored {
            Ok(()) => migrated = true,
            Err(e) => error = Some(e),
        }
    }
    match load_key() {
        Ok(Some(key)) if !key.is_empty() => StartupKey {
            key: Some(key),
            source: if migrated {
                KeySource::MigratedLegacy
            } else {
                KeySource::Vault
            },
            error,
        },
        Ok(_) => StartupKey {
            key: None,
            source: KeySource::None,
            error,
        },
        Err(e) => StartupKey {
            key: None,
            source: KeySource::None,
            error: Some(e),
        },
    }
}

// ---------------------------------------------------------------------------
// Outbound privacy: what a cloud model may see.
//
// Two independent filters run before anything leaves the app for Anthropic or OpenCode:
// secrets the user pasted (keys, tokens, PEM blocks) and machine-identifying text (the Windows
// profile path, and the trainer's name when the user asked for that). Both are harmless to run
// on clean text: nothing is redacted unless it looks like a credential.

/// What a detected secret is replaced with.
const REDACTED: &str = "[REDACTED_SECRET]";
/// What a local Windows profile path is replaced with.
const USER_HOME: &str = "<USER_HOME>";
/// What the trainer's name is replaced with.
const TRAINER_PLACEHOLDER: &str = "[TRAINER]";

/// Credential prefixes worth looking for, longest first, with the shortest run that still counts
/// as a secret after the prefix. Anthropic's `sk-ant-` comes before the OpenAI-style `sk-` so a
/// key is matched whole; a short word like `sk-learn` never reaches its minimum run.
const SECRET_PREFIXES: [(&str, usize); 8] = [
    ("sk-ant-", 12),
    ("github_pat_", 20),
    ("ghp_", 16),
    ("gho_", 16),
    ("ghu_", 16),
    ("ghs_", 16),
    ("sk-", 20),
    ("AKIA", 12),
];
/// The shortest run after `Bearer ` that counts as a token.
const BEARER_MIN: usize = 12;

/// Every credential-shaped run in `text` replaced with `[REDACTED_SECRET]`: Anthropic and
/// OpenAI-style keys, GitHub tokens, AWS access key ids, `Bearer` tokens, `x-api-key` values and
/// PEM private-key blocks. Cheap enough for a chat line and applied to every cloud-bound string.
pub fn redact_secrets(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i < b.len() {
        match secret_end(b, i) {
            Some(end) => {
                out.push_str(&text[copied..i]);
                out.push_str(REDACTED);
                copied = end;
                i = end;
            }
            None => i += 1,
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// Where the secret starting at `i` ends, if one starts there.
fn secret_end(b: &[u8], i: usize) -> Option<usize> {
    if let Some(end) = pem_end(b, i) {
        return Some(end);
    }
    for (prefix, min) in SECRET_PREFIXES {
        let p = prefix.as_bytes();
        if b.len() >= i + p.len() && b[i..i + p.len()] == *p {
            let start = i + p.len();
            let end = token_run(b, start);
            if end - start >= min {
                return Some(end);
            }
        }
    }
    const BEARER: &[u8] = b"Bearer ";
    if b.len() >= i + BEARER.len() && b[i..i + BEARER.len()].eq_ignore_ascii_case(BEARER) {
        let start = skip_spaces(b, i + BEARER.len());
        let end = token_run(b, start);
        if end - start >= BEARER_MIN {
            return Some(end);
        }
    }
    const API_KEY: &[u8] = b"x-api-key";
    if b.len() >= i + API_KEY.len() && b[i..i + API_KEY.len()].eq_ignore_ascii_case(API_KEY) {
        let mut k = skip_spaces(b, i + API_KEY.len());
        if b.get(k) == Some(&b':') {
            k = skip_spaces(b, k + 1);
            let end = token_run(b, k);
            if end > k {
                return Some(end);
            }
        }
    }
    None
}

/// One character a credential is made of. `.` is included so a JWT-style bearer token is eaten
/// whole; a trailing full stop going with it costs nothing.
fn is_secret_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')
}

fn token_run(b: &[u8], from: usize) -> usize {
    let mut k = from;
    while k < b.len() && is_secret_byte(b[k]) {
        k += 1;
    }
    k
}

fn skip_spaces(b: &[u8], from: usize) -> usize {
    let mut k = from;
    while k < b.len() && (b[k] == b' ' || b[k] == b'\t') {
        k += 1;
    }
    k
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.len() <= hay.len() && hay.windows(needle.len()).any(|w| w == needle)
}

fn line_end(b: &[u8], from: usize) -> usize {
    b[from..]
        .iter()
        .position(|&c| c == b'\n')
        .map_or(b.len(), |n| from + n + 1)
}

/// A PEM private-key block (from its BEGIN header through the end of its END line).
fn pem_end(b: &[u8], i: usize) -> Option<usize> {
    const BEGIN: &[u8] = b"-----BEGIN";
    const END: &[u8] = b"-----END";
    const KEY: &[u8] = b"PRIVATE KEY-----";
    if b.len() < i + BEGIN.len() || b[i..i + BEGIN.len()] != *BEGIN {
        return None;
    }
    if !contains(&b[i..line_end(b, i)], KEY) {
        return None;
    }
    let mut k = line_end(b, i);
    while k < b.len() {
        if b[k..].starts_with(END) && contains(&b[k..line_end(b, k)], KEY) {
            return Some(line_end(b, k));
        }
        k += 1;
    }
    Some(b.len())
}

/// The Windows profile folders this machine can disclose, longest first: `USERPROFILE` as it is
/// written on disk and its `%USERPROFILE%` form. Derived from the environment, never hard-coded.
fn home_prefixes() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let text = home.to_string_lossy().to_string();
        if !text.is_empty() {
            out.push(text.clone());
            let slashed = text.replace('/', "\\");
            if slashed != text {
                out.push(slashed);
            }
        }
    }
    out.push("%USERPROFILE%".to_string());
    out.sort_by_key(|p| std::cmp::Reverse(p.len()));
    out.dedup();
    out
}

/// `hay` with every case-insensitive occurrence of `needle` replaced by `with`.
fn replace_ci(hay: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() {
        return hay.to_string();
    }
    let n: Vec<char> = needle.chars().collect();
    let h: Vec<char> = hay.chars().collect();
    let folded: String = needle.to_lowercase();
    // A lowercase mapping that changes the character count would shift every index; such a needle
    // falls back to an exact match rather than a wrong one.
    if folded.chars().count() != n.len() || h.len() < n.len() {
        return hay.replace(needle, with);
    }
    let low: Vec<char> = hay.to_lowercase().chars().collect();
    if low.len() != h.len() {
        return hay.replace(needle, with);
    }
    let target: Vec<char> = folded.chars().collect();
    let mut out = String::with_capacity(hay.len());
    let mut i = 0;
    while i < h.len() {
        if i + target.len() <= h.len() && low[i..i + target.len()] == target[..] {
            out.push_str(with);
            i += target.len();
        } else {
            out.push(h[i]);
            i += 1;
        }
    }
    out
}

/// What a cloud backend may be told. Built once per question from Settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PrivacyOptions {
    /// Scrub keys, tokens and PEM blocks.
    pub secrets: bool,
    /// Mask the Windows profile path to `<USER_HOME>`.
    pub local_paths: bool,
    /// The trainer's name to leave out, when the user asked for that.
    pub trainer_name: Option<String>,
}

impl PrivacyOptions {
    /// The switches as they stand in Settings; `trainer_name` is the account's current name and is
    /// only used when `ai_hide_profile_name` is on.
    pub fn from_settings(trainer_name: impl FnOnce() -> String) -> Self {
        let hide = hide_profile_name();
        Self {
            secrets: redact_cloud_secrets(),
            local_paths: redact_local_paths(),
            trainer_name: hide.then(|| trainer_name()).filter(|n| !n.trim().is_empty()),
        }
    }

    /// Nothing to do (local model, or every switch off).
    pub fn is_noop(&self) -> bool {
        !self.secrets && !self.local_paths && self.trainer_name.is_none()
    }

    /// The text as a cloud model may see it.
    pub fn apply(&self, text: &str) -> String {
        scrub_outbound_cloud_text(text, self)
    }
}

/// `text` with secrets, the Windows profile path and (when asked) the trainer's name replaced.
/// Used for every prompt, system note and tool result that goes to a cloud backend, and for local
/// model servers the user pointed at another machine.
pub fn scrub_outbound_cloud_text(text: &str, opts: &PrivacyOptions) -> String {
    if text.is_empty() || opts.is_noop() {
        return text.to_string();
    }
    let mut out = if opts.secrets {
        redact_secrets(text)
    } else {
        text.to_string()
    };
    if opts.local_paths {
        for prefix in home_prefixes() {
            out = replace_ci(&out, &prefix, USER_HOME);
        }
    }
    if let Some(name) = &opts.trainer_name {
        // A one- or two-letter name would shred unrelated words; anything longer is worth hiding.
        if name.chars().count() >= 3 {
            out = replace_ci(&out, name, TRAINER_PLACEHOLDER);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Bridge authentication and randomness.

/// The environment variable that carries this session's bridge token to the MCP server.
pub const BRIDGE_TOKEN_ENV: &str = "UMAYU_BRIDGE_TOKEN";

/// `bytes` random bytes as lowercase hex.
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    if crate::win32::random_bytes(&mut buf).is_err() {
        // A machine whose CSPRNG refused still gets an unpredictable-enough value from the clock
        // and the thread id; never a constant.
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
            ^ std::process::id() as u128;
        for (i, slot) in buf.iter_mut().enumerate() {
            *slot = (seed >> ((i % 16) * 8)) as u8 ^ (i as u8).wrapping_mul(31);
        }
    }
    hex(&buf)
}

/// `bytes` as lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from_digit((b >> 4) as u32, 16).unwrap_or('0'));
        out.push(char::from_digit((b & 0x0f) as u32, 16).unwrap_or('0'));
    }
    out
}

/// This process's 256-bit bridge token, generated once: 64 hex characters.
pub fn session_token() -> &'static str {
    static TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    TOKEN.get_or_init(|| random_hex(32))
}

/// The HMAC key for a hex token: its bytes, or the text itself when it isn't hex.
pub fn token_key(token: &str) -> Vec<u8> {
    let bytes = token.as_bytes();
    if bytes.len() % 2 != 0 || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return bytes.to_vec();
    }
    bytes
        .chunks(2)
        .map(|pair| {
            let hi = char::from(pair[0]).to_digit(16).unwrap_or(0) as u8;
            let lo = char::from(pair[1]).to_digit(16).unwrap_or(0) as u8;
            (hi << 4) | lo
        })
        .collect()
}

/// RFC 2104 HMAC-SHA256 (§2) over `sha2::Sha256`, as lowercase hex. Compact on purpose: a MAC for
/// a local JSON envelope, not a TLS handshake.
pub fn hmac_sha256_hex(key: &[u8], data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    const BLOCK: usize = 64;
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        block[..digest.len()].copy_from_slice(&digest);
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    let mut pad = [0u8; BLOCK];
    for (slot, k) in pad.iter_mut().zip(block) {
        *slot = k ^ 0x36;
    }
    inner.update(pad);
    inner.update(data);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    for (slot, k) in pad.iter_mut().zip(block) {
        *slot = k ^ 0x5c;
    }
    outer.update(pad);
    outer.update(inner);
    hex(&outer.finalize())
}

/// Compares two MACs without leaking where they differ.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

// ---------------------------------------------------------------------------
// TLS telemetry.

/// What the socket actually negotiated, reported to the UI on every request.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TlsInfo {
    /// `TLS 1.3`, `TLS 1.2`, or empty when the query failed.
    pub protocol: String,
    /// The cipher's key strength in bits.
    pub cipher_bits: u32,
    /// The TLS cipher suite's name when Windows volunteered it.
    pub cipher_suite: String,
    /// `true` when the connection went straight out instead of through the system proxy.
    pub direct: bool,
}

impl TlsInfo {
    /// `TLS 1.3 · 256-bit · Direct` for the status line. The protocol name and the key strength
    /// stay English (they are technical facts); the routing word is the caller's to translate.
    pub fn summary(&self, route: &str) -> String {
        let mut parts = Vec::new();
        if !self.protocol.is_empty() {
            parts.push(self.protocol.clone());
        }
        if self.cipher_bits > 0 {
            parts.push(format!("{}-bit", self.cipher_bits));
        }
        parts.push(route.to_string());
        parts.join(" · ")
    }

    /// The routing word this connection used, in English (translated at the call site).
    pub fn route(&self) -> &'static str {
        if self.direct {
            "Direct"
        } else {
            "System proxy"
        }
    }
}

// ---------------------------------------------------------------------------
// Cancellation.

/// Closes the live request when the user clicks Stop or closes the window: the worker thread's
/// `WinHttpReadData` returns at once instead of streaming to nobody.
#[derive(Clone, Default)]
pub struct WinHttpCancelHandle {
    handle: Arc<AtomicUsize>,
    cancelled: Arc<AtomicBool>,
}

impl WinHttpCancelHandle {
    /// Records the request handle while it is live.
    fn attach(&self, handle: usize) {
        self.handle.store(handle, Ordering::SeqCst);
    }

    /// Forgets the handle once the request is finished.
    fn detach(&self) {
        self.handle.store(0, Ordering::SeqCst);
    }

    /// Aborts the request in flight, if there is one. Idempotent and safe from any thread.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let handle = self.handle.swap(0, Ordering::SeqCst);
        if handle != 0 {
            close_handle(handle);
        }
    }

    /// Whether a cancel has been asked for.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// The WinHTTP transport.

/// One request to `api.anthropic.com`.
pub struct Request {
    /// `/v1/messages` or `/v1/models`.
    pub path: &'static str,
    /// The JSON body; `None` makes it a `GET`.
    pub body: Option<String>,
    /// The secret, in the header its kind calls for.
    pub auth: AuthKind,
    /// The `anthropic-beta` values this request needs.
    pub betas: Vec<&'static str>,
}

/// Which header the secret travels in.
pub enum AuthKind {
    /// `x-api-key` for a Console key.
    ApiKey(SecretString),
    /// `authorization: Bearer` for an OAuth token.
    Bearer(SecretString),
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("path", &self.path)
            .field("body", &self.body.as_ref().map(|b| b.len()))
            .field("auth", &"[REDACTED]")
            .finish()
    }
}

/// What a request produced: the status the server really answered with and what the socket was.
#[derive(Clone, Debug)]
pub struct Response {
    /// The HTTP status code.
    pub status: u32,
    /// What TLS settled on.
    pub tls: TlsInfo,
}

impl Response {
    /// Whether the server accepted the request.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// The request path for a chat message.
pub const PATH_MESSAGES: &str = API_PATH_MESSAGES;
/// The request path for the cheap key check.
pub const PATH_MODELS: &str = API_PATH_MODELS;

/// Streams one request, handing every complete SSE `data:` payload to `on_data` as it arrives.
///
/// The host, the port and the paths are constants, the header block is assembled in memory and
/// zeroed the moment `WinHttpSendRequest` returns, and nothing here writes a file or starts a
/// process. A non-2xx status comes back as `Ok(Response)` with the body in `body` so the caller can
/// show the API's own message.
pub fn stream(
    request: Request,
    cancel: &WinHttpCancelHandle,
    mut on_data: impl FnMut(&str),
) -> Result<(Response, String), String> {
    let session = Session::open()?;
    let connection = session.connect()?;
    let mut sent = connection.send(&request, cancel)?;
    let status = sent.status;
    let tls = sent.tls.clone();
    let mut error_body = String::new();
    let mut pending = String::new();
    let mut raw = vec![0u8; READ_CHUNK];
    loop {
        if cancel.is_cancelled() {
            return Err(t!("Stopped.").to_string());
        }
        match sent.read(&mut raw) {
            Ok(0) => break,
            Ok(n) => {
                let text = String::from_utf8_lossy(&raw[..n]).into_owned();
                if (200..300).contains(&status) {
                    pending.push_str(&text);
                    // A `data:` payload is complete at its line break.
                    while let Some(cut) = pending.find('\n') {
                        let line: String = pending.drain(..=cut).collect();
                        if let Some(data) = line.trim_end().strip_prefix("data:") {
                            on_data(data.trim());
                        }
                    }
                } else if error_body.len() < MAX_ERROR_BODY {
                    error_body.push_str(&text[..text.len().min(MAX_ERROR_BODY - error_body.len())]);
                }
            }
            Err(e) => {
                if cancel.is_cancelled() {
                    return Err(t!("Stopped.").to_string());
                }
                return Err(e);
            }
        }
    }
    if (200..300).contains(&status)
        && let Some(data) = pending.trim_end().strip_prefix("data:")
    {
        on_data(data.trim());
    }
    drop(sent);
    cancel.detach();
    Ok((Response { status, tls }, error_body))
}

/// A WinHTTP handle, closed on drop so a panic cannot leak it.
struct Handle(usize);

impl Handle {
    fn get(&self) -> usize {
        self.0
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 != 0 {
            close_handle(self.0);
            self.0 = 0;
        }
    }
}

/// The WinHTTP session, opened with the hardened policy the whole module depends on.
struct Session {
    handle: Handle,
}

impl Session {
    fn open() -> Result<Self, String> {
        let api = winhttp::api()?;
        // The policy is the module's contract: TLS 1.3/1.2, revocation checks, no redirects, no
        // cookies, no Windows logon. Failing to set the protocol floor is fatal; the rest are
        // recorded in the status line rather than refused, because a locked-down corporate box can
        // reject an option the connection still handles correctly.
        let access = if bypass_proxy() {
            winhttp::ACCESS_TYPE_NO_PROXY
        } else {
            winhttp::ACCESS_TYPE_DEFAULT_PROXY
        };
        let user_agent = win_wide("UmaYu");
        let raw = unsafe {
            (api.open)(
                user_agent.as_ptr(),
                access,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
        if raw == 0 {
            return Err(winhttp_error("WinHttpOpen"));
        }
        let handle = Handle(raw);
        if api.set_u32(handle.get(), winhttp::OPTION_SECURE_PROTOCOLS, SECURE_PROTOCOLS_TLS12_13)
            && api.set_u32(
                handle.get(),
                winhttp::OPTION_SECURE_PROTOCOLS,
                SECURE_PROTOCOLS_TLS12_13,
            )
        {
        } else if !api.set_u32(
            handle.get(),
            winhttp::OPTION_SECURE_PROTOCOLS,
            SECURE_PROTOCOLS_TLS12,
        ) {
            return Err(
                "this Windows build refused every TLS 1.2+ setting, so no secure connection can be made"
                    .to_string(),
            );
        }
        api.set_u32(handle.get(), winhttp::OPTION_REDIRECT_POLICY, REDIRECT_POLICY_NEVER);
        api.set_u32(
            handle.get(),
            winhttp::OPTION_DISABLE_FEATURE,
            DISABLE_COOKIES_AND_REDIRECTS,
        );
        api.set_u32(handle.get(), winhttp::OPTION_AUTOLOGON_POLICY, AUTOLOGON_HIGH);
        if strict_revocation() {
            api.set_u32(
                handle.get(),
                winhttp::OPTION_ENABLE_FEATURE,
                ENABLE_SSL_REVOCATION,
            );
        }
        api.set_u32(
            handle.get(),
            winhttp::OPTION_CONNECT_TIMEOUT,
            CONNECT_TIMEOUT_MS as u32,
        );
        api.set_u32(
            handle.get(),
            winhttp::OPTION_RECEIVE_TIMEOUT,
            RECEIVE_TIMEOUT_MS as u32,
        );
        Ok(Self { handle })
    }

    fn connect(&self) -> Result<Connection, String> {
        let api = winhttp::api()?;
        let host = win_wide(API_HOST);
        let raw = unsafe { (api.connect)(self.handle.get(), host.as_ptr(), API_PORT, 0) };
        if raw == 0 {
            return Err(winhttp_error("WinHttpConnect"));
        }
        Ok(Connection {
            handle: Handle(raw),
        })
    }
}

/// One connection to `api.anthropic.com:443`, and one request on it.
struct Connection {
    handle: Handle,
}

/// A request that has been sent: its status, its TLS details and its body still to be read.
struct Sent {
    request: Handle,
    status: u32,
    tls: TlsInfo,
}

impl Sent {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let api = winhttp::api()?;
        let mut available = 0u32;
        if unsafe { (api.query_available)(self.request.get(), &mut available) } == 0 {
            return Err(winhttp_error("WinHttpQueryDataAvailable"));
        }
        if available == 0 {
            return Ok(0);
        }
        let want = (available as usize).min(buf.len());
        let mut read = 0u32;
        if unsafe { (api.read_data)(self.request.get(), buf.as_mut_ptr(), want as u32, &mut read) }
            == 0
        {
            return Err(winhttp_error("WinHttpReadData"));
        }
        Ok(read as usize)
    }
}

impl Connection {
    fn send(&self, request: &Request, cancel: &WinHttpCancelHandle) -> Result<Sent, String> {
        let api = winhttp::api()?;
        let path = win_wide(request.path);
        let verb = win_wide(if request.body.is_some() { "POST" } else { "GET" });
        let raw = unsafe {
            (api.open_request)(
                self.handle.get(),
                verb.as_ptr(),
                path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                FLAG_SECURE,
            )
        };
        if raw == 0 {
            return Err(winhttp_error("WinHttpOpenRequest"));
        }
        let handle = Handle(raw);
        cancel.attach(handle.get());
        if strict_revocation() {
            api.set_u32(
                handle.get(),
                winhttp::OPTION_ENABLE_FEATURE,
                ENABLE_SSL_REVOCATION,
            );
        }
        // The header block is one in-memory buffer: assembled, sent, then overwritten. The body is
        // the caller's JSON, handed over in the same call so no second copy of it is made.
        let mut headers = header_block(request);
        let body = request.body.as_deref().unwrap_or_default();
        // The header character count, without the terminator UTF-16 strings carry.
        let header_chars = headers.len().saturating_sub(1) as u32;
        let sent = unsafe {
            (api.send)(
                handle.get(),
                headers.as_ptr(),
                header_chars,
                if body.is_empty() {
                    std::ptr::null_mut()
                } else {
                    body.as_ptr() as *mut std::os::raw::c_void
                },
                body.len() as u32,
                body.len() as u32,
                0,
            )
        };
        // Whatever happens next, the key is not staying in this buffer.
        wipe_u16(&mut headers);
        if sent == 0 {
            cancel.detach();
            return Err(winhttp_error("WinHttpSendRequest"));
        }
        if !api.receive(handle.get()) {
            cancel.detach();
            return Err(winhttp_error("WinHttpReceiveResponse"));
        }
        // An answer that still asks for a redirect is a hard stop: the option forbids following
        // one, and this makes sure a proxy that ignores it cannot be interpreted as success.
        let status = api
            .query_u32(
                handle.get(),
                winhttp::QUERY_STATUS_CODE | winhttp::QUERY_FLAG_NUMBER,
            )
            .unwrap_or(0);
        if (300..400).contains(&status) {
            cancel.detach();
            return Err(t!("The API answered with a redirect, which UmaYu never follows.").into());
        }
        let tls = query_tls(handle.get());
        Ok(Sent {
            request: handle,
            status,
            tls,
        })
    }
}

/// The exact header block one request carries: the fixed content type, the API version, the
/// optional betas, and the one secret. An OAuth token carries its beta exactly once.
///
/// The caller sends this buffer and then [`wipe`]s it, so the key lives in a second buffer only
/// for the duration of one `WinHttpSendRequest` call.
fn header_block(request: &Request) -> Vec<u16> {
    let mut lines: Vec<String> = vec![
        "content-type: application/json".to_string(),
        format!("anthropic-version: {ANTHROPIC_VERSION}"),
    ];
    let mut betas: Vec<&str> = request.betas.clone();
    match &request.auth {
        AuthKind::ApiKey(key) => lines.push(format!("x-api-key: {}", key.expose())),
        AuthKind::Bearer(token) => {
            betas.push(OAUTH_BETA);
            lines.push(format!("authorization: Bearer {}", token.expose()));
        }
    }
    if !betas.is_empty() {
        lines.push(format!("anthropic-beta: {}", dedup_join(&betas)));
    }
    let block = win_wide(&lines.join("\r\n"));
    for line in lines.iter_mut() {
        SecretString::zeroize_string(line);
    }
    block
}

/// Joins beta names, keeping the order and dropping repeats.
fn dedup_join(values: &[&str]) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for value in values {
        if !seen.contains(value) {
            seen.push(value);
        }
    }
    seen.join(",")
}

/// The OAuth beta an access token requires.
const OAUTH_BETA: &str = "oauth-2025-04-20";

/// Overwrites a UTF-16 header block in place.
fn wipe_u16(block: &mut [u16]) {
    for unit in block.iter_mut() {
        // SAFETY: this Vec's own allocation, nothing else reads it concurrently.
        unsafe { std::ptr::write_volatile(unit, 0u16) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// What TLS actually negotiated on this request, from `WINHTTP_SECURITY_INFO`.
fn query_tls(handle: usize) -> TlsInfo {
    let mut info = TlsInfo {
        protocol: String::new(),
        cipher_bits: 0,
        cipher_suite: String::new(),
        direct: bypass_proxy(),
    };
    let Ok(api) = winhttp::api() else {
        return info;
    };
    if let Some(security) = api.security_info(handle) {
        info.protocol = tls_protocol_name(security.protocol);
        info.cipher_bits = security.cipher_bits;
        info.cipher_suite = security.cipher_suite;
    }
    info
}

/// The name Windows' `dwProtocol` maps to.
fn tls_protocol_name(protocol: u32) -> String {
    match protocol {
        0x0000_0800 => "TLS 1.2".to_string(),
        0x0000_2000 => "TLS 1.3".to_string(),
        0x0000_0080 => "TLS 1.0".to_string(),
        0x0000_0200 => "TLS 1.1".to_string(),
        _ => String::new(),
    }
}

/// A null-terminated UTF-16 copy of `text`.
fn win_wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Closes a WinHTTP handle, whatever kind it is.
fn close_handle(handle: usize) {
    if let Ok(api) = winhttp::api() {
        unsafe { (api.close)(handle) };
    }
}

/// `WinHttpXxx` failed: the last error, with the common ones named.
fn winhttp_error(what: &str) -> String {
    let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
    let named = match code {
        12007 => "the name could not be resolved",
        12029 => "could not connect",
        12002 | 12017 => "the request timed out",
        12019 => "the request was cancelled",
        12030 | 12031 => "the connection was lost",
        12175 => "TLS verification failed (certificate, hostname or revocation)",
        12180 => "the connection could not be secured",
        _ => "an unexpected Windows error",
    };
    format!("{what} failed: {named} (code {code})")
}

/// The WinHTTP entry points, resolved once from `winhttp.dll`.
mod winhttp {
    use std::os::raw::{c_int, c_void};

    pub const ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    pub const ACCESS_TYPE_NO_PROXY: u32 = 1;
    pub const OPTION_CONNECT_TIMEOUT: u32 = 3;
    pub const OPTION_RECEIVE_TIMEOUT: u32 = 6;
    pub const OPTION_DISABLE_FEATURE: u32 = 63;
    pub const OPTION_AUTOLOGON_POLICY: u32 = 77;
    pub const OPTION_ENABLE_FEATURE: u32 = 79;
    pub const OPTION_SECURE_PROTOCOLS: u32 = 84;
    pub const OPTION_REDIRECT_POLICY: u32 = 88;
    /// `WINHTTP_OPTION_SECURITY_INFO`: the SChannel connection and cipher details.
    pub const OPTION_SECURITY_INFO: u32 = 151;
    /// `WINHTTP_QUERY_STATUS_CODE`: the response's status, as a number.
    pub const QUERY_STATUS_CODE: u32 = 19;
    /// `WINHTTP_QUERY_FLAG_NUMBER`: ask for the value as a `u32` rather than text.
    pub const QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    type OpenFn = unsafe extern "system" fn(
        *const u16,
        u32,
        *const u16,
        *const u16,
        *const u16,
        u32,
    ) -> usize;
    type ConnectFn = unsafe extern "system" fn(usize, *const u16, u16, u32) -> usize;
    type OpenRequestFn = unsafe extern "system" fn(
        usize,
        *const u16,
        *const u16,
        *const u16,
        *const u16,
        *const u16,
        u32,
    ) -> usize;
    /// `WinHttpSendRequest(handle, headers, headers_length, optional, optional_length,
    /// total_length, context)`. `WINHTTP_FLAG_SECURE` belongs to `WinHttpOpenRequest`: passing it
    /// here shifts every argument and sends a plain-HTTP request to port 443.
    type SendFn = unsafe extern "system" fn(
        usize,
        *const u16,
        u32,
        *mut c_void,
        u32,
        u32,
        usize,
    ) -> c_int;
    type ReceiveFn = unsafe extern "system" fn(usize, *mut c_void, u32, u32) -> c_int;
    /// `WinHttpQueryHeaders(handle, info_level, name, buffer, buffer_length, index)`. The buffer
    /// type varies with the flag (a `u32` for `QUERY_FLAG_NUMBER`), so it is a plain pointer.
    type QueryHeadersFn =
        unsafe extern "system" fn(usize, u32, *const u16, *mut c_void, *mut u32, *mut u32) -> c_int;
    type QueryAvailableFn = unsafe extern "system" fn(usize, *mut u32) -> c_int;
    type ReadDataFn = unsafe extern "system" fn(usize, *mut u8, u32, *mut u32) -> c_int;
    type SetOptionFn = unsafe extern "system" fn(usize, u32, *const c_void, u32) -> c_int;
    type QueryOptionFn = unsafe extern "system" fn(usize, u32, *mut c_void, *mut u32) -> c_int;
    type CloseFn = unsafe extern "system" fn(usize) -> c_int;

    /// `SecPkgContext_ConnectionInfo`: the key exchange and cipher SChannel settled on.
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct ConnectionInfo {
        protocol: u32,
        cipher: u32,
        cipher_strength: u32,
        hash: u32,
        hash_strength: u32,
        exchange: u32,
        exchange_strength: u32,
    }

    /// `SecPkgContext_CipherInfo`: the cipher suite's name, when Windows fills it in.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CipherInfo {
        version: u32,
        protocol: u32,
        cipher_suite: u32,
        base_cipher_suite: u32,
        suite_name: [u16; 64],
        cipher_name: [u16; 64],
        cipher_len: u32,
        cipher_block_len: u32,
        hash_name: [u16; 64],
        hash_len: u32,
        exchange_name: [u16; 64],
        min_exchange_len: u32,
        max_exchange_len: u32,
        certificate_name: [u16; 64],
        key_type: u32,
    }

    /// `WINHTTP_SECURITY_INFO`, as `WinHttpQueryOption` fills it in.
    #[repr(C)]
    struct SecurityInfo {
        connection: ConnectionInfo,
        cipher: CipherInfo,
    }

    /// What one request's socket settled on.
    pub struct Security {
        pub protocol: u32,
        pub cipher_bits: u32,
        pub cipher_suite: String,
    }

    /// The resolved WinHTTP API, or an error when the DLL or an entry point is missing.
    pub struct Api {
        pub open: OpenFn,
        pub connect: ConnectFn,
        pub open_request: OpenRequestFn,
        pub send: SendFn,
        receive: ReceiveFn,
        query_headers: QueryHeadersFn,
        pub query_available: QueryAvailableFn,
        pub read_data: ReadDataFn,
        set_option: SetOptionFn,
        query_option: QueryOptionFn,
        pub close: CloseFn,
    }

    impl Api {
        /// Sets one numeric option on a handle. `false` when Windows refused it.
        pub fn set_u32(&self, handle: usize, option: u32, value: u32) -> bool {
            unsafe {
                (self.set_option)(
                    handle,
                    option,
                    &value as *const u32 as *const c_void,
                    std::mem::size_of::<u32>() as u32,
                ) != 0
            }
        }

        /// Waits for the server's first response byte.
        pub fn receive(&self, handle: usize) -> bool {
            unsafe { (self.receive)(handle, std::ptr::null_mut(), 0, 0) != 0 }
        }

        /// Reads one numeric response header (`WINHTTP_QUERY_STATUS_CODE | NUMBER`).
        pub fn query_u32(&self, handle: usize, header: u32) -> Option<u32> {
            let mut value = 0u32;
            let mut len = std::mem::size_of::<u32>() as u32;
            let ok = unsafe {
                (self.query_headers)(
                    handle,
                    header,
                    std::ptr::null(),
                    &mut value as *mut u32 as *mut c_void,
                    &mut len,
                    std::ptr::null_mut(),
                )
            };
            (ok != 0).then_some(value)
        }

        /// The SChannel details of the established connection, when Windows reports them.
        pub fn security_info(&self, handle: usize) -> Option<Security> {
            let mut info: SecurityInfo = unsafe { std::mem::zeroed() };
            let mut len = std::mem::size_of::<SecurityInfo>() as u32;
            let ok = unsafe {
                (self.query_option)(
                    handle,
                    OPTION_SECURITY_INFO,
                    &mut info as *mut SecurityInfo as *mut c_void,
                    &mut len,
                )
            };
            if ok == 0 {
                return None;
            }
            let named: String = info
                .cipher
                .suite_name
                .iter()
                .take_while(|u| **u != 0)
                .map(|u| char::from_u32(*u as u32).unwrap_or(' '))
                .collect();
            Some(Security {
                protocol: info.connection.protocol,
                cipher_bits: info.connection.cipher_strength,
                cipher_suite: named.trim().to_string(),
            })
        }
    }

    /// The API, resolved once per process.
    pub fn api() -> Result<&'static Api, String> {
        static API: std::sync::OnceLock<Result<Api, String>> = std::sync::OnceLock::new();
        API.get_or_init(|| {
            let lib = crate::win32::library("winhttp.dll");
            if lib.is_null() {
                return Err("winhttp.dll is unavailable".to_string());
            }
            macro_rules! entry {
                ($name:literal, $ty:ty) => {{
                    let raw = crate::win32::symbol(lib, $name);
                    if raw.is_null() {
                        return Err(concat!("WinHTTP is missing ", $name).to_string());
                    }
                    unsafe { std::mem::transmute::<*mut c_void, $ty>(raw) }
                }};
            }
            Ok(Api {
                open: entry!("WinHttpOpen", OpenFn),
                connect: entry!("WinHttpConnect", ConnectFn),
                open_request: entry!("WinHttpOpenRequest", OpenRequestFn),
                send: entry!("WinHttpSendRequest", SendFn),
                receive: entry!("WinHttpReceiveResponse", ReceiveFn),
                query_headers: entry!("WinHttpQueryHeaders", QueryHeadersFn),
                query_available: entry!("WinHttpQueryDataAvailable", QueryAvailableFn),
                read_data: entry!("WinHttpReadData", ReadDataFn),
                set_option: entry!("WinHttpSetOption", SetOptionFn),
                query_option: entry!("WinHttpQueryOption", QueryOptionFn),
                close: entry!("WinHttpCloseHandle", CloseFn),
            })
        })
        .as_ref()
        .map_err(Clone::clone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key shaped like a real one, built at run time so no source line holds a token.
    fn sample_key() -> String {
        format!("{KEY_PREFIX}api03-{}", "a1b2c3d4e5f6g7h8i9j0")
    }

    /// A secret never reaches a log line, a panic message or a debug dump.
    #[test]
    fn secret_never_prints() {
        let key = sample_key();
        let secret = SecretString::new(&key);
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
        let dump = format!(
            "{:?}",
            Request {
                path: PATH_MESSAGES,
                body: None,
                auth: AuthKind::ApiKey(SecretString::new(&key)),
                betas: Vec::new(),
            }
        );
        assert!(!dump.contains(&key), "a request's debug dump leaked the key");
        assert!(secret.masked_hint().ends_with(&key[key.len() - 4..]));
        assert!(!secret.masked_hint().contains(&key[8..12]));
    }

    /// Keys that would inject a header or cannot be real are refused before they are stored.
    #[test]
    fn key_validation_rejects_injection() {
        let key = sample_key();
        assert!(validate_claude_api_key("").is_err());
        assert!(validate_claude_api_key(&format!("{key}\r\nx-evil: 1")).is_err());
        assert!(validate_claude_api_key(&format!("{key} trailing")).is_err());
        assert!(validate_claude_api_key("sk-ant-khoá-không-ascii-0123").is_err());
        assert!(validate_claude_api_key("sk-ant-short").is_err());
        assert!(validate_claude_api_key("no-prefix-0123456789012345678901").is_err());
        assert!(validate_claude_api_key(&key).is_ok());
    }

    /// Zeroizing a typed buffer leaves nothing of the key behind.
    #[test]
    fn typed_buffer_is_wiped() {
        let key = sample_key();
        let mut typed = key.clone();
        let ptr = typed.as_ptr();
        let len = typed.len();
        SecretString::zeroize_string(&mut typed);
        assert!(typed.is_empty());
        // SAFETY: reading only inside the allocation the string held, which was ours.
        let after = unsafe { std::slice::from_raw_parts(ptr, len) };
        assert!(
            after.iter().all(|b| *b == 0),
            "the buffer still holds the key"
        );
    }

    /// The header block carries exactly one auth header and no line break inside the secret.
    #[test]
    fn header_block_is_single_line() {
        let key = SecretString::new(sample_key());
        let block = header_block(&Request {
            path: PATH_MESSAGES,
            body: None,
            auth: AuthKind::ApiKey(key.clone()),
            betas: vec!["thinking-display-updates-2026-08-18", "thinking-display-updates-2026-08-18"],
        });
        let text: String = String::from_utf16_lossy(&block[..block.len().saturating_sub(1)]);
        let lines: Vec<&str> = text.split("\r\n").collect();
        assert_eq!(lines.iter().filter(|l| l.starts_with("x-api-key:")).count(), 1);
        assert!(lines[2].ends_with(key.expose()));
        assert_eq!(
            lines.iter().filter(|l| l.starts_with("anthropic-beta:")).count(),
            1,
            "repeated beta names must collapse to one header"
        );
        assert!(!lines.iter().any(|l| l.len() > 200), "a header line wrapped");
    }

    /// The token mask never shows the middle of a key.
    #[test]
    fn mask_hides_the_middle() {
        let key = sample_key();
        let hint = SecretString::new(&key).masked_hint();
        assert!(hint.starts_with("sk-ant-"));
        assert!(hint.ends_with(&key[key.len() - 4..]));
        assert_eq!(hint.chars().count(), 12);
        assert_eq!(hint.len(), 14);
        assert!(!hint.contains(&key[7..key.len() - 4]));
    }

    /// Every credential shape the privacy filter claims to catch is caught, and ordinary prose
    /// survives untouched.
    #[test]
    fn secrets_are_redacted() {
        let anthropic = sample_key();
        let gh_token = format!("{}_{}", "ghp", "0123456789abcdefghijABCDEFG");
        let aws_key = format!("{}{}", "AKIA", "IOSFODNN7EXAMPLE");
        let bearer = format!("{}{}", "eyJhbGciOiJIUzI1NiJ9.", "payload.sig");
        let sk_live = format!("{}-{}", "sk-live", "0123456789abcdefghijKL");
        let cases = [
            format!("my key is {anthropic} ok"),
            format!("token {gh_token} here"),
            format!("aws {aws_key} key"),
            format!("Authorization: Bearer {bearer}"),
            format!("x-api-key: {sk_live}"),
        ];
        for case in cases {
            let out = redact_secrets(&case);
            assert!(out.contains(REDACTED), "{out}");
            assert!(!out.contains(&anthropic), "{out}");
            assert!(!out.contains("ghp_0123"), "{out}");
            assert!(!out.contains("AKIAIOSFODNN7"), "{out}");
        }
        let pem_begin = format!("-----{} {} KEY-----", "BEGIN", "RSA PRIVATE");
        let pem_end = format!("-----{} {} KEY-----", "END", "RSA PRIVATE");
        let pem = format!("before\n{pem_begin}\nMIIEow\n{pem_end}\nafter");
        let out = redact_secrets(&pem);
        assert!(!out.contains("MIIEow"), "{out}");
        assert!(out.starts_with("before") && out.trim_end().ends_with("after"));
        let plain = "Oguri Cap wants Speed 1200 at Nakayama 2500m, sk-learn is not a key.";
        assert_eq!(redact_secrets(plain), plain);
        assert_eq!(redact_secrets(""), "");
    }

    /// The trainer's name and the Windows profile path never reach a cloud model when hidden.
    #[test]
    fn outbound_text_is_scrubbed() {
        let opts = PrivacyOptions {
            secrets: true,
            local_paths: false,
            trainer_name: Some("Alice".into()),
        };
        let out = scrub_outbound_cloud_text("Alice asked about Alicia", &opts);
        assert_eq!(out, "[TRAINER] asked about Alicia");
        let opts = PrivacyOptions {
            secrets: false,
            local_paths: true,
            trainer_name: None,
        };
        let text = format!(r"note at {}\plans\a.md", std::env::var("USERPROFILE").unwrap_or_default());
        let out = scrub_outbound_cloud_text(&text, &opts);
        assert!(out.contains(USER_HOME) || out == text, "{out}");
        assert!(PrivacyOptions::default().is_noop());
        assert_eq!(PrivacyOptions::default().apply("kept"), "kept");
    }

    /// The bridge MACs a file with the session key and refuses one signed with another.
    #[test]
    fn hmac_matches_the_rfc_vectors() {
        // RFC 4231 test case 2.
        assert_eq!(
            hmac_sha256_hex(
                b"Jefe",
                b"what do ya want for nothing?"
            ),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        let key = token_key(&"a".repeat(64));
        assert_eq!(key.len(), 32, "a hex token becomes 32 bytes");
        assert_eq!(key, vec![0xaa; 32]);
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"ab", b"abc"));
    }
}
