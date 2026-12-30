//! The unofficial `UmaYuChi` plug-in gate: the `TEST` switch, the encrypted arrow-key pass, the
//! DPAPI-sealed unlock token and the launcher for `UmaYuChi.exe`.
//!
//! The gate is the only part of UmaYu that knows the plug-in exists, and it reveals nothing:
//!
//! - **The pass is never stored.** Arrow keys land in an eight-byte buffer that is overwritten
//!   with volatile writes whenever it is cleared or dropped, and the buffer is only ever compared
//!   as a salted, iterated SHA-256 digest against a 32-byte constant — so neither the source, the
//!   binary, the logs nor `settings.json` ever hold the key sequence.
//! - **The unlock is opaque at rest.** `CryptProtectData` for the current Windows user (entropy
//!   [`DPAPI_ENTROPY`]) seals `{"v","active","tag"}`; the tag binds the version and the active
//!   flag, so editing `settings.json` by hand cannot forge an unlock.
//! - **Turning `TEST` off revokes.** The sealed member is deleted and the capture buffer cleared,
//!   so the next unlock starts from an empty buffer.
//! - **This is an activation switch, not a security boundary.** A blob DPAPI seals is open to every
//!   process running as this Windows user, so any of them can mint a `TEST` token; the eight-step
//!   pass is one digest fixed in `UmaYu.exe` over 4^8 possible sequences (the digest can be read
//!   out of the binary and checked offline), which makes it casual gating, not a secret; and the
//!   plug-in notices a rewrite of `settings.json` only by polling its `(mtime, size)`. The gate
//!   keeps the plug-in from being one click away, and that is all it claims.
//!
//! The on-disk contract is mirrored, read-only, by `umayuchi-proto/src/gate.rs` in the plug-in
//! workspace (the settings key, schema version, entropy label, payload shape and integrity tag).
//! `app/Cargo.toml` intentionally gains no dependency on that workspace, so those constants are
//! kept in step here by hand: change both together.

use std::path::{Path, PathBuf};

use eframe::egui;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::settings;

/// `settings.json` key holding the `TEST` switch position.
pub const TEST_ENABLED_KEY: &str = "test_enabled";
/// `settings.json` key holding the sealed unlock token; removed whenever `TEST` is off.
pub const GATE_SETTINGS_KEY: &str = "test_plugin_gate";
/// Schema version of the token envelope and of its decrypted payload.
const GATE_SCHEMA_VERSION: u32 = 1;
/// DPAPI entropy label, so no other application on this account can decrypt (or re-seal) the
/// token. Mirrors `GATE_DPAPI_ENTROPY` in the plug-in workspace.
const DPAPI_ENTROPY: &[u8] = b"UmaYu::TestPluginGate::v1";
/// Domain separation prefix of the payload integrity tag.
const TAG_DOMAIN: &[u8] = b"UmaYu::TestPluginGate::payload::v1";
/// Salt mixed into every round of the arrow-key digest.
const PASS_DOMAIN: &[u8] = b"UmaYu::TestPluginGate::arrow-key-pass::v1";
/// Iteration count of the arrow-key digest; a plain single hash would be brute-forceable.
const PASS_ROUNDS: u32 = 10_000;
/// Arrow steps the pass contains.
const PASS_STEPS: usize = 8;
/// Upper bound on a decrypted payload; the real one is under 120 bytes.
const PAYLOAD_MAX_BYTES: usize = 4096;
/// Digest of the required pass: lowercase hex of [`pass_digest_hex`] over the eight mapped keys.
/// Only the digest lives here — the sequence itself exists nowhere in this program.
const EXPECTED_PASS_DIGEST: &str =
    "cafa2c17ccbf5606056015e3afc890164f1f4baae6160ef00831e181649dd888";

/// The byte `↑` contributes to the digest. The values are arbitrary but fixed: only stability
/// matters, and starting from them the buffer never reads as an obvious key sequence.
const DOMAIN_UP: u8 = 0x5D;
/// The byte `↓` contributes to the digest.
const DOMAIN_DOWN: u8 = 0xA2;
/// The byte `←` contributes to the digest.
const DOMAIN_LEFT: u8 = 0x1E;
/// The byte `→` contributes to the digest.
const DOMAIN_RIGHT: u8 = 0xC7;

/// `settings.json` key holding the user-chosen `UmaYuChi.exe` path; empty means unset.
pub const LAUNCHER_SETTINGS_KEY: &str = "umayuchi_exe";
/// Environment override for a `UmaYuChi.exe` built somewhere else. Development builds only: a
/// release binary accepts the saved path or the copy beside itself.
#[cfg(debug_assertions)]
const LAUNCHER_ENV: &str = "UMAYUCHI_EXE";
/// File name of the plug-in executable.
const LAUNCHER_EXE: &str = "UmaYuChi.exe";
/// Environment variables the plug-in must never inherit: AI provider keys, source-control
/// tokens and this app's own overrides.
const SCRUBBED_ENV: [&str; 9] = [
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "DEEPSEEK_API_KEY",
    "OPENROUTER_API_KEY",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "UMAYUCHI_CORE_DLL",
];
/// Environment prefixes scrubbed wholesale: `AWS_*` credentials and legacy `UMALORD_*` paths.
const SCRUBBED_ENV_PREFIXES: [&str; 2] = ["AWS_", "UMALORD_"];
/// `CREATE_NO_WINDOW`: the plug-in is a GUI program, so never flash a console for it.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// One of the four arrow keys of the pass.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArrowKey {
    Up,
    Down,
    Left,
    Right,
}

impl ArrowKey {
    /// The arrow key this egui key stands for, if any.
    pub fn from_egui_key(key: egui::Key) -> Option<Self> {
        match key {
            egui::Key::ArrowUp => Some(Self::Up),
            egui::Key::ArrowDown => Some(Self::Down),
            egui::Key::ArrowLeft => Some(Self::Left),
            egui::Key::ArrowRight => Some(Self::Right),
            _ => None,
        }
    }

    /// The byte this key contributes to the digest.
    fn domain_byte(self) -> u8 {
        match self {
            Self::Up => DOMAIN_UP,
            Self::Down => DOMAIN_DOWN,
            Self::Left => DOMAIN_LEFT,
            Self::Right => DOMAIN_RIGHT,
        }
    }
}

/// What one arrow key did to the gate.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PressOutcome {
    /// The switch is off or the gate is already unlocked: the key was not consumed.
    Idle,
    /// Buffered; the pass is not complete yet, or did not match.
    Progress,
    /// This key completed the pass and the unlock token was sealed.
    Unlocked,
    /// The pass matched but the token could not be stored; the message is user-facing.
    Error(String),
}

/// The last eight arrow keys, as domain bytes. Volatile-zeroized on clear and on drop.
#[derive(Default)]
struct PassBuffer {
    bytes: [u8; PASS_STEPS],
    len: usize,
}

impl PassBuffer {
    /// Append one key, keeping only the most recent [`PASS_STEPS`] of them.
    fn push(&mut self, byte: u8) {
        if self.len == PASS_STEPS {
            self.bytes.copy_within(1.., 0);
            self.len = PASS_STEPS - 1;
        }
        self.bytes[self.len] = byte;
        self.len += 1;
    }

    /// Overwrite every byte and forget how much of the buffer was used.
    fn clear(&mut self) {
        for slot in self.bytes.iter_mut() {
            // A volatile store is not removed as dead, unlike a plain assignment.
            unsafe { std::ptr::write_volatile(slot, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        self.len = 0;
    }

    /// Whether the buffered keys hash to `expected`.
    fn matches(&self, expected: &str) -> bool {
        self.len == PASS_STEPS && ct_eq(self.digest_hex().as_bytes(), expected.as_bytes())
    }

    /// The digest of the buffered keys.
    fn digest_hex(&self) -> String {
        pass_digest_hex(&self.bytes[..self.len])
    }
}

impl Drop for PassBuffer {
    fn drop(&mut self) {
        self.clear();
    }
}

/// The `TEST` switch, the buffered keys and whether the plug-in is currently unlocked.
pub struct PluginGate {
    enabled: bool,
    unlocked: bool,
    buffer: PassBuffer,
}

impl PluginGate {
    /// Read the switch and the sealed token from `settings.json`.
    pub fn load() -> Self {
        let enabled = settings::get(TEST_ENABLED_KEY)
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let unlocked = enabled
            && settings::get(GATE_SETTINGS_KEY).is_some_and(|member| member_verified(&member));
        Self {
            enabled,
            unlocked,
            buffer: PassBuffer::default(),
        }
    }

    /// Whether the `TEST` switch is on.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Whether the plug-in may be launched right now.
    pub fn is_unlocked(&self) -> bool {
        self.enabled && self.unlocked
    }

    /// How many of the eight steps are buffered — a progress hint, never the keys themselves.
    pub fn captured(&self) -> usize {
        self.buffer.len
    }

    /// Flip the switch. Turning it off deletes the sealed token and empties the buffer.
    ///
    /// Answers `Err` when the new position could not be written: a revocation that does not
    /// persist would leave the plug-in unlocked, so the caller has to tell the user.
    pub fn set_enabled(&mut self, on: bool) -> Result<(), String> {
        if on == self.enabled {
            return Ok(());
        }
        if !settings::set(TEST_ENABLED_KEY, serde_json::json!(on)) {
            return Err(t!(
                "The TEST switch could not be written to settings.json, so nothing changed."
            )
            .to_string());
        }
        self.enabled = on;
        self.buffer.clear();
        if on {
            self.unlocked =
                settings::get(GATE_SETTINGS_KEY).is_some_and(|member| member_verified(&member));
            return Ok(());
        }
        self.unlocked = false;
        if !settings::set(GATE_SETTINGS_KEY, serde_json::Value::Null) {
            return Err(t!(
                "TEST is off in this window, but the unlock token could not be removed from settings.json."
            )
            .to_string());
        }
        Ok(())
    }

    /// Feed one arrow key while the switch is on, sealing the unlock token on a full match.
    pub fn press(&mut self, key: ArrowKey) -> PressOutcome {
        if !self.enabled || self.unlocked {
            return PressOutcome::Idle;
        }
        self.buffer.push(key.domain_byte());
        if !self.buffer.matches(EXPECTED_PASS_DIGEST) {
            return PressOutcome::Progress;
        }
        let sealed = seal_payload(unlock_payload().as_bytes()).and_then(|member| {
            if settings::set(GATE_SETTINGS_KEY, member) {
                Ok(())
            } else {
                Err(t!(
                    "The pass matched, but the unlock token could not be written to settings.json."
                )
                .to_string())
            }
        });
        self.buffer.clear();
        match sealed {
            Ok(()) => {
                self.unlocked = true;
                PressOutcome::Unlocked
            }
            Err(message) => PressOutcome::Error(message),
        }
    }
}

#[cfg(test)]
impl PluginGate {
    /// A gate with a forced switch position and an empty buffer, for tests that must not
    /// depend on (or write) the real `settings.json`.
    fn for_tests(enabled: bool) -> Self {
        Self {
            enabled,
            unlocked: false,
            buffer: PassBuffer::default(),
        }
    }
}

/// The settings member to store: the DPAPI blob of `payload`, base64 encoded.
fn seal_payload(payload: &[u8]) -> Result<serde_json::Value, String> {
    let blob = crate::win32::protect_secret(payload, DPAPI_ENTROPY)?;
    Ok(serde_json::json!({
        "v": GATE_SCHEMA_VERSION,
        "sealed": base64_encode(&blob),
    }))
}

/// The payload written into a sealed token: the version, the active flag and its tag.
fn unlock_payload() -> String {
    serde_json::json!({
        "v": GATE_SCHEMA_VERSION,
        "active": true,
        "tag": integrity_tag(GATE_SCHEMA_VERSION, true),
    })
    .to_string()
}

/// Whether a `test_plugin_gate` member is a token this Windows account accepts.
fn member_verified(member: &serde_json::Value) -> bool {
    let Ok(token) = serde_json::from_value::<SealedToken>(member.clone()) else {
        return false;
    };
    if !token.is_well_formed() {
        return false;
    }
    let Some(blob) = base64_decode(&token.sealed) else {
        return false;
    };
    match crate::win32::unprotect_secret(&blob, DPAPI_ENTROPY) {
        Ok(payload) => payload_verified(&payload),
        Err(_) => false,
    }
}

/// Whether a decrypted payload unlocks the plug-in.
///
/// The integrity tag is checked before the active flag, so a blob sealed for `active: false`
/// whose plaintext was edited to `active: true` cannot borrow the inactive answer.
fn payload_verified(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > PAYLOAD_MAX_BYTES {
        return false;
    }
    let Ok(payload) = serde_json::from_slice::<GatePayload>(bytes) else {
        return false;
    };
    payload.v == GATE_SCHEMA_VERSION
        && ct_eq(
            integrity_tag(payload.v, payload.active).as_bytes(),
            payload.tag.as_bytes(),
        )
        && payload.active
}

/// The envelope stored under [`GATE_SETTINGS_KEY`], mirroring the plug-in workspace.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct SealedToken {
    v: u32,
    sealed: String,
}

impl SealedToken {
    fn is_well_formed(&self) -> bool {
        self.v == GATE_SCHEMA_VERSION && !self.sealed.trim().is_empty()
    }
}

/// The decrypted payload of a sealed token.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct GatePayload {
    v: u32,
    active: bool,
    tag: String,
}

/// Integrity tag over the payload's schema version and active flag:
/// `SHA-256(domain || v_le || active)`, lowercase hex.
fn integrity_tag(schema_version: u32, active: bool) -> String {
    let mut hasher = Sha256::new();
    hasher.update(TAG_DOMAIN);
    hasher.update(schema_version.to_le_bytes());
    hasher.update([u8::from(active)]);
    hex_lower(&hasher.finalize())
}

/// Salted, [`PASS_ROUNDS`]-round SHA-256 of the captured keys, lowercase hex.
fn pass_digest_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(PASS_DOMAIN);
    hasher.update(bytes);
    let mut digest: [u8; 32] = hasher.finalize().into();
    for _ in 1..PASS_ROUNDS {
        let mut round = Sha256::new();
        round.update(PASS_DOMAIN);
        round.update(digest);
        digest = round.finalize().into();
    }
    hex_lower(&digest)
}

/// Lowercase hex encoding of `bytes`.
fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Compare two byte strings without leaking where they differ.
fn ct_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        difference |= a ^ b;
    }
    std::hint::black_box(difference) == 0
}

/// Upper bound on the base64 text of a sealed token: the real blob encodes to ~188 bytes.
const SEALED_B64_MAX_BYTES: usize = 8192;

fn base64_encode(bytes: &[u8]) -> String {
    crate::base64_util::encode(bytes)
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    crate::base64_util::decode(text, SEALED_B64_MAX_BYTES)
}

/// Where a resolved plug-in executable came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LauncherSource {
    /// The debug-only `UMAYUCHI_EXE` override.
    #[cfg(debug_assertions)]
    Environment,
    /// The path saved as `umayuchi_exe` in settings.json.
    Saved,
    /// The copy beside `umayu.exe`.
    Beside,
}

/// A plug-in executable this install may start.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LauncherLocation {
    pub path: PathBuf,
    pub source: LauncherSource,
}

/// Why a saved `umayuchi_exe` path was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SavedPathError {
    /// Not an absolute `.exe` path on a local drive, or it carries a `..` step.
    NotLocalExe,
    /// A folder or file on the path is a junction or symbolic link.
    ReparsePoint,
    /// The path does not name a regular file.
    NotAFile,
}

/// What resolving the plug-in executable found.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum LauncherLookup {
    /// A usable executable.
    Found(LauncherLocation),
    /// A saved path that failed validation; it is never replaced by a silent fallback.
    SavedInvalid {
        path: String,
        reason: SavedPathError,
    },
    /// No saved path and no copy beside UmaYu.
    NotFound,
}

/// The plug-in executable this install may start, with the reason when none can be used.
///
/// Resolution order: the debug-only `UMAYUCHI_EXE` override, the saved `umayuchi_exe` path
/// (validated as a local `.exe` file with no reparse point on any ancestor), then
/// `UmaYuChi.exe` beside `umayu.exe`. A saved path that fails validation is reported instead of
/// falling back to another binary.
pub fn launcher_lookup() -> LauncherLookup {
    #[cfg(debug_assertions)]
    if let Some(override_path) = std::env::var_os(LAUNCHER_ENV) {
        let path = PathBuf::from(override_path);
        if is_launcher_file(&path) {
            return LauncherLookup::Found(LauncherLocation {
                path,
                source: LauncherSource::Environment,
            });
        }
    }
    let saved = settings::get(LAUNCHER_SETTINGS_KEY)
        .and_then(|value| value.as_str().map(str::trim).map(str::to_owned));
    let exe = std::env::current_exe().ok();
    resolve_launcher(saved.as_deref(), exe.as_deref().and_then(Path::parent))
}

/// The launcher resolution for a saved value and an application folder, without touching
/// settings.json or the process environment.
fn resolve_launcher(saved: Option<&str>, exe_dir: Option<&Path>) -> LauncherLookup {
    if let Some(raw) = saved {
        let path = raw.trim();
        if !path.is_empty() {
            return match validate_saved_launcher(path) {
                Ok(path) => LauncherLookup::Found(LauncherLocation {
                    path,
                    source: LauncherSource::Saved,
                }),
                Err(reason) => LauncherLookup::SavedInvalid {
                    path: path.to_owned(),
                    reason,
                },
            };
        }
    }
    let beside = exe_dir
        .map(|dir| dir.join(LAUNCHER_EXE))
        .filter(|candidate| is_launcher_file(candidate));
    match beside {
        Some(path) => LauncherLookup::Found(LauncherLocation {
            path,
            source: LauncherSource::Beside,
        }),
        None => LauncherLookup::NotFound,
    }
}

/// Validate a saved `umayuchi_exe` value before it may be launched.
fn validate_saved_launcher(raw: &str) -> Result<PathBuf, SavedPathError> {
    let path = PathBuf::from(raw);
    if !is_local_exe(&path) {
        return Err(SavedPathError::NotLocalExe);
    }
    if !has_no_reparse_ancestors(&path) {
        return Err(SavedPathError::ReparsePoint);
    }
    if !path.is_file() {
        return Err(SavedPathError::NotAFile);
    }
    Ok(path)
}

/// Whether every step from the local drive root down to `path` is free of reparse points.
fn has_no_reparse_ancestors(path: &Path) -> bool {
    let Some(root) = path
        .ancestors()
        .find(|step| step.parent().is_none() && !step.as_os_str().is_empty())
    else {
        return false;
    };
    has_no_reparse_between(root, path)
}

/// The user-facing reason a saved `umayuchi_exe` path was refused.
pub fn saved_path_error(path: &str, reason: SavedPathError) -> String {
    match reason {
        SavedPathError::NotLocalExe => tf!(
            "The saved UmaYuChi.exe path is not a local .exe path: {}",
            path
        ),
        SavedPathError::ReparsePoint => tf!(
            "The saved UmaYuChi.exe path goes through a shortcut or junction: {}",
            path
        ),
        SavedPathError::NotAFile => tf!("The saved UmaYuChi.exe file was not found: {}", path),
    }
}

/// The message when no launcher candidate exists at all.
pub fn missing_launcher_message() -> &'static str {
    t!(
        "UmaYuChi.exe was not found beside UmaYu. Place UmaYuChi.exe and umayuchi_core.dll in UmaYu's folder, or choose UmaYuChi.exe in Settings → About."
    )
}

/// Whether every step from `target` up to `root` is free of reparse points.
///
/// A junction inside the chain could swap a verified folder for one the user controls between the
/// check and the spawn, so an unresolved chain fails closed: a walk that ends at the drive root
/// without meeting `root` answers `false`.
fn has_no_reparse_between(root: &Path, target: &Path) -> bool {
    let mut step = target;
    loop {
        if crate::win32::is_reparse_point(step) {
            return false;
        }
        if step == root {
            return true;
        }
        let Some(parent) = step.parent() else {
            return false;
        };
        if parent == step {
            return false;
        }
        step = parent;
    }
}

/// Whether `path` is a program this install may start: a local absolute `.exe`, a regular file,
/// and not a reparse point — a junction could swap the target between the check and the spawn.
fn is_launcher_file(path: &Path) -> bool {
    is_local_exe(path) && path.is_file() && !crate::win32::is_reparse_point(path)
}

/// Whether `path` is an absolute path on a local drive that ends in `.exe`.
///
/// Structural rather than textual, so a verbatim local path (`\\?\C:\...`, the form Windows hands
/// back once a path is canonicalised) is accepted, while a remote UNC share (Windows authenticates
/// before it answers), the device namespace, a drive-relative path and any `..` step are not.
fn is_local_exe(path: &Path) -> bool {
    let extension_is_exe = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
    if !extension_is_exe {
        return false;
    }
    let no_parent_step = |path: &Path| {
        !path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    };
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut components = path.components();
        let local_drive = matches!(
            components.next(),
            Some(Component::Prefix(prefix))
                if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        );
        local_drive && components.next() == Some(Component::RootDir) && no_parent_step(path)
    }
    #[cfg(not(windows))]
    {
        path.is_absolute() && no_parent_step(path)
    }
}

/// The command that starts `launcher`, with nothing inherited that matters.
fn plug_in_command(launcher: &std::path::Path) -> std::process::Command {
    let mut command = std::process::Command::new(launcher);
    if let Some(folder) = launcher.parent() {
        command.current_dir(folder);
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    for name in SCRUBBED_ENV {
        command.env_remove(name);
    }
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else { continue };
        if SCRUBBED_ENV_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        {
            command.env_remove(name);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

/// Start the plug-in without waiting for it, so the UI thread never blocks on it.
///
/// Only an unlocked gate may launch, and the child inherits no AI key, no core-DLL override, no
/// working directory of this app and no console.
pub fn launch(gate: &PluginGate) -> Result<(), String> {
    if !gate.is_unlocked() {
        return Err(
            t!("Turn TEST on and enter the arrow-key pass before opening UmaYuChi.").to_string(),
        );
    }
    let location = match launcher_lookup() {
        LauncherLookup::Found(location) => location,
        LauncherLookup::SavedInvalid { path, reason } => {
            return Err(saved_path_error(&path, reason));
        }
        LauncherLookup::NotFound => return Err(missing_launcher_message().to_string()),
    };
    plug_in_command(&location.path)
        .spawn()
        .map(|_child| ())
        .map_err(|error| tf!("UmaYuChi could not start: {}", error))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key sequence that is not the real pass, used to exercise the machinery.
    const SAMPLE_KEYS: [u8; PASS_STEPS] = [0x11, 0x42, 0x93, 0x24, 0xB5, 0x66, 0xD7, 0x08];

    fn gate_with_sample_keys() -> PassBuffer {
        let mut buffer = PassBuffer::default();
        for key in SAMPLE_KEYS {
            buffer.push(key);
        }
        buffer
    }

    #[test]
    fn arrow_keys_map_to_distinct_domain_bytes() {
        let bytes = [
            ArrowKey::Up.domain_byte(),
            ArrowKey::Down.domain_byte(),
            ArrowKey::Left.domain_byte(),
            ArrowKey::Right.domain_byte(),
        ];
        for (index, byte) in bytes.iter().enumerate() {
            assert_ne!(*byte, 0, "a zero byte would make a step invisible");
            for other in &bytes[index + 1..] {
                assert_ne!(byte, other, "each arrow needs its own byte");
            }
        }
        assert_eq!(
            ArrowKey::from_egui_key(egui::Key::ArrowLeft),
            Some(ArrowKey::Left)
        );
        assert_eq!(ArrowKey::from_egui_key(egui::Key::A), None);
    }

    #[test]
    fn buffer_keeps_only_the_last_eight_keys() {
        let mut buffer = PassBuffer::default();
        for key in SAMPLE_KEYS {
            buffer.push(key);
        }
        buffer.push(0xEE);
        assert_eq!(buffer.len, PASS_STEPS);
        assert_eq!(&buffer.bytes[..PASS_STEPS - 1], &SAMPLE_KEYS[1..]);
        assert_eq!(buffer.bytes[PASS_STEPS - 1], 0xEE);
    }

    #[test]
    fn clearing_zeroizes_the_buffer() {
        let mut buffer = gate_with_sample_keys();
        buffer.clear();
        assert_eq!(buffer.len, 0);
        assert!(buffer.bytes.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn sliding_window_matches_the_exact_sequence() {
        let expected = pass_digest_hex(&SAMPLE_KEYS);
        let buffer = gate_with_sample_keys();
        assert!(buffer.matches(&expected), "eight buffered keys must match");
        assert!(
            !buffer.matches(EXPECTED_PASS_DIGEST),
            "an unrelated sequence must never match the real pass"
        );
        // One more key slides the window: the sequence that matched before no longer does.
        let mut slid = gate_with_sample_keys();
        slid.push(0xEE);
        assert!(!slid.matches(&expected));
        // Feeding the sequence again recovers the pass, because only the last eight keys count.
        let mut recovered = slid;
        for key in SAMPLE_KEYS {
            recovered.push(key);
        }
        assert!(recovered.matches(&expected));
    }

    #[test]
    fn partial_sequence_never_completes_the_gate() {
        let mut gate = PluginGate::for_tests(true);
        for _ in 0..PASS_STEPS - 1 {
            assert_eq!(gate.press(ArrowKey::Up), PressOutcome::Progress);
        }
        assert_eq!(gate.captured(), PASS_STEPS - 1);
        assert!(!gate.is_unlocked());
        assert_eq!(gate.press(ArrowKey::Up), PressOutcome::Progress);
        assert!(!gate.is_unlocked(), "eight ups are still not the pass");
        assert_eq!(gate.captured(), PASS_STEPS);
    }

    #[test]
    fn a_switched_off_gate_consumes_nothing() {
        let mut gate = PluginGate::for_tests(false);
        assert_eq!(gate.press(ArrowKey::Up), PressOutcome::Idle);
        assert_eq!(gate.captured(), 0);
        assert!(!gate.is_unlocked());
    }

    #[test]
    fn digest_is_salted_and_iterated() {
        let plain = {
            let mut hasher = Sha256::new();
            hasher.update(SAMPLE_KEYS);
            hex_lower(&hasher.finalize())
        };
        let digest = pass_digest_hex(&SAMPLE_KEYS);
        assert_eq!(digest.len(), 64);
        assert_ne!(digest, plain, "the salt and the rounds must matter");
        assert_eq!(digest, pass_digest_hex(&SAMPLE_KEYS));
        assert_ne!(digest, pass_digest_hex(&SAMPLE_KEYS[1..]));
        assert_eq!(EXPECTED_PASS_DIGEST.len(), 64);
        assert!(
            EXPECTED_PASS_DIGEST
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
    }

    #[test]
    fn integrity_tag_binds_version_and_active_flag() {
        let tag = integrity_tag(GATE_SCHEMA_VERSION, true);
        assert_eq!(tag.len(), 64);
        assert_eq!(tag, integrity_tag(GATE_SCHEMA_VERSION, true));
        assert_ne!(tag, integrity_tag(GATE_SCHEMA_VERSION, false));
        assert_ne!(tag, integrity_tag(GATE_SCHEMA_VERSION + 1, true));
        // The shared contract's value, pinned so a change on either side of the gate (here or in
        // `umayuchi-proto/src/gate.rs`) breaks this test instead of silently locking the plug-in.
        assert_eq!(
            tag,
            "bc874fa5146d878d5eecd7b27c1dd5a33c411966858c3bf43c0173ee2dc485a7"
        );
    }

    #[test]
    fn payload_verification_accepts_only_the_sealed_payload() {
        assert!(payload_verified(unlock_payload().as_bytes()));
        let mut tampered: GatePayload =
            serde_json::from_str(&unlock_payload()).expect("payload parses");
        tampered.tag.replace_range(0..1, "0");
        assert!(!payload_verified(
            serde_json::to_string(&tampered).unwrap().as_bytes()
        ));
        let flipped = serde_json::json!({
            "v": GATE_SCHEMA_VERSION,
            "active": true,
            "tag": integrity_tag(GATE_SCHEMA_VERSION, false),
        });
        assert!(!payload_verified(flipped.to_string().as_bytes()));
        let inactive = serde_json::json!({
            "v": GATE_SCHEMA_VERSION,
            "active": false,
            "tag": integrity_tag(GATE_SCHEMA_VERSION, false),
        });
        assert!(!payload_verified(inactive.to_string().as_bytes()));
        assert!(!payload_verified(b""));
        assert!(!payload_verified(b"not json"));
        assert!(!payload_verified(&vec![b' '; PAYLOAD_MAX_BYTES + 1]));
    }

    #[test]
    fn base64_round_trips_and_rejects_garbage() {
        for length in 0..8usize {
            let bytes: Vec<u8> = (0..length).map(|i| (i as u8) * 37 + 3).collect();
            let encoded = base64_encode(&bytes);
            assert_eq!(encoded.len() % 4, 0);
            assert_eq!(base64_decode(&encoded).as_deref(), Some(bytes.as_slice()));
        }
        assert_eq!(base64_decode("!!!!"), None);
        assert_eq!(base64_decode("AAEC"), Some(vec![0, 1, 2]));
        assert_eq!(base64_decode("AAE"), None, "a short tail is not a value");
        // Padding in the middle smuggles a second block past the length rule.
        assert_eq!(base64_decode("AA==QUJD"), None);
        // A `char`-wise walk would truncate `U+0141` to `A` and accept this.
        assert_eq!(base64_decode("\u{0141}AEC"), None);
        assert_eq!(base64_decode(" QUJD"), None, "not the writer's output");
        assert_eq!(base64_decode("A==="), None);
    }

    #[test]
    fn a_token_without_a_version_is_refused() {
        // The plug-in workspace's `SealedGateToken` defaults `v` to 0 for the same reason: a
        // member with no version is refused rather than read as the current schema.
        assert!(!member_verified(&serde_json::json!({ "sealed": "QUJD" })));
        assert!(!member_verified(
            &serde_json::json!({ "v": 0, "sealed": "QUJD" })
        ));
        assert!(!payload_verified(br#"{"active":true,"tag":""}"#));
    }

    /// A throwaway directory tree that models a checkout and its build outputs.
    struct Scratch {
        root: PathBuf,
    }

    impl Scratch {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("umayu-plugin-gate-{label}-{}", std::process::id()));
            // A tree left behind by an earlier failed run must not answer for this one.
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).expect("the scratch root can be created");
            Self { root }
        }

        /// Write `relative` under the root and answer its path.
        fn touch(&self, relative: &str) -> PathBuf {
            let path = self.root.join(relative);
            let parent = path.parent().expect("a joined path has a parent");
            std::fs::create_dir_all(parent).expect("the parent folder can be created");
            std::fs::write(&path, b"x").expect("the file can be written");
            path
        }

        /// Create `relative` as a folder and answer its path.
        fn folder(&self, relative: &str) -> PathBuf {
            let path = self.root.join(relative);
            std::fs::create_dir_all(&path).expect("the folder can be created");
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Link `link` to `target` as a directory junction, which needs no privilege here.
    ///
    /// `cmd`'s `mklink` mis-parses some paths, so the junction is created through PowerShell
    /// instead.
    #[cfg(windows)]
    fn make_junction(link: &Path, target: &Path) -> Result<(), String> {
        let script = format!(
            "New-Item -ItemType Junction -Path '{}' -Target '{}' -ErrorAction Stop | Out-Null",
            link.display(),
            target.display()
        );
        let output = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            return Ok(());
        }
        let mut detail = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        detail.push_str(String::from_utf8_lossy(&output.stderr).trim());
        Err(detail)
    }

    #[test]
    fn launcher_candidates_must_be_local_exe_files() {
        assert!(!is_local_exe(Path::new("UmaYuChi.exe")));
        assert!(!is_local_exe(Path::new(r"\\host\share\UmaYuChi.exe")));
        assert!(!is_local_exe(Path::new(r"\\?\UNC\host\share\UmaYuChi.exe")));
        assert!(!is_local_exe(Path::new(r"\\.\C:\Games\UmaYuChi.exe")));
        assert!(!is_local_exe(Path::new(r"C:UmaYuChi.exe")));
        assert!(!is_local_exe(Path::new(r"\Games\UmaYuChi.exe")));
        assert!(!is_local_exe(Path::new(r"C:\Games\UmaYuChi.bat")));
        assert!(!is_local_exe(Path::new(r"C:\Games\..\UmaYuChi.exe")));
        assert!(!is_local_exe(Path::new(r"..\..\UmaYuChi.exe")));
    }

    /// A drive-letter path is only absolute on Windows, so the accepted shapes are gated.
    #[cfg(windows)]
    #[test]
    fn local_windows_exe_paths_are_accepted() {
        assert!(is_local_exe(Path::new(r"C:\Games\UmaYuChi.exe")));
        assert!(is_local_exe(Path::new(r"C:\Games\UmaYuChi.EXE")));
        // The verbatim form is what `std::fs::canonicalize` hands back on Windows.
        assert!(is_local_exe(Path::new(r"\\?\C:\Games\UmaYuChi.exe")));
    }

    #[test]
    fn saved_path_wins_over_the_copy_beside_uma_yu() {
        let scratch = Scratch::new("saved-priority");
        let beside = scratch.touch("Programs/UmaYu/UmaYuChi.exe");
        let saved = scratch.touch("Elsewhere/UmaYuChi.exe");
        let exe_dir = scratch.root.join("Programs/UmaYu");
        let saved_text = saved.to_string_lossy().into_owned();
        assert_eq!(
            resolve_launcher(Some(&saved_text), Some(&exe_dir)),
            LauncherLookup::Found(LauncherLocation {
                path: saved,
                source: LauncherSource::Saved,
            })
        );
        // An empty saved value is unset, so the copy beside UmaYu is used.
        assert_eq!(
            resolve_launcher(Some("   "), Some(&exe_dir)),
            LauncherLookup::Found(LauncherLocation {
                path: beside,
                source: LauncherSource::Beside,
            })
        );
    }

    #[test]
    fn invalid_saved_path_is_reported_without_fallback() {
        let scratch = Scratch::new("saved-invalid");
        scratch.touch("Programs/UmaYu/UmaYuChi.exe");
        let exe_dir = scratch.root.join("Programs/UmaYu");
        let missing = scratch.root.join("Elsewhere/UmaYuChi.exe");
        let missing_text = missing.to_string_lossy().into_owned();
        assert_eq!(
            resolve_launcher(Some(&missing_text), Some(&exe_dir)),
            LauncherLookup::SavedInvalid {
                path: missing_text,
                reason: SavedPathError::NotAFile,
            }
        );
        for bad in [
            "UmaYuChi.exe",
            r"\\host\share\UmaYuChi.exe",
            r"C:\Games\..\UmaYuChi.exe",
            r"C:\Games\UmaYuChi.bat",
        ] {
            assert_eq!(
                resolve_launcher(Some(bad), Some(&exe_dir)),
                LauncherLookup::SavedInvalid {
                    path: bad.to_owned(),
                    reason: SavedPathError::NotLocalExe,
                },
                "{bad} must be refused as a non-local path"
            );
        }
    }

    #[test]
    fn missing_launcher_reports_beside_uma_yu() {
        let scratch = Scratch::new("not-found");
        let exe_dir = scratch.folder("Programs/UmaYu");
        assert_eq!(
            resolve_launcher(None, Some(&exe_dir)),
            LauncherLookup::NotFound
        );
    }

    /// A junction anywhere on the way to a saved binary could swap it after the check.
    #[cfg(windows)]
    #[test]
    fn saved_path_through_a_junction_is_refused() {
        let scratch = Scratch::new("saved-junction");
        let real = Scratch::new("saved-junction-target");
        real.touch("UmaYuChi.exe");
        let link = scratch.root.join("linked");
        make_junction(&link, &real.root).expect("the junction can be created");
        let through_junction = link.join("UmaYuChi.exe");
        let text = through_junction.to_string_lossy().into_owned();
        assert_eq!(
            resolve_launcher(Some(&text), None),
            LauncherLookup::SavedInvalid {
                path: text,
                reason: SavedPathError::ReparsePoint,
            }
        );
        // The same file reached without the junction is accepted.
        let direct = real.root.join("UmaYuChi.exe");
        let direct_text = direct.to_string_lossy().into_owned();
        assert!(
            matches!(
                resolve_launcher(Some(&direct_text), None),
                LauncherLookup::Found(LauncherLocation {
                    source: LauncherSource::Saved,
                    ..
                })
            ),
            "a direct local path is accepted"
        );
    }

    #[test]
    fn launcher_messages_have_vietnamese_entries() {
        let path = r"C:\Games\UmaYuChi.exe";
        let keys = [
            "UmaYuChi.exe was not found beside UmaYu. Place UmaYuChi.exe and umayuchi_core.dll in UmaYu's folder, or choose UmaYuChi.exe in Settings → About.",
            "The saved UmaYuChi.exe path is not a local .exe path: {}",
            "The saved UmaYuChi.exe path goes through a shortcut or junction: {}",
            "The saved UmaYuChi.exe file was not found: {}",
        ];
        for key in keys {
            assert!(
                crate::lang::vi_text(key).is_some(),
                "every launcher error needs a Vietnamese entry: {key}"
            );
        }
        assert_eq!(missing_launcher_message(), t!(keys[0]));
        let saved_errors = [
            (
                saved_path_error(path, SavedPathError::NotLocalExe),
                SavedPathError::NotLocalExe,
                1,
            ),
            (
                saved_path_error(path, SavedPathError::ReparsePoint),
                SavedPathError::ReparsePoint,
                2,
            ),
            (
                saved_path_error(path, SavedPathError::NotAFile),
                SavedPathError::NotAFile,
                3,
            ),
        ];
        for (message, reason, index) in saved_errors {
            assert!(
                message.contains(path),
                "{reason:?} must name the saved path"
            );
            assert_eq!(message, tf!(keys[index], path));
        }
    }

    #[test]
    fn a_locked_gate_cannot_launch() {
        let gate = PluginGate::for_tests(false);
        assert!(launch(&gate).is_err(), "a closed gate must not spawn");
        let enabled_but_locked = PluginGate::for_tests(true);
        assert!(launch(&enabled_but_locked).is_err());
    }

    #[test]
    fn a_launched_plug_in_inherits_no_secrets() {
        let exe = std::env::current_exe().expect("the test binary has a path");
        let command = plug_in_command(&exe);
        let removed: Vec<String> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .filter_map(|(name, _)| name.to_str().map(str::to_owned))
            .collect();
        for name in ["ANTHROPIC_API_KEY", "UMAYUCHI_CORE_DLL", "GH_TOKEN"] {
            assert!(
                removed.iter().any(|removed| removed == name),
                "{name} must be scrubbed before the plug-in starts"
            );
        }
    }

    #[test]
    fn constant_time_compare_matches_equality() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
        assert!(ct_eq(b"", b""));
    }

    /// Hand-editing `settings.json` must not unlock anything: a boolean, a corrupt blob, a blob
    /// sealed for another purpose and a token sealed for `active: false` are all refused.
    #[cfg(windows)]
    #[test]
    fn sealed_tokens_round_trip_and_reject_forgeries() {
        let sealed = seal_payload(unlock_payload().as_bytes()).expect("DPAPI seals the payload");
        assert!(member_verified(&sealed));
        assert!(!member_verified(&serde_json::json!(true)));
        assert!(!member_verified(
            &serde_json::json!({"v": 1, "sealed": "AAEC"})
        ));
        assert!(!member_verified(&serde_json::json!({"v": 1, "sealed": ""})));
        assert!(!member_verified(
            &serde_json::json!({"v": GATE_SCHEMA_VERSION + 1, "sealed": sealed["sealed"].clone()})
        ));
        let original = sealed["sealed"].as_str().unwrap_or_default();
        let replacement = if original.starts_with('A') { "B" } else { "A" };
        let flipped = format!("{replacement}{}", &original[1..]);
        let tampered = serde_json::json!({"v": GATE_SCHEMA_VERSION, "sealed": flipped});
        assert!(
            !member_verified(&tampered),
            "a flipped byte must not decrypt"
        );

        let inactive = serde_json::json!({
            "v": GATE_SCHEMA_VERSION,
            "active": false,
            "tag": integrity_tag(GATE_SCHEMA_VERSION, false),
        })
        .to_string();
        let sealed_inactive = seal_payload(inactive.as_bytes()).expect("DPAPI seals it");
        assert!(
            !member_verified(&sealed_inactive),
            "inactive must stay locked"
        );
    }

    #[test]
    fn launcher_search_never_needs_a_user_profile() {
        let scratch = Scratch::new("no-profile");
        let exe_dir = scratch.folder("Programs/UmaYu");
        assert_eq!(
            resolve_launcher(None, Some(&exe_dir)),
            LauncherLookup::NotFound
        );
        if let LauncherLookup::Found(location) = launcher_lookup() {
            assert!(
                location.path.is_absolute(),
                "a launcher candidate is always an absolute path"
            );
        }
    }
}
