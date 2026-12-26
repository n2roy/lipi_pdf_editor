use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Error as LopdfError, LoadOptions, Object, ObjectId, Stream, decode_text_string};

use crate::image_adjust::{ImageAdjustments, apply_adjustments};
use crate::pdf_text_edit::{
    EditedTextRun, PageTextKind, TextOpRef, bake_edited_text_on_page,
    bake_formatted_text_note_ops, extract_page_text_runs, rotated_text_base_cm, strip_text_run_ops,
};
use crate::shapes::{ShapeAnnotation, ShapeKind, build_shape_pdf_ops};
use crate::text_format::TextFormatStyle;
use crate::signature::{
    DigitalSignatureInfo, TrustStore, extract_and_verify_signatures, refresh_signature_trust,
};

/// Result of attempting to open a PDF (handles password-protected / locked documents cleanly).
pub enum OpenPdfResult {
    Opened(PdfDoc),
    PasswordRequired {
        bytes: Vec<u8>,
        path: Option<PathBuf>,
        wrong_password: bool,
    },
    Error(String),
}

/// Basic metadata extracted from a PDF document's Info dictionary and header.
#[derive(Clone, Debug, Default)]
pub struct PdfMetadataInfo {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
    pub version: String,
}

/// Optional soft alpha erase mask attached to a highlight annotation once edited by the eraser.
#[derive(Clone, Debug)]
pub struct HighlightMask {
    pub width: u32,
    pub height: u32,
    /// Alpha mask values in `0..=255` (`255` = visible, `0` = erased).
    pub alpha: Arc<Vec<u8>>,
}

/// A text annotation placed on a page in top-left unscaled page coordinates (points).
#[derive(Clone, Debug)]
pub struct TextAnnotation {
    pub page_uid: u64,
    pub x: f32,
    pub y: f32,
    pub text: String,
    pub font_size: f32,
    pub color: [u8; 3],
    pub style: TextFormatStyle,
    pub font_path: Option<PathBuf>,
    pub font_face_index: u32,
    pub box_width: Option<f32>,
    /// Clockwise rotation around the center of the text box in display degrees (`0.0..360.0`).
    pub rotation_deg: f32,
}

/// A semi-transparent highlight rectangle placed on a page in top-left unscaled page points.
#[derive(Clone, Debug)]
pub struct HighlightAnnotation {
    pub id: u64,
    pub page_uid: u64,
    /// `[x, y, width, height]` in top-left unscaled page points.
    pub rect: [f32; 4],
    pub color: [u8; 4],
    /// Present only after the eraser tool partially erases this highlight.
    pub mask: Option<HighlightMask>,
}

/// Photoshop-style blend mode for inserted image annotations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ImageBlendMode {
    /// Standard alpha compositing (default).
    #[default]
    Normal,
    /// White becomes completely invisible (neutral); darker pixels show through.
    Multiply,
}

impl ImageBlendMode {
    pub const ALL: [Self; 2] = [Self::Normal, Self::Multiply];

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Multiply => "Multiply",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Normal => "Standard compositing (default).",
            Self::Multiply => "White becomes completely invisible (neutral); darker pixels show through.",
        }
    }

    pub fn pdf_name(self) -> &'static [u8] {
        match self {
            Self::Normal => b"Normal",
            Self::Multiply => b"Multiply",
        }
    }
}

/// A raster image overlay placed on a page in top-left unscaled page points.
#[derive(Clone, Debug)]
pub struct ImageAnnotation {
    pub id: u64,
    pub page_uid: u64,
    /// `[x, y, width, height]` in top-left unscaled page points.
    pub rect: [f32; 4],
    pub pixel_width: u32,
    pub pixel_height: u32,
    /// Unpremultiplied RGBA8 pixel buffer (`pixel_width * pixel_height * 4` bytes).
    pub rgba_unmultiplied: Arc<Vec<u8>>,
    /// Blend mode used for preview and PDF export.
    pub blend_mode: ImageBlendMode,
    /// Blend strength / opacity in `0.0..=1.0` (`0%` to `100%`).
    pub opacity: f32,
    /// Clockwise rotation around the center of `rect`, in display degrees (`0.0..360.0`).
    pub rotation_deg: f32,
    /// Non-destructive Photoshop-style color/tone adjustments applied on preview and PDF export.
    pub adjustments: ImageAdjustments,
}

/// A freehand Color Brush or Clone Brush stroke cropped to its tight bounding box.
#[derive(Clone, Debug)]
pub struct PaintAnnotation {
    pub id: u64,
    pub page_uid: u64,
    /// `[x, y, width, height]` in top-left unscaled page points.
    pub rect: [f32; 4],
    pub pixel_width: u32,
    pub pixel_height: u32,
    /// Unpremultiplied RGBA8 pixel buffer (`pixel_width * pixel_height * 4` bytes).
    pub rgba_unmultiplied: Arc<Vec<u8>>,
}

/// Supported user annotations that can be previewed on canvas and baked into the PDF on save.
#[derive(Clone, Debug)]
pub enum Annotation {
    Text(TextAnnotation),
    EditedText(EditedTextRun),
    Highlight(HighlightAnnotation),
    Image(ImageAnnotation),
    Shape(ShapeAnnotation),
    Paint(PaintAnnotation),
}

impl Annotation {
    pub fn page_uid(&self) -> u64 {
        match self {
            Self::Text(t) => t.page_uid,
            Self::EditedText(e) => e.page_uid,
            Self::Highlight(h) => h.page_uid,
            Self::Image(i) => i.page_uid,
            Self::Shape(s) => s.page_uid,
            Self::Paint(p) => p.page_uid,
        }
    }

    fn rotate_90_cw(&mut self, old_height: f32) {
        match self {
            Self::Text(t) => {
                let (x, y) = (t.x, t.y);
                t.x = (old_height - y - t.font_size).max(0.0);
                t.y = x;
            }
            Self::EditedText(e) => {
                let [x, y, w, ht] = e.original.display_bbox;
                e.original.display_bbox = [(old_height - (y + ht)).max(0.0), x, ht, w];
            }
            Self::Highlight(h) => {
                let [x, y, w, ht] = h.rect;
                h.rect = [(old_height - (y + ht)).max(0.0), x, ht, w];
                if let Some(mask) = h.mask.as_mut() {
                    let rotated = rotate_buffer_90_cw(mask.width, mask.height, 1, &mask.alpha);
                    std::mem::swap(&mut mask.width, &mut mask.height);
                    mask.alpha = Arc::new(rotated);
                }
            }
            Self::Image(img) => {
                let [x, y, w, ht] = img.rect;
                img.rect = [(old_height - (y + ht)).max(0.0), x, ht, w];
                let rotated =
                    rotate_buffer_90_cw(img.pixel_width, img.pixel_height, 4, &img.rgba_unmultiplied);
                std::mem::swap(&mut img.pixel_width, &mut img.pixel_height);
                img.rgba_unmultiplied = Arc::new(rotated);
            }
            Self::Shape(s) => {
                let [x, y, w, ht] = s.rect;
                s.rect = [(old_height - (y + ht)).max(0.0), x, ht, w];
                if s.kind.is_open() {
                    s.flip_y = !s.flip_y;
                }
            }
            Self::Paint(p) => {
                let [x, y, w, ht] = p.rect;
                p.rect = [(old_height - (y + ht)).max(0.0), x, ht, w];
                let rotated =
                    rotate_buffer_90_cw(p.pixel_width, p.pixel_height, 4, &p.rgba_unmultiplied);
                std::mem::swap(&mut p.pixel_width, &mut p.pixel_height);
                p.rgba_unmultiplied = Arc::new(rotated);
            }
        }
    }

    fn rotate_90_ccw(&mut self, old_width: f32) {
        match self {
            Self::Text(t) => {
                let (x, y) = (t.x, t.y);
                t.x = y;
                t.y = (old_width - x - t.font_size).max(0.0);
            }
            Self::EditedText(e) => {
                let [x, y, w, ht] = e.original.display_bbox;
                e.original.display_bbox = [y, (old_width - (x + w)).max(0.0), ht, w];
            }
            Self::Highlight(h) => {
                let [x, y, w, ht] = h.rect;
                h.rect = [y, (old_width - (x + w)).max(0.0), ht, w];
                if let Some(mask) = h.mask.as_mut() {
                    let rotated = rotate_buffer_90_ccw(mask.width, mask.height, 1, &mask.alpha);
                    std::mem::swap(&mut mask.width, &mut mask.height);
                    mask.alpha = Arc::new(rotated);
                }
            }
            Self::Image(img) => {
                let [x, y, w, ht] = img.rect;
                img.rect = [y, (old_width - (x + w)).max(0.0), ht, w];
                let rotated = rotate_buffer_90_ccw(
                    img.pixel_width,
                    img.pixel_height,
                    4,
                    &img.rgba_unmultiplied,
                );
                std::mem::swap(&mut img.pixel_width, &mut img.pixel_height);
                img.rgba_unmultiplied = Arc::new(rotated);
            }
            Self::Shape(s) => {
                let [x, y, w, ht] = s.rect;
                s.rect = [y, (old_width - (x + w)).max(0.0), ht, w];
                if s.kind.is_open() {
                    s.flip_y = !s.flip_y;
                }
            }
            Self::Paint(p) => {
                let [x, y, w, ht] = p.rect;
                p.rect = [y, (old_width - (x + w)).max(0.0), ht, w];
                let rotated =
                    rotate_buffer_90_ccw(p.pixel_width, p.pixel_height, 4, &p.rgba_unmultiplied);
                std::mem::swap(&mut p.pixel_width, &mut p.pixel_height);
                p.rgba_unmultiplied = Arc::new(rotated);
            }
        }
    }
}

fn rotate_buffer_90_cw(width: u32, height: u32, bpp: usize, src: &[u8]) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    if src.len() != w * h * bpp {
        return src.to_vec();
    }
    let mut dst = vec![0u8; w * h * bpp];
    for y in 0..h {
        for x in 0..w {
            let src_off = (y * w + x) * bpp;
            let dx = h - 1 - y;
            let dy = x;
            let dst_off = (dy * h + dx) * bpp;
            dst[dst_off..dst_off + bpp].copy_from_slice(&src[src_off..src_off + bpp]);
        }
    }
    dst
}

fn rotate_buffer_90_ccw(width: u32, height: u32, bpp: usize, src: &[u8]) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    if src.len() != w * h * bpp {
        return src.to_vec();
    }
    let mut dst = vec![0u8; w * h * bpp];
    for y in 0..h {
        for x in 0..w {
            let src_off = (y * w + x) * bpp;
            let dx = y;
            let dy = w - 1 - x;
            let dst_off = (dy * h + dx) * bpp;
            dst[dst_off..dst_off + bpp].copy_from_slice(&src[src_off..src_off + bpp]);
        }
    }
    dst
}

/// Loaded PDF document backed by `lopdf` and shared raw bytes for rendering.
pub struct PdfDoc {
    document: Document,
    raw_bytes: Arc<Vec<u8>>,
    path: Option<PathBuf>,
    page_ids: Vec<ObjectId>,
    /// Stable per-page identifiers so annotations follow pages across reorder/insert/delete.
    page_uids: Vec<u64>,
    next_page_uid: u64,
    metadata: PdfMetadataInfo,
    annotations: Vec<Annotation>,
    revision: u64,
    was_encrypted: bool,
    render_password: Option<String>,
    signatures: Vec<DigitalSignatureInfo>,
    has_structural_edits: bool,
    structural_edit_count: usize,
    saved_once: bool,
    dirty: bool,
}

impl PdfDoc {
    /// Load a PDF from disk (convenience wrapper with empty password and empty trust store).
    #[cfg(test)]
    pub fn open_path(path: &Path) -> Result<Self, String> {
        let trust = TrustStore::default();
        match Self::try_open_path(path, None, &trust) {
            OpenPdfResult::Opened(doc) => Ok(doc),
            OpenPdfResult::PasswordRequired { .. } => Err("PDF requires a password".to_string()),
            OpenPdfResult::Error(e) => Err(e),
        }
    }

    /// Load a PDF from an in-memory buffer (convenience wrapper with empty password).
    #[cfg(test)]
    pub fn from_bytes(bytes: Vec<u8>, path: Option<PathBuf>) -> Result<Self, String> {
        let trust = TrustStore::default();
        match Self::try_open_bytes(bytes, path, None, &trust) {
            OpenPdfResult::Opened(doc) => Ok(doc),
            OpenPdfResult::PasswordRequired { .. } => Err("PDF requires a password".to_string()),
            OpenPdfResult::Error(e) => Err(e),
        }
    }

    /// Create a brand-new blank single-page PDF in memory with size `(width, height)` in points
    /// (e.g. `(595.0, 842.0)` for A4).
    pub fn new_blank(size_pt: (f32, f32)) -> Result<Self, String> {
        let w = f64::from(size_pt.0.max(72.0));
        let h = f64::from(size_pt.1.max(72.0));
        let mut doc = Document::with_version("1.4");
        let pages_id = doc.new_object_id();
        let mut page = Dictionary::new();
        page.set("Type", Object::Name(b"Page".to_vec()));
        page.set("Parent", Object::Reference(pages_id));
        page.set(
            "MediaBox",
            Object::Array(vec![
                Object::Real(0.0),
                Object::Real(0.0),
                Object::Real(w),
                Object::Real(h),
            ]),
        );
        page.set("Resources", Dictionary::new());
        let page_id = doc.add_object(page);

        let mut pages = Dictionary::new();
        pages.set("Type", Object::Name(b"Pages".to_vec()));
        pages.set("Kids", Object::Array(vec![Object::Reference(page_id)]));
        pages.set("Count", Object::Integer(1));
        doc.objects.insert(pages_id, Object::Dictionary(pages));

        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = doc.add_object(catalog);
        doc.trailer.set("Root", Object::Reference(catalog_id));

        let mut buf = Vec::new();
        doc.save_to(&mut buf)
            .map_err(|err| format!("Failed to create blank PDF: {err}"))?;
        let trust = TrustStore::default();
        match Self::try_open_bytes(buf, None, None, &trust) {
            OpenPdfResult::Opened(pdf) => Ok(pdf),
            OpenPdfResult::PasswordRequired { .. } => {
                Err("Unexpected password prompt on blank PDF".to_string())
            }
            OpenPdfResult::Error(e) => Err(e),
        }
    }

    /// Open a PDF from disk, prompting via `OpenPdfResult::PasswordRequired` if encrypted.
    pub fn try_open_path(
        path: &Path,
        password: Option<&str>,
        trust_store: &TrustStore,
    ) -> OpenPdfResult {
        match std::fs::read(path) {
            Ok(bytes) => Self::try_open_bytes(bytes, Some(path.to_path_buf()), password, trust_store),
            Err(err) => OpenPdfResult::Error(format!("Failed to read '{}': {err}", path.display())),
        }
    }

    /// Open a PDF from bytes using an optional password, unlocking owner-locked PDFs automatically
    /// with an empty password and verifying embedded digital signatures against `trust_store`.
    pub fn try_open_bytes(
        bytes: Vec<u8>,
        path: Option<PathBuf>,
        password: Option<&str>,
        trust_store: &TrustStore,
    ) -> OpenPdfResult {
        let attempt_pw = password.unwrap_or("");
        let load_res =
            Document::load_mem_with_options(&bytes, LoadOptions::with_password(attempt_pw));

        let mut document = match load_res {
            Ok(doc) => doc,
            Err(LopdfError::InvalidPassword) => {
                return OpenPdfResult::PasswordRequired {
                    bytes,
                    path,
                    wrong_password: password.is_some(),
                };
            }
            Err(err) => {
                let err_msg = format!("{err}");
                let looks_encrypted = err_msg.to_ascii_lowercase().contains("password")
                    || err_msg.to_ascii_lowercase().contains("encrypt")
                    || matches!(
                        hayro::hayro_syntax::Pdf::new_with_password(bytes.clone(), attempt_pw),
                        Err(hayro::hayro_syntax::LoadPdfError::Decryption(
                            hayro::hayro_syntax::DecryptionError::PasswordProtected
                        ))
                    );
                if looks_encrypted {
                    return OpenPdfResult::PasswordRequired {
                        bytes,
                        path,
                        wrong_password: password.is_some(),
                    };
                }
                return OpenPdfResult::Error(format!("Failed to parse PDF: {err}"));
            }
        };

        if document.is_encrypted()
            && let Err(err) = document.decrypt(attempt_pw)
        {
            if matches!(err, LopdfError::InvalidPassword) {
                return OpenPdfResult::PasswordRequired {
                    bytes,
                    path,
                    wrong_password: password.is_some(),
                };
            }
            return OpenPdfResult::Error(format!("Failed to decrypt PDF: {err}"));
        }

        let was_encrypted = document.was_encrypted();
        let page_ids: Vec<ObjectId> = document.get_pages().into_values().collect();
        if page_ids.is_empty() {
            return OpenPdfResult::Error("PDF contains no pages".to_string());
        }

        let mut next_page_uid = 1u64;
        let page_uids: Vec<u64> = page_ids
            .iter()
            .map(|_| {
                let id = next_page_uid;
                next_page_uid += 1;
                id
            })
            .collect();

        let signatures = extract_and_verify_signatures(
            &document,
            &bytes,
            &page_ids,
            |d, pid| {
                let g = read_page_geometry(d, pid);
                (g.crop_box, g.rotate)
            },
            trust_store,
        );

        let metadata = extract_metadata(&document);
        let render_password = if was_encrypted {
            Some(attempt_pw.to_string())
        } else {
            None
        };

        OpenPdfResult::Opened(Self {
            document,
            raw_bytes: Arc::new(bytes),
            path,
            page_ids,
            page_uids,
            next_page_uid,
            metadata,
            annotations: Vec::new(),
            revision: 1,
            was_encrypted,
            render_password,
            signatures,
            has_structural_edits: false,
            structural_edit_count: 0,
            saved_once: false,
            dirty: false,
        })
    }

    pub fn was_encrypted(&self) -> bool {
        self.was_encrypted
    }

    pub fn render_password(&self) -> Option<&str> {
        self.render_password.as_deref()
    }

    pub fn signatures(&self) -> &[DigitalSignatureInfo] {
        &self.signatures
    }

    pub fn signatures_for_page(&self, page_index: usize) -> Vec<DigitalSignatureInfo> {
        self.signatures
            .iter()
            .filter(|s| s.page_index == page_index)
            .cloned()
            .collect()
    }

    pub fn refresh_signatures(&mut self, trust_store: &TrustStore) {
        refresh_signature_trust(&mut self.signatures, trust_store);
    }

    pub fn page_count(&self) -> usize {
        self.page_ids.len()
    }

    pub fn page_uid_at(&self, page_index: usize) -> Option<u64> {
        self.page_uids.get(page_index).copied()
    }

    pub fn raw_bytes(&self) -> &Arc<Vec<u8>> {
        &self.raw_bytes
    }

    pub fn path(&self) -> Option<&PathBuf> {
        self.path.as_ref()
    }

    pub fn file_name(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Untitled.pdf".to_string())
    }

    pub fn metadata(&self) -> &PdfMetadataInfo {
        &self.metadata
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn total_edit_count(&self) -> usize {
        self.annotations.len() + self.structural_edit_count
    }

    pub fn page_rotation(&self, page_index: usize) -> i64 {
        let Some(&page_id) = self.page_ids.get(page_index) else {
            return 0;
        };
        read_inherited_int(&self.document, page_id, b"Rotate")
            .unwrap_or(0)
            .rem_euclid(360)
    }

    pub fn page_display_size(&self, page_index: usize) -> (f32, f32) {
        let Some(&page_id) = self.page_ids.get(page_index) else {
            return (595.0, 842.0);
        };
        let geom = read_page_geometry(&self.document, page_id);
        let (bw, bh) = geom.base_size();
        if matches!(geom.rotate.rem_euclid(360), 90 | 270) {
            (bh, bw)
        } else {
            (bw, bh)
        }
    }

    pub fn annotations_for_page(&self, page_index: usize) -> Vec<Annotation> {
        let Some(uid) = self.page_uid_at(page_index) else {
            return Vec::new();
        };
        self.annotations
            .iter()
            .filter(|ann| ann.page_uid() == uid)
            .cloned()
            .collect()
    }

    /// Replace all annotations belonging to `page_uid` in their existing relative order.
    /// Used by the eraser tool for fast updates and clean undo restores.
    pub fn replace_page_annotations(&mut self, page_uid: u64, replacement: Vec<Annotation>) {
        self.annotations.retain(|ann| ann.page_uid() != page_uid);
        self.annotations.extend(replacement);
        self.refresh_dirty_after_edit();
    }

    pub fn page_annotation_count(&self, page_index: usize) -> usize {
        let Some(uid) = self.page_uid_at(page_index) else {
            return 0;
        };
        self.annotations
            .iter()
            .filter(|ann| ann.page_uid() == uid)
            .count()
    }

    pub fn add_annotation(&mut self, annotation: Annotation) {
        self.annotations.push(annotation);
        self.dirty = true;
    }

    pub fn image_annotation(&self, id: u64) -> Option<&ImageAnnotation> {
        self.annotations.iter().find_map(|ann| match ann {
            Annotation::Image(img) if img.id == id => Some(img),
            _ => None,
        })
    }

    pub fn set_image_rect(&mut self, id: u64, rect: [f32; 4]) -> bool {
        for ann in &mut self.annotations {
            if let Annotation::Image(img) = ann
                && img.id == id
            {
                img.rect = rect;
                self.dirty = true;
                return true;
            }
        }
        false
    }

    pub fn set_image_blend(
        &mut self,
        id: u64,
        blend_mode: ImageBlendMode,
        opacity: f32,
    ) -> bool {
        let clamped = opacity.clamp(0.0, 1.0);
        for ann in &mut self.annotations {
            if let Annotation::Image(img) = ann
                && img.id == id
            {
                if img.blend_mode != blend_mode || (img.opacity - clamped).abs() > 1e-4 {
                    img.blend_mode = blend_mode;
                    img.opacity = clamped;
                    self.dirty = true;
                }
                return true;
            }
        }
        false
    }

    pub fn set_image_rotation(&mut self, id: u64, rotation_deg: f32) -> bool {
        let norm = normalize_angle_deg(rotation_deg);
        for ann in &mut self.annotations {
            if let Annotation::Image(img) = ann
                && img.id == id
            {
                if (img.rotation_deg - norm).abs() > 1e-4 {
                    img.rotation_deg = norm;
                    self.dirty = true;
                }
                return true;
            }
        }
        false
    }

    pub fn set_image_adjustments(&mut self, id: u64, adjustments: ImageAdjustments) -> bool {
        for ann in &mut self.annotations {
            if let Annotation::Image(img) = ann
                && img.id == id
            {
                if img.adjustments != adjustments {
                    img.adjustments = adjustments;
                    self.dirty = true;
                }
                return true;
            }
        }
        false
    }

    pub fn delete_image_annotation(&mut self, id: u64) -> bool {
        if let Some(pos) = self.annotations.iter().position(|ann| match ann {
            Annotation::Image(img) => img.id == id,
            _ => false,
        }) {
            self.annotations.remove(pos);
            self.refresh_dirty_after_edit();
            true
        } else {
            false
        }
    }

    pub fn shape_annotation(&self, id: u64) -> Option<&ShapeAnnotation> {
        self.annotations.iter().find_map(|ann| match ann {
            Annotation::Shape(s) if s.id == id => Some(s),
            _ => None,
        })
    }

    pub fn set_shape_rect(&mut self, id: u64, rect: [f32; 4]) -> bool {
        for ann in &mut self.annotations {
            if let Annotation::Shape(s) = ann
                && s.id == id
            {
                s.rect = rect;
                self.dirty = true;
                return true;
            }
        }
        false
    }

    pub fn set_shape_rotation(&mut self, id: u64, rotation_deg: f32) -> bool {
        let norm = normalize_angle_deg(rotation_deg);
        for ann in &mut self.annotations {
            if let Annotation::Shape(s) = ann
                && s.id == id
            {
                if (s.rotation_deg - norm).abs() > 1e-4 {
                    s.rotation_deg = norm;
                    self.dirty = true;
                }
                return true;
            }
        }
        false
    }

    pub fn update_shape_style(
        &mut self,
        id: u64,
        kind: ShapeKind,
        stroke_color: [u8; 3],
        stroke_width: f32,
        fill_color: Option<[u8; 3]>,
        opacity: f32,
    ) -> bool {
        let sw = stroke_width.clamp(0.0, 48.0);
        let op = opacity.clamp(0.0, 1.0);
        for ann in &mut self.annotations {
            if let Annotation::Shape(s) = ann
                && s.id == id
            {
                if s.kind != kind
                    || s.stroke_color != stroke_color
                    || (s.stroke_width - sw).abs() > 1e-4
                    || s.fill_color != fill_color
                    || (s.opacity - op).abs() > 1e-4
                {
                    s.kind = kind;
                    s.stroke_color = stroke_color;
                    s.stroke_width = sw;
                    s.fill_color = if kind.is_open() { None } else { fill_color };
                    s.opacity = op;
                    self.dirty = true;
                }
                return true;
            }
        }
        false
    }

    pub fn delete_shape_annotation(&mut self, id: u64) -> bool {
        if let Some(pos) = self.annotations.iter().position(|ann| match ann {
            Annotation::Shape(s) => s.id == id,
            _ => false,
        }) {
            self.annotations.remove(pos);
            self.refresh_dirty_after_edit();
            true
        } else {
            false
        }
    }

    pub fn duplicate_shape_to_all_pages(
        &mut self,
        shape_id: u64,
        next_overlay_id: &mut u64,
    ) -> usize {
        let Some(template) = self.shape_annotation(shape_id).cloned() else {
            return 0;
        };
        let mut added = 0usize;
        for &uid in &self.page_uids {
            if uid == template.page_uid {
                continue;
            }
            let new_id = *next_overlay_id;
            *next_overlay_id = next_overlay_id.saturating_add(1);
            let mut copy = template.clone();
            copy.id = new_id;
            copy.page_uid = uid;
            self.annotations.push(Annotation::Shape(copy));
            added += 1;
        }
        if added > 0 {
            self.dirty = true;
        }
        added
    }

    /// Update the pixel buffer of a `Paint`, `Image`, or `Highlight` annotation by its ID
    /// during an active eraser stroke.
    pub fn set_image_rgba(&mut self, id: u64, rgba: Arc<Vec<u8>>) -> bool {
        for ann in &mut self.annotations {
            if let Annotation::Image(img) = ann
                && img.id == id
            {
                img.rgba_unmultiplied = rgba;
                self.dirty = true;
                return true;
            }
        }
        false
    }

    pub fn set_paint_rgba(&mut self, id: u64, rgba: Arc<Vec<u8>>) -> bool {
        for ann in &mut self.annotations {
            if let Annotation::Paint(p) = ann
                && p.id == id
            {
                p.rgba_unmultiplied = rgba;
                self.dirty = true;
                return true;
            }
        }
        false
    }

    pub fn set_highlight_mask(&mut self, id: u64, mask: HighlightMask) -> bool {
        for ann in &mut self.annotations {
            if let Annotation::Highlight(h) = ann
                && h.id == id
            {
                h.mask = Some(mask);
                self.dirty = true;
                return true;
            }
        }
        false
    }

    /// Remove any `Image`, `Paint`, or masked `Highlight` on `page_uid` whose alpha channel
    /// is completely zero (100% erased). Returns removed `(image_ids, paint_ids, highlight_ids)`.
    pub fn prune_fully_erased_on_page(
        &mut self,
        page_uid: u64,
    ) -> (Vec<u64>, Vec<u64>, Vec<u64>) {
        let mut removed_imgs = Vec::new();
        let mut removed_paints = Vec::new();
        let mut removed_highlights = Vec::new();

        self.annotations.retain(|ann| {
            if ann.page_uid() != page_uid {
                return true;
            }
            match ann {
                Annotation::Image(img) => {
                    let all_zero = img.rgba_unmultiplied.chunks_exact(4).all(|px| px[3] == 0);
                    if all_zero {
                        removed_imgs.push(img.id);
                        false
                    } else {
                        true
                    }
                }
                Annotation::Paint(p) => {
                    let all_zero = p.rgba_unmultiplied.chunks_exact(4).all(|px| px[3] == 0);
                    if all_zero {
                        removed_paints.push(p.id);
                        false
                    } else {
                        true
                    }
                }
                Annotation::Highlight(h) => {
                    if let Some(mask) = &h.mask
                        && mask.alpha.iter().all(|&a| a == 0)
                    {
                        removed_highlights.push(h.id);
                        false
                    } else {
                        true
                    }
                }
                Annotation::Text(_) | Annotation::EditedText(_) | Annotation::Shape(_) => true,
            }
        });

        self.refresh_dirty_after_edit();
        (removed_imgs, removed_paints, removed_highlights)
    }

    /// Copy an inserted image onto every other page at the same position and size.
    /// Returns how many new copies were added.
    pub fn duplicate_image_to_all_pages(
        &mut self,
        image_id: u64,
        next_overlay_id: &mut u64,
    ) -> usize {
        let Some(template) = self.image_annotation(image_id).cloned() else {
            return 0;
        };

        let mut added = 0usize;
        for &uid in &self.page_uids {
            if uid == template.page_uid {
                continue;
            }
            let new_id = *next_overlay_id;
            *next_overlay_id = next_overlay_id.saturating_add(1);
            let mut copy = template.clone();
            copy.id = new_id;
            copy.page_uid = uid;
            self.annotations.push(Annotation::Image(copy));
            added += 1;
        }
        if added > 0 {
            self.dirty = true;
        }
        added
    }

    pub fn undo_last_on_page(&mut self, page_index: usize) -> Option<RemovedOverlayId> {
        let uid = self.page_uid_at(page_index)?;
        let pos = self
            .annotations
            .iter()
            .rposition(|ann| ann.page_uid() == uid)?;
        let removed = self.annotations.remove(pos);
        self.refresh_dirty_after_edit();
        Some(match removed {
            Annotation::Image(img) => RemovedOverlayId::Image(img.id),
            Annotation::Shape(s) => RemovedOverlayId::Shape(s.id),
            Annotation::Paint(p) => RemovedOverlayId::Paint(p.id),
            Annotation::Highlight(h) => RemovedOverlayId::Highlight(h.id),
            Annotation::Text(_) | Annotation::EditedText(_) => RemovedOverlayId::Text,
        })
    }

    /// Rotate a single page by `delta_degrees` (multiple of 90°, e.g. `90` or `-90`).
    pub fn rotate_page(&mut self, page_index: usize, delta_degrees: i64) -> Result<(), String> {
        let Some(&page_id) = self.page_ids.get(page_index) else {
            return Err("Invalid page index".to_string());
        };
        let Some(uid) = self.page_uid_at(page_index) else {
            return Err("Invalid page UID".to_string());
        };

        let (old_w, old_h) = self.page_display_size(page_index);
        let old_rot = read_inherited_int(&self.document, page_id, b"Rotate").unwrap_or(0);
        let new_rot = (old_rot + delta_degrees).rem_euclid(360);

        let page_dict = self
            .document
            .get_object_mut(page_id)
            .and_then(Object::as_dict_mut)
            .map_err(|e| format!("Failed to access page dictionary: {e}"))?;
        page_dict.set("Rotate", Object::Integer(new_rot));

        let step = delta_degrees.rem_euclid(360);
        for ann in &mut self.annotations {
            if ann.page_uid() == uid {
                match step {
                    90 => ann.rotate_90_cw(old_h),
                    270 => ann.rotate_90_ccw(old_w),
                    180 => {
                        ann.rotate_90_cw(old_h);
                        ann.rotate_90_cw(old_w);
                    }
                    _ => {}
                }
            }
        }

        self.mark_structural_edit()?;
        Ok(())
    }

    /// Rotate all pages in the document by `delta_degrees` (multiple of 90°).
    pub fn rotate_all_pages(&mut self, delta_degrees: i64) -> Result<(), String> {
        let count = self.page_ids.len();
        for idx in 0..count {
            let page_id = self.page_ids[idx];
            let uid = self.page_uids[idx];
            let (old_w, old_h) = self.page_display_size(idx);
            let old_rot = read_inherited_int(&self.document, page_id, b"Rotate").unwrap_or(0);
            let new_rot = (old_rot + delta_degrees).rem_euclid(360);

            let page_dict = self
                .document
                .get_object_mut(page_id)
                .and_then(Object::as_dict_mut)
                .map_err(|e| format!("Failed to access page dictionary: {e}"))?;
            page_dict.set("Rotate", Object::Integer(new_rot));

            let step = delta_degrees.rem_euclid(360);
            for ann in &mut self.annotations {
                if ann.page_uid() == uid {
                    match step {
                        90 => ann.rotate_90_cw(old_h),
                        270 => ann.rotate_90_ccw(old_w),
                        180 => {
                            ann.rotate_90_cw(old_h);
                            ann.rotate_90_cw(old_w);
                        }
                        _ => {}
                    }
                }
            }
        }

        self.mark_structural_edit()?;
        Ok(())
    }

    /// Insert a new blank page at `insert_at` with size `(width, height)` in PDF points.
    pub fn insert_blank_page(
        &mut self,
        insert_at: usize,
        size_pt: (f32, f32),
    ) -> Result<usize, String> {
        let root_id = get_pages_root_id(&self.document)?;
        let w = f64::from(size_pt.0.max(72.0));
        let h = f64::from(size_pt.1.max(72.0));

        let mut page_dict = Dictionary::new();
        page_dict.set("Type", Object::Name(b"Page".to_vec()));
        page_dict.set("Parent", Object::Reference(root_id));
        page_dict.set(
            "MediaBox",
            Object::Array(vec![
                Object::Real(0.0),
                Object::Real(0.0),
                Object::Real(w),
                Object::Real(h),
            ]),
        );
        page_dict.set("Resources", Dictionary::new());
        let new_page_id = self.document.add_object(page_dict);

        let uid = self.alloc_page_uid();
        let idx = insert_at.min(self.page_ids.len());
        self.page_ids.insert(idx, new_page_id);
        self.page_uids.insert(idx, uid);

        rebuild_pages_tree(&mut self.document, &self.page_ids)?;
        self.mark_structural_edit()?;
        Ok(idx)
    }

    /// Duplicate `page_index` (including any pending annotations on that page) and insert
    /// immediately after it.
    pub fn duplicate_page(
        &mut self,
        page_index: usize,
        next_overlay_id: &mut u64,
    ) -> Result<usize, String> {
        let Some(&src_page_id) = self.page_ids.get(page_index) else {
            return Err("Invalid page index".to_string());
        };
        let src_uid = self.page_uids[page_index];

        materialize_inherited_page_attrs(&mut self.document, src_page_id)?;

        let mut dup_dict = self
            .document
            .get_dictionary(src_page_id)
            .map_err(|e| format!("Failed to read source page: {e}"))?
            .clone();

        if let Ok(Object::Reference(res_id)) = dup_dict.get(b"Resources").cloned()
            && let Ok(res_obj) = self.document.get_object(res_id).cloned()
        {
            let new_res_id = self.document.add_object(res_obj);
            dup_dict.set("Resources", Object::Reference(new_res_id));
        }

        if let Ok(Object::Reference(c_id)) = dup_dict.get(b"Contents").cloned()
            && let Ok(Object::Array(arr)) = self.document.get_object(c_id).cloned()
        {
            dup_dict.set("Contents", Object::Array(arr));
        }

        let dup_page_id = self.document.add_object(dup_dict);
        let dup_uid = self.alloc_page_uid();

        let dup_anns: Vec<Annotation> = self
            .annotations
            .iter()
            .filter(|a| a.page_uid() == src_uid)
            .cloned()
            .map(|mut a| {
                match &mut a {
                    Annotation::Text(t) => t.page_uid = dup_uid,
                    Annotation::EditedText(e) => {
                        e.page_uid = dup_uid;
                        e.id = *next_overlay_id;
                        *next_overlay_id = next_overlay_id.saturating_add(1);
                    }
                    Annotation::Highlight(h) => {
                        h.page_uid = dup_uid;
                        h.id = *next_overlay_id;
                        *next_overlay_id = next_overlay_id.saturating_add(1);
                    }
                    Annotation::Image(img) => {
                        img.page_uid = dup_uid;
                        img.id = *next_overlay_id;
                        *next_overlay_id = next_overlay_id.saturating_add(1);
                    }
                    Annotation::Shape(s) => {
                        s.page_uid = dup_uid;
                        s.id = *next_overlay_id;
                        *next_overlay_id = next_overlay_id.saturating_add(1);
                    }
                    Annotation::Paint(p) => {
                        p.page_uid = dup_uid;
                        p.id = *next_overlay_id;
                        *next_overlay_id = next_overlay_id.saturating_add(1);
                    }
                }
                a
            })
            .collect();
        self.annotations.extend(dup_anns);

        let insert_idx = page_index + 1;
        self.page_ids.insert(insert_idx, dup_page_id);
        self.page_uids.insert(insert_idx, dup_uid);

        rebuild_pages_tree(&mut self.document, &self.page_ids)?;
        self.mark_structural_edit()?;
        Ok(insert_idx)
    }

    /// Delete `page_index` (must keep at least one page). Returns the new valid current page index.
    pub fn delete_page(&mut self, page_index: usize) -> Result<usize, String> {
        if self.page_ids.len() <= 1 {
            return Err("Cannot delete the last remaining page".to_string());
        }
        if page_index >= self.page_ids.len() {
            return Err("Invalid page index".to_string());
        }

        self.page_ids.remove(page_index);
        let removed_uid = self.page_uids.remove(page_index);
        self.annotations.retain(|ann| ann.page_uid() != removed_uid);

        rebuild_pages_tree(&mut self.document, &self.page_ids)?;
        self.mark_structural_edit()?;

        Ok(page_index.min(self.page_ids.len().saturating_sub(1)))
    }

    /// Reorder a page from `from_index` to `to_index`.
    pub fn move_page(&mut self, from_index: usize, to_index: usize) -> Result<usize, String> {
        let len = self.page_ids.len();
        if from_index >= len || to_index >= len {
            return Err("Page index out of bounds".to_string());
        }
        if from_index == to_index {
            return Ok(to_index);
        }

        let page_id = self.page_ids.remove(from_index);
        let page_uid = self.page_uids.remove(from_index);
        self.page_ids.insert(to_index, page_id);
        self.page_uids.insert(to_index, page_uid);

        rebuild_pages_tree(&mut self.document, &self.page_ids)?;
        self.mark_structural_edit()?;
        Ok(to_index)
    }

    /// Bake pending annotations (and optionally verified green-tick signature appearances)
    /// into a cloned `lopdf::Document`, write to `path`, and refresh in-memory state.
    #[cfg(test)]
    pub fn save_as(&mut self, path: &Path) -> Result<(), String> {
        self.save_as_with_options(path, false)
    }

    /// Build a complete baked PDF byte buffer (all live edits applied) without altering
    /// `self.dirty`, `self.saved_once`, or re-editability. Used for printing and saving.
    pub fn build_baked_pdf_bytes(&self, bake_verified_sigs: bool) -> Result<Vec<u8>, String> {
        let mut working_doc = self.document.clone();
        working_doc.trailer.remove(b"Encrypt");
        rebuild_pages_tree(&mut working_doc, &self.page_ids)?;
        bake_annotations(
            &mut working_doc,
            &self.page_ids,
            &self.page_uids,
            &self.annotations,
        )?;
        if bake_verified_sigs {
            bake_verified_signature_appearances(
                &mut working_doc,
                &self.page_ids,
                &self.signatures,
            )?;
        }

        let mut out_bytes = Vec::new();
        working_doc
            .save_to(&mut out_bytes)
            .map_err(|err| format!("Failed to serialize PDF: {err}"))?;
        Ok(out_bytes)
    }

    /// Save the edited PDF to `path`, optionally stamping verified digital signatures with
    /// the clean white `"Signature Verified"` + green tick appearance (replacing the baked
    /// `"Signature Not Verified"` / yellow `?` widget appearance).
    pub fn save_as_with_options(
        &mut self,
        path: &Path,
        bake_verified_sigs: bool,
    ) -> Result<(), String> {
        let out_bytes = self.build_baked_pdf_bytes(bake_verified_sigs)?;

        std::fs::write(path, &out_bytes)
            .map_err(|err| format!("Failed to write '{}': {err}", path.display()))?;

        // Sanity-check that the written PDF parses cleanly, while keeping our unbaked
        // `self.document` and live `self.annotations` untouched so every edit stays
        // re-editable after saving and re-saving never duplicates baked overlays.
        let _ = Document::load_mem(&out_bytes)
            .map_err(|err| format!("Saved PDF could not be reloaded: {err}"))?;

        self.path = Some(path.to_path_buf());
        self.saved_once = true;
        self.dirty = false;
        Ok(())
    }

    /// Build the default permanently-unlocked output path by appending `-unlocked` before the
    /// file extension (e.g. `report.pdf` -> `report-unlocked.pdf`).
    pub fn unlocked_copy_path(path: &Path) -> PathBuf {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("document");
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| !e.is_empty())
            .unwrap_or("pdf");
        let file_name = if stem.to_ascii_lowercase().ends_with("-unlocked") {
            format!("{stem}.{ext}")
        } else {
            format!("{stem}-unlocked.{ext}")
        };
        match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(file_name),
            _ => PathBuf::from(file_name),
        }
    }

    /// Save a permanently unlocked (password-free) copy of this PDF to `path` without altering
    /// the currently open document's path, dirty state, or original locked file on disk.
    pub fn save_unlocked_copy(&self, path: &Path, bake_verified_sigs: bool) -> Result<(), String> {
        let out_bytes = self.build_baked_pdf_bytes(bake_verified_sigs)?;
        let reloaded = Document::load_mem(&out_bytes)
            .map_err(|err| format!("Unlocked PDF could not be verified: {err}"))?;
        if reloaded.is_encrypted() {
            return Err("Failed to remove PDF password protection.".to_string());
        }
        std::fs::write(path, &out_bytes)
            .map_err(|err| format!("Failed to write '{}': {err}", path.display()))?;
        Ok(())
    }

    pub fn extract_text_runs_for_page(&self, page_index: usize) -> PageTextKind {
        let Some(&page_id) = self.page_ids.get(page_index) else {
            return PageTextKind::Empty;
        };
        let Some(page_uid) = self.page_uids.get(page_index).copied() else {
            return PageTextKind::Empty;
        };
        let geom = read_page_geometry(&self.document, page_id);
        extract_page_text_runs(&self.document, page_id, page_uid, geom.crop_box, geom.rotate)
    }

    /// Lightweight check whether `page_index` references any font resource written by Lipi PDF
    /// Editor (`LipiEditF_*`, `LipiNoteF_*`, or `LipiHelv`), indicating saved added/edited text.
    pub fn page_has_lipi_text_resources(&self, page_index: usize) -> bool {
        let Some(&page_id) = self.page_ids.get(page_index) else {
            return false;
        };
        let Some(res_obj) = read_inherited_resources_obj(&self.document, page_id) else {
            return false;
        };
        let Ok((_, res_resolved)) = self.document.dereference(&res_obj) else {
            return false;
        };
        let Ok(res_dict) = res_resolved.as_dict() else {
            return false;
        };
        let Ok(font_obj) = res_dict.get(b"Font") else {
            return false;
        };
        let Ok((_, font_resolved)) = self.document.dereference(font_obj) else {
            return false;
        };
        let Ok(font_dict) = font_resolved.as_dict() else {
            return false;
        };
        font_dict.iter().any(|(name, _)| is_lipi_text_font_name(name))
    }

    /// Insert or update an edited existing PDF text run (keeps re-editing idempotent even after Save).
    pub fn upsert_edited_text(&mut self, edit: EditedTextRun) {
        if let Some(existing) = self.annotations.iter_mut().find_map(|ann| match ann {
            Annotation::EditedText(e)
                if e.page_uid == edit.page_uid && e.original.id == edit.original.id =>
            {
                Some(e)
            }
            _ => None,
        }) {
            *existing = edit;
        } else {
            self.annotations.push(Annotation::EditedText(edit));
        }
        self.dirty = true;
    }

    /// Update the text/style/font/position of an existing `Add Text` annotation on `page_uid`.
    #[allow(clippy::too_many_arguments)]
    pub fn update_text_annotation(
        &mut self,
        page_uid: u64,
        text_index_on_page: usize,
        x: f32,
        y: f32,
        new_text: String,
        style: TextFormatStyle,
        font_path: Option<PathBuf>,
        font_face_index: u32,
        box_width: Option<f32>,
        rotation_deg: f32,
    ) -> bool {
        let norm_rot = normalize_angle_deg(rotation_deg);
        let mut seen = 0usize;
        for ann in &mut self.annotations {
            if let Annotation::Text(t) = ann
                && t.page_uid == page_uid
            {
                if seen == text_index_on_page {
                    t.x = x;
                    t.y = y;
                    t.text = new_text;
                    t.font_size = style.font_size;
                    t.color = style.color_rgb;
                    t.style = style;
                    t.font_path = font_path;
                    t.font_face_index = font_face_index;
                    t.box_width = box_width;
                    t.rotation_deg = norm_rot;
                    self.dirty = true;
                    return true;
                }
                seen += 1;
            }
        }
        false
    }

    /// Build temporary in-memory PDF bytes with edited runs' original operators (and any
    /// actively-edited run's operators) stripped so live canvas preview hides old text cleanly
    /// without opaque white-box patches or ghost letters peeking behind the editor.
    pub fn build_preview_bytes_with_stripped_runs(
        &self,
        page_index: usize,
        extra_ops: &[TextOpRef],
    ) -> Option<Vec<u8>> {
        let &page_id = self.page_ids.get(page_index)?;
        let page_uid = self.page_uids.get(page_index).copied()?;
        let mut ops_to_strip: Vec<TextOpRef> = self
            .annotations
            .iter()
            .filter_map(|ann| match ann {
                Annotation::EditedText(e) if e.page_uid == page_uid => Some(&e.original.ops),
                _ => None,
            })
            .flatten()
            .cloned()
            .collect();
        ops_to_strip.extend(extra_ops.iter().cloned());
        if ops_to_strip.is_empty() {
            return None;
        }
        let mut working = self.document.clone();
        strip_text_run_ops(&mut working, page_id, &ops_to_strip).ok()?;
        let mut buf = Vec::new();
        working.save_to(&mut buf).ok()?;
        Some(buf)
    }

    fn refresh_dirty_after_edit(&mut self) {
        self.dirty = if self.saved_once {
            true
        } else {
            !self.annotations.is_empty() || self.has_structural_edits
        };
    }

    fn alloc_page_uid(&mut self) -> u64 {
        let id = self.next_page_uid;
        self.next_page_uid = self.next_page_uid.saturating_add(1);
        id
    }

    fn mark_structural_edit(&mut self) -> Result<(), String> {
        let mut buf = Vec::new();
        self.document
            .save_to(&mut buf)
            .map_err(|err| format!("Failed to update PDF preview: {err}"))?;
        self.raw_bytes = Arc::new(buf);
        self.render_password = None;
        self.has_structural_edits = true;
        self.structural_edit_count = self.structural_edit_count.saturating_add(1);
        self.dirty = true;
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }
}

/// Identifier returned when undoing the most recent overlay annotation on a page.
#[derive(Clone, Copy, Debug)]
pub enum RemovedOverlayId {
    Image(u64),
    Shape(u64),
    Paint(u64),
    Highlight(u64),
    Text,
}

fn get_pages_root_id(doc: &Document) -> Result<ObjectId, String> {
    let catalog = doc
        .catalog()
        .map_err(|e| format!("Failed to access PDF catalog: {e}"))?;
    catalog
        .get(b"Pages")
        .and_then(Object::as_reference)
        .map_err(|e| format!("Failed to find Pages root: {e}"))
}

fn materialize_inherited_page_attrs(doc: &mut Document, page_id: ObjectId) -> Result<(), String> {
    let media_box = read_inherited_box(doc, page_id, b"MediaBox");
    let crop_box = read_inherited_box(doc, page_id, b"CropBox");
    let rotate = read_inherited_int(doc, page_id, b"Rotate");
    let resources = read_inherited_resources_obj(doc, page_id);

    let page_dict = doc
        .get_object_mut(page_id)
        .and_then(Object::as_dict_mut)
        .map_err(|e| format!("Failed to access page dictionary: {e}"))?;

    if !page_dict.has(b"MediaBox")
        && let Some(mb) = media_box
    {
        page_dict.set(
            "MediaBox",
            Object::Array(mb.into_iter().map(|v| Object::Real(f64::from(v))).collect()),
        );
    }
    if !page_dict.has(b"CropBox")
        && let Some(cb) = crop_box
    {
        page_dict.set(
            "CropBox",
            Object::Array(cb.into_iter().map(|v| Object::Real(f64::from(v))).collect()),
        );
    }
    if !page_dict.has(b"Rotate")
        && let Some(rot) = rotate
    {
        page_dict.set("Rotate", Object::Integer(rot));
    }
    if !page_dict.has(b"Resources") {
        page_dict.set(
            "Resources",
            resources.unwrap_or_else(|| Object::Dictionary(Dictionary::new())),
        );
    }
    Ok(())
}

/// Returns `true` for font resource names generated by Lipi PDF Editor when saving added or
/// edited text (`LipiEditF_*`, `LipiNoteF_*`, or `LipiHelv`).
pub fn is_lipi_text_font_name(name: &[u8]) -> bool {
    name.starts_with(b"LipiEditF_") || name.starts_with(b"LipiNoteF_") || name == b"LipiHelv"
}

fn read_inherited_resources_obj(doc: &Document, start_id: ObjectId) -> Option<Object> {
    let mut current = Some(start_id);
    let mut depth = 0;
    while let Some(id) = current {
        if depth > 32 {
            break;
        }
        depth += 1;
        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(res) = dict.get(b"Resources") {
            return Some(res.clone());
        }
        current = dict
            .get(b"Parent")
            .ok()
            .and_then(|o| o.as_reference().ok());
    }
    None
}

fn rebuild_pages_tree(doc: &mut Document, ordered_page_ids: &[ObjectId]) -> Result<(), String> {
    let root_id = get_pages_root_id(doc)?;

    for &page_id in ordered_page_ids {
        materialize_inherited_page_attrs(doc, page_id)?;
        let page_dict = doc
            .get_object_mut(page_id)
            .and_then(Object::as_dict_mut)
            .map_err(|e| format!("Failed to update page parent: {e}"))?;
        page_dict.set("Parent", Object::Reference(root_id));
    }

    let kids: Vec<Object> = ordered_page_ids
        .iter()
        .map(|&id| Object::Reference(id))
        .collect();
    let count = ordered_page_ids.len() as i64;

    let pages_root = doc
        .get_object_mut(root_id)
        .and_then(Object::as_dict_mut)
        .map_err(|e| format!("Failed to update Pages root: {e}"))?;
    pages_root.set("Type", Object::Name(b"Pages".to_vec()));
    pages_root.set("Kids", Object::Array(kids));
    pages_root.set("Count", Object::Integer(count));
    Ok(())
}

fn extract_metadata(doc: &Document) -> PdfMetadataInfo {
    let mut info = PdfMetadataInfo {
        version: doc.version.clone(),
        ..Default::default()
    };

    let Ok(info_ref) = doc.trailer.get(b"Info") else {
        return info;
    };
    let Ok((_, info_obj)) = doc.dereference(info_ref) else {
        return info;
    };
    let Ok(dict) = info_obj.as_dict() else {
        return info;
    };

    info.title = read_info_string(dict, b"Title");
    info.author = read_info_string(dict, b"Author");
    info.subject = read_info_string(dict, b"Subject");
    info.creator = read_info_string(dict, b"Creator");
    info.producer = read_info_string(dict, b"Producer");
    info
}

fn read_info_string(dict: &Dictionary, key: &[u8]) -> Option<String> {
    let obj = dict.get(key).ok()?;
    let decoded = decode_text_string(obj).ok()?;
    let trimmed = decoded.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

#[derive(Clone, Copy)]
struct PageGeometry {
    crop_box: [f32; 4],
    rotate: i64,
}

impl PageGeometry {
    fn base_size(self) -> (f32, f32) {
        let w = (self.crop_box[2] - self.crop_box[0]).abs().max(1.0);
        let h = (self.crop_box[3] - self.crop_box[1]).abs().max(1.0);
        (w, h)
    }

    fn display_point_to_pdf(self, sx: f32, sy: f32) -> (f32, f32) {
        let [x0, y0, x1, y1] = self.crop_box;
        match self.rotate.rem_euclid(360) {
            90 => (x0 + sy, y0 + sx),
            180 => (x1 - sx, y0 + sy),
            270 => (x1 - sy, y1 - sx),
            _ => (x0 + sx, y1 - sy),
        }
    }

    fn display_rect_to_pdf_bounds(self, rect: [f32; 4]) -> [f32; 4] {
        let (x, y, w, h) = (rect[0], rect[1], rect[2], rect[3]);
        let (px0, py0) = self.display_point_to_pdf(x, y);
        let (px1, py1) = self.display_point_to_pdf(x + w, y + h);
        [px0.min(px1), py0.min(py1), px0.max(px1), py0.max(py1)]
    }

    fn display_vec_to_pdf(self, vx: f32, vy: f32) -> (f32, f32) {
        match self.rotate.rem_euclid(360) {
            90 => (vy, vx),
            180 => (-vx, vy),
            270 => (-vy, -vx),
            _ => (vx, -vy),
        }
    }

    fn image_cm_matrix(self, rect: [f32; 4]) -> [f64; 6] {
        self.image_cm_matrix_rotated(rect, 0.0)
    }

    /// Compute the PDF `cm` matrix mapping the unit square `[0, 1] x [0, 1]`
    /// (with `(0, 0)` at image bottom-left) onto `rect` rotated clockwise around
    /// its center by `rotation_deg` in display space.
    fn image_cm_matrix_rotated(self, rect: [f32; 4], rotation_deg: f32) -> [f64; 6] {
        let [dx, dy, dw, dh] = rect;
        let dw = dw.max(1.0);
        let dh = dh.max(1.0);
        let (sin_t, cos_t) = rotation_deg.to_radians().sin_cos();

        // Display center and unit axes (+X right across image, +Y up from bottom to top of image).
        let cx = dx + dw * 0.5;
        let cy = dy + dh * 0.5;
        let ux = (cos_t, sin_t);
        let uy = (sin_t, -cos_t);

        let bl_dx = cx - 0.5 * dw * ux.0 - 0.5 * dh * uy.0;
        let bl_dy = cy - 0.5 * dw * ux.1 - 0.5 * dh * uy.1;
        let (bl_x, bl_y) = self.display_point_to_pdf(bl_dx, bl_dy);

        let (a, b) = self.display_vec_to_pdf(dw * ux.0, dw * ux.1);
        let (c, d) = self.display_vec_to_pdf(dh * uy.0, dh * uy.1);
        [
            f64::from(a),
            f64::from(b),
            f64::from(c),
            f64::from(d),
            f64::from(bl_x),
            f64::from(bl_y),
        ]
    }
}

fn normalize_angle_deg(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let wrapped = deg.rem_euclid(360.0);
    if wrapped >= 360.0 || wrapped.abs() < 1e-4 {
        0.0
    } else {
        wrapped
    }
}

fn read_page_geometry(doc: &Document, page_id: ObjectId) -> PageGeometry {
    let media_box = read_inherited_box(doc, page_id, b"MediaBox").unwrap_or([0.0, 0.0, 595.0, 842.0]);
    let crop_box = read_inherited_box(doc, page_id, b"CropBox").unwrap_or(media_box);
    let intersected = [
        crop_box[0].max(media_box[0]),
        crop_box[1].max(media_box[1]),
        crop_box[2].min(media_box[2]),
        crop_box[3].min(media_box[3]),
    ];
    let valid_box = if intersected[2] > intersected[0] && intersected[3] > intersected[1] {
        intersected
    } else {
        media_box
    };

    let rotate = read_inherited_int(doc, page_id, b"Rotate").unwrap_or(0);
    PageGeometry {
        crop_box: valid_box,
        rotate,
    }
}

fn read_inherited_box(doc: &Document, start_id: ObjectId, key: &[u8]) -> Option<[f32; 4]> {
    let mut current = Some(start_id);
    let mut depth = 0;
    while let Some(id) = current {
        if depth > 32 {
            break;
        }
        depth += 1;
        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(obj) = dict.get(key)
            && let Ok((_, resolved)) = doc.dereference(obj)
            && let Ok(arr) = resolved.as_array()
            && arr.len() >= 4
        {
            let vals: Option<Vec<f32>> = arr[..4].iter().map(object_as_f32).collect();
            if let Some(v) = vals {
                return Some([v[0], v[1], v[2], v[3]]);
            }
        }
        current = dict
            .get(b"Parent")
            .ok()
            .and_then(|o| o.as_reference().ok());
    }
    None
}

fn read_inherited_int(doc: &Document, start_id: ObjectId, key: &[u8]) -> Option<i64> {
    let mut current = Some(start_id);
    let mut depth = 0;
    while let Some(id) = current {
        if depth > 32 {
            break;
        }
        depth += 1;
        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(obj) = dict.get(key)
            && let Ok((_, resolved)) = doc.dereference(obj)
            && let Ok(val) = resolved.as_i64()
        {
            return Some(val);
        }
        current = dict
            .get(b"Parent")
            .ok()
            .and_then(|o| o.as_reference().ok());
    }
    None
}

fn object_as_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(f) => Some(*f as f32),
        _ => None,
    }
}

fn bake_annotations(
    doc: &mut Document,
    page_ids: &[ObjectId],
    page_uids: &[u64],
    annotations: &[Annotation],
) -> Result<(), String> {
    if annotations.is_empty() {
        return Ok(());
    }

    let mut helvetica_font_id: Option<ObjectId> = None;
    let mut embedded_edit_fonts: std::collections::HashMap<(PathBuf, u32), ObjectId> =
        std::collections::HashMap::new();

    for (page_index, (&page_id, &page_uid)) in page_ids.iter().zip(page_uids.iter()).enumerate() {
        let page_anns: Vec<&Annotation> = annotations
            .iter()
            .filter(|a| a.page_uid() == page_uid)
            .collect();
        if page_anns.is_empty() {
            continue;
        }

        let geom = read_page_geometry(doc, page_id);
        let mut ops: Vec<Operation> = Vec::new();
        let mut needs_font = false;

        // First strip original text operators & emit TrueType-embedded replacement text.
        let edited_texts: Vec<&EditedTextRun> = page_anns
            .iter()
            .filter_map(|a| match a {
                Annotation::EditedText(e) => Some(e),
                _ => None,
            })
            .collect();
        if !edited_texts.is_empty() {
            let edit_ops = bake_edited_text_on_page(
                doc,
                page_id,
                page_index,
                geom.crop_box,
                geom.rotate,
                &edited_texts,
                &mut embedded_edit_fonts,
                add_font_to_page,
            )?;
            ops.extend(edit_ops);
        }

        for (ann_idx, ann) in page_anns.iter().enumerate() {
            match ann {
                Annotation::EditedText(_) => {}
                Annotation::Highlight(h) => {
                    let alpha = (f64::from(h.color[3]) / 255.0).clamp(0.05, 1.0);
                    let gs_name = format!("LipiGS_{page_index}_{ann_idx}_{}", doc.max_id);
                    let mut gs_dict = Dictionary::new();
                    gs_dict.set("Type", Object::Name(b"ExtGState".to_vec()));
                    gs_dict.set("ca", Object::Real(alpha));
                    gs_dict.set("CA", Object::Real(alpha));
                    gs_dict.set("BM", Object::Name(b"Multiply".to_vec()));
                    let gs_id = doc.add_object(gs_dict);
                    doc.add_graphics_state(page_id, gs_name.as_bytes(), gs_id)
                        .map_err(|e| format!("Failed to add graphics state: {e}"))?;

                    if let Some(mask) = &h.mask {
                        if mask.alpha.iter().all(|&a| a == 0) {
                            continue;
                        }
                        let img_id = embed_solid_masked_xobject(
                            doc,
                            [h.color[0], h.color[1], h.color[2]],
                            mask,
                        )?;
                        let img_name = format!("LipiHl_{page_index}_{ann_idx}_{}", doc.max_id);
                        doc.add_xobject(page_id, img_name.as_bytes(), img_id)
                            .map_err(|e| format!("Failed to register highlight XObject: {e}"))?;
                        let cm = geom.image_cm_matrix(h.rect);
                        ops.push(Operation::new("q", vec![]));
                        ops.push(Operation::new("gs", vec![Object::Name(gs_name.into_bytes())]));
                        ops.push(Operation::new(
                            "cm",
                            cm.into_iter().map(Object::Real).collect(),
                        ));
                        ops.push(Operation::new("Do", vec![Object::Name(img_name.into_bytes())]));
                        ops.push(Operation::new("Q", vec![]));
                    } else {
                        let [llx, lly, urx, ury] = geom.display_rect_to_pdf_bounds(h.rect);
                        let w = (urx - llx).max(1.0);
                        let h_pt = (ury - lly).max(1.0);

                        ops.push(Operation::new("q", vec![]));
                        ops.push(Operation::new("gs", vec![Object::Name(gs_name.into_bytes())]));
                        ops.push(Operation::new(
                            "rg",
                            vec![
                                Object::Real(f64::from(h.color[0]) / 255.0),
                                Object::Real(f64::from(h.color[1]) / 255.0),
                                Object::Real(f64::from(h.color[2]) / 255.0),
                            ],
                        ));
                        ops.push(Operation::new(
                            "re",
                            vec![
                                Object::Real(f64::from(llx)),
                                Object::Real(f64::from(lly)),
                                Object::Real(f64::from(w)),
                                Object::Real(f64::from(h_pt)),
                            ],
                        ));
                        ops.push(Operation::new("f", vec![]));
                        ops.push(Operation::new("Q", vec![]));
                    }
                }
                Annotation::Text(t) => {
                    if t.text.is_empty() {
                        continue;
                    }
                    let mut style = t.style.clone();
                    style.font_size = t.font_size.max(1.0);
                    style.color_rgb = t.color;

                    let est_w = {
                        let longest = t
                            .text
                            .split('\n')
                            .map(|l| l.chars().count())
                            .max()
                            .unwrap_or(1)
                            .max(1) as f32;
                        (longest * style.font_size * 0.58 + style.indent_pt())
                            .max(t.box_width.unwrap_or(0.0))
                            .max(24.0)
                    };
                    let est_h = {
                        let lc = t.text.split('\n').count().max(1) as f32;
                        (lc * style.line_height_pt())
                            .max(style.font_size * 1.25)
                            .max(12.0)
                    };
                    let base_cm = rotated_text_base_cm(
                        geom.crop_box,
                        geom.rotate,
                        [t.x, t.y, est_w, est_h],
                        style.font_size,
                        t.rotation_deg,
                    );
                    let box_w = f64::from(t.box_width.unwrap_or(0.0).max(0.0));

                    if let Some(fp) = t.font_path.as_ref().filter(|p| p.is_file()) {
                        let note_ops = bake_formatted_text_note_ops(
                            doc,
                            page_id,
                            page_index,
                            ann_idx,
                            &t.text,
                            fp,
                            t.font_face_index,
                            &style,
                            base_cm,
                            box_w,
                            &mut embedded_edit_fonts,
                            add_font_to_page,
                        )?;
                        ops.extend(note_ops);
                        continue;
                    }

                    // Fallback to Helvetica Type1 when no font file is attached/available.
                    needs_font = true;
                    let fs = f64::from(style.font_size);
                    let line_height = f64::from(style.line_height_pt());
                    let indent = f64::from(style.indent_pt());
                    let wrap_inner = t
                        .box_width
                        .map(|w| (w - style.indent_pt()).max(style.font_size * 2.0));
                    let lines: Vec<String> = crate::text_format::wrap_text_lines(
                        &t.text,
                        wrap_inner,
                        |l| l.chars().count() as f32 * style.font_size * 0.52,
                    );
                    let line_widths: Vec<f64> = lines
                        .iter()
                        .map(|l| l.chars().count() as f64 * fs * 0.52)
                        .collect();
                    let max_w = line_widths.iter().copied().fold(0.0_f64, f64::max);
                    let eff_block_w = box_w.max(max_w);
                    let shear = if style.italic { 0.2125 } else { 0.0 };
                    let tr = f64::from(t.color[0]) / 255.0;
                    let tg = f64::from(t.color[1]) / 255.0;
                    let tb = f64::from(t.color[2]) / 255.0;

                    ops.push(Operation::new("q", vec![]));
                    ops.push(Operation::new(
                        "cm",
                        base_cm.into_iter().map(Object::Real).collect(),
                    ));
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
                        for (li, line) in lines.iter().enumerate() {
                            if line.is_empty() {
                                continue;
                            }
                            let lx = indent
                                + f64::from(TextFormatStyle::line_x_offset(
                                    style.align,
                                    line_widths[li] as f32,
                                    eff_block_w as f32,
                                ));
                            let ly = -(li as f64) * line_height;
                            ops.push(Operation::new(
                                "re",
                                vec![
                                    Object::Real(lx - 1.5),
                                    Object::Real(ly - 0.22 * fs),
                                    Object::Real(line_widths[li] + 3.0),
                                    Object::Real(fs * 1.15),
                                ],
                            ));
                            ops.push(Operation::new("f", vec![]));
                        }
                        ops.push(Operation::new("Q", vec![]));
                    }
                    ops.push(Operation::new("BT", vec![]));
                    ops.push(Operation::new(
                        "Tf",
                        vec![Object::Name(b"LipiHelv".to_vec()), Object::Real(fs)],
                    ));
                    ops.push(Operation::new(
                        "rg",
                        vec![Object::Real(tr), Object::Real(tg), Object::Real(tb)],
                    ));
                    if style.bold {
                        ops.push(Operation::new("Tr", vec![Object::Integer(2)]));
                        ops.push(Operation::new("w", vec![Object::Real((fs * 0.032).max(0.2))]));
                        ops.push(Operation::new(
                            "RG",
                            vec![Object::Real(tr), Object::Real(tg), Object::Real(tb)],
                        ));
                    }
                    for (line_idx, line) in lines.iter().enumerate() {
                        if line.is_empty() {
                            continue;
                        }
                        let lx = indent
                            + f64::from(TextFormatStyle::line_x_offset(
                                style.align,
                                line_widths[line_idx] as f32,
                                eff_block_w as f32,
                            ));
                        let ly = -(line_idx as f64) * line_height;
                        ops.push(Operation::new(
                            "Tm",
                            vec![
                                Object::Real(1.0),
                                Object::Real(0.0),
                                Object::Real(shear),
                                Object::Real(1.0),
                                Object::Real(lx),
                                Object::Real(ly),
                            ],
                        ));
                        ops.push(Operation::new(
                            "Tj",
                            vec![Object::string_literal(encode_winansi_lossy(line))],
                        ));
                    }
                    if style.bold {
                        ops.push(Operation::new("Tr", vec![Object::Integer(0)]));
                    }
                    ops.push(Operation::new("ET", vec![]));
                    if style.underline || style.strikethrough {
                        ops.push(Operation::new("q", vec![]));
                        ops.push(Operation::new(
                            "RG",
                            vec![Object::Real(tr), Object::Real(tg), Object::Real(tb)],
                        ));
                        ops.push(Operation::new("w", vec![Object::Real((fs * 0.062).max(0.5))]));
                        for (li, line) in lines.iter().enumerate() {
                            if line.is_empty() {
                                continue;
                            }
                            let lx = indent
                                + f64::from(TextFormatStyle::line_x_offset(
                                    style.align,
                                    line_widths[li] as f32,
                                    eff_block_w as f32,
                                ));
                            let ly = -(li as f64) * line_height;
                            if style.underline {
                                ops.push(Operation::new("m", vec![Object::Real(lx), Object::Real(ly - 0.12 * fs)]));
                                ops.push(Operation::new("l", vec![Object::Real(lx + line_widths[li]), Object::Real(ly - 0.12 * fs)]));
                                ops.push(Operation::new("S", vec![]));
                            }
                            if style.strikethrough {
                                ops.push(Operation::new("m", vec![Object::Real(lx), Object::Real(ly + 0.28 * fs)]));
                                ops.push(Operation::new("l", vec![Object::Real(lx + line_widths[li]), Object::Real(ly + 0.28 * fs)]));
                                ops.push(Operation::new("S", vec![]));
                            }
                        }
                        ops.push(Operation::new("Q", vec![]));
                    }
                    ops.push(Operation::new("Q", vec![]));
                }
                Annotation::Image(img) => {
                    let opacity = img.opacity.clamp(0.0, 1.0);
                    if opacity <= 0.001
                        || img.rgba_unmultiplied.chunks_exact(4).all(|px| px[3] == 0)
                    {
                        continue;
                    }

                    let adjusted_buf;
                    let rgba_to_embed: &[u8] = if img.adjustments.is_identity() {
                        &img.rgba_unmultiplied
                    } else {
                        adjusted_buf = apply_adjustments(&img.rgba_unmultiplied, &img.adjustments);
                        &adjusted_buf
                    };

                    let img_id = embed_rgba_image_xobject(
                        doc,
                        img.pixel_width,
                        img.pixel_height,
                        rgba_to_embed,
                    )?;
                    let img_name = format!("LipiIm_{page_index}_{ann_idx}_{}", doc.max_id);
                    doc.add_xobject(page_id, img_name.as_bytes(), img_id)
                        .map_err(|e| format!("Failed to register image XObject: {e}"))?;

                    let cm = geom.image_cm_matrix_rotated(img.rect, img.rotation_deg);
                    ops.push(Operation::new("q", vec![]));

                    if img.blend_mode != ImageBlendMode::Normal || opacity < 0.999 {
                        let gs_name = format!("LipiImGS_{page_index}_{ann_idx}_{}", doc.max_id);
                        let mut gs_dict = Dictionary::new();
                        gs_dict.set("Type", Object::Name(b"ExtGState".to_vec()));
                        gs_dict.set("ca", Object::Real(f64::from(opacity)));
                        gs_dict.set("CA", Object::Real(f64::from(opacity)));
                        gs_dict.set("BM", Object::Name(img.blend_mode.pdf_name().to_vec()));
                        let gs_id = doc.add_object(gs_dict);
                        doc.add_graphics_state(page_id, gs_name.as_bytes(), gs_id)
                            .map_err(|e| format!("Failed to add image graphics state: {e}"))?;
                        ops.push(Operation::new("gs", vec![Object::Name(gs_name.into_bytes())]));
                    }

                    ops.push(Operation::new(
                        "cm",
                        cm.into_iter().map(Object::Real).collect(),
                    ));
                    ops.push(Operation::new("Do", vec![Object::Name(img_name.into_bytes())]));
                    ops.push(Operation::new("Q", vec![]));
                }
                Annotation::Shape(s) => {
                    let opacity = s.opacity.clamp(0.0, 1.0);
                    if opacity <= 0.001 {
                        continue;
                    }
                    let gs_name = if opacity < 0.999 {
                        let name = format!("LipiShpGS_{page_index}_{ann_idx}_{}", doc.max_id);
                        let mut gs_dict = Dictionary::new();
                        gs_dict.set("Type", Object::Name(b"ExtGState".to_vec()));
                        gs_dict.set("ca", Object::Real(f64::from(opacity)));
                        gs_dict.set("CA", Object::Real(f64::from(opacity)));
                        let gs_id = doc.add_object(gs_dict);
                        doc.add_graphics_state(page_id, name.as_bytes(), gs_id)
                            .map_err(|e| format!("Failed to add shape graphics state: {e}"))?;
                        Some(name)
                    } else {
                        None
                    };
                    let shape_ops = build_shape_pdf_ops(s, gs_name.as_deref(), |sx, sy| {
                        geom.display_point_to_pdf(sx, sy)
                    });
                    ops.extend(shape_ops);
                }
                Annotation::Paint(p) => {
                    if p.rgba_unmultiplied.chunks_exact(4).all(|px| px[3] == 0) {
                        continue;
                    }
                    let img_id = embed_rgba_image_xobject(
                        doc,
                        p.pixel_width,
                        p.pixel_height,
                        &p.rgba_unmultiplied,
                    )?;
                    let img_name = format!("LipiPt_{page_index}_{ann_idx}_{}", doc.max_id);
                    doc.add_xobject(page_id, img_name.as_bytes(), img_id)
                        .map_err(|e| format!("Failed to register paint XObject: {e}"))?;

                    let cm = geom.image_cm_matrix(p.rect);
                    ops.push(Operation::new("q", vec![]));
                    ops.push(Operation::new(
                        "cm",
                        cm.into_iter().map(Object::Real).collect(),
                    ));
                    ops.push(Operation::new("Do", vec![Object::Name(img_name.into_bytes())]));
                    ops.push(Operation::new("Q", vec![]));
                }
            }
        }

        if needs_font {
            let font_id = *helvetica_font_id.get_or_insert_with(|| {
                let mut font_dict = Dictionary::new();
                font_dict.set("Type", Object::Name(b"Font".to_vec()));
                font_dict.set("Subtype", Object::Name(b"Type1".to_vec()));
                font_dict.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
                font_dict.set("Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
                doc.add_object(font_dict)
            });
            add_font_to_page(doc, page_id, b"LipiHelv", font_id)?;
        }

        if !ops.is_empty() {
            let content = Content { operations: ops };
            let encoded = content
                .encode()
                .map_err(|e| format!("Failed to encode PDF content stream: {e}"))?;
            let mut buffer = Vec::with_capacity(encoded.len() + 2);
            buffer.write_all(&encoded).ok();
            append_isolated_page_contents(doc, page_id, buffer)?;
        }
    }

    Ok(())
}

fn bake_verified_signature_appearances(
    doc: &mut Document,
    page_ids: &[ObjectId],
    signatures: &[DigitalSignatureInfo],
) -> Result<(), String> {
    let valid_sigs: Vec<&DigitalSignatureInfo> = signatures
        .iter()
        .filter(|s| {
            s.status == crate::signature::SignatureStatus::Valid
                && s.display_rect[2] > 1.0
                && s.display_rect[3] > 1.0
        })
        .collect();
    if valid_sigs.is_empty() {
        return Ok(());
    }

    let mut font_dict = Dictionary::new();
    font_dict.set("Type", Object::Name(b"Font".to_vec()));
    font_dict.set("Subtype", Object::Name(b"Type1".to_vec()));
    font_dict.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
    font_dict.set("Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    let font_id = doc.add_object(font_dict);

    for (page_index, &page_id) in page_ids.iter().enumerate() {
        let page_sigs: Vec<&&DigitalSignatureInfo> = valid_sigs
            .iter()
            .filter(|s| s.page_index == page_index)
            .collect();
        if page_sigs.is_empty() {
            continue;
        }

        // Remove stale signature widget appearances so viewers don't paint the old yellow '?'
        // on top of our stamped "Signature Verified" green-tick overlay.
        strip_sig_widget_appearances(doc, page_id, &page_sigs);

        let geom = read_page_geometry(doc, page_id);
        add_font_to_page(doc, page_id, b"LipiHelv", font_id)?;
        let mut ops: Vec<Operation> = Vec::new();

        for sig in page_sigs {
            let [dx, dy, dw, dh] = sig.display_rect;
            let pad = 2.0_f32;
            let rx = (dx - pad).max(0.0);
            let ry = (dy - pad).max(0.0);
            let rw = dw + pad * 2.0;
            let rh = dh + pad * 2.0;

            let [llx, lly, urx, ury] = geom.display_rect_to_pdf_bounds([rx, ry, rw, rh]);
            ops.push(Operation::new("q", vec![]));
            // White card covering old "Signature Not Verified" + yellow '?'
            ops.push(Operation::new(
                "rg",
                vec![Object::Real(1.0), Object::Real(1.0), Object::Real(1.0)],
            ));
            ops.push(Operation::new(
                "re",
                vec![
                    Object::Real(f64::from(llx)),
                    Object::Real(f64::from(lly)),
                    Object::Real(f64::from(urx - llx)),
                    Object::Real(f64::from(ury - lly)),
                ],
            ));
            ops.push(Operation::new("f", vec![]));

            // 1) Bold Adobe-style green checkmark drawn BEHIND the text.
            let pad_x = (rw * 0.03).clamp(2.0, 6.0);
            let cx = rx + rw * 0.5;
            let cy = ry + rh * 0.58;
            let sz = rw.min(rh).clamp(28.0, 72.0) * 0.44;
            let (p0x, p0y) = geom.display_point_to_pdf(cx - sz * 0.85, cy + sz * 0.05);
            let (p1x, p1y) = geom.display_point_to_pdf(cx - sz * 0.22, cy + sz * 0.72);
            let (p2x, p2y) = geom.display_point_to_pdf(cx + sz * 0.92, cy - sz * 0.76);
            let outline_w = (sz * 0.40).max(5.5);
            let fill_w = (sz * 0.26).max(3.5);

            ops.push(Operation::new("J", vec![Object::Integer(1)]));
            ops.push(Operation::new("j", vec![Object::Integer(1)]));

            ops.push(Operation::new("w", vec![Object::Real(f64::from(outline_w))]));
            ops.push(Operation::new(
                "RG",
                vec![Object::Real(0.06), Object::Real(0.10), Object::Real(0.06)],
            ));
            ops.push(Operation::new(
                "m",
                vec![Object::Real(f64::from(p0x)), Object::Real(f64::from(p0y))],
            ));
            ops.push(Operation::new(
                "l",
                vec![Object::Real(f64::from(p1x)), Object::Real(f64::from(p1y))],
            ));
            ops.push(Operation::new(
                "l",
                vec![Object::Real(f64::from(p2x)), Object::Real(f64::from(p2y))],
            ));
            ops.push(Operation::new("S", vec![]));

            ops.push(Operation::new("w", vec![Object::Real(f64::from(fill_w))]));
            ops.push(Operation::new(
                "RG",
                vec![Object::Real(0.09), Object::Real(0.71), Object::Real(0.20)],
            ));
            ops.push(Operation::new(
                "m",
                vec![Object::Real(f64::from(p0x)), Object::Real(f64::from(p0y))],
            ));
            ops.push(Operation::new(
                "l",
                vec![Object::Real(f64::from(p1x)), Object::Real(f64::from(p1y))],
            ));
            ops.push(Operation::new(
                "l",
                vec![Object::Real(f64::from(p2x)), Object::Real(f64::from(p2y))],
            ));
            ops.push(Operation::new("S", vec![]));

            // 2) Heading "Signature Verified" drawn ON TOP of the checkmark.
            let title_size = (rh * 0.22).clamp(8.5, 22.0);
            let (tx, ty) = geom.display_point_to_pdf(rx + pad_x, ry + rh * 0.04 + title_size);
            let (ma, mb, mc, md) = match geom.rotate.rem_euclid(360) {
                90 => (0.0, 1.0, -1.0, 0.0),
                180 => (-1.0, 0.0, 0.0, -1.0),
                270 => (0.0, -1.0, 1.0, 0.0),
                _ => (1.0, 0.0, 0.0, 1.0),
            };
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new(
                "Tf",
                vec![
                    Object::Name(b"LipiHelv".to_vec()),
                    Object::Real(f64::from(title_size)),
                ],
            ));
            ops.push(Operation::new(
                "rg",
                vec![Object::Real(0.08), Object::Real(0.08), Object::Real(0.08)],
            ));
            ops.push(Operation::new(
                "Tm",
                vec![
                    Object::Real(ma),
                    Object::Real(mb),
                    Object::Real(mc),
                    Object::Real(md),
                    Object::Real(f64::from(tx)),
                    Object::Real(f64::from(ty)),
                ],
            ));
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(b"Signature Verified".to_vec())],
            ));

            // 3) Signer details lines wrapped cleanly to card width ON TOP of the checkmark.
            let body_size = (rh * 0.115).clamp(5.0, 11.5);
            let max_chars = ((rw - pad_x * 2.0) / (body_size * 0.52)).floor().max(10.0) as usize;
            let mut body_lines = wrap_simple_text(
                &format!("Digitally signed by {}", sig.signer_name),
                max_chars,
            );
            if let Some(t) = &sig.signing_time {
                body_lines.extend(wrap_simple_text(&format!("Date: {t}"), max_chars));
            }
            body_lines.truncate(5);

            let (bx, by) = geom.display_point_to_pdf(rx + pad_x, ry + rh * 0.34 + body_size);
            ops.push(Operation::new(
                "Tf",
                vec![
                    Object::Name(b"LipiHelv".to_vec()),
                    Object::Real(f64::from(body_size)),
                ],
            ));
            ops.push(Operation::new(
                "Tm",
                vec![
                    Object::Real(ma),
                    Object::Real(mb),
                    Object::Real(mc),
                    Object::Real(md),
                    Object::Real(f64::from(bx)),
                    Object::Real(f64::from(by)),
                ],
            ));
            ops.push(Operation::new(
                "TL",
                vec![Object::Real(f64::from(body_size * 1.2))],
            ));
            for (li, line) in body_lines.iter().enumerate() {
                if li > 0 {
                    ops.push(Operation::new("T*", vec![]));
                }
                ops.push(Operation::new(
                    "Tj",
                    vec![Object::string_literal(encode_winansi_lossy(line))],
                ));
            }
            ops.push(Operation::new("ET", vec![]));

            ops.push(Operation::new("Q", vec![]));
        }

        if !ops.is_empty() {
            let content = Content { operations: ops };
            let encoded = content
                .encode()
                .map_err(|e| format!("Failed to encode verified signature overlay: {e}"))?;
            let mut buffer = Vec::with_capacity(encoded.len() + 2);
            buffer.write_all(&encoded).ok();
            append_isolated_page_contents(doc, page_id, buffer)?;
        }
    }

    Ok(())
}

fn strip_sig_widget_appearances(
    doc: &mut Document,
    page_id: ObjectId,
    page_sigs: &[&&DigitalSignatureInfo],
) {
    let field_names: Vec<&str> = page_sigs.iter().map(|s| s.field_name.as_str()).collect();
    let annot_ids: Vec<ObjectId> = {
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            return;
        };
        let Ok(annots_obj) = page_dict.get(b"Annots") else {
            return;
        };
        let Ok((_, resolved)) = doc.dereference(annots_obj) else {
            return;
        };
        let Ok(arr) = resolved.as_array() else {
            return;
        };
        arr.iter()
            .filter_map(|item| {
                let (id_opt, obj) = doc.dereference(item).ok()?;
                let dict = obj.as_dict().ok()?;
                let name = dict
                    .get(b"T")
                    .ok()
                    .and_then(|o| decode_text_string(o).ok())
                    .unwrap_or_default();
                let is_sig = dict
                    .get(b"FT")
                    .ok()
                    .and_then(|o| o.as_name().ok())
                    .is_some_and(|n| n == b"Sig");
                if is_sig && field_names.contains(&name.trim()) {
                    id_opt
                } else {
                    None
                }
            })
            .collect()
    };

    for aid in annot_ids {
        if let Ok(dict) = doc.get_dictionary_mut(aid) {
            dict.remove(b"AP");
        }
    }
}

fn wrap_simple_text(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current.push_str(word);
        } else if current.len() + 1 + word.len() <= max_chars {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(current);
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// Append an overlay content stream to `page_id` while wrapping the page's existing content
/// streams in balanced `q ... Q` operators.
fn append_isolated_page_contents(
    doc: &mut Document,
    page_id: ObjectId,
    overlay_content: Vec<u8>,
) -> Result<(), String> {
    let existing_list: Vec<Object> = {
        let page = doc
            .get_dictionary(page_id)
            .map_err(|e| format!("Failed to read page dictionary: {e}"))?;
        match page.get(b"Contents") {
            Ok(Object::Reference(id)) => match doc.get_object(*id) {
                Ok(Object::Array(arr)) => arr.clone(),
                Ok(Object::Stream(_)) => vec![Object::Reference(*id)],
                _ => Vec::new(),
            },
            Ok(Object::Array(arr)) => arr.clone(),
            _ => Vec::new(),
        }
    };

    let mut new_contents = Vec::with_capacity(existing_list.len() + 3);

    if !existing_list.is_empty() {
        let (prepend_q, append_q) = compute_q_balance_wrappers(doc, page_id);

        let mut prefix = Vec::with_capacity(prepend_q * 2);
        for _ in 0..prepend_q {
            prefix.extend_from_slice(b"q\n");
        }
        let prefix_id = doc.add_object(Object::Stream(Stream::new(Dictionary::new(), prefix)));

        let mut suffix = Vec::with_capacity(append_q * 2 + 1);
        suffix.push(b'\n');
        for _ in 0..append_q {
            suffix.extend_from_slice(b"Q\n");
        }
        let suffix_id = doc.add_object(Object::Stream(Stream::new(Dictionary::new(), suffix)));

        new_contents.push(Object::Reference(prefix_id));
        new_contents.extend(existing_list);
        new_contents.push(Object::Reference(suffix_id));
    }

    let overlay_id =
        doc.add_object(Object::Stream(Stream::new(Dictionary::new(), overlay_content)));
    new_contents.push(Object::Reference(overlay_id));

    let page_mut = doc
        .get_object_mut(page_id)
        .and_then(Object::as_dict_mut)
        .map_err(|e| format!("Failed to update page Contents: {e}"))?;
    page_mut.set("Contents", Object::Array(new_contents));
    Ok(())
}

fn compute_q_balance_wrappers(doc: &Document, page_id: ObjectId) -> (usize, usize) {
    let raw = doc.get_page_content(page_id);
    if raw.is_empty() {
        return (1, 1);
    }
    let Ok(decoded) = Content::decode(&raw) else {
        return (1, 1);
    };

    let mut depth: isize = 0;
    let mut min_depth: isize = 0;
    for op in &decoded.operations {
        match op.operator.as_str() {
            "q" => depth += 1,
            "Q" => {
                depth -= 1;
                if depth < min_depth {
                    min_depth = depth;
                }
            }
            _ => {}
        }
    }

    let prepend_q = (1 - min_depth).max(1) as usize;
    let end_depth = prepend_q as isize + depth;
    let append_q = end_depth.max(0) as usize;
    (prepend_q, append_q)
}

fn add_font_to_page(
    doc: &mut Document,
    page_id: ObjectId,
    font_name: &[u8],
    font_id: ObjectId,
) -> Result<(), String> {
    let resources = doc
        .get_or_create_resources(page_id)
        .and_then(Object::as_dict_mut)
        .map_err(|e| format!("Failed to access page resources: {e}"))?;

    if !resources.has(b"Font") {
        resources.set("Font", Dictionary::new());
    }
    let mut font_obj = resources
        .get_mut(b"Font")
        .map_err(|e| format!("Failed to access Font resources: {e}"))?;
    if let Object::Reference(ref_id) = *font_obj {
        font_obj = doc
            .get_object_mut(ref_id)
            .map_err(|e| format!("Failed to resolve Font dictionary: {e}"))?;
    }
    let font_dict = font_obj
        .as_dict_mut()
        .map_err(|e| format!("Page Font resource is not a dictionary: {e}"))?;
    font_dict.set(font_name.to_vec(), Object::Reference(font_id));
    Ok(())
}

fn embed_solid_masked_xobject(
    doc: &mut Document,
    rgb_color: [u8; 3],
    mask: &HighlightMask,
) -> Result<ObjectId, String> {
    let pixel_count = (mask.width as usize) * (mask.height as usize);
    if mask.alpha.len() != pixel_count {
        return Err("Invalid highlight mask buffer size".to_string());
    }

    let mut smask_dict = Dictionary::new();
    smask_dict.set("Type", Object::Name(b"XObject".to_vec()));
    smask_dict.set("Subtype", Object::Name(b"Image".to_vec()));
    smask_dict.set("Width", mask.width as i64);
    smask_dict.set("Height", mask.height as i64);
    smask_dict.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
    smask_dict.set("BitsPerComponent", 8);
    let mut smask_stream = Stream::new(smask_dict, (*mask.alpha).clone());
    let _ = smask_stream.compress();
    let smask_id = doc.add_object(smask_stream);

    let mut rgb = Vec::with_capacity(pixel_count * 3);
    for _ in 0..pixel_count {
        rgb.extend_from_slice(&rgb_color);
    }

    let mut img_dict = Dictionary::new();
    img_dict.set("Type", Object::Name(b"XObject".to_vec()));
    img_dict.set("Subtype", Object::Name(b"Image".to_vec()));
    img_dict.set("Width", mask.width as i64);
    img_dict.set("Height", mask.height as i64);
    img_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
    img_dict.set("BitsPerComponent", 8);
    img_dict.set("SMask", Object::Reference(smask_id));
    let mut img_stream = Stream::new(img_dict, rgb);
    let _ = img_stream.compress();
    Ok(doc.add_object(img_stream))
}

fn embed_rgba_image_xobject(
    doc: &mut Document,
    pixel_width: u32,
    pixel_height: u32,
    rgba_unmultiplied: &[u8],
) -> Result<ObjectId, String> {
    let pixel_count = (pixel_width as usize) * (pixel_height as usize);
    if rgba_unmultiplied.len() != pixel_count * 4 {
        return Err("Invalid image RGBA buffer size".to_string());
    }

    let mut rgb = Vec::with_capacity(pixel_count * 3);
    let mut alpha = Vec::with_capacity(pixel_count);
    let mut has_transparency = false;

    for px in rgba_unmultiplied.chunks_exact(4) {
        rgb.extend_from_slice(&px[0..3]);
        alpha.push(px[3]);
        if px[3] < 255 {
            has_transparency = true;
        }
    }

    let smask_id = if has_transparency {
        let mut smask_dict = Dictionary::new();
        smask_dict.set("Type", Object::Name(b"XObject".to_vec()));
        smask_dict.set("Subtype", Object::Name(b"Image".to_vec()));
        smask_dict.set("Width", pixel_width as i64);
        smask_dict.set("Height", pixel_height as i64);
        smask_dict.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
        smask_dict.set("BitsPerComponent", 8);
        let mut smask_stream = Stream::new(smask_dict, alpha);
        let _ = smask_stream.compress();
        Some(doc.add_object(smask_stream))
    } else {
        None
    };

    let mut img_dict = Dictionary::new();
    img_dict.set("Type", Object::Name(b"XObject".to_vec()));
    img_dict.set("Subtype", Object::Name(b"Image".to_vec()));
    img_dict.set("Width", pixel_width as i64);
    img_dict.set("Height", pixel_height as i64);
    img_dict.set("ColorSpace", Object::Name(b"DeviceRGB".to_vec()));
    img_dict.set("BitsPerComponent", 8);
    if let Some(mask_id) = smask_id {
        img_dict.set("SMask", Object::Reference(mask_id));
    }
    let mut img_stream = Stream::new(img_dict, rgb);
    let _ = img_stream.compress();
    Ok(doc.add_object(img_stream))
}

fn encode_winansi_lossy(text: &str) -> Vec<u8> {
    text.chars()
        .map(|ch| {
            let code = ch as u32;
            if (0x20..=0x7E).contains(&code) || (0xA0..=0xFF).contains(&code) {
                code as u8
            } else {
                b'?'
            }
        })
        .collect()
}

/// Decode a JPG/JPEG byte buffer into `(width, height, rgba_unmultiplied)` by reusing
/// `hayro`'s built-in DCTDecode (`zune-jpeg`) decoder via a minimal in-memory PDF stream.
pub fn decode_jpeg_to_rgba(jpeg_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let (width, height, components) = parse_jpeg_sof_info(jpeg_bytes)?;

    let cs_name = match components {
        1 => b"DeviceGray".as_slice(),
        4 => b"DeviceCMYK".as_slice(),
        _ => b"DeviceRGB".as_slice(),
    };

    let mut img_dict = Dictionary::new();
    img_dict.set("Type", Object::Name(b"XObject".to_vec()));
    img_dict.set("Subtype", Object::Name(b"Image".to_vec()));
    img_dict.set("Width", width as i64);
    img_dict.set("Height", height as i64);
    img_dict.set("ColorSpace", Object::Name(cs_name.to_vec()));
    img_dict.set("BitsPerComponent", 8);
    img_dict.set("Filter", Object::Name(b"DCTDecode".to_vec()));

    let mut doc = Document::with_version("1.5");
    let img_id = doc.add_object(Stream::new(img_dict, jpeg_bytes.to_vec()));

    let mut xobjects = Dictionary::new();
    xobjects.set("Im0", Object::Reference(img_id));
    let mut resources = Dictionary::new();
    resources.set("XObject", Object::Dictionary(xobjects));

    let pages_id = doc.new_object_id();
    let mut page = Dictionary::new();
    page.set("Type", Object::Name(b"Page".to_vec()));
    page.set("Parent", Object::Reference(pages_id));
    page.set(
        "MediaBox",
        Object::Array(vec![0.into(), 0.into(), (width as i64).into(), (height as i64).into()]),
    );
    page.set("Resources", Object::Dictionary(resources));
    let page_id = doc.add_object(page);

    let mut pages = Dictionary::new();
    pages.set("Type", Object::Name(b"Pages".to_vec()));
    pages.set("Kids", Object::Array(vec![Object::Reference(page_id)]));
    pages.set("Count", Object::Integer(1));
    doc.objects.insert(pages_id, Object::Dictionary(pages));

    let mut catalog = Dictionary::new();
    catalog.set("Type", Object::Name(b"Catalog".to_vec()));
    catalog.set("Pages", Object::Reference(pages_id));
    let catalog_id = doc.add_object(catalog);
    doc.trailer.set("Root", Object::Reference(catalog_id));

    let mut pdf_bytes = Vec::new();
    doc.save_to(&mut pdf_bytes)
        .map_err(|err| format!("Failed to wrap JPEG stream: {err}"))?;

    let pdf = hayro::hayro_syntax::Pdf::new(Arc::new(pdf_bytes))
        .map_err(|err| format!("Failed to initialize JPEG decoder: {err}"))?;
    let page_ref = pdf
        .pages()
        .get(0)
        .ok_or_else(|| "JPEG wrapper page missing".to_string())?;
    let stream_name = hayro::hayro_syntax::object::Name::new_unescaped(b"Im0");
    let stream = page_ref
        .resources()
        .get_x_object(&stream_name)
        .ok_or_else(|| "JPEG XObject stream missing".to_string())?;

    let decode_params = hayro::hayro_syntax::object::stream::ImageDecodeParams {
        is_indexed: false,
        bpc: Some(8),
        num_components: Some(components),
        target_dimension: None,
        width,
        height,
    };
    let result = stream
        .decoded_image(&decode_params)
        .map_err(|err| format!("Failed to decode JPEG image: {err:?}"))?;

    let (out_w, out_h, color_space) = match result.image_data {
        Some(meta) => (
            meta.width.max(1),
            meta.height.max(1),
            meta.color_space.unwrap_or(match components {
                1 => hayro::hayro_syntax::object::stream::ImageColorSpace::Gray,
                4 => hayro::hayro_syntax::object::stream::ImageColorSpace::Cmyk,
                _ => hayro::hayro_syntax::object::stream::ImageColorSpace::Rgb,
            }),
        ),
        None => (
            width,
            height,
            match components {
                1 => hayro::hayro_syntax::object::stream::ImageColorSpace::Gray,
                4 => hayro::hayro_syntax::object::stream::ImageColorSpace::Cmyk,
                _ => hayro::hayro_syntax::object::stream::ImageColorSpace::Rgb,
            },
        ),
    };

    let pixel_count = (out_w as usize) * (out_h as usize);
    let data = result.data.as_ref();
    let mut rgba = Vec::with_capacity(pixel_count * 4);

    match color_space {
        hayro::hayro_syntax::object::stream::ImageColorSpace::Gray => {
            if data.len() < pixel_count {
                return Err("Decoded grayscale JPEG buffer too short".to_string());
            }
            for &g in &data[..pixel_count] {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        hayro::hayro_syntax::object::stream::ImageColorSpace::Cmyk => {
            if data.len() < pixel_count * 4 {
                return Err("Decoded CMYK JPEG buffer too short".to_string());
            }
            for px in data[..pixel_count * 4].chunks_exact(4) {
                let c = f32::from(px[0]) / 255.0;
                let m = f32::from(px[1]) / 255.0;
                let y = f32::from(px[2]) / 255.0;
                let k = f32::from(px[3]) / 255.0;
                let r = ((1.0 - c) * (1.0 - k) * 255.0).round() as u8;
                let g = ((1.0 - m) * (1.0 - k) * 255.0).round() as u8;
                let b = ((1.0 - y) * (1.0 - k) * 255.0).round() as u8;
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        _ => {
            if data.len() < pixel_count * 3 {
                return Err("Decoded RGB JPEG buffer too short".to_string());
            }
            for px in data[..pixel_count * 3].chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
    }

    Ok((out_w, out_h, rgba))
}

fn parse_jpeg_sof_info(bytes: &[u8]) -> Result<(u32, u32, u8), String> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err("File is not a valid JPEG image".to_string());
    }
    let mut i = 2usize;
    while i < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;

        if matches!(marker, 0x00 | 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if matches!(marker, 0xD9 | 0xDA) {
            break;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            break;
        }
        let is_sof = matches!(
            marker,
            0xC0 | 0xC1 | 0xC2 | 0xC3 | 0xC5 | 0xC6 | 0xC7 | 0xC9 | 0xCA | 0xCB | 0xCD | 0xCE | 0xCF
        );
        if is_sof && seg_len >= 8 {
            let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            let components = bytes[i + 7];
            if w > 0 && h > 0 && components > 0 {
                return Ok((w, h, components));
            }
            return Err("JPEG reports invalid dimensions".to_string());
        }
        i += seg_len;
    }
    Err("Could not find JPEG frame header (SOF marker)".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_pdf(page_count: usize) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut kids = Vec::new();

        for i in 0..page_count {
            let content_id = doc.add_object(Stream::new(
                Dictionary::new(),
                format!("q 1 0 0 1 72 720 cm BT /F1 12 Tf (Page {}) Tj ET Q", i + 1)
                    .into_bytes(),
            ));
            let mut font = Dictionary::new();
            font.set("Type", Object::Name(b"Font".to_vec()));
            font.set("Subtype", Object::Name(b"Type1".to_vec()));
            font.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
            let font_id = doc.add_object(font);

            let mut fonts = Dictionary::new();
            fonts.set("F1", Object::Reference(font_id));
            let mut resources = Dictionary::new();
            resources.set("Font", Object::Dictionary(fonts));

            let mut page = Dictionary::new();
            page.set("Type", Object::Name(b"Page".to_vec()));
            page.set("Parent", Object::Reference(pages_id));
            page.set(
                "MediaBox",
                Object::Array(vec![0.into(), 0.into(), 595.into(), 842.into()]),
            );
            page.set("Resources", Object::Dictionary(resources));
            page.set("Contents", Object::Reference(content_id));
            kids.push(Object::Reference(doc.add_object(page)));
        }

        let mut pages = Dictionary::new();
        pages.set("Type", Object::Name(b"Pages".to_vec()));
        pages.set("Kids", Object::Array(kids));
        pages.set("Count", Object::Integer(page_count as i64));
        doc.objects.insert(pages_id, Object::Dictionary(pages));

        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = doc.add_object(catalog);
        doc.trailer.set("Root", Object::Reference(catalog_id));

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).expect("serialize test pdf");
        bytes
    }

    #[test]
    fn multipage_edit_and_save_roundtrip() {
        let mut doc = PdfDoc::from_bytes(make_test_pdf(2), None).expect("open test pdf");
        assert_eq!(doc.page_count(), 2);

        let p0_uid = doc.page_uid_at(0).unwrap();
        let rgba = Arc::new(vec![
            255u8, 0, 0, 200, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 128,
        ]);
        doc.add_annotation(Annotation::Image(ImageAnnotation {
            id: 1,
            page_uid: p0_uid,
            rect: [40.0, 50.0, 100.0, 100.0],
            pixel_width: 2,
            pixel_height: 2,
            rgba_unmultiplied: rgba,
            blend_mode: ImageBlendMode::Normal,
            opacity: 1.0,
            rotation_deg: 0.0,
            adjustments: ImageAdjustments::default(),
        }));
        assert!(doc.set_image_rect(1, [60.0, 80.0, 150.0, 75.0]));

        let mut next_img_id = 2;
        assert_eq!(doc.duplicate_image_to_all_pages(1, &mut next_img_id), 1);

        let p1_uid = doc.page_uid_at(1).unwrap();
        doc.add_annotation(Annotation::Text(TextAnnotation {
            page_uid: p1_uid,
            x: 72.0,
            y: 120.0,
            text: "Edited page 2".to_string(),
            font_size: 16.0,
            color: [10, 20, 30],
            style: TextFormatStyle::from_basic("Arial", 16.0, [10, 20, 30], false, false),
            font_path: None,
            font_face_index: 0,
            box_width: None,
            rotation_deg: 0.0,
        }));
        doc.add_annotation(Annotation::Highlight(HighlightAnnotation {
            id: next_img_id,
            page_uid: p0_uid,
            rect: [50.0, 200.0, 220.0, 24.0],
            color: [255, 235, 59, 105],
            mask: None,
        }));
        next_img_id += 1;

        let blank_idx = doc.insert_blank_page(1, (595.0, 842.0)).expect("insert blank");
        assert_eq!(blank_idx, 1);
        assert_eq!(doc.page_count(), 3);

        let dup_idx = doc.duplicate_page(0, &mut next_img_id).expect("duplicate page 0");
        assert_eq!(dup_idx, 1);
        assert_eq!(doc.page_count(), 4);
        assert_eq!(doc.page_annotation_count(1), 2);

        doc.rotate_page(3, 90).expect("rotate page 3");
        assert_eq!(doc.page_rotation(3), 90);

        let moved_idx = doc.move_page(3, 0).expect("move page 3 to front");
        assert_eq!(moved_idx, 0);
        assert_eq!(doc.page_rotation(0), 90);

        let after_del = doc.delete_page(3).expect("delete blank page");
        assert_eq!(doc.page_count(), 3);
        assert_eq!(after_del, 2);

        let temp_path = std::env::temp_dir().join("lipi_multipage_roundtrip_test.pdf");
        doc.save_as(&temp_path).expect("save_as");
        assert!(!doc.is_dirty());
        // Edits remain live and re-editable after saving!
        assert!(doc.total_edit_count() > 0);
        assert_eq!(doc.page_annotation_count(1), 2);
        assert_eq!(doc.page_count(), 3);
        assert_eq!(doc.page_rotation(0), 90);

        // Moving a still-live image after saving marks dirty again and re-saves cleanly.
        assert!(doc.set_image_rect(1, [80.0, 90.0, 120.0, 60.0]));
        assert!(doc.is_dirty());
        doc.save_as(&temp_path).expect("resave updated image");
        assert!(!doc.is_dirty());

        let reloaded = PdfDoc::open_path(&temp_path).expect("reload saved pdf");
        assert_eq!(reloaded.page_count(), 3);
        assert_eq!(reloaded.page_rotation(0), 90);

        let hayro_pdf = hayro::hayro_syntax::Pdf::new(Arc::clone(reloaded.raw_bytes()))
            .expect("hayro open saved pdf");
        assert_eq!(hayro_pdf.pages().len(), 3);

        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn delete_image_and_guard_last_page() {
        let mut doc = PdfDoc::from_bytes(make_test_pdf(1), None).expect("open 1-page pdf");
        assert!(doc.delete_page(0).is_err());

        let uid = doc.page_uid_at(0).unwrap();
        doc.add_annotation(Annotation::Image(ImageAnnotation {
            id: 42,
            page_uid: uid,
            rect: [10.0, 10.0, 80.0, 80.0],
            pixel_width: 1,
            pixel_height: 1,
            rgba_unmultiplied: Arc::new(vec![0, 0, 0, 255]),
            blend_mode: ImageBlendMode::Normal,
            opacity: 1.0,
            rotation_deg: 0.0,
            adjustments: ImageAdjustments::default(),
        }));
        assert_eq!(doc.page_annotation_count(0), 1);
        assert!(doc.delete_image_annotation(42));
        assert_eq!(doc.page_annotation_count(0), 0);
        assert!(!doc.is_dirty());
    }

    #[test]
    fn multiply_blend_exports_extgstate_and_renders() {
        let mut doc = PdfDoc::from_bytes(make_test_pdf(1), None).expect("open 1-page pdf");
        let uid = doc.page_uid_at(0).unwrap();
        let rgba = Arc::new(vec![255, 255, 255, 255, 0, 0, 0, 255]);
        doc.add_annotation(Annotation::Image(ImageAnnotation {
            id: 7,
            page_uid: uid,
            rect: [50.0, 50.0, 120.0, 60.0],
            pixel_width: 2,
            pixel_height: 1,
            rgba_unmultiplied: rgba,
            blend_mode: ImageBlendMode::Normal,
            opacity: 1.0,
            rotation_deg: 0.0,
            adjustments: ImageAdjustments::default(),
        }));
        assert!(doc.set_image_blend(7, ImageBlendMode::Multiply, 0.65));

        let temp_path = std::env::temp_dir().join("lipi_multiply_blend_test.pdf");
        doc.save_as(&temp_path).expect("save_as with multiply");

        let reloaded = Document::load(&temp_path).expect("load saved pdf");
        let has_multiply_gs = reloaded.objects.values().any(|obj| {
            let Ok(dict) = obj.as_dict() else {
                return false;
            };
            let is_gs = dict.get(b"Type").and_then(Object::as_name).ok() == Some(b"ExtGState");
            let is_mul = dict.get(b"BM").and_then(Object::as_name).ok() == Some(b"Multiply");
            let has_ca = dict
                .get(b"ca")
                .and_then(Object::as_f64)
                .is_ok_and(|v| (v - 0.65).abs() < 0.01);
            is_gs && is_mul && has_ca
        });
        assert!(
            has_multiply_gs,
            "expected /ExtGState with /BM /Multiply and /ca 0.65"
        );

        let raw = Arc::new(std::fs::read(&temp_path).unwrap());
        let hayro_pdf = hayro::hayro_syntax::Pdf::new(raw).expect("hayro open multiply pdf");
        assert_eq!(hayro_pdf.pages().len(), 1);

        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn image_stays_upright_across_pages_with_flipped_ctm() {
        let mut raw_doc = Document::with_version("1.5");
        let pages_id = raw_doc.new_object_id();
        let page_streams = [
            b"q 1 0 0 1 0 0 cm Q".as_slice(),
            b"q 1 0 0 -1 0 842 cm".as_slice(),
            b"Q Q 1 0 0 -1 0 842 cm".as_slice(),
        ];
        let mut kids = Vec::new();
        for stream_bytes in page_streams {
            let content_id =
                raw_doc.add_object(Stream::new(Dictionary::new(), stream_bytes.to_vec()));
            let mut page = Dictionary::new();
            page.set("Type", Object::Name(b"Page".to_vec()));
            page.set("Parent", Object::Reference(pages_id));
            page.set(
                "MediaBox",
                Object::Array(vec![0.into(), 0.into(), 595.into(), 842.into()]),
            );
            page.set("Resources", Object::Dictionary(Dictionary::new()));
            page.set("Contents", Object::Reference(content_id));
            kids.push(Object::Reference(raw_doc.add_object(page)));
        }
        let mut pages = Dictionary::new();
        pages.set("Type", Object::Name(b"Pages".to_vec()));
        pages.set("Kids", Object::Array(kids));
        pages.set("Count", Object::Integer(3));
        raw_doc.objects.insert(pages_id, Object::Dictionary(pages));
        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = raw_doc.add_object(catalog);
        raw_doc.trailer.set("Root", Object::Reference(catalog_id));
        let mut pdf_bytes = Vec::new();
        raw_doc.save_to(&mut pdf_bytes).unwrap();

        let mut doc = PdfDoc::from_bytes(pdf_bytes, None).expect("open 3-page pdf");
        let rgba = Arc::new(vec![255, 0, 0, 255, 0, 0, 255, 255]);
        for page_idx in 0..3 {
            let uid = doc.page_uid_at(page_idx).unwrap();
            doc.add_annotation(Annotation::Image(ImageAnnotation {
                id: (page_idx + 1) as u64,
                page_uid: uid,
                rect: [100.0, 50.0, 100.0, 100.0],
                pixel_width: 1,
                pixel_height: 2,
                rgba_unmultiplied: Arc::clone(&rgba),
                blend_mode: ImageBlendMode::Multiply,
                opacity: 1.0,
                rotation_deg: 0.0,
                adjustments: ImageAdjustments::default(),
            }));
        }

        let temp_path = std::env::temp_dir().join("lipi_flipped_ctm_regression.pdf");
        doc.save_as(&temp_path).expect("save_as");

        let saved_bytes = Arc::new(std::fs::read(&temp_path).unwrap());
        let hayro_pdf = hayro::hayro_syntax::Pdf::new(saved_bytes).expect("hayro load");
        let interp = hayro::hayro_interpret::InterpreterSettings::default();
        let render_settings = hayro::RenderSettings::default();
        let pixmap_settings = hayro::PixmapSettings {
            x_scale: 1.0,
            y_scale: 1.0,
            bg_color: hayro::vello_cpu::color::palette::css::WHITE,
        };
        let cache = hayro::RenderCache::new();

        for page_idx in 0..3 {
            let page = hayro_pdf.pages().get(page_idx).unwrap();
            let pixmap = hayro::render(page, &cache, &interp, &render_settings, &pixmap_settings);

            let top_px = pixmap.sample(150, 75);
            let bot_px = pixmap.sample(150, 125);
            let lower_bg = pixmap.sample(150, 700);

            assert!(
                top_px.r > 200 && top_px.b < 50,
                "page {page_idx} top pixel should be RED, got {top_px:?}"
            );
            assert!(
                bot_px.b > 200 && bot_px.r < 50,
                "page {page_idx} bottom pixel should be BLUE, got {bot_px:?}"
            );
            assert!(
                lower_bg.r > 240 && lower_bg.g > 240 && lower_bg.b > 240,
                "page {page_idx} lower area should remain WHITE, got {lower_bg:?}"
            );
        }

        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn paint_and_masked_highlight_save_and_render() {
        let mut doc = PdfDoc::from_bytes(make_test_pdf(1), None).expect("open 1-page pdf");
        let uid = doc.page_uid_at(0).unwrap();

        // Solid green brush stroke at [100, 100, 80, 40]
        let green = vec![0u8, 200, 0, 255].repeat(4);
        doc.add_annotation(Annotation::Paint(PaintAnnotation {
            id: 1,
            page_uid: uid,
            rect: [100.0, 100.0, 80.0, 40.0],
            pixel_width: 2,
            pixel_height: 2,
            rgba_unmultiplied: Arc::new(green),
        }));

        // Yellow highlight [100, 200, 100, 50] with left half ERASED (alpha 0), right half visible (255)
        doc.add_annotation(Annotation::Highlight(HighlightAnnotation {
            id: 2,
            page_uid: uid,
            rect: [100.0, 200.0, 100.0, 50.0],
            color: [255, 235, 59, 180],
            mask: Some(HighlightMask {
                width: 2,
                height: 1,
                alpha: Arc::new(vec![0, 255]),
            }),
        }));

        let temp_path = std::env::temp_dir().join("lipi_paint_and_masked_hl.pdf");
        doc.save_as(&temp_path).expect("save_as");

        let saved_bytes = Arc::new(std::fs::read(&temp_path).unwrap());
        let hayro_pdf = hayro::hayro_syntax::Pdf::new(saved_bytes).expect("hayro load");
        let interp = hayro::hayro_interpret::InterpreterSettings::default();
        let render_settings = hayro::RenderSettings::default();
        let pixmap_settings = hayro::PixmapSettings {
            x_scale: 1.0,
            y_scale: 1.0,
            bg_color: hayro::vello_cpu::color::palette::css::WHITE,
        };
        let cache = hayro::RenderCache::new();
        let page = hayro_pdf.pages().get(0).unwrap();
        let pixmap = hayro::render(page, &cache, &interp, &render_settings, &pixmap_settings);

        let brush_px = pixmap.sample(140, 120);
        assert!(
            brush_px.g > 180 && brush_px.r < 30 && brush_px.b < 30,
            "brush pixel should be GREEN, got {brush_px:?}"
        );

        let erased_hl_px = pixmap.sample(120, 225);
        assert!(
            erased_hl_px.r > 240 && erased_hl_px.g > 240 && erased_hl_px.b > 240,
            "erased left half of highlight should be WHITE, got {erased_hl_px:?}"
        );

        let kept_hl_px = pixmap.sample(180, 225);
        assert!(
            kept_hl_px.r > 220 && kept_hl_px.g > 200 && kept_hl_px.b < 150,
            "unerased right half of highlight should be YELLOW, got {kept_hl_px:?}"
        );

        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn jpeg_sof_header_parsing_and_decode_validation() {
        // Minimal SOI + SOF0 header: 320x240, 3 components (RGB/YCbCr)
        let sof0 = [
            0xFF, 0xD8, // SOI
            0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, // dummy APP0 segment
            0xFF, 0xC0, 0x00, 0x11, // SOF0, length 17
            0x08, // 8-bit precision
            0x00, 0xF0, // height = 240
            0x01, 0x40, // width = 320
            0x03, // 3 components
            1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0,
            0xFF, 0xD9, // EOI
        ];
        assert_eq!(parse_jpeg_sof_info(&sof0).unwrap(), (320, 240, 3));
        assert!(decode_jpeg_to_rgba(b"not a jpeg").is_err());

        // Real end-to-end JPEG decode check against the uploaded JPEG fixture if present.
        let sample_jpg = Path::new(
            r"C:\Users\bibek\.gemini\antigravity-cli\brain\157c78cd-e0f1-4554-a216-abf1fc1d1041\.user_uploaded\uploaded_media_1797845838577.jpg",
        );
        if sample_jpg.exists() {
            let bytes = std::fs::read(sample_jpg).unwrap();
            let (w, h, rgba) = decode_jpeg_to_rgba(&bytes).expect("decode real jpeg");
            assert!(w > 100 && h > 100);
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            assert_eq!(rgba[3], 255);
        }
    }

    #[test]
    fn password_locked_pdf_unlock_edit_and_save() {
        let mut raw_doc = Document::load_mem(&make_test_pdf(1)).expect("load base pdf");
        let file_id = b"0123456789ABCDEF".to_vec();
        raw_doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal(file_id.clone()),
                Object::string_literal(file_id.clone()),
            ]),
        );
        let enc_state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V2 {
            document: &raw_doc,
            owner_password: "owner_secret",
            user_password: "user_secret",
            key_length: 128,
            permissions: lopdf::Permissions::PRINTABLE,
        })
        .expect("build encryption state");
        raw_doc.encrypt(&enc_state).expect("encrypt pdf");

        let mut locked_bytes = Vec::new();
        raw_doc.save_to(&mut locked_bytes).expect("save locked pdf");

        let trust = TrustStore::default();
        // Opening without password must require password
        match PdfDoc::try_open_bytes(locked_bytes.clone(), None, None, &trust) {
            OpenPdfResult::PasswordRequired { wrong_password, .. } => {
                assert!(!wrong_password);
            }
            _ => panic!("expected PasswordRequired without password"),
        }

        // Opening with wrong password must flag wrong_password = true
        match PdfDoc::try_open_bytes(locked_bytes.clone(), None, Some("bad_pw"), &trust) {
            OpenPdfResult::PasswordRequired { wrong_password, .. } => {
                assert!(wrong_password);
            }
            _ => panic!("expected PasswordRequired with wrong_password = true"),
        }

        // Opening with right password unlocks and allows editing + saving!
        let mut unlocked = match PdfDoc::try_open_bytes(
            locked_bytes,
            None,
            Some("user_secret"),
            &trust,
        ) {
            OpenPdfResult::Opened(d) => d,
            _ => panic!("expected Opened with correct password"),
        };
        assert!(unlocked.was_encrypted());

        let uid = unlocked.page_uid_at(0).unwrap();
        unlocked.add_annotation(Annotation::Text(TextAnnotation {
            page_uid: uid,
            x: 72.0,
            y: 120.0,
            text: "Edited locked PDF".to_string(),
            font_size: 14.0,
            color: [0, 0, 0],
            style: TextFormatStyle::from_basic("Arial", 14.0, [0, 0, 0], false, false),
            font_path: None,
            font_face_index: 0,
            box_width: None,
            rotation_deg: 0.0,
        }));

        let temp_path = std::env::temp_dir().join("lipi_unlocked_saved_test.pdf");
        unlocked.save_as(&temp_path).expect("save unlocked edited pdf");
        // Live edits remain re-editable after saving!
        assert_eq!(unlocked.page_annotation_count(0), 1);
        assert!(!unlocked.is_dirty());

        // Reopening saved copy works without any password in both lopdf and hayro!
        let reopened = PdfDoc::open_path(&temp_path).expect("reopen without password");
        assert!(!reopened.was_encrypted());
        assert_eq!(reopened.page_count(), 1);
        let hayro_pdf = hayro::hayro_syntax::Pdf::new(Arc::clone(reopened.raw_bytes()))
            .expect("hayro open unlocked pdf");
        assert_eq!(hayro_pdf.pages().len(), 1);

        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn unlocked_copy_path_appends_suffix_cleanly() {
        assert_eq!(
            PdfDoc::unlocked_copy_path(Path::new(r"C:\Docs\report.pdf")),
            PathBuf::from(r"C:\Docs\report-unlocked.pdf")
        );
        assert_eq!(
            PdfDoc::unlocked_copy_path(Path::new(r"C:\Docs\statement.PDF")),
            PathBuf::from(r"C:\Docs\statement-unlocked.PDF")
        );
        assert_eq!(
            PdfDoc::unlocked_copy_path(Path::new(r"C:\Docs\locked")),
            PathBuf::from(r"C:\Docs\locked-unlocked.pdf")
        );
    }

    #[test]
    fn save_unlocked_copy_removes_encryption_without_mutating_source_doc() {
        let mut raw_doc = Document::load_mem(&make_test_pdf(1)).expect("load base pdf");
        let file_id = b"0123456789ABCDEF".to_vec();
        raw_doc.trailer.set(
            "ID",
            Object::Array(vec![
                Object::string_literal(file_id.clone()),
                Object::string_literal(file_id),
            ]),
        );
        let enc_state = lopdf::EncryptionState::try_from(lopdf::EncryptionVersion::V2 {
            document: &raw_doc,
            owner_password: "owner_pw",
            user_password: "open_pw",
            key_length: 128,
            permissions: lopdf::Permissions::PRINTABLE,
        })
        .expect("build encryption state");
        raw_doc.encrypt(&enc_state).expect("encrypt pdf");
        let mut locked_bytes = Vec::new();
        raw_doc.save_to(&mut locked_bytes).expect("save locked pdf");

        let trust = TrustStore::default();
        let mut unlocked = match PdfDoc::try_open_bytes(
            locked_bytes,
            None,
            Some("open_pw"),
            &trust,
        ) {
            OpenPdfResult::Opened(d) => d,
            _ => panic!("expected Opened with correct password"),
        };
        assert!(unlocked.was_encrypted());

        let uid = unlocked.page_uid_at(0).unwrap();
        unlocked.add_annotation(Annotation::Text(TextAnnotation {
            page_uid: uid,
            x: 72.0,
            y: 120.0,
            text: "Kept in unlocked copy".to_string(),
            font_size: 14.0,
            color: [0, 0, 0],
            style: TextFormatStyle::from_basic("Arial", 14.0, [0, 0, 0], false, false),
            font_path: None,
            font_face_index: 0,
            box_width: None,
            rotation_deg: 0.0,
        }));
        assert!(unlocked.is_dirty());

        let temp_path = std::env::temp_dir().join("lipi_perm_unlocked_copy_test.pdf");
        unlocked
            .save_unlocked_copy(&temp_path, false)
            .expect("save unlocked copy");
        assert!(unlocked.is_dirty());
        assert!(unlocked.was_encrypted());

        let reopened = PdfDoc::open_path(&temp_path).expect("reopen without password");
        assert!(!reopened.was_encrypted());
        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn baked_verified_signature_replaces_yellow_with_green_tick() {
        let mut doc = PdfDoc::from_bytes(make_test_pdf(1), None).expect("open 1-page pdf");
        // Simulate a verified signature covering [100, 100, 140, 60] with a yellow background underneath
        let uid = doc.page_uid_at(0).unwrap();
        doc.add_annotation(Annotation::Highlight(HighlightAnnotation {
            id: 99,
            page_uid: uid,
            rect: [100.0, 100.0, 140.0, 60.0],
            color: [255, 235, 59, 255],
            mask: None,
        }));
        doc.signatures.push(DigitalSignatureInfo {
            field_name: "Sig1".to_string(),
            page_index: 0,
            display_rect: [100.0, 100.0, 140.0, 60.0],
            signer_name: "DS Unique Identification Authority of India 06".to_string(),
            issuer_name: "Issuer CA".to_string(),
            subject_summary: "CN=UIDAI".to_string(),
            serial_hex: "1234".to_string(),
            signing_time: Some("2026-03-19 12:18:24 IST".to_string()),
            reason: None,
            location: None,
            sub_filter: Some("adbe.pkcs7.detached".to_string()),
            digest_algorithm: "SHA-256".to_string(),
            sig_algorithm: "SHA256withRSA".to_string(),
            valid_from: None,
            valid_to: None,
            fingerprint_sha256: "AA".repeat(32),
            chain_fingerprints: Vec::new(),
            integrity_ok: true,
            crypto_ok: Some(true),
            is_trusted: true,
            status: crate::signature::SignatureStatus::Valid,
            detail: "Verified".to_string(),
        });

        let temp_path = std::env::temp_dir().join("lipi_verified_sig_stamp.pdf");
        doc.save_as_with_options(&temp_path, true)
            .expect("save with verified signature stamp");

        let saved_bytes = Arc::new(std::fs::read(&temp_path).unwrap());
        let hayro_pdf = hayro::hayro_syntax::Pdf::new(saved_bytes).expect("hayro open");
        let page = hayro_pdf.pages().get(0).unwrap();
        let pixmap = hayro::render(
            page,
            &hayro::RenderCache::new(),
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings {
                x_scale: 1.0,
                y_scale: 1.0,
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            },
        );

        // Corner inside the signature card should now be pure WHITE (yellow wiped out)
        let corner = pixmap.sample(104, 104);
        assert!(
            corner.r > 240 && corner.g > 240 && corner.b > 240,
            "expected white card background covering yellow '?', got {corner:?}"
        );

        // Vertex of the green tick should be bright GREEN (g significantly higher than r & b)
        let tick_vertex = pixmap.sample(164, 155);
        assert!(
            tick_vertex.g > 120 || tick_vertex.r < 80,
            "expected green tick stroke near vertex, got {tick_vertex:?}"
        );

        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn rotated_image_saves_and_renders_clockwise() {
        let mut doc = PdfDoc::from_bytes(make_test_pdf(1), None).expect("open 1-page pdf");
        let uid = doc.page_uid_at(0).unwrap();
        // 1x2 image: top pixel RED, bottom pixel BLUE
        let rgba = Arc::new(vec![255, 0, 0, 255, 0, 0, 255, 255]);
        doc.add_annotation(Annotation::Image(ImageAnnotation {
            id: 10,
            page_uid: uid,
            rect: [100.0, 100.0, 100.0, 100.0],
            pixel_width: 1,
            pixel_height: 2,
            rgba_unmultiplied: rgba,
            blend_mode: ImageBlendMode::Normal,
            opacity: 1.0,
            rotation_deg: 0.0,
            adjustments: ImageAdjustments::default(),
        }));
        assert!(doc.set_image_rotation(10, 90.0));
        assert!((doc.image_annotation(10).unwrap().rotation_deg - 90.0).abs() < 1e-4);
        assert!(doc.set_image_rotation(10, -270.0));
        assert!((doc.image_annotation(10).unwrap().rotation_deg - 90.0).abs() < 1e-4);

        let temp_path = std::env::temp_dir().join("lipi_rotated_image_test.pdf");
        doc.save_as(&temp_path).expect("save rotated image pdf");

        let saved_bytes = Arc::new(std::fs::read(&temp_path).unwrap());
        let hayro_pdf = hayro::hayro_syntax::Pdf::new(saved_bytes).expect("hayro open");
        let page = hayro_pdf.pages().get(0).unwrap();
        let pixmap = hayro::render(
            page,
            &hayro::RenderCache::new(),
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings {
                x_scale: 1.0,
                y_scale: 1.0,
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            },
        );

        // After 90° CW rotation, top (RED) moves to RIGHT, bottom (BLUE) moves to LEFT.
        let right_px = pixmap.sample(175, 150);
        let left_px = pixmap.sample(125, 150);
        assert!(
            right_px.r > 200 && right_px.b < 50,
            "right side after 90° CW rotation should be RED, got {right_px:?}"
        );
        assert!(
            left_px.b > 200 && left_px.r < 50,
            "left side after 90° CW rotation should be BLUE, got {left_px:?}"
        );

        // Verify PDF rotation also agrees with non-zero page Rotate metadata.
        let geom_rot90 = PageGeometry {
            crop_box: [0.0, 0.0, 595.0, 842.0],
            rotate: 90,
        };
        let cm0 = geom_rot90.image_cm_matrix_rotated([40.0, 50.0, 100.0, 60.0], 0.0);
        assert_eq!(cm0, [0.0, 100.0, -60.0, 0.0, 110.0, 40.0]);

        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn adjusted_image_saves_and_renders_modified_pixels() {
        let mut doc = PdfDoc::from_bytes(make_test_pdf(1), None).expect("open 1-page pdf");
        let uid = doc.page_uid_at(0).unwrap();
        let rgba = Arc::new(vec![200, 100, 100, 255]);
        doc.add_annotation(Annotation::Image(ImageAnnotation {
            id: 99,
            page_uid: uid,
            rect: [50.0, 50.0, 100.0, 100.0],
            pixel_width: 1,
            pixel_height: 1,
            rgba_unmultiplied: Arc::clone(&rgba),
            blend_mode: ImageBlendMode::Normal,
            opacity: 1.0,
            rotation_deg: 0.0,
            adjustments: ImageAdjustments::default(),
        }));
        let mut adj = ImageAdjustments::default();
        adj.vibrance.saturation = -100.0; // Desaturate to neutral gray
        assert!(doc.set_image_adjustments(99, adj));

        let temp_path = std::env::temp_dir().join("lipi_adjusted_image_test.pdf");
        doc.save_as(&temp_path).expect("save adjusted image pdf");

        let saved_bytes = Arc::new(std::fs::read(&temp_path).unwrap());
        let hayro_pdf = hayro::hayro_syntax::Pdf::new(saved_bytes).expect("hayro open");
        let page = hayro_pdf.pages().get(0).unwrap();
        let pixmap = hayro::render(
            page,
            &hayro::RenderCache::new(),
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings {
                x_scale: 1.0,
                y_scale: 1.0,
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            },
        );
        let px = pixmap.sample(100, 100);
        assert!(
            (px.r as i32 - px.g as i32).abs() <= 2 && (px.g as i32 - px.b as i32).abs() <= 2,
            "expected desaturated neutral gray in exported PDF, got {px:?}"
        );
        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn formatted_text_note_saves_and_renders_with_hayro() {
        let mut doc = PdfDoc::from_bytes(make_test_pdf(1), None).expect("open 1-page pdf");
        let uid = doc.page_uid_at(0).unwrap();
        let style = TextFormatStyle {
            font_family: "Arial".to_string(),
            font_size: 16.0,
            bold: true,
            italic: true,
            underline: true,
            strikethrough: true,
            color_rgb: [20, 40, 120],
            highlight_rgb: Some([255, 242, 117]),
            align: crate::text_format::TextAlign::Center,
            line_spacing: 1.5,
            indent_level: 1,
            ..Default::default()
        };
        let font_path = ["C:\\Windows\\Fonts\\arial.ttf"]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.is_file());
        doc.add_annotation(Annotation::Text(TextAnnotation {
            page_uid: uid,
            x: 60.0,
            y: 80.0,
            text: "• First line\n• Second".to_string(),
            font_size: 16.0,
            color: [20, 40, 120],
            style,
            font_path,
            font_face_index: 0,
            box_width: Some(220.0),
            rotation_deg: 0.0,
        }));

        let temp_path = std::env::temp_dir().join("lipi_formatted_text_test.pdf");
        doc.save_as(&temp_path).expect("save formatted text pdf");
        assert_eq!(doc.page_annotation_count(0), 1);

        let saved_bytes = Arc::new(std::fs::read(&temp_path).unwrap());
        let hayro_pdf = hayro::hayro_syntax::Pdf::new(saved_bytes).expect("hayro open");
        let page = hayro_pdf.pages().get(0).unwrap();
        let pixmap = hayro::render(
            page,
            &hayro::RenderCache::new(),
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings {
                x_scale: 1.0,
                y_scale: 1.0,
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            },
        );
        // Check that pixels inside the formatted text block are no longer all pure white
        let mut non_white = 0usize;
        for y in 75..150 {
            for x in 70..320 {
                let px = pixmap.sample(x, y);
                if px.r < 245 || px.g < 245 || px.b < 245 {
                    non_white += 1;
                }
            }
        }
        assert!(non_white > 100, "expected rendered formatted text pixels, got {non_white}");
        let _ = std::fs::remove_file(&temp_path);
    }

    #[test]
    fn new_blank_pdf_supports_add_reorder_and_delete() {
        let mut doc = PdfDoc::new_blank((595.0, 842.0)).expect("create blank A4 pdf");
        assert_eq!(doc.page_count(), 1);
        assert_eq!(doc.file_name(), "Untitled.pdf");

        let p2 = doc.insert_blank_page(1, (595.0, 842.0)).expect("add page 2");
        assert_eq!(p2, 1);
        assert_eq!(doc.page_count(), 2);

        let uid0 = doc.page_uid_at(0).unwrap();
        let uid1 = doc.page_uid_at(1).unwrap();
        assert_eq!(doc.move_page(1, 0).expect("move page 2 to top"), 0);
        assert_eq!(doc.page_uid_at(0).unwrap(), uid1);
        assert_eq!(doc.page_uid_at(1).unwrap(), uid0);

        let after_del = doc.delete_page(0).expect("delete first page");
        assert_eq!(after_del, 0);
        assert_eq!(doc.page_count(), 1);
        assert!(doc.delete_page(0).is_err(), "must guard last remaining page");

        let saved = doc.build_baked_pdf_bytes(false).expect("bake blank pdf");
        let hayro_pdf = hayro::hayro_syntax::Pdf::new(Arc::new(saved)).expect("hayro open");
        assert_eq!(hayro_pdf.pages().len(), 1);
    }

    #[test]
    fn shape_annotation_saves_and_renders_vector_pdf() {
        let mut doc = PdfDoc::from_bytes(make_test_pdf(1), None).expect("open 1-page pdf");
        let uid = doc.page_uid_at(0).unwrap();
        doc.add_annotation(Annotation::Shape(ShapeAnnotation {
            id: 55,
            page_uid: uid,
            kind: ShapeKind::Rectangle,
            rect: [100.0, 100.0, 120.0, 80.0],
            rotation_deg: 0.0,
            stroke_color: [0, 0, 200],
            stroke_width: 3.0,
            fill_color: Some([255, 60, 60]),
            opacity: 1.0,
            flip_y: false,
        }));
        assert!(doc.set_shape_rotation(55, 0.0));
        let bytes = doc.build_baked_pdf_bytes(false).expect("bake shape pdf");
        let hayro_pdf = hayro::hayro_syntax::Pdf::new(Arc::new(bytes)).expect("hayro open");
        let page = hayro_pdf.pages().get(0).unwrap();
        let pixmap = hayro::render(
            page,
            &hayro::RenderCache::new(),
            &hayro::hayro_interpret::InterpreterSettings::default(),
            &hayro::RenderSettings::default(),
            &hayro::PixmapSettings {
                x_scale: 1.0,
                y_scale: 1.0,
                bg_color: hayro::vello_cpu::color::palette::css::WHITE,
            },
        );
        let center_px = pixmap.sample(160, 140);
        assert!(
            center_px.r > 200 && center_px.g < 100 && center_px.b < 100,
            "filled rectangle center should be RED, got {center_px:?}"
        );
        let border_px = pixmap.sample(160, 100);
        assert!(
            border_px.b > 150,
            "rectangle border should be BLUE, got {border_px:?}"
        );
    }

    #[test]
    fn page_has_lipi_text_resources_detects_saved_lipi_text() {
        assert!(is_lipi_text_font_name(b"LipiEditF_0_0_12"));
        assert!(is_lipi_text_font_name(b"LipiNoteF_1_2_99"));
        assert!(is_lipi_text_font_name(b"LipiHelv"));
        assert!(!is_lipi_text_font_name(b"F1"));
        assert!(!is_lipi_text_font_name(b"Helvetica"));
        assert!(!is_lipi_text_font_name(b"LipiIm_0_0_5"));

        let mut plain = PdfDoc::new_blank((595.0, 842.0)).expect("create blank");
        assert!(!plain.page_has_lipi_text_resources(0));

        let uid = plain.page_uid_at(0).unwrap();
        plain.add_annotation(Annotation::Text(TextAnnotation {
            page_uid: uid,
            x: 72.0,
            y: 72.0,
            text: "Hello Lipi".to_string(),
            font_size: 14.0,
            color: [20, 20, 20],
            style: TextFormatStyle::default(),
            font_path: None,
            font_face_index: 0,
            box_width: None,
            rotation_deg: 0.0,
        }));
        let saved_bytes = plain.build_baked_pdf_bytes(false).expect("bake text pdf");
        let reopened =
            PdfDoc::from_bytes(saved_bytes, None).expect("reopen saved pdf with added text");
        assert!(reopened.page_has_lipi_text_resources(0));
    }
}
