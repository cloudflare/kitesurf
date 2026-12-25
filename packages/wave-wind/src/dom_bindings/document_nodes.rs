// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document node creation, queries, writing, range and event factory methods.

use std::cell::RefCell;

use cssparser::{Parser, SourceLocation};
use markup5ever::LocalName;
use style::animation::{
    Animation, AnimationSetKey, AnimationState, ElementAnimationSet, KeyframesIterationState,
    ScriptAnimation,
};
use style::context::QuirksMode;
use style::dom::OpaqueNode;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::parser::{Parse, ParserContext};
use style::properties::declaration_block::{Importance, parse_one_declaration_into};
use style::properties::longhands::animation_direction::computed_value::single_value::T as AnimationDirection;
use style::properties::{PropertyDeclarationBlock, PropertyId, SourcePropertyDeclaration};
use style::servo_arc::Arc;
use style::stylesheets::keyframes_rule::{
    Keyframe, KeyframePercentage, KeyframeSelectors, KeyframesAnimation,
};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use style::values::computed::TimingFunction as ComputedTimingFunction;
use style::values::generics::easing::BeforeFlag;
use style::values::specified::TimingFunction;
use style_traits::ParsingMode;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::geometry::PhysicalPoint;
use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{Vm, get_element, own_enumerable_keys};
use crate::state::{
    WaveWindState, install_method, make_js_array, type_error, with_state, with_state_mut,
};
use crate::strings::with_js_str;
use crate::traits::{WaveDocument, WaveElement, WaveGeometry, WaveNode};

use super::collections::bump_dom_epoch;
use super::document::{doc_live_collection, doc_root_for_this, is_main_doc_this};
use super::document_impl::set_owner_document_recursive;
use super::element_ops::selector_error;
use super::helpers::{
    arg, arg_bool, arg_f64, arg_str, arg_u32, bool_of, get_internal, get_prop, global_proto,
    hidden_proto, is_fragment, make_plain_object, make_plain_object_with_proto, node_kind,
    node_list_value, noop_method, opt_str, parent_of, resolved_promise, set_internal, set_prop,
    set_reflector_proto, str_of, str_value, this_node, throw_dom_exception, wrap_node, wrap_opt,
};
use super::mutation::{
    dom_insert_before, dom_remove_child, parse_html_fragment_nodes, unwrap_body_document_nodes,
};
use super::named_props::sync_named_properties;

pub(super) fn doc_create_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = arg_str(vm, host, args, 0);
    let main_doc = is_main_doc_this(vm, this);
    let is_xml = !main_doc && get_internal(vm, host, this, "__ks_xml_document").is_some();
    let detached = !main_doc && get_internal(vm, host, this, "__ks_detached_document").is_some();
    let node = with_state_mut(|s| {
        if is_xml {
            s.page
                .doc
                .create_element(LocalName::from(raw.as_str()), NamespaceId::None, None)
        } else {
            let lower = raw
                .bytes()
                .any(|b| b.is_ascii_uppercase())
                .then(|| raw.to_ascii_lowercase());
            let tag: &str = lower.as_deref().unwrap_or(raw.as_str());
            let local = LocalName::from(tag);
            let node = s.page.create_element(local);
            if tag == "template" {
                let frag = s.page.create_document_fragment();
                s.page.doc.set_template_contents(node, Some(frag));
            }
            node
        }
    });
    let val = wrap_node(vm, node);
    if is_xml {
        let proto = with_state(|s| s.protos.element);
        set_reflector_proto(vm, val, proto);
    }
    if detached {
        set_internal(vm, host, val, "__ks_owner_document", this);
    }
    Ok(val)
}

pub(super) fn doc_create_element_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ns_uri = opt_str(vm, host, args, 0);
    let qualified = arg_str(vm, host, args, 1);
    let detached = !is_main_doc_this(vm, this)
        && get_internal(vm, host, this, "__ks_detached_document").is_some();
    let custom_ns = match ns_uri.as_deref() {
        Some(uri)
            if !uri.is_empty()
                && uri != "http://www.w3.org/1999/xhtml"
                && uri != "http://www.w3.org/2000/svg"
                && uri != "http://www.w3.org/1998/Math/MathML" =>
        {
            Some(uri.to_owned())
        }
        _ => None,
    };
    let node = with_state_mut(|s| {
        let node = s.page.create_element_ns(ns_uri.as_deref(), &qualified);
        if let Some(uri) = &custom_ns {
            s.page
                .doc
                .set_element_custom_namespace(node, markup5ever::Namespace::from(uri.as_str()));
        }
        if qualified.eq_ignore_ascii_case("template") {
            let frag = s.page.create_document_fragment();
            s.page.doc.set_template_contents(node, Some(frag));
        }
        node
    });
    let val = wrap_node(vm, node);
    let proto = match ns_uri.as_deref() {
        Some("http://www.w3.org/1999/xhtml") => None,
        Some("http://www.w3.org/2000/svg") => with_state(|s| s.protos.svg_element),
        Some("http://www.w3.org/1998/Math/MathML") => {
            let mathml = hidden_proto(vm, "__ks_mathml_element_proto");
            mathml.or_else(|| with_state(|s| s.protos.element))
        }
        _ => with_state(|s| s.protos.element),
    };
    set_reflector_proto(vm, val, proto);
    if detached {
        set_internal(vm, host, val, "__ks_owner_document", this);
    }
    Ok(val)
}

pub(super) fn doc_create_text_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = arg_str(vm, host, args, 0);
    let detached = !is_main_doc_this(vm, this)
        && get_internal(vm, host, this, "__ks_detached_document").is_some();
    let node = with_state_mut(|s| s.page.create_text_node(&text));
    let val = wrap_node(vm, node);
    if detached {
        set_internal(vm, host, val, "__ks_owner_document", this);
    }
    Ok(val)
}
pub(super) fn doc_create_comment(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = arg_str(vm, host, args, 0);
    let detached = !is_main_doc_this(vm, this)
        && get_internal(vm, host, this, "__ks_detached_document").is_some();
    let node = with_state_mut(|s| s.page.create_comment(&text));
    let val = wrap_node(vm, node);
    if detached {
        set_internal(vm, host, val, "__ks_owner_document", this);
    }
    Ok(val)
}

pub(super) fn is_xml_name_start(c: char) -> bool {
    let cp = c as u32;
    c == ':'
        || c == '_'
        || c.is_ascii_alphabetic()
        || matches!(cp,
            0xC0..=0xD6 | 0xD8..=0xF6 | 0xF8..=0x2FF | 0x370..=0x37D | 0x37F..=0x1FFF
            | 0x200C..=0x200D | 0x2070..=0x218F | 0x2C00..=0x2FEF | 0x3001..=0xD7FF
            | 0xF900..=0xFDCF | 0xFDF0..=0xFFFD | 0x10000..=0xEFFFF)
}

pub(super) fn is_xml_name_char(c: char) -> bool {
    let cp = c as u32;
    is_xml_name_start(c)
        || c == '-'
        || c == '.'
        || c.is_ascii_digit()
        || matches!(cp, 0xB7 | 0x0300..=0x036F | 0x203F..=0x2040)
}

pub(super) fn is_valid_xml_name(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    is_xml_name_start(first) && chars.all(is_xml_name_char)
}

pub(super) fn doc_create_processing_instruction(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error(
            "createProcessingInstruction requires 2 arguments",
        ));
    }
    let target = arg_str(vm, host, args, 0);
    let data = arg_str(vm, host, args, 1);
    if !is_valid_xml_name(&target) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The target provided is not a valid XML name.",
        ));
    }
    if data.contains("?>") {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The data provided contains '?>'.",
        ));
    }
    let node = with_state_mut(|s| s.page.doc.create_processing_instruction(&target, &data));
    let val = wrap_node(vm, node);
    set_internal(vm, host, val, "__ks_owner_document", this);
    Ok(val)
}

pub(super) fn pi_target(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let target = with_state(|s| {
        s.page
            .doc
            .pi_info(node)
            .map(|info| info.target.clone())
            .unwrap_or_default()
    });
    Ok(str_value(vm, &target))
}
pub(super) fn doc_create_document_fragment(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_document_fragment());
    Ok(wrap_node(vm, node))
}
pub(super) fn doc_get_element_by_id(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    let main_root = with_state(|s| s.page.document_root());
    let found = if root == main_root {
        with_state(|s| s.page.doc.get_element_by_id(&id))
    } else {
        with_state_mut(|s| {
            s.page
                .query_selector(root, &format!("#{id}"))
                .ok()
                .flatten()
        })
    };
    Ok(wrap_opt(vm, found))
}
pub(super) fn doc_query_selector(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let selector = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    let found =
        with_state_mut(|s| s.page.query_selector(root, &selector)).map_err(selector_error)?;
    Ok(wrap_opt(vm, found))
}
pub(super) fn doc_query_selector_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let selector = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    let found =
        with_state_mut(|s| s.page.query_selector_all(root, &selector)).map_err(selector_error)?;
    Ok(node_list_value(vm, host, found, false))
}
pub(super) fn doc_get_elements_by_tag_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let tag = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    let found = with_state(|s| s.page.get_elements_by_tag_name(root, &tag));
    Ok(node_list_value(vm, host, found, true))
}
pub(super) fn doc_get_elements_by_class_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let names = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    let found = with_state(|s| s.page.get_elements_by_class_name(root, &names));
    Ok(node_list_value(vm, host, found, true))
}
pub(super) fn doc_get_elements_by_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_str(vm, host, args, 0);
    let key = format!("__ks_byname_{name}");
    let kind = format!("byname:{name}");
    doc_live_collection(vm, host, this, &key, &kind, false, false)
}
pub(super) fn doc_has_focus(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::TRUE)
}
pub(super) fn doc_create_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let interface = arg_str(vm, host, args, 0);
    let kind = if interface.is_empty() {
        "Event".to_owned()
    } else {
        interface
    };
    Ok(crate::web_apis::create_event_obj(
        vm, host, &kind, "", false, false,
    ))
}
pub(super) fn doc_import_node(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Err(type_error("importNode requires a Node"));
    };
    let deep = arg_bool(vm, args, 1);
    let cloned = with_state_mut(|s| s.page.clone_node(node, deep));
    Ok(wrap_node(vm, cloned))
}
pub(super) fn doc_adopt_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = arg(args, 0);
    let Some(node) = WaveWindState::unwrap_node(vm, value) else {
        return Err(type_error("adoptNode requires a Node"));
    };
    if node_kind(vm, node) == Some(NodeKind::Document) && !is_fragment(vm, node) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "Documents cannot be adopted.",
        ));
    }
    if let Some(parent) = parent_of(vm, node) {
        dom_remove_child(vm, host, parent, node)?;
    }
    set_owner_document_recursive(vm, host, node, this);
    Ok(value)
}
pub(super) fn doc_element_from_point(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = arg_f64(vm, host, args, 0) as f32;
    let y = arg_f64(vm, host, args, 1) as f32;
    let found = with_state_mut(|s| {
        let mut element = s.page.element_from_point(x, y)?;
        while let Some(shadow) = s.page.doc.containing_shadow_root_id(element) {
            let Some(host) = s.page.doc.shadow_root_data(shadow).map(|data| data.host) else {
                break;
            };
            element = host;
        }
        Some(element)
    });
    Ok(wrap_opt(vm, found))
}
pub(super) fn doc_elements_from_point(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let x = arg_f64(vm, host, args, 0) as f32;
    let y = arg_f64(vm, host, args, 1) as f32;
    let nodes = with_state_mut(|s| {
        s.page.ensure_layout();
        let mut out = Vec::new();
        for hit in s.page.layout.hit_test_stack(PhysicalPoint { x, y }) {
            let mut cur = hit.node_id;
            while let Some(node) = cur {
                if s.page.doc.is_element(node) {
                    if !out.contains(&node) {
                        out.push(node);
                    }
                    break;
                }
                cur = s.page.parent_node(node);
            }
        }
        out
    });
    let items: Vec<Value> = nodes.into_iter().map(|n| wrap_node(vm, n)).collect();
    Ok(make_js_array(vm, host, &items, None))
}
pub(super) fn doc_exec_command(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::FALSE)
}
pub(super) fn current_doc_value(vm: &mut Vm) -> Value {
    let root = with_state(|s| s.page.document_root());
    wrap_node(vm, root)
}

pub(super) fn doc_is_main(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> bool {
    if get_internal(vm, host, this, "__ks_detached_document").is_some() {
        return false;
    }
    let main_root = with_state(|s| s.page.document_root());
    match WaveWindState::unwrap_node(vm, this) {
        Some(node) => node == main_root || node_kind(vm, node) == Some(NodeKind::Document),
        None => true,
    }
}

pub(super) fn doc_open(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        return Ok(Value::UNDEFINED);
    }
    let url = with_state(|s| s.url.to_string());
    with_state_mut(|s| {
        s.page.load_html("", &url);
        s.strings.clear_interned_cache();
        let root = s.page.document_root();
        let saved_doc = s.reflectors.get(root);
        s.reflectors.clear();
        if let Some(obj) = saved_doc {
            s.reflectors.insert(root, obj);
        }
        s.page.text = wave_text::TextContext::new();
        s.page.paint = wave_paint::DisplayListBuilder::new();
        s.ready_state = "loading";
        s.pending_scripts.clear();
        s.pending_links.clear();
        s.pending_style_hrefs.clear();
        s.pending_style_loads.clear();
        s.handled_style_nodes.clear();
        s.document_reopened = true;
    });
    bump_dom_epoch();
    let doc_val = current_doc_value(vm);
    let empty_buf = str_value(vm, "");
    set_internal(vm, host, doc_val, "__ks_open_write", Value::TRUE);
    set_internal(vm, host, doc_val, "__ks_open_write_buf", empty_buf);
    set_internal(vm, host, doc_val, "__ks_open_write_flushed", Value::FALSE);
    Ok(Value::UNDEFINED)
}

pub(super) fn doc_write_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    newline: bool,
) -> Result<Value, JsError> {
    let mut html = String::new();
    for &value in args {
        html.push_str(&str_of(vm, host, value));
    }
    if newline {
        html.push('\n');
    }
    if html.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let doc_val = current_doc_value(vm);
    let open_write =
        get_internal(vm, host, doc_val, "__ks_open_write").is_some_and(|v| bool_of(vm, v));
    let lower = html.to_ascii_lowercase();
    let full_doc = lower.contains("<html") || lower.contains("<!doctype");
    if doc_is_main(vm, host, this) && (open_write || full_doc) {
        let prev = if open_write {
            get_internal(vm, host, doc_val, "__ks_open_write_buf")
                .filter(|v| v.is_string())
                .map(|v| with_js_str(vm, v, |s| s.to_owned()))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let mut buf = prev;
        buf.push_str(&html);
        let url = with_state(|s| s.url.to_string());
        with_state_mut(|s| {
            s.page.load_html(&buf, &url);
            s.strings.clear_interned_cache();
            let root = s.page.document_root();
            let saved_doc = s.reflectors.get(root);
            s.reflectors.clear();
            if let Some(obj) = saved_doc {
                s.reflectors.insert(root, obj);
            }
            s.page.text = wave_text::TextContext::new();
            s.page.paint = wave_paint::DisplayListBuilder::new();
            s.ready_state = "loading";
            s.pending_scripts.clear();
            s.pending_links.clear();
            s.pending_style_hrefs.clear();
            s.pending_style_loads.clear();
            s.handled_style_nodes.clear();
        });
        settle_document_stylesheets();
        bump_dom_epoch();
        let new_doc_val = current_doc_value(vm);
        let buf_val = str_value(vm, &buf);
        set_internal(vm, host, new_doc_val, "__ks_open_write", Value::TRUE);
        set_internal(vm, host, new_doc_val, "__ks_open_write_buf", buf_val);
        set_internal(
            vm,
            host,
            new_doc_val,
            "__ks_open_write_flushed",
            Value::TRUE,
        );
        return Ok(Value::UNDEFINED);
    }
    let target = with_state(|s| {
        s.page
            .body_element()
            .or_else(|| s.page.document_element())
            .unwrap_or_else(|| s.page.document_root())
    });
    let nodes = parse_html_fragment_nodes(vm, target, &html);
    let nodes = unwrap_body_document_nodes(vm, nodes);
    for node in nodes {
        dom_insert_before(vm, host, target, node, None)?;
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn doc_write(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    doc_write_impl(vm, host, this, args, false)
}
pub(super) fn doc_writeln(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    doc_write_impl(vm, host, this, args, true)
}
fn is_js_script_type(script_type: &str) -> bool {
    matches!(
        script_type,
        "text/javascript"
            | "application/javascript"
            | "application/ecmascript"
            | "text/ecmascript"
            | "module"
    )
}

fn inline_script_source(s: &WaveWindState, node: NodeId) -> Option<String> {
    if s.page
        .has_attribute(node, &markup5ever::local_name!("nomodule"))
    {
        return None;
    }
    if s.page
        .get_attribute(node, &markup5ever::local_name!("src"))
        .is_some_and(|(_, value)| !value.is_empty())
    {
        return None;
    }
    let script_type = s
        .page
        .get_attribute(node, &markup5ever::local_name!("type"))
        .map(|(_, value)| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !script_type.is_empty() && !is_js_script_type(&script_type) {
        return None;
    }
    let code = s.page.text_content(node);
    if code.trim().is_empty() {
        return None;
    }
    Some(code)
}

/// Collects inline JS `<script>` elements in tree order.
fn collect_inline_scripts() -> Vec<(NodeId, String)> {
    with_state(|s| {
        let root = s.page.document_root();
        s.page
            .get_elements_by_tag_name(root, "script")
            .into_iter()
            .filter_map(|node| inline_script_source(s, node).map(|code| (node, code)))
            .collect()
    })
}

/// Applies preloaded `<link rel=stylesheet>` sheets in a freshly parsed document and queues
/// the rest for the host to fetch over `pending_style_loads`.
fn settle_document_stylesheets() {
    let links = with_state(|s| {
        let root = s.page.document_root();
        s.page
            .get_elements_by_tag_name(root, "link")
            .into_iter()
            .filter_map(|node| {
                let (_, rel) = s
                    .page
                    .get_attribute(node, &markup5ever::local_name!("rel"))?;
                if !rel
                    .split_ascii_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                {
                    return None;
                }
                let (_, href) = s
                    .page
                    .get_attribute(node, &markup5ever::local_name!("href"))?;
                if href.trim().is_empty() {
                    return None;
                }
                Some((node, href.to_owned()))
            })
            .collect::<Vec<_>>()
    });
    for (node, href) in links {
        let fetched = with_state_mut(|s| s.fetch_resource("GET", &href));
        if let Some(resp) = fetched
            && resp.status < 400
            && let Ok(css) = std::str::from_utf8(&resp.body)
        {
            with_state_mut(|s| {
                s.page.doc.add_linked_stylesheet(node, css, None);
                s.page.mark_mutated();
                if !s.pending_links.contains(&node) {
                    s.pending_links.push(node);
                }
            });
        }
    }
}

/// Runs inline scripts written via `document.write`/`document.close` in tree order.
fn execute_inline_scripts(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    for (node, code) in collect_inline_scripts() {
        with_state_mut(|s| {
            s.current_script = Some(node);
            s.pending_scripts.retain(|queued| *queued != node);
        });
        let result = vm.eval_source_named(host, &code, Some("<inline>"));
        with_state_mut(|s| s.current_script = None);
        if let Err(err) = result {
            with_state_mut(|s| s.errors.push(format!("<inline>: {err:?}")));
        }
    }
    let _ = crate::web_apis::drain_timers_and_microtasks(vm, host, 256, false, 0.0);
}

pub(super) fn doc_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        return Ok(Value::UNDEFINED);
    }
    let doc_val = current_doc_value(vm);
    let open_write =
        get_internal(vm, host, doc_val, "__ks_open_write").is_some_and(|v| bool_of(vm, v));
    if open_write {
        let buf = get_internal(vm, host, doc_val, "__ks_open_write_buf")
            .filter(|v| v.is_string())
            .map(|v| with_js_str(vm, v, |s| s.to_owned()))
            .unwrap_or_default();
        let flushed = get_internal(vm, host, doc_val, "__ks_open_write_flushed")
            .is_some_and(|v| bool_of(vm, v));
        if !buf.is_empty() && !flushed {
            let url = with_state(|s| s.url.to_string());
            with_state_mut(|s| {
                s.page.load_html(&buf, &url);
                s.strings.clear_interned_cache();
                let root = s.page.document_root();
                let saved_doc = s.reflectors.get(root);
                s.reflectors.clear();
                if let Some(obj) = saved_doc {
                    s.reflectors.insert(root, obj);
                }
                s.page.text = wave_text::TextContext::new();
                s.page.paint = wave_paint::DisplayListBuilder::new();
                s.pending_scripts.clear();
                s.pending_links.clear();
                s.pending_style_hrefs.clear();
                s.pending_style_loads.clear();
                s.handled_style_nodes.clear();
            });
            settle_document_stylesheets();
            bump_dom_epoch();
        }
        let doc_val = current_doc_value(vm);
        let empty_buf = str_value(vm, "");
        set_internal(vm, host, doc_val, "__ks_open_write", Value::FALSE);
        set_internal(vm, host, doc_val, "__ks_open_write_buf", empty_buf);
        set_internal(vm, host, doc_val, "__ks_open_write_flushed", Value::FALSE);
    }
    sync_named_properties(vm, host);
    execute_inline_scripts(vm, host);
    with_state_mut(|s| {
        s.ready_state = "complete";
        s.document_reopened = true;
    });
    Ok(Value::UNDEFINED)
}
pub(super) fn doc_create_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(crate::web_apis::create_range(vm, host))
}
pub(super) fn doc_get_selection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(crate::web_apis::get_selection(vm, host))
}
pub(super) fn doc_create_tree_walker(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(root) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Err(type_error("createTreeWalker requires a root Node"));
    };
    let what_to_show = if args.get(1).is_some_and(|v| !v.is_undefined()) {
        arg_u32(vm, host, args, 1)
    } else {
        0xFFFF_FFFF
    };
    let filter = arg(args, 2);
    Ok(crate::web_apis::create_tree_walker(
        vm,
        host,
        root,
        what_to_show,
        filter,
    ))
}
pub(super) fn doc_create_node_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    doc_create_tree_walker(vm, host, Value::UNDEFINED, args)
}
pub(super) fn doc_create_attribute(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_str(vm, host, args, 0);
    if name.is_empty() {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The name provided is empty.",
        ));
    }
    let is_xml = get_internal(vm, host, this, "__ks_xml_document").is_some();
    let local = if is_xml {
        name.clone()
    } else {
        name.to_ascii_lowercase()
    };
    let name_v = str_value(vm, &local);
    let local_v = str_value(vm, &local);
    let empty = str_value(vm, "");
    let attr_proto = global_proto(vm, host, "Attr");
    Ok(make_plain_object_with_proto(
        vm,
        host,
        attr_proto,
        &[
            ("name", name_v),
            ("localName", local_v),
            ("namespaceURI", Value::NULL),
            ("prefix", Value::NULL),
            ("value", empty),
            ("specified", Value::TRUE),
            ("ownerElement", Value::NULL),
            ("ownerDocument", this),
            ("nodeType", Value::from_i32(2)),
            ("nodeName", name_v),
        ],
    ))
}

pub(super) fn attr_value_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    match get_prop(vm, host, this, "value") {
        Ok(v) if !v.is_undefined() => Ok(v),
        _ => Ok(str_value(vm, "")),
    }
}

pub(super) fn attr_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = str_of(vm, host, arg(args, 0));
    let value = str_value(vm, &text);
    set_prop(vm, host, this, "value", value)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn doc_create_cdata_section(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let is_html = get_internal(vm, host, this, "__ks_xml_document").is_none();
    if is_html {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "CDATA sections are not supported in HTML documents.",
        ));
    }
    let data = arg_str(vm, host, args, 0);
    if data.contains("]]>") {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The data provided contains ']]>'.",
        ));
    }
    let detached = get_internal(vm, host, this, "__ks_detached_document").is_some();
    let node = with_state_mut(|s| s.page.create_text_node(&data));
    let val = wrap_node(vm, node);
    stamp_cdata(vm, host, val);
    if detached {
        set_internal(vm, host, val, "__ks_owner_document", this);
    }
    Ok(val)
}

pub(super) fn stamp_cdata(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, val: Value) {
    let proto = hidden_proto(vm, "__ks_cdata_proto");
    set_reflector_proto(vm, val, proto);
    set_internal(vm, host, val, "__ks_cdata", Value::TRUE);
}
pub(super) fn doc_exit_fullscreen(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    set_internal(vm, host, this, "__ks_fullscreen_element", Value::NULL);
    Ok(resolved_promise(vm, host, Value::UNDEFINED))
}
pub(super) fn doc_get_animations(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    animations_array(vm, host, None)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Normal,
    Reverse,
    Alternate,
    AlternateReverse,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fill {
    None,
    Forwards,
    Backwards,
    Both,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Before,
    Active,
    After,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CssAction {
    Cancel,
    Play,
    Pause,
    Finish,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WaapiAction {
    Cancel,
    Play,
    Pause,
    Finish,
}

struct Timing {
    delay: f64,
    end_delay: f64,
    duration: f64,
    iterations: f64,
    iteration_start: f64,
    direction: Direction,
    fill: Fill,
    easing: ComputedTimingFunction,
}

struct ComputedTiming {
    end_time: f64,
    progress: Option<f64>,
}

#[derive(Clone, Copy, Default)]
struct Playback {
    start_ms: Option<f64>,
    hold_ms: Option<f64>,
    rate: f64,
}

struct ScriptEffect {
    id: u32,
    target: NodeId,
    keyframes: Arc<KeyframesAnimation>,
    timing: Timing,
    playback: Playback,
    canceled: bool,
}

struct CssRun {
    node_raw: i32,
    pseudo: i32,
    name: String,
    playing: bool,
    start_ms: f64,
    progress: f64,
}

#[derive(Default)]
struct AnimRuntime {
    timer_id: Option<u32>,
    next_effect_id: u32,
    effects: Vec<ScriptEffect>,
    css: Vec<CssRun>,
}

thread_local! {
    static ANIM: RefCell<AnimRuntime> = RefCell::new(AnimRuntime::default());
}

struct KeyframeInput {
    offset: Option<f32>,
    easing: Option<String>,
    props: Vec<(String, String)>,
}

struct CssAnimData {
    node_raw: i32,
    pseudo: i32,
    name: String,
    end_time: f64,
    play_state: &'static str,
}

struct WaapiAnimData {
    id: i32,
    node_raw: i32,
    end_time: f64,
    play_state: &'static str,
}

struct AnimSpec<'a> {
    kind: i32,
    node_raw: i32,
    pseudo: i32,
    name: &'a str,
    id: i32,
    end_time: f64,
    play_state: &'a str,
}

pub(super) fn animate_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    keyframes: Value,
    options: Value,
) -> Result<Value, JsError> {
    let timing = parse_timing(vm, host, options)?;
    let frames = read_keyframes(vm, host, keyframes);
    let now_ms = with_state(|s| s.timers.now_ms);
    let end_time = computed_timing(&timing, None, 1.0).end_time;
    let id = ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        rt.next_effect_id = rt.next_effect_id.wrapping_add(1).max(1);
        rt.next_effect_id
    });
    let keyframes = with_state_mut(|s| {
        let doc = &mut s.page.doc;
        prune_stale_effects(doc);
        build_keyframes(doc, &frames)
    })
    .map_err(|msg| JsError::new(ErrorKind::TypeError, msg))?;
    let effect = ScriptEffect {
        id,
        target: node,
        keyframes,
        timing,
        playback: Playback {
            start_ms: Some(now_ms),
            hold_ms: None,
            rate: 1.0,
        },
        canceled: false,
    };
    ANIM.with(|cell| cell.borrow_mut().effects.push(effect));
    with_state_mut(|s| {
        let _ = tick_waapi(&mut s.page.doc, now_ms);
        s.page.layout_dirty = true;
    });
    let spec = AnimSpec {
        kind: 1,
        node_raw: node.raw() as i32,
        pseudo: -1,
        name: "",
        id: id as i32,
        end_time,
        play_state: "running",
    };
    make_animation_object(vm, host, &spec)
}

pub(super) fn element_animations(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    subtree: bool,
) -> Result<Value, JsError> {
    animations_array(vm, host, Some((node, subtree)))
}

fn animations_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root: Option<(NodeId, bool)>,
) -> Result<Value, JsError> {
    let (css, waapi) = with_state_mut(|s| {
        let now_ms = s.timers.now_ms;
        prune_stale_effects(&s.page.doc);
        let _ = sync_css(&mut s.page.doc, now_ms);
        (
            collect_css_animations(&s.page.doc, root),
            collect_waapi_animations(&s.page.doc, root),
        )
    });
    ensure_anim_timer(vm, host);
    let mut items = Vec::with_capacity(css.len() + waapi.len());
    for data in css {
        let spec = AnimSpec {
            kind: 0,
            node_raw: data.node_raw,
            pseudo: data.pseudo,
            name: &data.name,
            id: 0,
            end_time: data.end_time,
            play_state: data.play_state,
        };
        items.push(make_animation_object(vm, host, &spec)?);
    }
    for data in waapi {
        let spec = AnimSpec {
            kind: 1,
            node_raw: data.node_raw,
            pseudo: -1,
            name: "",
            id: data.id,
            end_time: data.end_time,
            play_state: data.play_state,
        };
        items.push(make_animation_object(vm, host, &spec)?);
    }
    Ok(make_js_array(vm, host, &items, None))
}

fn make_animation_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    spec: &AnimSpec<'_>,
) -> Result<Value, JsError> {
    let finished = resolved_promise(vm, host, Value::UNDEFINED);
    let ready = resolved_promise(vm, host, Value::UNDEFINED);
    let effect = make_plain_object(vm, host, &[]);
    if let Some(effect_id) = effect.as_object() {
        set_internal(
            vm,
            host,
            effect,
            "__ks_anim_end",
            Value::from_number(spec.end_time),
        );
        install_method(
            vm,
            host,
            effect_id,
            "getComputedTiming",
            anim_get_computed_timing,
        );
    }
    let play_state_val = str_value(vm, spec.play_state);
    let obj = make_plain_object(
        vm,
        host,
        &[
            ("playState", play_state_val),
            ("currentTime", Value::from_i32(0)),
            ("playbackRate", Value::from_i32(1)),
            ("effect", effect),
            ("finished", finished),
            ("ready", ready),
        ],
    );
    if let Some(obj_id) = obj.as_object() {
        set_internal(vm, host, obj, "__ks_anim_kind", Value::from_i32(spec.kind));
        set_internal(
            vm,
            host,
            obj,
            "__ks_anim_node",
            Value::from_i32(spec.node_raw),
        );
        set_internal(
            vm,
            host,
            obj,
            "__ks_anim_pseudo",
            Value::from_i32(spec.pseudo),
        );
        let name_val = str_value(vm, spec.name);
        set_internal(vm, host, obj, "__ks_anim_name", name_val);
        set_internal(vm, host, obj, "__ks_anim_id", Value::from_i32(spec.id));
        install_method(vm, host, obj_id, "cancel", anim_cancel);
        install_method(vm, host, obj_id, "play", anim_play);
        install_method(vm, host, obj_id, "pause", anim_pause);
        install_method(vm, host, obj_id, "finish", anim_finish);
        for method in [
            "commitStyles",
            "persist",
            "addEventListener",
            "removeEventListener",
            "dispatchEvent",
        ] {
            install_method(vm, host, obj_id, method, noop_method);
        }
    }
    Ok(obj)
}

fn anim_get_computed_timing(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let end = get_internal(vm, host, this, "__ks_anim_end")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    Ok(make_plain_object(
        vm,
        host,
        &[("endTime", Value::from_number(end))],
    ))
}

fn anim_internal_i32(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    name: &str,
) -> Option<i32> {
    get_internal(vm, host, this, name).and_then(|v| v.as_i32())
}

fn anim_internal_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> String {
    let Some(v) = get_internal(vm, host, this, "__ks_anim_name") else {
        return String::new();
    };
    str_of(vm, host, v)
}

fn anim_cancel(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    let now = with_state(|s| s.timers.now_ms);
    if kind == 0 {
        let node = anim_internal_i32(vm, host, this, "__ks_anim_node").unwrap_or(0);
        let pseudo = anim_internal_i32(vm, host, this, "__ks_anim_pseudo").unwrap_or(-1);
        let name = anim_internal_name(vm, host, this);
        with_state_mut(|s| {
            if css_apply_action(&mut s.page.doc, node, pseudo, &name, CssAction::Cancel, now) {
                s.page.layout_dirty = true;
            }
        });
    } else if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0);
        let _ = waapi_apply_action(id, WaapiAction::Cancel, now);
    }
    let state_val = str_value(vm, "idle");
    let _ = set_prop(vm, host, this, "playState", state_val);
    Ok(Value::UNDEFINED)
}

fn anim_play(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    let now = with_state(|s| s.timers.now_ms);
    if kind == 0 {
        let node = anim_internal_i32(vm, host, this, "__ks_anim_node").unwrap_or(0);
        let pseudo = anim_internal_i32(vm, host, this, "__ks_anim_pseudo").unwrap_or(-1);
        let name = anim_internal_name(vm, host, this);
        with_state_mut(|s| {
            if css_apply_action(&mut s.page.doc, node, pseudo, &name, CssAction::Play, now) {
                s.page.layout_dirty = true;
            }
        });
    } else if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0);
        let _ = waapi_apply_action(id, WaapiAction::Play, now);
    }
    ensure_anim_timer(vm, host);
    let state_val = str_value(vm, "running");
    let _ = set_prop(vm, host, this, "playState", state_val);
    Ok(Value::UNDEFINED)
}

fn anim_pause(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    let now = with_state(|s| s.timers.now_ms);
    if kind == 0 {
        let node = anim_internal_i32(vm, host, this, "__ks_anim_node").unwrap_or(0);
        let pseudo = anim_internal_i32(vm, host, this, "__ks_anim_pseudo").unwrap_or(-1);
        let name = anim_internal_name(vm, host, this);
        with_state_mut(|s| {
            if css_apply_action(&mut s.page.doc, node, pseudo, &name, CssAction::Pause, now) {
                s.page.layout_dirty = true;
            }
        });
    } else if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0);
        let _ = waapi_apply_action(id, WaapiAction::Pause, now);
    }
    let state_val = str_value(vm, "paused");
    let _ = set_prop(vm, host, this, "playState", state_val);
    Ok(Value::UNDEFINED)
}

fn anim_finish(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let kind = anim_internal_i32(vm, host, this, "__ks_anim_kind").unwrap_or(-1);
    let now = with_state(|s| s.timers.now_ms);
    if kind == 0 {
        let node = anim_internal_i32(vm, host, this, "__ks_anim_node").unwrap_or(0);
        let pseudo = anim_internal_i32(vm, host, this, "__ks_anim_pseudo").unwrap_or(-1);
        let name = anim_internal_name(vm, host, this);
        with_state_mut(|s| {
            if css_apply_action(&mut s.page.doc, node, pseudo, &name, CssAction::Finish, now) {
                s.page.layout_dirty = true;
            }
        });
    } else if kind == 1 {
        let id = anim_internal_i32(vm, host, this, "__ks_anim_id").unwrap_or(0);
        let _ = waapi_apply_action(id, WaapiAction::Finish, now);
    }
    let state_val = str_value(vm, "finished");
    let _ = set_prop(vm, host, this, "playState", state_val);
    Ok(Value::UNDEFINED)
}

fn waapi_apply_action(id: i32, action: WaapiAction, now_ms: f64) -> bool {
    let changed = ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let Some(effect) = rt.effects.iter_mut().find(|e| e.id == id as u32) else {
            return false;
        };
        match action {
            WaapiAction::Cancel => {
                effect.canceled = true;
                effect.playback.start_ms = None;
                effect.playback.hold_ms = Some(0.0);
            }
            WaapiAction::Play => {
                let already_running = !effect.canceled
                    && effect.playback.hold_ms.is_none()
                    && effect.playback.start_ms.is_some();
                if !already_running {
                    let rate = if effect.playback.rate == 0.0 {
                        1.0
                    } else {
                        effect.playback.rate
                    };
                    let offset = if effect.canceled {
                        0.0
                    } else {
                        effect.playback.hold_ms.unwrap_or(0.0)
                    };
                    effect.canceled = false;
                    effect.playback.rate = rate;
                    effect.playback.hold_ms = None;
                    effect.playback.start_ms = Some(now_ms - offset / rate);
                }
            }
            WaapiAction::Pause => {
                if !effect.canceled {
                    let local = effect.playback.local_time(now_ms).unwrap_or(0.0);
                    effect.playback.hold_ms = Some(local);
                    effect.playback.start_ms = None;
                }
            }
            WaapiAction::Finish => {
                let end = computed_timing(&effect.timing, None, effect.playback.rate).end_time;
                if end.is_finite() {
                    effect.canceled = false;
                    effect.playback.start_ms = None;
                    effect.playback.hold_ms = Some(end);
                }
            }
        }
        true
    });
    if !changed {
        return false;
    }
    with_state_mut(|s| {
        let _ = tick_waapi(&mut s.page.doc, now_ms);
        s.page.layout_dirty = true;
    });
    true
}

fn css_apply_action(
    doc: &mut Document,
    node_raw: i32,
    pseudo: i32,
    name: &str,
    action: CssAction,
    now_ms: f64,
) -> bool {
    let Some(node) = u32::try_from(node_raw).ok().and_then(NodeId::from_raw) else {
        return false;
    };
    let sets = doc.animations().sets.clone();
    let changed = ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let mut sets = sets.write();
        let found = sets
            .iter_mut()
            .find(|(key, _)| key.node.id() == node.raw() as usize && pseudo_index(key) == pseudo);
        let Some((_, set)) = found else {
            return false;
        };
        let Some(anim) = set
            .animations
            .iter_mut()
            .find(|a| a.name.to_string().as_str() == name)
        else {
            return false;
        };
        let duration_ms = anim.duration * 1000.0;
        let index =
            match rt.css.iter().position(|r| {
                r.node_raw == node_raw && r.pseudo == pseudo && r.name.as_str() == name
            }) {
                Some(index) => index,
                None => {
                    let progress = initial_css_progress(anim);
                    let playing = matches!(
                        &anim.state,
                        AnimationState::Running | AnimationState::Pending
                    );
                    rt.css.push(CssRun {
                        node_raw,
                        pseudo,
                        name: name.to_owned(),
                        playing,
                        start_ms: now_ms - progress * duration_ms,
                        progress,
                    });
                    rt.css.len() - 1
                }
            };
        let entry = &mut rt.css[index];
        match action {
            CssAction::Cancel => {
                entry.playing = false;
                entry.progress = 0.0;
            }
            CssAction::Play => {
                if entry.playing {
                    let (progress, direction) = css_progress_at(anim, entry.start_ms, now_ms);
                    entry.progress = progress;
                    anim.current_direction = direction;
                } else {
                    entry.start_ms = now_ms - entry.progress * duration_ms;
                    entry.playing = true;
                }
            }
            CssAction::Pause => {
                if entry.playing {
                    let (progress, direction) = css_progress_at(anim, entry.start_ms, now_ms);
                    entry.progress = progress;
                    entry.playing = false;
                    anim.current_direction = direction;
                }
            }
            CssAction::Finish => {
                if !matches!(&anim.iteration_state, KeyframesIterationState::Infinite(_)) {
                    entry.playing = false;
                    entry.progress = 1.0;
                }
            }
        }
        anim.state = AnimationState::Paused(entry.progress);
        true
    });
    if changed {
        if let Some(el) = doc.element_mut(node) {
            el.set_may_have_animations();
        }
        doc.set_restyle_hint(node, RestyleHint::RESTYLE_SELF);
    }
    changed
}

fn ensure_anim_timer(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) {
    ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        if let Some(id) = rt.timer_id {
            let alive = with_state(|s| s.timers.entries.iter().any(|e| e.id == id && !e.cancelled));
            if !alive {
                rt.timer_id = None;
            }
        }
    });
    if !has_running_animations() {
        return;
    }
    let already = ANIM.with(|cell| cell.borrow().timer_id.is_some());
    if already {
        return;
    }
    let atom = vm.intern("__ks_anim_tick");
    let callback = vm.register_native(atom, anim_timer_tick);
    let id = with_state_mut(|s| {
        s.timers
            .schedule(16.0, Some(16.0), callback, Vec::new(), false)
    });
    ANIM.with(|cell| cell.borrow_mut().timer_id = Some(id));
}

fn has_running_animations() -> bool {
    ANIM.with(|cell| {
        let rt = cell.borrow();
        if rt.css.iter().any(|run| run.playing) {
            return true;
        }
        rt.effects.iter().any(|effect| {
            !effect.canceled
                && effect.playback.hold_ms.is_none()
                && effect.playback.start_ms.is_some()
                && effect.playback.rate != 0.0
        })
    })
}

fn anim_timer_tick(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let now_ms = with_state(|s| s.timers.now_ms);
    let running = with_state_mut(|s| {
        let doc = &mut s.page.doc;
        let css_running = sync_css(doc, now_ms);
        let waapi_running = tick_waapi(doc, now_ms);
        let running = css_running || waapi_running;
        if running {
            s.page.layout_dirty = true;
        }
        running
    });
    if !running {
        let id = ANIM.with(|cell| cell.borrow_mut().timer_id.take());
        if let Some(id) = id {
            with_state_mut(|s| s.timers.cancel(id));
        }
    }
    Ok(Value::UNDEFINED)
}

fn initial_css_progress(anim: &Animation) -> f64 {
    match &anim.state {
        AnimationState::Paused(progress) => *progress,
        AnimationState::Running => {
            if anim.duration > 0.0 {
                ((0.0 - anim.started_at) / anim.duration).clamp(0.0, 1.0)
            } else {
                0.0
            }
        }
        AnimationState::Finished => 1.0,
        AnimationState::Pending | AnimationState::Canceled => 0.0,
    }
}

fn css_progress_at(anim: &Animation, start_ms: f64, now_ms: f64) -> (f64, AnimationDirection) {
    let duration_ms = anim.duration * 1000.0;
    if duration_ms <= 0.0 {
        return (0.0, anim.current_direction);
    }
    let local_ms = now_ms - start_ms - anim.delay * 1000.0;
    if local_ms < 0.0 {
        return (0.0, anim.current_direction);
    }
    let max_iterations = match &anim.iteration_state {
        KeyframesIterationState::Infinite(_) => f64::INFINITY,
        KeyframesIterationState::Finite(_, max) => *max,
    };
    let total = (local_ms / duration_ms).min(max_iterations);
    let iteration = if total.is_finite() {
        total.floor()
    } else {
        0.0
    };
    let mut fraction = total - iteration;
    if max_iterations.is_finite() && total == max_iterations {
        fraction = 1.0;
    }
    let forwards = match anim.direction {
        AnimationDirection::Normal => true,
        AnimationDirection::Reverse => false,
        AnimationDirection::Alternate | AnimationDirection::AlternateReverse => {
            let d = iteration + f64::from(anim.direction == AnimationDirection::AlternateReverse);
            d % 2.0 == 0.0
        }
    };
    let progress = if forwards { fraction } else { 1.0 - fraction };
    let direction = if forwards {
        AnimationDirection::Normal
    } else {
        AnimationDirection::Reverse
    };
    (progress.clamp(0.0, 1.0), direction)
}

fn sync_css(doc: &mut Document, now_ms: f64) -> bool {
    let animations = doc.animations().clone();
    let mut restyle: Vec<NodeId> = Vec::new();
    let mut running = false;
    let mut seen: Vec<(i32, i32, String)> = Vec::new();
    ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let mut sets = animations.sets.write();
        for (key, set) in sets.iter_mut() {
            let Some(node) = key_node(key) else {
                continue;
            };
            let pseudo = pseudo_index(key);
            for anim in set.animations.iter_mut() {
                let name = anim.name.to_string();
                let node_raw = node.raw() as i32;
                let index = match rt.css.iter().position(|r| {
                    r.node_raw == node_raw && r.pseudo == pseudo && r.name.as_str() == name.as_str()
                }) {
                    Some(index) => index,
                    None => {
                        let progress = initial_css_progress(anim);
                        let playing = matches!(
                            &anim.state,
                            AnimationState::Running | AnimationState::Pending
                        );
                        let duration_ms = anim.duration * 1000.0;
                        rt.css.push(CssRun {
                            node_raw,
                            pseudo,
                            name: name.clone(),
                            playing,
                            start_ms: now_ms - progress * duration_ms,
                            progress,
                        });
                        rt.css.len() - 1
                    }
                };
                let entry = &mut rt.css[index];
                if entry.playing {
                    let (progress, direction) = css_progress_at(anim, entry.start_ms, now_ms);
                    entry.progress = progress;
                    anim.current_direction = direction;
                    running = true;
                }
                anim.state = AnimationState::Paused(entry.progress);
                seen.push((node_raw, pseudo, name));
                if !restyle.contains(&node) {
                    restyle.push(node);
                }
            }
        }
        rt.css.retain(|run| {
            seen.iter().any(|(node_raw, pseudo, name)| {
                *node_raw == run.node_raw && *pseudo == run.pseudo && name == &run.name
            })
        });
    });
    for node in restyle {
        if let Some(el) = doc.element_mut(node) {
            el.set_may_have_animations();
        }
        doc.set_restyle_hint(node, RestyleHint::RESTYLE_SELF);
    }
    running
}

fn tick_waapi(doc: &mut Document, now_ms: f64) -> bool {
    let animations = doc.animations().clone();
    let mut restyle: Vec<NodeId> = Vec::new();
    let mut running = false;
    ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let mut sets = animations.sets.write();
        for effect in rt.effects.iter_mut() {
            if !doc.is_in_document(effect.target) {
                continue;
            }
            let local = if effect.canceled {
                None
            } else {
                effect.playback.local_time(now_ms)
            };
            let timing = computed_timing(&effect.timing, local, effect.playback.rate);
            let set = sets.entry(set_key(effect.target)).or_default();
            let fresh = ensure_script_animation(set, effect);
            let Some(entry) = set
                .script_animations
                .iter_mut()
                .find(|a| a.id() == u64::from(effect.id))
            else {
                continue;
            };
            if entry.set_progress(timing.progress) || fresh {
                restyle.push(effect.target);
            }
            running |= effect.is_running(now_ms, &timing);
        }
    });
    for node in restyle {
        if let Some(el) = doc.element_mut(node) {
            el.set_may_have_animations();
        }
        doc.set_restyle_hint(node, RestyleHint::RESTYLE_SELF);
    }
    running
}

fn ensure_script_animation(set: &mut ElementAnimationSet, effect: &ScriptEffect) -> bool {
    let id = u64::from(effect.id);
    if set.script_animations.iter().any(|a| a.id() == id) {
        return false;
    }
    let at = set.script_animations.partition_point(|a| a.id() < id);
    set.script_animations
        .insert(at, ScriptAnimation::new(id, effect.keyframes.clone()));
    true
}

fn prune_stale_effects(doc: &Document) {
    let animations = doc.animations().clone();
    ANIM.with(|cell| {
        let mut rt = cell.borrow_mut();
        let sets = animations.sets.read();
        rt.effects.retain(|effect| {
            let key = set_key(effect.target);
            sets.get(&key).is_some_and(|set| {
                set.script_animations
                    .iter()
                    .any(|a| a.id() == u64::from(effect.id))
            })
        });
    });
}

fn collect_css_animations(doc: &Document, root: Option<(NodeId, bool)>) -> Vec<CssAnimData> {
    let runs: Vec<(i32, i32, String, bool)> = ANIM.with(|cell| {
        cell.borrow()
            .css
            .iter()
            .map(|run| (run.node_raw, run.pseudo, run.name.clone(), run.playing))
            .collect()
    });
    let sets = doc.animations().sets.read();
    let mut out = Vec::new();
    for (key, set) in sets.iter() {
        let Some(node) = key_node(key) else {
            continue;
        };
        if !doc.is_in_document(node) {
            continue;
        }
        if let Some((root_node, subtree)) = root {
            let included =
                node == root_node || (subtree && doc.is_descendant_of(node, root_node, false));
            if !included {
                continue;
            }
        }
        let pseudo = pseudo_index(key);
        for anim in &set.animations {
            if anim.state == AnimationState::Canceled {
                continue;
            }
            let end_time = match &anim.iteration_state {
                KeyframesIterationState::Infinite(_) => f64::INFINITY,
                KeyframesIterationState::Finite(_, max) => {
                    (anim.delay + anim.duration * *max) * 1000.0
                }
            };
            let name = anim.name.to_string();
            let node_raw = node.raw() as i32;
            let playing = runs
                .iter()
                .find(|(run_node, run_pseudo, run_name, _)| {
                    *run_node == node_raw && *run_pseudo == pseudo && run_name == &name
                })
                .map(|(_, _, _, playing)| *playing);
            let play_state = match playing {
                Some(true) => "running",
                Some(false) => "paused",
                None => match &anim.state {
                    AnimationState::Running | AnimationState::Pending => "running",
                    AnimationState::Paused(_) => "paused",
                    AnimationState::Finished => "finished",
                    AnimationState::Canceled => "idle",
                },
            };
            out.push(CssAnimData {
                node_raw,
                pseudo,
                name,
                end_time,
                play_state,
            });
        }
    }
    out
}

fn collect_waapi_animations(doc: &Document, root: Option<(NodeId, bool)>) -> Vec<WaapiAnimData> {
    let mut out = Vec::new();
    ANIM.with(|cell| {
        let rt = cell.borrow();
        for effect in &rt.effects {
            if effect.canceled || !doc.is_in_document(effect.target) {
                continue;
            }
            if let Some((root_node, subtree)) = root {
                let included = effect.target == root_node
                    || (subtree && doc.is_descendant_of(effect.target, root_node, false));
                if !included {
                    continue;
                }
            }
            let timing = computed_timing(&effect.timing, None, effect.playback.rate);
            let play_state = if effect.playback.hold_ms.is_some() {
                "paused"
            } else {
                "running"
            };
            out.push(WaapiAnimData {
                id: effect.id as i32,
                node_raw: effect.target.raw() as i32,
                end_time: timing.end_time,
                play_state,
            });
        }
    });
    out
}

fn key_node(key: &AnimationSetKey) -> Option<NodeId> {
    u32::try_from(key.node.id()).ok().and_then(NodeId::from_raw)
}

fn pseudo_index(key: &AnimationSetKey) -> i32 {
    key.pseudo_element.map(|p| p.index() as i32).unwrap_or(-1)
}

fn set_key(node: NodeId) -> AnimationSetKey {
    AnimationSetKey::new_for_non_pseudo(OpaqueNode(node.raw() as usize))
}

impl Playback {
    fn local_time(&self, now_ms: f64) -> Option<f64> {
        self.hold_ms
            .or_else(|| self.start_ms.map(|start| (now_ms - start) * self.rate))
    }
}

impl ScriptEffect {
    fn is_running(&self, now_ms: f64, timing: &ComputedTiming) -> bool {
        if self.canceled
            || self.playback.hold_ms.is_some()
            || self.playback.start_ms.is_none()
            || self.playback.rate == 0.0
        {
            return false;
        }
        let Some(local) = self.playback.local_time(now_ms) else {
            return false;
        };
        if self.playback.rate > 0.0 {
            local < timing.end_time
        } else {
            local > 0.0
        }
    }
}

fn parse_easing(text: &str) -> Result<ComputedTimingFunction, String> {
    let url = UrlExtraData::from(url::Url::parse("about:kitesurf-easing").expect("static url"));
    let context = ParserContext::new(
        Origin::Author,
        &url,
        None,
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        Default::default(),
        None,
        None,
        Default::default(),
    );
    let mut parser = Parser::new(text);
    parser
        .parse_entirely(|p| TimingFunction::parse(&context, p))
        .map(|t| t.to_computed_value_without_context())
        .map_err(|_| format!("'{text}' is not a valid value for easing"))
}

fn computed_timing(t: &Timing, local_time: Option<f64>, rate: f64) -> ComputedTiming {
    let active_duration = if t.duration == 0.0 || t.iterations == 0.0 {
        0.0
    } else {
        t.duration * t.iterations
    };
    let end_time = (t.delay + active_duration + t.end_delay).max(0.0);
    let Some(local) = local_time else {
        return ComputedTiming {
            end_time,
            progress: None,
        };
    };
    let before_active = t.delay.min(end_time).max(0.0);
    let active_after = (t.delay + active_duration).min(end_time).max(0.0);
    let backwards = rate < 0.0;
    let phase = if local < before_active || (backwards && local == before_active) {
        Phase::Before
    } else if local > active_after || (!backwards && local >= active_after) {
        Phase::After
    } else {
        Phase::Active
    };
    let active_time = match phase {
        Phase::Before => {
            matches!(t.fill, Fill::Backwards | Fill::Both).then(|| (local - t.delay).max(0.0))
        }
        Phase::Active => Some(local - t.delay),
        Phase::After => matches!(t.fill, Fill::Forwards | Fill::Both)
            .then(|| (local - t.delay).min(active_duration).max(0.0)),
    };
    let Some(active_time) = active_time else {
        return ComputedTiming {
            end_time,
            progress: None,
        };
    };
    let overall = if t.duration == 0.0 {
        if phase == Phase::Before {
            0.0
        } else {
            t.iterations
        }
    } else {
        active_time / t.duration
    } + t.iteration_start;
    let mut simple = if overall.is_infinite() {
        t.iteration_start % 1.0
    } else {
        overall % 1.0
    };
    if simple == 0.0
        && matches!(phase, Phase::Active | Phase::After)
        && active_time == active_duration
        && t.iterations != 0.0
    {
        simple = 1.0;
    }
    let current_iteration = if phase == Phase::After && t.iterations.is_infinite() {
        f64::INFINITY
    } else if simple == 1.0 {
        overall.floor() - 1.0
    } else {
        overall.floor()
    };
    let forwards = match t.direction {
        Direction::Normal => true,
        Direction::Reverse => false,
        Direction::Alternate | Direction::AlternateReverse => {
            let d = current_iteration + f64::from(t.direction == Direction::AlternateReverse);
            d.is_infinite() || d % 2.0 == 0.0
        }
    };
    let directed = if forwards { simple } else { 1.0 - simple };
    let before_flag =
        if (phase == Phase::Before && forwards) || (phase == Phase::After && !forwards) {
            BeforeFlag::Set
        } else {
            BeforeFlag::Unset
        };
    let progress = t.easing.calculate_output(directed, before_flag, 1e-7);
    ComputedTiming {
        end_time,
        progress: Some(progress),
    }
}

fn parse_timing(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    options: Value,
) -> Result<Timing, JsError> {
    let easing = parse_easing("linear").expect("linear easing parses");
    let mut timing = Timing {
        delay: 0.0,
        end_delay: 0.0,
        duration: 0.0,
        iterations: 1.0,
        iteration_start: 0.0,
        direction: Direction::Normal,
        fill: Fill::None,
        easing,
    };
    if let Some(duration) = options.as_f64() {
        timing.duration = duration.max(0.0);
        return Ok(timing);
    }
    if !options.is_object() {
        return Ok(timing);
    }
    timing.delay = prop_number(vm, host, options, "delay", 0.0);
    timing.end_delay = prop_number(vm, host, options, "endDelay", 0.0);
    timing.iterations = prop_number(vm, host, options, "iterations", 1.0);
    timing.iteration_start = prop_number(vm, host, options, "iterationStart", 0.0);
    if let Ok(v) = get_prop(vm, host, options, "duration")
        && !v.is_string()
    {
        timing.duration = v.as_f64().unwrap_or(0.0).max(0.0);
    }
    if let Ok(v) = get_prop(vm, host, options, "direction")
        && !v.is_undefined()
    {
        timing.direction = parse_direction(&str_of(vm, host, v));
    }
    if let Ok(v) = get_prop(vm, host, options, "fill")
        && !v.is_undefined()
    {
        timing.fill = parse_fill(&str_of(vm, host, v));
    }
    if let Ok(v) = get_prop(vm, host, options, "easing")
        && !v.is_undefined()
    {
        let text = str_of(vm, host, v);
        timing.easing =
            parse_easing(&text).map_err(|msg| JsError::new(ErrorKind::TypeError, msg))?;
    }
    Ok(timing)
}

fn prop_number(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
    default: f64,
) -> f64 {
    match get_prop(vm, host, obj, name) {
        Ok(v) if !v.is_undefined() && !v.is_null() => v.as_f64().unwrap_or(default),
        _ => default,
    }
}

fn parse_direction(value: &str) -> Direction {
    match value {
        "reverse" => Direction::Reverse,
        "alternate" => Direction::Alternate,
        "alternate-reverse" => Direction::AlternateReverse,
        _ => Direction::Normal,
    }
}

fn parse_fill(value: &str) -> Fill {
    match value {
        "forwards" => Fill::Forwards,
        "backwards" => Fill::Backwards,
        "both" => Fill::Both,
        _ => Fill::None,
    }
}

fn read_keyframes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Vec<KeyframeInput> {
    if !value.is_object() {
        return Vec::new();
    }
    let length = get_prop(vm, host, value, "length")
        .ok()
        .and_then(|v| v.as_f64());
    match length {
        Some(len) if len.is_finite() && len >= 0.0 => {
            read_array_keyframes(vm, host, value, len as usize)
        }
        _ => read_object_keyframes(vm, host, value),
    }
}

fn read_array_keyframes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    len: usize,
) -> Vec<KeyframeInput> {
    let len = len.min(1024);
    let mut frames = Vec::with_capacity(len);
    for index in 0..len {
        let frame =
            get_element(vm, host, value, Value::from_i32(index as i32)).unwrap_or(Value::UNDEFINED);
        if frame.is_object() {
            frames.push(read_frame(vm, host, frame));
        }
    }
    assign_offsets(&mut frames);
    frames
}

fn read_frame(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, frame: Value) -> KeyframeInput {
    let offset = get_prop(vm, host, frame, "offset")
        .ok()
        .and_then(|v| v.as_f64())
        .map(|n| n.clamp(0.0, 1.0) as f32);
    let easing = get_prop(vm, host, frame, "easing")
        .ok()
        .filter(|v| !v.is_undefined())
        .map(|v| str_of(vm, host, v))
        .filter(|s| !s.is_empty());
    let mut props = Vec::new();
    let keys = own_enumerable_keys(vm, host, frame).unwrap_or_default();
    let names: Vec<String> = keys
        .into_iter()
        .filter(|k| k.is_string())
        .map(|k| with_js_str(vm, k, |s| s.to_owned()))
        .collect();
    for name in names {
        if matches!(name.as_str(), "offset" | "easing" | "composite") {
            continue;
        }
        let Ok(v) = get_prop(vm, host, frame, &name) else {
            continue;
        };
        if v.is_undefined() || v.is_null() || v.is_object() {
            continue;
        }
        props.push((css_property_name(&name), str_of(vm, host, v)));
    }
    KeyframeInput {
        offset,
        easing,
        props,
    }
}

fn read_object_keyframes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Vec<KeyframeInput> {
    let keys = own_enumerable_keys(vm, host, value).unwrap_or_default();
    let names: Vec<String> = keys
        .into_iter()
        .filter(|k| k.is_string())
        .map(|k| with_js_str(vm, k, |s| s.to_owned()))
        .collect();
    let mut frames: Vec<KeyframeInput> = Vec::new();
    for name in names {
        if matches!(name.as_str(), "offset" | "easing" | "composite") {
            continue;
        }
        let Ok(list) = get_prop(vm, host, value, &name) else {
            continue;
        };
        let Some(len) = get_prop(vm, host, list, "length")
            .ok()
            .and_then(|v| v.as_f64())
        else {
            continue;
        };
        let len = (len.max(0.0) as usize).min(1024);
        if frames.len() < len {
            frames.resize_with(len, || KeyframeInput {
                offset: None,
                easing: None,
                props: Vec::new(),
            });
        }
        let prop = css_property_name(&name);
        for (index, frame) in frames.iter_mut().enumerate().take(len) {
            let Ok(item) = get_element(vm, host, list, Value::from_i32(index as i32)) else {
                continue;
            };
            if item.is_undefined() || item.is_null() || item.is_object() {
                continue;
            }
            frame.props.push((prop.clone(), str_of(vm, host, item)));
        }
    }
    assign_offsets(&mut frames);
    frames
}

fn assign_offsets(frames: &mut [KeyframeInput]) {
    let count = frames.len();
    for (index, frame) in frames.iter_mut().enumerate() {
        if frame.offset.is_none() {
            frame.offset = Some(if count <= 1 {
                0.0
            } else {
                index as f32 / (count - 1) as f32
            });
        }
    }
}

fn css_property_name(name: &str) -> String {
    if name.starts_with("--") || name.contains('-') {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len() + 4);
    for ch in name.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn build_keyframes(
    doc: &Document,
    frames: &[KeyframeInput],
) -> Result<Arc<KeyframesAnimation>, String> {
    let url = UrlExtraData::from(doc.base_url().clone());
    let lock = doc.shared_lock();
    let mut keyframes = Vec::with_capacity(frames.len());
    for frame in frames {
        let offset = frame.offset.unwrap_or(0.0).clamp(0.0, 1.0);
        let mut block = PropertyDeclarationBlock::new();
        for (name, value) in &frame.props {
            add_keyframe_decl(&mut block, name, value, &url);
        }
        if let Some(easing) = &frame.easing {
            parse_easing(easing)?;
            add_keyframe_decl(&mut block, "animation-timing-function", easing, &url);
        }
        let keyframe = Keyframe {
            selector: KeyframeSelectors::new_for_unit_testing(vec![KeyframePercentage::new(
                offset,
            )]),
            block: Arc::new(lock.wrap(block)),
            source_location: SourceLocation { line: 0, column: 0 },
        };
        keyframes.push(Arc::new(lock.wrap(keyframe)));
    }
    let guard = lock.read();
    Ok(Arc::new(KeyframesAnimation::from_keyframes(
        &keyframes, None, &guard,
    )))
}

fn add_keyframe_decl(
    block: &mut PropertyDeclarationBlock,
    name: &str,
    value: &str,
    url: &UrlExtraData,
) {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(name) else {
        return;
    };
    let mut declarations = SourcePropertyDeclaration::default();
    let parsed = parse_one_declaration_into(
        &mut declarations,
        id,
        value,
        Origin::Author,
        url,
        None,
        ParsingMode::DEFAULT,
        QuirksMode::NoQuirks,
        CssRuleType::Keyframe,
    );
    if parsed.is_ok() {
        block.extend(declarations.drain(), Importance::Normal);
    }
}

pub(super) fn document_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let doc_node = with_state_mut(|s| s.page.doc.create_node(NodeKind::Document));
    let doc_val = wrap_node(vm, doc_node);
    let doc_proto = global_proto(vm, host, "Document");
    set_reflector_proto(vm, doc_val, doc_proto);
    set_internal(vm, host, doc_val, "__ks_detached_document", Value::TRUE);
    set_internal(vm, host, doc_val, "__ks_xml_document", Value::TRUE);
    let ct = str_value(vm, "application/xml");
    set_internal(vm, host, doc_val, "__ks_content_type", ct);
    Ok(doc_val)
}
