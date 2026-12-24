// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `element.style` for the page's scripts. It works on the declarations that the cascade reads, so
//! the page keeps no copy and a write parses one value.

use style::context::QuirksMode;
use style::font_face::DescriptorId;
use style::properties::declaration_block::{parse_style_attribute, Importance};
use style::properties::{LonghandId, PropertyDeclarationBlock, PropertyId, ShorthandId};
use style::stylesheets::{CssRuleType, UrlExtraData};
use wasm_bindgen::prelude::*;

use super::cssom::{
    cssom_property_name, guarded, parser_context, property_allowed_in_rule, with_property,
    without_property,
};
use crate::DomHandle;

/// The kinds of rule that know a name, as bits. An element's style takes what a style rule does.
/// The shim has the same constants.
const IN_STYLE_RULE: u32 = 1;
const IN_PAGE_RULE: u32 = 2;
const IN_FONT_FACE_RULE: u32 = 4;

fn property_id(name: &str, url_data: &UrlExtraData) -> Option<PropertyId> {
    PropertyId::parse(name, &parser_context(url_data, CssRuleType::Style)).ok()
}

fn value_of(block: &PropertyDeclarationBlock, id: &PropertyId) -> String {
    let mut value = String::new();
    let _ = block.property_value_to_css(id, &mut value);
    if value.is_empty() && matches!(id.as_shorthand(), Ok(ShorthandId::Grid)) {
        value = grid_shorthand(block);
    }
    value
}

/// The grid shorthand serializer drops a track list that holds a repeat, so compose it from the
/// longhands in the same grammar.
fn grid_shorthand(block: &PropertyDeclarationBlock) -> String {
    let longhand = |id: LonghandId| {
        let mut text = String::new();
        let _ = block.property_value_to_css(&PropertyId::NonCustom(id.into()), &mut text);
        text
    };
    let [rows, cols, areas, auto_rows, auto_cols, flow] = [
        LonghandId::GridTemplateRows,
        LonghandId::GridTemplateColumns,
        LonghandId::GridTemplateAreas,
        LonghandId::GridAutoRows,
        LonghandId::GridAutoColumns,
        LonghandId::GridAutoFlow,
    ]
    .map(longhand);
    if rows.is_empty()
        || cols.is_empty()
        || areas.is_empty()
        || auto_rows.is_empty()
        || auto_cols.is_empty()
        || flow.is_empty()
        || areas != "none"
    {
        return String::new();
    }
    let dense = if flow
        .split_whitespace()
        .any(|w| w.eq_ignore_ascii_case("dense"))
    {
        " dense"
    } else {
        ""
    };
    if flow
        .split_whitespace()
        .any(|w| w.eq_ignore_ascii_case("column"))
    {
        if auto_rows != "auto" || cols != "none" {
            return String::new();
        }
        let auto = if auto_cols == "auto" {
            String::new()
        } else {
            format!(" {auto_cols}")
        };
        format!("{rows} / auto-flow{dense}{auto}")
    } else {
        if auto_cols != "auto" || rows != "none" {
            return String::new();
        }
        let auto = if auto_rows == "auto" {
            String::new()
        } else {
            format!(" {auto_rows}")
        };
        format!("auto-flow{dense}{auto} / {cols}")
    }
}

impl DomHandle {
    fn read_inline_style<R: Default>(
        &self,
        node_id: u32,
        read: impl FnOnce(&PropertyDeclarationBlock) -> R,
    ) -> R {
        let Some(node) = self.resolve_node_id(node_id) else {
            return R::default();
        };
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return R::default();
        };
        let found = doc.read_inline_style(node, |block| guarded(|| read(block)));
        found.unwrap_or_default()
    }

    /// What `setAttribute` does for a new value of `style`, given the declarations it stands for.
    /// The rest of that call is for links and images, whose attributes have other names.
    fn change_inline_style(
        &self,
        node_id: u32,
        change: impl FnOnce(
            &PropertyDeclarationBlock,
            &UrlExtraData,
        ) -> Option<PropertyDeclarationBlock>,
    ) -> bool {
        let Some(node) = self.resolve_node_id(node_id) else {
            return false;
        };
        let Ok(mut doc) = self.doc.try_borrow_mut() else {
            return false;
        };
        let changed =
            doc.change_inline_style(node, |block, url_data| guarded(|| change(block, url_data)));
        if changed {
            doc.note_svg_change(node);
            self.layout_dirty.set(true);
        }
        changed
    }

    fn inline_property_id(&self, name: &str) -> Option<PropertyId> {
        let doc = self.doc.try_borrow().ok()?;
        property_id(name, doc.url_extra_data())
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
        self.read_inline_style(node_id, |block| {
            let mut text = String::new();
            let _ = block.to_css(&mut text);
            text
        })
    }

    /// The number of declarations. A shorthand counts as its longhands, because the block keeps no
    /// record of how they came in.
    #[wasm_bindgen(js_name = "inlineStyleLength")]
    pub fn inline_style_length(&self, node_id: u32) -> u32 {
        self.read_inline_style(node_id, |block| {
            u32::try_from(block.declarations().len()).unwrap_or(u32::MAX)
        })
    }

    /// The name of the declaration at `index`, or an empty string past the end, which is what CSSOM
    /// wants for it.
    #[wasm_bindgen(js_name = "inlineStyleItem")]
    pub fn inline_style_item(&self, node_id: u32, index: u32) -> String {
        self.read_inline_style(node_id, |block| {
            let declaration = block.declarations().get(index as usize)?;
            let id = declaration.id();
            Some(match id.as_longhand() {
                Some(longhand) => cssom_property_name(longhand).to_owned(),
                None => id.name().into_owned(),
            })
        })
        .unwrap_or_default()
    }

    #[wasm_bindgen(js_name = "inlineStyleValue")]
    pub fn inline_style_value(&self, node_id: u32, name: &str) -> String {
        let Some(id) = self.inline_property_id(name) else {
            return String::new();
        };
        self.read_inline_style(node_id, |block| value_of(block, &id))
    }

    #[wasm_bindgen(js_name = "inlineStyleIsImportant")]
    pub fn inline_style_is_important(&self, node_id: u32, name: &str) -> bool {
        let Some(id) = self.inline_property_id(name) else {
            return false;
        };
        self.read_inline_style(node_id, |block| block.property_priority(&id).important())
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
        let importance = if important {
            Importance::Important
        } else {
            Importance::Normal
        };
        self.change_inline_style(node_id, |block, url_data| {
            let id = property_id(name, url_data)?;
            with_property(block, id, value, importance, url_data, CssRuleType::Style)
        })
    }

    /// Remove one property, a shorthand with all its longhands. Returns the value it had, or
    /// nothing if there was none to remove.
    #[wasm_bindgen(js_name = "removeInlineStyleProperty")]
    pub fn remove_inline_style_property(&self, node_id: u32, name: &str) -> Option<String> {
        let mut old = String::new();
        let removed = self.change_inline_style(node_id, |block, url_data| {
            let id = property_id(name, url_data)?;
            old = value_of(block, &id);
            without_property(block, &id)
        });
        removed.then_some(old)
    }

    /// Replace all declarations, as `cssText` does. The attribute gets the text of what was valid,
    /// and it counts as changed even by the same text.
    #[wasm_bindgen(js_name = "setInlineStyleText")]
    pub fn set_inline_style_text(&self, node_id: u32, text: &str) -> bool {
        self.change_inline_style(node_id, |_, url_data| {
            let quirks = QuirksMode::NoQuirks;
            Some(parse_style_attribute(
                text,
                url_data,
                None,
                quirks,
                CssRuleType::Style,
            ))
        })
    }
}
