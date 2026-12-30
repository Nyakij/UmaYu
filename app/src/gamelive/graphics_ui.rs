//! Shared Live 3D graphics controls: the anti-aliasing (MSAA / SMAA / FXAA) and lighting
//! (planar reflection / SSGI / SSAO) rows the integrated dock's cells and the floating popup's
//! cards both draw, so the two surfaces can never drift apart in labels, ranges or persistence.
//!
//! Every row writes through [`UnityBridge`], which owns the persisted state and pushes it to
//! `UmaYuLive`; weights persist on release (never per drag frame) and the `↺` reset restores
//! the calibrated default of each effect.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, vec2};

use crate::gamelive::unity_bridge::UnityBridge;
use crate::theme::pal;

/// Width reserved for the `↺` reset button inside a strength row, padding and spacing included.
const RESET_WIDTH: f32 = 26.0;

/// The narrowest a strength rail may get before it stops being usable.
const MIN_RAIL_WIDTH: f32 = 24.0;

/// The five Live 3D effects that share the same on/off latch plus a continuous `0..1`
/// strength: the two post anti-aliasing filters and the three lighting enhancements.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StrengthFx {
    Smaa,
    Fxaa,
    PlanarReflection,
    Ssgi,
    Ssao,
}

impl StrengthFx {
    /// The row label: the technical acronyms stay as-is in both languages, the lighting
    /// effects get a translated short name.
    fn label(self) -> &'static str {
        match self {
            Self::Smaa => "SMAA",
            Self::Fxaa => "FXAA",
            Self::PlanarReflection => t!("Planar Reflection"),
            Self::Ssgi => "SSGI",
            Self::Ssao => t!("SSAO / Contact"),
        }
    }

    /// The hover text explaining what the effect does and its range.
    fn tooltip(self) -> &'static str {
        match self {
            Self::Smaa => t!(
                "Morphological anti-aliasing: smooths thin anime outlines and hair edges (0% – 100%)"
            ),
            Self::Fxaa => t!(
                "Fast subpixel anti-aliasing: removes the residual shimmer left by MSAA (0% – 100%)"
            ),
            Self::PlanarReflection => {
                t!("Mirrors characters and stage lights onto the stage floor (0% – 100%)")
            }
            Self::Ssgi => t!(
                "Screen-space indirect light bounced from stage lights and LED screens (0% – 100%)"
            ),
            Self::Ssao => t!("Ambient occlusion and short-range contact shadows (0% – 100%)"),
        }
    }

    /// Whether the effect is currently switched on.
    fn enabled(self, unity: &UnityBridge) -> bool {
        match self {
            Self::Smaa => unity.smaa_enabled,
            Self::Fxaa => unity.fxaa_enabled,
            Self::PlanarReflection => unity.planar_reflection_enabled,
            Self::Ssgi => unity.ssgi_enabled,
            Self::Ssao => unity.ssao_enabled,
        }
    }

    /// The current strength `0..1`.
    fn weight(self, unity: &UnityBridge) -> f32 {
        match self {
            Self::Smaa => unity.smaa_weight,
            Self::Fxaa => unity.fxaa_weight,
            Self::PlanarReflection => unity.planar_reflection_weight,
            Self::Ssgi => unity.ssgi_weight,
            Self::Ssao => unity.ssao_weight,
        }
    }

    /// Sends the new on/off state to Unity and updates the optimistic local flag.
    fn set_enabled(self, unity: &mut UnityBridge, enabled: bool) {
        match self {
            Self::Smaa => {
                unity.set_smaa_enabled(enabled);
            }
            Self::Fxaa => {
                unity.set_fxaa_enabled(enabled);
            }
            Self::PlanarReflection => {
                unity.set_planar_reflection_enabled(enabled);
            }
            Self::Ssgi => {
                unity.set_ssgi_enabled(enabled);
            }
            Self::Ssao => {
                unity.set_ssao_enabled(enabled);
            }
        }
    }

    /// Sends the new strength to Unity for instant visual feedback.
    fn set_weight(self, unity: &mut UnityBridge, weight: f32) {
        match self {
            Self::Smaa => {
                unity.set_smaa_weight(weight);
            }
            Self::Fxaa => {
                unity.set_fxaa_weight(weight);
            }
            Self::PlanarReflection => {
                unity.set_planar_reflection_weight(weight);
            }
            Self::Ssgi => {
                unity.set_ssgi_weight(weight);
            }
            Self::Ssao => {
                unity.set_ssao_weight(weight);
            }
        }
    }

    /// Saves the effect's toggle and strength to `settings.json`.
    fn persist(self, unity: &UnityBridge) {
        match self {
            Self::Smaa => unity.persist_smaa(),
            Self::Fxaa => unity.persist_fxaa(),
            Self::PlanarReflection => unity.persist_planar_reflection(),
            Self::Ssgi => unity.persist_ssgi(),
            Self::Ssao => unity.persist_ssao(),
        }
    }

    /// Restores the calibrated default strength and persists it.
    fn reset(self, unity: &mut UnityBridge) {
        match self {
            Self::Smaa => unity.reset_smaa(),
            Self::Fxaa => unity.reset_fxaa(),
            Self::PlanarReflection => unity.reset_planar_reflection(),
            Self::Ssgi => unity.reset_ssgi(),
            Self::Ssao => unity.reset_ssao(),
        }
    }
}

/// The MSAA row: an on/off latch, the sample-count selector (dimmed while off) and the
/// effective-level badge Unity echoes when it clamps the request (16x → 8x).
pub(crate) fn msaa_row(ui: &mut egui::Ui, unity: &mut UnityBridge) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        let mut on = unity.msaa != 0;
        if ui
            .checkbox(&mut on, "MSAA")
            .on_hover_text(t!(
                "Hardware multisampling: the sharpest, most expensive anti-aliasing"
            ))
            .changed()
        {
            // `set_msaa` persists `gamelive_msaa` and remembers the level for the next toggle-on.
            unity.set_msaa_enabled(on);
        }

        let mut level = unity.msaa_armed_level();
        let options = [
            (2u32, "2x", t!("2x multisampling")),
            (4u32, "4x", t!("4x multisampling (default)")),
            (8u32, "8x", t!("8x multisampling")),
            (
                16u32,
                "16x",
                t!("16x multisampling (Unity URP clamps it to 8x)"),
            ),
        ];
        ui.add_enabled_ui(on, |ui| {
            // Tighter buttons keep the whole row inside the narrowest dock cell.
            ui.spacing_mut().button_padding.x = 4.0;
            compact_segmented(ui, &mut level, &options);
        });
        if on && level != unity.msaa {
            unity.set_msaa(level);
        }

        // Unity echoes the effective level (`msaa` on `evt:state`); show the clamp when it
        // differs from the request (e.g. 16x → 8x).
        if let Some(effective) = unity.msaa_effective {
            if effective != unity.msaa {
                ui.label(
                    RichText::new(tf!("→ {}x", effective))
                        .size(10.0)
                        .color(p.warn),
                );
            }
        }
    });
}

/// A one-line row for one [`StrengthFx`]: on/off latch, the strength slider with its percent
/// readout and a `↺` reset. The slider is dimmed and inert while the effect is off, but keeps
/// the saved strength so switching back on restores it.
pub(crate) fn strength_row(ui: &mut egui::Ui, unity: &mut UnityBridge, fx: StrengthFx, row_w: f32) {
    let p = pal(ui);
    let enabled = fx.enabled(unity);
    ui.horizontal(|ui| {
        let mut on = enabled;
        if ui
            .checkbox(&mut on, fx.label())
            .on_hover_text(fx.tooltip())
            .changed()
        {
            fx.set_enabled(unity, on);
            fx.persist(unity);
        }

        // The rail takes whatever the latch, the readout and the reset leave free, so a row
        // always fits the cell or card it is drawn in, whatever the language.
        let gap = ui.spacing().item_spacing.x;
        let used = ui.min_rect().width();
        let mut weight = fx.weight(unity);
        let mut readout = format!("{:.0}%", weight * 100.0);
        let readout_w = ui
            .painter()
            .layout_no_wrap(readout.clone(), egui::FontId::proportional(11.0), p.text)
            .size()
            .x;
        ui.add_enabled_ui(enabled, |ui| {
            // The slider draws no value of its own: the readout below is measured, so the row
            // width is exact instead of depending on a guessed reserve.
            let rail = (row_w - used - readout_w - RESET_WIDTH - 3.0 * gap).max(MIN_RAIL_WIDTH);
            ui.spacing_mut().slider_width = rail;
            let resp = ui
                .add(
                    egui::Slider::new(&mut weight, 0.0..=1.0)
                        .step_by(0.01)
                        .show_value(false),
                )
                .on_hover_text(fx.tooltip());
            if resp.changed() {
                readout = format!("{:.0}%", weight * 100.0);
                fx.set_weight(unity, weight);
            }
            if resp.drag_stopped() || (resp.clicked() && resp.changed()) {
                fx.persist(unity);
            }
            ui.label(RichText::new(&readout).size(11.0).color(p.weak));
            if ui
                .add(
                    egui::Button::new(RichText::new("↺").size(10.5).color(p.weak))
                        .min_size(vec2(RESET_WIDTH, 16.0))
                        .corner_radius(CornerRadius::same(5)),
                )
                .on_hover_text(t!("Reset to the calibrated default strength"))
                .clicked()
            {
                fx.reset(unity);
            }
        });
    });
}

/// Compact segmented selector sized for a dock cell (a popup card uses the larger
/// [`crate::ui_util::segmented`]).
pub(crate) fn compact_segmented<T, L>(ui: &mut egui::Ui, value: &mut T, options: &[(T, L, L)])
where
    T: PartialEq + Copy,
    L: AsRef<str>,
{
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.input)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::same(2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 1.5;
                let ordered: Vec<&(T, L, L)> = if ui.layout().prefer_right_to_left() {
                    options.iter().rev().collect()
                } else {
                    options.iter().collect()
                };
                for (v, label, hover) in ordered {
                    let on = *value == *v;
                    let text = RichText::new(label.as_ref()).size(10.5).color(if on {
                        p.text
                    } else {
                        p.weak
                    });
                    let b = egui::Button::new(text)
                        .fill(if on { p.raised } else { Color32::TRANSPARENT })
                        .stroke(if on {
                            Stroke::new(1.0, p.accent.gamma_multiply(0.7))
                        } else {
                            Stroke::NONE
                        })
                        .corner_radius(CornerRadius::same(5))
                        .min_size(vec2(0.0, 18.0));
                    let mut r = ui.add(b);
                    if !hover.as_ref().is_empty() {
                        r = r.on_hover_text(hover.as_ref());
                    }
                    if r.clicked() {
                        *value = *v;
                    }
                }
            });
        });
}
