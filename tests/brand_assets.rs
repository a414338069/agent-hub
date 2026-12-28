const FAVICON: &str = include_str!("../web/assets/favicon.svg");
const INDEX: &str = include_str!("../web/index.html");
const PANEL: &str = include_str!("../web/panel.html");

fn inner_markup(svg: &str) -> Vec<String> {
    let start = svg.find("<svg").expect("<svg> start");
    let open_end = svg[start..].find('>').expect("<svg> opening end") + start + 1;
    let close = svg[open_end..].find("</svg>").expect("</svg> closing tag") + open_end;
    svg[open_end..close]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

fn inline_brand_marks(html: &str) -> Vec<Vec<String>> {
    html.match_indices("<svg")
        .filter_map(|(index, _)| {
            let rest = &html[index..];
            let open_end = rest.find('>')?;
            let open_tag = &rest[..open_end];
            if !open_tag.contains("class=\"boot-mark\"")
                && !open_tag.contains("class=\"brand-mark\"")
            {
                return None;
            }
            let close = rest.find("</svg>")?;
            Some(inner_markup(&rest[..close + "</svg>".len()]))
        })
        .collect()
}

#[test]
fn favicon_and_inline_brand_marks_share_the_origami_honeycomb_markup() {
    let favicon = inner_markup(FAVICON);
    let index_marks = inline_brand_marks(INDEX);
    let panel_marks = inline_brand_marks(PANEL);
    assert_eq!(index_marks.len(), 2, "index boot + topbar brand marks");
    assert_eq!(panel_marks.len(), 1, "panel topbar brand mark");
    for inline in index_marks.iter().chain(panel_marks.iter()) {
        assert_eq!(inline, &favicon, "inline SVG must match favicon.svg");
    }
    let joined = favicon.join("\n");
    assert!(FAVICON.contains("viewBox=\"0 0 36 36\""));
    assert!(joined.contains("stop-color=\"#0A6B57\""));
    assert!(joined.contains("stop-color=\"#0E8F74\""));
    assert!(joined.contains("fill=\"#F4B942\""));
    assert!(joined.contains("fill=\"#F7FCF8\""));
    assert_eq!(joined.matches("<linearGradient").count(), 1);
    assert_eq!(
        joined.matches("<path ").count(),
        6,
        "three full cells + facets"
    );
    for stale in ["currentColor", "M9 10.5", "var(--accent"] {
        assert!(
            !joined.contains(stale),
            "old brand content remains in the origami mark: {stale}"
        );
    }
    for inline in [INDEX, PANEL] {
        assert!(!inline.contains("http://") && !inline.contains("https://"));
    }
    assert!(!FAVICON.contains("href=") && !favicon.iter().any(|line| line.contains("href=")));
}
