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
    assert!(panel_html.contains("href=\"/assets/panel.css\""));
    assert!(panel_html.contains("href=\"/assets/styles.css\""));
    assert!(panel_html.contains("src=\"/assets/panel.js\""));
    assert!(panel_html.contains("src=\"/assets/app.js\""));
    assert!(
        !panel_html.contains("<script>"),
        "inline scripts are forbidden by script-src 'self'"
    );
    assert!(
        !panel_html.contains(" onload=") && !panel_html.contains(" onclick="),
        "inline event handlers are forbidden"
    );
    for required_label in ["概览", "待裁决", "运行中", "打开主窗口", "退出"] {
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
    // 悬浮窗必须由 app.js 的四端模式接管，并展示四端分端计数。
    for needle in [
        "id=\"panel-bridge-cluster\"",
        "data-panel-bridge=\"dsh_bridge\"",
        "data-panel-bridge=\"pi_bridge\"",
        "data-panel-bridge=\"codex_bridge\"",
        "data-panel-bridge=\"claude_bridge\"",
        "href=\"/assets/styles.css\"",
        "src=\"/assets/app.js\"",
    ] {
        assert!(
            PANEL_HTML.contains(needle),
            "panel.html missing four-end bridge markup: {needle}"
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
        "id=\"sidebar-collapse-btn\"",
        "id=\"sidebar-reopen-btn\"",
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
    assert!(APP_CSS.contains(".sidebar-reopen {"));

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
        .split("function harnessPreviewElement()")
        .nth(1)
        .expect("app.js harnessPreviewElement")
        .split("function renderHarnessLoading()")
        .next()
        .expect("harnessPreviewElement body");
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
        INSTALLER_ISS.contains("#define MyAppVersion \"0.6.1\""),
        "scripts/agent-hub.iss must bump MyAppVersion to 0.6.1"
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
        "function harnessSavedSeats()",
        "function harnessSeatsState()",
        "function harnessDraftDirty(state)",
        "function harnessPoolChipsHtml(state)",
        "function harnessPoolStrategyText(state)",
        "function harnessPreviewSeat(harnessId)",
        "function harnessUninstallSeat(harnessId)",
        "function harnessRowHtml(item, index, seats, state, canWrite)",
        "function harnessDshDetailHtml(item, seats)",
        "function harnessPiDetailHtml(item, seats)",
        "function harnessGenericDetailHtml(item)",
        "class=\"harness-seats harness-orchestration\"",
        "aria-label=\"席位编排\"",
        "harness-orchestration-main",
        "harness-seat--architect",
        "harness-seat--pool",
        "harness-pool",
        "harness-pool-chip",
        "data-harness-pool=\"${esc(id)}\"",
        "type=\"checkbox\"",
        "harness-pool-tag",
        "自动抢单",
        "MCP",
        "harness-strategy",
        "data-harness-strategy",
        "claimed_harness",
        "交付席执行池至少保留 1 个执行端。",
        "data-harness-save-state",
        "有未保存改动",
        "class=\"harness-list\"",
        "class=\"harness-row\"",
        "harness-row-main",
        "harness-row-seats",
        "harness-row-badges",
        "harness-row-actions",
        "harness-row-detail",
        "data-harness-toggle=\"${esc(id)}\"",
        "aria-expanded=\"${expanded ? 'true' : 'false'}\"",
        "详情 ▾",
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
        "tech_leads: techLeads",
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
        !APP_JS.contains("data-harness-seat=\"tech_lead\""),
        "the only seat select is the single-choice architect select in the top orchestration area"
    );
    assert!(
        APP_JS.contains("data-harness-seat=\"architect\""),
        "the top orchestration area must keep the single-choice architect select"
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

    // 顶部编排与单行手风琴布局样式锁定。
    let orchestration = css_rule_containing(APP_CSS, ".harness-orchestration-main {", "grid-template-columns");
    assert!(orchestration.contains("minmax(150px, 190px) minmax(0, 1fr) auto;"));
    let chip = css_rule_containing(APP_CSS, ".harness-pool-chip {", "border-radius: var(--radius-pill);");
    assert!(chip.contains("display: inline-flex;"));
    let list = css_rule_containing(APP_CSS, ".harness-list {", "flex-direction: column;");
    assert!(list.contains("gap: 6px;"));
    assert!(css_rule_containing(APP_CSS, ".harness-row-main {", "flex-wrap: wrap;").contains("padding: 8px 10px;"));
    assert!(css_rule_containing(APP_CSS, ".harness-row-detail[hidden] {", "display: none;").contains("display: none;"));
    assert!(css_rule_containing(APP_CSS, ".harness-troubleshoot > summary {", "cursor: pointer;").contains("cursor: pointer;"));
    assert!(APP_CSS.contains(".harness-row-detail {"));
    assert!(APP_CSS.contains(".harness-strategy {"));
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
    // 悬浮窗由 app.js 接管四端计数，且旧 #bridge-badge/#bridge-strip-note 被隐藏，避免重复渲染。
    assert!(PANEL_HTML.contains("id=\"panel-bridge-cluster\""));
    assert!(PANEL_HTML.contains("src=\"/assets/app.js\""));
    assert!(PANEL_HTML.contains("href=\"/assets/styles.css\""));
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
        "自动交付执行池（DSH Desktop / Pi Agent / Codex CLI / Claude Code，全部带桥接自动抢单）",
        "手动 MCP 接入（Antigravity，仅 MCP 不自动抢单）",
        "harness-pool-group--auto",
        "harness-pool-group--manual",
        "仅 MCP · 不自动抢单",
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
        "harness-troubleshoot",
    ] {
        assert!(
            pi_detail.contains(needle),
            "Pi detail missing hosted runner contract: {needle}"
        );
    }
    for rule in [
        ".harness-pool-groups",
        ".harness-pool-group-label",
        ".harness-pool-group--manual",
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
