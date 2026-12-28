// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Computed style helpers plus window.getComputedStyle and window.CSS bindings.

use markup5ever::LocalName;
use style::context::QuirksMode;
use style::properties::{PropertyDeclarationId, PropertyId, parse_style_attribute};
use style::selector_parser::PseudoElement;
use style::stylesheets::{CssRuleType, UrlExtraData};
use url::Url;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use crate::state::{WaveWindState, type_error, with_state};
use crate::strings::intern_js_str;
use crate::traits::{WaveElement, WaveNode, WavePage};

use super::helpers::{COMPUTED_CORE_PROPS, arg_str};
use super::host_traps::create_computed_style_decl;
use super::inline_style::{inline_get_value, is_disallowed_prefixed_prop, is_style_allowed};

const PSEUDO_BEFORE: u8 = 1;
const PSEUDO_AFTER: u8 = 2;
const PSEUDO_SHIFT: u32 = 22;
const PSEUDO_INDEX_MASK: u32 = (1 << PSEUDO_SHIFT) - 1;

fn encode_pseudo_node(node: NodeId, pseudo: u8) -> Option<NodeId> {
    let index = node.index();
    if index & !PSEUDO_INDEX_MASK != 0 {
        return None;
    }
    let raw = (u32::from(node.generation()) << 24) | (u32::from(pseudo) << PSEUDO_SHIFT) | index;
    NodeId::from_raw(raw)
}

fn decode_pseudo_node(node: NodeId) -> (NodeId, u8) {
    let index = node.index();
    let pseudo = ((index >> PSEUDO_SHIFT) & 3) as u8;
    if pseudo == 0 {
        return (node, 0);
    }
    let real_index = index & PSEUDO_INDEX_MASK;
    let real = NodeId::from_parts(real_index, node.generation()).unwrap_or(node);
    (real, pseudo)
}

fn parse_pseudo(raw: &str) -> Option<u8> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "::before" | ":before" => Some(PSEUDO_BEFORE),
        "::after" | ":after" => Some(PSEUDO_AFTER),
        _ => None,
    }
}

fn is_closed_details(page: &WavePage, node: NodeId) -> bool {
    page.local_name(node)
        .is_some_and(|name| str::eq_ignore_ascii_case(name, "details"))
        && page.get_attribute(node, &LocalName::from("open")).is_none()
}

fn first_summary_child(page: &WavePage, details: NodeId) -> Option<NodeId> {
    page.child_nodes(details).into_iter().find(|&child| {
        page.node_type(child) == 1
            && page
                .local_name(child)
                .is_some_and(|name| str::eq_ignore_ascii_case(name, "summary"))
    })
}

fn hidden_by_closed_details(page: &WavePage, node: NodeId) -> bool {
    let mut current = node;
    while let Some(parent) = page.parent_node(current) {
        if is_closed_details(page, parent) && first_summary_child(page, parent) != Some(current) {
            return true;
        }
        current = parent;
    }
    false
}

fn pseudo_style_value(page: &mut WavePage, node: NodeId, pseudo: u8, prop: &str) -> Option<String> {
    let pseudo = if pseudo == PSEUDO_BEFORE {
        PseudoElement::Before
    } else {
        PseudoElement::After
    };
    if let Some(cv) = page.doc.probe_pseudo_style(node, pseudo) {
        return Some(computed_value_for_cv(&cv, prop));
    }
    match prop {
        "content" => Some("none".to_owned()),
        "display" => Some("inline".to_owned()),
        _ => None,
    }
}

fn font_width_keyword(raw: &str) -> Option<&'static str> {
    let value: f64 = raw.strip_suffix('%')?.parse().ok()?;
    let keyword = if (value - 50.0).abs() < 0.01 {
        "ultra-condensed"
    } else if (value - 62.5).abs() < 0.01 {
        "extra-condensed"
    } else if (value - 75.0).abs() < 0.01 {
        "condensed"
    } else if (value - 87.5).abs() < 0.01 {
        "semi-condensed"
    } else if (value - 112.5).abs() < 0.01 {
        "semi-expanded"
    } else if (value - 125.0).abs() < 0.01 {
        "expanded"
    } else if (value - 150.0).abs() < 0.01 {
        "extra-expanded"
    } else if (value - 200.0).abs() < 0.01 {
        "ultra-expanded"
    } else {
        return None;
    };
    Some(keyword)
}

fn computed_font_shorthand(cv: &style::properties::ComputedValues) -> String {
    let mut parts: Vec<String> = Vec::new();
    let style = computed_value_for_cv(cv, "font-style");
    if !style.is_empty() && style != "normal" {
        parts.push(style);
    }
    let variant = computed_value_for_cv(cv, "font-variant-caps");
    if !variant.is_empty() && variant != "normal" {
        parts.push(variant);
    }
    let weight = computed_value_for_cv(cv, "font-weight");
    if !weight.is_empty() && weight != "normal" && weight != "400" {
        parts.push(weight);
    }
    let stretch = computed_value_for_cv(cv, "font-width");
    if !stretch.is_empty() && stretch != "normal" && stretch != "100%" {
        let width = match font_width_keyword(&stretch) {
            Some(keyword) => keyword.to_owned(),
            None => stretch,
        };
        parts.push(width);
    }
    let size = computed_value_for_cv(cv, "font-size");
    let family = computed_value_for_cv(cv, "font-family");
    if size.is_empty() || family.is_empty() {
        return String::new();
    }
    let line_height = computed_value_for_cv(cv, "line-height");
    if line_height.is_empty() || line_height == "normal" {
        parts.push(size);
    } else {
        parts.push(format!("{size} / {line_height}"));
    }
    parts.push(family);
    parts.join(" ")
}

fn computed_value_for_cv(cv: &style::properties::ComputedValues, prop: &str) -> String {
    if prop == "font" {
        return computed_font_shorthand(cv);
    }
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return String::new();
    };
    if !is_style_allowed(&id) {
        return String::new();
    }
    match id.longhand_id() {
        Some(longhand) => cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)),
        None => match &id {
            PropertyId::Custom(name) => {
                cv.computed_value_to_string(PropertyDeclarationId::Custom(name))
            }
            _ => String::new(),
        },
    }
}

fn collapse_four(values: &[String]) -> String {
    if values.len() < 4 {
        return values.join(" ");
    }
    let (top, right, bottom, left) = (&values[0], &values[1], &values[2], &values[3]);
    if top == right && right == bottom && bottom == left {
        top.clone()
    } else if top == bottom && left == right {
        format!("{} {}", top, right)
    } else if left == right {
        format!("{} {} {}", top, right, bottom)
    } else {
        format!("{} {} {} {}", top, right, bottom, left)
    }
}

fn computed_shorthand_value(page: &mut WavePage, node: NodeId, prop: &str) -> Option<String> {
    let (kind, parts): (u8, &[&str]) = match prop {
        "margin" => (
            4,
            &["margin-top", "margin-right", "margin-bottom", "margin-left"],
        ),
        "padding" => (
            4,
            &[
                "padding-top",
                "padding-right",
                "padding-bottom",
                "padding-left",
            ],
        ),
        "inset" => (4, &["top", "right", "bottom", "left"]),
        "border-width" => (
            4,
            &[
                "border-top-width",
                "border-right-width",
                "border-bottom-width",
                "border-left-width",
            ],
        ),
        "border-style" => (
            4,
            &[
                "border-top-style",
                "border-right-style",
                "border-bottom-style",
                "border-left-style",
            ],
        ),
        "border-color" => (
            4,
            &[
                "border-top-color",
                "border-right-color",
                "border-bottom-color",
                "border-left-color",
            ],
        ),
        "border-radius" => (
            4,
            &[
                "border-top-left-radius",
                "border-top-right-radius",
                "border-bottom-right-radius",
                "border-bottom-left-radius",
            ],
        ),
        "overflow" => (2, &["overflow-x", "overflow-y"]),
        "gap" => (2, &["row-gap", "column-gap"]),
        _ => return None,
    };
    let values = page.doc.with_computed_style(node, |cv| {
        parts
            .iter()
            .map(|part| computed_value_for_cv(cv, part))
            .collect::<Vec<_>>()
    })?;
    if values.iter().any(|value| value.is_empty()) {
        return None;
    }
    if kind == 2 {
        if values[0] == values[1] {
            Some(values[0].clone())
        } else {
            Some(format!("{} {}", values[0], values[1]))
        }
    } else {
        Some(collapse_four(&values))
    }
}

fn computed_value_for_node(page: &mut WavePage, node: NodeId, pseudo: u8, prop: &str) -> String {
    page.doc.resolve_styles();
    if pseudo != 0
        && let Some(value) = pseudo_style_value(page, node, pseudo, prop)
    {
        return value;
    }
    if prop == "display" && hidden_by_closed_details(page, node) {
        return "none".to_owned();
    }
    if let Some(value) = page
        .doc
        .with_computed_style(node, |cv| computed_value_for_cv(cv, prop))
        && !value.is_empty()
    {
        return value;
    }
    if pseudo != 0 {
        return String::new();
    }
    if let Some(value) = computed_shorthand_value(page, node, prop)
        && !value.is_empty()
    {
        return value;
    }
    inline_get_value(page, node, prop)
}

pub(super) fn computed_get_value(page: &mut WavePage, node: NodeId, prop: &str) -> String {
    let (node, pseudo) = decode_pseudo_node(node);
    computed_value_for_node(page, node, pseudo, prop)
}

pub(super) fn computed_get_css_text(page: &mut WavePage, node: NodeId) -> String {
    let (node, pseudo) = decode_pseudo_node(node);
    let mut out = String::new();
    for &prop in COMPUTED_CORE_PROPS {
        let value = computed_value_for_node(page, node, pseudo, prop);
        if value.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(prop);
        out.push_str(": ");
        out.push_str(&value);
        out.push(';');
    }
    out
}
pub(super) fn js_get_computed_style(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(node) = WaveWindState::unwrap_node(vm, target) else {
        return Err(type_error("parameter 1 is not of type 'Element'"));
    };
    let is_element = with_state(|s| s.page.doc.element(node).is_some());
    if !is_element {
        return Err(type_error("parameter 1 is not of type 'Element'"));
    }
    let pseudo = match args.get(1).copied() {
        Some(value) if !value.is_nullish() => parse_pseudo(&arg_str(vm, args, 1)),
        _ => None,
    };
    let stored = match pseudo {
        Some(marker) => encode_pseudo_node(node, marker).unwrap_or(node),
        None => node,
    };
    Ok(create_computed_style_decl(vm, stored))
}

fn css_escape(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 8);
    for (index, &ch) in chars.iter().enumerate() {
        let code = ch as u32;
        if code == 0 {
            out.push('\u{FFFD}');
        } else if (0x1..=0x1F).contains(&code)
            || code == 0x7F
            || (index == 0 && ch.is_ascii_digit())
            || (index == 1 && ch.is_ascii_digit() && chars[0] == '-')
        {
            out.push('\\');
            out.push_str(&format!("{:x} ", code));
        } else if index == 0 && ch == '-' && chars.len() == 1 {
            out.push_str("\\-");
        } else if code >= 0x80 || ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('\\');
            out.push(ch);
        }
    }
    out
}

pub(super) fn js_css_escape(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("CSS.escape requires 1 argument"));
    }
    let input = arg_str(vm, args, 0);
    let escaped = css_escape(&input);
    Ok(intern_js_str(vm, &escaped))
}

fn supports_declaration(prop: &str, value: &str) -> bool {
    let prop = prop.trim();
    let value = value.trim();
    if prop.is_empty() || value.is_empty() || is_disallowed_prefixed_prop(prop) {
        return false;
    }
    let Ok(url) = Url::parse("about:blank") else {
        return false;
    };
    let url_data = UrlExtraData::from(url);
    let css = format!("{}: {}", prop, value);
    let block = parse_style_attribute(
        &css,
        &url_data,
        None,
        QuirksMode::NoQuirks,
        CssRuleType::Style,
    );
    !block.is_empty()
}

pub(super) fn js_css_supports(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("CSS.supports requires at least 1 argument"));
    }
    let supported = if args.len() >= 2 {
        let prop = arg_str(vm, args, 0);
        let value = arg_str(vm, args, 1);
        supports_declaration(&prop, &value)
    } else {
        let condition = arg_str(vm, args, 0);
        condition
            .split_once(':')
            .is_some_and(|(prop, value)| supports_declaration(prop, value))
    };
    Ok(if supported { Value::TRUE } else { Value::FALSE })
}
