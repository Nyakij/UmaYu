//! Settings: one window with its sections listed on the left (Profile, Appearance, Data and
//! updates, AI assistant, About). Every control saves straight away to settings.json or the
//! account files; there is no Save button.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontFamily, FontId, Margin, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, vec2,
};

use crate::gamelive::installer;
use crate::plugin_gate;
use crate::theme::{self, Look, pal, size};
use crate::ui_util::UiExt;
use crate::ui_util::{
    ToastKind, badge, card, chibi, primary_button, segmented, semibold, web_link,
};
use crate::window_layout::{LayoutStrategy, PreferredStageMonitor, TopologyClass};
use crate::{App, Tab, lang, settings};

/// The sections, in the order the list shows them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum SettingsPage {
    #[default]
    Profile,
    Appearance,
    Data,
    GameAudio,
    Ai,
    About,
}

impl SettingsPage {
    pub const ALL: [SettingsPage; 6] = [
        SettingsPage::Profile,
        SettingsPage::Appearance,
        SettingsPage::Data,
        SettingsPage::GameAudio,
        SettingsPage::Ai,
        SettingsPage::About,
    ];

    /// Icon, name, and one line on what the section holds (English; shown through `t!`).
    pub fn info(self) -> (&'static str, &'static str, &'static str) {
        match self {
            SettingsPage::Profile => (
                "👤",
                "Profile",
                "Whose account this is, and saving, loading or emptying it.",
            ),
            SettingsPage::Appearance => (
                "🎨",
                "Appearance",
                "Language, dark or light, the colour theme, Seiun Sky, and the size of everything.",
            ),
            SettingsPage::Data => (
                "🗂",
                "Data and updates",
                "Where the game data comes from, how old it is, and how to refresh it.",
            ),
            SettingsPage::GameAudio => (
                "🎵",
                "Game audio",
                "Connect to local game files to play live music, jukebox tracks and cuesheets.",
            ),
            SettingsPage::Ai => (
                "💬",
                "AI assistant",
                "Who answers on the Ask tab: free models through OpenCode, local models through Ollama, or Claude with your key.",
            ),
            SettingsPage::About => (
                "ℹ",
                "About",
                "Version, credits, license and keyboard shortcuts.",
            ),
        }
    }

    /// The name `UMALORD_SETTINGS_PAGE` takes.
    pub fn key(self) -> &'static str {
        match self {
            SettingsPage::Profile => "profile",
            SettingsPage::Appearance => "appearance",
            SettingsPage::Data => "data",
            SettingsPage::GameAudio => "gameaudio",
            SettingsPage::Ai => "ai",
            SettingsPage::About => "about",
        }
    }

    pub fn from_key(key: &str) -> Option<SettingsPage> {
        SettingsPage::ALL.into_iter().find(|p| p.key() == key)
    }
}

/// User-facing application name and version label displayed across Settings UI surfaces.
pub const APP_DISPLAY_VERSION: &str = "UmaYu 0.9.0_beta";

/// Target setting updated when a background folder picker completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FolderPickTarget {
    GlobalDir,
    JpDir,
    ExportDir,
    ScreenshotDir,
    /// The Live video recording output folder.
    VideoDir,
    /// The folder exported and translated subtitle files are written to.
    SubtitleDir,
    /// The FFmpeg executable, picked with a file dialog rather than a folder dialog.
    FfmpegExe,
    /// The `UmaYuLive.exe` build the Live 3D and Race 3D windows run.
    UnityExe,
    /// Optional `Unity.exe` override for the add-on setup, when auto-detection misses it.
    UnityEditorExe,
    /// Workspace folder the add-on setup downloads and builds in.
    UmaYuLiveWorkDir,
    /// Local `UmaYuLive` add-on folder, used instead of downloading the kit.
    UmaYuLiveAddonDir,
    /// The user-chosen `UmaYuChi.exe` launcher path.
    UmaYuChiExe,
}

#[derive(Default)]
pub(crate) struct SettingsState {
    pub open: bool,
    pub page: SettingsPage,
    /// The trainer name being edited (saved when the box loses focus or on Enter).
    name: String,
    name_loaded: bool,
    /// Persistent input buffer for Global game directory path.
    pub(crate) global_path_buf: String,
    /// Persistent input buffer for JP game directory path.
    pub(crate) jp_path_buf: String,
    /// Persistent input buffer for Export directory path.
    pub(crate) export_dir_buf: String,
    /// Persistent input buffer for Live Screenshot export directory path.
    pub(crate) live_screenshot_dir_buf: String,
    /// Persistent input buffer for the Live video recording output directory path.
    pub(crate) video_dir_buf: String,
    /// Persistent input buffer for the Live subtitle export directory path.
    pub(crate) subtitle_dir_buf: String,
    /// Persistent input buffer for the FFmpeg executable path.
    pub(crate) ffmpeg_path_buf: String,
    /// Whether the user edited the Global path text box since the last sync/commit.
    global_path_dirty: bool,
    /// Whether the user edited the JP path text box since the last sync/commit.
    jp_path_dirty: bool,
    /// Whether the user edited the Export directory text box since the last sync/commit.
    export_dir_dirty: bool,
    /// Whether the user edited the Live Screenshot directory text box since the last sync/commit.
    screenshot_dir_dirty: bool,
    /// Whether the user edited the Live video recording directory text box since the last sync/commit.
    video_dir_dirty: bool,
    /// Whether the user edited the Live subtitle directory text box since the last sync/commit.
    subtitle_dir_dirty: bool,
    /// Whether the user edited the FFmpeg executable text box since the last sync/commit.
    ffmpeg_dirty: bool,
    /// In-flight background folder picker result receiver.
    folder_pick: Option<std::sync::mpsc::Receiver<(FolderPickTarget, Option<std::path::PathBuf>)>>,
    /// Persistent input buffer for the Unity Live executable path.
    pub(crate) unity_exe_buf: String,
    /// Persistent input buffer for the optional Unity Editor override.
    pub(crate) unity_editor_buf: String,
    /// Whether the user edited the Unity Editor path text box since the last sync/commit.
    unity_editor_dirty: bool,
    /// Persistent input buffer for the add-on setup workspace folder.
    pub(crate) setup_work_dir_buf: String,
    /// Whether the user edited the workspace folder text box since the last sync/commit.
    setup_work_dir_dirty: bool,
    /// Persistent input buffer for a local `UmaYuLive` add-on folder.
    pub(crate) addon_local_dir_buf: String,
    /// Whether the user edited the local add-on folder text box since the last sync/commit.
    addon_local_dir_dirty: bool,
    /// Build-tool probe behind the UmaYuLive setup guide.
    pub(crate) prereq: crate::gamelive::installer::PrereqProbe,
    /// Unity Live IPC port editor value (persisted as `gamelive_unity_port`).
    pub(crate) unity_port_val: u16,
    /// In-flight "Test connection" probe for the Unity Live window.
    pub(crate) unity_probe: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// Whether the Live DevTools risk-warning modal is currently shown.
    pub(crate) devtools_modal_open: bool,
    /// Whether the game audio path buffers have been initialized from saved config.
    paths_loaded: bool,
    /// The page the banner cache statistics were last requested for, so opening Data and updates
    /// measures the cache once instead of on every frame.
    banner_stats_page: Option<SettingsPage>,
}

/// How many pipeline log lines the status panel keeps: a rolling tail, so a long run cannot grow
/// the panel without bound.
const SETUP_LOG_LINES: usize = 200;

/// The in-app `UmaYuLive` setup pipeline as the Settings UI sees it: the running job, the events it
/// has reported and the last outcome. It lives on `App` rather than on the Settings page, so a
/// download or a Unity build keeps running after the window is closed or another tab is opened.
#[derive(Default)]
pub(crate) struct UnitySetupState {
    /// The worker; kept after it finishes so its outcome stays on screen.
    pub(crate) job: Option<installer::SetupJob>,
    /// The stage the worker is in, or the last one it reached.
    stage: Option<installer::SetupStage>,
    /// The archive being downloaded: which one, bytes on disk, and the advertised size when known.
    download: Option<(installer::DownloadKind, u64, u64)>,
    /// Pipeline milestones the worker reported, oldest first.
    notes: Vec<String>,
    /// The newest `build.log` snapshot while the Unity build stage runs.
    build: Option<installer::BuildProgress>,
    /// When the running job started, for the elapsed clock.
    started: Option<std::time::Instant>,
    /// How long the last finished job took.
    elapsed: Option<std::time::Duration>,
    /// The last finished run, kept for the result panel.
    outcome: Option<Result<installer::SetupOutcome, installer::SetupError>>,
}

impl UnitySetupState {
    /// Whether a run is in flight.
    fn is_running(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(installer::SetupJob::is_running)
    }

    /// Stop the running download or Unity build now.
    pub(crate) fn cancel(&self) {
        if let Some(job) = self.job.as_ref() {
            job.cancel();
        }
    }

    /// Start a run, replacing what the previous one left in the panel.
    fn start(&mut self, opts: installer::SetupOptions) {
        self.cancel();
        self.job = Some(installer::SetupJob::start(opts));
        self.stage = None;
        self.download = None;
        self.notes.clear();
        self.build = None;
        self.started = Some(std::time::Instant::now());
        self.elapsed = None;
        self.outcome = None;
    }
}

/// The pipeline's stage names for the status panel; the engine keeps its own English log wording.
fn setup_stage_label(stage: installer::SetupStage) -> &'static str {
    match stage {
        installer::SetupStage::AddonKit => t!("Fetching the add-on kit"),
        installer::SetupStage::Upstream => t!("Downloading UmaViewer"),
        installer::SetupStage::Patch => t!("Applying the patches"),
        installer::SetupStage::Install => t!("Installing the add-on files"),
        installer::SetupStage::Build => t!("Building UmaYuLive.exe"),
    }
}

/// A `build.log` milestone as the status panel labels it.
fn milestone_label(milestone: installer::BuildMilestone) -> &'static str {
    match milestone {
        installer::BuildMilestone::ImportingAssets => t!("Importing assets"),
        installer::BuildMilestone::CompilingScripts => t!("Compiling C# scripts"),
        installer::BuildMilestone::BuildingScenes => t!("Building scenes"),
        installer::BuildMilestone::ConvertingIl2cpp => t!("Converting IL2CPP"),
        installer::BuildMilestone::CompilingCpp => t!("Compiling C++ / linking"),
        installer::BuildMilestone::Succeeded => t!("Build succeeded"),
    }
}

/// `mm:ss` for a run's clock, `h:mm:ss` once it is past the hour.
fn format_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs();
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Show a file in Windows Explorer, in its folder and selected.
fn reveal_in_explorer(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn();
}

/// One line on why a setup run stopped, in the user's language. The engine's `Display` stays the
/// raw diagnostic for the log; this is what the panel and the toast show.
fn setup_error_text(err: &installer::SetupError) -> String {
    match err {
        installer::SetupError::Cancelled => t!("the run was cancelled").to_string(),
        installer::SetupError::MissingCurl => {
            t!("curl.exe was not found — Windows ships it in System32").to_string()
        }
        installer::SetupError::InsecureUrl(url) => {
            tf!("refused a download that is not HTTPS: {}", url)
        }
        installer::SetupError::Download { url, .. } => {
            tf!("downloading {} failed — check the connection and try again", url)
        }
        installer::SetupError::Archive(detail) => {
            tf!("the downloaded archive could not be read: {}", detail)
        }
        installer::SetupError::KitInvalid(detail) => {
            tf!("the add-on kit is not usable: {}", detail)
        }
        installer::SetupError::UpstreamSource(detail) => {
            tf!("the kit names another upstream than the pinned UmaViewer: {}", detail)
        }
        installer::SetupError::UnsafePath(path) => tf!("refused an unsafe path: {}", path),
        installer::SetupError::AntivirusQuarantine(path) => tf!(
            "{} disappeared right after extraction: an antivirus quarantined it. Add an exclusion for the workspace folder and run again — the file comes from UmaViewer 07f82e9f, not from UmaYu.",
            path.display()
        ),
        installer::SetupError::EditorMissing { found } => match found {
            Some(version) => tf!(
                "no compatible Unity Editor: found {}, need 2022.3.62f3 or 2022.3.62f1",
                version
            ),
            None => t!(
                "no Unity Editor was found — install 2022.3.62f3 or 2022.3.62f1 through Unity Hub with the Windows IL2CPP module"
            )
            .to_string(),
        },
        installer::SetupError::MissingIl2cpp { version, .. } => tf!(
            "Unity {} has no Windows IL2CPP playback module — add it in Unity Hub",
            version
        ),
        installer::SetupError::OutputLocked(exe) => tf!(
            "{} is running — stop the Live 3D window and try again",
            exe.display()
        ),
        installer::SetupError::BuildFailed { code, errors, .. } => {
            let head = match code {
                Some(code) => tf!("the Unity build failed (exit code {})", code),
                None => t!("the Unity build was terminated").to_string(),
            };
            match errors.first() {
                Some(first) => format!("{head}: {first}"),
                None => head,
            }
        }
        installer::SetupError::BuildIncomplete { exe, missing } => tf!(
            "{} was written without {} — build again",
            exe.display(),
            missing.join(", ")
        ),
        installer::SetupError::PatchStateMismatch { file, .. } => tf!(
            "{} matches neither the pinned UmaViewer source nor the patched result — delete the workspace project folder and run again",
            file
        ),
        installer::SetupError::PatchResultMismatch { file, .. } => tf!(
            "patching {} did not reproduce the pinned result",
            file
        ),
        installer::SetupError::PatchFormat { file, detail } => {
            tf!("{} is not a valid patch document: {}", file, detail)
        }
        installer::SetupError::Io {
            action,
            path,
            detail,
        } => tf!("{} {} failed: {}", action, path.display(), detail),
    }
}

/// A rounded rectangle as a polygon, for painting gradients with rounded corners.
fn rounded_poly(rect: Rect, r: f32) -> Vec<Pos2> {
    let r = r.min(rect.width() / 2.0).min(rect.height() / 2.0);
    let corners = [
        (rect.right_bottom() - vec2(r, r), 0.0),
        (rect.left_bottom() + vec2(r, -r), 0.5),
        (rect.left_top() + vec2(r, r), 1.0),
        (rect.right_top() + vec2(-r, r), 1.5),
    ];
    let mut pts = Vec::new();
    for (c, start) in corners {
        for i in 0..=6 {
            let a = std::f32::consts::PI * (start + 0.5 * i as f32 / 6.0);
            pts.push(c + vec2(a.cos() * r, a.sin() * r));
        }
    }
    pts
}

/// A painted thumbnail of the app in a theme: the page with its sky, the top bar with a selected
/// tab, a card with two lines of text, and a main button.
fn look_preview(painter: &egui::Painter, rect: Rect, look: Look, dark: bool) {
    let painter = &painter.with_clip_rect(rect.intersect(painter.clip_rect()));
    let p = theme::palette_for(look, dark);
    // The page, shading toward the theme's sky at the bottom right (Ink stays plain).
    let poly = rounded_poly(rect, 8.0);
    let mut mesh = egui::Mesh::default();
    let center = rect.center();
    let shade = |q: Pos2| {
        if look == Look::Ink {
            return p.bg;
        }
        let t = (((q.x - rect.left()) / rect.width() + (q.y - rect.top()) / rect.height()) / 2.0)
            .clamp(0.0, 1.0);
        p.bg.lerp_to_gamma(p.sky, t * t)
    };
    mesh.colored_vertex(center, shade(center));
    for q in &poly {
        mesh.colored_vertex(*q, shade(*q));
    }
    let n = poly.len() as u32;
    for i in 0..n {
        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
    }
    painter.add(egui::Shape::mesh(mesh));
    // Top bar with three tabs, the first selected.
    let bar = Rect::from_min_size(rect.min, vec2(rect.width(), 18.0));
    painter.rect_filled(
        bar,
        CornerRadius {
            nw: 8,
            ne: 8,
            sw: 0,
            se: 0,
        },
        p.surface,
    );
    painter.circle_filled(bar.left_center() + vec2(10.0, 0.0), 4.0, p.accent);
    for i in 0..3 {
        let tab = Rect::from_min_size(
            bar.left_top() + vec2(22.0 + i as f32 * 30.0, 5.0),
            vec2(24.0, 8.0),
        );
        painter.rect_filled(
            tab,
            CornerRadius::same(3),
            if i == 0 {
                p.accent.gamma_multiply(if dark { 0.45 } else { 0.3 })
            } else {
                p.weak.gamma_multiply(0.35)
            },
        );
    }
    // A card with a title line, a text line and a main button.
    let card = Rect::from_min_size(
        rect.left_top() + vec2(10.0, 28.0),
        vec2(rect.width() * 0.62, rect.height() - 40.0),
    );
    painter.rect_filled(card, CornerRadius::same(6), p.surface);
    painter.rect_stroke(
        card,
        CornerRadius::same(6),
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
    painter.rect_filled(
        Rect::from_min_size(
            card.left_top() + vec2(8.0, 8.0),
            vec2(card.width() * 0.6, 6.0),
        ),
        CornerRadius::same(3),
        p.text.gamma_multiply(0.85),
    );
    painter.rect_filled(
        Rect::from_min_size(
            card.left_top() + vec2(8.0, 20.0),
            vec2(card.width() * 0.75, 4.0),
        ),
        CornerRadius::same(2),
        p.weak.gamma_multiply(0.7),
    );
    painter.rect_filled(
        Rect::from_min_size(
            card.left_top() + vec2(8.0, 28.0),
            vec2(card.width() * 0.5, 4.0),
        ),
        CornerRadius::same(2),
        p.weak.gamma_multiply(0.7),
    );
    let button = Rect::from_min_size(card.left_bottom() + vec2(8.0, -18.0), vec2(42.0, 12.0));
    painter.rect_filled(button, CornerRadius::same(4), p.accent);
    painter.rect_filled(
        button.shrink2(vec2(10.0, 4.5)),
        CornerRadius::same(1),
        p.on_accent,
    );
    // A little of each theme's decoration.
    let corner = rect.right_bottom() - vec2(24.0, 22.0);
    match look {
        Look::Sky | Look::Sakura => {
            let cloud = Color32::from_white_alpha(if dark { 30 } else { 170 });
            for (dx, dy, r) in [(-8.0, 2.0, 8.0), (2.0, -2.0, 10.0), (12.0, 3.0, 7.0)] {
                painter.circle_filled(corner + vec2(dx, dy), r, cloud);
            }
            if look == Look::Sakura {
                for (dx, dy) in [(-40.0, -40.0), (-18.0, -56.0), (-60.0, -16.0)] {
                    painter.add(egui::Shape::ellipse_filled(
                        corner + vec2(dx, dy),
                        vec2(4.0, 2.5),
                        p.pink.gamma_multiply(0.6),
                    ));
                }
            }
        }
        Look::Sunset => {
            painter.circle_filled(
                corner + vec2(-4.0, -6.0),
                13.0,
                Color32::from_rgb(251, 146, 60).gamma_multiply(if dark { 0.45 } else { 0.7 }),
            );
        }
        Look::Night => {
            painter.circle_filled(
                corner + vec2(-4.0, -12.0),
                8.0,
                Color32::from_rgb(240, 236, 210).gamma_multiply(if dark { 0.7 } else { 0.95 }),
            );
            for (dx, dy) in [
                (-40.0, -46.0),
                (-20.0, -30.0),
                (-56.0, -24.0),
                (-10.0, -56.0),
            ] {
                painter.circle_filled(corner + vec2(dx, dy), 1.4, p.accent.gamma_multiply(0.8));
            }
        }
        Look::Track => {
            let rail = if dark {
                Color32::from_white_alpha(70)
            } else {
                Color32::from_rgb(146, 100, 0).gamma_multiply(0.5)
            };
            let c = rect.right_bottom() + vec2(0.0, 40.0);
            let arc: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let a = std::f32::consts::PI * (1.0 + 0.5 * i as f32 / 16.0);
                    c + vec2(a.cos() * 70.0, a.sin() * 50.0)
                })
                .collect();
            painter.add(egui::Shape::line(arc, Stroke::new(1.5, rail)));
        }
        Look::Ink => {}
    }
    painter.rect_stroke(
        rect,
        CornerRadius::same(8),
        Stroke::new(1.0, p.border),
        StrokeKind::Inside,
    );
}

/// A row with a label in a fixed column on the left, and the control after it. The label and
/// its hover are translated here.
fn setting_row(ui: &mut egui::Ui, label: &str, help: &str, add: impl FnOnce(&mut egui::Ui)) {
    let p = pal(ui);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            vec2(150.0, 28.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_width(150.0);
                let r = ui.add(egui::Label::new(semibold(t!(label), size::BODY)).wrap());
                if !help.is_empty() {
                    r.on_hover_text(t!(help));
                }
            },
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            add(ui);
            let _ = p;
        });
    });
    ui.add_space(theme::space(theme::gap::MD));
}

/// A section heading inside a page, translated here.
fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(theme::space(theme::gap::SM));
    ui.label(semibold(t!(text), size::MD));
    ui.add_space(theme::space(theme::gap::XS));
}

/// A prerequisite as a pill: green tick when present, warning when missing, a dot while the
/// probe has not answered yet.
fn prereq_badge(ui: &mut egui::Ui, present: Option<bool>, label: &str) {
    let p = pal(ui);
    let (icon, color) = match present {
        Some(true) => ("✔", p.good),
        Some(false) => ("✖", p.warn),
        None => ("…", p.weak),
    };
    badge(ui, format!("{icon} {label}"), color);
}

/// Big buttons in one row where exactly one is on, for choices like the mode. Labels and hovers
/// are translated here.
fn big_choice<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    value: T,
    options: &[(T, &str, &str)],
) -> Option<T> {
    let p = pal(ui);
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        for (v, label, hover) in options {
            let on = *v == value;
            let text = semibold(t!(label), size::BODY).color(if on { p.text } else { p.weak });
            let b = egui::Button::new(text)
                .fill(if on {
                    p.accent
                        .gamma_multiply(if ui.visuals().dark_mode { 0.28 } else { 0.16 })
                } else {
                    p.raised
                })
                .stroke(Stroke::new(
                    if on { 1.5 } else { 1.0 },
                    if on { p.accent_strong } else { p.border },
                ))
                .corner_radius(CornerRadius::same(10))
                .min_size(vec2(132.0, 40.0));
            let mut r = ui.add(b);
            if !hover.is_empty() {
                r = r.on_hover_text(t!(hover));
            }
            if r.clicked() && !on {
                picked = Some(*v);
            }
        }
    });
    picked
}

/// A command with a Copy button, for things to run in a terminal.
pub(crate) fn command_line(ui: &mut egui::Ui, cmd: &str) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        egui::Frame::new()
            .fill(p.input)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(8, 4))
            .show(ui, |ui| {
                ui.label(RichText::new(cmd).monospace().size(size::SM));
            });
        if ui
            .small_btn(t!("📋 Copy"))
            .on_hover_text(t!(
                "Copy the command, to paste in PowerShell in the UmaYu folder"
            ))
            .clicked()
        {
            ui.ctx().copy_text(cmd.to_string());
        }
    });
}

impl App {
    /// Open Settings at a section.
    pub(crate) fn open_settings(&mut self, page: SettingsPage) {
        self.settings.open = true;
        self.settings.page = page;
        self.settings.name_loaded = false;
        self.settings.paths_loaded = false;
        self.settings.global_path_dirty = false;
        self.settings.jp_path_dirty = false;
        self.settings.export_dir_dirty = false;
        self.settings.screenshot_dir_dirty = false;
        self.settings.video_dir_dirty = false;
        self.settings.subtitle_dir_dirty = false;
        self.settings.ffmpeg_dirty = false;
        self.settings.unity_editor_dirty = false;
        self.settings.setup_work_dir_dirty = false;
    }

    /// The Settings window, while it's open.
    pub(crate) fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.settings.open {
            return;
        }
        // The `TEST` pass listens on the Settings window itself; text boxes and sliders keep
        // their own arrow keys (`wants_keyboard_input`).
        self.capture_test_pass(ctx);
        if !self.settings.name_loaded {
            self.settings.name = self.roster.profile.clone().unwrap_or_default();
            self.settings.name_loaded = true;
        }
        if !self.settings.paths_loaded {
            self.settings.global_path_buf = self.gameaudio.global.game_path.clone();
            self.settings.jp_path_buf = self.gameaudio.jp.game_path.clone();
            self.settings.export_dir_buf = self.gameaudio.export_dir.clone();
            self.settings.live_screenshot_dir_buf =
                self.live_tab.screenshot_dir.clone().unwrap_or_default();
            self.settings.video_dir_buf = self
                .live_tab
                .recording
                .config
                .output_dir
                .clone()
                .unwrap_or_default();
            self.settings.ffmpeg_path_buf =
                crate::settings::get(crate::gamelive::recording::SETTING_FFMPEG_PATH)
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default();
            self.settings.global_path_dirty = false;
            self.settings.jp_path_dirty = false;
            self.settings.export_dir_dirty = false;
            self.settings.screenshot_dir_dirty = false;
            self.settings.video_dir_dirty = false;
            self.settings.subtitle_dir_dirty = false;
            self.settings.ffmpeg_dirty = false;
            self.settings.unity_exe_buf = crate::settings::get("gamelive_unity_exe")
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            self.settings.unity_editor_buf =
                crate::settings::get(crate::gamelive::installer::SETTING_UNITY_EDITOR_EXE)
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default();
            self.settings.setup_work_dir_buf =
                crate::settings::get(crate::gamelive::installer::SETTING_WORK_DIR)
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default();
            self.settings.addon_local_dir_buf =
                crate::settings::get(installer::SETTING_ADDON_LOCAL_DIR)
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default();
            self.settings.unity_editor_dirty = false;
            self.settings.setup_work_dir_dirty = false;
            self.settings.addon_local_dir_dirty = false;
            self.settings.unity_port_val = crate::gamelive::UnityBridge::configured_port();
            self.settings.paths_loaded = true;
        }
        // Keep unmodified text buffers in sync with async state changes (e.g. Auto-detect).
        self.sync_unmodified_path_buffers();
        // The build-tool probe runs off the UI thread; collect its report here.
        if self.settings.prereq.poll() || self.settings.prereq.is_probing() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        let screen = ctx.content_rect();
        let size = vec2(
            (screen.width() - 48.0).min(900.0),
            (screen.height() - 56.0).min(640.0),
        );
        let p = theme::palette(self.dark);
        let frame = egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(theme::RADIUS + 2))
            .inner_margin(Margin::ZERO);
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("settings_window"))
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_min_size(size);
                ui.set_max_size(size);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // The section list.
                    egui::Frame::new()
                        .fill(p.raised)
                        .corner_radius(CornerRadius {
                            nw: theme::RADIUS + 2,
                            sw: theme::RADIUS + 2,
                            ne: 0,
                            se: 0,
                        })
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.set_width(176.0);
                                ui.set_height(size.y - 24.0);
                                ui.label(semibold(t!("⚙ Settings"), size::LG));
                                ui.add_space(10.0);
                                for page in SettingsPage::ALL {
                                    let (icon, label, what) = page.info();
                                    let on = self.settings.page == page;
                                    let (rect, resp) =
                                        ui.allocate_exact_size(vec2(176.0, 34.0), Sense::click());
                                    let painter = ui.painter();
                                    if on {
                                        painter.rect_filled(
                                            rect,
                                            CornerRadius::same(8),
                                            p.accent.gamma_multiply(if self.dark {
                                                0.26
                                            } else {
                                                0.15
                                            }),
                                        );
                                        painter.rect_filled(
                                            Rect::from_min_size(
                                                rect.left_top() + vec2(0.0, 7.0),
                                                vec2(3.0, 20.0),
                                            ),
                                            CornerRadius::same(2),
                                            p.accent,
                                        );
                                    } else if resp.hovered() {
                                        painter.rect_filled(rect, CornerRadius::same(8), p.hover);
                                    }
                                    let font = if on {
                                        FontId::new(
                                            size::BODY,
                                            FontFamily::Name(theme::SEMIBOLD.into()),
                                        )
                                    } else {
                                        FontId::proportional(size::BODY)
                                    };
                                    painter.text(
                                        rect.left_center() + vec2(12.0, 0.0),
                                        Align2::LEFT_CENTER,
                                        format!("{icon}  {}", t!(label)),
                                        font,
                                        if on { p.text } else { p.weak },
                                    );
                                    if resp
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .on_hover_text(t!(what))
                                        .clicked()
                                    {
                                        if page != self.settings.page {
                                            self.commit_gameaudio_paths_if_changed();
                                        }
                                        self.settings.page = page;
                                        self.settings.banner_stats_page = None;
                                    }
                                }
                                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                                    ui.label(
                                        RichText::new(APP_DISPLAY_VERSION)
                                            .size(size::XS)
                                            .color(p.weak),
                                    );
                                    ui.label(
                                        RichText::new(t!("Changes save as you make them."))
                                            .size(size::XS)
                                            .color(p.weak),
                                    );
                                });
                            });
                        });
                    // The open section.
                    egui::Frame::new()
                        .inner_margin(Margin {
                            left: 22,
                            right: 18,
                            top: 16,
                            bottom: 12,
                        })
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.set_width(size.x - 200.0 - 40.0);
                                ui.set_height(size.y - 28.0);
                                let (icon, label, what) = self.settings.page.info();
                                ui.horizontal(|ui| {
                                    ui.label(semibold(format!("{icon} {}", t!(label)), size::XL));
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        RichText::new("✕").size(size::LG),
                                                    )
                                                    .frame(false),
                                                )
                                                .on_hover_text(t!("Close (Esc)"))
                                                .clicked()
                                            {
                                                close = true;
                                            }
                                        },
                                    );
                                });
                                ui.label(RichText::new(t!(what)).size(13.0).color(p.weak));
                                ui.add_space(8.0);
                                ui.separator();
                                let mut scroll =
                                    egui::ScrollArea::vertical().auto_shrink([false, false]);
                                // UMALORD_SCROLL holds it scrolled down, for screenshots of the lower part.
                                if let Some(y) = self.debug_scroll {
                                    scroll = scroll.vertical_scroll_offset(y);
                                }
                                scroll.show(ui, |ui| {
                                    ui.set_max_width(ui.available_width() - 14.0);
                                    ui.add_space(6.0);
                                    match self.settings.page {
                                        SettingsPage::Profile => {
                                            self.settings_profile(ui, &mut close)
                                        }
                                        SettingsPage::Appearance => self.settings_appearance(ui),
                                        SettingsPage::Data => self.settings_data(ui, &mut close),
                                        SettingsPage::GameAudio => self.settings_gameaudio(ui),
                                        SettingsPage::Ai => self.settings_ai(ui),
                                        SettingsPage::About => self.settings_about(ui),
                                    }
                                    ui.add_space(12.0);
                                });
                            });
                        });
                });
            });
        if close || modal.should_close() {
            self.save_trainer_name();
            self.commit_gameaudio_paths_if_changed();
            self.clear_secret_input_drafts(ctx);
            self.settings.open = false;
            self.settings.paths_loaded = false;
            self.settings.global_path_dirty = false;
            self.settings.jp_path_dirty = false;
            self.settings.export_dir_dirty = false;
            self.settings.screenshot_dir_dirty = false;
            self.settings.video_dir_dirty = false;
            self.settings.subtitle_dir_dirty = false;
            self.settings.ffmpeg_dirty = false;
            self.settings.devtools_modal_open = false;
            self.settings.banner_stats_page = None;
        }
        self.devtools_warning_modal(ctx);
    }

    /// Renders the risk-warning modal shown when the user tries to enable Live DevTools;
    /// enabling only takes effect through the explicit confirm button.
    fn devtools_warning_modal(&mut self, ctx: &egui::Context) {
        if !self.settings.devtools_modal_open {
            return;
        }
        let mut confirmed = false;
        let mut cancelled = false;
        let modal = egui::Modal::new(egui::Id::unique("devtools_warning_modal")).show(ctx, |ui| {
            ui.set_width(460.0);
            let p = theme::pal(ui);
            ui.label(semibold(t!("Live DevTools warning"), theme::size::MD));
            ui.add_space(theme::space(theme::gap::XS));
            ui.label(t!(
                "This feature is for research purposes only and may break the app or game files. Please be careful when using it."
            ));
            ui.add_space(theme::space(theme::gap::MD));
            ui.horizontal(|ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new(t!("I understand the risk — Enable")).color(Color32::WHITE),
                        )
                        .fill(p.warn),
                    )
                    .clicked()
                {
                    confirmed = true;
                }
                if ui.button(t!("Cancel")).clicked() {
                    cancelled = true;
                }
            });
        });

        if confirmed {
            crate::settings::set("gamelive_devtools_enabled", serde_json::Value::Bool(true));
            self.live_tab.asset_preflight = None;
            self.settings.devtools_modal_open = false;
        } else if cancelled || modal.should_close() {
            self.settings.devtools_modal_open = false;
        }
    }

    /// Synchronize any non-dirty Settings path buffers with underlying app/gameaudio state.
    fn sync_unmodified_path_buffers(&mut self) {
        if !self.settings.global_path_dirty
            && self.settings.global_path_buf != self.gameaudio.global.game_path
        {
            self.settings.global_path_buf = self.gameaudio.global.game_path.clone();
        }
        if !self.settings.jp_path_dirty && self.settings.jp_path_buf != self.gameaudio.jp.game_path
        {
            self.settings.jp_path_buf = self.gameaudio.jp.game_path.clone();
        }
        if !self.settings.export_dir_dirty
            && self.settings.export_dir_buf != self.gameaudio.export_dir
        {
            self.settings.export_dir_buf = self.gameaudio.export_dir.clone();
        }
        let snap = self.live_tab.screenshot_dir.as_deref().unwrap_or("");
        if !self.settings.screenshot_dir_dirty && self.settings.live_screenshot_dir_buf != snap {
            self.settings.live_screenshot_dir_buf = snap.to_string();
        }
        let video = self
            .live_tab
            .recording
            .config
            .output_dir
            .as_deref()
            .unwrap_or("");
        if !self.settings.video_dir_dirty && self.settings.video_dir_buf != video {
            self.settings.video_dir_buf = video.to_string();
        }
        let subtitles = crate::gamelive::subtitles::configured_subtitles_dir().unwrap_or_default();
        if !self.settings.subtitle_dir_dirty && self.settings.subtitle_dir_buf != subtitles {
            self.settings.subtitle_dir_buf = subtitles;
        }
        let ffmpeg = crate::settings::get(crate::gamelive::recording::SETTING_FFMPEG_PATH)
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        if !self.settings.ffmpeg_dirty && self.settings.ffmpeg_path_buf != ffmpeg {
            self.settings.ffmpeg_path_buf = ffmpeg;
        }
        let editor = crate::settings::get(crate::gamelive::installer::SETTING_UNITY_EDITOR_EXE)
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        if !self.settings.unity_editor_dirty && self.settings.unity_editor_buf != editor {
            self.settings.unity_editor_buf = editor;
        }
        let workspace = crate::settings::get(crate::gamelive::installer::SETTING_WORK_DIR)
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        if !self.settings.setup_work_dir_dirty && self.settings.setup_work_dir_buf != workspace {
            self.settings.setup_work_dir_buf = workspace;
        }
        let addon_dir = crate::settings::get(installer::SETTING_ADDON_LOCAL_DIR)
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        if !self.settings.addon_local_dir_dirty && self.settings.addon_local_dir_buf != addon_dir {
            self.settings.addon_local_dir_buf = addon_dir;
        }
    }

    /// Persist a Live screenshot directory string and sync Unity's shared config.
    fn apply_screenshot_dir(&mut self, trimmed: String) {
        if trimmed.is_empty() {
            self.live_tab.screenshot_dir = None;
            crate::settings::set("gamelive_screenshot_dir", serde_json::Value::Null);
        } else {
            self.live_tab.screenshot_dir = Some(trimmed.clone());
            crate::settings::set("gamelive_screenshot_dir", serde_json::json!(trimmed));
        }
        crate::gamelive::sync_unity_shared_config(
            self.live_tab.screenshot_dir.as_deref(),
            self.live_tab.screenshot_scale,
        );
    }

    /// Persist a Live video recording directory (`None` = the default `exports/videos` folder).
    fn apply_video_dir(&mut self, dir: String) {
        let trimmed = dir.trim();
        self.live_tab.recording.config.output_dir =
            (!trimmed.is_empty()).then(|| trimmed.to_string());
        self.live_tab.recording.save();
    }

    /// Persist a Live subtitle export directory (`None` = the default `exports/subtitles` folder).
    fn apply_subtitle_dir(&mut self, dir: String) {
        let trimmed = dir.trim().to_string();
        crate::gamelive::subtitles::set_subtitles_dir(
            (!trimmed.is_empty()).then_some(trimmed.as_str()),
        );
        self.live_tab.subtitles.rescan(&mut self.gamelive.unity);
    }

    /// Persist a custom FFmpeg executable path, or clear it for auto-detection, then re-probe.
    fn apply_ffmpeg_path(&mut self, path: String) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            crate::settings::set(
                crate::gamelive::recording::SETTING_FFMPEG_PATH,
                serde_json::Value::Null,
            );
        } else {
            crate::settings::set(
                crate::gamelive::recording::SETTING_FFMPEG_PATH,
                serde_json::json!(trimmed),
            );
        }
        self.live_tab.recording.recheck_probe();
    }

    /// Persist a custom `Unity.exe` path, or clear it so the setup auto-detects the editor.
    fn apply_unity_editor(&mut self, path: String) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            crate::settings::set(
                crate::gamelive::installer::SETTING_UNITY_EDITOR_EXE,
                serde_json::Value::Null,
            );
        } else {
            crate::settings::set(
                crate::gamelive::installer::SETTING_UNITY_EDITOR_EXE,
                serde_json::json!(trimmed),
            );
        }
        self.settings.prereq.recheck();
    }

    /// Persist a custom workspace folder, or clear it for `%LOCALAPPDATA%\UmaYu\umayulive`.
    fn apply_setup_work_dir(&mut self, path: String) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            crate::settings::set(
                crate::gamelive::installer::SETTING_WORK_DIR,
                serde_json::Value::Null,
            );
        } else {
            crate::settings::set(
                crate::gamelive::installer::SETTING_WORK_DIR,
                serde_json::json!(trimmed),
            );
        }
        self.settings.prereq.recheck();
    }

    /// Persist a local `UmaYuLive` add-on folder, or clear it so the kit is downloaded instead.
    fn apply_addon_local_dir(&mut self, path: String) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            crate::settings::set(installer::SETTING_ADDON_LOCAL_DIR, serde_json::Value::Null);
        } else {
            crate::settings::set(
                installer::SETTING_ADDON_LOCAL_DIR,
                serde_json::json!(trimmed),
            );
        }
    }

    /// Start the pipeline from the Settings card (or `UMALORD_LIVE_SETUP`). Without `build`, only
    /// stages 1–4 run, leaving the Unity project ready for a manual build.
    pub(crate) fn start_unity_setup(&mut self, build: bool) {
        let opts = installer::SetupOptions::from_settings();
        let opts = if build { opts } else { opts.prepare_only() };
        self.setup.start(opts);
    }

    /// Advance the automatic setup job once a frame: drain its events into the status panel, and on
    /// completion register the executable a build produced. Called from `App::logic`, so a download
    /// or a Unity build keeps running while the Settings window is closed or another tab is open.
    pub(crate) fn unity_setup_poll(&mut self, ctx: &egui::Context) {
        let mut events = Vec::new();
        if let Some(job) = self.setup.job.as_mut() {
            while let Some(event) = job.poll() {
                let last = matches!(event, installer::SetupEvent::Done(_));
                events.push(event);
                if last {
                    break;
                }
            }
        }
        for event in events {
            self.unity_setup_event(event);
        }
        if self.setup.is_running() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
    }

    /// Fold one worker event into the status panel, acting on the end of the run.
    fn unity_setup_event(&mut self, event: installer::SetupEvent) {
        match event {
            installer::SetupEvent::Stage(stage) => {
                self.setup.stage = Some(stage);
                self.setup.download = None;
            }
            installer::SetupEvent::Download {
                kind,
                bytes,
                total_hint,
            } => self.setup.download = Some((kind, bytes, total_hint)),
            installer::SetupEvent::Note(note) => {
                self.setup.notes.push(note.to_string());
                if self.setup.notes.len() > SETUP_LOG_LINES {
                    self.setup.notes.remove(0);
                }
            }
            installer::SetupEvent::Build(progress) => self.setup.build = Some(progress),
            installer::SetupEvent::Done(result) => self.unity_setup_done(result),
        }
    }

    /// Finish a run: keep the result for the panel and register the executable a build produced.
    /// A failed run leaves `gamelive_unity_exe` exactly as it was.
    fn unity_setup_done(&mut self, result: Result<installer::SetupOutcome, installer::SetupError>) {
        self.setup.elapsed = self.setup.started.take().map(|at| at.elapsed());
        match result {
            Ok(outcome) => {
                match outcome.built_exe.clone() {
                    Some(exe) => {
                        let path = exe.display().to_string();
                        crate::settings::set(installer::SETTING_UNITY_EXE, serde_json::json!(path));
                        self.settings.unity_exe_buf = path.clone();
                        self.settings.prereq.recheck();
                        self.toast(
                            tf!("UmaYuLive.exe built and selected: {}", path),
                            ToastKind::Success,
                        );
                    }
                    None => self.toast(
                        tf!(
                            "Unity project ready in {} — build it in Unity, or select an existing UmaYuLive.exe below.",
                            outcome.project_dir.display()
                        ),
                        ToastKind::Success,
                    ),
                }
                self.setup.outcome = Some(Ok(outcome));
            }
            Err(err) => {
                let reason = setup_error_text(&err);
                self.toast(tf!("Automatic setup failed: {}", reason), ToastKind::Error);
                self.setup.outcome = Some(Err(err));
            }
        }
    }

    /// Open a native folder picker on a background thread so the egui modal never blocks.
    fn spawn_folder_picker(
        &mut self,
        ctx: &egui::Context,
        target: FolderPickTarget,
        title: String,
        current_path: &str,
    ) {
        if self.settings.folder_pick.is_some() {
            return;
        }
        let initial_dir = {
            let cur = current_path.trim();
            if cur.is_empty() {
                None
            } else {
                let p = std::path::Path::new(cur);
                if p.is_dir() {
                    Some(p.to_path_buf())
                } else {
                    p.parent()
                        .filter(|parent| parent.is_dir())
                        .map(std::path::Path::to_path_buf)
                }
            }
        };
        let (tx, rx) = std::sync::mpsc::channel();
        self.settings.folder_pick = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title(title);
            if let Some(dir) = initial_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_folder();
            let _ = tx.send((target, picked));
            ctx.request_repaint();
        });
    }

    /// Open a native file picker on a background thread, for an executable path.
    fn spawn_file_picker(
        &mut self,
        ctx: &egui::Context,
        target: FolderPickTarget,
        title: String,
        filter: &'static str,
        current_path: &str,
    ) {
        if self.settings.folder_pick.is_some() {
            return;
        }
        let initial_dir = {
            let cur = current_path.trim();
            if cur.is_empty() {
                None
            } else {
                let p = std::path::Path::new(cur);
                if p.is_dir() {
                    Some(p.to_path_buf())
                } else {
                    p.parent()
                        .filter(|parent| parent.is_dir())
                        .map(std::path::Path::to_path_buf)
                }
            }
        };
        let (tx, rx) = std::sync::mpsc::channel();
        self.settings.folder_pick = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new()
                .set_title(title)
                .add_filter(filter, &["exe"]);
            if let Some(dir) = initial_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_file();
            let _ = tx.send((target, picked));
            ctx.request_repaint();
        });
    }

    /// Poll any in-flight background folder picker dialog and apply the chosen directory.
    pub(crate) fn poll_folder_picker(&mut self, ctx: &egui::Context) {
        let Some(rx) = self.settings.folder_pick.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok((target, picked)) => {
                self.settings.folder_pick = None;
                if let Some(folder) = picked {
                    let raw = folder.to_string_lossy().into_owned();
                    let norm = crate::gameaudio::gamedir::normalize_path_str(&raw);
                    match target {
                        FolderPickTarget::GlobalDir => {
                            self.settings.global_path_buf = norm.clone();
                            self.settings.global_path_dirty = false;
                            self.save_region_path(crate::gameaudio::GameRegion::Global, norm);
                        }
                        FolderPickTarget::JpDir => {
                            self.settings.jp_path_buf = norm.clone();
                            self.settings.jp_path_dirty = false;
                            self.save_region_path(crate::gameaudio::GameRegion::Jp, norm);
                        }
                        FolderPickTarget::ExportDir => {
                            self.settings.export_dir_buf = norm.clone();
                            self.settings.export_dir_dirty = false;
                            self.gameaudio.set_export_dir(norm);
                        }
                        FolderPickTarget::ScreenshotDir => {
                            self.settings.live_screenshot_dir_buf = norm.clone();
                            self.settings.screenshot_dir_dirty = false;
                            self.apply_screenshot_dir(norm);
                        }
                        FolderPickTarget::VideoDir => {
                            self.settings.video_dir_buf = norm.clone();
                            self.settings.video_dir_dirty = false;
                            self.apply_video_dir(norm);
                        }
                        FolderPickTarget::SubtitleDir => {
                            self.settings.subtitle_dir_buf = norm.clone();
                            self.settings.subtitle_dir_dirty = false;
                            self.apply_subtitle_dir(norm);
                        }
                        FolderPickTarget::FfmpegExe => {
                            self.settings.ffmpeg_path_buf = norm.clone();
                            self.settings.ffmpeg_dirty = false;
                            self.apply_ffmpeg_path(norm);
                        }
                        FolderPickTarget::UnityExe => {
                            self.settings.unity_exe_buf = norm.clone();
                            crate::settings::set(
                                crate::gamelive::installer::SETTING_UNITY_EXE,
                                serde_json::json!(norm),
                            );
                            self.settings.prereq.recheck();
                        }
                        FolderPickTarget::UnityEditorExe => {
                            self.settings.unity_editor_buf = norm.clone();
                            self.settings.unity_editor_dirty = false;
                            self.apply_unity_editor(norm);
                        }
                        FolderPickTarget::UmaYuLiveWorkDir => {
                            self.settings.setup_work_dir_buf = norm.clone();
                            self.settings.setup_work_dir_dirty = false;
                            self.apply_setup_work_dir(norm);
                        }
                        FolderPickTarget::UmaYuLiveAddonDir => {
                            self.settings.addon_local_dir_buf = norm.clone();
                            self.settings.addon_local_dir_dirty = false;
                            self.apply_addon_local_dir(norm);
                        }
                        FolderPickTarget::UmaYuChiExe => {
                            crate::settings::set(
                                plugin_gate::LAUNCHER_SETTINGS_KEY,
                                serde_json::json!(norm),
                            );
                        }
                    }
                }
                ctx.request_repaint();
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.settings.folder_pick = None;
            }
        }
    }

    /// Persist a region directory through the Settings UI and warn when the file could not be written.
    fn save_region_path(&mut self, region: crate::gameaudio::GameRegion, path: String) -> bool {
        let saved = self.gameaudio.set_region_path(region, path);
        if !saved {
            self.toast(
                t!(crate::gameaudio::SETTINGS_WRITE_WARNING),
                ToastKind::Warn,
            );
        }
        saved
    }

    /// Persist any user-edited game audio paths on modal close or page/lifecycle boundaries.
    pub(crate) fn commit_gameaudio_paths_if_changed(&mut self) {
        if !self.settings.paths_loaded {
            return;
        }
        if self.settings.global_path_dirty {
            let global_norm =
                crate::gameaudio::gamedir::normalize_path_str(&self.settings.global_path_buf);
            self.settings.global_path_buf = global_norm.clone();
            self.settings.global_path_dirty = false;
            if global_norm != self.gameaudio.global.game_path {
                self.save_region_path(crate::gameaudio::GameRegion::Global, global_norm);
            }
        }
        if self.settings.jp_path_dirty {
            let jp_norm = crate::gameaudio::gamedir::normalize_path_str(&self.settings.jp_path_buf);
            self.settings.jp_path_buf = jp_norm.clone();
            self.settings.jp_path_dirty = false;
            if jp_norm != self.gameaudio.jp.game_path {
                self.save_region_path(crate::gameaudio::GameRegion::Jp, jp_norm);
            }
        }
        if self.settings.export_dir_dirty {
            let export_trimmed = self.settings.export_dir_buf.trim().to_string();
            self.settings.export_dir_buf = export_trimmed.clone();
            self.settings.export_dir_dirty = false;
            if export_trimmed != self.gameaudio.export_dir {
                self.gameaudio.set_export_dir(export_trimmed);
            }
        }
        if self.settings.screenshot_dir_dirty {
            let snap_trimmed = self.settings.live_screenshot_dir_buf.trim().to_string();
            self.settings.live_screenshot_dir_buf = snap_trimmed.clone();
            self.settings.screenshot_dir_dirty = false;
            if Some(&snap_trimmed) != self.live_tab.screenshot_dir.as_ref() {
                self.apply_screenshot_dir(snap_trimmed);
            }
        }
        if self.settings.video_dir_dirty {
            let video_trimmed = self.settings.video_dir_buf.trim().to_string();
            self.settings.video_dir_buf = video_trimmed.clone();
            self.settings.video_dir_dirty = false;
            let current = self
                .live_tab
                .recording
                .config
                .output_dir
                .clone()
                .unwrap_or_default();
            if video_trimmed != current {
                self.apply_video_dir(video_trimmed);
            }
        }
        if self.settings.subtitle_dir_dirty {
            let subtitle_trimmed = self.settings.subtitle_dir_buf.trim().to_string();
            self.settings.subtitle_dir_buf = subtitle_trimmed.clone();
            self.settings.subtitle_dir_dirty = false;
            let current =
                crate::gamelive::subtitles::configured_subtitles_dir().unwrap_or_default();
            if subtitle_trimmed != current {
                self.apply_subtitle_dir(subtitle_trimmed);
            }
        }
        if self.settings.ffmpeg_dirty {
            let ffmpeg_trimmed = self.settings.ffmpeg_path_buf.trim().to_string();
            self.settings.ffmpeg_path_buf = ffmpeg_trimmed.clone();
            self.settings.ffmpeg_dirty = false;
            let saved = crate::settings::get(crate::gamelive::recording::SETTING_FFMPEG_PATH)
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            if ffmpeg_trimmed != saved {
                self.apply_ffmpeg_path(ffmpeg_trimmed);
            }
        }
        if self.settings.unity_editor_dirty {
            let editor_trimmed = self.settings.unity_editor_buf.trim().to_string();
            self.settings.unity_editor_buf = editor_trimmed.clone();
            self.settings.unity_editor_dirty = false;
            let saved = crate::settings::get(crate::gamelive::installer::SETTING_UNITY_EDITOR_EXE)
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            if editor_trimmed != saved {
                self.apply_unity_editor(editor_trimmed);
            }
        }
        if self.settings.setup_work_dir_dirty {
            let workspace_trimmed = self.settings.setup_work_dir_buf.trim().to_string();
            self.settings.setup_work_dir_buf = workspace_trimmed.clone();
            self.settings.setup_work_dir_dirty = false;
            let saved = crate::settings::get(crate::gamelive::installer::SETTING_WORK_DIR)
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            if workspace_trimmed != saved {
                self.apply_setup_work_dir(workspace_trimmed);
            }
        }
        if self.settings.addon_local_dir_dirty {
            let addon_trimmed = self.settings.addon_local_dir_buf.trim().to_string();
            self.settings.addon_local_dir_buf = addon_trimmed.clone();
            self.settings.addon_local_dir_dirty = false;
            let saved = crate::settings::get(installer::SETTING_ADDON_LOCAL_DIR)
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            if addon_trimmed != saved {
                self.apply_addon_local_dir(addon_trimmed);
            }
        }
    }

    /// Write the edited trainer name to account/umas.md, if it changed.
    fn save_trainer_name(&mut self) {
        let name = self.settings.name.trim().to_string();
        if name.is_empty() || Some(&name) == self.roster.profile.as_ref() {
            return;
        }
        let Some(root) = self.root.clone() else {
            return;
        };
        let path = root.join(crate::data::UMAS_FILE);
        let result = std::fs::read_to_string(&path)
            .and_then(|text| std::fs::write(&path, crate::data::set_meta(&text, "Profile", &name)));
        match result {
            Ok(()) => {
                self.reload_roster();
                self.write_digest();
                self.toast(tf!("Renamed the account to {}.", name), ToastKind::Success);
            }
            Err(e) => self.toast(tf!("Couldn't save the name: {}", e), ToastKind::Error),
        }
    }

    fn settings_profile(&mut self, ui: &mut egui::Ui, close: &mut bool) {
        let p = pal(ui);
        setting_row(
            ui,
            "Trainer name",
            "Whose account this is. It's saved in account/umas.md and in profiles you save.",
            |ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.settings.name)
                        .hint_text(t!("e.g. Sam"))
                        .desired_width(260.0)
                        .font(FontId::proportional(size::MD)),
                );
                if r.lost_focus() {
                    self.save_trainer_name();
                }
                ui.label(
                    RichText::new(t!(
                        "Saved when you press Enter or click elsewhere. Home greets you by it."
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );
            },
        );
        setting_row(
            ui,
            "Server",
            "Uma Musume runs separate servers with different content. The game data in this app is for Global.",
            |ui| {
                ui.label(
                    self.roster
                        .server
                        .clone()
                        .unwrap_or_else(|| "Global (English)".into())
                        .replace("**", ""),
                );
                ui.label(
                    RichText::new(t!(
                        "The game data, meta sheet and simulator are all for Global."
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );
            },
        );
        setting_row(ui, "Your collection", "", |ui| {
            ui.label(tf!(
                "{} umas · {} support cards{}",
                self.roster.umas.len(),
                self.roster.cards.len(),
                self.roster
                    .cards_updated
                    .as_ref()
                    .map(|d| tf!(" · last updated {}", d))
                    .unwrap_or_default()
            ));
        });
        setting_row(
            ui,
            "Data folder",
            "Everything the app saves lives here: your account, plans, results and profiles.",
            |ui| match &self.root {
                Some(root) => {
                    ui.label(
                        RichText::new(root.display().to_string())
                            .monospace()
                            .size(size::SM),
                    );
                    if ui.button(t!("📂 Open folder")).clicked() {
                        let _ = std::process::Command::new("explorer").arg(root).spawn();
                    }
                }
                None => {
                    _ = ui.label(RichText::new(t!("The UmaYu folder wasn't found.")).color(p.warn))
                }
            },
        );

        heading(ui, "Your data");
        let action = |ui: &mut egui::Ui, text: &str, about: &str| {
            ui.horizontal(|ui| {
                let b = ui.add(
                    egui::Button::new(RichText::new(t!(text)).size(size::BODY))
                        .min_size(vec2(210.0, 32.0)),
                );
                ui.add(
                    egui::Label::new(RichText::new(t!(about)).size(size::SM).color(p.weak)).wrap(),
                );
                b.clicked()
            })
            .inner
        };
        if action(
            ui,
            "📤 Save my data",
            "Your umas, cards, parents, plans and results in one .umalord.json file, to keep or share.",
        ) {
            match self.export_profile() {
                Ok(path) => self.toast_action(
                    tf!("Saved {}.", path.display()),
                    ToastKind::Success,
                    t!("Show"),
                    crate::ui_util::ToastAction::Open(path),
                ),
                Err(e) => self.toast(e, ToastKind::Error),
            }
        }
        if action(
            ui,
            "📥 Load a profile",
            "Switch to a saved account. What's here is backed up first.",
        ) {
            self.open_setup(crate::onboarding::Step::Import);
            *close = true;
        }
        if action(
            ui,
            "📝 Set up my collection",
            "Click the umas and cards you own, and set stars and limit breaks.",
        ) {
            self.open_setup(crate::onboarding::Step::Umas);
            *close = true;
        }

        heading(ui, "Danger zone");
        egui::Frame::new().stroke(Stroke::new(1.0, p.bad.gamma_multiply(0.7))).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let b = egui::Button::new(RichText::new(t!("⚠ Start over…")).color(Color32::WHITE)).fill(p.bad).min_size(vec2(0.0, 30.0));
                if ui.add(b).clicked() {
                    self.onboarding.confirm_start_over = true;
                    *close = true;
                }
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.label(semibold(t!("Start over"), size::BODY));
                    ui.add(
                        egui::Label::new(RichText::new(t!("Back this account up to profiles/backups, then empty the app for a new one. You'll be asked to confirm.")).size(size::SM).color(p.weak))
                            .wrap(),
                    );
                });
            });
        });
        ui.add_space(8.0);
        egui::Frame::new().stroke(Stroke::new(1.0, p.bad.gamma_multiply(0.7))).corner_radius(CornerRadius::same(10)).inner_margin(Margin::same(12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let b = egui::Button::new(RichText::new(t!("🗑 Reset app to factory defaults")).color(Color32::WHITE)).fill(p.bad).min_size(vec2(0.0, 30.0));
                if ui.add(b).clicked() {
                    self.factory_reset.confirm_open = true;
                    self.factory_reset.typed.clear();
                    *close = true;
                }
                ui.add_space(12.0);
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.label(semibold(t!("Factory reset"), size::BODY));
                    ui.add(
                        egui::Label::new(RichText::new(t!("Permanently delete all user data, settings, caches, chat history, saved API keys and the auto-start entry, then return to first-launch setup. You'll be asked to confirm by typing RESET.")).size(size::SM).color(p.weak))
                            .wrap(),
                    );
                });
            });
        });
    }

    /// Tiếng Việt or English, as big buttons; applies at once and is saved as `lang`.
    pub(crate) fn language_picker(&mut self, ui: &mut egui::Ui) {
        let options = lang::Lang::ALL.map(|l| (l, l.label(), ""));
        if let Some(l) = big_choice(ui, lang::current(), &options) {
            lang::set(l);
            settings::set("lang", serde_json::json!(l.key()));
            self.sync_race3d_ui();
            ui.ctx().request_repaint();
        }
    }

    /// System, Light or Dark, as big buttons. Shared with setup's "Make it yours".
    pub(crate) fn mode_picker(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let options = [
            (
                theme::Mode::System,
                theme::Mode::System.label(),
                "Follow Windows: dark when Windows is dark",
            ),
            (theme::Mode::Light, theme::Mode::Light.label(), ""),
            (theme::Mode::Dark, theme::Mode::Dark.label(), ""),
        ];
        if let Some(m) = big_choice(ui, self.mode, &options) {
            self.set_mode(&ctx, m);
        }
    }

    /// The colour themes as cards with a painted preview each; a click applies one.
    pub(crate) fn theme_picker(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let ctx = ui.ctx().clone();
        let w = ui.available_width();
        let cols = if w >= 600.0 { 3 } else { 2 };
        let gap = 10.0;
        let tile = vec2((w - gap * (cols - 1) as f32) / cols as f32, 156.0);
        for row in Look::ALL.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for look in row {
                    let on = self.look == *look;
                    let (rect, resp) = ui.allocate_exact_size(tile, Sense::click());
                    let painter = ui.painter();
                    if resp.hovered() && !on {
                        painter.rect_filled(rect.expand(2.0), CornerRadius::same(10), p.hover);
                    }
                    let thumb = Rect::from_min_size(rect.min, vec2(rect.width(), 100.0));
                    look_preview(painter, thumb, *look, self.dark);
                    if on {
                        painter.rect_stroke(
                            thumb.expand(1.5),
                            CornerRadius::same(9),
                            Stroke::new(2.5, p.accent_strong),
                            StrokeKind::Outside,
                        );
                        let tick = thumb.right_top() + vec2(-14.0, 14.0);
                        painter.circle_filled(tick, 9.0, p.accent);
                        painter.text(
                            tick,
                            Align2::CENTER_CENTER,
                            "✔",
                            FontId::proportional(size::SM),
                            p.on_accent,
                        );
                    }
                    painter.text(
                        thumb.left_bottom() + vec2(2.0, 8.0),
                        Align2::LEFT_TOP,
                        t!(look.label()),
                        FontId::new(size::BODY, FontFamily::Name(theme::SEMIBOLD.into())),
                        p.text,
                    );
                    let about = painter.layout(
                        t!(look.about()).to_string(),
                        FontId::proportional(size::XS),
                        p.weak,
                        rect.width() - 4.0,
                    );
                    painter.galley(thumb.left_bottom() + vec2(2.0, 27.0), about, p.weak);
                    if resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                        && !on
                    {
                        self.look = *look;
                        theme::set_look(&ctx, *look);
                        settings::set("look", serde_json::json!(look.key()));
                        self.sync_race3d_ui();
                    }
                }
            });
            ui.add_space(gap);
        }
    }

    /// The sky-and-decorations switch.
    pub(crate) fn background_toggle(&mut self, ui: &mut egui::Ui) {
        if ui
            .tick(&mut self.mascot, t!("Sky and decorations behind the pages"))
            .changed()
        {
            settings::set("mascot", serde_json::json!(self.mascot));
        }
    }

    /// Where chibi Seiun Sky goes.
    pub(crate) fn chibi_picker(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            chibi(ui, 0, 64.0);
            ui.vertical(|ui| {
                let options = [
                    (
                        theme::Chibi::Everywhere,
                        "Everywhere",
                        "On Home, on empty pages, and small beside every page title",
                    ),
                    (
                        theme::Chibi::Home,
                        "Home and empty pages",
                        "Beside Home's welcome, and on pages with nothing to show yet",
                    ),
                    (theme::Chibi::Off, "Off", "Nowhere"),
                ];
                if let Some(c) = big_choice(ui, theme::chibi(), &options) {
                    theme::use_chibi(c);
                    settings::set("chibi", serde_json::json!(c.key()));
                }
            });
        });
    }

    fn settings_appearance(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let ctx = ui.ctx().clone();
        setting_row(
            ui,
            "Language",
            "The language of the app's labels and messages.",
            |ui| {
                self.language_picker(ui);
            },
        );
        setting_row(ui, "Mode", "", |ui| self.mode_picker(ui));
        setting_row(
            ui,
            "Theme",
            "The accent colour of buttons and highlights, and the background. Click one to try it.",
            |ui| self.theme_picker(ui),
        );
        setting_row(ui, "Background", "", |ui| {
            self.background_toggle(ui);
            ui.label(
                RichText::new(t!(
                    "The theme's gradient, clouds, petals, stars or rails. Ink has none."
                ))
                .size(size::SM)
                .color(p.weak),
            );
        });
        setting_row(
            ui,
            "Seiun Sky",
            "Chibi Seiun Sky, the app's mascot. She's only drawn where nothing else is, so she never covers your data.",
            |ui| self.chibi_picker(ui),
        );
        setting_row(
            ui,
            "Size",
            "Makes everything bigger or smaller, text and all. Ctrl+plus and Ctrl+minus do the same for this session.",
            |ui| {
                ui.horizontal(|ui| {
                    let mut scale = self.ui_scale;
                    ui.spacing_mut().slider_width = 240.0;
                    let slider = egui::Slider::new(&mut scale, theme::UI_SCALE)
                        .step_by(0.05)
                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.0));
                    let r = ui.add(slider);
                    // Apply when the drag ends, so the slider doesn't move under the mouse.
                    if r.changed() {
                        self.ui_scale = scale;
                    }
                    if (r.drag_stopped() || (r.changed() && !r.dragged()))
                        && (ctx.zoom_factor() - self.ui_scale).abs() > 0.001
                    {
                        ctx.set_zoom_factor(self.ui_scale);
                        settings::set("ui_scale", serde_json::json!(self.ui_scale));
                    }
                    if (self.ui_scale - 1.0).abs() > 0.001
                        && ui.button(t!("Reset to 100%")).clicked()
                    {
                        self.ui_scale = 1.0;
                        ctx.set_zoom_factor(1.0);
                        settings::set("ui_scale", serde_json::json!(1.0));
                    }
                });
            },
        );
        setting_row(
            ui,
            "Density",
            "How much space there is between things.",
            |ui| {
                let options = [
                    (false, "Comfortable", "Roomier, easier to read"),
                    (true, "Compact", "Tighter spacing, more on screen"),
                ];
                if let Some(c) = big_choice(ui, self.compact, &options) {
                    self.compact = c;
                    theme::set_compact(&ctx, c);
                    settings::set(
                        "density",
                        serde_json::json!(if c { "compact" } else { "comfortable" }),
                    );
                }
            },
        );
        setting_row(
            ui,
            "Navigation",
            "Choose which tabs appear in the top bar. Home is always shown.",
            |ui| {
                let mut show_collection = !self.hidden_tabs.contains("collection");
                let mut show_gallery = !self.hidden_tabs.contains("card_gallery");
                let mut show_career = !self.hidden_tabs.contains("career");
                let mut show_ask = !self.hidden_tabs.contains("ask");
                let mut show_music = !self.hidden_tabs.contains("music");
                let mut show_live = !self.hidden_tabs.contains("live");

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = vec2(16.0, 6.0);
                    if ui
                        .tick(&mut show_collection, t!("📚 Collection"))
                        .on_hover_text(t!("Show or hide the Collection tab"))
                        .changed()
                    {
                        self.set_tab_hidden("collection", !show_collection);
                    }
                    if ui
                        .tick(&mut show_gallery, t!("📖 Encyclopedia"))
                        .on_hover_text(t!("Show or hide the Encyclopedia tab"))
                        .changed()
                    {
                        self.set_tab_hidden("card_gallery", !show_gallery);
                    }
                    if ui
                        .tick(&mut show_career, t!("🏇 Career"))
                        .on_hover_text(t!("Show or hide the Career tab"))
                        .changed()
                    {
                        self.set_tab_hidden("career", !show_career);
                    }
                    if ui
                        .tick(&mut show_ask, t!("💬 Ask"))
                        .on_hover_text(t!("Show or hide the Ask tab"))
                        .changed()
                    {
                        self.set_tab_hidden("ask", !show_ask);
                    }
                    if ui
                        .tick(&mut show_music, t!("🎵 Music"))
                        .on_hover_text(t!(
                            "Show or hide the Music tab (when Game audio is enabled)"
                        ))
                        .changed()
                    {
                        self.set_tab_hidden("music", !show_music);
                    }
                    if ui
                        .tick(&mut show_live, t!("🎬 Live"))
                        .on_hover_text(t!(
                            "Show or hide the Live tab (when Winning Live viewer is enabled)"
                        ))
                        .changed()
                    {
                        self.set_tab_hidden("live", !show_live);
                    }
                });
                ui.label(RichText::new(t!("Home is always shown as a safe default. Hidden tabs can still be accessed via shortcuts.")).size(size::SM).color(p.weak));
                ui.add_space(theme::space(theme::gap::XS));
                let mut open_pinned = self.open_pinned_tab_on_start;
                if ui
                    .tick(&mut open_pinned, t!("Open pinned tab on startup"))
                    .on_hover_text(t!(
                        "Start UmaYu on your pinned favorite tab instead of Home"
                    ))
                    .changed()
                {
                    self.set_open_pinned_tab_on_start(open_pinned);
                }
                ui.horizontal(|ui| {
                match self.pinned_tab {
                    Some(pinned) => {
                        let (icon, label, _) = pinned.info();
                        let is_hidden = self.is_tab_hidden(pinned)
                            || (pinned == Tab::Music && !self.gameaudio.enabled)
                            || (pinned == Tab::Live && !self.gamelive.enabled);
                        let pin_desc = if is_hidden {
                            tf!("Pinned tab: {0} {1} (Currently hidden — Home will open on startup)", icon, t!(label))
                        } else {
                            tf!("Pinned tab: {0} {1}", icon, t!(label))
                        };
                        ui.label(RichText::new(pin_desc).size(size::SM));
                        if ui.button(t!("Unpin")).clicked() {
                            self.set_pinned_tab(None);
                        }
                    }
                    None => {
                        ui.label(RichText::new(t!("No pinned tab. Right-click any tab in the top bar to pin it.")).size(size::SM).color(p.weak));
                    }
                }
            });
            },
        );
        heading(ui, "System tray & Startup");
        setting_row(
            ui,
            "System tray",
            "The UmaYu icon in the Windows system tray: quick playback controls, and closing the window can hide the app instead of quitting.",
            |ui| {
                if ui
                    .tick(
                        &mut self.tray_enabled,
                        t!("Show the UmaYu icon in the system tray"),
                    )
                    .on_hover_text(t!(
                        "Show the UmaYu icon in the system tray: quick playback controls, and music keeps playing when the window is hidden."
                    ))
                    .changed()
                {
                    crate::settings::set("tray_enabled", serde_json::json!(self.tray_enabled));
                    if self.tray_enabled {
                        if self.tray.is_none() {
                            self.init_tray(ui.ctx());
                        }
                        if let Some(tray) = self.tray.as_ref() {
                            tray.set_visible(true);
                        }
                    } else if let Some(tray) = self.tray.as_ref() {
                        tray.set_visible(false);
                    }
                }
                ui.add_space(6.0);
                ui.label(RichText::new(t!("When closing the window")).size(size::SM));
                let mut behavior = self.close_behavior;
                for (value, label) in [
                    (crate::tray::CloseBehavior::Ask, t!("Ask every time")),
                    (
                        crate::tray::CloseBehavior::HideToTray,
                        t!("Hide to system tray"),
                    ),
                    (
                        crate::tray::CloseBehavior::ExitApp,
                        t!("Exit app completely"),
                    ),
                ] {
                    if ui.radio_value(&mut behavior, value, label).changed() {
                        self.remember_close_behavior(value);
                        if value == crate::tray::CloseBehavior::HideToTray && !self.tray_enabled {
                            self.tray_enabled = true;
                            crate::settings::set("tray_enabled", serde_json::json!(true));
                            if self.tray.is_none() {
                                self.init_tray(ui.ctx());
                            }
                            if let Some(tray) = self.tray.as_ref() {
                                tray.set_visible(true);
                            }
                        }
                    }
                }
                if !self.tray_enabled {
                    ui.label(
                        RichText::new(t!(
                            "The tray icon is off, so closing the window cannot hide UmaYu until it is turned on above."
                        ))
                        .size(size::SM)
                        .color(theme::pal(ui).warn),
                    );
                }
            },
        );
        setting_row(
            ui,
            "Windows startup",
            "Open UmaYu hidden in the system tray when you sign in to Windows: the schedule keeps refreshing and the daily notification arrives without a window opening.",
            |ui| {
                let mut on = self.autostart_background;
                if ui
                    .tick(&mut on, t!("Run in background when Windows starts"))
                    .on_hover_text(t!(
                        "Registers a per-user Windows startup entry (no administrator rights) that opens UmaYu in the tray at sign-in."
                    ))
                    .changed()
                {
                    let outcome = if on {
                        std::env::current_exe()
                            .map_err(|e| e.to_string())
                            .and_then(|exe| crate::win32::startup_registry_set(&exe))
                    } else {
                        crate::win32::startup_registry_remove()
                    };
                    match outcome {
                        Ok(()) => {
                            self.autostart_background = on;
                            crate::settings::set("autostart_background", serde_json::json!(on));
                            self.toast(
                                if on {
                                    t!("UmaYu will open in the system tray when Windows starts.")
                                } else {
                                    t!("UmaYu will no longer open when Windows starts.")
                                },
                                ToastKind::Success,
                            );
                        }
                        Err(e) => self.toast(
                            tf!("Couldn't update the Windows startup entry: {}", e),
                            ToastKind::Error,
                        ),
                    }
                }
                // What Windows actually holds, so a stale path after moving the exe is visible.
                let registered = match crate::win32::startup_registry_read() {
                    Some(command) => tf!("Registered command: {}", command),
                    None => t!("No startup entry registered.").to_string(),
                };
                ui.label(RichText::new(registered).size(size::XS).color(p.weak));
                if crate::win32::startup_task_manager_disabled() {
                    let _ = badge(ui, t!("Disabled in Windows Startup Apps"), p.warn);
                    ui.label(
                        RichText::new(t!(
                            "Windows is holding this entry off: turn UmaYu on in Settings → Apps → Startup, or switch it off and on here."
                        ))
                        .size(size::XS)
                        .color(p.warn),
                    );
                }
                ui.label(
                    RichText::new(t!(
                        "The tray icon stays visible, so UmaYu can be opened or quit while it runs without a window."
                    ))
                    .size(size::XS)
                    .color(p.weak),
                );
            },
        );
        self.settings_window_layout(ui);
        let p = pal(ui);
        heading(ui, "Advanced (Developer mode)");
        card(ui, |ui| {
            let mut dev = crate::settings::developer_mode();
            ui.horizontal_wrapped(|ui| {
                if ui.checkbox(&mut dev, t!("Developer mode")).changed() {
                    crate::settings::set_developer_mode(dev);
                    if dev {
                        self.toast(t!("Developer mode enabled."), ToastKind::Info);
                    } else if self.stop_developer_race3d() {
                        self.toast(
                            t!("Developer mode turned off and Race 3D stopped."),
                            ToastKind::Info,
                        );
                    } else {
                        self.toast(t!("Developer mode turned off."), ToastKind::Info);
                    }
                }
                let _ = badge(ui, t!("Developer"), p.warn);
            });
            ui.label(
                RichText::new(t!(
                    "Enable to reveal experimental developer features such as 3D Race Simulation (UmaYuLive) in Race sim."
                ))
                .size(size::XS)
                .color(p.weak),
            );
        });
    }

    /// The Window & Monitor Layout section of Appearance: what the engine detects, how it should
    /// arrange the windows, and a manual re-arrange. Every control saves immediately, like the
    /// rest of Settings, and the engine reacts on the next frame.
    fn settings_window_layout(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        heading(ui, "Window & Monitor Layout");

        // Built as an owned snapshot first: the topology is cached by the manager, so no display
        // is enumerated on the UI thread while this frame draws.
        let mut displays: Vec<(String, bool, Vec<(&'static str, Color32)>)> = Vec::new();
        for monitor in &self.window_layout.topology().monitors {
            let mut roles: Vec<(&'static str, Color32)> = Vec::new();
            if let Some(plan) = self.window_layout.plan() {
                if plan.app_monitor_index == monitor.index {
                    roles.push(("UmaYu", p.accent));
                }
                if plan.live_monitor_index == Some(monitor.index) {
                    roles.push(("3D Stage", p.good));
                }
                if crate::settings::developer_mode() && plan.race_monitor_index == Some(monitor.index) {
                    roles.push(("Race 3D", p.gold));
                }
            }
            displays.push((
                tf!("Monitor {} · {}", monitor.index + 1, monitor.summary()),
                monitor.is_primary,
                roles,
            ));
        }

        let mut refresh = false;
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(semibold(t!("Detected displays"), size::BODY));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_btn(t!("↻ Refresh"))
                        .on_hover_text(t!("Re-detect the connected displays now"))
                        .clicked()
                    {
                        refresh = true;
                    }
                });
            });
            ui.add_space(theme::space(theme::gap::XS));
            for (summary, primary, roles) in &displays {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(format!("🖥 {summary}")).size(size::SM));
                    if *primary {
                        let _ = badge(ui, t!("Primary"), p.good);
                    }
                    for (role, color) in roles {
                        let _ = badge(ui, t!(*role), *color);
                    }
                });
            }
        });
        if refresh {
            self.window_layout.refresh_topology();
        }

        setting_row(
            ui,
            "Auto-arrange",
            "Automatically arrange UmaYu, the 3D windows and the control windows when a 3D session opens, closes or changes mode. A window you drag yourself is always left where you put it.",
            |ui| {
                let mut on = self.window_layout.config().auto_arrange;
                if ui
                    .tick(
                        &mut on,
                        t!("Automatically arrange UmaYu, 3D windows and control pop-ups"),
                    )
                    .changed()
                {
                    self.window_layout.set_auto_arrange(on);
                }
            },
        );
        setting_row(
            ui,
            "Layout",
            "How the displays are used when a 3D session opens.",
            |ui| {
                let options = [
                    (
                        LayoutStrategy::Auto,
                        "Auto (Smart)",
                        "Adapts to the number of displays, the resolution, the DPI and the aspect ratio",
                    ),
                    (
                        LayoutStrategy::CinemaFocus,
                        "Cinema Focus",
                        "Gives the 3D stage as much room as possible, with the controls beside or below it",
                    ),
                    (
                        LayoutStrategy::SideBySide,
                        "Side by Side",
                        "Keeps UmaYu and the 3D stage visible at the same time",
                    ),
                    (
                        LayoutStrategy::MultiMonitorDedicated,
                        "Multi-Monitor",
                        "Puts the 3D stage on a secondary landscape display and UmaYu on another",
                    ),
                ];
                if let Some(picked) = big_choice(ui, self.window_layout.config().strategy, &options)
                {
                    self.window_layout.set_strategy(picked);
                }
                if self.window_layout.config().strategy == LayoutStrategy::MultiMonitorDedicated
                    && self.window_layout.topology().topology_class == TopologyClass::SingleMonitor
                {
                    ui.label(
                        RichText::new(t!(
                            "Only one display is connected, so this arranges like Auto until a second display is plugged in."
                        ))
                        .size(size::SM)
                        .color(p.weak),
                    );
                }
            },
        );
        let multi = self.window_layout.topology().topology_class.is_multi();
        setting_row(
            ui,
            "3D display",
            "Which display hosts the Live 3D and Race 3D windows when more than one is connected.",
            |ui| {
                ui.add_enabled_ui(multi, |ui| {
                    let monitors = &self.window_layout.topology().monitors;
                    let current = self.window_layout.config().preferred_stage_monitor.clone();
                    let auto_label = t!("Auto (secondary display)").to_string();
                    let selected = match &current {
                        PreferredStageMonitor::Auto => auto_label.clone(),
                        PreferredStageMonitor::Device(device) => monitors
                            .iter()
                            .find(|monitor| &monitor.device_name == device)
                            .map(|monitor| {
                                tf!("Monitor {} · {}", monitor.index + 1, monitor.summary())
                            })
                            .unwrap_or_else(|| auto_label.clone()),
                    };
                    let mut picked = current.clone();
                    egui::ComboBox::from_id_salt("window_layout_stage_monitor")
                        .selected_text(RichText::new(selected).size(size::SM))
                        .width(260.0)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(
                                    matches!(picked, PreferredStageMonitor::Auto),
                                    auto_label,
                                )
                                .clicked()
                            {
                                picked = PreferredStageMonitor::Auto;
                            }
                            for monitor in monitors {
                                let on = picked.device() == Some(monitor.device_name.as_str());
                                let label =
                                    tf!("Monitor {} · {}", monitor.index + 1, monitor.summary());
                                if ui.selectable_label(on, label).clicked() {
                                    picked =
                                        PreferredStageMonitor::Device(monitor.device_name.clone());
                                }
                            }
                        });
                    if picked != current {
                        self.window_layout.set_preferred_stage_monitor(picked);
                    }
                });
            },
        );
        if ui
            .add(primary_button(ui, "⊞ Arrange windows now", size::BODY))
            .on_hover_text(t!(
                "Move UmaYu, the 3D windows and the control windows into the planned layout right now"
            ))
            .clicked()
        {
            self.arrange_windows_now();
        }
    }

    fn settings_data(&mut self, ui: &mut egui::Ui, close: &mut bool) {
        let p = pal(ui);
        // Measure the banner cache when this page opens (off the UI thread), not every frame.
        if self.settings.banner_stats_page != Some(SettingsPage::Data) {
            self.event_banners.refresh_stats();
            self.settings.banner_stats_page = Some(SettingsPage::Data);
        }
        let day = |s: &Option<String>| {
            s.as_deref()
                .map(|b| b[..10.min(b.len())].to_string())
                .unwrap_or_else(|| t!("unknown").into())
        };
        heading(ui, "Champions Meeting schedule");
        ui.label(
            RichText::new(t!(
                "Official dates, race conditions and the skills that won't activate come from the game's news on umamusume.com. Umalator (umalator.app) gives the exact course and estimates the events not announced yet."
            ))
            .size(size::SM)
            .color(p.weak),
        );
        ui.add_space(4.0);
        let mut on = crate::live::enabled();
        if ui
            .tick(
                &mut on,
                t!("Fetch the latest schedule when the app starts (at most every 6 hours)"),
            )
            .changed()
        {
            crate::live::set_enabled(on);
        }
        let now = crate::live::now();
        let source_line = |ui: &mut egui::Ui, name: &str, s: Option<&crate::live::SourceStatus>| {
            ui.horizontal_wrapped(|ui| {
                ui.label(semibold(name, size::BODY));
                match s {
                    Some(s) if s.ok => {
                        ui.label(RichText::new(format!("✔ {}", s.message)).color(p.good));
                    }
                    Some(s) => {
                        ui.label(RichText::new(format!("✖ {}", s.message)).color(p.warn));
                    }
                    None => {
                        ui.label(RichText::new(t!("not fetched yet")).color(p.weak));
                    }
                }
                if let Some(t) = s.and_then(|s| s.fetched_at) {
                    ui.label(
                        RichText::new(tf!("· fetched {}", crate::live::fmt_ago(now - t)))
                            .color(p.weak),
                    );
                }
            });
        };
        let data = self.live.data.clone();
        source_line(ui, "umamusume.com", data.as_ref().map(|d| &d.news));
        source_line(ui, "umalator.app", data.as_ref().map(|d| &d.umalator));
        ui.horizontal(|ui| {
            if self.live.rx.is_some() {
                ui.spinner();
                ui.label(RichText::new(t!("Checking…")).color(p.weak));
            } else if ui
                .add(egui::Button::new(t!("🔄 Refresh now")).min_size(vec2(0.0, 30.0)))
                .on_hover_text(t!("Fetch the news and Umalator's presets again"))
                .clicked()
            {
                self.refresh_live(true);
            }
            if let Some(d) = &data {
                ui.label(
                    RichText::new(tf!(
                        "Last checked {}.",
                        crate::live::fmt_ago(now - d.checked_at)
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );
            }
        });
        // --- Daily schedule notifications & timezone -----------------------
        heading(ui, "Daily schedule notifications");
        ui.label(
            RichText::new(t!(
                "One Windows 11 notification a day at the time you pick, listing what starts, ends and is live today, with the Global server's UTC time beside your own."
            ))
            .size(size::SM)
            .color(p.weak),
        );
        ui.add_space(4.0);
        let mut daily_on = crate::notifications::daily_enabled();
        if ui
            .tick(
                &mut daily_on,
                t!("Enable the daily Windows 11 schedule notification"),
            )
            .changed()
        {
            crate::notifications::set_daily_enabled(daily_on);
        }
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(t!(
                    "It is posted while UmaYu runs; Windows startup keeps that true after a restart."
                ))
                .size(size::XS)
                .color(p.weak),
            );
            if ui.small_btn(t!("Startup settings")).clicked() {
                self.open_settings(SettingsPage::Appearance);
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.label(semibold(t!("Send at"), size::BODY));
            let mut hour = crate::notifications::daily_hour();
            let mut minute = crate::notifications::daily_minute();
            let before = (hour, minute);
            egui::ComboBox::from_id_salt("notif_hour")
                .selected_text(RichText::new(format!("{hour:02}")).size(size::SM))
                .width(58.0)
                .show_ui(ui, |ui| {
                    for h in 0..24u32 {
                        ui.selectable_value(&mut hour, h, format!("{h:02}"));
                    }
                });
            ui.label(":");
            egui::ComboBox::from_id_salt("notif_minute")
                .selected_text(RichText::new(format!("{minute:02}")).size(size::SM))
                .width(58.0)
                .show_ui(ui, |ui| {
                    for m in (0..60u32).step_by(5) {
                        ui.selectable_value(&mut minute, m, format!("{m:02}"));
                    }
                });
            if (hour, minute) != before {
                crate::notifications::set_daily_hour(hour);
                crate::notifications::set_daily_minute(minute);
            }
            // The same moment on the Global server's clock, so the two can be compared directly.
            let offset = crate::time_sync::user_tz_offset_mins();
            let utc = (hour as i32 * 60 + minute as i32 - offset).rem_euclid(24 * 60);
            ui.label(
                RichText::new(tf!(
                    "= {}:{} UTC (Global server time)",
                    format!("{:02}", utc / 60),
                    format!("{:02}", utc % 60)
                ))
                .size(size::SM)
                .color(p.weak),
            );
        });
        setting_row(
            ui,
            "Timezone",
            "The clock every time in UmaYu is shown in — Coming up, cards and the notification. Auto asks a public IP-timezone service and caches the answer for a day; it sends no account or device data.",
            |ui| {
                let current = crate::time_sync::tz_mode();
                if let Some(mode) = big_choice(
                    ui,
                    current,
                    &[
                        (
                            crate::time_sync::TzMode::Auto,
                            "Auto (Internet)",
                            "Detect the timezone from the network, so a wrong PC setting cannot shift the clock",
                        ),
                        (
                            crate::time_sync::TzMode::Manual,
                            "Manual UTC offset",
                            "Set the offset yourself, for a VPN or when the lookup is blocked",
                        ),
                        (
                            crate::time_sync::TzMode::System,
                            "System (Windows)",
                            "Use this PC's own Windows timezone, daylight saving included",
                        ),
                    ],
                ) {
                    crate::time_sync::set_tz_mode(mode);
                }
                if crate::time_sync::tz_mode() == crate::time_sync::TzMode::Manual {
                    let mut offset = crate::time_sync::manual_offset_mins();
                    let before = offset;
                    egui::ComboBox::from_id_salt("notif_manual_offset")
                        .selected_text(RichText::new(crate::live::tz_label(offset)).size(size::SM))
                        .width(120.0)
                        .show_ui(ui, |ui| {
                            let mut mins = -12 * 60;
                            while mins <= 14 * 60 {
                                ui.selectable_value(&mut offset, mins, crate::live::tz_label(mins));
                                mins += 15;
                            }
                        });
                    if offset != before {
                        crate::time_sync::set_manual_offset_mins(offset);
                    }
                }
                ui.horizontal_wrapped(|ui| {
                    if self.time_sync.busy() {
                        ui.spinner();
                    }
                    ui.label(
                        RichText::new(crate::time_sync::user_tz_label())
                            .size(size::SM)
                            .color(p.text),
                    );
                    ui.label(
                        RichText::new(tf!("Clock: {}", self.time_sync.status_line()))
                            .size(size::SM)
                            .color(p.weak),
                    );
                    if ui
                        .add(egui::Button::new(t!("↻ Sync now")))
                        .on_hover_text(t!("Re-sync the clock and re-detect the timezone right now"))
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.time_sync.sync_now(Some(ctx.clone()));
                        crate::time_sync::invalidate_offset();
                        self.time_sync.detect_tz_now(Some(ctx));
                    }
                });
            },
        );
        let preview = self.notifications.preview.clone();
        let delivering = self.notifications.delivering();
        let last = self.notifications.last_result.clone();
        setting_row(
            ui,
            "Today's notification",
            "Exactly what the next notification will say: the day's top items, one line each.",
            |ui| match preview.as_ref() {
                Some(digest) => {
                    ui.label(semibold(&digest.title, size::BODY));
                    for line in &digest.lines {
                        ui.label(RichText::new(line).size(size::SM).color(p.text));
                    }
                    ui.label(
                        RichText::new(&digest.attribution)
                            .size(size::SM)
                            .color(p.weak),
                    );
                }
                None => {
                    ui.label(
                        RichText::new(t!("Nothing to show yet."))
                            .size(size::SM)
                            .color(p.weak),
                    );
                }
            },
        );
        ui.horizontal_wrapped(|ui| {
            if delivering {
                ui.spinner();
                ui.label(RichText::new(t!("Sending…")).color(p.weak));
            } else if ui
                .add(egui::Button::new(t!("🔔 Send test notification")))
                .on_hover_text(t!(
                    "Post today's schedule to the Windows notification centre now"
                ))
                .clicked()
            {
                let ctx = ui.ctx().clone();
                self.send_test_notification(&ctx);
            }
            match &last {
                Some(Ok(msg)) => {
                    ui.label(
                        RichText::new(format!("✔ {msg}"))
                            .size(size::SM)
                            .color(p.good),
                    );
                }
                Some(Err(err)) => {
                    ui.label(
                        RichText::new(format!("✖ {err}"))
                            .size(size::SM)
                            .color(p.bad),
                    );
                }
                None => {}
            }
        });
        ui.add_space(6.0);
        setting_row(
            ui,
            "Event banners cache",
            "The official announcement artwork Home's \"Coming up\" cards show, kept as compressed WebP in %APPDATA%\\UmaYu\\cache\\event_banners so it loads instantly next time.",
            |ui| {
                let stats = self.event_banners.stats();
                let empty = stats.file_count == 0;
                ui.horizontal_wrapped(|ui| {
                    let label = if empty {
                        t!("Empty").to_string()
                    } else {
                        tf!(
                            "{} images · {}",
                            stats.file_count,
                            crate::gamelive::format_byte_size(stats.total_bytes)
                        )
                    };
                    ui.label(RichText::new(label).size(size::SM).color(p.weak))
                        .on_hover_text(
                            crate::event_banners::cache_dir()
                                .map(|d| d.display().to_string())
                                .unwrap_or_default(),
                        );
                    if ui
                        .add_enabled(!empty, egui::Button::new(t!("🗑 Clear banner cache")))
                        .on_hover_text(t!("Delete every cached banner image"))
                        .clicked()
                    {
                        match self.event_banners.clear_cache() {
                            Ok(freed) => self.toast(
                                tf!(
                                    "Cleared {} cached banner images ({}).",
                                    freed.file_count,
                                    crate::gamelive::format_byte_size(freed.total_bytes)
                                ),
                                ToastKind::Success,
                            ),
                            Err(err) => self.toast(err, ToastKind::Warn),
                        }
                    }
                    if ui
                        .button(t!("📂 Open folder"))
                        .on_hover_text(t!("Open the banner cache folder in Windows Explorer"))
                        .clicked()
                        && let Err(err) = crate::event_banners::EventBannerCache::open_cache_dir()
                    {
                        self.toast(err, ToastKind::Warn);
                    }
                });
            },
        );
        heading(ui, "Game data");
        setting_row(
            ui,
            "uma.guide",
            "Every uma, support card, skill, race and event on the Global server.",
            |ui| {
                ui.label(tf!(
                    "Built {} · {} umas · {} support cards · {} skills · {} races",
                    day(&self.kb.built),
                    self.kb.umas.len(),
                    self.kb.cards.len(),
                    self.kb.skills.len(),
                    self.kb.races.len()
                ));
                if let Some(e) = &self.kb.error {
                    ui.label(RichText::new(format!("⚠ {e}")).color(p.warn));
                }
            },
        );
        setting_row(
            ui,
            "Umalator",
            "The race simulator's skills and courses, and its Champions Meeting presets (Moomoolator, umalator.app).",
            |ui| {
                ui.label(tf!(
                    "Built {} · {} courses · {} event presets",
                    day(&self.kb.umalator_built),
                    self.kb.umalator_courses.len(),
                    self.kb.umalator_presets.len()
                ));
            },
        );
        setting_row(ui, "Meta sheet", "", |ui| match &self.kb.pvp_meta {
            Some(m) => {
                ui.label(tf!("Read {} · community opinion, not game data", m.fetched));
                ui.label(RichText::new(&m.authors).size(size::SM).color(p.weak));
            }
            None => {
                _ = ui.label(
                    RichText::new(t!(
                        "Not downloaded (knowledge/data/pvp_meta.json is missing)."
                    ))
                    .color(p.warn),
                )
            }
        });
        setting_row(
            ui,
            "Skill tier list",
            "The community skills spreadsheet's Team Trials and Champions Meeting tiers, shown on skills and used by the Rating auto-pick.",
            |ui| match &self.kb.skill_tiers {
                Some(t) => {
                    ui.label(tf!(
                        "Sheet updated {} · {} skills · community opinion, not game data",
                        t.sheet_updated,
                        t.len()
                    ))
                    .on_hover_text(format!("{}\n\n{}", t.caveat, t.source));
                    ui.label(RichText::new(&t.authors).size(size::SM).color(p.weak));
                }
                None => {
                    _ = ui.label(
                        RichText::new(t!(
                            "Not downloaded (knowledge/data/skill_tiers.json is missing)."
                        ))
                        .color(p.warn),
                    )
                }
            },
        );
        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(semibold(
                    t!("🧪 Recommended decks & Inheritance (Beta)"),
                    size::BODY,
                ));
                ui.add_space(4.0);
                badge(ui, t!("Beta"), p.accent);
            });
            ui.add_space(2.0);
            ui.label(
                RichText::new(t!(
                    "Recommended decks and Inheritance in the Encyclopedia are currently in Beta. Both advisors run only when you ask; simulation scoring, spark plans, and AI suggestions are still being tuned."
                ))
                .size(size::SM)
                .color(p.weak),
            );
        });
        ui.add_space(theme::space(theme::gap::XS));
        self.umamoe_settings(ui);
        heading(ui, "Refreshing it");
        ui.label(
            RichText::new(t!("Install Python 3, then run one of these in PowerShell from the UmaYu folder, and press 🔄 Reload (F5). The meta sheet changes most often."))
                .size(size::SM)
                .color(p.weak),
        );
        ui.add_space(4.0);
        command_line(ui, "python -I -X utf8 tools\\update_knowledge.py");
        command_line(
            ui,
            "python -I -X utf8 tools\\update_knowledge.py --only meta",
        );
        heading(ui, "Advanced");
        ui.horizontal(|ui| {
            if ui.add(egui::Button::new(t!("📝 Browse notes and data files")).min_size(vec2(0.0, 30.0))).on_hover_text(t!("Read the markdown files in this folder: insights, plans, results, your roster files and the knowledge notes")).clicked() {
                self.open_notes();
                *close = true;
            }
            if let Some(root) = &self.root
                && ui.add(egui::Button::new(t!("📂 Open the game data folder")).min_size(vec2(0.0, 30.0))).clicked()
            {
                let _ = std::process::Command::new("explorer").arg(root.join("knowledge").join("data")).spawn();
            }
        });
    }

    fn umamoe_settings(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        setting_row(
            ui,
            "uma.moe API",
            "Optional key for uma.moe's inheritance API. Public versioned resources sync without a key; the key is stored only in the Windows Credential Vault (DPAPI) and never written to settings.json. Environment fallback: UMA_MOE_API_KEY.",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(self.umamoe.key_source_label())
                            .size(size::SM)
                            .color(if self.umamoe.saved_key.is_some() {
                                p.good
                            } else {
                                p.weak
                            }),
                    );
                    if let Some(hint) = self.umamoe.masked_hint() {
                        ui.label(
                            RichText::new(hint)
                                .size(size::SM)
                                .color(p.weak)
                                .monospace(),
                        );
                    }
                });
                if let Some(err) = self.umamoe.key_error.clone() {
                    ui.label(RichText::new(format!("⚠ {err}")).size(size::SM).color(p.warn));
                }
                let (_, enter_save) = crate::ask::secret_input_row(
                    ui,
                    "umamoe_api_key_input",
                    t!("Paste your uma.moe API key"),
                    &mut self.umamoe.key_input,
                    &mut self.umamoe.key_revealed,
                    &mut self.umamoe.key_revealed_until,
                );
                ui.horizontal(|ui| {
                    let save_clicked = ui
                        .button(t!("💾 Save key"))
                        .on_hover_text(t!("Encrypt the key with DPAPI and store it in vault.dat"))
                        .clicked();
                    if save_clicked || (enter_save && !self.umamoe.key_input.trim().is_empty()) {
                        match self.umamoe.save_key() {
                            Ok(()) => {
                                crate::ask::clear_text_edit_undoer(
                                    ui.ctx(),
                                    "umamoe_api_key_input",
                                );
                                self.toast(
                                    t!("Saved the uma.moe API key in encrypted vault.dat."),
                                    ToastKind::Success,
                                );
                            }
                            Err(err) => self.toast(err, ToastKind::Warn),
                        }
                    }
                    if (self.umamoe.saved_key.is_some()
                        || crate::ai_security::vault_has_umamoe_key())
                        && ui
                            .button(t!("Forget saved key"))
                            .on_hover_text(t!("Remove the uma.moe API key from vault.dat"))
                            .clicked()
                    {
                        match self.umamoe.clear_key() {
                            Ok(()) => {
                                crate::ask::clear_text_edit_undoer(
                                    ui.ctx(),
                                    "umamoe_api_key_input",
                                );
                                self.toast(
                                    t!("Forgot the saved uma.moe API key."),
                                    ToastKind::Success,
                                );
                            }
                            Err(err) => self.toast(err, ToastKind::Warn),
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if self.umamoe.syncing {
                        ui.spinner();
                        ui.label(RichText::new(t!("Syncing…")).color(p.weak));
                    } else if ui
                        .add(egui::Button::new(t!("🔌 Verify & Sync")))
                        .on_hover_text(t!(
                            "Fetch the versioned uma.moe resources, verify the key when set, and refresh the 24-hour cache"
                        ))
                        .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.umamoe.start_verify_and_sync(&ctx, true);
                    }
                    if ui
                        .button(t!("↻ Refresh cache stats"))
                        .on_hover_text(t!("Re-read the uma.moe cache size from disk"))
                        .clicked()
                    {
                        self.umamoe.cache_info = crate::umamoe::cache_info();
                    }
                    if ui
                        .button(t!("🗑 Clear cache"))
                        .on_hover_text(t!("Delete every cached uma.moe resource file"))
                        .clicked()
                    {
                        match crate::umamoe::clear_cache() {
                            Ok(()) => {
                                self.umamoe.snapshot = None;
                                self.umamoe.cache_info = crate::umamoe::cache_info();
                                self.toast(
                                    t!("Cleared the uma.moe cache."),
                                    ToastKind::Success,
                                );
                            }
                            Err(err) => self.toast(err, ToastKind::Warn),
                        }
                    }
                    crate::ui_util::web_link(ui, "🌐 uma.moe", "https://uma.moe");
                });
                let info = self.umamoe.cache_info.clone();
                let cache_line = if info.files == 0 {
                    t!("No cached uma.moe data yet.").to_string()
                } else {
                    tf!(
                        "{} cached files · {}",
                        info.files,
                        crate::gamelive::format_byte_size(info.bytes)
                    )
                };
                ui.label(RichText::new(cache_line).size(size::SM).color(p.weak));
                if let Some((note, ok)) = self.umamoe.verify_note.clone() {
                    ui.label(
                        RichText::new(format!("{} {note}", if ok { "✔" } else { "✖" }))
                            .size(size::SM)
                            .color(if ok { p.good } else { p.warn }),
                    );
                }
                ui.label(
                    RichText::new(t!(
                        "Public resources (character, affinity, factors) sync without a key. The API key is optional and only used for inheritance candidate queries."
                    ))
                    .size(size::XS)
                    .color(p.weak),
                );
            },
        );
    }

    pub(crate) fn gameaudio_music_prefs(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        setting_row(
            ui,
            "Output device",
            "Choose default audio playback output device for Music.",
            |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        let current_label = if self.gameaudio.output_device.is_empty() {
                            t!("System default (auto)").to_string()
                        } else {
                            self.gameaudio.output_device.clone()
                        };

                        let mut selected = self.gameaudio.output_device.clone();
                        egui::ComboBox::from_id_salt("gameaudio_output_device_combo")
                            .selected_text(RichText::new(&current_label).size(size::SM))
                            .width(280.0)
                            .truncate()
                            .show_ui(ui, |ui| {
                                let is_def = selected.is_empty();
                                if ui.selectable_label(is_def, t!("System default (auto)")).clicked() {
                                    selected = String::new();
                                }
                                for dev in &self.gameaudio.output_devices {
                                    let is_sel = selected == *dev;
                                    if ui.selectable_label(is_sel, dev).clicked() {
                                        selected = dev.clone();
                                    }
                                }
                            })
                            .response
                            .on_hover_text(t!(
                                "Music plays through the selected device instead of the Windows default. Headphones must be connected and active to appear in the list."
                            ));

                        if selected != self.gameaudio.output_device {
                            self.gameaudio.set_output_device(selected);
                        }

                        if ui
                            .button(t!("🔄 Rescan"))
                            .on_hover_text(t!(
                                "Rescan active audio output devices (e.g. newly plugged headphones)"
                            ))
                            .clicked()
                        {
                            self.gameaudio.refresh_output_devices();
                        }
                    });

                    let active_desc = self
                        .gameaudio
                        .active_device()
                        .unwrap_or_else(|| t!("System default"));
                    ui.label(
                        RichText::new(tf!("Active: {}", active_desc))
                            .size(size::SM)
                            .color(p.weak),
                    );
                });
            },
        );

        setting_row(
            ui,
            "Default volume",
            "Default music playback volume applied on startup.",
            |ui| {
                let p = pal(ui);
                let mut vol = self.gameaudio.volume * 100.0;
                if ui
                    .add(egui::Slider::new(&mut vol, 0.0..=300.0).suffix("%"))
                    .changed()
                {
                    self.request_set_volume(vol / 100.0);
                }
                ui.label(
                    RichText::new(t!(
                        "⚠ Volumes above 200% may cause excessive loudness and risk hearing damage."
                    ))
                    .size(size::SM)
                    .color(p.warn),
                );
            },
        );

        setting_row(
            ui,
            "Default vocal volume",
            "Default vocal volume for Music Live performers applied on startup.",
            |ui| {
                let mut vol = (self.gameaudio.live_vocal_default_volume * 100.0).round();
                if ui
                    .add(egui::Slider::new(&mut vol, 0.0..=100.0).suffix("%"))
                    .changed()
                {
                    let clamped = (vol / 100.0).clamp(0.0, 1.0);
                    self.set_live_vocal_default_volume(clamped);
                }
            },
        );
    }

    /// The `🚀 Automatic Setup & Build` card: the one-click pipeline, its live status and the
    /// advanced overrides. The manual picker and the guide below are never locked out by it.
    fn unity_live_auto_setup(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        card(ui, |ui| {
            ui.label(semibold(
                t!("🚀 Automatic Setup & Build (UmaYuLive)"),
                size::BODY,
            ));
            ui.add_space(2.0);
            ui.label(
                RichText::new(t!(
                    "Downloads the add-on kit and the pinned UmaViewer source, verifies every patch, installs the add-on and builds UmaYuLive.exe in the workspace. If a step fails, the manual route below still works."
                ))
                .size(size::SM)
                .color(p.weak),
            );
            ui.add_space(6.0);
            self.unity_live_prereq_strip(ui);
            ui.add_space(8.0);
            self.unity_setup_controls(ui);
            if self.setup.is_running() || self.setup.outcome.is_some() {
                ui.add_space(8.0);
                self.unity_setup_status(ui);
            }
            ui.add_space(6.0);
            self.unity_live_advanced_options(ui);
        });
    }

    /// The Auto-download / Prepare-only / Cancel buttons of the automatic setup.
    fn unity_setup_controls(&mut self, ui: &mut egui::Ui) {
        let running = self.setup.is_running();
        let mut build = false;
        let mut prepare = false;
        let mut cancel = false;
        ui.horizontal_wrapped(|ui| {
            let full = primary_button(ui, t!("⬇ Auto-download, Patch & Build"), size::BODY);
            if ui
                .add_enabled(!running, full)
                .on_hover_text(t!(
                    "Download, patch and compile UmaYuLive.exe with Unity in batch mode"
                ))
                .clicked()
            {
                build = true;
            }
            if ui
                .add_enabled(
                    !running,
                    egui::Button::new(t!("🔧 Prepare Unity Project Only")),
                )
                .on_hover_text(t!(
                    "Stages 1–4 only: download, patch and install the add-on, leaving the Unity project ready to open or build yourself"
                ))
                .clicked()
            {
                prepare = true;
            }
            if running
                && ui
                    .button(t!("■ Cancel"))
                    .on_hover_text(t!("Stop the running download or the Unity build"))
                    .clicked()
            {
                cancel = true;
            }
            if running {
                ui.spinner();
            }
        });
        if build {
            self.start_unity_setup(true);
        } else if prepare {
            self.start_unity_setup(false);
        }
        if cancel {
            self.setup.cancel();
        }
    }

    /// The live status of a run: stage progress, the download and clock readouts, the log tail and
    /// the result once the run ends.
    fn unity_setup_status(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let stage = self.setup.stage;
        let finished = self.setup.outcome.is_some();
        let fraction = if finished {
            1.0
        } else {
            stage.map_or(0.0, |s| {
                s.number() as f32 / installer::SetupStage::COUNT as f32
            })
        };
        let label = match (stage, &self.setup.outcome) {
            (_, Some(Ok(_))) => t!("✔ Finished").to_string(),
            (Some(stage), _) => tf!(
                "Step {}/{}: {}",
                stage.number(),
                installer::SetupStage::COUNT,
                setup_stage_label(stage)
            ),
            (None, _) => t!("Starting…").to_string(),
        };
        ui.add(
            egui::ProgressBar::new(fraction)
                .text(label)
                .animate(!finished),
        );
        ui.horizontal_wrapped(|ui| {
            if let Some((kind, bytes, total)) = self.setup.download {
                let what = match kind {
                    installer::DownloadKind::AddonKit => t!("add-on kit"),
                    installer::DownloadKind::Upstream => "UmaViewer",
                };
                let readout = if total > 0 {
                    tf!(
                        "{} · {} of {}",
                        what,
                        crate::gamelive::format_byte_size(bytes),
                        crate::gamelive::format_byte_size(total)
                    )
                } else {
                    tf!(
                        "{} · {} downloaded",
                        what,
                        crate::gamelive::format_byte_size(bytes)
                    )
                };
                ui.label(RichText::new(readout).size(size::XS).color(p.weak));
            }
            let elapsed = self
                .setup
                .elapsed
                .or_else(|| self.setup.started.map(|at| at.elapsed()));
            if let Some(elapsed) = elapsed {
                ui.label(
                    RichText::new(tf!("Elapsed {}", format_elapsed(elapsed)))
                        .size(size::XS)
                        .color(p.weak),
                );
            }
            if let Some(milestone) = self.setup.build.as_ref().and_then(|b| b.milestone) {
                ui.label(
                    RichText::new(milestone_label(milestone))
                        .size(size::XS)
                        .color(p.accent),
                );
            }
        });
        match self.setup.outcome.as_ref() {
            Some(Ok(outcome)) => {
                ui.label(
                    RichText::new(tf!(
                        "✔ Project ready: {} patches applied, {} add-on files installed.",
                        outcome.patched + outcome.already_patched,
                        outcome.addon_files
                    ))
                    .size(size::SM)
                    .color(p.good),
                );
                if let Some(exe) = outcome.built_exe.as_ref() {
                    ui.label(
                        RichText::new(exe.display().to_string())
                            .size(size::XS)
                            .color(p.weak),
                    );
                }
            }
            Some(Err(err)) => {
                ui.label(
                    RichText::new(tf!("⚠ Setup failed: {}", setup_error_text(err)))
                        .size(size::SM)
                        .color(p.bad),
                );
                ui.label(
                    RichText::new(t!(
                        "The manual route below is unaffected: build with the kit, or point Unity Live executable at an existing UmaYuLive.exe."
                    ))
                    .size(size::XS)
                    .color(p.warn),
                );
            }
            None => {}
        }
        ui.horizontal_wrapped(|ui| {
            let log = installer::SetupOptions::from_settings().build_log();
            let work = installer::work_dir();
            if ui
                .add_enabled(log.is_file(), egui::Button::new(t!("📄 Open build log")))
                .on_hover_text(log.display().to_string())
                .clicked()
            {
                reveal_in_explorer(&log);
            }
            if ui
                .add_enabled(work.is_dir(), egui::Button::new(t!("📁 Open workspace")))
                .on_hover_text(work.display().to_string())
                .clicked()
            {
                let _ = std::process::Command::new("explorer").arg(&work).spawn();
            }
        });
        let mut lines = self.setup.notes.clone();
        if let Some(build) = &self.setup.build {
            lines.extend(build.tail.iter().cloned());
        }
        if !lines.is_empty() {
            egui::CollapsingHeader::new(t!("📜 Live log")).show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(150.0)
                    .stick_to_bottom(true)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for line in &lines {
                            ui.label(RichText::new(line).monospace().size(size::XS).color(p.weak));
                        }
                    });
            });
        }
    }

    /// The `📖 Guide: Set up & build UmaYuLive` card: live build-tool status, the optional
    /// toolchain overrides, and the numbered steps of the standalone add-on kit.
    fn unity_live_setup_guide(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        self.settings.prereq.start_if_idle();
        egui::CollapsingHeader::new(t!("📖 Guide: Set up & build UmaYuLive (3D Live & Race 3D)"))
            .show(ui, |ui| {
                ui.label(
                    RichText::new(t!(
                        "UmaYuLive is the Unity window that plays Live 3D and Race 3D. It is not bundled with UmaYu: the add-on kit downloads the pinned UmaViewer source on this PC, applies its patches and builds the executable there."
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );
                ui.add_space(6.0);
                self.unity_live_prereq_strip(ui);
                ui.add_space(6.0);
                ui.label(
                    RichText::new(t!(
                        "Choose the toolchain and the workspace in ⚙ Advanced / Offline options, in the automatic setup card above."
                    ))
                    .size(size::XS)
                    .color(p.weak),
                );

                ui.add_space(8.0);
                ui.label(semibold(t!("1. Install the build tools"), 13.0));
                ui.label(
                    RichText::new(t!(
                        "Install Unity 2022.3.62f3 (or 2022.3.62f1) through Unity Hub with the Windows Build Support (IL2CPP) module, and Visual Studio 2022 with Desktop development with C++."
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );
                ui.horizontal_wrapped(|ui| {
                    web_link(ui, "Unity Hub", "https://unity.com/download");
                    web_link(
                        ui,
                        "Visual Studio Build Tools",
                        "https://visualstudio.microsoft.com/downloads/",
                    );
                });

                ui.label(semibold(t!("2. Download the UmaYuLive add-on kit"), 13.0));
                ui.label(
                    RichText::new(t!(
                        "Get the kit from Nyakij/UmaYuLive below, then double-click Setup-UmaYuLive.bat and choose [2] to download UmaViewer, apply all 64 patches and build UmaYuLive.exe."
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );
                ui.horizontal_wrapped(|ui| {
                    web_link(
                        ui,
                        "Nyakij/UmaYuLive",
                        crate::gamelive::installer::ADDON_REPOSITORY,
                    );
                    web_link(
                        ui,
                        "katboi01/UmaViewer @ 07f82e9f",
                        crate::gamelive::installer::PINNED_UPSTREAM_URL,
                    );
                });
                command_line(ui, ".\\Setup-UmaYuLive.bat");

                ui.label(semibold(t!("3. Check the build tools (optional)"), 13.0));
                ui.label(
                    RichText::new(t!(
                        "Menu entry [5] prints which piece is missing without changing anything."
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );

                ui.label(semibold(t!("4. Select the built UmaYuLive.exe"), 13.0));
                ui.label(
                    RichText::new(t!(
                        "Point the Unity Live executable above at the built file with 📁 Browse…, then press 🔌 Test connection."
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );

                ui.add_space(8.0);
                ui.label(semibold(t!("Why commit 07f82e9f"), 13.0));
                ui.label(
                    RichText::new(t!(
                        "The 64 patches are written against UmaViewer commit 07f82e9f (2026-07-18). Newer UmaViewer revisions changed the files those patches edit, so the setup stops on a SHA-256 mismatch instead of leaving a half-patched project."
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );

                ui.add_space(6.0);
                ui.label(semibold(t!("Antivirus note"), 13.0));
                ui.label(
                    RichText::new(t!(
                        "Some antivirus products flag Assets/Plugins/CySpringPlugin.dll from UmaViewer 07f82e9f. It is upstream's legacy physics DLL, not UmaYu code: if the setup says the file is missing, add an exclusion for the build folder and run it again."
                    ))
                    .size(size::SM)
                    .color(p.weak),
                );
            });
    }

    /// The build tools the add-on needs, each a green tick, a warning or a pending dot.
    fn unity_live_prereq_strip(&mut self, ui: &mut egui::Ui) {
        let report = self.settings.prereq.report.clone();
        let mut recheck = false;
        ui.horizontal_wrapped(|ui| {
            let editor = report.as_ref().and_then(|r| r.editor.as_ref());
            let editor_label = match editor {
                Some(editor) if !editor.version.is_empty() => {
                    format!("{} {}", t!("Unity Editor"), editor.version)
                }
                _ => t!("Unity Editor").to_string(),
            };
            prereq_badge(ui, report.as_ref().map(|_| editor.is_some()), &editor_label);
            prereq_badge(ui, report.as_ref().map(|r| r.il2cpp), t!("IL2CPP module"));
            prereq_badge(
                ui,
                report.as_ref().map(|r| r.vs_cpp_tools),
                t!("VS C++ Build Tools"),
            );
            prereq_badge(
                ui,
                report.as_ref().map(|r| r.curl_exe.is_some()),
                "curl.exe",
            );
            if ui
                .button(t!("↻ Recheck"))
                .on_hover_text(t!("Probe the build tools again"))
                .clicked()
            {
                recheck = true;
            }
            if self.settings.prereq.is_probing() {
                ui.spinner();
            }
        });
        if recheck {
            self.settings.prereq.recheck();
        }
    }

    /// `⚙ Advanced / Offline options`: the toolchain overrides, the workspace, a local kit folder and
    /// the clean-build switch. Locked while a run is in flight, because a run snapshots them.
    fn unity_live_advanced_options(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new(t!("⚙ Advanced / Offline options")).show(ui, |ui| {
            ui.add_enabled_ui(!self.setup.is_running(), |ui| {
                self.unity_live_advanced_rows(ui);
            });
        });
    }

    /// The rows inside `⚙ Advanced / Offline options`.
    fn unity_live_advanced_rows(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let report = self.settings.prereq.report.clone();
        let detected = report
            .as_ref()
            .and_then(|r| r.editor.as_ref())
            .map(|e| e.exe.display().to_string())
            .unwrap_or_default();
        let workspace = report
            .as_ref()
            .map(|r| r.work_dir.clone())
            .unwrap_or_else(crate::gamelive::installer::work_dir);
        let free = report.as_ref().and_then(|r| r.free_disk_bytes);
        let mut pick_editor = false;
        let mut clear_editor = false;
        let mut pick_workspace = false;
        let mut pick_addon = false;
        let mut clear_addon = false;

        setting_row(
            ui,
            "Unity Editor path",
            "Auto-detected from Unity Hub; set it only when detection misses your editor.",
            |ui| {
                ui.horizontal(|ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.settings.unity_editor_buf)
                            .desired_width(240.0)
                            .hint_text(t!("Auto-detect")),
                    );
                    let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if resp.changed() {
                        self.settings.unity_editor_dirty = true;
                    }
                    if self.settings.unity_editor_dirty
                        && (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                    {
                        let trimmed = self.settings.unity_editor_buf.trim().to_string();
                        self.settings.unity_editor_buf = trimmed.clone();
                        self.settings.unity_editor_dirty = false;
                        let saved = crate::settings::get(
                            crate::gamelive::installer::SETTING_UNITY_EDITOR_EXE,
                        )
                        .and_then(|v| v.as_str().map(String::from))
                        .unwrap_or_default();
                        if trimmed != saved {
                            self.apply_unity_editor(trimmed);
                        }
                    }
                    if ui
                        .button(t!("📁 Browse…"))
                        .on_hover_text(t!("Select Unity.exe"))
                        .clicked()
                    {
                        pick_editor = true;
                    }
                    if ui
                        .button(t!("🔄 Auto-detect"))
                        .on_hover_text(t!("Clear the override and detect the editor again"))
                        .clicked()
                    {
                        clear_editor = true;
                    }
                });
                if self.settings.prereq.is_probing() {
                    ui.label(
                        RichText::new(t!("Looking for the build tools…"))
                            .size(size::XS)
                            .color(p.weak),
                    );
                } else if detected.is_empty() {
                    ui.label(
                        RichText::new(t!("⚠ No compatible Unity Editor found"))
                            .size(size::XS)
                            .color(p.warn),
                    );
                } else {
                    ui.label(RichText::new(&detected).size(size::XS).color(p.weak));
                }
            },
        );

        setting_row(
            ui,
            "Setup workspace",
            "Where the add-on, the pinned UmaViewer source, the patched project and the build output are stored.",
            |ui| {
                ui.horizontal(|ui| {
                    let default_dir = crate::gamelive::installer::default_work_dir();
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.settings.setup_work_dir_buf)
                            .desired_width(240.0)
                            .hint_text(default_dir.display().to_string()),
                    );
                    if resp.changed() {
                        self.settings.setup_work_dir_dirty = true;
                    }
                    let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if self.settings.setup_work_dir_dirty
                        && (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                    {
                        let trimmed = self.settings.setup_work_dir_buf.trim().to_string();
                        self.settings.setup_work_dir_buf = trimmed.clone();
                        self.settings.setup_work_dir_dirty = false;
                        let saved =
                            crate::settings::get(crate::gamelive::installer::SETTING_WORK_DIR)
                                .and_then(|v| v.as_str().map(String::from))
                                .unwrap_or_default();
                        if trimmed != saved {
                            self.apply_setup_work_dir(trimmed);
                        }
                    }
                    if ui
                        .button(t!("📁 Browse…"))
                        .on_hover_text(t!("Select the workspace folder"))
                        .clicked()
                    {
                        pick_workspace = true;
                    }
                });
                let free_text = match free {
                    Some(bytes) => crate::gamelive::format_byte_size(bytes),
                    None => t!("Not measured").to_string(),
                };
                ui.label(
                    RichText::new(tf!("{} · {} free", workspace.display(), free_text))
                        .size(size::XS)
                        .color(p.weak),
                );
                match report.as_ref().map(|r| &r.installed_exe) {
                    Some(crate::gamelive::installer::InstalledExe::Ready(_)) => {
                        ui.label(
                            RichText::new(t!("UmaYuLive.exe looks complete."))
                                .size(size::XS)
                                .color(p.good),
                        );
                    }
                    Some(crate::gamelive::installer::InstalledExe::Incomplete {
                        missing, ..
                    }) => {
                        ui.label(
                            RichText::new(tf!(
                                "UmaYuLive.exe is missing {} — build again.",
                                missing.join(", ")
                            ))
                            .size(size::XS)
                            .color(p.warn),
                        );
                    }
                    _ => {}
                }
            },
        );

        setting_row(
            ui,
            "Local UmaYuLive add-on folder",
            "A local clone of Nyakij/UmaYuLive to read the patches and add-on files from, instead of downloading the kit. Leave it empty to download.",
            |ui| {
                ui.horizontal(|ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.settings.addon_local_dir_buf)
                            .desired_width(240.0)
                            .hint_text(t!("Download from GitHub")),
                    );
                    if resp.changed() {
                        self.settings.addon_local_dir_dirty = true;
                    }
                    let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if self.settings.addon_local_dir_dirty
                        && (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                    {
                        let trimmed = self.settings.addon_local_dir_buf.trim().to_string();
                        self.settings.addon_local_dir_buf = trimmed.clone();
                        self.settings.addon_local_dir_dirty = false;
                        let saved = crate::settings::get(installer::SETTING_ADDON_LOCAL_DIR)
                            .and_then(|v| v.as_str().map(String::from))
                            .unwrap_or_default();
                        if trimmed != saved {
                            self.apply_addon_local_dir(trimmed);
                        }
                    }
                    if ui
                        .button(t!("📁 Browse…"))
                        .on_hover_text(t!("Select the UmaYuLive add-on folder"))
                        .clicked()
                    {
                        pick_addon = true;
                    }
                    if ui
                        .button(t!("🗑 Clear"))
                        .on_hover_text(t!("Download the add-on kit from GitHub again"))
                        .clicked()
                    {
                        clear_addon = true;
                    }
                });
            },
        );

        setting_row(
            ui,
            "Clean Unity debug files after build",
            "Remove the _DoNotShip folders, _BackUpThisFolder folders and .pdb symbols a successful build leaves behind.",
            |ui| {
                let mut clean = installer::clean_build();
                if ui
                    .checkbox(
                        &mut clean,
                        t!("Remove PDB and DoNotShip artifacts after a successful build"),
                    )
                    .changed()
                {
                    crate::settings::set(installer::SETTING_CLEAN_BUILD, serde_json::json!(clean));
                }
            },
        );

        if clear_editor {
            self.settings.unity_editor_buf.clear();
            self.settings.unity_editor_dirty = false;
            self.apply_unity_editor(String::new());
        } else if pick_editor {
            let cur = self.settings.unity_editor_buf.clone();
            self.spawn_file_picker(
                ui.ctx(),
                FolderPickTarget::UnityEditorExe,
                t!("Select Unity.exe").to_string(),
                "Executable",
                &cur,
            );
        }
        if pick_workspace {
            let cur = self.settings.setup_work_dir_buf.clone();
            self.spawn_folder_picker(
                ui.ctx(),
                FolderPickTarget::UmaYuLiveWorkDir,
                t!("Select the workspace folder").to_string(),
                &cur,
            );
        }
        if clear_addon {
            self.settings.addon_local_dir_buf.clear();
            self.settings.addon_local_dir_dirty = false;
            self.apply_addon_local_dir(String::new());
        } else if pick_addon {
            let cur = self.settings.addon_local_dir_buf.clone();
            self.spawn_folder_picker(
                ui.ctx(),
                FolderPickTarget::UmaYuLiveAddonDir,
                t!("Select the UmaYuLive add-on folder").to_string(),
                &cur,
            );
        }
    }

    fn settings_gameaudio(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        heading(ui, "Game audio");
        ui.label(
            RichText::new(t!(
                "Connect to local Uma Musume game installation files to enable Audio Player, Jukebox, and Live Music."
            ))
            .size(size::SM)
            .color(p.weak),
        );
        ui.add_space(theme::space(theme::gap::SM));

        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(semibold(t!("🎵 Music (Beta)"), size::BODY));
                ui.add_space(4.0);
                badge(ui, t!("Beta"), p.accent);
            });
            ui.add_space(2.0);
            ui.label(
                RichText::new(t!(
                    "The Music and Game audio player is currently in Beta. It reads local game files offline to provide audio preview, Jukebox songs, and multi-track Live performances. Compatibility and available tracks depend on your locally downloaded game assets."
                ))
                .size(size::SM)
                .color(p.weak),
            );
        });
        ui.add_space(theme::space(theme::gap::XS));

        card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(semibold(t!("🎬 Winning Live Viewer (Beta)"), size::BODY));
                ui.add_space(4.0);
                badge(ui, t!("Beta"), p.accent);
            });
            ui.add_space(2.0);
            ui.label(
                RichText::new(t!(
                    "The Winning Live Viewer is currently in Beta. It reads local game files offline to preview Winning Live stages, songs, multi-track vocal parts, and performer lineups."
                ))
                .size(size::SM)
                .color(p.weak),
            );
        });
        ui.add_space(theme::space(theme::gap::SM));

        setting_row(
            ui,
            "Enable",
            "Enable Game Audio features using local game assets.",
            |ui| {
                let mut enabled = self.gameaudio.enabled;
                if ui
                    .checkbox(&mut enabled, t!("Enable Game Audio plug-in"))
                    .changed()
                {
                    self.gameaudio.set_enabled(enabled);
                    let active = self.gameaudio.active_catalog();
                    self.gamelive
                        .sync_with_gameaudio(&active.status, active.is_configured());
                }
            },
        );

        setting_row(
            ui,
            "Winning Live",
            "Enable the Winning Live viewer plug-in (🎬 Live tab).",
            |ui| {
                let mut enabled = self.gamelive.enabled;
                if ui
                    .checkbox(&mut enabled, t!("Enable Winning Live viewer plug-in"))
                    .changed()
                {
                    self.set_gamelive_enabled(enabled);
                }
            },
        );

        if self.gamelive.enabled {
            setting_row(
                ui,
                "Live Screenshot Directory",
                "Folder where 3D live stage screenshots are saved as lossless PNG images.",
                |ui| {
                    ui.horizontal(|ui| {
                        let hint = crate::gamelive::default_screenshot_dir()
                            .display()
                            .to_string();
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.settings.live_screenshot_dir_buf)
                                .desired_width(260.0)
                                .hint_text(&hint),
                        );
                        if resp.changed() {
                            self.settings.screenshot_dir_dirty = true;
                        }
                        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if self.settings.screenshot_dir_dirty
                            && (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                        {
                            let trimmed = self.settings.live_screenshot_dir_buf.trim().to_string();
                            self.settings.live_screenshot_dir_buf = trimmed.clone();
                            self.settings.screenshot_dir_dirty = false;
                            if trimmed != self.live_tab.screenshot_dir.as_deref().unwrap_or("") {
                                self.apply_screenshot_dir(trimmed);
                            }
                        }
                        if ui
                            .button(t!("📂 Browse..."))
                            .on_hover_text(t!("Select a custom screenshot folder"))
                            .clicked()
                        {
                            let cur = self.settings.live_screenshot_dir_buf.clone();
                            self.spawn_folder_picker(
                                ui.ctx(),
                                FolderPickTarget::ScreenshotDir,
                                t!("Select a custom screenshot folder").to_string(),
                                &cur,
                            );
                        }
                        if ui
                            .button(t!("🔄 Reset"))
                            .on_hover_text(t!(
                                "Reset screenshot directory to default (exports/screenshots)"
                            ))
                            .clicked()
                        {
                            self.settings.live_screenshot_dir_buf.clear();
                            self.settings.screenshot_dir_dirty = false;
                            self.apply_screenshot_dir(String::new());
                        }
                        if ui
                            .button(t!("📂 Open folder"))
                            .on_hover_text(t!("Open screenshot directory in Windows Explorer"))
                            .clicked()
                        {
                            if let Err(e) = crate::gamelive::open_screenshot_dir(
                                self.live_tab.screenshot_dir.as_deref(),
                            ) {
                                self.toast(e, crate::ui_util::ToastKind::Warn);
                            }
                        }
                    });
                },
            );

            setting_row(
                ui,
                "Video Recording Directory",
                "Folder where recorded Live 3D videos are saved (MP4 / MKV).",
                |ui| {
                    ui.horizontal(|ui| {
                        let hint = crate::gamelive::recording::default_video_dir()
                            .display()
                            .to_string();
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.settings.video_dir_buf)
                                .desired_width(260.0)
                                .hint_text(&hint),
                        );
                        if resp.changed() {
                            self.settings.video_dir_dirty = true;
                        }
                        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if self.settings.video_dir_dirty
                            && (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                        {
                            let trimmed = self.settings.video_dir_buf.trim().to_string();
                            self.settings.video_dir_buf = trimmed.clone();
                            self.settings.video_dir_dirty = false;
                            let current = self
                                .live_tab
                                .recording
                                .config
                                .output_dir
                                .clone()
                                .unwrap_or_default();
                            if trimmed != current {
                                self.apply_video_dir(trimmed);
                            }
                        }
                        if ui
                            .button(t!("📂 Browse..."))
                            .on_hover_text(t!("Select a custom video folder"))
                            .clicked()
                        {
                            let cur = self.settings.video_dir_buf.clone();
                            self.spawn_folder_picker(
                                ui.ctx(),
                                FolderPickTarget::VideoDir,
                                t!("Select a custom video folder").to_string(),
                                &cur,
                            );
                        }
                        if ui
                            .button(t!("🔄 Reset"))
                            .on_hover_text(t!("Reset video directory to default (exports/videos)"))
                            .clicked()
                        {
                            self.settings.video_dir_buf.clear();
                            self.settings.video_dir_dirty = false;
                            self.apply_video_dir(String::new());
                        }
                        if ui
                            .button(t!("📂 Open folder"))
                            .on_hover_text(t!("Open video directory in Windows Explorer"))
                            .clicked()
                        {
                            self.live_tab.recording.open_folder();
                        }
                    });
                },
            );

            setting_row(
                ui,
                "Subtitles Directory",
                "Folder for exported and translated subtitle files (SRT / LRC / CSV).",
                |ui| {
                    ui.horizontal(|ui| {
                        let hint = crate::gamelive::subtitles::default_subtitles_dir()
                            .display()
                            .to_string();
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.settings.subtitle_dir_buf)
                                .desired_width(260.0)
                                .hint_text(&hint),
                        );
                        if resp.changed() {
                            self.settings.subtitle_dir_dirty = true;
                        }
                        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if self.settings.subtitle_dir_dirty
                            && (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                        {
                            let trimmed = self.settings.subtitle_dir_buf.trim().to_string();
                            self.settings.subtitle_dir_buf = trimmed.clone();
                            self.settings.subtitle_dir_dirty = false;
                            let current = crate::gamelive::subtitles::configured_subtitles_dir()
                                .unwrap_or_default();
                            if trimmed != current {
                                self.apply_subtitle_dir(trimmed);
                            }
                        }
                        if ui
                            .button(t!("📂 Browse..."))
                            .on_hover_text(t!("Select a custom subtitles folder"))
                            .clicked()
                        {
                            let current = crate::gamelive::subtitles::configured_subtitles_dir()
                                .unwrap_or_default();
                            self.spawn_folder_picker(
                                ui.ctx(),
                                FolderPickTarget::SubtitleDir,
                                t!("Select a custom subtitles folder").to_string(),
                                &current,
                            );
                        }
                        if ui
                            .button(t!("🔄 Reset"))
                            .on_hover_text(t!(
                                "Reset subtitles directory to default (exports/subtitles)"
                            ))
                            .clicked()
                        {
                            self.settings.subtitle_dir_buf.clear();
                            self.settings.subtitle_dir_dirty = false;
                            self.apply_subtitle_dir(String::new());
                        }
                        if ui
                            .button(t!("📂 Open folder"))
                            .on_hover_text(t!("Open subtitles directory in Windows Explorer"))
                            .clicked()
                        {
                            if let Err(e) = crate::gamelive::subtitles::open_subtitles_dir(
                                crate::gamelive::subtitles::configured_subtitles_dir().as_deref(),
                            ) {
                                self.toast(e, crate::ui_util::ToastKind::Warn);
                            }
                        }
                    });
                },
            );

            setting_row(
                ui,
                "FFmpeg Executable",
                "FFmpeg is used to encode recorded Live 3D videos. Leave empty to auto-detect it.",
                |ui| {
                    self.live_tab.recording.ensure_probe();
                    let probe = self.live_tab.recording.probe.result();
                    let status = probe.map(|r| (r.status_label(), r.is_ready()));
                    let summary = probe.filter(|r| r.is_ready()).map(|r| r.encoder_summary());
                    let detected = probe
                        .and_then(|r| r.path.as_ref())
                        .map(|p| p.display().to_string());
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.settings.ffmpeg_path_buf)
                                .desired_width(240.0)
                                .hint_text(t!("Auto-detect")),
                        );
                        if resp.changed() {
                            self.settings.ffmpeg_dirty = true;
                        }
                        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if self.settings.ffmpeg_dirty
                            && (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                        {
                            let trimmed = self.settings.ffmpeg_path_buf.trim().to_string();
                            self.settings.ffmpeg_path_buf = trimmed.clone();
                            self.settings.ffmpeg_dirty = false;
                            let saved = crate::settings::get(
                                crate::gamelive::recording::SETTING_FFMPEG_PATH,
                            )
                            .and_then(|v| v.as_str().map(String::from))
                            .unwrap_or_default();
                            if trimmed != saved {
                                self.apply_ffmpeg_path(trimmed);
                            }
                        }
                        match status {
                            Some((label, true)) => {
                                let text = RichText::new(label).size(size::SM).color(p.good);
                                if let Some(summary) = &summary {
                                    ui.label(text).on_hover_text(summary);
                                } else {
                                    ui.label(text);
                                }
                            }
                            Some((label, false)) => {
                                ui.label(RichText::new(label).size(size::SM).color(p.warn));
                            }
                            None => {
                                ui.spinner();
                                ui.label(
                                    RichText::new(t!("Looking for FFmpeg…"))
                                        .size(size::SM)
                                        .color(p.weak),
                                );
                            }
                        }
                        if ui
                            .button(t!("📂 Browse..."))
                            .on_hover_text(t!("Select the FFmpeg executable"))
                            .clicked()
                        {
                            let cur = self.settings.ffmpeg_path_buf.clone();
                            self.spawn_file_picker(
                                ui.ctx(),
                                FolderPickTarget::FfmpegExe,
                                t!("Select the FFmpeg executable").to_string(),
                                "FFmpeg",
                                &cur,
                            );
                        }
                        if ui
                            .button(t!("🔄 Auto-detect"))
                            .on_hover_text(t!("Clear the custom path and look for FFmpeg again"))
                            .clicked()
                        {
                            self.settings.ffmpeg_path_buf.clear();
                            self.settings.ffmpeg_dirty = false;
                            self.apply_ffmpeg_path(String::new());
                        }
                    });
                    if let Some(path) = &detected {
                        ui.label(RichText::new(path).size(size::SM).color(p.weak));
                    } else {
                        command_line(ui, "winget install Gyan.FFmpeg");
                        ui.label(
                            RichText::new(t!(
                                "Install FFmpeg with this command, then press Auto-detect."
                            ))
                            .size(size::XS)
                            .color(p.weak),
                        );
                    }
                },
            );

            setting_row(
                ui,
                "Live Cache Management",
                "Manage local 3D character models and live dance motion cache on disk (%APPDATA%\\UmaYu\\cache).",
                |ui| {
                    let (footprint_bytes, file_count) =
                        crate::gamelive::calculate_live_cache_footprint();
                    let footprint_str = crate::gamelive::format_byte_size(footprint_bytes);
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(tf!("Disk footprint: {} ({} files)", footprint_str, file_count))
                                .size(size::SM)
                                .color(p.weak),
                        );
                        if ui
                            .button(t!("🗑 Clear Live Cache"))
                            .on_hover_text(t!("Delete cached 3D character models and live dance motion clips to reclaim disk space"))
                            .clicked()
                        {
                            match crate::gamelive::clear_live_cache() {
                                Ok((freed_bytes, removed_count)) => {
                                    let freed_str = crate::gamelive::format_byte_size(freed_bytes);
                                    self.toast(
                                        tf!("Cleared {} ({} files) of live cache", freed_str, removed_count),
                                        crate::ui_util::ToastKind::Success,
                                    );
                                }
                                Err(err) => {
                                    self.toast(err, crate::ui_util::ToastKind::Warn);
                                }
                            }
                        }
                    });
                },
            );

            heading(ui, "Unity Live window");
            setting_row(
                ui,
                "Live control dock",
                "Show the Live 3D controls as a dock that slides up from the bottom edge of the Unity window on hover, or as the floating pop-up + toolbar windows like before.",
                |ui| {
                    let mut mode = crate::gamelive::control_mode();
                    let options = [
                        (
                            crate::gamelive::LiveControlMode::Dock,
                            t!("Dock (integrated)").to_string(),
                            t!(
                                "The controls hug the bottom edge of the Unity window and auto-hide like a video player's bar"
                            ),
                        ),
                        (
                            crate::gamelive::LiveControlMode::Popup,
                            t!("Pop-up (floating)").to_string(),
                            t!(
                                "The floating Live 3D control pop-up and compact toolbar windows, like before"
                            ),
                        ),
                    ];
                    segmented(ui, &mut mode, &options);
                    if mode != crate::gamelive::control_mode() {
                        crate::gamelive::set_control_mode(mode);
                    }
                },
            );

            setting_row(
                ui,
                "Unity Live executable",
                "Path to the UmaYuLive.exe Unity build that renders Winning Live in an external window.",
                |ui| {
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.settings.unity_exe_buf)
                                .desired_width(280.0)
                                .hint_text(t!("e.g. C:\\...\\UmaYuLiveBuild\\UmaYuLive.exe")),
                        );
                        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let saved_exe = crate::settings::get("gamelive_unity_exe")
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_default();
                        if (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                            && self.settings.unity_exe_buf.trim() != saved_exe
                        {
                            let trimmed = self.settings.unity_exe_buf.trim().to_string();
                            self.settings.unity_exe_buf = trimmed.clone();
                            crate::settings::set("gamelive_unity_exe", serde_json::json!(trimmed));
                        }
                        if ui
                            .button(t!("📁 Browse…"))
                            .on_hover_text(t!("Select the UmaYuLive executable"))
                            .clicked()
                        {
                            let cur = self.settings.unity_exe_buf.trim().to_string();
                            self.spawn_file_picker(
                                ui.ctx(),
                                FolderPickTarget::UnityExe,
                                t!("Select the UmaYuLive executable").to_string(),
                                "Executable",
                                &cur,
                            );
                        }
                        if self.settings.unity_exe_buf.trim().is_empty() {
                            ui.label(
                                RichText::new(t!("⚠ Not configured"))
                                    .size(size::SM)
                                    .color(p.warn),
                            );
                        } else if !std::path::Path::new(self.settings.unity_exe_buf.trim())
                            .is_file()
                        {
                            ui.label(
                                RichText::new(t!("⚠ File not found"))
                                    .size(size::SM)
                                    .color(p.warn),
                            );
                        } else {
                            ui.label(RichText::new(t!("✓ Found")).size(size::SM).color(p.good));
                        }
                    });
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(t!("Build the Unity project (fork of UmaViewer) into UmaYuLive.exe and select it here."))
                            .size(size::XS)
                            .color(p.weak),
                    );
                    ui.label(
                        RichText::new(tf!(
                            "Default build location: {}",
                            crate::gamelive::installer::build_dir().display()
                        ))
                        .size(size::XS)
                        .color(p.weak),
                    );
                },
            );

            self.unity_live_auto_setup(ui);
            ui.add_space(theme::space(theme::gap::SM));
            self.unity_live_setup_guide(ui);

            setting_row(
                ui,
                "Unity Live port",
                "Loopback TCP port UmaYu and the Unity window use to talk to each other.",
                |ui| {
                    let mut port = self.settings.unity_port_val as i32;
                    let resp = ui.add(
                        egui::DragValue::new(&mut port)
                            .range(1024..=65535)
                            .suffix(""),
                    );
                    if resp.changed() {
                        let clamped = port.clamp(1024, 65535) as u16;
                        if clamped != self.settings.unity_port_val {
                            self.settings.unity_port_val = clamped;
                            crate::settings::set("gamelive_unity_port", serde_json::json!(clamped));
                        }
                    }
                },
            );

            setting_row(
                ui,
                "Spawn Unity automatically",
                "Spawn the Unity window when starting Unity Live; when off, UmaYu only attaches to an already running window.",
                |ui| {
                    let mut auto = crate::settings::get("gamelive_unity_autolaunch")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    if ui
                        .checkbox(&mut auto, t!("Spawn Unity automatically"))
                        .changed()
                    {
                        crate::settings::set("gamelive_unity_autolaunch", serde_json::json!(auto));
                    }
                },
            );

            setting_row(
                ui,
                "Window mode",
                "Window display mode for the external UmaYuLive 3D window.",
                |ui| {
                    let current = crate::gamelive::UnityBridge::configured_window_mode();
                    let options = [
                        (
                            crate::gamelive::UnityWindowMode::Windowed,
                            "🗔 Windowed",
                            "Standard window with title bar and borders",
                        ),
                        (
                            crate::gamelive::UnityWindowMode::Borderless,
                            "⬜ Borderless",
                            "Borderless window covering the full screen",
                        ),
                        (
                            crate::gamelive::UnityWindowMode::Fullscreen,
                            "⛶ Fullscreen",
                            "Exclusive full-screen display",
                        ),
                    ];
                    if let Some(picked) = big_choice(ui, current, &options) {
                        crate::settings::set(
                            "gamelive_window_mode",
                            serde_json::json!(picked.as_str()),
                        );
                        self.gamelive.unity.set_window_mode(picked);
                    }
                },
            );

            setting_row(
                ui,
                "Resolution",
                "Render resolution for the external UmaYuLive 3D window. Auto uses native monitor size in Borderless/Fullscreen and 1280×720 in Windowed.",
                |ui| {
                    let current = if self.gamelive.unity.is_active() {
                        self.gamelive.unity.resolution()
                    } else {
                        crate::gamelive::UnityBridge::configured_resolution()
                    };
                    let active_dim = self.gamelive.unity.active_render_size();
                    let selected_text = match active_dim {
                        Some((w, h)) if self.gamelive.unity.is_active() => {
                            format!("{} ({w}×{h})", t!(current.label()))
                        }
                        _ => t!(current.label()).to_string(),
                    };
                    let mut picked = current;
                    egui::ComboBox::from_id_salt("gamelive_resolution_combo")
                        .selected_text(RichText::new(selected_text).size(size::SM))
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for preset in crate::gamelive::UnityResolutionPreset::ALL {
                                if ui
                                    .selectable_label(picked == preset, t!(preset.label()))
                                    .clicked()
                                {
                                    picked = preset;
                                }
                            }
                        })
                        .response
                        .on_hover_text(t!("Change the Live 3D window render resolution"));
                    if picked != current {
                        self.gamelive.unity.set_resolution(picked);
                    }
                },
            );

            setting_row(
                ui,
                "MSAA (anti-aliasing)",
                "Anti-aliasing level of the Live 3D window; set here for the next Live 3D and changeable in real time while it runs.",
                |ui| {
                    let mut msaa = crate::gamelive::UnityBridge::configured_msaa();
                    let options = [
                        (0u32, "Off".to_string(), t!("No anti-aliasing")),
                        (2u32, "2x".to_string(), t!("2x multisampling")),
                        (4u32, "4x".to_string(), t!("4x multisampling (default)")),
                        (8u32, "8x".to_string(), t!("8x multisampling")),
                        (
                            16u32,
                            "16x".to_string(),
                            t!("16x multisampling (Unity URP clamps it to 8x)"),
                        ),
                    ];
                    segmented(ui, &mut msaa, &options);
                    if msaa != crate::gamelive::UnityBridge::configured_msaa() {
                        if self.gamelive.unity.is_active() {
                            // A running Live 3D takes the level right away (and persists it).
                            self.gamelive.unity.set_msaa(msaa);
                        } else {
                            crate::settings::set("gamelive_msaa", serde_json::json!(msaa));
                        }
                    }
                },
            );

            if crate::settings::developer_mode() {
                ui.add_space(theme::space(theme::gap::XS));
                ui.horizontal(|ui| {
                    ui.label(semibold(t!("🏁 Race 3D"), size::BODY));
                    let _ = badge(ui, t!("Developer"), p.warn);
                });

                setting_row(
                    ui,
                    "Race 3D start",
                    "When a Race 3D run sends the start command to the Unity window: after the pre-race moment on the gate has finished, or only when you press Play.",
                    |ui| {
                        let mut mode = crate::race3d::configured_start_mode();
                        let options = [
                            (
                                crate::race3d::RaceStartMode::AfterStaging,
                                t!("Automatic after the pre-race moment").to_string(),
                                t!(
                                    "The entry board and its countdown play out, then the race starts on its own"
                                ),
                            ),
                            (
                                crate::race3d::RaceStartMode::Manual,
                                t!("Wait for Play").to_string(),
                                t!(
                                    "Every trace loads first and the pre-race moment stays up until you press Play"
                                ),
                            ),
                        ];
                        segmented(ui, &mut mode, &options);
                        if mode != crate::race3d::configured_start_mode() {
                            crate::race3d::set_start_mode(mode);
                        }
                    },
                );

                setting_row(
                    ui,
                    "Race 3D choice at Run",
                    "Ask 2D or 3D every time you press Run in Race sim, instead of always simulating in this window.",
                    |ui| {
                        let mut enabled = crate::race3d::race_enabled();
                        if ui
                            .checkbox(&mut enabled, t!("Ask 2D or 3D at Run"))
                            .on_hover_text(t!(
                                "When off, Run always simulates in this window and Race 3D is only reachable from the simulator's own setup"
                            ))
                            .changed()
                        {
                            crate::settings::set(
                                "gamelive_race_enabled",
                                serde_json::json!(enabled),
                            );
                        }
                    },
                );

                setting_row(
                    ui,
                    "Race 3D field size",
                    "How many umas line up in the 3D race: the two Race sim umas, plus generated rivals. The Run popup starts from this value.",
                    |ui| {
                        let mut count = crate::race3d::configured_uma_count();
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    egui::Slider::new(&mut count, 2..=18)
                                        .clamping(egui::SliderClamping::Always),
                                )
                                .changed()
                            {
                                crate::race3d::set_uma_count(count);
                            }
                            ui.label(
                                RichText::new(if count == 2 {
                                    t!("Uma 1 vs Uma 2").to_string()
                                } else {
                                    tf!("2 umas + {} rivals", count - 2)
                                })
                                .size(size::SM)
                                .color(p.weak),
                            );
                        });
                    },
                );

                setting_row(
                    ui,
                    "Race 3D pre-race",
                    "The pre-race moment shown before the gate: the entry board, or the paddock when this install has one.",
                    |ui| {
                        let mut staging = crate::race3d::configured_staging();
                        segmented(
                            ui,
                            &mut staging,
                            &[
                                (
                                    "entry",
                                    t!("Entry board").to_string(),
                                    t!("List the field on the entry board, then the gate"),
                                ),
                                (
                                    "paddock",
                                    t!("Paddock").to_string(),
                                    t!(
                                        "The paddock view when this install has one; it falls back to the entry board and says so"
                                    ),
                                ),
                            ],
                        );
                        if staging != crate::race3d::configured_staging() {
                            crate::race3d::set_staging(staging);
                        }
                    },
                );

                setting_row(
                    ui,
                    "Race 3D course intro",
                    "The opening flyover shown before the gate: the game's own title camera, or nothing at all.",
                    |ui| {
                        let mut intro = crate::race3d::configured_intro_key();
                        segmented(
                            ui,
                            &mut intro,
                            &[
                                (
                                    "camera",
                                    t!("Course camera").to_string(),
                                    t!(
                                        "Fly over the course with the game's own title camera, or a procedural aerial sweep when this install has no clip"
                                    ),
                                ),
                                (
                                    "off",
                                    t!("No intro").to_string(),
                                    t!(
                                        "Skip the flyover and go straight from the entry board to the gate"
                                    ),
                                ),
                            ],
                        );
                        if intro != crate::race3d::configured_intro_key() {
                            crate::race3d::set_intro(intro);
                        }
                    },
                );
            }

            setting_row(
                ui,
                "Live DevTools (developer)",
                "Developer tool popup for inspecting and overriding the Live 3D stage at runtime; hidden by default.",
                |ui| {
                    let mut enabled = crate::gamelive::devtools_enabled();
                    if ui
                        .checkbox(&mut enabled, t!("Enable Live DevTools"))
                        .on_hover_text(t!(
                            "Shows a floating developer popup while Live 3D is running"
                        ))
                        .changed()
                    {
                        if enabled {
                            self.settings.devtools_modal_open = true;
                        } else {
                            crate::settings::set(
                                "gamelive_devtools_enabled",
                                serde_json::Value::Bool(false),
                            );
                            self.live_tab.asset_preflight = None;
                            self.gamelive.unity.dev_objects.clear();
                            self.gamelive.unity.dev_thumbs.clear();
                            self.gamelive.unity.dev_objects_requested = false;
                            // Turning the plug-in off must also switch its Post-Film overlay
                            // off, so no running live keeps the circles with the toggle hidden.
                            let unity = &mut self.gamelive.unity;
                            if unity.postfilm_color_enabled || unity.is_active() {
                                unity.send_dev_postfilm_color(false);
                            }
                            self.devtools_plugin.dismiss(ui.ctx());
                            ui.ctx().request_repaint();
                        }
                    }
                },
            );

            setting_row(
                ui,
                "Test connection",
                "Try connecting to a running UmaYuLive window on the configured port.",
                |ui| {
                    let probe_done = self
                        .settings
                        .unity_probe
                        .as_ref()
                        .and_then(|rx| rx.try_recv().ok());
                    if let Some(result) = probe_done {
                        self.settings.unity_probe = None;
                        let port = self.settings.unity_port_val;
                        match result {
                            Ok(desc) => self.toast(
                                tf!("Unity Live responded on port {}: {}", port, desc),
                                crate::ui_util::ToastKind::Success,
                            ),
                            Err(e) => self.toast(
                                tf!("No Unity Live on port {}: {}", port, e),
                                crate::ui_util::ToastKind::Warn,
                            ),
                        }
                    }
                    if self.gamelive.unity.is_connected() {
                        ui.label(
                            RichText::new(t!("✓ Connected to Unity Live"))
                                .size(size::SM)
                                .color(p.good),
                        );
                        ui.label(
                            RichText::new(t!("A live Unity session already owns the connection."))
                                .size(size::SM)
                                .color(p.weak),
                        );
                    } else if self.settings.unity_probe.is_some() {
                        ui.spinner();
                        ui.label(
                            RichText::new(t!("🔎 Testing…"))
                                .size(size::SM)
                                .color(p.weak),
                        );
                    } else if ui
                        .button(t!("🔌 Test connection"))
                        .on_hover_text(t!(
                            "Start the Unity window first, then test the IPC connection"
                        ))
                        .clicked()
                    {
                        let port = self.settings.unity_port_val;
                        self.settings.unity_probe =
                            Some(crate::gamelive::unity_bridge::start_probe(port));
                    }
                },
            );
        }

        if !self.gameaudio.enabled && !self.gamelive.enabled {
            ui.add_space(theme::space(theme::gap::MD));
            ui.label(
                RichText::new(t!(
                    "Game audio is currently disabled. Enable it above to configure and load game tracks."
                ))
                .size(size::SM)
                .color(p.weak),
            );
            return;
        }

        self.gameaudio_music_prefs(ui);

        setting_row(
            ui,
            "Active region",
            "Select active game data region (Global or JP) used in Music.",
            |ui| {
                let current_reg = self.gameaudio.active_region;
                let reg_options = [
                    (
                        crate::gameaudio::GameRegion::Global,
                        "Global",
                        "Use Global game data",
                    ),
                    (crate::gameaudio::GameRegion::Jp, "JP", "Use JP game data"),
                ];
                if let Some(picked) = big_choice(ui, current_reg, &reg_options) {
                    self.switch_gameaudio_region(picked);
                }
            },
        );

        heading(ui, "Global version");
        setting_row(
            ui,
            "Global directory",
            "Path to the Persistent directory containing dat, meta, and master folders for Global.",
            |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.settings.global_path_buf)
                                .desired_width(280.0)
                                .hint_text(t!("e.g. C:\\...\\LocalLow\\Cygames\\umamusume")),
                        );
                        if resp.changed() {
                            self.settings.global_path_dirty = true;
                        }
                        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if self.settings.global_path_dirty
                            && (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                        {
                            let norm = crate::gameaudio::gamedir::normalize_path_str(
                                &self.settings.global_path_buf,
                            );
                            self.settings.global_path_buf = norm.clone();
                            self.settings.global_path_dirty = false;
                            if norm != self.gameaudio.global.game_path {
                                self.save_region_path(crate::gameaudio::GameRegion::Global, norm);
                            }
                        }
                        if ui
                            .button(t!("📁 Browse…"))
                            .on_hover_text(t!("Select Global game directory via folder picker"))
                            .clicked()
                        {
                            let cur = self.settings.global_path_buf.clone();
                            self.spawn_folder_picker(
                                ui.ctx(),
                                FolderPickTarget::GlobalDir,
                                t!("Select Global Game Directory").to_string(),
                                &cur,
                            );
                        }
                        if ui
                            .button(t!("🔄 Reload Global"))
                            .on_hover_text(t!(
                                "Reload Global manifest and master databases from disk"
                            ))
                            .clicked()
                        {
                            self.commit_gameaudio_paths_if_changed();
                            self.gameaudio
                                .start_load_region(crate::gameaudio::GameRegion::Global);
                        }
                    });

                    match &self.gameaudio.global.status {
                        crate::gameaudio::GameAudioStatus::Disabled
                        | crate::gameaudio::GameAudioStatus::Idle => {
                            if self.gameaudio.global.game_path.is_empty() {
                                ui.label(
                                    RichText::new(t!("No Global directory configured."))
                                        .color(p.warn)
                                        .size(size::SM),
                                );
                            } else {
                                ui.label(
                                    RichText::new(t!("Idle. Ready to load."))
                                        .color(p.weak)
                                        .size(size::SM),
                                );
                            }
                        }
                        crate::gameaudio::GameAudioStatus::Scanning => {
                            ui.label(
                                RichText::new(format!("⏳ {}", t!("Scanning…")))
                                    .color(p.accent)
                                    .size(size::SM),
                            );
                        }
                        crate::gameaudio::GameAudioStatus::Loading => {
                            ui.label(
                                RichText::new(format!("⏳ {}", t!("Loading Global database…")))
                                    .color(p.accent)
                                    .size(size::SM),
                            );
                        }
                        crate::gameaudio::GameAudioStatus::Ready => {
                            ui.label(
                                RichText::new(tf!(
                                    "✓ Global: {} audio entries · {} live songs, {} jukebox tracks",
                                    self.gameaudio.global.manifest_entries.len(),
                                    self.gameaudio.global.master.live_songs.len(),
                                    self.gameaudio.global.master.jukebox_songs.len()
                                ))
                                .size(size::SM)
                                .color(p.good),
                            );
                        }
                        crate::gameaudio::GameAudioStatus::Error(err) => {
                            ui.label(
                                RichText::new(format!("⚠ {err}"))
                                    .color(p.warn)
                                    .size(size::SM),
                            );
                        }
                    }
                });
            },
        );

        heading(ui, "JP version");
        setting_row(
            ui,
            "JP directory",
            "Path to the Persistent directory containing dat, meta, and master folders for JP (Steam or DMM).",
            |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.settings.jp_path_buf)
                                .desired_width(280.0)
                                .hint_text(t!(
                                    "e.g. C:\\...\\UmamusumePrettyDerby_Jpn or DMM Persistent"
                                )),
                        );
                        if resp.changed() {
                            self.settings.jp_path_dirty = true;
                        }
                        let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if self.settings.jp_path_dirty
                            && (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                        {
                            let norm = crate::gameaudio::gamedir::normalize_path_str(
                                &self.settings.jp_path_buf,
                            );
                            self.settings.jp_path_buf = norm.clone();
                            self.settings.jp_path_dirty = false;
                            if norm != self.gameaudio.jp.game_path {
                                self.save_region_path(crate::gameaudio::GameRegion::Jp, norm);
                            }
                        }
                        if ui
                            .button(t!("📁 Browse…"))
                            .on_hover_text(t!("Select JP game directory via folder picker"))
                            .clicked()
                        {
                            let cur = self.settings.jp_path_buf.clone();
                            self.spawn_folder_picker(
                                ui.ctx(),
                                FolderPickTarget::JpDir,
                                t!("Select JP Game Directory").to_string(),
                                &cur,
                            );
                        }
                        if ui
                            .button(t!("🔄 Reload JP"))
                            .on_hover_text(t!("Reload JP manifest and master databases from disk"))
                            .clicked()
                        {
                            self.commit_gameaudio_paths_if_changed();
                            self.gameaudio
                                .start_load_region(crate::gameaudio::GameRegion::Jp);
                        }
                    });

                    match &self.gameaudio.jp.status {
                        crate::gameaudio::GameAudioStatus::Disabled
                        | crate::gameaudio::GameAudioStatus::Idle => {
                            if self.gameaudio.jp.game_path.is_empty() {
                                ui.label(
                                    RichText::new(t!("No JP directory configured."))
                                        .color(p.warn)
                                        .size(size::SM),
                                );
                            } else {
                                ui.label(
                                    RichText::new(t!("Idle. Ready to load."))
                                        .color(p.weak)
                                        .size(size::SM),
                                );
                            }
                        }
                        crate::gameaudio::GameAudioStatus::Scanning => {
                            ui.label(
                                RichText::new(format!("⏳ {}", t!("Scanning…")))
                                    .color(p.accent)
                                    .size(size::SM),
                            );
                        }
                        crate::gameaudio::GameAudioStatus::Loading => {
                            ui.label(
                                RichText::new(format!("⏳ {}", t!("Loading JP database…")))
                                    .color(p.accent)
                                    .size(size::SM),
                            );
                        }
                        crate::gameaudio::GameAudioStatus::Ready => {
                            ui.label(
                                RichText::new(tf!(
                                    "✓ JP: {} audio entries · {} live songs, {} jukebox tracks",
                                    self.gameaudio.jp.manifest_entries.len(),
                                    self.gameaudio.jp.master.live_songs.len(),
                                    self.gameaudio.jp.master.jukebox_songs.len()
                                ))
                                .size(size::SM)
                                .color(p.good),
                            );
                        }
                        crate::gameaudio::GameAudioStatus::Error(err) => {
                            ui.label(
                                RichText::new(format!("⚠ {err}"))
                                    .color(p.warn)
                                    .size(size::SM),
                            );
                        }
                    }
                });
            },
        );

        heading(ui, "Game discovery");
        setting_row(
            ui,
            "Detected games",
            "Scan for installed Global and JP game clients.",
            |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .button(t!("🔍 Auto-detect"))
                            .on_hover_text(t!(
                                "Scan for Global, Steam JP, and DMM JP installations"
                            ))
                            .clicked()
                        {
                            self.gameaudio.start_detection();
                        }
                        if self.gameaudio.status == crate::gameaudio::GameAudioStatus::Scanning {
                            ui.spinner();
                            ui.label(
                                RichText::new(t!("Scanning for installations…"))
                                    .color(p.weak)
                                    .size(size::SM),
                            );
                        }
                    });

                    let mut assign_path: Option<(crate::gameaudio::GameRegion, String)> = None;
                    for inst in &self.gameaudio.detected_installs {
                        let inst_str = inst.path.to_string_lossy();
                        let is_active = (inst.region == crate::gameaudio::GameRegion::Global
                            && crate::gameaudio::gamedir::paths_equal(
                                &inst_str,
                                &self.gameaudio.global.game_path,
                            ))
                            || (inst.region == crate::gameaudio::GameRegion::Jp
                                && crate::gameaudio::gamedir::paths_equal(
                                    &inst_str,
                                    &self.gameaudio.jp.game_path,
                                ));
                        let valid_badge = if inst.is_valid() {
                            format!("✓ {}", t!("Valid"))
                        } else {
                            format!("⚠ {}", t!("Incomplete"))
                        };
                        let reg_badge = inst.region.label();
                        ui.horizontal(|ui| {
                            let btn_text = format!("[{reg_badge}] {} ({valid_badge})", inst.label);
                            let b = ui.button(RichText::new(btn_text).color(if is_active {
                                p.accent
                            } else {
                                p.text
                            }));
                            if b.on_hover_text(format!(
                                "{}\n{}",
                                inst.path.display(),
                                t!("Click to assign as game directory")
                            ))
                            .clicked()
                            {
                                assign_path =
                                    Some((inst.region, inst.path.to_string_lossy().into_owned()));
                            }
                        });
                    }
                    if let Some((reg, p_str)) = assign_path {
                        let norm = crate::gameaudio::gamedir::normalize_path_str(&p_str);
                        match reg {
                            crate::gameaudio::GameRegion::Global => {
                                self.settings.global_path_buf = norm.clone();
                                self.settings.global_path_dirty = false;
                            }
                            crate::gameaudio::GameRegion::Jp => {
                                self.settings.jp_path_buf = norm.clone();
                                self.settings.jp_path_dirty = false;
                            }
                        }
                        self.save_region_path(reg, norm);
                    }
                });
            },
        );

        setting_row(
            ui,
            "Export directory",
            "Custom base folder where exported WAV files are saved (files, jukebox, live).",
            |ui| {
                ui.horizontal(|ui| {
                    let hint = self.gameaudio.default_export_dir_string();
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.settings.export_dir_buf)
                            .desired_width(250.0)
                            .hint_text(&hint),
                    );
                    if resp.changed() {
                        self.settings.export_dir_dirty = true;
                    }
                    let enter_pressed = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if self.settings.export_dir_dirty
                        && (resp.lost_focus() || (resp.has_focus() && enter_pressed))
                    {
                        let trimmed = self.settings.export_dir_buf.trim().to_string();
                        self.settings.export_dir_buf = trimmed.clone();
                        self.settings.export_dir_dirty = false;
                        if trimmed != self.gameaudio.export_dir {
                            self.gameaudio.set_export_dir(trimmed);
                        }
                    }
                    if ui
                        .button(t!("📁 Browse…"))
                        .on_hover_text(t!("Select WAV export directory via folder picker"))
                        .clicked()
                    {
                        let cur = self.settings.export_dir_buf.clone();
                        self.spawn_folder_picker(
                            ui.ctx(),
                            FolderPickTarget::ExportDir,
                            t!("Select Export Directory").to_string(),
                            &cur,
                        );
                    }
                    if ui
                        .button(t!("🔄 Reset"))
                        .on_hover_text(t!("Reset export directory to default (exports/audio)"))
                        .clicked()
                    {
                        self.settings.export_dir_buf.clear();
                        self.settings.export_dir_dirty = false;
                        self.gameaudio.set_export_dir(String::new());
                    }
                    if ui
                        .button(t!("📂 Open folder"))
                        .on_hover_text(t!("Open export folder in Windows Explorer"))
                        .clicked()
                    {
                        if let Err(e) = self.gameaudio.open_export_dir() {
                            self.toast(e, crate::ui_util::ToastKind::Warn);
                        }
                    }
                });
            },
        );

        setting_row(
            ui,
            "Advanced: Key",
            "Custom hex encryption key for meta database (optional).",
            |ui| {
                let mut key_str = self.gameaudio.custom_key.clone();
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut key_str)
                        .desired_width(320.0)
                        .hint_text(t!("Leave blank to use standard game keys")),
                );
                if resp.lost_focus() && key_str != self.gameaudio.custom_key {
                    self.gameaudio.set_custom_key(key_str);
                }
            },
        );
    }

    fn settings_ai(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let busy = self.ask_busy();
        setting_row(
            ui,
            "Answered by",
            "Who answers your questions on the Ask tab.",
            |ui| {
                let options = [
                    (
                        crate::ask::Backend::OpenCode,
                        "🆓 OpenCode · free models",
                        "Free models through OpenCode. No account or key; weaker than Claude.",
                    ),
                    (
                        crate::ask::Backend::Ollama,
                        "🦙 Ollama · local models",
                        "A model on your own PC through Ollama: nothing is sent online. Needs Ollama installed.",
                    ),
                    (
                        crate::ask::Backend::ClaudeApi,
                        "🔑 Claude API · your key",
                        "Claude with your own Anthropic API key; use is billed to that key.",
                    ),
                    (
                        crate::ask::Backend::GoogleApi,
                        "✨ Google Gemini API · your key",
                        "Google Gemini with your own API key; use is billed to that key.",
                    ),
                    (
                        crate::ask::Backend::CommandCode,
                        "⚡ Command Code API · your key",
                        "Access curated Claude, GPT, Gemini, and open models via Command Code Provider API with your key.",
                    ),
                ];
                ui.add_enabled_ui(!busy, |ui| {
                    if let Some(b) = big_choice(ui, self.ask.backend, &options) {
                        if b != self.ask.backend {
                            // Another backend can't continue OpenCode's session.
                            self.ask.oc.session = None;
                        }
                        self.ask.backend = b;
                        settings::set("ask_backend", serde_json::json!(b.key()));
                    }
                });
                if busy {
                    ui.label(
                        RichText::new(t!("A question is being answered; switch when it's done."))
                            .size(size::SM)
                            .color(p.weak),
                    );
                }
            },
        );
        ui.separator();
        ui.add_space(6.0);
        ui.set_max_width(ui.available_width().min(560.0));
        let root = self.root.clone();
        let exe_missing = self.ask.oc.exe.is_none();
        let key_toast = match self.ask.backend {
            crate::ask::Backend::OpenCode if exe_missing => {
                self.opencode_install_ui(ui);
                None
            }
            crate::ask::Backend::OpenCode => {
                App::opencode_settings(ui, &mut self.ask, root.as_deref(), busy);
                None
            }
            crate::ask::Backend::Ollama => {
                // OpenCode is the local bridge for Ollama too, so it still has to be installed.
                if exe_missing {
                    self.opencode_install_ui(ui);
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);
                }
                App::ollama_settings(ui, &mut self.ask, busy);
                None
            }
            crate::ask::Backend::ClaudeApi => App::claude_api_settings(ui, &mut self.ask),
            crate::ask::Backend::GoogleApi => App::google_api_settings(ui, &mut self.ask),
            crate::ask::Backend::CommandCode => App::commandcode_api_settings(ui, &mut self.ask),
        };
        if let Some((msg, kind)) = key_toast {
            self.toast(msg, kind);
        }
        ui.add_space(8.0);
        self.settings_privacy(ui);
        App::agent_permissions(ui, &mut self.ask);
        ui.add_space(8.0);
        App::chat_history_settings(ui, &mut self.ask);
        let privacy = self.privacy_options();
        App::chat_log_settings(ui, &mut self.ask, &privacy);
        App::thinking_settings_ui(ui, &mut self.ask);
        if let Some((msg, kind)) = App::search_settings_ui(ui, &mut self.ask) {
            self.toast(msg, kind);
        }
        App::followups_settings_ui(ui, &mut self.ask);
        crate::ask_beta_ui::beta_settings_ui(ui, &mut self.ask);
    }

    /// Settings → AI assistant: what protects the backend in use, and the switches behind it.
    fn settings_privacy(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        ui.separator();
        ui.add_space(6.0);
        heading(ui, "🛡 Privacy & Security");
        let (posture, all_on) = self.ask.security_posture();
        badge(ui, posture, if all_on { p.good } else { p.warn });
        ui.add_space(6.0);
        self.vault_security_settings(ui);
        ui.add_space(6.0);

        let mut secrets = crate::ai_security::redact_cloud_secrets();
        if ui
            .tick(
                &mut secrets,
                t!("Redact secrets & tokens before sending to cloud AI"),
            )
            .on_hover_text(t!(
                "API keys, GitHub tokens, AWS key ids, bearer tokens and private-key blocks are replaced with [REDACTED_SECRET] on the way out. On by default."
            ))
            .changed()
        {
            crate::ai_security::set_redact_cloud_secrets(secrets);
        }
        let mut paths = crate::ai_security::redact_local_paths();
        if ui
            .tick(
                &mut paths,
                t!("Hide local Windows paths (<USER_HOME>) from cloud AI"),
            )
            .on_hover_text(t!(
                "Your profile folder, and so your Windows account name, is replaced with <USER_HOME>\\ before a prompt leaves the app. On by default."
            ))
            .changed()
        {
            crate::ai_security::set_redact_local_paths(paths);
        }
        let mut name = crate::ai_security::hide_profile_name();
        if ui
            .tick(&mut name, t!("Hide trainer name from cloud AI"))
            .on_hover_text(t!(
                "Your trainer name is replaced with [TRAINER]. Off by default: the name is what makes answers feel personal."
            ))
            .changed()
        {
            crate::ai_security::set_hide_profile_name(name);
        }
        if self.ask.backend == crate::ask::Backend::Ollama {
            let mut remote = crate::ai_security::ollama_allow_remote();
            if ui
                .tick(&mut remote, t!("Allow a non-localhost Ollama server"))
                .on_hover_text(t!(
                    "Off by default: only localhost, 127.0.0.1 and [::1] are accepted, so the model really does run on this PC."
                ))
                .changed()
            {
                crate::ai_security::set_ollama_allow_remote(remote);
                // A different server has different models: re-probe next time Settings opens.
                self.ask.ollama.models.clear();
                self.ask.ollama.caps = None;
                self.ask.ollama.probed = false;
            }
            if remote {
                ui.label(
                    RichText::new(t!(
                        "⚠ A remote server receives your questions and your roster: allow it only on a machine you trust."
                    ))
                    .size(size::SM)
                    .color(p.warn),
                );
            }
        }
        ui.label(
            RichText::new(t!(
                "The MCP bridge between the window and its tool server is signed with a per-session 256-bit token, and its folders are readable only by your Windows account."
            ))
            .size(size::SM)
            .color(p.weak),
        );
        ui.add_space(6.0);
    }

    fn settings_about(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            chibi(ui, 3, 84.0);
            ui.vertical(|ui| {
                ui.add_space(10.0);
                ui.label(semibold(APP_DISPLAY_VERSION, size::XL));
                ui.label(RichText::new(t!("Your Uma Musume: Pretty Derby (Global) companion. Plan careers on the community meta, race them in a real simulator, and keep your whole collection at hand.")).color(p.weak));
                if let Some(report) = &self.startup.report {
                    let details = report
                        .stages()
                        .iter()
                        .map(|(id, duration)| {
                            format!("{}: {} ms", t!(id.label()), duration.as_millis())
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    ui.label(
                        RichText::new(tf!("Last startup: {} ms", report.total_ms()))
                            .size(size::XS)
                            .color(p.weak),
                    )
                    .on_hover_text(details);
                }
            });
        });
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            web_link(ui, "GitHub", "https://github.com/Nyakij/UmaYu");
            ui.label("·");
            web_link(
                ui,
                t!("Releases and downloads"),
                "https://github.com/Nyakij/UmaYu/releases",
            );
            ui.label("·");
            web_link(
                ui,
                t!("Report a bug or suggest an idea"),
                "https://github.com/Nyakij/UmaYu/issues/new/choose",
            );
        });
        heading(ui, "Credits");
        for (what, who, link) in [
            (
                "Original project",
                "UmaYu is a fork of brickc4's umaLord, the companion app this project builds on",
                "https://github.com/brickc4/umaLord",
            ),
            (
                "Game data",
                "uma.guide: umas, cards, skills, races and events",
                "https://uma.guide",
            ),
            (
                "Race simulator",
                "a port of Moomoolator (TheCing/uma-tools), which builds on alpha123's Umalator and kachi-dev's VFalator",
                "https://umalator.app",
            ),
            (
                "Game audio",
                "third-party crates cridecoder (CRIWARE ACB/AWB/HCA decoding), cpal (WASAPI audio output), rusqlite (SQLite manifest reading), lz4_flex (UnityFS LZ4 decompression)",
                "",
            ),
            (
                "Game audio reference",
                "UmamusumeExplorer by MarshmallowAndroid: inspiration and reference for the game audio concept",
                "https://github.com/MarshmallowAndroid/UmamusumeExplorer",
            ),
            (
                "Winning Live reference",
                "UmaViewer by katboi01: design inspiration for the local Winning Live concert viewer concept (clean-room implementation)",
                "https://github.com/katboi01/UmaViewer",
            ),
            (
                "Meta picks",
                "the community \"PvP Deck & Uma Recommendation\" sheet by Lightning, Daptrius and Henry",
                "",
            ),
            (
                "Skill tiers",
                "the community \"Uma Musume Skills Spreadsheet\" tier list by Dylan, formatted by sayaduck",
                "",
            ),
            (
                "Glossary and tips",
                "GameTora, uma.guide and other community guides, each cited in knowledge/mechanics.md",
                "",
            ),
            ("Chibi art", "GameTora", "https://gametora.com"),
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(semibold(format!("{}:", t!(what)), size::BODY));
                ui.label(RichText::new(t!(who)).color(p.weak));
                if !link.is_empty() {
                    web_link(ui, link.trim_start_matches("https://"), link);
                }
            });
        }
        heading(ui, "License");
        ui.label(RichText::new(t!("GPL-3.0-or-later: the race simulator ports Moomoolator, which is GPL-3.0-or-later. The source is on GitHub and in the app folder.")).color(p.weak));
        ui.label(RichText::new(t!("Uma Musume: Pretty Derby is © Cygames, Inc. UmaYu is an unofficial fan project, not affiliated with or endorsed by Cygames.")).size(size::SM).color(p.weak));
        heading(ui, "Keyboard shortcuts");
        let groups =
            crate::shortcuts::shortcut_groups(self.gameaudio.enabled, self.gamelive.enabled);
        crate::shortcuts::draw_reference(ui, &groups);
        self.settings_test_gate(ui);
    }

    /// Feeds arrow keys into the `TEST` pass while Settings holds the keyboard and the switch is
    /// on. `plugin_gate` keeps at most the last eight keys, so an early press costs nothing.
    /// Only a focused text box takes the arrow keys away; a clicked button keeps focus in egui,
    /// and stealing the pass right after the switch would make the gate unusable.
    fn capture_test_pass(&mut self, ctx: &egui::Context) {
        if !self.gate.is_enabled() || self.gate.is_unlocked() || ctx.text_edit_focused() {
            return;
        }
        let pressed: Vec<plugin_gate::ArrowKey> = ctx.input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        ..
                    } => plugin_gate::ArrowKey::from_egui_key(*key),
                    _ => None,
                })
                .collect()
        });
        for key in pressed {
            match self.gate.press(key) {
                plugin_gate::PressOutcome::Unlocked => {
                    self.toast(t!("TEST enabled"), ToastKind::Success);
                    ctx.request_repaint();
                }
                plugin_gate::PressOutcome::Error(message) => {
                    self.toast(message, ToastKind::Error);
                }
                plugin_gate::PressOutcome::Idle | plugin_gate::PressOutcome::Progress => {}
            }
        }
    }

    /// The `TEST` block at the bottom of About: the unofficial plug-in switch, how far the pass
    /// has come, and — only once unlocked — the launcher.
    fn settings_test_gate(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        heading(ui, "TEST (unofficial plug-in)");
        ui.label(
            RichText::new(t!("Access to the unofficial UmaYuChi companion. Turn TEST on, then press the arrow-key pass while this window holds the keyboard."))
                .size(size::SM)
                .color(p.weak),
        );
        ui.add_space(4.0);
        setting_row(
            ui,
            "TEST",
            "Off keeps the plug-in locked and forgets the pass; On waits for the arrow-key pass in this window.",
            |ui| {
                let mut on = self.gate.is_enabled();
                let options = [
                    (false, "Off".to_string(), t!("UmaYuChi stays locked")),
                    (true, "On".to_string(), t!("Wait for the arrow-key pass")),
                ];
                segmented(ui, &mut on, &options);
                if on != self.gate.is_enabled() {
                    match self.gate.set_enabled(on) {
                        Ok(()) if !on => self.toast(
                            t!("TEST is off: UmaYuChi is locked again and the pass is forgotten."),
                            ToastKind::Info,
                        ),
                        Ok(()) => {}
                        Err(message) => self.toast(message, ToastKind::Error),
                    }
                }
            },
        );
        if self.gate.is_enabled() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if self.gate.is_unlocked() {
                    badge(ui, t!("Unlocked"), p.good);
                    if ui
                        .add(primary_button(ui, t!("Open UmaYuChi"), size::BODY))
                        .clicked()
                    {
                        match plugin_gate::launch(&self.gate) {
                            Ok(()) => self.toast(t!("UmaYuChi is starting."), ToastKind::Info),
                            Err(message) => self.toast(message, ToastKind::Error),
                        }
                    }
                } else {
                    badge(ui, t!("Locked"), p.weak);
                    ui.label(
                        RichText::new(tf!("Arrow-key pass: {} of 8", self.gate.captured()))
                            .size(size::SM)
                            .color(p.weak),
                    );
                }
            });
        }
        self.plugin_launcher_row(ui);
    }

    /// Where the plug-in executable is resolved from: the saved path, the copy beside UmaYu, or
    /// the reason the saved value cannot be used. The picker runs on a background thread.
    fn plugin_launcher_row(&mut self, ui: &mut egui::Ui) {
        let p = pal(ui);
        let saved = settings::get(plugin_gate::LAUNCHER_SETTINGS_KEY)
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default();
        let lookup = plugin_gate::launcher_lookup();
        let has_saved = !saved.trim().is_empty();
        setting_row(
            ui,
            "UmaYuChi.exe location",
            "Where UmaYuChi.exe is looked for. Leave empty to use the copy beside UmaYu.",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    match &lookup {
                        plugin_gate::LauncherLookup::Found(location) => {
                            let label = match location.source {
                                plugin_gate::LauncherSource::Beside => {
                                    t!("Beside UmaYu").to_owned()
                                }
                                _ => location.path.display().to_string(),
                            };
                            ui.label(RichText::new(label).size(size::SM).color(p.text));
                        }
                        plugin_gate::LauncherLookup::SavedInvalid { path, .. } => {
                            ui.label(RichText::new(path).size(size::SM).color(p.warn));
                        }
                        plugin_gate::LauncherLookup::NotFound => {
                            ui.label(RichText::new(t!("Not found")).size(size::SM).color(p.warn));
                        }
                    }
                    if ui
                        .button(t!("Choose…"))
                        .on_hover_text(t!("Select UmaYuChi.exe"))
                        .clicked()
                    {
                        let cur = saved.trim().to_string();
                        self.spawn_file_picker(
                            ui.ctx(),
                            FolderPickTarget::UmaYuChiExe,
                            t!("Select UmaYuChi.exe").to_string(),
                            "UmaYuChi",
                            &cur,
                        );
                    }
                    let reset = ui
                        .add_enabled(has_saved, egui::Button::new(t!("Use beside UmaYu")))
                        .on_hover_text(t!("Clear the saved path and use the copy beside UmaYu"));
                    if reset.clicked() {
                        crate::settings::set(
                            plugin_gate::LAUNCHER_SETTINGS_KEY,
                            serde_json::json!(""),
                        );
                    }
                });
                let (status, color) = match &lookup {
                    plugin_gate::LauncherLookup::Found(location) => match location.source {
                        plugin_gate::LauncherSource::Saved => {
                            (t!("Saved path is valid.").to_owned(), p.good)
                        }
                        plugin_gate::LauncherSource::Beside => {
                            (t!("Using the copy beside UmaYu.").to_owned(), p.good)
                        }
                        #[cfg(debug_assertions)]
                        plugin_gate::LauncherSource::Environment => (
                            t!("Using the UMAYUCHI_EXE development override.").to_owned(),
                            p.good,
                        ),
                    },
                    plugin_gate::LauncherLookup::SavedInvalid { path, reason } => {
                        (plugin_gate::saved_path_error(path, *reason), p.warn)
                    }
                    plugin_gate::LauncherLookup::NotFound => {
                        (t!("No UmaYuChi.exe found beside UmaYu.").to_owned(), p.warn)
                    }
                };
                ui.label(RichText::new(status).size(size::XS).color(color));
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_keys_round_trip() {
        for p in SettingsPage::ALL {
            assert_eq!(SettingsPage::from_key(p.key()), Some(p));
        }
    }

    /// Every section draws, in both modes, at the smallest window size.
    #[test]
    fn every_section_draws() {
        let mut a = App::for_tests();
        for mode in [theme::Mode::Dark, theme::Mode::Light] {
            let ctx = egui::Context::default();
            theme::install(&ctx, mode);
            for page in SettingsPage::ALL {
                a.open_settings(page);
                for _ in 0..2 {
                    let input = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(960.0, 600.0))),
                        ..Default::default()
                    };
                    let _ = crate::ui_util::test_frame(&ctx, input, |ui| a.frame(ui));
                }
                assert!(a.settings.open, "{page:?} closed itself");
            }
        }
    }

    #[test]
    fn autodetect_sync_and_close_preserves_unmodified_paths() {
        let scratch_dir = std::env::temp_dir().join(format!(
            "umayu_settings_page_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&scratch_dir).expect("scratch dir");
        let _settings_path =
            crate::settings::TestSettingsPath::redirect(&scratch_dir.join("settings.json"));

        let mut a = App::for_tests();
        a.gameaudio.enabled = false;
        a.gameaudio.global.game_path.clear();
        a.gameaudio.jp.game_path.clear();

        a.open_settings(SettingsPage::GameAudio);
        a.settings.paths_loaded = true;
        a.settings.global_path_buf.clear();
        a.settings.jp_path_buf.clear();

        // Simulate async auto-detect populating Global and JP while Settings is open.
        let detected_global =
            r"C:\Users\Test\AppData\Local\..\LocalLow\Cygames\umamusume\".to_string();
        let detected_jp =
            r"C:\Users\Test\AppData\LocalLow\Cygames\UmamusumePrettyDerby_Jpn\".to_string();
        a.gameaudio
            .set_region_path(crate::gameaudio::GameRegion::Global, detected_global);
        a.gameaudio
            .set_region_path(crate::gameaudio::GameRegion::Jp, detected_jp);

        // Before frame sync: even if modal closes immediately, non-dirty buffers must NOT wipe it.
        a.commit_gameaudio_paths_if_changed();
        assert_eq!(
            a.gameaudio.global.game_path,
            crate::gameaudio::gamedir::normalize_path_str(
                r"C:\Users\Test\AppData\LocalLow\Cygames\umamusume"
            )
        );
        assert_eq!(
            a.gameaudio.jp.game_path,
            crate::gameaudio::gamedir::normalize_path_str(
                r"C:\Users\Test\AppData\LocalLow\Cygames\UmamusumePrettyDerby_Jpn"
            )
        );

        // Unmodified buffers sync to match auto-detected normalized paths.
        a.sync_unmodified_path_buffers();
        assert_eq!(a.settings.global_path_buf, a.gameaudio.global.game_path);
        assert_eq!(a.settings.jp_path_buf, a.gameaudio.jp.game_path);

        // Dirty buffer IS committed and normalized on modal close.
        a.settings.global_path_buf = r" D:\Custom\Local\..\Global\ ".to_string();
        a.settings.global_path_dirty = true;
        a.commit_gameaudio_paths_if_changed();
        assert!(!a.settings.global_path_dirty);
        assert_eq!(
            a.gameaudio.global.game_path,
            crate::gameaudio::gamedir::normalize_path_str(r"D:\Custom\Global")
        );
        let _ = std::fs::remove_dir_all(&scratch_dir);
    }

    #[test]
    fn region_paths_round_trip_and_empty_global_removes_the_key() {
        let scratch_dir = std::env::temp_dir().join(format!(
            "umayu_settings_page_region_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&scratch_dir).expect("scratch dir");
        let settings_file = scratch_dir.join("settings.json");
        let _settings_path = crate::settings::TestSettingsPath::redirect(&settings_file);

        let mut a = App::for_tests();
        a.gameaudio.enabled = false;
        a.gameaudio.global.game_path.clear();
        a.gameaudio.jp.game_path.clear();

        let global = r"C:\Users\Test\AppData\LocalLow\Cygames\umamusume";
        let jp = r"D:\Games\UmamusumeJP";
        assert!(a.gameaudio.set_region_path(
            crate::gameaudio::GameRegion::Global,
            format!("\"{global}\"")
        ));
        assert!(
            a.gameaudio
                .set_region_path(crate::gameaudio::GameRegion::Jp, jp.to_string())
        );

        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&settings_file).expect("settings written"),
        )
        .expect("json");
        assert_eq!(
            saved.get("game_path").and_then(|v| v.as_str()),
            Some(global)
        );
        assert_eq!(
            saved.get("gameaudio_jp_path").and_then(|v| v.as_str()),
            Some(jp)
        );

        assert!(
            a.gameaudio
                .set_region_path(crate::gameaudio::GameRegion::Global, "   ".to_string())
        );
        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&settings_file).expect("settings written again"),
        )
        .expect("json");
        assert!(saved.get("game_path").is_none());
        assert_eq!(
            saved.get("gameaudio_jp_path").and_then(|v| v.as_str()),
            Some(jp)
        );
        assert!(crate::settings::get("game_path").is_none());

        let _ = std::fs::remove_dir_all(&scratch_dir);
    }

    #[test]
    fn dirty_path_buffers_flush_on_exit() {
        let scratch_dir = std::env::temp_dir().join(format!(
            "umayu_settings_page_exit_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&scratch_dir).expect("scratch dir");
        let settings_file = scratch_dir.join("settings.json");
        let _settings_path = crate::settings::TestSettingsPath::redirect(&settings_file);

        let mut a = App::for_tests();
        a.open_settings(SettingsPage::GameAudio);
        a.settings.paths_loaded = true;
        a.settings.global_path_buf = r" D:\Custom\Global\ ".to_string();
        a.settings.global_path_dirty = true;

        a.flush_settings_paths();

        let saved: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&settings_file).expect("settings written on exit"),
        )
        .expect("json");
        assert_eq!(
            saved.get("game_path").and_then(|v| v.as_str()),
            Some(r"D:\Custom\Global")
        );
        let _ = std::fs::remove_dir_all(&scratch_dir);
    }
}
