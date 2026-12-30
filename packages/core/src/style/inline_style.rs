// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `element.style` for the page's scripts. It works on Sand's declarations of the `style`
//! attribute, so the page keeps no copy and a write parses one value.

use sand::limits::StyleLimits;
use style::font_face::DescriptorId;
use style::properties::PropertyId;
use style::stylesheets::CssRuleType;
use wasm_bindgen::prelude::*;
use wave_dom::sand_inline::InlineStyle;

use super::cssom::{guarded, property_allowed_in_rule};
use crate::DomHandle;

/// The kinds of rule that know a name, as bits. An element's style takes what a style rule does.
/// The shim has the same constants.
const IN_STYLE_RULE: u32 = 1;
const IN_PAGE_RULE: u32 = 2;
const IN_FONT_FACE_RULE: u32 = 4;

impl DomHandle {
    fn read_inline_style<R: Default>(
        &self,
        node_id: u32,
        read: impl FnOnce(&InlineStyle) -> R,
    ) -> R {
        let Some(node) = self.resolve_node_id(node_id) else {
            return R::default();
        };
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return R::default();
        };
        let found = doc.read_inline_style(node, |style| guarded(|| read(style)));
        found.unwrap_or_default()
    }

    /// What `setAttribute` does for a new value of `style`, given the declarations it stands for.
    /// The rest of that call is for links and images, whose attributes have other names.
    fn change_inline_style(
        &self,
        node_id: u32,
        change: impl FnOnce(&mut InlineStyle) -> bool,
    ) -> bool {
        let Some(node) = self.resolve_node_id(node_id) else {
            return false;
        };
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return false;
        };
        let changed = doc.change_inline_style(node, |style| guarded(|| change(style)));
        if changed {
            doc.note_svg_change(node);
            self.layout_dirty.set(true);
        }
        changed
    }
}

#[wasm_bindgen]
impl DomHandle {
    /// Which style objects have `name` as a property. A script can use any other name for itself,
    /// and the shim asks once for each name.
    #[wasm_bindgen(js_name = "styleNameKinds")]
    pub fn style_name_kinds(&self, name: &str) -> u32 {
        let mut kinds = 0;
        if let Ok(id) = PropertyId::parse_enabled_for_all_content(name) {
            let is_in = |rule: CssRuleType| {
                id.allowed_in_rule(rule.into()) && property_allowed_in_rule(rule, &id)
            };
            for (rule, bit) in [
                (CssRuleType::Style, IN_STYLE_RULE),
                (CssRuleType::Page, IN_PAGE_RULE),
            ] {
                if is_in(rule) {
                    kinds |= bit;
                }
            }
        }
        if DescriptorId::from_ident(name).is_ok() {
            kinds |= IN_FONT_FACE_RULE;
        }
        kinds
    }

    #[wasm_bindgen(js_name = "inlineStyleText")]
    pub fn inline_style_text(&self, node_id: u32) -> String {
        let limits = StyleLimits::default();
        self.read_inline_style(node_id, |style| style.css_text(&limits))
    }

    /// The number of declarations. A shorthand counts as its longhands, because the block keeps no
    /// record of how they came in.
    #[wasm_bindgen(js_name = "inlineStyleLength")]
    pub fn inline_style_length(&self, node_id: u32) -> u32 {
        let limits = StyleLimits::default();
        self.read_inline_style(node_id, |style| {
            u32::try_from(style.len(&limits)).unwrap_or(u32::MAX)
        })
    }

    /// The name of the declaration at `index`, or an empty string past the end, which is what CSSOM
    /// wants for it.
    #[wasm_bindgen(js_name = "inlineStyleItem")]
    pub fn inline_style_item(&self, node_id: u32, index: u32) -> String {
        let limits = StyleLimits::default();
        self.read_inline_style(node_id, |style| style.item(index as usize, &limits))
            .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "inlineStyleValue")]
    pub fn inline_style_value(&self, node_id: u32, name: &str) -> String {
        let limits = StyleLimits::default();
        self.read_inline_style(node_id, |style| style.value(name, &limits))
            .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "inlineStyleIsImportant")]
    pub fn inline_style_is_important(&self, node_id: u32, name: &str) -> bool {
        let limits = StyleLimits::default();
        self.read_inline_style(node_id, |style| style.is_important(name, &limits))
    }

    /// Set one property. Returns whether that changed the attribute: an invalid value does not, nor
    /// does the value that is already there.
    #[wasm_bindgen(js_name = "setInlineStyleProperty")]
    pub fn set_inline_style_property(
        &self,
        node_id: u32,
        name: &str,
        value: &str,
        important: bool,
    ) -> bool {
        let limits = StyleLimits::default();
        self.change_inline_style(node_id, |style| style.set(name, value, important, &limits))
    }

    /// Remove one property, a shorthand with all its longhands. Returns the value it had, or
    /// nothing if there was none to remove.
    #[wasm_bindgen(js_name = "removeInlineStyleProperty")]
    pub fn remove_inline_style_property(&self, node_id: u32, name: &str) -> Option<String> {
        let limits = StyleLimits::default();
        let mut old = None;
        let removed = self.change_inline_style(node_id, |style| {
            old = style.remove(name, &limits);
            old.is_some()
        });
        removed.then_some(old.unwrap_or_default())
    }

    /// Replace all declarations, as `cssText` does. The attribute gets the text of what was valid,
    /// and it counts as changed even by the same text.
    #[wasm_bindgen(js_name = "setInlineStyleText")]
    pub fn set_inline_style_text(&self, node_id: u32, text: &str) -> bool {
        let limits = StyleLimits::default();
        self.change_inline_style(node_id, |style| {
            style.set_css_text(text, &limits);
            true
        })
    }
}
