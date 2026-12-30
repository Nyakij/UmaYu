//! Optional uma.moe integration: versioned gzipped resources cached for 24 hours under
//! `%APPDATA%\UmaYu\cache\umamoe`, plus authenticated API calls with a DPAPI-vaulted key.
//!
//! All network work runs on caller-owned background threads; this module never blocks the UI.

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::ai_security::{
    self, AuthKind, KeySource, ProviderHost, Request, SealedSecret, SecretString,
    WinHttpCancelHandle,
};
use crate::uma_profile::{portrait_url_allowed, valid_portrait_filename};

const MANIFEST_PATH: &str = "/resources/en/manifest.json";
const DEFAULT_CHARACTER_PATH: &str = "/resources/en/character.json.gz";
const DEFAULT_AFFINITY_PATH: &str = "/resources/en/affinity.json.gz";
const DEFAULT_FACTORS_PATH: &str = "/resources/en/factors.json.gz";
/// API routes queried only when the user stores/verifies an uma.moe API key.
const API_KEY_CHECK_PATH: &str = "/api/v3/count?search_type=inheritance&limit=1";
const API_SEARCH_PATH: &str = "/api/v3/search";
const API_SEARCH_LIMIT: u32 = 40;
/// The site's inheritance browser, linked when uma.moe returns no trainer to borrow.
pub(crate) const INHERITANCE_URL: &str = "https://uma.moe/inheritance";
const CACHE_TTL_SECS: u64 = 24 * 60 * 60;
const MAX_GZIP_BYTES: usize = 16 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;

pub(crate) const CACHE_DIR_NAME: &str = "umamoe";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UmaMoeCharacter {
    pub chara_id: u32,
    pub name: String,
    pub bio: Option<String>,
    pub catchphrase: Option<String>,
    pub birthday: Option<String>,
    pub height_cm: Option<u16>,
    pub weight: Option<String>,
    pub image_url: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct UmaMoeSnapshot {
    pub characters: HashMap<u32, UmaMoeCharacter>,
    pub affinity: HashMap<(u32, u32), i32>,
    pub factors: HashMap<u32, Vec<String>>,
    pub fetched_at: u64,
    pub version: String,
}

impl UmaMoeSnapshot {
    pub fn affinity(&self, a: u32, b: u32) -> Option<i32> {
        if a == b {
            return Some(0);
        }
        let key = if a < b { (a, b) } else { (b, a) };
        self.affinity.get(&key).copied()
    }

    pub fn character_for(&self, uma_id: u32, chara_id: u32) -> Option<&UmaMoeCharacter> {
        self.characters
            .get(&chara_id)
            .or_else(|| self.characters.get(&uma_id))
    }
}

/// Where a borrowable trainer's User ID came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BorrowSource {
    #[default]
    UmaMoe,
    SavedParents,
}

/// A trainer who owns a searched parent, so the user can follow her and borrow it.
#[derive(Clone, Debug, Default)]
pub(crate) struct BorrowableTrainer {
    pub account_id: String,
    pub trainer_name: String,
    pub follower_num: Option<i32>,
    pub main_parent_id: u32,
    pub white_count: u32,
    pub win_count: u32,
    pub affinity_score: Option<i32>,
    pub source: BorrowSource,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct UmaMoeParentCandidate {
    pub uma_id: u32,
    pub score: i32,
    pub note: String,
    pub account_id: Option<String>,
    pub trainer_name: Option<String>,
    pub follower_num: Option<i32>,
    pub white_count: u32,
    pub win_count: u32,
}

impl UmaMoeParentCandidate {
    /// The trainer behind this candidate, when uma.moe returned a User ID for her.
    pub(crate) fn trainer(&self) -> Option<BorrowableTrainer> {
        Some(BorrowableTrainer {
            account_id: self.account_id.clone()?,
            trainer_name: self.trainer_name.clone().unwrap_or_default(),
            follower_num: self.follower_num,
            main_parent_id: self.uma_id,
            white_count: self.white_count,
            win_count: self.win_count,
            affinity_score: (self.score != 0).then_some(self.score),
            source: BorrowSource::UmaMoe,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct UmaMoeCacheInfo {
    pub files: usize,
    pub bytes: u64,
    pub fetched_at: Option<u64>,
}

pub(crate) fn cache_dir() -> Option<PathBuf> {
    crate::settings::path()
        .and_then(|p| p.parent().map(|d| d.join("cache").join(CACHE_DIR_NAME)))
}

pub(crate) fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Decompresses one gzipped resource with a hard size cap.
pub(crate) fn gunzip_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() < 2 || bytes[0] != 0x1f || bytes[1] != 0x8b {
        return Ok(bytes.to_vec());
    }
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut limited = decoder.take(MAX_DECOMPRESSED_BYTES as u64 + 1);
    let mut out = Vec::new();
    limited
        .read_to_end(&mut out)
        .map_err(|e| format!("gzip decode failed: {e}"))?;
    if out.len() > MAX_DECOMPRESSED_BYTES {
        return Err("resource exceeded the decompressed size cap".to_string());
    }
    Ok(out)
}

/// Decodes a `.json.gz` (or plain `.json`) resource into a JSON value.
pub(crate) fn decode_json_resource(bytes: &[u8]) -> Result<Value, String> {
    let decoded = gunzip_bytes(bytes)?;
    serde_json::from_slice(&decoded).map_err(|e| format!("resource JSON decode failed: {e}"))
}

fn parse_id_text(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<u32>().ok().filter(|v| *v > 0)
}

fn value_as_u32(value: &Value) -> Option<u32> {
    match value {
        Value::Number(n) => n.as_u64().and_then(|v| u32::try_from(v).ok()).filter(|v| *v > 0),
        Value::String(s) => parse_id_text(s),
        _ => None,
    }
}

fn value_as_i32(value: &Value) -> Option<i32> {
    match value {
        Value::Number(n) => n
            .as_i64()
            .and_then(|v| i32::try_from(v).ok())
            .or_else(|| n.as_f64().map(|v| v.round() as i32)),
        Value::String(s) => s.trim().parse::<i32>().ok(),
        _ => None,
    }
}

fn value_as_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn first_field_text(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = map.get(*key).and_then(value_as_text) {
            return Some(value);
        }
    }
    None
}

fn first_field_u32(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u32> {
    for key in keys {
        if let Some(value) = map.get(*key).and_then(value_as_u32) {
            return Some(value);
        }
    }
    None
}

fn first_field_i32(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<i32> {
    for key in keys {
        if let Some(value) = map.get(*key).and_then(value_as_i32) {
            return Some(value);
        }
    }
    None
}

fn text_field_with_u32_suffix(map: &serde_json::Map<String, Value>, key: &str) -> Option<u32> {
    map.get(key).and_then(value_as_u32).filter(|v| *v > 0)
}

fn parse_character_record(
    id_hint: Option<u32>,
    map: &serde_json::Map<String, Value>,
) -> Option<UmaMoeCharacter> {
    let chara_id = first_field_u32(
        map,
        &[
            "chara_id",
            "character_id",
            "id",
            "uma_id",
            "outfit_id",
        ],
    )
    .or(id_hint)?;
    let name = first_field_text(
        map,
        &[
            "name_en",
            "english_name",
            "en_name",
            "display_name",
            "name",
            "title",
        ],
    )
    .unwrap_or_default();
    let mut bio: Option<String> = None;
    for key in [
        "bio",
        "profile",
        "introduction",
        "self_introduction",
        "description",
        "story",
        "lore",
    ] {
        if let Some(text) = map.get(key).and_then(value_as_text)
            && text.chars().count() > 60
        {
            if bio.as_ref().is_none_or(|old| text.chars().count() > old.chars().count()) {
                bio = Some(text);
            }
        } else if let Some(text) = map.get(key).and_then(value_as_text) && bio.is_none() {
            bio = Some(text);
        }
    }
    let catchphrase = first_field_text(
        map,
        &["catchphrase", "catch_phrase", "quote", "motto", "tagline"],
    );
    let birthday = first_field_text(map, &["birthday", "birth_date"]).or_else(|| {
        let month = text_field_with_u32_suffix(map, "birth_month")?;
        let day = text_field_with_u32_suffix(map, "birth_day")?;
        Some(format!("{month:02}/{day:02}"))
    });
    let height_cm = map
        .get("height_cm")
        .or_else(|| map.get("height"))
        .and_then(|v| {
            value_as_u32(v)
                .or_else(|| value_as_text(v).and_then(|s| s.chars().filter(|c| c.is_ascii_digit()).collect::<String>().parse().ok()))
        })
        .and_then(|h| u16::try_from(h).ok());
    let weight = first_field_text(map, &["weight", "weight_kg", "body_weight"]);
    let image_url = first_field_text(
        map,
        &[
            "image_url",
            "portrait_url",
            "portrait",
            "image",
            "icon_url",
            "icon",
        ],
    )
    .filter(|url| portrait_url_allowed(url) || valid_portrait_filename(url));
    if name.is_empty()
        && bio.is_none()
        && catchphrase.is_none()
        && birthday.is_none()
        && height_cm.is_none()
        && weight.is_none()
        && image_url.is_none()
    {
        return None;
    }
    Some(UmaMoeCharacter {
        chara_id,
        name,
        bio,
        catchphrase,
        birthday,
        height_cm,
        weight,
        image_url,
    })
}

fn collect_characters(value: &Value, out: &mut HashMap<u32, UmaMoeCharacter>) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_characters(item, out);
            }
        }
        Value::Object(map) => {
            if let Some(record) = parse_character_record(None, map) {
                merge_character(out, record);
                return;
            }
            for (key, child) in map {
                let id_hint = parse_id_text(key);
                if let (Some(id), Value::Object(child_map)) = (id_hint, child)
                    && let Some(record) = parse_character_record(Some(id), child_map)
                {
                    merge_character(out, record);
                    continue;
                }
                collect_characters(child, out);
            }
        }
        _ => {}
    }
}

fn merge_character(out: &mut HashMap<u32, UmaMoeCharacter>, record: UmaMoeCharacter) {
    let entry = out.entry(record.chara_id).or_default();
    entry.chara_id = record.chara_id;
    if !record.name.is_empty() {
        entry.name = record.name;
    }
    if record.bio.is_some() {
        entry.bio = record.bio;
    }
    if record.catchphrase.is_some() {
        entry.catchphrase = record.catchphrase;
    }
    if record.birthday.is_some() {
        entry.birthday = record.birthday;
    }
    if record.height_cm.is_some() {
        entry.height_cm = record.height_cm;
    }
    if record.weight.is_some() {
        entry.weight = record.weight;
    }
    if record.image_url.is_some() {
        entry.image_url = record.image_url;
    }
}

/// Parses `character.json` into a map keyed by character id, accepting arrays, keyed objects
/// and wrapper objects (`{"characters": [...]}`).
pub(crate) fn parse_characters(value: &Value) -> HashMap<u32, UmaMoeCharacter> {
    let mut out = HashMap::new();
    collect_characters(value, &mut out);
    out
}

const ID_KEYS: &[&str] = &[
    "chara_id1",
    "chara_id2",
    "character_id1",
    "character_id2",
    "uma_id1",
    "uma_id2",
    "from_id",
    "to_id",
    "from",
    "to",
    "source_id",
    "target_id",
    "a",
    "b",
    "base_id",
    "partner_id",
    "other_id",
    "parent_id",
    "trainee_id",
    "chara_id",
    "character_id",
    "uma_id",
    "id",
];

const SCORE_KEYS: &[&str] = &[
    "score",
    "affinity",
    "value",
    "points",
    "point",
    "rank",
    "compat",
    "compatibility",
];

fn score_from_value(value: &Value) -> Option<i32> {
    match value {
        Value::Number(_) => value_as_i32(value),
        Value::String(_) => value_as_i32(value),
        Value::Object(map) => first_field_i32(map, SCORE_KEYS),
        _ => None,
    }
}

fn parse_pair_record(map: &serde_json::Map<String, Value>) -> Option<(u32, u32, i32)> {
    let mut ids: Vec<u32> = Vec::new();
    for key in ID_KEYS {
        for (actual_key, value) in map {
            if actual_key.eq_ignore_ascii_case(key)
                && let Some(id) = value_as_u32(value)
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        }
    }
    if ids.len() < 2 {
        return None;
    }
    let score = first_field_i32(map, SCORE_KEYS).unwrap_or(1);
    let (a, b) = (ids[0], ids[1]);
    (a != b).then_some((a, b, score))
}

fn add_affinity(out: &mut HashMap<(u32, u32), i32>, a: u32, b: u32, score: i32) {
    if a == 0 || b == 0 || a == b {
        return;
    }
    let key = if a < b { (a, b) } else { (b, a) };
    out.insert(key, score);
}

fn collect_affinity(
    value: &Value,
    context: Option<u32>,
    out: &mut HashMap<(u32, u32), i32>,
) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_affinity(item, context, out);
            }
        }
        Value::Object(map) => {
            if let Some((a, b, score)) = parse_pair_record(map) {
                add_affinity(out, a, b, score);
                return;
            }
            if let Some(a) = context {
                let mut matched = false;
                for (key, child) in map {
                    if let Some(b) = parse_id_text(key)
                        && let Some(score) = score_from_value(child)
                    {
                        add_affinity(out, a, b, score);
                        matched = true;
                    }
                }
                if matched {
                    return;
                }
            }
            for (key, child) in map {
                let next = parse_id_text(key).or(context);
                collect_affinity(child, next, out);
            }
        }
        _ => {}
    }
}

/// A trainer's in-game User ID: 9 to 12 digits, the length the game itself uses.
pub(crate) fn trainer_id_from_text(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_digit())
        .find(|token| (9..=12).contains(&token.len()))
        .map(str::to_string)
}

fn trainer_id_text(value: &Value) -> Option<String> {
    trainer_id_from_text(&value_as_text(value)?)
}

/// The live `affinity.json` shape: `chars` plus an `aff2` score matrix with `aff2[i * n + j]`
/// the score between `chars[i]` and `chars[j]`.
fn parse_affinity_matrix(value: &Value) -> Option<HashMap<(u32, u32), i32>> {
    let ids: Vec<u32> = value
        .get("chars")?
        .as_array()?
        .iter()
        .map(value_as_u32)
        .collect::<Option<Vec<_>>>()?;
    let n = ids.len();
    if n < 2 {
        return None;
    }
    let scores: Vec<i32> = value
        .get("aff2")?
        .as_array()?
        .iter()
        .map(value_as_i32)
        .collect::<Option<Vec<_>>>()?;
    if scores.len() < n * n {
        return None;
    }
    let mut out = HashMap::with_capacity(n * (n - 1) / 2);
    for i in 0..n {
        for j in (i + 1)..n {
            add_affinity(&mut out, ids[i], ids[j], scores[i * n + j]);
        }
    }
    Some(out)
}

/// Parses `affinity.json` into unordered character pairs and numeric scores.
pub(crate) fn parse_affinity(value: &Value) -> HashMap<(u32, u32), i32> {
    if let Some(matrix) = parse_affinity_matrix(value) {
        return matrix;
    }
    let mut out = HashMap::new();
    collect_affinity(value, None, &mut out);
    out
}

fn collect_factors(
    value: &Value,
    label: Option<&str>,
    out: &mut HashMap<u32, Vec<String>>,
) {
    match value {
        Value::Array(items) => {
            for item in items {
                collect_factors(item, label, out);
            }
        }
        Value::String(text) => {
            if let Some(id_text) = label
                && !text.trim().is_empty()
                && let Some(id) = parse_id_text(id_text)
            {
                let list = out.entry(id).or_default();
                let name = text.trim().to_string();
                if !list.contains(&name) {
                    list.push(name);
                }
            }
        }
        Value::Object(map) => {
            if let Some(id) = first_field_u32(map, &["chara_id", "id", "character_id"]) {
                let names: Vec<String> = ["name", "factor", "label", "description", "title"]
                    .iter()
                    .filter_map(|k| map.get(*k).and_then(value_as_text))
                    .collect();
                if !names.is_empty() {
                    let entry = out.entry(id).or_default();
                    for name in names {
                        if !entry.contains(&name) {
                            entry.push(name);
                        }
                    }
                    return;
                }
            }
            for (key, child) in map {
                collect_factors(child, Some(key.as_str()), out);
            }
        }
        _ => {}
    }
}

/// Parses `factors.json` into per-character factor names when the resource exposes them.
pub(crate) fn parse_factors(value: &Value) -> HashMap<u32, Vec<String>> {
    let mut out = HashMap::new();
    collect_factors(value, None, &mut out);
    out
}

fn normalise_resource_path(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if let Some(path) = trimmed.strip_prefix("https://uma.moe") {
        if path.starts_with('/') {
            return path.to_string();
        }
    }
    if trimmed.starts_with('/') {
        return trimmed.to_string();
    }
    if trimmed.starts_with("resources/") {
        return format!("/{trimmed}");
    }
    if trimmed.contains('/') || trimmed.ends_with(".json.gz") {
        return format!("/resources/en/{}", trimmed.trim_start_matches('/'));
    }
    fallback.to_string()
}

fn find_manifest_path(value: &Value, filename: &str, fallback: &str) -> Option<String> {
    match value {
        Value::String(text) => {
            if text.contains(filename) {
                Some(normalise_resource_path(text, fallback))
            } else {
                None
            }
        }
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_manifest_path(item, filename, fallback)),
        Value::Object(map) => {
            for (key, child) in map {
                if key.contains(filename) {
                    if let Some(text) = child.as_str().or_else(|| {
                        child
                            .get("path")
                            .or_else(|| child.get("url"))
                            .or_else(|| child.get("file"))
                            .and_then(Value::as_str)
                    }) {
                        return Some(normalise_resource_path(text, fallback));
                    }
                }
                if let Some(found) = find_manifest_path(child, filename, fallback) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn fetch_resource(cancel: &WinHttpCancelHandle, path: &str) -> Result<Value, String> {
    let request = Request {
        host: ProviderHost::UmaMoe,
        path: path.to_string(),
        body: None,
        auth: AuthKind::None,
        betas: Vec::new(),
        extra_headers: Vec::new(),
    };
    let (response, bytes) = ai_security::fetch_bytes(request, cancel, MAX_GZIP_BYTES)?;
    if !response.ok() {
        return Err(format!(
            "uma.moe answered HTTP {} for {}",
            response.status, path
        ));
    }
    decode_json_resource(&bytes)
}

fn read_cache_json(dir: &PathBuf, name: &str) -> Option<Value> {
    let bytes = std::fs::read(dir.join(name)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Loads whatever valid snapshot is on disk, regardless of age.
pub(crate) fn load_cached() -> Option<UmaMoeSnapshot> {
    let dir = cache_dir()?;
    let meta = read_cache_json(&dir, "meta.json")?;
    let fetched_at = meta.get("fetched_at").and_then(Value::as_u64).unwrap_or(0);
    let version = meta
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let characters = read_cache_json(&dir, "character.json")
        .map(|v| parse_characters(&v))
        .unwrap_or_default();
    let affinity = read_cache_json(&dir, "affinity.json")
        .map(|v| parse_affinity(&v))
        .unwrap_or_default();
    let factors = read_cache_json(&dir, "factors.json")
        .map(|v| parse_factors(&v))
        .unwrap_or_default();
    if fetched_at == 0 && characters.is_empty() && affinity.is_empty() {
        return None;
    }
    Some(UmaMoeSnapshot {
        characters,
        affinity,
        factors,
        fetched_at,
        version,
    })
}

fn load_cached_fresh() -> Option<UmaMoeSnapshot> {
    let snapshot = load_cached()?;
    let age = now_unix().saturating_sub(snapshot.fetched_at);
    (age <= CACHE_TTL_SECS).then_some(snapshot)
}

fn write_cache_json(dir: &PathBuf, name: &str, value: &Value) -> Result<(), String> {
    let bytes = serde_json::to_vec(value).map_err(|e| format!("cache JSON failed: {e}"))?;
    crate::settings::write_atomic_bytes(&dir.join(name), &bytes)
}

fn save_cached(
    manifest: &Value,
    characters: &Value,
    affinity: &Value,
    factors: &Value,
    fetched_at: u64,
) -> Result<(), String> {
    let dir = cache_dir().ok_or_else(|| "no %APPDATA% folder".to_string())?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    write_cache_json(&dir, "manifest.json", manifest)?;
    write_cache_json(&dir, "character.json", characters)?;
    write_cache_json(&dir, "affinity.json", affinity)?;
    write_cache_json(&dir, "factors.json", factors)?;
    let version = manifest
        .get("version")
        .or_else(|| manifest.get("resources_version"))
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .unwrap_or_default();
    let meta = serde_json::json!({"fetched_at": fetched_at, "version": version});
    write_cache_json(&dir, "meta.json", &meta)
}

/// Runs a blocking sync: fetches the versioned manifest, decompresses `character`, `affinity`
/// and `factors`, updates both files and the parsed snapshot cache. A fresh cache is reused
/// unless `force` is true.
pub(crate) fn sync_blocking(force: bool) -> Result<UmaMoeSnapshot, String> {
    if !force && let Some(fresh) = load_cached_fresh() {
        return Ok(fresh);
    }
    let cancel = WinHttpCancelHandle::default();
    let request = Request {
        host: ProviderHost::UmaMoe,
        path: MANIFEST_PATH.to_string(),
        body: None,
        auth: AuthKind::None,
        betas: Vec::new(),
        extra_headers: Vec::new(),
    };
    let (response, body) = ai_security::fetch(request, &cancel)?;
    if !response.ok() {
        return Err(format!(
            "uma.moe manifest answered HTTP {}",
            response.status
        ));
    }
    let manifest: Value = serde_json::from_str(&body)
        .map_err(|e| format!("uma.moe manifest is not valid JSON: {e}"))?;
    let character_path = find_manifest_path(&manifest, "character.json.gz", DEFAULT_CHARACTER_PATH)
        .unwrap_or_else(|| DEFAULT_CHARACTER_PATH.to_string());
    let affinity_path = find_manifest_path(&manifest, "affinity.json.gz", DEFAULT_AFFINITY_PATH)
        .unwrap_or_else(|| DEFAULT_AFFINITY_PATH.to_string());
    let factors_path = find_manifest_path(&manifest, "factors.json.gz", DEFAULT_FACTORS_PATH)
        .unwrap_or_else(|| DEFAULT_FACTORS_PATH.to_string());

    let character_value = fetch_resource(&cancel, &character_path)?;
    let affinity_value = fetch_resource(&cancel, &affinity_path)?;
    let factors_value = fetch_resource(&cancel, &factors_path).unwrap_or(Value::Null);
    let fetched_at = now_unix();
    let version = manifest
        .get("version")
        .or_else(|| manifest.get("resources_version"))
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .unwrap_or_default();
    let snapshot = UmaMoeSnapshot {
        characters: parse_characters(&character_value),
        affinity: parse_affinity(&affinity_value),
        factors: parse_factors(&factors_value),
        fetched_at,
        version,
    };
    if let Err(e) = save_cached(
        &manifest,
        &character_value,
        &affinity_value,
        &factors_value,
        fetched_at,
    ) {
        // The in-memory snapshot is still useful for this session; surface the cache write
        // failure only when nothing was parsed at all.
        if snapshot.characters.is_empty() && snapshot.affinity.is_empty() {
            return Err(e);
        }
    }
    Ok(snapshot)
}

/// Parses one `SearchResponse.items` record into its parent candidate and borrowable trainer.
fn parse_search_item(item: &Value) -> Option<(UmaMoeParentCandidate, Option<BorrowableTrainer>)> {
    let inheritance = item.get("inheritance")?.as_object()?;
    let parent_id = inheritance.get("main_parent_id").and_then(value_as_u32)?;
    let account_id = item.get("account_id").and_then(trainer_id_text);
    let trainer_name = item.get("trainer_name").and_then(value_as_text);
    let follower_num = item.get("follower_num").and_then(value_as_i32);
    let white_count = inheritance
        .get("white_count")
        .and_then(value_as_i32)
        .unwrap_or(0)
        .max(0) as u32;
    let win_count = inheritance
        .get("win_count")
        .and_then(value_as_i32)
        .unwrap_or(0)
        .max(0) as u32;
    let score = inheritance
        .get("affinity_score")
        .and_then(value_as_i32)
        .unwrap_or(0);
    let candidate = UmaMoeParentCandidate {
        uma_id: parent_id,
        score,
        note: String::new(),
        account_id: account_id.clone(),
        trainer_name: trainer_name.clone(),
        follower_num,
        white_count,
        win_count,
    };
    let trainer = account_id.map(|account_id| BorrowableTrainer {
        account_id,
        trainer_name: trainer_name.unwrap_or_default(),
        follower_num,
        main_parent_id: parent_id,
        white_count,
        win_count,
        affinity_score: (score != 0).then_some(score),
        source: BorrowSource::UmaMoe,
    });
    Some((candidate, trainer))
}

/// Parses a `SearchResponse` into parent candidates, keeping the best score per parent id.
pub(crate) fn parse_parent_candidates(value: &Value) -> Vec<UmaMoeParentCandidate> {
    let mut out: Vec<UmaMoeParentCandidate> = Vec::new();
    let items = value.get("items").and_then(Value::as_array);
    for (candidate, _) in items.into_iter().flatten().filter_map(parse_search_item) {
        match out.iter_mut().find(|c| c.uma_id == candidate.uma_id) {
            Some(existing) if candidate.score > existing.score => *existing = candidate,
            Some(_) => {}
            None => out.push(candidate),
        }
    }
    out.sort_by(|a, b| b.score.cmp(&a.score).then(a.uma_id.cmp(&b.uma_id)));
    out
}

/// Parses a `SearchResponse` into the trainers who own the searched parents, one per User ID.
pub(crate) fn parse_search_trainers(value: &Value) -> Vec<BorrowableTrainer> {
    let mut out: Vec<BorrowableTrainer> = Vec::new();
    let items = value.get("items").and_then(Value::as_array);
    for trainer in items
        .into_iter()
        .flatten()
        .filter_map(parse_search_item)
        .filter_map(|(_, trainer)| trainer)
    {
        if out.iter().any(|t| t.account_id == trainer.account_id) {
            continue;
        }
        out.push(trainer);
    }
    out
}

fn search_query(trainee_chara_id: u32, extra_filters: &str) -> String {
    let mut path = format!(
        "{API_SEARCH_PATH}?search_type=inheritance&max_follower_num=999&sort_by=white_count&sort_order=desc&limit={API_SEARCH_LIMIT}&page=0"
    );
    if trainee_chara_id != 0 {
        path.push_str(&format!("&player_chara_id={trainee_chara_id}"));
    }
    if !extra_filters.is_empty() {
        path.push('&');
        path.push_str(extra_filters);
    }
    path
}

/// Runs one authenticated v3 search and returns the decoded JSON body.
fn search_json(key: &SecretString, path: &str) -> Result<Value, String> {
    let cancel = WinHttpCancelHandle::default();
    let request = Request {
        host: ProviderHost::UmaMoe,
        path: path.to_string(),
        body: None,
        auth: AuthKind::UmaMoeApiKey(key.clone()),
        betas: Vec::new(),
        extra_headers: Vec::new(),
    };
    let (response, body) = ai_security::fetch(request, &cancel)?;
    match response.status {
        429 => Err(t!("uma.moe rate limit reached (429); try again later.").to_string()),
        401 | 403 => Err(t!("uma.moe rejected the API key.").to_string()),
        status if !(200..300).contains(&status) => {
            Err(tf!("uma.moe API answered HTTP {}", status))
        }
        _ => serde_json::from_str(&body)
            .map_err(|e| tf!("uma.moe API returned invalid JSON: {}", e)),
    }
}

/// Asks uma.moe's v3 search for parent candidates of one trainee. Without a key, or on any
/// network/rate-limit failure, returns an error the caller can show or ignore.
pub(crate) fn fetch_parent_candidates(
    key: &SecretString,
    trainee_chara_id: u32,
) -> Result<Vec<UmaMoeParentCandidate>, String> {
    let value = search_json(key, &search_query(trainee_chara_id, ""))?;
    Ok(parse_parent_candidates(&value))
}

/// Searches the trainers who own one of `parent_ids`, newest white sparks first.
fn search_borrowable(
    key: &SecretString,
    trainee_chara_id: u32,
    parent_ids: &[u32],
) -> Result<Vec<BorrowableTrainer>, String> {
    let joined = parent_ids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let filters = format!("main_parent_id={joined}");
    let mut trainers =
        parse_search_trainers(&search_json(key, &search_query(trainee_chara_id, &filters))?);
    if trainers.is_empty() {
        // The spec leaves the array encoding implicit, so retry with one key per id.
        let repeated = parent_ids
            .iter()
            .map(|id| format!("main_parent_id={id}"))
            .collect::<Vec<_>>()
            .join("&");
        trainers =
            parse_search_trainers(&search_json(key, &search_query(trainee_chara_id, &repeated))?);
    }
    Ok(trainers)
}

/// Finds the trainers who own any of the given parents, so the user can follow them and borrow
/// one. `parent_uma_ids` is retried when the 4-digit character ids match nothing.
pub(crate) fn fetch_trainers_for_parents(
    key: &SecretString,
    trainee_chara_id: u32,
    parent_chara_ids: &[u32],
    parent_uma_ids: &[u32],
) -> Result<Vec<BorrowableTrainer>, String> {
    for ids in [parent_chara_ids, parent_uma_ids] {
        let ids: Vec<u32> = ids.iter().copied().filter(|id| *id != 0).collect();
        if ids.is_empty() {
            continue;
        }
        let trainers = search_borrowable(key, trainee_chara_id, &ids)?;
        if !trainers.is_empty() {
            return Ok(trainers);
        }
    }
    Ok(Vec::new())
}

/// Checks an uma.moe API key against the lightweight count endpoint.
pub(crate) fn verify_umamoe_key(key: &SecretString) -> Result<String, String> {
    let cancel = WinHttpCancelHandle::default();
    let request = Request {
        host: ProviderHost::UmaMoe,
        path: API_KEY_CHECK_PATH.to_string(),
        body: None,
        auth: AuthKind::UmaMoeApiKey(key.clone()),
        betas: Vec::new(),
        extra_headers: Vec::new(),
    };
    let (response, _body) = ai_security::fetch(request, &cancel)?;
    match response.status {
        200..=299 => Ok(t!("uma.moe API key verified.").to_string()),
        429 => Err(t!("uma.moe rate limit reached (429); try again later.").to_string()),
        401 | 403 => Err(t!("uma.moe rejected the API key.").to_string()),
        status => Err(tf!("uma.moe API answered HTTP {}", status)),
    }
}

pub(crate) fn cache_info() -> UmaMoeCacheInfo {
    let mut info = UmaMoeCacheInfo::default();
    let Some(dir) = cache_dir() else {
        return info;
    };
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
            {
                info.files += 1;
                info.bytes += meta.len();
            }
        }
    }
    if let Some(meta) = read_cache_json(&dir, "meta.json") {
        info.fetched_at = meta.get("fetched_at").and_then(Value::as_u64);
    }
    info
}

pub(crate) fn clear_cache() -> Result<(), String> {
    let Some(dir) = cache_dir() else {
        return Ok(());
    };
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Background load: returns a fresh-or-cached snapshot without touching the network when the
/// on-disk cache is still young; falls back to any cached snapshot when offline.
pub(crate) fn load_snapshot_async(ctx: &eframe::egui::Context) -> Receiver<Option<UmaMoeSnapshot>> {
    let (tx, rx) = mpsc::channel();
    let wake = ctx.clone();
    std::thread::spawn(move || {
        let snapshot = match sync_blocking(false) {
            Ok(s) => Some(s),
            Err(_) => load_cached(),
        };
        let _ = tx.send(snapshot);
        wake.request_repaint();
    });
    rx
}

/// Settings-state for the optional uma.moe key and background sync/verify jobs.
pub(crate) struct UmaMoeState {
    pub key_input: String,
    pub key_revealed: bool,
    pub key_revealed_until: Option<std::time::Instant>,
    pub saved_key: Option<SealedSecret>,
    pub key_source: KeySource,
    pub key_error: Option<String>,
    pub verify_rx: Option<Receiver<Result<String, String>>>,
    pub verify_note: Option<(String, bool)>,
    pub syncing: bool,
    pub cache_info: UmaMoeCacheInfo,
    pub snapshot: Option<UmaMoeSnapshot>,
}

impl Drop for UmaMoeState {
    fn drop(&mut self) {
        SecretString::zeroize_string(&mut self.key_input);
    }
}

impl Default for UmaMoeState {
    fn default() -> Self {
        let (saved_key, key_source, key_error) = if let Some(env_key) = ai_security::umamoe_env_key()
        {
            match SealedSecret::new(&env_key) {
                Ok(sealed) => (Some(sealed), KeySource::Environment, None),
                Err(e) => (None, KeySource::Environment, Some(e)),
            }
        } else {
            match ai_security::load_umamoe_key() {
                Ok(Some(key)) if !key.is_empty() => match SealedSecret::new(&key) {
                    Ok(sealed) => (Some(sealed), KeySource::Vault, None),
                    Err(e) => (None, KeySource::Vault, Some(e)),
                },
                Ok(_) => (None, KeySource::None, None),
                Err(e) => (None, KeySource::None, Some(e)),
            }
        };
        Self {
            key_input: String::new(),
            key_revealed: false,
            key_revealed_until: None,
            saved_key,
            key_source,
            key_error,
            verify_rx: None,
            verify_note: None,
            syncing: false,
            cache_info: cache_info(),
            snapshot: load_cached(),
        }
    }
}

impl UmaMoeState {
    /// Cheap shell state: no vault read and no cache hydration; the boot worker loads the real one.
    pub(crate) fn placeholder() -> Self {
        Self {
            key_input: String::new(),
            key_revealed: false,
            key_revealed_until: None,
            saved_key: None,
            key_source: KeySource::None,
            key_error: None,
            verify_rx: None,
            verify_note: None,
            syncing: false,
            cache_info: Default::default(),
            snapshot: None,
        }
    }

    /// Saves the typed key to the encrypted vault and clears the input buffer.
    pub fn save_key(&mut self) -> Result<(), String> {
        let key = ai_security::validate_umamoe_api_key(&self.key_input)
            .map_err(|p| p.to_string())?;
        ai_security::store_umamoe_key(&key)?;
        let sealed = SealedSecret::new(&key)?;
        SecretString::zeroize_string(&mut self.key_input);
        self.key_revealed = false;
        self.key_revealed_until = None;
        self.saved_key = Some(sealed);
        self.key_source = KeySource::Vault;
        self.key_error = None;
        Ok(())
    }

    pub fn clear_key(&mut self) -> Result<(), String> {
        ai_security::forget_umamoe_key()?;
        self.saved_key = None;
        self.key_source = KeySource::None;
        self.key_error = None;
        Ok(())
    }

    pub fn wipe_ram_key(&mut self) {
        SecretString::zeroize_string(&mut self.key_input);
        self.key_revealed = false;
        self.key_revealed_until = None;
        self.saved_key = None;
    }

    pub fn reload_from_vault(&mut self) {
        if let Some(env_key) = ai_security::umamoe_env_key() {
            self.saved_key = SealedSecret::new(&env_key).ok();
            self.key_source = KeySource::Environment;
            self.key_error = None;
            return;
        }
        match ai_security::load_umamoe_key() {
            Ok(Some(key)) if !key.is_empty() => {
                self.saved_key = SealedSecret::new(&key).ok();
                self.key_source = KeySource::Vault;
                self.key_error = None;
            }
            Ok(_) => {
                self.saved_key = None;
                self.key_source = KeySource::None;
                self.key_error = None;
            }
            Err(e) => {
                self.saved_key = None;
                self.key_source = KeySource::None;
                self.key_error = Some(e);
            }
        }
    }

    pub fn unsealed_key(&self) -> Option<SecretString> {
        self.saved_key.as_ref().and_then(|k| k.unseal().ok())
    }

    pub fn masked_hint(&self) -> Option<String> {
        self.saved_key.as_ref().map(|k| k.masked_hint())
    }

    pub fn key_source_label(&self) -> String {
        match self.key_source {
            KeySource::Vault => t!("🔐 Stored in encrypted vault.dat (DPAPI)").to_string(),
            KeySource::Environment => {
                tf!("🔒 From {} in the environment", ai_security::UMA_MOE_API_KEY_ENV)
            }
            KeySource::MigratedLegacy => t!("🔐 Moved to encrypted vault.dat (DPAPI)").to_string(),
            KeySource::None => t!("✖ No key set yet").to_string(),
        }
    }

    /// Starts `Verify & Sync` on a background thread and refreshes the cache statistics when done.
    pub fn start_verify_and_sync(&mut self, ctx: &eframe::egui::Context, force: bool) {
        if self.verify_rx.is_some() {
            return;
        }
        let key = self.unsealed_key();
        let (tx, rx) = mpsc::channel();
        let wake = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<String, String> {
                let snapshot = sync_blocking(force)?;
                let mut message = tf!(
                    "Synced {} characters and {} affinity pairs.",
                    snapshot.characters.len(),
                    snapshot.affinity.len()
                );
                if let Some(key) = &key {
                    let verified = verify_umamoe_key(key)?;
                    message += &format!(" {verified}");
                }
                Ok(message)
            })();
            let _ = tx.send(result);
            wake.request_repaint();
        });
        self.verify_rx = Some(rx);
        self.syncing = true;
        self.verify_note = None;
    }

    /// Polls the background verify/sync job once per frame; returns a toast-worthy result.
    pub fn poll(&mut self, ctx: &eframe::egui::Context) -> Option<(String, bool)> {
        let rx = self.verify_rx.as_ref()?;
        match rx.try_recv() {
            Ok(result) => {
                self.verify_rx = None;
                self.syncing = false;
                self.cache_info = cache_info();
                let outcome = match result {
                    Ok(message) => {
                        self.snapshot = load_cached();
                        self.verify_note = Some((message.clone(), true));
                        (message, true)
                    }
                    Err(error) => {
                        self.verify_note = Some((error.clone(), false));
                        (error, false)
                    }
                };
                Some(outcome)
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
                None
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.verify_rx = None;
                self.syncing = false;
                let message = t!("uma.moe worker stopped.").to_string();
                self.verify_note = Some((message.clone(), false));
                Some((message, false))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gzip_and_characters() {
        use std::io::Write;
        let json = serde_json::json!([
            {"chara_id": 1001, "name": "Special Week", "height": 165, "birth_month": 5, "birth_day": 2},
            {"id": 1002, "name_en": "Silence Suzuka", "bio": "A quiet runner.", "birth_date": "05/01"}
        ]);
        let mut encoder =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(json.to_string().as_bytes()).unwrap();
        let gz = encoder.finish().unwrap();
        let decoded = decode_json_resource(&gz).unwrap();
        let chars = parse_characters(&decoded);
        assert_eq!(chars[&1001].name, "Special Week");
        assert_eq!(chars[&1001].height_cm, Some(165));
        assert_eq!(chars[&1001].birthday.as_deref(), Some("05/02"));
        assert_eq!(chars[&1002].name, "Silence Suzuka");
        assert_eq!(chars[&1002].bio.as_deref(), Some("A quiet runner."));
        assert_eq!(chars[&1002].birthday.as_deref(), Some("05/01"));
    }

    #[test]
    fn parses_affinity_shapes_leniently() {
        let pair_form = serde_json::json!([
            {"chara_id": 1001, "partner_id": 1002, "score": 5},
            {"from_id": 1002, "to_id": 1003, "affinity": 3}
        ]);
        let parsed = parse_affinity(&pair_form);
        assert_eq!(parsed.get(&(1001, 1002)), Some(&5));
        assert_eq!(parsed.get(&(1002, 1003)), Some(&3));

        let nested = serde_json::json!({
            "1001": {"1004": 7, "1005": {"score": 2}}
        });
        let parsed = parse_affinity(&nested);
        assert_eq!(parsed.get(&(1001, 1004)), Some(&7));
        assert_eq!(parsed.get(&(1001, 1005)), Some(&2));
    }

    #[test]
    fn parses_the_live_affinity_matrix() {
        // aff2[i * n + j] holds the score between chars[i] and chars[j].
        let value = serde_json::json!({
            "chars": [1001, 1002, 1003],
            "aff2": [0, 27, 25, 27, 0, 11, 25, 11, 0],
            "aff3": [0, 0, 0, 0, 0, 0, 0, 0, 0],
        });
        let parsed = parse_affinity(&value);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed.get(&(1001, 1002)), Some(&27));
        assert_eq!(parsed.get(&(1001, 1003)), Some(&25));
        assert_eq!(parsed.get(&(1002, 1003)), Some(&11));
        assert!(!parsed.contains_key(&(1001, 1001)));
    }

    #[test]
    fn parses_search_items_into_candidates_and_trainers() {
        let value = serde_json::json!({
            "items": [
                {
                    "account_id": "123456789",
                    "trainer_name": "Alice",
                    "follower_num": 420,
                    "inheritance": {
                        "main_parent_id": 100101,
                        "white_count": 12,
                        "win_count": 18,
                        "affinity_score": 145
                    }
                },
                {
                    "account_id": "123456789",
                    "trainer_name": "Alice",
                    "inheritance": {"main_parent_id": 100101, "affinity_score": 90}
                },
                {
                    "account_id": "987654321",
                    "trainer_name": "Bob",
                    "inheritance": {"main_parent_id": 100101, "affinity_score": 150}
                }
            ]
        });
        let candidates = parse_parent_candidates(&value);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].uma_id, 100101);
        assert_eq!(candidates[0].score, 150);
        assert_eq!(candidates[0].account_id.as_deref(), Some("987654321"));

        let trainers = parse_search_trainers(&value);
        assert_eq!(trainers.len(), 2);
        assert_eq!(trainers[0].account_id, "123456789");
        assert_eq!(trainers[0].trainer_name, "Alice");
        assert_eq!(trainers[0].follower_num, Some(420));
        assert_eq!(trainers[0].white_count, 12);
        assert_eq!(trainers[0].win_count, 18);
        assert_eq!(trainers[0].affinity_score, Some(145));
        assert_eq!(trainers[0].source, BorrowSource::UmaMoe);
    }

    #[test]
    fn accepts_safe_relative_portrait_names_and_rejects_unsafe_ones() {
        let json = serde_json::json!([
            {"id": 106501, "name": "Daitaku Helios", "image": "chara_stand_106501.webp"},
            {"id": 106601, "name": "Twin Turbo", "image": "https://uma.guide/icon/uma/chr_icon_1066.webp"},
            {"id": 106701, "name": "Bad traversal", "image": "../secret.webp"},
            {"id": 106702, "name": "Bad slash", "image": "a/b.webp"},
            {"id": 106703, "name": "Bad host", "image": "https://evil.example/x.webp"},
            {"id": 106704, "name": "Bad extension", "image": "chara_stand_106704.html"},
        ]);
        let chars = parse_characters(&json);
        assert_eq!(
            chars[&106501].image_url.as_deref(),
            Some("chara_stand_106501.webp")
        );
        assert_eq!(
            chars[&106601].image_url.as_deref(),
            Some("https://uma.guide/icon/uma/chr_icon_1066.webp")
        );
        for id in [106701, 106702, 106703, 106704] {
            assert!(chars[&id].image_url.is_none(), "{id}");
        }
    }

    #[test]
    fn reads_trainer_ids_from_free_text() {
        assert_eq!(
            trainer_id_from_text("Oguri Cap — 123456789").as_deref(),
            Some("123456789")
        );
        assert_eq!(trainer_id_from_text("speed 3★"), None);
        assert_eq!(trainer_id_from_text("1234567"), None);
    }
}
