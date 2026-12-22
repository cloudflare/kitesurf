// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Form-control state, focus, and the DOM selection.

use html5ever::local_name;
use wasm_bindgen::prelude::*;
use wave_dom::element::FormControlState;
use wave_dom::{Damage, NodeId};

use crate::paint::damage::DamageArea;
use crate::wave_doc::WaveDoc;
use crate::DomHandle;

/// Converts a JS UTF-16 code unit offset into a UTF-8 byte offset, clamped to `value`.
fn utf16_offset_to_byte(value: &str, offset: usize) -> usize {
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
    let is_moved = field.is_some_and(|field| doc.layout.rewind_field(field));
    if is_moved {
        doc.mark_damage(Damage::PAINT);
    }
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

    #[wasm_bindgen(js_name = "setInputSelection")]
    pub fn set_input_selection(&self, node_id: u32, start: u32, end: u32) -> bool {
        let Some(nid) = self.resolve_node_id(node_id) else {
            return false;
        };
        let mut doc = match self.doc.try_borrow_mut() {
            Ok(d) => d,
            Err(_) => return false,
        };
        let (start, end) = match doc.form_control_state(nid) {
            Some(FormControlState::TextInput { value, .. })
            | Some(FormControlState::TextArea { value, .. }) => (
                utf16_offset_to_byte(value, start as usize),
                utf16_offset_to_byte(value, end as usize),
            ),
            _ => (start as usize, end as usize),
        };
        let changed = doc.set_text_input_selection(nid, start, end);
        drop(doc);
        if changed {
            self.layout_dirty.set(true);
        }
        changed
    }

    /// Keep the caret of a text field in view after the user edited it. The scroll waits for the
    /// next layout, because automation can type many letters between two frames.
    #[wasm_bindgen(js_name = "revealCaret")]
    pub fn reveal_caret(&self, node_id: u32) {
        let Some(node) = self.resolve_node_id(node_id) else {
            return;
        };
        if let Ok(mut doc) = self.doc.try_borrow_mut() {
            doc.edited_field = Some(node);
        }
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
        drop(doc);
        if changed {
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
        drop(doc);
        if had_focus {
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
        let anchor_offset = if doc.is_text_node(anchor_id) {
            doc.text(anchor_id).map_or(anchor_offset as usize, |text| {
                utf16_offset_to_byte(text, anchor_offset as usize)
            })
        } else {
            anchor_offset as usize
        };
        let focus_offset = if doc.is_text_node(focus_id) {
            doc.text(focus_id).map_or(focus_offset as usize, |text| {
                utf16_offset_to_byte(text, focus_offset as usize)
            })
        } else {
            focus_offset as usize
        };
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            doc.set_dom_selection(anchor_id, anchor_offset, focus_id, focus_offset)
        }));
        r.unwrap_or(false)
    }

    #[wasm_bindgen(js_name = "clearDomSelection")]
    pub fn clear_dom_selection(&self) {
        if let Ok(mut doc) = self.doc.try_borrow_mut() {
            // The selection can span any number of lines, and no list of nodes names them.
            // Without this, damage to anything else would hide that they changed.
            if doc.text_selection().is_some() {
                doc.moved_ink = DamageArea::WholePage;
            }
            doc.clear_text_selection();
        }
    }
}
