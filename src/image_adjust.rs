use std::f32::consts::PI;

/// The 7 Photoshop-style image adjustments supported for inserted images.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AdjustmentKind {
    BrightnessContrast,
    Levels,
    Curves,
    Exposure,
    Vibrance,
    HueSaturation,
    ColorBalance,
}

impl AdjustmentKind {
    pub const ALL: [Self; 7] = [
        Self::BrightnessContrast,
        Self::Levels,
        Self::Curves,
        Self::Exposure,
        Self::Vibrance,
        Self::HueSaturation,
        Self::ColorBalance,
    ];

    pub fn menu_label(self) -> &'static str {
        match self {
            Self::BrightnessContrast => "Brightness/Contrast...",
            Self::Levels => "Levels...",
            Self::Curves => "Curves...",
            Self::Exposure => "Exposure...",
            Self::Vibrance => "Vibrance...",
            Self::HueSaturation => "Hue/Saturation...",
            Self::ColorBalance => "Color Balance...",
        }
    }

    pub fn window_title(self) -> &'static str {
        match self {
            Self::BrightnessContrast => "Brightness/Contrast",
            Self::Levels => "Levels",
            Self::Curves => "Curves",
            Self::Exposure => "Exposure",
            Self::Vibrance => "Vibrance",
            Self::HueSaturation => "Hue/Saturation",
            Self::ColorBalance => "Color Balance",
        }
    }

    pub fn shortcut_label(self) -> Option<&'static str> {
        match self {
            Self::Levels => Some("Ctrl+L"),
            Self::Curves => Some("Ctrl+M"),
            Self::HueSaturation => Some("Ctrl+U"),
            Self::ColorBalance => Some("Ctrl+B"),
            _ => None,
        }
    }
}

/// Target channel selector for Levels and Curves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorChannel {
    #[default]
    Rgb = 0,
    Red = 1,
    Green = 2,
    Blue = 3,
}

impl ColorChannel {
    pub const ALL: [Self; 4] = [Self::Rgb, Self::Red, Self::Green, Self::Blue];

    pub fn label(self) -> &'static str {
        match self {
            Self::Rgb => "RGB",
            Self::Red => "Red",
            Self::Green => "Green",
            Self::Blue => "Blue",
        }
    }
}

/// Target color range selector for Hue/Saturation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HueSatRange {
    #[default]
    Master = 0,
    Reds = 1,
    Yellows = 2,
    Greens = 3,
    Cyans = 4,
    Blues = 5,
    Magentas = 6,
}

impl HueSatRange {
    pub const ALL: [Self; 7] = [
        Self::Master,
        Self::Reds,
        Self::Yellows,
        Self::Greens,
        Self::Cyans,
        Self::Blues,
        Self::Magentas,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Master => "Master",
            Self::Reds => "Reds",
            Self::Yellows => "Yellows",
            Self::Greens => "Greens",
            Self::Cyans => "Cyans",
            Self::Blues => "Blues",
            Self::Magentas => "Magentas",
        }
    }

    pub fn center_hue_deg(self) -> Option<f32> {
        match self {
            Self::Master => None,
            Self::Reds => Some(0.0),
            Self::Yellows => Some(60.0),
            Self::Greens => Some(120.0),
            Self::Cyans => Some(180.0),
            Self::Blues => Some(240.0),
            Self::Magentas => Some(300.0),
        }
    }
}

/// Tone balance range selector for Color Balance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorBalanceTone {
    Shadows = 0,
    #[default]
    Midtones = 1,
    Highlights = 2,
}

impl ColorBalanceTone {
    pub const ALL: [Self; 3] = [Self::Shadows, Self::Midtones, Self::Highlights];

    pub fn label(self) -> &'static str {
        match self {
            Self::Shadows => "Shadows",
            Self::Midtones => "Midtones",
            Self::Highlights => "Highlights",
        }
    }
}

// =============================================================================
// Individual adjustment parameter structs
// =============================================================================

/// Photoshop Brightness/Contrast parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BrightnessContrastAdjust {
    /// `-150.0..=150.0` (default `0.0`).
    pub brightness: f32,
    /// `-50.0..=100.0` (default `0.0`).
    pub contrast: f32,
    /// When true, uses classic linear offset/slope clipping instead of modern tone-preserving curve.
    pub use_legacy: bool,
}

impl Default for BrightnessContrastAdjust {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 0.0,
            use_legacy: false,
        }
    }
}

impl BrightnessContrastAdjust {
    pub fn is_identity(&self) -> bool {
        self.brightness.abs() < 1e-3 && self.contrast.abs() < 1e-3
    }

    pub fn eval(self, x: f32) -> f32 {
        let mut v = x.clamp(0.0, 1.0);
        if self.use_legacy {
            v = (v + self.brightness / 255.0).clamp(0.0, 1.0);
            if self.contrast.abs() >= 1e-3 {
                let slope = if self.contrast >= 0.0 {
                    let norm = (self.contrast / 100.0).min(0.995);
                    ((norm + 1.0) * (PI * 0.25)).tan().min(100.0)
                } else {
                    let norm = (self.contrast / 100.0).max(-1.0);
                    ((norm + 1.0) * (PI * 0.25)).tan().max(0.0)
                };
                v = ((v - 0.5) * slope + 0.5).clamp(0.0, 1.0);
            }
            v
        } else {
            // Modern Photoshop-style non-linear brightness: shifts midtones smoothly
            // while gently lifting black / pulling white only at larger values.
            if self.brightness.abs() >= 1e-3 {
                let b = (self.brightness / 150.0).clamp(-1.0, 1.0);
                let gamma = 2.0_f32.powf(-b * 1.15);
                v = v.powf(gamma);
                v = (v + 0.22 * b).clamp(0.0, 1.0);
            }
            // Modern Photoshop-style non-linear contrast: smooth S-curve that boosts
            // midtone contrast without hard-clipping shadows and highlights.
            if self.contrast.abs() >= 1e-3 {
                let c = (self.contrast / 100.0).clamp(-0.5, 1.0);
                if c > 0.0 {
                    let s = v - (2.0 * PI * v).sin() / (2.0 * PI);
                    v = (v + c * 0.85 * (s - v)).clamp(0.0, 1.0);
                } else {
                    v = (v + (0.5 - v) * (-c * 0.85)).clamp(0.0, 1.0);
                }
            }
            v
        }
    }
}

/// Per-channel Photoshop Levels parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LevelsChannel {
    /// Input black point `0..=253` (default `0`).
    pub input_black: u8,
    /// Midtone gamma `0.01..=9.99` (default `1.00`). Higher brightens midtones.
    pub gamma: f32,
    /// Input white point `2..=255` (default `255`).
    pub input_white: u8,
    /// Output black point `0..=255` (default `0`).
    pub output_black: u8,
    /// Output white point `0..=255` (default `255`).
    pub output_white: u8,
}

impl Default for LevelsChannel {
    fn default() -> Self {
        Self {
            input_black: 0,
            gamma: 1.0,
            input_white: 255,
            output_black: 0,
            output_white: 255,
        }
    }
}

impl LevelsChannel {
    pub fn is_identity(&self) -> bool {
        self.input_black == 0
            && (self.gamma - 1.0).abs() < 1e-3
            && self.input_white == 255
            && self.output_black == 0
            && self.output_white == 255
    }

    pub fn eval(self, x: f32) -> f32 {
        let in_b = self.input_black as f32 / 255.0;
        let in_w = self.input_white as f32 / 255.0;
        let denom = (in_w - in_b).max(1.0 / 255.0);
        let norm = ((x.clamp(0.0, 1.0) - in_b) / denom).clamp(0.0, 1.0);
        let g = self.gamma.clamp(0.01, 9.99);
        let mid = if (g - 1.0).abs() < 1e-4 {
            norm
        } else {
            norm.powf(1.0 / g)
        };
        let out_b = self.output_black as f32 / 255.0;
        let out_w = self.output_white as f32 / 255.0;
        (out_b + mid * (out_w - out_b)).clamp(0.0, 1.0)
    }
}

/// Photoshop Levels parameters across RGB, Red, Green, and Blue channels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LevelsAdjust {
    pub channels: [LevelsChannel; 4],
}

impl LevelsAdjust {
    pub fn is_identity(&self) -> bool {
        self.channels.iter().all(LevelsChannel::is_identity)
    }

    #[cfg(test)]
    pub fn channel(&self, ch: ColorChannel) -> &LevelsChannel {
        &self.channels[ch as usize]
    }

    pub fn channel_mut(&mut self, ch: ColorChannel) -> &mut LevelsChannel {
        &mut self.channels[ch as usize]
    }

    /// Compute Photoshop-style Auto Levels (0.1% clip per color channel) from RGBA histogram.
    pub fn auto_from_histogram(hist: &[[u32; 256]; 4]) -> Self {
        let mut out = Self::default();
        for ch_idx in 1..4 {
            let h = &hist[ch_idx];
            let total: u64 = h.iter().map(|&c| u64::from(c)).sum();
            if total == 0 {
                continue;
            }
            let low_thresh = (total as f64 * 0.001).round() as u64;
            let high_thresh = (total as f64 * 0.999).round() as u64;
            let mut acc = 0u64;
            let mut b = 0u8;
            let mut w = 255u8;
            let mut found_b = false;
            for (i, &count) in h.iter().enumerate() {
                acc += u64::from(count);
                if !found_b && acc > low_thresh {
                    b = i as u8;
                    found_b = true;
                }
                if acc >= high_thresh {
                    w = i as u8;
                    break;
                }
            }
            if w <= b.saturating_add(2) {
                if b > 2 {
                    w = b.saturating_add(2);
                } else {
                    b = 0;
                    w = 255;
                }
            }
            out.channels[ch_idx].input_black = b.min(253);
            out.channels[ch_idx].input_white = w.max(out.channels[ch_idx].input_black + 2);
            out.channels[ch_idx].gamma = 1.0;
        }
        out
    }
}

/// Control points for a single Curves channel (`x`, `y` normalized in `0.0..=1.0`).
#[derive(Clone, Debug, PartialEq)]
pub struct CurveChannel {
    pub points: Vec<[f32; 2]>,
}

impl Default for CurveChannel {
    fn default() -> Self {
        Self {
            points: vec![[0.0, 0.0], [1.0, 1.0]],
        }
    }
}

impl CurveChannel {
    pub fn is_identity(&self) -> bool {
        self.points.len() == 2
            && self.points[0][0].abs() < 1e-4
            && self.points[0][1].abs() < 1e-4
            && (self.points[1][0] - 1.0).abs() < 1e-4
            && (self.points[1][1] - 1.0).abs() < 1e-4
            || (self.points.len() >= 2
                && self.points[0][0] <= 1e-4
                && self.points[self.points.len() - 1][0] >= 1.0 - 1e-4
                && self.points.iter().all(|p| (p[0] - p[1]).abs() < 1e-4))
    }

    /// Insert a new control point sorted by `x`, returning its index (or `None` if too close).
    pub fn insert_point(&mut self, x: f32, y: f32) -> Option<usize> {
        let min_gap = 1.0 / 255.0;
        let x = x.clamp(0.0, 1.0);
        let y = y.clamp(0.0, 1.0);
        if self.points.iter().any(|p| (p[0] - x).abs() < min_gap) {
            return None;
        }
        let pos = self
            .points
            .iter()
            .position(|p| p[0] > x)
            .unwrap_or(self.points.len());
        self.points.insert(pos, [x, y]);
        Some(pos)
    }

    /// Move control point `idx` while keeping points strictly ordered along `x`.
    pub fn move_point(&mut self, idx: usize, x: f32, y: f32) {
        if idx >= self.points.len() {
            return;
        }
        let min_gap = 1.0 / 255.0;
        let lo_x = if idx == 0 {
            0.0
        } else {
            (self.points[idx - 1][0] + min_gap).min(1.0)
        };
        let hi_x = if idx + 1 == self.points.len() {
            1.0
        } else {
            (self.points[idx + 1][0] - min_gap).max(0.0)
        };
        self.points[idx][0] = x.clamp(lo_x, hi_x.max(lo_x));
        self.points[idx][1] = y.clamp(0.0, 1.0);
    }

    /// Remove control point `idx` if more than 2 points remain.
    pub fn remove_point(&mut self, idx: usize) -> bool {
        if self.points.len() <= 2 || idx >= self.points.len() {
            return false;
        }
        self.points.remove(idx);
        true
    }

    /// Build a 256-entry monotone cubic Hermite (Fritsch-Carlson) lookup table.
    pub fn build_lut(&self) -> [f32; 256] {
        let mut lut = [0.0_f32; 256];
        let mut pts = self.points.clone();
        pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
        if pts.is_empty() {
            for (i, slot) in lut.iter_mut().enumerate() {
                *slot = i as f32 / 255.0;
            }
            return lut;
        }
        if pts.len() == 1 {
            lut.fill(pts[0][1].clamp(0.0, 1.0));
            return lut;
        }

        let n = pts.len();
        let mut d = Vec::with_capacity(n - 1);
        for i in 0..n - 1 {
            let dx = (pts[i + 1][0] - pts[i][0]).max(1e-6);
            d.push((pts[i + 1][1] - pts[i][1]) / dx);
        }

        let mut m = vec![0.0_f32; n];
        if n == 2 {
            m[0] = d[0];
            m[1] = d[0];
        } else {
            m[0] = d[0];
            m[n - 1] = d[n - 2];
            for i in 1..n - 1 {
                if d[i - 1] * d[i] <= 0.0 {
                    m[i] = 0.0;
                } else {
                    m[i] = 0.5 * (d[i - 1] + d[i]);
                }
            }
            for i in 0..n - 1 {
                if d[i].abs() < 1e-6 {
                    m[i] = 0.0;
                    m[i + 1] = 0.0;
                } else {
                    let a = m[i] / d[i];
                    let b = m[i + 1] / d[i];
                    let s = a * a + b * b;
                    if s > 9.0 {
                        let tau = 3.0 / s.sqrt();
                        m[i] = tau * a * d[i];
                        m[i + 1] = tau * b * d[i];
                    }
                }
            }
        }

        for (i, slot) in lut.iter_mut().enumerate() {
            let x = i as f32 / 255.0;
            if x <= pts[0][0] {
                *slot = pts[0][1].clamp(0.0, 1.0);
                continue;
            }
            if x >= pts[n - 1][0] {
                *slot = pts[n - 1][1].clamp(0.0, 1.0);
                continue;
            }
            let mut seg = 0usize;
            while seg + 1 < n - 1 && x > pts[seg + 1][0] {
                seg += 1;
            }
            let h = (pts[seg + 1][0] - pts[seg][0]).max(1e-6);
            let t = ((x - pts[seg][0]) / h).clamp(0.0, 1.0);
            let t2 = t * t;
            let t3 = t2 * t;
            let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
            let h10 = t3 - 2.0 * t2 + t;
            let h01 = -2.0 * t3 + 3.0 * t2;
            let h11 = t3 - t2;
            *slot = (h00 * pts[seg][1]
                + h10 * h * m[seg]
                + h01 * pts[seg + 1][1]
                + h11 * h * m[seg + 1])
                .clamp(0.0, 1.0);
        }
        lut
    }
}

/// Photoshop Curves presets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurvesPreset {
    Default,
    Lighter,
    Darker,
    LinearContrast,
    MediumContrast,
    StrongContrast,
    Negative,
}

impl CurvesPreset {
    pub const ALL: [Self; 7] = [
        Self::Default,
        Self::Lighter,
        Self::Darker,
        Self::LinearContrast,
        Self::MediumContrast,
        Self::StrongContrast,
        Self::Negative,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "Default (Linear)",
            Self::Lighter => "Lighter",
            Self::Darker => "Darker",
            Self::LinearContrast => "Linear Contrast",
            Self::MediumContrast => "Medium Contrast",
            Self::StrongContrast => "Strong Contrast",
            Self::Negative => "Negative",
        }
    }

    pub fn points(self) -> Vec<[f32; 2]> {
        match self {
            Self::Default => vec![[0.0, 0.0], [1.0, 1.0]],
            Self::Lighter => vec![[0.0, 0.0], [0.5, 0.62], [1.0, 1.0]],
            Self::Darker => vec![[0.0, 0.0], [0.5, 0.38], [1.0, 1.0]],
            Self::LinearContrast => vec![[0.0, 0.0], [0.25, 0.20], [0.75, 0.80], [1.0, 1.0]],
            Self::MediumContrast => vec![[0.0, 0.0], [0.25, 0.17], [0.75, 0.83], [1.0, 1.0]],
            Self::StrongContrast => vec![[0.0, 0.0], [0.25, 0.10], [0.75, 0.90], [1.0, 1.0]],
            Self::Negative => vec![[0.0, 1.0], [1.0, 0.0]],
        }
    }
}

/// Photoshop Curves parameters across RGB, Red, Green, and Blue channels.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CurvesAdjust {
    pub channels: [CurveChannel; 4],
}

impl CurvesAdjust {
    pub fn is_identity(&self) -> bool {
        self.channels.iter().all(CurveChannel::is_identity)
    }

    pub fn channel_mut(&mut self, ch: ColorChannel) -> &mut CurveChannel {
        &mut self.channels[ch as usize]
    }
}

/// Photoshop Exposure parameters (computed in linear RGB light).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExposureAdjust {
    /// Stops `-20.0..=20.0` (default `0.0`).
    pub exposure: f32,
    /// Shadow/midtone linear offset `-0.5..=0.5` (default `0.0`).
    pub offset: f32,
    /// Gamma correction `0.01..=9.99` (default `1.0`).
    pub gamma: f32,
}

impl Default for ExposureAdjust {
    fn default() -> Self {
        Self {
            exposure: 0.0,
            offset: 0.0,
            gamma: 1.0,
        }
    }
}

impl ExposureAdjust {
    pub fn is_identity(&self) -> bool {
        self.exposure.abs() < 1e-4 && self.offset.abs() < 1e-5 && (self.gamma - 1.0).abs() < 1e-3
    }

    pub fn eval(self, srgb: f32) -> f32 {
        let lin = srgb_to_linear(srgb.clamp(0.0, 1.0));
        let factor = 2.0_f32.powf(self.exposure.clamp(-20.0, 20.0));
        let exposed = (lin * factor + self.offset.clamp(-0.5, 0.5)).max(0.0);
        let g = self.gamma.clamp(0.01, 9.99);
        let corrected = if (g - 1.0).abs() < 1e-4 {
            exposed
        } else {
            exposed.powf(1.0 / g)
        };
        linear_to_srgb(corrected.clamp(0.0, 1.0))
    }
}

/// Photoshop Vibrance parameters.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VibranceAdjust {
    /// `-100.0..=100.0` (default `0.0`).
    pub vibrance: f32,
    /// `-100.0..=100.0` (default `0.0`).
    pub saturation: f32,
}

impl VibranceAdjust {
    pub fn is_identity(&self) -> bool {
        self.vibrance.abs() < 1e-3 && self.saturation.abs() < 1e-3
    }

    pub fn apply(self, r: &mut f32, g: &mut f32, b: &mut f32) {
        if self.vibrance.abs() >= 1e-3 {
            let v = (self.vibrance / 100.0).clamp(-1.0, 1.0);
            let max_c = r.max(*g).max(*b);
            let min_c = r.min(*g).min(*b);
            let sat = max_c - min_c;
            if sat > 1e-5 {
                let luma = 0.299 * *r + 0.587 * *g + 0.114 * *b;
                let amt = if v > 0.0 {
                    // Gently protect warm skin-tone hues (around ~28 deg) from turning overly orange.
                    let skin_damp = if *r > *g && *g > *b {
                        let hue = rgb_to_hue_deg(*r, *g, *b, max_c, sat);
                        let diff = ((hue - 28.0 + 180.0).rem_euclid(360.0) - 180.0).abs();
                        if diff < 45.0 {
                            let norm = diff / 45.0;
                            0.45 + 0.55 * (norm * norm)
                        } else {
                            1.0
                        }
                    } else {
                        1.0
                    };
                    v * (1.0 - sat) * skin_damp * 1.15
                } else {
                    // Negative vibrance desaturates muted colors gently while preserving rich hues.
                    v * (1.0 - 0.55 * sat)
                };
                *r = (*r + (*r - luma) * amt).clamp(0.0, 1.0);
                *g = (*g + (*g - luma) * amt).clamp(0.0, 1.0);
                *b = (*b + (*b - luma) * amt).clamp(0.0, 1.0);
            }
        }

        if self.saturation.abs() >= 1e-3 {
            let s = (self.saturation / 100.0).clamp(-1.0, 1.0);
            if s < 0.0 {
                let luma = 0.299 * *r + 0.587 * *g + 0.114 * *b;
                let keep = 1.0 + s;
                *r = (luma + (*r - luma) * keep).clamp(0.0, 1.0);
                *g = (luma + (*g - luma) * keep).clamp(0.0, 1.0);
                *b = (luma + (*b - luma) * keep).clamp(0.0, 1.0);
            } else {
                let (h, hsl_s, l) = rgb_to_hsl(*r, *g, *b);
                if hsl_s > 1e-5 {
                    let new_s = (hsl_s * (1.0 + s * 2.0)).clamp(0.0, 1.0);
                    let (nr, ng, nb) = hsl_to_rgb(h, new_s, l);
                    *r = nr;
                    *g = ng;
                    *b = nb;
                }
            }
        }
    }
}

/// Per-range entry inside Photoshop Hue/Saturation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HueSatEntry {
    /// `-180.0..=180.0`.
    pub hue: f32,
    /// `-100.0..=100.0`.
    pub saturation: f32,
    /// `-100.0..=100.0`.
    pub lightness: f32,
}

impl HueSatEntry {
    pub fn is_identity(&self) -> bool {
        self.hue.abs() < 1e-3 && self.saturation.abs() < 1e-3 && self.lightness.abs() < 1e-3
    }
}

/// Photoshop Hue/Saturation parameters (Master + 6 color ranges + Colorize mode).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HueSatAdjust {
    /// Indexed by `HueSatRange as usize` (`0` = Master, `1..=6` = color ranges).
    pub ranges: [HueSatEntry; 7],
    pub colorize: bool,
    /// `0.0..=360.0` (used when `colorize` is true).
    pub colorize_hue: f32,
    /// `0.0..=100.0` (default `25.0`, used when `colorize` is true).
    pub colorize_saturation: f32,
    /// `-100.0..=100.0` (used when `colorize` is true).
    pub colorize_lightness: f32,
}

impl Default for HueSatAdjust {
    fn default() -> Self {
        Self {
            ranges: [HueSatEntry::default(); 7],
            colorize: false,
            colorize_hue: 0.0,
            colorize_saturation: 25.0,
            colorize_lightness: 0.0,
        }
    }
}

impl HueSatAdjust {
    pub fn is_identity(&self) -> bool {
        if self.colorize {
            false
        } else {
            self.ranges.iter().all(HueSatEntry::is_identity)
        }
    }

    pub fn entry(&self, range: HueSatRange) -> &HueSatEntry {
        &self.ranges[range as usize]
    }

    pub fn entry_mut(&mut self, range: HueSatRange) -> &mut HueSatEntry {
        &mut self.ranges[range as usize]
    }

    pub fn apply(self, r: &mut f32, g: &mut f32, b: &mut f32) {
        if self.colorize {
            let mut lum = 0.299 * *r + 0.587 * *g + 0.114 * *b;
            let dl = (self.colorize_lightness / 100.0).clamp(-1.0, 1.0);
            if dl > 0.0 {
                lum = lum * (1.0 - dl) + dl;
            } else if dl < 0.0 {
                lum *= 1.0 + dl;
            }
            let s = (self.colorize_saturation / 100.0).clamp(0.0, 1.0);
            let (nr, ng, nb) = hsl_to_rgb(self.colorize_hue.rem_euclid(360.0), s, lum.clamp(0.0, 1.0));
            *r = nr;
            *g = ng;
            *b = nb;
            return;
        }

        let (mut h, mut s, l) = rgb_to_hsl(*r, *g, *b);
        let master = self.ranges[0];
        let mut dh = master.hue;
        let mut ds = master.saturation / 100.0;
        let mut dl = master.lightness / 100.0;

        if s > 1e-4 {
            for idx in 1..7 {
                let entry = self.ranges[idx];
                if entry.is_identity() {
                    continue;
                }
                let center = (idx - 1) as f32 * 60.0;
                let w = hue_range_weight(h, center);
                if w > 0.0 {
                    dh += entry.hue * w;
                    ds += (entry.saturation / 100.0) * w;
                    dl += (entry.lightness / 100.0) * w;
                }
            }
        }

        if dh.abs() >= 1e-4 {
            h = (h + dh).rem_euclid(360.0);
        }
        let ds = ds.clamp(-1.0, 1.0);
        if ds > 0.0 && s > 1e-5 {
            s = (s * (1.0 + ds) / (1.0 - 0.8 * ds).max(0.2)).clamp(0.0, 1.0);
        } else if ds < 0.0 {
            s = (s * (1.0 + ds)).clamp(0.0, 1.0);
        }

        let (mut nr, mut ng, mut nb) = hsl_to_rgb(h, s, l);
        let dl = dl.clamp(-1.0, 1.0);
        if dl > 0.0 {
            nr = nr * (1.0 - dl) + dl;
            ng = ng * (1.0 - dl) + dl;
            nb = nb * (1.0 - dl) + dl;
        } else if dl < 0.0 {
            let keep = 1.0 + dl;
            nr *= keep;
            ng *= keep;
            nb *= keep;
        }

        *r = nr.clamp(0.0, 1.0);
        *g = ng.clamp(0.0, 1.0);
        *b = nb.clamp(0.0, 1.0);
    }
}

/// Per-tone RGB balance shifts (`-100.0..=100.0`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ColorBalanceEntry {
    /// Cyan (`-100`) to Red (`+100`).
    pub cyan_red: f32,
    /// Magenta (`-100`) to Green (`+100`).
    pub magenta_green: f32,
    /// Yellow (`-100`) to Blue (`+100`).
    pub yellow_blue: f32,
}

impl ColorBalanceEntry {
    pub fn is_identity(&self) -> bool {
        self.cyan_red.abs() < 1e-3 && self.magenta_green.abs() < 1e-3 && self.yellow_blue.abs() < 1e-3
    }
}

/// Photoshop Color Balance parameters (Shadows, Midtones, Highlights + Preserve Luminosity).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorBalanceAdjust {
    /// Indexed by `ColorBalanceTone as usize` (`0` = Shadows, `1` = Midtones, `2` = Highlights).
    pub tones: [ColorBalanceEntry; 3],
    pub preserve_luminosity: bool,
}

impl Default for ColorBalanceAdjust {
    fn default() -> Self {
        Self {
            tones: [ColorBalanceEntry::default(); 3],
            preserve_luminosity: true,
        }
    }
}

impl ColorBalanceAdjust {
    pub fn is_identity(&self) -> bool {
        self.tones.iter().all(ColorBalanceEntry::is_identity)
    }

    pub fn tone_mut(&mut self, tone: ColorBalanceTone) -> &mut ColorBalanceEntry {
        &mut self.tones[tone as usize]
    }

    pub fn apply(self, r: &mut f32, g: &mut f32, b: &mut f32) {
        let max_c = r.max(*g).max(*b);
        let min_c = r.min(*g).min(*b);
        let orig_l = (max_c + min_c) * 0.5;

        let s_t = (1.0 - orig_l / 0.65).clamp(0.0, 1.0);
        let w_shadows = s_t * s_t;
        let w_midtones = (4.0 * orig_l * (1.0 - orig_l)).clamp(0.0, 1.0);
        let h_t = ((orig_l - 0.35) / 0.65).clamp(0.0, 1.0);
        let w_highlights = h_t * h_t;

        let weights = [w_shadows, w_midtones, w_highlights];
        let mut cr = 0.0_f32;
        let mut mg = 0.0_f32;
        let mut yb = 0.0_f32;
        for i in 0..3 {
            let w = weights[i];
            let entry = self.tones[i];
            cr += (entry.cyan_red / 100.0) * w;
            mg += (entry.magenta_green / 100.0) * w;
            yb += (entry.yellow_blue / 100.0) * w;
        }

        let mut nr = (*r + cr * 0.66 - mg * 0.33 - yb * 0.33).clamp(0.0, 1.0);
        let mut ng = (*g + mg * 0.66 - cr * 0.33 - yb * 0.33).clamp(0.0, 1.0);
        let mut nb = (*b + yb * 0.66 - cr * 0.33 - mg * 0.33).clamp(0.0, 1.0);

        if self.preserve_luminosity {
            let (h, s, _) = rgb_to_hsl(nr, ng, nb);
            let (pr, pg, pb) = hsl_to_rgb(h, s, orig_l);
            nr = pr;
            ng = pg;
            nb = pb;
        }

        *r = nr;
        *g = ng;
        *b = nb;
    }
}

// =============================================================================
// Full non-destructive adjustment stack attached to an ImageAnnotation
// =============================================================================

/// Complete set of non-destructive Photoshop-style adjustments for an inserted image.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageAdjustments {
    pub brightness_contrast: BrightnessContrastAdjust,
    pub levels: LevelsAdjust,
    pub curves: CurvesAdjust,
    pub exposure: ExposureAdjust,
    pub vibrance: VibranceAdjust,
    pub hue_saturation: HueSatAdjust,
    pub color_balance: ColorBalanceAdjust,
}

impl ImageAdjustments {
    pub fn is_identity(&self) -> bool {
        self.brightness_contrast.is_identity()
            && self.levels.is_identity()
            && self.curves.is_identity()
            && self.exposure.is_identity()
            && self.vibrance.is_identity()
            && self.hue_saturation.is_identity()
            && self.color_balance.is_identity()
    }

    pub fn is_kind_active(&self, kind: AdjustmentKind) -> bool {
        match kind {
            AdjustmentKind::BrightnessContrast => !self.brightness_contrast.is_identity(),
            AdjustmentKind::Levels => !self.levels.is_identity(),
            AdjustmentKind::Curves => !self.curves.is_identity(),
            AdjustmentKind::Exposure => !self.exposure.is_identity(),
            AdjustmentKind::Vibrance => !self.vibrance.is_identity(),
            AdjustmentKind::HueSaturation => !self.hue_saturation.is_identity(),
            AdjustmentKind::ColorBalance => !self.color_balance.is_identity(),
        }
    }

    pub fn reset_kind(&mut self, kind: AdjustmentKind) {
        match kind {
            AdjustmentKind::BrightnessContrast => {
                self.brightness_contrast = BrightnessContrastAdjust::default();
            }
            AdjustmentKind::Levels => {
                self.levels = LevelsAdjust::default();
            }
            AdjustmentKind::Curves => {
                self.curves = CurvesAdjust::default();
            }
            AdjustmentKind::Exposure => {
                self.exposure = ExposureAdjust::default();
            }
            AdjustmentKind::Vibrance => {
                self.vibrance = VibranceAdjust::default();
            }
            AdjustmentKind::HueSaturation => {
                self.hue_saturation = HueSatAdjust::default();
            }
            AdjustmentKind::ColorBalance => {
                self.color_balance = ColorBalanceAdjust::default();
            }
        }
    }

    pub fn without_kind(&self, kind: AdjustmentKind) -> Self {
        let mut copy = self.clone();
        copy.reset_kind(kind);
        copy
    }

    pub fn active_summary(&self) -> String {
        let names: Vec<&str> = AdjustmentKind::ALL
            .iter()
            .copied()
            .filter(|k| self.is_kind_active(*k))
            .map(AdjustmentKind::window_title)
            .collect();
        names.join(", ")
    }
}

/// Precompiled per-channel `f32` LUTs + active color-stage flags for fast buffer processing.
pub struct CompiledAdjustments {
    r_lut: [f32; 256],
    g_lut: [f32; 256],
    b_lut: [f32; 256],
    has_tone_lut: bool,
    color_balance: Option<ColorBalanceAdjust>,
    vibrance: Option<VibranceAdjust>,
    hue_saturation: Option<HueSatAdjust>,
}

impl CompiledAdjustments {
    pub fn compile(adj: &ImageAdjustments) -> Self {
        let has_exposure = !adj.exposure.is_identity();
        let has_levels = !adj.levels.is_identity();
        let has_curves = !adj.curves.is_identity();
        let has_bc = !adj.brightness_contrast.is_identity();
        let has_tone_lut = has_exposure || has_levels || has_curves || has_bc;

        let mut r_lut = [0.0_f32; 256];
        let mut g_lut = [0.0_f32; 256];
        let mut b_lut = [0.0_f32; 256];

        if has_tone_lut {
            let curve_luts: [Option<[f32; 256]>; 4] = if has_curves {
                [
                    if adj.curves.channels[0].is_identity() {
                        None
                    } else {
                        Some(adj.curves.channels[0].build_lut())
                    },
                    if adj.curves.channels[1].is_identity() {
                        None
                    } else {
                        Some(adj.curves.channels[1].build_lut())
                    },
                    if adj.curves.channels[2].is_identity() {
                        None
                    } else {
                        Some(adj.curves.channels[2].build_lut())
                    },
                    if adj.curves.channels[3].is_identity() {
                        None
                    } else {
                        Some(adj.curves.channels[3].build_lut())
                    },
                ]
            } else {
                [None, None, None, None]
            };

            let out_luts = [&mut r_lut, &mut g_lut, &mut b_lut];
            for (ch_idx, lut) in out_luts.into_iter().enumerate() {
                for (i, slot) in lut.iter_mut().enumerate() {
                    let mut v = i as f32 / 255.0;
                    if has_exposure {
                        v = adj.exposure.eval(v);
                    }
                    if has_levels {
                        if !adj.levels.channels[0].is_identity() {
                            v = adj.levels.channels[0].eval(v);
                        }
                        if !adj.levels.channels[ch_idx + 1].is_identity() {
                            v = adj.levels.channels[ch_idx + 1].eval(v);
                        }
                    }
                    if has_curves {
                        if let Some(rgb_c) = &curve_luts[0] {
                            v = sample_lut(rgb_c, v);
                        }
                        if let Some(ch_c) = &curve_luts[ch_idx + 1] {
                            v = sample_lut(ch_c, v);
                        }
                    }
                    if has_bc {
                        v = adj.brightness_contrast.eval(v);
                    }
                    *slot = v.clamp(0.0, 1.0);
                }
            }
        }

        Self {
            r_lut,
            g_lut,
            b_lut,
            has_tone_lut,
            color_balance: (!adj.color_balance.is_identity()).then_some(adj.color_balance),
            vibrance: (!adj.vibrance.is_identity()).then_some(adj.vibrance),
            hue_saturation: (!adj.hue_saturation.is_identity()).then_some(adj.hue_saturation),
        }
    }

    pub fn is_identity(&self) -> bool {
        !self.has_tone_lut
            && self.color_balance.is_none()
            && self.vibrance.is_none()
            && self.hue_saturation.is_none()
    }

    #[inline]
    pub fn apply_pixel(&self, rgb: [u8; 3]) -> [u8; 3] {
        let (mut r, mut g, mut b) = if self.has_tone_lut {
            (
                self.r_lut[rgb[0] as usize],
                self.g_lut[rgb[1] as usize],
                self.b_lut[rgb[2] as usize],
            )
        } else {
            (
                rgb[0] as f32 / 255.0,
                rgb[1] as f32 / 255.0,
                rgb[2] as f32 / 255.0,
            )
        };

        if let Some(cb) = self.color_balance {
            cb.apply(&mut r, &mut g, &mut b);
        }
        if let Some(vib) = self.vibrance {
            vib.apply(&mut r, &mut g, &mut b);
        }
        if let Some(hs) = self.hue_saturation {
            hs.apply(&mut r, &mut g, &mut b);
        }

        [
            (r * 255.0).round().clamp(0.0, 255.0) as u8,
            (g * 255.0).round().clamp(0.0, 255.0) as u8,
            (b * 255.0).round().clamp(0.0, 255.0) as u8,
        ]
    }

    /// Apply adjustments into `dst` (same length as `src`), preserving the alpha channel verbatim.
    pub fn apply_buffer_into(&self, src: &[u8], dst: &mut [u8]) {
        debug_assert_eq!(src.len(), dst.len());
        if self.is_identity() {
            dst.copy_from_slice(src);
            return;
        }
        let has_color =
            self.color_balance.is_some() || self.vibrance.is_some() || self.hue_saturation.is_some();

        if !has_color {
            // Ultra-fast tone-LUT-only path.
            for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                if s[3] == 0 {
                    d.copy_from_slice(s);
                    continue;
                }
                d[0] = (self.r_lut[s[0] as usize] * 255.0).round() as u8;
                d[1] = (self.g_lut[s[1] as usize] * 255.0).round() as u8;
                d[2] = (self.b_lut[s[2] as usize] * 255.0).round() as u8;
                d[3] = s[3];
            }
            return;
        }

        for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            if s[3] == 0 {
                d.copy_from_slice(s);
                continue;
            }
            let out = self.apply_pixel([s[0], s[1], s[2]]);
            d[0] = out[0];
            d[1] = out[1];
            d[2] = out[2];
            d[3] = s[3];
        }
    }
}

/// Apply `adjustments` to an unpremultiplied RGBA8 buffer, preserving alpha verbatim.
pub fn apply_adjustments(rgba_unmultiplied: &[u8], adjustments: &ImageAdjustments) -> Vec<u8> {
    if adjustments.is_identity() {
        return rgba_unmultiplied.to_vec();
    }
    let compiled = CompiledAdjustments::compile(adjustments);
    let mut dst = vec![0u8; rgba_unmultiplied.len()];
    compiled.apply_buffer_into(rgba_unmultiplied, &mut dst);
    dst
}

/// Apply `adjustments` to a single RGB triplet in `0.0..=1.0` (used by eyedropper / clone sampling).
pub fn apply_adjustments_rgb_f32(rgb: [f32; 3], adj: &ImageAdjustments) -> [f32; 3] {
    if adj.is_identity() {
        return rgb;
    }
    let mut r = rgb[0].clamp(0.0, 1.0);
    let mut g = rgb[1].clamp(0.0, 1.0);
    let mut b = rgb[2].clamp(0.0, 1.0);

    if !adj.exposure.is_identity() {
        r = adj.exposure.eval(r);
        g = adj.exposure.eval(g);
        b = adj.exposure.eval(b);
    }
    if !adj.levels.is_identity() {
        if !adj.levels.channels[0].is_identity() {
            r = adj.levels.channels[0].eval(r);
            g = adj.levels.channels[0].eval(g);
            b = adj.levels.channels[0].eval(b);
        }
        if !adj.levels.channels[1].is_identity() {
            r = adj.levels.channels[1].eval(r);
        }
        if !adj.levels.channels[2].is_identity() {
            g = adj.levels.channels[2].eval(g);
        }
        if !adj.levels.channels[3].is_identity() {
            b = adj.levels.channels[3].eval(b);
        }
    }
    if !adj.curves.is_identity() {
        if !adj.curves.channels[0].is_identity() {
            let lut = adj.curves.channels[0].build_lut();
            r = sample_lut(&lut, r);
            g = sample_lut(&lut, g);
            b = sample_lut(&lut, b);
        }
        if !adj.curves.channels[1].is_identity() {
            let lut = adj.curves.channels[1].build_lut();
            r = sample_lut(&lut, r);
        }
        if !adj.curves.channels[2].is_identity() {
            let lut = adj.curves.channels[2].build_lut();
            g = sample_lut(&lut, g);
        }
        if !adj.curves.channels[3].is_identity() {
            let lut = adj.curves.channels[3].build_lut();
            b = sample_lut(&lut, b);
        }
    }
    if !adj.brightness_contrast.is_identity() {
        r = adj.brightness_contrast.eval(r);
        g = adj.brightness_contrast.eval(g);
        b = adj.brightness_contrast.eval(b);
    }
    if !adj.color_balance.is_identity() {
        adj.color_balance.apply(&mut r, &mut g, &mut b);
    }
    if !adj.vibrance.is_identity() {
        adj.vibrance.apply(&mut r, &mut g, &mut b);
    }
    if !adj.hue_saturation.is_identity() {
        adj.hue_saturation.apply(&mut r, &mut g, &mut b);
    }

    [r, g, b]
}

/// Compute `[RGB-luminance, Red, Green, Blue]` 256-bin histograms for visible (`alpha > 0`) pixels.
pub fn compute_histogram(rgba_unmultiplied: &[u8]) -> [[u32; 256]; 4] {
    let mut hist = [[0u32; 256]; 4];
    for px in rgba_unmultiplied.chunks_exact(4) {
        if px[3] == 0 {
            continue;
        }
        let r = px[0] as usize;
        let g = px[1] as usize;
        let b = px[2] as usize;
        // Integer Rec.601 luminance: (77*R + 150*G + 29*B + 128) >> 8
        let lum = ((77 * r + 150 * g + 29 * b + 128) >> 8).min(255);
        hist[0][lum] += 1;
        hist[1][r] += 1;
        hist[2][g] += 1;
        hist[3][b] += 1;
    }
    hist
}

/// Downsample an RGBA8 buffer to fit within `max_dim` on its longest edge (for smooth live previews).
pub fn downsample_rgba(width: u32, height: u32, src: &[u8], max_dim: u32) -> (u32, u32, Vec<u8>) {
    let max_edge = width.max(height);
    if max_edge <= max_dim || width == 0 || height == 0 {
        return (width, height, src.to_vec());
    }
    let scale = max_dim as f32 / max_edge as f32;
    let out_w = ((width as f32 * scale).round() as u32).max(1);
    let out_h = ((height as f32 * scale).round() as u32).max(1);
    let mut dst = vec![0u8; (out_w * out_h * 4) as usize];
    let sw = width as usize;
    let sh = height as usize;
    for oy in 0..out_h as usize {
        let sy = ((oy as f32 + 0.5) / out_h as f32 * sh as f32) as usize;
        let sy = sy.min(sh - 1);
        for ox in 0..out_w as usize {
            let sx = ((ox as f32 + 0.5) / out_w as f32 * sw as f32) as usize;
            let sx = sx.min(sw - 1);
            let si = (sy * sw + sx) * 4;
            let di = (oy * out_w as usize + ox) * 4;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    (out_w, out_h, dst)
}

// =============================================================================
// Color-space & LUT helpers
// =============================================================================

#[inline]
fn sample_lut(lut: &[f32; 256], x: f32) -> f32 {
    let pos = (x.clamp(0.0, 1.0) * 255.0).clamp(0.0, 255.0);
    let i0 = pos.floor() as usize;
    let i1 = (i0 + 1).min(255);
    let frac = pos - i0 as f32;
    lut[i0] * (1.0 - frac) + lut[i1] * frac
}

#[inline]
fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

#[inline]
fn hue_range_weight(hue_deg: f32, center_deg: f32) -> f32 {
    let d = ((hue_deg - center_deg + 180.0).rem_euclid(360.0) - 180.0).abs();
    if d <= 15.0 {
        1.0
    } else if d < 45.0 {
        (45.0 - d) / 30.0
    } else {
        0.0
    }
}

#[inline]
fn rgb_to_hue_deg(r: f32, g: f32, b: f32, max_c: f32, delta: f32) -> f32 {
    let h = if (max_c - r).abs() < 1e-6 {
        ((g - b) / delta).rem_euclid(6.0)
    } else if (max_c - g).abs() < 1e-6 {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    (h * 60.0).rem_euclid(360.0)
}

#[inline]
fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let delta = max_c - min_c;
    let l = (max_c + min_c) * 0.5;
    if delta < 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = if l <= 0.5 {
        delta / (max_c + min_c).max(1e-6)
    } else {
        delta / (2.0 - max_c - min_c).max(1e-6)
    };
    let h = rgb_to_hue_deg(r, g, b, max_c, delta);
    (h, s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

#[inline]
pub fn hsl_to_rgb(h_deg: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    if s < 1e-6 {
        return (l, l, l);
    }
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = h_deg.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (hp.rem_euclid(2.0) - 1.0).abs());
    let (r1, g1, b1) = if hp < 1.0 {
        (c, x, 0.0)
    } else if hp < 2.0 {
        (x, c, 0.0)
    } else if hp < 3.0 {
        (0.0, c, x)
    } else if hp < 4.0 {
        (0.0, x, c)
    } else if hp < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = l - c * 0.5;
    (
        (r1 + m).clamp(0.0, 1.0),
        (g1 + m).clamp(0.0, 1.0),
        (b1 + m).clamp(0.0, 1.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_preserves_every_pixel_and_alpha() {
        let src = vec![0, 50, 200, 128, 255, 127, 0, 255, 12, 34, 56, 0];
        let adj = ImageAdjustments::default();
        assert!(adj.is_identity());
        assert_eq!(apply_adjustments(&src, &adj), src);
    }

    #[test]
    fn brightness_contrast_modern_and_legacy() {
        let mut bc = BrightnessContrastAdjust {
            brightness: 60.0,
            contrast: 0.0,
            use_legacy: false,
        };
        assert!(bc.eval(0.5) > 0.5);
        assert!(bc.eval(0.0) < 0.25);

        bc.brightness = -60.0;
        assert!(bc.eval(0.5) < 0.5);

        // Modern contrast S-curve lifts highlights and lowers shadows while fixing midpoint.
        let contrast = BrightnessContrastAdjust {
            brightness: 0.0,
            contrast: 80.0,
            use_legacy: false,
        };
        assert!((contrast.eval(0.5) - 0.5).abs() < 1e-4);
        assert!(contrast.eval(0.25) < 0.25);
        assert!(contrast.eval(0.75) > 0.75);

        // Legacy contrast clips strongly at high values.
        let legacy = BrightnessContrastAdjust {
            brightness: 0.0,
            contrast: 80.0,
            use_legacy: true,
        };
        assert!(legacy.eval(0.1) < 0.01);
        assert!(legacy.eval(0.9) > 0.99);
    }

    #[test]
    fn levels_maps_black_white_gamma_and_output() {
        let lvl = LevelsChannel {
            input_black: 51,
            gamma: 1.5,
            input_white: 204,
            output_black: 20,
            output_white: 235,
        };
        assert!((lvl.eval(0.1) - 20.0 / 255.0).abs() < 1e-3);
        assert!((lvl.eval(0.9) - 235.0 / 255.0).abs() < 1e-3);
        // Gamma > 1 brightens midtones relative to linear midpoint.
        let lin_mid = (20.0 + 235.0) * 0.5 / 255.0;
        assert!(lvl.eval(0.5) > lin_mid);

        // Output inversion works like Photoshop.
        let inv = LevelsChannel {
            output_black: 255,
            output_white: 0,
            ..Default::default()
        };
        assert!((inv.eval(0.0) - 1.0).abs() < 1e-4);
        assert!((inv.eval(1.0) - 0.0).abs() < 1e-4);
    }

    #[test]
    fn curves_spline_is_monotonic_and_supports_negative() {
        let mut curve = CurveChannel::default();
        assert!(curve.is_identity());
        let lut = curve.build_lut();
        for i in 0..256 {
            assert!((lut[i] - i as f32 / 255.0).abs() < 1e-4);
        }

        curve.points = CurvesPreset::StrongContrast.points();
        let sc = curve.build_lut();
        for i in 0..255 {
            assert!(sc[i] <= sc[i + 1] + 1e-5, "S-curve must remain monotonic");
        }
        assert!(sc[64] < 64.0 / 255.0);
        assert!(sc[192] > 192.0 / 255.0);

        curve.points = CurvesPreset::Negative.points();
        let neg = curve.build_lut();
        assert!((neg[0] - 1.0).abs() < 1e-4);
        assert!((neg[255] - 0.0).abs() < 1e-4);
    }

    #[test]
    fn exposure_doubles_linear_light_per_stop() {
        let plus_one = ExposureAdjust {
            exposure: 1.0,
            offset: 0.0,
            gamma: 1.0,
        };
        let in_srgb = 0.4;
        let out_srgb = plus_one.eval(in_srgb);
        let lin_in = srgb_to_linear(in_srgb);
        let lin_out = srgb_to_linear(out_srgb);
        assert!((lin_out - lin_in * 2.0).abs() < 1e-3);

        let dark_gamma = ExposureAdjust {
            exposure: 0.0,
            offset: 0.0,
            gamma: 0.5,
        };
        assert!(dark_gamma.eval(0.5) < 0.5);
    }

    #[test]
    fn vibrance_boosts_muted_more_than_saturated_and_desaturates() {
        let vib = VibranceAdjust {
            vibrance: 100.0,
            saturation: 0.0,
        };
        let (mut mr, mut mg, mut mb) = (0.55, 0.45, 0.45);
        vib.apply(&mut mr, &mut mg, &mut mb);
        let muted_gain = (mr - mb) - 0.10;

        let (mut sr, mut sg, mut sb) = (0.95, 0.10, 0.10);
        vib.apply(&mut sr, &mut sg, &mut sb);
        let sat_gain = (sr - sb) - 0.85;
        assert!(muted_gain > sat_gain);

        // Negative saturation -100 produces neutral gray.
        let gray = VibranceAdjust {
            vibrance: 0.0,
            saturation: -100.0,
        };
        let (mut r, mut g, mut b) = (0.9, 0.2, 0.3);
        gray.apply(&mut r, &mut g, &mut b);
        assert!((r - g).abs() < 1e-4 && (g - b).abs() < 1e-4);
    }

    #[test]
    fn hue_saturation_shifts_target_range_and_colorizes() {
        let mut hs = HueSatAdjust::default();
        hs.entry_mut(HueSatRange::Reds).hue = 120.0; // Red -> Green

        let (mut r, mut g, mut b) = (0.9, 0.1, 0.1);
        hs.apply(&mut r, &mut g, &mut b);
        assert!(g > r && g > b, "red should shift to green");

        let (mut br, mut bg, mut bb) = (0.1, 0.1, 0.9);
        hs.apply(&mut br, &mut bg, &mut bb);
        assert!((bb - 0.9).abs() < 1e-3 && (br - 0.1).abs() < 1e-3, "blue untouched");

        let colorize = HueSatAdjust {
            colorize: true,
            colorize_hue: 210.0,
            colorize_saturation: 60.0,
            colorize_lightness: 0.0,
            ..Default::default()
        };
        let (mut cr, mut cg, mut cb) = (0.6, 0.6, 0.6);
        colorize.apply(&mut cr, &mut cg, &mut cb);
        assert!(cb > cr, "colorize 210 deg should tint neutral gray blue");
    }

    #[test]
    fn color_balance_shifts_midtones_and_preserves_white_luminosity() {
        let mut cb = ColorBalanceAdjust::default();
        cb.tone_mut(ColorBalanceTone::Midtones).cyan_red = 80.0;
        let (mut r, mut g, mut b) = (0.5, 0.5, 0.5);
        cb.apply(&mut r, &mut g, &mut b);
        assert!(r > g && r > b);
        let new_l = (r.max(g).max(b) + r.min(g).min(b)) * 0.5;
        assert!((new_l - 0.5).abs() < 1e-3, "preserve luminosity holds L");

        // Preserve luminosity keeps pure white pure white even with Highlight shift.
        cb.tone_mut(ColorBalanceTone::Highlights).yellow_blue = 100.0;
        let (mut wr, mut wg, mut wb) = (1.0, 1.0, 1.0);
        cb.apply(&mut wr, &mut wg, &mut wb);
        assert!((wr - 1.0).abs() < 1e-4 && (wg - 1.0).abs() < 1e-4 && (wb - 1.0).abs() < 1e-4);

        // Without preserve luminosity, pure white tints blue.
        cb.preserve_luminosity = false;
        cb.apply(&mut wr, &mut wg, &mut wb);
        assert!(wb > wr);
    }

    #[test]
    fn auto_levels_stretches_low_contrast_histogram() {
        let mut pixels = Vec::new();
        for v in 60u8..=180u8 {
            pixels.extend_from_slice(&[v, v, v, 255]);
        }
        let hist = compute_histogram(&pixels);
        let auto = LevelsAdjust::auto_from_histogram(&hist);
        assert!(auto.channel(ColorChannel::Red).input_black >= 58);
        assert!(auto.channel(ColorChannel::Red).input_white <= 182);
    }

    #[test]
    fn pipeline_matches_rgb_f32_helper_closely() {
        let mut adj = ImageAdjustments::default();
        adj.exposure.exposure = 0.4;
        adj.levels.channel_mut(ColorChannel::Rgb).input_black = 12;
        adj.curves.channel_mut(ColorChannel::Rgb).points = CurvesPreset::MediumContrast.points();
        adj.brightness_contrast.brightness = 15.0;
        adj.color_balance.tone_mut(ColorBalanceTone::Midtones).yellow_blue = 20.0;
        adj.vibrance.vibrance = 35.0;
        adj.hue_saturation.entry_mut(HueSatRange::Master).hue = 15.0;

        let rgba = vec![80, 120, 160, 200];
        let out_buf = apply_adjustments(&rgba, &adj);
        let out_f32 = apply_adjustments_rgb_f32([80.0 / 255.0, 120.0 / 255.0, 160.0 / 255.0], &adj);
        assert_eq!(out_buf[3], 200, "alpha must be preserved");
        for c in 0..3 {
            let f = (out_f32[c] * 255.0).round() as i32;
            assert!((out_buf[c] as i32 - f).abs() <= 2);
        }
    }
}
