use super::{AuthorCounterStyles, CounterStyleRef};
use wave_dom::Document;

fn document(css: &str) -> Document {
    let mut doc = Document::from_html(&format!(
        "<!doctype html><html><head><style>{css}</style></head><body></body></html>"
    ));
    doc.resolve_styles();
    doc
}

fn named(name: &str) -> CounterStyleRef {
    CounterStyleRef::Name(name.to_owned())
}

fn assert_counters(css: &str, expected: &[(&str, i32, &str)]) {
    let doc = document(css);
    let mut styles = AuthorCounterStyles::new(&doc);
    for &(name, value, text) in expected {
        let actual = styles.format(&named(name), doc.root(), value);
        assert_eq!(actual, text, "{name} {value}");
    }
}

#[test]
fn systems_generate_their_representations() {
    assert_counters(
        "@counter-style cyc { system: cyclic; symbols: a b c; }\
             @counter-style fix { system: fixed; symbols: a b; }\
             @counter-style fix5 { system: fixed 5; symbols: a b; }\
             @counter-style sym { symbols: '*' '+'; }\
             @counter-style alpha { system: alphabetic; symbols: x y; }\
             @counter-style num { system: numeric; symbols: o i; }\
             @counter-style add { system: additive; additive-symbols: 6 vi, 5 v, 1 i; }\
             @counter-style zero { system: additive; additive-symbols: 5 v, 0 nil; }\
             @counter-style below { system: additive; additive-symbols: 5 v, calc(-1) nil; }",
        &[
            ("cyc", 1, "a"),
            ("cyc", 4, "a"),
            ("cyc", 0, "c"),
            ("cyc", -1, "b"),
            ("fix", 2, "b"),
            ("fix", 3, "3"),
            ("fix5", 5, "a"),
            ("fix5", 1, "1"),
            ("sym", 2, "+"),
            ("sym", 5, "***"),
            ("sym", 0, "0"),
            ("alpha", 2, "y"),
            ("alpha", 3, "xx"),
            ("alpha", 6, "yy"),
            ("num", 0, "o"),
            ("num", 5, "ioi"),
            ("num", -2, "-io"),
            ("add", 13, "vivii"),
            ("add", 0, "0"),
            ("zero", 0, "nil"),
            ("zero", 10, "vv"),
            ("zero", 7, "7"),
            ("below", 0, "nil"),
        ],
    );
}

#[test]
fn negative_range_pad_and_fallback_descriptors_apply() {
    assert_counters(
        "@counter-style neg { system: numeric; symbols: '0' '1'; negative: '(' ')'; }\
             @counter-style pad { system: extends decimal; pad: 4 '0'; }\
             @counter-style both { system: extends pad; pad: 5 '0'; negative: '(' ')'; }\
             @counter-style mark { system: extends decimal; pad: 3 'e\u{301}'; }\
             @counter-style few { system: cyclic; symbols: x; range: 1 2, 5 infinite;\
               fallback: lower-roman; }\
             @counter-style loop-a { system: fixed; symbols: a; fallback: loop-b; }\
             @counter-style loop-b { system: fixed 2; symbols: b; fallback: loop-a; }\
             @counter-style lost { system: fixed; symbols: a; fallback: nowhere; }",
        &[
            ("neg", -2, "(10)"),
            ("neg", i32::MIN, "(10000000000000000000000000000000)"),
            ("pad", 7, "0007"),
            ("pad", 12345, "12345"),
            ("pad", -7, "-007"),
            ("pad", -1234, "-1234"),
            ("both", -7, "(007)"),
            ("both", 7, "00007"),
            ("mark", 7, "e\u{301}e\u{301}7"),
            ("few", 2, "x"),
            ("few", 3, "iii"),
            ("few", 9, "x"),
            ("loop-a", 2, "b"),
            ("loop-a", 3, "3"),
            ("lost", 2, "2"),
        ],
    );
}

#[test]
fn extends_inherits_descriptors_and_breaks_cycles() {
    assert_counters(
        "@counter-style base { system: cyclic; symbols: x; range: 1 3; pad: 2 '_'; }\
             @counter-style derived { system: extends base; pad: 3 '.'; }\
             @counter-style wide { system: extends lower-roman; range: auto; }\
             @counter-style cycle-a { system: extends cycle-b; pad: 3 a; negative: '~'; }\
             @counter-style cycle-b { system: extends cycle-a; pad: 4 b; }\
             @counter-style outside { system: extends cycle-a; pad: 4 c; }\
             @counter-style orphan { system: extends nowhere; pad: 2 '0'; }\
             @counter-style lower-roman { system: extends upper-roman; }",
        &[
            ("derived", 1, "..x"),
            ("derived", 4, "4"),
            ("wide", 4001, "MMMMI"),
            ("outside", -1, "~cc1"),
            ("cycle-a", -1, "~a1"),
            ("cycle-b", -1, "-bb1"),
            ("orphan", 5, "05"),
            ("lower-roman", 4, "IV"),
        ],
    );
}

#[test]
fn oversized_representations_use_the_fallback() {
    assert_counters(
        "@counter-style sym { system: symbolic; symbols: '*'; }\
             @counter-style add { system: additive; additive-symbols: 1 i; }\
             @counter-style pad { system: extends decimal; pad: 2000000000 '0'; }\
             @counter-style empty { system: symbolic; symbols: ''; }",
        &[
            ("sym", 120, "*".repeat(120).as_str()),
            ("sym", 121, "121"),
            ("sym", i32::MAX, "2147483647"),
            ("add", i32::MAX, "2147483647"),
            ("pad", 1, "1"),
            ("empty", i32::MAX, ""),
        ],
    );
}

#[test]
fn the_winning_active_rule_defines_a_name() {
    assert_counters(
        "@counter-style twice { system: cyclic; symbols: first; }\
             @counter-style twice { system: cyclic; symbols: last; }\
             @counter-style twice { system: cyclic; }\
             @media print { @counter-style twice { system: cyclic; symbols: print; } }\
             @media screen { @counter-style nested { system: cyclic; symbols: screen; } }\
             @counter-style layered { system: cyclic; symbols: unlayered; }\
             @layer low { @counter-style layered { system: cyclic; symbols: low; } }",
        &[
            ("twice", 1, "last"),
            ("nested", 1, "screen"),
            ("layered", 1, "unlayered"),
        ],
    );
}

#[test]
fn only_markers_show_the_affixes_of_the_named_style() {
    let doc = document(
        "@counter-style paren { system: fixed; symbols: a; prefix: '('; suffix: ') ';\
               fallback: bare; }\
             @counter-style bare { system: extends decimal; prefix: '<'; suffix: '>'; }\
             @counter-style dot { system: extends disc; }",
    );
    let mut styles = AuthorCounterStyles::new(&doc);
    let mut marker = |name: &str, value| {
        let style = styles.find(&named(name), doc.root());
        styles.format_marker(&style.expect("author style"), value)
    };
    assert_eq!(marker("paren", 1), "(a) ");
    assert_eq!(marker("paren", 2), "(2) ");
    assert_eq!(marker("bare", 1), "<1>");
    assert_eq!(marker("dot", 1), "\u{2022} ");
}

#[test]
fn long_symbols_and_affixes_are_kept() {
    let long = "x".repeat(500);
    let doc = document(&format!(
        "@counter-style long {{ system: cyclic; symbols: \"{long}\"; prefix: \"{long}\"; \
             suffix: \"{long}\"; }}"
    ));
    let mut styles = AuthorCounterStyles::new(&doc);
    let style = styles
        .find(&named("long"), doc.root())
        .expect("author style");
    let out = styles.format_marker(&style, 1);
    assert_eq!(out, format!("{long}{long}{long}"));
}
