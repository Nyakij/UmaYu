//! Command Code Provider API backend (`https://api.commandcode.ai/provider/v1`).
//!
//! Routes requests across `/provider/v1/messages` (Anthropic Messages SSE),
//! `/provider/v1/chat/completions` (OpenAI Chat Completions SSE), and
//! `/provider/v1/responses` (OpenAI Responses SSE) using live `supported_endpoints` metadata
//! from `GET /provider/v1/models`, with one automatic recovery retry if HTTP 400/404 names a
//! different endpoint. Every chat request sends a validated `CommandCode-Session-Id` header.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use serde_json::{Value, json};

use crate::ai_security::{
    AuthKind, ProviderHost, Request, SecretString, StreamingRedactor, TurnSecretVault,
    WinHttpCancelHandle,
};
use crate::ai_thinking::ThinkingDepth;
use crate::ask::StreamEvent;

/// Base path for all Command Code Provider API endpoints.
pub const BASE_PATH: &str = "/provider/v1";
/// Mandatory per-conversation session header required by Command Code Provider API.
pub const SESSION_HEADER_NAME: &str = "CommandCode-Session-Id";
/// Maximum allowed length for `CommandCode-Session-Id` per official docs.
pub const MAX_SESSION_ID_CHARS: usize = 256;
/// Default model ID when none has been configured yet.
pub const DEFAULT_MODEL: &str = "claude-sonnet-4-5";

const SEGMENT_MESSAGES: &str = "messages";
const SEGMENT_CHAT_COMPLETIONS: &str = "chat/completions";
const SEGMENT_RESPONSES: &str = "responses";
const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 16_384;

/// Filters a raw conversation ID into a valid `CommandCode-Session-Id` header value
/// (`1..=256` printable ASCII chars, never empty/`"null"`/`"undefined"`).
/// Synthesizes a stable fallback when missing or invalid.
pub fn sanitize_session_id(raw: Option<&str>) -> String {
    if let Some(candidate) = raw {
        let cleaned: String = candidate
            .chars()
            .filter(|c| (' '..='~').contains(c))
            .collect();
        let trimmed = cleaned.trim();
        let capped: String = trimmed.chars().take(MAX_SESSION_ID_CHARS).collect();
        if !capped.is_empty()
            && !capped.eq_ignore_ascii_case("null")
            && !capped.eq_ignore_ascii_case("undefined")
        {
            return capped;
        }
    }
    let rand = crate::ai_security::random_hex(12);
    format!("umayu-session-{}-{rand}", std::process::id())
}

fn normalize_endpoint_segment(raw: &str) -> Option<&'static str> {
    let clean = raw
        .trim()
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let tail = clean
        .strip_prefix("/provider/v1/")
        .or_else(|| clean.strip_prefix("provider/v1/"))
        .or_else(|| clean.strip_prefix("/v1/"))
        .or_else(|| clean.strip_prefix("v1/"))
        .or_else(|| clean.strip_prefix('/'))
        .unwrap_or(&clean);
    match tail {
        SEGMENT_MESSAGES => Some(SEGMENT_MESSAGES),
        SEGMENT_RESPONSES => Some(SEGMENT_RESPONSES),
        SEGMENT_CHAT_COMPLETIONS => Some(SEGMENT_CHAT_COMPLETIONS),
        _ => None,
    }
}

/// Chooses the wire endpoint segment for a Command Code model using catalog metadata first,
/// then falling back to `"messages"` for Claude models and `"chat/completions"` otherwise.
pub fn pick_endpoint_segment(model: &str, supported_endpoints: &[String]) -> &'static str {
    for raw in supported_endpoints {
        if let Some(seg) = normalize_endpoint_segment(raw) {
            return seg;
        }
    }
    if model.to_ascii_lowercase().contains("claude") {
        SEGMENT_MESSAGES
    } else {
        SEGMENT_CHAT_COMPLETIONS
    }
}

/// Detects an alternate supported endpoint named inside an HTTP 400/404 error body.
pub fn recover_indicated_endpoint(status: u32, body: &str, current: &str) -> Option<&'static str> {
    if !matches!(status, 400 | 404) {
        return None;
    }
    let lower = body.to_ascii_lowercase();
    let current_norm = normalize_endpoint_segment(current).unwrap_or(current);
    for seg in [SEGMENT_MESSAGES, SEGMENT_RESPONSES, SEGMENT_CHAT_COMPLETIONS] {
        if seg == current_norm {
            continue;
        }
        let slash = format!("/{seg}");
        let before = format!("endpoint {seg}");
        let after = format!("{seg} endpoint");
        let quoted_before = format!("endpoint \"{seg}\"");
        let quoted_after = format!("\"{seg}\" endpoint");
        if lower.contains(&slash)
            || lower.contains(&before)
            || lower.contains(&after)
            || lower.contains(&quoted_before)
            || lower.contains(&quoted_after)
        {
            return Some(seg);
        }
    }
    None
}

/// Returns `true` when an error payload indicates the mandatory session header was missing.
pub fn is_session_id_required_error(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("session_id_required")
        || lower.contains("commandcode-session-id") && lower.contains("required")
}

/// Redacts secrets and formats a Command Code HTTP error cleanly for UI display.
pub fn format_commandcode_error(status: u32, body: &str, secret_vault: &TurnSecretVault) -> String {
    if is_session_id_required_error(body) {
        return t!(
            "Command Code rejected the request because CommandCode-Session-Id was missing or invalid (session_id_required). Start a new conversation or retry."
        )
        .to_string();
    }
    let msg = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .or_else(|| v["error"].as_str())
                .or_else(|| v["message"].as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            let trimmed = body.trim();
            if trimmed.is_empty() {
                format!("HTTP {status}")
            } else {
                trimmed.chars().take(240).collect()
            }
        });
    let safe = crate::ai_security::redact_with_active_secrets(&msg, secret_vault);
    tf!("Command Code API error ({}): {}", status, safe)
}

fn endpoint_path(segment: &str) -> String {
    format!("{BASE_PATH}/{segment}")
}

fn session_headers(session_id: &str) -> Vec<(String, String)> {
    vec![(SESSION_HEADER_NAME.to_string(), session_id.to_string())]
}

/// Checks whether a model ID is likely safe to send to Command Code (printable ASCII, bounded).
pub fn sanitize_model(raw: &str) -> Result<String, String> {
    let id = raw.trim();
    let ok = !id.is_empty()
        && id.len() <= 160
        && id.bytes().all(|b| b.is_ascii_graphic());
    if !ok {
        return Err(tf!("Not a usable Command Code model id: {}", raw));
    }
    Ok(id.to_string())
}

fn reasoning_effort_str(depth: ThinkingDepth) -> &'static str {
    match depth {
        ThinkingDepth::Low => "low",
        ThinkingDepth::Standard => "medium",
        ThinkingDepth::Deep => "high",
    }
}

fn anthropic_thinking_budget(depth: ThinkingDepth) -> u32 {
    match depth {
        ThinkingDepth::Low => 2048,
        ThinkingDepth::Standard => 8192,
        ThinkingDepth::Deep => 16_384,
    }
}

fn rejected_thinking_or_reasoning(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    lower.contains("thinking")
        || lower.contains("reasoning_effort")
        || lower.contains("reasoning")
        || lower.contains("stream_options")
        || lower.contains("unsupported parameter")
        || lower.contains("unknown parameter")
}

// ---------------------------------------------------------------------------
// Wire request builders.

fn build_anthropic_body(
    model: &str,
    system: &str,
    messages: &[Value],
    tools: &Value,
    stream: bool,
    thinking_depth: Option<ThinkingDepth>,
    max_tokens: u32,
) -> Value {
    let mut budget = max_tokens.max(1024);
    let mut body = json!({
        "model": model,
        "max_tokens": budget,
        "stream": stream,
        "messages": messages,
    });
    if !system.trim().is_empty() {
        body["system"] = json!(system);
    }
    if let Some(arr) = tools.as_array()
        && !arr.is_empty()
    {
        body["tools"] = tools.clone();
    }
    if let Some(depth) = thinking_depth {
        let tb = anthropic_thinking_budget(depth);
        budget = budget.max(tb.saturating_add(4096));
        body["max_tokens"] = json!(budget);
        body["thinking"] = json!({"type": "enabled", "budget_tokens": tb});
    }
    body
}

fn tool_result_content_to_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn openai_chat_tools(tools: &Value) -> Vec<Value> {
    let Some(arr) = tools.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|t| {
            let name = t["name"].as_str()?;
            let description = t["description"].as_str().unwrap_or_default();
            let parameters = t
                .get("input_schema")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            Some(json!({
                "type": "function",
                "function": {
                    "name": name,
                    "description": description,
                    "parameters": parameters,
                }
            }))
        })
        .collect()
}

fn openai_responses_tools(tools: &Value) -> Vec<Value> {
    let Some(arr) = tools.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|t| {
            let name = t["name"].as_str()?;
            let description = t["description"].as_str().unwrap_or_default();
            let parameters = t
                .get("input_schema")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            Some(json!({
                "type": "function",
                "name": name,
                "description": description,
                "parameters": parameters,
            }))
        })
        .collect()
}

fn translate_messages_to_openai_chat(system: &str, messages: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    if !system.trim().is_empty() {
        out.push(json!({"role": "system", "content": system}));
    }
    for msg in messages {
        let role = msg["role"].as_str().unwrap_or("user");
        let content = &msg["content"];
        match (role, content) {
            (_, Value::String(text)) => {
                out.push(json!({"role": role, "content": text}));
            }
            ("assistant", Value::Array(blocks)) => {
                let mut text_parts = Vec::new();
                let mut tool_calls = Vec::new();
                for block in blocks {
                    match block["type"].as_str().unwrap_or_default() {
                        "text" => {
                            if let Some(t) = block["text"].as_str() {
                                text_parts.push(t.to_string());
                            }
                        }
                        "tool_use" => {
                            let id = block["id"].as_str().unwrap_or_default();
                            let name = block["name"].as_str().unwrap_or_default();
                            let args = block
                                .get("input")
                                .map(Value::to_string)
                                .unwrap_or_else(|| "{}".to_string());
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {"name": name, "arguments": args},
                            }));
                        }
                        _ => {}
                    }
                }
                let mut obj = serde_json::Map::new();
                obj.insert("role".into(), json!("assistant"));
                if !text_parts.is_empty() {
                    obj.insert("content".into(), json!(text_parts.join("")));
                } else if tool_calls.is_empty() {
                    obj.insert("content".into(), json!(""));
                } else {
                    obj.insert("content".into(), Value::Null);
                }
                if !tool_calls.is_empty() {
                    obj.insert("tool_calls".into(), Value::Array(tool_calls));
                }
                out.push(Value::Object(obj));
            }
            (_, Value::Array(blocks)) => {
                let mut parts: Vec<Value> = Vec::new();
                let mut tool_msgs: Vec<Value> = Vec::new();
                let mut has_non_text = false;
                for block in blocks {
                    match block["type"].as_str().unwrap_or_default() {
                        "text" => {
                            if let Some(t) = block["text"].as_str() {
                                parts.push(json!({"type": "text", "text": t}));
                            }
                        }
                        "image" => {
                            let mime = block["source"]["media_type"]
                                .as_str()
                                .unwrap_or("image/png");
                            if let Some(data) = block["source"]["data"].as_str() {
                                has_non_text = true;
                                parts.push(json!({
                                    "type": "image_url",
                                    "image_url": {"url": format!("data:{mime};base64,{data}")}
                                }));
                            }
                        }
                        "document" => {
                            let src_type = block["source"]["type"].as_str().unwrap_or_default();
                            if src_type == "text"
                                && let Some(data) = block["source"]["data"].as_str()
                            {
                                parts.push(json!({"type": "text", "text": data}));
                            }
                        }
                        "tool_result" => {
                            let id = block["tool_use_id"].as_str().unwrap_or_default();
                            let text = tool_result_content_to_text(&block["content"]);
                            tool_msgs.push(json!({
                                "role": "tool",
                                "tool_call_id": id,
                                "content": text,
                            }));
                        }
                        _ => {}
                    }
                }
                out.extend(tool_msgs);
                if !parts.is_empty() {
                    if has_non_text {
                        out.push(json!({"role": role, "content": parts}));
                    } else {
                        let merged = parts
                            .iter()
                            .filter_map(|p| p["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n");
                        out.push(json!({"role": role, "content": merged}));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn translate_messages_to_responses_input(messages: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for msg in messages {
        let role = msg["role"].as_str().unwrap_or("user");
        let content = &msg["content"];
        match (role, content) {
            (_, Value::String(text)) => {
                let kind = if role == "assistant" {
                    "output_text"
                } else {
                    "input_text"
                };
                out.push(json!({
                    "type": "message",
                    "role": role,
                    "content": [{"type": kind, "text": text}],
                }));
            }
            ("assistant", Value::Array(blocks)) => {
                let mut text_parts = Vec::new();
                let mut fn_calls = Vec::new();
                for block in blocks {
                    match block["type"].as_str().unwrap_or_default() {
                        "text" => {
                            if let Some(t) = block["text"].as_str() {
                                text_parts.push(json!({"type": "output_text", "text": t}));
                            }
                        }
                        "tool_use" => {
                            let call_id = block["id"].as_str().unwrap_or_default();
                            let name = block["name"].as_str().unwrap_or_default();
                            let args = block
                                .get("input")
                                .map(Value::to_string)
                                .unwrap_or_else(|| "{}".to_string());
                            fn_calls.push(json!({
                                "type": "function_call",
                                "call_id": call_id,
                                "name": name,
                                "arguments": args,
                            }));
                        }
                        _ => {}
                    }
                }
                if !text_parts.is_empty() {
                    out.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": text_parts,
                    }));
                }
                out.extend(fn_calls);
            }
            (_, Value::Array(blocks)) => {
                let mut parts = Vec::new();
                let mut outputs = Vec::new();
                for block in blocks {
                    match block["type"].as_str().unwrap_or_default() {
                        "text" => {
                            if let Some(t) = block["text"].as_str() {
                                parts.push(json!({"type": "input_text", "text": t}));
                            }
                        }
                        "image" => {
                            let mime = block["source"]["media_type"]
                                .as_str()
                                .unwrap_or("image/png");
                            if let Some(data) = block["source"]["data"].as_str() {
                                parts.push(json!({
                                    "type": "input_image",
                                    "image_url": format!("data:{mime};base64,{data}"),
                                }));
                            }
                        }
                        "document" => {
                            if block["source"]["type"].as_str() == Some("text")
                                && let Some(data) = block["source"]["data"].as_str()
                            {
                                parts.push(json!({"type": "input_text", "text": data}));
                            }
                        }
                        "tool_result" => {
                            let call_id = block["tool_use_id"].as_str().unwrap_or_default();
                            outputs.push(json!({
                                "type": "function_call_output",
                                "call_id": call_id,
                                "output": tool_result_content_to_text(&block["content"]),
                            }));
                        }
                        _ => {}
                    }
                }
                out.extend(outputs);
                if !parts.is_empty() {
                    out.push(json!({
                        "type": "message",
                        "role": role,
                        "content": parts,
                    }));
                }
            }
            _ => {}
        }
    }
    out
}

fn build_openai_chat_body(
    model: &str,
    system: &str,
    messages: &[Value],
    tools: &Value,
    stream: bool,
    thinking_depth: Option<ThinkingDepth>,
    include_stream_options: bool,
    max_tokens: u32,
) -> Value {
    let mut body = json!({
        "model": model,
        "messages": translate_messages_to_openai_chat(system, messages),
        "stream": stream,
        "max_tokens": max_tokens.max(1024),
    });
    if stream && include_stream_options {
        body["stream_options"] = json!({"include_usage": true});
    }
    let fn_tools = openai_chat_tools(tools);
    if !fn_tools.is_empty() {
        body["tools"] = Value::Array(fn_tools);
    }
    if let Some(depth) = thinking_depth {
        body["reasoning_effort"] = json!(reasoning_effort_str(depth));
    }
    body
}

fn build_openai_responses_body(
    model: &str,
    system: &str,
    messages: &[Value],
    tools: &Value,
    stream: bool,
    thinking_depth: Option<ThinkingDepth>,
    max_tokens: u32,
) -> Value {
    let mut body = json!({
        "model": model,
        "input": translate_messages_to_responses_input(messages),
        "stream": stream,
        "max_output_tokens": max_tokens.max(1024),
    });
    if !system.trim().is_empty() {
        body["instructions"] = json!(system);
    }
    let fn_tools = openai_responses_tools(tools);
    if !fn_tools.is_empty() {
        body["tools"] = Value::Array(fn_tools);
    }
    if let Some(depth) = thinking_depth {
        body["reasoning"] = json!({"effort": reasoning_effort_str(depth), "summary": "auto"});
    }
    body
}

// ---------------------------------------------------------------------------
// SSE accumulators for all three Command Code wire formats.

/// Anthropic Messages SSE accumulator producing Claude-shaped assistant message JSON.
#[derive(Default)]
pub struct AnthropicWireAcc {
    blocks: Vec<Value>,
    partial: HashMap<usize, String>,
    stop_reason: Value,
    usage: serde_json::Map<String, Value>,
    model: String,
    invalid: serde_json::Map<String, Value>,
    error: Option<String>,
}

impl AnthropicWireAcc {
    pub fn apply(&mut self, data: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        let idx = data["index"].as_u64().unwrap_or(0) as usize;
        match data["type"].as_str().unwrap_or_default() {
            "message_start" => {
                self.model = data["message"]["model"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if let Some(u) = data["message"]["usage"].as_object() {
                    self.usage.extend(u.clone());
                }
            }
            "content_block_start" => {
                let block = data["content_block"].clone();
                if self.blocks.len() <= idx {
                    self.blocks.resize(idx + 1, Value::Null);
                }
                match block["type"].as_str().unwrap_or_default() {
                    "tool_use" => {
                        self.partial.insert(idx, String::new());
                        out.push(StreamEvent::Tool(
                            block["name"].as_str().unwrap_or_default().to_string(),
                        ));
                    }
                    "text" => {
                        if let Some(t) = block["text"].as_str().filter(|t| !t.is_empty()) {
                            out.push(StreamEvent::Text(idx, t.to_string()));
                        }
                    }
                    _ => {}
                }
                self.blocks[idx] = block;
            }
            "content_block_delta" => {
                let d = &data["delta"];
                let Some(block) = self.blocks.get_mut(idx) else {
                    return out;
                };
                match d["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        let t = d["text"].as_str().unwrap_or_default();
                        let next = format!("{}{}", block["text"].as_str().unwrap_or_default(), t);
                        block["text"] = Value::String(next);
                        if !t.is_empty() {
                            out.push(StreamEvent::Text(idx, t.to_string()));
                        }
                    }
                    "input_json_delta" => self
                        .partial
                        .entry(idx)
                        .or_default()
                        .push_str(d["partial_json"].as_str().unwrap_or_default()),
                    "thinking_delta" => {
                        let t = d["thinking"].as_str().unwrap_or_default();
                        let next =
                            format!("{}{}", block["thinking"].as_str().unwrap_or_default(), t);
                        block["thinking"] = Value::String(next);
                        if !t.is_empty() {
                            out.push(StreamEvent::Note(idx, t.to_string()));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(raw) = self.partial.remove(&idx)
                    && let Some(block) = self.blocks.get_mut(idx)
                {
                    match serde_json::from_str::<Value>(if raw.trim().is_empty() {
                        "{}"
                    } else {
                        &raw
                    }) {
                        Ok(v) if v.is_object() => block["input"] = v,
                        _ => {
                            block["input"] = json!({});
                            if let Some(id) = block["id"].as_str() {
                                self.invalid.insert(id.to_string(), Value::String(raw));
                            }
                        }
                    }
                }
            }
            "message_delta" => {
                if !data["delta"]["stop_reason"].is_null() {
                    self.stop_reason = data["delta"]["stop_reason"].clone();
                }
                if let Some(u) = data["usage"].as_object() {
                    self.usage.extend(u.clone());
                }
            }
            "error" => {
                self.error = Some(
                    data["error"]["message"]
                        .as_str()
                        .unwrap_or(t!("The API reported an error."))
                        .to_string(),
                );
            }
            _ => {}
        }
        out
    }

    pub fn finish(self) -> Result<Value, String> {
        if let Some(e) = self.error {
            return Err(tf!("Command Code API error: {}", e));
        }
        Ok(json!({
            "content": self.blocks.into_iter().filter(|b| !b.is_null()).collect::<Vec<_>>(),
            "stop_reason": self.stop_reason,
            "stop_details": Value::Null,
            "usage": self.usage,
            "model": self.model,
            "invalid_inputs": self.invalid,
        }))
    }
}

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    args: String,
    announced: bool,
}

/// OpenAI Chat Completions SSE accumulator producing Claude-shaped assistant message JSON.
#[derive(Default)]
pub struct OpenAiChatAcc {
    text: String,
    reasoning: String,
    tool_calls: BTreeMap<usize, PendingToolCall>,
    finish_reason: String,
    model: String,
    usage: serde_json::Map<String, Value>,
    error: Option<String>,
}

impl OpenAiChatAcc {
    pub fn apply(&mut self, data: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        if let Some(err) = data.get("error").filter(|v| !v.is_null()) {
            self.error = Some(
                err["message"]
                    .as_str()
                    .or_else(|| err.as_str())
                    .unwrap_or(t!("The API reported an error."))
                    .to_string(),
            );
            return out;
        }
        if let Some(m) = data["model"].as_str().filter(|s| !s.is_empty()) {
            self.model = m.to_string();
        }
        if let Some(u) = data.get("usage").and_then(Value::as_object) {
            if let Some(in_tok) = u.get("prompt_tokens").and_then(Value::as_u64) {
                self.usage.insert("input_tokens".into(), json!(in_tok));
            }
            if let Some(out_tok) = u.get("completion_tokens").and_then(Value::as_u64) {
                self.usage.insert("output_tokens".into(), json!(out_tok));
            }
            if let Some(cached) = u
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
                .and_then(Value::as_u64)
            {
                self.usage
                    .insert("cache_read_input_tokens".into(), json!(cached));
            }
        }
        if let Some(choices) = data["choices"].as_array()
            && let Some(choice) = choices.first()
        {
            if let Some(reason) = choice["finish_reason"].as_str() {
                self.finish_reason = reason.to_string();
            }
            let delta = &choice["delta"];
            if let Some(r) = delta["reasoning_content"]
                .as_str()
                .or_else(|| delta["reasoning"].as_str())
                .filter(|s| !s.is_empty())
            {
                self.reasoning.push_str(r);
                out.push(StreamEvent::Note(1, r.to_string()));
            }
            if let Some(t) = delta["content"].as_str().filter(|s| !s.is_empty()) {
                self.text.push_str(t);
                out.push(StreamEvent::Text(0, t.to_string()));
            }
            if let Some(calls) = delta["tool_calls"].as_array() {
                for call in calls {
                    let idx = call["index"].as_u64().unwrap_or(0) as usize;
                    let entry = self.tool_calls.entry(idx).or_default();
                    if let Some(id) = call["id"].as_str().filter(|s| !s.is_empty()) {
                        entry.id = id.to_string();
                    }
                    if let Some(name) = call["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                        entry.name.push_str(name);
                        if !entry.announced {
                            entry.announced = true;
                            out.push(StreamEvent::Tool(entry.name.clone()));
                        }
                    }
                    if let Some(args) = call["function"]["arguments"].as_str() {
                        entry.args.push_str(args);
                    }
                }
            }
        }
        out
    }

    pub fn finish(self) -> Result<Value, String> {
        if let Some(e) = self.error {
            return Err(tf!("Command Code API error: {}", e));
        }
        let mut content = Vec::new();
        let mut invalid = serde_json::Map::new();
        if !self.text.is_empty() {
            content.push(json!({"type": "text", "text": self.text}));
        }
        let has_tools = !self.tool_calls.is_empty();
        for (idx, call) in self.tool_calls {
            let id = if call.id.is_empty() {
                format!("call_{idx}")
            } else {
                call.id
            };
            let input = if call.args.trim().is_empty() {
                json!({})
            } else {
                match serde_json::from_str::<Value>(&call.args) {
                    Ok(v) if v.is_object() => v,
                    _ => {
                        invalid.insert(id.clone(), Value::String(call.args));
                        json!({})
                    }
                }
            };
            content.push(json!({
                "type": "tool_use",
                "id": id,
                "name": call.name,
                "input": input,
            }));
        }
        let stop_reason = match self.finish_reason.as_str() {
            "tool_calls" => "tool_use",
            "length" => "max_tokens",
            _ if has_tools => "tool_use",
            _ => "end_turn",
        };
        Ok(json!({
            "content": content,
            "stop_reason": stop_reason,
            "stop_details": Value::Null,
            "usage": self.usage,
            "model": self.model,
            "invalid_inputs": invalid,
        }))
    }
}

/// OpenAI Responses SSE accumulator producing Claude-shaped assistant message JSON.
#[derive(Default)]
pub struct OpenAiResponsesAcc {
    text: String,
    tool_calls: BTreeMap<String, PendingToolCall>,
    model: String,
    usage: serde_json::Map<String, Value>,
    error: Option<String>,
}

impl OpenAiResponsesAcc {
    pub fn apply(&mut self, data: &Value) -> Vec<StreamEvent> {
        let mut out = Vec::new();
        let kind = data["type"].as_str().unwrap_or_default();
        match kind {
            "response.output_text.delta" => {
                if let Some(d) = data["delta"].as_str().filter(|s| !s.is_empty()) {
                    self.text.push_str(d);
                    out.push(StreamEvent::Text(0, d.to_string()));
                }
            }
            "response.reasoning_summary_text.delta" => {
                if let Some(d) = data["delta"].as_str().filter(|s| !s.is_empty()) {
                    out.push(StreamEvent::Note(1, d.to_string()));
                }
            }
            "response.output_item.added" => {
                let item = &data["item"];
                if item["type"].as_str() == Some("function_call") {
                    let key = item["id"]
                        .as_str()
                        .or_else(|| item["call_id"].as_str())
                        .unwrap_or("call_0")
                        .to_string();
                    let call_id = item["call_id"].as_str().unwrap_or(&key).to_string();
                    let name = item["name"].as_str().unwrap_or_default().to_string();
                    let entry = self.tool_calls.entry(key).or_default();
                    entry.id = call_id;
                    if !name.is_empty() {
                        entry.name = name.clone();
                        if !entry.announced {
                            entry.announced = true;
                            out.push(StreamEvent::Tool(name));
                        }
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let key = data["item_id"]
                    .as_str()
                    .or_else(|| data["call_id"].as_str())
                    .unwrap_or("call_0")
                    .to_string();
                let entry = self.tool_calls.entry(key).or_default();
                if let Some(d) = data["delta"].as_str() {
                    entry.args.push_str(d);
                }
            }
            "response.output_item.done" => {
                let item = &data["item"];
                if item["type"].as_str() == Some("function_call") {
                    let key = item["id"]
                        .as_str()
                        .or_else(|| item["call_id"].as_str())
                        .unwrap_or("call_0")
                        .to_string();
                    let entry = self.tool_calls.entry(key).or_default();
                    if let Some(cid) = item["call_id"].as_str().filter(|s| !s.is_empty()) {
                        entry.id = cid.to_string();
                    }
                    if let Some(name) = item["name"].as_str().filter(|s| !s.is_empty()) {
                        entry.name = name.to_string();
                    }
                    if let Some(args) = item["arguments"].as_str().filter(|s| !s.is_empty()) {
                        entry.args = args.to_string();
                    }
                }
            }
            "response.completed" => {
                let resp = &data["response"];
                if let Some(m) = resp["model"].as_str().filter(|s| !s.is_empty()) {
                    self.model = m.to_string();
                }
                if let Some(u) = resp.get("usage").and_then(Value::as_object) {
                    if let Some(in_tok) = u.get("input_tokens").and_then(Value::as_u64) {
                        self.usage.insert("input_tokens".into(), json!(in_tok));
                    }
                    if let Some(out_tok) = u.get("output_tokens").and_then(Value::as_u64) {
                        self.usage.insert("output_tokens".into(), json!(out_tok));
                    }
                    if let Some(cached) = u
                        .get("input_tokens_details")
                        .and_then(|d| d.get("cached_tokens"))
                        .and_then(Value::as_u64)
                    {
                        self.usage
                            .insert("cache_read_input_tokens".into(), json!(cached));
                    }
                }
            }
            "error" | "response.failed" => {
                self.error = Some(
                    data["error"]["message"]
                        .as_str()
                        .or_else(|| data["response"]["error"]["message"].as_str())
                        .or_else(|| data["message"].as_str())
                        .unwrap_or(t!("The API reported an error."))
                        .to_string(),
                );
            }
            _ => {}
        }
        out
    }

    pub fn finish(self) -> Result<Value, String> {
        if let Some(e) = self.error {
            return Err(tf!("Command Code API error: {}", e));
        }
        let mut content = Vec::new();
        let mut invalid = serde_json::Map::new();
        if !self.text.is_empty() {
            content.push(json!({"type": "text", "text": self.text}));
        }
        let has_tools = !self.tool_calls.is_empty();
        for (idx, (_, call)) in self.tool_calls.into_iter().enumerate() {
            let id = if call.id.is_empty() {
                format!("call_{idx}")
            } else {
                call.id
            };
            let input = if call.args.trim().is_empty() {
                json!({})
            } else {
                match serde_json::from_str::<Value>(&call.args) {
                    Ok(v) if v.is_object() => v,
                    _ => {
                        invalid.insert(id.clone(), Value::String(call.args));
                        json!({})
                    }
                }
            };
            content.push(json!({
                "type": "tool_use",
                "id": id,
                "name": call.name,
                "input": input,
            }));
        }
        Ok(json!({
            "content": content,
            "stop_reason": if has_tools { "tool_use" } else { "end_turn" },
            "stop_details": Value::Null,
            "usage": self.usage,
            "model": self.model,
            "invalid_inputs": invalid,
        }))
    }
}

enum WireAcc {
    Anthropic(AnthropicWireAcc),
    Chat(OpenAiChatAcc),
    Responses(OpenAiResponsesAcc),
}

impl WireAcc {
    fn for_segment(segment: &str) -> Self {
        match segment {
            SEGMENT_MESSAGES => Self::Anthropic(AnthropicWireAcc::default()),
            SEGMENT_RESPONSES => Self::Responses(OpenAiResponsesAcc::default()),
            _ => Self::Chat(OpenAiChatAcc::default()),
        }
    }

    fn apply(&mut self, data: &Value) -> Vec<StreamEvent> {
        match self {
            Self::Anthropic(a) => a.apply(data),
            Self::Chat(a) => a.apply(data),
            Self::Responses(a) => a.apply(data),
        }
    }

    fn finish(self) -> Result<Value, String> {
        match self {
            Self::Anthropic(a) => a.finish(),
            Self::Chat(a) => a.finish(),
            Self::Responses(a) => a.finish(),
        }
    }
}

// ---------------------------------------------------------------------------
// Streaming chat entry point & non-streaming advisor entry point.

/// Parameters for one streaming Command Code chat request.
pub struct StreamParams {
    pub model: String,
    pub supported_endpoints: Vec<String>,
    pub system: String,
    pub messages: Vec<Value>,
    pub tools: Value,
    pub session_id: String,
    pub thinking_depth: Option<ThinkingDepth>,
    pub key: SecretString,
}

/// Streams a Command Code request on a background thread with automatic endpoint recovery retry.
pub fn stream_request(
    params: StreamParams,
    cancel: WinHttpCancelHandle,
    tx: Sender<StreamEvent>,
    wake: impl Fn() + Send + 'static,
) {
    std::thread::spawn(move || {
        let secret_vault =
            crate::ai_security::active_turn_secret_vault(std::slice::from_ref(&params.key));
        let mut text_redactor = StreamingRedactor::new(&secret_vault);
        let mut last_text_idx = 0usize;
        let send = |e: StreamEvent| {
            let _ = tx.send(e);
            wake();
        };
        let result = (|| -> Result<Value, String> {
            let model = sanitize_model(&params.model)?;
            let mut segment = pick_endpoint_segment(&model, &params.supported_endpoints);
            let mut endpoint_retried = false;
            let mut include_thinking = params.thinking_depth;
            let mut include_stream_options = true;
            loop {
                let body = match segment {
                    SEGMENT_MESSAGES => build_anthropic_body(
                        &model,
                        &params.system,
                        &params.messages,
                        &params.tools,
                        true,
                        include_thinking,
                        DEFAULT_MAX_OUTPUT_TOKENS,
                    ),
                    SEGMENT_RESPONSES => build_openai_responses_body(
                        &model,
                        &params.system,
                        &params.messages,
                        &params.tools,
                        true,
                        include_thinking,
                        DEFAULT_MAX_OUTPUT_TOKENS,
                    ),
                    _ => build_openai_chat_body(
                        &model,
                        &params.system,
                        &params.messages,
                        &params.tools,
                        true,
                        include_thinking,
                        include_stream_options,
                        DEFAULT_MAX_OUTPUT_TOKENS,
                    ),
                };
                let request = Request {
                    host: ProviderHost::CommandCode,
                    path: endpoint_path(segment),
                    body: Some(body.to_string()),
                    auth: AuthKind::CommandCode {
                        key: params.key.clone(),
                        anthropic_wire: segment == SEGMENT_MESSAGES,
                    },
                    betas: Vec::new(),
                    extra_headers: session_headers(&params.session_id),
                };
                let mut acc = WireAcc::for_segment(segment);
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
                    if !endpoint_retried
                        && let Some(next_seg) =
                            recover_indicated_endpoint(response.status, &error_body, segment)
                    {
                        endpoint_retried = true;
                        segment = next_seg;
                        continue;
                    }
                    if response.status == 400 && rejected_thinking_or_reasoning(&error_body) {
                        if include_thinking.is_some() {
                            include_thinking = None;
                            continue;
                        }
                        if segment == SEGMENT_CHAT_COMPLETIONS && include_stream_options {
                            include_stream_options = false;
                            continue;
                        }
                    }
                    return Err(format_commandcode_error(
                        response.status,
                        &error_body,
                        &secret_vault,
                    ));
                }
                let tail = text_redactor.finish();
                if !tail.is_empty() {
                    send(StreamEvent::Text(last_text_idx, tail));
                }
                send(StreamEvent::Tls(response.tls));
                return acc.finish();
            }
        })();
        let result = result.map_err(|e| crate::ai_security::redact_with_active_secrets(&e, &secret_vault));
        send(StreamEvent::Done(result));
    });
}

fn extract_non_streaming_text(segment: &str, parsed: &Value) -> Option<String> {
    match segment {
        SEGMENT_MESSAGES => {
            let text: String = parsed["content"]
                .as_array()?
                .iter()
                .filter(|b| b["type"].as_str() == Some("text"))
                .filter_map(|b| b["text"].as_str())
                .collect();
            (!text.trim().is_empty()).then_some(text)
        }
        SEGMENT_RESPONSES => {
            if let Some(direct) = parsed["output_text"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
            {
                return Some(direct.to_string());
            }
            let mut text = String::new();
            for item in parsed["output"].as_array()? {
                if let Some(parts) = item["content"].as_array() {
                    for part in parts {
                        if let Some(t) = part["text"].as_str() {
                            text.push_str(t);
                        }
                    }
                }
            }
            (!text.trim().is_empty()).then_some(text)
        }
        _ => parsed
            .pointer("/choices/0/message/content")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string),
    }
}

/// Executes a single-turn non-streaming completion for background advisors (`inheritance.rs`,
/// `deck_advisor.rs`) with automatic endpoint routing and HTTP 400/404 recovery retry.
#[allow(clippy::too_many_arguments)]
pub fn request_text(
    key: &SecretString,
    model: &str,
    supported_endpoints: &[String],
    system: &str,
    user: &str,
    max_tokens: u32,
    thinking_depth: Option<ThinkingDepth>,
    cancel_flag: Option<&Arc<AtomicBool>>,
) -> Result<String, String> {
    if cancel_flag.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(t!("Analysis cancelled.").to_string());
    }
    let model = sanitize_model(model)?;
    let secret_vault = crate::ai_security::active_turn_secret_vault(std::slice::from_ref(key));
    let session_id = sanitize_session_id(None);
    let messages = vec![json!({"role": "user", "content": user})];
    let no_tools = json!([]);
    let mut segment = pick_endpoint_segment(&model, supported_endpoints);
    let mut endpoint_retried = false;
    let mut include_thinking = thinking_depth;
    loop {
        if cancel_flag.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(t!("Analysis cancelled.").to_string());
        }
        let body = match segment {
            SEGMENT_MESSAGES => build_anthropic_body(
                &model,
                system,
                &messages,
                &no_tools,
                false,
                include_thinking,
                max_tokens,
            ),
            SEGMENT_RESPONSES => build_openai_responses_body(
                &model,
                system,
                &messages,
                &no_tools,
                false,
                include_thinking,
                max_tokens,
            ),
            _ => build_openai_chat_body(
                &model,
                system,
                &messages,
                &no_tools,
                false,
                include_thinking,
                false,
                max_tokens,
            ),
        };
        let request = Request {
            host: ProviderHost::CommandCode,
            path: endpoint_path(segment),
            body: Some(body.to_string()),
            auth: AuthKind::CommandCode {
                key: key.clone(),
                anthropic_wire: segment == SEGMENT_MESSAGES,
            },
            betas: Vec::new(),
            extra_headers: session_headers(&session_id),
        };
        let cancel = WinHttpCancelHandle::default();
        let (response, response_body) = crate::ai_security::fetch(request, &cancel)?;
        if response.ok() {
            let parsed: Value = serde_json::from_str(&response_body)
                .map_err(|e| tf!("invalid Command Code API JSON: {}", e))?;
            return extract_non_streaming_text(segment, &parsed)
                .ok_or_else(|| t!("The AI returned no text.").to_string());
        }
        if !endpoint_retried
            && let Some(next_seg) =
                recover_indicated_endpoint(response.status, &response_body, segment)
        {
            endpoint_retried = true;
            segment = next_seg;
            continue;
        }
        if response.status == 400
            && include_thinking.is_some()
            && rejected_thinking_or_reasoning(&response_body)
        {
            include_thinking = None;
            continue;
        }
        return Err(format_commandcode_error(
            response.status,
            &response_body,
            &secret_vault,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_session_id_handles_valid_truncation_and_invalid_sentinels() {
        assert_eq!(sanitize_session_id(Some("conv-123_abc")), "conv-123_abc");
        assert_eq!(sanitize_session_id(Some("  hi\n\tthere  ")), "hithere");
        let long = "x".repeat(400);
        assert_eq!(sanitize_session_id(Some(&long)).len(), MAX_SESSION_ID_CHARS);
        for bad in [None, Some(""), Some("   "), Some("null"), Some("NULL"), Some("undefined")] {
            let sid = sanitize_session_id(bad);
            assert!(sid.starts_with("umayu-session-"), "bad input produced {sid}");
            assert!(sid.len() <= MAX_SESSION_ID_CHARS);
        }
    }

    #[test]
    fn endpoint_routing_and_recovery_retry() {
        assert_eq!(
            pick_endpoint_segment("gpt-5", &["/provider/v1/responses".into()]),
            SEGMENT_RESPONSES
        );
        assert_eq!(
            pick_endpoint_segment("custom-model", &["messages".into(), "chat/completions".into()]),
            SEGMENT_MESSAGES
        );
        assert_eq!(pick_endpoint_segment("claude-sonnet-4-5", &[]), SEGMENT_MESSAGES);
        assert_eq!(pick_endpoint_segment("gpt-4o", &[]), SEGMENT_CHAT_COMPLETIONS);

        assert_eq!(
            recover_indicated_endpoint(
                400,
                "This model only supports the /responses endpoint",
                SEGMENT_CHAT_COMPLETIONS
            ),
            Some(SEGMENT_RESPONSES)
        );
        assert_eq!(
            recover_indicated_endpoint(
                404,
                "Use endpoint messages for this model",
                SEGMENT_CHAT_COMPLETIONS
            ),
            Some(SEGMENT_MESSAGES)
        );
        assert_eq!(
            recover_indicated_endpoint(
                400,
                "Use /chat/completions endpoint",
                SEGMENT_CHAT_COMPLETIONS
            ),
            None
        );
        assert_eq!(recover_indicated_endpoint(500, "Use /responses", SEGMENT_CHAT_COMPLETIONS), None);
    }

    #[test]
    fn openai_chat_sse_accumulates_text_reasoning_tools_and_usage() {
        let mut acc = OpenAiChatAcc::default();
        let events = [
            json!({"model": "gpt-4o", "choices": [{"delta": {"reasoning_content": "Thinking."}}]}),
            json!({"choices": [{"delta": {"content": "Hi "}}]}),
            json!({"choices": [{"delta": {"content": "there"}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "get_uma", "arguments": "{\"q\":"}}]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "\"Oguri\"}"}}]}, "finish_reason": "tool_calls"}]}),
            json!({"usage": {"prompt_tokens": 50, "completion_tokens": 12, "prompt_tokens_details": {"cached_tokens": 8}}}),
        ];
        let mut notes = String::new();
        let mut text = String::new();
        let mut tools = Vec::new();
        for ev in &events {
            for se in acc.apply(ev) {
                match se {
                    StreamEvent::Note(_, s) => notes.push_str(&s),
                    StreamEvent::Text(_, s) => text.push_str(&s),
                    StreamEvent::Tool(name) => tools.push(name),
                    _ => {}
                }
            }
        }
        assert_eq!(notes, "Thinking.");
        assert_eq!(text, "Hi there");
        assert_eq!(tools, vec!["get_uma"]);
        let msg = acc.finish().unwrap();
        assert_eq!(msg["stop_reason"], "tool_use");
        assert_eq!(msg["usage"]["input_tokens"], 50);
        assert_eq!(msg["usage"]["output_tokens"], 12);
        assert_eq!(msg["usage"]["cache_read_input_tokens"], 8);
        assert_eq!(msg["content"][1]["input"]["q"], "Oguri");
    }

    #[test]
    fn openai_responses_sse_accumulates_text_and_function_call() {
        let mut acc = OpenAiResponsesAcc::default();
        acc.apply(&json!({"type": "response.output_text.delta", "delta": "Answer"}));
        acc.apply(&json!({"type": "response.output_item.added", "item": {"type": "function_call", "id": "fc1", "call_id": "call_1", "name": "find_umas"}}));
        acc.apply(&json!({"type": "response.function_call_arguments.delta", "item_id": "fc1", "delta": "{\"distance\":\"Long\"}"}));
        acc.apply(&json!({"type": "response.completed", "response": {"model": "o3", "usage": {"input_tokens": 30, "output_tokens": 9}}}));
        let msg = acc.finish().unwrap();
        assert_eq!(msg["model"], "o3");
        assert_eq!(msg["stop_reason"], "tool_use");
        assert_eq!(msg["content"][0]["text"], "Answer");
        assert_eq!(msg["content"][1]["input"]["distance"], "Long");
    }

    #[test]
    fn anthropic_wire_sse_accumulates_blocks_and_usage() {
        let mut acc = AnthropicWireAcc::default();
        acc.apply(&json!({"type": "message_start", "message": {"model": "claude-sonnet-4-5", "usage": {"input_tokens": 20}}}));
        acc.apply(&json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}));
        acc.apply(&json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hello"}}));
        acc.apply(&json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 7}}));
        let msg = acc.finish().unwrap();
        assert_eq!(msg["model"], "claude-sonnet-4-5");
        assert_eq!(msg["content"][0]["text"], "Hello");
        assert_eq!(msg["stop_reason"], "end_turn");
        assert_eq!(msg["usage"]["output_tokens"], 7);
    }

    #[test]
    fn models_parser_and_session_id_required_error() {
        let raw = r#"{"data":[
            {"id":"claude-sonnet-4-5","name":"Claude Sonnet 4.5","owned_by":"anthropic","context_length":200000,"supported_endpoints":["/provider/v1/messages"]},
            {"id":"gpt-5","max_context_length":400000,"supported_endpoints":["/provider/v1/responses"]},
            {"name":"missing-id"}
        ]}"#;
        let models = crate::ai_security::parse_commandcode_models(raw);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].context_length, Some(200_000));
        assert_eq!(models[1].name, "gpt-5");
        assert_eq!(models[1].context_length, Some(400_000));

        assert!(is_session_id_required_error(r#"{"error":{"code":"session_id_required"}}"#));
        let vault = TurnSecretVault::from_secrets(["cc-super-secret-value"]);
        let msg = format_commandcode_error(400, r#"{"code":"session_id_required"}"#, &vault);
        assert!(msg.contains("session_id_required"));
    }
}
