//! Live 3D video recording: basic video parameters, settings persistence, output-folder helpers
//! and the background FFmpeg discovery probe.
//!
//! UmaYu owns the persisted recording preferences (`gamelive_rec_*`, `gamelive_ffmpeg_path`) and
//! resolves the external `ffmpeg.exe` together with its encoder capabilities; `UmaYuLive` performs
//! the actual GPU capture and encoding. Nothing in this module allocates a capture target, starts
//! an encoder or taps the audio pipeline, so an idle app keeps strictly zero recording overhead.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use serde_json::{Value, json};

/// Settings key of the recorded-video output folder (`null` = `<working_dir>/exports/videos`).
pub const SETTING_REC_DIR: &str = "gamelive_rec_dir";
/// Settings key of the recording resolution preset.
pub const SETTING_REC_RESOLUTION: &str = "gamelive_rec_resolution";
/// Settings key of the target framerate.
pub const SETTING_REC_FPS: &str = "gamelive_rec_fps";
/// Settings key of the quality preset.
pub const SETTING_REC_QUALITY: &str = "gamelive_rec_quality";
/// Settings key of the output container.
pub const SETTING_REC_FORMAT: &str = "gamelive_rec_format";
/// Settings key of the encoder preference.
pub const SETTING_REC_ENCODER: &str = "gamelive_rec_encoder";
/// Settings key of the "record the live audio" toggle.
pub const SETTING_REC_AUDIO: &str = "gamelive_rec_audio";
/// Settings key of an explicit `ffmpeg.exe` path (`null` = auto-detect).
pub const SETTING_FFMPEG_PATH: &str = "gamelive_ffmpeg_path";

/// Smallest width a recorded video may have (encoder range enforced by the capture engine).
pub const MIN_VIDEO_WIDTH: u32 = 320;
/// Smallest height a recorded video may have.
pub const MIN_VIDEO_HEIGHT: u32 = 180;
/// Largest width a recorded video may have.
pub const MAX_VIDEO_WIDTH: u32 = 3840;
/// Largest height a recorded video may have.
pub const MAX_VIDEO_HEIGHT: u32 = 2160;

/// Environment variable that overrides FFmpeg discovery with an explicit executable.
pub const FFMPEG_ENV: &str = "UMAYU_FFMPEG";
/// Name of the FFmpeg executable looked up in folders and on `PATH`.
pub const FFMPEG_EXE: &str = "ffmpeg.exe";

/// Output size of a recorded video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoResolution {
    /// Follow the Live window's back buffer (`0x0` on the wire), rounded down to even sizes.
    #[default]
    Native,
    /// 1280 × 720.
    Hd720,
    /// 1920 × 1080.
    Fhd1080,
    /// 2560 × 1440.
    Qhd1440,
    /// 3840 × 2160.
    Uhd4k,
}

impl VideoResolution {
    /// Every preset, in picker order.
    pub const ALL: [Self; 5] = [
        Self::Native,
        Self::Hd720,
        Self::Fhd1080,
        Self::Qhd1440,
        Self::Uhd4k,
    ];

    /// The value saved in settings.json and sent over IPC.
    pub fn key(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Hd720 => "1280x720",
            Self::Fhd1080 => "1920x1080",
            Self::Qhd1440 => "2560x1440",
            Self::Uhd4k => "3840x2160",
        }
    }

    /// Parses a saved or wire value; a missing or unknown value means [`Self::Native`].
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "1280x720" | "720p" => Self::Hd720,
            "1920x1080" | "1080p" => Self::Fhd1080,
            "2560x1440" | "1440p" => Self::Qhd1440,
            "3840x2160" | "2160p" | "4k" => Self::Uhd4k,
            _ => Self::Native,
        }
    }

    /// Target `(width, height)`; `None` follows the window size.
    pub fn dimensions(self) -> Option<(u32, u32)> {
        match self {
            Self::Native => None,
            Self::Hd720 => Some((1280, 720)),
            Self::Fhd1080 => Some((1920, 1080)),
            Self::Qhd1440 => Some((2560, 1440)),
            Self::Uhd4k => Some((3840, 2160)),
        }
    }

    /// The label shown in the Dock, the Pop-up and Settings.
    pub fn label(self) -> &'static str {
        match self {
            Self::Native => t!("Match Window"),
            Self::Hd720 => "1280×720",
            Self::Fhd1080 => "1920×1080",
            Self::Qhd1440 => "2560×1440",
            Self::Uhd4k => "3840×2160",
        }
    }

    /// The compact label the dock's parameter strip shows, where the full size would not fit.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Native => t!("Match"),
            Self::Hd720 => "720p",
            Self::Fhd1080 => "1080p",
            Self::Qhd1440 => "1440p",
            Self::Uhd4k => "4K",
        }
    }

    /// Hover text explaining the preset.
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Native => t!("Record at the Live window size (rounded down to even pixels)."),
            Self::Hd720 => t!("Record at 1280×720 (720p)."),
            Self::Fhd1080 => t!("Record at 1920×1080 (1080p)."),
            Self::Qhd1440 => t!("Record at 2560×1440 (1440p)."),
            Self::Uhd4k => t!("Record at 3840×2160 (4K)."),
        }
    }
}

/// Target framerate of a recorded video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoFps {
    /// 30 frames per second.
    Fps30,
    /// 60 frames per second.
    #[default]
    Fps60,
}

impl VideoFps {
    /// Every preset, in picker order.
    pub const ALL: [Self; 2] = [Self::Fps30, Self::Fps60];

    /// The framerate in frames per second.
    pub fn value(self) -> u32 {
        match self {
            Self::Fps30 => 30,
            Self::Fps60 => 60,
        }
    }

    /// Parses a saved or wire framerate; anything but `30` means [`Self::Fps60`].
    pub fn from_value(fps: u32) -> Self {
        match fps {
            30 => Self::Fps30,
            _ => Self::Fps60,
        }
    }

    /// The label shown in the parameter pickers (`30` / `60`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Fps30 => "30",
            Self::Fps60 => "60",
        }
    }

    /// Hover text explaining the framerate.
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Fps30 => t!("Record at 30 fps (smaller files, cinematic motion)."),
            Self::Fps60 => t!("Record at 60 fps (smoother motion, larger files)."),
        }
    }
}

/// Quality preset: maps to the encoder CRF/CQ and the rough bitrate it targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoQuality {
    /// Compact: CRF 26 / CQ 28, about 4 Mbps.
    Compact,
    /// Standard: CRF 21 / CQ 23, about 8 Mbps.
    #[default]
    Standard,
    /// High: CRF 17 / CQ 19, about 16 Mbps.
    High,
    /// Ultra: CRF 14 / CQ 16, about 28 Mbps.
    Ultra,
}

impl VideoQuality {
    /// Every preset, in picker order.
    pub const ALL: [Self; 4] = [Self::Compact, Self::Standard, Self::High, Self::Ultra];

    /// The value saved in settings.json and sent over IPC.
    pub fn key(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::High => "high",
            Self::Ultra => "ultra",
        }
    }

    /// Parses a saved or wire value; a missing or unknown value means [`Self::Standard`].
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "compact" => Self::Compact,
            "high" => Self::High,
            "ultra" => Self::Ultra,
            _ => Self::Standard,
        }
    }

    /// Constant-rate-factor for the software encoders (`libx264` / `libx265`).
    pub fn crf(self) -> u8 {
        match self {
            Self::Compact => 26,
            Self::Standard => 21,
            Self::High => 17,
            Self::Ultra => 14,
        }
    }

    /// Constant-quality value for the hardware encoders (NVENC / AMF / QSV).
    pub fn hardware_cq(self) -> u8 {
        match self {
            Self::Compact => 28,
            Self::Standard => 23,
            Self::High => 19,
            Self::Ultra => 16,
        }
    }

    /// The rough bitrate the preset targets, for the picker's hover text.
    pub fn approx_mbps(self) -> u32 {
        match self {
            Self::Compact => 4,
            Self::Standard => 8,
            Self::High => 16,
            Self::Ultra => 28,
        }
    }

    /// The label shown in the parameter pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => t!("Compact"),
            Self::Standard => t!("Standard"),
            Self::High => t!("High"),
            Self::Ultra => t!("Ultra"),
        }
    }

    /// The compact label the dock's parameter strip shows, where the full word would not fit
    /// the four equal-width slots of a 1280x720 dock.
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Compact => t!("Cmp"),
            Self::Standard => t!("Std"),
            Self::High => t!("High"),
            Self::Ultra => t!("Ultra"),
        }
    }

    /// Hover text explaining the preset's trade-off.
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Compact => t!("Compact — smallest files, about 4 Mbps."),
            Self::Standard => t!("Standard — balanced quality, about 8 Mbps."),
            Self::High => t!("High — sharp footage, about 16 Mbps."),
            Self::Ultra => t!("Ultra — near-lossless footage, about 28 Mbps."),
        }
    }
}

/// Container of a recorded video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoFormat {
    /// MP4 with the fast-start index (`-movflags +faststart`).
    #[default]
    Mp4,
    /// Matroska.
    Mkv,
}

impl VideoFormat {
    /// Every format, in picker order.
    pub const ALL: [Self; 2] = [Self::Mp4, Self::Mkv];

    /// The value saved in settings.json and sent over IPC.
    pub fn key(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }

    /// Parses a saved or wire value; a missing or unknown value means [`Self::Mp4`].
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "mkv" => Self::Mkv,
            _ => Self::Mp4,
        }
    }

    /// The file extension, without the leading dot.
    pub fn extension(self) -> &'static str {
        self.key()
    }

    /// The label shown in the parameter pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4",
            Self::Mkv => "MKV",
        }
    }

    /// Hover text explaining the container.
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Mp4 => t!("MP4 — plays everywhere, ready to seek while uploading."),
            Self::Mkv => t!("MKV — Matroska, keeps the audio track even after a crash."),
        }
    }
}

/// Encoder preference for the video track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VideoEncoder {
    /// Probe the GPU's H.264 encoder (NVENC / AMF / QSV) and fall back to `libx264`.
    #[default]
    Auto,
    /// Software H.264 (`libx264`), the most compatible option.
    CpuH264,
    /// H.265 / HEVC, hardware when available and `libx265` otherwise.
    Hevc,
}

impl VideoEncoder {
    /// Every preference, in picker order.
    pub const ALL: [Self; 3] = [Self::Auto, Self::CpuH264, Self::Hevc];

    /// The value saved in settings.json and sent over IPC.
    pub fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::CpuH264 => "cpu_h264",
            Self::Hevc => "hevc",
        }
    }

    /// Parses a saved or wire value; a missing or unknown value means [`Self::Auto`].
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "cpu_h264" | "cpu" => Self::CpuH264,
            "hevc" | "h265" => Self::Hevc,
            _ => Self::Auto,
        }
    }

    /// The label shown in the parameter pickers.
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => t!("Auto (GPU/CPU)"),
            Self::CpuH264 => t!("CPU H.264"),
            Self::Hevc => t!("H.265"),
        }
    }

    /// Hover text explaining the preference.
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Auto => t!("Use the GPU encoder when it works, otherwise the CPU."),
            Self::CpuH264 => t!("Always encode on the CPU (most compatible)."),
            Self::Hevc => t!("Encode H.265/HEVC (smaller files, slower on older hardware)."),
        }
    }
}

/// Every basic video parameter the Dock, the Pop-up and Settings edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoRecordingConfig {
    /// Output size of the recorded video.
    pub resolution: VideoResolution,
    /// Target framerate.
    pub fps: VideoFps,
    /// Quality / bitrate preset.
    pub quality: VideoQuality,
    /// Output container.
    pub format: VideoFormat,
    /// Encoder preference.
    pub encoder: VideoEncoder,
    /// Whether the Live stereo audio track is recorded and muxed into the file.
    pub include_audio: bool,
    /// Custom output folder; `None` uses [`default_video_dir`].
    pub output_dir: Option<String>,
}

impl Default for VideoRecordingConfig {
    fn default() -> Self {
        Self {
            resolution: VideoResolution::default(),
            fps: VideoFps::default(),
            quality: VideoQuality::default(),
            format: VideoFormat::default(),
            encoder: VideoEncoder::default(),
            include_audio: true,
            output_dir: None,
        }
    }
}

impl VideoRecordingConfig {
    /// Reads the saved parameters; every missing or malformed key keeps its default.
    pub fn load() -> Self {
        let default = Self::default();
        Self {
            resolution: crate::settings::get(SETTING_REC_RESOLUTION)
                .and_then(|v| v.as_str().map(VideoResolution::from_key))
                .unwrap_or(default.resolution),
            fps: crate::settings::get(SETTING_REC_FPS)
                .and_then(|v| v.as_u64())
                .map(|v| VideoFps::from_value(v as u32))
                .unwrap_or(default.fps),
            quality: crate::settings::get(SETTING_REC_QUALITY)
                .and_then(|v| v.as_str().map(VideoQuality::from_key))
                .unwrap_or(default.quality),
            format: crate::settings::get(SETTING_REC_FORMAT)
                .and_then(|v| v.as_str().map(VideoFormat::from_key))
                .unwrap_or(default.format),
            encoder: crate::settings::get(SETTING_REC_ENCODER)
                .and_then(|v| v.as_str().map(VideoEncoder::from_key))
                .unwrap_or(default.encoder),
            include_audio: crate::settings::get(SETTING_REC_AUDIO)
                .and_then(|v| v.as_bool())
                .unwrap_or(default.include_audio),
            output_dir: crate::settings::get(SETTING_REC_DIR)
                .and_then(|v| v.as_str().map(str::to_string))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }
    }

    /// Persists every parameter back to `settings.json`.
    pub fn save(&self) {
        crate::settings::set(SETTING_REC_RESOLUTION, json!(self.resolution.key()));
        crate::settings::set(SETTING_REC_FPS, json!(self.fps.value()));
        crate::settings::set(SETTING_REC_QUALITY, json!(self.quality.key()));
        crate::settings::set(SETTING_REC_FORMAT, json!(self.format.key()));
        crate::settings::set(SETTING_REC_ENCODER, json!(self.encoder.key()));
        crate::settings::set(SETTING_REC_AUDIO, json!(self.include_audio));
        crate::settings::set(
            SETTING_REC_DIR,
            match self.output_dir.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(dir) => json!(dir.trim()),
                None => Value::Null,
            },
        );
    }

    /// The `(width, height)` sent over IPC: the preset's size, or `(0, 0)` for match-window.
    pub fn wire_size(&self) -> (u32, u32) {
        self.resolution.dimensions().unwrap_or((0, 0))
    }
}

/// Whether `(width, height)` is a size the capture engine can encode: `0x0` (match the window) or
/// an even size inside the supported range, since H.264/H.265 4:2:0 encoders reject odd sizes.
pub fn is_supported_size(width: u32, height: u32) -> bool {
    if width == 0 && height == 0 {
        return true;
    }
    width % 2 == 0
        && height % 2 == 0
        && (MIN_VIDEO_WIDTH..=MAX_VIDEO_WIDTH).contains(&width)
        && (MIN_VIDEO_HEIGHT..=MAX_VIDEO_HEIGHT).contains(&height)
}

/// Resolves the default video output folder (`<working_dir>/exports/videos`).
pub fn default_video_dir() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_default()
        .join("exports")
        .join("videos")
}

/// Resolves the video output folder: the custom path when set, [`default_video_dir`] otherwise.
pub fn resolve_video_dir(custom: Option<&str>) -> PathBuf {
    match custom.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => {
            let p = PathBuf::from(s);
            if p.is_relative() {
                std::env::current_dir().unwrap_or_default().join(p)
            } else {
                p
            }
        }
        None => default_video_dir(),
    }
}

/// Opens the video output folder in Windows Explorer, creating it when missing.
pub fn open_video_dir(custom: Option<&str>) -> Result<(), String> {
    let dir = resolve_video_dir(custom);
    crate::gameaudio::export::open_folder_in_explorer(&dir)
}

/// Builds the filename of a new recording: `live_son{music_id:04}_{unix_secs}.{ext}`.
pub fn generate_video_filename(music_id: i32, format: VideoFormat) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("live_son{:04}_{}.{}", music_id, secs, format.extension())
}

/// Creates the output folder of `config` and returns the full path of the next recording.
pub fn prepare_video_path(music_id: i32, config: &VideoRecordingConfig) -> Result<PathBuf, String> {
    let dir = resolve_video_dir(config.output_dir.as_deref());
    if !dir.exists() {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create video folder {}: {e}", dir.display()))?;
    }
    Ok(dir.join(generate_video_filename(music_id, config.format)))
}

/// Builds the `record_start` command for `UnityBridge::send`.
///
/// Validates everything the capture engine would reject later — the output path, the FFmpeg
/// executable and the target size — so a bad request never reaches the Unity socket.
pub fn record_start_payload(
    output_path: &Path,
    ffmpeg_path: &Path,
    config: &VideoRecordingConfig,
) -> Result<Value, String> {
    if output_path.as_os_str().is_empty() {
        return Err("missing output path".to_string());
    }
    let (width, height) = config.wire_size();
    if !is_supported_size(width, height) {
        return Err(format!("unsupported video size {width}x{height}"));
    }
    if !ffmpeg_path.is_file() {
        return Err(format!("ffmpeg not found: {}", ffmpeg_path.display()));
    }
    Ok(json!({
        "cmd": "record_start",
        "path": output_path.to_string_lossy(),
        "ffmpeg_path": ffmpeg_path.to_string_lossy(),
        "width": width,
        "height": height,
        "fps": config.fps.value(),
        "quality": config.quality.key(),
        "format": config.format.key(),
        "encoder": config.encoder.key(),
        "audio": config.include_audio,
    }))
}

/// One FFmpeg executable plus the encoders it can build, as discovered by a background probe.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FfmpegProbeResult {
    /// The resolved executable, when one was found.
    pub path: Option<PathBuf>,
    /// The version banner (`ffmpeg version N-...`), when the probe ran.
    pub version: Option<String>,
    /// Whether `h264_nvenc` is available.
    pub has_nvenc: bool,
    /// Whether `h264_amf` is available.
    pub has_amf: bool,
    /// Whether `h264_qsv` is available.
    pub has_qsv: bool,
    /// Whether `libx264` is available.
    pub has_libx264: bool,
    /// Whether `libx265` is available.
    pub has_libx265: bool,
    /// Why the probe failed, when it did.
    pub error: Option<String>,
}

impl FfmpegProbeResult {
    /// Whether recording can start with this probe result.
    pub fn is_ready(&self) -> bool {
        self.error.is_none()
            && self.path.is_some()
            && (self.has_libx264 || self.has_nvenc || self.has_amf || self.has_qsv)
    }

    /// Whether any GPU H.264 encoder is available.
    pub fn has_gpu_h264(&self) -> bool {
        self.has_nvenc || self.has_amf || self.has_qsv
    }

    /// Whether any GPU HEVC encoder is advertised (HEVC shares the NVENC/AMF/QSV families).
    pub fn has_gpu_hevc(&self) -> bool {
        self.has_gpu_h264() && (self.has_nvenc || self.has_amf || self.has_qsv)
    }

    /// The status label shown next to the path in Settings.
    pub fn status_label(&self) -> &'static str {
        if self.is_ready() {
            t!("✓ Found")
        } else if self.path.is_some() && self.version.is_some() {
            t!("⚠ No usable encoder")
        } else {
            t!("⚠ Not found")
        }
    }

    /// A one-line summary of the detected encoders, for the Settings tooltip.
    pub fn encoder_summary(&self) -> String {
        let mut encoders: Vec<&str> = Vec::new();
        if self.has_nvenc {
            encoders.push("h264_nvenc");
        }
        if self.has_amf {
            encoders.push("h264_amf");
        }
        if self.has_qsv {
            encoders.push("h264_qsv");
        }
        if self.has_libx264 {
            encoders.push("libx264");
        }
        if self.has_libx265 {
            encoders.push("libx265");
        }
        encoders.join(", ")
    }
}

/// The explicit FFmpeg path saved in settings, when it still points at a file.
pub fn configured_ffmpeg_path() -> Option<PathBuf> {
    crate::settings::get(SETTING_FFMPEG_PATH)
        .and_then(|v| v.as_str().map(PathBuf::from))
        .filter(|p| p.is_file())
}

/// Resolves `ffmpeg.exe`, trying in order: the saved setting, [`FFMPEG_ENV`], a copy beside the
/// app and under `<working_dir>/tools/ffmpeg`, `PATH`, then the WinGet shim folder.
pub fn discover_ffmpeg() -> Option<PathBuf> {
    let saved = crate::settings::get(SETTING_FFMPEG_PATH)
        .and_then(|v| v.as_str().map(PathBuf::from));
    let env = std::env::var_os(FFMPEG_ENV).map(PathBuf::from);
    let app_dirs: Vec<PathBuf> = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .into_iter()
        .chain(std::env::current_dir().ok())
        .collect();
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|dirs| std::env::split_paths(&dirs).collect())
        .unwrap_or_default();
    let winget_dir = std::env::var_os("LOCALAPPDATA").map(|dir| {
        PathBuf::from(dir)
            .join("Microsoft")
            .join("WinGet")
            .join("Links")
    });
    discover_ffmpeg_from(
        saved.as_deref(),
        env.as_deref(),
        &app_dirs,
        &path_dirs,
        winget_dir.as_deref(),
    )
}

/// The lookup order of [`discover_ffmpeg`], with every source passed in so the priority can be
/// exercised without touching the environment.
pub fn discover_ffmpeg_from(
    saved: Option<&Path>,
    env: Option<&Path>,
    app_dirs: &[PathBuf],
    path_dirs: &[PathBuf],
    winget_dir: Option<&Path>,
) -> Option<PathBuf> {
    let exists = |p: &Path| p.is_file();
    if let Some(p) = saved.filter(|p| exists(p)) {
        return Some(p.to_path_buf());
    }
    if let Some(p) = env.filter(|p| exists(p)) {
        return Some(p.to_path_buf());
    }
    let beside_app = app_dirs
        .iter()
        .map(|dir| dir.join(FFMPEG_EXE))
        .find(|p| exists(p));
    if beside_app.is_some() {
        return beside_app;
    }
    let bundled = app_dirs
        .iter()
        .map(|dir| dir.join("tools").join("ffmpeg").join(FFMPEG_EXE))
        .find(|p| exists(p));
    if bundled.is_some() {
        return bundled;
    }
    let on_path = path_dirs.iter().map(|dir| dir.join(FFMPEG_EXE)).find(|p| exists(p));
    if on_path.is_some() {
        return on_path;
    }
    winget_dir
        .map(|dir| dir.join(FFMPEG_EXE))
        .filter(|p| exists(p))
}

/// Probes one executable: its version banner and the encoders it can build.
pub fn probe_ffmpeg(ffmpeg: &Path) -> FfmpegProbeResult {
    let mut result = FfmpegProbeResult {
        path: Some(ffmpeg.to_path_buf()),
        ..FfmpegProbeResult::default()
    };
    match run_ffmpeg(ffmpeg, &["-version"]) {
        Ok(text) => {
            result.version = text
                .lines()
                .find(|line| line.trim_start().starts_with("ffmpeg version"))
                .map(|line| line.trim().to_string());
        }
        Err(err) => {
            result.error = Some(err);
            return result;
        }
    }
    match run_ffmpeg(ffmpeg, &["-hide_banner", "-encoders"]) {
        Ok(text) => {
            result.has_nvenc = text.contains("h264_nvenc");
            result.has_amf = text.contains("h264_amf");
            result.has_qsv = text.contains("h264_qsv");
            result.has_libx264 = text.contains("libx264");
            result.has_libx265 = text.contains("libx265");
        }
        Err(err) => result.error = Some(err),
    }
    result
}

/// Runs one short `ffmpeg` invocation off the UI thread's stack and returns its combined output.
fn run_ffmpeg(ffmpeg: &Path, args: &[&str]) -> Result<String, String> {
    let output = crate::ask_opencode::command(ffmpeg)
        .args(args)
        .output()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if !output.status.success() && text.trim().is_empty() {
        return Err(format!("ffmpeg exited with {}", output.status));
    }
    Ok(text)
}

/// Discovers and probes FFmpeg on a background thread, so neither the folder scan nor the two
/// subprocess calls ever block the egui frame loop.
pub fn probe_async() -> Receiver<FfmpegProbeResult> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let result = match discover_ffmpeg() {
            Some(path) => probe_ffmpeg(&path),
            None => FfmpegProbeResult {
                error: Some("ffmpeg not found".to_string()),
                ..FfmpegProbeResult::default()
            },
        };
        let _ = tx.send(result);
    });
    rx
}

/// Persists an explicit FFmpeg executable (`None` clears it back to auto-detect).
pub fn set_ffmpeg_path(path: Option<&Path>) {
    crate::settings::set(
        SETTING_FFMPEG_PATH,
        match path {
            Some(path) => json!(path.to_string_lossy()),
            None => Value::Null,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Temp folder unique to one test, under the process temp dir.
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("umayu-recording-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// Writes an empty file, standing in for `ffmpeg.exe` in the lookup tests.
    fn touch(dir: &Path, relative: &str) -> PathBuf {
        let path = dir.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent dir");
        }
        std::fs::write(&path, b"").expect("write file");
        path
    }

    #[test]
    fn default_config_matches_the_plan() {
        let cfg = VideoRecordingConfig::default();
        assert_eq!(cfg.resolution, VideoResolution::Native);
        assert_eq!(cfg.fps, VideoFps::Fps60);
        assert_eq!(cfg.quality, VideoQuality::Standard);
        assert_eq!(cfg.format, VideoFormat::Mp4);
        assert_eq!(cfg.encoder, VideoEncoder::Auto);
        assert!(cfg.include_audio);
        assert_eq!(cfg.output_dir, None);
        assert_eq!(cfg.wire_size(), (0, 0));
    }

    #[test]
    fn parameter_keys_round_trip() {
        for resolution in VideoResolution::ALL {
            assert_eq!(VideoResolution::from_key(resolution.key()), resolution);
        }
        for fps in VideoFps::ALL {
            assert_eq!(VideoFps::from_value(fps.value()), fps);
        }
        for quality in VideoQuality::ALL {
            assert_eq!(VideoQuality::from_key(quality.key()), quality);
        }
        for format in VideoFormat::ALL {
            assert_eq!(VideoFormat::from_key(format.key()), format);
        }
        for encoder in VideoEncoder::ALL {
            assert_eq!(VideoEncoder::from_key(encoder.key()), encoder);
        }
    }

    #[test]
    fn unknown_keys_fall_back_to_defaults() {
        assert_eq!(VideoResolution::from_key("720i"), VideoResolution::Native);
        assert_eq!(VideoQuality::from_key("insane"), VideoQuality::Standard);
        assert_eq!(VideoFormat::from_key("avi"), VideoFormat::Mp4);
        assert_eq!(VideoEncoder::from_key("vp9"), VideoEncoder::Auto);
        assert_eq!(VideoFps::from_value(45), VideoFps::Fps60);
    }

    #[test]
    fn quality_presets_carry_crf_and_cq() {
        assert_eq!(VideoQuality::Compact.crf(), 26);
        assert_eq!(VideoQuality::Standard.crf(), 21);
        assert_eq!(VideoQuality::High.crf(), 17);
        assert_eq!(VideoQuality::Ultra.crf(), 14);
        assert!(VideoQuality::Ultra.hardware_cq() < VideoQuality::Compact.hardware_cq());
    }

    #[test]
    fn size_gate_accepts_even_sizes_and_match_window_only() {
        assert!(is_supported_size(0, 0));
        assert!(is_supported_size(1280, 720));
        assert!(is_supported_size(3840, 2160));
        assert!(!is_supported_size(1765, 993));
        assert!(!is_supported_size(1280, 0));
        assert!(!is_supported_size(100, 200));
        assert!(!is_supported_size(4096, 2160));
    }

    #[test]
    fn filename_follows_the_export_convention() {
        let mp4 = generate_video_filename(1181, VideoFormat::Mp4);
        assert!(mp4.starts_with("live_son1181_"), "{mp4}");
        assert!(mp4.ends_with(".mp4"), "{mp4}");
        assert_eq!(mp4.matches('_').count(), 2, "{mp4}");

        let mkv = generate_video_filename(7, VideoFormat::Mkv);
        assert!(mkv.starts_with("live_son0007_"), "{mkv}");
        assert!(mkv.ends_with(".mkv"), "{mkv}");
    }

    #[test]
    fn prepare_video_path_creates_the_folder() {
        let dir = temp_dir("prepare");
        let mut cfg = VideoRecordingConfig::default();
        cfg.output_dir = Some(dir.to_string_lossy().to_string());
        let path = prepare_video_path(1181, &cfg).expect("path");
        assert!(dir.is_dir());
        assert_eq!(path.parent(), Some(dir.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_start_payload_validates_its_inputs() {
        let dir = temp_dir("payload");
        let ffmpeg = touch(&dir, "ffmpeg.exe");
        let out = dir.join("live_son1181_1.mp4");
        let cfg = VideoRecordingConfig::default();

        let payload = record_start_payload(&out, &ffmpeg, &cfg).expect("payload");
        assert_eq!(payload["cmd"], json!("record_start"));
        assert_eq!(payload["width"], json!(0));
        assert_eq!(payload["height"], json!(0));
        assert_eq!(payload["fps"], json!(60));
        assert_eq!(payload["quality"], json!("standard"));
        assert_eq!(payload["format"], json!("mp4"));
        assert_eq!(payload["encoder"], json!("auto"));
        assert_eq!(payload["audio"], json!(true));
        assert!(payload.get("id").is_none(), "the bridge assigns the id");

        let missing = record_start_payload(&out, &dir.join("nope.exe"), &cfg);
        assert!(missing.unwrap_err().contains("ffmpeg"));

        let empty = record_start_payload(Path::new(""), &ffmpeg, &cfg);
        assert!(empty.unwrap_err().contains("output path"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovery_follows_the_documented_priority() {
        let dir = temp_dir("discover");
        let app = dir.join("app");
        let paths = dir.join("path");
        let winget = dir.join("winget");
        std::fs::create_dir_all(&app).expect("app dir");
        std::fs::create_dir_all(&paths).expect("path dir");
        std::fs::create_dir_all(&winget).expect("winget dir");

        assert_eq!(
            discover_ffmpeg_from(None, None, &[app.clone()], &[paths.clone()], Some(&winget)),
            None
        );

        let winget_exe = touch(&winget, FFMPEG_EXE);
        assert_eq!(
            discover_ffmpeg_from(None, None, &[app.clone()], &[paths.clone()], Some(&winget)),
            Some(winget_exe)
        );

        let on_path = touch(&paths, FFMPEG_EXE);
        let picked = discover_ffmpeg_from(
            None,
            None,
            &[app.clone()],
            &[paths.clone()],
            Some(&winget),
        );
        assert_eq!(picked, Some(on_path), "PATH wins over the WinGet shim");

        let beside = touch(&app, FFMPEG_EXE);
        let picked = discover_ffmpeg_from(
            None,
            None,
            &[app.clone()],
            &[paths.clone()],
            Some(&winget),
        );
        assert_eq!(picked, Some(beside), "the copy beside the app wins over PATH");

        let bundled = touch(&app, "tools/ffmpeg/ffmpeg.exe");
        std::fs::remove_file(app.join(FFMPEG_EXE)).expect("remove beside-app copy");
        let picked = discover_ffmpeg_from(
            None,
            None,
            &[app.clone()],
            &[paths.clone()],
            Some(&winget),
        );
        assert_eq!(picked, Some(bundled), "the bundled tools copy is used next");

        let env = touch(&dir, "custom/ffmpeg.exe");
        let picked = discover_ffmpeg_from(
            None,
            Some(&env),
            &[app.clone()],
            &[paths.clone()],
            Some(&winget),
        );
        assert_eq!(picked, Some(env), "the env var beats every discovered copy");

        let saved = touch(&dir, "saved/ffmpeg.exe");
        let picked = discover_ffmpeg_from(
            Some(&saved),
            None,
            &[app.clone()],
            &[paths.clone()],
            Some(&winget),
        );
        assert_eq!(picked, Some(saved), "the saved setting wins over everything");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn probe_reports_a_missing_executable() {
        let result = probe_ffmpeg(Path::new("definitely-not-ffmpeg.exe"));
        assert!(result.error.is_some());
        assert!(!result.is_ready());
        assert_eq!(result.status_label(), t!("⚠ Not found"));
    }

    #[test]
    fn ready_needs_an_executable_and_an_encoder() {
        let mut result = FfmpegProbeResult {
            path: Some(PathBuf::from("ffmpeg.exe")),
            version: Some("ffmpeg version 7".to_string()),
            has_libx264: true,
            ..FfmpegProbeResult::default()
        };
        assert!(result.is_ready());
        assert!(result.encoder_summary().contains("libx264"));
        result.has_libx264 = false;
        assert!(!result.is_ready(), "no encoder means recording cannot start");
        result.has_nvenc = true;
        assert!(result.is_ready());
        assert!(result.has_gpu_h264());
    }
}
