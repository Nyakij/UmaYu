//! Per-user settings in %APPDATA%\UmaYu\settings.json (theme, saved API key).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once};

use serde_json::Value;

static MIGRATE: Once = Once::new();
static SETTINGS_LOCK: Mutex<()> = Mutex::new(());
/// Parsed `settings.json` document kept in RAM, keyed by its resolved path so calls that
/// target a different file (tests, temp paths) never share a stale document.
static SETTINGS_CACHE: Mutex<Option<(PathBuf, Value)>> = Mutex::new(None);

/// Bounded retries for the rename and ACL steps. Antivirus scanners, the search indexer and
/// other readers can briefly hold open a just-written file; those failures clear within a few
/// tens of milliseconds and are retried with a short backoff instead of failing the write.
const WRITE_RETRIES: usize = 6;
const RETRY_BACKOFF_MS: [u64; 5] = [15, 30, 45, 60, 60];
#[cfg(windows)]
const TRANSIENT_WRITE_ERRORS: [i32; 3] = [5, 32, 33];

/// Stage and OS error code of the last failed settings write; never stores the key's value.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WriteFailure {
    stage: &'static str,
    os_code: Option<i32>,
}

/// Last write failure diagnostic: key name, stage and OS error code only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SettingsWriteFailure {
    pub(crate) key: String,
    pub(crate) stage: &'static str,
    pub(crate) os_code: Option<i32>,
}

static LAST_WRITE_FAILURE: Mutex<Option<SettingsWriteFailure>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn last_write_failure() -> Option<SettingsWriteFailure> {
    LAST_WRITE_FAILURE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

#[cfg(test)]
thread_local! {
    /// A thread-local settings file override used by tests so they never touch the real
    /// `%APPDATA%\UmaYu\settings.json`.
    static TEST_PATH_OVERRIDE: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Redirects settings I/O on the current test thread to `path` until dropped.
#[cfg(test)]
pub(crate) struct TestSettingsPath {
    previous: Option<PathBuf>,
}

#[cfg(test)]
impl TestSettingsPath {
    pub(crate) fn redirect(path: &Path) -> Self {
        let previous = TEST_PATH_OVERRIDE.with(|slot| slot.replace(Some(path.to_path_buf())));
        Self { previous }
    }
}

#[cfg(test)]
impl Drop for TestSettingsPath {
    fn drop(&mut self) {
        TEST_PATH_OVERRIDE.with(|slot| *slot.borrow_mut() = self.previous.take());
    }
}

/// If the new `%APPDATA%\UmaYu` directory doesn't exist yet but the old `%APPDATA%\umaLord`
/// exists, rename it so settings, cache, and profiles are preserved.
pub fn migrate_appdata() {
    MIGRATE.call_once(|| {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let base = PathBuf::from(appdata);
            let old_dir = base.join("umaLord");
            let new_dir = base.join("UmaYu");
            if old_dir.exists() && !new_dir.exists() {
                let _ = std::fs::rename(old_dir, new_dir);
            }
        }
    });
}

pub fn path() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(path) = TEST_PATH_OVERRIDE.with(|slot| slot.borrow().clone()) {
        return Some(path);
    }
    migrate_appdata();
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("UmaYu").join("settings.json"))
}

fn read_all_at(p: &Path) -> Value {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Default::default()))
}

/// Reads one key. The document is parsed from disk at most once per process and then served
/// from RAM, so per-frame callers never touch the filesystem; [`set_at`] keeps the cache and
/// the file strictly in sync.
pub fn get(key: &str) -> Option<Value> {
    let p = path()?;
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cache = SETTINGS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = match cache.as_ref() {
        Some((cached, _)) => cached != &p,
        None => true,
    };
    if fresh {
        let all = read_all_at(&p);
        *cache = Some((p, all));
    }
    let (_, all) = cache.as_ref()?;
    all.get(key).cloned().filter(|v| !v.is_null())
}

/// Atomically read-modify-write one key at `p` under `SETTINGS_LOCK`. `Value::Null` removes it.
fn set_at(p: &Path, key: &str, value: Value) -> bool {
    let _guard = SETTINGS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut cache = SETTINGS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(dir) = p.parent() else {
        return false;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let mut all = match cache.as_ref() {
        Some((cached, all)) if cached == p => all.clone(),
        _ => read_all_at(p),
    };
    if let Some(map) = all.as_object_mut() {
        if value.is_null() {
            map.remove(key);
        } else {
            map.insert(key.to_string(), value);
        }
    }
    let payload = all.to_string();
    if let Err(failure) = write_atomically(p, payload.as_bytes()) {
        let diagnostic = SettingsWriteFailure {
            key: key.to_string(),
            stage: failure.stage,
            os_code: failure.os_code,
        };
        eprintln!(
            "settings: could not save key {:?} at {} (os error {:?})",
            diagnostic.key, diagnostic.stage, diagnostic.os_code
        );
        *LAST_WRITE_FAILURE.lock().unwrap_or_else(|e| e.into_inner()) = Some(diagnostic);
        return false;
    }
    *cache = Some((p.to_path_buf(), all));
    true
}

/// Replace `path` with `bytes` through a CSPRNG-named sibling, answering `false` on any failure.
///
/// The temp file is created with `create_new` (a name a link already points at cannot be
/// followed, and two writers cannot share one buffer) and limited to this account before the
/// rename. Permissions or I/O failures are reported instead of writing the document in place:
/// `settings.json` holds the sealed gate token, which must not land with inherited permissions.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), WriteFailure> {
    let Some(dir) = path.parent() else {
        return Err(WriteFailure {
            stage: "path",
            os_code: None,
        });
    };
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Err(WriteFailure {
            stage: "path",
            os_code: None,
        });
    };
    let temp = dir.join(format!(".{name}.{}.tmp", temp_suffix()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let written = options.open(&temp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    if let Err(err) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(WriteFailure {
            stage: "temp",
            os_code: err.raw_os_error(),
        });
    }
    acl_and_rename(&temp, path)
}

/// Atomically replace `path` with `bytes`, retrying transient Windows sharing errors.
/// Shared by settings and chat history storage so both get the same hardening.
pub(crate) fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_atomically(path, bytes)
        .map_err(|failure| format!("{} failed (os error {:?})", failure.stage, failure.os_code))
}

/// Applies the owner-only ACL and renames the temp file over `path`, retrying transient Windows
/// sharing errors with a short backoff.
fn acl_and_rename(temp: &Path, path: &Path) -> Result<(), WriteFailure> {
    let mut acl_result = crate::win32::restrict_file_to_current_user(temp);
    let mut acl_attempt = 1;
    while acl_result.is_err() && acl_attempt < WRITE_RETRIES {
        std::thread::sleep(backoff(acl_attempt - 1));
        acl_result = crate::win32::restrict_file_to_current_user(temp);
        acl_attempt += 1;
    }
    if acl_result.is_err() {
        let _ = std::fs::remove_file(temp);
        return Err(WriteFailure {
            stage: "acl",
            os_code: None,
        });
    }
    let mut rename_result = std::fs::rename(temp, path);
    let mut rename_attempt = 1;
    while let Err(err) = &rename_result {
        if rename_attempt >= WRITE_RETRIES || !is_transient_write_error(err) {
            break;
        }
        std::thread::sleep(backoff(rename_attempt - 1));
        rename_result = std::fs::rename(temp, path);
        rename_attempt += 1;
    }
    match rename_result {
        Ok(()) => Ok(()),
        Err(err) => {
            let os_code = err.raw_os_error();
            let _ = std::fs::remove_file(temp);
            Err(WriteFailure {
                stage: "rename",
                os_code,
            })
        }
    }
}

fn backoff(failed_attempt: usize) -> std::time::Duration {
    let ms = RETRY_BACKOFF_MS[failed_attempt.min(RETRY_BACKOFF_MS.len() - 1)];
    std::time::Duration::from_millis(ms)
}

fn is_transient_write_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        matches!(err.raw_os_error(), Some(code) if TRANSIENT_WRITE_ERRORS.contains(&code))
    }
    #[cfg(not(windows))]
    {
        err.kind() == std::io::ErrorKind::PermissionDenied
    }
}

/// 128 bits of CSPRNG output as lowercase hex.
///
/// The name only has to be unguessable enough that two writers never pick the same file, and
/// `create_new` refuses a collision outright; a machine whose generator refuses still gets an
/// unusable-to-predict-enough value from the clock and the process id.
fn temp_suffix() -> String {
    let mut bytes = [0u8; 16];
    if crate::win32::random_bytes(&mut bytes).is_ok() {
        return bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!("{:x}{:x}", std::process::id(), nanos)
}

/// Set one key, keeping the others. `Value::Null` removes it.
pub fn set(key: &str, value: Value) -> bool {
    let Some(p) = path() else { return false };
    set_at(&p, key, value)
}

/// Settings key for the global opt-in Developer mode switch (defaults to `false`).
pub const DEVELOPER_MODE_KEY: &str = "developer_mode";

/// Whether global Developer mode is enabled (`developer_mode`, default `false`).
pub fn developer_mode() -> bool {
    get(DEVELOPER_MODE_KEY)
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// Persists the global Developer mode switch (`developer_mode`).
pub fn set_developer_mode(on: bool) -> bool {
    set(DEVELOPER_MODE_KEY, Value::Bool(on))
}

/// Drops the in-memory copy of `settings.json` so the next read comes from disk.
/// Used after the file is removed (factory reset) so stale values never persist.
pub fn clear_cache() {
    SETTINGS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_set_at_preserves_all_keys() {
        let dir = std::env::temp_dir().join(format!(
            "umayu_settings_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let p = dir.join("settings.json");

        std::thread::scope(|s| {
            for i in 0..8 {
                let p = &p;
                s.spawn(move || {
                    for j in 0..10 {
                        let k = format!("k_{i}_{j}");
                        assert!(set_at(p, &k, Value::from(i * 100 + j)));
                    }
                });
            }
        });

        let all = read_all_at(&p);
        for i in 0..8 {
            for j in 0..10 {
                let k = format!("k_{i}_{j}");
                assert_eq!(all.get(&k).and_then(Value::as_i64), Some(i * 100 + j));
            }
        }
        let names = std::fs::read_dir(&dir)
            .expect("scratch dir")
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .map(|name| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            names.iter().filter(|name| name.ends_with(".tmp")).count(),
            0,
            "no temp file survives a successful write: {names:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_failure_records_key_stage_and_error_code_without_value() {
        let dir = std::env::temp_dir().join(format!(
            "umayu_settings_fail_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let p = dir.join("settings.json");
        std::fs::create_dir(&p).expect("blocking directory");
        let wrote = set_at(&p, "game_path", Value::String("C:\\private\\path".into()));
        assert!(!wrote);
        let failure = last_write_failure().expect("failure recorded");
        assert_eq!(failure.key, "game_path");
        assert_eq!(failure.stage, "rename");
        assert!(failure.os_code.is_some());
        assert!(!format!("{failure:?}").contains("private"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn developer_mode_defaults_false_and_persists() {
        let dir = std::env::temp_dir().join(format!(
            "umayu_settings_dev_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let p = dir.join("settings.json");
        let _guard = TestSettingsPath::redirect(&p);
        assert!(!developer_mode());
        assert!(set_developer_mode(true));
        assert!(developer_mode());
        assert!(set_developer_mode(false));
        assert!(!developer_mode());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
