use super::MarkerChars;
use crate::sort::sort_keyed;
use crate::style_extract::extract_box_style;
use rustc_hash::FxHashSet;
use style::selector_parser::PseudoElement;
use wave_dom::Document;

fn shown(css: &str) -> String {
    let mut doc = Document::from_html(&format!(
        "<!doctype html><html><head><style>li::marker{{color:red}}{css}</style></head>\
             <body><ul><li>item</li></ul></body></html>"
    ));
    doc.resolve_styles();
    let item = doc.query_selector(doc.root(), "li");
    let item = item.expect("valid selector").expect("list item");
    let style = doc.computed_style(item).expect("item style");
    let marker = doc.probe_pseudo_style(item, PseudoElement::Marker);
    let marker = marker.expect("marker style");
    let content = extract_box_style(&marker);
    let mut chars = FxHashSet::default();
    MarkerChars::new(&doc).add(item, &style, &marker, &content, &mut chars);
    let mut shown: Vec<char> = chars.into_iter().collect();
    sort_keyed(&mut shown, &mut |&c| (c as usize, 0));
    shown.into_iter().collect()
}

#[test]
fn the_list_style_gives_the_symbols_and_affixes() {
    for (css, expected) in [
        ("", " \u{2022}"),
        ("li{list-style-type:square}", " \u{25AA}"),
        ("li{list-style-type:decimal}", " -.0123456789"),
        ("li{list-style-type:unknown}", " -.0123456789"),
        ("li{list-style-type:lower-roman}", " -.0123456789cdilmvx"),
        ("li{list-style-type:'>> '}", " >"),
        ("li{list-style-type:symbols(cyclic 'p' 'q')}", " pq"),
        ("li{list-style-type:none}", ""),
        ("li{list-style-image:linear-gradient(red,red)}", ""),
    ] {
        assert_eq!(shown(css), expected, "{css}");
    }
}

#[test]
fn author_counter_styles_give_every_symbol_they_can_reach() {
    for (rule, expected) in [
        ("system:cyclic;symbols:p q;suffix:'/'", "/pq"),
        (
            "system:cyclic;symbols:p;range:1 2;suffix:''",
            "-0123456789p",
        ),
        (
            "system:extends decimal;pad:3 p;negative:'~';suffix:''",
            "0123456789p~",
        ),
        (
            "system:fixed;symbols:p;prefix:'(';suffix:')';fallback:other",
            "()-0123456789pqrs~",
        ),
    ] {
        let css = format!(
            "@counter-style mine{{{rule}}}@counter-style other{{system:additive;\
                 additive-symbols:5 q,1 r;pad:3 s;negative:'~';prefix:'X'}}\
                 li{{list-style-type:mine}}"
        );
        assert_eq!(shown(&css), expected, "{rule}");
    }
}

#[test]
fn content_replaces_the_list_style() {
    for (content, expected) in [
        ("none", ""),
        ("''", ""),
        ("'ab' 'ba'", "ab"),
        ("counter(n)", "-0123456789"),
        ("counter(n,symbols(fixed 'p'))", "-0123456789p"),
        ("'a' counters(n,'/',square)", "/a\u{25AA}"),
        ("open-quote", "<>[]"),
        ("no-open-quote 'a'", "a"),
    ] {
        let css = format!(
            "li{{quotes:'<' '>' '[' ']';list-style-image:linear-gradient(red,red)}}\
                 li::marker{{content:{content}}}"
        );
        assert_eq!(shown(&css), expected, "{content}");
    }
}
