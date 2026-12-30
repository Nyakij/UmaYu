//! Unified encrypted file vault (`%APPDATA%\UmaYu\vault.dat`) and in-memory RAM sealing.
//!
//! * Outer layer: Windows DPAPI bound to dynamic domain + user SID + machine + AppData SHA-256
//!   entropy (`UMAYUV2\0` magic header).
//! * Optional inner layer: Master Passphrase (`PBKDF2-HMAC-SHA256`, 210,000 iterations) +
//!   `AES-256-GCM` with canonical length-prefixed AAD via Windows CNG (`bcrypt.dll`).
//! * In-memory protection: [`SealedRamBuffer`] uses `CryptProtectMemory` + best-effort
//!   `VirtualLock` and wipes bytes on `Drop`.
//! * Disk writes: SID-pinned owner-only NTFS DACL from creation, durable atomic replacement,
//!   synced `.bak` backup (removed if backup refresh fails under passphrase mode), and
//!   zero-overwrite deletion refusing symlinks/reparse points.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::base64_util;
use crate::win32;

const VAULT_FILE_NAME: &str = "vault.dat";
const VAULT_BACKUP_SUFFIX: &str = ".bak";
const VAULT_MAGIC_V2: &[u8] = b"UMAYUV2\0";
const VAULT_ENVELOPE_VERSION: u32 = 3;
const VAULT_PAYLOAD_VERSION: u32 = 1;
const VAULT_AAD_PREFIX: &[u8] = b"UMAYU-VAULT-AAD\0";
const VAULT_ENTROPY_DOMAIN: &[u8] = b"UmaYu-Vault-Entropy-Domain-v2";
const PROTECTION_DPAPI_ENTROPY: &str = "dpapi_entropy";
const PROTECTION_PASSPHRASE: &str = "passphrase_aes256_gcm";
const KDF_ITERATIONS_MIN: u32 = 100_000;
const KDF_ITERATIONS_DEFAULT: u32 = 210_000;
const KDF_ITERATIONS_MAX: u32 = 2_000_000;
const KDF_SALT_LEN: usize = 16;
const AES_KEY_LEN: usize = 32;
const AES_GCM_NONCE_LEN: usize = 12;
const AES_GCM_TAG_LEN: usize = 16;
const MAX_ENVELOPE_B64_BYTES: usize = 1024 * 1024;
pub const MIN_VAULT_PASSPHRASE_LEN: usize = 8;

/// Process-lifetime buffer sealed in RAM via `CryptProtectMemory` + best-effort `VirtualLock`.
pub(crate) struct SealedRamBuffer {
    data: Vec<u8>,
    orig_len: usize,
    locked_in_ram: bool,
}

impl SealedRamBuffer {
    pub(crate) fn new(plain: &[u8]) -> Result<Self, String> {
        let orig_len = plain.len();
        let block = win32::CRYPTPROTECTMEMORY_BLOCK_SIZE;
        let padded_len = orig_len.div_ceil(block).max(1) * block;
        // Pre-allocate aligned capacity before copying so plaintext is never orphaned in a
        // previous allocation during resize.
        let mut data = vec![0u8; padded_len];
        data[..orig_len].copy_from_slice(plain);
        #[cfg(windows)]
        let locked_in_ram = {
            if let Err(err) = win32::protect_memory(&mut data) {
                win32::wipe_bytes(&mut data);
                return Err(err);
            }
            win32::virtual_lock(data.as_ptr(), data.len())
        };
        #[cfg(not(windows))]
        let locked_in_ram = false;
        Ok(Self {
            data,
            orig_len,
            locked_in_ram,
        })
    }

    pub(crate) fn unseal(&self) -> Result<Vec<u8>, String> {
        let mut out = self.data.clone();
        #[cfg(windows)]
        if let Err(err) = win32::unprotect_memory(&mut out) {
            win32::wipe_bytes(&mut out);
            return Err(err);
        }
        out.truncate(self.orig_len);
        Ok(out)
    }
}

impl Drop for SealedRamBuffer {
    fn drop(&mut self) {
        win32::wipe_bytes(&mut self.data);
        if self.locked_in_ram && !self.data.is_empty() {
            win32::virtual_unlock(self.data.as_ptr(), self.data.len());
        }
    }
}

/// Self-test verifying `SealedRamBuffer` round-trip sealing and best-effort `VirtualLock` status.
pub(crate) fn probe_ram_sealing_health() -> (bool, bool) {
    let mut probe = [0xA5u8; 32];
    let Ok(sealed) = SealedRamBuffer::new(&probe) else {
        win32::wipe_bytes(&mut probe);
        return (false, false);
    };
    let locked = sealed.locked_in_ram;
    let roundtrip_ok = match sealed.unseal() {
        Ok(mut unsealed) => {
            let ok = unsealed.as_slice() == probe.as_slice();
            win32::wipe_bytes(&mut unsealed);
            ok
        }
        Err(_) => false,
    };
    win32::wipe_bytes(&mut probe);
    (roundtrip_ok, locked)
}

/// Protection tier currently applied to `vault.dat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultProtectionMode {
    DpapiEntropy,
    PassphraseAesGcm,
}

/// Non-secret vault security status snapshot for Settings UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VaultSecurityInfo {
    pub protection: VaultProtectionMode,
    pub locked: bool,
    pub exists: bool,
}

/// Named secret slots inside `vault.dat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VaultKeySlot {
    Claude,
    Google,
    CommandCode,
    UmaMoe,
    SerpApi,
    ChatLogMac,
}

#[derive(Clone, Serialize, Deserialize)]
struct VaultPayload {
    #[serde(default = "default_payload_version")]
    version: u32,
    #[serde(default)]
    claude_api_key: String,
    #[serde(default)]
    google_api_key: String,
    #[serde(default)]
    commandcode_api_key: String,
    #[serde(default)]
    umamoe_api_key: String,
    #[serde(default)]
    serpapi_key: String,
    #[serde(default)]
    chat_log_mac_key_b64: String,
}

fn default_payload_version() -> u32 {
    VAULT_PAYLOAD_VERSION
}

impl Default for VaultPayload {
    fn default() -> Self {
        Self {
            version: VAULT_PAYLOAD_VERSION,
            claude_api_key: String::new(),
            google_api_key: String::new(),
            commandcode_api_key: String::new(),
            umamoe_api_key: String::new(),
            serpapi_key: String::new(),
            chat_log_mac_key_b64: String::new(),
        }
    }
}

impl VaultPayload {
    fn slot(&self, slot: VaultKeySlot) -> &str {
        match slot {
            VaultKeySlot::Claude => &self.claude_api_key,
            VaultKeySlot::Google => &self.google_api_key,
            VaultKeySlot::CommandCode => &self.commandcode_api_key,
            VaultKeySlot::UmaMoe => &self.umamoe_api_key,
            VaultKeySlot::SerpApi => &self.serpapi_key,
            VaultKeySlot::ChatLogMac => &self.chat_log_mac_key_b64,
        }
    }

    fn slot_mut(&mut self, slot: VaultKeySlot) -> &mut String {
        match slot {
            VaultKeySlot::Claude => &mut self.claude_api_key,
            VaultKeySlot::Google => &mut self.google_api_key,
            VaultKeySlot::CommandCode => &mut self.commandcode_api_key,
            VaultKeySlot::UmaMoe => &mut self.umamoe_api_key,
            VaultKeySlot::SerpApi => &mut self.serpapi_key,
            VaultKeySlot::ChatLogMac => &mut self.chat_log_mac_key_b64,
        }
    }

    fn is_empty(&self) -> bool {
        self.claude_api_key.is_empty()
            && self.google_api_key.is_empty()
            && self.commandcode_api_key.is_empty()
            && self.umamoe_api_key.is_empty()
            && self.serpapi_key.is_empty()
            && self.chat_log_mac_key_b64.is_empty()
    }
}

impl fmt::Debug for VaultPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultPayload")
            .field("version", &self.version)
            .field("claude_api_key", &(!self.claude_api_key.is_empty()))
            .field("google_api_key", &(!self.google_api_key.is_empty()))
            .field(
                "commandcode_api_key",
                &(!self.commandcode_api_key.is_empty()),
            )
            .field("umamoe_api_key", &(!self.umamoe_api_key.is_empty()))
            .field("serpapi_key", &(!self.serpapi_key.is_empty()))
            .field(
                "chat_log_mac_key_b64",
                &(!self.chat_log_mac_key_b64.is_empty()),
            )
            .finish()
    }
}

impl Drop for VaultPayload {
    fn drop(&mut self) {
        win32::wipe_string(&mut self.claude_api_key);
        win32::wipe_string(&mut self.google_api_key);
        win32::wipe_string(&mut self.commandcode_api_key);
        win32::wipe_string(&mut self.umamoe_api_key);
        win32::wipe_string(&mut self.serpapi_key);
        win32::wipe_string(&mut self.chat_log_mac_key_b64);
    }
}

#[derive(Serialize, Deserialize)]
struct VaultEnvelope {
    envelope_version: u32,
    protection: String,
    #[serde(default)]
    kdf_salt_b64: String,
    #[serde(default)]
    kdf_iterations: u32,
    #[serde(default)]
    nonce_b64: String,
    #[serde(default)]
    tag_b64: String,
    payload_b64: String,
}

impl Drop for VaultEnvelope {
    fn drop(&mut self) {
        win32::wipe_string(&mut self.kdf_salt_b64);
        win32::wipe_string(&mut self.nonce_b64);
        win32::wipe_string(&mut self.tag_b64);
        win32::wipe_string(&mut self.payload_b64);
    }
}

enum VaultFileState {
    Missing,
    DpapiEntropy(VaultEnvelope),
    Passphrase(VaultEnvelope),
}

/// Encrypted file vault storing all UmaYu secrets under `%APPDATA%\UmaYu\vault.dat`.
pub struct SecretVault {
    vault_path: PathBuf,
    backup_path: PathBuf,
    io_lock: Mutex<()>,
    sealed_key: Mutex<Option<SealedRamBuffer>>,
    migrated_legacy: Mutex<bool>,
}

impl SecretVault {
    pub fn new(vault_path: PathBuf) -> Self {
        let mut backup_os = vault_path.as_os_str().to_os_string();
        backup_os.push(VAULT_BACKUP_SUFFIX);
        Self {
            vault_path,
            backup_path: PathBuf::from(backup_os),
            io_lock: Mutex::new(()),
            sealed_key: Mutex::new(None),
            migrated_legacy: Mutex::new(false),
        }
    }

    #[cfg(test)]
    pub fn vault_path(&self) -> &Path {
        &self.vault_path
    }

    #[cfg(test)]
    pub fn backup_path(&self) -> &Path {
        &self.backup_path
    }

    fn lock_io(&self) -> Result<std::sync::MutexGuard<'_, ()>, String> {
        self.io_lock
            .lock()
            .map_err(|_| "Vault synchronization lock failed.".to_string())
    }

    fn lock_key(&self) -> Result<std::sync::MutexGuard<'_, Option<SealedRamBuffer>>, String> {
        self.sealed_key
            .lock()
            .map_err(|_| "Vault key state lock failed.".to_string())
    }

    fn has_in_memory_key(&self) -> bool {
        self.sealed_key
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false)
    }

    fn clear_in_memory_key(&self) {
        if let Ok(mut g) = self.sealed_key.lock() {
            *g = None;
        }
    }

    fn current_key_unlocked(&self) -> Result<[u8; AES_KEY_LEN], String> {
        let guard = self.lock_key()?;
        let sealed = guard.as_ref().ok_or_else(|| {
            "Vault is locked. Unlock it with your master passphrase first.".to_string()
        })?;
        let mut raw = sealed.unseal()?;
        if raw.len() != AES_KEY_LEN {
            win32::wipe_bytes(&mut raw);
            return Err("Vault RAM key length is invalid.".to_string());
        }
        let mut key = [0u8; AES_KEY_LEN];
        key.copy_from_slice(&raw);
        win32::wipe_bytes(&mut raw);
        Ok(key)
    }

    fn entropy(&self) -> Vec<u8> {
        derive_vault_entropy()
    }

    fn ensure_not_reparse(path: &Path) -> Result<(), String> {
        if win32::is_reparse_point(path) {
            return Err(format!("refused to access reparse point: {}", path.display()));
        }
        if let Ok(meta) = fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(format!("refused to access symlink: {}", path.display()));
        }
        Ok(())
    }

    fn read_envelope_from(&self, path: &Path) -> Result<Option<VaultEnvelope>, String> {
        if !path.exists() {
            return Ok(None);
        }
        Self::ensure_not_reparse(path)?;
        let mut raw = fs::read(path).map_err(|e| e.to_string())?;
        if raw.is_empty() {
            return Ok(None);
        }
        let Some(dpapi_blob) = raw.strip_prefix(VAULT_MAGIC_V2) else {
            win32::wipe_bytes(&mut raw);
            return Err("Invalid vault.dat file format.".to_string());
        };
        let mut outer = win32::unprotect_secret(dpapi_blob, &self.entropy())?;
        win32::wipe_bytes(&mut raw);
        let parsed = parse_envelope(&outer);
        win32::wipe_bytes(&mut outer);
        parsed.map(Some)
    }

    fn read_state_unlocked(&self) -> Result<VaultFileState, String> {
        let primary = self.read_envelope_from(&self.vault_path);
        let envelope = match primary {
            Ok(Some(env)) => env,
            Ok(None) => match self.read_envelope_from(&self.backup_path) {
                Ok(Some(env)) => env,
                _ => return Ok(VaultFileState::Missing),
            },
            Err(primary_err) => match self.read_envelope_from(&self.backup_path) {
                Ok(Some(env)) => env,
                _ => return Err(primary_err),
            },
        };
        match envelope.protection.as_str() {
            PROTECTION_DPAPI_ENTROPY => Ok(VaultFileState::DpapiEntropy(envelope)),
            PROTECTION_PASSPHRASE => Ok(VaultFileState::Passphrase(envelope)),
            _ => Err("Invalid vault.dat protection mode.".to_string()),
        }
    }

    fn decode_envelope(&self, state: &VaultFileState) -> Result<VaultPayload, String> {
        match state {
            VaultFileState::Missing => Ok(VaultPayload::default()),
            VaultFileState::DpapiEntropy(env) => decode_dpapi_payload(env),
            VaultFileState::Passphrase(env) => {
                let mut key = self.current_key_unlocked()?;
                let res = decode_passphrase_payload(env, &key);
                win32::wipe_bytes(&mut key);
                res
            }
        }
    }

    fn build_envelope_for_save(
        &self,
        payload: &VaultPayload,
        passphrase_key: Option<&[u8; AES_KEY_LEN]>,
    ) -> Result<VaultEnvelope, String> {
        let mut json = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
        if let Some(key) = passphrase_key {
            let mut salt = [0u8; KDF_SALT_LEN];
            let mut nonce = [0u8; AES_GCM_NONCE_LEN];
            let enc = (|| -> Result<(Vec<u8>, [u8; AES_GCM_TAG_LEN]), String> {
                win32::random_bytes(&mut salt)?;
                win32::random_bytes(&mut nonce)?;
                let aad = build_envelope_aad(
                    VAULT_ENVELOPE_VERSION,
                    PROTECTION_PASSPHRASE,
                    &salt,
                    KDF_ITERATIONS_DEFAULT,
                )?;
                win32::aes256_gcm_encrypt(key, &nonce, &aad, &json)
            })();
            win32::wipe_bytes(&mut json);
            let (ciphertext, tag) = enc?;
            Ok(VaultEnvelope {
                envelope_version: VAULT_ENVELOPE_VERSION,
                protection: PROTECTION_PASSPHRASE.to_string(),
                kdf_salt_b64: base64_util::encode(&salt),
                kdf_iterations: KDF_ITERATIONS_DEFAULT,
                nonce_b64: base64_util::encode(&nonce),
                tag_b64: base64_util::encode(&tag),
                payload_b64: base64_util::encode(&ciphertext),
            })
        } else {
            let payload_b64 = base64_util::encode(&json);
            win32::wipe_bytes(&mut json);
            Ok(VaultEnvelope {
                envelope_version: VAULT_ENVELOPE_VERSION,
                protection: PROTECTION_DPAPI_ENTROPY.to_string(),
                kdf_salt_b64: String::new(),
                kdf_iterations: 0,
                nonce_b64: String::new(),
                tag_b64: String::new(),
                payload_b64,
            })
        }
    }

    fn write_envelope_file(&self, envelope: &VaultEnvelope) -> Result<(), String> {
        if let Some(parent) = self.vault_path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            let _ = win32::restrict_dir_to_current_user(parent);
        }
        Self::ensure_not_reparse(&self.vault_path)?;
        let mut outer = serde_json::to_vec(envelope).map_err(|e| e.to_string())?;
        let sealed = win32::protect_secret(&outer, &self.entropy());
        win32::wipe_bytes(&mut outer);
        let dpapi_blob = sealed?;
        let mut disk_bytes = Vec::with_capacity(VAULT_MAGIC_V2.len() + dpapi_blob.len());
        disk_bytes.extend_from_slice(VAULT_MAGIC_V2);
        disk_bytes.extend_from_slice(&dpapi_blob);

        win32::durable_write_atomic_owner_only(&self.vault_path, &disk_bytes)?;
        // Refresh encrypted backup; if passphrase mode is active and backup update fails,
        // securely remove any stale weaker DPAPI-only backup.
        if let Err(_err) = win32::durable_write_atomic_owner_only(&self.backup_path, &disk_bytes)
            && envelope.protection == PROTECTION_PASSPHRASE
        {
            let _ = win32::overwrite_and_remove_file(&self.backup_path);
        }
        win32::wipe_bytes(&mut disk_bytes);
        Ok(())
    }

    pub fn security_info(&self) -> Result<VaultSecurityInfo, String> {
        let _guard = self.lock_io()?;
        match self.read_state_unlocked()? {
            VaultFileState::Missing => Ok(VaultSecurityInfo {
                protection: VaultProtectionMode::DpapiEntropy,
                locked: false,
                exists: false,
            }),
            VaultFileState::DpapiEntropy(_) => Ok(VaultSecurityInfo {
                protection: VaultProtectionMode::DpapiEntropy,
                locked: false,
                exists: true,
            }),
            VaultFileState::Passphrase(_) => Ok(VaultSecurityInfo {
                protection: VaultProtectionMode::PassphraseAesGcm,
                locked: !self.has_in_memory_key(),
                exists: true,
            }),
        }
    }

    #[cfg(test)]
    pub fn has_passphrase(&self) -> bool {
        self.security_info()
            .map(|info| info.protection == VaultProtectionMode::PassphraseAesGcm)
            .unwrap_or(false)
    }

    pub fn is_locked(&self) -> bool {
        self.security_info().map(|info| info.locked).unwrap_or(false)
    }

    pub fn lock_now(&self) {
        self.clear_in_memory_key();
    }

    pub fn unlock_with_passphrase(&self, passphrase: &str) -> Result<(), String> {
        let _guard = self.lock_io()?;
        let VaultFileState::Passphrase(envelope) = self.read_state_unlocked()? else {
            return Err("Vault does not use a master passphrase.".to_string());
        };
        let salt = b64_decode(&envelope.kdf_salt_b64)?;
        if salt.is_empty() {
            return Err("Invalid vault.dat salt.".to_string());
        }
        let iterations = validate_kdf_iterations(envelope.kdf_iterations)?;
        let mut key = [0u8; AES_KEY_LEN];
        if let Err(err) =
            win32::pbkdf2_hmac_sha256(passphrase.as_bytes(), &salt, iterations, &mut key)
        {
            win32::wipe_bytes(&mut key);
            return Err(err);
        }
        if decode_passphrase_payload(&envelope, &key).is_err() {
            win32::wipe_bytes(&mut key);
            return Err("Incorrect vault master passphrase.".to_string());
        }
        let sealed = SealedRamBuffer::new(&key);
        win32::wipe_bytes(&mut key);
        *self.lock_key()? = Some(sealed?);
        Ok(())
    }

    fn verify_and_decode_current(
        &self,
        envelope: &VaultEnvelope,
        current_passphrase: Option<&str>,
    ) -> Result<VaultPayload, String> {
        let Some(current) = current_passphrase.filter(|s| !s.is_empty()) else {
            return Err("Current master passphrase is required.".to_string());
        };
        let salt = b64_decode(&envelope.kdf_salt_b64)?;
        if salt.is_empty() {
            return Err("Invalid vault.dat salt.".to_string());
        }
        let iterations = validate_kdf_iterations(envelope.kdf_iterations)?;
        let mut key = [0u8; AES_KEY_LEN];
        if let Err(err) = win32::pbkdf2_hmac_sha256(current.as_bytes(), &salt, iterations, &mut key)
        {
            win32::wipe_bytes(&mut key);
            return Err(err);
        }
        let decoded = decode_passphrase_payload(envelope, &key);
        win32::wipe_bytes(&mut key);
        decoded.map_err(|_| "Incorrect current master passphrase.".to_string())
    }

    pub fn set_passphrase(
        &self,
        new_passphrase: &str,
        current_passphrase: Option<&str>,
    ) -> Result<(), String> {
        if new_passphrase.chars().count() < MIN_VAULT_PASSPHRASE_LEN {
            return Err("Master passphrase must be at least 8 characters long.".to_string());
        }
        let _guard = self.lock_io()?;
        let state = self.read_state_unlocked()?;
        let payload = match &state {
            VaultFileState::Passphrase(env) => {
                self.verify_and_decode_current(env, current_passphrase)?
            }
            VaultFileState::DpapiEntropy(env) => decode_dpapi_payload(env)?,
            VaultFileState::Missing => VaultPayload::default(),
        };
        let mut salt = [0u8; KDF_SALT_LEN];
        let mut nonce = [0u8; AES_GCM_NONCE_LEN];
        let mut key = [0u8; AES_KEY_LEN];
        let mut json = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
        drop(payload);
        let enc = (|| -> Result<(Vec<u8>, [u8; AES_GCM_TAG_LEN]), String> {
            win32::random_bytes(&mut salt)?;
            win32::random_bytes(&mut nonce)?;
            win32::pbkdf2_hmac_sha256(
                new_passphrase.as_bytes(),
                &salt,
                KDF_ITERATIONS_DEFAULT,
                &mut key,
            )?;
            let aad = build_envelope_aad(
                VAULT_ENVELOPE_VERSION,
                PROTECTION_PASSPHRASE,
                &salt,
                KDF_ITERATIONS_DEFAULT,
            )?;
            win32::aes256_gcm_encrypt(&key, &nonce, &aad, &json)
        })();
        win32::wipe_bytes(&mut json);
        let (ciphertext, tag) = match enc {
            Ok(pair) => pair,
            Err(err) => {
                win32::wipe_bytes(&mut key);
                return Err(err);
            }
        };
        let envelope = VaultEnvelope {
            envelope_version: VAULT_ENVELOPE_VERSION,
            protection: PROTECTION_PASSPHRASE.to_string(),
            kdf_salt_b64: base64_util::encode(&salt),
            kdf_iterations: KDF_ITERATIONS_DEFAULT,
            nonce_b64: base64_util::encode(&nonce),
            tag_b64: base64_util::encode(&tag),
            payload_b64: base64_util::encode(&ciphertext),
        };
        let write_res = self.write_envelope_file(&envelope);
        drop(envelope);
        match write_res {
            Ok(()) => {
                let sealed = SealedRamBuffer::new(&key);
                win32::wipe_bytes(&mut key);
                *self.lock_key()? = Some(sealed?);
                Ok(())
            }
            Err(err) => {
                win32::wipe_bytes(&mut key);
                Err(err)
            }
        }
    }

    pub fn remove_passphrase(&self, current_passphrase: Option<&str>) -> Result<(), String> {
        let _guard = self.lock_io()?;
        let state = self.read_state_unlocked()?;
        let payload = match &state {
            VaultFileState::Missing => {
                self.clear_in_memory_key();
                return Ok(());
            }
            VaultFileState::Passphrase(env) => {
                self.verify_and_decode_current(env, current_passphrase)?
            }
            VaultFileState::DpapiEntropy(env) => decode_dpapi_payload(env)?,
        };
        let envelope = self.build_envelope_for_save(&payload, None)?;
        drop(payload);
        self.write_envelope_file(&envelope)?;
        self.clear_in_memory_key();
        Ok(())
    }

    pub fn get_slot(&self, slot: VaultKeySlot) -> Result<Option<String>, String> {
        let _guard = self.lock_io()?;
        let state = self.read_state_unlocked()?;
        if matches!(state, VaultFileState::Passphrase(_)) && !self.has_in_memory_key() {
            return Ok(None);
        }
        let payload = self.decode_envelope(&state)?;
        let value = payload.slot(slot);
        Ok((!value.is_empty()).then(|| value.to_string()))
    }

    pub fn has_slot(&self, slot: VaultKeySlot) -> bool {
        self.get_slot(slot).ok().flatten().is_some()
    }

    pub fn set_slot(&self, slot: VaultKeySlot, value: &str) -> Result<(), String> {
        let _guard = self.lock_io()?;
        let state = self.read_state_unlocked()?;
        let mut passphrase_key = if matches!(state, VaultFileState::Passphrase(_)) {
            Some(self.current_key_unlocked()?)
        } else {
            None
        };
        let mut payload = match &state {
            VaultFileState::Missing => VaultPayload::default(),
            VaultFileState::DpapiEntropy(env) => decode_dpapi_payload(env)?,
            VaultFileState::Passphrase(env) => {
                decode_passphrase_payload(env, passphrase_key.as_ref().unwrap())?
            }
        };
        payload.version = VAULT_PAYLOAD_VERSION;
        let dst = payload.slot_mut(slot);
        win32::wipe_string(dst);
        dst.push_str(value);
        let envelope = self.build_envelope_for_save(&payload, passphrase_key.as_ref());
        drop(payload);
        if let Some(key) = passphrase_key.as_mut() {
            win32::wipe_bytes(key);
        }
        let envelope = envelope?;
        self.write_envelope_file(&envelope)
    }

    pub fn clear_slot(&self, slot: VaultKeySlot) -> Result<(), String> {
        self.set_slot(slot, "")
    }

    /// Removes the in-memory vault key and securely overwrites/deletes `vault.dat`,
    /// `vault.dat.bak`, and any leftover `.vault.dat.*.umayutmp` temp files.
    pub fn factory_reset(&self) -> Result<(), String> {
        let _guard = self.lock_io()?;
        self.clear_in_memory_key();
        let mut first_err: Option<String> = None;
        for path in [&self.vault_path, &self.backup_path] {
            if let Err(err) = win32::overwrite_and_remove_file(path)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        if let Some(parent) = self.vault_path.parent()
            && let Ok(entries) = fs::read_dir(parent)
        {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with(".vault.dat.") && name.ends_with(".umayutmp")
                    && let Err(err) = win32::overwrite_and_remove_file(&entry.path())
                    && first_err.is_none()
                {
                    first_err = Some(err);
                }
            }
        }
        if let Ok(mut done) = self.migrated_legacy.lock() {
            *done = false;
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    /// One-way migration of legacy Windows Credential Manager blobs into `vault.dat`.
    /// Removes a legacy target only after `vault.dat` commits and reads back cleanly.
    pub fn migrate_legacy_credentials(&self) {
        if cfg!(test) {
            return;
        }
        let Ok(mut done) = self.migrated_legacy.lock() else {
            return;
        };
        if *done {
            return;
        }
        let legacy_slots: [(VaultKeySlot, &str, &[u8], bool); 5] = [
            (
                VaultKeySlot::Claude,
                crate::ai_security::CREDENTIAL_TARGET,
                crate::ai_security::LEGACY_DPAPI_ENTROPY,
                false,
            ),
            (
                VaultKeySlot::Google,
                crate::ai_security::GOOGLE_CREDENTIAL_TARGET,
                crate::ai_security::LEGACY_GOOGLE_DPAPI_ENTROPY,
                false,
            ),
            (
                VaultKeySlot::UmaMoe,
                crate::ai_security::UMA_MOE_CREDENTIAL_TARGET,
                crate::ai_security::LEGACY_UMA_MOE_DPAPI_ENTROPY,
                false,
            ),
            (
                VaultKeySlot::SerpApi,
                crate::ai_security::SERPAPI_CREDENTIAL_TARGET,
                crate::ai_security::LEGACY_SERPAPI_DPAPI_ENTROPY,
                false,
            ),
            (
                VaultKeySlot::ChatLogMac,
                crate::ai_security::CHAT_LOG_MAC_CREDENTIAL_TARGET,
                crate::ai_security::LEGACY_CHAT_LOG_MAC_DPAPI_ENTROPY,
                true,
            ),
        ];

        // Avoid migrating into a locked passphrase-protected vault; wait until unlocked.
        if self.is_locked() {
            return;
        }

        let mut extracted: Vec<(VaultKeySlot, &str, String)> = Vec::new();
        for (slot, target, entropy, is_raw_bytes) in legacy_slots {
            let Ok(Some(blob)) = win32::credential_read(target) else {
                continue;
            };
            let Ok(mut plain) = win32::unprotect_secret(&blob, entropy) else {
                continue;
            };
            let value = if is_raw_bytes {
                base64_util::encode(&plain)
            } else {
                String::from_utf8_lossy(&plain).into_owned()
            };
            win32::wipe_bytes(&mut plain);
            if !value.is_empty() {
                extracted.push((slot, target, value));
            }
        }

        if extracted.is_empty() {
            *done = true;
            return;
        }

        let committed = (|| -> Result<Vec<&str>, String> {
            let _guard = self.lock_io()?;
            let state = self.read_state_unlocked()?;
            let mut passphrase_key = if matches!(state, VaultFileState::Passphrase(_)) {
                Some(self.current_key_unlocked()?)
            } else {
                None
            };
            let mut payload = match &state {
                VaultFileState::Missing => VaultPayload::default(),
                VaultFileState::DpapiEntropy(env) => decode_dpapi_payload(env)?,
                VaultFileState::Passphrase(env) => {
                    decode_passphrase_payload(env, passphrase_key.as_ref().unwrap())?
                }
            };
            let mut migrated_targets = Vec::new();
            let mut changed = false;
            for (slot, target, value) in &extracted {
                if payload.slot(*slot).is_empty() {
                    let dst = payload.slot_mut(*slot);
                    win32::wipe_string(dst);
                    dst.push_str(value);
                    changed = true;
                }
                migrated_targets.push(*target);
            }
            if changed || payload.is_empty() {
                payload.version = VAULT_PAYLOAD_VERSION;
                let envelope = self.build_envelope_for_save(&payload, passphrase_key.as_ref())?;
                self.write_envelope_file(&envelope)?;
            }
            if let Some(key) = passphrase_key.as_mut() {
                win32::wipe_bytes(key);
            }
            drop(payload);
            Ok(migrated_targets)
        })();

        for (_, _, mut val) in extracted {
            win32::wipe_string(&mut val);
        }

        if let Ok(targets) = committed {
            // Confirm vault reads back before deleting legacy CredMan records.
            if self.security_info().is_ok_and(|info| info.exists) {
                for target in targets {
                    let _ = win32::credential_delete(target);
                }
            }
            *done = true;
        }
    }
}

fn default_vault_path() -> PathBuf {
    let dir = crate::settings::path()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    dir.join(VAULT_FILE_NAME)
}

/// Process-wide vault instance targeting `%APPDATA%\UmaYu\vault.dat`.
pub(crate) fn vault() -> &'static SecretVault {
    static VAULT: OnceLock<SecretVault> = OnceLock::new();
    VAULT.get_or_init(|| SecretVault::new(default_vault_path()))
}

fn derive_vault_entropy() -> Vec<u8> {
    let sid = win32::current_user_sid().unwrap_or_default();
    let machine = std::env::var("COMPUTERNAME").unwrap_or_default();
    let appdata = std::env::var("APPDATA").unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(VAULT_ENTROPY_DOMAIN);
    hasher.update(b"|");
    hasher.update(sid.as_bytes());
    hasher.update(b"|");
    hasher.update(machine.as_bytes());
    hasher.update(b"|");
    hasher.update(appdata.as_bytes());
    hasher.finalize().to_vec()
}

fn b64_decode(input: &str) -> Result<Vec<u8>, String> {
    base64_util::decode(input.trim(), MAX_ENVELOPE_B64_BYTES)
        .ok_or_else(|| "Invalid vault.dat base64 payload.".to_string())
}

fn parse_envelope(outer: &[u8]) -> Result<VaultEnvelope, String> {
    let envelope: VaultEnvelope =
        serde_json::from_slice(outer).map_err(|_| "Invalid vault.dat envelope JSON.".to_string())?;
    if envelope.envelope_version != VAULT_ENVELOPE_VERSION {
        return Err("Unsupported vault.dat envelope version.".to_string());
    }
    Ok(envelope)
}

fn validate_kdf_iterations(iterations: u32) -> Result<u32, String> {
    if !(KDF_ITERATIONS_MIN..=KDF_ITERATIONS_MAX).contains(&iterations) {
        return Err("Invalid vault.dat KDF iteration count.".to_string());
    }
    Ok(iterations)
}

fn build_envelope_aad(
    envelope_version: u32,
    protection: &str,
    salt: &[u8],
    iterations: u32,
) -> Result<Vec<u8>, String> {
    let prot_bytes = protection.as_bytes();
    let prot_len = u32::try_from(prot_bytes.len()).map_err(|_| "AAD protection too long")?;
    let salt_len = u32::try_from(salt.len()).map_err(|_| "AAD salt too long")?;
    let mut aad = Vec::with_capacity(
        VAULT_AAD_PREFIX.len() + 4 + 4 + prot_bytes.len() + 4 + salt.len() + 4,
    );
    aad.extend_from_slice(VAULT_AAD_PREFIX);
    aad.extend_from_slice(&envelope_version.to_be_bytes());
    aad.extend_from_slice(&prot_len.to_be_bytes());
    aad.extend_from_slice(prot_bytes);
    aad.extend_from_slice(&salt_len.to_be_bytes());
    aad.extend_from_slice(salt);
    aad.extend_from_slice(&iterations.to_be_bytes());
    Ok(aad)
}

fn decode_dpapi_payload(envelope: &VaultEnvelope) -> Result<VaultPayload, String> {
    let mut plain = b64_decode(&envelope.payload_b64)?;
    let parsed = serde_json::from_slice::<VaultPayload>(&plain)
        .map_err(|_| "Unable to parse vault.dat payload.".to_string());
    win32::wipe_bytes(&mut plain);
    parsed
}

fn decode_passphrase_payload(
    envelope: &VaultEnvelope,
    key: &[u8; AES_KEY_LEN],
) -> Result<VaultPayload, String> {
    let salt = b64_decode(&envelope.kdf_salt_b64)?;
    let iterations = validate_kdf_iterations(envelope.kdf_iterations)?;
    let nonce_vec = b64_decode(&envelope.nonce_b64)?;
    let tag_vec = b64_decode(&envelope.tag_b64)?;
    let ciphertext = b64_decode(&envelope.payload_b64)?;
    let nonce: [u8; AES_GCM_NONCE_LEN] = nonce_vec
        .try_into()
        .map_err(|_| "Invalid vault.dat nonce length.".to_string())?;
    let tag: [u8; AES_GCM_TAG_LEN] = tag_vec
        .try_into()
        .map_err(|_| "Invalid vault.dat authentication tag length.".to_string())?;
    let aad = build_envelope_aad(
        envelope.envelope_version,
        &envelope.protection,
        &salt,
        iterations,
    )?;
    let mut plain = win32::aes256_gcm_decrypt(key, &nonce, &aad, &ciphertext, &tag)?;
    let parsed = serde_json::from_slice::<VaultPayload>(&plain)
        .map_err(|_| "Unable to parse vault.dat payload.".to_string());
    win32::wipe_bytes(&mut plain);
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_vault_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "umayu_vault_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn sealed_ram_buffer_roundtrip_health() {
        let (ok, _locked) = probe_ram_sealing_health();
        if cfg!(windows) {
            assert!(ok, "CryptProtectMemory round-trip must succeed on Windows");
        }
    }

    #[cfg(windows)]
    #[test]
    fn dpapi_vault_roundtrip_and_passphrase_lifecycle() {
        let fake_claude = concat!("sk-", "ant-test-key-1234567890");
        let fake_google = concat!("AIza", "Test12345678901234567890");
        let dir = temp_vault_dir("lifecycle");
        let vault = SecretVault::new(dir.join("vault.dat"));
        vault.set_slot(VaultKeySlot::Claude, fake_claude).unwrap();
        assert_eq!(
            vault.get_slot(VaultKeySlot::Claude).unwrap().as_deref(),
            Some(fake_claude)
        );
        assert!(vault.backup_path().is_file());

        // Set passphrase (reject short).
        assert!(vault.set_passphrase("short", None).is_err());
        vault.set_passphrase("correct-horse-battery", None).unwrap();
        assert!(vault.has_passphrase());
        assert!(!vault.is_locked());

        // Lock clears RAM key and blocks reads until unlocked.
        vault.lock_now();
        assert!(vault.is_locked());
        assert_eq!(vault.get_slot(VaultKeySlot::Claude).unwrap(), None);
        assert!(vault.set_slot(VaultKeySlot::Google, fake_google).is_err());

        // Wrong passphrase rejected; right passphrase restores access.
        assert!(vault.unlock_with_passphrase("wrong-passphrase").is_err());
        assert!(vault.is_locked());
        vault.unlock_with_passphrase("correct-horse-battery").unwrap();
        assert!(!vault.is_locked());
        assert_eq!(
            vault.get_slot(VaultKeySlot::Claude).unwrap().as_deref(),
            Some(fake_claude)
        );

        // Changing/removing requires current passphrase.
        assert!(vault.set_passphrase("new-passphrase-123", None).is_err());
        assert!(vault.remove_passphrase(Some("wrong")).is_err());
        vault
            .set_passphrase("new-passphrase-123", Some("correct-horse-battery"))
            .unwrap();
        vault.remove_passphrase(Some("new-passphrase-123")).unwrap();
        assert!(!vault.has_passphrase());
        assert_eq!(
            vault.get_slot(VaultKeySlot::Claude).unwrap().as_deref(),
            Some(fake_claude)
        );

        // Factory reset securely removes vault and backup.
        vault.factory_reset().unwrap();
        assert!(!vault.vault_path().exists());
        assert!(!vault.backup_path().exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn canonical_aad_binds_envelope_metadata() {
        let salt = [7u8; KDF_SALT_LEN];
        let a = build_envelope_aad(3, PROTECTION_PASSPHRASE, &salt, KDF_ITERATIONS_DEFAULT).unwrap();
        let b = build_envelope_aad(3, PROTECTION_PASSPHRASE, &salt, KDF_ITERATIONS_DEFAULT + 1)
            .unwrap();
        let c = build_envelope_aad(2, PROTECTION_PASSPHRASE, &salt, KDF_ITERATIONS_DEFAULT).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, c);
    }
}
