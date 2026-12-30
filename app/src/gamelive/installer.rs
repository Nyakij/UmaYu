//! Installing the `UmaYuLive` add-on: prerequisite probe, then the download, patch and install
//! pipeline (a Unity batch build follows in a later stage).
//!
//! UmaYu never bundles `UmaViewer` sources or game assets. Everything the 3D companion needs is
//! fetched on the user's own machine from `Nyakij/UmaYuLive` (the add-on kit) and from the pinned
//! `katboi01/UmaViewer` revision that kit's patch manifest names, so the probe here only looks at
//! what this PC already provides: a Unity Editor, its Windows IL2CPP module, the Visual Studio C++
//! toolset, `curl.exe`, and the free space the workspace needs.
//!
//! The pipeline itself runs on a worker thread with progress events and cancellable child
//! processes, and every archive entry and manifest path is validated before it is written.

use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// The add-on kit: setup script, `addon/` files and the patch manifest.
pub const ADDON_REPOSITORY: &str = "https://github.com/Nyakij/UmaYuLive";
/// Default-branch archive of [`ADDON_REPOSITORY`]: the default download source.
pub const ADDON_ARCHIVE_URL: &str =
    "https://github.com/Nyakij/UmaYuLive/archive/refs/heads/main.zip";
/// The standalone installer shipped inside the kit; the guide card prints its name.
pub const ADDON_SETUP_SCRIPT: &str = "Setup-UmaYuLive.bat";
/// Upstream viewer revision the add-on's patches are authored against.
pub const PINNED_UPSTREAM_COMMIT: &str = "07f82e9fa08f23c1cda3a9be3045a09372eae8bb";
/// [`PINNED_UPSTREAM_COMMIT`] shortened, the form the UI and the docs use.
pub const PINNED_UPSTREAM_COMMIT_SHORT: &str = "07f82e9f";
/// The pinned commit's page, linked from the setup guide.
pub const PINNED_UPSTREAM_URL: &str =
    "https://github.com/katboi01/UmaViewer/commit/07f82e9fa08f23c1cda3a9be3045a09372eae8bb";
/// The upstream project the add-on patches.
pub const UPSTREAM_REPOSITORY_URL: &str = "https://github.com/katboi01/UmaViewer";
/// Unity Editor versions the pinned project builds with, most preferred first.
pub const COMPATIBLE_UNITY_VERSIONS: [&str; 2] = ["2022.3.62f3", "2022.3.62f1"];
/// Pinned build target of the patch kit: Unity's Windows IL2CPP player variation.
const IL2CPP_VARIATION: [&str; 5] = [
    "Data",
    "PlaybackEngines",
    "WindowsStandaloneSupport",
    "Variations",
    "win64_player_nondevelopment_il2cpp",
];
/// The player executable a finished build writes into the output folder.
const PLAYER_EXE: &str = "UmaYuLive.exe";
/// Files a finished `UmaYuLive.exe` build must carry next to the executable.
const BUILD_PARTS: [&str; 2] = ["UnityPlayer.dll", "GameAssembly.dll"];
/// The player data folder a finished build must carry.
const PLAYER_DATA_DIR: &str = "UmaYuLive_Data";
/// Explicit `Unity.exe` override; empty means auto-detect.
pub const SETTING_UNITY_EDITOR_EXE: &str = "gamelive_unity_editor_exe";
/// Workspace root override; empty means [`default_work_dir`].
pub const SETTING_WORK_DIR: &str = "gamelive_setup_work_dir";
/// A local `UmaYuLive` kit folder; when set the kit is read from disk instead of downloaded.
pub const SETTING_ADDON_LOCAL_DIR: &str = "gamelive_addon_local_dir";
/// The configured `UmaYuLive.exe` path.
pub const SETTING_UNITY_EXE: &str = "gamelive_unity_exe";
/// Whether a finished build strips Unity's debug folders and symbols.
pub const SETTING_CLEAN_BUILD: &str = "gamelive_setup_clean_build";
/// Build output folder inside the workspace.
const BUILD_SUBDIR: &str = "build";
/// Where the extracted add-on kit lands inside the workspace.
const ADDON_KIT_SUBDIR: &str = "addon_kit";
/// Where the patched Unity project lands inside the workspace.
const PROJECT_SUBDIR: &str = "project";
/// Where downloaded archives are cached inside the workspace.
const CACHE_SUBDIR: &str = "cache";
/// The kit's patch manifest, relative to the kit root.
const MANIFEST_PATH: &str = "patches/manifest.json";
/// The kit's list of upstream files the add-on replaces, relative to the kit root.
const DELETE_LIST_PATH: &str = "patches/delete_files.json";
/// The kit's add-on file tree, relative to the kit root.
const ADDON_TREE: &str = "addon";
/// The format id every `.upatch.json` must carry.
const UPATCH_FORMAT: &str = "umayulive-upatch-v1";
/// Upstream file whose disappearance means an antivirus ate the archive.
const QUARANTINE_PROBE: &str = "Assets/Plugins/CySpringPlugin.dll";
/// Unity's import cache: kept across rebuilds because re-importing the project costs minutes.
const LIBRARY_DIR: &str = "Library";
/// How often a running download reports how many bytes it has written.
const DOWNLOAD_POLL: Duration = Duration::from_millis(200);
/// How often a running Unity build re-reads its log for milestones and the log tail.
const BUILD_POLL: Duration = Duration::from_millis(500);
/// How many trailing `build.log` lines the live log keeps for inspection.
const BUILD_TAIL_LINES: usize = 80;
/// The editor method the add-on's `Assets/Editor/UmaYuLiveBuildScript.cs` exposes.
const BUILD_METHOD: &str = "UmaYuLiveBuildScript.BuildWindows64";
/// Debug folders a clean build removes: Unity's crash-report and backup pages.
const DEBUG_DIR_SUFFIXES: [&str; 2] = ["_DoNotShip", "_BackUpThisFolder"];
/// Debug file extensions a clean build removes.
const DEBUG_FILE_SUFFIX: &str = ".pdb";
/// The line ending a patch target asks for when it is not LF.
const CRLF: &str = "\r\n";
/// UTF-8 byte-order mark, stripped before hashing and re-added when a patch target asks for it.
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// The workspace downloads land in: `%LOCALAPPDATA%\UmaYu\umayulive` unless
/// `gamelive_setup_work_dir` names another folder.
pub fn work_dir() -> PathBuf {
    let configured = crate::settings::get(SETTING_WORK_DIR)
        .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty());
    match configured {
        Some(dir) => PathBuf::from(dir),
        None => default_work_dir(),
    }
}

/// [`work_dir`] with no override applied.
///
/// `%LOCALAPPDATA%` and not `%APPDATA%`: a patched Unity project with its `Library\` cache reaches
/// several gigabytes, which does not belong in a roaming profile.
pub fn default_work_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .or_else(|| crate::settings::path().and_then(|p| p.parent().map(Path::to_path_buf)))
        .unwrap_or_else(std::env::temp_dir);
    base.join("UmaYu").join("umayulive")
}

/// Where a finished build lands: `<work>\build\UmaYuLive.exe`.
pub fn build_dir() -> PathBuf {
    work_dir().join(BUILD_SUBDIR)
}

/// An installed Unity Editor the pinned project can be built with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnityEditor {
    /// The `2022.3.62f3`-style version, or an empty string when the path carries none.
    pub version: String,
    /// Path to `Unity.exe`.
    pub exe: PathBuf,
}

/// What `gamelive_unity_exe` currently points at.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum InstalledExe {
    /// No path configured yet.
    #[default]
    NotConfigured,
    /// A path that does not name a file.
    Missing(PathBuf),
    /// The executable exists but its build is incomplete.
    Incomplete {
        exe: PathBuf,
        /// Player files the build is missing.
        missing: Vec<String>,
    },
    /// Executable and player files are all present.
    Ready(PathBuf),
}

/// One prerequisite probe's result, read by the setup guide card.
#[derive(Debug, Clone, Default)]
pub struct PrereqReport {
    /// The best compatible Unity Editor found, if any.
    pub editor: Option<UnityEditor>,
    /// The Windows IL2CPP player variation exists inside [`Self::editor`].
    pub il2cpp: bool,
    /// Visual Studio 2022's C++ toolset is installed.
    pub vs_cpp_tools: bool,
    /// `curl.exe`, the downloader the pipeline runs.
    pub curl_exe: Option<PathBuf>,
    /// Workspace the pipeline will write into.
    pub work_dir: PathBuf,
    /// Free bytes on the workspace's drive, when the drive could be measured.
    pub free_disk_bytes: Option<u64>,
    /// State of the configured `UmaYuLive.exe`.
    pub installed_exe: InstalledExe,
}

impl PrereqReport {
    /// Whether every tool the automatic build needs is present.
    pub fn tools_ready(&self) -> bool {
        self.editor.is_some() && self.il2cpp && self.vs_cpp_tools && self.curl_exe.is_some()
    }
}

/// The last probe result plus the in-flight one, polled once per frame by the UI.
#[derive(Default)]
pub struct PrereqProbe {
    rx: Option<Receiver<PrereqReport>>,
    /// Most recent finished probe.
    pub report: Option<PrereqReport>,
}

impl PrereqProbe {
    /// Starts a probe unless one is already in flight or a previous report exists, so the guide
    /// can call this every frame without restarting the probe once a result is on screen.
    pub fn start_if_idle(&mut self) {
        if self.rx.is_none() && self.report.is_none() {
            self.rx = Some(probe_prereqs_async());
        }
    }

    /// Starts a fresh probe, clearing any result on screen.
    pub fn recheck(&mut self) {
        self.report = None;
        self.rx = Some(probe_prereqs_async());
    }

    /// Whether a probe is running.
    pub fn is_probing(&self) -> bool {
        self.rx.is_some()
    }

    /// Takes a finished probe, if one arrived. Returns `true` when [`Self::report`] changed.
    pub fn poll(&mut self) -> bool {
        let Some(rx) = self.rx.as_ref() else {
            return false;
        };
        match rx.try_recv() {
            Ok(report) => {
                self.report = Some(report);
                self.rx = None;
                true
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.rx = None;
                false
            }
        }
    }
}

/// Probes every prerequisite on a background thread and hands the report back over a channel.
pub fn probe_prereqs_async() -> Receiver<PrereqReport> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let _ = tx.send(probe_prereqs());
    });
    rx
}

/// Detects Unity, its IL2CPP module, the Visual Studio C++ toolset, `curl.exe`, the workspace and
/// the current build. Runs external tools, so only call it off the UI thread.
pub fn probe_prereqs() -> PrereqReport {
    let editor = find_unity_editor();
    let il2cpp = editor.as_ref().is_some_and(has_il2cpp_variation);
    let work_dir = work_dir();
    PrereqReport {
        il2cpp,
        vs_cpp_tools: detect_vs_cpp_tools(),
        curl_exe: find_curl(),
        free_disk_bytes: free_disk_bytes(&work_dir),
        installed_exe: inspect_installed_exe(),
        editor,
        work_dir,
    }
}

/// The compatible Unity Editor to build with: the saved override when it points at a real
/// `Unity.exe`, otherwise the first [`COMPATIBLE_UNITY_VERSIONS`] entry found on this machine.
pub fn find_unity_editor() -> Option<UnityEditor> {
    if let Some(exe) = configured_editor_exe() {
        return Some(UnityEditor {
            version: version_of(&exe),
            exe,
        });
    }
    let mut found = hub_editors();
    for root in hub_install_roots() {
        for version in COMPATIBLE_UNITY_VERSIONS {
            let exe = root.join(version).join("Editor").join("Unity.exe");
            if exe.is_file() {
                found.push(UnityEditor {
                    version: version.to_string(),
                    exe,
                });
            }
        }
    }
    COMPATIBLE_UNITY_VERSIONS
        .iter()
        .find_map(|v| found.iter().find(|e| e.version == *v).cloned())
}

/// The `Unity.exe` the user pinned in `gamelive_unity_editor_exe`, when it exists.
pub fn configured_editor_exe() -> Option<PathBuf> {
    let raw = crate::settings::get(SETTING_UNITY_EDITOR_EXE)
        .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())?;
    let exe = PathBuf::from(raw);
    exe.is_file().then_some(exe)
}

/// The `UmaYuLive.exe` path saved in settings (`gamelive_unity_exe`), trimmed.
pub fn configured_exe() -> Option<String> {
    crate::settings::get(SETTING_UNITY_EXE)
        .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
}

/// Whether a finished build strips Unity's debug folders and symbols
/// (`gamelive_setup_clean_build`, default on: a shipped build does not need them).
pub fn clean_build() -> bool {
    match crate::settings::get(SETTING_CLEAN_BUILD) {
        Some(serde_json::Value::Bool(on)) => on,
        _ => true,
    }
}

/// The kit folder the user pointed at (`gamelive_addon_local_dir`), when it is a folder: the
/// offline path that skips the GitHub download.
pub fn addon_local_dir() -> Option<PathBuf> {
    let raw = crate::settings::get(SETTING_ADDON_LOCAL_DIR)
        .and_then(|v| v.as_str().map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())?;
    let dir = PathBuf::from(raw);
    dir.is_dir().then_some(dir)
}

/// Where `<editor>` keeps the Windows IL2CPP player: the variation every build of the pinned
/// project needs.
fn has_il2cpp_variation(editor: &UnityEditor) -> bool {
    let Some(mut path) = editor.exe.parent().map(Path::to_path_buf) else {
        return false;
    };
    for part in IL2CPP_VARIATION {
        path.push(part);
    }
    path.is_dir()
}

/// Unity Editors registered with Unity Hub, read from its own registry file. Both the Hub 3.x
/// `data[]` shape and the older `editor-<version>` map are accepted.
fn hub_editors() -> Vec<UnityEditor> {
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return Vec::new();
    };
    let registry = PathBuf::from(appdata)
        .join("UnityHub")
        .join("editors-v2.json");
    let Ok(text) = std::fs::read_to_string(&registry) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let items: Vec<&serde_json::Value> = match value.get("data") {
        Some(serde_json::Value::Array(rows)) => rows.iter().collect(),
        Some(serde_json::Value::Object(map)) => map.values().collect(),
        // The legacy shape is the bare map of entries.
        _ => match value.as_object() {
            Some(map) => map.values().collect(),
            None => return Vec::new(),
        },
    };
    let mut editors = Vec::new();
    for item in items {
        let location = item
            .get("location")
            .and_then(|v| v.as_str())
            .map(PathBuf::from);
        let version = item
            .get("version")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| location.as_deref().map(|p| version_of(p)))
            .unwrap_or_default();
        let Some(location) = location else {
            continue;
        };
        for candidate in [
            location.join("Editor").join("Unity.exe"),
            location.join("Unity.exe"),
        ] {
            if candidate.is_file() {
                editors.push(UnityEditor {
                    version: version.clone(),
                    exe: candidate,
                });
                break;
            }
        }
    }
    editors
}

/// Install roots Unity Hub may keep editors in: the custom roots from
/// `secondaryInstallPath.json` plus the standard Hub folder.
fn hub_install_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let registry = PathBuf::from(appdata)
            .join("UnityHub")
            .join("secondaryInstallPath.json");
        if let Ok(text) = std::fs::read_to_string(&registry) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                match &value {
                    serde_json::Value::String(root) => roots.push(PathBuf::from(root)),
                    serde_json::Value::Array(list) => roots.extend(
                        list.iter()
                            .filter_map(|row| row.as_str())
                            .map(PathBuf::from),
                    ),
                    _ => {}
                }
            }
        }
    }
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        roots.push(
            PathBuf::from(program_files)
                .join("Unity")
                .join("Hub")
                .join("Editor"),
        );
    }
    roots.retain(|root| root.is_dir());
    roots
}

/// The `2022.3.62f3`-style version a Unity install path carries, or an empty string.
fn version_of(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .find(|name| name.starts_with("20") && name.contains('.'))
        .unwrap_or_default()
}

/// Whether Visual Studio 2022's C++ toolset is installed, asked through `vswhere.exe`.
fn detect_vs_cpp_tools() -> bool {
    for base in ["ProgramFiles(x86)", "ProgramFiles"] {
        let Some(dir) = std::env::var_os(base) else {
            continue;
        };
        let vswhere = PathBuf::from(dir)
            .join("Microsoft Visual Studio")
            .join("Installer")
            .join("vswhere.exe");
        if !vswhere.is_file() {
            continue;
        }
        let output = crate::ask_opencode::command(&vswhere)
            .args([
                "-latest",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                "-property",
                "installationPath",
            ])
            .output();
        if let Ok(out) = output
            && out.status.success()
        {
            let path = String::from_utf8_lossy(&out.stdout);
            if Path::new(path.trim()).is_dir() {
                return true;
            }
        }
    }
    false
}

/// The built-in Windows `curl.exe`: `System32` first, then whatever `PATH` holds.
fn find_curl() -> Option<PathBuf> {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let exe = PathBuf::from(root).join("System32").join("curl.exe");
        if exe.is_file() {
            return Some(exe);
        }
    }
    let path = std::env::var_os("PATH")?;
    path.to_str()?
        .split(';')
        .map(|dir| Path::new(dir).join("curl.exe"))
        .find(|exe| exe.is_file())
}

/// Free bytes on the drive `dir` lives on. `dir` need not exist yet: the nearest existing
/// ancestor's drive is measured. `None` when the drive could not be asked (network path, no
/// PowerShell).
fn free_disk_bytes(dir: &Path) -> Option<u64> {
    let mut probe = dir;
    let drive = loop {
        if let Some(drive) = drive_letter(probe) {
            break drive;
        }
        probe = probe.parent()?;
    };
    let script =
        format!("[math]::Floor((New-Object System.IO.DriveInfo '{drive}').AvailableFreeSpace)");
    let output = crate::ask_opencode::command(Path::new("powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

/// The `C` of a `C:\…` path, for [`free_disk_bytes`].
fn drive_letter(path: &Path) -> Option<String> {
    path.components().find_map(|component| match component {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(letter) => Some(char::from(letter).to_string()),
            _ => None,
        },
        _ => None,
    })
}

/// Whether the configured `UmaYuLive.exe` and its player files are all on disk.
pub fn inspect_installed_exe() -> InstalledExe {
    let Some(raw) = configured_exe() else {
        return InstalledExe::NotConfigured;
    };
    let exe = PathBuf::from(raw);
    if !exe.is_file() {
        return InstalledExe::Missing(exe);
    }
    let Some(dir) = exe.parent() else {
        return InstalledExe::Missing(exe);
    };
    let mut missing = Vec::new();
    for part in BUILD_PARTS {
        if !dir.join(part).is_file() {
            missing.push(part.to_string());
        }
    }
    if !dir.join(PLAYER_DATA_DIR).is_dir() {
        missing.push(PLAYER_DATA_DIR.to_string());
    }
    if missing.is_empty() {
        InstalledExe::Ready(exe)
    } else {
        InstalledExe::Incomplete { exe, missing }
    }
}

// ---------------------------------------------------------------------------------------------
// The setup pipeline: kit download -> pinned upstream -> patches -> add-on files.
// ---------------------------------------------------------------------------------------------

/// One stage of the setup pipeline, in the order the worker runs them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupStage {
    /// Fetching the `UmaYuLive` kit (archive or local folder).
    AddonKit,
    /// Fetching the pinned `UmaViewer` tree from the manifest.
    Upstream,
    /// Verifying and applying the `.upatch.json` files over the upstream tree.
    Patch,
    /// Copying the kit's `addon/` tree into the project.
    Install,
    /// Compiling `UmaYuLive.exe` with the Unity Editor (a later stage).
    Build,
}

impl SetupStage {
    /// How many stages the full pipeline has: the UI's `n/N` counter.
    pub const COUNT: usize = 5;

    /// This stage's 1-based position, for the UI's `n/N` counter.
    pub fn number(self) -> usize {
        match self {
            Self::AddonKit => 1,
            Self::Upstream => 2,
            Self::Patch => 3,
            Self::Install => 4,
            Self::Build => 5,
        }
    }
}

/// Which archive a [`SetupEvent::Download`] belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadKind {
    /// The `UmaYuLive` kit archive.
    AddonKit,
    /// The pinned `UmaViewer` archive.
    Upstream,
}

/// A pipeline milestone for the live log.
#[derive(Debug, Clone)]
pub enum SetupNote {
    /// The kit was read from a local folder instead of downloaded.
    KitFromLocalFolder(PathBuf),
    /// The kit archive was extracted.
    KitExtracted { files: usize },
    /// The upstream archive came from the workspace cache instead of the network.
    UpstreamFromCache(PathBuf),
    /// The upstream tree was extracted into the project.
    ProjectReady { files: usize },
    /// The legacy upstream files the add-on replaces were removed.
    FilesDeleted { files: usize },
    /// The zero-context patches were applied (or already in place).
    PatchesApplied { applied: usize, ready: usize },
    /// The kit's add-on files were copied into the project.
    AddonFilesInstalled { files: usize },
    /// The Unity Editor the build stage will run was resolved.
    BuildEditor { version: String, exe: PathBuf },
    /// Unity is running; the log path is where it writes its progress.
    BuildStarted { log: PathBuf },
    /// The finished build's debug folders and symbols were removed.
    DebugFilesRemoved { removed: usize },
}

impl std::fmt::Display for SetupNote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::KitFromLocalFolder(dir) => write!(f, "add-on kit: {}", dir.display()),
            Self::KitExtracted { files } => write!(f, "add-on kit extracted: {files} files"),
            Self::UpstreamFromCache(path) => {
                write!(f, "upstream archive from cache: {}", path.display())
            }
            Self::ProjectReady { files } => write!(f, "upstream project ready: {files} files"),
            Self::FilesDeleted { files } => write!(f, "legacy files removed: {files}"),
            Self::PatchesApplied { applied, ready } => {
                write!(f, "patches applied: {applied}, already patched: {ready}")
            }
            Self::AddonFilesInstalled { files } => write!(f, "add-on files installed: {files}"),
            Self::BuildEditor { version, exe } => {
                write!(f, "Unity editor {version} ({})", exe.display())
            }
            Self::BuildStarted { log } => write!(f, "Unity build started, log: {}", log.display()),
            Self::DebugFilesRemoved { removed } => write!(f, "debug artifacts removed: {removed}"),
        }
    }
}

/// A coarse milestone read out of `build.log`, in the order a build reaches them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildMilestone {
    /// Unity is refreshing and importing the project's assets.
    ImportingAssets,
    /// Unity is compiling the C# scripts.
    CompilingScripts,
    /// Unity is building the player scenes.
    BuildingScenes,
    /// IL2CPP is converting the managed assemblies to C++.
    ConvertingIl2cpp,
    /// The generated C++ is being compiled and linked.
    CompilingCpp,
    /// The player was written out successfully.
    Succeeded,
}

impl BuildMilestone {
    /// How far the build has come; milestones only ever advance, because a batch build re-imports
    /// assets after the player build starts and must not report itself going backwards.
    fn rank(self) -> usize {
        match self {
            Self::ImportingAssets => 0,
            Self::CompilingScripts => 1,
            Self::BuildingScenes => 2,
            Self::ConvertingIl2cpp => 3,
            Self::CompilingCpp => 4,
            Self::Succeeded => 5,
        }
    }
}

impl std::fmt::Display for BuildMilestone {
    /// Diagnostic wording for the log tail; the localized label belongs to the UI.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let label = match self {
            Self::ImportingAssets => "importing assets",
            Self::CompilingScripts => "compiling C# scripts",
            Self::BuildingScenes => "building scenes",
            Self::ConvertingIl2cpp => "converting IL2CPP",
            Self::CompilingCpp => "compiling C++ / linking",
            Self::Succeeded => "build succeeded",
        };
        f.write_str(label)
    }
}

/// One `build.log` read: the newest milestone and the trailing lines the UI shows.
#[derive(Debug, Clone, Default)]
pub struct BuildProgress {
    /// The latest milestone seen in the log so far.
    pub milestone: Option<BuildMilestone>,
    /// The last [`BUILD_TAIL_LINES`] lines, oldest first.
    pub tail: Vec<String>,
}

/// What the worker reports to the UI thread while it runs.
pub enum SetupEvent {
    /// The worker entered a stage.
    Stage(SetupStage),
    /// Bytes written so far for one archive; `total_hint` is 0 when the server sends no length.
    Download {
        /// The archive being transferred.
        kind: DownloadKind,
        /// Bytes on disk so far.
        bytes: u64,
        /// The archive's size when the server advertised one, else 0.
        total_hint: u64,
    },
    /// A pipeline milestone for the live log.
    Note(SetupNote),
    /// `build.log` progress while the Unity build stage runs.
    Build(BuildProgress),
    /// The pipeline stopped: the finished project, or why it could not finish.
    Done(Result<SetupOutcome, SetupError>),
}

/// A finished run of the pipeline: what now sits in the workspace.
#[derive(Debug, Clone)]
pub struct SetupOutcome {
    /// The patched Unity project the build stage will compile.
    pub project_dir: PathBuf,
    /// Files the upstream archive carried.
    pub upstream_files: usize,
    /// Legacy upstream files this run removed.
    pub deleted: usize,
    /// Patch files this run applied.
    pub patched: usize,
    /// Patch files that already carried their target content.
    pub already_patched: usize,
    /// Add-on files this run installed.
    pub addon_files: usize,
    /// The executable the build stage produced, when it ran.
    pub built_exe: Option<PathBuf>,
}

/// Why the pipeline stopped early. Carries data only: the wording is the UI's job, so the same
/// failure can be shown in either language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupError {
    /// The user pressed Cancel.
    Cancelled,
    /// `curl.exe`, the downloader every stage shares, is missing.
    MissingCurl,
    /// A download URL was not HTTPS.
    InsecureUrl(String),
    /// curl reported a failure; the detail is curl's own diagnostic.
    Download { url: String, detail: String },
    /// An archive could not be opened or read.
    Archive(String),
    /// The kit is not laid out as the v1 contract requires.
    KitInvalid(String),
    /// The manifest names an upstream other than the pinned `katboi01/UmaViewer`.
    UpstreamSource(String),
    /// A path would have left the folder it belongs in.
    UnsafePath(String),
    /// An antivirus removed an upstream file from the extracted tree.
    AntivirusQuarantine(PathBuf),
    /// No compatible Unity Editor could be resolved for the build stage.
    EditorMissing {
        /// What the probe did find, when it found anything.
        found: Option<String>,
    },
    /// The resolved editor lacks the Windows IL2CPP player variation the build needs.
    MissingIl2cpp {
        /// The editor's version.
        version: String,
        /// Path to its `Unity.exe`.
        exe: PathBuf,
    },
    /// The output executable is in use, so the build would overwrite a running player.
    OutputLocked(PathBuf),
    /// Unity exited non-zero; `errors` quotes the first relevant `build.log` lines.
    BuildFailed {
        /// Unity's exit code, when it reported one.
        code: Option<i32>,
        /// The log the failure is explained in.
        log: PathBuf,
        /// The error lines quoted from the log tail.
        errors: Vec<String>,
    },
    /// Unity exited zero but the player in the output folder is incomplete.
    BuildIncomplete {
        /// The executable the build should have written.
        exe: PathBuf,
        /// The player files or folder that are missing.
        missing: Vec<String>,
    },
    /// A file was neither the pinned base nor the already patched target.
    PatchStateMismatch {
        /// The file's path relative to the project root.
        file: String,
        /// The checksum the manifest expected.
        expected: String,
        /// The checksum found on disk.
        actual: String,
    },
    /// Rebuilding a file did not reproduce the manifest's target checksum.
    PatchResultMismatch {
        /// The file's path relative to the project root.
        file: String,
        /// The checksum the patch promised.
        expected: String,
        /// The checksum the rebuild produced.
        actual: String,
    },
    /// A `.upatch.json` document is malformed.
    PatchFormat {
        /// The document, relative to the kit root.
        file: String,
        /// What is wrong with it.
        detail: String,
    },
    /// A filesystem operation failed.
    Io {
        /// What was being attempted.
        action: &'static str,
        /// The path it failed on.
        path: PathBuf,
        /// The operating system's message.
        detail: String,
    },
}

impl std::fmt::Display for SetupError {
    /// Diagnostic wording: the log panel and `build.log`, never a translated UI label.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "the setup was cancelled"),
            Self::MissingCurl => write!(f, "curl.exe is not available"),
            Self::InsecureUrl(url) => write!(f, "refusing a non-HTTPS download: {url}"),
            Self::Download { url, detail } => write!(f, "downloading {url} failed: {detail}"),
            Self::Archive(detail) => write!(f, "the archive could not be read: {detail}"),
            Self::KitInvalid(detail) => write!(f, "the add-on kit is not usable: {detail}"),
            Self::UpstreamSource(detail) => write!(
                f,
                "the manifest names an upstream other than the pinned UmaViewer: {detail}"
            ),
            Self::UnsafePath(path) => write!(f, "refusing an unsafe path: {path}"),
            Self::AntivirusQuarantine(path) => write!(
                f,
                "an antivirus removed the upstream file {} right after extraction",
                path.display()
            ),
            Self::EditorMissing { found } => match found {
                Some(version) => write!(
                    f,
                    "no compatible Unity Editor: found {version}, need one of {}",
                    COMPATIBLE_UNITY_VERSIONS.join(" or ")
                ),
                None => write!(
                    f,
                    "no Unity Editor was found, need one of {}",
                    COMPATIBLE_UNITY_VERSIONS.join(" or ")
                ),
            },
            Self::MissingIl2cpp { version, .. } => write!(
                f,
                "Unity {version} has no Windows IL2CPP playback module ({})",
                IL2CPP_VARIATION.join("\\")
            ),
            Self::OutputLocked(exe) => write!(
                f,
                "{} is running or locked, stop the 3D window before rebuilding",
                exe.display()
            ),
            Self::BuildFailed { code, log, errors } => {
                let status = match code {
                    Some(code) => format!("Unity exited with code {code}"),
                    None => "Unity was terminated".to_string(),
                };
                write!(f, "{status}; see {} — ", log.display())?;
                if errors.is_empty() {
                    f.write_str("the log carries no error line")
                } else {
                    f.write_str(&errors.join(" | "))
                }
            }
            Self::BuildIncomplete { exe, missing } => write!(
                f,
                "{} was written without {}",
                exe.display(),
                missing.join(", ")
            ),
            Self::PatchStateMismatch {
                file,
                expected,
                actual,
            } => write!(
                f,
                "{file} matches neither the pinned base nor the patched result (expected {expected}, found {actual})"
            ),
            Self::PatchResultMismatch {
                file,
                expected,
                actual,
            } => write!(
                f,
                "patching {file} produced {actual} instead of the promised {expected}"
            ),
            Self::PatchFormat { file, detail } => {
                write!(f, "{file} is not a valid upatch document: {detail}")
            }
            Self::Io {
                action,
                path,
                detail,
            } => write!(f, "{action} {} failed: {detail}", path.display()),
        }
    }
}

/// Everything a run needs, resolved once on the UI thread so the worker never reads settings.
#[derive(Debug, Clone)]
pub struct SetupOptions {
    /// Workspace holding the kit, the project, the cache and the build output.
    pub work_dir: PathBuf,
    /// A local kit folder; when set, nothing is downloaded for the kit.
    pub addon_local_dir: Option<PathBuf>,
    /// Archive the kit is downloaded from when [`Self::addon_local_dir`] is unset.
    pub addon_url: String,
    /// Also run the Unity batch build (stage 5) after the project is prepared.
    pub build: bool,
    /// Remove Unity's debug folders and symbols once the build succeeds.
    pub clean_build: bool,
}

impl SetupOptions {
    /// Reads the configured workspace, the optional local kit folder and the build switches.
    pub fn from_settings() -> Self {
        Self {
            work_dir: work_dir(),
            addon_local_dir: addon_local_dir(),
            addon_url: ADDON_ARCHIVE_URL.to_string(),
            build: true,
            clean_build: clean_build(),
        }
    }

    /// The same options with the Unity build stage skipped: stages 1–4 only.
    pub fn prepare_only(&self) -> Self {
        Self {
            build: false,
            ..self.clone()
        }
    }

    /// Where the extracted kit lands: `<work>\addon_kit`.
    pub fn kit_dir(&self) -> PathBuf {
        self.work_dir.join(ADDON_KIT_SUBDIR)
    }

    /// Where the patched Unity project lands: `<work>\project`.
    pub fn project_dir(&self) -> PathBuf {
        self.work_dir.join(PROJECT_SUBDIR)
    }

    /// Where archives are cached: `<work>\cache`.
    pub fn cache_dir(&self) -> PathBuf {
        self.work_dir.join(CACHE_SUBDIR)
    }

    /// Where the batch build writes the player: `<work>\build`.
    pub fn build_dir(&self) -> PathBuf {
        self.work_dir.join(BUILD_SUBDIR)
    }

    /// The log the Unity build writes: `<work>\build.log`, kept outside the output folder so a
    /// clean build cannot delete it.
    pub fn build_log(&self) -> PathBuf {
        with_suffix(&self.work_dir.join(BUILD_SUBDIR), ".log")
    }
}

/// A running pipeline: the event receiver plus the handles that stop it.
pub struct SetupJob {
    rx: Receiver<SetupEvent>,
    cancel: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    finished: bool,
}

impl SetupJob {
    /// Starts the pipeline on a worker thread.
    pub fn start(opts: SetupOptions) -> Self {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(None));
        let (worker_cancel, worker_child) = (Arc::clone(&cancel), Arc::clone(&child));
        thread::spawn(move || {
            let outcome = run_pipeline(&opts, &worker_cancel, &worker_child, &tx);
            let _ = tx.send(SetupEvent::Done(outcome));
        });
        Self {
            rx,
            cancel,
            child,
            finished: false,
        }
    }

    /// Asks the worker to stop and kills whatever child process it is running, so a download or a
    /// Unity build ends now instead of finishing in the background.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        kill_child(&self.child);
    }

    /// Whether the worker is still running.
    pub fn is_running(&self) -> bool {
        !self.finished
    }

    /// Takes the next event, if one arrived. Returns `None` once the worker is done and drained.
    pub fn poll(&mut self) -> Option<SetupEvent> {
        match self.rx.try_recv() {
            Ok(event) => {
                if matches!(event, SetupEvent::Done(_)) {
                    self.finished = true;
                }
                Some(event)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.finished = true;
                None
            }
        }
    }
}

/// Runs the kit, upstream, patch and install stages on the calling thread. Progress goes to `tx`,
/// cancellation is read from `cancel`, and every child process is parked in `child_slot` so another
/// thread can kill it. Paths in `opts` are used as given, which is what makes the stages testable.
pub fn run_pipeline(
    opts: &SetupOptions,
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
    tx: &Sender<SetupEvent>,
) -> Result<SetupOutcome, SetupError> {
    let curl = find_curl().ok_or(SetupError::MissingCurl)?;

    emit(tx, SetupEvent::Stage(SetupStage::AddonKit));
    let kit = resolve_kit(opts, &curl, cancel, child_slot, tx)?;
    let manifest = load_manifest(&kit)?;
    let delete_list = load_delete_list(&kit)?;
    verify_upstream_source(&manifest.upstream)?;
    check_cancel(cancel)?;

    emit(tx, SetupEvent::Stage(SetupStage::Upstream));
    let archive = fetch_upstream_archive(&manifest.upstream, opts, &curl, cancel, child_slot, tx)?;
    let project = opts.project_dir();
    let upstream_files = extract_upstream(&archive, &project, cancel)?;
    emit(
        tx,
        SetupEvent::Note(SetupNote::ProjectReady {
            files: upstream_files,
        }),
    );
    check_cancel(cancel)?;

    emit(tx, SetupEvent::Stage(SetupStage::Patch));
    let deleted = delete_legacy_files(&project, &delete_list.files)?;
    emit(
        tx,
        SetupEvent::Note(SetupNote::FilesDeleted { files: deleted }),
    );
    let (patched, already_patched) = apply_all_patches(&project, &kit, &manifest.patches)?;
    emit(
        tx,
        SetupEvent::Note(SetupNote::PatchesApplied {
            applied: patched,
            ready: already_patched,
        }),
    );
    check_cancel(cancel)?;

    emit(tx, SetupEvent::Stage(SetupStage::Install));
    let addon_files = install_addon_files(&kit, &project)?;
    emit(
        tx,
        SetupEvent::Note(SetupNote::AddonFilesInstalled { files: addon_files }),
    );
    check_cancel(cancel)?;

    let built_exe = if opts.build {
        emit(tx, SetupEvent::Stage(SetupStage::Build));
        Some(run_unity_build(opts, cancel, child_slot, tx)?)
    } else {
        None
    };

    Ok(SetupOutcome {
        project_dir: project,
        upstream_files,
        deleted,
        patched,
        already_patched,
        addon_files,
        built_exe,
    })
}

/// Sends one event, ignoring a UI that has already gone away.
fn emit(tx: &Sender<SetupEvent>, event: SetupEvent) {
    let _ = tx.send(event);
}

/// `Err(Cancelled)` once the user pressed Cancel, so each stage can bail before it writes.
fn check_cancel(cancel: &AtomicBool) -> Result<(), SetupError> {
    if cancel.load(Ordering::Relaxed) {
        Err(SetupError::Cancelled)
    } else {
        Ok(())
    }
}

/// Locks the child slot, recovering from a poisoned lock.
fn lock_child_slot(slot: &Mutex<Option<Child>>) -> std::sync::MutexGuard<'_, Option<Child>> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// Kills and reaps the child in `slot`; a no-op when nothing is running.
fn kill_child(slot: &Mutex<Option<Child>>) {
    if let Some(mut child) = lock_child_slot(slot).take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Wraps a filesystem failure with the action that failed and the path it failed on.
fn io_err(action: &'static str, path: &Path, error: &std::io::Error) -> SetupError {
    SetupError::Io {
        action,
        path: path.to_path_buf(),
        detail: error.to_string(),
    }
}

/// `path` with `suffix` appended to its file name: `a.zip` + `.part` is `a.zip.part`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// `path` with `.meta` appended, Unity's sidecar naming.
fn meta_path(path: &Path) -> PathBuf {
    with_suffix(path, ".meta")
}

// --- Stage 1: the add-on kit ------------------------------------------------------------------

/// The kit folder to read: the user's local folder when configured, otherwise the downloaded
/// `main.zip` extracted into the workspace. A download failure never leaves a half kit behind.
fn resolve_kit(
    opts: &SetupOptions,
    curl: &Path,
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
    tx: &Sender<SetupEvent>,
) -> Result<PathBuf, SetupError> {
    if let Some(dir) = opts.addon_local_dir.clone() {
        if !dir.join(MANIFEST_PATH).is_file() {
            return Err(SetupError::KitInvalid(format!(
                "{} is missing from {}",
                MANIFEST_PATH,
                dir.display()
            )));
        }
        emit(
            tx,
            SetupEvent::Note(SetupNote::KitFromLocalFolder(dir.clone())),
        );
        return Ok(dir);
    }

    let archive = opts.cache_dir().join("umayulive-main.zip");
    download(
        curl,
        &opts.addon_url,
        &archive,
        DownloadKind::AddonKit,
        cancel,
        child_slot,
        tx,
    )?;
    let kit = opts.kit_dir();
    reset_dir(&kit, &[])?;
    let files = extract_github_zip_stripped(&archive, &kit, cancel)?;
    let _ = fs::remove_file(&archive);
    emit(tx, SetupEvent::Note(SetupNote::KitExtracted { files }));
    if !kit.join(MANIFEST_PATH).is_file() {
        return Err(SetupError::KitInvalid(format!(
            "the downloaded archive has no {MANIFEST_PATH}"
        )));
    }
    Ok(kit)
}

/// The kit's patch manifest.
#[derive(Debug, Clone, Deserialize)]
struct Manifest {
    /// The upstream revision the patches are authored against.
    upstream: Upstream,
    /// One entry per patched file.
    #[serde(default)]
    patches: Vec<PatchEntry>,
}

/// The manifest's pinned upstream.
#[derive(Debug, Clone, Deserialize)]
struct Upstream {
    /// Repository URL, pinned to [`UPSTREAM_REPOSITORY_URL`].
    repository: String,
    /// Full 40-character commit SHA-1.
    commit: String,
    /// Archive the commit is downloaded from.
    #[serde(default)]
    zip_url: String,
}

/// One file the patches rewrite.
#[derive(Debug, Clone, Deserialize)]
struct PatchEntry {
    /// The file's path relative to the project root.
    path: String,
    /// The patch document, relative to the kit root.
    patch_file: String,
    /// Checksum of the pristine upstream file with LF endings.
    base_sha256_lf: String,
    /// Checksum of the patched file with LF endings.
    target_sha256_lf: String,
}

/// `patches/delete_files.json`: the upstream files the add-on replaces wholesale.
#[derive(Debug, Clone, Deserialize)]
struct DeleteList {
    /// Paths relative to the project root.
    #[serde(default)]
    files: Vec<String>,
}

/// Reads `patches/manifest.json` from `kit`.
fn load_manifest(kit: &Path) -> Result<Manifest, SetupError> {
    let path = kit.join(MANIFEST_PATH);
    let text = fs::read_to_string(&path).map_err(|e| io_err("read", &path, &e))?;
    let manifest: Manifest = serde_json::from_str(&text)
        .map_err(|e| SetupError::KitInvalid(format!("{MANIFEST_PATH}: {e}")))?;
    if manifest.patches.is_empty() {
        return Err(SetupError::KitInvalid(format!(
            "{MANIFEST_PATH} lists no patches"
        )));
    }
    Ok(manifest)
}

/// Reads `patches/delete_files.json` from `kit`.
fn load_delete_list(kit: &Path) -> Result<DeleteList, SetupError> {
    let path = kit.join(DELETE_LIST_PATH);
    let text = fs::read_to_string(&path).map_err(|e| io_err("read", &path, &e))?;
    serde_json::from_str(&text)
        .map_err(|e| SetupError::KitInvalid(format!("{DELETE_LIST_PATH}: {e}")))
}

/// Refuses a manifest that names an upstream other than the pinned `katboi01/UmaViewer` over
/// HTTPS, before anything is downloaded: a tampered kit cannot redirect the pipeline.
fn verify_upstream_source(upstream: &Upstream) -> Result<(), SetupError> {
    let repository = upstream.repository.trim_end_matches('/');
    if repository != UPSTREAM_REPOSITORY_URL {
        return Err(SetupError::UpstreamSource(format!(
            "repository is '{repository}'"
        )));
    }
    let commit = upstream.commit.trim();
    if commit.len() != 40
        || !commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(SetupError::UpstreamSource(format!(
            "commit '{commit}' is not a full lowercase SHA-1"
        )));
    }
    let zip_url = upstream.zip_url.trim();
    if !zip_url.starts_with(&format!("{UPSTREAM_REPOSITORY_URL}/")) {
        return Err(SetupError::UpstreamSource(format!(
            "zip_url '{zip_url}' is outside {UPSTREAM_REPOSITORY_URL}/"
        )));
    }
    Ok(())
}

// --- Stage 2: the pinned upstream tree --------------------------------------------------------

/// The upstream archive in the cache, downloaded once per pinned commit and reused afterwards.
fn fetch_upstream_archive(
    upstream: &Upstream,
    opts: &SetupOptions,
    curl: &Path,
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
    tx: &Sender<SetupEvent>,
) -> Result<PathBuf, SetupError> {
    let commit = upstream.commit.trim();
    let short = &commit[..8];
    let archive = opts.cache_dir().join(format!("umaviewer-{short}.zip"));
    if archive.is_file() {
        if zip_readable(&archive) {
            emit(
                tx,
                SetupEvent::Note(SetupNote::UpstreamFromCache(archive.clone())),
            );
            return Ok(archive);
        }
        // A truncated or corrupt cache is replaced instead of failing the run.
        let _ = fs::remove_file(&archive);
    }
    download(
        curl,
        upstream.zip_url.trim(),
        &archive,
        DownloadKind::Upstream,
        cancel,
        child_slot,
        tx,
    )?;
    Ok(archive)
}

/// Whether `path` is a readable ZIP with at least one entry.
fn zip_readable(path: &Path) -> bool {
    fs::File::open(path)
        .map_err(|_| ())
        .and_then(|file| zip::ZipArchive::new(file).map_err(|_| ()))
        .is_ok_and(|archive| archive.len() > 0)
}

/// Extracts the upstream archive over the project, keeping Unity's `Library\` import cache, and
/// reports an antivirus quarantine when the pinned physics DLL is gone right after extraction.
fn extract_upstream(
    archive: &Path,
    project: &Path,
    cancel: &AtomicBool,
) -> Result<usize, SetupError> {
    reset_dir(project, &[LIBRARY_DIR])?;
    let files = extract_github_zip_stripped(archive, project, cancel)?;
    let probe = project.join(QUARANTINE_PROBE);
    if !probe.is_file() {
        return Err(SetupError::AntivirusQuarantine(probe));
    }
    Ok(files)
}

/// Empties `dir` except the sub-entries named in `keep`, creating it when it is missing.
fn reset_dir(dir: &Path, keep: &[&str]) -> Result<(), SetupError> {
    if !dir.is_dir() {
        return fs::create_dir_all(dir).map_err(|e| io_err("create", dir, &e));
    }
    let entries = fs::read_dir(dir).map_err(|e| io_err("list", dir, &e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_err("list", dir, &e))?;
        if keep.iter().any(|name| entry.file_name() == *name) {
            continue;
        }
        let path = entry.path();
        let kind = entry
            .file_type()
            .map_err(|e| io_err("inspect", &path, &e))?;
        if kind.is_dir() {
            fs::remove_dir_all(&path).map_err(|e| io_err("remove", &path, &e))?;
        } else {
            fs::remove_file(&path).map_err(|e| io_err("remove", &path, &e))?;
        }
    }
    Ok(())
}

/// Extracts a GitHub archive under `dest`, dropping the single `<repo>-<ref>/` folder the archive
/// wraps everything in. Absolute paths, drive prefixes, `..` segments and symlink entries are
/// rejected rather than sanitised, so nothing can land outside `dest`. Returns the file count.
fn extract_github_zip_stripped(
    zip_path: &Path,
    dest: &Path,
    cancel: &AtomicBool,
) -> Result<usize, SetupError> {
    let file = fs::File::open(zip_path).map_err(|e| io_err("open", zip_path, &e))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| SetupError::Archive(format!("{}: {e}", zip_path.display())))?;
    fs::create_dir_all(dest).map_err(|e| io_err("create", dest, &e))?;

    let mut written = 0usize;
    for index in 0..archive.len() {
        check_cancel(cancel)?;
        let mut entry = archive.by_index(index).map_err(|e| {
            SetupError::Archive(format!("{}: entry {index}: {e}", zip_path.display()))
        })?;
        let raw = entry
            .name()
            .map(|name| name.into_owned())
            .map_err(|e| SetupError::Archive(format!("entry {index} has no UTF-8 name: {e}")))?;
        if entry.is_symlink() {
            return Err(SetupError::UnsafePath(format!("symlink entry {raw}")));
        }

        let mut segments = safe_segments(&raw)?;
        if segments.len() <= 1 {
            // The archive's wrapper folder itself.
            continue;
        }
        segments.remove(0);
        let rel: PathBuf = segments.iter().collect();
        let target = dest.join(&rel);

        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|e| io_err("create", &target, &e))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err("create", parent, &e))?;
        }
        let mut out = fs::File::create(&target).map_err(|e| extract_err(&raw, &target, &e))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| extract_err(&raw, &target, &e))?;
        written += 1;
    }
    Ok(written)
}

/// Maps an extraction failure on the pinned physics DLL to the antivirus diagnostic, since a
/// quarantining scanner reports it as an ordinary access-denied.
fn extract_err(raw: &str, target: &Path, error: &std::io::Error) -> SetupError {
    let probe = Path::new(QUARANTINE_PROBE);
    let is_probe = Path::new(raw)
        .file_name()
        .is_some_and(|name| Some(name) == probe.file_name());
    if is_probe
        && matches!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
        )
    {
        return SetupError::AntivirusQuarantine(target.to_path_buf());
    }
    io_err("extract", target, error)
}

/// Splits an archive or manifest path into safe segments: no empty path, NUL, absolute prefix,
/// drive or stream separator, and no `..`.
fn safe_segments(raw: &str) -> Result<Vec<String>, SetupError> {
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err(SetupError::UnsafePath(raw.to_string()));
    }
    let normalized = raw.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(SetupError::UnsafePath(raw.to_string()));
    }
    let mut segments = Vec::new();
    for segment in normalized.split('/') {
        match segment {
            "" | "." => continue,
            ".." => return Err(SetupError::UnsafePath(raw.to_string())),
            _ if segment.contains(':') => return Err(SetupError::UnsafePath(raw.to_string())),
            _ => segments.push(segment.to_string()),
        }
    }
    if segments.is_empty() {
        return Err(SetupError::UnsafePath(raw.to_string()));
    }
    Ok(segments)
}

/// A relative path from the kit or the manifest, validated against [`safe_segments`].
fn safe_relative(raw: &str) -> Result<PathBuf, SetupError> {
    Ok(safe_segments(raw)?.iter().collect())
}

// --- Downloading ------------------------------------------------------------------------------

/// Downloads `url` into `dest` through `curl.exe`, writing to `<dest>.part` and renaming only after
/// a complete transfer, so an interrupted download is never mistaken for a finished archive.
/// Progress is reported every [`DOWNLOAD_POLL`]; `cancel` kills curl and removes the partial file.
fn download(
    curl: &Path,
    url: &str,
    dest: &Path,
    kind: DownloadKind,
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
    tx: &Sender<SetupEvent>,
) -> Result<(), SetupError> {
    if !url.starts_with("https://") {
        return Err(SetupError::InsecureUrl(url.to_string()));
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err("create", parent, &e))?;
    }
    let part = with_suffix(dest, ".part");
    let log_path = with_suffix(dest, ".part.log");
    let _ = fs::remove_file(&part);
    let log = fs::File::create(&log_path).map_err(|e| io_err("create", &log_path, &e))?;

    let total_hint = remote_size_hint(curl, url).unwrap_or(0);
    let mut cmd = crate::ask_opencode::command(curl);
    cmd.args([
        "--fail",
        "--location",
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
        "20",
        "--retry",
        "2",
        "--retry-delay",
        "2",
    ])
    .arg("-o")
    .arg(&part)
    .arg(url)
    .stdout(Stdio::null())
    .stderr(Stdio::from(log));
    let child = cmd.spawn().map_err(|e| io_err("start", curl, &e))?;
    *lock_child_slot(child_slot) = Some(child);
    emit(
        tx,
        SetupEvent::Download {
            kind,
            bytes: 0,
            total_hint,
        },
    );

    loop {
        if cancel.load(Ordering::Relaxed) {
            kill_child(child_slot);
            let _ = fs::remove_file(&part);
            let _ = fs::remove_file(&log_path);
            return Err(SetupError::Cancelled);
        }
        let exited = {
            let mut slot = lock_child_slot(child_slot);
            let Some(child) = slot.as_mut() else {
                drop(slot);
                let _ = fs::remove_file(&part);
                let _ = fs::remove_file(&log_path);
                return Err(SetupError::Cancelled);
            };
            child.try_wait().ok().flatten()
        };

        if let Some(status) = exited {
            let _ = lock_child_slot(child_slot).take();
            if !status.success() {
                let detail = fs::read_to_string(&log_path).unwrap_or_default();
                let _ = fs::remove_file(&part);
                let _ = fs::remove_file(&log_path);
                let detail = detail.trim();
                return Err(SetupError::Download {
                    url: url.to_string(),
                    detail: if detail.is_empty() {
                        status.to_string()
                    } else {
                        detail.to_string()
                    },
                });
            }
            let bytes = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
            if bytes == 0 {
                let _ = fs::remove_file(&part);
                let _ = fs::remove_file(&log_path);
                return Err(SetupError::Download {
                    url: url.to_string(),
                    detail: "the transfer finished with an empty file".to_string(),
                });
            }
            emit(
                tx,
                SetupEvent::Download {
                    kind,
                    bytes,
                    total_hint,
                },
            );
            let _ = fs::remove_file(dest);
            let renamed = fs::rename(&part, dest);
            let _ = fs::remove_file(&log_path);
            return renamed.map_err(|e| io_err("move", dest, &e));
        }

        let bytes = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        emit(
            tx,
            SetupEvent::Download {
                kind,
                bytes,
                total_hint,
            },
        );
        thread::sleep(DOWNLOAD_POLL);
    }
}

/// The archive's size as the server advertises it, for a determinate progress bar. `None` when the
/// response is chunked (GitHub archives are), which leaves the UI with a bytes-read readout.
fn remote_size_hint(curl: &Path, url: &str) -> Option<u64> {
    let out = crate::ask_opencode::command(curl)
        .args([
            "--fail",
            "--location",
            "--silent",
            "--head",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "--max-redirs",
            "5",
            "--connect-timeout",
            "10",
        ])
        .arg(url)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut size = None;
    for line in text.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            size = value.trim().parse::<u64>().ok();
        }
    }
    size.filter(|bytes| *bytes > 0)
}

// --- Stage 3: deleting legacy files and applying the patches ------------------------------------

/// Removes every upstream file the add-on replaces, then folds away the directories the deletions
/// emptied together with their `.meta` sidecars. Missing files count as already removed.
fn delete_legacy_files(project: &Path, files: &[String]) -> Result<usize, SetupError> {
    let mut removed = 0usize;
    let mut parents: BTreeSet<PathBuf> = BTreeSet::new();
    for raw in files {
        let rel = safe_relative(raw)?;
        let path = project.join(&rel);
        match fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err("delete", &path, &e)),
        }
        let mut dir = rel.parent().map(|p| project.join(p));
        while let Some(current) = dir {
            if current == project || !parents.insert(current.clone()) {
                break;
            }
            dir = current.parent().map(Path::to_path_buf);
        }
    }
    // Deepest first, so a parent emptied by its child's removal is folded too.
    for dir in parents.iter().rev() {
        prune_empty_dir(dir)?;
    }
    Ok(removed)
}

/// Removes `dir` when it holds nothing, plus its Unity `.meta` sidecar.
fn prune_empty_dir(dir: &Path) -> Result<(), SetupError> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Ok(());
    };
    if entries.filter_map(Result::ok).next().is_some() {
        return Ok(());
    }
    fs::remove_dir_all(dir).map_err(|e| io_err("remove", dir, &e))?;
    let _ = fs::remove_file(meta_path(dir));
    Ok(())
}

/// One `[start_line, delete_count, insert_lines]` edit of a `.upatch.json`.
#[derive(Debug, Clone, Deserialize)]
struct UpatchOp(usize, usize, Option<Vec<String>>);

/// A `.upatch.json` document.
#[derive(Debug, Clone, Deserialize)]
struct Upatch {
    /// Format id, [`UPATCH_FORMAT`].
    format: String,
    /// The file the patch belongs to, relative to the project root.
    path: String,
    /// Checksum of the patched file with LF endings.
    target_sha256_lf: String,
    /// Whether the patched file starts with a UTF-8 BOM.
    #[serde(default)]
    target_bom: bool,
    /// The patched file's line ending, `\n` or `\r\n`.
    #[serde(default = "lf_eol")]
    target_eol: String,
    /// The edits, in file order.
    #[serde(default)]
    ops: Vec<UpatchOp>,
}

/// The default `target_eol`: a patched file keeps LF unless it says otherwise.
fn lf_eol() -> String {
    "\n".to_string()
}

/// A manifest entry plus the patch document it needs, or `None` when the file is already patched.
struct PatchPlan<'a> {
    /// The manifest entry the file comes from.
    entry: &'a PatchEntry,
    /// The patch to apply, absent when the file already carries its target content.
    patch: Option<Upatch>,
}

/// Verifies every manifest entry before the first write, so a tree that does not match the pinned
/// commit is left untouched, then rewrites the files and checks each result against its target
/// checksum. Returns `(applied, already_patched)`.
fn apply_all_patches(
    project: &Path,
    kit: &Path,
    entries: &[PatchEntry],
) -> Result<(usize, usize), SetupError> {
    let mut plans = Vec::with_capacity(entries.len());
    for entry in entries {
        let file = project.join(safe_relative(&entry.path)?);
        let text = read_lf_text(&file)?;
        let digest = sha256_hex(text.as_bytes());
        if digest == entry.target_sha256_lf {
            plans.push(PatchPlan { entry, patch: None });
            continue;
        }
        if digest != entry.base_sha256_lf {
            return Err(SetupError::PatchStateMismatch {
                file: entry.path.clone(),
                expected: format!("{} or {}", entry.base_sha256_lf, entry.target_sha256_lf),
                actual: digest,
            });
        }
        let patch = read_upatch(&kit.join(safe_relative(&entry.patch_file)?))?;
        if patch.path != entry.path {
            return Err(SetupError::PatchFormat {
                file: entry.patch_file.clone(),
                detail: format!(
                    "it patches '{}' but the manifest lists '{}'",
                    patch.path, entry.path
                ),
            });
        }
        plans.push(PatchPlan {
            entry,
            patch: Some(patch),
        });
    }

    let mut applied = 0usize;
    let mut already_patched = 0usize;
    for plan in plans {
        let Some(patch) = plan.patch else {
            already_patched += 1;
            continue;
        };
        let file = project.join(safe_relative(&plan.entry.path)?);
        let text = read_lf_text(&file)?;
        let rebuilt = rebuild_text(&text, &patch)?;
        let digest = sha256_hex(rebuilt.as_bytes());
        if digest != patch.target_sha256_lf {
            return Err(SetupError::PatchResultMismatch {
                file: plan.entry.path.clone(),
                expected: patch.target_sha256_lf.clone(),
                actual: digest,
            });
        }
        write_patched(&file, &rebuilt, &patch)?;
        applied += 1;
    }
    Ok((applied, already_patched))
}

/// Reads a `.upatch.json` and refuses a format this pipeline does not understand.
fn read_upatch(path: &Path) -> Result<Upatch, SetupError> {
    let text = fs::read_to_string(path).map_err(|e| io_err("read", path, &e))?;
    let patch: Upatch = serde_json::from_str(&text).map_err(|e| SetupError::PatchFormat {
        file: path.display().to_string(),
        detail: e.to_string(),
    })?;
    if patch.format != UPATCH_FORMAT {
        return Err(SetupError::PatchFormat {
            file: path.display().to_string(),
            detail: format!("format '{}' is not {UPATCH_FORMAT}", patch.format),
        });
    }
    Ok(patch)
}

/// Rebuilds one file's LF text from an op list. The same semantics as the kit's PowerShell
/// patcher: ops are ordered, `start` is a 0-based line index, and `delete_count` lines starting
/// there are replaced by the op's inserted lines.
fn rebuild_text(base_lf: &str, patch: &Upatch) -> Result<String, SetupError> {
    let base: Vec<&str> = base_lf.split('\n').collect();
    let mut out: Vec<&str> = Vec::with_capacity(base.len() + 64);
    let mut cursor = 0usize;
    for UpatchOp(start, delete, insert) in &patch.ops {
        let (start, delete) = (*start, *delete);
        if start < cursor || start > base.len() || delete > base.len() - start {
            return Err(SetupError::PatchFormat {
                file: patch.path.clone(),
                detail: format!(
                    "op [{start}, {delete}] is outside the {}-line file",
                    base.len()
                ),
            });
        }
        out.extend_from_slice(&base[cursor..start]);
        if let Some(lines) = insert {
            out.extend(lines.iter().map(String::as_str));
        }
        cursor = start + delete;
    }
    out.extend_from_slice(&base[cursor..]);
    Ok(out.join("\n"))
}

/// Writes `lf_text` back with the line ending and BOM the patch's target asks for.
fn write_patched(path: &Path, lf_text: &str, patch: &Upatch) -> Result<(), SetupError> {
    let mut bytes = Vec::with_capacity(lf_text.len() + UTF8_BOM.len());
    if patch.target_bom {
        bytes.extend_from_slice(&UTF8_BOM);
    }
    if patch.target_eol == CRLF {
        bytes.extend_from_slice(lf_text.replace('\n', CRLF).as_bytes());
    } else {
        bytes.extend_from_slice(lf_text.as_bytes());
    }
    fs::write(path, &bytes).map_err(|e| io_err("write", path, &e))
}

/// A file's text with any UTF-8 BOM stripped and every CRLF folded to LF: the form the manifest's
/// checksums are computed over.
fn read_lf_text(path: &Path) -> Result<String, SetupError> {
    let bytes = fs::read(path).map_err(|e| io_err("read", path, &e))?;
    let body = bytes.strip_prefix(&UTF8_BOM[..]).unwrap_or(&bytes);
    let text = std::str::from_utf8(body).map_err(|_| SetupError::Io {
        action: "decode",
        path: path.to_path_buf(),
        detail: "the file is not valid UTF-8".to_string(),
    })?;
    Ok(text.replace(CRLF, "\n"))
}

/// Lowercase hex SHA-256.
fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

// --- Stage 4: the add-on files ----------------------------------------------------------------

/// Copies the kit's `addon/` tree over the project, recreating the folder structure. Returns the
/// file count.
fn install_addon_files(kit: &Path, project: &Path) -> Result<usize, SetupError> {
    let root = kit.join(ADDON_TREE);
    if !root.is_dir() {
        return Err(SetupError::KitInvalid(format!(
            "the kit has no {ADDON_TREE}/ folder"
        )));
    }
    let mut copied = 0usize;
    let mut pending = vec![root.clone()];
    while let Some(dir) = pending.pop() {
        let entries = fs::read_dir(&dir).map_err(|e| io_err("list", &dir, &e))?;
        for entry in entries {
            let entry = entry.map_err(|e| io_err("list", &dir, &e))?;
            let path = entry.path();
            let kind = entry
                .file_type()
                .map_err(|e| io_err("inspect", &path, &e))?;
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            let rel = path
                .strip_prefix(&root)
                .map_err(|_| SetupError::UnsafePath(path.display().to_string()))?;
            let target = project.join(safe_relative(&rel.to_string_lossy())?);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| io_err("create", parent, &e))?;
            }
            fs::copy(&path, &target).map_err(|e| io_err("copy", &target, &e))?;
            copied += 1;
        }
    }
    Ok(copied)
}

// --- Stage 5: the Unity batch build ------------------------------------------------------------

/// The `build.log` markers of each milestone, matched case-insensitively. Each entry is a string
/// observed in a real batch build of the pinned project (the `[UmaYuLiveBuild]` tags come from the
/// add-on's `UmaYuLiveBuildScript.cs`, the rest from Unity itself), but the wording is Unity's,
/// so treat this as best-effort progress reporting and never as a stable format.
const BUILD_MILESTONE_MARKERS: [(&str, BuildMilestone); 6] = [
    ("start importing", BuildMilestone::ImportingAssets),
    (
        "displayprogressbar: compiling scripts",
        BuildMilestone::CompilingScripts,
    ),
    ("[umayulivebuild] building", BuildMilestone::BuildingScenes),
    ("il2cpp_codegen", BuildMilestone::ConvertingIl2cpp),
    ("c_win64_vs2022", BuildMilestone::CompilingCpp),
    ("[umayulivebuild] succeeded", BuildMilestone::Succeeded),
];

/// Lines of a failed `build.log` worth quoting back to the user.
const BUILD_ERROR_MARKERS: [&str; 4] = [
    "error CS",
    "Error building",
    "[UmaYuLiveBuild] Failed",
    "Exception:",
];

/// Lines quoted when a failed log carries none of [`BUILD_ERROR_MARKERS`].
const BUILD_ERROR_FALLBACK_LINES: usize = 5;
/// How much of a large `build.log` the error scan reads, from the end: the last lines are the ones
/// that explain a failure.
const BUILD_ERROR_WINDOW: u64 = 512 * 1024;
/// Error lines the failure carries, so the UI stays readable.
const BUILD_ERROR_LIMIT: usize = 6;
/// Unity arguments that make `UmaYuLiveBuildScript.BuildWindows64` run headless and quit.
const UNITY_BATCH_FLAGS: [&str; 2] = ["-batchmode", "-quit"];
/// The switch the add-on's build script reads the output folder from.
const UNITY_BUILD_OUTPUT_FLAG: &str = "-buildOutput";
/// The switch that redirects Unity's log to a file.
const UNITY_LOG_FLAG: &str = "-logFile";

/// The compatible editor to build with, refusing an override that names an incompatible version:
/// Unity bakes the project against `2022.3.62f3`, so a newer editor would silently rewrite it.
fn build_editor() -> Result<UnityEditor, SetupError> {
    if let Some(exe) = configured_editor_exe() {
        let version = version_of(&exe);
        if version_is_compatible(&version) {
            return Ok(UnityEditor { version, exe });
        }
        return Err(SetupError::EditorMissing {
            found: Some(if version.is_empty() {
                exe.display().to_string()
            } else {
                version
            }),
        });
    }
    find_unity_editor().ok_or(SetupError::EditorMissing { found: None })
}

/// Whether `version` is one of [`COMPATIBLE_UNITY_VERSIONS`].
fn version_is_compatible(version: &str) -> bool {
    COMPATIBLE_UNITY_VERSIONS.contains(&version)
}

/// Whether `path` is held by another process. A player that runs from the output folder locks its
/// own executable, which a rebuild would fail to replace.
fn is_locked(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    match fs::OpenOptions::new().read(true).write(true).open(path) {
        Ok(_) => false,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// The player files `dir` lacks: the executable, its two DLLs and its data folder.
fn missing_build_parts(dir: &Path) -> Vec<String> {
    if !dir.is_dir() {
        return vec![dir.display().to_string()];
    }
    let mut missing = Vec::new();
    for part in BUILD_PARTS {
        if !dir.join(part).is_file() {
            missing.push(part.to_string());
        }
    }
    if !dir.join(PLAYER_DATA_DIR).is_dir() {
        missing.push(PLAYER_DATA_DIR.to_string());
    }
    missing
}

/// Reads a growing `build.log` incrementally: only the bytes appended since the previous call are
/// parsed, so polling every [`BUILD_POLL`] stays cheap even for a multi-megabyte log.
struct BuildLogTail {
    path: PathBuf,
    offset: u64,
    tail: VecDeque<String>,
    milestone: Option<BuildMilestone>,
    partial: String,
}

impl BuildLogTail {
    /// Starts at the beginning of `path`; a missing file simply reads as empty.
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            offset: 0,
            tail: VecDeque::with_capacity(BUILD_TAIL_LINES),
            milestone: None,
            partial: String::new(),
        }
    }

    /// Parses whatever was appended since the last call and returns the current snapshot.
    fn read_new(&mut self) -> BuildProgress {
        if let Ok(mut file) = fs::File::open(&self.path) {
            let len = file.metadata().map(|m| m.len()).unwrap_or(0);
            if len > self.offset && file.seek(SeekFrom::Start(self.offset)).is_ok() {
                let mut appended = String::new();
                let mut chunk = file.take(len - self.offset);
                if chunk.read_to_string(&mut appended).is_ok() {
                    self.offset += appended.len() as u64;
                    self.absorb(&appended);
                }
            }
        }
        BuildProgress {
            milestone: self.milestone,
            tail: self.tail.iter().cloned().collect(),
        }
    }

    /// Folds the newly read text into whole lines, the milestone and the bounded tail.
    fn absorb(&mut self, appended: &str) {
        self.partial.push_str(appended);
        while let Some(index) = self.partial.find('\n') {
            let line = self.partial[..index].trim_end_matches('\r').to_string();
            self.partial.drain(..=index);
            if let Some(milestone) = milestone_of_line(&line) {
                let advanced = self
                    .milestone
                    .is_none_or(|seen| milestone.rank() > seen.rank());
                if advanced {
                    self.milestone = Some(milestone);
                }
            }
            self.tail.push_back(line);
            while self.tail.len() > BUILD_TAIL_LINES {
                self.tail.pop_front();
            }
        }
    }
}

/// The milestone one log line announces, if any.
fn milestone_of_line(line: &str) -> Option<BuildMilestone> {
    let lower = line.to_ascii_lowercase();
    BUILD_MILESTONE_MARKERS
        .iter()
        .find(|(marker, _)| lower.contains(marker))
        .map(|(_, milestone)| *milestone)
}

/// The lines of `log` that explain why a build failed. Reads only the tail of the file: a Unity
/// log ends up tens of megabytes long and the failure is always near its end.
fn build_error_lines(log: &Path) -> Vec<String> {
    let text = read_log_tail(log, BUILD_ERROR_WINDOW);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let mut found: Vec<String> = lines
        .iter()
        .filter(|line| {
            BUILD_ERROR_MARKERS
                .iter()
                .any(|marker| line.contains(marker))
        })
        .map(|line| line.trim().to_string())
        .collect();
    if found.is_empty() {
        let from = lines.len().saturating_sub(BUILD_ERROR_FALLBACK_LINES);
        found = lines[from..]
            .iter()
            .map(|line| line.trim().to_string())
            .collect();
    }
    found.truncate(BUILD_ERROR_LIMIT);
    found
}

/// The last `window` bytes of `log` as text, cut to its first whole line.
fn read_log_tail(log: &Path, window: u64) -> String {
    let Ok(mut file) = fs::File::open(log) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(window);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut text = String::new();
    if file.read_to_string(&mut text).is_err() {
        return String::new();
    }
    if start > 0 {
        if let Some(index) = text.find('\n') {
            text.drain(..=index);
        }
    }
    text
}

/// Whether a build output entry is a debug folder a clean build removes.
fn is_debug_dir(name: &str) -> bool {
    DEBUG_DIR_SUFFIXES
        .iter()
        .any(|marker| name.contains(marker))
}

/// Removes the debug folders and symbol files inside a finished build, returning how many entries
/// were dropped. Missing entries are fine: a build only produces them in some configurations.
fn clean_build_artifacts(dir: &Path) -> Result<usize, SetupError> {
    let mut removed = 0usize;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let entries = match fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(io_err("list", &current, &error)),
        };
        for entry in entries {
            let entry = entry.map_err(|e| io_err("list", &current, &e))?;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if is_debug_dir(&name) {
                    fs::remove_dir_all(&path).map_err(|e| io_err("remove", &path, &e))?;
                    removed += 1;
                } else {
                    pending.push(path);
                }
                continue;
            }
            if name.to_ascii_lowercase().ends_with(DEBUG_FILE_SUFFIX) {
                fs::remove_file(&path).map_err(|e| io_err("remove", &path, &e))?;
                removed += 1;
            }
        }
    }
    Ok(removed)
}

/// Compiles `UmaYuLive.exe` from the prepared project. Guards the environment first, streams
/// `build.log` milestones while Unity runs, then verifies and cleans the output. Returns the
/// executable path the UI may register as `gamelive_unity_exe`.
fn run_unity_build(
    opts: &SetupOptions,
    cancel: &AtomicBool,
    child_slot: &Mutex<Option<Child>>,
    tx: &Sender<SetupEvent>,
) -> Result<PathBuf, SetupError> {
    let editor = build_editor()?;
    emit(
        tx,
        SetupEvent::Note(SetupNote::BuildEditor {
            version: editor.version.clone(),
            exe: editor.exe.clone(),
        }),
    );
    if !has_il2cpp_variation(&editor) {
        return Err(SetupError::MissingIl2cpp {
            version: editor.version,
            exe: editor.exe,
        });
    }
    let project = opts.project_dir();
    if !project.is_dir() {
        return Err(SetupError::KitInvalid(format!(
            "the project folder {} is missing, run the preparation stages first",
            project.display()
        )));
    }
    let output = opts.build_dir();
    fs::create_dir_all(&output).map_err(|e| io_err("create", &output, &e))?;
    let exe = output.join(PLAYER_EXE);
    if is_locked(&exe) {
        return Err(SetupError::OutputLocked(exe));
    }
    check_cancel(cancel)?;

    let log = opts.build_log();
    let _ = fs::remove_file(&log);
    emit(
        tx,
        SetupEvent::Note(SetupNote::BuildStarted { log: log.clone() }),
    );

    let mut cmd = crate::ask_opencode::command(&editor.exe);
    cmd.args(UNITY_BATCH_FLAGS)
        .arg("-projectPath")
        .arg(&project)
        .arg("-executeMethod")
        .arg(BUILD_METHOD)
        .arg(UNITY_BUILD_OUTPUT_FLAG)
        .arg(&output)
        .arg(UNITY_LOG_FLAG)
        .arg(&log)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let child = cmd.spawn().map_err(|e| io_err("start", &editor.exe, &e))?;
    *lock_child_slot(child_slot) = Some(child);

    let mut tail = BuildLogTail::new(&log);
    let mut last_report = BuildProgress::default();
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            kill_child(child_slot);
            return Err(SetupError::Cancelled);
        }
        let exited = {
            let mut slot = lock_child_slot(child_slot);
            match slot.as_mut() {
                Some(child) => child.try_wait().ok().flatten(),
                None => return Err(SetupError::Cancelled),
            }
        };
        let report = tail.read_new();
        if report.milestone != last_report.milestone || report.tail != last_report.tail {
            emit(tx, SetupEvent::Build(report.clone()));
            last_report = report;
        }
        if let Some(status) = exited {
            let _ = lock_child_slot(child_slot).take();
            break status;
        }
        thread::sleep(BUILD_POLL);
    };

    // One last read: Unity writes its closing lines just before it exits.
    let report = tail.read_new();
    if report.milestone != last_report.milestone || report.tail != last_report.tail {
        emit(tx, SetupEvent::Build(report));
    }

    if !status.success() {
        let errors = build_error_lines(&log);
        return Err(SetupError::BuildFailed {
            code: status.code(),
            log,
            errors,
        });
    }
    let missing = missing_build_parts(&output);
    if !missing.is_empty() {
        return Err(SetupError::BuildIncomplete { exe, missing });
    }
    if opts.clean_build {
        let removed = clean_build_artifacts(&output)?;
        emit(
            tx,
            SetupEvent::Note(SetupNote::DebugFilesRemoved { removed }),
        );
    }
    Ok(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Unity install path names its own version; a bare executable name does not.
    #[test]
    fn unity_version_reads_the_install_path() {
        assert_eq!(
            version_of(Path::new(
                "C:/Program Files/Unity/Hub/Editor/2022.3.62f3/Editor/Unity.exe"
            )),
            "2022.3.62f3"
        );
        assert_eq!(version_of(Path::new("Unity.exe")), "");
    }

    /// The setup guide calls `start_if_idle` every frame: the probe starts once while empty and a
    /// finished report keeps it idle until an explicit `recheck` clears it.
    #[test]
    fn prereq_probe_runs_once_and_rechecks_only_on_request() {
        let mut probe = PrereqProbe::default();
        probe.start_if_idle();
        assert!(probe.is_probing(), "the first call starts a probe");

        let (tx, rx) = channel();
        let mut finished = PrereqProbe {
            rx: Some(rx),
            report: None,
        };
        tx.send(PrereqReport::default()).expect("send report");
        assert!(finished.poll(), "the finished report is collected");
        assert!(!finished.is_probing());
        finished.start_if_idle();
        assert!(
            !finished.is_probing(),
            "a finished report stops automatic probes"
        );

        finished.recheck();
        assert!(finished.is_probing(), "recheck starts a fresh probe");
        assert!(finished.report.is_none(), "recheck clears the stale report");
    }

    /// The probe resolves a workspace, never claims an IL2CPP module without an editor, and
    /// explains an incomplete build with the files it lacks.
    #[test]
    fn probe_reports_a_consistent_picture() {
        let report = probe_prereqs();
        assert!(report.work_dir.is_absolute());
        assert!(!report.il2cpp || report.editor.is_some());
        if let InstalledExe::Incomplete { missing, .. } = &report.installed_exe {
            assert!(!missing.is_empty());
        }
        eprintln!("prereq report: {report:?}");
    }

    /// A scratch folder for one test, removed by the test when it is done.
    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "umayu_installer_{tag}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch folder");
        dir
    }

    /// A stored-entry archive built from `(name, body, unix mode)` rows, so tests can carry
    /// hostile names and symlink entries a normal archive never has.
    fn write_zip(path: &Path, entries: &[(&str, &str, u32)]) {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(fs::File::create(path).expect("create archive"));
        for (name, body, mode) in entries {
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .unix_permissions(*mode);
            zip.start_file(*name, options).expect("start entry");
            zip.write_all(body.as_bytes()).expect("write entry");
        }
        zip.finish().expect("finish archive");
    }

    /// The shipped manifest's upstream is accepted; anything else is refused before a download.
    #[test]
    fn upstream_source_must_be_the_pinned_viewer() {
        let pinned_zip = format!("{UPSTREAM_REPOSITORY_URL}/archive/{PINNED_UPSTREAM_COMMIT}.zip");
        assert!(
            verify_upstream_source(&Upstream {
                repository: UPSTREAM_REPOSITORY_URL.to_string(),
                commit: PINNED_UPSTREAM_COMMIT.to_string(),
                zip_url: pinned_zip.clone(),
            })
            .is_ok()
        );

        let rejected = [
            (
                "branch instead of a sha",
                UPSTREAM_REPOSITORY_URL,
                "main",
                pinned_zip.clone(),
            ),
            (
                "another host",
                UPSTREAM_REPOSITORY_URL,
                PINNED_UPSTREAM_COMMIT,
                "https://evil.example/UmaViewer.zip".to_string(),
            ),
            (
                "plain http",
                UPSTREAM_REPOSITORY_URL,
                PINNED_UPSTREAM_COMMIT,
                pinned_zip.replacen("https://", "http://", 1),
            ),
            (
                "another repository",
                "https://github.com/someone/UmaViewer",
                PINNED_UPSTREAM_COMMIT,
                pinned_zip.clone(),
            ),
        ];
        for (tag, repository, commit, zip_url) in rejected {
            let result = verify_upstream_source(&Upstream {
                repository: repository.to_string(),
                commit: commit.to_string(),
                zip_url,
            });
            assert!(
                matches!(result, Err(SetupError::UpstreamSource(_))),
                "{tag}: {result:?}"
            );
        }
    }

    /// Archive and manifest paths may only ever point inside the folder they are resolved under.
    #[test]
    fn unsafe_paths_are_refused() {
        assert!(safe_relative("Assets/Scripts/Sample.cs").is_ok());
        assert_eq!(
            safe_relative("Assets\\Scripts\\Sample.cs").expect("windows separators"),
            PathBuf::from("Assets").join("Scripts").join("Sample.cs")
        );
        for raw in [
            "",
            "../../evil.txt",
            "Assets/../../evil.txt",
            "/absolute.txt",
            "C:/Windows/evil.txt",
            "Assets/C:evil.txt",
            "Assets/file.txt:hidden",
            "a\0b",
        ] {
            assert!(
                matches!(safe_segments(raw), Err(SetupError::UnsafePath(_))),
                "'{raw}' should be refused"
            );
        }
    }

    /// Extraction drops GitHub's wrapper folder, keeps nested files, and refuses traversal,
    /// absolute names and symlink entries instead of writing them somewhere else.
    #[test]
    fn archives_extract_stripped_and_without_traversal() {
        let dir = scratch("zip");
        let good = dir.join("good.zip");
        write_zip(
            &good,
            &[
                ("UmaViewer-07f82e9f/Assets/a.txt", "alpha", 0o644),
                ("UmaViewer-07f82e9f/Assets/sub/b.txt", "beta", 0o644),
            ],
        );
        let dest = dir.join("out");
        let files = extract_github_zip_stripped(&good, &dest, &AtomicBool::new(false))
            .expect("extract the archive");
        assert_eq!(files, 2);
        assert_eq!(
            fs::read_to_string(dest.join("Assets").join("sub").join("b.txt")).expect("nested file"),
            "beta"
        );
        assert!(!dest.join("UmaViewer-07f82e9f").exists());

        let hostile: [(&str, &[(&str, &str, u32)]); 2] = [
            ("dotdot", &[("UmaViewer-x/../evil.txt", "x", 0o644)]),
            ("absolute", &[("/absolute.txt", "x", 0o644)]),
        ];
        let mut cases: Vec<(&str, PathBuf)> = Vec::new();
        for (tag, entries) in hostile {
            let path = dir.join(format!("{tag}.zip"));
            write_zip(&path, entries);
            cases.push((tag, path));
        }
        let symlink = dir.join("symlink.zip");
        {
            let mut zip = zip::ZipWriter::new(fs::File::create(&symlink).expect("create archive"));
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            zip.add_symlink("UmaViewer-x/link.txt", "target", options)
                .expect("add symlink entry");
            zip.finish().expect("finish archive");
        }
        cases.push(("symlink", symlink));

        for (tag, path) in cases {
            let dest = dir.join(format!("out_{tag}"));
            let result = extract_github_zip_stripped(&path, &dest, &AtomicBool::new(false));
            assert!(
                matches!(result, Err(SetupError::UnsafePath(_))),
                "{tag}: {result:?}"
            );
            assert!(
                !dir.join("evil.txt").exists(),
                "{tag} escaped the destination"
            );
            assert!(!dest.join("link.txt").exists(), "{tag} wrote a symlink");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// A CRLF + BOM file is hashed in its LF form, rewritten with the patch's own BOM and line
    /// endings, verified against the target checksum, and left alone on the next run.
    #[test]
    fn patches_rewrite_with_the_promised_bom_and_line_endings() {
        let dir = scratch("patch");
        let project = dir.join("project");
        let kit = dir.join("kit");
        let rel = "Assets/Scripts/Sample.cs";
        fs::create_dir_all(project.join("Assets").join("Scripts")).expect("project");
        fs::create_dir_all(kit.join("patches").join("files")).expect("kit");

        let base_lf = ["using System;", "class Sample {", "}", ""].join("\n");
        let target_lf = ["using System;", "class Sample {", "    // patched", "}", ""].join("\n");

        let mut base_bytes = Vec::from(UTF8_BOM);
        base_bytes.extend_from_slice(base_lf.replace('\n', CRLF).as_bytes());
        fs::write(project.join(rel), &base_bytes).expect("base file");

        let patch_doc = serde_json::json!({
            "format": UPATCH_FORMAT,
            "path": rel,
            "base_sha256_lf": sha256_hex(base_lf.as_bytes()),
            "target_sha256_lf": sha256_hex(target_lf.as_bytes()),
            "target_bom": true,
            "target_eol": CRLF,
            "ops": [[2, 0, ["    // patched"]]],
        });
        let patch_name = "patches/files/001_Sample.cs.upatch.json";
        fs::write(kit.join(patch_name), patch_doc.to_string()).expect("patch document");

        let entry = PatchEntry {
            path: rel.to_string(),
            patch_file: patch_name.to_string(),
            base_sha256_lf: sha256_hex(base_lf.as_bytes()),
            target_sha256_lf: sha256_hex(target_lf.as_bytes()),
        };
        let entries = std::slice::from_ref(&entry);
        assert_eq!(
            apply_all_patches(&project, &kit, entries).expect("apply"),
            (1, 0)
        );

        let mut expected = Vec::from(UTF8_BOM);
        expected.extend_from_slice(target_lf.replace('\n', CRLF).as_bytes());
        assert_eq!(fs::read(project.join(rel)).expect("patched file"), expected);
        assert_eq!(
            read_lf_text(&project.join(rel)).expect("lf text"),
            target_lf
        );

        // Idempotent: the second run recognises the target checksum and touches nothing.
        assert_eq!(
            apply_all_patches(&project, &kit, entries).expect("re-apply"),
            (0, 1)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A tree that matches neither the pinned base nor the patched target is refused, and the
    /// file is left as it was: the pre-flight runs before the first write.
    #[test]
    fn patches_refuse_a_tree_that_is_not_the_pinned_base() {
        let dir = scratch("mismatch");
        let project = dir.join("project");
        let kit = dir.join("kit");
        let rel = "Assets/Scripts/Sample.cs";
        fs::create_dir_all(project.join("Assets").join("Scripts")).expect("project");
        fs::create_dir_all(&kit).expect("kit");
        fs::write(project.join(rel), b"something else\n").expect("file");

        let entry = PatchEntry {
            path: rel.to_string(),
            patch_file: "patches/files/001_Sample.cs.upatch.json".to_string(),
            base_sha256_lf: sha256_hex(b"base\n"),
            target_sha256_lf: sha256_hex(b"target\n"),
        };
        let result = apply_all_patches(&project, &kit, std::slice::from_ref(&entry));
        assert!(
            matches!(result, Err(SetupError::PatchStateMismatch { .. })),
            "{result:?}"
        );
        assert_eq!(
            fs::read_to_string(project.join(rel)).expect("file"),
            "something else\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// An op list that runs past the end of the file is malformed, not silently clamped.
    #[test]
    fn patch_ops_outside_the_file_are_refused() {
        let patch = Upatch {
            format: UPATCH_FORMAT.to_string(),
            path: "Assets/Sample.cs".to_string(),
            target_sha256_lf: String::new(),
            target_bom: false,
            target_eol: lf_eol(),
            ops: vec![UpatchOp(9, 0, None), UpatchOp(0, 5, None)],
        };
        assert!(matches!(
            rebuild_text("a\nb", &patch),
            Err(SetupError::PatchFormat { .. })
        ));
        let empty = Upatch {
            ops: Vec::new(),
            ..patch
        };
        assert_eq!(rebuild_text("a\nb", &empty).expect("no ops"), "a\nb");
    }

    /// Deleting every file of a legacy folder folds the folder and its `.meta` sidecar away, and
    /// leaves folders that still hold something.
    #[test]
    fn legacy_deletions_fold_empty_directories_and_meta() {
        let dir = scratch("delete");
        let project = dir.join("project");
        let legacy = project
            .join("Assets")
            .join("Plugins")
            .join("StandaloneFileBrowser");
        fs::create_dir_all(&legacy).expect("legacy folder");
        fs::write(legacy.join("Ookii.Dialogs.dll"), b"dll").expect("legacy file");
        fs::write(
            project
                .join("Assets")
                .join("Plugins")
                .join("StandaloneFileBrowser.meta"),
            b"",
        )
        .expect("legacy meta");
        fs::write(
            project.join("Assets").join("Plugins").join("Keep.dll"),
            b"keep",
        )
        .expect("kept file");

        let files = vec!["Assets/Plugins/StandaloneFileBrowser/Ookii.Dialogs.dll".to_string()];
        assert_eq!(delete_legacy_files(&project, &files).expect("delete"), 1);
        assert!(!legacy.exists());
        assert!(
            !project
                .join("Assets")
                .join("Plugins")
                .join("StandaloneFileBrowser.meta")
                .exists()
        );
        assert!(
            project
                .join("Assets")
                .join("Plugins")
                .join("Keep.dll")
                .is_file()
        );
        assert!(project.join("Assets").join("Plugins").is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    /// The add-on tree is copied into the project with its folder structure intact.
    #[test]
    fn addon_files_are_installed_into_the_project() {
        let dir = scratch("addon");
        let kit = dir.join("kit");
        let project = dir.join("project");
        let editor = kit.join("addon").join("Assets").join("Editor");
        fs::create_dir_all(&editor).expect("kit");
        fs::create_dir_all(&project).expect("project");
        fs::write(editor.join("UmaYuLiveBuildScript.cs"), b"// build").expect("add-on file");
        fs::write(editor.join("UmaYuLiveBuildScript.cs.meta"), b"meta").expect("add-on meta");

        assert_eq!(install_addon_files(&kit, &project).expect("install"), 2);
        assert_eq!(
            fs::read_to_string(
                project
                    .join("Assets")
                    .join("Editor")
                    .join("UmaYuLiveBuildScript.cs")
            )
            .expect("installed file"),
            "// build"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A download only ever starts on HTTPS, and a job cancelled before it begins stops at once.
    #[test]
    fn downloads_refuse_plain_http_and_honour_an_early_cancel() {
        let dir = scratch("download");
        let Some(curl) = find_curl() else {
            eprintln!("curl.exe is not available on this machine");
            let _ = fs::remove_dir_all(&dir);
            return;
        };
        let slot = Mutex::new(None);
        let (tx, _rx) = channel();
        let result = download(
            &curl,
            "http://github.com/Nyakij/UmaYuLive/archive/refs/heads/main.zip",
            &dir.join("kit.zip"),
            DownloadKind::AddonKit,
            &AtomicBool::new(false),
            &slot,
            &tx,
        );
        assert!(
            matches!(result, Err(SetupError::InsecureUrl(_))),
            "{result:?}"
        );
        assert!(!dir.join("kit.zip").exists());
        assert!(!dir.join("kit.zip.part").exists());

        let opts = SetupOptions {
            work_dir: dir.clone(),
            addon_local_dir: None,
            addon_url: ADDON_ARCHIVE_URL.to_string(),
            build: false,
            clean_build: false,
        };
        let outcome = run_pipeline(&opts, &AtomicBool::new(true), &slot, &tx);
        assert!(matches!(outcome, Err(SetupError::Cancelled)), "{outcome:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A job cancelled while it is downloading kills its `curl.exe` child, deletes the `.part`
    /// file and reports `Cancelled`. Network-bound, so it runs only on request.
    #[test]
    #[ignore = "downloads over the network to have something to cancel"]
    fn cancelling_a_running_job_cleans_up_its_partial_download() {
        let Some(work) = std::env::var_os("UMAYU_LIVE_WORK_DIR").map(PathBuf::from) else {
            eprintln!(
                "set UMAYU_LIVE_WORK_DIR to a throwaway folder to run the cancellation check"
            );
            return;
        };
        let dir = work.join("cancel");
        let _ = fs::remove_dir_all(&dir);
        let opts = SetupOptions {
            work_dir: dir.clone(),
            addon_local_dir: None,
            addon_url: ADDON_ARCHIVE_URL.to_string(),
            build: false,
            clean_build: false,
        };
        let mut job = SetupJob::start(opts);
        // Wait for real bytes on disk before cancelling, so the partial file actually exists.
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut saw_download = false;
        while Instant::now() < deadline && !saw_download {
            while let Some(event) = job.poll() {
                if let SetupEvent::Download { bytes, .. } = event {
                    saw_download = bytes > 0;
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        job.cancel();

        let mut failure = None;
        while job.is_running() {
            while let Some(event) = job.poll() {
                if let SetupEvent::Done(result) = event {
                    failure = Some(result);
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(saw_download, "the download never reported progress");
        assert!(
            matches!(failure, Some(Err(SetupError::Cancelled))),
            "{failure:?}"
        );
        let leftovers: Vec<PathBuf> = fs::read_dir(dir.join("cache"))
            .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        assert!(
            leftovers
                .iter()
                .all(|path| !path.to_string_lossy().ends_with(".part")),
            "a partial download was left behind: {leftovers:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// End-to-end against the real kit and the real pinned upstream: downloads both archives,
    /// applies every patch and installs every add-on file. Network-bound and slow, so it runs only
    /// on request (`cargo test -- --ignored`) and only into a throwaway folder named by
    /// `UMAYU_LIVE_WORK_DIR`; `UMAYU_LIVE_KIT_DIR` points it at a local kit instead of downloading.
    #[test]
    #[ignore = "downloads the pinned UmaViewer archive over the network"]
    fn real_pipeline_prepares_a_complete_project() {
        let Some(work) = std::env::var_os("UMAYU_LIVE_WORK_DIR").map(PathBuf::from) else {
            eprintln!("set UMAYU_LIVE_WORK_DIR to a throwaway folder to run the live pipeline");
            return;
        };
        let opts = SetupOptions {
            work_dir: work,
            addon_local_dir: std::env::var_os("UMAYU_LIVE_KIT_DIR").map(PathBuf::from),
            addon_url: ADDON_ARCHIVE_URL.to_string(),
            build: false,
            clean_build: false,
        };
        let cancel = AtomicBool::new(false);
        let child = Mutex::new(None);
        let (tx, rx) = channel();
        let outcome = run_pipeline(&opts, &cancel, &child, &tx).expect("pipeline");
        for event in rx.try_iter() {
            match event {
                SetupEvent::Stage(stage) => {
                    eprintln!("stage {}/{}", stage.number(), SetupStage::COUNT);
                }
                SetupEvent::Download { kind, bytes, .. } => eprintln!("{kind:?}: {bytes} bytes"),
                SetupEvent::Note(note) => eprintln!("{note}"),
                SetupEvent::Build(progress) => {
                    if let Some(milestone) = progress.milestone {
                        eprintln!("build milestone: {milestone}");
                    }
                }
                SetupEvent::Done(_) => {}
            }
        }

        let kit = opts
            .addon_local_dir
            .clone()
            .unwrap_or_else(|| opts.kit_dir());
        let manifest = load_manifest(&kit).expect("manifest");
        let delete_list = load_delete_list(&kit).expect("delete list");
        assert_eq!(outcome.patched, manifest.patches.len(), "applied patches");
        assert_eq!(
            outcome.deleted,
            delete_list.files.len(),
            "deleted legacy files"
        );
        assert_eq!(
            outcome.addon_files,
            count_files(&kit.join(ADDON_TREE)),
            "installed add-on files"
        );
        assert!(outcome.project_dir.join(QUARANTINE_PROBE).is_file());
        for entry in &manifest.patches {
            let file = outcome
                .project_dir
                .join(safe_relative(&entry.path).expect("path"));
            assert_eq!(
                sha256_hex(read_lf_text(&file).expect("patched file").as_bytes()),
                entry.target_sha256_lf,
                "{}",
                entry.path
            );
        }
    }

    /// Milestones only ever advance, are recognised case-insensitively, and the tail only keeps the
    /// newest `BUILD_TAIL_LINES` lines even when the log grows past them.
    #[test]
    fn build_log_lines_fold_into_milestones_and_a_bounded_tail() {
        assert_eq!(
            milestone_of_line("[UmaYuLiveBuild] Building 2 scenes -> D:/out/UmaYuLive.exe"),
            Some(BuildMilestone::BuildingScenes)
        );
        assert_eq!(
            milestone_of_line("DisplayProgressbar: Compiling Scripts"),
            Some(BuildMilestone::CompilingScripts)
        );
        assert_eq!(
            milestone_of_line("[BUSY      6s] IL2CPP_CodeGen D:/bee.traceevents"),
            Some(BuildMilestone::ConvertingIl2cpp)
        );
        assert_eq!(
            milestone_of_line("[ 66/240    0s] C_Win64_VS2022 D:/obj.obj"),
            Some(BuildMilestone::CompilingCpp)
        );
        assert_eq!(
            milestone_of_line("[UmaYuLiveBuild] Succeeded: 1234 bytes"),
            Some(BuildMilestone::Succeeded)
        );
        assert_eq!(milestone_of_line("noise from the editor"), None);
        assert!(
            BuildMilestone::CompilingCpp.rank() > BuildMilestone::ImportingAssets.rank(),
            "rank order is the build order"
        );

        let dir = scratch("logtail");
        let log = dir.join("build.log");
        assert!(BuildLogTail::new(&log).read_new().tail.is_empty());

        let mut body = String::new();
        for index in 0..(BUILD_TAIL_LINES + 20) {
            body.push_str(&format!("line {index}\n"));
        }
        body.push_str("DisplayProgressbar: Compiling Scripts\r\n");
        body.push_str("[UmaYuLiveBuild] Building 2 scenes\n");
        fs::write(&log, &body).expect("log");

        let mut tail = BuildLogTail::new(&log);
        let report = tail.read_new();
        assert_eq!(report.milestone, Some(BuildMilestone::BuildingScenes));
        assert_eq!(report.tail.len(), BUILD_TAIL_LINES);
        assert_eq!(
            report.tail.last().expect("last line"),
            "[UmaYuLiveBuild] Building 2 scenes"
        );
        assert!(
            report.tail.iter().all(|line| !line.contains('\r')),
            "CRLF was not folded"
        );

        // Appending keeps only the new bytes and never re-reads the file's head.
        fs::write(
            &log,
            format!("{body}[UmaYuLiveBuild] Succeeded: 4096 bytes\n"),
        )
        .expect("grow log");
        let grown = tail.read_new();
        assert_eq!(grown.milestone, Some(BuildMilestone::Succeeded));
        assert_eq!(
            grown.tail.last().expect("last line"),
            "[UmaYuLiveBuild] Succeeded: 4096 bytes"
        );

        // An import message Unity emits after the player build starts must not walk the milestone back.
        fs::write(
            &log,
            format!("{body}Start importing Assets/Scripts/Thing.cs\n"),
        )
        .expect("late import");
        assert_eq!(
            tail.read_new().milestone,
            Some(BuildMilestone::Succeeded),
            "a re-import walked the milestone back"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A failed build quotes the log's own error lines, and falls back to its last lines when no
    /// marker matches; an oversized log is only read from its tail.
    #[test]
    fn build_errors_quote_the_log_and_fall_back_to_its_tail() {
        let dir = scratch("builderrors");
        let log = dir.join("build.log");
        fs::write(
            &log,
            "Starting build\nAssets/Scripts/Thing.cs(12,3): error CS1002: ; expected\n\
             [UmaYuLiveBuild] Failed: result=Failed, errors=1\n",
        )
        .expect("log");
        let lines = build_error_lines(&log);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("error CS1002"));
        assert!(lines[1].contains("[UmaYuLiveBuild] Failed"));

        fs::write(&log, "first\nsecond\nthird\n").expect("plain log");
        assert_eq!(build_error_lines(&log), ["first", "second", "third"]);

        // A log larger than the scan window only ever contributes its tail.
        let mut big = String::from("head that must not be quoted\n");
        big.push_str(&"filler line\n".repeat(20));
        big.push_str("tail: error CS0000: late failure\n");
        fs::write(&log, &big).expect("big log");
        let lines = build_error_lines(&log);
        assert!(
            lines.iter().any(|line| line.contains("error CS0000")),
            "{lines:?}"
        );

        assert!(build_error_lines(&dir.join("missing.log")).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Only a complete player passes the post-build check, and an incompatible editor override is
    /// refused instead of building the project with the wrong Unity version.
    #[test]
    fn build_validation_catches_a_partial_player_and_a_wrong_editor() {
        let dir = scratch("buildout");
        let output = dir.join("build");
        fs::create_dir_all(&output).expect("output");

        assert_eq!(
            missing_build_parts(&output),
            vec![
                "UnityPlayer.dll".to_string(),
                "GameAssembly.dll".to_string(),
                PLAYER_DATA_DIR.to_string(),
            ]
        );
        assert_eq!(
            missing_build_parts(&dir.join("nope")),
            vec![dir.join("nope").display().to_string()]
        );

        for part in BUILD_PARTS {
            fs::write(output.join(part), b"dll").expect("player part");
        }
        fs::write(output.join(PLAYER_EXE), b"exe").expect("player exe");
        fs::create_dir(output.join(PLAYER_DATA_DIR)).expect("data folder");
        assert!(missing_build_parts(&output).is_empty());

        // A closed file is never reported as locked; a missing one certainly is not.
        assert!(!is_locked(&output.join(PLAYER_EXE)));
        assert!(!is_locked(&output.join("absent.exe")));

        assert!(version_is_compatible("2022.3.62f3"));
        assert!(version_is_compatible("2022.3.62f1"));
        assert!(!version_is_compatible("6000.0.23f1"));
        assert!(!version_is_compatible(""));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A clean build drops the debug folders and symbol files and keeps everything else.
    #[test]
    fn clean_build_removes_debug_folders_and_symbols_only() {
        let dir = scratch("cleanbuild");
        let output = dir.join("build");
        fs::create_dir_all(output.join("UmaYuLive_Data")).expect("data folder");
        fs::create_dir_all(output.join("UmaYuLive_BackUpThisFolder_12345")).expect("backup");
        fs::create_dir_all(output.join("Crashes_DoNotShip")).expect("crash folder");
        fs::create_dir_all(output.join("UmaYuLive_Data").join("Resources")).expect("resources");
        fs::write(output.join("UmaYuLive.exe"), b"exe").expect("exe");
        fs::write(output.join("UnityPlayer.dll"), b"dll").expect("player");
        fs::write(output.join("UnityPlayer.pdb"), b"symbols").expect("player symbols");
        fs::write(
            output
                .join("UmaYuLive_Data")
                .join("Resources")
                .join("managed.pdb"),
            b"symbols",
        )
        .expect("nested symbols");

        assert_eq!(clean_build_artifacts(&output).expect("clean"), 4);
        assert!(!output.join("UmaYuLive_BackUpThisFolder_12345").exists());
        assert!(!output.join("Crashes_DoNotShip").exists());
        assert!(!output.join("UnityPlayer.pdb").exists());
        assert!(
            !output
                .join("UmaYuLive_Data")
                .join("Resources")
                .join("managed.pdb")
                .exists()
        );
        assert!(output.join("UmaYuLive.exe").is_file());
        assert!(output.join("UnityPlayer.dll").is_file());
        assert!(output.join("UmaYuLive_Data").join("Resources").is_dir());

        // A second pass has nothing left to do, and a missing folder is not an error.
        assert_eq!(clean_build_artifacts(&output).expect("clean again"), 0);
        assert_eq!(
            clean_build_artifacts(&dir.join("absent")).expect("absent folder"),
            0
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// End-to-end through the Unity build stage: prepares the project, then runs the batch build
    /// and checks the player it wrote. Very slow (a real IL2CPP build) and it needs an installed
    /// editor, so it runs only on request into `UMAYU_LIVE_WORK_DIR`.
    #[test]
    #[ignore = "runs a real Unity IL2CPP batch build"]
    fn real_pipeline_builds_the_player() {
        let Some(work) = std::env::var_os("UMAYU_LIVE_WORK_DIR").map(PathBuf::from) else {
            eprintln!("set UMAYU_LIVE_WORK_DIR to a throwaway folder to run the real build");
            return;
        };
        let opts = SetupOptions {
            work_dir: work,
            addon_local_dir: std::env::var_os("UMAYU_LIVE_KIT_DIR").map(PathBuf::from),
            addon_url: ADDON_ARCHIVE_URL.to_string(),
            build: true,
            clean_build: true,
        };
        let cancel = AtomicBool::new(false);
        let child = Mutex::new(None);
        let (tx, rx) = channel();
        let outcome = run_pipeline(&opts, &cancel, &child, &tx);
        for event in rx.try_iter() {
            match event {
                SetupEvent::Stage(stage) => {
                    eprintln!("stage {}/{}", stage.number(), SetupStage::COUNT);
                }
                SetupEvent::Download { kind, bytes, .. } => eprintln!("{kind:?}: {bytes} bytes"),
                SetupEvent::Note(note) => eprintln!("{note}"),
                SetupEvent::Build(progress) => {
                    if let Some(milestone) = progress.milestone {
                        eprintln!("build milestone: {milestone}");
                    }
                }
                SetupEvent::Done(_) => {}
            }
        }
        let outcome = outcome.expect("pipeline and build");
        assert_eq!(outcome.patched, 64, "applied patches");
        let exe = outcome.built_exe.expect("a built player");
        assert!(exe.is_file(), "{}", exe.display());
        assert!(missing_build_parts(&exe.parent().expect("output folder")).is_empty());
    }

    /// A job cancelled while Unity is building kills the editor process, so no headless batch
    /// editor is left running. Slow (it waits for a real build to start), so it runs only on
    /// request into `UMAYU_LIVE_WORK_DIR`.
    #[test]
    #[ignore = "waits for a real Unity build to start before cancelling it"]
    fn cancelling_a_running_build_kills_the_editor() {
        let Some(work) = std::env::var_os("UMAYU_LIVE_WORK_DIR").map(PathBuf::from) else {
            eprintln!(
                "set UMAYU_LIVE_WORK_DIR to a throwaway folder to run the build cancel check"
            );
            return;
        };
        let opts = SetupOptions {
            work_dir: work,
            addon_local_dir: std::env::var_os("UMAYU_LIVE_KIT_DIR").map(PathBuf::from),
            addon_url: ADDON_ARCHIVE_URL.to_string(),
            build: true,
            clean_build: false,
        };
        let mut job = SetupJob::start(opts);
        // Wait for the build stage to start, then for the editor's log to appear on disk.
        let deadline = Instant::now() + Duration::from_secs(600);
        let mut build_started = false;
        while Instant::now() < deadline && !build_started {
            while let Some(event) = job.poll() {
                match event {
                    SetupEvent::Note(SetupNote::BuildStarted { .. }) => build_started = true,
                    SetupEvent::Done(_) => panic!("the pipeline stopped before the build stage"),
                    _ => {}
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert!(build_started, "the build stage never started");
        thread::sleep(Duration::from_secs(5));
        job.cancel();

        let mut failure = None;
        while job.is_running() {
            while let Some(event) = job.poll() {
                if let SetupEvent::Done(result) = event {
                    failure = Some(result);
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(
            matches!(failure, Some(Err(SetupError::Cancelled))),
            "{failure:?}"
        );
        // The editor was killed by the cancel: no batch editor may outlive the job.
        let still_running = std::process::Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq Unity.exe", "/NH"])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).contains("Unity.exe"))
            .unwrap_or(false);
        assert!(!still_running, "a Unity batch editor survived the cancel");
    }

    /// Files under `dir`, counted the same way the installer does.
    fn count_files(dir: &Path) -> usize {
        let mut files = 0usize;
        let mut pending = vec![dir.to_path_buf()];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.filter_map(Result::ok) {
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                    Ok(_) => files += 1,
                    Err(_) => {}
                }
            }
        }
        files
    }
}
