use super::*;
use sand::cascade::DocumentStyles;
use wave_dom::{Document, NodeId};

use RestyleEffect::{Layout, None as Same, Opacity};

fn styled_pair(old: &str, new: &str) -> (Document, DocumentStyles, NodeId, NodeId) {
    let html = format!("<div id='old' style='{old}'></div><div id='new' style='{new}'></div>");
    let (doc, styles) = wave_dom::sand_dom::styled_by_both(&html);
    let find = |selector: &str| {
        doc.query_selector(doc.root(), selector)
            .expect("selector")
            .expect("node")
    };
    let old_node = find("#old");
    let new_node = find("#new");
    (doc, styles, old_node, new_node)
}

#[test]
fn between_matches_stylo() {
    let cases = [
        ("", "", Same),
        ("width:10px", "width:10px", Same),
        ("", "width:10px", Layout),
        ("", "opacity:0.5", Opacity),
        ("opacity:0.5", "opacity:0.7", Opacity),
        (
            "display:inline-block",
            "display:inline-block;opacity:0.5",
            Opacity,
        ),
        ("display:inline", "display:inline;opacity:0.5", Layout),
        ("", "background-color:red", Same),
        ("color:red", "color:blue", Same),
        ("", "cursor:pointer", Same),
        ("", "--x:1", Same),
        ("", "visibility:hidden", Layout),
        ("appearance:auto", "appearance:none", Layout),
        ("", "position:relative", Layout),
        ("", "z-index:1", Layout),
        ("", "margin-left:4px", Layout),
        ("", "transform:translateX(1px)", Layout),
        ("", "mix-blend-mode:multiply", Layout),
        ("", "will-change:opacity", Layout),
        ("", "display:contents", Layout),
    ];
    for (old, new, expected) in cases {
        let (doc, styles, old_node, new_node) = styled_pair(old, new);
        let old_cv = doc.computed_style(old_node).expect("stylo old");
        let new_cv = doc.computed_style(new_node).expect("stylo new");
        let stylo = RestyleEffect::between(&old_cv, &new_cv);
        let sand = between(
            &styles.pool,
            styles.style_for(old_node.index() as usize),
            styles.style_for(new_node.index() as usize),
        );
        let label = format!("{old:?} -> {new:?}");
        assert_eq!(stylo, expected, "stylo {label}");
        assert_eq!(sand, expected, "sand {label}");
    }
}

fn resized_case(old: &str, new: &str, wide: bool) -> (bool, bool) {
    let (doc, styles, old_node, new_node) = styled_pair(old, new);
    let old_cv = doc.computed_style(old_node).expect("stylo old");
    let new_cv = doc.computed_style(new_node).expect("stylo new");
    let mut engine = LayoutEngine::new();
    if wide {
        engine.fragments.note_wide_spans(&[old_node]);
    }
    let stylo = engine.is_resized_by_paint(old_node, &old_cv, &new_cv);
    let sand = is_resized_by_paint(
        &engine,
        old_node,
        &styles.pool,
        styles.style_for(old_node.index() as usize),
        styles.style_for(new_node.index() as usize),
    );
    (stylo, sand)
}

#[test]
fn is_resized_by_paint_matches_stylo() {
    let cases = [
        ("", "background-color:red", true, true),
        ("background-color:red", "", true, true),
        ("background-color:red", "background-color:blue", true, false),
        ("", "background-color:red", false, false),
        ("", "background-color:transparent", true, false),
        ("", "background-color:currentcolor;color:red", true, true),
        (
            "",
            "background-color:currentcolor;color:transparent",
            true,
            false,
        ),
        ("", "background-image:linear-gradient(red,blue)", true, true),
        ("", "box-shadow:1px 1px black", true, true),
        ("", "outline:2px solid red", true, true),
        ("", "outline:2px solid red;position:relative", true, false),
    ];
    for (old, new, wide, expected) in cases {
        let (stylo, sand) = resized_case(old, new, wide);
        let label = format!("{old:?} -> {new:?} wide={wide}");
        assert_eq!(stylo, expected, "stylo {label}");
        assert_eq!(sand, expected, "sand {label}");
    }
}

#[test]
fn paints_own_box_matches_stylo() {
    let cases = [
        "",
        "background-color:red",
        "background-color:transparent",
        "background-image:linear-gradient(red,blue)",
    ];
    for decl in cases {
        let (doc, styles, old_node, _) = styled_pair(decl, "");
        let cv = doc.computed_style(old_node).expect("stylo");
        let style = styles.style_for(old_node.index() as usize);
        let expected = crate::style_extract::paints_own_box(&cv);
        assert!(paints_own_box(&styles.pool, style) == expected, "{decl}");
    }
}
