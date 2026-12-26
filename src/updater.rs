//! Background GitHub Releases update checker for Lipi PDF Editor.
//!
//! Uses Windows `curl.exe` over HTTPS (zero extra Cargo dependencies) and parses the
//! latest release payload strictly for tag version and `.exe` installer download URLs.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEVELOPER_NAME: &str = "n2roy";
pub const GITHUB_PROFILE_URL: &str = "https://github.com/n2roy";
pub const GITHUB_REPO_URL: &str = "https://github.com/n2roy/lipi_pdf_editor";
pub const GITHUB_RELEASES_PAGE_URL: &str = "https://github.com/n2roy/lipi_pdf_editor/releases";
const GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/n2roy/lipi_pdf_editor/releases/latest";
const GITHUB_INSTALLER_DIR_API: &str =
    "https://api.github.com/repos/n2roy/lipi_pdf_editor/contents/installer?ref=master";
const GITHUB_INSTALLER_TREE_URL: &str =
    "https://github.com/n2roy/lipi_pdf_editor/tree/master/installer";
const GITHUB_README_RAW_URL: &str =
    "https://raw.githubusercontent.com/n2roy/lipi_pdf_editor/master/README.md";
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub tag_name: String,
    pub release_url: String,
    pub installer_url: Option<String>,
    pub installer_name: Option<String>,
    /// Release notes shown in the "New Update is Available" dialog before downloading.
    pub notes: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckResult {
    UpToDate {
        current_version: String,
        latest_version: Option<String>,
    },
    UpdateAvailable(UpdateInfo),
    NoReleasesYet,
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateDownloadResult {
    Ready {
        info: UpdateInfo,
        installer_path: PathBuf,
    },
    Error {
        info: UpdateInfo,
        message: String,
    },
}

/// Start a non-blocking GitHub Releases check on a background thread.
pub fn spawn_update_check(ctx: eframe::egui::Context) -> mpsc::Receiver<UpdateCheckResult> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let res = check_github_latest_release(CURRENT_VERSION);
        let _ = tx.send(res);
        ctx.request_repaint();
    });
    rx
}

/// Download the update installer `.exe` into `%TEMP%\lipi_pdf_updates\` on a background thread
/// using Windows `curl.exe` (zero extra dependencies, zero browser prompts).
pub fn spawn_update_download(
    ctx: eframe::egui::Context,
    info: UpdateInfo,
) -> mpsc::Receiver<UpdateDownloadResult> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let res = download_installer(&info);
        let _ = tx.send(res);
        ctx.request_repaint();
    });
    rx
}

fn download_installer(info: &UpdateInfo) -> UpdateDownloadResult {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let Some(url) = info.installer_url.as_deref() else {
            return UpdateDownloadResult::Error {
                info: info.clone(),
                message: "No installer download URL found for this release".to_string(),
            };
        };
        if !url.starts_with("https://") {
            return UpdateDownloadResult::Error {
                info: info.clone(),
                message: "Refusing non-HTTPS installer URL".to_string(),
            };
        }
        let raw_name = info
            .installer_name
            .as_deref()
            .unwrap_or("LipiPDFEditor-Update.exe");
        let safe_name = sanitize_installer_filename(raw_name);
        let dir = std::env::temp_dir().join("lipi_pdf_updates");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return UpdateDownloadResult::Error {
                info: info.clone(),
                message: format!("Failed to create temp update folder: {e}"),
            };
        }
        let dest_path = dir.join(safe_name);
        let part_path = dir.join(format!("{}.part", dest_path.file_name().unwrap().to_string_lossy()));
        let _ = std::fs::remove_file(&part_path);

        let curl = if Path::new(r"C:\Windows\System32\curl.exe").is_file() {
            r"C:\Windows\System32\curl.exe"
        } else {
            "curl.exe"
        };
        let ua = format!("Lipi-PDF-Editor/{CURRENT_VERSION}");
        let output = match std::process::Command::new(curl)
            .args([
                "-sSL",
                "--fail",
                "--max-time",
                "180",
                "-A",
                &ua,
                "-o",
                &part_path.to_string_lossy(),
                url,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            Ok(o) => o,
            Err(e) => {
                return UpdateDownloadResult::Error {
                    info: info.clone(),
                    message: format!("Failed to start curl for update download: {e}"),
                };
            }
        };

        if !output.status.success() {
            let _ = std::fs::remove_file(&part_path);
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return UpdateDownloadResult::Error {
                info: info.clone(),
                message: if err.is_empty() {
                    "Update download failed (check internet connection)".to_string()
                } else {
                    format!("Update download failed: {err}")
                },
            };
        }

        if let Err(msg) = validate_downloaded_installer(&part_path) {
            let _ = std::fs::remove_file(&part_path);
            return UpdateDownloadResult::Error {
                info: info.clone(),
                message: msg,
            };
        }

        let _ = std::fs::remove_file(&dest_path);
        if let Err(e) = std::fs::rename(&part_path, &dest_path) {
            let _ = std::fs::remove_file(&part_path);
            return UpdateDownloadResult::Error {
                info: info.clone(),
                message: format!("Failed to finalize downloaded installer: {e}"),
            };
        }

        UpdateDownloadResult::Ready {
            info: info.clone(),
            installer_path: dest_path,
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        UpdateDownloadResult::Error {
            info: info.clone(),
            message: "Auto-update is currently supported on Windows".to_string(),
        }
    }
}

pub fn sanitize_installer_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("LipiPDFEditor-Update.exe");
    let filtered: String = base
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if filtered.is_empty() || !filtered.to_ascii_lowercase().ends_with(".exe") {
        "LipiPDFEditor-Update.exe".to_string()
    } else {
        filtered
    }
}

fn validate_downloaded_installer(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("Downloaded installer missing: {e}"))?;
    if meta.len() < 100_000 {
        return Err("Downloaded update file is unexpectedly small or incomplete".to_string());
    }
    let mut header = [0u8; 2];
    let mut f = std::fs::File::open(path)
        .map_err(|e| format!("Could not read downloaded installer: {e}"))?;
    use std::io::Read as _;
    f.read_exact(&mut header)
        .map_err(|e| format!("Could not verify downloaded installer header: {e}"))?;
    if header != *b"MZ" {
        return Err("Downloaded update is not a valid Windows executable".to_string());
    }
    Ok(())
}

/// Detect whether an installer `.exe` was packaged with Inno Setup or NSIS and return the
/// appropriate silent-install flags (no wizard or finish prompts).
pub fn silent_installer_args(installer_path: &Path) -> &'static str {
    if let Ok(bytes) = std::fs::read(installer_path) {
        if contains_ascii_bytes(&bytes, b"Inno Setup") {
            return "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS";
        }
        if contains_ascii_bytes(&bytes, b"Nullsoft") {
            return "/S";
        }
    }
    // Default to NSIS silent flag (matching our current release installer).
    "/S"
}

fn contains_ascii_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Spawn a hidden helper script that waits for this process to exit, runs the downloaded
/// installer silently (requesting UAC elevation when required by Program Files installs),
/// logs progress to `%TEMP%\lipi_pdf_updates\update.log`, and relaunches the app.
pub fn launch_silent_update_and_relaunch(installer_path: &Path) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        let pid = std::process::id();
        let current_exe = std::env::current_exe()
            .unwrap_or_else(|_| PathBuf::from(r"C:\Program Files\Lipi PDF Editor\lipi_pdf_editor.exe"));
        let args = silent_installer_args(installer_path);

        let ps_escape = |s: &str| s.replace('\'', "''");
        let inst_str = ps_escape(&installer_path.to_string_lossy());
        let exe_str = ps_escape(&current_exe.to_string_lossy());
        let update_dir = std::env::temp_dir().join("lipi_pdf_updates");
        std::fs::create_dir_all(&update_dir)
            .map_err(|e| format!("Failed to prepare updater directory: {e}"))?;
        let update_dir_str = ps_escape(&update_dir.to_string_lossy());
        let log_path = update_dir.join("update.log");
        let log_str = ps_escape(&log_path.to_string_lossy());

        // NOTE: Do NOT combine CREATE_NO_WINDOW with DETACHED_PROCESS (conflicting Win32 flags
        // that cause silent launch failures). Pass -Verb RunAs so Program Files NSIS/Inno
        // installers properly elevate via UAC instead of silently failing with exit error 740.
        let script = format!(
            "$ErrorActionPreference = 'Continue'\n\
             $log = '{log_str}'\n\
             function Write-Log($m) {{ Add-Content -LiteralPath $log -Value \"$(Get-Date -Format o) $m\" -ErrorAction SilentlyContinue }}\n\
             Write-Log \"Updater started for PID {pid}\"\n\
             $targetPid = {pid}\n\
             for ($i = 0; $i -lt 120; $i++) {{\n\
                 if (-not (Get-Process -Id $targetPid -ErrorAction SilentlyContinue)) {{ break }}\n\
                 Start-Sleep -Milliseconds 250\n\
             }}\n\
             Start-Sleep -Milliseconds 450\n\
             $installer = '{inst_str}'\n\
             Write-Log \"Running installer: $installer {args}\"\n\
             $exitCode = -1\n\
             try {{\n\
                 $proc = Start-Process -FilePath $installer -ArgumentList '{args}' -Verb RunAs -Wait -PassThru -ErrorAction Stop\n\
                 $exitCode = $proc.ExitCode\n\
                 Write-Log \"Installer finished with exit code $exitCode\"\n\
             }} catch {{\n\
                 Write-Log \"Elevated install failed: $($_.Exception.Message)\"\n\
                 try {{\n\
                     $proc = Start-Process -FilePath $installer -ArgumentList '{args}' -Wait -PassThru -ErrorAction Stop\n\
                     $exitCode = $proc.ExitCode\n\
                     Write-Log \"Fallback install finished with exit code $exitCode\"\n\
                 }} catch {{\n\
                     Write-Log \"Fallback install failed: $($_.Exception.Message)\"\n\
                 }}\n\
             }}\n\
             Start-Sleep -Milliseconds 400\n\
             $candidates = @(\n\
                 '{exe_str}',\n\
                 (Join-Path $env:ProgramFiles 'Lipi PDF Editor\\lipi_pdf_editor.exe'),\n\
                 (Join-Path ${{env:ProgramFiles(x86)}} 'Lipi PDF Editor\\lipi_pdf_editor.exe')\n\
             )\n\
             $launch = $candidates | Where-Object {{ $_ -and (Test-Path -LiteralPath $_) }} | Select-Object -First 1\n\
             if ($exitCode -eq 0) {{\n\
                 New-Item -ItemType File -Path (Join-Path '{update_dir_str}' 'just_updated.flag') -Force | Out-Null\n\
             }}\n\
             if ($launch) {{\n\
                 Write-Log \"Relaunching $launch\"\n\
                 Start-Process -FilePath $launch -ErrorAction SilentlyContinue\n\
             }} else {{\n\
                 Write-Log \"Could not find lipi_pdf_editor.exe to relaunch\"\n\
             }}\n\
             if ($exitCode -eq 0) {{\n\
                 Remove-Item -LiteralPath $installer -Force -ErrorAction SilentlyContinue\n\
             }}\n\
             Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue\n"
        );

        let script_path = update_dir.join("apply_update.ps1");
        std::fs::write(&script_path, script)
            .map_err(|e| format!("Failed to write updater script: {e}"))?;

        let ps_exe = if Path::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe").is_file() {
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        } else {
            "powershell.exe"
        };

        std::process::Command::new(ps_exe)
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-File",
                &script_path.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("Failed to launch updater helper: {e}"))?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = installer_path;
        Err("Silent self-update is currently supported on Windows".to_string())
    }
}

fn check_github_latest_release(current_version: &str) -> UpdateCheckResult {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let curl = if std::path::Path::new(r"C:\Windows\System32\curl.exe").is_file() {
            r"C:\Windows\System32\curl.exe"
        } else {
            "curl.exe"
        };
        let ua = format!("Lipi-PDF-Editor/{current_version}");
        let output = match std::process::Command::new(curl)
            .args([
                "-sSL",
                "--max-time",
                "12",
                "-H",
                "Accept: application/vnd.github+json",
                "-A",
                &ua,
                GITHUB_LATEST_RELEASE_API,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            Ok(o) => o,
            Err(e) => return UpdateCheckResult::Error(format!("Failed to start curl: {e}")),
        };
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return UpdateCheckResult::Error(if err.is_empty() {
                "Could not reach GitHub (check internet connection)".to_string()
            } else {
                format!("Network error: {err}")
            });
        }
        let body = String::from_utf8_lossy(&output.stdout);
        let release_res = parse_github_release_json(&body, current_version);
        if matches!(release_res, UpdateCheckResult::NoReleasesYet) {
            // Fallback: check the repository's installer/ folder directly so updates pushed
            // to master without a published GitHub Release are still detected.
            if let Ok(dir_out) = std::process::Command::new(curl)
                .args([
                    "-sSL",
                    "--max-time",
                    "12",
                    "-H",
                    "Accept: application/vnd.github+json",
                    "-A",
                    &ua,
                    GITHUB_INSTALLER_DIR_API,
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                && dir_out.status.success()
            {
                let dir_body = String::from_utf8_lossy(&dir_out.stdout);
                let mut res = parse_github_installer_dir_json(&dir_body, current_version);
                if let UpdateCheckResult::UpdateAvailable(ref mut info) = res
                    && info.notes.is_none()
                    && let Ok(readme_out) = std::process::Command::new(curl)
                        .args(["-sSL", "--max-time", "8", "-A", &ua, GITHUB_README_RAW_URL])
                        .creation_flags(CREATE_NO_WINDOW)
                        .output()
                    && readme_out.status.success()
                {
                    let readme = String::from_utf8_lossy(&readme_out.stdout);
                    info.notes = extract_readme_notes_for_version(&readme, &info.version);
                }
                return res;
            }
        }
        release_res
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = current_version;
        UpdateCheckResult::Error("Update checking is currently supported on Windows".to_string())
    }
}

/// Parse a GitHub `/releases/latest` JSON body without adding a JSON crate dependency.
pub fn parse_github_release_json(json: &str, current_version: &str) -> UpdateCheckResult {
    let trimmed = json.trim();
    if trimmed.is_empty() {
        return UpdateCheckResult::Error("Empty response from GitHub".to_string());
    }
    if let Some(msg) = extract_json_string(trimmed, "message") {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("not found") {
            return UpdateCheckResult::NoReleasesYet;
        }
        return UpdateCheckResult::Error(format!("GitHub API: {msg}"));
    }

    let Some(tag_name) = extract_json_string(trimmed, "tag_name") else {
        return UpdateCheckResult::Error("Could not read release tag from GitHub".to_string());
    };
    let clean_latest = tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let release_url = extract_json_string(trimmed, "html_url")
        .filter(|u| u.starts_with("https://"))
        .unwrap_or_else(|| GITHUB_RELEASES_PAGE_URL.to_string());

    if !is_newer_version(&clean_latest, current_version) {
        return UpdateCheckResult::UpToDate {
            current_version: current_version.to_string(),
            latest_version: Some(clean_latest),
        };
    }

    let (installer_name, installer_url) = find_installer_asset(trimmed);
    let notes = extract_json_string(trimmed, "body")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    UpdateCheckResult::UpdateAvailable(UpdateInfo {
        version: clean_latest,
        tag_name,
        release_url,
        installer_url,
        installer_name,
        notes,
    })
}

/// Parse `v1.2.3`, `1.2.3-beta`, `1.2` into `(major, minor, patch)`.
pub fn parse_semver_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let s = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()?
        .trim();
    let mut parts = s.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().map_or(Some(0), |p| p.parse::<u64>().ok())?;
    let patch = parts.next().map_or(Some(0), |p| p.parse::<u64>().ok())?;
    Some((major, minor, patch))
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver_tuple(latest), parse_semver_tuple(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// Scan JSON `"assets"` for the first HTTPS `.exe` installer download URL.
fn find_installer_asset(json: &str) -> (Option<String>, Option<String>) {
    let mut search_from = 0usize;
    let needle = "\"browser_download_url\"";
    while let Some(rel) = json[search_from..].find(needle) {
        let abs = search_from + rel;
        if let Some(url) = extract_json_string(&json[abs..], "browser_download_url") {
            let lower = url.to_ascii_lowercase();
            if url.starts_with("https://") && lower.ends_with(".exe") {
                let name = url
                    .rsplit('/')
                    .next()
                    .map(str::to_string)
                    .filter(|s| !s.is_empty());
                return (name, Some(url));
            }
        }
        search_from = abs + needle.len();
    }
    (None, None)
}

/// Fallback parser for GitHub `/contents/installer?ref=master` JSON array.
/// Finds the highest `LipiPDFEditor-Setup-<version>.exe` version pushed to `installer/`.
pub fn parse_github_installer_dir_json(json: &str, current_version: &str) -> UpdateCheckResult {
    let mut best: Option<((u64, u64, u64), String, String, String)> = None;
    let needle = "\"download_url\"";
    let mut search_from = 0usize;

    while let Some(rel) = json[search_from..].find(needle) {
        let abs = search_from + rel;
        if let Some(url) = extract_json_string(&json[abs..], "download_url") {
            let lower = url.to_ascii_lowercase();
            if url.starts_with("https://")
                && lower.ends_with(".exe")
                && let Some(file_name) = url.rsplit('/').next()
                && let Some(ver) = extract_version_from_installer_name(file_name)
                && let Some(tuple) = parse_semver_tuple(&ver)
                && best.as_ref().is_none_or(|(bt, _, _, _)| tuple > *bt)
            {
                best = Some((tuple, ver, file_name.to_string(), url));
            }
        }
        search_from = abs + needle.len();
    }

    let Some((_, latest_ver, file_name, dl_url)) = best else {
        return UpdateCheckResult::NoReleasesYet;
    };

    if !is_newer_version(&latest_ver, current_version) {
        return UpdateCheckResult::UpToDate {
            current_version: current_version.to_string(),
            latest_version: Some(latest_ver),
        };
    }

    UpdateCheckResult::UpdateAvailable(UpdateInfo {
        tag_name: format!("v{latest_ver}"),
        version: latest_ver,
        release_url: GITHUB_INSTALLER_TREE_URL.to_string(),
        installer_url: Some(dl_url),
        installer_name: Some(file_name),
        notes: None,
    })
}

/// Extract clean release notes for `version` (e.g. `"1.0.6"`) from the Markdown download table
/// in `README.md`, stripping simple HTML tags and bold markers for readable display in the modal.
pub fn extract_readme_notes_for_version(readme: &str, version: &str) -> Option<String> {
    let needle = format!("v{version}");
    for line in readme.lines() {
        let t = line.trim();
        if !t.starts_with('|') || !t.contains(&needle) {
            continue;
        }
        let cols: Vec<&str> = t.split('|').map(str::trim).collect();
        if cols.len() >= 5 && cols[1].contains(&needle) {
            let cleaned = cols[4]
                .replace("&amp;", "&")
                .replace("**", "")
                .replace('`', "");
            let trimmed = cleaned.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn extract_version_from_installer_name(name: &str) -> Option<String> {
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))?;
    let tail = stem.rsplit('-').next()?.trim();
    parse_semver_tuple(tail)?;
    Some(tail.trim_start_matches(['v', 'V']).to_string())
}

/// Extract the value of the first `"key": "value"` occurrence in `text`.
fn extract_json_string(text: &str, key: &str) -> Option<String> {
    let pattern = format!("\"{key}\"");
    let mut pos = text.find(&pattern)? + pattern.len();
    let bytes = text.as_bytes();
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if bytes.get(pos) != Some(&b':') {
        return None;
    }
    pos += 1;
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if bytes.get(pos) != Some(&b'"') {
        return None;
    }
    pos += 1;

    let mut out = String::new();
    let mut chars = text[pos..].chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                '/' => out.push('/'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let mut hex = String::with_capacity(4);
                    for _ in 0..4 {
                        hex.push(chars.next()?);
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16)
                        && let Some(uc) = char::from_u32(code)
                    {
                        out.push(uc);
                    }
                }
                other => out.push(other),
            }
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert_eq!(parse_semver_tuple("v1.0.2"), Some((1, 0, 2)));
        assert_eq!(parse_semver_tuple("2.1"), Some((2, 1, 0)));
        assert_eq!(parse_semver_tuple("1.2.3-rc1"), Some((1, 2, 3)));
        assert!(is_newer_version("1.0.2", "1.0.1"));
        assert!(is_newer_version("v1.1.0", "1.0.9"));
        assert!(!is_newer_version("1.0.1", "1.0.1"));
        assert!(!is_newer_version("1.0.0", "1.0.1"));
    }

    #[test]
    fn parses_github_release_payload_and_installer_asset() {
        let sample = r#"{
            "tag_name": "v1.2.0",
            "html_url": "https://github.com/n2roy/lipi_pdf_editor/releases/tag/v1.2.0",
            "assets": [
                {
                    "name": "notes.txt",
                    "browser_download_url": "https://github.com/n2roy/lipi_pdf_editor/releases/download/v1.2.0/notes.txt"
                },
                {
                    "name": "LipiPDFEditor-Setup-1.2.0.exe",
                    "browser_download_url": "https://github.com/n2roy/lipi_pdf_editor/releases/download/v1.2.0/LipiPDFEditor-Setup-1.2.0.exe"
                }
            ]
        }"#;
        match parse_github_release_json(sample, "1.0.1") {
            UpdateCheckResult::UpdateAvailable(info) => {
                assert_eq!(info.version, "1.2.0");
                assert_eq!(
                    info.installer_name.as_deref(),
                    Some("LipiPDFEditor-Setup-1.2.0.exe")
                );
                assert!(
                    info.installer_url
                        .as_deref()
                        .is_some_and(|u| u.ends_with(".exe"))
                );
            }
            other => panic!("expected UpdateAvailable, got {other:?}"),
        }

        assert_eq!(
            parse_github_release_json(r#"{"message":"Not Found"}"#, "1.0.1"),
            UpdateCheckResult::NoReleasesYet
        );
        assert!(matches!(
            parse_github_release_json(sample, "1.2.0"),
            UpdateCheckResult::UpToDate { .. }
        ));
    }

    #[test]
    fn falls_back_to_installer_folder_json() {
        let dir_json = r#"[
            {"name":"LipiPDFEditor-Setup-1.0.1.exe","download_url":"https://raw.githubusercontent.com/n2roy/lipi_pdf_editor/master/installer/LipiPDFEditor-Setup-1.0.1.exe"},
            {"name":"LipiPDFEditor-Setup-1.0.2.exe","download_url":"https://raw.githubusercontent.com/n2roy/lipi_pdf_editor/master/installer/LipiPDFEditor-Setup-1.0.2.exe"},
            {"name":"LipiPDFEditor-Setup-1.0.3.exe","download_url":"https://raw.githubusercontent.com/n2roy/lipi_pdf_editor/master/installer/LipiPDFEditor-Setup-1.0.3.exe"},
            {"name":"build_installer.ps1","download_url":"https://raw.githubusercontent.com/n2roy/lipi_pdf_editor/master/installer/build_installer.ps1"}
        ]"#;
        match parse_github_installer_dir_json(dir_json, "1.0.2") {
            UpdateCheckResult::UpdateAvailable(info) => {
                assert_eq!(info.version, "1.0.3");
                assert_eq!(
                    info.installer_name.as_deref(),
                    Some("LipiPDFEditor-Setup-1.0.3.exe")
                );
                assert!(
                    info.installer_url
                        .as_deref()
                        .is_some_and(|u| u.ends_with("LipiPDFEditor-Setup-1.0.3.exe"))
                );
            }
            other => panic!("expected UpdateAvailable(1.0.3), got {other:?}"),
        }
        assert!(matches!(
            parse_github_installer_dir_json(dir_json, "1.0.3"),
            UpdateCheckResult::UpToDate { .. }
        ));
    }

    #[test]
    fn sanitizes_installer_names_and_detects_silent_flags() {
        assert_eq!(
            sanitize_installer_filename("../LipiPDFEditor-Setup-1.0.5.exe"),
            "LipiPDFEditor-Setup-1.0.5.exe"
        );
        assert_eq!(
            sanitize_installer_filename("bad/name.txt"),
            "LipiPDFEditor-Update.exe"
        );
        assert!(contains_ascii_bytes(b"xxInno Setupxx", b"Inno Setup"));
        assert!(contains_ascii_bytes(b"xxNullsoftxx", b"Nullsoft"));
        assert!(!contains_ascii_bytes(b"plain binary", b"Inno Setup"));
    }

    #[test]
    fn extracts_release_notes_from_json_and_readme_table() {
        let sample = r#"{
            "tag_name": "v1.0.6",
            "html_url": "https://github.com/n2roy/lipi_pdf_editor/releases/tag/v1.0.6",
            "body": "Added **Compress PDF** tool\nFixed updater elevation",
            "assets": []
        }"#;
        match parse_github_release_json(sample, "1.0.5") {
            UpdateCheckResult::UpdateAvailable(info) => {
                assert!(
                    info.notes
                        .as_deref()
                        .is_some_and(|n| n.contains("Compress PDF") && n.contains("elevation"))
                );
            }
            other => panic!("expected UpdateAvailable, got {other:?}"),
        }

        let readme = "| **v1.0.6 (Latest)** | [LipiPDFEditor-Setup-1.0.6.exe](url) | 6.26 MB | Added **Compress PDF** &amp; `Unlock PDF` |\n";
        let notes = extract_readme_notes_for_version(readme, "1.0.6").expect("readme notes");
        assert_eq!(notes, "Added Compress PDF & Unlock PDF");
        assert!(extract_readme_notes_for_version(readme, "9.9.9").is_none());
    }
}
