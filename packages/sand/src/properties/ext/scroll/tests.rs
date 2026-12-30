use super::ROWS;
use crate::properties::ext::check_id_cases;
use crate::properties::PropertyId;

#[test]
fn computed_text_matches_stylo() {
    let cases: &[(PropertyId, &str, Option<&str>)] = &[
        (PropertyId::OverflowAnchor, "auto", Some("auto")),
        (PropertyId::OverflowAnchor, "none", Some("none")),
        (PropertyId::OverflowAnchor, "visible", Some("visible")),
        (PropertyId::OverflowAnchor, "bogus", None),
        (PropertyId::ScrollAxisLock, "auto", Some("auto")),
        (PropertyId::ScrollAxisLock, "none", Some("none")),
        (PropertyId::ScrollAxisLock, "bogus", None),
        (PropertyId::ScrollInitialTarget, "none", Some("none")),
        (PropertyId::ScrollInitialTarget, "NEAREST", Some("nearest")),
        (PropertyId::ScrollInitialTarget, "none nearest", None),
        (PropertyId::ScrollMarginTop, "10px", Some("10px")),
        (PropertyId::ScrollMarginTop, "-5px", Some("-5px")),
        (PropertyId::ScrollMarginTop, "0", Some("0px")),
        (PropertyId::ScrollMarginTop, "1em", Some("16px")),
        (PropertyId::ScrollMarginTop, "1in", Some("96px")),
        (PropertyId::ScrollMarginTop, "calc(1px + 2px)", Some("3px")),
        (PropertyId::ScrollMarginTop, "10%", None),
        (PropertyId::ScrollMarginTop, "auto", None),
        (PropertyId::ScrollMarginTop, "10px 20px", None),
        (PropertyId::ScrollMarginBlockStart, "-1em", Some("-16px")),
        (PropertyId::ScrollMarginBlockStart, "10%", None),
        (PropertyId::ScrollPaddingTop, "10px", Some("10px")),
        (PropertyId::ScrollPaddingTop, "10%", Some("10%")),
        (PropertyId::ScrollPaddingTop, "auto", Some("auto")),
        (
            PropertyId::ScrollPaddingTop,
            "calc(10px - 20px)",
            Some("0px"),
        ),
        (
            PropertyId::ScrollPaddingTop,
            "calc(10px + 10%)",
            Some("calc(10% + 10px)"),
        ),
        (PropertyId::ScrollPaddingTop, "-5px", None),
        (PropertyId::ScrollPaddingTop, "10px 20px", None),
        (PropertyId::ScrollPaddingInlineEnd, "-1px", None),
        (PropertyId::ScrollSnapType, "none", Some("none")),
        (
            PropertyId::ScrollSnapType,
            "x mandatory",
            Some("x mandatory"),
        ),
        (PropertyId::ScrollSnapType, "X PROXIMITY", Some("x")),
        (PropertyId::ScrollSnapType, "block", Some("block")),
        (PropertyId::ScrollSnapType, "mandatory", None),
        (PropertyId::ScrollSnapType, "x y", None),
        (PropertyId::ScrollSnapType, "both", Some("both")),
        (
            PropertyId::ScrollSnapType,
            "pair mandatory",
            Some("pair mandatory"),
        ),
        (PropertyId::ScrollSnapType, "both x", None),
        (PropertyId::ScrollSnapAlign, "start", Some("start")),
        (PropertyId::ScrollSnapAlign, "start end", Some("start end")),
        (PropertyId::ScrollSnapAlign, "center center", Some("center")),
        (
            PropertyId::ScrollSnapAlign,
            "none start",
            Some("none start"),
        ),
        (PropertyId::ScrollSnapAlign, "start start start", None),
        (PropertyId::ScrollSnapAlign, "foo", None),
        (PropertyId::ScrollSnapStop, "normal", Some("normal")),
        (PropertyId::ScrollSnapStop, "always", Some("always")),
        (PropertyId::ScrollSnapStop, "foo", None),
        (PropertyId::ScrollMarkerGroup, "none", Some("none")),
        (
            PropertyId::ScrollMarkerGroup,
            "before",
            Some("before links"),
        ),
        (PropertyId::ScrollMarkerGroup, "after", Some("after links")),
        (
            PropertyId::ScrollMarkerGroup,
            "before links",
            Some("before links"),
        ),
        (
            PropertyId::ScrollMarkerGroup,
            "before tabs",
            Some("before tabs"),
        ),
        (
            PropertyId::ScrollMarkerGroup,
            "after tabs",
            Some("after tabs"),
        ),
        (
            PropertyId::ScrollMarkerGroup,
            "BEFORE TABS",
            Some("before tabs"),
        ),
        (PropertyId::ScrollMarkerGroup, "links before", None),
        (PropertyId::ScrollMarkerGroup, "before links tabs", None),
        (PropertyId::ScrollMarkerGroup, "none before", None),
        (PropertyId::ScrollTargetGroup, "none", Some("none")),
        (PropertyId::ScrollTargetGroup, "auto", Some("auto")),
        (PropertyId::ScrollTargetGroup, "foo", None),
    ];
    check_id_cases(ROWS, cases);
}

#[test]
fn supports_query_accepts_scroll_snap_align() {
    let limits = crate::limits::StyleLimits::default();
    assert!(crate::conditional::eval_supports_condition(
        "(scroll-snap-align: start)",
        &limits
    ));
    assert!(!crate::conditional::eval_supports_condition(
        "(scroll-snap-align: bogus)",
        &limits
    ));
}
