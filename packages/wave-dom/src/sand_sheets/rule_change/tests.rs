use std::borrow::Cow;

use sand::cascade::{resolve_document_with_index, DocumentStyles};
use sand::cssom::rule_list::RuleList;
use sand::dom::{DefaultFontMetrics, NodeId as SandNodeId};
use sand::limits::StyleLimits;
use sand::selectors::{matches_selector_list, MatchContext};
use sand::SandConfig;

use super::*;
use crate::sand_dom::SandDom;
use crate::sand_sheets::{SheetSpec, SheetTree};
use crate::{Document, NodeId};

fn spec(css: &str, owner: Option<NodeId>) -> SheetSpec<'_> {
    SheetSpec {
        css: Arc::from(css),
        owner,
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

fn source(css: &str) -> SheetSource<'_> {
    SheetSource {
        css: Cow::Borrowed(css),
        media: None,
        base: None,
    }
}

fn find(doc: &Document, selector: &str) -> NodeId {
    doc.query_selector(doc.root(), selector)
        .expect("selector")
        .expect("node")
}

fn wave_color(doc: &Document, node: NodeId) -> Option<String> {
    let style = doc.computed_style(node)?;
    let id = style::properties::PropertyId::parse_unchecked_for_testing("color").ok()?;
    let style::properties::PropertyId::NonCustom(id) = id else {
        return None;
    };
    let longhand = id.unaliased().as_longhand()?;
    Some(
        style
            .computed_value_to_string(style::properties::PropertyDeclarationId::Longhand(longhand)),
    )
}

fn sand_color(styles: &DocumentStyles, node: NodeId) -> Option<String> {
    let id = styles.style_for(node.index() as usize);
    styles.pool.serialize_property(id, "color")
}

#[test]
fn changed_rules_report_only_matching_selectors_and_match_stylo() {
    let old = "* { color: black } p { color: red } #a { color: blue }";
    let new = "* { color: black } p { color: green } #a { color: blue } div { color: red }";
    let html = format!(
        "<!doctype html><style id=s>{old}</style><p id=a>a</p><p id=b>b</p>\
         <div id=c>c</div><span id=d>d</span>"
    );
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let style = find(&doc, "#s");
    let text = doc.last_child(style).expect("text");
    assert!(doc.set_text(text, new));
    doc.resolve_styles();

    let dom = SandDom::new(&doc);
    let config = SandConfig::default();
    let mut sheets = SandSheets::new();
    sheets.add_sheet(spec(old, Some(style)), &dom);
    assert!(sheets.publish());
    let change = sheets.rule_change(style, &source(new)).expect("change");
    assert_eq!(change.added.len(), 2);
    assert_eq!(change.removed.len(), 1);
    let outcome = sheets.apply_rule_change(change, &dom, |_| false);
    assert!(outcome.is_local && !outcome.page_wide && outcome.changed);
    assert!(!sheets.publish());
    let styles =
        resolve_document_with_index(&dom, sheets.index(), &dom, &DefaultFontMetrics, &config);

    let changed = outcome.changed_selectors;
    assert_eq!(changed.len(), 3);
    let matched = |selector: &str| {
        let node = find(&doc, selector);
        changed.iter().any(|list| {
            matches_selector_list(
                &dom,
                SandNodeId(node.index()),
                list,
                &MatchContext::default(),
            )
        })
    };
    assert!(matched("#a") && matched("#b") && matched("#c") && !matched("#d"));
    for selector in ["#a", "#b", "#c", "#d"] {
        let node = find(&doc, selector);
        assert_eq!(
            sand_color(&styles, node),
            wave_color(&doc, node),
            "{selector}"
        );
    }
}

#[test]
fn local_change_rejects_unjudged_and_animated_keyframes() {
    let old = "p { color: red }";
    let cases = [
        ("p { color: blue }", true, false),
        ("p::first-letter { color: blue }", false, false),
        ("@font-face { font-family: a }", false, false),
        (
            "p { color: red } @keyframes k { from { color: red } }",
            true,
            true,
        ),
    ];
    let doc = Document::from_html("<!doctype html><style></style><p id=a>a</p>");
    let dom = SandDom::new(&doc);
    let owner = find(&doc, "#a");
    for (new, plain, animated) in cases {
        let mut sheets = SandSheets::new();
        sheets.add_sheet(spec(old, Some(owner)), &dom);
        assert!(sheets.publish());
        let change = sheets.rule_change(owner, &source(new)).expect("change");
        assert_eq!(sheets.is_local_change(&change, |_| false), plain, "{new}");
        let with_animation = if animated { false } else { plain };
        assert_eq!(
            sheets.is_local_change(&change, |name| name == "k"),
            with_animation,
            "{new}"
        );
    }
}

#[test]
fn is_judged_matches_stylo_on_rule_kinds() {
    let cases = [
        ("p { color: red }", true),
        ("p::before { color: red }", true),
        ("p::marker { color: red }", true),
        ("p::first-letter { color: red }", false),
        ("@media all { p { color: red } }", true),
        ("@supports (color: red) { p { color: red } }", true),
        ("@layer x { p { color: red } }", true),
        ("@keyframes k { from { color: red } }", false),
        ("@font-face { font-family: a }", false),
    ];
    let doc = Document::from_html("<!doctype html><p>a</p>");
    let guard = doc.shared_lock.read();
    let limits = StyleLimits::default();
    for (css, expected) in cases {
        let (sheet, _) = doc.build_stylesheet(css, None, None);
        let contents = sheet.contents.read_with(&guard);
        let stylo: Vec<bool> = contents
            .rules(&guard)
            .iter()
            .map(|rule| crate::rule_change::is_judged(rule, &guard))
            .collect();
        let sand_rules = RuleList::parse(css, &limits);
        let sand: Vec<bool> = (0..sand_rules.len())
            .filter_map(|at| sand_rules.get(at))
            .map(|rule| is_judged(rule, &limits))
            .collect();
        assert_eq!(sand, stylo, "{css}");
        assert!(sand.iter().all(|&judged| judged == expected), "{css}");
    }
}

#[test]
fn a_sheet_whose_rules_do_not_line_up_is_not_local() {
    let doc = Document::from_html("<!doctype html><style></style><p id=a>a</p>");
    let dom = SandDom::new(&doc);
    let owner = find(&doc, "#a");
    let mut sheets = SandSheets::new();
    let css = "@foo { p { color: red } }";
    let (_, outcome) = sheets.add_local_sheet(spec(css, Some(owner)), &dom, |_| false);
    assert!(!outcome.is_local && !outcome.changed && !outcome.page_wide);
    assert!(sheets.publish());
}

#[test]
fn a_changed_base_needs_a_new_sheet() {
    let css = "p { color: red }";
    let doc = Document::from_html("<!doctype html><style></style><p id=a>a</p>");
    let dom = SandDom::new(&doc);
    let owner = find(&doc, "#a");
    let mut sheets = SandSheets::new();
    sheets.add_sheet(spec(css, Some(owner)), &dom);
    assert!(sheets.publish());
    let moved = SheetSource {
        css: Cow::Borrowed(css),
        media: None,
        base: Some(crate::Url::parse("https://example.com/").expect("url")),
    };
    assert!(sheets.rule_change(owner, &moved).is_none());
}
