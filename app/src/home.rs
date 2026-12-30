//! What Home shows that takes work to find: the next Champions Meeting's community meta, your best
//! trainees and cards for it, your plan's progress, the month of events ahead, recent plans and
//! results, badges and tips. Built once per change (`HomeCache::key`), never per frame.

use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use crate::App;
use crate::knowledge::{EventPreset, Knowledge, Style};
use crate::live::{Announcement, Kind};
use crate::tab_planner::{PLAN_MARKER, Plan, Purpose};

/// The rolling window spans two months, and grows in the same step (the timeline's edges page it
/// forward and back by one chunk).
pub(crate) const WINDOW_CHUNK_DAYS: i64 = 60;

/// Days either side of today the window starts with.
const INITIAL_PAST_DAYS: i64 = WINDOW_CHUNK_DAYS / 2;
const INITIAL_FUTURE_DAYS: i64 = WINDOW_CHUNK_DAYS / 2;

/// How much of a prepended chunk stays in view: the rail is shifted this far short of its old
/// position, so the new columns peek in at the left instead of the viewport jumping to them.
pub(crate) const PEEK_PX: f32 = 56.0;

/// The shortest a chunk that needs no network shows its loading state, so an expansion that is
/// satisfied from data already in hand still reads as a step rather than a jump.
pub(crate) const MIN_CHUNK_TRANSITION_MS: u64 = 350;

/// How many leading words two titles must share to count as the same event.
const STEM_WORDS: usize = 5;

/// How many milestone ticks an event bar shows before its list is truncated.
const MAX_MILESTONES: usize = 4;

/// Maximum combined featured Umamusume/Support Card entities attached to a scout card.
const MAX_FEATURED_ENTITIES: usize = 6;

/// Release-date proximity window (days) used when a scout announcement names a character without
/// an explicit `[Title]` bracket.
const FEATURED_RELEASE_WINDOW_DAYS: i64 = 60;

/// What kind of event a timeline bar is; each has a fixed series colour.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cat {
    Cm,
    Legend,
    Heroes,
    Event,
    Scouts,
    Campaign,
}

impl Cat {
    pub const ALL: [Cat; 6] = [
        Cat::Cm,
        Cat::Legend,
        Cat::Heroes,
        Cat::Event,
        Cat::Scouts,
        Cat::Campaign,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Cat::Cm => "Champions Meeting",
            Cat::Legend => "Legend Race",
            Cat::Heroes => "League of Heroes",
            Cat::Event => "Story and events",
            Cat::Scouts => "Scouts (banners)",
            Cat::Campaign => "Campaigns",
        }
    }

    /// Its slot in `charts::series`.
    pub fn slot(self) -> usize {
        match self {
            Cat::Cm => 0,
            Cat::Legend => 1,
            Cat::Event => 2,
            Cat::Campaign => 3,
            Cat::Scouts => 4,
            Cat::Heroes => 6,
        }
    }
}

/// One bar on the "Coming up" timeline.
#[derive(Clone, Debug)]
pub(crate) struct TimelineItem {
    pub name: String,
    pub start: i64,
    pub end: i64,
    pub cat: Cat,
    pub article: Option<u32>,
    /// More for the hover, e.g. a Legend Race's conditions.
    pub detail: String,
    /// Umalator's guess, not announced.
    pub estimated: bool,
    /// The official announcement's banner image (HTTPS), when there is one.
    pub image: Option<String>,
    /// The announcement's title as written, for hovers.
    pub full_title: String,
    /// Multi-period schedules (a Legend Race's two availability windows), soonest first.
    pub periods: Vec<(i64, i64)>,
    /// The event's own milestones — a CM's League Selection, Round 1 and end, a Legend Race's
    /// parts — as (label, when), soonest first.
    pub milestones: Vec<(String, i64)>,
    /// Refined event subtype shown in the card eyebrow (e.g. `"Character scout"`).
    pub subtype_label: &'static str,
    /// Glyph paired with `subtype_label`.
    pub subtype_icon: &'static str,
    /// Data-driven qualifiers inferred from `estimated` and title keywords (e.g. `"Rerun"`).
    pub qualifiers: Vec<&'static str>,
    /// Matched featured Umamusume outfit ids for Scout cards (longest-name-first, deduplicated).
    pub featured_umas: Vec<u32>,
    /// Matched featured Support Card ids for Scout cards.
    pub featured_cards: Vec<u32>,
}

/// The layout "Coming up" is drawn in: columns of dates left to right, or date sections stacked.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum TimelineLayout {
    /// Date columns side by side on a horizontal axis rail.
    #[default]
    Horizontal,
    /// Date sections stacked top to bottom, cards wrapped a few per row.
    Vertical,
}

/// Event status filter for "Coming up": all events, only ongoing, or only ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum TimelineStatusFilter {
    /// Shows ongoing, ended, and upcoming events.
    #[default]
    All,
    /// Shows only events currently running (`start <= now < end`).
    Live,
    /// Shows only events that have already ended (`end <= now`).
    Ended,
}

impl TimelineStatusFilter {
    pub const ALL: [TimelineStatusFilter; 3] = [
        TimelineStatusFilter::All,
        TimelineStatusFilter::Live,
        TimelineStatusFilter::Ended,
    ];

    pub fn matches(self, item: &TimelineItem, now: i64) -> bool {
        match self {
            TimelineStatusFilter::All => true,
            TimelineStatusFilter::Live => now >= item.start && now < item.end,
            TimelineStatusFilter::Ended => item.end <= now,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TimelineStatusFilter::All => "Show both",
            TimelineStatusFilter::Live => "Live now",
            TimelineStatusFilter::Ended => "Ended",
        }
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            TimelineStatusFilter::All => "Show both ongoing and ended events (plus upcoming)",
            TimelineStatusFilter::Live => "Show only events currently running",
            TimelineStatusFilter::Ended => "Show only events that have ended",
        }
    }
}

/// One date column of "Coming up": the local day its events start on, and those events.
#[derive(Clone, Debug)]
pub(crate) struct DateColumn {
    /// The local (year, month, day) of the column.
    pub local_ymd: (i64, u32, u32),
    /// Days since 1970-01-01 of that local date, for gaps and comparisons.
    pub day_serial: i64,
    /// Weekday, 0 = Sunday.
    pub weekday: u32,
    /// Days since the previous column, when this is not the first one.
    pub gap_days_from_prev: Option<i64>,
    /// Indices into the timeline, in start order.
    pub items: Vec<usize>,
}

/// The community meta for the next CM: its top style, the ranking and the recommended stats.
#[derive(Clone, Debug)]
pub(crate) struct CmMeta {
    pub ranking: Vec<String>,
    pub top: Style,
    pub stats: Vec<String>,
}

/// How far a saved plan for the next CM has got.
#[derive(Clone, Debug)]
pub(crate) struct PlanProgress {
    pub path: PathBuf,
    pub title: String,
    pub trainee: Option<u32>,
    /// Cards chosen, of six (five own plus the friend).
    pub deck: usize,
    pub skills: usize,
    pub simulated: bool,
}

/// A badge on the trainer card: (icon, name, how to earn it, earned).
pub(crate) type Badge = (&'static str, &'static str, &'static str, bool);

#[derive(Clone, Default)]
pub(crate) struct HomeCache {
    pub key: u64,
    pub cm: Option<EventPreset>,
    pub meta: Option<CmMeta>,
    /// Your best trainees for the next CM in its top style.
    pub best: Vec<u32>,
    /// Owned cards the sheet backs strongly (★★★) for the next CM's top style, strongest first.
    pub showcase: Vec<(u32, f32)>,
    /// Cards in that style's decks you don't own, with the strongest tier that runs them.
    pub wishlist: Vec<(u32, &'static str)>,
    pub plan: Option<PlanProgress>,
    /// Saved plans, newest first: (path, title, modified).
    pub recent_plans: Vec<(PathBuf, String, i64)>,
    /// The newest row of each results log: (log, date, summary).
    pub recent_results: Vec<(&'static str, String, String)>,
    pub timeline: Vec<TimelineItem>,
    pub badges: Vec<Badge>,
    pub trainer_since: Option<String>,
    /// Owned and released: umas, SSR cards, SR cards.
    pub completion: [(usize, usize); 3],
    /// Owned umas with A or better at each distance (rows) and style (columns).
    pub aptitude: Vec<Vec<usize>>,
    pub aptitude_names: Vec<Vec<String>>,
    /// (term, explanation, source) for "Did you know?".
    pub tips: Vec<(String, String, String)>,
}

/// One 2-month expansion of "Coming up"'s window that is in flight.
pub(crate) struct ChunkLoadJob {
    /// Older pages being fetched from umamusume.com. A future expansion needs no network, so it
    /// holds only the settle delay.
    pub rx: Option<std::sync::mpsc::Receiver<Result<crate::live::NewsChunk, String>>>,
    /// When it started, so a cache-satisfied expansion still honours
    /// [`MIN_CHUNK_TRANSITION_MS`].
    pub started_at: std::time::Instant,
    /// The window bound it adopts when it lands: `window_start` for a past chunk, `window_end`
    /// for a future one.
    pub target: i64,
    /// Whole days it adds, which is how far the rail shifts to stay anchored.
    pub added_days: i64,
}

#[derive(Default)]
pub(crate) struct HomeState {
    pub cache: Option<HomeCache>,
    /// Steps the daily picks on by one each, for the ↻ buttons.
    pub uma_offset: usize,
    pub tip_offset: usize,
    /// When Home first showed this session, for the count-up.
    pub shown_at: Option<f64>,
    /// "Coming up": the category pill that filters the timeline (and, in vertical mode, one date
    /// section's events) — `None` = all.
    pub timeline_filter: Option<Cat>,
    /// "Coming up": filters by event lifecycle status (all/both, live, or ended).
    pub timeline_status: TimelineStatusFilter,
    /// "Coming up": the quick search over titles, categories and details.
    pub timeline_search: String,
    /// Date columns left to right, or date sections stacked.
    pub timeline_layout: TimelineLayout,
    /// Cards whose inline `Info` drawer is open, keyed by `(article, name, start)`.
    pub timeline_expanded: std::collections::HashSet<String>,
    /// A one-shot horizontal scroll target, set by `📅 Today` and `◀`/`▶` and taken next frame.
    pub timeline_scroll_x: Option<f32>,
    /// The horizontal scroll position the last frame ended at, so `◀`/`▶` can step from it.
    pub timeline_offset: f32,
    /// A one-shot request to bring the `Today` marker into view.
    pub timeline_jump_today: bool,
    /// The first UTC second of the day-by-day window, at a local midnight; `0` until pinned.
    pub timeline_window_start: i64,
    /// The end of that window (exclusive), at a local midnight.
    pub timeline_window_end: i64,
    /// The 2-month expansion in flight at each end of the window.
    pub loading_past: Option<ChunkLoadJob>,
    pub loading_future: Option<ChunkLoadJob>,
    /// An end stops expanding once there is provably nothing older or newer to show.
    pub past_exhausted: bool,
    pub future_exhausted: bool,
    /// The widest scroll offset the canvas had last frame, so `▶` can tell it sits at the end.
    pub timeline_max_offset: f32,
    /// Whole days prepended at the left whose width the rail has not been shifted by yet.
    pub timeline_anchor_days: i64,
    /// Horizontal board content width recorded last frame, used to anchor scroll when earlier
    /// date columns are prepended.
    pub timeline_prev_content_w: f32,
    /// Set while the middle button is held after a press that began over the rail, so a pan keeps
    /// following the pointer once it leaves the rail.
    pub timeline_panning: bool,
    /// One-shot requests raised by the canvas' edge pills, wheel overscroll and `◀`/`▶`.
    pub timeline_want_past: bool,
    pub timeline_want_future: bool,
}

/// The UTC second the local civil day of `t` starts on, in this computer's time zone.
pub(crate) fn local_day_start(t: i64) -> i64 {
    let (_, _, _, h, mi, _) = crate::live::local(t);
    t - (i64::from(h) * 3600 + i64::from(mi) * 60 + t.rem_euclid(60))
}

impl HomeState {
    /// Pins the rolling window to the two months around today, once: its edges are only moved by
    /// the timeline's own pagination.
    pub(crate) fn ensure_timeline_window(&mut self, now: i64) {
        if self.timeline_window_start != 0 && self.timeline_window_end != 0 {
            return;
        }
        let day_start = local_day_start(now);
        self.timeline_window_start = day_start - INITIAL_PAST_DAYS * 86_400;
        self.timeline_window_end = day_start + (INITIAL_FUTURE_DAYS + 1) * 86_400;
    }
}

/// "The story event Happy New Future! A Sentimental Sunrise is coming soon!" → "Happy New Future! A Sentimental Sunrise".
fn clean_title(title: &str) -> String {
    let mut t = title.trim();
    for prefix in [
        "The story event ",
        "The race event ",
        "The event ",
        "New ",
        "The ",
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            t = rest;
        }
    }
    let lower = t.to_ascii_lowercase();
    let cut = [
        " is coming",
        " is here",
        " has begun",
        " now available",
        " out now",
        " coming soon",
        " is set to",
        " has ended",
        " are here",
    ]
    .iter()
    .filter_map(|s| lower.find(s))
    .min()
    .unwrap_or(t.len());
    t[..cut]
        .trim()
        .trim_matches('"')
        .trim_end_matches('!')
        .trim()
        .to_string()
}

/// The name's words, lowercased and stripped of punctuation, for comparing two titles.
fn title_words(name: &str) -> Vec<String> {
    name.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Whether two titles name the same thing: their leading words agree, so a teaser ("… is coming
/// soon!") and the announcement that follows it are not two cards.
fn same_stem(a: &str, b: &str) -> bool {
    let (a, b) = (title_words(a), title_words(b));
    let n = a.len().min(b.len()).min(STEM_WORDS);
    n >= 3 && a[..n] == b[..n]
}

/// Whether `o` already covers an event of kind `cat` with this window: the same start and end, or
/// an overlapping window under the same title stem. Character and Support Card scouts commonly
/// share identical availability periods, so scouts only deduplicate within the same subtype.
fn same_event(
    o: &TimelineItem,
    cat: Cat,
    subtype_label: &str,
    name: &str,
    start: i64,
    end: i64,
) -> bool {
    o.cat == cat
        && (cat != Cat::Scouts || o.subtype_label == subtype_label)
        && ((o.start == start && o.end == end)
            || (o.start < end && start < o.end && same_stem(&o.name, name)))
}

/// Groups the timeline entries in `indices` into one column per local start day, soonest first.
pub(crate) fn group_by_local_day(items: &[TimelineItem], indices: &[usize]) -> Vec<DateColumn> {
    let mut days: Vec<(i64, (i64, u32, u32), Vec<usize>)> = Vec::new();
    for &k in indices {
        let Some(item) = items.get(k) else {
            continue;
        };
        let (y, m, d, _, _, _) = crate::live::local(item.start);
        let serial = crate::live::days_from_civil(y, m, d);
        match days.iter_mut().find(|(s, ..)| *s == serial) {
            Some((_, _, list)) => list.push(k),
            None => days.push((serial, (y, m, d), vec![k])),
        }
    }
    days.sort_by_key(|(serial, ..)| *serial);
    let mut prev: Option<i64> = None;
    let mut out = Vec::with_capacity(days.len());
    for (day_serial, local_ymd, mut list) in days {
        list.sort_by_key(|k| items.get(*k).map_or((0, 0), |i| (i.start, i.end)));
        let gap_days_from_prev = prev.map(|p| day_serial - p);
        prev = Some(day_serial);
        out.push(DateColumn {
            local_ymd,
            day_serial,
            weekday: (day_serial + 4).rem_euclid(7) as u32,
            gap_days_from_prev,
            items: list,
        });
    }
    out
}

fn category(a: &Announcement) -> Option<Cat> {
    if a.id >= 100_000 || a.title.contains("has ended") || a.title.starts_with("Issue") {
        return None;
    }
    let t = a.title.to_ascii_lowercase();
    Some(match a.kind {
        Kind::ChampionsMeeting => return None,
        Kind::LegendRace => Cat::Legend,
        Kind::LeagueOfHeroes => Cat::Heroes,
        Kind::Other if t.contains("scout") => Cat::Scouts,
        Kind::Other if t.contains("event") => Cat::Event,
        Kind::Other => Cat::Campaign,
    })
}

/// Infers a specific eyebrow label and icon from category and announcement title keywords.
pub(crate) fn classify_subtype(cat: Cat, title: &str) -> (&'static str, &'static str) {
    let lower = title.to_ascii_lowercase();
    match cat {
        Cat::Cm => ("Champions Meeting", "🏆"),
        Cat::Legend => ("Legend Race", "🏇"),
        Cat::Heroes => ("League of Heroes", "🎖"),
        Cat::Event if lower.contains("story") => ("Story event", "📖"),
        Cat::Event => ("Story and events", "📖"),
        Cat::Scouts => {
            let has_support = lower.contains("support") || lower.contains("card");
            let has_char = lower.contains("pretty derby")
                || lower.contains("trainee")
                || lower.contains("character");
            if has_support && !has_char {
                ("Support scout", "🃏")
            } else if has_char && !has_support {
                ("Character scout", "👤")
            } else {
                ("Scouts (banners)", "🎴")
            }
        }
        Cat::Campaign if lower.contains("mission") => ("Mission campaign", "🎁"),
        Cat::Campaign => ("Campaigns", "🎉"),
    }
}

/// Infers compact qualifier labels from announcement uncertainty and title keywords.
pub(crate) fn classify_qualifiers(title: &str, estimated: bool) -> Vec<&'static str> {
    let lower = title.to_ascii_lowercase();
    let mut out = Vec::new();
    if estimated {
        out.push("Estimated");
    } else if lower.contains("predicted") {
        out.push("Predicted");
    }
    if lower.contains("rerun")
        || lower.contains("re-run")
        || lower.contains("encore")
        || lower.contains("revival")
    {
        out.push("Rerun");
    }
    if lower.contains("guaranteed")
        || lower.contains("pick-up guaranteed")
        || lower.contains("paid carat")
    {
        out.push("Guaranteed");
    }
    out
}

/// Finds the first word-bounded occurrence of `needle` inside `haystack` (both already lowercased).
fn find_phrase_ci(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let mut offset = 0usize;
    while let Some(pos) = haystack[offset..].find(needle) {
        let start = offset + pos;
        let end = start + needle.len();
        let left_ok = haystack[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return Some((start, end));
        }
        let step = haystack[start..].chars().next().map_or(1, char::len_utf8);
        offset = start + step;
    }
    None
}

fn spans_overlap(covered: &[(usize, usize)], start: usize, end: usize) -> bool {
    covered.iter().any(|&(a, b)| start < b && a < end)
}

fn release_distance_days(release: &str, event_epoch: i64) -> Option<i64> {
    if release.len() < 10 {
        return None;
    }
    let rel = crate::live::date_epoch(&release[..10])?;
    Some((rel - event_epoch).abs() / 86_400)
}

fn rarity_rank(rarity: &str) -> u8 {
    match rarity {
        "SSR" => 3,
        "SR" => 2,
        "R" => 1,
        _ => 0,
    }
}

/// Data-driven name matching against `kb.umas` and `kb.cards` for Scout cards so banners display
/// real featured thumbnails without hard-coding character or card IDs.
pub(crate) fn attach_featured_entities(
    items: &mut [TimelineItem],
    news: &[Announcement],
    kb: &Knowledge,
) {
    if kb.umas.is_empty() && kb.cards.is_empty() {
        return;
    }
    let mut umas: Vec<_> = kb.umas.values().collect();
    umas.sort_by(|a, b| b.name.len().cmp(&a.name.len()).then(a.id.cmp(&b.id)));
    let mut cards: Vec<_> = kb.cards.values().collect();
    cards.sort_by(|a, b| b.uma.len().cmp(&a.uma.len()).then(a.id.cmp(&b.id)));

    for item in items.iter_mut() {
        if item.cat != Cat::Scouts {
            continue;
        }
        let hint = item
            .article
            .and_then(|id| news.iter().find(|a| a.id == id))
            .map(|a| a.featured_hint.as_str())
            .unwrap_or("");
        let haystack = if hint.is_empty() {
            item.full_title.to_lowercase()
        } else {
            format!("{}\n{}", item.full_title, hint).to_lowercase()
        };
        let want_umas = item.subtype_label != "Support scout";
        let want_cards = item.subtype_label != "Character scout";

        let mut matched_umas: Vec<u32> = Vec::new();
        if want_umas {
            // Candidate tuple: (pos, exact_outfit, release_dist, id, chara_key, span)
            let mut candidates: Vec<(usize, bool, i64, u32, u32, (usize, usize))> = Vec::new();
            for u in &umas {
                if u.name.chars().count() < 3 {
                    continue;
                }
                let name_lower = u.name.to_lowercase();
                let Some(span) = find_phrase_ci(&haystack, &name_lower) else {
                    continue;
                };
                let exact_outfit = !u.outfit.is_empty()
                    && haystack.contains(&format!("[{}]", u.outfit.to_lowercase()));
                let dist = release_distance_days(&u.release, item.start).unwrap_or(i64::MAX);
                if !exact_outfit && dist > FEATURED_RELEASE_WINDOW_DAYS {
                    continue;
                }
                let chara_key = if u.chara_id != 0 { u.chara_id } else { u.id };
                candidates.push((span.0, exact_outfit, dist, u.id, chara_key, span));
            }
            candidates.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then((b.5.1 - b.5.0).cmp(&(a.5.1 - a.5.0)))
                    .then(a.2.cmp(&b.2))
                    .then(a.0.cmp(&b.0))
                    .then(a.3.cmp(&b.3))
            });
            let mut covered: Vec<(usize, usize)> = Vec::new();
            let mut seen_chara: Vec<u32> = Vec::new();
            for (_, _, _, id, chara_key, span) in candidates {
                if seen_chara.contains(&chara_key) || spans_overlap(&covered, span.0, span.1) {
                    continue;
                }
                seen_chara.push(chara_key);
                covered.push(span);
                matched_umas.push(id);
                if matched_umas.len() >= MAX_FEATURED_ENTITIES {
                    break;
                }
            }
        }

        let mut matched_cards: Vec<u32> = Vec::new();
        if want_cards {
            // Exact `[title]` matches first, then character-name matches closest to release date.
            let mut candidates: Vec<(bool, i64, std::cmp::Reverse<u8>, u32, String, Option<(usize, usize)>)> =
                Vec::new();
            for card in &cards {
                let title_lower = card.title.to_lowercase();
                let bracket_match = card.title.chars().count() >= 4
                    && haystack.contains(&format!("[{title_lower}]"));
                let uma_lower = card.uma.to_lowercase();
                let span = (card.uma.chars().count() >= 3)
                    .then(|| find_phrase_ci(&haystack, &uma_lower))
                    .flatten();
                let exact_title = bracket_match && (span.is_some() || card.title.chars().count() >= 6);
                if !exact_title && span.is_none() {
                    continue;
                }
                let dist = release_distance_days(&card.release, item.start).unwrap_or(i64::MAX);
                if !exact_title && dist > FEATURED_RELEASE_WINDOW_DAYS {
                    continue;
                }
                candidates.push((
                    exact_title,
                    dist,
                    std::cmp::Reverse(rarity_rank(&card.rarity)),
                    card.id,
                    uma_lower,
                    span,
                ));
            }
            candidates.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then(a.1.cmp(&b.1))
                    .then(a.2.cmp(&b.2))
                    .then(a.3.cmp(&b.3))
            });
            let mut seen_uma_name: Vec<String> = Vec::new();
            let mut covered: Vec<(usize, usize)> = Vec::new();
            for (exact_title, _, _, id, uma_lower, span) in candidates {
                if matched_cards.contains(&id) {
                    continue;
                }
                if !exact_title {
                    if seen_uma_name.contains(&uma_lower) {
                        continue;
                    }
                    if let Some(sp) = span
                        && spans_overlap(&covered, sp.0, sp.1)
                    {
                        continue;
                    }
                    if let Some(sp) = span {
                        covered.push(sp);
                    }
                    seen_uma_name.push(uma_lower);
                }
                matched_cards.push(id);
                if matched_cards.len() >= MAX_FEATURED_ENTITIES {
                    break;
                }
            }
        }

        // Keep both sides represented on combined scout banners while capping total at 6.
        if !matched_umas.is_empty() && !matched_cards.is_empty() {
            let max_total = MAX_FEATURED_ENTITIES;
            if matched_umas.len() + matched_cards.len() > max_total {
                let half = max_total / 2;
                let u_keep = matched_umas.len().min(half);
                let c_keep = matched_cards.len().min(max_total - u_keep);
                let u_keep = matched_umas.len().min(max_total - c_keep);
                matched_umas.truncate(u_keep);
                matched_cards.truncate(c_keep);
            }
        }
        item.featured_umas = matched_umas;
        item.featured_cards = matched_cards;
    }
}

/// The events that overlap `[window_start, window_end)`: Champions Meetings from the merged
/// schedule (announced or estimated, past ones included so the canvas can show what ended), then
/// everything in the news with a date range.
pub(crate) fn timeline_in_window(
    cms: &[&EventPreset],
    news: &[Announcement],
    window_start: i64,
    window_end: i64,
) -> Vec<TimelineItem> {
    let mut out: Vec<TimelineItem> = Vec::new();
    for e in cms {
        let estimated = !e.announced;
        let (start, end) = match (e.league_selection.or(e.round1), e.ends) {
            (Some(s), Some(en)) => (s, en),
            (Some(s), None) => (s, e.round1.unwrap_or(s) + 6 * 86_400),
            (None, _) => {
                let Some(d) = crate::live::date_epoch(&e.date) else {
                    continue;
                };
                (d - 3 * 86_400, d + 6 * 86_400)
            }
        };
        if end > window_start && start < window_end {
            let detail = format!(
                "{} · {}{}",
                e.course_name,
                e.conditions,
                if estimated {
                    t!("\nEstimated by Umalator: not announced yet")
                } else {
                    ""
                }
            );
            // An announced CM carries its banner; otherwise use the announcement's, by article.
            let image = e.image.clone().or_else(|| {
                e.article
                    .and_then(|id| news.iter().find(|a| a.id == id))
                    .and_then(|a| a.image.clone())
            });
            let full_title = e
                .article
                .and_then(|id| news.iter().find(|a| a.id == id))
                .map(|a| a.title.clone())
                .unwrap_or_else(|| format!("CM: {}", e.name));
            let mut periods: Vec<(i64, i64)> = Vec::new();
            if let (Some(s), Some(en)) = (e.league_selection, e.ends) {
                periods.push((s, en));
            }
            // The CM's own phases, so a card can show when each one starts.
            let mut milestones: Vec<(String, i64)> = Vec::new();
            if let Some(s) = e.league_selection {
                milestones.push((t!("League Selection").to_string(), s));
            }
            if let Some(r) = e.round1 {
                milestones.push((t!("Round 1").to_string(), r));
            }
            if let Some(en) = e.ends {
                milestones.push((t!("Ends").to_string(), en));
            }
            let (subtype_label, subtype_icon) = classify_subtype(Cat::Cm, &full_title);
            let qualifiers = classify_qualifiers(&full_title, estimated);
            out.push(TimelineItem {
                name: format!("CM: {}", e.name),
                start,
                end,
                cat: Cat::Cm,
                article: e.article,
                detail,
                estimated,
                image,
                full_title,
                periods,
                milestones,
                subtype_label,
                subtype_icon,
                qualifiers,
                featured_umas: Vec::new(),
                featured_cards: Vec::new(),
            });
        }
    }
    for a in news {
        let Some(cat) = category(a) else { continue };
        // Ranges that ended before the announcement was posted are its text referring back to an
        // older campaign, not this event's own window; repeated ones are the same window twice.
        let mut periods: Vec<(i64, i64)> = a
            .periods
            .iter()
            .copied()
            .filter(|(_, e)| *e >= a.posted)
            .collect();
        periods.sort_unstable();
        periods.dedup();
        let (Some(start), Some(end)) = (
            periods.iter().map(|p| p.0).min().or(a.starts),
            periods.iter().map(|p| p.1).max(),
        ) else {
            continue;
        };
        if end <= window_start || start >= window_end {
            continue;
        }
        let name = match (cat, &a.conditions) {
            (Cat::Legend, Some(c)) => format!(
                "Legend Race: {}",
                c.race
                    .clone()
                    .unwrap_or_else(|| format!("{} {}m", c.track, c.distance))
            ),
            _ => clean_title(&a.title),
        };
        let detail = a
            .conditions
            .as_ref()
            .map(|c| c.text.clone())
            .unwrap_or_default();
        // A run with several windows gets a milestone per distinct start, so its bars can be read
        // apart; more than `MAX_MILESTONES` starts is truncation, not detail.
        let starts: Vec<i64> = {
            let mut s: Vec<i64> = periods.iter().map(|p| p.0).collect();
            s.dedup();
            s
        };
        let milestones: Vec<(String, i64)> = if starts.len() > 1 {
            starts
                .iter()
                .take(MAX_MILESTONES)
                .enumerate()
                .map(|(i, s)| (tf!("Part {}", i + 1), *s))
                .collect()
        } else {
            Vec::new()
        };
        let (subtype_label, subtype_icon) = classify_subtype(cat, &a.title);
        // "Coming soon" and "out now" announcements of the same thing: one card, and the one
        // carrying official artwork wins, so the teaser does not hide the banner.
        if let Some(dup) = out
            .iter_mut()
            .find(|o| same_event(o, cat, subtype_label, &name, start, end))
        {
            if dup.image.is_none() && a.image.is_some() {
                dup.image = a.image.clone();
                if dup.article.is_none() && dup.cat != Cat::Cm {
                    dup.article = Some(a.id);
                    dup.full_title = a.title.clone();
                }
            }
            // The merge keeps the widest window and the fullest schedule of the two.
            dup.start = dup.start.min(start);
            dup.end = dup.end.max(end);
            if periods.len() > dup.periods.len() {
                dup.periods = periods;
            }
            if milestones.len() > dup.milestones.len() {
                dup.milestones = milestones;
            }
            let (sub_label, sub_icon) = classify_subtype(cat, &dup.full_title);
            dup.subtype_label = sub_label;
            dup.subtype_icon = sub_icon;
            dup.qualifiers = classify_qualifiers(&dup.full_title, dup.estimated);
            continue;
        }
        let qualifiers = classify_qualifiers(&a.title, false);
        out.push(TimelineItem {
            name,
            start,
            end,
            cat,
            article: Some(a.id),
            detail,
            estimated: false,
            image: a.image.clone(),
            full_title: a.title.clone(),
            periods,
            milestones,
            subtype_label,
            subtype_icon,
            qualifiers,
            featured_umas: Vec::new(),
            featured_cards: Vec::new(),
        });
    }
    out.sort_by_key(|i| (i.start, i.end));
    out
}

/// The `days` after `now` only: the window the timeline used before it had an axis.
#[cfg(test)]
fn timeline(cms: &[&EventPreset], news: &[Announcement], now: i64, days: i64) -> Vec<TimelineItem> {
    timeline_in_window(cms, news, now, now + days * 86_400)
}

impl App {
    /// A cheap fingerprint of what Home's cache depends on.
    fn home_key(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for u in &self.roster.umas {
            (u.id, u.stars, u.potential).hash(&mut h);
        }
        for c in &self.roster.cards {
            (c.id, c.lb, c.level).hash(&mut h);
        }
        self.roster.profile.hash(&mut h);
        self.planner.files.len().hash(&mut h);
        self.live.data.as_ref().map(|d| d.checked_at).hash(&mut h);
        self.live
            .data
            .as_ref()
            .map_or(0, |d| d.announcements.len())
            .hash(&mut h);
        self.kb.umalator_presets.len().hash(&mut h);
        self.home.timeline_window_start.hash(&mut h);
        self.home.timeline_window_end.hash(&mut h);
        crate::ui_util::today().hash(&mut h);
        h.finish()
    }

    /// Throw the cache away (a plan was saved, a result logged).
    pub(crate) fn home_dirty(&mut self) {
        self.home.cache = None;
    }

    /// Home's derived data, rebuilt only when what it depends on changed.
    pub(crate) fn home_cache(&mut self) -> HomeCache {
        self.home.ensure_timeline_window(crate::live::now());
        let key = self.home_key();
        if let Some(c) = self.home.cache.as_ref().filter(|c| c.key == key) {
            return c.clone();
        }
        let c = self.build_home(key);
        self.home.cache = Some(c.clone());
        c
    }

    fn build_home(&mut self, key: u64) -> HomeCache {
        let today = crate::ui_util::today();
        let mut c = HomeCache {
            key,
            ..Default::default()
        };
        let cms: Vec<EventPreset> = self.kb.upcoming_cms(&today).into_iter().cloned().collect();
        c.cm = cms.first().cloned();
        // The meta for the next CM, and the picks for its top style.
        if let Some(cm) = c.cm.clone() {
            let ev = self.kb.pvp_meta.as_ref().and_then(|m| {
                m.events
                    .iter()
                    .find(|e| e.series == "CM" && e.number == cm.id)
                    .cloned()
            });
            if let Some(ev) = &ev {
                let ranking: Vec<String> = ev
                    .style_ranking
                    .split('>')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let top = ranking
                    .first()
                    .and_then(|s| {
                        Style::ALL
                            .into_iter()
                            .find(|st| crate::meta::style_key(*st) == s)
                    })
                    .unwrap_or(Style::Pace);
                c.meta = Some(CmMeta {
                    ranking,
                    top,
                    stats: ev.stats.clone(),
                });
            }
            let mut plan = Plan::default();
            plan.apply_cm(&self.kb, &cm);
            if let Some(m) = &c.meta {
                plan.style = m.top;
            }
            let (distance, style) = (plan.distance, plan.style);
            let saved = std::mem::replace(&mut self.planner.plan, plan);
            // Those who can run it (B or better at the distance and style) first, in the
            // planner's order (the sheet's picks, then aptitude).
            let fits = |id: &u32| {
                self.kb.umas.get(id).is_some_and(|u| {
                    crate::knowledge::grade_rank(u.aptitude.distance(distance)) >= 6
                        && crate::knowledge::grade_rank(u.aptitude.style(style)) >= 6
                })
            };
            let ranked = self.trainee_candidates();
            c.best = ranked
                .iter()
                .copied()
                .filter(fits)
                .chain(ranked.iter().copied().filter(|id| !fits(id)))
                .take(3)
                .collect();
            let meta = self.plan_card_meta();
            self.planner.plan = saved;
            self.planner.key_memo.set(None);
            let mut showcase: Vec<(u32, f32)> = meta
                .owned
                .iter()
                .filter(|(id, (w, _))| {
                    crate::meta::meta_rank(*w) == 3 && self.owned_card(**id).is_some()
                })
                .map(|(id, (w, _))| (*id, *w))
                .collect();
            showcase.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            c.showcase = showcase;
            if let (Some(ev), Some(m)) = (&ev, &c.meta)
                && let Some(st) = ev.styles.get(crate::meta::style_key(m.top))
            {
                for tier in crate::meta::TIERS {
                    let Some(deck) = st.decks.get(tier) else {
                        continue;
                    };
                    for card in deck.cards.iter().chain(deck.borrow.iter()) {
                        if let Some(id) = card.id
                            && self.owned_card(id).is_none()
                            && self.kb.cards.contains_key(&id)
                            && !c.wishlist.iter().any(|(w, _)| *w == id)
                        {
                            c.wishlist.push((id, tier));
                        }
                    }
                }
            }
        }
        // Saved plans: newest first, and the one for the next CM.
        let mut plans: Vec<(PathBuf, String, i64, Option<Plan>, String)> = Vec::new();
        for (path, title) in &self.planner.files {
            let modified = std::fs::metadata(path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let plan = text
                .split(PLAN_MARKER)
                .nth(1)
                .and_then(|t| t.split("-->").next())
                .and_then(|j| serde_json::from_str::<Plan>(j).ok());
            plans.push((path.clone(), title.clone(), modified, plan, text));
        }
        plans.sort_by(|a, b| b.2.cmp(&a.2));
        c.recent_plans = plans
            .iter()
            .take(4)
            .map(|(p, t, m, _, _)| (p.clone(), t.clone(), *m))
            .collect();
        let simulated = |text: &str| {
            text.contains("https://umalator.app/#") || text.contains("Gap, Uma 2 ahead")
        };
        if let Some(cm) = &c.cm {
            c.plan = plans.iter().find_map(|(path, title, _, plan, text)| {
                let p = plan.as_ref()?;
                let linked = self.kb.find_cm(
                    p.cm_date.as_deref()?,
                    p.umalator_course,
                    p.cm_name.as_deref(),
                )?;
                (linked.name == cm.name && linked.date == cm.date).then(|| PlanProgress {
                    path: path.clone(),
                    title: title.clone(),
                    trainee: p.trainee,
                    deck: p.deck.iter().filter(|d| d.is_some()).count()
                        + usize::from(p.friend.is_some()),
                    skills: p.skills.len(),
                    simulated: simulated(text),
                })
            });
        }
        // The newest row of each results log.
        let mut logged = 0;
        if let Some(root) = &self.root {
            for (label, file) in crate::tab_results::LOGS {
                let text = std::fs::read_to_string(root.join(file)).unwrap_or_default();
                let Some(t) = crate::data::tables(&text).into_iter().next() else {
                    continue;
                };
                let rows: Vec<&Vec<String>> = t
                    .rows
                    .iter()
                    .filter(|r| r.iter().any(|x| !x.is_empty()))
                    .collect();
                logged += rows.len();
                if let Some(r) = rows.first() {
                    let date = t
                        .headers
                        .iter()
                        .position(|h| h.starts_with("Date"))
                        .and_then(|i| r.get(i))
                        .cloned()
                        .unwrap_or_default();
                    let summary: Vec<String> = t
                        .headers
                        .iter()
                        .zip(r.iter())
                        .filter(|(h, v)| !h.starts_with("Date") && !v.is_empty())
                        .take(3)
                        .map(|(h, v)| format!("{h}: {}", crate::ui_util::truncate(v, 28)))
                        .collect();
                    c.recent_results.push((label, date, summary.join(" · ")));
                }
            }
        }
        c.recent_results.sort_by(|a, b| b.1.cmp(&a.1));
        // The window around today, past events included: the canvas draws what already ended.
        let news = self
            .live
            .data
            .as_ref()
            .map(|d| d.announcements.clone())
            .unwrap_or_default();
        let all_cms: Vec<&EventPreset> = self
            .kb
            .umalator_presets
            .iter()
            .filter(|e| e.is_cm())
            .collect();
        c.timeline = timeline_in_window(
            &all_cms,
            &news,
            self.home.timeline_window_start,
            self.home.timeline_window_end,
        );
        attach_featured_entities(&mut c.timeline, &news, &self.kb);
        // The stable.
        let released_umas = self
            .kb
            .umas
            .values()
            .filter(|u| u.release.as_str() <= today.as_str())
            .count();
        let released = |r: &str| {
            self.kb
                .cards
                .values()
                .filter(|x| x.rarity == r && x.released(&today))
                .count()
        };
        let owned =
            |r: crate::data::Rarity| self.roster.cards.iter().filter(|x| x.rarity == r).count();
        c.completion = [
            (self.roster.umas.len(), released_umas),
            (owned(crate::data::Rarity::SSR), released("SSR")),
            (owned(crate::data::Rarity::SR), released("SR")),
        ];
        use crate::knowledge::{Distance, grade_rank};
        c.aptitude = vec![vec![0; 4]; 4];
        c.aptitude_names = vec![vec![String::new(); 4]; 4];
        let mut names: Vec<Vec<Vec<String>>> = vec![vec![Vec::new(); 4]; 4];
        for u in &self.roster.umas {
            let Some(info) = self.kb.umas.get(&u.id) else {
                continue;
            };
            for (i, d) in Distance::ALL.into_iter().enumerate() {
                for (j, s) in Style::ALL.into_iter().enumerate() {
                    if grade_rank(info.aptitude.distance(d)) >= 7
                        && grade_rank(info.aptitude.style(s)) >= 7
                    {
                        c.aptitude[i][j] += 1;
                        names[i][j].push(u.name.clone());
                    }
                }
            }
        }
        for i in 0..4 {
            for j in 0..4 {
                names[i][j].sort();
                names[i][j].dedup();
                c.aptitude_names[i][j] = names[i][j].join(", ");
            }
        }
        // The trainer card.
        let cards = &self.roster.cards;
        let full_house = crate::data::CardType::ALL[..5].iter().all(|t| {
            cards
                .iter()
                .any(|x| x.card_type == *t && x.rarity == crate::data::Rarity::SSR && x.is_mlb())
        });
        let cm_plan = plans.iter().any(|(_, _, _, p, _)| {
            p.as_ref()
                .is_some_and(|p| p.purpose == Purpose::ChampionsMeeting)
        });
        let sim = plans.iter().any(|(_, _, _, _, t)| simulated(t)) || self.sim.compare.is_some();
        c.badges = vec![
            (
                "🐴",
                "Stable of 50",
                "Own 50 umas",
                self.roster.umas.len() >= 50,
            ),
            (
                "🃏",
                "Hundred cards",
                "Own 100 support cards",
                cards.len() >= 100,
            ),
            (
                "💎",
                "Full house",
                "A maxed (MLB) SSR of every stat type: Speed, Stamina, Power, Guts and Wit",
                full_house,
            ),
            (
                "✨",
                "Unlocked",
                "10 umas at Potential 5",
                self.roster.umas.iter().filter(|u| u.potential >= 5).count() >= 10,
            ),
            (
                "⭐",
                "Five stars",
                "A 5★ uma",
                self.roster.umas.iter().any(|u| u.stars >= 5),
            ),
            (
                "📋",
                "First CM plan",
                "Save a plan for a Champions Meeting",
                cm_plan,
            ),
            ("🏁", "First race", "Race a build in the simulator", sim),
            (
                "🏆",
                "On the record",
                "Log a real result on Career → Results",
                logged > 0,
            ),
        ];
        c.trainer_since = self
            .root
            .as_ref()
            .and_then(|r| std::fs::metadata(r.join(crate::data::UMAS_FILE)).ok())
            .and_then(|m| m.created().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| crate::live::utc_date(d.as_secs() as i64));
        // Tips: the sourced facts and glossary in knowledge/mechanics.md (a fact has no term);
        // uma.guide's glossary only if that file has none.
        c.tips = self
            .kb
            .tips
            .iter()
            .map(|t| (String::new(), t.text.clone(), t.source.clone()))
            .chain(
                self.kb
                    .terms
                    .iter()
                    .filter(|t| t.source != "general")
                    .map(|t| (t.term.clone(), t.meaning.clone(), t.source.clone())),
            )
            .collect();
        if c.tips.is_empty() {
            c.tips = self
                .kb
                .glossary
                .iter()
                .filter(|g| g.description.len() > 40 && g.description.len() < 420)
                .map(|g| {
                    (
                        g.term.clone(),
                        g.description.clone(),
                        "uma.guide glossary".to_string(),
                    )
                })
                .collect();
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_read_cleanly() {
        assert_eq!(
            clean_title("The story event Happy New Future! A Sentimental Sunrise is coming soon!"),
            "Happy New Future! A Sentimental Sunrise"
        );
        assert_eq!(
            clean_title(
                "New Spotlight Pretty Derby and Spotlight Support Card Scouts coming soon!"
            ),
            "Spotlight Pretty Derby and Spotlight Support Card Scouts"
        );
        assert_eq!(
            clean_title("Fall G1 Celebration Part 3 now available!"),
            "Fall G1 Celebration Part 3"
        );
        assert_eq!(
            clean_title("The Sparkly Magic Show collaboration event is here!"),
            "Sparkly Magic Show collaboration event"
        );
    }

    /// From the fixture news on 2026-10-18: the Capricorn Cup, the Legend Race and the story event,
    /// each once, soonest first; the ended Sagittarius Cup isn't there.
    #[test]
    fn the_next_three_weeks() {
        let fixture = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/news_sample.json"),
        )
        .unwrap();
        let news = crate::live::parse_news(&fixture).unwrap();
        let kb = crate::knowledge::Knowledge::load(Some(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap(),
        ));
        let live = crate::live::LiveData {
            announcements: news.clone(),
            ..Default::default()
        };
        let merged = crate::live::merge(&kb, &kb.umalator_presets, &live);
        let now = crate::live::epoch(2026, 10, 18, 9, 0);
        let cms: Vec<&EventPreset> = merged
            .iter()
            .filter(|e| e.is_cm() && e.date.as_str() >= "2026-10-18")
            .collect();
        let items = timeline(&cms, &news, now, 21);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert!(names.contains(&"CM: Capricorn Cup"), "{names:?}");
        assert!(names.contains(&"Legend Race: Arima Kinen"), "{names:?}");
        assert!(
            names.contains(&"Happy New Future! A Sentimental Sunrise"),
            "{names:?}"
        );
        assert!(
            !names.iter().any(|n| n.contains("Sagittarius")),
            "{names:?}"
        );
        assert!(items.windows(2).all(|w| w[0].start <= w[1].start));
        let cap = items
            .iter()
            .find(|i| i.name == "CM: Capricorn Cup")
            .unwrap();
        assert_eq!(
            (cap.start, cap.estimated),
            (crate::live::epoch(2026, 10, 27, 22, 0), false),
            "from league selection, announced"
        );
    }

    #[test]
    fn classifies_subtypes_qualifiers_and_featured_entities() {
        assert_eq!(
            classify_subtype(Cat::Scouts, "Spotlight Pretty Derby Scout"),
            ("Character scout", "👤")
        );
        assert_eq!(
            classify_subtype(Cat::Scouts, "Spotlight Support Card Scout"),
            ("Support scout", "🃏")
        );
        assert_eq!(
            classify_subtype(
                Cat::Scouts,
                "Spotlight Pretty Derby and Support Card Scout"
            ),
            ("Scouts (banners)", "🎴")
        );
        assert_eq!(
            classify_subtype(Cat::Event, "The story event Happy New Future"),
            ("Story event", "📖")
        );
        assert_eq!(
            classify_subtype(Cat::Campaign, "Special Mission Campaign"),
            ("Mission campaign", "🎁")
        );
        assert_eq!(
            classify_qualifiers("Guaranteed Rerun Scout", false),
            vec!["Rerun", "Guaranteed"]
        );
        assert_eq!(classify_qualifiers("Predicted banner", true), vec!["Estimated"]);

        let kb = crate::knowledge::Knowledge::load(Some(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap(),
        ));
        let some_uma = kb
            .umas
            .values()
            .find(|u| u.name.chars().count() >= 5 && !u.outfit.is_empty())
            .expect("uma fixture")
            .clone();
        let some_card = kb
            .cards
            .values()
            .find(|c| c.rarity == "SSR" && c.title.chars().count() >= 6)
            .expect("card fixture")
            .clone();
        let start = crate::live::epoch(2026, 10, 20, 22, 0);
        let end = start + 10 * 86_400;
        let news = vec![
            crate::live::parse_announcement(
                9001,
                &format!("Spotlight Pretty Derby Scout: {}", some_uma.name),
                &format!(
                    "<h2>Availability Period</h2>10:00 p.m., Oct 20–9:59 p.m., Oct 30, 2026 (UTC)<br><h2>Featured Trainee</h2>• [{}] {}",
                    some_uma.outfit, some_uma.name
                ),
                start - 86_400,
            ),
            crate::live::parse_announcement(
                9002,
                "Spotlight Support Card Scout",
                &format!(
                    "<h2>Availability Period</h2>10:00 p.m., Oct 20–9:59 p.m., Oct 30, 2026 (UTC)<br><h2>Featured Support Cards</h2>• SSR [{}] {}",
                    some_card.title, some_card.uma
                ),
                start - 86_400,
            ),
        ];
        assert!(!news[0].featured_hint.is_empty());
        assert!(!news[1].featured_hint.is_empty());
        let mut items = timeline_in_window(&[], &news, start - 86_400, end + 86_400);
        attach_featured_entities(&mut items, &news, &kb);
        let char_item = items
            .iter()
            .find(|i| i.article == Some(9001))
            .expect("char scout item");
        assert!(char_item.featured_umas.contains(&some_uma.id));
        assert!(char_item.featured_cards.is_empty());
        let card_item = items
            .iter()
            .find(|i| i.article == Some(9002))
            .expect("card scout item");
        assert!(card_item.featured_cards.contains(&some_card.id));
        assert!(card_item.featured_umas.is_empty());
    }

    #[test]
    fn timeline_status_filter_matches_boundaries() {
        assert_eq!(TimelineStatusFilter::default(), TimelineStatusFilter::All);
        let item = |start: i64, end: i64| TimelineItem {
            name: "Test".into(),
            start,
            end,
            cat: Cat::Event,
            article: None,
            detail: String::new(),
            estimated: false,
            image: None,
            full_title: "Test".into(),
            periods: Vec::new(),
            milestones: Vec::new(),
            subtype_label: "Event",
            subtype_icon: "📅",
            qualifiers: Vec::new(),
            featured_umas: Vec::new(),
            featured_cards: Vec::new(),
        };
        let ongoing = item(100, 200);
        let starts_now = item(150, 200);
        let ends_now = item(100, 150);
        let ended = item(50, 100);
        let upcoming = item(200, 300);
        let now = 150;

        for candidate in [&ongoing, &starts_now, &ends_now, &ended, &upcoming] {
            assert!(TimelineStatusFilter::All.matches(candidate, now));
        }
        assert!(TimelineStatusFilter::Live.matches(&ongoing, now));
        assert!(TimelineStatusFilter::Live.matches(&starts_now, now));
        assert!(!TimelineStatusFilter::Live.matches(&ends_now, now));
        assert!(!TimelineStatusFilter::Live.matches(&ended, now));
        assert!(!TimelineStatusFilter::Live.matches(&upcoming, now));

        assert!(!TimelineStatusFilter::Ended.matches(&ongoing, now));
        assert!(!TimelineStatusFilter::Ended.matches(&starts_now, now));
        assert!(TimelineStatusFilter::Ended.matches(&ends_now, now));
        assert!(TimelineStatusFilter::Ended.matches(&ended, now));
        assert!(!TimelineStatusFilter::Ended.matches(&upcoming, now));
    }
}
