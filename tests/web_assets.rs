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
    assert!(panel_html.contains("src=\"/assets/panel.js\""));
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
        ("/assets/panel.js", "text/javascript; charset=utf-8"),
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
const APP_JS: &str = include_str!("../web/assets/app.js");
const PANEL_JS: &str = include_str!("../web/assets/panel.js");
const INDEX_HTML: &str = include_str!("../web/index.html");
const PANEL_HTML: &str = include_str!("../web/panel.html");
const GUIDE_HTML: &str = include_str!("../docs/agent-hub-使用指南.html");
const README_MD: &str = include_str!("../README.md");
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
    for (label, html) in [("index.html", INDEX_HTML), ("panel.html", PANEL_HTML)] {
        assert!(
            html.contains("id=\"bridge-badge\""),
            "{label} must expose a dedicated bridge badge element"
        );
        assert!(
            html.contains("id=\"bridge-badge-label\""),
            "{label} must expose a visible bridge badge label"
        );
        assert!(
            html.contains("DSH 桥接未知"),
            "{label} must start at the unknown bridge state"
        );
    }

    for (label, source, client) in [
        ("app.js", APP_JS, "dashboard"),
        ("panel.js", PANEL_JS, "panel"),
    ] {
        assert!(
            source.contains(&format!("/api/events?client={client}")),
            "{label} must report client={client} on its SSE connection"
        );
        for needle in [
            "sse_subscribers_by_client",
            "Object.prototype.hasOwnProperty.call(byClient, 'dsh_bridge')",
            "return count > 0 ? 'online' : 'offline';",
            "'DSH 桥接在线'",
            "'DSH 桥接离线'",
            "'DSH 桥接未知'",
            "renderBridgeBadge",
            "bridgeBadgeKind",
        ] {
            assert!(
                source.contains(needle),
                "{label} missing bridge badge contract: {needle}"
            );
        }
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
    // DSH Desktop 卡片消费 BridgeStatus 新增字段与实时桥接在线状态。
    let card = APP_JS
        .split("function harnessCardHtml(")
        .nth(1)
        .expect("app.js harnessCardHtml")
        .split("function harnessChangeElement(")
        .next()
        .expect("harnessCardHtml body");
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
        "harnessBridgeBadgeHtml()",
    ] {
        assert!(
            card.contains(needle),
            "harnessCardHtml missing DSH plugin status contract: {needle}"
        );
    }

    // 「桥接在线」徽标由实时 SSE 快照驱动：applySubscribersSnapshot → renderBridgeBadge → updateHarnessBridgeBadge。
    let badge_helper = APP_JS
        .split("function harnessBridgeBadgeHtml()")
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
fn docs_and_installer_reflect_v030_sidebar_dual_view_and_dsh_one_click_plugin() {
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
            "0.3.0",
        ] {
            assert!(
                source.contains(needle),
                "{label} missing v0.3.0 / DSH one-click plugin doc: {needle}"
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
        "0.3 新特性",
        "看板视图",
        "已完成",
        "开发态已保护",
        "插件自动安装动作",
    ] {
        assert!(
            GUIDE_HTML.contains(needle),
            "usage guide missing v0.3.0 workspace / plugin flow: {needle}"
        );
    }
    assert!(
        README_MD.contains("0.3 看板体验"),
        "README must describe the 0.3 sidebar + dual-view workspace"
    );
    assert!(
        INSTALLER_ISS.contains("#define MyAppVersion \"0.3.0\""),
        "scripts/agent-hub.iss must bump MyAppVersion to 0.3.0"
    );
    assert!(
        !INSTALLER_ISS.contains("\"0.2.0\""),
        "scripts/agent-hub.iss still carries the old 0.2.0 version"
    );
}
