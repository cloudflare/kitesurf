// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Computed style helpers plus window.getComputedStyle and window.CSS bindings.

use std::cell::RefCell;

use markup5ever::LocalName;
use style::context::QuirksMode;
use style::properties::{PropertyDeclarationId, PropertyId, parse_style_attribute};
use style::selector_parser::PseudoElement;
use style::stylesheets::{CssRuleType, UrlExtraData};
use url::Url;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId, NodeKind, ParseMode, ParseOptions, Viewport};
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

fn pseudo_style_value_doc(doc: &Document, node: NodeId, pseudo: u8, prop: &str) -> Option<String> {
    let pseudo = if pseudo == PSEUDO_BEFORE {
        PseudoElement::Before
    } else {
        PseudoElement::After
    };
    if let Some(cv) = doc.probe_pseudo_style(node, pseudo) {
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

fn shorthand_spec(prop: &str) -> Option<(u8, &'static [&'static str])> {
    let spec: (u8, &'static [&'static str]) = match prop {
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
    Some(spec)
}

fn finish_shorthand(kind: u8, values: Vec<String>) -> Option<String> {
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

fn computed_shorthand_value_doc(doc: &Document, node: NodeId, prop: &str) -> Option<String> {
    let (kind, parts) = shorthand_spec(prop)?;
    let values = doc.with_computed_style(node, |cv| {
        parts
            .iter()
            .map(|part| computed_value_for_cv(cv, part))
            .collect::<Vec<_>>()
    })?;
    finish_shorthand(kind, values)
}

type AttrSnapshot = (LocalName, NamespaceId, Option<String>, String);

struct DetachedNodeKey {
    path: Vec<u32>,
    local: Option<LocalName>,
    ns: Option<NamespaceId>,
    id: Option<String>,
}

struct DetachedStyleCache {
    root: NodeId,
    source: String,
    doc: Document,
}

const DETACHED_CACHE_LIMIT: usize = 4;

thread_local! {
    static DETACHED_STYLE_CACHE: RefCell<Vec<DetachedStyleCache>> =
        const { RefCell::new(Vec::new()) };
}

fn detached_doc_root(page: &WavePage, node: NodeId) -> Option<NodeId> {
    let root = page.get_root_node(node);
    if root == page.doc.root() || page.is_fragment(root) {
        return None;
    }
    let kind = page.doc.links(root).map(|links| links.kind);
    (kind == Some(NodeKind::Document)).then_some(root)
}

fn write_doctype_source(info: &wave_dom::DocTypeData, out: &mut String) {
    out.push_str("<!DOCTYPE ");
    out.push_str(&info.name);
    if !info.public_id.is_empty() {
        out.push_str(" PUBLIC \"");
        out.push_str(&info.public_id);
        out.push('"');
        if !info.system_id.is_empty() {
            out.push_str(" \"");
            out.push_str(&info.system_id);
            out.push('"');
        }
    } else if !info.system_id.is_empty() {
        out.push_str(" SYSTEM \"");
        out.push_str(&info.system_id);
        out.push('"');
    }
    out.push('>');
}

fn detached_source_html(page: &WavePage, root: NodeId) -> String {
    let mut source = String::new();
    for child in page.doc.children(root) {
        if let Some(info) = page.doc.doctype_info(child) {
            write_doctype_source(info, &mut source);
            break;
        }
    }
    source.push_str(&page.doc.inner_html(root));
    source
}

fn detached_node_key(page: &WavePage, root: NodeId, node: NodeId) -> Option<DetachedNodeKey> {
    let mut path = Vec::new();
    let mut current = node;
    while current != root {
        let parent = page.parent_node(current)?;
        let children = page.doc.children(parent);
        let index = children.iter().position(|&child| child == current)?;
        path.push(u32::try_from(index).ok()?);
        current = parent;
    }
    path.reverse();
    Some(DetachedNodeKey {
        path,
        local: page.local_name(node).cloned(),
        ns: page.namespace(node),
        id: page
            .get_attribute(node, &LocalName::from("id"))
            .map(|(_, value)| value.to_owned()),
    })
}

fn matches_detached_node(doc: &Document, node: NodeId, key: &DetachedNodeKey) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    key.local
        .as_ref()
        .is_none_or(|local| doc.tag_name(el) == local)
        && key.ns.is_none_or(|ns| el.ns() == ns)
}

fn map_detached_node(doc: &Document, root: NodeId, key: &DetachedNodeKey) -> Option<NodeId> {
    let mut current = root;
    for &index in &key.path {
        let children = doc.children(current);
        current = *children.get(index as usize)?;
    }
    if matches_detached_node(doc, current, key) {
        return Some(current);
    }
    let id = key.id.as_deref()?;
    doc.get_element_by_id(id)
        .filter(|&candidate| matches_detached_node(doc, candidate, key))
}

fn attrs_snapshot(doc: &Document, node: NodeId) -> Vec<AttrSnapshot> {
    let Some(el) = doc.element(node) else {
        return Vec::new();
    };
    let pool = doc.attr_pool();
    let strings = doc.strings();
    let attrs = el.attrs(pool);
    let mut out = Vec::with_capacity(attrs.len());
    for (relative, entry) in attrs.iter().enumerate() {
        let slot = el.attr_start + relative as u32;
        let prefix = pool
            .prefix(slot)
            .map(|prefix| {
                let text: &str = prefix.as_ref();
                text.to_owned()
            })
            .filter(|prefix| !prefix.is_empty());
        let value = strings.get(entry.value).to_owned();
        out.push((
            pool.names.name(entry.name).clone(),
            entry.name.ns(),
            prefix,
            value,
        ));
    }
    out
}

fn same_attr_key(left: &AttrSnapshot, right: &AttrSnapshot) -> bool {
    left.0 == right.0 && left.1 == right.1
}

fn sync_element_attrs(src: &Document, src_node: NodeId, dst: &mut Document, dst_node: NodeId) {
    let src_attrs = attrs_snapshot(src, src_node);
    let dst_attrs = attrs_snapshot(dst, dst_node);
    for attr in &src_attrs {
        let present = dst_attrs
            .iter()
            .any(|existing| same_attr_key(existing, attr) && existing == attr);
        if present {
            continue;
        }
        let prefix = attr.2.as_deref().map(markup5ever::Prefix::from);
        dst.set_attr(dst_node, attr.0.clone(), attr.1, prefix, &attr.3);
    }
    for attr in &dst_attrs {
        if src_attrs.iter().any(|wanted| same_attr_key(wanted, attr)) {
            continue;
        }
        dst.remove_attr(dst_node, &attr.0, attr.1);
    }
}

fn sync_node_payload(
    src: &Document,
    src_node: NodeId,
    dst: &mut Document,
    dst_node: NodeId,
    kind: NodeKind,
) -> bool {
    match kind {
        NodeKind::Element => {
            let matches = match (src.element(src_node), dst.element(dst_node)) {
                (Some(src_el), Some(dst_el)) => {
                    src.tag_name(src_el) == dst.tag_name(dst_el) && src_el.ns() == dst_el.ns()
                }
                _ => false,
            };
            if !matches {
                return false;
            }
            sync_element_attrs(src, src_node, dst, dst_node);
            true
        }
        NodeKind::Text | NodeKind::Comment => {
            let text = src.text(src_node).unwrap_or("");
            let differs = dst.text(dst_node) != Some(text);
            if differs && !dst.set_text(dst_node, text) {
                return false;
            }
            true
        }
        NodeKind::DocumentType => src.doctype_info(src_node) == dst.doctype_info(dst_node),
        NodeKind::ProcessingInstruction => match (src.pi_info(src_node), dst.pi_info(dst_node)) {
            (Some(src_pi), Some(dst_pi)) => src_pi == dst_pi,
            _ => false,
        },
        _ => true,
    }
}

fn sync_detached_tree(
    src: &Document,
    src_node: NodeId,
    dst: &mut Document,
    dst_node: NodeId,
) -> bool {
    let Some(src_links) = src.links(src_node) else {
        return false;
    };
    let Some(dst_links) = dst.links(dst_node) else {
        return false;
    };
    let kind = src_links.kind;
    if dst_links.kind != kind {
        return false;
    }
    if !sync_node_payload(src, src_node, dst, dst_node, kind) {
        return false;
    }
    let src_children = src.children(src_node);
    let dst_children = dst.children(dst_node);
    if src_children.len() != dst_children.len() {
        return false;
    }
    let mut index = 0;
    while index < src_children.len() {
        if !sync_detached_tree(src, src_children[index], dst, dst_children[index]) {
            return false;
        }
        index += 1;
    }
    true
}

fn build_detached_doc(source: &str, base_url: Url, viewport: Viewport) -> Document {
    let opts = ParseOptions {
        mode: ParseMode::Html,
        scripting_enabled: false,
    };
    let mut doc = Document::parse_with_options(source, base_url, viewport, opts);
    doc.resolve_styles();
    doc
}

fn with_detached_doc<R>(
    src_doc: &Document,
    root: NodeId,
    source: &str,
    base_url: Url,
    viewport: Viewport,
    f: impl FnOnce(&Document) -> R,
) -> R {
    DETACHED_STYLE_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        let existing = cache.iter().position(|entry| entry.root == root);
        let index = match existing {
            Some(index) if cache[index].source.as_str() == source => index,
            Some(index) => {
                let dst_root = cache[index].doc.root();
                let synced = sync_detached_tree(src_doc, root, &mut cache[index].doc, dst_root);
                if synced {
                    cache[index].doc.resolve_styles();
                    cache[index].source.clear();
                    cache[index].source.push_str(source);
                } else {
                    cache[index] = DetachedStyleCache {
                        root,
                        source: source.to_owned(),
                        doc: build_detached_doc(source, base_url, viewport),
                    };
                }
                index
            }
            None => {
                if cache.len() >= DETACHED_CACHE_LIMIT {
                    cache.remove(0);
                }
                cache.push(DetachedStyleCache {
                    root,
                    source: source.to_owned(),
                    doc: build_detached_doc(source, base_url, viewport),
                });
                cache.len() - 1
            }
        };
        f(&cache[index].doc)
    })
}

fn detached_value_in_doc(
    doc: &Document,
    root: NodeId,
    key: &DetachedNodeKey,
    pseudo: u8,
    prop: &str,
    hidden_display: bool,
) -> Option<String> {
    let node = map_detached_node(doc, root, key)?;
    if pseudo != 0
        && let Some(value) = pseudo_style_value_doc(doc, node, pseudo, prop)
    {
        return Some(value);
    }
    if hidden_display {
        return Some("none".to_owned());
    }
    if let Some(value) = doc.with_computed_style(node, |cv| computed_value_for_cv(cv, prop))
        && !value.is_empty()
    {
        return Some(value);
    }
    if pseudo != 0 {
        return Some(String::new());
    }
    if let Some(value) = computed_shorthand_value_doc(doc, node, prop)
        && !value.is_empty()
    {
        return Some(value);
    }
    None
}

fn detached_style_value(
    page: &mut WavePage,
    root: NodeId,
    node: NodeId,
    pseudo: u8,
    prop: &str,
    hidden_display: bool,
) -> Option<String> {
    let source = detached_source_html(page, root);
    let key = detached_node_key(page, root, node)?;
    let base_url = page.doc.base_url().clone();
    let viewport = page.doc.viewport();
    let src_doc: &Document = &page.doc;
    with_detached_doc(src_doc, root, &source, base_url, viewport, |doc| {
        detached_value_in_doc(doc, root, &key, pseudo, prop, hidden_display)
    })
}

fn detached_value_for_node(
    page: &mut WavePage,
    root: NodeId,
    node: NodeId,
    pseudo: u8,
    prop: &str,
) -> String {
    let hidden_display = prop == "display" && hidden_by_closed_details(page, node);
    if let Some(value) = detached_style_value(page, root, node, pseudo, prop, hidden_display) {
        return value;
    }
    if pseudo != 0 {
        return String::new();
    }
    if hidden_display {
        return "none".to_owned();
    }
    inline_get_value(page, node, prop)
}

fn computed_value_for_node(page: &mut WavePage, node: NodeId, pseudo: u8, prop: &str) -> String {
    if let Some(root) = detached_doc_root(page, node) {
        return detached_value_for_node(page, root, node, pseudo, prop);
    }
    page.doc.resolve_styles();
    if pseudo != 0
        && let Some(value) = pseudo_style_value_doc(&page.doc, node, pseudo, prop)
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
    if let Some(value) = computed_shorthand_value_doc(&page.doc, node, prop)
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
