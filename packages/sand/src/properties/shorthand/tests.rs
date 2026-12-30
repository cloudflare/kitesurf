use super::*;

fn expanded(shorthand: ShorthandId, value: &str) -> Vec<(PropertyId, String)> {
    expand_shorthand(shorthand, value, &StyleLimits::default())
        .unwrap_or_default()
        .into_iter()
        .map(|d| (d.property, d.value))
        .collect()
}

fn values(shorthand: ShorthandId, value: &str) -> Vec<String> {
    expanded(shorthand, value)
        .into_iter()
        .map(|(_, v)| v)
        .collect()
}

fn props(shorthand: ShorthandId, value: &str) -> Vec<PropertyId> {
    expanded(shorthand, value)
        .into_iter()
        .map(|(p, _)| p)
        .collect()
}

#[test]
fn text_wrap_and_white_space_shorthands() {
    assert_eq!(
        props(WhiteSpace, "pre-wrap"),
        [WhiteSpaceCollapse, TextWrapMode]
    );
    assert_eq!(values(WhiteSpace, "pre-wrap"), ["preserve", "wrap"]);
    assert_eq!(values(WhiteSpace, "nowrap"), ["collapse", "nowrap"]);
    assert_eq!(values(WhiteSpace, "inherit"), ["inherit", "inherit"]);
    assert_eq!(props(TextWrap, "nowrap"), [TextWrapMode, TextWrapStyle]);
    assert_eq!(values(TextWrap, "nowrap"), ["nowrap", "initial"]);
    assert_eq!(values(TextWrap, "balance"), ["initial", "balance"]);
    assert!(expanded(WhiteSpace, "pre nowrap").is_empty());
    assert!(expanded(TextWrap, "nowrap balance extra").is_empty());
}

#[test]
fn offset_shorthand() {
    assert_eq!(
        props(Offset, "none"),
        [
            OffsetPosition,
            OffsetPath,
            OffsetDistance,
            OffsetRotate,
            OffsetAnchor
        ]
    );
    assert_eq!(
        values(Offset, "none"),
        ["normal", "none", "0px", "auto", "auto"]
    );
    assert_eq!(
        values(Offset, "10px"),
        ["10px", "none", "0px", "auto", "auto"]
    );
    assert_eq!(
        values(Offset, "auto"),
        ["auto", "none", "0px", "auto", "auto"]
    );
    assert_eq!(
        values(Offset, "path(\"M0 0\") 10px 45deg"),
        ["normal", "path(\"M0 0\")", "10px", "45deg", "auto"]
    );
    assert_eq!(
        values(Offset, "path(\"M0 0\") / 10px"),
        ["normal", "path(\"M0 0\")", "0px", "auto", "10px"]
    );
    assert_eq!(
        values(Offset, "10px/auto"),
        ["10px", "none", "0px", "auto", "auto"]
    );
    assert_eq!(
        values(Offset, "center / 10px 20%"),
        ["center", "none", "0px", "auto", "10px 20%"]
    );
    assert!(expanded(Offset, "auto 45deg").is_empty());
    assert!(expanded(Offset, "/ auto").is_empty());
    assert!(expanded(Offset, "bogus").is_empty());
}

#[test]
fn unspaced_slashes_split_like_chrome() {
    for (shorthand, spaced) in [
        (Offset, "path(\"M0 0\") / auto"),
        (BorderRadius, "1px / 2px"),
        (BorderImage, "url(a) 1 / 2px"),
        (GridArea, "a / b"),
        (GridRow, "span 2 / 3"),
        (Background, "center / cover"),
        (Background, "calc(1px) 0 / auto"),
        (Mask, "center / cover"),
    ] {
        let unspaced = spaced.replace(" / ", "/");
        assert_eq!(
            values(shorthand, &unspaced),
            values(shorthand, spaced),
            "{unspaced}"
        );
    }
    assert_eq!(
        values(BorderRadius, "calc(1px)/calc(2px)"),
        ["calc(1px) calc(2px)"; 4]
    );
    assert_eq!(values(GridRow, "span 2/3"), ["span 2", "3"]);
    assert_eq!(
        values(Offset, "path(\"M0 0\")/auto"),
        ["normal", "path(\"M0 0\")", "0px", "auto", "auto"]
    );
    assert!(expanded(Font, "16px/calc(2)").is_empty());
}

#[test]
fn box_shorthands() {
    assert_eq!(values(Margin, "1px"), ["1px"; 4]);
    assert_eq!(values(Padding, "1px 2px"), ["1px", "2px", "1px", "2px"]);
    assert_eq!(props(Inset, "1px 2px 3px"), [Top, Right, Bottom, Left]);
    assert_eq!(values(Inset, "1px 2px 3px"), ["1px", "2px", "3px", "2px"]);
    assert_eq!(
        values(Margin, "1px 2px 3px 4px"),
        ["1px", "2px", "3px", "4px"]
    );
    assert!(expanded(Margin, "1px 2px 3px 4px 5px").is_empty());
}

#[test]
fn border_radius_and_borders() {
    let radius = ["10px 5px", "20px 5px", "10px 5px", "20px 5px"];
    assert_eq!(values(BorderRadius, "10px 20px / 5px"), radius);
    let border = expanded(Border, "1px solid red");
    assert_eq!(border.len(), 17);
    assert_eq!(border.first().map(|(p, _)| *p), Some(BorderTopWidth));
    assert_eq!(
        values(BorderLeft, "2px dashed"),
        ["2px", "dashed", "initial"]
    );
    assert_eq!(values(Outline, "red 2px"), ["2px", "initial", "red"]);
}

#[test]
fn border_math_width_functions() {
    assert_eq!(
        values(BorderTop, "max(1px, .0625rem) solid"),
        ["max(1px, .0625rem)", "solid", "initial"]
    );
    assert_eq!(
        values(BorderLeft, "calc(8px / 2) dashed red"),
        ["calc(8px / 2)", "dashed", "red"]
    );
    assert_eq!(
        values(Outline, "calc(8px / 2) solid"),
        ["calc(8px / 2)", "solid", "initial"]
    );
    let border = values(Border, "calc(8px / 2) solid");
    assert_eq!(border.len(), 17);
    assert_eq!(border.first().map(String::as_str), Some("calc(8px / 2)"));
    assert_eq!(border.get(1).map(String::as_str), Some("solid"));
    assert!(expanded(Border, "bogus(1px) solid").is_empty());
    assert!(expanded(Outline, "calc(8px / 2) bogus").is_empty());
}

#[test]
fn flex_font_and_misc() {
    assert_eq!(values(Flex, "none"), ["0", "0", "auto"]);
    assert_eq!(values(Flex, "1"), ["1", "1", "0%"]);
    assert_eq!(values(FlexFlow, "wrap column"), ["column", "wrap"]);
    let font_props = [
        FontStyle,
        FontVariantCaps,
        FontVariantLigatures,
        FontVariantNumeric,
        FontVariantEastAsian,
        FontVariantAlternates,
        FontSizeAdjust,
        FontLanguageOverride,
        FontKerning,
        FontOpticalSizing,
        FontFeatureSettings,
        FontVariationSettings,
        FontVariantPosition,
        FontVariantEmoji,
        FontWeight,
        FontWidth,
        FontSize,
        LineHeight,
        FontFamily,
    ];
    assert_eq!(props(Font, "italic bold 12px/1.5 Arial"), font_props);
    let font_values = [
        "italic", "normal", "normal", "normal", "normal", "normal", "none", "normal", "auto",
        "auto", "normal", "normal", "normal", "normal", "bold", "normal", "12px", "1.5", "Arial",
    ];
    assert_eq!(values(Font, "italic bold 12px/1.5 Arial"), font_values);
    assert_eq!(values(Gap, "10px 20px"), ["10px", "20px"]);
    assert_eq!(values(GridGap, "5px"), ["5px", "5px"]);
    assert_eq!(values(Overflow, "hidden auto"), ["hidden", "auto"]);
    assert!(expanded(Overflow, "bogus").is_empty());
    assert_eq!(values(PlaceItems, "center"), ["center", "center"]);
    assert_eq!(values(PlaceSelf, "start end"), ["start", "end"]);
}

#[test]
fn background_rejects_garbage_and_accepts_vw_calc_before_slash() {
    assert!(expanded(Background, "bogus-invalid").is_empty());
    assert!(expanded(Background, "red bogus-invalid").is_empty());
    assert_eq!(
        values(Background, "url(a.png) 10vw / cover"),
        [
            "url(a.png)",
            "10vw",
            "center",
            "cover",
            "initial",
            "initial",
            "initial",
            "initial",
            "initial"
        ]
    );
    assert!(expanded(Background, "black 0 url(https://example.invalid/) / cover").is_empty());
    assert!(!expanded(Background, "black 0 / cover url(a)").is_empty());
    assert!(!expanded(Background, "black url(a) 0 / cover").is_empty());
    assert_eq!(
        values(Background, "url(a.png) calc(50% - 10px) / cover"),
        [
            "url(a.png)",
            "calc(50% - 10px)",
            "center",
            "cover",
            "initial",
            "initial",
            "initial",
            "initial",
            "initial"
        ]
    );
}

#[test]
fn background_accepts_border_area_clip() {
    assert_eq!(
        values(Background, "url(a.png) border-area"),
        [
            "url(a.png)",
            "initial",
            "initial",
            "initial",
            "initial",
            "initial",
            "initial",
            "border-area",
            "initial",
        ]
    );
    assert_eq!(
        values(Background, "border-area border-box"),
        [
            "initial",
            "initial",
            "initial",
            "initial",
            "initial",
            "initial",
            "border-box",
            "border-area",
            "initial",
        ]
    );
    assert!(expanded(Background, "border-area text").is_empty());
}

#[test]
fn grid_line_shorthand_preserves_element_relative_calc() {
    assert_eq!(
        values(GridColumn, "calc(1 + sign(1em - 20px))"),
        ["calc(1 + sign(1em - 20px))", "auto"]
    );
}

#[test]
fn only_the_prefixed_mask_position_accepts_three_values() {
    let id = lookup_shorthand("-webkit-mask-position").unwrap();
    assert_eq!(values(id, "right 10px top"), ["right 10px", "top"]);
    assert!(expanded(MaskPosition, "right 10px top").is_empty());
    let four = values(MaskPosition, "right 10px top 2px");
    assert_eq!(four, ["right 10px", "top 2px"]);
}

#[test]
fn background_decoration_list_and_wide() {
    let bg = values(Background, "url(x.png) no-repeat #fff");
    assert_eq!(
        bg,
        [
            "url(x.png)",
            "initial",
            "initial",
            "initial",
            "no-repeat",
            "initial",
            "initial",
            "initial",
            "#fff"
        ]
    );
    assert_eq!(props(Background, "red"), BACKGROUND_PROPS);
    let cases: &[(&str, [&str; 9])] = &[
        (
            "red",
            [
                "initial", "initial", "initial", "initial", "initial", "initial", "initial",
                "initial", "red",
            ],
        ),
        (
            "none",
            [
                "none", "initial", "initial", "initial", "initial", "initial", "initial",
                "initial", "initial",
            ],
        ),
        (
            "url(a.png) no-repeat center / cover",
            [
                "url(a.png)",
                "center",
                "center",
                "cover",
                "no-repeat",
                "initial",
                "initial",
                "initial",
                "initial",
            ],
        ),
        (
            "url(a.png) fixed content-box",
            [
                "url(a.png)",
                "initial",
                "initial",
                "initial",
                "initial",
                "fixed",
                "content-box",
                "content-box",
                "initial",
            ],
        ),
        (
            "url(a.png) border-box padding-box",
            [
                "url(a.png)",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial",
                "border-box",
                "padding-box",
                "initial",
            ],
        ),
        (
            "url(a.png) text",
            [
                "url(a.png)",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial",
                "initial",
                "text",
                "initial",
            ],
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(values(Background, input), expected, "{input}");
    }
    assert!(expanded(Background, "red, url(a.png)").is_empty());
    assert!(expanded(Background, "url(a.png) border-box padding-box content-box").is_empty());
    let decoration = ["underline", "2px", "solid", "red"];
    assert_eq!(
        values(TextDecoration, "underline solid red 2px"),
        decoration
    );
    assert_eq!(
        values(ListStyle, "square inside"),
        ["inside", "initial", "square"]
    );
    assert_eq!(values(Margin, "inherit"), ["inherit"; 4]);
    assert_eq!(expanded(Border, "unset").len(), 17);
    assert!(expanded(Margin, "").is_empty());
}

#[test]
fn grid_line_and_area_shorthands() {
    assert_eq!(values(GridColumn, "1 / 3"), ["1", "3"]);
    assert_eq!(values(GridColumn, "3"), ["3", "auto"]);
    assert_eq!(values(GridColumn, "header"), ["header", "header"]);
    assert_eq!(values(GridRow, "span 2 / -1"), ["span 2", "-1"]);
    assert_eq!(props(GridColumn, "1 / 2"), [GridColumnStart, GridColumnEnd]);
    assert!(expanded(GridColumn, "1 / 2 / 3").is_empty());
    let ids = [GridRowStart, GridColumnStart, GridRowEnd, GridColumnEnd];
    assert_eq!(props(GridArea, "a / b / c / d"), ids);
    assert_eq!(values(GridArea, "a / b"), ["a", "b", "a", "b"]);
    assert!(expanded(GridArea, "a / b / c / d / e").is_empty());
}

#[test]
fn escaped_grid_lines_corner_shapes_and_wide_tokens() {
    assert_eq!(
        values(GridColumn, "\\31st / \\31 st"),
        ["\\31 st", "\\31 st"]
    );
    assert!(expanded(GridColumn, "1st").is_empty());
    assert_eq!(
        props(CornerLeftShape, "round scoop"),
        [CornerTopLeftShape, CornerBottomLeftShape]
    );
    assert_eq!(
        props(CornerBottomShape, "round scoop"),
        [CornerBottomLeftShape, CornerBottomRightShape]
    );
    assert_eq!(values(CornerLeftShape, "round scoop"), ["round", "scoop"]);
    assert!(expanded(CornerLeftShape, "round scoop bevel").is_empty());
    assert!(expanded(Transition, "initial 1s").is_empty());
    assert!(expanded(Animation, "initial 1s").is_empty());
    assert_eq!(values(Transition, "initial"), ["initial"; 5]);
    assert_eq!(values(Animation, "initial"), ["initial"; 11]);
}

#[test]
fn grid_template_shorthand_expands() {
    let decls = expand_grid_template("\"a b\"min-content/1fr 2fr", &StyleLimits::default())
        .unwrap_or_default()
        .into_iter()
        .map(|d| (d.property, d.value))
        .collect::<Vec<_>>();
    assert_eq!(
        decls,
        [
            (GridTemplateRows, "min-content".to_owned()),
            (GridTemplateColumns, "1fr 2fr".to_owned()),
            (GridTemplateAreas, "\"a b\"".to_owned()),
        ]
    );
}

#[test]
fn grid_template_adjacent_quoted_rows() {
    let decls = |raw: &str| {
        expand_grid_template(raw, &StyleLimits::default())
            .unwrap_or_default()
            .into_iter()
            .map(|d| (d.property, d.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        decls("\"a b\"\"c c\"/auto 1fr"),
        [
            (GridTemplateRows, "auto auto".to_owned()),
            (GridTemplateColumns, "auto 1fr".to_owned()),
            (GridTemplateAreas, "\"a b\" \"c c\"".to_owned()),
        ]
    );
    assert_eq!(
        decls("\"a\"40px\"b\"auto"),
        [
            (GridTemplateRows, "40px auto".to_owned()),
            (GridTemplateColumns, "none".to_owned()),
            (GridTemplateAreas, "\"a\" \"b\"".to_owned()),
        ]
    );
    assert!(expand_grid_template("\"a b\"\"c c", &StyleLimits::default()).is_none());
    assert!(expand_grid_template("\"a\" 40px 20px", &StyleLimits::default()).is_none());
}

#[test]
fn grid_and_all_shorthands() {
    let grid_props = [
        GridTemplateRows,
        GridTemplateColumns,
        GridTemplateAreas,
        GridAutoFlow,
        GridAutoColumns,
        GridAutoRows,
    ];
    assert_eq!(props(Grid, "10px 10px / minmax(auto, 0px)"), grid_props);
    assert_eq!(
        values(Grid, "10px 10px / minmax(auto, 0px)"),
        [
            "10px 10px",
            "minmax(auto, 0px)",
            "none",
            "row",
            "initial",
            "initial"
        ]
    );
    assert_eq!(
        values(Grid, "auto-flow dense 20px / 1fr 1fr"),
        ["none", "1fr 1fr", "none", "row dense", "initial", "20px"]
    );
    assert_eq!(
        values(Grid, "1fr / auto-flow dense 20px"),
        ["1fr", "none", "none", "column dense", "20px", "initial"]
    );
    let all_props = props(All, "initial");
    assert!(!all_props.contains(&Direction));
    assert!(!all_props.contains(&BlockSize));
    assert!(all_props.contains(&Color));
    assert!(expanded(All, "red").is_empty());
    assert_eq!(values(All, "inherit")[0], "inherit");
    assert_eq!(values(GridTemplate, "inherit"), ["inherit"; 3]);
    assert_eq!(values(Grid, "inherit"), ["inherit"; 6]);
}

#[test]
fn place_alignment_phrases() {
    assert_eq!(
        values(PlaceContent, "safe center"),
        ["safe center", "safe center"]
    );
    assert_eq!(
        values(PlaceItems, "first baseline end"),
        ["baseline", "end"]
    );
    assert_eq!(
        values(PlaceSelf, "last baseline"),
        ["last baseline", "last baseline"]
    );
    assert!(expanded(PlaceContent, "safe center end end").is_empty());
}

#[test]
fn logical_shorthands() {
    assert_eq!(values(MarginBlock, "1px 2px"), ["1px", "2px"]);
    assert_eq!(values(PaddingInline, "3px"), ["3px", "3px"]);
    assert_eq!(
        props(InsetBlock, "1px 2px"),
        [InsetBlockStart, InsetBlockEnd]
    );
    let width_props = props(BorderBlockWidth, "1px 2px");
    assert_eq!(width_props, [BorderBlockStartWidth, BorderBlockEndWidth]);
    assert_eq!(values(BorderInlineColor, "red blue"), ["red", "blue"]);
    let border = values(BorderBlock, "1px solid red");
    assert_eq!(border, ["1px", "solid", "red", "1px", "solid", "red"]);
    assert_eq!(props(BorderInline, "red").len(), 6);
}

#[test]
fn scroll_margin_and_padding_shorthands() {
    assert_eq!(
        values(ScrollMargin, "1px 2px"),
        ["1px", "2px", "1px", "2px"]
    );
    assert_eq!(values(ScrollMarginBlock, "-1px 2px"), ["-1px", "2px"]);
    assert!(expanded(ScrollMargin, "auto").is_empty());
    assert!(expanded(ScrollMargin, "10%").is_empty());
    assert_eq!(
        values(ScrollPadding, "auto 10%"),
        ["auto", "10%", "auto", "10%"]
    );
    assert_eq!(values(ScrollPaddingInline, "auto"), ["auto", "auto"]);
    assert!(expanded(ScrollPadding, "-1px").is_empty());
    assert!(expanded(ScrollPadding, "auto revert-rule").is_empty());
    assert!(expanded(ScrollPaddingBlock, "1px 2px 3px").is_empty());
}

#[test]
fn shorthand_longhand_table() {
    let flex = shorthand_longhands("FLEX");
    assert_eq!(flex, Some(("flex", &[FlexGrow, FlexShrink, FlexBasis][..])));
    let border = shorthand_longhands(" border ");
    assert_eq!(
        border.map(|(name, ids)| (name, ids.len())),
        Some(("border", 17))
    );
    let template = shorthand_longhands("grid-template");
    assert_eq!(
        template,
        Some((
            "grid-template",
            &[GridTemplateRows, GridTemplateColumns, GridTemplateAreas][..]
        ))
    );
    assert!(shorthand_longhands("margin-top").is_none());
    assert!(shorthand_longhands("bogus").is_none());
    let grid_gap = shorthand_longhands("grid-gap");
    assert_eq!(grid_gap, Some(("grid-gap", &[RowGap, ColumnGap][..])));
}

#[test]
fn shorthand_splits_comments_escapes_and_quoted_backgrounds() {
    assert_eq!(values(Margin, "1px/**/2px"), ["1px", "2px", "1px", "2px"]);
    assert!(expanded(Margin, "1px 2px 3px 4px 5px").is_empty());
    assert_eq!(values(GridColumn, "a\\/b / c"), ["a\\/b", "c"]);
    assert_eq!(values(GridColumn, "a\\20 b / c"), ["a\\ b", "c"]);
    assert!(expanded(GridColumn, "a / b / c").is_empty());
    assert_eq!(
        values(Background, "url(\"a),b(\")"),
        [
            "url(\"a),b(\")",
            "initial",
            "initial",
            "initial",
            "initial",
            "initial",
            "initial",
            "initial",
            "initial"
        ]
    );
    assert!(expanded(Background, "url(\"a),b(\") bogus").is_empty());
}

#[test]
fn simple_ws_fast_path_matches_split_components() {
    let limits = StyleLimits::default();
    let cases = [
        (Margin, "1px 2px"),
        (Border, "1px solid #ccc"),
        (Flex, "1 0 auto"),
        (Background, "#fff"),
        (Padding, "0"),
        (Overflow, "hidden auto"),
        (Gap, "8px"),
    ];
    for (shorthand, raw) in cases {
        let mut buf = [""; 8];
        let count = try_split_simple_ws(raw, &mut buf).expect("simple value");
        let tokens = clip_tokens(raw, &limits).expect("tokens");
        assert_eq!(&buf[..count], tokens.as_slice(), "{raw}");
        let mut fast = Vec::new();
        expand_shorthand_into(shorthand, raw, &limits, &mut fast);
        let Some(spec) = shorthand_spec(shorthand) else {
            panic!("spec {shorthand:?}");
        };
        let mut slow = Vec::new();
        expand_tokens_into(shorthand, spec, &tokens, &limits, &mut slow).expect("slow expand");
        let fast_pairs: Vec<_> = fast
            .iter()
            .map(|d| (d.property, d.value.as_str()))
            .collect();
        let slow_pairs: Vec<_> = slow
            .iter()
            .map(|d| (d.property, d.value.as_str()))
            .collect();
        assert_eq!(fast_pairs, slow_pairs, "{raw}");
    }
}

#[test]
fn minified_values_split_at_token_boundaries() {
    assert_eq!(
        values(Border, "1px solid#000"),
        values(Border, "1px solid #000")
    );
    assert_eq!(
        values(Margin, "calc(10px)calc(20px)"),
        ["calc(10px)", "calc(20px)", "calc(10px)", "calc(20px)"]
    );
    assert_eq!(
        values(
            Transition,
            "opacity .2s ease,color .3s cubic-bezier(.4,0,.2,1)0s"
        ),
        [
            "opacity, color",
            ".2s, .3s",
            "ease, cubic-bezier(.4,0,.2,1)",
            "0s, 0s",
            "normal, normal",
        ]
    );
    assert_eq!(
        values(Background, "#fff url(a.png)no-repeat"),
        [
            "url(a.png)",
            "initial",
            "initial",
            "initial",
            "no-repeat",
            "initial",
            "initial",
            "initial",
            "#fff"
        ]
    );
    assert!(expanded(Border, "1px solidred").is_empty());
    assert!(expanded(Margin, "calc(10px)foo").is_empty());
}

#[test]
fn font_shorthand_rules_from_font_parsing() {
    // Stylo shorthands.rs font: order of style/weight/small-caps/stretch/normal.
    assert_eq!(
        values(
            Font,
            "normal normal italic small-caps larger/calc(120% + 1.2em) monospace"
        ),
        [
            "italic",
            "small-caps",
            "normal",
            "normal",
            "normal",
            "normal",
            "none",
            "normal",
            "auto",
            "auto",
            "normal",
            "normal",
            "normal",
            "normal",
            "normal",
            "normal",
            "larger",
            "calc(120% + 1.2em)",
            "monospace",
        ]
    );
    assert_eq!(
        values(Font, "small-caps medium/normal FB Armada"),
        [
            "normal",
            "small-caps",
            "normal",
            "normal",
            "normal",
            "normal",
            "none",
            "normal",
            "auto",
            "auto",
            "normal",
            "normal",
            "normal",
            "normal",
            "normal",
            "normal",
            "medium",
            "normal",
            "FB Armada",
        ]
    );
    assert!(expanded(
        Font,
        "normal normal normal normal normal 20%/1.2 \"FB Armada\""
    )
    .is_empty());
    assert!(expanded(Font, "100% larger / 2 fantasy").is_empty());
    assert!(expanded(Font, "normal small-caps 12px / 1.2").is_empty());
}

#[test]
fn font_shorthand_expands_all_sub_properties() {
    // WPT css-fonts/parsing/font-computed.html and font-valid.html.
    let full = "italic small-caps ultra-condensed bold \
            calc(30% - 40px)/calc(120% + 1.2em) Non-Generic Example Family Name";
    let got = expanded(Font, full);
    let find = |prop: PropertyId| {
        got.iter()
            .find(|(p, _)| *p == prop)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(got.len(), 19);
    assert_eq!(find(FontStyle), Some("italic"));
    assert_eq!(find(FontVariantCaps), Some("small-caps"));
    assert_eq!(find(FontWeight), Some("bold"));
    assert_eq!(find(FontWidth), Some("ultra-condensed"));
    assert_eq!(find(FontSize), Some("calc(30% - 40px)"));
    assert_eq!(find(LineHeight), Some("calc(120% + 1.2em)"));
    for value in [
        "16px/calc(2) serif",
        "16px/calc(1px + 2px) serif",
        "16px/min(1,2) serif",
        "larger/calc(120% + 1.2em) monospace",
    ] {
        assert!(!expanded(Font, value).is_empty(), "{value}");
    }
    assert_eq!(find(FontFamily), Some("Non-Generic Example Family Name"));
    assert_eq!(find(FontVariantEmoji), Some("normal"));
    let oblique = expanded(Font, "oblique 10deg 12px Arial");
    assert_eq!(
        oblique.first().map(|(_, v)| v.as_str()),
        Some("oblique 10deg")
    );
    let quoted = expanded(Font, "12px \"FB Armada\", serif");
    assert_eq!(
        quoted
            .iter()
            .find(|(p, _)| *p == FontFamily)
            .map(|(_, v)| v.as_str()),
        Some("\"FB Armada\", serif")
    );
    assert_eq!(
        values(Font, "italic 12px Arial"),
        [
            "italic", "normal", "normal", "normal", "normal", "normal", "none", "normal", "auto",
            "auto", "normal", "normal", "normal", "normal", "normal", "normal", "12px", "normal",
            "Arial",
        ]
    );
    assert_eq!(
        values(Font, "icon"),
        [
            "normal", "normal", "normal", "normal", "normal", "normal", "none", "normal", "auto",
            "auto", "normal", "normal", "normal", "normal", "normal", "normal", "16px", "normal",
            "Arial",
        ]
    );
    for keyword in [
        "caption",
        "menu",
        "message-box",
        "small-caption",
        "status-bar",
    ] {
        assert_eq!(values(Font, keyword), values(Font, "icon"), "{keyword}");
    }
    assert!(expanded(Font, "icon bold").is_empty());
    assert_eq!(values(Font, "inherit"), ["inherit"; 19]);
    assert_eq!(values(Font, "revert-layer"), ["revert-layer"; 19]);
    assert!(expanded(Font, "italic italic 12px Arial").is_empty());
    assert!(expanded(Font, "small-caps small-caps 12px Arial").is_empty());
    assert!(expanded(Font, "condensed expanded 12px Arial").is_empty());
    assert!(expanded(Font, "bold 1001 12px Arial").is_empty());
    assert!(expanded(Font, "12px").is_empty());
    assert!(expanded(Font, "12px Arial /").is_empty());
}

#[test]
fn flex_shorthand_rules_from_flexbox_parsing() {
    // WPT css-flexbox/parsing/flex-valid.html and flex-invalid.html.
    assert_eq!(values(Flex, "1 2 3px"), ["1", "2", "3px"]);
    assert_eq!(values(Flex, "auto 0"), ["0", "1", "auto"]);
    assert_eq!(
        values(Flex, "calc(1) calc(2 + 1) calc(3px)"),
        ["calc(1)", "calc(2 + 1)", "calc(3px)"]
    );
    for value in [
        "2 3 4",
        "1 -1",
        "1 3px 2",
        "1 auto 1",
        "1 2 calc(0)",
        "1 2 calc(3 - 3)",
        "none 1",
        "0 0 1",
        "0 0px 0",
    ] {
        assert!(expanded(Flex, value).is_empty(), "{value}");
    }
    // WPT css-flexbox/balance/flex-flow-valid.html.
    assert_eq!(
        values(FlexFlow, "column wrap-reverse balance"),
        ["column", "wrap-reverse balance"]
    );
    assert_eq!(values(FlexFlow, "balance wrap row"), ["row", "balance"]);
}

#[test]
fn grid_rules_from_grid_parsing() {
    // WPT css-grid/parsing/grid-row-invalid.html and grid-area-valid.html.
    for value in [
        "0 / 6",
        "4 4 / 3 span",
        "-3 span / -4",
        "first last / 3 span",
    ] {
        assert!(expanded(GridRow, value).is_empty(), "{value}");
    }
    assert_eq!(values(GridRow, "-zπ"), ["-zπ", "-zπ"]);
    assert_eq!(
        values(GridArea, "span 2"),
        ["span 2", "auto", "auto", "auto"]
    );
    // Stylo shorthands.rs parse_grid_template and WPT grid-template-shorthand-valid.
    let template = |raw: &str| {
        expand_grid_template(raw, &StyleLimits::default())
            .unwrap_or_default()
            .into_iter()
            .map(|d| (d.property, d.value))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        template("\"a\" 10px \"b\" 20px / 30px"),
        [
            (GridTemplateRows, "10px 20px".to_owned()),
            (GridTemplateColumns, "30px".to_owned()),
            (GridTemplateAreas, "\"a\" \"b\"".to_owned()),
        ]
    );
    assert_eq!(
        template("\"a\" [a] \"b\" [a] / 0"),
        [
            (GridTemplateRows, "auto [a] auto [a]".to_owned()),
            (GridTemplateColumns, "0".to_owned()),
            (GridTemplateAreas, "\"a\" \"b\"".to_owned()),
        ]
    );
    for (value, rows) in [
        ("\"a\" 40px[b] \"c\"", "40px [b] auto"),
        (
            "[s] \"a\" 40px [b][ c  d ] \"c\" [e]",
            "[s] 40px [b c d] auto [e]",
        ),
        ("[] \"a\" [] [b] \"c\"", "auto [b] auto"),
    ] {
        let decls = template(value);
        assert_eq!(
            decls.first(),
            Some(&(GridTemplateRows, rows.to_owned())),
            "{value}"
        );
        assert!(
            longhand_accepts(GridTemplateRows, rows, &StyleLimits::default()),
            "{rows}"
        );
    }
    assert!(template("\"a\" [b] [c]").is_empty());
    for value in [
        "auto",
        "10px",
        "10px \"a\"",
        "[] 10px \"a\"",
        "\"a\" none",
        "\"a\" / none",
    ] {
        assert!(
            expand_grid_template(value, &StyleLimits::default()).is_none(),
            "{value}"
        );
    }
    // WPT css-grid/parsing/grid-shorthand-valid.html.
    assert_eq!(
        values(Grid, "none / none"),
        ["none", "none", "none", "row", "initial", "initial"]
    );
    assert_eq!(
        values(Grid, "dense auto-flow 1fr / 100px"),
        ["none", "100px", "none", "row dense", "initial", "1fr"]
    );
    for value in [
        "10px",
        "none / \"a\"",
        "auto / auto-flow foo()",
        "none none",
    ] {
        assert!(expanded(Grid, value).is_empty(), "{value}");
    }
}

#[test]
fn grid_shorthands_keep_many_tracks_and_areas() {
    let count = 1025;
    let auto_rows = format!("auto-flow {} / 1fr", vec!["0"; count].join(" "));
    let rows = values(Grid, &auto_rows);
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[5].split_ascii_whitespace().count(), count);
    let auto_columns = format!("40px / auto-flow {}", vec!["0"; count].join(" "));
    let columns = values(Grid, &auto_columns);
    assert_eq!(columns.len(), 6);
    assert_eq!(columns[4].split_ascii_whitespace().count(), count);
    let areas = vec!["\"a\""; 40_000].join(" ");
    let template = values(GridTemplate, &areas);
    assert_eq!(template.len(), 3);
    assert_eq!(template[2].matches("\"a\"").count(), 40_000);
}

#[test]
fn grid_shorthands_only_emit_accepted_longhands() {
    let limits = StyleLimits::default();
    let cases: &[(ShorthandId, &str)] = &[
        (GridTemplate, "\"a b\"min-content/1fr 2fr"),
        (GridTemplate, "\"a b\"\"c c\"/auto 1fr"),
        (GridTemplate, "\"a\"40px\"b\"auto"),
        (GridTemplate, "\"a\" 10px \"b\" 20px / 30px"),
        (GridTemplate, "\"a\" [a] \"b\" [a] / 0"),
        (GridTemplate, "\"a b\"\"c c"),
        (GridTemplate, "\"a\" 40px 20px"),
        (GridTemplate, "\"a\" none"),
        (GridTemplate, "\"a\" / none"),
        (GridTemplate, "[] 10px \"a\""),
        (Grid, "10px 10px / minmax(auto, 0px)"),
        (Grid, "auto-flow dense 20px / 1fr 1fr"),
        (Grid, "1fr / auto-flow dense 20px"),
        (Grid, "none / none"),
        (Grid, "dense auto-flow 1fr / 100px"),
        (Grid, "none"),
        (Grid, "10px"),
        (Grid, "none / \"a\""),
        (Grid, "auto / auto-flow foo()"),
        (Grid, "none none"),
        (GridColumn, "1 / 3"),
        (GridColumn, "header"),
        (GridRow, "span 2 / -1"),
        (GridArea, "a / b / c / d"),
        (GridArea, "span 2"),
    ];
    for &(shorthand, raw) in cases {
        let mut out = Vec::new();
        expand_shorthand_into(shorthand, raw, &limits, &mut out);
        for decl in &out {
            assert!(
                parse_css_wide(&decl.value).is_some()
                    || longhand_accepts(decl.property, &decl.value, &limits),
                "{shorthand:?} {raw}: {:?} {:?}",
                decl.property,
                decl.value
            );
        }
    }
}

#[test]
fn place_rules_from_align_parsing() {
    // WPT css-align/parsing/place-content-valid.html and computed.html.
    assert_eq!(
        values(PlaceContent, "first baseline"),
        ["baseline", "start"]
    );
    assert_eq!(
        values(PlaceContent, "last baseline"),
        ["last baseline", "start"]
    );
    for value in [
        "auto",
        "self-start",
        "left",
        "unsafe right stretch",
        "first baseline first baseline",
        "baseline safe",
    ] {
        assert!(expanded(PlaceContent, value).is_empty(), "{value}");
    }
    // WPT css-align/parsing/place-items-valid.html.
    assert_eq!(
        values(PlaceItems, "stretch legacy left"),
        ["stretch", "legacy left"]
    );
    assert_eq!(
        values(PlaceItems, "first baseline right legacy"),
        ["baseline", "legacy right"]
    );
    for value in [
        "auto",
        "space-around",
        "left",
        "unsafe right",
        "legacy center",
        "baseline safe",
        "center revert-rule",
        "center inherit",
        "center initial",
        "center unset",
        "center revert",
        "center revert-layer",
    ] {
        assert!(expanded(PlaceItems, value).is_empty(), "{value}");
    }
    for value in ["right", "normal safe", "normal safe normal", "unsafe left"] {
        assert!(expanded(PlaceSelf, value).is_empty(), "{value}");
    }
}

#[test]
fn list_decoration_outline_and_box_rules() {
    // WPT css-lists/parsing/list-style-valid.html and computed.sub.html.
    assert_eq!(
        values(ListStyle, "inside none disc"),
        ["inside", "none", "disc"]
    );
    assert_eq!(
        values(ListStyle, "outside none square"),
        ["outside", "none", "square"]
    );
    assert_eq!(
        values(ListStyle, "inside symbols(\"a\")"),
        ["inside", "initial", "symbols(\"a\")"]
    );
    assert_eq!(
        values(ListStyle, "square linear-gradient(red,blue) inside"),
        ["inside", "linear-gradient(red,blue)", "square"]
    );
    assert_eq!(
        values(ListStyle, "outside outside"),
        ["outside", "initial", "outside"]
    );
    assert_eq!(values(ListStyle, "none none"), ["initial", "none", "none"]);
    assert!(expanded(ListStyle, "none none none").is_empty());
    // WPT css-text-decor/parsing/text-decoration-valid.html and invalid.html.
    assert_eq!(
        values(TextDecoration, "underline overline line-through blink red"),
        [
            "underline overline line-through blink",
            "initial",
            "initial",
            "red"
        ]
    );
    assert!(expanded(TextDecoration, "overline blue underline").is_empty());
    assert_eq!(
        values(TextDecoration, "from-font"),
        ["initial", "from-font", "initial", "initial"]
    );
    // WPT css-ui/parsing/outline-valid.html.
    assert_eq!(values(Outline, "auto"), ["initial", "auto", "initial"]);
    // WPT css-box/parsing/padding-invalid.html and margin-invalid.html.
    assert!(expanded(Padding, "10px border-box").is_empty());
    assert!(expanded(Padding, "calc(2em + 3ex) auto").is_empty());
    assert!(expanded(PaddingBlock, "20% -10px").is_empty());
    assert!(expanded(PaddingInline, "-20% calc(20% + 10px)").is_empty());
    assert!(expanded(Margin, "10px border-box").is_empty());
    assert!(expanded(Inset, "20%, calc(10px - 0.5em)").is_empty());
    assert!(expanded(InsetBlock, "0deg").is_empty());
    // WPT css-borders/parsing/border-radius-invalid.html.
    assert!(expanded(BorderRadius, "1px -2px").is_empty());
    // WPT css-text/parsing/text-wrap-valid.html.
    assert_eq!(values(TextWrap, "nowrap stable"), ["nowrap", "stable"]);
}

#[test]
fn animation_shorthand_resets_range_longhands() {
    let decls = expanded(Animation, "fade 1s");
    assert!(decls.contains(&(AnimationTimeline, "auto".to_owned())));
    assert!(decls.contains(&(AnimationRangeStart, "normal".to_owned())));
    assert!(decls.contains(&(AnimationRangeEnd, "normal".to_owned())));
    let wide = expanded(Animation, "inherit");
    assert!(wide.contains(&(AnimationTimeline, "inherit".to_owned())));
    assert!(wide.contains(&(AnimationRangeStart, "inherit".to_owned())));
    assert!(wide.contains(&(AnimationRangeEnd, "inherit".to_owned())));
}

#[test]
fn animation_range_shorthand_defaults() {
    assert_eq!(values(AnimationRange, "entry"), ["entry", "entry"]);
    assert_eq!(values(AnimationRange, "entry 10%"), ["entry 10%", "entry"]);
    assert_eq!(values(AnimationRange, "20%"), ["20%", "normal"]);
    assert_eq!(
        values(AnimationRange, "normal normal"),
        ["normal", "normal"]
    );
    assert_eq!(
        values(AnimationRange, "entry 0% exit 0%"),
        ["entry 0%", "exit 0%"]
    );
    assert_eq!(
        values(AnimationRange, "entry, exit"),
        ["entry, exit", "entry, exit"]
    );
    assert_eq!(
        values(AnimationRange, "entry calc(10% + 10px) exit 20px"),
        ["entry calc(10% + 10px)", "exit 20px"]
    );
    assert_eq!(values(AnimationRange, "scroll"), ["scroll", "scroll"]);
    assert_eq!(
        values(AnimationRange, "contain scroll"),
        ["contain", "scroll"]
    );
    assert_eq!(
        values(AnimationRange, "scroll 50%"),
        ["scroll 50%", "scroll"]
    );
    assert!(expanded(AnimationRange, "thing").is_empty());
    assert!(expanded(AnimationRange, "entry 10% extra").is_empty());
    assert!(expanded(AnimationRange, "contain revert-rule").is_empty());
    assert!(expanded(TimelineTrigger, "cover revert-rule").is_empty());
}

#[test]
fn timeline_shorthands_expand_like_chrome() {
    assert_eq!(values(ScrollTimeline, "--a block"), ["--a", "block"]);
    assert_eq!(
        values(ScrollTimeline, "--a x, --b"),
        ["--a, --b", "x, block"]
    );
    assert_eq!(
        values(ViewTimeline, "--a 10px inline"),
        ["--a", "inline", "10px"]
    );
    assert_eq!(
        values(ViewTimeline, "--a auto 10px"),
        ["--a", "block", "auto 10px"]
    );
    assert!(expanded(ScrollTimeline, "block --a").is_empty());
    assert!(expanded(ViewTimeline, "--a inline inline").is_empty());
    assert_eq!(values(InterestDelay, "100ms"), ["100ms", "100ms"]);
    assert_eq!(values(InterestDelay, "100ms normal"), ["100ms", "normal"]);
    assert!(expanded(InterestDelay, "-5ms").is_empty());
    assert_eq!(
        values(TimelineTriggerActivationRange, "entry 10%"),
        ["entry 10%", "entry"]
    );
    assert_eq!(
        values(TimelineTriggerActiveRange, "normal"),
        ["normal", "auto"]
    );
    assert_eq!(
        values(TimelineTrigger, "--a scroll() entry exit / entry"),
        ["--a", "scroll()", "entry", "exit", "entry", "entry"]
    );
    assert_eq!(
        values(TimelineTrigger, "--a --b"),
        ["--a", "--b", "normal", "normal", "auto", "auto"]
    );
    assert!(expanded(TimelineTrigger, "--a scroll() entry /").is_empty());
    assert!(expanded(TimelineTrigger, "--a scroll() auto").is_empty());
}

#[test]
fn borrowed_border_shorthands_reuse_tokens() {
    let limits = StyleLimits::default();
    let raw = "1px solid #ccc";
    let decls = expand_borrowed(Border, raw, &limits).expect("borrowed border");
    let entries: Vec<_> = borrowed_iter(&decls).collect();
    assert_eq!(entries.len(), 17);
    assert_eq!(entries[0], (BorderTopWidth, "1px"));
    assert_eq!(entries[1], (BorderTopStyle, "solid"));
    assert_eq!(entries[2], (BorderTopColor, "#ccc"));
    assert_eq!(entries[12], (BorderImageSource, "initial"));
    assert_eq!(entries[16], (BorderImageRepeat, "initial"));
    assert!(std::ptr::eq(entries[0].1.as_ptr(), raw.as_ptr()));
    let missing = expand_borrowed(Border, "1px solid", &limits).expect("borrowed border");
    let missing: Vec<_> = borrowed_iter(&missing).collect();
    assert_eq!(missing[2], (BorderTopColor, "initial"));
    let invalid = expand_borrowed(Border, "bogus(1px) solid", &limits).expect("borrowed");
    assert_eq!(borrowed_iter(&invalid).count(), 0);
    let block = expand_borrowed(BorderBlock, "1px solid red", &limits).expect("borrowed");
    assert_eq!(borrowed_iter(&block).count(), 6);
    let wide = expand_borrowed(Outline, "inherit", &limits).expect("borrowed");
    assert_eq!(
        borrowed_iter(&wide).collect::<Vec<_>>(),
        [
            (OutlineWidth, "inherit"),
            (OutlineStyle, "inherit"),
            (OutlineColor, "inherit"),
        ]
    );
}

#[test]
fn logical_edge_shorthands() {
    assert_eq!(
        values(BorderInlineStart, "1px solid red"),
        ["1px", "solid", "red"]
    );
    assert_eq!(
        values(BorderInlineEnd, "2px dashed blue"),
        ["2px", "dashed", "blue"]
    );
    let block_start = [
        BorderBlockStartWidth,
        BorderBlockStartStyle,
        BorderBlockStartColor,
    ];
    assert_eq!(props(BorderBlockStart, "1px solid red"), block_start);
    let block_end = [
        BorderBlockEndWidth,
        BorderBlockEndStyle,
        BorderBlockEndColor,
    ];
    assert_eq!(props(BorderBlockEnd, "1px solid red"), block_end);
}

#[test]
fn border_resets_border_image_only() {
    let resets = [
        BorderImageSource,
        BorderImageSlice,
        BorderImageWidth,
        BorderImageOutset,
        BorderImageRepeat,
    ];
    let border = expanded(Border, "1px solid red");
    assert_eq!(border.len(), 17);
    assert_eq!(
        border.iter().skip(12).map(|(p, _)| *p).collect::<Vec<_>>(),
        resets
    );
    assert!(border.iter().skip(12).all(|(_, value)| value == "initial"));
    let others: &[(ShorthandId, &str)] = &[
        (BorderTop, "1px solid red"),
        (BorderRight, "1px solid red"),
        (BorderBottom, "1px solid red"),
        (BorderLeft, "1px solid red"),
        (BorderWidth, "1px"),
        (BorderStyle, "solid"),
        (BorderColor, "red"),
        (BorderBlock, "1px solid red"),
        (BorderInline, "1px solid red"),
    ];
    for &(shorthand, value) in others {
        let ids = props(shorthand, value);
        assert!(
            !ids.iter().any(|prop| resets.contains(prop)),
            "{shorthand:?}"
        );
    }
    let (_, border_longhands) = shorthand_longhands("border").expect("border shorthand");
    assert!(border_longhands.ends_with(&resets));
    let (_, top_longhands) = shorthand_longhands("border-top").expect("border-top shorthand");
    assert!(!top_longhands.iter().any(|prop| resets.contains(prop)));
    assert_eq!(values(Border, "inherit"), ["inherit"; 17]);
    assert_eq!(values(BorderTop, "inherit"), ["inherit"; 3]);
    assert!(expanded(Border, "bogus(1px) solid").is_empty());
    assert!(expanded(BorderTop, "bogus(1px) solid").is_empty());
}

#[test]
fn marker_and_page_break_shorthands() {
    assert_eq!(
        props(Marker, "url(m.svg)"),
        [MarkerStart, MarkerMid, MarkerEnd]
    );
    assert_eq!(values(Marker, "url(m.svg)"), ["url(m.svg)"; 3]);
    assert_eq!(values(Marker, "inherit"), ["inherit"; 3]);
    assert_eq!(values(Marker, "var(--x)"), ["var(--x)"; 3]);
    assert!(expanded(Marker, "bogus").is_empty());
    let cases: &[(ShorthandId, &str, &str)] = &[
        (PageBreakBefore, "always", "page"),
        (PageBreakBefore, "auto", "auto"),
        (PageBreakBefore, "left", "left"),
        (PageBreakBefore, "right", "right"),
        (PageBreakBefore, "avoid", "avoid"),
        (PageBreakAfter, "always", "page"),
        (PageBreakAfter, "auto", "auto"),
        (PageBreakAfter, "left", "left"),
        (PageBreakAfter, "right", "right"),
        (PageBreakAfter, "avoid", "avoid"),
        (PageBreakInside, "auto", "auto"),
        (PageBreakInside, "avoid", "avoid"),
    ];
    for &(shorthand, input, expected) in cases {
        assert_eq!(
            values(shorthand, input),
            [expected],
            "{shorthand:?} {input}"
        );
        for wide in ["initial", "inherit", "unset", "revert", "revert-layer"] {
            assert_eq!(values(shorthand, wide), [wide], "{shorthand:?} {wide}");
        }
        assert_eq!(values(shorthand, "var(--x)"), ["var(--x)"], "{shorthand:?}");
    }
    let invalid: &[(ShorthandId, &str)] = &[
        (PageBreakBefore, "column"),
        (PageBreakBefore, "page"),
        (PageBreakBefore, "recto"),
        (PageBreakBefore, "verso"),
        (PageBreakBefore, "avoid-page"),
        (PageBreakAfter, "column"),
        (PageBreakAfter, "page"),
        (PageBreakAfter, "recto"),
        (PageBreakAfter, "verso"),
        (PageBreakAfter, "avoid-page"),
        (PageBreakInside, "always"),
        (PageBreakInside, "avoid-page"),
        (PageBreakInside, "column"),
    ];
    for &(shorthand, input) in invalid {
        assert!(
            expanded(shorthand, input).is_empty(),
            "{shorthand:?} {input}"
        );
    }
}

#[test]
fn multi_layer_shorthands_keep_many_layers() {
    let count = 65;
    let over = vec!["add"; count].join(",");
    let mask = values(Mask, &over);
    assert_eq!(mask.len(), 9);
    assert!(mask.iter().all(|value| value.split(", ").count() == count));
    let bg_over = vec!["url(x.png)"; count].join(",");
    let bg = values(Background, &bg_over);
    assert_eq!(bg.len(), 9);
    assert_eq!(bg[0].matches("url(x.png)").count(), count);
}

#[test]
fn comma_list_shorthands_keep_many_layers() {
    let cases: &[(ShorthandId, &str, usize)] = &[
        (Transition, "a", 5),
        (Animation, "a", 11),
        (AnimationRange, "normal", 2),
        (BackgroundPosition, "1px", 2),
        (MaskPosition, "1px", 2),
    ];
    let count = 1025;
    for &(shorthand, layer, longhands) in cases {
        let over = vec![layer; count].join(",");
        let values = values(shorthand, &over);
        assert_eq!(values.len(), longhands, "{shorthand:?}");
        let single = if shorthand == Animation { 3 } else { 0 };
        let (layered, trailing) = values.split_at(values.len() - single);
        assert!(
            layered
                .iter()
                .all(|value| value.split(", ").count() == count),
            "{shorthand:?} dropped layers"
        );
        if shorthand == Animation {
            assert_eq!(trailing, ["auto", "normal", "normal"]);
        }
    }
    assert_eq!(values(Transition, "opacity 1s, transform 2s").len(), 5);
}

#[test]
fn gap_rule_shorthands_expand_like_chromium() {
    assert_eq!(
        values(ColumnRule, "1px solid red, 2px dashed blue"),
        ["1px, 2px", "solid, dashed", "red, blue"]
    );
    assert_eq!(
        values(Rule, "solid red"),
        ["medium", "solid", "red", "medium", "solid", "red"]
    );
    assert_eq!(
        values(Rule, "repeat(2, 1px solid red)"),
        [
            "repeat(2, 1px)",
            "repeat(2, solid)",
            "repeat(2, red)",
            "repeat(2, 1px)",
            "repeat(2, solid)",
            "repeat(2, red)"
        ]
    );
    assert_eq!(
        values(ColumnRule, "1px solid red,"),
        ["1px", "solid", "red"]
    );
    assert_eq!(values(RuleColor, "red, blue"), ["red, blue", "red, blue"]);
    assert_eq!(values(RuleBreak, "normal"), ["normal", "normal"]);
    assert_eq!(values(RuleVisibilityItems, "around"), ["around", "around"]);
    assert_eq!(values(ColumnRuleInsetStart, "1px"), ["1px", "1px"]);
    assert_eq!(
        values(RuleInsetCap, "1px 2px"),
        ["1px", "2px", "1px", "2px"]
    );
    assert_eq!(
        values(RuleInset, "1px 2px / 3px"),
        ["1px", "2px", "3px", "3px", "1px", "2px", "3px", "3px"]
    );
    assert!(expanded(ColumnRule, "1px solid red 2px").is_empty());
    assert!(expanded(ColumnRule, "solid solid").is_empty());
    assert!(expanded(RuleBreak, "none intersection").is_empty());
    assert!(expanded(ColumnRuleInsetStart, "1px 2px").is_empty());
    assert!(expanded(ColumnRuleInset, "1px / 2px / 3px").is_empty());
    assert!(expanded(RuleInset, "/ 1px").is_empty());
    assert!(expanded(ColumnRuleInset, "1px / 2px 3px 4px").is_empty());
    assert!(expanded(RuleInsetCap, "1px 2px 3px").is_empty());
    assert!(expanded(ColumnRule, "repeat(auto, 1px) repeat(auto, 2px)").is_empty());
    assert!(expanded(Rule, "repeat(0, 1px solid red)").is_empty());
    assert_eq!(
        values(RowRule, "1px solid red, 2px dashed blue"),
        ["1px, 2px", "solid, dashed", "red, blue"]
    );
    assert_eq!(
        values(Rule, "repeat(2, 1px solid red, 2px dashed blue)"),
        [
            "repeat(2, 1px, 2px)",
            "repeat(2, solid, dashed)",
            "repeat(2, red, blue)",
            "repeat(2, 1px, 2px)",
            "repeat(2, solid, dashed)",
            "repeat(2, red, blue)"
        ]
    );
    assert_eq!(values(RuleStyle, "solid, dashed"), ["solid, dashed"; 2]);
    assert_eq!(values(RuleWidth, "thin, 2px"), ["thin, 2px"; 2]);
    assert_eq!(values(ColumnRuleInsetCap, "1px 2px"), ["1px", "2px"]);
    assert_eq!(values(ColumnRuleInsetEnd, "1px"), ["1px"; 2]);
    assert_eq!(
        values(ColumnRuleInset, "1px / 2px"),
        ["1px", "1px", "2px", "2px"]
    );
    assert_eq!(
        values(RowRuleInset, "1px 2px / 3px 4px"),
        ["1px", "2px", "3px", "4px"]
    );
    assert_eq!(values(RuleInsetStart, "overlap-join"), ["overlap-join"; 4]);
    assert_eq!(values(RuleInsetEnd, "1px"), ["1px"; 4]);
    assert_eq!(
        values(RuleInsetJunction, "overlap-join 1px"),
        ["overlap-join", "1px", "overlap-join", "1px"]
    );
    assert_eq!(
        values(ColumnRule, "repeat(2, 1px solid red,)"),
        ["repeat(2, 1px)", "repeat(2, solid)", "repeat(2, red)"]
    );
    assert!(expanded(Rule, "repeat(2, 1px solid red, , 2px dashed blue)").is_empty());
    assert!(expanded(
        RowRule,
        "repeat(auto, solid red), repeat(auto, dashed blue)"
    )
    .is_empty());
}
