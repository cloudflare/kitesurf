use super::*;
use sand::cascade::{build_rule_index, DocumentStyles};
use sand::limits::StyleLimits;
use style::selector_parser::PseudoElement as StyloPseudo;
use wave_dom::sand_dom::{styled_by_both, SandDom};
use wave_dom::Document;

fn both(css: &str, body: &str) -> (Document, DocumentStyles, NodeId) {
    let html = format!("<style>{css}</style>{body}");
    let (doc, styles) = styled_by_both(&html);
    let found = doc.query_selector(doc.root(), "#x");
    let node = found.expect("sel").expect("node");
    (doc, styles, node)
}

#[test]
fn flags_match_stylo() {
    let cases = [
        ("", "<input id=x type=button>"),
        ("#x{background:red}", "<input id=x type=button>"),
        ("#x{background:revert}", "<input id=x type=button>"),
        ("", "<input id=x type=button style='background:red'>"),
        ("#x{background:red}", "<input id=x type=checkbox>"),
    ];
    for (css, body) in cases {
        let (doc, styles, node) = both(css, body);
        let cv = doc.computed_style(node).expect("stylo");
        let style = styles.style_for(node.index() as usize);
        let look = doc.style_has_page_look(&cv);
        let actual = style_has_page_look(&styles.pool, style);
        assert!(actual == look, "{css} {body}: sand={actual} stylo={look}");
        assert!(has_page_look(&styles, node) == doc.has_page_look(node));
        let expected = crate::fc::inline::has_native_look(&doc, node);
        assert!(has_native_look(&doc, node, &styles) == expected);
        let appearance = cv.get_box().appearance;
        let native = appearance != style::values::computed::Appearance::None;
        let button = button_has_native_look(&styles.pool, style);
        assert!(button == (native && !look));
    }
    let css = "#a::before{content:'x'} #b::after{content:'y'} \
               #c::first-line{color:red} #d::first-letter{color:blue}";
    let html = format!(
        "<style>{css}</style><div id=a>a</div><div id=b>b</div>\
         <div id=c>c</div><div id=d>d</div>"
    );
    let (doc, _styles) = styled_by_both(&html);
    let dom = SandDom::new(&doc);
    let ua = wave_dom::ua_css::HTML_UA_CSS;
    let index = build_rule_index(ua, &[css], &dom, &StyleLimits::default());
    let pairs = [
        (PseudoElement::Before, StyloPseudo::Before),
        (PseudoElement::After, StyloPseudo::After),
        (PseudoElement::FirstLine, StyloPseudo::FirstLine),
        (PseudoElement::FirstLetter, StyloPseudo::FirstLetter),
    ];
    for (sand, stylo) in pairs {
        let actual = may_have_pseudo_rules(&index, sand);
        assert!(actual == doc.may_have_pseudo_rules(&stylo), "{sand:?}");
    }
}
