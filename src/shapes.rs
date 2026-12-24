use std::f32::consts::{PI, TAU};

use eframe::egui;
use lopdf::Object;
use lopdf::content::Operation;

/// All 23 vector shapes shown in the Lipi Shapes gallery (7 per row).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShapeKind {
    // Row 1
    Line,
    Curve,
    Oval,
    #[default]
    Rectangle,
    RoundedRect,
    Polygon,
    Triangle,
    // Row 2
    RightTriangle,
    Diamond,
    Pentagon,
    Hexagon,
    RightArrow,
    LeftArrow,
    UpArrow,
    // Row 3
    DownArrow,
    FourPointStar,
    FivePointStar,
    SixPointStar,
    RoundedCallout,
    OvalCallout,
    CloudCallout,
    // Row 4
    Heart,
    Lightning,
}

impl ShapeKind {
    pub const ALL: [Self; 23] = [
        Self::Line,
        Self::Curve,
        Self::Oval,
        Self::Rectangle,
        Self::RoundedRect,
        Self::Polygon,
        Self::Triangle,
        Self::RightTriangle,
        Self::Diamond,
        Self::Pentagon,
        Self::Hexagon,
        Self::RightArrow,
        Self::LeftArrow,
        Self::UpArrow,
        Self::DownArrow,
        Self::FourPointStar,
        Self::FivePointStar,
        Self::SixPointStar,
        Self::RoundedCallout,
        Self::OvalCallout,
        Self::CloudCallout,
        Self::Heart,
        Self::Lightning,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Line => "Line",
            Self::Curve => "Curve",
            Self::Oval => "Oval",
            Self::Rectangle => "Rectangle",
            Self::RoundedRect => "Rounded Rect",
            Self::Polygon => "Polygon",
            Self::Triangle => "Triangle",
            Self::RightTriangle => "Right Triangle",
            Self::Diamond => "Diamond",
            Self::Pentagon => "Pentagon",
            Self::Hexagon => "Hexagon",
            Self::RightArrow => "Right Arrow",
            Self::LeftArrow => "Left Arrow",
            Self::UpArrow => "Up Arrow",
            Self::DownArrow => "Down Arrow",
            Self::FourPointStar => "4-Point Star",
            Self::FivePointStar => "5-Point Star",
            Self::SixPointStar => "6-Point Star",
            Self::RoundedCallout => "Rounded Callout",
            Self::OvalCallout => "Oval Callout",
            Self::CloudCallout => "Cloud Callout",
            Self::Heart => "Heart",
            Self::Lightning => "Lightning",
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::Line | Self::Curve)
    }

    /// Generate vector vertices in centered local display space (`[-w/2..+w/2, -h/2..+h/2]`,
    /// where `+x` is right and `+y` is down). When `flip_y` is true for open paths (`Line`,
    /// `Curve`), vertices are mirrored vertically so `/` and `\` orientations are preserved.
    pub fn build_geometry(self, w: f32, h: f32, flip_y: bool) -> ShapeGeometry {
        let w = w.max(1.0);
        let h = h.max(1.0);
        let hw = w * 0.5;
        let hh = h * 0.5;
        let norm = |nx: f32, ny: f32| -> [f32; 2] { [nx * hw, ny * hh] };

        match self {
            Self::Line => {
                let pts = if flip_y {
                    vec![[-hw, hh], [hw, -hh]]
                } else {
                    vec![[-hw, -hh], [hw, hh]]
                };
                ShapeGeometry::Open(pts)
            }
            Self::Curve => {
                // Smooth cubic S-curve matching the classic Paint wave icon.
                let steps = 32usize;
                let p0 = [-hw, hh * 0.8];
                let p1 = [-hw * 0.35, -hh * 2.1];
                let p2 = [hw * 0.35, hh * 2.1];
                let p3 = [hw, -hh * 0.8];
                let mut pts = Vec::with_capacity(steps + 1);
                for i in 0..=steps {
                    let t = i as f32 / steps as f32;
                    let mt = 1.0 - t;
                    let x = mt * mt * mt * p0[0]
                        + 3.0 * mt * mt * t * p1[0]
                        + 3.0 * mt * t * t * p2[0]
                        + t * t * t * p3[0];
                    let mut y = mt * mt * mt * p0[1]
                        + 3.0 * mt * mt * t * p1[1]
                        + 3.0 * mt * t * t * p2[1]
                        + t * t * t * p3[1];
                    y = y.clamp(-hh, hh);
                    if flip_y {
                        y = -y;
                    }
                    pts.push([x, y]);
                }
                ShapeGeometry::Open(pts)
            }
            Self::Oval => {
                let segs = 64usize;
                let mut pts = Vec::with_capacity(segs);
                for i in 0..segs {
                    let a = TAU * (i as f32) / (segs as f32);
                    pts.push([a.cos() * hw, a.sin() * hh]);
                }
                ShapeGeometry::Closed(pts)
            }
            Self::Rectangle => ShapeGeometry::Closed(vec![
                [-hw, -hh],
                [hw, -hh],
                [hw, hh],
                [-hw, hh],
            ]),
            Self::RoundedRect => {
                let r = (w.min(h) * 0.22).min(hw).min(hh);
                let segs = 8usize;
                let corners = [
                    (hw - r, -hh + r, -PI * 0.5, 0.0),
                    (hw - r, hh - r, 0.0, PI * 0.5),
                    (-hw + r, hh - r, PI * 0.5, PI),
                    (-hw + r, -hh + r, PI, PI * 1.5),
                ];
                let mut pts = Vec::with_capacity(corners.len() * (segs + 1));
                for (cx, cy, a0, a1) in corners {
                    for i in 0..=segs {
                        let t = i as f32 / segs as f32;
                        let a = a0 + (a1 - a0) * t;
                        pts.push([cx + a.cos() * r, cy + a.sin() * r]);
                    }
                }
                ShapeGeometry::Closed(pts)
            }
            Self::Polygon => {
                // Classic MS Paint L-notch polygon shape matching the reference icon.
                ShapeGeometry::Closed(vec![
                    norm(-0.22, -1.0),
                    norm(0.32, -1.0),
                    norm(0.08, 0.08),
                    norm(0.45, 0.08),
                    norm(0.68, -0.35),
                    norm(1.0, 1.0),
                    norm(-1.0, 1.0),
                ])
            }
            Self::Triangle => ShapeGeometry::Closed(vec![
                norm(0.0, -1.0),
                norm(1.0, 1.0),
                norm(-1.0, 1.0),
            ]),
            Self::RightTriangle => ShapeGeometry::Closed(vec![
                norm(-1.0, -1.0),
                norm(1.0, 1.0),
                norm(-1.0, 1.0),
            ]),
            Self::Diamond => ShapeGeometry::Closed(vec![
                norm(0.0, -1.0),
                norm(1.0, 0.0),
                norm(0.0, 1.0),
                norm(-1.0, 0.0),
            ]),
            Self::Pentagon => ShapeGeometry::Closed(regular_polygon(5, hw, hh, -PI * 0.5)),
            Self::Hexagon => ShapeGeometry::Closed(regular_polygon(6, hw, hh, -PI * 0.5)),
            Self::RightArrow => ShapeGeometry::Closed(vec![
                norm(-1.0, -0.42),
                norm(0.05, -0.42),
                norm(0.05, -0.95),
                norm(1.0, 0.0),
                norm(0.05, 0.95),
                norm(0.05, 0.42),
                norm(-1.0, 0.42),
            ]),
            Self::LeftArrow => ShapeGeometry::Closed(vec![
                norm(1.0, -0.42),
                norm(-0.05, -0.42),
                norm(-0.05, -0.95),
                norm(-1.0, 0.0),
                norm(-0.05, 0.95),
                norm(-0.05, 0.42),
                norm(1.0, 0.42),
            ]),
            Self::UpArrow => ShapeGeometry::Closed(vec![
                norm(-0.42, 1.0),
                norm(-0.42, -0.05),
                norm(-0.95, -0.05),
                norm(0.0, -1.0),
                norm(0.95, -0.05),
                norm(0.42, -0.05),
                norm(0.42, 1.0),
            ]),
            Self::DownArrow => ShapeGeometry::Closed(vec![
                norm(-0.42, -1.0),
                norm(-0.42, 0.05),
                norm(-0.95, 0.05),
                norm(0.0, 1.0),
                norm(0.95, 0.05),
                norm(0.42, 0.05),
                norm(0.42, -1.0),
            ]),
            Self::FourPointStar => {
                ShapeGeometry::Closed(star_polygon(4, hw, hh, 0.34, -PI * 0.5))
            }
            Self::FivePointStar => {
                ShapeGeometry::Closed(star_polygon(5, hw, hh, 0.42, -PI * 0.5))
            }
            Self::SixPointStar => {
                ShapeGeometry::Closed(star_polygon(6, hw, hh, 0.48, -PI * 0.5))
            }
            Self::RoundedCallout => {
                let body_top = -hh;
                let body_bot = hh * 0.42;
                let body_h = body_bot - body_top;
                let r = (w.min(body_h) * 0.25).min(hw * 0.5).min(body_h * 0.45);
                let segs = 6usize;
                let mut pts = Vec::new();
                // Top-right arc
                append_arc(&mut pts, hw - r, body_top + r, r, -PI * 0.5, 0.0, segs);
                // Bottom-right arc
                append_arc(&mut pts, hw - r, body_bot - r, r, 0.0, PI * 0.5, segs);
                // Speech tail on bottom-left
                pts.push([-hw * 0.12, body_bot]);
                pts.push([-hw * 0.58, hh]);
                pts.push([-hw * 0.42, body_bot]);
                // Bottom-left arc
                append_arc(&mut pts, -hw + r, body_bot - r, r, PI * 0.5, PI, segs);
                // Top-left arc
                append_arc(&mut pts, -hw + r, body_top + r, r, PI, PI * 1.5, segs);
                ShapeGeometry::Closed(pts)
            }
            Self::OvalCallout => {
                let body_cy = -hh * 0.18;
                let ry = hh * 0.78;
                let segs = 48usize;
                let mut pts = Vec::with_capacity(segs + 3);
                // Start just after the tail (angle ~128°) and sweep around until ~104°.
                let a_start = 128.0_f32.to_radians();
                let a_end = (104.0 + 360.0_f32).to_radians();
                for i in 0..=segs {
                    let t = i as f32 / segs as f32;
                    let a = a_start + (a_end - a_start) * t;
                    pts.push([a.cos() * hw, body_cy + a.sin() * ry]);
                }
                pts.push([-hw * 0.62, hh]);
                ShapeGeometry::Closed(pts)
            }
            Self::CloudCallout => {
                // Scalloped cloud contour + tail notch at bottom-left.
                let body_cy = -hh * 0.12;
                let rx = hw * 0.88;
                let ry = hh * 0.72;
                let lobes = 10.0_f32;
                let segs = 72usize;
                let mut pts = Vec::with_capacity(segs + 2);
                let a_start = 128.0_f32.to_radians();
                let a_end = (108.0 + 360.0_f32).to_radians();
                for i in 0..=segs {
                    let t = i as f32 / segs as f32;
                    let a = a_start + (a_end - a_start) * t;
                    let puff = 1.0 + 0.13 * (a * lobes).sin().abs();
                    pts.push([a.cos() * rx * puff, body_cy + a.sin() * ry * puff]);
                }
                pts.push([-hw * 0.56, hh]);
                ShapeGeometry::Closed(pts)
            }
            Self::Heart => {
                let segs = 64usize;
                let mut raw = Vec::with_capacity(segs);
                let mut min_x = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for i in 0..segs {
                    let t = TAU * (i as f32) / (segs as f32);
                    let x = 16.0 * t.sin().powi(3);
                    let y = -(13.0 * t.cos()
                        - 5.0 * (2.0 * t).cos()
                        - 2.0 * (3.0 * t).cos()
                        - (4.0 * t).cos());
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                    raw.push([x, y]);
                }
                let cx = (min_x + max_x) * 0.5;
                let cy = (min_y + max_y) * 0.5;
                let rw = (max_x - min_x).max(1.0);
                let rh = (max_y - min_y).max(1.0);
                let pts = raw
                    .into_iter()
                    .map(|[x, y]| [(x - cx) / rw * w, (y - cy) / rh * h])
                    .collect();
                ShapeGeometry::Closed(pts)
            }
            Self::Lightning => ShapeGeometry::Closed(vec![
                norm(-0.18, -1.0),
                norm(0.45, -1.0),
                norm(0.08, -0.18),
                norm(0.55, -0.18),
                norm(-0.22, 1.0),
                norm(0.02, 0.08),
                norm(-0.55, 0.08),
            ]),
        }
    }
}

#[derive(Clone, Debug)]
pub enum ShapeGeometry {
    Open(Vec<[f32; 2]>),
    Closed(Vec<[f32; 2]>),
}

impl ShapeGeometry {
    pub fn points(&self) -> &[[f32; 2]] {
        match self {
            Self::Open(pts) | Self::Closed(pts) => pts,
        }
    }

    pub fn is_closed(&self) -> bool {
        matches!(self, Self::Closed(_))
    }
}

fn regular_polygon(sides: usize, hw: f32, hh: f32, start_angle: f32) -> Vec<[f32; 2]> {
    (0..sides)
        .map(|i| {
            let a = start_angle + TAU * (i as f32) / (sides as f32);
            [a.cos() * hw, a.sin() * hh]
        })
        .collect()
}

fn star_polygon(
    points: usize,
    hw: f32,
    hh: f32,
    inner_ratio: f32,
    start_angle: f32,
) -> Vec<[f32; 2]> {
    let total = points * 2;
    (0..total)
        .map(|i| {
            let r = if i % 2 == 0 { 1.0 } else { inner_ratio };
            let a = start_angle + TAU * (i as f32) / (total as f32);
            [a.cos() * hw * r, a.sin() * hh * r]
        })
        .collect()
}

fn append_arc(
    pts: &mut Vec<[f32; 2]>,
    cx: f32,
    cy: f32,
    r: f32,
    a0: f32,
    a1: f32,
    segs: usize,
) {
    for i in 0..=segs {
        let t = i as f32 / segs as f32;
        let a = a0 + (a1 - a0) * t;
        pts.push([cx + a.cos() * r, cy + a.sin() * r]);
    }
}

/// Rotate a local offset `(lx, ly)` clockwise by `deg` degrees in display space (`+y` down).
pub fn rotate_local(p: [f32; 2], deg: f32) -> [f32; 2] {
    if deg.abs() < 1e-5 {
        return p;
    }
    let (s, c) = deg.to_radians().sin_cos();
    [p[0] * c - p[1] * s, p[0] * s + p[1] * c]
}

/// A vector shape annotation placed on a PDF page in top-left unscaled display points.
#[derive(Clone, Debug)]
pub struct ShapeAnnotation {
    pub id: u64,
    pub page_uid: u64,
    pub kind: ShapeKind,
    /// Unrotated local bounding box `[x, y, width, height]` in top-left display points.
    pub rect: [f32; 4],
    /// Clockwise rotation around the center of `rect`, in display degrees (`0.0..360.0`).
    pub rotation_deg: f32,
    pub stroke_color: [u8; 3],
    pub stroke_width: f32,
    /// Optional solid interior fill color (`None` = outline only).
    pub fill_color: Option<[u8; 3]>,
    /// Opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Vertical flip flag for open directional shapes (`Line`, `Curve`) so `/` vs `\` stays exact.
    pub flip_y: bool,
}

impl ShapeAnnotation {
    /// Returns `true` if page-point `(px, py)` hits this shape (interior for filled closed shapes,
    /// near-stroke tolerance for open or outline-only shapes, or anywhere inside small shapes).
    pub fn hit_test(&self, px: f32, py: f32, tol_pt: f32) -> bool {
        let [rx, ry, rw, rh] = self.rect;
        let cx = rx + rw * 0.5;
        let cy = ry + rh * 0.5;
        let local = rotate_local([px - cx, py - cy], -self.rotation_deg);
        let geom = self.kind.build_geometry(rw, rh, self.flip_y);
        let pts = geom.points();
        if pts.len() < 2 {
            return false;
        }
        let hit_tol = tol_pt.max(self.stroke_width * 0.65).max(5.0);

        if self.fill_color.is_some() && geom.is_closed() && point_in_polygon(local, pts) {
            return true;
        }

        // Check distance to every segment so outline-only shapes, lines, and curves select crisply.
        let count = if geom.is_closed() {
            pts.len()
        } else {
            pts.len() - 1
        };
        for i in 0..count {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            if point_to_segment_dist(local, a, b) <= hit_tol {
                return true;
            }
        }
        false
    }

    /// Sample this shape's color at page point `(px, py)` for eyedropper & clone compositing.
    pub fn sample_at(&self, px: f32, py: f32) -> Option<([u8; 3], f32)> {
        let opacity = self.opacity.clamp(0.0, 1.0);
        if opacity <= 0.001 {
            return None;
        }
        let [rx, ry, rw, rh] = self.rect;
        let cx = rx + rw * 0.5;
        let cy = ry + rh * 0.5;
        let local = rotate_local([px - cx, py - cy], -self.rotation_deg);
        let geom = self.kind.build_geometry(rw, rh, self.flip_y);
        let pts = geom.points();
        if pts.len() < 2 {
            return None;
        }

        let half_sw = (self.stroke_width * 0.5).max(0.5);
        let count = if geom.is_closed() {
            pts.len()
        } else {
            pts.len() - 1
        };
        for i in 0..count {
            if point_to_segment_dist(local, pts[i], pts[(i + 1) % pts.len()]) <= half_sw {
                return Some((self.stroke_color, opacity));
            }
        }

        if let Some(fill) = self.fill_color
            && geom.is_closed()
            && point_in_polygon(local, pts)
        {
            return Some((fill, opacity));
        }

        None
    }
}

/// Ray-casting point-in-polygon check for arbitrary (including concave) polygons.
pub fn point_in_polygon(p: [f32; 2], poly: &[[f32; 2]]) -> bool {
    if poly.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let [xi, yi] = poly[i];
        let [xj, yj] = poly[j];
        let intersects = ((yi > p[1]) != (yj > p[1]))
            && (p[0] < (xj - xi) * (p[1] - yi) / (yj - yi + 1e-12) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

pub fn point_to_segment_dist(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-8 {
        return ((p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2)).sqrt();
    }
    let t = (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len_sq).clamp(0.0, 1.0);
    let cx = a[0] + abx * t;
    let cy = a[1] + aby * t;
    ((p[0] - cx).powi(2) + (p[1] - cy).powi(2)).sqrt()
}

/// Paint a `ShapeAnnotation` onto the `egui` canvas at the given `page_origin` and `zoom`.
pub fn paint_shape_on_canvas(
    painter: &egui::Painter,
    page_origin: egui::Pos2,
    zoom: f32,
    shape: &ShapeAnnotation,
    opacity_mult: f32,
) {
    let opacity = (shape.opacity * opacity_mult).clamp(0.0, 1.0);
    if opacity <= 0.001 {
        return;
    }
    let alpha_u8 = (opacity * 255.0).round() as u8;
    let [rx, ry, rw, rh] = shape.rect;
    let cx = rx + rw * 0.5;
    let cy = ry + rh * 0.5;
    let geom = shape.kind.build_geometry(rw, rh, shape.flip_y);
    let screen_pts: Vec<egui::Pos2> = geom
        .points()
        .iter()
        .map(|&lp| {
            let [dx, dy] = rotate_local(lp, shape.rotation_deg);
            page_origin + egui::vec2((cx + dx) * zoom, (cy + dy) * zoom)
        })
        .collect();
    if screen_pts.len() < 2 {
        return;
    }

    let stroke = if shape.stroke_width > 0.0 {
        egui::Stroke::new(
            (shape.stroke_width * zoom).max(0.75),
            egui::Color32::from_rgba_unmultiplied(
                shape.stroke_color[0],
                shape.stroke_color[1],
                shape.stroke_color[2],
                alpha_u8,
            ),
        )
    } else {
        egui::Stroke::NONE
    };

    if geom.is_closed() {
        if let Some(fill_rgb) = shape.fill_color {
            let fill = egui::Color32::from_rgba_unmultiplied(
                fill_rgb[0],
                fill_rgb[1],
                fill_rgb[2],
                alpha_u8,
            );
            // Fan/ear-clipping triangulation handles concave shapes (stars, arrows, callouts,
            // hearts, lightning, L-polygon) accurately without self-overlap!
            let tris = triangulate_polygon_screen(&screen_pts);
            if !tris.is_empty() {
                let mut mesh = egui::Mesh::default();
                for p in &screen_pts {
                    mesh.vertices.push(egui::epaint::Vertex {
                        pos: *p,
                        uv: egui::pos2(0.0, 0.0),
                        color: fill,
                    });
                }
                mesh.indices = tris;
                painter.add(egui::Shape::mesh(mesh));
            }
        }
        if stroke != egui::Stroke::NONE {
            painter.add(egui::Shape::closed_line(screen_pts, stroke));
        }
    } else if stroke != egui::Stroke::NONE {
        painter.add(egui::Shape::line(screen_pts, stroke));
    }
}

/// Ear-clipping triangulation for simple (potentially concave) polygons in screen space.
fn triangulate_polygon_screen(pts: &[egui::Pos2]) -> Vec<u32> {
    let n = pts.len();
    if n < 3 {
        return Vec::new();
    }
    let mut signed_area = 0.0_f32;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        signed_area += a.x * b.y - b.x * a.y;
    }
    let ccw = signed_area < 0.0; // in screen coords (+y down), CW has positive area

    let mut indices: Vec<usize> = if ccw {
        (0..n).collect()
    } else {
        (0..n).rev().collect()
    };
    let mut out = Vec::with_capacity((n - 2) * 3);
    let mut guard = n * n + 10;

    while indices.len() > 2 && guard > 0 {
        guard -= 1;
        let len = indices.len();
        let mut clipped = false;
        for i in 0..len {
            let i_prev = indices[(i + len - 1) % len];
            let i_curr = indices[i];
            let i_next = indices[(i + 1) % len];
            let a = pts[i_prev];
            let b = pts[i_curr];
            let c = pts[i_next];

            let cross = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
            if cross >= -1e-6 {
                continue;
            }
            let any_inside = indices.iter().any(|&idx| {
                if idx == i_prev || idx == i_curr || idx == i_next {
                    return false;
                }
                point_in_triangle_screen(pts[idx], a, b, c)
            });
            if !any_inside {
                out.push(i_prev as u32);
                out.push(i_curr as u32);
                out.push(i_next as u32);
                indices.remove(i);
                clipped = true;
                break;
            }
        }
        if !clipped {
            break;
        }
    }
    out
}

fn point_in_triangle_screen(p: egui::Pos2, a: egui::Pos2, b: egui::Pos2, c: egui::Pos2) -> bool {
    let sign = |p1: egui::Pos2, p2: egui::Pos2, p3: egui::Pos2| {
        (p1.x - p3.x) * (p2.y - p3.y) - (p2.x - p3.x) * (p1.y - p3.y)
    };
    let d1 = sign(p, a, b);
    let d2 = sign(p, b, c);
    let d3 = sign(p, c, a);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

/// Paint a crisp gallery preview icon for `kind` inside `rect` (used in the Shapes picker popup).
pub fn paint_shape_icon(
    painter: &egui::Painter,
    rect: egui::Rect,
    kind: ShapeKind,
    color: egui::Color32,
) {
    let pad = 3.5;
    let inner = rect.shrink(pad);
    if inner.width() <= 2.0 || inner.height() <= 2.0 {
        return;
    }
    let geom = kind.build_geometry(inner.width(), inner.height(), false);
    let c = inner.center();
    let pts: Vec<egui::Pos2> = geom
        .points()
        .iter()
        .map(|&[x, y]| egui::pos2(c.x + x, c.y + y))
        .collect();
    let stroke = egui::Stroke::new(1.35, color);
    if geom.is_closed() {
        painter.add(egui::Shape::closed_line(pts, stroke));
    } else {
        painter.add(egui::Shape::line(pts, stroke));
    }
}

/// Encode PDF vector content-stream operators for a `ShapeAnnotation`.
/// If `gs_name` is provided, emits `gs` for transparency (`opacity < 1.0`).
pub fn build_shape_pdf_ops(
    shape: &ShapeAnnotation,
    gs_name: Option<&str>,
    display_to_pdf: impl Fn(f32, f32) -> (f32, f32),
) -> Vec<Operation> {
    let [rx, ry, rw, rh] = shape.rect;
    let cx = rx + rw * 0.5;
    let cy = ry + rh * 0.5;
    let geom = shape.kind.build_geometry(rw, rh, shape.flip_y);
    let pts = geom.points();
    if pts.len() < 2 {
        return Vec::new();
    }

    let do_fill = geom.is_closed() && shape.fill_color.is_some();
    let do_stroke = shape.stroke_width > 0.0;
    if !do_fill && !do_stroke {
        return Vec::new();
    }

    let mut ops = Vec::with_capacity(pts.len() + 12);
    ops.push(Operation::new("q", vec![]));

    if let Some(name) = gs_name {
        ops.push(Operation::new(
            "gs",
            vec![Object::Name(name.as_bytes().to_vec())],
        ));
    }

    // Round line join & cap for crisp corners on stars, arrows, hearts, and curves.
    ops.push(Operation::new("J", vec![Object::Integer(1)]));
    ops.push(Operation::new("j", vec![Object::Integer(1)]));

    if let Some(fill) = shape.fill_color
        && do_fill
    {
        ops.push(Operation::new(
            "rg",
            vec![
                Object::Real(f64::from(fill[0]) / 255.0),
                Object::Real(f64::from(fill[1]) / 255.0),
                Object::Real(f64::from(fill[2]) / 255.0),
            ],
        ));
    }
    if do_stroke {
        ops.push(Operation::new(
            "RG",
            vec![
                Object::Real(f64::from(shape.stroke_color[0]) / 255.0),
                Object::Real(f64::from(shape.stroke_color[1]) / 255.0),
                Object::Real(f64::from(shape.stroke_color[2]) / 255.0),
            ],
        ));
        ops.push(Operation::new(
            "w",
            vec![Object::Real(f64::from(shape.stroke_width))],
        ));
    }

    for (idx, &lp) in pts.iter().enumerate() {
        let [dx, dy] = rotate_local(lp, shape.rotation_deg);
        let (px, py) = display_to_pdf(cx + dx, cy + dy);
        ops.push(Operation::new(
            if idx == 0 { "m" } else { "l" },
            vec![Object::Real(f64::from(px)), Object::Real(f64::from(py))],
        ));
    }
    if geom.is_closed() {
        ops.push(Operation::new("h", vec![]));
    }

    let paint_op = match (do_fill, do_stroke) {
        (true, true) => "B",
        (true, false) => "f",
        (false, true) => "S",
        (false, false) => unreachable!(),
    };
    ops.push(Operation::new(paint_op, vec![]));
    ops.push(Operation::new("Q", vec![]));
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_23_shapes_produce_valid_geometry() {
        assert_eq!(ShapeKind::ALL.len(), 23);
        for kind in ShapeKind::ALL {
            let geom = kind.build_geometry(100.0, 80.0, false);
            assert!(
                geom.points().len() >= 2,
                "{:?} should have at least 2 vertices",
                kind
            );
            assert_eq!(geom.is_closed(), !kind.is_open());
        }
    }

    #[test]
    fn shape_hit_test_respects_fill_stroke_and_rotation() {
        let outline_rect = ShapeAnnotation {
            id: 1,
            page_uid: 1,
            kind: ShapeKind::Rectangle,
            rect: [100.0, 100.0, 100.0, 60.0],
            rotation_deg: 0.0,
            stroke_color: [0, 0, 0],
            stroke_width: 2.0,
            fill_color: None,
            opacity: 1.0,
            flip_y: false,
        };
        // Center of unfilled rectangle does NOT hit; border edge DOES hit.
        assert!(!outline_rect.hit_test(150.0, 130.0, 5.0));
        assert!(outline_rect.hit_test(150.0, 100.0, 5.0));

        // Filled rectangle hits center.
        let mut filled = outline_rect.clone();
        filled.fill_color = Some([255, 0, 0]);
        assert!(filled.hit_test(150.0, 130.0, 5.0));

        // Rotated 90° CW: old top edge moves to right edge (x = 180, y = 130).
        let mut rot = filled;
        rot.rotation_deg = 90.0;
        assert!(rot.hit_test(150.0, 175.0, 5.0));
        assert!(!rot.hit_test(195.0, 130.0, 5.0));
    }

    #[test]
    fn line_flip_y_changes_diagonal_direction() {
        let down_diag = ShapeKind::Line.build_geometry(100.0, 100.0, false);
        assert_eq!(down_diag.points(), &[[-50.0, -50.0], [50.0, 50.0]]);
        let up_diag = ShapeKind::Line.build_geometry(100.0, 100.0, true);
        assert_eq!(up_diag.points(), &[[-50.0, 50.0], [50.0, -50.0]]);
    }

    #[test]
    fn pdf_ops_emit_fill_and_stroke_for_closed_shape() {
        let star = ShapeAnnotation {
            id: 2,
            page_uid: 1,
            kind: ShapeKind::FivePointStar,
            rect: [50.0, 50.0, 80.0, 80.0],
            rotation_deg: 15.0,
            stroke_color: [10, 20, 30],
            stroke_width: 2.0,
            fill_color: Some([255, 220, 0]),
            opacity: 0.75,
            flip_y: false,
        };
        let ops = build_shape_pdf_ops(&star, Some("LipiShpGS_0"), |x, y| (x, 842.0 - y));
        assert!(ops.iter().any(|op| op.operator == "gs"));
        assert!(ops.iter().any(|op| op.operator == "h"));
        assert!(ops.iter().any(|op| op.operator == "B"));
    }

    #[test]
    fn ear_clipping_triangulates_concave_star() {
        let geom = ShapeKind::FivePointStar.build_geometry(100.0, 100.0, false);
        let pts: Vec<egui::Pos2> = geom
            .points()
            .iter()
            .map(|&[x, y]| egui::pos2(100.0 + x, 100.0 + y))
            .collect();
        let tris = triangulate_polygon_screen(&pts);
        assert_eq!(tris.len(), (pts.len() - 2) * 3);
    }
}
