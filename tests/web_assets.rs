mod support;

use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::collections::HashSet;
use support::TestServer;

fn client() -> Client {
    Client::builder()
        .no_proxy()
        .build()
        .expect("build web asset test client")
}

fn header_value(response: &reqwest::Response, name: &str) -> String {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn root_serves_embedded_dashboard_and_health_lives_at_api_health() {
    let server = TestServer::start().await;
    let client = client();

    let response = client
        .get(server.http.url("/"))
        .send()
        .await
        .expect("GET /");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_value(&response, "content-type"),
        "text/html; charset=utf-8"
    );
    assert_eq!(header_value(&response, "x-content-type-options"), "nosniff");
    let csp = header_value(&response, "content-security-policy");
    assert!(csp.contains("default-src 'self'"), "CSP: {csp}");
    assert!(csp.contains("script-src 'self'"), "CSP: {csp}");
    assert!(!csp.contains("unsafe-eval"), "CSP: {csp}");
    let body = response.text().await.expect("read dashboard HTML");
    assert!(body.starts_with("<!doctype html>"), "{body:.120}");
    assert!(body.contains("<title>Agent Hub"));
    assert!(body.contains("待裁决收件箱"));
    assert!(body.contains("href=\"/assets/app.css\""));
    assert!(body.contains("src=\"/assets/app.js\""));
    assert!(body.contains("aria-label=\"全局状态概览\""));
    assert!(
        !body.trim_start().starts_with('{'),
        "the root must no longer return the old JSON health payload"
    );

    let response = client
        .get(server.http.url("/api/health"))
        .send()
        .await
        .expect("GET /api/health");
    assert_eq!(response.status(), StatusCode::OK);
    let content_type = header_value(&response, "content-type");
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    let health: Value = response.json().await.expect("parse health JSON");
    assert_eq!(health["name"], "agent-hub");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(health["status"], "ok");
    assert_eq!(health.as_object().expect("health object").len(), 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn embedded_assets_have_correct_types_and_index_references_resolve() {
    let server = TestServer::start().await;
    let client = client();

    let mut bodies = Vec::new();
    for (path, expected_type) in [
        ("/assets/tokens.css", "text/css; charset=utf-8"),
        ("/assets/app.css", "text/css; charset=utf-8"),
        ("/assets/styles.css", "text/css; charset=utf-8"),
        ("/assets/app.js", "text/javascript; charset=utf-8"),
        ("/assets/favicon.svg", "image/svg+xml; charset=utf-8"),
    ] {
        let response = client
            .get(server.http.url(path))
            .send()
            .await
            .unwrap_or_else(|error| panic!("GET {path}: {error}"));
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            header_value(&response, "content-type"),
            expected_type,
            "{path}"
        );
        assert_eq!(
            header_value(&response, "x-content-type-options"),
            "nosniff",
            "{path}"
        );
        let body = response.text().await.expect("read embedded asset");
        assert!(!body.is_empty(), "{path} must not be empty");
        // favicon.svg carries the standard XML namespace URI, so scan only
        // the HTML/CSS/JS documents for remote resource URLs.
        if path != "/assets/favicon.svg" {
            bodies.push((path, body));
        }
    }

    let index = client
        .get(server.http.url("/"))
        .send()
        .await
        .expect("GET /")
        .text()
        .await
        .expect("read index");
    bodies.push(("/", index.clone()));

    let mut references = Vec::new();
    for marker in ["src=\"/assets/", "href=\"/assets/"] {
        for rest in index.split(marker).skip(1) {
            let path = rest.split('"').next().expect("asset path before quote");
            references.push(format!("/assets/{path}"));
        }
    }
    assert!(
        references.iter().any(|path| path == "/assets/app.css"),
        "index must reference the stylesheet: {references:?}"
    );
    assert!(
        references.iter().any(|path| path == "/assets/styles.css"),
        "index must reference the v0.6.0 overlay stylesheet: {references:?}"
    );
    assert!(
        references.iter().any(|path| path == "/assets/app.js"),
        "index must reference the script: {references:?}"
    );
    assert!(
        references.iter().any(|path| path == "/assets/favicon.svg"),
        "index must reference the favicon: {references:?}"
    );
    for path in &references {
        let response = client
            .get(server.http.url(path))
            .send()
            .await
            .unwrap_or_else(|error| panic!("GET referenced {path}: {error}"));
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }

    // The native dashboard is self-contained: no CDN, font host or remote asset URL.
    for (path, body) in &bodies {
        assert!(!body.contains("http://"), "{path} contains a remote URL");
        assert!(!body.contains("https://"), "{path} contains a remote URL");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unknown_assets_and_encoded_traversal_paths_return_json_404_without_leaks() {
    let server = TestServer::start().await;
    let client = client();

    for path in [
        "/assets/missing.js",
        "/assets/",
        "/assets/nested/missing.css",
        "/assets/%2e%2e/Cargo.toml",
        "/assets/%2e%2e%2fCargo.toml",
        "/assets/..%2fCargo.toml",
        "/assets/%2e%2e%5cCargo.toml",
        "/assets/..%5c..%5cCargo.toml",
        "/assets/%2fCargo.toml",
        "/assets/%00",
    ] {
        let response = client
            .get(server.http.url(path))
            .send()
            .await
            .unwrap_or_else(|error| panic!("GET {path}: {error}"));
        let status = response.status();
        let body = response.text().await.expect("read 404 body");
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(!body.contains("[package]"), "{path} leaked Cargo.toml");
        assert!(
            !body.contains("rust-embed"),
            "{path} leaked dependency data"
        );
        assert!(!body.contains("pub fn"), "{path} leaked Rust source");
        let payload: Value = serde_json::from_str(&body).unwrap_or_else(|error| {
            panic!("{path} did not return structured JSON: {error}: {body}")
        });
        assert_eq!(payload["error"]["code"], "not_found", "{path}: {body}");
    }

    let (status, payload) = server.http.get("/api/does-not-exist").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(payload["error"]["code"], "not_found");

    let response = client
        .get(server.http.url("/assets/app.js"))
        .send()
        .await
        .expect("GET valid asset after rejected paths");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_value(&response, "content-type"),
        "text/javascript; charset=utf-8"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn panel_and_its_assets_are_embedded_under_the_same_strict_same_origin_csp() {
    let server = TestServer::start().await;
    let client = client();

    let root = client
        .get(server.http.url("/"))
        .send()
        .await
        .expect("GET /");
    assert_eq!(root.status(), StatusCode::OK);
    let csp = header_value(&root, "content-security-policy");
    assert!(csp.contains("default-src 'self'"), "CSP: {csp}");
    assert!(csp.contains("script-src 'self'"), "CSP: {csp}");
    assert!(csp.contains("connect-src 'self'"), "CSP: {csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "CSP: {csp}");
    assert!(!csp.contains("unsafe-eval"), "CSP: {csp}");

    let panel = client
        .get(server.http.url("/panel"))
        .send()
        .await
        .expect("GET /panel");
    assert_eq!(panel.status(), StatusCode::OK);
    assert_eq!(
        header_value(&panel, "content-type"),
        "text/html; charset=utf-8"
    );
    assert_eq!(header_value(&panel, "content-security-policy"), csp);
    assert_eq!(header_value(&panel, "x-content-type-options"), "nosniff");
    assert_eq!(header_value(&panel, "referrer-policy"), "no-referrer");
    assert_eq!(header_value(&panel, "x-frame-options"), "DENY");
    assert_eq!(header_value(&panel, "cache-control"), "no-cache");
    let panel_html = panel.text().await.expect("read panel HTML");
    assert!(
        panel_html.starts_with("<!doctype html>"),
        "{panel_html:.120}"
    );
    assert!(panel_html.contains("<title>Agent Hub"), "{panel_html:.300}");
    assert!(panel_html.contains("href=\"/assets/tokens.css\""));
    assert!(panel_html.contains("href=\"/assets/panel.css\""));
    assert!(panel_html.contains("src=\"/assets/panel.js\""));
    assert!(
        !panel_html.contains("href=\"/assets/styles.css\""),
        "/panel must stay self-contained and no longer load dashboard styles.css"
    );
    assert!(
        !panel_html.contains("src=\"/assets/app.js\""),
        "/panel must stay self-contained and no longer load dashboard app.js"
    );
    assert!(
        !panel_html.contains("<script>"),
        "inline scripts are forbidden by script-src 'self'"
    );
    assert!(
        !panel_html.contains(" onload=") && !panel_html.contains(" onclick="),
        "inline event handlers are forbidden"
    );
    for required_label in ["概览", "待裁决", "在途工作包", "打开主窗口", "退出"] {
        assert!(
            panel_html.contains(required_label),
            "panel HTML should expose the visible label {required_label:?}"
        );
    }

    for (path, expected_type) in [
        ("/assets/tokens.css", "text/css; charset=utf-8"),
        ("/assets/panel.css", "text/css; charset=utf-8"),
        ("/assets/styles.css", "text/css; charset=utf-8"),
        ("/assets/panel.js", "text/javascript; charset=utf-8"),
        ("/assets/app.js", "text/javascript; charset=utf-8"),
    ] {
        let response = client
            .get(server.http.url(path))
            .send()
            .await
            .unwrap_or_else(|error| panic!("GET {path}: {error}"));
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            header_value(&response, "content-type"),
            expected_type,
            "{path}"
        );
        assert_eq!(
            header_value(&response, "x-content-type-options"),
            "nosniff",
            "{path}"
        );
        assert_eq!(
            header_value(&response, "content-security-policy"),
            csp,
            "{path}"
        );
        let body = response.text().await.expect("read panel asset");
        assert!(!body.is_empty(), "{path} must not be empty");
        assert!(
            !body.contains("http://") && !body.contains("https://"),
            "{path} must not carry remote URLs or CDN references"
        );
    }

    assert!(
        !panel_html.contains("http://") && !panel_html.contains("https://"),
        "panel HTML must not carry remote URLs or CDN references"
    );
}

// ---------------------------------------------------------------------------
// WP-UPG-03 · Track C：统一设计系统、首屏压缩、深链与前端 SSE 去风暴
// ---------------------------------------------------------------------------

const TOKENS_CSS: &str = include_str!("../web/assets/tokens.css");
const APP_CSS: &str = include_str!("../web/assets/app.css");
const PANEL_CSS: &str = include_str!("../web/assets/panel.css");
const STYLES_CSS: &str = include_str!("../web/assets/styles.css");
const APP_JS: &str = include_str!("../web/assets/app.js");
const PANEL_JS: &str = include_str!("../web/assets/panel.js");
const INDEX_HTML: &str = include_str!("../web/index.html");
const PANEL_HTML: &str = include_str!("../web/panel.html");
const GUIDE_HTML: &str = include_str!("../docs/agent-hub-使用指南.html");
const README_MD: &str = include_str!("../README.md");
const MACOS_DOC: &str = include_str!("../docs/MACOS-PACKAGING.md");
const INSTALLER_ISS: &str = include_str!("../scripts/agent-hub.iss");

fn declaration_value<'a>(css: &'a str, name: &str) -> &'a str {
    let needle = format!("{name}:");
    let start = css
        .find(&needle)
        .unwrap_or_else(|| panic!("missing CSS declaration {name}"))
        + needle.len();
    let end = css[start..]
        .find(';')
        .unwrap_or_else(|| panic!("unterminated CSS declaration {name}"));
    css[start..start + end].trim()
}

fn declaration_values<'a>(src: &'a str, prefix: &str) -> Vec<&'a str> {
    src.split(prefix)
        .skip(1)
        .map(|part| {
            let end = part.find(|ch| ch == ';' || ch == '}').unwrap_or(part.len());
            part[..end].trim()
        })
        .collect()
}

fn css_rule_containing<'a>(css: &'a str, selector: &str, needle: &str) -> &'a str {
    let mut from = 0;
    while let Some(offset) = css[from..].find(selector) {
        let start = from + offset;
        let rest = &css[start + selector.len()..];
        if let Some(end) = rest.find('}') {
            let block = &rest[..end];
            if block.contains(needle) {
                return block;
            }
        }
        from = start + selector.len();
    }
    panic!("missing CSS rule {selector} containing {needle:?}");
}

/// Windows 检出（`core.autocrlf=true`）下仓库文本是 CRLF；多行断言前统一成 LF，
/// 否则 `\n` 子串永远/永不命中，断言要么失败要么形同虚设。
fn lf_newlines(source: &str) -> String {
    source.replace("\r\n", "\n")
}

fn hex_channel(hex: &str, start: usize) -> f64 {
    let byte = u8::from_str_radix(&hex[start..start + 2], 16).expect("valid hex channel");
    let value = f64::from(byte) / 255.0;
    if value <= 0.03928 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn contrast_ratio(first: &str, second: &str) -> f64 {
    let first = first.trim().trim_start_matches('#');
    let second = second.trim().trim_start_matches('#');
    let luminance = |hex: &str| {
        0.2126 * hex_channel(hex, 0) + 0.7152 * hex_channel(hex, 2) + 0.0722 * hex_channel(hex, 4)
    };
    let (a, b) = (luminance(first), luminance(second));
    let (hi, lo) = if a > b { (a, b) } else { (b, a) };
    (hi + 0.05) / (lo + 0.05)
}

fn ids_in(html: &str) -> Vec<String> {
    let bytes = html.as_bytes();
    let mut ids = Vec::new();
    let mut from = 0;
    while let Some(offset) = html[from..].find("id=\"") {
        let at = from + offset;
        let boundary = at == 0
            || !(bytes[at - 1].is_ascii_alphanumeric()
                || bytes[at - 1] == b'-'
                || bytes[at - 1] == b'_');
        let value_start = at + "id=\"".len();
        let end = html[value_start..].find('"').expect("id attribute closes");
        if boundary {
            ids.push(html[value_start..value_start + end].to_owned());
        }
        from = value_start + end + 1;
    }
    ids
}

fn strip_templates(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    loop {
        let Some(start) = rest.find("<template") else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let Some(close) = rest[start..].find("</template>") else {
            break;
        };
        rest = &rest[start + close + "</template>".len()..];
    }
    out
}

fn assert_unique_ids(html: &str, label: &str) {
    let ids = ids_in(html);
    let unique: HashSet<&str> = ids.iter().map(String::as_str).collect();
    assert_eq!(
        unique.len(),
        ids.len(),
        "{label} has duplicate live ids: {ids:?}"
    );
}

#[test]
fn shared_tokens_are_the_only_brand_scale_and_semantic_source() {
    let light = TOKENS_CSS
        .split(":root[data-theme=\"dark\"]")
        .next()
        .expect("light token block");
    let dark = TOKENS_CSS
        .split(":root[data-theme=\"dark\"]")
        .nth(1)
        .expect("dark token block")
        .split("@media (prefers-color-scheme: dark)")
        .next()
        .expect("dark block before prefers-color-scheme fallback");
    let font_sans = declaration_value(light, "--font-sans");
    assert!(
        !font_sans.contains("Inter"),
        "font stack must not name a font the app never loads: {font_sans}"
    );
    assert!(
        font_sans.contains("PingFang SC") && font_sans.contains("Microsoft YaHei"),
        "font stack must keep the Chinese system sans-serif pair: {font_sans}"
    );
    assert!(
        !TOKENS_CSS.contains("折纸蜂巢"),
        "tokens.css should describe the product token system, not an unused origami narrative"
    );
    for (name, value) in [
        ("--bridge-idle-fg", "#556760"),
        ("--bridge-idle-soft", "#edf2ef"),
        ("--bridge-idle-line", "#d4dfda"),
    ] {
        assert!(
            light.contains(&format!("{name}: {value};")),
            "missing light bridge idle token {name}: {value}"
        );
    }
    assert!(TOKENS_CSS.contains("--bridge-idle-fg: #9cb3ad;"));
    assert!(
        contrast_ratio("#556760", "#edf2ef") >= 4.5,
        "idle bridge text must stay readable on its light neutral surface"
    );
    assert!(
        contrast_ratio("#9cb3ad", "#1c2c2c") >= 4.5,
        "idle bridge text must stay readable on its dark neutral surface"
    );
    for brand in [
        "--brand-green: #0b7a62;",
        "--brand-green-bright: #52d1b3;",
        "--brand-gold: #d99b1e;",
        "--brand-gold-bright: #f4b942;",
    ] {
        assert!(light.contains(brand), "missing brand token {brand}");
    }

    assert_eq!(declaration_value(light, "--fg-faint"), "#5f7069");
    for background in ["--bg", "--surface", "--surface-2", "--surface-3"] {
        let value = declaration_value(light, background);
        let ratio = contrast_ratio("#5f7069", value);
        assert!(
            ratio >= 4.78,
            "--fg-faint on {background} ({value}) = {ratio:.3}, expected >= 4.78"
        );
    }

    let font_scale = [
        ("--fs-11", "11px"),
        ("--fs-12", "12px"),
        ("--fs-13", "13px"),
        ("--fs-14", "14px"),
        ("--fs-16", "16px"),
        ("--fs-18", "18px"),
        ("--fs-22", "22px"),
        ("--fs-28", "28px"),
    ];
    for (name, value) in font_scale {
        assert!(
            light.contains(&format!("{name}: {value};")),
            "font scale missing {name}: {value}"
        );
    }
    assert_eq!(light.matches("--fs-").count(), 8, "exactly 8 font sizes");

    for (name, value) in [
        ("--radius-xs", "6px"),
        ("--radius-sm", "8px"),
        ("--radius-md", "12px"),
        ("--radius-lg", "16px"),
        ("--radius-pill", "999px"),
    ] {
        assert!(
            light.contains(&format!("{name}: {value};")),
            "radius scale missing {name}: {value}"
        );
    }
    assert_eq!(light.matches("--radius-").count(), 5, "exactly 5 radii");

    assert!(light.contains("--grid: 4px;"));
    for space in [
        "--space-1",
        "--space-2",
        "--space-3",
        "--space-4",
        "--space-5",
        "--space-6",
        "--space-7",
        "--space-8",
        "--space-10",
        "--space-12",
    ] {
        let value = declaration_value(light, space);
        let px: u32 = value
            .trim_end_matches("px")
            .parse()
            .unwrap_or_else(|_| panic!("{space} should be an integer pixel value, got {value}"));
        assert_eq!(px % 4, 0, "{space} must follow the 4px grid");
    }

    let statuses = [
        "draft",
        "blocked_by_dep",
        "ready_for_dev",
        "in_dev",
        "gate_checking",
        "in_review",
        "merging",
        "done",
        "blocked_on_human",
        "paused",
        "cancelled",
    ];
    assert_eq!(statuses.len(), 11);
    for status in statuses {
        assert!(
            TOKENS_CSS.contains(&format!(".status-pill--{status}")),
            "main status mapping missing {status}"
        );
        assert!(
            TOKENS_CSS.contains(&format!(".wp-status--{status}")),
            "panel status mapping missing {status}"
        );
        assert!(
            TOKENS_CSS.contains(&format!("--status-{status}-fg:")),
            "status palette missing {status}"
        );
        assert!(
            !APP_CSS.contains(&format!(".status-pill--{status}")),
            "app.css forks the {status} palette"
        );
        assert!(
            !PANEL_CSS.contains(&format!(".wp-status--{status}")),
            "panel.css forks the {status} palette"
        );
    }
    assert!(TOKENS_CSS.contains("--status-blocked_on_human-fg: #b43d32;"));
    assert!(TOKENS_CSS.contains("--status-paused-fg: #a1580a;"));

    for kind in [
        "rework_breaker",
        "blueprint_boundary",
        "merge_conflict",
        "execution_anomaly",
        "high_risk",
    ] {
        assert!(
            TOKENS_CSS.contains(&format!(".decision-card.kind-{kind}")),
            "redline mapping missing {kind}"
        );
        assert!(
            !APP_CSS.contains(&format!("kind-{kind}")),
            "app.css forks redline {kind}"
        );
        assert!(
            !PANEL_CSS.contains(&format!("kind-{kind}")),
            "panel.css forks redline {kind}"
        );
    }

    // 徽标枚举码与弱色文字不能靠 opacity 偷对比度；所有状态/红线前景色在各自浅底上 >= 4.5:1。
    for (theme, palette) in [("light", light), ("dark", dark)] {
        for status in statuses {
            let fg = declaration_value(palette, &format!("--status-{status}-fg"));
            let soft = declaration_value(palette, &format!("--status-{status}-soft"));
            let ratio = contrast_ratio(fg, soft);
            assert!(
                ratio >= 4.5,
                "{theme} --status-{status}-fg ({fg}) on --status-{status}-soft ({soft}) = {ratio:.3}, expected >= 4.5"
            );
        }
        for kind in ["rework", "blueprint", "merge", "anomaly", "risk"] {
            let fg = declaration_value(palette, &format!("--redline-{kind}-fg"));
            let soft = declaration_value(palette, &format!("--redline-{kind}-soft"));
            let ratio = contrast_ratio(fg, soft);
            assert!(
                ratio >= 4.5,
                "{theme} --redline-{kind}-fg ({fg}) on --redline-{kind}-soft ({soft}) = {ratio:.3}, expected >= 4.5"
            );
        }
    }

    assert!(PANEL_JS.contains("wpStatusClass"));
    assert!(!PANEL_JS.contains("STATUS_TONES"));
    assert!(
        !APP_CSS.contains("--fg-faint:"),
        "app.css must not redefine shared tokens"
    );
    assert!(!PANEL_CSS.contains("--panel-accent: #"));
    assert!(
        !GUIDE_HTML.contains("--bg: #"),
        "guide must not carry its own palette"
    );
    assert!(GUIDE_HTML.contains("href=\"../web/assets/tokens.css\""));
    assert!(TOKENS_CSS.contains(":root[data-theme=\"dark\"]"));
    assert!(TOKENS_CSS.contains("@media (prefers-color-scheme: dark)"));
    assert!(TOKENS_CSS.contains(":root:not([data-theme])"));
    assert!(APP_CSS.contains("var(--wp-status-fg"));
    assert!(PANEL_CSS.contains("var(--wp-status-fg"));
}

#[test]
fn app_surfaces_only_use_the_eight_step_type_scale_and_five_radii() {
    for (label, source) in [
        ("app.css", APP_CSS),
        ("styles.css", STYLES_CSS),
        ("panel.css", PANEL_CSS),
        ("guide", GUIDE_HTML),
    ] {
        for value in declaration_values(source, "font-size:") {
            assert!(
                value.starts_with("var(--fs-") || value == "inherit",
                "{label} still has a literal font-size: {value}"
            );
            if let Some(rest) = value.strip_prefix("var(--fs-") {
                let size = rest.trim_end_matches(')');
                assert!(
                    ["11", "12", "13", "14", "16", "18", "22", "28"].contains(&size),
                    "{label} uses a font size outside the 8-step scale: {value}"
                );
            }
        }
        for value in declaration_values(source, "font:") {
            assert!(
                !value.contains("px"),
                "{label} has a literal px size in a font shorthand: {value}"
            );
        }
        for value in declaration_values(source, "border-radius:") {
            for token in value.split_whitespace() {
                assert!(
                    token == "0" || token == "inherit" || token.starts_with("var(--radius-"),
                    "{label} has a border radius outside the 5-step scale: {value}"
                );
            }
        }
    }
    for part in GUIDE_HTML.split("font-size=\"").skip(1) {
        let raw = part.split('"').next().expect("svg font-size value");
        let size: f32 = raw
            .parse()
            .unwrap_or_else(|_| panic!("guide svg font-size is not numeric: {raw}"));
        assert!(
            size >= 11.0 && [11.0, 12.0, 13.0, 14.0, 16.0, 18.0, 22.0, 28.0].contains(&size),
            "guide svg font-size outside the shared scale: {size}"
        );
    }
}

#[test]
fn documents_have_unique_ids_and_panel_exposes_theme_attention_and_favicon() {
    let active_index = strip_templates(INDEX_HTML);
    assert_unique_ids(&active_index, "index.html live DOM");
    assert!(INDEX_HTML.contains("<template id=\"boot-mark-template\">"));
    assert_eq!(
        active_index.matches("id=\"ah-origami-bg\"").count(),
        1,
        "only the topbar brand mark keeps ah-origami-bg live; the boot clone gets a unique id"
    );
    assert!(active_index.contains("id=\"help-dialog\""));
    assert!(active_index.contains("id=\"empty-onboarding\""));
    assert!(active_index.contains("id=\"kpi-strip\""));
    assert!(active_index.contains("aria-controls=\"kpi-strip\""));
    assert!(active_index.contains("id=\"inbox-toggle\""));
    assert!(active_index.contains("aria-controls=\"inbox-list\""));
    assert!(INDEX_HTML.contains("rel=\"icon\" href=\"/assets/favicon.svg\""));
    assert!(
        INDEX_HTML
            .find("href=\"/assets/tokens.css\"")
            .expect("index tokens link")
            < INDEX_HTML
                .find("href=\"/assets/app.css\"")
                .expect("index app.css link"),
        "tokens.css must load before app.css"
    );

    assert_unique_ids(PANEL_HTML, "panel.html");
    assert!(PANEL_HTML.contains("rel=\"icon\" href=\"/assets/favicon.svg\""));
    assert!(PANEL_HTML.contains("href=\"/assets/tokens.css\""));
    assert!(PANEL_HTML.contains("id=\"theme-btn\""));
    assert!(PANEL_HTML.contains("需要关注"));
    assert!(!PANEL_HTML.contains("SSE 在线订阅"));
    assert!(
        PANEL_HTML
            .find("href=\"/assets/tokens.css\"")
            .expect("panel tokens link")
            < PANEL_HTML
                .find("href=\"/assets/panel.css\"")
                .expect("panel stylesheet link"),
        "tokens.css must load before panel.css"
    );

    assert_unique_ids(GUIDE_HTML, "usage guide");
}

#[test]
fn dashboard_compresses_first_screen_and_keeps_board_inside_viewport() {
    assert!(css_rule_containing(APP_CSS, ".topbar {", "height: 52px").contains("height: 52px;"));
    assert!(
        css_rule_containing(APP_CSS, ".status-panel {", "height: 44px").contains("height: 44px;")
    );
    assert!(
        css_rule_containing(APP_CSS, ".inbox-banner {", "height: 42px").contains("height: 42px;")
    );
    let board = css_rule_containing(APP_CSS, ".board {", "height: 100%;");
    assert!(board.contains("grid-template-columns: repeat(5, minmax(210px, 1fr));"));
    assert!(board.contains("min-width: 0;"));
    assert!(board.contains("min-height: 0;"));
    assert!(!board.contains("min-width: 1200px"));
    assert!(!APP_CSS.contains("min-width: 1200px"));
    let column = css_rule_containing(APP_CSS, ".board-column {", "max-height: 100%;");
    assert!(column.contains("min-height: 0;"));
    assert!(column.contains("overflow: hidden;"));
    let column_body = css_rule_containing(APP_CSS, ".column-body {", "overflow-y: auto;");
    assert!(column_body.contains("flex: 1;"));
    assert!(column_body.contains("min-height: 0;"));
    let board_scroll = css_rule_containing(APP_CSS, ".board-scroll {", "overflow-y: hidden;");
    assert!(board_scroll.contains("overflow-x: auto;"));
    assert!(board_scroll.contains("flex: 1;"));
    assert!(APP_CSS.contains(".board-column.is-collapsed"));
    assert!(APP_CSS.contains("writing-mode: vertical-rl;"));
    assert!(APP_CSS.contains(".pkg-card--done {"));
    assert!(APP_CSS.contains(".done-title {"));
    assert!(APP_CSS.contains(".column-done-footer {"));
    assert!(APP_JS.contains("state.inboxExpanded"));
    assert!(APP_JS.contains("kpiCollapsed"));
    assert!(APP_JS.contains("3 步启用 Agent Hub"));
    assert!(APP_JS.contains("ONBOARDING_PROMPT"));
    assert!(APP_JS.contains("onboardingHarnessLine"));
    assert!(APP_JS.contains("/api/harness/status"));
    assert!(APP_JS.contains("aria-expanded") || APP_JS.contains("setAttribute('aria-expanded'"));
    assert!(
        APP_JS.contains("if (!state.inboxExpanded) return;")
            || APP_JS.contains("if (!expanded) return;")
    );
    assert!(APP_JS.contains("if (!decisions.length)"));
}

#[test]
fn ai_slop_cleanup_flattens_decoration_typescale_responsive_and_help_contracts() {
    // 令牌：桥接中性灰不再借红色离线表达；徽标枚举码保持 opacity: 1 + 足够对比度。
    let light = TOKENS_CSS
        .split(":root[data-theme=\"dark\"]")
        .next()
        .expect("light token block");
    let font_sans = declaration_value(light, "--font-sans");
    assert!(!font_sans.contains("Inter"), "font stack: {font_sans}");
    assert!(font_sans.contains("PingFang SC") && font_sans.contains("Microsoft YaHei"));
    assert!(!TOKENS_CSS.contains("折纸蜂巢"));
    for needle in [
        "--bridge-idle-fg: #556760;",
        "--bridge-idle-soft: #edf2ef;",
        "--bridge-idle-line: #d4dfda;",
    ] {
        assert!(light.contains(needle), "missing light {needle}");
    }
    assert!(TOKENS_CSS.contains("--bridge-idle-fg: #9cb3ad;"));
    assert!(contrast_ratio("#556760", "#edf2ef") >= 4.5);
    assert!(contrast_ratio("#9cb3ad", "#1c2c2c") >= 4.5);
    assert!(APP_CSS.contains("var(--bridge-idle-fg)"));
    assert!(STYLES_CSS.contains(".bridge-end--idle"));
    assert!(STYLES_CSS.contains(".panel-bridge-end--idle"));
    assert!(
        css_rule_containing(STYLES_CSS, ".bridge-end--unknown,", "var(--bridge-idle-fg)")
            .contains("var(--bridge-idle-soft)")
    );
    assert!(
        css_rule_containing(APP_CSS, ".kind-badge .kind-code {", "opacity: 1;")
            .contains("opacity: 1;")
    );
    assert!(
        css_rule_containing(APP_CSS, ".tier-badge .kind-code {", "opacity: 1;")
            .contains("opacity: 1;")
    );
    assert!(!css_rule_containing(APP_CSS, ".recommended-tag {", "font-size:").contains("opacity"));
    assert!(!STYLES_CSS.contains("opacity: 0.85"));

    // 去装饰：正文径向渐变、毛玻璃、主按钮彩色光晕和第三层阴影全部退场。
    assert!(!APP_CSS.contains("radial-gradient"));
    assert!(!APP_CSS.contains("backdrop-filter"));
    assert!(!APP_CSS.contains("var(--shadow-md)"));
    assert!(!APP_CSS.contains(".stat-tile::after"));
    assert!(!STYLES_CSS.contains("linear-gradient"));
    let body_rule = css_rule_containing(APP_CSS, "body {", "background: var(--bg);");
    assert!(!body_rule.contains("background-image"));
    let topbar_rule = css_rule_containing(APP_CSS, ".topbar {", "height: 52px");
    assert!(!topbar_rule.contains("backdrop-filter"));
    let primary = css_rule_containing(APP_CSS, ".btn--primary {", "background: var(--accent);");
    assert!(!primary.contains("box-shadow"));

    // 两级层级：静态信息与看板列不再套卡片，裁决卡内部信息块保持无边框浅底退场。
    let stat_tile = css_rule_containing(APP_CSS, ".stat-tile,", "border: 0;");
    assert!(stat_tile.contains("background: transparent;"));
    assert!(css_rule_containing(
        APP_CSS,
        ".stat-tile--occupancy .meter {",
        "repeating-linear-gradient"
    )
    .contains("height: 6px;"));
    let board_column =
        css_rule_containing(APP_CSS, ".board-column {", "max-height: 100%;");
    assert!(board_column.contains("border: 0;"));
    assert!(board_column.contains("background: transparent;"));
    for selector in [".inbox.is-expanded .inbox-list {", ".decision-brief {", ".onboarding-step {"] {
        let rule = css_rule_containing(APP_CSS, selector, "border: 0;");
        assert!(rule.contains("background: transparent;"), "{selector}");
    }
    let decision_raw =
        css_rule_containing(APP_CSS, ".decision-raw {", "border-top: 1px solid var(--line);");
    assert!(decision_raw.contains("background: transparent;"));
    let onboarding_card = css_rule_containing(APP_CSS, ".onboarding-card {", "background: transparent;");
    assert!(onboarding_card.contains("border: 0;"));
    let human_empty_line =
        css_rule_containing(STYLES_CSS, ".inbox-human-empty {", "border: 0;");
    assert!(human_empty_line.contains("background: transparent;"));

    // 语义色条：保留裁决卡 ::before 3px 红线；普通选中态去掉左侧装饰竖条，改为柔和选中底色 + 边框高光。
    let redline_bar = css_rule_containing(APP_CSS, ".decision-card::before {", "width: 3px;");
    assert!(redline_bar.contains("background: var(--kind);"));
    assert!(redline_bar.contains("opacity: 1;"));
    for (selector, highlight) in [
        (".pkg-card.is-selected {", "border-color: var(--accent-line);"),
        (".session-card.is-active {", "border-color: var(--accent-line);"),
        (".list-row.is-selected {", "border-bottom-color: var(--accent-line);"),
        (".initiative-item.is-selected {", "border-color: var(--accent-line);"),
        (".sidebar-summary-btn.is-selected {", "border-color: var(--accent-line);"),
    ] {
        let rule = css_rule_containing(APP_CSS, selector, "background: var(--accent-soft);");
        assert!(
            rule.contains("background: var(--accent-soft);"),
            "{selector} must use a soft selected surface: {rule}"
        );
        assert!(
            rule.contains(highlight),
            "{selector} must keep a border highlight ({highlight}): {rule}"
        );
        assert!(
            !rule.contains("box-shadow: inset"),
            "{selector} must not draw a decorative left selected bar: {rule}"
        );
    }
    assert!(
        !APP_CSS.contains("inset 3px 0 0 var(--accent)")
            && !APP_CSS.contains("inset 2px 0 0 var(--accent)"),
        "non-decision selected states must not draw decorative left bars"
    );

    // 空 HUMAN 组只有存在待拍板卡片时才用红色。
    assert!(APP_CSS.contains("#inbox-human-group:has(.decision-card) .inbox-group-head"));
    assert!(APP_CSS.contains("#inbox-human-group:has(.decision-card) .inbox-group-count"));
    let human_neutral = css_rule_containing(
        APP_CSS,
        "#inbox-human-group .inbox-group-head {",
        "border-bottom: 1px solid var(--line);",
    );
    assert!(human_neutral.contains("background: transparent;"));
    assert!(human_neutral.contains("color: var(--muted);"));

    // 排版降噪：元信息 12px、关键中文标签 13px、h2/h3 拉大到 22/16。
    for (label, selector, needle) in [
        ("status pill", ".status-pill {", "font-size: var(--fs-12);"),
        ("field label", ".field-label {", "font-size: var(--fs-12);"),
        ("created time", ".done-time {", "var(--fs-12)"),
        ("token count", ".list-row-usage {", "font-size: var(--fs-12);"),
        ("key label", ".stat-label {", "font-size: var(--fs-13);"),
        ("inbox h2", ".inbox-banner-title {", "font-size: var(--fs-22);"),
        ("section h2", ".section-title {", "font-size: var(--fs-22);"),
        ("modal h2", ".modal-head h2 {", "font-size: var(--fs-22);"),
        ("help h3", ".help-section h3 {", "font-size: var(--fs-16);"),
        ("onboarding h3", ".onboarding-step-body h3 {", "font-size: var(--fs-16);"),
    ] {
        assert!(
            css_rule_containing(APP_CSS, selector, needle).contains(needle),
            "{label} typography contract drifted"
        );
    }
    assert!(!APP_CSS.contains("font-size: 15px"));
    assert!(!STYLES_CSS.contains("var(--fs-15)"));
    assert!(!STYLES_CSS.contains("font-size: 0.9em"));

    // 已完成列卡片标题两行截断，不再单行全裁掉。
    assert!(css_rule_containing(APP_CSS, ".pkg-card--done {", "grid-template-areas:")
        .contains("title title title"));
    assert!(
        css_rule_containing(STYLES_CSS, ".done-main {", "grid-area: title;")
            .contains("grid-area: title;")
    );
    assert!(
        css_rule_containing(STYLES_CSS, ".bridge-end--idle {", "var(--bridge-idle-fg)")
            .contains("var(--bridge-idle-soft)")
    );
    let done_title = css_rule_containing(APP_CSS, ".done-title {", "-webkit-line-clamp: 2;");
    assert!(done_title.contains("line-clamp: 2;"));
    assert!(done_title.contains("white-space: normal;"));
    assert!(done_title.contains("font-size: var(--fs-13);"));

    // 1024px：max-width 1180 中五列收为等分弹性列；390px 顶栏两行 + KPI 2×2。
    let media_1180 = APP_CSS
        .rsplit("@media (max-width: 1180px)")
        .next()
        .expect("1180 media block");
    assert!(media_1180.contains(".board:not(:has(.board-column.is-collapsed))"));
    assert!(media_1180.contains("grid-template-columns: repeat(5, minmax(0, 1fr)) !important;"));
    let media_760 = APP_CSS
        .rsplit("@media (max-width: 760px)")
        .next()
        .expect("760 media block");
    assert!(media_760.contains(".status-panel {"));
    assert!(media_760.contains("grid-template-columns: repeat(2, minmax(0, 1fr));"));
    assert!(media_760.contains("grid-column: auto;"));
    let media_560 = APP_CSS
        .rsplit("@media (max-width: 560px)")
        .next()
        .expect("560 media block");
    assert!(media_560.contains(".topbar-actions {"));
    assert!(media_560.contains("display: contents;"));
    assert!(media_560.contains(".topbar::after"));
    assert!(media_560.contains("#sidebar-toggle-btn {"));
    assert!(media_560.contains("order: 0;"));
    assert!(media_560.contains("#kpi-toggle > span"));
    let coarse = APP_CSS
        .rsplit("@media (pointer: coarse)")
        .next()
        .expect("coarse pointer block");
    assert!(coarse.contains(".topbar-sidebar-toggle"));
    assert!(coarse.contains(".column-collapse-btn"));
    assert!(coarse.contains("min-width: 44px;"));
    assert!(coarse.contains("min-height: 44px;"));

    // 帮助弹窗：五组术语、按看板五列分组的单一 11 状态图例（不再重复列两遍）、/guide 新窗口入口。
    let help = INDEX_HTML
        .split("<dialog id=\"help-dialog\"")
        .nth(1)
        .expect("help dialog")
        .split("</dialog>")
        .next()
        .expect("help dialog close");
    for (id, label) in [
        ("help-term-progress", "进度"),
        ("help-term-decisions", "裁决"),
        ("help-term-token", "Token"),
        ("help-term-execution", "执行端"),
        ("help-term-merge", "合入"),
    ] {
        assert!(
            help.contains(&format!("<h4 id=\"{id}\">{label}</h4>")),
            "help dialog missing term group {label}"
        );
    }
    assert_eq!(help.matches("class=\"help-term-group\"").count(), 5);
    for term in ["WBS", "推进轮", "门禁", "接力单", "worktree"] {
        assert!(help.contains(term), "help dialog missing term {term}");
    }
    assert_eq!(
        help.matches("class=\"status-pill status-pill--").count(),
        11,
        "help dialog must list the 11 status pills exactly once"
    );
    assert!(
        !help.contains("help-status-families") && !help.contains("help-status-family"),
        "the duplicate 11-state / color-family legend must be merged into one grouped legend"
    );
    let legend = help
        .split("class=\"help-status-legend\"")
        .nth(1)
        .expect("grouped status legend")
        .split("</section>")
        .next()
        .expect("grouped status legend end");
    assert_eq!(
        legend.matches("class=\"help-status-column\"").count(),
        5,
        "status legend must group states by the five board columns"
    );
    for title in ["待开发", "开发中", "待审阅", "待裁决", "已合入集成分支"] {
        assert!(
            legend.contains(&format!("<span class=\"help-status-column-title\">{title}</span>")),
            "status legend missing board column group {title}"
        );
    }
    let pill_counts: Vec<usize> = legend
        .split("class=\"help-status-column-pills\"")
        .skip(1)
        .map(|part| {
            part.split("</div>")
                .next()
                .unwrap_or("")
                .matches("class=\"status-pill status-pill--")
                .count()
        })
        .collect();
    assert_eq!(
        pill_counts,
        vec![3, 2, 2, 2, 2],
        "status legend must distribute the 11 statuses across the five board columns"
    );
    for state in [
        "草稿",
        "等待依赖",
        "待开发",
        "开发中",
        "门禁检查中",
        "待审阅",
        "合入中",
        "已合入集成分支",
        "待裁决",
        "已暂停",
        "已取消",
    ] {
        assert!(
            legend.contains(state),
            "status legend missing {state}"
        );
    }
    assert!(help.contains("href=\"/guide\""));
    assert!(help.contains("target=\"_blank\""));
    assert!(help.contains("rel=\"noopener\""));
    assert!(help.contains("完整使用指南"));
    assert!(APP_CSS.contains(".help-term-groups {"));
    assert!(APP_CSS.contains(".help-status-legend {"));
    assert!(APP_CSS.contains(".help-status-column {"));
    assert!(APP_CSS.contains(".help-status-column-title {"));
    assert!(APP_CSS.contains(".help-status-column-pills {"));
    assert!(!APP_CSS.contains(".help-status-families"));
    assert!(APP_CSS.contains(".help-foot {"));
}

#[test]
fn frontend_scripts_implement_recommendation_tabs_shortcuts_deeplinks_and_sse_patch() {
    assert!(APP_JS.contains("recommended_action"));
    assert!(!APP_JS.contains(
        "action === 'RESET_RETRIES_AND_CONTINUE' ? ' <span class=\"recommended-tag\">推荐</span>'"
    ));
    for needle in [
        "recommendedAction === action",
        "data-recommended=\"true\"",
        "DRAWER_TABS",
        "'时间轴'",
        "'会话链'",
        "'接力单'",
        "drawer-tab",
        "event.key === '?'",
        "moveActiveDecision",
        "focusRecommendedAction",
        "event.key === 'Escape'",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing UX contract: {needle}"
        );
    }

    for (label, source) in [("app.js", APP_JS), ("panel.js", PANEL_JS)] {
        for needle in [
            "ratio >= 0.75",
            "ratio >= 0.95",
            "ratio >= 1",
            "pendingSseFull",
            "pendingSseEvents",
            "id > sse.cursor + 1",
            "}, 250);",
        ] {
            assert!(
                source.contains(needle),
                "{label} missing SSE / token-level contract: {needle}"
            );
        }
    }

    assert!(APP_JS.contains("patchKeyedChildren"));
    assert!(APP_JS.contains("'data-package-id'") && APP_JS.contains("'data-decision-id'"));
    assert!(
        !APP_JS.contains("}, 120);"),
        "old 120ms refresh debounce must be gone"
    );

    let load_initial = APP_JS
        .split("async function loadInitial()")
        .nth(1)
        .expect("app.js loadInitial");
    let startup_body: String = load_initial.chars().take(500).collect();
    assert!(
        !startup_body.contains("api('/api/status')"),
        "startup must not fetch /api/status before refreshAll"
    );
    assert!(startup_body.contains("refreshAll({ bootstrap: true })"));
    assert_eq!(
        APP_JS.matches("api('/api/status')").count(),
        2,
        "only refreshAll and the incremental patch fetch /api/status"
    );
    assert!(APP_JS.contains("URLSearchParams"));
    assert!(APP_JS.contains("params.get('wp')"));
    assert!(APP_JS.contains("params.get('decision')"));
    assert!(APP_JS.contains("params.get('view') === 'harness'"));
    assert!(APP_JS.contains("DEEPLINK_STORAGE_KEY") && PANEL_JS.contains("DEEPLINK_STORAGE_KEY"));
    assert!(APP_JS.contains("BroadcastChannel") && PANEL_JS.contains("BroadcastChannel"));
    assert!(APP_JS.contains("THEME_KEY = 'agent-hub-theme'"));
    assert!(PANEL_JS.contains("THEME_KEY = 'agent-hub-theme'"));

    assert!(PANEL_JS.contains("if (state.activeTab === 'overview')"));
    assert!(PANEL_JS.contains("else if (state.activeTab === 'decisions')"));
    assert!(PANEL_JS.contains("else if (state.activeTab === 'running')"));
    assert!(PANEL_JS.contains("if (state.activeTab === 'running') {"));
    assert!(PANEL_JS.contains("/?decision="));
    assert!(PANEL_JS.contains("/?wp="));
    assert!(PANEL_JS.contains("&tab=sessions"));
    assert!(PANEL_JS.contains("/?view=harness"));
}

#[test]
fn usage_guide_shares_brand_tokens_and_retires_legacy_seat_jargon() {
    assert!(GUIDE_HTML.contains("../web/assets/tokens.css"));
    assert!(GUIDE_HTML.contains("ah-guide-origami-bg"));
    assert!(GUIDE_HTML.contains("brand-logo"));
    assert!(GUIDE_HTML.contains("审阅席") && GUIDE_HTML.contains("交付席"));
    for (label, source) in [
        ("guide", GUIDE_HTML),
        ("app.js", APP_JS),
        ("panel.js", PANEL_JS),
        ("index.html", INDEX_HTML),
        ("panel.html", PANEL_HTML),
    ] {
        let lower = source.to_ascii_lowercase();
        assert!(!lower.contains("master"), "{label} still says Master");
        assert!(!lower.contains("slave"), "{label} still says Slave");
    }
    for legacy in ["#0969da", "#4cc2ff", "#3fb950", "#d29922", "ah-guide-theme"] {
        assert!(
            !GUIDE_HTML.contains(legacy),
            "guide still carries legacy {legacy}"
        );
    }
    assert!(GUIDE_HTML.contains("agent-hub-theme"));
}

#[test]
fn dashboard_and_panel_report_client_kind_and_render_bridge_badge() {
    for (label, html, expected_initial) in [
        ("index.html", INDEX_HTML, "DSH / Pi / Codex / Claude 桥接未知"),
        // 悬浮窗保留旧 #bridge-badge 作为兼容兜底（由 styles.css 隐藏），四端徽标由 #panel-bridge-cluster 承载。
        ("panel.html", PANEL_HTML, "DSH 桥接未知"),
    ] {
        assert!(
            html.contains("id=\"bridge-badge\""),
            "{label} must expose a dedicated bridge badge element"
        );
        assert!(
            html.contains("id=\"bridge-badge-label\""),
            "{label} must expose a visible bridge badge label"
        );
        assert!(
            html.contains(expected_initial),
            "{label} must start at the unknown bridge state"
        );
    }

    assert!(
        APP_JS.contains("/api/events?client=dashboard"),
        "app.js must report client=dashboard on its SSE connection"
    );
    for needle in [
        "sse_subscribers_by_client",
        "Object.prototype.hasOwnProperty.call(byClient, client)",
        "return count > 0 ? 'online' : 'offline';",
        "'dsh_bridge'",
        "'pi_bridge'",
        "'codex_bridge'",
        "'claude_bridge'",
        "function bridgeClientKind(summary, client)",
        "function bridgeClientCount(summary, client)",
        "function bridgeBadgeDetail(summary)",
        "DSH ${label(dsh)} · Pi ${label(pi)} · Codex ${label(codex)} · Claude ${label(claude)}",
        "badge.dataset.dshBridge = detail.dsh;",
        "badge.dataset.piBridge = detail.pi;",
        "badge.dataset.codexBridge = detail.codex;",
        "badge.dataset.claudeBridge = detail.claude;",
        "renderBridgeBadge",
        "bridgeBadgeKind",
        "state.deliverySeats",
        "selected.has(end.seat) || end.kind === 'online'",
        "bridge-badge-items",
        "data-bridge-end",
        "renderPanelBridgeBadge",
        "startPanelBridgeBadge",
        "panel-bridge-cluster",
        "setInterval(refresh, 5000)",
        "harnessApi('/api/status')",
        "harnessApi('/api/harness/seats')",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing four-end bridge badge contract: {needle}"
        );
    }

    assert!(
        PANEL_JS.contains("/api/events?client=panel"),
        "panel.js must report client=panel on its SSE connection"
    );
    for needle in [
        "sse_subscribers_by_client",
        "Object.prototype.hasOwnProperty.call(byClient, client)",
        "return count > 0 ? 'online' : 'offline';",
        "'dsh_bridge'",
        "'pi_bridge'",
        "function bridgeClientKind(summary, client)",
        "function bridgeBadgeDetail(summary)",
        "DSH ${label(dsh)} · Pi ${label(pi)}",
        "renderBridgeBadge",
        "bridgeBadgeKind",
    ] {
        assert!(
            PANEL_JS.contains(needle),
            "panel.js missing legacy bridge badge contract: {needle}"
        );
    }

    for (label, css) in [("app.css", APP_CSS), ("panel.css", PANEL_CSS)] {
        for rule in [
            ".bridge-badge",
            ".bridge-badge--online",
            ".bridge-badge--offline",
        ] {
            assert!(
                css.contains(rule),
                "{label} missing bridge badge style {rule}"
            );
        }
    }
    for rule in [
        ".bridge-badge.has-chips",
        ".bridge-end--online",
        ".bridge-end--offline",
        ".bridge-end--unknown",
        ".panel-bridge-cluster",
        ".panel-bridge-end--online",
        ".panel-bridge-end--offline",
        ".bridge-strip--quad #bridge-badge",
    ] {
        assert!(
            STYLES_CSS.contains(rule),
            "styles.css missing four-end bridge badge style {rule}"
        );
    }
    // 悬浮窗独立自包含：只加载 tokens.css + panel.css + panel.js，四端分端计数由 panel.js 自己渲染。
    for needle in [
        "id=\"panel-bridge-cluster\"",
        "data-panel-bridge=\"dsh_bridge\"",
        "data-panel-bridge=\"pi_bridge\"",
        "data-panel-bridge=\"codex_bridge\"",
        "data-panel-bridge=\"claude_bridge\"",
        "href=\"/assets/panel.css\"",
        "src=\"/assets/panel.js\"",
    ] {
        assert!(
            PANEL_HTML.contains(needle),
            "panel.html missing four-end bridge markup: {needle}"
        );
    }
    for forbidden in ["href=\"/assets/styles.css\"", "src=\"/assets/app.js\""] {
        assert!(
            !PANEL_HTML.contains(forbidden),
            "/panel must not load dashboard asset {forbidden}"
        );
    }
}

// ---------------------------------------------------------------------------
// WP-UX-02 · 实时桥接徽标、默认「进行中」筛选与单行可搜索需求单切换栏
// ---------------------------------------------------------------------------

#[test]
fn dashboard_and_panel_apply_subscribers_changed_in_place_and_refresh_on_focus() {
    for (label, source) in [("app.js", APP_JS), ("panel.js", PANEL_JS)] {
        for needle in [
            "addEventListener('subscribers_changed'",
            "function applySubscribersSnapshot(raw)",
            "state.status.sse_subscribers_by_client = byClient;",
            "renderBridgeBadge();",
            "function autoRefreshOnReturn()",
            "window.addEventListener('focus', autoRefreshOnReturn);",
            "FOCUS_REFRESH_MIN_INTERVAL = 10000;",
            "if (now - lastAutoRefreshAt < FOCUS_REFRESH_MIN_INTERVAL) return;",
        ] {
            assert!(
                source.contains(needle),
                "{label} missing realtime bridge / focus contract: {needle}"
            );
        }
        // 监听器只原地合入快照：事件处理路径不得再发 HTTP 或触发全量刷新。
        let listener = source
            .split("addEventListener('subscribers_changed'")
            .nth(1)
            .unwrap_or_else(|| panic!("{label} subscribers_changed listener"));
        let handler_body: String = listener.chars().take(220).collect();
        assert!(
            handler_body.contains("applySubscribersSnapshot("),
            "{label} listener must hand the payload to applySubscribersSnapshot"
        );
        for forbidden in ["api(", "refreshAll("] {
            assert!(
                !handler_body.contains(forbidden),
                "{label} subscribers_changed handler must not call {forbidden}"
            );
        }
    }
    // 悬浮窗的 SSE 提示读 sse_subscribers，快照合入后要一并刷新。
    assert!(PANEL_JS.contains("renderSseTooltip();"));
}

#[test]
fn dashboard_defaults_to_active_scope_with_sidebar_search_and_view_switcher() {
    // 默认筛选「进行中」= ACTIVE + PAUSED；「已结束」= COMPLETED + CANCELLED。
    for needle in [
        "initiativeScope: 'active'",
        "const ACTIVE_INITIATIVE_STATUSES = new Set(['ACTIVE', 'PAUSED']);",
        "const CLOSED_INITIATIVE_STATUSES = new Set(['COMPLETED', 'CANCELLED']);",
        "{ key: 'active', label: '进行中' }",
        "{ key: 'closed', label: '已结束' }",
        "{ key: 'all', label: '全部' }",
        "function inScopeInitiatives()",
        "function visiblePackages()",
        "function reconcileInitiativeSelection()",
        "function setInitiativeScope(scope)",
        "function revealInitiative(initiative, select)",
        "function scopeEmptyState()",
        "function renderScopeEmpty()",
        "params.get('initiative')",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing scope contract: {needle}"
        );
    }

    // 常驻侧边栏资产：新建、即时搜索、状态分段、分组汇总与需求单列表。
    for needle in [
        "id=\"initiative-sidebar\"",
        "id=\"initiative-search\"",
        "id=\"initiative-scope-seg\"",
        "id=\"sidebar-group-summary\"",
        "id=\"initiative-list\"",
        "id=\"sidebar-toggle-btn\"",
        "id=\"sidebar-scrim\"",
        "id=\"new-initiative-btn\"",
        "id=\"initiative-toolbar\"",
        "id=\"scope-empty\"",
        "aria-label=\"需求单侧边栏\"",
        "aria-label=\"搜索需求单（编号 / 标题 / 仓库路径）\"",
        "data-action=\"set-initiative-scope\" data-scope=\"closed\"",
        "data-action=\"toggle-initiative-sidebar\"",
    ] {
        assert!(
            INDEX_HTML.contains(needle),
            "index.html missing sidebar asset: {needle}"
        );
    }

    // WP-V07-04：侧边栏开关固定在顶栏最左侧（PanelLeft 图标），
    // 原侧边栏内收起按钮与 WBS 标题行展开按钮均已移除；速查弹窗补充 Ctrl+B。
    let topbar = INDEX_HTML
        .split("<header class=\"topbar\">")
        .nth(1)
        .expect("index.html topbar header")
        .split("</header>")
        .next()
        .expect("topbar closes");
    let toggle_at = topbar
        .find("id=\"sidebar-toggle-btn\"")
        .expect("sidebar toggle must live inside .topbar");
    let brand_at = topbar
        .find("<div class=\"brand\">")
        .expect("topbar brand after sidebar toggle");
    assert!(
        toggle_at < brand_at,
        "sidebar toggle must be the leftmost control in .topbar (before brand)"
    );
    assert!(topbar.contains("data-action=\"toggle-initiative-sidebar\""));
    assert!(topbar.contains("data-icon=\"panel-left\""));
    assert!(topbar.contains("<path d=\"M9 3v18\"/>"));
    assert!(!INDEX_HTML.contains("id=\"sidebar-collapse-btn\""));
    assert!(!INDEX_HTML.contains("id=\"sidebar-reopen-btn\""));
    assert!(INDEX_HTML.contains("<kbd>Ctrl+B</kbd>"));
    assert!(INDEX_HTML.contains("收起或展开需求单侧边栏（输入框内不触发）"));

    // 右侧工作区：看板 / 列表切换、自动提示、列表容器与视口内看板容器。
    for needle in [
        "id=\"view-switch\"",
        "id=\"view-auto-hint\"",
        "id=\"list-view\"",
        "id=\"board-scroll\"",
        "data-action=\"set-workspace-view\" data-view=\"board\"",
        "data-action=\"set-workspace-view\" data-view=\"list\"",
    ] {
        assert!(
            INDEX_HTML.contains(needle),
            "index.html missing workspace view asset: {needle}"
        );
    }

    for needle in [
        "initiativeSearch: ''",
        "sidebarCollapsed: false",
        "viewMode: 'board'",
        "function renderInitiativeList(",
        "function renderSidebarGroupSummary(",
        "function toggleInitiativeSidebar(",
        "const toggle = $('#sidebar-toggle-btn');",
        "const summaryLabel = state.initiativeScope === 'all' ? '全部需求' : `全部${label}`;",
        "String(event.key || '').toLowerCase() === 'b'",
        "isEditingTarget(current)",
        "toggleInitiativeSidebar();",
        "function closeSidebarDrawer(",
        "function setWorkspaceView(",
        "function autoViewRule(",
        "function applyAutoViewForStatus(",
        "function renderListView(",
        "function renderListRow(",
        "function toggleListGroup(",
        "function toggleCompletedPreview(",
        "function toggleColumn(",
        "COMPLETED_PREVIEW_LIMIT = 5",
        "state.completedExpanded",
        "state.collapsedColumns",
        "展开其余",
        "切到列表查看全部",
        "已结束需求单自动切到列表视图，可随时手动切换",
        "进行中需求单自动切回看板视图，可随时手动切换",
        "data-action=\"set-initiative-scope\"",
        "data-action=\"filter-initiative\" data-initiative-id=\"all\"",
        "data-action=\"toggle-list-group\"",
        "data-action=\"toggle-column\"",
        "data-action=\"set-workspace-view\"",
        "initiative.code, initiative.title, initiative.repo_path",
        "initiativeMatchesQuery",
        "initiative-item-meter",
        "initiative-item-title",
        "initiative-item-progress",
        "initiative-item-code",
        "sidebar-summary-btn",
        "list-group-head",
        "list-group-branch",
        "list-group-updated",
        "list-row-stats",
        "list-row-updated",
        "event.key === 'Escape'",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing sidebar / dual-view contract: {needle}"
        );
    }
    assert!(!APP_JS.contains("sidebar-collapse-btn"));
    assert!(!APP_JS.contains("sidebar-reopen-btn"));
    assert!(
        !APP_JS.contains("全部${esc(label)}"),
        "renderSidebarGroupSummary must not render 全部全部 for the all scope"
    );

    for (label, source) in [
        ("index.html", INDEX_HTML),
        ("app.js", APP_JS),
        ("app.css", APP_CSS),
    ] {
        for legacy in [
            "initiative-tabs",
            "initiative-chip",
            "initiative-summary",
            "initiative-combo",
            "initiative-bar",
            "initiative-option",
        ] {
            assert!(
                !source.contains(legacy),
                "{label} still carries the legacy {legacy} switcher"
            );
        }
    }

    // 桌面 260px 独立滚动侧边栏 + 窄屏抽屉遮罩 + 两行需求单项。
    let sidebar = css_rule_containing(APP_CSS, ".initiative-sidebar {", "width: 260px;");
    assert!(sidebar.contains("flex: 0 0 260px;"));
    assert!(sidebar.contains("min-height: 0;"));
    let list = css_rule_containing(APP_CSS, ".initiative-list {", "overflow-y: auto;");
    assert!(list.contains("flex: 1;"));
    assert!(list.contains("min-height: 0;"));
    let item = css_rule_containing(APP_CSS, ".initiative-item {", "flex-direction: column;");
    assert!(item.contains("overflow: hidden;"));
    let meter = css_rule_containing(APP_CSS, ".initiative-item-meter {", "height: 2px;");
    assert!(meter.contains("border-radius: var(--radius-pill);"));
    assert!(APP_CSS.contains(".sidebar-scrim {"));
    assert!(APP_CSS.contains("@media (max-width: 959px)"));
    assert!(APP_CSS.contains(".app-shell.is-sidebar-mobile-open .initiative-sidebar"));
    assert!(APP_CSS.contains("transform: translateX(-102%);"));
    assert!(APP_CSS.contains(".topbar-sidebar-toggle {"));
    assert!(APP_CSS.contains(".topbar-sidebar-toggle[aria-expanded=\"false\"]"));
    assert!(APP_CSS.contains(".topbar .brand {"));
    assert!(!APP_CSS.contains(".sidebar-reopen"));

    // 双视图与列表分组样式。
    assert!(APP_CSS.contains(".view-auto-hint {"));
    assert!(APP_CSS.contains(".board-head-actions {"));
    assert!(APP_CSS.contains(".list-group-head {"));
    assert!(APP_CSS.contains(".list-row {"));
    assert!(APP_CSS.contains(".list-group-meter {"));
    assert!(APP_CSS.contains(".list-row-stats {"));
    assert!(APP_CSS.contains(".done-time {"));
    let done_card = APP_JS
        .split("function renderDoneCard(pkg)")
        .nth(1)
        .expect("app.js renderDoneCard")
        .split("function isListGroupExpanded(")
        .next()
        .expect("renderDoneCard body");
    assert!(done_card.contains("done-mark"));
    assert!(done_card.contains("done-title"));
    assert!(done_card.contains("done-time"));
    assert!(!done_card.contains("pkg-stats"));
    assert!(!done_card.contains("pkg-deps"));
    assert!(APP_JS.contains("items.slice(0, COMPLETED_PREVIEW_LIMIT)"));
    assert!(APP_JS.contains("sidebar.inert = !open;"));
    assert!(
        css_rule_containing(APP_CSS, ".scope-empty {", "border: 1px dashed")
            .contains("border: 1px dashed")
    );

    // 红线不变：待裁决收件箱仍拉取全局全部 OPEN 裁决单；/api/status 仍只有原来的两处调用。
    assert!(APP_JS.contains("api('/api/decisions?status=OPEN')"));
    assert_eq!(
        APP_JS.matches("api('/api/status')").count(),
        2,
        "focus fallback must reuse refreshAll instead of adding a status call site"
    );
}

// ---------------------------------------------------------------------------
// WP-UI-03 · 装配弹窗对接 DSH 一键安装状态 + 文档与 v0.3.0 版本收口
// ---------------------------------------------------------------------------

#[test]
fn harness_dialog_consumes_dsh_plugin_status_and_renders_install_plan() {
    // DSH Desktop / Pi Agent 行与详情消费探测字段、扩展状态与实时桥接在线状态。
    let harness_source = APP_JS
        .split("function harnessDshDetailHtml(")
        .nth(1)
        .expect("app.js harnessDshDetailHtml")
        .split("function harnessChangeElement(")
        .next()
        .expect("harness row + detail body");
    for needle in [
        "plugin_installed",
        "plugin_enabled",
        "is_dev_link",
        "dsh_cli_path",
        "plugin_spec",
        "插件已安装",
        "插件未安装",
        "插件未启用",
        "开发态已保护",
        "官方 CLI 探测路径",
        "当前插件来源",
        "data-harness-dsh-cli",
        "data-harness-plugin-spec",
        "harnessBridgeBadgeHtml(",
        "harnessBridgeBadgeHtml('pi_bridge')",
        "data-harness-pi-dir",
        "data-harness-pi-extension-dir",
        "data-harness-pi-worker-cmd",
        "data-harness-pi-extension-cmd",
    ] {
        assert!(
            harness_source.contains(needle),
            "harness rows/details missing harness status contract: {needle}"
        );
    }

    // 「桥接在线」徽标由实时 SSE 快照驱动：applySubscribersSnapshot → renderBridgeBadge → updateHarnessBridgeBadge。
    let badge_helper = APP_JS
        .split("function harnessBridgeBadgeHtml(client = 'dsh_bridge')")
        .nth(1)
        .expect("app.js harnessBridgeBadgeHtml")
        .split("function updateHarnessBridgeBadge()")
        .next()
        .expect("harnessBridgeBadgeHtml body");
    for needle in ["桥接在线", "桥接离线", "桥接未知", "data-harness-bridge-badge"] {
        assert!(
            badge_helper.contains(needle),
            "harnessBridgeBadgeHtml missing live bridge badge contract: {needle}"
        );
    }
    let render_bridge = APP_JS
        .split("function renderBridgeBadge()")
        .nth(1)
        .expect("app.js renderBridgeBadge")
        .split("/* 需求单范围")
        .next()
        .expect("renderBridgeBadge body");
    assert!(
        render_bridge.contains("updateHarnessBridgeBadge();"),
        "renderBridgeBadge must refresh the open harness dialog badge in place"
    );
    let apply_snapshot = APP_JS
        .split("function applySubscribersSnapshot(raw)")
        .nth(1)
        .expect("app.js applySubscribersSnapshot")
        .split("function scheduleReconnect()")
        .next()
        .expect("applySubscribersSnapshot body");
    assert!(
        apply_snapshot.contains("renderBridgeBadge();"),
        "subscribers_changed snapshot must refresh the harness bridge badge without HTTP"
    );
    assert!(
        APP_JS.contains("function harnessBridgeKind()")
            && APP_JS.contains("function updateHarnessBridgeBadge()"),
        "app.js must derive the harness bridge badge from live state.status"
    );

    // 预览与装配结果：插件自动安装动作、重启提示与降级提示。
    let preview = APP_JS
        .split("function appendHarnessPlanBody(")
        .nth(1)
        .expect("app.js appendHarnessPlanBody")
        .split("function renderHarnessLoading()")
        .next()
        .expect("harness preview + plan body");
    for needle in [
        "插件自动安装动作",
        "安装步骤与提示",
        "卸载步骤与提示",
        "装配结果：",
        "harness-plugin-plan",
        "harnessPluginStatusText(",
    ] {
        assert!(
            preview.contains(needle),
            "harnessPreviewElement missing plugin install plan contract: {needle}"
        );
    }
    for needle in [
        "function harnessPluginPlan(",
        "function harnessPluginPlanSummary(",
        "function harnessPluginStatusText(",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing DSH plugin plan helper: {needle}"
        );
    }
    for needle in [
        "开发态已保护",
        "不执行覆盖安装",
        "重启 DSH Desktop",
        "降级为手动安装",
        "已通过 DSH 官方桌面 CLI 安装 dsh-hub-bridge 插件",
        "插件已安装但尚未启用",
        "插件尚未安装",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing DSH install / restart / degrade hint: {needle}"
        );
    }
    assert!(
        APP_JS.contains("toast('装配完成，请查看下方插件安装提示', 'warn')"),
        "degraded or dev-protected DSH apply must surface a warning toast"
    );
    assert!(
        APP_JS.contains("开发态链接会保留"),
        "DSH uninstall confirmation must explain dev-link protection"
    );

    for rule in [
        ".harness-dsh-missing",
        ".harness-dsh-note",
        ".harness-dsh-note--warn",
        ".harness-plugin-plan",
        ".harness-plugin-plan--warn",
        ".harness-plugin-plan-title",
        ".harness-plugin-plan-summary",
        ".harness-plugin-status",
        ".toast--warn",
    ] {
        assert!(
            APP_CSS.contains(rule),
            "app.css missing harness plugin status style: {rule}"
        );
    }
}

#[test]
fn docs_and_installer_reflect_v040_two_tier_usage_and_one_click_plugin() {
    for (label, source) in [("README.md", README_MD), ("usage guide", GUIDE_HTML)] {
        for needle in [
            "需求单侧边栏",
            "看板 / 列表双视图",
            "列表视图",
            "DSH 官方桌面 CLI",
            "dsh.cmd",
            "插件已安装",
            "桥接在线",
            "开发态已保护",
            "重启 DSH Desktop",
            "降级",
            "0.4.0",
            "两级裁决",
            "双席 Token 账本",
            "17 个",
            "12 个",
            "BLOCKED_ON_ARCHITECT",
            "hub_handle_technical_decision",
            "/api/config",
            "sync-architect",
        ] {
            assert!(
                source.contains(needle),
                "{label} missing v0.4.0 / two-tier / usage / DSH plugin doc: {needle}"
            );
        }
        assert!(
            !source.contains("0.2.0"),
            "{label} still advertises the old 0.2.0 installer version"
        );
        assert!(
            !source.contains("绝不触碰 DSH profile"),
            "{label} still claims the DSH profile is never touched; the official CLI now installs the plugin"
        );
    }
    for needle in [
        "0.4.0 新特性",
        "0.3 新特性",
        "两级裁决",
        "待主人拍板",
        "审阅席处置中",
        "人话视图",
        "双席 Token 账本",
        "看板视图",
        "已完成",
        "开发态已保护",
        "插件自动安装动作",
    ] {
        assert!(
            GUIDE_HTML.contains(needle),
            "usage guide missing v0.4.0 / v0.3 workspace / plugin flow: {needle}"
        );
    }
    assert!(
        README_MD.contains("v0.4.0 新特性"),
        "README must describe the v0.4.0 two-tier decisions, unified thresholds and usage ledger"
    );
    assert!(
        README_MD.contains("0.3 看板体验"),
        "README must describe the 0.3 sidebar + dual-view workspace"
    );
    assert!(
        INSTALLER_ISS.contains("#define MyAppVersion \"0.7.1\""),
        "scripts/agent-hub.iss must bump MyAppVersion to 0.7.1"
    );
    assert!(
        !INSTALLER_ISS.contains("\"0.6.0\""),
        "scripts/agent-hub.iss still carries the old 0.6.0 version"
    );
    assert!(
        !INSTALLER_ISS.contains("\"0.5.0\""),
        "scripts/agent-hub.iss still carries the old 0.5.0 version"
    );
    assert!(
        !INSTALLER_ISS.contains("\"0.3.0\""),
        "scripts/agent-hub.iss still carries the old 0.3.0 version"
    );
}

// ---------------------------------------------------------------------------
// WP-V04-02 · 两级收件箱人话视图、托盘降噪与累计 Token 账本面板
// ---------------------------------------------------------------------------

#[test]
fn two_tier_inbox_human_brief_and_escalation_realtime_contract() {
    for (label, source) in [("app.js", APP_JS), ("panel.js", PANEL_JS)] {
        for needle in [
            "decision_escalated_to_human",
            "待主人拍板",
            "审阅席处置中",
            "HUMAN",
            "ARCHITECT",
            "由主人接管裁决",
            "发生了什么",
            "影响范围",
            "为什么需要你拍板",
            "选项后果说明",
            "raw_evidence",
            "系统提示",
            "审阅席建议",
            "human_brief",
        ] {
            assert!(
                source.contains(needle),
                "{label} missing dual-tier human view contract: {needle}"
            );
        }
        let patchable = source
            .split("const PATCHABLE_EVENT_TYPES = new Set([")
            .nth(1)
            .expect("patchable event set")
            .split("]);")
            .next()
            .expect("patchable set body");
        assert!(
            patchable.contains("'decision_escalated_to_human'"),
            "{label} must patch in place on decision_escalated_to_human"
        );
        let decision_types = source
            .split("const DECISION_EVENT_TYPES = new Set([")
            .nth(1)
            .expect("decision event set")
            .split("]);")
            .next()
            .expect("decision set body");
        assert!(
            decision_types.contains("'decision_escalated_to_human'"),
            "{label} must refresh decisions on escalation"
        );
    }

    // raw_evidence is folded inside <details>, never printed inline.
    assert!(APP_JS.contains("<details class=\"decision-raw\">"));
    assert!(PANEL_JS.contains("<details class=\"dec-extra dec-raw\">"));
    // Owner-facing cards stay at the top; architect cards stay collapsible.
    assert!(APP_JS.contains("case 'toggle-architect-inbox':"));
    assert!(APP_JS.contains("data-action=\"takeover-decision\""));
    assert!(PANEL_JS.contains("data-action=\"toggle-architect-group\""));
    assert!(PANEL_JS.contains("data-action=\"takeover\""));
    // Escalation also renders in the timeline body.
    assert!(APP_JS.contains("case 'decision_escalated_to_human':"));
    assert!(APP_JS.contains("function renderDecisionEscalated(payload)"));
    // Old counter copy and the mislabeled advice defaults must be gone.
    assert!(!APP_JS.contains("等待主人批复的 OPEN 裁决单"));
    assert!(!APP_JS.contains("条待主人裁决"));
    assert!(!APP_JS.contains("<span class=\"field-label\">审阅席建议</span>"));
    assert!(!PANEL_JS.contains("张 OPEN 裁决单"));
    assert!(!PANEL_JS.contains("<summary>审阅席建议与备选方案</summary>"));
    assert!(!PANEL_JS.contains("<strong>审阅席建议：</strong>"));
    assert!(APP_JS.contains("function adviceLabelFor(decision)"));
    assert!(PANEL_JS.contains("function adviceLabelFor(decision)"));

    assert!(INDEX_HTML.contains("id=\"inbox-human-group\""));
    assert!(INDEX_HTML.contains("id=\"inbox-human-list\""));
    assert!(INDEX_HTML.contains("id=\"inbox-architect-toggle\""));
    assert!(INDEX_HTML.contains("data-action=\"toggle-architect-inbox\""));
    assert!(INDEX_HTML.contains("id=\"inbox-architect-list\""));
    assert!(INDEX_HTML.contains("待主人拍板"));
    assert!(INDEX_HTML.contains("审阅席处置中"));
    assert!(PANEL_HTML.contains("待主人拍板"));
    for rule in [
        ".inbox-group",
        ".tier-badge--human",
        ".tier-badge--architect",
        ".decision-brief",
        ".decision-raw",
        ".decision-takeover",
    ] {
        assert!(
            APP_CSS.contains(rule),
            "app.css missing dual-tier inbox style {rule}"
        );
    }
    for rule in [".dec-group", ".tier-badge--human", ".tier-badge--architect", ".dec-brief", ".dec-raw"] {
        assert!(
            PANEL_CSS.contains(rule),
            "panel.css missing dual-tier inbox style {rule}"
        );
    }
}

#[test]
fn dual_seat_usage_panel_and_sync_button_contract() {
    for needle in [
        "/api/usage/sync-architect",
        "同步审阅席 Token",
        "公共开销",
        "缓存命中率",
        "累计消耗",
        "当前上下文水位",
        "initiative_overhead",
        "by_work_package",
        "by_seat",
        "formatTokenCompact",
        "renderInitiativeUsagePanel",
        "renderPackageUsageSection",
        "/usage`",
        "usageSeatSummary(usage, 'architect')",
        "usageSeatSummary(usage, 'lead')",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing dual-seat usage contract: {needle}"
        );
    }
    assert!(APP_JS.contains("data-action=\"sync-architect-usage\""));
    assert!(APP_JS.contains("body: { initiative_id: id }"));
    assert!(APP_JS.contains("累计消耗（4 桶合计）≠ 当前上下文水位"));
    // Sidebar item, topbar panel, WP list rows and detail drawer all consume usage.
    assert!(APP_JS.contains("initiative-item-tokens"));
    assert!(APP_JS.contains("list-row-usage"));
    assert!(APP_JS.contains("usage-detail-grid"));
    for rule in [
        ".usage-panel",
        ".usage-grid",
        ".usage-metric--architect",
        ".usage-metric--lead",
        ".usage-detail-grid",
        ".list-row-usage",
        ".initiative-item-tokens",
    ] {
        assert!(
            APP_CSS.contains(rule),
            "app.css missing dual-seat usage style {rule}"
        );
    }
    // The cumulative ledger must never be confused with the live session waterline.
    assert!(INDEX_HTML.contains("累计 Token 账本"));
    assert!(INDEX_HTML.contains("待主人拍板"));
    assert!(INDEX_HTML.contains("id=\"stat-decisions-note\""));
    assert!(!INDEX_HTML.contains("等待主人批复的 OPEN 裁决单"));
}

// ---------------------------------------------------------------------------
// WP-V05-04 · 执行端装配审定原型、多交付席执行池与双桥接徽标
// ---------------------------------------------------------------------------

#[test]
fn v050_harness_dialog_follows_approved_prototype_and_multi_delivery_pool() {
    for needle in [
        "const HARNESS_ORDER = ['antigravity', 'dsh_desktop', 'pi_agent', 'claude_code', 'codex_cli'];",
        "const HARNESS_AUTO_HARNESSES = new Set(['dsh_desktop', 'pi_agent', 'codex_cli', 'claude_code']);",
        "function normalizeWorkflowProfiles(rawList)",
        "function harnessSavedProfiles()",
        "function harnessProfileReferences(harnessId)",
        "function harnessReferencedSeats(harnessId)",
        "function harnessReferenceText(harnessId)",
        "function harnessProfileCardHtml(profile, index, canWrite)",
        "function harnessProfileEditorHtml(canWrite)",
        "function harnessProfilesSectionHtml(canWrite)",
        "function profileOpeningPrompt(profile)",
        "function profileIsDualSeat(profile)",
        "function harnessRowHtml(item, index, seats, canWrite)",
        "function harnessSingleSeatActionsHtml(harnessId)",
        "function harnessPreviewSeatText(preview)",
        "function appendHarnessPlanBody(container, plan, preview)",
        "function harnessDshDetailHtml(item, seats)",
        "function harnessPiDetailHtml(item, seats)",
        "function harnessGenericDetailHtml(item)",
        "工作流编队（可自由新增多套）",
        "执行端底座装配（每个客户端只装一次）",
        "审阅席 1 + 交付席 1~N",
        "data-profile-action=\"new\"",
        "data-profile-action=\"edit\"",
        "data-profile-action=\"default\"",
        "data-profile-action=\"delete\"",
        "data-profile-action=\"copy-prompt\"",
        "data-profile-editor",
        "data-profile-editor-mode=\"${isEdit ? 'edit' : 'new'}\"",
        "data-profile-field=\"name\"",
        "data-profile-field=\"architect\"",
        "data-profile-delivery=\"${esc(id)}\"",
        "审阅席（全 5 端可选）",
        "交付席执行池（至少 1 个；允许与审阅席同端）",
        "同端双席",
        "data-profile-dual=\"${esc(profile.architect_harness)}\"",
        "复制开场口令",
        "设为默认",
        "你是 Agent Hub【${profile.name}】编队的审阅席，本次需求按该编队推进。",
        "harness-dual-badge",
        "data-harness-ref-reviewer=\"${esc(id)}\"",
        "data-harness-ref-delivery=\"${esc(id)}\"",
        "data-harness-mcp-badge",
        "data-harness-auto-seats=\"${esc(autoSeats.join(','))}\"",
        "data-harness-single-seat=\"${seat}\"",
        "data-harness-seat-role=\"${seat}\"",
        "单席位装配与卸载",
        "harness-pool",
        "harness-pool-chip",
        "type=\"checkbox\"",
        "harness-pool-tag",
        "自动抢单",
        "MCP",
        "交付席执行池至少保留 1 个执行端。",
        "data-harness-save-state",
        "有未保存改动",
        "保存底座配置",
        "class=\"harness-list\"",
        "class=\"harness-row\"",
        "harness-row-main",
        "harness-row-seats",
        "harness-row-badges",
        "harness-row-actions",
        "harness-row-detail",
        "data-harness-toggle=\"${esc(id)}\"",
        "aria-expanded=\"${expanded ? 'true' : 'false'}\"",
        "${expanded ? '收起' : '详情'}${ICONS.chevronDown}",
        "data-harness-detail=\"${esc(id)}\"",
        "class=\"harness-dsh\"",
        "class=\"harness-pi-probe\"",
        "harness-troubleshoot",
        "<details class=\"harness-troubleshoot\">",
        "<summary>排障路径与降级/启动命令</summary>",
        "卸载 DSH 配置与插件",
        "卸载 Pi 扩展与 Skill",
        "data-harness-pi-files",
        "worker.mjs",
        "--base-url",
        "pi --extension",
        "data-harness-bridge-dir",
        "data-harness-sse-count",
        "data-harness-pi-worker-cmd",
        "data-harness-pi-extension-cmd",
        "未指派",
        "harnessBridgeBadgeHtml('dsh_bridge')",
        "harnessBridgeBadgeHtml('pi_bridge')",
        "tech_leads: techLeads.length ? techLeads : ['dsh_desktop'],",
        "body.pi_agent_dir = seats.pi_agent_dir",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing v0.5.0 harness dialog prototype contract: {needle}"
        );
    }

    // 2×2 等高留白卡片与卡片内重复席位下拉必须彻底移除。
    for (label, source) in [("app.js", APP_JS), ("app.css", APP_CSS)] {
        for legacy in [
            "harnessCardHtml",
            "harnessUi.cardSeats",
            "data-harness-card-seat",
            "harness-card-seat-select",
            ".harness-grid",
            ".harness-card {",
            ".harness-card-head",
            ".harness-card-seat",
        ] {
            assert!(
                !source.contains(legacy),
                "{label} still carries the legacy 2×2 harness card: {legacy}"
            );
        }
    }
    assert!(
        !APP_JS.contains("data-harness-seat=\"tech_lead\"")
            && !APP_JS.contains("data-harness-seat=\"architect\""),
        "the old single-seat orchestration selects must be gone"
    );
    assert!(APP_JS.contains("data-profile-field=\"architect\""));
    assert!(APP_JS.contains("data-profile-delivery=\"${esc(id)}\""));
    assert!(!APP_JS.contains("data-harness-pool="));
    assert!(!APP_JS.contains("harnessDraftDirty"));
    assert!(!APP_JS.contains("harnessSeatsState"));
    assert!(!APP_JS.contains("harnessPreviewSeat("));
    assert!(!APP_JS.contains("harnessUninstallSeat("));

    // 底座保存必须显式回传 profiles，避免覆盖编队层。
    let save_seats_body = APP_JS
        .split("async function saveHarnessSeats(trigger)")
        .nth(1)
        .expect("saveHarnessSeats body")
        .split("async function harnessSaveProfiles(")
        .next()
        .expect("saveHarnessSeats end");
    assert!(
        save_seats_body.contains("const profiles = harnessSavedProfiles();")
            && save_seats_body.contains("profiles,"),
        "saveHarnessSeats must carry the saved workflow profiles"
    );

    // 所有详情手风琴默认收起，排障/降级命令在默认收起的 <details> 内。
    let toggle = APP_JS
        .split("dialog.querySelectorAll('[data-harness-toggle]')")
        .nth(1)
        .expect("app.js harness toggle binding")
        .chars()
        .take(500)
        .collect::<String>();
    assert!(toggle.contains("harnessUi.expanded[id]"), "{toggle}");
    assert!(toggle.contains("renderHarnessDialog();"), "{toggle}");
    assert!(APP_JS.contains("harnessUi.expanded = {};"));
    for marker in [
        "function harnessDshDetailHtml",
        "function harnessPiDetailHtml",
    ] {
        let body = APP_JS
            .split(marker)
            .nth(1)
            .expect("harness detail body")
            .split("function harness")
            .next()
            .expect("detail body end");
        assert!(
            body.contains("<details class=\"harness-troubleshoot\">")
                && !body.contains("<details class=\"harness-troubleshoot\" open"),
            "{marker} troubleshooting details must be collapsed by default"
        );
    }

    // 双层装配、编队卡片与单行手风琴布局样式锁定。
    for rule in [
        ".harness-panel",
        ".harness-panel--profiles",
        ".harness-panel-head",
        ".harness-panel-title",
        ".harness-panel-sub",
        ".harness-profile-list",
        ".harness-profile-card",
        ".harness-profile-card.is-default",
        ".harness-profile-main",
        ".harness-profile-title-row",
        ".harness-profile-name",
        ".harness-profile-meta",
        ".harness-profile-seat",
        ".harness-seat-tag",
        ".harness-seat-tag--delivery",
        ".harness-dual-badge",
        ".harness-profile-actions",
        ".harness-profile-editor",
        ".harness-profile-editor-grid",
        ".harness-profile-editor-foot",
        ".harness-profile-editor-actions",
        ".harness-profile-field",
        ".harness-profile-note",
        ".harness-base-save",
        ".harness-single-seats",
        ".harness-single-seat",
        ".harness-single-seat-actions",
        ".harness-preview-plan",
        ".harness-preview-plan-title",
    ] {
        assert!(
            STYLES_CSS.contains(rule),
            "styles.css missing v0.7.0 double-layer harness style {rule}"
        );
    }
    let chip = css_rule_containing(APP_CSS, ".harness-pool-chip {", "border-radius: var(--radius-pill);");
    assert!(chip.contains("display: inline-flex;"));
    let list = css_rule_containing(APP_CSS, ".harness-list {", "flex-direction: column;");
    assert!(list.contains("gap: 6px;"));
    let row_main = css_rule_containing(APP_CSS, ".harness-row-main {", "grid-template-columns: 184px 96px minmax(0, 1fr) auto;");
    assert!(row_main.contains("display: grid;"));
    assert!(row_main.contains("align-items: center;"));
    assert!(row_main.contains("gap: 10px;"));
    assert!(row_main.contains("padding: 8px 10px;"));
    assert!(css_rule_containing(APP_CSS, ".harness-row-detail[hidden] {", "display: none;").contains("display: none;"));
    assert!(css_rule_containing(APP_CSS, ".harness-troubleshoot > summary {", "cursor: pointer;").contains("cursor: pointer;"));
    assert!(APP_CSS.contains(".harness-row-detail {"));
    assert!(!APP_CSS.contains(".harness-strategy {"));
    assert!(APP_CSS.contains(".harness-pool-chip.is-selected"));
    assert!(APP_CSS.contains(".harness-detail-toggle[aria-expanded=\"true\"]"));

    // 看板顶部桥接徽标由 v0.5.0 的 DSH / Pi 双端扩展为 v0.6.0 的 DSH / Pi / Codex / Claude 四端。
    for (label, source) in [("app.js", APP_JS), ("panel.js", PANEL_JS)] {
        for needle in [
            "function bridgeClientKind(summary, client)",
            "function bridgeBadgeDetail(summary)",
            "badge.dataset.dshBridge = detail.dsh;",
            "badge.dataset.piBridge = detail.pi;",
            "DSH ${label(dsh)} · Pi ${label(pi)}",
        ] {
            assert!(
                source.contains(needle),
                "{label} missing bridge badge contract: {needle}"
            );
        }
    }
    for needle in [
        "client: 'dsh_bridge'",
        "client: 'pi_bridge'",
        "client: 'codex_bridge'",
        "client: 'claude_bridge'",
        "badge.dataset.codexBridge = detail.codex;",
        "badge.dataset.claudeBridge = detail.claude;",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing four-end bridge badge contract: {needle}"
        );
    }
    for needle in [
        "bridgeClientKind(summary, 'dsh_bridge')",
        "bridgeClientKind(summary, 'pi_bridge')",
        "byClient.pi_bridge",
        "byClient.dsh_bridge",
    ] {
        assert!(
            PANEL_JS.contains(needle),
            "panel.js missing legacy DSH/Pi bridge badge contract: {needle}"
        );
    }
    assert!(INDEX_HTML.contains("DSH / Pi / Codex / Claude 桥接未知"), "index.html initial four-end badge");
    assert!(INDEX_HTML.contains("四端桥接连接状态（DSH / Pi / Codex / Claude"), "index.html initial badge title");
    assert!(PANEL_HTML.contains("DSH 桥接未知"), "panel.html keeps its static fallback label until renderBridgeBadge runs");
}

#[test]
fn v050_docs_and_skill_cover_subagent_delegation_and_pi_agent_delivery() {
    let skill = include_str!("../skills/hub-tech-lead/SKILL.md");
    for needle in [
        "Pi Agent",
        "pi-hub-bridge",
        "extensions/pi-hub-bridge/index.js",
        "worker.mjs",
        "pi --mode rpc",
        "client=pi_bridge",
        "子代理委派指引",
        "什么时候派",
        "提示里必须给全",
        "子代理禁止事项",
        "回收与验证",
        "hub_get_context",
        "hub_submit",
        "hub_save_handoff",
        "hub_escalate",
    ] {
        assert!(skill.contains(needle), "hub-tech-lead SKILL missing: {needle}");
    }
    for (label, source) in [
        ("README.md", README_MD),
        ("SPEC.md", include_str!("../docs/SPEC.md")),
        ("usage guide", GUIDE_HTML),
    ] {
        for needle in [
            "0.5.0",
            "pi-hub-bridge",
            "10 个",
            "tech_leads",
            "claimed_harness",
            "Pi Agent",
            "DSH / Pi",
        ] {
            assert!(source.contains(needle), "{label} missing v0.5.0 doc contract: {needle}");
        }
        assert!(
            !source.contains("C:\\Users\\") && !source.contains("/Users/") && !source.contains("/home/"),
            "{label} must not leak machine-local user paths"
        );
    }
    for (label, source) in [("README.md", README_MD), ("usage guide", GUIDE_HTML)] {
        for needle in [
            "5 行紧凑清单",
            "席位编排",
            "详情 ▾",
            "自动抢单",
            "MCP",
            "并发",
            "DSH / Pi",
        ] {
            assert!(source.contains(needle), "{label} missing v0.5.0 UI doc: {needle}");
        }
    }
}

#[test]
fn workspace_redesign_uses_full_bleed_shell_and_on_demand_usage_panel() {
    assert!(APP_CSS.contains("max-width: none;"));
    assert!(APP_CSS.contains("border-right: 1px solid var(--line);"));
    assert!(APP_CSS.contains(".usage-panel[hidden]"));
    assert!(APP_CSS.contains(".inbox.inbox--clear:not(.is-expanded)"));
    assert!(APP_CSS.contains(".usage-capsule"));
    assert!(APP_CSS.contains(".decision-capsule"));
    for needle in [
        "usagePanelOpen",
        "toggle-usage-panel",
        "autoCollapseEmpty",
        "toggle-empty-columns",
        "toggle-initiative-more",
        "toggle-inbox-from-pill",
    ] {
        assert!(APP_JS.contains(needle), "app.js missing redesign hook: {needle}");
    }
}

// ---------------------------------------------------------------------------
// WP-V06-06 · 四端桥接徽标、执行端装配真相校准与托管控制台
// ---------------------------------------------------------------------------

#[test]
fn v060_four_end_bridge_badges_are_compact_in_topbar_and_counted_in_panel() {
    assert!(INDEX_HTML.contains("href=\"/assets/styles.css\""));
    assert!(INDEX_HTML.contains("id=\"bridge-badge-items\""));
    assert!(INDEX_HTML.contains("DSH / Pi / Codex / Claude 桥接未知"));
    for needle in [
        "function bridgeClientCount(summary, client)",
        "function bridgeClientKind(summary, client)",
        "function bridgeBadgeKind(summary)",
        "function bridgeBadgeDetail(summary)",
        "const BRIDGE_ENDS = [",
        "client: 'dsh_bridge', short: 'DSH', seat: 'dsh_desktop'",
        "client: 'pi_bridge', short: 'Pi', seat: 'pi_agent'",
        "client: 'codex_bridge', short: 'Codex', seat: 'codex_cli'",
        "client: 'claude_bridge', short: 'Claude', seat: 'claude_code'",
        "state.deliverySeats",
        "selected.has(end.seat) || end.kind === 'online'",
        "badge.classList.toggle('has-chips', visible.length > 0);",
        "bridge-badge-items",
        "data-bridge-end=\"${esc(end.client)}\"",
        "${end.short} 连接 ${formatNumber(end.count)} 个",
        "loadDeliverySeats()",
        "harnessApi('/api/harness/seats')",
        "updateDeliverySeatsFromStatus(status)",
        "if (document.getElementById('panel-bridge-cluster'))",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing four-end topbar/pool bridge contract: {needle}"
        );
    }
    for needle in [
        "function panelBridgeEndHtml(end)",
        "function renderPanelBridgeBadge(summary, failed)",
        "function startPanelBridgeBadge()",
        "data-panel-bridge=\"${esc(end.client)}\"",
        "renderPanelBridgeBadge(status, false)",
        "setInterval(refresh, 5000)",
        "if (document.getElementById('panel-bridge-cluster'))",
        "harnessApi('/api/status')",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing panel four-end connection count contract: {needle}"
        );
    }
    let bridge_detail = APP_JS
        .split("function bridgeBadgeDetail(summary)")
        .nth(1)
        .expect("app.js bridgeBadgeDetail")
        .split("function bridgeEndTitle(")
        .next()
        .expect("bridgeBadgeDetail body");
    for needle in ["ends", "dsh", "pi", "codex", "claude", "DSH ${label(dsh)} · Pi ${label(pi)} · Codex ${label(codex)} · Claude ${label(claude)}"] {
        assert!(
            bridge_detail.contains(needle),
            "bridgeBadgeDetail missing four-end state: {needle}"
        );
    }
    // 悬浮窗由 panel.js 独立接管四端计数（不再加载 app.js / styles.css）；
    // 旧 #bridge-badge/#bridge-strip-note 保留在 DOM 中，由 panel.css 隐藏，避免重复渲染。
    assert!(PANEL_HTML.contains("id=\"panel-bridge-cluster\""));
    assert!(!PANEL_HTML.contains("src=\"/assets/app.js\""));
    assert!(!PANEL_HTML.contains("href=\"/assets/styles.css\""));
    for rule in [
        ".bridge-strip--quad #bridge-badge",
        ".panel-bridge-end--online",
        ".panel-bridge-end--offline",
    ] {
        assert!(
            PANEL_CSS.contains(rule),
            "panel.css missing self-contained bridge rule {rule}"
        );
    }
    for rule in [
        ".bridge-badge.has-chips",
        ".bridge-end--online",
        ".bridge-end--offline",
        ".panel-bridge-cluster",
        ".panel-bridge-end--online",
        ".panel-bridge-end--offline",
        ".bridge-strip--quad #bridge-badge",
    ] {
        assert!(
            STYLES_CSS.contains(rule),
            "styles.css missing four-end bridge layout rule {rule}"
        );
    }
}

#[test]
fn v060_harness_dialog_separates_auto_pool_and_exposes_runner_console() {
    for needle in [
        "const HARNESS_AUTO_ORDER = ['dsh_desktop', 'pi_agent', 'codex_cli', 'claude_code'];",
        "const HARNESS_MANUAL_ORDER = ['antigravity'];",
        "const HARNESS_AUTO_HARNESSES = new Set(['dsh_desktop', 'pi_agent', 'codex_cli', 'claude_code']);",
        "const HARNESS_RUNNER_IDS = ['pi_agent', 'codex_cli', 'claude_code'];",
        "交付席执行池（至少 1 个；允许与审阅席同端）",
        "data-profile-delivery=\"${esc(id)}\"",
        "data-harness-mcp-badge=\"configured\"",
        "data-harness-mcp-badge=\"missing\"",
        "data-harness-dsh-mcp",
        "data-harness-pi-mcp",
        "data-harness-generic-mcp",
        "仅 MCP · 就绪",
        "Codex（Desktop / CLI）",
        "CODEX_HOME",
        "codex_home",
        "CLAUDE_CONFIG_DIR",
        "claude_config_dir",
        "MCP（审阅席）",
        "MCP 状态",
        "codex-hub-bridge",
        "claude-hub-bridge",
        "data-harness-codex-home-probe",
        "data-harness-claude-dir-probe",
        "harnessDirectoryOverrideHtml('harness-codex-home'",
        "harnessDirectoryOverrideHtml('harness-claude-config-dir'",
        "function harnessRunnerConsoleHtml(id, item, canWrite)",
        "harnessRunnerConsoleHtml('pi_agent', item, harnessCanWrite())",
        "harnessRunnerConsoleHtml('codex_cli', item, harnessCanWrite())",
        "harnessRunnerConsoleHtml('claude_code', item, harnessCanWrite())",
        "/api/runners/status",
        "/api/runners/${encodeURIComponent(id)}/toggle",
        "/api/runners/${encodeURIComponent(id)}/restart",
        "/api/runners/${encodeURIComponent(id)}/logs",
        "function refreshHarnessRunners()",
        "function loadRunnerLogs(id, force = false)",
        "function handleHarnessRunnerAction(id, action, button)",
        "const HARNESS_RUNNER_STATUS = {",
        "托管运行中",
        "已暂停",
        "未启用",
        "缺少前置",
        "缺少前置（桥接未释放）",
        "启动异常",
        "思考深度 / effort",
        "权限档位",
        "workspace-write",
        "read-only",
        "danger-full-access",
        "bypassPermissions",
        "acceptEdits",
        "dontAsk",
        "暂停托管",
        "恢复托管",
        "重启托管",
        "查看托管日志",
        "harness-runner-logs",
        "data-harness-runner-logs",
        "data-harness-runner-action=\"toggle\"",
        "data-harness-runner-action=\"restart\"",
        "data-harness-runner-action=\"logs\"",
        "data-harness-runner-action=\"refresh\"",
        "body.codex_home = harnessCodexHomeValue() || null;",
        "body.claude_config_dir = harnessClaudeConfigDirValue() || null;",
        "body.runner_configs = harnessRunnerConfigsPayload();",
        "harnessRunnerConfigsPayload()",
        "config.paused = Boolean(prev.paused);",
        "updateHarnessSaveState()",
        "harnessRunnerDirty()",
        "harnessApi('/api/runners/status')",
        "harnessApi('/api/harness/seats')",
        "只读模式：托管参数与暂停/重启按钮已禁用",
        "harnessRunnerFieldDisabled(canWrite)",
        "const actionDisabled = !canWrite || !runnerEnabled || busy;",
        "托管器在当前模式已禁用（--smoke 或未启用桌面托管）",
        "harness-troubleshoot",
        "data-harness-codex-worker-cmd",
        "data-harness-claude-worker-cmd",
        "data-harness-pi-worker-cmd",
        "data-harness-codex-bridge-status",
        "data-harness-claude-bridge-status",
        "data-harness-runner-badge",
        "data-runner-state",
        "托管状态：${meta.label}",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing v0.6.0 hosted runner / pool truth contract: {needle}"
        );
    }

    let codex_detail = APP_JS
        .split("function harnessCodexDetailHtml(item, seats)")
        .nth(1)
        .expect("app.js harnessCodexDetailHtml")
        .split("function harnessClaudeDetailHtml(item, seats)")
        .next()
        .expect("harnessCodexDetailHtml body");
    for needle in [
        "Codex（Desktop / CLI）",
        "CODEX_HOME",
        "自定义目录覆写（codex_home）",
        "data-harness-codex-home-probe",
        "MCP（审阅席）",
        "codex-hub-bridge 释放状态",
        "harnessRunnerConsoleHtml('codex_cli'",
    ] {
        assert!(
            codex_detail.contains(needle),
            "Codex detail missing truth contract: {needle}"
        );
    }
    let claude_detail = APP_JS
        .split("function harnessClaudeDetailHtml(item, seats)")
        .nth(1)
        .expect("app.js harnessClaudeDetailHtml")
        .split("function harnessDshDetailHtml(item, seats)")
        .next()
        .expect("harnessClaudeDetailHtml body");
    for needle in [
        "CLAUDE_CONFIG_DIR",
        "自定义目录覆写（claude_config_dir）",
        "data-harness-claude-dir-probe",
        "MCP 状态",
        "claude-hub-bridge 释放状态",
        "harnessRunnerConsoleHtml('claude_code'",
        "harness-troubleshoot",
    ] {
        assert!(
            claude_detail.contains(needle),
            "Claude detail missing truth contract: {needle}"
        );
    }
    let pi_detail = APP_JS
        .split("function harnessPiDetailHtml(item, seats)")
        .nth(1)
        .expect("app.js harnessPiDetailHtml")
        .split("function harnessGenericDetailHtml(item)")
        .next()
        .expect("harnessPiDetailHtml body");
    for needle in [
        "harnessRunnerConsoleHtml('pi_agent'",
        "harnessRunnerStatusBadgeHtml('pi_agent')",
        "data-harness-pi-worker-cmd",
        "data-harness-pi-mcp",
        "harness-troubleshoot",
    ] {
        assert!(
            pi_detail.contains(needle),
            "Pi detail missing hosted runner contract: {needle}"
        );
    }
    for rule in [
        ".harness-runner-console",
        ".harness-runner-head",
        ".harness-runner-grid",
        ".harness-runner-input",
        ".harness-runner-actions",
        ".harness-runner-logs",
        ".harness-runner-logs-body",
        ".harness-runner-log-line",
        ".harness-log-stream",
    ] {
        assert!(
            STYLES_CSS.contains(rule),
            "styles.css missing hosted runner console style {rule}"
        );
    }
    // 非桌面写令牌模式下，所有写接口调用点都必须先经过 harnessCanWrite 门禁。
    for needle in [
        "if (!harnessCanWrite()) return;",
        "async function openHarnessDialog()",
    ] {
        assert!(APP_JS.contains(needle), "app.js missing readonly write gate: {needle}");
    }
}

#[test]
fn v060_docs_cover_hosted_runner_codex_claude_four_end_and_macos() {
    for (label, source) in [
        ("README.md", README_MD),
        ("SPEC.md", include_str!("../docs/SPEC.md")),
        ("usage guide", GUIDE_HTML),
    ] {
        for needle in [
            "0.6.0",
            "托管器",
            "codex-hub-bridge",
            "claude-hub-bridge",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
            "codex_bridge",
            "claude_bridge",
            "自动交付执行池",
            "手动 MCP 接入",
            "托管运行中",
            "已暂停",
            "未启用",
            "缺少前置",
            "启动异常",
            "查看托管日志",
            "workspace-write",
            "bypassPermissions",
            "macOS",
        ] {
            assert!(
                source.contains(needle),
                "{label} missing v0.6.0 hosted runner / four-end / macOS doc contract: {needle}"
            );
        }
        assert!(
            !source.contains("C:\\Users\\") && !source.contains("/Users/") && !source.contains("/home/"),
            "{label} must not leak machine-local user paths"
        );
    }
    // 历史章节与旧契约不可被 v0.6.0 文档重写吞掉。
    for needle in [
        "0.5.0",
        "pi-hub-bridge",
        "10 个",
        "tech_leads",
        "claimed_harness",
        "Pi Agent",
        "DSH / Pi",
    ] {
        for (label, source) in [
            ("README.md", README_MD),
            ("SPEC.md", include_str!("../docs/SPEC.md")),
            ("usage guide", GUIDE_HTML),
        ] {
            assert!(
                source.contains(needle),
                "{label} lost the v0.5.0 historical / compatibility contract: {needle}"
            );
        }
    }
    for (label, source) in [("README.md", README_MD), ("usage guide", GUIDE_HTML)] {
        for needle in [
            "5 行紧凑清单",
            "席位编排",
            "详情 ▾",
            "自动抢单",
            "MCP",
            "并发",
            "DSH / Pi",
        ] {
            assert!(
                source.contains(needle),
                "{label} missing preserved harness dialog UI baseline: {needle}"
            );
        }
    }
    assert!(README_MD.contains("v0.4.0 新特性"));
    assert!(README_MD.contains("0.3 看板体验"));
    for needle in ["0.4.0 新特性", "0.3 新特性", "0.2 新特性"] {
        assert!(
            GUIDE_HTML.contains(needle),
            "usage guide lost historical section: {needle}"
        );
    }
    // 使用指南 HTML 仍须唯一 id，不引入远程资源。
    assert_unique_ids(GUIDE_HTML, "usage guide");

    // macOS 打包文档需记录托管器进程组/stdin 生命线、PATH 补全、四套桥接资产与首次实测项。
    for needle in [
        "0.6.0",
        "托管",
        "codex-hub-bridge",
        "claude-hub-bridge",
        "pi-hub-bridge",
        "PATH",
        "进程组",
        "stdin",
        "process_group(0)",
        "SIGTERM",
        "SIGKILL",
        "/opt/homebrew/bin",
        "LaunchAgent",
    ] {
        assert!(
            MACOS_DOC.contains(needle),
            "docs/MACOS-PACKAGING.md missing v0.6.0 macOS doc contract: {needle}"
        );
    }
    assert!(
        !MACOS_DOC.contains("C:\\Users\\")
            && !MACOS_DOC.contains("/Users/")
            && !MACOS_DOC.contains("/home/"),
        "docs/MACOS-PACKAGING.md must not leak machine-local user paths"
    );
}

#[test]
fn ui_ux_audit_fixes_blueprint_markdown_timeline_initiative_detail_and_controls() {
    // 1. 蓝图按需拉取 GET /api/initiatives/:id，避免列表裁剪 blueprint_markdown 导致永远为空。
    for needle in [
        "async function ensureInitiativeDetail(",
        "api(`/api/initiatives/${encodeURIComponent(String(id))}`)",
        "state.initiativeDetails[id]",
        "toggle-blueprint-raw",
        "copy-blueprint",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing blueprint detail fetch contract: {needle}"
        );
    }

    // 2. 零依赖安全 Markdown 渲染器应用于工作包概况、蓝图与接力单。
    for needle in [
        "function renderInlineMarkdown(",
        "function renderMarkdown(",
        "renderMarkdown(pkg.description)",
        "renderMarkdown(initiative.blueprint_markdown)",
        "class=\"md-prose\"",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing Markdown renderer contract: {needle}"
        );
    }

    // 3. 空列默认不自动压缩成竖排窄条（仅手动开关生效）。
    assert!(
        APP_JS.contains("autoCollapseEmpty: false,"),
        "app.js must default autoCollapseEmpty to false so empty board columns stay readable"
    );
    assert!(
        APP_JS.contains("state.autoCollapseEmpty = stored === '1';"),
        "initAutoCollapseEmpty must only collapse empty columns when explicitly enabled"
    );

    // 4. 新增需求单详情抽屉，完整展示需求说明/蓝图、完整项目路径与关联工作包。
    for needle in [
        "function openInitiativeDetail(",
        "function renderInitiativeDrawer(",
        "open-initiative-detail",
        "项目仓库地址 repo_path",
        "init-meta-grid",
        "init-wp-row",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing initiative detail drawer contract: {needle}"
        );
    }

    // 5. 高密度紧凑时间轴（横排 KV 徽标流）与统一 32px/30px/28px 图标控件规范。
    for needle in [
        "timeline-item--compact",
        "tl-kv-strip",
        "tl-kv",
        "topbar-sep",
        "topbar-ctrl",
        "topbar-icon",
        "md-prose",
        "init-meta-grid",
    ] {
        assert!(
            STYLES_CSS.contains(needle),
            "styles.css missing UI/UX audit style rule: {needle}"
        );
    }
    assert!(
        INDEX_HTML.contains("topbar-sep") && INDEX_HTML.contains("topbar-icon"),
        "index.html must apply unified topbar control groups and SVG icons"
    );

    // 6. 侧边栏分组汇总统计保持单行横向排布，避免被 app.css 的 flex-direction: column 拆成三行。
    assert!(
        APP_JS.contains("sidebar-summary-sep"),
        "app.js must render inline separator inside sidebar-summary-meta"
    );
    assert!(
        STYLES_CSS.contains(".sidebar-summary-meta") && STYLES_CSS.contains("flex-direction: row;"),
        "styles.css must override .sidebar-summary-meta to horizontal row layout"
    );
}

#[test]
fn v061_runtime_concurrency_and_usage_sync_contracts() {
    for needle in [
        "initiative_concurrency_updated",
        "edit-max-concurrency",
        "function openEditConcurrencyModal(",
        "method: 'PATCH'",
        "api(`/api/initiatives/${initiativeId}`",
        "init-meta-action",
        "自动同步审阅席 Token 账本",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing v0.6.1 contract: {needle}"
        );
    }

    // WP token ledger section includes an inline sync trigger.
    let wp_usage_start = APP_JS
        .find("function renderPackageUsageSection(pkg)")
        .expect("renderPackageUsageSection must exist");
    let wp_usage_slice = &APP_JS[wp_usage_start..wp_usage_start + 2200];
    assert!(
        wp_usage_slice.contains("data-action=\"sync-architect-usage\""),
        "renderPackageUsageSection must expose sync-architect-usage button"
    );

    assert!(
        STYLES_CSS.contains(".init-meta-action")
            && STYLES_CSS.contains(".usage-detail .detail-section-head .usage-sync-btn"),
        "styles.css must style v0.6.1 drawer action buttons"
    );
}

#[test]
fn wp_overview_redesign_and_dsh_session_cleanup_contracts() {
    for needle in [
        "wp-kpi-strip",
        "wp-runtime-strip",
        "boundary-grid--pair",
        "verify-cmd-box",
        "verify-cmd-pre",
        "usage-detail-grid--compact",
        "usage-detail-foot",
        "cleanup-dsh-sessions",
        "function openCleanupDshSessionsModal(",
        "/dsh-sessions/cleanup",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing WP overview redesign / DSH cleanup contract: {needle}"
        );
    }
    for rule in [
        ".wp-kpi-strip",
        ".wp-runtime-strip",
        ".boundary-grid--pair",
        ".verify-cmd-box",
        ".verify-cmd-pre",
        ".usage-detail-grid--compact",
        ".usage-detail-foot",
    ] {
        assert!(
            STYLES_CSS.contains(rule),
            "styles.css missing WP overview redesign rule: {rule}"
        );
    }
}

// ---------------------------------------------------------------------------
// REQ-V07-01 / WP-V07-04 · v0.7.0 固定侧边栏开关、双层编队装配与需求单编队切换
// ---------------------------------------------------------------------------

#[test]
fn v070_fixed_sidebar_toggle_supports_shortcut_and_fixes_all_scope_label() {
    // 固定顶栏最左开关：◧ PanelLeft 图标 + data-action，原侧边栏内与 WBS 标题行按钮移除。
    let topbar = INDEX_HTML
        .split("<header class=\"topbar\">")
        .nth(1)
        .expect("index.html topbar")
        .split("</header>")
        .next()
        .expect("topbar end");
    assert!(topbar.trim_start().starts_with("<button id=\"sidebar-toggle-btn\""));
    assert!(topbar.contains("data-action=\"toggle-initiative-sidebar\""));
    assert!(topbar.contains("data-icon=\"panel-left\""));
    assert!(topbar.contains("<path d=\"M9 3v18\"/>"));
    assert!(!INDEX_HTML.contains("id=\"sidebar-collapse-btn\""));
    assert!(!INDEX_HTML.contains("id=\"sidebar-reopen-btn\""));
    assert!(!INDEX_HTML.contains("class=\"sidebar-reopen\""));
    assert!(INDEX_HTML.contains("id=\"help-dialog\""));
    assert!(INDEX_HTML.contains("<kbd>Ctrl+B</kbd>"));
    assert!(INDEX_HTML.contains("收起或展开需求单侧边栏（输入框内不触发）"));

    // app.js 接管 #sidebar-toggle-btn，Ctrl/Cmd+B 在输入框内不触发。
    for needle in [
        "const toggle = $('#sidebar-toggle-btn');",
        "toggle.setAttribute('aria-expanded', String(open));",
        "const sidebarShortcut = (event.ctrlKey || event.metaKey)",
        "&& String(event.key || '').toLowerCase() === 'b';",
        "if (current && isEditingTarget(current)) return;",
        "const summaryLabel = state.initiativeScope === 'all' ? '全部需求' : `全部${label}`;",
        "${esc(summaryLabel)}",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing v0.7.0 fixed sidebar contract: {needle}"
        );
    }
    let shortcut_block = APP_JS
        .split("function handleActionKeydown(event)")
        .nth(1)
        .expect("handleActionKeydown body")
        .split("if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey) return;")
        .next()
        .expect("Ctrl/Cmd+B shortcut block before modified-key early return");
    assert!(
        shortcut_block.contains("event.preventDefault();")
            && shortcut_block.contains("toggleInitiativeSidebar();")
            && shortcut_block.contains("isEditingTarget(current)"),
        "Ctrl/Cmd+B must toggle the sidebar, skip editable targets and prevent default"
    );
    assert!(!APP_JS.contains("sidebar-collapse-btn"));
    assert!(!APP_JS.contains("sidebar-reopen-btn"));
    assert!(
        !APP_JS.contains("全部${esc(label)}"),
        "全部全部 regression: summary label must map the all scope to 全部需求"
    );
    assert!(APP_CSS.contains(".topbar-sidebar-toggle {"));
    assert!(APP_CSS.contains(".topbar-sidebar-toggle[aria-expanded=\"false\"]"));
    assert!(!APP_CSS.contains(".sidebar-reopen"));
}

#[test]
fn v070_double_layer_harness_dialog_manages_profiles_and_base_assembly() {
    for needle in [
        "const HARNESS_ORDER = ['antigravity', 'dsh_desktop', 'pi_agent', 'claude_code', 'codex_cli'];",
        "function profileIsDualSeat(profile)",
        "function profileOpeningPrompt(profile)",
        "return `你是 Agent Hub【${profile.name}】编队的审阅席，本次需求按该编队推进。`;",
        "function harnessProfileReferences(harnessId)",
        "function harnessReferencedSeats(harnessId)",
        "function harnessReferenceText(harnessId)",
        "function harnessProfileCardHtml(profile, index, canWrite)",
        "function harnessProfileEditorHtml(canWrite)",
        "function harnessProfilesSectionHtml(canWrite)",
        "工作流编队（可自由新增多套）",
        "执行端底座装配（每个客户端只装一次）",
        "审阅席 1 + 交付席 1~N",
        "审阅席（全 5 端可选）",
        "data-profile-action=\"new\"",
        "data-profile-action=\"edit\"",
        "data-profile-action=\"delete\"",
        "data-profile-action=\"default\"",
        "data-profile-action=\"copy-prompt\"",
        "data-profile-editor",
        "data-profile-field=\"architect\"",
        "data-profile-delivery=\"${esc(id)}\"",
        "同端双席",
        "data-profile-dual=\"${esc(profile.architect_harness)}\"",
        "data-profile-editor-dual=\"${esc(editor.architect_harness)}\"",
        "复制开场口令",
        "设为默认",
        "function handleProfileAction(button)",
        "function saveHarnessProfileEditor(trigger)",
        "function harnessSaveProfiles(nextProfiles, trigger, successMessage)",
        "harnessApi('/api/harness/profiles', {",
        "method: 'PUT',",
        "body: { profiles: nextProfiles },",
        "toast(successMessage || '工作流编队已保存，托管状态已刷新', 'success');",
        "harnessApi('/api/harness/status')",
        "harnessApi('/api/runners/status')",
        "const profiles = harnessSavedProfiles();",
        "profiles,",
        "保存底座配置",
        "toast('底座配置已保存，工作流编队与托管参数已保留并平滑重启生效', 'success');",
        "const refs = harnessProfileReferences(id);",
        "data-harness-ref-reviewer=\"${esc(id)}\"",
        "data-harness-ref-delivery=\"${esc(id)}\"",
        "审阅席 ${refs.architect} 套 · 交付席 ${refs.delivery} 套",
        "return `编队引用：${seatText}`;",
        "data-harness-mcp-badge=\"configured\"",
        "data-harness-mcp-badge=\"missing\"",
        "MCP 已接入",
        "MCP 未接入",
        "data-harness-dsh-mcp",
        "data-harness-pi-mcp",
        "data-harness-generic-mcp",
        "function harnessSingleSeatActionsHtml(harnessId)",
        "data-harness-action=\"preview-seat\"",
        "data-harness-action=\"apply-seat\"",
        "data-harness-action=\"uninstall-seat\"",
        "data-harness-single-seat=\"${seat}\"",
        "data-harness-seat-role=\"${seat}\"",
        "单席位装配与卸载",
        "const seats = harnessReferencedSeats(harnessId);",
        "await loadHarnessPreview(harnessId, seats);",
        "data-harness-auto-seats=\"${esc(autoSeats.join(','))}\"",
        "for (const seat of seats) {",
        "await uninstallHarness(harnessId, button, seatRole);",
        "async function uninstallHarness(harnessId, button, explicitSeat = undefined)",
        "仅卸载审阅席（审阅席 MCP 配置与 Skill）",
        "仅卸载交付席（交付席 Skill 与桥接 / 扩展）",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing v0.7.0 double-layer harness contract: {needle}"
        );
    }

    // 上半区保存编队后刷新托管状态；下半区保存底座显式保留 profiles。
    let save_profiles_body = APP_JS
        .split("async function harnessSaveProfiles(nextProfiles, trigger, successMessage)")
        .nth(1)
        .expect("harnessSaveProfiles body")
        .split("async function handleProfileAction(")
        .next()
        .expect("harnessSaveProfiles end");
    assert!(save_profiles_body.contains("harnessApi('/api/harness/profiles'"));
    assert!(save_profiles_body.contains("harnessApi('/api/harness/status')"));
    assert!(save_profiles_body.contains("harnessApi('/api/runners/status')"));
    assert!(save_profiles_body.contains("updateDeliverySeatsFromStatus("));
    let save_seats_body = APP_JS
        .split("async function saveHarnessSeats(trigger)")
        .nth(1)
        .expect("saveHarnessSeats body")
        .split("async function harnessSaveProfiles(")
        .next()
        .expect("saveHarnessSeats end");
    assert!(save_seats_body.contains("const profiles = harnessSavedProfiles();"));
    assert!(
        save_seats_body.contains("profiles,"),
        "底座保存必须回传 profiles"
    );
    assert!(save_seats_body.contains("body.runner_configs = harnessRunnerConfigsPayload();"));
    assert!(APP_JS.contains("harnessDirectoryOverrideHtml('harness-codex-home'"));
    assert!(APP_JS.contains("harnessDirectoryOverrideHtml('harness-claude-config-dir'"));
    assert!(APP_JS.contains("harnessRunnerConsoleHtml('pi_agent'"));
    assert!(APP_JS.contains("harnessRunnerConsoleHtml('codex_cli'"));
    assert!(APP_JS.contains("harnessRunnerConsoleHtml('claude_code'"));

    // 详情内保留单席位装配与卸载，且一键装配 / 预览按编队引用自动覆盖席位。
    for detail_marker in [
        "function harnessDshDetailHtml(item, seats)",
        "function harnessPiDetailHtml(item, seats)",
        "function harnessCodexDetailHtml(item, seats)",
        "function harnessClaudeDetailHtml(item, seats)",
        "function harnessGenericDetailHtml(item)",
    ] {
        let body = APP_JS
            .split(detail_marker)
            .nth(1)
            .expect("harness detail body")
            .split("function harness")
            .next()
            .expect("detail body end");
        assert!(
            body.contains("harnessSingleSeatActionsHtml("),
            "{detail_marker} must keep single-seat apply/uninstall actions"
        );
    }
    let apply_body = APP_JS
        .split("async function confirmHarnessApply(button)")
        .nth(1)
        .expect("confirmHarnessApply body")
        .split("async function uninstallHarness(")
        .next()
        .expect("confirmHarnessApply end");
    assert!(apply_body.contains("for (const seat of seats) {"));
    assert!(apply_body.contains("body: { harness: preview.harness, seat, dsh_home: preview.dshHome }"));
    let preview_body = APP_JS
        .split("async function loadHarnessPreview(harnessId, seats)")
        .nth(1)
        .expect("loadHarnessPreview body")
        .split("function focusHarnessConfirm()")
        .next()
        .expect("loadHarnessPreview end");
    assert!(preview_body.contains("for (const seat of list) {"));
    assert!(preview_body.contains("seats: list,"));

    // 双层布局样式：新组件位于 styles.css，其底部保存与自动覆盖提示与旧手风琴兼容。
    for rule in [
        ".harness-panel--profiles",
        ".harness-panel--base",
        ".harness-profile-card",
        ".harness-profile-editor",
        ".harness-profile-actions",
        ".harness-dual-badge",
        ".harness-single-seats",
        ".harness-preview-plan",
    ] {
        assert!(
            STYLES_CSS.contains(rule),
            "styles.css missing v0.7.0 harness layer rule: {rule}"
        );
    }
    for legacy in [
        "harness-orchestration-main",
        "data-harness-pool=",
        "harnessSeatsState",
        "harnessDraftDirty",
        "harnessSavedSeats",
        "harnessPreviewSeat(",
        "harnessUninstallSeat(",
    ] {
        assert!(
            !APP_JS.contains(legacy),
            "app.js still carries legacy single-seat orchestration artifact: {legacy}"
        );
    }
}

#[test]
fn wp_polish_harness_dialog_aligns_tracks_focuses_primary_and_removes_duplicate_ids() {
    // F1：面板头两列 Grid，保存区横向同排（状态文本在按钮左侧），只读态不再拼出双重前缀。
    let panel_head = css_rule_containing(
        STYLES_CSS,
        ".harness-panel-head {",
        "grid-template-columns: minmax(0, 1fr) auto;",
    );
    assert!(panel_head.contains("display: grid;"));
    assert!(panel_head.contains("align-items: center;"));
    assert!(panel_head.contains("gap: 12px;"));
    let base_save = css_rule_containing(
        STYLES_CSS,
        ".harness-base-save {",
        "flex-direction: row;",
    );
    assert!(base_save.contains("align-items: center;"));
    assert!(base_save.contains("gap: 10px;"));
    assert!(APP_JS.contains("function harnessSaveStateText()"));
    assert!(APP_JS.contains("if (!harnessCanWrite()) return '只读模式：底座配置不会保存';"));
    assert!(!APP_JS.contains("只读模式只读模式"));
    assert!(!APP_JS.contains("harness-readonly-note"));
    let base_save_html = APP_JS
        .split("<div class=\"harness-base-save\">")
        .nth(1)
        .expect("base save markup")
        .split("</div>")
        .next()
        .expect("base save markup end");
    assert!(
        base_save_html.find("data-harness-save-state").unwrap()
            < base_save_html.find("data-harness-save${saveDisabled}").unwrap(),
        "save state text must sit left of the save button"
    );

    // F2：行内信号收敛为席位 / 单一就绪结论 / 实时运行态；旧 refs / strategy / legend 退场。
    let row_body = APP_JS
        .split("function harnessRowHtml(item, index, seats, canWrite) {")
        .nth(1)
        .expect("harnessRowHtml body")
        .split("function harnessChangeElement(change)")
        .next()
        .expect("harnessRowHtml end");
    for needle in [
        "const unassigned = refs.total === 0;",
        "const unassignedReason = '未加入编队，可展开详情按单席位装配';",
        "harnessReadinessBadgeHtml(item, assembly, refs)",
        "harnessRuntimeBadgeHtml(item, id, refs, assembly)",
        "data-harness-unassigned-hint",
        "data-harness-action=\"preview\"",
        "data-harness-action=\"apply\"",
        "harness-btn-emphasis",
        "ICONS.chevronDown",
    ] {
        assert!(row_body.contains(needle), "compact row contract missing: {needle}");
    }
    for legacy in [
        "harness-row-refs",
        "data-harness-refs",
        "桥接暂不可接单",
        "桥接可接单",
        "客户端已检测",
        "MCP+Skill 已配置",
        "MCP+Skill 未配置",
        "harnessBridgeBadgeHtml('pi_bridge')",
    ] {
        assert!(
            !row_body.contains(legacy),
            "compact row still renders granular badge: {legacy}"
        );
    }
    assert!(APP_JS.contains("data-harness-state=\"readiness\""));
    assert!(APP_JS.contains("data-harness-state=\"client\""));
    assert!(APP_JS.contains("data-harness-state=\"config\""));
    assert!(APP_JS.contains("data-harness-mcp-badge=\"configured\""));
    assert!(APP_JS.contains("data-harness-mcp-badge=\"missing\""));
    assert!(!APP_JS.contains("function harnessProfileStrategyText("));
    assert!(!APP_JS.contains("harnessProfileStrategyText()"));
    assert!(!APP_JS.contains("claimed_harness"));
    assert!(!STYLES_CSS.contains(".harness-row-refs"));
    assert!(!STYLES_CSS.contains(".harness-state-legend"));
    assert!(!APP_CSS.contains(".harness-strategy {"));

    // F3：桌面端四列固定轨宽对齐，移动端回退换行布局。
    let row_main = css_rule_containing(
        APP_CSS,
        ".harness-row-main {",
        "grid-template-columns: 184px 96px minmax(0, 1fr) auto;",
    );
    assert!(row_main.contains("display: grid;"));
    assert!(row_main.contains("align-items: center;"));
    assert!(row_main.contains("gap: 10px;"));
    assert!(!row_main.contains("flex-wrap: wrap;"));
    let app_css_lf = lf_newlines(APP_CSS);
    let mobile_row = css_rule_containing(
        &app_css_lf,
        ".harness-row-main {",
        "flex-wrap: wrap;",
    );
    assert!(mobile_row.contains("display: flex;"));
    assert!(mobile_row.contains("flex-wrap: wrap;"));

    // F4：整个弹窗仅「+ 新增编队」与未保存态的「保存底座配置」用主按钮；未指派行禁用并给出提示。
    let harness_region = APP_JS
        .split("function harnessProfileCardHtml(profile, index, canWrite) {")
        .nth(1)
        .expect("harness profile card")
        .split("async function reprobeHarness(")
        .next()
        .expect("harness region end");
    assert_eq!(
        harness_region.matches("btn--primary").count(),
        2,
        "only +新增编队 and dirty 保存底座配置 may use primary buttons"
    );
    assert!(harness_region.contains(
        "return harnessCanWrite() && harnessRunnerDirty() ? 'btn btn--primary harness-save-btn' : 'btn harness-save-btn';"
    ));
    assert!(harness_region.contains(
        "<button type=\"button\" class=\"btn btn--sm btn--primary\" data-profile-action=\"new\"${readonlyAttrs}>+ 新增编队</button>"
    ));
    assert!(!harness_region.contains("btn btn--sm btn--primary\" data-profile-editor-save"));
    assert!(!harness_region.contains("btn btn--sm btn--primary\" data-harness-action=\"apply"));
    assert!(!harness_region.contains("btn btn--sm btn--primary\" data-harness-action=\"apply-seat"));
    assert!(!harness_region.contains("btn btn--primary harness-confirm"));
    assert!(harness_region.contains("harness-btn-emphasis"));
    assert!(harness_region.contains("const previewDisabled = unassigned ? ' disabled' : '';"));
    assert!(harness_region.contains("const applyDisabled = unassigned || !canWrite ? ' disabled' : '';"));
    let card_action = APP_JS
        .split("async function handleHarnessCardAction(")
        .nth(1)
        .expect("handleHarnessCardAction")
        .split("async function confirmHarnessApply(")
        .next()
        .expect("handleHarnessCardAction end");
    assert!(card_action.contains("if (!seats.length) return;"));
    assert!(!card_action.contains("无法自动装配"));

    // F5/F6：副标题 ≤18 字、无规格墙与路径泄漏、默认徽标精简不重复、托管提示同步新按钮名。
    let profiles_sub = "审阅席 1 + 交付席 1~N";
    let base_sub = "按编队引用生效，保存后应用";
    assert!(profiles_sub.chars().count() <= 18);
    assert!(base_sub.chars().count() <= 18);
    assert!(APP_JS.contains("<p class=\"harness-panel-sub\">审阅席 1 + 交付席 1~N</p>"));
    assert!(APP_JS.contains("<p class=\"harness-panel-sub\">按编队引用生效，保存后应用</p>"));
    assert!(!APP_JS.contains("每套编队 = 1 个审阅席"));
    assert!(!APP_JS.contains("按上方编队引用动态展示"));
    assert!(!APP_JS.contains("双层装配：工作流编队 + 执行端底座"));
    assert!(!APP_JS.contains("PUT /api/harness/profiles"));
    assert!(!APP_JS.contains("保存调用 PUT"));
    assert!(APP_JS.contains("点击本区右上角『保存底座配置』生效"));
    assert!(!APP_JS.contains("顶部「保存席位指派」"));
    assert!(!APP_JS.contains("保存席位指派"));
    assert!(APP_JS.contains("const showDefaultBadge = isDefault && !profile.name.startsWith('默认');"));
    assert!(APP_JS.contains(
        "${showDefaultBadge ? '<span class=\"badge badge--accent\" data-profile-default>默认</span>' : ''}"
    ));
    assert!(!APP_JS.contains("data-profile-default>默认编队</span>"));

    // F7/F10/F11/F16/F17：唯一详情容器、应用内确认弹窗、箭头旋转、嵌套圆角与滚动渐隐。
    assert_eq!(APP_JS.matches("id=\"harness-detail-").count(), 1);
    assert_eq!(APP_JS.matches("class=\"harness-row-detail\"").count(), 1);
    assert_eq!(APP_JS.matches("data-harness-detail=").count(), 1);
    for detail_marker in [
        "function harnessDshDetailHtml(item, seats) {",
        "function harnessPiDetailHtml(item, seats) {",
        "function harnessCodexDetailHtml(item, seats) {",
        "function harnessClaudeDetailHtml(item, seats) {",
        "function harnessGenericDetailHtml(item) {",
    ] {
        let body = APP_JS
            .split(detail_marker)
            .nth(1)
            .unwrap_or_else(|| panic!("missing detail function {detail_marker}"))
            .split("function harness")
            .next()
            .expect("detail body end");
        assert!(
            !body.contains("id=\"harness-detail-"),
            "{detail_marker} still owns a duplicate detail id"
        );
        assert!(
            !body.contains("class=\"harness-row-detail\""),
            "{detail_marker} still owns the detail padding wrapper"
        );
        assert!(
            body.contains("harnessSingleSeatActionsHtml("),
            "{detail_marker} must keep single-seat apply/uninstall actions"
        );
    }
    assert!(!APP_JS.contains("window.confirm"));
    let uninstall_body = APP_JS
        .split("async function uninstallHarness(")
        .nth(1)
        .expect("uninstallHarness")
        .split("async function saveHarnessSeats(")
        .next()
        .expect("uninstallHarness end");
    assert!(uninstall_body.contains("openModal({"));
    assert!(uninstall_body.contains("submitLabel: '确认卸载'"));
    assert!(uninstall_body.contains("submitVariant: 'danger'"));
    let delete_body = APP_JS
        .split("if (action === 'delete') {")
        .nth(1)
        .expect("profile delete branch")
        .split("async function saveHarnessProfileEditor(")
        .next()
        .expect("profile delete end");
    assert!(delete_body.contains("openModal({"));
    assert!(delete_body.contains("submitLabel: '确认删除'"));
    assert!(delete_body.contains("harnessSaveProfiles(next, null,"));
    assert!(APP_JS.contains("${expanded ? '收起' : '详情'}${ICONS.chevronDown}"));
    assert!(!APP_JS.contains("详情 ▾"));
    let toggle_svg = css_rule_containing(
        APP_CSS,
        ".harness-detail-toggle svg {",
        "transition: transform 0.16s ease;",
    );
    assert!(toggle_svg.contains("width: 13px;"));
    let toggle_open = css_rule_containing(
        APP_CSS,
        ".harness-detail-toggle[aria-expanded=\"true\"] svg {",
        "transform: rotate(180deg);",
    );
    assert!(toggle_open.contains("transform: rotate(180deg);"));
    let row_rule = css_rule_containing(APP_CSS, ".harness-row {", "border-radius: var(--radius-sm);");
    assert!(row_rule.contains("overflow: hidden;"));
    let probe_rule = css_rule_containing(APP_CSS, ".harness-dsh,", "border-radius: var(--radius-sm);");
    assert!(probe_rule.contains("background: var(--surface);"));
    let default_card = css_rule_containing(
        STYLES_CSS,
        ".harness-profile-card.is-default {",
        "background: var(--accent-soft);",
    );
    assert!(!default_card.contains("inset 3px"));
    assert!(default_card.contains("border-color: var(--accent-line);"));
    let scroll_fade = css_rule_containing(
        APP_CSS,
        ".harness-body::after {",
        "linear-gradient(to bottom, transparent, var(--surface));",
    );
    assert!(scroll_fade.contains("position: sticky;"));
    assert!(scroll_fade.contains("pointer-events: none;"));
}

#[test]
fn v070_initiative_cards_toolbar_capsule_and_switching_use_profile_snapshots() {
    for needle in [
        "function initiativeProfileBound(initiative)",
        "function initiativeProfileName(initiative)",
        "function initiativeRoutingSummary(initiative)",
        "function initiativeProfileTitle(initiative)",
        "initiative-item-profile${profileBound ? '' : ' is-unbound'}",
        "${esc(initiativeProfileName(initiative))}",
        "initiative-profile-capsule",
        "data-action=\"edit-initiative-profile\"",
        "case 'edit-initiative-profile':",
        "openInitiativeProfileModal(id);",
        "async function openInitiativeProfileModal(initiativeId)",
        "data-initiative-delivery",
        "name: 'profile_id'",
        "payload.profile_id = chosenProfile.id;",
        "payload.delivery_harnesses = delivery;",
        "method: 'PATCH',",
        "api(`/api/initiatives/${initiativeId}`, {",
        "没有需要保存的变更：请选择新的编队或调整交付席覆盖。",
        "async function fetchWorkflowProfiles()",
        "harnessApi('/api/harness/profiles')",
        "selectField({ label: '工作流编队', name: 'profile_id'",
        "payload.profile_id = profileId;",
        "initiative_routing_updated: ['编队路由已更新', 'info'],",
    ] {
        assert!(
            APP_JS.contains(needle),
            "app.js missing v0.7.0 initiative profile routing contract: {needle}"
        );
    }
    let toolbar = APP_JS
        .split("function renderInitiativeToolbar()")
        .nth(1)
        .expect("renderInitiativeToolbar body")
        .split("function usageSeatHtml(")
        .next()
        .expect("renderInitiativeToolbar end");
    assert!(toolbar.contains("initiative-profile-capsule"));
    assert!(toolbar.contains("initiativeProfileTitle(initiative)"));
    let list = APP_JS
        .split("function renderInitiativeList(stats = initiativePackageStats())")
        .nth(1)
        .expect("renderInitiativeList body")
        .split("function wireInitiativeSidebar()")
        .next()
        .expect("renderInitiativeList end");
    assert!(list.contains("initiative-item-profile"));
    assert!(list.contains("initiativeProfileName(initiative)"));

    // 新建需求单弹窗支持选择编队并在建单载荷中携带 profile_id。
    let create_modal = APP_JS
        .split("async function openCreateInitiativeModal()")
        .nth(1)
        .expect("openCreateInitiativeModal body")
        .split("function openAddPackageModal(")
        .next()
        .expect("openCreateInitiativeModal end");
    assert!(create_modal.contains("fetchWorkflowProfiles()"));
    assert!(create_modal.contains("name: 'profile_id'"));
    assert!(create_modal.contains("if (profileId) payload.profile_id = profileId;"));

    // 切换弹窗同时支持「切换编队」与「仅覆盖交付席」两条 PATCH 路径。
    let switch_modal = APP_JS
        .split("async function openInitiativeProfileModal(initiativeId)")
        .nth(1)
        .expect("openInitiativeProfileModal body")
        .split("function confirmCancelInitiative(")
        .next()
        .expect("openInitiativeProfileModal end");
    assert!(switch_modal.contains("if (chosenProfile && profileChanged) payload.profile_id = chosenProfile.id;"));
    assert!(switch_modal.contains("if (deliveriesDiffer) payload.delivery_harnesses = delivery;"));
    assert!(switch_modal.contains("method: 'PATCH'"));
    assert!(switch_modal.contains("await refreshAll();"));

    assert!(APP_CSS.contains(".initiative-item-profile {"));
    assert!(APP_CSS.contains(".initiative-item-profile.is-unbound {"));
    assert!(STYLES_CSS.contains(".initiative-fact.initiative-profile-capsule {"));
    assert!(STYLES_CSS.contains(".profile-delivery-grid {"));
    assert!(STYLES_CSS.contains(".profile-delivery-option {"));
}

// ---------------------------------------------------------------------------
// REQ-SLOP-01 · WP-SLOP-03 · 悬浮小窗 /panel 去装饰与 F1–F33 治理
// ---------------------------------------------------------------------------

#[test]
fn panel_slop_governance_covers_f1_to_f33() {
    for needle in [
        // F1 / F21：首屏一并拉取在途工作包会话链，未取到时显示 —，旧 sessions 不参与计数。
        "const runningIds = new Set();",
        "const seatsPromise = api('/api/harness/seats').catch(() => null);",
        "await refreshSessions();",
        "state.sessionsComplete = complete;",
        "state.sessions = next;",
        "if (!restrict || restrict.has(String(pkg.id))) targets.push({ pkg, id });",
        "Token 水位未取到，显示 —",
    ] {
        assert!(PANEL_JS.contains(needle), "F1/F21 contract missing: {needle}");
    }
    let run_refresh = PANEL_JS
        .split("async function runRefresh(options = {})")
        .nth(1)
        .expect("panel.js runRefresh body")
        .split("function refreshAll(options = {})")
        .next()
        .expect("runRefresh end");
    assert!(run_refresh.contains("await refreshSessions();"));
    assert!(
        !run_refresh.contains("if (state.activeTab === 'running')"),
        "runRefresh must fetch in-flight sessions regardless of active tab"
    );

    // F2 / F32：急停一键即时生效并常驻冻结横幅；恢复运行先弹确认框列明活跃需求单与在途工作包；
    // 单包控制改名「暂停」并配 5 秒可撤销 Toast，与主工作台护栏统一。
    assert!(PANEL_HTML.contains("id=\"control-dialog\""));
    assert!(PANEL_HTML.contains("class=\"top-actions-control\""));
    assert!(PANEL_HTML.contains("id=\"frozen-banner\""));
    assert!(
        PANEL_HTML.find("id=\"more-menu\"").expect("more menu")
            < PANEL_HTML.find("id=\"theme-btn\"").expect("theme btn"),
        "theme toggle should live inside the more menu, away from the emergency stop"
    );
    assert!(PANEL_JS.contains("openControlDialog"));
    assert!(PANEL_JS.contains("handleControlConfirm"));
    assert!(!PANEL_JS.contains("确认全局急停"));
    assert!(PANEL_JS.contains("恢复运行（解除全局急停）"));
    assert!(PANEL_JS.contains("将恢复的活跃需求单："));
    assert!(PANEL_JS.contains("在途工作包：<strong>"));
    assert!(PANEL_JS.contains("并发配置：合计"));
    assert!(PANEL_JS.contains("if (state.status && state.status.globally_paused === true) openControlDialog();"));
    assert!(PANEL_JS.contains("else fire(performGlobalControl(false));"));
    assert!(PANEL_JS.contains("data-action=\"control-confirm\""));
    assert!(PANEL_JS.contains("data-action=\"control-cancel\""));
    assert!(PANEL_JS.contains("renderFrozenBanner"));
    assert!(PANEL_JS.contains("已全局急停：自动流转已冻结"));
    assert!(
        PANEL_JS.contains("toast(paused ? '已恢复全局运行。' : '已全局急停：自动流转已冻结。', paused ? 'success' : 'warn')"),
        "global pause toast must use warn tone while resume stays success"
    );
    assert!(PANEL_JS.contains("const PACKAGE_PAUSE_UNDO_MS = 5000;"));
    assert!(PANEL_JS.contains("actionLabel: '撤销暂停'"));
    assert!(PANEL_JS.contains("duration: PACKAGE_PAUSE_UNDO_MS"));
    assert!(PANEL_JS.contains("function undoPackagePause(packageId, code)"));
    assert!(PANEL_JS.contains("'暂停该工作包（5 秒内可撤销；不是全局急停）'"));
    assert!(PANEL_CSS.contains(".toast-action {"));
    // F6：控制确认弹窗失败时保持打开，在 .dlg-error 里就地展示错误并保留重试。
    assert!(PANEL_JS.contains("showDialogError(errorTarget, message);"));
    let control_confirm = PANEL_JS
        .split("async function handleControlConfirm(trigger)")
        .nth(1)
        .expect("handleControlConfirm body")
        .split("async function performGlobalControl(")
        .next()
        .expect("handleControlConfirm end");
    assert!(control_confirm.contains("ok = await performGlobalControl(true, errorEl);"));
    assert!(control_confirm.contains("setDialogBusy(dialog, false, trigger);"));
    let control_failure_branch = control_confirm
        .split("} else if (dialog.open) {")
        .nth(1)
        .expect("handleControlConfirm failure branch");
    assert!(
        !control_failure_branch.contains("closeDialog(dialog);"),
        "control dialog must stay open when confirm fails"
    );
    assert!(
        css_rule_containing(PANEL_CSS, ".btn {", "min-height: 32px;").contains("min-height: 32px;"),
        "primary/secondary buttons must be at least 32px tall"
    );
    assert!(css_rule_containing(PANEL_CSS, ".btn--stop {", "min-height: 32px;").contains("min-height: 32px;"));
    let control_zone = css_rule_containing(PANEL_CSS, ".top-actions-control {", "border-left:");
    assert!(control_zone.contains("padding-left: 10px;"));
    assert!(control_zone.contains("border-left: 1px solid var(--panel-line);"));
    assert!(PANEL_CSS.contains(".frozen-banner {"));
    assert!(PANEL_CSS.contains(".toast--warn {"));

    // F4：主按钮只保留推荐动作，附一行后果说明；其余动作统一描边，取消工作包移入底部独立危险区。
    assert!(PANEL_JS.contains("function pickPrimaryAction(actions, recommendedAction)"));
    assert!(PANEL_JS.contains("const primaryAction = pickPrimaryAction(actions, recommendedAction);"));
    assert!(PANEL_JS.contains(
        "recommendedAction !== 'CANCEL_WORK_PACKAGE' && recommendedAction !== 'DIRECTIVE'"
    ));
    assert!(!PANEL_JS.contains("const recommended = recommendedAction === action;"));
    assert!(!PANEL_JS.contains("function decisionActionClass"));
    assert!(!PANEL_JS.contains("action === 'UPDATE_BLUEPRINT' || action === 'RESET_RETRIES_AND_CONTINUE'"));
    let card_render = PANEL_JS
        .split("function renderDecisionCard(decision, group)")
        .nth(1)
        .expect("panel.js renderDecisionCard body")
        .split("function decisionSignature(decision, group)")
        .next()
        .expect("renderDecisionCard end");
    assert!(card_render.contains("dec-actions--secondary"));
    assert!(card_render.contains("class=\"dec-primary-action\""));
    assert!(card_render.contains("class=\"dec-consequence\""));
    assert!(card_render.contains("class=\"dec-danger-zone\""));
    assert_eq!(
        card_render.matches("btn--primary is-recommended").count(),
        1,
        "decision card must render exactly one primary recommended action"
    );
    assert!(
        card_render.find("class=\"dec-primary-action\"").expect("primary zone")
            < card_render.find("data-action=\"resolve-next\"").expect("next control"),
        "single primary action with consequence must come before secondary alternatives"
    );
    assert!(card_render.contains("actions.includes('CANCEL_WORK_PACKAGE')"));
    assert!(
        card_render.find("if (actions.includes('CANCEL_WORK_PACKAGE'))").expect("secondary zone")
            > card_render.find("data-action=\"resolve-next\"").expect("next button"),
        "cancel work package must sit in the danger zone after the main action row"
    );

    // F4：human_brief 三问层级提至 13/14px，为什么需要你拍板加粗置顶，省略默认占位句，标题不重复包名。
    assert!(css_rule_containing(PANEL_CSS, ".dec-brief {", "font-size: var(--fs-13);").contains("line-height: 1.55;"));
    assert!(css_rule_containing(PANEL_CSS, ".dec-brief-why {", "font-size: var(--fs-14);").contains("font-weight: 700;"));
    assert!(css_rule_containing(PANEL_CSS, ".dec-option-effect {", "font-size: var(--fs-12);").contains("font-size: var(--fs-12);"));
    assert!(PANEL_JS.contains("class=\"dec-brief-why\""));
    let why_at = card_render.find("为什么需要你拍板").expect("why_human");
    let what_at = card_render.find("发生了什么").expect("summary");
    let impact_at = card_render.find("影响范围").expect("impact");
    assert!(why_at < what_at && what_at < impact_at, "why_human must be rendered first and bold");
    assert!(card_render.contains("<h3 class=\"dec-title\""));
    assert!(!PANEL_JS.contains("const title = pkgTitle || fallbackCode"));
    for placeholder in [
        "未说明影响范围。",
        "需要主人确认后才能继续。",
        "未提供阻塞背景。",
        "审阅席尚未给出建议。",
        "系统尚未给出提示。",
        "未提供备选方案与后果说明。",
    ] {
        assert!(!PANEL_JS.contains(placeholder), "F4 placeholder must be omitted: {placeholder}");
    }

    // F5 / F26：未配置 0 连接中性灰，仅已配置交付席离线标红；无变化不重写 aria-live DOM，每端有 aria-label。
    for needle in [
        "function bridgeEndState(end, summary)",
        "function renderPanelBridgeCluster()",
        "if (state.panelBridgeSig === sig) return;",
        "else if (configured) kind = 'offline';",
        "else kind = 'unconfigured';",
        "未启用为交付席，当前 0 个连接",
        "已配置为交付席，当前 0 个连接",
        "node.setAttribute('aria-label', bridgeEndAriaLabel(end, st));",
    ] {
        assert!(PANEL_JS.contains(needle), "F5/F26 contract missing: {needle}");
    }
    // F11：面板独立渲染桥接区，不再靠 Object.defineProperty 冻结 app.js 的写入。
    assert!(!PANEL_JS.contains("Object.defineProperty(cluster"));
    assert!(!PANEL_JS.contains("shieldBridgeClusterFromLegacyTakeover"));
    assert!(PANEL_CSS.contains(".panel-bridge-end--unconfigured"));
    assert!(PANEL_CSS.contains(".panel-bridge-end--offline"));
    assert!(PANEL_HTML.contains("id=\"panel-bridge-cluster\""));
    assert!(PANEL_JS.contains("renderBridgeBadge();"));
    assert!(PANEL_JS.contains("renderSseTooltip();"));

    // F6 / F20：按 decision key 差量渲染，聚焦卡跳过重绘，保存恢复焦点/光标/details，草稿入 sessionStorage。
    for needle in [
        "DRAFT_STORAGE_KEY = 'agent-hub-panel-drafts'",
        "sessionStorage.setItem(DRAFT_STORAGE_KEY",
        "updatedAt: Date.now()",
        "function loadDrafts()",
        "function writeDraftStore()",
        "已恢复 ${esc(formatClock(meta.updatedAt))} 保存的批注草稿（未提交）",
        "已被他端处理",
        "function decisionSignature(decision, group)",
        "if (card && card.dataset.renderSig === sig)",
        "else if (card && focusedInside && !forceKeys.has(key))",
        "function captureFocusSnapshot()",
        "function restoreFocusSnapshot(snap)",
        "target.setSelectionRange(snap.selectionStart, snap.selectionEnd);",
        "state.rawEvidenceOpen.add(key);",
        "function reconcileDecisionCards(container, decisions, group, forceKeys)",
        "function applyCardOpenState(card, decision)",
    ] {
        assert!(PANEL_JS.contains(needle), "F6/F20 contract missing: {needle}");
    }
    assert!(PANEL_HTML.contains("id=\"decision-notices\""));

    // F7 / F9 / F31：在途工作包分组、待裁决主计数只数人类待拍板（审阅席留次级灰标）、加载期显示 … 与 spinner。
    assert!(PANEL_HTML.contains("data-tab=\"running\">在途工作包</button>"));
    assert!(PANEL_HTML.contains("<span id=\"tab-decisions-count\" class=\"tab-count\">…</span>"));
    assert!(PANEL_HTML.contains("id=\"tab-decisions-architect\""));
    for needle in [
        "正在跑",
        "等待依赖或待开发",
        "已暂停或待裁决",
        "archEl.textContent = `审阅席 ${formatNumber(architect)}`;",
        "countEl.textContent = known ? formatNumber(human) : '…';",
        "const known = human !== null;",
        "const hasArchitect = architect !== null && architect > 0;",
        "const urgent = human !== null && human > 0;",
        "empty-state--loading",
        "class=\"spinner\"",
        "正在读取…",
    ] {
        assert!(PANEL_JS.contains(needle), "F7/F9/F31 contract missing: {needle}");
    }
    assert!(PANEL_CSS.contains(".empty-state--loading"));
    assert!(PANEL_CSS.contains(".spinner"));
    assert!(PANEL_JS.contains("if (state.activeTab === 'running') {"));
    assert!(PANEL_JS.contains("else if (state.activeTab === 'running')"));
    // F3：主卡和 Tab 主计数同口径；「需要关注」只独立展示临近轮转（Token ≥75%），不叠加待拍板、不被会话拉取失败抹成 —。
    assert!(PANEL_HTML.contains("<span class=\"attention-label\">需要关注</span>"));
    assert!(PANEL_JS.contains("attentionNote.textContent = '临近轮转（Token ≥75%）';"));
    assert!(PANEL_JS.contains("attentionNote.textContent = '临近轮转（Token ≥75%）· Token 水位未取到，显示 —';"));
    assert!(!PANEL_JS.contains("attention.openDecisions + attention.near"));
    assert!(!PANEL_JS.contains("待拍板 OPEN 数量 +"));
    assert!(PANEL_JS.contains("const attention = attentionSnapshot();"));

    // F8 / F10 / F18 / F28 / F29 / F30：去装饰、主角位、口径一致、容量格、页脚精简。
    assert!(!PANEL_CSS.contains("radial-gradient"));
    assert!(!PANEL_CSS.contains(".stat-card::after"));
    assert!(!PANEL_CSS.contains(".stat-card--attention::after"));
    assert!(PANEL_CSS.contains(".slot-cells {"));
    assert!(PANEL_CSS.contains(".slot-cell.is-lit"));
    assert!(PANEL_CSS.contains(".stat-hero.is-urgent"));
    assert!(PANEL_HTML.contains("id=\"stat-hero\""));
    assert!(PANEL_HTML.contains("id=\"stat-slots-cells\""));
    assert!(PANEL_HTML.contains("id=\"stat-open-initiatives\""));
    assert_eq!(PANEL_HTML.matches("<span class=\"slot-cell\" aria-hidden=\"true\"></span>").count(), 4);
    assert!(PANEL_HTML.contains("未结需求单"));
    // F1：紧急主卡改用警示红令牌并改为可点击 / 可键盘激活的 <button>，待拍板 >0 时直达待裁决 Tab。
    assert!(PANEL_HTML.contains(
        "<button id=\"stat-hero\" class=\"stat-hero\" type=\"button\" data-action=\"hero-decisions\""
    ));
    let urgent_rule = css_rule_containing(PANEL_CSS, ".stat-hero.is-urgent {", "background: var(--panel-danger-soft);");
    assert!(urgent_rule.contains("border-color: var(--panel-danger-line);"));
    assert!(urgent_rule.contains("background: var(--panel-danger-soft);"));
    assert!(
        css_rule_containing(PANEL_CSS, ".stat-hero.is-urgent .stat-value--hero {", "color: var(--panel-danger);")
            .contains("color: var(--panel-danger);")
    );
    assert!(
        css_rule_containing(PANEL_CSS, ".stat-hero.is-urgent .stat-hero-note {", "color: var(--panel-danger);")
            .contains("color: var(--panel-danger);")
    );
    assert!(PANEL_JS.contains("case 'hero-decisions':"));
    assert!(PANEL_JS.contains("switchTab('decisions', true);"));
    assert!(PANEL_JS.contains("hero.setAttribute('aria-label', urgent"));
    for needle in [
        "等你看 ${human === null ? '—' : formatNumber(human)} · 审阅席在处理 ${architect === null ? '—' : formatNumber(architect)}",
        "正在跑 ${formatNumber(runningCount)} 个 · 最多 ${formatNumber(capacity)} 个",
        "进行中 ${formatNumber(activeCount)} 个 · 已急停 ${formatNumber(pausedCount)} 个",
        "Math.ceil((Math.min(occupied, capacity) / capacity) * 4)",
        "hero.classList.toggle('is-urgent', human !== null && human > 0);",
        "hostEl.textContent = short;",
        "if (location.port) short = `:${location.port}`;",
        "modeEl.hidden = !attached;",
        "quitBtn.hidden = !hasIpc;",
    ] {
        assert!(PANEL_JS.contains(needle), "F8/F10/F18/F30 contract missing: {needle}");
    }
    let foot_addr = css_rule_containing(PANEL_CSS, ".foot-addr {", "font-family: var(--font-mono);");
    assert!(!foot_addr.contains("text-overflow: ellipsis"), "F30 footer address must not be truncated with ellipsis");
    assert!(PANEL_HTML.contains("<span id=\"service-mode\" class=\"foot-mode\" hidden>附着模式</span>"));
    // F7：使用指南与退出收入顶栏更多菜单，420px 底栏只留地址与两个主入口并保持单行。
    assert!(PANEL_HTML.contains(
        "<button id=\"quit-btn\" class=\"menu-item\" type=\"button\" role=\"menuitem\" data-action=\"quit\" title=\"退出桌面端\" hidden>退出</button>"
    ));
    assert!(PANEL_HTML.contains(
        "<a id=\"guide-link\" class=\"menu-item\" href=\"/guide\" target=\"_blank\" rel=\"noopener\" role=\"menuitem\""
    ));
    let more_menu_at = PANEL_HTML.find("id=\"more-menu\"").expect("more menu");
    assert!(more_menu_at < PANEL_HTML.find("id=\"guide-link\"").expect("guide link"));
    assert!(more_menu_at < PANEL_HTML.find("id=\"quit-btn\"").expect("quit btn"));
    let foot_html = PANEL_HTML
        .split("<footer class=\"panel-foot\">")
        .nth(1)
        .expect("panel footer")
        .split("</footer>")
        .next()
        .expect("panel footer end");
    assert!(!foot_html.contains("id=\"guide-link\"") && !foot_html.contains("id=\"quit-btn\""));
    assert!(!foot_html.contains("foot-link"));
    assert!(css_rule_containing(PANEL_CSS, ".panel-foot {", "flex-wrap: nowrap;").contains("flex-wrap: nowrap;"));
    assert!(css_rule_containing(PANEL_CSS, ".foot-actions {", "flex-wrap: nowrap;").contains("flex-wrap: nowrap;"));
    // F8：Tab 与主内容区左右内边距一致；F9：桥接胶囊上下内边距 3px；F10：外壳不再裁切弹出层。
    assert!(css_rule_containing(PANEL_CSS, ".panel-tabs {", "padding: 0 10px;").contains("padding: 0 10px;"));
    assert!(css_rule_containing(PANEL_CSS, ".panel-main {", "padding: 8px 10px 12px;").contains("padding: 8px 10px 12px;"));
    assert!(css_rule_containing(PANEL_CSS, ".panel-bridge-end {", "padding: 3px 6px;").contains("padding: 3px 6px;"));
    let shell_rule = css_rule_containing(PANEL_CSS, ".panel-shell {", "overflow: visible;");
    assert!(shell_rule.contains("overflow: visible;") && !shell_rule.contains("overflow: hidden;"));
    assert!(css_rule_containing(PANEL_CSS, ".panel-top {", "border-radius: var(--radius-lg) var(--radius-lg) 0 0;").contains("border-radius:"));
    assert!(css_rule_containing(PANEL_CSS, ".panel-foot {", "border-radius: 0 0 var(--radius-lg) var(--radius-lg);").contains("border-radius:"));

    // F11 / F12 / F13 / F14：动作尺寸与次级区、inline 错误重试、需求单深链、只读横幅态。
    assert!(css_rule_containing(PANEL_CSS, ".dec-actions {", "gap: 8px;").contains("gap: 8px;"));
    assert!(css_rule_containing(PANEL_CSS, ".link-btn {", "min-height: 32px;").contains("min-height: 32px;"));
    for needle in [
        "function inlineErrorHtml(key)",
        "data-action=\"retry-op\"",
        "async function retryInline(key)",
        "function renderGlobalError()",
        "fillInlineErrorContainer($('#global-error'), GLOBAL_ERROR_KEY);",
        "function handleOpenInitiativeMain(trigger)",
        "handleOpenMain(`/?initiative=${encodeURIComponent(String(id))}`);",
        "data-action=\"open-initiative-main\"",
        "function markReadOnly(error)",
        "function syncReadOnlyControls()",
        "只读模式：登录凭证已失效（HTTP 401）",
        "只读模式：当前账号没有写操作权限（HTTP 403）",
        "const ERROR_CODE_HUMAN = {",
        "function humanErrorMessage(error)",
        "id=\"readonly-banner\"",
        "emptyHtml('error', '暂时没有数据', '请按顶部横幅提示重试。')",
    ] {
        assert!(
            PANEL_JS.contains(needle) || PANEL_HTML.contains(needle),
            "F11/F12/F13/F14 contract missing: {needle}"
        );
    }
    assert!(PANEL_CSS.contains(".inline-error"));
    assert!(PANEL_CSS.contains(".readonly-banner {"));
    assert_eq!(PANEL_JS.matches("emptyHtml('error', '暂时没有数据', '请按顶部横幅提示重试。')").count(), 3);
    assert!(PANEL_HTML.contains("id=\"readonly-banner\""));

    // F15 / F16 / F17 / F25：只显示中文状态名、系统状态行合并、去掉副标题、空收件箱不渲染红头。
    assert!(!PANEL_JS.contains("badge-code"));
    assert!(!PANEL_JS.contains("kind-code"));
    assert!(!PANEL_CSS.contains("opacity: 0.78"));
    assert!(!PANEL_CSS.contains("opacity: 0.8;"));
    assert!(PANEL_JS.contains("title=\"状态码：${esc(rawStatus || 'UNKNOWN')}\""));
    assert!(PANEL_JS.contains("title=\"状态码：${esc(raw || 'UNKNOWN')}\""));
    assert!(PANEL_HTML.contains("class=\"system-status bridge-strip bridge-strip--quad\""));
    assert!(!PANEL_HTML.contains("brand-sub"));
    assert!(!PANEL_CSS.contains(".brand-sub"));
    assert!(PANEL_CSS.contains(".system-status {"));
    assert!(PANEL_JS.contains("humanGroup.hidden = !showHuman;"));
    assert!(PANEL_JS.contains("architectGroup.hidden = !showArchitect;"));
    assert!(PANEL_JS.contains("待裁决收件箱为空，无需主人介入。"));
    assert!(PANEL_JS.contains("审阅席当前没有待处置的技术事项。"));
    assert!(PANEL_CSS.contains(".dec-empty-line"));

    // F19：SSE 断线过期横幅 + 重试；不支持 SSE 时 30 秒轮询兜底。
    for needle in [
        "STALE_AFTER_MS = 20000",
        "POLL_FALLBACK_MS = 30000",
        "function noteSseDisconnected()",
        "function markStale()",
        "function renderStaleBanner()",
        "数据可能过期（显示 ${when} 的数据）",
        "function retrySse()",
        "function startPollingFallback()",
        "setInterval(() => {",
        "setConnection('polling', '30 秒轮询');",
    ] {
        assert!(PANEL_JS.contains(needle), "F19 contract missing: {needle}");
    }
    assert!(PANEL_HTML.contains("id=\"stale-banner\""));
    assert!(PANEL_HTML.contains("data-action=\"retry-sse\""));
    assert!(PANEL_CSS.contains(".stale-banner {"));

    // F22 / F23 / F24：可聚焦帮助 popover 与 /guide 链接、A/D/R/C 快捷键、同意并下一条、筛选与自动聚焦播报。
    assert!(PANEL_HTML.contains("id=\"help-popover\""));
    assert!(PANEL_HTML.contains("class=\"help-popover\" role=\"dialog\" aria-labelledby=\"help-title\" tabindex=\"-1\" hidden"));
    assert!(PANEL_HTML.contains(
        "<a id=\"guide-link\" class=\"menu-item\" href=\"/guide\" target=\"_blank\" rel=\"noopener\" role=\"menuitem\""
    ));
    assert!(PANEL_HTML.contains("class=\"help-link\" href=\"/guide\""));
    assert!(PANEL_HTML.contains("id=\"dec-filter-tier\""));
    assert!(PANEL_HTML.contains("id=\"dec-filter-kind\""));
    assert!(PANEL_HTML.contains("id=\"panel-announcer\" class=\"sr-only\" role=\"status\""));
    for needle in [
        "function toggleHelp()",
        "function handleGlobalKeydown(event)",
        "event.key === '?'",
        "A: 'ACCEPT_ADVICE'",
        "D: 'DIRECTIVE'",
        "R: 'RESET_RETRIES_AND_CONTINUE'",
        "C: 'CANCEL_WORK_PACKAGE'",
        "aria-keyshortcuts",
        "同意并下一条",
        "data-action=\"resolve-next\"",
        "decision-filter-tier",
        "decision-filter-kind",
        "function announceRemaining(prefix)",
        "function focusNextDecision(orderBefore, resolvedKey)",
        "剩余 ${formatNumber(remaining)} 条待拍板。",
        "openConfirmDialog(decision, action, comment, options)",
    ] {
        assert!(PANEL_JS.contains(needle), "F22/F23/F24 contract missing: {needle}");
    }
    assert!(PANEL_CSS.contains(".help-popover {"));
    assert!(PANEL_CSS.contains(".dec-filters {"));
    assert!(PANEL_CSS.contains(".filter-select {"));
    // F7：裁决总数 ≤1 且未启用筛选时自动隐藏筛选条；一旦启用筛选仍保留以便重置。
    assert!(PANEL_JS.contains("const filtersEl = $('.dec-filters');"));
    assert!(PANEL_JS.contains("filtersEl.hidden = (totalHuman + totalArchitect) <= 1 && !filtered;"));
}

// ---------------------------------------------------------------------------
// REQ-POLISH-01 · WP-POLISH-03 · 悬浮小窗 /panel F1–F11 收口与独立化
// ---------------------------------------------------------------------------

#[test]
fn panel_polish_03_closes_eleven_findings_and_drops_dashboard_assets() {
    // F1：紧急主卡改用警示红令牌，并改为可点击 / 可键盘激活的 <button> 直达待裁决 Tab。
    assert!(PANEL_HTML.contains(
        "<button id=\"stat-hero\" class=\"stat-hero\" type=\"button\" data-action=\"hero-decisions\""
    ));
    assert!(PANEL_CSS.contains(".stat-hero.is-urgent {"));
    assert!(PANEL_CSS.contains(".stat-hero.is-urgent .stat-value--hero {"));
    assert!(PANEL_JS.contains("case 'hero-decisions':"));
    assert!(PANEL_JS.contains("switchTab('decisions', true);"));
    assert!(PANEL_JS.contains("hero.setAttribute('aria-label', urgent"));

    // F2：全局急停一键即时生效，恢复运行先确认，单包控制改名「暂停」并配 5 秒撤销 Toast。
    assert!(PANEL_HTML.contains("title=\"立即冻结全部自动流转（单击即生效）\""));
    assert!(!PANEL_JS.contains("确认全局急停"));
    assert!(PANEL_JS.contains("if (state.status && state.status.globally_paused === true) openControlDialog();"));
    assert!(PANEL_JS.contains("else fire(performGlobalControl(false));"));
    assert!(PANEL_JS.contains("恢复运行（解除全局急停）"));
    assert!(PANEL_JS.contains("将恢复的活跃需求单："));
    assert!(PANEL_JS.contains("在途工作包：<strong>"));
    assert!(PANEL_JS.contains("并发配置：合计"));
    assert!(PANEL_JS.contains("PACKAGE_PAUSE_UNDO_MS = 5000"));
    assert!(PANEL_JS.contains("const controlLabel = isPaused ? '恢复' : '暂停';"));
    assert!(PANEL_JS.contains("actionLabel: '撤销暂停'"));
    assert!(PANEL_JS.contains("'暂停该工作包（5 秒内可撤销；不是全局急停）'"));
    assert!(PANEL_CSS.contains(".toast-action {"));

    // F3：主卡与 Tab 主计数只数人类待拍板（审阅席留次级灰标），需要关注只统计临近轮转。
    assert!(PANEL_JS.contains("countEl.textContent = known ? formatNumber(human) : '…';"));
    assert!(PANEL_JS.contains("archEl.textContent = `审阅席 ${formatNumber(architect)}`;"));
    assert!(PANEL_JS.contains("if (!state.loadedOnce || !attention.nearKnown) attentionEl.textContent = '—';"));
    assert!(PANEL_JS.contains("else attentionEl.textContent = formatNumber(attention.near);"));
    assert!(PANEL_JS.contains("attentionNote.textContent = '临近轮转（Token ≥75%）';"));
    assert!(!PANEL_JS.contains("attention.openDecisions + attention.near"));
    assert!(PANEL_HTML.contains("需要关注"));

    // F4：单一推荐主按钮 + 一行后果说明，指令批示保持次级，取消工作包移入底部独立危险区。
    assert!(PANEL_JS.contains("function pickPrimaryAction(actions, recommendedAction)"));
    assert!(PANEL_JS.contains("class=\"btn btn--sm btn--primary is-recommended\" data-action=\"resolve\""));
    assert!(PANEL_JS.contains("class=\"dec-consequence\">后果："));
    assert!(PANEL_JS.contains("if (action === primaryAction || action === 'CANCEL_WORK_PACKAGE') continue;"));
    assert!(PANEL_JS.contains("class=\"dec-danger-zone\" data-role=\"danger-zone\""));
    assert!(PANEL_CSS.contains(".dec-primary-action {"));
    assert!(PANEL_CSS.contains(".dec-consequence {"));
    assert!(PANEL_CSS.contains(".dec-danger-zone {"));

    // F5：可见文案清理内部枚举，统一「待主人拍板」「返工熔断」。
    assert!(!PANEL_HTML.contains("raw_evidence"));
    assert!(!PANEL_HTML.contains("owner_tier"));
    assert!(!PANEL_HTML.contains("反复返工"));
    assert!(!PANEL_JS.contains("原始证据 raw_evidence"));
    assert!(!PANEL_JS.contains("owner_tier="));
    assert!(!PANEL_JS.contains("待主人拍板 = owner_tier"));
    assert!(!PANEL_JS.contains("条 OPEN"));
    assert!(!PANEL_JS.contains("反复返工熔断"));
    assert!(!PANEL_JS.contains("转为 CANCELLED"));
    assert!(PANEL_HTML.contains("<option value=\"REWORK_BREAKER\">返工熔断</option>"));
    assert!(PANEL_JS.contains("REWORK_BREAKER: '返工熔断',"));
    assert!(PANEL_JS.contains("<summary>原始证据</summary>"));
    assert!(PANEL_JS.contains("取消后工作包将标记为已取消"));

    // F6：控制确认失败不自动关窗，错误与重试留在弹窗内。
    let control_confirm = PANEL_JS
        .split("async function handleControlConfirm(trigger)")
        .nth(1)
        .expect("handleControlConfirm body")
        .split("async function performGlobalControl(")
        .next()
        .expect("handleControlConfirm end");
    assert!(control_confirm.contains("const errorEl = dialog.querySelector('[data-role=\"dialog-error\"]');"));
    assert!(control_confirm.contains("ok = await performGlobalControl(true, errorEl);"));
    assert!(control_confirm.contains("setDialogBusy(dialog, false, trigger);"));
    assert!(!control_confirm
        .split("} else if (dialog.open) {")
        .nth(1)
        .expect("failure branch")
        .contains("closeDialog(dialog);"));
    assert!(PANEL_JS.contains("if (errorTarget) showDialogError(errorTarget, message);"));
    assert!(PANEL_JS.contains(
        "data-role=\"dialog-error\" role=\"alert\" hidden><span data-role=\"dialog-error-text\"></span><button type=\"button\" class=\"btn btn--xs\" data-action=\"control-confirm\">重试</button>"
    ));

    // F7：≤1 条且未筛选隐藏筛选条；使用指南与退出收进更多菜单，420px 底栏保持单行。
    assert!(PANEL_JS.contains("filtersEl.hidden = (totalHuman + totalArchitect) <= 1 && !filtered;"));
    let menu_at = PANEL_HTML.find("id=\"more-menu\"").expect("more menu");
    let menu_end = PANEL_HTML
        .find("id=\"global-control\"")
        .expect("global control follows more menu");
    assert!(menu_at < menu_end);
    let menu_region = &PANEL_HTML[menu_at..menu_end];
    assert!(menu_region.contains("id=\"refresh-btn\""));
    assert!(menu_region.contains("id=\"theme-btn\""));
    assert!(menu_region.contains("id=\"guide-link\""));
    assert!(menu_region.contains("id=\"quit-btn\""));
    assert!(css_rule_containing(PANEL_CSS, ".menu-item {", "text-decoration: none;")
        .contains("text-decoration: none;"));
    assert!(!PANEL_CSS.contains(".foot-link {"));
    let footer = PANEL_HTML
        .split("<footer class=\"panel-foot\">")
        .nth(1)
        .expect("panel footer")
        .split("</footer>")
        .next()
        .expect("panel footer end");
    assert!(!footer.contains("guide-link") && !footer.contains("quit-btn"));
    assert!(css_rule_containing(PANEL_CSS, ".panel-foot {", "flex-wrap: nowrap;").contains("flex-wrap: nowrap;"));
    assert!(css_rule_containing(PANEL_CSS, ".foot-actions {", "flex-wrap: nowrap;").contains("flex-wrap: nowrap;"));

    // F8 / F9：Tab 与主内容左右内边距一致消除 2px 错位；桥接胶囊上下内边距扩到 3px。
    assert!(css_rule_containing(PANEL_CSS, ".panel-tabs {", "padding: 0 10px;").contains("padding: 0 10px;"));
    assert!(css_rule_containing(PANEL_CSS, ".panel-main {", "padding: 8px 10px 12px;").contains("padding: 8px 10px 12px;"));
    assert!(css_rule_containing(PANEL_CSS, ".panel-bridge-end {", "padding: 3px 6px;").contains("padding: 3px 6px;"));

    // F10：外壳不再 overflow:hidden，圆角裁切移到上下栏，弹出层不被裁切。
    let shell = css_rule_containing(PANEL_CSS, ".panel-shell {", "overflow: visible;");
    assert!(shell.contains("overflow: visible;") && !shell.contains("overflow: hidden;"));
    assert!(
        css_rule_containing(PANEL_CSS, ".panel-top {", "border-radius: var(--radius-lg) var(--radius-lg) 0 0;")
            .contains("border-radius: var(--radius-lg) var(--radius-lg) 0 0;")
    );
    assert!(
        css_rule_containing(PANEL_CSS, ".panel-foot {", "border-radius: 0 0 var(--radius-lg) var(--radius-lg);")
            .contains("border-radius: 0 0 var(--radius-lg) var(--radius-lg);")
    );

    // F11：独立加载，无 app.js/styles.css 引用、无抢占补丁；旧兜底元素保留并由 panel.css 隐藏。
    assert!(!PANEL_HTML.contains("/assets/app.js") && !PANEL_HTML.contains("/assets/styles.css"));
    assert!(!PANEL_JS.contains("__AH_PANEL_BRIDGE_OWNER__"));
    assert!(!PANEL_JS.contains("Object.defineProperty(cluster"));
    assert!(!PANEL_JS.contains("shieldBridgeClusterFromLegacyTakeover"));
    assert!(PANEL_CSS.contains(".bridge-strip--quad #bridge-badge"));
    assert!(PANEL_HTML.contains("id=\"bridge-badge\""));
    assert!(PANEL_CSS.contains(".toast-action {"));
    assert!(PANEL_CSS.contains(".dlg-list {"));
}

// ---------------------------------------------------------------------------
// REQ-SLOP-01 / WP-SLOP-02 · 主工作台 P1/P2 功能缺陷、人话文案与 SSE 稳健性
// ---------------------------------------------------------------------------

#[test]
fn slop02_main_workbench_fixes_human_copy_safety_and_sse_resilience_contracts() {
    // F1：选中需求单工具条的待裁决胶囊只统计当前需求单的 OPEN 裁决并区分 human / architect。
    for needle in [
        "const relevantDecisions = state.decisions.filter((decision) => {",
        "const humanDecisionCount = relevantDecisions.filter((decision) => decisionTier(decision) === 'HUMAN').length;",
        "const architectDecisionCount = relevantDecisions.filter((decision) => decisionTier(decision) === 'ARCHITECT').length;",
        "const decisionTone = decisionCount === 0 ? 'clear' : (humanDecisionCount > 0 ? 'alert' : 'warn');",
        "? '0 待裁决'",
        "待主人拍板 ${formatNumber(humanDecisionCount)} · 审阅席处置中 ${formatNumber(architectDecisionCount)}",
        "data-human-count=\"${humanDecisionCount}\"",
        "data-architect-count=\"${architectDecisionCount}\"",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F1 toolbar decision capsule missing contract: {needle}"
        );
    }
    let toolbar = APP_JS
        .split("function renderInitiativeToolbar()")
        .nth(1)
        .expect("renderInitiativeToolbar body")
        .split("function usageSeatHtml(")
        .next()
        .expect("renderInitiativeToolbar end");
    assert!(
        !toolbar.contains("const decisionCount = state.decisions.length;")
            && !toolbar.contains("state.decisions.some((d) => decisionTier(d) === 'HUMAN')"),
        "toolbar decision capsule must not mix in global OPEN decisions"
    );

    // F2：工作包显示「已合入集成分支」，需求单收口后按真实 Git 状态区分「已合入主干」/「已收口 · 待合入主干」/「已收口」。
    for needle in [
        "DONE: '已合入集成分支'",
        "COMPLETED: '已收口'",
        "integration: '已合入集成分支'",
        "pending: '已收口 · 待合入主干'",
        "main: '已合入主干'",
        "closed: '已收口'",
        "function initiativeMainMergeStatus(initiative)",
        "function initiativeStatusBadge(initiative)",
        "data-main-merge=\"merged\"",
        "data-main-merge=\"pending\"",
        "data-main-merge=\"unknown\"",
        "const mergedToMain = Boolean(initiative && initiativeMainMergeStatus(initiative) === 'merged');",
        "const statusText = cancelled ? '已取消' : (mergedToMain ? MERGE_STATE_LABELS.main : MERGE_STATE_LABELS.integration);",
        "收口不会自动把集成分支合入主干（main），需主人本地验收后手动合入",
        "检测到合入后自动变为「${esc(MERGE_STATE_LABELS.main)}」",
        "<span class=\"done-state${cancelled ? ' is-cancelled' : (mergedToMain ? ' is-merged' : '')}\"",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F2 completion copy missing contract: {needle}"
        );
    }
    assert!(!APP_JS.contains("DONE: '已完成'"), "DONE must not be labelled 已完成");
    assert!(!APP_JS.contains("待主人合入主干"), "stale hard-coded 待主人合入主干 label must be removed");
    assert!(
        INDEX_HTML.contains("已合入集成分支") && INDEX_HTML.contains("已合入主干"),
        "index help reference must explain integration-branch merge vs main merge"
    );

    // F3：采纳模态标题与按钮动态使用 adviceLabelFor()，不把系统提示冒充成审阅席建议。
    for needle in [
        "function adviceLabelFor(decision)",
        "title: `采纳${adviceLabel}`",
        "submitLabel: `确认采纳${adviceLabel}`",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F3 advice label contract missing: {needle}"
        );
    }
    assert!(
        !APP_JS.contains("title: '采纳审阅席建议'"),
        "F3 ACCEPT_ADVICE modal title must not be hard-coded"
    );

    // F4：默认只显示中文业务名，枚举码与内部字段名收进可复制的「技术信息」折叠区。
    for needle in [
        "function renderTechInfoDetails(text, label = '技术信息')",
        "<details class=\"decision-raw\">",
        "raw_evidence:",
        "owner_tier: ${decision.owner_tier || tier}",
        "verify_cmd: ${pkg.verify_cmd || 'null'}",
        "scope:",
        "non_goals:",
        "项目仓库地址 repo_path:",
        "decision-tech-copy",
        "data-owner-tier=\"${tier}\"",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F4 human-view technical-info contract missing: {needle}"
        );
    }
    for legacy in [
        "原始证据 raw_evidence",
        "改动边界 scope",
        "禁止触碰 non_goals",
        "<span class=\"field-label\">验收命令 verify_cmd</span>",
        "owner_tier=${esc(payload.owner_tier)}",
        "原始证据 raw_evidence</summary>",
    ] {
        assert!(
            !APP_JS.contains(legacy),
            "F4 internal field name still leaks into visible copy: {legacy}"
        );
    }
    assert!(
        !INDEX_HTML.contains("class=\"kind-code\">HUMAN") && !INDEX_HTML.contains("class=\"kind-code\">ARCHITECT"),
        "index inbox group heads must not print raw enum codes by default"
    );

    // F5：毫秒数格式化为可读中文时长，原始毫秒只留在技术信息。
    for needle in [
        "function formatHumanDuration(milliseconds)",
        "function humanizeDurations(value)",
        "return `约 ${parts.join(' ')}`;",
        "const background = humanizeDurations(rawBackground);",
        "`background: ${rawBackground}`",
        "`options: ${JSON.stringify(Array.isArray(decision.options) ? decision.options : [])}`",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F5 duration formatting contract missing: {needle}"
        );
    }

    // F6：备选方案与动作按钮一一对应并带后果说明，推荐动作在未接管时可见但禁用。
    for needle in [
        "function inferActionForOption(optionText, actions, usedActions)",
        "function decisionActionButtonHtml(action, decision, context)",
        "function renderDecisionPlan(decision, brief, context)",
        "const consequenceFor = (action, effectText) => (",
        "data-option-action=\"${esc(action)}\"",
        "const disabled = !context.actionsEnabled;",
        "const actionsEnabled = tier !== 'ARCHITECT' || takeover;",
        "data-recommended=\"true\"",
        "recommendedAction === action",
        "该备选方案没有直接对应的批复动作",
        "下方动作当前仅预览、不可执行",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F6 decision option/action mapping contract missing: {needle}"
        );
    }

    // F7：单包急停改为「暂停」danger 语义，暂停后提供 5 秒可撤销 Toast。
    for needle in [
        "WORK_PACKAGE_PAUSE_UNDO_MS = 5000",
        "function toast(message, tone = 'info', options = {})",
        "actionLabel: '撤销暂停'",
        "duration: WORK_PACKAGE_PAUSE_UNDO_MS",
        "btn--xs btn--danger-ghost",
        "title=\"暂停该工作包（5 秒内可撤销；不是全局急停）\"",
        "data-action=\"pause-package\"",
    ] {
        assert!(
            APP_JS.contains(needle) || STYLES_CSS.contains(needle),
            "F7 pause semantics contract missing: {needle}"
        );
    }
    assert!(
        STYLES_CSS.contains(".toast-action"),
        "F7 undo toast action button needs styling"
    );

    // F8：全局恢复运行增加确认模态，列明活跃需求单数、并发配置与待认领工作包数。
    for needle in [
        "function confirmGlobalResume()",
        "function performGlobalResume()",
        "confirmGlobalResume();",
        "将恢复的活跃需求单：",
        "并发配置：合计",
        "待认领工作包：",
        "item.status === 'READY_FOR_DEV'",
        "item.paused_from === 'READY_FOR_DEV'",
        "await performGlobalResume();",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F8 resume confirmation contract missing: {needle}"
        );
    }

    // F9：SSE 更新采用 keyed patch / 无变化跳过，并记录恢复焦点与文本划选；无关事件不重绘抽屉。
    for needle in [
        "function captureInteractionState()",
        "function restoreInteractionState(snapshot)",
        "function withPreservedInteraction(task)",
        "function setInnerHtmlIfChanged(node, html)",
        "const touchesSelectedPackage = currentPackageId !== null && packageIds.includes(currentPackageId);",
        "if (touchesSelectedPackage || touchesSelectedInitiative) renderDrawer();",
        "patchKeyedChildren(list, entries, 'data-initiative-id');",
        "toolbar.__ahInitiativeToolbarHtml === html",
        "if (dialog.__ahDrawerHtml === html",
        "withPreservedInteraction(() => {",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F9 SSE focus/keyed patch contract missing: {needle}"
        );
    }

    // F10：弹窗提交服务端错误时滚入视野并聚焦错误框。
    for needle in [
        "id=\"modal-error\" class=\"form-error\" role=\"alert\" tabindex=\"-1\"",
        "errorBox.scrollIntoView({ block: 'nearest' });",
        "errorBox.focus({ preventScroll: true });",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F10 modal error focus contract missing: {needle}"
        );
    }

    // F14：侧栏隐藏 0 Token 噪声；工具条 Token 账本收敛为入口，写作全称「审阅席 / 交付席 / 缓存命中」。
    for needle in [
        "const totalTokens = Number(usage && usage.total ? usage.total.total_tokens : 0);",
        "const tokenLine = usage && totalTokens > 0",
        "<span class=\"usage-capsule-k\">Token 累计</span>",
        "<span class=\"usage-capsule-more\">明细</span>",
        "审阅席 ${esc(formatTokenCompact(wpUsage.architect && wpUsage.architect.total_tokens))} / 交付席",
        "缓存命中 ${esc(formatCacheRate(wpUsage.total))}",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F14 token noise reduction contract missing: {needle}"
        );
    }
    assert!(
        !APP_JS.contains("usage-capsule-split") && !APP_JS.contains("usage-capsule-hit"),
        "toolbar must not render 审 / 交 / 命中 abbreviation spans"
    );

    // F16：时间轴默认紧凑一行可展开，长输出可展开查看全部，原始载荷仅在失败/异常或显式展开时显示。
    for needle in [
        "function timelineAutoOpen(event)",
        "function timelineSummaryText(event, payload)",
        "function renderLongCodeBlock(text, limit = TIMELINE_TEXT_LIMIT)",
        "TIMELINE_TEXT_LIMIT = 1200",
        "TIMELINE_OPEN_EVENT_TYPES = new Set([",
        "<details class=\"timeline-card timeline-card--compact timeline-event\"${autoOpen ? ' open' : ''}>",
        "<summary class=\"timeline-summary\">",
        "展开查看全部（共 ${formatNumber(content.length)} 字符）",
        "<details class=\"raw-payload raw-payload--compact\"><summary>原始载荷</summary>",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F16 compact timeline contract missing: {needle}"
        );
    }
    assert!(
        !APP_JS.contains("<pre class=\"code-block\">${esc(payload.verify_output)}</pre>"),
        "timeline long verify_output must no longer render untruncated"
    );

    // F17：human==0 时不渲染红色 HUMAN 组头，折叠为中性单行。
    for needle in [
        "id=\"inbox-human-empty\"",
        "id=\"inbox-human-group\"",
        "id=\"inbox-architect-list\"",
    ] {
        assert!(INDEX_HTML.contains(needle), "F17 index hook missing: {needle}");
    }
    for needle in [
        "if (humanGroup) humanGroup.hidden = human.length === 0;",
        "humanEmpty.hidden = human.length > 0;",
        "当前没有需要主人拍板的事项；审阅席正在自行处置技术事项，无需主人介入。",
    ] {
        assert!(APP_JS.contains(needle), "F17 human empty group contract missing: {needle}");
    }
    assert!(STYLES_CSS.contains(".inbox-human-empty"), "F17 neutral empty line style missing");

    // F2/F19：每行收敛为席位 / 单一就绪结论 / 实时运行态三类信号；三态细项收进详情，不再铺满徽章或互相矛盾。
    for needle in [
        "function harnessAssemblyStates(item)",
        "const ready = autoPool && clientDetected && mcpReady && skillsReady && bridgeReady;",
        "function harnessReadinessBadgeHtml(item, assembly, refs)",
        "function harnessRuntimeBadgeHtml(item, id, refs, assembly)",
        "function harnessDetailStatusHtml(item)",
        "data-harness-state=\"client\"",
        "data-harness-state=\"config\"",
        "data-harness-state=\"bridge\"",
        "data-harness-state=\"readiness\"",
        "客户端已检测",
        "MCP+Skill 已配置",
        "可接单",
        "仅 MCP · 就绪",
        "待装配：缺 Skill·MCP",
        "未检测到客户端",
        "未加入编队，可展开详情按单席位装配",
        "data-harness-mcp-badge=\"configured\"",
        "data-harness-mcp-badge=\"missing\"",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F2/F19 compact harness signal contract missing: {needle}"
        );
    }
    assert!(
        !APP_JS.contains(">已装配</span>"),
        "F19 contradictory 已装配 badge must be gone"
    );
    assert!(
        !APP_JS.contains("桥接暂不可接单"),
        "F2 contradictory bridge-blocked badge must be gone"
    );
    assert!(
        !APP_JS.contains("harness-row-refs") && !APP_JS.contains("data-harness-refs"),
        "F2 redundant per-row formation references must be gone"
    );
    assert!(
        !STYLES_CSS.contains(".harness-row-refs"),
        "F2 per-row refs style must be gone"
    );
    assert!(
        !APP_JS.contains("harness-state-legend") && !STYLES_CSS.contains(".harness-state-legend"),
        "F2 top rule legend must be gone"
    );
    assert!(
        !APP_JS.contains("harness-strategy")
            && !APP_JS.contains("data-harness-strategy")
            && !APP_CSS.contains(".harness-strategy {"),
        "F5 redundant strategy summary must be gone"
    );

    // F20 + 小窗 F5/F26：已选执行端首屏占位、未配置 0 连接中性灰、仅已配置交付席离线标红；aria-live 不重复写 DOM。
    for needle in [
        "function selectedDeliverySeatSet()",
        "function bridgeEndDisplayState(end, selected, seatsKnown)",
        "function bridgeEndAriaLabel(end, displayKind, seatsKnown)",
        "return selected.has(end.seat) ? 'offline' : 'idle';",
        "bridge-end--${end.displayKind}",
        "panel-bridge-end--${displayKind}",
        "role=\"img\" aria-label=\"${esc(bridgeEndAriaLabel(end, end.displayKind, seatsKnown))}\"",
        "role=\"img\" aria-label=\"${esc(ariaLabel)}\"",
        "if (cluster.__ahBridgeHtml !== html)",
        "loadDeliverySeats().then(() => {",
        "selected.has(end.seat) || end.kind === 'online'",
        "renderBridgeBadge();",
        "startStaleFallbackMonitoring();",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F20 bridge strip contract missing: {needle}"
        );
    }
    assert!(
        !APP_JS.contains("cluster.innerHTML = detail.ends.map((end) => panelBridgeEndHtml(end)).join('');"),
        "panel-bridge-cluster must not rewrite DOM unconditionally on every poll"
    );
    for rule in [".bridge-end--idle", ".panel-bridge-end--idle"] {
        assert!(STYLES_CSS.contains(rule), "F20 neutral idle style missing: {rule}");
    }
    assert!(
        INDEX_HTML.contains("<span id=\"bridge-badge-items\" class=\"bridge-badge-items\"></span>"),
        "topbar per-end aria-label spans must not be hidden from AT"
    );

    // F21：KPI「已批 N」可点击打开已批裁决历史，并支持按层级 / 类型 / 结果过滤。
    for needle in [
        "data-action=\"open-resolved-decisions\"",
        "function openResolvedDecisionsModal()",
        "api('/api/decisions?status=RESOLVED')",
        "resolvedFilterSelect('层级', 'tier'",
        "resolvedFilterSelect('类型', 'kind'",
        "resolvedFilterSelect('结果', 'result'",
        "function resolvedHistoryFiltered(stateRef)",
        "if (filters.tier && filters.tier !== 'ALL' && tier !== filters.tier) return false;",
        "if (filters.kind && filters.kind !== 'ALL' && String(decision.kind || '') !== filters.kind) return false;",
        "if (filters.result && filters.result !== 'ALL' && String(decision.resolution_action || '') !== filters.result) return false;",
        "已批裁决历史",
        "data-resolved-id=\"${decision.id}\"",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F21 resolved history contract missing: {needle}"
        );
    }
    assert!(
        !APP_JS.contains("if (decisionCounts.resolved) decisionNoteParts.push(`已批"),
        "已批 N must be a clickable entry, not dead text"
    );

    // F22：SSE 断线超阈值显示全局过期横幅，并低频轮询 refreshAll 兜底（不新增 /api/status 调用点）。
    for needle in [
        "SSE_STALE_THRESHOLD_MS = 15000",
        "SSE_STALE_POLL_INTERVAL_MS = 15000",
        "function applyStaleBanner()",
        "数据可能过期（上次更新 ${stamp}）",
        "function startStaleFallbackMonitoring()",
        "case 'stale-retry':",
        "if (now - sse.lostSince < SSE_STALE_THRESHOLD_MS) return;",
        "if (now - lastStalePollAt < SSE_STALE_POLL_INTERVAL_MS) return;",
        "refreshAll();",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F22 stale banner/poll fallback contract missing: {needle}"
        );
    }
    for needle in ["id=\"stale-banner\"", "id=\"stale-banner-text\"", "data-action=\"stale-retry\""] {
        assert!(INDEX_HTML.contains(needle), "F22 index hook missing: {needle}");
    }
    for rule in [".stale-banner", ".stale-banner-btn"] {
        assert!(STYLES_CSS.contains(rule), "F22 stale banner style missing: {rule}");
    }
    assert_eq!(
        APP_JS.matches("api('/api/status')").count(),
        2,
        "F22 fallback must reuse refreshAll; /api/status call sites stay at two"
    );

    // F26/F27：侧栏搜索无结果回显查询词并提供清除搜索；需求单状态圆点补 sr-only 状态文本。
    for needle in [
        "未找到与「${esc(rawQuery)}」匹配的需求单（0 个）",
        "data-action=\"clear-initiative-search\">清除搜索</button>",
        "case 'clear-initiative-search':",
        "<span class=\"sr-only\">需求单状态：${statusText}</span>",
    ] {
        assert!(
            APP_JS.contains(needle),
            "F26/F27 sidebar search/status contract missing: {needle}"
        );
    }
    for rule in [
        ".initiative-list-empty-text",
        ".initiative-clear-search",
        ".decision-tech",
        ".decision-option-row",
        ".timeline-event",
        ".timeline-summary",
        ".timeline-excerpt",
        ".timeline-event:not([open]) > .timeline-expanded",
        ".done-state",
        ".confirm-list",
        ".kpi-inline-btn",
        ".resolved-card",
        ".usage-capsule-more",
    ] {
        assert!(STYLES_CSS.contains(rule), "WP-SLOP-02 new style missing: {rule}");
    }

    // 共享桥接与小窗：aria-live 幂等、每端 aria-label、未配置端中性灰。
    let panel_bridge = APP_JS
        .split("function renderPanelBridgeBadge(summary, failed)")
        .nth(1)
        .expect("renderPanelBridgeBadge body")
        .split("function startPanelBridgeBadge()")
        .next()
        .expect("renderPanelBridgeBadge end");
    for needle in [
        "if (cluster.__ahBridgeHtml !== html)",
        "if (cluster.title !== nextTitle) cluster.title = nextTitle;",
        "displayEnds.map((end) => panelBridgeEndHtml(end)).join('')",
    ] {
        assert!(
            panel_bridge.contains(needle),
            "shared panel bridge idempotence contract missing: {needle}"
        );
    }
    for needle in [
        "panel-bridge-end--${displayKind}",
        "role=\"img\" aria-label=\"${esc(ariaLabel)}\"",
        "loadDeliverySeats().then(() => {",
    ] {
        assert!(
            APP_JS.contains(needle),
            "shared panel bridge end contract missing: {needle}"
        );
    }

    // 跟踪文件不写入本机绝对路径与旧术语。
    for (label, source) in [("app.js", APP_JS), ("index.html", INDEX_HTML), ("styles.css", STYLES_CSS)] {
        let lower = source.to_ascii_lowercase();
        assert!(!lower.contains("master"), "{label} contains forbidden legacy term");
        assert!(!lower.contains("slave"), "{label} contains forbidden legacy term");
        assert!(
            !source.contains("C:\\Users\\") && !source.contains("/Users/") && !source.contains("/home/"),
            "{label} leaks a machine-local path"
        );
    }
}

// ---------------------------------------------------------------------------
// WP-SLOP-04 · 使用指南 v0.7.0 重构与 GET /guide 只读路由
// ---------------------------------------------------------------------------

fn guide_csp() -> &'static str {
    "default-src 'self'; script-src 'self' 'sha256-"
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guide_route_serves_the_embedded_guide_with_online_stylesheet_and_hashed_csp() {
    let server = TestServer::start().await;
    let client = client();

    let root = client
        .get(server.http.url("/"))
        .send()
        .await
        .expect("GET /");
    assert_eq!(root.status(), StatusCode::OK);
    let dashboard_csp = header_value(&root, "content-security-policy");

    let response = client
        .get(server.http.url("/guide"))
        .send()
        .await
        .expect("GET /guide");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_value(&response, "content-type"),
        "text/html; charset=utf-8"
    );
    assert_eq!(header_value(&response, "x-content-type-options"), "nosniff");
    assert_eq!(header_value(&response, "referrer-policy"), "no-referrer");
    assert_eq!(header_value(&response, "x-frame-options"), "DENY");
    assert_eq!(header_value(&response, "cache-control"), "no-cache");
    assert_eq!(header_value(&response, "vary"), "Accept-Encoding");
    let etag = header_value(&response, "etag");
    assert!(!etag.is_empty(), "/guide must expose a strong ETag");

    // Same-origin policy as the dashboard, except that the guide's own inline
    // scripts are authorised by SHA-256 hashes instead of 'unsafe-inline'.
    let csp = header_value(&response, "content-security-policy");
    assert!(csp.starts_with(guide_csp()), "guide CSP: {csp}");
    assert!(!csp.contains("unsafe-eval"), "guide CSP: {csp}");
    let guide_script_src = csp
        .split("script-src")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .expect("guide script-src");
    assert!(
        !guide_script_src.contains("unsafe-inline"),
        "guide script-src must not relax to unsafe-inline: {guide_script_src}"
    );
    for directive in [
        "style-src 'self' 'unsafe-inline'",
        "img-src 'self' data:",
        "connect-src 'self'",
        "font-src 'self'",
        "base-uri 'none'",
        "form-action 'self'",
        "frame-ancestors 'none'",
    ] {
        assert!(csp.contains(directive), "guide CSP missing {directive}: {csp}");
        assert!(
            dashboard_csp.contains(directive),
            "dashboard CSP missing {directive}: {dashboard_csp}"
        );
    }

    let body = response.text().await.expect("read guide HTML");
    assert!(body.starts_with("<!DOCTYPE html>"));
    assert!(body.contains("<title>Agent Hub 使用指南 · v0.7.1</title>"));
    assert!(body.contains("lang=\"zh-CN\""));
    assert!(body.contains("id=\"main\""));
    assert!(body.contains("id=\"guideSearch\""));
    assert!(
        body.contains("href=\"/assets/tokens.css\""),
        "online guide must load the embedded stylesheet at /assets/tokens.css"
    );
    assert!(
        !body.contains("../web/assets/") && !body.contains("href=\"../web/"),
        "online guide must not keep repo-relative web asset paths"
    );
    assert!(
        body.contains("<link rel=\"stylesheet\" href=\"/assets/tokens.css\">")
    );
    assert_eq!(
        body,
        GUIDE_HTML.replace(
            "href=\"../web/assets/tokens.css\"",
            "href=\"/assets/tokens.css\""
        ),
        "online guide must be the embedded document with only the stylesheet href rewritten"
    );
    assert!(
        body.find("href=\"/assets/tokens.css\"").expect("tokens link")
            < body.find("<style>").expect("inline styles"),
        "tokens.css must load before the guide's inline styles"
    );

    // The rewritten stylesheet link resolves on the same server.
    let tokens = client
        .get(server.http.url("/assets/tokens.css"))
        .send()
        .await
        .expect("GET /assets/tokens.css");
    assert_eq!(tokens.status(), StatusCode::OK);
    assert_eq!(
        header_value(&tokens, "content-type"),
        "text/css; charset=utf-8"
    );
    let tokens_body = tokens.text().await.expect("read tokens.css");
    assert!(tokens_body.contains("--font-sans:"));
    assert!(tokens_body.contains("--status-in_dev-fg:"));

    // Conditional requests honour the embedded guide's ETag.
    let revalidated = client
        .get(server.http.url("/guide"))
        .header("If-None-Match", etag)
        .send()
        .await
        .expect("conditional GET /guide");
    assert_eq!(revalidated.status(), StatusCode::NOT_MODIFIED);
}

#[test]
fn usage_guide_v070_fixes_summary_tables_prompt_and_folds_maintainer_content() {
    // F1: <summary> keeps the whole title in one flex child; inline code never
    // splits into vertical letter columns.
    assert!(GUIDE_HTML.contains(".summary-text { flex: 1 1 auto; min-width: 0; }"));
    assert!(GUIDE_HTML.contains("summary code { flex: none; }"));
    assert!(GUIDE_HTML.contains("<span class=\"summary-text\">"));
    assert!(!lf_newlines(GUIDE_HTML).contains("justify-content: space-between;\n    gap: 10px;\n  }\n  summary::-webkit-details-marker"));

    // F2: wide tables refuse to collapse below their content width and scroll
    // inside a focusable, labelled region with a fade hint.
    assert!(
        GUIDE_HTML.contains(".table-scroll table { width: max-content; min-width: 100%;"),
        "guide tables must use width:max-content / min-width:100%"
    );
    assert!(
        GUIDE_HTML.contains("class=\"table-scroll\" tabindex=\"0\" role=\"region\""),
        "every table scroller must be keyboard focusable with an accessible role"
    );
    assert!(GUIDE_HTML.contains(".table-scroll.is-scrollable {"));
    assert!(GUIDE_HTML.contains(".table-wrap-hint.is-visible { display: block; }"));
    assert!(GUIDE_HTML.contains("table-wrap-hint"));
    assert!(GUIDE_HTML.matches("class=\"table-scroll\"").count() >= 8);
    assert_eq!(
        GUIDE_HTML.matches("class=\"table-scroll\"").count(),
        GUIDE_HTML.matches("class=\"table-scroll\" tabindex=\"0\" role=\"region\"").count(),
        "all .table-scroll containers must carry tabindex/role in static HTML"
    );
    assert!(
        !GUIDE_HTML.contains("style=\"width:170px\"") && !GUIDE_HTML.contains("style=\"width:390px\""),
        "fixed px table column widths were the 390px one-char-per-line root cause"
    );
    assert!(GUIDE_HTML.contains("td { max-width: 32ch; }"));
    assert!(GUIDE_HTML.contains(".table-redline td { max-width: 20ch; }"));
    assert!(GUIDE_HTML.contains(".table-redline"));
    assert!(GUIDE_HTML.contains(".table-commands th[scope=\"row\"] { white-space: normal; overflow-wrap: anywhere; }"));
    assert!(GUIDE_HTML.contains(".col-cmd { width: 44%; }"));
    assert!(GUIDE_HTML.contains("tbody th[scope=\"row\"] { font-weight: 600; color: var(--text, #17211d); white-space: nowrap; }"));

    // F3: the delivery seat text wraps inside the green box via <tspan>; SVG is
    // a labelled figure and <=680px swaps it for a vertical step list.
    let diagram = GUIDE_HTML
        .split("<svg class=\"diagram\"")
        .nth(1)
        .expect("diagram svg")
        .split("</svg>")
        .next()
        .expect("diagram svg end");
    assert!(diagram.contains("<title id=\"diagramTitle\">"));
    assert!(diagram.contains("<desc id=\"diagramDesc\">"));
    assert!(diagram.contains("<tspan x=\"630\" dy=\"0\">DSH / Pi / Codex / Claude</tspan>"));
    assert!(diagram.contains("<tspan x=\"630\" dy=\"18\">四端桥接均提供 4 个原生工具</tspan>"));
    assert!(diagram.contains("<tspan x=\"630\" dy=\"18\">Worker 抢单 + 独立 worktree</tspan>"));
    assert!(diagram.contains("<tspan x=\"630\" dy=\"18\">到水位自动保存接力单轮转</tspan>"));
    assert!(GUIDE_HTML.contains("class=\"diagram-scroll\" tabindex=\"0\" role=\"region\""));
    assert!(GUIDE_HTML.contains("<ol class=\"flow-steps\""));
    assert!(GUIDE_HTML.contains(".flow-steps { display: block; }"));
    assert!(GUIDE_HTML.contains("scroll-margin-top"));

    // F10: prompt blocks wrap, the copy control sits in a toolbar above the
    // code block and no absolute-positioned button covers the first line.
    assert!(GUIDE_HTML.contains(".prompt { white-space: pre-wrap; overflow-wrap: anywhere; }"));
    assert!(GUIDE_HTML.contains("<pre class=\"prompt\">"));
    assert!(GUIDE_HTML.contains(".code-toolbar {"));
    assert!(GUIDE_HTML.contains("wrap.insertBefore(toolbar, pre);"));
    assert!(!GUIDE_HTML.contains("padding: 14px 66px 14px 16px"));
    let copy_rule = css_rule_containing(GUIDE_HTML, ".copy-btn {", "cursor: pointer;");
    assert!(!copy_rule.contains("position: absolute"));
    assert!(GUIDE_HTML.contains("可左右滑动查看完整内容"));

    // F4/F9/F11: readable measure, whole identifiers, stacked sections.
    assert!(GUIDE_HTML.contains(".prose { max-width: 68ch; }"));
    assert!(lf_newlines(GUIDE_HTML).contains("body {\n    background: var(--bg, #f4f6f2);"));
    assert!(GUIDE_HTML.contains("font-size: var(--fs-14);"));
    assert!(GUIDE_HTML.contains(".hero-lead { font-size: var(--fs-16);"));
    assert!(GUIDE_HTML.contains("word-break: normal; overflow-wrap: anywhere;"));
    assert!(!GUIDE_HTML.contains("break-all"));
    assert!(!GUIDE_HTML.contains("--fs-11"));
    assert!(css_rule_containing(GUIDE_HTML, ".grid2 {", "align-items: start;")
        .contains("align-items: start;"));
    assert_eq!(
        GUIDE_HTML.matches("width: max-content").count(),
        GUIDE_HTML.matches("min-width: 100%").count(),
        "content-width tables must pair width:max-content with min-width:100%"
    );

    // F5: owner-facing body is split into daily use vs troubleshooting, and the
    // changelog / packaging / historical API tables are folded at the tail.
    assert!(GUIDE_HTML.contains("维护者与版本参考"));
    assert!(GUIDE_HTML.contains("<h3 id=\"s5-daily\">日常会用</h3>"));
    assert!(GUIDE_HTML.contains("<h3 id=\"s5-ops\">排障才看</h3>"));
    let maintainer = GUIDE_HTML
        .split("<section id=\"maintainer\"")
        .nth(1)
        .expect("maintainer section");
    for needle in [
        "id=\"maintainer-changelog\"",
        "id=\"maintainer-packaging\"",
        "id=\"maintainer-api\"",
        "0.4.0 新特性",
        "0.3 新特性",
        "0.2 新特性",
    ] {
        assert!(maintainer.contains(needle), "maintainer fold missing {needle}");
    }
    assert!(
        !maintainer.contains(" id=\"maintainer-changelog\" open")
            && !maintainer.contains(" id=\"maintainer-packaging\" open")
            && !maintainer.contains(" id=\"maintainer-api\" open"),
        "maintainer reference groups must be collapsed by default"
    );
    assert!(
        maintainer.find("id=\"maintainer-changelog\"").expect("changelog")
            < maintainer.find("id=\"maintainer-packaging\"").expect("packaging")
            && maintainer.find("id=\"maintainer-packaging\"").expect("packaging")
                < maintainer.find("id=\"maintainer-api\"").expect("api"),
        "maintainer folds should follow changelog → packaging → API order"
    );
    // The v04_release.rs historical anchor must survive inside the guide.
    assert!(
        GUIDE_HTML.contains("<div class=\"k\">合入冲突自解上限</div><div class=\"v\">3 轮</div>"),
        "guide must keep the 3-round conflict self-resolution anchor"
    );
}

#[test]
fn usage_guide_v070_navigation_a11y_semantics_and_honest_copy() {
    // F7/F24/F25: sticky TOC + scrollspy, FAQ deep links, pure front-end
    // search, back-to-top, real links + copyable address.
    for needle in [
        "id=\"tocNav\"",
        "data-toc-link=\"s1\"",
        "aria-current",
        "link.setAttribute('aria-current', 'true')",
        "id=\"guideSearch\"",
        "id=\"searchCount\"",
        "id=\"searchResults\"",
        "runSearch",
        "id=\"backTop\"",
        "id=\"faq-token\"",
        "id=\"faq-readonly\"",
        "data-copy-hash=\"faq-token\"",
        "data-copy=\"http://127.0.0.1:7788\"",
        "data-copy=\"http://127.0.0.1:7788\" aria-label=\"复制主看板地址\"",
        "href=\"http://127.0.0.1:7788/\"",
        "href=\"http://127.0.0.1:7788/guide\"",
        "打开主看板",
        "openHashTarget",
    ] {
        assert!(GUIDE_HTML.contains(needle), "guide missing navigation contract: {needle}");
    }
    assert_eq!(
        GUIDE_HTML.matches("data-copy-hash=\"").count(),
        GUIDE_HTML.matches("class=\"faq\" id=\"faq-").count(),
        "every FAQ must expose a copyable deep link"
    );
    assert!(
        GUIDE_HTML.matches("href=\"http://127.0.0.1:7788/\"").count() >= 2,
        "the dashboard URL must be a real link in the header and footer"
    );
    assert!(
        GUIDE_HTML.contains(
            "<code class=\"addr\">http://127.0.0.1:7788</code><button type=\"button\" class=\"copy-btn\" data-copy=\"http://127.0.0.1:7788\""
        ),
        "the copyable dashboard address must sit next to its copy control"
    );

    // F14/F16–F23: landmarks, table semantics, ARIA state, reduced motion,
    // print styles, focus rings and anchor offsets.
    for needle in [
        "<header class=\"topnav\">",
        "<main id=\"main\"",
        "<section id=\"s1\"",
        "<section id=\"s2\"",
        "<section id=\"s3\"",
        "<section id=\"s4\"",
        "<section id=\"s5\"",
        "<section id=\"s6\"",
        "class=\"skip-link\" href=\"#main\"",
        "<caption>",
        "scope=\"col\"",
        "scope=\"row\"",
        "aria-pressed=\"false\"",
        "role=\"status\"",
        "aria-live=\"polite\"",
        "role=\"region\"",
        "@media (prefers-reduced-motion: reduce)",
        "@media print",
        ":focus-visible",
        "scroll-margin-top: calc(var(--nav-h) + 18px)",
        "class=\"sr-only\"",
        "aria-label=\"本页目录与搜索\"",
        "aria-label=\"页头快捷链接\"",
        "aria-label=\"章节导航\"",
        "aria-label=\"协作步骤（窄屏阅读顺序）\"",
    ] {
        assert!(GUIDE_HTML.contains(needle), "guide missing a11y/semantics contract: {needle}");
    }
    assert!(
        GUIDE_HTML.contains("<code>?</code> 帮助"),
        "guide should document the ? shortcut"
    );
    assert!(GUIDE_HTML.contains("Ctrl+B"));
    assert!(GUIDE_HTML.contains("固定侧边栏"));

    // F21: theme bootstrap runs from <head>, icons are inline SVG (no emoji),
    // and storage failures are surfaced instead of silently swallowed.
    let head = GUIDE_HTML.split("</head>").next().expect("guide head");
    assert!(head.contains("agent-hub-theme"));
    assert!(head.contains("root.setAttribute('data-theme', theme);"));
    assert!(head.find("agent-hub-theme").expect("theme key")
        < head.find("</script>").expect("head script end"));
    assert!(!GUIDE_HTML.contains("☀") && !GUIDE_HTML.contains("🌙"));
    assert!(GUIDE_HTML.contains("class=\"icon icon-sun\""));
    assert!(GUIDE_HTML.contains("class=\"icon icon-moon\""));
    assert!(GUIDE_HTML.contains("event.newValue === null"));
    assert!(GUIDE_HTML.contains("data-theme-storage"));
    assert!(GUIDE_HTML.contains("storageBlocked"));
    assert!(GUIDE_HTML.contains("当前环境禁用了本地存储"));

    // F6/F16/F19: v0.7.0 facts, corrected contradictions and slop removal.
    for needle in [
        "0.7.0",
        "0.6.1",
        "多套工作流编队",
        "5/5 执行端原生 MCP",
        "hub_list_profiles",
        "固定侧边栏",
        "max_concurrency",
        "max_conflict_retries=3",
        "自动同步审阅席 Token",
        "4 个原生工具（四端桥接均提供）",
        "hub/&lt;REQ&gt;",
        "--until IN_REVIEW,BLOCKED_ON_HUMAN,BLOCKED_ON_ARCHITECT",
        "点了之后",
        "急停会",
        "急停不会",
        "恢复后",
    ] {
        assert!(GUIDE_HTML.contains(needle), "guide missing v0.7.0 fix: {needle}");
    }
    assert!(!GUIDE_HTML.contains("4 个 DSH 原生工具"));
    assert!(!GUIDE_HTML.contains("REQ-001"));
    assert!(!GUIDE_HTML.contains("1 轮自解"));
    for slop in [
        "彻底解放",
        "全自动闭环",
        "100% 保留",
        "优雅降级",
        "平滑重启",
        "不挤爆",
        "42px 摘要条",
        "零外部依赖",
        "先调用 `POST /api/usage/sync-architect` 同步审阅席 Token",
    ] {
        assert!(!GUIDE_HTML.contains(slop), "guide still carries release-note slop: {slop}");
    }
    let until_spaced = GUIDE_HTML.matches("--until ").count();
    let until_canonical =
        GUIDE_HTML.matches("--until IN_REVIEW,BLOCKED_ON_HUMAN,BLOCKED_ON_ARCHITECT").count();
    assert!(until_canonical >= 2, "guide must show the canonical --until targets at least twice");
    assert_eq!(
        until_spaced, until_canonical,
        "every --until example must use the same three targets"
    );
    assert!(
        !GUIDE_HTML.contains("先同步审阅席 Token") && !GUIDE_HTML.contains("同步审阅席 Token，再调"),
        "outdated manual token-sync-before-complete flow must be gone"
    );
}

#[test]
fn usage_guide_v070_uses_tokens_semantic_colors_and_matches_glossary() {
    // F8/F12/F13/F26: shared stylesheet stays in source, hero tag is honest,
    // body uses --font-sans, semantic status/redline tokens drive chips.
    assert!(GUIDE_HTML.contains("<link rel=\"stylesheet\" href=\"../web/assets/tokens.css\">"));
    assert!(GUIDE_HTML.contains("<div class=\"tag\">v0.7.1 · 主人使用指南</div>"));
    assert!(!GUIDE_HTML.contains("共享 tokens.css（缺样式表也能读）"));
    assert!(!GUIDE_HTML.contains("零外部依赖"));
    assert!(GUIDE_HTML.contains("font-family: var(--font-sans,"));
    for status in [
        "draft",
        "blocked_by_dep",
        "ready_for_dev",
        "in_dev",
        "gate_checking",
        "in_review",
        "merging",
        "done",
        "blocked_on_human",
        "paused",
        "cancelled",
    ] {
        assert!(
            GUIDE_HTML.contains(&format!("--status-{status}-fg")),
            "guide status legend missing --status-{status}-fg"
        );
        assert!(
            GUIDE_HTML.contains(&format!("status-chip--{status}")),
            "guide status legend missing chip class for {status}"
        );
    }
    for redline in ["rework", "blueprint", "merge", "anomaly", "risk"] {
        assert!(
            GUIDE_HTML.contains(&format!("--redline-{redline}-fg")),
            "guide redline table missing --redline-{redline}-fg"
        );
        assert!(
            GUIDE_HTML.contains(&format!("redline-chip--{redline}")),
            "guide redline table missing chip class for {redline}"
        );
    }
    assert!(GUIDE_HTML.contains("11 状态 → 5 列 → 颜色"));
    for label in [
        "待开发", "开发中", "待审阅", "待裁决", "已完成", "待主人拍板", "审阅席处置中", "人话视图",
        "看板视图", "列表视图",
    ] {
        assert!(GUIDE_HTML.contains(label), "guide missing board label {label}");
    }
    // Owner box is brand green; amber stays reserved for owner decisions.
    assert!(GUIDE_HTML.contains("<rect x=\"16\" y=\"92\" width=\"170\" height=\"130\" rx=\"12\" fill=\"var(--accent-soft, #e1f2ed)\" stroke=\"var(--brand-green, #0b7a62)\""));
    assert!(GUIDE_HTML.contains("var(--surface, #ffffff)"));
    assert!(GUIDE_HTML.contains("var(--text, #17211d)"));
    assert!(GUIDE_HTML.contains("var(--brand-green, #0b7a62)"));
    assert!(GUIDE_HTML.contains("var(--violet, #6a4bc7)"));
    assert!(GUIDE_HTML.contains("var(--ok, #1e7a4a)"));
    for part in GUIDE_HTML.split("fill=\"var(").skip(1) {
        let value = part.split('"').next().expect("svg fill value");
        assert!(value.contains(','), "SVG fill lacks a CSS fallback: {value}");
    }
    for part in GUIDE_HTML.split("stroke=\"var(").skip(1) {
        let value = part.split('"').next().expect("svg stroke value");
        assert!(value.contains(','), "SVG stroke lacks a CSS fallback: {value}");
    }
    assert!(GUIDE_HTML.contains("stroke=\"var(--brand-green, #0b7a62)\""));
    assert!(!GUIDE_HTML.contains("Consolas,monospace"));
    assert!(GUIDE_HTML.contains(".diagram .mono {"));

    // F25: glossary is promoted to the top of §1 and mirrors GLOSSARY.md.
    let glossary_start = GUIDE_HTML.find("id=\"glossary\"").expect("glossary card");
    let diagram_start = GUIDE_HTML.find("id=\"diagram-box\"").expect("diagram figure");
    assert!(
        glossary_start < diagram_start,
        "术语速查 must move ahead of the collaboration diagram in §1"
    );
    let glossary_section = &GUIDE_HTML[glossary_start..diagram_start];
    assert!(
        glossary_section.contains("<summary><span class=\"summary-text\">术语速查（对齐 GLOSSARY.md）")
            && glossary_section.contains("<table class=\"table-compact\">"),
        "§1 glossary table must live inside the default-collapsed details card"
    );
    let glossary_md = include_str!("../GLOSSARY.md");
    for (term, avoid) in [
        ("需求单", "项目、大需求、Task"),
        ("蓝图", "契约、方案文档、需求说明"),
        ("工作包", "任务、子任务、Ticket"),
        ("集成分支", "开发分支、feature 分支"),
        ("席位", "高阶/低阶、Agent"),
        ("执行端", "客户端、机器人、工具"),
        ("会话链", "会话列表、历史记录"),
        ("推进轮", "Turn、迭代、次数"),
        ("交工单", "接力单、报告、PR"),
        ("接力单", "交工报告、总结、快照"),
        ("裁决单", "告警、审批通知"),
    ] {
        assert!(glossary_md.contains(term), "GLOSSARY.md missing term {term}");
        assert!(glossary_md.contains(avoid), "GLOSSARY.md missing avoid list {avoid}");
        assert!(glossary_section.contains(term), "guide §1 glossary missing term {term}");
        assert!(
            glossary_section.contains(avoid),
            "guide §1 glossary diverges from GLOSSARY.md avoid list: {avoid}"
        );
    }
    assert!(GUIDE_HTML.contains("GLOSSARY.md</a> 是唯一术语源"));
}

#[test]
fn usage_guide_v070_polish_f1_to_f5_f11_f12_contracts() {
    // F1: v0.7.0 two-layer assembly control names and the real /panel tab labels.
    assert!(
        !GUIDE_HTML.contains("保存席位指派"),
        "guide still references the retired single-layer save action 保存席位指派"
    );
    for needle in [
        "编辑既有编队后点<b>「保存编队修改」</b>，新增编队后点<b>「保存新编队」</b>",
        "点<b>「保存底座配置」</b>后按新配置重启对应 Worker",
        "编辑既有编队点「保存编队修改」、新增编队点「保存新编队」",
        "再点「保存底座配置」让托管器重新探测",
        "「一键装配 / 卸载 / 保存底座配置」、工作流编队修改（「保存编队修改 / 保存新编队」）",
        "「概览 / 待裁决 / 在途工作包」三个 Tab",
    ] {
        assert!(
            GUIDE_HTML.contains(needle),
            "guide missing v0.7.0 assembly or panel signature: {needle}"
        );
    }
    assert!(!GUIDE_HTML.contains("待裁决直批"));
    assert!(!GUIDE_HTML.contains("概览 / 待裁决直批 / 运行中"));

    // F2: offline file:// keeps relative .md links clickable; online /guide replaces
    // unmanaged relative markdown links with a copyable repo path + 仓库内文档 hint.
    for href in [
        "href=\"../GLOSSARY.md\"",
        "href=\"./E2E-RUNBOOK.md\"",
        "href=\"./MACOS-PACKAGING.md\"",
        "href=\"./SPEC.md\"",
    ] {
        assert!(
            GUIDE_HTML.contains(href),
            "offline guide must keep the clickable relative markdown link {href}"
        );
    }
    let mut relative_md_links = 0;
    for chunk in GUIDE_HTML.split("<a ").skip(1) {
        let tag = chunk.split('>').next().expect("anchor tag");
        if (tag.contains("href=\"../") || tag.contains("href=\"./")) && tag.contains(".md\"") {
            relative_md_links += 1;
            assert!(
                tag.contains("data-repo-path=\""),
                "relative markdown anchor must carry an explicit repo path: {tag}"
            );
        }
    }
    assert_eq!(
        relative_md_links, 6,
        "guide must keep exactly six relative markdown anchors for file:// readers"
    );
    for needle in [
        "window.location.protocol.startsWith('http')",
        "link.getAttribute('data-repo-path')",
        "createElement('code')",
        "hint.textContent = '仓库内文档'",
        "wrap.appendChild(code)",
        "link.parentNode.replaceChild(wrap, link)",
        ".repo-doc-hint {",
    ] {
        assert!(
            GUIDE_HTML.contains(needle),
            "guide missing online markdown link degradation hook: {needle}"
        );
    }
    for repo_path in [
        "data-repo-path=\"GLOSSARY.md\"",
        "data-repo-path=\"docs/E2E-RUNBOOK.md\"",
        "data-repo-path=\"docs/MACOS-PACKAGING.md\"",
        "data-repo-path=\"docs/SPEC.md\"",
    ] {
        assert!(GUIDE_HTML.contains(repo_path), "guide missing repo path {repo_path}");
    }

    // F3: no first-screen tokens.css self-narration; table 2 uses owner language.
    assert!(GUIDE_HTML.contains("<div class=\"tag\">v0.7.1 · 主人使用指南</div>"));
    assert!(!GUIDE_HTML.contains("共享 tokens.css（缺样式表也能读）"));
    assert!(GUIDE_HTML.contains("<link rel=\"stylesheet\" href=\"../web/assets/tokens.css\">"));
    let status_start = GUIDE_HTML.find("id=\"status-legend\"").expect("status legend");
    let status_end = GUIDE_HTML[status_start..]
        .find("</section>")
        .map(|offset| status_start + offset)
        .expect("status legend section end");
    let status_legend = &GUIDE_HTML[status_start..status_end];
    assert!(
        !status_legend.contains("--status-"),
        "table 2 must stop exposing raw --status-*-fg variables"
    );
    assert!(status_legend.contains("含义与下一步"));
    assert!(status_legend.contains("已合入集成分支；需求单收口后由中台自动检测是否已合入主干（显示「已合入主干」或「已收口 · 待合入主干」）。"));
    for label in [
        "还没排期",
        "等待前置工作包合入集成分支后自动解锁",
        "等待交付席自动认领",
        "机械门禁校验中",
        "等你拍板",
        "单包已暂停",
        "已取消，不再派发",
    ] {
        assert!(
            status_legend.contains(label),
            "table 2 missing owner-facing meaning / next step: {label}"
        );
    }

    // F4: §1 big tables are folded by default; /guide self-links hide on the /guide route.
    assert!(GUIDE_HTML.contains("<details class=\"card\" id=\"glossary\">"));
    assert!(GUIDE_HTML.contains("<details class=\"card\" id=\"status-legend\">"));
    assert!(!GUIDE_HTML.contains("<details class=\"card\" id=\"glossary\" open"));
    assert!(!GUIDE_HTML.contains("<details class=\"card\" id=\"status-legend\" open"));
    assert!(GUIDE_HTML.contains("<summary><span class=\"summary-text\">术语速查（对齐 GLOSSARY.md）"));
    assert!(GUIDE_HTML.contains("<summary><span class=\"summary-text\">11 状态 → 5 列 → 颜色"));
    assert!(GUIDE_HTML.contains("id=\"diagram-box\""));
    assert!(GUIDE_HTML.contains("class=\"grid4 mt-12\""));
    assert_eq!(
        GUIDE_HTML.matches("href=\"http://127.0.0.1:7788/guide\" data-guide-self").count(),
        3,
        "hero, sidebar and footer /guide self links must be tagged for hiding"
    );
    for needle in [
        "window.location.pathname === '/guide'",
        "document.querySelectorAll('[data-guide-self]')",
        "link.hidden = true;",
        "[hidden] { display: none !important; }",
    ] {
        assert!(
            GUIDE_HTML.contains(needle),
            "guide missing /guide self-link hiding hook: {needle}"
        );
    }

    // F5: skip link stays white-on-green when hovered/focused; outline has no skipped level.
    assert!(GUIDE_HTML.contains(
        ".skip-link:hover, .skip-link:focus { color: #ffffff; background: var(--accent, #0b7a62); }"
    ));
    assert!(
        !GUIDE_HTML.contains("<h4"),
        "guide must not keep <h4> after the maintainer outline is normalized to h3"
    );
    assert!(GUIDE_HTML.contains("<h3>0.7.0 新特性"));
    let mut last_heading = 0u8;
    for chunk in GUIDE_HTML.split("<h").skip(1) {
        let Some(level) = chunk.chars().next().and_then(|ch| ch.to_digit(10)) else {
            continue;
        };
        let rest = &chunk[1..];
        if !rest.starts_with('>') && !rest.starts_with(' ') {
            continue;
        }
        let level = level as u8;
        assert!(level <= 6, "invalid heading level h{level}");
        assert!(
            level <= last_heading + 1,
            "heading outline jumps from h{last_heading} to h{level}"
        );
        last_heading = level;
    }
    assert!(last_heading >= 3, "guide should expose the maintainer h3 headings");

    // F11: desktop topnav keeps brand + dashboard + theme only; TOC active uses flat highlight.
    let topnav = GUIDE_HTML
        .split("<header class=\"topnav\">")
        .nth(1)
        .and_then(|part| part.split("</header>").next())
        .expect("guide topnav");
    for removed in [
        "href=\"#s1\"",
        "href=\"#s2\"",
        "href=\"#s3\"",
        "href=\"#s5\"",
        "href=\"#s6\"",
    ] {
        assert!(
            !topnav.contains(removed),
            "topnav must not duplicate the TOC section anchor {removed}"
        );
    }
    assert!(topnav.contains("class=\"brand\""));
    assert!(topnav.contains("href=\"http://127.0.0.1:7788/\""));
    assert!(topnav.contains("id=\"themeBtn\""));
    let toc_rule = css_rule_containing(GUIDE_HTML, ".toc-nav a {", "text-decoration: none;");
    assert!(
        !toc_rule.contains("border-left"),
        "TOC item must not keep a left vertical bar: {toc_rule}"
    );
    let toc_active =
        css_rule_containing(GUIDE_HTML, ".toc-nav a[aria-current=\"true\"] {", "background:");
    assert!(toc_active.contains("background: var(--accent-soft, #e1f2ed)"));
    assert!(!toc_active.contains("border-left"));

    // F12: footer first paragraph is rephrased so E2E-RUNBOOK.md is not a lone trailing word.
    assert!(GUIDE_HTML.contains("Agent Hub 使用指南 · v0.7.1 · 权威源："));
    assert!(GUIDE_HTML.contains(
        "试飞脚本与验收底稿见 <a href=\"./E2E-RUNBOOK.md\" data-repo-path=\"docs/E2E-RUNBOOK.md\">E2E-RUNBOOK.md</a>"
    ));
    assert!(GUIDE_HTML.contains("<span class=\"foot-src-extra\">；试飞脚本与验收底稿见"));
    assert!(GUIDE_HTML.contains(".foot-src-extra { display: inline-block; }"));
    assert!(GUIDE_HTML.contains("text-wrap: pretty;"));
}

#[test]
fn usage_guide_v070_polish_f6_to_f10_layout_search_svg_boxes_and_mobile_ladder() {
    // F6: readable measure for prose; tables, code blocks and diagrams stay full width.
    assert!(GUIDE_HTML.contains(
        ".step-b p, .step-b li, .card > p, .d-body p, .d-body li { max-width: 44rem; }"
    ));
    assert!(GUIDE_HTML.contains(
        "details .d-body p, details .d-body li { font-size: var(--fs-14); max-width: 44rem; }"
    ));
    assert!(GUIDE_HTML.contains(".prose { max-width: 68ch; }"));
    assert!(GUIDE_HTML.contains(".table-scroll table { width: max-content; min-width: 100%;"));
    assert!(GUIDE_HTML.contains(".diagram-scroll svg { display: block; width: 100%; min-width: 920px; height: auto; }"));
    assert!(!GUIDE_HTML.contains(".diagram-box { max-width: 44rem"));

    // F7: search indexes body text of sections/steps/FAQs, ranks title hits first,
    // shows a body snippet and uses a placeholder short enough for the 200px TOC.
    assert!(GUIDE_HTML.contains("placeholder=\"搜标题、命令或 FAQ\""));
    assert!(!GUIDE_HTML.contains("placeholder=\"标题或 FAQ"));
    for needle in [
        "body: cleanText(section)",
        "body: cleanText(step)",
        "body: cleanText(details)",
        "function searchScore(item, tokens)",
        "if (titleHit) return 0;",
        "item.kind === '章节' ? 2 : 1",
        "function searchSnippet(item, tokens)",
        "preview.className = 'hit-snippet'",
        ".search-results .hit-snippet {",
        "function openItemDetails(item, tokens)",
        "details.id === 'glossary' ? '术语表'",
        "details.id === 'status-legend' ? '状态图例'",
    ] {
        assert!(
            GUIDE_HTML.contains(needle),
            "guide search missing body-index / title-first hook: {needle}"
        );
    }
    assert!(
        GUIDE_HTML.contains("没有匹配的标题、正文或 FAQ"),
        "empty search feedback must mention body matches"
    );

    // F8: the 920-unit SVG keeps its natural width at 1024px, so its 11px labels
    // render at >= 11px instead of scaling down to 8.8px; font-size tiers stay intact.
    assert!(GUIDE_HTML.contains("viewBox=\"0 0 920 340\""));
    let diagram_svg_rule =
        css_rule_containing(GUIDE_HTML, ".diagram-scroll svg {", "min-width: 920px;");
    assert!(diagram_svg_rule.contains("width: 100%;"));
    assert!(!GUIDE_HTML.contains("min-width: 720px"));
    let print_rule = css_rule_containing(GUIDE_HTML, ".diagram-scroll svg {", "min-width: 0;");
    assert!(print_rule.contains("min-width: 0;"));
    let min_svg_font = GUIDE_HTML
        .split("font-size=\"")
        .skip(1)
        .filter_map(|part| part.split('"').next())
        .filter_map(|raw| raw.parse::<f64>().ok())
        .fold(f64::INFINITY, f64::min);
    assert!(
        min_svg_font >= 11.0,
        "smallest SVG label {min_svg_font}px must render at >= 11px at 1024px"
    );

    // F9: cards no longer nest a bordered white table/mini frame, and .diagram-box
    // shares the card padding so the right edge aligns exactly.
    let card_rule = css_rule_containing(GUIDE_HTML, ".card {", "padding: 12px 14px;");
    let diagram_box_rule = css_rule_containing(GUIDE_HTML, ".diagram-box {", "padding: 12px 14px;");
    assert!(card_rule.contains("padding: 12px 14px;"));
    assert!(diagram_box_rule.contains("padding: 12px 14px;"));
    let card_table =
        css_rule_containing(GUIDE_HTML, ".card .table-scroll {", "background: transparent;");
    assert!(card_table.contains("border: none;"));
    assert!(card_table.contains("border-radius: 0;"));
    let card_mini =
        css_rule_containing(GUIDE_HTML, ".card .mini {", "background: transparent;");
    assert!(card_mini.contains("border: none;"));
    assert!(card_mini.contains("padding: 0;"));
    assert!(GUIDE_HTML.contains("details.card { padding: 14px; }"));
    assert!(GUIDE_HTML.contains(".diagram-box { padding: 14px; }"));
    assert!(!GUIDE_HTML.contains("padding: 10px; background: var(--surface"));

    // F10: <=680px heading ladder stays on the 8-step --fs-* scale and every
    // adjacent ratio (h1/h2, h2/h3, h3/body) is at least 1.25.
    assert!(GUIDE_HTML.contains("body { font-size: var(--fs-12); }"));
    assert!(GUIDE_HTML.contains("h1 { font-size: var(--fs-28); }"));
    assert!(GUIDE_HTML.contains("h2.sec { font-size: var(--fs-22); margin-top: 28px; }"));
    assert!(GUIDE_HTML.contains("h3, .card h3, .step-b > b { font-size: var(--fs-16); }"));
    assert!(GUIDE_HTML.contains(
        "p, li, .step-b p, .step-b ul, .step-b li, .callout, .callout p, .callout li, details .d-body p, details .d-body li, .flow-steps li, .mini .d, .small, .table-scroll table, td, tbody th[scope=\"row\"], .changelog p, .changelog li, pre, code, .addr { font-size: var(--fs-12); }"
    ));
    assert!(!GUIDE_HTML.contains("h1 { font-size: var(--fs-22); }"));
    assert!(!GUIDE_HTML.contains("h2.sec { font-size: var(--fs-18); margin-top: 28px; }"));
    let fs = |name: &str| -> f64 {
        declaration_value(TOKENS_CSS, name)
            .trim_end_matches("px")
            .parse::<f64>()
            .unwrap_or_else(|_| panic!("token {name} must be a numeric px size"))
    };
    let h1 = fs("--fs-28");
    let h2 = fs("--fs-22");
    let h3 = fs("--fs-16");
    let body = fs("--fs-12");
    for (label, ratio) in [
        ("h1/h2", h1 / h2),
        ("h2/h3", h2 / h3),
        ("h3/body", h3 / body),
    ] {
        assert!(
            ratio >= 1.25,
            "mobile heading ladder {label} ratio {ratio:.3} must be >= 1.25"
        );
    }
}

// ---------------------------------------------------------------------------
// WP-SLOP-06 · 跨面联调收口、指南版本一致性与 /guide 回归门禁
// ---------------------------------------------------------------------------

fn guide_anchors(html: &str) -> Vec<&str> {
    html.split("<a ")
        .skip(1)
        .filter_map(|chunk| chunk.split('>').next())
        .filter(|tag| tag.contains("href=\"/guide\""))
        .collect()
}

/// 返回 true 当一个 `font-size:` 声明以字面 px 书写（跳过 `var(--fs-*)`、`inherit` 与 SVG 数值属性）。
fn has_bare_px_font_size(source: &str) -> bool {
    let mut rest = source;
    while let Some(offset) = rest.find("font-size") {
        let after = &rest[offset + "font-size".len()..];
        rest = after;
        let Some(value) = after.trim_start().strip_prefix(':') else {
            continue;
        };
        let value = value.trim_start();
        let digits: String = value
            .chars()
            .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
            .collect();
        if !digits.is_empty() && value[digits.len()..].starts_with("px") {
            return true;
        }
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guide_route_serves_current_version_without_the_stale_060_hero() {
    let server = TestServer::start().await;
    let client = client();
    let response = client
        .get(server.http.url("/guide"))
        .send()
        .await
        .expect("GET /guide");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header_value(&response, "content-type"),
        "text/html; charset=utf-8"
    );
    let body = response.text().await.expect("read guide HTML");

    assert!(
        body.contains("<link rel=\"stylesheet\" href=\"/assets/tokens.css\">"),
        "GET /guide must rewrite ../web/assets/tokens.css to /assets/tokens.css"
    );
    assert!(
        !body.contains("href=\"../web/assets/tokens.css\""),
        "GET /guide must not keep the repo-relative stylesheet href"
    );

    let tagged = format!("v{}", env!("CARGO_PKG_VERSION"));
    for (label, needle) in [
        ("title", format!("<title>Agent Hub 使用指南 · {tagged}</title>")),
        ("topnav version badge", format!("<span class=\"ver\">{tagged}</span>")),
        ("hero tag", format!("<div class=\"tag\">{tagged} · ")),
        ("hero pill", format!("<span class=\"pill ok\">{tagged} · ")),
    ] {
        assert!(
            body.contains(&needle),
            "GET /guide {label} must carry the current package version {tagged}"
        );
    }
    for stale in [
        "Agent Hub 使用指南 · v0.6.0",
        "v0.6.0 · 主人使用指南",
        "0.6.0 本地 Worker 托管器",
        "USER GUIDE · 零外部依赖",
    ] {
        assert!(
            !body.contains(stale),
            "GET /guide still carries the retired 0.6.0 hero label: {stale}"
        );
    }
    let hero_start = body
        .find("<div class=\"hero\" id=\"hero\">")
        .expect("guide hero");
    let hero_end = body[hero_start..]
        .find("<section id=\"s1\"")
        .map(|offset| hero_start + offset)
        .expect("guide hero end");
    let hero = &body[hero_start..hero_end];
    assert!(
        hero.contains(&format!("<div class=\"tag\">{tagged} · ")),
        "hero tag must advertise {tagged}"
    );
    assert!(
        hero.contains(&format!("<span class=\"pill ok\">{tagged} · ")),
        "hero pill must advertise {tagged}"
    );
    assert!(
        !hero.contains("0.6.0") && !hero.contains("0.6.1"),
        "guide hero still advertises a stale 0.6.x version"
    );
}

#[test]
fn panel_bridge_cluster_has_one_render_owner_on_the_panel_page() {
    // WP-POLISH-03 · F11：/panel 独立自包含，不再加载 app.js / styles.css，也不需要全局归属标记或
    // Object.defineProperty 抢占补丁；#panel-bridge-cluster 只由 panel.js 按状态签名差量渲染。
    let tokens_at = PANEL_HTML
        .find("href=\"/assets/tokens.css\"")
        .expect("panel tokens stylesheet");
    let panel_css_at = PANEL_HTML
        .find("href=\"/assets/panel.css\"")
        .expect("panel stylesheet");
    let panel_js_at = PANEL_HTML
        .find("src=\"/assets/panel.js\"")
        .expect("panel script");
    assert!(tokens_at < panel_css_at, "tokens.css must load before panel.css");
    assert!(panel_css_at < panel_js_at, "panel.css must load before panel.js");
    for forbidden in ["href=\"/assets/styles.css\"", "src=\"/assets/app.js\""] {
        assert!(
            !PANEL_HTML.contains(forbidden),
            "/panel must not load dashboard asset {forbidden}"
        );
    }
    assert!(
        !PANEL_JS.contains("window.__AH_PANEL_BRIDGE_OWNER__"),
        "panel.js must not claim #panel-bridge-cluster ownership from app.js anymore"
    );
    assert!(
        !PANEL_JS.contains("shieldBridgeClusterFromLegacyTakeover"),
        "panel.js legacy app.js takeover shield must be removed"
    );
    assert!(
        !PANEL_JS.contains("Object.defineProperty(cluster, 'innerHTML'")
            && !PANEL_JS.contains("Object.defineProperty(cluster, 'title'"),
        "panel.js must not monkey-patch #panel-bridge-cluster properties"
    );
    // 差量渲染与 aria-live 节流仍由 panel.js 自己保证。
    assert!(PANEL_JS.contains("if (state.panelBridgeSig === sig) return;"));
    assert!(PANEL_JS.contains("node.setAttribute('aria-label', bridgeEndAriaLabel(end, st));"));
    assert!(PANEL_JS.contains(
        "cluster.setAttribute('title', states.map((s) => bridgeEndTitle(s.end, s)).join(' · '));"
    ));
    // 旧兜底徽标与说明仍留在 panel.html 中，由 panel.css 独立隐藏，避免重复渲染。
    assert!(PANEL_HTML.contains("id=\"bridge-badge\""));
    assert!(PANEL_HTML.contains("id=\"bridge-strip-note\""));
    assert!(PANEL_CSS.contains(".bridge-strip--quad #bridge-badge"));
    assert!(PANEL_CSS.contains(".bridge-strip--quad #bridge-strip-note"));
    // app.js 仍保留给旧页面的兜底管线（本包不改 app.js）。
    assert!(APP_JS.contains("function startPanelBridgeBadge()"));
}

#[test]
fn dashboard_and_panel_guide_entries_share_one_contract() {
    let index_guides = guide_anchors(INDEX_HTML);
    let panel_guides = guide_anchors(PANEL_HTML);
    assert_eq!(
        index_guides.len(),
        1,
        "index.html must expose the /guide entry from the ? help dialog"
    );
    assert_eq!(
        panel_guides.len(),
        2,
        "panel.html must expose /guide from both the more menu and the help popover"
    );
    for (label, anchors) in [("index.html", &index_guides), ("panel.html", &panel_guides)] {
        for anchor in anchors {
            assert!(
                anchor.contains("href=\"/guide\""),
                "{label} /guide anchor must target the server route: {anchor}"
            );
            assert!(
                anchor.contains("target=\"_blank\""),
                "{label} /guide anchor must open in a new window/tab: {anchor}"
            );
            assert!(
                anchor.contains("rel=\"noopener\""),
                "{label} /guide anchor must keep rel=noopener: {anchor}"
            );
            assert!(
                !anchor.contains("docs/") && !anchor.contains("../web/") && !anchor.contains("file:"),
                "{label} /guide anchor must not point at a repo-relative file: {anchor}"
            );
        }
    }
    for (label, html) in [("index.html", INDEX_HTML), ("panel.html", PANEL_HTML)] {
        assert!(
            !html.contains("docs/agent-hub-使用指南.html"),
            "{label} must link /guide instead of the raw guide file"
        );
    }
    assert!(
        INDEX_HTML.contains(
            "<a class=\"btn btn--sm btn--primary help-guide-link\" href=\"/guide\""
        )
    );
    assert!(PANEL_HTML.contains(
        "<a id=\"guide-link\" class=\"menu-item\" href=\"/guide\" target=\"_blank\" rel=\"noopener\" role=\"menuitem\""
    ));
    assert!(PANEL_HTML.contains("<a class=\"help-link\" href=\"/guide\""));
}

#[test]
fn styles_css_dashboard_only_rules_do_not_leak_into_the_panel() {
    let rule = css_rule_containing(
        STYLES_CSS,
        ".app-shell .stale-banner {",
        "margin-bottom: var(--space-2);",
    );
    assert!(
        rule.contains("margin-bottom: var(--space-2);"),
        "dashboard stale-banner spacing must be scoped to .app-shell: {rule}"
    );
    assert!(
        !lf_newlines(STYLES_CSS).contains("\n.stale-banner {\n  margin-bottom"),
        "the dashboard stale-banner rule must not stay unscoped and leak into /panel"
    );
    assert!(STYLES_CSS.contains(".stale-banner-btn {"));
    assert!(PANEL_CSS.contains(".stale-banner,"));
    assert!(PANEL_CSS.contains("border-bottom-color: var(--panel-warn-line);"));
    let tokens_css_at = PANEL_HTML
        .find("href=\"/assets/tokens.css\"")
        .expect("tokens.css link");
    let panel_css_at = PANEL_HTML
        .find("href=\"/assets/panel.css\"")
        .expect("panel.css link");
    assert!(
        tokens_css_at < panel_css_at,
        "/panel must load tokens.css before panel.css"
    );
    assert!(
        !PANEL_HTML.contains("href=\"/assets/styles.css\""),
        "/panel must not load dashboard styles.css; panel.css owns its bridge fallback hiding rules"
    );
    assert!(PANEL_CSS.contains(".bridge-strip--quad #bridge-badge"));
    assert!(PANEL_CSS.contains(".bridge-strip--quad #bridge-strip-note"));
}

#[test]
fn cross_face_assets_stay_free_of_inter_legacy_terms_and_machine_paths() {
    let assets: [(&str, &str); 11] = [
        ("web/index.html", INDEX_HTML),
        ("web/panel.html", PANEL_HTML),
        ("web/assets/tokens.css", TOKENS_CSS),
        ("web/assets/app.css", APP_CSS),
        ("web/assets/panel.css", PANEL_CSS),
        ("web/assets/styles.css", STYLES_CSS),
        ("web/assets/app.js", APP_JS),
        ("web/assets/panel.js", PANEL_JS),
        (
            "web/assets/favicon.svg",
            include_str!("../web/assets/favicon.svg"),
        ),
        ("docs/agent-hub-使用指南.html", GUIDE_HTML),
        ("src/server/web.rs", include_str!("../src/server/web.rs")),
    ];
    for (label, source) in assets {
        let lower = source.to_ascii_lowercase();
        assert!(
            !lower.contains("master"),
            "{label} contains the forbidden legacy term master"
        );
        assert!(
            !lower.contains("slave"),
            "{label} contains the forbidden legacy term slave"
        );
        assert!(
            !source.contains("C:\\Users\\")
                && !source.contains("/Users/")
                && !source.contains("/home/"),
            "{label} leaks a machine-local absolute path"
        );
        assert!(
            !source.contains("\"Inter\"") && !source.contains("'Inter'"),
            "{label} still references the unused Inter font"
        );
        for line in source.lines() {
            if line.contains("font-family:")
                || line.contains("--font-sans:")
                || line.contains("--font-mono:")
            {
                assert!(
                    !line.contains("Inter"),
                    "{label} still declares Inter in a font stack: {line}"
                );
            }
        }
        assert!(
            !has_bare_px_font_size(source),
            "{label} has a literal px font-size outside the shared --fs-* scale"
        );
    }
}

fn case_labels(region: &str) -> Vec<&str> {
    let mut labels = Vec::new();
    let mut rest = region;
    while let Some(pos) = rest.find("case '") {
        let after = &rest[pos + "case '".len()..];
        let Some(end) = after.find('\'') else {
            break;
        };
        let label = &after[..end];
        if after[end + 1..].trim_start().starts_with(':') {
            labels.push(label);
        }
        rest = &after[end + 1..];
    }
    labels
}

/// 静态 HTML / 模板里的 `data-action="..."` 值；跳过运行期插值的 `${...}`。
fn static_data_actions(source: &str) -> Vec<&str> {
    let mut actions = Vec::new();
    let mut rest = source;
    while let Some(pos) = rest.find("data-action=\"") {
        let after = &rest[pos + "data-action=\"".len()..];
        let Some(end) = after.find('"') else {
            break;
        };
        let action = &after[..end];
        if !action.contains("${") {
            actions.push(action);
        }
        rest = &after[end + 1..];
    }
    actions
}

#[test]
fn dashboard_and_panel_action_handlers_cover_every_static_control_without_duplicates() {
    let app_handler = APP_JS
        .split("function handleActionClick(event)")
        .nth(1)
        .expect("app.js handleActionClick")
        .split("function handleActionKeydown(")
        .next()
        .expect("app.js handleActionClick end");
    let panel_handler = PANEL_JS
        .split("function handleAction(trigger)")
        .nth(1)
        .expect("panel.js handleAction")
        .split("function bindDialog(")
        .next()
        .expect("panel.js handleAction end");
    for (label, handler, sources) in [
        (
            "app.js",
            app_handler,
            [("index.html", INDEX_HTML), ("app.js templates", APP_JS)],
        ),
        (
            "panel.js",
            panel_handler,
            [("panel.html", PANEL_HTML), ("panel.js templates", PANEL_JS)],
        ),
    ] {
        let labels = case_labels(handler);
        let unique: HashSet<&str> = labels.iter().copied().collect();
        assert_eq!(
            unique.len(),
            labels.len(),
            "{label} duplicates an action handler case"
        );
        for (source_label, source) in sources {
            for action in static_data_actions(source) {
                assert!(
                    unique.contains(action),
                    "{label} does not handle data-action=\"{action}\" from {source_label}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// REQ-POLISH-01 / WP-POLISH-02 · 主工作台 KPI/侧栏对齐、去装饰竖条与弹窗文案精修
// ---------------------------------------------------------------------------

#[test]
fn polish02_kpi_sidebar_topbar_modal_and_help_contracts() {
    let app_css_lf = lf_newlines(APP_CSS);
    let app_js_lf = lf_newlines(APP_JS);
    let styles_lf = lf_newlines(STYLES_CSS);

    // F9：桌面 KPI 条重新分配弹性列宽，活跃需求单瓦片在 1440px 不再被截成「已收...」。
    let kpi_strip = css_rule_containing(APP_CSS, ".status-panel {", "height: 44px;");
    assert!(
        kpi_strip.contains(
            "grid-template-columns: minmax(0, 1.08fr) minmax(0, 1.21fr) minmax(0, 0.86fr) minmax(260px, 1fr);"
        ),
        "desktop KPI columns must give 活跃需求单 enough room: {kpi_strip}"
    );
    assert!(
        !kpi_strip.contains("repeat(2, minmax(0, 0.8fr))"),
        "the equal-width notes columns caused the 已收... truncation"
    );
    assert!(
        css_rule_containing(
            APP_CSS,
            "@media (min-width: 1181px) and (max-width: 1415px) {",
            "grid-template-columns: 286px minmax(0, 1fr) minmax(0, 0.86fr) 262px;"
        )
        .contains("grid-template-columns: 286px minmax(0, 1fr) minmax(0, 0.86fr) 262px;"),
        "narrow desktop (1181–1415px) must protect the occupancy and control tiles"
    );
    assert!(
        css_rule_containing(APP_CSS, ".stat-tile--occupancy .meter {", "repeating-linear-gradient")
            .contains("width: 48px;"),
        "the occupancy meter should leave room for both numeric notes at 1440px"
    );

    // F9：≤1080 / ≤760 豁免 #stat-decisions-note 隐藏；更窄时审阅席计数让位给可点击的「已批 N」。
    assert_eq!(
        APP_CSS.matches("#stat-decisions-note {").count(),
        2,
        "both the ≤1080 and ≤760 media blocks must exempt the decisions note"
    );
    assert!(
        css_rule_containing(APP_CSS, "#stat-decisions-note {", "display: block;")
            .contains("display: block;")
    );
    assert!(
        css_rule_containing(APP_CSS, ".kpi-architect-note {", "display: none;")
            .contains("display: none;")
    );
    assert!(APP_JS
        .contains("<span class=\"kpi-architect-note\">审阅席 ${formatNumber(openArchitect)} · </span>"));
    assert!(APP_JS.contains("if (decisionNote) decisionNote.innerHTML = decisionNoteParts.join('');"));
    assert!(INDEX_HTML.contains("id=\"stat-decisions-note\""));
    assert!(APP_JS.contains("data-action=\"open-resolved-decisions\""));
    assert!(APP_JS.contains("function openResolvedDecisionsModal()"));

    // F14：KPI 标签与单位共用基线（整行 baseline 对齐 + 等高行盒），修复 +2.08px 错位。
    let stat_row = css_rule_containing(APP_CSS, ".stat-tile {", "align-items: baseline;");
    assert!(stat_row.contains("align-items: baseline;"));
    assert!(stat_row.contains("flex-wrap: wrap;"));
    assert!(stat_row.contains("align-content: center;"));
    let stat_label = css_rule_containing(APP_CSS, ".stat-label {", "font-size: var(--fs-13);");
    assert!(
        stat_label.contains("line-height: 1.2;"),
        "stat label needs a fixed line box: {stat_label}"
    );
    assert!(
        css_rule_containing(APP_CSS, ".stat-note {", "line-height: 1.2;").contains("line-height: 1.2;")
    );
    assert!(
        css_rule_containing(APP_CSS, ".stat-tile--occupancy .meter {", "align-self: center;")
            .contains("align-self: center;"),
        "occupancy meter must stay vertically centered in the baseline row"
    );

    // F15：侧栏空态虚线框抵消滚动条预留的 2px 右内边距，与分组汇总按钮同宽。
    assert!(css_rule_containing(
        APP_CSS,
        ".initiative-list > .initiative-list-empty {",
        "margin-right: -2px;"
    )
    .contains("margin-right: -2px;"));
    assert!(
        css_rule_containing(APP_CSS, ".initiative-list {", "padding-right: 2px;")
            .contains("padding-right: 2px;")
    );
    assert!(css_rule_containing(APP_CSS, ".sidebar-summary-btn {", "width: 100%;").contains("width: 100%;"));

    // F17：五处非裁决选中态不再画左侧竖条；裁决卡 ::before 语义色条保留。
    for selector in [
        ".pkg-card.is-selected {",
        ".session-card.is-active {",
        ".list-row.is-selected {",
        ".initiative-item.is-selected {",
        ".sidebar-summary-btn.is-selected {",
    ] {
        let rule = css_rule_containing(APP_CSS, selector, "background: var(--accent-soft);");
        assert!(!rule.contains("box-shadow: inset"), "{selector} still draws a left bar");
    }
    assert!(!app_css_lf.contains("box-shadow: inset 3px 0 0 var(--accent)"));
    assert!(css_rule_containing(APP_CSS, ".decision-card::before {", "background: var(--kind);")
        .contains("width: 3px;"));

    // F18：桥接徽标跨断点一致按「已配置交付席 + 连接数」展示，窄屏不再隐藏计数。
    assert!(
        !styles_lf.contains(".bridge-end-count {\n    display: none;"),
        "cross-breakpoint bridge chips must keep connection counts visible"
    );
    assert!(
        !STYLES_CSS.contains("max-width: 240px"),
        "the ≤1180px cap that dropped counts and squeezed chips must be gone"
    );
    assert!(STYLES_CSS.contains(".bridge-end-count {"));
    assert!(APP_JS.contains("selected.has(end.seat) || end.kind === 'online'"));
    assert!(APP_JS
        .contains("<span class=\"bridge-end-count\">${end.count === null ? '—' : esc(formatNumber(end.count))}</span>"));

    // F18：390px 第二行工具条统一 32px 高 / 1px 描边 / 左留白；桥接 chip 保持可读密度。
    let media_560 = app_css_lf
        .rsplit("@media (max-width: 560px)")
        .next()
        .expect("560 media block");
    for needle in [
        "#kpi-toggle,\n  #harness-btn {\n    height: 32px;\n    border: 1px solid var(--line);\n    border-radius: var(--radius-md);\n    background: var(--surface);\n    color: var(--text-soft);\n  }",
        "#kpi-toggle:hover,\n  #harness-btn:hover {",
        "#harness-btn {\n    order: 8;\n    padding: 0 8px;\n  }",
        "#bridge-badge {\n    order: 9;\n    flex: 0 1 auto;\n    min-width: 0;\n    max-width: 100%;\n    height: 32px;\n    margin-left: auto;\n    padding: 0 6px;\n    overflow: hidden;\n  }",
        "#bridge-badge.has-chips {\n    gap: 4px;\n    padding: 0 6px;\n  }",
        "#bridge-badge .bridge-badge-items {\n    gap: 2px;\n  }",
        "#bridge-badge .bridge-end {\n    gap: 2px;\n    padding: 1px 3px;\n    font-size: var(--fs-11);\n  }",
    ] {
        assert!(media_560.contains(needle), "390px tool-row style drifted: {needle}");
    }

    // F12：openModal 支持 infoOnly —— 无「取消」、单颗中性「关闭」、不闪「处理中…」，已应用到已批裁决历史。
    let open_modal = app_js_lf
        .split("function openModal(options)")
        .nth(1)
        .expect("openModal body")
        .split("function fieldLabelHtml(")
        .next()
        .expect("openModal end");
    for needle in [
        "const infoOnly = Boolean(options.infoOnly);\n    const submitDisabled = Boolean(options.submitDisabled);",
        "modal--info-only",
        "const footHtml = infoOnly",
        "? `<button type=\"button\" class=\"btn\" data-modal-close>${esc(options.submitLabel || '关闭')}</button>`",
        "<button type=\"button\" class=\"btn\" data-modal-close>取消</button>",
        "id=\"modal-submit\"",
        "if (infoOnly) {\n        modal.close();\n        return;\n      }",
        "if (!submitButton || submitButton.disabled) return;",
        "(infoOnly ? modal.querySelector('.modal-foot [data-modal-close]') : null)",
    ] {
        assert!(
            open_modal.contains(needle),
            "openModal missing infoOnly/submitDisabled contract: {needle}"
        );
    }
    let resolved_modal = app_js_lf
        .split("function openResolvedDecisionsModal()")
        .nth(1)
        .expect("openResolvedDecisionsModal body")
        .split("const HARNESS_ORDER = [")
        .next()
        .expect("openResolvedDecisionsModal end");
    assert!(
        resolved_modal.contains("infoOnly: true,"),
        "resolved history modal must be info-only"
    );
    assert!(
        !resolved_modal.contains("onSubmit:"),
        "read-only history modal must not wire a submit handler"
    );
    assert!(styles_lf.contains(".modal--info-only .modal-foot {"));

    // F13/F19：用户可见模态、提示与徽标说明改用中文业务术语；原始码只进折叠的「技术信息」。
    for legacy in [
        "title=\"调用 POST /api/usage/sync-architect，只读解析审阅席日志并幂等写入 Token 账本\"",
        "（PATCH /api/initiatives/${initiativeId}）",
        "should_rotate = true：后端建议轮转会话",
        "should_rotate = false：后端未要求轮转",
        "仅 ACTIVE 需求单可新增工作包",
        "仅 ACTIVE 需求单可收口",
        "需求单不是 ACTIVE 状态，不能修订蓝图",
        "需求单不是 ACTIVE 状态，不能锁定蓝图",
        "所有未完成工作包与 OPEN 裁决单",
        "只能通过 BLUEPRINT_BOUNDARY 裁决单由主人修订",
        "修订蓝图（seat=architect）",
        "锁定时会把 DRAFT 工作包按依赖转入 READY_FOR_DEV 或 BLOCKED_BY_DEP",
    ] {
        assert!(
            !APP_JS.contains(legacy),
            "internal enum/API path leaked into visible copy: {legacy}"
        );
    }
    for needle in [
        "只读解析审阅席日志，把 Token 消耗幂等写入双席账本",
        "上下文用量或推进轮已达水位，后端建议轮转会话",
        "仅「进行中」的需求单可新增工作包。",
        "仅「进行中」的需求单可收口。",
        "需求单不在进行中，不能修订蓝图。",
        "需求单不在进行中，不能锁定蓝图。",
        "所有未完成工作包与待裁决单都会被关闭为已取消状态",
        "只能由主人通过「蓝图越界」裁决单修订。",
        "锁定时会把「草稿」工作包按依赖转入「待开发」或「等待依赖」",
        "renderTechInfoDetails('seat: architect · kind: BLUEPRINT_BOUNDARY')",
        "renderTechInfoDetails('DRAFT → READY_FOR_DEV / BLOCKED_BY_DEP · BLUEPRINT_BOUNDARY')",
        "renderTechInfoDetails('OPEN（待裁决） → CANCELLED（已取消）')",
    ] {
        assert!(
            APP_JS.contains(needle),
            "human-business-term copy missing: {needle}"
        );
    }

    // F20：清理弹窗内联样式迁入 styles.css；桥接离线（dshCount === 0）禁用提交，POST 载荷协议保持不变。
    let cleanup_modal = app_js_lf
        .split("function openCleanupDshSessionsModal(initiativeId)")
        .nth(1)
        .expect("openCleanupDshSessionsModal body")
        .split("function openEditConcurrencyModal(initiativeId)")
        .next()
        .expect("openCleanupDshSessionsModal end");
    assert!(
        !cleanup_modal.contains("style=\""),
        "cleanup modal still has inline style attributes"
    );
    for needle in [
        "const bridgeOffline = dshCount === 0;",
        "submitDisabled: bridgeOffline,",
        "submitDisabledHint:",
        "class=\"dsh-cleanup-fieldset\"",
        "class=\"field-label dsh-cleanup-legend\"",
        "class=\"dsh-cleanup-option\"",
        "class=\"dsh-cleanup-radio\"",
        "class=\"dsh-cleanup-option-copy\"",
        "class=\"dsh-cleanup-danger\"",
        "class=\"form-hint dsh-cleanup-hint\"",
        "method: 'POST',",
        // WP-POLISH-06 跨面收口：WP-POLISH-05 把真实回执的 wait_ms 并入同一载荷，
        // 旧的 `{ action }` 断言已过时；完整双向协议由下方 WP-POLISH-06 跨面测试锁定。
        "body: { action, wait_ms: waitMs },",
    ] {
        assert!(
            cleanup_modal.contains(needle),
            "cleanup modal contract missing: {needle}"
        );
    }
    for rule in [
        ".dsh-cleanup-fieldset {",
        ".dsh-cleanup-legend {",
        ".dsh-cleanup-option {",
        ".dsh-cleanup-option:hover {",
        ".dsh-cleanup-radio {",
        ".dsh-cleanup-option-copy {",
        ".dsh-cleanup-option-copy strong {",
        ".dsh-cleanup-option-copy strong.dsh-cleanup-danger {",
        ".dsh-cleanup-option .field-hint {",
        ".dsh-cleanup-hint {",
    ] {
        assert!(
            STYLES_CSS.contains(rule),
            "styles.css missing cleanup modal style: {rule}"
        );
    }

    // F20：帮助弹窗使用按看板五列分组的单一 11 状态图例，不再重复列两遍。
    assert!(INDEX_HTML.contains("11 个工作包状态图例 · 按看板五列分组"));
    assert!(INDEX_HTML.contains("class=\"help-status-legend\""));
    assert!(!INDEX_HTML.contains("help-status-families"));
    assert!(!APP_CSS.contains(".help-status-families"));
}

// ---------------------------------------------------------------------------
// REQ-POLISH-01 / WP-POLISH-06 · 跨面联调收口与全量回归门禁（v0.7.0 发布前终验）
// ---------------------------------------------------------------------------

#[test]
fn wp_polish_06_cleanup_modal_merges_offline_guard_styles_and_real_receipt_contract() {
    let app_js_lf = lf_newlines(APP_JS);
    let styles_lf = lf_newlines(STYLES_CSS);
    let cleanup_modal = app_js_lf
        .split("function openCleanupDshSessionsModal(initiativeId)")
        .nth(1)
        .expect("openCleanupDshSessionsModal body")
        .split("function openEditConcurrencyModal(initiativeId)")
        .next()
        .expect("openCleanupDshSessionsModal end");

    // WP-POLISH-02（F20）合入成果：样式类替代内联样式，桥接离线（dshCount === 0）时禁用提交。
    for needle in [
        "const dshCount = Number(state.status?.sse_subscribers_by_client?.dsh_bridge || 0);",
        "const bridgeOffline = dshCount === 0;",
        "submitDisabled: bridgeOffline,",
        "submitDisabledHint: 'DSH 桥接当前离线，暂时无法下发清理指令',",
        "class=\"dsh-cleanup-fieldset\"",
        "class=\"field-label dsh-cleanup-legend\"",
        "class=\"dsh-cleanup-option\"",
        "class=\"dsh-cleanup-radio\"",
        "class=\"dsh-cleanup-option-copy\"",
        "class=\"dsh-cleanup-danger\"",
        "class=\"form-hint dsh-cleanup-hint\"",
    ] {
        assert!(
            cleanup_modal.contains(needle),
            "WP-POLISH-02 offline-guard/style contract lost in the integrated cleanup modal: {needle}"
        );
    }
    assert!(
        !cleanup_modal.contains("style=\""),
        "WP-POLISH-02 contract lost: cleanup modal inline style attributes came back"
    );
    for rule in [
        ".dsh-cleanup-fieldset {",
        ".dsh-cleanup-legend {",
        ".dsh-cleanup-option {",
        ".dsh-cleanup-radio {",
        ".dsh-cleanup-option-copy {",
        ".dsh-cleanup-option-copy strong.dsh-cleanup-danger {",
        ".dsh-cleanup-option .field-hint {",
        ".dsh-cleanup-hint {",
    ] {
        assert!(
            styles_lf.contains(rule),
            "WP-POLISH-02 contract lost: styles.css missing cleanup modal rule {rule}"
        );
    }

    // WP-POLISH-05 合入成果：wait_ms = 15000 等真实回执，按成功/跳过/失败数与首条失败原因展示，
    // 超时与无回执降级为警告，不再出现未收到回执就报成功的假提示。
    for needle in [
        "const waitMs = 15000;",
        "body: { action, wait_ms: waitMs },",
        "const results = Array.isArray(res && res.results) ? res.results : [];",
        "const firstFailure = results.find((item) => item && item.status === 'failed' && item.reason);",
        "const fallbackReason = action === 'delete' ? '未检测到 DSH 删除接口' : '未检测到 DSH 归档接口';",
        "const requested = Number(res && res.requested) || 0;",
        "const succeeded = Number(res && res.succeeded) || 0;",
        "const skipped = Number(res && res.skipped) || 0;",
        "const failed = Number(res && res.failed) || 0;",
        "if (res && res.completed === true && failed === 0) {",
        "if (res && res.completed === true && failed > 0 && succeeded > 0) {",
        "if (res && res.completed === true && failed > 0) {",
        "if (res && res.timed_out === true) {",
        "toast(`${initiativeCode}：未发现待清理会话（成功 0 个 / 跳过 0 个），无需${verb}。`, 'success');",
        "toast(`DSH 会话${verb}完成（${initiativeCode}）：成功 ${succeeded} 个 / 跳过 ${skipped} 个。`, 'success');",
        "toast(`DSH 会话${verb}部分失败（${initiativeCode}）：成功 ${succeeded} 个 / 跳过 ${skipped} 个 / 失败 ${failed} 个；首条失败原因：${failureReason || fallbackReason}。`, 'warn');",
        "toast(`DSH 会话${verb}失败（${initiativeCode}）：失败 ${failed} 个 / 成功 0 个 / 跳过 ${skipped} 个；原因：${failureReason || fallbackReason}。`, 'error');",
        "toast(`已向 DSH 下发${verb}指令（${initiativeCode}：${res.session_count || 0} 个已登记会话），但 ${Math.round(waitMs / 1000)} 秒内未收到 DSH 回执；请在 DSH 侧确认清理结果。`, 'warn');",
        "toast(`已向 DSH 下发${verb}指令（${initiativeCode}：${res.session_count || 0} 个已登记会话，${res.work_package_count || 0} 个工作包），尚未收到执行回执。`, 'warn');",
    ] {
        assert!(
            cleanup_modal.contains(needle),
            "WP-POLISH-05 receipt contract lost in the integrated cleanup modal: {needle}"
        );
    }

    // 杜绝假成功：success 只允许出现在 `completed === true && failed === 0` 的两个分支内。
    let completed_guard = cleanup_modal
        .find("if (res && res.completed === true && failed === 0) {")
        .expect("completed-without-failure guard");
    let first_success = cleanup_modal
        .find("`, 'success');")
        .expect("success toast");
    assert!(
        first_success > completed_guard,
        "success toast must stay guarded by the real-receipt branch"
    );
    assert_eq!(
        cleanup_modal.matches("`, 'success');").count(),
        2,
        "only the two completed-without-failure branches may report success"
    );
    assert_eq!(
        cleanup_modal.matches("`, 'warn');").count(),
        3,
        "partial failure / timeout / missing receipt must warn instead of claiming success"
    );
    assert_eq!(
        cleanup_modal.matches("`, 'error');").count(),
        1,
        "the all-failed branch must surface an error"
    );
    assert!(
        !cleanup_modal.contains("res.initiative_code || initiative.code"),
        "the legacy unguarded optimistic toast must stay removed"
    );
}

#[test]
fn wp_polish_06_panel_stays_self_contained_after_wave_two_merges() {
    let panel_html = lf_newlines(PANEL_HTML);
    let panel_js = lf_newlines(PANEL_JS);

    // WP-POLISH-03（F11）：/panel 只保留自己的 tokens.css + panel.css + panel.js，不加载工作台资产。
    assert!(panel_html.contains("href=\"/assets/tokens.css\""));
    assert!(panel_html.contains("href=\"/assets/panel.css\""));
    assert!(panel_html.contains("src=\"/assets/panel.js\""));
    for forbidden in ["app.js", "app.css", "styles.css", "/assets/app"] {
        assert!(
            !panel_html.contains(forbidden),
            "/panel regressed after integration: panel.html references dashboard asset token {forbidden}"
        );
    }
    assert_eq!(
        panel_html.matches("<script").count(),
        1,
        "/panel must keep exactly one external script tag"
    );
    assert_eq!(
        panel_html.matches("rel=\"stylesheet\"").count(),
        2,
        "/panel must keep exactly tokens.css + panel.css stylesheets"
    );
    assert!(
        !panel_js.contains("window.__AH_PANEL_BRIDGE_OWNER__")
            && !panel_js.contains("shieldBridgeClusterFromLegacyTakeover")
            && !panel_js.contains("Object.defineProperty(cluster"),
        "/panel regressed: app.js ownership takeover shim is back in panel.js"
    );
    // 小窗核心入口仍由 panel.js 自持，不依赖 app.js 的全局函数。
    for needle in [
        "function applySubscribersSnapshot(raw) {",
        "function refreshAll(options = {}) {",
        "function renderPanelBridgeCluster() {",
        "function renderBridgeBadge() {",
        "function renderAll() {",
        "function handleAction(trigger) {",
    ] {
        assert!(
            panel_js.contains(needle),
            "/panel regressed: panel.js missing self-contained entry {needle}"
        );
    }

    // 三张页面的 live DOM 都必须保持唯一 id（WP-POLISH-01 修掉的重复 harness id 不得回归）。
    assert_unique_ids(&strip_templates(INDEX_HTML), "index.html live DOM");
    assert_unique_ids(&panel_html, "panel.html");
    assert_unique_ids(GUIDE_HTML, "usage guide");
}
