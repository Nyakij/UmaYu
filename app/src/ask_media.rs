//! Multimodal input for the Ask tab: model capability resolution, background file selection,
//! validation and preview thumbnails, and provider payload blocks for attachments.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ask::Backend;
use crate::ask_opencode::OllamaCapabilities;

/// Most files a single user message may carry.
pub(crate) const MAX_ATTACHMENTS: usize = 4;
/// Per-kind byte limits enforced before reading a file into memory.
pub(crate) const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
pub(crate) const MAX_VIDEO_BYTES: u64 = 20 * 1024 * 1024;
pub(crate) const MAX_DOCUMENT_BYTES: u64 = 10 * 1024 * 1024;
/// Total payload limit for all attachments on one message.
pub(crate) const MAX_TOTAL_BYTES: u64 = 25 * 1024 * 1024;

const THUMB_MAX_EDGE: u32 = 96;

const NOTE_FULL: &str = "Images, video and documents (PDF, text)";
const NOTE_IMAGES_DOCS: &str = "Images and documents (PDF, text)";
const NOTE_IMAGES_TEXT: &str = "Images and text documents";
const NOTE_TEXT_ONLY: &str = "Text only";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum MediaKind {
    Image,
    Video,
    Document,
}

impl MediaKind {
    /// One glyph for attachment chips and previews.
    pub(crate) fn icon(self) -> &'static str {
        match self {
            MediaKind::Image => "📷",
            MediaKind::Video => "🎬",
            MediaKind::Document => "📄",
        }
    }

    /// The English key for the kind's display label.
    pub(crate) fn label(self) -> &'static str {
        match self {
            MediaKind::Image => "Image",
            MediaKind::Video => "Video",
            MediaKind::Document => "Document",
        }
    }
}

/// What the active model can take as input, shown beside the Send button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ModelCapabilities {
    pub images: bool,
    pub video: bool,
    pub documents: bool,
    /// Whether the answer comes from a probe or a curated model family rather than a guess.
    pub verified: bool,
    /// A short English note, translated through `lang.rs` in the UI.
    pub note: &'static str,
}

impl ModelCapabilities {
    pub(crate) fn any_media(&self) -> bool {
        self.images || self.video || self.documents
    }
}

/// The base64 payload, extracted text, or local path of one attachment.
pub(crate) enum AttachmentPayload {
    Base64(String),
    Text(String),
    /// Local backends deliver the file through `opencode --file` using `Attachment.path`.
    Path,
}

/// A decoded preview thumbnail, kept as unmultiplied RGBA pixels for egui.
pub(crate) struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The lightweight record of an attachment, shown on the user turn and saved in history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct AttachmentMeta {
    pub name: String,
    pub mime: String,
    pub bytes: u64,
    pub kind: MediaKind,
}

/// One validated attachment waiting to be sent or shown as a preview.
pub(crate) struct Attachment {
    pub id: u64,
    pub meta: AttachmentMeta,
    pub path: Option<PathBuf>,
    pub payload: AttachmentPayload,
    pub thumbnail: Option<Thumbnail>,
    pub texture: Option<egui::TextureHandle>,
}

impl Attachment {
    /// Builds the preview texture once from the decoded thumbnail pixels.
    pub(crate) fn ensure_texture(&mut self, ctx: &egui::Context) {
        if self.texture.is_some() {
            return;
        }
        let Some(thumb) = &self.thumbnail else {
            return;
        };
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [thumb.width as usize, thumb.height as usize],
            &thumb.rgba,
        );
        self.texture = Some(ctx.load_texture(
            format!("ask_attach_{}", self.id),
            image,
            egui::TextureOptions::LINEAR,
        ));
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Files the picker can offer, in dialog-filter order. Each row is extension, kind and MIME.
const MEDIA_EXTENSIONS: [(&str, MediaKind, &str); 13] = [
    ("png", MediaKind::Image, "image/png"),
    ("jpg", MediaKind::Image, "image/jpeg"),
    ("jpeg", MediaKind::Image, "image/jpeg"),
    ("webp", MediaKind::Image, "image/webp"),
    ("gif", MediaKind::Image, "image/gif"),
    ("mp4", MediaKind::Video, "video/mp4"),
    ("webm", MediaKind::Video, "video/webm"),
    ("mov", MediaKind::Video, "video/quicktime"),
    ("pdf", MediaKind::Document, "application/pdf"),
    ("txt", MediaKind::Document, "text/plain"),
    ("md", MediaKind::Document, "text/markdown"),
    ("csv", MediaKind::Document, "text/csv"),
    ("json", MediaKind::Document, "application/json"),
];

fn extension_mime(ext: &str) -> Option<(MediaKind, &'static str)> {
    MEDIA_EXTENSIONS
        .iter()
        .find(|(candidate, _, _)| *candidate == ext)
        .map(|(_, kind, mime)| (*kind, *mime))
}

/// Does this backend/model accept a file with extension `ext`, and as which kind?
pub(crate) fn accepts_extension(
    backend: Backend,
    caps: &ModelCapabilities,
    ext: &str,
) -> Option<(MediaKind, &'static str)> {
    let (kind, mime) = extension_mime(ext)?;
    let allowed = match kind {
        MediaKind::Image => caps.images,
        MediaKind::Video => caps.video,
        MediaKind::Document if ext == "pdf" => caps.documents && pdf_supported(backend, caps),
        MediaKind::Document => caps.documents,
    };
    allowed.then_some((kind, mime))
}

/// Ollama has no native PDF input; OpenCode vision models read a PDF via `--file`.
fn pdf_supported(backend: Backend, caps: &ModelCapabilities) -> bool {
    match backend {
        Backend::ClaudeApi | Backend::GoogleApi => true,
        Backend::CommandCode => false,
        Backend::OpenCode => caps.images,
        Backend::Ollama => false,
    }
}

/// Extensions the active model accepts, for the file dialog and the tooltip.
pub(crate) fn supported_extensions(
    backend: Backend,
    caps: &ModelCapabilities,
) -> Vec<&'static str> {
    MEDIA_EXTENSIONS
        .iter()
        .filter(|(ext, _, _)| accepts_extension(backend, caps, ext).is_some())
        .map(|(ext, _, _)| *ext)
        .collect()
}

/// Whether a queued attachment is still accepted by the active model.
pub(crate) fn accepts_meta(
    backend: Backend,
    caps: &ModelCapabilities,
    meta: &AttachmentMeta,
) -> bool {
    extension_of(&meta.name).is_some_and(|ext| accepts_extension(backend, caps, &ext).is_some())
}

fn extension_of(name: &str) -> Option<String> {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
}

/// Whether a queued attachment can still be sent on `backend`: its media type must be accepted
/// and its payload must match the backend's delivery format.
pub(crate) fn accepts_attachment(
    backend: Backend,
    caps: &ModelCapabilities,
    meta: &AttachmentMeta,
    payload: &AttachmentPayload,
) -> bool {
    if !accepts_meta(backend, caps, meta) {
        return false;
    }
    match backend {
        Backend::ClaudeApi | Backend::GoogleApi | Backend::CommandCode => {
            let text_doc = meta.kind == MediaKind::Document && meta.mime != "application/pdf";
            if text_doc {
                matches!(payload, AttachmentPayload::Text(_))
            } else {
                matches!(payload, AttachmentPayload::Base64(_))
            }
        }
        Backend::OpenCode | Backend::Ollama => true,
    }
}

/// The model's input capabilities: curated per backend, probed for Ollama, name-inferred for
/// OpenCode.
pub(crate) fn capabilities(
    backend: Backend,
    model_id: &str,
    ollama_caps: Option<&OllamaCapabilities>,
) -> ModelCapabilities {
    let id = model_id.trim().to_ascii_lowercase();
    match backend {
        Backend::ClaudeApi => {
            let vision = id.starts_with("claude-");
            ModelCapabilities {
                images: vision,
                video: false,
                documents: true,
                verified: true,
                note: if vision {
                    NOTE_IMAGES_DOCS
                } else {
                    NOTE_TEXT_ONLY
                },
            }
        }
        Backend::GoogleApi => {
            let multimodal = google_is_multimodal(&id);
            ModelCapabilities {
                images: multimodal,
                video: multimodal,
                documents: multimodal,
                verified: multimodal,
                note: if multimodal {
                    NOTE_FULL
                } else {
                    NOTE_TEXT_ONLY
                },
            }
        }
        Backend::Ollama => {
            let vision = ollama_caps.is_some_and(|caps| caps.vision);
            ModelCapabilities {
                images: vision,
                video: false,
                documents: vision,
                verified: ollama_caps.is_some(),
                note: if vision {
                    NOTE_IMAGES_TEXT
                } else {
                    NOTE_TEXT_ONLY
                },
            }
        }
        Backend::CommandCode => {
            let vision = opencode_has_vision(&id);
            let known_family = vision || opencode_is_known_text(&id);
            ModelCapabilities {
                images: vision,
                video: false,
                documents: true,
                verified: known_family,
                note: if vision {
                    NOTE_IMAGES_TEXT
                } else {
                    NOTE_TEXT_ONLY
                },
            }
        }
        Backend::OpenCode => {
            let gemini = id.contains("gemini");
            let vision = gemini || opencode_has_vision(&id);
            let known_family = vision || opencode_is_known_text(&id);
            ModelCapabilities {
                images: vision,
                video: gemini,
                documents: vision,
                verified: known_family,
                note: if gemini {
                    NOTE_FULL
                } else if vision {
                    NOTE_IMAGES_DOCS
                } else {
                    NOTE_TEXT_ONLY
                },
            }
        }
    }
}

/// Whether a Google API model accepts multimodal chat input: Gemini chat models from 1.5 up to
/// Gemini 4 / Helium, excluding non-chat endpoints (Live, image, video, TTS, audio, decisions,
/// embeddings, computer use).
fn google_is_multimodal(id: &str) -> bool {
    const NON_CHAT: &[&str] = &[
        "embedding",
        "imagen",
        "veo",
        "-tts",
        "-live",
        "-image",
        "computer-use",
        "lyria",
        "decision",
    ];
    if NON_CHAT.iter().any(|needle| id.contains(needle)) {
        return false;
    }
    [
        "gemini-helium",
        "gemini-4",
        "gemini-3",
        "gemini-2",
        "gemini-1.5",
        "vision",
    ]
    .iter()
    .any(|needle| id.contains(needle))
}

fn opencode_has_vision(id: &str) -> bool {
    [
        "claude", "gemini", "gpt-4o", "gpt-5", "o3", "o4", "vision", "-vl", "pixtral",
    ]
    .iter()
    .any(|needle| id.contains(needle))
}

fn opencode_is_known_text(id: &str) -> bool {
    let prefixes = [
        "deepseek", "qwen", "llama", "gpt-oss", "gpt-4", "mistral", "gemma", "kimi", "glm",
    ];
    prefixes.iter().any(|needle| id.contains(needle))
}

/// Opens the native multi-file picker on a background thread and validates the picked files
/// against the active model before they reach the UI thread.
pub(crate) fn pick_files_async(
    backend: Backend,
    model_id: String,
    ollama_caps: Option<OllamaCapabilities>,
    existing_count: usize,
    existing_bytes: u64,
    wake: impl Fn() + Send + 'static,
) -> Receiver<Result<Vec<Attachment>, String>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let caps = capabilities(backend, &model_id, ollama_caps.as_ref());
        let exts = supported_extensions(backend, &caps);
        let title = t!("Attach files").to_string();
        let filter = t!("Supported files").to_string();
        let picked = rfd::FileDialog::new()
            .set_title(title)
            .add_filter(filter, &exts)
            .pick_files();
        let outcome = match picked {
            None => Ok(Vec::new()),
            Some(paths) => {
                validate_and_load(backend, &caps, &paths, existing_count, existing_bytes)
            }
        };
        let _ = tx.send(outcome);
        wake();
    });
    rx
}

/// Validates the picked files against the active model's capabilities and byte limits, then
/// reads and encodes them according to the backend.
pub(crate) fn validate_and_load(
    backend: Backend,
    caps: &ModelCapabilities,
    paths: &[PathBuf],
    existing_count: usize,
    existing_bytes: u64,
) -> Result<Vec<Attachment>, String> {
    if existing_count.saturating_add(paths.len()) > MAX_ATTACHMENTS {
        return Err(tf!("You can attach at most {} files.", MAX_ATTACHMENTS));
    }
    let cloud = matches!(
        backend,
        Backend::ClaudeApi | Backend::GoogleApi | Backend::CommandCode
    );
    let mut total = existing_bytes;
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "file".to_string());
        let is_link = path
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if is_link || crate::win32::is_reparse_point(path) {
            return Err(tf!(
                "{} is a link or reparse point; attach the real file instead.",
                name
            ));
        }
        let meta = std::fs::metadata(path).map_err(|e| tf!("{} could not be read: {}", name, e))?;
        if !meta.is_file() {
            return Err(tf!("{} is not a file.", name));
        }
        let ext =
            extension_of(&name).ok_or_else(|| tf!("{}: this file type is not supported.", name))?;
        let Some((kind, mime)) = extension_mime(&ext) else {
            return Err(tf!("{}: this file type is not supported.", name));
        };
        if accepts_extension(backend, caps, &ext).is_none() {
            return Err(tf!(
                "{}: this model does not accept {} files.",
                name,
                t!(kind.label())
            ));
        }
        let len = meta.len();
        if len == 0 {
            return Err(tf!("{} is empty.", name));
        }
        let limit = match kind {
            MediaKind::Image => MAX_IMAGE_BYTES,
            MediaKind::Video => MAX_VIDEO_BYTES,
            MediaKind::Document => MAX_DOCUMENT_BYTES,
        };
        if len > limit {
            return Err(tf!(
                "{} is too large ({}); the {} limit is {}.",
                name,
                human_size(len),
                t!(kind.label()),
                human_size(limit)
            ));
        }
        if total.saturating_add(len) > MAX_TOTAL_BYTES {
            return Err(tf!(
                "Attachments would exceed the {} total limit.",
                human_size(MAX_TOTAL_BYTES)
            ));
        }
        total += len;
        let is_text_doc = kind == MediaKind::Document && ext != "pdf";
        let needs_read = cloud || kind == MediaKind::Image || kind == MediaKind::Document;
        let bytes = if needs_read {
            std::fs::read(path).map_err(|e| tf!("{} could not be read: {}", name, e))?
        } else {
            Vec::new()
        };
        let mut thumbnail = None;
        if kind == MediaKind::Image && ext != "gif" {
            let image = image::load_from_memory(&bytes)
                .map_err(|_| tf!("{} could not be read as an image.", name))?;
            let rgba = image.to_rgba8();
            let thumb = image::imageops::thumbnail(&rgba, THUMB_MAX_EDGE, THUMB_MAX_EDGE);
            thumbnail = Some(Thumbnail {
                width: thumb.width(),
                height: thumb.height(),
                rgba: thumb.as_raw().clone(),
            });
        } else if kind == MediaKind::Document && ext == "pdf" && !bytes.starts_with(b"%PDF-") {
            return Err(tf!("{} is not a valid PDF file.", name));
        }
        let payload = if cloud {
            if is_text_doc {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|_| tf!("{} is not valid UTF-8 text.", name))?;
                AttachmentPayload::Text(text.to_string())
            } else {
                AttachmentPayload::Base64(crate::base64_util::encode(&bytes))
            }
        } else {
            if is_text_doc && std::str::from_utf8(&bytes).is_err() {
                return Err(tf!("{} is not valid UTF-8 text.", name));
            }
            AttachmentPayload::Path
        };
        out.push(Attachment {
            id: next_id(),
            meta: AttachmentMeta {
                name,
                mime: mime.to_string(),
                bytes: len,
                kind,
            },
            path: Some(path.clone()),
            payload,
            thumbnail,
            texture: None,
        });
    }
    Ok(out)
}

/// A compact human-readable byte size for attachment chips.
pub(crate) fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[0])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

/// Converts attachments into Claude-shaped transcript content blocks. Gemini's translator maps
/// the base64 `image`/`document`/`media` blocks to `inlineData` parts.
pub(crate) fn transcript_blocks<F: Fn(&str) -> String>(
    attachments: &[Attachment],
    redact: F,
) -> Result<Vec<Value>, String> {
    let mut out = Vec::with_capacity(attachments.len());
    for att in attachments {
        let block = match (&att.payload, att.meta.kind) {
            (AttachmentPayload::Base64(data), MediaKind::Image) => json!({
                "type": "image",
                "source": {"type": "base64", "media_type": att.meta.mime, "data": data},
            }),
            (AttachmentPayload::Base64(data), MediaKind::Video) => json!({
                "type": "media",
                "source": {"type": "base64", "media_type": att.meta.mime, "data": data},
            }),
            (AttachmentPayload::Base64(data), MediaKind::Document)
                if att.meta.mime == "application/pdf" =>
            {
                json!({
                    "type": "document",
                    "source": {"type": "base64", "media_type": "application/pdf", "data": data},
                })
            }
            (AttachmentPayload::Text(text), MediaKind::Document) => {
                let text = redact(text);
                json!({
                    "type": "text",
                    "text": format!("[Attached document: {}]\n{}", att.meta.name, text),
                })
            }
            _ => return Err(tf!("{} can't be sent to this model.", att.meta.name)),
        };
        out.push(block);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "umayu-media-{}-{}-{}",
            tag,
            std::process::id(),
            next_id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ollama_caps(vision: bool) -> OllamaCapabilities {
        OllamaCapabilities {
            tools: true,
            vision,
            thinking: false,
            context_length: None,
        }
    }

    #[test]
    fn capabilities_follow_backend_and_model() {
        let claude = capabilities(Backend::ClaudeApi, "claude-sonnet-5-5", None);
        assert!(claude.images && claude.documents && !claude.video);
        assert!(claude.any_media());

        let gemini = capabilities(Backend::GoogleApi, "gemini-2.5-flash", None);
        assert!(gemini.images && gemini.video && gemini.documents);
        let helium = capabilities(Backend::GoogleApi, "gemini-helium", None);
        assert!(helium.images && helium.video && helium.documents && helium.verified);
        let gemini4 = capabilities(Backend::GoogleApi, "gemini-4-carbon", None);
        assert!(gemini4.images && gemini4.video && gemini4.documents && gemini4.verified);
        assert!(capabilities(Backend::GoogleApi, "gemini-4-neon", None).video);
        assert!(capabilities(Backend::GoogleApi, "gemini-4-hydrogen", None).images);
        let unsupported = capabilities(Backend::GoogleApi, "gemini-4-live", None);
        assert!(!unsupported.any_media());
        assert!(!capabilities(Backend::GoogleApi, "gemini-4-live-translate", None).any_media());
        assert!(!capabilities(Backend::GoogleApi, "gemini-decision-2", None).any_media());
        assert!(!capabilities(Backend::GoogleApi, "lyria-4", None).any_media());
        assert!(!capabilities(Backend::GoogleApi, "gemini-embedding-001", None).any_media());
        assert!(!capabilities(Backend::GoogleApi, "veo-3.1-generate-preview", None).any_media());
        let unknown = capabilities(Backend::GoogleApi, "mystery-model", None);
        assert!(!unknown.any_media());

        let vision = capabilities(Backend::Ollama, "qwen2.5vl:7b", Some(&ollama_caps(true)));
        assert!(vision.images && vision.documents && !vision.video && vision.verified);
        let text = capabilities(Backend::Ollama, "qwen3:8b", Some(&ollama_caps(false)));
        assert!(!text.any_media());
        assert!(!capabilities(Backend::Ollama, "qwen3:8b", None).any_media());

        let opencode_claude = capabilities(Backend::OpenCode, "opencode/claude-sonnet-4", None);
        assert!(opencode_claude.images && opencode_claude.documents && !opencode_claude.video);
        let opencode_gemini = capabilities(Backend::OpenCode, "opencode/gemini-2.5-flash", None);
        assert!(opencode_gemini.images && opencode_gemini.video && opencode_gemini.documents);
        let free = capabilities(Backend::OpenCode, "opencode/deepseek-v4.1-flash-free", None);
        assert!(!free.any_media());
    }

    #[test]
    fn extension_rules_respect_capabilities() {
        let claude = capabilities(Backend::ClaudeApi, "claude-opus-5-5", None);
        assert!(accepts_extension(Backend::ClaudeApi, &claude, "png").is_some());
        assert!(accepts_extension(Backend::ClaudeApi, &claude, "pdf").is_some());
        assert!(accepts_extension(Backend::ClaudeApi, &claude, "mp4").is_none());
        assert!(accepts_extension(Backend::ClaudeApi, &claude, "exe").is_none());

        let gemini = capabilities(Backend::GoogleApi, "gemini-2.5-flash", None);
        assert!(accepts_extension(Backend::GoogleApi, &gemini, "mp4").is_some());
        assert!(accepts_extension(Backend::GoogleApi, &gemini, "pdf").is_some());
        assert!(accepts_extension(Backend::GoogleApi, &gemini, "png").is_some());

        let ollama = capabilities(Backend::Ollama, "llava:7b", Some(&ollama_caps(true)));
        assert!(accepts_extension(Backend::Ollama, &ollama, "png").is_some());
        assert!(accepts_extension(Backend::Ollama, &ollama, "txt").is_some());
        assert!(accepts_extension(Backend::Ollama, &ollama, "md").is_some());
        assert!(accepts_extension(Backend::Ollama, &ollama, "pdf").is_none());
        assert!(accepts_extension(Backend::Ollama, &ollama, "mp4").is_none());
        let supported = supported_extensions(Backend::Ollama, &ollama);
        assert!(supported.contains(&"png"));
        assert!(!supported.contains(&"mp4"));
    }

    #[test]
    fn validation_enforces_limits_and_encodes_media() {
        let dir = scratch_dir("validate");
        let png = dir.join("sample.png");
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([200, 40, 40, 255]));
        img.save(&png).unwrap();
        let claude = capabilities(Backend::ClaudeApi, "claude-opus-5-5", None);
        let loaded = validate_and_load(Backend::ClaudeApi, &claude, &[png.clone()], 0, 0).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].meta.kind, MediaKind::Image);
        assert_eq!(loaded[0].meta.mime, "image/png");
        assert!(loaded[0].thumbnail.is_some());
        assert!(matches!(
            &loaded[0].payload,
            AttachmentPayload::Base64(data) if !data.is_empty()
        ));
        let txt = dir.join("notes.txt");
        std::fs::write(&txt, "secret line").unwrap();
        let text = validate_and_load(Backend::ClaudeApi, &claude, &[txt], 0, 0).unwrap();
        assert!(matches!(
            &text[0].payload,
            AttachmentPayload::Text(value) if value == "secret line"
        ));
        let opencode = capabilities(Backend::OpenCode, "opencode/claude-sonnet-4", None);
        let local = validate_and_load(Backend::OpenCode, &opencode, &[png.clone()], 0, 0).unwrap();
        assert!(matches!(&local[0].payload, AttachmentPayload::Path));
        assert!(
            validate_and_load(
                Backend::ClaudeApi,
                &claude,
                &[png.clone()],
                MAX_ATTACHMENTS,
                0
            )
            .is_err()
        );
        assert!(
            validate_and_load(
                Backend::ClaudeApi,
                &claude,
                &[png.clone()],
                0,
                MAX_TOTAL_BYTES
            )
            .is_err()
        );
        let mp4 = dir.join("clip.mp4");
        std::fs::write(&mp4, b"tiny").unwrap();
        assert!(validate_and_load(Backend::ClaudeApi, &claude, &[mp4], 0, 0).is_err());
        let big = dir.join("big.png");
        let file = std::fs::File::create(&big).unwrap();
        file.set_len(MAX_IMAGE_BYTES + 1).unwrap();
        drop(file);
        assert!(validate_and_load(Backend::ClaudeApi, &claude, &[big], 0, 0).is_err());
        assert!(validate_and_load(Backend::ClaudeApi, &claude, &[dir.clone()], 0, 0).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transcript_blocks_serialize_for_claude_and_gemini() {
        let meta = |name: &str, mime: &str, kind: MediaKind, bytes: u64| AttachmentMeta {
            name: name.to_string(),
            mime: mime.to_string(),
            bytes,
            kind,
        };
        let att = |meta: AttachmentMeta, payload: AttachmentPayload| Attachment {
            id: next_id(),
            meta,
            path: None,
            payload,
            thumbnail: None,
            texture: None,
        };
        let attachments = vec![
            att(
                meta("chart.png", "image/png", MediaKind::Image, 3),
                AttachmentPayload::Base64("QUJD".into()),
            ),
            att(
                meta("notes.pdf", "application/pdf", MediaKind::Document, 4),
                AttachmentPayload::Base64("JVBERi0=".into()),
            ),
            att(
                meta("clip.mp4", "video/mp4", MediaKind::Video, 3),
                AttachmentPayload::Base64("AAAA".into()),
            ),
            att(
                meta("log.txt", "text/plain", MediaKind::Document, 12),
                AttachmentPayload::Text("file secret".into()),
            ),
        ];
        let blocks =
            transcript_blocks(&attachments, |text| text.replace("secret", "[redacted]")).unwrap();
        assert_eq!(blocks[0]["type"], "image");
        assert_eq!(blocks[0]["source"]["media_type"], "image/png");
        assert_eq!(blocks[0]["source"]["data"], "QUJD");
        assert_eq!(blocks[1]["type"], "document");
        assert_eq!(blocks[1]["source"]["media_type"], "application/pdf");
        assert_eq!(blocks[2]["type"], "media");
        assert_eq!(blocks[2]["source"]["media_type"], "video/mp4");
        assert_eq!(blocks[3]["type"], "text");
        let text = blocks[3]["text"].as_str().unwrap();
        assert!(text.contains("[redacted]"));
        assert!(!text.contains("secret"));

        let messages = vec![json!({"role": "user", "content": blocks})];
        let contents = crate::ask_gemini::to_contents(&messages, &std::collections::HashMap::new());
        assert_eq!(contents.len(), 1);
        let parts = contents[0]["parts"].as_array().unwrap();
        assert_eq!(parts[0]["inlineData"]["mimeType"], "image/png");
        assert_eq!(parts[0]["inlineData"]["data"], "QUJD");
        assert_eq!(parts[1]["inlineData"]["mimeType"], "application/pdf");
        assert_eq!(parts[2]["inlineData"]["mimeType"], "video/mp4");
        assert_eq!(parts[3]["text"], text);
    }
}
