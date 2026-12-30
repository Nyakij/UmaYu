//! Wire schema for the `evt:manifest` event sent by the UmaYuLive Unity window.
//!
//! The manifest describes everything the standalone viewer needs to know about a loaded
//! Winning Live song: its CUTT timeline, stage environment, performer count, props and the
//! asset paths they reference. It is emitted once the CUTT data is available and before any
//! prop or effect is instantiated, so the Rust side can preflight assets and diagnose load
//! failures. See `plan/Plan1.md` §7.1 for the contract.

use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;

use crate::gameaudio::ManifestEntry;

/// Current manifest structure version. Increment whenever the field layout changes.
pub const MANIFEST_VERSION: u32 = 1;

/// A single hand-held prop entry authored for the loaded song.
#[derive(Debug, Clone, Deserialize)]
pub struct ManifestProp {
    /// Stable prop name used by the timeline (`prop{major}_{minor}`).
    pub name: String,
    /// Prefab asset name resolved from the CUTT prop settings.
    pub prefab: String,
    /// Conditions that decide which performer slot receives the prop.
    #[serde(default)]
    pub conditions: Vec<ManifestPropCondition>,
    /// Motion clip resolved for the prop, when the CUTT defines one.
    #[serde(default)]
    pub clip: Option<String>,
}

/// One condition group entry attached to a prop.
#[derive(Debug, Clone, Deserialize)]
pub struct ManifestPropCondition {
    /// Condition kind (for example `chara_position`).
    #[serde(rename = "type")]
    pub kind: String,
    /// Authored comparison value; keep it untyped because CUTT emits numbers and strings.
    pub value: serde_json::Value,
}

/// An effect track present in the CUTT worksheet.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "String")]
pub struct ManifestEffectTrack {
    /// Authored track type name (for example `laser`, `monitor`, `postFilm`).
    pub name: String,
}

impl From<String> for ManifestEffectTrack {
    fn from(name: String) -> Self {
        Self { name }
    }
}

/// Snapshot of a loaded song as reported by the Unity window.
#[derive(Debug, Clone, Deserialize)]
pub struct LiveManifest {
    /// Structure version of this payload; must equal [`MANIFEST_VERSION`].
    pub manifest_version: u32,
    /// Load session identifier shared by every event of the same song load.
    pub session_id: String,
    /// `music_id` of the loaded song.
    pub music_id: i32,
    /// CUTT asset name driving the timeline.
    pub cutt_name: String,
    /// Stage environment asset id (`live{stage_env_id}`).
    pub stage_env_id: i32,
    /// Number of active performer formation slots.
    pub member_count: u32,
    /// Hand-held props authored for this song.
    #[serde(default)]
    pub props: Vec<ManifestProp>,
    /// Effect tracks authored in the CUTT worksheet.
    #[serde(default)]
    pub effect_tracks: Vec<ManifestEffectTrack>,
    /// Asset paths referenced by the CUTT, stage environment and props.
    pub assets: Vec<String>,
}

impl LiveManifest {
    /// Checks the payload against the current schema contract.
    ///
    /// Returns every problem found instead of stopping at the first one so the caller can log
    /// them together. Unknown extra fields are ignored by serde and do not fail validation, so
    /// a Unity build that adds fields stays compatible with an older Rust client.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut problems = Vec::new();

        if self.manifest_version != MANIFEST_VERSION {
            problems.push(format!(
                "manifest_version {} is not supported (expected {MANIFEST_VERSION})",
                self.manifest_version
            ));
        }
        if self.session_id.trim().is_empty() {
            problems.push("session_id is empty".to_string());
        }
        for (index, asset) in self.assets.iter().enumerate() {
            if asset.trim().is_empty() {
                problems.push(format!("assets[{index}] is empty"));
            }
        }

        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }
}

/// Why an asset named by the manifest is unavailable locally.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingAssetReason {
    /// No entry in the game asset catalog carries that name.
    NotInCatalog,
    /// The catalog entry exists but the game marks its bundle as not downloaded.
    NotDownloaded,
    /// The catalog entry exists and is marked downloaded, but its file is not on disk.
    FileMissing,
    /// A direct dependency of the asset is unavailable.
    DependencyMissing,
}

impl MissingAssetReason {
    /// Short English label shown in the Live tab's asset preflight card.
    pub fn label(self) -> &'static str {
        match self {
            Self::NotInCatalog => "not found in game asset catalog",
            Self::NotDownloaded => "bundle not downloaded",
            Self::FileMissing => "bundle file missing on disk",
            Self::DependencyMissing => "required dependency missing",
        }
    }
}

/// One manifest asset that the local game data cannot satisfy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingAsset {
    /// Unresolved asset name, or the dependency's name when [`Self::dependency_of`] is set.
    pub name: String,
    /// Why the asset is unavailable.
    pub reason: MissingAssetReason,
    /// The asset that lists this name as a dependency, when applicable.
    pub dependency_of: Option<String>,
}

/// Identity of one asset preflight run: the Unity manifest session plus the catalog
/// generation that resolved it.
///
/// Caching on the session alone would reuse an empty-catalog result for the rest of the song
/// load, because the manifest usually arrives before `GameAudioCatalog::manifest_entries` has
/// finished loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetPreflightKey {
    /// Manifest session id of the loaded song.
    pub session_id: String,
    /// `GameAudioCatalog::load_generation` at the time of the check.
    pub load_generation: u64,
    /// `GameAudioCatalog::scan_generation` at the time of the check.
    pub scan_generation: u64,
}

impl AssetPreflightKey {
    /// Builds a cache key from the Unity session id and the catalog generation pair.
    pub fn new(session_id: &str, generation: (u64, u64)) -> Self {
        Self {
            session_id: session_id.to_string(),
            load_generation: generation.0,
            scan_generation: generation.1,
        }
    }

    /// Returns whether a cached preflight for this key is still valid for the given snapshot.
    pub fn matches(&self, session_id: &str, generation: (u64, u64)) -> bool {
        self.session_id == session_id && (self.load_generation, self.scan_generation) == generation
    }
}

/// Runs the asset preflight, or defers it until the local game catalog is ready.
///
/// The Unity manifest normally arrives before the catalog finished loading. Resolving its
/// names against that empty catalog would classify every asset as [`MissingAssetReason::NotInCatalog`]
/// and cache a false result, so this returns `None` while `entries` is empty. The caller then
/// skips the card/toast and recomputes as soon as the catalog generation changes.
pub fn preflight_missing_assets(
    manifest: &LiveManifest,
    entries: &[ManifestEntry],
    game_dir: &Path,
    generation: (u64, u64),
) -> Option<(AssetPreflightKey, Vec<MissingAsset>)> {
    if entries.is_empty() {
        return None;
    }
    Some((
        AssetPreflightKey::new(&manifest.session_id, generation),
        missing_assets(manifest, entries, game_dir),
    ))
}

/// Compares the manifest's asset list against the locally loaded game catalog and disk.
///
/// Names are matched case-insensitively after trimming whitespace. An asset passes when its
/// catalog entry exists, the bundle file is present under `{game_dir}/dat/{hh}/{hash}`, and
/// its transitive dependency closure (every dependency entry listed in `d` that can be
/// identified by name) is present too. Dependencies are only checked when the catalog stores
/// them as non-numeric asset names (a JSON string array or a comma/semicolon-separated list),
/// so numeric-only dependency payloads never produce false alarms.
pub fn missing_assets(
    manifest: &LiveManifest,
    entries: &[ManifestEntry],
    game_dir: &Path,
) -> Vec<MissingAsset> {
    use std::collections::{HashSet, VecDeque};

    let mut by_name: HashMap<String, &ManifestEntry> = HashMap::with_capacity(entries.len());
    for entry in entries {
        by_name
            .entry(entry.name.trim().to_ascii_lowercase())
            .or_insert(entry);
    }

    let mut missing: Vec<MissingAsset> = Vec::new();
    let mut visited_deps: HashSet<String> = HashSet::new();

    for raw_asset in &manifest.assets {
        let asset = raw_asset.trim();
        let key = asset.to_ascii_lowercase();
        let Some(entry) = by_name.get(&key).copied() else {
            push_missing(&mut missing, asset, MissingAssetReason::NotInCatalog, None);
            continue;
        };

        if !entry.exists_on_disk(game_dir) {
            let reason = if entry.state == 0 {
                MissingAssetReason::NotDownloaded
            } else {
                MissingAssetReason::FileMissing
            };
            push_missing(&mut missing, asset, reason, None);
            continue;
        }

        let mut queue: VecDeque<(String, String)> = VecDeque::new();
        for dep in parse_dependencies(entry.dependencies.as_deref()) {
            queue.push_back((asset.to_string(), dep));
        }

        while let Some((parent_name, dependency)) = queue.pop_front() {
            let dep_key = dependency.to_ascii_lowercase();
            if !visited_deps.insert(dep_key.clone()) {
                continue;
            }
            let Some(dep_entry) = by_name.get(&dep_key).copied() else {
                push_missing(
                    &mut missing,
                    &dependency,
                    MissingAssetReason::DependencyMissing,
                    Some(&parent_name),
                );
                continue;
            };
            if !dep_entry.exists_on_disk(game_dir) {
                push_missing(
                    &mut missing,
                    &dependency,
                    MissingAssetReason::DependencyMissing,
                    Some(&parent_name),
                );
                continue;
            }
            for child in parse_dependencies(dep_entry.dependencies.as_deref()) {
                queue.push_back((dep_entry.name.clone(), child));
            }
        }
    }

    missing
}

/// Adds a missing entry once, keeping manifest order.
fn push_missing(
    missing: &mut Vec<MissingAsset>,
    name: &str,
    reason: MissingAssetReason,
    dependency_of: Option<&str>,
) {
    let duplicate = missing
        .iter()
        .any(|existing| existing.name.eq_ignore_ascii_case(name) && existing.reason == reason);
    if !duplicate {
        missing.push(MissingAsset {
            name: name.to_string(),
            reason,
            dependency_of: dependency_of.map(str::to_string),
        });
    }
}

/// Returns true when a raw dependency token represents a named asset bundle rather than a
/// numeric ID or empty string.
fn is_named_asset_token(token: &str) -> bool {
    !token.is_empty() && !token.chars().all(|c| c.is_ascii_digit())
}

/// Extracts dependency asset names from the catalog's raw `dependencies` column.
///
/// Supports both JSON string arrays and comma/semicolon-delimited asset name lists (including
/// root-level bundles without `/` such as `shader`), while ignoring numeric-only payloads.
fn parse_dependencies(raw: Option<&str>) -> Vec<String> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let raw = raw.trim();
    if raw.is_empty() || raw == "[]" {
        return Vec::new();
    }

    if raw.starts_with('[') {
        return serde_json::from_str::<Vec<String>>(raw)
            .unwrap_or_default()
            .into_iter()
            .map(|token| token.trim().to_string())
            .filter(|token| is_named_asset_token(token))
            .collect();
    }

    raw.split([',', ';'])
        .map(|token| token.trim().trim_matches('"').to_string())
        .filter(|token| is_named_asset_token(token))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const BUNDLE_HASH: &str = "abcdef";

    fn entry(name: &str, hash: &str, state: i32, dependencies: Option<&str>) -> ManifestEntry {
        ManifestEntry {
            id: 1,
            name: name.to_string(),
            dependencies: dependencies.map(str::to_string),
            group: 0,
            length: 0,
            checksum: 0,
            hash_name: hash.to_string(),
            kind: 0,
            state,
            priority: 0,
            encryption_key: 0,
        }
    }

    fn manifest(assets: &[&str]) -> LiveManifest {
        LiveManifest {
            manifest_version: MANIFEST_VERSION,
            session_id: "session-1".to_string(),
            music_id: 1181,
            cutt_name: "cutt_live1181".to_string(),
            stage_env_id: 1,
            member_count: 6,
            props: Vec::new(),
            effect_tracks: Vec::new(),
            assets: assets.iter().map(|name| name.to_string()).collect(),
        }
    }

    fn temp_game_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("umayu_preflight_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp game dir");
        dir
    }

    fn place_bundle(game_dir: &Path, hash: &str) {
        let dir = game_dir.join("dat").join(&hash[0..2]);
        fs::create_dir_all(&dir).expect("create dat dir");
        fs::write(dir.join(hash), b"bundle").expect("write bundle");
    }

    #[test]
    fn empty_catalog_defers_preflight() {
        let dir = temp_game_dir("empty_catalog");
        let result = preflight_missing_assets(&manifest(&["stage/bundle"]), &[], &dir, (0, 0));
        assert!(result.is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn preflight_key_tracks_catalog_generation() {
        let key = AssetPreflightKey::new("session-1", (4, 9));
        assert!(key.matches("session-1", (4, 9)));
        assert!(!key.matches("session-1", (5, 9)));
        assert!(!key.matches("session-1", (4, 10)));
        assert!(!key.matches("session-2", (4, 9)));
    }

    #[test]
    fn preflight_runs_once_the_catalog_is_ready() {
        let dir = temp_game_dir("ready_catalog");
        place_bundle(&dir, BUNDLE_HASH);
        let entries = [entry("stage/bundle", BUNDLE_HASH, 1, None)];
        let (key, missing) =
            preflight_missing_assets(&manifest(&["stage/bundle"]), &entries, &dir, (1, 2))
                .expect("catalog ready");
        assert!(key.matches("session-1", (1, 2)));
        assert!(missing.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_assets_reports_not_in_catalog() {
        let dir = temp_game_dir("not_in_catalog");
        let missing = missing_assets(&manifest(&["stage/bundle"]), &[], &dir);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].name, "stage/bundle");
        assert_eq!(missing[0].reason, MissingAssetReason::NotInCatalog);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_assets_reports_not_downloaded() {
        let dir = temp_game_dir("not_downloaded");
        let entries = [entry("stage/bundle", BUNDLE_HASH, 0, None)];
        let missing = missing_assets(&manifest(&["stage/bundle"]), &entries, &dir);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].reason, MissingAssetReason::NotDownloaded);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_assets_reports_file_missing() {
        let dir = temp_game_dir("file_missing");
        let entries = [entry("stage/bundle", BUNDLE_HASH, 1, None)];
        let missing = missing_assets(&manifest(&["stage/bundle"]), &entries, &dir);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].reason, MissingAssetReason::FileMissing);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_assets_reports_dependency_missing() {
        let dir = temp_game_dir("dependency_missing");
        place_bundle(&dir, BUNDLE_HASH);
        let entries = [
            entry("stage/bundle", BUNDLE_HASH, 1, Some("[\"stage/dep\"]")),
            entry("stage/other", "123456", 1, None),
        ];
        let missing = missing_assets(&manifest(&["stage/bundle"]), &entries, &dir);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].name, "stage/dep");
        assert_eq!(missing[0].reason, MissingAssetReason::DependencyMissing);
        assert_eq!(missing[0].dependency_of.as_deref(), Some("stage/bundle"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn preflight_resolves_live_cutt_stage_prop_and_shader_transitive_chain() {
        let dir = temp_game_dir("live_transitive_ok");
        let hashes = [
            ("cutt/cutt_son1195/cutt_son1195", "aa11"),
            ("cutt/cutt_son1195/data", "bb22"),
            (
                "3d/env/live/live10155/pfb_env_live10155_controller000",
                "cc33",
            ),
            ("3d/env/live/common/pfb_env_live_common", "dd44"),
            ("sourceresources/3d/_setting/gallopdefault", "ee55"),
            (
                "3d/chara/toonprop/toon_prop1143_00/pfb_toon_prop1143_00",
                "ff66",
            ),
            (
                "sourceresources/3d/chara/toonprop/toon_prop1143_00/materials/mtl_toon_prop1143_00",
                "ab77",
            ),
            ("3d/chara/common/textures/tex_chr_env000", "cd88"),
            ("shader", "ef99"),
        ];
        for (_, h) in &hashes {
            place_bundle(&dir, h);
        }

        let entries = [
            entry(
                "cutt/cutt_son1195/cutt_son1195",
                "aa11",
                1,
                Some("cutt/cutt_son1195/data"),
            ),
            entry("cutt/cutt_son1195/data", "bb22", 1, None),
            entry(
                "3d/env/live/live10155/pfb_env_live10155_controller000",
                "cc33",
                1,
                Some(
                    "3d/env/live/common/pfb_env_live_common;shader;sourceresources/3d/_setting/gallopdefault",
                ),
            ),
            entry("3d/env/live/common/pfb_env_live_common", "dd44", 1, None),
            entry("sourceresources/3d/_setting/gallopdefault", "ee55", 1, None),
            entry(
                "3d/chara/toonprop/toon_prop1143_00/pfb_toon_prop1143_00",
                "ff66",
                1,
                Some(
                    "sourceresources/3d/chara/toonprop/toon_prop1143_00/materials/mtl_toon_prop1143_00",
                ),
            ),
            entry(
                "sourceresources/3d/chara/toonprop/toon_prop1143_00/materials/mtl_toon_prop1143_00",
                "ab77",
                1,
                Some("3d/chara/common/textures/tex_chr_env000;shader"),
            ),
            entry("3d/chara/common/textures/tex_chr_env000", "cd88", 1, None),
            entry("shader", "ef99", 1, None),
        ];

        let m = manifest(&[
            "cutt/cutt_son1195/cutt_son1195",
            "3d/env/live/live10155/pfb_env_live10155_controller000",
            "3d/chara/toonprop/toon_prop1143_00/pfb_toon_prop1143_00",
        ]);
        let missing = missing_assets(&m, &entries, &dir);
        assert!(
            missing.is_empty(),
            "expected no missing assets, got {missing:?}"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn preflight_detects_missing_transitive_shader_or_undownloaded_dep() {
        let dir = temp_game_dir("live_transitive_missing");
        place_bundle(&dir, "aa11");
        place_bundle(&dir, "bb22");

        // `shader` is missing from the catalog while `mtl` is present on disk.
        let entries_missing_shader = [
            entry(
                "3d/chara/toonprop/toon_prop_x/pfb_toon_prop_x",
                "aa11",
                1,
                Some("sourceresources/3d/chara/toonprop/toon_prop_x/materials/mtl_x"),
            ),
            entry(
                "sourceresources/3d/chara/toonprop/toon_prop_x/materials/mtl_x",
                "bb22",
                1,
                Some("shader; 12345"),
            ),
        ];
        let m = manifest(&["3d/chara/toonprop/toon_prop_x/pfb_toon_prop_x"]);
        let missing = missing_assets(&m, &entries_missing_shader, &dir);
        assert_eq!(
            missing.len(),
            1,
            "numeric token must be ignored, shader reported"
        );
        assert_eq!(missing[0].name, "shader");
        assert_eq!(missing[0].reason, MissingAssetReason::DependencyMissing);
        assert_eq!(
            missing[0].dependency_of.as_deref(),
            Some("sourceresources/3d/chara/toonprop/toon_prop_x/materials/mtl_x")
        );

        // `shader` exists in catalog with state=0 and no file on disk -> still DependencyMissing.
        let entries_undownloaded_shader = [
            entries_missing_shader[0].clone(),
            entries_missing_shader[1].clone(),
            entry("shader", "cc33", 0, None),
        ];
        let missing2 = missing_assets(&m, &entries_undownloaded_shader, &dir);
        assert_eq!(missing2.len(), 1);
        assert_eq!(missing2[0].name, "shader");
        assert_eq!(missing2[0].reason, MissingAssetReason::DependencyMissing);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parse_dependencies_handles_semicolons_commas_json_and_numeric_ids() {
        assert_eq!(
            parse_dependencies(Some("3d/chara/common/textures/tex_chr_env000;shader")),
            vec![
                "3d/chara/common/textures/tex_chr_env000".to_string(),
                "shader".to_string(),
            ]
        );
        assert_eq!(
            parse_dependencies(Some(" \"cutt/a\" , shader , 999 ")),
            vec!["cutt/a".to_string(), "shader".to_string()]
        );
        assert_eq!(
            parse_dependencies(Some(r#"["3d/a", "shader", "42"]"#)),
            vec!["3d/a".to_string(), "shader".to_string()]
        );
        assert!(parse_dependencies(Some("123;456")).is_empty());
    }

    /// Read-only verification against a locally installed JP `meta` database.
    /// Run explicitly via: `cargo test --manifest-path app/Cargo.toml --locked gamelive::manifest::tests::real_jp_meta_live_preflight_has_zero_missing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_jp_meta_live_preflight_has_zero_missing() {
        let installs = crate::gameaudio::gamedir::detect_installations();
        let jp = installs
            .into_iter()
            .find(|i| i.region == crate::gameaudio::GameRegion::Jp && i.is_valid())
            .expect("JP installation not detected on this machine");
        let meta_path = jp.path.join("meta");
        let entries = crate::gameaudio::meta::load_manifest(
            &meta_path,
            None,
            Some(crate::gameaudio::MANIFEST_SQL_FILTER),
        )
        .expect("load filtered JP meta");

        // Verify all 3 #1195-related assets are in the filtered catalog and pass preflight.
        let target_assets = [
            "cutt/cutt_son1195/cutt_son1195",
            "3d/env/live/live10155/pfb_env_live10155_controller000",
            "sourceresources/3d/chara/toonprop/toon_prop1143_00/materials/mtl_toon_prop1143_00",
        ];
        let missing_1195 = missing_assets(&manifest(&target_assets), &entries, &jp.path);
        assert!(
            missing_1195.is_empty(),
            "expected 0 missing for #1195 assets, got: {missing_1195:?}"
        );

        // Verify transitive closure across ALL downloaded Live CUTT/stage/toonprop entries.
        let all_downloaded_live: Vec<String> = entries
            .iter()
            .filter(|e| {
                e.state == 1
                    && (e.name.starts_with("cutt/cutt_son")
                        || e.name.starts_with("3d/env/live/")
                        || e.name.starts_with("3d/chara/toonprop/"))
            })
            .map(|e| e.name.clone())
            .collect();
        assert!(!all_downloaded_live.is_empty());
        let m_all = LiveManifest {
            manifest_version: MANIFEST_VERSION,
            session_id: "jp-audit".to_string(),
            music_id: 0,
            cutt_name: String::new(),
            stage_env_id: 0,
            member_count: 0,
            props: Vec::new(),
            effect_tracks: Vec::new(),
            assets: all_downloaded_live,
        };
        let missing_all = missing_assets(&m_all, &entries, &jp.path);
        assert!(
            missing_all.is_empty(),
            "expected 0 missing across downloaded JP live assets, got {} items: {:?}",
            missing_all.len(),
            &missing_all[..missing_all.len().min(10)]
        );
    }
}
