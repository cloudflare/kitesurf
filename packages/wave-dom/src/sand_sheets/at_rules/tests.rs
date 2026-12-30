use std::sync::Arc;

use sand::at_rules::counter_style::Symbol;
use sand::conditional::eval_media_query_list;
use sand::dom::DefaultMediaEnv;
use sand::limits::StyleLimits;
use sand::syntax::parse_stylesheet;
use style::Atom;

use super::*;
use crate::sand_dom::collect_author_sheets;
use crate::sheets::{
    has_page_wide_rules as stylo_page_wide, sheet_has_page_wide_rules as stylo_sheet_page_wide,
};
use crate::{Document, ShadowRootMode};

fn sheets_of(doc: &Document) -> (SandSheets, Vec<SheetKey>) {
    let media = DefaultMediaEnv::default();
    let mut sheets = SandSheets::new();
    let mut keys = Vec::new();
    for owned in collect_author_sheets(doc) {
        let tree = match owned.owner {
            Some(node) => SheetTree::Shadow(node),
            None => SheetTree::Document,
        };
        let spec = SheetSpec {
            css: Arc::from(owned.css),
            owner: owned.owner,
            tree,
            media: None,
            media_conditions: &[],
            layer: None,
            supports: None,
            import_parent: None,
            disabled: false,
            base: None,
        };
        keys.push(sheets.add_sheet(spec, &media));
    }
    sheets.publish();
    (sheets, keys)
}

fn shadow_of(doc: &mut Document) -> NodeId {
    let host = doc.get_element_by_id("host").expect("host");
    doc.attach_shadow(host, ShadowRootMode::Open).unwrap()
}

fn same_any(doc: &Document, sheets: &SandSheets) {
    let a = sheets.any_sheet_has_page_wide_rules();
    let b = doc.any_sheet_has_page_wide_rules();
    assert!(a && a == b);
}

#[test]
fn page_wide_rule_detection_matches_stylo() {
    let wide = "@font-face { font-family: F; src: url(f.woff) } @media print { @counter-style c { system: cyclic; symbols: x } } @property --x { syntax: '*'; inherits: false } p { color: red }";
    let plain = "@media screen { p { color: red } } div { color: blue }";
    let html = format!("<!doctype html><html><head><style>{wide}</style><style>{plain}</style></head><body><p>a</p></body></html>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let stylo: Vec<_> = doc.author_stylesheets().cloned().collect();
    let (sheets, keys) = sheets_of(&doc);
    for (i, css) in [wide, plain].iter().enumerate() {
        let want = stylo_sheet_page_wide(&stylo[i]);
        let got = sheets.sheet_has_page_wide_rules(keys[i]);
        assert_eq!(got, want, "{css}");
        let guard = doc.shared_lock().read();
        let rules = stylo[i].contents.read_with(&guard).rules(&guard);
        let want = stylo_page_wide(rules, &guard);
        drop(guard);
        let parsed = parse_stylesheet(css, &StyleLimits::default());
        assert_eq!(has_page_wide_rules(&parsed.rules, css), want, "{css}");
    }
    same_any(&doc, &sheets);
}

#[test]
fn page_wide_flags_follow_shadow_sheets() {
    let html = "<!doctype html><html><head><style>@counter-style c { system: cyclic; symbols: x }</style></head><body><div id=host></div></body></html>";
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let sh = shadow_of(&mut doc);
    doc.add_shadow_stylesheet(sh, "@font-face { font-family: S; src: url(s.woff) }");
    doc.resolve_styles();
    let (sheets, _) = sheets_of(&doc);
    same_any(&doc, &sheets);
}

#[test]
fn counter_style_lookup_matches_stylo_across_trees() {
    let html = "<!doctype html><html><head><style>@counter-style one { system: cyclic; symbols: x } @counter-style two { system: cyclic; symbols: y } @counter-style two { system: cyclic; symbols: z }</style></head><body><div id=host></div></body></html>";
    let mut doc = Document::from_html(html);
    let sh = shadow_of(&mut doc);
    let shadow_css = "@counter-style one { system: cyclic; symbols: s } @counter-style inner { system: cyclic; symbols: t }";
    doc.set_inner_html(sh, &format!("<style>{shadow_css}</style>"));
    doc.resolve_styles();
    let (mut sheets, _) = sheets_of(&doc);
    let spec = SheetSpec {
        css: Arc::from(shadow_css),
        owner: Some(sh),
        tree: SheetTree::Shadow(sh),
        media: None,
        media_conditions: &[],
        layer: None,
        supports: None,
        import_parent: None,
        disabled: false,
        base: None,
    };
    sheets.add_sheet(spec, &DefaultMediaEnv::default());
    sheets.publish();
    for name in ["one", "two", "inner", "missing"] {
        for scope in [doc.root(), sh] {
            let atom = Atom::from(name);
            let want = doc.counter_style_tree(&atom, scope);
            let got = sheets.counter_style_tree(&doc, name, scope);
            assert_eq!(got, want, "{name} from {scope:?}");
            let Some(tree) = want else { continue };
            let stylo = doc.counter_style_rule(&atom, tree).unwrap();
            let sand = sheets.counter_style_rule(&doc, name, tree).unwrap();
            let symbols = stylo.descriptors().symbols.as_ref();
            let count = symbols.map_or(0, |s| s.0.len());
            assert_eq!(sand.symbols.len(), count, "{name}");
            assert_eq!(sand.name, name);
        }
    }
    let two = sheets.counter_style_rule(&doc, "two", doc.root()).unwrap();
    let z = matches!(two.symbols.as_slice(), [Symbol::Ident(n)] if n == "z");
    assert!(z);
}

#[test]
fn collect_font_face_rules_matches_stylo_for_document_sheets() {
    let html = "<!doctype html><html><head><style>@font-face { font-family: A; src: url(a.woff) }</style></head><body><div id=host></div></body></html>";
    let mut doc = Document::from_html(html);
    let sh = shadow_of(&mut doc);
    doc.add_shadow_stylesheet(sh, "@font-face { font-family: S; src: url(s.woff) }");
    doc.resolve_styles();
    let rules = doc.collect_font_face_rules();
    let guard = doc.shared_lock().read();
    let mut stylo = Vec::new();
    for rule in &rules {
        let family = &rule.read_with(&guard).descriptors.font_family;
        stylo.push(family.as_ref().expect("family").name.to_string());
    }
    drop(guard);
    let (sheets, _) = sheets_of(&doc);
    let faces = sheets.collect_font_face_rules();
    let sand: Vec<String> = faces.into_iter().map(|f| f.family).collect();
    assert_eq!(sand, stylo);
    assert_eq!(sand, vec!["A".to_owned()]);
}

#[test]
fn media_text_and_placeholder_sheet_follow_stylo() {
    let mut doc = Document::from_html("<!doctype html><html><body></body></html>");
    doc.resolve_styles();
    let env = DefaultMediaEnv::default();
    let limits = StyleLimits::default();
    let media = [None, Some(""), Some("screen"), Some("print")];
    for m in media {
        let want = doc.media_matches(m);
        let text = parse_media_list_for(m);
        let got = text.as_deref();
        let got = got.is_none_or(|t| eval_media_query_list(t, &env, &limits));
        assert_eq!(got, want, "{m:?}");
    }
    let owner = NodeId::from_index(1).expect("node");
    let mut sheets = SandSheets::new();
    let key = sheets.placeholder_media_sheet(0, owner, Some("screen"), true, &env);
    assert!(!sheets.sheet_has_page_wide_rules(key));
    assert!(sheets.replace_sheet(key, Arc::from("p { color: red }"), &env));
    sheets.publish();
    assert_eq!(sheets.index.rules.len(), 0);
    assert!(sheets.set_disabled(key, false, &env));
    sheets.publish();
    assert_eq!(sheets.index.rules_for_tag("p").len(), 1);
}
