//! Background GitHub Releases update checker for Lipi PDF Editor.
//!
//! Uses Windows `curl.exe` over HTTPS (zero extra Cargo dependencies) and parses the
//! latest release payload strictly for tag version and `.exe` installer download URLs.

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
#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub tag_name: String,
    pub release_url: String,
    pub installer_url: Option<String>,
    pub installer_name: Option<String>,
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
                return parse_github_installer_dir_json(&dir_body, current_version);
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
    UpdateCheckResult::UpdateAvailable(UpdateInfo {
        version: clean_latest,
        tag_name,
        release_url,
        installer_url,
        installer_name,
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
    })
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
}
