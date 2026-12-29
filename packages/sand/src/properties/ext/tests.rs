// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use super::syntax::{parse, ComponentKind, ExtCtx, Input, Syntax};
use super::value::{ExtValue, Sep};
use crate::computed::types::{ColorRef, LengthPct, Rgba8};
use crate::computed::{ExtId, StylePool};
use crate::limits::StyleLimits;
use crate::values::calc::EvalContext;

fn leak(syntax: Syntax) -> &'static Syntax {
    Box::leak(Box::new(syntax))
}
fn list<T>(values: Vec<T>) -> &'static [T] {
    Box::leak(values.into_boxed_slice())
}
fn kw(words: &'static [&'static str]) -> &'static Syntax {
    leak(Syntax::Keywords(words))
}
fn num(min: f32, max: f32) -> &'static Syntax {
    leak(Syntax::Number { min, max })
}
fn repeat(item: &'static Syntax, sep: Sep, min: usize, max: usize) -> &'static Syntax {
    leak(Syntax::Repeat {
        item,
        sep,
        min,
        max,
    })
}

fn run(syntax: &'static Syntax, text: &str, limits: &StyleLimits) -> Option<(ExtValue, StylePool)> {
    let eval = EvalContext::default();
    let ctx = ExtCtx {
        eval: &eval,
        dark_mode: false,
        limits,
        writing_mode: crate::computed::WritingMode::HorizontalTb,
        parent_ext: ExtId(0),
    };
    let mut pool = StylePool::new();
    let value = parse(syntax, text, &mut pool, &ctx)?;
    Some((value, pool))
}

fn value(syntax: &'static Syntax, text: &str) -> Option<ExtValue> {
    run(syntax, text, &StyleLimits::default()).map(|(value, _)| value)
}

fn write_text(syntax: &'static Syntax, text: &str) -> Option<String> {
    let (value, pool) = run(syntax, text, &StyleLimits::default())?;
    let mut out = String::new();
    value.write(&pool, &mut out);
    Some(out)
}

fn hash_of(value: &ExtValue) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn custom_ident(
    input: &mut Input<'_>,
    _pool: &mut StylePool,
    _ctx: &ExtCtx<'_>,
) -> Option<ExtValue> {
    let component = input.next_component()?;
    if component.kind() != ComponentKind::Ident {
        return None;
    }
    Some(ExtValue::Keyword("custom"))
}

fn rewrite_normal(value: ExtValue) -> Option<ExtValue> {
    match value {
        ExtValue::Keyword("normal") => Some(ExtValue::Keyword("none")),
        _ => None,
    }
}

#[test]
fn combinators_accept_and_refuse() {
    // Stylo keywords/ident rules: values/specified/position.rs ObjectFit ToCss.
    let keywords = kw(list(vec!["fill", "contain"]));
    assert_eq!(value(keywords, "FILL"), Some(ExtValue::Keyword("fill")));
    assert_eq!(value(keywords, "cover"), None);
    let alias = leak(Syntax::Alias(list(vec![("start", "flex-start")])));
    assert_eq!(value(alias, "START"), Some(ExtValue::Keyword("flex-start")));
    assert_eq!(value(alias, "end"), None);
    // Stylo lengths/numbers: values/computed/length.rs, percentage.rs.
    let integer = leak(Syntax::Integer { min: -2, max: 2 });
    assert_eq!(value(integer, "2"), Some(ExtValue::Integer(2)));
    assert_eq!(value(integer, "3"), None);
    let number = num(0.0, 1.0);
    assert_eq!(value(number, "0.5"), Some(ExtValue::Number(0.5)));
    assert_eq!(value(number, "1.5"), None);
    let percent = leak(Syntax::Percent { min: 0.0 });
    assert_eq!(value(percent, "50%"), Some(ExtValue::Percent(50.0)));
    assert_eq!(value(percent, "-1%"), None);
    let length = leak(Syntax::Length { min: 0.0 });
    assert_eq!(value(length, "10px"), Some(ExtValue::Px(10.0)));
    assert_eq!(value(length, "0"), Some(ExtValue::Px(0.0)));
    assert_eq!(value(length, "-1px"), None);
    let length_pct = leak(Syntax::LengthPct { min: 0.0 });
    assert_eq!(
        value(length_pct, "50%"),
        Some(ExtValue::LengthPct(LengthPct::Pct(50.0)))
    );
    assert_eq!(value(length_pct, "-10px"), None);
    // Stylo angles/times: values/computed/angle.rs, time.rs.
    let angle = leak(Syntax::Angle);
    assert_eq!(value(angle, "0.25turn"), Some(ExtValue::Angle(90.0)));
    assert_eq!(value(angle, "10"), None);
    let time = leak(Syntax::Time { min: 0.0 });
    assert_eq!(value(time, "500ms"), Some(ExtValue::Time(0.5)));
    assert_eq!(value(time, "-1s"), None);
    // Stylo colors/images: values/computed/color.rs, values/generics/image.rs.
    let color = leak(Syntax::Color);
    assert_eq!(
        value(color, "red"),
        Some(ExtValue::Color(ColorRef::from_rgba8(Rgba8([
            255, 0, 0, 255
        ]))))
    );
    assert_eq!(
        value(color, "currentColor"),
        Some(ExtValue::Color(ColorRef::CURRENT))
    );
    assert_eq!(value(color, "notacolor"), None);
    let image = leak(Syntax::Image);
    assert_eq!(write_text(image, "NONE").as_deref(), Some("none"));
    assert_eq!(value(image, "not-an-image"), None);
    let url = leak(Syntax::Url);
    assert_eq!(
        write_text(url, "url(a.png)").as_deref(),
        Some("url(\"a.png\")")
    );
    assert_eq!(value(url, "url(a b)"), None);
    let string = leak(Syntax::Str);
    assert_eq!(value(string, "'a b'"), Some(ExtValue::Str("a b".into())));
    assert_eq!(value(string, "a"), None);
    let ident = leak(Syntax::Ident {
        not: list(vec!["foo"]),
    });
    assert_eq!(value(ident, "bar"), Some(ExtValue::Ident("bar".into())));
    assert_eq!(value(ident, "foo"), None);
    assert_eq!(value(ident, "initial"), None);
    assert_eq!(value(ident, "default"), None);
    let seq = leak(Syntax::Seq(
        Sep::Space,
        list(vec![
            *num(0.0, 10.0),
            Syntax::Opt(kw(list(vec!["solid"]))),
            *kw(list(vec!["red", "blue"])),
        ]),
    ));
    assert_eq!(write_text(seq, "1 /*x*/ red").as_deref(), Some("1 red"));
    assert_eq!(
        write_text(seq, "1   solid   blue").as_deref(),
        Some("1 solid blue")
    );
    assert_eq!(value(seq, "1 solid"), None);
    let one_of = leak(Syntax::OneOf(list(vec![
        *kw(list(vec!["auto"])),
        *num(0.0, 10.0),
    ])));
    assert_eq!(write_text(one_of, "AUTO").as_deref(), Some("auto"));
    assert_eq!(write_text(one_of, "2").as_deref(), Some("2"));
    assert_eq!(value(one_of, "nope"), None);
    let rep = repeat(num(0.0, 10.0), Sep::Comma, 1, 2);
    assert_eq!(write_text(rep, "1, 2").as_deref(), Some("1, 2"));
    assert_eq!(value(rep, "1, 2, 3"), None);
    assert_eq!(value(rep, ""), None);
    let func = leak(Syntax::Func("foo", leak(Syntax::Length { min: 0.0 })));
    assert_eq!(write_text(func, "FOO(1px)").as_deref(), Some("foo(1px)"));
    assert_eq!(value(func, "bar(1px)"), None);
    let map = leak(Syntax::Map(
        kw(list(vec!["normal", "auto"])),
        rewrite_normal,
    ));
    assert_eq!(write_text(map, "normal").as_deref(), Some("none"));
    assert_eq!(value(map, "auto"), None);
    let custom = leak(Syntax::Custom(custom_ident));
    assert_eq!(value(custom, "x"), Some(ExtValue::Keyword("custom")));
    assert_eq!(value(custom, "1"), None);
    let opt = leak(Syntax::Opt(num(0.0, 1.0)));
    assert_eq!(value(opt, ""), None);
}

#[test]
fn calc_clamps_while_plain_out_of_range_is_refused() {
    // Stylo calc range clamping: values/specified/number.rs, wpt calc-length.html.
    let number = num(0.0, 10.0);
    assert_eq!(value(number, "calc(20)"), Some(ExtValue::Number(10.0)));
    assert_eq!(value(number, "20"), None);
    let integer = leak(Syntax::Integer { min: 0, max: 10 });
    assert_eq!(value(integer, "calc(3.6)"), Some(ExtValue::Integer(4)));
    assert_eq!(value(integer, "11"), None);
    let length = leak(Syntax::Length { min: 0.0 });
    assert_eq!(value(length, "calc(10px - 20px)"), Some(ExtValue::Px(0.0)));
    assert_eq!(value(length, "-5px"), None);
    let time = leak(Syntax::Time { min: 0.0 });
    assert_eq!(value(time, "calc(1s - 2s)"), Some(ExtValue::Time(0.0)));
    assert_eq!(value(time, "calc(500ms + 1s)"), Some(ExtValue::Time(1.5)));
}

#[test]
fn any_order_writes_in_table_order() {
    // Stylo TextDecorationLine order: values/specified/text.rs mixed flags line 285.
    let flags = leak(Syntax::AnyOrder(list(vec![
        *kw(list(vec!["underline"])),
        *kw(list(vec!["overline"])),
        *kw(list(vec!["line-through"])),
        *kw(list(vec!["blink"])),
    ])));
    assert_eq!(
        write_text(flags, "blink OVERLINE underline").as_deref(),
        Some("underline overline blink")
    );
    assert_eq!(value(flags, "underline underline"), None);
    assert_eq!(value(flags, "underline unknown"), None);
}

#[test]
fn identifier_and_string_escapes_match_cssparser() {
    // Expected text from cssparser-0.38.0/src/serializer.rs serialize_identifier/string.
    let mut out = String::new();
    ExtValue::Ident("a b".into()).write(&StylePool::new(), &mut out);
    assert_eq!(out, "a\\ b");
    out.clear();
    ExtValue::Ident("1a".into()).write(&StylePool::new(), &mut out);
    assert_eq!(out, "\\31 a");
    out.clear();
    ExtValue::Str("a\"b\n\0".into()).write(&StylePool::new(), &mut out);
    assert_eq!(out, "\"a\\\"b\\a \u{FFFD}\"");
    out.clear();
    ExtValue::Url("a b\"c".into()).write(&StylePool::new(), &mut out);
    assert_eq!(out, "url(\"a b\\\"c\")");
    let string = leak(Syntax::Str);
    assert_eq!(
        write_text(string, "\"a\\\"b\"").as_deref(),
        Some("\"a\\\"b\"")
    );
}

#[test]
fn huge_comma_list_is_refused_quickly() {
    // Hostile input bounded by Repeat max.
    let rep = repeat(num(0.0, 10.0), Sep::Comma, 1, 8);
    let text = vec!["1"; 100_000].join(",");
    assert_eq!(value(rep, &text), None);
}

#[test]
fn deep_function_nesting_does_not_overflow() {
    // Nesting is bounded by StyleLimits::max_nesting_depth (limits.rs).
    let mut syntax = kw(list(vec!["ok"]));
    for _ in 0..1_000 {
        syntax = leak(Syntax::Func("f", syntax));
    }
    let text = format!("{}ok{}", "f(".repeat(1_000), ")".repeat(1_000));
    assert_eq!(value(syntax, &text), None);
    let shallow = leak(Syntax::Func(
        "f",
        leak(Syntax::Func("f", kw(list(vec!["ok"])))),
    ));
    assert_eq!(write_text(shallow, "f(F(OK))").as_deref(), Some("f(f(ok))"));
}

#[test]
fn equal_values_hash_equal_with_canonical_zero() {
    // canon_f32 in computed/types.rs maps -0.0 and NaN to 0.0.
    let list0 = |sep: Sep| ExtValue::List {
        sep,
        items: vec![ExtValue::Number(0.0)].into_boxed_slice(),
    };
    let listn = |sep: Sep| ExtValue::List {
        sep,
        items: vec![ExtValue::Number(-0.0)].into_boxed_slice(),
    };
    let pairs = [
        (ExtValue::Number(-0.0), ExtValue::Number(0.0)),
        (ExtValue::Percent(-0.0), ExtValue::Percent(0.0)),
        (ExtValue::Px(-0.0), ExtValue::Px(0.0)),
        (ExtValue::Angle(-0.0), ExtValue::Angle(0.0)),
        (ExtValue::Time(-0.0), ExtValue::Time(0.0)),
        (
            ExtValue::LengthPct(LengthPct::Px(-0.0)),
            ExtValue::LengthPct(LengthPct::Px(0.0)),
        ),
        (listn(Sep::Space), list0(Sep::Space)),
    ];
    for (left, right) in pairs {
        assert_eq!(left, right);
        assert_eq!(hash_of(&left), hash_of(&right));
    }
    assert_ne!(list0(Sep::Comma), list0(Sep::Space));
}

fn row_syntax(id: crate::properties::PropertyId) -> &'static Syntax {
    super::row(id).expect("ext row").syntax
}

#[test]
fn shape_outside_matches_stylo_and_wpt() {
    // Stylo values/generics/basic_shape.rs GenericShapeOutside ToCss and WPT
    // css-shapes/parsing/shape-outside-computed.html, shape-outside-valid-position.html.
    let syntax = row_syntax(crate::properties::PropertyId::ShapeOutside);
    let cases = [
        ("none", "none"),
        ("padding-box", "padding-box"),
        ("circle() margin-box", "circle()"),
        ("circle(1px) border-box", "circle(1px) border-box"),
        ("circle(4% at top right)", "circle(4% at 100% 0%)"),
        ("circle(at 10%)", "circle(at 10% 50%)"),
        (
            "ellipse(farthest-side 20px at center top)",
            "ellipse(farthest-side 20px at 50% 0%)",
        ),
        ("inset(0px round 0 1px)", "inset(0px round 0px 1px)"),
        (
            "rect(0 100% 200px 4em)",
            "inset(0px 0% calc(100% - 200px) 64px)",
        ),
        ("path('M0,0L100,0Z')", "path(\"M 0 0 L 100 0 Z\")"),
        ("image(red)", "image(rgb(255, 0, 0))"),
        (
            "linear-gradient(45deg, red calc(25% + 10px), blue 80%)",
            "linear-gradient(45deg, rgb(255, 0, 0) calc(25% + 10px), rgb(0, 0, 255) 80%)",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(
            write_text(syntax, input).as_deref(),
            Some(expected),
            "{input}"
        );
    }
    // Stylo AllowedBasicShapes::SHAPE_OUTSIDE excludes shape(); ShapeBox has no fill-box.
    // image(<color>) is tried before the image and shape branches, and a failed color
    // aborts the whole value instead of falling through.
    for input in [
        "shape(from 0px 0px, line to 10px 10px)",
        "fill-box",
        "circle(1px) margin-box padding-box",
        "circle(1px) fill-box",
        "circle(1px) none",
        "none circle()",
        "image()",
        "image(\"x.png\")",
        "image(red) circle(1px)",
    ] {
        assert_eq!(value(syntax, input), None, "{input}");
    }
}

#[test]
fn offset_path_matches_stylo_and_wpt() {
    // Stylo values/generics/motion.rs OffsetPath and RayFunction ToCss, WPT
    // css-motion/parsing/offset-path-computed.html and shape-outside-computed.html.
    let syntax = row_syntax(crate::properties::PropertyId::OffsetPath);
    let cases = [
        ("none", "none"),
        ("border-box", "border-box"),
        (
            "circle(4% at top right) border-box",
            "circle(4% at 100% 0%)",
        ),
        ("circle(closest-side)", "circle()"),
        (
            "content-box ellipse(50% 60% at 50% 50%)",
            "ellipse(50% 60% at 50% 50%) content-box",
        ),
        (
            "ray(0.25turn closest-corner contain)",
            "ray(90deg closest-corner contain)",
        ),
        (
            "ray(0deg at center center contain)",
            "ray(0deg contain at 50% 50%)",
        ),
        ("fill-box", "fill-box"),
        ("stroke-box", "stroke-box"),
        ("view-box", "view-box"),
        ("ray(200grad farthest-side)", "ray(180deg farthest-side)"),
        ("ray(-720deg sides)", "ray(-720deg sides)"),
        ("ray(0rad closest-side)", "ray(0deg)"),
        ("rect(0px 100% auto 4em round 0)", "inset(0px 0% 0% 64px)"),
        (
            "xywh(0 1% 2px 3em)",
            "inset(1% calc(100% - 2px) calc(99% - 48px) 0px)",
        ),
        (
            "path(\"m 10 20 l 20 30 Z l 50 60 Z\")",
            "path(\"m 10 20 l 20 30 Z l 50 60 Z\")",
        ),
        (
            "shape(from 0px 0px, line to 10px 10px)",
            "shape(from 0px 0px, line to 10px 10px)",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(
            write_text(syntax, input).as_deref(),
            Some(expected),
            "{input}"
        );
    }
    // CoordBox excludes margin-box; ShapeType::Outline rejects fill-rule.
    for input in [
        "margin-box",
        "path(evenodd, 'M0,0L1,1')",
        "none circle()",
        "ray()",
        "ray(0 sides)",
        "circle(1px) circle(1px)",
    ] {
        assert_eq!(value(syntax, input), None, "{input}");
    }
}

#[test]
fn d_property_matches_stylo() {
    // Stylo values/specified/svg.rs DProperty and svg_path.rs SVGPathData ToCss.
    let syntax = row_syntax(crate::properties::PropertyId::D);
    let cases = [
        ("none", "none"),
        ("path('M0,0L100,0Z')", "path(\"M 0 0 L 100 0 Z\")"),
        ("path('')", "path(\"\")"),
        (
            "path('m10,10h80v80h-80z')",
            "path(\"m 10 10 h 80 v 80 h -80 Z\")",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(
            write_text(syntax, input).as_deref(),
            Some(expected),
            "{input}"
        );
    }
    for input in ["'M0,0L100,0Z'", "path('M0,0L')", "path('L0,0')"] {
        assert_eq!(value(syntax, input), None, "{input}");
    }
}

#[test]
fn offset_longhands_and_shape_properties_match_chrome() {
    use crate::properties::PropertyId::*;
    let cases: &[(crate::properties::PropertyId, &str, Option<&str>)] = &[
        (OffsetAnchor, "auto", Some("auto")),
        (OffsetAnchor, "center", Some("50% 50%")),
        (OffsetAnchor, "10px 20%", Some("10px 20%")),
        (OffsetAnchor, "normal", None),
        (OffsetPosition, "normal", Some("normal")),
        (OffsetPosition, "auto", Some("auto")),
        (OffsetPosition, "0px", Some("0px 50%")),
        (OffsetPosition, "bogus", None),
        (OffsetDistance, "calc(10px + 5%)", Some("calc(5% + 10px)")),
        (OffsetDistance, "-10px", Some("-10px")),
        (OffsetDistance, "auto", None),
        (OffsetRotate, "auto", Some("auto 0deg")),
        (OffsetRotate, "45deg", Some("45deg")),
        (OffsetRotate, "reverse", Some("auto 180deg")),
        (OffsetRotate, "reverse -10deg", Some("auto 170deg")),
        (OffsetRotate, "auto reverse", None),
        (BorderShape, "none", Some("none")),
        (BorderShape, "circle(50%)", Some("circle(50%)")),
        (
            BorderShape,
            "circle(50%) border-box",
            Some("circle(50%) border-box"),
        ),
        (
            BorderShape,
            "circle(50%) border-box circle(50%)",
            Some("circle(50%) circle(50%)"),
        ),
        (
            BorderShape,
            "circle(50%) padding-box circle(50%)",
            Some("circle(50%) padding-box"),
        ),
        (
            BorderShape,
            "xywh(0 0 10px 10px)",
            Some("inset(0px calc(100% - 10px) calc(100% - 10px) 0px)"),
        ),
        (BorderShape, "border-box", None),
        (BorderShape, "url(a)", None),
        (BorderShape, "circle(50%) circle(50%) circle(50%)", None),
        (ObjectViewBox, "none", Some("none")),
        (ObjectViewBox, "inset(10px)", Some("inset(10px)")),
        (ObjectViewBox, "circle(50%)", None),
        (ObjectViewBox, "inset(10px) inset(20px)", None),
    ];
    for &(id, input, expected) in cases {
        assert_eq!(
            write_text(row_syntax(id), input).as_deref(),
            expected,
            "{id:?}: {input}"
        );
    }
}

#[test]
fn webkit_legacy_properties_match_chrome() {
    use crate::properties::PropertyId::*;
    let cases = [
        (WebkitBoxAlign, "center", Some("center")),
        (WebkitBoxAlign, "auto", None),
        (WebkitBoxDirection, "reverse", Some("reverse")),
        (WebkitBoxFlex, "2.5", Some("2.5")),
        (WebkitBoxFlex, "50%", None),
        (WebkitBoxOrdinalGroup, "2", Some("2")),
        (WebkitBoxOrdinalGroup, "0", None),
        (WebkitBoxPack, "justify", Some("justify")),
        (WebkitBoxReflect, "below", Some("below 0px none")),
        (
            WebkitBoxReflect,
            "below 10px url(x.png)",
            Some("below 10px url(\"x.png\") 0 fill / auto / 0 stretch"),
        ),
        (
            WebkitBoxReflect,
            "below 10px url(x.png) 5 fill / 2",
            Some("below 10px url(\"x.png\") 5 fill / 2 / 0 stretch"),
        ),
        (WebkitBoxReflect, "below 10px 0", Some("below 10px none")),
        (WebkitBoxReflect, "bogus", None),
        (WebkitBorderHorizontalSpacing, "2px", Some("2px")),
        (WebkitBorderHorizontalSpacing, "-1px", None),
        (WebkitFontSmoothing, "antialiased", Some("antialiased")),
        (WebkitLocale, "auto", Some("auto")),
        (WebkitLocale, "\"en\"", Some("\"en\"")),
        (WebkitLocale, "'en'", Some("\"en\"")),
        (WebkitLocale, "\"\"", Some("\"\"")),
        (WebkitLocale, "en", None),
        (WebkitMaskBoxImageSlice, "10 fill", Some("10 fill")),
        (WebkitMaskBoxImageSlice, "10.5", Some("11")),
        (WebkitMaskBoxImageSlice, "calc(1 + 1)", Some("2")),
        (WebkitMaskBoxImageWidth, "auto", Some("auto")),
        (WebkitMaskBoxImageOutset, "10%", None),
        (
            WebkitMaskBoxImageRepeat,
            "repeat round",
            Some("repeat round"),
        ),
        (WebkitRtlOrdering, "visual", Some("visual")),
        (WebkitRubyPosition, "before", Some("before")),
        (WebkitRubyPosition, "after", Some("after")),
        (WebkitRubyPosition, "over", None),
        (WebkitTapHighlightColor, "red", Some("rgb(255, 0, 0)")),
        (WebkitTextCombine, "horizontal", Some("horizontal")),
        (WebkitTextCombine, "all", None),
        (
            WebkitTextOrientation,
            "vertical-right",
            Some("vertical-right"),
        ),
        (WebkitTextOrientation, "upright", Some("upright")),
        (WebkitTextOrientation, "sideways", Some("sideways")),
        (WebkitTextOrientation, "sideways-right", Some("sideways")),
        (WebkitTextOrientation, "mixed", None),
        (
            WebkitTextDecorationsInEffect,
            "underline overline",
            Some("none"),
        ),
        (
            WebkitTextDecorationsInEffect,
            "spelling-error underline",
            None,
        ),
        (WebkitTextStrokeWidth, "thin", Some("0.333333px")),
        (WebkitTextStrokeWidth, "2px", Some("2px")),
        (WebkitTextStrokeWidth, "-1px", None),
        (WebkitTextStrokeColor, "red", Some("rgb(255, 0, 0)")),
        (WebkitUserDrag, "element", Some("element")),
        (WebkitUserModify, "read-write", Some("read-write")),
        (AppRegion, "drag", Some("drag")),
        (PrintColorAdjust, "exact", Some("exact")),
        (TextSizeAdjust, "none", Some("100%")),
        (TextSizeAdjust, "50%", Some("50%")),
        (TextSizeAdjust, "-10%", None),
    ];
    for (id, input, expected) in cases {
        assert_eq!(
            write_text(row_syntax(id), input).as_deref(),
            expected,
            "{id:?}: {input}"
        );
    }
    use crate::properties::{expand_shorthand, ShorthandId::*};
    let stroke = expand_shorthand(WebkitTextStroke, "red 1px", &StyleLimits::default()).unwrap();
    assert_eq!(
        stroke
            .iter()
            .map(|d| (d.property, d.value.as_str()))
            .collect::<Vec<_>>(),
        [
            (WebkitTextStrokeWidth, "1px"),
            (WebkitTextStrokeColor, "red"),
        ]
    );
    let legacy = expand_shorthand(
        WebkitBorderImage,
        "url(a.png) 30 30 stretch",
        &StyleLimits::default(),
    )
    .unwrap();
    assert_eq!(
        legacy
            .iter()
            .map(|d| (d.property, d.value.as_str()))
            .collect::<Vec<_>>(),
        [
            (BorderImageSource, "url(a.png)"),
            (BorderImageSlice, "30 fill"),
            (BorderImageWidth, "1"),
            (BorderImageOutset, "0"),
            (BorderImageRepeat, "stretch"),
        ]
    );
    assert!(expand_shorthand(WebkitBorderImage, "url(a.png) /", &StyleLimits::default()).is_none());
    for id in [WebkitBorderImage, BorderImage] {
        let expands = |value| expand_shorthand(id, value, &StyleLimits::default()).is_some();
        assert!(!expands("1% fill 2%"));
        assert!(expands("fill 1% 2%"));
        assert!(expands("1% 2% fill"));
    }
    let image = expand_shorthand(
        WebkitMaskBoxImage,
        "url(x.png) 10 / 20 / 5 round",
        &StyleLimits::default(),
    )
    .unwrap();
    assert_eq!(
        image
            .iter()
            .find(|d| d.property == WebkitMaskBoxImageSlice)
            .map(|d| d.value.as_str()),
        Some("10 fill")
    );
    assert_eq!(
        image
            .iter()
            .find(|d| d.property == WebkitMaskBoxImageWidth)
            .map(|d| d.value.as_str()),
        Some("20")
    );
    assert!(
        expand_shorthand(WebkitColumnBreakAfter, "always", &StyleLimits::default())
            .unwrap()
            .iter()
            .any(|d| d.property == BreakAfter && d.value == "column")
    );
    assert!(expand_shorthand(WebkitColumnBreakAfter, "left", &StyleLimits::default()).is_none());
    assert!(expand_shorthand(WebkitTransformOriginX, "top", &StyleLimits::default()).is_none());
    assert!(expand_shorthand(WebkitTransformOriginX, "10px", &StyleLimits::default()).is_some());
}

#[test]
fn logical_contain_intrinsic_sizes_use_physical_rows() {
    use crate::computed::{Direction, WritingMode};
    use crate::properties::PropertyId::*;
    use crate::properties::{lookup_property, resolve_logical_property};
    assert!(lookup_property("contain-intrinsic-inline-size").is_some());
    assert!(lookup_property("contain-intrinsic-block-size").is_some());
    let check = |mode, inline, block| {
        let ids = (
            resolve_logical_property(ContainIntrinsicInlineSize, mode, Direction::Ltr),
            resolve_logical_property(ContainIntrinsicBlockSize, mode, Direction::Ltr),
        );
        assert_eq!(ids, (inline, block));
        for (input, expected) in [
            ("1px", Some("1px")),
            ("2em", Some("32px")),
            ("auto 1px", Some("auto 1px")),
            ("auto none", Some("auto none")),
            ("auto", None),
        ] {
            assert_eq!(write_text(row_syntax(inline), input).as_deref(), expected);
            assert_eq!(write_text(row_syntax(block), input).as_deref(), expected);
        }
    };
    check(
        WritingMode::HorizontalTb,
        ContainIntrinsicWidth,
        ContainIntrinsicHeight,
    );
    check(
        WritingMode::VerticalRl,
        ContainIntrinsicHeight,
        ContainIntrinsicWidth,
    );
}

#[test]
fn initial_letter_matches_chrome() {
    use super::check_cases;
    use super::text::ROWS;
    let cases: &[(&str, &str, Option<&str>)] = &[
        ("initial-letter", "normal", Some("normal")),
        ("initial-letter", "2", Some("2")),
        ("initial-letter", "2 3", Some("2 3")),
        ("initial-letter", "drop 2", Some("2 drop")),
        ("initial-letter", "2 raise", Some("2 raise")),
        ("initial-letter", "calc(2) 3", Some("2 3")),
        ("initial-letter", "2 calc(3.5)", Some("2 4")),
        ("initial-letter", "calc(0.5)", Some("0.5")),
        ("initial-letter", "calc(0)", Some("normal")),
        ("initial-letter", "calc(0) 2", Some("normal")),
        ("initial-letter", "calc(-1) drop", Some("normal")),
        ("initial-letter", "0.5", None),
        ("initial-letter", "2 1.0", None),
        ("initial-letter", "2 0", None),
        ("initial-letter", "2 drop raise", None),
        ("initial-letter", "drop", None),
    ];
    check_cases(ROWS, cases);
}

#[test]
fn timelines_match_chrome() {
    // Expected texts from Chrome computed values for the timeline family.
    use super::check_cases;
    use super::timelines::ROWS;
    let cases: &[(&str, &str, Option<&str>)] = &[
        ("animation-timeline", "auto", Some("auto")),
        ("animation-timeline", "--a, none", Some("--a, none")),
        (
            "animation-timeline",
            "scroll(nearest block)",
            Some("scroll()"),
        ),
        (
            "animation-timeline",
            "view(10px inline)",
            Some("view(inline 10px)"),
        ),
        ("animation-timeline", "1px", None),
        ("scroll-timeline-name", "none", Some("none")),
        ("scroll-timeline-name", "--a, none", Some("--a, none")),
        ("scroll-timeline-name", "a", None),
        ("scroll-timeline-axis", "x, y", Some("x, y")),
        ("scroll-timeline-axis", "block inline", None),
        ("view-timeline-inset", "auto auto", Some("auto")),
        ("view-timeline-inset", "10px 20px", Some("10px 20px")),
        (
            "view-timeline-inset",
            "calc(10px + 5%)",
            Some("calc(5% + 10px)"),
        ),
        ("timeline-scope", "--a, --b", Some("--a, --b")),
        ("timeline-scope", "all", None),
        ("trigger-scope", "ALL", Some("all")),
        ("trigger-scope", "none, --a", None),
        (
            "animation-trigger",
            "--a play reset",
            Some("--a play reset"),
        ),
        ("animation-trigger", "--a play reset pause", None),
        (
            "timeline-trigger-source",
            "scroll(nearest block)",
            Some("scroll()"),
        ),
        (
            "timeline-trigger-source",
            "view(10px inline)",
            Some("view(inline 10px)"),
        ),
        ("timeline-trigger-source", "view(none)", None),
        (
            "timeline-trigger-activation-range-start",
            "entry 0%",
            Some("entry"),
        ),
        ("timeline-trigger-activation-range-start", "auto", None),
        ("timeline-trigger-active-range-start", "auto", Some("auto")),
        (
            "timeline-trigger-active-range-start",
            "scroll",
            Some("scroll"),
        ),
        ("timeline-trigger-active-range-start", "scroll scroll", None),
        (
            "timeline-trigger-activation-range-start",
            "scroll 10%",
            Some("scroll 10%"),
        ),
        (
            "timeline-trigger-active-range-end",
            "normal",
            Some("normal"),
        ),
        (
            "timeline-trigger-active-range-end",
            "scroll 100%",
            Some("scroll"),
        ),
        ("view-transition-group", "A", Some("A")),
        ("view-transition-group", "default", None),
        ("view-transition-scope", "ALL", Some("all")),
        ("view-transition-scope", "auto", None),
        ("interest-delay-start", "100ms", Some("0.1s")),
        ("interest-delay-start", "-100ms", None),
        ("interest-delay-end", "calc(1s + 100ms)", Some("1.1s")),
    ];
    check_cases(ROWS, cases);
}
