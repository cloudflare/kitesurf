use super::*;
use crate::dom::TestDom;

fn hint(dom: &TestDom, node: NodeId, prop: PropertyId) -> Option<String> {
    collect_presentational_hints(dom, node)
        .into_iter()
        .rfind(|(id, _)| *id == prop)
        .map(|(_, value)| value)
}

fn assert_hint(dom: &TestDom, node: NodeId, prop: PropertyId, expected: &str) {
    assert_eq!(hint(dom, node, prop).as_deref(), Some(expected));
}

fn check(tag: &str, attrs: &[(&str, &str)], expected: &[(PropertyId, &str)]) {
    let mut dom = TestDom::new();
    let node = element(&mut dom, tag, attrs);
    for &(prop, value) in expected {
        assert_hint(&dom, node, prop, value);
    }
}

fn element(dom: &mut TestDom, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
    let node = dom.create_element(tag);
    for (name, value) in attrs {
        dom.set_attr(node, name, value);
    }
    node
}

#[test]
fn presentational_hint_attr_names() {
    for &attr in PRESENTATIONAL_HINT_ATTRS {
        assert!(is_presentational_hint_attr(attr), "{attr}");
        let upper = attr.to_ascii_uppercase();
        assert!(is_presentational_hint_attr(&upper), "{upper}");
    }
    let plain = [
        "",
        "class",
        "id",
        "href",
        "src",
        "style",
        "data-x",
        "aria-label",
        "role",
        "name",
        "value",
        "title",
        "alt",
        "rel",
        "target",
        "tabindex",
    ];
    for attr in plain {
        assert!(!is_presentational_hint_attr(attr), "{attr}");
    }
    assert!(SVG_PRESENTATION_ATTRS.is_sorted());
    for attr in SVG_PRESENTATION_ATTRS {
        assert!(is_presentational_hint_attr(attr), "{attr}");
    }
}

#[test]
fn table_and_cell_hints() {
    let mut dom = TestDom::new();
    let attrs = [
        ("border", "2"),
        ("cellspacing", "5"),
        ("cellpadding", "7"),
        ("bgcolor", "ff0000"),
    ];
    let table = element(&mut dom, "table", &attrs);
    let cell = element(&mut dom, "td", &[("width", "50%")]);
    dom.append_child(table, cell);
    assert_hint(&dom, table, BorderTopWidth, "2px");
    assert_hint(&dom, table, BorderTopStyle, "outset");
    assert_hint(&dom, table, BorderSpacing, "5px");
    assert_hint(&dom, table, BackgroundColor, "#ff0000");
    assert_hint(&dom, cell, Width, "50%");
    assert_hint(&dom, cell, PaddingLeft, "7px");
}

#[test]
fn table_and_cell_parsers() {
    check("table", &[("border", "+5")], &[(BorderTopWidth, "5px")]);
    check("table", &[("border", " 5 ")], &[(BorderTopWidth, "5px")]);
    check(
        "table",
        &[("rules", "rows")],
        &[(BorderCollapse, "collapse"), (BorderTopStyle, "hidden")],
    );
    check("table", &[("border", "0"), ("rules", "rows")], &[]);
    check(
        "table",
        &[("border", "5"), ("rules", "rows")],
        &[(BorderTopWidth, "5px"), (BorderTopStyle, "outset")],
    );
    check(
        "table",
        &[("border", "1"), ("bordercolor", "transparent")],
        &[(BorderTopStyle, "outset")],
    );
    check("table", &[("width", "0")], &[]);
    check("table", &[("cellspacing", "5%")], &[]);
    check("td", &[("width", "0")], &[]);
    check("td", &[("height", "0%")], &[]);
    let mut dom = TestDom::new();
    let table = element(&mut dom, "table", &[("bordercolor", "red")]);
    assert_hint(&dom, table, BorderTopStyle, "solid");
    assert_hint(&dom, table, BorderTopColor, "red");
    for (value, expected) in [
        ("", None),
        ("1.5", Some("1.5px")),
        ("+5", None),
        ("bogus", None),
        ("5%", Some("5%")),
    ] {
        let parent = element(&mut dom, "table", &[("cellpadding", value)]);
        let cell = element(&mut dom, "td", &[]);
        dom.append_child(parent, cell);
        assert_eq!(
            hint(&dom, cell, PaddingLeft).as_deref(),
            expected,
            "{value}"
        );
    }
}

#[test]
fn image_font_and_dir_hints() {
    let mut dom = TestDom::new();
    let img_attrs = [("width", "10"), ("hspace", "4"), ("align", "left")];
    let img = element(&mut dom, "img", &img_attrs);
    let font_attrs = [("color", "red"), ("face", "Arial"), ("size", "4")];
    let font = element(&mut dom, "font", &font_attrs);
    let dir = element(&mut dom, "div", &[("dir", "rtl")]);
    assert_hint(&dom, img, Width, "10px");
    assert_hint(&dom, img, MarginLeft, "4px");
    assert_hint(&dom, img, Float, "left");
    assert_hint(&dom, font, Color, "red");
    assert_hint(&dom, font, FontFamily, "Arial");
    assert_hint(&dom, font, FontSize, "18px");
    assert_hint(&dom, dir, Direction, "rtl");
}

#[test]
fn body_color_and_svg_hints() {
    let mut dom = TestDom::new();
    let body = element(&mut dom, "body", &[("text", "#abc"), ("bgcolor", "white")]);
    let svg_attrs = [("width", "100"), ("height", "50%"), ("display", "block")];
    let svg = element(&mut dom, "svg", &svg_attrs);
    dom.set_namespace(svg, NamespaceId::Svg);
    let text = dom.create_text("hi");
    assert!(collect_presentational_hints(&dom, text).is_empty());
    assert_hint(&dom, body, Color, "#abc");
    assert_hint(&dom, body, BackgroundColor, "white");
    assert_hint(&dom, svg, Width, "100px");
    assert_hint(&dom, svg, Height, "50%");
    assert_hint(&dom, svg, Display, "block");
}

#[test]
fn body_background_hidden_and_dir_hints() {
    check(
        "body",
        &[("marginwidth", "5%")],
        &[(MarginLeft, "5px"), (MarginRight, "5px")],
    );
    check(
        "body",
        &[("marginwidth", "1.5")],
        &[(MarginLeft, "1px"), (MarginRight, "1px")],
    );
    check(
        "body",
        &[("marginwidth", "+5")],
        &[(MarginLeft, "5px"), (MarginRight, "5px")],
    );
    check(
        "body",
        &[("leftmargin", "1")],
        &[(MarginLeft, "1px"), (MarginRight, "1px")],
    );
    check(
        "body",
        &[("topmargin", "3")],
        &[(MarginTop, "3px"), (MarginBottom, "3px")],
    );
    let mut dom = TestDom::new();
    let body = element(
        &mut dom,
        "body",
        &[("rightmargin", "2"), ("bottommargin", "4")],
    );
    assert_eq!(hint(&dom, body, MarginRight), None);
    assert_eq!(hint(&dom, body, MarginBottom), None);
    let background = element(&mut dom, "body", &[("background", r#" a"b\c.png "#)]);
    assert_hint(&dom, background, BackgroundImage, r#"url("a\"b\\c.png")"#);
    let blank = element(&mut dom, "body", &[("background", "  ")]);
    assert_eq!(hint(&dom, blank, BackgroundImage), None);
    let hidden = element(&mut dom, "div", &[("hidden", "")]);
    assert_hint(&dom, hidden, Display, "none");
    let until = element(&mut dom, "div", &[("hidden", "UNTIL-FOUND")]);
    assert_hint(&dom, until, ContentVisibility, "hidden");
    assert_eq!(hint(&dom, until, Display), None);
    let embed = element(&mut dom, "embed", &[("hidden", "")]);
    assert_hint(&dom, embed, Width, "0px");
    assert_hint(&dom, embed, Height, "0px");
    assert_eq!(hint(&dom, embed, Display), None);
    let auto = element(&mut dom, "div", &[("dir", "auto")]);
    assert_hint(&dom, auto, UnicodeBidi, "isolate");
    assert_hint(&dom, auto, Direction, "ltr");
    let bdi = element(&mut dom, "bdi", &[]);
    for (parent, text) in [(auto, "12 \u{5d0}bc"), (bdi, "\u{5d0}")] {
        let text = dom.create_text(text);
        dom.append_child(parent, text);
        assert_hint(&dom, parent, Direction, "rtl");
    }
    let search = element(&mut dom, "input", &[("type", "SEARCH"), ("dir", "auto")]);
    assert_hint(&dom, search, UnicodeBidi, "plaintext");
    let bdo = element(&mut dom, "bdo", &[("dir", "auto")]);
    assert_eq!(hint(&dom, bdo, UnicodeBidi), None);
    let bad = element(&mut dom, "body", &[("dir", "bogus")]);
    assert_hint(&dom, bad, Direction, "ltr");
    let font = element(&mut dom, "font", &[("face", "'Arial'")]);
    assert_hint(&dom, font, FontFamily, "'Arial'");
    let bad_font = element(&mut dom, "font", &[("face", "Arial;")]);
    assert_eq!(hint(&dom, bad_font, FontFamily), None);
    let rule = element(&mut dom, "hr", &[("color", ""), ("noshade", "")]);
    assert_hint(&dom, rule, BorderTopStyle, "solid");
    assert_hint(&dom, rule, BorderTopColor, "gray");
    assert_hint(&dom, rule, BackgroundColor, "gray");
    let height = element(&mut dom, "hr", &[("height", "100")]);
    assert_eq!(hint(&dom, height, Height), None);
    let size = element(&mut dom, "hr", &[("size", "+3")]);
    assert_hint(&dom, size, Height, "1px");
}

#[test]
fn added_presentational_hints() {
    check(
        "body",
        &[("marginwidth", "10")],
        &[(MarginLeft, "10px"), (MarginRight, "10px")],
    );
    check(
        "body",
        &[("marginheight", "4")],
        &[(MarginTop, "4px"), (MarginBottom, "4px")],
    );
    check(
        "body",
        &[("leftmargin", "1")],
        &[(MarginLeft, "1px"), (MarginRight, "1px")],
    );
    check(
        "body",
        &[("topmargin", "3")],
        &[(MarginTop, "3px"), (MarginBottom, "3px")],
    );
    check("center", &[("align", "center")], &[(TextAlign, "center")]);
    check("li", &[("align", "center")], &[(TextAlign, "center")]);
    check("li", &[("align", "bogus")], &[]);
    check(
        "body",
        &[("marginwidth", "12"), ("leftmargin", "40")],
        &[(MarginLeft, "12px"), (MarginRight, "12px")],
    );
    check(
        "body",
        &[("marginheight", "6"), ("topmargin", "10")],
        &[(MarginTop, "6px"), (MarginBottom, "6px")],
    );
    check("col", &[("bgcolor", "#abc")], &[(BackgroundColor, "#abc")]);
    check("tr", &[("height", "30")], &[(Height, "30px")]);
    let mut dom = TestDom::new();
    let attrs = [("frame", "hsides"), ("bordercolor", "red")];
    let table = element(&mut dom, "table", &attrs);
    assert_hint(&dom, table, BorderRightStyle, "hidden");
    assert_hint(&dom, table, BorderTopColor, "red");
    check("table", &[("rules", "rows")], &[(BorderTopStyle, "hidden")]);
    check(
        "td",
        &[("nowrap", "")],
        &[(WhiteSpaceCollapse, "collapse"), (TextWrapMode, "nowrap")],
    );
    check("td", &[("valign", "bottom")], &[(VerticalAlign, "bottom")]);
    check("td", &[("valign", "middle")], &[(VerticalAlign, "middle")]);
    check("hr", &[("noshade", "")], &[(BackgroundColor, "gray")]);
    check("hr", &[("align", "left")], &[(MarginLeft, "0")]);
    check("br", &[("clear", "left")], &[(Clear, "left")]);
    check("br", &[("clear", "all")], &[(Clear, "both")]);
    check("table", &[("align", "center")], &[(MarginLeft, "auto")]);
    let caption = element(&mut dom, "caption", &[("align", "bottom")]);
    assert_hint(&dom, caption, CaptionSide, "bottom");
    check("img", &[("border", "3")], &[(BorderLeftWidth, "3px")]);
    let img = element(&mut dom, "img", &[("width", "20"), ("height", "10")]);
    assert_hint(&dom, img, AspectRatio, "auto 20/10");
    check("img", &[("align", "middle")], &[(VerticalAlign, "middle")]);
    check("img", &[("align", "left")], &[(VerticalAlign, "top")]);
    check("input", &[("vspace", "1")], &[(MarginTop, "1px")]);
    let input = element(&mut dom, "input", &[("type", "image"), ("border", "2")]);
    assert_hint(&dom, input, BorderTopWidth, "2px");
}

#[test]
fn legacy_and_named_colors() {
    check("td", &[("bgcolor", "fff")], &[(BackgroundColor, "#0f0f0f")]);
    check("td", &[("bgcolor", "#fff")], &[(BackgroundColor, "#fff")]);
    check(
        "td",
        &[("bgcolor", "#abcd")],
        &[(BackgroundColor, "#abcd00")],
    );
    let mut dom = TestDom::new();
    let cell = element(&mut dom, "td", &[("bgcolor", "transparent")]);
    assert_eq!(hint(&dom, cell, BackgroundColor), None);
    let spaced = element(&mut dom, "td", &[("bgcolor", "  ff0000 ")]);
    assert_hint(&dom, spaced, BackgroundColor, "#ff0000");
}

#[test]
fn svg_presentation_attributes() {
    let mut dom = TestDom::new();
    let attrs = [
        ("fill", "red"),
        ("stroke-width", "2"),
        ("font-size", "12"),
        ("x", "5"),
        ("display", "none"),
    ];
    let rect = element(&mut dom, "rect", &attrs);
    dom.set_namespace(rect, NamespaceId::Svg);
    assert_hint(&dom, rect, Fill, "red");
    assert_hint(&dom, rect, StrokeWidth, "2px");
    assert_hint(&dom, rect, FontSize, "12px");
    assert_hint(&dom, rect, X, "5px");
    assert_hint(&dom, rect, Display, "none");
    for tag in ["text", "marker", "pattern", "filter"] {
        let node = element(&mut dom, tag, &[("x", "5"), ("width", "5")]);
        dom.set_namespace(node, NamespaceId::Svg);
        assert_eq!(hint(&dom, node, X), None, "{tag}");
        assert_eq!(hint(&dom, node, Width), None, "{tag}");
    }
    let circle = element(&mut dom, "circle", &[("cx", "3")]);
    dom.set_namespace(circle, NamespaceId::Svg);
    assert_hint(&dom, circle, Cx, "3px");
    let url = element(&mut dom, "rect", &[("fill", "url(#a)")]);
    dom.set_namespace(url, NamespaceId::Svg);
    assert_hint(&dom, url, Fill, "url(#a)");
    let current = element(&mut dom, "rect", &[("fill", "currentColor")]);
    dom.set_namespace(current, NamespaceId::Svg);
    assert_hint(&dom, current, Fill, "currentColor");
    let group = element(&mut dom, "g", &[("cx", "5")]);
    dom.set_namespace(group, NamespaceId::Svg);
    assert_eq!(hint(&dom, group, Cx), None);
    let div = element(&mut dom, "div", &[("fill", "red")]);
    assert_eq!(hint(&dom, div, Fill), None);
}

#[test]
fn svg_transform_attributes() {
    let mut dom = TestDom::new();
    let cases: &[(&str, &str, &str, &str)] = &[
        (
            "g",
            "transform",
            "translate(10,20)",
            "translate(10px, 20px)",
        ),
        (
            "g",
            "transform",
            "rotate(45 10 10)",
            "translate(10px, 10px) rotate(45deg) translate(-10px, -10px)",
        ),
        (
            "g",
            "transform",
            "matrix(1 0 0 1 5 5)",
            "matrix(1, 0, 0, 1, 5, 5)",
        ),
        (
            "g",
            "transform",
            "scale(2)skewX(10)",
            "scale(2) skewX(10deg)",
        ),
        ("g", "transform", "translate(10, 0)", "translate(10px, 0px)"),
        ("g", "transform", "scale(2,2)", "scale(2, 2)"),
        (
            "g",
            "transform",
            "translate (10 20)",
            "translate(10px, 20px)",
        ),
        ("g", "transform", "translate(10px,20px)", ""),
        ("g", "transform", "translate(10 20 30)", ""),
        (
            "linearGradient",
            "gradientTransform",
            "rotate(45)",
            "rotate(45deg)",
        ),
        ("pattern", "patternTransform", "scale(2)", "scale(2)"),
        ("rect", "gradientTransform", "rotate(45)", ""),
        ("linearGradient", "transform", "scale(2)", ""),
    ];
    for &(tag, attr, value, expected) in cases {
        let node = element(&mut dom, tag, &[(attr, value)]);
        dom.set_namespace(node, NamespaceId::Svg);
        let got = hint(&dom, node, Transform).unwrap_or_default();
        assert_eq!(got, expected, "{tag} {attr}={value}");
    }
}

#[test]
fn svg_shorthand_and_path_attributes() {
    let mut dom = TestDom::new();
    let path = element(&mut dom, "path", &[("d", "M 0 0 L 10 10")]);
    dom.set_namespace(path, NamespaceId::Svg);
    assert_hint(&dom, path, D, "M 0 0 L 10 10");
    let dash = element(&mut dom, "path", &[("stroke-dasharray", "5 10")]);
    dom.set_namespace(dash, NamespaceId::Svg);
    assert_hint(&dom, dash, StrokeDasharray, "5 10");
    let overflow = element(&mut dom, "g", &[("overflow", "hidden")]);
    dom.set_namespace(overflow, NamespaceId::Svg);
    assert_hint(&dom, overflow, OverflowX, "hidden");
    assert_hint(&dom, overflow, OverflowY, "hidden");
    let mask = element(&mut dom, "g", &[("mask", "url(#a)")]);
    dom.set_namespace(mask, NamespaceId::Svg);
    assert_hint(&dom, mask, MaskImage, "url(#a)");
    let variant = element(&mut dom, "text", &[("font-variant", "small-caps")]);
    dom.set_namespace(variant, NamespaceId::Svg);
    assert_hint(&dom, variant, FontVariantCaps, "small-caps");
    assert_hint(&dom, variant, FontVariantLigatures, "normal");
    let decoration = element(&mut dom, "text", &[("text-decoration", "underline red")]);
    dom.set_namespace(decoration, NamespaceId::Svg);
    assert_hint(&dom, decoration, TextDecorationLine, "underline");
    assert_hint(&dom, decoration, TextDecorationColor, "red");
    let rendering = element(&mut dom, "path", &[("color-rendering", "optimizeSpeed")]);
    dom.set_namespace(rendering, NamespaceId::Svg);
    if let Some(prop) = lookup_property("color-rendering") {
        assert_hint(&dom, rendering, prop, "optimizeSpeed");
    }
    let buffered = element(&mut dom, "path", &[("buffered-rendering", "dynamic")]);
    dom.set_namespace(buffered, NamespaceId::Svg);
    if let Some(prop) = lookup_property("buffered-rendering") {
        assert_hint(&dom, buffered, prop, "dynamic");
    }
}

#[test]
fn image_aspect_ratio_dimensions() {
    let mut dom = TestDom::new();
    let img = element(&mut dom, "img", &[("width", "100px"), ("height", "50px")]);
    assert_hint(&dom, img, AspectRatio, "auto 100/50");
    assert_hint(&dom, img, Width, "100px");
    let percent = element(&mut dom, "img", &[("width", "50%"), ("height", "10")]);
    assert_eq!(hint(&dom, percent, AspectRatio), None);
    let zero = element(&mut dom, "img", &[("width", "0"), ("height", "10")]);
    assert_hint(&dom, zero, AspectRatio, "auto 0/10");
    let canvas = element(&mut dom, "canvas", &[("width", "5%"), ("height", "10%")]);
    assert_eq!(hint(&dom, canvas, Width), None);
    assert_hint(&dom, canvas, AspectRatio, "auto 5/10");
    let valign = element(&mut dom, "img", &[("valign", "text-top")]);
    assert_eq!(hint(&dom, valign, VerticalAlign), None);
    let top = element(&mut dom, "img", &[("valign", "top")]);
    assert_hint(&dom, top, VerticalAlign, "top");
    let table = element(&mut dom, "table", &[("hspace", "5")]);
    assert_eq!(hint(&dom, table, MarginLeft), None);
}
