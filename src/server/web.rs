//! Embedding and serving of the native single-page **Web 看板**.
//!
//! `web/` is compiled into the `agent-hub` binary by `rust-embed`; requests
//! never read dashboard files from the filesystem. The asset handler accepts
//! only canonical relative paths below `assets/`, and every response is
//! same-origin (no CDN, fonts or script hosts). Raw, gzip and brotli variants
//! plus SHA-256 ETags are prepared once on first use and served from `Bytes`
//! without per-request copies.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Write;
use std::sync::LazyLock;

use axum::{
    body::Body,
    extract::Path,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::Response,
};
use bytes::Bytes;
use flate2::{Compression, write::GzEncoder};
use rust_embed::RustEmbed;
use sha2::{Digest, Sha256};

use super::ApiError;

#[derive(RustEmbed)]
#[folder = "web/"]
struct Dashboard;

const INDEX_FILE: &str = "index.html";
const ASSET_PREFIX: &str = "assets/";
const MAX_ASSET_PATH_BYTES: usize = 256;
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; \
style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; \
font-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";
/// The owner usage guide (`docs/agent-hub-使用指南.html`) is embedded at compile
/// time. The source keeps its repo-relative stylesheet link so the file still
/// works when opened offline from `docs/`; the online route rewrites that one
/// link to the embedded `/assets/tokens.css`.
const GUIDE_HTML: &str = include_str!("../../docs/agent-hub-使用指南.html");
const GUIDE_CSS_HREF_OFFLINE: &str = "href=\"../web/assets/tokens.css\"";
const GUIDE_CSS_HREF_ONLINE: &str = "href=\"/assets/tokens.css\"";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentCoding {
    Identity,
    Gzip,
    Brotli,
}

struct PreparedAsset {
    raw: Bytes,
    gzip: Bytes,
    brotli: Bytes,
    etag_identity: String,
    etag_gzip: String,
    etag_brotli: String,
    content_type: String,
}

impl PreparedAsset {
    fn new(key: &str, data: Cow<'static, [u8]>) -> Self {
        let raw = match data {
            // Release builds borrow the binary's rodata directly: Bytes::from_static
            // adds only a refcount header and never copies the embedded bytes.
            Cow::Borrowed(bytes) => Bytes::from_static(bytes),
            Cow::Owned(bytes) => Bytes::from(bytes),
        };
        let gzip = Bytes::from(compress_gzip(&raw));
        let brotli = Bytes::from(compress_brotli(&raw));
        let mime = mime_guess::from_path(key)
            .first_or_octet_stream()
            .to_string();
        let content_type = if is_textual_mime(&mime) {
            format!("{mime}; charset=utf-8")
        } else {
            mime
        };
        Self {
            etag_identity: sha256_etag(&raw, ""),
            etag_gzip: sha256_etag(&gzip, "gzip"),
            etag_brotli: sha256_etag(&brotli, "br"),
            raw,
            gzip,
            brotli,
            content_type,
        }
    }

    fn encoded(&self, coding: ContentCoding) -> (&Bytes, &str) {
        match coding {
            ContentCoding::Identity => (&self.raw, self.etag_identity.as_str()),
            ContentCoding::Gzip => (&self.gzip, self.etag_gzip.as_str()),
            ContentCoding::Brotli => (&self.brotli, self.etag_brotli.as_str()),
        }
    }
}

static ASSETS: LazyLock<HashMap<String, PreparedAsset>> = LazyLock::new(|| {
    let mut assets = HashMap::new();
    for name in Dashboard::iter() {
        if let Some(file) = Dashboard::get(name.as_ref()) {
            let key = name.into_owned();
            assets.insert(key.clone(), PreparedAsset::new(&key, file.data));
        }
    }
    assets
});

struct GuideAsset {
    asset: PreparedAsset,
    csp: String,
}

static GUIDE: LazyLock<GuideAsset> = LazyLock::new(|| {
    let html = guide_html();
    let csp = guide_content_security_policy(&html);
    GuideAsset {
        asset: PreparedAsset::new("guide.html", Cow::Owned(html.into_bytes())),
        csp,
    }
});

/// The guide as served online: only the shared stylesheet link is rewritten.
fn guide_html() -> String {
    GUIDE_HTML.replace(GUIDE_CSS_HREF_OFFLINE, GUIDE_CSS_HREF_ONLINE)
}

/// Same-origin policy as the dashboard. The guide is a static embedded document
/// whose theme bootstrap, scrollspy/search and copy helpers are inline scripts;
/// under `script-src 'self'` those would be silently blocked. Instead of
/// relaxing the directive with `'unsafe-inline'`, the policy authorises the
/// SHA-256 hash of every inline `<script>` actually present in the document.
fn guide_content_security_policy(html: &str) -> String {
    let mut policy = String::from("default-src 'self'; script-src 'self'");
    for hash in inline_script_hashes(html) {
        policy.push(' ');
        policy.push_str(&hash);
    }
    policy.push_str(
        "; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; \
         font-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
    );
    policy
}

/// CSP source expressions (`'sha256-<base64>'`) for every inline script block,
/// in document order. Scripts with a `src` attribute are already covered by
/// `'self'` and contribute no hash.
fn inline_script_hashes(html: &str) -> Vec<String> {
    let mut hashes = Vec::new();
    let mut rest = html;
    while let Some(offset) = rest.find("<script") {
        let after_open = &rest[offset + "<script".len()..];
        let Some(open_end) = after_open.find('>') else {
            break;
        };
        let attributes = &after_open[..open_end];
        let body_start = open_end + 1;
        let Some(close) = after_open[body_start..].find("</script>") else {
            break;
        };
        let body = &after_open[body_start..body_start + close];
        if !attributes.contains("src=") {
            // Browsers normalise CRLF/CR to LF before hashing inline script
            // text (HTML input stream preprocessing); a Windows checkout of the
            // guide may carry CRLF, so hash the same normalised text.
            let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
            let digest = Sha256::digest(normalized.as_bytes());
            hashes.push(format!("'sha256-{}'", base64_encode(&digest)));
        }
        rest = &after_open[body_start + close + "</script>".len()..];
    }
    hashes
}

/// Minimal RFC 4648 base64 encoder for CSP hashes (32-byte SHA-256 digests).
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = chunk[0];
        let second = *chunk.get(1).unwrap_or(&0);
        let third = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[usize::from(first >> 2)] as char);
        out.push(TABLE[usize::from(((first & 0x03) << 4) | (second >> 4))] as char);
        if chunk.len() > 1 {
            out.push(TABLE[usize::from(((second & 0x0f) << 2) | (third >> 6))] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[usize::from(third & 0x3f)] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn compress_gzip(raw: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::new(5));
    encoder
        .write_all(raw)
        .expect("in-memory gzip compression must not fail");
    encoder
        .finish()
        .expect("in-memory gzip finalization must not fail")
}

fn compress_brotli(raw: &[u8]) -> Vec<u8> {
    let mut compressed = Vec::new();
    {
        // Quality 4 gives an excellent static-asset ratio while keeping the
        // one-time LazyLock warmup short.
        let mut writer = brotli::CompressorWriter::new(&mut compressed, 8192, 4, 22);
        writer
            .write_all(raw)
            .expect("in-memory brotli compression must not fail");
    }
    compressed
}

fn sha256_etag(bytes: &[u8], suffix: &str) -> String {
    let digest = Sha256::digest(bytes);
    let mut tag = String::with_capacity(2 + 64 + suffix.len() + 1);
    tag.push('"');
    for byte in digest {
        tag.push_str(&format!("{byte:02x}"));
    }
    if !suffix.is_empty() {
        tag.push('-');
        tag.push_str(suffix);
    }
    tag.push('"');
    tag
}

pub(crate) async fn index(headers: HeaderMap) -> Result<Response, ApiError> {
    embedded_response(INDEX_FILE, &headers)
}

/// The compact desktop popover document. It is embedded and protected by the
/// same headers and same-origin CSP as the full dashboard.
pub(crate) async fn panel(headers: HeaderMap) -> Result<Response, ApiError> {
    embedded_response("panel.html", &headers)
}

/// Read-only route for the owner usage guide. It shares the dashboard's
/// embedded-asset pipeline (gzip/brotli negotiation, ETag/304, same-origin
/// security headers, `text/html; charset=utf-8`) with one difference: the
/// stylesheet link is served online (`/assets/tokens.css`) and the CSP carries
/// the hashes of the guide's inline scripts.
pub(crate) async fn guide(headers: HeaderMap) -> Result<Response, ApiError> {
    let guide = &*GUIDE;
    prepared_response(&guide.asset, &headers, &guide.csp)
}

pub(crate) async fn asset(
    Path(path): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !is_safe_asset_path(&path) {
        return Err(ApiError::not_found("asset not found"));
    }
    embedded_response(&format!("{ASSET_PREFIX}{path}"), &headers)
}

/// A canonical relative asset path: non-empty segments only, no traversal,
/// no backslashes and no control characters. The wildcard segment has already
/// been percent-decoded by Axum, so encoded variants are covered as well.
fn is_safe_asset_path(path: &str) -> bool {
    if path.is_empty() || path.len() > MAX_ASSET_PATH_BYTES || path.contains('\\') {
        return false;
    }
    if path.chars().any(char::is_control) {
        return false;
    }
    path.split('/')
        .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn select_encoding(header_value: Option<&HeaderValue>) -> ContentCoding {
    let Some(value) = header_value.and_then(|value| value.to_str().ok()) else {
        return ContentCoding::Identity;
    };
    let mut brotli_q: Option<f32> = None;
    let mut gzip_q: Option<f32> = None;
    let mut identity_q: Option<f32> = None;
    let mut wildcard_q: Option<f32> = None;
    for item in value.split(',') {
        let mut pieces = item.split(';');
        let name = pieces.next().unwrap_or("").trim().to_ascii_lowercase();
        let mut quality = 1.0_f32;
        for parameter in pieces {
            if let Some(raw) = parameter.trim().strip_prefix("q=") {
                quality = raw.trim().parse::<f32>().unwrap_or(0.0);
            }
        }
        match name.as_str() {
            "br" => brotli_q = Some(quality),
            "gzip" => gzip_q = Some(quality),
            "identity" => identity_q = Some(quality),
            "*" => wildcard_q = Some(quality),
            _ => {}
        }
    }
    let wildcard = wildcard_q.unwrap_or(0.0);
    let brotli = brotli_q.unwrap_or(wildcard);
    let gzip = gzip_q.unwrap_or(wildcard);
    // Identity is the fallback, not an implicit q=1 competitor: a client that
    // sends `Accept-Encoding: gzip;q=0.8` still prefers gzip over an unlisted
    // identity coding. An explicit `identity;q=...` always participates.
    let identity = identity_q.unwrap_or(0.0);
    if brotli > 0.0 && brotli >= gzip && brotli >= identity {
        ContentCoding::Brotli
    } else if gzip > 0.0 && gzip >= identity {
        ContentCoding::Gzip
    } else {
        ContentCoding::Identity
    }
}

fn etag_matches(header_value: Option<&HeaderValue>, etag: &str) -> bool {
    let Some(value) = header_value.and_then(|value| value.to_str().ok()) else {
        return false;
    };
    let value = value.trim();
    if value == "*" {
        return true;
    }
    value.split(',').any(|candidate| {
        let candidate = candidate.trim();
        let candidate = candidate.strip_prefix("W/").unwrap_or(candidate);
        candidate == etag
    })
}

fn embedded_response(key: &str, request_headers: &HeaderMap) -> Result<Response, ApiError> {
    let Some(asset) = ASSETS.get(key) else {
        return Err(ApiError::not_found("asset not found"));
    };
    prepared_response(asset, request_headers, CONTENT_SECURITY_POLICY)
}

fn prepared_response(
    asset: &PreparedAsset,
    request_headers: &HeaderMap,
    csp: &str,
) -> Result<Response, ApiError> {
    let coding = select_encoding(request_headers.get(header::ACCEPT_ENCODING));
    let (encoded_body, etag) = asset.encoded(coding);
    let not_modified = etag_matches(request_headers.get(header::IF_NONE_MATCH), etag);
    let mut response = if not_modified {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::NOT_MODIFIED;
        response
    } else {
        Response::new(Body::from(encoded_body.clone()))
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&asset.content_type)
            .map_err(|_| ApiError::internal("embedded asset has an invalid content type"))?,
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        header::ETAG,
        HeaderValue::from_str(etag)
            .map_err(|_| ApiError::internal("embedded asset has an invalid ETag"))?,
    );
    headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if !not_modified {
        match coding {
            ContentCoding::Identity => {}
            ContentCoding::Gzip => {
                headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
            }
            ContentCoding::Brotli => {
                headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
            }
        }
    }
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_str(csp)
            .map_err(|_| ApiError::internal("response CSP contains invalid characters"))?,
    );
    Ok(response)
}

fn is_textual_mime(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime == "application/javascript"
        || mime == "application/json"
        || mime == "image/svg+xml"
}

#[cfg(test)]
mod tests {
    use super::{
        ContentCoding, GUIDE_HTML, base64_encode, etag_matches, guide_content_security_policy,
        guide_html, inline_script_hashes, is_safe_asset_path, select_encoding,
    };
    use axum::http::HeaderValue;

    #[test]
    fn rejects_traversal_and_non_canonical_asset_paths() {
        for safe in ["app.css", "app.js", "nested/font.woff2"] {
            assert!(is_safe_asset_path(safe), "{safe} should be accepted");
        }
        for unsafe_path in [
            "",
            "/app.css",
            "../Cargo.toml",
            "nested/../app.css",
            "nested//app.js",
            "nested\\app.js",
            "..\\Cargo.toml",
            "app.js\0.png",
        ] {
            assert!(
                !is_safe_asset_path(unsafe_path),
                "{unsafe_path:?} should be rejected"
            );
        }
    }

    #[test]
    fn content_negotiation_honours_quality_and_zero_values() {
        let value = |text: &'static str| HeaderValue::from_static(text);
        assert_eq!(select_encoding(None), ContentCoding::Identity);
        assert_eq!(select_encoding(Some(&value("gzip"))), ContentCoding::Gzip);
        assert_eq!(
            select_encoding(Some(&value("gzip, deflate, br"))),
            ContentCoding::Brotli
        );
        assert_eq!(
            select_encoding(Some(&value("br;q=0, gzip;q=0.8"))),
            ContentCoding::Gzip
        );
        assert_eq!(
            select_encoding(Some(&value("br;q=0, gzip;q=0"))),
            ContentCoding::Identity
        );
        assert_eq!(
            select_encoding(Some(&value("gzip;q=0.4, identity;q=0.9"))),
            ContentCoding::Identity
        );
    }

    #[test]
    fn if_none_match_accepts_lists_and_weak_comparison() {
        let value = HeaderValue::from_static("\"old\", W/\"current\"");
        assert!(etag_matches(Some(&value), "\"current\""));
        assert!(!etag_matches(Some(&value), "\"other\""));
        assert!(etag_matches(
            Some(&HeaderValue::from_static("*")),
            "\"anything\""
        ));
    }

    #[test]
    fn guide_html_rewrites_only_the_shared_stylesheet_href() {
        assert!(GUIDE_HTML.contains("href=\"../web/assets/tokens.css\""));
        let online = guide_html();
        assert!(online.contains("href=\"/assets/tokens.css\""));
        assert!(!online.contains("../web/assets/"));
        assert_eq!(online.matches("href=\"/assets/tokens.css\"").count(), 1);
        assert_eq!(online, GUIDE_HTML.replace(
            "href=\"../web/assets/tokens.css\"",
            "href=\"/assets/tokens.css\""
        ));
    }

    #[test]
    fn guide_csp_hashes_every_inline_script_and_keeps_other_directives_strict() {
        let html = "<script>console.log('a')</script><script src=\"/assets/app.js\"></script><script>console.log('b')</script>";
        let hashes = inline_script_hashes(html);
        assert_eq!(hashes.len(), 2, "external scripts must not contribute hashes");
        for hash in &hashes {
            assert!(hash.starts_with("'sha256-"), "{hash}");
            assert!(hash.ends_with('\''), "{hash}");
        }
        let policy = guide_content_security_policy(html);
        assert!(policy.starts_with("default-src 'self'; script-src 'self' 'sha256-"));
        assert!(policy.contains("frame-ancestors 'none'"));
        assert!(policy.contains("connect-src 'self'"));
        assert!(!policy.contains("unsafe-eval"));
        let script_src = policy
            .split("script-src")
            .nth(1)
            .and_then(|rest| rest.split(';').next())
            .expect("script-src directive");
        assert!(!script_src.contains("unsafe-inline"), "{script_src}");
        let embedded = guide_content_security_policy(&guide_html());
        assert!(
            embedded.contains("'sha256-"),
            "the embedded guide must hash its inline scripts: {embedded}"
        );
        assert_eq!(
            inline_script_hashes(&guide_html()).len(),
            2,
            "the guide carries exactly the head theme bootstrap and the tail interaction script"
        );
    }

    #[test]
    fn inline_script_hashes_normalise_crlf_line_endings() {
        let lf = "<script>\nconsole.log('x');\n</script>";
        let crlf = "<script>\r\nconsole.log('x');\r\n</script>";
        let bare_cr = "<script>\rconsole.log('x');\r</script>";
        assert_eq!(inline_script_hashes(lf), inline_script_hashes(crlf));
        assert_eq!(inline_script_hashes(lf), inline_script_hashes(bare_cr));
    }

    #[test]
    fn base64_encoder_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }
}
