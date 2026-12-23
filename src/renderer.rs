use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};

const MAX_CACHED_TEXTURES: usize = 24;
const MAX_CACHED_THUMBNAILS: usize = 96;
const MAX_RASTER_DIM: f32 = 4096.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    page_index: usize,
    scale_milli: u32,
}

struct CachedPage {
    texture: egui::TextureHandle,
    image: Arc<egui::ColorImage>,
    base_size: egui::Vec2,
    last_used: u64,
}

/// Output handle and layout size for a rendered PDF page.
pub struct RenderedPage {
    pub texture_id: egui::TextureId,
    /// CPU-side rasterized page pixels (used for accurate live Multiply blend previews).
    pub image: Arc<egui::ColorImage>,
    /// Unscaled page dimensions in PDF points `(width, height)`.
    pub base_size: egui::Vec2,
    /// Logical display size in egui points `(width * zoom, height * zoom)`.
    pub display_size: egui::Vec2,
}

/// Renders PDF pages via `hayro` and caches `egui::TextureHandle`s per page and zoom level.
pub struct PdfRenderer {
    doc_revision: u64,
    doc_password: Option<String>,
    pdf: Option<Arc<Pdf>>,
    interpreter_settings: InterpreterSettings,
    render_settings: RenderSettings,
    cache: HashMap<CacheKey, CachedPage>,
    thumbnail_cache: HashMap<usize, (egui::TextureHandle, egui::Vec2)>,
    page_preview_pdfs: HashMap<usize, Arc<Pdf>>,
    access_tick: u64,
}

impl Default for PdfRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl PdfRenderer {
    pub fn new() -> Self {
        Self {
            doc_revision: 0,
            doc_password: None,
            pdf: None,
            interpreter_settings: InterpreterSettings::default(),
            render_settings: RenderSettings::default(),
            cache: HashMap::new(),
            thumbnail_cache: HashMap::new(),
            page_preview_pdfs: HashMap::new(),
            access_tick: 0,
        }
    }

    /// Synchronize the renderer with the active `PdfDoc` revision, raw bytes, and optional password.
    pub fn sync_document(
        &mut self,
        revision: u64,
        raw_bytes: Option<&Arc<Vec<u8>>>,
        password: Option<&str>,
    ) -> Result<(), String> {
        let same_pw = self.doc_password.as_deref() == password;
        if revision == self.doc_revision && raw_bytes.is_some() == self.pdf.is_some() && same_pw {
            return Ok(());
        }

        self.cache.clear();
        self.thumbnail_cache.clear();
        self.page_preview_pdfs.clear();
        self.doc_revision = revision;
        self.doc_password = password.map(str::to_string);

        match raw_bytes {
            Some(bytes) => {
                let pdf = Pdf::new_with_password(Arc::clone(bytes), password.unwrap_or(""))
                    .map_err(|err| format!("Hayro failed to open PDF: {err}"))?;
                self.pdf = Some(Arc::new(pdf));
            }
            None => {
                self.pdf = None;
            }
        }
        Ok(())
    }

    /// Return the unscaled dimensions (in PDF points) of `page_index`, if loaded.
    pub fn page_base_size(&self, page_index: usize) -> Option<egui::Vec2> {
        let pdf = self.pdf.as_ref()?;
        let page = pdf.pages().get(page_index)?;
        let (w, h) = page.render_dimensions();
        Some(egui::vec2(w.max(1.0), h.max(1.0)))
    }

    /// Override rendering of a single page with stripped preview PDF bytes (used to hide
    /// original text cleanly in live Edit Text preview without opaque white-box patches).
    pub fn set_page_preview_pdf(
        &mut self,
        page_index: usize,
        bytes: Option<Vec<u8>>,
        password: Option<&str>,
    ) {
        self.cache.retain(|k, _| k.page_index != page_index);
        self.thumbnail_cache.remove(&page_index);
        match bytes {
            Some(buf) => {
                if let Ok(pdf) = Pdf::new_with_password(Arc::new(buf), password.unwrap_or("")) {
                    self.page_preview_pdfs.insert(page_index, Arc::new(pdf));
                }
            }
            None => {
                self.page_preview_pdfs.remove(&page_index);
            }
        }
    }

    /// Return a cached texture for `page_index` at `zoom`, or rasterize and cache it on demand.
    pub fn get_or_render_page(
        &mut self,
        ctx: &egui::Context,
        page_index: usize,
        zoom: f32,
    ) -> Result<RenderedPage, String> {
        let pdf = self
            .page_preview_pdfs
            .get(&page_index)
            .or(self.pdf.as_ref())
            .ok_or_else(|| "No PDF document loaded".to_string())?;
        let pages = pdf.pages();
        let page = pages
            .get(page_index)
            .ok_or_else(|| format!("Page index {page_index} out of bounds"))?;

        let (base_w, base_h) = page.render_dimensions();
        let base_w = base_w.max(1.0);
        let base_h = base_h.max(1.0);

        let ppp = ctx.pixels_per_point().max(1.0);
        let max_scale_w = MAX_RASTER_DIM / base_w;
        let max_scale_h = MAX_RASTER_DIM / base_h;
        let max_scale = max_scale_w.min(max_scale_h).max(0.25);
        let effective_scale = (zoom * ppp).clamp(0.1, max_scale);
        let scale_milli = (effective_scale * 1000.0).round() as u32;

        let key = CacheKey {
            page_index,
            scale_milli,
        };

        self.access_tick = self.access_tick.saturating_add(1);
        let tick = self.access_tick;

        if let Some(entry) = self.cache.get_mut(&key) {
            entry.last_used = tick;
            return Ok(RenderedPage {
                texture_id: entry.texture.id(),
                image: Arc::clone(&entry.image),
                base_size: entry.base_size,
                display_size: entry.base_size * zoom,
            });
        }

        let render_cache = RenderCache::new();
        let pixmap_settings = PixmapSettings {
            x_scale: effective_scale,
            y_scale: effective_scale,
            bg_color: WHITE,
        };
        let pixmap = render(
            page,
            &render_cache,
            &self.interpreter_settings,
            &self.render_settings,
            &pixmap_settings,
        );

        let width = pixmap.width().max(1) as usize;
        let height = pixmap.height().max(1) as usize;
        let color_image = Arc::new(egui::ColorImage::from_rgba_premultiplied(
            [width, height],
            pixmap.data_as_u8_slice(),
        ));

        let tex_name = format!(
            "lipi_pdf_rev{}_p{}_s{}",
            self.doc_revision, page_index, scale_milli
        );
        let texture = ctx.load_texture(
            tex_name,
            Arc::clone(&color_image),
            egui::TextureOptions::LINEAR,
        );
        let texture_id = texture.id();
        let base_size = egui::vec2(base_w, base_h);

        if self.cache.len() >= MAX_CACHED_TEXTURES
            && let Some(oldest_key) = self
                .cache
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| *k)
        {
            self.cache.remove(&oldest_key);
        }

        self.cache.insert(
            key,
            CachedPage {
                texture,
                image: Arc::clone(&color_image),
                base_size,
                last_used: tick,
            },
        );

        Ok(RenderedPage {
            texture_id,
            image: color_image,
            base_size,
            display_size: base_size * zoom,
        })
    }

    /// Return a cached thumbnail texture for `page_index`, or `None` if not yet cached
    /// and `allow_render` is `false`.
    pub fn get_or_render_thumbnail(
        &mut self,
        ctx: &egui::Context,
        page_index: usize,
        max_dim: f32,
        allow_render: bool,
    ) -> Option<(egui::TextureId, egui::Vec2)> {
        if let Some((tex, size)) = self.thumbnail_cache.get(&page_index) {
            return Some((tex.id(), *size));
        }
        if !allow_render {
            return None;
        }

        let pdf = self.pdf.as_ref()?;
        let page = pdf.pages().get(page_index)?;
        let (base_w, base_h) = page.render_dimensions();
        let base_w = base_w.max(1.0);
        let base_h = base_h.max(1.0);

        let scale = (max_dim / base_w.max(base_h)).clamp(0.05, 1.0);
        let disp_size = egui::vec2(base_w * scale, base_h * scale);
        let ppp = ctx.pixels_per_point().max(1.0);
        let raster_scale = (scale * ppp).clamp(0.05, 1.5);

        let render_cache = RenderCache::new();
        let pixmap_settings = PixmapSettings {
            x_scale: raster_scale,
            y_scale: raster_scale,
            bg_color: WHITE,
        };
        let pixmap = render(
            page,
            &render_cache,
            &self.interpreter_settings,
            &self.render_settings,
            &pixmap_settings,
        );

        let width = pixmap.width().max(1) as usize;
        let height = pixmap.height().max(1) as usize;
        let color_image =
            egui::ColorImage::from_rgba_premultiplied([width, height], pixmap.data_as_u8_slice());
        let tex_name = format!("lipi_thumb_rev{}_p{}", self.doc_revision, page_index);
        let texture = ctx.load_texture(tex_name, color_image, egui::TextureOptions::LINEAR);
        let tex_id = texture.id();

        if self.thumbnail_cache.len() >= MAX_CACHED_THUMBNAILS
            && let Some(&first_key) = self.thumbnail_cache.keys().next()
        {
            self.thumbnail_cache.remove(&first_key);
        }

        self.thumbnail_cache.insert(page_index, (texture, disp_size));
        Some((tex_id, disp_size))
    }
}
