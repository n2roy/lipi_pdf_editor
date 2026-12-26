//! Local offline PDF compression engine for Lipi PDF Editor.
//!
//! Renders pages via `hayro` at user-configurable DPI, optionally applies desaturation
//! (grayscale), uneven-lighting/shadow removal, edge-preserving noise reduction with soft
//! background whitening, and scan contrast enhancement, then encodes each page into a compact
//! standard Baseline JPEG (`DCTDecode`) inside a minimal `lopdf::Document` (zero extra crates).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

use eframe::egui;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};

const MAX_COMPRESS_PIXEL_DIM: f32 = 4200.0;
const PREVIEW_MAX_THUMB_DIM: u32 = 420;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CompressSettings {
    /// Target rasterization resolution in DPI (`50..=300`, default `144`).
    pub dpi: u32,
    /// JPEG compression quality (`10..=100`, default `75`).
    pub image_quality: u8,
    /// Convert pages to single-channel `/DeviceGray` JPEG (major extra size reduction).
    pub desaturate: bool,
    /// Normalize uneven lighting and remove phone/scanner shadows (`0.0..=1.0`).
    pub remove_shadows: f32,
    /// Edge-preserving despeckle + soft near-white background cleanup (`0.0..=1.0`).
    pub remove_noise: f32,
    /// Smooth document contrast boost (darks crisper, near-white pushed to pure white).
    pub bw_contrast: bool,
}

impl Default for CompressSettings {
    fn default() -> Self {
        Self::balanced()
    }
}

impl CompressSettings {
    pub fn smallest() -> Self {
        Self {
            dpi: 96,
            image_quality: 50,
            desaturate: true,
            remove_shadows: 0.55,
            remove_noise: 0.45,
            bw_contrast: false,
        }
    }

    pub fn balanced() -> Self {
        Self {
            dpi: 144,
            image_quality: 75,
            desaturate: false,
            remove_shadows: 0.0,
            remove_noise: 0.0,
            bw_contrast: false,
        }
    }

    pub fn high_quality() -> Self {
        Self {
            dpi: 200,
            image_quality: 85,
            desaturate: false,
            remove_shadows: 0.0,
            remove_noise: 0.0,
            bw_contrast: false,
        }
    }

    pub fn clean_scan() -> Self {
        Self {
            dpi: 150,
            image_quality: 72,
            desaturate: true,
            remove_shadows: 0.70,
            remove_noise: 0.50,
            bw_contrast: true,
        }
    }

    pub fn sanitized(mut self) -> Self {
        self.dpi = self.dpi.clamp(50, 300);
        self.image_quality = self.image_quality.clamp(10, 100);
        self.remove_shadows = self.remove_shadows.clamp(0.0, 1.0);
        self.remove_noise = self.remove_noise.clamp(0.0, 1.0);
        self
    }
}

pub struct CompressPreviewResult {
    pub generation: u64,
    pub before_image: egui::ColorImage,
    pub after_image: egui::ColorImage,
    pub estimated_total_bytes: usize,
    pub error: Option<String>,
}

pub enum CompressJobEvent {
    Progress { done: usize, total: usize },
    Finished {
        output_path: PathBuf,
        original_bytes: usize,
        compressed_bytes: usize,
    },
    Cancelled,
    Error(String),
}

pub struct CompressModalState {
    pub file_name: String,
    pub source_path: Option<PathBuf>,
    pub source_bytes: Arc<Vec<u8>>,
    pub password: Option<String>,
    pub page_count: usize,
    pub preview_page: usize,
    pub show_before: bool,
    pub settings: CompressSettings,
    pub last_preview_settings: Option<(usize, CompressSettings)>,
    pub preview_generation: u64,
    pub preview_rx: Option<mpsc::Receiver<CompressPreviewResult>>,
    pub before_tex: Option<egui::TextureHandle>,
    pub after_tex: Option<egui::TextureHandle>,
    pub estimated_bytes: Option<usize>,
    pub preview_error: Option<String>,
    pub job_rx: Option<mpsc::Receiver<CompressJobEvent>>,
    pub job_cancel: Option<Arc<AtomicBool>>,
    pub job_progress: (usize, usize),
    pub job_error: Option<String>,
    pub open_after_save: bool,
    pub last_output_path: Option<PathBuf>,
    pub last_result_bytes: Option<(usize, usize)>,
}

impl CompressModalState {
    pub fn new(
        file_name: String,
        source_path: Option<PathBuf>,
        source_bytes: Arc<Vec<u8>>,
        password: Option<String>,
        page_count: usize,
        initial_page: usize,
    ) -> Self {
        Self {
            file_name,
            source_path,
            source_bytes,
            password,
            page_count: page_count.max(1),
            preview_page: initial_page.min(page_count.saturating_sub(1)),
            show_before: false,
            settings: CompressSettings::default(),
            last_preview_settings: None,
            preview_generation: 0,
            preview_rx: None,
            before_tex: None,
            after_tex: None,
            estimated_bytes: None,
            preview_error: None,
            job_rx: None,
            job_cancel: None,
            job_progress: (0, page_count.max(1)),
            job_error: None,
            open_after_save: true,
            last_output_path: None,
            last_result_bytes: None,
        }
    }

    pub fn is_working(&self) -> bool {
        self.job_rx.is_some()
    }

    pub fn original_bytes_len(&self) -> usize {
        self.source_bytes.len()
    }
}

/// Build the default compressed output path (`report.pdf` -> `report-compressed.pdf`).
pub fn compressed_copy_path(path: &Path) -> PathBuf {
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
    let file_name = if stem.to_ascii_lowercase().ends_with("-compressed") {
        format!("{stem}.{ext}")
    } else {
        format!("{stem}-compressed.{ext}")
    };
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(file_name),
        _ => PathBuf::from(file_name),
    }
}

pub fn format_file_size(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MB {
        format!("{:.2} MB", bytes as f64 / MB)
    } else if bytes as f64 >= KB {
        format!("{:.1} KB", bytes as f64 / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn spawn_compress_preview(
    ctx: egui::Context,
    generation: u64,
    source_bytes: Arc<Vec<u8>>,
    password: Option<String>,
    page_index: usize,
    page_count: usize,
    settings: CompressSettings,
) -> mpsc::Receiver<CompressPreviewResult> {
    let (tx, rx) = mpsc::channel();
    let settings = settings.sanitized();
    std::thread::spawn(move || {
        let res = (|| -> Result<(egui::ColorImage, egui::ColorImage, usize, usize), String> {
            let pdf = Pdf::new_with_password(source_bytes, password.as_deref().unwrap_or(""))
                .map_err(|e| format!("Failed to parse PDF for preview: {e}"))?;
            let (w, h, rgba, _, _) = render_page_rgba(&pdf, page_index, settings.dpi)?;
            let before_thumb = downsample_rgba_to_color_image(&rgba, w, h, PREVIEW_MAX_THUMB_DIM);

            let (encoded_jpeg, _is_gray, _after_w, _after_h) =
                enhance_and_encode_page(&rgba, w, h, settings)?;
            let page_jpeg_bytes = encoded_jpeg.len();

            // Decode the actual encoded JPEG so the user sees true quality, shadows, & noise!
            let (dw, dh, after_rgba) = crate::pdf_doc::decode_jpeg_to_rgba(&encoded_jpeg)?;
            let after_thumb = downsample_rgba_to_color_image(&after_rgba, dw, dh, PREVIEW_MAX_THUMB_DIM);

            let est_total = page_jpeg_bytes
                .saturating_mul(page_count.max(1))
                .saturating_add(1200 + page_count.max(1) * 420);
            Ok((before_thumb, after_thumb, est_total, page_jpeg_bytes))
        })();

        let msg = match res {
            Ok((before_image, after_image, estimated_total_bytes, _page_jpeg_bytes)) => {
                CompressPreviewResult {
                    generation,
                    before_image,
                    after_image,
                    estimated_total_bytes,
                    error: None,
                }
            }
            Err(err) => CompressPreviewResult {
                generation,
                before_image: egui::ColorImage::filled([1, 1], egui::Color32::WHITE),
                after_image: egui::ColorImage::filled([1, 1], egui::Color32::WHITE),
                estimated_total_bytes: 0,
                error: Some(err),
            },
        };
        let _ = tx.send(msg);
        ctx.request_repaint();
    });
    rx
}

pub fn spawn_compress_job(
    ctx: egui::Context,
    source_bytes: Arc<Vec<u8>>,
    password: Option<String>,
    settings: CompressSettings,
    output_path: PathBuf,
    cancel: Arc<AtomicBool>,
) -> mpsc::Receiver<CompressJobEvent> {
    let (tx, rx) = mpsc::channel();
    let settings = settings.sanitized();
    std::thread::spawn(move || {
        let orig_bytes = source_bytes.len();
        let result = compress_pdf_bytes(
            source_bytes,
            password.as_deref(),
            settings,
            &cancel,
            |done, total| {
                let _ = tx.send(CompressJobEvent::Progress { done, total });
                ctx.request_repaint();
            },
        );
        match result {
            Ok(Some(out_bytes)) => {
                if let Err(err) = std::fs::write(&output_path, &out_bytes) {
                    let _ = tx.send(CompressJobEvent::Error(format!(
                        "Failed to write '{}': {err}",
                        output_path.display()
                    )));
                } else {
                    let _ = tx.send(CompressJobEvent::Finished {
                        output_path,
                        original_bytes: orig_bytes,
                        compressed_bytes: out_bytes.len(),
                    });
                }
            }
            Ok(None) => {
                let _ = tx.send(CompressJobEvent::Cancelled);
            }
            Err(err) => {
                let _ = tx.send(CompressJobEvent::Error(err));
            }
        }
        ctx.request_repaint();
    });
    rx
}

/// Compress all pages of `source_bytes` according to `settings`.
/// Returns `Ok(None)` if cancelled via `cancel_flag`.
pub fn compress_pdf_bytes(
    source_bytes: Arc<Vec<u8>>,
    password: Option<&str>,
    settings: CompressSettings,
    cancel_flag: &AtomicBool,
    mut on_progress: impl FnMut(usize, usize),
) -> Result<Option<Vec<u8>>, String> {
    let settings = settings.sanitized();
    let pdf = Pdf::new_with_password(source_bytes, password.unwrap_or(""))
        .map_err(|e| format!("Failed to open PDF for compression: {e}"))?;
    let total = pdf.pages().len();
    if total == 0 {
        return Err("PDF contains no pages to compress.".to_string());
    }

    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut page_ids = Vec::with_capacity(total);

    for page_idx in 0..total {
        if cancel_flag.load(Ordering::Relaxed) {
            return Ok(None);
        }
        on_progress(page_idx, total);

        let (w_px, h_px, rgba, page_w_pt, page_h_pt) =
            render_page_rgba(&pdf, page_idx, settings.dpi)?;
        let (jpeg_bytes, is_gray, enc_w, enc_h) =
            enhance_and_encode_page(&rgba, w_px, h_px, settings)?;

        let img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => i64::from(enc_w),
                "Height" => i64::from(enc_h),
                "ColorSpace" => if is_gray { "DeviceGray" } else { "DeviceRGB" },
                "BitsPerComponent" => 8,
                "Filter" => "DCTDecode",
            },
            jpeg_bytes,
        ));

        let content_str = format!("q\n{page_w_pt:.3} 0 0 {page_h_pt:.3} 0 0 cm\n/Im0 Do\nQ\n");
        let mut content_stream = Stream::new(Dictionary::new(), content_str.into_bytes());
        let _ = content_stream.compress();
        let content_id = doc.add_object(content_stream);

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![
                0.0_f32.into(),
                0.0_f32.into(),
                page_w_pt.into(),
                page_h_pt.into(),
            ],
            "Resources" => dictionary! {
                "XObject" => dictionary! {
                    "Im0" => img_id,
                },
            },
            "Contents" => content_id,
        });
        page_ids.push(Object::Reference(page_id));
    }

    on_progress(total, total);

    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => page_ids,
        "Count" => total as i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.compress();

    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|e| format!("Failed to serialize compressed PDF: {e}"))?;
    Ok(Some(out))
}

fn render_page_rgba(
    pdf: &Pdf,
    page_index: usize,
    dpi: u32,
) -> Result<(u32, u32, Vec<u8>, f32, f32), String> {
    let page = pdf
        .pages()
        .get(page_index)
        .ok_or_else(|| format!("Page {} out of bounds", page_index + 1))?;
    let (base_w, base_h) = page.render_dimensions();
    let page_w_pt = base_w.max(1.0);
    let page_h_pt = base_h.max(1.0);

    let mut scale = (dpi as f32 / 72.0).max(0.25);
    let max_dim = (page_w_pt * scale).max(page_h_pt * scale);
    if max_dim > MAX_COMPRESS_PIXEL_DIM {
        scale *= MAX_COMPRESS_PIXEL_DIM / max_dim;
    }

    let interp_settings = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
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
    let width = pixmap.width().max(1) as u32;
    let height = pixmap.height().max(1) as u32;
    let rgba = pixmap.data_as_u8_slice().to_vec();
    Ok((width, height, rgba, page_w_pt, page_h_pt))
}

fn downsample_rgba_to_color_image(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    max_dim: u32,
) -> egui::ColorImage {
    let max_src = src_w.max(src_h).max(1);
    let (dst_w, dst_h) = if max_src <= max_dim {
        (src_w.max(1), src_h.max(1))
    } else {
        let ratio = max_dim as f32 / max_src as f32;
        (
            ((src_w as f32 * ratio).round() as u32).max(1),
            ((src_h as f32 * ratio).round() as u32).max(1),
        )
    };
    let mut pixels = Vec::with_capacity((dst_w * dst_h * 4) as usize);
    for dy in 0..dst_h {
        let sy = ((dy as f32 + 0.5) * src_h as f32 / dst_h as f32) as u32;
        let sy = sy.min(src_h.saturating_sub(1));
        for dx in 0..dst_w {
            let sx = ((dx as f32 + 0.5) * src_w as f32 / dst_w as f32) as u32;
            let sx = sx.min(src_w.saturating_sub(1));
            let i = ((sy * src_w + sx) * 4) as usize;
            let a = rgba[i + 3] as f32 / 255.0;
            let r = (rgba[i] as f32 * a + 255.0 * (1.0 - a)).round() as u8;
            let g = (rgba[i + 1] as f32 * a + 255.0 * (1.0 - a)).round() as u8;
            let b = (rgba[i + 2] as f32 * a + 255.0 * (1.0 - a)).round() as u8;
            pixels.extend_from_slice(&[r, g, b, 255]);
        }
    }
    egui::ColorImage::from_rgba_unmultiplied([dst_w as usize, dst_h as usize], &pixels)
}

/// Apply desaturation, shadow removal, noise cleanup, and contrast boost, then encode as a
/// compact standard Baseline JPEG (`DCTDecode`).
pub fn enhance_and_encode_page(
    rgba: &[u8],
    width: u32,
    height: u32,
    settings: CompressSettings,
) -> Result<(Vec<u8>, bool, u32, u32), String> {
    let settings = settings.sanitized();
    let w = width as usize;
    let h = height as usize;
    let n = w * h;
    if rgba.len() < n * 4 || w == 0 || h == 0 {
        return Err("Invalid page pixel buffer for compression".to_string());
    }

    if settings.desaturate {
        let mut gray = Vec::with_capacity(n);
        for px in rgba.chunks_exact(4).take(n) {
            let a = px[3] as f32 / 255.0;
            let r = px[0] as f32 * a + 255.0 * (1.0 - a);
            let g = px[1] as f32 * a + 255.0 * (1.0 - a);
            let b = px[2] as f32 * a + 255.0 * (1.0 - a);
            let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            gray.push(l.round().clamp(0.0, 255.0) as u8);
        }
        apply_shadow_removal_gray(&mut gray, w, h, settings.remove_shadows);
        apply_noise_cleanup_gray(&mut gray, w, h, settings.remove_noise);
        if settings.bw_contrast {
            apply_scan_contrast_gray(&mut gray);
        }
        let jpeg = encode_jpeg_gray(&gray, width, height, settings.image_quality);
        Ok((jpeg, true, width, height))
    } else {
        let mut rgb = Vec::with_capacity(n * 3);
        for px in rgba.chunks_exact(4).take(n) {
            let a = px[3] as f32 / 255.0;
            rgb.push((px[0] as f32 * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0) as u8);
            rgb.push((px[1] as f32 * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0) as u8);
            rgb.push((px[2] as f32 * a + 255.0 * (1.0 - a)).round().clamp(0.0, 255.0) as u8);
        }
        apply_shadow_removal_rgb(&mut rgb, w, h, settings.remove_shadows);
        apply_noise_cleanup_rgb(&mut rgb, w, h, settings.remove_noise);
        if settings.bw_contrast {
            apply_scan_contrast_rgb(&mut rgb);
        }
        let jpeg = encode_jpeg_rgb(&rgb, width, height, settings.image_quality);
        Ok((jpeg, false, width, height))
    }
}

/// Build a smooth low-resolution illumination map estimating the local paper background (so dark
/// text strokes do not pull the estimated background downward).
fn estimate_background_grid(luma: &[u8], w: usize, h: usize) -> (Vec<f32>, usize, usize) {
    let cell = ((w.max(h)) / 40).clamp(8, 36);
    let gw = w.div_ceil(cell).max(1);
    let gh = h.div_ceil(cell).max(1);
    let mut grid = vec![255.0_f32; gw * gh];
    let mut scratch = Vec::with_capacity(cell * cell);

    for gy in 0..gh {
        let y0 = gy * cell;
        let y1 = (y0 + cell).min(h);
        for gx in 0..gw {
            let x0 = gx * cell;
            let x1 = (x0 + cell).min(w);
            scratch.clear();
            // Sample every 2nd pixel inside large cells for speed while capturing true paper tone.
            let step = if cell >= 16 { 2 } else { 1 };
            let mut y = y0;
            while y < y1 {
                let row = y * w;
                let mut x = x0;
                while x < x1 {
                    scratch.push(luma[row + x]);
                    x += step;
                }
                y += step;
            }
            if !scratch.is_empty() {
                scratch.sort_unstable();
                // 88th percentile catches the true bright paper even when dense text fills a cell.
                let idx = ((scratch.len() - 1) * 88) / 100;
                grid[gy * gw + gx] = f32::from(scratch[idx]).max(48.0);
            }
        }
    }

    // Two light box-blur passes smooth tile seams into a natural lighting gradient.
    let mut tmp = vec![255.0_f32; gw * gh];
    for _ in 0..2 {
        for gy in 0..gh {
            for gx in 0..gw {
                let mut sum = 0.0_f32;
                let mut cnt = 0.0_f32;
                for dy in -1_isize..=1 {
                    let ny = gy as isize + dy;
                    if ny < 0 || ny >= gh as isize {
                        continue;
                    }
                    for dx in -1_isize..=1 {
                        let nx = gx as isize + dx;
                        if nx < 0 || nx >= gw as isize {
                            continue;
                        }
                        sum += grid[ny as usize * gw + nx as usize];
                        cnt += 1.0;
                    }
                }
                tmp[gy * gw + gx] = sum / cnt;
            }
        }
        std::mem::swap(&mut grid, &mut tmp);
    }

    (grid, gw, gh)
}

fn sample_grid_bilinear(grid: &[f32], gw: usize, gh: usize, x: usize, y: usize, w: usize, h: usize) -> f32 {
    let fx = if gw <= 1 {
        0.0
    } else {
        (x as f32 / (w.max(1) - 1).max(1) as f32) * (gw - 1) as f32
    };
    let fy = if gh <= 1 {
        0.0
    } else {
        (y as f32 / (h.max(1) - 1).max(1) as f32) * (gh - 1) as f32
    };
    let x0 = (fx.floor() as usize).min(gw - 1);
    let y0 = (fy.floor() as usize).min(gh - 1);
    let x1 = (x0 + 1).min(gw - 1);
    let y1 = (y0 + 1).min(gh - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let top = grid[y0 * gw + x0] * (1.0 - tx) + grid[y0 * gw + x1] * tx;
    let bot = grid[y1 * gw + x0] * (1.0 - tx) + grid[y1 * gw + x1] * tx;
    (top * (1.0 - ty) + bot * ty).max(48.0)
}

fn apply_shadow_removal_gray(gray: &mut [u8], w: usize, h: usize, strength: f32) {
    if strength <= 0.01 {
        return;
    }
    let (grid, gw, gh) = estimate_background_grid(gray, w, h);
    let s = strength.clamp(0.0, 1.0);
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let bg = sample_grid_bilinear(&grid, gw, gh, x, y, w, h);
            let orig = f32::from(gray[row + x]);
            let norm = (orig * (255.0 / bg)).min(255.0);
            gray[row + x] = (orig * (1.0 - s) + norm * s).round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn apply_shadow_removal_rgb(rgb: &mut [u8], w: usize, h: usize, strength: f32) {
    if strength <= 0.01 {
        return;
    }
    let mut luma = Vec::with_capacity(w * h);
    for px in rgb.chunks_exact(3) {
        let l = 0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2]);
        luma.push(l.round().clamp(0.0, 255.0) as u8);
    }
    let (grid, gw, gh) = estimate_background_grid(&luma, w, h);
    let s = strength.clamp(0.0, 1.0);
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let bg = sample_grid_bilinear(&grid, gw, gh, x, y, w, h);
            let gain = 1.0 + (255.0 / bg - 1.0) * s;
            let idx = (row + x) * 3;
            rgb[idx] = (f32::from(rgb[idx]) * gain).round().clamp(0.0, 255.0) as u8;
            rgb[idx + 1] = (f32::from(rgb[idx + 1]) * gain).round().clamp(0.0, 255.0) as u8;
            rgb[idx + 2] = (f32::from(rgb[idx + 2]) * gain).round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn apply_noise_cleanup_gray(gray: &mut [u8], w: usize, h: usize, strength: f32) {
    if strength <= 0.01 {
        return;
    }
    let s = strength.clamp(0.0, 1.0);
    let thresh = (10.0 + 38.0 * s).round() as i32;
    let white_cut = 255.0 - 58.0 * s;
    let src = gray.to_vec();

    for y in 0..h {
        let y0 = y.saturating_sub(1);
        let y1 = (y + 1).min(h - 1);
        for x in 0..w {
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(w - 1);
            let center = i32::from(src[y * w + x]);
            let mut sum = 0i32;
            let mut cnt = 0i32;
            for ny in y0..=y1 {
                let row = ny * w;
                for nx in x0..=x1 {
                    let v = i32::from(src[row + nx]);
                    if (v - center).abs() <= thresh {
                        sum += v;
                        cnt += 1;
                    }
                }
            }
            let mut cleaned = if cnt > 0 {
                sum as f32 / cnt as f32
            } else {
                center as f32
            };
            // Softly snap near-white speckles & paper grain to pure 255 white.
            if cleaned >= white_cut {
                cleaned = 255.0;
            }
            gray[y * w + x] = cleaned.round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn apply_noise_cleanup_rgb(rgb: &mut [u8], w: usize, h: usize, strength: f32) {
    if strength <= 0.01 {
        return;
    }
    let s = strength.clamp(0.0, 1.0);
    let thresh = (12.0 + 42.0 * s).round() as i32;
    let white_cut = 255.0 - 55.0 * s;
    let src = rgb.to_vec();

    for y in 0..h {
        let y0 = y.saturating_sub(1);
        let y1 = (y + 1).min(h - 1);
        for x in 0..w {
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(w - 1);
            let ci = (y * w + x) * 3;
            let cr = i32::from(src[ci]);
            let cg = i32::from(src[ci + 1]);
            let cb = i32::from(src[ci + 2]);
            let mut sr = 0i32;
            let mut sg = 0i32;
            let mut sb = 0i32;
            let mut cnt = 0i32;
            for ny in y0..=y1 {
                let row = ny * w;
                for nx in x0..=x1 {
                    let ni = (row + nx) * 3;
                    let nr = i32::from(src[ni]);
                    let ng = i32::from(src[ni + 1]);
                    let nb = i32::from(src[ni + 2]);
                    let diff = (nr - cr).abs().max((ng - cg).abs()).max((nb - cb).abs());
                    if diff <= thresh {
                        sr += nr;
                        sg += ng;
                        sb += nb;
                        cnt += 1;
                    }
                }
            }
            let (mut r, mut g, mut b) = if cnt > 0 {
                (sr as f32 / cnt as f32, sg as f32 / cnt as f32, sb as f32 / cnt as f32)
            } else {
                (cr as f32, cg as f32, cb as f32)
            };
            let min_c = r.min(g).min(b);
            if min_c >= white_cut {
                r = 255.0;
                g = 255.0;
                b = 255.0;
            }
            rgb[ci] = r.round().clamp(0.0, 255.0) as u8;
            rgb[ci + 1] = g.round().clamp(0.0, 255.0) as u8;
            rgb[ci + 2] = b.round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn apply_scan_contrast_gray(gray: &mut [u8]) {
    for v in gray.iter_mut() {
        let t = ((f32::from(*v) - 62.0) / (212.0 - 62.0)).clamp(0.0, 1.0);
        // Gentle smoothstep keeps anti-aliased text edges crisp while making paper pure white.
        let s = t * t * (3.0 - 2.0 * t);
        *v = (s * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

fn apply_scan_contrast_rgb(rgb: &mut [u8]) {
    for v in rgb.iter_mut() {
        let t = ((f32::from(*v) - 58.0) / (214.0 - 58.0)).clamp(0.0, 1.0);
        let s = t * t * (3.0 - 2.0 * t);
        *v = (s * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

// ================================================================================================
// Minimal pure-Rust Baseline JPEG (`SOF0` / `DCTDecode`) Encoder (Annex K standard tables)
// ================================================================================================

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const STD_LUMA_QUANT: [u8; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113,
    92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

const STD_CHROMA_QUANT: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

const STD_DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const STD_DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const STD_AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const STD_AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

const STD_DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const STD_DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const STD_AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const STD_AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

struct HuffmanTables {
    dc_luma: [(u16, u8); 256],
    ac_luma: [(u16, u8); 256],
    dc_chroma: [(u16, u8); 256],
    ac_chroma: [(u16, u8); 256],
    dct_cos: [[f32; 8]; 8],
}

fn build_huff_table(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut table = [(0u16, 0u8); 256];
    let mut code = 0u16;
    let mut idx = 0usize;
    for (len_idx, &count) in bits.iter().enumerate() {
        let len = (len_idx + 1) as u8;
        for _ in 0..count {
            if idx < vals.len() {
                table[vals[idx] as usize] = (code, len);
                idx += 1;
            }
            code = code.wrapping_add(1);
        }
        code <<= 1;
    }
    table
}

fn jpeg_tables() -> &'static HuffmanTables {
    static TABLES: OnceLock<HuffmanTables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut dct_cos = [[0.0_f32; 8]; 8];
        for (u, row) in dct_cos.iter_mut().enumerate() {
            let cu = if u == 0 {
                std::f32::consts::FRAC_1_SQRT_2
            } else {
                1.0
            };
            for (x, slot) in row.iter_mut().enumerate() {
                *slot = 0.5
                    * cu
                    * (((2 * x + 1) * u) as f32 * std::f32::consts::PI / 16.0).cos();
            }
        }
        HuffmanTables {
            dc_luma: build_huff_table(&STD_DC_LUMA_BITS, &STD_DC_LUMA_VALS),
            ac_luma: build_huff_table(&STD_AC_LUMA_BITS, &STD_AC_LUMA_VALS),
            dc_chroma: build_huff_table(&STD_DC_CHROMA_BITS, &STD_DC_CHROMA_VALS),
            ac_chroma: build_huff_table(&STD_AC_CHROMA_BITS, &STD_AC_CHROMA_VALS),
            dct_cos,
        }
    })
}

fn scale_quant_table(base: &[u8; 64], quality: u8) -> [u8; 64] {
    let q = i32::from(quality.clamp(1, 100));
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut out = [1u8; 64];
    for i in 0..64 {
        let v = (i32::from(base[i]) * scale + 50) / 100;
        out[i] = v.clamp(1, 255) as u8;
    }
    out
}

struct BitWriter {
    buf: Vec<u8>,
    bit_buf: u64,
    bit_count: u8,
}

impl BitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
            bit_buf: 0,
            bit_count: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, bits: u16, count: u8) {
        self.bit_buf = (self.bit_buf << count) | u64::from(bits);
        self.bit_count += count;
        while self.bit_count >= 8 {
            self.bit_count -= 8;
            let byte = ((self.bit_buf >> self.bit_count) & 0xFF) as u8;
            self.buf.push(byte);
            if byte == 0xFF {
                self.buf.push(0x00);
            }
        }
    }

    fn flush_ones(&mut self) {
        if self.bit_count > 0 {
            let rem = 8 - self.bit_count;
            let pad = (1u16 << rem) - 1;
            self.write_bits(pad, rem);
        }
    }
}

#[inline]
fn coeff_category(v: i32) -> (u8, u16) {
    if v == 0 {
        return (0, 0);
    }
    let abs_v = v.abs() as u32;
    let bits = (32 - abs_v.leading_zeros()) as u8;
    let code = if v > 0 {
        abs_v as u16
    } else {
        ((1u32 << bits) - 1 - abs_v) as u16
    };
    (bits, code)
}

fn encode_dct_block(
    block: &[f32; 64],
    quant_inv: &[f32; 64],
    dc_table: &[(u16, u8); 256],
    ac_table: &[(u16, u8); 256],
    cos: &[[f32; 8]; 8],
    prev_dc: &mut i32,
    bw: &mut BitWriter,
) {
    // Separable 2D Forward DCT: rows then columns.
    let mut tmp = [0.0_f32; 64];
    for y in 0..8 {
        let row = y * 8;
        for u in 0..8 {
            let cu = &cos[u];
            tmp[row + u] = block[row] * cu[0]
                + block[row + 1] * cu[1]
                + block[row + 2] * cu[2]
                + block[row + 3] * cu[3]
                + block[row + 4] * cu[4]
                + block[row + 5] * cu[5]
                + block[row + 6] * cu[6]
                + block[row + 7] * cu[7];
        }
    }
    let mut qcoef = [0i32; 64];
    for v in 0..8 {
        let cv = &cos[v];
        for u in 0..8 {
            let val = tmp[u] * cv[0]
                + tmp[8 + u] * cv[1]
                + tmp[16 + u] * cv[2]
                + tmp[24 + u] * cv[3]
                + tmp[32 + u] * cv[4]
                + tmp[40 + u] * cv[5]
                + tmp[48 + u] * cv[6]
                + tmp[56 + u] * cv[7];
            let idx = v * 8 + u;
            qcoef[idx] = (val * quant_inv[idx]).round() as i32;
        }
    }

    // DC coefficient (differential)
    let dc = qcoef[0];
    let diff = dc - *prev_dc;
    *prev_dc = dc;
    let (dc_cat, dc_bits) = coeff_category(diff);
    let (hc, hl) = dc_table[dc_cat as usize];
    bw.write_bits(hc, hl);
    if dc_cat > 0 {
        bw.write_bits(dc_bits, dc_cat);
    }

    // AC coefficients in zig-zag order
    let mut zero_run = 0u8;
    for &zz in &ZIGZAG[1..] {
        let ac = qcoef[zz];
        if ac == 0 {
            zero_run += 1;
        } else {
            while zero_run >= 16 {
                let (zc, zl) = ac_table[0xF0];
                bw.write_bits(zc, zl);
                zero_run -= 16;
            }
            let (cat, bits) = coeff_category(ac);
            let sym = ((zero_run << 4) | cat) as usize;
            let (hc, hl) = ac_table[sym];
            bw.write_bits(hc, hl);
            bw.write_bits(bits, cat);
            zero_run = 0;
        }
    }
    if zero_run > 0 {
        let (ec, el) = ac_table[0x00]; // EOB
        bw.write_bits(ec, el);
    }
}

fn write_u16_be(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn write_dht(out: &mut Vec<u8>, class_id: u8, bits: &[u8; 16], vals: &[u8]) {
    out.extend_from_slice(&[0xFF, 0xC4]);
    write_u16_be(out, (2 + 1 + 16 + vals.len()) as u16);
    out.push(class_id);
    out.extend_from_slice(bits);
    out.extend_from_slice(vals);
}

fn write_jfif_header(out: &mut Vec<u8>) {
    out.extend_from_slice(&[
        0xFF, 0xD8, // SOI
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00,
    ]);
}

/// Encode an 8-bit grayscale buffer into a standard Baseline JPEG (`DCTDecode`, `/DeviceGray`).
pub fn encode_jpeg_gray(gray: &[u8], width: u32, height: u32, quality: u8) -> Vec<u8> {
    let tables = jpeg_tables();
    let luma_q = scale_quant_table(&STD_LUMA_QUANT, quality);
    let mut luma_q_zz = [0u8; 64];
    let mut luma_inv = [0.0_f32; 64];
    for i in 0..64 {
        luma_q_zz[i] = luma_q[ZIGZAG[i]];
        luma_inv[i] = 1.0 / f32::from(luma_q[i]);
    }

    let mut out = Vec::with_capacity((gray.len() / 6).max(512));
    write_jfif_header(&mut out);

    // DQT
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, 0x00]);
    out.extend_from_slice(&luma_q_zz);

    // SOF0 (1 component, 1x1)
    out.extend_from_slice(&[0xFF, 0xC0, 0x00, 11, 8]);
    write_u16_be(&mut out, height as u16);
    write_u16_be(&mut out, width as u16);
    out.extend_from_slice(&[1, 1, 0x11, 0]);

    // DHT
    write_dht(&mut out, 0x00, &STD_DC_LUMA_BITS, &STD_DC_LUMA_VALS);
    write_dht(&mut out, 0x10, &STD_AC_LUMA_BITS, &STD_AC_LUMA_VALS);

    // SOS
    out.extend_from_slice(&[0xFF, 0xDA, 0x00, 8, 1, 1, 0x00, 0, 63, 0]);

    let w = width as usize;
    let h = height as usize;
    let mut bw = BitWriter::new((gray.len() / 8).max(256));
    let mut prev_dc = 0i32;
    let mut block = [0.0_f32; 64];

    for by in (0..h).step_by(8) {
        for bx in (0..w).step_by(8) {
            for dy in 0..8 {
                let sy = (by + dy).min(h - 1);
                let row = sy * w;
                for dx in 0..8 {
                    let sx = (bx + dx).min(w - 1);
                    block[dy * 8 + dx] = f32::from(gray[row + sx]) - 128.0;
                }
            }
            encode_dct_block(
                &block,
                &luma_inv,
                &tables.dc_luma,
                &tables.ac_luma,
                &tables.dct_cos,
                &mut prev_dc,
                &mut bw,
            );
        }
    }
    bw.flush_ones();
    out.extend_from_slice(&bw.buf);
    out.extend_from_slice(&[0xFF, 0xD9]); // EOI
    out
}

/// Encode an RGB24 buffer into a standard 4:2:0 Baseline JPEG (`DCTDecode`, `/DeviceRGB`).
pub fn encode_jpeg_rgb(rgb: &[u8], width: u32, height: u32, quality: u8) -> Vec<u8> {
    let tables = jpeg_tables();
    let luma_q = scale_quant_table(&STD_LUMA_QUANT, quality);
    let chroma_q = scale_quant_table(&STD_CHROMA_QUANT, quality);
    let mut luma_q_zz = [0u8; 64];
    let mut chroma_q_zz = [0u8; 64];
    let mut luma_inv = [0.0_f32; 64];
    let mut chroma_inv = [0.0_f32; 64];
    for i in 0..64 {
        luma_q_zz[i] = luma_q[ZIGZAG[i]];
        chroma_q_zz[i] = chroma_q[ZIGZAG[i]];
        luma_inv[i] = 1.0 / f32::from(luma_q[i]);
        chroma_inv[i] = 1.0 / f32::from(chroma_q[i]);
    }

    let mut out = Vec::with_capacity((rgb.len() / 8).max(1024));
    write_jfif_header(&mut out);

    // DQT (Y = 0, Chroma = 1)
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, 0x00]);
    out.extend_from_slice(&luma_q_zz);
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, 0x01]);
    out.extend_from_slice(&chroma_q_zz);

    // SOF0 (3 components, 4:2:0: Y=2x2, Cb=1x1, Cr=1x1)
    out.extend_from_slice(&[0xFF, 0xC0, 0x00, 17, 8]);
    write_u16_be(&mut out, height as u16);
    write_u16_be(&mut out, width as u16);
    out.extend_from_slice(&[3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);

    // DHT
    write_dht(&mut out, 0x00, &STD_DC_LUMA_BITS, &STD_DC_LUMA_VALS);
    write_dht(&mut out, 0x10, &STD_AC_LUMA_BITS, &STD_AC_LUMA_VALS);
    write_dht(&mut out, 0x01, &STD_DC_CHROMA_BITS, &STD_DC_CHROMA_VALS);
    write_dht(&mut out, 0x11, &STD_AC_CHROMA_BITS, &STD_AC_CHROMA_VALS);

    // SOS
    out.extend_from_slice(&[0xFF, 0xDA, 0x00, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let w = width as usize;
    let h = height as usize;
    let mut bw = BitWriter::new((rgb.len() / 10).max(512));
    let mut prev_dc_y = 0i32;
    let mut prev_dc_cb = 0i32;
    let mut prev_dc_cr = 0i32;

    let mut y_block = [0.0_f32; 64];
    let mut cb_block = [0.0_f32; 64];
    let mut cr_block = [0.0_f32; 64];

    for my in (0..h).step_by(16) {
        for mx in (0..w).step_by(16) {
            // 4 luminance blocks (TL, TR, BL, BR)
            for &(ox, oy) in &[(0, 0), (8, 0), (0, 8), (8, 8)] {
                for dy in 0..8 {
                    let sy = (my + oy + dy).min(h - 1);
                    let row = sy * w;
                    for dx in 0..8 {
                        let sx = (mx + ox + dx).min(w - 1);
                        let i = (row + sx) * 3;
                        let r = f32::from(rgb[i]);
                        let g = f32::from(rgb[i + 1]);
                        let b = f32::from(rgb[i + 2]);
                        y_block[dy * 8 + dx] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                    }
                }
                encode_dct_block(
                    &y_block,
                    &luma_inv,
                    &tables.dc_luma,
                    &tables.ac_luma,
                    &tables.dct_cos,
                    &mut prev_dc_y,
                    &mut bw,
                );
            }

            // Subsampled 4:2:0 Cb and Cr blocks (each cell averages 2x2 pixels).
            for dy in 0..8 {
                let sy0 = (my + dy * 2).min(h - 1);
                let sy1 = (my + dy * 2 + 1).min(h - 1);
                for dx in 0..8 {
                    let sx0 = (mx + dx * 2).min(w - 1);
                    let sx1 = (mx + dx * 2 + 1).min(w - 1);
                    let i00 = (sy0 * w + sx0) * 3;
                    let i10 = (sy0 * w + sx1) * 3;
                    let i01 = (sy1 * w + sx0) * 3;
                    let i11 = (sy1 * w + sx1) * 3;
                    let r = 0.25
                        * (f32::from(rgb[i00])
                            + f32::from(rgb[i10])
                            + f32::from(rgb[i01])
                            + f32::from(rgb[i11]));
                    let g = 0.25
                        * (f32::from(rgb[i00 + 1])
                            + f32::from(rgb[i10 + 1])
                            + f32::from(rgb[i01 + 1])
                            + f32::from(rgb[i11 + 1]));
                    let b = 0.25
                        * (f32::from(rgb[i00 + 2])
                            + f32::from(rgb[i10 + 2])
                            + f32::from(rgb[i01 + 2])
                            + f32::from(rgb[i11 + 2]));
                    let idx = dy * 8 + dx;
                    cb_block[idx] = -0.168736 * r - 0.331264 * g + 0.5 * b;
                    cr_block[idx] = 0.5 * r - 0.418688 * g - 0.081312 * b;
                }
            }
            encode_dct_block(
                &cb_block,
                &chroma_inv,
                &tables.dc_chroma,
                &tables.ac_chroma,
                &tables.dct_cos,
                &mut prev_dc_cb,
                &mut bw,
            );
            encode_dct_block(
                &cr_block,
                &chroma_inv,
                &tables.dc_chroma,
                &tables.ac_chroma,
                &tables.dct_cos,
                &mut prev_dc_cr,
                &mut bw,
            );
        }
    }
    bw.flush_ones();
    out.extend_from_slice(&bw.buf);
    out.extend_from_slice(&[0xFF, 0xD9]); // EOI
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_copy_path_appends_suffix_cleanly() {
        assert_eq!(
            compressed_copy_path(Path::new(r"C:\Docs\scan.pdf")),
            PathBuf::from(r"C:\Docs\scan-compressed.pdf")
        );
        assert_eq!(
            compressed_copy_path(Path::new(r"C:\Docs\scan-compressed.pdf")),
            PathBuf::from(r"C:\Docs\scan-compressed.pdf")
        );
    }

    #[test]
    fn jpeg_encoder_roundtrips_through_hayro_for_rgb_and_gray() {
        let w = 48u32;
        let h = 36u32;
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        let mut gray = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let r = ((x * 5) % 256) as u8;
                let g = ((y * 7) % 256) as u8;
                let b = (((x + y) * 3) % 256) as u8;
                rgb.extend_from_slice(&[r, g, b]);
                gray.push(r);
            }
        }

        let jpg_rgb = encode_jpeg_rgb(&rgb, w, h, 75);
        let (dw, dh, decoded_rgb) =
            crate::pdf_doc::decode_jpeg_to_rgba(&jpg_rgb).expect("hayro decode rgb jpeg");
        assert_eq!((dw, dh), (w, h));
        assert_eq!(decoded_rgb.len(), (w * h * 4) as usize);

        let jpg_gray = encode_jpeg_gray(&gray, w, h, 70);
        let (gw, gh, decoded_gray) =
            crate::pdf_doc::decode_jpeg_to_rgba(&jpg_gray).expect("hayro decode gray jpeg");
        assert_eq!((gw, gh), (w, h));
        assert_eq!(decoded_gray.len(), (w * h * 4) as usize);
        assert!(jpg_gray.len() < jpg_rgb.len());
    }

    #[test]
    fn shadow_and_noise_removal_whitens_uneven_background() {
        let w = 64usize;
        let h = 64usize;
        // Left side dark shadow (130), right side bright paper (240), tiny speckles.
        let mut gray = vec![0u8; w * h];
        for y in 0..h {
            for x in 0..w {
                let bg = 130.0 + (x as f32 / (w - 1) as f32) * 110.0;
                let speck = if (x + y) % 13 == 0 { -12.0 } else { 0.0 };
                gray[y * w + x] = (bg + speck).clamp(0.0, 255.0) as u8;
            }
        }
        // Dark text stroke in the shadowed region must remain dark!
        for y in 24..40 {
            gray[y * w + 12] = 20;
            gray[y * w + 13] = 20;
        }
        apply_shadow_removal_gray(&mut gray, w, h, 1.0);
        apply_noise_cleanup_gray(&mut gray, w, h, 0.7);
        assert!(gray[10 * w + 4] > 235, "shadowed paper should whiten");
        assert!(gray[32 * w + 12] < 80, "dark text must stay dark");
    }

    #[test]
    fn compress_pdf_bytes_produces_valid_multipage_pdf() {
        // Build a minimal 2-page PDF.
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let mut kids = Vec::new();
        for _ in 0..2 {
            let pid = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 300.into(), 200.into()],
            });
            kids.push(Object::Reference(pid));
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => 2,
            }),
        );
        let root = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", root);
        let mut src = Vec::new();
        doc.save_to(&mut src).expect("save src pdf");

        let cancel = AtomicBool::new(false);
        let out = compress_pdf_bytes(
            Arc::new(src),
            None,
            CompressSettings::clean_scan(),
            &cancel,
            |_, _| {},
        )
        .expect("compress pdf")
        .expect("not cancelled");

        let reopened = Document::load_mem(&out).expect("reload compressed pdf");
        assert_eq!(reopened.get_pages().len(), 2);
        let hayro_pdf = Pdf::new(Arc::new(out)).expect("hayro open compressed pdf");
        assert_eq!(hayro_pdf.pages().len(), 2);
    }
}
