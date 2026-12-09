//! The daily Windows 11 schedule notification: at a time the user picks (05:00 by default) the
//! app posts one toast with what starts today, what ends today, today's Champions Meeting phases
//! and what is live right now — every timestamp shown in the user's living timezone **and** in the
//! Global server's `UTC`, so the two can be compared at a glance.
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

/// How many schedule lines one toast carries before it is truncated.
const MAX_LINES: usize = 4;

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

/// "05:00": one instant as hours and minutes.
fn hhmm(t: i64) -> String {
    let secs = t.rem_euclid(86_400);
    format!("{:02}:{:02}", secs / 3600, (secs / 60) % 60)
}

/// "05:00 (22:00 UTC)": a timestamp in the living timezone with the Global server's time beside it.
fn stamp_both(t: i64) -> String {
    let (_, _, _, h, mi, _) = live::local(t);
    format!("{h:02}:{mi:02} ({} UTC)", hhmm(t))
}

/// Today's schedule as one toast payload.
#[derive(Clone, Debug, Default)]
pub struct DailyDigest {
    pub title: String,
    /// The body lines, most useful first.
    pub lines: Vec<String>,
    /// The `Server: UTC · Local: UTC+7` footer that keeps both clocks visible.
    pub attribution: String,
}

impl DailyDigest {
    /// Builds today's digest: events starting or ending inside `[day_start, day_end)`, Champions
    /// Meeting phases falling in that day, and everything running at `now`.
    pub fn build(
        day_start: i64,
        day_end: i64,
        now: i64,
        cms: &[&EventPreset],
        news: &[Announcement],
    ) -> DailyDigest {
        let items = crate::home::timeline_in_window(cms, news, day_start, day_end);
        let today = |at: i64| at >= day_start && at < day_end;
        let mut live_now: Vec<String> = Vec::new();
        let mut starting: Vec<String> = Vec::new();
        let mut ending: Vec<String> = Vec::new();
        let mut phases: Vec<String> = Vec::new();
        for item in &items {
            if item.start <= now && item.end > now {
                live_now.push(tf!("Live now · until {} · {}", stamp_both(item.end), item.name));
            }
            if today(item.start) {
                starting.push(tf!("Starts {} · {}", stamp_both(item.start), item.name));
            }
            if today(item.end) {
                ending.push(tf!("Ends {} · {}", stamp_both(item.end), item.name));
            }
            for (label, at) in &item.milestones {
                if today(*at) {
                    phases.push(tf!("{} {} · {}", label, stamp_both(*at), item.name));
                }
            }
        }
        for list in [&mut live_now, &mut starting, &mut ending, &mut phases] {
            list.sort();
            list.dedup();
        }
        let mut lines: Vec<String> = Vec::new();
        lines.extend(live_now);
        lines.extend(starting);
        lines.extend(ending);
        lines.extend(phases);
        let mut hidden = 0;
        if lines.len() > MAX_LINES {
            hidden = lines.len() - MAX_LINES;
            lines.truncate(MAX_LINES);
        }
        if hidden > 0 {
            lines.push(tf!("… and {} more today", hidden));
        }
        if lines.is_empty() {
            lines.push(t!(
                "Nothing starts or ends today; check Coming up for what is next."
            )
            .to_string());
        }
        let date = live::fmt_short_calendar_date(day_start);
        DailyDigest {
            title: tf!("☀ Today's schedule · {}", date),
            lines,
            attribution: tf!(
                "Server: UTC · Local: {}",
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

/// The `ToastGeneric` payload: app logo, a bold title, one line per schedule entry and the
/// server/local attribution footer.
fn toast_xml(icon: Option<&str>, digest: &DailyDigest) -> String {
    let mut xml = String::with_capacity(512);
    xml.push_str(r#"<toast activationType="foreground" duration="long"><visual><binding template="ToastGeneric">"#);
    if let Some(icon) = icon {
        xml.push_str(&format!(
            r#"<image placement="appLogoOverride" hint-crop="circle" src="{}"/>"#,
            xml_escape(icon)
        ));
    }
    xml.push_str(&format!("<text>{}</text>", xml_escape(&digest.title)));
    for line in &digest.lines {
        xml.push_str(&format!("<text>{}</text>", xml_escape(line)));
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

/// Shows one notification, WinRT first and the Win32 balloon when that path is blocked. Runs on a
/// worker thread; the message is what the Settings page reports back.
fn deliver(digest: &DailyDigest) -> Result<String, String> {
    let icon = toast_icon_path();
    let xml = toast_xml(icon.as_ref().map(|p| p.display().to_string()).as_deref(), digest);
    match powershell_toast(&xml) {
        Ok(()) => Ok(t!("Delivered to the Windows notification centre.").to_string()),
        Err(err) => {
            // Never fail silently: the balloon always gets the title and the first line.
            let body = digest.lines.first().cloned().unwrap_or_default();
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
fn spawn_delivery(digest: DailyDigest, ctx: Option<eframe::egui::Context>) -> Receiver<Result<String, String>> {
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
            if result.is_ok() {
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
        let news = vec![Announcement {
            id: 1,
            title: "The event Happy New Future! is here!".into(),
            posted: day - 86_400,
            kind: live::Kind::Other,
            starts: Some(day + 5 * 3600),
            ends: Some(day + 20 * 86_400),
            periods: vec![(day + 5 * 3600, day + 20 * 86_400)],
            ..Default::default()
        }];
        let digest = DailyDigest::build(day, day + 86_400, now, &[], &news);
        assert_eq!(digest.lines.len(), 1);
        assert!(digest.lines[0].contains("Happy New Future"));
    }

    #[test]
    fn empty_day_still_says_so() {
        let day = live::epoch(2026, 12, 7, 0, 0);
        let digest = DailyDigest::build(day, day + 86_400, day + 3600, &[], &[]);
        assert_eq!(digest.lines.len(), 1);
    }
}
