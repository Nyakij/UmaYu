//! Watchdog guardrails for the Ask assistant: stall detection, streaming text loop breaking,
//! repeated tool-call interception, and a deterministic post-turn grounding audit.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Silence before the slow-request warning.
pub const SLOW_WARNING_AFTER: Duration = Duration::from_secs(45);
/// Silence before the request is treated as stalled.
pub const HARD_STALL_AFTER: Duration = Duration::from_secs(120);

const REPEAT_MIN_CYCLES: usize = 4;
const SENTENCE_MIN_CHARS: usize = 24;
const SENTENCE_MAX_CHARS: usize = 600;
const LINE_REPEAT_LIMIT: usize = 5;
const CYCLE_MIN_CHARS: usize = 8;
const CYCLE_MAX_CHARS: usize = 160;
const TAIL_LIMIT: usize = 8 * 1024;
const TOOL_REPEAT_LIMIT: u32 = 3;
const TOOL_ERROR_STREAK_LIMIT: u32 = 4;

/// Tools whose output counts as a simulation result for grounding checks.
pub const SIM_TOOLS: [&str; 7] = [
    "auto_pick_skills",
    "simulate_skills",
    "run_compare",
    "run_skill_chart",
    "run_stamina",
    "stat_sensitivity",
    "career_sim",
];

/// Why the watchdog considers the answer stalled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchdogSignal {
    SlowWarning(Duration),
    HardStall(Duration),
}

/// A stall/hang detector for one question. Active `Long` simulations and pending `Write`
/// approvals pause the timer so they never trigger a false stall.
#[derive(Default)]
pub struct StallDetector {
    started: Option<Instant>,
    last_event: Option<Instant>,
    waiting_on_sim: bool,
    waiting_on_approval: bool,
    slow_emitted: bool,
    hard_emitted: bool,
}

impl StallDetector {
    pub fn start(&mut self, now: Instant) {
        self.started = Some(now);
        self.last_event = Some(now);
        self.waiting_on_sim = false;
        self.waiting_on_approval = false;
        self.slow_emitted = false;
        self.hard_emitted = false;
    }

    pub fn stop(&mut self) {
        self.started = None;
        self.last_event = None;
        self.waiting_on_sim = false;
        self.waiting_on_approval = false;
    }

    pub fn is_active(&self) -> bool {
        self.started.is_some()
    }

    pub fn note_event(&mut self, now: Instant) {
        if self.started.is_some() {
            self.last_event = Some(now);
        }
    }

    /// A new model request starts inside the same question: reset the silence clock and the
    /// emitted stages, but keep the question active.
    pub fn request_started(&mut self, now: Instant) {
        if self.started.is_some() {
            self.last_event = Some(now);
            self.slow_emitted = false;
            self.hard_emitted = false;
        }
    }

    pub fn set_waiting_on_sim(&mut self, waiting: bool) {
        self.waiting_on_sim = waiting;
    }

    pub fn set_waiting_on_approval(&mut self, waiting: bool) {
        self.waiting_on_approval = waiting;
    }

    pub fn poll(&mut self, now: Instant) -> Option<WatchdogSignal> {
        let _ = self.started?;
        if self.waiting_on_sim || self.waiting_on_approval {
            self.last_event = Some(now);
            return None;
        }
        let last = self.last_event.unwrap_or(now);
        let elapsed = now.saturating_duration_since(last);
        if !self.hard_emitted && elapsed >= HARD_STALL_AFTER {
            self.hard_emitted = true;
            self.slow_emitted = true;
            Some(WatchdogSignal::HardStall(elapsed))
        } else if !self.slow_emitted && elapsed >= SLOW_WARNING_AFTER {
            self.slow_emitted = true;
            Some(WatchdogSignal::SlowWarning(elapsed))
        } else {
            None
        }
    }
}

/// The kind of degenerate repetition caught in streamed assistant text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoopKind {
    RepeatedSentence,
    RepeatedLine,
    CyclicNgram,
}

/// Result of a text-loop check: how much of the trailing degenerate output to cut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextLoopHit {
    pub kind: LoopKind,
    /// Bytes to remove from the end of the assistant text, keeping the first coherent copy.
    pub trim_tail_bytes: usize,
}

/// Rolling detector for repeated sentences, repeated lines and cyclic n-grams.
#[derive(Default)]
pub struct TextLoopGuard {
    tail: String,
}

impl TextLoopGuard {
    pub fn reset(&mut self) {
        self.tail.clear();
    }

    pub fn feed(&mut self, chunk: &str) -> Option<TextLoopHit> {
        if chunk.is_empty() {
            return None;
        }
        self.tail.push_str(chunk);
        trim_front_to_limit(&mut self.tail, TAIL_LIMIT);
        let (clean, offsets) = prose_for_loop(&self.tail);
        if clean.trim().is_empty() {
            return None;
        }
        let mut hit = detect_tail(&clean)?;
        let clean_keep = clean.len().saturating_sub(hit.trim_tail_bytes);
        let orig_keep = orig_offset_for_clean(&clean, &offsets, clean_keep, self.tail.len());
        if orig_keep >= self.tail.len() {
            return None;
        }
        hit.trim_tail_bytes = self.tail.len() - orig_keep;
        Some(hit)
    }
}

fn is_visual_fence_lang(lang: &str) -> bool {
    matches!(
        lang.trim().to_ascii_lowercase().as_str(),
        "mermaid" | "diagram" | "chart" | "grid" | "boxes" | "deck" | "followups"
    )
}

fn fence_open_watchdog(trimmed: &str) -> Option<(usize, &str)> {
    let ticks = trimmed.bytes().take_while(|b| *b == b'`').count();
    if ticks < 3 {
        return None;
    }
    let info = trimmed[ticks..].trim();
    if info.contains('`') {
        return None;
    }
    if let Some(first) = info.chars().next()
        && !(first.is_alphanumeric() || matches!(first, '-' | '_' | '+' | '.'))
    {
        return None;
    }
    let lang_end = info
        .find(|c: char| c.is_whitespace())
        .unwrap_or(info.len());
    Some((ticks, &info[..lang_end]))
}

fn fence_close_watchdog(trimmed: &str, ticks: usize) -> bool {
    let n = trimmed.bytes().take_while(|b| *b == b'`').count();
    n >= ticks && trimmed[n..].trim().is_empty()
}

fn is_table_block_line(trimmed: &str) -> bool {
    if trimmed.starts_with('|') || trimmed.ends_with('|') {
        return true;
    }
    trimmed.contains('|')
        && trimmed
            .chars()
            .all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn prose_for_loop(text: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(text.len());
    let mut offsets: Vec<usize> = Vec::with_capacity(text.len());
    let mut fence: Option<(usize, bool)> = None;
    let mut pos = 0usize;
    for line in text.split_inclusive('\n') {
        let has_newline = line.ends_with('\n');
        let content = line.trim_end_matches(['\r', '\n']);
        let content_len = content.len();
        let trimmed = content.trim_start();
        let mut keep_content = true;
        if let Some((ticks, masked)) = fence {
            if fence_close_watchdog(trimmed, ticks) {
                fence = None;
                keep_content = !masked;
            } else {
                keep_content = !masked;
            }
        } else if let Some((ticks, lang)) = fence_open_watchdog(trimmed) {
            let masked = is_visual_fence_lang(lang);
            fence = Some((ticks, masked));
            keep_content = !masked;
        } else if is_table_block_line(trimmed) {
            keep_content = false;
        }
        if keep_content && content_len > 0 {
            let slice = &line[..content_len];
            for (idx, ch) in slice.char_indices() {
                out.push(ch);
                offsets.push(pos + idx);
            }
        }
        if has_newline {
            let nl = line.rfind('\n').unwrap_or(content_len);
            out.push('\n');
            offsets.push(pos + nl);
        }
        pos += line.len();
    }
    (out, offsets)
}

fn orig_offset_for_clean(
    clean: &str,
    offsets: &[usize],
    clean_byte: usize,
    orig_len: usize,
) -> usize {
    let mut byte = clean_byte.min(clean.len());
    while byte > 0 && !clean.is_char_boundary(byte) {
        byte -= 1;
    }
    if byte >= clean.len() {
        return orig_len;
    }
    let chars_before = clean[..byte].chars().count();
    offsets.get(chars_before).copied().unwrap_or(orig_len)
}

fn trim_front_to_limit(text: &mut String, limit: usize) {
    if text.len() <= limit {
        return;
    }
    let cut = text.len() - limit;
    let boundary = text
        .char_indices()
        .find_map(|(i, _)| (i >= cut).then_some(i))
        .unwrap_or(text.len());
    text.drain(..boundary);
}

fn detect_tail(tail: &str) -> Option<TextLoopHit> {
    if let Some(hit) = repeated_line_hit(tail) {
        return Some(hit);
    }
    let ends_sentence = ends_sentence_boundary(tail.trim_end());
    if ends_sentence
        && let Some(hit) = repeated_unit_hit(
            tail,
            SENTENCE_MIN_CHARS,
            SENTENCE_MAX_CHARS,
            true,
            LoopKind::RepeatedSentence,
        )
    {
        return Some(hit);
    }
    repeated_unit_hit(
        tail,
        CYCLE_MIN_CHARS,
        CYCLE_MAX_CHARS,
        false,
        LoopKind::CyclicNgram,
    )
}

fn char_count(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.chars().count()
    }
}

fn ends_sentence_boundary(text: &str) -> bool {
    let trimmed = text
        .trim()
        .trim_end_matches(['"', '\'', '”', '’', ')', ']']);
    trimmed.chars().last().is_some_and(|c| {
        matches!(
            c,
            '.' | '!' | '?' | ';' | ',' | '。' | '！' | '？' | '…' | '\n'
        )
    })
}

fn repeated_line_hit(tail: &str) -> Option<TextLoopHit> {
    let end = tail.trim_end_matches(['\n', '\r']).len();
    if end == 0 {
        return None;
    }
    let line_start = tail[..end].rfind('\n').map_or(0, |i| i + 1);
    let last_line = &tail[line_start..end];
    if last_line.trim().is_empty() {
        return None;
    }
    let mut count = 1;
    let mut run_start = line_start;
    let mut cursor = line_start;
    while cursor > 0 {
        let prev_end = cursor - 1;
        let prev_start = tail[..prev_end].rfind('\n').map_or(0, |i| i + 1);
        if &tail[prev_start..prev_end] != last_line {
            break;
        }
        count += 1;
        run_start = prev_start;
        cursor = prev_start;
    }
    if count < LINE_REPEAT_LIMIT {
        return None;
    }
    // Keep the first line of the run and remove the extra copies.
    let first_line_end = tail[run_start..]
        .find('\n')
        .map(|i| run_start + i + 1)
        .unwrap_or(run_start);
    let cut = first_line_end;
    Some(TextLoopHit {
        kind: LoopKind::RepeatedLine,
        trim_tail_bytes: tail.len().saturating_sub(cut),
    })
}

fn repeated_unit_hit(
    tail: &str,
    min_chars: usize,
    max_chars: usize,
    require_sentence_end: bool,
    kind: LoopKind,
) -> Option<TextLoopHit> {
    let len = tail.len();
    let max_period = max_chars.saturating_mul(4).min(len / REPEAT_MIN_CYCLES);
    if max_period < min_chars {
        return None;
    }
    for period in min_chars..=max_period {
        let period_end = len - period;
        if !tail.is_char_boundary(period_end) {
            continue;
        }
        let unit = &tail[period_end..];
        let chars = char_count(unit);
        if chars < min_chars || chars > max_chars || unit.trim().is_empty() {
            continue;
        }
        if require_sentence_end && !ends_sentence_boundary(unit) {
            continue;
        }
        let mut cycles = 1;
        let mut end = period_end;
        while end >= period
            && tail.is_char_boundary(end - period)
            && &tail[end - period..end] == unit
        {
            cycles += 1;
            end -= period;
        }
        if cycles >= REPEAT_MIN_CYCLES {
            return Some(TextLoopHit {
                kind,
                trim_tail_bytes: (cycles - 1) * period,
            });
        }
    }
    None
}

/// Why a tool call loop was intercepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolLoopReason {
    IdenticalCall,
    ConsecutiveErrors,
}

/// Decision for one tool call attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolLoopVerdict {
    Allow,
    Intercept {
        repeats: u32,
        reason: ToolLoopReason,
    },
    StopNow {
        repeats: u32,
        reason: ToolLoopReason,
    },
}

/// Tracks identical calls and consecutive failing calls of the same tool within one question.
///
/// When the caller marks model tool-use batches with [`ToolLoopGuard::begin_round`], parallel
/// calls in one batch share a round: a whole batch counts as at most one failing round, and a
/// batch is intercepted or stopped at most once. Callers that never call `begin_round` keep the
/// original per-call behavior.
#[derive(Default)]
pub struct ToolLoopGuard {
    counts: HashMap<String, u32>,
    error_tool: Option<String>,
    error_streak: u32,
    error_intercepts: HashMap<String, u32>,
    current_round: Option<u64>,
    next_round: u64,
    error_streak_round: Option<u64>,
    round_succeeded: HashMap<String, u64>,
    error_intercept_round: HashMap<String, u64>,
}

impl ToolLoopGuard {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Opens a new model tool-use batch; all calls and results until the next call belong to it.
    pub fn begin_round(&mut self) {
        self.next_round += 1;
        self.current_round = Some(self.next_round);
    }

    fn error_verdict(&self, intercepts: u32) -> ToolLoopVerdict {
        if intercepts >= 2 {
            ToolLoopVerdict::StopNow {
                repeats: self.error_streak,
                reason: ToolLoopReason::ConsecutiveErrors,
            }
        } else {
            ToolLoopVerdict::Intercept {
                repeats: self.error_streak,
                reason: ToolLoopReason::ConsecutiveErrors,
            }
        }
    }

    pub fn record_call(&mut self, name: &str, input: &Value) -> ToolLoopVerdict {
        if self.error_tool.as_deref() == Some(name) && self.error_streak >= TOOL_ERROR_STREAK_LIMIT
        {
            let round = self.current_round;
            if let Some(r) = round
                && self.error_intercept_round.get(name) == Some(&r)
            {
                let intercepts = self.error_intercepts.get(name).copied().unwrap_or(0);
                return self.error_verdict(intercepts);
            }
            let intercepts = self.error_intercepts.entry(name.to_string()).or_insert(0);
            *intercepts += 1;
            let count = *intercepts;
            if let Some(r) = round {
                self.error_intercept_round.insert(name.to_string(), r);
            }
            return self.error_verdict(count);
        }
        let key = format!("{name}\x1f{}", canonical_json(input));
        let count = self.counts.entry(key).or_insert(0);
        *count += 1;
        if *count > TOOL_REPEAT_LIMIT {
            ToolLoopVerdict::StopNow {
                repeats: *count,
                reason: ToolLoopReason::IdenticalCall,
            }
        } else if *count == TOOL_REPEAT_LIMIT {
            ToolLoopVerdict::Intercept {
                repeats: *count,
                reason: ToolLoopReason::IdenticalCall,
            }
        } else {
            ToolLoopVerdict::Allow
        }
    }

    pub fn record_result(&mut self, name: &str, is_error: bool) {
        let round = self.current_round;
        if !is_error {
            self.error_tool = None;
            self.error_streak = 0;
            self.error_intercepts.clear();
            self.error_intercept_round.clear();
            self.error_streak_round = None;
            if let Some(r) = round {
                self.round_succeeded.insert(name.to_string(), r);
            }
            return;
        }
        if let Some(r) = round {
            if self.round_succeeded.get(name) == Some(&r) {
                return;
            }
            if self.error_tool.as_deref() == Some(name) && self.error_streak_round == Some(r) {
                return;
            }
        }
        if self.error_tool.as_deref() == Some(name) {
            self.error_streak += 1;
        } else {
            self.error_tool = Some(name.to_string());
            self.error_streak = 1;
        }
        self.error_streak_round = round;
    }
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = String::from("{");
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                if let Ok(k) = serde_json::to_string(key) {
                    out.push_str(&k);
                }
                out.push(':');
                out.push_str(&canonical_json(&map[*key]));
            }
            out.push('}');
            out
        }
        Value::Array(items) => {
            let mut out = String::from("[");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&canonical_json(item));
            }
            out.push(']');
            out
        }
        other => other.to_string(),
    }
}

/// A grounding problem found after the answer finished.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroundingIssue {
    UnverifiedSimulationClaim,
    UnknownIds(Vec<u32>),
    TruncatedReply,
    EmptyAfterTools,
}

/// Facts about the finished turn used for the deterministic grounding audit.
pub struct GroundingFacts<'a> {
    pub assistant_text: &'a str,
    pub stop_reason: &'a str,
    pub sim_tool_ran: bool,
    pub tool_calls: u32,
}

/// Deterministic post-turn audit: no extra model call is made.
pub fn audit_grounding(
    facts: &GroundingFacts<'_>,
    known_id: impl Fn(u32) -> bool,
) -> Vec<GroundingIssue> {
    let mut issues = Vec::new();
    let text = facts.assistant_text.trim();
    let prose = prose_for_loop(facts.assistant_text).0;
    if !facts.sim_tool_ran && claims_simulation(&prose) {
        issues.push(GroundingIssue::UnverifiedSimulationClaim);
    }
    let unknown = unknown_ids(&prose, known_id);
    if !unknown.is_empty() {
        issues.push(GroundingIssue::UnknownIds(unknown));
    }
    if facts.stop_reason == "max_tokens" {
        issues.push(GroundingIssue::TruncatedReply);
    }
    if text.is_empty() && facts.tool_calls > 0 {
        issues.push(GroundingIssue::EmptyAfterTools);
    }
    issues
}

fn claims_simulation(text: &str) -> bool {
    let lower = text.to_lowercase();
    if lower.contains("*simulation*") || lower.contains("*mô phỏng*") {
        return true;
    }
    if has_win_percentage(&lower) || has_length_gap(&lower) {
        return true;
    }
    if lower.contains("simulation") || lower.contains("mô phỏng") {
        return [
            "simulation result",
            "simulation shows",
            "the simulation",
            "in simulation",
            "mô phỏng cho thấy",
            "kết quả mô phỏng",
            "theo mô phỏng",
        ]
        .iter()
        .any(|phrase| lower.contains(phrase));
    }
    false
}

fn has_win_percentage(lower: &str) -> bool {
    const WIN_WORDS: [&str; 8] = [
        "win",
        "wins",
        "winning",
        "win rate",
        "thắng",
        "tỉ lệ thắng",
        "tỷ lệ thắng",
        "thắng lợi",
    ];
    for (i, ch) in lower.char_indices() {
        if ch != '%' {
            continue;
        }
        let before = lower[..i].trim_end();
        if !before.chars().last().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        let window: String = before
            .chars()
            .rev()
            .take(80)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if WIN_WORDS.iter().any(|word| window.contains(word)) {
            return true;
        }
    }
    false
}

fn has_length_gap(lower: &str) -> bool {
    let chars: Vec<char> = lower.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        let mut dots = 0;
        while i < chars.len() && (chars[i].is_ascii_digit() || (chars[i] == '.' && dots < 1)) {
            if chars[i] == '.' {
                // A trailing dot or a second dot is not part of the number.
                if i + 1 >= chars.len() || !chars[i + 1].is_ascii_digit() {
                    break;
                }
                dots += 1;
            }
            i += 1;
        }
        let token: String = chars[start..i].iter().collect();
        let mut j = i;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        if j < chars.len() && chars[j] == 'l' {
            let next_ok = j + 1 >= chars.len() || !chars[j + 1].is_alphanumeric();
            if next_ok && token.parse::<f64>().is_ok() {
                return true;
            }
        }
        let rest: String = chars[j..].iter().take(8).collect();
        if rest.starts_with("length") && token.parse::<f64>().is_ok() {
            return true;
        }
        // A number followed by a word still continues scanning from its end.
        if i == start {
            i += 1;
        }
    }
    false
}

fn unknown_ids(text: &str, known_id: impl Fn(u32) -> bool) -> Vec<u32> {
    let chars: Vec<char> = text.chars().collect();
    let mut out: Vec<u32> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        let len = i - start;
        if !(5..=6).contains(&len) {
            continue;
        }
        let prev = if start > 0 {
            Some(chars[start - 1])
        } else {
            None
        };
        if prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
            continue;
        }
        let next = chars.get(i).copied();
        if next.is_some_and(|c| {
            c.is_ascii_alphanumeric()
                || c == '_'
                || (c == '.' && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit()))
        }) {
            continue;
        }
        let token: String = chars[start..i].iter().collect();
        let Ok(id) = token.parse::<u32>() else {
            continue;
        };
        if !known_id(id) && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn normalize_tool(name: &str) -> &str {
    name.strip_prefix("umalord_").unwrap_or(name)
}

/// Whether a tool name belongs to the simulator family.
pub fn is_sim_tool(name: &str) -> bool {
    SIM_TOOLS.contains(&normalize_tool(name))
}

/// The watchdog state carried by one Ask conversation.
#[derive(Default)]
pub struct AskWatchdog {
    stall: StallDetector,
    text: TextLoopGuard,
    tools: ToolLoopGuard,
    active: bool,
    output_seen: bool,
    tool_calls: u32,
    sim_tool_ran: bool,
    stop_reason: String,
    auto_retried: bool,
}

impl AskWatchdog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_question(&mut self, now: Instant) {
        self.stall.start(now);
        self.text.reset();
        self.tools.reset();
        self.active = true;
        self.output_seen = false;
        self.tool_calls = 0;
        self.sim_tool_ran = false;
        self.stop_reason.clear();
        self.auto_retried = false;
    }

    /// Reset the per-attempt facts after an automatic recovery retry.
    pub fn restart_attempt(&mut self, now: Instant) {
        self.stall.start(now);
        self.text.reset();
        self.tools.reset();
        self.output_seen = false;
        self.tool_calls = 0;
        self.sim_tool_ran = false;
        self.stop_reason.clear();
        self.active = true;
    }

    pub fn abort_question(&mut self) {
        self.active = false;
        self.stall.stop();
    }

    pub fn end_question(&mut self) {
        self.abort_question();
    }

    pub fn is_active(&self) -> bool {
        self.active && self.stall.is_active()
    }

    pub fn note_event(&mut self, now: Instant) {
        self.stall.note_event(now);
    }

    pub fn request_started(&mut self, now: Instant) {
        self.stall.request_started(now);
    }

    pub fn note_text(&mut self, now: Instant, chunk: &str) -> Option<TextLoopHit> {
        self.note_event(now);
        self.output_seen = true;
        self.text.feed(chunk)
    }

    pub fn note_thinking(&mut self, now: Instant) {
        self.note_event(now);
        self.output_seen = true;
    }

    pub fn note_tool_activity(&mut self, now: Instant) {
        self.note_event(now);
        self.output_seen = true;
    }

    pub fn reset_text_guard(&mut self) {
        self.text.reset();
    }

    pub fn begin_tool_round(&mut self) {
        self.tools.begin_round();
    }

    pub fn record_tool_call(&mut self, name: &str, input: &Value) -> ToolLoopVerdict {
        self.tool_calls += 1;
        self.tools.record_call(normalize_tool(name), input)
    }

    pub fn record_tool_result(&mut self, name: &str, is_error: bool) {
        let name = normalize_tool(name);
        self.tools.record_result(name, is_error);
        if !is_error && is_sim_tool(name) {
            self.sim_tool_ran = true;
        }
    }

    pub fn set_stop_reason(&mut self, reason: &str) {
        self.stop_reason = reason.to_string();
    }

    pub fn poll_stall(
        &mut self,
        now: Instant,
        waiting_on_sim: bool,
        waiting_on_approval: bool,
    ) -> Option<WatchdogSignal> {
        if !self.active {
            return None;
        }
        self.stall.set_waiting_on_sim(waiting_on_sim);
        self.stall.set_waiting_on_approval(waiting_on_approval);
        self.stall.poll(now)
    }

    pub fn output_seen(&self) -> bool {
        self.output_seen
    }

    pub fn auto_retried(&self) -> bool {
        self.auto_retried
    }

    pub fn mark_auto_retried(&mut self) {
        self.auto_retried = true;
    }

    pub fn grounding_facts<'a>(&'a self, assistant_text: &'a str) -> GroundingFacts<'a> {
        GroundingFacts {
            assistant_text,
            stop_reason: &self.stop_reason,
            sim_tool_ran: self.sim_tool_ran,
            tool_calls: self.tool_calls,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stall_warns_then_hard_stalls_and_respects_exemptions() {
        let t0 = Instant::now();
        let mut detector = StallDetector::default();
        detector.start(t0);

        let t_slow = t0 + SLOW_WARNING_AFTER;
        assert_eq!(detector.poll(t_slow - Duration::from_millis(1)), None);
        assert!(matches!(
            detector.poll(t_slow),
            Some(WatchdogSignal::SlowWarning(_))
        ));
        assert_eq!(detector.poll(t_slow), None, "slow warning is emitted once");

        let t_hard = t0 + HARD_STALL_AFTER;
        assert!(matches!(
            detector.poll(t_hard),
            Some(WatchdogSignal::HardStall(_))
        ));
        assert_eq!(detector.poll(t_hard), None, "hard stall is emitted once");

        detector.start(t0);
        detector.set_waiting_on_sim(true);
        assert_eq!(detector.poll(t0 + HARD_STALL_AFTER), None);
        detector.set_waiting_on_sim(false);
        assert_eq!(
            detector.poll(t0 + HARD_STALL_AFTER),
            None,
            "a long simulation pauses the stall clock"
        );

        detector.start(t0);
        detector.set_waiting_on_approval(true);
        assert_eq!(detector.poll(t0 + HARD_STALL_AFTER), None);
        detector.set_waiting_on_approval(false);
        assert_eq!(
            detector.poll(t0 + HARD_STALL_AFTER + Duration::from_secs(1)),
            None,
            "waiting for an approval pauses the stall clock"
        );
        assert!(matches!(
            detector.poll(t0 + HARD_STALL_AFTER + HARD_STALL_AFTER),
            Some(WatchdogSignal::HardStall(_))
        ));

        detector.start(t0);
        detector.note_event(t0 + Duration::from_secs(100));
        assert_eq!(detector.poll(t0 + Duration::from_secs(140)), None);
        assert!(matches!(
            detector.poll(t0 + Duration::from_secs(220)),
            Some(WatchdogSignal::HardStall(_))
        ));
    }

    #[test]
    fn repeated_sentences_and_lines_are_trimmed_cleanly() {
        let sentence = "The recommended deck is strong for this race. ";
        let repeated = sentence.repeat(4);
        let mut guard = TextLoopGuard::default();
        let mut text = String::new();
        let mut hit = None;
        for chunk in repeated.as_bytes().chunks(11) {
            let piece = std::str::from_utf8(chunk).unwrap();
            text.push_str(piece);
            if let Some(h) = guard.feed(piece) {
                hit = Some(h);
                break;
            }
        }
        let hit = hit.expect("repeated sentence");
        let trimmed = text.len() - hit.trim_tail_bytes;
        text.truncate(trimmed);
        assert_eq!(text, sentence);
        assert!(matches!(
            hit.kind,
            LoopKind::RepeatedSentence | LoopKind::CyclicNgram
        ));

        let lines = "same line\n".repeat(5);
        let mut guard = TextLoopGuard::default();
        let hit = guard.feed(&lines).expect("repeated lines");
        assert_eq!(hit.kind, LoopKind::RepeatedLine);
        let kept = lines.len() - hit.trim_tail_bytes;
        assert_eq!(&lines[..kept], "same line\n");

        let mut guard = TextLoopGuard::default();
        assert!(
            guard
                .feed("A normal answer with no repetition yet.")
                .is_none()
        );
    }

    #[test]
    fn cyclic_ngram_loops_are_caught_and_trimmed() {
        let mut guard = TextLoopGuard::default();
        let pattern = "abcdefgh";
        let repeated = pattern.repeat(5);
        let hit = guard.feed(&repeated).expect("cyclic loop");
        assert_eq!(hit.kind, LoopKind::CyclicNgram);
        let kept = repeated.len() - hit.trim_tail_bytes;
        assert_eq!(&repeated[..kept], pattern);
        assert_eq!(hit.trim_tail_bytes, pattern.len() * 4);
    }

    #[test]
    fn visual_blocks_and_tables_are_exempt_from_loop_and_grounding_audits() {
        let repeated_table = "| Col | Column |\n|---|---|\n".repeat(6);
        let mut guard = TextLoopGuard::default();
        assert!(guard.feed(&repeated_table).is_none());

        let repeated_chart = format!(
            "```chart\n{}\n```\n",
            "{\"labels\":[\"A\",\"A\",\"A\",\"A\",\"A\",\"A\"]}".repeat(5)
        );
        let mut guard = TextLoopGuard::default();
        assert!(guard.feed(&repeated_chart).is_none());

        let text = "| Card | Value |\n|---|---|\n| X | 99999 |\n\n```grid\n{\"items\":[{\"label\":\"12345\",\"value\":99999}]}\n```\n";
        let facts = GroundingFacts {
            assistant_text: text,
            stop_reason: "end_turn",
            sim_tool_ran: false,
            tool_calls: 0,
        };
        assert!(audit_grounding(&facts, |_| false).is_empty());
    }

    #[test]
    fn identical_tool_calls_are_intercepted_then_hard_stopped() {
        let mut guard = ToolLoopGuard::default();
        let first = json!({"b": 2, "a": 1});
        let reordered = json!({"a": 1, "b": 2});
        assert_eq!(
            guard.record_call("run_compare", &first),
            ToolLoopVerdict::Allow
        );
        assert_eq!(
            guard.record_call("run_compare", &reordered),
            ToolLoopVerdict::Allow
        );
        assert_eq!(
            guard.record_call("run_compare", &first),
            ToolLoopVerdict::Intercept {
                repeats: 3,
                reason: ToolLoopReason::IdenticalCall
            }
        );
        assert_eq!(
            guard.record_call("run_compare", &first),
            ToolLoopVerdict::StopNow {
                repeats: 4,
                reason: ToolLoopReason::IdenticalCall
            }
        );
        let different = json!({"a": 1, "b": 3});
        assert_eq!(
            guard.record_call("run_compare", &different),
            ToolLoopVerdict::Allow
        );
        assert_eq!(
            guard.record_call("run_stamina", &first),
            ToolLoopVerdict::Allow
        );
    }

    #[test]
    fn consecutive_failing_tool_calls_are_intercepted() {
        let mut guard = ToolLoopGuard::default();
        for i in 0..4 {
            assert_eq!(
                guard.record_call("get_uma", &json!({"query": format!("q{i}")})),
                ToolLoopVerdict::Allow
            );
            guard.record_result("get_uma", true);
        }
        let verdict = guard.record_call("get_uma", &json!({"query": "y"}));
        assert_eq!(
            verdict,
            ToolLoopVerdict::Intercept {
                repeats: 4,
                reason: ToolLoopReason::ConsecutiveErrors
            }
        );
        let verdict = guard.record_call("get_uma", &json!({"query": "z"}));
        assert_eq!(
            verdict,
            ToolLoopVerdict::StopNow {
                repeats: 4,
                reason: ToolLoopReason::ConsecutiveErrors
            }
        );

        let mut reset = ToolLoopGuard::default();
        for i in 0..4 {
            reset.record_call("get_uma", &json!({"query": format!("r{i}")}));
            reset.record_result("get_uma", true);
        }
        reset.record_result("get_uma", false);
        assert_eq!(
            reset.record_call("get_uma", &json!({"query": "after"})),
            ToolLoopVerdict::Allow
        );
    }

    #[test]
    fn parallel_failing_calls_in_one_batch_count_as_one_round() {
        let mut guard = ToolLoopGuard::default();
        for round in 0..4 {
            guard.begin_round();
            for i in 0..5 {
                assert_eq!(
                    guard.record_call("get_uma", &json!({"query": format!("r{round}-{i}")})),
                    ToolLoopVerdict::Allow
                );
            }
            for _ in 0..5 {
                guard.record_result("get_uma", true);
            }
            assert_eq!(guard.error_streak, round + 1);
        }

        guard.begin_round();
        for i in 0..5 {
            assert_eq!(
                guard.record_call("get_uma", &json!({"query": format!("blocked-{i}")})),
                ToolLoopVerdict::Intercept {
                    repeats: 4,
                    reason: ToolLoopReason::ConsecutiveErrors
                },
                "parallel call {i} in the blocked batch"
            );
        }
        assert_eq!(guard.error_intercepts.get("get_uma"), Some(&1));

        guard.begin_round();
        assert_eq!(
            guard.record_call("get_uma", &json!({"query": "stop"})),
            ToolLoopVerdict::StopNow {
                repeats: 4,
                reason: ToolLoopReason::ConsecutiveErrors
            }
        );
    }

    #[test]
    fn mixed_batch_success_prevents_or_clears_the_error_streak() {
        let mut guard = ToolLoopGuard::default();
        guard.begin_round();
        guard.record_result("get_uma", false);
        for _ in 0..4 {
            guard.record_result("get_uma", true);
        }
        assert_eq!(guard.error_streak, 0);

        guard.begin_round();
        for _ in 0..4 {
            guard.record_result("get_uma", true);
        }
        assert_eq!(guard.error_streak, 1);
        guard.record_result("get_uma", false);
        assert_eq!(guard.error_streak, 0);
    }

    #[test]
    fn grounding_audit_flags_sim_claims_unknown_ids_and_truncation() {
        let known = |id: u32| matches!(id, 100101 | 200512 | 30028);
        fn facts<'a>(text: &'a str, stop: &'a str, sim: bool, calls: u32) -> GroundingFacts<'a> {
            GroundingFacts {
                assistant_text: text,
                stop_reason: stop,
                sim_tool_ran: sim,
                tool_calls: calls,
            }
        }
        // A normal grounded answer produces no warnings.
        let clean = "Kitasan Black [101] is a good Pace trainee. Use data 30028.";
        assert!(audit_grounding(&facts(clean, "end_turn", false, 2), known).is_empty());

        // Simulation claims without any simulation tool.
        let claim = "Uma 2 wins 99% of 1000 races, by 3.29 L on average (*simulation*).";
        let issues = audit_grounding(&facts(claim, "end_turn", false, 1), known);
        assert!(issues.contains(&GroundingIssue::UnverifiedSimulationClaim));
        let issues = audit_grounding(&facts(claim, "end_turn", true, 1), known);
        assert!(!issues.contains(&GroundingIssue::UnverifiedSimulationClaim));

        // Unknown 5- and 6-digit IDs.
        let ids = "Card 99999 and skill 200512, plus year 2025 and grade 12345.";
        let issues = audit_grounding(&facts(ids, "end_turn", false, 0), known);
        assert!(issues.contains(&GroundingIssue::UnknownIds(vec![99999, 12345])));

        // Truncation and empty answers after tool rounds.
        let issues = audit_grounding(&facts("half a sentence", "max_tokens", true, 1), known);
        assert!(issues.contains(&GroundingIssue::TruncatedReply));
        let issues = audit_grounding(&facts("", "end_turn", true, 1), known);
        assert!(issues.contains(&GroundingIssue::EmptyAfterTools));
        assert!(
            !audit_grounding(&facts("", "end_turn", false, 0), known)
                .contains(&GroundingIssue::EmptyAfterTools)
        );
    }
}
