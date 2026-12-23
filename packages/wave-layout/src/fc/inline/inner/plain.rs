// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Heights and baselines of lines that hold only text and inline elements, straight from the DOM.
//! It makes no boxes, no fragments and no glyphs.

use wave_dom::Document;
use wave_text::TextContext;

use super::*;
use crate::fragment::{FragmentTree, LayoutCache};

/// The lines of one paragraph, from the top of its first line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Lines {
    pub(crate) height: f32,
    pub(crate) count: u32,
    /// Tops and ascents of the first and the last line, apart so that sums keep their order.
    pub(crate) first: (f32, f32),
    pub(crate) last: (f32, f32),
}

/// Finds lines, and keeps what they share: styles, which stay valid as long as the document does
/// not change, and buffers.
pub(crate) struct LineFinder<'t> {
    text: &'t mut TextContext,
    /// Holds styles only.
    boxes: BoxTree,
    fragments: FragmentTree,
    cache: LayoutCache,
    scratch: Option<Box<InlineScratch>>,
}

impl<'t> LineFinder<'t> {
    pub(crate) fn new(text: &'t mut TextContext) -> Self {
        Self {
            text,
            boxes: BoxTree::new(),
            fragments: FragmentTree::new(),
            cache: LayoutCache::default(),
            scratch: None,
        }
    }

    /// Make the style of an inline element known by the address of its computed style.
    pub(crate) fn note_style(&mut self, address: usize, style: &BoxStyle) {
        if self.boxes.style_id_for_computed(address).is_none() {
            let id = self.boxes.push_style(style.clone());
            self.boxes.cache_computed_style(address, id);
        }
    }

    /// The style of text right in a block with the style `block`.
    pub(crate) fn text_style(&mut self, block: &BoxStyle) -> StyleId {
        let mut style = block.clone();
        style.display = DisplayMode::Inline;
        style.position = PositionKind::Static;
        style.float = FloatSide::None;
        style.vertical_align = VerticalAlign::Baseline;
        style.rare = None;
        self.boxes.push_style(style)
    }

    /// Lay out `nodes`, siblings in a horizontal left-to-right block with the style `style`.
    /// Nothing but text and `display: inline` may be in them, and no float beside them.
    pub(crate) fn find(
        &mut self,
        doc: &Document,
        style: &BoxStyle,
        text_style: StyleId,
        nodes: &[NodeId],
        inline: f32,
    ) -> Lines {
        let mut s = self.scratch.take().unwrap_or_else(new_inline_scratch);
        s.clear_for_pass();
        s.central_baseline = style.uses_central_baseline();
        let mut ctx = LayoutCtx::new(
            Some(doc),
            &self.boxes,
            self.text,
            &mut self.fragments,
            &mut self.cache,
        );
        s.dom_stack.extend(
            nodes
                .iter()
                .rev()
                .map(|&node| DomVisit::Enter(node, text_style, 0.0, 0.0, BaselineShift::default())),
        );
        let mode = WritingMode::HorizontalTb;
        collect_direct_dom(&mut ctx, doc, inline, None, mode, false, &mut s);
        shape_items(&mut ctx, &mut s, true, Some(inline), false, false);
        let end = make_plans(
            PlanInput {
                items: &s.items,
                parts_pool: &s.parts_pool,
                fonts: &ctx.text.fonts,
                style,
                inline,
                block_origin: 0.0,
                exclusion_inline_origin: 0.0,
                indent: style.text_indent.resolve_or_zero(Some(inline)),
                strut_height: strut_line_height(style, &ctx.text.fonts),
                first_line_style: None,
                wrap: style.white_space.allows_wrap(),
                quirks: false,
                para_base: &s.para_base,
                annotation_space: 0.0,
                track_ruby: false,
            },
            &mut s.floats,
            &mut ExclusionSpace::new(),
            &mut s.plans,
        );
        let mut lines = Lines {
            height: end.max(0.0),
            count: 0,
            first: (f32::NAN, f32::NAN),
            last: (f32::NAN, f32::NAN),
        };
        for plan in s.plans.iter().filter(|plan| plan.visible) {
            lines.height = lines.height.max(plan.block + plan.height);
            lines.last = (plan.block, plan.ascent);
            if lines.count == 0 {
                lines.first = lines.last;
            }
            lines.count += 1;
        }
        self.scratch = Some(s);
        lines
    }
}
