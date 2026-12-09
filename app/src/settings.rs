//! Per-user settings in %APPDATA%\UmaYu\settings.json (theme, saved API key).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once};

use serde_json::Value;

static MIGRATE: Once = Once::new();
static SETTINGS_LOCK: Mutex<()> = Mutex::new(());
/// Parsed `settings.json` document kept in RAM, keyed by its resolved path so calls that
/// target a different file (tests, temp paths) never share a stale document.
static SETTINGS_CACHE: Mutex<Option<(PathBuf, Value)>> = Mutex::new(None);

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
    let tmp = p.with_file_name("settings.json.tmp");
    let mut persisted = false;
    if std::fs::write(&tmp, payload.as_bytes()).is_ok() {
        // The owner-only ACL is applied to the temp file, so the rename cannot drop it: every
        // write replaces the file, and a folder-level inheritance would not survive the replace.
        let _ = crate::win32::restrict_file_to_current_user(&tmp);
        if std::fs::rename(&tmp, p).is_ok() {
            persisted = true;
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    if !persisted {
        if std::fs::write(p, payload.as_bytes()).is_err() {
            return false;
        }
        let _ = crate::win32::restrict_file_to_current_user(p);
    }
    *cache = Some((p.to_path_buf(), all));
    true
}

/// Set one key, keeping the others. `Value::Null` removes it.
pub fn set(key: &str, value: Value) -> bool {
    let Some(p) = path() else { return false };
    set_at(&p, key, value)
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
        assert!(!dir.join("settings.json.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
