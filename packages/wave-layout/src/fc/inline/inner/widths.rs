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
    if let Err(reason) = quick::ensure_style(
        quick,
        boxes,
        style_addr,
        |boxes| quick::block_style_id(boxes, style),
        &text.fonts,
        quick::R_BLOCK_STYLE,
    ) {
        quick.fail(doc, nodes, reason);
        return None;
    }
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
    let outcome = (|| -> Result<u64, u8> {
        let bytes = quick::collect_events(quick, text, boxes, &walk, &mut flow, &mut events)?;
        quick::segment_events(quick, text, boxes, &flow, &events, &mut breaks)?;
        Ok(bytes)
    })();
    quick.flow = flow;
    quick.events = events;
    quick.breaks = breaks;
    let bytes = match outcome {
        Ok(bytes) => bytes,
        Err(reason) => {
            quick.fail(doc, nodes, reason);
            return None;
        }
    };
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
    let prewrap = style.white_space == WhiteSpaceMode::PreWrap;
    let (mut min, mut max) = (0.0f32, 0.0f32);
    let (mut segment, mut line) = (0.0f32, indent);
    let (mut trailing, mut kept) = (0.0f32, 0.0f32);
    let mut first = true;
    for item in &quick.items {
        if item.kind == Kind::Break {
            min = min.max((segment + if first { indent } else { 0.0 } - trailing - kept).max(0.0));
            (segment, kept) = (0.0, 0.0);
            max = max.max((line - trailing).max(0.0));
            (line, trailing) = (0.0, 0.0);
            first = false;
            continue;
        }
        let width = if item.kind == Kind::Text {
            (line + item.width) - line
        } else {
            item.width
        };
        line += width;
        segment += width;
        if item.kind != Kind::Text {
            continue;
        }
        let kept_space = if prewrap { item.trailing } else { 0.0 };
        trailing = item.trailing;
        let before = if width > 0.0 && kept_space >= width {
            kept
        } else {
            0.0
        };
        kept = before + kept_space;
        if kept > 0.0 {
            trailing = 0.0;
        }
        if item.break_after {
            min = min.max((segment + if first { indent } else { 0.0 } - trailing - kept).max(0.0));
            (segment, kept) = (0.0, 0.0);
            first = false;
        }
    }
    min = min.max((segment + if first { indent } else { 0.0 } - trailing - kept).max(0.0));
    let line = (line - trailing).max(0.0);
    let max = max.max(line).max(min);
    Some(IntrinsicSizes {
        min_content: ceil_to_layout_unit(min),
        max_content: ceil_to_layout_unit(max),
    })
}
