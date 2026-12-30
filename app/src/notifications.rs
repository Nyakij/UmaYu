//! The daily Windows 11 schedule notification: at a time the user picks (05:00 by default) the
//! app posts one toast with at most a few single-line items — today's Champions Meeting phases,
//! what ends today, what starts today and what is live right now, in that order of urgency — with
//! every timestamp shown on the user's own clock and the timezone pair in the footer.
//!
//! The toast itself is dispatched on a worker thread through a fixed PowerShell script that reads
//! its payload from the environment (never interpolated into script source), with a pure Win32
//! `Shell_NotifyIconW` balloon as the fallback when WinRT toasts are unavailable.

use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use crate::knowledge::EventPreset;
use crate::live::{self, Announcement};
use crate::settings;

/// How often the scheduler looks at the clock (it never runs per frame).
const TICK: Duration = Duration::from_secs(30);

/// How long the daily run waits for a stale schedule to refresh before using the cache.
const REFRESH_WAIT: Duration = Duration::from_secs(15);

/// A schedule older than this is refreshed before the notification is built.
const STALE_SECS: i64 = 2 * 3600;

/// How many body lines one toast carries at most.
const MAX_LINES: usize = 3;

/// How many characters of an event title fit on one toast line before an ellipsis.
const MAX_NAME_CHARS: usize = 38;

/// Win32 `NOTIFYICONDATAW.szInfo` holds 255 UTF-16 code units plus its terminator.
const BALLOON_MAX_UTF16: usize = 255;

/// The default delivery time: 05:00 local, the hour the Global server's day usually resets.
pub const DEFAULT_HOUR: u32 = 5;
/// The default delivery minute.
pub const DEFAULT_MINUTE: u32 = 0;

/// Whether the daily notification is on (`notif_daily_enabled`, default on).
pub fn daily_enabled() -> bool {
    settings::get("notif_daily_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

pub fn set_daily_enabled(on: bool) {
    settings::set("notif_daily_enabled", serde_json::json!(on));
}

/// The scheduled local hour (`notif_daily_hour`, default 05).
pub fn daily_hour() -> u32 {
    settings::get("notif_daily_hour")
        .and_then(|v| v.as_u64())
        .map(|h| (h as u32).min(23))
        .unwrap_or(DEFAULT_HOUR)
}

pub fn set_daily_hour(hour: u32) {
    settings::set("notif_daily_hour", serde_json::json!(hour.min(23)));
}

/// The scheduled local minute (`notif_daily_minute`, default 00).
pub fn daily_minute() -> u32 {
    settings::get("notif_daily_minute")
        .and_then(|v| v.as_u64())
        .map(|m| (m as u32).min(59))
        .unwrap_or(DEFAULT_MINUTE)
}

pub fn set_daily_minute(minute: u32) {
    settings::set("notif_daily_minute", serde_json::json!(minute.min(59)));
}

/// The local day (`YYYY-MM-DD`) the last notification was delivered on.
fn last_sent_date() -> String {
    settings::get("notif_last_sent_date")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// "05:00": one instant on the user's own local clock.
fn local_hhmm(t: i64) -> String {
    let (_, _, _, h, mi, _) = live::local(t);
    format!("{h:02}:{mi:02}")
}

/// A single-line event title: whitespace collapsed, the internal "CM: " prefix dropped, and any
/// title beyond `MAX_NAME_CHARS` cut on a character boundary with an ellipsis.
fn short_name(name: &str) -> String {
    let trimmed = name.trim();
    let without_cm = trimmed.strip_prefix("CM: ").unwrap_or(trimmed);
    let collapsed = without_cm.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_NAME_CHARS {
        return collapsed;
    }
    let mut cut: String = collapsed.chars().take(MAX_NAME_CHARS - 1).collect();
    let trimmed_len = cut.trim_end().len();
    cut.truncate(trimmed_len);
    cut.push('…');
    cut
}

/// Today's schedule as one toast payload.
#[derive(Clone, Debug, Default)]
pub struct DailyDigest {
    pub title: String,
    /// The body lines, most useful first.
    pub lines: Vec<String>,
    /// The `Local: UTC+7 · Server UTC` footer that anchors the single local time used above.
    pub attribution: String,
}

impl DailyDigest {
    /// Builds today's digest: one line for each event that starts or ends inside
    /// `[day_start, day_end)`, has a Champions Meeting milestone today, or is running at `now` —
    /// each event shown once at its most urgent status, ordered milestone > ends > starts > live.
    pub fn build(
        day_start: i64,
        day_end: i64,
        now: i64,
        cms: &[&EventPreset],
        news: &[Announcement],
    ) -> DailyDigest {
        let items = crate::home::timeline_in_window(cms, news, day_start, day_end);
        let today = |at: i64| at >= day_start && at < day_end;
        let mut ranked: Vec<(u8, i64, String, String)> = Vec::new();
        for item in &items {
            let name = short_name(&item.name);
            let milestone = item
                .milestones
                .iter()
                .filter(|(_, at)| today(*at))
                .min_by_key(|(_, at)| *at);
            let line = if let Some((label, at)) = milestone {
                Some((0, *at, tf!("🏁 {} · {} ({})", local_hhmm(*at), name, label)))
            } else if today(item.end) {
                Some((
                    1,
                    item.end,
                    format!("⏳ {}", tf!("Ends {} · {}", local_hhmm(item.end), name)),
                ))
            } else if today(item.start) {
                Some((
                    2,
                    item.start,
                    format!("✨ {}", tf!("Starts {} · {}", local_hhmm(item.start), name)),
                ))
            } else if item.start <= now && item.end > now {
                Some((3, 0, format!("• {name}")))
            } else {
                None
            };
            if let Some((priority, at, line)) = line {
                ranked.push((priority, at, name, line));
            }
        }
        ranked.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let total = ranked.len();
        let mut lines: Vec<String> = Vec::new();
        if total > MAX_LINES {
            // Leave the last line for the overflow count so Windows 11 never clips the toast.
            lines.extend(
                ranked
                    .iter()
                    .take(MAX_LINES - 1)
                    .map(|(_, _, _, line)| line.clone()),
            );
            lines.push(tf!("+{} more in Coming up", total - (MAX_LINES - 1)));
        } else {
            lines.extend(ranked.into_iter().map(|(_, _, _, line)| line));
        }
        if lines.is_empty() {
            lines.push(tf!(
                "Nothing starts or ends today; check Coming up for what is next."
            ));
        }
        let date = live::fmt_short_calendar_date(day_start);
        DailyDigest {
            title: tf!("☀ {} · Today's schedule", date),
            lines,
            attribution: tf!(
                "Local {} · Server UTC",
                live::tz_label(live::tz_offset_mins(now))
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Windows 11 toast

/// The fixed script the toast is posted through: it reads the payload from the environment, so no
/// event title can ever reach script source.
const TOAST_SCRIPT: &str = r#"[Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType=WindowsRuntime] | Out-Null
[Windows.Data.Xml.Dom.XmlDocument, Windows.Data.Xml.Dom, ContentType=WindowsRuntime] | Out-Null
$xml = New-Object Windows.Data.Xml.Dom.XmlDocument
$xml.LoadXml($env:UMAYU_TOAST_XML)
$toast = New-Object Windows.UI.Notifications.ToastNotification $xml
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($env:UMAYU_TOAST_AUMID).Show($toast)
"#;

/// Escapes text for the toast's XML payload.
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // XML has no control characters; a newline is just not allowed inside <text> either.
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
    out
}

/// The `ToastGeneric` payload: app logo, a bold single-line title, one single-line text per
/// schedule entry and the compact server/local attribution footer.
fn toast_xml(icon: Option<&str>, digest: &DailyDigest) -> String {
    let mut xml = String::with_capacity(512);
    xml.push_str(r#"<toast activationType="foreground"><visual><binding template="ToastGeneric">"#);
    if let Some(icon) = icon {
        xml.push_str(&format!(
            r#"<image placement="appLogoOverride" hint-crop="circle" src="{}"/>"#,
            xml_escape(icon)
        ));
    }
    xml.push_str(&format!(
        r#"<text hint-maxLines="1">{}</text>"#,
        xml_escape(&digest.title)
    ));
    for line in &digest.lines {
        xml.push_str(&format!(
            r#"<text hint-maxLines="1">{}</text>"#,
            xml_escape(line)
        ));
    }
    xml.push_str(&format!(
        r#"<text placement="attribution">{}</text>"#,
        xml_escape(&digest.attribution)
    ));
    xml.push_str("</binding></visual></toast>");
    xml
}

/// The app icon, exported once to `%APPDATA%\UmaYu\cache` so the toast and its AUMID can point at
/// a real file.
pub fn toast_icon_path() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("APPDATA")?);
    let dir = base.join("UmaYu").join("cache");
    let path = dir.join("umayu_toast_icon.png");
    if path.is_file() {
        return Some(path);
    }
    let img = image::load_from_memory_with_format(
        include_bytes!("../assets/umas/100101.webp"),
        image::ImageFormat::WebP,
    )
    .ok()?
    .into_rgba8();
    std::fs::create_dir_all(&dir).ok()?;
    img.save(&path).ok()?;
    Some(path)
}

/// Registers this process as `UmaYu.Desktop` so Windows attributes the toast to UmaYu and puts its
/// icon on it. Cheap enough to call on every start; the registry writes are idempotent.
pub fn register_identity() {
    let icon = toast_icon_path()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let _ = crate::win32::register_toast_aumid("UmaYu", &icon);
    crate::win32::set_process_app_id();
}

/// Posts one toast through PowerShell's WinRT projection.
fn powershell_toast(xml: &str) -> Result<(), String> {
    let mut cmd = std::process::Command::new("powershell.exe");
    crate::ai_security::strip_sensitive_env(&mut cmd);
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-Command",
        "-",
    ]);
    cmd.env("UMAYU_TOAST_AUMID", crate::win32::TOAST_APP_ID);
    cmd.env("UMAYU_TOAST_XML", xml);
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    crate::ask::hidden(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("couldn't start powershell.exe: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(TOAST_SCRIPT.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("powershell.exe failed: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "the toast could not be shown".to_string()
        } else {
            err
        });
    }
    Ok(())
}

/// The Win32 balloon fallback body: up to two lines joined with a newline, capped so it fits the
/// fixed `szInfo` field.
fn balloon_body(digest: &DailyDigest) -> String {
    let joined = digest
        .lines
        .iter()
        .take(2)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    cap_utf16(&joined, BALLOON_MAX_UTF16)
}

/// Cuts `text` to at most `max_units` UTF-16 code units on a character boundary.
fn cap_utf16(text: &str, max_units: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut units = 0;
    for ch in text.chars() {
        let len = ch.len_utf16();
        if units + len > max_units {
            break;
        }
        out.push(ch);
        units += len;
    }
    out
}

/// Shows one notification, WinRT first and the Win32 balloon when that path is blocked. Runs on a
/// worker thread; the message is what the Settings page reports back.
fn deliver(digest: &DailyDigest) -> Result<String, String> {
    let icon = toast_icon_path();
    let xml = toast_xml(
        icon.as_ref().map(|p| p.display().to_string()).as_deref(),
        digest,
    );
    match powershell_toast(&xml) {
        Ok(()) => Ok(t!("Delivered to the Windows notification centre.").to_string()),
        Err(err) => {
            // Never fail silently: the balloon carries the title and up to two body lines.
            let body = balloon_body(digest);
            crate::win32::balloon_notice(&digest.title, &body)
                .map(|()| tf!("Delivered as a balloon notification ({})", err))
                .map_err(|fallback| {
                    tf!(
                        "Couldn't show the notification: {} (the balloon failed too: {})",
                        err,
                        fallback
                    )
                })
        }
    }
}

/// Dispatches a digest on a worker thread; the receiver gets the outcome once.
fn spawn_delivery(
    digest: DailyDigest,
    ctx: Option<eframe::egui::Context>,
) -> Receiver<Result<String, String>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let result = deliver(&digest);
        let _ = tx.send(result);
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    });
    rx
}

// ---------------------------------------------------------------------------
// The scheduler the app owns

/// The daily-notification state: what the last run said, and what is in flight.
#[derive(Default)]
pub struct NotificationState {
    /// When the scheduler last looked at the clock.
    checked: Option<Instant>,
    /// A toast being delivered on a worker thread.
    sending: Option<Receiver<Result<String, String>>>,
    /// The local day whose toast is in flight or already dispatched this session, so a slow
    /// delivery cannot be queued twice.
    sent_day: String,
    /// Set from the moment the daily run starts waiting for a schedule refresh.
    wait_since: Option<Instant>,
    /// The last delivery outcome, for the Settings badge.
    pub last_result: Option<Result<String, String>>,
    /// Today's digest, rebuilt every tick so Settings can preview exactly what a toast says.
    pub preview: Option<DailyDigest>,
}

impl NotificationState {
    /// Whether a toast is being delivered right now (the Settings badge shows a spinner).
    pub fn delivering(&self) -> bool {
        self.sending.is_some()
    }
}

impl crate::App {
    /// Today's digest in the user's living timezone.
    pub(crate) fn daily_digest(&self) -> DailyDigest {
        let now = live::now();
        let day = crate::home::local_day_start(now);
        let cms: Vec<&EventPreset> = self
            .kb
            .umalator_presets
            .iter()
            .filter(|e| e.is_cm())
            .collect();
        let news: &[Announcement] = self
            .live
            .data
            .as_ref()
            .map(|d| d.announcements.as_slice())
            .unwrap_or(&[]);
        DailyDigest::build(day, day + 86_400, now, &cms, news)
    }

    /// Sends today's digest right now (the Settings "🔔 Send test notification" button).
    pub(crate) fn send_test_notification(&mut self, ctx: &eframe::egui::Context) {
        if self.notifications.sending.is_some() {
            return;
        }
        let digest = self.daily_digest();
        self.notifications.last_result = None;
        self.notifications.sending = Some(spawn_delivery(digest, Some(ctx.clone())));
    }

    /// The daily scheduler: one look every 30 seconds, wherever the window is on screen.
    pub(crate) fn notifications_poll(&mut self, ctx: &eframe::egui::Context) {
        ctx.request_repaint_after(TICK);
        if let Some(rx) = &self.notifications.sending
            && let Ok(result) = rx.try_recv()
        {
            self.notifications.sending = None;
            if result.is_ok() && !self.notifications.sent_day.is_empty() {
                settings::set(
                    "notif_last_sent_date",
                    serde_json::json!(self.notifications.sent_day.clone()),
                );
            }
            self.notifications.last_result = Some(result);
        }
        if self
            .notifications
            .checked
            .is_some_and(|t| t.elapsed() < TICK)
        {
            return;
        }
        self.notifications.checked = Some(Instant::now());
        // Tests and the screenshot pipeline never touch the OS notification centre.
        if cfg!(test) || std::env::var_os("UMALORD_SCREENSHOT").is_some() {
            return;
        }
        self.notifications.preview = Some(self.daily_digest());
        if !daily_enabled() || self.notifications.sending.is_some() {
            return;
        }
        let now = live::now();
        let (y, m, d, hour, minute, _) = crate::time_sync::user_local(now);
        let today = format!("{y:04}-{m:02}-{d:02}");
        if hour * 60 + minute < daily_hour() * 60 + daily_minute() {
            return;
        }
        if last_sent_date() == today || self.notifications.sent_day == today {
            return;
        }
        // A schedule older than two hours is refreshed first, so the digest lists today's events.
        let stale = self
            .live
            .data
            .as_ref()
            .is_none_or(|live| now - live.checked_at > STALE_SECS);
        if stale && self.live.rx.is_none() && live::enabled() {
            self.refresh_live(false);
            self.notifications.wait_since = Some(Instant::now());
            return;
        }
        if self.live.rx.is_some() {
            let waited = self
                .notifications
                .wait_since
                .map_or(Duration::ZERO, |t| t.elapsed());
            if waited < REFRESH_WAIT {
                self.notifications.wait_since.get_or_insert(Instant::now());
                return;
            }
        }
        self.notifications.wait_since = None;
        self.notifications.sent_day = today;
        self.notifications.last_result = None;
        self.notifications.sending = Some(spawn_delivery(self.daily_digest(), Some(ctx.clone())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn announcement(id: u32, title: &str, start: i64, end: i64) -> Announcement {
        Announcement {
            id,
            title: title.into(),
            posted: start - 86_400,
            kind: live::Kind::Other,
            starts: Some(start),
            ends: Some(end),
            periods: vec![(start, end)],
            ..Default::default()
        }
    }

    fn cm_preset(day: i64) -> EventPreset {
        EventPreset {
            id: 21,
            event: "Champions Meeting".into(),
            name: "Capricorn Cup".into(),
            date: "2026-12-08".into(),
            course_name: "Nakayama Turf 2500m".into(),
            conditions: "Good".into(),
            league_selection: Some(day - 86_400),
            round1: Some(day + 5 * 3600),
            ends: Some(day + 10 * 86_400),
            announced: true,
            ..Default::default()
        }
    }

    #[test]
    fn xml_escapes_markup_and_drops_controls() {
        let out = xml_escape("Capricorn <Cup> & \"more\"\n");
        assert_eq!(out, "Capricorn &lt;Cup&gt; &amp; &quot;more&quot;");
    }

    #[test]
    fn digest_lists_events_of_the_day() {
        let day = live::epoch(2026, 12, 7, 0, 0);
        // An hour before the event opens, so only "starts today" applies.
        let now = day + 3600;
        let news = vec![announcement(
            1,
            "The event Happy New Future! is here!",
            day + 5 * 3600,
            day + 20 * 86_400,
        )];
        let digest = DailyDigest::build(day, day + 86_400, now, &[], &news);
        assert_eq!(digest.lines.len(), 1);
        assert!(digest.lines[0].starts_with("✨"));
        assert!(digest.lines[0].contains("Happy New Future"));
    }

    #[test]
    fn empty_day_still_says_so() {
        let day = live::epoch(2026, 12, 7, 0, 0);
        let digest = DailyDigest::build(day, day + 86_400, day + 3600, &[], &[]);
        assert_eq!(digest.lines.len(), 1);
    }

    #[test]
    fn one_event_gets_one_highest_priority_line() {
        let day = live::epoch(2026, 12, 7, 0, 0);
        let now = day + 6 * 3600;
        // Live right now and also started today: starts-today wins over live-now.
        let starting = vec![announcement(
            1,
            "The event Alpha is here!",
            day + 5 * 3600,
            day + 20 * 86_400,
        )];
        let digest = DailyDigest::build(day, day + 86_400, now, &[], &starting);
        assert_eq!(digest.lines.len(), 1);
        assert!(digest.lines[0].starts_with("✨"), "{:?}", digest.lines);
        // Live right now and also ending today: ends-today wins over live-now.
        let ending = vec![announcement(
            1,
            "The event Beta is here!",
            day - 86_400,
            day + 20 * 3600,
        )];
        let digest = DailyDigest::build(day, day + 86_400, now, &[], &ending);
        assert_eq!(digest.lines.len(), 1);
        assert!(digest.lines[0].starts_with("⏳"), "{:?}", digest.lines);
    }

    #[test]
    fn urgency_orders_milestones_then_ends_then_starts_then_live() {
        let day = live::epoch(2026, 12, 7, 0, 0);
        let now = day + 6 * 3600;
        let cm = cm_preset(day);
        let news = vec![
            announcement(1, "The event Beta is here!", day - 86_400, day + 20 * 3600),
            announcement(
                2,
                "The event Gamma is here!",
                day - 20 * 86_400,
                day + 20 * 86_400,
            ),
        ];
        let cms: Vec<&EventPreset> = vec![&cm];
        let digest = DailyDigest::build(day, day + 86_400, now, &cms, &news);
        assert_eq!(digest.lines.len(), 3, "{:?}", digest.lines);
        assert!(digest.lines[0].starts_with("🏁"), "{:?}", digest.lines);
        assert!(
            digest.lines[0].contains("Capricorn Cup (Round 1)"),
            "{:?}",
            digest.lines
        );
        assert!(digest.lines[1].starts_with("⏳"), "{:?}", digest.lines);
        assert!(digest.lines[1].contains("Beta"), "{:?}", digest.lines);
        assert!(digest.lines[2].starts_with("•"), "{:?}", digest.lines);
        assert!(digest.lines[2].contains("Gamma"), "{:?}", digest.lines);
    }

    #[test]
    fn toast_keeps_two_lines_and_an_overflow_count() {
        let day = live::epoch(2026, 12, 7, 0, 0);
        let now = day + 2 * 3600;
        let news: Vec<Announcement> = (0..5)
            .map(|i| {
                announcement(
                    i + 1,
                    &format!("The event Item{i} is here!"),
                    day - 86_400,
                    day + (3 + i as i64) * 3600,
                )
            })
            .collect();
        let digest = DailyDigest::build(day, day + 86_400, now, &[], &news);
        assert_eq!(digest.lines.len(), MAX_LINES, "{:?}", digest.lines);
        assert!(digest.lines[..2].iter().all(|l| l.starts_with("⏳")));
        assert!(
            digest.lines[2].starts_with("+3 more in Coming up"),
            "{:?}",
            digest.lines
        );
    }

    #[test]
    fn long_titles_are_shortened_to_one_line() {
        let long = "A Very Long Official Announcement Title That Would Otherwise Wrap Across Several Toast Lines Today";
        let short = short_name(&format!("CM: {long}"));
        assert!(short.chars().count() <= MAX_NAME_CHARS);
        assert!(short.ends_with('…'));
        assert!(!short.contains('\n'));
        assert_eq!(short_name("  CM:  Capricorn   Cup "), "Capricorn Cup");
    }

    #[test]
    fn toast_xml_keeps_every_line_to_one_line() {
        let digest = DailyDigest {
            title: "☀ Dec 7, 2026 · Today's schedule".into(),
            lines: vec!["• Alpha".into(), "• Beta".into()],
            attribution: "Local UTC+7 · Server UTC".into(),
        };
        let xml = toast_xml(None, &digest);
        assert!(!xml.contains("duration=\"long\""));
        assert_eq!(
            xml.matches(r#"hint-maxLines="1""#).count(),
            1 + digest.lines.len()
        );
    }

    #[test]
    fn balloon_body_has_two_lines_and_fits_the_win32_field() {
        let digest = DailyDigest {
            title: "t".into(),
            lines: vec!["one".into(), "two".into(), "three".into()],
            attribution: String::new(),
        };
        assert_eq!(balloon_body(&digest), "one\ntwo");
        let long = DailyDigest {
            lines: vec!["A".repeat(400)],
            ..digest
        };
        let body = balloon_body(&long);
        assert!(body.encode_utf16().count() <= BALLOON_MAX_UTF16);
    }
}
