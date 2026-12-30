//! Auto-detects and validates local Uma Musume game installations and persistent directories.

use std::path::{Path, PathBuf};

/// Operating game data region (Global English or Japanese server).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, Default,
)]
pub enum GameRegion {
    #[default]
    Global,
    Jp,
}

impl GameRegion {
    pub const ALL: [GameRegion; 2] = [GameRegion::Global, GameRegion::Jp];

    /// Settings key string for this region.
    pub fn key(self) -> &'static str {
        match self {
            GameRegion::Global => "global",
            GameRegion::Jp => "jp",
        }
    }

    /// User-facing display label for this region.
    pub fn label(self) -> &'static str {
        match self {
            GameRegion::Global => "Global",
            GameRegion::Jp => "JP",
        }
    }

    /// Parses a region from string key ("global" or "jp").
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "jp" => GameRegion::Jp,
            _ => GameRegion::Global,
        }
    }
}

/// Represents an identified Uma Musume game data installation.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GameInstallation {
    /// Friendly label indicating the installation source (e.g. "Global", "Steam JP", "DMM JP").
    pub label: String,
    /// Absolute path to the persistent game directory.
    pub path: PathBuf,
    /// Operating game region for this installation.
    pub region: GameRegion,
    /// Whether the manifest database `meta` exists.
    pub has_meta: bool,
    /// Whether the master database `master/master.mdb` exists.
    pub has_master: bool,
    /// Whether the hashed asset directory `dat` exists.
    pub has_dat: bool,
}

impl GameInstallation {
    /// Returns true if the installation has all three required elements.
    pub fn is_valid(&self) -> bool {
        self.has_meta && self.has_master && self.has_dat
    }
}

/// Collapses lexical `.` and `..` segments, normalizes path separators, and strips trailing
/// separators (preserving roots such as `D:\` or `/`) without adding `\\?\` verbatim prefixes.
pub fn normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => {
                stack.clear();
                stack.push(Component::Prefix(p));
            }
            Component::RootDir => {
                if !matches!(stack.last(), Some(Component::RootDir)) {
                    stack.push(Component::RootDir);
                }
            }
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => stack.push(Component::ParentDir),
            },
            Component::Normal(s) => {
                stack.push(Component::Normal(s));
            }
        }
    }

    if stack.is_empty() && path.as_os_str() == "." {
        return PathBuf::from(".");
    }
    let mut out = PathBuf::new();
    for comp in stack {
        out.push(comp.as_os_str());
    }
    out
}

/// Normalizes a raw path string lexically, returning an empty string for blank inputs.
pub fn normalize_path_str(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return String::new();
    }
    normalize_path(Path::new(trimmed))
        .to_string_lossy()
        .into_owned()
}

/// Compares two path strings after lexical normalization (case-insensitive on Windows).
pub fn paths_equal(a: &str, b: &str) -> bool {
    let na = normalize_path_str(a);
    let nb = normalize_path_str(b);
    #[cfg(windows)]
    {
        na.eq_ignore_ascii_case(&nb)
    }
    #[cfg(not(windows))]
    {
        na == nb
    }
}

/// Checks an arbitrary directory path for required game files.
pub fn inspect_directory(
    path: &Path,
    label: impl Into<String>,
    region: GameRegion,
) -> GameInstallation {
    let norm = normalize_path(path);
    let has_meta = norm.join("meta").is_file();
    let has_master = norm.join("master").join("master.mdb").is_file();
    let has_dat = norm.join("dat").is_dir();
    GameInstallation {
        label: label.into(),
        path: norm,
        region,
        has_meta,
        has_master,
        has_dat,
    }
}

/// Scans standard system locations for installed game directories.
pub fn detect_installations() -> Vec<GameInstallation> {
    let mut results = Vec::new();

    // 1. AppData LocalLow Cygames umamusume (Global / English)
    if let Some(local_appdata) = std::env::var_os("LOCALAPPDATA") {
        let locallow = normalize_path(&PathBuf::from(local_appdata).join("..").join("LocalLow"));
        let global_dir = normalize_path(&locallow.join("Cygames").join("umamusume"));
        if global_dir.exists() {
            let inst = inspect_directory(&global_dir, "Global (LocalLow)", GameRegion::Global);
            if inst.has_meta || inst.has_master || inst.has_dat {
                results.push(inst);
            }
        }

        // 2. AppData LocalLow Cygames UmamusumePrettyDerby_Jpn (Steam JP)
        let steam_jp_dir =
            normalize_path(&locallow.join("Cygames").join("UmamusumePrettyDerby_Jpn"));
        if steam_jp_dir.exists() {
            let inst = inspect_directory(&steam_jp_dir, "Steam JP (LocalLow)", GameRegion::Jp);
            if inst.has_meta || inst.has_master || inst.has_dat {
                results.push(inst);
            }
        }
    }

    // 3. DMM Game Player config (%APPDATA%\dmmgameplayer5\dmmgame.cnf)
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let dmm_conf = PathBuf::from(appdata)
            .join("dmmgameplayer5")
            .join("dmmgame.cnf");
        if dmm_conf.is_file() {
            if let Ok(content) = std::fs::read_to_string(&dmm_conf) {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&content) {
                    if let Some(contents) = json.get("contents").and_then(|c| c.as_array()) {
                        for item in contents {
                            let prod_id = item.get("productId").and_then(|p| p.as_str());
                            if prod_id == Some("umamusume") {
                                if let Some(install_path) = item
                                    .get("detail")
                                    .and_then(|d| d.get("path"))
                                    .and_then(|p| p.as_str())
                                {
                                    let persistent = normalize_path(
                                        &PathBuf::from(install_path)
                                            .join("umamusume_Data")
                                            .join("Persistent"),
                                    );
                                    if persistent.exists() {
                                        let inst = inspect_directory(
                                            &persistent,
                                            "DMM JP",
                                            GameRegion::Jp,
                                        );
                                        if inst.has_meta || inst.has_master || inst.has_dat {
                                            results.push(inst);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_path_str_collapses_parent_and_trailing_slashes() {
        assert_eq!(normalize_path_str("   "), "");
        #[cfg(windows)]
        {
            assert_eq!(
                normalize_path_str(r"C:\Users\Test\AppData\Local\..\LocalLow\Cygames\umamusume\"),
                r"C:\Users\Test\AppData\LocalLow\Cygames\umamusume"
            );
            assert_eq!(
                normalize_path_str("C:/Users/Test/AppData/Local/./../LocalLow/Cygames/umamusume/"),
                r"C:\Users\Test\AppData\LocalLow\Cygames\umamusume"
            );
            assert_eq!(normalize_path_str(r"D:\"), r"D:\");
            assert!(!normalize_path_str(r"D:\Umamusume\").starts_with(r"\\?\"));
        }
    }

    #[test]
    fn normalize_path_str_strips_copy_as_path_quotes() {
        #[cfg(windows)]
        {
            assert_eq!(
                normalize_path_str("\"C:\\Users\\Test\\AppData\\LocalLow\\Cygames\\umamusume\""),
                r"C:\Users\Test\AppData\LocalLow\Cygames\umamusume"
            );
        }
        assert_eq!(normalize_path_str("\"\""), "");
    }

    #[test]
    fn paths_equal_matches_parent_and_canonical_locallow() {
        #[cfg(windows)]
        {
            assert!(paths_equal(
                r"C:\Users\Test\AppData\Local\..\LocalLow\Cygames\umamusume",
                r"c:\users\test\appdata\locallow\cygames\umamusume\"
            ));
            assert!(!paths_equal(
                r"C:\Users\Test\AppData\LocalLow\Cygames\umamusume",
                r"D:\Umamusume\umamusume_Data\Persistent"
            ));
        }
        #[cfg(not(windows))]
        {
            assert!(paths_equal(
                "/tmp/Local/../LocalLow/umamusume/",
                "/tmp/LocalLow/umamusume"
            ));
        }
    }
}
