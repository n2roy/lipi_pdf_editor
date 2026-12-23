//! Shared Google Docs / MS Word-style text formatting model used by both `Edit Text`
//! and `Add Text`, including presets, alignment, line spacing, lists, indentation, and
//! safe inline-editor background contrast selection.

/// Paragraph/heading style presets matching the Google Docs style dropdown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextStylePreset {
    #[default]
    NormalText,
    Title,
    Subtitle,
    Heading1,
    Heading2,
    Heading3,
}

impl TextStylePreset {
    pub const ALL: [Self; 6] = [
        Self::NormalText,
        Self::Title,
        Self::Subtitle,
        Self::Heading1,
        Self::Heading2,
        Self::Heading3,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::NormalText => "Normal text",
            Self::Title => "Title",
            Self::Subtitle => "Subtitle",
            Self::Heading1 => "Heading 1",
            Self::Heading2 => "Heading 2",
            Self::Heading3 => "Heading 3",
        }
    }

    /// Preview font size inside the dropdown menu (matches Google Docs visual hierarchy).
    pub fn preview_size(self) -> f32 {
        match self {
            Self::NormalText => 13.0,
            Self::Title => 24.0,
            Self::Subtitle => 15.0,
            Self::Heading1 => 19.0,
            Self::Heading2 => 16.0,
            Self::Heading3 => 14.0,
        }
    }

    /// Apply this preset's Word/Docs defaults to `style` while preserving the font family.
    pub fn apply_to(self, style: &mut TextFormatStyle) {
        style.preset = self;
        match self {
            Self::NormalText => {
                style.font_size = 11.0;
                style.bold = false;
                style.italic = false;
                style.color_rgb = [24, 24, 28];
                style.line_spacing = 1.15;
            }
            Self::Title => {
                style.font_size = 26.0;
                style.bold = false;
                style.italic = false;
                style.color_rgb = [18, 18, 22];
                style.line_spacing = 1.15;
            }
            Self::Subtitle => {
                style.font_size = 15.0;
                style.bold = false;
                style.italic = false;
                style.color_rgb = [89, 89, 89];
                style.line_spacing = 1.15;
            }
            Self::Heading1 => {
                style.font_size = 20.0;
                style.bold = false;
                style.italic = false;
                style.color_rgb = [18, 18, 22];
                style.line_spacing = 1.2;
            }
            Self::Heading2 => {
                style.font_size = 16.0;
                style.bold = true;
                style.italic = false;
                style.color_rgb = [24, 24, 28];
                style.line_spacing = 1.2;
            }
            Self::Heading3 => {
                style.font_size = 14.0;
                style.bold = true;
                style.italic = false;
                style.color_rgb = [67, 67, 67];
                style.line_spacing = 1.2;
            }
        }
    }
}

/// Horizontal text alignment within a text block.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl TextAlign {
    pub const ALL: [Self; 3] = [Self::Left, Self::Center, Self::Right];

    pub fn label(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Center => "Center",
            Self::Right => "Right",
        }
    }
}

pub const LINE_SPACING_PRESETS: [f32; 5] = [1.0, 1.15, 1.25, 1.5, 2.0];
pub const INDENT_STEP_PT: f32 = 18.0;
pub const MAX_INDENT_LEVEL: u8 = 6;
pub const MIN_FONT_SIZE_PT: f32 = 4.0;
pub const MAX_FONT_SIZE_PT: f32 = 144.0;

/// Full formatting state shared across `Add Text`, `Edit Text`, live preview, and PDF export.
#[derive(Clone, Debug, PartialEq)]
pub struct TextFormatStyle {
    pub preset: TextStylePreset,
    pub font_family: String,
    pub font_size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub color_rgb: [u8; 3],
    pub highlight_rgb: Option<[u8; 3]>,
    pub align: TextAlign,
    pub line_spacing: f32,
    pub indent_level: u8,
}

impl Default for TextFormatStyle {
    fn default() -> Self {
        Self {
            preset: TextStylePreset::NormalText,
            font_family: "Arial".to_string(),
            font_size: 14.0,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            color_rgb: [24, 24, 28],
            highlight_rgb: None,
            align: TextAlign::Left,
            line_spacing: 1.15,
            indent_level: 0,
        }
    }
}

impl TextFormatStyle {
    pub fn from_basic(
        font_family: impl Into<String>,
        font_size: f32,
        color_rgb: [u8; 3],
        bold: bool,
        italic: bool,
    ) -> Self {
        Self {
            font_family: font_family.into(),
            font_size: font_size.clamp(MIN_FONT_SIZE_PT, MAX_FONT_SIZE_PT),
            bold,
            italic,
            color_rgb,
            ..Default::default()
        }
    }

    /// Reset formatting back to clean plain `Normal text` (preserving chosen font family).
    pub fn clear_formatting(&mut self) {
        let family = if self.font_family.trim().is_empty() {
            "Arial".to_string()
        } else {
            self.font_family.clone()
        };
        *self = Self {
            preset: TextStylePreset::NormalText,
            font_family: family,
            font_size: 11.0,
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            color_rgb: [24, 24, 28],
            highlight_rgb: None,
            align: TextAlign::Left,
            line_spacing: 1.15,
            indent_level: 0,
        };
    }

    pub fn indent_pt(&self) -> f32 {
        f32::from(self.indent_level.min(MAX_INDENT_LEVEL)) * INDENT_STEP_PT
    }

    pub fn line_height_pt(&self) -> f32 {
        self.font_size.max(MIN_FONT_SIZE_PT) * self.line_spacing.clamp(0.8, 3.0)
    }

    /// Return horizontal offset of a line inside a box of width `block_w`.
    pub fn line_x_offset(align: TextAlign, line_w: f32, block_w: f32) -> f32 {
        let slack = (block_w - line_w).max(0.0);
        match align {
            TextAlign::Left => 0.0,
            TextAlign::Center => slack * 0.5,
            TextAlign::Right => slack,
        }
    }

    /// Returns true if any non-default visual formatting differs from plain unstyled text.
    pub fn has_line_decorations(&self) -> bool {
        self.underline || self.strikethrough || self.highlight_rgb.is_some()
    }
}

/// Remove an existing bullet (`• `, `- `) or numbered (`1. `) prefix from a single line.
pub fn strip_list_prefix(line: &str) -> &str {
    if let Some(rest) = line.strip_prefix("• ") {
        return rest;
    }
    if let Some(rest) = line.strip_prefix("- ") {
        return rest;
    }
    let trimmed = line.trim_start();
    let leading = line.len() - trimmed.len();
    let digits = trimmed
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits > 0 && trimmed[digits..].starts_with(". ") {
        return &line[leading + digits + 2..];
    }
    line
}

pub fn is_bullet_list(text: &str) -> bool {
    let mut saw_any = false;
    for line in text.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        saw_any = true;
        if !line.starts_with("• ") {
            return false;
        }
    }
    saw_any
}

pub fn is_numbered_list(text: &str) -> bool {
    let mut saw_any = false;
    for line in text.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        saw_any = true;
        let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 || !line[digits..].starts_with(". ") {
            return false;
        }
    }
    saw_any
}

/// Toggle `• ` bullets on all lines of `text` (removes numbering if present first).
pub fn toggle_bullet_list(text: &str) -> String {
    let turning_off = is_bullet_list(text);
    text.split('\n')
        .map(|line| {
            if turning_off {
                strip_list_prefix(line).to_string()
            } else if line.trim().is_empty() {
                "• ".to_string()
            } else {
                format!("• {}", strip_list_prefix(line))
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Toggle `1. `, `2. `, ... numbering on all lines of `text` (removes bullets if present first).
pub fn toggle_numbered_list(text: &str) -> String {
    let turning_off = is_numbered_list(text);
    let mut num = 1usize;
    text.split('\n')
        .map(|line| {
            if turning_off {
                strip_list_prefix(line).to_string()
            } else {
                let prefix = format!("{num}. ");
                num += 1;
                if line.trim().is_empty() {
                    prefix
                } else {
                    format!("{prefix}{}", strip_list_prefix(line))
                }
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// If the user just pressed Enter inside a bulleted or numbered list, return the prefix
/// to insert automatically for the next line (e.g., `"• "` or `"2. "`).
pub fn next_list_continuation_prefix(prev_line: &str) -> Option<String> {
    if prev_line.starts_with("• ") {
        return Some("• ".to_string());
    }
    let digits = prev_line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && prev_line[digits..].starts_with(". ")
        && let Ok(n) = prev_line[..digits].parse::<usize>()
    {
        return Some(format!("{}. ", n + 1));
    }
    None
}

/// Compute a guaranteed high-contrast opaque background color for the inline text editor
/// so Dark Mode never turns the input box black behind dark PDF text (and white PDF text
/// stays readable on a dark sampled or fallback backdrop).
pub fn inline_editor_bg_rgb(text_rgb: [u8; 3], sampled_bg: Option<[u8; 3]>) -> [u8; 3] {
    let lum = |c: [u8; 3]| {
        0.299 * f32::from(c[0]) + 0.587 * f32::from(c[1]) + 0.114 * f32::from(c[2])
    };
    let text_lum = lum(text_rgb);
    if let Some(bg) = sampled_bg
        && (lum(bg) - text_lum).abs() >= 70.0
    {
        return bg;
    }
    if text_lum > 185.0 {
        [34, 42, 56]
    } else {
        [255, 255, 255]
    }
}

/// Quick Google Docs / Material-style color palette swatches (5 rows × 10 columns = 50 colors).
pub const TEXT_COLOR_SWATCHES: [[u8; 3]; 50] = [
    // Row 1: neutrals / grayscale
    [0, 0, 0],
    [34, 34, 34],
    [67, 67, 67],
    [102, 102, 102],
    [136, 136, 136],
    [153, 153, 153],
    [183, 183, 183],
    [204, 204, 204],
    [239, 239, 239],
    [255, 255, 255],
    // Row 2: vibrant primaries
    [152, 0, 0],
    [255, 0, 0],
    [255, 153, 0],
    [255, 255, 0],
    [0, 255, 0],
    [0, 255, 255],
    [74, 134, 232],
    [0, 0, 255],
    [153, 0, 255],
    [255, 0, 255],
    // Row 3: soft tints
    [230, 184, 175],
    [244, 204, 204],
    [252, 229, 205],
    [255, 242, 204],
    [217, 234, 211],
    [208, 224, 227],
    [201, 218, 248],
    [207, 226, 243],
    [217, 210, 233],
    [234, 209, 220],
    // Row 4: rich midtones
    [166, 28, 0],
    [204, 0, 0],
    [230, 145, 56],
    [241, 194, 50],
    [106, 168, 79],
    [69, 129, 142],
    [60, 120, 216],
    [17, 85, 204],
    [103, 78, 167],
    [166, 77, 121],
    // Row 5: deep corporate / print shades
    [91, 15, 0],
    [102, 0, 0],
    [120, 63, 4],
    [127, 96, 0],
    [39, 78, 19],
    [12, 52, 61],
    [28, 69, 135],
    [7, 55, 99],
    [32, 18, 77],
    [76, 17, 48],
];

/// Expanded highlight swatch palette (3 rows × 6 columns = 18 colors).
pub const HIGHLIGHT_COLOR_SWATCHES: [[u8; 3]; 18] = [
    [255, 242, 117],
    [255, 229, 153],
    [255, 217, 153],
    [255, 196, 196],
    [255, 168, 168],
    [255, 196, 225],
    [217, 249, 157],
    [183, 240, 177],
    [167, 243, 208],
    [167, 226, 255],
    [191, 219, 254],
    [199, 210, 254],
    [224, 204, 255],
    [245, 208, 254],
    [228, 232, 238],
    [209, 213, 219],
    [254, 240, 138],
    [253, 186, 116],
];

/// Format RGB as `#RRGGBB`.
pub fn format_hex_rgb(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

/// Parse `#RRGGBB` or `RRGGBB` hex string into RGB bytes.
pub fn parse_hex_rgb(input: &str) -> Option<[u8; 3]> {
    let s = input.trim().trim_start_matches('#');
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some([r, g, b])
}

/// Word-wrap `text` lines to `max_w` using `measure_width` while preserving explicit newlines.
/// When `max_w` is `None` or non-positive, explicit lines are returned untouched.
pub fn wrap_text_lines(
    text: &str,
    max_w: Option<f32>,
    measure_width: impl Fn(&str) -> f32,
) -> Vec<String> {
    let limit = match max_w {
        Some(w) if w > 8.0 => w,
        _ => {
            return text
                .split('\n')
                .map(|l| l.trim_end_matches('\r').to_string())
                .collect();
        }
    };

    let mut out = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || measure_width(line) <= limit {
            out.push(line.to_string());
            continue;
        }
        let mut current = String::new();
        for chunk in line.split_inclusive(' ') {
            let trimmed_chunk = chunk.trim_end_matches(' ');
            let candidate = if current.is_empty() {
                trimmed_chunk.to_string()
            } else {
                format!("{current}{chunk}")
            };
            if measure_width(candidate.trim_end_matches(' ')) <= limit {
                current.push_str(chunk);
            } else if current.trim().is_empty() {
                // Single word wider than the box: break by character so nothing vanishes.
                let mut part = String::new();
                for ch in chunk.chars() {
                    part.push(ch);
                    if measure_width(&part) > limit && part.chars().count() > 1 {
                        part.pop();
                        out.push(std::mem::take(&mut part));
                        part.push(ch);
                    }
                }
                current = part;
            } else {
                out.push(current.trim_end_matches(' ').to_string());
                current = chunk.to_string();
            }
        }
        let tail = current.trim_end_matches(' ');
        if !tail.is_empty() {
            out.push(tail.to_string());
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn style_preset_applies_and_clear_resets() {
        let mut s = TextFormatStyle {
            font_family: "Georgia".to_string(),
            underline: true,
            strikethrough: true,
            highlight_rgb: Some([255, 242, 117]),
            align: TextAlign::Center,
            indent_level: 3,
            ..Default::default()
        };
        TextStylePreset::Heading2.apply_to(&mut s);
        assert_eq!(s.preset, TextStylePreset::Heading2);
        assert_eq!(s.font_size, 16.0);
        assert!(s.bold);
        assert_eq!(s.font_family, "Georgia");

        s.clear_formatting();
        assert_eq!(s.preset, TextStylePreset::NormalText);
        assert_eq!(s.font_size, 11.0);
        assert!(!s.bold && !s.italic && !s.underline && !s.strikethrough);
        assert!(s.highlight_rgb.is_none());
        assert_eq!(s.align, TextAlign::Left);
        assert_eq!(s.indent_level, 0);
        assert_eq!(s.font_family, "Georgia");
    }

    #[test]
    fn bullet_and_numbered_list_toggling() {
        let raw = "Alpha\nBeta\nGamma";
        let bulleted = toggle_bullet_list(raw);
        assert_eq!(bulleted, "• Alpha\n• Beta\n• Gamma");
        assert!(is_bullet_list(&bulleted));
        assert!(!is_numbered_list(&bulleted));

        let numbered = toggle_numbered_list(&bulleted);
        assert_eq!(numbered, "1. Alpha\n2. Beta\n3. Gamma");
        assert!(is_numbered_list(&numbered));
        assert_eq!(toggle_numbered_list(&numbered), raw);

        assert_eq!(
            next_list_continuation_prefix("• Item").as_deref(),
            Some("• ")
        );
        assert_eq!(
            next_list_continuation_prefix("3. Item").as_deref(),
            Some("4. ")
        );
        assert_eq!(next_list_continuation_prefix("Plain"), None);
    }

    #[test]
    fn alignment_offsets_and_editor_contrast() {
        assert_eq!(TextFormatStyle::line_x_offset(TextAlign::Left, 40.0, 100.0), 0.0);
        assert_eq!(TextFormatStyle::line_x_offset(TextAlign::Center, 40.0, 100.0), 30.0);
        assert_eq!(TextFormatStyle::line_x_offset(TextAlign::Right, 40.0, 100.0), 60.0);
        assert_eq!(TextFormatStyle::line_x_offset(TextAlign::Right, 120.0, 100.0), 0.0);

        // Dark text never gets dark background.
        assert_eq!(inline_editor_bg_rgb([0, 0, 0], Some([10, 10, 10])), [255, 255, 255]);
        // White text gets readable dark backdrop if no dark sample available.
        assert_eq!(inline_editor_bg_rgb([255, 255, 255], Some([250, 250, 250])), [34, 42, 56]);
        // High-contrast sampled paper tint is preserved.
        assert_eq!(inline_editor_bg_rgb([10, 10, 10], Some([245, 240, 220])), [245, 240, 220]);
    }

    #[test]
    fn hex_rgb_roundtrip_and_word_wrap() {
        assert_eq!(format_hex_rgb([17, 85, 204]), "#1155CC");
        assert_eq!(parse_hex_rgb("#1155cc"), Some([17, 85, 204]));
        assert_eq!(parse_hex_rgb("FF00AA"), Some([255, 0, 170]));
        assert_eq!(parse_hex_rgb("#123"), None);

        let wrapped = wrap_text_lines("North 24 Parganas West Bengal", Some(120.0), |s| {
            s.chars().count() as f32 * 8.0
        });
        assert!(wrapped.len() >= 2, "expected wrapping, got {wrapped:?}");
        assert_eq!(wrapped.join(" "), "North 24 Parganas West Bengal");

        let unwrapped = wrap_text_lines("North 24 Parganas West Bengal", None, |s| {
            s.chars().count() as f32 * 8.0
        });
        assert_eq!(unwrapped, vec!["North 24 Parganas West Bengal"]);
    }
}
