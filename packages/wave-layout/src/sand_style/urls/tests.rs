use super::*;
use sand::cascade::DocumentStyles;
use super::PseudoChange::{Far, Layout, Near, None as Unchanged};
use sand::selectors::PseudoElement as SandPseudo;
use wave_dom::{Document, NodeId};

fn find(doc: &Document, selector: &str) -> NodeId {
    doc.query_selector(doc.root(), selector)
        .expect("sel")
        .expect("node")
}

#[test]
fn urls_match_stylo() {
    let set = "background-image:image-set(url(https://a/h) 1x)";
    let cases = [
        ("", &[][..], &[][..], None),
        ("content:url(https://a/a)", &["https://a/a"], &[], None),
        (
            "background-image:url(https://a/c), url(https://a/d)",
            &[],
            &["https://a/c", "https://a/d"],
            None,
        ),
        (
            "border-image-source:url(https://a/e)",
            &[],
            &["https://a/e"],
            None,
        ),
        (
            "mask-image:url(https://a/f), url(https://a/g)",
            &[],
            &["https://a/f", "https://a/g"],
            None,
        ),
        (set, &[], &[], None),
        (
            "display:list-item;list-style-image:url(https://a/j)",
            &[],
            &[],
            Some("https://a/j"),
        ),
    ];
    for (decl, content_exp, bg_exp, marker_exp) in cases {
        let html = format!("<div style=\"{decl}\"></div>");
        let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
        let style = styles.style_for(find(&doc, "div").index() as usize);
        let pool = &styles.pool;
        let (mut content, mut background) = (Vec::new(), Vec::new());
        collect_content_urls(pool, style, &mut content);
        collect_background_urls(pool, style, &mut background);
        assert_eq!(content, content_exp, "{html}");
        assert_eq!(background, bg_exp, "{html}");
        assert_eq!(marker_image_url(pool, style), marker_exp, "{html}");
        let (mut urls, mut markers) = (Vec::new(), FxHashSet::default());
        push_marker_image_url(pool, style, &mut urls, &mut markers);
        let expected: Vec<String> = marker_exp.iter().map(|url| url.to_string()).collect();
        assert_eq!(urls, expected, "{html}");
        assert_eq!(markers.len(), marker_exp.map_or(0, |_| 1), "{html}");
    }
}

#[test]
fn family_names_match_stylo() {
    let cases: [(&str, &[&str], bool); 4] = [
        ("", &["serif"], false),
        ("font-family:Foo, Bar", &["BAR"], true),
        ("font-family:serif", &["serif"], false),
        ("font-family:'My Font', sans-serif", &["My Font"], true),
    ];
    for (decl, names, expected) in cases {
        let html = format!("<div style=\"{decl}\"></div>");
        let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
        let style = styles.style_for(find(&doc, "div").index() as usize);
        let names: Vec<String> = names.iter().map(|name| (*name).to_string()).collect();
        let got = computed_names_family(&styles.pool, style, &names);
        assert_eq!(got, expected, "{html}");
    }
}

#[test]
fn same_images_matches_stylo() {
    let bg_a = "background:url(data:,a)";
    let bg_b = "background:url(data:,b)";
    let border_a = "border-image-source:url(data:,a)";
    let border_b = "border-image-source:url(data:,b)";
    let mask_a = "mask-image:url(data:,a)";
    let mask_b = "mask-image:url(data:,b)";
    let list_a = "list-style-image:url(data:,a)";
    let list_b = "list-style-image:url(data:,b)";
    let cases = [
        (bg_a, bg_a, true),
        (bg_a, bg_b, false),
        (border_a, border_b, false),
        (mask_a, mask_b, false),
        (list_a, list_b, false),
        ("color:red", "color:blue", true),
        ("display:list-item", "display:block", true),
        ("display:block", "display:list-item", false),
    ];
    for (old_decl, new_decl, expected) in cases {
        let html = format!(
                "<style>.old {{{old_decl}}} .new {{{new_decl}}}</style><div class=\"old\"></div><div class=\"new\"></div>"
            );
        let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
        let old_style = styles.style_for(find(&doc, ".old").index() as usize);
        let new_style = styles.style_for(find(&doc, ".new").index() as usize);
        let got = same_images(&styles.pool, old_style, new_style);
        assert_eq!(got, expected, "{old_decl} -> {new_decl}");
    }
}

fn pseudo_pair(
    origin: &str,
    old_decl: &str,
    new_decl: &str,
) -> (Document, DocumentStyles, NodeId, NodeId, StyleId, StyleId) {
    let html = format!(
        "<style>.old, .new {{{origin}}} .old::before {{content:\"x\";{old_decl}}} \
             .new::before {{content:\"x\";{new_decl}}}</style>\
             <div class=\"old\"></div><div class=\"new\"></div>"
    );
    let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
    let old_node = find(&doc, ".old");
    let new_node = find(&doc, ".new");
    let old_style = styles
        .pseudo_style_for(old_node.index() as usize, SandPseudo::Before)
        .expect("old");
    let new_style = styles
        .pseudo_style_for(new_node.index() as usize, SandPseudo::Before)
        .expect("new");
    (doc, styles, old_node, new_node, old_style, new_style)
}

#[test]
fn pseudo_changes_match_stylo() {
    let pos_static = "position:static";
    let pos_fixed = "position:fixed";
    let abs_a = "position:absolute;color:red";
    let abs_b = "position:absolute;color:blue";
    let cases = [
        ("", "", "", Unchanged, true),
        ("", "color:red", "color:blue", Near, true),
        ("", abs_a, abs_b, Far, false),
        ("position:relative", abs_a, abs_b, Near, true),
        ("", "width:10px", "width:20px", Layout, true),
        ("", "opacity:0.5", "opacity:1", Layout, true),
        ("", pos_static, pos_fixed, Layout, false),
    ];
    for (origin, old_decl, new_decl, expected, near_exp) in cases {
        let (_, styles, _, new_node, old_style, new_style) =
            pseudo_pair(origin, old_decl, new_decl);
        let origin_style = styles.style_for(new_node.index() as usize);
        let got = pseudo_change(&styles.pool, origin_style, Some(old_style), Some(new_style));
        assert_eq!(got, expected, "{old_decl} -> {new_decl}");
        let near = is_near_pseudo(&styles.pool, origin_style, new_style);
        assert_eq!(near, near_exp, "{old_decl} -> {new_decl}");
    }
}

#[test]
fn pseudo_change_handles_presence_and_contents() {
    let html = "<style>.a::before { content: \"x\"; color: red } .b { display: contents }</style><div class=\"a\"></div><div class=\"b\"></div>";
    let (doc, styles) = wave_dom::sand_dom::styled_by_both(html);
    let (a, b) = (find(&doc, ".a"), find(&doc, ".b"));
    let a_style = styles.style_for(a.index() as usize);
    let b_style = styles.style_for(b.index() as usize);
    let a_pseudo = styles
        .pseudo_style_for(a.index() as usize, SandPseudo::Before)
        .expect("a");
    let pool = &styles.pool;
    let changes = (
        pseudo_change(pool, a_style, None, None),
        pseudo_change(pool, a_style, None, Some(a_pseudo)),
        pseudo_change(pool, a_style, Some(a_pseudo), None),
    );
    assert_eq!(changes, (Unchanged, Layout, Layout));
    assert!(is_near_pseudo(pool, a_style, a_pseudo));
    assert!(!is_near_pseudo(pool, b_style, a_pseudo));
}
