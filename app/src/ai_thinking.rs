//! Unified thinking & reasoning engine for non-thinking and thinking-capable AI models.
//!
//! Provides persisted settings (`ThinkingConfig`), data-driven native capability detection
//! across all four Ask backends, domain-aware `<think>...</think>` chat directives, leading
//! JSON `"reasoning"` directives for background advisors, and a UTF-8-safe incremental
//! streaming parser that separates thought blocks from visible assistant answers.

use serde::{Deserialize, Serialize};

use crate::ask_gemini;
use crate::ask_opencode::OllamaCapabilities;
use crate::lang::Lang;
use crate::settings;

pub const SETTING_MODE: &str = "ai_thinking_mode";
pub const SETTING_LAST_ON: &str = "ai_thinking_last_on";
pub const SETTING_DEPTH: &str = "ai_thinking_depth";
pub const SETTING_SHOW: &str = "ai_thinking_show";
pub const SETTING_ADVISORS: &str = "ai_thinking_advisors";

/// Model-family substrings whose built-in thinking is always on and cannot be disabled.
const ALWAYS_ON_THINKING_FAMILIES: &[&str] = &[
    "deepseek-r1",
    "deepseek-reasoner",
    "qwq",
    "openthinker",
    "phi4-reasoning",
    "exaone-deep",
    "o1",
    "o3",
    "o4",
];

/// Model-family substrings known to emit toggleable native reasoning/thinking tokens on Ollama.
const OLLAMA_THINKING_FAMILIES: &[&str] = &["qwen3", "gpt-oss", "cogito", "magistral"];

/// Model-family substrings known to emit toggleable native reasoning/thinking events on OpenCode.
const OPENCODE_OPTIONAL_THINKING_FAMILIES: &[&str] = &[
    "qwen3",
    "gpt-oss",
    "cogito",
    "magistral",
    "claude-opus",
    "claude-sonnet",
];

/// Recognized XML-style reasoning tags emitted by prompted or local reasoning models.
const THINK_TAGS: [(&str, &str); 3] = [
    ("<think>", "</think>"),
    ("<thinking>", "</thinking>"),
    ("<thought>", "</thought>"),
];

/// How UmaYu applies thinking & reasoning across models.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ThinkingMode {
    /// Use native thinking when the model supports it, or simulated `<think>` automatically when not.
    #[default]
    Auto,
    /// Always layer UmaYu's structured reasoning & verification checklist (works on both model classes).
    Enhanced,
    /// Disable simulated thinking directives and advisor reasoning configuration.
    Off,
}

impl ThinkingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Enhanced => "enhanced",
            Self::Off => "off",
        }
    }

    pub fn from_setting(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("enhanced") => Self::Enhanced,
            Some("off") => Self::Off,
            _ => Self::Auto,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Enhanced => "Enhanced",
            Self::Off => "Off",
        }
    }
}

/// Token & deliberation budget for both native thinking and structured checklists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ThinkingDepth {
    Low,
    #[default]
    Standard,
    Deep,
}

impl ThinkingDepth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Standard => "standard",
            Self::Deep => "deep",
        }
    }

    pub fn from_setting(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("low") => Self::Low,
            Some("deep") => Self::Deep,
            _ => Self::Standard,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Standard => "Std",
            Self::Deep => "Deep",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Standard => "Standard",
            Self::Deep => "Deep",
        }
    }
}

/// How a model supports thinking & reasoning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ThinkingCapability {
    /// Built-in automatic thinking that cannot be turned off.
    AlwaysOn,
    /// Native thinking that can be toggled on or off.
    OptionalNative,
    /// No native thinking; uses UmaYu's simulated `<think>...</think>` protocol when on.
    SimulatedOnly,
}

impl ThinkingCapability {
    pub fn is_always_on(self) -> bool {
        self == Self::AlwaysOn
    }

    pub fn supports_native(self) -> bool {
        matches!(self, Self::AlwaysOn | Self::OptionalNative)
    }

    pub fn can_toggle_off(self) -> bool {
        self != Self::AlwaysOn
    }
}

/// Resolved effective strategy for a given model and config.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EffectiveThinking {
    NativeOnly,
    NativePlusChecklist,
    Simulated,
    Off,
}

impl EffectiveThinking {
    pub fn uses_native(self) -> bool {
        matches!(self, Self::NativeOnly | Self::NativePlusChecklist)
    }

    pub fn uses_checklist(self) -> bool {
        matches!(self, Self::NativePlusChecklist | Self::Simulated)
    }
}

/// Persisted thinking configuration shared across Ask chat and logic advisors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ThinkingConfig {
    pub mode: ThinkingMode,
    /// Preferred active mode restored when manually toggling Thinking from Off back to On.
    pub last_on_mode: ThinkingMode,
    pub depth: ThinkingDepth,
    pub show_in_chat: bool,
    pub apply_to_advisors: bool,
}

impl Default for ThinkingConfig {
    fn default() -> Self {
        Self {
            mode: ThinkingMode::Auto,
            last_on_mode: ThinkingMode::Auto,
            depth: ThinkingDepth::Standard,
            show_in_chat: true,
            apply_to_advisors: true,
        }
    }
}

impl ThinkingConfig {
    pub fn load() -> Self {
        let mode_val = settings::get(SETTING_MODE);
        let last_on_val = settings::get(SETTING_LAST_ON);
        let depth_val = settings::get(SETTING_DEPTH);
        let mode = ThinkingMode::from_setting(mode_val.as_ref().and_then(|v| v.as_str()));
        let parsed_last_on =
            ThinkingMode::from_setting(last_on_val.as_ref().and_then(|v| v.as_str()));
        let last_on_mode = match (parsed_last_on, mode) {
            (ThinkingMode::Off, ThinkingMode::Enhanced) => ThinkingMode::Enhanced,
            (ThinkingMode::Off, _) => ThinkingMode::Auto,
            (on, _) => on,
        };
        let depth = ThinkingDepth::from_setting(depth_val.as_ref().and_then(|v| v.as_str()));
        let show_in_chat = settings::get(SETTING_SHOW)
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let apply_to_advisors = settings::get(SETTING_ADVISORS)
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        Self {
            mode,
            last_on_mode,
            depth,
            show_in_chat,
            apply_to_advisors,
        }
    }

    pub fn save(self) {
        let last_on = if self.last_on_mode == ThinkingMode::Off {
            ThinkingMode::Auto
        } else {
            self.last_on_mode
        };
        settings::set(SETTING_MODE, serde_json::json!(self.mode.as_str()));
        settings::set(SETTING_LAST_ON, serde_json::json!(last_on.as_str()));
        settings::set(SETTING_DEPTH, serde_json::json!(self.depth.as_str()));
        settings::set(SETTING_SHOW, serde_json::json!(self.show_in_chat));
        settings::set(SETTING_ADVISORS, serde_json::json!(self.apply_to_advisors));
    }

    pub fn resolve(self, cap: ThinkingCapability) -> EffectiveThinking {
        resolve(self, cap)
    }

    pub fn is_effectively_on(self, cap: ThinkingCapability) -> bool {
        self.resolve(cap) != EffectiveThinking::Off
    }

    /// Manually toggles Thinking ON/OFF for toggleable models.
    ///
    /// Returns `false` without mutating when the active model has `AlwaysOn` built-in thinking.
    pub fn toggle_manual(&mut self, cap: ThinkingCapability) -> bool {
        if !cap.can_toggle_off() {
            return false;
        }
        if self.mode == ThinkingMode::Off {
            self.mode = if self.last_on_mode == ThinkingMode::Off {
                ThinkingMode::Auto
            } else {
                self.last_on_mode
            };
        } else {
            self.last_on_mode = self.mode;
            self.mode = ThinkingMode::Off;
        }
        true
    }

    /// Keeps `last_on_mode` synchronized when the user picks an active mode explicitly.
    pub fn sync_last_on(&mut self) {
        if self.mode != ThinkingMode::Off {
            self.last_on_mode = self.mode;
        }
    }

    pub fn advisor_active(self) -> bool {
        self.apply_to_advisors && self.mode != ThinkingMode::Off
    }

    pub fn advisor_sig(self) -> (ThinkingMode, ThinkingDepth, bool) {
        (self.mode, self.depth, self.apply_to_advisors)
    }

    /// Compact label for Ask header / sidebar status pill.
    pub fn pill_label(self, cap: ThinkingCapability) -> String {
        if cap.is_always_on() {
            let mode_label = match self.mode {
                ThinkingMode::Enhanced => ThinkingMode::Enhanced.short_label(),
                ThinkingMode::Auto | ThinkingMode::Off => ThinkingMode::Auto.short_label(),
            };
            return format!(
                "🧠 {} · {} 🔒",
                t!(mode_label),
                t!(self.depth.short_label())
            );
        }
        match self.mode {
            ThinkingMode::Off => format!("🧠 {}", t!("Off")),
            _ => format!(
                "🧠 {} · {}",
                t!(self.mode.short_label()),
                t!(self.depth.short_label())
            ),
        }
    }
}

/// Resolves the effective chat thinking strategy from config and backend capability.
pub(crate) fn resolve(config: ThinkingConfig, cap: ThinkingCapability) -> EffectiveThinking {
    match (config.mode, cap) {
        (ThinkingMode::Off, ThinkingCapability::AlwaysOn) => EffectiveThinking::NativeOnly,
        (ThinkingMode::Off, _) => EffectiveThinking::Off,
        (ThinkingMode::Auto, ThinkingCapability::AlwaysOn | ThinkingCapability::OptionalNative) => {
            EffectiveThinking::NativeOnly
        }
        (ThinkingMode::Auto, ThinkingCapability::SimulatedOnly) => EffectiveThinking::Simulated,
        (
            ThinkingMode::Enhanced,
            ThinkingCapability::AlwaysOn | ThinkingCapability::OptionalNative,
        ) => EffectiveThinking::NativePlusChecklist,
        (ThinkingMode::Enhanced, ThinkingCapability::SimulatedOnly) => {
            EffectiveThinking::Simulated
        }
    }
}

/// Localized status summary shown in Settings and Ask header tooltips.
pub(crate) fn strategy_summary(
    effective: EffectiveThinking,
    cap: ThinkingCapability,
    depth: ThinkingDepth,
) -> String {
    let depth_text = t!(depth.label());
    match effective {
        EffectiveThinking::NativeOnly if cap.is_always_on() => {
            tf!("Built-in thinking (always on) · {}", depth_text)
        }
        EffectiveThinking::NativeOnly => tf!("Native thinking · {}", depth_text),
        EffectiveThinking::NativePlusChecklist if cap.is_always_on() => {
            tf!("Built-in thinking (always on) + checklist · {}", depth_text)
        }
        EffectiveThinking::NativePlusChecklist => {
            tf!("Native thinking + structured checklist · {}", depth_text)
        }
        EffectiveThinking::Simulated if cap.supports_native() => {
            tf!("Structured reasoning · {}", depth_text)
        }
        EffectiveThinking::Simulated => {
            tf!("Simulated thinking (non-thinking model) · {}", depth_text)
        }
        EffectiveThinking::Off => t!("Thinking off").to_string(),
    }
}

pub(crate) fn claude_thinking_capability(updates_flag: bool) -> ThinkingCapability {
    if updates_flag {
        ThinkingCapability::OptionalNative
    } else {
        ThinkingCapability::SimulatedOnly
    }
}

pub(crate) fn gemini_thinking_capability(model_id: &str) -> ThinkingCapability {
    let clean = model_id
        .trim()
        .strip_prefix("models/")
        .unwrap_or(model_id.trim())
        .to_ascii_lowercase();
    if !ask_gemini::model_supports_native_thinking(&clean) {
        return ThinkingCapability::SimulatedOnly;
    }
    // Gemini Helium and Flash Lite variants support `thinkingLevel: "minimal"`, and Gemini 2.5
    // Flash variants accept `thinkingBudget: 0`, so thinking can be toggled cleanly.
    // Gemini 4 (Carbon/Neon/Hydrogen), Gemini 3.8 Flash, Gemini 3.1 Pro and Gemini 2.5 Pro stay AlwaysOn.
    if clean.starts_with("gemini-helium")
        || clean.starts_with("gemini-3.5-flash-lite")
        || clean.starts_with("gemini-3.1-flash-lite")
        || clean.starts_with("gemini-2.5-flash")
    {
        ThinkingCapability::OptionalNative
    } else {
        ThinkingCapability::AlwaysOn
    }
}

fn model_matches_family(model: &str, families: &[&str]) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);
    let base = short.split(':').next().unwrap_or(short);
    families.iter().any(|fam| {
        if fam.len() <= 2 {
            // Avoid matching short tokens like "o1"/"o3"/"o4" inside unrelated words.
            base == *fam
                || base
                    .strip_prefix(fam)
                    .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('.'))
        } else {
            short.contains(fam)
        }
    })
}

pub(crate) fn ollama_thinking_capability(
    caps: Option<&OllamaCapabilities>,
    model: &str,
) -> ThinkingCapability {
    if model_matches_family(model, ALWAYS_ON_THINKING_FAMILIES) {
        return ThinkingCapability::AlwaysOn;
    }
    if caps.is_some_and(|c| c.thinking) || model_matches_family(model, OLLAMA_THINKING_FAMILIES) {
        return ThinkingCapability::OptionalNative;
    }
    ThinkingCapability::SimulatedOnly
}

pub(crate) fn opencode_thinking_capability(model: &str) -> ThinkingCapability {
    if model_matches_family(model, ALWAYS_ON_THINKING_FAMILIES) {
        return ThinkingCapability::AlwaysOn;
    }
    let lower = model.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);
    if short.starts_with("gemini-") {
        return gemini_thinking_capability(short);
    }
    if model_matches_family(model, OPENCODE_OPTIONAL_THINKING_FAMILIES) {
        return ThinkingCapability::OptionalNative;
    }
    ThinkingCapability::SimulatedOnly
}

pub(crate) fn commandcode_thinking_capability(model: &str) -> ThinkingCapability {
    opencode_thinking_capability(model)
}

/// Thinking token budget sent to Gemini 2.5 `thinkingConfig.thinkingBudget`.
pub(crate) fn gemini_budget(depth: ThinkingDepth) -> u32 {
    match depth {
        ThinkingDepth::Low => 2048,
        ThinkingDepth::Standard => 8192,
        ThinkingDepth::Deep => 16_384,
    }
}

/// Thinking level sent to Gemini 3 / 4 / Helium `thinkingConfig.thinkingLevel`.
pub(crate) fn gemini_thinking_level(depth: ThinkingDepth) -> &'static str {
    match depth {
        ThinkingDepth::Low => "low",
        ThinkingDepth::Standard => "medium",
        ThinkingDepth::Deep => "high",
    }
}

/// Output token floor for Gemini advisor calls so thinking tokens do not truncate JSON.
pub(crate) fn gemini_advisor_max_tokens(depth: ThinkingDepth, requested: u32) -> u32 {
    let floor = match depth {
        ThinkingDepth::Deep => 24_576,
        ThinkingDepth::Low | ThinkingDepth::Standard => 16_384,
    };
    requested.max(floor)
}

/// Extra output-token headroom for Claude/Ollama native-thinking advisor calls.
pub(crate) fn advisor_reasoning_room(depth: ThinkingDepth) -> u32 {
    match depth {
        ThinkingDepth::Low => 1024,
        ThinkingDepth::Standard => 3072,
        ThinkingDepth::Deep => 6144,
    }
}

/// Builds the domain-aware `<think>...</think>` reasoning directive for Ask chat.
///
/// Returns `None` when the strategy is `Off` or `NativeOnly`.
pub(crate) fn chat_thinking_directive(
    effective: EffectiveThinking,
    depth: ThinkingDepth,
    lang: Lang,
) -> Option<String> {
    if !effective.uses_checklist() {
        return None;
    }
    let lang_hint = match lang {
        Lang::Vi => "Write the <think> scratchpad briefly in Vietnamese or English, and write the final answer strictly in Vietnamese (keeping official Uma Musume proper nouns and community terms in English).",
        Lang::En => "Write the <think> scratchpad briefly in English, and write the final answer in English.",
    };
    let steps = match depth {
        ThinkingDepth::Low => {
            "Before answering, open a `<think>...</think>` block with 3 short bullets:\n\
             - Goal: what the user is asking and which scenario/event/style applies.\n\
             - Facts: verify owned LB/level, stats, aptitudes, or tool output you actually read.\n\
             - Answer plan: the direct recommendation and claim labels."
        }
        ThinkingDepth::Standard => {
            "Before answering, open a `<think>...</think>` block and work through 4 concise steps:\n\
             1. Goal & constraints: event/CM (announced vs estimated), scenario, style, distance, budget.\n\
             2. Verified data: owned umas/cards at their actual LB and level (never assume MLB), aptitudes, stamina/SP, and tool results already returned.\n\
             3. Trade-offs: compare at least 2 options before picking; keep deck rules (no trainee self-card, no duplicate character, 5 own + 1 Friend Borrow).\n\
             4. Grounding check: confirm every number comes from data/tools/simulation, label claims (data / simulation / community meta / opinion), and never invent IDs."
        }
        ThinkingDepth::Deep => {
            "Before answering, open a `<think>...</think>` block and run a thorough deliberation with adversarial self-critique:\n\
             1. Goal & scope: event/CM (announced vs estimated), scenario mechanics, surface/distance/style, and user constraints.\n\
             2. Evidence audit: check owned roster LB/level, growth, aptitudes, race course/conditions, disabled CM skills, and every returned tool output.\n\
             3. Option comparison: weigh strengths, stat gaps, stamina safety, and skill synergy across viable alternatives.\n\
             4. Self-critique: explicitly check for trainee self-card conflict, duplicate character in a 6-card deck, wrong LB/level effects, unverified simulation claims, missing pink/blue sparks, or fabricated IDs/numbers.\n\
             5. Final plan: concise, grounded answer with clear claim labels."
        }
    };
    let closing = "Close `</think>` before your final user-facing answer. Do not mention this protocol in your answer. Skip `<think>` only when emitting an intermediate tool call.";
    Some(format!("<reasoning_protocol>\n{steps}\n{lang_hint}\n{closing}\n</reasoning_protocol>"))
}

/// Builds the leading JSON `"reasoning"` schema directive for background logic advisors.
pub(crate) fn advisor_reasoning_directive(depth: ThinkingDepth, schema_fields: &str) -> String {
    let rigor = match depth {
        ThinkingDepth::Low => "Keep each reasoning field to one crisp sentence.",
        ThinkingDepth::Standard => {
            "In each reasoning field, cite concrete numbers, aptitudes, stamina/SP/LB facts, or trade-offs from the input."
        }
        ThinkingDepth::Deep => {
            "In each reasoning field, compare alternatives thoroughly and double-check every legality rule (no trainee character, no duplicate character, exact owned LB/level, and gap coverage) before committing to IDs."
        }
    };
    format!(
        "Output a leading \"reasoning\" object FIRST before the selection array so you deliberate before choosing any IDs: {schema_fields}. {rigor}"
    )
}

/// Output chunk produced by `ThinkStreamParser`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ThinkChunk {
    Thinking(String),
    Answer(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParserState {
    Answer,
    Thinking(usize),
}

/// Incremental, UTF-8-safe parser for `<think>`, `<thinking>`, and `<thought>` blocks.
#[derive(Clone, Debug)]
pub(crate) struct ThinkStreamParser {
    state: ParserState,
    pending: String,
    trim_after_close: bool,
}

impl Default for ThinkStreamParser {
    fn default() -> Self {
        Self::new()
    }
}

impl ThinkStreamParser {
    pub fn new() -> Self {
        Self {
            state: ParserState::Answer,
            pending: String::new(),
            trim_after_close: false,
        }
    }

    pub fn reset(&mut self) {
        self.state = ParserState::Answer;
        self.pending.clear();
        self.trim_after_close = false;
    }

    /// Feeds the next streamed UTF-8 chunk and returns separated thinking/answer chunks.
    pub fn push(&mut self, chunk: &str) -> Vec<ThinkChunk> {
        if chunk.is_empty() && self.pending.is_empty() {
            return Vec::new();
        }
        let mut buf = std::mem::take(&mut self.pending);
        buf.push_str(chunk);
        let mut out = Vec::new();
        let mut answer_acc = String::new();
        let mut think_acc = String::new();
        let mut pos = 0;

        while pos < buf.len() {
            let rest = &buf[pos..];
            if self.trim_after_close && matches!(self.state, ParserState::Answer) {
                let trimmed_len = rest.len() - rest.trim_start_matches([' ', '\t', '\r', '\n']).len();
                if trimmed_len == rest.len() {
                    break;
                }
                pos += trimmed_len;
                self.trim_after_close = false;
                continue;
            }

            let Some(rel_lt) = rest.find('<') else {
                match self.state {
                    ParserState::Answer => answer_acc.push_str(rest),
                    ParserState::Thinking(_) => think_acc.push_str(rest),
                }
                break;
            };

            if rel_lt > 0 {
                let before = &rest[..rel_lt];
                match self.state {
                    ParserState::Answer => answer_acc.push_str(before),
                    ParserState::Thinking(_) => think_acc.push_str(before),
                }
                pos += rel_lt;
            }

            let tag_rest = &buf[pos..];
            match self.state {
                ParserState::Answer => {
                    if let Some((idx, len)) = match_open_tag(tag_rest) {
                        flush_chunk(&mut out, &mut answer_acc, false);
                        self.state = ParserState::Thinking(idx);
                        pos += len;
                    } else if is_open_tag_prefix(tag_rest) {
                        self.pending.push_str(tag_rest);
                        break;
                    } else {
                        answer_acc.push('<');
                        pos += 1;
                    }
                }
                ParserState::Thinking(idx) => {
                    let close = THINK_TAGS[idx].1;
                    if starts_with_ignore_ascii_case(tag_rest, close) {
                        flush_chunk(&mut out, &mut think_acc, true);
                        self.state = ParserState::Answer;
                        self.trim_after_close = true;
                        pos += close.len();
                    } else if is_prefix_ignore_ascii_case(tag_rest, close) {
                        self.pending.push_str(tag_rest);
                        break;
                    } else {
                        think_acc.push('<');
                        pos += 1;
                    }
                }
            }
        }

        flush_chunk(&mut out, &mut think_acc, true);
        flush_chunk(&mut out, &mut answer_acc, false);
        out
    }

    /// Flushes any buffered partial tag at end-of-stream so text is never swallowed.
    pub fn finish(&mut self) -> Vec<ThinkChunk> {
        let mut out = Vec::new();
        let tail = std::mem::take(&mut self.pending);
        if !tail.is_empty() {
            match self.state {
                ParserState::Answer => out.push(ThinkChunk::Answer(tail)),
                ParserState::Thinking(_) => out.push(ThinkChunk::Thinking(tail)),
            }
        }
        self.reset();
        out
    }
}

/// Removes all `<think>...</think>` / `<thinking>...</thinking>` / `<thought>...</thought>`
/// blocks (including an unclosed trailing block) from text.
pub(crate) fn strip_simulated_thinking(text: &str) -> String {
    let mut parser = ThinkStreamParser::new();
    let mut out = String::with_capacity(text.len());
    for chunk in parser.push(text).into_iter().chain(parser.finish()) {
        if let ThinkChunk::Answer(a) = chunk {
            out.push_str(&a);
        }
    }
    out
}

fn flush_chunk(out: &mut Vec<ThinkChunk>, buf: &mut String, thinking: bool) {
    if buf.is_empty() {
        return;
    }
    let taken = std::mem::take(buf);
    out.push(if thinking {
        ThinkChunk::Thinking(taken)
    } else {
        ThinkChunk::Answer(taken)
    });
}

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.len() >= prefix.len()
        && text.is_char_boundary(prefix.len())
        && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn is_prefix_ignore_ascii_case(text: &str, full: &str) -> bool {
    !text.is_empty()
        && text.len() < full.len()
        && full.is_char_boundary(text.len())
        && text.eq_ignore_ascii_case(&full[..text.len()])
}

fn match_open_tag(text: &str) -> Option<(usize, usize)> {
    THINK_TAGS
        .iter()
        .enumerate()
        .find(|(_, (open, _))| starts_with_ignore_ascii_case(text, open))
        .map(|(idx, (open, _))| (idx, open.len()))
}

fn is_open_tag_prefix(text: &str) -> bool {
    THINK_TAGS
        .iter()
        .any(|(open, _)| is_prefix_ignore_ascii_case(text, open))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coalesce_chunks(chunks: Vec<ThinkChunk>) -> Vec<ThinkChunk> {
        let mut merged: Vec<ThinkChunk> = Vec::new();
        for chunk in chunks {
            match (merged.last_mut(), chunk) {
                (Some(ThinkChunk::Thinking(prev)), ThinkChunk::Thinking(next))
                | (Some(ThinkChunk::Answer(prev)), ThinkChunk::Answer(next)) => {
                    prev.push_str(&next);
                }
                (_, next) => merged.push(next),
            }
        }
        merged
    }

    #[test]
    fn parser_splits_split_chunks_and_trims_after_close() {
        let mut p = ThinkStreamParser::new();
        let mut chunks = Vec::new();
        for piece in ["<th", "ink>Step ", "1</t", "hink>\r\n\r\nFinal ", "answer."] {
            chunks.extend(p.push(piece));
        }
        chunks.extend(p.finish());
        assert_eq!(
            chunks,
            vec![
                ThinkChunk::Thinking("Step ".into()),
                ThinkChunk::Thinking("1".into()),
                ThinkChunk::Answer("Final ".into()),
                ThinkChunk::Answer("answer.".into()),
            ]
        );
        assert_eq!(
            coalesce_chunks(chunks),
            vec![
                ThinkChunk::Thinking("Step 1".into()),
                ThinkChunk::Answer("Final answer.".into()),
            ]
        );
    }

    #[test]
    fn parser_supports_aliases_and_preserves_other_angle_brackets() {
        let mut p = ThinkStreamParser::new();
        let mut out = p.push("Use <b>care</b> <thought>check LB</thought>\nOK");
        out.extend(p.finish());
        assert_eq!(
            out,
            vec![
                ThinkChunk::Answer("Use <b>care</b> ".into()),
                ThinkChunk::Thinking("check LB".into()),
                ThinkChunk::Answer("OK".into()),
            ]
        );
        assert_eq!(
            strip_simulated_thinking("<thinking>draft</thinking>\n\nHello"),
            "Hello"
        );
    }

    #[test]
    fn parser_handles_unclosed_tag_and_utf8_boundaries() {
        let mut p = ThinkStreamParser::new();
        let mut out = p.push("<think>Kiểm tra chỉ số trước");
        out.extend(p.push(" khi trả lời</th"));
        out.extend(p.finish());
        assert_eq!(
            out,
            vec![
                ThinkChunk::Thinking("Kiểm tra chỉ số trước".into()),
                ThinkChunk::Thinking(" khi trả lời".into()),
                ThinkChunk::Thinking("</th".into()),
            ]
        );
        assert_eq!(
            coalesce_chunks(out),
            vec![ThinkChunk::Thinking(
                "Kiểm tra chỉ số trước khi trả lời</th".into()
            )]
        );
        assert_eq!(
            strip_simulated_thinking("Before <think>unclosed tail"),
            "Before "
        );
    }

    #[test]
    fn capability_resolution_covers_all_four_backends() {
        let auto = ThinkingConfig {
            mode: ThinkingMode::Auto,
            last_on_mode: ThinkingMode::Auto,
            depth: ThinkingDepth::Standard,
            show_in_chat: true,
            apply_to_advisors: true,
        };
        let enhanced = ThinkingConfig {
            mode: ThinkingMode::Enhanced,
            last_on_mode: ThinkingMode::Enhanced,
            ..auto
        };
        let off = ThinkingConfig {
            mode: ThinkingMode::Off,
            last_on_mode: ThinkingMode::Auto,
            ..auto
        };

        assert_eq!(
            claude_thinking_capability(true),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            claude_thinking_capability(false),
            ThinkingCapability::SimulatedOnly
        );
        assert_eq!(
            resolve(auto, claude_thinking_capability(true)),
            EffectiveThinking::NativeOnly
        );
        assert_eq!(
            resolve(auto, claude_thinking_capability(false)),
            EffectiveThinking::Simulated
        );
        assert_eq!(
            resolve(enhanced, claude_thinking_capability(true)),
            EffectiveThinking::NativePlusChecklist
        );
        assert_eq!(
            resolve(off, ThinkingCapability::OptionalNative),
            EffectiveThinking::Off
        );
        assert_eq!(
            resolve(off, ThinkingCapability::SimulatedOnly),
            EffectiveThinking::Off
        );
        // AlwaysOn reasoning models must resist ThinkingMode::Off.
        assert_eq!(
            resolve(off, ThinkingCapability::AlwaysOn),
            EffectiveThinking::NativeOnly
        );
        assert!(off.is_effectively_on(ThinkingCapability::AlwaysOn));
        assert!(!off.is_effectively_on(ThinkingCapability::OptionalNative));

        assert_eq!(
            gemini_thinking_capability("gemini-helium"),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            gemini_thinking_capability("gemini-3.5-flash-lite"),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            gemini_thinking_capability("gemini-3.1-flash-lite"),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            gemini_thinking_capability("gemini-3.1-flash-lite-preview"),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            gemini_thinking_capability("gemini-2.5-flash"),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            gemini_thinking_capability("gemini-2.5-flash-lite"),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            gemini_thinking_capability("gemini-2.5-pro"),
            ThinkingCapability::AlwaysOn
        );
        assert_eq!(
            gemini_thinking_capability("gemini-3.8-flash"),
            ThinkingCapability::AlwaysOn
        );
        assert_eq!(
            gemini_thinking_capability("gemini-3.1-pro-preview"),
            ThinkingCapability::AlwaysOn
        );
        assert_eq!(
            gemini_thinking_capability("gemini-4-carbon"),
            ThinkingCapability::AlwaysOn
        );
        assert_eq!(
            gemini_thinking_capability("gemini-4-neon"),
            ThinkingCapability::AlwaysOn
        );
        assert_eq!(
            gemini_thinking_capability("gemini-4-hydrogen"),
            ThinkingCapability::AlwaysOn
        );
        assert_eq!(
            gemini_thinking_capability("gemini-2.0-flash"),
            ThinkingCapability::SimulatedOnly
        );
        assert_eq!(
            gemini_thinking_capability("gemini-embedding-001"),
            ThinkingCapability::SimulatedOnly
        );
        assert_eq!(
            gemini_thinking_capability("gemini-decision-2"),
            ThinkingCapability::SimulatedOnly
        );
        assert_eq!(
            gemini_thinking_capability("lyria-4"),
            ThinkingCapability::SimulatedOnly
        );
        assert_eq!(
            gemini_thinking_capability("gemini-2.5-computer-use-preview"),
            ThinkingCapability::SimulatedOnly
        );

        let caps = OllamaCapabilities {
            tools: true,
            vision: false,
            thinking: true,
            context_length: Some(32768),
        };
        assert_eq!(
            ollama_thinking_capability(Some(&caps), "custom-model:latest"),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            ollama_thinking_capability(None, "qwen3:8b"),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            ollama_thinking_capability(None, "deepseek-r1:14b"),
            ThinkingCapability::AlwaysOn
        );
        assert_eq!(
            ollama_thinking_capability(None, "qwq:32b"),
            ThinkingCapability::AlwaysOn
        );
        assert_eq!(
            ollama_thinking_capability(None, "llama3.1:8b"),
            ThinkingCapability::SimulatedOnly
        );

        assert_eq!(
            opencode_thinking_capability("anthropic/claude-sonnet-5-5"),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            opencode_thinking_capability("openai/o3-mini"),
            ThinkingCapability::AlwaysOn
        );
        assert_eq!(
            opencode_thinking_capability("google/gemini-3.8-flash"),
            ThinkingCapability::AlwaysOn
        );
        assert_eq!(
            opencode_thinking_capability("google/gemini-2.5-flash"),
            ThinkingCapability::OptionalNative
        );
        assert_eq!(
            opencode_thinking_capability("local/llama3-8b"),
            ThinkingCapability::SimulatedOnly
        );
    }

    #[test]
    fn toggle_manual_restores_last_on_mode_and_locks_always_on() {
        let mut cfg = ThinkingConfig {
            mode: ThinkingMode::Enhanced,
            last_on_mode: ThinkingMode::Enhanced,
            ..ThinkingConfig::default()
        };
        // AlwaysOn refuses to toggle off or mutate state.
        assert!(!cfg.toggle_manual(ThinkingCapability::AlwaysOn));
        assert_eq!(cfg.mode, ThinkingMode::Enhanced);
        assert!(cfg.pill_label(ThinkingCapability::AlwaysOn).contains("🔒"));

        // OptionalNative toggles Off, preserving Enhanced as last_on_mode, then restores it.
        assert!(cfg.toggle_manual(ThinkingCapability::OptionalNative));
        assert_eq!(cfg.mode, ThinkingMode::Off);
        assert_eq!(cfg.last_on_mode, ThinkingMode::Enhanced);
        assert!(cfg.toggle_manual(ThinkingCapability::OptionalNative));
        assert_eq!(cfg.mode, ThinkingMode::Enhanced);

        // Even if Off is persisted, AlwaysOn pill never falsely says Off.
        cfg.mode = ThinkingMode::Off;
        let locked_pill = cfg.pill_label(ThinkingCapability::AlwaysOn);
        assert!(locked_pill.contains("Auto"));
        assert!(locked_pill.contains("🔒"));
        assert!(!locked_pill.contains("Off"));
    }

    #[test]
    fn prompt_directives_and_budgets_scale_with_depth() {
        assert!(chat_thinking_directive(EffectiveThinking::Off, ThinkingDepth::Deep, Lang::En).is_none());
        assert!(chat_thinking_directive(EffectiveThinking::NativeOnly, ThinkingDepth::Standard, Lang::En).is_none());
        let vi = chat_thinking_directive(EffectiveThinking::Simulated, ThinkingDepth::Deep, Lang::Vi)
            .expect("simulated prompt");
        assert!(vi.contains("<think>...</think>"));
        assert!(vi.contains("Vietnamese"));
        assert!(gemini_budget(ThinkingDepth::Low) < gemini_budget(ThinkingDepth::Standard));
        assert!(gemini_budget(ThinkingDepth::Standard) < gemini_budget(ThinkingDepth::Deep));
        assert!(gemini_advisor_max_tokens(ThinkingDepth::Deep, 8192) >= 24_576);
        let dir = advisor_reasoning_directive(
            ThinkingDepth::Standard,
            r#"{"gaps":"..."}"#,
        );
        assert!(dir.contains("\"reasoning\""));
    }
}
