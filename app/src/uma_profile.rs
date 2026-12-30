//! Merges Umamusume profile information from the Global knowledge base, uma.moe's cached
//! `character.json` and the optional local `master.mdb` into one display-ready record.
//!
//! Also resolves, validates and caches Umamusume outfit avatars from the bundled assets,
//! the local game install and the public icon hosts, off the UI thread.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use crate::gameaudio::master::MasterUmaProfile;
use crate::gameaudio::meta::ManifestEntry;
use crate::knowledge::{Style, UmaInfo, grade_rank};
use crate::umamoe::UmaMoeCharacter;

const UMA_GUIDE_ICON_BASE: &str = "https://uma.guide/icon/uma";
const UMA_GUIDE_STAND_BASE: &str = "https://uma.guide/img/uma";
const UMA_MOE_ASSET_BASE: &str = "https://assets.uma.moe/en/art/umas";
const PORTRAIT_FILENAME_MAX: usize = 128;

/// At most this many avatar workers run at once.
pub(crate) const UMA_ART_MAX_WORKERS: usize = 4;
/// A failed avatar download stops retrying for the session after this many attempts.
pub(crate) const UMA_ART_MAX_ATTEMPTS: u8 = 3;
/// First retry delay after a failed avatar download; doubles on each retry.
pub(crate) const UMA_ART_RETRY_BASE: Duration = Duration::from_secs(30);

/// Unified profile fields for one Umamusume outfit, with provenance for the UI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UmaProfile {
    pub uma_id: u32,
    pub chara_id: u32,
    pub height_cm: Option<u16>,
    pub weight: Option<String>,
    pub birthday: Option<String>,
    pub measurements: Option<String>,
    pub color_main: Option<String>,
    pub color_sub: Option<String>,
    pub catchphrase: Option<String>,
    pub bio: Option<String>,
    pub sources: Vec<String>,
}

impl UmaProfile {
    /// A short, honest note shown for fields no offline source supplied.
    pub fn missing_label(&self) -> &'static str {
        "Unavailable offline — sync from uma.moe or configure a local game folder"
    }
}

fn non_empty(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Merge in priority order: `umas.json` optional fields, then cached uma.moe, then local
/// `master.mdb` for the fields only it carries (colors, measurements, profile text).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn merge_uma_profile(
    uma: &UmaInfo,
    master: Option<&MasterUmaProfile>,
    uma_moe: Option<&UmaMoeCharacter>,
) -> UmaProfile {
    merge_uma_profile_with_sources(uma, true, master.map(|m| ("master.mdb", m)), uma_moe)
}

/// Merge only the sources the user explicitly enabled, recording honest provenance labels in
/// [`UmaProfile::sources`]. When `include_global_db` is false, optional fields from `umas.json`
/// are skipped so disabled Global DB data never leaks into the profile.
pub(crate) fn merge_uma_profile_with_sources(
    uma: &UmaInfo,
    include_global_db: bool,
    master: Option<(&str, &MasterUmaProfile)>,
    uma_moe: Option<&UmaMoeCharacter>,
) -> UmaProfile {
    let mut sources = Vec::new();
    if include_global_db {
        sources.push("umas.json".to_string());
    }
    if uma_moe.is_some() {
        sources.push("uma.moe".to_string());
    }
    if let Some((label, _)) = master {
        sources.push(label.to_string());
    }
    let master_profile = master.map(|(_, profile)| profile);
    let height_cm = include_global_db
        .then_some(uma.height_cm)
        .flatten()
        .or_else(|| uma_moe.and_then(|c| c.height_cm))
        .or_else(|| master_profile.and_then(|m| m.height_cm));
    let weight = include_global_db
        .then(|| non_empty(&uma.weight))
        .flatten()
        .or_else(|| uma_moe.and_then(|c| non_empty(&c.weight)))
        .or_else(|| master_profile.and_then(|m| non_empty(&m.weight)));
    let birthday = include_global_db
        .then(|| non_empty(&uma.birthday))
        .flatten()
        .or_else(|| uma_moe.and_then(|c| non_empty(&c.birthday)))
        .or_else(|| master_profile.and_then(|m| non_empty(&m.birthday)));
    let catchphrase = uma_moe
        .and_then(|c| non_empty(&c.catchphrase))
        .or_else(|| master_profile.and_then(|m| non_empty(&m.catchphrase)));
    let bio = include_global_db
        .then(|| non_empty(&uma.bio))
        .flatten()
        .or_else(|| uma_moe.and_then(|c| non_empty(&c.bio)))
        .or_else(|| master_profile.and_then(|m| non_empty(&m.bio)));
    let measurements = master_profile.and_then(|m| non_empty(&m.measurements));
    let color_main = master_profile.and_then(|m| non_empty(&Some(m.color_main.clone())));
    let color_sub = master_profile.and_then(|m| non_empty(&Some(m.color_sub.clone())));
    UmaProfile {
        uma_id: uma.id,
        chara_id: uma.chara_id,
        height_cm,
        weight,
        birthday,
        measurements,
        color_main,
        color_sub,
        catchphrase,
        bio,
        sources,
    }
}

/// Running styles whose aptitude is at least B, best grade first (ties keep Front→End order).
pub(crate) fn styles_at_least_b(uma: &UmaInfo) -> Vec<(Style, &str)> {
    let mut styles: Vec<(Style, &str)> = Style::ALL
        .into_iter()
        .map(|s| (s, uma.aptitude.style(s)))
        .filter(|(_, grade)| grade_rank(grade) >= 6)
        .collect();
    styles.sort_by(|a, b| {
        grade_rank(b.1)
            .cmp(&grade_rank(a.1))
            .then_with(|| (a.0 as u8).cmp(&(b.0 as u8)))
    });
    styles
}

/// Whether an avatar URL host is allowed for the background downloader.
pub(crate) fn portrait_url_allowed(url: &str) -> bool {
    [
        "https://uma.moe/",
        "https://assets.uma.moe/",
        "https://uma.guide/",
    ]
    .iter()
    .any(|base| url.starts_with(base))
}

/// Whether a relative asset filename from `character.json` is a safe basename ending in
/// `.webp` or `.png` (no path separators, traversal or control characters).
pub(crate) fn valid_portrait_filename(name: &str) -> bool {
    if name.is_empty() || name.len() > PORTRAIT_FILENAME_MAX || name.starts_with('.') {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    if !(lower.ends_with(".webp") || lower.ends_with(".png")) {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !name.contains("..")
}

/// Normalizes an avatar reference (absolute URL or relative `character.json` filename) into a
/// verified HTTPS URL allowed by [`portrait_url_allowed`].
pub(crate) fn normalize_portrait_url(raw: &str, uma_id: u32) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("https://") {
        return portrait_url_allowed(trimmed).then(|| trimmed.to_string());
    }
    if uma_id == 0 || !valid_portrait_filename(trimmed) {
        return None;
    }
    // uma.moe publishes outfit art on its asset host; the relative name in `character.json`
    // identifies the outfit avatar for this uma id.
    let url = format!("{UMA_MOE_ASSET_BASE}/{uma_id}/portrait.webp");
    portrait_url_allowed(&url).then_some(url)
}

/// Ordered remote avatar candidates for an outfit. Local game assets are tried before these
/// by the worker; this keeps the plan's fallback order: outfit icon, stand art, uma.moe, base icon.
pub(crate) fn uma_art_candidates(
    uma_id: u32,
    chara_id: u32,
    dress_id: Option<u32>,
    uma_moe_image: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |url: String| {
        if !out.contains(&url) {
            out.push(url);
        }
    };
    let chara = if chara_id != 0 {
        chara_id
    } else {
        uma_id / 100
    };
    let dress = dress_id.filter(|id| *id != 0).unwrap_or(uma_id);
    if chara != 0 {
        push(format!("{UMA_GUIDE_ICON_BASE}/chr_icon_{chara}_{dress}_01.webp"));
        push(format!("{UMA_GUIDE_STAND_BASE}/chara_stand_{chara}_{dress}.webp"));
        if dress != uma_id {
            push(format!("{UMA_GUIDE_STAND_BASE}/chara_stand_{chara}_{uma_id}.webp"));
        }
    }
    if let Some(image) = uma_moe_image
        && let Some(url) = normalize_portrait_url(image, uma_id)
    {
        push(url);
    }
    if chara != 0 {
        push(format!("{UMA_GUIDE_ICON_BASE}/chr_icon_{chara}.webp"));
    }
    out
}

/// Whether download/extraction bytes are a real image (WebP/PNG/JPEG), not an HTML error page.
pub(crate) fn uma_art_bytes_valid(bytes: &[u8]) -> bool {
    !bytes.is_empty()
        && image::load_from_memory(bytes).is_ok_and(|img| img.width() > 0 && img.height() > 0)
}

/// Resolves the on-disk avatar for `id`: bundled `<root>/app/assets/umas/{id}.webp|.png` first,
/// then the writable `%APPDATA%\UmaYu\cache\uma_art/` cache (`.webp` then `.png`).
pub(crate) fn resolve_uma_art_file(
    bundled_dir: Option<&Path>,
    cache_dir: Option<&Path>,
    id: u32,
) -> Option<PathBuf> {
    if id == 0 {
        return None;
    }
    if let Some(dir) = bundled_dir {
        for ext in ["webp", "png"] {
            let path = dir.join(format!("{id}.{ext}"));
            if path.is_file() {
                return Some(path);
            }
        }
    }
    let dir = cache_dir?;
    for ext in ["webp", "png"] {
        let path = dir.join(format!("{id}.{ext}"));
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// Local game install data used to extract an outfit icon before trying the network.
#[derive(Clone)]
pub(crate) struct LocalUmaArtSource {
    pub game_dir: PathBuf,
    pub manifest: Arc<Vec<ManifestEntry>>,
    pub master_path: PathBuf,
}

/// One queued avatar request.
#[derive(Clone)]
pub(crate) struct UmaArtTask {
    pub uma_id: u32,
    pub chara_id: u32,
    pub dress_id: Option<u32>,
    pub uma_moe_image: Option<String>,
    pub cache_dir: PathBuf,
    pub local: Option<LocalUmaArtSource>,
}

/// Shared Umamusume avatar downloader queue: deduped, bounded workers, retry backoff and a
/// per-session negative cache so a missing icon never loops forever.
#[derive(Default)]
pub(crate) struct UmaArtQueue {
    pending: VecDeque<(Instant, UmaArtTask)>,
    active: HashSet<u32>,
    attempts: HashMap<u32, u8>,
    running: Vec<(u32, Receiver<(u32, bool)>)>,
    running_tasks: HashMap<u32, UmaArtTask>,
}

impl UmaArtQueue {
    /// Enqueues a new request unless it is already active or exhausted its retry budget.
    pub(crate) fn enqueue(&mut self, task: UmaArtTask, now: Instant) -> bool {
        let id = task.uma_id;
        if self.active.contains(&id)
            || self
                .attempts
                .get(&id)
                .is_some_and(|count| *count >= UMA_ART_MAX_ATTEMPTS)
        {
            return false;
        }
        self.active.insert(id);
        self.pending.push_back((now, task));
        true
    }

    /// Pops the first task that is due at `now`.
    pub(crate) fn next_task(&mut self, now: Instant) -> Option<UmaArtTask> {
        let idx = self.pending.iter().position(|(due, _)| *due <= now)?;
        self.pending.remove(idx).map(|(_, task)| task)
    }

    /// Tracks a running worker so a failed attempt can be retried later.
    pub(crate) fn push_running(&mut self, id: u32, task: UmaArtTask, rx: Receiver<(u32, bool)>) {
        self.running_tasks.insert(id, task);
        self.running.push((id, rx));
    }

    /// Collects finished worker results, including a worker that exited without replying.
    pub(crate) fn poll(&mut self) -> Vec<(u32, bool)> {
        let mut done = Vec::new();
        self.running.retain(|(id, rx)| match rx.try_recv() {
            Ok(result) => {
                done.push(result);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                done.push((*id, false));
                false
            }
        });
        done
    }

    /// Records a finished attempt: success clears retry state; failure retries with backoff until
    /// [`UMA_ART_MAX_ATTEMPTS`], then stays negative for the rest of the session.
    pub(crate) fn finish(&mut self, id: u32, ok: bool, now: Instant) {
        self.active.remove(&id);
        let task = self.running_tasks.remove(&id);
        if ok {
            self.attempts.remove(&id);
            return;
        }
        let attempts = self.attempts.entry(id).or_insert(0);
        *attempts = attempts.saturating_add(1);
        if *attempts < UMA_ART_MAX_ATTEMPTS
            && let Some(task) = task
        {
            self.pending
                .push_back((now + retry_delay(*attempts), task));
            self.active.insert(id);
        }
    }

    /// Whether `id` is queued, running or waiting for a retry.
    pub(crate) fn is_active(&self, id: u32) -> bool {
        self.active.contains(&id)
    }

    /// Workers currently running.
    pub(crate) fn running_count(&self) -> usize {
        self.running.len()
    }
}

fn retry_delay(attempts: u8) -> Duration {
    let shift = attempts.saturating_sub(1).min(5) as u32;
    UMA_ART_RETRY_BASE.saturating_mul(1u32 << shift)
}

fn ensure_cache_dir(dir: &Path) -> Result<(), String> {
    let parent_is_link = dir
        .parent()
        .is_some_and(|parent| crate::win32::is_reparse_point(parent));
    if crate::win32::is_reparse_point(dir) || parent_is_link {
        return Err("uma avatar cache is a link or reparse point".to_string());
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("create uma avatar cache: {e}"))?;
    crate::win32::restrict_dir_to_current_user(dir).map_err(|e| format!("avatar cache ACL: {e}"))?;
    Ok(())
}

/// Resolves the outfit's exact dress id from `master.mdb` when the caller has no explicit one.
fn resolve_dress_id(task: &UmaArtTask) -> Option<u32> {
    if task.dress_id.is_some() {
        return task.dress_id;
    }
    let local = task.local.as_ref()?;
    crate::gameaudio::master::load_uma_dress_id_from_master(&local.master_path, task.uma_id)
        .ok()
        .flatten()
}

fn download_uma_art(url: &str, cache_dir: &Path, id: u32) -> bool {
    let part = cache_dir.join(format!(".{id}.webp.part"));
    let final_path = cache_dir.join(format!("{id}.webp"));
    let mut cmd = std::process::Command::new("curl.exe");
    cmd.args(["-sSfL", "--proto", "=https", "--max-time", "60", "-o"])
        .arg(&part)
        .arg(url);
    crate::ask::hidden(&mut cmd);
    let downloaded = cmd.status().is_ok_and(|status| status.success());
    let ok = downloaded
        && std::fs::read(&part).ok().is_some_and(|bytes| {
            uma_art_bytes_valid(&bytes)
                && crate::settings::write_atomic_bytes(&final_path, &bytes).is_ok()
        });
    let _ = std::fs::remove_file(&part);
    ok
}

/// Runs one avatar request on a worker thread: local game extraction first, then the remote
/// fallback chain. Returns whether an avatar is now cached.
pub(crate) fn fetch_uma_art(task: &UmaArtTask) -> bool {
    if ensure_cache_dir(&task.cache_dir).is_err() {
        return false;
    }
    let dress_id = resolve_dress_id(task);
    if let Some(local) = &task.local {
        let icon = crate::gameaudio::texture::extract_uma_icon_to_cache(
            task.chara_id as i32,
            dress_id.unwrap_or(task.uma_id) as i32,
            &local.manifest,
            &local.game_dir,
            &task.cache_dir,
            task.uma_id,
        );
        if icon.is_ok() {
            return true;
        }
    }
    uma_art_candidates(
        task.uma_id,
        task.chara_id,
        dress_id,
        task.uma_moe_image.as_deref(),
    )
    .into_iter()
    .any(|url| download_uma_art(&url, &task.cache_dir, task.uma_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::Aptitude;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn test_uma(id: u32, styles: [&str; 4]) -> UmaInfo {
        UmaInfo {
            id,
            chara_id: id / 100,
            dress_id: None,
            name: "Test".into(),
            outfit: "Outfit".into(),
            release: String::new(),
            base: [0; 5],
            growth: [0; 5],
            aptitude: Aptitude {
                front: styles[0].into(),
                pace: styles[1].into(),
                late: styles[2].into(),
                end: styles[3].into(),
                ..Default::default()
            },
            height_cm: None,
            weight: None,
            birthday: None,
            bio: None,
            unique_skill: None,
            skills: Vec::new(),
            event_skills: Vec::new(),
            evolved: Vec::new(),
            objectives: Vec::new(),
            events: Vec::new(),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "umayu-{tag}-{}-{}-{nanos}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn test_task(id: u32) -> UmaArtTask {
        UmaArtTask {
            uma_id: id,
            chara_id: id / 100,
            dress_id: None,
            uma_moe_image: None,
            cache_dir: PathBuf::from("cache"),
            local: None,
        }
    }

    #[test]
    fn filters_styles_at_least_b_best_first() {
        let uma = test_uma(100101, ["G", "B", "A", "C"]);
        let styles = styles_at_least_b(&uma);
        assert_eq!(styles.len(), 2);
        assert_eq!(styles[0].0, Style::Late);
        assert_eq!(styles[0].1, "A");
        assert_eq!(styles[1].0, Style::Pace);
        assert_eq!(styles[1].1, "B");
    }

    #[test]
    fn merges_profile_with_priority_and_sources() {
        let uma = test_uma(100101, ["G", "A", "G", "G"]);
        let master = MasterUmaProfile {
            chara_id: 1001,
            height_cm: Some(165),
            weight: Some("50 kg".into()),
            birthday: Some("05/02".into()),
            measurements: Some("B75 · W55".into()),
            color_main: "#ff8800".into(),
            color_sub: "#112233".into(),
            catchphrase: Some("Master line".into()),
            bio: Some("Master bio".into()),
        };
        let moe = UmaMoeCharacter {
            chara_id: 1001,
            name: "Test".into(),
            bio: Some("uma.moe bio".into()),
            catchphrase: Some("moe line".into()),
            birthday: Some("06/03".into()),
            height_cm: Some(166),
            weight: None,
            image_url: None,
        };
        let profile = merge_uma_profile(&uma, Some(&master), Some(&moe));
        assert_eq!(profile.height_cm, Some(166));
        assert_eq!(profile.weight.as_deref(), Some("50 kg"));
        assert_eq!(profile.birthday.as_deref(), Some("06/03"));
        assert_eq!(profile.bio.as_deref(), Some("uma.moe bio"));
        assert_eq!(profile.catchphrase.as_deref(), Some("moe line"));
        assert_eq!(profile.measurements.as_deref(), Some("B75 · W55"));
        assert_eq!(
            profile.sources,
            vec!["umas.json".to_string(), "uma.moe".into(), "master.mdb".into()]
        );

        let mut uma_with_global = test_uma(100101, ["G", "A", "G", "G"]);
        uma_with_global.height_cm = Some(158);
        uma_with_global.bio = Some("Global bio".into());
        let local_only = merge_uma_profile_with_sources(
            &uma_with_global,
            false,
            Some(("Local Global master.mdb", &master)),
            None,
        );
        assert_eq!(local_only.height_cm, Some(165));
        assert_eq!(local_only.bio.as_deref(), Some("Master bio"));
        assert_eq!(
            local_only.sources,
            vec!["Local Global master.mdb".to_string()]
        );
    }

    #[test]
    fn art_candidates_follow_priority_order() {
        let plain = uma_art_candidates(106501, 1065, None, Some("chara_stand_106501.webp"));
        assert_eq!(
            plain[0],
            "https://uma.guide/icon/uma/chr_icon_1065_106501_01.webp"
        );
        assert!(plain.contains(
            &"https://uma.guide/img/uma/chara_stand_1065_106501.webp".to_string()
        ));
        assert!(plain.contains(
            &"https://assets.uma.moe/en/art/umas/106501/portrait.webp".to_string()
        ));
        assert_eq!(plain.last().unwrap(), "https://uma.guide/icon/uma/chr_icon_1065.webp");

        let dressed = uma_art_candidates(102702, 1027, Some(102713), None);
        assert_eq!(
            dressed[0],
            "https://uma.guide/icon/uma/chr_icon_1027_102713_01.webp"
        );
        let stand_dress = dressed
            .iter()
            .position(|u| u == "https://uma.guide/img/uma/chara_stand_1027_102713.webp")
            .unwrap();
        let stand_uma = dressed
            .iter()
            .position(|u| u == "https://uma.guide/img/uma/chara_stand_1027_102702.webp")
            .unwrap();
        assert!(stand_dress < stand_uma);
        assert_eq!(dressed.last().unwrap(), "https://uma.guide/icon/uma/chr_icon_1027.webp");
    }

    #[test]
    fn portrait_urls_validate_hosts_and_filenames() {
        assert!(portrait_url_allowed("https://uma.guide/icon/uma/x.webp"));
        assert!(portrait_url_allowed("https://uma.moe/x.webp"));
        assert!(portrait_url_allowed("https://assets.uma.moe/en/art/umas/1/portrait.webp"));
        assert!(!portrait_url_allowed("https://evil.example/x.webp"));
        assert!(!portrait_url_allowed("http://uma.guide/icon/uma/x.webp"));

        let normalized = normalize_portrait_url("chara_stand_106501.webp", 106501).unwrap();
        assert_eq!(
            normalized,
            "https://assets.uma.moe/en/art/umas/106501/portrait.webp"
        );
        assert_eq!(
            normalize_portrait_url("https://uma.guide/icon/uma/chr_icon_1065.webp", 106501)
                .as_deref(),
            Some("https://uma.guide/icon/uma/chr_icon_1065.webp")
        );
        for bad in [
            "../secret.webp",
            "a/b.webp",
            "chara_stand_106501.html",
            "chara stand.webp",
            "https://evil.example/x.webp",
            "",
        ] {
            assert!(normalize_portrait_url(bad, 106501).is_none(), "{bad}");
        }
        assert!(uma_art_candidates(
            100101,
            1001,
            None,
            Some("https://evil.example/x.webp")
        )
        .iter()
        .all(|url| !url.contains("evil.example")));
    }

    #[test]
    fn validates_avatar_payloads_and_rejects_html() {
        let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            2,
            2,
            image::Rgba([10, 20, 30, 255]),
        ));
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        assert!(uma_art_bytes_valid(png.get_ref()));
        assert!(!uma_art_bytes_valid(b"<!DOCTYPE html><html>404</html>"));
        assert!(!uma_art_bytes_valid(b""));
    }

    #[test]
    fn resolves_bundled_then_appdata_cache() {
        let base = temp_dir("resolve");
        let bundled = base.join("bundled");
        let cache = base.join("cache");
        std::fs::create_dir_all(&bundled).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        assert!(resolve_uma_art_file(Some(&bundled), Some(&cache), 106501).is_none());

        let cached_png = cache.join("106501.png");
        std::fs::write(&cached_png, b"x").unwrap();
        assert_eq!(
            resolve_uma_art_file(Some(&bundled), Some(&cache), 106501),
            Some(cached_png.clone())
        );
        let cached_webp = cache.join("106501.webp");
        std::fs::write(&cached_webp, b"x").unwrap();
        assert_eq!(
            resolve_uma_art_file(Some(&bundled), Some(&cache), 106501),
            Some(cached_webp.clone())
        );
        let bundled_webp = bundled.join("106501.webp");
        std::fs::write(&bundled_webp, b"x").unwrap();
        assert_eq!(
            resolve_uma_art_file(Some(&bundled), Some(&cache), 106501),
            Some(bundled_webp)
        );
        assert_eq!(
            resolve_uma_art_file(None, Some(&cache), 106501),
            Some(cached_webp)
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn avatar_queue_dedupes_and_backs_off_retries() {
        let mut queue = UmaArtQueue::default();
        let now = Instant::now();
        let task = test_task(100101);
        assert!(queue.enqueue(task.clone(), now));
        assert!(!queue.enqueue(task.clone(), now));
        let first = queue.next_task(now).unwrap();
        let (_tx, rx) = std::sync::mpsc::channel();
        queue.push_running(100101, first, rx);
        queue.finish(100101, false, now);
        assert!(queue.is_active(100101));
        assert!(queue.next_task(now).is_none());

        let later = now + UMA_ART_RETRY_BASE + Duration::from_secs(1);
        let second = queue.next_task(later).unwrap();
        let (_tx2, rx2) = std::sync::mpsc::channel();
        queue.push_running(100101, second, rx2);
        queue.finish(100101, false, later);
        let third_at = later + UMA_ART_RETRY_BASE * 2 + Duration::from_secs(1);
        let third = queue.next_task(third_at).unwrap();
        let (tx3, rx3) = std::sync::mpsc::channel();
        queue.push_running(100101, third, rx3);
        queue.finish(100101, false, third_at);
        assert!(!queue.is_active(100101));
        assert!(!queue.enqueue(task, third_at));
        drop((_tx, _tx2, tx3));
    }
}
