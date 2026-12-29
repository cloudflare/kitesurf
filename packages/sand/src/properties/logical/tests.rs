use super::*;
use crate::computed::Direction::{Ltr, Rtl};
use crate::computed::WritingMode::{HorizontalTb, SidewaysLr, SidewaysRl, VerticalLr, VerticalRl};

#[test]
fn logical_sides_follow_writing_mode_and_direction() {
    let cases = [
        (
            HorizontalTb,
            Ltr,
            [MarginTop, MarginBottom, MarginLeft, MarginRight],
        ),
        (
            HorizontalTb,
            Rtl,
            [MarginTop, MarginBottom, MarginRight, MarginLeft],
        ),
        (
            VerticalRl,
            Ltr,
            [MarginRight, MarginLeft, MarginTop, MarginBottom],
        ),
        (
            VerticalRl,
            Rtl,
            [MarginRight, MarginLeft, MarginBottom, MarginTop],
        ),
        (
            VerticalLr,
            Ltr,
            [MarginLeft, MarginRight, MarginTop, MarginBottom],
        ),
        (
            VerticalLr,
            Rtl,
            [MarginLeft, MarginRight, MarginBottom, MarginTop],
        ),
        (
            SidewaysRl,
            Ltr,
            [MarginRight, MarginLeft, MarginTop, MarginBottom],
        ),
        (
            SidewaysRl,
            Rtl,
            [MarginRight, MarginLeft, MarginBottom, MarginTop],
        ),
        (
            SidewaysLr,
            Ltr,
            [MarginLeft, MarginRight, MarginBottom, MarginTop],
        ),
        (
            SidewaysLr,
            Rtl,
            [MarginLeft, MarginRight, MarginTop, MarginBottom],
        ),
    ];
    for (mode, dir, [block_start, block_end, inline_start, inline_end]) in cases {
        let resolve = |prop| resolve_logical_property(prop, mode, dir);
        assert_eq!(resolve(MarginBlockStart), block_start);
        assert_eq!(resolve(MarginBlockEnd), block_end);
        assert_eq!(resolve(MarginInlineStart), inline_start);
        assert_eq!(resolve(MarginInlineEnd), inline_end);
    }
}

#[test]
fn logical_physical_pairs_map() {
    assert_eq!(
        resolve_logical_property(OverflowBlock, HorizontalTb, Ltr),
        OverflowY
    );
    assert_eq!(
        resolve_logical_property(OverflowInline, HorizontalTb, Ltr),
        OverflowX
    );
    assert_eq!(
        resolve_logical_property(OverflowBlock, VerticalRl, Ltr),
        OverflowX
    );
    assert_eq!(
        resolve_logical_property(OverscrollBehaviorInline, VerticalLr, Ltr),
        OverscrollBehaviorY
    );
    assert_eq!(
        resolve_logical_property(ContainIntrinsicBlockSize, HorizontalTb, Ltr),
        ContainIntrinsicHeight
    );
    assert_eq!(
        resolve_logical_property(BorderStartStartRadius, HorizontalTb, Rtl),
        BorderTopRightRadius
    );
    assert_eq!(
        resolve_logical_property(BorderEndEndRadius, VerticalRl, Ltr),
        BorderBottomLeftRadius
    );
    assert_eq!(
        resolve_logical_property(CornerStartEndShape, HorizontalTb, Ltr),
        CornerTopRightShape
    );
}

#[test]
fn other_side_families_and_sizes_map() {
    assert_eq!(
        resolve_logical_property(PaddingBlockStart, VerticalRl, Ltr),
        PaddingRight
    );
    assert_eq!(
        resolve_logical_property(InsetInlineEnd, HorizontalTb, Rtl),
        Left
    );
    assert_eq!(
        resolve_logical_property(BorderBlockStartWidth, VerticalLr, Ltr),
        BorderLeftWidth
    );
    assert_eq!(
        resolve_logical_property(BorderInlineEndStyle, SidewaysLr, Ltr),
        BorderTopStyle
    );
    assert_eq!(
        resolve_logical_property(BorderInlineStartColor, VerticalRl, Rtl),
        BorderBottomColor
    );
    assert_eq!(
        resolve_logical_property(BlockSize, HorizontalTb, Ltr),
        Height
    );
    assert_eq!(
        resolve_logical_property(InlineSize, HorizontalTb, Ltr),
        Width
    );
    assert_eq!(resolve_logical_property(BlockSize, VerticalRl, Ltr), Width);
    assert_eq!(
        resolve_logical_property(InlineSize, VerticalLr, Ltr),
        Height
    );
    assert_eq!(
        resolve_logical_property(MinBlockSize, SidewaysRl, Ltr),
        MinWidth
    );
    assert_eq!(
        resolve_logical_property(MaxInlineSize, SidewaysLr, Ltr),
        MaxHeight
    );
    assert_eq!(
        resolve_logical_property(MinInlineSize, HorizontalTb, Ltr),
        MinWidth
    );
    assert_eq!(
        resolve_logical_property(MaxBlockSize, HorizontalTb, Ltr),
        MaxHeight
    );
}

#[test]
fn scroll_margins_and_paddings_map() {
    assert_eq!(
        resolve_logical_property(ScrollMarginBlockStart, VerticalRl, Ltr),
        ScrollMarginRight
    );
    assert_eq!(
        resolve_logical_property(ScrollMarginInlineEnd, HorizontalTb, Rtl),
        ScrollMarginLeft
    );
    assert_eq!(
        resolve_logical_property(ScrollPaddingBlockEnd, VerticalLr, Rtl),
        ScrollPaddingRight
    );
    assert_eq!(
        resolve_logical_property(ScrollPaddingInlineStart, SidewaysLr, Ltr),
        ScrollPaddingBottom
    );
}

#[test]
fn physical_and_custom_properties_stay_unchanged() {
    assert_eq!(
        resolve_logical_property(MarginTop, VerticalRl, Rtl),
        MarginTop
    );
    assert_eq!(resolve_logical_property(Color, HorizontalTb, Ltr), Color);
    assert_eq!(resolve_logical_property(Custom, VerticalLr, Ltr), Custom);
}
