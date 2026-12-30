use super::*;
use crate::counters::AuthorCounterStyles;
use sand::at_rules::counter_style::parse;
use wave_dom::Document;

const RULES: &[(&str, &str)] = &[
    ("cyc", "system: cyclic; symbols: a b c;"),
    ("fix", "system: fixed; symbols: a b;"),
    ("fix5", "system: fixed 5; symbols: a b;"),
    ("sym", "symbols: '*' '+';"),
    ("alpha", "system: alphabetic; symbols: x y;"),
    ("num", "system: numeric; symbols: o i;"),
    ("add", "system: additive; additive-symbols: 6 vi, 5 v, 1 i;"),
    ("zero", "system: additive; additive-symbols: 5 v, 0 nil;"),
    (
        "neg",
        "system: numeric; symbols: '0' '1'; negative: '(' ')';",
    ),
    ("wide", "system: extends lower-roman; range: auto;"),
    (
        "below",
        "system: additive; additive-symbols: 5 v, calc(-1) nil;",
    ),
    (
        "affix",
        "system: cyclic; symbols: x; suffix: '! '; pad: 2 '0';",
    ),
    ("keep", "system: extends affix; suffix: '. '; pad: 0 '';"),
    ("pad", "system: extends decimal; pad: 4 '0';"),
    (
        "both",
        "system: extends pad; pad: 5 '0'; negative: '(' ')';",
    ),
    ("mark", "system: extends decimal; pad: 3 'e\u{301}';"),
    (
        "few",
        "system: cyclic; symbols: x; range: 1 2, 5 infinite; fallback: lower-roman;",
    ),
    ("loop-a", "system: fixed; symbols: a; fallback: loop-b;"),
    ("loop-b", "system: fixed 2; symbols: b; fallback: loop-a;"),
    ("lost", "system: fixed; symbols: a; fallback: nowhere;"),
    (
        "base",
        "system: cyclic; symbols: x; range: 1 3; pad: 2 '_';",
    ),
    ("derived", "system: extends base; pad: 3 '.';"),
    (
        "cycle-a",
        "system: extends cycle-b; pad: 3 a; negative: '~';",
    ),
    ("cycle-b", "system: extends cycle-a; pad: 4 b;"),
    ("outside", "system: extends cycle-a; pad: 4 c;"),
    ("orphan", "system: extends nowhere; pad: 2 '0';"),
    ("lower-roman", "system: extends upper-roman;"),
];

const EXPECTED: &[(&str, i32, &str)] = &[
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
    ("few", 3, "III"),
    ("few", 9, "x"),
    ("loop-a", 2, "b"),
    ("loop-a", 3, "3"),
    ("lost", 2, "2"),
    ("derived", 1, "..x"),
    ("derived", 4, "4"),
    ("outside", -1, "~cc1"),
    ("cycle-a", -1, "~a1"),
    ("cycle-b", -1, "-bb1"),
    ("lower-roman", 4, "IV"),
    ("wide", 4001, "MMMMI"),
    ("below", 0, "nil"),
    ("below", 10, "vv"),
];

fn document(rules: &[(&str, &str)]) -> Document {
    let css: String = rules
        .iter()
        .map(|(name, block)| format!("@counter-style {name} {{ {block} }}"))
        .collect();
    let mut doc = Document::from_html(&format!(
        "<!doctype html><html><head><style>{css}</style></head><body></body></html>"
    ));
    doc.resolve_styles();
    doc
}

#[test]
fn sand_rules_match_stylo_rules() {
    let doc = document(RULES);
    let root = doc.root();
    let mut stylo = AuthorCounterStyles::new(&doc);
    let mut lookup = |name: &str, _: NodeId| {
        let (_, block) = RULES.iter().find(|(key, _)| *key == name)?;
        Some((root, parse(name, block)?))
    };
    let mut sand = SandAuthorCounterStyles::new(root, &mut lookup);
    for &(name, value, text) in EXPECTED {
        let reference = CounterStyleRef::Name(name.to_owned());
        let actual = sand.format(&reference, root, value);
        assert_eq!(actual, text, "sand {name} {value}");
        let expected = stylo.format(&reference, root, value);
        assert_eq!(actual, expected, "stylo {name} {value}");
    }
    for &(name, value, text) in &[("affix", 1, "0x! "), ("keep", 1, "x. ")] {
        let reference = CounterStyleRef::Name(name.to_owned());
        let sand_style = sand.find(&reference, root).expect("sand style");
        assert_eq!(
            sand.format_marker(&sand_style, value),
            text,
            "sand marker {name}"
        );
        let stylo_style = stylo.find(&reference, root).expect("stylo style");
        assert_eq!(
            stylo.format_marker(&stylo_style, value),
            text,
            "stylo marker {name}"
        );
    }
}

#[test]
fn symbols_function_keeps_its_system_and_symbols() {
    let expected = CounterStyleRef::Symbols {
        system: SymbolsSystem::Cyclic,
        symbols: Box::new(["*".to_owned(), "+".to_owned()]),
    };
    let cyclic = parse_counter_style_ref("symbols(cyclic '*' \"+\")");
    assert_eq!(cyclic, expected);
    let default = CounterStyleRef::Symbols {
        system: SymbolsSystem::Symbolic,
        symbols: Box::new(["a".to_owned()]),
    };
    assert_eq!(parse_counter_style_ref("symbols('a')"), default);
    let name = parse_counter_style_ref("lower-roman");
    assert_eq!(name, CounterStyleRef::Name("lower-roman".to_owned()));
}
