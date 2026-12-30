use super::*;
use wave_dom::sand_dom::styled_by_both;

fn find(doc: &Document, selector: &str) -> NodeId {
    doc.query_selector(doc.root(), selector)
        .expect("sel")
        .expect("node")
}

fn stylo_bg_of(cv: &style::properties::ComputedValues, urls: &mut Vec<String>) {
    use style::values::computed::Image;
    let push = |image: &Image, urls: &mut Vec<String>| {
        if let Image::Url(url) = image {
            if let Some(parsed) = url.url() {
                urls.push(parsed.as_str().to_string());
            }
        }
    };
    for image in &cv.get_background().background_image.0 {
        push(image, urls);
    }
    push(&cv.get_border().border_image_source, urls);
    for image in &cv.get_svg().mask_image.0 {
        push(image, urls);
    }
}

fn stylo_content_of(cv: &style::properties::ComputedValues, urls: &mut Vec<String>) {
    let style::values::computed::Content::Items(items) = cv.get_content() else {
        return;
    };
    let end = items.alt_start.min(items.items.len());
    for item in &items.items[..end] {
        let style::values::computed::ContentItem::Image(image) = item else {
            continue;
        };
        let style::values::generics::image::GenericImage::Url(url) = image else {
            continue;
        };
        if let Some(parsed) = url.url() {
            urls.push(parsed.as_str().to_string());
        }
    }
}

fn stylo_marker_of(cv: &style::properties::ComputedValues) -> Option<String> {
    if !cv.get_box().display.is_list_item() {
        return None;
    }
    let style::values::computed::Image::Url(url) = &cv.get_list().list_style_image else {
        return None;
    };
    Some(url.url()?.as_str().to_string())
}

/// What `collect_css_image_urls` and `collect_element_content_urls` collect in Stylo.
fn stylo_images(styles: &style::data::ElementStyles) -> (Vec<String>, Vec<String>) {
    let (mut bg, mut content) = (Vec::new(), Vec::new());
    if let Some(primary) = styles.get_primary() {
        stylo_bg_of(primary, &mut bg);
        if let Some(url) = stylo_marker_of(primary) {
            bg.push(url);
        }
        stylo_content_of(primary, &mut content);
    }
    for pseudo in wave_dom::BOX_PSEUDOS.iter() {
        if let Some(style) = styles.pseudos.get(pseudo) {
            stylo_bg_of(style, &mut bg);
            stylo_content_of(style, &mut content);
        }
    }
    (bg, content)
}

#[test]
fn clips_to_box_matches_stylo() {
    for (css, sand, stylo) in [
        ("", false, false),
        ("overflow:hidden", true, true),
        ("overflow-x:scroll;overflow-y:visible", true, true),
        ("overflow:clip", true, true),
    ] {
        let html = format!("<div style=\"{css}\"></div>");
        let (doc, styles) = styled_by_both(&html);
        let node = find(&doc, "div");
        assert_eq!(clips_to_box(&styles, node), sand, "{html}");
        assert_eq!(crate::wave_doc::clips_to_box(&doc, node), stylo, "{html}");
    }
}

#[test]
fn image_urls_match_stylo() {
    for decl in [
        "",
        "background-image:url(https://a/b)",
        "content:url(https://a/c)",
        "display:list-item;list-style-image:url(https://a/d)",
        "border-image-source:url(https://a/e)",
        "mask-image:url(https://a/f)",
    ] {
        let html = format!(
            "<style>#a::before{{content:url(https://a/p);background-image:url(https://a/q)}}</style>\
             <div id=\"a\" style=\"{decl}\"></div>"
        );
        let (doc, styles) = styled_by_both(&html);
        let node = find(&doc, "#a");
        let stylo = doc.stylo_data(node).expect("data").borrow().styles.clone();
        let (bg, content) = stylo_images(&stylo);
        let mut expected = bg.clone();
        expected.extend(content.clone());
        let mut got = Vec::new();
        collect_css_image_urls(&styles, node, &mut got);
        assert_eq!(got, expected, "{html}");
        let mut got_content = Vec::new();
        collect_element_content_urls(&styles, node, &mut got_content);
        assert_eq!(got_content, content, "{html}");
        let primary = styles.style_for(node.index() as usize);
        let mut got_bg = Vec::new();
        collect_background_urls(&styles.pool, primary, &mut got_bg);
        let mut primary_bg = Vec::new();
        if let Some(style) = stylo.get_primary() {
            stylo_bg_of(style, &mut primary_bg);
        }
        assert_eq!(got_bg, primary_bg, "{html}");
        let mut urls = Vec::new();
        let mut markers = FxHashSet::default();
        push_marker_image_url(&styles.pool, primary, &mut urls, &mut markers);
        let marker = stylo.get_primary().and_then(|cv| stylo_marker_of(cv));
        assert_eq!(urls, marker.iter().cloned().collect::<Vec<_>>(), "{html}");
        assert_eq!(
            marker_image_url(&styles.pool, primary),
            marker.as_deref(),
            "{html}"
        );
    }
}

#[test]
fn discover_css_images_reads_restyled_and_all_new() {
    let html = "<style>#a::before{background-image:url(https://a/p)}</style>\
        <div id=\"a\" style=\"background-image:url(https://a/b);display:list-item;list-style-image:url(https://a/m)\"></div>\
        <div id=\"b\" style=\"content:url(https://a/c)\"></div>";
    let (doc, styles) = styled_by_both(html);
    let mut markers = FxHashSet::default();
    let (mut urls, mut content) = (Vec::new(), Vec::new());
    discover_css_images(
        &doc,
        &styles,
        &[],
        true,
        &mut markers,
        &mut urls,
        &mut content,
    );
    let (mut want_urls, mut want_content) = (Vec::new(), Vec::new());
    for (id, links) in doc.iter_nodes() {
        if links.kind != NodeKind::Element {
            continue;
        }
        let stylo = doc.stylo_data(id).expect("data").borrow().styles.clone();
        let (bg, body) = stylo_images(&stylo);
        want_urls.extend(bg);
        want_content.extend(body);
    }
    urls.sort();
    want_urls.sort();
    assert_eq!(urls, want_urls, "{html}");
    content.sort();
    want_content.sort();
    assert_eq!(content, want_content, "{html}");
    assert_eq!(markers.len(), 1, "{html}");
    let a = find(&doc, "#a");
    let b = find(&doc, "#b");
    let (style_a, style_b) = (
        styles.style_for(a.index() as usize),
        styles.style_for(b.index() as usize),
    );
    let mut urls = Vec::new();
    let mut markers = FxHashSet::default();
    discover_css_images(
        &doc,
        &styles,
        &[Restyled {
            node: sand::NodeId(a.index()),
            pseudo: None,
            old: style_b,
            new: style_a,
        }],
        false,
        &mut markers,
        &mut urls,
        &mut content,
    );
    assert_eq!(
        urls,
        vec!["https://a/b".to_string(), "https://a/m".to_string()]
    );
}

#[test]
fn highlight_changed_matches_stylo() {
    let html = "<div id=\"a\" style=\"color:red;background-color:white\"></div>\
        <div id=\"b\" style=\"color:blue;background-color:white\"></div>\
        <div id=\"c\" style=\"color:red;background-color:white\"></div>";
    let (doc, styles) = styled_by_both(html);
    let a = find(&doc, "#a");
    let b = find(&doc, "#b");
    let c = find(&doc, "#c");
    let colors = |id: NodeId| {
        let style = doc.primary_styles(id).expect("style");
        (
            style.get_background().background_color.clone(),
            style.get_inherited_text().color,
        )
    };
    let style = |id: NodeId| styles.style_for(id.index() as usize);
    assert_eq!(
        highlight_changed(&styles.pool, Some(style(a)), Some(style(b))),
        colors(a) != colors(b)
    );
    assert_eq!(
        highlight_changed(&styles.pool, Some(style(a)), Some(style(c))),
        colors(a) != colors(c)
    );
    assert!(highlight_changed(&styles.pool, None, Some(style(a))));
    assert!(!highlight_changed(&styles.pool, None, None));
}

#[test]
fn style_change_and_draws_alike_match_stylo() {
    let cases = [
        ("color:red", "color:red"),
        ("color:red", "color:blue"),
        ("", "background:red"),
        ("", "box-shadow:0 0 3px red"),
        ("", "transform:scale(2)"),
        ("", "width:9px"),
        ("", "font-weight:700"),
        ("", "opacity:0.5"),
    ];
    for (from, to) in cases {
        let html =
            format!("<div id=\"a\" style=\"{from}\"></div><div id=\"b\" style=\"{to}\"></div>");
        let (doc, styles) = styled_by_both(&html);
        let a = find(&doc, "#a");
        let b = find(&doc, "#b");
        let old = doc.primary_styles(a).expect("style");
        let new = doc.primary_styles(b).expect("style");
        let (style_a, style_b) = (
            styles.style_for(a.index() as usize),
            styles.style_for(b.index() as usize),
        );
        let (change, structs) = crate::style_change::compare_styles(&old, &new);
        let is_repaint = matches!(change, StyleChange::Paint | StyleChange::Ink);
        let expected = if !is_repaint || !structs.box_values {
            RestyleEffect::None
        } else {
            RestyleEffect::between(&old, &new)
        };
        let got = style_change(&styles.pool, style_a, style_b);
        assert_eq!(got.change, change, "{from} to {to}");
        assert_eq!(got.effect, expected, "{from} to {to}");
        assert_eq!(
            got.changes_effects,
            is_repaint && structs.effects,
            "{from} to {to}"
        );
        let alike = crate::style_change::classify_style_change(&old, &new) == StyleChange::None
            && old.custom_properties() == new.custom_properties();
        assert_eq!(
            draws_alike(&styles.pool, Some(style_a), Some(style_b)),
            alike,
            "{from} to {to}"
        );
        assert!(!draws_alike(&styles.pool, Some(style_a), None));
    }
}

#[test]
fn filter_reach_matches_stylo() {
    for (decl, expected) in [
        ("", 0.0),
        ("filter:blur(2px)", 6.0),
        ("backdrop-filter:blur(1px)", 3.0),
    ] {
        let html = format!("<div style=\"{decl}\"></div>");
        let (doc, styles) = styled_by_both(&html);
        let node = find(&doc, "div");
        let stylo = doc.stylo_data(node).expect("data").borrow().styles.clone();
        let want = crate::paint::damage::filter_reach(&stylo);
        assert_eq!(styles_filter_reach(&styles, node), want, "{decl}");
        assert_eq!(want, expected, "{decl}");
    }
}
