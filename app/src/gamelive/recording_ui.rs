//! Shared Live 3D video-recording controls: the recording transport button, the compact basic
//! parameter strip the dock's Display & Capture cell draws, and the full parameter card of the
//! floating pop-up. Both surfaces draw from here so their labels, ranges, persistence and
//! disabled states can never drift apart.
//!
//! [`RecordingHub`] owns the editable [`VideoRecordingConfig`] and the one background FFmpeg
//! probe of the session; the Live tab holds it, so every surface (dock, pop-up, toolbar, F9 and
//! Settings) edits the same values. Nothing here touches the render loop: starting a recording
//! only sends `record_start` over the existing IPC, and Unity owns the capture.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, vec2};

use crate::gamelive::recording::{
    FfmpegProbeResult, VideoEncoder, VideoFormat, VideoFps, VideoQuality, VideoRecordingConfig,
    VideoResolution, open_video_dir, prepare_video_path, probe_async,
};
use crate::gamelive::unity_bridge::{UnityBridge, UnityRecordingState};
use crate::theme::pal;

/// Height of one compact control row in a dock cell.
const COMPACT_ROW_HEIGHT: f32 = 17.0;

/// Background FFmpeg discovery and encoder probe.
///
/// The scan runs once per session on a worker thread (`probe_async`); [`Self::poll`] drains its
/// result into the UI thread without ever blocking, and [`Self::recheck`] starts a fresh scan
/// when the executable path changes in Settings.
#[derive(Default)]
pub struct FfmpegProbeState {
    /// The last completed probe.
    result: Option<FfmpegProbeResult>,
    /// The in-flight probe, when one is running.
    pending: Option<Receiver<FfmpegProbeResult>>,
}

impl FfmpegProbeState {
    /// The last completed probe, if any.
    pub fn result(&self) -> Option<&FfmpegProbeResult> {
        self.result.as_ref()
    }

    /// Whether a probe is currently running.
    pub fn is_probing(&self) -> bool {
        self.pending.is_some()
    }

    /// The resolved FFmpeg executable of the last completed probe.
    pub fn ffmpeg_path(&self) -> Option<&Path> {
        self.result.as_ref().and_then(|r| r.path.as_deref())
    }

    /// Whether recording can start: a completed probe with a usable encoder.
    pub fn is_ready(&self) -> bool {
        self.result
            .as_ref()
            .is_some_and(FfmpegProbeResult::is_ready)
    }

    /// Starts a probe unless one is already running.
    pub fn ensure(&mut self) {
        if self.result.is_some() || self.pending.is_some() {
            return;
        }
        self.pending = Some(probe_async());
    }

    /// Drops the cached result and starts a fresh probe (the executable path changed).
    pub fn recheck(&mut self) {
        self.result = None;
        self.pending = Some(probe_async());
    }

    /// Collects a finished probe; called once per frame.
    pub fn poll(&mut self) {
        let Some(rx) = self.pending.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(result) => {
                self.result = Some(result);
                self.pending = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
            }
        }
    }
}

/// The persisted recording parameters plus the session's FFmpeg probe.
pub struct RecordingHub {
    /// The parameters the Dock, the Pop-up and Settings edit.
    pub config: VideoRecordingConfig,
    /// FFmpeg discovery/probe of this session.
    pub probe: FfmpegProbeState,
    /// A message the app should show as a toast on this frame.
    pending_toast: Option<String>,
}

impl Default for RecordingHub {
    fn default() -> Self {
        Self::new()
    }
}

impl RecordingHub {
    /// Loads the saved parameters; the FFmpeg probe starts lazily on first use.
    pub fn new() -> Self {
        Self {
            config: VideoRecordingConfig::load(),
            probe: FfmpegProbeState::default(),
            pending_toast: None,
        }
    }

    /// Collects the finished FFmpeg probe; called once per frame.
    pub fn poll(&mut self) {
        self.probe.poll();
    }

    /// Starts the FFmpeg probe if it has not run yet.
    pub fn ensure_probe(&mut self) {
        self.probe.ensure();
    }

    /// Re-runs the FFmpeg probe after the executable path changed.
    pub fn recheck_probe(&mut self) {
        self.probe.recheck();
    }

    /// Persists the recording parameters to `settings.json`.
    pub fn save(&self) {
        self.config.save();
    }

    /// Queues a message for the app's toast.
    pub fn push_toast(&mut self, msg: String) {
        self.pending_toast = Some(msg);
    }

    /// Takes the pending toast message, if any.
    pub fn take_toast(&mut self) -> Option<String> {
        self.pending_toast.take()
    }

    /// Opens the recording output folder in Windows Explorer.
    pub fn open_folder(&mut self) {
        if let Err(err) = open_video_dir(self.config.output_dir.as_deref()) {
            self.push_toast(err);
        }
    }
}

/// Starts a Live 3D recording of `music_id`. The output folder is created here, and the request
/// is validated before it reaches the socket; a failure is reported both as `Err` and as a toast.
pub fn start_recording(
    unity: &mut UnityBridge,
    hub: &mut RecordingHub,
    music_id: i64,
) -> Result<(), String> {
    hub.ensure_probe();
    let Some(ffmpeg) = hub.probe.ffmpeg_path().map(Path::to_path_buf) else {
        let err = t!("FFmpeg was not found. Set its path in Settings → Game Audio.").to_string();
        hub.push_toast(err.clone());
        return Err(err);
    };
    let path: PathBuf = prepare_video_path(music_id as i32, &hub.config)?;
    if unity.send_record_start(&path, &ffmpeg, &hub.config) {
        Ok(())
    } else {
        let err = unity
            .recording
            .last_error
            .clone()
            .unwrap_or_else(|| t!("The 3D window is not ready to record.").to_string());
        hub.push_toast(err.clone());
        Err(err)
    }
}

/// Stops the running recording; Unity finalises and muxes the file.
pub fn stop_recording(unity: &mut UnityBridge) {
    unity.send_record_stop();
}

/// Starts a recording when idle, stops it while one runs (the F9 / toolbar / dock action).
pub fn toggle_recording(unity: &mut UnityBridge, hub: &mut RecordingHub, music_id: i64) {
    if unity.recording.is_busy() {
        if unity.recording.active {
            stop_recording(unity);
        }
    } else {
        let _ = start_recording(unity, hub, music_id);
    }
}

/// The shared `⏺ Rec` / `⏹ mm:ss` / `⏳ Saving…` transport button.
///
/// Returns `Some(true)` when the user asked to start, `Some(false)` when they asked to stop and
/// `None` when nothing was clicked. The button is disabled (with an explanatory tooltip) while
/// FFmpeg is missing and while a session is finalising.
pub fn record_toggle_button(
    ui: &mut egui::Ui,
    rec: &UnityRecordingState,
    ready: bool,
    compact: bool,
) -> Option<bool> {
    let p = pal(ui);
    if rec.finalizing {
        let label = if compact { "⏳" } else { t!("⏳ Saving…") };
        let btn = egui::Button::new(RichText::new(label).size(9.5).color(p.warn))
            .fill(p.warn.gamma_multiply(0.12))
            .stroke(Stroke::new(1.0, p.warn.gamma_multiply(0.35)))
            .min_size(vec2(if compact { 24.0 } else { 72.0 }, COMPACT_ROW_HEIGHT))
            .corner_radius(CornerRadius::same(5));
        ui.add_enabled(false, btn)
            .on_hover_text(t!("Saving the recorded video…"));
        return None;
    }

    if rec.active {
        let label = if compact {
            "⏹".to_string()
        } else {
            format!("⏹ {}", rec.elapsed_label())
        };
        let btn = egui::Button::new(RichText::new(label).size(9.5).strong().color(p.bad))
            .fill(p.bad.gamma_multiply(0.16))
            .stroke(Stroke::new(1.0, p.bad.gamma_multiply(0.45)))
            .min_size(vec2(if compact { 24.0 } else { 72.0 }, COMPACT_ROW_HEIGHT))
            .corner_radius(CornerRadius::same(5));
        let resp = ui.add(btn).on_hover_text(t!(
            "Stop recording and save the MP4/MKV file with its audio track"
        ));
        return resp.clicked().then_some(false);
    }

    let label = if compact {
        "⏺".to_string()
    } else {
        t!("⏺ Rec").to_string()
    };
    let btn = egui::Button::new(RichText::new(label).size(9.5).strong().color(if ready {
        p.bad
    } else {
        p.weak
    }))
    .fill(if ready {
        p.bad.gamma_multiply(0.14)
    } else {
        Color32::TRANSPARENT
    })
    .stroke(Stroke::new(
        1.0,
        if ready {
            p.bad.gamma_multiply(0.40)
        } else {
            p.border
        },
    ))
    .min_size(vec2(if compact { 24.0 } else { 72.0 }, COMPACT_ROW_HEIGHT))
    .corner_radius(CornerRadius::same(5));
    let resp = ui.add_enabled(ready, btn).on_hover_text(if ready {
        t!("Record the Live 3D stage, with its audio, to the video folder (F9)")
    } else {
        t!("FFmpeg was not found. Set its path in Settings → Game Audio.")
    });
    resp.clicked().then_some(true)
}

/// The `🔴 REC mm:ss` / `⏳ Saving` badge the dock's transport strip shows beside the song id.
pub fn record_badge(ui: &mut egui::Ui, rec: &UnityRecordingState) {
    let p = pal(ui);
    let (text, color) = if rec.finalizing {
        (t!("⏳ Saving").to_string(), p.warn)
    } else {
        (format!("🔴 REC {}", rec.elapsed_label()), p.bad)
    };
    ui.label(
        RichText::new(text)
            .size(9.5)
            .strong()
            .color(color)
            .background_color(color.gamma_multiply(0.16)),
    );
}

/// The dock's ultra-compact basic parameter strip: `[Match▾] [60▾] [Standard▾] [MP4▾]`.
///
/// Returns `true` when a parameter changed, so the caller persists it once per edit instead of
/// every frame. The whole strip is dimmed and inert while a session is recording or finalising.
pub fn video_params_compact_row(
    ui: &mut egui::Ui,
    cfg: &mut VideoRecordingConfig,
    locked: bool,
    cell_w: f32,
) -> bool {
    let mut changed = false;
    // The cell may have already spent padding on its frame, so the strip always measures the
    // room it really has instead of trusting the nominal cell width.
    let avail = ui.available_width().min(cell_w);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        ui.add_enabled_ui(!locked, |ui| {
            ui.spacing_mut().button_padding = vec2(4.0, 1.0);
            let slot = ((avail - 3.0 * 3.0) / 4.0).max(30.0);
            changed |= compact_choice(
                ui,
                slot,
                &mut cfg.resolution,
                &VideoResolution::ALL,
                |v| v.short_label(),
                |v| v.tooltip(),
            );
            changed |= compact_choice(
                ui,
                slot,
                &mut cfg.fps,
                &VideoFps::ALL,
                |v| v.label(),
                |v| v.tooltip(),
            );
            changed |= compact_choice(
                ui,
                slot,
                &mut cfg.quality,
                &VideoQuality::ALL,
                |v| v.short_label(),
                |v| v.tooltip(),
            );
            changed |= compact_choice(
                ui,
                slot,
                &mut cfg.format,
                &VideoFormat::ALL,
                |v| v.label(),
                |v| v.tooltip(),
            );
        });
    });
    changed
}

/// One compact drop-down of the dock's parameter strip: a small `label ▾` button with a menu of
/// `options`. Returns `true` when the user picked another value.
#[allow(clippy::too_many_arguments)]
fn compact_choice<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    width: f32,
    value: &mut T,
    options: &[T],
    label: impl Fn(T) -> &'static str,
    tooltip: impl Fn(T) -> &'static str,
) -> bool {
    let p = pal(ui);
    let mut changed = false;
    let text = RichText::new(format!("{} ▾", label(*value)))
        .size(9.5)
        .color(p.text);
    // `truncate` is the invariant that keeps the strip inside the cell: a label wider than its
    // slot is elided instead of stretching the four-slot row past the cell's content box.
    let button = egui::Button::new(text)
        .truncate()
        .fill(p.input)
        .stroke(Stroke::new(1.0, p.border))
        .min_size(vec2(width, COMPACT_ROW_HEIGHT))
        .corner_radius(CornerRadius::same(5));
    let mut resp = ui.add_sized(vec2(width, COMPACT_ROW_HEIGHT), button);
    let tip = tooltip(*value);
    if !tip.is_empty() {
        resp = resp.on_hover_text(tip);
    }
    // `Popup::menu` toggles itself from the button response, so a click opens the menu and a
    // click on an entry (or anywhere else) closes it again.
    egui::Popup::menu(&resp)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .show(|ui| {
            ui.set_min_width(140.0);
            for option in options {
                if ui
                    .selectable_label(*value == *option, t!(label(*option)))
                    .on_hover_text(t!(tooltip(*option)))
                    .clicked()
                {
                    *value = *option;
                    changed = true;
                }
            }
        });
    changed
}

/// The pop-up's full `🎬 VIDEO RECORDING` card body: live status, start/stop, open folder and
/// every basic parameter. The transport and the folder button stay active, while the parameter
/// editors lock as soon as a session starts.
pub fn video_params_card_body(
    ui: &mut egui::Ui,
    unity: &mut UnityBridge,
    hub: &mut RecordingHub,
    music_id: Option<i64>,
) {
    let p = pal(ui);
    let rec = unity.recording.clone();
    let ready = hub.probe.is_ready();
    hub.ensure_probe();

    ui.horizontal(|ui| {
        let status = if rec.finalizing {
            RichText::new(t!("⏳ Saving…")).color(p.warn)
        } else if rec.active {
            RichText::new(format!("🔴 REC {}", rec.elapsed_label()))
                .strong()
                .color(p.bad)
        } else {
            RichText::new(t!("⚪ Idle")).color(p.weak)
        };
        ui.label(status.size(12.0));
        if rec.active {
            ui.label(
                RichText::new(tf!("{} frames", rec.frames))
                    .size(11.0)
                    .color(p.weak),
            );
            if rec.dropped_frames > 0 {
                ui.label(
                    RichText::new(tf!("{} dropped", rec.dropped_frames))
                        .size(11.0)
                        .color(p.warn),
                )
                .on_hover_text(t!(
                    "Frames the encoder had to skip because it fell behind the capture clock"
                ));
            }
        }
    });

    ui.add_space(5.0);
    ui.horizontal(|ui| {
        if let Some(start) = record_toggle_button(ui, &rec, ready, false) {
            match (start, music_id) {
                (true, Some(id)) => {
                    let _ = start_recording(unity, hub, id);
                }
                (false, _) => stop_recording(unity),
                (true, None) => hub.push_toast(t!("Load a song before recording.").to_string()),
            }
        }
        if rec.active {
            let stop = egui::Button::new(RichText::new(t!("⏹ Stop")).size(12.0).color(p.bad))
                .min_size(vec2(88.0, 22.0));
            if ui
                .add(stop)
                .on_hover_text(t!("Stop recording and save the file"))
                .clicked()
            {
                stop_recording(unity);
            }
        }
        if ui
            .button(RichText::new(t!("📁 Videos")).size(12.0))
            .on_hover_text(t!("Open the video folder in Windows Explorer"))
            .clicked()
        {
            hub.open_folder();
        }
    });

    if !ready {
        ui.add_space(4.0);
        if hub.probe.is_probing() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new(t!("Looking for FFmpeg…"))
                        .size(11.0)
                        .color(p.weak),
                );
            });
        } else {
            ui.label(
                RichText::new(t!(
                    "Recording needs FFmpeg. Set its path in Settings → Game Audio, or install it with: winget install Gyan.FFmpeg"
                ))
                .size(11.0)
                .color(p.warn),
            );
        }
    }

    ui.add_space(6.0);
    ui.separator();
    ui.add_space(4.0);
    let locked = rec.is_busy();
    let mut changed = false;
    ui.add_enabled_ui(!locked, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new(t!("Resolution:")).size(11.5).color(p.weak));
            changed |= full_combo(
                ui,
                "rec_res_full",
                190.0,
                &mut hub.config.resolution,
                &VideoResolution::ALL,
                |v| v.label(),
                |v| v.tooltip(),
            );
        });

        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t!("Frame rate:")).size(11.5).color(p.weak));
            let mut fps = hub.config.fps;
            let options = [
                (
                    VideoFps::Fps30,
                    t!("30 fps").to_string(),
                    t!("Record at 30 fps"),
                ),
                (
                    VideoFps::Fps60,
                    t!("60 fps").to_string(),
                    t!("Record at 60 fps"),
                ),
            ];
            crate::ui_util::segmented(ui, &mut fps, &options);
            if fps != hub.config.fps {
                hub.config.fps = fps;
                changed = true;
            }
        });

        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t!("Quality:")).size(11.5).color(p.weak));
            let mut quality = hub.config.quality;
            let options: Vec<(VideoQuality, String, &str)> = VideoQuality::ALL
                .into_iter()
                .map(|q| (q, t!(q.label()).to_string(), q.tooltip()))
                .collect();
            crate::ui_util::segmented(ui, &mut quality, &options);
            if quality != hub.config.quality {
                hub.config.quality = quality;
                changed = true;
            }
        });

        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t!("Format:")).size(11.5).color(p.weak));
            let mut format = hub.config.format;
            let options = [
                (
                    VideoFormat::Mp4,
                    "MP4".to_string(),
                    VideoFormat::Mp4.tooltip(),
                ),
                (
                    VideoFormat::Mkv,
                    "MKV".to_string(),
                    VideoFormat::Mkv.tooltip(),
                ),
            ];
            crate::ui_util::segmented(ui, &mut format, &options);
            if format != hub.config.format {
                hub.config.format = format;
                changed = true;
            }
        });

        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new(t!("Encoder:")).size(11.5).color(p.weak));
            changed |= full_combo(
                ui,
                "rec_encoder_full",
                190.0,
                &mut hub.config.encoder,
                &VideoEncoder::ALL,
                |v| v.label(),
                |v| v.tooltip(),
            );
        });

        ui.add_space(3.0);
        let mut audio = hub.config.include_audio;
        if ui
            .checkbox(&mut audio, t!("Record the Live 3D audio track (AAC)"))
            .on_hover_text(t!(
                "Mixes the song and its live vocals into the video; turn it off for a silent file"
            ))
            .changed()
        {
            hub.config.include_audio = audio;
            changed = true;
        }
    });

    ui.add_space(4.0);
    ui.label(
        RichText::new(match hub.probe.result() {
            Some(probe) if probe.is_ready() => {
                tf!(
                    "Saving to {}",
                    hub.config.output_dir.clone().unwrap_or_else(|| {
                        crate::gamelive::recording::resolve_video_dir(None)
                            .display()
                            .to_string()
                    })
                )
            }
            _ => t!("Videos are saved to the video folder set in Settings.").to_string(),
        })
        .size(10.5)
        .color(p.weak),
    );

    if changed {
        hub.save();
    }
}

/// A full-width drop-down of the pop-up card: the shared look of the Settings selectors.
fn full_combo<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    id: &str,
    width: f32,
    value: &mut T,
    options: &[T],
    label: impl Fn(T) -> &'static str,
    tooltip: impl Fn(T) -> &'static str,
) -> bool {
    let mut changed = false;
    let mut picked = *value;
    egui::ComboBox::from_id_salt(id)
        .selected_text(RichText::new(t!(label(*value))).size(11.5))
        .width(width)
        .show_ui(ui, |ui| {
            for option in options {
                if ui
                    .selectable_label(picked == *option, t!(label(*option)))
                    .on_hover_text(t!(tooltip(*option)))
                    .clicked()
                {
                    picked = *option;
                }
            }
        });
    if picked != *value {
        *value = picked;
        changed = true;
    }
    changed
}

/// The toolbar's compact record pill: a red `⏺` icon that turns into a live `⏹ mm:ss` while a
/// session runs. Drawn beside `🎤` so a recording can start or stop without opening a card.
pub fn record_pill(ui: &mut egui::Ui, rec: &UnityRecordingState, ready: bool) -> Option<bool> {
    let p = pal(ui);
    let (text, color, hover) = if rec.finalizing {
        ("⏳".to_string(), p.warn, t!("Saving the recorded video…"))
    } else if rec.active {
        (
            format!("⏹ {}", rec.elapsed_label()),
            p.bad,
            t!("Stop recording and save the video file"),
        )
    } else {
        (
            "⏺".to_string(),
            if ready { p.bad } else { p.weak },
            if ready {
                t!("Record the Live 3D stage with its audio (F9)")
            } else {
                t!("FFmpeg was not found. Set its path in Settings → Game Audio.")
            },
        )
    };
    let lit = rec.is_busy();
    let btn = egui::Button::new(RichText::new(text).size(12.5).color(color))
        .fill(if lit {
            color.gamma_multiply(0.18)
        } else {
            Color32::TRANSPARENT
        })
        .corner_radius(CornerRadius::same(6));
    let enabled = !rec.finalizing && (rec.active || ready);
    let resp = ui.add_enabled(enabled, btn).on_hover_text(hover);
    if resp.clicked() {
        Some(!rec.active)
    } else {
        None
    }
}
