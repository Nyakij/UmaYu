//! Full factory reset: wipe all user data, settings, caches, chat history, saved credentials
//! and the Windows startup entry, then restore the first-launch blank templates.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

/// AppData subdirectory owned by UmaYu and its legacy umaLord name.
const APPDATA_DIRS: [&str; 2] = ["UmaYu", "umaLord"];

/// User-data directories under the data root, relative to it.
const ROOT_REMOVE_DIRS: &[&[&str]] = &[
    &["account"],
    &["plans"],
    &["results"],
    &["profiles"],
    &["knowledge", "digest"],
    &["exports", "audio"],
    &["tools", "opencode"],
];

/// User-data files under the data root, relative to it.
const ROOT_REMOVE_FILES: &[&[&str]] = &[&["insights.md"]];

/// Runtime directories under `%APPDATA%\UmaYu` (and legacy `%APPDATA%\umaLord`).
const APPDATA_REMOVE_DIRS: &[&[&str]] = &[
    &["cache"],
    &["chat_history"],
    &["chat_logs"],
    &["agent"],
    &["opencode"],
    &["profiles"],
    &["logs"],
    &["reports"],
    &["unity_ui"],
];

/// Runtime files under `%APPDATA%\UmaYu` (and legacy `%APPDATA%\umaLord`).
const APPDATA_REMOVE_FILES: &[&[&str]] = &[
    &["settings.json"],
    &["vault.dat"],
    &["vault.dat.bak"],
    &["live_certification.json"],
    &["live_dev_overrides.json"],
    &["uma_yu_live.json"],
];

/// How long the reset worker waits for detached Unity Live/Race children before killing them.
pub(crate) const CHILD_SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// How often the reset progress modal asks for another frame while the worker runs.
pub(crate) const FACTORY_RESET_REPAINT_INTERVAL: Duration = Duration::from_millis(33);

/// What the factory reset removed, recreated and could not clear.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FactoryResetReport {
    pub(crate) root_paths_removed: Vec<String>,
    pub(crate) appdata_paths_removed: Vec<String>,
    pub(crate) templates_restored: bool,
    pub(crate) credentials_removed: Vec<String>,
    pub(crate) startup_entry_removed: bool,
    pub(crate) errors: Vec<String>,
}

impl FactoryResetReport {
    pub(crate) fn succeeded(&self) -> bool {
        self.errors.is_empty()
    }

    pub(crate) fn summary(&self) -> String {
        format!(
            "root_paths={} appdata_paths={} credentials={} startup_entry={} templates={} errors={}",
            self.root_paths_removed.len(),
            self.appdata_paths_removed.len(),
            self.credentials_removed.len(),
            self.startup_entry_removed,
            self.templates_restored,
            self.errors.len()
        )
    }
}

/// Wipes the user's data root, `%APPDATA%\UmaYu` + legacy `%APPDATA%\umaLord`, saved credentials
/// and the Windows startup entry. Both roots are explicit so tests can target temp directories;
/// neither reads the environment. OS integration is skipped in test builds so tests never touch
/// the real Credential Manager or registry.
pub(crate) fn execute_factory_reset(
    root: Option<&Path>,
    appdata_base: Option<&Path>,
) -> FactoryResetReport {
    let mut report = FactoryResetReport::default();
    if let Some(root) = root {
        reset_root(root, &mut report);
    }
    if let Some(base) = appdata_base {
        for dir in APPDATA_DIRS {
            reset_appdata_dir(&base.join(dir), &mut report);
        }
    }
    if !cfg!(test) {
        clear_credentials(&mut report);
        clear_startup_entry(&mut report);
    }
    report
}

fn reset_root(root: &Path, report: &mut FactoryResetReport) {
    if crate::win32::is_reparse_point(root) || !is_known_root(root) {
        report.errors.push(format!(
            "{} is not a recognized UmaYu data root; user data was left untouched",
            root.display()
        ));
        return;
    }
    for parts in ROOT_REMOVE_DIRS {
        remove_path_checked(&join_parts(root, parts), report, "root");
    }
    for parts in ROOT_REMOVE_FILES {
        remove_path_checked(&join_parts(root, parts), report, "root");
    }
    match crate::profile::ensure_account(root) {
        Ok(()) => report.templates_restored = true,
        Err(error) => report
            .errors
            .push(format!("could not recreate blank account templates: {error}")),
    }
}

fn reset_appdata_dir(dir: &Path, report: &mut FactoryResetReport) {
    if crate::win32::is_reparse_point(dir) {
        report.errors.push(format!(
            "refused to clean reparse point: {}",
            dir.display()
        ));
        return;
    }
    for parts in APPDATA_REMOVE_DIRS {
        remove_path_checked(&join_parts(dir, parts), report, "appdata");
    }
    for parts in APPDATA_REMOVE_FILES {
        let path = join_parts(dir, parts);
        if matches!(parts, &["vault.dat"] | &["vault.dat.bak"]) {
            if path.exists() {
                match crate::win32::overwrite_and_remove_file(&path) {
                    Ok(()) => report.appdata_paths_removed.push(path.display().to_string()),
                    Err(error) => report.errors.push(error),
                }
            }
        } else {
            remove_path_checked(&path, report, "appdata");
        }
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(".vault.dat.") && name.ends_with(".umayutmp") {
                match crate::win32::overwrite_and_remove_file(&entry.path()) {
                    Ok(()) => report
                        .appdata_paths_removed
                        .push(entry.path().display().to_string()),
                    Err(error) => report.errors.push(error),
                }
            }
        }
    }
}

fn join_parts(base: &Path, parts: &[&str]) -> PathBuf {
    parts.iter().fold(base.to_path_buf(), |path, part| path.join(part))
}

fn is_known_root(root: &Path) -> bool {
    root.is_dir()
        && (root.join(crate::data::CARDS_FILE).is_file()
            || root
                .join("knowledge")
                .join("data")
                .join("skills.json")
                .is_file())
}

fn remove_path_checked(path: &Path, report: &mut FactoryResetReport, area: &str) {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            report
                .errors
                .push(format!("could not inspect {}: {error}", path.display()));
            return;
        }
    };
    if crate::win32::is_reparse_point(path) {
        report.errors.push(format!(
            "refused to remove reparse point: {}",
            path.display()
        ));
        return;
    }
    let outcome = if meta.is_dir() {
        remove_dir_checked(path, report)
    } else {
        std::fs::remove_file(path)
            .map_err(|error| format!("could not remove file {}: {error}", path.display()))
    };
    match outcome {
        Ok(()) => {
            let shown = path.display().to_string();
            if area == "root" {
                report.root_paths_removed.push(shown);
            } else {
                report.appdata_paths_removed.push(shown);
            }
        }
        Err(error) => report.errors.push(error),
    }
}

fn remove_dir_checked(dir: &Path, report: &mut FactoryResetReport) -> Result<(), String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|error| format!("could not read folder {}: {error}", dir.display()))?;
    for entry in entries {
        let Ok(entry) = entry else {
            report
                .errors
                .push(format!("could not read an entry in {}", dir.display()));
            continue;
        };
        let child = entry.path();
        let meta = match std::fs::symlink_metadata(&child) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                report
                    .errors
                    .push(format!("could not inspect {}: {error}", child.display()));
                continue;
            }
        };
        if crate::win32::is_reparse_point(&child) {
            report.errors.push(format!(
                "refused to remove reparse point: {}",
                child.display()
            ));
            continue;
        }
        let outcome = if meta.is_dir() {
            remove_dir_checked(&child, report)
        } else {
            std::fs::remove_file(&child)
                .map_err(|error| format!("could not remove file {}: {error}", child.display()))
        };
        if let Err(error) = outcome {
            report.errors.push(error);
        }
    }
    std::fs::remove_dir(dir)
        .map_err(|error| format!("could not remove folder {}: {error}", dir.display()))
}

fn credential_slots() -> [(&'static str, fn() -> Result<(), String>); 6] {
    [
        (
            crate::ai_security::CREDENTIAL_TARGET,
            crate::ai_security::forget_key,
        ),
        (
            crate::ai_security::GOOGLE_CREDENTIAL_TARGET,
            crate::ai_security::forget_google_key,
        ),
        (
            crate::ai_security::COMMANDCODE_CREDENTIAL_TARGET,
            crate::ai_security::forget_commandcode_key,
        ),
        (
            crate::ai_security::UMA_MOE_CREDENTIAL_TARGET,
            crate::ai_security::forget_umamoe_key,
        ),
        (
            crate::ai_security::SERPAPI_CREDENTIAL_TARGET,
            crate::ai_security::forget_serpapi_key,
        ),
        (
            crate::ai_security::CHAT_LOG_MAC_CREDENTIAL_TARGET,
            crate::ai_security::forget_chat_log_mac_key,
        ),
    ]
}

fn clear_credentials(report: &mut FactoryResetReport) {
    if let Err(error) = crate::secret_vault::vault().factory_reset() {
        report
            .errors
            .push(format!("could not securely wipe vault.dat: {error}"));
    } else {
        report.credentials_removed.push("vault.dat".to_string());
    }
    for (target, clear) in credential_slots() {
        let _ = crate::win32::credential_delete(target);
        match clear() {
            Ok(()) => report.credentials_removed.push(target.to_string()),
            Err(error) => report
                .errors
                .push(format!("could not remove credential {target}: {error}")),
        }
    }
}

fn clear_startup_entry(report: &mut FactoryResetReport) {
    match crate::win32::startup_registry_remove() {
        Ok(()) => report.startup_entry_removed = true,
        Err(error) => report
            .errors
            .push(format!("could not remove the Windows startup entry: {error}")),
    }
}

/// Stages the reset progress modal reports while the background worker runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FactoryResetStage {
    StoppingServices,
    ClearingData,
    Finishing,
}

impl FactoryResetStage {
    pub(crate) fn label(self) -> &'static str {
        match self {
            FactoryResetStage::StoppingServices => "Stopping active services…",
            FactoryResetStage::ClearingData => "Deleting user data, settings and caches…",
            FactoryResetStage::Finishing => "Finishing reset…",
        }
    }

    fn progress(self) -> f32 {
        match self {
            FactoryResetStage::StoppingServices => 0.2,
            FactoryResetStage::ClearingData => 0.65,
            FactoryResetStage::Finishing => 0.95,
        }
    }
}

enum FactoryResetEvent {
    Stage(FactoryResetStage),
    Done(FactoryResetReport),
}

pub(crate) enum FactoryResetPoll {
    Running,
    Done(FactoryResetReport),
}

/// The background reset worker and its current progress stage.
pub(crate) struct FactoryResetJob {
    pub(crate) stage: FactoryResetStage,
    started_at: Instant,
    rx: Receiver<FactoryResetEvent>,
}

impl FactoryResetJob {
    pub(crate) fn spawn(
        root: Option<PathBuf>,
        appdata_base: Option<PathBuf>,
        stop_services: impl FnOnce() + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let started_at = Instant::now();
        thread::spawn(move || {
            let _ = tx.send(FactoryResetEvent::Stage(
                FactoryResetStage::StoppingServices,
            ));
            stop_services();
            let _ = tx.send(FactoryResetEvent::Stage(FactoryResetStage::ClearingData));
            let report = execute_factory_reset(root.as_deref(), appdata_base.as_deref());
            let _ = tx.send(FactoryResetEvent::Stage(FactoryResetStage::Finishing));
            let _ = tx.send(FactoryResetEvent::Done(report));
        });
        Self {
            stage: FactoryResetStage::StoppingServices,
            started_at,
            rx,
        }
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.started_at.elapsed()
    }

    pub(crate) fn progress(&self) -> f32 {
        self.stage.progress()
    }

    pub(crate) fn poll(&mut self) -> FactoryResetPoll {
        loop {
            match self.rx.try_recv() {
                Ok(FactoryResetEvent::Stage(stage)) => self.stage = stage,
                Ok(FactoryResetEvent::Done(report)) => return FactoryResetPoll::Done(report),
                Err(mpsc::TryRecvError::Empty) => return FactoryResetPoll::Running,
                Err(mpsc::TryRecvError::Disconnected) => {
                    return FactoryResetPoll::Done(FactoryResetReport {
                        errors: vec!["factory reset worker stopped unexpectedly".into()],
                        ..Default::default()
                    });
                }
            }
        }
    }
}

/// Modal and worker state owned by `App`.
#[derive(Default)]
pub(crate) struct FactoryResetUi {
    pub(crate) confirm_open: bool,
    pub(crate) typed: String,
    pub(crate) job: Option<FactoryResetJob>,
}

impl FactoryResetUi {
    pub(crate) fn is_active(&self) -> bool {
        self.confirm_open || self.job.is_some()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.job.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "umayu_factory_reset_{tag}_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn execute_factory_reset_wipes_user_data_and_restores_blank_templates() {
        let base = temp_dir("wipe");
        let root = base.join("repo");
        let appdata = base.join("appdata");

        touch(&root.join("knowledge/data/skills.json"), r#"{"keep":true}"#);
        touch(&root.join("knowledge/data/umas.json"), r#"{"keep":"uma"}"#);
        touch(&root.join("app/umayu.exe"), "exe");
        touch(&root.join("custom/keep.txt"), "keep");
        touch(&root.join("account/umas.md"), "old-account");
        touch(&root.join("plans/plan-one.md"), "old-plan");
        touch(&root.join("results/careers.md"), "old-result");
        touch(&root.join("insights.md"), "old-insight");
        touch(&root.join("profiles/backup.umalord.json"), "old-profile");
        touch(&root.join("knowledge/digest/owned.md"), "old-digest");
        touch(&root.join("exports/audio/song.wav"), "old-wav");
        touch(&root.join("tools/opencode/opencode.exe"), "old-opencode");

        let uma_yu = appdata.join("UmaYu");
        let legacy = appdata.join("umaLord");
        let mut appdata_files = vec![
            uma_yu.join("settings.json"),
            uma_yu.join("cache/event_banners/a.webp"),
            uma_yu.join("cache/umamoe/character.json"),
            uma_yu.join("chat_history/index.json"),
            uma_yu.join("chat_logs/conv-1.umalog.json"),
            uma_yu.join("agent/bridge.json"),
            uma_yu.join("opencode/state/db.sqlite"),
            uma_yu.join("profiles/p.umalord.json"),
            uma_yu.join("logs/app.log"),
            uma_yu.join("reports/bug.txt"),
            uma_yu.join("unity_ui/ui.json"),
            uma_yu.join("live_certification.json"),
            uma_yu.join("live_dev_overrides.json"),
            uma_yu.join("uma_yu_live.json"),
            legacy.join("settings.json"),
            legacy.join("cache/a.bin"),
            legacy.join("agent/a.json"),
            legacy.join("profiles/p.json"),
        ];
        for path in &appdata_files {
            touch(path, "old");
        }
        let keep_dll = uma_yu.join("sqlite3mc.dll");
        touch(&keep_dll, "dll");

        let report = execute_factory_reset(Some(&root), Some(&appdata));
        assert!(report.succeeded(), "unexpected errors: {:?}", report.errors);
        assert!(report.templates_restored);
        assert!(!report.root_paths_removed.is_empty());
        assert!(!report.appdata_paths_removed.is_empty());

        // Permanently removed directories must not exist after reset.
        // `account`, `plans`, `results`, and `insights.md` are wiped then recreated as blank templates.
        for removed in [
            "profiles",
            "knowledge/digest",
            "exports/audio",
            "tools/opencode",
        ] {
            assert!(!root.join(removed).exists(), "{removed} should be gone");
        }
        assert!(
            !root.join("plans/plan-one.md").exists(),
            "plans/plan-one.md should be gone"
        );
        assert!(root.join("insights.md").is_file());
        assert!(
            !std::fs::read_to_string(root.join("insights.md"))
                .unwrap()
                .contains("old-insight")
        );

        for path in appdata_files.drain(..) {
            assert!(!path.exists(), "{} should be gone", path.display());
        }
        assert!(keep_dll.is_file(), "sqlite3mc.dll must be preserved");
        assert!(root.join("app/umayu.exe").is_file());
        assert!(root.join("custom/keep.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(root.join("knowledge/data/skills.json")).unwrap(),
            r#"{"keep":true}"#
        );
        assert_eq!(
            std::fs::read_to_string(root.join("knowledge/data/umas.json")).unwrap(),
            r#"{"keep":"uma"}"#
        );

        for created in [
            "account/umas.md",
            "account/support_cards.md",
            "account/parents.md",
            "insights.md",
            "results/careers.md",
            "results/champions_meeting.md",
            "results/league_of_heroes.md",
            "results/sparks.md",
            "results/team_trials.md",
            "plans/_template.md",
        ] {
            assert!(root.join(created).is_file(), "{created} should be recreated");
        }
        assert!(
            !std::fs::read_to_string(root.join("account/umas.md"))
                .unwrap()
                .contains("old-account")
        );
        assert!(
            !std::fs::read_to_string(root.join("results/careers.md"))
                .unwrap()
                .contains("old-result")
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn clear_cache_drops_the_ram_copy_after_settings_are_deleted() {
        let dir = temp_dir("cache");
        let p = dir.join("settings.json");
        std::fs::write(&p, r#"{"theme":"sakura"}"#).unwrap();
        let _redirect = crate::settings::TestSettingsPath::redirect(&p);
        assert_eq!(
            crate::settings::get("theme"),
            Some(serde_json::json!("sakura"))
        );
        std::fs::remove_file(&p).unwrap();
        assert_eq!(
            crate::settings::get("theme"),
            Some(serde_json::json!("sakura"))
        );
        crate::settings::clear_cache();
        assert_eq!(crate::settings::get("theme"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_factory_reset_refuses_an_unknown_data_root() {
        let base = temp_dir("unknown");
        let root = base.join("not-umayu");
        touch(&root.join("keep.txt"), "keep");
        let report = execute_factory_reset(Some(&root), None);
        assert!(!report.succeeded());
        assert!(root.join("keep.txt").is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn factory_reset_credential_slots_include_the_chat_log_mac_key() {
        let targets: Vec<&str> = credential_slots().iter().map(|(target, _)| *target).collect();
        assert!(targets.contains(&crate::ai_security::CHAT_LOG_MAC_CREDENTIAL_TARGET));
    }
}
