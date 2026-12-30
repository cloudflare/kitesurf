// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parses and serializes CSS for the page's JavaScript-facing style APIs.

use std::panic;

use sand::limits::StyleLimits;
use style::context::QuirksMode;
use style::parser::ParserContext;
use style::properties::declaration_block::{
    parse_one_declaration_into, Importance, SourcePropertyDeclarationUpdate,
};
use style::properties::{
    LonghandId, NonCustomPropertyId, PropertyDeclarationBlock, PropertyId,
    SourcePropertyDeclaration,
};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style_traits::ParsingMode;
use wasm_bindgen::prelude::*;

use crate::sand_style::declarations::{DeclarationStore, InlineProp};
use crate::sand_style::rules;

pub(super) fn guarded<R: Default>(f: impl FnOnce() -> R) -> R {
    panic::catch_unwind(panic::AssertUnwindSafe(f)).unwrap_or_default()
}

fn serialize_guarded<T: serde::Serialize>(
    panic_message: &str,
    parse: impl FnOnce() -> Result<T, String>,
) -> Result<JsValue, JsError> {
    let parsed = panic::catch_unwind(panic::AssertUnwindSafe(parse))
        .map_err(|_| JsError::new(panic_message))?
        .map_err(|error| JsError::new(&error))?;
    serde_wasm_bindgen::to_value(&parsed).map_err(|error| JsError::new(&error.to_string()))
}

/// The Stylo prefs are `wave-dom`'s; the host only adds its font metrics source.
pub(crate) fn init_style_prefs() {
    wave_dom::init_style_prefs();
    wave_dom::stylo_bridge::set_font_metrics_hook(crate::resources::fonts::stylo_font_metrics);
}

#[derive(serde::Serialize)]
struct CdpInlineProp {
    name: String,
    value: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    important: bool,
}

impl From<InlineProp> for CdpInlineProp {
    fn from(prop: InlineProp) -> Self {
        Self {
            name: prop.name,
            value: prop.value,
            important: prop.important,
        }
    }
}

pub(super) fn context_with_rule(
    url_data: &UrlExtraData,
    rule_type: Option<CssRuleType>,
) -> ParserContext<'_> {
    ParserContext::new(
        Origin::Author,
        url_data,
        rule_type,
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    )
}

#[wasm_bindgen]
pub fn ks_counter_style_rule(css: &str, field: &str, value: &str) -> Result<JsValue, JsError> {
    serialize_guarded("counter style parsing panicked", || {
        rules::counter_style_rule(css, field, value)
    })
}

#[wasm_bindgen]
pub fn ks_ua_stylesheet() -> String {
    wave_dom::ua_css::HTML_UA_CSS.to_string()
}

#[wasm_bindgen]
pub fn ks_canonicalize_page_selectors(prelude: &str) -> Option<String> {
    guarded(|| rules::ks_canonicalize_page_selectors(prelude))
}

/// The CSSOM name for a longhand, keeping `-webkit-line-clamp` for Stylo's
/// disabled longhand. `line-clamp` is behind a pref, so the style-attribute
/// parser drops it, while the `-webkit-line-clamp` legacy shorthand still parses;
/// naming the longhand by the shorthand keeps both forms round-trippable.
pub(crate) fn cssom_property_name(id: LonghandId) -> &'static str {
    if id == LonghandId::LineClamp && !PropertyId::NonCustom(id.into()).enabled_for_all_content() {
        return "-webkit-line-clamp";
    }
    NonCustomPropertyId::from(id).name()
}

#[wasm_bindgen]
pub fn ks_parse_inline_style(css: &str) -> Result<JsValue, JsError> {
    let props: Vec<CdpInlineProp> = guarded(|| {
        crate::sand_style::declarations::inline_style_props(css, &StyleLimits::default())
            .into_iter()
            .map(CdpInlineProp::from)
            .collect()
    });
    crate::json_js::to_js(&props)
}

#[wasm_bindgen]
#[derive(Clone)]
pub struct RuleStyleDeclarationStore {
    store: DeclarationStore,
}

impl RuleStyleDeclarationStore {
    fn panic_error() -> JsError {
        JsError::new("rule style declaration operation panicked")
    }

    fn with_rollback<R: Default>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let snapshot = self.clone();
        match panic::catch_unwind(panic::AssertUnwindSafe(|| f(self))) {
            Ok(value) => value,
            Err(_) => {
                *self = snapshot;
                R::default()
            }
        }
    }
}

#[wasm_bindgen]
impl RuleStyleDeclarationStore {
    #[wasm_bindgen(constructor)]
    pub fn new(context: &str, css_text: &str, base_url: &str) -> Result<Self, JsError> {
        panic::catch_unwind(panic::AssertUnwindSafe(|| {
            Self::new_inner(context, css_text, base_url)
        }))
        .map_err(|_| Self::panic_error())?
    }

    fn new_inner(context: &str, css_text: &str, base_url: &str) -> Result<Self, JsError> {
        url::Url::parse(base_url).map_err(|error| JsError::new(&error.to_string()))?;
        let store = DeclarationStore::new(context, css_text, StyleLimits::default())
            .ok_or_else(|| JsError::new("unknown rule declaration context"))?;
        Ok(Self { store })
    }

    #[wasm_bindgen(js_name = cssText)]
    pub fn css_text(&self) -> String {
        guarded(|| self.store.css_text())
    }

    #[wasm_bindgen(js_name = cascadeText)]
    pub fn cascade_text(&self) -> String {
        guarded(|| self.store.cascade_text())
    }

    #[wasm_bindgen(js_name = getPropertyValue)]
    pub fn get_property_value(&self, name: &str) -> String {
        guarded(|| self.store.get_property_value(name))
    }

    #[wasm_bindgen(js_name = getPropertyPriority)]
    pub fn get_property_priority(&self, name: &str) -> String {
        guarded(|| self.store.get_property_priority(name))
    }

    #[wasm_bindgen(js_name = setProperty)]
    pub fn set_property(&mut self, name: &str, value: &str, priority: &str) -> bool {
        self.with_rollback(|store| store.store.set_property(name, value, priority))
    }

    #[wasm_bindgen(js_name = hasProperty)]
    pub fn has_property(&self, name: &str) -> bool {
        guarded(|| self.store.has_property(name))
    }

    #[wasm_bindgen(js_name = removeProperty)]
    pub fn remove_property(&mut self, name: &str) -> String {
        self.with_rollback(|store| store.store.remove_property(name))
    }

    pub fn length(&self) -> u32 {
        guarded(|| self.store.length())
    }

    pub fn item(&self, index: u32) -> String {
        guarded(|| self.store.item(index).to_owned())
    }

    #[wasm_bindgen(js_name = setCssText)]
    pub fn set_css_text(&mut self, css_text: &str) {
        self.with_rollback(|store| store.store.set_css_text(css_text));
    }
}

pub(super) fn parser_context(url_data: &UrlExtraData, rule_type: CssRuleType) -> ParserContext<'_> {
    context_with_rule(url_data, Some(rule_type))
}

/// `block` with `value` for the property `id`, or nothing if that is invalid or changes nothing.
/// CSSOM parses the one value, so an `!important` in it is an error.
pub(super) fn parse_declaration(
    id: PropertyId,
    value: &str,
    url_data: &UrlExtraData,
    rule_type: CssRuleType,
) -> Option<SourcePropertyDeclaration> {
    let mut declarations = SourcePropertyDeclaration::default();
    parse_one_declaration_into(
        &mut declarations,
        id,
        value,
        Origin::Author,
        url_data,
        None,
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        rule_type,
    )
    .ok()?;
    Some(declarations)
}

pub(super) fn with_property(
    block: &PropertyDeclarationBlock,
    id: PropertyId,
    value: &str,
    importance: Importance,
    url_data: &UrlExtraData,
    rule_type: CssRuleType,
) -> Option<PropertyDeclarationBlock> {
    let mut declarations = parse_declaration(id, value, url_data, rule_type)?;
    let mut updates = SourcePropertyDeclarationUpdate::default();
    if !block.prepare_for_update(&declarations, importance, &mut updates) {
        return None;
    }
    let mut changed = block.clone();
    changed.update(declarations.drain(), importance, &mut updates);
    Some(changed)
}

/// `block` without the property `id`, or nothing if it is not there. A caller that gets nothing has
/// no change to announce.
pub(super) fn without_property(
    block: &PropertyDeclarationBlock,
    id: &PropertyId,
) -> Option<PropertyDeclarationBlock> {
    let first = block.first_declaration_to_remove(id)?;
    let mut changed = block.clone();
    changed.remove_property(id, first);
    Some(changed)
}

#[wasm_bindgen]
pub fn ks_parse_typed_style_value(property: &str, css_text: &str) -> Result<JsValue, JsError> {
    serialize_guarded("typed style value parsing panicked", || {
        rules::parse_typed_style_value(property, css_text)
    })
}

#[wasm_bindgen]
pub fn ks_parse_typed_numeric_value(css_text: &str) -> Result<JsValue, JsError> {
    serialize_guarded("typed numeric value parsing panicked", || {
        rules::parse_typed_numeric_value(css_text)
    })
}

#[wasm_bindgen]
pub fn ks_get_property_value(css: &str, property: &str) -> String {
    guarded(|| rules::ks_get_property_value(css, property))
}

#[wasm_bindgen]
pub fn ks_parse_stylesheet_structured(css: &str) -> Result<JsValue, JsError> {
    let sheet = guarded(|| rules::ks_parse_stylesheet_structured(css));
    crate::json_js::to_js(&sheet)
}
