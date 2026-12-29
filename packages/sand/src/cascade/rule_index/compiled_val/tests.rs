use super::*;

fn compile_value(prop: PropertyId, raw: &str) -> CompiledValue {
    super::compile_value(prop, raw, &crate::limits::StyleLimits::default())
}

#[test]
fn compiled_value_stays_compact() {
    assert!(std::mem::size_of::<CompiledValue>() <= 16);
}

#[test]
fn compiles_static_values_and_falls_back_to_raw() {
    use PropertyId as P;
    let red = CompiledValue::Color(Rgba8::rgba(255, 0, 0, 255));
    assert_eq!(compile_value(P::Color, " #ff0000 "), red);
    assert_eq!(
        compile_value(P::Color, "currentColor"),
        CompiledValue::CurrentColor
    );
    assert_eq!(compile_value(P::Color, "var(--c)"), CompiledValue::Raw);
    assert_eq!(compile_value(P::Width, "10px"), CompiledValue::Px(10.0));
    assert_eq!(compile_value(P::Width, "50%"), CompiledValue::Pct(50.0));
    assert_eq!(
        compile_value(P::Width, "calc(100% - 1px)"),
        CompiledValue::RawNoVar
    );
    assert_eq!(
        compile_value(P::Width, "min(10px, 50%)"),
        CompiledValue::RawNoVar
    );
    assert_eq!(
        compile_value(P::Width, "calc-size(auto, size)"),
        CompiledValue::RawNoVar
    );
    assert_eq!(
        compile_value(P::BorderTopWidth, "thick"),
        CompiledValue::Px(5.0)
    );
    assert_eq!(
        compile_value(P::Display, "flex"),
        CompiledValue::Display(DisplayMode::Flex)
    );
    let inherit = CompiledValue::Wide(CssWideKeyword::Inherit);
    assert_eq!(compile_value(P::Display, "inherit"), inherit);
    assert_eq!(
        compile_value(P::FontWeight, "bold"),
        CompiledValue::Int(700)
    );
    assert_eq!(
        compile_value(P::FontWeight, "normal"),
        CompiledValue::Int(400)
    );
    assert_eq!(
        compile_value(P::FontWeight, "550"),
        CompiledValue::Num(550.0)
    );
    assert_eq!(
        compile_value(P::FontWeight, "bolder"),
        CompiledValue::RawNoVar
    );
    assert_eq!(compile_value(P::BoxShadow, "none"), CompiledValue::None);
    assert_eq!(
        compile_value(P::TextDecorationLine, "none"),
        CompiledValue::None
    );
    assert_eq!(compile_value(P::Content, "normal"), CompiledValue::Normal);
    assert_eq!(
        compile_value(P::Content, "\"\""),
        CompiledValue::EmptyContent
    );
    assert_eq!(compile_value(P::ZIndex, "-3"), CompiledValue::Int(-3));
    assert_eq!(
        compile_value(P::ZIndex, "9999999999"),
        CompiledValue::Int(i32::MAX)
    );
    assert_eq!(
        compile_value(P::Order, "-9999999999"),
        CompiledValue::Int(i32::MIN)
    );
    assert_eq!(compile_value(P::ZIndex, "1.5"), CompiledValue::RawNoVar);
    assert_eq!(
        compile_value(P::Transform, "rotate(1deg)"),
        CompiledValue::RawNoVar
    );
    assert_eq!(
        compile_value(P::FontFamily, "sans-serif"),
        CompiledValue::FontFamily(GenericFamily::SansSerif)
    );
    assert_eq!(
        compile_value(P::FontFamily, "Arial, sans-serif"),
        CompiledValue::RawNoVar
    );
    assert_eq!(compile_value(P::Width, "none"), CompiledValue::RawNoVar);
    assert_eq!(compile_value(P::MaxWidth, "none"), CompiledValue::Auto);
    assert_eq!(compile_value(P::MaxWidth, "auto"), CompiledValue::RawNoVar);
    assert_eq!(compile_value(P::MinWidth, "auto"), CompiledValue::Auto);
    assert_eq!(
        compile_value(P::ColumnWidth, "none"),
        CompiledValue::RawNoVar
    );
    assert_eq!(
        compile_value(P::PaddingTop, "-5px"),
        CompiledValue::RawNoVar
    );
    assert_eq!(compile_value(P::FontSize, "-50%"), CompiledValue::RawNoVar);
    assert_eq!(
        compile_value(P::OutlineOffset, "-2px"),
        CompiledValue::Px(-2.0)
    );
}

#[test]
fn math_values_compile_when_context_free() {
    use PropertyId as P;
    // WPT css-flexbox/parsing/flex-grow-invalid.html rejects "1.".
    assert_eq!(compile_value(P::FlexGrow, "1."), CompiledValue::RawNoVar);
    // WPT css-multicol/parsing/column-count-computed.html expects 235.
    assert_eq!(
        compile_value(P::ColumnCount, "calc(1 + 234)"),
        CompiledValue::Int(235)
    );
    assert_eq!(
        compile_value(P::Orphans, "calc(1 + 234)"),
        CompiledValue::Int(235)
    );
    // WPT css-text/parsing/tab-size-valid.html accepts lengths.
    assert_eq!(compile_value(P::TabSize, "10px"), CompiledValue::Px(10.0));
    assert_eq!(compile_value(P::TabSize, "-1px"), CompiledValue::RawNoVar);
    assert_eq!(
        compile_value(P::FlexGrow, "calc(-1)"),
        CompiledValue::Num(0.0)
    );
    assert_eq!(
        compile_value(P::FlexGrow, "1e40"),
        CompiledValue::Num(f32::MAX)
    );
    assert_eq!(
        compile_value(P::LineHeight, "1e40"),
        CompiledValue::Num(f32::MAX)
    );
}

#[test]
fn compiles_uppercase_values_like_lowercase() {
    use PropertyId as P;
    assert_eq!(
        compile_value(P::Color, "#FF0000"),
        CompiledValue::Color(Rgba8::rgba(255, 0, 0, 255))
    );
    assert_eq!(
        compile_value(P::Color, "LIGHT-DARK(red, blue)"),
        CompiledValue::RawNoVar
    );
    assert_eq!(compile_value(P::Width, "10PX"), CompiledValue::Px(10.0));
    assert_eq!(
        compile_value(P::Display, "INHERIT"),
        CompiledValue::Wide(CssWideKeyword::Inherit)
    );
    assert_eq!(
        compile_value(P::BorderTopWidth, "THICK"),
        CompiledValue::Px(5.0)
    );
    assert_eq!(
        compile_value(P::LineHeight, "NORMAL"),
        CompiledValue::Normal
    );
    assert_eq!(compile_value(P::Content, "NONE"), CompiledValue::RawNoVar);
}

#[test]
fn escaped_values_are_not_precompiled() {
    use PropertyId as P;
    let cases = [
        (P::Color, "light-dark(red, blue)", CompiledValue::RawNoVar),
        (P::Color, "light\\-dark(red, blue)", CompiledValue::RawNoVar),
        (
            P::Color,
            "rgb(calc(sign(1em - 20px) * 255) 0 0)",
            CompiledValue::RawNoVar,
        ),
        (
            P::Color,
            "rgb(calc(sign(1e\\6d - 20px) * 255) 0 0)",
            CompiledValue::RawNoVar,
        ),
    ];
    for (prop, text, expected) in cases {
        assert_eq!(compile_value(prop, text), expected, "{text}");
    }
}

#[test]
fn contains_ci_handles_empty_and_ordinary_needles() {
    assert!(contains_ci("anything", ""));
    assert!(contains_ci("xLight-Dark(y", "light-dark("));
    assert!(!contains_ci("abc", "abcd"));
    assert!(!contains_ci("abc", "z"));
}
