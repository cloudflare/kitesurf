// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Min-content and max-content widths of one paragraph from the items of the quick path.

use wave_text::TextContext;

use super::*;
use super::quick::{self, Kind, Para, Quick};

/// Measure the content widths of a paragraph. `None` means the quick path refused it.
pub(super) fn widths(
    quick: &mut Quick,
    text: &mut TextContext,
    boxes: &mut BoxTree,
    para: Para<'_>,
) -> Option<IntrinsicSizes> {
    let Para {
        doc,
        style,
        style_addr,
        text_style,
        nodes,
        inline,
    } = para;
    let block_qs = match quick::ensure_style(
        quick,
        boxes,
        style_addr,
        |boxes| quick::block_style_id(boxes, style),
        &text.fonts,
        quick::R_BLOCK_STYLE,
    ) {
        Ok(index) => index,
        Err(reason) => {
            quick.fail(doc, nodes, reason);
            return None;
        }
    };
    let text_qs = match quick::ensure_style(
        quick,
        boxes,
        style_addr | 1,
        |_| text_style,
        &text.fonts,
        quick::R_INLINE_STYLE,
    ) {
        Ok(index) => index,
        Err(reason) => {
            quick.fail(doc, nodes, reason);
            return None;
        }
    };
    let mut flow = std::mem::take(&mut quick.flow);
    let mut events = std::mem::take(&mut quick.events);
    let mut breaks = std::mem::take(&mut quick.breaks);
    let walk = quick::Walk {
        doc,
        nodes,
        text_style,
        text_qs,
        inline,
    };
    let collected = quick::collect_events(quick, text, boxes, &walk, &mut flow, &mut events);
    let bytes = match collected {
        Ok(bytes) => bytes,
        Err(reason) => {
            quick.flow = flow;
            quick.events = events;
            quick.breaks = breaks;
            quick.fail(doc, nodes, reason);
            return None;
        }
    };
    if let Err(reason) = quick::segment_events(quick, text, boxes, &flow, &events, &mut breaks) {
        quick.flow = flow;
        quick.events = events;
        quick.breaks = breaks;
        quick.fail(doc, nodes, reason);
        return None;
    }
    quick.flow = flow;
    quick.events = events;
    quick.breaks = breaks;
    let _ = block_qs;
    if matches!(style.overflow_wrap, OverflowWrap::BreakWord)
        && quick
            .items
            .iter()
            .any(|item| item.kind == Kind::Text && item.width > inline)
    {
        quick.fail(doc, nodes, quick::R_OVERFLOW);
        return None;
    }
    quick.quick_paragraphs += 1;
    quick.quick_bytes += bytes;
    let indent = match style.text_indent {
        LengthPct::Px(px) => px,
        _ => 0.0,
    };
    let wrap = style.white_space.allows_wrap();
    let mut min = 0.0f32;
    let mut segment = 0.0f32;
    let mut line = indent;
    let mut trailing = 0.0f32;
    let mut first = true;
    for item in &quick.items {
        let width = item.width;
        line += width;
        segment += width;
        if item.kind == Kind::Text {
            trailing = item.trailing;
        }
        if wrap && item.break_after {
            min = min.max((segment + if first { indent } else { 0.0 } - trailing).max(0.0));
            segment = 0.0;
            first = false;
        }
    }
    min = min.max((segment + if first { indent } else { 0.0 } - trailing).max(0.0));
    let line = (line - trailing).max(0.0);
    let max = line.max(min);
    Some(IntrinsicSizes {
        min_content: ceil_to_layout_unit(min),
        max_content: ceil_to_layout_unit(max),
    })
}
