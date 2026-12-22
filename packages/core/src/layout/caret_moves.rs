// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a page asks about carets: the rect of one, the text on its line, and where it goes from
//! there. A caret is a node and a UTF-16 offset, as the ends of a range are.

use std::panic;

use wasm_bindgen::prelude::*;
use wave_layout::query::{Caret, LinePart, LineStep};

use crate::layout::client_rects::range_rects;
use crate::layout::geometry::{ensure_node_inline_shaped, rect_from_viewport, Rect};
use crate::layout::scroll::page_scroll;
use crate::wave_doc::WaveDoc;
use crate::{DomHandle, LayoutMode};

pub(crate) fn caret_rect(doc: &mut WaveDoc, (node, offset): Caret) -> Option<Rect> {
    let WaveDoc {
        dom, layout, text, ..
    } = &mut *doc;
    if let Some(rect) = layout.field_caret_rect(dom, text, node, offset) {
        return Some(rect_from_viewport(rect, page_scroll(doc)));
    }
    let caret = (node, offset);
    range_rects(doc, caret, caret).into_iter().next()
}

pub(crate) fn text_on_line(doc: &mut WaveDoc, caret: Caret) -> Vec<LinePart> {
    ensure_node_inline_shaped(doc, caret.0);
    doc.layout.text_on_line(&doc.dom, caret)
}

pub(crate) fn caret_on_line_of(
    doc: &mut WaveDoc,
    caret: Caret,
    step: LineStep,
    goal: Option<f32>,
) -> Option<(Caret, f32)> {
    ensure_node_inline_shaped(doc, caret.0);
    let WaveDoc {
        dom, layout, text, ..
    } = doc;
    layout.caret_on_line_of(dom, text, caret, step, goal)
}

#[wasm_bindgen]
impl DomHandle {
    /// `x, y, width, height` of a caret in document coordinates. In a text field the offset counts
    /// in its value.
    #[wasm_bindgen(js_name = "caretRect")]
    pub fn caret_rect(&self, node_id: u32, offset: u32) -> Option<Vec<f32>> {
        let rect = self.with_caret(node_id, offset, |_, doc, caret| caret_rect(doc, caret))?;
        Some(vec![rect.x, rect.y, rect.width, rect.height])
    }

    /// `node, start, end, is right to left` for each piece of text on the line of a caret.
    /// The pieces are in the order that they have on the screen.
    #[wasm_bindgen(js_name = "caretLine")]
    pub fn caret_line(&self, node_id: u32, offset: u32) -> Option<Vec<u32>> {
        self.with_caret(node_id, offset, |dom, doc, caret| {
            let parts = text_on_line(doc, caret).into_iter();
            let numbers = parts.flat_map(|part| {
                let node = dom.external_node_id(part.node);
                let (start, end) = (part.start as u32, part.end as u32);
                [node, start, end, u32::from(part.is_rtl)]
            });
            Some(numbers.collect())
        })
    }

    /// `node, offset, goal` for the caret on the next line if `lines` is over 0, the previous one
    /// if it is under 0, or the same one. `goal` is a place along the line, and may be NaN.
    #[wasm_bindgen(js_name = "caretBeside")]
    pub fn caret_beside(
        &self,
        node_id: u32,
        offset: u32,
        lines: i32,
        goal: f32,
    ) -> Option<Vec<f64>> {
        let step = match lines {
            0 => LineStep::Same,
            1.. => LineStep::Next,
            _ => LineStep::Previous,
        };
        self.with_caret(node_id, offset, |dom, doc, caret| {
            let goal = goal.is_finite().then_some(goal);
            let ((node, offset), goal) = caret_on_line_of(doc, caret, step, goal)?;
            let node = f64::from(dom.external_node_id(node));
            Some(vec![node, offset as f64, f64::from(goal)])
        })
    }
}

impl DomHandle {
    fn with_caret<T>(
        &self,
        node_id: u32,
        offset: u32,
        read: impl FnOnce(&Self, &mut WaveDoc, Caret) -> Option<T>,
    ) -> Option<T> {
        if self.layout_mode.get() == LayoutMode::Off {
            return None;
        }
        self.ensure_layout();
        let caret = (self.resolve_node_id(node_id)?, offset as usize);
        let mut doc = self.doc.try_borrow_mut().ok()?;
        let read = panic::AssertUnwindSafe(|| read(self, &mut doc, caret));
        panic::catch_unwind(read).ok()?
    }
}
