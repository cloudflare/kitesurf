// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Form-control state, focus, and the DOM selection.

use html5ever::local_name;
use wasm_bindgen::prelude::*;
use wave_dom::element::{CaretHint, FormControlState};
use wave_dom::{Damage, NodeId};
use wave_layout::field_text::{Step, Unit, Way};

use crate::paint::damage::DamageArea;
use crate::layout::hit_test::viewport_point;
use crate::wave_doc::WaveDoc;
use crate::DomHandle;

/// Converts a JS UTF-16 code unit offset into a UTF-8 byte offset, clamped to `value`.
fn utf16_offset_to_byte(value: &str, offset: usize) -> usize {
    if value.is_ascii() {
        return offset.min(value.len());
    }
    let mut units = 0;
    for (index, ch) in value.char_indices() {
        if units >= offset {
            return index;
        }
        units += ch.len_utf16();
        if units > offset {
            return index;
        }
    }
    value.len()
}

/// Scroll the field that lost the focus back to its start. A page without a style for the focus
/// has no other damage that would paint the field again.
fn leave_field(doc: &mut WaveDoc, field: Option<NodeId>) {
    let moved = field.filter(|&field| doc.layout.rewind_field(field));
    if let Some(field) = moved {
        doc.repaint_scrolled_field(field);
    }
}

/// The byte of a UTF-16 offset in the live value of a text field. A field that nobody has touched
/// gets its live value here, or the offset would count in no text at all.
fn value_byte(doc: &mut WaveDoc, field: NodeId, offset: usize) -> usize {
    match doc.ensure_form_control_state(field) {
        Some(FormControlState::TextInput { value, .. })
        | Some(FormControlState::TextArea { value, .. }) => utf16_offset_to_byte(value, offset),
        _ => offset,
    }
}

fn keep_hint(doc: &mut WaveDoc, field: NodeId, caret: usize, hint: CaretHint) {
    let caret = value_byte(doc, field, caret);
    doc.keep_caret_hint(field, caret, hint);
}

/// The selection can span any number of lines, and no list of nodes names them. Without this,
/// damage to anything else would hide that they changed.
fn repaint_selection(doc: &mut WaveDoc) {
    doc.moved_ink = DamageArea::WholePage;
}

#[wasm_bindgen]
impl DomHandle {
    /// Update live checkedness and restyle the input and parent for `:checked` siblings.
    /// The `checked` attribute is `defaultChecked` and stays untouched; rebuilt paint documents
    /// serialize live checkedness instead. Returns false for stale or non-checkable IDs.
    #[wasm_bindgen(js_name = "setCheckboxChecked")]
    pub fn set_checkbox_checked(&self, node_id: u32, checked: bool) -> bool {
        let Some(nid) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        let changed = doc.set_checkbox_checked(nid, checked);
        drop(doc);
        if changed {
            self.layout_dirty.set(true);
        }
        changed
    }

    #[wasm_bindgen(js_name = "setInputText")]
    pub fn set_input_text(&self, node_id: u32, value: &str) -> bool {
        let Some(nid) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        let is_range = doc.element(nid).is_some_and(|el| {
            el.local_name == local_name!("input")
                && doc
                    .attr(nid, &local_name!("type"))
                    .is_some_and(|raw| raw.trim().eq_ignore_ascii_case("range"))
        });
        if is_range {
            let Ok(parsed) = value.parse::<f64>() else {
                return false;
            };
            if !parsed.is_finite() {
                return false;
            }
            let changed = doc.set_range_input_value(nid, parsed);
            drop(doc);
            if changed {
                self.layout_dirty.set(true);
            }
            return changed;
        }
        let changed = doc.set_text_input_value(nid, value);
        drop(doc);
        if changed {
            self.layout_dirty.set(true);
        }
        changed
    }

    /// Select the text of a field between two UTF-16 offsets. The caret is at the second one, which
    /// is the smaller one if the user selected backwards.
    #[wasm_bindgen(js_name = "setInputSelection")]
    pub fn set_input_selection(&self, node_id: u32, anchor: u32, caret: u32) -> bool {
        let Some(nid) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        let [anchor, caret] = [anchor, caret].map(|end| value_byte(&mut doc, nid, end as usize));
        let changed = doc.set_text_input_selection(nid, anchor, caret);
        drop(doc);
        if changed {
            self.layout_dirty.set(true);
        }
        changed
    }

    /// Scroll the focused text field to its caret, after the user moved it or came back to it. This
    /// waits for the next layout, as automation can type many letters between two frames.
    #[wasm_bindgen(js_name = "revealCaret")]
    pub fn reveal_caret(&self, node_id: u32) {
        let Some(node) = self.resolve_node_id(node_id) else {
            return;
        };
        if let Ok(mut doc) = self.doc.try_borrow_mut() {
            doc.field_to_reveal = Some(node);
            self.layout_dirty.set(true);
        }
    }

    /// What a click at a document point selects in a text field, as two UTF-16 offsets. The point
    /// can be outside the field, because a drag goes on there.
    #[wasm_bindgen(js_name = "fieldRangeAt")]
    pub fn field_range_at(&self, node_id: u32, x: f32, y: f32, unit: &str) -> Option<Vec<u32>> {
        let node = self.resolve_node_id(node_id)?;
        let unit = Unit::from_name(unit)?;
        self.ensure_layout();
        let mut doc = self.doc.try_borrow_mut().ok()?;
        let point = viewport_point(&doc, x, y);
        let WaveDoc {
            dom, layout, text, ..
        } = &mut *doc;
        let clicked = layout.field_range_at(dom, text, node, point, unit);
        let (range, hint) = clicked?;
        keep_hint(&mut doc, node, range.end, hint);
        Some(vec![range.start as u32, range.end as u32])
    }

    /// The UTF-16 offset that a key moves the caret of a text field to, or deletes up to. The page
    /// script sets the selection, because it has the events for it.
    #[wasm_bindgen(js_name = "movedFieldCaret")]
    pub fn moved_field_caret(
        &self,
        node_id: u32,
        unit: &str,
        way: &str,
        is_extending: bool,
    ) -> Option<u32> {
        let node = self.resolve_node_id(node_id)?;
        let step = Step {
            unit: Unit::from_name(unit)?,
            way: Way::from_name(way)?,
            extends: is_extending,
        };
        self.ensure_layout();
        let mut doc = self.doc.try_borrow_mut().ok()?;
        let WaveDoc {
            dom, layout, text, ..
        } = &mut *doc;
        let (caret, hint) = layout.moved_field_caret(dom, text, node, step)?;
        keep_hint(&mut doc, node, caret, hint);
        Some(caret as u32)
    }

    #[wasm_bindgen(js_name = "setFocus")]
    pub fn set_focus(&self, node_id: u32) -> bool {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        if doc.links(node_id).is_none() {
            return false;
        }
        let before = doc.get_focussed_node_id();
        let changed = doc.set_focus_to(node_id);
        if changed {
            leave_field(&mut doc, before);
        }
        let auto_changed = doc.layout.set_auto_focus(Some(node_id));
        if auto_changed {
            doc.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
        drop(doc);
        if changed || auto_changed {
            self.layout_dirty.set(true);
        }
        changed
    }

    #[wasm_bindgen(js_name = "getFocusedNodeId")]
    pub fn get_focused_node_id(&self) -> i32 {
        let doc = match self.doc.try_borrow() {
            Ok(d) => d,
            Err(_) => return -1,
        };
        match doc.get_focussed_node_id() {
            Some(id) => self.external_node_id_i32(id),
            None => -1,
        }
    }

    #[wasm_bindgen(js_name = "clearFocus")]
    pub fn clear_focus(&self) {
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return,
        };
        let before = doc.get_focussed_node_id();
        let had_focus = before.is_some();
        doc.clear_focus();
        leave_field(&mut doc, before);
        let auto_changed = doc.layout.set_auto_focus(None);
        if auto_changed {
            doc.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        }
        drop(doc);
        if had_focus || auto_changed {
            self.layout_dirty.set(true);
        }
    }

    #[wasm_bindgen(js_name = "setDomSelection")]
    pub fn set_dom_selection(
        &self,
        anchor_id: u32,
        anchor_offset: u32,
        focus_id: u32,
        focus_offset: u32,
    ) -> bool {
        let (Some(anchor_id), Some(focus_id)) = (
            self.resolve_node_id(anchor_id),
            self.resolve_node_id(focus_id),
        ) else {
            return false;
        };
        self.ensure_layout();
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        let (anchor_offset, focus_offset) = (anchor_offset as usize, focus_offset as usize);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            repaint_selection(&mut doc);
            doc.set_dom_selection(anchor_id, anchor_offset, focus_id, focus_offset)
        }));
        r.unwrap_or(false)
    }

    #[wasm_bindgen(js_name = "clearDomSelection")]
    pub fn clear_dom_selection(&self) {
        if let Ok(mut doc) = self.doc.try_borrow_mut() {
            if doc.text_selection().is_some() {
                repaint_selection(&mut doc);
            }
            doc.clear_text_selection();
        }
    }
}
