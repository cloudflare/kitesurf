use super::ROWS;
use crate::properties::ext::check_cases;

#[test]
fn computed_values_match_stylo() {
    // Expected texts are Stylo's computed values; refused values come from the
    // matching WPT *-invalid.html files.
    let cases: &[(&str, &str, Option<&str>)] = &[
        ("perspective", "none", Some("none")),
        ("perspective", "10px", Some("10px")),
        ("perspective", "10em", Some("160px")),
        ("perspective", "calc(-10px)", Some("0px")),
        ("perspective", "80%", None),
        ("perspective", "-1px", None),
        ("perspective", "1000", None),
        ("perspective-origin", "center", Some("50% 50%")),
        ("perspective-origin", "10%", Some("10% 50%")),
        ("perspective-origin", "right 40%", Some("100% 40%")),
        (
            "perspective-origin",
            "right 30% top -60px",
            Some("70% -60px"),
        ),
        ("perspective-origin", "left 10px", Some("0% 10px")),
        ("perspective-origin", "bottom right", Some("100% 100%")),
        ("perspective-origin", "auto", None),
        ("perspective-origin", "1px 2px 3px", None),
        ("perspective-origin", "left right", None),
        ("perspective-origin", "left 4px top", None),
        ("rotate", "none", Some("none")),
        ("rotate", "0deg", Some("0deg")),
        ("rotate", "100 200 300 400grad", Some("100 200 300 360deg")),
        ("rotate", "400grad 100 200 300", Some("100 200 300 360deg")),
        ("rotate", "x 400grad", Some("x 360deg")),
        ("rotate", "-0.5 0 0 400grad", Some("x -360deg")),
        ("rotate", "0 0 -0.5 400grad", Some("-360deg")),
        ("rotate", "0 0 0 400grad", Some("0 0 0 360deg")),
        ("rotate", "100px", None),
        ("rotate", "100 200 400deg", None),
        ("rotate", "x y 45deg", None),
        ("rotate", "45deg x y", None),
        ("rotate", "1 2 3", None),
        ("scale", "none", Some("none")),
        ("scale", "1", Some("1")),
        ("scale", "1%", Some("0.01")),
        ("scale", "100% 200%", Some("1 2")),
        ("scale", "100 100 2", Some("100 100 2")),
        ("scale", "100 200 1", Some("100 200")),
        ("scale", "calc(200%)", Some("2")),
        ("scale", "-100 -100 1", Some("-100")),
        ("scale", "100px", None),
        ("scale", "100 200 300 400", None),
        ("scale", "1 junk", None),
        ("scale", "calc(100px)", None),
        ("translate", "none", Some("none")),
        ("translate", "0", Some("0px")),
        ("translate", "0px", Some("0px")),
        ("translate", "100%", Some("100%")),
        ("translate", "100px 0px", Some("100px")),
        ("translate", "100px 0%", Some("100px 0%")),
        ("translate", "100px 0px 300px", Some("100px 0px 300px")),
        ("translate", "100px 200px 0px", Some("100px 200px")),
        ("translate", "0em 0em 100px", Some("0px 0px 100px")),
        ("translate", "100deg", None),
        ("translate", "100px 200px 300%", None),
        ("translate", "100px junk", None),
        ("transform-origin", "10%", Some("10% 50%")),
        ("transform-origin", "center left 6px", Some("0% 50% 6px")),
        ("transform-origin", "-1px bottom 5px", Some("-1px 100% 5px")),
        ("transform-origin", "calc(2em + 3ex)", Some("56px 50%")),
        ("transform-origin", "-1px -2px -3px", Some("-1px -2px -3px")),
        ("transform-origin", "left center", Some("0% 50%")),
        ("transform-origin", "10px 20px 0px", Some("10px 20px")),
        ("transform-origin", "10px 20px 5px", Some("10px 20px 5px")),
        ("transform-origin", "1px 2px 3%", None),
        ("transform-origin", "top 1px", None),
        ("transform-origin", "1px left", None),
        ("transform-origin", "right left", None),
        ("zoom", "normal", Some("1")),
        ("zoom", "1.5", Some("1.5")),
        ("zoom", "150%", Some("1.5")),
        ("zoom", "0", Some("1")),
        ("zoom", "0%", Some("1")),
        ("zoom", "calc(100% - 50%)", Some("0.5")),
        ("zoom", "-1", None),
        ("zoom", "50px", None),
        ("zoom", "0.5 0.5", None),
        ("image-orientation", "from-image", Some("from-image")),
        ("image-orientation", "none", Some("none")),
        ("image-orientation", "NONE", Some("none")),
        ("image-orientation", "0deg", None),
        ("image-orientation", "flip", None),
        ("image-orientation", "auto", None),
        ("backdrop-filter", "none", Some("none")),
        ("backdrop-filter", "blur(100px)", Some("blur(100px)")),
        ("backdrop-filter", "blur()", Some("blur(0px)")),
        ("backdrop-filter", "blur(0)", Some("blur(0px)")),
        ("backdrop-filter", "brightness(300%)", Some("brightness(3)")),
        ("backdrop-filter", "brightness()", Some("brightness(1)")),
        ("backdrop-filter", "grayscale(50%)", Some("grayscale(0.5)")),
        ("backdrop-filter", "grayscale(200%)", Some("grayscale(1)")),
        (
            "backdrop-filter",
            "hue-rotate(0.5turn)",
            Some("hue-rotate(180deg)"),
        ),
        ("backdrop-filter", "hue-rotate(0)", Some("hue-rotate(0deg)")),
        ("backdrop-filter", "hue-rotate()", Some("hue-rotate(0deg)")),
        (
            "backdrop-filter",
            "drop-shadow(red 1px 2px 3px)",
            Some("drop-shadow(rgb(255, 0, 0) 1px 2px 3px)"),
        ),
        (
            "backdrop-filter",
            "drop-shadow(#abc 0 0 0)",
            Some("drop-shadow(rgb(170, 187, 204) 0px 0px 0px)"),
        ),
        ("backdrop-filter", "url('#a')", Some("url(\"#a\")")),
        (
            "backdrop-filter",
            "blur(2px) brightness(200%)",
            Some("blur(2px) brightness(2)"),
        ),
        (
            "backdrop-filter",
            "grayscale(50%) sepia(25%) saturate(75%) invert(20%)",
            Some("grayscale(0.5) sepia(0.25) saturate(0.75) invert(0.2)"),
        ),
        (
            "backdrop-filter",
            "opacity(90%) brightness(60%) contrast(30%)",
            Some("opacity(0.9) brightness(0.6) contrast(0.3)"),
        ),
        ("backdrop-filter", "blur(1px 1px)", None),
        ("backdrop-filter", "blur(10%)", None),
        ("backdrop-filter", "brightness(-20)", None),
        ("backdrop-filter", "grayscale(30px)", None),
        ("backdrop-filter", "hue-rotate(10)", None),
        ("backdrop-filter", "none blur(1px)", None),
        ("backdrop-filter", "drop-shadow(1px 2px -1px)", None),
        ("backdrop-filter", "drop-shadow(red 1px)", None),
        ("backdrop-filter", "unknown(1)", None),
        ("box-shadow-blur", "0px", Some("0px")),
        ("box-shadow-blur", "1px", Some("1px")),
        ("box-shadow-blur", "1em", Some("16px")),
        ("box-shadow-blur", "1px, 2px", Some("1px, 2px")),
        ("box-shadow-blur", "calc(1em + 2px)", Some("18px")),
        ("box-shadow-blur", "-1px", None),
        ("box-shadow-blur", "10%", None),
        ("box-shadow-blur", "none", None),
        ("box-shadow-blur", "1px,", None),
        ("box-shadow-color", "red", Some("rgb(255, 0, 0)")),
        ("box-shadow-color", "transparent", Some("rgba(0, 0, 0, 0)")),
        ("box-shadow-color", "#234", Some("rgb(34, 51, 68)")),
        ("box-shadow-color", "rgb(2, 3, 4)", Some("rgb(2, 3, 4)")),
        (
            "box-shadow-color",
            "rgba(2, 3, 4, 0.5)",
            Some("rgba(2, 3, 4, 0.5)"),
        ),
        (
            "box-shadow-color",
            "red, blue",
            Some("rgb(255, 0, 0), rgb(0, 0, 255)"),
        ),
        ("box-shadow-color", "auto", None),
        ("box-shadow-color", "123", None),
        ("box-shadow-color", "#12", None),
        ("box-shadow-offset", "none", Some("none")),
        ("box-shadow-offset", "0", Some("0px")),
        ("box-shadow-offset", "0 0", Some("0px")),
        ("box-shadow-offset", "10px 0", Some("10px 0px")),
        (
            "box-shadow-offset",
            "10px 20px, 30px 40px",
            Some("10px 20px, 30px 40px"),
        ),
        (
            "box-shadow-offset",
            "calc(1em + 1px) calc(-1em + 1px)",
            Some("17px -15px"),
        ),
        ("box-shadow-offset", "auto", None),
        ("box-shadow-offset", "1px 2px 3px", None),
        ("box-shadow-offset", "1px,", None),
        ("box-shadow-position", "inset", Some("inset")),
        ("box-shadow-position", "outset", Some("outset")),
        (
            "box-shadow-position",
            "inset, outset",
            Some("inset, outset"),
        ),
        (
            "box-shadow-position",
            "outset, inset",
            Some("outset, inset"),
        ),
        ("box-shadow-position", "none", None),
        ("box-shadow-position", "inset outset", None),
        ("box-shadow-position", "inset,", None),
        ("box-shadow-spread", "0px", Some("0px")),
        ("box-shadow-spread", "1em", Some("16px")),
        ("box-shadow-spread", "-1px", Some("-1px")),
        ("box-shadow-spread", "calc(1em + 2px)", Some("18px")),
        ("box-shadow-spread", "1px, 2px", Some("1px, 2px")),
        ("box-shadow-spread", "10%", None),
        ("box-shadow-spread", "none", None),
        ("box-shadow-spread", "1px,", None),
    ];
    check_cases(ROWS, cases);
}

#[test]
fn ext_shadow_lists_keep_items_and_zoom_clamps_extremes() {
    use crate::computed::types::MIN_ZOOM;
    use crate::computed::{ExtId, StylePool, WritingMode};
    use crate::limits::StyleLimits;
    use crate::properties::ext::{self, ExtCtx, ExtValue};
    use crate::properties::PropertyId;
    use crate::values::calc::EvalContext;

    let ctx = EvalContext::default();
    let limits = StyleLimits::default();
    let mut pool = StylePool::new();
    let ext_ctx = ExtCtx {
        eval: &ctx,
        dark_mode: false,
        limits: &limits,
        writing_mode: WritingMode::HorizontalTb,
        parent_ext: ExtId(0),
    };
    let row = ext::row(PropertyId::BoxShadowBlur).unwrap();
    let count = 16_385;
    let over = vec!["0"; count].join(",");
    let value = ext::parse(row.syntax, &over, &mut pool, &ext_ctx).expect("many shadow blurs");
    let ExtValue::List { items, .. } = value else {
        panic!("expected list");
    };
    assert_eq!(items.len(), count);
    let zoom_row = ext::row(PropertyId::Zoom).unwrap();
    let ordinary = ext::parse(zoom_row.syntax, "1.5", &mut pool, &ext_ctx);
    assert_eq!(
        ordinary,
        Some(crate::properties::ext::ExtValue::Number(1.5))
    );
    let tiny = ext::parse(zoom_row.syntax, "1e-40", &mut pool, &ext_ctx);
    assert_eq!(
        tiny,
        Some(crate::properties::ext::ExtValue::Number(MIN_ZOOM))
    );
}
