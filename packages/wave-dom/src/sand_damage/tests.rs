use super::*;
use crate::sand_dom::styled_by_both;
use crate::{Document, NodeId};
use style::properties::generated::longhands::background_attachment::single_value::computed_value::T as Attachment;
use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use style::values::computed::{Content as SContent, FieldSizing, Image as SImage};

fn pair(old: &str, new: &str) -> (Document, DocumentStyles, NodeId, NodeId) {
    let html = format!("<div id='old' style=\"{old}\"></div><div id='new' style=\"{new}\"></div>");
    let (doc, styles) = styled_by_both(&html);
    let find = |sel: &str| {
        let found = doc.query_selector(doc.root(), sel).expect("selector");
        found.expect("node")
    };
    let (old, new) = (find("#old"), find("#new"));
    (doc, styles, old, new)
}
fn sand(styles: &DocumentStyles, node: NodeId) -> StyleId {
    styles.style_for(node.index() as usize)
}
fn stylo(doc: &Document, node: NodeId) -> ServoArc<ComputedValues> {
    doc.computed_style(node).expect("stylo style")
}
fn cv_fixed(cv: &ComputedValues) -> bool {
    let attachment = &cv.get_background().background_attachment.0;
    attachment.contains(&Attachment::Fixed)
}
fn cv_image(cv: &ComputedValues) -> bool {
    let is_url = |img: &SImage| matches!(img, SImage::Url(_));
    let background = cv.get_background().background_image.0.iter().any(is_url);
    let mask = cv.get_svg().mask_image.0.iter().any(is_url);
    let border = is_url(&cv.get_border().border_image_source);
    let list = is_url(&cv.get_list().list_style_image);
    let content = matches!(cv.get_content(), SContent::Items(_));
    background || mask || border || list || content
}
fn cv_fragment(a: &ComputedValues, b: &ComputedValues) -> bool {
    let (ab, bb) = (a.get_box(), b.get_box());
    ab.transform != bb.transform
        || ab.translate != bb.translate
        || ab.scale != bb.scale
        || ab.rotate != bb.rotate
        || ab.transform_origin != bb.transform_origin
        || ab.transform_style != bb.transform_style
        || ab.perspective != bb.perspective
        || ab.perspective_origin != bb.perspective_origin
        || a.get_position().z_index != b.get_position().z_index
        || a.guarantees_stacking_context() != b.guarantees_stacking_context()
}
fn cv_first_line(a: &ComputedValues, b: &ComputedValues) -> bool {
    let font = a.get_font() != b.get_font();
    let text = a.get_text() != b.get_text();
    !std::ptr::eq(a, b)
        && (font
            || text
            || a.get_inherited_text() != b.get_inherited_text()
            || a.get_background() != b.get_background()
            || a.get_inherited_box() != b.get_inherited_box()
            || a.get_effects() != b.get_effects())
}

#[test]
fn predicates_match_stylo() {
    let cases = [
        ("", ""),
        (
            "background-attachment:fixed",
            "background-attachment:scroll",
        ),
        ("background-image:url(a.png)", "background-image:none"),
        ("mask-image:url(m.png)", ""),
        ("border-image-source:url(b.png)", ""),
        ("list-style-image:url(l.png)", ""),
        ("content:'x'", ""),
        ("transform:translateX(2px)", ""),
        ("translate:1px", ""),
        ("z-index:2", ""),
        ("opacity:0.5", ""),
        ("color:red", "color:blue"),
        ("margin:1px", "margin:2px"),
        ("filter:blur(1px)", ""),
        ("backdrop-filter:blur(1px)", ""),
        ("contain:layout", "contain:size"),
        ("will-change:transform", "will-change:opacity"),
        ("display:none", ""),
        ("field-sizing:content", ""),
        ("container-type:size", "container-type:inline-size"),
    ];
    for (old_css, new_css) in cases {
        let case = format!("{old_css} -> {new_css}");
        let (doc, styles, old_node, new_node) = pair(old_css, new_css);
        let (old_s, new_s) = (sand(&styles, old_node), sand(&styles, new_node));
        let (old_cv, new_cv) = (stylo(&doc, old_node), stylo(&doc, new_node));
        let pool = &styles.pool;
        for (style, cv) in [(old_s, &old_cv), (new_s, &new_cv)] {
            let fixed = has_fixed_background_attachment(pool, style);
            assert_eq!(fixed, cv_fixed(cv), "{case}");
            let image = names_image(pool, style);
            assert_eq!(image, cv_image(cv), "{case}");
            let cb = establishes_fixed_cb(pool, style);
            assert_eq!(cb, crate::establishes_fixed_cb(cv), "{case}");
            let none = display_is_none(pool, style);
            assert_eq!(none, cv.get_box().display.is_none(), "{case}");
            let content = cv.get_ui().field_sizing == FieldSizing::Content;
            assert_eq!(field_sizing_is_content(pool, style), content, "{case}");
            let kind = *cv.get_box().get_container_type();
            let is_size = kind.is_size_container_type();
            assert_eq!(
                is_size_container(container_type_of(pool, style)),
                is_size,
                "{case}"
            );
        }
        let fragment = fragment_state_changed(pool, old_s, new_s);
        assert_eq!(fragment, cv_fragment(&old_cv, &new_cv), "{case}");
        let same_box = same_box_struct(pool, old_s, new_s);
        assert_eq!(same_box, old_cv.get_box() == new_cv.get_box(), "{case}");
    }
}

#[test]
fn damage_and_pseudos_match_stylo() {
    let cases = [
        ("", "", Damage::NONE),
        ("color:red", "color:red", Damage::NONE),
        ("color:red", "color:blue", Damage::PAINT),
        ("width:10px", "width:20px", Damage::LAYOUT | Damage::PAINT),
        (
            "display:block",
            "display:none",
            Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT,
        ),
        (
            "font-size:10px",
            "font-size:20px",
            Damage::LAYOUT | Damage::PAINT,
        ),
        ("margin:1px", "margin:2px", Damage::LAYOUT | Damage::PAINT),
        (
            "transform:translateX(2px)",
            "",
            Damage::LAYOUT | Damage::PAINT,
        ),
        ("visibility:hidden", "", Damage::LAYOUT | Damage::PAINT),
    ];
    for (old_css, new_css, expected) in cases {
        let case = format!("{old_css} -> {new_css}");
        let (doc, styles, old_node, new_node) = pair(old_css, new_css);
        let (old_s, new_s) = (sand(&styles, old_node), sand(&styles, new_node));
        let damage = style_damage(&styles.pool, old_s, new_s);
        assert_eq!(damage, expected, "{case}");
        let (old_cv, new_cv) = (stylo(&doc, old_node), stylo(&doc, new_node));
        let changed = first_line_style_changed(&styles.pool, Some(old_s), Some(new_s));
        assert_eq!(changed, cv_first_line(&old_cv, &new_cv), "{case}");
    }
    let (_, styles, old_node, new_node) = pair("content:'a'", "content:'b'");
    let old_s = sand(&styles, old_node);
    let new_s = sand(&styles, new_node);
    let damage = style_damage(&styles.pool, old_s, new_s);
    assert!(damage.contains(Damage::COUNTERS | Damage::CONSTRUCT_BOX));
    let html = "<style>\
            li#a::marker{color:red} li#b::marker{color:blue}\
            li#c::marker{font-size:10px} li#d::marker{font-size:40px}\
            li#e::marker{content:'x'} li#f::marker{content:none}\
            #old::before{content:'a';background-attachment:fixed} #new::before{content:'b'}\
            </style><ul><li id='a'></li><li id='b'></li><li id='c'></li><li id='d'></li>\
            <li id='e'></li><li id='f'></li></ul><div id='old'></div><div id='new'></div>";
    let (doc, styles) = styled_by_both(html);
    let find = |sel: &str| {
        let found = doc.query_selector(doc.root(), sel).expect("selector");
        found.expect("node")
    };
    let marker = |sel: &str| {
        let node = find(sel);
        let slot = node.index() as usize;
        let style = styles.pseudo_style_for(slot, PseudoElement::Marker);
        style.expect("marker")
    };
    let pool = &styles.pool;
    let (a, b) = (marker("#a"), marker("#b"));
    assert_eq!(marker_damage(pool, a, b), Damage::PAINT);
    let (c, d) = (marker("#c"), marker("#d"));
    assert_eq!(marker_damage(pool, c, d), Damage::LAYOUT | Damage::PAINT);
    let (e, f) = (marker("#e"), marker("#f"));
    let rebuild = Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT;
    assert_eq!(marker_damage(pool, e, f), rebuild);
    assert!(pseudo_style_needs_rebuild(pool, Some(e), Some(f)));
    assert!(!pseudo_style_needs_rebuild(pool, Some(a), Some(b)));
    let set = |sel: &str| {
        let node = find(sel);
        let slot = node.index() as usize;
        StyleSet {
            primary: Some(styles.style_for(slot)),
            pseudos: generated_styles(&styles, slot),
        }
    };
    let (old, new) = (set("#old"), set("#new"));
    assert!(paints_fixed_background(pool, &old));
    assert!(!paints_fixed_background(pool, &new));
    assert!(replaced_styles_differ(pool, &old, &new, false));
    assert!(!replaced_styles_differ(pool, &old, &old, false));
    assert!(same_pseudo_styles(&old.pseudos, &old.pseudos));
}

#[test]
fn page_look_matches_stylo() {
    let html = "<style>#a{background:red}#b{border:1px solid}#c{background:revert}\
        #e::before{content:\"\";background:red}</style>\
        <button id=a></button><button id=b></button><button id=c></button><button id=e></button>";
    let (doc, styles) = styled_by_both(html);
    for id in ["a", "b", "c"] {
        let sel = format!("#{id}");
        let node = doc
            .query_selector(doc.root(), &sel)
            .expect("sel")
            .expect("node");
        let style = styles.style_for(node.index() as usize);
        let look = doc.style_has_page_look(&stylo(&doc, node));
        assert_eq!(style_has_page_look(&styles.pool, style), look, "{id}");
    }
    let node = doc
        .query_selector(doc.root(), "#e")
        .expect("sel")
        .expect("node");
    let style = styles
        .pseudo_style_for(node.index() as usize, PseudoElement::Before)
        .expect("pseudo");
    let cv = doc
        .probe_pseudo_style(node, style::selector_parser::PseudoElement::Before)
        .expect("cv");
    assert_eq!(
        style_has_page_look(&styles.pool, style),
        doc.style_has_page_look(&cv),
        "e"
    );
}
