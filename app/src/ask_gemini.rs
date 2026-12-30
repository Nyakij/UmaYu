//! Google Gemini API backend for the Ask tab.
//!
//! The same security posture as the Claude API backend: the key travels only in the
//! `x-goog-api-key` header (never in the URL), the transport is WinHTTP to
//! `generativelanguage.googleapis.com` over TLS, and every SSE chunk is parsed in memory.
//! Gemini's `functionDeclarations` are normalized from UmaYu's own tool registry, and the
//! Claude-shaped transcript in `ask.rs` is translated into Gemini `contents` on each request.

use std::collections::HashMap;
use std::sync::mpsc::Sender;

use serde_json::{Value, json};

use crate::ai_security::{
    AuthKind, DiscoveredGoogleModel, ProviderHost, SecretString, WinHttpCancelHandle,
};
use crate::ask::StreamEvent;

/// The model used when nothing is saved yet.
pub const DEFAULT_MODEL: &str = "gemini-helium";
const PATH_PREFIX: &str = "/v1beta/models/";
const PATH_SUFFIX: &str = ":streamGenerateContent?alt=sse";
const MAX_OUTPUT_TOKENS: u32 = 64000;

// ---------------------------------------------------------------------------
// Curated Google Gemini API model catalog (reviewed December 20, 2026).

/// Where a Google model sits in its release lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelLifecycle {
    /// Generally available and recommended for current API use.
    Active,
    /// Preview or experimental: callable now, subject to change.
    Preview,
    /// Deprecated or auto-routed by Google: still callable for a while, migration advised.
    Deprecated {
        since: &'static str,
        replacement: &'static str,
        auto_routed: bool,
    },
    /// Shut down on the API (HTTP 404): no longer callable.
    Retired {
        shutdown: &'static str,
        replacement: &'static str,
    },
    /// A non-chat Google API model (Live, image, video, TTS, embeddings, computer use).
    Specialized { capability: &'static str },
}

impl ModelLifecycle {
    /// Whether the model accepts `generateContent` requests, i.e. can answer in the Ask tab.
    pub fn is_chat(self) -> bool {
        !matches!(self, Self::Retired { .. } | Self::Specialized { .. })
    }
}

/// Which Gemini generation (or non-Gemini line) a model belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoogleModelFamily {
    Gemini4,
    Gemini3,
    Gemini25,
    Gemini20Legacy,
    Gemini1xLegacy,
    Specialized,
}

impl GoogleModelFamily {
    /// The family label shown in the Settings model directory.
    pub fn label(self) -> &'static str {
        match self {
            Self::Gemini4 => "Gemini 4 & Helium",
            Self::Gemini3 => "Gemini 3",
            Self::Gemini25 => "Gemini 2.5",
            Self::Gemini20Legacy => "Gemini 2.0 (legacy)",
            Self::Gemini1xLegacy => "Gemini 1.x (legacy)",
            Self::Specialized => "Specialized",
        }
    }
}

/// One curated catalog entry: the model ID, its display name and its lifecycle.
pub struct GoogleModelSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub lifecycle: ModelLifecycle,
}

/// The verified December 20, 2026 baseline catalog, newest family first.
pub const CATALOG: &[GoogleModelSpec] = &[
    // Gemini 4 & Helium.
    GoogleModelSpec {
        id: "gemini-helium",
        label: "Gemini Helium",
        lifecycle: ModelLifecycle::Active,
    },
    GoogleModelSpec {
        id: "gemini-4-carbon",
        label: "Gemini 4 Carbon",
        lifecycle: ModelLifecycle::Active,
    },
    GoogleModelSpec {
        id: "gemini-4-neon",
        label: "Gemini 4 Neon",
        lifecycle: ModelLifecycle::Active,
    },
    GoogleModelSpec {
        id: "gemini-4-hydrogen",
        label: "Gemini 4 Hydrogen",
        lifecycle: ModelLifecycle::Active,
    },
    GoogleModelSpec {
        id: "gemini-4-live",
        label: "Gemini 4 Live",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Live API",
        },
    },
    GoogleModelSpec {
        id: "gemini-4-live-translate",
        label: "Gemini 4 Live Translate",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Live API",
        },
    },
    GoogleModelSpec {
        id: "gemini-4-argon",
        label: "Gemini 4 Argon",
        lifecycle: ModelLifecycle::Deprecated {
            since: "2026-12-15",
            replacement: "gemini-4-carbon",
            auto_routed: true,
        },
    },
    // Gemini 3 / 3.x.
    GoogleModelSpec {
        id: "gemini-3.8-flash",
        label: "Gemini 3.8 Flash",
        lifecycle: ModelLifecycle::Active,
    },
    GoogleModelSpec {
        id: "gemini-3.5-flash-lite",
        label: "Gemini 3.5 Flash Lite",
        lifecycle: ModelLifecycle::Active,
    },
    GoogleModelSpec {
        id: "gemini-3.1-flash-lite",
        label: "Gemini 3.1 Flash Lite",
        lifecycle: ModelLifecycle::Active,
    },
    GoogleModelSpec {
        id: "gemini-3.1-pro-preview",
        label: "Gemini 3.1 Pro (Preview)",
        lifecycle: ModelLifecycle::Preview,
    },
    GoogleModelSpec {
        id: "gemini-3.1-flash-lite-preview",
        label: "Gemini 3.1 Flash Lite (Preview)",
        lifecycle: ModelLifecycle::Preview,
    },
    GoogleModelSpec {
        id: "gemini-3-flash-preview",
        label: "Gemini 3 Flash (Preview)",
        lifecycle: ModelLifecycle::Preview,
    },
    GoogleModelSpec {
        id: "gemini-3.7-flash",
        label: "Gemini 3.7 Flash",
        lifecycle: ModelLifecycle::Deprecated {
            since: "2026-12",
            replacement: "gemini-3.8-flash",
            auto_routed: true,
        },
    },
    GoogleModelSpec {
        id: "gemini-3.6-flash",
        label: "Gemini 3.6 Flash",
        lifecycle: ModelLifecycle::Deprecated {
            since: "2026-12",
            replacement: "gemini-3.8-flash",
            auto_routed: true,
        },
    },
    GoogleModelSpec {
        id: "gemini-3-pro-preview",
        label: "Gemini 3 Pro (Preview)",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2026-03",
            replacement: "gemini-3.1-pro-preview",
        },
    },
    GoogleModelSpec {
        id: "gemini-3-pro-image",
        label: "Gemini 3 Pro Image",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Image",
        },
    },
    GoogleModelSpec {
        id: "gemini-3.1-flash-image",
        label: "Gemini 3.1 Flash Image",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Image",
        },
    },
    GoogleModelSpec {
        id: "gemini-3.8-live",
        label: "Gemini 3.8 Live",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Live API",
        },
    },
    GoogleModelSpec {
        id: "gemini-3.1-flash-live-preview",
        label: "Gemini 3.1 Flash Live (Preview)",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Live API",
        },
    },
    GoogleModelSpec {
        id: "gemini-3.1-flash-tts-preview",
        label: "Gemini 3.1 Flash TTS (Preview)",
        lifecycle: ModelLifecycle::Specialized { capability: "TTS" },
    },
    // Gemini 2.5.
    GoogleModelSpec {
        id: "gemini-2.5-pro",
        label: "Gemini 2.5 Pro",
        lifecycle: ModelLifecycle::Deprecated {
            since: "2026-12-01",
            replacement: "gemini-3.8-flash",
            auto_routed: true,
        },
    },
    GoogleModelSpec {
        id: "gemini-2.5-flash",
        label: "Gemini 2.5 Flash",
        lifecycle: ModelLifecycle::Deprecated {
            since: "2026-12-01",
            replacement: "gemini-3.5-flash-lite",
            auto_routed: true,
        },
    },
    GoogleModelSpec {
        id: "gemini-2.5-flash-lite",
        label: "Gemini 2.5 Flash Lite",
        lifecycle: ModelLifecycle::Deprecated {
            since: "2026-12",
            replacement: "gemini-3.5-flash-lite",
            auto_routed: false,
        },
    },
    GoogleModelSpec {
        id: "gemini-2.5-computer-use-preview",
        label: "Gemini 2.5 Computer Use (Preview)",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Computer use",
        },
    },
    GoogleModelSpec {
        id: "gemini-2.5-flash-preview-tts",
        label: "Gemini 2.5 Flash TTS (Preview)",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2026-12-18",
            replacement: "gemini-3.1-flash-tts-preview",
        },
    },
    GoogleModelSpec {
        id: "gemini-2.5-pro-preview-tts",
        label: "Gemini 2.5 Pro TTS (Preview)",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2026-12-18",
            replacement: "gemini-3.1-flash-tts-preview",
        },
    },
    // Retired / shut down on the API.
    GoogleModelSpec {
        id: "gemini-2.0-flash",
        label: "Gemini 2.0 Flash",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2026-06-01",
            replacement: "gemini-3.5-flash-lite",
        },
    },
    GoogleModelSpec {
        id: "gemini-2.0-flash-lite",
        label: "Gemini 2.0 Flash Lite",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2026-06-01",
            replacement: "gemini-3.5-flash-lite",
        },
    },
    GoogleModelSpec {
        id: "gemini-2.0-flash-exp",
        label: "Gemini 2.0 Flash Exp",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2026-06-01",
            replacement: "gemini-3.8-flash",
        },
    },
    GoogleModelSpec {
        id: "gemini-1.5-pro",
        label: "Gemini 1.5 Pro",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2025",
            replacement: "gemini-3.8-flash",
        },
    },
    GoogleModelSpec {
        id: "gemini-1.5-flash",
        label: "Gemini 1.5 Flash",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2025",
            replacement: "gemini-3.5-flash-lite",
        },
    },
    GoogleModelSpec {
        id: "gemini-1.5-flash-8b",
        label: "Gemini 1.5 Flash 8B",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2025",
            replacement: "gemini-3.5-flash-lite",
        },
    },
    GoogleModelSpec {
        id: "gemini-1.0-pro",
        label: "Gemini 1.0 Pro",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2025",
            replacement: "gemini-3.8-flash",
        },
    },
    GoogleModelSpec {
        id: "gemini-pro",
        label: "Gemini Pro",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2025",
            replacement: "gemini-3.8-flash",
        },
    },
    GoogleModelSpec {
        id: "gemini-pro-vision",
        label: "Gemini Pro Vision",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2025",
            replacement: "gemini-3.8-flash",
        },
    },
    // Embeddings, decisions, and media generation.
    GoogleModelSpec {
        id: "gemini-decision-2",
        label: "Gemini Decision 2",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Decisions API",
        },
    },
    GoogleModelSpec {
        id: "gemini-decision-1",
        label: "Gemini Decision 1",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Decisions API",
        },
    },
    GoogleModelSpec {
        id: "lyria-4",
        label: "Lyria 4",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Audio",
        },
    },
    GoogleModelSpec {
        id: "lyria-realtime-exp",
        label: "Lyria Realtime (Exp)",
        lifecycle: ModelLifecycle::Retired {
            shutdown: "2026-12",
            replacement: "lyria-4",
        },
    },
    GoogleModelSpec {
        id: "gemini-embedding-001",
        label: "Gemini Embedding 001",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Embeddings",
        },
    },
    GoogleModelSpec {
        id: "text-embedding-004",
        label: "Text Embedding 004",
        lifecycle: ModelLifecycle::Deprecated {
            since: "2025-10",
            replacement: "gemini-embedding-001",
            auto_routed: false,
        },
    },
    GoogleModelSpec {
        id: "imagen-4.0-generate-001",
        label: "Imagen 4 Generate",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Image",
        },
    },
    GoogleModelSpec {
        id: "veo-3.1-generate-preview",
        label: "Veo 3.1 Generate (Preview)",
        lifecycle: ModelLifecycle::Specialized {
            capability: "Video",
        },
    },
];

/// The curated catalog entry for `id`, when it is a curated model.
pub fn catalog_spec(id: &str) -> Option<&'static GoogleModelSpec> {
    let id = id.strip_prefix("models/").unwrap_or(id);
    CATALOG.iter().find(|spec| spec.id == id)
}

/// A display label for a model ID: the curated name, or the ID itself.
pub fn model_label(id: &str) -> String {
    let id = id.strip_prefix("models/").unwrap_or(id);
    catalog_spec(id).map_or_else(|| id.to_string(), |spec| spec.label.to_string())
}

/// Which product family a model ID belongs to, inferred from its name.
fn family_for(id: &str) -> GoogleModelFamily {
    let id = id.strip_prefix("models/").unwrap_or(id);
    if id.starts_with("gemini-4") || id.starts_with("gemini-helium") {
        GoogleModelFamily::Gemini4
    } else if id.starts_with("gemini-3") {
        GoogleModelFamily::Gemini3
    } else if id.starts_with("gemini-2.5") {
        GoogleModelFamily::Gemini25
    } else if id.starts_with("gemini-2.0") {
        GoogleModelFamily::Gemini20Legacy
    } else if id.starts_with("gemini-1") || id == "gemini-pro" || id == "gemini-pro-vision" {
        GoogleModelFamily::Gemini1xLegacy
    } else {
        GoogleModelFamily::Specialized
    }
}

/// Which `thinkingConfig` wire format a Gemini model family accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeminiThinkingStyle {
    /// Gemini 4, Gemini Helium, and Gemini 3 models use `thinkingLevel`.
    Level { supports_minimal: bool },
    /// Gemini 2.5 models use `thinkingBudget`.
    Budget { supports_zero: bool },
    /// Legacy or specialized models that do not accept `thinkingConfig`.
    None,
}

fn is_non_chat_model(clean: &str) -> bool {
    [
        "image",
        "tts",
        "audio",
        "embedding",
        "live",
        "veo",
        "imagen",
        "lyria",
        "decision",
        "computer-use",
    ]
    .iter()
    .any(|kw| clean.contains(kw))
}

/// Returns the `thinkingConfig` style expected by `id`.
pub fn thinking_style(id: &str) -> GeminiThinkingStyle {
    let clean = id
        .strip_prefix("models/")
        .unwrap_or(id)
        .to_ascii_lowercase();
    if is_non_chat_model(&clean) {
        return GeminiThinkingStyle::None;
    }
    if clean.starts_with("gemini-helium") {
        GeminiThinkingStyle::Level {
            supports_minimal: true,
        }
    } else if clean.starts_with("gemini-4") {
        GeminiThinkingStyle::Level {
            supports_minimal: false,
        }
    } else if clean.starts_with("gemini-3") {
        GeminiThinkingStyle::Level {
            supports_minimal: clean.contains("flash"),
        }
    } else if clean.starts_with("gemini-2.5") {
        GeminiThinkingStyle::Budget {
            supports_zero: clean.starts_with("gemini-2.5-flash"),
        }
    } else {
        GeminiThinkingStyle::None
    }
}

/// Whether a Gemini model ID supports native `thinkingConfig` reasoning.
pub fn model_supports_native_thinking(id: &str) -> bool {
    !matches!(thinking_style(id), GeminiThinkingStyle::None)
}

/// Builds the model-appropriate `thinkingConfig` object, or `None` when omitted.
pub fn build_thinking_config(
    model: &str,
    thinking: GeminiThinkingRequest,
    include_thoughts_flag: bool,
) -> Option<Value> {
    let mut cfg = match (thinking_style(model), thinking) {
        (GeminiThinkingStyle::Level { .. }, GeminiThinkingRequest::Enabled(depth)) => {
            json!({"thinkingLevel": crate::ai_thinking::gemini_thinking_level(depth)})
        }
        (
            GeminiThinkingStyle::Level {
                supports_minimal: true,
            },
            GeminiThinkingRequest::Disabled,
        ) => json!({"thinkingLevel": "minimal"}),
        (GeminiThinkingStyle::Budget { .. }, GeminiThinkingRequest::Enabled(depth)) => {
            json!({"thinkingBudget": crate::ai_thinking::gemini_budget(depth)})
        }
        (
            GeminiThinkingStyle::Budget {
                supports_zero: true,
            },
            GeminiThinkingRequest::Disabled,
        ) => json!({"thinkingBudget": 0}),
        _ => return None,
    };
    if include_thoughts_flag {
        cfg["includeThoughts"] = json!(matches!(thinking, GeminiThinkingRequest::Enabled(_)));
    }
    Some(cfg)
}

/// Detects HTTP 400 responses indicating a Gemini endpoint rejected `thinkingConfig`.
pub fn gemini_rejected_thinking_config(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "thinkingconfig",
        "thinking_config",
        "thinkingbudget",
        "thinking_budget",
        "thinkinglevel",
        "thinking_level",
        "thinking level",
        "thinking mode",
        "thinking is not supported",
        "does not support thinking",
        "includethoughts",
        "include_thoughts",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Detects HTTP 400 responses indicating a Gemini endpoint rejected combining `google_search`
/// with `functionDeclarations` or `responseMimeType: "application/json"`.
pub fn gemini_rejected_combined_search(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    [
        "google_search",
        "googlesearch",
        "grounding",
        "tool use with function calling",
        "function calling",
        "cannot be combined",
        "cannot use both",
        "search tool",
        "multiple tools",
        "built-in tool",
        "builtin tool",
        "search grounding",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Extracts unique, URL-validated `WebSource` entries from `candidates[0].groundingMetadata`.
pub fn extract_grounding_sources(value: &Value) -> Vec<crate::ai_search::WebSource> {
    let mut out = Vec::new();
    let Some(chunks) = value
        .pointer("/candidates/0/groundingMetadata/groundingChunks")
        .and_then(Value::as_array)
    else {
        return out;
    };
    for chunk in chunks {
        let Some(web) = chunk.get("web") else {
            continue;
        };
        let url = web["uri"].as_str().unwrap_or_default().trim();
        if url.is_empty() {
            continue;
        }
        let title = web["title"].as_str().unwrap_or(url).trim();
        out.push(crate::ai_search::WebSource {
            title: title.to_string(),
            url: url.to_string(),
        });
    }
    crate::ai_search::cap_display_sources(out)
}

/// The capability tag for a non-chat model discovered live from the API.
fn capability_for(methods: &[String]) -> &'static str {
    if methods.iter().any(|m| m == "bidiGenerateContent") {
        "Live API"
    } else if methods.iter().any(|m| m.contains("embed")) {
        "Embeddings"
    } else if methods.iter().any(|m| m.contains("Image")) {
        "Image"
    } else if methods.iter().any(|m| m.contains("Video")) {
        "Video"
    } else {
        "Other API"
    }
}

/// A catalog entry with any live API details merged in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedGoogleModel {
    pub id: String,
    pub label: String,
    pub family: GoogleModelFamily,
    pub lifecycle: ModelLifecycle,
    pub description: String,
    pub input_token_limit: Option<u64>,
    pub output_token_limit: Option<u64>,
    /// `None` until a key is verified; then `Some(true)` when the key listed the model.
    pub live: Option<bool>,
}

impl ResolvedGoogleModel {
    /// Whether this model can be selected for Ask chat requests.
    pub fn is_chat(&self) -> bool {
        self.lifecycle.is_chat()
    }
}

/// Fuses the curated December 2026 catalog with live `/v1beta/models` discovery results:
/// live limits, descriptions and availability enrich matching entries, and any model the
/// catalog does not know yet is appended so future releases appear without a code change.
pub fn merged_catalog(
    discovered: &[DiscoveredGoogleModel],
    verified: bool,
) -> Vec<ResolvedGoogleModel> {
    let mut out: Vec<ResolvedGoogleModel> = CATALOG
        .iter()
        .map(|spec| {
            let found = discovered.iter().find(|d| d.id == spec.id);
            ResolvedGoogleModel {
                id: spec.id.to_string(),
                label: spec.label.to_string(),
                family: family_for(spec.id),
                lifecycle: spec.lifecycle,
                description: found.map(|d| d.description.clone()).unwrap_or_default(),
                input_token_limit: found.and_then(|d| d.input_token_limit),
                output_token_limit: found.and_then(|d| d.output_token_limit),
                live: verified.then(|| found.is_some()),
            }
        })
        .collect();
    for model in discovered {
        if out.iter().any(|r| r.id == model.id) {
            continue;
        }
        let chat = model.supports("generateContent");
        let lifecycle = if chat {
            ModelLifecycle::Active
        } else {
            ModelLifecycle::Specialized {
                capability: capability_for(&model.supported_methods),
            }
        };
        out.push(ResolvedGoogleModel {
            id: model.id.clone(),
            label: if model.display_name.is_empty() {
                model.id.clone()
            } else {
                model.display_name.clone()
            },
            family: family_for(&model.id),
            lifecycle,
            description: model.description.clone(),
            input_token_limit: model.input_token_limit,
            output_token_limit: model.output_token_limit,
            live: Some(true),
        });
    }
    out
}

/// Checks a model ID before it goes into a URL path: only ASCII letters, digits and `-._`, with
/// an optional `models/` prefix stripped.
pub fn sanitize_model(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let id = trimmed.strip_prefix("models/").unwrap_or(trimmed);
    let ok = !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'));
    if !ok {
        return Err(tf!("Not a usable Gemini model id: {}", raw));
    }
    Ok(id.to_string())
}

/// The streaming endpoint path for `model`.
pub fn request_path(model: &str) -> Result<String, String> {
    let id = sanitize_model(model)?;
    Ok(format!("{PATH_PREFIX}{id}{PATH_SUFFIX}"))
}

// ---------------------------------------------------------------------------
// Tool schema conversion.

/// Every UmaYu tool as Gemini `functionDeclarations`, optionally omitting the client
/// `web_search` tool when native `google_search` grounding is attached.
pub fn function_declarations_for(exclude_web_search: bool) -> Value {
    let declarations: Vec<Value> = crate::agent::registry()
        .iter()
        .filter(|s| !(exclude_web_search && s.name == "web_search"))
        .map(|s| {
            let mut declaration = json!({"name": s.name, "description": s.description});
            if let Some(parameters) = gemini_parameters(&s.schema) {
                declaration["parameters"] = parameters;
            }
            declaration
        })
        .collect();
    json!([{"functionDeclarations": declarations}])
}

/// Every UmaYu tool as Gemini `functionDeclarations`.
#[cfg(test)]
pub fn function_declarations() -> Value {
    function_declarations_for(false)
}

/// Returns true when a schema represents an open object with no declared `properties`
/// (e.g., an `additionalProperties`-only dictionary).
fn is_open_object_schema(schema: &Value) -> bool {
    schema["type"].as_str() == Some("object")
        && schema
            .get("properties")
            .and_then(Value::as_object)
            .is_none_or(serde_json::Map::is_empty)
}

/// Top-level `parameters` for a tool: omitted when the tool takes no arguments.
fn gemini_parameters(schema: &Value) -> Option<Value> {
    if is_open_object_schema(schema) {
        return None;
    }
    let out = gemini_schema(schema);
    if is_open_object_schema(&out) {
        None
    } else {
        Some(out)
    }
}

fn append_description(existing: Option<&str>, extra: &str) -> String {
    match existing.map(str::trim).filter(|s| !s.is_empty()) {
        Some(base) => format!("{base} {extra}"),
        None => extra.to_string(),
    }
}

/// Formats a non-string JSON Schema `enum` array as a compact hint for `description`.
fn format_allowed_values(values: &[Value]) -> String {
    values
        .iter()
        .map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Recursively keeps only the OpenAPI-subset keywords Gemini accepts: `type`, `description`,
/// `enum` (strings only), `properties`, `required`, `items`.
///
/// Gemini rejects non-string `enum` values (`TYPE_STRING`) and nested `object` schemas with
/// empty `properties`. Those are encoded in `description` (and open objects travel as JSON
/// strings, unwrapped back to objects in `GeminiAcc::apply_part`). Local `agent::validate`
/// continues enforcing the full JSON Schema.
pub fn gemini_schema(schema: &Value) -> Value {
    match schema["type"].as_str() {
        Some("object") => {
            let mut props = serde_json::Map::new();
            if let Some(map) = schema["properties"].as_object() {
                for (key, value) in map {
                    props.insert(key.clone(), gemini_schema(value));
                }
            }
            if props.is_empty() {
                // Gemini OpenAPI Schema rejects nested OBJECT types with empty properties.
                let desc = append_description(
                    schema["description"].as_str(),
                    r#"(JSON object string, e.g. {"key": "value"})"#,
                );
                return json!({"type": "string", "description": desc});
            }
            let mut out = serde_json::Map::new();
            out.insert("type".into(), json!("object"));
            if let Some(d) = schema["description"].as_str() {
                out.insert("description".into(), json!(d));
            }
            out.insert("properties".into(), Value::Object(props));
            if let Some(required) = schema["required"].as_array() {
                let required: Vec<Value> = required
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| json!(s)))
                    .collect();
                if !required.is_empty() {
                    out.insert("required".into(), Value::Array(required));
                }
            }
            Value::Object(out)
        }
        Some("array") => {
            let mut out = serde_json::Map::new();
            out.insert("type".into(), json!("array"));
            if let Some(d) = schema["description"].as_str() {
                out.insert("description".into(), json!(d));
            }
            let items = if schema["items"].is_object() {
                gemini_schema(&schema["items"])
            } else {
                json!({"type": "string"})
            };
            out.insert("items".into(), items);
            Value::Object(out)
        }
        Some(other) => {
            let mut out = serde_json::Map::new();
            out.insert("type".into(), json!(other));
            let mut desc = schema["description"].as_str().map(str::to_string);
            if let Some(values) = schema["enum"].as_array() {
                if other == "string" && values.iter().all(Value::is_string) {
                    out.insert("enum".into(), Value::Array(values.clone()));
                } else if !values.is_empty() {
                    let hint = format!("Allowed values: {}", format_allowed_values(values));
                    desc = Some(append_description(desc.as_deref(), &hint));
                }
            }
            if let Some(d) = desc {
                out.insert("description".into(), json!(d));
            }
            Value::Object(out)
        }
        None => {
            let mut out = serde_json::Map::new();
            if let Some(d) = schema["description"].as_str() {
                out.insert("description".into(), json!(d));
            }
            Value::Object(out)
        }
    }
}

/// Decodes JSON-object strings back into `Value::Object` wherever the tool schema expects
/// an open object (no declared `properties`).
fn unwrap_open_object_args(schema: &Value, value: &mut Value) {
    if is_open_object_schema(schema) {
        if let Some(raw) = value.as_str()
            && let Ok(parsed @ Value::Object(_)) = serde_json::from_str::<Value>(raw)
        {
            *value = parsed;
        }
        return;
    }
    match (schema["type"].as_str(), value) {
        (Some("object"), Value::Object(map)) => {
            if let Some(props) = schema["properties"].as_object() {
                for (key, prop_schema) in props {
                    if let Some(prop_val) = map.get_mut(key) {
                        unwrap_open_object_args(prop_schema, prop_val);
                    }
                }
            }
        }
        (Some("array"), Value::Array(items)) => {
            let item_schema = &schema["items"];
            if item_schema.is_object() {
                for item in items {
                    unwrap_open_object_args(item_schema, item);
                }
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Transcript translation.

/// Translates the Claude-shaped transcript in `ask.rs` into Gemini `contents`.
///
/// Thinking blocks are skipped, `tool_use` becomes `functionCall` (with its preserved thought
/// signature when present) and `tool_result` becomes a `functionResponse` named after the call
/// that produced it. Consecutive same-role turns merge into one content entry.
pub fn to_contents(messages: &[Value], signatures: &HashMap<String, String>) -> Vec<Value> {
    let mut names: HashMap<String, String> = HashMap::new();
    let mut out: Vec<Value> = Vec::new();
    for message in messages {
        let role = match message["role"].as_str() {
            Some("assistant") => "model",
            _ => "user",
        };
        let mut parts: Vec<Value> = Vec::new();
        if let Some(blocks) = message["content"].as_array() {
            for block in blocks {
                match block["type"].as_str().unwrap_or_default() {
                    "text" => {
                        if let Some(text) = block["text"].as_str().filter(|t| !t.is_empty()) {
                            parts.push(json!({"text": text}));
                        }
                    }
                    "tool_use" => {
                        let id = block["id"].as_str().unwrap_or_default().to_string();
                        let name = block["name"].as_str().unwrap_or_default().to_string();
                        names.insert(id.clone(), name.clone());
                        let args = if block["input"].is_object() {
                            block["input"].clone()
                        } else {
                            json!({})
                        };
                        let mut part = json!({"functionCall": {"name": name, "args": args}});
                        if let Some(signature) = signatures.get(&id) {
                            part["thoughtSignature"] = json!(signature);
                        }
                        parts.push(part);
                    }
                    "tool_result" => {
                        let id = block["tool_use_id"].as_str().unwrap_or_default();
                        let name = names.get(id).cloned().unwrap_or_else(|| "tool".to_string());
                        let content = match &block["content"] {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        };
                        let response = if block["is_error"] == true {
                            json!({"error": content})
                        } else {
                            json!({"result": content})
                        };
                        parts.push(json!({
                            "functionResponse": {"name": name, "response": response}
                        }));
                    }
                    "image" | "document" | "media" => {
                        if let Some(part) = inline_part(block) {
                            parts.push(part);
                        }
                    }
                    _ => {}
                }
            }
        }
        if parts.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(last) if last["role"].as_str() == Some(role) => {
                if let Some(existing) = last["parts"].as_array_mut() {
                    existing.extend(parts);
                }
            }
            _ => out.push(json!({"role": role, "parts": parts})),
        }
    }
    out
}

/// Maps an attachment block with a base64 source to a Gemini `inlineData` part.
fn inline_part(block: &Value) -> Option<Value> {
    let source = &block["source"];
    if source["type"].as_str() != Some("base64") {
        return None;
    }
    let media_type = source["media_type"].as_str()?;
    let data = source["data"].as_str().filter(|data| !data.is_empty())?;
    Some(json!({"inlineData": {"mimeType": media_type, "data": data}}))
}

/// How to configure Gemini `thinkingConfig` on a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeminiThinkingRequest {
    /// Enable native thoughts with the budget for the selected depth.
    Enabled(crate::ai_thinking::ThinkingDepth),
    /// Explicitly disable thinking (`thinkingBudget: 0`, `includeThoughts: false`) on models that allow it.
    Disabled,
    /// Omit `thinkingConfig` entirely (non-thinking models or fallback).
    Omit,
}

/// The full `streamGenerateContent` request body without explicit `thinkingConfig`.
#[cfg(test)]
pub fn request_body(
    system: &str,
    messages: &[Value],
    signatures: &HashMap<String, String>,
) -> Value {
    request_body_with_thinking(system, messages, signatures, GeminiThinkingRequest::Omit)
}

/// The full `streamGenerateContent` request body with optional native thinking config.
#[cfg(test)]
pub fn request_body_with_thinking(
    system: &str,
    messages: &[Value],
    signatures: &HashMap<String, String>,
    thinking: GeminiThinkingRequest,
) -> Value {
    request_body_with_options(
        system,
        messages,
        signatures,
        "gemini-2.5-flash",
        thinking,
        false,
    )
}

/// The full `streamGenerateContent` request body with model-aware `thinkingConfig` and optional
/// Google Search grounding.
pub fn request_body_with_options(
    system: &str,
    messages: &[Value],
    signatures: &HashMap<String, String>,
    model: &str,
    thinking: GeminiThinkingRequest,
    use_google_search: bool,
) -> Value {
    let mut generation = json!({"maxOutputTokens": MAX_OUTPUT_TOKENS});
    if let Some(cfg) = build_thinking_config(model, thinking, true) {
        generation["thinkingConfig"] = cfg;
    }
    let mut tools = function_declarations_for(use_google_search);
    if use_google_search && let Some(arr) = tools.as_array_mut() {
        arr.push(json!({"google_search": {}}));
    }
    json!({
        "systemInstruction": {"parts": [{"text": system}]},
        "contents": to_contents(messages, signatures),
        "tools": tools,
        "generationConfig": generation,
    })
}

/// Removes `{"google_search": {}}` from a request body's `tools` array and restores the client
/// `web_search` function declaration; returns true if `google_search` was present.
fn fallback_strip_google_search(body: &mut Value) -> bool {
    let has_google_search = body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|entry| entry.get("google_search").is_some()));
    if !has_google_search {
        return false;
    }
    body["tools"] = function_declarations_for(false);
    true
}

/// Runs a standalone non-streaming grounded Google Search call (without `functionDeclarations`)
/// used as an automatic fallback when a Gemini model rejects combining native search with tools.
pub fn grounded_search(
    query: &str,
    lang: crate::lang::Lang,
    key: &SecretString,
    model: &str,
    privacy: &crate::ai_security::PrivacyOptions,
    cancel: &WinHttpCancelHandle,
) -> Result<(String, Vec<crate::ai_search::WebSource>), String> {
    let clean_query = crate::ai_search::sanitize_search_query(query, privacy);
    if clean_query.is_empty() {
        return Err("Search query is empty after privacy scrubbing.".into());
    }
    let id = sanitize_model(model)?;
    let path = format!("{PATH_PREFIX}{id}:generateContent");
    let sys = match lang {
        crate::lang::Lang::Vi => {
            "Tra cứu web và tóm tắt ngắn gọn các thông tin chính xác liên quan đến câu hỏi Uma Musume Global. Chỉ nêu dữ kiện có nguồn."
        }
        crate::lang::Lang::En => {
            "Search the web and provide a concise factual summary relevant to the Uma Musume Global query. Stick strictly to sourced facts."
        }
    };
    let body = json!({
        "systemInstruction": {"parts": [{"text": sys}]},
        "contents": [{"role": "user", "parts": [{"text": clean_query}]}],
        "tools": [{"google_search": {}}],
        "generationConfig": {"maxOutputTokens": 1024},
    });
    let request = crate::ai_security::Request {
        host: ProviderHost::Google,
        path,
        body: Some(body.to_string()),
        auth: AuthKind::GoogleApiKey(key.clone()),
        betas: Vec::new(),
        extra_headers: Vec::new(),
    };
    let (response, raw) = crate::ai_security::fetch(request, cancel)?;
    if !response.ok() {
        let message = serde_json::from_str::<Value>(&raw)
            .ok()
            .and_then(|v| v["error"]["message"].as_str().map(String::from))
            .unwrap_or_else(|| format!("HTTP {}", response.status));
        return Err(crate::ai_security::redact_secrets(&message));
    }
    let parsed: Value =
        serde_json::from_str(&raw).map_err(|e| format!("Invalid Gemini search JSON: {e}"))?;
    let mut text = String::new();
    if let Some(parts) = parsed
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
    {
        for part in parts {
            if part["thought"].as_bool() == Some(true) {
                continue;
            }
            if let Some(t) = part["text"].as_str() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(t);
            }
        }
    }
    let sources = extract_grounding_sources(&parsed);
    Ok((crate::ai_security::redact_secrets(text.trim()), sources))
}

// ---------------------------------------------------------------------------
// SSE accumulation.

#[derive(Default)]
struct UsageTotals {
    prompt: u64,
    cached: u64,
    candidates: u64,
    thoughts: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Text,
    Thought,
}

/// Accumulates Gemini SSE chunks into the same message shape the Ask tab already consumes.
#[derive(Default)]
pub struct GeminiAcc {
    blocks: Vec<Value>,
    open: Option<(usize, BlockKind)>,
    usage: UsageTotals,
    model: String,
    finish_reason: String,
    saw_tool: bool,
    invalid: serde_json::Map<String, Value>,
    signatures: serde_json::Map<String, Value>,
    error: Option<String>,
    next_call: u64,
    nonce: String,
    seen_sources: Vec<String>,
}

impl GeminiAcc {
    pub fn new() -> Self {
        Self {
            nonce: crate::ai_security::random_hex(6),
            ..Default::default()
        }
    }

    /// Apply one SSE `data:` payload, returning the UI events it produced.
    pub fn apply(&mut self, data: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if let Some(error) = data.get("error") {
            let message = error["message"]
                .as_str()
                .unwrap_or(t!("The API reported an error."))
                .to_string();
            self.error = Some(message);
            return out;
        }
        if let Some(model) = data["modelVersion"].as_str().filter(|m| !m.is_empty()) {
            self.model = model.to_string();
        }
        if let Some(metadata) = data["usageMetadata"].as_object() {
            if let Some(n) = metadata.get("promptTokenCount").and_then(Value::as_u64) {
                self.usage.prompt = n;
            }
            if let Some(n) = metadata
                .get("cachedContentTokenCount")
                .and_then(Value::as_u64)
            {
                self.usage.cached = n;
            }
            if let Some(n) = metadata.get("candidatesTokenCount").and_then(Value::as_u64) {
                self.usage.candidates = n;
            }
            if let Some(n) = metadata.get("thoughtsTokenCount").and_then(Value::as_u64) {
                self.usage.thoughts = n;
            }
        }
        if let Some(reason) = data["promptFeedback"]["blockReason"].as_str() {
            self.finish_reason = format!("BLOCKED_{reason}");
        }
        if let Some(candidate) = data["candidates"].as_array().and_then(|c| c.first()) {
            if let Some(reason) = candidate["finishReason"].as_str() {
                self.finish_reason = reason.to_string();
            }
            if let Some(parts) = candidate["content"]["parts"].as_array() {
                for part in parts {
                    self.apply_part(part, &mut out);
                }
            }
            let fresh: Vec<crate::ai_search::WebSource> = extract_grounding_sources(data)
                .into_iter()
                .filter(|s| {
                    if self.seen_sources.iter().any(|u| u == &s.url) {
                        false
                    } else {
                        self.seen_sources.push(s.url.clone());
                        true
                    }
                })
                .collect();
            if !fresh.is_empty() {
                out.push(StreamEvent::Sources(fresh));
            }
        }
        out
    }

    fn apply_part(&mut self, part: &Value, out: &mut Vec<StreamEvent>) {
        if let Some(call) = part.get("functionCall").filter(|v| v.is_object()) {
            self.open = None;
            let name = call["name"].as_str().unwrap_or_default().to_string();
            let id = call["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    let id = format!("g{}_{}", self.nonce, self.next_call);
                    self.next_call += 1;
                    id
                });
            let args_ok = call.get("args").is_none_or(Value::is_object);
            let mut input = if args_ok {
                call.get("args").cloned().unwrap_or_else(|| json!({}))
            } else {
                json!({})
            };
            if args_ok && let Some(spec) = crate::agent::find(&name) {
                unwrap_open_object_args(&spec.schema, &mut input);
            }
            if !args_ok {
                self.invalid
                    .insert(id.clone(), Value::String(call["args"].to_string()));
            }
            if let Some(signature) = part["thoughtSignature"].as_str().filter(|s| !s.is_empty()) {
                self.signatures
                    .insert(id.clone(), Value::String(signature.to_string()));
            }
            self.blocks.push(json!({
                "type": "tool_use",
                "id": id,
                "name": name,
                "input": input,
            }));
            self.saw_tool = true;
            out.push(StreamEvent::Tool(name));
            return;
        }
        let Some(text) = part["text"].as_str() else {
            return;
        };
        if text.is_empty() {
            return;
        }
        let thought = part["thought"].as_bool().unwrap_or(false);
        let kind = if thought {
            BlockKind::Thought
        } else {
            BlockKind::Text
        };
        let idx = match self.open {
            Some((idx, open_kind)) if open_kind == kind => idx,
            _ => {
                let block = if thought {
                    json!({"type": "thinking", "thinking": ""})
                } else {
                    json!({"type": "text", "text": ""})
                };
                self.blocks.push(block);
                let idx = self.blocks.len() - 1;
                self.open = Some((idx, kind));
                idx
            }
        };
        let key = if thought { "thinking" } else { "text" };
        let current = self.blocks[idx][key]
            .as_str()
            .unwrap_or_default()
            .to_string();
        self.blocks[idx][key] = Value::String(current + text);
        out.push(if thought {
            StreamEvent::Note(idx, text.to_string())
        } else {
            StreamEvent::Text(idx, text.to_string())
        });
    }

    /// Finish the message: the same shape the Claude stream produces.
    pub fn finish(self) -> Result<Value, String> {
        if let Some(error) = self.error {
            return Err(tf!("API error: {}", error));
        }
        let reason = self.finish_reason.as_str();
        let (stop_reason, details) = match reason {
            "MAX_TOKENS" => ("max_tokens".to_string(), Value::Null),
            "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
            | "IMAGE_SAFETY" => (
                "refusal".to_string(),
                json!({"explanation": tf!("Blocked by the model's safety filter ({}).", reason)}),
            ),
            r if r.starts_with("BLOCKED_") => (
                "refusal".to_string(),
                json!({"explanation": tf!("Blocked: {}", r.trim_start_matches("BLOCKED_"))}),
            ),
            "MALFORMED_FUNCTION_CALL" => {
                return Err(t!("The model produced a malformed tool call.").to_string());
            }
            _ if self.saw_tool => ("tool_use".to_string(), Value::Null),
            _ => ("end_turn".to_string(), Value::Null),
        };
        let content: Vec<Value> = self.blocks.into_iter().filter(|b| !b.is_null()).collect();
        let usage = json!({
            "input_tokens": self.usage.prompt.saturating_sub(self.usage.cached),
            "cache_read_input_tokens": self.usage.cached,
            "cache_creation_input_tokens": 0,
            "output_tokens": self.usage.candidates.saturating_add(self.usage.thoughts),
        });
        Ok(json!({
            "content": content,
            "stop_reason": stop_reason,
            "stop_details": details,
            "usage": usage,
            "model": self.model,
            "invalid_inputs": self.invalid,
            "thought_signatures": self.signatures,
        }))
    }
}

/// Streams one `streamGenerateContent` request over WinHTTP, handing every event to the Ask tab.
///
/// Automatically retries once without `thinkingConfig` if a Gemini endpoint rejects it with HTTP 400.
pub fn stream_request(
    mut body: Value,
    key: SecretString,
    model: String,
    cancel: WinHttpCancelHandle,
    tx: Sender<StreamEvent>,
    wake: impl Fn() + Send + 'static,
) {
    std::thread::spawn(move || {
        let secret_vault = crate::ai_security::active_turn_secret_vault(std::slice::from_ref(&key));
        let mut text_redactor = crate::ai_security::StreamingRedactor::new(&secret_vault);
        let mut last_text_idx = 0usize;
        let send = |e: StreamEvent| {
            let _ = tx.send(e);
            wake();
        };
        let result = (|| -> Result<Value, String> {
            let path = request_path(&model)?;
            let mut allow_thinking_retry = body
                .get("generationConfig")
                .and_then(|g| g.get("thinkingConfig"))
                .is_some();
            let mut allow_search_retry = body
                .get("tools")
                .and_then(Value::as_array)
                .is_some_and(|arr| arr.iter().any(|e| e.get("google_search").is_some()));
            loop {
                let mut acc = GeminiAcc::new();
                let request = crate::ai_security::Request {
                    host: ProviderHost::Google,
                    path: path.clone(),
                    body: Some(body.to_string()),
                    auth: AuthKind::GoogleApiKey(key.clone()),
                    betas: Vec::new(),
                    extra_headers: Vec::new(),
                };
                let mut failure: Option<String> = None;
                let (response, error_body) = crate::ai_security::stream(request, &cancel, |data| {
                    if data.is_empty() || data == "[DONE]" {
                        return;
                    }
                    match serde_json::from_str::<Value>(data) {
                        Ok(v) => {
                            for e in acc.apply(&v) {
                                match e {
                                    StreamEvent::Text(idx, chunk) => {
                                        last_text_idx = idx;
                                        let clean = text_redactor.push(&chunk);
                                        if !clean.is_empty() {
                                            send(StreamEvent::Text(idx, clean));
                                        }
                                    }
                                    StreamEvent::Note(idx, chunk) => {
                                        send(StreamEvent::Note(
                                            idx,
                                            crate::ai_security::redact_with_active_secrets(
                                                &chunk,
                                                &secret_vault,
                                            ),
                                        ));
                                    }
                                    other => send(other),
                                }
                            }
                        }
                        Err(e) => {
                            if failure.is_none() {
                                failure = Some(tf!("couldn't read the API's stream: {}", e));
                            }
                        }
                    }
                })?;
                if let Some(failure) = failure {
                    return Err(failure);
                }
                if !response.ok() {
                    if allow_thinking_retry
                        && response.status == 400
                        && gemini_rejected_thinking_config(&error_body)
                    {
                        if let Some(gen_cfg) = body
                            .get_mut("generationConfig")
                            .and_then(Value::as_object_mut)
                        {
                            gen_cfg.remove("thinkingConfig");
                        }
                        allow_thinking_retry = false;
                        continue;
                    }
                    if allow_search_retry
                        && response.status == 400
                        && gemini_rejected_combined_search(&error_body)
                        && fallback_strip_google_search(&mut body)
                    {
                        allow_search_retry = false;
                        send(StreamEvent::SearchFallback);
                        continue;
                    }
                    let message = serde_json::from_str::<Value>(&error_body)
                        .ok()
                        .and_then(|v| v["error"]["message"].as_str().map(String::from))
                        .unwrap_or_else(|| {
                            let trimmed = error_body.trim();
                            if trimmed.is_empty() {
                                t!("unknown error").into()
                            } else {
                                trimmed.chars().take(240).collect()
                            }
                        });
                    return Err(tf!(
                        "API error {}: {}",
                        response.status,
                        crate::ai_security::redact_with_active_secrets(&message, &secret_vault)
                    ));
                }
                let tail = text_redactor.finish();
                if !tail.is_empty() {
                    send(StreamEvent::Text(last_text_idx, tail));
                }
                send(StreamEvent::Tls(response.tls.clone()));
                return acc.finish();
            }
        })();
        send(StreamEvent::Done(result));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every keyword left in a Gemini schema is one the API accepts.
    fn assert_gemini_shape(value: &Value, at: &str) {
        match value {
            Value::Object(map) => {
                for key in map.keys() {
                    assert!(
                        matches!(
                            key.as_str(),
                            "type" | "description" | "enum" | "properties" | "required" | "items"
                        ),
                        "{at}: unsupported keyword {key}"
                    );
                }
                if let Some(en) = map.get("enum") {
                    assert_eq!(
                        map.get("type").and_then(Value::as_str),
                        Some("string"),
                        "{at}: Gemini enum is only valid on TYPE_STRING"
                    );
                    let arr = en.as_array().expect("{at}: enum must be an array");
                    assert!(
                        arr.iter().all(Value::is_string),
                        "{at}: every Gemini enum item must be a string"
                    );
                }
                if map.get("type").and_then(Value::as_str) == Some("object") {
                    let props = map
                        .get("properties")
                        .and_then(Value::as_object)
                        .unwrap_or_else(|| panic!("{at}: OBJECT schema must have properties"));
                    assert!(!props.is_empty(), "{at}: OBJECT properties must be non-empty");
                }
                if let Some(props) = map.get("properties").and_then(Value::as_object) {
                    for (name, schema) in props {
                        assert_gemini_shape(schema, &format!("{at}.{name}"));
                    }
                }
                if let Some(items) = map.get("items") {
                    assert_gemini_shape(items, &format!("{at}[]"));
                }
            }
            _ => panic!("{at}: schema must be an object"),
        }
    }

    /// All registry tools convert to valid Gemini declarations without unsupported keywords.
    #[test]
    fn function_declarations_cover_the_registry() {
        let tools = function_declarations();
        let list = tools[0]["functionDeclarations"]
            .as_array()
            .expect("functionDeclarations array");
        assert_eq!(list.len(), crate::agent::registry().len());
        for decl in list {
            assert!(decl["name"].as_str().is_some_and(|n| !n.is_empty()));
            assert!(decl["description"].as_str().is_some_and(|d| !d.is_empty()));
            if let Some(params) = decl.get("parameters") {
                assert_gemini_shape(params, decl["name"].as_str().unwrap_or("?"));
            }
        }
        let summary = list
            .iter()
            .find(|d| d["name"] == "get_account_summary")
            .expect("get_account_summary");
        assert!(
            summary.get("parameters").is_none(),
            "a tool with no arguments omits parameters"
        );
        let search = list
            .iter()
            .find(|d| d["name"] == "search_skills")
            .expect("search_skills");
        assert!(search["parameters"]["properties"]["category"]["enum"].is_array());
        let set_plan = list
            .iter()
            .find(|d| d["name"] == "set_plan")
            .expect("set_plan");
        let serialized = set_plan.to_string();
        assert!(!serialized.contains("minItems"));
        assert!(!serialized.contains("maxItems"));
        assert!(!serialized.contains("additionalProperties"));

        // Non-string enum (`set_sim_build.uma`) is omitted and documented in description.
        let sim_build = list
            .iter()
            .find(|d| d["name"] == "set_sim_build")
            .expect("set_sim_build");
        let uma_prop = &sim_build["parameters"]["properties"]["uma"];
        assert_eq!(uma_prop["type"], "integer");
        assert!(uma_prop.get("enum").is_none());
        assert!(
            uma_prop["description"]
                .as_str()
                .is_some_and(|d| d.contains("1, 2"))
        );

        // Open object (`log_result.fields`) converts to a JSON object string parameter.
        let log_result = list
            .iter()
            .find(|d| d["name"] == "log_result")
            .expect("log_result");
        let fields_prop = &log_result["parameters"]["properties"]["fields"];
        assert_eq!(fields_prop["type"], "string");
        assert!(
            fields_prop["description"]
                .as_str()
                .is_some_and(|d| d.contains("JSON object"))
        );
    }

    #[test]
    fn gemini_acc_unwraps_open_object_string_arguments() {
        let mut acc = GeminiAcc::new();
        acc.apply(&json!({
            "candidates": [{
                "content": {"parts": [{
                    "functionCall": {
                        "name": "log_result",
                        "args": {
                            "log": "careers",
                            "fields": "{\"Date\":\"2026-12-20\",\"Uma\":\"Oguri Cap\"}"
                        }
                    }
                }]},
                "finishReason": "STOP"
            }]
        }));
        let msg = acc.finish().expect("finished message");
        assert_eq!(
            msg["content"][0]["input"]["fields"],
            json!({"Date": "2026-12-20", "Uma": "Oguri Cap"})
        );
    }

    /// Text, thinking, function calls, thought signatures and usage accumulate correctly.
    #[test]
    fn gemini_sse_accumulates_text_thinking_and_tool_calls() {
        let mut acc = GeminiAcc::new();
        let chunks = [
            json!({
                "modelVersion": "gemini-2.5-flash",
                "candidates": [{"content": {"parts": [{"text": "Checking.", "thought": true}]}}],
            }),
            json!({"candidates": [{"content": {"parts": [{"text": "Let me "}]}}]}),
            json!({"candidates": [{"content": {"parts": [{"text": "look."}]}}]}),
            json!({
                "candidates": [{
                    "content": {"parts": [
                        {"functionCall": {"name": "find_umas", "args": {"distance": "Long"}}},
                        {"functionCall": {"name": "get_uma", "args": {"query": "Oguri"}}, "thoughtSignature": "sig-1"}
                    ]},
                    "finishReason": "STOP"
                }],
            }),
            json!({"usageMetadata": {
                "promptTokenCount": 100,
                "cachedContentTokenCount": 40,
                "candidatesTokenCount": 20,
                "thoughtsTokenCount": 5
            }}),
        ];
        let mut text = String::new();
        let mut notes = String::new();
        let mut tool_names: Vec<String> = Vec::new();
        for chunk in &chunks {
            for event in acc.apply(chunk) {
                match event {
                    StreamEvent::Text(_, t) => text.push_str(&t),
                    StreamEvent::Note(_, t) => notes.push_str(&t),
                    StreamEvent::Tool(name) => tool_names.push(name),
                    _ => {}
                }
            }
        }
        assert_eq!(text, "Let me look.");
        assert_eq!(notes, "Checking.");
        assert_eq!(tool_names, ["find_umas", "get_uma"]);
        let message = acc.finish().unwrap();
        let content = message["content"].as_array().unwrap();
        assert_eq!(content.len(), 4);
        assert_eq!(content[0]["type"], "thinking");
        assert_eq!(content[0]["thinking"], "Checking.");
        assert_eq!(content[1]["text"], "Let me look.");
        assert_eq!(content[2]["name"], "find_umas");
        assert_eq!(content[2]["input"], json!({"distance": "Long"}));
        assert_eq!(content[3]["name"], "get_uma");
        assert_eq!(message["stop_reason"], "tool_use");
        assert_eq!(message["model"], "gemini-2.5-flash");
        assert_eq!(message["usage"]["input_tokens"], 60);
        assert_eq!(message["usage"]["cache_read_input_tokens"], 40);
        assert_eq!(message["usage"]["output_tokens"], 25);
        let call_id = content[3]["id"].as_str().unwrap();
        assert_eq!(message["thought_signatures"][call_id], "sig-1");
        assert!(content[2]["id"].as_str().unwrap() != call_id);
    }

    /// Errors, safety blocks and malformed function-call arguments are reported distinctly.
    #[test]
    fn gemini_sse_reports_errors_and_safety() {
        let mut err = GeminiAcc::new();
        assert!(
            err.apply(&json!({"error": {"message": "Invalid key"}}))
                .is_empty()
        );
        assert!(err.finish().unwrap_err().contains("Invalid key"));

        let mut blocked = GeminiAcc::new();
        blocked.apply(&json!({
            "candidates": [{"content": {"parts": [{"text": "partial"}]}, "finishReason": "SAFETY"}],
        }));
        let message = blocked.finish().unwrap();
        assert_eq!(message["stop_reason"], "refusal");
        assert!(
            message["stop_details"]["explanation"]
                .as_str()
                .is_some_and(|s| s.contains("SAFETY"))
        );

        let mut bad = GeminiAcc::new();
        bad.apply(&json!({
            "candidates": [{"content": {"parts": [
                {"functionCall": {"name": "get_uma", "args": ["not", "an", "object"]}}
            ]}, "finishReason": "STOP"}],
        }));
        let message = bad.finish().unwrap();
        let id = message["content"][0]["id"].as_str().unwrap();
        assert_eq!(message["content"][0]["input"], json!({}));
        assert!(message["invalid_inputs"].get(id).is_some());

        let mut cut = GeminiAcc::new();
        cut.apply(&json!({
            "candidates": [{"content": {"parts": [{"text": "half"}]}, "finishReason": "MAX_TOKENS"}],
        }));
        assert_eq!(cut.finish().unwrap()["stop_reason"], "max_tokens");

        let mut malformed = GeminiAcc::new();
        malformed.apply(&json!({"candidates": [{"finishReason": "MALFORMED_FUNCTION_CALL"}]}));
        assert!(malformed.finish().is_err());
    }

    /// The Claude-shaped transcript translates to Gemini contents with tool names and signatures.
    #[test]
    fn contents_translate_tool_rounds() {
        let messages = vec![
            json!({"role": "user", "content": [{"type": "text", "text": "Plan something."}]}),
            json!({"role": "assistant", "content": [
                {"type": "thinking", "thinking": "quiet"},
                {"type": "text", "text": "Working on it."},
                {"type": "tool_use", "id": "t1", "name": "new_plan", "input": {"goal": "Other"}}
            ]}),
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "Drafted."}
            ]}),
        ];
        let mut signatures = HashMap::new();
        signatures.insert("t1".to_string(), "sig-9".to_string());
        let contents = to_contents(&messages, &signatures);
        assert_eq!(contents.len(), 3);
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[0]["parts"][0]["text"], "Plan something.");
        assert_eq!(contents[1]["role"], "model");
        assert_eq!(contents[1]["parts"][0]["text"], "Working on it.");
        assert_eq!(contents[1]["parts"][1]["functionCall"]["name"], "new_plan");
        assert_eq!(contents[1]["parts"][1]["thoughtSignature"], "sig-9");
        assert_eq!(contents[2]["role"], "user");
        assert_eq!(
            contents[2]["parts"][0]["functionResponse"]["name"],
            "new_plan"
        );
        assert_eq!(
            contents[2]["parts"][0]["functionResponse"]["response"]["result"],
            "Drafted."
        );
        assert!(!contents[1].to_string().contains("quiet"));

        let body = request_body("Be helpful.", &messages, &signatures);
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "Be helpful.");
        assert_eq!(body["contents"].as_array().unwrap().len(), 3);
        assert!(body["tools"][0]["functionDeclarations"].is_array());
        assert_eq!(
            body["generationConfig"]["maxOutputTokens"],
            MAX_OUTPUT_TOKENS
        );
    }

    /// Model IDs are sanitized before they become part of a URL path.
    #[test]
    fn model_ids_are_sanitized() {
        assert_eq!(
            sanitize_model("gemini-2.5-flash").unwrap(),
            "gemini-2.5-flash"
        );
        assert_eq!(
            sanitize_model("models/gemini-2.5-pro").unwrap(),
            "gemini-2.5-pro"
        );
        assert_eq!(
            request_path("gemini-2.5-flash").unwrap(),
            "/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
        );
        assert!(sanitize_model("bad/model?x=1").is_err());
        assert!(sanitize_model("").is_err());
        assert!(sanitize_model("gemini 2.5").is_err());
    }

    /// The replacement model a deprecated or retired lifecycle points at.
    fn replacement(lifecycle: ModelLifecycle) -> Option<&'static str> {
        match lifecycle {
            ModelLifecycle::Deprecated { replacement, .. }
            | ModelLifecycle::Retired { replacement, .. } => Some(replacement),
            _ => None,
        }
    }

    /// The curated catalog has unique IDs, a sane default model and real replacements.
    #[test]
    fn catalog_is_consistent() {
        let ids: Vec<&str> = CATALOG.iter().map(|spec| spec.id).collect();
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "duplicate catalog model id");
        let default = catalog_spec(DEFAULT_MODEL).expect("default model is curated");
        assert_eq!(DEFAULT_MODEL, "gemini-helium");
        assert!(matches!(default.lifecycle, ModelLifecycle::Active));
        for spec in CATALOG {
            if let Some(replacement) = replacement(spec.lifecycle) {
                assert!(
                    catalog_spec(replacement).is_some(),
                    "{} points at unknown replacement {replacement}",
                    spec.id
                );
                assert_ne!(replacement, spec.id);
            }
        }
        assert_eq!(family_for("gemini-helium"), GoogleModelFamily::Gemini4);
        assert!(model_supports_native_thinking("gemini-helium"));
        assert_eq!(family_for("gemini-4-carbon"), GoogleModelFamily::Gemini4);
        assert_eq!(family_for("gemini-3.8-flash"), GoogleModelFamily::Gemini3);
        assert_eq!(family_for("gemini-2.5-flash"), GoogleModelFamily::Gemini25);
        assert_eq!(
            family_for("gemini-2.0-flash"),
            GoogleModelFamily::Gemini20Legacy
        );
        assert_eq!(
            family_for("gemini-1.5-pro"),
            GoogleModelFamily::Gemini1xLegacy
        );
        assert_eq!(
            family_for("veo-3.1-generate-preview"),
            GoogleModelFamily::Specialized
        );
        let chat_ids: Vec<&str> = CATALOG
            .iter()
            .filter(|spec| spec.lifecycle.is_chat())
            .map(|spec| spec.id)
            .collect();
        assert!(chat_ids.contains(&DEFAULT_MODEL));
        assert!(chat_ids.contains(&"gemini-helium"));
        assert!(!chat_ids.contains(&"gemini-2.0-flash"));
        assert!(!chat_ids.contains(&"gemini-4-live"));
        assert!(!chat_ids.contains(&"gemini-4-live-translate"));
        assert!(!chat_ids.contains(&"gemini-decision-2"));
        assert!(!chat_ids.contains(&"gemini-decision-1"));
        assert!(!chat_ids.contains(&"lyria-4"));
        assert!(matches!(
            catalog_spec("gemini-2.5-pro-preview-tts").unwrap().lifecycle,
            ModelLifecycle::Retired { .. }
        ));
        assert!(matches!(
            catalog_spec("gemini-2.5-flash-preview-tts").unwrap().lifecycle,
            ModelLifecycle::Retired { .. }
        ));
        assert!(matches!(
            catalog_spec("lyria-realtime-exp").unwrap().lifecycle,
            ModelLifecycle::Retired {
                replacement: "lyria-4",
                ..
            }
        ));
        assert_eq!(model_label("gemini-helium"), "Gemini Helium");
        assert_eq!(model_label("gemini-4-carbon"), "Gemini 4 Carbon");
        assert_eq!(model_label("models/gemini-3.8-flash"), "Gemini 3.8 Flash");
        assert_eq!(model_label("gemini-future"), "gemini-future");
    }

    /// Live discovery enriches curated models, marks availability and adds future releases.
    #[test]
    fn merged_catalog_merges_live_discovery() {
        let discovered = vec![
            DiscoveredGoogleModel {
                id: "gemini-4-carbon".to_string(),
                display_name: "Gemini 4 Carbon".to_string(),
                description: "Flagship".to_string(),
                supported_methods: vec!["generateContent".to_string()],
                input_token_limit: Some(1_048_576),
                output_token_limit: Some(65_536),
            },
            DiscoveredGoogleModel {
                id: "gemini-5-nova".to_string(),
                display_name: "Gemini 5 Nova".to_string(),
                description: "Brand new".to_string(),
                supported_methods: vec!["generateContent".to_string()],
                input_token_limit: Some(2_000_000),
                output_token_limit: Some(65_536),
            },
            DiscoveredGoogleModel {
                id: "gemini-5-embed".to_string(),
                display_name: String::new(),
                description: String::new(),
                supported_methods: vec!["embedContent".to_string()],
                input_token_limit: None,
                output_token_limit: None,
            },
        ];
        let rows = merged_catalog(&discovered, true);
        let carbon = rows.iter().find(|r| r.id == "gemini-4-carbon").unwrap();
        assert_eq!(carbon.live, Some(true));
        assert_eq!(carbon.input_token_limit, Some(1_048_576));
        assert_eq!(carbon.description, "Flagship");
        let flash = rows.iter().find(|r| r.id == "gemini-3.8-flash").unwrap();
        assert_eq!(flash.live, Some(false));
        let nova = rows.iter().find(|r| r.id == "gemini-5-nova").unwrap();
        assert!(matches!(nova.lifecycle, ModelLifecycle::Active));
        assert_eq!(nova.label, "Gemini 5 Nova");
        assert_eq!(nova.live, Some(true));
        let embed = rows.iter().find(|r| r.id == "gemini-5-embed").unwrap();
        assert!(matches!(
            embed.lifecycle,
            ModelLifecycle::Specialized {
                capability: "Embeddings"
            }
        ));
        assert!(!embed.is_chat());
        assert_eq!(embed.label, "gemini-5-embed");

        let unverified = merged_catalog(&discovered, false);
        assert!(
            unverified
                .iter()
                .all(|r| r.live.is_none() || r.id == "gemini-5-nova" || r.id == "gemini-5-embed")
        );
    }

    /// Deprecated and retired entries expose their replacement and chat availability.
    #[test]
    fn lifecycle_replacement_lookups() {
        let deprecated = catalog_spec("gemini-2.5-flash").unwrap().lifecycle;
        assert!(deprecated.is_chat());
        assert_eq!(replacement(deprecated), Some("gemini-3.5-flash-lite"));
        let retired = catalog_spec("gemini-2.0-flash").unwrap().lifecycle;
        assert!(!retired.is_chat());
        assert_eq!(replacement(retired), Some("gemini-3.5-flash-lite"));
        let specialized = catalog_spec("gemini-4-live").unwrap().lifecycle;
        assert!(!specialized.is_chat());
        assert_eq!(replacement(specialized), None);
        assert!(matches!(
            specialized,
            ModelLifecycle::Specialized {
                capability: "Live API"
            }
        ));
    }

    #[test]
    fn request_body_sets_thinking_budget_zero_when_disabled() {
        let msgs = vec![json!({"role": "user", "content": [{"type": "text", "text": "Hi"}]})];
        let disabled = request_body_with_thinking(
            "sys",
            &msgs,
            &HashMap::new(),
            GeminiThinkingRequest::Disabled,
        );
        assert_eq!(disabled["generationConfig"]["thinkingConfig"]["thinkingBudget"], 0);
        assert_eq!(
            disabled["generationConfig"]["thinkingConfig"]["includeThoughts"],
            false
        );

        let enabled = request_body_with_thinking(
            "sys",
            &msgs,
            &HashMap::new(),
            GeminiThinkingRequest::Enabled(crate::ai_thinking::ThinkingDepth::Low),
        );
        assert_eq!(
            enabled["generationConfig"]["thinkingConfig"]["includeThoughts"],
            true
        );
        assert_eq!(
            enabled["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            crate::ai_thinking::gemini_budget(crate::ai_thinking::ThinkingDepth::Low)
        );

        let omitted = request_body_with_thinking(
            "sys",
            &msgs,
            &HashMap::new(),
            GeminiThinkingRequest::Omit,
        );
        assert!(omitted["generationConfig"].get("thinkingConfig").is_none());
    }

    #[test]
    fn request_body_uses_model_aware_thinking_config() {
        let msgs = vec![json!({"role": "user", "content": [{"type": "text", "text": "Hi"}]})];
        for model in ["gemini-4-hydrogen", "gemini-helium", "gemini-3.8-flash"] {
            let body = request_body_with_options(
                "sys",
                &msgs,
                &HashMap::new(),
                model,
                GeminiThinkingRequest::Enabled(crate::ai_thinking::ThinkingDepth::Deep),
                false,
            );
            let cfg = &body["generationConfig"]["thinkingConfig"];
            assert_eq!(cfg["thinkingLevel"], "high", "{model}");
            assert_eq!(cfg["includeThoughts"], true, "{model}");
            assert!(cfg.get("thinkingBudget").is_none(), "{model}");
        }

        let helium_off = request_body_with_options(
            "sys",
            &msgs,
            &HashMap::new(),
            "gemini-helium",
            GeminiThinkingRequest::Disabled,
            false,
        );
        assert_eq!(
            helium_off["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "minimal"
        );
        assert_eq!(
            helium_off["generationConfig"]["thinkingConfig"]["includeThoughts"],
            false
        );

        let hydrogen_off = request_body_with_options(
            "sys",
            &msgs,
            &HashMap::new(),
            "gemini-4-hydrogen",
            GeminiThinkingRequest::Disabled,
            false,
        );
        assert!(hydrogen_off["generationConfig"].get("thinkingConfig").is_none());

        assert!(gemini_rejected_thinking_config("Unknown field thinkingLevel"));
        assert!(gemini_rejected_thinking_config("This model does not support thinking"));
        assert!(gemini_rejected_combined_search("Tool use cannot be combined with function calling"));
    }

    #[test]
    fn request_body_and_grounding_sources_support_google_search() {
        let msgs = vec![json!({"role": "user", "content": [{"type": "text", "text": "Hi"}]})];
        let mut body = request_body_with_options(
            "sys",
            &msgs,
            &HashMap::new(),
            "gemini-4-hydrogen",
            GeminiThinkingRequest::Omit,
            true,
        );
        let tools = body["tools"].as_array().expect("tools array");
        assert!(tools.iter().any(|t| t.get("google_search").is_some()));
        let decls = tools[0]["functionDeclarations"]
            .as_array()
            .expect("functionDeclarations");
        assert!(
            !decls.iter().any(|d| d["name"] == "web_search"),
            "client web_search must be omitted while native google_search is active"
        );
        assert!(fallback_strip_google_search(&mut body));
        let restored = body["tools"][0]["functionDeclarations"]
            .as_array()
            .expect("restored functionDeclarations");
        assert!(
            restored.iter().any(|d| d["name"] == "web_search"),
            "client web_search must be restored after google_search fallback"
        );
        assert!(
            !body["tools"]
                .as_array()
                .expect("tools")
                .iter()
                .any(|t| t.get("google_search").is_some())
        );

        let chunk = json!({
            "candidates": [{
                "content": {"parts": [{"text": "Found it"}]},
                "groundingMetadata": {
                    "groundingChunks": [
                        {"web": {"uri": "https://gametora.com/umamusume", "title": "GameTora"}},
                        {"web": {"uri": "javascript:bad()", "title": "Bad"}},
                        {"web": {"uri": "https://gametora.com/umamusume", "title": "Dup"}}
                    ]
                }
            }]
        });
        let mut acc = GeminiAcc::new();
        let evs = acc.apply(&chunk);
        assert!(evs.iter().any(|e| matches!(
            e,
            StreamEvent::Sources(list) if list.len() == 1 && list[0].url == "https://gametora.com/umamusume"
        )));
    }
}
