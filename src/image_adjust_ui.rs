use eframe::egui;

use crate::image_adjust::{
    AdjustmentKind, ColorBalanceTone, ColorChannel, CurvesPreset, HueSatRange, ImageAdjustments,
    LevelsAdjust, hsl_to_rgb,
};
use crate::pdf_doc::Annotation;

pub const MAX_ADJUST_PREVIEW_DIM: u32 = 512;

/// Persistent UI state for an open Photoshop-style image adjustment dialog.
pub struct ActiveAdjustmentDialog {
    pub image_id: u64,
    pub page_uid: u64,
    pub kind: AdjustmentKind,
    pub initial_adjustments: ImageAdjustments,
    pub working_adjustments: ImageAdjustments,
    pub pre_edit_annotations: Vec<Annotation>,
    pub preview_enabled: bool,
    pub histogram: [[u32; 256]; 4],

    // Per-dialog UI navigation state
    pub levels_channel: ColorChannel,
    pub levels_drag: Option<LevelsDragHandle>,
    pub curves_channel: ColorChannel,
    pub selected_curve_point: usize,
    pub curves_dragging: Option<usize>,
    pub hue_sat_range: HueSatRange,
    pub color_balance_tone: ColorBalanceTone,

    // Cached downsampled base buffer + adjusted buffer + texture for silky 60fps interactive preview
    pub preview_base: Option<(u32, u32, Vec<u8>)>,
    pub preview_rgba_cache: Option<Vec<u8>>,
    pub preview_tex: Option<egui::TextureHandle>,
    pub preview_dirty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LevelsDragHandle {
    InputBlack,
    InputGamma,
    InputWhite,
    OutputBlack,
    OutputWhite,
}

pub enum DialogOutcome {
    Open,
    Ok,
    Cancel,
}

/// Draw the active Photoshop-style adjustment dialog and return whether it stayed open,
/// was confirmed (`OK`), or canceled (`Cancel` / `×`).
pub fn show_adjustment_window(
    ctx: &egui::Context,
    dialog: &mut ActiveAdjustmentDialog,
) -> (DialogOutcome, bool) {
    let mut window_open = true;
    let mut outcome = DialogOutcome::Open;
    let mut changed = false;

    let window_width = match dialog.kind {
        AdjustmentKind::Curves => 332.0,
        AdjustmentKind::Levels => 336.0,
        AdjustmentKind::HueSaturation => 348.0,
        AdjustmentKind::ColorBalance => 336.0,
        AdjustmentKind::BrightnessContrast | AdjustmentKind::Exposure | AdjustmentKind::Vibrance => {
            320.0
        }
    };

    let title = format!("{} (Image Adjustment)", dialog.kind.window_title());
    egui::Window::new(title)
        .id(egui::Id::unique("lipi_image_adjustment_window"))
        .open(&mut window_open)
        .collapsible(false)
        .resizable(false)
        .fixed_size(egui::vec2(window_width, 0.0))
        .default_pos(egui::pos2(
            (ctx.content_rect().right() - window_width - 28.0).max(20.0),
            120.0,
        ))
        .show(ctx, |ui| {
            // Subtle dark Photoshop-inspired inner padding
            ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);

            // Handle Delete/Backspace for removing selected curve control point
            if dialog.kind == AdjustmentKind::Curves && !ctx.egui_wants_keyboard_input() {
                let del_pressed = ctx.input(|i| {
                    i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace)
                });
                if del_pressed {
                    let ch = dialog.curves_channel;
                    let curve = dialog.working_adjustments.curves.channel_mut(ch);
                    let idx = dialog.selected_curve_point;
                    if curve.points.len() > 2 && idx > 0 && idx + 1 < curve.points.len() {
                        curve.remove_point(idx);
                        dialog.selected_curve_point = idx.saturating_sub(1);
                        changed = true;
                    }
                }
            }

            match dialog.kind {
                AdjustmentKind::BrightnessContrast => {
                    changed |= draw_brightness_contrast_ui(ui, dialog);
                }
                AdjustmentKind::Levels => {
                    changed |= draw_levels_ui(ui, dialog);
                }
                AdjustmentKind::Curves => {
                    changed |= draw_curves_ui(ui, dialog);
                }
                AdjustmentKind::Exposure => {
                    changed |= draw_exposure_ui(ui, dialog);
                }
                AdjustmentKind::Vibrance => {
                    changed |= draw_vibrance_ui(ui, dialog);
                }
                AdjustmentKind::HueSaturation => {
                    changed |= draw_hue_saturation_ui(ui, dialog);
                }
                AdjustmentKind::ColorBalance => {
                    changed |= draw_color_balance_ui(ui, dialog);
                }
            }

            ui.add_space(4.0);
            ui.separator();
            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut dialog.preview_enabled, "Preview")
                    .on_hover_text("Toggle live before/after preview on the PDF page")
                    .changed()
                {
                    dialog.preview_dirty = true;
                }

                let is_active = dialog.working_adjustments.is_kind_active(dialog.kind);
                if ui
                    .add_enabled(is_active, egui::Button::new("Reset"))
                    .on_hover_text("Reset this adjustment back to default values")
                    .clicked()
                {
                    dialog.working_adjustments.reset_kind(dialog.kind);
                    dialog.selected_curve_point = 0;
                    changed = true;
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(egui::RichText::new("OK").strong())
                                .fill(egui::Color32::from_rgb(44, 118, 210))
                                .min_size(egui::vec2(62.0, 24.0)),
                        )
                        .clicked()
                    {
                        outcome = DialogOutcome::Ok;
                    }
                    if ui
                        .add(egui::Button::new("Cancel").min_size(egui::vec2(62.0, 24.0)))
                        .clicked()
                    {
                        outcome = DialogOutcome::Cancel;
                    }
                });
            });
        });

    if !window_open && matches!(outcome, DialogOutcome::Open) {
        outcome = DialogOutcome::Cancel;
    }

    if changed {
        dialog.preview_dirty = true;
    }

    (outcome, changed)
}

// =============================================================================
// 1. Brightness / Contrast
// =============================================================================

fn draw_brightness_contrast_ui(ui: &mut egui::Ui, dialog: &mut ActiveAdjustmentDialog) -> bool {
    let bc = &mut dialog.working_adjustments.brightness_contrast;
    let mut changed = false;

    ui.horizontal(|ui| {
        ui.add_sized([76.0, 20.0], egui::Label::new("Brightness:"));
        changed |= ui
            .add(
                egui::DragValue::new(&mut bc.brightness)
                    .range(-150.0..=150.0)
                    .speed(0.5)
                    .fixed_decimals(0),
            )
            .changed();
    });
    changed |= ui
        .add(
            egui::Slider::new(&mut bc.brightness, -150.0..=150.0)
                .show_value(false)
                .trailing_fill(false),
        )
        .changed();

    ui.add_space(4.0);

    ui.horizontal(|ui| {
        ui.add_sized([76.0, 20.0], egui::Label::new("Contrast:"));
        changed |= ui
            .add(
                egui::DragValue::new(&mut bc.contrast)
                    .range(-50.0..=100.0)
                    .speed(0.5)
                    .fixed_decimals(0),
            )
            .changed();
    });
    changed |= ui
        .add(
            egui::Slider::new(&mut bc.contrast, -50.0..=100.0)
                .show_value(false)
                .trailing_fill(false),
        )
        .changed();

    ui.add_space(4.0);
    changed |= ui
        .checkbox(&mut bc.use_legacy, "Use Legacy")
        .on_hover_text(
            "Classic linear offset/slope (clips highlights & shadows) instead of tone-preserving curve.",
        )
        .changed();

    changed
}

// =============================================================================
// 2. Levels
// =============================================================================

fn draw_levels_ui(ui: &mut egui::Ui, dialog: &mut ActiveAdjustmentDialog) -> bool {
    let mut changed = false;

    ui.horizontal(|ui| {
        ui.label("Channel:");
        egui::ComboBox::from_id_salt("levels_channel_combo")
            .width(96.0)
            .selected_text(dialog.levels_channel.label())
            .show_ui(ui, |ui| {
                for ch in ColorChannel::ALL {
                    ui.selectable_value(&mut dialog.levels_channel, ch, ch.label());
                }
            });

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .button("Auto")
                .on_hover_text("Auto-stretch Red, Green, and Blue levels (0.1% clip)")
                .clicked()
            {
                dialog.working_adjustments.levels =
                    LevelsAdjust::auto_from_histogram(&dialog.histogram);
                changed = true;
            }
        });
    });

    let ch = dialog.levels_channel;
    let hist_color = channel_accent_color(ch);
    let hist = &dialog.histogram[ch as usize];

    ui.weak("Input Levels:");
    let hist_w = ui.available_width().max(240.0);
    let hist_h = 104.0;
    let (hist_rect, _) =
        ui.allocate_exact_size(egui::vec2(hist_w, hist_h), egui::Sense::hover());
    draw_histogram_box(ui.painter(), hist_rect, hist, hist_color, 1.0);

    // Three draggable triangle markers directly beneath the histogram (Black / Gamma / White)
    let level = dialog.working_adjustments.levels.channel_mut(ch);
    let marker_bar_h = 20.0;
    let (bar_rect, bar_resp) =
        ui.allocate_exact_size(egui::vec2(hist_w, marker_bar_h), egui::Sense::click_and_drag());
    let pad_x = 6.0;
    let track_l = bar_rect.left() + pad_x;
    let track_r = bar_rect.right() - pad_x;
    let track_w = (track_r - track_l).max(1.0);

    let in_b_x = track_l + (level.input_black as f32 / 255.0) * track_w;
    let in_w_x = track_l + (level.input_white as f32 / 255.0) * track_w;
    let gamma_t = gamma_to_handle_pos(level.gamma);
    let gamma_x = in_b_x + gamma_t * (in_w_x - in_b_x);

    if bar_resp.drag_started() || bar_resp.clicked() {
        if let Some(pos) = bar_resp.interact_pointer_pos() {
            let db = (pos.x - in_b_x).abs();
            let dg = (pos.x - gamma_x).abs();
            let dw = (pos.x - in_w_x).abs();
            dialog.levels_drag = if db <= dg && db <= dw {
                Some(LevelsDragHandle::InputBlack)
            } else if dw <= dg {
                Some(LevelsDragHandle::InputWhite)
            } else {
                Some(LevelsDragHandle::InputGamma)
            };
        }
    }

    if (bar_resp.dragged() || bar_resp.clicked())
        && let Some(pos) = bar_resp.interact_pointer_pos()
    {
        let u = ((pos.x - track_l) / track_w).clamp(0.0, 1.0);
        match dialog.levels_drag {
            Some(LevelsDragHandle::InputBlack) => {
                let max_b = level.input_white.saturating_sub(2);
                let new_b = (u * 255.0).round().clamp(0.0, max_b as f32) as u8;
                if new_b != level.input_black {
                    level.input_black = new_b;
                    changed = true;
                }
            }
            Some(LevelsDragHandle::InputWhite) => {
                let min_w = level.input_black.saturating_add(2);
                let new_w = (u * 255.0).round().clamp(min_w as f32, 255.0) as u8;
                if new_w != level.input_white {
                    level.input_white = new_w;
                    changed = true;
                }
            }
            Some(LevelsDragHandle::InputGamma) => {
                let span = (in_w_x - in_b_x).max(1.0);
                let t = ((pos.x - in_b_x) / span).clamp(0.001, 0.993);
                let new_g = handle_pos_to_gamma(t);
                if (new_g - level.gamma).abs() > 1e-3 {
                    level.gamma = (new_g * 100.0).round() / 100.0;
                    changed = true;
                }
            }
            _ => {}
        }
    }
    if bar_resp.drag_stopped() {
        dialog.levels_drag = None;
    }

    let p = ui.painter();
    p.line_segment(
        [egui::pos2(track_l, bar_rect.top() + 2.0), egui::pos2(track_r, bar_rect.top() + 2.0)],
        egui::Stroke::new(1.0, egui::Color32::from_gray(95)),
    );
    draw_level_triangle(p, in_b_x, bar_rect.top() + 2.0, egui::Color32::from_gray(20));
    draw_level_triangle(p, gamma_x, bar_rect.top() + 2.0, egui::Color32::from_gray(145));
    draw_level_triangle(p, in_w_x, bar_rect.top() + 2.0, egui::Color32::from_gray(245));

    // Three aligned numeric readouts
    ui.horizontal(|ui| {
        let max_b = level.input_white.saturating_sub(2);
        let mut ib = level.input_black as i32;
        if ui
            .add(egui::DragValue::new(&mut ib).range(0..=max_b as i32).speed(0.5))
            .on_hover_text("Input Black Point (0–253)")
            .changed()
        {
            level.input_black = ib.clamp(0, max_b as i32) as u8;
            changed = true;
        }

        ui.add_space((hist_w * 0.5 - 108.0).max(4.0));

        if ui
            .add(
                egui::DragValue::new(&mut level.gamma)
                    .range(0.01..=9.99)
                    .speed(0.01)
                    .fixed_decimals(2),
            )
            .on_hover_text("Midtone Gamma (0.01–9.99, higher brightens)")
            .changed()
        {
            changed = true;
        }

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let min_w = level.input_black.saturating_add(2);
            let mut iw = level.input_white as i32;
            if ui
                .add(egui::DragValue::new(&mut iw).range(min_w as i32..=255).speed(0.5))
                .on_hover_text("Input White Point (2–255)")
                .changed()
            {
                level.input_white = iw.clamp(min_w as i32, 255) as u8;
                changed = true;
            }
        });
    });

    ui.add_space(6.0);
    ui.weak("Output Levels:");

    let (grad_rect, _) =
        ui.allocate_exact_size(egui::vec2(hist_w, 16.0), egui::Sense::hover());
    let grad_inner = egui::Rect::from_min_max(
        egui::pos2(grad_rect.left() + pad_x, grad_rect.top()),
        egui::pos2(grad_rect.right() - pad_x, grad_rect.bottom()),
    );
    draw_gradient_bar(ui.painter(), grad_inner, 64, |t| {
        let g = (t * 255.0).round() as u8;
        egui::Color32::from_rgb(g, g, g)
    });
    ui.painter().rect_stroke(
        grad_inner,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui::Color32::from_gray(95)),
        egui::StrokeKind::Outside,
    );

    let (out_bar_rect, out_bar_resp) =
        ui.allocate_exact_size(egui::vec2(hist_w, marker_bar_h), egui::Sense::click_and_drag());
    let out_b_x = track_l + (level.output_black as f32 / 255.0) * track_w;
    let out_w_x = track_l + (level.output_white as f32 / 255.0) * track_w;

    if out_bar_resp.drag_started() || out_bar_resp.clicked() {
        if let Some(pos) = out_bar_resp.interact_pointer_pos() {
            let db = (pos.x - out_b_x).abs();
            let dw = (pos.x - out_w_x).abs();
            dialog.levels_drag = if db <= dw {
                Some(LevelsDragHandle::OutputBlack)
            } else {
                Some(LevelsDragHandle::OutputWhite)
            };
        }
    }
    if (out_bar_resp.dragged() || out_bar_resp.clicked())
        && let Some(pos) = out_bar_resp.interact_pointer_pos()
    {
        let u = ((pos.x - track_l) / track_w).clamp(0.0, 1.0);
        let val = (u * 255.0).round() as u8;
        match dialog.levels_drag {
            Some(LevelsDragHandle::OutputBlack) => {
                if val != level.output_black {
                    level.output_black = val;
                    changed = true;
                }
            }
            Some(LevelsDragHandle::OutputWhite) => {
                if val != level.output_white {
                    level.output_white = val;
                    changed = true;
                }
            }
            _ => {}
        }
    }
    if out_bar_resp.drag_stopped() {
        dialog.levels_drag = None;
    }

    draw_level_triangle(ui.painter(), out_b_x, out_bar_rect.top() + 2.0, egui::Color32::from_gray(20));
    draw_level_triangle(ui.painter(), out_w_x, out_bar_rect.top() + 2.0, egui::Color32::from_gray(245));

    ui.horizontal(|ui| {
        let mut ob = level.output_black as i32;
        if ui
            .add(egui::DragValue::new(&mut ob).range(0..=255).speed(0.5))
            .on_hover_text("Output Black Level (0–255)")
            .changed()
        {
            level.output_black = ob.clamp(0, 255) as u8;
            changed = true;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut ow = level.output_white as i32;
            if ui
                .add(egui::DragValue::new(&mut ow).range(0..=255).speed(0.5))
                .on_hover_text("Output White Level (0–255)")
                .changed()
            {
                level.output_white = ow.clamp(0, 255) as u8;
                changed = true;
            }
        });
    });

    changed
}

// =============================================================================
// 3. Curves
// =============================================================================

fn draw_curves_ui(ui: &mut egui::Ui, dialog: &mut ActiveAdjustmentDialog) -> bool {
    let mut changed = false;

    ui.horizontal(|ui| {
        ui.label("Preset:");
        egui::ComboBox::from_id_salt("curves_preset_combo")
            .width(142.0)
            .selected_text("Custom / Pick...")
            .show_ui(ui, |ui| {
                for preset in CurvesPreset::ALL {
                    if ui.selectable_label(false, preset.label()).clicked() {
                        let ch = dialog.curves_channel;
                        dialog.working_adjustments.curves.channel_mut(ch).points = preset.points();
                        dialog.selected_curve_point = 0;
                        changed = true;
                    }
                }
            });
    });

    ui.horizontal(|ui| {
        ui.label("Channel:");
        egui::ComboBox::from_id_salt("curves_channel_combo")
            .width(96.0)
            .selected_text(dialog.curves_channel.label())
            .show_ui(ui, |ui| {
                for ch in ColorChannel::ALL {
                    if ui
                        .selectable_value(&mut dialog.curves_channel, ch, ch.label())
                        .clicked()
                    {
                        dialog.selected_curve_point = 0;
                        dialog.curves_dragging = None;
                    }
                }
            });
    });

    let ch = dialog.curves_channel;
    let curve_color = channel_accent_color(ch);
    let hist = &dialog.histogram[ch as usize];

    let graph_size = 256.0;
    let bar_thick = 10.0;
    let (area_rect, _) = ui.allocate_exact_size(
        egui::vec2(graph_size + bar_thick + 6.0, graph_size + bar_thick + 6.0),
        egui::Sense::hover(),
    );
    let graph_rect = egui::Rect::from_min_size(
        egui::pos2(area_rect.left() + bar_thick + 6.0, area_rect.top()),
        egui::vec2(graph_size, graph_size),
    );
    let v_bar_rect = egui::Rect::from_min_size(
        egui::pos2(area_rect.left(), graph_rect.top()),
        egui::vec2(bar_thick, graph_size),
    );
    let h_bar_rect = egui::Rect::from_min_size(
        egui::pos2(graph_rect.left(), graph_rect.bottom() + 6.0),
        egui::vec2(graph_size, bar_thick),
    );

    // Side shadow->highlight gradient bars
    draw_vertical_gradient_bar(ui.painter(), v_bar_rect, 48, |t| {
        let g = ((1.0 - t) * 255.0).round() as u8;
        egui::Color32::from_rgb(g, g, g)
    });
    draw_gradient_bar(ui.painter(), h_bar_rect, 48, |t| {
        let g = (t * 255.0).round() as u8;
        egui::Color32::from_rgb(g, g, g)
    });

    // Graph background + histogram + 4x4 grid + diagonal identity line
    let p = ui.painter();
    p.rect_filled(graph_rect, egui::CornerRadius::ZERO, egui::Color32::from_gray(32));
    draw_histogram_box(p, graph_rect, hist, curve_color, 0.25);

    let grid_stroke = egui::Stroke::new(1.0, egui::Color32::from_gray(58));
    for i in 1..4 {
        let f = i as f32 / 4.0;
        let x = graph_rect.left() + f * graph_size;
        let y = graph_rect.top() + f * graph_size;
        p.line_segment(
            [egui::pos2(x, graph_rect.top()), egui::pos2(x, graph_rect.bottom())],
            grid_stroke,
        );
        p.line_segment(
            [egui::pos2(graph_rect.left(), y), egui::pos2(graph_rect.right(), y)],
            grid_stroke,
        );
    }
    p.line_segment(
        [graph_rect.left_bottom(), graph_rect.right_top()],
        egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
    );
    p.rect_stroke(
        graph_rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui::Color32::from_gray(105)),
        egui::StrokeKind::Outside,
    );

    // Interactive curve region
    let graph_resp = ui.interact(
        graph_rect,
        ui.scope_id().with(("curves_graph", ch as usize)),
        egui::Sense::click_and_drag(),
    );

    let to_screen = |pt: [f32; 2]| -> egui::Pos2 {
        egui::pos2(
            graph_rect.left() + pt[0] * graph_size,
            graph_rect.bottom() - pt[1] * graph_size,
        )
    };
    let to_norm = |pos: egui::Pos2| -> [f32; 2] {
        [
            ((pos.x - graph_rect.left()) / graph_size).clamp(0.0, 1.0),
            ((graph_rect.bottom() - pos.y) / graph_size).clamp(0.0, 1.0),
        ]
    };

    let curve = dialog.working_adjustments.curves.channel_mut(ch);

    // Right-click on a point removes it (when > 2 points exist)
    if graph_resp.secondary_clicked()
        && let Some(pos) = graph_resp.interact_pointer_pos()
    {
        if let Some((idx, _)) = curve
            .points
            .iter()
            .enumerate()
            .map(|(i, pt)| (i, to_screen(*pt).distance(pos)))
            .filter(|(_, d)| *d <= 12.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
        {
            if curve.remove_point(idx) {
                dialog.selected_curve_point = idx.min(curve.points.len().saturating_sub(1));
                dialog.curves_dragging = None;
                changed = true;
            }
        }
    }

    if graph_resp.drag_started()
        && let Some(pos) = graph_resp.interact_pointer_pos()
    {
        let hit = curve
            .points
            .iter()
            .enumerate()
            .map(|(i, pt)| (i, to_screen(*pt).distance(pos)))
            .filter(|(_, d)| *d <= 11.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i);

        if let Some(idx) = hit {
            dialog.selected_curve_point = idx;
            dialog.curves_dragging = Some(idx);
        } else {
            let norm = to_norm(pos);
            if let Some(new_idx) = curve.insert_point(norm[0], norm[1]) {
                dialog.selected_curve_point = new_idx;
                dialog.curves_dragging = Some(new_idx);
                changed = true;
            }
        }
    } else if graph_resp.clicked()
        && let Some(pos) = graph_resp.interact_pointer_pos()
    {
        let hit = curve
            .points
            .iter()
            .enumerate()
            .map(|(i, pt)| (i, to_screen(*pt).distance(pos)))
            .filter(|(_, d)| *d <= 11.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i);
        if let Some(idx) = hit {
            dialog.selected_curve_point = idx;
        } else {
            let norm = to_norm(pos);
            if let Some(new_idx) = curve.insert_point(norm[0], norm[1]) {
                dialog.selected_curve_point = new_idx;
                changed = true;
            }
        }
    }

    if graph_resp.dragged()
        && let Some(idx) = dialog.curves_dragging
        && let Some(pos) = graph_resp.interact_pointer_pos()
    {
        let norm = to_norm(pos);
        curve.move_point(idx, norm[0], norm[1]);
        changed = true;
    }
    if graph_resp.drag_stopped() {
        dialog.curves_dragging = None;
    }

    // Draw smooth spline curve
    let lut = curve.build_lut();
    let polyline: Vec<egui::Pos2> = lut
        .iter()
        .enumerate()
        .step_by(2)
        .map(|(i, &y)| to_screen([i as f32 / 255.0, y]))
        .chain(std::iter::once(to_screen([1.0, lut[255]])))
        .collect();
    ui.painter()
        .add(egui::Shape::line(polyline, egui::Stroke::new(2.0, curve_color)));

    // Draw control points
    let sel_idx = dialog.selected_curve_point.min(curve.points.len().saturating_sub(1));
    dialog.selected_curve_point = sel_idx;
    for (i, pt) in curve.points.iter().enumerate() {
        let sc = to_screen(*pt);
        if i == sel_idx {
            ui.painter().circle_filled(sc, 5.0, curve_color);
            ui.painter()
                .circle_stroke(sc, 5.5, egui::Stroke::new(1.5, egui::Color32::from_gray(20)));
        } else {
            ui.painter()
                .circle_filled(sc, 4.0, egui::Color32::from_gray(28));
            ui.painter()
                .circle_stroke(sc, 4.0, egui::Stroke::new(1.5, curve_color));
        }
    }

    // Numeric Input / Output fields for selected control point
    let pt = curve.points[sel_idx];
    let mut in_val = (pt[0] * 255.0).round() as i32;
    let mut out_val = (pt[1] * 255.0).round() as i32;
    ui.horizontal(|ui| {
        ui.label("Input:");
        let in_changed = ui
            .add(egui::DragValue::new(&mut in_val).range(0..=255).speed(0.5))
            .changed();
        ui.label("Output:");
        let out_changed = ui
            .add(egui::DragValue::new(&mut out_val).range(0..=255).speed(0.5))
            .changed();
        if in_changed || out_changed {
            curve.move_point(
                sel_idx,
                in_val.clamp(0, 255) as f32 / 255.0,
                out_val.clamp(0, 255) as f32 / 255.0,
            );
            changed = true;
        }
    });

    ui.weak("Click to add point · Drag to shape · Right-click or Del to remove.");

    changed
}

// =============================================================================
// 4. Exposure
// =============================================================================

fn draw_exposure_ui(ui: &mut egui::Ui, dialog: &mut ActiveAdjustmentDialog) -> bool {
    let exp = &mut dialog.working_adjustments.exposure;
    let mut changed = false;

    // Warped slider (-1..=1 -> -20..=+20 via signed square) so fine tweaks near 0 feel effortless.
    ui.horizontal(|ui| {
        ui.add_sized([114.0, 20.0], egui::Label::new("Exposure:"));
        changed |= ui
            .add(
                egui::DragValue::new(&mut exp.exposure)
                    .range(-20.0..=20.0)
                    .speed(0.02)
                    .fixed_decimals(2),
            )
            .changed();
    });
    let mut t = (exp.exposure.abs() / 20.0).sqrt().copysign(exp.exposure);
    if ui
        .add(
            egui::Slider::new(&mut t, -1.0..=1.0)
                .show_value(false)
                .trailing_fill(false),
        )
        .on_hover_text("Exposure in stops (-20.00 to +20.00; linear light)")
        .changed()
    {
        exp.exposure = (t * t.abs() * 20.0 * 100.0).round() / 100.0;
        changed = true;
    }

    ui.add_space(4.0);

    ui.horizontal(|ui| {
        ui.add_sized([114.0, 20.0], egui::Label::new("Offset:"));
        changed |= ui
            .add(
                egui::DragValue::new(&mut exp.offset)
                    .range(-0.5..=0.5)
                    .speed(0.001)
                    .fixed_decimals(4),
            )
            .changed();
    });
    changed |= ui
        .add(
            egui::Slider::new(&mut exp.offset, -0.5..=0.5)
                .show_value(false)
                .trailing_fill(false),
        )
        .on_hover_text("Darkens or lifts shadows/midtones in linear light")
        .changed();

    ui.add_space(4.0);

    ui.horizontal(|ui| {
        ui.add_sized([114.0, 20.0], egui::Label::new("Gamma Correction:"));
        changed |= ui
            .add(
                egui::DragValue::new(&mut exp.gamma)
                    .range(0.01..=9.99)
                    .speed(0.01)
                    .fixed_decimals(2),
            )
            .changed();
    });
    let mut g_pos = gamma_to_exp_slider(exp.gamma);
    if ui
        .add(
            egui::Slider::new(&mut g_pos, 0.0..=1.0)
                .show_value(false)
                .trailing_fill(false),
        )
        .on_hover_text("Adjusts midtone gamma (0.01–9.99, center = 1.00)")
        .changed()
    {
        exp.gamma = (exp_slider_to_gamma(g_pos) * 100.0).round() / 100.0;
        changed = true;
    }

    changed
}

// =============================================================================
// 5. Vibrance
// =============================================================================

fn draw_vibrance_ui(ui: &mut egui::Ui, dialog: &mut ActiveAdjustmentDialog) -> bool {
    let vib = &mut dialog.working_adjustments.vibrance;
    let mut changed = false;

    ui.horizontal(|ui| {
        ui.add_sized([76.0, 20.0], egui::Label::new("Vibrance:"));
        changed |= ui
            .add(
                egui::DragValue::new(&mut vib.vibrance)
                    .range(-100.0..=100.0)
                    .speed(0.5)
                    .fixed_decimals(0),
            )
            .changed();
    });
    changed |= draw_gradient_slider(ui, "vib_slider", &mut vib.vibrance, -100.0, 100.0, |t| {
        let s = t.clamp(0.0, 1.0);
        let (r, g, b) = hsl_to_rgb(205.0, s, 0.52);
        egui::Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
    });

    ui.add_space(6.0);

    ui.horizontal(|ui| {
        ui.add_sized([76.0, 20.0], egui::Label::new("Saturation:"));
        changed |= ui
            .add(
                egui::DragValue::new(&mut vib.saturation)
                    .range(-100.0..=100.0)
                    .speed(0.5)
                    .fixed_decimals(0),
            )
            .changed();
    });
    changed |= draw_gradient_slider(ui, "vib_sat_slider", &mut vib.saturation, -100.0, 100.0, |t| {
        let s = t.clamp(0.0, 1.0);
        let (r, g, b) = hsl_to_rgb(18.0, s, 0.5);
        egui::Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
    });

    changed
}

// =============================================================================
// 6. Hue / Saturation
// =============================================================================

fn draw_hue_saturation_ui(ui: &mut egui::Ui, dialog: &mut ActiveAdjustmentDialog) -> bool {
    let hs = &mut dialog.working_adjustments.hue_saturation;
    let mut changed = false;

    ui.horizontal(|ui| {
        ui.add_enabled_ui(!hs.colorize, |ui| {
            egui::ComboBox::from_id_salt("hue_sat_range_combo")
                .width(104.0)
                .selected_text(dialog.hue_sat_range.label())
                .show_ui(ui, |ui| {
                    for range in HueSatRange::ALL {
                        ui.selectable_value(&mut dialog.hue_sat_range, range, range.label());
                    }
                });
        });

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            changed |= ui
                .checkbox(&mut hs.colorize, "Colorize")
                .on_hover_text("Tint the entire image to a single hue")
                .changed();
        });
    });

    let center_hue = dialog.hue_sat_range.center_hue_deg().unwrap_or(0.0);
    let preview_hue = if hs.colorize {
        hs.colorize_hue
    } else {
        (center_hue + hs.entry(dialog.hue_sat_range).hue).rem_euclid(360.0)
    };

    if hs.colorize {
        ui.horizontal(|ui| {
            ui.add_sized([76.0, 20.0], egui::Label::new("Hue:"));
            changed |= ui
                .add(
                    egui::DragValue::new(&mut hs.colorize_hue)
                        .range(0.0..=360.0)
                        .speed(1.0)
                        .fixed_decimals(0),
                )
                .changed();
        });
        changed |= draw_gradient_slider(ui, "hs_col_h", &mut hs.colorize_hue, 0.0, 360.0, |t| {
            let (r, g, b) = hsl_to_rgb(t * 360.0, 0.9, 0.5);
            egui::Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
        });

        ui.horizontal(|ui| {
            ui.add_sized([76.0, 20.0], egui::Label::new("Saturation:"));
            changed |= ui
                .add(
                    egui::DragValue::new(&mut hs.colorize_saturation)
                        .range(0.0..=100.0)
                        .speed(0.5)
                        .fixed_decimals(0),
                )
                .changed();
        });
        changed |=
            draw_gradient_slider(ui, "hs_col_s", &mut hs.colorize_saturation, 0.0, 100.0, |t| {
                let (r, g, b) = hsl_to_rgb(preview_hue, t, 0.5);
                egui::Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
            });

        ui.horizontal(|ui| {
            ui.add_sized([76.0, 20.0], egui::Label::new("Lightness:"));
            changed |= ui
                .add(
                    egui::DragValue::new(&mut hs.colorize_lightness)
                        .range(-100.0..=100.0)
                        .speed(0.5)
                        .fixed_decimals(0),
                )
                .changed();
        });
        changed |=
            draw_gradient_slider(ui, "hs_col_l", &mut hs.colorize_lightness, -100.0, 100.0, |t| {
                let g = (t * 255.0).round() as u8;
                egui::Color32::from_rgb(g, g, g)
            });
    } else {
        let entry = hs.entry_mut(dialog.hue_sat_range);
        ui.horizontal(|ui| {
            ui.add_sized([76.0, 20.0], egui::Label::new("Hue:"));
            changed |= ui
                .add(
                    egui::DragValue::new(&mut entry.hue)
                        .range(-180.0..=180.0)
                        .speed(1.0)
                        .fixed_decimals(0),
                )
                .changed();
        });
        changed |= draw_gradient_slider(ui, "hs_hue", &mut entry.hue, -180.0, 180.0, |t| {
            let h = (center_hue + (t - 0.5) * 360.0).rem_euclid(360.0);
            let (r, g, b) = hsl_to_rgb(h, 0.85, 0.5);
            egui::Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
        });

        ui.horizontal(|ui| {
            ui.add_sized([76.0, 20.0], egui::Label::new("Saturation:"));
            changed |= ui
                .add(
                    egui::DragValue::new(&mut entry.saturation)
                        .range(-100.0..=100.0)
                        .speed(0.5)
                        .fixed_decimals(0),
                )
                .changed();
        });
        changed |= draw_gradient_slider(ui, "hs_sat", &mut entry.saturation, -100.0, 100.0, |t| {
            let (r, g, b) = hsl_to_rgb(preview_hue, t, 0.5);
            egui::Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
        });

        ui.horizontal(|ui| {
            ui.add_sized([76.0, 20.0], egui::Label::new("Lightness:"));
            changed |= ui
                .add(
                    egui::DragValue::new(&mut entry.lightness)
                        .range(-100.0..=100.0)
                        .speed(0.5)
                        .fixed_decimals(0),
                )
                .changed();
        });
        changed |= draw_gradient_slider(ui, "hs_lit", &mut entry.lightness, -100.0, 100.0, |t| {
            let g = (t * 255.0).round() as u8;
            egui::Color32::from_rgb(g, g, g)
        });
    }

    // Iconic Photoshop dual spectrum reference bars
    ui.add_space(6.0);
    let bar_w = ui.available_width().max(220.0);
    let (top_spec, _) = ui.allocate_exact_size(egui::vec2(bar_w, 12.0), egui::Sense::hover());
    draw_gradient_bar(ui.painter(), top_spec, 72, |t| {
        let (r, g, b) = hsl_to_rgb(t * 360.0, 0.9, 0.5);
        egui::Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
    });
    let shift_hue = hs.entry(dialog.hue_sat_range).hue + hs.entry(HueSatRange::Master).hue;
    let colorize = hs.colorize;
    let col_h = hs.colorize_hue;
    let col_s = hs.colorize_saturation / 100.0;
    let (bot_spec, _) = ui.allocate_exact_size(egui::vec2(bar_w, 12.0), egui::Sense::hover());
    draw_gradient_bar(ui.painter(), bot_spec, 72, |t| {
        let (h, s) = if colorize {
            (col_h, col_s)
        } else {
            ((t * 360.0 + shift_hue).rem_euclid(360.0), 0.9)
        };
        let (r, g, b) = hsl_to_rgb(h, s, 0.5);
        egui::Color32::from_rgb((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8)
    });

    changed
}

// =============================================================================
// 7. Color Balance
// =============================================================================

fn draw_color_balance_ui(ui: &mut egui::Ui, dialog: &mut ActiveAdjustmentDialog) -> bool {
    let cb = &mut dialog.working_adjustments.color_balance;
    let mut changed = false;

    ui.horizontal(|ui| {
        ui.label("Tone Balance:");
        for tone in ColorBalanceTone::ALL {
            ui.radio_value(&mut dialog.color_balance_tone, tone, tone.label());
        }
    });

    ui.add_space(4.0);
    let entry = cb.tone_mut(dialog.color_balance_tone);

    ui.horizontal(|ui| {
        ui.label("Color Levels:");
        changed |= ui
            .add(
                egui::DragValue::new(&mut entry.cyan_red)
                    .range(-100.0..=100.0)
                    .speed(0.5)
                    .fixed_decimals(0),
            )
            .changed();
        changed |= ui
            .add(
                egui::DragValue::new(&mut entry.magenta_green)
                    .range(-100.0..=100.0)
                    .speed(0.5)
                    .fixed_decimals(0),
            )
            .changed();
        changed |= ui
            .add(
                egui::DragValue::new(&mut entry.yellow_blue)
                    .range(-100.0..=100.0)
                    .speed(0.5)
                    .fixed_decimals(0),
            )
            .changed();
    });

    ui.add_space(4.0);
    draw_opposing_labels(ui, "Cyan", "Red");
    changed |= draw_gradient_slider(ui, "cb_cr", &mut entry.cyan_red, -100.0, 100.0, |t| {
        lerp_color3(
            egui::Color32::from_rgb(0, 210, 215),
            egui::Color32::from_gray(118),
            egui::Color32::from_rgb(225, 45, 45),
            t,
        )
    });

    draw_opposing_labels(ui, "Magenta", "Green");
    changed |= draw_gradient_slider(ui, "cb_mg", &mut entry.magenta_green, -100.0, 100.0, |t| {
        lerp_color3(
            egui::Color32::from_rgb(220, 45, 220),
            egui::Color32::from_gray(118),
            egui::Color32::from_rgb(45, 215, 65),
            t,
        )
    });

    draw_opposing_labels(ui, "Yellow", "Blue");
    changed |= draw_gradient_slider(ui, "cb_yb", &mut entry.yellow_blue, -100.0, 100.0, |t| {
        lerp_color3(
            egui::Color32::from_rgb(235, 220, 40),
            egui::Color32::from_gray(118),
            egui::Color32::from_rgb(45, 95, 235),
            t,
        )
    });

    ui.add_space(4.0);
    changed |= ui
        .checkbox(&mut cb.preserve_luminosity, "Preserve Luminosity")
        .on_hover_text("Keep original lightness intact while shifting color balance")
        .changed();

    changed
}

// =============================================================================
// Shared Photoshop-style drawing primitives
// =============================================================================

fn channel_accent_color(ch: ColorChannel) -> egui::Color32 {
    match ch {
        ColorChannel::Rgb => egui::Color32::from_gray(230),
        ColorChannel::Red => egui::Color32::from_rgb(235, 80, 80),
        ColorChannel::Green => egui::Color32::from_rgb(80, 215, 105),
        ColorChannel::Blue => egui::Color32::from_rgb(90, 155, 250),
    }
}

fn draw_histogram_box(
    painter: &egui::Painter,
    rect: egui::Rect,
    hist: &[u32; 256],
    color: egui::Color32,
    alpha_scale: f32,
) {
    if alpha_scale >= 0.9 {
        painter.rect_filled(rect, egui::CornerRadius::ZERO, egui::Color32::from_gray(28));
    }
    let max_bin = hist.iter().copied().max().unwrap_or(0);
    if max_bin == 0 {
        return;
    }
    // Slight soft compression on extreme single-bin spikes (e.g. white backgrounds) so midtones stay readable.
    let mut sorted: Vec<u32> = hist.iter().copied().filter(|&v| v > 0).collect();
    sorted.sort_unstable();
    let p98 = if sorted.is_empty() {
        max_bin
    } else {
        sorted[(sorted.len() * 98 / 100).min(sorted.len() - 1)]
    };
    let cap = (p98 as f32 * 1.25).max(max_bin as f32 * 0.2).max(1.0);

    let fill_color = egui::Color32::from_rgba_unmultiplied(
        color.r(),
        color.g(),
        color.b(),
        (color.a() as f32 * alpha_scale).round().clamp(0.0, 255.0) as u8,
    );

    let bin_w = rect.width() / 256.0;
    for (i, &count) in hist.iter().enumerate() {
        if count == 0 {
            continue;
        }
        let h_norm = (count as f32 / cap).clamp(0.0, 1.0);
        let h = h_norm * (rect.height() - 2.0);
        let x = rect.left() + i as f32 * bin_w;
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x, rect.bottom() - h),
                egui::pos2(x + bin_w.max(1.0), rect.bottom()),
            ),
            egui::CornerRadius::ZERO,
            fill_color,
        );
    }

    if alpha_scale >= 0.9 {
        painter.rect_stroke(
            rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui::Color32::from_gray(95)),
            egui::StrokeKind::Outside,
        );
    }
}

fn draw_level_triangle(painter: &egui::Painter, cx: f32, top_y: f32, fill: egui::Color32) {
    let pts = vec![
        egui::pos2(cx, top_y),
        egui::pos2(cx - 5.5, top_y + 10.5),
        egui::pos2(cx + 5.5, top_y + 10.5),
    ];
    painter.add(egui::Shape::convex_polygon(
        pts,
        fill,
        egui::Stroke::new(1.0, egui::Color32::from_gray(165)),
    ));
}

fn draw_gradient_bar(
    painter: &egui::Painter,
    rect: egui::Rect,
    steps: usize,
    color_fn: impl Fn(f32) -> egui::Color32,
) {
    let steps = steps.max(2);
    let step_w = rect.width() / steps as f32;
    for i in 0..steps {
        let t = (i as f32 + 0.5) / steps as f32;
        let x0 = rect.left() + i as f32 * step_w;
        let x1 = if i + 1 == steps {
            rect.right()
        } else {
            x0 + step_w + 0.5
        };
        painter.rect_filled(
            egui::Rect::from_min_max(egui::pos2(x0, rect.top()), egui::pos2(x1, rect.bottom())),
            egui::CornerRadius::ZERO,
            color_fn(t),
        );
    }
}

fn draw_vertical_gradient_bar(
    painter: &egui::Painter,
    rect: egui::Rect,
    steps: usize,
    color_fn: impl Fn(f32) -> egui::Color32,
) {
    let steps = steps.max(2);
    let step_h = rect.height() / steps as f32;
    for i in 0..steps {
        let t = (i as f32 + 0.5) / steps as f32;
        let y0 = rect.top() + i as f32 * step_h;
        let y1 = if i + 1 == steps {
            rect.bottom()
        } else {
            y0 + step_h + 0.5
        };
        painter.rect_filled(
            egui::Rect::from_min_max(egui::pos2(rect.left(), y0), egui::pos2(rect.right(), y1)),
            egui::CornerRadius::ZERO,
            color_fn(t),
        );
    }
}

fn draw_gradient_slider(
    ui: &mut egui::Ui,
    id_salt: &str,
    value: &mut f32,
    min: f32,
    max: f32,
    color_fn: impl Fn(f32) -> egui::Color32,
) -> bool {
    let w = ui.available_width().max(180.0);
    let (full_rect, resp) =
        ui.allocate_exact_size(egui::vec2(w, 20.0), egui::Sense::click_and_drag());
    let _ = id_salt;
    let pad_x = 6.0;
    let bar_rect = egui::Rect::from_min_max(
        egui::pos2(full_rect.left() + pad_x, full_rect.top() + 3.0),
        egui::pos2(full_rect.right() - pad_x, full_rect.top() + 12.0),
    );
    draw_gradient_bar(ui.painter(), bar_rect, 64, color_fn);
    ui.painter().rect_stroke(
        bar_rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui::Color32::from_gray(95)),
        egui::StrokeKind::Outside,
    );

    let mut changed = false;
    if (resp.dragged() || resp.clicked())
        && let Some(pos) = resp.interact_pointer_pos()
    {
        let u = ((pos.x - bar_rect.left()) / bar_rect.width().max(1.0)).clamp(0.0, 1.0);
        let new_val = (min + u * (max - min)).round();
        if (new_val - *value).abs() > 1e-4 {
            *value = new_val;
            changed = true;
        }
    }

    let t = ((*value - min) / (max - min).max(1e-5)).clamp(0.0, 1.0);
    let tx = bar_rect.left() + t * bar_rect.width();
    draw_level_triangle(ui.painter(), tx, bar_rect.bottom() - 1.0, egui::Color32::from_gray(235));

    changed
}

fn draw_opposing_labels(ui: &mut egui::Ui, left: &str, right: &str) {
    ui.horizontal(|ui| {
        ui.weak(left);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.weak(right);
        });
    });
}

fn lerp_color3(c0: egui::Color32, c1: egui::Color32, c2: egui::Color32, t: f32) -> egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    let (a, b, u) = if t < 0.5 {
        (c0, c1, t * 2.0)
    } else {
        (c1, c2, (t - 0.5) * 2.0)
    };
    let lerp = |x: u8, y: u8| (x as f32 * (1.0 - u) + y as f32 * u).round() as u8;
    egui::Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

// Photoshop Levels midtone gamma handle mapping:
// t = 0.5^gamma => gamma = 1.0 at center (0.5), higher gamma moves left (brighter), lower right (darker).
fn gamma_to_handle_pos(gamma: f32) -> f32 {
    0.5_f32.powf(gamma.clamp(0.01, 9.99)).clamp(0.001, 0.993)
}

fn handle_pos_to_gamma(t: f32) -> f32 {
    let t = t.clamp(0.001, 0.993);
    (t.ln() / 0.5_f32.ln()).clamp(0.01, 9.99)
}

// Exposure gamma slider mapping: left=0.01 (dark), center=1.00 (neutral), right=9.99 (bright).
fn gamma_to_exp_slider(gamma: f32) -> f32 {
    let g = gamma.clamp(0.01, 9.99);
    if g <= 1.0 {
        0.5 * ((g - 0.01) / 0.99).clamp(0.0, 1.0)
    } else {
        0.5 + 0.5 * (g.ln() / 9.99_f32.ln()).clamp(0.0, 1.0)
    }
}

fn exp_slider_to_gamma(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.5 {
        (0.01 + (t / 0.5) * 0.99).clamp(0.01, 1.0)
    } else {
        (9.99_f32.ln() * ((t - 0.5) / 0.5)).exp().clamp(1.0, 9.99)
    }
}
