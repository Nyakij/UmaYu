//! Hybrid local + online web search configuration, prompt directives, and opt-in SerpAPI client.
//!
//! Models with official native web search (Google Gemini Grounding, Claude `web_search_20250305`)
//! default to Search ON. Models without native search (Ollama, OpenCode, and non-search endpoints)
//! default to Search OFF and require an opt-in DPAPI-vaulted SerpAPI key (`serpapi.com`).

use crate::ai_security::{PrivacyOptions, SecretString, WinHttpCancelHandle};
use crate::lang::Lang;
use crate::settings;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const SETTING_NATIVE_ENABLED: &str = "ai_search_native_enabled";
pub const SETTING_THIRD_PARTY_ENABLED: &str = "ai_search_third_party_enabled";
pub const SETTING_ADVISORS_ENABLED: &str = "ai_search_advisors_enabled";

/// Maximum search queries sent to SerpAPI per Ask question (bounds API credit spend).
pub const MAX_WEB_SEARCHES_PER_QUESTION: u32 = 4;
/// Maximum organic + answer results returned per search call.
pub const MAX_RESULTS_LIMIT: usize = 5;
const MAX_QUERY_CHARS: usize = 240;
const MAX_SNIPPET_CHARS: usize = 280;
const MAX_TITLE_CHARS: usize = 140;
const MAX_URL_CHARS: usize = 1024;
const MAX_SOURCES_DISPLAY: usize = 8;

/// Whether the active AI backend/model supports official native web search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchCapability {
    /// Model supports built-in provider search (Gemini Grounding, Claude `web_search_20250305`).
    Native,
    /// No native search; requires opt-in third-party SerpAPI (`serpapi.com`).
    ThirdPartyOnly,
}

/// Data-driven native search classifier for Claude chat models.
pub fn claude_search_capability(model: &str) -> SearchCapability {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() || m.contains("claude") {
        SearchCapability::Native
    } else {
        SearchCapability::ThirdPartyOnly
    }
}

/// Data-driven native search classifier for Google Gemini models.
pub fn gemini_search_capability(model: &str) -> SearchCapability {
    let m = model.trim().to_ascii_lowercase();
    let non_chat = [
        "embedding",
        "embed",
        "aqa",
        "imagen",
        "veo",
        "tts",
        "lyria",
        "decision",
        "live",
        "computer-use",
    ];
    if m.contains("gemini") && !non_chat.iter().any(|p| m.contains(p)) {
        SearchCapability::Native
    } else {
        SearchCapability::ThirdPartyOnly
    }
}

/// Ollama runs local weights without official web search.
pub const fn ollama_search_capability(_model: &str) -> SearchCapability {
    SearchCapability::ThirdPartyOnly
}

/// OpenCode is locked to `READ_ONLY` (`websearch`/`webfetch` denied); web search goes via MCP + SerpAPI.
pub const fn opencode_search_capability(_model: &str) -> SearchCapability {
    SearchCapability::ThirdPartyOnly
}

/// Command Code Provider API does not expose a unified built-in web search flag; use opt-in SerpAPI.
pub const fn commandcode_search_capability(_model: &str) -> SearchCapability {
    SearchCapability::ThirdPartyOnly
}

/// Resolved search execution mode for one request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectiveSearch {
    /// Provider-native search (Gemini `google_search` or Claude `web_search_20250305`).
    Native,
    /// Opt-in third-party SerpAPI (`umalord_web_search` tool or advisor pre-enrichment).
    SerpApi,
    /// User opted in for a non-native model, but no SerpAPI key is available.
    MissingThirdPartyKey,
    /// Disabled by user preference.
    Off,
}

impl EffectiveSearch {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Native | Self::SerpApi)
    }
}

/// Persisted web search preferences stored in `%APPDATA%\UmaYu\settings.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchConfig {
    /// Default ON for native-search models (Gemini, Claude).
    pub native_enabled: bool,
    /// Default OFF for non-native models (Ollama, OpenCode) via SerpAPI.
    pub third_party_enabled: bool,
    /// Default ON: allow Deck & Inheritance AI advisors to enrich with online search when active.
    pub advisors_enabled: bool,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            native_enabled: true,
            third_party_enabled: false,
            advisors_enabled: true,
        }
    }
}

impl SearchConfig {
    pub fn load() -> Self {
        Self {
            native_enabled: settings::get(SETTING_NATIVE_ENABLED)
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
            third_party_enabled: settings::get(SETTING_THIRD_PARTY_ENABLED)
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            advisors_enabled: settings::get(SETTING_ADVISORS_ENABLED)
                .and_then(|v| v.as_bool())
                .unwrap_or(true),
        }
    }

    /// Re-reads `settings.json` from disk (used by long-lived `umayu.exe --mcp` subprocesses).
    pub fn load_fresh() -> Self {
        settings::clear_cache();
        Self::load()
    }

    pub fn save(self) {
        settings::set(SETTING_NATIVE_ENABLED, json!(self.native_enabled));
        settings::set(
            SETTING_THIRD_PARTY_ENABLED,
            json!(self.third_party_enabled),
        );
        settings::set(SETTING_ADVISORS_ENABLED, json!(self.advisors_enabled));
    }

    pub const fn resolve(self, cap: SearchCapability, has_serpapi_key: bool) -> EffectiveSearch {
        match cap {
            SearchCapability::Native => {
                if self.native_enabled {
                    EffectiveSearch::Native
                } else {
                    EffectiveSearch::Off
                }
            }
            SearchCapability::ThirdPartyOnly => {
                if !self.third_party_enabled {
                    EffectiveSearch::Off
                } else if has_serpapi_key {
                    EffectiveSearch::SerpApi
                } else {
                    EffectiveSearch::MissingThirdPartyKey
                }
            }
        }
    }

    /// Resolves advisor search mode (returns `Off` when `advisors_enabled` is false).
    pub const fn resolve_for_advisor(
        self,
        cap: SearchCapability,
        has_serpapi_key: bool,
    ) -> EffectiveSearch {
        if !self.advisors_enabled {
            return EffectiveSearch::Off;
        }
        self.resolve(cap, has_serpapi_key)
    }

    /// Compact hashable signature for advisor caches.
    pub const fn advisor_sig(self) -> (bool, bool, bool) {
        (
            self.native_enabled,
            self.third_party_enabled,
            self.advisors_enabled,
        )
    }
}

/// A verified clickable source citation surfaced beneath Ask replies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSource {
    pub title: String,
    pub url: String,
}

/// One concise search result returned by SerpAPI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResultItem {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub source: String,
}

/// Allows only bounded `http://` or `https://` URLs with no whitespace or control characters.
pub fn is_safe_http_url(url: &str) -> bool {
    let u = url.trim();
    if u.is_empty() || u.len() > MAX_URL_CHARS {
        return false;
    }
    if !(u.starts_with("https://") || u.starts_with("http://")) {
        return false;
    }
    !u.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// Deduplicates sources by URL while preserving order, filtering unsafe schemes.
pub fn dedup_sources(sources: Vec<WebSource>, limit: usize) -> Vec<WebSource> {
    let mut out = Vec::new();
    for mut src in sources {
        let url = src.url.trim().to_string();
        if !is_safe_http_url(&url) || out.iter().any(|s: &WebSource| s.url == url) {
            continue;
        }
        let title = if src.title.trim().is_empty() {
            url.clone()
        } else {
            truncate_chars(src.title.trim(), MAX_TITLE_CHARS)
        };
        src.title = title;
        src.url = url;
        out.push(src);
        if out.len() >= limit {
            break;
        }
    }
    out
}

pub fn cap_display_sources(sources: Vec<WebSource>) -> Vec<WebSource> {
    dedup_sources(sources, MAX_SOURCES_DISPLAY)
}

/// Reads the SerpAPI key from the DPAPI vault first, falling back to `SERPAPI_API_KEY`.
pub fn load_serpapi_key() -> Option<SecretString> {
    if let Ok(Some(key)) = crate::ai_security::load_serpapi_key() {
        return Some(key);
    }
    crate::ai_security::serpapi_env_key()
}

/// Pure-Rust RFC 3986 percent-encoder for query parameters.
pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0f));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = clean.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Scrubs personal details, local paths, and secrets before a query leaves the machine.
pub fn sanitize_search_query(query: &str, privacy: &PrivacyOptions) -> String {
    let scrubbed = privacy.apply(query);
    let redacted = crate::ai_security::redact_secrets(&scrubbed);
    truncate_chars(redacted.trim(), MAX_QUERY_CHARS)
}

/// Parses a SerpAPI `/search.json` payload into concise, URL-validated results.
pub fn parse_serpapi_results(body: &str, max_results: usize) -> Result<Vec<SearchResultItem>, String> {
    let value: Value =
        serde_json::from_str(body).map_err(|e| format!("Invalid SerpAPI JSON: {e}"))?;
    if let Some(err) = value.get("error").and_then(Value::as_str) {
        return Err(crate::ai_security::redact_secrets(err));
    }
    let cap = max_results.clamp(1, MAX_RESULTS_LIMIT);
    let mut out = Vec::new();
    let mut push_item = |title: &str, url: &str, snippet: &str, source: &str| {
        if out.len() >= cap || !is_safe_http_url(url) {
            return;
        }
        let url_clean = url.trim().to_string();
        if out.iter().any(|x: &SearchResultItem| x.url == url_clean) {
            return;
        }
        let safe_title = truncate_chars(
            &crate::ai_security::redact_secrets(if title.trim().is_empty() {
                url.trim()
            } else {
                title
            }),
            MAX_TITLE_CHARS,
        );
        let safe_snippet = truncate_chars(&crate::ai_security::redact_secrets(snippet), MAX_SNIPPET_CHARS);
        let safe_source = truncate_chars(
            &crate::ai_security::redact_secrets(source),
            64,
        );
        out.push(SearchResultItem {
            title: safe_title,
            url: url_clean,
            snippet: safe_snippet,
            source: safe_source,
        });
    };

    if let Some(box_val) = value.get("answer_box") {
        let title = box_val["title"].as_str().unwrap_or("Answer");
        let url = box_val["link"].as_str().unwrap_or("");
        let snippet = box_val["snippet"]
            .as_str()
            .or_else(|| box_val["answer"].as_str())
            .unwrap_or("");
        if !snippet.trim().is_empty() && is_safe_http_url(url) {
            push_item(title, url, snippet, "answer_box");
        }
    }

    if let Some(organic) = value.get("organic_results").and_then(Value::as_array) {
        for item in organic {
            let title = item["title"].as_str().unwrap_or("");
            let url = item["link"].as_str().unwrap_or("");
            let snippet = item["snippet"].as_str().unwrap_or("");
            let source = item["source"]
                .as_str()
                .or_else(|| item["displayed_link"].as_str())
                .unwrap_or("web");
            push_item(title, url, snippet, source);
        }
    }

    Ok(out)
}

/// Runs one privacy-scrubbed Google search through `serpapi.com`.
pub fn serpapi_search(
    query: &str,
    lang: Lang,
    max_results: usize,
    key: &SecretString,
    privacy: &PrivacyOptions,
    cancel: &WinHttpCancelHandle,
) -> Result<Vec<SearchResultItem>, String> {
    let clean_query = sanitize_search_query(query, privacy);
    if clean_query.is_empty() {
        return Err("Search query is empty after privacy scrubbing.".into());
    }
    let num = max_results.clamp(1, MAX_RESULTS_LIMIT);
    let hl = match lang {
        Lang::Vi => "vi",
        Lang::En => "en",
    };
    let path = format!(
        "/search.json?engine=google&q={}&num={}&hl={}",
        url_encode(&clean_query),
        num,
        hl
    );
    let (response, body) = crate::ai_security::serpapi_get(&path, key, cancel)?;
    if !response.ok() {
        let msg = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| v["error"].as_str().map(String::from))
            .map(|m| crate::ai_security::redact_secrets(&m))
            .unwrap_or_else(|| format!("HTTP {}", response.status));
        return Err(format!("SerpAPI error ({}): {msg}", response.status));
    }
    parse_serpapi_results(&body, num)
}

/// Extracts clickable `WebSource` citations from search results.
pub fn sources_from_items(items: &[SearchResultItem]) -> Vec<WebSource> {
    dedup_sources(
        items
            .iter()
            .map(|i| WebSource {
                title: i.title.clone(),
                url: i.url.clone(),
            })
            .collect(),
        MAX_SOURCES_DISPLAY,
    )
}

/// Formats search items as compact JSON for the `web_search` / `umalord_web_search` tool response.
pub fn format_results_for_tool(query: &str, items: &[SearchResultItem]) -> String {
    json!({
        "query": query,
        "provider": "serpapi",
        "claim_label": "online search",
        "results": items,
    })
    .to_string()
}

/// Formats concise online meta context to inject into advisor dossiers.
pub fn format_results_for_advisor(items: &[SearchResultItem]) -> String {
    let mut lines = Vec::new();
    for (i, item) in items.iter().take(MAX_RESULTS_LIMIT).enumerate() {
        let snippet = if item.snippet.is_empty() {
            String::new()
        } else {
            format!(" — {}", item.snippet)
        };
        lines.push(format!("{}. {} ({}){}", i + 1, item.title, item.url, snippet));
    }
    lines.join("\n")
}

/// Hybrid local + online search prompt directive appended when search is enabled.
pub fn hybrid_search_prompt_directive(effective: EffectiveSearch, lang: Lang) -> Option<String> {
    let (label, tool_hint) = match (effective, lang) {
        (EffectiveSearch::Native, Lang::Vi) => (
            "*tìm kiếm trực tuyến*",
            "Bạn có sẵn tìm kiếm web gốc của provider.",
        ),
        (EffectiveSearch::Native, Lang::En) => (
            "*online search*",
            "You have native provider web search enabled.",
        ),
        (EffectiveSearch::SerpApi, Lang::Vi) => (
            "*tìm kiếm trực tuyến*",
            "Bạn có thể gọi công cụ `umalord_web_search` (SerpAPI) tối đa 4 lần mỗi câu hỏi.",
        ),
        (EffectiveSearch::SerpApi, Lang::En) => (
            "*online search*",
            "You may call `umalord_web_search` (SerpAPI) up to 4 times per question.",
        ),
        (EffectiveSearch::MissingThirdPartyKey | EffectiveSearch::Off, _) => return None,
    };
    Some(match lang {
        Lang::Vi => format!(
            "[Hybrid Search: {tool_hint} Luôn ưu tiên dữ liệu game cục bộ và công cụ `umalord_*` (roster, cards.json, scenarios.json, sim) làm nguồn chính. Chỉ dùng tìm kiếm web để kiểm chứng hoặc bổ sung thông tin mới (banner, scenario mới/chưa kiểm chứng, meta sau CM 21, guide cộng đồng). Gắn nhãn rõ mọi thông tin lấy từ web là {label} kèm link nguồn; tuyệt đối không ghi đè số liệu từ dữ liệu local.]"
        ),
        Lang::En => format!(
            "[Hybrid Search: {tool_hint} Always prioritize local game data and `umalord_*` tools (roster, cards.json, scenarios.json, sim) first. Use web search only to verify or supplement recent banners, new/unverified scenarios, meta shifts past CM 21, or community guides. Label every web-sourced claim as {label} with source links; never override verified local game numbers.]"
        ),
    })
}

/// Short advisor system note when native search is enabled for Deck / Inheritance advisors.
pub fn advisor_native_search_note() -> &'static str {
    "Web search is enabled for this analysis: you may verify recent Global meta trends online, but every returned ID MUST come from the provided local dossier and obey legality rules. Label online meta mentions clearly as online search."
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_and_resolution_follow_defaults() {
        let cfg = SearchConfig::default();
        assert!(cfg.native_enabled);
        assert!(!cfg.third_party_enabled);
        assert!(cfg.advisors_enabled);

        assert_eq!(
            cfg.resolve(claude_search_capability("claude-sonnet-4-6"), false),
            EffectiveSearch::Native
        );
        assert_eq!(
            cfg.resolve(gemini_search_capability("gemini-helium"), false),
            EffectiveSearch::Native
        );
        assert_eq!(
            cfg.resolve(gemini_search_capability("gemini-2.5-flash"), false),
            EffectiveSearch::Native
        );
        assert_eq!(
            cfg.resolve(gemini_search_capability("gemini-embedding-001"), true),
            EffectiveSearch::Off
        );
        assert_eq!(
            cfg.resolve(gemini_search_capability("gemini-decision-2"), true),
            EffectiveSearch::Off
        );
        assert_eq!(
            cfg.resolve(gemini_search_capability("lyria-4"), true),
            EffectiveSearch::Off
        );
        assert_eq!(
            cfg.resolve(gemini_search_capability("gemini-4-live-translate"), true),
            EffectiveSearch::Off
        );
        assert_eq!(
            cfg.resolve(
                gemini_search_capability("gemini-2.5-computer-use-preview"),
                true
            ),
            EffectiveSearch::Off
        );
        assert_eq!(
            cfg.resolve(ollama_search_capability("qwen3:8b"), true),
            EffectiveSearch::Off
        );
        assert_eq!(
            cfg.resolve(opencode_search_capability("opencode/foo"), true),
            EffectiveSearch::Off
        );

        let third_on = SearchConfig {
            third_party_enabled: true,
            ..cfg
        };
        assert_eq!(
            third_on.resolve(ollama_search_capability("qwen3:8b"), false),
            EffectiveSearch::MissingThirdPartyKey
        );
        assert_eq!(
            third_on.resolve(ollama_search_capability("qwen3:8b"), true),
            EffectiveSearch::SerpApi
        );
    }

    #[test]
    fn url_encode_and_parse_serpapi_filter_unsafe_urls() {
        assert_eq!(url_encode("Oguri Cap CM 21"), "Oguri%20Cap%20CM%2021");
        let raw = r#"{
            "answer_box": {"title": "Guide", "link": "https://example.com/a", "snippet": "Good card"},
            "organic_results": [
                {"title": "Bad", "link": "javascript:alert(1)", "snippet": "nope"},
                {"title": "Dup", "link": "https://example.com/a", "snippet": "dup"},
                {"title": "Meta", "link": "https://gametora.com/umamusume", "snippet": "Tier S deck", "source": "GameTora"}
            ]
        }"#;
        let items = parse_serpapi_results(raw, 5).expect("valid json");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].url, "https://example.com/a");
        assert_eq!(items[1].url, "https://gametora.com/umamusume");
        assert_eq!(items[1].source, "GameTora");
    }

    #[test]
    fn sanitize_query_scrubs_secrets_and_trainer_name() {
        let privacy = PrivacyOptions {
            secrets: true,
            local_paths: true,
            trainer_name: Some("SecretTrainer".into()),
        };
        let q = sanitize_search_query("SecretTrainer AIzaSy1234567890abcdef Oguri Cap", &privacy);
        assert!(!q.contains("SecretTrainer"));
        assert!(!q.contains("AIzaSy"));
        assert!(q.contains("Oguri Cap"));
    }
}
