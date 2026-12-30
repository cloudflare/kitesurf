// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Scroll snap, scroll margin, scroll padding and anchoring longhands.

use super::syntax::rows;
use super::{ExtRow, ExtValue, Sep, Syntax, AUTO, AUTO_NONE, LENGTH_ANY, LENGTH_PCT_NON_NEGATIVE, NONE};

static SCROLL_PADDING_SIDE: Syntax = Syntax::OneOf(&[AUTO, LENGTH_PCT_NON_NEGATIVE]);

static SNAP_TYPE_AXIS: Syntax = Syntax::Keywords(&["x", "y", "block", "inline", "both", "pair"]);
static SNAP_TYPE_STRICTNESS: Syntax = Syntax::Keywords(&["mandatory", "proximity"]);

/// `x proximity` keeps only the axis; proximity is the default.
fn snap_type(value: ExtValue) -> Option<ExtValue> {
    let ExtValue::List { items, .. } = value else {
        return None;
    };
    let mut items = items.into_vec();
    if items.len() == 2 && items[1] == ExtValue::Keyword("proximity") {
        items.pop();
    }
    Some(super::space_list(items))
}

static SNAP_TYPE_SEQ: Syntax = Syntax::Seq(
    Sep::Space,
    &[SNAP_TYPE_AXIS, Syntax::Opt(&SNAP_TYPE_STRICTNESS)],
);
static SCROLL_SNAP_TYPE: Syntax = Syntax::OneOf(&[NONE, Syntax::Map(&SNAP_TYPE_SEQ, snap_type)]);

static MARKER_GROUP_POSITION: Syntax = Syntax::Keywords(&["before", "after"]);
static MARKER_GROUP_TYPE: Syntax = Syntax::Keywords(&["links", "tabs"]);

/// The computed value always names the marker type, defaulting to links.
fn marker_group(value: ExtValue) -> Option<ExtValue> {
    let mut items = match value {
        ExtValue::List { items, .. } => items.into_vec(),
        single => vec![single],
    };
    if items.len() == 1 {
        items.push(ExtValue::Keyword("links"));
    }
    Some(super::space_list(items))
}

static MARKER_GROUP_SEQ: Syntax = Syntax::Seq(
    Sep::Space,
    &[MARKER_GROUP_POSITION, Syntax::Opt(&MARKER_GROUP_TYPE)],
);
static SCROLL_MARKER_GROUP: Syntax =
    Syntax::OneOf(&[NONE, Syntax::Map(&MARKER_GROUP_SEQ, marker_group)]);

static SNAP_ALIGN_KEYWORD: Syntax = Syntax::Keywords(&["none", "start", "end", "center"]);
static SCROLL_SNAP_ALIGN: Syntax = Syntax::PairDedup(&SNAP_ALIGN_KEYWORD);

pub static ROWS: &[ExtRow] = rows! {
    OverflowAnchor => "auto", Syntax::Keywords(&["auto", "none", "visible"]);
    ScrollAxisLock => "auto", AUTO_NONE;
    ScrollInitialTarget => "none", Syntax::Keywords(&["none", "nearest"]);
    ScrollMarginBlockEnd => "0px", LENGTH_ANY;
    ScrollMarginBlockStart => "0px", LENGTH_ANY;
    ScrollMarginBottom => "0px", LENGTH_ANY;
    ScrollMarginInlineEnd => "0px", LENGTH_ANY;
    ScrollMarginInlineStart => "0px", LENGTH_ANY;
    ScrollMarginLeft => "0px", LENGTH_ANY;
    ScrollMarginRight => "0px", LENGTH_ANY;
    ScrollMarginTop => "0px", LENGTH_ANY;
    ScrollMarkerGroup => "none", SCROLL_MARKER_GROUP;
    ScrollPaddingBlockEnd => "auto", SCROLL_PADDING_SIDE;
    ScrollPaddingBlockStart => "auto", SCROLL_PADDING_SIDE;
    ScrollPaddingBottom => "auto", SCROLL_PADDING_SIDE;
    ScrollPaddingInlineEnd => "auto", SCROLL_PADDING_SIDE;
    ScrollPaddingInlineStart => "auto", SCROLL_PADDING_SIDE;
    ScrollPaddingLeft => "auto", SCROLL_PADDING_SIDE;
    ScrollPaddingRight => "auto", SCROLL_PADDING_SIDE;
    ScrollPaddingTop => "auto", SCROLL_PADDING_SIDE;
    ScrollSnapAlign => "none", SCROLL_SNAP_ALIGN;
    ScrollSnapStop => "normal", Syntax::Keywords(&["normal", "always"]);
    ScrollSnapType => "none", SCROLL_SNAP_TYPE;
    ScrollTargetGroup => "none", AUTO_NONE;
};

#[cfg(test)]
mod tests;
