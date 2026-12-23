//! In-app PDF printing pipeline for Windows.
//!
//! Renders baked PDF pages via `hayro` at print resolution and sends them directly to any
//! installed Windows printer through `.NET System.Drawing.Printing.PrintDocument` (zero extra
//! Cargo deps, works even when Lipi PDF Editor itself is the default PDF viewer).

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const PRINT_DPI: f32 = 200.0;
const MAX_PRINT_PIXEL_DIM: f32 = 4200.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintPageSelection {
    #[default]
    All,
    Current,
    Custom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrintOrientation {
    #[default]
    Auto,
    Portrait,
    Landscape,
}

pub enum PrintJobStatus {
    Idle,
    Sending(mpsc::Receiver<Result<String, String>>),
    Error(String),
}

pub struct PrintModalState {
    pub printers: Vec<String>,
    pub selected_printer: String,
    pub page_selection: PrintPageSelection,
    pub custom_range: String,
    pub copies: u32,
    pub orientation: PrintOrientation,
    pub fit_to_page: bool,
    pub job_status: PrintJobStatus,
    pub total_pages: usize,
    pub current_page: usize,
    pub doc_title: String,
}

impl PrintModalState {
    pub fn open_for(total_pages: usize, current_page: usize, doc_title: String) -> Self {
        let (printers, default_printer) = enumerate_windows_printers();
        let selected = if !default_printer.is_empty() && printers.contains(&default_printer) {
            default_printer
        } else {
            printers.first().cloned().unwrap_or(default_printer)
        };
        Self {
            printers,
            selected_printer: selected,
            page_selection: PrintPageSelection::All,
            custom_range: format!("{}", current_page + 1),
            copies: 1,
            orientation: PrintOrientation::Auto,
            fit_to_page: true,
            job_status: PrintJobStatus::Idle,
            total_pages,
            current_page,
            doc_title,
        }
    }

    pub fn refresh_printers(&mut self) {
        let (printers, default_printer) = enumerate_windows_printers();
        self.printers = printers;
        if !self.printers.contains(&self.selected_printer) {
            self.selected_printer = if !default_printer.is_empty()
                && self.printers.contains(&default_printer)
            {
                default_printer
            } else {
                self.printers.first().cloned().unwrap_or_default()
            };
        }
    }

    pub fn resolved_page_indices(&self) -> Result<Vec<usize>, String> {
        match self.page_selection {
            PrintPageSelection::All => Ok((0..self.total_pages).collect()),
            PrintPageSelection::Current => {
                if self.current_page < self.total_pages {
                    Ok(vec![self.current_page])
                } else {
                    Err("Current page is out of range".to_string())
                }
            }
            PrintPageSelection::Custom => parse_page_range(&self.custom_range, self.total_pages),
        }
    }
}

/// Parse a 1-based page range string such as `"1-3, 5, 7-9"` into deduplicated 0-based indices.
pub fn parse_page_range(spec: &str, total_pages: usize) -> Result<Vec<usize>, String> {
    if total_pages == 0 {
        return Err("Document has no pages to print".to_string());
    }
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("Enter a page range (for example: 1-3, 5)".to_string());
    }

    let mut out = Vec::new();
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some((a_s, b_s)) = token.split_once('-') {
            let start = a_s
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("Invalid page number '{token}'"))?;
            let end = b_s
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("Invalid page number '{token}'"))?;
            if start == 0 || end == 0 || start > total_pages || end > total_pages {
                return Err(format!(
                    "Page range '{token}' is outside 1–{total_pages}"
                ));
            }
            let (lo, hi) = if start <= end {
                (start, end)
            } else {
                (end, start)
            };
            for p in lo..=hi {
                let idx = p - 1;
                if !out.contains(&idx) {
                    out.push(idx);
                }
            }
        } else {
            let p = token
                .parse::<usize>()
                .map_err(|_| format!("Invalid page number '{token}'"))?;
            if p == 0 || p > total_pages {
                return Err(format!("Page '{p}' is outside 1–{total_pages}"));
            }
            let idx = p - 1;
            if !out.contains(&idx) {
                out.push(idx);
            }
        }
    }

    if out.is_empty() {
        return Err("No valid pages found in range".to_string());
    }
    Ok(out)
}

/// Query installed Windows printers and the default printer via `.NET System.Drawing.Printing`.
pub fn enumerate_windows_printers() -> (Vec<String>, String) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let script = r#"
Add-Type -AssemblyName System.Drawing
$def = (New-Object System.Drawing.Printing.PrinterSettings).PrinterName
Write-Output ("DEFAULT:" + $def)
foreach ($p in [System.Drawing.Printing.PrinterSettings]::InstalledPrinters) {
    Write-Output ("PRINTER:" + $p)
}
"#;
        let Ok(out) = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return (Vec::new(), String::new());
        };
        if !out.status.success() {
            return (Vec::new(), String::new());
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut printers = Vec::new();
        let mut default_printer = String::new();
        for line in stdout.lines() {
            if let Some(d) = line.strip_prefix("DEFAULT:") {
                default_printer = d.trim().to_string();
            } else if let Some(p) = line.strip_prefix("PRINTER:") {
                let name = p.trim();
                if !name.is_empty() && !printers.iter().any(|existing| existing == name) {
                    printers.push(name.to_string());
                }
            }
        }
        printers.sort_by_key(|p| p.to_ascii_lowercase());
        (printers, default_printer)
    }
    #[cfg(not(target_os = "windows"))]
    {
        (Vec::new(), String::new())
    }
}

pub struct PrintJobSpec {
    pub pdf_bytes: Vec<u8>,
    pub password: Option<String>,
    pub printer_name: String,
    pub page_indices: Vec<usize>,
    pub copies: u32,
    pub orientation: PrintOrientation,
    pub fit_to_page: bool,
    pub job_title: String,
}

/// Spawn a background worker that rasterizes baked PDF pages at print DPI and sends them to
/// the chosen Windows printer without blocking the UI thread.
pub fn spawn_print_job(
    spec: PrintJobSpec,
    repaint_ctx: eframe::egui::Context,
) -> mpsc::Receiver<Result<String, String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let res = run_print_job(spec);
        let _ = tx.send(res);
        repaint_ctx.request_repaint();
    });
    rx
}

fn run_print_job(spec: PrintJobSpec) -> Result<String, String> {
    if spec.printer_name.trim().is_empty() {
        return Err("No printer selected".to_string());
    }
    if spec.page_indices.is_empty() {
        return Err("No pages selected to print".to_string());
    }

    let pdf = Pdf::new_with_password(
        Arc::new(spec.pdf_bytes),
        spec.password.as_deref().unwrap_or(""),
    )
    .map_err(|e| format!("Failed to prepare PDF for printing: {e}"))?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let temp_dir = std::env::temp_dir().join(format!(
        "lipi_print_{}_{}",
        std::process::id(),
        stamp
    ));
    std::fs::create_dir_all(&temp_dir)
        .map_err(|e| format!("Failed to create temporary print folder: {e}"))?;

    let mut page_files: Vec<(PathBuf, f32, f32)> = Vec::with_capacity(spec.page_indices.len());
    let interp = InterpreterSettings::default();
    let render_settings = RenderSettings::default();
    let pages = pdf.pages();

    for (order, &page_idx) in spec.page_indices.iter().enumerate() {
        let Some(page) = pages.get(page_idx) else {
            let _ = std::fs::remove_dir_all(&temp_dir);
            return Err(format!("Page {} does not exist", page_idx + 1));
        };
        let (base_w, base_h) = page.render_dimensions();
        let base_w = base_w.max(1.0);
        let base_h = base_h.max(1.0);
        let max_dim = base_w.max(base_h);
        let scale = (PRINT_DPI / 72.0).min(MAX_PRINT_PIXEL_DIM / max_dim).max(0.5);

        let pixmap = render(
            page,
            &RenderCache::new(),
            &interp,
            &render_settings,
            &PixmapSettings {
                x_scale: scale,
                y_scale: scale,
                bg_color: WHITE,
            },
        );
        let png_bytes = pixmap
            .into_png()
            .map_err(|e| format!("Failed to encode page {} for print: {e}", page_idx + 1))?;
        let path = temp_dir.join(format!("page_{order:04}.png"));
        std::fs::write(&path, &png_bytes)
            .map_err(|e| format!("Failed to write print image: {e}"))?;
        page_files.push((path, base_w, base_h));
    }

    let result = send_images_to_windows_printer(
        &temp_dir,
        &page_files,
        &spec.printer_name,
        spec.copies.clamp(1, 99),
        spec.orientation,
        spec.fit_to_page,
        &spec.job_title,
    );

    let _ = std::fs::remove_dir_all(&temp_dir);
    result
}

#[cfg(target_os = "windows")]
fn send_images_to_windows_printer(
    temp_dir: &std::path::Path,
    page_files: &[(PathBuf, f32, f32)],
    printer_name: &str,
    copies: u32,
    orientation: PrintOrientation,
    fit_to_page: bool,
    job_title: &str,
) -> Result<String, String> {
    use std::os::windows::process::CommandExt;

    // Store manifest as UTF-8 lines: "<path>|<base_w_pt>|<base_h_pt>"
    let manifest_path = temp_dir.join("manifest.txt");
    let mut manifest = String::new();
    for (p, w, h) in page_files {
        manifest.push_str(&format!("{}|{w:.3}|{h:.3}\n", p.display()));
    }
    std::fs::write(&manifest_path, manifest.as_bytes())
        .map_err(|e| format!("Failed to write print manifest: {e}"))?;

    let orient_mode = match orientation {
        PrintOrientation::Auto => "auto",
        PrintOrientation::Portrait => "portrait",
        PrintOrientation::Landscape => "landscape",
    };

    let ps_script = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$lines = Get-Content -LiteralPath $env:LIPI_MANIFEST -Encoding UTF8 | Where-Object { $_.Trim().Length -gt 0 }
$script:items = @()
foreach ($ln in $lines) {
    $parts = $ln.Split('|')
    if ($parts.Length -ge 3) {
        $script:items += [PSCustomObject]@{
            Path = $parts[0]
            Wpt = [double]::Parse($parts[1], [System.Globalization.CultureInfo]::InvariantCulture)
            Hpt = [double]::Parse($parts[2], [System.Globalization.CultureInfo]::InvariantCulture)
        }
    }
}
if ($script:items.Count -eq 0) { throw "No rendered pages to print." }
$doc = New-Object System.Drawing.Printing.PrintDocument
$doc.DocumentName = $env:LIPI_JOB_TITLE
$doc.PrinterSettings.PrinterName = $env:LIPI_PRINTER
if (-not $doc.PrinterSettings.IsValid) { throw "Selected printer is not valid or unavailable." }
$doc.PrinterSettings.Copies = [int16]([int]$env:LIPI_COPIES)
$doc.PrintController = New-Object System.Drawing.Printing.StandardPrintController
$script:idx = 0
$script:orient = $env:LIPI_ORIENT
$script:fit = ($env:LIPI_FIT -eq '1')

$doc.add_QueryPageSettings({
    param($s, $e)
    if ($script:idx -lt $script:items.Count) {
        $it = $script:items[$script:idx]
        if ($script:orient -eq 'landscape') {
            $e.PageSettings.Landscape = $true
        } elseif ($script:orient -eq 'portrait') {
            $e.PageSettings.Landscape = $false
        } else {
            $e.PageSettings.Landscape = ($it.Wpt -gt $it.Hpt)
        }
    }
})

$doc.add_PrintPage({
    param($s, $e)
    $it = $script:items[$script:idx]
    $img = [System.Drawing.Image]::FromFile($it.Path)
    try {
        $e.Graphics.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $bounds = $e.PageBounds
        if ($script:fit) {
            $scaleX = $bounds.Width / [double]$img.Width
            $scaleY = $bounds.Height / [double]$img.Height
            $scale = [Math]::Min($scaleX, $scaleY)
            $dw = [float]($img.Width * $scale)
            $dh = [float]($img.Height * $scale)
        } else {
            # Actual size in 1/100 inch units (PDF points * 100 / 72).
            $dw = [float]($it.Wpt * 100.0 / 72.0)
            $dh = [float]($it.Hpt * 100.0 / 72.0)
        }
        $dx = [float]($bounds.X + ($bounds.Width - $dw) / 2.0)
        $dy = [float]($bounds.Y + ($bounds.Height - $dh) / 2.0)
        $e.Graphics.DrawImage($img, $dx, $dy, $dw, $dh)
    } finally {
        $img.Dispose()
    }
    $script:idx++
    $e.HasMorePages = ($script:idx -lt $script:items.Count)
})

$doc.Print()
$doc.Dispose()
"#;

    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", ps_script])
        .env("LIPI_MANIFEST", &manifest_path)
        .env("LIPI_PRINTER", printer_name)
        .env("LIPI_COPIES", copies.to_string())
        .env("LIPI_ORIENT", orient_mode)
        .env("LIPI_FIT", if fit_to_page { "1" } else { "0" })
        .env("LIPI_JOB_TITLE", job_title)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed to start Windows print service: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "Printing failed".to_string()
        } else {
            format!("Print error: {stderr}")
        });
    }

    let n = page_files.len();
    Ok(format!(
        "Sent {n} page(s) ({copies} cop{}) to {printer_name}",
        if copies == 1 { "y" } else { "ies" }
    ))
}

#[cfg(not(target_os = "windows"))]
fn send_images_to_windows_printer(
    _temp_dir: &std::path::Path,
    _page_files: &[(PathBuf, f32, f32)],
    _printer_name: &str,
    _copies: u32,
    _orientation: PrintOrientation,
    _fit_to_page: bool,
    _job_title: &str,
) -> Result<String, String> {
    Err("Direct printing is currently supported on Windows only".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_page_range_handles_ranges_singles_and_errors() {
        assert_eq!(parse_page_range("1-3, 5", 6).unwrap(), vec![0, 1, 2, 4]);
        assert_eq!(parse_page_range("4-2, 2", 5).unwrap(), vec![1, 2, 3]);
        assert!(parse_page_range("0", 5).is_err());
        assert!(parse_page_range("1-8", 5).is_err());
        assert!(parse_page_range("abc", 5).is_err());
        assert!(parse_page_range("", 5).is_err());
    }
}
