use super::*;

fn style(name: &str, block: &str) -> CounterStyle {
    parse(name, block).unwrap()
}

fn id(text: &str) -> Symbol {
    Symbol::Ident(text.to_owned())
}

fn string(text: &str) -> Symbol {
    Symbol::String(text.to_owned())
}

#[test]
fn parses_each_system() {
    let cyclic = style("cyc", "system: cyclic; symbols: a b;");
    assert_eq!(cyclic.system, System::Cyclic);
    assert_eq!(cyclic.symbols, [id("a"), id("b")]);
    assert_eq!(cyclic.suffix, string(". "));
    assert_eq!(cyclic.negative, (string("-"), None));
    assert_eq!(
        style("fix", "system: fixed 5; symbols: a;").system,
        System::Fixed(5)
    );
    assert_eq!(
        style("fix1", "system: fixed; symbols: a;").system,
        System::Fixed(1)
    );
    assert_eq!(style("sym", "symbols: '*' '+';").system, System::Symbolic);
    assert_eq!(
        style("alpha", "system: alphabetic; symbols: x y;").system,
        System::Alphabetic
    );
    assert_eq!(
        style("num", "system: numeric; symbols: o i;").system,
        System::Numeric
    );
    let add = style("add", "system: additive; additive-symbols: 6 vi, 5 v, 1 i;");
    assert_eq!(add.system, System::Additive);
    assert_eq!(
        add.additive_symbols,
        [(6, id("vi")), (5, id("v")), (1, id("i"))]
    );
    assert_eq!(
        style("ext", "system: extends decimal;").system,
        System::Extends("decimal".into())
    );
}

#[test]
fn invalid_rules_are_rejected() {
    for (name, block) in [
        ("decimal", "symbols: a;"),
        ("disc", "symbols: a;"),
        ("none", "symbols: a;"),
        ("inherit", "symbols: a;"),
        ("no-symbols", "system: cyclic;"),
        ("one-alpha", "system: alphabetic; symbols: a;"),
        ("one-num", "system: numeric; symbols: o;"),
        ("no-add", "system: additive;"),
        ("bad-add", "system: additive; additive-symbols: 5 v, 5 x;"),
        ("bad-add2", "system: additive; additive-symbols: 1 i, 5 v;"),
        ("ext-sym", "system: extends decimal; symbols: a;"),
        ("ext-add", "system: extends decimal; additive-symbols: 1 a;"),
    ] {
        assert!(parse(name, block).is_none(), "{name}");
    }
}

#[test]
fn descriptors_parse_and_bad_ones_drop_alone() {
    let full = style(
        "full",
        "negative: '(' ')'; prefix: '['; suffix: ']'; range: -1 2, 5 infinite;\
             pad: 4 '0'; fallback: lower-roman; system: numeric; symbols: '0' '1';\
             speak-as: numbers;",
    );
    assert_eq!(full.negative, (string("("), Some(string(")"))));
    assert_eq!(full.prefix, string("["));
    assert_eq!(full.suffix, string("]"));
    assert_eq!(
        full.range,
        [
            (CounterBound::Integer(-1), CounterBound::Integer(2)),
            (CounterBound::Integer(5), CounterBound::Infinite),
        ]
    );
    assert_eq!(full.pad, (4, string("0")));
    assert_eq!(full.fallback.as_deref(), Some("lower-roman"));
    assert_eq!(full.speak_as, SpeakAs::Numbers);
    assert!(style("auto", "symbols: a; range: auto;").range.is_empty());
    assert_eq!(
        style("open", "symbols: a; range: infinite 5;").range,
        [(CounterBound::Infinite, CounterBound::Integer(5))]
    );
    let bad = style(
        "bad",
        "system: numeric; symbols: o i; pad: -1 x; range: 5 1;\
             negative: ; prefix: ; fallback: none; system: bogus;",
    );
    assert_eq!(bad.system, System::Numeric);
    assert_eq!(bad.symbols, [id("o"), id("i")]);
    assert_eq!(bad.pad, (0, string("")));
    assert!(bad.range.is_empty());
    assert_eq!(bad.negative, (string("-"), None));
    assert_eq!(bad.prefix, string(""));
    assert_eq!(bad.fallback, None);
    let order = style("order", "pad: '0' 3; symbols: a;");
    assert_eq!(order.pad, (3, string("0")));
}

#[test]
fn later_duplicates_win_and_symbol_kinds_parse() {
    let dup = style(
        "dup",
        "system: cyclic; system: fixed 5; symbols: a; symbols: \"x\\41 \" y;",
    );
    assert_eq!(dup.system, System::Fixed(5));
    assert_eq!(dup.symbols, [string("xA"), id("y")]);
    let kinds = style("kinds", "symbols: 'one' two \"three\";");
    assert_eq!(kinds.symbols, [string("one"), id("two"), string("three")]);
}

#[test]
fn image_symbols_are_rejected() {
    assert!(parse("img", "symbols: url(x.png) a;").is_none());
    assert!(parse("img-fn", "symbols: linear-gradient(red, blue) a;").is_none());
}
