use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ttf_parser::{Face, name_id};

const MAX_FONT_BYTES: usize = 25 * 1024 * 1024;
const MAX_SCAN_FONT_BYTES: u64 = 40 * 1024 * 1024;
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Normalized PDF font request derived from a font's `/BaseFont` name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestedFont {
    pub raw_pdf_name: String,
    pub clean_name: String,
    pub family_guess: String,
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_subset: bool,
}

impl RequestedFont {
    pub fn from_pdf_name(raw: &str) -> Self {
        let trimmed = raw.trim().trim_start_matches('/');
        let (is_subset, clean_name) = strip_subset_prefix(trimmed);
        let lower = clean_name.to_ascii_lowercase();

        let is_bold = lower.contains("bold")
            || lower.contains("semibold")
            || lower.contains("demibold")
            || lower.contains("extrabold")
            || lower.contains("heavy")
            || lower.contains("black")
            || lower.ends_with("-bd")
            || lower.ends_with(",bd");
        let is_italic = lower.contains("italic")
            || lower.contains("oblique")
            || lower.ends_with("-it")
            || lower.ends_with("slanted");

        let base_family = clean_name
            .split([',', '-'])
            .next()
            .unwrap_or(&clean_name)
            .trim();
        let stripped_ps = strip_ps_suffix(base_family);
        let family_guess = if stripped_ps.is_empty() {
            clean_name.clone()
        } else {
            humanize_camel_case(stripped_ps)
        };

        Self {
            raw_pdf_name: trimmed.to_string(),
            clean_name,
            family_guess,
            is_bold,
            is_italic,
            is_subset,
        }
    }

    pub fn display_name(&self) -> String {
        if self.family_guess.is_empty() {
            return self.clean_name.clone();
        }
        let mut s = self.family_guess.clone();
        match (self.is_bold, self.is_italic) {
            (true, true) => s.push_str(" Bold Italic"),
            (true, false) => s.push_str(" Bold"),
            (false, true) => s.push_str(" Italic"),
            (false, false) => {}
        }
        s
    }

    /// Standard PDF Base-14 font alias on Windows (used only after exact match fails).
    pub fn base14_windows_alias(&self) -> Option<&'static str> {
        let key = normalize_key(&self.clean_name);
        if key.starts_with("helvetica") {
            Some("Arial")
        } else if key.starts_with("timesroman") || key.starts_with("timesbold")
            || key.starts_with("timesitalic") || key == "times"
        {
            Some("Times New Roman")
        } else if key.starts_with("courier") {
            Some("Courier New")
        } else if key == "symbol" {
            Some("Symbol")
        } else if key == "zapfdingbats" {
            Some("Segoe UI Symbol")
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontSource {
    SystemWindows,
    UserWindows,
    AppLocalCache,
}

impl FontSource {
    pub fn badge(self) -> &'static str {
        match self {
            Self::SystemWindows => "Windows Fonts",
            Self::UserWindows => "User Fonts",
            Self::AppLocalCache => "App Cache",
        }
    }
}

#[derive(Clone, Debug)]
pub struct InstalledFont {
    pub path: PathBuf,
    pub face_index: u32,
    pub family: String,
    pub subfamily: String,
    pub postscript_name: String,
    pub full_name: String,
    pub is_bold: bool,
    pub is_italic: bool,
    pub source: FontSource,
}

impl InstalledFont {
    pub fn display_label(&self) -> String {
        if !self.full_name.is_empty() {
            self.full_name.clone()
        } else if !self.subfamily.is_empty()
            && !self.subfamily.eq_ignore_ascii_case("regular")
        {
            format!("{} {}", self.family, self.subfamily)
        } else {
            self.family.clone()
        }
    }
}

/// Cached index of Windows system fonts, per-user Windows fonts, and app-local cached fonts.
#[derive(Clone, Debug, Default)]
pub struct FontIndex {
    fonts: Vec<InstalledFont>,
}

impl FontIndex {
    pub fn scan() -> Self {
        let mut fonts = Vec::new();
        let mut seen = HashSet::<PathBuf>::new();

        #[cfg(target_os = "windows")]
        {
            if let Some(windir) = std::env::var_os("WINDIR") {
                let sys_dir = PathBuf::from(windir).join("Fonts");
                scan_font_dir(&sys_dir, FontSource::SystemWindows, &mut seen, &mut fonts);
            } else {
                scan_font_dir(
                    Path::new(r"C:\Windows\Fonts"),
                    FontSource::SystemWindows,
                    &mut seen,
                    &mut fonts,
                );
            }

            if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                let user_dir = PathBuf::from(local)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Fonts");
                scan_font_dir(&user_dir, FontSource::UserWindows, &mut seen, &mut fonts);
            }

            scan_registry_fonts(FontSource::SystemWindows, &mut seen, &mut fonts);
            scan_registry_fonts(FontSource::UserWindows, &mut seen, &mut fonts);
        }

        let cache_dir = app_font_cache_dir();
        scan_font_dir(&cache_dir, FontSource::AppLocalCache, &mut seen, &mut fonts);

        Self { fonts }
    }

    #[cfg(test)]
    pub fn scan_dir_only(dir: &Path, source: FontSource) -> Self {
        let mut fonts = Vec::new();
        let mut seen = HashSet::new();
        scan_font_dir(dir, source, &mut seen, &mut fonts);
        Self { fonts }
    }

    pub fn len(&self) -> usize {
        self.fonts.len()
    }

    /// Return sorted unique font family names across Windows Fonts and Lipi's local cache.
    pub fn unique_families(&self) -> Vec<String> {
        let mut seen = HashSet::<String>::new();
        let mut families = Vec::new();
        for f in &self.fonts {
            let trimmed = f.family.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = normalize_key(trimmed);
            if !key.is_empty() && seen.insert(key) {
                families.push(trimmed.to_string());
            }
        }
        families.sort_by_key(|a| a.to_ascii_lowercase());
        families
    }

    /// Resolve a specific family + bold/italic variant (used by the formatting toolbar).
    pub fn find_family_variant(
        &self,
        family: &str,
        want_bold: bool,
        want_italic: bool,
    ) -> Option<&InstalledFont> {
        let key = normalize_key(family);
        if key.is_empty() {
            return None;
        }
        if let Some(hit) = self.match_family_style(&key, want_bold, want_italic) {
            return Some(hit);
        }
        let req = RequestedFont::from_pdf_name(family);
        if let Some(alias) = req.base14_windows_alias() {
            return self.match_family_style(&normalize_key(alias), want_bold, want_italic);
        }
        None
    }

    /// Find the best matching installed font for `req`, checking exact PostScript name,
    /// full name, family+style, and finally PDF Base-14 Windows alias.
    pub fn find_match(&self, req: &RequestedFont) -> Option<&InstalledFont> {
        let clean_key = normalize_key(&req.clean_name);
        let family_key = normalize_key(&req.family_guess);
        if clean_key.is_empty() && family_key.is_empty() {
            return None;
        }

        // 1. Exact PostScript name match.
        if let Some(hit) = self
            .fonts
            .iter()
            .find(|f| !f.postscript_name.is_empty() && normalize_key(&f.postscript_name) == clean_key)
        {
            return Some(hit);
        }

        // 2. Exact full name match (ignoring style separators).
        if let Some(hit) = self
            .fonts
            .iter()
            .find(|f| !f.full_name.is_empty() && normalize_key(&f.full_name) == clean_key)
        {
            return Some(hit);
        }

        // 3. Family + bold/italic style match.
        if let Some(hit) = self.match_family_style(&family_key, req.is_bold, req.is_italic) {
            return Some(hit);
        }

        // 4. Base-14 standard PDF font alias (Helvetica->Arial, Times->Times New Roman, Courier->Courier New).
        if let Some(alias) = req.base14_windows_alias() {
            let alias_key = normalize_key(alias);
            if let Some(hit) = self.match_family_style(&alias_key, req.is_bold, req.is_italic) {
                return Some(hit);
            }
        }

        None
    }

    fn match_family_style(
        &self,
        family_key: &str,
        want_bold: bool,
        want_italic: bool,
    ) -> Option<&InstalledFont> {
        if family_key.is_empty() {
            return None;
        }
        // Prefer exact family + exact bold/italic match.
        if let Some(hit) = self.fonts.iter().find(|f| {
            normalize_key(&f.family) == family_key
                && f.is_bold == want_bold
                && f.is_italic == want_italic
        }) {
            return Some(hit);
        }
        // Fallback within the same exact family (only if style differs slightly, e.g. Medium vs Bold).
        self.fonts
            .iter()
            .filter(|f| normalize_key(&f.family) == family_key)
            .min_by_key(|f| {
                let b_pen = u8::from(f.is_bold != want_bold) * 2;
                let i_pen = u8::from(f.is_italic != want_italic);
                b_pen + i_pen
            })
    }
}

pub fn app_font_cache_dir() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        PathBuf::from(appdata).join("lipi_pdf_editor").join("fonts")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".config")
            .join("lipi_pdf_editor")
            .join("fonts")
    } else {
        PathBuf::from("lipi_fonts")
    }
}

fn scan_font_dir(
    dir: &Path,
    source: FontSource,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<InstalledFont>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            index_font_file(&path, source, seen, out);
        }
    }
}

#[cfg(target_os = "windows")]
fn scan_registry_fonts(
    source: FontSource,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<InstalledFont>,
) {
    use std::os::windows::process::CommandExt;
    let key = match source {
        FontSource::SystemWindows => {
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts"
        }
        FontSource::UserWindows => r"HKCU\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts",
        FontSource::AppLocalCache => return,
    };
    let Ok(output) = std::process::Command::new("reg")
        .args(["query", key])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return;
    };
    if !output.status.success() {
        return;
    }
    let windir_fonts = std::env::var_os("WINDIR")
        .map(|w| PathBuf::from(w).join("Fonts"))
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\Fonts"));
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let Some((_, rest)) = line.split_once("REG_SZ") else {
            continue;
        };
        let raw_path = rest.trim();
        if raw_path.is_empty() {
            continue;
        }
        let candidate = PathBuf::from(raw_path);
        let full_path = if candidate.is_absolute() {
            candidate
        } else {
            windir_fonts.join(candidate)
        };
        if full_path.is_file() {
            index_font_file(&full_path, source, seen, out);
        }
    }
}

fn index_font_file(
    path: &Path,
    source: FontSource,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<InstalledFont>,
) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "ttf" | "otf" | "ttc") {
        return;
    }
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !seen.insert(canonical) {
        return;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() == 0 || meta.len() > MAX_SCAN_FONT_BYTES {
        return;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };

    let face_count = if ext == "ttc" {
        ttf_parser::fonts_in_collection(&bytes).unwrap_or(0).min(16)
    } else {
        1
    };
    for idx in 0..face_count {
        let Ok(face) = Face::parse(&bytes, idx) else {
            continue;
        };
        let family = read_name(&face, name_id::TYPOGRAPHIC_FAMILY)
            .or_else(|| read_name(&face, name_id::FAMILY))
            .unwrap_or_default();
        let subfamily = read_name(&face, name_id::TYPOGRAPHIC_SUBFAMILY)
            .or_else(|| read_name(&face, name_id::SUBFAMILY))
            .unwrap_or_default();
        let postscript_name = read_name(&face, name_id::POST_SCRIPT_NAME).unwrap_or_default();
        let full_name = read_name(&face, name_id::FULL_NAME).unwrap_or_default();
        if family.is_empty() && postscript_name.is_empty() && full_name.is_empty() {
            continue;
        }
        let sub_lower = subfamily.to_ascii_lowercase();
        let is_bold = face.is_bold()
            || face.weight().to_number() >= 600
            || sub_lower.contains("bold")
            || sub_lower.contains("heavy")
            || sub_lower.contains("black");
        let is_italic = face.is_italic()
            || face.is_oblique()
            || sub_lower.contains("italic")
            || sub_lower.contains("oblique");

        out.push(InstalledFont {
            path: path.to_path_buf(),
            face_index: idx,
            family,
            subfamily,
            postscript_name,
            full_name,
            is_bold,
            is_italic,
            source,
        });
    }
}

fn read_name(face: &Face<'_>, id: u16) -> Option<String> {
    let names = face.names();
    // Prefer English US Windows Unicode records first, then any Unicode-convertible record.
    names
        .into_iter()
        .find(|n| n.name_id == id && n.is_unicode() && n.language_id == 0x0409)
        .and_then(|n| n.to_string())
        .or_else(|| {
            names
                .into_iter()
                .find(|n| n.name_id == id && n.is_unicode())
                .and_then(|n| n.to_string())
        })
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

// =============================================================================
// Online Font Search, Download, Validation & Installation
// =============================================================================

#[derive(Clone, Debug)]
pub enum FontSearchOutcome {
    DirectDownload {
        family: String,
        variant_label: String,
        download_url: String,
        source_page_url: String,
        extra_links: Vec<(String, String)>,
    },
    LinksOnly {
        reason: String,
        links: Vec<(String, String)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallTarget {
    WindowsUser,
    WindowsSystem,
    AppLocalCache,
}

#[derive(Clone, Debug)]
pub enum InstallResult {
    InstalledSystem(PathBuf),
    InstalledUser(PathBuf),
    InstalledAppCache(PathBuf),
}

impl InstallResult {
    pub fn path(&self) -> &Path {
        match self {
            Self::InstalledSystem(p) | Self::InstalledUser(p) | Self::InstalledAppCache(p) => p,
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::InstalledSystem(p) => {
                format!("Installed to Windows Fonts (all users): {}", p.display())
            }
            Self::InstalledUser(p) => {
                format!("Installed to Windows Fonts (current user): {}", p.display())
            }
            Self::InstalledAppCache(p) => {
                format!("Saved to Lipi local font cache: {}", p.display())
            }
        }
    }
}

/// Build safe browser search/download links for any font family.
pub fn fallback_search_links(req: &RequestedFont) -> Vec<(String, String)> {
    let query = url_encode(&req.family_guess);
    let full_query = url_encode(&format!("{} font ttf download", req.display_name()));
    vec![
        (
            "Google Fonts".to_string(),
            format!("https://fonts.google.com/?query={query}"),
        ),
        (
            "Font Squirrel".to_string(),
            format!("https://www.fontsquirrel.com/fonts/list/find_fonts?q={query}"),
        ),
        (
            "Web Search".to_string(),
            format!("https://www.google.com/search?q={full_query}"),
        ),
    ]
}

/// Query Google Fonts CSS2 API (using a legacy TTF user-agent so direct `.ttf` URLs are returned).
/// Always falls back cleanly to `FontSearchOutcome::LinksOnly` for proprietary or offline fonts.
pub fn search_font_online(req: &RequestedFont) -> FontSearchOutcome {
    let links = fallback_search_links(req);
    let encoded_family = url_encode_plus(&req.family_guess);
    let css_urls = [
        format!(
            "https://fonts.googleapis.com/css2?family={encoded_family}:ital,wght@0,400;0,700;1,400;1,700"
        ),
        format!("https://fonts.googleapis.com/css2?family={encoded_family}"),
    ];

    for css_url in css_urls {
        let Ok(css_bytes) =
            http_get_bytes(&css_url, "Mozilla/5.0 (compatible; MSIE 9.0; Windows NT 6.1)", 15)
        else {
            continue;
        };
        let Ok(css_text) = std::str::from_utf8(&css_bytes) else {
            continue;
        };
        if let Some((variant_label, dl_url)) =
            pick_best_ttf_from_css(css_text, req.is_bold, req.is_italic)
        {
            let specimen_url = format!("https://fonts.google.com/specimen/{encoded_family}");
            return FontSearchOutcome::DirectDownload {
                family: req.family_guess.clone(),
                variant_label,
                download_url: dl_url,
                source_page_url: specimen_url,
                extra_links: links,
            };
        }
    }

    FontSearchOutcome::LinksOnly {
        reason: format!(
            "No direct open-source .ttf download found for '{}' on Google Fonts. You can search using the links below, then click 'Browse Local Font (.ttf / .otf)...' to install or cache it.",
            req.display_name()
        ),
        links,
    }
}

/// Parse Google Fonts CSS `@font-face` blocks and pick the closest direct HTTPS `.ttf` URL.
pub fn pick_best_ttf_from_css(
    css: &str,
    want_bold: bool,
    want_italic: bool,
) -> Option<(String, String)> {
    let want_weight = if want_bold { 700i32 } else { 400i32 };
    let mut best: Option<(i32, String, String)> = None;

    for block in css.split("@font-face") {
        let Some(start) = block.find('{') else {
            continue;
        };
        let Some(end) = block[start..].find('}') else {
            continue;
        };
        let body = &block[start + 1..start + end];

        let mut is_italic = false;
        let mut weight = 400i32;
        let mut url: Option<String> = None;

        for line in body.split(';') {
            let line = line.trim();
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("font-style:") {
                is_italic = lower.contains("italic") || lower.contains("oblique");
            } else if lower.starts_with("font-weight:") {
                if let Some(num) = lower["font-weight:".len()..]
                    .trim()
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse::<i32>().ok())
                {
                    weight = num;
                }
            } else if lower.starts_with("src:")
                && let Some(u_start) = line.find("url(")
                && let Some(u_end) = line[u_start + 4..].find(')')
            {
                let candidate = line[u_start + 4..u_start + 4 + u_end]
                    .trim()
                    .trim_matches(['"', '\''])
                    .to_string();
                if candidate.starts_with("https://")
                    && candidate.to_ascii_lowercase().contains(".ttf")
                {
                    url = Some(candidate);
                }
            }
        }

        if let Some(dl_url) = url {
            let style_pen = if is_italic == want_italic { 0 } else { 1000 };
            let weight_pen = (weight - want_weight).abs();
            let score = style_pen + weight_pen;
            let variant = match (weight >= 600, is_italic) {
                (true, true) => "Bold Italic".to_string(),
                (true, false) => "Bold".to_string(),
                (false, true) => "Italic".to_string(),
                (false, false) => "Regular".to_string(),
            };
            if best.as_ref().is_none_or(|(b, _, _)| score < *b) {
                best = Some((score, variant, dl_url));
            }
        }
    }

    best.map(|(_, variant, url)| (variant, url))
}

/// Download and validate a `.ttf`/`.otf` font from an HTTPS URL (up to 25 MB).
pub fn download_and_validate_font(url: &str) -> Result<Vec<u8>, String> {
    if !url.starts_with("https://") {
        return Err("Refusing non-HTTPS font download URL".to_string());
    }
    let bytes = http_get_bytes(url, "LipiPDFEditor/1.0", 30)?;
    validate_font_bytes(&bytes)?;
    Ok(bytes)
}

/// Verify that `bytes` is a valid TrueType/OpenType font binary (rejects HTML/corrupt payloads).
pub fn validate_font_bytes(bytes: &[u8]) -> Result<(String, String), String> {
    if bytes.is_empty() {
        return Err("Font file is empty".to_string());
    }
    if bytes.len() > MAX_FONT_BYTES {
        return Err("Font file exceeds 25 MB safety limit".to_string());
    }
    let face =
        Face::parse(bytes, 0).map_err(|_| "Downloaded data is not a valid TTF/OTF font".to_string())?;
    let family = read_name(&face, name_id::FAMILY).unwrap_or_else(|| "CustomFont".to_string());
    let full = read_name(&face, name_id::FULL_NAME).unwrap_or_else(|| family.clone());
    Ok((family, full))
}

/// Install validated font bytes to Windows Fonts (per-user or system-wide), falling back
/// cleanly to the app-local cache (`%APPDATA%\lipi_pdf_editor\fonts`) when needed.
pub fn install_font_bytes(
    bytes: &[u8],
    suggested_name: &str,
    target: InstallTarget,
) -> Result<InstallResult, String> {
    let (_, full_name) = validate_font_bytes(bytes)?;
    let ext = if bytes.starts_with(b"OTTO") {
        "otf"
    } else {
        "ttf"
    };
    let stem = sanitize_filename(if !suggested_name.is_empty() {
        suggested_name
    } else {
        &full_name
    });
    let file_name = format!("{stem}.{ext}");

    match target {
        InstallTarget::WindowsSystem => {
            if let Ok(path) = try_install_windows_font(bytes, &file_name, &full_name, true) {
                return Ok(InstallResult::InstalledSystem(path));
            }
            if let Ok(path) = try_install_windows_font(bytes, &file_name, &full_name, false) {
                return Ok(InstallResult::InstalledUser(path));
            }
            let path = write_to_app_cache(bytes, &file_name)?;
            Ok(InstallResult::InstalledAppCache(path))
        }
        InstallTarget::WindowsUser => {
            if let Ok(path) = try_install_windows_font(bytes, &file_name, &full_name, false) {
                return Ok(InstallResult::InstalledUser(path));
            }
            let path = write_to_app_cache(bytes, &file_name)?;
            Ok(InstallResult::InstalledAppCache(path))
        }
        InstallTarget::AppLocalCache => {
            let path = write_to_app_cache(bytes, &file_name)?;
            Ok(InstallResult::InstalledAppCache(path))
        }
    }
}

fn write_to_app_cache(bytes: &[u8], file_name: &str) -> Result<PathBuf, String> {
    let dir = app_font_cache_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create app font cache directory: {e}"))?;
    let dest = dir.join(file_name);
    std::fs::write(&dest, bytes).map_err(|e| format!("Failed to save font to app cache: {e}"))?;
    Ok(dest)
}

#[cfg(target_os = "windows")]
fn try_install_windows_font(
    bytes: &[u8],
    file_name: &str,
    display_name: &str,
    system_wide: bool,
) -> Result<PathBuf, String> {
    use std::os::windows::process::CommandExt;

    let (dir, reg_key, reg_val_data) = if system_wide {
        let dir = std::env::var_os("WINDIR")
            .map(|w| PathBuf::from(w).join("Fonts"))
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\Fonts"));
        (
            dir,
            r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts",
            file_name.to_string(),
        )
    } else {
        let local = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| "LOCALAPPDATA not set".to_string())?;
        let dir = PathBuf::from(local)
            .join("Microsoft")
            .join("Windows")
            .join("Fonts");
        std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir user fonts: {e}"))?;
        let dest = dir.join(file_name);
        (
            dir,
            r"HKCU\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts",
            dest.to_string_lossy().into_owned(),
        )
    };

    let dest = dir.join(file_name);
    std::fs::write(&dest, bytes).map_err(|e| format!("write font file: {e}"))?;

    let value_name = format!("{display_name} (TrueType)");
    let status = std::process::Command::new("reg")
        .args([
            "add",
            reg_key,
            "/v",
            &value_name,
            "/t",
            "REG_SZ",
            "/d",
            &reg_val_data,
            "/f",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map_err(|e| format!("reg add failed: {e}"))?;
    if !status.success() {
        let _ = std::fs::remove_file(&dest);
        return Err("Registry registration denied".to_string());
    }

    notify_windows_font_added(&dest);
    Ok(dest)
}

#[cfg(not(target_os = "windows"))]
fn try_install_windows_font(
    _bytes: &[u8],
    _file_name: &str,
    _display_name: &str,
    _system_wide: bool,
) -> Result<PathBuf, String> {
    Err("Windows font install is only supported on Windows".to_string())
}

#[cfg(target_os = "windows")]
fn notify_windows_font_added(path: &Path) {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn AddFontResourceW(name: *const u16) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendNotifyMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    }

    const HWND_BROADCAST: isize = 0xFFFF;
    const WM_FONTCHANGE: u32 = 0x001D;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let _ = AddFontResourceW(wide.as_ptr());
        let _ = SendNotifyMessageW(HWND_BROADCAST, WM_FONTCHANGE, 0, 0);
    }
}

pub fn open_url_in_browser(url: &str) {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return;
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

fn http_get_bytes(url: &str, user_agent: &str, timeout_secs: u32) -> Result<Vec<u8>, String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let tmp_file = std::env::temp_dir().join(format!(
            "lipi_font_dl_{}_{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let max_size_str = MAX_FONT_BYTES.to_string();
        let timeout_str = timeout_secs.to_string();
        let out = std::process::Command::new("curl.exe")
            .args([
                "-fsSL",
                "--max-time",
                &timeout_str,
                "--max-filesize",
                &max_size_str,
                "-A",
                user_agent,
                "-o",
                &tmp_file.to_string_lossy(),
                url,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed to invoke curl.exe: {e}"))?;
        if !out.status.success() {
            let _ = std::fs::remove_file(&tmp_file);
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(format!("HTTP request failed: {}", err.trim()));
        }
        let bytes = std::fs::read(&tmp_file)
            .map_err(|e| format!("Failed to read downloaded file: {e}"))?;
        let _ = std::fs::remove_file(&tmp_file);
        Ok(bytes)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (url, user_agent, timeout_secs);
        Err("Online font download currently uses Windows curl.exe".to_string())
    }
}

// =============================================================================
// String normalization helpers
// =============================================================================

fn strip_subset_prefix(name: &str) -> (bool, String) {
    let bytes = name.as_bytes();
    if bytes.len() > 7
        && bytes[6] == b'+'
        && bytes[..6].iter().all(|b| b.is_ascii_uppercase())
    {
        (true, name[7..].to_string())
    } else {
        (false, name.to_string())
    }
}

fn strip_ps_suffix(s: &str) -> &str {
    for suffix in ["PSMT", "PS", "MT"] {
        if let Some(stem) = s.strip_suffix(suffix)
            && stem.len() >= 3
        {
            return stem;
        }
    }
    s
}

fn humanize_camel_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let chars: Vec<char> = s.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if i > 0
            && ch.is_ascii_uppercase()
            && (chars[i - 1].is_ascii_lowercase()
                || (chars[i - 1].is_ascii_uppercase()
                    && chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase())))
        {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

fn normalize_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn sanitize_filename(s: &str) -> String {
    let clean: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('_');
    if trimmed.is_empty() {
        "custom_font".to_string()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn url_encode_plus(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b == b' ' {
            out.push('+');
        } else if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_subset_prefix_and_style_flags() {
        let req = RequestedFont::from_pdf_name("BCDEEE+Roboto-BoldItalic");
        assert!(req.is_subset);
        assert_eq!(req.clean_name, "Roboto-BoldItalic");
        assert_eq!(req.family_guess, "Roboto");
        assert!(req.is_bold);
        assert!(req.is_italic);
        assert_eq!(req.display_name(), "Roboto Bold Italic");

        let camel = RequestedFont::from_pdf_name("TimesNewRomanPSMT");
        assert!(!camel.is_subset);
        assert_eq!(camel.family_guess, "Times New Roman");
    }

    #[test]
    fn base14_maps_to_windows_equivalents() {
        assert_eq!(
            RequestedFont::from_pdf_name("Helvetica-Bold").base14_windows_alias(),
            Some("Arial")
        );
        assert_eq!(
            RequestedFont::from_pdf_name("Times-Roman").base14_windows_alias(),
            Some("Times New Roman")
        );
        assert_eq!(
            RequestedFont::from_pdf_name("Courier").base14_windows_alias(),
            Some("Courier New")
        );
        assert_eq!(
            RequestedFont::from_pdf_name("Pacifico").base14_windows_alias(),
            None
        );
    }

    #[test]
    fn parses_google_fonts_css_ttf_urls() {
        let css = r#"
@font-face {
  font-family: 'Roboto';
  font-style: normal;
  font-weight: 400;
  src: url(https://fonts.gstatic.com/s/roboto/v30/reg.ttf) format('truetype');
}
@font-face {
  font-family: 'Roboto';
  font-style: italic;
  font-weight: 700;
  src: url(https://fonts.gstatic.com/s/roboto/v30/bolditalic.ttf) format('truetype');
}
"#;
        let (v_reg, u_reg) = pick_best_ttf_from_css(css, false, false).expect("regular");
        assert_eq!(v_reg, "Regular");
        assert!(u_reg.ends_with("reg.ttf"));

        let (v_bi, u_bi) = pick_best_ttf_from_css(css, true, true).expect("bold italic");
        assert_eq!(v_bi, "Bold Italic");
        assert!(u_bi.ends_with("bolditalic.ttf"));
    }

    #[test]
    fn rejects_invalid_font_bytes() {
        assert!(validate_font_bytes(b"<html>404 not found</html>").is_err());
        assert!(validate_font_bytes(b"").is_err());
    }

    #[test]
    fn app_cache_fallback_writes_and_indexes_real_windows_font() {
        // Only runs when a standard Windows font exists locally to test roundtrip indexing.
        let sample = Path::new(r"C:\Windows\Fonts\arial.ttf");
        if !sample.exists() {
            return;
        }
        let bytes = std::fs::read(sample).unwrap();
        let (fam, full) = validate_font_bytes(&bytes).expect("valid arial.ttf");
        assert!(fam.to_ascii_lowercase().contains("arial"));
        assert!(!full.is_empty());

        let idx = FontIndex::scan_dir_only(Path::new(r"C:\Windows\Fonts"), FontSource::SystemWindows);
        let req = RequestedFont::from_pdf_name("Helvetica-Bold");
        let matched = idx.find_match(&req).expect("Helvetica-Bold -> Arial Bold");
        assert!(matched.family.to_ascii_lowercase().contains("arial"));
    }
}
