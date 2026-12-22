use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eframe::egui;
use hayro::vello_cpu::Pixmap;
use hayro::vello_cpu::peniko::ImageAlphaType;

use crate::icons::{
    IconKind, icon_button, icon_menu_button, icon_only_button, icon_selectable_button,
};
use crate::image_adjust::{
    AdjustmentKind, ImageAdjustments, apply_adjustments, apply_adjustments_rgb_f32,
    compute_histogram, downsample_rgba,
};
use crate::image_adjust_ui::{
    ActiveAdjustmentDialog, DialogOutcome, MAX_ADJUST_PREVIEW_DIM, show_adjustment_window,
};
use crate::pdf_doc::{
    Annotation, HighlightAnnotation, HighlightMask, ImageAnnotation, ImageBlendMode,
    OpenPdfResult, PaintAnnotation, PdfDoc, RemovedOverlayId, TextAnnotation,
};
use crate::renderer::PdfRenderer;
use crate::signature::{
    DigitalSignatureInfo, SignatureStatus, TrustStore, format_fingerprint_colons,
};

const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 4.0;
const ZOOM_STEP: f32 = 0.15;
const MIN_IMAGE_PT: f32 = 12.0;
const HANDLE_HALF_PX: f32 = 5.0;
const HANDLE_HIT_RADIUS_PX: f32 = 9.0;
const ROTATE_HIT_RADIUS_PX: f32 = 30.0;
const ROTATE_SNAP_DEG: f32 = 15.0;
const DELETE_BTN_RADIUS_PX: f32 = 9.5;
const DELETE_BTN_OFFSET_PX: f32 = 24.0;
const MAX_THUMBS_PER_FRAME: usize = 2;
const MAX_MULTIPLY_PREVIEW_DIM: f32 = 768.0;
const MAX_STROKE_GRID_DIM: f32 = 1600.0;
const MAX_HIGHLIGHT_MASK_DIM: f32 = 512.0;
const MAX_UNDO_PER_PAGE: usize = 24;
const APP_LOGO_PNG: &[u8] = include_bytes!("../assets/lipi_icon.png");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MultiplyCacheKey {
    doc_revision: u64,
    page_index: usize,
    page_w: usize,
    page_h: usize,
    opacity_milli: u32,
    rotation_milli: u32,
    rect_bits: [u32; 4],
    /// Bumped whenever the image pixels are modified (e.g. by the eraser).
    pixel_gen: u64,
    /// Bumped whenever non-destructive adjustments (or live preview) change.
    adj_gen: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolMode {
    Select,
    AddText,
    Highlight,
    InsertImage,
    ColorBrush,
    CloneBrush,
    Eraser,
}

impl ToolMode {
    fn label(self) -> &'static str {
        match self {
            Self::Select => "Select / View",
            Self::AddText => "Add Text",
            Self::Highlight => "Highlight",
            Self::InsertImage => "Insert Image",
            Self::ColorBrush => "Color Brush",
            Self::CloneBrush => "Clone Brush",
            Self::Eraser => "Eraser",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResizeHandle {
    Nw,
    N,
    Ne,
    E,
    Se,
    S,
    Sw,
    W,
}

impl ResizeHandle {
    const ALL: [Self; 8] = [
        Self::Nw,
        Self::N,
        Self::Ne,
        Self::E,
        Self::Se,
        Self::S,
        Self::Sw,
        Self::W,
    ];

    const CORNERS: [Self; 4] = [Self::Nw, Self::Ne, Self::Se, Self::Sw];

    fn local_offset(self, half_w: f32, half_h: f32) -> egui::Vec2 {
        match self {
            Self::Nw => egui::vec2(-half_w, -half_h),
            Self::N => egui::vec2(0.0, -half_h),
            Self::Ne => egui::vec2(half_w, -half_h),
            Self::E => egui::vec2(half_w, 0.0),
            Self::Se => egui::vec2(half_w, half_h),
            Self::S => egui::vec2(0.0, half_h),
            Self::Sw => egui::vec2(-half_w, half_h),
            Self::W => egui::vec2(-half_w, 0.0),
        }
    }

    fn base_angle_deg(self) -> f32 {
        match self {
            Self::E => 0.0,
            Self::Se => 45.0,
            Self::S => 90.0,
            Self::Sw => 135.0,
            Self::W => 180.0,
            Self::Nw => 225.0,
            Self::N => 270.0,
            Self::Ne => 315.0,
        }
    }

    fn cursor_rotated(self, rotation_deg: f32) -> egui::CursorIcon {
        let angle = (self.base_angle_deg() + rotation_deg).rem_euclid(180.0);
        if !(22.5..157.5).contains(&angle) {
            egui::CursorIcon::ResizeHorizontal
        } else if angle < 67.5 {
            egui::CursorIcon::ResizeNwSe
        } else if angle < 112.5 {
            egui::CursorIcon::ResizeVertical
        } else {
            egui::CursorIcon::ResizeNeSw
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum ImageDragAction {
    Move,
    Resize(ResizeHandle),
    Rotate {
        start_angle_rad: f32,
        orig_rotation_deg: f32,
        center_pt: egui::Pos2,
    },
}

#[derive(Clone, Copy, Debug)]
struct ImageDragState {
    image_id: u64,
    action: ImageDragAction,
    start_pointer_pt: egui::Pos2,
    orig_rect: [f32; 4],
    orig_rotation_deg: f32,
    aspect_ratio: f32,
}

struct PendingImage {
    name: String,
    pixel_width: u32,
    pixel_height: u32,
    rgba_unmultiplied: Arc<Vec<u8>>,
}

#[derive(Clone)]
enum ActiveStrokeKind {
    Color {
        rgb: [u8; 3],
        max_alpha: f32,
    },
    Clone {
        offset: egui::Vec2,
        source_snapshot: Arc<egui::ColorImage>,
    },
}

struct ActivePaintStroke {
    page_uid: u64,
    base_size: egui::Vec2,
    scale: f32,
    grid_w: usize,
    grid_h: usize,
    /// Peak radial falloff per pixel during this stroke (`0.0..=1.0`).
    mask: Vec<f32>,
    /// Unpremultiplied RGBA8 pixels for the live stroke preview and commit.
    rgba: Vec<u8>,
    last_pt: egui::Pos2,
    radius: f32,
    smoothness: f32,
    kind: ActiveStrokeKind,
    dirty_tex: bool,
    has_dab: bool,
    texture: Option<egui::TextureHandle>,
}

struct EraserTargetState {
    orig_alpha: Vec<u8>,
    mask: Vec<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum EraserTargetKey {
    Image(u64),
    Paint(u64),
    Highlight(u64),
}

struct ActiveEraserStroke {
    page_uid: u64,
    pre_stroke_anns: Vec<Annotation>,
    targets: HashMap<EraserTargetKey, EraserTargetState>,
    last_pt: egui::Pos2,
    modified: bool,
}

enum UndoEntry {
    LastAdded,
    RestorePage(Vec<Annotation>),
}

/// Inactive open PDF tab parked while another PDF tab is active.
struct ParkedDocument {
    id: u64,
    doc: PdfDoc,
    renderer: PdfRenderer,
    current_page: usize,
    page_jump_input: String,
    zoom: f32,
    tool: ToolMode,
    drag_start_pt: Option<egui::Pos2>,
    next_overlay_id: u64,
    selected_image_id: Option<u64>,
    image_drag: Option<ImageDragState>,
    last_visible_page_rect_pt: Option<egui::Rect>,
    brush_picking_color: bool,
    clone_source_pt: Option<egui::Pos2>,
    clone_picking_source: bool,
    active_stroke: Option<ActivePaintStroke>,
    active_eraser: Option<ActiveEraserStroke>,
    page_undo: HashMap<u64, Vec<UndoEntry>>,
    image_textures: HashMap<u64, egui::TextureHandle>,
    image_pixel_gens: HashMap<u64, u64>,
    image_adj_gens: HashMap<u64, u64>,
    image_adjusted_rgba: HashMap<u64, (u64, u64, Arc<Vec<u8>>)>,
    multiply_textures: HashMap<u64, (MultiplyCacheKey, egui::TextureHandle)>,
    paint_textures: HashMap<u64, egui::TextureHandle>,
    highlight_textures: HashMap<u64, egui::TextureHandle>,
    active_adjustment: Option<ActiveAdjustmentDialog>,
    adjustment_preview_gen: u64,
    show_pages_panel: bool,
    show_metadata: bool,
    show_signatures_window: bool,
    status_message: Option<(String, bool)>,
}

enum CloseConfirmState {
    SingleTab { tab_id: u64, file_name: String },
    ExitApp { dirty_files: Vec<(u64, String)> },
}

pub struct LipiApp {
    // Multi-document tab management
    active_tab_id: Option<u64>,
    next_tab_id: u64,
    tab_order: Vec<u64>,
    parked_tabs: Vec<ParkedDocument>,
    pending_close_confirm: Option<CloseConfirmState>,
    allow_app_close: bool,
    last_window_title: String,
    is_dark_mode: bool,
    tabs_overflow: bool,
    tabs_scroll_x: f32,
    tabs_scroll_max: f32,
    tabs_pending_scroll_x: Option<f32>,
    show_default_pdf_prompt: bool,
    dont_ask_default_pdf: bool,

    // Active document state
    doc: Option<PdfDoc>,
    renderer: PdfRenderer,
    current_page: usize,
    page_jump_input: String,
    zoom: f32,
    tool: ToolMode,

    // Add Text tool state
    text_draft: String,
    text_font_size: f32,
    text_color: [u8; 3],

    // Highlight tool state
    highlight_color: [u8; 4],
    drag_start_pt: Option<egui::Pos2>,

    // Insert Image & transform state
    pending_image: Option<PendingImage>,
    default_image_blend: ImageBlendMode,
    default_image_opacity: f32,
    next_overlay_id: u64,
    selected_image_id: Option<u64>,
    image_drag: Option<ImageDragState>,
    /// Visible rect of the current PDF page in unscaled page points (used to fit pasted images).
    last_visible_page_rect_pt: Option<egui::Rect>,

    // Color Brush tool state
    brush_color: [u8; 4],
    brush_size: f32,
    brush_smoothness: f32,
    brush_picking_color: bool,

    // Clone Brush tool state
    clone_size: f32,
    clone_smoothness: f32,
    clone_source_pt: Option<egui::Pos2>,
    clone_picking_source: bool,
    active_stroke: Option<ActivePaintStroke>,

    // Eraser tool state
    eraser_size: f32,
    eraser_smoothness: f32,
    active_eraser: Option<ActiveEraserStroke>,

    // Per-page undo stack supporting brush, clone, eraser, image, highlight, and text edits.
    page_undo: HashMap<u64, Vec<UndoEntry>>,

    // Texture caches
    image_textures: HashMap<u64, egui::TextureHandle>,
    image_pixel_gens: HashMap<u64, u64>,
    image_adj_gens: HashMap<u64, u64>,
    image_adjusted_rgba: HashMap<u64, (u64, u64, Arc<Vec<u8>>)>,
    multiply_textures: HashMap<u64, (MultiplyCacheKey, egui::TextureHandle)>,
    paint_textures: HashMap<u64, egui::TextureHandle>,
    highlight_textures: HashMap<u64, egui::TextureHandle>,

    // Active Photoshop-style image adjustment dialog
    active_adjustment: Option<ActiveAdjustmentDialog>,
    adjustment_preview_gen: u64,

    // Digital signatures & password-protected PDF state
    trust_store: TrustStore,
    password_prompt: Option<PasswordPrompt>,
    show_signature_badges: bool,
    bake_verified_sigs_on_save: bool,
    show_signatures_window: bool,

    // UI state
    app_logo_tex: Option<egui::TextureHandle>,
    show_pages_panel: bool,
    show_metadata: bool,
    status_message: Option<(String, bool)>,
}

struct PasswordPrompt {
    bytes: Vec<u8>,
    path: Option<PathBuf>,
    password_input: String,
    show_password: bool,
    error_message: Option<String>,
    focus_requested: bool,
}

impl LipiApp {
    pub fn new(initial_files: Vec<PathBuf>, ctx: &egui::Context) -> Self {
        configure_themes(ctx);
        ctx.set_theme(egui::Theme::Light);

        let mut app = Self {
            active_tab_id: None,
            next_tab_id: 1,
            tab_order: Vec::new(),
            parked_tabs: Vec::new(),
            pending_close_confirm: None,
            allow_app_close: false,
            last_window_title: "Lipi PDF Editor".to_string(),
            is_dark_mode: false,
            tabs_overflow: false,
            tabs_scroll_x: 0.0,
            tabs_scroll_max: 0.0,
            tabs_pending_scroll_x: None,
            show_default_pdf_prompt: false,
            dont_ask_default_pdf: false,
            doc: None,
            renderer: PdfRenderer::new(),
            current_page: 0,
            page_jump_input: "1".to_string(),
            zoom: 1.0,
            tool: ToolMode::Select,
            text_draft: "Note".to_string(),
            text_font_size: 16.0,
            text_color: [24, 24, 28],
            highlight_color: [255, 235, 59, 105],
            drag_start_pt: None,
            pending_image: None,
            default_image_blend: ImageBlendMode::Normal,
            default_image_opacity: 1.0,
            next_overlay_id: 1,
            selected_image_id: None,
            image_drag: None,
            last_visible_page_rect_pt: None,
            brush_color: [24, 24, 28, 255],
            brush_size: 14.0,
            brush_smoothness: 0.35,
            brush_picking_color: false,
            clone_size: 24.0,
            clone_smoothness: 0.50,
            clone_source_pt: None,
            clone_picking_source: false,
            active_stroke: None,
            eraser_size: 24.0,
            eraser_smoothness: 0.35,
            active_eraser: None,
            page_undo: HashMap::new(),
            image_textures: HashMap::new(),
            image_pixel_gens: HashMap::new(),
            image_adj_gens: HashMap::new(),
            image_adjusted_rgba: HashMap::new(),
            multiply_textures: HashMap::new(),
            paint_textures: HashMap::new(),
            highlight_textures: HashMap::new(),
            active_adjustment: None,
            adjustment_preview_gen: 1,
            trust_store: TrustStore::load_default(),
            password_prompt: None,
            show_signature_badges: true,
            bake_verified_sigs_on_save: true,
            show_signatures_window: false,
            app_logo_tex: load_app_logo_texture(ctx),
            show_pages_panel: true,
            show_metadata: false,
            status_message: None,
        };

        for path in initial_files {
            app.load_from_path(&path);
        }

        // On Windows, check whether Lipi PDF Editor is the default .pdf viewer and gently prompt
        // if not (unless the user checked "Don't ask again").
        #[cfg(all(target_os = "windows", not(test)))]
        {
            if !load_skip_default_pdf_prompt() && !is_default_pdf_viewer() {
                app.show_default_pdf_prompt = true;
            }
        }

        app
    }

    fn set_status(&mut self, msg: impl Into<String>, is_error: bool) {
        self.status_message = Some((msg.into(), is_error));
    }

    fn clear_overlay_caches(&mut self) {
        self.image_textures.clear();
        self.image_pixel_gens.clear();
        self.image_adj_gens.clear();
        self.image_adjusted_rgba.clear();
        self.multiply_textures.clear();
        self.paint_textures.clear();
        self.highlight_textures.clear();
        self.active_stroke = None;
        self.active_eraser = None;
        self.active_adjustment = None;
    }

    fn bump_image_pixel_gen(&mut self, id: u64) {
        let entry = self.image_pixel_gens.entry(id).or_insert(0);
        *entry = entry.saturating_add(1);
        self.image_textures.remove(&id);
        self.image_adjusted_rgba.remove(&id);
        self.multiply_textures.remove(&id);
    }

    fn bump_image_adj_gen(&mut self, id: u64) {
        let entry = self.image_adj_gens.entry(id).or_insert(0);
        *entry = entry.saturating_add(1);
        self.image_textures.remove(&id);
        self.image_adjusted_rgba.remove(&id);
        self.multiply_textures.remove(&id);
    }

    fn cached_adjusted_rgba(&mut self, img: &ImageAnnotation) -> Arc<Vec<u8>> {
        if img.adjustments.is_identity() {
            return Arc::clone(&img.rgba_unmultiplied);
        }
        let pixel_gen = self.image_pixel_gens.get(&img.id).copied().unwrap_or(0);
        let adj_gen = self.image_adj_gens.get(&img.id).copied().unwrap_or(0);
        if let Some((pg, ag, buf)) = self.image_adjusted_rgba.get(&img.id)
            && *pg == pixel_gen
            && *ag == adj_gen
        {
            return Arc::clone(buf);
        }
        let computed = Arc::new(apply_adjustments(&img.rgba_unmultiplied, &img.adjustments));
        self.image_adjusted_rgba
            .insert(img.id, (pixel_gen, adj_gen, Arc::clone(&computed)));
        computed
    }

    fn open_image_adjustment(&mut self, kind: AdjustmentKind) {
        let Some(img_id) = self.selected_image_id else {
            return;
        };
        if let Some(existing) = &self.active_adjustment
            && existing.image_id == img_id
            && existing.kind == kind
        {
            return;
        }
        // If another adjustment dialog is open, cancel it cleanly before switching.
        if self.active_adjustment.is_some() {
            self.cancel_active_adjustment();
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let Some(page_uid) = doc.page_uid_at(self.current_page) else {
            return;
        };
        let Some(img) = doc.image_annotation(img_id) else {
            return;
        };

        let initial_adjustments = img.adjustments.clone();
        let pre_edit_annotations = doc.annotations_for_page(self.current_page);

        // Compute histogram from pixels with all OTHER adjustments applied (excluding `kind`).
        let (pw, ph, hist_base_raw) = if img.pixel_width.max(img.pixel_height) > MAX_ADJUST_PREVIEW_DIM {
            downsample_rgba(
                img.pixel_width,
                img.pixel_height,
                &img.rgba_unmultiplied,
                MAX_ADJUST_PREVIEW_DIM,
            )
        } else {
            (
                img.pixel_width,
                img.pixel_height,
                (*img.rgba_unmultiplied).clone(),
            )
        };
        let other_adj = initial_adjustments.without_kind(kind);
        let hist_src = if other_adj.is_identity() {
            hist_base_raw.clone()
        } else {
            apply_adjustments(&hist_base_raw, &other_adj)
        };
        let histogram = compute_histogram(&hist_src);

        let preview_base = Some((pw, ph, hist_base_raw));
        self.adjustment_preview_gen = self.adjustment_preview_gen.saturating_add(1);
        self.active_adjustment = Some(ActiveAdjustmentDialog {
            image_id: img_id,
            page_uid,
            kind,
            initial_adjustments: initial_adjustments.clone(),
            working_adjustments: initial_adjustments,
            pre_edit_annotations,
            preview_enabled: true,
            histogram,
            levels_channel: Default::default(),
            levels_drag: None,
            curves_channel: Default::default(),
            selected_curve_point: 0,
            curves_dragging: None,
            hue_sat_range: Default::default(),
            color_balance_tone: Default::default(),
            preview_base,
            preview_rgba_cache: None,
            preview_tex: None,
            preview_dirty: true,
        });
    }

    fn commit_active_adjustment(&mut self) {
        let Some(dialog) = self.active_adjustment.take() else {
            return;
        };
        let changed = dialog.working_adjustments != dialog.initial_adjustments;
        if let Some(doc) = self.doc.as_mut() {
            doc.set_image_adjustments(dialog.image_id, dialog.working_adjustments);
        }
        self.bump_image_adj_gen(dialog.image_id);
        if changed {
            self.push_undo(
                dialog.page_uid,
                UndoEntry::RestorePage(dialog.pre_edit_annotations),
            );
            self.set_status(format!("Applied {}", dialog.kind.window_title()), false);
        }
    }

    fn cancel_active_adjustment(&mut self) {
        let Some(dialog) = self.active_adjustment.take() else {
            return;
        };
        if let Some(doc) = self.doc.as_mut() {
            doc.set_image_adjustments(dialog.image_id, dialog.initial_adjustments);
        }
        self.bump_image_adj_gen(dialog.image_id);
        self.set_status(format!("Canceled {}", dialog.kind.window_title()), false);
    }

    fn reset_all_selected_image_adjustments(&mut self) {
        if self.active_adjustment.is_some() {
            self.cancel_active_adjustment();
        }
        let Some(img_id) = self.selected_image_id else {
            return;
        };
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let Some(img) = doc.image_annotation(img_id) else {
            return;
        };
        if img.adjustments.is_identity() {
            return;
        }
        let page_uid = doc.page_uid_at(self.current_page);
        let pre_snap = page_uid.map(|_| doc.annotations_for_page(self.current_page));
        doc.set_image_adjustments(img_id, ImageAdjustments::default());
        if let (Some(uid), Some(snap)) = (page_uid, pre_snap) {
            self.push_undo(uid, UndoEntry::RestorePage(snap));
        }
        self.bump_image_adj_gen(img_id);
        self.set_status("Reset all image adjustments", false);
    }

    fn show_image_adjustment_dialog(&mut self, ctx: &egui::Context) {
        let Some(dialog_img_id) = self.active_adjustment.as_ref().map(|d| d.image_id) else {
            return;
        };
        let still_exists = self
            .doc
            .as_ref()
            .and_then(|d| d.image_annotation(dialog_img_id))
            .is_some();
        if !still_exists {
            self.active_adjustment = None;
            return;
        }

        let Some(mut dialog) = self.active_adjustment.take() else {
            return;
        };
        let prev_preview = dialog.preview_enabled;
        let (outcome, changed) = show_adjustment_window(ctx, &mut dialog);

        if changed {
            if let Some(doc) = self.doc.as_mut() {
                doc.set_image_adjustments(dialog.image_id, dialog.working_adjustments.clone());
            }
            self.adjustment_preview_gen = self.adjustment_preview_gen.saturating_add(1);
        } else if dialog.preview_enabled != prev_preview {
            self.adjustment_preview_gen = self.adjustment_preview_gen.saturating_add(1);
        }

        match outcome {
            DialogOutcome::Open => {
                self.active_adjustment = Some(dialog);
            }
            DialogOutcome::Ok => {
                self.active_adjustment = Some(dialog);
                self.commit_active_adjustment();
            }
            DialogOutcome::Cancel => {
                self.active_adjustment = Some(dialog);
                self.cancel_active_adjustment();
            }
        }
    }

    fn push_undo(&mut self, page_uid: u64, entry: UndoEntry) {
        let stack = self.page_undo.entry(page_uid).or_default();
        if stack.len() >= MAX_UNDO_PER_PAGE {
            stack.remove(0);
        }
        stack.push(entry);
    }

    fn can_undo_current_page(&self) -> bool {
        let Some(doc) = &self.doc else {
            return false;
        };
        let Some(uid) = doc.page_uid_at(self.current_page) else {
            return false;
        };
        self.page_undo.get(&uid).is_some_and(|s| !s.is_empty())
            || doc.page_annotation_count(self.current_page) > 0
    }

    fn undo_current_page(&mut self) {
        let Some(uid) = self.doc.as_ref().and_then(|d| d.page_uid_at(self.current_page)) else {
            return;
        };
        self.active_stroke = None;
        self.active_eraser = None;

        let entry = self
            .page_undo
            .get_mut(&uid)
            .and_then(|s| s.pop())
            .unwrap_or(UndoEntry::LastAdded);

        match entry {
            UndoEntry::RestorePage(snapshot) => {
                if let Some(doc) = self.doc.as_mut() {
                    doc.replace_page_annotations(uid, snapshot);
                }
                self.image_textures.clear();
                self.image_pixel_gens.clear();
                self.image_adj_gens.clear();
                self.image_adjusted_rgba.clear();
                self.multiply_textures.clear();
                self.paint_textures.clear();
                self.highlight_textures.clear();
                self.selected_image_id = None;
                self.image_drag = None;
                self.active_adjustment = None;
                self.set_status("Undid last edit on page", false);
            }
            UndoEntry::LastAdded => {
                let removed = self
                    .doc
                    .as_mut()
                    .and_then(|d| d.undo_last_on_page(self.current_page));
                if let Some(removed) = removed {
                    match removed {
                        RemovedOverlayId::Image(id) => {
                            self.image_textures.remove(&id);
                            self.image_pixel_gens.remove(&id);
                            self.image_adj_gens.remove(&id);
                            self.image_adjusted_rgba.remove(&id);
                            self.multiply_textures.remove(&id);
                            if self.selected_image_id == Some(id) {
                                self.selected_image_id = None;
                                self.image_drag = None;
                                self.active_adjustment = None;
                            }
                        }
                        RemovedOverlayId::Paint(id) => {
                            self.paint_textures.remove(&id);
                        }
                        RemovedOverlayId::Highlight(id) => {
                            self.highlight_textures.remove(&id);
                        }
                        RemovedOverlayId::Text => {}
                    }
                    self.set_status("Undid last edit on page", false);
                }
            }
        }
    }

    fn load_from_path(&mut self, path: &Path) {
        self.handle_open_result(PdfDoc::try_open_path(path, None, &self.trust_store));
    }

    fn load_from_bytes(&mut self, bytes: Vec<u8>, path: Option<PathBuf>) {
        self.handle_open_result(PdfDoc::try_open_bytes(bytes, path, None, &self.trust_store));
    }

    fn handle_open_result(&mut self, result: OpenPdfResult) {
        match result {
            OpenPdfResult::Opened(doc) => {
                self.password_prompt = None;
                self.activate_document(doc);
            }
            OpenPdfResult::PasswordRequired {
                bytes,
                path,
                wrong_password,
            } => {
                let file_name = path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Locked PDF".to_string());
                self.password_prompt = Some(PasswordPrompt {
                    bytes,
                    path,
                    password_input: String::new(),
                    show_password: false,
                    error_message: if wrong_password {
                        Some("Incorrect password — please try again.".to_string())
                    } else {
                        None
                    },
                    focus_requested: true,
                });
                self.set_status(format!("Password required to open {file_name}"), false);
            }
            OpenPdfResult::Error(err) => self.set_status(err, true),
        }
    }

    fn submit_password_prompt(&mut self) {
        let Some(prompt) = self.password_prompt.take() else {
            return;
        };
        let pw = prompt.password_input.clone();
        let result = PdfDoc::try_open_bytes(
            prompt.bytes,
            prompt.path,
            Some(&pw),
            &self.trust_store,
        );
        self.handle_open_result(result);
    }

    fn import_trusted_certificate_dialog(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Import Trusted Certificate")
            .add_filter("Certificates (CER, CRT, DER, PEM)", &["cer", "crt", "der", "pem"])
            .pick_file()
        else {
            return;
        };
        match self.trust_store.import_certificate_file(&path) {
            Ok(entry) => {
                if let Some(doc) = self.doc.as_mut() {
                    doc.refresh_signatures(&self.trust_store);
                }
                self.set_status(format!("Trusted certificate '{}'", entry.name), false);
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn trust_signature_cert(&mut self, fingerprint: &str, name: &str, subject: &str) {
        match self.trust_store.trust_fingerprint(fingerprint, name, subject) {
            Ok(()) => {
                if let Some(doc) = self.doc.as_mut() {
                    doc.refresh_signatures(&self.trust_store);
                }
                self.set_status(
                    format!("Added '{name}' to Trusted Certificates — signature re-verified"),
                    false,
                );
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn untrust_fingerprint(&mut self, fingerprint: &str) {
        match self.trust_store.remove_trust(fingerprint) {
            Ok(()) => {
                if let Some(doc) = self.doc.as_mut() {
                    doc.refresh_signatures(&self.trust_store);
                }
                self.set_status("Removed certificate from Trusted Certificates", false);
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn toggle_theme(&mut self, ctx: &egui::Context) {
        self.is_dark_mode = !self.is_dark_mode;
        ctx.set_theme(if self.is_dark_mode {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
    }

    fn park_active_document(&mut self) {
        let (Some(id), Some(doc)) = (self.active_tab_id.take(), self.doc.take()) else {
            return;
        };
        let parked = ParkedDocument {
            id,
            doc,
            renderer: std::mem::take(&mut self.renderer),
            current_page: std::mem::take(&mut self.current_page),
            page_jump_input: std::mem::replace(&mut self.page_jump_input, "1".to_string()),
            zoom: std::mem::replace(&mut self.zoom, 1.0),
            tool: std::mem::replace(&mut self.tool, ToolMode::Select),
            drag_start_pt: self.drag_start_pt.take(),
            next_overlay_id: std::mem::replace(&mut self.next_overlay_id, 1),
            selected_image_id: self.selected_image_id.take(),
            image_drag: self.image_drag.take(),
            last_visible_page_rect_pt: self.last_visible_page_rect_pt.take(),
            brush_picking_color: std::mem::take(&mut self.brush_picking_color),
            clone_source_pt: self.clone_source_pt.take(),
            clone_picking_source: std::mem::take(&mut self.clone_picking_source),
            active_stroke: self.active_stroke.take(),
            active_eraser: self.active_eraser.take(),
            page_undo: std::mem::take(&mut self.page_undo),
            image_textures: std::mem::take(&mut self.image_textures),
            image_pixel_gens: std::mem::take(&mut self.image_pixel_gens),
            image_adj_gens: std::mem::take(&mut self.image_adj_gens),
            image_adjusted_rgba: std::mem::take(&mut self.image_adjusted_rgba),
            multiply_textures: std::mem::take(&mut self.multiply_textures),
            paint_textures: std::mem::take(&mut self.paint_textures),
            highlight_textures: std::mem::take(&mut self.highlight_textures),
            active_adjustment: self.active_adjustment.take(),
            adjustment_preview_gen: std::mem::replace(&mut self.adjustment_preview_gen, 1),
            show_pages_panel: self.show_pages_panel,
            show_metadata: self.show_metadata,
            show_signatures_window: self.show_signatures_window,
            status_message: self.status_message.take(),
        };
        self.parked_tabs.push(parked);
    }

    fn restore_parked_document(&mut self, target_id: u64) -> bool {
        let Some(pos) = self.parked_tabs.iter().position(|t| t.id == target_id) else {
            return false;
        };
        let parked = self.parked_tabs.remove(pos);
        self.active_tab_id = Some(parked.id);
        self.doc = Some(parked.doc);
        self.renderer = parked.renderer;
        self.current_page = parked.current_page;
        self.page_jump_input = parked.page_jump_input;
        self.zoom = parked.zoom;
        self.tool = parked.tool;
        self.drag_start_pt = parked.drag_start_pt;
        self.next_overlay_id = parked.next_overlay_id;
        self.selected_image_id = parked.selected_image_id;
        self.image_drag = parked.image_drag;
        self.last_visible_page_rect_pt = parked.last_visible_page_rect_pt;
        self.brush_picking_color = parked.brush_picking_color;
        self.clone_source_pt = parked.clone_source_pt;
        self.clone_picking_source = parked.clone_picking_source;
        self.active_stroke = parked.active_stroke;
        self.active_eraser = parked.active_eraser;
        self.page_undo = parked.page_undo;
        self.image_textures = parked.image_textures;
        self.image_pixel_gens = parked.image_pixel_gens;
        self.image_adj_gens = parked.image_adj_gens;
        self.image_adjusted_rgba = parked.image_adjusted_rgba;
        self.multiply_textures = parked.multiply_textures;
        self.paint_textures = parked.paint_textures;
        self.highlight_textures = parked.highlight_textures;
        self.active_adjustment = parked.active_adjustment;
        self.adjustment_preview_gen = parked.adjustment_preview_gen;
        self.show_pages_panel = parked.show_pages_panel;
        self.show_metadata = parked.show_metadata;
        self.show_signatures_window = parked.show_signatures_window;
        self.status_message = parked.status_message;
        true
    }

    fn switch_to_tab(&mut self, target_id: u64) {
        if self.active_tab_id == Some(target_id) {
            return;
        }
        self.park_active_document();
        self.restore_parked_document(target_id);
    }

    fn cycle_tab(&mut self, delta: isize) {
        let len = self.tab_order.len();
        if len <= 1 {
            return;
        }
        let cur_idx = self
            .active_tab_id
            .and_then(|id| self.tab_order.iter().position(|&x| x == id))
            .unwrap_or(0);
        let next_idx = (cur_idx as isize + delta).rem_euclid(len as isize) as usize;
        let next_id = self.tab_order[next_idx];
        self.switch_to_tab(next_id);
    }

    fn tab_summary(&self, id: u64) -> Option<(String, bool)> {
        if self.active_tab_id == Some(id)
            && let Some(doc) = &self.doc
        {
            return Some((doc.file_name(), doc.is_dirty()));
        }
        self.parked_tabs
            .iter()
            .find(|t| t.id == id)
            .map(|t| (t.doc.file_name(), t.doc.is_dirty()))
    }

    fn dirty_tabs_info(&self) -> Vec<(u64, String)> {
        self.tab_order
            .iter()
            .filter_map(|&id| {
                let (name, dirty) = self.tab_summary(id)?;
                dirty.then_some((id, name))
            })
            .collect()
    }

    fn request_close_tab(&mut self, tab_id: u64) {
        let Some((file_name, is_dirty)) = self.tab_summary(tab_id) else {
            return;
        };
        if is_dirty {
            self.pending_close_confirm = Some(CloseConfirmState::SingleTab { tab_id, file_name });
        } else {
            self.force_close_tab(tab_id);
        }
    }

    fn force_close_tab(&mut self, tab_id: u64) {
        let Some(order_pos) = self.tab_order.iter().position(|&id| id == tab_id) else {
            return;
        };
        self.tab_order.remove(order_pos);

        if self.active_tab_id == Some(tab_id) {
            self.active_tab_id = None;
            self.doc = None;
            self.renderer = PdfRenderer::new();
            self.current_page = 0;
            self.page_jump_input = "1".to_string();
            self.zoom = 1.0;
            self.tool = ToolMode::Select;
            self.drag_start_pt = None;
            self.next_overlay_id = 1;
            self.selected_image_id = None;
            self.image_drag = None;
            self.last_visible_page_rect_pt = None;
            self.brush_picking_color = false;
            self.clone_source_pt = None;
            self.clone_picking_source = false;
            self.page_undo.clear();
            self.clear_overlay_caches();
            self.show_metadata = false;
            self.show_signatures_window = false;

            if !self.tab_order.is_empty() {
                let fallback_idx = order_pos.min(self.tab_order.len() - 1);
                let fallback_id = self.tab_order[fallback_idx];
                self.restore_parked_document(fallback_id);
            } else {
                self.set_status("Closed document", false);
            }
        } else {
            self.parked_tabs.retain(|t| t.id != tab_id);
        }
    }

    fn request_exit_app(&mut self, ctx: &egui::Context) {
        let dirty = self.dirty_tabs_info();
        if dirty.is_empty() {
            self.allow_app_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            self.pending_close_confirm = Some(CloseConfirmState::ExitApp { dirty_files: dirty });
        }
    }

    fn find_open_tab_by_path(&self, path: &Path) -> Option<u64> {
        let canon = std::fs::canonicalize(path).ok();
        let matches = |p: &Path| -> bool {
            if let Some(c) = &canon
                && let Ok(pc) = std::fs::canonicalize(p)
            {
                return c == &pc;
            }
            p == path
        };
        if let Some(active_id) = self.active_tab_id
            && let Some(doc) = &self.doc
            && doc.path().is_some_and(|p| matches(p))
        {
            return Some(active_id);
        }
        self.parked_tabs
            .iter()
            .find(|t| t.doc.path().is_some_and(|p| matches(p)))
            .map(|t| t.id)
    }

    fn activate_document(&mut self, doc: PdfDoc) {
        // If this exact file is already open in another tab, switch to it instead of duplicating.
        if let Some(path) = doc.path()
            && let Some(existing_id) = self.find_open_tab_by_path(path)
        {
            let name = doc.file_name();
            self.switch_to_tab(existing_id);
            self.set_status(format!("Switched to already open {name}"), false);
            return;
        }

        let name = doc.file_name();
        let pages = doc.page_count();
        let rev = doc.revision();
        let was_encrypted = doc.was_encrypted();
        let sig_count = doc.signatures().len();
        let valid_count = doc
            .signatures()
            .iter()
            .filter(|s| s.status == SignatureStatus::Valid)
            .count();
        let render_pw = doc.render_password().map(str::to_string);

        let mut new_renderer = PdfRenderer::new();
        match new_renderer.sync_document(rev, Some(doc.raw_bytes()), render_pw.as_deref()) {
            Ok(()) => {
                if self.doc.is_some() {
                    self.park_active_document();
                }
                let tab_id = self.next_tab_id;
                self.next_tab_id = self.next_tab_id.saturating_add(1);
                self.active_tab_id = Some(tab_id);
                self.tab_order.push(tab_id);

                self.renderer = new_renderer;
                self.doc = Some(doc);
                self.current_page = 0;
                self.page_jump_input = "1".to_string();
                self.zoom = 1.0;
                self.tool = ToolMode::Select;
                self.drag_start_pt = None;
                self.next_overlay_id = 1;
                self.selected_image_id = None;
                self.image_drag = None;
                self.last_visible_page_rect_pt = None;
                self.brush_picking_color = false;
                self.clone_source_pt = None;
                self.clone_picking_source = false;
                self.page_undo.clear();
                self.clear_overlay_caches();
                self.show_pages_panel = true;
                self.show_metadata = false;
                self.show_signatures_window = false;

                let mut summary = format!("Opened {name} ({pages} pages)");
                if was_encrypted {
                    summary.push_str(" · Unlocked");
                }
                if sig_count > 0 {
                    summary.push_str(&format!(
                        " · {sig_count} signature(s), {valid_count} valid"
                    ));
                }
                self.set_status(summary, false);
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn sync_renderer_from_doc(&mut self) {
        if let Some(doc) = &self.doc
            && let Err(err) =
                self.renderer
                    .sync_document(doc.revision(), Some(doc.raw_bytes()), doc.render_password())
        {
            self.set_status(err, true);
        }
    }

    fn open_pdf_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Open PDF")
            .add_filter("PDF Documents", &["pdf"])
            .pick_file()
        {
            self.load_from_path(&path);
        }
    }

    fn save_current_or_as(&mut self) {
        let existing_path = self.doc.as_ref().and_then(|d| d.path().cloned());
        if let Some(path) = existing_path {
            self.save_to_path(&path);
        } else {
            self.save_as_dialog();
        }
    }

    fn save_as_dialog(&mut self) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };

        let default_name = doc.file_name();
        let mut dialog = rfd::FileDialog::new()
            .set_title("Save PDF As")
            .add_filter("PDF Documents", &["pdf"])
            .set_file_name(&default_name);

        if let Some(parent) = doc.path().and_then(|p| p.parent()) {
            dialog = dialog.set_directory(parent);
        }

        if let Some(target_path) = dialog.save_file() {
            self.save_to_path(&target_path);
        }
    }

    fn save_to_path(&mut self, target_path: &Path) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let bake_verified = self.bake_verified_sigs_on_save;
        let save_res = doc
            .save_as_with_options(target_path, bake_verified)
            .map(|()| doc.page_count());
        match save_res {
            Ok(page_count) => {
                // Keep all overlays, selection, undo history, and adjustments live so every
                // edit stays re-editable after saving!
                self.set_status(
                    format!(
                        "Saved {page_count} pages to {} (edits remain editable)",
                        target_path.display()
                    ),
                    false,
                );
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn pick_image_for_insert(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Choose Image (PNG or JPG)")
            .add_filter("Images (PNG, JPG)", &["png", "jpg", "jpeg"])
            .pick_file()
        else {
            return;
        };

        match load_image_file(&path) {
            Ok(img) => {
                let name = img.name.clone();
                self.pending_image = Some(img);
                self.tool = ToolMode::InsertImage;
                self.selected_image_id = None;
                self.image_drag = None;
                self.set_status(
                    format!("Image '{name}' ready — click or drag on the page to place it"),
                    false,
                );
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn paste_image_from_clipboard(&mut self) {
        if self.doc.is_none() {
            return;
        }
        let mut clipboard = match arboard::Clipboard::new() {
            Ok(cb) => cb,
            Err(err) => {
                self.set_status(format!("Failed to access clipboard: {err}"), true);
                return;
            }
        };
        let img = match clipboard.get_image() {
            Ok(img) => img,
            Err(_) => {
                self.set_status("Clipboard does not contain an image", false);
                return;
            }
        };
        let pixel_width = img.width as u32;
        let pixel_height = img.height as u32;
        let rgba_bytes = img.bytes.into_owned();
        self.insert_pasted_rgba(pixel_width, pixel_height, rgba_bytes);
    }

    fn insert_pasted_color_image(&mut self, color_img: &egui::ColorImage) {
        let pixel_width = color_img.width() as u32;
        let pixel_height = color_img.height() as u32;
        let pixels = color_img.pixels();
        let mut rgba_bytes = Vec::with_capacity(pixels.len() * 4);
        for px in pixels {
            rgba_bytes.extend_from_slice(&px.to_srgba_unmultiplied());
        }
        self.insert_pasted_rgba(pixel_width, pixel_height, rgba_bytes);
    }

    fn insert_pasted_rgba(&mut self, pixel_width: u32, pixel_height: u32, rgba_bytes: Vec<u8>) {
        let expected_len = (pixel_width as usize)
            .saturating_mul(pixel_height as usize)
            .saturating_mul(4);
        if pixel_width == 0 || pixel_height == 0 || rgba_bytes.len() != expected_len {
            self.set_status("Clipboard image data is empty or invalid", true);
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let Some(page_uid) = doc.page_uid_at(self.current_page) else {
            return;
        };
        let (page_w, page_h) = doc.page_display_size(self.current_page);

        let page_size = egui::vec2(page_w.max(1.0), page_h.max(1.0));
        let vis_rect = self
            .last_visible_page_rect_pt
            .unwrap_or_else(|| egui::Rect::from_min_size(egui::Pos2::ZERO, page_size));
        let (rect, was_resized) =
            compute_pasted_image_rect(pixel_width, pixel_height, page_size, vis_rect);

        if self.active_adjustment.is_some() {
            self.cancel_active_adjustment();
        }
        self.drag_start_pt = None;
        self.active_stroke = None;
        self.active_eraser = None;
        self.brush_picking_color = false;
        self.clone_picking_source = false;

        let id = self.next_overlay_id;
        self.next_overlay_id = self.next_overlay_id.saturating_add(1);
        if let Some(doc_mut) = self.doc.as_mut() {
            doc_mut.add_annotation(Annotation::Image(ImageAnnotation {
                id,
                page_uid,
                rect,
                pixel_width,
                pixel_height,
                rgba_unmultiplied: Arc::new(rgba_bytes),
                blend_mode: self.default_image_blend,
                opacity: self.default_image_opacity,
                rotation_deg: 0.0,
                adjustments: ImageAdjustments::default(),
            }));
        }
        self.push_undo(page_uid, UndoEntry::LastAdded);
        self.selected_image_id = Some(id);
        self.image_drag = None;
        self.tool = ToolMode::Select;
        if was_resized {
            self.set_status(
                format!(
                    "Pasted clipboard image ({pixel_width}×{pixel_height} px, fitted to {:.0}×{:.0} pt)",
                    rect[2], rect[3]
                ),
                false,
            );
        } else {
            self.set_status(
                format!("Pasted clipboard image ({pixel_width}×{pixel_height} px at actual size)"),
                false,
            );
        }
    }

    fn go_to_page(&mut self, target: usize) {
        if let Some(doc) = &self.doc {
            let max_idx = doc.page_count().saturating_sub(1);
            let new_page = target.min(max_idx);
            if new_page != self.current_page {
                if self.active_adjustment.is_some() {
                    self.cancel_active_adjustment();
                }
                self.selected_image_id = None;
                self.image_drag = None;
                self.drag_start_pt = None;
                self.active_stroke = None;
                self.active_eraser = None;
                self.clone_source_pt = None;
                self.brush_picking_color = false;
                if self.tool == ToolMode::CloneBrush {
                    self.clone_picking_source = true;
                }
            }
            self.current_page = new_page;
            self.page_jump_input = (self.current_page + 1).to_string();
        }
    }

    fn adjust_zoom(&mut self, delta: f32) {
        self.zoom = (self.zoom + delta).clamp(MIN_ZOOM, MAX_ZOOM);
    }

    fn apply_zoom_factor(&mut self, factor: f32) {
        self.zoom = apply_zoom_factor(self.zoom, factor);
    }

    fn reset_zoom(&mut self) {
        self.zoom = 1.0;
    }

    fn delete_selected_image(&mut self) {
        let Some(img_id) = self.selected_image_id else {
            return;
        };
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let page_uid = doc.page_uid_at(self.current_page);
        let pre_snapshot = page_uid.map(|_| doc.annotations_for_page(self.current_page));
        if doc.delete_image_annotation(img_id) {
            if let (Some(uid), Some(snap)) = (page_uid, pre_snapshot) {
                self.push_undo(uid, UndoEntry::RestorePage(snap));
            }
            self.image_textures.remove(&img_id);
            self.image_pixel_gens.remove(&img_id);
            self.image_adj_gens.remove(&img_id);
            self.image_adjusted_rgba.remove(&img_id);
            self.multiply_textures.remove(&img_id);
            self.selected_image_id = None;
            self.image_drag = None;
            if self
                .active_adjustment
                .as_ref()
                .is_some_and(|d| d.image_id == img_id)
            {
                self.active_adjustment = None;
            }
            self.set_status("Deleted inserted image", false);
        }
    }

    fn reset_selected_image_aspect(&mut self) {
        let Some(img_id) = self.selected_image_id else {
            return;
        };
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let Some(img) = doc.image_annotation(img_id) else {
            return;
        };
        let [x, y, w, _] = img.rect;
        let ratio = img.pixel_width.max(1) as f32 / img.pixel_height.max(1) as f32;
        let new_h = (w / ratio).max(MIN_IMAGE_PT);
        doc.set_image_rect(img_id, [x, y, w, new_h]);
        self.set_status("Reset image aspect ratio", false);
    }

    fn apply_selected_image_to_all_pages(&mut self) {
        let Some(img_id) = self.selected_image_id else {
            return;
        };
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let added = doc.duplicate_image_to_all_pages(img_id, &mut self.next_overlay_id);
        if added > 0 {
            self.set_status(format!("Copied image to {added} other page(s)"), false);
        } else {
            self.set_status("Document has only one page", false);
        }
    }

    // --- Multi-page editing helpers ---

    fn insert_blank_page_after_current(&mut self) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let size = doc.page_display_size(self.current_page);
        let insert_at = self.current_page + 1;
        match doc.insert_blank_page(insert_at, size) {
            Ok(new_idx) => {
                self.sync_renderer_from_doc();
                self.go_to_page(new_idx);
                self.set_status(format!("Inserted blank page {}", new_idx + 1), false);
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn duplicate_current_page(&mut self) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let src = self.current_page;
        match doc.duplicate_page(src, &mut self.next_overlay_id) {
            Ok(new_idx) => {
                self.sync_renderer_from_doc();
                self.go_to_page(new_idx);
                self.set_status(
                    format!("Duplicated page {} → {}", src + 1, new_idx + 1),
                    false,
                );
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn delete_current_page(&mut self) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let deleted = self.current_page;
        let removed_uid = doc.page_uid_at(deleted);
        match doc.delete_page(deleted) {
            Ok(new_idx) => {
                if let Some(uid) = removed_uid {
                    self.page_undo.remove(&uid);
                }
                self.selected_image_id = None;
                self.image_drag = None;
                self.active_stroke = None;
                self.active_eraser = None;
                self.sync_renderer_from_doc();
                self.go_to_page(new_idx);
                self.set_status(format!("Deleted page {}", deleted + 1), false);
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn move_current_page(&mut self, delta: isize) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let from = self.current_page;
        let to_signed = from as isize + delta;
        if to_signed < 0 || to_signed >= doc.page_count() as isize {
            return;
        }
        let to = to_signed as usize;
        match doc.move_page(from, to) {
            Ok(new_idx) => {
                self.sync_renderer_from_doc();
                self.current_page = new_idx;
                self.page_jump_input = (new_idx + 1).to_string();
                self.set_status(format!("Moved page {} → {}", from + 1, to + 1), false);
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn rotate_current_page(&mut self, delta_degrees: i64) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let idx = self.current_page;
        let res = doc.rotate_page(idx, delta_degrees).map(|()| doc.page_uid_at(idx));
        match res {
            Ok(page_uid) => {
                self.clear_overlay_caches();
                self.image_drag = None;
                self.clone_source_pt = None;
                if let Some(uid) = page_uid {
                    self.page_undo.remove(&uid);
                }
                self.sync_renderer_from_doc();
                self.set_status(
                    format!("Rotated page {} by {delta_degrees:+}°", idx + 1),
                    false,
                );
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn rotate_all_pages(&mut self, delta_degrees: i64) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        match doc.rotate_all_pages(delta_degrees) {
            Ok(()) => {
                self.clear_overlay_caches();
                self.image_drag = None;
                self.clone_source_pt = None;
                self.page_undo.clear();
                self.sync_renderer_from_doc();
                self.set_status(
                    format!("Rotated all pages by {delta_degrees:+}°"),
                    false,
                );
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn handle_drag_and_drop(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for file in dropped {
            let path = file.path().to_path_buf();
            let is_pdf = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("pdf"));
            if !is_pdf {
                self.set_status(
                    format!("Unsupported file type: {}", path.display()),
                    true,
                );
                continue;
            }
            match file.bytes() {
                Ok(bytes) => {
                    self.load_from_bytes(bytes, Some(path));
                }
                Err(_) => {
                    self.load_from_path(&path);
                }
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input() || self.password_prompt.is_some();

        let (
            open_sc,
            save_sc,
            save_as_sc,
            close_tab_sc,
            next_tab_sc,
            prev_tab_sc,
            undo_sc,
            zoom_in,
            zoom_out,
            zoom_reset,
            prev_page,
            next_page,
            esc,
            enter_key,
            delete_key,
            dec_brush,
            inc_brush,
            adj_levels,
            adj_curves,
            adj_hue_sat,
            adj_color_bal,
            pasted_image_event,
            paste_sc,
            nudge_dx,
            nudge_dy,
        ) = ctx.input(|i| {
            let cmd = i.modifiers.command;
            let shift = i.modifiers.shift;
            let step = if shift { 10.0_f32 } else { 1.0_f32 };
            let mut dx = 0.0_f32;
            let mut dy = 0.0_f32;
            let mut pasted_img: Option<Arc<egui::ColorImage>> = None;
            let mut paste_ev = false;
            if !typing {
                if i.key_pressed(egui::Key::ArrowLeft) {
                    dx -= step;
                }
                if i.key_pressed(egui::Key::ArrowRight) {
                    dx += step;
                }
                if i.key_pressed(egui::Key::ArrowUp) {
                    dy -= step;
                }
                if i.key_pressed(egui::Key::ArrowDown) {
                    dy += step;
                }
                // egui-winit intercepts Ctrl+V / Shift+Insert / Paste and emits Event::PasteImage
                // (or Event::Paste when the clipboard also has text) instead of Key::V.
                for ev in &i.events {
                    match ev {
                        egui::Event::PasteImage(img) => {
                            pasted_img = Some(Arc::clone(img));
                        }
                        egui::Event::Paste(_) => {
                            paste_ev = true;
                        }
                        _ => {}
                    }
                }
            }

            (
                cmd && i.key_pressed(egui::Key::O),
                cmd && !shift && i.key_pressed(egui::Key::S),
                cmd && shift && i.key_pressed(egui::Key::S),
                cmd && !shift && !typing && i.key_pressed(egui::Key::W),
                cmd && !shift && i.key_pressed(egui::Key::Tab),
                cmd && shift && i.key_pressed(egui::Key::Tab),
                cmd && !typing && i.key_pressed(egui::Key::Z),
                cmd && (i.key_pressed(egui::Key::Equals) || i.key_pressed(egui::Key::Plus)),
                cmd && i.key_pressed(egui::Key::Minus),
                cmd && i.key_pressed(egui::Key::Num0),
                !typing && i.key_pressed(egui::Key::PageUp),
                !typing && i.key_pressed(egui::Key::PageDown),
                i.key_pressed(egui::Key::Escape),
                !typing && i.key_pressed(egui::Key::Enter),
                !typing
                    && (i.key_pressed(egui::Key::Delete) || i.key_pressed(egui::Key::Backspace)),
                !typing && !cmd && i.key_pressed(egui::Key::OpenBracket),
                !typing && !cmd && i.key_pressed(egui::Key::CloseBracket),
                cmd && !shift && !typing && i.key_pressed(egui::Key::L),
                cmd && !shift && !typing && i.key_pressed(egui::Key::M),
                cmd && !shift && !typing && i.key_pressed(egui::Key::U),
                cmd && !shift && !typing && i.key_pressed(egui::Key::B),
                pasted_img,
                paste_ev || (cmd && !shift && !typing && i.key_pressed(egui::Key::V)),
                dx,
                dy,
            )
        });

        if open_sc {
            self.open_pdf_dialog();
        }
        if save_as_sc {
            self.save_as_dialog();
        } else if save_sc {
            self.save_current_or_as();
        }
        if close_tab_sc
            && let Some(active_id) = self.active_tab_id
        {
            self.request_close_tab(active_id);
        }
        if next_tab_sc {
            self.cycle_tab(1);
        } else if prev_tab_sc {
            self.cycle_tab(-1);
        }
        if undo_sc && self.active_adjustment.is_none() {
            self.undo_current_page();
        }
        if self.active_adjustment.is_none() && self.doc.is_some() {
            if let Some(color_img) = pasted_image_event {
                self.insert_pasted_color_image(&color_img);
            } else if paste_sc {
                self.paste_image_from_clipboard();
            }
        }
        if self.selected_image_id.is_some() && self.tool == ToolMode::Select {
            if adj_levels {
                self.open_image_adjustment(AdjustmentKind::Levels);
            } else if adj_curves {
                self.open_image_adjustment(AdjustmentKind::Curves);
            } else if adj_hue_sat {
                self.open_image_adjustment(AdjustmentKind::HueSaturation);
            } else if adj_color_bal {
                self.open_image_adjustment(AdjustmentKind::ColorBalance);
            }
        }
        if zoom_in {
            self.adjust_zoom(ZOOM_STEP);
        }
        if zoom_out {
            self.adjust_zoom(-ZOOM_STEP);
        }
        if zoom_reset {
            self.reset_zoom();
        }
        if prev_page && self.current_page > 0 {
            self.go_to_page(self.current_page - 1);
        }
        if next_page {
            self.go_to_page(self.current_page + 1);
        }
        if enter_key {
            if self.active_adjustment.is_some() {
                self.commit_active_adjustment();
            } else if self.selected_image_id.is_some() {
                self.selected_image_id = None;
                self.image_drag = None;
                self.set_status("Unselected image", false);
            }
        }
        if dec_brush || inc_brush {
            let dir = if inc_brush { 1 } else { -1 };
            match self.tool {
                ToolMode::ColorBrush => {
                    self.brush_size = adjust_brush_size(self.brush_size, dir, 2.0, 150.0);
                    self.set_status(format!("Color brush size: {:.0} pt", self.brush_size), false);
                }
                ToolMode::CloneBrush => {
                    self.clone_size = adjust_brush_size(self.clone_size, dir, 4.0, 150.0);
                    self.set_status(format!("Clone brush size: {:.0} pt", self.clone_size), false);
                }
                ToolMode::Eraser => {
                    self.eraser_size = adjust_brush_size(self.eraser_size, dir, 4.0, 150.0);
                    self.set_status(format!("Eraser size: {:.0} pt", self.eraser_size), false);
                }
                _ => {}
            }
        }
        if delete_key && self.selected_image_id.is_some() && self.active_adjustment.is_none() {
            self.delete_selected_image();
        }
        if (nudge_dx != 0.0 || nudge_dy != 0.0)
            && self.active_adjustment.is_none()
            && let Some(img_id) = self.selected_image_id
            && let Some(doc) = self.doc.as_mut()
            && let Some(img) = doc.image_annotation(img_id)
        {
            let [x, y, w, h] = img.rect;
            doc.set_image_rect(img_id, [x + nudge_dx, y + nudge_dy, w, h]);
        }
        if esc {
            if self.active_adjustment.is_some() {
                self.cancel_active_adjustment();
            } else {
                self.drag_start_pt = None;
                self.image_drag = None;
                self.selected_image_id = None;
                self.brush_picking_color = false;
                self.clone_picking_source = false;
                self.active_stroke = None;
                self.active_eraser = None;
                self.tool = ToolMode::Select;
            }
        }
    }

    fn show_toolbar(&mut self, ui: &mut egui::Ui) {
        let dark = self.is_dark_mode;
        let palette = RowPalette::for_mode(dark);
        let ctx = ui.ctx().clone();

        // Row 1: Main menu ("File"), navigation, zoom, tools with crisp vector icons, and
        // far-right Light/Dark theme toggle directly under the window close button.
        let toolbar_frame = egui::Frame::new()
            .fill(palette.toolbar_bg)
            .inner_margin(egui::Margin::symmetric(8, 5))
            .stroke(egui::Stroke::new(1.0, palette.toolbar_border));

        egui::Panel::top("lipi_toolbar")
            .frame(toolbar_frame)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let theme_tip = if self.is_dark_mode {
                            "Switch to Light Mode"
                        } else {
                            "Switch to Dark Mode"
                        };
                        if icon_only_button(
                            ui,
                            IconKind::ThemeToggle,
                            egui::vec2(26.0, 22.0),
                            theme_tip,
                        )
                        .clicked()
                        {
                            self.toggle_theme(&ctx);
                        }

                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if let Some(logo) = &self.app_logo_tex {
                                    ui.add(
                                        egui::Image::new(logo)
                                            .fit_to_exact_size(egui::vec2(22.0, 22.0)),
                                    )
                                    .on_hover_text("Lipi PDF Editor");
                                }

                                let has_doc = self.doc.is_some();
                                let is_dirty = self.doc.as_ref().is_some_and(PdfDoc::is_dirty);

                                let file_icon_color = ui.visuals().text_color();
                                icon_menu_button(
                                    ui,
                                    IconKind::File,
                                    "File",
                                    file_icon_color,
                                    file_icon_color,
                                    |ui| {
                                        ui.set_min_width(180.0);
                                        if ui
                                            .add(egui::Button::new("Open...").shortcut_text("Ctrl+O"))
                                            .clicked()
                                        {
                                            ui.close();
                                            self.open_pdf_dialog();
                                        }
                                        if ui
                                            .add_enabled(
                                                has_doc && is_dirty,
                                                egui::Button::new("Save").shortcut_text("Ctrl+S"),
                                            )
                                            .clicked()
                                        {
                                            ui.close();
                                            self.save_current_or_as();
                                        }
                                        if ui
                                            .add_enabled(
                                                has_doc,
                                                egui::Button::new("Save As...")
                                                    .shortcut_text("Ctrl+Shift+S"),
                                            )
                                            .clicked()
                                        {
                                            ui.close();
                                            self.save_as_dialog();
                                        }
                                        ui.separator();
                                        if ui
                                            .add_enabled(
                                                has_doc,
                                                egui::Button::new("Close").shortcut_text("Ctrl+W"),
                                            )
                                            .clicked()
                                        {
                                            ui.close();
                                            if let Some(id) = self.active_tab_id {
                                                self.request_close_tab(id);
                                            }
                                        }
                                        ui.separator();
                                        if ui
                                            .add(egui::Button::new("Set as Default PDF Viewer..."))
                                            .clicked()
                                        {
                                            ui.close();
                                            open_default_apps_settings();
                                            self.set_status(
                                                "Select Lipi PDF Editor for .pdf in Windows Default Apps",
                                                false,
                                            );
                                        }
                                        ui.separator();
                                        if ui
                                            .add(egui::Button::new("Exit").shortcut_text("Alt+F4"))
                                            .clicked()
                                        {
                                            ui.close();
                                            self.request_exit_app(&ctx);
                                        }
                                    },
                                );

                                ui.separator();

                                if icon_selectable_button(
                                    ui,
                                    self.show_pages_panel && has_doc,
                                    has_doc,
                                    IconKind::Pages,
                                    "Pages",
                                )
                                .clicked()
                                {
                                    self.show_pages_panel = !self.show_pages_panel;
                                }

                                let page_count = self.doc.as_ref().map_or(0, PdfDoc::page_count);
                                let can_prev = has_doc && self.current_page > 0;
                                let can_next = has_doc && self.current_page + 1 < page_count;

                                if icon_button(ui, can_prev, IconKind::Prev, "Prev").clicked() {
                                    self.go_to_page(self.current_page.saturating_sub(1));
                                }

                                if has_doc {
                                    let page_edit = ui.add(
                                        egui::TextEdit::singleline(&mut self.page_jump_input)
                                            .desired_width(34.0)
                                            .align(egui::Align2::CENTER_CENTER),
                                    );
                                    if page_edit.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                        && let Ok(parsed) = self.page_jump_input.trim().parse::<usize>()
                                        && parsed >= 1
                                    {
                                        self.go_to_page(parsed - 1);
                                    }
                                    ui.label(format!("/ {page_count}"));
                                } else {
                                    ui.label("Page 0 / 0");
                                }

                                if icon_button(ui, can_next, IconKind::Next, "Next").clicked() {
                                    self.go_to_page(self.current_page + 1);
                                }

                                ui.separator();

                                if ui
                                    .add_enabled(has_doc && self.zoom > MIN_ZOOM, egui::Button::new("−"))
                                    .clicked()
                                {
                                    self.adjust_zoom(-ZOOM_STEP);
                                }
                                ui.label(format!("{:.0}%", self.zoom * 100.0));
                                if ui
                                    .add_enabled(has_doc && self.zoom < MAX_ZOOM, egui::Button::new("+"))
                                    .clicked()
                                {
                                    self.adjust_zoom(ZOOM_STEP);
                                }
                                if ui
                                    .add_enabled(has_doc, egui::Button::new("Reset"))
                                    .clicked()
                                {
                                    self.reset_zoom();
                                }

                                ui.separator();

                                for (mode, icon) in [
                                    (ToolMode::Select, IconKind::Select),
                                    (ToolMode::AddText, IconKind::AddText),
                                    (ToolMode::Highlight, IconKind::Highlight),
                                    (ToolMode::InsertImage, IconKind::InsertImage),
                                    (ToolMode::ColorBrush, IconKind::ColorBrush),
                                    (ToolMode::CloneBrush, IconKind::CloneBrush),
                                    (ToolMode::Eraser, IconKind::Eraser),
                                ] {
                                    if icon_selectable_button(
                                        ui,
                                        self.tool == mode,
                                        true,
                                        icon,
                                        mode.label(),
                                    )
                                    .clicked()
                                    {
                                        self.tool = mode;
                                        self.drag_start_pt = None;
                                        self.image_drag = None;
                                        self.active_stroke = None;
                                        self.active_eraser = None;
                                        self.brush_picking_color = false;
                                        self.clone_picking_source =
                                            mode == ToolMode::CloneBrush
                                                && self.clone_source_pt.is_none();

                                        if mode != ToolMode::Select {
                                            if self.active_adjustment.is_some() {
                                                self.cancel_active_adjustment();
                                            }
                                            self.selected_image_id = None;
                                        }
                                        if mode == ToolMode::InsertImage
                                            && self.pending_image.is_none()
                                            && has_doc
                                        {
                                            self.pick_image_for_insert();
                                        }
                                        if mode == ToolMode::CloneBrush
                                            && self.clone_source_pt.is_none()
                                            && has_doc
                                        {
                                            self.set_status(
                                                "Click on the page (or Alt+Click) to set the Clone source point",
                                                false,
                                            );
                                        }
                                    }
                                }

                                ui.separator();

                                let can_undo = self.can_undo_current_page();
                                if icon_button(ui, can_undo, IconKind::Undo, "Undo").clicked() {
                                    self.undo_current_page();
                                }

                                if let Some(doc) = &self.doc
                                    && !doc.signatures().is_empty()
                                {
                                    let sigs = doc.signatures();
                                    let all_valid =
                                        sigs.iter().all(|s| s.status == SignatureStatus::Valid);
                                    let any_invalid =
                                        sigs.iter().any(|s| s.status == SignatureStatus::Invalid);
                                    let (label, color) = if any_invalid {
                                        (
                                            format!("Signatures ({})", sigs.len()),
                                            if dark {
                                                egui::Color32::from_rgb(245, 100, 100)
                                            } else {
                                                egui::Color32::from_rgb(190, 40, 40)
                                            },
                                        )
                                    } else if all_valid {
                                        (
                                            format!("Signatures ({})", sigs.len()),
                                            if dark {
                                                egui::Color32::from_rgb(80, 210, 105)
                                            } else {
                                                egui::Color32::from_rgb(24, 130, 50)
                                            },
                                        )
                                    } else {
                                        (
                                            format!("Signatures ({})", sigs.len()),
                                            if dark {
                                                egui::Color32::from_rgb(245, 200, 75)
                                            } else {
                                                egui::Color32::from_rgb(175, 115, 0)
                                            },
                                        )
                                    };
                                    let resp = ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new(format!("     {label}"))
                                                    .color(color),
                                            )
                                            .selected(self.show_signatures_window),
                                        )
                                        .on_hover_text(
                                            "Inspect digital signatures and manage trusted certificates",
                                        );
                                    crate::icons::paint_icon(
                                        ui.painter(),
                                        egui::Rect::from_center_size(
                                            egui::pos2(resp.rect.left() + 12.0, resp.rect.center().y),
                                            egui::vec2(14.0, 14.0),
                                        ),
                                        IconKind::Signatures,
                                        color,
                                        dark,
                                    );
                                    if resp.clicked() {
                                        self.show_signatures_window = !self.show_signatures_window;
                                    }
                                } else if icon_button(
                                    ui,
                                    has_doc,
                                    IconKind::Signatures,
                                    "Signatures",
                                )
                                .on_hover_text("Manage trusted certificates")
                                .clicked()
                                {
                                    self.show_signatures_window = !self.show_signatures_window;
                                }

                                if icon_button(ui, has_doc, IconKind::Info, "Info").clicked() {
                                    self.show_metadata = !self.show_metadata;
                                }
                            });
                        });
                    });
                });
            });

        // Row 2: Open PDF documents switcher strip (multi-document support).
        // Tab labels show at most 12 characters + ".." with full name on hover. When tabs overflow
        // the row, a non-floating horizontal scrollbar slider + left/right buttons activate so
        // users can jump smoothly between first and last open PDFs.
        if !self.tab_order.is_empty() {
            let tabs_frame = egui::Frame::new()
                .fill(palette.tabs_bg)
                .inner_margin(egui::Margin::symmetric(8, 3))
                .stroke(egui::Stroke::new(1.0, palette.tabs_border));
            let tab_ids = self.tab_order.clone();
            let mut switch_to: Option<u64> = None;
            let mut close_req: Option<u64> = None;
            let mut open_new = false;
            let tabs_overflow = self.tabs_overflow;
            let scroll_x = self.tabs_scroll_x;
            let scroll_max = self.tabs_scroll_max;
            let pending_scroll = self.tabs_pending_scroll_x.take();

            egui::Panel::top("lipi_doc_tabs")
                .frame(tabs_frame)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;

                        // Pin "+" and optional overflow "‹" / "›" arrows on the right so they
                        // remain reachable even with dozens of open PDF tabs.
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            if ui
                                .add(
                                    egui::Button::new(egui::RichText::new("+").strong())
                                        .min_size(egui::vec2(24.0, 22.0)),
                                )
                                .on_hover_text("Open another PDF (Ctrl+O)")
                                .clicked()
                            {
                                open_new = true;
                            }
                            if tabs_overflow {
                                if ui
                                    .add_enabled(
                                        scroll_x < scroll_max - 1.0,
                                        egui::Button::new("›").min_size(egui::vec2(20.0, 22.0)),
                                    )
                                    .on_hover_text("Scroll tabs right")
                                    .clicked()
                                {
                                    self.tabs_pending_scroll_x =
                                        Some((scroll_x + 180.0).min(scroll_max));
                                }
                                if ui
                                    .add_enabled(
                                        scroll_x > 1.0,
                                        egui::Button::new("‹").min_size(egui::vec2(20.0, 22.0)),
                                    )
                                    .on_hover_text("Scroll tabs left")
                                    .clicked()
                                {
                                    self.tabs_pending_scroll_x = Some((scroll_x - 180.0).max(0.0));
                                }
                            }

                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                let scroll = &mut ui.spacing_mut().scroll;
                                scroll.floating = false;
                                scroll.bar_width = 7.0;
                                scroll.bar_inner_margin = 2.0;
                                scroll.bar_outer_margin = 1.0;
                                scroll.foreground_color = false;

                                let mut sa = egui::ScrollArea::horizontal()
                                    .id_salt("lipi_tabs_scroll")
                                    .scroll_bar_visibility(
                                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                                    );
                                if let Some(target_x) = pending_scroll {
                                    sa = sa.horizontal_scroll_offset(target_x);
                                }
                                let scroll_out = sa.show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        for id in tab_ids {
                                            let Some((name, dirty)) = self.tab_summary(id) else {
                                                continue;
                                            };
                                            let is_active = self.active_tab_id == Some(id);
                                            let bg = if is_active {
                                                palette.tab_active_bg
                                            } else {
                                                palette.tab_inactive_bg
                                            };
                                            let border = if is_active {
                                                palette.accent
                                            } else {
                                                palette.tabs_border
                                            };
                                            let short_name = truncate_tab_name(&name);
                                            let label = if dirty {
                                                format!("● {short_name}")
                                            } else {
                                                short_name
                                            };
                                            let frame_out = egui::Frame::new()
                                                .fill(bg)
                                                .stroke(egui::Stroke::new(
                                                    if is_active { 1.2 } else { 1.0 },
                                                    border,
                                                ))
                                                .corner_radius(egui::CornerRadius::same(4))
                                                .inner_margin(egui::Margin::symmetric(8, 3))
                                                .show(ui, |ui| {
                                                    ui.horizontal(|ui| {
                                                        ui.spacing_mut().item_spacing.x = 6.0;
                                                        let txt = if is_active {
                                                            egui::RichText::new(label).strong()
                                                        } else {
                                                            egui::RichText::new(label)
                                                        };
                                                        let tab_resp = ui
                                                            .add(
                                                                egui::Label::new(txt)
                                                                    .sense(egui::Sense::click()),
                                                            )
                                                            .on_hover_text(format!(
                                                                "{name}\nClick to switch (Ctrl+Tab)"
                                                            ));
                                                        if tab_resp.clicked() {
                                                            switch_to = Some(id);
                                                        }
                                                        let close_resp = ui
                                                            .add(
                                                                egui::Button::new(
                                                                    egui::RichText::new("×")
                                                                        .size(12.0),
                                                                )
                                                                .frame(false)
                                                                .min_size(egui::vec2(16.0, 16.0)),
                                                            )
                                                            .on_hover_text(format!(
                                                                "Close {name} (Ctrl+W)"
                                                            ));
                                                        if close_resp.clicked() {
                                                            close_req = Some(id);
                                                        }
                                                    });
                                                });
                                            if is_active {
                                                let r = frame_out.response.rect;
                                                ui.painter().line_segment(
                                                    [
                                                        egui::pos2(r.left() + 3.0, r.top() + 1.0),
                                                        egui::pos2(r.right() - 3.0, r.top() + 1.0),
                                                    ],
                                                    egui::Stroke::new(2.0, palette.accent),
                                                );
                                            }
                                            if frame_out.response.clicked() {
                                                switch_to = Some(id);
                                            }
                                        }
                                    });
                                });

                                let max_x = (scroll_out.content_size.x
                                    - scroll_out.inner_rect.width())
                                .max(0.0);
                                self.tabs_overflow = max_x > 1.0;
                                self.tabs_scroll_max = max_x;
                                self.tabs_scroll_x =
                                    scroll_out.state.clamped_offset().x.clamp(0.0, max_x);
                            });
                        });
                    });
                });

            if let Some(id) = close_req {
                self.request_close_tab(id);
            } else if let Some(id) = switch_to {
                self.switch_to_tab(id);
            } else if open_new {
                self.open_pdf_dialog();
            }
        }

        // Row 3: Shaded fixed-height contextual options bar (always present when a document is open
        // so selecting/deselecting an image or switching tools NEVER shifts the PDF canvas).
        if self.doc.is_none() {
            return;
        }

        let selected_img_info = self.selected_image_id.and_then(|id| {
            self.doc
                .as_ref()
                .and_then(|d| d.image_annotation(id))
                .map(|img| {
                    (
                        img.id,
                        img.rect,
                        img.pixel_width,
                        img.pixel_height,
                        img.blend_mode,
                        img.opacity,
                        img.rotation_deg,
                        img.adjustments.clone(),
                    )
                })
        });

        let context_frame = egui::Frame::new()
            .fill(palette.context_bg)
            .inner_margin(egui::Margin::symmetric(8, 5))
            .stroke(egui::Stroke::new(1.0, palette.context_border));

        egui::Panel::top("lipi_context_bar")
            .exact_size(40.0)
            .frame(context_frame)
            .show(ui, |ui| {
                // Keep any overflow scrollbar thin, subtle, and below the buttons (never floating over text).
                let scroll = &mut ui.spacing_mut().scroll;
                scroll.floating = false;
                scroll.bar_width = 5.0;
                scroll.bar_inner_margin = 2.0;
                scroll.foreground_color = false;
                egui::ScrollArea::horizontal()
                    .id_salt("lipi_context_scroll")
                    .scroll_bar_visibility(
                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                    )
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.set_min_height(24.0);
                            if let Some((
                                img_id,
                                mut rect,
                                pw,
                                ph,
                                mut blend_mode,
                                mut opacity,
                                mut rotation_deg,
                                img_adjustments,
                            )) = selected_img_info
                                && self.tool == ToolMode::Select
                            {
                                ui.strong("Image:");
                                let mut changed = false;
                                ui.label("X");
                                changed |= ui
                                    .add(egui::DragValue::new(&mut rect[0]).speed(1.0).suffix(" pt"))
                                    .changed();
                                ui.label("Y");
                                changed |= ui
                                    .add(egui::DragValue::new(&mut rect[1]).speed(1.0).suffix(" pt"))
                                    .changed();
                                ui.label("W");
                                changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut rect[2])
                                            .range(MIN_IMAGE_PT..=5000.0)
                                            .speed(1.0)
                                            .suffix(" pt"),
                                    )
                                    .changed();
                                ui.label("H");
                                changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut rect[3])
                                            .range(MIN_IMAGE_PT..=5000.0)
                                            .speed(1.0)
                                            .suffix(" pt"),
                                    )
                                    .changed();
                                if changed && let Some(doc) = self.doc.as_mut() {
                                    doc.set_image_rect(img_id, rect);
                                }

                                ui.separator();
                                ui.label("Rot:");
                                let mut rot_changed = ui
                                    .add(
                                        egui::DragValue::new(&mut rotation_deg)
                                            .speed(0.5)
                                            .max_decimals(1)
                                            .suffix("°"),
                                    )
                                    .on_hover_text(
                                        "Rotate image in degrees (or drag outside any corner; hold Shift to snap 15°)",
                                    )
                                    .changed();
                                if ui
                                    .small_button("⟲ 90°")
                                    .on_hover_text("Rotate image 90° counter-clockwise")
                                    .clicked()
                                {
                                    rotation_deg -= 90.0;
                                    rot_changed = true;
                                }
                                if ui
                                    .small_button("⟳ 90°")
                                    .on_hover_text("Rotate image 90° clockwise")
                                    .clicked()
                                {
                                    rotation_deg += 90.0;
                                    rot_changed = true;
                                }
                                let norm_rot = rotation_deg.rem_euclid(360.0);
                                if norm_rot > 0.05
                                    && (360.0 - norm_rot) > 0.05
                                    && ui
                                        .small_button("0°")
                                        .on_hover_text("Reset image rotation to 0°")
                                        .clicked()
                                {
                                    rotation_deg = 0.0;
                                    rot_changed = true;
                                }
                                if rot_changed && let Some(doc) = self.doc.as_mut() {
                                    doc.set_image_rotation(img_id, rotation_deg);
                                }

                                ui.separator();
                                let mut blend_changed = false;
                                ui.label("Blend:");
                                egui::ComboBox::from_id_salt("selected_img_blend_mode")
                                    .width(92.0)
                                    .selected_text(blend_mode.label())
                                    .show_ui(ui, |ui| {
                                        for mode in ImageBlendMode::ALL {
                                            let resp = ui
                                                .selectable_value(&mut blend_mode, mode, mode.label())
                                                .on_hover_text(mode.description());
                                            if resp.changed() {
                                                blend_changed = true;
                                            }
                                        }
                                    });

                                let mut blend_pct = opacity * 100.0;
                                let slider_resp = ui
                                    .add(
                                        egui::Slider::new(&mut blend_pct, 0.0..=100.0)
                                            .suffix("%")
                                            .fixed_decimals(0),
                                    )
                                    .on_hover_text(
                                        "Adjust blend strength (0% invisible to 100% full)",
                                    );
                                if slider_resp.changed() {
                                    opacity = (blend_pct / 100.0).clamp(0.0, 1.0);
                                    blend_changed = true;
                                }
                                if blend_changed && let Some(doc) = self.doc.as_mut() {
                                    doc.set_image_blend(img_id, blend_mode, opacity);
                                    self.default_image_blend = blend_mode;
                                    self.default_image_opacity = opacity;
                                }

                                ui.separator();
                                let has_adj = !img_adjustments.is_identity();
                                let adj_accent = if ui.visuals().dark_mode {
                                    egui::Color32::from_rgb(110, 185, 255)
                                } else {
                                    egui::Color32::from_rgb(20, 95, 195)
                                };
                                let (adj_label, adj_text_color, adj_icon_color) = if has_adj {
                                    ("Adjustments • ▾", adj_accent, adj_accent)
                                } else {
                                    let base = ui.visuals().text_color();
                                    ("Adjustments ▾", base, base)
                                };
                                let adj_resp = icon_menu_button(
                                    ui,
                                    IconKind::Adjustments,
                                    adj_label,
                                    adj_text_color,
                                    adj_icon_color,
                                    |ui| {
                                    ui.set_min_width(210.0);
                                    let mut open_kind: Option<AdjustmentKind> = None;
                                    let mut reset_all = false;

                                    for kind in AdjustmentKind::ALL {
                                        let active = img_adjustments.is_kind_active(kind);
                                        let label = if active {
                                            format!("● {}", kind.menu_label())
                                        } else {
                                            format!("   {}", kind.menu_label())
                                        };
                                        let mut btn = egui::Button::new(label);
                                        if let Some(sc) = kind.shortcut_label() {
                                            btn = btn.shortcut_text(sc);
                                        }
                                        if ui.add(btn).clicked() {
                                            open_kind = Some(kind);
                                            ui.close();
                                        }
                                    }

                                    ui.separator();
                                    if ui
                                        .add_enabled(
                                            has_adj,
                                            egui::Button::new("   Reset All Adjustments"),
                                        )
                                        .clicked()
                                    {
                                        reset_all = true;
                                        ui.close();
                                    }

                                    if let Some(kind) = open_kind {
                                        self.open_image_adjustment(kind);
                                    } else if reset_all {
                                        self.reset_all_selected_image_adjustments();
                                    }
                                });
                                if has_adj {
                                    adj_resp.response.on_hover_text(format!(
                                        "Active adjustments: {}",
                                        img_adjustments.active_summary()
                                    ));
                                } else {
                                    adj_resp
                                        .response
                                        .on_hover_text("Photoshop-style image adjustments");
                                }

                                ui.separator();
                                if ui.button("Reset Ratio").clicked() {
                                    self.reset_selected_image_aspect();
                                }
                                if ui.button("Copy to All Pages").clicked() {
                                    self.apply_selected_image_to_all_pages();
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("Delete Image")
                                                .color(egui::Color32::WHITE),
                                        )
                                        .fill(egui::Color32::from_rgb(165, 42, 42)),
                                    )
                                    .clicked()
                                {
                                    self.delete_selected_image();
                                }
                                ui.weak(format!("({pw}×{ph} px)")).on_hover_text(
                                    "Hover outside corners to rotate (Shift: 15° snap) · Enter unselects · Ctrl+V pastes image",
                                );
                                return;
                            }

                            match self.tool {
                                ToolMode::Select => {
                                    ui.weak(
                                        "Click an inserted image to move, resize, rotate, or blend it · Ctrl+Wheel zooms · Enter unselects · [ / ] resizes brushes.",
                                    );
                                }
                                ToolMode::AddText => {
                                    ui.label("Text:");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.text_draft)
                                            .desired_width(220.0)
                                            .hint_text("Type text, then click page"),
                                    );
                                    ui.label("Size:");
                                    ui.add(
                                        egui::DragValue::new(&mut self.text_font_size)
                                            .range(8.0..=72.0)
                                            .speed(0.5),
                                    );
                                    ui.label("Color:");
                                    let mut color = egui::Color32::from_rgb(
                                        self.text_color[0],
                                        self.text_color[1],
                                        self.text_color[2],
                                    );
                                    if ui.color_edit_button_srgba(&mut color).changed() {
                                        self.text_color = [color.r(), color.g(), color.b()];
                                    }
                                    ui.weak("Click anywhere on the page to place text.");
                                }
                                ToolMode::Highlight => {
                                    ui.label("Highlight Color:");
                                    for (label, rgba) in [
                                        ("Yellow", [255, 235, 59, 105]),
                                        ("Green", [129, 236, 129, 105]),
                                        ("Blue", [100, 181, 246, 105]),
                                        ("Pink", [244, 143, 177, 105]),
                                    ] {
                                        let selected = self.highlight_color == rgba;
                                        if ui.selectable_label(selected, label).clicked() {
                                            self.highlight_color = rgba;
                                        }
                                    }
                                    ui.weak("Drag across the page to highlight a region.");
                                }
                                ToolMode::InsertImage => {
                                    if ui.button("Choose Image...").clicked() {
                                        self.pick_image_for_insert();
                                    }
                                    if ui
                                        .button("Paste Image")
                                        .on_hover_text(
                                            "Paste image from clipboard (Ctrl+V) at actual size, fitted to window if larger",
                                        )
                                        .clicked()
                                    {
                                        self.paste_image_from_clipboard();
                                    }
                                    ui.separator();
                                    ui.label("Blend:");
                                    egui::ComboBox::from_id_salt("insert_img_blend_mode")
                                        .width(92.0)
                                        .selected_text(self.default_image_blend.label())
                                        .show_ui(ui, |ui| {
                                            for mode in ImageBlendMode::ALL {
                                                ui.selectable_value(
                                                    &mut self.default_image_blend,
                                                    mode,
                                                    mode.label(),
                                                )
                                                .on_hover_text(mode.description());
                                            }
                                        });
                                    let mut pct = self.default_image_opacity * 100.0;
                                    if ui
                                        .add(
                                            egui::Slider::new(&mut pct, 0.0..=100.0)
                                                .suffix("%")
                                                .fixed_decimals(0),
                                        )
                                        .on_hover_text("Adjust blend strength (0% to 100%)")
                                        .changed()
                                    {
                                        self.default_image_opacity = (pct / 100.0).clamp(0.0, 1.0);
                                    }
                                    if let Some(img) = &self.pending_image {
                                        ui.label(format!(
                                            "Ready: {} ({}×{} px) — click or drag on page",
                                            img.name, img.pixel_width, img.pixel_height
                                        ));
                                    } else {
                                        ui.weak("Select a PNG or JPG image to place on the page.");
                                    }
                                }
                                ToolMode::ColorBrush => {
                                    ui.label("Color:");
                                    let mut color = egui::Color32::from_rgba_unmultiplied(
                                        self.brush_color[0],
                                        self.brush_color[1],
                                        self.brush_color[2],
                                        self.brush_color[3],
                                    );
                                    if ui.color_edit_button_srgba(&mut color).changed() {
                                        let [r, g, b, a] = color.to_srgba_unmultiplied();
                                        self.brush_color = [r, g, b, a];
                                    }

                                    for (label, rgb) in [
                                        ("BLK", [20, 20, 24]),
                                        ("WHT", [255, 255, 255]),
                                        ("RED", [215, 45, 45]),
                                        ("BLU", [28, 95, 210]),
                                        ("GRN", [34, 150, 72]),
                                        ("YLW", [245, 205, 35]),
                                    ] {
                                        let c = egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                                        let is_sel = self.brush_color[0..3] == rgb;
                                        let btn = egui::Button::new(" ")
                                            .fill(c)
                                            .stroke(egui::Stroke::new(
                                                if is_sel { 2.0 } else { 1.0 },
                                                if is_sel {
                                                    egui::Color32::from_rgb(76, 154, 255)
                                                } else {
                                                    egui::Color32::from_gray(95)
                                                },
                                            ))
                                            .min_size(egui::vec2(18.0, 18.0));
                                        if ui.add(btn).on_hover_text(label).clicked() {
                                            self.brush_color =
                                                [rgb[0], rgb[1], rgb[2], self.brush_color[3]];
                                        }
                                    }

                                    if ui
                                        .add(egui::Button::selectable(
                                            self.brush_picking_color,
                                            "Pick Color from PDF",
                                        ))
                                        .on_hover_text(
                                            "Click a point on the PDF (or hold Alt + Click) to sample its color",
                                        )
                                        .clicked()
                                    {
                                        self.brush_picking_color = !self.brush_picking_color;
                                    }

                                    ui.separator();
                                    ui.label("Size:");
                                    ui.add(
                                        egui::Slider::new(&mut self.brush_size, 2.0..=150.0)
                                            .suffix(" pt")
                                            .fixed_decimals(0),
                                    );
                                    ui.label("Smoothness:");
                                    let mut sm_pct = self.brush_smoothness * 100.0;
                                    if ui
                                        .add(
                                            egui::Slider::new(&mut sm_pct, 0.0..=100.0)
                                                .suffix("%")
                                                .fixed_decimals(0),
                                        )
                                        .on_hover_text(
                                            "0% = crisp hard edge, 100% = soft feathered brush",
                                        )
                                        .changed()
                                    {
                                        self.brush_smoothness = (sm_pct / 100.0).clamp(0.0, 1.0);
                                    }

                                    if self.brush_picking_color {
                                        ui.colored_label(
                                            egui::Color32::from_rgb(110, 210, 255),
                                            "Click anywhere on the page to capture its color.",
                                        );
                                    } else {
                                        ui.weak("Drag to paint · [ / ] size · Alt+Click picks color.");
                                    }
                                }
                                ToolMode::CloneBrush => {
                                    if ui
                                        .add(egui::Button::selectable(
                                            self.clone_picking_source,
                                            "Set Source",
                                        ))
                                        .on_hover_text(
                                            "Click the page (or hold Alt + Click) to pick the clone source point",
                                        )
                                        .clicked()
                                    {
                                        self.clone_picking_source = !self.clone_picking_source;
                                    }
                                    if self.clone_source_pt.is_some() && ui.button("Clear").clicked()
                                    {
                                        self.clone_source_pt = None;
                                        self.clone_picking_source = true;
                                    }

                                    ui.separator();
                                    ui.label("Size:");
                                    ui.add(
                                        egui::Slider::new(&mut self.clone_size, 4.0..=150.0)
                                            .suffix(" pt")
                                            .fixed_decimals(0),
                                    );
                                    ui.label("Smoothness:");
                                    let mut sm_pct = self.clone_smoothness * 100.0;
                                    if ui
                                        .add(
                                            egui::Slider::new(&mut sm_pct, 0.0..=100.0)
                                                .suffix("%")
                                                .fixed_decimals(0),
                                        )
                                        .on_hover_text(
                                            "0% = crisp hard edge, 100% = soft feathered clone",
                                        )
                                        .changed()
                                    {
                                        self.clone_smoothness = (sm_pct / 100.0).clamp(0.0, 1.0);
                                    }

                                    if self.clone_picking_source {
                                        ui.colored_label(
                                            egui::Color32::from_rgb(110, 225, 255),
                                            "Click on the page to choose the Clone source point.",
                                        );
                                    } else if let Some(src) = self.clone_source_pt {
                                        ui.weak(format!(
                                            "Source ({:.0}, {:.0} pt) · [ / ] size · Alt+Click re-picks",
                                            src.x, src.y
                                        ));
                                    } else {
                                        ui.weak("Pick a source point first.");
                                    }
                                }
                                ToolMode::Eraser => {
                                    ui.label("Size:");
                                    ui.add(
                                        egui::Slider::new(&mut self.eraser_size, 4.0..=150.0)
                                            .suffix(" pt")
                                            .fixed_decimals(0),
                                    );
                                    ui.label("Smoothness:");
                                    let mut sm_pct = self.eraser_smoothness * 100.0;
                                    if ui
                                        .add(
                                            egui::Slider::new(&mut sm_pct, 0.0..=100.0)
                                                .suffix("%")
                                                .fixed_decimals(0),
                                        )
                                        .on_hover_text(
                                            "0% = crisp hard erase, 100% = soft feathered erase",
                                        )
                                        .changed()
                                    {
                                        self.eraser_smoothness = (sm_pct / 100.0).clamp(0.0, 1.0);
                                    }
                                    ui.weak(
                                        "[ / ] size · Erases added images, highlights, brush & clone strokes.",
                                    );
                                }
                            }
                        });
                    });
            });
    }

    fn show_pages_sidebar(&mut self, ui: &mut egui::Ui) {
        if !self.show_pages_panel || self.doc.is_none() {
            return;
        }

        let ctx = ui.ctx().clone();
        let page_count = self.doc.as_ref().map_or(0, PdfDoc::page_count);
        let cur = self.current_page;

        enum PageAction {
            Select(usize),
            InsertBlank,
            Duplicate,
            Delete,
            MoveUp,
            MoveDown,
            RotateCcw,
            RotateCw,
            RotateAllCw,
        }
        let mut action: Option<PageAction> = None;

        let palette = RowPalette::for_mode(self.is_dark_mode);
        let sidebar_frame = egui::Frame::new()
            .fill(palette.sidebar_bg)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .stroke(egui::Stroke::new(1.0, palette.toolbar_border));

        egui::Panel::left("lipi_pages_panel")
            .frame(sidebar_frame)
            .resizable(true)
            .default_size(176.0)
            .min_size(148.0)
            .max_size(280.0)
            .show(ui, |ui| {
                ui.add_space(4.0);
                ui.strong(format!("Pages ({page_count})"));
                ui.add_space(4.0);

                ui.horizontal_wrapped(|ui| {
                    if ui
                        .small_button("+ Blank")
                        .on_hover_text("Insert a blank page after the current page")
                        .clicked()
                    {
                        action = Some(PageAction::InsertBlank);
                    }
                    if ui
                        .small_button("Dup")
                        .on_hover_text("Duplicate the current page")
                        .clicked()
                    {
                        action = Some(PageAction::Duplicate);
                    }
                    if ui
                        .add_enabled(page_count > 1, egui::Button::new("Del").small())
                        .on_hover_text("Delete the current page")
                        .clicked()
                    {
                        action = Some(PageAction::Delete);
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(cur > 0, egui::Button::new("↑").small())
                        .on_hover_text("Move current page earlier")
                        .clicked()
                    {
                        action = Some(PageAction::MoveUp);
                    }
                    if ui
                        .add_enabled(cur + 1 < page_count, egui::Button::new("↓").small())
                        .on_hover_text("Move current page later")
                        .clicked()
                    {
                        action = Some(PageAction::MoveDown);
                    }
                    if ui
                        .small_button("⟲ 90°")
                        .on_hover_text("Rotate current page counter-clockwise")
                        .clicked()
                    {
                        action = Some(PageAction::RotateCcw);
                    }
                    if ui
                        .small_button("⟳ 90°")
                        .on_hover_text("Rotate current page clockwise")
                        .clicked()
                    {
                        action = Some(PageAction::RotateCw);
                    }
                    if ui
                        .small_button("All ⟳")
                        .on_hover_text("Rotate all pages clockwise")
                        .clicked()
                    {
                        action = Some(PageAction::RotateAllCw);
                    }
                });

                ui.separator();

                let mut rendered_this_frame = 0usize;
                let mut need_more_thumbs = false;

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let card_w = (ui.available_width() - 8.0).max(100.0);
                        for idx in 0..page_count {
                            let is_current = idx == cur;
                            let ann_count = self
                                .doc
                                .as_ref()
                                .map_or(0, |d| d.page_annotation_count(idx));
                            let rot = self.doc.as_ref().map_or(0, |d| d.page_rotation(idx));

                            let border_color = if is_current {
                                palette.accent
                            } else if self.is_dark_mode {
                                egui::Color32::from_gray(70)
                            } else {
                                egui::Color32::from_gray(195)
                            };
                            let bg_color = if is_current {
                                if self.is_dark_mode {
                                    egui::Color32::from_rgb(42, 54, 72)
                                } else {
                                    egui::Color32::from_rgb(225, 238, 255)
                                }
                            } else if self.is_dark_mode {
                                egui::Color32::from_rgb(34, 36, 40)
                            } else {
                                egui::Color32::WHITE
                            };

                            let frame_resp = egui::Frame::new()
                                .fill(bg_color)
                                .stroke(egui::Stroke::new(
                                    if is_current { 2.0 } else { 1.0 },
                                    border_color,
                                ))
                                .corner_radius(egui::CornerRadius::same(4))
                                .inner_margin(egui::Margin::same(6))
                                .show(ui, |ui| {
                                    ui.set_width(card_w - 12.0);
                                    ui.vertical_centered(|ui| {
                                        let thumb_max = (card_w - 24.0).clamp(64.0, 128.0);
                                        let visible = ui.is_rect_visible(egui::Rect::from_min_size(
                                            ui.cursor().min,
                                            egui::vec2(thumb_max, thumb_max * 0.7),
                                        ));
                                        let allow_render =
                                            visible && rendered_this_frame < MAX_THUMBS_PER_FRAME;
                                        let had_cache = self
                                            .renderer
                                            .get_or_render_thumbnail(&ctx, idx, thumb_max, false)
                                            .is_some();

                                        let thumb = self.renderer.get_or_render_thumbnail(
                                            &ctx,
                                            idx,
                                            thumb_max,
                                            allow_render,
                                        );
                                        if !had_cache && thumb.is_some() {
                                            rendered_this_frame += 1;
                                        } else if visible && thumb.is_none() {
                                            need_more_thumbs = true;
                                        }

                                        if let Some((tex_id, t_size)) = thumb {
                                            let (t_rect, _) = ui.allocate_exact_size(
                                                t_size,
                                                egui::Sense::hover(),
                                            );
                                            let p = ui.painter();
                                            p.rect_filled(
                                                t_rect,
                                                egui::CornerRadius::ZERO,
                                                egui::Color32::WHITE,
                                            );
                                            p.image(
                                                tex_id,
                                                t_rect,
                                                egui::Rect::from_min_max(
                                                    egui::pos2(0.0, 0.0),
                                                    egui::pos2(1.0, 1.0),
                                                ),
                                                egui::Color32::WHITE,
                                            );
                                        } else {
                                            let (t_rect, _) = ui.allocate_exact_size(
                                                egui::vec2(thumb_max * 0.75, thumb_max),
                                                egui::Sense::hover(),
                                            );
                                            ui.painter().rect_filled(
                                                t_rect,
                                                egui::CornerRadius::same(2),
                                                egui::Color32::from_gray(55),
                                            );
                                            ui.painter().text(
                                                t_rect.center(),
                                                egui::Align2::CENTER_CENTER,
                                                format!("{}", idx + 1),
                                                egui::FontId::proportional(14.0),
                                                egui::Color32::from_gray(180),
                                            );
                                        }

                                        ui.add_space(3.0);
                                        let mut caption = format!("Page {}", idx + 1);
                                        if rot != 0 {
                                            caption.push_str(&format!(" ({rot}°)"));
                                        }
                                        ui.label(caption);
                                        if ann_count > 0 {
                                            let edit_color = if self.is_dark_mode {
                                                egui::Color32::from_rgb(255, 214, 102)
                                            } else {
                                                egui::Color32::from_rgb(175, 105, 0)
                                            };
                                            ui.colored_label(
                                                edit_color,
                                                format!("• {ann_count} edit(s)"),
                                            );
                                        }
                                    });
                                });

                            let resp = frame_resp.response.interact(egui::Sense::click());
                            if resp.clicked() {
                                action = Some(PageAction::Select(idx));
                            }
                            ui.add_space(6.0);
                        }
                    });

                if need_more_thumbs {
                    ctx.request_repaint();
                }
            });

        if let Some(act) = action {
            match act {
                PageAction::Select(idx) => self.go_to_page(idx),
                PageAction::InsertBlank => self.insert_blank_page_after_current(),
                PageAction::Duplicate => self.duplicate_current_page(),
                PageAction::Delete => self.delete_current_page(),
                PageAction::MoveUp => self.move_current_page(-1),
                PageAction::MoveDown => self.move_current_page(1),
                PageAction::RotateCcw => self.rotate_current_page(-90),
                PageAction::RotateCw => self.rotate_current_page(90),
                PageAction::RotateAllCw => self.rotate_all_pages(90),
            }
        }
    }

    fn show_status_bar(&mut self, ui: &mut egui::Ui) {
        let palette = RowPalette::for_mode(self.is_dark_mode);
        let status_frame = egui::Frame::new()
            .fill(palette.status_bg)
            .inner_margin(egui::Margin::symmetric(8, 4))
            .stroke(egui::Stroke::new(1.0, palette.toolbar_border));

        egui::Panel::bottom("lipi_status_bar")
            .frame(status_frame)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if let Some(doc) = &self.doc {
                        let dirty_mark = if doc.is_dirty() { "*" } else { "" };
                        let lock_tag = if doc.was_encrypted() {
                            "  |  Unlocked"
                        } else {
                            ""
                        };
                        let open_tag = if self.tab_order.len() > 1 {
                            format!("  |  {} open", self.tab_order.len())
                        } else {
                            String::new()
                        };
                        ui.label(format!(
                            "{}{}  |  PDF {}  |  {} pages  |  Live edits: {}{lock_tag}{open_tag}",
                            doc.file_name(),
                            dirty_mark,
                            doc.metadata().version,
                            doc.page_count(),
                            doc.total_edit_count()
                        ));
                        if let Some(size) = self.renderer.page_base_size(self.current_page) {
                            ui.label(format!("|  {:.0} × {:.0} pt", size.x, size.y));
                        }
                    } else {
                        ui.label("No document loaded");
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some((msg, is_error)) = &self.status_message {
                            let color = if *is_error {
                                if self.is_dark_mode {
                                    egui::Color32::from_rgb(245, 110, 110)
                                } else {
                                    egui::Color32::from_rgb(190, 35, 35)
                                }
                            } else if self.is_dark_mode {
                                egui::Color32::from_rgb(150, 215, 160)
                            } else {
                                egui::Color32::from_rgb(28, 125, 48)
                            };
                            ui.colored_label(color, msg);
                        }
                    });
                });
            });
    }

    fn show_metadata_window(&mut self, ctx: &egui::Context) {
        if !self.show_metadata {
            return;
        }
        let Some(doc) = &self.doc else {
            self.show_metadata = false;
            return;
        };

        let meta = doc.metadata().clone();
        let file_name = doc.file_name();
        let page_count = doc.page_count();
        let mut open = self.show_metadata;

        egui::Window::new("Document Info")
            .open(&mut open)
            .resizable(false)
            .show(ctx, |ui| {
                egui::Grid::new("pdf_meta_grid")
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        let rows = [
                            ("File", file_name),
                            ("Pages", page_count.to_string()),
                            ("PDF Version", meta.version),
                            ("Title", meta.title.unwrap_or_else(|| "—".to_string())),
                            ("Author", meta.author.unwrap_or_else(|| "—".to_string())),
                            ("Subject", meta.subject.unwrap_or_else(|| "—".to_string())),
                            ("Creator", meta.creator.unwrap_or_else(|| "—".to_string())),
                            ("Producer", meta.producer.unwrap_or_else(|| "—".to_string())),
                        ];
                        for (k, v) in rows {
                            ui.strong(k);
                            ui.label(v);
                            ui.end_row();
                        }
                    });
            });

        self.show_metadata = open;
    }

    fn show_canvas(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();

        let palette = RowPalette::for_mode(self.is_dark_mode);
        let canvas_frame = egui::Frame::new()
            .fill(palette.canvas_bg)
            .inner_margin(egui::Margin::ZERO);

        egui::CentralPanel::default()
            .frame(canvas_frame)
            .show(ui, |ui| {
            if self.doc.is_none() {
                ui.centered_and_justified(|ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.24);
                        if let Some(logo) = &self.app_logo_tex {
                            ui.add(
                                egui::Image::new(logo).fit_to_exact_size(egui::vec2(96.0, 96.0)),
                            );
                            ui.add_space(10.0);
                        }
                        ui.heading("Lipi PDF Editor");
                        ui.add_space(8.0);
                        ui.label(
                            "Use File → Open... (Ctrl+O) or drag and drop PDF files here to start editing.",
                        );
                        ui.add_space(12.0);
                        if ui.button("Open PDF...").clicked() {
                            self.open_pdf_dialog();
                        }
                    });
                });
                return;
            }

            let canvas_rect = ui.max_rect();
            let (zoom_factor, pointer_in_canvas) = ctx.input(|i| {
                let over_canvas = i
                    .pointer
                    .hover_pos()
                    .is_some_and(|p| canvas_rect.contains(p));
                let mut zf = i.zoom_delta();
                if (zf - 1.0).abs() <= 1e-4 && (i.modifiers.ctrl || i.modifiers.command) {
                    let raw_y = i.smooth_scroll_delta.y;
                    if raw_y.abs() > 0.0 {
                        zf = (raw_y * 0.005).exp();
                    }
                }
                (zf, over_canvas)
            });
            if self.password_prompt.is_none()
                && pointer_in_canvas
                && (zoom_factor - 1.0).abs() > 1e-4
            {
                self.apply_zoom_factor(zoom_factor);
            }

            let rendered = match self
                .renderer
                .get_or_render_page(&ctx, self.current_page, self.zoom)
            {
                Ok(page) => page,
                Err(err) => {
                    ui.centered_and_justified(|ui| {
                        ui.colored_label(egui::Color32::LIGHT_RED, err);
                    });
                    return;
                }
            };

            let avail = ui.available_size();
            let display_size = rendered.display_size;
            let margin = 32.0;

            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let content_w = (display_size.x + margin * 2.0).max(avail.x);
                    let content_h = (display_size.y + margin * 2.0).max(avail.y);
                    let (container_rect, _) = ui.allocate_exact_size(
                        egui::vec2(content_w, content_h),
                        egui::Sense::hover(),
                    );

                    let page_origin = egui::pos2(
                        container_rect.center().x - display_size.x * 0.5,
                        container_rect.center().y - display_size.y * 0.5,
                    );
                    let page_rect = egui::Rect::from_min_size(page_origin, display_size);
                    let clip_rect = ui.clip_rect();
                    let vis_screen = page_rect.intersect(clip_rect);
                    self.last_visible_page_rect_pt =
                        if vis_screen.width() > 1.0 && vis_screen.height() > 1.0 {
                            let inv_zoom = 1.0 / self.zoom.max(0.05);
                            Some(egui::Rect::from_min_max(
                                egui::pos2(
                                    ((vis_screen.min.x - page_origin.x) * inv_zoom)
                                        .clamp(0.0, rendered.base_size.x),
                                    ((vis_screen.min.y - page_origin.y) * inv_zoom)
                                        .clamp(0.0, rendered.base_size.y),
                                ),
                                egui::pos2(
                                    ((vis_screen.max.x - page_origin.x) * inv_zoom)
                                        .clamp(0.0, rendered.base_size.x),
                                    ((vis_screen.max.y - page_origin.y) * inv_zoom)
                                        .clamp(0.0, rendered.base_size.y),
                                ),
                            ))
                        } else {
                            Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                rendered.base_size,
                            ))
                        };
                    let page_response = ui.interact(
                        page_rect,
                        ui.scope_id()
                            .with(("pdf_page", self.active_tab_id, self.current_page)),
                        egui::Sense::click_and_drag(),
                    );

                    let painter = ui.painter_at(container_rect);

                    painter.rect_filled(
                        page_rect.translate(egui::vec2(4.0, 5.0)),
                        egui::CornerRadius::ZERO,
                        egui::Color32::from_black_alpha(70),
                    );
                    painter.rect_filled(
                        page_rect,
                        egui::CornerRadius::ZERO,
                        egui::Color32::WHITE,
                    );
                    painter.image(
                        rendered.texture_id,
                        page_rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                    painter.rect_stroke(
                        page_rect,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(1.0, egui::Color32::from_gray(90)),
                        egui::StrokeKind::Outside,
                    );

                    let doc_revision = self.doc.as_ref().map_or(0, PdfDoc::revision);
                    let page_anns = self
                        .doc
                        .as_ref()
                        .map(|d| d.annotations_for_page(self.current_page))
                        .unwrap_or_default();

                    for ann in &page_anns {
                        self.paint_annotation(
                            &ctx,
                            &painter,
                            page_origin,
                            rendered.base_size,
                            &rendered.image,
                            doc_revision,
                            ann,
                        );
                    }

                    // Draw active in-progress Color Brush / Clone Brush stroke on top
                    if let Some(stroke) = self.active_stroke.as_mut()
                        && stroke.has_dab
                    {
                        if stroke.dirty_tex {
                            let img = egui::ColorImage::from_rgba_unmultiplied(
                                [stroke.grid_w, stroke.grid_h],
                                &stroke.rgba,
                            );
                            if let Some(tex) = stroke.texture.as_mut() {
                                tex.set(img, egui::TextureOptions::LINEAR);
                            } else {
                                stroke.texture = Some(ctx.load_texture(
                                    "lipi_active_stroke",
                                    img,
                                    egui::TextureOptions::LINEAR,
                                ));
                            }
                            stroke.dirty_tex = false;
                        }
                        if let Some(tex) = &stroke.texture {
                            painter.image(
                                tex.id(),
                                page_rect,
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                                egui::Color32::WHITE,
                            );
                        }
                    }

                    // Draw Adobe Acrobat-style digital signature overlays:
                    // - Valid: clean white card replacing baked "Signature Not Verified" + yellow '?'
                    //   with "Signature Verified", signer info, and crisp green tick.
                    // - Untrusted: clean dashed amber border + subtle clickable badge (avoids doubling PDF's own '?').
                    // - Invalid: red border + red 'X'.
                    if self.show_signature_badges
                        && let Some(doc) = &self.doc
                    {
                        let page_sigs = doc.signatures_for_page(self.current_page);
                        for sig in &page_sigs {
                            if sig.display_rect[2] > 1.0 && sig.display_rect[3] > 1.0 {
                                let sig_rect = self.image_screen_rect(page_origin, sig.display_rect);
                                paint_signature_badge(&painter, sig_rect, page_rect, sig);
                                let sig_resp = ui.interact(
                                    sig_rect,
                                    ui.scope_id().with(("sig_badge", &sig.field_name)),
                                    egui::Sense::click(),
                                );
                                if sig_resp
                                    .on_hover_text(format!(
                                        "{}\nSigner: {}\n{}\nClick to view details / trust certificate.",
                                        sig.status.label(),
                                        sig.signer_name,
                                        sig.detail
                                    ))
                                    .clicked()
                                {
                                    self.show_signatures_window = true;
                                }
                            }
                        }
                    }

                    // Draw Photoshop-style selection bounding box, 8 handles, and delete button
                    if let Some(sel_id) = self.selected_image_id
                        && let Some(Annotation::Image(sel_img)) = page_anns
                            .iter()
                            .find(|a| matches!(a, Annotation::Image(i) if i.id == sel_id))
                    {
                        let shift_held = ctx.input(|i| i.modifiers.shift);
                        self.paint_image_selection_overlay(
                            &painter,
                            page_origin,
                            sel_img,
                            shift_held,
                        );
                    }

                    self.handle_page_interaction(
                        &ctx,
                        &painter,
                        &page_response,
                        ui.rect_contains_pointer(container_rect),
                        page_origin,
                        rendered.base_size,
                        &rendered.image,
                        &page_anns,
                    );
                });
        });

        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let screen_rect = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                ui.scope_id().with("drop_overlay"),
            ));
            painter.rect_filled(
                screen_rect,
                egui::CornerRadius::ZERO,
                egui::Color32::from_rgba_unmultiplied(20, 40, 80, 150),
            );
            painter.text(
                screen_rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drop PDF file to open",
                egui::FontId::proportional(24.0),
                egui::Color32::WHITE,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_annotation(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        page_origin: egui::Pos2,
        page_base_size: egui::Vec2,
        page_image: &egui::ColorImage,
        doc_revision: u64,
        ann: &Annotation,
    ) {
        let zoom = self.zoom;
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        match ann {
            Annotation::Highlight(h) => {
                let rect = egui::Rect::from_min_size(
                    page_origin + egui::vec2(h.rect[0] * zoom, h.rect[1] * zoom),
                    egui::vec2(h.rect[2] * zoom, h.rect[3] * zoom),
                );
                if let Some(mask) = &h.mask {
                    let tex = self.highlight_textures.entry(h.id).or_insert_with(|| {
                        let color_img = build_masked_highlight_image(h.color, mask);
                        ctx.load_texture(
                            format!("lipi_hl_{}", h.id),
                            color_img,
                            egui::TextureOptions::LINEAR,
                        )
                    });
                    painter.image(tex.id(), rect, uv, egui::Color32::WHITE);
                } else {
                    let fill = egui::Color32::from_rgba_unmultiplied(
                        h.color[0],
                        h.color[1],
                        h.color[2],
                        h.color[3],
                    );
                    painter.rect_filled(rect, egui::CornerRadius::same(2), fill);
                }
            }
            Annotation::Text(t) => {
                let pos = page_origin + egui::vec2(t.x * zoom, t.y * zoom);
                let color = egui::Color32::from_rgb(t.color[0], t.color[1], t.color[2]);
                painter.text(
                    pos,
                    egui::Align2::LEFT_TOP,
                    &t.text,
                    egui::FontId::proportional(t.font_size * zoom),
                    color,
                );
            }
            Annotation::Image(img) => {
                let opacity = img.opacity.clamp(0.0, 1.0);
                if opacity <= 0.001 {
                    return;
                }

                let rect = egui::Rect::from_min_size(
                    page_origin + egui::vec2(img.rect[0] * zoom, img.rect[1] * zoom),
                    egui::vec2(img.rect[2] * zoom, img.rect[3] * zoom),
                );

                // While an adjustment dialog is open for this image, render its fast preview buffer
                // (so slider/curve drags stay smooth even on huge photos and Preview toggles cleanly).
                let is_adjusting = self
                    .active_adjustment
                    .as_ref()
                    .is_some_and(|d| d.image_id == img.id);

                if is_adjusting {
                    let preview_gen = self.adjustment_preview_gen;
                    let (pw, ph) = {
                        let dialog = self.active_adjustment.as_mut().unwrap();
                        let active_adj = if dialog.preview_enabled {
                            &dialog.working_adjustments
                        } else {
                            &dialog.initial_adjustments
                        };
                        let (bw, bh, base_buf) = dialog.preview_base.as_ref().unwrap();
                        if dialog.preview_dirty || dialog.preview_rgba_cache.is_none() {
                            let out_rgba = if active_adj.is_identity() {
                                base_buf.clone()
                            } else {
                                apply_adjustments(base_buf, active_adj)
                            };
                            if img.blend_mode == ImageBlendMode::Normal {
                                let color_img = egui::ColorImage::from_rgba_unmultiplied(
                                    [*bw as usize, *bh as usize],
                                    &out_rgba,
                                );
                                if let Some(tex) = dialog.preview_tex.as_mut() {
                                    tex.set(color_img, egui::TextureOptions::LINEAR);
                                } else {
                                    dialog.preview_tex = Some(ctx.load_texture(
                                        format!("lipi_img_adj_prev_{}", img.id),
                                        color_img,
                                        egui::TextureOptions::LINEAR,
                                    ));
                                }
                            } else {
                                dialog.preview_tex = None;
                            }
                            dialog.preview_rgba_cache = Some(out_rgba);
                            dialog.preview_dirty = false;
                        } else if img.blend_mode == ImageBlendMode::Normal
                            && dialog.preview_tex.is_none()
                            && let Some(cached) = dialog.preview_rgba_cache.as_ref()
                        {
                            let color_img = egui::ColorImage::from_rgba_unmultiplied(
                                [*bw as usize, *bh as usize],
                                cached,
                            );
                            dialog.preview_tex = Some(ctx.load_texture(
                                format!("lipi_img_adj_prev_{}", img.id),
                                color_img,
                                egui::TextureOptions::LINEAR,
                            ));
                        }
                        (*bw, *bh)
                    };

                    match img.blend_mode {
                        ImageBlendMode::Normal => {
                            if let Some(tex) = self
                                .active_adjustment
                                .as_ref()
                                .and_then(|d| d.preview_tex.as_ref())
                            {
                                let alpha_u8 = (opacity * 255.0).round() as u8;
                                paint_rotated_image(
                                    painter,
                                    tex.id(),
                                    rect,
                                    img.rotation_deg,
                                    egui::Color32::from_white_alpha(alpha_u8),
                                );
                            }
                        }
                        ImageBlendMode::Multiply => {
                            let pixel_gen = self.image_pixel_gens.get(&img.id).copied().unwrap_or(0);
                            let key = MultiplyCacheKey {
                                doc_revision,
                                page_index: self.current_page,
                                page_w: page_image.width(),
                                page_h: page_image.height(),
                                opacity_milli: (opacity * 1000.0).round() as u32,
                                rotation_milli: (img.rotation_deg.rem_euclid(360.0) * 1000.0)
                                    .round() as u32,
                                rect_bits: img.rect.map(f32::to_bits),
                                pixel_gen,
                                adj_gen: preview_gen,
                            };
                            let need_rebuild = self
                                .multiply_textures
                                .get(&img.id)
                                .is_none_or(|(k, _)| *k != key);
                            if need_rebuild
                                && let Some(preview_rgba) = self
                                    .active_adjustment
                                    .as_ref()
                                    .and_then(|d| d.preview_rgba_cache.as_deref())
                            {
                                let composited = composite_image_multiply_with_rgba(
                                    img.rect,
                                    img.rotation_deg,
                                    pw,
                                    ph,
                                    preview_rgba,
                                    page_base_size,
                                    page_image,
                                    opacity,
                                );
                                let tex = ctx.load_texture(
                                    format!("lipi_img_mul_{}", img.id),
                                    composited,
                                    egui::TextureOptions::LINEAR,
                                );
                                self.multiply_textures.insert(img.id, (key, tex));
                            }
                            if let Some((_, tex)) = self.multiply_textures.get(&img.id) {
                                paint_rotated_image(
                                    painter,
                                    tex.id(),
                                    rect,
                                    img.rotation_deg,
                                    egui::Color32::WHITE,
                                );
                            }
                        }
                    }
                    return;
                }

                match img.blend_mode {
                    ImageBlendMode::Normal => {
                        let effective_rgba = self.cached_adjusted_rgba(img);
                        let tex = self.image_textures.entry(img.id).or_insert_with(|| {
                            let color_img = egui::ColorImage::from_rgba_unmultiplied(
                                [img.pixel_width as usize, img.pixel_height as usize],
                                &effective_rgba,
                            );
                            ctx.load_texture(
                                format!("lipi_img_{}", img.id),
                                color_img,
                                egui::TextureOptions::LINEAR,
                            )
                        });
                        let alpha_u8 = (opacity * 255.0).round() as u8;
                        paint_rotated_image(
                            painter,
                            tex.id(),
                            rect,
                            img.rotation_deg,
                            egui::Color32::from_white_alpha(alpha_u8),
                        );
                    }
                    ImageBlendMode::Multiply => {
                        let pixel_gen = self.image_pixel_gens.get(&img.id).copied().unwrap_or(0);
                        let adj_gen = self.image_adj_gens.get(&img.id).copied().unwrap_or(0);
                        let key = MultiplyCacheKey {
                            doc_revision,
                            page_index: self.current_page,
                            page_w: page_image.width(),
                            page_h: page_image.height(),
                            opacity_milli: (opacity * 1000.0).round() as u32,
                            rotation_milli: (img.rotation_deg.rem_euclid(360.0) * 1000.0).round()
                                as u32,
                            rect_bits: img.rect.map(f32::to_bits),
                            pixel_gen,
                            adj_gen,
                        };

                        let need_rebuild = self
                            .multiply_textures
                            .get(&img.id)
                            .is_none_or(|(k, _)| *k != key);
                        if need_rebuild {
                            let effective_rgba = self.cached_adjusted_rgba(img);
                            let composited = composite_image_multiply_with_rgba(
                                img.rect,
                                img.rotation_deg,
                                img.pixel_width,
                                img.pixel_height,
                                &effective_rgba,
                                page_base_size,
                                page_image,
                                opacity,
                            );
                            let tex = ctx.load_texture(
                                format!("lipi_img_mul_{}", img.id),
                                composited,
                                egui::TextureOptions::LINEAR,
                            );
                            self.multiply_textures.insert(img.id, (key, tex));
                        }

                        if let Some((_, tex)) = self.multiply_textures.get(&img.id) {
                            paint_rotated_image(
                                painter,
                                tex.id(),
                                rect,
                                img.rotation_deg,
                                egui::Color32::WHITE,
                            );
                        }
                    }
                }
            }
            Annotation::Paint(p) => {
                let rect = egui::Rect::from_min_size(
                    page_origin + egui::vec2(p.rect[0] * zoom, p.rect[1] * zoom),
                    egui::vec2(p.rect[2] * zoom, p.rect[3] * zoom),
                );
                let tex = self.paint_textures.entry(p.id).or_insert_with(|| {
                    let color_img = egui::ColorImage::from_rgba_unmultiplied(
                        [p.pixel_width as usize, p.pixel_height as usize],
                        &p.rgba_unmultiplied,
                    );
                    ctx.load_texture(
                        format!("lipi_paint_{}", p.id),
                        color_img,
                        egui::TextureOptions::LINEAR,
                    )
                });
                painter.image(tex.id(), rect, uv, egui::Color32::WHITE);
            }
        }
    }

    fn paint_image_selection_overlay(
        &self,
        painter: &egui::Painter,
        page_origin: egui::Pos2,
        img: &ImageAnnotation,
        shift_held: bool,
    ) {
        let img_rect = self.image_screen_rect(page_origin, img.rect);
        let center = img_rect.center();
        let size = img_rect.size();
        let rot = img.rotation_deg;
        let accent = egui::Color32::from_rgb(41, 145, 255);

        let corners = rotated_rect_corners(center, size, rot);
        painter.add(egui::Shape::closed_line(
            corners.to_vec(),
            egui::Stroke::new(1.5, accent),
        ));

        for handle in ResizeHandle::ALL {
            let h_center = rotated_handle_pos(center, size, rot, handle);
            let h_rect = egui::Rect::from_center_size(
                h_center,
                egui::vec2(HANDLE_HALF_PX * 2.0, HANDLE_HALF_PX * 2.0),
            );
            painter.rect_filled(h_rect, egui::CornerRadius::same(1), egui::Color32::WHITE);
            painter.rect_stroke(
                h_rect,
                egui::CornerRadius::same(1),
                egui::Stroke::new(1.5, accent),
                egui::StrokeKind::Inside,
            );
        }

        let del_center = delete_button_center(center, size, rot);
        painter.circle_filled(
            del_center,
            DELETE_BTN_RADIUS_PX,
            egui::Color32::from_rgb(205, 55, 55),
        );
        painter.circle_stroke(
            del_center,
            DELETE_BTN_RADIUS_PX,
            egui::Stroke::new(1.0, egui::Color32::WHITE),
        );
        painter.text(
            del_center,
            egui::Align2::CENTER_CENTER,
            "×",
            egui::FontId::proportional(13.0),
            egui::Color32::WHITE,
        );

        let pct = (img.opacity * 100.0).round() as i32;
        let blend_tag = if img.blend_mode != ImageBlendMode::Normal || pct < 100 {
            format!(" · {} {pct}%", img.blend_mode.label())
        } else {
            String::new()
        };
        let norm_rot = rot.rem_euclid(360.0);
        let is_rotating = matches!(
            self.image_drag,
            Some(ImageDragState {
                action: ImageDragAction::Rotate { .. },
                ..
            })
        );
        let is_resizing = matches!(
            self.image_drag,
            Some(ImageDragState {
                action: ImageDragAction::Resize(_),
                ..
            })
        );
        let rot_tag = if is_rotating || (norm_rot > 0.05 && (360.0 - norm_rot) > 0.05) {
            format!(" · {norm_rot:.1}°")
        } else {
            String::new()
        };
        let badge_text = if is_rotating && shift_held {
            format!("{norm_rot:.0}°  [Snap 15°]")
        } else if is_rotating {
            format!("{norm_rot:.1}°  [Shift: Snap 15°]")
        } else if shift_held && is_resizing {
            format!(
                "{:.0} × {:.0} pt{rot_tag}{blend_tag}  [Ratio Locked]",
                img.rect[2], img.rect[3]
            )
        } else if shift_held {
            format!(
                "{:.0} × {:.0} pt{rot_tag}{blend_tag}  [Shift: Lock Ratio]",
                img.rect[2], img.rect[3]
            )
        } else {
            format!(
                "{:.0} × {:.0} pt{rot_tag}{blend_tag}",
                img.rect[2], img.rect[3]
            )
        };

        let aabb = rotated_rect_aabb(center, size, rot);
        let badge_y = if del_center.y > aabb.center().y {
            aabb.top() - 16.0
        } else {
            aabb.bottom() + 16.0
        };
        let badge_pos = egui::pos2(aabb.center().x, badge_y);
        let galley = painter.layout_no_wrap(
            badge_text,
            egui::FontId::proportional(11.0),
            egui::Color32::WHITE,
        );
        let bg_rect =
            egui::Rect::from_center_size(badge_pos, galley.size() + egui::vec2(10.0, 4.0));
        painter.rect_filled(
            bg_rect,
            egui::CornerRadius::same(3),
            egui::Color32::from_black_alpha(190),
        );
        painter.galley(
            bg_rect.min + egui::vec2(5.0, 2.0),
            galley,
            egui::Color32::WHITE,
        );
    }

    fn image_screen_rect(&self, page_origin: egui::Pos2, rect_pt: [f32; 4]) -> egui::Rect {
        egui::Rect::from_min_size(
            page_origin + egui::vec2(rect_pt[0] * self.zoom, rect_pt[1] * self.zoom),
            egui::vec2(rect_pt[2] * self.zoom, rect_pt[3] * self.zoom),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_page_interaction(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        response: &egui::Response,
        pointer_in_canvas: bool,
        page_origin: egui::Pos2,
        base_size: egui::Vec2,
        page_image: &egui::ColorImage,
        page_anns: &[Annotation],
    ) {
        let zoom = self.zoom;
        let to_page_pt_clamped = |screen_pos: egui::Pos2| -> egui::Pos2 {
            let rel = (screen_pos - page_origin) / zoom;
            egui::pos2(rel.x.clamp(0.0, base_size.x), rel.y.clamp(0.0, base_size.y))
        };
        let to_page_pt_unclamped = |screen_pos: egui::Pos2| -> egui::Pos2 {
            let rel = (screen_pos - page_origin) / zoom;
            egui::pos2(rel.x, rel.y)
        };

        match self.tool {
            ToolMode::Select => {
                self.handle_select_and_image_transform(
                    ctx,
                    pointer_in_canvas,
                    page_origin,
                    base_size,
                    page_anns,
                    to_page_pt_unclamped,
                );
            }
            ToolMode::AddText => {
                if let Some(hover) = response.hover_pos() {
                    ctx.set_cursor_icon(egui::CursorIcon::Text);
                    if !self.text_draft.trim().is_empty() {
                        painter.text(
                            hover,
                            egui::Align2::LEFT_TOP,
                            &self.text_draft,
                            egui::FontId::proportional(self.text_font_size * self.zoom),
                            egui::Color32::from_rgba_unmultiplied(
                                self.text_color[0],
                                self.text_color[1],
                                self.text_color[2],
                                140,
                            ),
                        );
                    }
                }
                if response.clicked()
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    let pt = to_page_pt_clamped(pos);
                    let content = self.text_draft.trim().to_string();
                    if content.is_empty() {
                        self.set_status("Enter some text in the toolbar before placing", true);
                    } else if let Some(doc) = self.doc.as_mut()
                        && let Some(page_uid) = doc.page_uid_at(self.current_page)
                    {
                        doc.add_annotation(Annotation::Text(TextAnnotation {
                            page_uid,
                            x: pt.x,
                            y: pt.y,
                            text: content,
                            font_size: self.text_font_size,
                            color: self.text_color,
                        }));
                        self.push_undo(page_uid, UndoEntry::LastAdded);
                        self.set_status("Added text annotation", false);
                    }
                }
            }
            ToolMode::Highlight => {
                if response.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                }
                if response.drag_started()
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    self.drag_start_pt = Some(to_page_pt_clamped(pos));
                }
                if let (Some(start), Some(cur)) =
                    (self.drag_start_pt, response.interact_pointer_pos())
                {
                    let cur_pt = to_page_pt_clamped(cur);
                    let preview_rect = egui::Rect::from_two_pos(
                        page_origin + start.to_vec2() * self.zoom,
                        page_origin + cur_pt.to_vec2() * self.zoom,
                    );
                    let preview_fill = egui::Color32::from_rgba_unmultiplied(
                        self.highlight_color[0],
                        self.highlight_color[1],
                        self.highlight_color[2],
                        self.highlight_color[3],
                    );
                    painter.rect_filled(preview_rect, egui::CornerRadius::same(2), preview_fill);
                }
                if response.drag_stopped()
                    && let Some(start) = self.drag_start_pt.take()
                {
                    let end = response
                        .interact_pointer_pos()
                        .map(to_page_pt_clamped)
                        .unwrap_or(start);
                    let min_x = start.x.min(end.x);
                    let min_y = start.y.min(end.y);
                    let w = (start.x - end.x).abs();
                    let h = (start.y - end.y).abs();
                    if w >= 4.0
                        && h >= 4.0
                        && let Some(doc) = self.doc.as_mut()
                        && let Some(page_uid) = doc.page_uid_at(self.current_page)
                    {
                        let id = self.next_overlay_id;
                        self.next_overlay_id = self.next_overlay_id.saturating_add(1);
                        doc.add_annotation(Annotation::Highlight(HighlightAnnotation {
                            id,
                            page_uid,
                            rect: [min_x, min_y, w, h],
                            color: self.highlight_color,
                            mask: None,
                        }));
                        self.push_undo(page_uid, UndoEntry::LastAdded);
                        self.set_status("Added highlight", false);
                    }
                }
            }
            ToolMode::InsertImage => {
                if self.pending_image.is_none() {
                    return;
                }
                if response.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                }
                if response.drag_started()
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    self.drag_start_pt = Some(to_page_pt_clamped(pos));
                }

                let shift_held = ctx.input(|i| i.modifiers.shift);
                if let (Some(start), Some(cur)) =
                    (self.drag_start_pt, response.interact_pointer_pos())
                {
                    let cur_pt = to_page_pt_clamped(cur);
                    let raw = [
                        start.x.min(cur_pt.x),
                        start.y.min(cur_pt.y),
                        (cur_pt.x - start.x).abs(),
                        (cur_pt.y - start.y).abs(),
                    ];
                    let rect_pt = if shift_held
                        && let Some(img) = &self.pending_image
                    {
                        let aspect = img.pixel_width.max(1) as f32 / img.pixel_height.max(1) as f32;
                        lock_draw_rect_aspect(start, cur_pt, aspect)
                    } else {
                        raw
                    };
                    let preview_rect = self.image_screen_rect(page_origin, rect_pt);
                    painter.rect_stroke(
                        preview_rect,
                        egui::CornerRadius::ZERO,
                        egui::Stroke::new(1.5, egui::Color32::LIGHT_BLUE),
                        egui::StrokeKind::Inside,
                    );
                }

                if response.drag_stopped()
                    && let Some(start) = self.drag_start_pt.take()
                {
                    let end = response
                        .interact_pointer_pos()
                        .map(to_page_pt_clamped)
                        .unwrap_or(start);
                    let rect_pt = if shift_held
                        && let Some(img) = &self.pending_image
                    {
                        let aspect = img.pixel_width.max(1) as f32 / img.pixel_height.max(1) as f32;
                        lock_draw_rect_aspect(start, end, aspect)
                    } else {
                        [
                            start.x.min(end.x),
                            start.y.min(end.y),
                            (start.x - end.x).abs(),
                            (start.y - end.y).abs(),
                        ]
                    };
                    if rect_pt[2] >= 8.0 && rect_pt[3] >= 8.0 {
                        self.place_pending_image(rect_pt);
                    }
                } else if response.clicked()
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    self.drag_start_pt = None;
                    let pt = to_page_pt_clamped(pos);
                    if let Some(img) = &self.pending_image {
                        let aspect = img.pixel_height as f32 / img.pixel_width.max(1) as f32;
                        let target_w = 180.0_f32.min((base_size.x - pt.x).max(24.0));
                        let target_h = target_w * aspect;
                        self.place_pending_image([pt.x, pt.y, target_w, target_h]);
                    }
                }
            }
            ToolMode::ColorBrush => {
                self.handle_color_brush(
                    ctx,
                    painter,
                    response,
                    page_origin,
                    base_size,
                    page_image,
                    page_anns,
                    to_page_pt_clamped,
                );
            }
            ToolMode::CloneBrush => {
                self.handle_clone_brush(
                    ctx,
                    painter,
                    response,
                    page_origin,
                    base_size,
                    page_image,
                    page_anns,
                    to_page_pt_clamped,
                );
            }
            ToolMode::Eraser => {
                self.handle_eraser(ctx, painter, response, page_origin, to_page_pt_clamped);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_color_brush(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        response: &egui::Response,
        page_origin: egui::Pos2,
        base_size: egui::Vec2,
        page_image: &egui::ColorImage,
        page_anns: &[Annotation],
        to_page_pt: impl Fn(egui::Pos2) -> egui::Pos2,
    ) {
        let (pointer_pos, primary_pressed, primary_down, primary_released, alt_held) = ctx.input(
            |i| {
                (
                    i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                    i.pointer.primary_pressed(),
                    i.pointer.primary_down(),
                    i.pointer.primary_released(),
                    i.modifiers.alt,
                )
            },
        );
        let picking = self.brush_picking_color || alt_held;

        if picking {
            if response.hovered()
                && let Some(pos) = pointer_pos
            {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                let pt = to_page_pt(pos);
                let sampled =
                    sample_composite_pixel(page_image, base_size, page_anns, pt.x, pt.y);
                paint_color_loupe(painter, pos, sampled);
                if primary_pressed {
                    let [r, g, b, _] = sampled.to_srgba_unmultiplied();
                    self.brush_color = [r, g, b, 255];
                    self.brush_picking_color = false;
                    self.set_status(format!("Picked color #{r:02X}{g:02X}{b:02X}"), false);
                }
            }
            return;
        }

        if let Some(pos) = pointer_pos
            && (response.hovered() || self.active_stroke.is_some())
        {
            ctx.set_cursor_icon(egui::CursorIcon::None);
            paint_brush_cursor(
                painter,
                pos,
                self.brush_size * 0.5 * self.zoom,
                egui::Color32::from_rgb(
                    self.brush_color[0],
                    self.brush_color[1],
                    self.brush_color[2],
                ),
            );
        }

        if self.active_stroke.is_none() {
            if primary_pressed
                && response.hovered()
                && let Some(pos) = pointer_pos
                && let Some(page_uid) = self.doc.as_ref().and_then(|d| d.page_uid_at(self.current_page))
            {
                let pt = to_page_pt(pos);
                let radius = (self.brush_size * 0.5).max(1.0);
                let kind = ActiveStrokeKind::Color {
                    rgb: [
                        self.brush_color[0],
                        self.brush_color[1],
                        self.brush_color[2],
                    ],
                    max_alpha: self.brush_color[3] as f32 / 255.0,
                };
                let mut stroke =
                    ActivePaintStroke::new(page_uid, base_size, pt, radius, self.brush_smoothness, kind);
                stroke.stamp_dab(pt);
                self.active_stroke = Some(stroke);
            }
            return;
        }

        if primary_down
            && let Some(pos) = pointer_pos
            && let Some(stroke) = self.active_stroke.as_mut()
        {
            let _ = page_origin;
            let pt = to_page_pt(pos);
            stroke.stroke_to(pt);
        }

        if primary_released || !primary_down {
            self.commit_active_stroke("Added brush stroke");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_clone_brush(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        response: &egui::Response,
        page_origin: egui::Pos2,
        base_size: egui::Vec2,
        page_image: &egui::ColorImage,
        page_anns: &[Annotation],
        to_page_pt: impl Fn(egui::Pos2) -> egui::Pos2,
    ) {
        let (pointer_pos, primary_pressed, primary_down, primary_released, alt_held) = ctx.input(
            |i| {
                (
                    i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                    i.pointer.primary_pressed(),
                    i.pointer.primary_down(),
                    i.pointer.primary_released(),
                    i.modifiers.alt,
                )
            },
        );
        let picking_source = self.clone_picking_source || alt_held;

        if picking_source {
            if let Some(pos) = pointer_pos
                && response.hovered()
            {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                paint_source_reticle(painter, pos, self.clone_size * 0.5 * self.zoom);
                if primary_pressed {
                    let pt = to_page_pt(pos);
                    self.clone_source_pt = Some(pt);
                    self.clone_picking_source = false;
                    self.set_status(
                        format!(
                            "Clone source set at ({:.0}, {:.0} pt) — drag to clone",
                            pt.x, pt.y
                        ),
                        false,
                    );
                }
            } else if let Some(src) = self.clone_source_pt {
                let sp = page_origin + src.to_vec2() * self.zoom;
                paint_source_reticle(painter, sp, self.clone_size * 0.5 * self.zoom);
            }
            return;
        }

        // Always show source reticle when set (tracking offset live during a stroke!)
        if let Some(stroke) = &self.active_stroke
            && let ActiveStrokeKind::Clone { offset, .. } = &stroke.kind
            && let Some(pos) = pointer_pos
        {
            let cur_pt = to_page_pt(pos);
            let src_screen = page_origin + (cur_pt + *offset).to_vec2() * self.zoom;
            paint_source_reticle(painter, src_screen, stroke.radius * self.zoom);
        } else if let Some(src) = self.clone_source_pt {
            let src_screen = page_origin + src.to_vec2() * self.zoom;
            paint_source_reticle(painter, src_screen, self.clone_size * 0.5 * self.zoom);
        }

        if let Some(pos) = pointer_pos
            && (response.hovered() || self.active_stroke.is_some())
        {
            ctx.set_cursor_icon(egui::CursorIcon::None);
            paint_brush_cursor(
                painter,
                pos,
                self.clone_size * 0.5 * self.zoom,
                egui::Color32::from_rgb(70, 210, 240),
            );
        }

        if self.active_stroke.is_none() {
            if primary_pressed && response.hovered() {
                let Some(src_pt) = self.clone_source_pt else {
                    self.clone_picking_source = true;
                    self.set_status(
                        "Pick a source point first: click on the page or Alt+Click",
                        true,
                    );
                    return;
                };
                if let Some(pos) = pointer_pos
                    && let Some(page_uid) =
                        self.doc.as_ref().and_then(|d| d.page_uid_at(self.current_page))
                {
                    let start_pt = to_page_pt(pos);
                    let radius = (self.clone_size * 0.5).max(1.0);
                    let snapshot = Arc::new(build_page_composite(page_image, base_size, page_anns));
                    let kind = ActiveStrokeKind::Clone {
                        offset: src_pt - start_pt,
                        source_snapshot: snapshot,
                    };
                    let mut stroke = ActivePaintStroke::new(
                        page_uid,
                        base_size,
                        start_pt,
                        radius,
                        self.clone_smoothness,
                        kind,
                    );
                    stroke.stamp_dab(start_pt);
                    self.active_stroke = Some(stroke);
                }
            }
            return;
        }

        if primary_down
            && let Some(pos) = pointer_pos
            && let Some(stroke) = self.active_stroke.as_mut()
        {
            let pt = to_page_pt(pos);
            stroke.stroke_to(pt);
        }

        if primary_released || !primary_down {
            self.commit_active_stroke("Added clone stroke");
        }
    }

    fn commit_active_stroke(&mut self, msg: &str) {
        let Some(stroke) = self.active_stroke.take() else {
            return;
        };
        let id = self.next_overlay_id;
        self.next_overlay_id = self.next_overlay_id.saturating_add(1);
        if let Some(paint_ann) = stroke.into_paint_annotation(id)
            && let Some(doc) = self.doc.as_mut()
        {
            let uid = paint_ann.page_uid;
            doc.add_annotation(Annotation::Paint(paint_ann));
            self.push_undo(uid, UndoEntry::LastAdded);
            self.set_status(msg, false);
        }
    }

    fn handle_eraser(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        response: &egui::Response,
        page_origin: egui::Pos2,
        to_page_pt: impl Fn(egui::Pos2) -> egui::Pos2,
    ) {
        let _ = page_origin;
        let (pointer_pos, primary_pressed, primary_down, primary_released) = ctx.input(|i| {
            (
                i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.primary_released(),
            )
        });

        if let Some(pos) = pointer_pos
            && (response.hovered() || self.active_eraser.is_some())
        {
            ctx.set_cursor_icon(egui::CursorIcon::None);
            paint_brush_cursor(
                painter,
                pos,
                self.eraser_size * 0.5 * self.zoom,
                egui::Color32::from_rgb(235, 110, 110),
            );
        }

        let radius = (self.eraser_size * 0.5).max(1.0);
        let smoothness = self.eraser_smoothness;

        if self.active_eraser.is_none() {
            if primary_pressed
                && response.hovered()
                && let Some(pos) = pointer_pos
                && let Some(doc) = &self.doc
                && let Some(page_uid) = doc.page_uid_at(self.current_page)
            {
                let pt = to_page_pt(pos);
                let pre_stroke_anns = doc.annotations_for_page(self.current_page);
                self.active_eraser = Some(ActiveEraserStroke {
                    page_uid,
                    pre_stroke_anns,
                    targets: HashMap::new(),
                    last_pt: pt,
                    modified: false,
                });
                self.apply_eraser_dab(pt, radius, smoothness);
            }
            return;
        }

        if primary_down
            && let Some(pos) = pointer_pos
        {
            let pt = to_page_pt(pos);
            let prev = self
                .active_eraser
                .as_ref()
                .map_or(pt, |e| e.last_pt);
            let dist = prev.distance(pt);
            let step = (radius * 0.2).clamp(0.5, 4.0);
            let steps = (dist / step).ceil().max(1.0) as usize;
            for s in 1..=steps {
                let t = s as f32 / steps as f32;
                let sample = egui::pos2(
                    prev.x + (pt.x - prev.x) * t,
                    prev.y + (pt.y - prev.y) * t,
                );
                self.apply_eraser_dab(sample, radius, smoothness);
            }
            if let Some(eraser) = self.active_eraser.as_mut() {
                eraser.last_pt = pt;
            }
        }

        if primary_released || !primary_down {
            self.finish_eraser_stroke();
        }
    }

    fn apply_eraser_dab(&mut self, center_pt: egui::Pos2, radius: f32, smoothness: f32) {
        let (Some(eraser), Some(doc)) = (self.active_eraser.as_mut(), self.doc.as_mut()) else {
            return;
        };
        let page_anns = doc.annotations_for_page(self.current_page);
        let mut dirty_imgs = Vec::new();
        let mut dirty_paints = Vec::new();
        let mut dirty_hls = Vec::new();

        for ann in page_anns {
            match ann {
                Annotation::Image(img) => {
                    if !rotated_rect_circle_overlap(img.rect, img.rotation_deg, center_pt, radius) {
                        continue;
                    }
                    let key = EraserTargetKey::Image(img.id);
                    let w = img.pixel_width as usize;
                    let h = img.pixel_height as usize;
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let state = eraser.targets.entry(key).or_insert_with(|| EraserTargetState {
                        orig_alpha: img
                            .rgba_unmultiplied
                            .chunks_exact(4)
                            .map(|px| px[3])
                            .collect(),
                        mask: vec![0.0; w * h],
                    });
                    let mut rgba = (*img.rgba_unmultiplied).clone();
                    if erase_rgba_buffer(
                        &mut rgba,
                        &state.orig_alpha,
                        &mut state.mask,
                        w,
                        h,
                        img.rect,
                        img.rotation_deg,
                        center_pt,
                        radius,
                        smoothness,
                    ) {
                        doc.set_image_rgba(img.id, Arc::new(rgba));
                        dirty_imgs.push(img.id);
                        eraser.modified = true;
                    }
                }
                Annotation::Paint(p) => {
                    if !rects_circle_overlap(p.rect, center_pt, radius) {
                        continue;
                    }
                    let key = EraserTargetKey::Paint(p.id);
                    let w = p.pixel_width as usize;
                    let h = p.pixel_height as usize;
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let state = eraser.targets.entry(key).or_insert_with(|| EraserTargetState {
                        orig_alpha: p
                            .rgba_unmultiplied
                            .chunks_exact(4)
                            .map(|px| px[3])
                            .collect(),
                        mask: vec![0.0; w * h],
                    });
                    let mut rgba = (*p.rgba_unmultiplied).clone();
                    if erase_rgba_buffer(
                        &mut rgba,
                        &state.orig_alpha,
                        &mut state.mask,
                        w,
                        h,
                        p.rect,
                        0.0,
                        center_pt,
                        radius,
                        smoothness,
                    ) {
                        doc.set_paint_rgba(p.id, Arc::new(rgba));
                        dirty_paints.push(p.id);
                        eraser.modified = true;
                    }
                }
                Annotation::Highlight(hl) => {
                    if !rects_circle_overlap(hl.rect, center_pt, radius) {
                        continue;
                    }
                    let key = EraserTargetKey::Highlight(hl.id);
                    let (mw, mh, initial_alpha) = if let Some(m) = &hl.mask {
                        (m.width as usize, m.height as usize, (*m.alpha).clone())
                    } else {
                        let [_, _, rw, rh] = hl.rect;
                        let scale = 2.0_f32.min(MAX_HIGHLIGHT_MASK_DIM / rw.max(rh).max(1.0));
                        let mw = (rw * scale).ceil().max(1.0) as usize;
                        let mh = (rh * scale).ceil().max(1.0) as usize;
                        (mw, mh, vec![255u8; mw * mh])
                    };

                    let state = eraser.targets.entry(key).or_insert_with(|| EraserTargetState {
                        orig_alpha: initial_alpha.clone(),
                        mask: vec![0.0; mw * mh],
                    });
                    let mut alpha = initial_alpha;
                    if erase_alpha_buffer(
                        &mut alpha,
                        &state.orig_alpha,
                        &mut state.mask,
                        mw,
                        mh,
                        hl.rect,
                        center_pt,
                        radius,
                        smoothness,
                    ) {
                        doc.set_highlight_mask(
                            hl.id,
                            HighlightMask {
                                width: mw as u32,
                                height: mh as u32,
                                alpha: Arc::new(alpha),
                            },
                        );
                        dirty_hls.push(hl.id);
                        eraser.modified = true;
                    }
                }
                Annotation::Text(_) => {}
            }
        }

        for id in dirty_imgs {
            self.bump_image_pixel_gen(id);
        }
        for id in dirty_paints {
            self.paint_textures.remove(&id);
        }
        for id in dirty_hls {
            self.highlight_textures.remove(&id);
        }
    }

    fn finish_eraser_stroke(&mut self) {
        let Some(eraser) = self.active_eraser.take() else {
            return;
        };
        if !eraser.modified {
            return;
        }
        if let Some(doc) = self.doc.as_mut() {
            let (removed_imgs, removed_paints, removed_hls) =
                doc.prune_fully_erased_on_page(eraser.page_uid);
            for id in removed_imgs {
                self.image_textures.remove(&id);
                self.image_pixel_gens.remove(&id);
                self.image_adj_gens.remove(&id);
                self.image_adjusted_rgba.remove(&id);
                self.multiply_textures.remove(&id);
                if self.selected_image_id == Some(id) {
                    self.selected_image_id = None;
                    self.image_drag = None;
                    self.active_adjustment = None;
                }
            }
            for id in removed_paints {
                self.paint_textures.remove(&id);
            }
            for id in removed_hls {
                self.highlight_textures.remove(&id);
            }
        }
        self.push_undo(
            eraser.page_uid,
            UndoEntry::RestorePage(eraser.pre_stroke_anns),
        );
        self.set_status("Erased overlay edits", false);
    }

    fn handle_select_and_image_transform(
        &mut self,
        ctx: &egui::Context,
        pointer_in_canvas: bool,
        page_origin: egui::Pos2,
        base_size: egui::Vec2,
        page_anns: &[Annotation],
        to_page_pt: impl Fn(egui::Pos2) -> egui::Pos2,
    ) {
        let (pointer_pos, primary_pressed, primary_down, primary_released, shift_held) = ctx
            .input(|i| {
                (
                    i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                    i.pointer.primary_pressed(),
                    i.pointer.primary_down(),
                    i.pointer.primary_released(),
                    i.modifiers.shift,
                )
            });

        if let Some(drag) = self.image_drag {
            if primary_down
                && let Some(pos) = pointer_pos
            {
                let cur_pt = to_page_pt(pos);
                let delta = cur_pt - drag.start_pointer_pt;
                match drag.action {
                    ImageDragAction::Move => {
                        let [ox, oy, ow, oh] = drag.orig_rect;
                        let nx = (ox + delta.x).clamp(-ow + 12.0, base_size.x - 12.0);
                        let ny = (oy + delta.y).clamp(-oh + 12.0, base_size.y - 12.0);
                        ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                        if let Some(doc) = self.doc.as_mut() {
                            doc.set_image_rect(drag.image_id, [nx, ny, ow, oh]);
                        }
                    }
                    ImageDragAction::Resize(handle) => {
                        ctx.set_cursor_icon(handle.cursor_rotated(drag.orig_rotation_deg));
                        let new_rect = compute_rotated_resized_rect(
                            drag.orig_rect,
                            drag.orig_rotation_deg,
                            delta,
                            handle,
                            shift_held,
                            drag.aspect_ratio,
                        );
                        if let Some(doc) = self.doc.as_mut() {
                            doc.set_image_rect(drag.image_id, new_rect);
                        }
                    }
                    ImageDragAction::Rotate {
                        start_angle_rad,
                        orig_rotation_deg,
                        center_pt,
                    } => {
                        let cur_angle_rad = (cur_pt - center_pt).angle();
                        let new_deg = compute_drag_rotation_deg(
                            orig_rotation_deg,
                            start_angle_rad,
                            cur_angle_rad,
                            shift_held,
                        );
                        if let Some(doc) = self.doc.as_mut() {
                            doc.set_image_rotation(drag.image_id, new_deg);
                        }
                        let screen_center = page_origin + center_pt.to_vec2() * self.zoom;
                        let outward_angle = (pos - screen_center).angle();
                        ctx.set_cursor_icon(egui::CursorIcon::None);
                        let tooltip_painter = ctx.layer_painter(egui::LayerId::new(
                            egui::Order::Tooltip,
                            egui::Id::from(ctx.viewport_id()).with("lipi_rotate_cursor"),
                        ));
                        paint_rotate_cursor(&tooltip_painter, pos, outward_angle);
                    }
                }
            }
            if primary_released || !primary_down {
                self.image_drag = None;
            }
            return;
        }

        if !pointer_in_canvas {
            return;
        }
        let Some(pos) = pointer_pos else {
            return;
        };
        // Ignore clicks/hovers while the pointer is over a floating Window or popup menu.
        if ctx
            .layer_id_at(pos)
            .is_some_and(|layer| layer.order != egui::Order::Background)
        {
            return;
        }
        // Keep the active image locked while a Photoshop-style adjustment dialog is open.
        if self.active_adjustment.is_some() {
            return;
        }

        if let Some(sel_id) = self.selected_image_id
            && let Some(Annotation::Image(sel_img)) = page_anns
                .iter()
                .find(|a| matches!(a, Annotation::Image(i) if i.id == sel_id))
        {
            let sel_rect = self.image_screen_rect(page_origin, sel_img.rect);
            let sel_center = sel_rect.center();
            let sel_size = sel_rect.size();
            let sel_rot = sel_img.rotation_deg;

            let del_center = delete_button_center(sel_center, sel_size, sel_rot);
            if del_center.distance(pos) <= DELETE_BTN_RADIUS_PX + 2.0 {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                if primary_pressed {
                    self.delete_selected_image();
                }
                return;
            }

            for handle in ResizeHandle::ALL {
                if rotated_handle_pos(sel_center, sel_size, sel_rot, handle).distance(pos)
                    <= HANDLE_HIT_RADIUS_PX
                {
                    ctx.set_cursor_icon(handle.cursor_rotated(sel_rot));
                    if primary_pressed {
                        let aspect_ratio =
                            sel_img.pixel_width.max(1) as f32 / sel_img.pixel_height.max(1) as f32;
                        self.image_drag = Some(ImageDragState {
                            image_id: sel_img.id,
                            action: ImageDragAction::Resize(handle),
                            start_pointer_pt: to_page_pt(pos),
                            orig_rect: sel_img.rect,
                            orig_rotation_deg: sel_rot,
                            aspect_ratio,
                        });
                    }
                    return;
                }
            }

            if let Some(outward_angle) =
                hit_corner_rotate_zone(pos, sel_center, sel_size, sel_rot)
            {
                ctx.set_cursor_icon(egui::CursorIcon::None);
                let tooltip_painter = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Tooltip,
                    egui::Id::from(ctx.viewport_id()).with("lipi_rotate_cursor"),
                ));
                paint_rotate_cursor(&tooltip_painter, pos, outward_angle);
                if primary_pressed {
                    let start_pt = to_page_pt(pos);
                    let center_pt = egui::pos2(
                        sel_img.rect[0] + sel_img.rect[2] * 0.5,
                        sel_img.rect[1] + sel_img.rect[3] * 0.5,
                    );
                    let aspect_ratio =
                        sel_img.pixel_width.max(1) as f32 / sel_img.pixel_height.max(1) as f32;
                    self.image_drag = Some(ImageDragState {
                        image_id: sel_img.id,
                        action: ImageDragAction::Rotate {
                            start_angle_rad: (start_pt - center_pt).angle(),
                            orig_rotation_deg: sel_rot,
                            center_pt,
                        },
                        start_pointer_pt: start_pt,
                        orig_rect: sel_img.rect,
                        orig_rotation_deg: sel_rot,
                        aspect_ratio,
                    });
                }
                return;
            }
        }

        let pt = to_page_pt(pos);
        let hit_image = page_anns.iter().rev().find_map(|ann| match ann {
            Annotation::Image(img) => {
                if point_in_rotated_rect(pt, img.rect, img.rotation_deg) {
                    Some(img)
                } else {
                    None
                }
            }
            _ => None,
        });

        if let Some(img) = hit_image {
            ctx.set_cursor_icon(egui::CursorIcon::Grab);
            if primary_pressed {
                self.selected_image_id = Some(img.id);
                let aspect_ratio = img.pixel_width.max(1) as f32 / img.pixel_height.max(1) as f32;
                self.image_drag = Some(ImageDragState {
                    image_id: img.id,
                    action: ImageDragAction::Move,
                    start_pointer_pt: pt,
                    orig_rect: img.rect,
                    orig_rotation_deg: img.rotation_deg,
                    aspect_ratio,
                });
            }
        } else if primary_pressed {
            let page_rect = egui::Rect::from_min_size(page_origin, base_size * self.zoom);
            if page_rect.contains(pos) {
                self.selected_image_id = None;
            }
        }
    }

    fn place_pending_image(&mut self, rect: [f32; 4]) {
        let Some(img) = self.pending_image.as_ref() else {
            return;
        };
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let Some(page_uid) = doc.page_uid_at(self.current_page) else {
            return;
        };
        let id = self.next_overlay_id;
        self.next_overlay_id = self.next_overlay_id.saturating_add(1);
        let name = img.name.clone();
        doc.add_annotation(Annotation::Image(ImageAnnotation {
            id,
            page_uid,
            rect,
            pixel_width: img.pixel_width,
            pixel_height: img.pixel_height,
            rgba_unmultiplied: Arc::clone(&img.rgba_unmultiplied),
            blend_mode: self.default_image_blend,
            opacity: self.default_image_opacity,
            rotation_deg: 0.0,
            adjustments: ImageAdjustments::default(),
        }));
        self.push_undo(page_uid, UndoEntry::LastAdded);
        self.selected_image_id = Some(id);
        self.image_drag = None;
        self.tool = ToolMode::Select;
        self.set_status(
            format!("Inserted '{name}' — drag to move, drag handles to resize, drag outside corners to rotate (Shift snaps 15°)"),
            false,
        );
    }
}

impl eframe::App for LipiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Intercept OS window close button so unsaved changes across ANY open PDF tab warn first.
        if !self.allow_app_close && ctx.input(|i| i.viewport().close_requested()) {
            let dirty = self.dirty_tabs_info();
            if !dirty.is_empty() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.pending_close_confirm =
                    Some(CloseConfirmState::ExitApp { dirty_files: dirty });
            }
        }

        // Keep OS window title synced with active document name and unsaved indicator.
        let desired_title = if let Some(doc) = &self.doc {
            let star = if doc.is_dirty() { "*" } else { "" };
            format!("Lipi PDF Editor — {}{star}", doc.file_name())
        } else {
            "Lipi PDF Editor".to_string()
        };
        if desired_title != self.last_window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(desired_title.clone()));
            self.last_window_title = desired_title;
        }

        self.handle_drag_and_drop(&ctx);
        if self.pending_close_confirm.is_none() {
            self.handle_shortcuts(&ctx);
        }

        self.show_toolbar(ui);
        self.show_status_bar(ui);
        self.show_pages_sidebar(ui);
        self.show_canvas(ui);
        self.show_image_adjustment_dialog(&ctx);
        self.show_metadata_window(&ctx);
        self.show_signatures_window(&ctx);
        self.show_password_modal(&ctx);
        self.show_default_pdf_modal(&ctx);
        self.show_close_confirm_modal(&ctx);
    }
}

impl LipiApp {
    fn show_default_pdf_modal(&mut self, ctx: &egui::Context) {
        if !self.show_default_pdf_prompt || self.password_prompt.is_some() {
            return;
        }
        let mut open = self.show_default_pdf_prompt;
        let mut set_default_clicked = false;
        let mut not_now_clicked = false;

        egui::Window::new("Default PDF Viewer")
            .id(egui::Id::unique("lipi_default_pdf_modal"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .fixed_size(egui::vec2(410.0, 0.0))
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if let Some(logo) = &self.app_logo_tex {
                        ui.add(
                            egui::Image::new(logo).fit_to_exact_size(egui::vec2(44.0, 44.0)),
                        );
                    }
                    ui.vertical(|ui| {
                        ui.strong("Make Lipi PDF Editor your default PDF viewer?");
                        ui.label(
                            "Lipi PDF Editor is not currently set as the default app for .pdf files on Windows.",
                        );
                    });
                });
                ui.add_space(8.0);
                ui.checkbox(&mut self.dont_ask_default_pdf, "Don't ask again");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Set as Default")
                                    .color(egui::Color32::WHITE)
                                    .strong(),
                            )
                            .fill(egui::Color32::from_rgb(34, 118, 210)),
                        )
                        .clicked()
                    {
                        set_default_clicked = true;
                    }
                    if ui.button("Not Now").clicked() {
                        not_now_clicked = true;
                    }
                });
            });

        if set_default_clicked {
            if self.dont_ask_default_pdf {
                save_skip_default_pdf_prompt(true);
            }
            self.show_default_pdf_prompt = false;
            open_default_apps_settings();
            self.set_status(
                "Opened Windows Default Apps — select Lipi PDF Editor for .pdf",
                false,
            );
        } else if not_now_clicked || !open {
            if self.dont_ask_default_pdf {
                save_skip_default_pdf_prompt(true);
            }
            self.show_default_pdf_prompt = false;
        }
    }

    fn show_close_confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(state) = self.pending_close_confirm.take() else {
            return;
        };

        let screen = ctx.content_rect();
        let backdrop = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::unique("lipi_close_confirm_backdrop"),
        ));
        backdrop.rect_filled(
            screen,
            egui::CornerRadius::ZERO,
            egui::Color32::from_black_alpha(120),
        );

        enum ModalAction {
            None,
            Save,
            DontSave,
            Cancel,
        }
        let mut action = ModalAction::None;

        let (heading, message, files_list, save_label, discard_label) = match &state {
            CloseConfirmState::SingleTab { file_name, .. } => (
                "Save Changes Before Closing?",
                format!("'{file_name}' has unsaved changes. Save before closing?"),
                Vec::new(),
                "Save",
                "Don't Save",
            ),
            CloseConfirmState::ExitApp { dirty_files } => (
                "Unsaved Changes in Open Documents",
                "The following document(s) have unsaved changes. Save before exiting?".to_string(),
                dirty_files.iter().map(|(_, n)| n.clone()).collect(),
                "Save All & Exit",
                "Don't Save & Exit",
            ),
        };

        egui::Window::new(heading)
            .id(egui::Id::unique("lipi_close_confirm_modal"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .fixed_size(egui::vec2(420.0, 0.0))
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.label(message);
                if !files_list.is_empty() {
                    ui.add_space(6.0);
                    egui::Frame::new()
                        .fill(if self.is_dark_mode {
                            egui::Color32::from_rgb(38, 42, 50)
                        } else {
                            egui::Color32::from_rgb(240, 243, 248)
                        })
                        .corner_radius(egui::CornerRadius::same(4))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            for name in &files_list {
                                ui.label(format!("• {name}"));
                            }
                        });
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(save_label).color(egui::Color32::WHITE),
                            )
                            .fill(egui::Color32::from_rgb(34, 118, 210)),
                        )
                        .clicked()
                    {
                        action = ModalAction::Save;
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new(discard_label).color(egui::Color32::WHITE),
                            )
                            .fill(egui::Color32::from_rgb(165, 42, 42)),
                        )
                        .clicked()
                    {
                        action = ModalAction::DontSave;
                    }
                    if ui.button("Cancel").clicked() {
                        action = ModalAction::Cancel;
                    }
                });
            });

        match action {
            ModalAction::None => {
                self.pending_close_confirm = Some(state);
            }
            ModalAction::Cancel => {
                // Close modal and leave all documents untouched.
            }
            ModalAction::DontSave => match state {
                CloseConfirmState::SingleTab { tab_id, .. } => {
                    self.force_close_tab(tab_id);
                }
                CloseConfirmState::ExitApp { .. } => {
                    self.allow_app_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            },
            ModalAction::Save => match state {
                CloseConfirmState::SingleTab { tab_id, .. } => {
                    self.switch_to_tab(tab_id);
                    self.save_current_or_as();
                    let still_dirty = self.doc.as_ref().is_some_and(PdfDoc::is_dirty);
                    if !still_dirty {
                        self.force_close_tab(tab_id);
                    }
                }
                CloseConfirmState::ExitApp { dirty_files } => {
                    let mut all_saved = true;
                    for (tab_id, _) in dirty_files {
                        if self.tab_summary(tab_id).is_none() {
                            continue;
                        }
                        self.switch_to_tab(tab_id);
                        self.save_current_or_as();
                        if self.doc.as_ref().is_some_and(PdfDoc::is_dirty) {
                            all_saved = false;
                            break;
                        }
                    }
                    if all_saved {
                        self.allow_app_close = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            },
        }
    }

    fn show_password_modal(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.password_prompt.as_mut() else {
            return;
        };
        let file_name = prompt
            .path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Locked PDF".to_string());

        let mut submit = false;
        let mut cancel = false;

        // Dim background behind modal (strictly below the Foreground password window).
        let screen = ctx.content_rect();
        let bg_painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::from(ctx.viewport_id()).with("pw_modal_bg"),
        ));
        bg_painter.rect_filled(
            screen,
            egui::CornerRadius::ZERO,
            egui::Color32::from_black_alpha(150),
        );

        let modal_frame = egui::Frame::window(&ctx.global_style())
            .fill(egui::Color32::from_rgb(248, 250, 252))
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_rgb(190, 198, 210)))
            .corner_radius(egui::CornerRadius::same(8))
            .inner_margin(egui::Margin::same(18))
            .shadow(egui::Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 0,
                color: egui::Color32::from_black_alpha(110),
            });

        egui::Window::new(
            egui::RichText::new("Unlock Password-Protected PDF")
                .color(egui::Color32::from_rgb(24, 30, 42))
                .strong(),
        )
        .order(egui::Order::Foreground)
        .frame(modal_frame)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.set_min_width(340.0);
            let light_visuals = egui::Visuals::light();
            ui.scope(|ui| {
                ui.set_visuals(light_visuals);
                ui.colored_label(
                    egui::Color32::from_rgb(30, 38, 52),
                    format!("'{file_name}' is locked with a password."),
                );
                ui.add_space(6.0);

                ui.colored_label(
                    egui::Color32::from_rgb(55, 65, 82),
                    "Enter PDF password:",
                );
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut prompt.password_input)
                        .password(!prompt.show_password)
                        .desired_width(320.0)
                        .hint_text("Password")
                        .text_color(egui::Color32::from_rgb(18, 22, 30))
                        .background_color(egui::Color32::WHITE),
                );
                if prompt.focus_requested {
                    resp.request_focus();
                    prompt.focus_requested = false;
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    submit = true;
                }

                ui.add_space(4.0);
                ui.checkbox(&mut prompt.show_password, "Show password");

                if let Some(err) = &prompt.error_message {
                    ui.add_space(4.0);
                    ui.colored_label(egui::Color32::from_rgb(195, 40, 40), err);
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Unlock")
                                    .color(egui::Color32::WHITE)
                                    .strong(),
                            )
                            .fill(egui::Color32::from_rgb(28, 108, 214))
                            .min_size(egui::vec2(84.0, 28.0)),
                        )
                        .clicked()
                    {
                        submit = true;
                    }
                    if ui
                        .add(egui::Button::new("Cancel").min_size(egui::vec2(72.0, 28.0)))
                        .clicked()
                    {
                        cancel = true;
                    }
                });
            });
        });

        if cancel {
            self.password_prompt = None;
            self.set_status("Cancelled opening locked PDF", false);
        } else if submit {
            self.submit_password_prompt();
        }
    }

    fn show_signatures_window(&mut self, ctx: &egui::Context) {
        if !self.show_signatures_window {
            return;
        }
        let mut open = self.show_signatures_window;
        let mut jump_to: Option<usize> = None;
        let mut trust_req: Option<(String, String, String)> = None;
        let mut untrust_req: Option<String> = None;
        let mut import_cert = false;

        let sigs: Vec<DigitalSignatureInfo> = self
            .doc
            .as_ref()
            .map(|d| d.signatures().to_vec())
            .unwrap_or_default();
        let has_edits = self.doc.as_ref().is_some_and(PdfDoc::is_dirty);
        let trusted_entries = self.trust_store.entries();

        egui::Window::new("Digital Signatures & Trusted Certificates")
            .open(&mut open)
            .default_width(520.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.show_signature_badges, "Show badges on PDF");
                    ui.checkbox(
                        &mut self.bake_verified_sigs_on_save,
                        "Stamp verified green tick on Save",
                    );
                    if ui.button("Import Certificate (.cer / .crt / .pem)...").clicked() {
                        import_cert = true;
                    }
                });

                if has_edits && !sigs.is_empty() {
                    ui.add_space(4.0);
                    ui.colored_label(
                        egui::Color32::from_rgb(245, 195, 75),
                        "Note: Saving pending edits will rewrite this PDF and invalidate existing digital signatures on the saved file.",
                    );
                }

                ui.separator();

                egui::ScrollArea::vertical()
                    .max_height(420.0)
                    .show(ui, |ui| {
                        if sigs.is_empty() {
                            ui.weak("No digital signatures detected in the current document.");
                        } else {
                            for (idx, sig) in sigs.iter().enumerate() {
                                let (badge_color, badge_icon) = match sig.status {
                                    SignatureStatus::Valid => {
                                        (egui::Color32::from_rgb(65, 200, 90), "✔")
                                    }
                                    SignatureStatus::Untrusted => {
                                        (egui::Color32::from_rgb(245, 195, 65), "?")
                                    }
                                    SignatureStatus::Invalid => {
                                        (egui::Color32::from_rgb(240, 85, 85), "✗")
                                    }
                                };

                                egui::Frame::new()
                                    .fill(if ui.visuals().dark_mode {
                                        egui::Color32::from_rgb(38, 41, 48)
                                    } else {
                                        egui::Color32::from_rgb(245, 247, 250)
                                    })
                                    .stroke(egui::Stroke::new(1.0, badge_color))
                                    .corner_radius(egui::CornerRadius::same(6))
                                    .inner_margin(egui::Margin::same(10))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.colored_label(
                                                badge_color,
                                                egui::RichText::new(format!(
                                                    "{badge_icon} {}",
                                                    sig.status.label()
                                                ))
                                                .strong()
                                                .size(14.0),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .small_button(format!(
                                                            "Page {}",
                                                            sig.page_index + 1
                                                        ))
                                                        .clicked()
                                                    {
                                                        jump_to = Some(sig.page_index);
                                                    }
                                                },
                                            );
                                        });

                                        ui.label(&sig.detail);
                                        ui.add_space(4.0);

                                        egui::Grid::new(format!("sig_meta_{idx}"))
                                            .num_columns(2)
                                            .spacing([10.0, 3.0])
                                            .show(ui, |ui| {
                                                ui.strong("Field");
                                                ui.label(&sig.field_name);
                                                ui.end_row();
                                                ui.strong("Signer");
                                                ui.label(&sig.signer_name);
                                                ui.end_row();
                                                ui.strong("Issuer");
                                                ui.label(&sig.issuer_name);
                                                ui.end_row();
                                                if !sig.serial_hex.is_empty() {
                                                    ui.strong("Serial");
                                                    ui.monospace(&sig.serial_hex);
                                                    ui.end_row();
                                                }
                                                if let Some(sf) = &sig.sub_filter {
                                                    ui.strong("Format");
                                                    ui.label(sf);
                                                    ui.end_row();
                                                }
                                                if let Some(t) = &sig.signing_time {
                                                    ui.strong("Signed");
                                                    ui.label(t);
                                                    ui.end_row();
                                                }
                                                if let Some(r) = &sig.reason {
                                                    ui.strong("Reason");
                                                    ui.label(r);
                                                    ui.end_row();
                                                }
                                                if let Some(l) = &sig.location {
                                                    ui.strong("Location");
                                                    ui.label(l);
                                                    ui.end_row();
                                                }
                                                ui.strong("Integrity");
                                                ui.colored_label(
                                                    if sig.integrity_ok {
                                                        egui::Color32::from_rgb(90, 210, 110)
                                                    } else {
                                                        egui::Color32::from_rgb(245, 100, 100)
                                                    },
                                                    if sig.integrity_ok {
                                                        "Document unmodified (ByteRange digest OK)"
                                                    } else {
                                                        "Modified or corrupted"
                                                    },
                                                );
                                                ui.end_row();
                                                ui.strong("Algorithms");
                                                ui.label(format!(
                                                    "{} / {}",
                                                    sig.sig_algorithm, sig.digest_algorithm
                                                ));
                                                ui.end_row();
                                                if let (Some(vf), Some(vt)) =
                                                    (&sig.valid_from, &sig.valid_to)
                                                {
                                                    ui.strong("Cert Valid");
                                                    ui.label(format!("{vf} → {vt}"));
                                                    ui.end_row();
                                                }
                                                if !sig.fingerprint_sha256.is_empty() {
                                                    ui.strong("SHA-256");
                                                    ui.monospace(format_fingerprint_colons(
                                                        &sig.fingerprint_sha256,
                                                    ));
                                                    ui.end_row();
                                                }
                                            });

                                        ui.add_space(6.0);
                                        ui.horizontal(|ui| {
                                            if sig.is_trusted {
                                                if ui.button("Remove Trust").clicked() {
                                                    untrust_req =
                                                        Some(sig.fingerprint_sha256.clone());
                                                }
                                            } else if sig.can_trust() {
                                                if ui
                                                    .add(
                                                        egui::Button::new(
                                                            "✔ Trust Certificate (Get Green Tick)",
                                                        )
                                                        .fill(egui::Color32::from_rgb(35, 130, 58)),
                                                    )
                                                    .clicked()
                                                {
                                                    trust_req = Some((
                                                        sig.fingerprint_sha256.clone(),
                                                        sig.signer_name.clone(),
                                                        sig.subject_summary.clone(),
                                                    ));
                                                }
                                            } else {
                                                ui.weak(
                                                    "Cannot trust a modified or cryptographically invalid signature.",
                                                );
                                            }
                                        });
                                    });
                                ui.add_space(8.0);
                            }
                        }

                        ui.separator();
                        ui.strong(format!("Trusted Certificates ({})", trusted_entries.len()));
                        ui.add_space(4.0);
                        if trusted_entries.is_empty() {
                            ui.weak("No trusted certificates added yet.");
                        } else {
                            for entry in &trusted_entries {
                                ui.horizontal(|ui| {
                                    ui.label(format!(
                                        "{} ({}…)",
                                        entry.name,
                                        &entry.fingerprint_sha256[..12.min(entry.fingerprint_sha256.len())]
                                    ));
                                    if ui.small_button("Remove").clicked() {
                                        untrust_req = Some(entry.fingerprint_sha256.clone());
                                    }
                                });
                            }
                        }
                    });
            });

        self.show_signatures_window = open;
        if let Some(p) = jump_to {
            self.go_to_page(p);
        }
        if let Some((fp, name, subj)) = trust_req {
            self.trust_signature_cert(&fp, &name, &subj);
        }
        if let Some(fp) = untrust_req {
            self.untrust_fingerprint(&fp);
        }
        if import_cert {
            self.import_trusted_certificate_dialog();
        }
    }
}

/// Draw the classic Adobe Acrobat-style signature verification appearance over `rect`.
///
/// For `SignatureStatus::Valid`, this completely covers the PDF's baked-in
/// `"Signature Not Verified"` text and yellow `?` with a crisp white card showing
/// `"Signature Verified"`, the signer name/date, and a bold green checkmark (`✔`).
fn paint_signature_badge(
    painter: &egui::Painter,
    rect: egui::Rect,
    page_rect: egui::Rect,
    sig: &DigitalSignatureInfo,
) {
    match sig.status {
        SignatureStatus::Valid => {
            // Cover the original appearance stream slightly wider to hide any border shadow
            // from the baked yellow '?' or "Signature Not Verified" heading.
            let wipe_rect = rect.expand(2.5).intersect(page_rect);
            painter.rect_filled(wipe_rect, egui::CornerRadius::ZERO, egui::Color32::WHITE);

            let w = wipe_rect.width().max(1.0);
            let h = wipe_rect.height().max(1.0);
            let pad_x = (w * 0.03).clamp(2.0, 6.0);
            let inner_w = (w - pad_x * 2.0).max(8.0);

            // 1) Draw bold Adobe-style green checkmark BEHIND the text (matching reference image).
            let center = egui::pos2(wipe_rect.center().x, wipe_rect.top() + h * 0.58);
            let sz = w.min(h).clamp(28.0, 72.0) * 0.44;
            let p0 = egui::pos2(center.x - sz * 0.85, center.y + sz * 0.05);
            let p1 = egui::pos2(center.x - sz * 0.22, center.y + sz * 0.72);
            let p2 = egui::pos2(center.x + sz * 0.92, center.y - sz * 0.76);
            let outline = egui::Stroke::new(
                (sz * 0.40).max(5.5),
                egui::Color32::from_rgba_unmultiplied(15, 25, 15, 235),
            );
            let shadow = egui::Stroke::new(
                (sz * 0.40).max(5.5),
                egui::Color32::from_black_alpha(65),
            );
            let fill = egui::Stroke::new(
                (sz * 0.26).max(3.5),
                egui::Color32::from_rgb(22, 180, 52),
            );
            let sh_off = egui::vec2(1.8, 2.0);
            painter.add(egui::Shape::line(vec![p0 + sh_off, p1 + sh_off, p2 + sh_off], shadow));
            painter.add(egui::Shape::line(vec![p0, p1, p2], outline));
            painter.add(egui::Shape::line(vec![p0, p1, p2], fill));

            // 2) Draw heading "Signature Verified" ON TOP of the checkmark.
            let title_size = (h * 0.22).clamp(8.5, 22.0);
            let title_pos = egui::pos2(wipe_rect.left() + pad_x, wipe_rect.top() + h * 0.04);
            painter.text(
                title_pos,
                egui::Align2::LEFT_TOP,
                "Signature Verified",
                egui::FontId::proportional(title_size),
                egui::Color32::from_rgb(20, 20, 20),
            );

            // 3) Draw signer details text ON TOP of the checkmark.
            let mut body = format!("Digitally signed by {}", sig.signer_name);
            if let Some(t) = &sig.signing_time {
                body.push_str(&format!("\nDate: {t}"));
            }
            let body_size = (h * 0.115).clamp(5.0, 11.5);
            let mut job = egui::text::LayoutJob::simple(
                body,
                egui::FontId::proportional(body_size),
                egui::Color32::from_rgb(18, 18, 18),
                inner_w,
            );
            job.wrap.max_rows = 5;
            let galley = painter.layout_job(job);
            let body_pos = egui::pos2(wipe_rect.left() + pad_x, wipe_rect.top() + h * 0.34);
            painter.galley(body_pos, galley, egui::Color32::from_rgb(18, 18, 18));
        }
        SignatureStatus::Untrusted => {
            // Subtle border + small clickable pill so we don't cover or double the PDF's own yellow '?'.
            let amber = egui::Color32::from_rgb(215, 155, 15);
            painter.rect_stroke(
                rect.expand(1.5),
                egui::CornerRadius::same(3),
                egui::Stroke::new(1.5, amber),
                egui::StrokeKind::Outside,
            );
            let pill_text = "Click to trust";
            let galley = painter.layout_no_wrap(
                pill_text.to_string(),
                egui::FontId::proportional(10.0),
                egui::Color32::from_rgb(35, 24, 0),
            );
            let pill_rect = egui::Rect::from_min_size(
                egui::pos2(rect.right() - galley.size().x - 10.0, rect.bottom() + 2.0),
                galley.size() + egui::vec2(10.0, 4.0),
            );
            painter.rect_filled(
                pill_rect,
                egui::CornerRadius::same(3),
                egui::Color32::from_rgb(250, 210, 80),
            );
            painter.rect_stroke(
                pill_rect,
                egui::CornerRadius::same(3),
                egui::Stroke::new(1.0, egui::Color32::from_rgb(120, 82, 0)),
                egui::StrokeKind::Inside,
            );
            painter.galley(
                pill_rect.min + egui::vec2(5.0, 2.0),
                galley,
                egui::Color32::from_rgb(35, 24, 0),
            );
        }
        SignatureStatus::Invalid => {
            let center = rect.center();
            let sz = rect.width().min(rect.height()).clamp(28.0, 68.0) * 0.42;
            painter.rect_stroke(
                rect.expand(1.5),
                egui::CornerRadius::same(3),
                egui::Stroke::new(1.5, egui::Color32::from_rgb(220, 50, 50)),
                egui::StrokeKind::Outside,
            );
            let s = sz * 0.65;
            let outline =
                egui::Stroke::new((sz * 0.36).max(5.0), egui::Color32::from_black_alpha(210));
            let red = egui::Stroke::new(
                (sz * 0.24).max(3.2),
                egui::Color32::from_rgba_unmultiplied(225, 45, 45, 235),
            );
            painter.line_segment(
                [center + egui::vec2(-s, -s), center + egui::vec2(s, s)],
                outline,
            );
            painter.line_segment(
                [center + egui::vec2(s, -s), center + egui::vec2(-s, s)],
                outline,
            );
            painter.line_segment(
                [center + egui::vec2(-s, -s), center + egui::vec2(s, s)],
                red,
            );
            painter.line_segment(
                [center + egui::vec2(s, -s), center + egui::vec2(-s, s)],
                red,
            );
        }
    }
}

impl ActivePaintStroke {
    fn new(
        page_uid: u64,
        base_size: egui::Vec2,
        start_pt: egui::Pos2,
        radius: f32,
        smoothness: f32,
        kind: ActiveStrokeKind,
    ) -> Self {
        let scale = 2.0_f32.min(MAX_STROKE_GRID_DIM / base_size.x.max(base_size.y).max(1.0));
        let grid_w = (base_size.x * scale).ceil().max(1.0) as usize;
        let grid_h = (base_size.y * scale).ceil().max(1.0) as usize;
        Self {
            page_uid,
            base_size,
            scale,
            grid_w,
            grid_h,
            mask: vec![0.0; grid_w * grid_h],
            rgba: vec![0u8; grid_w * grid_h * 4],
            last_pt: start_pt,
            radius: radius.max(1.0),
            smoothness: smoothness.clamp(0.0, 1.0),
            kind,
            dirty_tex: false,
            has_dab: false,
            texture: None,
        }
    }

    fn stroke_to(&mut self, target_pt: egui::Pos2) {
        let prev = self.last_pt;
        let dist = prev.distance(target_pt);
        let step = (self.radius * 0.2).clamp(0.5, 4.0);
        let steps = (dist / step).ceil().max(1.0) as usize;
        for s in 1..=steps {
            let t = s as f32 / steps as f32;
            let p = egui::pos2(
                prev.x + (target_pt.x - prev.x) * t,
                prev.y + (target_pt.y - prev.y) * t,
            );
            self.stamp_dab(p);
        }
        self.last_pt = target_pt;
    }

    fn stamp_dab(&mut self, center_pt: egui::Pos2) {
        let r = self.radius;
        let min_x = ((center_pt.x - r) * self.scale).floor().max(0.0) as usize;
        let max_x = ((center_pt.x + r) * self.scale)
            .ceil()
            .min((self.grid_w.saturating_sub(1)) as f32) as usize;
        let min_y = ((center_pt.y - r) * self.scale).floor().max(0.0) as usize;
        let max_y = ((center_pt.y + r) * self.scale)
            .ceil()
            .min((self.grid_h.saturating_sub(1)) as f32) as usize;

        if min_x > max_x || min_y > max_y {
            return;
        }

        let mut changed = false;
        for gy in min_y..=max_y {
            let py = (gy as f32 + 0.5) / self.scale;
            for gx in min_x..=max_x {
                let px = (gx as f32 + 0.5) / self.scale;
                let dist = ((px - center_pt.x).powi(2) + (py - center_pt.y).powi(2)).sqrt();
                let falloff = brush_falloff(dist, r, self.smoothness);
                if falloff <= 0.0 {
                    continue;
                }

                let idx = gy * self.grid_w + gx;
                if falloff <= self.mask[idx] {
                    continue;
                }
                self.mask[idx] = falloff;
                changed = true;

                let off = idx * 4;
                match &self.kind {
                    ActiveStrokeKind::Color { rgb, max_alpha } => {
                        self.rgba[off] = rgb[0];
                        self.rgba[off + 1] = rgb[1];
                        self.rgba[off + 2] = rgb[2];
                        self.rgba[off + 3] = (falloff * *max_alpha * 255.0).round() as u8;
                    }
                    ActiveStrokeKind::Clone {
                        offset,
                        source_snapshot,
                    } => {
                        let sx_norm = (px + offset.x) / self.base_size.x.max(1.0);
                        let sy_norm = (py + offset.y) / self.base_size.y.max(1.0);
                        if !(0.0..=1.0).contains(&sx_norm) || !(0.0..=1.0).contains(&sy_norm) {
                            continue;
                        }
                        let sw = source_snapshot.width().max(1);
                        let sh = source_snapshot.height().max(1);
                        let sx = ((sx_norm * sw as f32) as usize).min(sw - 1);
                        let sy = ((sy_norm * sh as f32) as usize).min(sh - 1);
                        let sample = source_snapshot[(sx, sy)];
                        self.rgba[off] = sample.r();
                        self.rgba[off + 1] = sample.g();
                        self.rgba[off + 2] = sample.b();
                        self.rgba[off + 3] = (falloff * 255.0).round() as u8;
                    }
                }
            }
        }

        if changed {
            self.dirty_tex = true;
            self.has_dab = true;
        }
    }

    fn into_paint_annotation(self, id: u64) -> Option<PaintAnnotation> {
        let mut min_x = self.grid_w;
        let mut min_y = self.grid_h;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut found = false;

        for y in 0..self.grid_h {
            for x in 0..self.grid_w {
                if self.rgba[(y * self.grid_w + x) * 4 + 3] > 0 {
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                    found = true;
                }
            }
        }
        if !found {
            return None;
        }

        let crop_w = max_x - min_x + 1;
        let crop_h = max_y - min_y + 1;
        let mut cropped = Vec::with_capacity(crop_w * crop_h * 4);
        for y in min_y..=max_y {
            let start = (y * self.grid_w + min_x) * 4;
            let end = start + crop_w * 4;
            cropped.extend_from_slice(&self.rgba[start..end]);
        }

        let rect = [
            min_x as f32 / self.scale,
            min_y as f32 / self.scale,
            crop_w as f32 / self.scale,
            crop_h as f32 / self.scale,
        ];

        Some(PaintAnnotation {
            id,
            page_uid: self.page_uid,
            rect,
            pixel_width: crop_w as u32,
            pixel_height: crop_h as u32,
            rgba_unmultiplied: Arc::new(cropped),
        })
    }
}

/// Photoshop-style soft round brush radial falloff.
/// `smoothness = 0.0` produces a crisp 1-pt anti-aliased hard edge;
/// `smoothness = 1.0` produces a fully feathered smoothstep gradient from center to rim.
fn brush_falloff(dist: f32, radius: f32, smoothness: f32) -> f32 {
    if dist >= radius || radius <= 0.0 {
        return 0.0;
    }
    let s = smoothness.clamp(0.0, 1.0);
    if s <= 0.001 {
        let edge = (radius - dist).clamp(0.0, 1.0);
        return edge;
    }
    let inner = radius * (1.0 - s);
    if dist <= inner {
        return 1.0;
    }
    let t = ((dist - inner) / (radius - inner).max(1e-4)).clamp(0.0, 1.0);
    1.0 - (t * t * (3.0 - 2.0 * t))
}

fn rects_circle_overlap(rect: [f32; 4], center: egui::Pos2, radius: f32) -> bool {
    let [x, y, w, h] = rect;
    let closest_x = center.x.clamp(x, x + w);
    let closest_y = center.y.clamp(y, y + h);
    let dx = center.x - closest_x;
    let dy = center.y - closest_y;
    dx * dx + dy * dy <= radius * radius
}

fn rotated_rect_circle_overlap(
    rect: [f32; 4],
    rotation_deg: f32,
    center: egui::Pos2,
    radius: f32,
) -> bool {
    let [rx, ry, rw, rh] = rect;
    let box_center = egui::pos2(rx + rw * 0.5, ry + rh * 0.5);
    let local = rotate_vec(center - box_center, -rotation_deg);
    let closest_x = local.x.clamp(-rw * 0.5, rw * 0.5);
    let closest_y = local.y.clamp(-rh * 0.5, rh * 0.5);
    let dx = local.x - closest_x;
    let dy = local.y - closest_y;
    dx * dx + dy * dy <= radius * radius
}

#[allow(clippy::too_many_arguments)]
fn erase_rgba_buffer(
    rgba: &mut [u8],
    orig_alpha: &[u8],
    mask: &mut [f32],
    width: usize,
    height: usize,
    rect: [f32; 4],
    rotation_deg: f32,
    center_pt: egui::Pos2,
    radius: f32,
    smoothness: f32,
) -> bool {
    let [rx, ry, rw, rh] = rect;
    if rw <= 0.0 || rh <= 0.0 || width == 0 || height == 0 {
        return false;
    }
    let px_per_pt_x = width as f32 / rw;
    let px_per_pt_y = height as f32 / rh;

    let box_center = egui::pos2(rx + rw * 0.5, ry + rh * 0.5);
    let local_center = if rotation_deg.abs() < 1e-4 {
        center_pt - box_center
    } else {
        rotate_vec(center_pt - box_center, -rotation_deg)
    };
    let local_cx = local_center.x + rw * 0.5;
    let local_cy = local_center.y + rh * 0.5;

    let min_x = ((local_cx - radius) * px_per_pt_x)
        .floor()
        .max(0.0) as usize;
    let max_x = ((local_cx + radius) * px_per_pt_x)
        .ceil()
        .min((width - 1) as f32) as usize;
    let min_y = ((local_cy - radius) * px_per_pt_y)
        .floor()
        .max(0.0) as usize;
    let max_y = ((local_cy + radius) * px_per_pt_y)
        .ceil()
        .min((height - 1) as f32) as usize;

    if min_x > max_x || min_y > max_y {
        return false;
    }

    let mut changed = false;
    for y in min_y..=max_y {
        let ly = (y as f32 + 0.5) / px_per_pt_y - rh * 0.5;
        for x in min_x..=max_x {
            let lx = (x as f32 + 0.5) / px_per_pt_x - rw * 0.5;
            let dist = ((lx - local_center.x).powi(2) + (ly - local_center.y).powi(2)).sqrt();
            let falloff = brush_falloff(dist, radius, smoothness);
            if falloff <= 0.0 {
                continue;
            }
            let idx = y * width + x;
            if falloff <= mask[idx] {
                continue;
            }
            mask[idx] = falloff;
            let new_a = (orig_alpha[idx] as f32 * (1.0 - falloff)).round() as u8;
            rgba[idx * 4 + 3] = new_a;
            changed = true;
        }
    }
    changed
}

#[allow(clippy::too_many_arguments)]
fn erase_alpha_buffer(
    alpha: &mut [u8],
    orig_alpha: &[u8],
    mask: &mut [f32],
    width: usize,
    height: usize,
    rect: [f32; 4],
    center_pt: egui::Pos2,
    radius: f32,
    smoothness: f32,
) -> bool {
    let [rx, ry, rw, rh] = rect;
    if rw <= 0.0 || rh <= 0.0 || width == 0 || height == 0 {
        return false;
    }
    let px_per_pt_x = width as f32 / rw;
    let px_per_pt_y = height as f32 / rh;

    let min_x = ((center_pt.x - radius - rx) * px_per_pt_x)
        .floor()
        .max(0.0) as usize;
    let max_x = ((center_pt.x + radius - rx) * px_per_pt_x)
        .ceil()
        .min((width - 1) as f32) as usize;
    let min_y = ((center_pt.y - radius - ry) * px_per_pt_y)
        .floor()
        .max(0.0) as usize;
    let max_y = ((center_pt.y + radius - ry) * px_per_pt_y)
        .ceil()
        .min((height - 1) as f32) as usize;

    if min_x > max_x || min_y > max_y {
        return false;
    }

    let mut changed = false;
    for y in min_y..=max_y {
        let py = ry + (y as f32 + 0.5) / px_per_pt_y;
        for x in min_x..=max_x {
            let px = rx + (x as f32 + 0.5) / px_per_pt_x;
            let dist = ((px - center_pt.x).powi(2) + (py - center_pt.y).powi(2)).sqrt();
            let falloff = brush_falloff(dist, radius, smoothness);
            if falloff <= 0.0 {
                continue;
            }
            let idx = y * width + x;
            if falloff <= mask[idx] {
                continue;
            }
            mask[idx] = falloff;
            alpha[idx] = (orig_alpha[idx] as f32 * (1.0 - falloff)).round() as u8;
            changed = true;
        }
    }
    changed
}

fn build_masked_highlight_image(color: [u8; 4], mask: &HighlightMask) -> egui::ColorImage {
    let w = mask.width as usize;
    let h = mask.height as usize;
    let mut pixels = Vec::with_capacity(w * h);
    let base_a = color[3] as u32;
    for &ma in mask.alpha.iter() {
        let a = ((ma as u32 * base_a + 127) / 255) as u8;
        pixels.push(egui::Color32::from_rgba_unmultiplied(
            color[0], color[1], color[2], a,
        ));
    }
    egui::ColorImage::new([w, h], pixels)
}

fn paint_brush_cursor(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius_px: f32,
    accent: egui::Color32,
) {
    let r = radius_px.max(2.0);
    painter.circle_stroke(
        center,
        r + 0.75,
        egui::Stroke::new(1.0, egui::Color32::from_black_alpha(150)),
    );
    painter.circle_stroke(center, r, egui::Stroke::new(1.25, accent));
}

fn paint_source_reticle(painter: &egui::Painter, center: egui::Pos2, radius_px: f32) {
    let color = egui::Color32::from_rgb(50, 215, 255);
    let r = radius_px.max(6.0);
    painter.circle_stroke(center, r, egui::Stroke::new(1.0, color));
    let arm = 7.0;
    painter.line_segment(
        [
            egui::pos2(center.x - arm, center.y),
            egui::pos2(center.x + arm, center.y),
        ],
        egui::Stroke::new(1.5, color),
    );
    painter.line_segment(
        [
            egui::pos2(center.x, center.y - arm),
            egui::pos2(center.x, center.y + arm),
        ],
        egui::Stroke::new(1.5, color),
    );
}

fn paint_color_loupe(painter: &egui::Painter, cursor: egui::Pos2, color: egui::Color32) {
    let [r, g, b, _] = color.to_srgba_unmultiplied();
    let badge_pos = cursor + egui::vec2(18.0, -24.0);
    let label = format!("#{r:02X}{g:02X}{b:02X}");
    let galley =
        painter.layout_no_wrap(label, egui::FontId::monospace(11.0), egui::Color32::WHITE);
    let bg = egui::Rect::from_min_size(badge_pos, egui::vec2(galley.size().x + 30.0, 22.0));
    painter.rect_filled(bg, egui::CornerRadius::same(4), egui::Color32::from_black_alpha(210));
    painter.rect_stroke(
        bg,
        egui::CornerRadius::same(4),
        egui::Stroke::new(1.0, egui::Color32::from_gray(120)),
        egui::StrokeKind::Inside,
    );
    let swatch = egui::Rect::from_min_size(bg.min + egui::vec2(4.0, 4.0), egui::vec2(14.0, 14.0));
    painter.rect_filled(swatch, egui::CornerRadius::same(2), color);
    painter.rect_stroke(
        swatch,
        egui::CornerRadius::same(2),
        egui::Stroke::new(1.0, egui::Color32::WHITE),
        egui::StrokeKind::Inside,
    );
    painter.galley(bg.min + egui::vec2(24.0, 4.0), galley, egui::Color32::WHITE);
}

/// Sample the exact composited RGB color at PDF point `(pt_x, pt_y)` across the rendered PDF
/// page and any overlapping overlays (highlights, images with Normal/Multiply, and paint strokes).
fn sample_composite_pixel(
    page_image: &egui::ColorImage,
    page_base_size: egui::Vec2,
    page_anns: &[Annotation],
    pt_x: f32,
    pt_y: f32,
) -> egui::Color32 {
    let pw = page_image.width().max(1);
    let ph = page_image.height().max(1);
    let bw = page_base_size.x.max(1.0);
    let bh = page_base_size.y.max(1.0);

    let px = ((pt_x / bw) * pw as f32).clamp(0.0, (pw - 1) as f32) as usize;
    let py = ((pt_y / bh) * ph as f32).clamp(0.0, (ph - 1) as f32) as usize;
    let bg0 = page_image[(px, py)];
    let mut cur = [
        bg0.r() as f32 / 255.0,
        bg0.g() as f32 / 255.0,
        bg0.b() as f32 / 255.0,
    ];

    for ann in page_anns {
        blend_annotation_at_point(&mut cur, ann, pt_x, pt_y);
    }

    egui::Color32::from_rgb(
        (cur[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (cur[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (cur[2].clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

fn build_page_composite(
    page_image: &egui::ColorImage,
    page_base_size: egui::Vec2,
    page_anns: &[Annotation],
) -> egui::ColorImage {
    if page_anns.is_empty() {
        return page_image.clone();
    }
    let pw = page_image.width();
    let ph = page_image.height();
    let bw = page_base_size.x.max(1.0);
    let bh = page_base_size.y.max(1.0);
    let mut out = page_image.clone();

    for ann in page_anns {
        let Some(rect) = (match ann {
            Annotation::Highlight(h) => Some(h.rect),
            Annotation::Image(i) => {
                let c = egui::pos2(i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5);
                let bb = rotated_rect_aabb(c, egui::vec2(i.rect[2], i.rect[3]), i.rotation_deg);
                Some([bb.min.x, bb.min.y, bb.width(), bb.height()])
            }
            Annotation::Paint(p) => Some(p.rect),
            Annotation::Text(_) => None,
        }) else {
            continue;
        };
        let min_x = ((rect[0] / bw) * pw as f32).floor().max(0.0) as usize;
        let max_x = (((rect[0] + rect[2]) / bw) * pw as f32)
            .ceil()
            .min((pw.saturating_sub(1)) as f32) as usize;
        let min_y = ((rect[1] / bh) * ph as f32).floor().max(0.0) as usize;
        let max_y = (((rect[1] + rect[3]) / bh) * ph as f32)
            .ceil()
            .min((ph.saturating_sub(1)) as f32) as usize;

        for y in min_y..=max_y {
            let pt_y = (y as f32 + 0.5) / ph as f32 * bh;
            for x in min_x..=max_x {
                let pt_x = (x as f32 + 0.5) / pw as f32 * bw;
                let bg = out[(x, y)];
                let mut cur = [
                    bg.r() as f32 / 255.0,
                    bg.g() as f32 / 255.0,
                    bg.b() as f32 / 255.0,
                ];
                blend_annotation_at_point(&mut cur, ann, pt_x, pt_y);
                out[(x, y)] = egui::Color32::from_rgb(
                    (cur[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (cur[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (cur[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                );
            }
        }
    }
    out
}

fn blend_annotation_at_point(cur: &mut [f32; 3], ann: &Annotation, pt_x: f32, pt_y: f32) {
    match ann {
        Annotation::Highlight(h) => {
            let [rx, ry, rw, rh] = h.rect;
            if pt_x < rx || pt_x >= rx + rw || pt_y < ry || pt_y >= ry + rh || rw <= 0.0 || rh <= 0.0
            {
                return;
            }
            let mask_a = if let Some(m) = &h.mask {
                let u = ((pt_x - rx) / rw).clamp(0.0, 0.9999);
                let v = ((pt_y - ry) / rh).clamp(0.0, 0.9999);
                let mx = (u * m.width as f32) as usize;
                let my = (v * m.height as f32) as usize;
                m.alpha[my * m.width as usize + mx] as f32 / 255.0
            } else {
                1.0
            };
            let eff_a = (h.color[3] as f32 / 255.0) * mask_a;
            for c in 0..3 {
                let src = h.color[c] as f32 / 255.0;
                cur[c] = composite_multiply_channel(cur[c], src, eff_a);
            }
        }
        Annotation::Image(img) => {
            let [rx, ry, rw, rh] = img.rect;
            if rw <= 0.0 || rh <= 0.0 {
                return;
            }
            let center = egui::pos2(rx + rw * 0.5, ry + rh * 0.5);
            let local = if img.rotation_deg.abs() < 1e-4 {
                egui::vec2(pt_x - center.x, pt_y - center.y)
            } else {
                rotate_vec(egui::vec2(pt_x - center.x, pt_y - center.y), -img.rotation_deg)
            };
            if local.x < -rw * 0.5
                || local.x >= rw * 0.5
                || local.y < -rh * 0.5
                || local.y >= rh * 0.5
            {
                return;
            }
            let u = ((local.x + rw * 0.5) / rw).clamp(0.0, 0.9999);
            let v = ((local.y + rh * 0.5) / rh).clamp(0.0, 0.9999);
            let sx = (u * img.pixel_width as f32) as usize;
            let sy = (v * img.pixel_height as f32) as usize;
            let si = (sy * img.pixel_width as usize + sx) * 4;
            let eff_a = (img.rgba_unmultiplied[si + 3] as f32 / 255.0) * img.opacity.clamp(0.0, 1.0);
            let adj_rgb = apply_adjustments_rgb_f32(
                [
                    img.rgba_unmultiplied[si] as f32 / 255.0,
                    img.rgba_unmultiplied[si + 1] as f32 / 255.0,
                    img.rgba_unmultiplied[si + 2] as f32 / 255.0,
                ],
                &img.adjustments,
            );
            for c in 0..3 {
                let src = adj_rgb[c];
                cur[c] = match img.blend_mode {
                    ImageBlendMode::Normal => cur[c] * (1.0 - eff_a) + src * eff_a,
                    ImageBlendMode::Multiply => composite_multiply_channel(cur[c], src, eff_a),
                };
            }
        }
        Annotation::Paint(p) => {
            let [rx, ry, rw, rh] = p.rect;
            if pt_x < rx || pt_x >= rx + rw || pt_y < ry || pt_y >= ry + rh || rw <= 0.0 || rh <= 0.0
            {
                return;
            }
            let u = ((pt_x - rx) / rw).clamp(0.0, 0.9999);
            let v = ((pt_y - ry) / rh).clamp(0.0, 0.9999);
            let sx = (u * p.pixel_width as f32) as usize;
            let sy = (v * p.pixel_height as f32) as usize;
            let si = (sy * p.pixel_width as usize + sx) * 4;
            let eff_a = p.rgba_unmultiplied[si + 3] as f32 / 255.0;
            for c in 0..3 {
                let src = p.rgba_unmultiplied[si + c] as f32 / 255.0;
                cur[c] = cur[c] * (1.0 - eff_a) + src * eff_a;
            }
        }
        Annotation::Text(_) => {}
    }
}

fn rotate_vec(v: egui::Vec2, deg: f32) -> egui::Vec2 {
    if deg.abs() < 1e-5 {
        return v;
    }
    let (sin_t, cos_t) = deg.to_radians().sin_cos();
    egui::vec2(v.x * cos_t - v.y * sin_t, v.x * sin_t + v.y * cos_t)
}

fn rotated_rect_corners(center: egui::Pos2, size: egui::Vec2, rotation_deg: f32) -> [egui::Pos2; 4] {
    let hw = size.x * 0.5;
    let hh = size.y * 0.5;
    [
        center + rotate_vec(egui::vec2(-hw, -hh), rotation_deg), // TL
        center + rotate_vec(egui::vec2(hw, -hh), rotation_deg),  // TR
        center + rotate_vec(egui::vec2(hw, hh), rotation_deg),   // BR
        center + rotate_vec(egui::vec2(-hw, hh), rotation_deg),  // BL
    ]
}

fn rotated_rect_aabb(center: egui::Pos2, size: egui::Vec2, rotation_deg: f32) -> egui::Rect {
    let corners = rotated_rect_corners(center, size, rotation_deg);
    let mut rect = egui::Rect::from_min_max(corners[0], corners[0]);
    for c in &corners[1..] {
        rect.extend_with(*c);
    }
    rect
}

fn rotated_handle_pos(
    center: egui::Pos2,
    size: egui::Vec2,
    rotation_deg: f32,
    handle: ResizeHandle,
) -> egui::Pos2 {
    center + rotate_vec(handle.local_offset(size.x * 0.5, size.y * 0.5), rotation_deg)
}

fn point_in_rotated_rect(pt: egui::Pos2, rect: [f32; 4], rotation_deg: f32) -> bool {
    let [rx, ry, rw, rh] = rect;
    let center = egui::pos2(rx + rw * 0.5, ry + rh * 0.5);
    let local = rotate_vec(pt - center, -rotation_deg);
    local.x.abs() <= rw * 0.5 && local.y.abs() <= rh * 0.5
}

fn hit_corner_rotate_zone(
    pos: egui::Pos2,
    center: egui::Pos2,
    size: egui::Vec2,
    rotation_deg: f32,
) -> Option<f32> {
    let local = rotate_vec(pos - center, -rotation_deg);
    let hw = size.x * 0.5;
    let hh = size.y * 0.5;
    // Inside the image body belongs to Move, not Rotate.
    if local.x.abs() <= (hw - 2.0).max(0.0) && local.y.abs() <= (hh - 2.0).max(0.0) {
        return None;
    }

    let mut best: Option<(f32, f32)> = None;
    for corner in ResizeHandle::CORNERS {
        let corner_pos = rotated_handle_pos(center, size, rotation_deg, corner);
        let dist = corner_pos.distance(pos);
        if dist > HANDLE_HIT_RADIUS_PX && dist <= ROTATE_HIT_RADIUS_PX {
            let outward_angle = (corner_pos - center).angle();
            if best.is_none_or(|(bd, _)| dist < bd) {
                best = Some((dist, outward_angle));
            }
        }
    }
    best.map(|(_, angle)| angle)
}

fn paint_rotated_image(
    painter: &egui::Painter,
    tex_id: egui::TextureId,
    rect: egui::Rect,
    rotation_deg: f32,
    tint: egui::Color32,
) {
    if rotation_deg.abs() < 1e-3 {
        let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        painter.image(tex_id, rect, uv, tint);
        return;
    }

    let corners = rotated_rect_corners(rect.center(), rect.size(), rotation_deg);
    let uvs = [
        egui::pos2(0.0, 0.0),
        egui::pos2(1.0, 0.0),
        egui::pos2(1.0, 1.0),
        egui::pos2(0.0, 1.0),
    ];
    let mut mesh = egui::Mesh::with_texture(tex_id);
    for (pos, uv) in corners.into_iter().zip(uvs) {
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv,
            color: tint,
        });
    }
    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
    painter.add(egui::Shape::mesh(mesh));
}

/// Draw a Photoshop-style curved double-headed rotation cursor at `cursor`,
/// bulging outward along `outward_angle_rad` with crisp white halo + black fill.
fn paint_rotate_cursor(painter: &egui::Painter, cursor: egui::Pos2, outward_angle_rad: f32) {
    let radius = 9.0_f32;
    let half_arc = 0.78_f32; // ~45° each side (~90° total arc)
    let segments = 12usize;

    let outward = egui::vec2(outward_angle_rad.cos(), outward_angle_rad.sin());
    let arc_center = cursor - outward * radius;

    let mut pts = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let a = outward_angle_rad - half_arc + (2.0 * half_arc) * t;
        pts.push(arc_center + egui::vec2(a.cos(), a.sin()) * radius);
    }

    let make_chevron = |angle: f32, dir_sign: f32| -> Vec<egui::Pos2> {
        let tip_base = arc_center + egui::vec2(angle.cos(), angle.sin()) * radius;
        let tangent = egui::vec2(-angle.sin(), angle.cos()) * dir_sign;
        let normal = egui::vec2(angle.cos(), angle.sin());
        let tip = tip_base + tangent * 2.2;
        let w1 = tip_base - tangent * 3.0 + normal * 3.8;
        let w2 = tip_base - tangent * 3.0 - normal * 3.8;
        vec![w1, tip, w2]
    };

    let chev_start = make_chevron(outward_angle_rad - half_arc, -1.0);
    let chev_end = make_chevron(outward_angle_rad + half_arc, 1.0);

    let shadow_off = egui::vec2(0.8, 1.0);
    let shadow_stroke = egui::Stroke::new(4.4, egui::Color32::from_black_alpha(70));
    let halo_stroke = egui::Stroke::new(4.6, egui::Color32::WHITE);
    let body_stroke = egui::Stroke::new(2.2, egui::Color32::BLACK);

    let shift_pts = |v: &[egui::Pos2], off: egui::Vec2| -> Vec<egui::Pos2> {
        v.iter().map(|p| *p + off).collect()
    };

    painter.add(egui::Shape::line(shift_pts(&pts, shadow_off), shadow_stroke));
    painter.add(egui::Shape::line(shift_pts(&chev_start, shadow_off), shadow_stroke));
    painter.add(egui::Shape::line(shift_pts(&chev_end, shadow_off), shadow_stroke));

    painter.add(egui::Shape::line(pts.clone(), halo_stroke));
    painter.add(egui::Shape::line(chev_start.clone(), halo_stroke));
    painter.add(egui::Shape::line(chev_end.clone(), halo_stroke));

    painter.add(egui::Shape::line(pts, body_stroke));
    painter.add(egui::Shape::line(chev_start, body_stroke));
    painter.add(egui::Shape::line(chev_end, body_stroke));
}

fn delete_button_center(center: egui::Pos2, size: egui::Vec2, rotation_deg: f32) -> egui::Pos2 {
    center + rotate_vec(egui::vec2(0.0, -size.y * 0.5 - DELETE_BTN_OFFSET_PX), rotation_deg)
}

fn compute_drag_rotation_deg(
    orig_rotation_deg: f32,
    start_angle_rad: f32,
    cur_angle_rad: f32,
    snap_to_grid: bool,
) -> f32 {
    let delta_deg = (cur_angle_rad - start_angle_rad).to_degrees();
    let raw = (orig_rotation_deg + delta_deg).rem_euclid(360.0);
    if snap_to_grid {
        ((raw / ROTATE_SNAP_DEG).round() * ROTATE_SNAP_DEG).rem_euclid(360.0)
    } else {
        raw
    }
}

fn compute_rotated_resized_rect(
    orig: [f32; 4],
    rotation_deg: f32,
    world_delta: egui::Vec2,
    handle: ResizeHandle,
    shift_lock_aspect: bool,
    aspect_ratio: f32,
) -> [f32; 4] {
    let [ox, oy, ow, oh] = orig;
    if rotation_deg.abs() < 1e-4 {
        return compute_resized_rect(orig, world_delta, handle, shift_lock_aspect, aspect_ratio);
    }

    let orig_center = egui::pos2(ox + ow * 0.5, oy + oh * 0.5);
    let local_delta = rotate_vec(world_delta, -rotation_deg);
    let local_orig = [-ow * 0.5, -oh * 0.5, ow, oh];
    let [nlx, nly, nw, nh] =
        compute_resized_rect(local_orig, local_delta, handle, shift_lock_aspect, aspect_ratio);
    let d_center_local = egui::vec2(nlx + nw * 0.5, nly + nh * 0.5);
    let new_center = orig_center + rotate_vec(d_center_local, rotation_deg);
    [new_center.x - nw * 0.5, new_center.y - nh * 0.5, nw, nh]
}

fn apply_zoom_factor(current: f32, factor: f32) -> f32 {
    if !factor.is_finite() || factor <= 0.0 {
        return current.clamp(MIN_ZOOM, MAX_ZOOM);
    }
    (current * factor).clamp(MIN_ZOOM, MAX_ZOOM)
}

fn lock_draw_rect_aspect(start: egui::Pos2, end: egui::Pos2, aspect_ratio: f32) -> [f32; 4] {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let abs_w = dx.abs().max(1.0);
    let abs_h = dy.abs().max(1.0);
    let (w, h) = if abs_w / aspect_ratio >= abs_h {
        (abs_w, abs_w / aspect_ratio)
    } else {
        (abs_h * aspect_ratio, abs_h)
    };
    let min_x = if dx >= 0.0 { start.x } else { start.x - w };
    let min_y = if dy >= 0.0 { start.y } else { start.y - h };
    [min_x, min_y, w, h]
}

fn compute_resized_rect(
    orig: [f32; 4],
    delta: egui::Vec2,
    handle: ResizeHandle,
    shift_lock_aspect: bool,
    aspect_ratio: f32,
) -> [f32; 4] {
    let [ox, oy, ow, oh] = orig;
    let right0 = ox + ow;
    let bottom0 = oy + oh;

    let mut left = ox;
    let mut top = oy;
    let mut right = right0;
    let mut bottom = bottom0;

    match handle {
        ResizeHandle::Nw => {
            left = (ox + delta.x).min(right0 - MIN_IMAGE_PT);
            top = (oy + delta.y).min(bottom0 - MIN_IMAGE_PT);
        }
        ResizeHandle::N => {
            top = (oy + delta.y).min(bottom0 - MIN_IMAGE_PT);
        }
        ResizeHandle::Ne => {
            right = (right0 + delta.x).max(ox + MIN_IMAGE_PT);
            top = (oy + delta.y).min(bottom0 - MIN_IMAGE_PT);
        }
        ResizeHandle::E => {
            right = (right0 + delta.x).max(ox + MIN_IMAGE_PT);
        }
        ResizeHandle::Se => {
            right = (right0 + delta.x).max(ox + MIN_IMAGE_PT);
            bottom = (bottom0 + delta.y).max(oy + MIN_IMAGE_PT);
        }
        ResizeHandle::S => {
            bottom = (bottom0 + delta.y).max(oy + MIN_IMAGE_PT);
        }
        ResizeHandle::Sw => {
            left = (ox + delta.x).min(right0 - MIN_IMAGE_PT);
            bottom = (bottom0 + delta.y).max(oy + MIN_IMAGE_PT);
        }
        ResizeHandle::W => {
            left = (ox + delta.x).min(right0 - MIN_IMAGE_PT);
        }
    }

    if !shift_lock_aspect {
        return [left, top, right - left, bottom - top];
    }

    let safe_ratio = aspect_ratio.max(0.01);
    let raw_w = (right - left).max(MIN_IMAGE_PT);
    let raw_h = (bottom - top).max(MIN_IMAGE_PT);

    let (w, h) = match handle {
        ResizeHandle::E | ResizeHandle::W => {
            let mut nw = raw_w;
            let mut nh = nw / safe_ratio;
            if nh < MIN_IMAGE_PT {
                nh = MIN_IMAGE_PT;
                nw = nh * safe_ratio;
            }
            (nw, nh)
        }
        ResizeHandle::N | ResizeHandle::S => {
            let mut nh = raw_h;
            let mut nw = nh * safe_ratio;
            if nw < MIN_IMAGE_PT {
                nw = MIN_IMAGE_PT;
                nh = nw / safe_ratio;
            }
            (nw, nh)
        }
        ResizeHandle::Nw | ResizeHandle::Ne | ResizeHandle::Se | ResizeHandle::Sw => {
            let scale_x = raw_w / ow.max(1.0);
            let scale_y = raw_h / oh.max(1.0);
            let (mut nw, mut nh) = if scale_x >= scale_y {
                (raw_w, raw_w / safe_ratio)
            } else {
                (raw_h * safe_ratio, raw_h)
            };
            if nw < MIN_IMAGE_PT {
                nw = MIN_IMAGE_PT;
                nh = nw / safe_ratio;
            }
            if nh < MIN_IMAGE_PT {
                nh = MIN_IMAGE_PT;
                nw = nh * safe_ratio;
            }
            (nw, nh)
        }
    };

    let center_x = ox + ow * 0.5;
    let center_y = oy + oh * 0.5;

    match handle {
        ResizeHandle::Se => [ox, oy, w, h],
        ResizeHandle::Sw => [right0 - w, oy, w, h],
        ResizeHandle::Ne => [ox, bottom0 - h, w, h],
        ResizeHandle::Nw => [right0 - w, bottom0 - h, w, h],
        ResizeHandle::E => [ox, center_y - h * 0.5, w, h],
        ResizeHandle::W => [right0 - w, center_y - h * 0.5, w, h],
        ResizeHandle::S => [center_x - w * 0.5, oy, w, h],
        ResizeHandle::N => [center_x - w * 0.5, bottom0 - h, w, h],
    }
}

fn composite_multiply_channel(bg: f32, src: f32, eff_alpha: f32) -> f32 {
    bg * (1.0 - eff_alpha * (1.0 - src))
}

#[cfg(test)]
fn composite_image_multiply(
    img: &ImageAnnotation,
    page_base_size: egui::Vec2,
    page_image: &egui::ColorImage,
    opacity: f32,
) -> egui::ColorImage {
    let adjusted_buf;
    let src_bytes: &[u8] = if img.adjustments.is_identity() {
        &img.rgba_unmultiplied
    } else {
        adjusted_buf = apply_adjustments(&img.rgba_unmultiplied, &img.adjustments);
        &adjusted_buf
    };
    composite_image_multiply_with_rgba(
        img.rect,
        img.rotation_deg,
        img.pixel_width,
        img.pixel_height,
        src_bytes,
        page_base_size,
        page_image,
        opacity,
    )
}

#[allow(clippy::too_many_arguments)]
fn composite_image_multiply_with_rgba(
    rect: [f32; 4],
    rotation_deg: f32,
    pixel_width: u32,
    pixel_height: u32,
    src_bytes: &[u8],
    page_base_size: egui::Vec2,
    page_image: &egui::ColorImage,
    opacity: f32,
) -> egui::ColorImage {
    let page_w = page_image.width().max(1);
    let page_h = page_image.height().max(1);
    let base_w = page_base_size.x.max(1.0);
    let base_h = page_base_size.y.max(1.0);

    let [rx, ry, rw, rh] = rect;
    let cx = rx + rw * 0.5;
    let cy = ry + rh * 0.5;
    let (sin_t, cos_t) = rotation_deg.to_radians().sin_cos();
    let target_w = (rw / base_w * page_w as f32).round().max(1.0);
    let target_h = (rh / base_h * page_h as f32).round().max(1.0);
    let cap_scale = (MAX_MULTIPLY_PREVIEW_DIM / target_w.max(target_h)).min(1.0);
    let out_w = (target_w * cap_scale).round().max(1.0) as usize;
    let out_h = (target_h * cap_scale).round().max(1.0) as usize;

    let src_w = pixel_width.max(1) as usize;
    let src_h = pixel_height.max(1) as usize;

    let mut pixels = Vec::with_capacity(out_w * out_h);
    let opacity = opacity.clamp(0.0, 1.0);

    for oy in 0..out_h {
        let v = (oy as f32 + 0.5) / out_h as f32;
        let sy = ((v * src_h as f32) as usize).min(src_h - 1);
        let ly = (v - 0.5) * rh;

        for ox in 0..out_w {
            let u = (ox as f32 + 0.5) / out_w as f32;
            let sx = ((u * src_w as f32) as usize).min(src_w - 1);
            let lx = (u - 0.5) * rw;
            let page_x_norm = (cx + lx * cos_t - ly * sin_t) / base_w;
            let page_y_norm = (cy + lx * sin_t + ly * cos_t) / base_h;

            let si = (sy * src_w + sx) * 4;
            let sr = src_bytes[si] as f32 / 255.0;
            let sg = src_bytes[si + 1] as f32 / 255.0;
            let sb = src_bytes[si + 2] as f32 / 255.0;
            let sa = src_bytes[si + 3] as f32 / 255.0;
            let eff_a = (sa * opacity).clamp(0.0, 1.0);

            if page_x_norm >= 0.0
                && page_x_norm <= 1.0
                && page_y_norm >= 0.0
                && page_y_norm <= 1.0
            {
                let px = ((page_x_norm * page_w as f32) as usize).min(page_w - 1);
                let py = ((page_y_norm * page_h as f32) as usize).min(page_h - 1);
                let bg = page_image[(px, py)];
                let out_r = composite_multiply_channel(bg.r() as f32 / 255.0, sr, eff_a);
                let out_g = composite_multiply_channel(bg.g() as f32 / 255.0, sg, eff_a);
                let out_b = composite_multiply_channel(bg.b() as f32 / 255.0, sb, eff_a);
                pixels.push(egui::Color32::from_rgb(
                    (out_r * 255.0).round() as u8,
                    (out_g * 255.0).round() as u8,
                    (out_b * 255.0).round() as u8,
                ));
            } else {
                let min_c = sr.min(sg).min(sb);
                let out_a = ((1.0 - min_c) * eff_a).clamp(0.0, 1.0);
                if out_a <= 1e-4 {
                    pixels.push(egui::Color32::TRANSPARENT);
                } else {
                    let denom = (1.0 - min_c).max(1e-4);
                    let r = (((sr - min_c) / denom) * 255.0).round() as u8;
                    let g = (((sg - min_c) / denom) * 255.0).round() as u8;
                    let b = (((sb - min_c) / denom) * 255.0).round() as u8;
                    let a = (out_a * 255.0).round() as u8;
                    pixels.push(egui::Color32::from_rgba_unmultiplied(r, g, b, a));
                }
            }
        }
    }

    egui::ColorImage::new([out_w, out_h], pixels)
}

fn adjust_brush_size(current: f32, dir: i32, min_size: f32, max_size: f32) -> f32 {
    let ref_val = if dir < 0 { current - 0.1 } else { current };
    let step = if ref_val < 16.0 {
        2.0
    } else if ref_val < 50.0 {
        4.0
    } else {
        10.0
    };
    (current + step * dir as f32).clamp(min_size, max_size)
}

fn compute_pasted_image_rect(
    pixel_width: u32,
    pixel_height: u32,
    page_base_size: egui::Vec2,
    visible_page_rect_pt: egui::Rect,
) -> ([f32; 4], bool) {
    let page_w = page_base_size.x.max(MIN_IMAGE_PT);
    let page_h = page_base_size.y.max(MIN_IMAGE_PT);
    let actual_w = pixel_width.max(1) as f32;
    let actual_h = pixel_height.max(1) as f32;

    let vis_w = if visible_page_rect_pt.width() >= MIN_IMAGE_PT {
        visible_page_rect_pt.width().min(page_w)
    } else {
        page_w
    };
    let vis_h = if visible_page_rect_pt.height() >= MIN_IMAGE_PT {
        visible_page_rect_pt.height().min(page_h)
    } else {
        page_h
    };

    let (w, h, resized) = if actual_w > vis_w || actual_h > vis_h {
        let scale = (vis_w / actual_w).min(vis_h / actual_h);
        (
            (actual_w * scale).max(MIN_IMAGE_PT),
            (actual_h * scale).max(MIN_IMAGE_PT),
            true,
        )
    } else {
        (actual_w.max(MIN_IMAGE_PT), actual_h.max(MIN_IMAGE_PT), false)
    };

    let center = visible_page_rect_pt.center();
    let x = (center.x - w * 0.5).clamp(0.0, (page_w - w).max(0.0));
    let y = (center.y - h * 0.5).clamp(0.0, (page_h - h).max(0.0));
    ([x, y, w, h], resized)
}

struct RowPalette {
    toolbar_bg: egui::Color32,
    toolbar_border: egui::Color32,
    tabs_bg: egui::Color32,
    tabs_border: egui::Color32,
    tab_active_bg: egui::Color32,
    tab_inactive_bg: egui::Color32,
    context_bg: egui::Color32,
    context_border: egui::Color32,
    sidebar_bg: egui::Color32,
    status_bg: egui::Color32,
    canvas_bg: egui::Color32,
    accent: egui::Color32,
}

impl RowPalette {
    fn for_mode(dark: bool) -> Self {
        if dark {
            Self {
                toolbar_bg: egui::Color32::from_rgb(36, 40, 48),
                toolbar_border: egui::Color32::from_rgb(56, 62, 74),
                tabs_bg: egui::Color32::from_rgb(24, 27, 34),
                tabs_border: egui::Color32::from_rgb(48, 54, 66),
                tab_active_bg: egui::Color32::from_rgb(46, 52, 64),
                tab_inactive_bg: egui::Color32::from_rgb(32, 36, 44),
                context_bg: egui::Color32::from_rgb(38, 48, 60),
                context_border: egui::Color32::from_rgb(58, 72, 88),
                sidebar_bg: egui::Color32::from_rgb(31, 35, 43),
                status_bg: egui::Color32::from_rgb(28, 32, 38),
                canvas_bg: egui::Color32::from_rgb(22, 24, 29),
                accent: egui::Color32::from_rgb(76, 154, 255),
            }
        } else {
            Self {
                toolbar_bg: egui::Color32::from_rgb(238, 242, 248),
                toolbar_border: egui::Color32::from_rgb(206, 214, 226),
                tabs_bg: egui::Color32::from_rgb(220, 227, 238),
                tabs_border: egui::Color32::from_rgb(190, 200, 214),
                tab_active_bg: egui::Color32::WHITE,
                tab_inactive_bg: egui::Color32::from_rgb(208, 216, 228),
                context_bg: egui::Color32::from_rgb(232, 241, 252),
                context_border: egui::Color32::from_rgb(192, 208, 228),
                sidebar_bg: egui::Color32::from_rgb(243, 246, 250),
                status_bg: egui::Color32::from_rgb(230, 235, 242),
                canvas_bg: egui::Color32::from_rgb(212, 218, 226),
                accent: egui::Color32::from_rgb(34, 118, 210),
            }
        }
    }
}

fn preferences_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        PathBuf::from(appdata)
            .join("lipi_pdf_editor")
            .join("preferences.txt")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".config")
            .join("lipi_pdf_editor")
            .join("preferences.txt")
    } else {
        PathBuf::from("lipi_preferences.txt")
    }
}

#[cfg(all(target_os = "windows", not(test)))]
fn load_skip_default_pdf_prompt() -> bool {
    let Ok(text) = std::fs::read_to_string(preferences_path()) else {
        return false;
    };
    text.lines()
        .any(|line| line.trim() == "skip_default_pdf_prompt=1")
}

fn save_skip_default_pdf_prompt(skip: bool) {
    let path = preferences_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let val = if skip { "1" } else { "0" };
    let _ = std::fs::write(path, format!("skip_default_pdf_prompt={val}\n"));
}

#[cfg(all(target_os = "windows", not(test)))]
fn is_default_pdf_viewer() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let Ok(out) = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.pdf\UserChoice",
            "/v",
            "ProgId",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    stdout.contains("lipipdfeditor.pdf")
}

fn open_default_apps_settings() {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let uri = "ms-settings:defaultapps?registeredAppMachine=Lipi%20PDF%20Editor";
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", uri])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

fn truncate_tab_name(name: &str) -> String {
    let mut chars = name.chars();
    let first: String = chars.by_ref().take(12).collect();
    if chars.next().is_some() {
        format!("{first}..")
    } else {
        first
    }
}

fn configure_themes(ctx: &egui::Context) {
    let mut light = egui::Visuals::light();
    light.window_corner_radius = egui::CornerRadius::same(6);
    light.panel_fill = egui::Color32::from_rgb(245, 247, 250);
    ctx.style_mut_of(egui::Theme::Light, |s| s.visuals = light);

    let mut dark = egui::Visuals::dark();
    dark.window_corner_radius = egui::CornerRadius::same(6);
    dark.panel_fill = egui::Color32::from_rgb(32, 35, 42);
    ctx.style_mut_of(egui::Theme::Dark, |s| s.visuals = dark);
}

fn load_app_logo_texture(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let pixmap = Pixmap::from_png(Cursor::new(APP_LOGO_PNG)).ok()?;
    let w = pixmap.width() as usize;
    let h = pixmap.height() as usize;
    let rgba = pixmap.take_rgba8(ImageAlphaType::Alpha);
    let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
    Some(ctx.load_texture("lipi_app_logo", image, egui::TextureOptions::LINEAR))
}

fn load_image_file(path: &Path) -> Result<PendingImage, String> {
    let bytes = std::fs::read(path)
        .map_err(|err| format!("Failed to read '{}': {err}", path.display()))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_string());

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_jpeg =
        bytes.starts_with(&[0xFF, 0xD8, 0xFF]) || matches!(ext.as_str(), "jpg" | "jpeg");
    let is_png = bytes.starts_with(&[0x89, b'P', b'N', b'G']) || ext == "png";

    let (pixel_width, pixel_height, rgba_unmultiplied) = if is_jpeg {
        crate::pdf_doc::decode_jpeg_to_rgba(&bytes)
            .map_err(|err| format!("Failed to decode JPEG '{}': {err}", path.display()))?
    } else if is_png {
        let pixmap = Pixmap::from_png(Cursor::new(bytes))
            .map_err(|err| format!("Failed to decode PNG '{}': {err}", path.display()))?;
        (
            u32::from(pixmap.width()),
            u32::from(pixmap.height()),
            pixmap.take_rgba8(ImageAlphaType::Alpha),
        )
    } else {
        return Err(format!(
            "Unsupported image format '{}' (use PNG, JPG, or JPEG)",
            path.display()
        ));
    };

    Ok(PendingImage {
        name,
        pixel_width,
        pixel_height,
        rgba_unmultiplied: Arc::new(rgba_unmultiplied),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_free_without_shift() {
        let orig = [100.0, 100.0, 200.0, 100.0];
        let resized = compute_resized_rect(
            orig,
            egui::vec2(50.0, 80.0),
            ResizeHandle::Se,
            false,
            2.0,
        );
        assert_eq!(resized, [100.0, 100.0, 250.0, 180.0]);
    }

    #[test]
    fn resize_locked_with_shift_corner() {
        let orig = [100.0, 100.0, 200.0, 100.0];
        let resized = compute_resized_rect(
            orig,
            egui::vec2(100.0, 10.0),
            ResizeHandle::Se,
            true,
            2.0,
        );
        assert!((resized[0] - 100.0).abs() < 1e-3);
        assert!((resized[1] - 100.0).abs() < 1e-3);
        assert!((resized[2] - 300.0).abs() < 1e-3);
        assert!((resized[3] - 150.0).abs() < 1e-3);
    }

    #[test]
    fn resize_nw_anchors_bottom_right() {
        let orig = [100.0, 100.0, 200.0, 100.0];
        let resized = compute_resized_rect(
            orig,
            egui::vec2(-100.0, 20.0),
            ResizeHandle::Nw,
            true,
            2.0,
        );
        assert!((resized[0] + resized[2] - 300.0).abs() < 1e-3);
        assert!((resized[1] + resized[3] - 200.0).abs() < 1e-3);
        assert!((resized[2] / resized[3] - 2.0).abs() < 1e-3);
    }

    #[test]
    fn resize_edge_with_shift_keeps_center() {
        let orig = [100.0, 100.0, 200.0, 100.0];
        let resized = compute_resized_rect(
            orig,
            egui::vec2(100.0, 0.0),
            ResizeHandle::E,
            true,
            2.0,
        );
        assert!((resized[0] - 100.0).abs() < 1e-3);
        assert!((resized[2] - 300.0).abs() < 1e-3);
        assert!((resized[3] - 150.0).abs() < 1e-3);
        assert!((resized[1] + resized[3] * 0.5 - 150.0).abs() < 1e-3);
    }

    #[test]
    fn resize_clamps_to_min_size() {
        let orig = [50.0, 50.0, 100.0, 100.0];
        let resized = compute_resized_rect(
            orig,
            egui::vec2(-500.0, -500.0),
            ResizeHandle::Se,
            false,
            1.0,
        );
        assert_eq!(resized[2], MIN_IMAGE_PT);
        assert_eq!(resized[3], MIN_IMAGE_PT);
    }

    #[test]
    fn multiply_blend_white_invisible_and_slider_scales() {
        let bg = 0.42;
        assert!((composite_multiply_channel(bg, 1.0, 1.0) - bg).abs() < 1e-5);
        assert!((composite_multiply_channel(bg, 0.0, 0.0) - bg).abs() < 1e-5);
        assert!((composite_multiply_channel(bg, 0.0, 1.0) - 0.0).abs() < 1e-5);
        assert!((composite_multiply_channel(bg, 0.0, 0.5) - bg * 0.5).abs() < 1e-5);
        assert!((composite_multiply_channel(0.5, 0.2, 1.0) - 0.1).abs() < 1e-5);
    }

    #[test]
    fn brush_smoothness_falloff_behaves_correctly() {
        // Hard brush (smoothness = 0.0): solid interior, 0 outside
        assert!((brush_falloff(0.0, 10.0, 0.0) - 1.0).abs() < 1e-5);
        assert!((brush_falloff(8.5, 10.0, 0.0) - 1.0).abs() < 1e-5);
        assert_eq!(brush_falloff(10.5, 10.0, 0.0), 0.0);

        // Soft brush (smoothness = 1.0): 1.0 at center, ~0.5 halfway, 0 at rim
        assert!((brush_falloff(0.0, 10.0, 1.0) - 1.0).abs() < 1e-5);
        assert!((brush_falloff(5.0, 10.0, 1.0) - 0.5).abs() < 1e-4);
        assert_eq!(brush_falloff(10.0, 10.0, 1.0), 0.0);
    }

    #[test]
    fn color_eyedropper_samples_pdf_and_overlays() {
        let mut page_img = egui::ColorImage::filled([100, 100], egui::Color32::from_rgb(20, 40, 200));
        page_img[(10, 10)] = egui::Color32::from_rgb(12, 180, 90);
        let base_size = egui::vec2(100.0, 100.0);

        // Raw PDF pixel
        let c0 = sample_composite_pixel(&page_img, base_size, &[], 10.5, 10.5);
        assert_eq!(c0, egui::Color32::from_rgb(12, 180, 90));

        // Paint overlay overrides underlying PDF color
        let paint = Annotation::Paint(PaintAnnotation {
            id: 1,
            page_uid: 1,
            rect: [0.0, 0.0, 50.0, 50.0],
            pixel_width: 1,
            pixel_height: 1,
            rgba_unmultiplied: Arc::new(vec![240, 30, 50, 255]),
        });
        let c1 = sample_composite_pixel(&page_img, base_size, &[paint], 10.5, 10.5);
        assert_eq!(c1, egui::Color32::from_rgb(240, 30, 50));
    }

    #[test]
    fn clone_brush_copies_source_pixels() {
        let mut src = egui::ColorImage::filled([100, 100], egui::Color32::WHITE);
        for y in 0..20 {
            for x in 0..20 {
                src[(x, y)] = egui::Color32::from_rgb(220, 30, 30);
            }
        }
        let kind = ActiveStrokeKind::Clone {
            offset: egui::vec2(-50.0, -50.0), // samples (10, 10) when stamping (60, 60)
            source_snapshot: Arc::new(src),
        };
        let mut stroke = ActivePaintStroke::new(1, egui::vec2(100.0, 100.0), egui::pos2(60.0, 60.0), 8.0, 0.0, kind);
        stroke.stamp_dab(egui::pos2(60.0, 60.0));
        let ann = stroke.into_paint_annotation(99).expect("should produce cropped paint annotation");
        assert!(ann.rect[0] >= 50.0 && ann.rect[1] >= 50.0);
        let mid_idx = ((ann.pixel_height / 2) * ann.pixel_width + (ann.pixel_width / 2)) as usize * 4;
        assert_eq!(ann.rgba_unmultiplied[mid_idx], 220);
        assert_eq!(ann.rgba_unmultiplied[mid_idx + 1], 30);
        assert_eq!(ann.rgba_unmultiplied[mid_idx + 2], 30);
        assert_eq!(ann.rgba_unmultiplied[mid_idx + 3], 255);
    }

    #[test]
    fn eraser_softly_erases_rgba_and_highlight_alpha() {
        let mut rgba = vec![255u8; 10 * 10 * 4];
        let orig_a = vec![255u8; 10 * 10];
        let mut mask = vec![0.0f32; 10 * 10];
        let changed = erase_rgba_buffer(
            &mut rgba,
            &orig_a,
            &mut mask,
            10,
            10,
            [0.0, 0.0, 10.0, 10.0],
            0.0,
            egui::pos2(5.0, 5.0),
            3.0,
            0.0,
        );
        assert!(changed);
        // Center pixel erased to 0
        assert_eq!(rgba[(5 * 10 + 5) * 4 + 3], 0);
        // Far corner untouched (255)
        assert_eq!(rgba[3], 255);

        let mut hl_alpha = vec![255u8; 10 * 10];
        let hl_orig = vec![255u8; 10 * 10];
        let mut hl_mask = vec![0.0f32; 10 * 10];
        let hl_changed = erase_alpha_buffer(
            &mut hl_alpha,
            &hl_orig,
            &mut hl_mask,
            10,
            10,
            [0.0, 0.0, 10.0, 10.0],
            egui::pos2(5.0, 5.0),
            3.0,
            0.0,
        );
        assert!(hl_changed);
        assert_eq!(hl_alpha[5 * 10 + 5], 0);
        assert_eq!(hl_alpha[0], 255);
    }

    #[test]
    fn bracket_keys_adjust_brush_size_symmetrically() {
        assert_eq!(adjust_brush_size(14.0, 1, 2.0, 150.0), 16.0);
        assert_eq!(adjust_brush_size(16.0, 1, 2.0, 150.0), 20.0);
        assert_eq!(adjust_brush_size(20.0, -1, 2.0, 150.0), 16.0);
        assert_eq!(adjust_brush_size(16.0, -1, 2.0, 150.0), 14.0);
        assert_eq!(adjust_brush_size(50.0, 1, 2.0, 150.0), 60.0);
        assert_eq!(adjust_brush_size(60.0, -1, 2.0, 150.0), 50.0);
        assert_eq!(adjust_brush_size(2.0, -1, 2.0, 150.0), 2.0);
        assert_eq!(adjust_brush_size(150.0, 1, 2.0, 150.0), 150.0);
    }

    #[test]
    fn corner_rotate_zone_and_hit_testing_work_when_rotated() {
        let rect = [100.0, 100.0, 100.0, 60.0];
        let center = egui::pos2(150.0, 130.0);
        let size = egui::vec2(100.0, 60.0);

        // Unrotated: inside hits, outside far corner misses, slightly outside SE corner triggers rotate.
        assert!(point_in_rotated_rect(center, rect, 0.0));
        assert!(hit_corner_rotate_zone(center, center, size, 0.0).is_none());
        let se_handle = rotated_handle_pos(center, size, 0.0, ResizeHandle::Se);
        assert!(hit_corner_rotate_zone(se_handle, center, size, 0.0).is_none());
        let se_outside = se_handle + egui::vec2(12.0, 12.0);
        let angle = hit_corner_rotate_zone(se_outside, center, size, 0.0)
            .expect("expected rotate zone outside SE corner");
        assert!(angle > 0.0 && angle < std::f32::consts::FRAC_PI_2);

        // 90° CW rotated: top-center of unrotated box becomes right-center, so (190, 130) hits
        // while (150, 90) is outside? Wait: original half-height=30 (now half-width=30), original half-width=50 (now half-height=50)!
        assert!(point_in_rotated_rect(egui::pos2(150.0, 175.0), rect, 90.0));
        assert!(!point_in_rotated_rect(egui::pos2(195.0, 130.0), rect, 90.0));
        let rot_corner = rotated_handle_pos(center, size, 90.0, ResizeHandle::Ne);
        let rot_outside = rot_corner + egui::vec2(12.0, 12.0);
        assert!(hit_corner_rotate_zone(rot_outside, center, size, 90.0).is_some());
    }

    #[test]
    fn drag_rotation_supports_free_degrees_and_shift_snap() {
        let deg = compute_drag_rotation_deg(10.0, 0.0, 33.5_f32.to_radians(), false);
        assert!((deg - 43.5).abs() < 1e-3);

        // Shift snaps to nearest 15° increment
        let snapped = compute_drag_rotation_deg(10.0, 0.0, 33.5_f32.to_radians(), true);
        assert!((snapped - 45.0).abs() < 1e-3);

        // Wraps cleanly below 0° into 0..360
        let wrapped = compute_drag_rotation_deg(5.0, 0.0, (-20.0_f32).to_radians(), false);
        assert!((wrapped - 345.0).abs() < 1e-3);
    }

    #[test]
    fn rotated_resize_keeps_opposite_corner_pinned() {
        let orig = [100.0, 100.0, 100.0, 50.0];
        let rot = 90.0;
        let orig_center = egui::pos2(150.0, 125.0);
        let nw_before = rotated_handle_pos(orig_center, egui::vec2(100.0, 50.0), rot, ResizeHandle::Nw);

        // Pull SE corner outward by (+20, +10) in page space
        let resized = compute_rotated_resized_rect(
            orig,
            rot,
            egui::vec2(-20.0, 30.0),
            ResizeHandle::Se,
            false,
            2.0,
        );
        let new_center = egui::pos2(resized[0] + resized[2] * 0.5, resized[1] + resized[3] * 0.5);
        let nw_after =
            rotated_handle_pos(new_center, egui::vec2(resized[2], resized[3]), rot, ResizeHandle::Nw);
        assert!(
            nw_before.distance(nw_after) < 1e-3,
            "NW corner drifted from {nw_before:?} to {nw_after:?}"
        );
    }

    #[test]
    fn multiply_preview_samples_rotated_pdf_background() {
        let mut page_img = egui::ColorImage::filled([200, 200], egui::Color32::WHITE);
        // Paint the RIGHT side of the center (x=130..180, y=80..120) bright RED, leaving TOP side WHITE.
        for y in 80..120 {
            for x in 130..180 {
                page_img[(x, y)] = egui::Color32::from_rgb(255, 0, 0);
            }
        }
        // All-white image centered at (100, 100), rotated 90° CW so its top half overlaps
        // the RED right side (x=130..180) and its bottom half overlaps the WHITE left side (x=20..70).
        // Under Multiply, white takes the underlying PDF color — so top half becomes RED ONLY if
        // rotation sampling is correct (unrotated would sample WHITE at y=50..100).
        let img = ImageAnnotation {
            id: 1,
            page_uid: 1,
            rect: [50.0, 50.0, 100.0, 100.0],
            pixel_width: 1,
            pixel_height: 2,
            rgba_unmultiplied: Arc::new(vec![255, 255, 255, 255, 255, 255, 255, 255]),
            blend_mode: ImageBlendMode::Multiply,
            opacity: 1.0,
            rotation_deg: 90.0,
            adjustments: ImageAdjustments::default(),
        };
        let out = composite_image_multiply(&img, egui::vec2(200.0, 200.0), &page_img, 1.0);
        // Bottom-half pixel (maps to left side of page, x=75, y=100) stays WHITE.
        let bot_px = out[(out.width() / 2, out.height() * 3 / 4)];
        assert!(
            bot_px.r() > 240 && bot_px.g() > 240 && bot_px.b() > 240,
            "expected bottom half over white left side to stay WHITE, got {bot_px:?}"
        );
        // Top-half pixel (maps to right side of page, x=125..150, y=100) turns RED.
        let top_px = out[(out.width() / 2, out.height() / 10)];
        assert!(
            top_px.r() > 240 && top_px.g() < 10 && top_px.b() < 10,
            "expected top half over red right side to turn RED, got {top_px:?}"
        );
    }

    #[test]
    fn zoom_factor_scales_and_clamps() {
        assert!((apply_zoom_factor(1.0, 1.2) - 1.2).abs() < 1e-5);
        assert!((apply_zoom_factor(1.0, 0.5) - 0.5).abs() < 1e-5);
        assert_eq!(apply_zoom_factor(3.5, 2.0), MAX_ZOOM);
        assert_eq!(apply_zoom_factor(0.3, 0.5), MIN_ZOOM);
        assert_eq!(apply_zoom_factor(1.0, f32::NAN), 1.0);
    }

    #[test]
    fn pasted_image_keeps_actual_size_when_smaller_and_fits_window_when_larger() {
        let page = egui::vec2(595.0, 842.0);
        let vis = egui::Rect::from_min_max(egui::pos2(0.0, 100.0), egui::pos2(595.0, 700.0));

        // Smaller than visible PDF window -> exact actual size, centered in visible rect.
        let (small_rect, resized_small) = compute_pasted_image_rect(240, 160, page, vis);
        assert!(!resized_small);
        assert!((small_rect[2] - 240.0).abs() < 1e-3);
        assert!((small_rect[3] - 160.0).abs() < 1e-3);
        assert!((small_rect[0] - (595.0 - 240.0) * 0.5).abs() < 1e-3);
        assert!((small_rect[1] - (400.0 - 80.0)).abs() < 1e-3);

        // Larger than visible PDF window -> proportionally resized to fit inside visible window.
        let (big_rect, resized_big) = compute_pasted_image_rect(1920, 1080, page, vis);
        assert!(resized_big);
        assert!(big_rect[2] <= vis.width() + 1e-3);
        assert!(big_rect[3] <= vis.height() + 1e-3);
        let ratio = big_rect[2] / big_rect[3];
        assert!((ratio - 1920.0 / 1080.0).abs() < 1e-2);
        assert!(big_rect[0] >= 0.0 && big_rect[1] >= 0.0);

        // Tall image exceeding visible window height -> constrained by height.
        let (tall_rect, resized_tall) = compute_pasted_image_rect(400, 1200, page, vis);
        assert!(resized_tall);
        assert!((tall_rect[3] - vis.height()).abs() < 1e-2);
        assert!((tall_rect[2] - 200.0).abs() < 1e-2);
    }

    #[test]
    fn tab_name_truncates_after_12_chars_with_two_dots() {
        assert_eq!(truncate_tab_name("doc.pdf"), "doc.pdf");
        assert_eq!(truncate_tab_name("123456789012"), "123456789012");
        assert_eq!(truncate_tab_name("1234567890123"), "123456789012..");
        assert_eq!(
            truncate_tab_name("screencapture-console-firebase.pdf"),
            "screencaptur.."
        );
    }
}
