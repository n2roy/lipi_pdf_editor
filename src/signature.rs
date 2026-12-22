use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lopdf::{Dictionary, Document, Object, ObjectId, decode_text_string};

/// High-level verification status of a PDF digital signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignatureStatus {
    /// ByteRange integrity verified, crypto check passed, and signer/issuer is trusted.
    Valid,
    /// Document integrity is intact, but the signer certificate is not yet in Trusted Certificates.
    Untrusted,
    /// Document bytes were modified after signing, signature is malformed, or RSA verify failed.
    Invalid,
}

impl SignatureStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Valid => "Signature Verified",
            Self::Untrusted => "Validity unknown (Untrusted)",
            Self::Invalid => "Signature invalid",
        }
    }
}

/// Extracted and verified metadata for a single PDF digital signature field.
#[derive(Clone, Debug)]
pub struct DigitalSignatureInfo {
    pub field_name: String,
    pub page_index: usize,
    /// Widget rectangle in top-left unscaled page display coordinates `[x, y, w, h]`.
    pub display_rect: [f32; 4],
    pub signer_name: String,
    pub issuer_name: String,
    pub subject_summary: String,
    pub serial_hex: String,
    pub signing_time: Option<String>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub sub_filter: Option<String>,
    pub digest_algorithm: String,
    pub sig_algorithm: String,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub fingerprint_sha256: String,
    pub chain_fingerprints: Vec<String>,
    pub integrity_ok: bool,
    /// `Some(true)` = RSA verified, `Some(false)` = RSA failed, `None` = non-RSA / unavailable.
    pub crypto_ok: Option<bool>,
    pub is_trusted: bool,
    pub status: SignatureStatus,
    pub detail: String,
}

impl DigitalSignatureInfo {
    pub fn can_trust(&self) -> bool {
        self.integrity_ok
            && self.crypto_ok != Some(false)
            && !self.fingerprint_sha256.is_empty()
    }
}

/// Entry stored in the local Trusted Certificates store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedCertEntry {
    pub fingerprint_sha256: String,
    pub name: String,
    pub subject: String,
}

/// Persistent user-managed Trusted Certificates store.
#[derive(Clone, Debug, Default)]
pub struct TrustStore {
    path: PathBuf,
    entries: BTreeMap<String, TrustedCertEntry>,
}

impl TrustStore {
    pub fn load_default() -> Self {
        let path = default_trust_store_path();
        Self::load_from(path)
    }

    pub fn load_from(path: PathBuf) -> Self {
        let mut store = Self {
            path,
            entries: BTreeMap::new(),
        };
        if let Ok(text) = std::fs::read_to_string(&store.path) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                let mut parts = trimmed.splitn(3, '|');
                let Some(fp) = parts.next() else {
                    continue;
                };
                let fp_norm = normalize_fingerprint(fp);
                if fp_norm.len() != 64 {
                    continue;
                }
                let name = parts.next().unwrap_or("Trusted Certificate").trim().to_string();
                let subject = parts.next().unwrap_or("").trim().to_string();
                store.entries.insert(
                    fp_norm.clone(),
                    TrustedCertEntry {
                        fingerprint_sha256: fp_norm,
                        name,
                        subject,
                    },
                );
            }
        }
        store
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create trust store directory: {e}"))?;
        }
        let mut content = String::from("# Lipi PDF Editor Trusted Certificates (SHA-256)\n");
        for entry in self.entries.values() {
            let name = entry.name.replace('|', " ");
            let subject = entry.subject.replace('|', " ");
            content.push_str(&format!(
                "{}|{}|{}\n",
                entry.fingerprint_sha256, name, subject
            ));
        }
        std::fs::write(&self.path, content)
            .map_err(|e| format!("Failed to save trusted certificates: {e}"))
    }

    pub fn is_trusted(&self, fingerprint_sha256: &str) -> bool {
        let norm = normalize_fingerprint(fingerprint_sha256);
        self.entries.contains_key(&norm)
    }

    pub fn trust_fingerprint(
        &mut self,
        fingerprint_sha256: &str,
        name: impl Into<String>,
        subject: impl Into<String>,
    ) -> Result<(), String> {
        let fp = normalize_fingerprint(fingerprint_sha256);
        if fp.len() != 64 {
            return Err("Invalid SHA-256 certificate fingerprint".to_string());
        }
        self.entries.insert(
            fp.clone(),
            TrustedCertEntry {
                fingerprint_sha256: fp,
                name: name.into(),
                subject: subject.into(),
            },
        );
        self.save()
    }

    pub fn remove_trust(&mut self, fingerprint_sha256: &str) -> Result<(), String> {
        let fp = normalize_fingerprint(fingerprint_sha256);
        self.entries.remove(&fp);
        self.save()
    }

    /// Import an X.509 certificate file (`.cer`, `.crt`, `.der`, or `.pem`) into the trust store.
    pub fn import_certificate_file(&mut self, path: &Path) -> Result<TrustedCertEntry, String> {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("Failed to read certificate '{}': {e}", path.display()))?;
        let der = extract_cert_der_bytes(&bytes)?;
        let cert = parse_x509_certificate(&der)?;
        let entry = TrustedCertEntry {
            fingerprint_sha256: cert.fingerprint_sha256.clone(),
            name: cert.display_subject_name(),
            subject: cert.subject_summary(),
        };
        self.entries
            .insert(entry.fingerprint_sha256.clone(), entry.clone());
        self.save()?;
        Ok(entry)
    }

    pub fn entries(&self) -> Vec<TrustedCertEntry> {
        self.entries.values().cloned().collect()
    }
}

pub fn default_trust_store_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        PathBuf::from(appdata)
            .join("lipi_pdf_editor")
            .join("trusted_certs.txt")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home)
            .join(".config")
            .join("lipi_pdf_editor")
            .join("trusted_certs.txt")
    } else {
        PathBuf::from("lipi_trusted_certs.txt")
    }
}

pub fn normalize_fingerprint(fp: &str) -> String {
    fp.chars()
        .filter(|c| c.is_ascii_hexdigit())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn format_fingerprint_colons(fp: &str) -> String {
    let clean = normalize_fingerprint(fp);
    clean
        .as_bytes()
        .chunks(2)
        .map(|pair| std::str::from_utf8(pair).unwrap_or(""))
        .collect::<Vec<_>>()
        .join(":")
}

/// Re-evaluate trust status on already-parsed signatures when the TrustStore changes.
pub fn refresh_signature_trust(sigs: &mut [DigitalSignatureInfo], trust_store: &TrustStore) {
    for sig in sigs {
        let trusted = trust_store.is_trusted(&sig.fingerprint_sha256)
            || sig
                .chain_fingerprints
                .iter()
                .any(|fp| trust_store.is_trusted(fp));
        sig.is_trusted = trusted;
        sig.status = classify_status(sig.integrity_ok, sig.crypto_ok, trusted);
        sig.detail = status_detail(
            sig.integrity_ok,
            sig.crypto_ok,
            trusted,
            &sig.sig_algorithm,
            &sig.digest_algorithm,
        );
    }
}

fn classify_status(integrity_ok: bool, crypto_ok: Option<bool>, is_trusted: bool) -> SignatureStatus {
    if !integrity_ok || crypto_ok == Some(false) {
        SignatureStatus::Invalid
    } else if is_trusted {
        SignatureStatus::Valid
    } else {
        SignatureStatus::Untrusted
    }
}

fn status_detail(
    integrity_ok: bool,
    crypto_ok: Option<bool>,
    is_trusted: bool,
    sig_alg: &str,
    digest_alg: &str,
) -> String {
    if !integrity_ok {
        return "Document bytes do not match the signed digest (modified or corrupted)."
            .to_string();
    }
    match crypto_ok {
        Some(false) => "Cryptographic signature verification failed.".to_string(),
        Some(true) => {
            if is_trusted {
                format!("Verified ({sig_alg} / {digest_alg}). Document has not been modified; signer is trusted.")
            } else {
                format!("Signature math & {digest_alg} digest are valid, but the signer certificate is not yet in Trusted Certificates.")
            }
        }
        None => {
            if is_trusted {
                format!("Document {digest_alg} digest matches and signer is trusted ({sig_alg} signature check not supported offline).")
            } else {
                format!("Document {digest_alg} digest matches, but signer is untrusted ({sig_alg} signature check not supported offline).")
            }
        }
    }
}

/// Discover and verify all digital signature fields inside `doc`, reading `/ByteRange`
/// digests and raw PKCS#7 `/Contents` directly from `original_pdf_bytes`.
pub fn extract_and_verify_signatures(
    doc: &Document,
    original_pdf_bytes: &[u8],
    page_ids: &[ObjectId],
    page_geom_fn: impl Fn(&Document, ObjectId) -> ([f32; 4], i64),
    trust_store: &TrustStore,
) -> Vec<DigitalSignatureInfo> {
    let mut results = Vec::new();
    let mut seen_sig_ids = Vec::<ObjectId>::new();

    for (page_index, &page_id) in page_ids.iter().enumerate() {
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            continue;
        };
        let Ok(annots_obj) = page_dict.get(b"Annots") else {
            continue;
        };
        let Ok((_, annots_resolved)) = doc.dereference(annots_obj) else {
            continue;
        };
        let Ok(annots) = annots_resolved.as_array() else {
            continue;
        };
        let (crop_box, rotate) = page_geom_fn(doc, page_id);

        for annot_item in annots {
            let Ok((annot_id_opt, annot_obj)) = doc.dereference(annot_item) else {
                continue;
            };
            let Ok(annot_dict) = annot_obj.as_dict() else {
                continue;
            };
            if !is_signature_widget(doc, annot_dict) {
                continue;
            }
            let Ok(v_obj) = annot_dict.get(b"V") else {
                continue;
            };
            let Ok((v_id_opt, v_resolved)) = doc.dereference(v_obj) else {
                continue;
            };
            if let Some(vid) = v_id_opt {
                if seen_sig_ids.contains(&vid) {
                    continue;
                }
                seen_sig_ids.push(vid);
            } else if let Some(aid) = annot_id_opt {
                if seen_sig_ids.contains(&aid) {
                    continue;
                }
                seen_sig_ids.push(aid);
            }
            let Ok(sig_dict) = v_resolved.as_dict() else {
                continue;
            };

            let field_name = dict_text_string(annot_dict, b"T")
                .unwrap_or_else(|| format!("Signature {}", results.len() + 1));
            let pdf_rect = read_rect_from_dict(doc, annot_dict).unwrap_or([0.0, 0.0, 0.0, 0.0]);
            let display_rect = pdf_rect_to_display_rect(pdf_rect, crop_box, rotate);

            let info = verify_single_signature(
                doc,
                sig_dict,
                original_pdf_bytes,
                field_name,
                page_index,
                display_rect,
                trust_store,
            );
            results.push(info);
        }
    }

    // Fallback: also inspect /AcroForm /Fields for any signature not linked in page /Annots.
    if let Ok(catalog) = doc.catalog()
        && let Ok(acro_obj) = catalog.get(b"AcroForm")
        && let Ok((_, acro_res)) = doc.dereference(acro_obj)
        && let Ok(acro_dict) = acro_res.as_dict()
        && let Ok(fields_obj) = acro_dict.get(b"Fields")
        && let Ok((_, fields_res)) = doc.dereference(fields_obj)
        && let Ok(fields) = fields_res.as_array()
    {
        for field_item in fields {
            let Ok((_, f_obj)) = doc.dereference(field_item) else {
                continue;
            };
            let Ok(f_dict) = f_obj.as_dict() else {
                continue;
            };
            if !is_signature_widget(doc, f_dict) {
                continue;
            }
            let Ok(v_obj) = f_dict.get(b"V") else {
                continue;
            };
            let Ok((v_id_opt, v_res)) = doc.dereference(v_obj) else {
                continue;
            };
            if let Some(vid) = v_id_opt {
                if seen_sig_ids.contains(&vid) {
                    continue;
                }
                seen_sig_ids.push(vid);
            }
            let Ok(sig_dict) = v_res.as_dict() else {
                continue;
            };
            let field_name = dict_text_string(f_dict, b"T")
                .unwrap_or_else(|| format!("Signature {}", results.len() + 1));
            let info = verify_single_signature(
                doc,
                sig_dict,
                original_pdf_bytes,
                field_name,
                0,
                [0.0, 0.0, 0.0, 0.0],
                trust_store,
            );
            results.push(info);
        }
    }

    results
}

fn is_signature_widget(doc: &Document, dict: &Dictionary) -> bool {
    if let Ok(ft) = dict.get(b"FT")
        && let Ok((_, ft_res)) = doc.dereference(ft)
        && ft_res.as_name().ok() == Some(b"Sig")
    {
        return true;
    }
    if let Ok(v) = dict.get(b"V")
        && let Ok((_, v_res)) = doc.dereference(v)
        && let Ok(vd) = v_res.as_dict()
        && vd.get(b"ByteRange").is_ok()
    {
        return true;
    }
    false
}

fn read_rect_from_dict(doc: &Document, dict: &Dictionary) -> Option<[f32; 4]> {
    let obj = dict.get(b"Rect").ok()?;
    let (_, res) = doc.dereference(obj).ok()?;
    let arr = res.as_array().ok()?;
    if arr.len() < 4 {
        return None;
    }
    let to_f32 = |o: &Object| match o {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(f) => Some(*f as f32),
        _ => None,
    };
    Some([
        to_f32(&arr[0])?,
        to_f32(&arr[1])?,
        to_f32(&arr[2])?,
        to_f32(&arr[3])?,
    ])
}

fn pdf_rect_to_display_rect(pdf_rect: [f32; 4], crop_box: [f32; 4], rotate: i64) -> [f32; 4] {
    let [x0, y0, x1, y1] = crop_box;
    let to_disp = |px: f32, py: f32| -> (f32, f32) {
        match rotate.rem_euclid(360) {
            90 => (py - y0, px - x0),
            180 => (x1 - px, py - y0),
            270 => (y1 - py, x1 - px),
            _ => (px - x0, y1 - py),
        }
    };
    let (dx0, dy0) = to_disp(pdf_rect[0], pdf_rect[1]);
    let (dx1, dy1) = to_disp(pdf_rect[2], pdf_rect[3]);
    let min_x = dx0.min(dx1);
    let min_y = dy0.min(dy1);
    let w = (dx0 - dx1).abs();
    let h = (dy0 - dy1).abs();
    [min_x, min_y, w, h]
}

fn dict_text_string(dict: &Dictionary, key: &[u8]) -> Option<String> {
    let obj = dict.get(key).ok()?;
    let s = decode_text_string(obj).ok()?;
    let t = s.trim().to_string();
    if t.is_empty() { None } else { Some(t) }
}

fn read_byte_range(doc: &Document, sig_dict: &Dictionary) -> Option<[usize; 4]> {
    let obj = sig_dict.get(b"ByteRange").ok()?;
    let (_, res) = doc.dereference(obj).ok()?;
    let arr = res.as_array().ok()?;
    if arr.len() != 4 {
        return None;
    }
    let to_usize = |o: &Object| match o {
        Object::Integer(i) if *i >= 0 => Some(*i as usize),
        _ => None,
    };
    Some([
        to_usize(&arr[0])?,
        to_usize(&arr[1])?,
        to_usize(&arr[2])?,
        to_usize(&arr[3])?,
    ])
}

fn verify_single_signature(
    doc: &Document,
    sig_dict: &Dictionary,
    pdf_bytes: &[u8],
    field_name: String,
    page_index: usize,
    display_rect: [f32; 4],
    trust_store: &TrustStore,
) -> DigitalSignatureInfo {
    let reason = dict_text_string(sig_dict, b"Reason");
    let location = dict_text_string(sig_dict, b"Location");
    let fallback_name = dict_text_string(sig_dict, b"Name").unwrap_or_else(|| "Unknown Signer".to_string());
    let fallback_time = dict_text_string(sig_dict, b"M").map(|s| format_pdf_date(&s));
    let sub_filter = sig_dict
        .get(b"SubFilter")
        .ok()
        .and_then(|o| o.as_name().ok())
        .map(|n| String::from_utf8_lossy(n).into_owned());

    let Some(byte_range) = read_byte_range(doc, sig_dict) else {
        return invalid_sig(
            field_name,
            page_index,
            display_rect,
            fallback_name,
            fallback_time,
            reason,
            location,
            sub_filter,
            "Missing or invalid /ByteRange in signature dictionary.".to_string(),
        );
    };

    let [off1, len1, off2, len2] = byte_range;
    let end1 = off1.saturating_add(len1);
    let end2 = off2.saturating_add(len2);
    if end1 > off2 || end2 > pdf_bytes.len() {
        return invalid_sig(
            field_name,
            page_index,
            display_rect,
            fallback_name,
            fallback_time,
            reason,
            location,
            sub_filter,
            "Signature /ByteRange extends past document bounds (file truncated or corrupted)."
                .to_string(),
        );
    }

    // Extract raw unencrypted PKCS#7 DER directly from the ByteRange gap in the original file!
    // (ISO 32000-1 §7.6.1: /Contents is never encrypted even inside password-protected PDFs.)
    let cms_der = match extract_hex_from_gap(&pdf_bytes[end1..off2]) {
        Ok(b) => b,
        Err(_) => match sig_dict.get(b"Contents").and_then(Object::as_str) {
            Ok(raw) => raw.to_vec(),
            Err(_) => {
                return invalid_sig(
                    field_name,
                    page_index,
                    display_rect,
                    fallback_name,
                    fallback_time,
                    reason,
                    location,
                    sub_filter,
                    "Could not read PKCS#7 signature bytes from /Contents.".to_string(),
                );
            }
        },
    };

    let mut signed_bytes = Vec::with_capacity(len1 + len2);
    signed_bytes.extend_from_slice(&pdf_bytes[off1..end1]);
    signed_bytes.extend_from_slice(&pdf_bytes[off2..end2]);

    // Handle raw adbe.x509.rsa_sha1 vs standard PKCS#7 / CMS detached SignedData.
    let cms_result = parse_and_verify_cms(&cms_der, &signed_bytes);
    match cms_result {
        Ok(parsed) => {
            let mut chain_fps = parsed.chain_fingerprints;
            // Verify issuer chain signatures when possible so trusting an issuing CA works too.
            let is_trusted = trust_store.is_trusted(&parsed.signer_cert.fingerprint_sha256)
                || chain_fps.iter().any(|fp| trust_store.is_trusted(fp));
            let status = classify_status(parsed.integrity_ok, parsed.crypto_ok, is_trusted);
            let detail = status_detail(
                parsed.integrity_ok,
                parsed.crypto_ok,
                is_trusted,
                &parsed.sig_algorithm,
                &parsed.digest_algorithm,
            );
            chain_fps.retain(|fp| fp != &parsed.signer_cert.fingerprint_sha256);

            DigitalSignatureInfo {
                field_name,
                page_index,
                display_rect,
                signer_name: parsed.signer_cert.display_subject_name(),
                issuer_name: parsed.signer_cert.display_issuer_name(),
                subject_summary: parsed.signer_cert.subject_summary(),
                serial_hex: parsed.signer_cert.serial_hex,
                signing_time: parsed.signing_time.or(fallback_time),
                reason,
                location,
                sub_filter,
                digest_algorithm: parsed.digest_algorithm,
                sig_algorithm: parsed.sig_algorithm,
                valid_from: parsed.signer_cert.not_before,
                valid_to: parsed.signer_cert.not_after,
                fingerprint_sha256: parsed.signer_cert.fingerprint_sha256,
                chain_fingerprints: chain_fps,
                integrity_ok: parsed.integrity_ok,
                crypto_ok: parsed.crypto_ok,
                is_trusted,
                status,
                detail,
            }
        }
        Err(err) => invalid_sig(
            field_name,
            page_index,
            display_rect,
            fallback_name,
            fallback_time,
            reason,
            location,
            sub_filter,
            format!("Failed to verify PKCS#7 signature: {err}"),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn invalid_sig(
    field_name: String,
    page_index: usize,
    display_rect: [f32; 4],
    signer_name: String,
    signing_time: Option<String>,
    reason: Option<String>,
    location: Option<String>,
    sub_filter: Option<String>,
    detail: String,
) -> DigitalSignatureInfo {
    DigitalSignatureInfo {
        field_name,
        page_index,
        display_rect,
        signer_name,
        issuer_name: "—".to_string(),
        subject_summary: String::new(),
        serial_hex: String::new(),
        signing_time,
        reason,
        location,
        sub_filter,
        digest_algorithm: "Unknown".to_string(),
        sig_algorithm: "Unknown".to_string(),
        valid_from: None,
        valid_to: None,
        fingerprint_sha256: String::new(),
        chain_fingerprints: Vec::new(),
        integrity_ok: false,
        crypto_ok: Some(false),
        is_trusted: false,
        status: SignatureStatus::Invalid,
        detail,
    }
}

fn format_pdf_date(s: &str) -> String {
    let raw = s.strip_prefix("D:").unwrap_or(s);
    if raw.len() >= 14 {
        let y = &raw[0..4];
        let m = &raw[4..6];
        let d = &raw[6..8];
        let hh = &raw[8..10];
        let mm = &raw[10..12];
        let ss = &raw[12..14];
        let tz = &raw[14..];
        if tz.is_empty() {
            format!("{y}-{m}-{d} {hh}:{mm}:{ss}")
        } else {
            format!("{y}-{m}-{d} {hh}:{mm}:{ss} ({tz})")
        }
    } else {
        raw.to_string()
    }
}

fn extract_hex_from_gap(gap: &[u8]) -> Result<Vec<u8>, String> {
    let start = gap
        .iter()
        .position(|&b| b == b'<')
        .ok_or_else(|| "Missing '<' in signature Contents gap".to_string())?;
    let end_rel = gap[start + 1..]
        .iter()
        .position(|&b| b == b'>')
        .ok_or_else(|| "Missing '>' in signature Contents gap".to_string())?;
    let hex_slice = &gap[start + 1..start + 1 + end_rel];
    decode_hex_bytes(hex_slice)
}

fn decode_hex_bytes(hex: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(hex.len() / 2);
    let mut hi: Option<u8> = None;
    for &b in hex {
        if b.is_ascii_whitespace() {
            continue;
        }
        let val = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => return Err(format!("Invalid hex digit in /Contents: 0x{b:02X}")),
        };
        if let Some(h) = hi.take() {
            out.push((h << 4) | val);
        } else {
            hi = Some(val);
        }
    }
    if let Some(h) = hi {
        out.push(h << 4);
    }
    Ok(out)
}

fn extract_cert_der_bytes(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if let Ok(text) = std::str::from_utf8(bytes)
        && let Some(begin) = text.find("-----BEGIN CERTIFICATE-----")
        && let Some(end_rel) = text[begin..].find("-----END CERTIFICATE-----")
    {
        let body = &text[begin + "-----BEGIN CERTIFICATE-----".len()..begin + end_rel];
        return decode_base64(body);
    }
    // Raw DER certificate sanity check
    parse_der_element(bytes)?;
    Ok(bytes.to_vec())
}

fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u32;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            _ => return Err("Invalid Base64 character in PEM certificate".to_string()),
        };
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

// =============================================================================
// ASN.1 DER / BER Parser
// =============================================================================

#[derive(Clone, Copy)]
struct DerNode<'a> {
    tag: u8,
    content: &'a [u8],
    raw: &'a [u8],
}

fn parse_der_element(data: &[u8]) -> Result<(DerNode<'_>, usize), String> {
    if data.len() < 2 {
        return Err("Truncated DER element".to_string());
    }
    let tag = data[0];
    let len_byte = data[1];

    if len_byte == 0x80 {
        // BER indefinite length constructed element terminated by 0x00 0x00
        let mut pos = 2usize;
        while pos + 1 < data.len() {
            if data[pos] == 0x00 && data[pos + 1] == 0x00 {
                let node = DerNode {
                    tag,
                    content: &data[2..pos],
                    raw: &data[..pos + 2],
                };
                return Ok((node, pos + 2));
            }
            let (_, consumed) = parse_der_element(&data[pos..])?;
            if consumed == 0 {
                return Err("Invalid BER indefinite element".to_string());
            }
            pos += consumed;
        }
        return Err("Unterminated BER indefinite length element".to_string());
    }

    let (header_len, content_len) = if len_byte & 0x80 == 0 {
        (2usize, len_byte as usize)
    } else {
        let num_bytes = (len_byte & 0x7F) as usize;
        if num_bytes == 0 || num_bytes > 4 || 2 + num_bytes > data.len() {
            return Err("Invalid DER length encoding".to_string());
        }
        let mut len = 0usize;
        for &b in &data[2..2 + num_bytes] {
            len = (len << 8) | b as usize;
        }
        (2 + num_bytes, len)
    };

    let total = header_len
        .checked_add(content_len)
        .ok_or_else(|| "DER length overflow".to_string())?;
    if total > data.len() {
        return Err("DER element extends past buffer".to_string());
    }

    Ok((
        DerNode {
            tag,
            content: &data[header_len..total],
            raw: &data[..total],
        },
        total,
    ))
}

impl<'a> DerNode<'a> {
    fn children(self) -> Result<Vec<DerNode<'a>>, String> {
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos < self.content.len() {
            if self.content[pos] == 0x00
                && pos + 1 < self.content.len()
                && self.content[pos + 1] == 0x00
            {
                break;
            }
            let (child, consumed) = parse_der_element(&self.content[pos..])?;
            out.push(child);
            pos += consumed;
        }
        Ok(out)
    }
}

fn decode_oid(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let first = bytes[0];
    let mut parts = vec![(first / 40) as u64, (first % 40) as u64];
    let mut val = 0u64;
    for &b in &bytes[1..] {
        val = (val << 7) | (b & 0x7F) as u64;
        if b & 0x80 == 0 {
            parts.push(val);
            val = 0;
        }
    }
    parts
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(".")
}

fn decode_der_string(node: DerNode<'_>) -> String {
    match node.tag {
        0x1E => {
            // BMPString (UTF-16BE)
            let units: Vec<u16> = node
                .content
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(node.content).trim().to_string(),
    }
}

fn decode_asn1_time(node: DerNode<'_>) -> Option<String> {
    let s = std::str::from_utf8(node.content).ok()?;
    if node.tag == 0x17 && s.len() >= 12 {
        let yy: u32 = s[0..2].parse().ok()?;
        let yyyy = if yy >= 50 { 1900 + yy } else { 2000 + yy };
        Some(format!(
            "{yyyy}-{}-{} {}:{}:{} UTC",
            &s[2..4],
            &s[4..6],
            &s[6..8],
            &s[8..10],
            &s[10..12]
        ))
    } else if node.tag == 0x18 && s.len() >= 14 {
        Some(format!(
            "{}-{}-{} {}:{}:{} UTC",
            &s[0..4],
            &s[4..6],
            &s[6..8],
            &s[8..10],
            &s[10..12],
            &s[12..14]
        ))
    } else {
        Some(s.to_string())
    }
}

fn bytes_to_hex_upper(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

// =============================================================================
// X.509 Certificate & PKCS#7 / CMS SignedData Verification
// =============================================================================

#[derive(Clone, Debug)]
struct ParsedCert {
    raw_der: Vec<u8>,
    tbs_raw: Vec<u8>,
    sig_alg_oid: String,
    sig_bytes: Vec<u8>,
    fingerprint_sha256: String,
    serial_hex: String,
    subject_cn: Option<String>,
    subject_o: Option<String>,
    subject_raw: Vec<u8>,
    issuer_cn: Option<String>,
    issuer_o: Option<String>,
    issuer_raw: Vec<u8>,
    not_before: Option<String>,
    not_after: Option<String>,
    rsa_pub: Option<(BigUint, BigUint)>,
    pub_alg_oid: String,
}

impl ParsedCert {
    fn display_subject_name(&self) -> String {
        self.subject_cn
            .clone()
            .or_else(|| self.subject_o.clone())
            .unwrap_or_else(|| "Unknown Certificate".to_string())
    }

    fn display_issuer_name(&self) -> String {
        self.issuer_cn
            .clone()
            .or_else(|| self.issuer_o.clone())
            .unwrap_or_else(|| "Unknown Issuer".to_string())
    }

    fn subject_summary(&self) -> String {
        match (&self.subject_cn, &self.subject_o) {
            (Some(cn), Some(o)) if cn != o => format!("CN={cn}, O={o}"),
            (Some(cn), _) => format!("CN={cn}"),
            (_, Some(o)) => format!("O={o}"),
            _ => format!("Serial {}", self.serial_hex),
        }
    }
}

fn parse_x509_certificate(der: &[u8]) -> Result<ParsedCert, String> {
    let (cert_node, _) = parse_der_element(der)?;
    if cert_node.tag != 0x30 {
        return Err("X.509 certificate is not a SEQUENCE".to_string());
    }
    let top = cert_node.children()?;
    if top.len() < 3 {
        return Err("X.509 certificate missing required fields".to_string());
    }
    let tbs = top[0];
    let sig_alg_node = top[1];
    let sig_bits_node = top[2];

    let sig_alg_oid = sig_alg_node
        .children()
        .ok()
        .and_then(|c| c.first().map(|n| decode_oid(n.content)))
        .unwrap_or_default();
    let sig_bytes = if sig_bits_node.content.len() > 1 {
        sig_bits_node.content[1..].to_vec()
    } else {
        Vec::new()
    };

    let tbs_fields = tbs.children()?;
    let mut idx = 0usize;
    if tbs_fields.first().is_some_and(|n| n.tag == 0xA0) {
        idx = 1; // Skip optional version [0]
    }
    if tbs_fields.len() < idx + 6 {
        return Err("X.509 TBSCertificate truncated".to_string());
    }

    let serial_hex = bytes_to_hex_upper(tbs_fields[idx].content);
    let issuer_node = tbs_fields[idx + 2];
    let validity_node = tbs_fields[idx + 3];
    let subject_node = tbs_fields[idx + 4];
    let spki_node = tbs_fields[idx + 5];

    let (issuer_cn, issuer_o) = parse_dn_cn_o(issuer_node);
    let (subject_cn, subject_o) = parse_dn_cn_o(subject_node);

    let (not_before, not_after) = validity_node
        .children()
        .ok()
        .map(|v| {
            (
                v.first().and_then(|&n| decode_asn1_time(n)),
                v.get(1).and_then(|&n| decode_asn1_time(n)),
            )
        })
        .unwrap_or((None, None));

    let (pub_alg_oid, rsa_pub) = parse_spki(spki_node);
    let fp = sha256(cert_node.raw);

    Ok(ParsedCert {
        raw_der: cert_node.raw.to_vec(),
        tbs_raw: tbs.raw.to_vec(),
        sig_alg_oid,
        sig_bytes,
        fingerprint_sha256: bytes_to_hex_upper(&fp),
        serial_hex,
        subject_cn,
        subject_o,
        subject_raw: subject_node.raw.to_vec(),
        issuer_cn,
        issuer_o,
        issuer_raw: issuer_node.raw.to_vec(),
        not_before,
        not_after,
        rsa_pub,
        pub_alg_oid,
    })
}

fn parse_dn_cn_o(dn_node: DerNode<'_>) -> (Option<String>, Option<String>) {
    let mut cn = None;
    let mut o = None;
    let Ok(rdns) = dn_node.children() else {
        return (None, None);
    };
    for rdn in rdns {
        let Ok(attrs) = rdn.children() else {
            continue;
        };
        for attr in attrs {
            let Ok(pair) = attr.children() else {
                continue;
            };
            if pair.len() < 2 {
                continue;
            }
            let oid = decode_oid(pair[0].content);
            let val = decode_der_string(pair[1]);
            match oid.as_str() {
                "2.5.4.3" if cn.is_none() => cn = Some(val),
                "2.5.4.10" if o.is_none() => o = Some(val),
                _ => {}
            }
        }
    }
    (cn, o)
}

fn parse_spki(spki_node: DerNode<'_>) -> (String, Option<(BigUint, BigUint)>) {
    let Ok(parts) = spki_node.children() else {
        return (String::new(), None);
    };
    if parts.len() < 2 {
        return (String::new(), None);
    }
    let alg_oid = parts[0]
        .children()
        .ok()
        .and_then(|c| c.first().map(|n| decode_oid(n.content)))
        .unwrap_or_default();

    let rsa_pub = if alg_oid == "1.2.840.113549.1.1.1" && parts[1].content.len() > 1 {
        let key_bytes = &parts[1].content[1..]; // skip unused-bits byte
        parse_der_element(key_bytes)
            .ok()
            .and_then(|(seq, _)| seq.children().ok())
            .and_then(|nums| {
                if nums.len() >= 2 && nums[0].tag == 0x02 && nums[1].tag == 0x02 {
                    let n = BigUint::from_be_bytes(nums[0].content);
                    let e = BigUint::from_be_bytes(nums[1].content);
                    if !n.is_zero() && !e.is_zero() {
                        Some((n, e))
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
    } else {
        None
    };

    (alg_oid, rsa_pub)
}

struct VerifiedCmsResult {
    signer_cert: ParsedCert,
    chain_fingerprints: Vec<String>,
    digest_algorithm: String,
    sig_algorithm: String,
    signing_time: Option<String>,
    integrity_ok: bool,
    crypto_ok: Option<bool>,
}

fn parse_and_verify_cms(cms_der: &[u8], signed_bytes: &[u8]) -> Result<VerifiedCmsResult, String> {
    let (content_info, _) = parse_der_element(cms_der)?;
    let ci_children = content_info.children()?;
    if ci_children.len() < 2 {
        return Err("PKCS#7 ContentInfo missing content".to_string());
    }
    let content_type = decode_oid(ci_children[0].content);
    if content_type != "1.2.840.113549.1.7.2" {
        return Err(format!("Unsupported PKCS#7 contentType OID: {content_type}"));
    }

    let signed_data_wrapper = ci_children[1].children()?;
    let signed_data = signed_data_wrapper
        .first()
        .ok_or_else(|| "Missing SignedData inside ContentInfo".to_string())?;
    let sd_fields = signed_data.children()?;
    if sd_fields.len() < 4 {
        return Err("SignedData missing required fields".to_string());
    }

    let mut certs = Vec::new();
    let mut signer_infos_node = None;

    for field in sd_fields.iter().skip(3) {
        if field.tag == 0xA0 {
            if let Ok(cert_nodes) = field.children() {
                for cn in cert_nodes {
                    if cn.tag == 0x30
                        && let Ok(parsed) = parse_x509_certificate(cn.raw)
                    {
                        certs.push(parsed);
                    }
                }
            }
        } else if field.tag == 0x31 {
            signer_infos_node = Some(*field);
        }
    }

    let si_set = signer_infos_node.ok_or_else(|| "Missing SignerInfos in SignedData".to_string())?;
    let si_list = si_set.children()?;
    let si = si_list
        .first()
        .ok_or_else(|| "No SignerInfo entry present".to_string())?;
    let si_fields = si.children()?;
    if si_fields.len() < 4 {
        return Err("SignerInfo truncated".to_string());
    }

    // Match signer cert by IssuerAndSerialNumber if present
    let sid_node = si_fields[1];
    let signer_cert = match_signer_cert(&certs, sid_node)
        .ok_or_else(|| "Signer certificate not embedded in PKCS#7 SignedData".to_string())?;

    let digest_oid = si_fields[2]
        .children()
        .ok()
        .and_then(|c| c.first().map(|n| decode_oid(n.content)))
        .unwrap_or_default();
    let digest_alg = digest_kind_from_oid(&digest_oid);

    let mut idx = 3usize;
    let mut signed_attrs_node: Option<DerNode<'_>> = None;
    if si_fields.get(idx).is_some_and(|n| n.tag == 0xA0) {
        signed_attrs_node = Some(si_fields[idx]);
        idx += 1;
    }

    let sig_alg_oid = si_fields
        .get(idx)
        .and_then(|n| n.children().ok())
        .and_then(|c| c.first().map(|n| decode_oid(n.content)))
        .unwrap_or_default();
    idx += 1;

    let sig_bytes = si_fields
        .get(idx)
        .ok_or_else(|| "SignerInfo missing signature OCTET STRING".to_string())?
        .content;

    let byte_range_digest = compute_digest(digest_alg, signed_bytes)
        .ok_or_else(|| format!("Unsupported digest algorithm OID: {digest_oid}"))?;

    let mut signing_time = None;
    let (integrity_ok, data_to_verify) = if let Some(attrs_node) = signed_attrs_node {
        let mut msg_digest: Option<Vec<u8>> = None;
        if let Ok(attrs) = attrs_node.children() {
            for attr in attrs {
                let Ok(parts) = attr.children() else {
                    continue;
                };
                if parts.len() < 2 {
                    continue;
                }
                let attr_oid = decode_oid(parts[0].content);
                if attr_oid == "1.2.840.113549.1.9.4"
                    && let Ok(vals) = parts[1].children()
                    && let Some(octet) = vals.first()
                {
                    msg_digest = Some(octet.content.to_vec());
                } else if attr_oid == "1.2.840.113549.1.9.5"
                    && let Ok(vals) = parts[1].children()
                    && let Some(t_node) = vals.first()
                {
                    signing_time = decode_asn1_time(*t_node);
                }
            }
        }
        let integrity = msg_digest
            .as_deref()
            .is_some_and(|d| d == byte_range_digest.as_slice());

        // Per RFC 5652 §5.4, replace outer [0] tag (0xA0) with SET OF (0x31) before hashing.
        let mut set_encoded = attrs_node.raw.to_vec();
        if !set_encoded.is_empty() {
            set_encoded[0] = 0x31;
        }
        (integrity, Some(set_encoded))
    } else {
        (true, None)
    };

    let sig_digest = if let Some(ref attrs_der) = data_to_verify {
        compute_digest(digest_alg, attrs_der)
    } else {
        Some(byte_range_digest.clone())
    };

    let effective_sig_alg = effective_rsa_digest_alg(&sig_alg_oid, digest_alg);
    let crypto_ok = if let (Some((n, e)), Some(digest_to_check)) =
        (&signer_cert.rsa_pub, sig_digest.as_deref())
    {
        if is_rsa_pkcs1_v15_oid(&sig_alg_oid) {
            let expected_alg = effective_sig_alg.unwrap_or(digest_alg);
            let final_digest = if expected_alg == digest_alg {
                digest_to_check.to_vec()
            } else if let Some(ref attrs_der) = data_to_verify {
                compute_digest(expected_alg, attrs_der).unwrap_or_default()
            } else {
                compute_digest(expected_alg, signed_bytes).unwrap_or_default()
            };
            Some(verify_rsa_pkcs1_v15(
                n,
                e,
                sig_bytes,
                expected_alg,
                &final_digest,
            ))
        } else {
            None
        }
    } else {
        None
    };

    // Build verified chain fingerprints (issuer certs whose RSA signature verifies child cert)
    let mut chain_fingerprints = Vec::new();
    let mut current = signer_cert.clone();
    for _ in 0..8 {
        if current.issuer_raw == current.subject_raw {
            break;
        }
        let parent = certs.iter().find(|c| {
            c.subject_raw == current.issuer_raw
                && c.fingerprint_sha256 != current.fingerprint_sha256
                && verify_cert_issued_by(&current, c)
        });
        if let Some(p) = parent {
            if !chain_fingerprints.contains(&p.fingerprint_sha256) {
                chain_fingerprints.push(p.fingerprint_sha256.clone());
            }
            current = p.clone();
        } else {
            break;
        }
    }
    let _ = &signer_cert.raw_der;
    let _ = &signer_cert.pub_alg_oid;

    Ok(VerifiedCmsResult {
        signer_cert,
        chain_fingerprints,
        digest_algorithm: digest_alg_label(digest_alg, &digest_oid),
        sig_algorithm: sig_alg_label(&sig_alg_oid),
        signing_time,
        integrity_ok,
        crypto_ok,
    })
}

fn match_signer_cert(certs: &[ParsedCert], sid_node: DerNode<'_>) -> Option<ParsedCert> {
    if sid_node.tag == 0x30
        && let Ok(parts) = sid_node.children()
        && parts.len() >= 2
    {
        let issuer_raw = parts[0].raw;
        let serial_hex = bytes_to_hex_upper(parts[1].content);
        if let Some(found) = certs
            .iter()
            .find(|c| c.issuer_raw == issuer_raw && c.serial_hex == serial_hex)
        {
            return Some(found.clone());
        }
    }
    certs.first().cloned()
}

fn verify_cert_issued_by(child: &ParsedCert, issuer: &ParsedCert) -> bool {
    let Some((n, e)) = &issuer.rsa_pub else {
        return false;
    };
    let Some(alg) = effective_rsa_digest_alg(&child.sig_alg_oid, DigestKind::Unknown) else {
        return false;
    };
    let Some(digest) = compute_digest(alg, &child.tbs_raw) else {
        return false;
    };
    verify_rsa_pkcs1_v15(n, e, &child.sig_bytes, alg, &digest)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DigestKind {
    Sha1,
    Sha256,
    Sha384,
    Sha512,
    Unknown,
}

fn digest_kind_from_oid(oid: &str) -> DigestKind {
    match oid {
        "1.3.14.3.2.26" => DigestKind::Sha1,
        "2.16.840.1.101.3.4.2.1" => DigestKind::Sha256,
        "2.16.840.1.101.3.4.2.2" => DigestKind::Sha384,
        "2.16.840.1.101.3.4.2.3" => DigestKind::Sha512,
        _ => DigestKind::Unknown,
    }
}

fn is_rsa_pkcs1_v15_oid(oid: &str) -> bool {
    matches!(
        oid,
        "1.2.840.113549.1.1.1"
            | "1.2.840.113549.1.1.5"
            | "1.2.840.113549.1.1.11"
            | "1.2.840.113549.1.1.12"
            | "1.2.840.113549.1.1.13"
    )
}

fn effective_rsa_digest_alg(sig_oid: &str, fallback: DigestKind) -> Option<DigestKind> {
    match sig_oid {
        "1.2.840.113549.1.1.1" => Some(fallback),
        "1.2.840.113549.1.1.5" => Some(DigestKind::Sha1),
        "1.2.840.113549.1.1.11" => Some(DigestKind::Sha256),
        "1.2.840.113549.1.1.12" => Some(DigestKind::Sha384),
        "1.2.840.113549.1.1.13" => Some(DigestKind::Sha512),
        _ => None,
    }
}

fn digest_alg_label(kind: DigestKind, oid: &str) -> String {
    match kind {
        DigestKind::Sha1 => "SHA-1".to_string(),
        DigestKind::Sha256 => "SHA-256".to_string(),
        DigestKind::Sha384 => "SHA-384".to_string(),
        DigestKind::Sha512 => "SHA-512".to_string(),
        DigestKind::Unknown => {
            if oid.is_empty() {
                "Unknown".to_string()
            } else {
                format!("OID {oid}")
            }
        }
    }
}

fn sig_alg_label(oid: &str) -> String {
    match oid {
        "1.2.840.113549.1.1.1" => "RSA".to_string(),
        "1.2.840.113549.1.1.5" => "SHA1withRSA".to_string(),
        "1.2.840.113549.1.1.10" => "RSASSA-PSS".to_string(),
        "1.2.840.113549.1.1.11" => "SHA256withRSA".to_string(),
        "1.2.840.113549.1.1.12" => "SHA384withRSA".to_string(),
        "1.2.840.113549.1.1.13" => "SHA512withRSA".to_string(),
        "1.2.840.10045.4.3.2" => "ECDSA-SHA256".to_string(),
        "1.2.840.10045.4.3.3" => "ECDSA-SHA384".to_string(),
        _ => {
            if oid.is_empty() {
                "Unknown".to_string()
            } else {
                format!("OID {oid}")
            }
        }
    }
}

fn compute_digest(kind: DigestKind, data: &[u8]) -> Option<Vec<u8>> {
    match kind {
        DigestKind::Sha1 => Some(sha1(data).to_vec()),
        DigestKind::Sha256 => Some(sha256(data).to_vec()),
        DigestKind::Sha384 => Some(sha384(data).to_vec()),
        DigestKind::Sha512 => Some(sha512(data).to_vec()),
        DigestKind::Unknown => None,
    }
}

fn verify_rsa_pkcs1_v15(
    n: &BigUint,
    e: &BigUint,
    sig_bytes: &[u8],
    digest_alg: DigestKind,
    expected_digest: &[u8],
) -> bool {
    let k = n.byte_len();
    if k < 11 || sig_bytes.len() > k {
        return false;
    }
    let sig_int = BigUint::from_be_bytes(sig_bytes);
    if sig_int.cmp(n) != std::cmp::Ordering::Less {
        return false;
    }

    let em = sig_int.mod_pow(e, n).to_be_bytes_padded(k);
    if em.len() != k || em[0] != 0x00 || em[1] != 0x01 {
        return false;
    }
    let mut i = 2usize;
    while i < em.len() && em[i] == 0xFF {
        i += 1;
    }
    if i < 10 || i >= em.len() || em[i] != 0x00 {
        return false;
    }
    let digest_info = &em[i + 1..];

    let prefix_null: &[u8] = match digest_alg {
        DigestKind::Sha1 => &[
            0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2B, 0x0E, 0x03, 0x02, 0x1A, 0x05, 0x00, 0x04,
            0x14,
        ],
        DigestKind::Sha256 => &[
            0x30, 0x31, 0x30, 0x0D, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x01, 0x05, 0x00, 0x04, 0x20,
        ],
        DigestKind::Sha384 => &[
            0x30, 0x41, 0x30, 0x0D, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x02, 0x05, 0x00, 0x04, 0x30,
        ],
        DigestKind::Sha512 => &[
            0x30, 0x51, 0x30, 0x0D, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x03, 0x05, 0x00, 0x04, 0x40,
        ],
        DigestKind::Unknown => return false,
    };

    // Some older signers omit the optional ASN.1 NULL parameter inside AlgorithmIdentifier.
    let prefix_no_null: &[u8] = match digest_alg {
        DigestKind::Sha1 => &[
            0x30, 0x1F, 0x30, 0x07, 0x06, 0x05, 0x2B, 0x0E, 0x03, 0x02, 0x1A, 0x04, 0x14,
        ],
        DigestKind::Sha256 => &[
            0x30, 0x2F, 0x30, 0x0B, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x01, 0x04, 0x20,
        ],
        DigestKind::Sha384 => &[
            0x30, 0x3F, 0x30, 0x0B, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x02, 0x04, 0x30,
        ],
        DigestKind::Sha512 => &[
            0x30, 0x4F, 0x30, 0x0B, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02,
            0x03, 0x04, 0x40,
        ],
        DigestKind::Unknown => return false,
    };

    let matches = |prefix: &[u8]| {
        digest_info.len() == prefix.len() + expected_digest.len()
            && &digest_info[..prefix.len()] == prefix
            && &digest_info[prefix.len()..] == expected_digest
    };
    matches(prefix_null) || matches(prefix_no_null)
}

// =============================================================================
// Pure-Rust BigUint for RSA Modular Exponentiation (safe, zero dependencies)
// =============================================================================

#[derive(Clone, Debug)]
struct BigUint {
    /// Little-endian 32-bit limbs, trimmed of trailing zero limbs.
    limbs: Vec<u32>,
}

impl BigUint {
    fn zero() -> Self {
        Self { limbs: Vec::new() }
    }

    fn one() -> Self {
        Self { limbs: vec![1] }
    }

    fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    fn trim(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut start = 0usize;
        while start < bytes.len() && bytes[start] == 0 {
            start += 1;
        }
        let slice = &bytes[start..];
        if slice.is_empty() {
            return Self::zero();
        }
        let mut limbs = Vec::with_capacity(slice.len().div_ceil(4));
        let mut i = slice.len();
        while i > 0 {
            let mut word = 0u32;
            let lo = i.saturating_sub(4);
            for &b in &slice[lo..i] {
                word = (word << 8) | b as u32;
            }
            limbs.push(word);
            i = lo;
        }
        let mut out = Self { limbs };
        out.trim();
        out
    }

    fn byte_len(&self) -> usize {
        let Some(&top) = self.limbs.last() else {
            return 0;
        };
        let top_bytes = (32 - top.leading_zeros()).div_ceil(8) as usize;
        (self.limbs.len() - 1) * 4 + top_bytes
    }

    fn bit_len(&self) -> usize {
        let Some(&top) = self.limbs.last() else {
            return 0;
        };
        (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros()) as usize
    }

    fn get_bit(&self, bit: usize) -> bool {
        let limb = bit / 32;
        let off = bit % 32;
        self.limbs.get(limb).is_some_and(|&w| (w >> off) & 1 != 0)
    }

    fn to_be_bytes_padded(&self, len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for (i, &w) in self.limbs.iter().enumerate() {
            let le = w.to_le_bytes();
            for (j, &b) in le.iter().enumerate() {
                let idx = i * 4 + j;
                if idx < len {
                    out[len - 1 - idx] = b;
                }
            }
        }
        out
    }

    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        if self.limbs.len() != other.limbs.len() {
            return self.limbs.len().cmp(&other.limbs.len());
        }
        for (&a, &b) in self.limbs.iter().rev().zip(other.limbs.iter().rev()) {
            if a != b {
                return a.cmp(&b);
            }
        }
        std::cmp::Ordering::Equal
    }

    fn sub_assign(&mut self, other: &Self) {
        let mut borrow = 0i64;
        for i in 0..self.limbs.len() {
            let a = self.limbs[i] as i64;
            let b = other.limbs.get(i).copied().unwrap_or(0) as i64;
            let mut diff = a - b - borrow;
            if diff < 0 {
                diff += 1i64 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            self.limbs[i] = diff as u32;
        }
        self.trim();
    }

    fn mul(&self, other: &Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::zero();
        }
        let mut res = vec![0u32; self.limbs.len() + other.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry = 0u64;
            for (j, &b) in other.limbs.iter().enumerate() {
                let cur = res[i + j] as u64 + a as u64 * b as u64 + carry;
                res[i + j] = cur as u32;
                carry = cur >> 32;
            }
            res[i + other.limbs.len()] = (res[i + other.limbs.len()] as u64 + carry) as u32;
        }
        let mut out = Self { limbs: res };
        out.trim();
        out
    }

    fn shl_bits(&self, shift: usize) -> Self {
        if self.is_zero() || shift == 0 {
            return self.clone();
        }
        let word_shift = shift / 32;
        let bit_shift = shift % 32;
        let mut out = vec![0u32; self.limbs.len() + word_shift + 1];
        let mut carry = 0u32;
        for (i, &w) in self.limbs.iter().enumerate() {
            if bit_shift == 0 {
                out[i + word_shift] = w;
            } else {
                out[i + word_shift] = (w << bit_shift) | carry;
                carry = w >> (32 - bit_shift);
            }
        }
        if bit_shift != 0 {
            out[self.limbs.len() + word_shift] = carry;
        }
        let mut res = Self { limbs: out };
        res.trim();
        res
    }

    fn rem(&self, modulus: &Self) -> Self {
        if modulus.is_zero() || self.cmp(modulus) == std::cmp::Ordering::Less {
            return self.clone();
        }
        let mut r = self.clone();
        let m_bits = modulus.bit_len();
        while r.cmp(modulus) != std::cmp::Ordering::Less {
            let r_bits = r.bit_len();
            let shift = r_bits.saturating_sub(m_bits);
            let mut shifted = modulus.shl_bits(shift);
            if r.cmp(&shifted) == std::cmp::Ordering::Less {
                shifted = modulus.shl_bits(shift.saturating_sub(1));
            }
            r.sub_assign(&shifted);
        }
        r
    }

    fn mod_pow(&self, exp: &Self, modulus: &Self) -> Self {
        if modulus.is_zero() {
            return Self::zero();
        }
        let mut result = Self::one();
        let mut base = self.rem(modulus);
        let bits = exp.bit_len();
        for bit in 0..bits {
            if exp.get_bit(bit) {
                result = result.mul(&base).rem(modulus);
            }
            if bit + 1 < bits {
                base = base.mul(&base).rem(modulus);
            }
        }
        result
    }
}

// =============================================================================
// Pure-Rust FIPS Hash Functions: SHA-1, SHA-256, SHA-384, SHA-512
// =============================================================================

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x67452301;
    let mut h1: u32 = 0xEFCDAB89;
    let mut h2: u32 = 0x98BADCFE;
    let mut h3: u32 = 0x10325476;
    let mut h4: u32 = 0xC3D2E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let next = [a, b, c, d, e, f, g, hh];
        for i in 0..8 {
            h[i] = h[i].wrapping_add(next[i]);
        }
    }

    let mut out = [0u8; 32];
    for (i, &val) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&val.to_be_bytes());
    }
    out
}

const SHA512_K: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
    0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
    0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
    0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
    0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
    0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
    0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
    0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

fn sha512_core(mut h: [u64; 8], data: &[u8]) -> [u64; 8] {
    let bit_len = (data.len() as u128).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 128 != 112 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(128) {
        let mut w = [0u64; 80];
        for i in 0..16 {
            w[i] = u64::from_be_bytes([
                chunk[i * 8],
                chunk[i * 8 + 1],
                chunk[i * 8 + 2],
                chunk[i * 8 + 3],
                chunk[i * 8 + 4],
                chunk[i * 8 + 5],
                chunk[i * 8 + 6],
                chunk[i * 8 + 7],
            ]);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA512_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let next = [a, b, c, d, e, f, g, hh];
        for i in 0..8 {
            h[i] = h[i].wrapping_add(next[i]);
        }
    }
    h
}

fn sha512(data: &[u8]) -> [u8; 64] {
    let h = sha512_core(
        [
            0x6a09e667f3bcc908,
            0xbb67ae8584caa73b,
            0x3c6ef372fe94f82b,
            0xa54ff53a5f1d36f1,
            0x510e527fade682d1,
            0x9b05688c2b3e6c1f,
            0x1f83d9abfb41bd6b,
            0x5be0cd19137e2179,
        ],
        data,
    );
    let mut out = [0u8; 64];
    for (i, &val) in h.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&val.to_be_bytes());
    }
    out
}

fn sha384(data: &[u8]) -> [u8; 48] {
    let h = sha512_core(
        [
            0xcbbb9d5dc1059ed8,
            0x629a292a367cd507,
            0x9159015a3070dd17,
            0x152fecd8f70e5939,
            0x67332667ffc00b31,
            0x8eb44a8768581511,
            0xdb0c2e0d64f98fa7,
            0x47b5481dbefa4fa4,
        ],
        data,
    );
    let mut out = [0u8; 48];
    for (i, &val) in h[..6].iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&val.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fips_hash_vectors_match() {
        assert_eq!(
            bytes_to_hex_upper(&sha1(b"abc")),
            "A9993E364706816ABA3E25717850C26C9CD0D89D"
        );
        assert_eq!(
            bytes_to_hex_upper(&sha256(b"abc")),
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        );
        assert_eq!(
            bytes_to_hex_upper(&sha384(b"abc")),
            "CB00753F45A35E8BB5A03D699AC65007272C32AB0EDED1631A8B605A43FF5BED8086072BA1E7CC2358BAECA134C825A7"
        );
        assert_eq!(
            bytes_to_hex_upper(&sha512(b"abc")),
            "DDAF35A193617ABACC417349AE20413112E6FA4E89A97EA20A9EEEE64B55D39A2192992A274FC1A836BA3C23A3FEEBBD454D4423643CE80E2A9AC94FA54CA49F"
        );
    }

    #[test]
    fn trust_store_persists_and_toggles_signature_status() {
        let temp_store = std::env::temp_dir().join("lipi_trust_store_test.txt");
        let _ = std::fs::remove_file(&temp_store);

        let fp = bytes_to_hex_upper(&sha256(b"sample-cert"));
        let mut store = TrustStore::load_from(temp_store.clone());
        assert!(!store.is_trusted(&fp));

        store
            .trust_fingerprint(&fp, "UIDAI Test", "CN=UIDAI Test")
            .expect("save trust store");
        let reloaded = TrustStore::load_from(temp_store.clone());
        assert!(reloaded.is_trusted(&fp));

        let mut sigs = vec![DigitalSignatureInfo {
            field_name: "Sig1".to_string(),
            page_index: 0,
            display_rect: [100.0, 500.0, 140.0, 50.0],
            signer_name: "UIDAI Test".to_string(),
            issuer_name: "Issuer".to_string(),
            subject_summary: "CN=UIDAI Test".to_string(),
            serial_hex: "01".to_string(),
            signing_time: None,
            reason: None,
            location: None,
            sub_filter: Some("adbe.pkcs7.detached".to_string()),
            digest_algorithm: "SHA-256".to_string(),
            sig_algorithm: "SHA256withRSA".to_string(),
            valid_from: None,
            valid_to: None,
            fingerprint_sha256: fp.clone(),
            chain_fingerprints: Vec::new(),
            integrity_ok: true,
            crypto_ok: Some(true),
            is_trusted: false,
            status: SignatureStatus::Untrusted,
            detail: String::new(),
        }];
        refresh_signature_trust(&mut sigs, &reloaded);
        assert_eq!(sigs[0].status, SignatureStatus::Valid);

        // Tampered document MUST stay Invalid even if cert is trusted!
        sigs[0].integrity_ok = false;
        refresh_signature_trust(&mut sigs, &reloaded);
        assert_eq!(sigs[0].status, SignatureStatus::Invalid);

        let _ = std::fs::remove_file(&temp_store);
    }

    #[test]
    fn biguint_mod_pow_works() {
        let base = BigUint::from_be_bytes(&4u32.to_be_bytes());
        let exp = BigUint::from_be_bytes(&13u32.to_be_bytes());
        let modu = BigUint::from_be_bytes(&497u32.to_be_bytes());
        assert_eq!(base.mod_pow(&exp, &modu).to_be_bytes_padded(2), [0x01, 0xBD]); // 445
    }
}
