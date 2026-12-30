//! Startup lifecycle: a responsive splash screen shown while a background worker loads and
//! times every heavy service, so the window never opens frozen.

use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, vec2};

use crate::data::{Roster, Source};
use crate::gameaudio::GameAudioStatus;
use crate::knowledge::Knowledge;
use crate::ui_util::semibold;

/// How long the worker waits for local game databases before letting the UI unlock anyway.
pub(crate) const STARTUP_LOCAL_ASSET_WAIT_CAP: Duration = Duration::from_secs(4);
const STARTUP_STAGE_POLL_INTERVAL: Duration = Duration::from_millis(16);
pub(crate) const STARTUP_REPAINT_INTERVAL: Duration = Duration::from_millis(33);

/// Hard wall-clock cap on the whole shutdown pipeline so a wedged child or driver can never keep
/// the window from closing.
pub(crate) const SHUTDOWN_HARD_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const SHUTDOWN_REPAINT_INTERVAL: Duration = Duration::from_millis(33);
/// How long teardown may run before the overlay offers a "Force quit" fallback.
pub(crate) const SHUTDOWN_FORCE_QUIT_AFTER: Duration = Duration::from_secs(3);

/// One measured stage of the background boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartupStageId {
    AccountRoster,
    KnowledgeBase,
    RaceSimulator,
    AskSecurity,
    DigestAndCache,
    GameServices,
    UiPrewarm,
}

impl StartupStageId {
    pub(crate) const ALL: [Self; 7] = [
        Self::AccountRoster,
        Self::KnowledgeBase,
        Self::RaceSimulator,
        Self::AskSecurity,
        Self::DigestAndCache,
        Self::GameServices,
        Self::UiPrewarm,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::AccountRoster => "account_roster",
            Self::KnowledgeBase => "knowledge_base",
            Self::RaceSimulator => "race_simulator",
            Self::AskSecurity => "ask_security",
            Self::DigestAndCache => "digest_and_cache",
            Self::GameServices => "game_services",
            Self::UiPrewarm => "ui_prewarm",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::AccountRoster => "Your account and roster",
            Self::KnowledgeBase => "Knowledge base",
            Self::RaceSimulator => "Race simulator",
            Self::AskSecurity => "AI assistant & security vault",
            Self::DigestAndCache => "Digest, caches & schedule",
            Self::GameServices => "Game audio & live services",
            Self::UiPrewarm => "Preparing the home screen",
        }
    }
}

/// Per-stage durations plus the worker's total wall time.
#[derive(Clone, Debug, Default)]
pub(crate) struct StartupReport {
    stages: Vec<(StartupStageId, Duration)>,
    total: Duration,
}

impl StartupReport {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn record(&mut self, stage: StartupStageId, duration: Duration) {
        self.stages.push((stage, duration));
        self.total += duration;
    }

    pub(crate) fn set_total(&mut self, total: Duration) {
        self.total = total;
    }

    pub(crate) fn stages(&self) -> &[(StartupStageId, Duration)] {
        &self.stages
    }

    pub(crate) fn total(&self) -> Duration {
        self.total
    }

    pub(crate) fn total_ms(&self) -> u64 {
        self.total().as_millis() as u64
    }

    pub(crate) fn log_summary(&self) -> String {
        let stages: Vec<String> = self
            .stages()
            .iter()
            .map(|(id, d)| format!("{}={:.1}ms", id.key(), d.as_secs_f64() * 1e3))
            .collect();
        format!(
            "total={:.1}ms | {}",
            self.total().as_secs_f64() * 1e3,
            stages.join(" | ")
        )
    }
}

/// The heavy app state the background worker hands back to the splash shell.
pub(crate) struct StartupPayload {
    pub roster: Roster,
    pub source: Source,
    pub kb: Knowledge,
    pub card_art: HashSet<u32>,
    pub uma_art: HashSet<u32>,
    pub sim_data: Option<Arc<crate::sim::data::SimData>>,
    pub sim_error: Option<String>,
    pub ask: crate::ask::AskState,
    pub planner: crate::tab_planner::PlannerState,
    pub gameaudio: crate::gameaudio::GameAudioState,
    pub umamoe: crate::umamoe::UmaMoeState,
    pub live: crate::live::LiveState,
    pub gamelive: crate::gamelive::GameLiveState,
    pub home: crate::home::HomeState,
}

impl StartupPayload {
    /// The synchronous boot used by tests, CLI submodes and the screenshot pipeline.
    pub(crate) fn load_sync(root: Option<&Path>) -> Self {
        if let Some(Err(e)) = root.map(crate::profile::ensure_account) {
            eprintln!("{e}");
        }
        let (roster, source) = Roster::load(root);
        let (sim_data, sim_error) = crate::load_sim(root);
        let kb = Knowledge::load(root);
        let ask = crate::ask::AskState::new(root);
        let planner = crate::tab_planner::PlannerState::new(root);
        let card_art = crate::scan_art(root, "cards");
        let uma_art = crate::scan_art(root, "umas");
        let gameaudio = crate::gameaudio::GameAudioState::new();
        let umamoe = crate::umamoe::UmaMoeState::default();
        Self {
            roster,
            source,
            kb,
            card_art,
            uma_art,
            sim_data,
            sim_error,
            ask,
            planner,
            gameaudio,
            umamoe,
            live: Default::default(),
            gamelive: crate::gamelive::GameLiveState::new(),
            home: Default::default(),
        }
    }

    /// Cheap shell placeholders; the Ask tab, Planner, audio engine and caches are never drawn
    /// while the splash screen is active.
    pub(crate) fn placeholder() -> Self {
        Self {
            roster: Default::default(),
            source: Source::Embedded,
            kb: Default::default(),
            card_art: HashSet::new(),
            uma_art: HashSet::new(),
            sim_data: None,
            sim_error: None,
            ask: crate::ask::AskState::placeholder(),
            planner: crate::tab_planner::PlannerState::placeholder(),
            gameaudio: crate::gameaudio::GameAudioState::placeholder(),
            umamoe: crate::umamoe::UmaMoeState::placeholder(),
            live: Default::default(),
            gamelive: crate::gamelive::GameLiveState::new(),
            home: Default::default(),
        }
    }
}

enum StartupEvent {
    StageStarted(StartupStageId),
    StageDone(StartupStageId, Duration),
    Ready {
        payload: Box<StartupPayload>,
        report: StartupReport,
    },
}

/// Result of polling the startup worker once per frame.
pub(crate) enum StartupUpdate {
    Idle,
    Ready(Box<StartupPayload>),
    Failed(String),
}

/// Progress state for the splash screen and the worker receiver.
pub(crate) struct StartupState {
    rx: Option<Receiver<StartupEvent>>,
    pub current: Option<StartupStageId>,
    pub done: Vec<(StartupStageId, Duration)>,
    pub started_at: Option<Instant>,
    pub report: Option<StartupReport>,
    pub error: Option<String>,
}

impl StartupState {
    /// No splash screen: synchronous boots (tests, CLI submodes, screenshots).
    pub(crate) fn inactive() -> Self {
        Self {
            rx: None,
            current: None,
            done: Vec::new(),
            started_at: None,
            report: None,
            error: None,
        }
    }

    fn loading(rx: Receiver<StartupEvent>) -> Self {
        Self {
            rx: Some(rx),
            current: None,
            done: Vec::new(),
            started_at: Some(Instant::now()),
            report: None,
            error: None,
        }
    }

    pub(crate) fn is_loading(&self) -> bool {
        self.rx.is_some()
    }

    pub(crate) fn progress(&self) -> f32 {
        (self.done.len() as f32 / StartupStageId::ALL.len() as f32).clamp(0.0, 1.0)
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.started_at.map_or(Duration::ZERO, |t| t.elapsed())
    }

    /// Spawns the background boot worker and returns the splash state that polls its events.
    pub(crate) fn spawn_worker(root: Option<PathBuf>) -> Self {
        let (tx, rx) = mpsc::channel();
        let state = Self::loading(rx);
        std::thread::Builder::new()
            .name("umayu-startup".to_string())
            .spawn(move || run_worker(root, tx))
            .expect("spawn UmaYu startup worker");
        state
    }

    /// Drains worker events once per frame: stage progress updates, then the ready payload.
    pub(crate) fn poll(&mut self) -> StartupUpdate {
        if self.rx.is_none() {
            return StartupUpdate::Idle;
        }
        let mut events = Vec::new();
        let mut disconnected = false;
        {
            let Some(rx) = self.rx.as_ref() else {
                return StartupUpdate::Idle;
            };
            loop {
                match rx.try_recv() {
                    Ok(event) => {
                        let ready = matches!(event, StartupEvent::Ready { .. });
                        events.push(event);
                        if ready {
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        let mut ready = None;
        for event in events {
            match event {
                StartupEvent::StageStarted(id) => self.current = Some(id),
                StartupEvent::StageDone(id, duration) => {
                    self.done.push((id, duration));
                    if self.current == Some(id) {
                        self.current = None;
                    }
                }
                StartupEvent::Ready { payload, report } => {
                    self.report = Some(report);
                    ready = Some(payload);
                }
            }
        }
        if let Some(payload) = ready {
            self.rx = None;
            self.current = None;
            self.started_at = None;
            return StartupUpdate::Ready(payload);
        }
        if disconnected {
            self.rx = None;
            self.current = None;
            let message = "UmaYu startup worker stopped unexpectedly.".to_string();
            self.error = Some(message.clone());
            return StartupUpdate::Failed(message);
        }
        StartupUpdate::Idle
    }
}

/// One service teardown step performed by the background shutdown worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShutdownServiceId {
    FlushSettings,
    StopAi,
    StopSetup,
    Stop3dCompanions,
    StopAudio,
}

impl ShutdownServiceId {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::FlushSettings => "Saving settings and chat history",
            Self::StopAi => "Stopping the AI assistant",
            Self::StopSetup => "Cancelling UmaYuLive setup",
            Self::Stop3dCompanions => "Closing Live 3D & Race 3D",
            Self::StopAudio => "Stopping game audio",
        }
    }
}

/// Snapshot of the services that still need stopping before UmaYu may exit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ServiceActivity {
    pub ai: bool,
    pub setup: bool,
    pub companions: bool,
    pub audio: bool,
}

impl ServiceActivity {
    pub(crate) fn has_heavy_services(&self) -> bool {
        self.ai || self.setup || self.companions || self.audio
    }

    /// The ordered steps the shutdown worker should run: saving settings/history always runs,
    /// then only the services that were actually active.
    pub(crate) fn active_ids(&self) -> Vec<ShutdownServiceId> {
        let mut ids = vec![ShutdownServiceId::FlushSettings];
        if self.ai {
            ids.push(ShutdownServiceId::StopAi);
        }
        if self.setup {
            ids.push(ShutdownServiceId::StopSetup);
        }
        if self.companions {
            ids.push(ShutdownServiceId::Stop3dCompanions);
        }
        if self.audio {
            ids.push(ShutdownServiceId::StopAudio);
        }
        ids
    }
}

enum ShutdownEvent {
    StepStarted(ShutdownServiceId),
    StepDone(ShutdownServiceId, Duration),
    Done,
}

/// Per-step timing helper handed to the shutdown worker closure.
pub(crate) struct ShutdownReporter {
    tx: Sender<ShutdownEvent>,
    deadline: Instant,
}

impl ShutdownReporter {
    pub(crate) fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub(crate) fn step(&mut self, id: ShutdownServiceId, work: impl FnOnce()) {
        let _ = self.tx.send(ShutdownEvent::StepStarted(id));
        let started = Instant::now();
        work();
        let _ = self.tx.send(ShutdownEvent::StepDone(id, started.elapsed()));
    }
}

/// One running shutdown: the worker's event receiver and the active step tracker.
pub(crate) struct ShutdownJob {
    rx: Receiver<ShutdownEvent>,
    services: Vec<ShutdownServiceId>,
    silent: bool,
    current: Option<ShutdownServiceId>,
    done: Vec<(ShutdownServiceId, Duration)>,
    started_at: Instant,
}

impl ShutdownJob {
    pub(crate) fn services(&self) -> &[ShutdownServiceId] {
        &self.services
    }

    pub(crate) fn current(&self) -> Option<ShutdownServiceId> {
        self.current
    }

    pub(crate) fn done(&self) -> &[(ShutdownServiceId, Duration)] {
        &self.done
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.started_at.elapsed()
    }

    pub(crate) fn show_force_quit(&self) -> bool {
        self.elapsed() >= SHUTDOWN_FORCE_QUIT_AFTER
    }

    pub(crate) fn progress(&self) -> f32 {
        let partial = if self.current.is_some() { 0.5 } else { 0.0 };
        let total = self.services.len().max(1) as f32;
        ((self.done.len() as f32 + partial) / total).clamp(0.0, 1.0)
    }
}

/// Result of polling the shutdown worker once per frame.
pub(crate) enum ShutdownUpdate {
    Idle,
    Running,
    Finished { forced: bool },
}

/// Graceful shutdown state machine: `Idle → Running → Done`.
#[derive(Default)]
pub(crate) enum ShutdownState {
    #[default]
    Idle,
    Running(ShutdownJob),
    Done,
}

impl ShutdownState {
    pub(crate) fn idle() -> Self {
        Self::Idle
    }

    pub(crate) fn is_running(&self) -> bool {
        matches!(self, Self::Running(_))
    }

    pub(crate) fn is_done(&self) -> bool {
        matches!(self, Self::Done)
    }

    pub(crate) fn is_silent(&self) -> bool {
        matches!(self, Self::Running(job) if job.silent)
    }

    pub(crate) fn job(&self) -> Option<&ShutdownJob> {
        match self {
            Self::Running(job) => Some(job),
            _ => None,
        }
    }

    pub(crate) fn mark_done(&mut self) {
        *self = Self::Done;
    }

    fn running(
        rx: Receiver<ShutdownEvent>,
        services: Vec<ShutdownServiceId>,
        silent: bool,
        started_at: Instant,
    ) -> Self {
        Self::Running(ShutdownJob {
            rx,
            services,
            silent,
            current: None,
            done: Vec::new(),
            started_at,
        })
    }

    /// Spawns the background teardown worker and returns the running state that polls its events.
    pub(crate) fn spawn_worker(
        services: Vec<ShutdownServiceId>,
        silent: bool,
        work: impl FnOnce(&mut ShutdownReporter) + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        let state = Self::running(rx, services, silent, started);
        std::thread::Builder::new()
            .name("umayu-shutdown".to_string())
            .spawn(move || run_shutdown_worker(work, tx, started))
            .expect("spawn UmaYu shutdown worker");
        state
    }

    /// Drains worker events once per frame and enforces the hard wall-clock deadline.
    pub(crate) fn poll(&mut self) -> ShutdownUpdate {
        let (finished, forced) = match self {
            Self::Idle | Self::Done => return ShutdownUpdate::Idle,
            Self::Running(job) => {
                let mut events = Vec::new();
                let mut disconnected = false;
                loop {
                    match job.rx.try_recv() {
                        Ok(event) => events.push(event),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            disconnected = true;
                            break;
                        }
                    }
                }
                let mut finished = false;
                for event in events {
                    match event {
                        ShutdownEvent::StepStarted(id) => job.current = Some(id),
                        ShutdownEvent::StepDone(id, duration) => {
                            job.done.push((id, duration));
                            if job.current == Some(id) {
                                job.current = None;
                            }
                        }
                        ShutdownEvent::Done => finished = true,
                    }
                }
                let forced =
                    !finished && (disconnected || job.elapsed() >= SHUTDOWN_HARD_TIMEOUT);
                (finished || forced, forced)
            }
        };
        if finished {
            *self = Self::Done;
            return ShutdownUpdate::Finished { forced };
        }
        ShutdownUpdate::Running
    }
}

fn run_shutdown_worker(
    work: impl FnOnce(&mut ShutdownReporter),
    tx: Sender<ShutdownEvent>,
    started: Instant,
) {
    let reporter = ShutdownReporter {
        tx: tx.clone(),
        deadline: started + SHUTDOWN_HARD_TIMEOUT,
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let mut reporter = reporter;
        work(&mut reporter);
    }));
    if let Err(payload) = outcome {
        let detail = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown error".to_string());
        eprintln!("UmaYu shutdown worker failed: {detail}");
    }
    let _ = tx.send(ShutdownEvent::Done);
    eprintln!(
        "UmaYu shutdown: total={:.1}ms",
        started.elapsed().as_secs_f64() * 1e3
    );
}

/// Polls `step` until it reports ready or `cap` elapses. Returns whether it became ready.
pub(crate) fn wait_until_bounded(
    cap: Duration,
    poll_interval: Duration,
    mut step: impl FnMut() -> bool,
) -> bool {
    let started = Instant::now();
    loop {
        if step() {
            return true;
        }
        let elapsed = started.elapsed();
        if elapsed >= cap {
            return false;
        }
        let sleep = poll_interval
            .max(Duration::from_millis(1))
            .min(cap.saturating_sub(elapsed));
        std::thread::sleep(sleep);
    }
}

fn audio_assets_settled(state: &crate::gameaudio::GameAudioState) -> bool {
    let settled = |status: &GameAudioStatus| {
        matches!(
            status,
            GameAudioStatus::Ready
                | GameAudioStatus::Error(_)
                | GameAudioStatus::Idle
                | GameAudioStatus::Disabled
        )
    };
    settled(&state.status) && settled(&state.active_catalog().status)
}

fn run_stage<T>(
    tx: &Sender<StartupEvent>,
    report: &mut StartupReport,
    id: StartupStageId,
    work: impl FnOnce() -> T,
) -> T {
    let _ = tx.send(StartupEvent::StageStarted(id));
    let started = Instant::now();
    let out = work();
    let duration = started.elapsed();
    report.record(id, duration);
    let _ = tx.send(StartupEvent::StageDone(id, duration));
    out
}

fn run_worker(root: Option<PathBuf>, tx: Sender<StartupEvent>) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        worker_main(root, &tx);
    }));
    if let Err(payload) = outcome {
        let detail = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown error".to_string());
        eprintln!("UmaYu startup worker failed: {detail}");
    }
}

fn worker_main(root: Option<PathBuf>, tx: &Sender<StartupEvent>) {
    let started = Instant::now();
    let mut report = StartupReport::new();
    // Set language and look globals before loading data that localizes its error messages.
    let prefs = crate::App::read_ui_prefs();

    let (roster, source, planner, card_art, uma_art) = run_stage(
        tx,
        &mut report,
        StartupStageId::AccountRoster,
        || {
            if let Some(Err(e)) = root.as_deref().map(crate::profile::ensure_account) {
                eprintln!("{e}");
            }
            let (roster, source) = Roster::load(root.as_deref());
            let planner = crate::tab_planner::PlannerState::new(root.as_deref());
            let card_art = crate::scan_art(root.as_deref(), "cards");
            let uma_art = crate::scan_art(root.as_deref(), "umas");
            (roster, source, planner, card_art, uma_art)
        },
    );

    let mut kb = run_stage(tx, &mut report, StartupStageId::KnowledgeBase, || {
        Knowledge::load(root.as_deref())
    });

    let (sim_data, sim_error) = run_stage(tx, &mut report, StartupStageId::RaceSimulator, || {
        crate::load_sim(root.as_deref())
    });

    let ask = run_stage(tx, &mut report, StartupStageId::AskSecurity, || {
        crate::ask::AskState::new(root.as_deref())
    });

    let (live, umamoe) = run_stage(tx, &mut report, StartupStageId::DigestAndCache, || {
        let umamoe = crate::umamoe::UmaMoeState::default();
        let mut live = crate::live::LiveState::default();
        let mode = std::env::var("UMALORD_LIVE").ok();
        crate::live::hydrate_local(&mut kb, &mut live, Some(&planner.key_memo), mode.as_deref());
        if std::env::var_os("UMALORD_PROFILE").is_none() {
            crate::digest::write_digest_for(root.as_deref(), &roster, &kb);
        }
        (live, umamoe)
    });

    let (gameaudio, gamelive) = run_stage(tx, &mut report, StartupStageId::GameServices, || {
        let mut gameaudio = crate::gameaudio::GameAudioState::new();
        let mut gamelive = crate::gamelive::GameLiveState::new();
        let env = |key: &str| std::env::var(key).ok();
        if env("UMALORD_LIVE_SUBTAB").is_some()
            || matches!(
                env("UMALORD_TAB").as_deref(),
                Some("?tab=live" | "tab=live" | "gamelive" | "concert" | "winning_live")
            )
        {
            gamelive.enabled = true;
            if gamelive.status == crate::gamelive::GameLiveStatus::Disabled {
                gamelive.status = crate::gamelive::GameLiveStatus::Idle;
            }
        }
        if gamelive.enabled && !gameaudio.enabled {
            let mut any_loaded = false;
            if gameaudio.global.is_configured() {
                gameaudio.start_load_region(crate::gameaudio::GameRegion::Global);
                any_loaded = true;
            }
            if gameaudio.jp.is_configured() {
                gameaudio.start_load_region(crate::gameaudio::GameRegion::Jp);
                any_loaded = true;
            }
            if !any_loaded {
                gameaudio.start_detection();
            }
        }
        if gameaudio.enabled || gamelive.enabled {
            wait_until_bounded(
                STARTUP_LOCAL_ASSET_WAIT_CAP,
                STARTUP_STAGE_POLL_INTERVAL,
                || {
                    gameaudio.poll();
                    audio_assets_settled(&gameaudio)
                },
            );
        }
        let cat = gameaudio.active_catalog();
        gamelive.sync_with_gameaudio(&cat.status, cat.is_configured());
        gamelive.ensure_catalog_loaded(cat);
        (gameaudio, gamelive)
    });

    let payload = run_stage(tx, &mut report, StartupStageId::UiPrewarm, move || {
        let boot = StartupPayload {
            roster,
            source,
            kb,
            card_art,
            uma_art,
            sim_data,
            sim_error,
            ask,
            planner,
            gameaudio,
            umamoe,
            live,
            gamelive,
            home: Default::default(),
        };
        let mut tmp = crate::App::assemble(root, prefs, boot);
        tmp.home.ensure_timeline_window(crate::live::now());
        let _ = tmp.home_cache();
        tmp.into_startup_payload()
    });

    report.set_total(started.elapsed());
    eprintln!("UmaYu startup: {}", report.log_summary());
    let _ = tx.send(StartupEvent::Ready {
        payload: Box::new(payload),
        report,
    });
}

/// Draws the themed Startup Loading Screen: emblem, title, smooth progress bar, current
/// service label and the completed-step checklist with per-stage milliseconds.
pub(crate) fn draw_startup_screen(ui: &mut egui::Ui, state: &StartupState) {
    let p = crate::theme::palette(ui.visuals().dark_mode);
    let shown = ui.ctx().animate_value_with_time(
        ui.scope_id().with("startup_progress"),
        state.progress(),
        0.15,
    );
    let card_w = (ui.available_width() - 48.0).clamp(320.0, 520.0);
    let top_space = (ui.available_height() * 0.14).clamp(8.0, 140.0);
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(Color32::TRANSPARENT)
                .inner_margin(Margin::same(16)),
        )
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(top_space);
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(crate::theme::RADIUS))
                    .inner_margin(Margin::symmetric(28, 24))
                    .show(ui, |ui| {
                        ui.set_width(card_w);
                        ui.vertical_centered(|ui| {
                            let logo = egui::Image::new(egui::include_image!(
                                "../assets/chibi/seiun_102001_0010.png"
                            ))
                            .uv(egui::Rect::from_min_max(
                                egui::pos2(0.22, 0.08),
                                egui::pos2(0.78, 0.56),
                            ))
                            .fit_to_exact_size(vec2(84.0, 84.0));
                            ui.add(logo);
                            ui.add_space(crate::theme::space(crate::theme::gap::XS));
                            ui.label(semibold("UmaYu", crate::theme::size::XXL).color(p.text));
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(t!("Starting UmaYu…"))
                                    .size(crate::theme::size::MD)
                                    .color(p.accent),
                            );
                        });
                        ui.add_space(crate::theme::space(crate::theme::gap::MD));

                        let bar_w = ui.available_width().max(220.0);
                        let (bar_rect, _) = ui.allocate_exact_size(
                            vec2(bar_w, 10.0),
                            egui::Sense::hover(),
                        );
                        let radius = CornerRadius::same(5);
                        ui.painter().rect_filled(bar_rect, radius, p.raised);
                        let fill_w = bar_w * shown.clamp(0.0, 1.0);
                        if fill_w > 0.5 {
                            let fill = egui::Rect::from_min_size(
                                bar_rect.min,
                                vec2(fill_w, bar_rect.height()),
                            );
                            ui.painter().rect_filled(fill, radius, p.accent);
                        }
                        ui.add_space(crate::theme::space(crate::theme::gap::SM));

                        let current_text = match state.current {
                            Some(id) => tf!("Loading: {}", t!(id.label())),
                            None => t!("Preparing…").to_string(),
                        };
                        ui.label(
                            RichText::new(current_text)
                                .size(crate::theme::size::SM)
                                .color(p.text),
                        );
                        ui.add_space(crate::theme::space(crate::theme::gap::XS));

                        ui.vertical(|ui| {
                            for stage in StartupStageId::ALL {
                                if let Some((_, duration)) =
                                    state.done.iter().rev().find(|(id, _)| *id == stage)
                                {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("✓").color(p.good));
                                        ui.label(
                                            RichText::new(t!(stage.label()))
                                                .size(crate::theme::size::XS)
                                                .color(p.text),
                                        );
                                        ui.label(
                                            RichText::new(format!(
                                                "{} ms",
                                                duration.as_millis()
                                            ))
                                            .size(crate::theme::size::XS)
                                            .color(p.weak),
                                        );
                                    });
                                } else if state.current == Some(stage) {
                                    ui.horizontal(|ui| {
                                        ui.add(egui::Spinner::new().size(11.0));
                                        ui.label(
                                            RichText::new(t!(stage.label()))
                                                .size(crate::theme::size::XS)
                                                .color(p.accent),
                                        );
                                    });
                                }
                            }
                            if let Some(error) = &state.error {
                                ui.label(
                                    RichText::new(error)
                                        .size(crate::theme::size::SM)
                                        .color(p.bad),
                                );
                            }
                        });
                        ui.add_space(crate::theme::space(crate::theme::gap::XS));
                        ui.label(
                            RichText::new(tf!("Elapsed: {} ms", state.elapsed().as_millis()))
                                .size(crate::theme::size::XS)
                                .color(p.weak),
                        );
                    });
            });
        });
}

/// Draws the themed Shutdown Loading overlay while the background teardown worker stops active
/// services. Returns `true` when the user clicks the time-delayed "Force quit" fallback.
pub(crate) fn draw_shutdown_overlay(ui: &mut egui::Ui, state: &ShutdownState) -> bool {
    let Some(job) = state.job() else {
        return false;
    };
    let width = (ui.ctx().content_rect().width() - 48.0).clamp(300.0, 460.0);
    let mut force_quit = false;
    egui::Modal::new(egui::Id::unique("shutdown_overlay")).show(ui.ctx(), |ui| {
        ui.set_width(width);
        let p = crate::theme::pal(ui);
        let shown = ui.ctx().animate_value_with_time(
            ui.scope_id().with("shutdown_progress"),
            job.progress(),
            0.15,
        );
        ui.vertical_centered(|ui| {
            ui.add(egui::Spinner::new().size(28.0));
            ui.add_space(crate::theme::space(crate::theme::gap::SM));
            ui.label(
                semibold(t!("Shutting down UmaYu…"), crate::theme::size::XL).color(p.text),
            );
            ui.add_space(crate::theme::space(crate::theme::gap::XS));
            let current_text = match job.current() {
                Some(id) => tf!("Stopping: {}", t!(id.label())),
                None => t!("Saving data and closing…").to_string(),
            };
            ui.label(
                RichText::new(current_text)
                    .size(crate::theme::size::SM)
                    .color(p.accent),
            );
            ui.add_space(crate::theme::space(crate::theme::gap::MD));

            let bar_w = ui.available_width().max(200.0);
            let (bar_rect, _) =
                ui.allocate_exact_size(vec2(bar_w, 8.0), egui::Sense::hover());
            let radius = CornerRadius::same(4);
            ui.painter().rect_filled(bar_rect, radius, p.raised);
            let fill_w = bar_w * shown.clamp(0.0, 1.0);
            if fill_w > 0.5 {
                let fill =
                    egui::Rect::from_min_size(bar_rect.min, vec2(fill_w, bar_rect.height()));
                ui.painter().rect_filled(fill, radius, p.accent);
            }
            ui.add_space(crate::theme::space(crate::theme::gap::SM));

            if job.services().len() > 1 {
                ui.vertical(|ui| {
                    for &id in job.services() {
                        if let Some((_, duration)) =
                            job.done().iter().rev().find(|(step, _)| *step == id)
                        {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("✓").color(p.good));
                                ui.label(
                                    RichText::new(t!(id.label()))
                                        .size(crate::theme::size::XS)
                                        .color(p.text),
                                );
                                ui.label(
                                    RichText::new(format!("{} ms", duration.as_millis()))
                                        .size(crate::theme::size::XS)
                                        .color(p.weak),
                                );
                            });
                        } else if job.current() == Some(id) {
                            ui.horizontal(|ui| {
                                ui.add(egui::Spinner::new().size(11.0));
                                ui.label(
                                    RichText::new(t!(id.label()))
                                        .size(crate::theme::size::XS)
                                        .color(p.accent),
                                );
                            });
                        }
                    }
                });
                ui.add_space(crate::theme::space(crate::theme::gap::XS));
            }
            ui.label(
                RichText::new(tf!("Elapsed: {} ms", job.elapsed().as_millis()))
                    .size(crate::theme::size::XS)
                    .color(p.weak),
            );
            if job.show_force_quit() {
                ui.add_space(crate::theme::space(crate::theme::gap::SM));
                if ui
                    .button(RichText::new(t!("Force quit")).color(p.bad))
                    .clicked()
                {
                    force_quit = true;
                }
            }
        });
    });
    force_quit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_accumulates_stage_timings() {
        let mut report = StartupReport::new();
        report.record(StartupStageId::AccountRoster, Duration::from_millis(12));
        report.record(StartupStageId::KnowledgeBase, Duration::from_millis(30));
        assert_eq!(report.stages().len(), 2);
        assert_eq!(report.stages()[0].0, StartupStageId::AccountRoster);
        assert_eq!(report.stages()[1].1, Duration::from_millis(30));
        assert_eq!(report.total(), Duration::from_millis(42));
        report.set_total(Duration::from_millis(55));
        assert_eq!(report.total_ms(), 55);
        assert!(report.log_summary().contains("knowledge_base="));
    }

    #[test]
    fn bounded_wait_stops_at_the_cap_and_returns_true_when_ready() {
        let started = Instant::now();
        let mut checks = 0;
        let ready = wait_until_bounded(
            Duration::from_millis(40),
            Duration::from_millis(5),
            || {
                checks += 1;
                false
            },
        );
        assert!(!ready, "a stalled stage must time out");
        assert!(checks > 0);
        assert!(started.elapsed() < Duration::from_millis(600));
        let ready = wait_until_bounded(Duration::from_millis(40), Duration::from_millis(5), || true);
        assert!(ready);
    }

    #[test]
    fn startup_state_transitions_loading_to_ready() {
        let (tx, rx) = mpsc::channel();
        let mut state = StartupState::loading(rx);
        assert!(state.is_loading());
        assert!(tx
            .send(StartupEvent::StageStarted(StartupStageId::AccountRoster))
            .is_ok());
        assert!(tx
            .send(StartupEvent::StageDone(
                StartupStageId::AccountRoster,
                Duration::from_millis(9)
            ))
            .is_ok());
        let mut report = StartupReport::new();
        report.record(StartupStageId::AccountRoster, Duration::from_millis(9));
        report.set_total(Duration::from_millis(9));
        assert!(tx
            .send(StartupEvent::Ready {
                payload: Box::new(StartupPayload::placeholder()),
                report,
            })
            .is_ok());
        match state.poll() {
            StartupUpdate::Ready(_) => {}
            _ => panic!("expected Ready"),
        }
        assert!(!state.is_loading());
        assert_eq!(state.done.len(), 1);
        assert!(state.current.is_none());
        assert_eq!(state.report.as_ref().map(|r| r.total_ms()), Some(9));
    }

    #[test]
    fn startup_state_reports_a_dropped_worker() {
        let (tx, rx) = mpsc::channel();
        drop(tx);
        let mut state = StartupState::loading(rx);
        assert!(matches!(state.poll(), StartupUpdate::Failed(_)));
        assert!(!state.is_loading());
        assert!(state.error.is_some());
    }

    #[test]
    fn active_service_inventory_lists_only_active_steps() {
        let idle = ServiceActivity::default();
        assert!(!idle.has_heavy_services());
        assert_eq!(
            idle.active_ids(),
            vec![ShutdownServiceId::FlushSettings]
        );

        let busy = ServiceActivity {
            ai: true,
            setup: false,
            companions: true,
            audio: false,
        };
        assert!(busy.has_heavy_services());
        assert_eq!(
            busy.active_ids(),
            vec![
                ShutdownServiceId::FlushSettings,
                ShutdownServiceId::StopAi,
                ShutdownServiceId::Stop3dCompanions
            ]
        );

        let all = ServiceActivity {
            ai: true,
            setup: true,
            companions: true,
            audio: true,
        };
        assert_eq!(
            all.active_ids(),
            vec![
                ShutdownServiceId::FlushSettings,
                ShutdownServiceId::StopAi,
                ShutdownServiceId::StopSetup,
                ShutdownServiceId::Stop3dCompanions,
                ShutdownServiceId::StopAudio
            ]
        );
    }

    #[test]
    fn shutdown_state_transitions_running_to_done() {
        let (tx, rx) = mpsc::channel();
        let mut state = ShutdownState::running(
            rx,
            vec![ShutdownServiceId::FlushSettings, ShutdownServiceId::StopAi],
            false,
            Instant::now(),
        );
        assert!(state.is_running());
        assert!(tx
            .send(ShutdownEvent::StepStarted(ShutdownServiceId::StopAi))
            .is_ok());
        assert!(matches!(state.poll(), ShutdownUpdate::Running));
        assert_eq!(
            state.job().and_then(ShutdownJob::current),
            Some(ShutdownServiceId::StopAi)
        );
        assert!(tx
            .send(ShutdownEvent::StepDone(
                ShutdownServiceId::StopAi,
                Duration::from_millis(7)
            ))
            .is_ok());
        assert!(matches!(state.poll(), ShutdownUpdate::Running));
        assert_eq!(state.job().map(|job| job.done().len()), Some(1));
        assert!(tx.send(ShutdownEvent::Done).is_ok());
        match state.poll() {
            ShutdownUpdate::Finished { forced: false } => {}
            _ => panic!("expected Finished"),
        }
        assert!(state.is_done());
        assert!(matches!(state.poll(), ShutdownUpdate::Idle));
    }

    #[test]
    fn shutdown_state_enforces_hard_timeout() {
        let (_tx, rx) = mpsc::channel();
        let mut state = ShutdownState::running(
            rx,
            vec![ShutdownServiceId::FlushSettings],
            false,
            Instant::now(),
        );
        let ShutdownState::Running(job) = &mut state else {
            panic!("expected Running");
        };
        job.started_at = Instant::now() - SHUTDOWN_HARD_TIMEOUT - Duration::from_millis(1);
        match state.poll() {
            ShutdownUpdate::Finished { forced: true } => {}
            _ => panic!("expected forced timeout"),
        }
        assert!(state.is_done());
    }

    #[test]
    fn begin_shutdown_is_idempotent() {
        let ctx = egui::Context::default();
        let mut app = crate::App::for_tests();
        app.begin_shutdown(&ctx);
        assert!(app.shutdown.is_running());
        let first_started = app
            .shutdown
            .job()
            .map(|job| job.started_at);
        assert!(first_started.is_some());
        app.begin_shutdown(&ctx);
        assert!(app.shutdown.is_running());
        assert_eq!(
            app.shutdown.job().map(|job| job.started_at),
            first_started
        );
        app.shutdown.mark_done();
        app.begin_shutdown(&ctx);
        assert!(app.shutdown.is_done());
    }
}
