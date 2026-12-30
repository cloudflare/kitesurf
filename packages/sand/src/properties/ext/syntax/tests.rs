use super::*;
use crate::values::calc::EvalContext;

fn parse_value(syntax: &'static Syntax, text: &str) -> Option<ExtValue> {
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    let ctx = ExtCtx {
        eval: &eval,
        dark_mode: false,
        limits: &limits,
        writing_mode: WritingMode::HorizontalTb,
        parent_ext: ExtId(0),
    };
    let mut pool = StylePool::new();
    parse(syntax, text, &mut pool, &ctx)
}

#[test]
fn integer_calc_rounds_like_stylo() {
    let syntax = Box::leak(Box::new(Syntax::Integer { min: -10, max: 10 }));
    assert_eq!(
        parse_value(syntax, "calc(-2.5)"),
        Some(ExtValue::Integer(-2))
    );
    assert_eq!(
        parse_value(syntax, "calc(-3.6)"),
        Some(ExtValue::Integer(-4))
    );
    assert_eq!(parse_value(syntax, "calc(2.5)"), Some(ExtValue::Integer(3)));
    let any = Box::leak(Box::new(Syntax::Integer {
        min: i32::MIN,
        max: i32::MAX,
    }));
    assert_eq!(
        parse_value(any, "9999999999"),
        Some(ExtValue::Integer(i32::MAX))
    );
    assert_eq!(
        parse_value(any, "-9999999999"),
        Some(ExtValue::Integer(i32::MIN))
    );
}

#[test]
fn leading_keyword_keeps_the_order_of_alternatives() {
    static TABLE: Syntax = Syntax::Keywords(&["top"]);
    static IDENT: Syntax = Syntax::Ident { not: &[] };
    static KEYWORD_FIRST: Syntax = Syntax::OneOf(&[TABLE, IDENT]);
    static IDENT_FIRST: Syntax = Syntax::OneOf(&[IDENT, TABLE]);
    static NESTED: Syntax = Syntax::OneOf(&[KEYWORD_FIRST, IDENT]);
    static NESTED_IDENT_FIRST: Syntax = Syntax::OneOf(&[IDENT_FIRST, TABLE]);
    assert_eq!(leading_keyword(&KEYWORD_FIRST, "TOP"), Some("top"));
    assert_eq!(leading_keyword(&KEYWORD_FIRST, "other"), None);
    assert_eq!(leading_keyword(&KEYWORD_FIRST, "top top"), None);
    assert_eq!(leading_keyword(&IDENT_FIRST, "top"), None);
    assert_eq!(leading_keyword(&NESTED, "TOP"), Some("top"));
    assert_eq!(leading_keyword(&NESTED, "other"), None);
    assert_eq!(leading_keyword(&NESTED_IDENT_FIRST, "top"), None);
}

#[test]
fn any_order_spills_past_inline_slots() {
    static FIVE: [Syntax; 5] = [
        Syntax::Keywords(&["a"]),
        Syntax::Keywords(&["b"]),
        Syntax::Keywords(&["c"]),
        Syntax::Keywords(&["d"]),
        Syntax::Keywords(&["e"]),
    ];
    static ANY_FIVE: Syntax = Syntax::AnyOrder(&FIVE);
    assert_eq!(
        parse_value(&ANY_FIVE, "e c a"),
        Some(ExtValue::List {
            sep: Sep::Space,
            items: vec![
                ExtValue::Keyword("a"),
                ExtValue::Keyword("c"),
                ExtValue::Keyword("e"),
            ]
            .into_boxed_slice(),
        })
    );
}

#[test]
fn unclosed_function_closes_at_end() {
    let inner = Box::leak(Box::new(Syntax::Length { min: 0.0 }));
    let func = Box::leak(Box::new(Syntax::Func("foo", inner)));
    assert_eq!(
        parse_value(func, "foo(10px"),
        Some(ExtValue::Func {
            name: "foo",
            args: Box::new(ExtValue::Px(10.0)),
        })
    );
    assert_eq!(parse_value(inner, "calc(10px"), Some(ExtValue::Px(10.0)));
}

#[test]
fn unclosed_depth_over_limit_is_refused() {
    let url = Box::leak(Box::new(Syntax::Url));
    let depth = usize::from(StyleLimits::default().max_nesting_depth) + 1;
    assert_eq!(parse_value(url, &"url(".repeat(depth)), None);
    let color = Box::leak(Box::new(Syntax::Color));
    assert!(parse_value(color, "rgb(0 0 0").is_some());
}

#[test]
fn ext_url_rejects_extra_tokens_and_preserves_escaped_trailing_space() {
    let url = Box::leak(Box::new(Syntax::Url));
    assert_eq!(parse_value(url, "url(\"a\" \"b\")"), None);
    assert_eq!(
        parse_value(url, "url(a\\ )"),
        Some(ExtValue::Url("a ".into()))
    );
    assert_eq!(parse_value(url, "url(a)"), Some(ExtValue::Url("a".into())));
}

#[test]
fn finite_literal_over_f32_is_clamped() {
    let syntax = Box::leak(Box::new(Syntax::Number {
        min: 0.0,
        max: f32::MAX,
    }));
    assert_eq!(
        parse_value(syntax, "1e40"),
        Some(ExtValue::Number(f32::MAX))
    );
    assert_eq!(parse_value(syntax, "-1e40"), None);
    let bounded = Box::leak(Box::new(Syntax::Number { min: 0.0, max: 1.0 }));
    assert_eq!(parse_value(bounded, "1e40"), None);
}

#[test]
fn axis_aliases_follow_writing_mode() {
    let syntax = Box::leak(Box::new(Syntax::AxisAliases {
        horizontal: &[("inline", "horizontal"), ("block", "vertical")],
        vertical: &[("inline", "vertical"), ("block", "horizontal")],
    }));
    let eval = EvalContext::default();
    let limits = StyleLimits::default();
    let mut pool = StylePool::new();
    let h = ExtCtx {
        eval: &eval,
        dark_mode: false,
        limits: &limits,
        writing_mode: WritingMode::HorizontalTb,
        parent_ext: ExtId(0),
    };
    assert_eq!(
        parse(syntax, "inline", &mut pool, &h),
        Some(ExtValue::Keyword("horizontal"))
    );
    let v = ExtCtx {
        writing_mode: WritingMode::VerticalRl,
        ..h
    };
    assert_eq!(
        parse(syntax, "inline", &mut pool, &v),
        Some(ExtValue::Keyword("vertical"))
    );
}

#[test]
fn position_node_parses_pairs_and_origin_depth() {
    let pair = Box::leak(Box::new(Syntax::Position { depth: false }));
    assert_eq!(
        parse_value(pair, "center"),
        Some(ExtValue::List {
            sep: Sep::Space,
            items: vec![
                ExtValue::LengthPct(LengthPct::Pct(50.0)),
                ExtValue::LengthPct(LengthPct::Pct(50.0)),
            ]
            .into_boxed_slice(),
        })
    );
    assert_eq!(parse_value(pair, "bottom 10px"), None);
    let origin = Box::leak(Box::new(Syntax::Position { depth: true }));
    assert_eq!(
        parse_value(origin, "center bottom 10px"),
        Some(ExtValue::List {
            sep: Sep::Space,
            items: vec![
                ExtValue::LengthPct(LengthPct::Pct(50.0)),
                ExtValue::LengthPct(LengthPct::Pct(100.0)),
                ExtValue::Px(10.0),
            ]
            .into_boxed_slice(),
        })
    );
    assert_eq!(
        parse_value(origin, "left top"),
        Some(ExtValue::List {
            sep: Sep::Space,
            items: vec![
                ExtValue::LengthPct(LengthPct::Pct(0.0)),
                ExtValue::LengthPct(LengthPct::Pct(0.0)),
                ExtValue::Px(0.0),
            ]
            .into_boxed_slice(),
        })
    );
}

#[test]
fn position_axis_node_is_a_comma_list() {
    let axis = Box::leak(Box::new(Syntax::PositionAxis { horizontal: true }));
    assert_eq!(
        parse_value(axis, "center, left"),
        Some(ExtValue::List {
            sep: Sep::Comma,
            items: vec![
                ExtValue::LengthPct(LengthPct::Pct(50.0)),
                ExtValue::LengthPct(LengthPct::Pct(0.0)),
            ]
            .into_boxed_slice(),
        })
    );
    assert_eq!(parse_value(axis, "top"), None);
    assert!(matches!(
        parse_value(axis, "left, right, center"),
        Some(ExtValue::List { items, .. }) if items.len() == 3
    ));
}

#[test]
fn rect_node_expands_and_shortens() {
    let side = Box::leak(Box::new(Syntax::Length { min: f32::MIN }));
    let rect = Box::leak(Box::new(Syntax::Rect(side)));
    assert_eq!(parse_value(rect, "1px"), Some(ExtValue::Px(1.0)));
    assert_eq!(
        parse_value(rect, "1px 2px"),
        Some(ExtValue::List {
            sep: Sep::Space,
            items: vec![ExtValue::Px(1.0), ExtValue::Px(2.0)].into_boxed_slice(),
        })
    );
    assert_eq!(
        parse_value(rect, "1px 2px 3px"),
        Some(ExtValue::List {
            sep: Sep::Space,
            items: vec![ExtValue::Px(1.0), ExtValue::Px(2.0), ExtValue::Px(3.0)].into_boxed_slice(),
        })
    );
    assert_eq!(
        parse_value(rect, "1px 2px 1px 2px"),
        Some(ExtValue::List {
            sep: Sep::Space,
            items: vec![ExtValue::Px(1.0), ExtValue::Px(2.0)].into_boxed_slice(),
        })
    );
    assert_eq!(parse_value(rect, "1px 2px 3px 4px 5px"), None);
}

fn closed(text: &str, limits: &StyleLimits) -> Option<String> {
    declaration_value(text, limits).map(|value| value.into_owned())
}

#[test]
fn declaration_value_closes_open_text_and_rejects_invalid_text() {
    let limits = StyleLimits::default();
    assert_eq!(
        closed("a (b) \"c\"", &limits).as_deref(),
        Some("a (b) \"c\"")
    );
    assert_eq!(closed("f([{", &limits).as_deref(), Some("f([{}])"));
    assert_eq!(closed("(\"a)", &limits).as_deref(), Some("(\"a)\")"));
    assert_eq!(closed("'a", &limits).as_deref(), Some("'a'"));
    assert_eq!(closed("\"a\\", &limits).as_deref(), Some("\"a\\\n\""));
    assert_eq!(closed("'a\\", &limits).as_deref(), Some("'a\\\n'"));
    assert_eq!(closed("a /* b", &limits).as_deref(), Some("a /* b*/"));
    assert_eq!(closed("(a /* b", &limits).as_deref(), Some("(a /* b*/)"));
    assert_eq!(closed("a /* /*/", &limits).as_deref(), Some("a /* /*/"));
    assert_eq!(closed("a /* b */", &limits).as_deref(), Some("a /* b */"));
    assert_eq!(closed("url(a", &limits).as_deref(), Some("url(a)"));
    assert_eq!(closed("a\\", &limits).as_deref(), Some("a\\\u{FFFD}"));
    assert_eq!(closed("a\0b", &limits).as_deref(), Some("a\u{FFFD}b"));
    assert_eq!(closed(")", &limits), None);
    assert_eq!(closed("(]", &limits), None);
    assert_eq!(closed("a; b", &limits), None);
    assert_eq!(closed("a ! b", &limits), None);
    assert_eq!(closed("\"a\nb\"", &limits), None);
    assert_eq!(closed("url(a b)", &limits), None);
    let max = format!("{}x{}", "(".repeat(300), ")".repeat(300));
    assert_eq!(closed(&max, &limits).as_deref(), Some(max.as_str()));
    assert!(declaration_value("a,b", &limits).is_some());
}

#[test]
fn plain_balance_scan_agrees_with_the_tokenizer() {
    let limits = StyleLimits::default();
    let parts = [
        "(", ")", "[", "]", "{", "}", "\"", "'", "\\", "/", "/*", "*/", ";", "!", "url(", "a", " ",
        "\n", "\0",
    ];
    let mut accepted = 0;
    for index in 0..parts.len().pow(4) {
        let mut text = String::new();
        let mut rest = index;
        for _ in 0..4 {
            text.push_str(parts[rest % parts.len()]);
            rest /= parts.len();
        }
        if !plainly_balanced(text.as_bytes(), 0) {
            continue;
        }
        accepted += 1;
        let kept = with_tokens(&text, &limits, |tokens| {
            value_closers(&text, tokens)
                .is_some_and(|(stack, end)| stack.is_empty() && end.is_empty())
        });
        assert!(kept, "{text:?}");
    }
    assert!(accepted > 1000, "accepted={accepted}");
    assert!(plainly_balanced(b"var(--a, rgb(0 0 0 / 50%)) \"x)\"", 0));
}

#[test]
fn declaration_value_borrows_plain_text_without_tokenizing() {
    let limits = StyleLimits::default();
    let plain = "a,".repeat(64 * 1024);
    assert!(matches!(
        declaration_value(&plain, &limits),
        Some(Cow::Borrowed(_))
    ));
    assert!(matches!(
        declaration_value("red", &limits),
        Some(Cow::Borrowed(_))
    ));
    assert_eq!(
        closed("(a) (b) (c) (d) (e)", &limits).as_deref(),
        Some("(a) (b) (c) (d) (e)")
    );
    assert_eq!(closed("(a) (b)", &limits).as_deref(), Some("(a) (b)"));
}
