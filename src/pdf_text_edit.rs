use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use ttf_parser::Face;

use crate::font_manager::RequestedFont;
use crate::text_format::TextFormatStyle;

/// Classification of a PDF page when entering Edit Text mode.
#[derive(Clone, Debug)]
pub enum PageTextKind {
    EditableText(Vec<PdfTextRun>),
    /// Scanned PDF containing only invisible OCR text (`3 Tr`).
    InvisibleOcrOnly(#[allow(dead_code)] Vec<PdfTextRun>),
    /// Raster/image-only page with zero extractable text runs.
    ImageBased,
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextStreamOwner {
    Page,
    FormXObject(ObjectId),
}

/// Exact reference to a single text-showing operator (`Tj`, `TJ`, `'`, `"`) inside a content stream.
#[derive(Clone, Debug)]
pub struct TextOpRef {
    pub stream_owner: TextStreamOwner,
    pub op_index: usize,
    /// Horizontal text-space advance (unscaled by `Tm`) so blanking preserves sibling positions.
    pub advance_ts: f64,
}

/// Logical clickable line/span of editable PDF text extracted from a page content stream.
#[derive(Clone, Debug)]
pub struct PdfTextRun {
    pub id: u64,
    pub page_uid: u64,
    pub ops: Vec<TextOpRef>,
    pub font_res_name: Vec<u8>,
    pub raw_base_font: String,
    pub requested_font: RequestedFont,
    pub text: String,
    /// `[x, y, width, height]` in top-left unscaled page display points.
    pub display_bbox: [f32; 4],
    /// Effective text matrix (`text_matrix * ctm`) at the start of this run in PDF user space.
    pub eff_matrix: [f64; 6],
    /// Effective font size in display points (includes `Tm` & `ctm` scaling).
    pub font_size: f32,
    pub color_rgb: [u8; 3],
    pub render_mode: i64,
}

/// Non-destructive live edit replacing an existing `PdfTextRun`.
#[derive(Clone, Debug)]
pub struct EditedTextRun {
    pub id: u64,
    pub page_uid: u64,
    pub original: PdfTextRun,
    pub new_text: String,
    pub font_path: PathBuf,
    pub font_face_index: u32,
    pub font_display_name: String,
    pub font_size: f32,
    pub color_rgb: [u8; 3],
    pub style: TextFormatStyle,
    /// Optional user-resized box width in page points (wraps text inside this width when set).
    pub box_width: Option<f32>,
    /// Display-space drag offset `[dx, dy]` in page points (top-left origin).
    pub offset_pt: [f32; 2],
    /// Clockwise rotation around the center of the edited text box in display degrees (`0..360`).
    pub rotation_deg: f32,
}

#[derive(Clone, Debug)]
struct GraphicsState {
    ctm: [f64; 6],
    font_res: Vec<u8>,
    font_size: f64,
    leading: f64,
    char_spacing: f64,
    word_spacing: f64,
    h_scale: f64,
    rise: f64,
    render_mode: i64,
    fill_rgb: [u8; 3],
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            ctm: IDENTITY,
            font_res: Vec::new(),
            font_size: 12.0,
            leading: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            h_scale: 1.0,
            rise: 0.0,
            render_mode: 0,
            fill_rgb: [0, 0, 0],
        }
    }
}

const IDENTITY: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

#[derive(Clone, Copy, Debug)]
enum SimpleEncoding {
    WinAnsi,
    MacRoman,
}

struct ParsedFontMeta {
    raw_base_font: String,
    is_two_byte: bool,
    to_unicode: Option<HashMap<u32, String>>,
    encoding: SimpleEncoding,
    simple_widths: HashMap<u8, f64>,
    cid_widths: HashMap<u16, f64>,
    default_width: f64,
}

impl Default for ParsedFontMeta {
    fn default() -> Self {
        Self {
            raw_base_font: "Helvetica".to_string(),
            is_two_byte: false,
            to_unicode: None,
            encoding: SimpleEncoding::WinAnsi,
            simple_widths: HashMap::new(),
            cid_widths: HashMap::new(),
            default_width: 550.0,
        }
    }
}

impl ParsedFontMeta {
    fn char_width_1000(&self, code: u32) -> f64 {
        if self.is_two_byte {
            self.cid_widths
                .get(&(code as u16))
                .copied()
                .unwrap_or(self.default_width)
        } else {
            self.simple_widths
                .get(&(code as u8))
                .copied()
                .unwrap_or(self.default_width)
        }
    }

    fn decode_bytes(&self, bytes: &[u8]) -> (String, f64) {
        let mut text = String::new();
        let mut width_1000 = 0.0_f64;

        if self.is_two_byte {
            let mut i = 0;
            while i + 1 < bytes.len() {
                let code = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as u32;
                i += 2;
                width_1000 += self.char_width_1000(code);
                if let Some(cmap) = &self.to_unicode
                    && let Some(s) = cmap.get(&code)
                {
                    text.push_str(s);
                } else if let Some(ch) = char::from_u32(code) {
                    text.push(ch);
                }
            }
            return (text, width_1000);
        }

        for &b in bytes {
            width_1000 += self.char_width_1000(u32::from(b));
            if let Some(cmap) = &self.to_unicode
                && let Some(s) = cmap.get(&u32::from(b))
            {
                text.push_str(s);
                continue;
            }
            match self.encoding {
                SimpleEncoding::MacRoman => text.push(decode_macroman_byte(b)),
                SimpleEncoding::WinAnsi => text.push(decode_winansi_byte(b)),
            }
        }

        (text, width_1000)
    }
}

struct ExtractorState {
    next_id: u64,
    page_uid: u64,
    crop_box: [f32; 4],
    rotate: i64,
    has_images: bool,
    raw_runs: Vec<PdfTextRun>,
    visited_forms: HashSet<ObjectId>,
}

/// Extract clickable text runs and classify whether a page is editable text or image-based.
pub fn extract_page_text_runs(
    doc: &Document,
    page_id: ObjectId,
    page_uid: u64,
    crop_box: [f32; 4],
    rotate: i64,
) -> PageTextKind {
    let raw_bytes = doc.get_page_content(page_id);
    let mut state = ExtractorState {
        next_id: 1,
        page_uid,
        crop_box,
        rotate,
        has_images: false,
        raw_runs: Vec::new(),
        visited_forms: HashSet::new(),
    };

    if !raw_bytes.is_empty()
        && let Ok(content) = Content::decode(&raw_bytes)
    {
        let res_dict = page_resources_dict(doc, page_id);
        let font_cache = build_font_cache(doc, res_dict.as_ref());
        walk_content_stream(
            doc,
            &content.operations,
            TextStreamOwner::Page,
            res_dict.as_ref(),
            &font_cache,
            IDENTITY,
            0,
            &mut state,
        );
    }

    let merged = merge_adjacent_runs(state.raw_runs);
    let visible: Vec<PdfTextRun> = merged
        .iter()
        .filter(|r| r.render_mode != 3 && !r.text.trim().is_empty())
        .cloned()
        .collect();
    if !visible.is_empty() {
        return PageTextKind::EditableText(visible);
    }
    let invisible: Vec<PdfTextRun> = merged
        .into_iter()
        .filter(|r| r.render_mode == 3 && !r.text.trim().is_empty())
        .collect();
    if !invisible.is_empty() {
        return PageTextKind::InvisibleOcrOnly(invisible);
    }
    if state.has_images {
        PageTextKind::ImageBased
    } else {
        PageTextKind::Empty
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_content_stream(
    doc: &Document,
    ops: &[Operation],
    owner: TextStreamOwner,
    resources: Option<&Dictionary>,
    font_cache: &HashMap<Vec<u8>, ParsedFontMeta>,
    initial_ctm: [f64; 6],
    depth: usize,
    out: &mut ExtractorState,
) {
    if depth > 6 {
        return;
    }

    let mut stack: Vec<GraphicsState> = Vec::new();
    let mut gs = GraphicsState {
        ctm: initial_ctm,
        ..Default::default()
    };
    let mut text_matrix = IDENTITY;
    let mut text_line_matrix = IDENTITY;

    for (op_index, op) in ops.iter().enumerate() {
        match op.operator.as_str() {
            "q" => stack.push(gs.clone()),
            "Q" => {
                if let Some(prev) = stack.pop() {
                    gs = prev;
                }
            }
            "cm" => {
                if let Some(m) = operands_to_matrix(&op.operands) {
                    gs.ctm = mat_mul(m, gs.ctm);
                }
            }
            "g" => {
                if let Some(g) = op.operands.first().and_then(obj_f64) {
                    let v = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
                    gs.fill_rgb = [v, v, v];
                }
            }
            "rg" => {
                if op.operands.len() >= 3
                    && let (Some(r), Some(g), Some(b)) = (
                        obj_f64(&op.operands[0]),
                        obj_f64(&op.operands[1]),
                        obj_f64(&op.operands[2]),
                    )
                {
                    gs.fill_rgb = [
                        (r.clamp(0.0, 1.0) * 255.0).round() as u8,
                        (g.clamp(0.0, 1.0) * 255.0).round() as u8,
                        (b.clamp(0.0, 1.0) * 255.0).round() as u8,
                    ];
                }
            }
            "k" => {
                if op.operands.len() >= 4
                    && let (Some(c), Some(m), Some(y), Some(k)) = (
                        obj_f64(&op.operands[0]),
                        obj_f64(&op.operands[1]),
                        obj_f64(&op.operands[2]),
                        obj_f64(&op.operands[3]),
                    )
                {
                    let r = ((1.0 - c) * (1.0 - k)).clamp(0.0, 1.0);
                    let g = ((1.0 - m) * (1.0 - k)).clamp(0.0, 1.0);
                    let b = ((1.0 - y) * (1.0 - k)).clamp(0.0, 1.0);
                    gs.fill_rgb = [
                        (r * 255.0).round() as u8,
                        (g * 255.0).round() as u8,
                        (b * 255.0).round() as u8,
                    ];
                }
            }
            "sc" | "scn" => {
                let nums: Vec<f64> = op.operands.iter().filter_map(obj_f64).collect();
                match nums.as_slice() {
                    [g] => {
                        let v = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
                        gs.fill_rgb = [v, v, v];
                    }
                    [r, g, b] => {
                        gs.fill_rgb = [
                            (r.clamp(0.0, 1.0) * 255.0).round() as u8,
                            (g.clamp(0.0, 1.0) * 255.0).round() as u8,
                            (b.clamp(0.0, 1.0) * 255.0).round() as u8,
                        ];
                    }
                    [c, m, y, k] => {
                        let r = ((1.0 - c) * (1.0 - k)).clamp(0.0, 1.0);
                        let g = ((1.0 - m) * (1.0 - k)).clamp(0.0, 1.0);
                        let b = ((1.0 - y) * (1.0 - k)).clamp(0.0, 1.0);
                        gs.fill_rgb = [
                            (r * 255.0).round() as u8,
                            (g * 255.0).round() as u8,
                            (b * 255.0).round() as u8,
                        ];
                    }
                    _ => {}
                }
            }
            "BT" => {
                text_matrix = IDENTITY;
                text_line_matrix = IDENTITY;
            }
            "ET" => {}
            "Tm" => {
                if let Some(m) = operands_to_matrix(&op.operands) {
                    text_matrix = m;
                    text_line_matrix = m;
                }
            }
            "Td" => {
                if op.operands.len() >= 2
                    && let (Some(tx), Some(ty)) =
                        (obj_f64(&op.operands[0]), obj_f64(&op.operands[1]))
                {
                    text_line_matrix = mat_mul([1.0, 0.0, 0.0, 1.0, tx, ty], text_line_matrix);
                    text_matrix = text_line_matrix;
                }
            }
            "TD" => {
                if op.operands.len() >= 2
                    && let (Some(tx), Some(ty)) =
                        (obj_f64(&op.operands[0]), obj_f64(&op.operands[1]))
                {
                    gs.leading = -ty;
                    text_line_matrix = mat_mul([1.0, 0.0, 0.0, 1.0, tx, ty], text_line_matrix);
                    text_matrix = text_line_matrix;
                }
            }
            "T*" => {
                text_line_matrix = mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, -gs.leading], text_line_matrix);
                text_matrix = text_line_matrix;
            }
            "TL" => {
                if let Some(tl) = op.operands.first().and_then(obj_f64) {
                    gs.leading = tl;
                }
            }
            "Tc" => {
                if let Some(tc) = op.operands.first().and_then(obj_f64) {
                    gs.char_spacing = tc;
                }
            }
            "Tw" => {
                if let Some(tw) = op.operands.first().and_then(obj_f64) {
                    gs.word_spacing = tw;
                }
            }
            "Tz" => {
                if let Some(tz) = op.operands.first().and_then(obj_f64) {
                    gs.h_scale = (tz / 100.0).max(0.01);
                }
            }
            "Ts" => {
                if let Some(ts) = op.operands.first().and_then(obj_f64) {
                    gs.rise = ts;
                }
            }
            "Tr" => {
                if let Some(tr) = op.operands.first().and_then(|o| o.as_i64().ok()) {
                    gs.render_mode = tr;
                }
            }
            "Tf" => {
                if op.operands.len() >= 2 {
                    if let Ok(name) = op.operands[0].as_name() {
                        gs.font_res = name.to_vec();
                    }
                    if let Some(size) = obj_f64(&op.operands[1]) {
                        gs.font_size = size;
                    }
                }
            }
            "Tj" | "'" | "\"" => {
                let string_bytes = match op.operator.as_str() {
                    "'" => {
                        text_line_matrix =
                            mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, -gs.leading], text_line_matrix);
                        text_matrix = text_line_matrix;
                        op.operands.first().and_then(|o| o.as_str().ok())
                    }
                    "\"" => {
                        if op.operands.len() >= 3 {
                            if let Some(tw) = obj_f64(&op.operands[0]) {
                                gs.word_spacing = tw;
                            }
                            if let Some(tc) = obj_f64(&op.operands[1]) {
                                gs.char_spacing = tc;
                            }
                            text_line_matrix =
                                mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, -gs.leading], text_line_matrix);
                            text_matrix = text_line_matrix;
                            op.operands[2].as_str().ok()
                        } else {
                            None
                        }
                    }
                    _ => op.operands.first().and_then(|o| o.as_str().ok()),
                };

                if let Some(bytes) = string_bytes {
                    let meta = font_cache.get(&gs.font_res);
                    let default_meta = ParsedFontMeta::default();
                    let font = meta.unwrap_or(&default_meta);
                    let (text, w1000) = font.decode_bytes(bytes);
                    let extra_spacing = calc_spacing_ts(bytes, font.is_two_byte, &gs);
                    let advance_ts =
                        (w1000 / 1000.0 * gs.font_size.abs() + extra_spacing) * gs.h_scale;

                    record_text_run(
                        out,
                        owner,
                        op_index,
                        font,
                        &gs,
                        text_matrix,
                        text,
                        advance_ts,
                    );
                    text_matrix = mat_mul([1.0, 0.0, 0.0, 1.0, advance_ts, 0.0], text_matrix);
                }
            }
            "TJ" => {
                if let Some(Object::Array(items)) = op.operands.first() {
                    let meta = font_cache.get(&gs.font_res);
                    let default_meta = ParsedFontMeta::default();
                    let font = meta.unwrap_or(&default_meta);

                    let mut text = String::new();
                    let mut advance_ts = 0.0_f64;

                    for item in items {
                        match item {
                            Object::String(bytes, _) => {
                                let (chunk, w1000) = font.decode_bytes(bytes);
                                text.push_str(&chunk);
                                let extra = calc_spacing_ts(bytes, font.is_two_byte, &gs);
                                advance_ts +=
                                    (w1000 / 1000.0 * gs.font_size.abs() + extra) * gs.h_scale;
                            }
                            Object::Integer(i) => {
                                let adj = *i as f64;
                                if adj < -180.0 && !text.ends_with(' ') && !text.is_empty() {
                                    text.push(' ');
                                }
                                advance_ts -= (adj / 1000.0) * gs.font_size.abs() * gs.h_scale;
                            }
                            Object::Real(f) => {
                                let adj = *f;
                                if adj < -180.0 && !text.ends_with(' ') && !text.is_empty() {
                                    text.push(' ');
                                }
                                advance_ts -= (adj / 1000.0) * gs.font_size.abs() * gs.h_scale;
                            }
                            _ => {}
                        }
                    }

                    record_text_run(
                        out,
                        owner,
                        op_index,
                        font,
                        &gs,
                        text_matrix,
                        text,
                        advance_ts,
                    );
                    text_matrix = mat_mul([1.0, 0.0, 0.0, 1.0, advance_ts, 0.0], text_matrix);
                }
            }
            "BI" => {
                out.has_images = true;
            }
            "Do" => {
                if let Some(Ok(name)) = op.operands.first().map(Object::as_name)
                    && let Some(res) = resources
                    && let Some((xobj_id, xobj_stream)) = resolve_xobject(doc, res, name)
                {
                    let subtype = xobj_stream
                        .dict
                        .get(b"Subtype")
                        .ok()
                        .and_then(|o| o.as_name().ok());
                    if subtype == Some(b"Image") {
                        out.has_images = true;
                    } else if subtype == Some(b"Form") && out.visited_forms.insert(xobj_id) {
                        let form_mat = xobj_stream
                            .dict
                            .get(b"Matrix")
                            .ok()
                            .and_then(|o| doc.dereference(o).ok())
                            .and_then(|(_, r)| r.as_array().ok())
                            .and_then(|arr| operands_to_matrix(arr))
                            .unwrap_or(IDENTITY);
                        let combined_ctm = mat_mul(form_mat, gs.ctm);
                        if let Ok(decompressed) = xobj_stream.decompressed_content()
                            && let Ok(sub_content) = Content::decode(&decompressed)
                        {
                            let sub_res = xobj_stream
                                .dict
                                .get(b"Resources")
                                .ok()
                                .and_then(|o| doc.dereference(o).ok())
                                .and_then(|(_, r)| r.as_dict().ok())
                                .cloned()
                                .or_else(|| res.clone().into());
                            let sub_fonts = build_font_cache(doc, sub_res.as_ref());
                            walk_content_stream(
                                doc,
                                &sub_content.operations,
                                TextStreamOwner::FormXObject(xobj_id),
                                sub_res.as_ref(),
                                &sub_fonts,
                                combined_ctm,
                                depth + 1,
                                out,
                            );
                        }
                        out.visited_forms.remove(&xobj_id);
                    }
                }
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_text_run(
    out: &mut ExtractorState,
    owner: TextStreamOwner,
    op_index: usize,
    font: &ParsedFontMeta,
    gs: &GraphicsState,
    text_matrix: [f64; 6],
    text: String,
    advance_ts: f64,
) {
    if text.is_empty() {
        return;
    }
    let rise_tm = mat_mul([1.0, 0.0, 0.0, 1.0, 0.0, gs.rise], text_matrix);
    let eff = mat_mul(rise_tm, gs.ctm);
    let scale_y = (eff[2] * eff[2] + eff[3] * eff[3]).sqrt().max(0.01);
    let eff_font_size = (gs.font_size.abs() * scale_y).max(1.0) as f32;

    let (p0x, p0y) = apply_mat(eff, 0.0, -0.22 * gs.font_size.abs());
    let (p1x, p1y) = apply_mat(eff, advance_ts.max(gs.font_size.abs() * 0.4), 0.90 * gs.font_size.abs());
    let (d0x, d0y) = pdf_to_display(p0x as f32, p0y as f32, out.crop_box, out.rotate);
    let (d1x, d1y) = pdf_to_display(p1x as f32, p1y as f32, out.crop_box, out.rotate);

    let min_x = d0x.min(d1x);
    let min_y = d0y.min(d1y);
    let w = (d0x - d1x).abs().max(4.0);
    let h = (d0y - d1y).abs().max(eff_font_size * 0.9);

    let id = out.next_id;
    out.next_id = out.next_id.saturating_add(1);

    out.raw_runs.push(PdfTextRun {
        id,
        page_uid: out.page_uid,
        ops: vec![TextOpRef {
            stream_owner: owner,
            op_index,
            advance_ts,
        }],
        font_res_name: gs.font_res.clone(),
        raw_base_font: font.raw_base_font.clone(),
        requested_font: RequestedFont::from_pdf_name(&font.raw_base_font),
        text,
        display_bbox: [min_x, min_y, w, h],
        eff_matrix: eff,
        font_size: eff_font_size,
        color_rgb: gs.fill_rgb,
        render_mode: gs.render_mode,
    });
}

fn merge_adjacent_runs(mut runs: Vec<PdfTextRun>) -> Vec<PdfTextRun> {
    let mut merged: Vec<PdfTextRun> = Vec::with_capacity(runs.len());
    for run in runs.drain(..) {
        let can_merge = merged.last().is_some_and(|prev| {
            let same_owner = prev
                .ops
                .last()
                .zip(run.ops.first())
                .is_some_and(|(a, b)| a.stream_owner == b.stream_owner);
            if !same_owner
                || prev.font_res_name != run.font_res_name
                || prev.raw_base_font != run.raw_base_font
                || prev.color_rgb != run.color_rgb
                || prev.render_mode != run.render_mode
                || (prev.font_size - run.font_size).abs() > 0.6
            {
                return false;
            }
            let prev_bottom = prev.display_bbox[1] + prev.display_bbox[3];
            let run_bottom = run.display_bbox[1] + run.display_bbox[3];
            if (prev_bottom - run_bottom).abs() > prev.font_size.max(4.0) * 0.35 {
                return false;
            }
            let prev_right = prev.display_bbox[0] + prev.display_bbox[2];
            let gap = run.display_bbox[0] - prev_right;
            gap >= -prev.font_size * 0.45 && gap <= prev.font_size * 1.4
        });

        if can_merge {
            let prev = merged.last_mut().unwrap();
            let prev_right = prev.display_bbox[0] + prev.display_bbox[2];
            let gap = run.display_bbox[0] - prev_right;
            if gap > prev.font_size * 0.22
                && !prev.text.ends_with(' ')
                && !run.text.starts_with(' ')
            {
                prev.text.push(' ');
            }
            prev.text.push_str(&run.text);
            let min_x = prev.display_bbox[0].min(run.display_bbox[0]);
            let min_y = prev.display_bbox[1].min(run.display_bbox[1]);
            let max_x = prev_right.max(run.display_bbox[0] + run.display_bbox[2]);
            let max_y = (prev.display_bbox[1] + prev.display_bbox[3])
                .max(run.display_bbox[1] + run.display_bbox[3]);
            prev.display_bbox = [min_x, min_y, max_x - min_x, max_y - min_y];
            prev.ops.extend(run.ops);
        } else {
            merged.push(run);
        }
    }
    // Trim pure whitespace-only fragments and normalize trailing/leading spaces visually.
    let mut id = 1u64;
    for r in &mut merged {
        r.id = id;
        id += 1;
    }
    merged
}

// =============================================================================
// Stripping original text ops & embedding TrueType/Unicode replacement text
// =============================================================================

/// Strip the content-stream operators belonging to `edits` (leaving exact cursor advances so
/// untouched sibling text never shifts!). Works on a cloned `working_doc` for Save or Preview.
pub fn strip_text_run_ops(
    doc: &mut Document,
    page_id: ObjectId,
    ops_to_strip: &[TextOpRef],
) -> Result<(), String> {
    if ops_to_strip.is_empty() {
        return Ok(());
    }

    let mut by_owner: HashMap<TextStreamOwner, HashMap<usize, f64>> = HashMap::new();
    for r in ops_to_strip {
        by_owner
            .entry(r.stream_owner)
            .or_default()
            .insert(r.op_index, r.advance_ts);
    }

    for (owner, targets) in by_owner {
        match owner {
            TextStreamOwner::Page => {
                let raw = doc.get_page_content(page_id);
                if raw.is_empty() {
                    continue;
                }
                let Ok(content) = Content::decode(&raw) else {
                    continue;
                };
                let new_ops = rewrite_ops_blanking(&content.operations, &targets);
                let encoded = Content { operations: new_ops }
                    .encode()
                    .map_err(|e| format!("Failed to encode edited page stream: {e}"))?;
                let mut stream = Stream::new(Dictionary::new(), encoded);
                let _ = stream.compress();
                let stream_id = doc.add_object(stream);
                let page_dict = doc
                    .get_object_mut(page_id)
                    .and_then(Object::as_dict_mut)
                    .map_err(|e| format!("Failed to update page Contents: {e}"))?;
                page_dict.set("Contents", Object::Reference(stream_id));
            }
            TextStreamOwner::FormXObject(xobj_id) => {
                let raw = match doc.get_object(xobj_id).and_then(Object::as_stream) {
                    Ok(s) => s.decompressed_content().unwrap_or_default(),
                    Err(_) => continue,
                };
                let Ok(content) = Content::decode(&raw) else {
                    continue;
                };
                let new_ops = rewrite_ops_blanking(&content.operations, &targets);
                let encoded = Content { operations: new_ops }
                    .encode()
                    .map_err(|e| format!("Failed to encode edited Form XObject: {e}"))?;
                if let Ok(stream) = doc.get_object_mut(xobj_id).and_then(Object::as_stream_mut) {
                    stream.dict.remove(b"Filter");
                    stream.dict.remove(b"DecodeParms");
                    stream.set_plain_content(encoded);
                    let _ = stream.compress();
                }
            }
        }
    }

    Ok(())
}

fn has_unstripped_text_on_same_line(
    ops: &[Operation],
    start_idx: usize,
    targets: &HashMap<usize, f64>,
) -> bool {
    for (offset, op) in ops[start_idx..].iter().enumerate() {
        let abs_idx = start_idx + offset;
        match op.operator.as_str() {
            "Td" | "TD" | "T*" | "Tm" | "ET" | "'" | "\"" => return false,
            "Tj" | "TJ" => {
                if !targets.contains_key(&abs_idx) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Strip target text-showing operators while keeping BOTH `Tm` (for any remaining sibling runs
/// on the same line) and `Tlm` (the left margin used by subsequent `Td`, `TD`, `T*`, `'`, and
/// `"` operators in the same `BT...ET` block) mathematically exact.
fn rewrite_ops_blanking(ops: &[Operation], targets: &HashMap<usize, f64>) -> Vec<Operation> {
    let mut out = Vec::with_capacity(ops.len() + targets.len());
    let mut leading = 0.0_f64;
    let mut leading_stack: Vec<f64> = Vec::new();
    // Tracks any horizontal shift we temporarily applied to `Tlm` via `adv 0 Td` to preserve a
    // following sibling `Tj`/`TJ` on the same line; undone on the very next line-moving operator.
    let mut pending_tlm_x = 0.0_f64;

    let emit_compensated_newline = |out: &mut Vec<Operation>, pending_x: &mut f64, lead: f64| {
        if pending_x.abs() > 1e-4 {
            out.push(Operation::new(
                "Td",
                vec![Object::Real(-*pending_x), Object::Real(-lead)],
            ));
            *pending_x = 0.0;
        } else {
            out.push(Operation::new("T*", vec![]));
        }
    };

    for (idx, op) in ops.iter().enumerate() {
        if let Some(&adv) = targets.get(&idx) {
            let need_same_line_advance =
                adv.abs() > 1e-4 && has_unstripped_text_on_same_line(ops, idx + 1, targets);
            match op.operator.as_str() {
                "Tj" | "TJ" => {
                    if need_same_line_advance {
                        out.push(Operation::new(
                            "Td",
                            vec![Object::Real(adv), Object::Real(0.0)],
                        ));
                        pending_tlm_x += adv;
                    }
                }
                "'" => {
                    emit_compensated_newline(&mut out, &mut pending_tlm_x, leading);
                    if need_same_line_advance {
                        out.push(Operation::new(
                            "Td",
                            vec![Object::Real(adv), Object::Real(0.0)],
                        ));
                        pending_tlm_x += adv;
                    }
                }
                "\"" => {
                    if op.operands.len() >= 2 {
                        out.push(Operation::new("Tw", vec![op.operands[0].clone()]));
                        out.push(Operation::new("Tc", vec![op.operands[1].clone()]));
                    }
                    emit_compensated_newline(&mut out, &mut pending_tlm_x, leading);
                    if need_same_line_advance {
                        out.push(Operation::new(
                            "Td",
                            vec![Object::Real(adv), Object::Real(0.0)],
                        ));
                        pending_tlm_x += adv;
                    }
                }
                _ => out.push(op.clone()),
            }
            continue;
        }

        match op.operator.as_str() {
            "q" => {
                leading_stack.push(leading);
                out.push(op.clone());
            }
            "Q" => {
                if let Some(prev) = leading_stack.pop() {
                    leading = prev;
                }
                out.push(op.clone());
            }
            "TL" => {
                if let Some(v) = op.operands.first().and_then(obj_f64) {
                    leading = v;
                }
                out.push(op.clone());
            }
            "BT" | "ET" | "Tm" => {
                pending_tlm_x = 0.0;
                out.push(op.clone());
            }
            "Td" => {
                if pending_tlm_x.abs() > 1e-4
                    && let (Some(tx), Some(ty)) = (
                        op.operands.first().and_then(obj_f64),
                        op.operands.get(1).and_then(obj_f64),
                    )
                {
                    out.push(Operation::new(
                        "Td",
                        vec![Object::Real(tx - pending_tlm_x), Object::Real(ty)],
                    ));
                    pending_tlm_x = 0.0;
                } else {
                    out.push(op.clone());
                }
            }
            "TD" => {
                if let (Some(tx), Some(ty)) = (
                    op.operands.first().and_then(obj_f64),
                    op.operands.get(1).and_then(obj_f64),
                ) {
                    leading = -ty;
                    if pending_tlm_x.abs() > 1e-4 {
                        out.push(Operation::new("TL", vec![Object::Real(-ty)]));
                        out.push(Operation::new(
                            "Td",
                            vec![Object::Real(tx - pending_tlm_x), Object::Real(ty)],
                        ));
                        pending_tlm_x = 0.0;
                    } else {
                        out.push(op.clone());
                    }
                } else {
                    out.push(op.clone());
                }
            }
            "T*" => {
                emit_compensated_newline(&mut out, &mut pending_tlm_x, leading);
            }
            "'" => {
                if pending_tlm_x.abs() > 1e-4 {
                    emit_compensated_newline(&mut out, &mut pending_tlm_x, leading);
                    out.push(Operation::new("Tj", op.operands.clone()));
                } else {
                    out.push(op.clone());
                }
            }
            "\"" => {
                if pending_tlm_x.abs() > 1e-4 && op.operands.len() >= 3 {
                    out.push(Operation::new("Tw", vec![op.operands[0].clone()]));
                    out.push(Operation::new("Tc", vec![op.operands[1].clone()]));
                    emit_compensated_newline(&mut out, &mut pending_tlm_x, leading);
                    out.push(Operation::new("Tj", vec![op.operands[2].clone()]));
                } else {
                    out.push(op.clone());
                }
            }
            _ => out.push(op.clone()),
        }
    }
    out
}

/// Embed all resolved TrueType fonts used by `edits` on `page_id`, strip original ops,
/// and return the PDF overlay operations drawing the replacement text (selectable & searchable!).
#[allow(clippy::too_many_arguments)]
pub fn bake_edited_text_on_page(
    doc: &mut Document,
    page_id: ObjectId,
    page_index: usize,
    page_crop_box: [f32; 4],
    page_rotate: i64,
    edits: &[&EditedTextRun],
    font_obj_cache: &mut HashMap<(PathBuf, u32), ObjectId>,
    register_font_fn: impl Fn(&mut Document, ObjectId, &[u8], ObjectId) -> Result<(), String>,
) -> Result<Vec<Operation>, String> {
    if edits.is_empty() {
        return Ok(Vec::new());
    }

    // 1. Strip original text operators cleanly (preserving sibling advances!).
    let mut to_strip = Vec::new();
    for e in edits {
        to_strip.extend(e.original.ops.iter().cloned());
    }
    strip_text_run_ops(doc, page_id, &to_strip)?;

    // 2. Collect all characters used per (font_path, face_index) so /W and /ToUnicode cover them.
    //    Skip empty replacement runs (deleted PDF text) so we don't embed an unused font.
    let mut chars_by_font: HashMap<(PathBuf, u32), BTreeSet<char>> = HashMap::new();
    for e in edits {
        if e.new_text.is_empty() {
            continue;
        }
        let entry = chars_by_font
            .entry((e.font_path.clone(), e.font_face_index))
            .or_default();
        for ch in e.new_text.chars() {
            entry.insert(ch);
        }
    }

    let mut ops = Vec::new();
    let mut font_res_by_key: HashMap<(PathBuf, u32), Vec<u8>> = HashMap::new();

    for (f_idx, ((path, face_index), used_chars)) in chars_by_font.iter().enumerate() {
        let font_id = if let Some(&cached_id) = font_obj_cache.get(&(path.clone(), *face_index)) {
            cached_id
        } else {
            let id = embed_unicode_truetype_font(doc, path, *face_index, used_chars)?;
            font_obj_cache.insert((path.clone(), *face_index), id);
            id
        };
        let res_name = format!("LipiEditF_{page_index}_{f_idx}_{}", doc.max_id).into_bytes();
        register_font_fn(doc, page_id, &res_name, font_id)?;
        font_res_by_key.insert((path.clone(), *face_index), res_name);
    }

    // 3. Emit replacement text runs at the exact original matrix/position with full formatting.
    for e in edits {
        if e.new_text.is_empty() {
            continue;
        }
        let key = (e.font_path.clone(), e.font_face_index);
        let Some(res_name) = font_res_by_key.get(&key) else {
            continue;
        };
        let Ok(font_bytes) = std::fs::read(&e.font_path) else {
            continue;
        };
        let Ok(face) = Face::parse(&font_bytes, e.font_face_index) else {
            continue;
        };

        let block_w = e
            .box_width
            .map(|w| f64::from(w.max(12.0)))
            .unwrap_or_else(|| f64::from(e.original.display_bbox[2]).max(0.0));
        let wrap_w = e.box_width.map(|w| f64::from(w.max(12.0)));
        let mut style = e.style.clone();
        style.font_size = e.font_size.max(1.0);
        style.color_rgb = e.color_rgb;

        let base_cm = if e.rotation_deg.abs() > 1e-4 {
            let [bx, by, obw, obh] = e.original.display_bbox;
            let bw = e.box_width.unwrap_or(obw).max(12.0);
            let lc = e.new_text.split('\n').count().max(1) as f32;
            let bh = obh.max(lc * style.line_height_pt()).max(style.font_size * 1.25);
            let x = bx + e.offset_pt[0];
            let y = by + e.offset_pt[1];
            rotated_text_base_cm(
                page_crop_box,
                page_rotate,
                [x, y, bw, bh],
                style.font_size,
                e.rotation_deg,
            )
        } else {
            let m = e.original.eff_matrix;
            let sx = (m[0] * m[0] + m[1] * m[1]).sqrt().max(1e-4);
            let sy = (m[2] * m[2] + m[3] * m[3]).sqrt().max(1e-4);
            let ox = f64::from(e.offset_pt[0]);
            let oy = f64::from(e.offset_pt[1]);
            let (dx_pdf, dy_pdf) = match page_rotate.rem_euclid(360) {
                90 => (oy, ox),
                180 => (-ox, oy),
                270 => (-oy, -ox),
                _ => (ox, -oy),
            };
            [
                m[0] / sx,
                m[1] / sx,
                m[2] / sy,
                m[3] / sy,
                m[4] + dx_pdf,
                m[5] + dy_pdf,
            ]
        };

        ops.extend(emit_formatted_ttf_ops(
            &face,
            res_name,
            &e.new_text,
            &style,
            base_cm,
            block_w,
            wrap_w,
        ));
    }

    Ok(ops)
}

/// Compute the PDF `cm` matrix for a text block whose unrotated top-left display box is
/// `rect = [x, y, w, h]`, rotated clockwise around its center by `rotation_deg` in display space.
pub fn rotated_text_base_cm(
    crop_box: [f32; 4],
    page_rotate: i64,
    rect: [f32; 4],
    font_size: f32,
    rotation_deg: f32,
) -> [f64; 6] {
    let [x, y, w, h] = rect;
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let (s, c) = rotation_deg.to_radians().sin_cos();
    let tl_dx = -w * 0.5 * c + h * 0.5 * s;
    let tl_dy = -w * 0.5 * s - h * 0.5 * c;
    // First-line baseline sits `font_size` below top-left along rotated +Y_down = (-s, c).
    let bl_x_disp = cx + tl_dx - s * font_size;
    let bl_y_disp = cy + tl_dy + c * font_size;

    let [x0, y0, x1, y1] = crop_box;
    let (px, py) = match page_rotate.rem_euclid(360) {
        90 => (x0 + bl_y_disp, y0 + bl_x_disp),
        180 => (x1 - bl_x_disp, y0 + bl_y_disp),
        270 => (x1 - bl_y_disp, y1 - bl_x_disp),
        _ => (x0 + bl_x_disp, y1 - bl_y_disp),
    };
    let disp_vec_to_pdf = |vx: f32, vy: f32| -> (f64, f64) {
        let (dx, dy) = match page_rotate.rem_euclid(360) {
            90 => (vy, vx),
            180 => (-vx, vy),
            270 => (-vy, -vx),
            _ => (vx, -vy),
        };
        (f64::from(dx), f64::from(dy))
    };
    let (a, b) = disp_vec_to_pdf(c, s);
    let (cc, d) = disp_vec_to_pdf(s, -c);
    [a, b, cc, d, f64::from(px), f64::from(py)]
}

/// Embed a TrueType font (reusing `font_obj_cache`) and emit formatted PDF operations for an
/// `Add Text` annotation, supporting multiline, highlight, underline, strikethrough, alignment,
/// line spacing, indent, and faux bold/italic when the chosen TTF lacks those variants.
#[allow(clippy::too_many_arguments)]
pub fn bake_formatted_text_note_ops(
    doc: &mut Document,
    page_id: ObjectId,
    page_index: usize,
    note_index: usize,
    text: &str,
    font_path: &PathBuf,
    font_face_index: u32,
    style: &TextFormatStyle,
    base_cm: [f64; 6],
    box_width: f64,
    font_obj_cache: &mut HashMap<(PathBuf, u32), ObjectId>,
    register_font_fn: impl Fn(&mut Document, ObjectId, &[u8], ObjectId) -> Result<(), String>,
) -> Result<Vec<Operation>, String> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let used_chars: BTreeSet<char> = text.chars().collect();
    let key = (font_path.clone(), font_face_index);
    let font_id = if let Some(&cached) = font_obj_cache.get(&key) {
        cached
    } else {
        let id = embed_unicode_truetype_font(doc, font_path, font_face_index, &used_chars)?;
        font_obj_cache.insert(key, id);
        id
    };
    let res_name = format!("LipiNoteF_{page_index}_{note_index}_{}", doc.max_id).into_bytes();
    register_font_fn(doc, page_id, &res_name, font_id)?;

    let bytes = std::fs::read(font_path)
        .map_err(|e| format!("Failed to read font '{}': {e}", font_path.display()))?;
    let face = Face::parse(&bytes, font_face_index)
        .map_err(|_| format!("Failed to parse font '{}'", font_path.display()))?;
    let wrap_w = if box_width > 12.0 {
        Some(box_width)
    } else {
        None
    };
    Ok(emit_formatted_ttf_ops(
        &face, &res_name, text, style, base_cm, box_width, wrap_w,
    ))
}

/// Shared formatted text emitter using a parsed `ttf_parser::Face` inside a local `base_cm` frame
/// whose origin `(0, 0)` is the baseline start of line 0.
fn emit_formatted_ttf_ops(
    face: &Face<'_>,
    res_name: &[u8],
    text: &str,
    style: &TextFormatStyle,
    base_cm: [f64; 6],
    min_block_w: f64,
    wrap_width: Option<f64>,
) -> Vec<Operation> {
    let fs = f64::from(style.font_size.max(1.0));
    let line_h = f64::from(style.line_height_pt());
    let indent = f64::from(style.indent_pt());
    let upem = f64::from(face.units_per_em().max(1));
    let measure_w = |s: &str| -> f32 {
        let mut w_units = 0.0_f64;
        for ch in s.chars() {
            let gid = face.glyph_index(ch).map_or(0u16, |g| g.0);
            let adv = face
                .glyph_hor_advance(ttf_parser::GlyphId(gid))
                .unwrap_or((upem * 0.5) as u16);
            w_units += f64::from(adv);
        }
        ((w_units / upem) * fs) as f32
    };
    let wrap_inner = wrap_width.map(|w| (w - indent).max(fs * 2.0) as f32);
    let lines: Vec<String> = crate::text_format::wrap_text_lines(text, wrap_inner, measure_w);

    let mut line_widths: Vec<f64> = Vec::with_capacity(lines.len());
    let mut line_gids: Vec<Vec<u8>> = Vec::with_capacity(lines.len());
    let mut max_w = 0.0_f64;

    for line in &lines {
        let mut w_units = 0.0_f64;
        let mut gid_bytes = Vec::with_capacity(line.len() * 2);
        for ch in line.chars() {
            let gid = face.glyph_index(ch).map_or(0u16, |g| g.0);
            gid_bytes.extend_from_slice(&gid.to_be_bytes());
            let adv = face
                .glyph_hor_advance(ttf_parser::GlyphId(gid))
                .unwrap_or((upem * 0.5) as u16);
            w_units += f64::from(adv);
        }
        let w_pt = (w_units / upem) * fs;
        max_w = max_w.max(w_pt);
        line_widths.push(w_pt);
        line_gids.push(gid_bytes);
    }

    let block_w = min_block_w.max(max_w);
    let faux_bold = style.bold && !face.is_bold() && face.weight().to_number() < 600;
    let faux_italic = style.italic && !face.is_italic() && !face.is_oblique();
    let shear = if faux_italic { 0.2125 } else { 0.0 };

    let tr = f64::from(style.color_rgb[0]) / 255.0;
    let tg = f64::from(style.color_rgb[1]) / 255.0;
    let tb = f64::from(style.color_rgb[2]) / 255.0;

    let mut ops = Vec::new();
    ops.push(Operation::new("q", vec![]));
    ops.push(Operation::new(
        "cm",
        base_cm.into_iter().map(Object::Real).collect(),
    ));

    // Pass 1: optional highlight background rects behind each non-empty line.
    if let Some(hl) = style.highlight_rgb {
        ops.push(Operation::new("q", vec![]));
        ops.push(Operation::new(
            "rg",
            vec![
                Object::Real(f64::from(hl[0]) / 255.0),
                Object::Real(f64::from(hl[1]) / 255.0),
                Object::Real(f64::from(hl[2]) / 255.0),
            ],
        ));
        for (i, line) in lines.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            let x = indent
                + f64::from(TextFormatStyle::line_x_offset(
                    style.align,
                    line_widths[i] as f32,
                    block_w as f32,
                ));
            let y = -(i as f64) * line_h;
            ops.push(Operation::new(
                "re",
                vec![
                    Object::Real(x - 1.5),
                    Object::Real(y - 0.22 * fs),
                    Object::Real(line_widths[i] + 3.0),
                    Object::Real(fs * 1.15),
                ],
            ));
            ops.push(Operation::new("f", vec![]));
        }
        ops.push(Operation::new("Q", vec![]));
    }

    // Pass 2: draw text lines (with faux-bold / faux-italic when needed).
    ops.push(Operation::new("BT", vec![]));
    ops.push(Operation::new(
        "Tf",
        vec![Object::Name(res_name.to_vec()), Object::Real(fs)],
    ));
    ops.push(Operation::new(
        "rg",
        vec![Object::Real(tr), Object::Real(tg), Object::Real(tb)],
    ));
    if faux_bold {
        ops.push(Operation::new("Tr", vec![Object::Integer(2)]));
        ops.push(Operation::new("w", vec![Object::Real((fs * 0.032).max(0.2))]));
        ops.push(Operation::new(
            "RG",
            vec![Object::Real(tr), Object::Real(tg), Object::Real(tb)],
        ));
    }
    for (i, line) in lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let x = indent
            + f64::from(TextFormatStyle::line_x_offset(
                style.align,
                line_widths[i] as f32,
                block_w as f32,
            ));
        let y = -(i as f64) * line_h;
        ops.push(Operation::new(
            "Tm",
            vec![
                Object::Real(1.0),
                Object::Real(0.0),
                Object::Real(shear),
                Object::Real(1.0),
                Object::Real(x),
                Object::Real(y),
            ],
        ));
        ops.push(Operation::new(
            "Tj",
            vec![Object::String(
                line_gids[i].clone(),
                lopdf::StringFormat::Hexadecimal,
            )],
        ));
    }
    if faux_bold {
        ops.push(Operation::new("Tr", vec![Object::Integer(0)]));
    }
    ops.push(Operation::new("ET", vec![]));

    // Pass 3: optional underline / strikethrough strokes matching line widths and text color.
    if style.underline || style.strikethrough {
        ops.push(Operation::new("q", vec![]));
        ops.push(Operation::new(
            "RG",
            vec![Object::Real(tr), Object::Real(tg), Object::Real(tb)],
        ));
        ops.push(Operation::new("w", vec![Object::Real((fs * 0.062).max(0.5))]));
        for (i, line) in lines.iter().enumerate() {
            if line.is_empty() || line_widths[i] <= 0.1 {
                continue;
            }
            let x = indent
                + f64::from(TextFormatStyle::line_x_offset(
                    style.align,
                    line_widths[i] as f32,
                    block_w as f32,
                ));
            let y = -(i as f64) * line_h;
            if style.underline {
                let uy = y - 0.12 * fs;
                ops.push(Operation::new("m", vec![Object::Real(x), Object::Real(uy)]));
                ops.push(Operation::new(
                    "l",
                    vec![Object::Real(x + line_widths[i]), Object::Real(uy)],
                ));
                ops.push(Operation::new("S", vec![]));
            }
            if style.strikethrough {
                let sy = y + 0.28 * fs;
                ops.push(Operation::new("m", vec![Object::Real(x), Object::Real(sy)]));
                ops.push(Operation::new(
                    "l",
                    vec![Object::Real(x + line_widths[i]), Object::Real(sy)],
                ));
                ops.push(Operation::new("S", vec![]));
            }
        }
        ops.push(Operation::new("Q", vec![]));
    }

    ops.push(Operation::new("Q", vec![]));
    ops
}

fn embed_unicode_truetype_font(
    doc: &mut Document,
    font_path: &PathBuf,
    face_index: u32,
    used_chars: &BTreeSet<char>,
) -> Result<ObjectId, String> {
    let bytes = std::fs::read(font_path)
        .map_err(|e| format!("Failed to read font '{}': {e}", font_path.display()))?;
    let face = Face::parse(&bytes, face_index)
        .map_err(|_| format!("Failed to parse font '{}'", font_path.display()))?;

    let upem = f64::from(face.units_per_em().max(1));
    let scale = 1000.0 / upem;
    let ps_name = face
        .names()
        .into_iter()
        .find(|n| n.name_id == ttf_parser::name_id::POST_SCRIPT_NAME && n.is_unicode())
        .and_then(|n| n.to_string())
        .unwrap_or_else(|| "LipiEmbeddedFont".to_string())
        .replace(' ', "");
    let base_font_name = ps_name.into_bytes();

    let bbox = face.global_bounding_box();
    let ascent = (f64::from(face.ascender()) * scale).round() as i64;
    let descent = (f64::from(face.descender()) * scale).round() as i64;
    let cap_height = face
        .capital_height()
        .map(|h| (f64::from(h) * scale).round() as i64)
        .unwrap_or(ascent);
    let italic_angle = face.italic_angle();
    let flags = 32 | if face.is_italic() { 64 } else { 0 };

    // Embed full TrueType bytes compressed cleanly as /FontFile2.
    let mut font_stream = Stream::new(
        Dictionary::from_iter(vec![("Length1", Object::Integer(bytes.len() as i64))]),
        bytes.clone(),
    );
    let _ = font_stream.compress();
    let font_file_id = doc.add_object(font_stream);

    let mut desc = Dictionary::new();
    desc.set("Type", Object::Name(b"FontDescriptor".to_vec()));
    desc.set("FontName", Object::Name(base_font_name.clone()));
    desc.set("Flags", Object::Integer(flags));
    desc.set(
        "FontBBox",
        Object::Array(vec![
            Object::Integer((f64::from(bbox.x_min) * scale).round() as i64),
            Object::Integer((f64::from(bbox.y_min) * scale).round() as i64),
            Object::Integer((f64::from(bbox.x_max) * scale).round() as i64),
            Object::Integer((f64::from(bbox.y_max) * scale).round() as i64),
        ]),
    );
    desc.set("ItalicAngle", Object::Real(f64::from(italic_angle)));
    desc.set("Ascent", Object::Integer(ascent));
    desc.set("Descent", Object::Integer(descent));
    desc.set("CapHeight", Object::Integer(cap_height));
    desc.set("StemV", Object::Integer(if face.is_bold() { 140 } else { 80 }));
    desc.set("FontFile2", Object::Reference(font_file_id));
    let desc_id = doc.add_object(desc);

    // Map every used Unicode char -> GID -> width + ToUnicode entry.
    let mut gid_widths: BTreeMap<u16, i64> = BTreeMap::new();
    let mut gid_to_char: BTreeMap<u16, char> = BTreeMap::new();
    for &ch in used_chars {
        if let Some(gid) = face.glyph_index(ch) {
            let adv = face
                .glyph_hor_advance(gid)
                .map(|w| (f64::from(w) * scale).round() as i64)
                .unwrap_or(500);
            gid_widths.insert(gid.0, adv);
            gid_to_char.insert(gid.0, ch);
        }
    }

    let mut w_arr = Vec::with_capacity(gid_widths.len() * 2);
    for (&gid, &w) in &gid_widths {
        w_arr.push(Object::Integer(i64::from(gid)));
        w_arr.push(Object::Array(vec![Object::Integer(w)]));
    }

    let mut sys_info = Dictionary::new();
    sys_info.set("Registry", Object::string_literal(b"Adobe".to_vec()));
    sys_info.set("Ordering", Object::string_literal(b"Identity".to_vec()));
    sys_info.set("Supplement", Object::Integer(0));

    let mut cid_font = Dictionary::new();
    cid_font.set("Type", Object::Name(b"Font".to_vec()));
    cid_font.set("Subtype", Object::Name(b"CIDFontType2".to_vec()));
    cid_font.set("BaseFont", Object::Name(base_font_name.clone()));
    cid_font.set("CIDSystemInfo", Object::Dictionary(sys_info));
    cid_font.set("FontDescriptor", Object::Reference(desc_id));
    cid_font.set("DW", Object::Integer(550));
    cid_font.set("W", Object::Array(w_arr));
    cid_font.set("CIDToGIDMap", Object::Name(b"Identity".to_vec()));
    let cid_font_id = doc.add_object(cid_font);

    // Build /ToUnicode CMap so PDF text stays selectable, searchable, and copyable.
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin\n\
         12 dict begin\n\
         begincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n\
         /CMapType 2 def\n\
         1 begincodespacerange\n\
         <0000> <FFFF>\n\
         endcodespacerange\n",
    );
    let pairs: Vec<(u16, char)> = gid_to_char.into_iter().collect();
    for chunk in pairs.chunks(100) {
        cmap.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for &(gid, ch) in chunk {
            let mut utf16 = [0u16; 2];
            let encoded = ch.encode_utf16(&mut utf16);
            let mut hex = String::new();
            for unit in encoded {
                hex.push_str(&format!("{unit:04X}"));
            }
            cmap.push_str(&format!("<{gid:04X}> <{hex}>\n"));
        }
        cmap.push_str("endbfchar\n");
    }
    cmap.push_str(
        "endcmap\n\
         CMapName currentdict /CMap defineresource pop\n\
         end\n\
         end\n",
    );
    let mut cmap_stream = Stream::new(Dictionary::new(), cmap.into_bytes());
    let _ = cmap_stream.compress();
    let cmap_id = doc.add_object(cmap_stream);

    let mut type0 = Dictionary::new();
    type0.set("Type", Object::Name(b"Font".to_vec()));
    type0.set("Subtype", Object::Name(b"Type0".to_vec()));
    type0.set("BaseFont", Object::Name(base_font_name));
    type0.set("Encoding", Object::Name(b"Identity-H".to_vec()));
    type0.set("DescendantFonts", Object::Array(vec![Object::Reference(cid_font_id)]));
    type0.set("ToUnicode", Object::Reference(cmap_id));
    Ok(doc.add_object(type0))
}

// =============================================================================
// Resource / Font / CMap parsing helpers
// =============================================================================

fn page_resources_dict(doc: &Document, page_id: ObjectId) -> Option<Dictionary> {
    let mut current = Some(page_id);
    let mut depth = 0;
    while let Some(id) = current {
        if depth > 32 {
            break;
        }
        depth += 1;
        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(obj) = dict.get(b"Resources")
            && let Ok((_, res)) = doc.dereference(obj)
            && let Ok(res_dict) = res.as_dict()
        {
            return Some(res_dict.clone());
        }
        current = dict
            .get(b"Parent")
            .ok()
            .and_then(|o| o.as_reference().ok());
    }
    None
}

fn resolve_xobject(
    doc: &Document,
    resources: &Dictionary,
    name: &[u8],
) -> Option<(ObjectId, Stream)> {
    let xobj_obj = resources.get(b"XObject").ok()?;
    let (_, xobj_res) = doc.dereference(xobj_obj).ok()?;
    let xobj_dict = xobj_res.as_dict().ok()?;
    let entry = xobj_dict.get(name).ok()?;
    let (id_opt, resolved) = doc.dereference(entry).ok()?;
    let id = id_opt?;
    let stream = resolved.as_stream().ok()?.clone();
    Some((id, stream))
}

fn build_font_cache(
    doc: &Document,
    resources: Option<&Dictionary>,
) -> HashMap<Vec<u8>, ParsedFontMeta> {
    let mut map = HashMap::new();
    let Some(res) = resources else {
        return map;
    };
    let Ok(font_obj) = res.get(b"Font") else {
        return map;
    };
    let Ok((_, font_res)) = doc.dereference(font_obj) else {
        return map;
    };
    let Ok(fonts_dict) = font_res.as_dict() else {
        return map;
    };

    for (name, val) in fonts_dict.iter() {
        let Ok((_, resolved)) = doc.dereference(val) else {
            continue;
        };
        let Ok(f_dict) = resolved.as_dict() else {
            continue;
        };
        map.insert(name.clone(), parse_font_meta(doc, f_dict));
    }
    map
}

fn parse_font_meta(doc: &Document, f_dict: &Dictionary) -> ParsedFontMeta {
    let mut meta = ParsedFontMeta::default();

    if let Ok(bf) = f_dict.get(b"BaseFont").and_then(Object::as_name) {
        meta.raw_base_font = String::from_utf8_lossy(bf).into_owned();
    }
    let subtype = f_dict.get(b"Subtype").ok().and_then(|o| o.as_name().ok());
    meta.is_two_byte = subtype == Some(b"Type0");

    if let Ok(tu_obj) = f_dict.get(b"ToUnicode")
        && let Ok((_, tu_res)) = doc.dereference(tu_obj)
        && let Ok(tu_stream) = tu_res.as_stream()
        && let Ok(bytes) = tu_stream.decompressed_content()
        && let Ok(text) = std::str::from_utf8(&bytes)
    {
        meta.to_unicode = Some(parse_tounicode_cmap(text));
    }

    if meta.is_two_byte {
        if let Ok(desc_obj) = f_dict.get(b"DescendantFonts")
            && let Ok((_, desc_res)) = doc.dereference(desc_obj)
            && let Ok(arr) = desc_res.as_array()
            && let Some(first) = arr.first()
            && let Ok((_, cid_res)) = doc.dereference(first)
            && let Ok(cid_dict) = cid_res.as_dict()
        {
            if let Ok(dw) = cid_dict.get(b"DW").and_then(|o| doc.dereference(o).map(|(_, r)| r))
                && let Some(v) = obj_f64(dw)
            {
                meta.default_width = v;
            }
            if let Ok(w_obj) = cid_dict.get(b"W")
                && let Ok((_, w_res)) = doc.dereference(w_obj)
                && let Ok(w_arr) = w_res.as_array()
            {
                parse_cid_widths(doc, w_arr, &mut meta.cid_widths);
            }
        }
    } else {
        let first_char = f_dict
            .get(b"FirstChar")
            .ok()
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(0)
            .clamp(0, 255) as usize;
        if let Ok(w_obj) = f_dict.get(b"Widths")
            && let Ok((_, w_res)) = doc.dereference(w_obj)
            && let Ok(w_arr) = w_res.as_array()
        {
            for (i, item) in w_arr.iter().enumerate() {
                let code = first_char + i;
                if code > 255 {
                    break;
                }
                if let Some(w) = obj_f64(item) {
                    meta.simple_widths.insert(code as u8, w);
                }
            }
        }
        if let Ok(enc_obj) = f_dict.get(b"Encoding")
            && let Ok((_, enc_res)) = doc.dereference(enc_obj)
        {
            if let Ok(name) = enc_res.as_name() {
                meta.encoding = encoding_from_name(name);
            } else if let Ok(enc_dict) = enc_res.as_dict() {
                let base_name = enc_dict
                    .get(b"BaseEncoding")
                    .ok()
                    .and_then(|o| o.as_name().ok())
                    .unwrap_or(b"WinAnsiEncoding");
                meta.encoding = encoding_from_name(base_name);
            }
        }
    }

    meta
}

fn encoding_from_name(name: &[u8]) -> SimpleEncoding {
    match name {
        b"MacRomanEncoding" => SimpleEncoding::MacRoman,
        _ => SimpleEncoding::WinAnsi,
    }
}

fn decode_macroman_byte(b: u8) -> char {
    match b {
        0xC9 => '…',
        0xD0 => '–',
        0xD1 => '—',
        0xD2 => '“',
        0xD3 => '”',
        0xD4 => '‘',
        0xD5 => '’',
        0xA5 => '•',
        _ => b as char,
    }
}

fn parse_cid_widths(doc: &Document, arr: &[Object], out: &mut HashMap<u16, f64>) {
    let mut i = 0;
    while i + 1 < arr.len() {
        let Ok(c_first) = arr[i].as_i64() else {
            break;
        };
        let Ok((_, second)) = doc.dereference(&arr[i + 1]) else {
            break;
        };
        if let Ok(widths) = second.as_array() {
            for (off, item) in widths.iter().enumerate() {
                if let Some(w) = obj_f64(item) {
                    let cid = c_first + off as i64;
                    if (0..=65535).contains(&cid) {
                        out.insert(cid as u16, w);
                    }
                }
            }
            i += 2;
        } else if i + 2 < arr.len()
            && let Ok(c_last) = second.as_i64()
            && let Some(w) = obj_f64(&arr[i + 2])
        {
            for cid in c_first.max(0)..=c_last.min(65535) {
                out.insert(cid as u16, w);
            }
            i += 3;
        } else {
            i += 1;
        }
    }
}

fn parse_tounicode_cmap(text: &str) -> HashMap<u32, String> {
    let mut map = HashMap::new();
    let mut in_bfchar = false;
    let mut in_bfrange = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.ends_with("beginbfchar") {
            in_bfchar = true;
            in_bfrange = false;
            continue;
        }
        if line == "endbfchar" {
            in_bfchar = false;
            continue;
        }
        if line.ends_with("beginbfrange") {
            in_bfrange = true;
            in_bfchar = false;
            continue;
        }
        if line == "endbfrange" {
            in_bfrange = false;
            continue;
        }

        if in_bfchar {
            let tokens = extract_hex_tokens(line);
            if tokens.len() >= 2
                && let Some(code) = parse_hex_u32(&tokens[0])
                && let Some(s) = decode_utf16be_hex(&tokens[1])
            {
                map.insert(code, s);
            }
        } else if in_bfrange {
            let tokens = extract_hex_tokens(line);
            if line.contains('[') && tokens.len() >= 3 {
                if let Some(start) = parse_hex_u32(&tokens[0]) {
                    for (off, hex) in tokens[2..].iter().enumerate() {
                        if let Some(s) = decode_utf16be_hex(hex) {
                            map.insert(start + off as u32, s);
                        }
                    }
                }
            } else if tokens.len() >= 3
                && let (Some(start), Some(end), Some(dst_start)) = (
                    parse_hex_u32(&tokens[0]),
                    parse_hex_u32(&tokens[1]),
                    parse_hex_u32(&tokens[2]),
                )
            {
                let count = end.saturating_sub(start).min(4096);
                for off in 0..=count {
                    if let Some(ch) = char::from_u32(dst_start + off) {
                        map.insert(start + off, ch.to_string());
                    }
                }
            }
        }
    }

    map
}

fn extract_hex_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(s) = rest.find('<') {
        let after = &rest[s + 1..];
        let Some(e) = after.find('>') else {
            break;
        };
        out.push(after[..e].chars().filter(|c| !c.is_whitespace()).collect());
        rest = &after[e + 1..];
    }
    out
}

fn parse_hex_u32(hex: &str) -> Option<u32> {
    u32::from_str_radix(hex, 16).ok()
}

fn decode_utf16be_hex(hex: &str) -> Option<String> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for i in (0..hex.len()).step_by(2) {
        bytes.push(u8::from_str_radix(&hex[i..i + 2], 16).ok()?);
    }
    if bytes.len() == 1 {
        return Some(char::from(bytes[0]).to_string());
    }
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        units.push(u16::from_be_bytes([pair[0], pair[1]]));
    }
    String::from_utf16(&units).ok()
}

fn decode_winansi_byte(b: u8) -> char {
    match b {
        0x80 => '€',
        0x85 => '…',
        0x91 => '‘',
        0x92 => '’',
        0x93 => '“',
        0x94 => '”',
        0x95 => '•',
        0x96 => '–',
        0x97 => '—',
        0x99 => '™',
        _ => b as char,
    }
}

fn calc_spacing_ts(bytes: &[u8], is_two_byte: bool, gs: &GraphicsState) -> f64 {
    if is_two_byte {
        let glyphs = (bytes.len() / 2) as f64;
        let spaces = bytes
            .chunks_exact(2)
            .filter(|c| c[0] == 0 && c[1] == 0x20)
            .count() as f64;
        glyphs * gs.char_spacing + spaces * gs.word_spacing
    } else {
        let glyphs = bytes.len() as f64;
        let spaces = bytes.iter().filter(|&&b| b == 0x20).count() as f64;
        glyphs * gs.char_spacing + spaces * gs.word_spacing
    }
}

fn obj_f64(obj: &Object) -> Option<f64> {
    match obj {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(f) => Some(*f),
        _ => None,
    }
}

fn operands_to_matrix(ops: &[Object]) -> Option<[f64; 6]> {
    if ops.len() < 6 {
        return None;
    }
    Some([
        obj_f64(&ops[0])?,
        obj_f64(&ops[1])?,
        obj_f64(&ops[2])?,
        obj_f64(&ops[3])?,
        obj_f64(&ops[4])?,
        obj_f64(&ops[5])?,
    ])
}

fn mat_mul(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    [
        m1[0] * m2[0] + m1[1] * m2[2],
        m1[0] * m2[1] + m1[1] * m2[3],
        m1[2] * m2[0] + m1[3] * m2[2],
        m1[2] * m2[1] + m1[3] * m2[3],
        m1[4] * m2[0] + m1[5] * m2[2] + m2[4],
        m1[4] * m2[1] + m1[5] * m2[3] + m2[5],
    ]
}

fn apply_mat(m: [f64; 6], x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn pdf_to_display(px: f32, py: f32, crop_box: [f32; 4], rotate: i64) -> (f32, f32) {
    let [x0, y0, x1, y1] = crop_box;
    match rotate.rem_euclid(360) {
        90 => (py - y0, px - x0),
        180 => (x1 - px, py - y0),
        270 => (y1 - py, x1 - px),
        _ => (px - x0, y1 - py),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_text_pdf(content: &[u8], render_mode_text: bool) -> Document {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut font_dict = Dictionary::new();
        font_dict.set("Type", Object::Name(b"Font".to_vec()));
        font_dict.set("Subtype", Object::Name(b"Type1".to_vec()));
        font_dict.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
        font_dict.set("Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
        let font_id = doc.add_object(font_dict);

        let content_id = doc.add_object(Stream::new(Dictionary::new(), content.to_vec()));
        let mut resources = Dictionary::new();
        resources.set(
            "Font",
            Dictionary::from_iter(vec![("F1", Object::Reference(font_id))]),
        );
        let mut page = Dictionary::new();
        page.set("Type", Object::Name(b"Page".to_vec()));
        page.set("Parent", Object::Reference(pages_id));
        page.set(
            "MediaBox",
            Object::Array(vec![
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(595),
                Object::Integer(842),
            ]),
        );
        page.set("Resources", Object::Dictionary(resources));
        page.set("Contents", Object::Reference(content_id));
        let page_id = doc.add_object(page);

        let mut pages = Dictionary::new();
        pages.set("Type", Object::Name(b"Pages".to_vec()));
        pages.set("Count", Object::Integer(1));
        pages.set("Kids", Object::Array(vec![Object::Reference(page_id)]));
        doc.objects.insert(pages_id, Object::Dictionary(pages));

        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = doc.add_object(catalog);
        doc.trailer.set("Root", Object::Reference(catalog_id));
        let _ = render_mode_text;
        doc
    }

    #[test]
    fn extracts_editable_text_runs_and_detects_ocr_only() {
        let doc = make_text_pdf(
            b"BT /F1 18 Tf 0.1 0.2 0.8 rg 72 700 Td (Hello World) Tj ET",
            false,
        );
        let page_id = *doc.get_pages().values().next().unwrap();
        let kind = extract_page_text_runs(&doc, page_id, 1, [0.0, 0.0, 595.0, 842.0], 0);
        match kind {
            PageTextKind::EditableText(runs) => {
                assert_eq!(runs.len(), 1);
                assert_eq!(runs[0].text, "Hello World");
                assert_eq!(runs[0].raw_base_font, "Helvetica");
                assert!((runs[0].font_size - 18.0).abs() < 0.5);
                assert_eq!(runs[0].color_rgb, [26, 51, 204]);
            }
            other => panic!("expected EditableText, got {other:?}"),
        }

        let ocr_doc = make_text_pdf(b"BT /F1 12 Tf 3 Tr 72 700 Td (Hidden OCR) Tj ET", true);
        let ocr_page_id = *ocr_doc.get_pages().values().next().unwrap();
        let ocr_kind =
            extract_page_text_runs(&ocr_doc, ocr_page_id, 1, [0.0, 0.0, 595.0, 842.0], 0);
        assert!(matches!(ocr_kind, PageTextKind::InvisibleOcrOnly(_)));
    }

    #[test]
    fn detects_image_based_page() {
        let mut doc = make_text_pdf(b"q 200 0 0 200 50 50 cm /Im1 Do Q", false);
        let page_id = *doc.get_pages().values().next().unwrap();
        let img_dict = Dictionary::from_iter(vec![
            ("Type", Object::Name(b"XObject".to_vec())),
            ("Subtype", Object::Name(b"Image".to_vec())),
            ("Width", Object::Integer(1)),
            ("Height", Object::Integer(1)),
            ("ColorSpace", Object::Name(b"DeviceRGB".to_vec())),
            ("BitsPerComponent", Object::Integer(8)),
        ]);
        let img_id = doc.add_object(Stream::new(img_dict, vec![255, 0, 0]));
        doc.add_xobject(page_id, b"Im1", img_id).unwrap();

        let kind = extract_page_text_runs(&doc, page_id, 1, [0.0, 0.0, 595.0, 842.0], 0);
        assert!(matches!(kind, PageTextKind::ImageBased));
    }

    #[test]
    fn strips_edited_run_while_keeping_sibling_text_and_embeds_ttf() {
        let sample = PathBuf::from(r"C:\Windows\Fonts\arial.ttf");
        if !sample.exists() {
            return;
        }
        let mut doc = make_text_pdf(
            b"BT /F1 16 Tf 72 700 Td (First) Tj 120 0 Td (KeepMe) Tj ET",
            false,
        );
        let page_id = *doc.get_pages().values().next().unwrap();
        let PageTextKind::EditableText(runs) =
            extract_page_text_runs(&doc, page_id, 1, [0.0, 0.0, 595.0, 842.0], 0)
        else {
            panic!("expected editable text");
        };
        assert_eq!(runs.len(), 2);

        let edit = EditedTextRun {
            id: 1,
            page_uid: 1,
            original: runs[0].clone(),
            new_text: "Updated".to_string(),
            font_path: sample,
            font_face_index: 0,
            font_display_name: "Arial".to_string(),
            font_size: 16.0,
            color_rgb: [0, 0, 0],
            style: TextFormatStyle::from_basic("Arial", 16.0, [0, 0, 0], false, false),
            box_width: None,
            offset_pt: [0.0, 0.0],
            rotation_deg: 0.0,
        };
        let mut cache = HashMap::new();
        let overlay = bake_edited_text_on_page(
            &mut doc,
            page_id,
            0,
            [0.0, 0.0, 595.0, 842.0],
            0,
            &[&edit],
            &mut cache,
            |d, pid, name, fid| {
                let res = d.get_or_create_resources(pid).unwrap().as_dict_mut().unwrap();
                if !res.has(b"Font") {
                    res.set("Font", Dictionary::new());
                }
                let f = res.get_mut(b"Font").unwrap().as_dict_mut().unwrap();
                f.set(name.to_vec(), Object::Reference(fid));
                Ok(())
            },
        )
        .expect("bake edited text");
        assert!(!overlay.is_empty());

        // Original "First" removed, sibling "KeepMe" untouched!
        let PageTextKind::EditableText(after) =
            extract_page_text_runs(&doc, page_id, 1, [0.0, 0.0, 595.0, 842.0], 0)
        else {
            panic!("expected KeepMe to remain");
        };
        assert!(after.iter().any(|r| r.text.contains("KeepMe")));
        assert!(!after.iter().any(|r| r.text.contains("First")));
    }

    #[test]
    fn tounicode_cmap_decodes_bfchar_and_bfrange() {
        let cmap = r#"
/CIDInit /ProcSet findresource begin
begincmap
2 beginbfchar
<0001> <0048>
<0002> <0069>
endbfchar
1 beginbfrange
<0010> <0012> <0041>
endbfrange
endcmap
"#;
        let parsed = parse_tounicode_cmap(cmap);
        assert_eq!(parsed.get(&1).map(String::as_str), Some("H"));
        assert_eq!(parsed.get(&2).map(String::as_str), Some("i"));
        assert_eq!(parsed.get(&0x10).map(String::as_str), Some("A"));
        assert_eq!(parsed.get(&0x12).map(String::as_str), Some("C"));
    }

    #[test]
    fn rotated_text_base_cm_matches_zero_and_90_cw() {
        let crop = [0.0, 0.0, 595.0, 842.0];
        let cm0 = rotated_text_base_cm(crop, 0, [100.0, 200.0, 120.0, 20.0], 14.0, 0.0);
        assert!((cm0[0] - 1.0).abs() < 1e-5);
        assert!((cm0[1] - 0.0).abs() < 1e-5);
        assert!((cm0[2] - 0.0).abs() < 1e-5);
        assert!((cm0[3] - 1.0).abs() < 1e-5);
        assert!((cm0[4] - 100.0).abs() < 1e-4);
        assert!((cm0[5] - (842.0 - 214.0)).abs() < 1e-4);

        let cm90 = rotated_text_base_cm(crop, 0, [100.0, 200.0, 120.0, 20.0], 14.0, 90.0);
        assert!(cm90[0].abs() < 1e-5);
        assert!((cm90[1] + 1.0).abs() < 1e-5);
        assert!((cm90[2] - 1.0).abs() < 1e-5);
        assert!(cm90[3].abs() < 1e-5);
    }

    #[test]
    fn stripping_line_inside_bt_et_never_shifts_subsequent_lines_or_siblings() {
        // Case 1: Multi-line bill layout using Td / T* relative positioning (WBSEDCL regression).
        let stream = b"BT /F1 10 Tf 12 TL 50 750 Td \
            (Header Line) Tj \
            T* \
            (NORTH 24 PARGANAS,Pin - 700160     Next Reading Date :16.12.2026-20.12.2026) Tj \
            0 -12 Td \
            (ConsumerId : 107145249) Tj \
            T* \
            (Tariff Class : A) Tj \
            ET";
        let mut doc = make_text_pdf(stream, true);
        let page_id = *doc.get_pages().get(&1).unwrap();
        let PageTextKind::EditableText(runs) =
            extract_page_text_runs(&doc, page_id, 1, [0.0, 0.0, 595.0, 842.0], 0)
        else {
            panic!("expected editable runs");
        };
        let pin_run = runs
            .iter()
            .find(|r| r.text.contains("700160"))
            .expect("pin run");
        let consumer_before = runs
            .iter()
            .find(|r| r.text.contains("ConsumerId"))
            .expect("consumer before")
            .display_bbox;
        let tariff_before = runs
            .iter()
            .find(|r| r.text.contains("Tariff"))
            .expect("tariff before")
            .display_bbox;

        strip_text_run_ops(&mut doc, page_id, &pin_run.ops).expect("strip pin run");

        let PageTextKind::EditableText(after) =
            extract_page_text_runs(&doc, page_id, 1, [0.0, 0.0, 595.0, 842.0], 0)
        else {
            panic!("expected remaining lines");
        };
        assert!(!after.iter().any(|r| r.text.contains("700160")));
        let consumer_after = after
            .iter()
            .find(|r| r.text.contains("ConsumerId"))
            .expect("consumer after")
            .display_bbox;
        let tariff_after = after
            .iter()
            .find(|r| r.text.contains("Tariff"))
            .expect("tariff after")
            .display_bbox;
        assert!(
            (consumer_after[0] - consumer_before[0]).abs() < 0.05
                && (consumer_after[1] - consumer_before[1]).abs() < 0.05,
            "ConsumerId shifted: before={consumer_before:?} after={consumer_after:?}"
        );
        assert!(
            (tariff_after[0] - tariff_before[0]).abs() < 0.05
                && (tariff_after[1] - tariff_before[1]).abs() < 0.05,
            "Tariff shifted: before={tariff_before:?} after={tariff_after:?}"
        );

        // Case 2: Stripping the first of two consecutive Tj ops keeps BOTH the sibling X and next line X!
        let stream2 = b"BT /F1 10 Tf 12 TL 50 700 Td (DropMe) Tj (StayRight) Tj 0 -12 Td (NextLeft) Tj ET";
        let mut doc2 = make_text_pdf(stream2, true);
        let page2 = *doc2.get_pages().get(&1).unwrap();
        let PageTextKind::EditableText(runs2) =
            extract_page_text_runs(&doc2, page2, 1, [0.0, 0.0, 595.0, 842.0], 0)
        else {
            panic!("expected runs2");
        };
        // Strip only the FIRST raw op (DropMe) while keeping StayRight and NextLeft intact.
        let first_op = runs2[0].ops[0].clone();
        let next_before = runs2
            .iter()
            .find(|r| r.text.contains("NextLeft"))
            .expect("next before")
            .display_bbox;
        strip_text_run_ops(&mut doc2, page2, &[first_op]).expect("strip DropMe");
        let PageTextKind::EditableText(after2) =
            extract_page_text_runs(&doc2, page2, 1, [0.0, 0.0, 595.0, 842.0], 0)
        else {
            panic!("expected after2");
        };
        assert!(!after2.iter().any(|r| r.text.contains("DropMe")));
        let stay = after2
            .iter()
            .find(|r| r.text.contains("StayRight"))
            .expect("StayRight kept")
            .display_bbox;
        let next_after = after2
            .iter()
            .find(|r| r.text.contains("NextLeft"))
            .expect("NextLeft kept")
            .display_bbox;
        assert!(stay[0] > 55.0, "StayRight should stay shifted past DropMe: {stay:?}");
        assert!(
            (next_after[0] - next_before[0]).abs() < 0.05
                && (next_after[1] - next_before[1]).abs() < 0.05,
            "NextLeft shifted: before={next_before:?} after={next_after:?}"
        );
    }
}
