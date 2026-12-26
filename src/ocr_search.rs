//! Offline PDF text search and scanned-document OCR indexing.
//!
//! - For regular text-based PDFs (and PDFs with invisible OCR layers), builds an instant
//!   in-memory searchable index from `PdfTextRun`s plus live Lipi-added/edited text annotations.
//! - For scanned/image-based PDFs (no extractable text), runs 100% offline OCR via Windows
//!   Native OCR (`Windows.Media.Ocr.OcrEngine`) in a single persistent hidden background worker
//!   process — zero runtime downloads, zero extra crates, and zero installer bloat.
//!   Each recognized word is stored with its exact bounding box mapped to unscaled PDF page
//!   display coordinates so matching words are highlighted accurately on the canvas.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};

use crate::pdf_doc::{Annotation, PdfDoc};
use crate::pdf_text_edit::PageTextKind;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const OCR_TARGET_DPI: f32 = 250.0;
const MAX_OCR_PIXEL_DIM: f32 = 3600.0;

/// Single searchable text run or OCR-recognized word mapped into a page's lowercase search string.
#[derive(Clone, Debug)]
pub struct IndexedSpan {
    /// Inclusive byte start inside `PageSearchData::text_lower`.
    pub byte_start: usize,
    /// Exclusive byte end inside `PageSearchData::text_lower`.
    pub byte_end: usize,
    /// Original-case text preserved for accurate Ctrl+C copying.
    pub raw_text: String,
    /// Bounding box `[x, y, w, h]` in unscaled top-left PDF display points.
    pub rect: [f32; 4],
}

/// Cached searchable text and bounding boxes for a single PDF page.
#[derive(Clone, Debug, Default)]
pub struct PageSearchData {
    pub text_lower: String,
    pub spans: Vec<IndexedSpan>,
    pub from_ocr: bool,
}

impl PageSearchData {
    pub fn is_empty(&self) -> bool {
        self.text_lower.trim().is_empty()
    }

    pub fn push_fragment(&mut self, raw_text: &str, rect: [f32; 4]) {
        let trimmed = raw_text.trim();
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_lowercase();
        if !self.text_lower.is_empty() {
            self.text_lower.push(' ');
        }
        let byte_start = self.text_lower.len();
        self.text_lower.push_str(&lower);
        let byte_end = self.text_lower.len();
        self.spans.push(IndexedSpan {
            byte_start,
            byte_end,
            raw_text: trimmed.to_string(),
            rect,
        });
    }
}

/// A single search hit (which may span multiple words on the same page for multi-word queries).
#[derive(Clone, Debug, PartialEq)]
pub struct SearchMatch {
    pub page_index: usize,
    /// One or more `[x, y, w, h]` highlight rectangles in unscaled top-left PDF display points.
    pub rects: Vec<[f32; 4]>,
}

/// Per-document in-memory cache of extracted / OCR'd page text and bounding boxes.
#[derive(Clone, Debug, Default)]
pub struct DocSearchCache {
    pub pages: HashMap<usize, PageSearchData>,
    pub ocr_completed: bool,
    pub has_ocr_data: bool,
    pub index_generation: u64,
}

impl DocSearchCache {
    pub fn clear(&mut self) {
        self.pages.clear();
        self.ocr_completed = false;
        self.has_ocr_data = false;
        self.index_generation = self.index_generation.wrapping_add(1);
    }

    pub fn insert_page(&mut self, page_index: usize, data: PageSearchData) {
        if data.from_ocr && !data.is_empty() {
            self.has_ocr_data = true;
        }
        self.pages.insert(page_index, data);
        self.index_generation = self.index_generation.wrapping_add(1);
    }

    /// Perform a case-insensitive search across all cached pages in ascending page order.
    pub fn search(&self, query: &str, page_count: usize) -> Vec<SearchMatch> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut results = Vec::new();
        for page_index in 0..page_count {
            let Some(page) = self.pages.get(&page_index) else {
                continue;
            };
            find_matches_in_page(page_index, page, &q, &mut results);
        }
        results
    }
}

/// Character-level cursor boundary inside a `PageSearchData` (`0..=span_char_len`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextCursorPos {
    pub span_idx: usize,
    pub char_idx: usize,
}

fn char_weight_for_selection(ch: char) -> f32 {
    match ch {
        ' ' | 'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' => 0.42,
        'f' | 'j' | 'r' | 't' | '-' | '(' | ')' | '[' | ']' => 0.62,
        'm' | 'w' | 'M' | 'W' => 1.38,
        c if c.is_ascii_uppercase() => 1.12,
        _ => 1.0,
    }
}

fn char_idx_to_byte(text: &str, char_idx: usize) -> usize {
    if char_idx == 0 {
        return 0;
    }
    text.char_indices()
        .nth(char_idx)
        .map_or(text.len(), |(b, _)| b)
}

/// Snap an X coordinate in PDF display points to the nearest character boundary within `span`.
pub fn char_boundary_at_x(span: &IndexedSpan, px: f32) -> usize {
    let [x, _, w, _] = span.rect;
    if w <= 1e-3 || px <= x {
        return 0;
    }
    if px >= x + w {
        return span.raw_text.chars().count();
    }
    let total: f32 = span.raw_text.chars().map(char_weight_for_selection).sum();
    if total <= 1e-4 {
        return 0;
    }
    let target = ((px - x) / w).clamp(0.0, 1.0) * total;
    let mut acc = 0.0_f32;
    for (ci, ch) in span.raw_text.chars().enumerate() {
        let cw = char_weight_for_selection(ch);
        if target < acc + cw * 0.5 {
            return ci;
        }
        acc += cw;
    }
    span.raw_text.chars().count()
}

/// Find the exact character cursor position if `pt` lies inside any span box (tight 1.5 pt pad).
pub fn cursor_pos_at(page: &PageSearchData, pt: [f32; 2]) -> Option<TextCursorPos> {
    let pad = 1.5_f32;
    let span_idx = page.spans.iter().position(|s| {
        let [x, y, w, h] = s.rect;
        pt[0] >= x - pad && pt[0] <= x + w + pad && pt[1] >= y - pad && pt[1] <= y + h + pad
    })?;
    let char_idx = char_boundary_at_x(&page.spans[span_idx], pt[0]);
    Some(TextCursorPos { span_idx, char_idx })
}

/// Find the nearest character cursor position on the page using edge distance (line-sticky).
pub fn nearest_cursor_pos(page: &PageSearchData, pt: [f32; 2]) -> Option<TextCursorPos> {
    if let Some(exact) = cursor_pos_at(page, pt) {
        return Some(exact);
    }
    let span_idx = page
        .spans
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let [x, y, w, h] = s.rect;
            let dx = if pt[0] < x {
                x - pt[0]
            } else if pt[0] > x + w {
                pt[0] - (x + w)
            } else {
                0.0
            };
            let dy = if pt[1] < y {
                y - pt[1]
            } else if pt[1] > y + h {
                pt[1] - (y + h)
            } else {
                0.0
            };
            let score = dy * dy * 4.0 + dx * dx;
            (i, score)
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)?;
    let char_idx = char_boundary_at_x(&page.spans[span_idx], pt[0]);
    Some(TextCursorPos { span_idx, char_idx })
}

/// Extract exact original-case text between two character cursor positions (inserting newlines
/// when crossing visual lines).
pub fn text_selection_string(page: &PageSearchData, a: TextCursorPos, b: TextCursorPos) -> String {
    if page.spans.is_empty() {
        return String::new();
    }
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let last_span = page.spans.len() - 1;
    let s0 = lo.span_idx.min(last_span);
    let s1 = hi.span_idx.min(last_span);

    let mut out = String::new();
    let mut prev_center_y: Option<f32> = None;
    let mut prev_h = 10.0_f32;
    for (idx, span) in page.spans[s0..=s1].iter().enumerate() {
        let abs_idx = s0 + idx;
        let char_len = span.raw_text.chars().count();
        let c_start = if abs_idx == s0 {
            lo.char_idx.min(char_len)
        } else {
            0
        };
        let c_end = if abs_idx == s1 {
            hi.char_idx.min(char_len)
        } else {
            char_len
        };
        if c_end <= c_start {
            continue;
        }
        let b0 = char_idx_to_byte(&span.raw_text, c_start);
        let b1 = char_idx_to_byte(&span.raw_text, c_end);
        let slice = &span.raw_text[b0..b1];
        if slice.is_empty() {
            continue;
        }
        let cy = span.rect[1] + span.rect[3] * 0.5;
        if let Some(py) = prev_center_y {
            let line_jump = (cy - py).abs() > prev_h.max(span.rect[3]) * 0.65;
            out.push(if line_jump { '\n' } else { ' ' });
        }
        out.push_str(slice);
        prev_center_y = Some(cy);
        prev_h = span.rect[3].max(1.0);
    }
    out
}

/// Compute sliced highlight rectangles for the exact selected character range `a..b`.
pub fn text_selection_rects(
    page: &PageSearchData,
    a: TextCursorPos,
    b: TextCursorPos,
) -> Vec<[f32; 4]> {
    if page.spans.is_empty() {
        return Vec::new();
    }
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let last_span = page.spans.len() - 1;
    let s0 = lo.span_idx.min(last_span);
    let s1 = hi.span_idx.min(last_span);

    let mut rects = Vec::new();
    for (idx, span) in page.spans[s0..=s1].iter().enumerate() {
        let abs_idx = s0 + idx;
        let char_len = span.raw_text.chars().count();
        let c_start = if abs_idx == s0 {
            lo.char_idx.min(char_len)
        } else {
            0
        };
        let c_end = if abs_idx == s1 {
            hi.char_idx.min(char_len)
        } else {
            char_len
        };
        if c_end <= c_start {
            continue;
        }
        let b0 = char_idx_to_byte(&span.raw_text, c_start);
        let b1 = char_idx_to_byte(&span.raw_text, c_end);
        rects.push(slice_rect_by_char_weight(span.rect, &span.raw_text, b0, b1));
    }
    rects
}

/// Return the full-page start/end cursor positions for Ctrl+A selection.
pub fn page_full_selection(page: &PageSearchData) -> Option<(TextCursorPos, TextCursorPos)> {
    let last = page.spans.last()?;
    let last_span_idx = page.spans.len() - 1;
    let last_char_idx = last.raw_text.chars().count();
    Some((
        TextCursorPos {
            span_idx: 0,
            char_idx: 0,
        },
        TextCursorPos {
            span_idx: last_span_idx,
            char_idx: last_char_idx,
        },
    ))
}

/// Find every case-insensitive occurrence of `query_lower` inside `page`, slicing bounding boxes
/// accurately for both partial-word matches and multi-word phrase matches.
pub fn find_matches_in_page(
    page_index: usize,
    page: &PageSearchData,
    query_lower: &str,
    out: &mut Vec<SearchMatch>,
) {
    if query_lower.is_empty() || page.text_lower.is_empty() {
        return;
    }
    let hay = &page.text_lower;
    let qlen = query_lower.len();
    let mut search_from = 0usize;

    while search_from < hay.len() {
        let Some(rel) = hay[search_from..].find(query_lower) else {
            break;
        };
        let m_start = search_from + rel;
        let m_end = m_start + qlen;

        let mut rects = Vec::new();
        for span in &page.spans {
            if span.byte_end <= m_start {
                continue;
            }
            if span.byte_start >= m_end {
                break;
            }
            let ov_start = m_start.max(span.byte_start);
            let ov_end = m_end.min(span.byte_end);
            if ov_end > ov_start {
                let slice_text = &hay[span.byte_start..span.byte_end];
                let rel_s = ov_start - span.byte_start;
                let rel_e = ov_end - span.byte_start;
                rects.push(slice_rect_by_char_weight(span.rect, slice_text, rel_s, rel_e));
            }
        }
        if !rects.is_empty() {
            out.push(SearchMatch { page_index, rects });
        }

        // Advance cleanly by one UTF-8 character so overlapping/repeated matches behave naturally.
        let step = hay[m_start..].chars().next().map_or(1, char::len_utf8);
        search_from = m_start + step;
    }
}

/// Proportionally slice a text-run bounding box for a byte range `[rel_start, rel_end)` using
/// lightweight character-width weights so narrow glyphs (`i`, `l`, ` `) and wide glyphs (`M`, `W`)
/// align closely with the rendered PDF text.
fn slice_rect_by_char_weight(
    rect: [f32; 4],
    text: &str,
    rel_start: usize,
    rel_end: usize,
) -> [f32; 4] {
    if rel_start == 0 && rel_end >= text.len() {
        return rect;
    }
    let char_weight = |ch: char| -> f32 {
        match ch {
            ' ' | 'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' => 0.42,
            'f' | 'j' | 'r' | 't' | '-' | '(' | ')' | '[' | ']' => 0.62,
            'm' | 'w' | 'M' | 'W' => 1.38,
            c if c.is_ascii_uppercase() => 1.12,
            _ => 1.0,
        }
    };
    let mut total = 0.0_f32;
    let mut w_start = 0.0_f32;
    let mut w_end = 0.0_f32;
    for (byte_idx, ch) in text.char_indices() {
        let cw = char_weight(ch);
        if byte_idx < rel_start {
            w_start += cw;
        }
        if byte_idx < rel_end {
            w_end += cw;
        }
        total += cw;
    }
    if total <= 1e-4 {
        return rect;
    }
    let f0 = (w_start / total).clamp(0.0, 1.0);
    let f1 = (w_end / total).clamp(f0, 1.0);
    let [x, y, w, h] = rect;
    let sub_x = x + w * f0;
    let sub_w = (w * (f1 - f0)).max(3.0);
    [sub_x, y, sub_w, h]
}

/// Classification result when starting Search on a document.
pub enum TextInspectResult {
    /// At least one page has extractable text (includes exact page index data).
    HasText(HashMap<usize, PageSearchData>),
    /// Zero extractable text across the entire PDF and at least one raster/image-based page.
    ImageBased,
    /// Blank document (no extractable text and no image-based pages).
    Empty,
}

/// Inspect all pages of `doc` for extractable text (including invisible OCR layers and live
/// Lipi-added / Lipi-edited annotations).
pub fn inspect_document_text(doc: &PdfDoc) -> TextInspectResult {
    let page_count = doc.page_count();
    let mut pages = HashMap::new();
    let mut found_any_text = false;
    let mut found_image_based = false;

    for page_idx in 0..page_count {
        let mut page_data = PageSearchData::default();
        let anns = doc.annotations_for_page(page_idx);
        let edited_orig_ids: HashSet<u64> = anns
            .iter()
            .filter_map(|a| match a {
                Annotation::EditedText(e) => Some(e.original.id),
                _ => None,
            })
            .collect();

        match doc.extract_text_runs_for_page(page_idx) {
            PageTextKind::EditableText(runs) | PageTextKind::InvisibleOcrOnly(runs) => {
                for run in runs {
                    if edited_orig_ids.contains(&run.id) {
                        continue;
                    }
                    page_data.push_fragment(&run.text, run.display_bbox);
                }
            }
            PageTextKind::ImageBased => {
                found_image_based = true;
            }
            PageTextKind::Empty => {}
        }

        // Also include live Lipi-added and Lipi-edited text annotations so edits are searchable.
        for ann in &anns {
            match ann {
                Annotation::Text(t) => {
                    let est_w = (t.text.chars().count().max(1) as f32 * t.font_size * 0.56)
                        .max(t.box_width.unwrap_or(0.0))
                        .max(12.0);
                    let est_h = t.style.line_height_pt().max(t.font_size * 1.2);
                    page_data.push_fragment(&t.text, [t.x, t.y, est_w, est_h]);
                }
                Annotation::EditedText(e) => {
                    let [bx, by, bw, bh] = e.original.display_bbox;
                    let est_w = (e.new_text.chars().count().max(1) as f32 * e.font_size * 0.56)
                        .max(e.box_width.unwrap_or(bw))
                        .max(12.0);
                    let est_h = bh.max(e.style.line_height_pt()).max(e.font_size * 1.2);
                    page_data.push_fragment(
                        &e.new_text,
                        [bx + e.offset_pt[0], by + e.offset_pt[1], est_w, est_h],
                    );
                }
                _ => {}
            }
        }

        if !page_data.is_empty() {
            found_any_text = true;
        }
        pages.insert(page_idx, page_data);
    }

    if found_any_text {
        TextInspectResult::HasText(pages)
    } else if found_image_based {
        TextInspectResult::ImageBased
    } else {
        TextInspectResult::Empty
    }
}

/// Overlay live Lipi-added/edited text notes on top of an already-cached OCR page.
pub fn merge_live_annotations_into_search_data(
    base: &PageSearchData,
    anns: &[Annotation],
) -> PageSearchData {
    let mut merged = base.clone();
    for ann in anns {
        match ann {
            Annotation::Text(t) => {
                let est_w = (t.text.chars().count().max(1) as f32 * t.font_size * 0.56)
                    .max(t.box_width.unwrap_or(0.0))
                    .max(12.0);
                let est_h = t.style.line_height_pt().max(t.font_size * 1.2);
                merged.push_fragment(&t.text, [t.x, t.y, est_w, est_h]);
            }
            Annotation::EditedText(e) => {
                let [bx, by, bw, bh] = e.original.display_bbox;
                let est_w = (e.new_text.chars().count().max(1) as f32 * e.font_size * 0.56)
                    .max(e.box_width.unwrap_or(bw))
                    .max(12.0);
                let est_h = bh.max(e.style.line_height_pt()).max(e.font_size * 1.2);
                merged.push_fragment(
                    &e.new_text,
                    [bx + e.offset_pt[0], by + e.offset_pt[1], est_w, est_h],
                );
            }
            _ => {}
        }
    }
    merged
}

pub enum OcrJobEvent {
    /// 1-indexed page currently being processed by the offline OCR engine.
    Progress {
        current_page: usize,
        total_pages: usize,
    },
    PageIndexed {
        page_index: usize,
        data: PageSearchData,
    },
    Finished {
        total_words: usize,
    },
    Cancelled,
    Error(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OcrCompletionAction {
    OpenSearch,
    EnableEditText,
    EnableSelectView,
}

pub struct OcrModalState {
    pub current_page: usize,
    pub total_pages: usize,
    pub rx: mpsc::Receiver<OcrJobEvent>,
    pub cancel: Arc<AtomicBool>,
    pub error: Option<String>,
    pub on_complete: OcrCompletionAction,
}

pub struct SearchBarState {
    pub open: bool,
    pub query: String,
    pub last_query: String,
    pub last_index_generation: u64,
    pub matches: Vec<SearchMatch>,
    pub current_match: Option<usize>,
    pub focus_requested: bool,
}

impl Default for SearchBarState {
    fn default() -> Self {
        Self {
            open: false,
            query: String::new(),
            last_query: String::new(),
            last_index_generation: u64::MAX,
            matches: Vec::new(),
            current_match: None,
            focus_requested: false,
        }
    }
}

impl SearchBarState {
    pub fn reset(&mut self) {
        self.open = false;
        self.query.clear();
        self.last_query.clear();
        self.last_index_generation = u64::MAX;
        self.matches.clear();
        self.current_match = None;
        self.focus_requested = false;
    }
}

/// Spawn a background worker thread that renders each page at ~250 DPI via `hayro`, runs offline
/// Windows Native OCR (`Windows.Media.Ocr`), maps word pixel boxes back to PDF page coordinates,
/// and supports immediate cancellation through `cancel`.
pub fn spawn_ocr_index_job(
    ctx: egui::Context,
    pdf_bytes: Arc<Vec<u8>>,
    password: Option<String>,
    total_pages: usize,
    cancel: Arc<AtomicBool>,
) -> mpsc::Receiver<OcrJobEvent> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let res = run_ocr_loop(&ctx, pdf_bytes, password.as_deref(), total_pages, &cancel, &tx);
        match res {
            Ok(Some(total_words)) => {
                let _ = tx.send(OcrJobEvent::Finished { total_words });
            }
            Ok(None) => {
                let _ = tx.send(OcrJobEvent::Cancelled);
            }
            Err(err) => {
                let _ = tx.send(OcrJobEvent::Error(err));
            }
        }
        ctx.request_repaint();
    });
    rx
}

fn run_ocr_loop(
    ctx: &egui::Context,
    pdf_bytes: Arc<Vec<u8>>,
    password: Option<&str>,
    expected_pages: usize,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<OcrJobEvent>,
) -> Result<Option<usize>, String> {
    let pdf = Pdf::new_with_password(pdf_bytes, password.unwrap_or(""))
        .map_err(|e| format!("Failed to open PDF for OCR: {e}"))?;
    let total_pages = pdf.pages().len().max(expected_pages).min(pdf.pages().len());
    if total_pages == 0 {
        return Ok(Some(0));
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let temp_dir = std::env::temp_dir()
        .join("lipi_pdf_ocr")
        .join(format!("{}_{stamp}", std::process::id()));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Failed to create temp OCR folder: {e}"))?;

    let _cleanup = TempDirGuard(temp_dir.clone());
    let mut worker = WinRtOcrWorker::spawn(&temp_dir)?;
    let interp_settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let mut total_words = 0usize;

    for page_idx in 0..total_pages {
        if cancel.load(Ordering::Relaxed) {
            worker.kill();
            return Ok(None);
        }
        let _ = tx.send(OcrJobEvent::Progress {
            current_page: page_idx + 1,
            total_pages,
        });
        ctx.request_repaint();

        let page = pdf
            .pages()
            .get(page_idx)
            .ok_or_else(|| format!("Page {} missing during OCR", page_idx + 1))?;
        let (base_w, base_h) = page.render_dimensions();
        let page_w_pt = base_w.max(1.0);
        let page_h_pt = base_h.max(1.0);

        let mut scale = (OCR_TARGET_DPI / 72.0).max(1.0);
        let max_dim = (page_w_pt * scale).max(page_h_pt * scale);
        if max_dim > MAX_OCR_PIXEL_DIM {
            scale *= MAX_OCR_PIXEL_DIM / max_dim;
        }
        let pixmap_settings = PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        };
        let cache = RenderCache::new();
        let pixmap = render(
            page,
            &cache,
            &interp_settings,
            &render_settings,
            &pixmap_settings,
        );
        let img_w = pixmap.width().max(1) as u32;
        let img_h = pixmap.height().max(1) as u32;
        let rgba = pixmap.data_as_u8_slice();

        if cancel.load(Ordering::Relaxed) {
            worker.kill();
            return Ok(None);
        }

        let bmp_path = temp_dir.join(format!("page_{page_idx}.bmp"));
        write_rgba_to_bmp32(&bmp_path, rgba, img_w, img_h)?;

        // Monitor cancellation tightly while OCR runs on this page.
        let words = worker.recognize_image(&bmp_path, cancel)?;
        let _ = std::fs::remove_file(&bmp_path);

        if cancel.load(Ordering::Relaxed) {
            worker.kill();
            return Ok(None);
        }

        let sx = page_w_pt / img_w as f32;
        let sy = page_h_pt / img_h as f32;
        let mut page_data = PageSearchData {
            from_ocr: true,
            ..Default::default()
        };
        for w in words {
            total_words += 1;
            page_data.push_fragment(
                &w.text,
                map_pixel_box_to_pdf_pt(w.x, w.y, w.w, w.h, sx, sy),
            );
        }

        let _ = tx.send(OcrJobEvent::PageIndexed {
            page_index: page_idx,
            data: page_data,
        });
        ctx.request_repaint();
    }

    worker.shutdown();
    Ok(Some(total_words))
}

/// Map an OCR pixel bounding box `(px, py, pw, ph)` into unscaled top-left PDF page points.
pub fn map_pixel_box_to_pdf_pt(px: f32, py: f32, pw: f32, ph: f32, scale_x: f32, scale_y: f32) -> [f32; 4] {
    [
        (px * scale_x).max(0.0),
        (py * scale_y).max(0.0),
        (pw * scale_x).max(1.0),
        (ph * scale_y).max(1.0),
    ]
}

/// Write an RGBA8 pixel buffer as a standard uncompressed 32-bit BGRA bottom-up BMP file
/// (extremely fast — ~1–2 ms per page, no PNG encoder overhead, natively read by WinRT).
pub fn write_rgba_to_bmp32(path: &Path, rgba: &[u8], width: u32, height: u32) -> Result<(), String> {
    let w = width as usize;
    let h = height as usize;
    if rgba.len() < w * h * 4 || w == 0 || h == 0 {
        return Err("Invalid pixel buffer for OCR BMP export".to_string());
    }
    let pixel_bytes = (w * h * 4) as u32;
    let file_size = 54u32.saturating_add(pixel_bytes);
    let mut buf = Vec::with_capacity(file_size as usize);

    // BITMAPFILEHEADER (14 bytes)
    buf.extend_from_slice(b"BM");
    buf.extend_from_slice(&file_size.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // reserved1
    buf.extend_from_slice(&0u16.to_le_bytes()); // reserved2
    buf.extend_from_slice(&54u32.to_le_bytes()); // pixel offset

    // BITMAPINFOHEADER (40 bytes)
    buf.extend_from_slice(&40u32.to_le_bytes());
    buf.extend_from_slice(&(width as i32).to_le_bytes());
    buf.extend_from_slice(&(height as i32).to_le_bytes()); // bottom-up
    buf.extend_from_slice(&1u16.to_le_bytes()); // planes
    buf.extend_from_slice(&32u16.to_le_bytes()); // bit count
    buf.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB (uncompressed)
    buf.extend_from_slice(&pixel_bytes.to_le_bytes());
    buf.extend_from_slice(&9842u32.to_le_bytes()); // ~250 DPI X px/m
    buf.extend_from_slice(&9842u32.to_le_bytes()); // ~250 DPI Y px/m
    buf.extend_from_slice(&0u32.to_le_bytes()); // colors used
    buf.extend_from_slice(&0u32.to_le_bytes()); // important colors

    // Bottom-up BGRA rows (composite against white if alpha < 255).
    for y in (0..h).rev() {
        let row_start = y * w * 4;
        let row = &rgba[row_start..row_start + w * 4];
        for px in row.chunks_exact(4) {
            let a = px[3];
            if a == 255 {
                buf.extend_from_slice(&[px[2], px[1], px[0], 255]);
            } else {
                let af = f32::from(a) / 255.0;
                let r = (f32::from(px[0]) + 255.0 * (1.0 - af)).round().clamp(0.0, 255.0) as u8;
                let g = (f32::from(px[1]) + 255.0 * (1.0 - af)).round().clamp(0.0, 255.0) as u8;
                let b = (f32::from(px[2]) + 255.0 * (1.0 - af)).round().clamp(0.0, 255.0) as u8;
                buf.extend_from_slice(&[b, g, r, 255]);
            }
        }
    }

    std::fs::write(path, &buf).map_err(|e| format!("Failed to write temp OCR BMP: {e}"))
}

struct OcrWord {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    text: String,
}

/// Parse a single `<x>\t<y>\t<w>\t<h>\t<word>` TSV line emitted by the WinRT OCR worker.
pub fn parse_ocr_word_line(line: &str) -> Option<(f32, f32, f32, f32, String)> {
    let mut parts = line.splitn(5, '\t');
    let x = parts.next()?.trim().parse::<f32>().ok()?;
    let y = parts.next()?.trim().parse::<f32>().ok()?;
    let w = parts.next()?.trim().parse::<f32>().ok()?;
    let h = parts.next()?.trim().parse::<f32>().ok()?;
    let text = parts.next()?.trim().to_string();
    if text.is_empty() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some((x, y, w, h, text))
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct WinRtOcrWorker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl WinRtOcrWorker {
    #[cfg(target_os = "windows")]
    fn spawn(temp_dir: &Path) -> Result<Self, String> {
        use std::os::windows::process::CommandExt;

        let script = r#"
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Runtime.WindowsRuntime
$asTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
})[0]
function Await($op, $type) {
    $m = $asTaskGeneric.MakeGenericMethod($type)
    $task = $m.Invoke($null, @($op))
    $task.Wait(-1) | Out-Null
    $task.Result
}
[void][Windows.Storage.StorageFile, Windows.Storage, ContentType=WindowsRuntime]
[void][Windows.Graphics.Imaging.BitmapDecoder, Windows.Graphics, ContentType=WindowsRuntime]
[void][Windows.Graphics.Imaging.SoftwareBitmap, Windows.Graphics, ContentType=WindowsRuntime]
[void][Windows.Media.Ocr.OcrEngine, Windows.Foundation, ContentType=WindowsRuntime]
[void][Windows.Media.Ocr.OcrResult, Windows.Foundation, ContentType=WindowsRuntime]
[void][Windows.Globalization.Language, Windows.Globalization, ContentType=WindowsRuntime]

$engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromUserProfileLanguages()
if (-not $engine) {
    $avail = [Windows.Media.Ocr.OcrEngine]::AvailableRecognizerLanguages
    if ($avail -and $avail.Count -gt 0) {
        $engine = [Windows.Media.Ocr.OcrEngine]::TryCreateFromLanguage($avail[0])
    }
}
if (-not $engine) {
    [Console]::Out.WriteLine("ERR`tNo Windows OCR language pack installed on this PC.")
    [Console]::Out.Flush()
    exit 1
}
[Console]::Out.WriteLine("READY`t" + $engine.RecognizerLanguage.LanguageTag)
[Console]::Out.Flush()

while ($true) {
    $line = [Console]::In.ReadLine()
    if ($null -eq $line -or $line -eq 'QUIT') { break }
    if ($line.Trim().Length -eq 0) { continue }
    try {
        $file = Await ([Windows.Storage.StorageFile]::GetFileFromPathAsync($line)) ([Windows.Storage.StorageFile])
        $stream = Await ($file.OpenAsync([Windows.Storage.FileAccessMode]::Read)) ([Windows.Storage.Streams.IRandomAccessStream])
        try {
            $decoder = Await ([Windows.Graphics.Imaging.BitmapDecoder]::CreateAsync($stream)) ([Windows.Graphics.Imaging.BitmapDecoder])
            $sb = Await ($decoder.GetSoftwareBitmapAsync()) ([Windows.Graphics.Imaging.SoftwareBitmap])
            try {
                $ocr = Await ($engine.RecognizeAsync($sb)) ([Windows.Media.Ocr.OcrResult])
                $rows = New-Object System.Collections.Generic.List[string]
                foreach ($ol in $ocr.Lines) {
                    foreach ($w in $ol.Words) {
                        $txt = $w.Text.Replace("`t", " ").Replace("`r", "").Replace("`n", "")
                        if ($txt.Length -gt 0) {
                            $br = $w.BoundingRect
                            $rows.Add(([string]::Format([System.Globalization.CultureInfo]::InvariantCulture, "{0:0.##}`t{1:0.##}`t{2:0.##}`t{3:0.##}`t{4}", $br.X, $br.Y, $br.Width, $br.Height, $txt)))
                        }
                    }
                }
                [Console]::Out.WriteLine("OK`t" + $rows.Count)
                foreach ($r in $rows) { [Console]::Out.WriteLine($r) }
                [Console]::Out.Flush()
            } finally {
                $sb.Dispose()
            }
        } finally {
            $stream.Dispose()
        }
    } catch {
        $msg = $_.Exception.Message.Replace("`r", " ").Replace("`n", " ")
        [Console]::Out.WriteLine("ERR`t" + $msg)
        [Console]::Out.Flush()
    }
}
"#;
        let script_path = temp_dir.join("lipi_ocr_worker.ps1");
        std::fs::write(&script_path, script)
            .map_err(|e| format!("Failed to write OCR worker script: {e}"))?;

        let ps_exe = if Path::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe").is_file() {
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        } else {
            "powershell.exe"
        };

        let mut child = Command::new(ps_exe)
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &script_path.to_string_lossy(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Failed to start Windows OCR engine: {e}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to attach stdin to OCR worker".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to attach stdout to OCR worker".to_string())?;
        let mut reader = BufReader::new(stdout);

        let mut ready = String::new();
        reader
            .read_line(&mut ready)
            .map_err(|e| format!("OCR worker failed to initialize: {e}"))?;
        let trimmed = ready.trim();
        if let Some(err) = trimmed.strip_prefix("ERR\t") {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err.to_string());
        }
        if !trimmed.starts_with("READY") {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Unexpected response starting Windows OCR engine.".to_string());
        }

        Ok(Self {
            child,
            stdin,
            stdout: reader,
        })
    }

    #[cfg(not(target_os = "windows"))]
    fn spawn(_temp_dir: &Path) -> Result<Self, String> {
        Err("Offline Windows Native OCR is only available on Windows.".to_string())
    }

    fn recognize_image(&mut self, path: &Path, cancel: &AtomicBool) -> Result<Vec<OcrWord>, String> {
        if cancel.load(Ordering::Relaxed) {
            return Ok(Vec::new());
        }
        writeln!(self.stdin, "{}", path.to_string_lossy())
            .map_err(|e| format!("Failed to send page to OCR engine: {e}"))?;
        self.stdin
            .flush()
            .map_err(|e| format!("Failed to flush OCR request: {e}"))?;

        let mut header = String::new();
        self.stdout
            .read_line(&mut header)
            .map_err(|e| format!("Failed to read OCR response: {e}"))?;
        let trimmed = header.trim();
        if trimmed.is_empty() {
            return if cancel.load(Ordering::Relaxed) {
                Ok(Vec::new())
            } else {
                Err("Windows OCR worker exited unexpectedly.".to_string())
            };
        }
        if let Some(err) = trimmed.strip_prefix("ERR\t") {
            return Err(format!("OCR failed on page: {err}"));
        }
        let count: usize = trimmed
            .strip_prefix("OK\t")
            .and_then(|c| c.parse().ok())
            .ok_or_else(|| format!("Unexpected OCR header: {trimmed}"))?;

        let mut words = Vec::with_capacity(count);
        for _ in 0..count {
            let mut row = String::new();
            self.stdout
                .read_line(&mut row)
                .map_err(|e| format!("Failed to read OCR word line: {e}"))?;
            if let Some((x, y, w, h, text)) = parse_ocr_word_line(&row) {
                words.push(OcrWord { x, y, w, h, text });
            }
        }
        Ok(words)
    }

    fn shutdown(&mut self) {
        let _ = writeln!(self.stdin, "QUIT");
        let _ = self.stdin.flush();
        let _ = self.child.wait();
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for WinRtOcrWorker {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_ocr_pixel_boxes_to_pdf_points_accurately() {
        // 250 DPI -> 72 / 250 = 0.288 pt per px
        let scale = 72.0 / 250.0;
        let r = map_pixel_box_to_pdf_pt(250.0, 500.0, 125.0, 50.0, scale, scale);
        assert!((r[0] - 72.0).abs() < 1e-3);
        assert!((r[1] - 144.0).abs() < 1e-3);
        assert!((r[2] - 36.0).abs() < 1e-3);
        assert!((r[3] - 14.4).abs() < 1e-3);
    }

    #[test]
    fn parses_ocr_tsv_word_lines() {
        let parsed = parse_ocr_word_line("17.5\t26\t41.25\t27\tLipi\n").unwrap();
        assert!((parsed.0 - 17.5).abs() < 1e-4);
        assert!((parsed.1 - 26.0).abs() < 1e-4);
        assert!((parsed.2 - 41.25).abs() < 1e-4);
        assert!((parsed.3 - 27.0).abs() < 1e-4);
        assert_eq!(parsed.4, "Lipi");
        assert!(parse_ocr_word_line("bad\tline").is_none());
        assert!(parse_ocr_word_line("10\t20\t0\t15\tEmpty").is_none());
    }

    #[test]
    fn case_insensitive_search_handles_partial_and_multiword_matches() {
        let mut p0 = PageSearchData {
            from_ocr: true,
            ..Default::default()
        };
        p0.push_fragment("Hello", [10.0, 20.0, 40.0, 12.0]);
        p0.push_fragment("World", [56.0, 20.0, 42.0, 12.0]);
        p0.push_fragment("Hello", [10.0, 50.0, 40.0, 12.0]);

        let mut cache = DocSearchCache::default();
        cache.insert_page(0, p0);

        let single = cache.search("hello", 1);
        assert_eq!(single.len(), 2);
        assert_eq!(single[0].rects, vec![[10.0, 20.0, 40.0, 12.0]]);
        assert_eq!(single[1].rects, vec![[10.0, 50.0, 40.0, 12.0]]);

        let phrase = cache.search("hello world", 1);
        assert_eq!(phrase.len(), 1);
        assert_eq!(phrase[0].rects.len(), 2);
        assert_eq!(phrase[0].rects[0], [10.0, 20.0, 40.0, 12.0]);
        assert_eq!(phrase[0].rects[1], [56.0, 20.0, 42.0, 12.0]);

        // Partial match inside "World" slices the bounding rect horizontally.
        let partial = cache.search("orl", 1);
        assert_eq!(partial.len(), 1);
        assert!(partial[0].rects[0][0] > 56.0);
        assert!(partial[0].rects[0][2] < 42.0);
    }

    #[test]
    fn write_rgba_to_bmp32_writes_valid_header_and_size() {
        let tmp = std::env::temp_dir().join("lipi_ocr_bmp_unit_test.bmp");
        let rgba = vec![255u8; 4 * 2 * 4];
        write_rgba_to_bmp32(&tmp, &rgba, 4, 2).expect("write bmp");
        let bytes = std::fs::read(&tmp).expect("read bmp");
        assert_eq!(&bytes[0..2], b"BM");
        assert_eq!(bytes.len(), 54 + 4 * 2 * 4);
        let _ = std::fs::remove_file(&tmp);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn winrt_ocr_worker_recognizes_rendered_text_image() {
        use std::process::Command;
        let temp_dir = std::env::temp_dir().join(format!("lipi_ocr_selftest_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let _guard = TempDirGuard(temp_dir.clone());

        let bmp_path = temp_dir.join("sample.bmp");
        let ps = format!(
            "Add-Type -AssemblyName System.Drawing; \
             $b = New-Object System.Drawing.Bitmap(360, 80); \
             $g = [System.Drawing.Graphics]::FromImage($b); \
             $g.Clear([System.Drawing.Color]::White); \
             $f = New-Object System.Drawing.Font('Arial', 24); \
             $g.DrawString('Lipi Search 2026', $f, [System.Drawing.Brushes]::Black, 10, 18); \
             $g.Dispose(); \
             $b.Save('{}', [System.Drawing.Imaging.ImageFormat]::Bmp); \
             $b.Dispose()",
            bmp_path.to_string_lossy().replace('\'', "''")
        );
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", &ps])
            .status()
            .expect("create sample bmp");
        assert!(status.success());

        let mut worker = WinRtOcrWorker::spawn(&temp_dir).expect("spawn winrt ocr worker");
        let cancel = AtomicBool::new(false);
        let words = worker
            .recognize_image(&bmp_path, &cancel)
            .expect("recognize sample bmp");
        worker.shutdown();

        let joined: String = words
            .iter()
            .map(|w| w.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        assert!(joined.contains("lipi"), "expected 'lipi' in OCR output: {joined}");
        assert!(joined.contains("search"), "expected 'search' in OCR output: {joined}");
    }

    #[test]
    fn ocr_selection_preserves_case_and_line_breaks() {
        let mut p = PageSearchData {
            from_ocr: true,
            ..Default::default()
        };
        p.push_fragment("Lipi", [10.0, 10.0, 30.0, 12.0]);
        p.push_fragment("PDF", [45.0, 10.0, 28.0, 12.0]);
        p.push_fragment("Editor", [10.0, 32.0, 42.0, 12.0]);

        assert_eq!(cursor_pos_at(&p, [20.0, 15.0]).map(|c| c.span_idx), Some(0));
        assert_eq!(nearest_cursor_pos(&p, [42.0, 15.0]).map(|c| c.span_idx), Some(0));
        assert_eq!(nearest_cursor_pos(&p, [43.5, 15.0]).map(|c| c.span_idx), Some(1));
        assert_eq!(
            text_selection_string(
                &p,
                TextCursorPos { span_idx: 0, char_idx: 0 },
                TextCursorPos { span_idx: 2, char_idx: 6 }
            ),
            "Lipi PDF\nEditor"
        );
        assert_eq!(
            text_selection_string(
                &p,
                TextCursorPos { span_idx: 2, char_idx: 6 },
                TextCursorPos { span_idx: 1, char_idx: 0 }
            ),
            "PDF\nEditor"
        );
        assert_eq!(
            text_selection_rects(
                &p,
                TextCursorPos { span_idx: 0, char_idx: 0 },
                TextCursorPos { span_idx: 1, char_idx: 3 }
            )
            .len(),
            2
        );
    }

    #[test]
    fn char_level_text_selection_slices_vector_and_ocr_spans() {
        let mut p = PageSearchData::default();
        // Vector-style full-line run
        p.push_fragment("Hello World Today", [10.0, 20.0, 170.0, 14.0]);
        p.push_fragment("Next Line", [10.0, 44.0, 80.0, 14.0]);

        let a = TextCursorPos {
            span_idx: 0,
            char_idx: 6,
        };
        let b = TextCursorPos {
            span_idx: 0,
            char_idx: 11,
        };
        assert_eq!(text_selection_string(&p, a, b), "World");
        let mid_rects = text_selection_rects(&p, a, b);
        assert_eq!(mid_rects.len(), 1);
        assert!(mid_rects[0][0] > 10.0 && mid_rects[0][2] < 170.0);

        // Cross-line selection preserves newline and original capitalization
        let cross_end = TextCursorPos {
            span_idx: 1,
            char_idx: 4,
        };
        assert_eq!(
            text_selection_string(&p, a, cross_end),
            "World Today\nNext"
        );
        assert_eq!(text_selection_rects(&p, a, cross_end).len(), 2);

        // Full-page selection covers every character
        let (fs, fe) = page_full_selection(&p).unwrap();
        assert_eq!(
            text_selection_string(&p, fs, fe),
            "Hello World Today\nNext Line"
        );
        // Drag snapping past end of line clamps cleanly
        assert_eq!(char_boundary_at_x(&p.spans[0], 500.0), 17);
        assert_eq!(char_boundary_at_x(&p.spans[0], 0.0), 0);
    }
}
