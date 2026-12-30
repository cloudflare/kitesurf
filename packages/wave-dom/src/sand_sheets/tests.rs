mod cascade_order;
mod random_steps;
mod sheet_parses;
use super::*;
use sand::dom::DefaultMediaEnv;
fn env(width: f32) -> DefaultMediaEnv {
    DefaultMediaEnv {
        width,
        ..Default::default()
    }
}

fn spec(css: &str) -> SheetSpec<'_> {
    SheetSpec {
        css: Arc::from(css),
        owner: None,
        tree: SheetTree::Document,
        media: None,
        media_conditions: &[],
        layer: None,
        supports: None,
        import_parent: None,
        disabled: false,
        base: None,
    }
}

fn slot_of(sheets: &SandSheets, key: SheetKey) -> u16 {
    let idx = sheets.index_of(key).expect("sheet");
    sheets.entries[idx].slot.expect("slot")
}

#[test]
fn insert_lands_between_two_sheets_in_tree_order() {
    let media = env(800.0);
    let mut sheets = SandSheets::new();
    let first = sheets.add_sheet(spec("p { color: red }"), &media);
    let last = sheets.add_sheet(spec("p { color: blue }"), &media);
    let mid = sheets.insert_sheet(1, spec("p { color: green }"), &media);
    assert!(sheets.publish());
    let rank = |key| sheets.index.sheet_rank(slot_of(&sheets, key));
    assert!(rank(first) < rank(mid) && rank(mid) < rank(last));
}

#[test]
fn append_and_replace_update_the_index() {
    let media = env(800.0);
    let mut sheets = SandSheets::new();
    let key = sheets.add_sheet(spec("p { color: red }"), &media);
    sheets.publish();
    assert_eq!(sheets.index.rules_for_tag("p").len(), 1);
    assert!(sheets.append_css(key, " div { color: blue }", &media));
    sheets.publish();
    assert_eq!(sheets.index.rules_for_tag("div").len(), 1);
    assert!(sheets.replace_sheet(key, Arc::from("span { color: green }"), &media));
    sheets.publish();
    assert_eq!(sheets.index.rules_for_tag("span").len(), 1);
    assert!(sheets.index.rules_for_tag("p").is_empty());
    assert!(sheets.index.rules_for_tag("div").is_empty());
}

#[test]
fn media_text_disables_and_re_enables() {
    let narrow = env(400.0);
    let mut sheets = SandSheets::new();
    let media = SheetSpec {
        media: Some("(min-width: 600px)"),
        ..spec("p { color: red }")
    };
    let key = sheets.add_sheet(media, &narrow);
    assert_eq!(sheets.index.rules.len(), 0);
    assert!(sheets.set_media(key, None, &narrow));
    sheets.publish();
    assert_eq!(sheets.index.rules.len(), 1);
    assert!(sheets.set_disabled(key, true, &narrow));
    sheets.publish();
    assert_eq!(sheets.index.rules.len(), 0);
    assert!(sheets.set_disabled(key, false, &narrow));
    sheets.publish();
    assert_eq!(sheets.index.rules.len(), 1);
}

#[test]
fn viewport_change_reparses_media_rules() {
    let narrow = env(400.0);
    let wide = env(900.0);
    let mut sheets = SandSheets::new();
    let css = "@media (min-width: 600px) { p { color: red } }";
    sheets.add_sheet(spec(css), &narrow);
    sheets.publish();
    assert_eq!(sheets.index.rules.len(), 0);
    assert!(sheets.viewport_changed(&wide));
    sheets.publish();
    assert_eq!(sheets.index.rules.len(), 1);
    assert!(!sheets.viewport_changed(&wide));
}

#[test]
fn adding_and_appending_sheets_parses_nothing_extra() {
    let media = env(800.0);
    let mut sheets = SandSheets::new();
    reset_sheet_parse_count();
    let key = sheets.add_sheet(
        spec("@media (max-width: 1000px) { p { color: red } }"),
        &media,
    );
    assert!(sheets.append_css(key, " div { color: blue }", &media));
    assert!(sheets.replace_sheet(key, Arc::from("@media print { p { color: red } }"), &media));
    assert_eq!(sheet_parse_count(), 0);
}

#[test]
fn a_media_change_parses_a_sheet_once() {
    let old = env(1200.0);
    let new = env(900.0);
    let mut sheets = SandSheets::new();
    sheets.add_sheet(
        spec("@media (max-width: 1000px) { p { color: red } }"),
        &old,
    );
    reset_sheet_parse_count();
    assert_eq!(
        sheets.changed_media_selectors(&old, &new),
        Some(vec!["p".to_owned()])
    );
    assert_eq!(sheet_parse_count(), 1);
    reset_sheet_parse_count();
    assert_eq!(
        sheets.changed_media_selectors(&old, &new),
        Some(vec!["p".to_owned()])
    );
    assert_eq!(sheet_parse_count(), 0);
}

#[test]
fn a_sheet_without_media_keeps_no_rules_for_a_change() {
    let old = env(1200.0);
    let new = env(900.0);
    let mut sheets = SandSheets::new();
    let key = sheets.add_sheet(spec("div { color: blue }"), &old);
    assert!(sheets
        .changed_media_selectors(&old, &new)
        .is_some_and(|selectors| selectors.is_empty()));
    let idx = sheets.index_of(key).expect("sheet");
    assert!(sheets.entries[idx]
        .media_rules
        .get()
        .is_some_and(Vec::is_empty));
}

#[test]
fn shadow_sheets_share_text_and_go_with_their_owner() {
    let media = env(800.0);
    let host = NodeId::from_index(1).expect("node");
    let shadow = SheetTree::Shadow(host);
    let mut sheets = SandSheets::new();
    let doc = sheets.adopt_constructable(spec("p { color: red }"), &media);
    let owned = SheetSpec {
        owner: Some(host),
        tree: shadow,
        ..spec("p { color: blue }")
    };
    let inner = sheets.add_sheet(owned, &media);
    let shared = sheets
        .share_constructable(doc, 0, Some(host), shadow, &media)
        .expect("shared");
    let idx = |key| sheets.index_of(key).expect("sheet");
    let css = |key| sheets.entries[idx(key)].css.clone();
    assert!(Arc::ptr_eq(&css(doc), &css(shared)));
    assert_eq!(sheets.entries[idx(inner)].tree, shadow);
    assert!(sheets.remove_by_node(host));
    assert!(sheets.index_of(inner).is_none() && sheets.index_of(shared).is_none());
    assert!(sheets.index_of(doc).is_some());
}

#[test]
fn document_media_matches_follows_the_stylo_device() {
    let mut doc = crate::Document::from_html("<!doctype html><html><body></body></html>");
    let queries = [
        None,
        Some(""),
        Some("screen"),
        Some("print"),
        Some("(min-width: 100px)"),
        Some("(max-width: 100px)"),
        Some("(prefers-color-scheme: dark)"),
    ];
    for print in [false, true] {
        for dark in [false, true] {
            doc.set_media_type(print);
            doc.set_color_scheme(dark);
            doc.resolve_styles();
            for query in queries {
                let list = doc.parse_media_list(query);
                let guard = doc.shared_lock.read();
                let want = crate::media_list_matches(
                    list.read_with(&guard),
                    doc.stylist.device(),
                    doc.quirks_mode,
                    &guard,
                );
                assert_eq!(
                    doc.media_matches(query),
                    want,
                    "{query:?} print={print} dark={dark}"
                );
            }
        }
    }
}
