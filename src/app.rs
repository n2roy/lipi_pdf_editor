use std::collections::{BTreeSet, HashMap};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};

use eframe::egui;
use eframe::egui::epaint::text::{FontData, FontFamily, FontInsert, FontPriority, InsertFontFamily};
use hayro::vello_cpu::Pixmap;
use hayro::vello_cpu::peniko::ImageAlphaType;

use crate::compress::{
    CompressJobEvent, CompressModalState, CompressSettings, compressed_copy_path, format_file_size,
    spawn_compress_job, spawn_compress_preview,
};
use crate::font_manager::{
    FontIndex, FontSearchOutcome, FontSource, InstallResult, InstallTarget, InstalledFont,
    download_and_validate_font, fallback_search_links, install_font_bytes, open_url_in_browser,
    search_font_online,
};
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
use crate::ocr_search::{
    DocSearchCache, OcrCompletionAction, OcrJobEvent, OcrModalState, SearchBarState,
    TextCursorPos, TextInspectResult, cursor_pos_at, inspect_document_text,
    merge_live_annotations_into_search_data, nearest_cursor_pos, page_full_selection,
    spawn_ocr_index_job, text_selection_rects, text_selection_string,
};
use crate::pdf_doc::{
    Annotation, HighlightAnnotation, HighlightMask, ImageAnnotation, ImageBlendMode,
    OpenPdfResult, PaintAnnotation, PdfDoc, RemovedOverlayId, TextAnnotation,
    is_lipi_text_font_name,
};
use crate::pdf_text_edit::{EditedTextRun, PageTextKind, PdfTextRun};
use crate::print_dialog::{
    PrintJobSpec, PrintJobStatus, PrintModalState, PrintOrientation, PrintPageSelection,
    spawn_print_job,
};
use crate::renderer::PdfRenderer;
use crate::shapes::{ShapeAnnotation, ShapeKind, paint_shape_icon, paint_shape_on_canvas};
use crate::signature::{
    DigitalSignatureInfo, SignatureStatus, TrustStore, format_fingerprint_colons,
};
use crate::updater::{
    CURRENT_VERSION, DEVELOPER_NAME, GITHUB_PROFILE_URL, GITHUB_RELEASES_PAGE_URL,
    GITHUB_REPO_URL, UpdateCheckResult, UpdateDownloadResult, UpdateInfo, is_newer_version,
    launch_silent_update_and_relaunch, spawn_update_check, spawn_update_download,
};
use crate::text_format::{
    HIGHLIGHT_COLOR_SWATCHES, LINE_SPACING_PRESETS, MAX_FONT_SIZE_PT, MAX_INDENT_LEVEL,
    MIN_FONT_SIZE_PT, TEXT_COLOR_SWATCHES, TextAlign, TextFormatStyle, TextStylePreset,
    format_hex_rgb, inline_editor_bg_rgb, is_bullet_list, is_numbered_list,
    next_list_continuation_prefix, parse_hex_rgb, toggle_bullet_list, toggle_numbered_list,
    wrap_text_lines,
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
    EditText,
    AddText,
    Highlight,
    InsertImage,
    AddShape,
    ColorBrush,
    CloneBrush,
    Eraser,
}

impl ToolMode {
    fn label(self) -> &'static str {
        match self {
            Self::Select => "Select/Apply",
            Self::EditText => "Edit Text",
            Self::AddText => "Insert Text",
            Self::Highlight => "Highlight",
            Self::InsertImage => "Insert Image",
            Self::AddShape => "Add Shape",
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

struct LoadedEguiFont {
    egui_family: String,
    is_bold: bool,
    is_italic: bool,
}

enum TextEditTarget {
    ExistingPdfRun {
        original: PdfTextRun,
        existing_edit_id: Option<u64>,
        font_path: PathBuf,
        font_face_index: u32,
        font_display_name: String,
        font_source: FontSource,
        egui_family: String,
    },
    AddedTextNote {
        page_uid: u64,
        text_index_on_page: usize,
        x: f32,
        y: f32,
        font_path: Option<PathBuf>,
        font_face_index: u32,
        egui_family: Option<String>,
        box_width: Option<f32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextBoxResizeEdge {
    Right,
    Bottom,
    BottomRight,
}

#[derive(Clone, Copy, Debug)]
struct TextBoxResizeDrag {
    edge: TextBoxResizeEdge,
    start_pos: egui::Pos2,
    start_w_pt: f32,
    start_h_pt: f32,
}

#[derive(Clone, Copy, Debug)]
struct TextBoxMoveDrag {
    start_pos: egui::Pos2,
    start_offset: [f32; 2],
}

#[derive(Clone, Copy, Debug)]
struct TextBoxRotateDrag {
    center_screen: egui::Pos2,
    start_angle_rad: f32,
    orig_rotation_deg: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextColorPickTarget {
    Text,
    Highlight,
}

struct TextColorModal {
    target: TextColorPickTarget,
    original_rgb: Option<[u8; 3]>,
    working_rgb: [u8; 3],
    hex_input: String,
}

struct ActiveTextEdit {
    target: TextEditTarget,
    draft_text: String,
    style: TextFormatStyle,
    /// Optional user-resized (or previously saved) text box width in PDF points.
    box_width_pt: Option<f32>,
    /// Optional user-resized minimum box height in PDF points.
    box_height_pt: Option<f32>,
    /// Live drag offset `[dx, dy]` in PDF points from original anchor.
    offset_pt: [f32; 2],
    /// Clockwise rotation angle in degrees (`0..360`).
    rotation_deg: f32,
    move_drag: Option<TextBoxMoveDrag>,
    resize_drag: Option<TextBoxResizeDrag>,
    rotate_drag: Option<TextBoxRotateDrag>,
    text_select_anchor: Option<egui::text::CCursor>,
    focus_requested: bool,
    /// Suppresses immediate outside-click commit on the exact click that opened this box.
    just_opened: bool,
}

enum FontSearchTask {
    Idle,
    Searching(mpsc::Receiver<FontSearchOutcome>),
    Done(FontSearchOutcome),
}

enum FontDownloadTask {
    Idle,
    Working(mpsc::Receiver<Result<InstallResult, String>>),
    Error(String),
}

struct MissingFontModal {
    pending_run: PdfTextRun,
    search: FontSearchTask,
    download: FontDownloadTask,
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
    selected_shape_id: Option<u64>,
    shape_drag: Option<ImageDragState>,
    last_visible_page_rect_pt: Option<egui::Rect>,
    brush_picking_color: bool,
    clone_source_pt: Option<egui::Pos2>,
    clone_offset: Option<egui::Vec2>,
    clone_picking_source: bool,
    active_stroke: Option<ActivePaintStroke>,
    active_eraser: Option<ActiveEraserStroke>,
    page_undo: HashMap<u64, Vec<UndoEntry>>,
    page_text_cache: Option<(u64, usize, PageTextKind)>,
    active_text_edit: Option<ActiveTextEdit>,
    image_based_notice: bool,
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
    search_cache: DocSearchCache,
    search_bar: SearchBarState,
    status_message: Option<(String, bool)>,
}

#[derive(Clone, Copy, Debug)]
struct OcrTextSelection {
    page_index: usize,
    anchor: TextCursorPos,
    end: TextCursorPos,
    dragging: bool,
}

enum CloseConfirmState {
    SingleTab {
        tab_id: u64,
        file_name: String,
    },
    ExitApp {
        dirty_files: Vec<(u64, String)>,
    },
    UpdateApp {
        info: UpdateInfo,
        installer_path: PathBuf,
        dirty_files: Vec<(u64, String)>,
    },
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
    recent_files: Vec<PathBuf>,
    print_modal: Option<PrintModalState>,
    compress_modal: Option<CompressModalState>,
    search_cache: DocSearchCache,
    search_bar: SearchBarState,
    ocr_modal: Option<OcrModalState>,
    ocr_selection: Option<OcrTextSelection>,
    pending_scroll_to_match: bool,
    show_about_modal: bool,
    check_updates_at_startup: bool,
    update_check_rx: Option<mpsc::Receiver<UpdateCheckResult>>,
    update_check_is_startup: bool,
    update_check_result: Option<UpdateCheckResult>,
    update_download_rx: Option<mpsc::Receiver<UpdateDownloadResult>>,
    update_downloading_version: Option<String>,
    pending_ready_update: Option<(UpdateInfo, PathBuf)>,
    pending_update_prompt: Option<UpdateInfo>,
    skipped_update_version: Option<String>,
    update_download_error: Option<String>,

    // Active document state
    doc: Option<PdfDoc>,
    renderer: PdfRenderer,
    current_page: usize,
    page_jump_input: String,
    zoom: f32,
    tool: ToolMode,

    // Add Text tool state
    text_draft: String,
    text_style: TextFormatStyle,
    text_font_search: String,
    font_family_cache: Vec<String>,
    text_picking_color: Option<TextColorPickTarget>,
    text_color_modal: Option<TextColorModal>,
    last_editor_screen_rect: Option<egui::Rect>,
    /// Exact `(center_screen, size_screen, rotation_deg)` of the rotated inline text editor.
    last_editor_rotated: Option<(egui::Pos2, egui::Vec2, f32)>,
    /// Prevents the mouse-release `clicked()` event of an outside-click that commits a non-empty
    /// Add Text box from immediately spawning a brand-new text box on the next frame.
    suppress_add_text_click: bool,

    // Edit Text & Font Manager state
    font_index: Option<FontIndex>,
    loaded_egui_fonts: HashMap<(PathBuf, u32), LoadedEguiFont>,
    page_text_cache: Option<(u64, usize, PageTextKind)>,
    active_text_edit: Option<ActiveTextEdit>,
    missing_font_modal: Option<MissingFontModal>,
    image_based_notice: bool,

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

    // Add Shape & transform state
    active_shape_kind: ShapeKind,
    default_shape_stroke_color: [u8; 3],
    default_shape_stroke_width: f32,
    default_shape_fill_enabled: bool,
    default_shape_fill_color: [u8; 3],
    default_shape_opacity: f32,
    selected_shape_id: Option<u64>,
    shape_drag: Option<ImageDragState>,

    // Color Brush tool state
    brush_color: [u8; 4],
    brush_size: f32,
    brush_smoothness: f32,
    brush_picking_color: bool,

    // Clone Brush tool state
    clone_size: f32,
    clone_smoothness: f32,
    clone_source_pt: Option<egui::Pos2>,
    clone_offset: Option<egui::Vec2>,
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
    show_unlock_confirm: bool,

    // UI state
    app_logo_tex: Option<egui::TextureHandle>,
    show_pages_panel: bool,
    dragging_page_index: Option<usize>,
    selected_pages: BTreeSet<usize>,
    selection_anchor_page: Option<usize>,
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
            recent_files: load_recent_files(),
            print_modal: None,
            compress_modal: None,
            search_cache: DocSearchCache::default(),
            search_bar: SearchBarState::default(),
            ocr_modal: None,
            ocr_selection: None,
            pending_scroll_to_match: false,
            show_about_modal: false,
            check_updates_at_startup: load_check_updates_at_startup(),
            update_check_rx: None,
            update_check_is_startup: false,
            update_check_result: None,
            update_download_rx: None,
            update_downloading_version: None,
            pending_ready_update: None,
            pending_update_prompt: None,
            skipped_update_version: load_skipped_update_version(),
            update_download_error: None,
            doc: None,
            renderer: PdfRenderer::new(),
            current_page: 0,
            page_jump_input: "1".to_string(),
            zoom: 1.0,
            tool: ToolMode::Select,
            text_draft: String::new(),
            text_style: TextFormatStyle::default(),
            text_font_search: String::new(),
            font_family_cache: Vec::new(),
            text_picking_color: None,
            text_color_modal: None,
            last_editor_screen_rect: None,
            last_editor_rotated: None,
            suppress_add_text_click: false,
            font_index: None,
            loaded_egui_fonts: HashMap::new(),
            page_text_cache: None,
            active_text_edit: None,
            missing_font_modal: None,
            image_based_notice: false,
            highlight_color: [255, 235, 59, 105],
            drag_start_pt: None,
            pending_image: None,
            default_image_blend: ImageBlendMode::Normal,
            default_image_opacity: 1.0,
            next_overlay_id: 1,
            selected_image_id: None,
            image_drag: None,
            last_visible_page_rect_pt: None,
            active_shape_kind: ShapeKind::Rectangle,
            default_shape_stroke_color: [24, 24, 28],
            default_shape_stroke_width: 2.0,
            default_shape_fill_enabled: false,
            default_shape_fill_color: [255, 235, 59],
            default_shape_opacity: 1.0,
            selected_shape_id: None,
            shape_drag: None,
            brush_color: [24, 24, 28, 255],
            brush_size: 14.0,
            brush_smoothness: 0.35,
            brush_picking_color: false,
            clone_size: 24.0,
            clone_smoothness: 0.50,
            clone_source_pt: None,
            clone_offset: None,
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
            show_unlock_confirm: false,
            app_logo_tex: load_app_logo_texture(ctx),
            show_pages_panel: true,
            dragging_page_index: None,
            selected_pages: BTreeSet::new(),
            selection_anchor_page: None,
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

        // After an update finishes and relaunches (either via the one-shot updater flag or by
        // detecting CURRENT_VERSION > last_seen_version), open the About ("?") window once.
        let just_updated_flag = take_just_updated_flag();
        let prev_version = load_last_seen_version();
        let upgraded_version = prev_version
            .as_deref()
            .is_some_and(|prev| is_newer_version(CURRENT_VERSION, prev));
        if just_updated_flag || upgraded_version {
            app.show_about_modal = true;
            app.set_status(format!("Updated to Lipi PDF Editor v{CURRENT_VERSION}"), false);
        }
        save_last_seen_version(CURRENT_VERSION);

        // Only auto-check GitHub Releases at startup when the user explicitly opted in.
        if app.check_updates_at_startup {
            app.start_update_check(ctx, true);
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
                self.active_text_edit = None;
                self.refresh_current_page_text_preview();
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
                        RemovedOverlayId::Shape(id) => {
                            if self.selected_shape_id == Some(id) {
                                self.selected_shape_id = None;
                                self.shape_drag = None;
                            }
                        }
                        RemovedOverlayId::Paint(id) => {
                            self.paint_textures.remove(&id);
                        }
                        RemovedOverlayId::Highlight(id) => {
                            self.highlight_textures.remove(&id);
                        }
                        RemovedOverlayId::Text => {
                            self.active_text_edit = None;
                            self.refresh_current_page_text_preview();
                        }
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
            selected_shape_id: self.selected_shape_id.take(),
            shape_drag: self.shape_drag.take(),
            last_visible_page_rect_pt: self.last_visible_page_rect_pt.take(),
            brush_picking_color: std::mem::take(&mut self.brush_picking_color),
            clone_source_pt: self.clone_source_pt.take(),
            clone_offset: self.clone_offset.take(),
            clone_picking_source: std::mem::take(&mut self.clone_picking_source),
            active_stroke: self.active_stroke.take(),
            active_eraser: self.active_eraser.take(),
            page_undo: std::mem::take(&mut self.page_undo),
            page_text_cache: self.page_text_cache.take(),
            active_text_edit: self.active_text_edit.take(),
            image_based_notice: std::mem::take(&mut self.image_based_notice),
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
            search_cache: std::mem::take(&mut self.search_cache),
            search_bar: std::mem::take(&mut self.search_bar),
            status_message: self.status_message.take(),
        };
        self.parked_tabs.push(parked);
    }

    fn restore_parked_document(&mut self, target_id: u64) -> bool {
        let Some(pos) = self.parked_tabs.iter().position(|t| t.id == target_id) else {
            return false;
        };
        let parked = self.parked_tabs.remove(pos);
        self.dragging_page_index = None;
        self.active_tab_id = Some(parked.id);
        self.doc = Some(parked.doc);
        self.renderer = parked.renderer;
        self.current_page = parked.current_page;
        self.selected_pages = BTreeSet::from([parked.current_page]);
        self.selection_anchor_page = Some(parked.current_page);
        self.page_jump_input = parked.page_jump_input;
        self.zoom = parked.zoom;
        self.tool = parked.tool;
        self.drag_start_pt = parked.drag_start_pt;
        self.next_overlay_id = parked.next_overlay_id;
        self.selected_image_id = parked.selected_image_id;
        self.image_drag = parked.image_drag;
        self.selected_shape_id = parked.selected_shape_id;
        self.shape_drag = parked.shape_drag;
        self.last_visible_page_rect_pt = parked.last_visible_page_rect_pt;
        self.brush_picking_color = parked.brush_picking_color;
        self.clone_source_pt = parked.clone_source_pt;
        self.clone_offset = parked.clone_offset;
        self.clone_picking_source = parked.clone_picking_source;
        self.active_stroke = parked.active_stroke;
        self.active_eraser = parked.active_eraser;
        self.page_undo = parked.page_undo;
        self.page_text_cache = parked.page_text_cache;
        self.active_text_edit = parked.active_text_edit;
        self.image_based_notice = parked.image_based_notice;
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
        self.search_cache = parked.search_cache;
        self.search_bar = parked.search_bar;
        self.status_message = parked.status_message;
        true
    }

    fn switch_to_tab(&mut self, target_id: u64) {
        if self.active_tab_id == Some(target_id) {
            return;
        }
        self.cancel_ocr_modal_if_open();
        self.park_active_document();
        self.restore_parked_document(target_id);
        self.ocr_selection = None;
        self.pending_scroll_to_match = false;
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
            self.selected_shape_id = None;
            self.shape_drag = None;
            self.last_visible_page_rect_pt = None;
            self.brush_picking_color = false;
            self.clone_source_pt = None;
            self.clone_offset = None;
            self.clone_picking_source = false;
            self.page_undo.clear();
            self.page_text_cache = None;
            self.active_text_edit = None;
            self.missing_font_modal = None;
            self.image_based_notice = false;
            self.clear_overlay_caches();
            self.show_metadata = false;
            self.show_signatures_window = false;
            self.show_unlock_confirm = false;
            self.cancel_ocr_modal_if_open();
            self.search_cache.clear();
            self.search_bar.reset();
            self.ocr_selection = None;
            self.pending_scroll_to_match = false;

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
        let opened_path = doc.path().cloned();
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
                self.selected_pages = BTreeSet::from([0]);
                self.selection_anchor_page = Some(0);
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
                self.clone_offset = None;
                self.clone_picking_source = false;
                self.page_undo.clear();
                self.page_text_cache = None;
                self.active_text_edit = None;
                self.missing_font_modal = None;
                self.image_based_notice = false;
                self.clear_overlay_caches();
                self.show_pages_panel = true;
                self.show_metadata = false;
                self.show_signatures_window = false;
            self.show_unlock_confirm = false;
            self.cancel_ocr_modal_if_open();
            self.search_cache.clear();
            self.search_bar.reset();
            self.ocr_selection = None;
            self.pending_scroll_to_match = false;
                self.pending_scroll_to_match = false;
                // Eagerly index vector PDFs (instant, no modal) so Select / View text selection
                // works immediately on open; image-based PDFs wait for Select / Edit / Search click.
                if let Some(doc_ref) = self.doc.as_ref()
                    && let TextInspectResult::HasText(pages) = inspect_document_text(doc_ref)
                {
                    self.search_cache.pages = pages;
                    self.search_cache.has_ocr_data = false;
                    self.search_cache.index_generation =
                        self.search_cache.index_generation.wrapping_add(1);
                }
                if let Some(p) = opened_path {
                    self.record_recent_file(p);
                }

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
        self.page_text_cache = None;
        self.refresh_current_page_text_preview();
    }

    fn ensure_font_index(&mut self) -> &FontIndex {
        if self.font_index.is_none() {
            let idx = FontIndex::scan();
            self.font_family_cache = idx.unique_families();
            self.font_index = Some(idx);
        }
        self.font_index.as_ref().unwrap()
    }

    fn refresh_font_index(&mut self) {
        let idx = FontIndex::scan();
        let count = idx.len();
        self.font_family_cache = idx.unique_families();
        self.font_index = Some(idx);
        self.set_status(format!("Scanned {count} font face(s) in Windows & app cache"), false);
    }

    fn ensure_egui_font_loaded(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        face_index: u32,
    ) -> Result<String, String> {
        let key = (path.to_path_buf(), face_index);
        if let Some(loaded) = self.loaded_egui_fonts.get(&key) {
            return Ok(loaded.egui_family.clone());
        }
        let bytes = std::fs::read(path)
            .map_err(|e| format!("Failed to read font '{}': {e}", path.display()))?;
        let (is_bold, is_italic) = ttf_parser::Face::parse(&bytes, face_index)
            .map(|f| {
                (
                    f.is_bold() || f.weight().to_number() >= 600,
                    f.is_italic() || f.is_oblique(),
                )
            })
            .unwrap_or((false, false));
        let mut data = FontData::from_owned(bytes);
        data.index = face_index;
        let family_name = format!("lipi_font_{}", self.loaded_egui_fonts.len() + 1);
        ctx.add_font(FontInsert::new(
            &family_name,
            data,
            vec![InsertFontFamily {
                family: FontFamily::Name(Arc::from(family_name.as_str())),
                priority: FontPriority::Highest,
            }],
        ));
        self.loaded_egui_fonts.insert(
            key,
            LoadedEguiFont {
                egui_family: family_name.clone(),
                is_bold,
                is_italic,
            },
        );
        Ok(family_name)
    }

    fn resolve_style_font(
        &mut self,
        ctx: &egui::Context,
        family: &str,
        bold: bool,
        italic: bool,
    ) -> Option<(PathBuf, u32, String, FontSource, String)> {
        let hit = self
            .ensure_font_index()
            .find_family_variant(family, bold, italic)
            .map(|f| (f.path.clone(), f.face_index, f.display_label(), f.source))?;
        let egui_family = self.ensure_egui_font_loaded(ctx, &hit.0, hit.1).ok()?;
        Some((hit.0, hit.1, hit.2, hit.3, egui_family))
    }

    fn refresh_page_text_cache(&mut self, notify_if_image_based: bool) {
        let Some(doc) = &self.doc else {
            self.page_text_cache = None;
            return;
        };
        let rev = doc.revision();
        let page = self.current_page;
        let needs_refresh = self
            .page_text_cache
            .as_ref()
            .is_none_or(|(r, p, _)| *r != rev || *p != page);
        if needs_refresh {
            let kind = doc.extract_text_runs_for_page(page);
            let is_img = matches!(kind, PageTextKind::ImageBased);
            let is_ocr = matches!(kind, PageTextKind::InvisibleOcrOnly(_));
            self.page_text_cache = Some((rev, page, kind));
            if notify_if_image_based && is_img {
                self.image_based_notice = true;
                self.set_status(
                    "This PDF page is image-based (no editable text found)",
                    true,
                );
            } else if notify_if_image_based && is_ocr {
                self.set_status(
                    "Scanned PDF with invisible OCR layer only — no visible editable text found",
                    false,
                );
            }
        } else if notify_if_image_based
            && let Some((_, _, PageTextKind::ImageBased)) = &self.page_text_cache
        {
            self.image_based_notice = true;
        }
    }

    fn refresh_current_page_text_preview(&mut self) {
        let Some(doc) = &self.doc else {
            return;
        };
        let extra_ops = match &self.active_text_edit {
            Some(ActiveTextEdit {
                target: TextEditTarget::ExistingPdfRun { original, .. },
                ..
            }) => original.ops.clone(),
            _ => Vec::new(),
        };
        let preview = doc.build_preview_bytes_with_stripped_runs(self.current_page, &extra_ops);
        let pw = doc.render_password().map(str::to_string);
        self.renderer
            .set_page_preview_pdf(self.current_page, preview, pw.as_deref());
    }

    fn cancel_active_text_edit(&mut self) {
        self.text_picking_color = None;
        self.last_editor_screen_rect = None;
        self.last_editor_rotated = None;
        self.suppress_add_text_click = false;
        if self.active_text_edit.take().is_some() {
            self.refresh_current_page_text_preview();
        }
    }

    fn open_editor_for_run(
        &mut self,
        ctx: &egui::Context,
        run: PdfTextRun,
        existing_edit: Option<EditedTextRun>,
    ) {
        let matched: Option<(PathBuf, u32, String, FontSource, String)> =
            if let Some(ed) = &existing_edit {
                let (src, fam) = self
                    .ensure_font_index()
                    .find_match(&run.requested_font)
                    .map_or(
                        (FontSource::AppLocalCache, ed.style.font_family.clone()),
                        |f| (f.source, f.family.clone()),
                    );
                Some((
                    ed.font_path.clone(),
                    ed.font_face_index,
                    ed.font_display_name.clone(),
                    src,
                    fam,
                ))
            } else {
                self.ensure_font_index()
                    .find_match(&run.requested_font)
                    .map(|f: &InstalledFont| {
                        (
                            f.path.clone(),
                            f.face_index,
                            f.display_label(),
                            f.source,
                            f.family.clone(),
                        )
                    })
            };

        let Some((font_path, font_face_index, font_display_name, font_source, family_name)) =
            matched
        else {
            self.missing_font_modal = Some(MissingFontModal {
                pending_run: run,
                search: FontSearchTask::Idle,
                download: FontDownloadTask::Idle,
            });
            return;
        };

        let egui_family = match self.ensure_egui_font_loaded(ctx, &font_path, font_face_index) {
            Ok(name) => name,
            Err(err) => {
                self.set_status(err, true);
                return;
            }
        };

        let (draft_text, style, existing_edit_id, saved_box_w, saved_offset, saved_rotation) =
            if let Some(ed) = existing_edit {
                let mut st = ed.style;
                st.font_size = ed.font_size;
                st.color_rgb = ed.color_rgb;
                if st.font_family.trim().is_empty() {
                    st.font_family = family_name;
                }
                (
                    ed.new_text,
                    st,
                    Some(ed.id),
                    ed.box_width,
                    ed.offset_pt,
                    ed.rotation_deg,
                )
            } else {
                let st = TextFormatStyle::from_basic(
                    family_name,
                    run.font_size,
                    run.color_rgb,
                    run.requested_font.is_bold,
                    run.requested_font.is_italic,
                );
                (run.text.clone(), st, None, None, [0.0, 0.0], 0.0)
            };

        self.text_picking_color = None;
        self.active_text_edit = Some(ActiveTextEdit {
            target: TextEditTarget::ExistingPdfRun {
                original: run,
                existing_edit_id,
                font_path,
                font_face_index,
                font_display_name,
                font_source,
                egui_family,
            },
            draft_text,
            style,
            box_width_pt: saved_box_w,
            box_height_pt: None,
            offset_pt: saved_offset,
            rotation_deg: saved_rotation.rem_euclid(360.0),
            move_drag: None,
            resize_drag: None,
            rotate_drag: None,
            text_select_anchor: None,
            focus_requested: true,
            just_opened: true,
        });
        // Immediately hide the original PDF run while editing so no ghost text peeks out!
        self.refresh_current_page_text_preview();
    }

    fn commit_active_text_edit(&mut self) {
        self.text_picking_color = None;
        self.last_editor_screen_rect = None;
        self.last_editor_rotated = None;
        let Some(edit) = self.active_text_edit.take() else {
            return;
        };
        let Some(page_uid) = self.doc.as_ref().and_then(|d| d.page_uid_at(self.current_page)) else {
            return;
        };
        let pre_snap = self
            .doc
            .as_ref()
            .map(|d| d.annotations_for_page(self.current_page));

        match edit.target {
            TextEditTarget::ExistingPdfRun {
                original,
                existing_edit_id,
                font_path,
                font_face_index,
                font_display_name,
                ..
            } => {
                let is_noop = existing_edit_id.is_none()
                    && edit.draft_text == original.text
                    && (edit.style.font_size - original.font_size).abs() < 0.1
                    && edit.style.color_rgb == original.color_rgb
                    && edit.style.bold == original.requested_font.is_bold
                    && edit.style.italic == original.requested_font.is_italic
                    && !edit.style.has_line_decorations()
                    && edit.style.align == TextAlign::Left
                    && edit.style.indent_level == 0
                    && edit.box_width_pt.is_none()
                    && edit.offset_pt == [0.0, 0.0]
                    && edit.rotation_deg.abs() < 0.05;
                if is_noop {
                    self.refresh_current_page_text_preview();
                    return;
                }
                let id = existing_edit_id.unwrap_or_else(|| {
                    let v = self.next_overlay_id;
                    self.next_overlay_id = self.next_overlay_id.saturating_add(1);
                    v
                });
                let font_size = edit.style.font_size.max(MIN_FONT_SIZE_PT);
                let color_rgb = edit.style.color_rgb;
                let mut style = edit.style;
                style.font_size = font_size;
                let edited = EditedTextRun {
                    id,
                    page_uid,
                    original,
                    new_text: edit.draft_text,
                    font_path,
                    font_face_index,
                    font_display_name,
                    font_size,
                    color_rgb,
                    style,
                    box_width: edit.box_width_pt,
                    offset_pt: edit.offset_pt,
                    rotation_deg: edit.rotation_deg.rem_euclid(360.0),
                };
                if let Some(doc) = self.doc.as_mut() {
                    doc.upsert_edited_text(edited);
                }
                if let Some(snap) = pre_snap {
                    self.push_undo(page_uid, UndoEntry::RestorePage(snap));
                }
                self.refresh_current_page_text_preview();
                self.set_status("Updated PDF text (click again anytime to re-edit)", false);
            }
            TextEditTarget::AddedTextNote {
                page_uid: t_uid,
                text_index_on_page,
                x,
                y,
                font_path,
                font_face_index,
                box_width,
                ..
            } => {
                let mut style = edit.style;
                style.font_size = style.font_size.max(MIN_FONT_SIZE_PT);
                let new_x = x + edit.offset_pt[0];
                let new_y = y + edit.offset_pt[1];
                if let Some(doc) = self.doc.as_mut() {
                    if edit.draft_text.is_empty() {
                        let filtered: Vec<Annotation> = {
                            let mut seen = 0usize;
                            doc.annotations_for_page(self.current_page)
                                .into_iter()
                                .filter(|a| match a {
                                    Annotation::Text(_) => {
                                        let keep = seen != text_index_on_page;
                                        seen += 1;
                                        keep
                                    }
                                    _ => true,
                                })
                                .collect()
                        };
                        doc.replace_page_annotations(t_uid, filtered);
                    } else {
                        doc.update_text_annotation(
                            t_uid,
                            text_index_on_page,
                            new_x,
                            new_y,
                            edit.draft_text,
                            style,
                            font_path,
                            font_face_index,
                            edit.box_width_pt.or(box_width),
                            edit.rotation_deg,
                        );
                    }
                }
                if let Some(snap) = pre_snap {
                    self.push_undo(page_uid, UndoEntry::RestorePage(snap));
                }
                self.set_status("Updated text annotation", false);
            }
        }
    }

    fn delete_active_text_edit(&mut self) {
        self.text_picking_color = None;
        self.last_editor_screen_rect = None;
        self.last_editor_rotated = None;
        self.suppress_add_text_click = false;
        let Some(edit) = self.active_text_edit.take() else {
            return;
        };
        let Some(page_uid) = self.doc.as_ref().and_then(|d| d.page_uid_at(self.current_page)) else {
            return;
        };
        let pre_snap = self
            .doc
            .as_ref()
            .map(|d| d.annotations_for_page(self.current_page));

        match edit.target {
            TextEditTarget::AddedTextNote {
                page_uid: t_uid,
                text_index_on_page,
                ..
            } => {
                let mut removed_non_empty = !edit.draft_text.is_empty();
                if let Some(doc) = self.doc.as_mut() {
                    let mut seen = 0usize;
                    let filtered: Vec<Annotation> = doc
                        .annotations_for_page(self.current_page)
                        .into_iter()
                        .filter(|a| match a {
                            Annotation::Text(t) => {
                                let is_target = seen == text_index_on_page;
                                seen += 1;
                                if is_target && !t.text.is_empty() {
                                    removed_non_empty = true;
                                }
                                !is_target
                            }
                            _ => true,
                        })
                        .collect();
                    doc.replace_page_annotations(t_uid, filtered);
                }
                if removed_non_empty
                    && let Some(snap) = pre_snap
                {
                    self.push_undo(page_uid, UndoEntry::RestorePage(snap));
                }
                self.refresh_current_page_text_preview();
                self.set_status("Deleted text box", false);
            }
            TextEditTarget::ExistingPdfRun {
                original,
                existing_edit_id,
                font_path,
                font_face_index,
                font_display_name,
                ..
            } => {
                let id = existing_edit_id.unwrap_or_else(|| {
                    let v = self.next_overlay_id;
                    self.next_overlay_id = self.next_overlay_id.saturating_add(1);
                    v
                });
                let font_size = edit.style.font_size.max(MIN_FONT_SIZE_PT);
                let color_rgb = edit.style.color_rgb;
                let mut style = edit.style;
                style.font_size = font_size;
                let deleted = EditedTextRun {
                    id,
                    page_uid,
                    original,
                    new_text: String::new(),
                    font_path,
                    font_face_index,
                    font_display_name,
                    font_size,
                    color_rgb,
                    style,
                    box_width: edit.box_width_pt,
                    offset_pt: edit.offset_pt,
                    rotation_deg: edit.rotation_deg.rem_euclid(360.0),
                };
                if let Some(doc) = self.doc.as_mut() {
                    doc.upsert_edited_text(deleted);
                }
                if let Some(snap) = pre_snap {
                    self.push_undo(page_uid, UndoEntry::RestorePage(snap));
                }
                self.refresh_current_page_text_preview();
                self.set_status("Deleted text (Undo or Revert to restore)", false);
            }
        }
    }

    fn revert_active_text_edit(&mut self) {
        let Some(edit) = self.active_text_edit.take() else {
            return;
        };
        if let TextEditTarget::ExistingPdfRun {
            existing_edit_id: Some(edit_id),
            original,
            ..
        } = edit.target
            && let Some(doc) = self.doc.as_mut()
        {
            let pre_snap = doc.annotations_for_page(self.current_page);
            let mut filtered = pre_snap.clone();
            filtered.retain(|a| !matches!(a, Annotation::EditedText(e) if e.id == edit_id));
            doc.replace_page_annotations(original.page_uid, filtered);
            self.push_undo(original.page_uid, UndoEntry::RestorePage(pre_snap));
            self.refresh_current_page_text_preview();
            self.set_status("Reverted text back to original PDF text", false);
        }
    }

    fn start_font_search(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.missing_font_modal.as_mut() else {
            return;
        };
        let req = modal.pending_run.requested_font.clone();
        let (tx, rx) = mpsc::channel();
        let ctx_clone = ctx.clone();
        std::thread::spawn(move || {
            let outcome = search_font_online(&req);
            let _ = tx.send(outcome);
            ctx_clone.request_repaint();
        });
        modal.search = FontSearchTask::Searching(rx);
        modal.download = FontDownloadTask::Idle;
    }

    fn start_font_download(&mut self, ctx: &egui::Context, url: String, target: InstallTarget) {
        let Some(modal) = self.missing_font_modal.as_mut() else {
            return;
        };
        let suggested_name = modal.pending_run.requested_font.clean_name.clone();
        let (tx, rx) = mpsc::channel();
        let ctx_clone = ctx.clone();
        std::thread::spawn(move || {
            let res = download_and_validate_font(&url)
                .and_then(|bytes| install_font_bytes(&bytes, &suggested_name, target));
            let _ = tx.send(res);
            ctx_clone.request_repaint();
        });
        modal.download = FontDownloadTask::Working(rx);
    }

    fn browse_local_font_for_modal(&mut self, ctx: &egui::Context) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("Choose Font File (.ttf / .otf)")
            .add_filter("Fonts (TTF, OTF)", &["ttf", "otf"])
            .pick_file()
        else {
            return;
        };
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                if let Some(m) = self.missing_font_modal.as_mut() {
                    m.download = FontDownloadTask::Error(format!("Failed to read font file: {e}"));
                }
                return;
            }
        };
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("custom_font")
            .to_string();
        match install_font_bytes(&bytes, &stem, InstallTarget::WindowsUser) {
            Ok(res) => self.finish_font_install(ctx, res),
            Err(err) => {
                if let Some(m) = self.missing_font_modal.as_mut() {
                    m.download = FontDownloadTask::Error(err);
                }
            }
        }
    }

    fn finish_font_install(&mut self, ctx: &egui::Context, install: InstallResult) {
        let summary = install.summary();
        let installed_path = install.path().to_path_buf();
        self.font_index = Some(FontIndex::scan());

        let Some(modal) = self.missing_font_modal.take() else {
            self.set_status(summary, false);
            return;
        };
        let run = modal.pending_run;
        let font_source = match install {
            InstallResult::InstalledSystem(_) => FontSource::SystemWindows,
            InstallResult::InstalledUser(_) => FontSource::UserWindows,
            InstallResult::InstalledAppCache(_) => FontSource::AppLocalCache,
        };
        let (display_name, family_name) = self
            .font_index
            .as_ref()
            .and_then(|idx| idx.find_match(&run.requested_font))
            .map_or_else(
                || {
                    (
                        run.requested_font.display_name(),
                        run.requested_font.family_guess.clone(),
                    )
                },
                |f: &InstalledFont| (f.display_label(), f.family.clone()),
            );

        if let Some(idx) = &self.font_index {
            self.font_family_cache = idx.unique_families();
        }

        let egui_family = match self.ensure_egui_font_loaded(ctx, &installed_path, 0) {
            Ok(name) => name,
            Err(err) => {
                self.set_status(err, true);
                return;
            }
        };

        let draft = run.text.clone();
        let style = TextFormatStyle::from_basic(
            family_name,
            run.font_size,
            run.color_rgb,
            run.requested_font.is_bold,
            run.requested_font.is_italic,
        );
        self.active_text_edit = Some(ActiveTextEdit {
            target: TextEditTarget::ExistingPdfRun {
                original: run,
                existing_edit_id: None,
                font_path: installed_path,
                font_face_index: 0,
                font_display_name: display_name,
                font_source,
                egui_family,
            },
            draft_text: draft,
            style,
            box_width_pt: None,
            box_height_pt: None,
            offset_pt: [0.0, 0.0],
            rotation_deg: 0.0,
            move_drag: None,
            resize_drag: None,
            rotate_drag: None,
            text_select_anchor: None,
            focus_requested: true,
            just_opened: true,
        });
        self.refresh_current_page_text_preview();
        self.set_status(summary, false);
    }

    fn create_new_pdf(&mut self) {
        // Default standard blank A4 page (595 × 842 pt).
        match PdfDoc::new_blank((595.0, 842.0)) {
            Ok(doc) => {
                self.activate_document(doc);
                self.set_status("Created new blank PDF (A4)", false);
            }
            Err(err) => self.set_status(err, true),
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
                self.active_text_edit = None;
                self.page_text_cache = None;
                self.image_based_notice = false;
                self.ocr_selection = None;
                self.selected_image_id = None;
                self.image_drag = None;
                self.selected_shape_id = None;
                self.shape_drag = None;
                self.drag_start_pt = None;
                self.active_stroke = None;
                self.active_eraser = None;
                self.clone_source_pt = None;
                self.clone_offset = None;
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

    fn delete_selected_shape(&mut self) {
        let Some(shape_id) = self.selected_shape_id else {
            return;
        };
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let page_uid = doc.page_uid_at(self.current_page);
        let pre_snapshot = page_uid.map(|_| doc.annotations_for_page(self.current_page));
        if doc.delete_shape_annotation(shape_id) {
            if let (Some(uid), Some(snap)) = (page_uid, pre_snapshot) {
                self.push_undo(uid, UndoEntry::RestorePage(snap));
            }
            self.selected_shape_id = None;
            self.shape_drag = None;
            self.set_status("Deleted shape", false);
        }
    }

    fn apply_selected_shape_to_all_pages(&mut self) {
        let Some(shape_id) = self.selected_shape_id else {
            return;
        };
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let added = doc.duplicate_shape_to_all_pages(shape_id, &mut self.next_overlay_id);
        if added > 0 {
            self.set_status(format!("Copied shape to {added} other page(s)"), false);
        } else {
            self.set_status("Document has only one page", false);
        }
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
                self.selected_pages = BTreeSet::from([new_idx]);
                self.selection_anchor_page = Some(new_idx);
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
                self.selected_pages = BTreeSet::from([new_idx]);
                self.selection_anchor_page = Some(new_idx);
                self.set_status(
                    format!("Duplicated page {} → {}", src + 1, new_idx + 1),
                    false,
                );
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn move_current_page(&mut self, delta: isize) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let from = self.current_page;
        let to_signed = from as isize + delta;
        if to_signed < 0 || to_signed >= doc.page_count() as isize {
            return;
        }
        self.reorder_page(from, to_signed as usize);
    }

    fn reorder_page(&mut self, from: usize, to: usize) {
        if from == to {
            return;
        }
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        match doc.move_page(from, to) {
            Ok(new_idx) => {
                self.sync_renderer_from_doc();
                self.current_page = new_idx;
                self.selected_pages = BTreeSet::from([new_idx]);
                self.selection_anchor_page = Some(new_idx);
                self.page_jump_input = (new_idx + 1).to_string();
                self.set_status(format!("Moved page {} → {}", from + 1, to + 1), false);
            }
            Err(err) => self.set_status(err, true),
        }
    }

    fn rotate_selected_pages(&mut self, delta_degrees: i64) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let total = doc.page_count();
        let targets: Vec<usize> = self
            .selected_pages
            .iter()
            .copied()
            .filter(|&i| i < total)
            .collect();
        if targets.is_empty() {
            return;
        }
        let mut rotated = 0usize;
        let mut first_err: Option<String> = None;
        for &idx in &targets {
            match doc.rotate_page(idx, delta_degrees).map(|()| doc.page_uid_at(idx)) {
                Ok(page_uid) => {
                    rotated += 1;
                    if let Some(uid) = page_uid {
                        self.page_undo.remove(&uid);
                    }
                }
                Err(err) => {
                    first_err = Some(err);
                    break;
                }
            }
        }
        if rotated > 0 {
            self.clear_overlay_caches();
            self.image_drag = None;
            self.clone_source_pt = None;
            self.clone_offset = None;
            self.sync_renderer_from_doc();
            if rotated == 1 {
                self.set_status(
                    format!("Rotated page {} by {delta_degrees:+}°", targets[0] + 1),
                    false,
                );
            } else {
                self.set_status(
                    format!("Rotated {rotated} selected pages by {delta_degrees:+}°"),
                    false,
                );
            }
        } else if let Some(err) = first_err {
            self.set_status(err, true);
        }
    }

    fn delete_selected_pages(&mut self) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let total = doc.page_count();
        if total <= 1 {
            self.set_status("Cannot delete the last remaining page", true);
            return;
        }
        let mut targets: Vec<usize> = self
            .selected_pages
            .iter()
            .copied()
            .filter(|&i| i < total)
            .collect();
        if targets.is_empty() {
            targets.push(self.current_page);
        }
        // Always leave at least 1 page remaining.
        targets.sort_unstable_by(|a, b| b.cmp(a));
        while targets.len() >= total {
            targets.pop();
        }
        let deleted_count = targets.len();
        let mut last_new_idx = self.current_page;
        if let Some(doc_mut) = self.doc.as_mut() {
            for idx in targets {
                let removed_uid = doc_mut.page_uid_at(idx);
                if let Ok(next_idx) = doc_mut.delete_page(idx) {
                    if let Some(uid) = removed_uid {
                        self.page_undo.remove(&uid);
                    }
                    last_new_idx = next_idx;
                }
            }
        }
        self.selected_image_id = None;
        self.image_drag = None;
        self.active_stroke = None;
        self.active_eraser = None;
        self.sync_renderer_from_doc();
        self.go_to_page(last_new_idx);
        self.selected_pages = BTreeSet::from([last_new_idx]);
        self.selection_anchor_page = Some(last_new_idx);
        if deleted_count == 1 {
            self.set_status("Deleted 1 page", false);
        } else {
            self.set_status(format!("Deleted {deleted_count} pages"), false);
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
                self.shape_drag = None;
                self.clone_source_pt = None;
                self.clone_offset = None;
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
                self.shape_drag = None;
                self.clone_source_pt = None;
                self.clone_offset = None;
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
            new_pdf_sc,
            open_sc,
            save_sc,
            save_as_sc,
            print_sc,
            search_sc,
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
            copy_sc,
            select_all_sc,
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
                cmd && !shift && i.key_pressed(egui::Key::N),
                cmd && i.key_pressed(egui::Key::O),
                cmd && !shift && i.key_pressed(egui::Key::S),
                cmd && shift && i.key_pressed(egui::Key::S),
                cmd && !shift && i.key_pressed(egui::Key::P),
                cmd && !shift && i.key_pressed(egui::Key::F),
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
                cmd && !shift && !typing && i.key_pressed(egui::Key::C),
                cmd && !shift && !typing && i.key_pressed(egui::Key::A),
                dx,
                dy,
            )
        });

        if new_pdf_sc {
            self.create_new_pdf();
        }
        if open_sc {
            self.open_pdf_dialog();
        }
        if print_sc && self.doc.is_some() {
            self.open_print_modal();
        }
        if search_sc {
            self.trigger_search(ctx);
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
        if copy_sc && self.ocr_selection.is_some() {
            self.copy_ocr_selection();
        }
        if select_all_sc
            && matches!(self.tool, ToolMode::Select | ToolMode::EditText)
            && (self.tool == ToolMode::Select || self.search_cache.ocr_completed)
            && let Some(page) = self.search_cache.pages.get(&self.current_page)
            && let Some((start, end)) = page_full_selection(page)
        {
            self.ocr_selection = Some(OcrTextSelection {
                page_index: self.current_page,
                anchor: start,
                end,
                dragging: false,
            });
            let sel_len = text_selection_string(page, start, end).chars().count();
            let ro_tag = if page.from_ocr {
                " (Read-only OCR)"
            } else {
                ""
            };
            self.set_status(
                format!("Selected {sel_len} character(s) — press Ctrl+C to copy{ro_tag}"),
                false,
            );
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
            } else if self.selected_shape_id.is_some() {
                self.selected_shape_id = None;
                self.shape_drag = None;
                self.set_status("Unselected shape", false);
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
        if delete_key && self.active_adjustment.is_none() {
            if self.selected_image_id.is_some() {
                self.delete_selected_image();
            } else if self.selected_shape_id.is_some() {
                self.delete_selected_shape();
            }
        }
        if (nudge_dx != 0.0 || nudge_dy != 0.0) && self.active_adjustment.is_none() {
            if let Some(img_id) = self.selected_image_id
                && let Some(doc) = self.doc.as_mut()
                && let Some(img) = doc.image_annotation(img_id)
            {
                let [x, y, w, h] = img.rect;
                doc.set_image_rect(img_id, [x + nudge_dx, y + nudge_dy, w, h]);
            } else if let Some(shape_id) = self.selected_shape_id
                && let Some(doc) = self.doc.as_mut()
                && let Some(s) = doc.shape_annotation(shape_id)
            {
                let [x, y, w, h] = s.rect;
                doc.set_shape_rect(shape_id, [x + nudge_dx, y + nudge_dy, w, h]);
            }
        }
        if esc {
            if self.show_about_modal {
                self.show_about_modal = false;
            } else if self.ocr_modal.is_some() {
                self.cancel_ocr_modal_if_open();
            } else if self.search_bar.open {
                self.search_bar.reset();
                self.pending_scroll_to_match = false;
            } else if self.ocr_selection.is_some() {
                self.ocr_selection = None;
            } else if let Some(pm) = self.print_modal.as_ref()
                && !matches!(pm.job_status, PrintJobStatus::Sending(_))
            {
                self.print_modal = None;
            } else if self.text_picking_color.is_some() {
                self.text_picking_color = None;
                self.set_status("Cancelled color picking", false);
            } else if self.text_color_modal.is_some() {
                self.cancel_text_color_modal();
            } else if self.missing_font_modal.is_some() {
                self.missing_font_modal = None;
            } else if self.active_text_edit.is_some() {
                self.cancel_active_text_edit();
            } else if self.active_adjustment.is_some() {
                self.cancel_active_adjustment();
            } else {
                self.drag_start_pt = None;
                self.image_drag = None;
                self.selected_image_id = None;
                self.shape_drag = None;
                self.selected_shape_id = None;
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
                        if icon_only_button(
                            ui,
                            IconKind::Help,
                            egui::vec2(24.0, 22.0),
                            "Help & About Lipi PDF Editor",
                        )
                        .clicked()
                        {
                            self.show_about_modal = !self.show_about_modal;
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
                                        ui.set_min_width(195.0);
                                        if ui
                                            .add(
                                                egui::Button::new("Create New PDF")
                                                    .shortcut_text("Ctrl+N"),
                                            )
                                            .clicked()
                                        {
                                            ui.close();
                                            self.create_new_pdf();
                                        }
                                        if ui
                                            .add(egui::Button::new("Open...").shortcut_text("Ctrl+O"))
                                            .clicked()
                                        {
                                            ui.close();
                                            self.open_pdf_dialog();
                                        }
                                        let mut recent_to_open: Option<PathBuf> = None;
                                        let mut clear_recent = false;
                                        ui.menu_button("Open Recent", |ui| {
                                            ui.set_min_width(220.0);
                                            if self.recent_files.is_empty() {
                                                ui.weak("No recent files");
                                            } else {
                                                for path in &self.recent_files {
                                                    let name = path
                                                        .file_name()
                                                        .map(|n| n.to_string_lossy().into_owned())
                                                        .unwrap_or_else(|| {
                                                            path.display().to_string()
                                                        });
                                                    let exists = path.is_file();
                                                    let label = if exists {
                                                        name
                                                    } else {
                                                        format!("{name} (missing)")
                                                    };
                                                    let resp = ui
                                                        .add_enabled(
                                                            exists,
                                                            egui::Button::new(label),
                                                        )
                                                        .on_hover_text(path.display().to_string());
                                                    if resp.clicked() {
                                                        recent_to_open = Some(path.clone());
                                                        ui.close();
                                                    }
                                                }
                                                ui.separator();
                                                if ui.button("Clear Recent Files").clicked() {
                                                    clear_recent = true;
                                                    ui.close();
                                                }
                                            }
                                        });
                                        if let Some(p) = recent_to_open {
                                            self.load_from_path(&p);
                                        } else if clear_recent {
                                            self.recent_files.clear();
                                            save_recent_files(&self.recent_files);
                                            self.set_status("Cleared recent files", false);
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
                                        if ui
                                            .add_enabled(
                                                has_doc,
                                                egui::Button::new("Print...").shortcut_text("Ctrl+P"),
                                            )
                                            .clicked()
                                        {
                                            ui.close();
                                            self.open_print_modal();
                                        }
                                        if ui
                                            .add_enabled(
                                                has_doc,
                                                egui::Button::new("Compress PDF..."),
                                            )
                                            .clicked()
                                        {
                                            ui.close();
                                            self.open_compress_modal();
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

                                // Tool order: Select / View -> Insert ▾ (Insert Text, Insert Image, Insert Shape)
                                // -> Edit Text -> Highlight -> Brush tools.
                                let activate_tool = |app: &mut Self, mode: ToolMode| {
                                    app.tool = mode;
                                    app.drag_start_pt = None;
                                    app.image_drag = None;
                                    app.active_stroke = None;
                                    app.active_eraser = None;
                                    app.cancel_active_text_edit();
                                    app.brush_picking_color = false;
                                    app.clone_picking_source =
                                        mode == ToolMode::CloneBrush
                                            && app.clone_source_pt.is_none();

                                    if mode != ToolMode::Select {
                                        if app.active_adjustment.is_some() {
                                            app.cancel_active_adjustment();
                                        }
                                        app.selected_image_id = None;
                                        app.selected_shape_id = None;
                                        app.shape_drag = None;
                                    }
                                    if !matches!(mode, ToolMode::Select | ToolMode::EditText) {
                                        app.ocr_selection = None;
                                    }
                                    if mode == ToolMode::AddText && has_doc {
                                        app.ensure_font_index();
                                    }
                                    if mode == ToolMode::InsertImage
                                        && app.pending_image.is_none()
                                        && has_doc
                                    {
                                        app.pick_image_for_insert();
                                    }
                                    if mode == ToolMode::CloneBrush
                                        && app.clone_source_pt.is_none()
                                        && has_doc
                                    {
                                        app.set_status(
                                            "Click on the page (or Alt+Click) to set the Clone source point",
                                            false,
                                        );
                                    }
                                };

                                if icon_selectable_button(
                                    ui,
                                    self.tool == ToolMode::Select,
                                    true,
                                    IconKind::Select,
                                    ToolMode::Select.label(),
                                )
                                .on_hover_text(
                                    "Select/Apply — select & copy text (runs offline OCR on scanned PDFs, read-only)",
                                )
                                .clicked()
                                {
                                    activate_tool(self, ToolMode::Select);
                                    if has_doc {
                                        self.trigger_select_view_with_ocr(&ctx);
                                    }
                                }

                                // Insert dropdown strictly after Select / View (Insert Text, Insert Image, Insert Shape).
                                let insert_active = matches!(
                                    self.tool,
                                    ToolMode::AddText | ToolMode::InsertImage | ToolMode::AddShape
                                );
                                let insert_color = if insert_active {
                                    if dark {
                                        egui::Color32::from_rgb(108, 178, 255)
                                    } else {
                                        egui::Color32::from_rgb(24, 102, 198)
                                    }
                                } else {
                                    ui.visuals().text_color()
                                };
                                let mut insert_action: Option<ToolMode> = None;
                                let mut insert_shape_pick: Option<ShapeKind> = None;
                                icon_menu_button(
                                    ui,
                                    IconKind::Insert,
                                    "Insert",
                                    insert_color,
                                    insert_color,
                                    |ui| {
                                        ui.set_min_width(178.0);
                                        if icon_button(
                                            ui,
                                            true,
                                            IconKind::AddText,
                                            "Insert Text",
                                        )
                                        .on_hover_text("Click on the PDF page to insert formatted text")
                                        .clicked()
                                        {
                                            insert_action = Some(ToolMode::AddText);
                                            ui.close();
                                        }
                                        if icon_button(
                                            ui,
                                            true,
                                            IconKind::InsertImage,
                                            "Insert Image...",
                                        )
                                        .on_hover_text("Insert a PNG or JPG image onto the page")
                                        .clicked()
                                        {
                                            insert_action = Some(ToolMode::InsertImage);
                                            ui.close();
                                        }
                                        ui.separator();
                                        let shape_col = ui.visuals().text_color();
                                        let shape_menu = ui.menu_button("     Insert Shape", |ui| {
                                            ui.set_min_width(256.0);
                                            if let Some(kind) = render_shape_gallery_grid(
                                                ui,
                                                "insert_menu_shape",
                                                self.active_shape_kind,
                                                dark,
                                            ) {
                                                insert_shape_pick = Some(kind);
                                                ui.close();
                                            }
                                        });
                                        crate::icons::paint_icon(
                                            ui.painter(),
                                            egui::Rect::from_center_size(
                                                egui::pos2(
                                                    shape_menu.response.rect.left() + 12.0,
                                                    shape_menu.response.rect.center().y,
                                                ),
                                                egui::vec2(14.0, 14.0),
                                            ),
                                            IconKind::AddShape,
                                            shape_col,
                                            dark,
                                        );
                                    },
                                );
                                if let Some(kind) = insert_shape_pick {
                                    self.active_shape_kind = kind;
                                    activate_tool(self, ToolMode::AddShape);
                                } else if let Some(mode) = insert_action {
                                    activate_tool(self, mode);
                                }

                                if icon_selectable_button(
                                    ui,
                                    self.tool == ToolMode::EditText,
                                    true,
                                    IconKind::EditText,
                                    ToolMode::EditText.label(),
                                )
                                .on_hover_text(
                                    "Edit PDF text — automatically runs offline OCR on scanned PDFs so text can be selected & copied",
                                )
                                .clicked()
                                {
                                    activate_tool(self, ToolMode::EditText);
                                    if has_doc {
                                        self.trigger_edit_text_with_ocr(&ctx);
                                    }
                                }

                                for (mode, icon) in [
                                    (ToolMode::Highlight, IconKind::Highlight),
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
                                        activate_tool(self, mode);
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

                                let has_encrypted_doc =
                                    self.doc.as_ref().is_some_and(PdfDoc::was_encrypted);
                                if has_encrypted_doc {
                                    let unlock_col = if dark {
                                        egui::Color32::from_rgb(245, 195, 78)
                                    } else {
                                        egui::Color32::from_rgb(176, 108, 0)
                                    };
                                    let uresp = ui
                                        .add(egui::Button::new(
                                            egui::RichText::new("     Unlock PDF").color(unlock_col),
                                        ))
                                        .on_hover_text(
                                            "Permanently remove password protection and save an unlocked copy",
                                        );
                                    crate::icons::paint_icon(
                                        ui.painter(),
                                        egui::Rect::from_center_size(
                                            egui::pos2(uresp.rect.left() + 12.0, uresp.rect.center().y),
                                            egui::vec2(14.0, 14.0),
                                        ),
                                        IconKind::Unlock,
                                        unlock_col,
                                        dark,
                                    );
                                    if uresp.clicked() {
                                        self.show_unlock_confirm = true;
                                    }
                                }

                                if icon_button(ui, has_doc, IconKind::Compress, "Compress")
                                    .on_hover_text(
                                        "Compress PDF locally (DPI, quality, desaturate, remove shadows & noise)",
                                    )
                                    .clicked()
                                {
                                    self.open_compress_modal();
                                }

                                if icon_button(ui, has_doc, IconKind::Info, "Info").clicked() {
                                    self.show_metadata = !self.show_metadata;
                                }

                                // Strictly placed between the Info icon and the Question Mark (?) icon.
                                if icon_selectable_button(
                                    ui,
                                    self.search_bar.open,
                                    has_doc,
                                    IconKind::Search,
                                    "Search",
                                )
                                .on_hover_text(
                                    "Search PDF text (Ctrl+F) — uses offline OCR automatically on scanned PDFs",
                                )
                                .clicked()
                                {
                                    self.trigger_search(&ctx);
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
        let selected_shape_info = self
            .selected_shape_id
            .and_then(|id| self.doc.as_ref().and_then(|d| d.shape_annotation(id)).cloned());

        let context_frame = egui::Frame::new()
            .fill(palette.context_bg)
            .inner_margin(egui::Margin::symmetric(8, 4))
            .stroke(egui::Stroke::new(1.0, palette.context_border));

        let context_bar_h = if matches!(self.tool, ToolMode::AddText | ToolMode::EditText) {
            44.0
        } else {
            40.0
        };

        egui::Panel::top("lipi_context_bar")
            .exact_size(context_bar_h)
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

                            if let Some(mut shape) = selected_shape_info
                                && self.tool == ToolMode::Select
                            {
                                let shape_id = shape.id;
                                let mut style_changed = false;
                                let mut rect_changed = false;
                                let mut rot_changed = false;

                                if let Some(new_kind) = render_shape_gallery_button(
                                    ui,
                                    "selected_shape_gallery",
                                    shape.kind,
                                    self.is_dark_mode,
                                ) {
                                    shape.kind = new_kind;
                                    self.active_shape_kind = new_kind;
                                    style_changed = true;
                                }

                                ui.separator();
                                ui.label("Stroke:");
                                let mut s_col = egui::Color32::from_rgb(
                                    shape.stroke_color[0],
                                    shape.stroke_color[1],
                                    shape.stroke_color[2],
                                );
                                if ui.color_edit_button_srgba(&mut s_col).changed() {
                                    shape.stroke_color = [s_col.r(), s_col.g(), s_col.b()];
                                    self.default_shape_stroke_color = shape.stroke_color;
                                    style_changed = true;
                                }
                                if ui
                                    .add(
                                        egui::DragValue::new(&mut shape.stroke_width)
                                            .range(0.5..=24.0)
                                            .speed(0.25)
                                            .max_decimals(1)
                                            .suffix(" pt"),
                                    )
                                    .on_hover_text("Outline thickness")
                                    .changed()
                                {
                                    self.default_shape_stroke_width = shape.stroke_width;
                                    style_changed = true;
                                }

                                if !shape.kind.is_open() {
                                    let mut has_fill = shape.fill_color.is_some();
                                    if ui.checkbox(&mut has_fill, "Fill").changed() {
                                        shape.fill_color = if has_fill {
                                            Some(self.default_shape_fill_color)
                                        } else {
                                            None
                                        };
                                        self.default_shape_fill_enabled = has_fill;
                                        style_changed = true;
                                    }
                                    if let Some(fill_rgb) = shape.fill_color.as_mut() {
                                        let mut f_col = egui::Color32::from_rgb(
                                            fill_rgb[0],
                                            fill_rgb[1],
                                            fill_rgb[2],
                                        );
                                        if ui.color_edit_button_srgba(&mut f_col).changed() {
                                            *fill_rgb = [f_col.r(), f_col.g(), f_col.b()];
                                            self.default_shape_fill_color = *fill_rgb;
                                            style_changed = true;
                                        }
                                    }
                                }

                                ui.separator();
                                ui.label("W");
                                rect_changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut shape.rect[2])
                                            .range(MIN_IMAGE_PT..=5000.0)
                                            .speed(1.0)
                                            .suffix(" pt"),
                                    )
                                    .changed();
                                ui.label("H");
                                rect_changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut shape.rect[3])
                                            .range(MIN_IMAGE_PT..=5000.0)
                                            .speed(1.0)
                                            .suffix(" pt"),
                                    )
                                    .changed();

                                ui.label("Rot:");
                                rot_changed |= ui
                                    .add(
                                        egui::DragValue::new(&mut shape.rotation_deg)
                                            .speed(0.5)
                                            .max_decimals(1)
                                            .suffix("°"),
                                    )
                                    .changed();
                                if ui.small_button("⟲ 90°").clicked() {
                                    shape.rotation_deg -= 90.0;
                                    rot_changed = true;
                                }
                                if ui.small_button("⟳ 90°").clicked() {
                                    shape.rotation_deg += 90.0;
                                    rot_changed = true;
                                }
                                let norm_rot = shape.rotation_deg.rem_euclid(360.0);
                                if norm_rot > 0.05
                                    && (360.0 - norm_rot) > 0.05
                                    && ui.small_button("0°").clicked()
                                {
                                    shape.rotation_deg = 0.0;
                                    rot_changed = true;
                                }

                                ui.separator();
                                let mut op_pct = shape.opacity * 100.0;
                                if ui
                                    .add(
                                        egui::Slider::new(&mut op_pct, 0.0..=100.0)
                                            .suffix("%")
                                            .fixed_decimals(0),
                                    )
                                    .on_hover_text("Shape opacity")
                                    .changed()
                                {
                                    shape.opacity = (op_pct / 100.0).clamp(0.0, 1.0);
                                    self.default_shape_opacity = shape.opacity;
                                    style_changed = true;
                                }

                                ui.separator();
                                if ui.button("Copy to All Pages").clicked() {
                                    self.apply_selected_shape_to_all_pages();
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("Delete Shape")
                                                .color(egui::Color32::WHITE),
                                        )
                                        .fill(egui::Color32::from_rgb(165, 42, 42)),
                                    )
                                    .clicked()
                                {
                                    self.delete_selected_shape();
                                }

                                if let Some(doc) = self.doc.as_mut() {
                                    if rect_changed {
                                        doc.set_shape_rect(shape_id, shape.rect);
                                    }
                                    if rot_changed {
                                        doc.set_shape_rotation(shape_id, shape.rotation_deg);
                                    }
                                    if style_changed {
                                        doc.update_shape_style(
                                            shape_id,
                                            shape.kind,
                                            shape.stroke_color,
                                            shape.stroke_width,
                                            shape.fill_color,
                                            shape.opacity,
                                        );
                                    }
                                }
                                return;
                            }

                            match self.tool {
                                ToolMode::Select => {
                                    ui.weak(
                                        "Click an image to move/resize/rotate/blend, or click added/edited text to edit it · Ctrl+Wheel zooms · [ / ] resizes brushes.",
                                    );
                                }
                                ToolMode::EditText => {
                                    if self.active_text_edit.is_some() {
                                        let mut font_change_req: Option<(String, bool, bool)> =
                                            None;
                                        let mut do_refresh_fonts = false;
                                        let mut open_color_modal: Option<(
                                            TextColorPickTarget,
                                            [u8; 3],
                                        )> = None;
                                        let mut start_color_pick: Option<TextColorPickTarget> =
                                            None;
                                        let mut delete = false;
                                        let mut apply = false;
                                        let mut revert = false;
                                        let mut cancel = false;
                                        let families = self.font_family_cache.clone();
                                        let is_dark = self.is_dark_mode;

                                        let (font_label, can_revert) = match self
                                            .active_text_edit
                                            .as_ref()
                                            .map(|e| &e.target)
                                        {
                                            Some(TextEditTarget::ExistingPdfRun {
                                                font_display_name,
                                                font_source,
                                                existing_edit_id,
                                                ..
                                            }) => (
                                                format!(
                                                    "{font_display_name} ({})",
                                                    font_source.badge()
                                                ),
                                                existing_edit_id.is_some(),
                                            ),
                                            _ => ("Added Text".to_string(), false),
                                        };

                                        if let Some(edit) = self.active_text_edit.as_mut() {
                                            let res = render_text_format_toolbar(
                                                ui,
                                                "edit_fmt",
                                                &mut edit.style,
                                                &mut edit.draft_text,
                                                &families,
                                                &mut self.text_font_search,
                                                is_dark,
                                            );
                                            font_change_req = res.font_variant_change;
                                            do_refresh_fonts = res.refresh_fonts;
                                            open_color_modal = res.open_color_modal;
                                            start_color_pick = res.start_color_pick;
                                            ui.separator();
                                            ui.label("Rot:");
                                            if ui
                                                .add(
                                                    egui::DragValue::new(&mut edit.rotation_deg)
                                                        .speed(0.5)
                                                        .max_decimals(1)
                                                        .suffix("°"),
                                                )
                                                .on_hover_text(
                                                    "Rotate text box in degrees (or drag outside any corner; hold Shift to snap 15°)",
                                                )
                                                .changed()
                                            {
                                                edit.rotation_deg =
                                                    edit.rotation_deg.rem_euclid(360.0);
                                            }
                                            if edit.rotation_deg.abs() > 0.05
                                                && ui
                                                    .small_button("0°")
                                                    .on_hover_text("Reset text rotation to 0°")
                                                    .clicked()
                                            {
                                                edit.rotation_deg = 0.0;
                                            }
                                            ui.separator();
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("Delete")
                                                            .color(egui::Color32::WHITE),
                                                    )
                                                    .fill(egui::Color32::from_rgb(165, 42, 42)),
                                                )
                                                .on_hover_text("Delete the selected text")
                                                .clicked()
                                            {
                                                delete = true;
                                            }
                                            ui.weak(font_label).on_hover_text(
                                                "Resolved font source · Ctrl+Enter applies · Esc cancels",
                                            );
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("Apply")
                                                            .color(egui::Color32::WHITE),
                                                    )
                                                    .fill(egui::Color32::from_rgb(34, 118, 210)),
                                                )
                                                .clicked()
                                            {
                                                apply = true;
                                            }
                                            if can_revert && ui.button("Revert").clicked() {
                                                revert = true;
                                            }
                                            if ui.button("Cancel").clicked() {
                                                cancel = true;
                                            }
                                        }

                                        if do_refresh_fonts {
                                            self.refresh_font_index();
                                        }
                                        if let Some((fam, bold, italic)) = font_change_req {
                                            self.apply_font_variant_to_active_edit(
                                                &ctx, &fam, bold, italic,
                                            );
                                        }
                                        if let Some((target, initial)) = open_color_modal {
                                            self.open_text_color_modal(target, Some(initial));
                                        }
                                        if let Some(target) = start_color_pick {
                                            self.start_text_color_pick(target);
                                        }
                                        if delete {
                                            self.delete_active_text_edit();
                                        } else if apply {
                                            self.commit_active_text_edit();
                                        } else if revert {
                                            self.revert_active_text_edit();
                                        } else if cancel {
                                            self.cancel_active_text_edit();
                                        }
                                    } else {
                                        let status_kind = self
                                            .page_text_cache
                                            .as_ref()
                                            .map(|(_, _, k)| k);
                                        match status_kind {
                                            Some(PageTextKind::ImageBased) => {
                                                let col = if self.is_dark_mode {
                                                    egui::Color32::from_rgb(255, 190, 95)
                                                } else {
                                                    egui::Color32::from_rgb(175, 85, 0)
                                                };
                                                ui.colored_label(
                                                    col,
                                                    "⚠ This PDF page is image-based (no editable text found).",
                                                );
                                            }
                                            Some(PageTextKind::InvisibleOcrOnly(_)) => {
                                                ui.weak(
                                                    "Scanned PDF with invisible OCR text only — no visible editable text found.",
                                                );
                                            }
                                            Some(PageTextKind::Empty) => {
                                                ui.weak("No text found on this page.");
                                            }
                                            _ => {
                                                ui.weak(
                                                    "Click any text on the page to edit it with Word/Docs formatting (checks Windows Fonts automatically).",
                                                );
                                            }
                                        }
                                        ui.separator();
                                        if ui
                                            .small_button("Refresh Fonts")
                                            .on_hover_text(
                                                "Rescan Windows Fonts and Lipi local font cache",
                                            )
                                            .clicked()
                                        {
                                            self.refresh_font_index();
                                        }
                                    }
                                }
                                ToolMode::AddText => {
                                    let families = self.font_family_cache.clone();
                                    let is_dark = self.is_dark_mode;
                                    let editing_note = matches!(
                                        self.active_text_edit.as_ref().map(|e| &e.target),
                                        Some(TextEditTarget::AddedTextNote { .. })
                                    );
                                    if editing_note {
                                        let mut font_change_req: Option<(String, bool, bool)> =
                                            None;
                                        let mut do_refresh_fonts = false;
                                        let mut open_color_modal: Option<(
                                            TextColorPickTarget,
                                            [u8; 3],
                                        )> = None;
                                        let mut start_color_pick: Option<TextColorPickTarget> =
                                            None;
                                        let mut delete = false;
                                        let mut apply = false;
                                        let mut cancel = false;
                                        if let Some(edit) = self.active_text_edit.as_mut() {
                                            let res = render_text_format_toolbar(
                                                ui,
                                                "add_note_fmt",
                                                &mut edit.style,
                                                &mut edit.draft_text,
                                                &families,
                                                &mut self.text_font_search,
                                                is_dark,
                                            );
                                            font_change_req = res.font_variant_change;
                                            do_refresh_fonts = res.refresh_fonts;
                                            open_color_modal = res.open_color_modal;
                                            start_color_pick = res.start_color_pick;
                                            ui.separator();
                                            ui.label("Rot:");
                                            if ui
                                                .add(
                                                    egui::DragValue::new(&mut edit.rotation_deg)
                                                        .speed(0.5)
                                                        .max_decimals(1)
                                                        .suffix("°"),
                                                )
                                                .on_hover_text(
                                                    "Rotate text box in degrees (or drag outside any corner; hold Shift to snap 15°)",
                                                )
                                                .changed()
                                            {
                                                edit.rotation_deg =
                                                    edit.rotation_deg.rem_euclid(360.0);
                                            }
                                            if edit.rotation_deg.abs() > 0.05
                                                && ui
                                                    .small_button("0°")
                                                    .on_hover_text("Reset text rotation to 0°")
                                                    .clicked()
                                            {
                                                edit.rotation_deg = 0.0;
                                            }
                                            ui.separator();
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("Delete")
                                                            .color(egui::Color32::WHITE),
                                                    )
                                                    .fill(egui::Color32::from_rgb(165, 42, 42)),
                                                )
                                                .on_hover_text("Delete this text box")
                                                .clicked()
                                            {
                                                delete = true;
                                            }
                                            ui.weak("Added Text").on_hover_text(
                                                "Ctrl+Enter applies · Esc cancels",
                                            );
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("Apply")
                                                            .color(egui::Color32::WHITE),
                                                    )
                                                    .fill(egui::Color32::from_rgb(34, 118, 210)),
                                                )
                                                .clicked()
                                            {
                                                apply = true;
                                            }
                                            if ui.button("Cancel").clicked() {
                                                cancel = true;
                                            }
                                        }
                                        if do_refresh_fonts {
                                            self.refresh_font_index();
                                        }
                                        if let Some((fam, bold, italic)) = font_change_req {
                                            self.apply_font_variant_to_active_edit(
                                                &ctx, &fam, bold, italic,
                                            );
                                        }
                                        if let Some((target, initial)) = open_color_modal {
                                            self.open_text_color_modal(target, Some(initial));
                                        }
                                        if let Some(target) = start_color_pick {
                                            self.start_text_color_pick(target);
                                        }
                                        if delete {
                                            self.delete_active_text_edit();
                                        } else if apply {
                                            self.commit_active_text_edit();
                                        } else if cancel {
                                            self.cancel_active_text_edit();
                                        }
                                    } else {
                                        let res = render_text_format_toolbar(
                                            ui,
                                            "add_fmt",
                                            &mut self.text_style,
                                            &mut self.text_draft,
                                            &families,
                                            &mut self.text_font_search,
                                            is_dark,
                                        );
                                        if res.refresh_fonts {
                                            self.refresh_font_index();
                                        }
                                        if let Some((fam, bold, italic)) = res.font_variant_change {
                                            let _ = self.resolve_style_font(&ctx, &fam, bold, italic);
                                        }
                                        if let Some((target, initial)) = res.open_color_modal {
                                            self.open_text_color_modal(target, Some(initial));
                                        }
                                        if let Some(target) = res.start_color_pick {
                                            self.start_text_color_pick(target);
                                        }
                                        ui.separator();
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.text_draft)
                                                .desired_width(145.0)
                                                .hint_text("Type or click page"),
                                        );
                                    }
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
                                ToolMode::AddShape => {
                                    if let Some(new_kind) = render_shape_gallery_button(
                                        ui,
                                        "add_shape_gallery",
                                        self.active_shape_kind,
                                        self.is_dark_mode,
                                    ) {
                                        self.active_shape_kind = new_kind;
                                    }

                                    ui.separator();
                                    ui.label("Stroke:");
                                    let mut s_col = egui::Color32::from_rgb(
                                        self.default_shape_stroke_color[0],
                                        self.default_shape_stroke_color[1],
                                        self.default_shape_stroke_color[2],
                                    );
                                    if ui.color_edit_button_srgba(&mut s_col).changed() {
                                        self.default_shape_stroke_color =
                                            [s_col.r(), s_col.g(), s_col.b()];
                                    }
                                    ui.add(
                                        egui::DragValue::new(&mut self.default_shape_stroke_width)
                                            .range(0.5..=24.0)
                                            .speed(0.25)
                                            .max_decimals(1)
                                            .suffix(" pt"),
                                    )
                                    .on_hover_text("Outline thickness");

                                    if !self.active_shape_kind.is_open() {
                                        ui.checkbox(&mut self.default_shape_fill_enabled, "Fill");
                                        if self.default_shape_fill_enabled {
                                            let mut f_col = egui::Color32::from_rgb(
                                                self.default_shape_fill_color[0],
                                                self.default_shape_fill_color[1],
                                                self.default_shape_fill_color[2],
                                            );
                                            if ui.color_edit_button_srgba(&mut f_col).changed() {
                                                self.default_shape_fill_color =
                                                    [f_col.r(), f_col.g(), f_col.b()];
                                            }
                                        }
                                    }

                                    ui.separator();
                                    ui.label("Opacity:");
                                    let mut op_pct = self.default_shape_opacity * 100.0;
                                    if ui
                                        .add(
                                            egui::Slider::new(&mut op_pct, 0.0..=100.0)
                                                .suffix("%")
                                                .fixed_decimals(0),
                                        )
                                        .changed()
                                    {
                                        self.default_shape_opacity =
                                            (op_pct / 100.0).clamp(0.0, 1.0);
                                    }
                                    ui.weak("Drag on the page to draw (Shift locks proportion).");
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
                                        self.clone_offset = None;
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
            Select { idx: usize, shift: bool, ctrl: bool },
            InsertBlank,
            Duplicate,
            Delete,
            MoveUp,
            MoveDown,
            Reorder(usize, usize),
            RotateCcw,
            RotateCw,
            RotateAllCw,
            RotateSelectedCw,
        }
        let mut action: Option<PageAction> = None;
        let has_selection = self.selected_pages.iter().any(|&i| i < page_count);
        let sel_count = self
            .selected_pages
            .iter()
            .filter(|&&i| i < page_count)
            .count();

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
                ui.horizontal(|ui| {
                    ui.strong(format!("Pages ({page_count})"));
                    if sel_count > 1 {
                        ui.weak(format!("· {sel_count} sel"));
                    }
                });
                ui.add_space(4.0);

                // Top row: page movement & rotation controls (+ Rotate Selected right next to All ⟳).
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
                    if ui
                        .add_enabled(has_selection, egui::Button::new("Rotate").small())
                        .on_hover_text(
                            "Rotate selected page(s) 90° clockwise (Shift+Click to select multiple)",
                        )
                        .clicked()
                    {
                        action = Some(PageAction::RotateSelectedCw);
                    }
                });

                ui.separator();

                let mut rendered_this_frame = 0usize;
                let mut need_more_thumbs = false;
                let footer_reserve_h = 94.0;
                let scroll_h = (ui.available_height() - footer_reserve_h).max(72.0);
                let mut card_rects: Vec<(usize, egui::Rect)> = Vec::with_capacity(page_count);
                let mut drag_started_idx: Option<usize> = None;
                let mut drag_stopped = false;
                let drag_ptr_pos = ctx.input(|i| {
                    if i.pointer.primary_down() {
                        i.pointer.interact_pos().or_else(|| i.pointer.hover_pos())
                    } else {
                        i.pointer.hover_pos()
                    }
                });

                egui::ScrollArea::vertical()
                    .id_salt("lipi_pages_scroll")
                    .max_height(scroll_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let card_w = (ui.available_width() - 8.0).max(100.0);
                        for idx in 0..page_count {
                            let is_current = idx == cur;
                            let is_selected = self.selected_pages.contains(&idx);
                            let is_dragged = self.dragging_page_index == Some(idx);
                            let ann_count = self
                                .doc
                                .as_ref()
                                .map_or(0, |d| d.page_annotation_count(idx));
                            let rot = self.doc.as_ref().map_or(0, |d| d.page_rotation(idx));

                            let border_color = if is_dragged {
                                egui::Color32::from_rgb(34, 118, 210)
                            } else if is_selected || is_current {
                                palette.accent
                            } else if self.is_dark_mode {
                                egui::Color32::from_gray(70)
                            } else {
                                egui::Color32::from_gray(195)
                            };
                            let bg_color = if is_dragged {
                                if self.is_dark_mode {
                                    egui::Color32::from_rgb(48, 66, 92)
                                } else {
                                    egui::Color32::from_rgb(206, 228, 255)
                                }
                            } else if is_selected || is_current {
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
                                    if is_current || is_selected || is_dragged {
                                        2.0
                                    } else {
                                        1.0
                                    },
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

                            let card_rect = frame_resp.response.rect;
                            card_rects.push((idx, card_rect));
                            let resp = ui.interact(
                                card_rect,
                                ui.make_persistent_id(("lipi_page_drag", idx)),
                                egui::Sense::click_and_drag(),
                            );
                            if resp.hovered() && self.dragging_page_index.is_none() {
                                ctx.set_cursor_icon(egui::CursorIcon::Grab);
                            }
                            if resp.drag_started() {
                                drag_started_idx = Some(idx);
                            }
                            if resp.drag_stopped() {
                                drag_stopped = true;
                            }
                            if resp.clicked() {
                                let (shift, ctrl) = ctx
                                    .input(|i| (i.modifiers.shift, i.modifiers.command));
                                action = Some(PageAction::Select { idx, shift, ctrl });
                            }
                            ui.add_space(6.0);
                        }
                    });

                if let Some(start_idx) = drag_started_idx {
                    self.dragging_page_index = Some(start_idx);
                }

                // Visual drop-indicator line + live reorder on release when dragging up/down.
                if let Some(from_idx) = self.dragging_page_index {
                    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                    let mut insert_slot = from_idx;
                    let mut indicator_y: Option<f32> = None;
                    let mut x_span = (ui.max_rect().left() + 8.0, ui.max_rect().right() - 8.0);
                    if let (Some(ptr), Some(first), Some(last)) =
                        (drag_ptr_pos, card_rects.first(), card_rects.last())
                    {
                        x_span = (first.1.left(), first.1.right());
                        insert_slot = card_rects.len();
                        indicator_y = Some(last.1.bottom() + 3.0);
                        for (c_idx, rect) in &card_rects {
                            if ptr.y < rect.center().y {
                                insert_slot = *c_idx;
                                indicator_y = Some(rect.top() - 3.0);
                                break;
                            }
                        }
                        let _ = first;
                    }
                    if let Some(iy) = indicator_y {
                        let p = ui.painter();
                        let line_col = egui::Color32::from_rgb(34, 118, 210);
                        p.line_segment(
                            [egui::pos2(x_span.0, iy), egui::pos2(x_span.1, iy)],
                            egui::Stroke::new(3.0, line_col),
                        );
                        p.circle_filled(egui::pos2(x_span.0, iy), 3.5, line_col);
                        p.circle_filled(egui::pos2(x_span.1, iy), 3.5, line_col);
                    }
                    if drag_stopped || !ctx.input(|i| i.pointer.primary_down()) {
                        let to_idx = if insert_slot > from_idx {
                            insert_slot.saturating_sub(1)
                        } else {
                            insert_slot
                        }
                        .min(page_count.saturating_sub(1));
                        self.dragging_page_index = None;
                        if to_idx != from_idx {
                            action = Some(PageAction::Reorder(from_idx, to_idx));
                        }
                    }
                }

                // Bottom footer bar: blue + icon button, Duplicate, Delete Page & reorder hint.
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    let add_icon_btn = egui::Button::new(
                        egui::RichText::new("+")
                            .strong()
                            .size(15.0)
                            .color(egui::Color32::WHITE),
                    )
                    .fill(egui::Color32::from_rgb(34, 118, 210))
                    .min_size(egui::vec2(26.0, 26.0));
                    if ui
                        .add(add_icon_btn)
                        .on_hover_text("Add New Page")
                        .clicked()
                    {
                        action = Some(PageAction::InsertBlank);
                    }
                    if ui
                        .add(
                            egui::Button::new("Duplicate")
                                .min_size(egui::vec2(ui.available_width().max(72.0), 26.0)),
                        )
                        .on_hover_text("Duplicate the current page")
                        .clicked()
                    {
                        action = Some(PageAction::Duplicate);
                    }
                });
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    let del_label = if sel_count > 1 {
                        format!("Delete Pages ({sel_count})")
                    } else {
                        "Delete Page".to_string()
                    };
                    let del_btn = egui::Button::new(
                        egui::RichText::new(del_label).color(if page_count > 1 {
                            egui::Color32::WHITE
                        } else {
                            ui.visuals().weak_text_color()
                        }),
                    )
                    .fill(if page_count > 1 {
                        egui::Color32::from_rgb(185, 52, 52)
                    } else {
                        ui.visuals().widgets.inactive.bg_fill
                    })
                    .min_size(egui::vec2(ui.available_width().max(80.0), 22.0));
                    if ui
                        .add_enabled(page_count > 1, del_btn)
                        .on_hover_text("Delete selected page(s)")
                        .clicked()
                    {
                        action = Some(PageAction::Delete);
                    }
                });
                ui.weak("Drag pages ↑↓ to reorder");

                if need_more_thumbs {
                    ctx.request_repaint();
                }
            });

        if let Some(act) = action {
            match act {
                PageAction::Select { idx, shift, ctrl } => {
                    if shift {
                        let anchor = self.selection_anchor_page.unwrap_or(self.current_page);
                        let (lo, hi) = if anchor <= idx {
                            (anchor, idx)
                        } else {
                            (idx, anchor)
                        };
                        self.selected_pages = (lo..=hi).collect();
                        self.go_to_page(idx);
                    } else if ctrl {
                        if self.selected_pages.contains(&idx) {
                            self.selected_pages.remove(&idx);
                        } else {
                            self.selected_pages.insert(idx);
                            self.selection_anchor_page = Some(idx);
                            self.go_to_page(idx);
                        }
                    } else {
                        self.selected_pages = BTreeSet::from([idx]);
                        self.selection_anchor_page = Some(idx);
                        self.go_to_page(idx);
                    }
                }
                PageAction::InsertBlank => self.insert_blank_page_after_current(),
                PageAction::Duplicate => self.duplicate_current_page(),
                PageAction::Delete => self.delete_selected_pages(),
                PageAction::MoveUp => self.move_current_page(-1),
                PageAction::MoveDown => self.move_current_page(1),
                PageAction::Reorder(from, to) => self.reorder_page(from, to),
                PageAction::RotateCcw => self.rotate_current_page(-90),
                PageAction::RotateCw => self.rotate_current_page(90),
                PageAction::RotateAllCw => self.rotate_all_pages(90),
                PageAction::RotateSelectedCw => self.rotate_selected_pages(90),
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
                        ui.add_space(12.0);
                        let row_w = 148.0 + 12.0 + 116.0;
                        ui.allocate_ui_with_layout(
                            egui::vec2(row_w, 34.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;
                                let create_btn = egui::Button::new(
                                    egui::RichText::new("+ Create New PDF")
                                        .color(egui::Color32::WHITE)
                                        .strong(),
                                )
                                .fill(egui::Color32::from_rgb(34, 118, 210))
                                .min_size(egui::vec2(148.0, 32.0));
                                if ui.add(create_btn).clicked() {
                                    self.create_new_pdf();
                                }
                                if ui
                                    .add(
                                        egui::Button::new("Open PDF...")
                                            .min_size(egui::vec2(116.0, 32.0)),
                                    )
                                    .clicked()
                                {
                                    self.open_pdf_dialog();
                                }
                            },
                        );
                        ui.add_space(10.0);
                        ui.label(
                            "Create a new blank PDF (Ctrl+N), open an existing file (Ctrl+O), or drag and drop PDF files here.",
                        );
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

                    // Draw search match highlight rectangles (yellow for all hits, orange for active hit).
                    if self.search_bar.open && !self.search_bar.matches.is_empty() {
                        let cur_page = self.current_page;
                        let active_idx = self.search_bar.current_match;
                        let zoom = self.zoom;
                        let mut scroll_target: Option<egui::Rect> = None;

                        for (idx, m) in self.search_bar.matches.iter().enumerate() {
                            if m.page_index != cur_page {
                                continue;
                            }
                            let is_active = active_idx == Some(idx);
                            let (fill, stroke) = if is_active {
                                (
                                    egui::Color32::from_rgba_unmultiplied(255, 148, 0, 125),
                                    egui::Stroke::new(
                                        1.6,
                                        egui::Color32::from_rgba_unmultiplied(220, 96, 0, 220),
                                    ),
                                )
                            } else {
                                (
                                    egui::Color32::from_rgba_unmultiplied(255, 228, 45, 92),
                                    egui::Stroke::new(
                                        0.9,
                                        egui::Color32::from_rgba_unmultiplied(208, 162, 0, 145),
                                    ),
                                )
                            };
                            for &[rx, ry, rw, rh] in &m.rects {
                                let sr = egui::Rect::from_min_size(
                                    page_origin + egui::vec2(rx * zoom, ry * zoom),
                                    egui::vec2(rw * zoom, rh * zoom),
                                )
                                .expand(1.5);
                                painter.rect_filled(sr, egui::CornerRadius::same(2), fill);
                                painter.rect_stroke(
                                    sr,
                                    egui::CornerRadius::same(2),
                                    stroke,
                                    egui::StrokeKind::Outside,
                                );
                                if is_active {
                                    scroll_target = Some(match scroll_target {
                                        Some(prev) => prev.union(sr),
                                        None => sr,
                                    });
                                }
                            }
                        }
                        if self.pending_scroll_to_match
                            && let Some(target) = scroll_target
                        {
                            ui.scroll_to_rect(target.expand(64.0), Some(egui::Align::Center));
                            self.pending_scroll_to_match = false;
                        }
                    }

                    // Draw character-level text selection highlights + floating Copy pill button.
                    if let Some(sel) = self.ocr_selection
                        && sel.page_index == self.current_page
                        && let Some(txt_page) = self.search_cache.pages.get(&self.current_page)
                    {
                        let rects = text_selection_rects(txt_page, sel.anchor, sel.end);
                        let from_ocr = txt_page.from_ocr;
                        let sel_fill = egui::Color32::from_rgba_unmultiplied(52, 132, 232, 90);
                        let mut union_sr: Option<egui::Rect> = None;
                        for [rx, ry, rw, rh] in rects {
                            let sr = egui::Rect::from_min_size(
                                page_origin + egui::vec2(rx * self.zoom, ry * self.zoom),
                                egui::vec2(rw * self.zoom, rh * self.zoom),
                            )
                            .expand(1.0);
                            painter.rect_filled(sr, egui::CornerRadius::same(2), sel_fill);
                            union_sr = Some(match union_sr {
                                Some(u) => u.union(sr),
                                None => sr,
                            });
                        }
                        if !sel.dragging
                            && sel.anchor != sel.end
                            && let Some(bounds) = union_sr
                        {
                            let pill_pos = egui::pos2(
                                bounds.left(),
                                (bounds.top() - 26.0).max(page_origin.y + 4.0),
                            );
                            let pill_rect = egui::Rect::from_min_size(pill_pos, egui::vec2(54.0, 22.0));
                            let pill_resp = ui.interact(
                                pill_rect,
                                ui.scope_id().with("ocr_sel_copy_pill"),
                                egui::Sense::click(),
                            );
                            let bg = if pill_resp.hovered() {
                                egui::Color32::from_rgb(24, 102, 198)
                            } else {
                                egui::Color32::from_rgb(34, 118, 210)
                            };
                            painter.rect_filled(pill_rect, egui::CornerRadius::same(5), bg);
                            painter.text(
                                pill_rect.center(),
                                egui::Align2::CENTER_CENTER,
                                "Copy",
                                egui::FontId::proportional(11.5),
                                egui::Color32::WHITE,
                            );
                            let copy_clicked = pill_resp
                                .on_hover_text("Copy selected text (Ctrl+C)")
                                .clicked();
                            if from_ocr {
                                let ro_rect = egui::Rect::from_min_size(
                                    egui::pos2(pill_rect.right() + 4.0, pill_rect.top()),
                                    egui::vec2(88.0, 22.0),
                                );
                                painter.rect_filled(
                                    ro_rect,
                                    egui::CornerRadius::same(5),
                                    egui::Color32::from_rgba_unmultiplied(36, 44, 56, 215),
                                );
                                painter.text(
                                    ro_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "Read-only OCR",
                                    egui::FontId::proportional(10.5),
                                    egui::Color32::WHITE,
                                );
                            }
                            if copy_clicked {
                                self.copy_ocr_selection();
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
                    if let Some(sel_id) = self.selected_shape_id
                        && let Some(Annotation::Shape(sel_shape)) = page_anns
                            .iter()
                            .find(|a| matches!(a, Annotation::Shape(s) if s.id == sel_id))
                    {
                        let shift_held = ctx.input(|i| i.modifiers.shift);
                        self.paint_shape_selection_overlay(
                            &painter,
                            page_origin,
                            sel_shape,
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

                    self.show_inline_text_editor(
                        &ctx,
                        page_origin,
                        rendered.base_size,
                        &rendered.image,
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
                let editing_this = matches!(
                    &self.active_text_edit,
                    Some(ActiveTextEdit {
                        target: TextEditTarget::AddedTextNote { page_uid, x, y, .. },
                        ..
                    }) if *page_uid == t.page_uid && (*x - t.x).abs() < 0.5 && (*y - t.y).abs() < 0.5
                );
                if editing_this {
                    return;
                }
                let mut style = t.style.clone();
                style.font_size = t.font_size;
                style.color_rgb = t.color;
                let loaded = t
                    .font_path
                    .as_ref()
                    .and_then(|p| self.loaded_egui_fonts.get(&(p.clone(), t.font_face_index)));
                let (family, loaded_bold, loaded_italic) = match loaded {
                    Some(lf) => (
                        FontFamily::Name(Arc::from(lf.egui_family.as_str())),
                        lf.is_bold,
                        lf.is_italic,
                    ),
                    None => (FontFamily::Proportional, false, false),
                };
                paint_formatted_text_block(
                    painter,
                    page_origin + egui::vec2(t.x * zoom, t.y * zoom),
                    &t.text,
                    &style,
                    family,
                    loaded_bold,
                    loaded_italic,
                    t.box_width.unwrap_or(0.0),
                    t.box_width,
                    t.rotation_deg,
                    zoom,
                    1.0,
                );
            }
            Annotation::EditedText(e) => {
                let editing_this = matches!(
                    &self.active_text_edit,
                    Some(ActiveTextEdit {
                        target: TextEditTarget::ExistingPdfRun { original, .. },
                        ..
                    }) if original.id == e.original.id && original.page_uid == e.page_uid
                );
                if editing_this {
                    return;
                }
                let [bx, by, bw, _] = e.original.display_bbox;
                let pos = page_origin
                    + egui::vec2((bx + e.offset_pt[0]) * zoom, (by + e.offset_pt[1]) * zoom);
                let mut style = e.style.clone();
                style.font_size = e.font_size;
                style.color_rgb = e.color_rgb;
                let loaded = self
                    .loaded_egui_fonts
                    .get(&(e.font_path.clone(), e.font_face_index));
                let (family, loaded_bold, loaded_italic) = match loaded {
                    Some(lf) => (
                        FontFamily::Name(Arc::from(lf.egui_family.as_str())),
                        lf.is_bold,
                        lf.is_italic,
                    ),
                    None => (FontFamily::Proportional, false, false),
                };
                paint_formatted_text_block(
                    painter,
                    pos,
                    &e.new_text,
                    &style,
                    family,
                    loaded_bold,
                    loaded_italic,
                    e.box_width.unwrap_or(bw),
                    e.box_width,
                    e.rotation_deg,
                    zoom,
                    1.0,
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
            Annotation::Shape(s) => {
                paint_shape_on_canvas(painter, page_origin, zoom, s, 1.0);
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

    fn paint_shape_selection_overlay(
        &self,
        painter: &egui::Painter,
        page_origin: egui::Pos2,
        shape: &ShapeAnnotation,
        shift_held: bool,
    ) {
        let shape_rect = self.image_screen_rect(page_origin, shape.rect);
        let center = shape_rect.center();
        let size = shape_rect.size();
        let rot = shape.rotation_deg;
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

        let norm_rot = rot.rem_euclid(360.0);
        let is_rotating = matches!(
            self.shape_drag,
            Some(ImageDragState {
                action: ImageDragAction::Rotate { .. },
                ..
            })
        );
        let badge_text = if is_rotating && shift_held {
            format!("{norm_rot:.0}°  [Snap 15°]")
        } else if is_rotating {
            format!("{norm_rot:.1}°  [Shift: Snap 15°]")
        } else if norm_rot > 0.05 && (360.0 - norm_rot) > 0.05 {
            format!(
                "{} · {:.0} × {:.0} pt · {norm_rot:.1}°",
                shape.kind.label(),
                shape.rect[2],
                shape.rect[3]
            )
        } else {
            format!(
                "{} · {:.0} × {:.0} pt",
                shape.kind.label(),
                shape.rect[2],
                shape.rect[3]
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

        // Text / Highlight PDF color eyedropper (same loupe UX as Color Brush).
        if let Some(pick_target) = self.text_picking_color {
            let (ptr_pos, primary_pressed) = ctx.input(|i| {
                (
                    i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                    i.pointer.primary_pressed(),
                )
            });
            if (response.hovered() || pointer_in_canvas)
                && let Some(pos) = ptr_pos
            {
                ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                let pt = to_page_pt_clamped(pos);
                let sampled = sample_composite_pixel(page_image, base_size, page_anns, pt.x, pt.y);
                paint_color_loupe(painter, pos, sampled);
                if primary_pressed {
                    let [r, g, b, _] = sampled.to_srgba_unmultiplied();
                    self.apply_picked_text_color(pick_target, [r, g, b]);
                    self.text_picking_color = None;
                    let label = match pick_target {
                        TextColorPickTarget::Text => "text",
                        TextColorPickTarget::Highlight => "highlight",
                    };
                    self.set_status(format!("Picked {label} color #{r:02X}{g:02X}{b:02X}"), false);
                }
            }
            return;
        }

        // Click anywhere on the PDF canvas outside the active text box to commit (like Enter).
        if let Some(edit) = self.active_text_edit.as_ref() {
            let dragging_box =
                edit.resize_drag.is_some() || edit.move_drag.is_some() || edit.rotate_drag.is_some();
            let just_opened = edit.just_opened;
            let modal_open = self.text_color_modal.is_some()
                || self.print_modal.is_some()
                || self.missing_font_modal.is_some()
                || self.image_based_notice;
            let popup_open = egui::Popup::is_any_open(ctx);
            let click_pos = ctx.input(|i| {
                if i.pointer.primary_pressed() {
                    i.pointer.interact_pos()
                } else {
                    None
                }
            });
            if !just_opened
                && !dragging_box
                && !modal_open
                && !popup_open
                && pointer_in_canvas
                && let Some(pos) = click_pos
            {
                let inside_editor = if let Some((center, size, rot_deg)) = self.last_editor_rotated
                {
                    point_in_rotated_editor_or_controls(pos, center, size, rot_deg)
                } else {
                    self.last_editor_screen_rect.is_some_and(|r| {
                        let inflated = egui::Rect::from_min_max(
                            r.min - egui::vec2(14.0, 28.0),
                            r.max + egui::vec2(14.0, 14.0),
                        );
                        inflated.contains(pos)
                            || hit_corner_rotate_zone(pos, r.center(), r.size(), 0.0).is_some()
                    })
                };
                if !inside_editor {
                    let suppress = self.active_text_edit.as_ref().is_some_and(|e| {
                        should_suppress_click_after_commit(
                            self.tool == ToolMode::AddText,
                            &e.draft_text,
                        )
                    });
                    if suppress {
                        self.suppress_add_text_click = true;
                    }
                    self.commit_active_text_edit();
                    return;
                }
            }
        }

        match self.tool {
            ToolMode::Select => {
                self.handle_select_and_image_transform(
                    ctx,
                    painter,
                    pointer_in_canvas,
                    page_origin,
                    base_size,
                    page_anns,
                    to_page_pt_unclamped,
                );
            }
            ToolMode::EditText => {
                self.handle_edit_text_interaction(
                    ctx,
                    painter,
                    response,
                    page_origin,
                    page_anns,
                    to_page_pt_unclamped,
                );
            }
            ToolMode::AddText => {
                if self.suppress_add_text_click {
                    if response.clicked() {
                        self.suppress_add_text_click = false;
                        return;
                    }
                    if !ctx.input(|i| i.pointer.primary_down() || i.pointer.primary_released()) {
                        self.suppress_add_text_click = false;
                    }
                }
                let editing_note = matches!(
                    self.active_text_edit.as_ref().map(|e| &e.target),
                    Some(TextEditTarget::AddedTextNote { .. })
                );
                let hover_pt = if !editing_note {
                    response.hover_pos().map(&to_page_pt_unclamped)
                } else {
                    None
                };
                let clicked_pt = if !editing_note && response.clicked() {
                    response.interact_pointer_pos().map(&to_page_pt_unclamped)
                } else {
                    None
                };
                let live_hover_hit = hover_pt.and_then(|p| find_lipi_text_hit(page_anns, p));
                let saved_hover_run = if live_hover_hit.is_none() {
                    hover_pt.and_then(|p| self.saved_lipi_run_hit_at(p))
                } else {
                    None
                };
                let hovering_existing = live_hover_hit.is_some() || saved_hover_run.is_some();

                if let Some(hit) = &live_hover_hit {
                    ctx.set_cursor_icon(egui::CursorIcon::Text);
                    let screen_rect = self.image_screen_rect(page_origin, rect_to_array(hit.rect()));
                    let color = match hit {
                        LipiTextHit::AddedNote { .. } => egui::Color32::from_rgb(230, 145, 35),
                        LipiTextHit::EditedRun { .. } => egui::Color32::from_rgb(40, 165, 85),
                    };
                    paint_rotated_rect_outline(
                        painter,
                        screen_rect.expand(1.5),
                        hit.rotation_deg(),
                        egui::Stroke::new(1.2, color),
                    );
                } else if let Some(run) = &saved_hover_run {
                    ctx.set_cursor_icon(egui::CursorIcon::Text);
                    let screen_rect = self.image_screen_rect(page_origin, run.display_bbox);
                    let color = if run.font_res_name.starts_with(b"LipiEditF_") {
                        egui::Color32::from_rgb(40, 165, 85)
                    } else {
                        egui::Color32::from_rgb(230, 145, 35)
                    };
                    painter.rect_stroke(
                        screen_rect.expand(1.5),
                        egui::CornerRadius::same(2),
                        egui::Stroke::new(1.2, color),
                        egui::StrokeKind::Outside,
                    );
                }

                if let Some(cp) = clicked_pt {
                    if let Some(hit) = find_lipi_text_hit(page_anns, cp) {
                        self.open_lipi_text_hit(ctx, hit);
                        return;
                    }
                    if let Some(run) = self.saved_lipi_run_hit_at(cp) {
                        self.activate_edit_text_mode();
                        self.open_editor_for_run(ctx, run, None);
                        return;
                    }
                }

                if let Some(hover) = response.hover_pos()
                    && !editing_note
                    && !hovering_existing
                {
                    ctx.set_cursor_icon(egui::CursorIcon::Text);
                    if !self.text_draft.trim().is_empty() {
                        let resolved = self
                            .font_index
                            .as_ref()
                            .and_then(|idx| {
                                idx.find_family_variant(
                                    &self.text_style.font_family,
                                    self.text_style.bold,
                                    self.text_style.italic,
                                )
                            })
                            .and_then(|f| self.loaded_egui_fonts.get(&(f.path.clone(), f.face_index)));
                        let (fam, lb, li) = match resolved {
                            Some(lf) => (
                                FontFamily::Name(Arc::from(lf.egui_family.as_str())),
                                lf.is_bold,
                                lf.is_italic,
                            ),
                            None => (FontFamily::Proportional, false, false),
                        };
                        paint_formatted_text_block(
                            painter,
                            hover,
                            &self.text_draft,
                            &self.text_style,
                            fam,
                            lb,
                            li,
                            0.0,
                            None,
                            0.0,
                            self.zoom,
                            0.62,
                        );
                    }
                }
                if response.clicked()
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    let pt = to_page_pt_clamped(pos);
                    if self.active_text_edit.is_some() {
                        self.commit_active_text_edit();
                    }
                    let style = self.text_style.clone();
                    let resolved = self.resolve_style_font(
                        ctx,
                        &style.font_family,
                        style.bold,
                        style.italic,
                    );
                    let (font_path, font_face_index, egui_family) = match resolved {
                        Some((p, fi, _, _, eg)) => (Some(p), fi, Some(eg)),
                        None => (None, 0, None),
                    };
                    let content = self.text_draft.trim().to_string();
                    if let Some(page_uid) =
                        self.doc.as_ref().and_then(|d| d.page_uid_at(self.current_page))
                    {
                        if content.is_empty() {
                            let existing_notes_count = self
                                .doc
                                .as_ref()
                                .map(|d| {
                                    d.annotations_for_page(self.current_page)
                                        .iter()
                                        .filter(|a| matches!(a, Annotation::Text(_)))
                                        .count()
                                })
                                .unwrap_or(0);
                            if let Some(doc) = self.doc.as_mut() {
                                doc.add_annotation(Annotation::Text(TextAnnotation {
                                    page_uid,
                                    x: pt.x,
                                    y: pt.y,
                                    text: String::new(),
                                    font_size: style.font_size,
                                    color: style.color_rgb,
                                    style: style.clone(),
                                    font_path: font_path.clone(),
                                    font_face_index,
                                    box_width: None,
                                    rotation_deg: 0.0,
                                }));
                            }
                            self.active_text_edit = Some(ActiveTextEdit {
                                target: TextEditTarget::AddedTextNote {
                                    page_uid,
                                    text_index_on_page: existing_notes_count,
                                    x: pt.x,
                                    y: pt.y,
                                    font_path,
                                    font_face_index,
                                    egui_family,
                                    box_width: None,
                                },
                                draft_text: String::new(),
                                style,
                                box_width_pt: None,
                                box_height_pt: None,
                                offset_pt: [0.0, 0.0],
                                rotation_deg: 0.0,
                                move_drag: None,
                                resize_drag: None,
                                rotate_drag: None,
            text_select_anchor: None,
                                focus_requested: true,
                                just_opened: true,
                            });
                            self.set_status("Type directly on the page · Ctrl+Enter or Apply to finish", false);
                        } else if let Some(doc) = self.doc.as_mut() {
                            doc.add_annotation(Annotation::Text(TextAnnotation {
                                page_uid,
                                x: pt.x,
                                y: pt.y,
                                text: content,
                                font_size: style.font_size,
                                color: style.color_rgb,
                                style,
                                font_path,
                                font_face_index,
                                box_width: None,
                                rotation_deg: 0.0,
                            }));
                            self.push_undo(page_uid, UndoEntry::LastAdded);
                            self.set_status("Added formatted text annotation", false);
                        }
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
            ToolMode::AddShape => {
                if response.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::Crosshair);
                }
                if response.drag_started()
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    self.drag_start_pt = Some(to_page_pt_clamped(pos));
                }

                let shift_held = ctx.input(|i| i.modifiers.shift);
                let shape_kind = self.active_shape_kind;
                let build_drag_shape = |start: egui::Pos2, end: egui::Pos2| -> ([f32; 4], bool) {
                    let dx = end.x - start.x;
                    let dy = end.y - start.y;
                    let flip_y = shape_kind.is_open() && ((dx >= 0.0) != (dy >= 0.0));
                    let rect = if shift_held {
                        if shape_kind == ShapeKind::Line {
                            let angle = dy.atan2(dx);
                            let snapped = (angle / (std::f32::consts::FRAC_PI_4)).round()
                                * std::f32::consts::FRAC_PI_4;
                            let len = (dx * dx + dy * dy).sqrt();
                            let ex = start.x + snapped.cos() * len;
                            let ey = start.y + snapped.sin() * len;
                            let ndx = ex - start.x;
                            let ndy = ey - start.y;
                            let f = (ndx >= 0.0) != (ndy >= 0.0);
                            return (
                                [
                                    start.x.min(ex),
                                    start.y.min(ey),
                                    ndx.abs().max(2.0),
                                    ndy.abs().max(2.0),
                                ],
                                f,
                            );
                        }
                        lock_draw_rect_aspect(start, end, 1.0)
                    } else {
                        [
                            start.x.min(end.x),
                            start.y.min(end.y),
                            dx.abs().max(2.0),
                            dy.abs().max(2.0),
                        ]
                    };
                    (rect, flip_y)
                };

                if let (Some(start), Some(cur)) =
                    (self.drag_start_pt, response.interact_pointer_pos())
                {
                    let cur_pt = to_page_pt_clamped(cur);
                    let (rect_pt, flip_y) = build_drag_shape(start, cur_pt);
                    let preview = ShapeAnnotation {
                        id: 0,
                        page_uid: 0,
                        kind: shape_kind,
                        rect: rect_pt,
                        rotation_deg: 0.0,
                        stroke_color: self.default_shape_stroke_color,
                        stroke_width: self.default_shape_stroke_width,
                        fill_color: if shape_kind.is_open() || !self.default_shape_fill_enabled {
                            None
                        } else {
                            Some(self.default_shape_fill_color)
                        },
                        opacity: self.default_shape_opacity,
                        flip_y,
                    };
                    paint_shape_on_canvas(painter, page_origin, self.zoom, &preview, 0.85);
                }

                if response.drag_stopped()
                    && let Some(start) = self.drag_start_pt.take()
                {
                    let end = response
                        .interact_pointer_pos()
                        .map(to_page_pt_clamped)
                        .unwrap_or(start);
                    let (rect_pt, flip_y) = build_drag_shape(start, end);
                    let min_span = if shape_kind.is_open() { 6.0 } else { 8.0 };
                    if rect_pt[2].max(rect_pt[3]) >= min_span {
                        self.place_new_shape(rect_pt, flip_y);
                    }
                } else if response.clicked()
                    && let Some(pos) = response.interact_pointer_pos()
                {
                    self.drag_start_pt = None;
                    let pt = to_page_pt_clamped(pos);
                    let (dw, dh) = match shape_kind {
                        ShapeKind::Line | ShapeKind::Curve => (120.0, 24.0),
                        ShapeKind::RightArrow | ShapeKind::LeftArrow => (110.0, 56.0),
                        ShapeKind::UpArrow | ShapeKind::DownArrow => (56.0, 110.0),
                        ShapeKind::RoundedCallout
                        | ShapeKind::OvalCallout
                        | ShapeKind::CloudCallout => (110.0, 80.0),
                        _ => (88.0, 88.0),
                    };
                    let x = (pt.x - dw * 0.5).clamp(0.0, (base_size.x - dw).max(0.0));
                    let y = (pt.y - dh * 0.5).clamp(0.0, (base_size.y - dh).max(0.0));
                    self.place_new_shape([x, y, dw, dh], false);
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
                    self.clone_offset = None;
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

        // Photoshop-style Aligned Clone reticle: once the first clone stroke locks the
        // `(source - cursor)` offset, the reference crosshair continuously moves with the mouse
        // pointer BOTH during a stroke and while hovering between strokes.
        if let Some(stroke) = &self.active_stroke
            && let ActiveStrokeKind::Clone { offset, .. } = &stroke.kind
            && let Some(pos) = pointer_pos
        {
            let cur_pt = to_page_pt(pos);
            let src_screen = page_origin + (cur_pt + *offset).to_vec2() * self.zoom;
            paint_source_reticle(painter, src_screen, stroke.radius * self.zoom);
        } else if let Some(offset) = self.clone_offset
            && let Some(pos) = pointer_pos
        {
            let cur_pt = to_page_pt(pos);
            let src_screen = page_origin + (cur_pt + offset).to_vec2() * self.zoom;
            paint_source_reticle(painter, src_screen, self.clone_size * 0.5 * self.zoom);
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
                    // Lock the aligned offset on the first clone click after picking a source;
                    // subsequent strokes keep the exact same moving offset like Photoshop!
                    let offset = *self.clone_offset.get_or_insert(src_pt - start_pt);
                    let radius = (self.clone_size * 0.5).max(1.0);
                    let snapshot = Arc::new(build_page_composite(page_image, base_size, page_anns));
                    let kind = ActiveStrokeKind::Clone {
                        offset,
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
                Annotation::Text(_) | Annotation::EditedText(_) | Annotation::Shape(_) => {}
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

    #[allow(clippy::too_many_arguments)]
    fn handle_select_and_image_transform(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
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

        if let Some(drag) = self.shape_drag {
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
                            doc.set_shape_rect(drag.image_id, [nx, ny, ow, oh]);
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
                            doc.set_shape_rect(drag.image_id, new_rect);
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
                            doc.set_shape_rotation(drag.image_id, new_deg);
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
                self.shape_drag = None;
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

        if let Some(sel_id) = self.selected_shape_id
            && let Some(Annotation::Shape(sel_shape)) = page_anns
                .iter()
                .find(|a| matches!(a, Annotation::Shape(s) if s.id == sel_id))
        {
            let sel_rect = self.image_screen_rect(page_origin, sel_shape.rect);
            let sel_center = sel_rect.center();
            let sel_size = sel_rect.size();
            let sel_rot = sel_shape.rotation_deg;

            let del_center = delete_button_center(sel_center, sel_size, sel_rot);
            if del_center.distance(pos) <= DELETE_BTN_RADIUS_PX + 2.0 {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                if primary_pressed {
                    self.delete_selected_shape();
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
                            sel_shape.rect[2].max(1.0) / sel_shape.rect[3].max(1.0);
                        self.shape_drag = Some(ImageDragState {
                            image_id: sel_shape.id,
                            action: ImageDragAction::Resize(handle),
                            start_pointer_pt: to_page_pt(pos),
                            orig_rect: sel_shape.rect,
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
                        sel_shape.rect[0] + sel_shape.rect[2] * 0.5,
                        sel_shape.rect[1] + sel_shape.rect[3] * 0.5,
                    );
                    let aspect_ratio = sel_shape.rect[2].max(1.0) / sel_shape.rect[3].max(1.0);
                    self.shape_drag = Some(ImageDragState {
                        image_id: sel_shape.id,
                        action: ImageDragAction::Rotate {
                            start_angle_rad: (start_pt - center_pt).angle(),
                            orig_rotation_deg: sel_rot,
                            center_pt,
                        },
                        start_pointer_pt: start_pt,
                        orig_rect: sel_shape.rect,
                        orig_rotation_deg: sel_rot,
                        aspect_ratio,
                    });
                }
                return;
            }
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

        // Hit-test images, added text, and edited text in reverse visual order so the topmost
        // annotation wins. Clicking any Lipi-added or Lipi-edited text switches to Edit Text mode.
        enum SelectTopHit {
            Image(u64),
            Shape(u64),
            Text(LipiTextHit),
        }
        let mut note_count_total = 0usize;
        for ann in page_anns {
            if matches!(ann, Annotation::Text(_)) {
                note_count_total += 1;
            }
        }
        let mut remaining_notes = note_count_total;
        let top_hit = page_anns.iter().rev().find_map(|ann| match ann {
            Annotation::Image(img) => {
                if point_in_rotated_rect(pt, img.rect, img.rotation_deg) {
                    Some(SelectTopHit::Image(img.id))
                } else {
                    None
                }
            }
            Annotation::Shape(s) => {
                if s.hit_test(pt.x, pt.y, 6.0 / self.zoom.max(0.25)) {
                    Some(SelectTopHit::Shape(s.id))
                } else {
                    None
                }
            }
            Annotation::Text(t) => {
                remaining_notes = remaining_notes.saturating_sub(1);
                let note_idx = remaining_notes;
                let rect = added_text_hit_rect(t);
                if point_in_rotated_rect(pt, rect_to_array(rect), t.rotation_deg) {
                    Some(SelectTopHit::Text(LipiTextHit::AddedNote {
                        page_uid: t.page_uid,
                        note_idx,
                        rotation_deg: t.rotation_deg,
                        note: t.clone(),
                        rect,
                    }))
                } else {
                    None
                }
            }
            Annotation::EditedText(e) => {
                let rect = edited_text_hit_rect(e);
                if point_in_rotated_rect(pt, rect_to_array(rect), e.rotation_deg) {
                    Some(SelectTopHit::Text(LipiTextHit::EditedRun {
                        edited: e.clone(),
                        rect,
                        rotation_deg: e.rotation_deg,
                    }))
                } else {
                    None
                }
            }
            _ => None,
        });

        match top_hit {
            Some(SelectTopHit::Image(img_id)) => {
                if let Some(Annotation::Image(img)) = page_anns
                    .iter()
                    .find(|a| matches!(a, Annotation::Image(i) if i.id == img_id))
                {
                    ctx.set_cursor_icon(egui::CursorIcon::Grab);
                    if primary_pressed {
                        self.selected_shape_id = None;
                        self.shape_drag = None;
                        self.selected_image_id = Some(img.id);
                        let aspect_ratio =
                            img.pixel_width.max(1) as f32 / img.pixel_height.max(1) as f32;
                        self.image_drag = Some(ImageDragState {
                            image_id: img.id,
                            action: ImageDragAction::Move,
                            start_pointer_pt: pt,
                            orig_rect: img.rect,
                            orig_rotation_deg: img.rotation_deg,
                            aspect_ratio,
                        });
                    }
                }
            }
            Some(SelectTopHit::Shape(shape_id)) => {
                if let Some(Annotation::Shape(s)) = page_anns
                    .iter()
                    .find(|a| matches!(a, Annotation::Shape(sh) if sh.id == shape_id))
                {
                    ctx.set_cursor_icon(egui::CursorIcon::Grab);
                    if primary_pressed {
                        self.selected_image_id = None;
                        self.image_drag = None;
                        self.selected_shape_id = Some(s.id);
                        let aspect_ratio = s.rect[2].max(1.0) / s.rect[3].max(1.0);
                        self.shape_drag = Some(ImageDragState {
                            image_id: s.id,
                            action: ImageDragAction::Move,
                            start_pointer_pt: pt,
                            orig_rect: s.rect,
                            orig_rotation_deg: s.rotation_deg,
                            aspect_ratio,
                        });
                    }
                }
            }
            Some(SelectTopHit::Text(hit)) => {
                ctx.set_cursor_icon(egui::CursorIcon::Text);
                let screen_rect = self.image_screen_rect(page_origin, rect_to_array(hit.rect()));
                let color = match &hit {
                    LipiTextHit::AddedNote { .. } => egui::Color32::from_rgb(230, 145, 35),
                    LipiTextHit::EditedRun { .. } => egui::Color32::from_rgb(40, 165, 85),
                };
                paint_rotated_rect_outline(
                    painter,
                    screen_rect.expand(1.5),
                    hit.rotation_deg(),
                    egui::Stroke::new(1.2, color),
                );
                if primary_pressed {
                    self.open_lipi_text_hit(ctx, hit);
                }
            }
            None => {
                if let Some(run) = self.saved_lipi_run_hit_at(pt) {
                    ctx.set_cursor_icon(egui::CursorIcon::Text);
                    let screen_rect = self.image_screen_rect(page_origin, run.display_bbox);
                    let color = if run.font_res_name.starts_with(b"LipiEditF_") {
                        egui::Color32::from_rgb(40, 165, 85)
                    } else {
                        egui::Color32::from_rgb(230, 145, 35)
                    };
                    painter.rect_stroke(
                        screen_rect.expand(1.5),
                        egui::CornerRadius::same(2),
                        egui::Stroke::new(1.2, color),
                        egui::StrokeKind::Outside,
                    );
                    if primary_pressed {
                        self.activate_edit_text_mode();
                        self.open_editor_for_run(ctx, run, None);
                    }
                    if primary_pressed {
                        let page_rect = egui::Rect::from_min_size(page_origin, base_size * self.zoom);
                        if page_rect.contains(pos) {
                            self.selected_image_id = None;
                            self.selected_shape_id = None;
                        }
                    }
                    // Allow character-accurate read-only text selection on BOTH vector text PDFs
                    // and OCR-indexed scanned PDFs right inside Select / View mode!
                    if self.search_cache.pages.contains_key(&self.current_page) {
                        self.handle_ocr_text_selection(
                            ctx,
                            painter,
                            page_origin,
                            pt,
                            primary_pressed,
                            ctx.input(|i| i.pointer.primary_down()),
                        );
                    }
                }
            }
        }
    }

    fn place_new_shape(&mut self, rect: [f32; 4], flip_y: bool) {
        let Some(doc) = self.doc.as_mut() else {
            return;
        };
        let Some(page_uid) = doc.page_uid_at(self.current_page) else {
            return;
        };
        let id = self.next_overlay_id;
        self.next_overlay_id = self.next_overlay_id.saturating_add(1);
        let kind = self.active_shape_kind;
        doc.add_annotation(Annotation::Shape(ShapeAnnotation {
            id,
            page_uid,
            kind,
            rect,
            rotation_deg: 0.0,
            stroke_color: self.default_shape_stroke_color,
            stroke_width: self.default_shape_stroke_width,
            fill_color: if kind.is_open() || !self.default_shape_fill_enabled {
                None
            } else {
                Some(self.default_shape_fill_color)
            },
            opacity: self.default_shape_opacity,
            flip_y,
        }));
        self.push_undo(page_uid, UndoEntry::LastAdded);
        self.selected_image_id = None;
        self.image_drag = None;
        self.selected_shape_id = Some(id);
        self.shape_drag = None;
        self.tool = ToolMode::Select;
        self.set_status(
            format!(
                "Added {} — drag to move, resize handles, or rotate outside corners",
                kind.label()
            ),
            false,
        );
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
        if self.pending_close_confirm.is_none()
            && !self.show_unlock_confirm
            && self.compress_modal.is_none()
            && self.pending_update_prompt.is_none()
            && self.ocr_modal.is_none()
        {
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
        self.show_image_based_modal(&ctx);
        self.show_missing_font_modal(&ctx);
        self.show_text_color_picker_modal(&ctx);
        self.show_print_modal(&ctx);
        self.show_compress_modal(&ctx);
        self.poll_and_show_ocr_modal(&ctx);
        self.show_search_overlay(&ctx);
        self.poll_update_check(&ctx);
        self.show_about_modal(&ctx);
        self.show_update_available_modal(&ctx);
        self.show_unlock_confirm_modal(&ctx);
        self.show_close_confirm_modal(&ctx);
    }
}

impl LipiApp {
    fn activate_edit_text_mode(&mut self) {
        if self.active_adjustment.is_some() {
            self.cancel_active_adjustment();
        }
        self.selected_image_id = None;
        self.image_drag = None;
        self.drag_start_pt = None;
        self.brush_picking_color = false;
        self.clone_picking_source = false;
        self.tool = ToolMode::EditText;
        self.ensure_font_index();
        self.refresh_page_text_cache(false);
    }

    fn saved_lipi_run_hit_at(&mut self, pt: egui::Pos2) -> Option<PdfTextRun> {
        let has_lipi_fonts = self
            .doc
            .as_ref()
            .is_some_and(|d| d.page_has_lipi_text_resources(self.current_page));
        if !has_lipi_fonts {
            return None;
        }
        self.refresh_page_text_cache(false);
        let Some((_, _, PageTextKind::EditableText(runs))) = self.page_text_cache.as_ref() else {
            return None;
        };
        runs.iter().rev().find_map(|run| {
            if !is_lipi_text_font_name(&run.font_res_name) {
                return None;
            }
            let [x, y, w, h] = run.display_bbox;
            let rect = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h));
            if rect.contains(pt) {
                Some(run.clone())
            } else {
                None
            }
        })
    }

    fn open_editor_for_added_note(
        &mut self,
        ctx: &egui::Context,
        uid: u64,
        idx: usize,
        note: TextAnnotation,
    ) {
        let mut st = note.style.clone();
        st.font_size = note.font_size;
        st.color_rgb = note.color;
        let (font_path, font_face_index, egui_family) = if let Some(fp) = &note.font_path {
            let eg = self
                .ensure_egui_font_loaded(ctx, fp, note.font_face_index)
                .ok();
            (Some(fp.clone()), note.font_face_index, eg)
        } else {
            match self.resolve_style_font(ctx, &st.font_family, st.bold, st.italic) {
                Some((p, fi, _, _, eg)) => (Some(p), fi, Some(eg)),
                None => (None, 0, None),
            }
        };
        self.text_picking_color = None;
        self.active_text_edit = Some(ActiveTextEdit {
            target: TextEditTarget::AddedTextNote {
                page_uid: uid,
                text_index_on_page: idx,
                x: note.x,
                y: note.y,
                font_path,
                font_face_index,
                egui_family,
                box_width: note.box_width,
            },
            draft_text: note.text,
            style: st,
            box_width_pt: note.box_width,
            box_height_pt: None,
            offset_pt: [0.0, 0.0],
            rotation_deg: note.rotation_deg.rem_euclid(360.0),
            move_drag: None,
            resize_drag: None,
            rotate_drag: None,
            text_select_anchor: None,
            focus_requested: true,
            just_opened: true,
        });
        self.refresh_current_page_text_preview();
    }

    fn open_lipi_text_hit(&mut self, ctx: &egui::Context, hit: LipiTextHit) {
        self.activate_edit_text_mode();
        match hit {
            LipiTextHit::AddedNote {
                page_uid,
                note_idx,
                note,
                ..
            } => {
                self.open_editor_for_added_note(ctx, page_uid, note_idx, note);
            }
            LipiTextHit::EditedRun { edited, .. } => {
                self.open_editor_for_run(ctx, edited.original.clone(), Some(edited));
            }
        }
    }

    fn handle_edit_text_interaction(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        response: &egui::Response,
        page_origin: egui::Pos2,
        page_anns: &[Annotation],
        to_page_pt: impl Fn(egui::Pos2) -> egui::Pos2,
    ) {
        self.refresh_page_text_cache(false);
        let zoom = self.zoom;
        let hover_pt = response.hover_pos().map(&to_page_pt);
        let clicked_pt = if response.clicked() {
            response.interact_pointer_pos().map(&to_page_pt)
        } else {
            None
        };

        let modal_open = self.missing_font_modal.is_some() || self.image_based_notice;
        let (runs, is_image_based): (Vec<PdfTextRun>, bool) =
            match self.page_text_cache.as_ref().map(|(_, _, k)| k) {
                Some(PageTextKind::EditableText(r)) => (r.clone(), false),
                Some(PageTextKind::ImageBased) => (Vec::new(), true),
                _ => (Vec::new(), false),
            };

        let edited_map: HashMap<u64, EditedTextRun> = page_anns
            .iter()
            .filter_map(|a| match a {
                Annotation::EditedText(e) => Some((e.original.id, e.clone())),
                _ => None,
            })
            .collect();

        let mut hovered_any = false;
        let mut click_run: Option<(PdfTextRun, Option<EditedTextRun>)> = None;

        for run in &runs {
            let existing = edited_map.get(&run.id);
            let (hit_rect_pt, rot_deg) = if let Some(ed) = existing {
                (edited_text_hit_rect(ed), ed.rotation_deg)
            } else {
                let [bx, by, bw, bh] = run.display_bbox;
                (
                    egui::Rect::from_min_size(egui::pos2(bx, by), egui::vec2(bw, bh)),
                    0.0,
                )
            };
            let rect = self.image_screen_rect(page_origin, rect_to_array(hit_rect_pt));
            let hit =
                hover_pt.is_some_and(|p| point_in_rotated_rect(p, rect_to_array(hit_rect_pt), rot_deg));
            let is_edited = existing.is_some();

            if is_edited {
                if hit && !modal_open {
                    hovered_any = true;
                }
                paint_rotated_rect_outline(
                    painter,
                    rect.expand(1.5),
                    rot_deg,
                    egui::Stroke::new(1.2, egui::Color32::from_rgb(40, 165, 85)),
                );
            } else if hit && !modal_open {
                hovered_any = true;
                painter.rect_filled(
                    rect.expand(1.5),
                    egui::CornerRadius::same(2),
                    egui::Color32::from_rgba_unmultiplied(44, 130, 230, 32),
                );
                painter.rect_stroke(
                    rect.expand(1.5),
                    egui::CornerRadius::same(2),
                    egui::Stroke::new(1.2, egui::Color32::from_rgb(44, 130, 230)),
                    egui::StrokeKind::Outside,
                );
            }

            if !modal_open
                && clicked_pt.is_some_and(|cp| {
                    point_in_rotated_rect(cp, rect_to_array(hit_rect_pt), rot_deg)
                })
            {
                click_run = Some((run.clone(), existing.cloned()));
            }
        }

        // Also draw/hit-test edited runs even when `runs` is empty (e.g. cached fallback).
        if runs.is_empty() {
            for ed in edited_map.values() {
                let hit_rect_pt = edited_text_hit_rect(ed);
                let rect = self.image_screen_rect(page_origin, rect_to_array(hit_rect_pt));
                if hover_pt.is_some_and(|p| {
                    point_in_rotated_rect(p, rect_to_array(hit_rect_pt), ed.rotation_deg)
                }) && !modal_open
                {
                    hovered_any = true;
                }
                paint_rotated_rect_outline(
                    painter,
                    rect.expand(1.5),
                    ed.rotation_deg,
                    egui::Stroke::new(1.2, egui::Color32::from_rgb(40, 165, 85)),
                );
                if !modal_open
                    && clicked_pt.is_some_and(|cp| {
                        point_in_rotated_rect(cp, rect_to_array(hit_rect_pt), ed.rotation_deg)
                    })
                {
                    click_run = Some((ed.original.clone(), Some(ed.clone())));
                }
            }
        }

        let mut click_note: Option<(u64, usize, TextAnnotation)> = None;
        let mut note_idx = 0usize;
        for ann in page_anns {
            if let Annotation::Text(t) = ann {
                let hit_rect_pt = added_text_hit_rect(t);
                let rect = egui::Rect::from_min_size(
                    page_origin + hit_rect_pt.min.to_vec2() * zoom,
                    hit_rect_pt.size() * zoom,
                );
                let hit = hover_pt.is_some_and(|p| {
                    point_in_rotated_rect(p, rect_to_array(hit_rect_pt), t.rotation_deg)
                });
                if hit && !modal_open {
                    hovered_any = true;
                    paint_rotated_rect_outline(
                        painter,
                        rect.expand(1.5),
                        t.rotation_deg,
                        egui::Stroke::new(1.2, egui::Color32::from_rgb(230, 145, 35)),
                    );
                }
                if !modal_open
                    && clicked_pt.is_some_and(|cp| {
                        point_in_rotated_rect(cp, rect_to_array(hit_rect_pt), t.rotation_deg)
                    })
                {
                    click_note = Some((t.page_uid, note_idx, t.clone()));
                }
                note_idx += 1;
            }
        }

        if hovered_any {
            ctx.set_cursor_icon(egui::CursorIcon::Text);
        }

        let mut opened_editor = false;
        if !modal_open && clicked_pt.is_some() {
            if let Some((uid, idx, note)) = click_note {
                self.open_editor_for_added_note(ctx, uid, idx, note);
                opened_editor = true;
            } else if let Some((run, existing)) = click_run {
                self.open_editor_for_run(ctx, run, existing);
                opened_editor = true;
            } else if is_image_based && !self.search_cache.ocr_completed {
                self.trigger_edit_text_with_ocr(ctx);
            }
        }

        // After OCR runs on an image-based PDF, Edit Text lets users hover, drag-select, & copy text!
        if self.search_cache.ocr_completed
            && self.active_text_edit.is_none()
            && !modal_open
            && !opened_editor
            && let Some(pt) = hover_pt
        {
            let (pressed, down) =
                ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down()));
            self.handle_ocr_text_selection(ctx, painter, page_origin, pt, pressed, down);
        }
    }

    fn apply_font_variant_to_active_edit(
        &mut self,
        ctx: &egui::Context,
        family: &str,
        bold: bool,
        italic: bool,
    ) {
        let Some(resolved) = self.resolve_style_font(ctx, family, bold, italic) else {
            return;
        };
        let (path, face_index, display_name, source, egui_family) = resolved;
        if let Some(edit) = self.active_text_edit.as_mut() {
            match &mut edit.target {
                TextEditTarget::ExistingPdfRun {
                    font_path,
                    font_face_index,
                    font_display_name,
                    font_source,
                    egui_family: target_egui,
                    ..
                } => {
                    *font_path = path;
                    *font_face_index = face_index;
                    *font_display_name = display_name;
                    *font_source = source;
                    *target_egui = egui_family;
                }
                TextEditTarget::AddedTextNote {
                    font_path,
                    font_face_index,
                    egui_family: target_egui,
                    ..
                } => {
                    *font_path = Some(path);
                    *font_face_index = face_index;
                    *target_egui = Some(egui_family);
                }
            }
        }
    }

    fn show_inline_text_editor(
        &mut self,
        ctx: &egui::Context,
        page_origin: egui::Pos2,
        page_base_size: egui::Vec2,
        page_image: &egui::ColorImage,
    ) {
        let Some(edit) = self.active_text_edit.as_mut() else {
            self.last_editor_screen_rect = None;
        self.last_editor_rotated = None;
            return;
        };
        let zoom = self.zoom;
        let (pt_x, pt_y, min_w_pt, family, loaded_bold, loaded_italic, is_existing_run) =
            match &edit.target {
                TextEditTarget::ExistingPdfRun {
                    original,
                    font_path,
                    font_face_index,
                    egui_family,
                    ..
                } => {
                    let lf = self
                        .loaded_egui_fonts
                        .get(&(font_path.clone(), *font_face_index));
                    (
                        original.display_bbox[0],
                        original.display_bbox[1],
                        original.display_bbox[2].max(60.0),
                        FontFamily::Name(Arc::from(egui_family.as_str())),
                        lf.is_some_and(|l| l.is_bold),
                        lf.is_some_and(|l| l.is_italic),
                        true,
                    )
                }
                TextEditTarget::AddedTextNote {
                    x,
                    y,
                    font_path,
                    font_face_index,
                    egui_family,
                    box_width,
                    ..
                } => {
                    let (fam, lb, li) = match (font_path, egui_family) {
                        (Some(fp), Some(eg)) => {
                            let lf = self
                                .loaded_egui_fonts
                                .get(&(fp.clone(), *font_face_index));
                            (
                                FontFamily::Name(Arc::from(eg.as_str())),
                                lf.is_some_and(|l| l.is_bold),
                                lf.is_some_and(|l| l.is_italic),
                            )
                        }
                        _ => (FontFamily::Proportional, false, false),
                    };
                    (*x, *y, box_width.unwrap_or(0.0).max(80.0), fam, lb, li, false)
                }
            };

        let text_rgb = edit.style.color_rgb;
        let sampled_bg = sample_paper_bg_rgb(
            page_image,
            page_base_size,
            pt_x - 3.0,
            pt_y + edit.style.font_size * 0.5,
        );
        let bg_rgb = inline_editor_bg_rgb(text_rgb, sampled_bg);
        let bg_color = egui::Color32::from_rgb(bg_rgb[0], bg_rgb[1], bg_rgb[2]);
        let hl_color = edit
            .style
            .highlight_rgb
            .map(|c| egui::Color32::from_rgb(c[0], c[1], c[2]));
        let editor_fill = hl_color.unwrap_or(bg_color);
        let text_color = egui::Color32::from_rgb(text_rgb[0], text_rgb[1], text_rgb[2]);
        let font_px = (edit.style.font_size * zoom).max(10.0);
        let font_id = egui::FontId::new(font_px, family.clone());
        let line_h_px = (edit.style.line_height_pt() * zoom).max(font_px * 1.15);
        let indent_px = edit.style.indent_pt() * zoom;
        let align_h = match edit.style.align {
            TextAlign::Left => egui::Align::LEFT,
            TextAlign::Center => egui::Align::Center,
            TextAlign::Right => egui::Align::RIGHT,
        };
        let align2 = egui::Align2([align_h, egui::Align::TOP]);

        // Measure the exact unwrapped widest line so the box NEVER shrinks or wraps unexpectedly.
        let est_text_w = ctx.fonts_mut(|f| {
            let mut max_w = 0.0_f32;
            for line in edit.draft_text.split('\n') {
                let g = f.layout_no_wrap(
                    line.trim_end_matches('\r').to_string(),
                    font_id.clone(),
                    text_color,
                );
                max_w = max_w.max(g.size().x);
            }
            max_w
        });

        let user_resized_w = edit.box_width_pt.is_some();
        let max_box_w_px = (ctx.content_rect().width() - 32.0).max(260.0);
        let box_w_px = if let Some(custom_w_pt) = edit.box_width_pt {
            (custom_w_pt * zoom).clamp(48.0, max_box_w_px)
        } else {
            ((min_w_pt * zoom + 20.0).max(est_text_w + 32.0) + indent_px)
                .clamp(96.0, max_box_w_px)
        };
        let inner_w_px = (box_w_px - indent_px - 8.0).max(36.0);
        let min_h_px = edit
            .box_height_pt
            .map(|h| (h * zoom).max(line_h_px))
            .unwrap_or(line_h_px);

        let screen_pos = page_origin
            + egui::vec2(
                (pt_x + edit.offset_pt[0]) * zoom,
                (pt_y + edit.offset_pt[1]) * zoom,
            );
        let mut commit = false;
        let mut cancel = false;

        let is_multiline_or_list = edit.draft_text.contains('\n')
            || is_bullet_list(&edit.draft_text)
            || is_numbered_list(&edit.draft_text);

        // Handle keyboard shortcuts BEFORE TextEdit consumes Enter (skip while RGB modal is open).
        if self.text_color_modal.is_none() && self.text_picking_color.is_none() {
            let (ctrl_enter, plain_enter, esc_pressed) = ctx.input(|i| {
                let enter = i.key_pressed(egui::Key::Enter);
                (
                    enter && i.modifiers.ctrl,
                    enter && !i.modifiers.ctrl && !i.modifiers.shift,
                    i.key_pressed(egui::Key::Escape),
                )
            });
            if esc_pressed {
                cancel = true;
            } else if ctrl_enter {
                commit = true;
            } else if plain_enter && !is_multiline_or_list && is_existing_run {
                commit = true;
            } else if plain_enter && is_multiline_or_list {
                let last_line = edit.draft_text.split('\n').next_back().unwrap_or("");
                if let Some(prefix) = next_list_continuation_prefix(last_line) {
                    edit.draft_text.push('\n');
                    edit.draft_text.push_str(&prefix);
                    ctx.input_mut(|i| {
                        i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
                    });
                }
            }
        }

        if commit {
            self.commit_active_text_edit();
            return;
        } else if cancel {
            self.cancel_active_text_edit();
            return;
        }

        let row_count = edit.draft_text.split('\n').count().max(1);
        let faux_bold = edit.style.bold && !loaded_bold;
        let faux_italic = edit.style.italic && !loaded_italic;
        let underline = edit.style.underline;
        let strikethrough = edit.style.strikethrough;
        let wrap_limit_px = if user_resized_w {
            inner_w_px
        } else {
            f32::INFINITY
        };

        let (ptr_pos, primary_pressed, primary_down, shift_down) = ctx.input(|i| {
            (
                i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.modifiers.shift,
            )
        });
        let accent = egui::Color32::from_rgb(34, 118, 210);
        let editor_widget_id = egui::Id::unique("lipi_inline_text_edit_widget");
        let modal_open = self.text_picking_color.is_some()
            || self.text_color_modal.is_some()
            || self.print_modal.is_some()
            || self.compress_modal.is_some()
            || self.pending_update_prompt.is_some()
            || self.ocr_modal.is_some()
            || self.show_unlock_confirm;

        // When rotated (or actively dragging a corner to rotate), edit DIRECTLY at the rotated
        // position with NO upright default box — including rotated Move pill, degree pill,
        // resize handles, selection highlights, blinking caret, and corner rotate cursor!
        let use_rotated_editor = edit.rotation_deg.abs() > 0.05 || edit.rotate_drag.is_some();
        if use_rotated_editor {
            // Keep a hidden, focused TextEdit with the SAME widget ID off-canvas so keyboard
            // input, IME, arrow keys, selection, clipboard, and undo work 100% natively!
            let font_for_layouter = font_id.clone();
            let mut hidden_layouter =
                move |ui: &egui::Ui, buf: &dyn egui::TextBuffer, _wrap_width: f32| {
                    let mut job = egui::text::LayoutJob::default();
                    job.halign = align_h;
                    job.wrap.max_width = wrap_limit_px;
                    let fmt = egui::TextFormat {
                        font_id: font_for_layouter.clone(),
                        color: text_color,
                        background: hl_color.unwrap_or(egui::Color32::TRANSPARENT),
                        italics: faux_italic,
                        underline: if underline {
                            egui::Stroke::new((font_px * 0.065).max(1.0), text_color)
                        } else {
                            egui::Stroke::NONE
                        },
                        strikethrough: if strikethrough {
                            egui::Stroke::new((font_px * 0.06).max(1.0), text_color)
                        } else {
                            egui::Stroke::NONE
                        },
                        line_height: Some(line_h_px),
                        extra_letter_spacing: if faux_bold { 0.35 } else { 0.0 },
                        ..Default::default()
                    };
                    job.append(buf.as_str(), 0.0, fmt);
                    ui.fonts_mut(|f| f.layout_job(job))
                };

            let hidden_output = egui::Area::new(egui::Id::unique("lipi_inline_text_editor_hidden"))
                .order(egui::Order::Background)
                .fixed_pos(egui::pos2(-10000.0, -10000.0))
                .constrain(false)
                .show(ctx, |ui| {
                    let vis = ui.visuals_mut();
                    vis.text_cursor.stroke = egui::Stroke::NONE;
                    vis.selection.bg_fill = egui::Color32::TRANSPARENT;
                    vis.selection.stroke = egui::Stroke::NONE;
                    let output = egui::TextEdit::multiline(&mut edit.draft_text)
                        .id(editor_widget_id)
                        .frame(egui::Frame::NONE)
                        .background_color(egui::Color32::TRANSPARENT)
                        .text_color(egui::Color32::TRANSPARENT)
                        .font(font_id.clone())
                        .align(align2)
                        .desired_rows(row_count)
                        .desired_width(inner_w_px)
                        .min_size(egui::vec2(inner_w_px, min_h_px))
                        .layouter(&mut hidden_layouter)
                        .show(ui);
                    if edit.focus_requested {
                        output.response.request_focus();
                        edit.focus_requested = false;
                    }
                    output
                })
                .inner;

            let galley = hidden_output.galley;
            let mut edit_state = hidden_output.state;
            let cursor_range = edit_state.cursor.char_range();

            // Exact box dimensions matching upright padding (left: 3+indent, right: 5, top: 2, bottom: 2).
            let pad_left = 3.0 + indent_px.min(200.0);
            let pad_right = 5.0;
            let pad_top = 2.0;
            let pad_bottom = 2.0;
            let content_w = if user_resized_w {
                inner_w_px
            } else {
                inner_w_px.max(galley.size().x)
            };
            let box_w_rot = (content_w + pad_left + pad_right).max(48.0);
            let box_h_rot = (min_h_px.max(galley.size().y) + pad_top + pad_bottom).max(line_h_px + 4.0);
            let size = egui::vec2(box_w_rot, box_h_rot);

            // While actively rotating, keep center pinned cleanly to rotate_drag.center_screen.
            let mut center = if let Some(rdrag) = edit.rotate_drag {
                if primary_down && let Some(p) = ptr_pos {
                    let cur_angle = (p - rdrag.center_screen).angle();
                    edit.rotation_deg = compute_drag_rotation_deg(
                        rdrag.orig_rotation_deg,
                        rdrag.start_angle_rad,
                        cur_angle,
                        shift_down,
                    );
                }
                rdrag.center_screen
            } else {
                screen_pos + egui::vec2(box_w_rot * 0.5 - 3.0, box_h_rot * 0.5 - 2.0)
            };

            // Handle active Move / Resize / Rotate drags FIRST so visuals use the updated transform.
            let mut handled_interaction = false;
            if let Some(_rdrag) = edit.rotate_drag {
                if primary_down && let Some(p) = ptr_pos {
                    let cur_angle = (p - center).angle();
                    ctx.set_cursor_icon(egui::CursorIcon::None);
                    let cursor_painter = ctx.layer_painter(egui::LayerId::new(
                        egui::Order::Tooltip,
                        egui::Id::unique("lipi_text_rotate_cursor"),
                    ));
                    paint_rotate_cursor(&cursor_painter, p, cur_angle);
                    handled_interaction = true;
                } else {
                    edit.rotate_drag = None;
                    edit.focus_requested = true;
                }
            } else if let Some(mv) = edit.move_drag {
                if primary_down && let Some(p) = ptr_pos {
                    let d = (p - mv.start_pos) / zoom;
                    edit.offset_pt = [mv.start_offset[0] + d.x, mv.start_offset[1] + d.y];
                    center = screen_pos
                        + egui::vec2(
                            (edit.offset_pt[0] - mv.start_offset[0]) * zoom,
                            (edit.offset_pt[1] - mv.start_offset[1]) * zoom,
                        )
                        + egui::vec2(box_w_rot * 0.5 - 3.0, box_h_rot * 0.5 - 2.0);
                    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                    handled_interaction = true;
                } else {
                    edit.move_drag = None;
                }
            } else if let Some(drag) = edit.resize_drag {
                if primary_down && let Some(p) = ptr_pos {
                    let d_local = rotate_vec((p - drag.start_pos) / zoom, -edit.rotation_deg);
                    match drag.edge {
                        TextBoxResizeEdge::Right => {
                            edit.box_width_pt = Some((drag.start_w_pt + d_local.x).max(40.0));
                        }
                        TextBoxResizeEdge::Bottom => {
                            edit.box_height_pt = Some((drag.start_h_pt + d_local.y).max(16.0));
                        }
                        TextBoxResizeEdge::BottomRight => {
                            edit.box_width_pt = Some((drag.start_w_pt + d_local.x).max(40.0));
                            edit.box_height_pt = Some((drag.start_h_pt + d_local.y).max(16.0));
                        }
                    }
                    ctx.set_cursor_icon(match drag.edge {
                        TextBoxResizeEdge::Right => egui::CursorIcon::ResizeHorizontal,
                        TextBoxResizeEdge::Bottom => egui::CursorIcon::ResizeVertical,
                        TextBoxResizeEdge::BottomRight => egui::CursorIcon::ResizeNwSe,
                    });
                    handled_interaction = true;
                } else {
                    edit.resize_drag = None;
                }
            }

            let rot_deg = edit.rotation_deg.rem_euclid(360.0);
            let angle_rad = rot_deg.to_radians();
            let xform = |local: egui::Vec2| -> egui::Pos2 { center + rotate_vec(local, rot_deg) };
            let local_rect_pts = |r: egui::Rect| -> Vec<egui::Pos2> {
                vec![
                    xform(r.left_top().to_vec2()),
                    xform(r.right_top().to_vec2()),
                    xform(r.right_bottom().to_vec2()),
                    xform(r.left_bottom().to_vec2()),
                ]
            };

            let hw = size.x * 0.5;
            let hh = size.y * 0.5;
            let local_box = egui::Rect::from_center_size(egui::Pos2::ZERO, size);
            let right_local = egui::Rect::from_center_size(
                egui::pos2(hw, 0.0),
                egui::vec2(7.0, 18.0),
            );
            let bottom_local = egui::Rect::from_center_size(
                egui::pos2(0.0, hh),
                egui::vec2(18.0, 7.0),
            );
            let corner_local = egui::Rect::from_center_size(
                egui::pos2(hw, hh),
                egui::vec2(9.0, 9.0),
            );
            let move_pill_local = egui::Rect::from_min_size(
                egui::pos2(-hw, -hh - 20.0),
                egui::vec2(58.0, 17.0),
            );
            let top_strip_local = egui::Rect::from_min_max(
                egui::pos2(-hw, -hh - 4.0),
                egui::pos2(hw, -hh + 4.0),
            );
            let badge_text = if edit.rotate_drag.is_some() {
                if shift_down {
                    format!("{rot_deg:.0}°  [Snap 15°]")
                } else {
                    format!("{rot_deg:.1}°  [Shift: Snap 15°]")
                }
            } else {
                format!("{rot_deg:.1}°")
            };
            let rot_painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("lipi_inline_text_rotated"),
            ));
            let badge_galley = rot_painter.layout_no_wrap(
                badge_text,
                egui::FontId::proportional(10.0),
                egui::Color32::WHITE,
            );
            let angle_pill_local = egui::Rect::from_min_size(
                egui::pos2(move_pill_local.right() + 4.0, move_pill_local.top()),
                egui::vec2((badge_galley.size().x + 12.0).max(46.0), 17.0),
            );

            // Handle hover & press in rotated local coordinates!
            let galley_origin_local = egui::vec2(-hw + pad_left, -hh + pad_top);
            let mut state_changed = false;
            if !handled_interaction && !modal_open {
                let local_ptr = ptr_pos.map(|p| rotate_vec(p - center, -rot_deg).to_pos2());
                let hover_move = local_ptr.is_some_and(|lp| {
                    move_pill_local.expand(3.0).contains(lp) || top_strip_local.contains(lp)
                });
                let hover_edge = local_ptr.and_then(|lp| {
                    if corner_local.expand(5.0).contains(lp) {
                        Some(TextBoxResizeEdge::BottomRight)
                    } else if right_local.expand(5.0).contains(lp) {
                        Some(TextBoxResizeEdge::Right)
                    } else if bottom_local.expand(5.0).contains(lp) {
                        Some(TextBoxResizeEdge::Bottom)
                    } else {
                        None
                    }
                });
                let hover_body = local_ptr.is_some_and(|lp| local_box.contains(lp));
                let hover_rotate_angle = if hover_move || hover_edge.is_some() || hover_body {
                    None
                } else {
                    ptr_pos.and_then(|p| hit_corner_rotate_zone(p, center, size, rot_deg))
                };

                if hover_move {
                    ctx.set_cursor_icon(egui::CursorIcon::Grab);
                    if primary_pressed && let Some(p) = ptr_pos {
                        edit.move_drag = Some(TextBoxMoveDrag {
                            start_pos: p,
                            start_offset: edit.offset_pt,
                        });
                    }
                } else if let Some(edge) = hover_edge {
                    ctx.set_cursor_icon(match edge {
                        TextBoxResizeEdge::Right => egui::CursorIcon::ResizeHorizontal,
                        TextBoxResizeEdge::Bottom => egui::CursorIcon::ResizeVertical,
                        TextBoxResizeEdge::BottomRight => egui::CursorIcon::ResizeNwSe,
                    });
                    if primary_pressed && let Some(p) = ptr_pos {
                        edit.resize_drag = Some(TextBoxResizeDrag {
                            edge,
                            start_pos: p,
                            start_w_pt: size.x / zoom,
                            start_h_pt: size.y / zoom,
                        });
                    }
                } else if let Some(outward_angle) = hover_rotate_angle
                    && let Some(p) = ptr_pos
                {
                    ctx.set_cursor_icon(egui::CursorIcon::None);
                    let cursor_painter = ctx.layer_painter(egui::LayerId::new(
                        egui::Order::Tooltip,
                        egui::Id::unique("lipi_text_rotate_cursor"),
                    ));
                    paint_rotate_cursor(&cursor_painter, p, outward_angle);
                    if primary_pressed {
                        edit.rotate_drag = Some(TextBoxRotateDrag {
                            center_screen: center,
                            start_angle_rad: (p - center).angle(),
                            orig_rotation_deg: edit.rotation_deg,
                        });
                    }
                } else if hover_body {
                    ctx.set_cursor_icon(egui::CursorIcon::Text);
                    if primary_pressed && let Some(lp) = local_ptr {
                        let gpos = lp.to_vec2() - galley_origin_local;
                        let cc = galley.cursor_from_pos(gpos);
                        edit.text_select_anchor = Some(cc);
                        edit_state
                            .cursor
                            .set_char_range(Some(egui::text::CCursorRange::one(cc)));
                        edit.focus_requested = true;
                        state_changed = true;
                    }
                }

                // Drag-to-select text inside the rotated box!
                if primary_down
                    && let (Some(anchor), Some(lp)) = (edit.text_select_anchor, local_ptr)
                {
                    let gpos = lp.to_vec2() - galley_origin_local;
                    let cur = galley.cursor_from_pos(gpos);
                    edit_state
                        .cursor
                        .set_char_range(Some(egui::text::CCursorRange::two(anchor, cur)));
                    state_changed = true;
                } else if !primary_down {
                    edit.text_select_anchor = None;
                }
            }
            if state_changed {
                edit_state.store(ctx, editor_widget_id);
            }

            // Record exact rotated bounds so outside-click commit works accurately.
            self.last_editor_screen_rect = Some(rotated_rect_aabb(center, size, rot_deg));
            self.last_editor_rotated = Some((center, size, rot_deg));

            // 1. Paper-filled rotated box + crisp blue border.
            rot_painter.add(egui::Shape::convex_polygon(
                rotated_rect_corners(center, size, rot_deg).to_vec(),
                bg_color,
                egui::Stroke::new(1.5, accent),
            ));

            // 2. Rotated selection highlight polygons.
            if let Some(cr) = cursor_range
                && cr.primary != cr.secondary
            {
                let sel_min = cr.primary.index.0.min(cr.secondary.index.0);
                let sel_max = cr.primary.index.0.max(cr.secondary.index.0);
                let sel_fill = egui::Color32::from_rgba_unmultiplied(52, 132, 232, 95);
                let mut row_start = 0usize;
                for placed in &galley.rows {
                    let count = placed.row.char_count_excluding_newline().0
                        + usize::from(placed.ends_with_newline);
                    let row_end = row_start + count;
                    let s0 = sel_min.max(row_start);
                    let s1 = sel_max.min(row_end);
                    if s1 > s0 {
                        let x0 = placed
                            .pos
                            .x
                            + placed
                                .row
                                .x_offset(egui::text::CharIndex(s0 - row_start));
                        let x1 = placed
                            .pos
                            .x
                            + placed
                                .row
                                .x_offset(egui::text::CharIndex(s1 - row_start));
                        let r = egui::Rect::from_min_max(
                            egui::pos2(
                                galley_origin_local.x + x0.min(x1),
                                galley_origin_local.y + placed.pos.y,
                            ),
                            egui::pos2(
                                galley_origin_local.x + x0.max(x1).max(x0.min(x1) + 4.0),
                                galley_origin_local.y + placed.pos.y + placed.row.size.y,
                            ),
                        );
                        rot_painter.add(egui::Shape::convex_polygon(
                            local_rect_pts(r),
                            sel_fill,
                            egui::Stroke::NONE,
                        ));
                    }
                    row_start = row_end;
                }
            }

            // 3. Rotated formatted text (with highlights, underline, strikethrough, alignment).
            let text_draw_pos = xform(galley_origin_local);
            if faux_bold {
                let bold_pos = xform(galley_origin_local + egui::vec2(0.55 * zoom.max(0.8), 0.0));
                rot_painter.add(
                    egui::epaint::TextShape::new(bold_pos, Arc::clone(&galley), text_color)
                        .with_angle(angle_rad),
                );
            }
            rot_painter.add(
                egui::epaint::TextShape::new(text_draw_pos, Arc::clone(&galley), text_color)
                    .with_angle(angle_rad),
            );

            // 4. Blinking rotated caret when focused (and not mid-rotation drag).
            if edit.rotate_drag.is_none()
                && let Some(cr) = cursor_range
                && cr.primary == cr.secondary
            {
                let t = ctx.input(|i| i.time);
                let visible = (t * 2.0) as u64 % 2 == 0;
                if visible {
                    let c_rect = galley.pos_from_cursor(cr.primary);
                    let top = xform(galley_origin_local + c_rect.left_top().to_vec2());
                    let bot = xform(galley_origin_local + c_rect.left_bottom().to_vec2());
                    rot_painter.line_segment([top, bot], egui::Stroke::new(1.5, text_color));
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }

            // 5. Rotated "⋮⋮ Move" pill & rotated degree badge attached above the rotated top edge.
            rot_painter.add(egui::Shape::convex_polygon(
                local_rect_pts(move_pill_local),
                accent,
                egui::Stroke::NONE,
            ));
            let move_galley = rot_painter.layout_no_wrap(
                "⋮⋮ Move".to_string(),
                egui::FontId::proportional(10.5),
                egui::Color32::WHITE,
            );
            let move_txt_local = move_pill_local.center().to_vec2() - move_galley.size() * 0.5;
            rot_painter.add(
                egui::epaint::TextShape::new(
                    xform(move_txt_local),
                    move_galley,
                    egui::Color32::WHITE,
                )
                .with_angle(angle_rad),
            );

            rot_painter.add(egui::Shape::convex_polygon(
                local_rect_pts(angle_pill_local),
                egui::Color32::from_rgba_unmultiplied(24, 32, 44, 225),
                egui::Stroke::NONE,
            ));
            let badge_txt_local = angle_pill_local.center().to_vec2() - badge_galley.size() * 0.5;
            rot_painter.add(
                egui::epaint::TextShape::new(
                    xform(badge_txt_local),
                    badge_galley,
                    egui::Color32::WHITE,
                )
                .with_angle(angle_rad),
            );

            // 6. Rotated resize handles on Right, Bottom, and BottomRight.
            for hr in [right_local, bottom_local, corner_local] {
                rot_painter.add(egui::Shape::convex_polygon(
                    local_rect_pts(hr),
                    egui::Color32::WHITE,
                    egui::Stroke::new(1.5, accent),
                ));
            }

            edit.just_opened = false;
            return;
        }

        // Upright (0°) fast native TextEdit path.
        self.last_editor_rotated = None;
        let area_resp = egui::Area::new(egui::Id::unique("lipi_inline_text_editor"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen_pos - egui::vec2(3.0, 2.0))
            .constrain(false)
            .show(ctx, |ui| {
                // Force crisp high-contrast paper visuals so Dark Mode NEVER turns TextEdit black.
                let vis = ui.visuals_mut();
                vis.extreme_bg_color = editor_fill;
                vis.faint_bg_color = editor_fill;
                vis.panel_fill = bg_color;
                vis.widgets.inactive.bg_fill = editor_fill;
                vis.widgets.hovered.bg_fill = editor_fill;
                vis.widgets.active.bg_fill = editor_fill;
                vis.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, text_color);
                vis.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, text_color);
                vis.widgets.active.fg_stroke = egui::Stroke::new(1.0, text_color);
                vis.text_cursor.stroke = egui::Stroke::new(1.5, text_color);
                vis.selection.bg_fill = egui::Color32::from_rgba_unmultiplied(52, 132, 232, 95);
                vis.selection.stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(24, 90, 175));

                let frame_resp = egui::Frame::new()
                    .fill(bg_color)
                    .stroke(egui::Stroke::new(1.5, accent))
                    .corner_radius(egui::CornerRadius::same(2))
                    .inner_margin(egui::Margin {
                        left: (3.0 + indent_px.min(200.0)).round() as i8,
                        right: 5,
                        top: 2,
                        bottom: 2,
                    })
                    .show(ui, |ui| {
                        ui.set_min_width(inner_w_px);
                        ui.set_max_width(inner_w_px);
                        ui.set_min_height(min_h_px);

                        let font_for_layouter = font_id.clone();
                        let mut layouter =
                            move |ui: &egui::Ui, buf: &dyn egui::TextBuffer, _wrap_width: f32| {
                                let mut job = egui::text::LayoutJob::default();
                                job.halign = align_h;
                                job.wrap.max_width = wrap_limit_px;
                                let fmt = egui::TextFormat {
                                    font_id: font_for_layouter.clone(),
                                    color: text_color,
                                    background: hl_color.unwrap_or(egui::Color32::TRANSPARENT),
                                    italics: faux_italic,
                                    underline: if underline {
                                        egui::Stroke::new((font_px * 0.065).max(1.0), text_color)
                                    } else {
                                        egui::Stroke::NONE
                                    },
                                    strikethrough: if strikethrough {
                                        egui::Stroke::new((font_px * 0.06).max(1.0), text_color)
                                    } else {
                                        egui::Stroke::NONE
                                    },
                                    line_height: Some(line_h_px),
                                    extra_letter_spacing: if faux_bold { 0.35 } else { 0.0 },
                                    ..Default::default()
                                };
                                job.append(buf.as_str(), 0.0, fmt);
                                ui.fonts_mut(|f| f.layout_job(job))
                            };

                        let resp = ui.add(
                            egui::TextEdit::multiline(&mut edit.draft_text)
                                .id(editor_widget_id)
                                .frame(egui::Frame::NONE)
                                .background_color(egui::Color32::TRANSPARENT)
                                .font(font_id)
                                .text_color(text_color)
                                .align(align2)
                                .desired_rows(row_count)
                                .desired_width(inner_w_px)
                                .min_size(egui::vec2(inner_w_px, min_h_px))
                                .layouter(&mut layouter),
                        );
                        if edit.focus_requested {
                            resp.request_focus();
                            edit.focus_requested = false;
                        }
                        if edit.style.bold && !loaded_bold {
                            ui.painter().text(
                                resp.rect.right_top() + egui::vec2(-10.0, -9.0),
                                egui::Align2::CENTER_CENTER,
                                "B",
                                egui::FontId::proportional(9.0),
                                accent,
                            );
                        }
                    });
                frame_resp.response.rect
            });

        let box_rect = area_resp.inner;
        self.last_editor_screen_rect = Some(box_rect);

        // Draw crisp drag resize handles on right edge, bottom edge, and bottom-right corner.
        let handle_painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("lipi_inline_text_handles"),
        ));
        let right_h = egui::Rect::from_center_size(
            egui::pos2(box_rect.right(), box_rect.center().y),
            egui::vec2(7.0, 18.0),
        );
        let bottom_h = egui::Rect::from_center_size(
            egui::pos2(box_rect.center().x, box_rect.bottom()),
            egui::vec2(18.0, 7.0),
        );
        let corner_h = egui::Rect::from_center_size(
            box_rect.right_bottom(),
            egui::vec2(9.0, 9.0),
        );
        // Crisp drag-to-move pill directly above the top-left border so it never overlaps text.
        let move_pill = egui::Rect::from_min_size(
            egui::pos2(box_rect.left(), (box_rect.top() - 18.0).max(48.0)),
            egui::vec2(58.0, 17.0),
        );
        let top_drag_strip = egui::Rect::from_min_max(
            egui::pos2(box_rect.left(), box_rect.top() - 4.0),
            egui::pos2(box_rect.right(), box_rect.top() + 4.0),
        );
        handle_painter.rect_filled(move_pill, egui::CornerRadius::same(3), accent);
        handle_painter.text(
            move_pill.center(),
            egui::Align2::CENTER_CENTER,
            "⋮⋮ Move",
            egui::FontId::proportional(10.5),
            egui::Color32::WHITE,
        );
        for r in [right_h, bottom_h, corner_h] {
            handle_painter.rect_filled(r, egui::CornerRadius::same(2), egui::Color32::WHITE);
            handle_painter.rect_stroke(
                r,
                egui::CornerRadius::same(2),
                egui::Stroke::new(1.5, accent),
                egui::StrokeKind::Inside,
            );
        }

        // Handle live drag move, resize, AND corner rotation without stealing focus from the text box.
        let hover_move = if modal_open {
            false
        } else {
            ptr_pos.is_some_and(|p| move_pill.expand(2.0).contains(p) || top_drag_strip.contains(p))
        };
        let hover_edge = if modal_open {
            None
        } else {
            ptr_pos.and_then(|p| {
                if corner_h.expand(5.0).contains(p) {
                    Some(TextBoxResizeEdge::BottomRight)
                } else if right_h.expand(5.0).contains(p) {
                    Some(TextBoxResizeEdge::Right)
                } else if bottom_h.expand(5.0).contains(p) {
                    Some(TextBoxResizeEdge::Bottom)
                } else {
                    None
                }
            })
        };
        let hover_rotate_angle = if modal_open || hover_move || hover_edge.is_some() {
            None
        } else {
            ptr_pos.and_then(|p| {
                hit_corner_rotate_zone(p, box_rect.center(), box_rect.size(), 0.0)
            })
        };

        if let Some(mv) = edit.move_drag {
            if primary_down && let Some(p) = ptr_pos {
                let d = (p - mv.start_pos) / zoom;
                edit.offset_pt = [mv.start_offset[0] + d.x, mv.start_offset[1] + d.y];
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
            } else {
                edit.move_drag = None;
            }
        } else if let Some(drag) = edit.resize_drag {
            if primary_down && let Some(p) = ptr_pos {
                let d = (p - drag.start_pos) / zoom;
                match drag.edge {
                    TextBoxResizeEdge::Right => {
                        edit.box_width_pt = Some((drag.start_w_pt + d.x).max(40.0));
                    }
                    TextBoxResizeEdge::Bottom => {
                        edit.box_height_pt = Some((drag.start_h_pt + d.y).max(16.0));
                    }
                    TextBoxResizeEdge::BottomRight => {
                        edit.box_width_pt = Some((drag.start_w_pt + d.x).max(40.0));
                        edit.box_height_pt = Some((drag.start_h_pt + d.y).max(16.0));
                    }
                }
                ctx.set_cursor_icon(match drag.edge {
                    TextBoxResizeEdge::Right => egui::CursorIcon::ResizeHorizontal,
                    TextBoxResizeEdge::Bottom => egui::CursorIcon::ResizeVertical,
                    TextBoxResizeEdge::BottomRight => egui::CursorIcon::ResizeNwSe,
                });
            } else {
                edit.resize_drag = None;
            }
        } else if hover_move {
            ctx.set_cursor_icon(egui::CursorIcon::Grab);
            if primary_pressed && let Some(p) = ptr_pos {
                edit.move_drag = Some(TextBoxMoveDrag {
                    start_pos: p,
                    start_offset: edit.offset_pt,
                });
            }
        } else if let Some(edge) = hover_edge {
            ctx.set_cursor_icon(match edge {
                TextBoxResizeEdge::Right => egui::CursorIcon::ResizeHorizontal,
                TextBoxResizeEdge::Bottom => egui::CursorIcon::ResizeVertical,
                TextBoxResizeEdge::BottomRight => egui::CursorIcon::ResizeNwSe,
            });
            if primary_pressed && let Some(p) = ptr_pos {
                edit.resize_drag = Some(TextBoxResizeDrag {
                    edge,
                    start_pos: p,
                    start_w_pt: box_rect.width() / zoom,
                    start_h_pt: box_rect.height() / zoom,
                });
            }
        } else if let Some(outward_angle) = hover_rotate_angle
            && let Some(p) = ptr_pos
        {
            ctx.set_cursor_icon(egui::CursorIcon::None);
            let cursor_painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Tooltip,
                egui::Id::unique("lipi_text_rotate_cursor"),
            ));
            paint_rotate_cursor(&cursor_painter, p, outward_angle);
            if primary_pressed {
                edit.rotate_drag = Some(TextBoxRotateDrag {
                    center_screen: box_rect.center(),
                    start_angle_rad: (p - box_rect.center()).angle(),
                    orig_rotation_deg: edit.rotation_deg,
                });
            }
        }

        edit.just_opened = false;
    }

    fn open_text_color_modal(&mut self, target: TextColorPickTarget, current_override: Option<[u8; 3]>) {
        let (orig, work) = match target {
            TextColorPickTarget::Text => {
                let c = current_override.unwrap_or_else(|| {
                    self.active_text_edit
                        .as_ref()
                        .map_or(self.text_style.color_rgb, |e| e.style.color_rgb)
                });
                (Some(c), c)
            }
            TextColorPickTarget::Highlight => {
                let orig = self
                    .active_text_edit
                    .as_ref()
                    .map_or(self.text_style.highlight_rgb, |e| e.style.highlight_rgb);
                let work = current_override
                    .or(orig)
                    .unwrap_or([255, 242, 117]);
                (orig, work)
            }
        };
        self.text_picking_color = None;
        self.text_color_modal = Some(TextColorModal {
            target,
            original_rgb: orig,
            working_rgb: work,
            hex_input: format_hex_rgb(work),
        });
    }

    fn apply_picked_text_color(&mut self, target: TextColorPickTarget, rgb: [u8; 3]) {
        if let Some(edit) = self.active_text_edit.as_mut() {
            match target {
                TextColorPickTarget::Text => edit.style.color_rgb = rgb,
                TextColorPickTarget::Highlight => edit.style.highlight_rgb = Some(rgb),
            }
        } else {
            match target {
                TextColorPickTarget::Text => self.text_style.color_rgb = rgb,
                TextColorPickTarget::Highlight => self.text_style.highlight_rgb = Some(rgb),
            }
        }
    }

    fn start_text_color_pick(&mut self, target: TextColorPickTarget) {
        self.text_color_modal = None;
        self.text_picking_color = Some(target);
        let label = match target {
            TextColorPickTarget::Text => "text",
            TextColorPickTarget::Highlight => "highlight",
        };
        self.set_status(
            format!("Click any pixel on the PDF to pick {label} color · Esc cancels"),
            false,
        );
    }

    fn cancel_text_color_modal(&mut self) {
        if let Some(modal) = self.text_color_modal.take() {
            if let Some(edit) = self.active_text_edit.as_mut() {
                match modal.target {
                    TextColorPickTarget::Text => {
                        if let Some(orig) = modal.original_rgb {
                            edit.style.color_rgb = orig;
                        }
                    }
                    TextColorPickTarget::Highlight => edit.style.highlight_rgb = modal.original_rgb,
                }
            } else {
                match modal.target {
                    TextColorPickTarget::Text => {
                        if let Some(orig) = modal.original_rgb {
                            self.text_style.color_rgb = orig;
                        }
                    }
                    TextColorPickTarget::Highlight => {
                        self.text_style.highlight_rgb = modal.original_rgb;
                    }
                }
            }
        }
    }

    fn record_recent_file(&mut self, path: PathBuf) {
        push_recent_file(&mut self.recent_files, path, MAX_RECENT_FILES);
        save_recent_files(&self.recent_files);
    }

    fn open_print_modal(&mut self) {
        if self.active_text_edit.is_some() {
            self.commit_active_text_edit();
        }
        let Some(doc) = &self.doc else {
            return;
        };
        let total = doc.page_count();
        let title = doc.file_name();
        self.print_modal = Some(PrintModalState::open_for(total, self.current_page, title));
    }

    fn show_print_modal(&mut self, ctx: &egui::Context) {
        let mut finished: Option<Result<String, String>> = None;
        if let Some(modal) = self.print_modal.as_mut()
            && let PrintJobStatus::Sending(rx) = &modal.job_status
            && let Ok(res) = rx.try_recv()
        {
            finished = Some(res);
        }
        if let Some(res) = finished {
            match res {
                Ok(msg) => {
                    self.set_status(msg, false);
                    self.print_modal = None;
                }
                Err(err) => {
                    if let Some(modal) = self.print_modal.as_mut() {
                        modal.job_status = PrintJobStatus::Error(err.clone());
                    }
                    self.set_status(err, true);
                }
            }
            return;
        }

        let Some(modal) = self.print_modal.as_mut() else {
            return;
        };
        let is_sending = matches!(modal.job_status, PrintJobStatus::Sending(_));
        let mut open = true;
        let mut start_print = false;
        let mut close = false;
        let mut refresh_printers = false;

        egui::Window::new("Print PDF")
            .id(egui::Id::unique("lipi_print_modal"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .fixed_size(egui::vec2(400.0, 0.0))
            .show(ctx, |ui| {
                ui.add_enabled_ui(!is_sending, |ui| {
                    ui.horizontal(|ui| {
                        ui.strong("Printer:");
                        egui::ComboBox::from_id_salt("print_printer_combo")
                            .width(260.0)
                            .selected_text(if modal.selected_printer.is_empty() {
                                "No printers found".to_string()
                            } else {
                                modal.selected_printer.clone()
                            })
                            .show_ui(ui, |ui| {
                                for p in &modal.printers {
                                    ui.selectable_value(&mut modal.selected_printer, p.clone(), p);
                                }
                            });
                        if ui
                            .small_button("↻")
                            .on_hover_text("Refresh Windows printers")
                            .clicked()
                        {
                            refresh_printers = true;
                        }
                    });
                    if modal.printers.is_empty() {
                        ui.colored_label(
                            egui::Color32::from_rgb(200, 75, 45),
                            "No installed Windows printers detected.",
                        );
                    }

                    ui.add_space(6.0);
                    ui.strong("Pages:");
                    ui.radio_value(
                        &mut modal.page_selection,
                        PrintPageSelection::All,
                        format!("All (1–{})", modal.total_pages),
                    );
                    ui.radio_value(
                        &mut modal.page_selection,
                        PrintPageSelection::Current,
                        format!("Current page ({})", modal.current_page + 1),
                    );
                    ui.horizontal(|ui| {
                        ui.radio_value(
                            &mut modal.page_selection,
                            PrintPageSelection::Custom,
                            "Custom:",
                        );
                        let enabled = modal.page_selection == PrintPageSelection::Custom;
                        ui.add_enabled(
                            enabled,
                            egui::TextEdit::singleline(&mut modal.custom_range)
                                .desired_width(140.0)
                                .hint_text("e.g. 1-3, 5"),
                        );
                    });

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("Copies:");
                        ui.add(egui::DragValue::new(&mut modal.copies).range(1..=99));
                        ui.separator();
                        ui.label("Orientation:");
                        egui::ComboBox::from_id_salt("print_orient_combo")
                            .width(96.0)
                            .selected_text(match modal.orientation {
                                PrintOrientation::Auto => "Auto",
                                PrintOrientation::Portrait => "Portrait",
                                PrintOrientation::Landscape => "Landscape",
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut modal.orientation,
                                    PrintOrientation::Auto,
                                    "Auto",
                                );
                                ui.selectable_value(
                                    &mut modal.orientation,
                                    PrintOrientation::Portrait,
                                    "Portrait",
                                );
                                ui.selectable_value(
                                    &mut modal.orientation,
                                    PrintOrientation::Landscape,
                                    "Landscape",
                                );
                            });
                    });

                    ui.add_space(4.0);
                    ui.checkbox(&mut modal.fit_to_page, "Fit to page (preserves aspect ratio)");
                });

                if is_sending {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Rendering and sending pages to printer...");
                    });
                } else if let PrintJobStatus::Error(err) = &modal.job_status {
                    ui.add_space(6.0);
                    ui.colored_label(egui::Color32::from_rgb(205, 65, 55), err);
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let can_print = !is_sending && !modal.selected_printer.trim().is_empty();
                    let btn = egui::Button::new(
                        egui::RichText::new("     Print").color(egui::Color32::WHITE),
                    )
                    .fill(egui::Color32::from_rgb(34, 118, 210));
                    let resp = ui.add_enabled(can_print, btn);
                    crate::icons::paint_icon(
                        ui.painter(),
                        egui::Rect::from_center_size(
                            egui::pos2(resp.rect.left() + 12.0, resp.rect.center().y),
                            egui::vec2(14.0, 14.0),
                        ),
                        IconKind::Print,
                        egui::Color32::WHITE,
                        self.is_dark_mode,
                    );
                    if resp.clicked() {
                        start_print = true;
                    }
                    if ui.add_enabled(!is_sending, egui::Button::new("Cancel")).clicked() {
                        close = true;
                    }
                });
            });

        if refresh_printers && let Some(m) = self.print_modal.as_mut() {
            m.refresh_printers();
        }
        if start_print {
            let page_indices = match self.print_modal.as_ref().map(|m| m.resolved_page_indices()) {
                Some(Ok(idxs)) => idxs,
                Some(Err(err)) => {
                    if let Some(m) = self.print_modal.as_mut() {
                        m.job_status = PrintJobStatus::Error(err);
                    }
                    return;
                }
                None => return,
            };
            let baked = match self
                .doc
                .as_ref()
                .map(|d| d.build_baked_pdf_bytes(self.bake_verified_sigs_on_save))
            {
                Some(Ok(bytes)) => bytes,
                Some(Err(err)) => {
                    if let Some(m) = self.print_modal.as_mut() {
                        m.job_status = PrintJobStatus::Error(err);
                    }
                    return;
                }
                None => return,
            };
            let pw = self
                .doc
                .as_ref()
                .and_then(|d| d.render_password().map(str::to_string));
            if let Some(m) = self.print_modal.as_mut() {
                let spec = PrintJobSpec {
                    pdf_bytes: baked,
                    password: pw,
                    printer_name: m.selected_printer.clone(),
                    page_indices,
                    copies: m.copies,
                    orientation: m.orientation,
                    fit_to_page: m.fit_to_page,
                    job_title: m.doc_title.clone(),
                };
                let rx = spawn_print_job(spec, ctx.clone());
                m.job_status = PrintJobStatus::Sending(rx);
            }
        } else if (close || !open) && !is_sending {
            self.print_modal = None;
        }
    }

    fn start_update_check(&mut self, ctx: &egui::Context, is_startup: bool) {
        if self.update_check_rx.is_some() || self.update_download_rx.is_some() {
            return;
        }
        self.update_check_is_startup = is_startup;
        self.update_check_result = None;
        self.update_download_error = None;
        self.update_check_rx = Some(spawn_update_check(ctx.clone()));
    }

    fn start_update_download(&mut self, ctx: &egui::Context, info: UpdateInfo) {
        if self.update_download_rx.is_some() {
            return;
        }
        self.update_download_error = None;
        self.update_downloading_version = Some(info.version.clone());
        self.set_status(
            format!("Downloading Lipi PDF Editor v{} update...", info.version),
            false,
        );
        self.update_download_rx = Some(spawn_update_download(ctx.clone(), info));
    }

    fn apply_or_warn_for_update(
        &mut self,
        ctx: &egui::Context,
        info: UpdateInfo,
        installer_path: PathBuf,
    ) {
        let dirty = self.dirty_tabs_info();
        if dirty.is_empty() {
            match launch_silent_update_and_relaunch(&installer_path) {
                Ok(()) => {
                    self.pending_ready_update = None;
                    self.allow_app_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                Err(err) => {
                    self.pending_ready_update = Some((info, installer_path));
                    self.update_download_error = Some(err.clone());
                    self.set_status(err, true);
                    self.show_about_modal = true;
                }
            }
        } else {
            self.pending_ready_update = Some((info.clone(), installer_path.clone()));
            self.pending_close_confirm = Some(CloseConfirmState::UpdateApp {
                info,
                installer_path,
                dirty_files: dirty,
            });
        }
    }

    fn poll_update_check(&mut self, ctx: &egui::Context) {
        // 1. Poll update metadata check.
        let check_outcome = self
            .update_check_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        if let Some(result) = check_outcome {
            let is_startup = self.update_check_is_startup;
            self.update_check_rx = None;
            self.update_check_is_startup = false;

            match &result {
                UpdateCheckResult::UpdateAvailable(info) => {
                    let skipped = is_startup
                        && self.skipped_update_version.as_deref() == Some(info.version.as_str());
                    if skipped {
                        // User previously chose "Don't remind me" for this exact version.
                    } else {
                        if info.installer_url.is_some() {
                            self.set_status(
                                format!("New update available: v{}", info.version),
                                false,
                            );
                        } else {
                            self.set_status(
                                format!(
                                    "Update v{} found (no installer asset attached)",
                                    info.version
                                ),
                                false,
                            );
                        }
                        self.show_about_modal = false;
                        self.pending_update_prompt = Some(info.clone());
                    }
                }
                UpdateCheckResult::UpToDate { current_version, .. } => {
                    if !is_startup {
                        self.set_status(
                            format!("Lipi PDF Editor v{current_version} is up to date"),
                            false,
                        );
                    }
                }
                UpdateCheckResult::NoReleasesYet => {
                    if !is_startup {
                        self.set_status("No published releases found on GitHub yet", false);
                    }
                }
                UpdateCheckResult::Error(err) => {
                    if !is_startup {
                        self.set_status(err.clone(), true);
                    }
                }
            }
            self.update_check_result = Some(result);
        }

        // 2. Poll silent background installer download.
        let dl_outcome = self
            .update_download_rx
            .as_ref()
            .and_then(|rx| rx.try_recv().ok());
        if let Some(dl_res) = dl_outcome {
            self.update_download_rx = None;
            self.update_downloading_version = None;
            match dl_res {
                UpdateDownloadResult::Ready {
                    info,
                    installer_path,
                } => {
                    self.apply_or_warn_for_update(ctx, info, installer_path);
                }
                UpdateDownloadResult::Error { info, message } => {
                    let err = format!("Auto-update v{} failed: {message}", info.version);
                    self.update_download_error = Some(err.clone());
                    self.set_status(err, true);
                    self.show_about_modal = true;
                }
            }
        }
    }

    fn show_update_available_modal(&mut self, ctx: &egui::Context) {
        let Some(info) = self.pending_update_prompt.clone() else {
            return;
        };
        let dark = self.is_dark_mode;
        let (backdrop_alpha, bg_fill, border_col, title_col, body_col, notes_bg, notes_border) =
            if dark {
                (
                    128u8,
                    egui::Color32::from_rgb(42, 46, 54),
                    egui::Color32::from_rgb(80, 88, 102),
                    egui::Color32::from_rgb(242, 246, 252),
                    egui::Color32::from_rgb(222, 228, 236),
                    egui::Color32::from_rgb(33, 37, 45),
                    egui::Color32::from_rgb(66, 74, 88),
                )
            } else {
                (
                    72u8,
                    egui::Color32::from_rgb(250, 251, 253),
                    egui::Color32::from_rgb(200, 208, 220),
                    egui::Color32::from_rgb(22, 28, 38),
                    egui::Color32::from_rgb(46, 54, 68),
                    egui::Color32::from_rgb(238, 243, 250),
                    egui::Color32::from_rgb(206, 216, 230),
                )
            };

        let backdrop = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::unique("lipi_update_prompt_backdrop"),
        ));
        backdrop.rect_filled(
            ctx.content_rect(),
            egui::CornerRadius::ZERO,
            egui::Color32::from_black_alpha(backdrop_alpha),
        );

        enum UpdatePromptAction {
            None,
            Update,
            RemindLater,
            DontRemind,
        }
        let mut action = UpdatePromptAction::None;
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            action = UpdatePromptAction::RemindLater;
        }

        let auto_check_on = self.check_updates_at_startup;
        let has_installer = info.installer_url.is_some();
        let notes_text = info
            .notes
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Bug fixes, stability improvements, and performance updates.");

        egui::Area::new(egui::Id::unique("lipi_update_prompt_modal"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(bg_fill)
                    .stroke(egui::Stroke::new(1.0, border_col))
                    .corner_radius(egui::CornerRadius::same(10))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 2,
                        color: egui::Color32::from_black_alpha(if dark { 125 } else { 52 }),
                    })
                    .inner_margin(egui::Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.set_width(452.0);
                        ui.horizontal(|ui| {
                            if let Some(logo) = &self.app_logo_tex {
                                ui.add(
                                    egui::Image::new(logo)
                                        .fit_to_exact_size(egui::vec2(28.0, 28.0)),
                                );
                            }
                            ui.label(
                                egui::RichText::new(format!(
                                    "New Update is available - v{}",
                                    info.version
                                ))
                                .size(17.0)
                                .strong()
                                .color(title_col),
                            );
                        });
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new(format!(
                                "Current version: v{CURRENT_VERSION}   →   Latest: v{}",
                                info.version
                            ))
                            .size(12.0)
                            .color(body_col),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new("Update notes:")
                                .size(12.5)
                                .strong()
                                .color(title_col),
                        );
                        ui.add_space(4.0);
                        egui::Frame::new()
                            .fill(notes_bg)
                            .stroke(egui::Stroke::new(1.0, notes_border))
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                egui::ScrollArea::vertical()
                                    .max_height(150.0)
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(notes_text)
                                                    .size(12.5)
                                                    .color(body_col),
                                            )
                                            .wrap(),
                                        );
                                    });
                            });
                        ui.add_space(10.0);
                        ui.label(
                            egui::RichText::new("Install update?")
                                .size(13.5)
                                .strong()
                                .color(title_col),
                        );
                        ui.add_space(12.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Update").color(egui::Color32::WHITE),
                                    )
                                    .fill(egui::Color32::from_rgb(34, 138, 72))
                                    .min_size(egui::vec2(86.0, 30.0)),
                                )
                                .clicked()
                            {
                                action = UpdatePromptAction::Update;
                            }
                            if auto_check_on {
                                if ui
                                    .add(
                                        egui::Button::new("Remind me later")
                                            .min_size(egui::vec2(110.0, 30.0)),
                                    )
                                    .clicked()
                                {
                                    action = UpdatePromptAction::RemindLater;
                                }
                                if ui
                                    .add(
                                        egui::Button::new("Don't remind me")
                                            .min_size(egui::vec2(110.0, 30.0)),
                                    )
                                    .clicked()
                                {
                                    action = UpdatePromptAction::DontRemind;
                                }
                            } else if ui
                                .add(egui::Button::new("Cancel").min_size(egui::vec2(86.0, 30.0)))
                                .clicked()
                            {
                                action = UpdatePromptAction::RemindLater;
                            }
                        });
                    });
            });

        match action {
            UpdatePromptAction::None => {}
            UpdatePromptAction::Update => {
                self.pending_update_prompt = None;
                self.skipped_update_version = None;
                save_skipped_update_version(None);
                if has_installer {
                    self.start_update_download(ctx, info);
                } else {
                    open_url_in_browser(&info.release_url);
                }
            }
            UpdatePromptAction::RemindLater => {
                self.pending_update_prompt = None;
            }
            UpdatePromptAction::DontRemind => {
                self.skipped_update_version = Some(info.version.clone());
                save_skipped_update_version(Some(&info.version));
                self.pending_update_prompt = None;
                self.set_status(
                    format!("Won't remind again for v{} (check Help > About anytime)", info.version),
                    false,
                );
            }
        }
    }

    fn show_about_modal(&mut self, ctx: &egui::Context) {
        if !self.show_about_modal {
            return;
        }
        let mut open = self.show_about_modal;
        let mut trigger_check = false;
        let mut trigger_download: Option<UpdateInfo> = None;
        let mut trigger_install_ready: Option<(UpdateInfo, PathBuf)> = None;
        let mut close_clicked = false;
        let checking = self.update_check_rx.is_some();
        let downloading_ver = self.update_downloading_version.clone();
        let ready_update = self.pending_ready_update.clone();
        let download_err = self.update_download_error.clone();

        egui::Window::new("About Lipi PDF Editor")
            .id(egui::Id::unique("lipi_about_modal"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .fixed_size(egui::vec2(420.0, 0.0))
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if let Some(logo) = &self.app_logo_tex {
                        ui.add(
                            egui::Image::new(logo).fit_to_exact_size(egui::vec2(48.0, 48.0)),
                        );
                    }
                    ui.vertical(|ui| {
                        ui.heading("Lipi PDF Editor");
                        ui.label(format!("Version {CURRENT_VERSION}"));
                        ui.weak("Fast native PDF viewer & editor for Windows");
                    });
                });

                ui.add_space(8.0);
                ui.label(
                    "Edit existing PDF text with Word/Docs formatting, adjust images Photoshop-style, brush/clone/erase, sign, print, and manage multi-tab PDFs.",
                );
                ui.add_space(6.0);
                egui::Grid::new("lipi_about_info_grid")
                    .num_columns(2)
                    .spacing(egui::vec2(10.0, 4.0))
                    .show(ui, |ui| {
                        ui.weak("Developer:");
                        ui.strong(DEVELOPER_NAME);
                        ui.end_row();
                        ui.weak("GitHub Profile:");
                        if ui.link(GITHUB_PROFILE_URL).clicked() {
                            open_url_in_browser(GITHUB_PROFILE_URL);
                        }
                        ui.end_row();
                        ui.weak("Repository:");
                        if ui.link(GITHUB_REPO_URL).clicked() {
                            open_url_in_browser(GITHUB_REPO_URL);
                        }
                        ui.end_row();
                    });

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.strong("Updates");
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            !checking && downloading_ver.is_none(),
                            egui::Button::new("Check for Updates"),
                        )
                        .clicked()
                    {
                        trigger_check = true;
                    }
                    if checking {
                        ui.spinner();
                        ui.weak("Checking GitHub...");
                    } else if let Some(ver) = &downloading_ver {
                        ui.spinner();
                        ui.weak(format!("Downloading v{ver} & preparing restart..."));
                    }
                });

                let mut startup_opt = self.check_updates_at_startup;
                if ui
                    .checkbox(&mut startup_opt, "Check for updates at startup")
                    .on_hover_text(
                        "When enabled, checks GitHub Releases automatically each time Lipi PDF Editor starts and installs updates seamlessly",
                    )
                    .changed()
                {
                    self.check_updates_at_startup = startup_opt;
                    save_check_updates_at_startup(startup_opt);
                }

                if let Some((info, path)) = &ready_update {
                    ui.add_space(4.0);
                    egui::Frame::new()
                        .fill(if self.is_dark_mode {
                            egui::Color32::from_rgb(38, 56, 42)
                        } else {
                            egui::Color32::from_rgb(232, 248, 236)
                        })
                        .corner_radius(egui::CornerRadius::same(4))
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.strong(format!(
                                "Update v{} is downloaded and ready to install.",
                                info.version
                            ));
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new(format!(
                                                "Install v{} & Restart",
                                                info.version
                                            ))
                                            .color(egui::Color32::WHITE),
                                        )
                                        .fill(egui::Color32::from_rgb(34, 138, 72)),
                                    )
                                    .clicked()
                                {
                                    trigger_install_ready = Some((info.clone(), path.clone()));
                                }
                                if ui.link("View Release").clicked() {
                                    open_url_in_browser(&info.release_url);
                                }
                            });
                        });
                } else if let Some(res) = &self.update_check_result {
                    ui.add_space(4.0);
                    match res {
                        UpdateCheckResult::UpdateAvailable(info) => {
                            egui::Frame::new()
                                .fill(if self.is_dark_mode {
                                    egui::Color32::from_rgb(38, 56, 42)
                                } else {
                                    egui::Color32::from_rgb(232, 248, 236)
                                })
                                .corner_radius(egui::CornerRadius::same(4))
                                .inner_margin(egui::Margin::same(8))
                                .show(ui, |ui| {
                                    ui.strong(format!(
                                        "New update available: v{}",
                                        info.version
                                    ));
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        if info.installer_url.is_some()
                                            && downloading_ver.is_none()
                                        {
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new(format!(
                                                            "Download & Install v{}",
                                                            info.version
                                                        ))
                                                        .color(egui::Color32::WHITE),
                                                    )
                                                    .fill(egui::Color32::from_rgb(34, 138, 72)),
                                                )
                                                .clicked()
                                            {
                                                trigger_download = Some(info.clone());
                                            }
                                        }
                                        if ui.link("View Release").clicked() {
                                            open_url_in_browser(&info.release_url);
                                        }
                                    });
                                });
                        }
                        UpdateCheckResult::UpToDate {
                            current_version, ..
                        } => {
                            let col = if self.is_dark_mode {
                                egui::Color32::from_rgb(130, 220, 150)
                            } else {
                                egui::Color32::from_rgb(24, 128, 56)
                            };
                            ui.colored_label(
                                col,
                                format!("✓ You're up to date (v{current_version})."),
                            );
                        }
                        UpdateCheckResult::NoReleasesYet => {
                            ui.horizontal_wrapped(|ui| {
                                ui.weak("No published releases found on GitHub yet.");
                                if ui.link("Releases page").clicked() {
                                    open_url_in_browser(GITHUB_RELEASES_PAGE_URL);
                                }
                            });
                        }
                        UpdateCheckResult::Error(err) => {
                            ui.colored_label(egui::Color32::from_rgb(205, 70, 55), err);
                        }
                    }
                }

                if let Some(err) = &download_err {
                    ui.add_space(4.0);
                    ui.colored_label(egui::Color32::from_rgb(205, 70, 55), err);
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Contact the Developer")
                                    .color(egui::Color32::WHITE),
                            )
                            .fill(egui::Color32::from_rgb(34, 118, 210)),
                        )
                        .on_hover_text(GITHUB_PROFILE_URL)
                        .clicked()
                    {
                        open_url_in_browser(GITHUB_PROFILE_URL);
                    }
                    if ui.button("Close").clicked() {
                        close_clicked = true;
                    }
                });
            });

        if trigger_check {
            self.start_update_check(ctx, false);
        }
        if let Some(info) = trigger_download {
            self.start_update_download(ctx, info);
        }
        if let Some((info, path)) = trigger_install_ready {
            self.show_about_modal = false;
            self.apply_or_warn_for_update(ctx, info, path);
        }
        if close_clicked || !open {
            self.show_about_modal = false;
        }
    }

    fn show_text_color_picker_modal(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.text_color_modal.as_mut() else {
            return;
        };
        let title = match modal.target {
            TextColorPickTarget::Text => "Custom Text Color (RGB)",
            TextColorPickTarget::Highlight => "Custom Highlight Color (RGB)",
        };
        let target = modal.target;
        let orig_preview = modal.original_rgb.unwrap_or([255, 255, 255]);
        let mut open = true;
        let mut apply = false;
        let mut cancel = false;
        let mut pick_pdf = false;
        let mut new_rgb = modal.working_rgb;
        let mut rgb_changed = false;

        egui::Window::new(title)
            .id(egui::Id::unique("lipi_custom_text_color_modal"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .fixed_size(egui::vec2(290.0, 0.0))
            .show(ctx, |ui| {
                // Full interactive 2D RGB/HSV color picker screen (never closes on click!).
                let mut color32 = egui::Color32::from_rgb(new_rgb[0], new_rgb[1], new_rgb[2]);
                if egui::color_picker::color_picker_color32(
                    ui,
                    &mut color32,
                    egui::color_picker::Alpha::Opaque,
                ) {
                    new_rgb = [color32.r(), color32.g(), color32.b()];
                    modal.hex_input = format_hex_rgb(new_rgb);
                    rgb_changed = true;
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("R");
                    rgb_changed |= ui
                        .add(egui::DragValue::new(&mut new_rgb[0]).range(0..=255))
                        .changed();
                    ui.label("G");
                    rgb_changed |= ui
                        .add(egui::DragValue::new(&mut new_rgb[1]).range(0..=255))
                        .changed();
                    ui.label("B");
                    rgb_changed |= ui
                        .add(egui::DragValue::new(&mut new_rgb[2]).range(0..=255))
                        .changed();
                    if rgb_changed {
                        modal.hex_input = format_hex_rgb(new_rgb);
                    }
                });

                ui.horizontal(|ui| {
                    ui.label("Hex:");
                    let hex_resp = ui.add(
                        egui::TextEdit::singleline(&mut modal.hex_input).desired_width(82.0),
                    );
                    if hex_resp.changed()
                        && let Some(parsed) = parse_hex_rgb(&modal.hex_input)
                    {
                        new_rgb = parsed;
                        rgb_changed = true;
                    }
                    // Before / After swatches
                    let (old_r, _) = ui.allocate_exact_size(egui::vec2(28.0, 20.0), egui::Sense::hover());
                    ui.painter().rect_filled(
                        old_r,
                        egui::CornerRadius::same(2),
                        egui::Color32::from_rgb(orig_preview[0], orig_preview[1], orig_preview[2]),
                    );
                    ui.painter().rect_stroke(
                        old_r,
                        egui::CornerRadius::same(2),
                        egui::Stroke::new(0.8, egui::Color32::GRAY),
                        egui::StrokeKind::Inside,
                    );
                    ui.label("→");
                    let (new_r, _) = ui.allocate_exact_size(egui::vec2(28.0, 20.0), egui::Sense::hover());
                    ui.painter().rect_filled(
                        new_r,
                        egui::CornerRadius::same(2),
                        egui::Color32::from_rgb(new_rgb[0], new_rgb[1], new_rgb[2]),
                    );
                    ui.painter().rect_stroke(
                        new_r,
                        egui::CornerRadius::same(2),
                        egui::Stroke::new(0.8, egui::Color32::GRAY),
                        egui::StrokeKind::Inside,
                    );
                });

                ui.add_space(6.0);
                if icon_button(ui, true, IconKind::Eyedropper, "Pick Color from PDF").clicked() {
                    pick_pdf = true;
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("Apply").color(egui::Color32::WHITE),
                            )
                            .fill(egui::Color32::from_rgb(34, 118, 210)),
                        )
                        .clicked()
                    {
                        apply = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });

        if rgb_changed {
            modal.working_rgb = new_rgb;
            self.apply_picked_text_color(target, new_rgb);
        }
        if pick_pdf {
            self.start_text_color_pick(target);
        } else if apply {
            self.apply_picked_text_color(target, new_rgb);
            self.text_color_modal = None;
        } else if cancel || !open {
            self.cancel_text_color_modal();
        }
    }

    fn show_image_based_modal(&mut self, ctx: &egui::Context) {
        if !self.image_based_notice {
            return;
        }
        let mut open = self.image_based_notice;
        let mut ok = false;
        egui::Window::new("Image-Based PDF Detected")
            .id(egui::Id::unique("lipi_image_based_pdf_modal"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .fixed_size(egui::vec2(390.0, 0.0))
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.strong("This PDF file is image-based.");
                ui.add_space(4.0);
                ui.label(
                    "No editable text was found on this page. You can still use Add Text, Highlight, Insert Image, Color Brush, Clone Brush, or Eraser.",
                );
                ui.add_space(10.0);
                if ui.button("OK").clicked() {
                    ok = true;
                }
            });
        if ok || !open {
            self.image_based_notice = false;
        }
    }

    fn show_missing_font_modal(&mut self, ctx: &egui::Context) {
        let mut finished_install: Option<InstallResult> = None;
        if let Some(modal) = self.missing_font_modal.as_mut() {
            if let FontSearchTask::Searching(rx) = &modal.search
                && let Ok(outcome) = rx.try_recv()
            {
                modal.search = FontSearchTask::Done(outcome);
            }
            if let FontDownloadTask::Working(rx) = &modal.download
                && let Ok(res) = rx.try_recv()
            {
                match res {
                    Ok(installed) => finished_install = Some(installed),
                    Err(err) => modal.download = FontDownloadTask::Error(err),
                }
            }
        }
        if let Some(installed) = finished_install {
            self.finish_font_install(ctx, installed);
            return;
        }

        let Some(modal) = self.missing_font_modal.as_ref() else {
            return;
        };
        let req = modal.pending_run.requested_font.clone();
        let search_state = match &modal.search {
            FontSearchTask::Idle => 0,
            FontSearchTask::Searching(_) => 1,
            FontSearchTask::Done(_) => 2,
        };
        let search_outcome = match &modal.search {
            FontSearchTask::Done(o) => Some(o.clone()),
            _ => None,
        };
        let dl_state = match &modal.download {
            FontDownloadTask::Idle => None,
            FontDownloadTask::Working(_) => Some((true, String::new())),
            FontDownloadTask::Error(e) => Some((false, e.clone())),
        };

        let mut open = true;
        let mut start_search = false;
        let mut start_dl: Option<(String, InstallTarget)> = None;
        let mut browse_local = false;
        let mut cancel = false;

        egui::Window::new("Font Not Available in System")
            .id(egui::Id::unique("lipi_missing_font_modal"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .fixed_size(egui::vec2(460.0, 0.0))
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.strong(format!(
                    "The font '{}' is not available in your system.",
                    req.display_name()
                ));
                ui.weak(format!("PDF font name: {}", req.raw_pdf_name));
                ui.add_space(6.0);
                ui.label(
                    "Do you want to search and download this font? You can install it to Windows Fonts or use it in Lipi's local font cache.",
                );
                ui.add_space(8.0);

                match search_state {
                    0 => {
                        let links = fallback_search_links(&req);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Search & Download Font")
                                            .color(egui::Color32::WHITE)
                                            .strong(),
                                    )
                                    .fill(egui::Color32::from_rgb(34, 118, 210)),
                                )
                                .clicked()
                            {
                                start_search = true;
                            }
                            if ui.button("Browse Local Font (.ttf / .otf)...").clicked() {
                                browse_local = true;
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.weak("Quick links:");
                            for (label, url) in links {
                                if ui.link(label).clicked() {
                                    open_url_in_browser(&url);
                                }
                            }
                        });
                    }
                    1 => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(format!("Searching for '{}'...", req.family_guess));
                        });
                    }
                    _ => {
                        if let Some(outcome) = search_outcome {
                            match outcome {
                                FontSearchOutcome::DirectDownload {
                                    family,
                                    variant_label,
                                    download_url,
                                    source_page_url,
                                    extra_links,
                                } => {
                                    egui::Frame::new()
                                        .fill(if self.is_dark_mode {
                                            egui::Color32::from_rgb(38, 46, 56)
                                        } else {
                                            egui::Color32::from_rgb(236, 245, 255)
                                        })
                                        .corner_radius(egui::CornerRadius::same(4))
                                        .inner_margin(egui::Margin::same(8))
                                        .show(ui, |ui| {
                                            ui.strong(format!(
                                                "Found: {family} ({variant_label})"
                                            ));
                                            ui.horizontal_wrapped(|ui| {
                                                if ui.link("Font Page").clicked() {
                                                    open_url_in_browser(&source_page_url);
                                                }
                                                if ui.link("Direct .ttf Download Link").clicked() {
                                                    open_url_in_browser(&download_url);
                                                }
                                            });
                                        });
                                    ui.add_space(6.0);
                                    let busy = dl_state.as_ref().is_some_and(|(w, _)| *w);
                                    ui.horizontal_wrapped(|ui| {
                                        if ui
                                            .add_enabled(
                                                !busy,
                                                egui::Button::new(
                                                    egui::RichText::new(
                                                        "Download & Install (Windows Fonts)",
                                                    )
                                                    .color(egui::Color32::WHITE)
                                                    .strong(),
                                                )
                                                .fill(egui::Color32::from_rgb(34, 118, 210)),
                                            )
                                            .clicked()
                                        {
                                            start_dl = Some((
                                                download_url.clone(),
                                                InstallTarget::WindowsUser,
                                            ));
                                        }
                                        if ui
                                            .add_enabled(
                                                !busy,
                                                egui::Button::new("Install All Users (Admin)"),
                                            )
                                            .clicked()
                                        {
                                            start_dl = Some((
                                                download_url.clone(),
                                                InstallTarget::WindowsSystem,
                                            ));
                                        }
                                        if ui
                                            .add_enabled(
                                                !busy,
                                                egui::Button::new("Use in App Cache Only"),
                                            )
                                            .clicked()
                                        {
                                            start_dl = Some((
                                                download_url.clone(),
                                                InstallTarget::AppLocalCache,
                                            ));
                                        }
                                    });
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.weak("More sources:");
                                        for (label, url) in extra_links {
                                            if ui.link(label).clicked() {
                                                open_url_in_browser(&url);
                                            }
                                        }
                                    });
                                }
                                FontSearchOutcome::LinksOnly { reason, links } => {
                                    ui.label(reason);
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        for (label, url) in links {
                                            if ui.link(label).clicked() {
                                                open_url_in_browser(&url);
                                            }
                                        }
                                    });
                                    ui.add_space(6.0);
                                    if ui.button("Browse Local Font (.ttf / .otf)...").clicked() {
                                        browse_local = true;
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some((working, err)) = dl_state {
                    ui.add_space(6.0);
                    if working {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Downloading and installing font...");
                        });
                    } else if !err.is_empty() {
                        ui.colored_label(egui::Color32::from_rgb(220, 65, 65), err);
                    }
                }

                ui.add_space(8.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });

        if start_search {
            self.start_font_search(ctx);
        } else if let Some((url, target)) = start_dl {
            self.start_font_download(ctx, url, target);
        } else if browse_local {
            self.browse_local_font_for_modal(ctx);
        } else if cancel || !open {
            self.missing_font_modal = None;
        }
    }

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

    fn trigger_select_view_with_ocr(&mut self, ctx: &egui::Context) {
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        if self.search_cache.ocr_completed {
            self.set_status(
                "Text ready — drag across text to select & press Ctrl+C to copy (read-only OCR)",
                false,
            );
            return;
        }
        if self.ocr_modal.is_some() {
            return;
        }
        match inspect_document_text(doc) {
            TextInspectResult::HasText(pages) => {
                self.search_cache.pages = pages;
                self.search_cache.has_ocr_data = false;
                self.search_cache.index_generation =
                    self.search_cache.index_generation.wrapping_add(1);
                self.set_status(
                    "Select/Apply — drag across text to select & press Ctrl+C to copy",
                    false,
                );
            }
            TextInspectResult::ImageBased => {
                let total_pages = doc.page_count();
                let bytes = Arc::clone(doc.raw_bytes());
                let pw = doc.render_password().map(str::to_string);
                let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let rx = spawn_ocr_index_job(
                    ctx.clone(),
                    bytes,
                    pw,
                    total_pages,
                    Arc::clone(&cancel),
                );
                self.search_cache.clear();
                self.ocr_selection = None;
                self.ocr_modal = Some(OcrModalState {
                    current_page: 1,
                    total_pages: total_pages.max(1),
                    rx,
                    cancel,
                    error: None,
                    on_complete: OcrCompletionAction::EnableSelectView,
                });
            }
            TextInspectResult::Empty => {}
        }
    }

    fn trigger_edit_text_with_ocr(&mut self, ctx: &egui::Context) {
        self.ensure_font_index();
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        if self.search_cache.ocr_completed {
            self.set_status(
                "OCR ready — drag across text to select & press Ctrl+C to copy",
                false,
            );
            return;
        }
        if self.ocr_modal.is_some() {
            return;
        }
        match inspect_document_text(doc) {
            TextInspectResult::HasText(pages) => {
                self.search_cache.pages = pages;
                self.search_cache.has_ocr_data = false;
                self.search_cache.index_generation =
                    self.search_cache.index_generation.wrapping_add(1);
                self.refresh_page_text_cache(false);
            }
            TextInspectResult::ImageBased => {
                let total_pages = doc.page_count();
                let bytes = Arc::clone(doc.raw_bytes());
                let pw = doc.render_password().map(str::to_string);
                let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let rx = spawn_ocr_index_job(
                    ctx.clone(),
                    bytes,
                    pw,
                    total_pages,
                    Arc::clone(&cancel),
                );
                self.search_cache.clear();
                self.ocr_selection = None;
                self.ocr_modal = Some(OcrModalState {
                    current_page: 1,
                    total_pages: total_pages.max(1),
                    rx,
                    cancel,
                    error: None,
                    on_complete: OcrCompletionAction::EnableEditText,
                });
            }
            TextInspectResult::Empty => {
                self.refresh_page_text_cache(false);
            }
        }
    }

    fn copy_ocr_selection(&mut self) {
        let Some(sel) = self.ocr_selection else {
            return;
        };
        let Some(page) = self.search_cache.pages.get(&sel.page_index) else {
            return;
        };
        let text = text_selection_string(page, sel.anchor, sel.end);
        if text.is_empty() {
            return;
        }
        let char_count = text.chars().count();
        match arboard::Clipboard::new().and_then(|mut cb| cb.set_text(text)) {
            Ok(()) => {
                self.set_status(format!("Copied {char_count} character(s) to clipboard"), false);
            }
            Err(err) => {
                self.set_status(format!("Failed to copy text: {err}"), true);
            }
        }
    }

    fn handle_ocr_text_selection(
        &mut self,
        ctx: &egui::Context,
        _painter: &egui::Painter,
        _page_origin: egui::Pos2,
        pt: egui::Pos2,
        primary_pressed: bool,
        primary_down: bool,
    ) {
        let cur_page = self.current_page;
        let Some(txt_page) = self.search_cache.pages.get(&cur_page) else {
            return;
        };
        if txt_page.spans.is_empty() {
            return;
        }
        let hit_cursor = cursor_pos_at(txt_page, [pt.x, pt.y]);
        if hit_cursor.is_some() {
            ctx.set_cursor_icon(egui::CursorIcon::Text);
        }

        let double_clicked = ctx.input(|i| {
            i.pointer
                .button_double_clicked(egui::PointerButton::Primary)
        });
        if double_clicked
            && let Some(cp) = hit_cursor
            && let Some(span) = txt_page.spans.get(cp.span_idx)
        {
            // Double-click selects the entire clicked span/word cleanly.
            let len = span.raw_text.chars().count();
            self.ocr_selection = Some(OcrTextSelection {
                page_index: cur_page,
                anchor: TextCursorPos {
                    span_idx: cp.span_idx,
                    char_idx: 0,
                },
                end: TextCursorPos {
                    span_idx: cp.span_idx,
                    char_idx: len,
                },
                dragging: false,
            });
            return;
        }

        if primary_pressed {
            if let Some(start) = hit_cursor {
                self.ocr_selection = Some(OcrTextSelection {
                    page_index: cur_page,
                    anchor: start,
                    end: start,
                    dragging: true,
                });
            } else {
                self.ocr_selection = None;
            }
        } else if primary_down
            && let Some(sel) = self.ocr_selection.as_mut()
            && sel.dragging
            && sel.page_index == cur_page
            && let Some(end) = nearest_cursor_pos(txt_page, [pt.x, pt.y])
        {
            sel.end = end;
            ctx.set_cursor_icon(egui::CursorIcon::Text);
        } else if !primary_down
            && let Some(sel) = self.ocr_selection.as_mut()
            && sel.dragging
        {
            sel.dragging = false;
            if sel.anchor == sel.end {
                // Single click without drag clears an empty caret selection.
                self.ocr_selection = None;
            } else {
                let text = text_selection_string(txt_page, sel.anchor, sel.end);
                let chars = text.chars().count();
                let ro_tag = if txt_page.from_ocr {
                    " (Read-only OCR)"
                } else {
                    ""
                };
                self.set_status(
                    format!("Selected {chars} character(s) — press Ctrl+C or click Copy{ro_tag}"),
                    false,
                );
            }
        }
    }

    fn cancel_ocr_modal_if_open(&mut self) {
        if let Some(ocr) = self.ocr_modal.take() {
            ocr.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            self.search_cache.clear();
            self.set_status("Cancelled OCR indexing", false);
        }
    }

    fn trigger_search(&mut self, ctx: &egui::Context) {
        let Some(doc) = self.doc.as_ref() else {
            self.set_status("Open a PDF first to search", false);
            return;
        };

        // If OCR was already completed in this session for this PDF, reuse the cached OCR index
        // (and fold in any live Lipi text annotations immediately).
        if self.search_cache.ocr_completed {
            self.search_bar.open = true;
            self.search_bar.focus_requested = true;
            self.search_bar.last_index_generation = u64::MAX;
            return;
        }

        // If OCR is already running for this PDF, simply keep showing its progress dialog.
        if self.ocr_modal.is_some() {
            return;
        }

        // Inspect all pages for extractable text (including invisible OCR layers and live edits).
        match inspect_document_text(doc) {
            TextInspectResult::HasText(pages) => {
                self.search_cache.pages = pages;
                self.search_cache.has_ocr_data = false;
                self.search_cache.index_generation =
                    self.search_cache.index_generation.wrapping_add(1);
                self.search_bar.open = true;
                self.search_bar.focus_requested = true;
                self.search_bar.last_index_generation = u64::MAX;
            }
            TextInspectResult::ImageBased => {
                let total_pages = doc.page_count();
                let bytes = Arc::clone(doc.raw_bytes());
                let pw = doc.render_password().map(str::to_string);
                let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let rx = spawn_ocr_index_job(
                    ctx.clone(),
                    bytes,
                    pw,
                    total_pages,
                    Arc::clone(&cancel),
                );
                self.search_cache.clear();
                self.ocr_modal = Some(OcrModalState {
                    current_page: 1,
                    total_pages: total_pages.max(1),
                    rx,
                    cancel,
                    error: None,
                    on_complete: OcrCompletionAction::OpenSearch,
                });
            }
            TextInspectResult::Empty => {
                self.search_cache.clear();
                self.search_bar.open = true;
                self.search_bar.focus_requested = true;
                self.search_bar.last_index_generation = u64::MAX;
            }
        }
    }

    fn poll_and_show_ocr_modal(&mut self, ctx: &egui::Context) {
        let Some(mut modal) = self.ocr_modal.take() else {
            return;
        };

        let mut finished = false;
        let mut cancelled = false;
        while let Ok(ev) = modal.rx.try_recv() {
            match ev {
                OcrJobEvent::Progress {
                    current_page,
                    total_pages,
                } => {
                    modal.current_page = current_page;
                    modal.total_pages = total_pages.max(1);
                }
                OcrJobEvent::PageIndexed { page_index, data } => {
                    self.search_cache.insert_page(page_index, data);
                }
                OcrJobEvent::Finished { total_words } => {
                    self.search_cache.ocr_completed = true;
                    self.search_cache.index_generation =
                        self.search_cache.index_generation.wrapping_add(1);
                    self.set_status(
                        format!(
                            "OCR complete — indexed {total_words} words across {} pages",
                            modal.total_pages
                        ),
                        false,
                    );
                    finished = true;
                    break;
                }
                OcrJobEvent::Cancelled => {
                    cancelled = true;
                    break;
                }
                OcrJobEvent::Error(err) => {
                    modal.error = Some(err);
                    break;
                }
            }
        }

        if finished {
            match modal.on_complete {
                OcrCompletionAction::OpenSearch => {
                    self.search_bar.open = true;
                    self.search_bar.focus_requested = true;
                    self.search_bar.last_index_generation = u64::MAX;
                }
                OcrCompletionAction::EnableEditText => {
                    self.tool = ToolMode::EditText;
                    self.set_status(
                        "OCR complete — drag across text to select & press Ctrl+C to copy (read-only OCR)",
                        false,
                    );
                }
                OcrCompletionAction::EnableSelectView => {
                    self.tool = ToolMode::Select;
                    self.set_status(
                        "OCR complete — drag across text to select & press Ctrl+C to copy (read-only OCR)",
                        false,
                    );
                }
            }
            return;
        }
        if cancelled {
            self.search_cache.clear();
            self.set_status("Cancelled OCR indexing", false);
            return;
        }

        let dark = self.is_dark_mode;
        let (bg_fill, border_col, title_col, body_col) = if dark {
            (
                egui::Color32::from_rgb(40, 44, 52),
                egui::Color32::from_rgb(78, 86, 100),
                egui::Color32::from_rgb(242, 246, 252),
                egui::Color32::from_rgb(212, 218, 228),
            )
        } else {
            (
                egui::Color32::from_rgb(250, 251, 253),
                egui::Color32::from_rgb(200, 208, 220),
                egui::Color32::from_rgb(24, 28, 36),
                egui::Color32::from_rgb(56, 62, 74),
            )
        };

        let backdrop = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::unique("lipi_ocr_modal_backdrop"),
        ));
        backdrop.rect_filled(
            ctx.content_rect(),
            egui::CornerRadius::ZERO,
            egui::Color32::from_black_alpha(if dark { 125 } else { 70 }),
        );

        let mut cancel_clicked = false;
        let mut close_err_clicked = false;
        let has_err = modal.error.is_some();

        egui::Area::new(egui::Id::unique("lipi_ocr_progress_modal"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(bg_fill)
                    .stroke(egui::Stroke::new(1.0, border_col))
                    .corner_radius(egui::CornerRadius::same(10))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 2,
                        color: egui::Color32::from_black_alpha(if dark { 120 } else { 52 }),
                    })
                    .inner_margin(egui::Margin::symmetric(22, 18))
                    .show(ui, |ui| {
                        ui.set_width(430.0);
                        ui.horizontal(|ui| {
                            if !has_err {
                                ui.spinner();
                            }
                            ui.label(
                                egui::RichText::new("Reading Scanned PDF (Offline OCR)")
                                    .size(16.0)
                                    .strong()
                                    .color(title_col),
                            );
                        });
                        ui.add_space(10.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(
                                    "This PDF file is image-based. Please wait until all text is read by this app's OCR engine from the PDF.",
                                )
                                .size(13.0)
                                .color(body_col),
                            )
                            .wrap(),
                        );
                        ui.add_space(12.0);
                        if let Some(err) = &modal.error {
                            ui.colored_label(egui::Color32::from_rgb(215, 78, 60), err);
                            ui.add_space(12.0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("Close").clicked() {
                                    close_err_clicked = true;
                                }
                            });
                        } else {
                            let frac = ((modal.current_page.saturating_sub(1)) as f32
                                / modal.total_pages.max(1) as f32)
                                .clamp(0.0, 1.0);
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .text(format!(
                                        "Reading page {} of {}...",
                                        modal.current_page, modal.total_pages
                                    ))
                                    .animate(true),
                            );
                            ui.add_space(14.0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new("Cancel")
                                            .min_size(egui::vec2(88.0, 28.0)),
                                    )
                                    .clicked()
                                {
                                    cancel_clicked = true;
                                }
                            });
                        }
                    });
            });

        if cancel_clicked {
            modal
                .cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.search_cache.clear();
            self.set_status("Cancelled OCR indexing", false);
        } else if close_err_clicked {
            self.search_cache.clear();
        } else {
            self.ocr_modal = Some(modal);
        }
    }

    fn show_search_overlay(&mut self, ctx: &egui::Context) {
        if !self.search_bar.open || self.doc.is_none() {
            return;
        }
        let page_count = self.doc.as_ref().map_or(0, PdfDoc::page_count);
        let dark = self.is_dark_mode;
        let (bg_fill, border_col, text_col, muted_col, no_match_col) = if dark {
            (
                egui::Color32::from_rgb(40, 44, 52),
                egui::Color32::from_rgb(82, 90, 106),
                egui::Color32::from_rgb(240, 244, 250),
                egui::Color32::from_rgb(168, 176, 190),
                egui::Color32::from_rgb(242, 118, 102),
            )
        } else {
            (
                egui::Color32::from_rgb(252, 253, 255),
                egui::Color32::from_rgb(196, 204, 216),
                egui::Color32::from_rgb(24, 28, 36),
                egui::Color32::from_rgb(102, 110, 124),
                egui::Color32::from_rgb(196, 46, 36),
            )
        };

        let mut close = false;
        let mut step_dir: isize = 0;

        egui::Area::new(egui::Id::unique("lipi_search_overlay"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-18.0, 82.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(bg_fill)
                    .stroke(egui::Stroke::new(1.0, border_col))
                    .corner_radius(egui::CornerRadius::same(8))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 4],
                        blur: 14,
                        spread: 1,
                        color: egui::Color32::from_black_alpha(if dark { 110 } else { 42 }),
                    })
                    .inner_margin(egui::Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (irec, _) =
                                ui.allocate_exact_size(egui::vec2(16.0, 16.0), egui::Sense::hover());
                            crate::icons::paint_icon(
                                ui.painter(),
                                irec,
                                IconKind::Search,
                                muted_col,
                                dark,
                            );
                            let input_resp = ui.add(
                                egui::TextEdit::singleline(&mut self.search_bar.query)
                                    .id(egui::Id::unique("lipi_search_input"))
                                    .hint_text("Find in PDF...")
                                    .desired_width(180.0),
                            );
                            if self.search_bar.focus_requested {
                                input_resp.request_focus();
                                self.search_bar.focus_requested = false;
                            }
                            if input_resp.has_focus() {
                                let (enter, shift) = ctx.input(|i| {
                                    (i.key_pressed(egui::Key::Enter), i.modifiers.shift)
                                });
                                if enter {
                                    step_dir = if shift { -1 } else { 1 };
                                }
                            }

                            if self.search_cache.has_ocr_data {
                                ui.label(
                                    egui::RichText::new("OCR")
                                        .size(10.0)
                                        .strong()
                                        .color(egui::Color32::from_rgb(34, 138, 72)),
                                )
                                .on_hover_text("Results indexed via offline Windows OCR");
                            }

                            let query_non_empty = !self.search_bar.query.trim().is_empty();
                            let total = self.search_bar.matches.len();
                            let counter_text = if !query_non_empty {
                                String::new()
                            } else if total == 0 {
                                "0 of 0".to_string()
                            } else {
                                let idx = self.search_bar.current_match.unwrap_or(0) + 1;
                                format!("{idx} of {total}")
                            };
                            if !counter_text.is_empty() {
                                ui.label(
                                    egui::RichText::new(counter_text)
                                        .size(12.0)
                                        .color(if total == 0 { no_match_col } else { text_col }),
                                );
                            }

                            ui.separator();
                            if ui
                                .add_enabled(total > 0, egui::Button::new("‹ Prev").small())
                                .on_hover_text("Previous match (Shift+Enter)")
                                .clicked()
                            {
                                step_dir = -1;
                            }
                            if ui
                                .add_enabled(total > 0, egui::Button::new("Next ›").small())
                                .on_hover_text("Next match (Enter)")
                                .clicked()
                            {
                                step_dir = 1;
                            }
                            if ui
                                .add(egui::Button::new("✕").small())
                                .on_hover_text("Close search (Esc)")
                                .clicked()
                            {
                                close = true;
                            }
                        });
                    });
            });

        if close {
            self.search_bar.reset();
            self.pending_scroll_to_match = false;
            return;
        }

        // Re-run case-insensitive search whenever the query or underlying index changes.
        let need_research = self.search_bar.query != self.search_bar.last_query
            || self.search_bar.last_index_generation != self.search_cache.index_generation;
        if need_research {
            self.search_bar.last_query = self.search_bar.query.clone();
            self.search_bar.last_index_generation = self.search_cache.index_generation;

            let q_trimmed = self.search_bar.query.trim().to_string();
            if q_trimmed.is_empty() {
                self.search_bar.matches.clear();
                self.search_bar.current_match = None;
                self.pending_scroll_to_match = false;
            } else {
                // Fold in live Lipi-added/edited text on OCR-indexed docs so user notes remain searchable.
                let mut matches = Vec::new();
                if self.search_cache.ocr_completed {
                    let q_lower = q_trimmed.to_lowercase();
                    for page_idx in 0..page_count {
                        let base = self.search_cache.pages.get(&page_idx);
                        let anns = self
                            .doc
                            .as_ref()
                            .map(|d| d.annotations_for_page(page_idx))
                            .unwrap_or_default();
                        if let Some(b) = base {
                            let merged = if anns.is_empty() {
                                b.clone()
                            } else {
                                merge_live_annotations_into_search_data(b, &anns)
                            };
                            crate::ocr_search::find_matches_in_page(
                                page_idx,
                                &merged,
                                &q_lower,
                                &mut matches,
                            );
                        }
                    }
                } else {
                    matches = self.search_cache.search(&q_trimmed, page_count);
                }

                self.search_bar.matches = matches;
                if self.search_bar.matches.is_empty() {
                    self.search_bar.current_match = None;
                    self.pending_scroll_to_match = false;
                } else {
                    // Prefer the first match on the current page; otherwise jump to match #1.
                    let preferred = self
                        .search_bar
                        .matches
                        .iter()
                        .position(|m| m.page_index == self.current_page)
                        .unwrap_or(0);
                    self.search_bar.current_match = Some(preferred);
                    let target_page = self.search_bar.matches[preferred].page_index;
                    if target_page != self.current_page {
                        self.go_to_page(target_page);
                    }
                    self.pending_scroll_to_match = true;
                }
            }
        } else if step_dir != 0 && !self.search_bar.matches.is_empty() {
            let total = self.search_bar.matches.len() as isize;
            let cur = self.search_bar.current_match.unwrap_or(0) as isize;
            let next = (cur + step_dir).rem_euclid(total) as usize;
            self.search_bar.current_match = Some(next);
            let target_page = self.search_bar.matches[next].page_index;
            if target_page != self.current_page {
                self.go_to_page(target_page);
            }
            self.pending_scroll_to_match = true;
        }
    }

    fn open_compress_modal(&mut self) {
        if self.doc.is_none() {
            return;
        }
        if self.active_text_edit.is_some() {
            self.commit_active_text_edit();
        }
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let bytes = match doc.build_baked_pdf_bytes(self.bake_verified_sigs_on_save) {
            Ok(b) => Arc::new(b),
            Err(err) => {
                self.set_status(format!("Failed to prepare PDF for compression: {err}"), true);
                return;
            }
        };
        let page_count = doc.page_count();
        self.compress_modal = Some(CompressModalState::new(
            doc.file_name(),
            doc.path().cloned(),
            bytes,
            None,
            page_count,
            self.current_page,
        ));
    }

    fn show_compress_modal(&mut self, ctx: &egui::Context) {
        let Some(mut modal) = self.compress_modal.take() else {
            return;
        };

        // 1. Poll live preview result.
        if let Some(rx) = &modal.preview_rx
            && let Ok(res) = rx.try_recv()
        {
            if res.generation == modal.preview_generation {
                modal.preview_rx = None;
                if let Some(err) = res.error {
                    modal.preview_error = Some(err);
                } else {
                    modal.preview_error = None;
                    modal.estimated_bytes = Some(res.estimated_total_bytes);
                    modal.before_tex = Some(ctx.load_texture(
                        "lipi_compress_before",
                        res.before_image,
                        egui::TextureOptions::LINEAR,
                    ));
                    modal.after_tex = Some(ctx.load_texture(
                        "lipi_compress_after",
                        res.after_image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            } else {
                // Ignore stale preview result from older slider position.
                modal.preview_rx = None;
            }
        }

        // 2. Poll active full-PDF compression job events.
        let mut finished_open_path: Option<PathBuf> = None;
        let mut finished_summary: Option<String> = None;
        if let Some(rx) = &modal.job_rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    CompressJobEvent::Progress { done, total } => {
                        modal.job_progress = (done, total);
                    }
                    CompressJobEvent::Finished {
                        output_path,
                        original_bytes,
                        compressed_bytes,
                    } => {
                        let out_name = output_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| output_path.display().to_string());
                        let pct = if original_bytes > 0 {
                            (1.0 - compressed_bytes as f64 / original_bytes as f64) * 100.0
                        } else {
                            0.0
                        };
                        let delta_txt = if pct >= 0.0 {
                            format!("-{pct:.1}%")
                        } else {
                            format!("+{:.1}%", -pct)
                        };
                        finished_summary = Some(format!(
                            "Compressed '{out_name}': {} → {} ({delta_txt})",
                            format_file_size(original_bytes),
                            format_file_size(compressed_bytes),
                        ));
                        modal.last_output_path = Some(output_path.clone());
                        modal.last_result_bytes = Some((original_bytes, compressed_bytes));
                        modal.job_rx = None;
                        modal.job_cancel = None;
                        if modal.open_after_save {
                            finished_open_path = Some(output_path);
                        }
                        break;
                    }
                    CompressJobEvent::Cancelled => {
                        modal.job_rx = None;
                        modal.job_cancel = None;
                        break;
                    }
                    CompressJobEvent::Error(err) => {
                        modal.job_error = Some(err);
                        modal.job_rx = None;
                        modal.job_cancel = None;
                        break;
                    }
                }
            }
        }

        // Kick off live preview automatically whenever page or settings change.
        if !modal.is_working()
            && modal.preview_rx.is_none()
            && modal.last_preview_settings != Some((modal.preview_page, modal.settings))
        {
            modal.preview_generation = modal.preview_generation.wrapping_add(1);
            modal.last_preview_settings = Some((modal.preview_page, modal.settings));
            modal.preview_rx = Some(spawn_compress_preview(
                ctx.clone(),
                modal.preview_generation,
                Arc::clone(&modal.source_bytes),
                modal.password.clone(),
                modal.preview_page,
                modal.page_count,
                modal.settings,
            ));
        }

        let dark = self.is_dark_mode;
        let (bg_fill, border_col, card_bg, card_border, bar_bg, text_col, muted_col) = if dark {
            (
                egui::Color32::from_rgb(38, 42, 50),
                egui::Color32::from_rgb(76, 82, 94),
                egui::Color32::from_rgb(48, 56, 68),
                egui::Color32::from_rgb(122, 134, 152),
                egui::Color32::from_rgb(44, 50, 62),
                egui::Color32::from_rgb(240, 242, 246),
                egui::Color32::from_rgb(174, 182, 196),
            )
        } else {
            (
                egui::Color32::from_rgb(248, 250, 252),
                egui::Color32::from_rgb(205, 212, 222),
                egui::Color32::from_rgb(236, 241, 248),
                egui::Color32::from_rgb(156, 168, 186),
                egui::Color32::from_rgb(238, 242, 248),
                egui::Color32::from_rgb(28, 32, 40),
                egui::Color32::from_rgb(94, 102, 116),
            )
        };
        let orange = egui::Color32::from_rgb(228, 136, 18);
        let orange_hover = egui::Color32::from_rgb(244, 152, 34);

        let backdrop = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::unique("lipi_compress_modal_backdrop"),
        ));
        backdrop.rect_filled(
            ctx.content_rect(),
            egui::CornerRadius::ZERO,
            egui::Color32::from_black_alpha(if dark { 135 } else { 78 }),
        );

        let mut close_modal = false;
        let mut start_compress_custom = false;
        let mut start_compress_default = false;
        let mut open_result_path: Option<PathBuf> = None;
        let is_working = modal.is_working();
        if !is_working && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close_modal = true;
        }

        egui::Area::new(egui::Id::unique("lipi_compress_modal"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(bg_fill)
                    .stroke(egui::Stroke::new(1.0, border_col))
                    .corner_radius(egui::CornerRadius::same(12))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 10],
                        blur: 28,
                        spread: 2,
                        color: egui::Color32::from_black_alpha(if dark { 130 } else { 55 }),
                    })
                    .inner_margin(egui::Margin::symmetric(22, 18))
                    .show(ui, |ui| {
                        ui.set_width(660.0);

                        // Header row (PDF24-style centered title + close X)
                        ui.horizontal(|ui| {
                            let (irec, _) =
                                ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
                            crate::icons::paint_icon(
                                ui.painter(),
                                irec,
                                IconKind::Compress,
                                orange,
                                dark,
                            );
                            ui.label(
                                egui::RichText::new("Compress PDF")
                                    .size(20.0)
                                    .strong()
                                    .color(text_col),
                            );
                            ui.label(
                                egui::RichText::new("· 100% offline, local processing")
                                    .size(12.0)
                                    .color(muted_col),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .add_enabled(!is_working, egui::Button::new("✕"))
                                    .on_hover_text("Close")
                                    .clicked()
                                {
                                    close_modal = true;
                                }
                            });
                        });
                        ui.label(
                            egui::RichText::new(
                                "Shrink PDF files by adjusting resolution, JPEG quality, desaturation, shadow removal, and background noise cleanup.",
                            )
                            .size(12.0)
                            .color(muted_col),
                        );

                        ui.add_space(10.0);

                        // Dashed preview box matching PDF24's clean centered card!
                        let card_resp = egui::Frame::new()
                            .fill(card_bg)
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(16, 12))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.vertical_centered(|ui| {
                                    // Top toggle row: Before / After + page switcher
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        if ui
                                            .selectable_label(!modal.show_before, "After (Preview)")
                                            .clicked()
                                        {
                                            modal.show_before = false;
                                        }
                                        if ui
                                            .selectable_label(modal.show_before, "Before (Original)")
                                            .clicked()
                                        {
                                            modal.show_before = true;
                                        }
                                        if modal.preview_rx.is_some() {
                                            ui.spinner();
                                            ui.label(
                                                egui::RichText::new("Updating preview...")
                                                    .size(11.0)
                                                    .color(muted_col),
                                            );
                                        }
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if modal.page_count > 1 {
                                                    if ui
                                                        .add_enabled(
                                                            !is_working
                                                                && modal.preview_page + 1
                                                                    < modal.page_count,
                                                            egui::Button::new("Next ›").small(),
                                                        )
                                                        .clicked()
                                                    {
                                                        modal.preview_page += 1;
                                                    }
                                                    ui.label(
                                                        egui::RichText::new(format!(
                                                            "Page {} / {}",
                                                            modal.preview_page + 1,
                                                            modal.page_count
                                                        ))
                                                        .size(11.5)
                                                        .color(text_col),
                                                    );
                                                    if ui
                                                        .add_enabled(
                                                            !is_working && modal.preview_page > 0,
                                                            egui::Button::new("‹ Prev").small(),
                                                        )
                                                        .clicked()
                                                    {
                                                        modal.preview_page -= 1;
                                                    }
                                                }
                                            },
                                        );
                                    });

                                    ui.add_space(8.0);
                                    let thumb = if modal.show_before {
                                        modal.before_tex.as_ref()
                                    } else {
                                        modal.after_tex.as_ref()
                                    };
                                    if let Some(tex) = thumb {
                                        let sz = tex.resolution_vec2();
                                        let max_h = 190.0_f32;
                                        let max_w = 280.0_f32;
                                        let scale = (max_h / sz.y.max(1.0))
                                            .min(max_w / sz.x.max(1.0))
                                            .min(1.0);
                                        let draw_sz = sz * scale;
                                        let img_resp = ui.add(
                                            egui::Image::new(tex)
                                                .fit_to_exact_size(draw_sz)
                                                .sense(egui::Sense::click()),
                                        );
                                        ui.painter().rect_stroke(
                                            img_resp.rect,
                                            egui::CornerRadius::same(2),
                                            egui::Stroke::new(1.0, border_col),
                                            egui::StrokeKind::Outside,
                                        );
                                        if img_resp
                                            .on_hover_text("Click to toggle Before / After")
                                            .clicked()
                                        {
                                            modal.show_before = !modal.show_before;
                                        }
                                    } else {
                                        let (r, _) = ui.allocate_exact_size(
                                            egui::vec2(140.0, 180.0),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(
                                            r,
                                            egui::CornerRadius::same(3),
                                            egui::Color32::WHITE,
                                        );
                                        ui.painter().rect_stroke(
                                            r,
                                            egui::CornerRadius::same(3),
                                            egui::Stroke::new(1.0, border_col),
                                            egui::StrokeKind::Inside,
                                        );
                                        ui.painter().text(
                                            r.center(),
                                            egui::Align2::CENTER_CENTER,
                                            "Rendering...",
                                            egui::FontId::proportional(11.5),
                                            egui::Color32::GRAY,
                                        );
                                    }

                                    ui.add_space(6.0);
                                    ui.label(
                                        egui::RichText::new(&modal.file_name)
                                            .size(12.0)
                                            .strong()
                                            .color(text_col),
                                    );

                                    // Size comparison badge: Original → Estimated / Actual
                                    let orig = modal.original_bytes_len();
                                    let shown_new = modal
                                        .last_result_bytes
                                        .map(|(_, c)| (c, false))
                                        .or_else(|| modal.estimated_bytes.map(|e| (e, true)));
                                    if let Some((new_b, is_est)) = shown_new {
                                        let pct = if orig > 0 {
                                            (1.0 - new_b as f64 / orig as f64) * 100.0
                                        } else {
                                            0.0
                                        };
                                        let badge_col = if pct >= 5.0 {
                                            if dark {
                                                egui::Color32::from_rgb(112, 222, 140)
                                            } else {
                                                egui::Color32::from_rgb(20, 128, 52)
                                            }
                                        } else if pct < 0.0 {
                                            egui::Color32::from_rgb(220, 110, 60)
                                        } else {
                                            muted_col
                                        };
                                        let prefix = if is_est { "~" } else { "" };
                                        let sign = if pct >= 0.0 {
                                            format!("-{pct:.0}%")
                                        } else {
                                            format!("+{:.0}%", -pct)
                                        };
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{}  →  {prefix}{}  ({sign})",
                                                format_file_size(orig),
                                                format_file_size(new_b),
                                            ))
                                            .size(12.0)
                                            .strong()
                                            .color(badge_col),
                                        );
                                    } else {
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "Original: {}",
                                                format_file_size(orig)
                                            ))
                                            .size(11.5)
                                            .color(muted_col),
                                        );
                                    }
                                    if let Some(err) = &modal.preview_error {
                                        ui.colored_label(
                                            egui::Color32::from_rgb(215, 78, 60),
                                            err,
                                        );
                                    }
                                });
                            });
                        // Crisp dashed border around the preview card matching PDF24!
                        let cr = card_resp.response.rect;
                        let dash_stroke = egui::Stroke::new(1.2, card_border);
                        let p = ui.painter();
                        for seg in [
                            (cr.left_top(), cr.right_top()),
                            (cr.right_top(), cr.right_bottom()),
                            (cr.right_bottom(), cr.left_bottom()),
                            (cr.left_bottom(), cr.left_top()),
                        ] {
                            let len = seg.0.distance(seg.1);
                            let dir = (seg.1 - seg.0) / len.max(1.0);
                            let mut d = 0.0_f32;
                            while d < len {
                                let d1 = (d + 7.0).min(len);
                                p.line_segment([seg.0 + dir * d, seg.0 + dir * d1], dash_stroke);
                                d += 12.0;
                            }
                        }

                        ui.add_space(10.0);

                        // Controls bar (PDF24 DPI + Quality + Desaturate + Shadow/Noise removal)
                        egui::Frame::new()
                            .fill(bar_bg)
                            .stroke(egui::Stroke::new(1.0, border_col))
                            .corner_radius(egui::CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add_enabled_ui(!is_working, |ui| {
                                    // Presets row
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new("Preset:")
                                                .size(11.5)
                                                .color(muted_col),
                                        );
                                        for (label, preset) in [
                                            ("Smallest", CompressSettings::smallest()),
                                            ("Balanced", CompressSettings::balanced()),
                                            ("High Quality", CompressSettings::high_quality()),
                                            ("Clean Scan", CompressSettings::clean_scan()),
                                        ] {
                                            let active = modal.settings == preset;
                                            if ui.selectable_label(active, label).clicked() {
                                                modal.settings = preset;
                                            }
                                        }
                                    });

                                    ui.add_space(6.0);

                                    // Core PDF24 row: DPI · Image quality · Desaturate · Crisp scan
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label("DPI");
                                        ui.add(
                                            egui::DragValue::new(&mut modal.settings.dpi)
                                                .range(50..=300)
                                                .speed(2),
                                        );
                                        ui.add_space(8.0);
                                        ui.label("Image quality");
                                        ui.add(
                                            egui::DragValue::new(&mut modal.settings.image_quality)
                                                .range(10..=100)
                                                .suffix("%"),
                                        );
                                        ui.add_space(10.0);
                                        ui.checkbox(&mut modal.settings.desaturate, "Desaturate (Grayscale)")
                                            .on_hover_text(
                                                "Converts pages to single-channel grayscale JPEG for dramatically smaller files",
                                            );
                                        ui.checkbox(&mut modal.settings.bw_contrast, "Crisp scan")
                                            .on_hover_text(
                                                "Smoothly darkens text and whitens paper background for scanned documents",
                                            );
                                    });

                                    ui.add_space(6.0);

                                    // Cleanup sliders: Remove shadows & Remove noise/background
                                    egui::Grid::new("lipi_compress_cleanup_grid")
                                        .num_columns(2)
                                        .spacing(egui::vec2(12.0, 6.0))
                                        .show(ui, |ui| {
                                            ui.label("Remove shadows")
                                                .on_hover_text(
                                                    "Evens out dark phone-camera shadows and gray paper edges into clean white",
                                                );
                                            let mut sh_pct = (modal.settings.remove_shadows * 100.0).round() as u8;
                                            if ui
                                                .add(
                                                    egui::Slider::new(&mut sh_pct, 0..=100)
                                                        .suffix("%"),
                                                )
                                                .changed()
                                            {
                                                modal.settings.remove_shadows = sh_pct as f32 / 100.0;
                                            }
                                            ui.end_row();

                                            ui.label("Remove noise / whiten bg")
                                                .on_hover_text(
                                                    "Edge-preserving despeckle + whitens near-white paper grain to cut file size sharply",
                                                );
                                            let mut ns_pct = (modal.settings.remove_noise * 100.0).round() as u8;
                                            if ui
                                                .add(
                                                    egui::Slider::new(&mut ns_pct, 0..=100)
                                                        .suffix("%"),
                                                )
                                                .changed()
                                            {
                                                modal.settings.remove_noise = ns_pct as f32 / 100.0;
                                            }
                                            ui.end_row();
                                        });
                                });
                            });

                        if let Some(err) = &modal.job_error {
                            ui.add_space(6.0);
                            ui.colored_label(egui::Color32::from_rgb(215, 78, 60), err);
                        }

                        if is_working {
                            ui.add_space(10.0);
                            let (done, total) = modal.job_progress;
                            let frac = if total > 0 {
                                (done as f32 / total as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .text(format!("Compressing page {done} / {total}..."))
                                    .animate(true),
                            );
                        }

                        ui.add_space(12.0);

                        // Action footer: centered big orange "Compress" pill button (PDF24 style!)
                        ui.vertical_centered(|ui| {
                            ui.horizontal(|ui| {
                                ui.add_space(ui.available_width().max(0.0) * 0.5 - 110.0);
                                if is_working {
                                    if ui
                                        .add(egui::Button::new("Cancel Compression").min_size(egui::vec2(200.0, 38.0)))
                                        .clicked()
                                        && let Some(cancel) = &modal.job_cancel
                                    {
                                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                                    }
                                } else {
                                    let btn_sz = egui::vec2(210.0, 40.0);
                                    let (rect, resp) =
                                        ui.allocate_exact_size(btn_sz, egui::Sense::click());
                                    let fill = if resp.hovered() {
                                        orange_hover
                                    } else {
                                        orange
                                    };
                                    ui.painter().rect_filled(
                                        rect,
                                        egui::CornerRadius::same(20),
                                        fill,
                                    );
                                    ui.painter().text(
                                        rect.center(),
                                        egui::Align2::CENTER_CENTER,
                                        "Compress",
                                        egui::FontId::proportional(16.5),
                                        egui::Color32::WHITE,
                                    );
                                    if resp
                                        .on_hover_text("Save a compressed copy (*-compressed.pdf)")
                                        .clicked()
                                    {
                                        start_compress_default = true;
                                    }
                                }
                            });

                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.checkbox(&mut modal.open_after_save, "Open compressed copy when done");
                                ui.separator();
                                if ui
                                    .add_enabled(!is_working, egui::Button::new("Save As...").small())
                                    .clicked()
                                {
                                    start_compress_custom = true;
                                }
                                if let Some(out) = &modal.last_output_path
                                    && !is_working
                                    && ui.small_button("Open Last Compressed Copy").clicked()
                                {
                                    open_result_path = Some(out.clone());
                                }
                            });
                        });
                    });
            });

        // Dispatch compression start (default `-compressed.pdf` or custom Save As dialog).
        if start_compress_default || start_compress_custom {
            let default_path = modal
                .source_path
                .as_deref()
                .map(compressed_copy_path)
                .unwrap_or_else(|| compressed_copy_path(Path::new(&modal.file_name)));
            let target_path = if start_compress_custom || modal.source_path.is_none() {
                let default_name = default_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "document-compressed.pdf".to_string());
                let mut dlg = rfd::FileDialog::new()
                    .set_title("Save Compressed PDF Copy")
                    .add_filter("PDF", &["pdf"])
                    .set_file_name(&default_name);
                if let Some(parent) = default_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    dlg = dlg.set_directory(parent);
                }
                dlg.save_file()
            } else {
                Some(default_path)
            };

            if let Some(out_path) = target_path {
                modal.job_error = None;
                modal.job_progress = (0, modal.page_count);
                let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                modal.job_cancel = Some(Arc::clone(&cancel));
                modal.job_rx = Some(spawn_compress_job(
                    ctx.clone(),
                    Arc::clone(&modal.source_bytes),
                    modal.password.clone(),
                    modal.settings,
                    out_path,
                    cancel,
                ));
            }
        }

        if let Some(msg) = finished_summary {
            self.set_status(msg, false);
        }

        if let Some(path) = finished_open_path.or(open_result_path) {
            self.compress_modal = None;
            self.load_from_path(&path);
        } else if close_modal {
            self.compress_modal = None;
        } else {
            self.compress_modal = Some(modal);
        }
    }

    fn unlock_active_pdf_permanently(&mut self) {
        let Some(tab_id) = self.active_tab_id else {
            return;
        };
        let Some(doc) = self.doc.as_ref() else {
            return;
        };
        let out_path = if let Some(src_path) = doc.path() {
            PdfDoc::unlocked_copy_path(src_path)
        } else {
            let default_name = PdfDoc::unlocked_copy_path(Path::new(&doc.file_name()))
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "document-unlocked.pdf".to_string());
            let Some(chosen) = rfd::FileDialog::new()
                .set_title("Save Unlocked PDF Copy")
                .add_filter("PDF", &["pdf"])
                .set_file_name(&default_name)
                .save_file()
            else {
                return;
            };
            chosen
        };

        if let Err(err) = doc.save_unlocked_copy(&out_path, self.bake_verified_sigs_on_save) {
            self.set_status(format!("Failed to unlock PDF: {err}"), true);
            return;
        }
        let out_name = out_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| out_path.display().to_string());

        // Close the currently open locked tab WITHOUT any unsaved-changes prompt because the
        // unlocked copy has already been saved cleanly to disk, then open that copy immediately.
        self.force_close_tab(tab_id);
        self.load_from_path(&out_path);
        self.set_status(
            format!("Unlocked permanently and opened '{out_name}'"),
            false,
        );
    }

    fn show_unlock_confirm_modal(&mut self, ctx: &egui::Context) {
        if !self.show_unlock_confirm {
            return;
        }
        let Some(doc) = self.doc.as_ref() else {
            self.show_unlock_confirm = false;
            return;
        };
        let src_name = doc.file_name();
        let target_name = doc
            .path()
            .map(|p| PdfDoc::unlocked_copy_path(p))
            .unwrap_or_else(|| PdfDoc::unlocked_copy_path(Path::new(&src_name)))
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document-unlocked.pdf".to_string());

        let dark = self.is_dark_mode;
        let (backdrop_alpha, bg_fill, border_col, title_col, body_col, warn_bg, warn_border) =
            if dark {
                (
                    130u8,
                    egui::Color32::from_rgb(44, 44, 46),
                    egui::Color32::from_rgb(82, 82, 86),
                    egui::Color32::from_rgb(248, 208, 102),
                    egui::Color32::from_rgb(230, 232, 236),
                    egui::Color32::from_rgb(56, 48, 30),
                    egui::Color32::from_rgb(138, 102, 32),
                )
            } else {
                (
                    75u8,
                    egui::Color32::from_rgb(250, 250, 252),
                    egui::Color32::from_rgb(205, 210, 218),
                    egui::Color32::from_rgb(160, 92, 0),
                    egui::Color32::from_rgb(38, 42, 50),
                    egui::Color32::from_rgb(255, 246, 224),
                    egui::Color32::from_rgb(222, 174, 78),
                )
            };

        let backdrop = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::unique("lipi_unlock_confirm_backdrop"),
        ));
        backdrop.rect_filled(
            ctx.content_rect(),
            egui::CornerRadius::ZERO,
            egui::Color32::from_black_alpha(backdrop_alpha),
        );

        let mut confirm = false;
        let mut cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));

        egui::Area::new(egui::Id::unique("lipi_unlock_confirm_modal"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(bg_fill)
                    .stroke(egui::Stroke::new(1.0, border_col))
                    .corner_radius(egui::CornerRadius::same(10))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 2,
                        color: egui::Color32::from_black_alpha(if dark { 120 } else { 50 }),
                    })
                    .inner_margin(egui::Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.set_width(430.0);
                        ui.horizontal(|ui| {
                            let (irec, _) =
                                ui.allocate_exact_size(egui::vec2(20.0, 20.0), egui::Sense::hover());
                            crate::icons::paint_icon(
                                ui.painter(),
                                irec,
                                IconKind::Unlock,
                                title_col,
                                dark,
                            );
                            ui.label(
                                egui::RichText::new("Unlock PDF Permanently?")
                                    .size(17.0)
                                    .strong()
                                    .color(title_col),
                            );
                        });
                        ui.add_space(10.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!(
                                    "Password protection will be permanently removed from \u{201C}{src_name}\u{201D}. Anyone with the saved copy will be able to open it without a password."
                                ))
                                .size(13.0)
                                .color(body_col),
                            )
                            .wrap(),
                        );
                        ui.add_space(10.0);
                        egui::Frame::new()
                            .fill(warn_bg)
                            .stroke(egui::Stroke::new(1.0, warn_border))
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(
                                    egui::RichText::new(format!(
                                        "Saved copy:  {target_name}"
                                    ))
                                    .size(12.5)
                                    .strong()
                                    .color(body_col),
                                );
                                ui.label(
                                    egui::RichText::new(
                                        "This locked tab will close without a warning and the unlocked copy will open immediately. Your original locked file stays untouched.",
                                    )
                                    .size(11.5)
                                    .color(body_col),
                                );
                            });
                        ui.add_space(16.0);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Yes, Unlock Permanently")
                                            .color(egui::Color32::WHITE),
                                    )
                                    .fill(egui::Color32::from_rgb(196, 118, 12)),
                                )
                                .clicked()
                            {
                                confirm = true;
                            }
                            if ui.button("Cancel").clicked() {
                                cancel = true;
                            }
                        });
                    });
            });

        if confirm {
            self.show_unlock_confirm = false;
            self.unlock_active_pdf_permanently();
        } else if cancel {
            self.show_unlock_confirm = false;
        }
    }

    fn show_close_confirm_modal(&mut self, ctx: &egui::Context) {
        let Some(state) = self.pending_close_confirm.take() else {
            return;
        };

        let dark = self.is_dark_mode;
        let (
            backdrop_alpha,
            bg_fill,
            border_col,
            divider_col,
            title_col,
            body_col,
            list_bg,
            list_border,
            close_hover_bg,
            close_border,
            pill_bg,
            pill_hover_bg,
            pill_border,
            pill_text,
            save_bg,
            save_hover_bg,
        ) = if dark {
            (
                125u8,
                egui::Color32::from_rgb(44, 44, 44),
                egui::Color32::from_rgb(78, 78, 78),
                egui::Color32::from_rgb(70, 70, 70),
                egui::Color32::from_rgb(242, 242, 242),
                egui::Color32::from_rgb(228, 228, 228),
                egui::Color32::from_rgb(36, 36, 36),
                egui::Color32::from_rgb(66, 66, 66),
                egui::Color32::from_rgb(68, 68, 68),
                egui::Color32::from_rgb(156, 156, 156),
                egui::Color32::TRANSPARENT,
                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 22),
                egui::Color32::from_rgb(158, 158, 158),
                egui::Color32::from_rgb(238, 238, 238),
                egui::Color32::from_rgb(20, 115, 230),
                egui::Color32::from_rgb(13, 102, 208),
            )
        } else {
            (
                70u8,
                egui::Color32::from_rgb(248, 249, 251),
                egui::Color32::from_rgb(205, 210, 218),
                egui::Color32::from_rgb(218, 222, 228),
                egui::Color32::from_rgb(24, 26, 30),
                egui::Color32::from_rgb(42, 46, 54),
                egui::Color32::from_rgb(238, 241, 246),
                egui::Color32::from_rgb(210, 215, 224),
                egui::Color32::from_rgb(230, 234, 240),
                egui::Color32::from_rgb(168, 174, 184),
                egui::Color32::WHITE,
                egui::Color32::from_rgb(234, 238, 244),
                egui::Color32::from_rgb(142, 148, 158),
                egui::Color32::from_rgb(30, 34, 40),
                egui::Color32::from_rgb(20, 115, 230),
                egui::Color32::from_rgb(13, 102, 208),
            )
        };

        let screen = ctx.content_rect();
        let backdrop = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::unique("lipi_close_confirm_backdrop"),
        ));
        backdrop.rect_filled(
            screen,
            egui::CornerRadius::ZERO,
            egui::Color32::from_black_alpha(backdrop_alpha),
        );

        enum ModalAction {
            None,
            Save,
            DontSave,
            Cancel,
        }
        let mut action = ModalAction::None;

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            action = ModalAction::Cancel;
        }

        let (message, files_list, save_label) = match &state {
            CloseConfirmState::SingleTab { file_name, .. } => (
                format!("Do you want to save the changes you made to \u{201C}{file_name}\u{201D} before closing?"),
                Vec::new(),
                "Save",
            ),
            CloseConfirmState::ExitApp { dirty_files } => {
                if dirty_files.len() == 1 {
                    let name = &dirty_files[0].1;
                    (
                        format!("Do you want to save the changes you made to \u{201C}{name}\u{201D} before quitting?"),
                        Vec::new(),
                        "Save",
                    )
                } else {
                    (
                        format!(
                            "Do you want to save the changes you made to these {} documents before quitting?",
                            dirty_files.len()
                        ),
                        dirty_files.iter().map(|(_, n)| n.clone()).collect(),
                        "Save All",
                    )
                }
            }
            CloseConfirmState::UpdateApp {
                info, dirty_files, ..
            } => {
                if dirty_files.len() == 1 {
                    let name = &dirty_files[0].1;
                    (
                        format!(
                            "Update v{} is ready to install and needs to restart Lipi PDF Editor. Save changes to \u{201C}{name}\u{201D} before updating?",
                            info.version
                        ),
                        Vec::new(),
                        "Save & Update",
                    )
                } else {
                    (
                        format!(
                            "Update v{} is ready to install and needs to restart Lipi PDF Editor. Save changes to these {} documents before updating?",
                            info.version,
                            dirty_files.len()
                        ),
                        dirty_files.iter().map(|(_, n)| n.clone()).collect(),
                        "Save All & Update",
                    )
                }
            }
        };

        let modal_w = 468.0_f32;
        let dialog_frame = egui::Frame::new()
            .fill(bg_fill)
            .stroke(egui::Stroke::new(1.0, border_col))
            .corner_radius(egui::CornerRadius::same(10))
            .shadow(egui::epaint::Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 2,
                color: egui::Color32::from_black_alpha(if dark { 120 } else { 50 }),
            })
            .inner_margin(egui::Margin::symmetric(20, 16));

        let draw_pill_btn = |ui: &mut egui::Ui,
                             label: &str,
                             primary: bool,
                             min_w: f32|
         -> bool {
            let font = egui::FontId::proportional(13.5);
            let galley = ui.painter().layout_no_wrap(
                label.to_string(),
                font,
                if primary { egui::Color32::WHITE } else { pill_text },
            );
            let w = (galley.size().x + 34.0).max(min_w);
            let h = 32.0;
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::click());
            let radius = egui::CornerRadius::same(16);
            if primary {
                let fill = if resp.hovered() { save_hover_bg } else { save_bg };
                ui.painter().rect_filled(rect, radius, fill);
            } else {
                let fill = if resp.hovered() { pill_hover_bg } else { pill_bg };
                ui.painter().rect_filled(rect, radius, fill);
                ui.painter().rect_stroke(
                    rect,
                    radius,
                    egui::Stroke::new(1.2, pill_border),
                    egui::StrokeKind::Inside,
                );
            }
            let text_pos = egui::pos2(
                rect.center().x - galley.size().x * 0.5,
                rect.center().y - galley.size().y * 0.5,
            );
            ui.painter().galley(
                text_pos,
                galley,
                if primary { egui::Color32::WHITE } else { pill_text },
            );
            resp.clicked()
        };

        egui::Area::new(egui::Id::unique("lipi_close_confirm_modal"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                dialog_frame.show(ui, |ui| {
                    ui.set_width(modal_w - 40.0);

                    // Header row: Bold "Unsaved changes" + rounded-square close "×" button.
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("Unsaved changes")
                                .size(17.5)
                                .strong()
                                .color(title_col),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (x_rect, x_resp) =
                                ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::click());
                            let x_radius = egui::CornerRadius::same(5);
                            if x_resp.hovered() {
                                ui.painter().rect_filled(x_rect, x_radius, close_hover_bg);
                            }
                            ui.painter().rect_stroke(
                                x_rect,
                                x_radius,
                                egui::Stroke::new(1.0, close_border),
                                egui::StrokeKind::Inside,
                            );
                            let c = x_rect.center();
                            let d = 4.2;
                            let x_stroke = egui::Stroke::new(1.3, title_col);
                            ui.painter().line_segment(
                                [egui::pos2(c.x - d, c.y - d), egui::pos2(c.x + d, c.y + d)],
                                x_stroke,
                            );
                            ui.painter().line_segment(
                                [egui::pos2(c.x + d, c.y - d), egui::pos2(c.x - d, c.y + d)],
                                x_stroke,
                            );
                            if x_resp.on_hover_text("Cancel").clicked() {
                                action = ModalAction::Cancel;
                            }
                        });
                    });

                    // Subtle horizontal divider.
                    ui.add_space(10.0);
                    let div_y = ui.cursor().top();
                    let div_rect = ui.max_rect();
                    ui.painter().line_segment(
                        [
                            egui::pos2(div_rect.left(), div_y),
                            egui::pos2(div_rect.right(), div_y),
                        ],
                        egui::Stroke::new(1.0, divider_col),
                    );
                    ui.add_space(14.0);

                    // Body message matching the clean Photoshop-style confirmation text.
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(message).size(13.5).color(body_col),
                        )
                        .wrap(),
                    );

                    if !files_list.is_empty() {
                        ui.add_space(8.0);
                        egui::Frame::new()
                            .fill(list_bg)
                            .stroke(egui::Stroke::new(1.0, list_border))
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                for name in &files_list {
                                    ui.label(
                                        egui::RichText::new(format!("•  {name}"))
                                            .size(12.5)
                                            .color(body_col),
                                    );
                                }
                            });
                    }

                    ui.add_space(20.0);

                    // Right-aligned pill buttons: [Don't Save] [Cancel] [Save]
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if draw_pill_btn(ui, save_label, true, 92.0) {
                            action = ModalAction::Save;
                        }
                        if draw_pill_btn(ui, "Cancel", false, 92.0) {
                            action = ModalAction::Cancel;
                        }
                        if draw_pill_btn(ui, "Don't Save", false, 98.0) {
                            action = ModalAction::DontSave;
                        }
                    });
                });
            });

        match action {
            ModalAction::None => {
                self.pending_close_confirm = Some(state);
            }
            ModalAction::Cancel => {
                if let CloseConfirmState::UpdateApp {
                    info,
                    installer_path,
                    ..
                } = state
                {
                    self.pending_ready_update = Some((info.clone(), installer_path));
                    self.set_status(
                        format!(
                            "Update v{} postponed — open Help > About to install anytime",
                            info.version
                        ),
                        false,
                    );
                }
            }
            ModalAction::DontSave => match state {
                CloseConfirmState::SingleTab { tab_id, .. } => {
                    self.force_close_tab(tab_id);
                }
                CloseConfirmState::ExitApp { .. } => {
                    self.allow_app_close = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                CloseConfirmState::UpdateApp {
                    info,
                    installer_path,
                    ..
                } => match launch_silent_update_and_relaunch(&installer_path) {
                    Ok(()) => {
                        self.pending_ready_update = None;
                        self.allow_app_close = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    Err(err) => {
                        self.pending_ready_update = Some((info, installer_path));
                        self.update_download_error = Some(err.clone());
                        self.set_status(err, true);
                        self.show_about_modal = true;
                    }
                },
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
                CloseConfirmState::UpdateApp {
                    info,
                    installer_path,
                    dirty_files,
                } => {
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
                        match launch_silent_update_and_relaunch(&installer_path) {
                            Ok(()) => {
                                self.pending_ready_update = None;
                                self.allow_app_close = true;
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                            Err(err) => {
                                self.pending_ready_update = Some((info, installer_path));
                                self.update_download_error = Some(err.clone());
                                self.set_status(err, true);
                                self.show_about_modal = true;
                            }
                        }
                    } else {
                        self.pending_ready_update = Some((info, installer_path));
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
            Annotation::Shape(s) => {
                let c = egui::pos2(s.rect[0] + s.rect[2] * 0.5, s.rect[1] + s.rect[3] * 0.5);
                let bb = rotated_rect_aabb(c, egui::vec2(s.rect[2], s.rect[3]), s.rotation_deg);
                let pad = s.stroke_width * 0.5 + 1.0;
                Some([
                    bb.min.x - pad,
                    bb.min.y - pad,
                    bb.width() + pad * 2.0,
                    bb.height() + pad * 2.0,
                ])
            }
            Annotation::Paint(p) => Some(p.rect),
            Annotation::Text(_) | Annotation::EditedText(_) => None,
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
        Annotation::Shape(s) => {
            if let Some((rgb, eff_a)) = s.sample_at(pt_x, pt_y) {
                for c in 0..3 {
                    let src = rgb[c] as f32 / 255.0;
                    cur[c] = cur[c] * (1.0 - eff_a) + src * eff_a;
                }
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
        Annotation::Text(_) | Annotation::EditedText(_) => {}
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

/// Draw a thin, crisp Photoshop-style curved double-headed rotation cursor at `cursor`,
/// bulging outward along `outward_angle_rad` with a delicate white halo and filled arrowheads.
fn paint_rotate_cursor(painter: &egui::Painter, cursor: egui::Pos2, outward_angle_rad: f32) {
    let radius = 8.5_f32;
    let half_arc = 0.70_f32; // ~80° total curved arc like Photoshop Free Transform
    let segments = 16usize;

    let outward = egui::vec2(outward_angle_rad.cos(), outward_angle_rad.sin());
    let arc_center = cursor - outward * radius;

    let mut pts = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let a = outward_angle_rad - half_arc + (2.0 * half_arc) * t;
        pts.push(arc_center + egui::vec2(a.cos(), a.sin()) * radius);
    }

    // Small sharp filled triangular arrowhead aligned to the tangent at each end of the arc.
    let make_arrowhead = |angle: f32, dir_sign: f32| -> Vec<egui::Pos2> {
        let base = arc_center + egui::vec2(angle.cos(), angle.sin()) * radius;
        let tangent = egui::vec2(-angle.sin(), angle.cos()) * dir_sign;
        let normal = egui::vec2(angle.cos(), angle.sin());
        let tip = base + tangent * 3.8;
        let w1 = base - tangent * 1.1 + normal * 2.55;
        let w2 = base - tangent * 1.1 - normal * 2.55;
        vec![w1, tip, w2]
    };

    let head_start = make_arrowhead(outward_angle_rad - half_arc, -1.0);
    let head_end = make_arrowhead(outward_angle_rad + half_arc, 1.0);

    let shadow_off = egui::vec2(0.7, 0.9);
    let shadow_stroke = egui::Stroke::new(2.8, egui::Color32::from_black_alpha(42));
    let halo_stroke = egui::Stroke::new(2.6, egui::Color32::WHITE);
    let body_stroke = egui::Stroke::new(1.25, egui::Color32::BLACK);
    let head_halo = egui::Stroke::new(1.0, egui::Color32::WHITE);

    let shift_pts = |v: &[egui::Pos2], off: egui::Vec2| -> Vec<egui::Pos2> {
        v.iter().map(|p| *p + off).collect()
    };

    // Subtle drop shadow
    painter.add(egui::Shape::line(shift_pts(&pts, shadow_off), shadow_stroke));
    painter.add(egui::Shape::convex_polygon(
        shift_pts(&head_start, shadow_off),
        egui::Color32::from_black_alpha(42),
        egui::Stroke::NONE,
    ));
    painter.add(egui::Shape::convex_polygon(
        shift_pts(&head_end, shadow_off),
        egui::Color32::from_black_alpha(42),
        egui::Stroke::NONE,
    ));

    // Thin white outer outline so it stays crisp over dark PDFs and white pages alike
    painter.add(egui::Shape::line(pts.clone(), halo_stroke));
    painter.add(egui::Shape::convex_polygon(
        head_start.clone(),
        egui::Color32::WHITE,
        head_halo,
    ));
    painter.add(egui::Shape::convex_polygon(
        head_end.clone(),
        egui::Color32::WHITE,
        head_halo,
    ));

    // Crisp thin black curve + sharp filled triangular arrowheads
    painter.add(egui::Shape::line(pts, body_stroke));
    painter.add(egui::Shape::convex_polygon(
        head_start,
        egui::Color32::BLACK,
        egui::Stroke::NONE,
    ));
    painter.add(egui::Shape::convex_polygon(
        head_end,
        egui::Color32::BLACK,
        egui::Stroke::NONE,
    ));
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

const MAX_RECENT_FILES: usize = 12;

fn recent_files_path() -> PathBuf {
    preferences_path()
        .parent()
        .map(|p| p.join("recent_files.txt"))
        .unwrap_or_else(|| PathBuf::from("lipi_recent_files.txt"))
}

fn push_recent_file(list: &mut Vec<PathBuf>, path: PathBuf, max_items: usize) {
    let key = path.to_string_lossy().to_ascii_lowercase();
    list.retain(|existing| existing.to_string_lossy().to_ascii_lowercase() != key);
    list.insert(0, path);
    list.truncate(max_items);
}

fn load_recent_files() -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(recent_files_path()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            push_recent_file(&mut out, PathBuf::from(trimmed), MAX_RECENT_FILES);
        }
    }
    out
}

fn save_recent_files(list: &[PathBuf]) {
    let path = recent_files_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let body = list
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    let _ = std::fs::write(path, format!("{body}\n"));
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

fn read_pref_bool(key: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(preferences_path()) else {
        return false;
    };
    let needle = format!("{key}=");
    text.lines().any(|line| {
        let trimmed = line.trim();
        trimmed
            .strip_prefix(&needle)
            .is_some_and(|v| v.trim() == "1")
    })
}

fn write_pref_bool(key: &str, value: bool) {
    let path = preferences_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let needle = format!("{key}=");
    let mut lines: Vec<String> = existing
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(&needle))
        .map(str::to_string)
        .collect();
    lines.push(format!("{key}={}", if value { "1" } else { "0" }));
    let _ = std::fs::write(path, format!("{}\n", lines.join("\n")));
}

fn read_pref_string(key: &str) -> Option<String> {
    let text = std::fs::read_to_string(preferences_path()).ok()?;
    let needle = format!("{key}=");
    text.lines().find_map(|line| {
        let trimmed = line.trim();
        trimmed
            .strip_prefix(&needle)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    })
}

fn write_pref_string(key: &str, value: Option<&str>) {
    let path = preferences_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let needle = format!("{key}=");
    let mut lines: Vec<String> = existing
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(&needle))
        .map(str::to_string)
        .collect();
    if let Some(v) = value.filter(|s| !s.trim().is_empty()) {
        lines.push(format!("{key}={}", v.trim()));
    }
    let _ = std::fs::write(path, format!("{}\n", lines.join("\n")));
}

fn load_skipped_update_version() -> Option<String> {
    read_pref_string("skipped_update_version")
}

fn save_skipped_update_version(version: Option<&str>) {
    write_pref_string("skipped_update_version", version);
}

fn load_last_seen_version() -> Option<String> {
    read_pref_string("last_seen_version")
}

fn save_last_seen_version(version: &str) {
    write_pref_string("last_seen_version", Some(version));
}

fn take_just_updated_flag() -> bool {
    let flag_path = std::env::temp_dir()
        .join("lipi_pdf_updates")
        .join("just_updated.flag");
    if flag_path.is_file() {
        let _ = std::fs::remove_file(&flag_path);
        true
    } else {
        false
    }
}

fn load_check_updates_at_startup() -> bool {
    read_pref_bool("check_updates_at_startup")
}

fn save_check_updates_at_startup(enabled: bool) {
    write_pref_bool("check_updates_at_startup", enabled);
}

#[cfg(all(target_os = "windows", not(test)))]
fn load_skip_default_pdf_prompt() -> bool {
    read_pref_bool("skip_default_pdf_prompt")
}

fn save_skip_default_pdf_prompt(skip: bool) {
    write_pref_bool("skip_default_pdf_prompt", skip);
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

struct TextFormatToolbarResult {
    font_variant_change: Option<(String, bool, bool)>,
    refresh_fonts: bool,
    open_color_modal: Option<(TextColorPickTarget, [u8; 3])>,
    start_color_pick: Option<TextColorPickTarget>,
}

/// Google Docs / MS Word-style formatting bar shared by `Edit Text` and `Add Text`.
#[allow(clippy::too_many_arguments)]
fn render_text_format_toolbar(
    ui: &mut egui::Ui,
    id_salt: &str,
    style: &mut TextFormatStyle,
    draft_text: &mut String,
    families: &[String],
    font_search: &mut String,
    is_dark: bool,
) -> TextFormatToolbarResult {
    let mut out = TextFormatToolbarResult {
        font_variant_change: None,
        refresh_fonts: false,
        open_color_modal: None,
        start_color_pick: None,
    };

    let active_fill = if is_dark {
        egui::Color32::from_rgb(48, 86, 138)
    } else {
        egui::Color32::from_rgb(206, 226, 250)
    };
    let active_border = if is_dark {
        egui::Color32::from_rgb(92, 156, 232)
    } else {
        egui::Color32::from_rgb(100, 158, 224)
    };
    let text_col = ui.visuals().text_color();

    // 1. Style preset dropdown (Normal text / Title / Subtitle / Heading 1..3)
    egui::ComboBox::from_id_salt((id_salt, "preset"))
        .width(104.0)
        .selected_text(style.preset.label())
        .show_ui(ui, |ui| {
            for preset in TextStylePreset::ALL {
                let selected = style.preset == preset;
                let (rect, resp) = ui.allocate_exact_size(
                    egui::vec2(180.0, (preset.preview_size() + 14.0).max(28.0)),
                    egui::Sense::click(),
                );
                if resp.hovered() || selected {
                    ui.painter().rect_filled(
                        rect,
                        egui::CornerRadius::same(3),
                        if selected {
                            active_fill
                        } else {
                            ui.visuals().widgets.hovered.bg_fill
                        },
                    );
                }
                if selected {
                    ui.painter().text(
                        egui::pos2(rect.left() + 10.0, rect.center().y),
                        egui::Align2::CENTER_CENTER,
                        "✓",
                        egui::FontId::proportional(13.0),
                        text_col,
                    );
                }
                let p_col = match preset {
                    TextStylePreset::Subtitle => {
                        if is_dark {
                            egui::Color32::from_rgb(176, 182, 192)
                        } else {
                            egui::Color32::from_rgb(95, 95, 95)
                        }
                    }
                    TextStylePreset::Heading3 => {
                        if is_dark {
                            egui::Color32::from_rgb(205, 210, 218)
                        } else {
                            egui::Color32::from_rgb(67, 67, 67)
                        }
                    }
                    _ => text_col,
                };
                ui.painter().text(
                    egui::pos2(rect.left() + 24.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    preset.label(),
                    egui::FontId::proportional(preset.preview_size()),
                    p_col,
                );
                if resp.clicked() {
                    preset.apply_to(style);
                    out.font_variant_change =
                        Some((style.font_family.clone(), style.bold, style.italic));
                    ui.close();
                }
            }
        });

    ui.separator();

    // 2. Font family picker (Windows Fonts + Lipi App Cache)
    let current_family_label = if style.font_family.trim().is_empty() {
        "Arial".to_string()
    } else {
        style.font_family.clone()
    };
    egui::ComboBox::from_id_salt((id_salt, "font_family"))
        .width(118.0)
        .selected_text(current_family_label)
        .show_ui(ui, |ui| {
            ui.set_min_width(210.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(font_search)
                        .desired_width(142.0)
                        .hint_text("Search fonts..."),
                );
                if ui.small_button("↻").on_hover_text("Rescan Windows Fonts & cache").clicked() {
                    out.refresh_fonts = true;
                }
            });
            ui.separator();
            let q = font_search.trim().to_ascii_lowercase();
            egui::ScrollArea::vertical()
                .max_height(260.0)
                .show(ui, |ui| {
                    let defaults = ["Arial", "Calibri", "Times New Roman", "Georgia", "Courier New", "Verdana", "Segoe UI"];
                    let mut shown = 0usize;
                    let list_iter: Vec<&str> = if families.is_empty() {
                        defaults.to_vec()
                    } else {
                        families.iter().map(String::as_str).collect()
                    };
                    for fam in list_iter {
                        if !q.is_empty() && !fam.to_ascii_lowercase().contains(&q) {
                            continue;
                        }
                        shown += 1;
                        let selected = style.font_family.eq_ignore_ascii_case(fam);
                        if ui.selectable_label(selected, fam).clicked() {
                            style.font_family = fam.to_string();
                            out.font_variant_change =
                                Some((style.font_family.clone(), style.bold, style.italic));
                            ui.close();
                        }
                    }
                    if shown == 0 {
                        ui.weak("No matching fonts found.");
                    }
                });
        });

    ui.separator();

    // 3. Font size stepper (− [11] +)
    if ui
        .add(egui::Button::new("−").min_size(egui::vec2(20.0, 22.0)))
        .on_hover_text("Decrease font size")
        .clicked()
    {
        style.font_size = (style.font_size - 1.0).clamp(MIN_FONT_SIZE_PT, MAX_FONT_SIZE_PT);
    }
    ui.add_sized(
        [36.0, 22.0],
        egui::DragValue::new(&mut style.font_size)
            .range(MIN_FONT_SIZE_PT..=MAX_FONT_SIZE_PT)
            .speed(0.5)
            .max_decimals(0),
    )
    .on_hover_text("Font size (pt)");
    if ui
        .add(egui::Button::new("+").min_size(egui::vec2(20.0, 22.0)))
        .on_hover_text("Increase font size")
        .clicked()
    {
        style.font_size = (style.font_size + 1.0).clamp(MIN_FONT_SIZE_PT, MAX_FONT_SIZE_PT);
    }

    ui.separator();

    // 4. Bold / Italic / Underline / Strikethrough toggles
    let toggle_btn = |ui: &mut egui::Ui, active: bool, tooltip: &str, draw: &dyn Fn(&egui::Painter, egui::Rect, egui::Color32)| -> bool {
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::click());
        if active {
            ui.painter().rect_filled(rect, egui::CornerRadius::same(3), active_fill);
            ui.painter().rect_stroke(rect, egui::CornerRadius::same(3), egui::Stroke::new(1.0, active_border), egui::StrokeKind::Inside);
        } else if resp.hovered() {
            ui.painter().rect_filled(rect, egui::CornerRadius::same(3), ui.visuals().widgets.hovered.bg_fill);
        }
        draw(ui.painter(), rect, text_col);
        resp.on_hover_text(tooltip).clicked()
    };

    if toggle_btn(ui, style.bold, "Bold", &|p, r, c| {
        p.text(r.center(), egui::Align2::CENTER_CENTER, "B", egui::FontId::proportional(14.5), c);
        p.text(r.center() + egui::vec2(0.7, 0.0), egui::Align2::CENTER_CENTER, "B", egui::FontId::proportional(14.5), c);
    }) {
        style.bold = !style.bold;
        out.font_variant_change = Some((style.font_family.clone(), style.bold, style.italic));
    }

    if toggle_btn(ui, style.italic, "Italic", &|p, r, c| {
        let mut job = egui::text::LayoutJob::default();
        job.append(
            "I",
            0.0,
            egui::TextFormat {
                font_id: egui::FontId::proportional(14.5),
                color: c,
                italics: true,
                ..Default::default()
            },
        );
        let g = p.layout_job(job);
        let pos = egui::pos2(r.center().x - g.size().x * 0.5, r.center().y - g.size().y * 0.5);
        p.galley(pos, g, c);
    }) {
        style.italic = !style.italic;
        out.font_variant_change = Some((style.font_family.clone(), style.bold, style.italic));
    }

    if toggle_btn(ui, style.underline, "Underline", &|p, r, c| {
        p.text(r.center() - egui::vec2(0.0, 1.0), egui::Align2::CENTER_CENTER, "U", egui::FontId::proportional(13.5), c);
        let y = r.bottom() - 4.0;
        p.line_segment([egui::pos2(r.left() + 6.0, y), egui::pos2(r.right() - 6.0, y)], egui::Stroke::new(1.3, c));
    }) {
        style.underline = !style.underline;
    }

    if toggle_btn(ui, style.strikethrough, "Strikethrough", &|p, r, c| {
        p.text(r.center(), egui::Align2::CENTER_CENTER, "S", egui::FontId::proportional(13.5), c);
        p.line_segment(
            [egui::pos2(r.left() + 5.0, r.center().y), egui::pos2(r.right() - 5.0, r.center().y)],
            egui::Stroke::new(1.3, c),
        );
    }) {
        style.strikethrough = !style.strikethrough;
    }

    // 5. Text color button ('A' with colored bar indicator)
    let (a_rect, a_resp) = ui.allocate_exact_size(egui::vec2(26.0, 24.0), egui::Sense::click());
    let text_popup_id = ui.make_persistent_id((id_salt, "text_color_popup"));
    if a_resp.hovered() {
        ui.painter().rect_filled(a_rect, egui::CornerRadius::same(3), ui.visuals().widgets.hovered.bg_fill);
    }
    ui.painter().text(
        a_rect.center() - egui::vec2(0.0, 2.0),
        egui::Align2::CENTER_CENTER,
        "A",
        egui::FontId::proportional(13.5),
        text_col,
    );
    let cur_text_color = egui::Color32::from_rgb(style.color_rgb[0], style.color_rgb[1], style.color_rgb[2]);
    ui.painter().rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(a_rect.left() + 4.0, a_rect.bottom() - 5.5),
            egui::pos2(a_rect.right() - 4.0, a_rect.bottom() - 2.5),
        ),
        egui::CornerRadius::ZERO,
        cur_text_color,
    );
    let a_resp = a_resp.on_hover_text("Text color");
    egui::Popup::menu(&a_resp)
        .id(text_popup_id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(216.0);
            ui.strong("Text color");
            ui.add_space(4.0);
            egui::Grid::new((id_salt, "tc_grid"))
                .spacing(egui::vec2(3.0, 3.0))
                .show(ui, |ui| {
                    for (idx, sw) in TEXT_COLOR_SWATCHES.iter().enumerate() {
                        let col = egui::Color32::from_rgb(sw[0], sw[1], sw[2]);
                        let (sr, sresp) =
                            ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::click());
                        ui.painter().rect_filled(sr, egui::CornerRadius::same(2), col);
                        let border = if style.color_rgb == *sw {
                            egui::Stroke::new(2.0, egui::Color32::from_rgb(34, 118, 210))
                        } else {
                            egui::Stroke::new(0.8, egui::Color32::from_gray(145))
                        };
                        ui.painter().rect_stroke(
                            sr,
                            egui::CornerRadius::same(2),
                            border,
                            egui::StrokeKind::Inside,
                        );
                        if sresp.on_hover_text(format_hex_rgb(*sw)).clicked() {
                            style.color_rgb = *sw;
                            ui.close();
                        }
                        if (idx + 1) % 10 == 0 {
                            ui.end_row();
                        }
                    }
                });
            ui.add_space(6.0);
            ui.separator();
            ui.horizontal(|ui| {
                if icon_button(ui, true, IconKind::Eyedropper, "Pick from PDF").clicked() {
                    out.start_color_pick = Some(TextColorPickTarget::Text);
                    ui.close();
                }
                if ui.button("Custom RGB...").clicked() {
                    out.open_color_modal = Some((TextColorPickTarget::Text, style.color_rgb));
                    ui.close();
                }
            });
        });

    // 6. Highlight color button (chisel highlighter icon + colored bar)
    let (h_rect, h_resp) = ui.allocate_exact_size(egui::vec2(26.0, 24.0), egui::Sense::click());
    let hl_popup_id = ui.make_persistent_id((id_salt, "hl_color_popup"));
    if style.highlight_rgb.is_some() {
        ui.painter().rect_filled(h_rect, egui::CornerRadius::same(3), active_fill);
    } else if h_resp.hovered() {
        ui.painter().rect_filled(h_rect, egui::CornerRadius::same(3), ui.visuals().widgets.hovered.bg_fill);
    }
    crate::icons::paint_icon(
        ui.painter(),
        egui::Rect::from_center_size(h_rect.center() - egui::vec2(0.0, 2.0), egui::vec2(13.0, 13.0)),
        IconKind::Highlight,
        text_col,
        is_dark,
    );
    let hl_bar = style
        .highlight_rgb
        .map(|c| egui::Color32::from_rgb(c[0], c[1], c[2]))
        .unwrap_or(egui::Color32::from_gray(170));
    ui.painter().rect_filled(
        egui::Rect::from_min_max(
            egui::pos2(h_rect.left() + 4.0, h_rect.bottom() - 5.0),
            egui::pos2(h_rect.right() - 4.0, h_rect.bottom() - 2.5),
        ),
        egui::CornerRadius::ZERO,
        hl_bar,
    );
    let h_resp = h_resp.on_hover_text("Highlight color");
    egui::Popup::menu(&h_resp)
        .id(hl_popup_id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(216.0);
            ui.strong("Highlight color");
            if ui.selectable_label(style.highlight_rgb.is_none(), "None").clicked() {
                style.highlight_rgb = None;
                ui.close();
            }
            ui.add_space(3.0);
            egui::Grid::new((id_salt, "hl_grid"))
                .spacing(egui::vec2(4.0, 4.0))
                .show(ui, |ui| {
                    for (idx, sw) in HIGHLIGHT_COLOR_SWATCHES.iter().enumerate() {
                        let col = egui::Color32::from_rgb(sw[0], sw[1], sw[2]);
                        let (sr, sresp) =
                            ui.allocate_exact_size(egui::vec2(22.0, 20.0), egui::Sense::click());
                        ui.painter().rect_filled(sr, egui::CornerRadius::same(2), col);
                        let border = if style.highlight_rgb == Some(*sw) {
                            egui::Stroke::new(2.0, egui::Color32::from_rgb(34, 118, 210))
                        } else {
                            egui::Stroke::new(0.8, egui::Color32::from_gray(145))
                        };
                        ui.painter().rect_stroke(
                            sr,
                            egui::CornerRadius::same(2),
                            border,
                            egui::StrokeKind::Inside,
                        );
                        if sresp.on_hover_text(format_hex_rgb(*sw)).clicked() {
                            style.highlight_rgb = Some(*sw);
                            ui.close();
                        }
                        if (idx + 1) % 6 == 0 {
                            ui.end_row();
                        }
                    }
                });
            ui.add_space(6.0);
            ui.separator();
            ui.horizontal(|ui| {
                if icon_button(ui, true, IconKind::Eyedropper, "Pick from PDF").clicked() {
                    out.start_color_pick = Some(TextColorPickTarget::Highlight);
                    ui.close();
                }
                if ui.button("Custom RGB...").clicked() {
                    let initial = style.highlight_rgb.unwrap_or([255, 242, 117]);
                    out.open_color_modal = Some((TextColorPickTarget::Highlight, initial));
                    ui.close();
                }
            });
        });

    ui.separator();

    // 7. Alignment dropdown
    let align_icon = match style.align {
        TextAlign::Left => IconKind::AlignLeft,
        TextAlign::Center => IconKind::AlignCenter,
        TextAlign::Right => IconKind::AlignRight,
    };
    let (al_rect, al_resp) = ui.allocate_exact_size(egui::vec2(30.0, 24.0), egui::Sense::click());
    if al_resp.hovered() {
        ui.painter().rect_filled(al_rect, egui::CornerRadius::same(3), ui.visuals().widgets.hovered.bg_fill);
    }
    crate::icons::paint_icon(
        ui.painter(),
        egui::Rect::from_center_size(al_rect.center() - egui::vec2(3.5, 0.0), egui::vec2(14.0, 14.0)),
        align_icon,
        text_col,
        is_dark,
    );
    ui.painter().text(
        egui::pos2(al_rect.right() - 5.0, al_rect.center().y),
        egui::Align2::CENTER_CENTER,
        "▾",
        egui::FontId::proportional(9.5),
        text_col,
    );
    let al_resp = al_resp.on_hover_text(format!("Align ({})", style.align.label()));
    egui::Popup::menu(&al_resp)
        .id(ui.make_persistent_id((id_salt, "align_popup")))
        .show(|ui| {
            for al in TextAlign::ALL {
                let ic = match al {
                    TextAlign::Left => IconKind::AlignLeft,
                    TextAlign::Center => IconKind::AlignCenter,
                    TextAlign::Right => IconKind::AlignRight,
                };
                if icon_selectable_button(ui, style.align == al, true, ic, al.label()).clicked() {
                    style.align = al;
                    ui.close();
                }
            }
        });

    // 8. Line spacing dropdown
    let (ls_rect, ls_resp) = ui.allocate_exact_size(egui::vec2(30.0, 24.0), egui::Sense::click());
    if ls_resp.hovered() {
        ui.painter().rect_filled(ls_rect, egui::CornerRadius::same(3), ui.visuals().widgets.hovered.bg_fill);
    }
    crate::icons::paint_icon(
        ui.painter(),
        egui::Rect::from_center_size(ls_rect.center() - egui::vec2(3.5, 0.0), egui::vec2(14.0, 14.0)),
        IconKind::LineSpacing,
        text_col,
        is_dark,
    );
    ui.painter().text(
        egui::pos2(ls_rect.right() - 5.0, ls_rect.center().y),
        egui::Align2::CENTER_CENTER,
        "▾",
        egui::FontId::proportional(9.5),
        text_col,
    );
    let ls_resp = ls_resp.on_hover_text(format!("Line spacing ({:.2})", style.line_spacing));
    egui::Popup::menu(&ls_resp)
        .id(ui.make_persistent_id((id_salt, "line_spacing_popup")))
        .show(|ui| {
            for sp in LINE_SPACING_PRESETS {
                let selected = (style.line_spacing - sp).abs() < 0.02;
                let label = format!("{sp:.2}");
                if ui.selectable_label(selected, label).clicked() {
                    style.line_spacing = sp;
                    ui.close();
                }
            }
        });

    // 9. Bulleted & Numbered lists
    let bullet_active = is_bullet_list(draft_text);
    if toggle_btn(ui, bullet_active, "Bulleted list", &|p, r, c| {
        crate::icons::paint_icon(
            p,
            egui::Rect::from_center_size(r.center(), egui::vec2(14.0, 14.0)),
            IconKind::BulletList,
            c,
            is_dark,
        );
    }) {
        *draft_text = toggle_bullet_list(draft_text);
    }

    let num_active = is_numbered_list(draft_text);
    if toggle_btn(ui, num_active, "Numbered list", &|p, r, c| {
        crate::icons::paint_icon(
            p,
            egui::Rect::from_center_size(r.center(), egui::vec2(14.0, 14.0)),
            IconKind::NumberList,
            c,
            is_dark,
        );
    }) {
        *draft_text = toggle_numbered_list(draft_text);
    }

    // 10. Decrease / Increase indent
    let weak_col = ui.visuals().weak_text_color();
    if toggle_btn(ui, false, "Decrease indent", &|p, r, c| {
        let col = if style.indent_level == 0 {
            weak_col
        } else {
            c
        };
        crate::icons::paint_icon(
            p,
            egui::Rect::from_center_size(r.center(), egui::vec2(14.0, 14.0)),
            IconKind::DecreaseIndent,
            col,
            is_dark,
        );
    }) {
        style.indent_level = style.indent_level.saturating_sub(1);
    }

    if toggle_btn(ui, false, "Increase indent", &|p, r, c| {
        crate::icons::paint_icon(
            p,
            egui::Rect::from_center_size(r.center(), egui::vec2(14.0, 14.0)),
            IconKind::IncreaseIndent,
            c,
            is_dark,
        );
    }) {
        style.indent_level = (style.indent_level + 1).min(MAX_INDENT_LEVEL);
    }

    // 11. Clear formatting
    if toggle_btn(ui, false, "Clear formatting", &|p, r, c| {
        crate::icons::paint_icon(
            p,
            egui::Rect::from_center_size(r.center(), egui::vec2(14.0, 14.0)),
            IconKind::ClearFormatting,
            c,
            is_dark,
        );
    }) {
        style.clear_formatting();
        out.font_variant_change = Some((style.font_family.clone(), false, false));
    }

    out
}

/// Paint formatted multi-line text onto the PDF canvas matching PDF export layout closely.
#[allow(clippy::too_many_arguments)]
fn paint_formatted_text_block(
    painter: &egui::Painter,
    top_left: egui::Pos2,
    text: &str,
    style: &TextFormatStyle,
    family: FontFamily,
    loaded_bold: bool,
    loaded_italic: bool,
    min_block_w_pt: f32,
    wrap_width_pt: Option<f32>,
    rotation_deg: f32,
    zoom: f32,
    alpha_mul: f32,
) {
    if text.is_empty() {
        return;
    }
    let font_px = (style.font_size * zoom).max(1.0);
    let line_h_px = (style.line_height_pt() * zoom).max(font_px);
    let indent_px = style.indent_pt() * zoom;
    let alpha = (alpha_mul.clamp(0.0, 1.0) * 255.0).round() as u8;
    let color = egui::Color32::from_rgba_unmultiplied(
        style.color_rgb[0],
        style.color_rgb[1],
        style.color_rgb[2],
        alpha,
    );
    let hl = style.highlight_rgb.map(|c| {
        egui::Color32::from_rgba_unmultiplied(c[0], c[1], c[2], alpha)
    });
    let font_id = egui::FontId::new(font_px, family);
    let faux_bold = style.bold && !loaded_bold;
    let faux_italic = style.italic && !loaded_italic;

    let wrap_inner_px = wrap_width_pt.map(|w| ((w * zoom) - indent_px - 8.0).max(font_px * 2.0));
    let lines = wrap_text_lines(text, wrap_inner_px, |s| {
        painter
            .layout_no_wrap(s.to_string(), font_id.clone(), color)
            .size()
            .x
    });
    let mut galleys = Vec::with_capacity(lines.len());
    let mut max_w_px = 0.0_f32;
    for line in &lines {
        let mut job = egui::text::LayoutJob::default();
        job.append(
            line,
            0.0,
            egui::TextFormat {
                font_id: font_id.clone(),
                color,
                italics: faux_italic,
                ..Default::default()
            },
        );
        let g = painter.layout_job(job);
        max_w_px = max_w_px.max(g.size().x);
        galleys.push(g);
    }

    let block_w_px = (min_block_w_pt * zoom).max(max_w_px);
    let block_h_px = (galleys.len().max(1) as f32 * line_h_px).max(font_px * 1.15);
    let rotated = rotation_deg.abs() > 1e-3;
    let angle_rad = rotation_deg.to_radians();
    let center = top_left + egui::vec2(block_w_px * 0.5, block_h_px * 0.5);
    let xform = |p: egui::Pos2| -> egui::Pos2 {
        if rotated {
            center + rotate_vec(p - center, rotation_deg)
        } else {
            p
        }
    };

    for (i, galley) in galleys.into_iter().enumerate() {
        let lw = galley.size().x;
        let lh = galley.size().y.max(font_px);
        let x_off = indent_px + TextFormatStyle::line_x_offset(style.align, lw, block_w_px);
        let pos = egui::pos2(top_left.x + x_off, top_left.y + i as f32 * line_h_px);

        if let Some(hl_col) = hl
            && lw > 0.5
        {
            let rect = egui::Rect::from_min_size(
                egui::pos2(pos.x - 1.5 * zoom, pos.y),
                egui::vec2(lw + 3.0 * zoom, font_px * 1.15),
            );
            if rotated {
                let pts = vec![
                    xform(rect.left_top()),
                    xform(rect.right_top()),
                    xform(rect.right_bottom()),
                    xform(rect.left_bottom()),
                ];
                painter.add(egui::Shape::convex_polygon(pts, hl_col, egui::Stroke::NONE));
            } else {
                painter.rect_filled(rect, egui::CornerRadius::ZERO, hl_col);
            }
        }

        let draw_pos = xform(pos);
        if faux_bold {
            let bold_pos = xform(pos + egui::vec2(0.55 * zoom.max(0.8), 0.0));
            let shape = egui::epaint::TextShape::new(bold_pos, Arc::clone(&galley), color)
                .with_angle(if rotated { angle_rad } else { 0.0 });
            painter.add(shape);
        }
        let shape = egui::epaint::TextShape::new(draw_pos, galley, color)
            .with_angle(if rotated { angle_rad } else { 0.0 });
        painter.add(shape);

        if style.underline && lw > 0.5 {
            let y = pos.y + (font_px * 0.96).min(lh);
            painter.line_segment(
                [xform(egui::pos2(pos.x, y)), xform(egui::pos2(pos.x + lw, y))],
                egui::Stroke::new((font_px * 0.062).max(0.9), color),
            );
        }
        if style.strikethrough && lw > 0.5 {
            let y = pos.y + font_px * 0.54;
            painter.line_segment(
                [xform(egui::pos2(pos.x, y)), xform(egui::pos2(pos.x + lw, y))],
                egui::Stroke::new((font_px * 0.058).max(0.9), color),
            );
        }
    }
}

/// Sample a quiet background pixel right beside a text run in the rasterized PDF image so
/// the inline text editor seamlessly matches white or tinted form cells.
fn sample_paper_bg_rgb(
    page_image: &egui::ColorImage,
    page_base_size: egui::Vec2,
    pt_x: f32,
    pt_y: f32,
) -> Option<[u8; 3]> {
    let w = page_image.width();
    let h = page_image.height();
    if w == 0 || h == 0 || page_base_size.x <= 0.0 || page_base_size.y <= 0.0 {
        return None;
    }
    let sx = ((pt_x / page_base_size.x) * w as f32).round() as isize;
    let sy = ((pt_y / page_base_size.y) * h as f32).round() as isize;
    let px = sx.clamp(0, w as isize - 1) as usize;
    let py = sy.clamp(0, h as isize - 1) as usize;
    let c = page_image.pixels()[py * w + px].to_srgba_unmultiplied();
    Some([c[0], c[1], c[2]])
}

fn point_in_rotated_editor_or_controls(
    pos: egui::Pos2,
    center: egui::Pos2,
    size: egui::Vec2,
    rotation_deg: f32,
) -> bool {
    let local = rotate_vec(pos - center, -rotation_deg).to_pos2();
    let hw = size.x * 0.5;
    let hh = size.y * 0.5;
    let inflated_box = egui::Rect::from_min_max(
        egui::pos2(-hw - 14.0, -hh - 28.0),
        egui::pos2(hw + 14.0, hh + 14.0),
    );
    inflated_box.contains(local)
        || hit_corner_rotate_zone(pos, center, size, rotation_deg).is_some()
}

fn paint_rotated_rect_outline(
    painter: &egui::Painter,
    rect: egui::Rect,
    rotation_deg: f32,
    stroke: egui::Stroke,
) {
    if rotation_deg.abs() < 1e-3 {
        painter.rect_stroke(
            rect,
            egui::CornerRadius::same(2),
            stroke,
            egui::StrokeKind::Outside,
        );
    } else {
        let corners = rotated_rect_corners(rect.center(), rect.size(), rotation_deg);
        painter.add(egui::Shape::closed_line(corners.to_vec(), stroke));
    }
}

enum LipiTextHit {
    AddedNote {
        page_uid: u64,
        note_idx: usize,
        note: TextAnnotation,
        rect: egui::Rect,
        rotation_deg: f32,
    },
    EditedRun {
        edited: EditedTextRun,
        rect: egui::Rect,
        rotation_deg: f32,
    },
}

impl LipiTextHit {
    fn rect(&self) -> egui::Rect {
        match self {
            Self::AddedNote { rect, .. } | Self::EditedRun { rect, .. } => *rect,
        }
    }

    fn rotation_deg(&self) -> f32 {
        match self {
            Self::AddedNote { rotation_deg, .. } | Self::EditedRun { rotation_deg, .. } => {
                *rotation_deg
            }
        }
    }
}

/// Render a compact `Shapes ▾` button that opens the 7-column visual shape gallery popup
/// matching the classic MS Paint Shapes picker. Returns `Some(kind)` when a user picks a shape.
fn render_shape_gallery_button(
    ui: &mut egui::Ui,
    id_salt: &str,
    current: ShapeKind,
    is_dark: bool,
) -> Option<ShapeKind> {
    let icon_color = if is_dark {
        egui::Color32::from_rgb(232, 236, 242)
    } else {
        egui::Color32::from_rgb(30, 34, 42)
    };
    let label = format!("{} ▾", current.label());
    let (btn_rect, btn_resp) = ui.allocate_exact_size(
        egui::vec2(126.0, 24.0),
        egui::Sense::click(),
    );
    let visuals = ui.style().interact(&btn_resp);
    ui.painter().rect_filled(
        btn_rect,
        egui::CornerRadius::same(4),
        visuals.bg_fill,
    );
    ui.painter().rect_stroke(
        btn_rect,
        egui::CornerRadius::same(4),
        visuals.bg_stroke,
        egui::StrokeKind::Inside,
    );
    let preview_rect = egui::Rect::from_min_size(
        btn_rect.min + egui::vec2(4.0, 2.0),
        egui::vec2(20.0, 20.0),
    );
    paint_shape_icon(ui.painter(), preview_rect, current, icon_color);
    ui.painter().text(
        egui::pos2(preview_rect.right() + 6.0, btn_rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.0),
        icon_color,
    );
    let btn_resp = btn_resp.on_hover_text("Choose a shape to draw");

    let popup_id = ui.make_persistent_id((id_salt, "shape_gallery_popup"));
    let mut picked: Option<ShapeKind> = None;

    egui::Popup::menu(&btn_resp)
        .id(popup_id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            picked = render_shape_gallery_grid(ui, id_salt, current, is_dark);
        });

    if picked.is_some() {
        egui::Popup::close_id(ui.ctx(), popup_id);
    }
    picked
}

/// Reusable 7-column visual shape gallery grid (used by both the Insert dropdown and the shape bar).
fn render_shape_gallery_grid(
    ui: &mut egui::Ui,
    id_salt: &str,
    current: ShapeKind,
    is_dark: bool,
) -> Option<ShapeKind> {
    let icon_color = if is_dark {
        egui::Color32::from_rgb(232, 236, 242)
    } else {
        egui::Color32::from_rgb(30, 34, 42)
    };
    let mut picked: Option<ShapeKind> = None;
    ui.set_min_width(256.0);
    egui::ScrollArea::vertical()
        .max_height(156.0)
        .show(ui, |ui| {
            egui::Grid::new((id_salt, "shape_grid"))
                .spacing([3.0, 3.0])
                .show(ui, |ui| {
                    for (idx, kind) in ShapeKind::ALL.iter().copied().enumerate() {
                        let is_sel = kind == current;
                        let (cell_rect, cell_resp) = ui.allocate_exact_size(
                            egui::vec2(32.0, 32.0),
                            egui::Sense::click(),
                        );
                        let bg = if is_sel {
                            egui::Color32::from_rgba_unmultiplied(44, 130, 230, 55)
                        } else if cell_resp.hovered() {
                            if is_dark {
                                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 24)
                            } else {
                                egui::Color32::from_rgba_unmultiplied(0, 0, 0, 18)
                            }
                        } else {
                            egui::Color32::TRANSPARENT
                        };
                        let border = if is_sel {
                            egui::Stroke::new(1.5, egui::Color32::from_rgb(44, 130, 230))
                        } else if cell_resp.hovered() {
                            egui::Stroke::new(
                                1.0,
                                if is_dark {
                                    egui::Color32::from_gray(110)
                                } else {
                                    egui::Color32::from_gray(170)
                                },
                            )
                        } else {
                            egui::Stroke::NONE
                        };
                        ui.painter()
                            .rect_filled(cell_rect, egui::CornerRadius::same(4), bg);
                        if border != egui::Stroke::NONE {
                            ui.painter().rect_stroke(
                                cell_rect,
                                egui::CornerRadius::same(4),
                                border,
                                egui::StrokeKind::Inside,
                            );
                        }
                        paint_shape_icon(ui.painter(), cell_rect, kind, icon_color);
                        if cell_resp.on_hover_text(kind.label()).clicked() {
                            picked = Some(kind);
                        }
                        if (idx + 1) % 7 == 0 {
                            ui.end_row();
                        }
                    }
                });
        });
    ui.separator();
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.weak("Shapes");
    });
    picked
}

fn should_suppress_click_after_commit(tool_is_add_text: bool, draft_text: &str) -> bool {
    tool_is_add_text && !draft_text.trim().is_empty()
}

fn rect_to_array(r: egui::Rect) -> [f32; 4] {
    [r.min.x, r.min.y, r.width(), r.height()]
}

fn added_text_hit_rect(t: &TextAnnotation) -> egui::Rect {
    let line_count = t.text.split('\n').count().max(1) as f32;
    let longest = t
        .text
        .split('\n')
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let est_w = (longest * t.font_size * 0.58 + t.style.indent_pt())
        .max(t.box_width.unwrap_or(0.0))
        .max(24.0);
    let est_h = (line_count * t.style.line_height_pt())
        .max(t.font_size * 1.25)
        .max(12.0);
    egui::Rect::from_min_size(egui::pos2(t.x, t.y), egui::vec2(est_w, est_h))
}

fn edited_text_hit_rect(e: &EditedTextRun) -> egui::Rect {
    let [bx, by, bw, bh] = e.original.display_bbox;
    let x = bx + e.offset_pt[0];
    let y = by + e.offset_pt[1];
    let line_count = e.new_text.split('\n').count().max(1) as f32;
    let longest = e
        .new_text
        .split('\n')
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let est_text_w = longest * e.font_size * 0.58 + e.style.indent_pt();
    let w = if let Some(custom_w) = e.box_width {
        custom_w.max(24.0)
    } else {
        bw.max(est_text_w).max(24.0)
    };
    let h = bh
        .max(line_count * e.style.line_height_pt())
        .max(e.font_size * 1.25)
        .max(12.0);
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

/// Find the topmost Lipi-added (`Annotation::Text`) or Lipi-edited (`Annotation::EditedText`)
/// text annotation at page-point coordinate `pt`, preserving exact `text_index_on_page`.
fn find_lipi_text_hit(page_anns: &[Annotation], pt: egui::Pos2) -> Option<LipiTextHit> {
    let mut best: Option<LipiTextHit> = None;
    let mut note_idx = 0usize;
    for ann in page_anns {
        match ann {
            Annotation::Text(t) => {
                let rect = added_text_hit_rect(t);
                if point_in_rotated_rect(pt, rect_to_array(rect), t.rotation_deg) {
                    best = Some(LipiTextHit::AddedNote {
                        page_uid: t.page_uid,
                        note_idx,
                        note: t.clone(),
                        rect,
                        rotation_deg: t.rotation_deg,
                    });
                }
                note_idx += 1;
            }
            Annotation::EditedText(e) => {
                let rect = edited_text_hit_rect(e);
                if point_in_rotated_rect(pt, rect_to_array(rect), e.rotation_deg) {
                    best = Some(LipiTextHit::EditedRun {
                        edited: e.clone(),
                        rect,
                        rotation_deg: e.rotation_deg,
                    });
                }
            }
            _ => {}
        }
    }
    best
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

    #[test]
    fn recent_files_dedup_case_insensitive_and_cap() {
        let mut list = Vec::new();
        push_recent_file(&mut list, PathBuf::from(r"C:\Docs\A.pdf"), 3);
        push_recent_file(&mut list, PathBuf::from(r"C:\Docs\B.pdf"), 3);
        push_recent_file(&mut list, PathBuf::from(r"c:\docs\a.pdf"), 3);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0], PathBuf::from(r"c:\docs\a.pdf"));
        assert_eq!(list[1], PathBuf::from(r"C:\Docs\B.pdf"));

        push_recent_file(&mut list, PathBuf::from(r"C:\Docs\C.pdf"), 3);
        push_recent_file(&mut list, PathBuf::from(r"C:\Docs\D.pdf"), 3);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0], PathBuf::from(r"C:\Docs\D.pdf"));
    }

    #[test]
    fn find_lipi_text_hit_returns_topmost_added_or_edited_text() {
        let note0 = Annotation::Text(TextAnnotation {
            page_uid: 1,
            x: 50.0,
            y: 50.0,
            text: "First note".to_string(),
            font_size: 14.0,
            color: [0, 0, 0],
            style: TextFormatStyle::default(),
            font_path: None,
            font_face_index: 0,
            box_width: None,
            rotation_deg: 0.0,
        });
        let note1 = Annotation::Text(TextAnnotation {
            page_uid: 1,
            x: 60.0,
            y: 52.0,
            text: "Second note".to_string(),
            font_size: 14.0,
            color: [0, 0, 0],
            style: TextFormatStyle::default(),
            font_path: None,
            font_face_index: 0,
            box_width: None,
            rotation_deg: 0.0,
        });
        let anns = vec![note0, note1];

        // Clicking overlap hits the topmost note with accurate note_idx = 1.
        match find_lipi_text_hit(&anns, egui::pos2(70.0, 56.0)) {
            Some(LipiTextHit::AddedNote { note_idx, note, .. }) => {
                assert_eq!(note_idx, 1);
                assert_eq!(note.text, "Second note");
            }
            _ => panic!("expected AddedNote hit for overlapping region"),
        }

        // Clicking left edge of note0 hits note_idx = 0.
        match find_lipi_text_hit(&anns, egui::pos2(54.0, 56.0)) {
            Some(LipiTextHit::AddedNote { note_idx, note, .. }) => {
                assert_eq!(note_idx, 0);
                assert_eq!(note.text, "First note");
            }
            _ => panic!("expected AddedNote hit for note0"),
        }

        // EditedText respects offset_pt and expanded replacement text width.
        let edited = EditedTextRun {
            id: 7,
            page_uid: 1,
            original: PdfTextRun {
                id: 3,
                page_uid: 1,
                ops: Vec::new(),
                font_res_name: b"F1".to_vec(),
                raw_base_font: "Helvetica".to_string(),
                requested_font: crate::font_manager::RequestedFont::from_pdf_name("Helvetica"),
                text: "Hi".to_string(),
                display_bbox: [100.0, 200.0, 16.0, 14.0],
                eff_matrix: [12.0, 0.0, 0.0, 12.0, 100.0, 600.0],
                font_size: 12.0,
                color_rgb: [0, 0, 0],
                render_mode: 0,
            },
            new_text: "Much longer edited replacement text".to_string(),
            font_path: PathBuf::from("dummy.ttf"),
            font_face_index: 0,
            font_display_name: "Dummy".to_string(),
            font_size: 12.0,
            color_rgb: [0, 0, 0],
            style: TextFormatStyle::from_basic("Dummy".to_string(), 12.0, [0, 0, 0], false, false),
            box_width: None,
            offset_pt: [20.0, 10.0],
            rotation_deg: 0.0,
        };
        let anns2 = vec![Annotation::EditedText(edited)];
        assert!(find_lipi_text_hit(&anns2, egui::pos2(105.0, 205.0)).is_none());
        match find_lipi_text_hit(&anns2, egui::pos2(250.0, 216.0)) {
            Some(LipiTextHit::EditedRun { edited, .. }) => assert_eq!(edited.id, 7),
            _ => panic!("expected EditedRun hit on expanded moved text"),
        }
    }

    #[test]
    fn rotated_text_hit_test_matches_90_degree_box() {
        let rotated_note = TextAnnotation {
            page_uid: 1,
            x: 100.0,
            y: 100.0,
            text: "Rotated Text Box".to_string(),
            font_size: 14.0,
            color: [0, 0, 0],
            style: TextFormatStyle::default(),
            font_path: None,
            font_face_index: 0,
            box_width: Some(120.0),
            rotation_deg: 90.0,
        };
        let rect = added_text_hit_rect(&rotated_note);
        let center = rect.center();
        let anns = vec![Annotation::Text(rotated_note)];

        // Far along the unrotated X axis should miss once rotated 90 degrees.
        assert!(find_lipi_text_hit(&anns, egui::pos2(center.x + 50.0, center.y)).is_none());
        // Far along the rotated Y axis should hit.
        assert!(find_lipi_text_hit(&anns, egui::pos2(center.x, center.y + 50.0)).is_some());
    }

    #[test]
    fn rotated_editor_hit_test_covers_rotated_box_and_move_pill() {
        let center = egui::pos2(300.0, 300.0);
        let size = egui::vec2(140.0, 36.0);
        let rot_deg = 310.0; // -50° tilt matching user screenshot

        // Point directly above the rotated top edge (where Move pill sits) must stay inside.
        let move_pill_pos = center + rotate_vec(egui::vec2(-40.0, -size.y * 0.5 - 12.0), rot_deg);
        assert!(point_in_rotated_editor_or_controls(
            move_pill_pos,
            center,
            size,
            rot_deg
        ));

        // Point far away horizontally from the upright rect must commit (outside).
        assert!(!point_in_rotated_editor_or_controls(
            egui::pos2(center.x + 120.0, center.y),
            center,
            size,
            rot_deg
        ));
    }

    #[test]
    fn add_text_outside_click_suppresses_new_box_only_when_non_empty() {
        assert!(should_suppress_click_after_commit(true, "dwdwd"));
        assert!(should_suppress_click_after_commit(true, "  hello  "));
        assert!(!should_suppress_click_after_commit(true, ""));
        assert!(!should_suppress_click_after_commit(true, "   \n  "));
        assert!(!should_suppress_click_after_commit(false, "dwdwd"));
    }
}
