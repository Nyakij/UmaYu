//! Accurate UTC time and the user's living timezone, resolved independently of this PC's own
//! clock and timezone settings.
//!
//! * **UTC** comes from a minimal RFC 4330 SNTPv4 query over `std::net::UdpSocket`, anchored to
//!   the monotonic clock so every later read is a couple of atomics and stays right even when the
//!   PC clock is moved. When UDP port 123 is blocked the `Date` header of an HTTPS response is the
//!   fallback, and `SystemTime::now()` the last resort.
//! * **The living timezone** follows `tz_mode` in settings.json: `auto` (a cached public-IP lookup
//!   with a 24 hour TTL), `manual` (a fixed UTC offset) or `system` (the Windows zone, DST
//!   included).
//!
//! Nothing here blocks the UI thread: both lookups run on worker threads and [`TimeSyncState::poll`]
//! folds their results in. `live::now()` and `live::local()` read the resolved values, so Home,
//! `Coming up` and the daily notification all agree on the time and the day.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// Time servers tried in order until one answers.
const SNTP_SERVERS: [&str; 3] = [
    "time.cloudflare.com:123",
    "time.google.com:123",
    "pool.ntp.org:123",
];

/// How long one SNTP query waits for its answer.
const SNTP_TIMEOUT: Duration = Duration::from_millis(2500);

/// Seconds between the NTP epoch (1900-01-01) and the Unix epoch (1970-01-01).
const NTP_UNIX_DELTA: i64 = 2_208_988_800;

/// The page whose `Date:` header stands in for SNTP when UDP 123 is blocked.
const DATE_HEADER_URL: &str = "https://umamusume.com/";

/// Public-IP timezone services, tried in order. Each must answer with both the zone and its UTC
/// offset: an offset alone loses the zone name, and a zone name alone cannot be converted without
/// a timezone database.
const TZ_LOOKUPS: [&str; 2] = ["https://ipwho.is/", "https://worldtimeapi.org/api/ip"];

/// How often the clock is re-synchronised while the app runs.
const RESYNC_EVERY_SECS: i64 = 6 * 3600;

/// A gap between the anchored clock and the PC clock larger than this (a sleep/wake, or the clock
/// being set by hand) triggers an immediate re-sync.
const RESYNC_DRIFT_SECS: i64 = 120;

/// How long a failed sync waits before another automatic attempt.
const RETRY_AFTER_SECS: i64 = 300;

/// A cached public-IP timezone result is reused for this long.
const TZ_CACHE_TTL_SECS: i64 = 24 * 3600;

/// How often the applied UTC offset is recomputed from the resolved mode: a DST change moves a
/// system zone's offset, and a fresh auto lookup may land on another value.
const TZ_REFRESH_SECS: i64 = 60;

/// Where the current UTC reading came from.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TimeSource {
    /// Nothing synced yet: the PC's own clock.
    #[default]
    SystemClock,
    /// A time server answered an SNTP query.
    Sntp,
    /// The `Date` header of an HTTPS response.
    HttpDate,
}

impl TimeSource {
    fn key(self) -> u8 {
        match self {
            TimeSource::SystemClock => 0,
            TimeSource::Sntp => 1,
            TimeSource::HttpDate => 2,
        }
    }

    fn from_key(key: u8) -> TimeSource {
        match key {
            1 => TimeSource::Sntp,
            2 => TimeSource::HttpDate,
            _ => TimeSource::SystemClock,
        }
    }

    /// The short technical name the Settings badge shows.
    pub fn label(self) -> &'static str {
        match self {
            TimeSource::SystemClock => "PC clock",
            TimeSource::Sntp => "NTP",
            TimeSource::HttpDate => "HTTP date",
        }
    }
}

/// How the user's living timezone is decided (`tz_mode` in settings.json).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum TzMode {
    /// Cached public-IP lookup (default).
    #[default]
    Auto,
    /// A fixed UTC offset the user picked.
    Manual,
    /// The Windows timezone, DST included.
    System,
}

impl TzMode {
    pub const ALL: [TzMode; 3] = [TzMode::Auto, TzMode::Manual, TzMode::System];

    /// The name saved in settings.json.
    pub fn key(self) -> &'static str {
        match self {
            TzMode::Auto => "auto",
            TzMode::Manual => "manual",
            TzMode::System => "system",
        }
    }

    pub fn from_key(key: &str) -> Option<TzMode> {
        TzMode::ALL
            .into_iter()
            .find(|m| m.key() == key.trim().to_ascii_lowercase())
    }
}

/// The timezone mode saved in settings.json.
pub fn tz_mode() -> TzMode {
    crate::settings::get("tz_mode")
        .and_then(|v| v.as_str().and_then(TzMode::from_key))
        .unwrap_or_default()
}

/// Saves the timezone mode and applies it to every clock on the next frame.
pub fn set_tz_mode(mode: TzMode) {
    crate::settings::set("tz_mode", serde_json::json!(mode.key()));
    TZ_COMPUTED_AT.store(0, Ordering::Relaxed);
}

/// The manual UTC offset the user picked, in minutes.
pub fn manual_offset_mins() -> i32 {
    crate::settings::get("tz_manual_offset_mins")
        .and_then(|v| v.as_i64())
        .map(|m| m.clamp(MIN_OFFSET_MINS as i64, MAX_OFFSET_MINS as i64) as i32)
        .unwrap_or(DEFAULT_OFFSET_MINS)
}

/// Saves a manual offset; the clamp keeps it inside the real world's range.
pub fn set_manual_offset_mins(mins: i32) {
    let mins = mins.clamp(MIN_OFFSET_MINS, MAX_OFFSET_MINS);
    crate::settings::set("tz_manual_offset_mins", serde_json::json!(mins));
    TZ_COMPUTED_AT.store(0, Ordering::Relaxed);
}

/// Forces the applied offset to be recomputed on the next read (after a manual change).
pub fn invalidate_offset() {
    TZ_COMPUTED_AT.store(0, Ordering::Relaxed);
}

/// The westernmost and easternmost real UTC offsets, in minutes.
const MIN_OFFSET_MINS: i32 = -12 * 60;
const MAX_OFFSET_MINS: i32 = 14 * 60;
/// Fallback for a missing `tz_manual_offset_mins`: UTC+7, the Global server's busiest community.
const DEFAULT_OFFSET_MINS: i32 = 7 * 60;

// ---------------------------------------------------------------------------
// The anchored clock

/// Start of the monotonic reference every reading is measured from.
fn mono_start() -> &'static Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now)
}

/// Milliseconds on the monotonic clock; immune to the wall clock being changed.
fn mono_millis() -> i64 {
    mono_start().elapsed().as_millis() as i64
}

/// The PC's own clock, in seconds since 1970.
pub fn system_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The PC's own clock, in milliseconds since 1970.
fn system_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The last synced UTC instant, in milliseconds; 0 until the first sync lands.
static ANCHOR_UTC_MS: AtomicI64 = AtomicI64::new(0);
/// The monotonic reading that instant was recorded at.
static ANCHOR_MONO_MS: AtomicI64 = AtomicI64::new(-1);
/// [`TimeSource`] of the last sync, as a `u8`.
static CLOCK_SOURCE: AtomicU8 = AtomicU8::new(0);
/// How far the PC clock was off at the last sync, in seconds.
static DRIFT_SECS: AtomicI64 = AtomicI64::new(0);
/// UTC second of the last successful sync.
static SYNCED_AT: AtomicI64 = AtomicI64::new(0);
/// The applied UTC offset in minutes, `i32::MIN` until it is first computed.
static TZ_OFFSET: AtomicI32 = AtomicI32::new(i32::MIN);
/// When the applied offset was last recomputed.
static TZ_COMPUTED_AT: AtomicI64 = AtomicI64::new(0);

/// True UTC time: the synced instant plus the monotonic time elapsed since it.
pub fn accurate_now() -> i64 {
    let anchor = ANCHOR_UTC_MS.load(Ordering::Relaxed);
    if anchor == 0 {
        return system_now();
    }
    let base = ANCHOR_MONO_MS.load(Ordering::Relaxed);
    if base < 0 {
        return anchor.div_euclid(1000);
    }
    (anchor + (mono_millis() - base)).div_euclid(1000)
}

/// Records a freshly resolved UTC instant and makes it the clock everything reads.
fn note_sync(utc_ms: i64, source: TimeSource) {
    ANCHOR_UTC_MS.store(utc_ms, Ordering::Relaxed);
    ANCHOR_MONO_MS.store(mono_millis(), Ordering::Relaxed);
    CLOCK_SOURCE.store(source.key(), Ordering::Relaxed);
    DRIFT_SECS.store(
        (utc_ms - system_now() * 1000).div_euclid(1000),
        Ordering::Relaxed,
    );
    SYNCED_AT.store(utc_ms.div_euclid(1000), Ordering::Relaxed);
}

/// Where the current reading came from.
pub fn active_source() -> TimeSource {
    TimeSource::from_key(CLOCK_SOURCE.load(Ordering::Relaxed))
}

/// How far the PC clock was off at the last sync, in seconds (positive = PC clock slow).
pub fn drift_secs() -> i64 {
    DRIFT_SECS.load(Ordering::Relaxed)
}

/// UTC second of the last successful sync; 0 when the PC clock is all there is.
pub fn synced_at() -> i64 {
    SYNCED_AT.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// SNTP / HTTP Date

/// One SNTPv4 query: returns the true UTC instant in milliseconds.
fn sntp_query(server: &str) -> Result<i64, String> {
    use std::net::UdpSocket;

    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    socket.set_read_timeout(Some(SNTP_TIMEOUT)).ok();
    socket.set_write_timeout(Some(SNTP_TIMEOUT)).ok();
    // LI 0, version 3, mode 3 (client); every other field zero.
    let mut request = [0u8; 48];
    request[0] = 0x1B;
    let t1 = system_now_ms();
    let t1_mono = mono_millis();
    socket
        .send_to(&request, server)
        .map_err(|e| format!("{server}: {e}"))?;
    let mut reply = [0u8; 48];
    let (len, _) = socket
        .recv_from(&mut reply)
        .map_err(|e| format!("{server}: {e}"))?;
    // The PC's clock at receipt, measured from t1 on the monotonic clock so a clock change mid
    // query cannot poison the offset.
    let t4 = t1 + (mono_millis() - t1_mono);
    if len < 48 {
        return Err(format!("{server}: short reply"));
    }
    // Mode 4 = server, stratum 0 = kiss-o'-death (never trust it).
    if reply[0] & 0x7 != 4 || reply[1] == 0 {
        return Err(format!("{server}: not a time reply"));
    }
    let receive_ts = ntp_millis(&reply[32..40])?;
    let transmit_ts = ntp_millis(&reply[40..48])?;
    // RFC 4330 offset: ((t2 - t1) + (t3 - t4)) / 2.
    let offset = ((receive_ts - t1) + (transmit_ts - t4)) / 2;
    Ok(t4 + offset)
}

/// A 64-bit NTP timestamp (seconds since 1900 and a 32-bit fraction) as Unix milliseconds.
fn ntp_millis(bytes: &[u8]) -> Result<i64, String> {
    if bytes.len() < 8 {
        return Err("short NTP timestamp".into());
    }
    let secs = i64::from(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    let frac = u64::from(u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]));
    if secs == 0 {
        return Err("empty NTP timestamp".into());
    }
    let ms = secs.saturating_sub(NTP_UNIX_DELTA) * 1000 + ((frac * 1000) >> 32) as i64;
    Ok(ms)
}

/// The `Date:` header of an HTTPS response, as Unix seconds; the fallback when UDP 123 is blocked.
fn http_date_now() -> Result<i64, String> {
    let body = curl("HEAD", DATE_HEADER_URL, "6")?;
    body.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("date")
                .then(|| parse_http_date(value.trim()))
                .flatten()
        })
        .ok_or_else(|| "no Date header".to_string())
}

/// RFC 7231 IMF-fixdate ("Sun, 06 Nov 1994 08:49:37 GMT") as Unix seconds.
fn parse_http_date(value: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let rest = value.split_once(", ").map_or_else(|| value, |(_, r)| r);
    let mut parts = rest.split_whitespace();
    let day: u32 = parts.next()?.parse().ok()?;
    let month_key = parts.next()?.to_ascii_lowercase();
    let month = MONTHS.iter().position(|m| *m == month_key)? as u32 + 1;
    let year: i64 = parts.next()?.parse().ok()?;
    let mut clock = parts.next()?.split(':');
    let hour: u32 = clock.next()?.parse().ok()?;
    let minute: u32 = clock.next()?.parse().ok()?;
    let second: u32 = clock.next()?.parse().ok()?;
    Some(
        crate::live::days_from_civil(year, month, day) * 86_400
            + i64::from(hour) * 3600
            + i64::from(minute) * 60
            + i64::from(second),
    )
}

/// One HTTPS request through `curl.exe`, hidden (the app ships no HTTP client of its own).
fn curl(method: &str, url: &str, timeout: &str) -> Result<String, String> {
    let mut cmd = std::process::Command::new("curl.exe");
    if method == "HEAD" {
        cmd.args(["-sSI"]);
    } else {
        cmd.args(["-sSL"]);
    }
    cmd.args([
        "--proto",
        "=https",
        "--tlsv1.2",
        "--max-time",
        timeout,
        "-A",
        &format!("UmaYu/{}", env!("CARGO_PKG_VERSION")),
        url,
    ]);
    let out = crate::ask::hidden(&mut cmd)
        .output()
        .map_err(|e| format!("couldn't run curl.exe: {e}"))?;
    if !out.status.success() {
        return Err("request failed".into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

// ---------------------------------------------------------------------------
// The living timezone

/// A resolved public-IP timezone.
struct TzReport {
    iana: String,
    offset_mins: i32,
}

/// The IANA zone name of the cached auto lookup ("" when there is none).
pub fn cached_iana() -> String {
    crate::settings::get("tz_cached_iana")
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn cached_offset_mins() -> i32 {
    crate::settings::get("tz_cached_offset_mins")
        .and_then(|v| v.as_i64())
        .unwrap_or(0) as i32
}

fn cached_at() -> i64 {
    crate::settings::get("tz_cached_at")
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
}

/// Whether the cached public-IP result is still fresh enough to use.
fn cache_is_fresh(now: i64) -> bool {
    let at = cached_at();
    at > 0 && now - at < TZ_CACHE_TTL_SECS
}

/// The UTC offset every clock in the app is drawn with, in minutes east of UTC.
pub fn user_tz_offset_mins() -> i32 {
    maybe_refresh_offset();
    TZ_OFFSET.load(Ordering::Relaxed)
}

/// Recomputes the applied offset at most once every [`TZ_REFRESH_SECS`].
fn maybe_refresh_offset() {
    let now = accurate_now();
    if now - TZ_COMPUTED_AT.load(Ordering::Relaxed) < TZ_REFRESH_SECS
        && TZ_OFFSET.load(Ordering::Relaxed) != i32::MIN
    {
        return;
    }
    let offset = resolve_offset(now);
    TZ_OFFSET.store(offset, Ordering::Relaxed);
    TZ_COMPUTED_AT.store(now, Ordering::Relaxed);
}

/// The offset the resolved mode asks for right now.
fn resolve_offset(now: i64) -> i32 {
    match tz_mode() {
        TzMode::Manual => manual_offset_mins(),
        TzMode::System => crate::live::system_tz_offset_mins(now),
        TzMode::Auto => {
            if cache_is_fresh(now) {
                cached_offset_mins()
            } else {
                // Nothing detected yet (or the cache expired): the PC's own zone is the best
                // available answer until the lookup lands.
                crate::live::system_tz_offset_mins(now)
            }
        }
    }
}

/// A UTC instant in the user's living timezone:
/// (year, month, day, hour, minute, weekday 0 = Sunday).
pub fn user_local(utc: i64) -> (i64, u32, u32, u32, u32, u32) {
    // The Windows zone applies its own DST rules to each date, so ask it directly.
    if tz_mode() == TzMode::System {
        return crate::live::system_local(utc);
    }
    let shifted = utc + i64::from(user_tz_offset_mins()) * 60;
    let days = shifted.div_euclid(86_400);
    let (y, m, d) = crate::live::civil_from_days(days);
    let secs = shifted.rem_euclid(86_400);
    (
        y,
        m,
        d,
        (secs / 3600) as u32,
        ((secs / 60) % 60) as u32,
        (days + 4).rem_euclid(7) as u32,
    )
}

/// "Asia/Ho_Chi_Minh (UTC+7)" for a detected zone, "UTC+7" for a manual offset.
pub fn user_tz_label() -> String {
    let offset = crate::live::tz_label(user_tz_offset_mins());
    let iana = cached_iana();
    if tz_mode() == TzMode::Auto && !iana.is_empty() {
        format!("{iana} ({offset})")
    } else {
        offset
    }
}

/// Queries a public-IP timezone service (no account or device data, HTTPS only).
fn lookup_tz() -> Result<TzReport, String> {
    let mut last_error = String::from("no timezone service answered");
    for url in TZ_LOOKUPS {
        let body = match curl("GET", url, "8") {
            Ok(body) => body,
            Err(e) => {
                last_error = format!("{url}: {e}");
                continue;
            }
        };
        if let Some(report) = parse_tz_body(&body) {
            return Ok(report);
        }
        last_error = format!("{url}: unexpected reply");
    }
    Err(last_error)
}

/// Reads either service's JSON; the services disagree on where the zone and offset live.
fn parse_tz_body(body: &str) -> Option<TzReport> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    // ipwho.is: {"timezone":{"id":"Asia/Ho_Chi_Minh","offset":25200,"utc":"+07:00"}}
    if let Some(tz) = v.get("timezone").and_then(|t| t.as_object()) {
        let iana = tz.get("id").and_then(|x| x.as_str())?;
        let offset_mins = tz
            .get("offset")
            .and_then(|o| o.as_i64())
            .map(|secs| (secs / 60) as i32)
            .or_else(|| {
                tz.get("utc")
                    .and_then(|u| u.as_str())
                    .and_then(parse_offset)
            })?;
        return Some(TzReport {
            iana: iana.to_string(),
            offset_mins,
        });
    }
    // timeapi.io: {"timeZone":"Asia/Ho_Chi_Minh","currentUtcOffset":{"seconds":25200,…}}
    if let (Some(iana), Some(secs)) = (
        v.get("timeZone").and_then(|x| x.as_str()),
        v.get("currentUtcOffset")
            .and_then(|o| o.get("seconds"))
            .and_then(|s| s.as_i64()),
    ) {
        return Some(TzReport {
            iana: iana.to_string(),
            offset_mins: (secs / 60) as i32,
        });
    }
    // worldtimeapi.org: {"timezone":"Asia/Ho_Chi_Minh","utc_offset":"+07:00",…}
    let iana = v.get("timezone")?.as_str()?.to_string();
    let offset_mins = match v.get("utc_offset").and_then(|x| x.as_str()) {
        Some(raw) => parse_offset(raw)?,
        None => v.get("raw_offset")?.as_i64()? as i32 / 60,
    };
    Some(TzReport { iana, offset_mins })
}

/// "+07:00" / "-03:30" as minutes east of UTC.
fn parse_offset(raw: &str) -> Option<i32> {
    let sign = match raw.chars().next()? {
        '+' => 1,
        '-' => -1,
        _ => return None,
    };
    let (h, m) = raw[1..].split_once(':')?;
    Some(sign * (h.trim().parse::<i32>().ok()? * 60 + m.trim().parse::<i32>().ok()?))
}

// ---------------------------------------------------------------------------
// The worker threads and their state

/// What one finished sync found.
struct SyncOutcome {
    utc_ms: i64,
    source: TimeSource,
}

/// The background clock/timezone state the app owns.
#[derive(Default)]
pub struct TimeSyncState {
    sync: Option<Receiver<SyncOutcome>>,
    tz: Option<Receiver<TzReport>>,
    /// UTC second the last sync attempt started, so a failure waits before retrying.
    last_attempt_at: i64,
}

impl TimeSyncState {
    /// Starts a sync now, whatever the schedule says (the Settings "↻ Sync now" button).
    pub fn sync_now(&mut self, ctx: Option<eframe::egui::Context>) {
        self.last_attempt_at = 0;
        self.spawn_sync(ctx);
    }

    /// Starts a public-IP timezone lookup now (Settings "↻ Sync now" for the zone).
    pub fn detect_tz_now(&mut self, ctx: Option<eframe::egui::Context>) {
        if self.tz.is_some() {
            return;
        }
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(lookup_tz().unwrap_or(TzReport {
                iana: String::new(),
                offset_mins: 0,
            }));
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        });
        self.tz = Some(rx);
    }

    fn spawn_sync(&mut self, ctx: Option<eframe::egui::Context>) {
        if self.sync.is_some() {
            return;
        }
        self.last_attempt_at = accurate_now();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for server in SNTP_SERVERS {
                if let Ok(utc_ms) = sntp_query(server) {
                    let _ = tx.send(SyncOutcome {
                        utc_ms,
                        source: TimeSource::Sntp,
                    });
                    if let Some(ctx) = ctx {
                        ctx.request_repaint();
                    }
                    return;
                }
            }
            // UDP 123 is blocked here: the response's Date header is still true UTC.
            if let Ok(secs) = http_date_now() {
                let _ = tx.send(SyncOutcome {
                    utc_ms: secs * 1000,
                    source: TimeSource::HttpDate,
                });
            }
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        });
        self.sync = Some(rx);
    }

    /// Whether the clock needs a sync: never synced, past the 6 hour window, or visibly adrift
    /// from the PC clock (a sleep/wake or a manual clock change).
    fn needs_sync(&self) -> bool {
        let now = accurate_now();
        let synced = synced_at();
        let drift = (system_now() - now).abs();
        let due = synced == 0 || now - synced >= RESYNC_EVERY_SECS || drift > RESYNC_DRIFT_SECS;
        due && (self.last_attempt_at == 0 || now - self.last_attempt_at >= RETRY_AFTER_SECS)
    }

    /// Folds finished workers in and starts what is due. Called once per eframe tick.
    pub fn poll(&mut self, ctx: &eframe::egui::Context) {
        if cfg!(test) {
            return;
        }
        if let Some(rx) = &self.sync
            && let Ok(outcome) = rx.try_recv()
        {
            self.sync = None;
            note_sync(outcome.utc_ms, outcome.source);
            TZ_COMPUTED_AT.store(0, Ordering::Relaxed);
        }
        if let Some(rx) = &self.tz
            && let Ok(report) = rx.try_recv()
        {
            self.tz = None;
            apply_tz_report(&report);
        }
        if self.needs_sync() {
            self.spawn_sync(Some(ctx.clone()));
        }
        let now = accurate_now();
        let auto_lookup_due = tz_mode() == TzMode::Auto
            && !cache_is_fresh(now)
            // The screenshot pipeline and tests stay offline, so their frames are reproducible.
            && std::env::var_os("UMALORD_SCREENSHOT").is_none();
        if auto_lookup_due && self.tz.is_none() {
            self.detect_tz_now(Some(ctx.clone()));
        }
    }

    /// A one-line state for the Settings badge: source, drift and freshness.
    pub fn status_line(&self) -> String {
        let source = active_source();
        let synced = synced_at();
        if synced == 0 {
            return format!(
                "{}: {}",
                source.label(),
                t!("not synchronised yet; using the PC clock")
            );
        }
        let ago = crate::live::fmt_ago(accurate_now() - synced);
        let drift = drift_secs();
        let drift_text = if drift == 0 {
            "±0 s".to_string()
        } else {
            format!("{drift:+} s")
        };
        format!(
            "{} · {drift_text} · {}",
            source.label(),
            tf!("synced {}", ago)
        )
    }

    /// Whether a sync or a lookup is in flight (the badge shows a spinner).
    pub fn busy(&self) -> bool {
        self.sync.is_some() || self.tz.is_some()
    }
}

/// Stores a resolved zone so every clock picks it up on the next refresh.
fn apply_tz_report(report: &TzReport) {
    if report.iana.is_empty() {
        return;
    }
    let offset_changed = cached_offset_mins() != report.offset_mins || cached_iana() != report.iana;
    if offset_changed {
        crate::settings::set("tz_cached_iana", serde_json::json!(report.iana));
        crate::settings::set(
            "tz_cached_offset_mins",
            serde_json::json!(report.offset_mins),
        );
    }
    crate::settings::set("tz_cached_at", serde_json::json!(accurate_now()));
    TZ_COMPUTED_AT.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_date_parses_the_rfc_example() {
        // The RFC 7231 example date.
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
    }

    #[test]
    fn offsets_parse_with_sign_and_half_hours() {
        assert_eq!(parse_offset("+07:00"), Some(420));
        assert_eq!(parse_offset("-03:30"), Some(-210));
        assert_eq!(parse_offset("07:00"), None);
    }

    #[test]
    fn ipwho_payload_gives_the_zone_and_its_offset() {
        let body = r#"{"ip":"1.2.3.4","success":true,"timezone":{"id":"Asia/Ho_Chi_Minh","abbr":"+07","offset":25200,"utc":"+07:00"}}"#;
        let report = parse_tz_body(body).expect("parsed");
        assert_eq!(report.iana, "Asia/Ho_Chi_Minh");
        assert_eq!(report.offset_mins, 420);
    }

    #[test]
    fn ntp_timestamp_is_unix_milliseconds() {
        // 1970-01-01T00:00:00Z as an NTP timestamp: seconds field = the epoch delta.
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&(NTP_UNIX_DELTA as u32).to_be_bytes());
        assert_eq!(ntp_millis(&bytes), Ok(0));
    }
}
