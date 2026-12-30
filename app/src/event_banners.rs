//! Official event banner images for Home's "Coming up" card, downloaded once and kept on disk in
//! `%APPDATA%\UmaYu\cache\event_banners\`. Every banner is stored as a lossless WebP capped at
//! [`MAX_CACHE_WIDTH`], so the folder stays a fraction of the size of the PNG/JPEG the site
//! served; banners an older version cached under `<hash>.png|jpg|jpeg|img` are migrated in place
//! on first use, without downloading them again. Everything that can block (curl, image decoding,
//! WebP encoding, the cache directory walk) runs on a worker thread; the UI thread only uploads
//! finished `egui::ColorImage`s into textures and reads them back, so no frame ever waits on the
//! network or the disk.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use eframe::egui;
use image::{DynamicImage, imageops::FilterType};

/// Cached banners are shown ~100 pt tall; a wider source only costs GPU memory.
const MAX_DECODE_WIDTH: u32 = 1024;
/// On-disk banners are re-encoded to at most this width: the card draws them ~100 pt tall, so
/// anything wider is bytes and VRAM spent on pixels nobody sees.
const MAX_CACHE_WIDTH: u32 = 640;
/// A banner that failed is not retried for this long, so a dead URL costs one request a minute.
const FAILED_RETRY: Duration = Duration::from_secs(60);
/// curl's ceiling for one banner (the official banners are ~350 KB).
const MAX_DOWNLOAD_BYTES: &str = "8388608";
const CURL_TIMEOUT_SECS: &str = "15";
/// Extensions an older version cached a banner URL under. Each is migrated to `.webp` on first
/// use and then deleted; `img` was the fallback for URLs with no known image extension.
const LEGACY_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "img"];
/// The one extension a cached banner is stored under today.
const CACHE_EXTENSION: &str = "webp";

/// How much the disk cache holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BannerCacheStats {
    pub file_count: usize,
    pub total_bytes: u64,
}

/// What Home can draw for one banner URL.
pub enum BannerSlot {
    /// Queued or downloading: draw the shimmer placeholder.
    Loading,
    /// Decoded and uploaded: draw it.
    Ready(egui::TextureHandle),
    /// No image for this event (never announced) or the load failed: draw the themed fallback.
    Unavailable,
}

enum Job {
    Banner {
        url: String,
        allow_network: bool,
        generation: u64,
    },
    Stats,
}

enum Done {
    Banner {
        url: String,
        generation: u64,
        result: Result<egui::ColorImage, String>,
    },
    Stats(BannerCacheStats),
}

/// The worker's handle back to the UI thread, filled on the first `poll`.
type SharedContext = Arc<Mutex<Option<egui::Context>>>;

/// The banner cache: textures by URL, one worker thread, and the stats of the disk cache.
pub struct EventBannerCache {
    slots: HashMap<String, egui::TextureHandle>,
    /// URLs that failed, with the time, so they are retried once the cooldown passes.
    failed: HashMap<String, Instant>,
    in_flight: HashSet<String>,
    jobs: mpsc::Sender<Job>,
    done: mpsc::Receiver<Done>,
    /// Bumped by `clear_cache`: results of jobs started before it are dropped.
    generation: u64,
    /// Set by `clear_cache`: no banner is fetched again until the app restarts, so clearing really
    /// empties the folder instead of Home refilling it on the next frame.
    paused: bool,
    ctx: SharedContext,
    stats: BannerCacheStats,
}

impl Default for EventBannerCache {
    fn default() -> Self {
        let (jobs, job_rx) = mpsc::channel::<Job>();
        let (done_tx, done) = mpsc::channel::<Done>();
        let ctx: SharedContext = Arc::new(Mutex::new(None));
        let worker_ctx = ctx.clone();
        std::thread::Builder::new()
            .name("event-banners".into())
            .spawn(move || worker(job_rx, done_tx, worker_ctx))
            .ok();
        Self {
            slots: HashMap::new(),
            failed: HashMap::new(),
            in_flight: HashSet::new(),
            jobs,
            done,
            generation: 0,
            paused: false,
            ctx,
            stats: BannerCacheStats::default(),
        }
    }
}

/// `%APPDATA%\UmaYu\cache\event_banners`: beside `events.json` and `acb_prep\`.
pub fn cache_dir() -> Option<PathBuf> {
    let dir = crate::settings::path()?
        .parent()?
        .join("cache")
        .join("event_banners");
    Some(dir)
}

/// Whether downloads are allowed: `UMALORD_LIVE=off|cache` keeps to what is already on disk
/// (offline runs and the screenshot pipeline).
fn network_allowed() -> bool {
    !matches!(
        std::env::var("UMALORD_LIVE").ok().as_deref(),
        Some("off") | Some("cache")
    )
}

/// A URL worth fetching: HTTPS, no whitespace or control characters, and a real host.
fn fetchable(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.is_empty()
        && host.contains('.')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The file a banner URL is cached as: the first 16 hex digits of the URL's SHA-256 plus `.webp`.
/// The extension is fixed, so no part of a URL (a query string, a path segment) can reach the
/// filesystem, and one URL always lands on one name whatever the site served it as.
fn cache_file_name(url: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(url.trim().as_bytes());
    let hash: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{hash}.{CACHE_EXTENSION}")
}

/// A cache file name's stem (the URL hash), used to find its legacy siblings and its `.part` /
/// `.download.part` working names.
fn cache_stem(file_name: &str) -> &str {
    file_name
        .strip_suffix(&format!(".{CACHE_EXTENSION}"))
        .unwrap_or(file_name)
}

/// Every file directly inside `dir`, and their total size: (count, bytes).
fn dir_stats(dir: &Path) -> BannerCacheStats {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return BannerCacheStats::default();
    };
    let mut stats = BannerCacheStats::default();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() {
            stats.file_count += 1;
            stats.total_bytes += meta.len();
        }
    }
    stats
}

/// A decoded image as the unmultiplied RGBA pixels egui uploads.
fn to_color_image(image: &DynamicImage) -> egui::ColorImage {
    let rgba = image.to_rgba8();
    let size = [rgba.width() as usize, rgba.height() as usize];
    egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw())
}

/// Decodes bytes into a texture-ready image, capped at [`MAX_DECODE_WIDTH`] so a huge banner
/// cannot cost more VRAM than a normal one.
fn decode(bytes: &[u8]) -> Result<egui::ColorImage, String> {
    let image = image::load_from_memory(bytes).map_err(|e| e.to_string())?;
    let (w, h) = (image.width(), image.height());
    if w == 0 || h == 0 {
        return Err("empty image".into());
    }
    let image = if w > MAX_DECODE_WIDTH {
        let height = (u64::from(h) * u64::from(MAX_DECODE_WIDTH) / u64::from(w)).max(1) as u32;
        image.resize_exact(MAX_DECODE_WIDTH, height, FilterType::Triangle)
    } else {
        image
    };
    Ok(to_color_image(&image))
}

/// Shrinks a banner to [`MAX_CACHE_WIDTH`] keeping its aspect ratio, with Lanczos3 (the sharpest
/// filter the crate has, worth its cost once per banner). An image that is already narrow enough
/// is returned untouched, so the stored file never has to be upscaled to match the texture.
fn resize_for_cache(image: DynamicImage) -> DynamicImage {
    let (w, h) = (image.width(), image.height());
    if w <= MAX_CACHE_WIDTH {
        return image;
    }
    let height = (u64::from(h) * u64::from(MAX_CACHE_WIDTH) / u64::from(w)).max(1) as u32;
    image.resize_exact(MAX_CACHE_WIDTH, height, FilterType::Lanczos3)
}

/// Whether every pixel is fully opaque, i.e. the alpha channel carries no information.
fn is_opaque(image: &DynamicImage) -> bool {
    !image.color().has_alpha() || image.to_rgba8().pixels().all(|p| p.0[3] == 255)
}

/// Encodes an image as a lossless WebP: RGB when the image is fully opaque (a third fewer bytes),
/// RGBA otherwise. Lossless keeps banner lettering and flat fills crisp at this size.
fn encode_webp(image: &DynamicImage) -> Result<Vec<u8>, String> {
    let (pixels, width, height, color) = if is_opaque(image) {
        let rgb = image.to_rgb8();
        let (w, h) = (rgb.width(), rgb.height());
        (rgb.into_raw(), w, h, image::ExtendedColorType::Rgb8)
    } else {
        let rgba = image.to_rgba8();
        let (w, h) = (rgba.width(), rgba.height());
        (rgba.into_raw(), w, h, image::ExtendedColorType::Rgba8)
    };
    let mut out = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut out)
        .encode(&pixels, width, height, color)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

/// Writes `bytes` to `dir/file_name` atomically: a `.part` sibling is written first and renamed
/// over the final name, so a crash or a full disk never leaves a half-written banner in the cache.
fn write_atomic(dir: &Path, file_name: &str, bytes: &[u8]) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let part = dir.join(format!("{file_name}.part"));
    if let Err(e) = std::fs::write(&part, bytes) {
        let _ = std::fs::remove_file(&part);
        return Err(e.to_string());
    }
    if let Err(e) = std::fs::rename(&part, dir.join(file_name)) {
        let _ = std::fs::remove_file(&part);
        return Err(e.to_string());
    }
    Ok(())
}

/// Whether `bytes` is a WebP container (RIFF/WEBP magic) rather than a PNG or JPEG.
fn is_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

/// Downloads `url` to `dest` with Windows' curl.exe (hidden window, one OS argument, no shell).
fn download(url: &str, dest: &Path) -> Result<(), String> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut cmd = std::process::Command::new("curl.exe");
    crate::ai_security::strip_sensitive_env(&mut cmd);
    cmd.args([
        "-sSfL",
        "--max-time",
        CURL_TIMEOUT_SECS,
        "--max-filesize",
        MAX_DOWNLOAD_BYTES,
        "-A",
        &format!("UmaYu/{}", env!("CARGO_PKG_VERSION")),
        "-o",
    ])
    .arg(dest)
    .arg(url);
    let out = crate::ask::hidden(&mut cmd)
        .output()
        .map_err(|e| format!("couldn't run curl.exe: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim().trim_start_matches("curl: ").to_string();
        return Err(if err.is_empty() {
            "download failed".to_string()
        } else {
            err
        });
    }
    Ok(())
}

/// Migrates a banner an older version cached under `<hash>.<legacy ext>` to `<hash>.webp`: read,
/// decode, cap the width, encode, write atomically, then delete the old file. Returns the decoded
/// image, or `None` when there is no legacy file (or none of them still decodes). No network.
fn migrate_legacy(dir: &Path, file_name: &str) -> Option<egui::ColorImage> {
    let stem = cache_stem(file_name);
    for ext in LEGACY_EXTENSIONS {
        let legacy = dir.join(format!("{stem}.{ext}"));
        if !legacy.is_file() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&legacy) else {
            continue;
        };
        let Ok(image) = image::load_from_memory(&bytes) else {
            // A legacy file that no longer decodes is dropped like any other corrupt entry.
            let _ = std::fs::remove_file(&legacy);
            continue;
        };
        let image = resize_for_cache(image);
        if let Ok(webp) = encode_webp(&image)
            && write_atomic(dir, file_name, &webp).is_ok()
        {
            // Only after the WebP is on disk: a failed write must not lose the banner.
            let _ = std::fs::remove_file(&legacy);
        }
        return Some(to_color_image(&image));
    }
    None
}

/// Downloads `url`, stores it as `<hash>.webp`, and returns the image as written. The download
/// lands in a `.download.part` file that is deleted on every path, success or failure.
fn download_banner(url: &str, dir: &Path, file_name: &str) -> Result<egui::ColorImage, String> {
    let part = dir.join(format!("{}.download.part", cache_stem(file_name)));
    if let Err(e) = download(url, &part) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    let bytes = match std::fs::read(&part) {
        Ok(bytes) => bytes,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            return Err(e.to_string());
        }
    };
    let _ = std::fs::remove_file(&part);

    let served = match image::load_from_memory(&bytes) {
        Ok(image) => image,
        Err(e) => {
            // Never let a failed or non-image download pollute the cache.
            return Err(e.to_string());
        }
    };
    if served.width() == 0 || served.height() == 0 {
        return Err("empty image".into());
    }
    let served_width = served.width();
    let image = resize_for_cache(served);
    let mut encoded = encode_webp(&image)?;
    // A WebP the site already serves at a width we would keep is stored byte-for-byte when that
    // beats our re-encode: same pixels, no generation loss, nothing to recompute.
    if served_width <= MAX_CACHE_WIDTH && is_webp(&bytes) && bytes.len() < encoded.len() {
        encoded = bytes;
    }
    write_atomic(dir, file_name, &encoded)?;
    // Decoded back from the bytes just written, so the texture always matches the file on disk.
    decode(&encoded)
}

/// Reads a banner from the disk cache (migrating a legacy file if there is one), downloading and
/// storing it as WebP first when allowed.
fn load_banner(url: &str, allow_network: bool) -> Result<egui::ColorImage, String> {
    let dir = cache_dir().ok_or_else(|| "no %APPDATA%".to_string())?;
    let file_name = cache_file_name(url);
    let file = dir.join(&file_name);
    if file.exists() {
        if let Ok(bytes) = std::fs::read(&file)
            && let Ok(image) = decode(&bytes)
        {
            return Ok(image);
        }
        // A corrupt cache file is dropped so the next attempt rebuilds it.
        let _ = std::fs::remove_file(&file);
    }
    if let Some(image) = migrate_legacy(&dir, &file_name) {
        return Ok(image);
    }
    if !allow_network || !fetchable(url) {
        return Err("not cached".into());
    }
    download_banner(url, &dir, &file_name)
}

fn worker(jobs: mpsc::Receiver<Job>, done: mpsc::Sender<Done>, ctx: SharedContext) {
    while let Ok(job) = jobs.recv() {
        let _ = match job {
            Job::Banner {
                url,
                allow_network,
                generation,
            } => {
                let result = load_banner(&url, allow_network);
                done.send(Done::Banner {
                    url,
                    generation,
                    result,
                })
            }
            Job::Stats => done.send(Done::Stats(
                cache_dir().map(|d| dir_stats(&d)).unwrap_or_default(),
            )),
        };
        if let Ok(ctx) = ctx.lock()
            && let Some(ctx) = ctx.as_ref()
        {
            ctx.request_repaint();
        }
    }
}

impl EventBannerCache {
    /// Takes finished loads, uploads them as textures, and keeps the worker awake while it runs.
    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Ok(mut slot) = self.ctx.lock()
            && slot.is_none()
        {
            *slot = Some(ctx.clone());
        }
        let mut loaded = false;
        while let Ok(msg) = self.done.try_recv() {
            match msg {
                Done::Banner {
                    url,
                    generation,
                    result,
                } => {
                    if generation != self.generation {
                        continue;
                    }
                    self.in_flight.remove(&url);
                    match result {
                        Ok(image) => {
                            let name = format!("event_banner_{}", cache_file_name(&url));
                            let handle =
                                ctx.load_texture(name, image, egui::TextureOptions::LINEAR);
                            self.slots.insert(url.clone(), handle);
                            self.failed.remove(&url);
                            loaded = true;
                        }
                        Err(_) => {
                            self.slots.remove(&url);
                            self.failed.insert(url, Instant::now());
                        }
                    }
                }
                Done::Stats(stats) => self.stats = stats,
            }
        }
        if loaded {
            // The card draws from `stats`, so a new download updates it without another walk.
            self.refresh_stats();
        }
        if !self.in_flight.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    /// What to draw for `url`, queueing the load on the first ask.
    pub fn slot(&mut self, url: &str) -> BannerSlot {
        if self.paused {
            return BannerSlot::Unavailable;
        }
        let url = url.trim().to_string();
        if let Some(handle) = self.slots.get(&url) {
            return BannerSlot::Ready(handle.clone());
        }
        if self.in_flight.contains(&url) {
            return BannerSlot::Loading;
        }
        if let Some(at) = self.failed.get(&url) {
            if at.elapsed() < FAILED_RETRY {
                return BannerSlot::Unavailable;
            }
            self.failed.remove(&url);
        }
        if self
            .jobs
            .send(Job::Banner {
                url: url.clone(),
                allow_network: network_allowed(),
                generation: self.generation,
            })
            .is_ok()
        {
            self.in_flight.insert(url);
            BannerSlot::Loading
        } else {
            BannerSlot::Unavailable
        }
    }

    /// The disk cache's file count and size, last measured on the worker thread.
    pub fn stats(&self) -> BannerCacheStats {
        self.stats
    }

    /// Measures the disk cache again, off the UI thread.
    pub fn refresh_stats(&mut self) {
        let _ = self.jobs.send(Job::Stats);
    }

    /// Deletes every cached banner, drops the textures, and reports what was freed. In-flight
    /// results are invalidated by the new generation, and nothing is fetched again until the app
    /// restarts, so the folder stays empty instead of Home refilling it on the next frame.
    pub fn clear_cache(&mut self) -> Result<BannerCacheStats, String> {
        let Some(dir) = cache_dir() else {
            return Err(t!("no %APPDATA% folder to clear").into());
        };
        self.generation = self.generation.wrapping_add(1);
        self.paused = true;
        self.slots.clear();
        self.failed.clear();
        self.in_flight.clear();
        let mut freed = BannerCacheStats::default();
        if dir.is_dir() {
            let entries = std::fs::read_dir(&dir).map_err(|e| e.to_string())?;
            for entry in entries.flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                if std::fs::remove_file(entry.path()).is_ok() {
                    freed.file_count += 1;
                    freed.total_bytes += meta.len();
                }
            }
        }
        self.stats = dir_stats(&dir);
        Ok(freed)
    }

    /// Opens `%APPDATA%\UmaYu\cache\event_banners` in Explorer, creating it first.
    pub fn open_cache_dir() -> Result<(), String> {
        let dir = cache_dir().ok_or_else(|| t!("no %APPDATA% folder").to_string())?;
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        crate::gameaudio::export::open_folder_in_explorer(&dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_filenames_are_deterministic_and_safe() {
        let a = "https://example.com/a/banner_x_L1.png?c=42";
        assert_eq!(cache_file_name(a), cache_file_name(a));
        assert!(
            cache_file_name(a).ends_with(".webp"),
            "{}",
            cache_file_name(a)
        );
        assert_eq!(cache_file_name(a).len(), 16 + 5);
        // A query string can't smuggle a path or another extension.
        let odd = cache_file_name("https://example.com/x.php?f=../y.exe");
        assert!(odd.ends_with(".webp"), "{odd}");
        assert!(!odd.contains("..") && !odd.contains('/'));
        // The hash covers the whole URL, so a legacy `<hash>.png` from an older version sits beside
        // the `<hash>.webp` this version looks for: the migration finds it without a download.
        assert_eq!(cache_stem(&cache_file_name(a)), &cache_file_name(a)[..16]);
    }

    #[test]
    fn webp_encode_round_trips() {
        let image = DynamicImage::ImageRgb8(image::RgbImage::from_fn(2, 2, |x, y| {
            image::Rgb([(x * 120) as u8, (y * 120) as u8, 40])
        }));
        let bytes = encode_webp(&image).expect("encode");
        assert!(is_webp(&bytes), "not a WebP container");
        let decoded = image::load_from_memory(&bytes).expect("decode");
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
    }

    #[test]
    fn only_https_urls_with_a_host_are_fetched() {
        assert!(fetchable("https://assets.example.net/b.png"));
        assert!(!fetchable("http://assets.example.net/b.png"));
        assert!(!fetchable("file:///C:/b.png"));
        assert!(!fetchable("https:///b.png"));
        assert!(!fetchable("https://example.com/a b.png"));
        assert!(!fetchable(""));
    }
}
