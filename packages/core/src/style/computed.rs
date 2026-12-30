// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `getComputedStyle` wasm entry points, reading Sand styles.

use std::cell::{Ref, RefCell};

use sand::properties::{lookup_property, property_meta, PropertyId};
use wasm_bindgen::prelude::*;
use wave_dom::NodeId;

use crate::sand_style::computed::{
    computed_custom_property, computed_props, computed_pseudo_props, computed_style_overrides,
    computed_style_value, element_styles, CdpComputedProp,
};
use crate::style::cssom::guarded;
use crate::wave_doc::WaveDoc;
use crate::{DomHandle, LayoutMode};

/// Borrow the document for a computed style read, first unlocking an offscreen
/// `content-visibility: auto` subtree that holds `node` so the read sees real styles.
fn borrow_for_read(doc: &RefCell<WaveDoc>, node: Option<NodeId>) -> Option<Ref<'_, WaveDoc>> {
    let Some(node) = node else {
        return doc.try_borrow().ok();
    };
    if let Ok(mut inner) = doc.try_borrow_mut() {
        inner.ensure_subtree_styled(node);
        crate::layout::geometry::ensure_node_inline_shaped(&mut inner, node);
    }
    doc.try_borrow().ok()
}

type Props = Vec<CdpComputedProp>;

fn props_js(props: Option<Vec<CdpComputedProp>>) -> Result<JsValue, JsError> {
    match props {
        Some(props) => crate::json_js::to_js(&props),
        None => Ok(JsValue::NULL),
    }
}

/// C's `%.6g` value on its own, as the resolved-transform test pins it.
#[cfg(test)]
pub(crate) fn css_number_g6(v: f64) -> String {
    let mut out = String::new();
    wave_layout::sand_style::computed::push_number_g6(&mut out, v);
    out
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "computedStylePseudo")]
    pub fn computed_style_pseudo(&self, node_id: u32, pseudo: &str) -> Result<JsValue, JsError> {
        props_js(self.computed_pseudo_props(node_id, pseudo))
    }

    /// The pseudo-element's longhands, or an empty list when the pseudo does not
    /// exist. `None` while the document is borrowed.
    pub(crate) fn computed_pseudo_props(&self, node_id: u32, pseudo: &str) -> Option<Props> {
        if self.layout_mode.get() == LayoutMode::Off {
            return Some(Vec::new());
        }
        self.ensure_layout();
        let internal_id = self.resolve_node_id(node_id);
        let doc = borrow_for_read(&self.doc, internal_id)?;
        let result = guarded(|| {
            let Some(node) = internal_id else {
                return Vec::new();
            };
            computed_pseudo_props(&doc.dom, node, pseudo)
        });
        Some(result)
    }

    #[wasm_bindgen(js_name = "computedStyle")]
    pub fn computed_style(&self, node_id: u32) -> Result<JsValue, JsError> {
        props_js(self.computed_props(node_id))
    }

    /// Every longhand's `getComputedStyle` entry; `None` while the document is borrowed.
    pub(crate) fn computed_props(&self, node_id: u32) -> Option<Props> {
        if self.layout_mode.get() == LayoutMode::Off {
            return Some(Vec::new());
        }
        self.ensure_layout();
        let internal_id = self.resolve_node_id(node_id);
        let doc = borrow_for_read(&self.doc, internal_id)?;
        let result = guarded(|| {
            let Some(node) = internal_id else {
                return Vec::new();
            };
            let styles = doc.dom.styles();
            computed_props(&doc, node, &styles, self.sticky_resolved_insets(node))
        });
        Some(result)
    }

    // `--name`'s computed value with var() substituted, "" when unset. Scripts parseInt() CSS
    // variables read this way, and "" for a set one gave them NaN.
    fn computed_custom_property(&self, node_id: u32, name: &str) -> Option<String> {
        if name.is_empty() {
            return None;
        }
        self.ensure_style();
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = borrow_for_read(&self.doc, Some(internal_id))?;
        guarded(|| {
            let styles = doc.dom.styles();
            let style = element_styles(&doc.dom, internal_id)?;
            computed_custom_property(&styles.pool, style, name)
        })
    }

    #[wasm_bindgen(js_name = "computedStyleValue")]
    pub fn computed_style_value(&self, node_id: u32, name: &str) -> Option<String> {
        if self.layout_mode.get() == LayoutMode::Off {
            return None;
        }
        // computedStyle's bulk list holds longhands only, so a custom property answers here.
        if let Some(custom) = name.strip_prefix("--") {
            return self.computed_custom_property(node_id, custom);
        }
        let id = lookup_property(name)?;
        if id == PropertyId::Custom || property_meta(id).name() != name {
            return None;
        }
        if computed_style_overrides(id) {
            self.ensure_layout();
        } else {
            self.ensure_style();
        }
        let internal_id = self.resolve_node_id(node_id)?;
        let doc = borrow_for_read(&self.doc, Some(internal_id))?;
        guarded(|| {
            let styles = doc.dom.styles();
            computed_style_value(
                &doc,
                internal_id,
                &styles,
                name,
                self.sticky_resolved_insets(internal_id),
            )
        })
    }
}
