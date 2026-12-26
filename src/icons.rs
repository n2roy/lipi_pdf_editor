use eframe::egui;

/// Crisp DPI-independent vector icons painted via `egui::Painter`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconKind {
    File,
    Pages,
    Prev,
    Next,
    Select,
    EditText,
    AddText,
    Highlight,
    InsertImage,
    AddShape,
    ColorBrush,
    CloneBrush,
    Eraser,
    Undo,
    Signatures,
    Info,
    Adjustments,
    ThemeToggle,
    AlignLeft,
    AlignCenter,
    AlignRight,
    LineSpacing,
    BulletList,
    NumberList,
    DecreaseIndent,
    IncreaseIndent,
    ClearFormatting,
    Eyedropper,
    Print,
    Help,
    Unlock,
    Compress,
    Search,
    Insert,
}

/// Draw a selectable toolbar button with a crisp left-aligned vector icon.
pub fn icon_selectable_button(
    ui: &mut egui::Ui,
    selected: bool,
    enabled: bool,
    icon: IconKind,
    label: &str,
) -> egui::Response {
    let text_color = if !enabled {
        ui.visuals().weak_text_color()
    } else if selected {
        ui.visuals().strong_text_color()
    } else {
        ui.visuals().text_color()
    };
    let padded = format!("     {label}");
    let btn = egui::Button::selectable(selected, egui::RichText::new(padded).color(text_color));
    let resp = ui.add_enabled(enabled, btn);
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(resp.rect.left() + 12.0, resp.rect.center().y),
        egui::vec2(14.0, 14.0),
    );
    paint_icon(
        ui.painter(),
        icon_rect,
        icon,
        text_color,
        ui.visuals().dark_mode,
    );
    resp
}

/// Draw a regular toolbar button with a crisp left-aligned vector icon.
pub fn icon_button(
    ui: &mut egui::Ui,
    enabled: bool,
    icon: IconKind,
    label: &str,
) -> egui::Response {
    let text_color = if enabled {
        ui.visuals().text_color()
    } else {
        ui.visuals().weak_text_color()
    };
    let padded = format!("     {label}");
    let resp = ui.add_enabled(enabled, egui::Button::new(padded));
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(resp.rect.left() + 12.0, resp.rect.center().y),
        egui::vec2(14.0, 14.0),
    );
    paint_icon(
        ui.painter(),
        icon_rect,
        icon,
        text_color,
        ui.visuals().dark_mode,
    );
    resp
}

/// Draw a `menu_button` with a crisp left-aligned vector icon.
pub fn icon_menu_button<R>(
    ui: &mut egui::Ui,
    icon: IconKind,
    label: &str,
    text_color: egui::Color32,
    icon_color: egui::Color32,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    let styled = egui::RichText::new(format!("     {label}")).color(text_color);
    let inner = ui.menu_button(styled, add_contents);
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(inner.response.rect.left() + 12.0, inner.response.rect.center().y),
        egui::vec2(14.0, 14.0),
    );
    paint_icon(
        ui.painter(),
        icon_rect,
        icon,
        icon_color,
        ui.visuals().dark_mode,
    );
    inner
}

/// Draw an icon-only square button (used for the far-right Light/Dark theme toggle).
pub fn icon_only_button(
    ui: &mut egui::Ui,
    icon: IconKind,
    size: egui::Vec2,
    tooltip: &str,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let visuals = ui.style().interact(&resp);
    let fill = if resp.hovered() || resp.is_pointer_button_down_on() {
        visuals.bg_fill
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter()
        .rect_filled(rect, egui::CornerRadius::same(4), fill);
    if resp.hovered() {
        ui.painter().rect_stroke(
            rect,
            egui::CornerRadius::same(4),
            visuals.bg_stroke,
            egui::StrokeKind::Inside,
        );
    }
    let icon_rect = if icon == IconKind::ThemeToggle {
        rect.shrink2(egui::vec2(2.0, 3.0))
    } else {
        rect.shrink(4.0)
    };
    paint_icon(
        ui.painter(),
        icon_rect,
        icon,
        ui.visuals().text_color(),
        ui.visuals().dark_mode,
    );
    resp.on_hover_text(tooltip)
}

/// Paint a crisp 14×14 (or scaled) vector icon inside `rect`.
pub fn paint_icon(
    p: &egui::Painter,
    rect: egui::Rect,
    icon: IconKind,
    color: egui::Color32,
    dark_mode: bool,
) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let u = s / 14.0;
    let stroke = egui::Stroke::new((1.35 * u).max(1.0), color);
    let thin = egui::Stroke::new((1.0 * u).max(0.9), color);
    let pt = |x: f32, y: f32| egui::pos2(rect.left() + x * u, rect.top() + y * u);

    match icon {
        IconKind::File => {
            let pts = vec![
                pt(3.0, 1.5),
                pt(8.5, 1.5),
                pt(11.5, 4.5),
                pt(11.5, 12.5),
                pt(3.0, 12.5),
            ];
            p.add(egui::Shape::closed_line(pts, stroke));
            p.line_segment([pt(8.5, 1.5), pt(8.5, 4.5)], thin);
            p.line_segment([pt(8.5, 4.5), pt(11.5, 4.5)], thin);
            p.line_segment([pt(4.8, 7.2), pt(9.6, 7.2)], thin);
            p.line_segment([pt(4.8, 9.7), pt(8.6, 9.7)], thin);
        }
        IconKind::Pages => {
            let back = egui::Rect::from_min_max(pt(4.5, 1.8), pt(11.8, 10.6));
            p.rect_stroke(back, egui::CornerRadius::same(1), thin, egui::StrokeKind::Inside);
            let front = egui::Rect::from_min_max(pt(2.2, 3.6), pt(9.5, 12.4));
            let bg = if dark_mode {
                egui::Color32::from_rgb(38, 42, 50)
            } else {
                egui::Color32::from_rgb(240, 243, 248)
            };
            p.rect_filled(front, egui::CornerRadius::same(1), bg);
            p.rect_stroke(front, egui::CornerRadius::same(1), stroke, egui::StrokeKind::Inside);
        }
        IconKind::Prev => {
            p.line_segment([pt(8.8, 2.8), pt(4.8, 7.0)], stroke);
            p.line_segment([pt(4.8, 7.0), pt(8.8, 11.2)], stroke);
        }
        IconKind::Next => {
            p.line_segment([pt(5.2, 2.8), pt(9.2, 7.0)], stroke);
            p.line_segment([pt(9.2, 7.0), pt(5.2, 11.2)], stroke);
        }
        IconKind::Select => {
            let arrow = vec![
                pt(3.4, 1.8),
                pt(11.2, 8.2),
                pt(7.2, 8.6),
                pt(8.8, 12.2),
                pt(7.0, 12.8),
                pt(5.4, 9.2),
                pt(3.4, 11.2),
            ];
            p.add(egui::Shape::convex_polygon(arrow, color, egui::Stroke::NONE));
        }
        IconKind::EditText => {
            // Crisp angled edit pencil over a horizontal text baseline.
            let body = vec![pt(4.2, 8.6), pt(9.8, 2.6), pt(11.6, 4.4), pt(6.0, 10.4)];
            p.add(egui::Shape::closed_line(body, stroke));
            let tip = vec![pt(3.0, 11.4), pt(4.2, 8.6), pt(6.0, 10.4)];
            p.add(egui::Shape::convex_polygon(
                tip,
                if dark_mode {
                    egui::Color32::from_rgb(100, 185, 255)
                } else {
                    egui::Color32::from_rgb(28, 105, 210)
                },
                egui::Stroke::NONE,
            ));
            p.line_segment([pt(1.8, 12.2), pt(12.2, 12.2)], thin);
        }
        IconKind::AddText => {
            p.line_segment([pt(2.6, 2.8), pt(11.4, 2.8)], egui::Stroke::new(1.8 * u, color));
            p.line_segment([pt(7.0, 2.8), pt(7.0, 11.8)], egui::Stroke::new(1.8 * u, color));
            p.line_segment([pt(2.6, 2.8), pt(2.6, 4.6)], thin);
            p.line_segment([pt(11.4, 2.8), pt(11.4, 4.6)], thin);
            p.line_segment([pt(5.0, 11.8), pt(9.0, 11.8)], thin);
        }
        IconKind::Highlight => {
            // Angled chisel highlighter body + warm yellow tip highlight
            let tip = vec![pt(2.0, 12.0), pt(4.8, 11.8), pt(5.6, 10.6), pt(3.2, 8.2)];
            p.add(egui::Shape::convex_polygon(
                tip,
                egui::Color32::from_rgb(245, 205, 35),
                thin,
            ));
            let body = vec![pt(3.6, 7.8), pt(9.6, 1.8), pt(12.2, 4.4), pt(6.2, 10.4)];
            p.add(egui::Shape::closed_line(body, stroke));
            p.line_segment([pt(1.8, 12.3), pt(9.5, 12.3)], egui::Stroke::new(1.8 * u, egui::Color32::from_rgb(245, 200, 30)));
        }
        IconKind::InsertImage => {
            let frame = egui::Rect::from_min_max(pt(1.8, 2.4), pt(12.2, 11.6));
            p.rect_stroke(frame, egui::CornerRadius::same(1), stroke, egui::StrokeKind::Inside);
            p.circle_filled(pt(4.8, 5.2), 1.2 * u, egui::Color32::from_rgb(240, 185, 50));
            let mtn = vec![pt(2.6, 10.6), pt(6.4, 6.2), pt(8.4, 8.6), pt(9.8, 7.2), pt(11.4, 10.6)];
            p.add(egui::Shape::line(mtn, thin));
        }
        IconKind::AddShape => {
            // Crisp overlapping circle, square, and triangle representing the Shapes gallery
            let accent = if dark_mode {
                egui::Color32::from_rgb(100, 190, 255)
            } else {
                egui::Color32::from_rgb(30, 115, 210)
            };
            p.circle_stroke(pt(5.0, 5.0), 3.0 * u, stroke);
            let sq = egui::Rect::from_min_max(pt(6.2, 5.6), pt(12.2, 11.6));
            p.rect_stroke(sq, egui::CornerRadius::same(1), egui::Stroke::new(1.25 * u, accent), egui::StrokeKind::Inside);
            let tri = vec![pt(4.2, 7.6), pt(7.6, 12.2), pt(1.2, 12.2)];
            p.add(egui::Shape::closed_line(tri, thin));
        }
        IconKind::ColorBrush => {
            // Artist paintbrush: wood/accent handle -> ferrule -> curved bristle tip
            let handle = vec![pt(12.2, 2.0), pt(10.8, 1.5), pt(5.8, 7.2), pt(7.0, 8.4)];
            p.add(egui::Shape::convex_polygon(
                handle,
                egui::Color32::from_rgb(210, 95, 65),
                egui::Stroke::NONE,
            ));
            p.line_segment([pt(5.4, 7.5), pt(6.8, 8.9)], egui::Stroke::new(1.6 * u, color));
            let tip = vec![pt(5.2, 8.2), pt(6.4, 9.4), pt(4.6, 11.6), pt(1.9, 12.2), pt(2.6, 9.8)];
            p.add(egui::Shape::convex_polygon(
                tip,
                egui::Color32::from_rgb(55, 145, 235),
                egui::Stroke::new(0.7 * u, color),
            ));
        }
        IconKind::CloneBrush => {
            // Overlapping twin circles representing cloning pixels from source to target
            let accent = if dark_mode {
                egui::Color32::from_rgb(100, 200, 255)
            } else {
                egui::Color32::from_rgb(25, 115, 205)
            };
            p.circle_stroke(pt(5.2, 5.4), 3.2 * u, egui::Stroke::new(1.25 * u, color));
            p.circle_filled(pt(8.8, 8.6), 3.2 * u, accent);
            p.circle_stroke(pt(8.8, 8.6), 3.2 * u, egui::Stroke::new(1.1 * u, color));
        }
        IconKind::Eraser => {
            // Angled two-tone eraser block with resting line
            let top = vec![pt(6.2, 2.6), pt(11.4, 2.6), pt(8.0, 8.2), pt(2.8, 8.2)];
            let side = vec![pt(2.8, 8.2), pt(8.0, 8.2), pt(6.4, 11.0), pt(1.8, 11.0)];
            p.add(egui::Shape::convex_polygon(
                side,
                egui::Color32::from_rgb(235, 130, 150),
                thin,
            ));
            p.add(egui::Shape::convex_polygon(
                top,
                if dark_mode {
                    egui::Color32::from_gray(205)
                } else {
                    egui::Color32::from_gray(238)
                },
                thin,
            ));
            p.line_segment([pt(1.5, 11.5), pt(12.2, 11.5)], stroke);
        }
        IconKind::Undo => {
            let arc = vec![
                pt(5.2, 4.4),
                pt(8.6, 4.4),
                pt(10.8, 6.2),
                pt(10.8, 8.8),
                pt(8.8, 10.6),
                pt(4.6, 10.6),
            ];
            p.add(egui::Shape::line(arc, stroke));
            p.line_segment([pt(5.2, 4.4), pt(2.8, 4.4)], stroke);
            p.line_segment([pt(2.8, 4.4), pt(5.0, 2.2)], stroke);
            p.line_segment([pt(2.8, 4.4), pt(5.0, 6.6)], stroke);
        }
        IconKind::Signatures => {
            let shield = vec![
                pt(7.0, 1.6),
                pt(11.5, 3.2),
                pt(11.0, 8.2),
                pt(7.0, 12.2),
                pt(3.0, 8.2),
                pt(2.5, 3.2),
            ];
            p.add(egui::Shape::closed_line(shield, stroke));
            let tick = vec![pt(4.8, 7.0), pt(6.5, 8.8), pt(9.5, 5.2)];
            p.add(egui::Shape::line(tick, stroke));
        }
        IconKind::Info => {
            p.circle_stroke(c, 5.4 * u, stroke);
            p.circle_filled(pt(7.0, 4.4), 0.9 * u, color);
            p.line_segment([pt(7.0, 6.5), pt(7.0, 10.1)], egui::Stroke::new(1.5 * u, color));
        }
        IconKind::Adjustments => {
            p.circle_stroke(c, 5.2 * u, stroke);
            let mut semi = Vec::with_capacity(14);
            for i in 0..=12 {
                let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * (i as f32 / 12.0);
                semi.push(egui::pos2(c.x + a.cos() * 5.0 * u, c.y + a.sin() * 5.0 * u));
            }
            p.add(egui::Shape::convex_polygon(semi, color, egui::Stroke::NONE));
        }
        IconKind::ThemeToggle => {
            // Exact match to the user's reference diagram:
            // - Crisp rectangular outline with clean white gap around an inner dark block.
            // - No center divider line.
            // - Light mode: dark block on the RIGHT half.
            // - Dark mode: dark block on the LEFT half.
            let snap = |v: f32| v.round();
            let outer = egui::Rect::from_min_max(
                egui::pos2(snap(rect.left()), snap(rect.top())),
                egui::pos2(snap(rect.right()), snap(rect.bottom())),
            );
            let (outer_bg, border_color, block_color) = if dark_mode {
                (
                    egui::Color32::from_rgb(176, 184, 196),
                    egui::Color32::from_rgb(142, 150, 164),
                    egui::Color32::from_rgb(38, 42, 48),
                )
            } else {
                (
                    egui::Color32::from_rgb(248, 250, 252),
                    egui::Color32::from_rgb(34, 38, 44),
                    egui::Color32::from_rgb(48, 52, 58),
                )
            };

            p.rect_filled(outer, egui::CornerRadius::ZERO, outer_bg);

            let stroke_w = 1.5;
            let gap = 2.0;
            let inner = outer.shrink(stroke_w * 0.5 + gap);
            let block_w = (inner.width() * 0.46).round().max(3.0);
            let block_rect = if dark_mode {
                // Dark mode -> solid dark block on LEFT side
                egui::Rect::from_min_max(
                    egui::pos2(snap(inner.left()), snap(inner.top())),
                    egui::pos2(snap(inner.left() + block_w), snap(inner.bottom())),
                )
            } else {
                // Light mode -> solid dark block on RIGHT side
                egui::Rect::from_min_max(
                    egui::pos2(snap(inner.right() - block_w), snap(inner.top())),
                    egui::pos2(snap(inner.right()), snap(inner.bottom())),
                )
            };
            p.rect_filled(block_rect, egui::CornerRadius::ZERO, block_color);

            p.rect_stroke(
                outer,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(stroke_w, border_color),
                egui::StrokeKind::Inside,
            );
        }
        IconKind::AlignLeft => {
            p.line_segment([pt(2.0, 3.0), pt(12.0, 3.0)], stroke);
            p.line_segment([pt(2.0, 6.0), pt(8.5, 6.0)], stroke);
            p.line_segment([pt(2.0, 9.0), pt(11.5, 9.0)], stroke);
            p.line_segment([pt(2.0, 11.8), pt(7.5, 11.8)], stroke);
        }
        IconKind::AlignCenter => {
            p.line_segment([pt(2.0, 3.0), pt(12.0, 3.0)], stroke);
            p.line_segment([pt(3.8, 6.0), pt(10.2, 6.0)], stroke);
            p.line_segment([pt(2.4, 9.0), pt(11.6, 9.0)], stroke);
            p.line_segment([pt(4.2, 11.8), pt(9.8, 11.8)], stroke);
        }
        IconKind::AlignRight => {
            p.line_segment([pt(2.0, 3.0), pt(12.0, 3.0)], stroke);
            p.line_segment([pt(5.5, 6.0), pt(12.0, 6.0)], stroke);
            p.line_segment([pt(2.5, 9.0), pt(12.0, 9.0)], stroke);
            p.line_segment([pt(6.5, 11.8), pt(12.0, 11.8)], stroke);
        }
        IconKind::LineSpacing => {
            // Up/down arrow on left + 3 lines on right
            p.line_segment([pt(3.2, 2.2), pt(3.2, 11.8)], stroke);
            p.line_segment([pt(3.2, 2.2), pt(1.5, 4.2)], thin);
            p.line_segment([pt(3.2, 2.2), pt(4.9, 4.2)], thin);
            p.line_segment([pt(3.2, 11.8), pt(1.5, 9.8)], thin);
            p.line_segment([pt(3.2, 11.8), pt(4.9, 9.8)], thin);
            p.line_segment([pt(6.6, 3.4), pt(12.2, 3.4)], stroke);
            p.line_segment([pt(6.6, 7.0), pt(12.2, 7.0)], stroke);
            p.line_segment([pt(6.6, 10.6), pt(12.2, 10.6)], stroke);
        }
        IconKind::BulletList => {
            for y in [3.2, 7.0, 10.8] {
                p.circle_filled(pt(2.6, y), 1.15 * u, color);
                p.line_segment([pt(5.2, y), pt(12.2, y)], stroke);
            }
        }
        IconKind::NumberList => {
            let font = egui::FontId::proportional((5.6 * u).max(5.0));
            for (label, y) in [("1", 3.0), ("2", 7.0), ("3", 11.0)] {
                p.text(pt(2.4, y), egui::Align2::CENTER_CENTER, label, font.clone(), color);
                p.line_segment([pt(5.4, y), pt(12.2, y)], stroke);
            }
        }
        IconKind::DecreaseIndent => {
            p.line_segment([pt(2.0, 2.8), pt(12.0, 2.8)], stroke);
            p.line_segment([pt(6.0, 5.8), pt(12.0, 5.8)], stroke);
            p.line_segment([pt(6.0, 8.6), pt(12.0, 8.6)], stroke);
            p.line_segment([pt(2.0, 11.5), pt(12.0, 11.5)], stroke);
            let tri = vec![pt(4.5, 5.1), pt(4.5, 9.3), pt(1.6, 7.2)];
            p.add(egui::Shape::convex_polygon(tri, color, egui::Stroke::NONE));
        }
        IconKind::IncreaseIndent => {
            p.line_segment([pt(2.0, 2.8), pt(12.0, 2.8)], stroke);
            p.line_segment([pt(6.0, 5.8), pt(12.0, 5.8)], stroke);
            p.line_segment([pt(6.0, 8.6), pt(12.0, 8.6)], stroke);
            p.line_segment([pt(2.0, 11.5), pt(12.0, 11.5)], stroke);
            let tri = vec![pt(1.6, 5.1), pt(1.6, 9.3), pt(4.5, 7.2)];
            p.add(egui::Shape::convex_polygon(tri, color, egui::Stroke::NONE));
        }
        IconKind::ClearFormatting => {
            // Stylized T with diagonal slash matching Google Docs clear formatting icon
            p.line_segment([pt(2.5, 2.8), pt(11.5, 2.8)], stroke);
            p.line_segment([pt(7.2, 2.8), pt(5.3, 11.4)], stroke);
            p.line_segment([pt(3.4, 11.4), pt(7.2, 11.4)], thin);
            p.line_segment([pt(2.2, 1.8), pt(12.0, 12.2)], egui::Stroke::new((1.4 * u).max(1.0), color));
        }
        IconKind::Eyedropper => {
            // Crisp diagonal pipette / color picker icon
            let bulb = vec![pt(9.0, 2.2), pt(11.8, 5.0), pt(10.0, 6.8), pt(7.2, 4.0)];
            p.add(egui::Shape::convex_polygon(bulb, color, egui::Stroke::NONE));
            p.line_segment([pt(6.3, 4.9), pt(9.1, 7.7)], egui::Stroke::new((1.5 * u).max(1.0), color));
            let tube = vec![pt(7.2, 5.8), pt(8.2, 6.8), pt(3.8, 11.2), pt(2.8, 10.2)];
            p.add(egui::Shape::closed_line(tube, thin));
            p.line_segment([pt(2.8, 10.2), pt(1.8, 12.2)], stroke);
            p.line_segment([pt(3.8, 11.2), pt(1.8, 12.2)], stroke);
        }
        IconKind::Print => {
            // Crisp printer icon: top paper, middle body, bottom output sheet
            let top = egui::Rect::from_min_max(pt(4.0, 1.8), pt(10.0, 5.2));
            p.rect_stroke(top, egui::CornerRadius::same(1), thin, egui::StrokeKind::Inside);
            let body = egui::Rect::from_min_max(pt(1.8, 5.0), pt(12.2, 9.6));
            p.rect_stroke(body, egui::CornerRadius::same(1), stroke, egui::StrokeKind::Inside);
            p.circle_filled(pt(10.2, 6.8), 0.75 * u, color);
            let sheet = egui::Rect::from_min_max(pt(4.0, 8.2), pt(10.0, 12.4));
            let bg = if dark_mode {
                egui::Color32::from_rgb(38, 42, 50)
            } else {
                egui::Color32::from_rgb(248, 250, 252)
            };
            p.rect_filled(sheet, egui::CornerRadius::same(1), bg);
            p.rect_stroke(sheet, egui::CornerRadius::same(1), thin, egui::StrokeKind::Inside);
            p.line_segment([pt(5.2, 10.0), pt(8.8, 10.0)], thin);
            p.line_segment([pt(5.2, 11.4), pt(8.0, 11.4)], thin);
        }
        IconKind::Help => {
            // Crisp circle with centered question mark (matches Info icon weight).
            p.circle_stroke(c, 5.4 * u, stroke);
            p.text(
                egui::pos2(c.x, c.y + 0.3 * u),
                egui::Align2::CENTER_CENTER,
                "?",
                egui::FontId::proportional((9.5 * u).max(8.5)),
                color,
            );
        }
        IconKind::Unlock => {
            // Crisp open-padlock icon for permanently unlocking a password-protected PDF.
            let body = egui::Rect::from_min_max(pt(2.6, 6.2), pt(11.4, 12.2));
            p.rect_stroke(body, egui::CornerRadius::same(1), stroke, egui::StrokeKind::Inside);
            p.circle_filled(pt(7.0, 9.0), 1.0 * u, color);
            p.line_segment([pt(7.0, 9.4), pt(7.0, 10.9)], thin);
            // Open shackle rising on the left, arcing over, and stopping above the right side.
            let shackle = vec![
                pt(4.5, 6.2),
                pt(4.5, 4.0),
                pt(5.2, 2.5),
                pt(7.0, 2.0),
                pt(8.8, 2.5),
                pt(9.5, 4.0),
            ];
            p.add(egui::Shape::line(shackle, stroke));
        }
        IconKind::Compress => {
            // Crisp document shrink / inward-arrows icon for Compress PDF.
            let box_rect = egui::Rect::from_min_max(pt(4.2, 4.2), pt(9.8, 9.8));
            p.rect_stroke(box_rect, egui::CornerRadius::same(1), thin, egui::StrokeKind::Inside);
            // Inward corner arrows pointing into the box.
            p.line_segment([pt(1.5, 1.5), pt(4.0, 4.0)], stroke);
            p.line_segment([pt(4.0, 2.2), pt(4.0, 4.0)], thin);
            p.line_segment([pt(2.2, 4.0), pt(4.0, 4.0)], thin);

            p.line_segment([pt(12.5, 1.5), pt(10.0, 4.0)], stroke);
            p.line_segment([pt(10.0, 2.2), pt(10.0, 4.0)], thin);
            p.line_segment([pt(11.8, 4.0), pt(10.0, 4.0)], thin);

            p.line_segment([pt(1.5, 12.5), pt(4.0, 10.0)], stroke);
            p.line_segment([pt(4.0, 11.8), pt(4.0, 10.0)], thin);
            p.line_segment([pt(2.2, 10.0), pt(4.0, 10.0)], thin);

            p.line_segment([pt(12.5, 12.5), pt(10.0, 10.0)], stroke);
            p.line_segment([pt(10.0, 11.8), pt(10.0, 10.0)], thin);
            p.line_segment([pt(11.8, 10.0), pt(10.0, 10.0)], thin);
        }
        IconKind::Search => {
            // Crisp magnifying glass icon for Search / Ctrl+F.
            p.circle_stroke(pt(6.1, 6.1), 3.9 * u, stroke);
            p.line_segment(
                [pt(9.0, 9.0), pt(12.3, 12.3)],
                egui::Stroke::new((1.65 * u).max(1.1), color),
            );
        }
        IconKind::Insert => {
            // Crisp rounded square with centered "+" for the Insert dropdown menu.
            let frame = egui::Rect::from_min_max(pt(2.0, 2.0), pt(12.0, 12.0));
            p.rect_stroke(frame, egui::CornerRadius::same(2), thin, egui::StrokeKind::Inside);
            p.line_segment([pt(7.0, 4.0), pt(7.0, 10.0)], stroke);
            p.line_segment([pt(4.0, 7.0), pt(10.0, 7.0)], stroke);
        }
    }
}
