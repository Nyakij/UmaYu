//! Custom Live 3D subtitles: the cue model, the non-destructive SubRip exporter, the `.srt` /
//! `.lrc` / `.csv` parsers, per-song discovery and the persisted subtitle + font preferences.
//!
//! The game installation stays strictly read-only. Exported files and user translations live in
//! the subtitles folder (`<working_dir>/exports/subtitles` by default); this module owns those
//! files and the parsed cues, and `UmaYuLive` only renders what it receives over IPC.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// Settings key of the subtitles folder (`null` = [`default_subtitles_dir`]).
pub const SETTING_SUBTITLE_DIR: &str = "gamelive_subtitle_dir";
/// Settings key of the preferred subtitle source (`"game"` or `"custom"`).
pub const SETTING_SUBTITLE_SOURCE: &str = "gamelive_subtitle_source";
/// Settings key of the per-song chosen custom track (JSON map `"{music_id}" -> "file.srt"`).
pub const SETTING_SUBTITLE_TRACKS: &str = "gamelive_subtitle_tracks";
/// Settings key of the custom subtitle font family.
pub const SETTING_SUB_FONT_FAMILY: &str = "gamelive_sub_font_family";
/// Settings key of the custom subtitle font size.
pub const SETTING_SUB_FONT_SIZE: &str = "gamelive_sub_font_size";
/// Settings key of the custom subtitle bold flag.
pub const SETTING_SUB_FONT_BOLD: &str = "gamelive_sub_font_bold";
/// Settings key of the custom subtitle italic flag.
pub const SETTING_SUB_FONT_ITALIC: &str = "gamelive_sub_font_italic";
/// Settings key of the custom subtitle text color (`#RRGGBB`).
pub const SETTING_SUB_FONT_COLOR: &str = "gamelive_sub_font_color";

/// Smallest selectable custom subtitle font size.
pub const MIN_FONT_SIZE: u32 = 10;
/// Largest selectable custom subtitle font size.
pub const MAX_FONT_SIZE: u32 = 36;
/// Default custom subtitle font size on Unity's 800×600 CanvasScaler.
pub const DEFAULT_FONT_SIZE: u32 = 18;
/// Default custom subtitle font: bundled with `UmaYuLive`, SIL OFL 1.1, full Vietnamese coverage.
pub const DEFAULT_FONT_FAMILY: &str = "Noto Sans";
/// Default custom subtitle text color.
pub const DEFAULT_FONT_COLOR: &str = "#FFFFFF";

/// The fonts `UmaYuLive` bundles in `Resources/Fonts`, all SIL OFL 1.1 and free for commercial use.
pub const BUILTIN_FONTS: [&str; 3] = ["Noto Sans", "Noto Sans CJK", "Liberation Sans"];

/// Shortest cue the exporter writes, so two rows sharing a timestamp still read as two lines.
pub const MIN_CUE_MS: u32 = 250;
/// Length given to the last cue when the song duration is unknown.
pub const LAST_CUE_FALLBACK_MS: u32 = 5_000;
/// Guaranteed length of the last cue.
pub const LAST_CUE_MIN_MS: u32 = 1_500;

/// A curated text-color swatch offered by the font controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorPreset {
    /// English label, translated by [`ColorPreset::label`].
    pub name: &'static str,
    /// Normalized `#RRGGBB` value.
    pub hex: &'static str,
}

impl ColorPreset {
    /// The label in the current language.
    pub fn label(self) -> &'static str {
        t!(self.name)
    }

    /// Human-readable name of another color, for tooltips and status text.
    pub fn label_for(hex: &str) -> Option<&'static str> {
        COLOR_PRESETS
            .iter()
            .find(|preset| preset.hex.eq_ignore_ascii_case(hex))
            .map(|preset| preset.label())
    }
}

/// Swatches shown by the custom-subtitle color picker.
pub const COLOR_PRESETS: [ColorPreset; 5] = [
    ColorPreset {
        name: "White",
        hex: "#FFFFFF",
    },
    ColorPreset {
        name: "Warm Gold",
        hex: "#FFD866",
    },
    ColorPreset {
        name: "Sky Cyan",
        hex: "#7DD3FC",
    },
    ColorPreset {
        name: "Sakura Pink",
        hex: "#F9A8D4",
    },
    ColorPreset {
        name: "Mint Green",
        hex: "#86EFAC",
    },
];

/// One timed subtitle line, in the millisecond units the game and the IPC contract use.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SubtitleCue {
    /// First millisecond the line is shown.
    pub start_ms: u32,
    /// First millisecond the line is hidden again (`start_ms <= pos_ms < end_ms`).
    pub end_ms: u32,
    /// The line itself; may contain `\n` for a wrapped translation.
    pub text: String,
}

impl SubtitleCue {
    /// Builds a cue, keeping at least one millisecond of life so an inverted range cannot hide it.
    pub fn new(start_ms: u32, end_ms: u32, text: impl Into<String>) -> Self {
        Self {
            start_ms,
            end_ms: end_ms.max(start_ms.saturating_add(1)),
            text: text.into(),
        }
    }

    /// Whether this cue is the one shown at `pos_ms`.
    pub fn is_active(&self, pos_ms: u32) -> bool {
        self.start_ms <= pos_ms && pos_ms < self.end_ms
    }
}

/// The text of the cue shown at `pos_ms`, or `None` in an instrumental gap.
///
/// Cues are expected in `start_ms` order, as every parser returns them; the lookup is a binary
/// search on the start times followed by an `end_ms` check.
pub fn active_text_at(cues: &[SubtitleCue], pos_ms: u32) -> Option<&str> {
    let index = cues.partition_point(|cue| cue.start_ms <= pos_ms);
    let cue = cues.get(index.checked_sub(1)?)?;
    (pos_ms < cue.end_ms && !cue.text.is_empty()).then_some(cue.text.as_str())
}

/// Which subtitle track the Live 3D stage shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleSource {
    /// The lyrics shipped with the song (the default, pixel-identical to the original scene).
    #[default]
    Game,
    /// A user-exported or user-translated file from the subtitles folder.
    Custom,
}

impl SubtitleSource {
    /// Both sources, in picker order.
    pub const ALL: [Self; 2] = [Self::Game, Self::Custom];

    /// The value saved in settings.json and sent over IPC.
    pub fn key(self) -> &'static str {
        match self {
            Self::Game => "game",
            Self::Custom => "custom",
        }
    }

    /// Parses a saved or wire value; anything unknown means [`Self::Game`].
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "custom" => Self::Custom,
            _ => Self::Game,
        }
    }

    /// The label of the segmented `Game | Custom` switch.
    pub fn label(self) -> &'static str {
        match self {
            Self::Game => t!("Game"),
            Self::Custom => t!("Custom"),
        }
    }

    /// Hover text explaining the source.
    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Game => t!("Show the subtitle track that ships with the song."),
            Self::Custom => t!("Show a custom subtitle file from the subtitles folder."),
        }
    }
}

/// Container format of a custom subtitle file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleFormat {
    /// SubRip (`.srt`).
    Srt,
    /// Lyrics file (`.lrc`).
    Lrc,
    /// Game-style `time_ms,text` (`.csv`).
    Csv,
}

impl SubtitleFormat {
    /// Every supported format, in picker order.
    pub const ALL: [Self; 3] = [Self::Srt, Self::Lrc, Self::Csv];

    /// The bare extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Srt => "srt",
            Self::Lrc => "lrc",
            Self::Csv => "csv",
        }
    }

    /// The extension as the UI writes it (`.srt`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Srt => ".srt",
            Self::Lrc => ".lrc",
            Self::Csv => ".csv",
        }
    }

    /// Parses an extension (with or without the dot) into a format.
    pub fn from_extension(extension: &str) -> Option<Self> {
        let extension = extension
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|format| format.extension() == extension)
    }

    /// The format of `path`, or `None` when the extension is not a subtitle format.
    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension()
            .and_then(|extension| extension.to_str())
            .and_then(Self::from_extension)
    }
}

/// A custom subtitle file discovered for one song.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomSubtitleTrack {
    /// The filename, which is also the stable identifier saved per song.
    pub id: String,
    /// The label the track picker shows (`vi (.srt)`, `custom (.srt)`, `m1181 (.srt)`).
    pub display_name: String,
    /// Full path of the file.
    pub path: PathBuf,
    /// Container format of the file.
    pub format: SubtitleFormat,
    /// Number of cues parsed from the file (`0` when it could not be parsed).
    pub cue_count: usize,
    /// Last modification time as Unix seconds (`0` when unknown).
    pub modified_secs: u64,
}

impl CustomSubtitleTrack {
    /// Whether this file is the auto-written `m{id}_original.srt` fallback rather than a
    /// translation the user made.
    pub fn is_original_export(&self) -> bool {
        self.path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.to_ascii_lowercase().ends_with("_original"))
            .unwrap_or(false)
    }
}

/// How custom subtitles are drawn over the Live 3D stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleFontStyle {
    /// Font family: a bundled SIL OFL 1.1 family or an OS font installed on this PC.
    pub font_family: String,
    /// Font size on Unity's 800×600 CanvasScaler, clamped to `10..=36`.
    pub font_size: u32,
    /// Bold weight.
    pub bold: bool,
    /// Italic slant.
    pub italic: bool,
    /// Text color as `#RRGGBB`.
    pub color_hex: String,
}

impl Default for SubtitleFontStyle {
    fn default() -> Self {
        Self {
            font_family: DEFAULT_FONT_FAMILY.to_string(),
            font_size: DEFAULT_FONT_SIZE,
            bold: true,
            italic: false,
            color_hex: DEFAULT_FONT_COLOR.to_string(),
        }
    }
}

impl SubtitleFontStyle {
    /// Reads the saved style; every missing or malformed key keeps its default.
    pub fn load() -> Self {
        let default = Self::default();
        Self {
            font_family: crate::settings::get(SETTING_SUB_FONT_FAMILY)
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or(default.font_family),
            font_size: crate::settings::get(SETTING_SUB_FONT_SIZE)
                .and_then(|value| value.as_u64())
                .map(|size| size as u32)
                .unwrap_or(default.font_size),
            bold: crate::settings::get(SETTING_SUB_FONT_BOLD)
                .and_then(|value| value.as_bool())
                .unwrap_or(default.bold),
            italic: crate::settings::get(SETTING_SUB_FONT_ITALIC)
                .and_then(|value| value.as_bool())
                .unwrap_or(default.italic),
            color_hex: crate::settings::get(SETTING_SUB_FONT_COLOR)
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or(default.color_hex),
        }
        .sanitized()
    }

    /// Persists the normalized style to `settings.json`.
    pub fn save(&self) {
        let style = self.clone().sanitized();
        crate::settings::set(SETTING_SUB_FONT_FAMILY, json!(style.font_family));
        crate::settings::set(SETTING_SUB_FONT_SIZE, json!(style.font_size));
        crate::settings::set(SETTING_SUB_FONT_BOLD, json!(style.bold));
        crate::settings::set(SETTING_SUB_FONT_ITALIC, json!(style.italic));
        crate::settings::set(SETTING_SUB_FONT_COLOR, json!(style.color_hex));
    }

    /// The style with a usable family, a clamped size and a normalized color, so a hand-edited
    /// `settings.json` or a stray IPC value can never reach Unity out of range.
    pub fn sanitized(self) -> Self {
        let family = self.font_family.trim();
        Self {
            font_family: if family.is_empty() {
                DEFAULT_FONT_FAMILY.to_string()
            } else {
                family.to_string()
            },
            font_size: self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE),
            bold: self.bold,
            italic: self.italic,
            color_hex: normalize_hex_color(&self.color_hex)
                .unwrap_or_else(|| DEFAULT_FONT_COLOR.to_string()),
        }
    }

    /// The color as RGB, or `None` when the value is not a hex color.
    pub fn color_rgb(&self) -> Option<(u8, u8, u8)> {
        parse_hex_color(&self.color_hex)
    }

    /// Whether the family is one of the SIL OFL 1.1 fonts bundled with `UmaYuLive`.
    pub fn is_builtin_font(&self) -> bool {
        BUILTIN_FONTS
            .iter()
            .any(|family| family.eq_ignore_ascii_case(self.font_family.trim()))
    }

    /// Resets the style to the shipped defaults (`Noto Sans`, 18, bold, white).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Normalizes `#RRGGBB` / `RRGGBB` (any case) into `#RRGGBB`, or `None` when it is not a color.
pub fn normalize_hex_color(text: &str) -> Option<String> {
    let body = text.trim();
    let body = body.strip_prefix('#').unwrap_or(body);
    if body.len() != 6 || !body.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", body.to_ascii_uppercase()))
}

/// Parses a hex RGB color into its channels.
pub fn parse_hex_color(text: &str) -> Option<(u8, u8, u8)> {
    let normalized = normalize_hex_color(text)?;
    let body = &normalized[1..];
    Some((
        u8::from_str_radix(&body[0..2], 16).ok()?,
        u8::from_str_radix(&body[2..4], 16).ok()?,
        u8::from_str_radix(&body[4..6], 16).ok()?,
    ))
}

/// Resolves the default subtitles folder (`<working_dir>/exports/subtitles`).
pub fn default_subtitles_dir() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_default()
        .join("exports")
        .join("subtitles")
}

/// Resolves the subtitles folder: the custom path when set, [`default_subtitles_dir`] otherwise.
pub fn resolve_subtitles_dir(custom: Option<&str>) -> PathBuf {
    match custom.map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => {
            let path = PathBuf::from(path);
            if path.is_relative() {
                std::env::current_dir().unwrap_or_default().join(path)
            } else {
                path
            }
        }
        None => default_subtitles_dir(),
    }
}

/// Opens the subtitles folder in Windows Explorer, creating it when missing.
pub fn open_subtitles_dir(custom: Option<&str>) -> Result<(), String> {
    let dir = resolve_subtitles_dir(custom);
    crate::gameaudio::export::open_folder_in_explorer(&dir)
}

/// Builds cues from parsed `(start_ms, text)` rows.
///
/// Each line ends where the next row starts — including the empty clear markers the game writes to
/// close a line — so a translated line is never shown past the moment the song moves on. Empty rows
/// only close the previous line; they never become cues themselves.
pub fn cues_from_rows(rows: &[(u32, String)], duration_ms: Option<u32>) -> Vec<SubtitleCue> {
    let mut cues = Vec::with_capacity(rows.len());
    for (index, (start_ms, text)) in rows.iter().enumerate() {
        if text.trim().is_empty() {
            continue;
        }
        let end_ms = match rows.get(index + 1) {
            Some((next_start, _)) => (*next_start).max(start_ms.saturating_add(MIN_CUE_MS)),
            None => duration_ms
                .unwrap_or_else(|| start_ms.saturating_add(LAST_CUE_FALLBACK_MS))
                .max(start_ms.saturating_add(LAST_CUE_MIN_MS)),
        };
        cues.push(SubtitleCue::new(*start_ms, end_ms, text.trim()));
    }
    cues
}

/// `HH:MM:SS,mmm` as SubRip writes it.
pub fn format_srt_time(ms: u32) -> String {
    let hours = ms / 3_600_000;
    let minutes = (ms / 60_000) % 60;
    let seconds = (ms / 1_000) % 60;
    let millis = ms % 1_000;
    format!("{hours:02}:{minutes:02}:{seconds:02},{millis:03}")
}

/// Renders cues as standard UTF-8 SubRip text with CRLF line breaks, the layout Notepad, Aegisub,
/// Subtitle Edit and VS Code all detect as UTF-8 on Windows.
pub fn format_srt(cues: &[SubtitleCue]) -> String {
    let mut out = String::with_capacity(cues.len() * 96);
    for (index, cue) in cues.iter().enumerate() {
        out.push_str(&(index + 1).to_string());
        out.push_str("\r\n");
        out.push_str(&format!(
            "{} --> {}",
            format_srt_time(cue.start_ms),
            format_srt_time(cue.end_ms)
        ));
        out.push_str("\r\n");
        out.push_str(
            &cue.text
                .replace("\r\n", "\n")
                .replace('\r', "")
                .replace('\n', "\r\n"),
        );
        out.push_str("\r\n\r\n");
    }
    out
}

/// Parses a SubRip file: tolerates a UTF-8 BOM, CRLF or LF endings, optional index lines, `,` or `.`
/// millisecond separators, and multi-line cue bodies. Cues come back sorted by start time.
pub fn parse_srt(content: &str) -> Result<Vec<SubtitleCue>, String> {
    let body = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut cues = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    for line in body.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            push_srt_block(&block, &mut cues);
            block.clear();
        } else {
            block.push(line);
        }
    }
    push_srt_block(&block, &mut cues);
    if cues.is_empty() {
        return Err("no subtitle cues found in the SRT file".to_string());
    }
    cues.sort_by_key(|cue| cue.start_ms);
    Ok(cues)
}

/// Turns the lines of one SubRip block into a cue when they hold a timing line and some text.
fn push_srt_block(block: &[&str], cues: &mut Vec<SubtitleCue>) {
    let timing_index = if block.first().is_some_and(|line| line.contains("-->")) {
        0
    } else if block.get(1).is_some_and(|line| line.contains("-->")) {
        1
    } else {
        return;
    };
    let Some((start_ms, end_ms)) = parse_srt_timing(block[timing_index]) else {
        return;
    };
    let text = block[timing_index + 1..].join("\n").trim().to_string();
    if text.is_empty() {
        return;
    }
    cues.push(SubtitleCue::new(start_ms, end_ms, text));
}

/// Splits `HH:MM:SS,mmm --> HH:MM:SS,mmm` (dots allowed) into its two timestamps.
fn parse_srt_timing(line: &str) -> Option<(u32, u32)> {
    let (start, end) = line.split_once("-->")?;
    Some((parse_srt_timestamp(start)?, parse_srt_timestamp(end)?))
}

/// Parses one SubRip timestamp, ignoring any trailing position tags.
fn parse_srt_timestamp(text: &str) -> Option<u32> {
    let stamp = text.split_whitespace().next()?;
    let parts: Vec<&str> = stamp.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [hours, minutes, seconds] => (
            hours.parse::<u32>().ok()?,
            minutes.parse::<u32>().ok()?,
            *seconds,
        ),
        [minutes, seconds] => (0, minutes.parse::<u32>().ok()?, *seconds),
        _ => return None,
    };
    let separator = seconds.find(['.', ',']).unwrap_or(seconds.len());
    let whole = seconds[..separator].parse::<u32>().ok()?;
    let fraction = if separator < seconds.len() {
        parse_millis(&seconds[separator + 1..])?
    } else {
        0
    };
    Some(hours * 3_600_000 + minutes * 60_000 + whole * 1_000 + fraction)
}

/// Reads a fractional-second field of one to three digits as milliseconds (`5` → 500).
fn parse_millis(digits: &str) -> Option<u32> {
    if digits.is_empty() || digits.len() > 3 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut value: u32 = digits.parse().ok()?;
    for _ in digits.len()..3 {
        value *= 10;
    }
    Some(value)
}

/// Parses an `.lrc` file: `[mm:ss.xx]` / `[mm:ss.xxx]` tags, several timestamps on one line, and
/// metadata tags (`[ar:…]`) ignored. End times follow the next timestamp.
pub fn parse_lrc(content: &str, duration_ms: Option<u32>) -> Result<Vec<SubtitleCue>, String> {
    let body = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut rows: Vec<(u32, String)> = Vec::new();
    for line in body.lines() {
        let mut rest = line.trim();
        let mut stamps = Vec::new();
        while let Some(tail) = rest.strip_prefix('[') {
            let Some((tag, after)) = tail.split_once(']') else {
                break;
            };
            match parse_lrc_time(tag) {
                Some(ms) => {
                    stamps.push(ms);
                    rest = after.trim_start();
                }
                None => break,
            }
        }
        let text = rest.trim();
        if stamps.is_empty() || text.is_empty() {
            continue;
        }
        for start_ms in stamps {
            rows.push((start_ms, text.to_string()));
        }
    }
    if rows.is_empty() {
        return Err("no subtitle cues found in the LRC file".to_string());
    }
    rows.sort_by_key(|(start_ms, _)| *start_ms);
    Ok(cues_from_rows(&rows, duration_ms))
}

/// Parses an LRC time tag (`mm:ss.xx`, `mm:ss.xxx` or `mm:ss`) into milliseconds.
fn parse_lrc_time(tag: &str) -> Option<u32> {
    let (minutes, seconds) = tag.trim().split_once(':')?;
    let minutes = minutes.trim().parse::<u32>().ok()?;
    let seconds = seconds.trim();
    let separator = seconds.find('.').unwrap_or(seconds.len());
    let whole = seconds[..separator].parse::<u32>().ok()?;
    let fraction = if separator < seconds.len() {
        parse_millis(&seconds[separator + 1..])?
    } else {
        0
    };
    Some(minutes * 60_000 + whole * 1_000 + fraction)
}

/// Parses a game-style `.csv` subtitle (`time_ms,text`), honouring the game's inline markers and
/// empty clear rows, then derives the cue end times from them.
pub fn parse_csv_subtitles(
    content: &str,
    duration_ms: Option<u32>,
) -> Result<Vec<SubtitleCue>, String> {
    let rows = crate::gameaudio::unity::parse_lyrics_rows(content);
    if rows.iter().all(|(_, text)| text.is_empty()) {
        return Err("no subtitle cues found in the CSV file".to_string());
    }
    Ok(cues_from_rows(&rows, duration_ms))
}

/// Reads a custom subtitle file and parses it according to its extension.
pub fn parse_subtitle_file(path: &Path) -> Result<Vec<SubtitleCue>, String> {
    let format = SubtitleFormat::from_path(path)
        .ok_or_else(|| format!("unsupported subtitle file: {}", path.display()))?;
    let content = std::fs::read_to_string(path)
        .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
    match format {
        SubtitleFormat::Srt => parse_srt(&content),
        SubtitleFormat::Lrc => parse_lrc(&content, None),
        SubtitleFormat::Csv => parse_csv_subtitles(&content, None),
    }
}

/// Scans the subtitles folder and its optional per-song subfolder for every file that belongs to
/// `music_id`: `m{id}.*`, `m{id}_*.*`, `m{id:04}.*` and `m{id:04}_*.*` (case-insensitive, with a
/// strict boundary so `m101` never matches `m1010`). Translations come before the auto-written
/// `_original` exports.
pub fn discover_custom_subtitles(dir: &Path, music_id: i32) -> Vec<CustomSubtitleTrack> {
    let mut folders = vec![dir.to_path_buf(), dir.join(format!("m{music_id}"))];
    let padded = dir.join(format!("m{music_id:04}"));
    if !folders.contains(&padded) {
        folders.push(padded);
    }

    let mut tracks = Vec::new();
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(format) = SubtitleFormat::from_path(&path) else {
                continue;
            };
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let Some(suffix) = song_id_suffix(stem, music_id) else {
                continue;
            };
            let display_name = if suffix.is_empty() {
                format!("{stem} ({})", format.label())
            } else {
                format!("{suffix} ({})", format.label())
            };
            let id = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(stem)
                .to_string();
            tracks.push(CustomSubtitleTrack {
                id,
                display_name,
                format,
                cue_count: parse_subtitle_file(&path)
                    .map(|cues| cues.len())
                    .unwrap_or(0),
                modified_secs: modified_secs(&path),
                path,
            });
        }
    }

    tracks.sort_by_key(|track| {
        (
            track.is_original_export(),
            track.display_name.to_ascii_lowercase(),
        )
    });
    tracks
}

/// The part of `stem` after the song's `m{id}` / `m{id:04}` prefix, or `None` when the file does not
/// belong to that song. `Some("")` means the file is named after the song alone (`m1181.srt`).
fn song_id_suffix<'a>(stem: &'a str, music_id: i32) -> Option<&'a str> {
    let lower = stem.to_ascii_lowercase();
    for prefix in [format!("m{music_id}"), format!("m{music_id:04}")] {
        if !lower.starts_with(&prefix) {
            continue;
        }
        let rest = &stem[prefix.len()..];
        if rest.is_empty() {
            return Some("");
        }
        if let Some(suffix) = rest.strip_prefix('_') {
            return Some(suffix);
        }
    }
    None
}

/// Last modification time of `path` as Unix seconds.
fn modified_secs(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// What [`export_song_subtitles_srt`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubtitleExportOutcome {
    /// The file that was written.
    pub path: PathBuf,
    /// Whether an existing `m{id}_custom.srt` translation was left untouched.
    pub preserved_existing: bool,
    /// Number of cues written.
    pub cue_count: usize,
}

/// Writes `cues` as `m{music_id}_custom.srt`, or as `m{music_id}_original.srt` when the custom file
/// already exists, so a user translation is never overwritten.
pub fn export_song_subtitles_srt(
    dir: &Path,
    music_id: i32,
    cues: &[SubtitleCue],
) -> Result<SubtitleExportOutcome, String> {
    if cues.is_empty() {
        return Err(format!("Song #{music_id} has no lyric lines to export"));
    }
    std::fs::create_dir_all(dir).map_err(|error| {
        format!(
            "Failed to create subtitles folder {}: {error}",
            dir.display()
        )
    })?;

    let custom_path = dir.join(format!("m{music_id}_custom.srt"));
    let (path, preserved_existing) = if custom_path.exists() {
        (dir.join(format!("m{music_id}_original.srt")), true)
    } else {
        (custom_path, false)
    };
    std::fs::write(&path, format_srt(cues))
        .map_err(|error| format!("Failed to write {}: {error}", path.display()))?;
    Ok(SubtitleExportOutcome {
        path,
        preserved_existing,
        cue_count: cues.len(),
    })
}

/// Reads the song's lyrics from the read-only game bundle and exports them into `dir`.
pub fn export_song_subtitles_from_game(
    game_dir: &Path,
    dir: &Path,
    music_id: i32,
    manifest: &[crate::gameaudio::meta::ManifestEntry],
    duration_ms: Option<u32>,
) -> Result<SubtitleExportOutcome, String> {
    let cues = crate::gameaudio::unity::extract_lyrics_cues_with_ends(
        game_dir,
        music_id,
        manifest,
        duration_ms,
    )?;
    export_song_subtitles_srt(dir, music_id, &cues)
}

/// The custom subtitles folder saved in settings, when one is set.
pub fn configured_subtitles_dir() -> Option<String> {
    crate::settings::get(SETTING_SUBTITLE_DIR)
        .and_then(|value| value.as_str().map(str::to_string))
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
}

/// Saves or clears the custom subtitles folder (`None` restores `exports/subtitles`).
pub fn set_subtitles_dir(dir: Option<&str>) {
    let value = match dir.map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => json!(path),
        None => Value::Null,
    };
    crate::settings::set(SETTING_SUBTITLE_DIR, value);
}

/// The preferred subtitle source saved in settings.
pub fn preferred_source() -> SubtitleSource {
    crate::settings::get(SETTING_SUBTITLE_SOURCE)
        .and_then(|value| value.as_str().map(SubtitleSource::from_key))
        .unwrap_or_default()
}

/// Persists the preferred subtitle source.
pub fn set_preferred_source(source: SubtitleSource) {
    crate::settings::set(SETTING_SUBTITLE_SOURCE, json!(source.key()));
}

/// The custom track filename remembered for `music_id`, when one was chosen before.
pub fn saved_track_file(music_id: i32) -> Option<String> {
    let key = music_id.to_string();
    crate::settings::get(SETTING_SUBTITLE_TRACKS)
        .and_then(|value| {
            value
                .get(key.as_str())
                .and_then(|file| file.as_str().map(str::to_string))
        })
        .filter(|file| !file.trim().is_empty())
}

/// Remembers (or forgets, with `None`) the custom track chosen for `music_id`.
pub fn remember_track_file(music_id: i32, filename: Option<&str>) {
    let mut map = crate::settings::get(SETTING_SUBTITLE_TRACKS)
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let key = music_id.to_string();
    match filename.map(str::trim).filter(|file| !file.is_empty()) {
        Some(file) => {
            map.insert(key, json!(file));
        }
        None => {
            map.remove(&key);
        }
    }
    crate::settings::set(SETTING_SUBTITLE_TRACKS, Value::Object(map));
}

/// The track `music_id` should open with: the remembered file when it is still present, otherwise
/// the first translation found (never the `_original` export unless it is the only file).
pub fn pick_track(tracks: &[CustomSubtitleTrack], music_id: i32) -> Option<&CustomSubtitleTrack> {
    pick_track_with(tracks, saved_track_file(music_id).as_deref())
}

/// [`pick_track`] against an explicit remembered filename, so the rule is testable without settings.
pub fn pick_track_with<'a>(
    tracks: &'a [CustomSubtitleTrack],
    saved: Option<&str>,
) -> Option<&'a CustomSubtitleTrack> {
    if let Some(file) = saved {
        if let Some(track) = tracks.iter().find(|track| track.id == file) {
            return Some(track);
        }
    }
    tracks
        .iter()
        .find(|track| !track.is_original_export())
        .or_else(|| tracks.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("umayu_subtitles_test_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn write_file(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, content).expect("write file");
        path
    }

    #[test]
    fn default_style_matches_the_plan() {
        let style = SubtitleFontStyle::default();
        assert_eq!(style.font_family, "Noto Sans");
        assert_eq!(style.font_size, 18);
        assert!(style.bold);
        assert!(!style.italic);
        assert_eq!(style.color_hex, "#FFFFFF");
        assert!(style.is_builtin_font());
    }

    #[test]
    fn style_is_clamped_and_normalized() {
        let style = SubtitleFontStyle {
            font_family: "  ".to_string(),
            font_size: 99,
            bold: false,
            italic: true,
            color_hex: "ffd866".to_string(),
        }
        .sanitized();
        assert_eq!(style.font_family, "Noto Sans");
        assert_eq!(style.font_size, MAX_FONT_SIZE);
        assert_eq!(style.color_hex, "#FFD866");

        let low = SubtitleFontStyle {
            font_size: 2,
            color_hex: "not-a-color".to_string(),
            ..SubtitleFontStyle::default()
        }
        .sanitized();
        assert_eq!(low.font_size, MIN_FONT_SIZE);
        assert_eq!(low.color_hex, DEFAULT_FONT_COLOR);
        assert_eq!(parse_hex_color("#7DD3FC"), Some((0x7D, 0xD3, 0xFC)));
        assert_eq!(parse_hex_color("zzzzzz"), None);
    }

    #[test]
    fn game_csv_with_clear_markers_exports_and_reparses() {
        // A translated line, a multi-line Japanese line, an escaped comma/quote pair, then the
        // game's clear marker that ends it.
        let csv = concat!(
            "time,text\r\n",
            "12340,\"Xin chào các bạn\"\r\n",
            "16000,\"第二行\\n続きの歌詞\"\r\n",
            "20000,\"Say \"\"hi\"\"[COMMA] friend\"\r\n",
            "21500,\r\n",
            "24000,\"Last line\"\r\n"
        );
        let rows = crate::gameaudio::unity::parse_lyrics_rows(csv);
        let cues = cues_from_rows(&rows, Some(30_000));
        assert_eq!(cues.len(), 4);

        // The clear marker at 21500 closes the third line instead of letting it run to 24000.
        assert_eq!(cues[2].start_ms, 20000);
        assert_eq!(cues[2].end_ms, 21500);
        assert_eq!(cues[2].text, "Say \"hi\", friend");
        assert_eq!(cues[1].text, "第二行\n続きの歌詞");
        assert_eq!(cues[3].start_ms, 24000);
        assert_eq!(cues[3].end_ms, 30_000);

        let srt = format_srt(&cues);
        assert!(srt.starts_with("1\r\n00:00:12,340 --> 00:00:16,000\r\nXin chào các bạn\r\n"));
        assert!(srt.contains("2\r\n00:00:16,000 --> 00:00:20,000\r\n第二行\r\n続きの歌詞\r\n"));

        let reparsed = parse_srt(&srt).expect("re-parse");
        assert_eq!(reparsed, cues);
    }

    #[test]
    fn last_cue_falls_back_when_the_duration_is_unknown() {
        let rows = vec![(1_000u32, "Only line".to_string())];
        let cues = cues_from_rows(&rows, None);
        assert_eq!(cues[0].end_ms, 6_000);

        let short = cues_from_rows(&rows, Some(1_200));
        assert_eq!(short[0].end_ms, 2_500);
    }

    #[test]
    fn srt_parsing_tolerates_bom_dots_and_missing_index() {
        let srt = "\u{feff}1\r\n00:00:01.500 --> 00:00:03.250\r\nFirst\r\nline\r\n\r\n\
                   00:00:05,000 --> 00:00:06,000\r\nSecond\r\n";
        let cues = parse_srt(srt).expect("parsed");
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1_500);
        assert_eq!(cues[0].end_ms, 3_250);
        assert_eq!(cues[0].text, "First\nline");
        assert_eq!(cues[1].start_ms, 5_000);
        assert!(parse_srt("no timings here").is_err());
    }

    #[test]
    fn lrc_parsing_reads_offsets_multi_timestamps_and_metadata() {
        let lrc = "[ar:Someone]\n[00:01.50]First line\n[00:03.25][00:09.00]Second line\n";
        let cues = parse_lrc(lrc, Some(12_000)).expect("parsed");
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[0].start_ms, 1_500);
        assert_eq!(cues[0].end_ms, 3_250);
        assert_eq!(cues[1].start_ms, 3_250);
        assert_eq!(cues[2].start_ms, 9_000);
        assert_eq!(cues[2].end_ms, 12_000);
        assert!(parse_lrc("[ar:Only metadata]", None).is_err());
    }

    #[test]
    fn csv_parsing_uses_clear_markers() {
        let csv = "time,text\n500,\"A\"\n2000,\n4000,\"B\"\n";
        let cues = parse_csv_subtitles(csv, Some(6_000)).expect("parsed");
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].end_ms, 2_000);
        assert_eq!(cues[1].start_ms, 4_000);
        assert_eq!(cues[1].end_ms, 6_000);
        assert!(parse_csv_subtitles("time,text\n0,\n", None).is_err());
    }

    #[test]
    fn active_text_at_returns_none_in_instrumental_gaps() {
        let cues = vec![
            SubtitleCue::new(1_000, 2_000, "One"),
            SubtitleCue::new(5_000, 6_000, "Two"),
        ];
        assert_eq!(active_text_at(&cues, 999), None);
        assert_eq!(active_text_at(&cues, 1_000), Some("One"));
        assert_eq!(active_text_at(&cues, 1_999), Some("One"));
        assert_eq!(active_text_at(&cues, 2_000), None);
        assert_eq!(active_text_at(&cues, 4_999), None);
        assert_eq!(active_text_at(&cues, 5_500), Some("Two"));
        assert_eq!(active_text_at(&cues, 6_000), None);
        assert_eq!(active_text_at(&[], 1_000), None);
    }

    #[test]
    fn discovery_respects_the_song_id_boundary() {
        let dir = temp_dir("discover");
        write_file(&dir, "m101.srt", "1\n00:00:01,000 --> 00:00:02,000\nA\n");
        write_file(&dir, "m101_vi.srt", "1\n00:00:01,000 --> 00:00:02,000\nA\n");
        write_file(&dir, "m0101_en.lrc", "[00:01.00]A\n");
        write_file(&dir, "m101_romaji.csv", "time,text\n1000,A\n");
        write_file(
            &dir,
            "m1010_vi.srt",
            "1\n00:00:01,000 --> 00:00:02,000\nA\n",
        );
        write_file(&dir, "m10_vi.srt", "1\n00:00:01,000 --> 00:00:02,000\nA\n");
        write_file(&dir, "notes.txt", "ignored");

        let tracks = discover_custom_subtitles(&dir, 101);
        let names: Vec<&str> = tracks.iter().map(|track| track.id.as_str()).collect();
        // Translations come first, alphabetically by their label; `m1010_vi.srt` and `m10_vi.srt`
        // belong to other songs and are not discovered at all.
        assert_eq!(
            names,
            vec!["m0101_en.lrc", "m101.srt", "m101_romaji.csv", "m101_vi.srt"]
        );

        let labels: Vec<&str> = tracks
            .iter()
            .map(|track| track.display_name.as_str())
            .collect();
        assert!(labels.contains(&"m101 (.srt)"), "{labels:?}");
        assert!(labels.contains(&"vi (.srt)"), "{labels:?}");
        assert!(labels.contains(&"romaji (.csv)"), "{labels:?}");
        assert!(labels.contains(&"en (.lrc)"), "{labels:?}");
        assert!(tracks.iter().all(|track| track.cue_count == 1));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovery_reads_the_per_song_subfolder_and_orders_originals_last() {
        let dir = temp_dir("subfolder");
        let song_dir = dir.join("m1181");
        std::fs::create_dir_all(&song_dir).expect("song dir");
        write_file(
            &song_dir,
            "m1181_original.srt",
            "1\n00:00:01,000 --> 00:00:02,000\nA\n",
        );
        write_file(
            &song_dir,
            "m1181_vi.srt",
            "1\n00:00:01,000 --> 00:00:02,000\nA\n",
        );

        let tracks = discover_custom_subtitles(&dir, 1181);
        let names: Vec<&str> = tracks.iter().map(|track| track.id.as_str()).collect();
        assert_eq!(names, vec!["m1181_vi.srt", "m1181_original.srt"]);
        assert!(tracks[1].is_original_export());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_never_overwrites_an_existing_translation() {
        let dir = temp_dir("export");
        let cues = vec![
            SubtitleCue::new(1_000, 2_000, "First"),
            SubtitleCue::new(2_000, 3_000, "Second"),
        ];

        let first = export_song_subtitles_srt(&dir, 1181, &cues).expect("export");
        assert_eq!(first.path, dir.join("m1181_custom.srt"));
        assert!(!first.preserved_existing);
        assert_eq!(first.cue_count, 2);

        std::fs::write(
            &first.path,
            "1\r\n00:00:01,000 --> 00:00:02,000\r\nTranslated\r\n",
        )
        .expect("user edit");
        let second = export_song_subtitles_srt(&dir, 1181, &cues).expect("export again");
        assert_eq!(second.path, dir.join("m1181_original.srt"));
        assert!(second.preserved_existing);
        let kept = std::fs::read_to_string(dir.join("m1181_custom.srt")).expect("custom");
        assert!(kept.contains("Translated"));

        assert!(export_song_subtitles_srt(&dir, 1181, &[]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn picking_a_track_prefers_the_remembered_file_then_translations() {
        let original = CustomSubtitleTrack {
            id: "m1181_original.srt".to_string(),
            display_name: "original (.srt)".to_string(),
            path: PathBuf::from("exports/subtitles/m1181_original.srt"),
            format: SubtitleFormat::Srt,
            cue_count: 3,
            modified_secs: 1,
        };
        let translated = CustomSubtitleTrack {
            id: "m1181_vi.srt".to_string(),
            display_name: "vi (.srt)".to_string(),
            path: PathBuf::from("exports/subtitles/m1181_vi.srt"),
            format: SubtitleFormat::Srt,
            cue_count: 3,
            modified_secs: 2,
        };
        let tracks = vec![translated.clone(), original.clone()];

        assert_eq!(
            pick_track_with(&tracks, Some("m1181_vi.srt")).map(|track| track.id.as_str()),
            Some("m1181_vi.srt")
        );
        // A remembered file that is gone falls back to the first translation, not the export.
        assert_eq!(
            pick_track_with(&tracks, Some("m1181_deleted.srt")).map(|track| track.id.as_str()),
            Some("m1181_vi.srt")
        );
        assert_eq!(
            pick_track_with(&tracks, None).map(|track| track.id.as_str()),
            Some("m1181_vi.srt")
        );
        assert_eq!(pick_track_with(&[], None), None);

        // With only the auto-export present, that file is still usable.
        assert_eq!(
            pick_track_with(std::slice::from_ref(&original), None).map(|track| track.id.as_str()),
            Some("m1181_original.srt")
        );

        assert!(original.is_original_export());
        assert!(!translated.is_original_export());
        assert_eq!(
            SubtitleFormat::from_extension(".CSV"),
            Some(SubtitleFormat::Csv)
        );
        assert_eq!(SubtitleFormat::from_extension("txt"), None);
    }

    /// Read-only verification against a locally installed game: exports real song lyrics, re-parses
    /// what was written and proves a second export keeps the translation instead of overwriting it.
    /// Run explicitly with:
    /// `cargo test --locked gamelive::subtitles::tests::real_game_lyrics_export_round_trip -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_game_lyrics_export_round_trip() {
        let install = crate::gameaudio::gamedir::detect_installations()
            .into_iter()
            .find(|install| install.is_valid())
            .expect("no valid game installation detected on this machine");
        let entries = crate::gameaudio::meta::load_manifest(
            &install.path.join("meta"),
            None,
            Some(crate::gameaudio::MANIFEST_SQL_FILTER),
        )
        .expect("load the game manifest");

        let mut music_ids: Vec<i32> = entries
            .iter()
            .filter(|entry| entry.state == 1 && entry.name.ends_with("_lyrics"))
            .filter_map(|entry| {
                let rest = entry.name.strip_prefix("live/musicscores/m")?;
                rest.split('/').next()?.parse::<i32>().ok()
            })
            .collect();
        music_ids.sort_unstable();
        music_ids.dedup();

        let dir = temp_dir("real_game");
        let mut exported = 0usize;
        for music_id in music_ids.into_iter().take(3) {
            let cues = match crate::gameaudio::unity::extract_lyrics_cues_with_ends(
                &install.path,
                music_id,
                &entries,
                None,
            ) {
                Ok(cues) => cues,
                Err(error) => {
                    eprintln!("#{music_id}: skipped — {error}");
                    continue;
                }
            };
            if cues.is_empty() {
                eprintln!("#{music_id}: skipped — no lyric lines");
                continue;
            }

            let outcome = export_song_subtitles_srt(&dir, music_id, &cues).expect("export");
            let parsed = parse_subtitle_file(&outcome.path).expect("re-parse the export");
            assert_eq!(parsed, cues, "#{music_id} must round-trip through SRT");

            let again = export_song_subtitles_srt(&dir, music_id, &cues).expect("export again");
            assert!(
                again.preserved_existing,
                "#{music_id} translation preserved"
            );
            assert!(again.path.exists());

            eprintln!(
                "#{music_id}: {} cues, first {} -> {} {:?}",
                cues.len(),
                format_srt_time(cues[0].start_ms),
                format_srt_time(cues[0].end_ms),
                cues[cues.len() / 2].text
            );
            exported += 1;
        }

        let _ = std::fs::remove_dir_all(&dir);
        assert!(exported > 0, "no downloaded song with lyrics was exported");
    }
}
