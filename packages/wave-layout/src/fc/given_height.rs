// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Whether a box notices that its height is given. If not, its layout at the height of its content
//! is also the one that it gets from a container that makes it just as high.

use super::LayoutCtx;
use crate::box_tree::{BoxKind, BoxNode};
use crate::context::ConstraintSpace;
use crate::style_extract::{
    AlignValue, BoxStyle, FlexDirection, FlexWrap, GridTrackList, LengthPct, LengthPctAuto,
    PositionKind, TrackSize,
};
use crate::BoxId;

#[cfg(test)]
thread_local! {
    /// Lay every item out again at its final size, as if all of them noticed. A page has to look
    /// the same with that.
    pub(crate) static ALWAYS_NOTICED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Own-height answers computed in tests, to check that the memo is used.
    static MEMO_MISSES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Whether the box takes its height from the one around it. Keywords for the size of the content do
/// not count, as they need no other height.
pub(super) fn follows_container(style: &BoxStyle) -> bool {
    let is_outer =
        |height: LengthPctAuto| height.has_percentage() || height == LengthPctAuto::Stretch;
    let heights = [style.height, style.min_height(), style.max_height()];
    heights.into_iter().any(is_outer)
}

fn is_fixed(length: &LengthPct) -> bool {
    matches!(length, LengthPct::Px(_))
}

/// Whether the rows of a grid are as high as their items. All others can depend on the height that
/// percentages count from, and so can percentages in its padding while it is measured.
fn has_plain_rows(style: &BoxStyle) -> bool {
    let has_no_template =
        matches!(style.grid_template_rows(), GridTrackList::Tracks(tracks) if tracks.is_empty());
    has_no_template
        && *style.grid_auto_rows() == TrackSize::Auto
        && is_fixed(&style.row_gap())
        && style.padding().iter().all(is_fixed)
}

const KNOWN_OWN: u8 = 1;
const KNOWN_OUTER: u8 = 2;

fn memo_get(memo: &[u8], id: BoxId, known: u8) -> Option<bool> {
    let bits = *memo.get(id.index() as usize)?;
    (bits & known != 0).then(|| bits & (known << 2) != 0)
}

fn memo_put(memo: &mut Vec<u8>, id: BoxId, known: u8, answer: bool) {
    let index = id.index() as usize;
    if memo.len() <= index {
        memo.resize(index + 1, 0);
    }
    let bits = &mut memo[index];
    *bits = (*bits & !(known | (known << 2))) | known | if answer { known << 2 } else { 0 };
}

impl LayoutCtx<'_> {
    /// Whether the room below a box can change its layout. Lines of vertical text are as long as
    /// that, and in quirks mode heights go through any box.
    pub(crate) fn reads_free_height(&self, space: &ConstraintSpace) -> bool {
        space.quirks_mode || self.boxes.has_vertical_text()
    }

    /// Whether the box looks different if a container gives it the height that it has anyway. Only
    /// blocks and simple flex containers are known not to.
    pub(crate) fn reads_own_height(&self, id: BoxId, space: &ConstraintSpace) -> bool {
        if self.reads_free_height(space) {
            return true;
        }
        let mut memo = self.height_memo.take();
        let answer = self.reads_own_height_impl(id, &mut memo);
        self.height_memo.replace(memo);
        answer
    }

    fn reads_own_height_impl(&self, id: BoxId, memo: &mut Vec<u8>) -> bool {
        #[cfg(test)]
        {
            if ALWAYS_NOTICED.get() {
                return true;
            }
        }
        if let Some(answer) = memo_get(memo, id, KNOWN_OWN) {
            return answer;
        }
        #[cfg(test)]
        MEMO_MISSES.set(MEMO_MISSES.get() + 1);
        let answer = self.reads_own_height_box(id, memo);
        memo_put(memo, id, KNOWN_OWN, answer);
        answer
    }

    fn reads_own_height_box(&self, id: BoxId, memo: &mut Vec<u8>) -> bool {
        let Some(node) = self.boxes.get(id) else {
            return true;
        };
        let style = self.boxes.style_by_id(node.style_id);
        if follows_container(style) || style.aspect_ratio().is_some() {
            return true;
        }
        let mut children = self.boxes.children(id);
        match node.kind {
            BoxKind::Block | BoxKind::AnonymousBlock => {
                style.is_multicol()
                    || self.is_fieldset(node.node_id)
                    || children.any(|child| {
                        !self.is_placed(child) && self.reads_outer_height_impl(child, memo)
                    })
            }
            BoxKind::Flex => {
                let is_column = matches!(
                    style.flex_direction(),
                    FlexDirection::Column | FlexDirection::ColumnReverse
                );
                style.flex_wrap() != FlexWrap::NoWrap
                    || !is_fixed(&style.row_gap())
                    || children.any(|child| self.reads_height_as_item(child, is_column, memo))
            }
            BoxKind::Grid => {
                !has_plain_rows(style)
                    || children.any(|child| {
                        !self.is_placed(child) && self.reads_outer_height_impl(child, memo)
                    })
            }
            _ => true,
        }
    }

    /// Whether the box can be given a taller height without moving what is in it.
    pub(super) fn stretches_blank(&self, id: BoxId, space: &ConstraintSpace) -> bool {
        let Some(node) = self.boxes.get(id) else {
            return false;
        };
        let style = self.boxes.style_by_id(node.style_id);
        matches!(
            node.kind,
            BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::InlineBlock
        ) && style.align_content() == AlignValue::Normal
            && !style.has_transform()
            && !(style.is_abs_cb() && self.has_placed_descendant(id))
            && !self.reads_own_height(id, space)
    }

    /// Whether any descendant is taken out of flow, so that the box's height positions it.
    fn has_placed_descendant(&self, id: BoxId) -> bool {
        let mut stack: Vec<BoxId> = self.boxes.children(id).collect();
        while let Some(child) = stack.pop() {
            if self.is_placed(child) {
                return true;
            }
            stack.extend(self.boxes.children(child));
        }
        false
    }

    /// Whether an item notices that its flex container got a height. A row then measures its items
    /// with that height, and a column gives each of them one.
    fn reads_height_as_item(&self, id: BoxId, is_column: bool, memo: &mut Vec<u8>) -> bool {
        let Some(node) = self.boxes.get(id) else {
            return true;
        };
        let basis = self.boxes.style_by_id(node.style_id).flex_basis();
        let reads_own = match node.kind {
            BoxKind::Block | BoxKind::AnonymousBlock | BoxKind::Flex => {
                self.reads_own_height_impl(id, memo)
            }
            _ => is_column,
        };
        reads_own || (is_column && basis.has_percentage()) || self.reads_outer_height_impl(id, memo)
    }

    fn reads_outer_height_impl(&self, id: BoxId, memo: &mut Vec<u8>) -> bool {
        if let Some(answer) = memo_get(memo, id, KNOWN_OUTER) {
            return answer;
        }
        let answer = self.reads_outer_height_box(id, memo);
        memo_put(memo, id, KNOWN_OUTER, answer);
        answer
    }

    fn reads_outer_height_box(&self, id: BoxId, memo: &mut Vec<u8>) -> bool {
        let Some(node) = self.boxes.get(id) else {
            return true;
        };
        let style = self.boxes.style_by_id(node.style_id);
        let is_offset = style.position == PositionKind::Relative
            && (style.inset()[0].has_percentage() || style.inset()[2].has_percentage());
        match node.kind {
            BoxKind::Text => false,
            _ if follows_container(style) || is_offset => true,
            BoxKind::Block | BoxKind::InlineBlock | BoxKind::Replaced => false,
            BoxKind::Ruby => true,
            BoxKind::Grid if !has_plain_rows(style) => true,
            _ => self
                .boxes
                .children(id)
                .any(|child| self.reads_outer_height_impl(child, memo)),
        }
    }

    /// About how many boxes there are in a box. They get their numbers from the inside out, so this
    /// takes no walk through all of them.
    pub(super) fn boxes_inside(&self, id: BoxId) -> u32 {
        let first_child = |&id: &BoxId| self.boxes.get(id)?.first_child;
        let innermost = std::iter::successors(Some(id), first_child).last();
        innermost.map_or(0, |innermost| id.index().saturating_sub(innermost.index()))
    }

    fn is_placed(&self, id: BoxId) -> bool {
        let position = |node: &BoxNode| self.boxes.style_by_id(node.style_id).position;
        let position = self.boxes.get(id).map(position);
        matches!(position, Some(PositionKind::Absolute | PositionKind::Fixed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::PhysicalRect;
    use crate::LayoutEngine;
    use wave_dom::Document;
    use wave_text::TextContext;

    fn layout_html(html: &str) -> (Document, LayoutEngine) {
        let mut doc = Document::from_html(html);
        doc.resolve_styles();
        let mut engine = LayoutEngine::new();
        engine.layout_document(&doc, &mut TextContext::new());
        (doc, engine)
    }

    fn rect_of(doc: &Document, engine: &LayoutEngine, id: &str) -> PhysicalRect {
        let selector = format!("#{id}");
        let node = doc
            .query_selector(doc.root(), &selector)
            .expect("selector")
            .expect("node");
        engine.bounding_client_rect(node).expect("rect")
    }

    fn rect_in(html: &str, id: &str) -> PhysicalRect {
        let (doc, engine) = layout_html(html);
        rect_of(&doc, &engine, id)
    }

    fn close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 0.01,
            "expected {expected}, got {actual}"
        );
    }

    const GRID: &str = "<!doctype html><style>body{margin:0}</style>\
        <div style=\"display:grid;grid-template-columns:100px 100px\">";

    #[test]
    fn stretched_item_relays_absolute_descendant() {
        let html = format!("{GRID}<div style=\"height:100px\"></div><div style=\"position:relative\"><div style=\"height:20px\"></div><div id=a style=\"position:absolute;bottom:0;height:10px;width:5px\"></div></div></div>");
        close(rect_in(&html, "a").y, 90.0);
    }

    #[test]
    fn stretched_item_relays_align_content_center() {
        let html = format!("{GRID}<div style=\"height:100px\"></div><div style=\"align-content:center\"><div id=child style=\"height:20px\"></div></div></div>");
        close(rect_in(&html, "child").y, 40.0);
    }

    #[test]
    fn stretched_item_relays_percentage_transform() {
        let html = format!("{GRID}<div style=\"height:200px\"></div><div id=item style=\"transform:translateY(50%)\"></div></div>");
        let rect = rect_in(&html, "item");
        close(rect.y, 100.0);
        close(rect.height, 200.0);
    }

    #[test]
    fn plain_stretched_item_keeps_its_row() {
        let html = format!("{GRID}<div style=\"height:100px\"></div><div id=item></div></div>");
        let rect = rect_in(&html, "item");
        close(rect.y, 0.0);
        close(rect.height, 100.0);
    }

    #[test]
    fn nested_flex_uses_the_height_memo() {
        let mut body = String::new();
        for level in 0..200 {
            body.push_str("<div style=\"display:flex\">");
            for leaf in 0..10 {
                let id = if level == 0 && leaf == 0 {
                    " id=leaf"
                } else {
                    ""
                };
                body.push_str(&format!("<div{id} style=\"width:10px;height:10px\"></div>"));
            }
        }
        body.push_str(&"</div>".repeat(200));
        let html = format!("<!doctype html><style>body{{margin:0}}</style><body>{body}</body>");
        MEMO_MISSES.set(0);
        let (doc, engine) = layout_html(&html);
        let misses = MEMO_MISSES.get();
        let leaf = rect_of(&doc, &engine, "leaf");
        close(leaf.y, 0.0);
        close(leaf.height, 10.0);
        assert!(misses <= 20_000, "memo misses: {misses}");
    }
}
