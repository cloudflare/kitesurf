// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Property-name conversion and inline style helpers backed by Wave's Stylo declaration block.

use markup5ever::LocalName;
use style::context::QuirksMode;
use style::properties::declaration_block::{
    Importance, SourcePropertyDeclarationUpdate, parse_one_declaration_into,
};
use style::properties::{
    NonCustomPropertyId, PropertyDeclarationBlock, PropertyDeclarationId, PropertyId,
    SourcePropertyDeclaration, parse_style_attribute,
};
use style::stylesheets::{CssRuleType, Origin};
use style_traits::ParsingMode;
use wave_dom::NodeId;

use crate::traits::{WaveElement, WavePage};

/// Converts a JS style property name (`backgroundColor`, `cssFloat`, `--x`) to CSS syntax.
pub(super) fn js_prop_to_css(key: &str) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    if key.starts_with("--") {
        return Some(key.to_owned());
    }
    if key == "cssFloat" || key == "styleFloat" {
        return Some("float".to_owned());
    }
    let mut out = String::with_capacity(key.len() + 4);
    for (i, ch) in key.chars().enumerate() {
        if ch == '_' {
            out.push('-');
        } else if ch.is_ascii_uppercase() {
            if i == 0 || !out.ends_with('-') {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    let legacy_webkit =
        key.starts_with("webkit") && key.chars().nth(6).is_some_and(|c| c.is_ascii_uppercase());
    if legacy_webkit && out.starts_with("webkit") {
        out.insert(0, '-');
    }
    Some(out)
}

/// Vendor prefix filter: only WebKit aliases are exposed in this servo-backed build.
pub(super) fn is_disallowed_prefixed_prop(prop: &str) -> bool {
    let lower = prop.to_ascii_lowercase();
    if lower.starts_with("--") {
        return false;
    }
    lower.starts_with('-') && !lower.starts_with("-webkit-")
}

/// Whether Stylo accepts the property in a style-rule declaration block.
pub(super) fn is_style_allowed(id: &PropertyId) -> bool {
    matches!(id, PropertyId::Custom(_)) || id.allowed_in_rule(CssRuleType::Style.into())
}

fn style_property_id(prop: &str) -> Option<PropertyId> {
    let id = PropertyId::parse_enabled_for_all_content(prop).ok()?;
    is_style_allowed(&id).then_some(id)
}

pub(super) fn declarations_parse_empty(doc: &wave_dom::Document, text: &str) -> bool {
    parse_inline_block(doc, text).is_empty()
}

pub(super) fn normalize_css_prop_name(prop: &str) -> String {
    let trimmed = prop.trim();
    if trimmed.starts_with("--") {
        trimmed.to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

pub(super) fn camel_to_kebab(key: &str) -> String {
    let mut out = String::with_capacity(key.len() + 4);
    for ch in key.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

pub(super) fn kebab_to_camel(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut upper_next = false;
    for ch in key.chars() {
        if ch == '-' {
            upper_next = true;
        } else if upper_next {
            out.push(ch.to_ascii_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Inline style helpers backed by Wave's Stylo declaration block
// ---------------------------------------------------------------------------

pub(super) fn style_attr_text(page: &WavePage, node: NodeId) -> Option<String> {
    page.get_attribute(node, &LocalName::from("style"))
        .map(|(_, value)| value.to_owned())
}

fn parse_inline_block(doc: &wave_dom::Document, text: &str) -> PropertyDeclarationBlock {
    let url_data = doc.url_extra_data();
    parse_style_attribute(
        text,
        url_data,
        None,
        QuirksMode::NoQuirks,
        CssRuleType::Style,
    )
}

pub(super) fn decl_id_name(id: PropertyDeclarationId<'_>) -> String {
    match id {
        PropertyDeclarationId::Longhand(longhand) => {
            NonCustomPropertyId::from(longhand).name().to_owned()
        }
        PropertyDeclarationId::Custom(name) => format!("--{}", name),
    }
}

pub(super) fn inline_get_value(page: &mut WavePage, node: NodeId, prop: &str) -> String {
    let Some(id) = style_property_id(prop) else {
        return String::new();
    };
    page.doc
        .read_inline_style(node, |block| {
            let mut out = String::new();
            let _ = block.property_value_to_css(&id, &mut out);
            out
        })
        .unwrap_or_default()
}

pub(super) fn inline_get_priority(page: &mut WavePage, node: NodeId, prop: &str) -> String {
    let Some(id) = style_property_id(prop) else {
        return String::new();
    };
    page.doc
        .read_inline_style(node, |block| {
            if block.property_priority(&id).important() {
                "important".to_owned()
            } else {
                String::new()
            }
        })
        .unwrap_or_default()
}

pub(super) fn inline_set_property(
    page: &mut WavePage,
    node: NodeId,
    prop: &str,
    value: &str,
    priority: &str,
) -> bool {
    let Some(id) = style_property_id(prop) else {
        return false;
    };
    if value.is_empty() {
        let changed = page.doc.change_inline_style(node, |current, _| {
            let mut next = current.clone();
            let first = next.first_declaration_to_remove(&id)?;
            next.remove_property(&id, first);
            Some(next)
        });
        if changed {
            page.mark_mutated();
        }
        return changed;
    }
    let importance = if priority.eq_ignore_ascii_case("important") {
        Importance::Important
    } else {
        Importance::Normal
    };
    let changed = page.doc.change_inline_style(node, |current, url_data| {
        let mut declarations = SourcePropertyDeclaration::default();
        parse_one_declaration_into(
            &mut declarations,
            id.clone(),
            value,
            Origin::Author,
            url_data,
            None,
            ParsingMode::DEFAULT,
            QuirksMode::NoQuirks,
            CssRuleType::Style,
        )
        .ok()?;
        let mut updates = SourcePropertyDeclarationUpdate::default();
        if !current.prepare_for_update(&declarations, importance, &mut updates) {
            return None;
        }
        let mut next = current.clone();
        next.update(declarations.drain(), importance, &mut updates);
        Some(next)
    });
    if changed {
        page.mark_mutated();
    }
    changed
}

pub(super) fn inline_remove_property(
    page: &mut WavePage,
    node: NodeId,
    prop: &str,
) -> Option<String> {
    let id = style_property_id(prop)?;
    let mut old = None;
    let changed = page.doc.change_inline_style(node, |current, _| {
        let mut next = current.clone();
        let first = next.first_declaration_to_remove(&id)?;
        let mut value = String::new();
        let _ = next.property_value_to_css(&id, &mut value);
        old = Some(value);
        next.remove_property(&id, first);
        Some(next)
    });
    if changed {
        page.mark_mutated();
        old
    } else {
        None
    }
}

pub(super) fn inline_get_css_text(page: &mut WavePage, node: NodeId) -> String {
    page.doc
        .read_inline_style(node, |block| {
            let mut out = String::new();
            let _ = block.to_css(&mut out);
            out
        })
        .unwrap_or_default()
}

pub(super) fn inline_set_css_text(page: &mut WavePage, node: NodeId, text: &str) -> bool {
    let parsed = parse_inline_block(&page.doc, text);
    let changed = page.doc.change_inline_style(node, move |_, _| Some(parsed));
    if changed {
        page.mark_mutated();
    }
    changed
}
