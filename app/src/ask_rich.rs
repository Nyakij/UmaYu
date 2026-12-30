//! Rich Ask renderer: streaming-safe splitting and native painter rendering of Markdown pipe
//! tables, Mermaid/diagram flowcharts and sequence diagrams, statistical charts, KPI grids and
//! inline deck blocks. Shared by the Beta and Classic Ask UIs.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontFamily, FontId, Margin, Pos2, Rect, RichText, Sense,
    Shape, Stroke, StrokeKind, Vec2, pos2, vec2,
};
use serde::Deserialize;
use serde_json::Value;

use crate::App;
use crate::agent::{DeckSetVisual, DeckSlotVisual};
use crate::ask::ChatAction;
use crate::charts;
use crate::data::Rarity;
use crate::knowledge::{Distance, Style, Surface};
use crate::theme::{self, Palette, pal, size};
use crate::ui_util::{self, UiExt, semibold, truncate};

const MAX_DIAGRAM_NODES: usize = 128;
const MAX_DIAGRAM_EDGES: usize = 256;
const NODE_WRAP_W: f32 = 150.0;
const EDGE_LABEL_FONT: f32 = size::XS;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum TableAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct RichTable {
    pub headers: Vec<String>,
    pub alignments: Vec<TableAlign>,
    pub rows: Vec<Vec<String>>,
}

impl RichTable {
    pub(crate) fn to_csv(&self) -> String {
        let mut out = vec![self.headers.clone()];
        out.extend(self.rows.iter().cloned());
        ui_util::to_csv(&out)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Tone {
    #[default]
    Neutral,
    Good,
    Warn,
    Bad,
    Accent,
    Sky,
    Gold,
}

impl Tone {
    fn parse(text: &str) -> Tone {
        match text.trim().to_ascii_lowercase().as_str() {
            "good" | "success" | "ok" | "positive" => Tone::Good,
            "warn" | "warning" => Tone::Warn,
            "bad" | "error" | "danger" | "negative" => Tone::Bad,
            "accent" | "primary" | "info" => Tone::Accent,
            "sky" | "blue" => Tone::Sky,
            "gold" | "yellow" => Tone::Gold,
            _ => Tone::Neutral,
        }
    }

    fn color(self, p: &Palette) -> Color32 {
        match self {
            Tone::Neutral => p.weak,
            Tone::Good => p.good,
            Tone::Warn => p.warn,
            Tone::Bad => p.bad,
            Tone::Accent => p.accent,
            Tone::Sky => p.sky,
            Tone::Gold => p.gold,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum NodeShape {
    #[default]
    Rect,
    Pill,
    Diamond,
    Circle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum DiagramDirection {
    #[default]
    TD,
    LR,
    RL,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct DiagramNode {
    pub id: String,
    pub label: String,
    pub shape: NodeShape,
    pub tone: Tone,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DiagramEdge {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub dashed: bool,
    pub thick: bool,
    pub arrow: bool,
}

impl Default for DiagramEdge {
    fn default() -> Self {
        Self {
            from: String::new(),
            to: String::new(),
            label: None,
            dashed: false,
            thick: false,
            arrow: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct SequenceMessage {
    pub from: String,
    pub to: String,
    pub text: String,
    pub dashed: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct DiagramSpec {
    pub sequence: bool,
    pub direction: DiagramDirection,
    pub title: String,
    pub nodes: Vec<DiagramNode>,
    pub edges: Vec<DiagramEdge>,
    pub participants: Vec<(String, String)>,
    pub messages: Vec<SequenceMessage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum ChartKind {
    #[default]
    Bar,
    HBar,
    GroupedBar,
    Line,
    Pie,
    Radar,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct ChartSeries {
    pub name: String,
    pub values: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct ChartSpec {
    pub kind: ChartKind,
    pub title: String,
    pub unit: String,
    pub labels: Vec<String>,
    pub series: Vec<ChartSeries>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct GridItem {
    pub label: String,
    pub value: String,
    pub badge: String,
    pub tone: Tone,
    pub progress: Option<f32>,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct GridMatrix {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct VisualGridSpec {
    pub title: String,
    pub columns: Option<usize>,
    pub items: Vec<GridItem>,
    pub matrix: Option<GridMatrix>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct InlineDeckSpec {
    pub title: String,
    pub uma_id: u32,
    pub cards: Vec<u32>,
    pub friend: Option<u32>,
    pub raw: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RichBlock {
    Markdown(String),
    Table(RichTable),
    Diagram(DiagramSpec),
    Chart(ChartSpec),
    Grid(VisualGridSpec),
    Deck(InlineDeckSpec),
    PendingVisual { kind: String, raw: String },
}

/// Split an assistant reply into prose and rich visual blocks. A partial fenced visual block
/// while streaming becomes a calm pending placeholder; closed invalid blocks fall back to
/// Markdown code blocks so nothing is lost.
pub(crate) fn parse_rich_blocks(markdown: &str, streaming: bool) -> Vec<RichBlock> {
    let lines: Vec<&str> = markdown.split('\n').collect();
    let mut blocks = Vec::new();
    let mut md: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some((ticks, lang)) = fence_open(lines[i]) {
            let start = i;
            let mut j = i + 1;
            let mut closed = false;
            while j < lines.len() {
                if fence_close(lines[j], ticks) {
                    closed = true;
                    break;
                }
                j += 1;
            }
            if !closed {
                let end = lines.len();
                if lang == "followups" || (streaming && is_followups_prefix(&lang)) {
                    i = end;
                    continue;
                }
                if streaming
                    && let Some(kind) = visual_kind_name(&lang)
                {
                    flush_md(&mut blocks, &mut md);
                    blocks.push(RichBlock::PendingVisual {
                        kind: kind.to_string(),
                        raw: lines[start..end].join("\n"),
                    });
                } else {
                    md.extend_from_slice(&lines[start..end]);
                }
                i = end;
                continue;
            }
            let body = lines[start + 1..j].join("\n");
            let raw = lines[start..=j].join("\n");
            if lang == "followups" {
                i = j + 1;
                continue;
            }
            if visual_kind_name(&lang).is_some() {
                flush_md(&mut blocks, &mut md);
                match parse_visual(&lang, &body) {
                    Ok(block) => blocks.push(block),
                    Err(_) => blocks.push(RichBlock::Markdown(raw)),
                }
            } else {
                md.extend_from_slice(&lines[start..=j]);
            }
            i = j + 1;
            continue;
        }
        if let Some((table, next)) = table_at(&lines, i) {
            flush_md(&mut blocks, &mut md);
            blocks.push(RichBlock::Table(table));
            i = next;
            continue;
        }
        md.push(lines[i]);
        i += 1;
    }
    flush_md(&mut blocks, &mut md);
    blocks
}

fn flush_md(blocks: &mut Vec<RichBlock>, md: &mut Vec<&str>) {
    if md.is_empty() {
        return;
    }
    let text = md.join("\n");
    md.clear();
    if !text.trim().is_empty() {
        blocks.push(RichBlock::Markdown(text));
    }
}

fn visual_kind_name(lang: &str) -> Option<&'static str> {
    match lang {
        "mermaid" | "diagram" => Some("diagram"),
        "chart" => Some("chart"),
        "grid" | "boxes" => Some("grid"),
        "deck" => Some("deck"),
        _ => None,
    }
}

fn fence_open(line: &str) -> Option<(usize, String)> {
    let t = line.trim_start();
    let ticks = t.bytes().take_while(|b| *b == b'`').count();
    if ticks < 3 {
        return None;
    }
    let info = t[ticks..].trim();
    if info.contains('`') {
        return None;
    }
    if let Some(first) = info.chars().next()
        && !(first.is_alphanumeric() || matches!(first, '-' | '_' | '+' | '.'))
    {
        return None;
    }
    let lang = info
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    Some((ticks, lang))
}

fn fence_close(line: &str, ticks: usize) -> bool {
    let t = line.trim_start();
    let n = t.bytes().take_while(|b| *b == b'`').count();
    n >= ticks && t[n..].trim().is_empty()
}

fn parse_visual(lang: &str, body: &str) -> Result<RichBlock, String> {
    match lang {
        "mermaid" => parse_mermaid(body).map(RichBlock::Diagram),
        "diagram" => parse_diagram_json(body).map(RichBlock::Diagram),
        "chart" => parse_chart_json(body).map(RichBlock::Chart),
        "grid" | "boxes" => parse_grid_json(body).map(RichBlock::Grid),
        "deck" => parse_deck_json(body).map(RichBlock::Deck),
        other => Err(format!("unknown visual block {other}")),
    }
}

fn table_at(lines: &[&str], i: usize) -> Option<(RichTable, usize)> {
    let header_line = lines.get(i)?;
    if !header_line.contains('|') || fence_open(header_line).is_some() {
        return None;
    }
    let header_cells = split_table_row(header_line)?;
    if header_cells.is_empty() || header_cells.iter().all(|c| c.trim().is_empty()) {
        return None;
    }
    let alignments = parse_alignments(lines.get(i + 1)?, header_cells.len())?;
    let headers: Vec<String> = header_cells.iter().map(|c| clean_cell(c)).collect();
    let mut rows = Vec::new();
    let mut j = i + 2;
    while j < lines.len() {
        let line = lines[j];
        let trimmed = line.trim();
        if trimmed.is_empty() || fence_open(line).is_some() || !trimmed.contains('|') {
            break;
        }
        let mut cells = split_table_row(line)?;
        if cells.len() < headers.len() {
            cells.resize(headers.len(), String::new());
        } else if cells.len() > headers.len() {
            cells.truncate(headers.len());
        }
        rows.push(cells.iter().map(|c| clean_cell(c)).collect());
        j += 1;
    }
    Some((
        RichTable {
            headers,
            alignments,
            rows,
        },
        j,
    ))
}

fn split_table_row(line: &str) -> Option<Vec<String>> {
    let t = line.trim();
    if !t.contains('|') {
        return None;
    }
    let mut chars: Vec<char> = t.chars().collect();
    if chars.first() == Some(&'|') {
        chars.remove(0);
    }
    if chars.last() == Some(&'|') {
        let mut backslashes = 0;
        let mut k = chars.len() - 1;
        while k > 0 && chars[k - 1] == '\\' {
            backslashes += 1;
            k -= 1;
        }
        if backslashes % 2 == 0 {
            chars.pop();
        }
    }
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut iter = chars.into_iter().peekable();
    while let Some(c) = iter.next() {
        if c == '\\' && iter.peek() == Some(&'|') {
            cur.push('|');
            iter.next();
        } else if c == '|' {
            cells.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    cells.push(cur.trim().to_string());
    Some(cells)
}

fn parse_alignments(line: &str, expected: usize) -> Option<Vec<TableAlign>> {
    let cells = split_table_row(line)?;
    if cells.len() != expected {
        return None;
    }
    let mut out = Vec::with_capacity(expected);
    for cell in cells {
        let c = cell.trim();
        if c.is_empty() {
            return None;
        }
        let start = c.starts_with(':');
        let end = c.len() > 1 && c.ends_with(':');
        let inner = c.trim_start_matches(':');
        let inner = &inner[..inner.len().saturating_sub(usize::from(end))];
        if inner.is_empty() || !inner.bytes().all(|b| b == b'-') {
            return None;
        }
        out.push(if start && end {
            TableAlign::Center
        } else if end {
            TableAlign::Right
        } else {
            TableAlign::Left
        });
    }
    Some(out)
}

fn clean_cell(text: &str) -> String {
    let mut out = text
        .trim()
        .replace("**", "")
        .replace("__", "")
        .replace('`', "");
    while let Some(open) = out.find('[')
        && let Some(mid) = out[open..].find("](")
    {
        let mid_abs = open + mid;
        if let Some(close) = out[mid_abs + 2..].find(')') {
            let label = out[open + 1..mid_abs].to_string();
            out.replace_range(open..=mid_abs + 2 + close, &label);
        } else {
            break;
        }
    }
    out.trim().to_string()
}

fn value_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawDiagram {
    direction: Value,
    title: Value,
    nodes: Vec<RawDiagramNode>,
    edges: Vec<RawDiagramEdge>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawDiagramNode {
    id: Value,
    label: Value,
    shape: Value,
    tone: Value,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawDiagramEdge {
    from: Value,
    to: Value,
    label: Value,
}

fn parse_diagram_json(body: &str) -> Result<DiagramSpec, String> {
    let raw: RawDiagram = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let direction = match value_text(&raw.direction).trim().to_ascii_uppercase().as_str() {
        "LR" => DiagramDirection::LR,
        "RL" => DiagramDirection::RL,
        _ => DiagramDirection::TD,
    };
    let title = value_text(&raw.title).trim().to_string();
    let mut nodes = Vec::new();
    for rn in &raw.nodes {
        let id = value_text(&rn.id).trim().to_string();
        if id.is_empty() {
            continue;
        }
        let raw_label = value_text(&rn.label);
        let label = if raw_label.trim().is_empty() {
            id.clone()
        } else {
            raw_label.trim().replace("<br/>", "\n").replace("<br>", "\n")
        };
        let shape = match value_text(&rn.shape).trim().to_ascii_lowercase().as_str() {
            "pill" | "stadium" | "rounded" => NodeShape::Pill,
            "diamond" | "decision" => NodeShape::Diamond,
            "circle" | "dot" => NodeShape::Circle,
            _ => NodeShape::Rect,
        };
        let tone = Tone::parse(&value_text(&rn.tone));
        upsert_node(
            &mut nodes,
            DiagramNode {
                id,
                label,
                shape,
                tone,
            },
        );
    }
    if nodes.is_empty() {
        return Err("diagram has no nodes".into());
    }
    let mut edges = Vec::new();
    for re in &raw.edges {
        let from = value_text(&re.from).trim().to_string();
        let to = value_text(&re.to).trim().to_string();
        if from.is_empty() || to.is_empty() {
            continue;
        }
        let label = value_text(&re.label).trim().to_string();
        edges.push(DiagramEdge {
            from,
            to,
            label: (!label.is_empty()).then_some(label),
            dashed: false,
            thick: false,
            arrow: true,
        });
    }
    ensure_edge_nodes(&mut nodes, &edges);
    check_diagram_limits(&nodes, &edges)?;
    Ok(DiagramSpec {
        sequence: false,
        direction,
        title,
        nodes,
        edges,
        ..Default::default()
    })
}

fn parse_mermaid(body: &str) -> Result<DiagramSpec, String> {
    let lines: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("%%") && !l.starts_with("//"))
        .collect();
    let first = lines.first().copied().ok_or("empty diagram")?;
    let lower = first.to_ascii_lowercase();
    if lower.starts_with("sequencediagram") {
        return parse_sequence(&lines[1..]);
    }
    let mut direction = DiagramDirection::TD;
    let mut start = 0;
    if lower.starts_with("flowchart") || lower.starts_with("graph") {
        let rest = first.split_whitespace().nth(1).unwrap_or("");
        direction = match rest.to_ascii_uppercase().as_str() {
            "LR" => DiagramDirection::LR,
            "RL" => DiagramDirection::RL,
            _ => DiagramDirection::TD,
        };
        start = 1;
    }
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    for line in &lines[start..] {
        let low = line.to_ascii_lowercase();
        if low.starts_with("subgraph")
            || low == "end"
            || low.starts_with("classdef")
            || low.starts_with("class ")
            || low.starts_with("style ")
            || low.starts_with("linkstyle")
            || low.starts_with("click ")
            || low.starts_with("direction ")
        {
            continue;
        }
        for stmt in line.split(';') {
            parse_flow_stmt(stmt.trim(), &mut nodes, &mut edges);
        }
    }
    if nodes.is_empty() {
        return Err("diagram has no nodes".into());
    }
    ensure_edge_nodes(&mut nodes, &edges);
    check_diagram_limits(&nodes, &edges)?;
    Ok(DiagramSpec {
        sequence: false,
        direction,
        title: String::new(),
        nodes,
        edges,
        ..Default::default()
    })
}

fn check_diagram_limits(nodes: &[DiagramNode], edges: &[DiagramEdge]) -> Result<(), String> {
    if nodes.len() > MAX_DIAGRAM_NODES {
        return Err("diagram has too many nodes".into());
    }
    if edges.len() > MAX_DIAGRAM_EDGES {
        return Err("diagram has too many edges".into());
    }
    Ok(())
}

fn ensure_edge_nodes(nodes: &mut Vec<DiagramNode>, edges: &[DiagramEdge]) {
    for edge in edges {
        for endpoint in [&edge.from, &edge.to] {
            if !nodes.iter().any(|n| n.id == *endpoint) {
                nodes.push(DiagramNode {
                    id: endpoint.clone(),
                    label: endpoint.clone(),
                    shape: NodeShape::Rect,
                    tone: Tone::Neutral,
                });
            }
        }
    }
}

fn upsert_node(nodes: &mut Vec<DiagramNode>, node: DiagramNode) {
    if let Some(existing) = nodes.iter_mut().find(|n| n.id == node.id) {
        if node.label != node.id {
            existing.label = node.label;
        }
        if node.shape != NodeShape::Rect {
            existing.shape = node.shape;
        }
        if node.tone != Tone::Neutral {
            existing.tone = node.tone;
        }
    } else {
        nodes.push(node);
    }
}

#[derive(Clone, Copy)]
struct EdgeStyle {
    dashed: bool,
    thick: bool,
    arrow: bool,
}

fn parse_flow_stmt(
    stmt: &str,
    nodes: &mut Vec<DiagramNode>,
    edges: &mut Vec<DiagramEdge>,
) {
    let mut rest = stmt.trim();
    if rest.is_empty() {
        return;
    }
    let mut prev: Option<String> = None;
    let mut style = EdgeStyle {
        dashed: false,
        thick: false,
        arrow: true,
    };
    let mut edge_label: Option<String> = None;
    while !rest.is_empty() {
        let Some((node, after_node)) = parse_flow_node(rest) else {
            return;
        };
        upsert_node(nodes, node.clone());
        if let Some(from) = &prev {
            edges.push(DiagramEdge {
                from: from.clone(),
                to: node.id.clone(),
                label: edge_label.take(),
                dashed: style.dashed,
                thick: style.thick,
                arrow: style.arrow,
            });
        }
        prev = Some(node.id);
        let mut after = after_node.trim_start();
        if let Some(class_part) = after.strip_prefix(":::") {
            let trimmed = class_part.trim_start();
            let end = trimmed
                .find(|c: char| c.is_whitespace())
                .unwrap_or(trimmed.len());
            after = trimmed[end..].trim_start();
        }
        if after.is_empty() {
            break;
        }
        let Some((next_style, after_op)) = parse_edge_op(after) else {
            break;
        };
        style = next_style;
        let after_op = after_op.trim_start();
        if let Some(label_part) = after_op.strip_prefix('|') {
            let Some(end) = label_part.find('|') else {
                break;
            };
            let label = label_part[..end].trim().trim_matches('"').to_string();
            edge_label = (!label.is_empty()).then_some(label);
            rest = label_part[end + 1..].trim_start();
        } else {
            edge_label = None;
            rest = after_op;
        }
        if rest.is_empty() {
            break;
        }
    }
}

fn parse_flow_node(input: &str) -> Option<(DiagramNode, &str)> {
    let input = input.trim_start();
    let mut id_end = 0;
    for (idx, c) in input.char_indices() {
        if c.is_alphanumeric() || c == '_' || c == '.' {
            id_end = idx + c.len_utf8();
        } else {
            break;
        }
    }
    if id_end == 0 {
        return None;
    }
    let id = input[..id_end].to_string();
    let after_id = &input[id_end..];
    let shape_start = after_id.trim_start();
    let parsed_shape = if shape_start.starts_with("((") {
        find_shape(shape_start, "((", "))")
    } else if shape_start.starts_with("([") {
        find_shape(shape_start, "([", "])")
    } else if shape_start.starts_with('{') {
        find_shape(shape_start, "{", "}")
    } else if shape_start.starts_with('[') {
        find_shape(shape_start, "[", "]")
    } else if shape_start.starts_with('(') {
        find_shape(shape_start, "(", ")")
    } else {
        None
    };
    let (shape, label, after) = match parsed_shape {
        Some((inner, after)) => {
            let (shape, label) = match shape_start.chars().next().unwrap_or('[') {
                '(' if shape_start.starts_with("((") => (NodeShape::Circle, inner),
                '(' if shape_start.starts_with("([") => (NodeShape::Pill, inner),
                '{' => (NodeShape::Diamond, inner),
                '(' => (NodeShape::Pill, inner),
                _ => (NodeShape::Rect, inner),
            };
            let label = label.replace("<br/>", "\n").replace("<br>", "\n");
            (shape, label, after)
        }
        None => (NodeShape::Rect, id.clone(), after_id),
    };
    let label = label.trim().trim_matches('"').trim_matches('\'').trim().to_string();
    let label = if label.is_empty() { id.clone() } else { label };
    Some((
        DiagramNode {
            id,
            label,
            shape,
            tone: Tone::Neutral,
        },
        after,
    ))
}

fn find_shape<'a>(start: &'a str, open: &str, close: &str) -> Option<(String, &'a str)> {
    let rest = start.strip_prefix(open)?;
    let end = rest.find(close)?;
    Some((rest[..end].to_string(), &rest[end + close.len()..]))
}

fn parse_edge_op(s: &str) -> Option<(EdgeStyle, &str)> {
    const PATTERNS: &[(&str, bool, bool, bool)] = &[
        ("-.->", true, false, true),
        ("==>", false, true, true),
        ("-->", false, false, true),
        ("---", false, false, false),
        ("--", false, false, false),
        ("==", false, true, false),
    ];
    for (pat, dashed, thick, arrow) in PATTERNS {
        if let Some(rest) = s.strip_prefix(pat) {
            return Some((
                EdgeStyle {
                    dashed: *dashed,
                    thick: *thick,
                    arrow: *arrow,
                },
                rest,
            ));
        }
    }
    None
}

fn parse_sequence(lines: &[&str]) -> Result<DiagramSpec, String> {
    let mut participants: Vec<(String, String)> = Vec::new();
    let mut messages = Vec::new();
    for line in lines {
        let line = line.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("participant ") || lower.starts_with("actor ") {
            let rest = line
                .split_whitespace()
                .skip(1)
                .collect::<Vec<_>>()
                .join(" ");
            let (id, label) = if let Some(pos) = rest.to_ascii_lowercase().find(" as ") {
                (
                    rest[..pos].trim().to_string(),
                    rest[pos + 4..].trim().to_string(),
                )
            } else {
                (rest.trim().to_string(), rest.trim().to_string())
            };
            if !id.is_empty() {
                upsert_participant(&mut participants, id, label);
            }
            continue;
        }
        if lower.starts_with("note ")
            || lower.starts_with("loop ")
            || lower.starts_with("alt ")
            || lower.starts_with("else")
            || lower.starts_with("opt ")
            || lower == "end"
            || lower.starts_with("activate ")
            || lower.starts_with("deactivate ")
            || lower.starts_with("autonumber")
        {
            continue;
        }
        if let Some((from, to, text, dashed)) = parse_sequence_message(line) {
            upsert_participant(&mut participants, from.clone(), from.clone());
            upsert_participant(&mut participants, to.clone(), to.clone());
            messages.push(SequenceMessage {
                from,
                to,
                text,
                dashed,
            });
        }
    }
    if participants.is_empty() && messages.is_empty() {
        return Err("empty sequence diagram".into());
    }
    if participants.len() > MAX_DIAGRAM_NODES || messages.len() > MAX_DIAGRAM_EDGES {
        return Err("sequence diagram too large".into());
    }
    Ok(DiagramSpec {
        sequence: true,
        participants,
        messages,
        ..Default::default()
    })
}

fn upsert_participant(participants: &mut Vec<(String, String)>, id: String, label: String) {
    if let Some(existing) = participants.iter_mut().find(|(existing_id, _)| *existing_id == id) {
        if label != id {
            existing.1 = label;
        }
    } else {
        participants.push((id, label));
    }
}

fn parse_sequence_message(line: &str) -> Option<(String, String, String, bool)> {
    const ARROWS: &[(&str, bool)] = &[
        ("-->>", true),
        ("->>", false),
        ("-->", true),
        ("->", false),
        ("--x", true),
        ("-x", false),
        ("--)", true),
        ("-)", false),
    ];
    for (pat, dashed) in ARROWS {
        if let Some(pos) = line.find(pat) {
            let from = line[..pos].trim().to_string();
            let right = line[pos + pat.len()..].trim();
            let (to, text) = match right.split_once(':') {
                Some((to, text)) => (to.trim().to_string(), text.trim().to_string()),
                None => (right.trim().to_string(), String::new()),
            };
            if from.is_empty() || to.is_empty() {
                return None;
            }
            return Some((from, to, text, *dashed));
        }
    }
    None
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawChart {
    #[serde(rename = "type")]
    kind: String,
    title: String,
    unit: String,
    labels: Vec<String>,
    series: Vec<RawChartSeries>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawChartSeries {
    name: String,
    values: Vec<f64>,
}

fn parse_chart_json(body: &str) -> Result<ChartSpec, String> {
    let raw: RawChart = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let normalized = raw.kind.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    let kind = match normalized.as_str() {
        "bar" => ChartKind::Bar,
        "hbar" | "horizontal_bar" => ChartKind::HBar,
        "grouped_bar" | "groupedbar" => ChartKind::GroupedBar,
        "line" => ChartKind::Line,
        "pie" | "donut" | "doughnut" => ChartKind::Pie,
        "radar" => ChartKind::Radar,
        other => return Err(format!("unknown chart type {other}")),
    };
    if raw.series.is_empty() {
        return Err("chart has no series".into());
    }
    let mut labels: Vec<String> = raw
        .labels
        .into_iter()
        .map(|l| l.trim().to_string())
        .collect();
    if labels.is_empty() {
        let n = raw.series.iter().map(|s| s.values.len()).max().unwrap_or(0);
        if n == 0 {
            return Err("chart has no data".into());
        }
        labels = (1..=n).map(|i| i.to_string()).collect();
    }
    let mut series = Vec::new();
    for s in raw.series {
        let values: Vec<f64> = s
            .values
            .into_iter()
            .map(|v| if v.is_finite() { v } else { 0.0 })
            .collect();
        if values.is_empty() {
            continue;
        }
        series.push(ChartSeries {
            name: s.name.trim().to_string(),
            values,
        });
    }
    if series.is_empty() {
        return Err("chart has no values".into());
    }
    if kind == ChartKind::Radar && labels.len() < 3 {
        return Err("radar needs at least 3 axes".into());
    }
    Ok(ChartSpec {
        kind,
        title: raw.title.trim().to_string(),
        unit: raw.unit.trim().to_string(),
        labels,
        series,
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawGrid {
    title: String,
    columns: Option<usize>,
    items: Vec<RawGridItem>,
    headers: Vec<Value>,
    rows: Vec<Vec<Value>>,
    matrix: Option<RawGridMatrix>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawGridMatrix {
    headers: Vec<Value>,
    rows: Vec<Vec<Value>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawGridItem {
    label: Value,
    value: Value,
    badge: Value,
    tone: Value,
    progress: Option<f64>,
    note: Value,
}

fn parse_grid_json(body: &str) -> Result<VisualGridSpec, String> {
    let raw: RawGrid = serde_json::from_str(body).map_err(|e| e.to_string())?;
    let mut items = Vec::new();
    for item in raw.items {
        let label = value_text(&item.label).trim().to_string();
        let value = value_text(&item.value).trim().to_string();
        let badge = value_text(&item.badge).trim().to_string();
        let note = value_text(&item.note).trim().to_string();
        if label.is_empty() && value.is_empty() && note.is_empty() {
            continue;
        }
        let progress = item
            .progress
            .filter(|p| p.is_finite())
            .map(|p| p.clamp(0.0, 1.0) as f32);
        items.push(GridItem {
            label,
            value,
            badge,
            tone: Tone::parse(&value_text(&item.tone)),
            progress,
            note,
        });
    }
    let matrix = raw.matrix.and_then(|m| matrix_from(m.headers, m.rows)).or_else(|| {
        if raw.rows.is_empty() {
            None
        } else {
            matrix_from(raw.headers, raw.rows)
        }
    });
    if items.is_empty() && matrix.is_none() {
        return Err("grid has no items".into());
    }
    Ok(VisualGridSpec {
        title: raw.title.trim().to_string(),
        columns: raw.columns.filter(|c| *c > 0).map(|c| c.min(4)),
        items,
        matrix,
    })
}

fn matrix_from(headers: Vec<Value>, rows: Vec<Vec<Value>>) -> Option<GridMatrix> {
    if rows.is_empty() {
        return None;
    }
    let headers: Vec<String> = headers.iter().map(|h| value_text(h)).collect();
    let rows: Vec<Vec<String>> = rows
        .into_iter()
        .map(|row| row.iter().map(value_text).collect())
        .collect();
    Some(GridMatrix { headers, rows })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawDeck {
    title: String,
    uma_id: Option<u32>,
    cards: Vec<u32>,
    friend: Option<u32>,
}

fn parse_deck_json(body: &str) -> Result<InlineDeckSpec, String> {
    let raw: RawDeck = serde_json::from_str(body).map_err(|e| e.to_string())?;
    if raw.cards.is_empty() {
        return Err("deck has no cards".into());
    }
    Ok(InlineDeckSpec {
        title: raw.title.trim().to_string(),
        uma_id: raw.uma_id.unwrap_or(0),
        cards: raw.cards.into_iter().take(5).collect(),
        friend: raw.friend,
        raw: body.trim().to_string(),
    })
}

fn hash_of<T: Hash + ?Sized>(value: &T) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn is_followups_prefix(lang: &str) -> bool {
    lang.len() >= 3 && "followups".starts_with(lang)
}

/// Hide complete or trailing partial ```` ```followups ```` blocks from rendered text and copy
/// output so metadata suggestions never flash while streaming.
pub(crate) fn strip_followups_for_display(text: &str, streaming: bool) -> &str {
    let mut open_fence: Option<usize> = None;
    let mut pos = 0usize;
    for segment in text.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        if let Some(ticks) = open_fence {
            if fence_close(line, ticks) {
                open_fence = None;
            }
        } else if let Some((ticks, lang)) = fence_open(line) {
            if lang == "followups" {
                return text[..pos].trim_end();
            }
            if streaming
                && pos + segment.len() == text.len()
                && !segment.ends_with('\n')
                && is_followups_prefix(&lang)
            {
                return text[..pos].trim_end();
            }
            open_fence = Some(ticks);
        }
        pos += segment.len();
    }
    text.trim_end()
}

/// Draw an assistant reply: prose goes through CommonMark, rich blocks through native painter
/// renderers, and inline deck blocks through the shared in-game 3x2 deck widget.
pub(crate) fn render_assistant_markdown(
    app: &mut App,
    ui: &mut egui::Ui,
    text: &str,
    streaming: bool,
    actions: &mut Vec<ChatAction>,
) {
    let display = strip_followups_for_display(text, streaming);
    let blocks = parse_rich_blocks(display, streaming);
    ui.vertical(|ui| {
        for (i, block) in blocks.iter().enumerate() {
            if i > 0 {
                ui.add_space(8.0);
            }
            match block {
                RichBlock::Markdown(markdown) => {
                    let id = ui.scope_id().with(("ask_rich_md", i));
                    let _ = egui_commonmark::CommonMarkViewer::new().show_with_id(
                        id,
                        ui,
                        &mut app.md_cache,
                        markdown,
                    );
                }
                RichBlock::Table(table) => render_rich_table(ui, table),
                RichBlock::Diagram(spec) => render_diagram(ui, spec),
                RichBlock::Chart(spec) => render_chart(ui, spec),
                RichBlock::Grid(spec) => render_visual_grid(ui, spec),
                RichBlock::Deck(spec) => render_inline_deck(app, ui, spec, actions),
                RichBlock::PendingVisual { kind, raw } => render_pending(ui, kind, raw),
            }
        }
    });
}

fn render_pending(ui: &mut egui::Ui, kind: &str, raw: &str) {
    let p = pal(ui);
    let kind_label = t!(kind);
    let response = egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("🎨").size(size::SM));
                ui.label(
                    RichText::new(tf!("🎨 Drawing {}…", kind_label))
                        .size(size::SM)
                        .color(p.weak),
                );
            });
        })
        .response;
    if !raw.is_empty() {
        response.on_hover_text(RichText::new(truncate(raw, 240)).monospace().size(size::XS));
    }
}

fn render_inline_deck(
    app: &mut App,
    ui: &mut egui::Ui,
    spec: &InlineDeckSpec,
    actions: &mut Vec<ChatAction>,
) {
    match inline_deck_to_visual(app, spec) {
        Ok(set) => {
            if let Some(crate::deck_card_ui::DeckSetAction::Apply) =
                crate::deck_card_ui::draw_ingame_deck_set_scaled(
                    ui,
                    app,
                    &set,
                    true,
                    crate::deck_card_ui::ASK_DECK_SCALE,
                )
            {
                actions.push(ChatAction::ApplyDeckSet(set.clone()));
            }
        }
        Err(message) => render_deck_fallback(ui, &message, &spec.raw),
    }
}

fn render_deck_fallback(ui: &mut egui::Ui, message: &str, raw: &str) {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.raised)
        .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.5)))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.label(RichText::new(message).size(size::XS).color(p.warn));
            if !raw.is_empty() {
                ui.add(
                    egui::Label::new(RichText::new(raw).monospace().size(size::XS).color(p.weak))
                        .wrap(),
                );
            }
        });
}

fn inline_deck_to_visual(app: &App, spec: &InlineDeckSpec) -> Result<DeckSetVisual, String> {
    let mut unknown = Vec::new();
    for id in spec.cards.iter().chain(spec.friend.iter()) {
        if !app.kb.cards.contains_key(id) && !unknown.contains(id) {
            unknown.push(*id);
        }
    }
    if !unknown.is_empty() {
        let list = unknown
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(tf!("Skipped deck block: unknown card id(s): {}", list));
    }
    let uma = if spec.uma_id == 0 {
        None
    } else {
        Some(
            app.kb
                .umas
                .get(&spec.uma_id)
                .ok_or_else(|| tf!("Skipped deck block: unknown uma id {}", spec.uma_id))?,
        )
    };
    let (surface, distance, style): (Surface, Distance, Style) = match uma {
        Some(uma) => crate::recommend::infer_best_goal_for_uma(&app.kb, uma),
        None => (Surface::Turf, Distance::Medium, Style::Pace),
    };
    let slot = |id: u32, borrowed: bool| -> DeckSlotVisual {
        let owned = app.owned_card(id);
        let (lb, level, owned_flag) = match owned {
            Some(card) if !borrowed => (card.lb, card.level, true),
            _ => {
                let lb = 4u8;
                let level = Rarity::from_id(id).map_or(50, |r| r.max_level(lb));
                (lb, level, owned.is_some())
            }
        };
        DeckSlotVisual {
            id,
            lb,
            level,
            owned: owned_flag,
            role_reason: String::new(),
            ..Default::default()
        }
    };
    Ok(DeckSetVisual {
        title: if spec.title.is_empty() {
            t!("Deck").to_string()
        } else {
            spec.title.clone()
        },
        uma_id: spec.uma_id,
        style,
        surface,
        distance,
        scenario: String::new(),
        inferred_goal: false,
        cards: spec.cards.iter().map(|id| slot(*id, false)).collect(),
        friend: spec.friend.map(|id| slot(id, true)),
        expected_stats: None,
        expected_sp: None,
        claim_basis: String::new(),
        ..Default::default()
    })
}

fn render_rich_table(ui: &mut egui::Ui, table: &RichTable) {
    let p = pal(ui);
    let cols = table.headers.len().max(
        table
            .rows
            .iter()
            .map(Vec::len)
            .max()
            .unwrap_or(0),
    );
    if cols == 0 {
        return;
    }
    ui.horizontal(|ui| {
        ui.set_width(ui.available_width());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .small_btn("📋 CSV")
                .on_hover_text(t!("Copy CSV"))
                .clicked()
            {
                ui.ctx().copy_text(table.to_csv());
            }
        });
    });
    let pad = 10.0;
    let header_font = FontId::new(size::SM, FontFamily::Name(theme::SEMIBOLD.into()));
    let cell_font = FontId::proportional(size::SM);
    let widths: Vec<f32> = (0..cols)
        .map(|c| {
            let header_w = table
                .headers
                .get(c)
                .map_or(0.0, |h| {
                    ui.painter()
                        .layout_no_wrap(h.clone(), header_font.clone(), p.text)
                        .size()
                        .x
                });
            let row_w = table
                .rows
                .iter()
                .map(|row| {
                    row.get(c).map_or(0.0, |text| {
                        ui.painter()
                            .layout_no_wrap(text.clone(), cell_font.clone(), p.text)
                            .size()
                            .x
                    })
                })
                .fold(0.0f32, f32::max);
            (header_w.max(row_w) + pad * 2.0).clamp(56.0, 320.0)
        })
        .collect();
    let mut numeric_cols = vec![false; cols];
    let mut max_abs = vec![0.0f64; cols];
    for c in 0..cols {
        let mut any = false;
        let mut all = true;
        for row in &table.rows {
            let text = row.get(c).map_or("", String::as_str);
            if text.trim().is_empty() {
                continue;
            }
            match parse_cell_number(text) {
                Some(v) => {
                    any = true;
                    max_abs[c] = max_abs[c].max(v.abs());
                }
                None => {
                    all = false;
                }
            }
        }
        numeric_cols[c] = any && all;
    }
    let cell_color = |text: &str| -> Color32 {
        let t = text.trim();
        if let Some(v) = parse_cell_number(t) {
            if t.starts_with('+') && v > 0.0 {
                return p.good;
            }
            if t.starts_with('-') && v < 0.0 {
                return p.bad;
            }
        }
        p.text
    };
    let header_galleys: Vec<_> = (0..cols)
        .map(|c| {
            let text = table.headers.get(c).cloned().unwrap_or_default();
            ui.painter().layout(
                text,
                header_font.clone(),
                p.text,
                (widths[c] - pad * 2.0).max(10.0),
            )
        })
        .collect();
    let header_h = header_galleys
        .iter()
        .map(|g| g.size().y)
        .fold(0.0f32, f32::max)
        .max(18.0)
        + 14.0;
    let body: Vec<Vec<_>> = table
        .rows
        .iter()
        .map(|row| {
            (0..cols)
                .map(|c| {
                    let raw = row.get(c).cloned().unwrap_or_default();
                    let color = cell_color(&raw);
                    let galley = ui.painter().layout(
                        raw,
                        cell_font.clone(),
                        color,
                        (widths[c] - pad * 2.0).max(10.0),
                    );
                    (galley, color, numeric_cols[c])
                })
                .collect()
        })
        .collect();
    let row_heights: Vec<f32> = body
        .iter()
        .map(|row| {
            row.iter()
                .map(|(g, _, _)| g.size().y)
                .fold(0.0f32, f32::max)
                .max(18.0)
                + 12.0
        })
        .collect();
    let total_w: f32 = widths.iter().sum();
    let total_h: f32 = header_h + row_heights.iter().sum::<f32>() + 1.0;
    let table_hash = hash_of(&table.headers) ^ hash_of(&table.rows);
    let salt = (ui.scope_id(), table_hash);
    egui::ScrollArea::horizontal()
        .id_salt(salt)
        .auto_shrink([true, true])
        .max_width(ui.available_width())
        .show(ui, |ui| {
            let (rect, resp) = ui.allocate_exact_size(vec2(total_w, total_h), Sense::hover());
            if !ui.is_rect_visible(rect) {
                return;
            }
            let painter = ui.painter().clone();
            let outer = CornerRadius::same(8);
            painter.rect_filled(rect, outer, p.surface);
            let header_rect = Rect::from_min_size(rect.min, vec2(total_w, header_h));
            painter.rect_filled(
                header_rect,
                CornerRadius {
                    nw: 8,
                    ne: 8,
                    sw: 0,
                    se: 0,
                },
                p.raised,
            );
            let mut y = rect.top() + header_h;
            for (r, row) in body.iter().enumerate() {
                let h = row_heights[r];
                let row_rect = Rect::from_min_size(pos2(rect.left(), y), vec2(total_w, h));
                if r % 2 == 1 {
                    painter.rect_filled(row_rect, CornerRadius::ZERO, ui.visuals().faint_bg_color);
                }
                let mut x = rect.left();
                for c in 0..cols {
                    let cell_rect =
                        Rect::from_min_size(pos2(x, y), vec2(widths[c], h));
                    let (galley, color, numeric) = &row[c];
                    if *numeric && max_abs[c] > 0.0 {
                        let raw = table.rows[r].get(c).map_or("", String::as_str);
                        if let Some(v) = parse_cell_number(raw) {
                            let frac = (v.abs() / max_abs[c]) as f32;
                            let bar_w = (widths[c] - 8.0) * frac.clamp(0.0, 1.0);
                            if bar_w > 1.0 {
                                let bar = Rect::from_min_size(
                                    pos2(cell_rect.left() + 4.0, cell_rect.bottom() - 5.0),
                                    vec2(bar_w, 3.0),
                                );
                                painter.rect_filled(
                                    bar,
                                    CornerRadius::same(1),
                                    p.accent.gamma_multiply(0.28),
                                );
                            }
                        }
                    }
                    draw_cell_galley(&painter, cell_rect, galley, align_of(table, c), *color);
                    x += widths[c];
                }
                y += h;
            }
            for (c, h) in header_galleys.iter().enumerate() {
                let x: f32 = widths[..c].iter().sum();
                let cell_rect = Rect::from_min_size(
                    pos2(rect.left() + x, rect.top()),
                    vec2(widths[c], header_h),
                );
                draw_cell_galley(&painter, cell_rect, h, align_of(table, c), p.text);
            }
            let grid_stroke = Stroke::new(1.0, p.border.gamma_multiply(0.7));
            let mut x = rect.left();
            for w in &widths[..widths.len().saturating_sub(1)] {
                x += *w;
                painter.line_segment(
                    [pos2(x, rect.top()), pos2(x, rect.bottom())],
                    grid_stroke,
                );
            }
            let mut y = rect.top() + header_h;
            painter.line_segment(
                [pos2(rect.left(), y), pos2(rect.right(), y)],
                Stroke::new(1.0, p.border),
            );
            for h in &row_heights {
                y += *h;
                if y < rect.bottom() - 0.5 {
                    painter.line_segment(
                        [pos2(rect.left(), y), pos2(rect.right(), y)],
                        grid_stroke,
                    );
                }
            }
            painter.rect_stroke(
                rect,
                outer,
                Stroke::new(1.0, p.border),
                StrokeKind::Inside,
            );
            let mut cell_hover: Vec<(Rect, String)> = Vec::new();
            let mut y = rect.top() + header_h;
            for (r, row) in table.rows.iter().enumerate() {
                let mut x = rect.left();
                for (c, text) in row.iter().enumerate().take(cols) {
                    if !text.is_empty() {
                        cell_hover.push((
                            Rect::from_min_size(pos2(x, y), vec2(widths[c], row_heights[r])),
                            text.clone(),
                        ));
                    }
                    x += widths[c];
                }
                y += row_heights[r];
            }
            drop(painter);
            for (idx, (r, text)) in cell_hover.iter().enumerate() {
                ui.interact(
                    *r,
                    resp.id.with(("rich_cell", idx)),
                    Sense::hover(),
                )
                .on_hover_text(text);
            }
        });
}

fn align_of(table: &RichTable, c: usize) -> TableAlign {
    table
        .alignments
        .get(c)
        .copied()
        .unwrap_or(TableAlign::Left)
}

fn draw_cell_galley(
    painter: &egui::Painter,
    cell_rect: Rect,
    galley: &std::sync::Arc<egui::Galley>,
    align: TableAlign,
    color: Color32,
) {
    let clip = cell_rect.shrink2(vec2(10.0, 0.0));
    let (anchor, pos) = match align {
        TableAlign::Left => (Align2::LEFT_CENTER, pos2(clip.left(), cell_rect.center().y)),
        TableAlign::Center => (Align2::CENTER_CENTER, cell_rect.center()),
        TableAlign::Right => (Align2::RIGHT_CENTER, pos2(clip.right(), cell_rect.center().y)),
    };
    let size = galley.size();
    let top_left = match anchor {
        Align2::LEFT_CENTER => pos2(pos.x, pos.y - size.y / 2.0),
        Align2::CENTER_CENTER => pos - size / 2.0,
        Align2::RIGHT_CENTER => pos2(pos.x - size.x, pos.y - size.y / 2.0),
        _ => pos,
    };
    painter.galley(top_left, galley.clone(), color);
}

fn parse_cell_number(text: &str) -> Option<f64> {
    let t = text.trim();
    let t = t.strip_suffix('%').unwrap_or(t).trim();
    let t = t.strip_prefix('+').unwrap_or(t);
    let t = t.replace(',', "");
    let v = t.parse::<f64>().ok()?;
    v.is_finite().then_some(v)
}

fn render_diagram(ui: &mut egui::Ui, spec: &DiagramSpec) {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("◇ {}", t!("Diagram")))
                        .size(size::XS)
                        .color(p.weak),
                );
                if !spec.title.is_empty() {
                    ui.label(semibold(&spec.title, size::SM));
                }
            });
            ui.add_space(4.0);
            if spec.sequence {
                render_sequence(ui, spec, &p);
            } else {
                render_flowchart(ui, spec, &p);
            }
        });
}

fn render_flowchart(ui: &mut egui::Ui, spec: &DiagramSpec, p: &Palette) {
    let n = spec.nodes.len();
    if n == 0 {
        return;
    }
    let font = FontId::proportional(11.5);
    let label_wrap = NODE_WRAP_W;
    let galleys: Vec<_> = spec
        .nodes
        .iter()
        .map(|node| ui.painter().layout(node.label.clone(), font.clone(), p.text, label_wrap))
        .collect();
    let sizes: Vec<egui::Vec2> = spec
        .nodes
        .iter()
        .zip(&galleys)
        .map(|(node, galley)| match node.shape {
            NodeShape::Circle => {
                let d = (galley.size().x.max(galley.size().y) + 26.0).clamp(52.0, 180.0);
                vec2(d, d)
            }
            NodeShape::Diamond => vec2(
                (galley.size().x + 44.0).clamp(84.0, 200.0),
                (galley.size().y + 40.0).clamp(48.0, 150.0),
            ),
            _ => vec2(
                (galley.size().x + 20.0).clamp(64.0, 176.0),
                (galley.size().y + 14.0).clamp(30.0, 120.0),
            ),
        })
        .collect();
    let index: HashMap<&str, usize> = spec
        .nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.id.as_str(), i))
        .collect();
    let max_layer = n.saturating_sub(1);
    let mut layer = vec![0usize; n];
    let passes = n.min(64);
    for _ in 0..passes {
        let mut changed = false;
        for edge in &spec.edges {
            if let (Some(&a), Some(&b)) = (
                index.get(edge.from.as_str()),
                index.get(edge.to.as_str()),
            ) && a != b
            {
                let candidate = (layer[a] + 1).min(max_layer);
                if layer[b] < candidate {
                    layer[b] = candidate;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let layer_count = layer.iter().copied().max().unwrap_or(0) + 1;
    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); layer_count];
    for (i, l) in layer.iter().enumerate() {
        layers[*l].push(i);
    }
    let gap_layers = match spec.direction {
        DiagramDirection::LR | DiagramDirection::RL => 56.0,
        DiagramDirection::TD => 46.0,
    };
    let gap_nodes = 22.0;
    let padding = 8.0;
    let mut rects: Vec<Rect> = vec![Rect::from_min_size(Pos2::ZERO, Vec2::ZERO); n];
    let (total_w, total_h) = match spec.direction {
        DiagramDirection::LR | DiagramDirection::RL => {
            let extents: Vec<f32> = layers
                .iter()
                .map(|layer| {
                    layer
                        .iter()
                        .map(|i| sizes[*i].x)
                        .fold(0.0f32, f32::max)
                })
                .collect();
            let cross: f32 = layers
                .iter()
                .map(|indices| {
                    let sum: f32 = indices.iter().map(|i| sizes[*i].y).sum();
                    sum + gap_nodes * indices.len().saturating_sub(1) as f32
                })
                .fold(0.0, f32::max);
            let mut x = padding;
            for (l, indices) in layers.iter().enumerate() {
                let col_h: f32 = indices.iter().map(|i| sizes[*i].y).sum::<f32>()
                    + gap_nodes * indices.len().saturating_sub(1) as f32;
                let mut y = padding + (cross - col_h) / 2.0;
                for &i in indices {
                    let s = sizes[i];
                    let node_x = x + (extents[l] - s.x) / 2.0;
                    rects[i] = Rect::from_min_size(pos2(node_x, y), s);
                    y += s.y + gap_nodes;
                }
                x += extents[l] + gap_layers;
            }
            let w = (x - gap_layers + padding).max(1.0);
            let h = (cross + padding * 2.0).max(1.0);
            if spec.direction == DiagramDirection::RL {
                for r in &mut rects {
                    let left = w - r.right();
                    let right = w - r.left();
                    *r = Rect::from_min_max(pos2(left, r.top()), pos2(right, r.bottom()));
                }
            }
            (w, h)
        }
        DiagramDirection::TD => {
            let extents: Vec<f32> = layers
                .iter()
                .map(|layer| {
                    layer
                        .iter()
                        .map(|i| sizes[*i].y)
                        .fold(0.0f32, f32::max)
                })
                .collect();
            let cross: f32 = layers
                .iter()
                .map(|indices| {
                    let sum: f32 = indices.iter().map(|i| sizes[*i].x).sum();
                    sum + gap_nodes * indices.len().saturating_sub(1) as f32
                })
                .fold(0.0, f32::max);
            let mut y = padding;
            for (l, indices) in layers.iter().enumerate() {
                let row_w: f32 = indices.iter().map(|i| sizes[*i].x).sum::<f32>()
                    + gap_nodes * indices.len().saturating_sub(1) as f32;
                let mut x = padding + (cross - row_w) / 2.0;
                for &i in indices {
                    let s = sizes[i];
                    let node_y = y + (extents[l] - s.y) / 2.0;
                    rects[i] = Rect::from_min_size(pos2(x, node_y), s);
                    x += s.x + gap_nodes;
                }
                y += extents[l] + gap_layers;
            }
            let w = (cross + padding * 2.0).max(1.0);
            let h = (y - gap_layers + padding).max(1.0);
            (w, h)
        }
    };
    let view_w = ui.available_width().max(160.0);
    let canvas_w = total_w.max(view_w.min(760.0) - 4.0);
    let offset_x = ((canvas_w - total_w) / 2.0).max(0.0);
    let shift = vec2(offset_x, 0.0);
    for r in &mut rects {
        *r = r.translate(shift);
    }
    let salt = (
        ui.scope_id(),
        hash_of(&spec.edges.len()),
        hash_of(&spec.nodes.len()),
    );
    egui::ScrollArea::horizontal()
        .id_salt(salt)
        .auto_shrink([true, true])
        .max_width(ui.available_width())
        .show(ui, |ui| {
            let (canvas, resp) =
                ui.allocate_exact_size(vec2(canvas_w, total_h.max(60.0)), Sense::hover());
            if !ui.is_rect_visible(canvas) {
                return;
            }
            let painter = ui.painter().clone();
            let mut labels: Vec<(Pos2, String)> = Vec::new();
            let mut edge_tips: Vec<(Rect, String)> = Vec::new();
            for edge in &spec.edges {
                let (Some(&a), Some(&b)) = (
                    index.get(edge.from.as_str()),
                    index.get(edge.to.as_str()),
                ) else {
                    continue;
                };
                let color = p.weak.gamma_multiply(0.85);
                let width = if edge.thick { 2.6 } else { 1.5 };
                let stroke = Stroke::new(width, color);
                let rect_a = rects[a];
                let rect_b = rects[b];
                if a == b {
                    let start = pos2(rect_a.right(), rect_a.center().y - 8.0);
                    let mid1 = start + vec2(20.0, -10.0);
                    let mid2 = pos2(rect_a.right() + 20.0, rect_a.center().y + 10.0);
                    let end = pos2(rect_a.right(), rect_a.center().y + 8.0);
                    let pts = vec![start, mid1, mid2, end];
                    if edge.dashed {
                        for pair in pts.windows(2) {
                            dashed_line(&painter, pair[0], pair[1], stroke);
                        }
                    } else {
                        painter.add(Shape::line(pts.clone(), stroke));
                    }
                    if edge.arrow {
                        draw_arrowhead(&painter, mid2, end, width.max(1.5), color);
                    }
                    continue;
                }
                let start = boundary_point(rect_a, spec.nodes[a].shape, rect_b.center());
                let end = boundary_point(rect_b, spec.nodes[b].shape, rect_a.center());
                let back_edge = layer[b] <= layer[a];
                if back_edge {
                    let d = end - start;
                    let len = d.length().max(1.0);
                    let perp = vec2(-d.y, d.x) / len;
                    let bend = perp * (24.0_f32.min(len * 0.25));
                    let p1 = start + d * 0.33 + bend;
                    let p2 = start + d * 0.66 + bend;
                    let pts = vec![start, p1, p2, end];
                    if edge.dashed {
                        for pair in pts.windows(2) {
                            dashed_line(&painter, pair[0], pair[1], stroke);
                        }
                    } else {
                        painter.add(Shape::line(pts, stroke));
                    }
                } else if edge.dashed {
                    dashed_line(&painter, start, end, stroke);
                } else {
                    painter.line_segment([start, end], stroke);
                }
                if edge.arrow {
                    draw_arrowhead(&painter, start, end, width.max(1.5), color);
                }
                if let Some(label) = &edge.label {
                    let mid_pt = start + (end - start) * 0.5;
                    let text = truncate(label, 28);
                    labels.push((mid_pt, text.clone()));
                    edge_tips.push((
                        Rect::from_center_size(mid_pt, vec2(80.0, 18.0)),
                        label.clone(),
                    ));
                }
            }
            for (i, node) in spec.nodes.iter().enumerate() {
                let rect = rects[i];
                let tone = node.tone.color(p);
                let fill = if node.tone == Tone::Neutral {
                    p.raised
                } else {
                    tone.gamma_multiply(0.18)
                };
                let stroke_color = if node.tone == Tone::Neutral {
                    p.border
                } else {
                    tone
                };
                let stroke = Stroke::new(1.4, stroke_color);
                match node.shape {
                    NodeShape::Rect => {
                        painter.rect_filled(rect, CornerRadius::same(8), fill);
                        painter.rect_stroke(
                            rect,
                            CornerRadius::same(8),
                            stroke,
                            StrokeKind::Inside,
                        );
                    }
                    NodeShape::Pill => {
                        let r = (rect.height() / 2.0).round() as u8;
                        painter.rect_filled(rect, CornerRadius::same(r), fill);
                        painter.rect_stroke(
                            rect,
                            CornerRadius::same(r),
                            stroke,
                            StrokeKind::Inside,
                        );
                    }
                    NodeShape::Diamond => {
                        let pts = vec![
                            pos2(rect.center().x, rect.top()),
                            pos2(rect.right(), rect.center().y),
                            pos2(rect.center().x, rect.bottom()),
                            pos2(rect.left(), rect.center().y),
                        ];
                        painter.add(Shape::convex_polygon(pts, fill, stroke));
                    }
                    NodeShape::Circle => {
                        let r = rect.width().min(rect.height()) / 2.0;
                        painter.circle_filled(rect.center(), r, fill);
                        painter.circle_stroke(rect.center(), r, stroke);
                    }
                }
                let galley = &galleys[i];
                painter.galley(
                    rect.center() - galley.size() / 2.0,
                    galley.clone(),
                    p.text,
                );
            }
            for (pos, text) in &labels {
                let galley =
                    painter.layout_no_wrap(text.clone(), FontId::proportional(EDGE_LABEL_FONT), p.text);
                let size = galley.size() + vec2(10.0, 4.0);
                let pill = Rect::from_center_size(*pos, size);
                painter.rect_filled(pill, CornerRadius::same(5), p.surface);
                painter.rect_stroke(
                    pill,
                    CornerRadius::same(5),
                    Stroke::new(1.0, p.border),
                    StrokeKind::Inside,
                );
                painter.galley(pill.center() - galley.size() / 2.0, galley, p.text);
            }
            drop(painter);
            for (i, node) in spec.nodes.iter().enumerate() {
                ui.interact(
                    rects[i],
                    resp.id.with(("node", i)),
                    Sense::hover(),
                )
                .on_hover_text(&node.label);
            }
            for (idx, (rect, label)) in edge_tips.iter().enumerate() {
                ui.interact(
                    *rect,
                    resp.id.with(("edge", idx)),
                    Sense::hover(),
                )
                .on_hover_text(label);
            }
        });
}

fn render_sequence(ui: &mut egui::Ui, spec: &DiagramSpec, p: &Palette) {
    let participants: Vec<(String, String)> = if spec.participants.is_empty() {
        let mut out: Vec<(String, String)> = Vec::new();
        for msg in &spec.messages {
            upsert_participant(&mut out, msg.from.clone(), msg.from.clone());
            upsert_participant(&mut out, msg.to.clone(), msg.to.clone());
        }
        out
    } else {
        spec.participants.clone()
    };
    if participants.is_empty() {
        return;
    }
    let font = FontId::proportional(11.5);
    let box_w: f32 = participants
        .iter()
        .map(|(_, label)| {
            ui.painter()
                .layout_no_wrap(label.clone(), font.clone(), p.text)
                .size()
                .x
                .max(30.0)
        })
        .fold(70.0f32, f32::max)
        .clamp(76.0, 170.0)
        + 24.0;
    let spacing = box_w + 42.0;
    let header_h = 30.0;
    let row_h = 36.0;
    let top_pad = 8.0;
    let min_w = spacing * participants.len().saturating_sub(1) as f32 + box_w + 24.0;
    let view_w = ui.available_width().max(160.0);
    let canvas_w = min_w.max(view_w.min(760.0) - 4.0);
    let offset = ((canvas_w - min_w) / 2.0 + 12.0).max(0.0);
    let x_of = |idx: usize| offset + box_w / 2.0 + spacing * idx as f32;
    let messages_h = spec.messages.len() as f32 * row_h;
    let canvas_h = (top_pad + header_h + 26.0 + messages_h + 16.0).max(110.0);
    let salt = (
        ui.scope_id(),
        hash_of(&spec.messages.len()),
        hash_of(&participants.len()),
    );
    egui::ScrollArea::horizontal()
        .id_salt(salt)
        .auto_shrink([true, true])
        .max_width(ui.available_width())
        .show(ui, |ui| {
            let (canvas, resp) =
                ui.allocate_exact_size(vec2(canvas_w, canvas_h), Sense::hover());
            if !ui.is_rect_visible(canvas) {
                return;
            }
            let painter = ui.painter().clone();
            let left = canvas.left();
            for (i, (_, label)) in participants.iter().enumerate() {
                let cx = left + x_of(i);
                let header_rect = Rect::from_min_size(
                    pos2(cx - box_w / 2.0, canvas.top() + top_pad),
                    vec2(box_w, header_h),
                );
                painter.rect_filled(header_rect, CornerRadius::same(7), p.raised);
                painter.rect_stroke(
                    header_rect,
                    CornerRadius::same(7),
                    Stroke::new(1.0, p.border),
                    StrokeKind::Inside,
                );
                painter.text(
                    header_rect.center(),
                    Align2::CENTER_CENTER,
                    truncate(label, 22),
                    FontId::new(size::SM, FontFamily::Name(theme::SEMIBOLD.into())),
                    p.text,
                );
                dashed_line(
                    &painter,
                    pos2(cx, header_rect.bottom()),
                    pos2(cx, canvas.bottom() - 6.0),
                    Stroke::new(1.0, p.border.gamma_multiply(0.8)),
                );
            }
            let mut tips: Vec<(Rect, String)> = Vec::new();
            for (i, msg) in spec.messages.iter().enumerate() {
                let from_idx = participants
                    .iter()
                    .position(|(id, _)| *id == msg.from)
                    .unwrap_or(0);
                let to_idx = participants
                    .iter()
                    .position(|(id, _)| *id == msg.to)
                    .unwrap_or(from_idx);
                let y = canvas.top() + top_pad + header_h + 26.0 + i as f32 * row_h;
                let x1 = left + x_of(from_idx);
                let x2 = left + x_of(to_idx);
                let color = if msg.dashed { p.weak } else { p.text };
                let stroke = Stroke::new(1.4, color);
                if from_idx == to_idx {
                    let loop_rect = Rect::from_min_size(
                        pos2(x1, y - 10.0),
                        vec2(34.0, 18.0),
                    );
                    if msg.dashed {
                        dashed_line(&painter, pos2(x1, y - 10.0), pos2(x1 + 34.0, y - 10.0), stroke);
                        dashed_line(&painter, pos2(x1 + 34.0, y - 10.0), pos2(x1 + 34.0, y + 8.0), stroke);
                        dashed_line(&painter, pos2(x1 + 34.0, y + 8.0), pos2(x1, y + 8.0), stroke);
                    } else {
                        painter.add(Shape::line(
                            vec![
                                pos2(x1, y - 10.0),
                                pos2(x1 + 34.0, y - 10.0),
                                pos2(x1 + 34.0, y + 8.0),
                                pos2(x1, y + 8.0),
                            ],
                            stroke,
                        ));
                    }
                    draw_arrowhead(&painter, pos2(x1 + 34.0, y + 8.0), pos2(x1, y + 8.0), 1.4, color);
                    if !msg.text.is_empty() {
                        painter.text(
                            pos2(x1 + 42.0, y - 2.0),
                            Align2::LEFT_CENTER,
                            truncate(&msg.text, 30),
                            FontId::proportional(size::XS),
                            p.text,
                        );
                    }
                    tips.push((loop_rect.expand(10.0), format!("{} → {}", msg.from, msg.text)));
                    continue;
                }
                if msg.dashed {
                    dashed_line(&painter, pos2(x1, y), pos2(x2, y), stroke);
                } else {
                    painter.line_segment([pos2(x1, y), pos2(x2, y)], stroke);
                }
                draw_arrowhead(&painter, pos2(x1, y), pos2(x2, y), 1.4, color);
                if !msg.text.is_empty() {
                    let text_w = (x2 - x1).abs().max(120.0);
                    let galley = painter.layout(
                        truncate(&msg.text, 64),
                        FontId::proportional(size::XS),
                        p.text,
                        text_w,
                    );
                    let mid_x = (x1 + x2) / 2.0;
                    let pos = pos2(mid_x - galley.size().x / 2.0, y - galley.size().y - 4.0);
                    painter.galley(pos, galley, p.text);
                }
                let line_rect = Rect::from_min_max(
                    pos2(x1.min(x2), y - 22.0),
                    pos2(x1.max(x2), y + 6.0),
                );
                tips.push((
                    line_rect,
                    if msg.text.is_empty() {
                        format!("{} → {}", msg.from, msg.to)
                    } else {
                        format!("{} → {}: {}", msg.from, msg.to, msg.text)
                    },
                ));
            }
            drop(painter);
            for (idx, (rect, label)) in tips.iter().enumerate() {
                ui.interact(
                    *rect,
                    resp.id.with(("seq", idx)),
                    Sense::hover(),
                )
                .on_hover_text(label);
            }
        });
}

fn boundary_point(rect: Rect, shape: NodeShape, toward: Pos2) -> Pos2 {
    let center = rect.center();
    let d = toward - center;
    let hw = (rect.width() / 2.0).max(1.0);
    let hh = (rect.height() / 2.0).max(1.0);
    if d.length_sq() < 1e-6 {
        return center;
    }
    match shape {
        NodeShape::Circle => {
            let r = hw.min(hh);
            center + d.normalized() * r
        }
        NodeShape::Diamond => {
            let denom = d.x.abs() / hw + d.y.abs() / hh;
            if denom > 1e-6 {
                center + d / denom
            } else {
                center
            }
        }
        _ => {
            let tx = if d.x.abs() > 1e-6 {
                hw / d.x.abs()
            } else {
                f32::INFINITY
            };
            let ty = if d.y.abs() > 1e-6 {
                hh / d.y.abs()
            } else {
                f32::INFINITY
            };
            center + d * tx.min(ty).min(1.0)
        }
    }
}

fn dashed_line(painter: &egui::Painter, a: Pos2, b: Pos2, stroke: Stroke) {
    let d = b - a;
    let len = d.length();
    if len < 1.0 {
        return;
    }
    let dir = d / len;
    let mut t = 0.0;
    while t < len {
        let e = (t + 6.0).min(len);
        painter.line_segment([a + dir * t, a + dir * e], stroke);
        t += 10.0;
    }
}

fn draw_arrowhead(painter: &egui::Painter, from: Pos2, to: Pos2, width: f32, color: Color32) {
    let d = to - from;
    let len = d.length();
    if len < 1.0 {
        return;
    }
    let dir = d / len;
    let perp = vec2(-dir.y, dir.x);
    let size = (6.0 + width * 1.8).min(14.0);
    let base = to - dir * size;
    let pts = vec![
        to,
        base + perp * (size * 0.45),
        base - perp * (size * 0.45),
    ];
    painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
}

fn no_data(ui: &mut egui::Ui, p: &Palette) {
    ui.label(RichText::new(t!("No data")).size(size::SM).color(p.weak));
}

fn fmt_num(v: f64) -> String {
    if !v.is_finite() {
        return "0".into();
    }
    if (v - v.round()).abs() < 1e-6 {
        format!("{v:.0}")
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn fmt_value(v: f64, unit: &str) -> String {
    let n = fmt_num(v);
    if unit.is_empty() {
        n
    } else if unit == "%" {
        format!("{n}%")
    } else {
        format!("{n} {unit}")
    }
}

fn show_legend(ui: &mut egui::Ui, items: &[(Color32, String)]) {
    let refs: Vec<(Color32, &str)> = items.iter().map(|(c, n)| (*c, n.as_str())).collect();
    charts::legend(ui, &refs);
}

fn render_chart(ui: &mut egui::Ui, spec: &ChartSpec) {
    let p = pal(ui);
    let dark = ui.visuals().dark_mode;
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let title = if spec.title.is_empty() {
                t!("Chart").to_string()
            } else {
                spec.title.clone()
            };
            ui.horizontal_wrapped(|ui| {
                ui.label(semibold(title, size::SM));
                ui.label(
                    RichText::new(format!("📊 {}", t!("Chart")))
                        .size(size::XS)
                        .color(p.weak),
                );
                if !spec.unit.is_empty() {
                    ui.label(
                        RichText::new(format!("· {}", spec.unit))
                            .size(size::XS)
                            .color(p.weak),
                    );
                }
            });
            if spec.kind != ChartKind::Pie {
                let items: Vec<(Color32, String)> = spec
                    .series
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| !s.name.is_empty())
                    .map(|(i, s)| (charts::series(i, dark), s.name.clone()))
                    .collect();
                if !items.is_empty() {
                    show_legend(ui, &items);
                }
            }
            ui.add_space(4.0);
            if spec.labels.is_empty() || spec.series.is_empty() {
                no_data(ui, &p);
                return;
            }
            match spec.kind {
                ChartKind::Bar | ChartKind::GroupedBar => draw_bar_chart(ui, spec, &p, dark),
                ChartKind::HBar => draw_hbar_chart(ui, spec, &p, dark),
                ChartKind::Line => draw_line_chart(ui, spec, &p, dark),
                ChartKind::Pie => draw_pie_chart(ui, spec, &p, dark),
                ChartKind::Radar => draw_radar_chart(ui, spec, &p, dark),
            }
        });
}

fn draw_bar_chart(ui: &mut egui::Ui, spec: &ChartSpec, p: &Palette, dark: bool) {
    let n = spec.labels.len();
    if n == 0 || spec.series.is_empty() {
        no_data(ui, p);
        return;
    }
    let width = ui.available_width().clamp(240.0, 560.0);
    let height = 210.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let mut lo = 0.0f64;
    let mut hi = 0.0f64;
    for s in &spec.series {
        for i in 0..n {
            let v = s.values.get(i).copied().unwrap_or(0.0);
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    if hi - lo < 1e-9 {
        hi = lo + 1.0;
    }
    let ticks = charts::nice_ticks(lo, hi, 4);
    let axis_min = ticks.first().copied().unwrap_or(lo).min(lo);
    let axis_max = ticks.last().copied().unwrap_or(hi).max(hi);
    let plot = Rect::from_min_max(
        pos2(rect.left() + 42.0, rect.top() + 10.0),
        pos2(rect.right() - 10.0, rect.bottom() - 24.0),
    );
    let y_of = |v: f64| -> f32 {
        let frac = ((axis_max - v) / (axis_max - axis_min).max(1e-9)) as f32;
        plot.top() + frac.clamp(0.0, 1.0) * plot.height()
    };
    let painter = ui.painter().clone();
    for tick in &ticks {
        let y = y_of(*tick);
        painter.line_segment(
            [pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, p.border.gamma_multiply(0.55)),
        );
        painter.text(
            pos2(plot.left() - 6.0, y),
            Align2::RIGHT_CENTER,
            fmt_num(*tick),
            FontId::proportional(size::XS),
            p.weak,
        );
    }
    if axis_min < 0.0 && axis_max > 0.0 {
        let zero_y = y_of(0.0);
        painter.line_segment(
            [pos2(plot.left(), zero_y), pos2(plot.right(), zero_y)],
            Stroke::new(1.0, p.weak.gamma_multiply(0.7)),
        );
    }
    let group_w = plot.width() / n as f32;
    let series_count = spec.series.len();
    let bar_w = if series_count == 1 {
        (group_w * 0.58).clamp(4.0, 54.0)
    } else {
        ((group_w * 0.78) / series_count as f32).clamp(2.0, 28.0)
    };
    let zero_y = y_of(0.0);
    let label_step = if n > 14 {
        (n + 9) / 10
    } else {
        1
    };
    let mut tips: Vec<(Rect, String)> = Vec::new();
    for i in 0..n {
        let cx = plot.left() + group_w * (i as f32 + 0.5);
        if i % label_step == 0 {
            let galley = painter.layout(
                truncate(&spec.labels[i], 14),
                FontId::proportional(size::XS),
                p.weak,
                group_w.max(24.0),
            );
            painter.galley(
                pos2(cx - galley.size().x / 2.0, plot.bottom() + 5.0),
                galley,
                p.weak,
            );
        }
        for (si, series) in spec.series.iter().enumerate() {
            let v = series.values.get(i).copied().unwrap_or(0.0);
            let color = charts::series(si, dark);
            let y_val = y_of(v);
            let top = y_val.min(zero_y);
            let bottom = y_val.max(zero_y);
            let bx = if series_count == 1 {
                cx - bar_w / 2.0
            } else {
                cx - (bar_w * series_count as f32) / 2.0 + si as f32 * bar_w
            };
            let bar = Rect::from_min_max(
                pos2(bx, top),
                pos2(bx + bar_w.max(1.0), bottom.max(top + 0.8)),
            );
            painter.rect_filled(bar, CornerRadius::same(2), color);
            let tip = format!(
                "{} · {}: {}",
                if series.name.is_empty() {
                    format!("Series {}", si + 1)
                } else {
                    series.name.clone()
                },
                spec.labels[i],
                fmt_value(v, &spec.unit)
            );
            tips.push((bar.expand(2.0), tip.clone()));
            if series_count == 1 && n <= 10 {
                painter.text(
                    pos2(bar.center().x, bar.top() - 4.0),
                    Align2::CENTER_BOTTOM,
                    fmt_num(v),
                    FontId::proportional(size::XS),
                    p.weak,
                );
            }
        }
    }
    drop(painter);
    for (idx, (hit, tip)) in tips.iter().enumerate() {
        ui.interact(*hit, resp.id.with(("bar", idx)), Sense::hover())
            .on_hover_text(tip);
    }
}

fn draw_hbar_chart(ui: &mut egui::Ui, spec: &ChartSpec, p: &Palette, dark: bool) {
    let n = spec.labels.len();
    let Some(series) = spec.series.first() else {
        no_data(ui, p);
        return;
    };
    if n == 0 {
        no_data(ui, p);
        return;
    }
    let width = ui.available_width().clamp(240.0, 560.0);
    let row_h = 26.0;
    let height = (n as f32 * row_h + 12.0).max(80.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let label_w: f32 = spec
        .labels
        .iter()
        .map(|l| {
            ui.painter()
                .layout_no_wrap(
                    truncate(l, 26),
                    FontId::proportional(size::SM),
                    p.text,
                )
                .size()
                .x
        })
        .fold(60.0f32, f32::max)
        .clamp(60.0, 140.0);
    let value_w = 66.0;
    let plot = Rect::from_min_max(
        pos2(rect.left() + label_w + 8.0, rect.top() + 6.0),
        pos2(rect.right() - value_w - 8.0, rect.bottom() - 6.0),
    );
    let mut lo = 0.0f64;
    let mut hi = 0.0f64;
    for i in 0..n {
        let v = series.values.get(i).copied().unwrap_or(0.0);
        lo = lo.min(v);
        hi = hi.max(v);
    }
    if hi - lo < 1e-9 {
        hi = lo + 1.0;
    }
    let span = hi - lo;
    let x_of = |v: f64| -> f32 {
        plot.left() + ((v - lo) / span) as f32 * plot.width()
    };
    let zero_x = x_of(0.0);
    let painter = ui.painter().clone();
    painter.line_segment(
        [pos2(zero_x, plot.top()), pos2(zero_x, plot.bottom())],
        Stroke::new(1.0, p.weak.gamma_multiply(0.7)),
    );
    let mut tips: Vec<(Rect, String)> = Vec::new();
    for i in 0..n {
        let top = plot.top() + i as f32 * row_h;
        let row_rect = Rect::from_min_size(
            pos2(rect.left(), top),
            vec2(rect.width(), row_h),
        );
        let label_galley = painter.layout(
            truncate(&spec.labels[i], 26),
            FontId::proportional(size::SM),
            p.text,
            label_w,
        );
        painter.galley(
            pos2(rect.left(), row_rect.center().y - label_galley.size().y / 2.0),
            label_galley,
            p.text,
        );
        let v = series.values.get(i).copied().unwrap_or(0.0);
        let x = x_of(v);
        let (a, b) = if v >= 0.0 {
            (zero_x, x)
        } else {
            (x, zero_x)
        };
        let bar = Rect::from_min_max(
            pos2(a, top + 4.0),
            pos2(b.max(a + 1.5), top + row_h - 4.0),
        );
        painter.rect_filled(
            bar,
            CornerRadius::same(3),
            if v >= 0.0 {
                charts::series(0, dark)
            } else {
                p.bad
            },
        );
        painter.text(
            pos2(rect.right(), row_rect.center().y),
            Align2::RIGHT_CENTER,
            fmt_value(v, &spec.unit),
            FontId::proportional(size::SM),
            p.text,
        );
        let tip = format!("{}: {}", spec.labels[i], fmt_value(v, &spec.unit));
        tips.push((row_rect, tip));
    }
    drop(painter);
    for (idx, (hit, tip)) in tips.iter().enumerate() {
        ui.interact(*hit, resp.id.with(("hbar", idx)), Sense::hover())
            .on_hover_text(tip);
    }
}

fn draw_line_chart(ui: &mut egui::Ui, spec: &ChartSpec, p: &Palette, dark: bool) {
    let n = spec.labels.len();
    if n == 0 || spec.series.is_empty() {
        no_data(ui, p);
        return;
    }
    let width = ui.available_width().clamp(240.0, 560.0);
    let height = 210.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let mut lo = 0.0f64;
    let mut hi = 0.0f64;
    for s in &spec.series {
        for i in 0..n {
            let v = s.values.get(i).copied().unwrap_or(0.0);
            lo = lo.min(v);
            hi = hi.max(v);
        }
    }
    if hi - lo < 1e-9 {
        hi = lo + 1.0;
    }
    let ticks = charts::nice_ticks(lo, hi, 4);
    let axis_min = ticks.first().copied().unwrap_or(lo).min(lo);
    let axis_max = ticks.last().copied().unwrap_or(hi).max(hi);
    let plot = Rect::from_min_max(
        pos2(rect.left() + 42.0, rect.top() + 10.0),
        pos2(rect.right() - 10.0, rect.bottom() - 24.0),
    );
    let x_of = |i: usize| -> f32 {
        if n <= 1 {
            plot.center().x
        } else {
            plot.left() + plot.width() * i as f32 / (n - 1) as f32
        }
    };
    let y_of = |v: f64| -> f32 {
        let frac = ((axis_max - v) / (axis_max - axis_min).max(1e-9)) as f32;
        plot.top() + frac.clamp(0.0, 1.0) * plot.height()
    };
    let painter = ui.painter().clone();
    for tick in &ticks {
        let y = y_of(*tick);
        painter.line_segment(
            [pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, p.border.gamma_multiply(0.55)),
        );
        painter.text(
            pos2(plot.left() - 6.0, y),
            Align2::RIGHT_CENTER,
            fmt_num(*tick),
            FontId::proportional(size::XS),
            p.weak,
        );
    }
    let label_step = if n > 10 { (n + 7) / 8 } else { 1 };
    for i in 0..n {
        if i % label_step != 0 && i != n - 1 {
            continue;
        }
        let galley = painter.layout(
            truncate(&spec.labels[i], 12),
            FontId::proportional(size::XS),
            p.weak,
            80.0,
        );
        painter.galley(
            pos2(x_of(i) - galley.size().x / 2.0, plot.bottom() + 5.0),
            galley,
            p.weak,
        );
    }
    let mut tips: Vec<(Rect, String)> = Vec::new();
    for (si, series) in spec.series.iter().enumerate() {
        let color = charts::series(si, dark);
        let pts: Vec<Pos2> = (0..n)
            .map(|i| {
                let v = series.values.get(i).copied().unwrap_or(0.0);
                pos2(x_of(i), y_of(v))
            })
            .collect();
        if pts.len() >= 2 {
            painter.add(Shape::line(pts.clone(), Stroke::new(2.0, color)));
        }
        for (i, pt) in pts.iter().enumerate() {
            painter.circle_filled(*pt, 3.2, color);
            painter.circle_stroke(*pt, 3.2, Stroke::new(1.0, p.surface));
            let v = series.values.get(i).copied().unwrap_or(0.0);
            let tip = format!(
                "{} · {}: {}",
                if series.name.is_empty() {
                    format!("Series {}", si + 1)
                } else {
                    series.name.clone()
                },
                spec.labels[i],
                fmt_value(v, &spec.unit)
            );
            tips.push((Rect::from_center_size(*pt, vec2(14.0, 14.0)), tip));
        }
    }
    drop(painter);
    for (idx, (hit, tip)) in tips.iter().enumerate() {
        ui.interact(*hit, resp.id.with(("line", idx)), Sense::hover())
            .on_hover_text(tip);
    }
}

fn draw_pie_chart(ui: &mut egui::Ui, spec: &ChartSpec, p: &Palette, dark: bool) {
    let Some(series) = spec.series.first() else {
        no_data(ui, p);
        return;
    };
    let n = spec.labels.len();
    let total: f64 = (0..n)
        .map(|i| series.values.get(i).copied().unwrap_or(0.0).max(0.0))
        .sum();
    if n == 0 || total <= 0.0 {
        no_data(ui, p);
        return;
    }
    let width = ui.available_width().clamp(240.0, 560.0);
    let height = 190.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let center = rect.center();
    let outer_r = (rect.height() / 2.0 - 12.0).min(width / 2.0 - 12.0).max(30.0);
    let inner_r = outer_r * 0.56;
    let mut slices: Vec<(usize, f32, f32, f64, Color32)> = Vec::new();
    let mut start = -std::f32::consts::FRAC_PI_2;
    let mut hovered: Option<usize> = None;
    if let Some(pos) = resp.hover_pos() {
        let d = pos - center;
        let dist = d.length();
        if dist >= inner_r && dist <= outer_r {
            let angle = d.y.atan2(d.x);
            let mut delta = angle - start;
            while delta < 0.0 {
                delta += std::f32::consts::TAU;
            }
            let frac_pos = delta / std::f32::consts::TAU;
            let mut acc = 0.0f32;
            for i in 0..n {
                let v = series.values.get(i).copied().unwrap_or(0.0).max(0.0);
                let frac = (v / total) as f32;
                if frac > 0.0 && frac_pos >= acc && frac_pos <= acc + frac {
                    hovered = Some(i);
                    break;
                }
                acc += frac;
            }
        }
    }
    let mut mesh = egui::epaint::Mesh::default();
    for i in 0..n {
        let v = series.values.get(i).copied().unwrap_or(0.0).max(0.0);
        if v <= 0.0 {
            continue;
        }
        let frac = (v / total) as f32;
        let end = start + frac * std::f32::consts::TAU;
        let color = charts::series(i, dark);
        let color = if hovered == Some(i) {
            color.lerp_to_gamma(Color32::WHITE, 0.2)
        } else {
            color
        };
        let steps = ((frac * 72.0).ceil() as usize).max(2);
        let mut prev: Option<(u32, u32)> = None;
        for k in 0..=steps {
            let a = start + (end - start) * k as f32 / steps as f32;
            let dir = vec2(a.cos(), a.sin());
            let out_idx = mesh.vertices.len() as u32;
            mesh.colored_vertex(center + dir * outer_r, color);
            let in_idx = mesh.vertices.len() as u32;
            mesh.colored_vertex(center + dir * inner_r, color);
            if let Some((po, pi)) = prev {
                mesh.add_triangle(po, pi, out_idx);
                mesh.add_triangle(pi, in_idx, out_idx);
            }
            prev = Some((out_idx, in_idx));
        }
        slices.push((i, start, end, v, color));
        start = end;
    }
    let painter = ui.painter().clone();
    if !mesh.is_empty() {
        painter.add(Shape::mesh(mesh));
    }
    painter.circle_filled(center, inner_r, p.surface);
    painter.text(
        center - vec2(0.0, 8.0),
        Align2::CENTER_CENTER,
        fmt_value(total, &spec.unit),
        FontId::new(16.0, FontFamily::Name(theme::SEMIBOLD.into())),
        p.text,
    );
    painter.text(
        center + vec2(0.0, 12.0),
        Align2::CENTER_CENTER,
        t!("Total"),
        FontId::proportional(size::XS),
        p.weak,
    );
    drop(painter);
    let hovered_tip = hovered.map(|idx| {
        let v = series.values.get(idx).copied().unwrap_or(0.0).max(0.0);
        format!(
            "{}: {} ({:.1}%)",
            spec.labels[idx],
            fmt_value(v, &spec.unit),
            v / total * 100.0
        )
    });
    let resp = match hovered_tip {
        Some(tip) => resp.on_hover_text(tip),
        None => resp,
    };
    let _ = resp;
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        for (idx, _, _, v, color) in &slices {
            let (swatch, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
            ui.painter().rect_filled(swatch, CornerRadius::same(3), *color);
            let pct = *v / total * 100.0;
            ui.label(
                RichText::new(format!(
                    "{} · {} ({:.1}%)",
                    truncate(&spec.labels[*idx], 22),
                    fmt_value(*v, &spec.unit),
                    pct
                ))
                .size(size::XS)
                .color(p.text),
            );
        }
    });
}

fn draw_radar_chart(ui: &mut egui::Ui, spec: &ChartSpec, p: &Palette, dark: bool) {
    let n = spec.labels.len();
    if n < 3 || spec.series.is_empty() {
        no_data(ui, p);
        return;
    }
    let width = ui.available_width().clamp(240.0, 560.0);
    let height = 250.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let center = rect.center();
    let radius = (rect.height() / 2.0 - 38.0).min(rect.width() / 2.0 - 46.0).max(30.0);
    let mut max_val = 0.0f64;
    for s in &spec.series {
        for i in 0..n {
            max_val = max_val.max(s.values.get(i).copied().unwrap_or(0.0).max(0.0));
        }
    }
    let axis_max = charts::nice_ticks(0.0, max_val.max(1.0), 4)
        .last()
        .copied()
        .unwrap_or(max_val.max(1.0))
        .max(1e-6);
    let angle_of = |i: usize| -> f32 {
        -std::f32::consts::FRAC_PI_2
            + std::f32::consts::TAU * i as f32 / n as f32
    };
    let point_at = |i: usize, frac: f32| -> Pos2 {
        let a = angle_of(i);
        center + vec2(a.cos(), a.sin()) * radius * frac.clamp(0.0, 1.0)
    };
    let painter = ui.painter().clone();
    for ring in 1..=4 {
        let frac = ring as f32 / 4.0;
        let mut pts: Vec<Pos2> = (0..n).map(|i| point_at(i, frac)).collect();
        pts.push(pts[0]);
        painter.add(Shape::line(
            pts,
            Stroke::new(1.0, p.border.gamma_multiply(0.6)),
        ));
    }
    for i in 0..n {
        let outer = point_at(i, 1.0);
        painter.line_segment(
            [center, outer],
            Stroke::new(1.0, p.border.gamma_multiply(0.55)),
        );
        let dir = (outer - center).normalized();
        let anchor = outer + dir * 14.0;
        let align = if dir.x > 0.25 {
            Align2::LEFT_CENTER
        } else if dir.x < -0.25 {
            Align2::RIGHT_CENTER
        } else {
            Align2::CENTER_CENTER
        };
        painter.text(
            anchor,
            align,
            truncate(&spec.labels[i], 16),
            FontId::proportional(size::XS),
            p.weak,
        );
    }
    let mut tips: Vec<(Rect, String)> = Vec::new();
    for (si, series) in spec.series.iter().enumerate() {
        let color = charts::series(si, dark);
        let pts: Vec<Pos2> = (0..n)
            .map(|i| {
                let v = series.values.get(i).copied().unwrap_or(0.0).max(0.0);
                point_at(i, (v / axis_max) as f32)
            })
            .collect();
        let fill = color.gamma_multiply(0.2);
        let mut mesh = egui::epaint::Mesh::default();
        let center_idx = mesh.vertices.len() as u32;
        mesh.colored_vertex(center, fill);
        for pt in &pts {
            mesh.colored_vertex(*pt, fill);
        }
        for i in 0..n {
            mesh.add_triangle(
                center_idx,
                center_idx + 1 + i as u32,
                center_idx + 1 + ((i + 1) % n) as u32,
            );
        }
        painter.add(Shape::mesh(mesh));
        let mut closed = pts.clone();
        closed.push(pts[0]);
        painter.add(Shape::line(closed, Stroke::new(2.0, color)));
        for (i, pt) in pts.iter().enumerate() {
            painter.circle_filled(*pt, 3.2, color);
            let v = series.values.get(i).copied().unwrap_or(0.0);
            let tip = format!(
                "{} · {}: {}",
                if series.name.is_empty() {
                    format!("Series {}", si + 1)
                } else {
                    series.name.clone()
                },
                spec.labels[i],
                fmt_value(v, &spec.unit)
            );
            tips.push((Rect::from_center_size(*pt, vec2(14.0, 14.0)), tip));
        }
    }
    drop(painter);
    for (idx, (hit, tip)) in tips.iter().enumerate() {
        ui.interact(*hit, resp.id.with(("radar", idx)), Sense::hover())
            .on_hover_text(tip);
    }
}

fn render_visual_grid(ui: &mut egui::Ui, spec: &VisualGridSpec) {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                if !spec.title.is_empty() {
                    ui.label(semibold(&spec.title, size::SM));
                }
                ui.label(
                    RichText::new(format!("▦ {}", t!("Visual grid")))
                        .size(size::XS)
                        .color(p.weak),
                );
            });
            if let Some(matrix) = &spec.matrix {
                ui.add_space(6.0);
                render_matrix(ui, matrix);
            }
            if !spec.items.is_empty() {
                ui.add_space(6.0);
                let avail = ui.available_width().max(200.0);
                let want = spec.columns.unwrap_or(3).clamp(1, 4);
                let max_fit = if avail >= 600.0 {
                    4
                } else if avail >= 430.0 {
                    3
                } else if avail >= 290.0 {
                    2
                } else {
                    1
                };
                let cols = want.min(max_fit).max(1);
                let gap = 8.0;
                let box_w = ((avail - gap * cols.saturating_sub(1) as f32) / cols as f32)
                    .max(120.0);
                for chunk in spec.items.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for item in chunk {
                            draw_grid_item(ui, box_w, item, &p);
                        }
                    });
                    ui.add_space(gap);
                }
            }
        });
}

fn render_matrix(ui: &mut egui::Ui, matrix: &GridMatrix) {
    let cols = matrix
        .headers
        .len()
        .max(matrix.rows.iter().map(Vec::len).max().unwrap_or(0));
    if cols == 0 {
        return;
    }
    let mut headers = matrix.headers.clone();
    headers.resize(cols, String::new());
    let rows: Vec<Vec<String>> = matrix
        .rows
        .iter()
        .map(|row| {
            let mut r = row.clone();
            r.resize(cols, String::new());
            r
        })
        .collect();
    let table = RichTable {
        headers,
        alignments: vec![TableAlign::Left; cols],
        rows,
    };
    render_rich_table(ui, &table);
}

fn draw_grid_item(ui: &mut egui::Ui, w: f32, item: &GridItem, p: &Palette) {
    let pad = 10.0;
    let inner_w = (w - pad * 2.0).max(40.0);
    let label_font = FontId::proportional(size::XS);
    let note_font = FontId::proportional(size::XS);
    let value_font = FontId::new(18.0, FontFamily::Name(theme::SEMIBOLD.into()));
    let label_galley = ui.painter().layout(
        item.label.clone(),
        label_font.clone(),
        p.weak,
        inner_w,
    );
    let note_galley = (!item.note.is_empty()).then(|| {
        ui.painter()
            .layout(item.note.clone(), note_font.clone(), p.weak, inner_w)
    });
    let value_galley = ui.painter().layout_no_wrap(
        truncate(&item.value, (inner_w / 8.0).max(1.0) as usize),
        value_font,
        p.text,
    );
    let value_h = value_galley.size().y.max(22.0);
    let progress_h = if item.progress.is_some() { 11.0 } else { 0.0 };
    let note_h = note_galley
        .as_ref()
        .map_or(0.0, |g| g.size().y + 5.0);
    let h = pad + label_galley.size().y + 5.0 + value_h + progress_h + note_h + pad;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter().clone();
    painter.rect_filled(rect, CornerRadius::same(8), p.raised);
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    let mut y = rect.top() + pad;
    painter.galley(
        pos2(rect.left() + pad, y),
        label_galley.clone(),
        p.weak,
    );
    y += label_galley.size().y + 5.0;
    painter.galley(
        pos2(rect.left() + pad, y + (value_h - value_galley.size().y) / 2.0),
        value_galley.clone(),
        p.text,
    );
    if !item.badge.is_empty() {
        let tone_col = item.tone.color(p);
        let g = painter.layout_no_wrap(
            item.badge.clone(),
            FontId::proportional(size::XS),
            tone_col,
        );
        let badge_size = g.size() + vec2(10.0, 4.0);
        let badge_rect = Rect::from_min_size(
            pos2(rect.right() - pad - badge_size.x, rect.top() + pad - 4.0),
            badge_size,
        );
        painter.rect_filled(
            badge_rect,
            CornerRadius::same(8),
            tone_col.gamma_multiply(0.18),
        );
        painter.rect_stroke(
            badge_rect,
            CornerRadius::same(8),
            Stroke::new(1.0, tone_col.gamma_multiply(0.55)),
            StrokeKind::Inside,
        );
        painter.galley(
            badge_rect.center() - g.size() / 2.0,
            g,
            tone_col,
        );
    }
    y += value_h;
    if let Some(progress) = item.progress {
        let track = Rect::from_min_size(
            pos2(rect.left() + pad, y + 2.0),
            vec2(inner_w, 5.0),
        );
        painter.rect_filled(track, CornerRadius::same(2), p.border);
        let fill_w = track.width() * progress.clamp(0.0, 1.0);
        if fill_w > 0.5 {
            let bar = Rect::from_min_size(track.min, vec2(fill_w, track.height()));
            let fill = if item.tone == Tone::Neutral {
                p.accent
            } else {
                item.tone.color(p)
            };
            painter.rect_filled(bar, CornerRadius::same(2), fill);
        }
        y += progress_h;
    }
    if let Some(note) = &note_galley {
        painter.galley(pos2(rect.left() + pad, y), note.clone(), p.weak);
    }
    drop(painter);
    let mut tip = item.label.clone();
    if !item.value.is_empty() {
        if !tip.is_empty() {
            tip.push_str(": ");
        }
        tip.push_str(&item.value);
    }
    if !item.note.is_empty() {
        if !tip.is_empty() {
            tip.push_str(" — ");
        }
        tip.push_str(&item.note);
    }
    if !tip.is_empty() {
        resp.on_hover_text(tip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Mode;
    use eframe::egui::RawInput;

    fn render_blocks(
        blocks: &[RichBlock],
        mode: Mode,
    ) -> Vec<(String, egui::Pos2)> {
        let ctx = egui::Context::default();
        theme::install(&ctx, mode);
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                vec2(900.0, 1200.0),
            )),
            ..Default::default()
        };
        let out = ui_util::test_frame(&ctx, input, |ui| {
            ui.set_max_width(760.0);
            for block in blocks {
                match block {
                    RichBlock::Markdown(md) => {
                        let mut cache = egui_commonmark::CommonMarkCache::default();
                        egui_commonmark::CommonMarkViewer::new().show(ui, &mut cache, md);
                    }
                    RichBlock::Table(t) => render_rich_table(ui, t),
                    RichBlock::Diagram(d) => render_diagram(ui, d),
                    RichBlock::Chart(c) => render_chart(ui, c),
                    RichBlock::Grid(g) => render_visual_grid(ui, g),
                    RichBlock::Deck(_) => {}
                    RichBlock::PendingVisual { kind, raw } => render_pending(ui, kind, raw),
                }
            }
        });
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Text(t) => Some((t.galley.text().to_string(), t.pos)),
                _ => None,
            })
            .collect()
    }

    fn all_texts(texts: &[(String, egui::Pos2)], needle: &str) -> bool {
        texts.iter().any(|(t, _)| t.contains(needle))
    }

    #[test]
    fn splits_prose_tables_visual_fences_and_fallbacks() {
        let md = "Intro text\n\n| Stat | Value | Delta |\n| :--- | :---: | ---: |\n| Speed | 1200 | +80 |\n| Power | 900 | -20 |\n\nAfter the table.\n\n```mermaid\nflowchart LR\nA[Start] -->|yes| B([Pill])\nB --> C{Check}\nC -.-> D((Circle))\n```\n\n```chart\n{\"type\":\"bar\",\"title\":\"Stats\",\"unit\":\"L\",\"labels\":[\"A\",\"B\"],\"series\":[{\"name\":\"S\",\"values\":[1,2]}]}\n```\n\n```grid\n{\"title\":\"KPIs\",\"columns\":2,\"items\":[{\"label\":\"Speed\",\"value\":1200,\"badge\":\"+80\",\"tone\":\"good\",\"progress\":0.9,\"note\":\"Capped\"}]}\n```\n\n```deck\n{\"title\":\"Deck\",\"uma_id\":100101,\"cards\":[10001,10002,10003,10004,10005],\"friend\":10006}\n```";
        let blocks = parse_rich_blocks(md, false);
        let table = blocks
            .iter()
            .find_map(|b| match b {
                RichBlock::Table(t) => Some(t),
                _ => None,
            })
            .expect("table block");
        assert_eq!(
            table.alignments,
            vec![TableAlign::Left, TableAlign::Center, TableAlign::Right]
        );
        assert_eq!(table.headers, vec!["Stat", "Value", "Delta"]);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(
            table.to_csv(),
            "Stat,Value,Delta\r\nSpeed,1200,+80\r\nPower,900,-20\r\n"
        );
        let diagram = blocks
            .iter()
            .find_map(|b| match b {
                RichBlock::Diagram(d) => Some(d),
                _ => None,
            })
            .expect("diagram block");
        assert_eq!(diagram.nodes.len(), 4);
        assert_eq!(diagram.edges.len(), 3);
        assert_eq!(diagram.nodes[0].label, "Start");
        assert_eq!(diagram.nodes[1].shape, NodeShape::Pill);
        assert_eq!(diagram.nodes[2].shape, NodeShape::Diamond);
        assert_eq!(diagram.nodes[3].shape, NodeShape::Circle);
        assert_eq!(diagram.edges[0].label.as_deref(), Some("yes"));
        assert!(diagram.edges[2].dashed);
        assert!(blocks.iter().any(|b| matches!(b, RichBlock::Chart(c) if c.title == "Stats")));
        assert!(blocks.iter().any(|b| matches!(b, RichBlock::Grid(g) if g.title == "KPIs")));
        assert!(blocks.iter().any(|b| matches!(b, RichBlock::Deck(d) if d.cards.len() == 5 && d.friend == Some(10006))));
        assert!(blocks.iter().filter(|b| matches!(b, RichBlock::Markdown(_))).count() >= 2);
    }

    #[test]
    fn streaming_pending_and_malformed_fallbacks_are_safe() {
        let partial = "Text\n\n```chart\n{\"type\":\"bar\",\"labels\":[\"A\"]";
        let blocks = parse_rich_blocks(partial, true);
        assert!(blocks.iter().any(|b| matches!(b, RichBlock::PendingVisual { kind, .. } if kind == "chart")));

        let closed = parse_rich_blocks("```chart\n{not json}\n```", false);
        assert!(
            matches!(&closed[0], RichBlock::Markdown(raw) if raw.contains("```chart")),
            "malformed chart must fall back to markdown code block: {closed:?}"
        );

        let sequence = parse_rich_blocks(
            "```mermaid\nsequenceDiagram\nparticipant A as Alice\nparticipant B as Bob\nA->>B: Hello\nB-->>A: Reply\n```",
            false,
        );
        let spec = match &sequence[0] {
            RichBlock::Diagram(d) => d,
            other => panic!("expected diagram, got {other:?}"),
        };
        assert!(spec.sequence);
        assert_eq!(spec.participants.len(), 2);
        assert_eq!(spec.participants[0].1, "Alice");
        assert_eq!(spec.messages.len(), 2);
        assert!(spec.messages[1].dashed);
    }

    #[test]
    fn cyclic_mermaid_graph_renders_without_hanging() {
        let blocks = parse_rich_blocks(
            "```mermaid\nflowchart LR\nA --> B\nB --> C\nC --> A\nC --> C\n```",
            false,
        );
        let spec = match &blocks[0] {
            RichBlock::Diagram(d) => d,
            other => panic!("expected diagram, got {other:?}"),
        };
        assert_eq!(spec.nodes.len(), 3);
        for mode in [Mode::Dark, Mode::Light] {
            let texts = render_blocks(&blocks, mode);
            assert!(all_texts(&texts, "A"));
        }
    }

    #[test]
    fn renders_every_visual_type_in_dark_and_light() {
        let table = RichTable {
            headers: vec!["Stat".into(), "Value".into()],
            alignments: vec![TableAlign::Left, TableAlign::Right],
            rows: vec![vec!["Speed".into(), "+80".into()]],
        };
        let flowchart = DiagramSpec {
            direction: DiagramDirection::LR,
            nodes: vec![
                DiagramNode {
                    id: "a".into(),
                    label: "Start".into(),
                    shape: NodeShape::Pill,
                    tone: Tone::Good,
                },
                DiagramNode {
                    id: "b".into(),
                    label: "Check".into(),
                    shape: NodeShape::Diamond,
                    tone: Tone::Neutral,
                },
            ],
            edges: vec![DiagramEdge {
                from: "a".into(),
                to: "b".into(),
                label: Some("yes".into()),
                dashed: false,
                thick: false,
                arrow: true,
            }],
            ..Default::default()
        };
        let sequence = match parse_rich_blocks(
            "```mermaid\nsequenceDiagram\nA->>B: Hello\nB-->>A: Reply\n```",
            false,
        )
        .into_iter()
        .next()
        {
            Some(RichBlock::Diagram(d)) => d,
            other => panic!("expected sequence diagram, got {other:?}"),
        };
        let charts = vec![
            ChartSpec {
                kind: ChartKind::Bar,
                title: "Bar".into(),
                unit: "L".into(),
                labels: vec!["A".into(), "B".into()],
                series: vec![ChartSeries {
                    name: "S1".into(),
                    values: vec![1.0, 2.0],
                }],
            },
            ChartSpec {
                kind: ChartKind::HBar,
                title: "HBar".into(),
                unit: "L".into(),
                labels: vec!["A".into(), "B".into()],
                series: vec![ChartSeries {
                    name: "S1".into(),
                    values: vec![3.0, -1.0],
                }],
            },
            ChartSpec {
                kind: ChartKind::GroupedBar,
                title: "Grouped".into(),
                unit: "".into(),
                labels: vec!["A".into(), "B".into()],
                series: vec![
                    ChartSeries {
                        name: "S1".into(),
                        values: vec![1.0, 2.0],
                    },
                    ChartSeries {
                        name: "S2".into(),
                        values: vec![2.0, 1.0],
                    },
                ],
            },
            ChartSpec {
                kind: ChartKind::Line,
                title: "Line".into(),
                unit: "%".into(),
                labels: vec!["A".into(), "B".into(), "C".into()],
                series: vec![ChartSeries {
                    name: "S1".into(),
                    values: vec![1.0, 3.0, 2.0],
                }],
            },
            ChartSpec {
                kind: ChartKind::Pie,
                title: "Pie".into(),
                unit: "".into(),
                labels: vec!["A".into(), "B".into()],
                series: vec![ChartSeries {
                    name: "".into(),
                    values: vec![3.0, 1.0],
                }],
            },
            ChartSpec {
                kind: ChartKind::Radar,
                title: "Radar".into(),
                unit: "".into(),
                labels: vec!["Speed".into(), "Stamina".into(), "Power".into(), "Guts".into(), "Wit".into()],
                series: vec![ChartSeries {
                    name: "Build A".into(),
                    values: vec![1200.0, 900.0, 1000.0, 600.0, 1000.0],
                }],
            },
        ];
        let grid = VisualGridSpec {
            title: "Summary".into(),
            columns: Some(2),
            items: vec![GridItem {
                label: "Speed".into(),
                value: "1200".into(),
                badge: "+80".into(),
                tone: Tone::Good,
                progress: Some(0.9),
                note: "Capped".into(),
            }],
            matrix: Some(GridMatrix {
                headers: vec!["A".into(), "B".into()],
                rows: vec![vec!["1".into(), "2".into()]],
            }),
        };
        let pending = RichBlock::PendingVisual {
            kind: "chart".into(),
            raw: "```chart\n{".into(),
        };
        for mode in [Mode::Dark, Mode::Light] {
            let texts = render_blocks(&[RichBlock::Table(table.clone())], mode);
            assert!(all_texts(&texts, "Speed"));
            assert!(all_texts(&texts, "+80"));
            let texts = render_blocks(&[RichBlock::Diagram(flowchart.clone())], mode);
            assert!(all_texts(&texts, "Start"));
            assert!(all_texts(&texts, "yes"));
            let texts = render_blocks(&[RichBlock::Diagram(sequence.clone())], mode);
            assert!(all_texts(&texts, "Hello") || all_texts(&texts, "A"));
            for chart in &charts {
                let texts = render_blocks(&[RichBlock::Chart(chart.clone())], mode);
                assert!(!texts.is_empty(), "{mode:?} {:?} rendered no text", chart.kind);
            }
            let texts = render_blocks(&[RichBlock::Grid(grid.clone())], mode);
            assert!(all_texts(&texts, "Speed"));
            let texts = render_blocks(&[pending.clone()], mode);
            assert!(all_texts(&texts, "🎨"));
        }
    }

    #[test]
    fn inline_deck_block_validates_cards_and_renders() {
        let mut app = App::for_tests();
        let ids: Vec<u32> = app.kb.cards.keys().copied().take(6).collect();
        assert!(ids.len() >= 5, "fixture knowledge needs at least 6 cards");
        let friend = ids.get(5).copied();
        let json = serde_json::json!({
            "title": "Inline Deck",
            "cards": ids.iter().take(5).copied().collect::<Vec<_>>(),
            "friend": friend,
        });
        let md = format!("```deck\n{json}\n```");
        let ctx = egui::Context::default();
        theme::install(&ctx, Mode::Dark);
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 900.0))),
            ..Default::default()
        };
        let mut actions = Vec::new();
        let out = ui_util::test_frame(&ctx, input, |ui| {
            ui.set_max_width(720.0);
            render_assistant_markdown(&mut app, ui, &md, false, &mut actions);
        });
        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect();
        assert!(texts.iter().any(|t| t.contains("Inline Deck")));

        let bad_md = "```deck\n{\"cards\":[99999999],\"friend\":99999998}\n```";
        let ctx = egui::Context::default();
        theme::install(&ctx, Mode::Dark);
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 900.0))),
            ..Default::default()
        };
        let out = ui_util::test_frame(&ctx, input, |ui| {
            render_assistant_markdown(&mut app, ui, bad_md, false, &mut actions);
        });
        let texts: Vec<String> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Text(t) => Some(t.galley.text().to_string()),
                _ => None,
            })
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("Skipped deck block")),
            "invalid cards must warn: {texts:?}"
        );
    }

    fn text_rects(out: &egui::FullOutput) -> Vec<(String, Rect)> {
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Text(t) => Some((
                    t.galley.text().to_string(),
                    Rect::from_min_size(t.pos, t.galley.size()),
                )),
                _ => None,
            })
            .collect()
    }

    fn text_named<'a>(texts: &'a [(String, Rect)], needle: &str) -> &'a (String, Rect) {
        texts
            .iter()
            .find(|(t, _)| t.contains(needle))
            .unwrap_or_else(|| panic!("missing text shape {needle:?} in {texts:?}"))
    }

    #[test]
    fn assistant_markdown_stacks_prose_table_csv_and_notes_vertically() {
        let prev_lang = crate::lang::current();
        crate::lang::set(crate::lang::Lang::En);
        let mut app = App::for_tests();
        let md = "Here is the build comparison for the next CM.\n\n| Uma | Build | Win rate |\n| :--- | :--- | ---: |\n| Oguri Cap | Speed 1200 | 92% |\n| Kitasan Black | Stamina 1100 | 88% |\n\nNotes:\n\n- Run the simulator with your own deck.\n- Check stamina before locking in skills.";
        for mode in [Mode::Dark, Mode::Light] {
            let ctx = egui::Context::default();
            theme::install(&ctx, mode);
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 1200.0))),
                ..Default::default()
            };
            let mut actions = Vec::new();
            // Mirrors a horizontal parent (the old broken layout) to prove the renderer
            // stacks its blocks top-to-bottom on its own.
            let out = ui_util::test_frame(&ctx, input, |ui| {
                ui.set_width(720.0);
                ui.horizontal(|ui| {
                    ui.set_width(720.0);
                    render_assistant_markdown(&mut app, ui, md, false, &mut actions);
                });
            });
            let texts = text_rects(&out);
            let context = format!("{mode:?}");
            let prose = text_named(&texts, "Here is the build comparison").1;
            let csv = text_named(&texts, "CSV").1;
            let table = text_named(&texts, "Oguri Cap").1;
            let notes = text_named(&texts, "Notes:").1;
            assert!(
                prose.top() < csv.top() && csv.top() < table.top() && table.top() < notes.top(),
                "{context}: reply blocks stacked horizontally: prose {prose:?}, csv {csv:?}, table {table:?}, notes {notes:?}"
            );
            assert!(
                notes.width() >= 24.0 && notes.height() <= 34.0,
                "{context}: Notes collapsed into a narrow column: {notes:?}"
            );
            assert!(
                csv.bottom() <= table.top(),
                "{context}: CSV bar overlaps the table: csv {csv:?}, table {table:?}"
            );
            for (text, rect) in &texts {
                if text.contains("CSV") {
                    continue;
                }
                assert!(
                    !csv.expand(2.0).intersects(*rect),
                    "{context}: CSV overlaps {text:?} at {rect:?}"
                );
            }
        }
        crate::lang::set(prev_lang);
    }

    #[test]
    fn followups_fence_is_hidden_during_stream_and_after() {
        let partial_header = "Main answer.\n\n```fol";
        assert_eq!(strip_followups_for_display(partial_header, true), "Main answer.");
        assert_eq!(
            strip_followups_for_display("Main answer.\n\n```fsharp\nlet x = 1", true),
            "Main answer.\n\n```fsharp\nlet x = 1"
        );
        let partial_body = "Main answer.\n\n```followups\n[\"First?\", \"Sec";
        assert_eq!(strip_followups_for_display(partial_body, true), "Main answer.");
        assert!(parse_rich_blocks(partial_body, true).iter().all(|b| {
            matches!(b, RichBlock::Markdown(m) if m.trim() == "Main answer.")
        }));
        let complete = "Main answer.\n\n```followups\n[\"A?\", \"B?\", \"C?\"]\n```";
        assert_eq!(strip_followups_for_display(complete, false), "Main answer.");
        let blocks = parse_rich_blocks(complete, false);
        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], RichBlock::Markdown(m) if m.trim() == "Main answer."));
        let nested = "```md\n```followups\n[\"literal\"]\n```\n```\nDone.";
        assert_eq!(strip_followups_for_display(nested, false), nested);
    }
}
