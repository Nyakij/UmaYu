//! Screenshot capture and performance/cache management for Winning Live viewer.
//!
//! Handles extracting RGBA pixel data from the offscreen 3D WGPU render target,
//! encoding to lossless PNG files, managing the screenshot export directory,
//! and calculating/clearing persistent disk caches (`live_models`, `live_motions`).

use std::path::PathBuf;

/// Resolves the default directory for saving live screenshots (`<working_dir>/exports/screenshots`).
pub fn default_screenshot_dir() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_default()
        .join("exports")
        .join("screenshots")
}

/// Resolves the base screenshot export directory, using the custom path if specified or falling back to default.
pub fn resolve_screenshot_dir(custom: Option<&str>) -> PathBuf {
    match custom.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            let p = PathBuf::from(s);
            if p.is_relative() {
                std::env::current_dir().unwrap_or_default().join(p)
            } else {
                p
            }
        }
        None => default_screenshot_dir(),
    }
}

/// Opens the specified or default screenshot directory in Windows Explorer.
pub fn open_screenshot_dir(custom: Option<&str>) -> Result<(), String> {
    let dir = resolve_screenshot_dir(custom);
    crate::gameaudio::export::open_folder_in_explorer(&dir)
}

/// Generates a standardized timestamped filename for a live stage screenshot.
pub fn generate_screenshot_filename(music_id: i32) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("live_son{:04}_{}.png", music_id, secs)
}

/// Saves raw unpadded RGBA pixel data as a lossless PNG image on disk.
///
/// Executes on a background thread so disk I/O and PNG compression do not stall UI frames.
pub fn save_screenshot_png(
    rgba_bytes: Vec<u8>,
    width: u32,
    height: u32,
    music_id: i32,
    custom_dir: Option<&str>,
) -> Result<PathBuf, String> {
    if width == 0 || height == 0 || rgba_bytes.is_empty() {
        return Err("Invalid image dimensions or empty buffer for screenshot".to_string());
    }

    let dir = resolve_screenshot_dir(custom_dir);
    if !dir.exists() {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create screenshot folder {}: {e}", dir.display()))?;
    }

    let filename = generate_screenshot_filename(music_id);
    let output_path = dir.join(filename);

    let img = image::RgbaImage::from_raw(width, height, rgba_bytes)
        .ok_or_else(|| "Failed to construct RGBA image buffer from pixel data".to_string())?;

    img.save_with_format(&output_path, image::ImageFormat::Png)
        .map_err(|e| format!("Failed to encode and save PNG image: {e}"))?;

    Ok(output_path)
}

/// Retrieves the base cache directory for Winning Live (`%APPDATA%\UmaYu\cache`).
pub fn live_cache_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("UmaYu").join("cache"))
}

/// Calculates the total disk footprint (bytes, file count) of cached 3D models and motion clips.
pub fn calculate_live_cache_footprint() -> (u64, usize) {
    let Some(base_cache) = live_cache_dir() else {
        return (0, 0);
    };

    let subdirs = ["live_models", "live_motions"];
    let mut total_bytes = 0u64;
    let mut file_count = 0usize;

    for sub in &subdirs {
        let dir = base_cache.join(sub);
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file() {
                        total_bytes += meta.len();
                        file_count += 1;
                    }
                }
            }
        }
    }

    (total_bytes, file_count)
}

/// Clears cached 3D models and motion clips on disk, freeing storage space.
///
/// Returns the number of bytes and files removed upon success.
pub fn clear_live_cache() -> Result<(u64, usize), String> {
    let Some(base_cache) = live_cache_dir() else {
        return Err("Cannot locate APPDATA directory for cache cleanup".to_string());
    };

    let subdirs = ["live_models", "live_motions"];
    let mut removed_bytes = 0u64;
    let mut removed_count = 0usize;

    for sub in &subdirs {
        let dir = base_cache.join(sub);
        if dir.exists() {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Ok(meta) = path.metadata() {
                        if meta.is_file() {
                            let len = meta.len();
                            if std::fs::remove_file(&path).is_ok() {
                                removed_bytes += len;
                                removed_count += 1;
                            }
                        }
                    }
                }
            }
        }
    }

    Ok((removed_bytes, removed_count))
}

/// Formats a byte size into a concise human-readable string (e.g. `14.2 MB`).
pub fn format_byte_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;

    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

/// Syncs the shared runtime config file (`%APPDATA%\UmaYu\uma_yu_live.json`) for the Unity live window.
pub fn sync_unity_shared_config(screenshot_dir: Option<&str>, screenshot_scale: u32) {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let dir = PathBuf::from(appdata).join("UmaYu");
        let _ = std::fs::create_dir_all(&dir);
        let config_file = dir.join("uma_yu_live.json");
        let resolved_dir = resolve_screenshot_dir(screenshot_dir);
        let obj = serde_json::json!({
            "screenshot_dir": resolved_dir.to_string_lossy(),
            "screenshot_scale": screenshot_scale.clamp(1, 4),
        });
        if let Ok(content) = serde_json::to_string_pretty(&obj) {
            let _ = std::fs::write(config_file, content);
        }
    }
}

/// Convenience helper to sync `%APPDATA%\UmaYu\uma_yu_live.json` using current settings.
pub fn sync_unity_shared_config_from_settings() {
    let screenshot_dir =
        crate::settings::get("gamelive_screenshot_dir").and_then(|v| v.as_str().map(String::from));
    let screenshot_scale = crate::settings::get("gamelive_screenshot_scale")
        .and_then(|v| v.as_u64())
        .map(|v| v.clamp(1, 4) as u32)
        .unwrap_or(1);
    sync_unity_shared_config(screenshot_dir.as_deref(), screenshot_scale);
}
