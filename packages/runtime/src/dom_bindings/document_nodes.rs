// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document node creation, queries, writing, range and event factory methods.

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::flat_tree::flat_parent;
use wave_dom::parse::{ParseMode, ParseOptions, parse_with_options};
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::geometry::PhysicalPoint;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, install_data, make_js_array, type_error, with_state, with_state_mut};
use crate::strings::with_js_str;
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::collections::bump_dom_epoch;
use super::document::{doc_live_collection, doc_root_for_this, is_main_doc_this};
use super::document_fragments::{
    ShadowMeta, apply_declarative_shadow_roots, mark_subtree_scripts_started, write_shadow_meta,
};
use super::document_impl::{set_owner_document_recursive, validate_qualified_name};
use super::element_ops::selector_error;
use super::helpers::{
    arg, arg_bool, arg_f64, arg_str, arg_u32, bool_of, get_internal, get_prop, global_proto,
    hidden_proto, is_fragment, make_plain_object_with_proto, node_kind, node_list_value, opt_str,
    parent_of, resolved_promise, set_internal, set_prop, set_reflector_proto, str_of, str_value,
    this_node, throw_dom_exception, try_str_of, wrap_node, wrap_opt,
};
use super::mutation::{
    dom_insert_before, dom_remove_child, parse_html_fragment_nodes, remove_all_children,
    unwrap_body_document_nodes,
};
use super::named_props::sync_named_properties;

pub(super) use super::animations::{animate_element, doc_get_animations, element_animations};

pub(super) fn doc_create_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let raw = arg_str(vm, host, args, 0);
    if !super::document_impl::is_valid_element_local_name(&raw) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The element local name is not valid.",
        ));
    }
    let main_doc = is_main_doc_this(vm, this);
    let is_xml = !main_doc && get_internal(vm, host, this, "__ks_xml_document").is_some();
    let detached = !main_doc && get_internal(vm, host, this, "__ks_detached_document").is_some();
    let options = arg(args, 1);
    let is_value = if options.is_object() {
        let value = get_prop(vm, host, options, "is")?;
        if value.is_nullish() {
            None
        } else {
            let text = try_str_of(vm, host, value)?;
            (!text.is_empty()).then_some(text)
        }
    } else {
        None
    };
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
            if let Some(is_value) = &is_value {
                s.page.doc.set_is_value(node, is_value);
            }
            node
        }
    });
    let val = wrap_node(vm, node);
    if is_xml {
        let proto = with_state(|s| s.protos.element);
        set_reflector_proto(vm, val, proto);
    } else if !detached {
        let lower = raw.to_ascii_lowercase();
        crate::web_apis::maybe_upgrade_custom_element(vm, host, node, &lower);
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
    let ns_uri = opt_str(vm, host, args, 0).filter(|uri| !uri.is_empty());
    let qualified = arg_str(vm, host, args, 1);
    let (prefix, local) = validate_qualified_name(vm, host, &qualified, ns_uri.as_deref())?;
    let detached = !is_main_doc_this(vm, this)
        && get_internal(vm, host, this, "__ks_detached_document").is_some();
    let ns_id = match ns_uri.as_deref() {
        Some("http://www.w3.org/1999/xhtml") => NamespaceId::Html,
        Some("http://www.w3.org/2000/svg") => NamespaceId::Svg,
        Some("http://www.w3.org/1998/Math/MathML") => NamespaceId::MathMl,
        Some("http://www.w3.org/1999/xlink") => NamespaceId::XLink,
        Some("http://www.w3.org/XML/1998/namespace") => NamespaceId::Xml,
        Some("http://www.w3.org/2000/xmlns/") => NamespaceId::Xmlns,
        Some(_) => NamespaceId::Custom,
        None => NamespaceId::None,
    };
    let prefix_atom = prefix.as_deref().map(markup5ever::Prefix::from);
    let custom_ns = if ns_id == NamespaceId::Custom {
        ns_uri.clone()
    } else {
        None
    };
    let is_template = local.eq_ignore_ascii_case("template");
    let node = with_state_mut(|s| {
        s.page.dom_ops += 1;
        if ns_id.is_html() && !s.page.has_any_iframe && local.eq_ignore_ascii_case("iframe") {
            s.page.has_any_iframe = true;
        }
        let node = s
            .page
            .doc
            .create_element(LocalName::from(local.as_str()), ns_id, prefix_atom);
        if let Some(uri) = custom_ns.as_deref() {
            s.page
                .doc
                .set_element_custom_namespace(node, markup5ever::Namespace::from(uri));
        }
        if is_template {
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
    let found = with_state_mut(|s| s.page.query_selector(root, &selector))
        .map_err(|msg| selector_error(vm, host, msg))?;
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
    let found = with_state_mut(|s| s.page.query_selector_all(root, &selector))
        .map_err(|msg| selector_error(vm, host, msg))?;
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
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Err(type_error("importNode requires a Node"));
    };
    let kind = node_kind(vm, node);
    if kind == Some(NodeKind::ShadowRoot)
        || (kind == Some(NodeKind::Document) && !is_fragment(vm, node))
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "Documents and shadow roots cannot be imported.",
        ));
    }
    let deep = arg_bool(vm, args, 1);
    let cloned = super::node::clone_node_with_clonable_shadows(vm, host, node, deep);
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
    if node_kind(vm, node) == Some(NodeKind::ShadowRoot) {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Shadow roots cannot be adopted.",
        ));
    }
    if let Some(parent) = parent_of(vm, node) {
        dom_remove_child(vm, host, parent, node)?;
    }
    set_owner_document_recursive(vm, host, node, this);
    Ok(value)
}
/// Parses an HTML document string into a detached `Document` with declarative shadow roots.
pub(super) fn doc_parse_html_unsafe(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let html = str_of(vm, host, arg(args, 0));
    let (base_url, viewport) = with_state(|s| (s.url.clone(), s.page.doc.viewport()));
    let opts = ParseOptions {
        mode: ParseMode::Html,
        scripting_enabled: false,
    };
    let parsed = parse_with_options(&html, base_url, viewport, opts);
    let quirks = parsed.is_quirks_mode();
    let mut copied_nodes: Vec<NodeId> = Vec::new();
    let mut shadow_metas: Vec<(NodeId, NodeId, ShadowMeta)> = Vec::new();
    let doc_node = with_state_mut(|s| {
        let dst = &mut s.page.doc;
        let doc_node = dst.create_node(NodeKind::Document);
        copy_parsed_children(
            dst,
            &parsed,
            parsed.root(),
            doc_node,
            &mut copied_nodes,
            &mut shadow_metas,
        );
        doc_node
    });
    let doc_val = wrap_node(vm, doc_node);
    set_internal(vm, host, doc_val, "__ks_detached_document", Value::TRUE);
    set_internal(
        vm,
        host,
        doc_val,
        "__ks_allow_declarative_shadow_roots",
        Value::TRUE,
    );
    let content_type = str_value(vm, "text/html");
    set_internal(vm, host, doc_val, "__ks_content_type", content_type);
    if let Some(obj) = doc_val.as_object() {
        let mode = if quirks { "BackCompat" } else { "CSS1Compat" };
        let mode_val = str_value(vm, mode);
        install_data(vm, host, obj, "compatMode", mode_val, true, false, true);
    }
    apply_declarative_shadow_roots(vm, host, doc_node);
    mark_subtree_scripts_started(doc_node);
    let mut stack = with_state(|s| s.page.doc.children(doc_node));
    while let Some(node) = stack.pop() {
        let value = wrap_node(vm, node);
        set_internal(vm, host, value, "__ks_owner_document", doc_val);
        let extra = with_state(|s| {
            (
                s.page.doc.children(node),
                s.page.doc.attached_shadow_root_id(node),
                s.page.doc.template_contents(node),
            )
        });
        stack.extend(extra.0);
        if let Some(shadow) = extra.1 {
            stack.push(shadow);
        }
        if let Some(contents) = extra.2 {
            stack.push(contents);
        }
    }
    let _ = copied_nodes;
    for (root, host_node, meta) in shadow_metas {
        write_shadow_meta(vm, host, host_node, root, meta);
    }
    Ok(doc_val)
}

fn push_parsed_pairs(
    src: &Document,
    src_parent: NodeId,
    dst_parent: NodeId,
    stack: &mut Vec<(NodeId, NodeId)>,
) {
    for child in src.children(src_parent).into_iter().rev() {
        stack.push((child, dst_parent));
    }
}

fn copy_parsed_children(
    dst: &mut Document,
    src: &Document,
    src_parent: NodeId,
    dst_parent: NodeId,
    copied: &mut Vec<NodeId>,
    metas: &mut Vec<(NodeId, NodeId, ShadowMeta)>,
) {
    let mut stack = Vec::new();
    push_parsed_pairs(src, src_parent, dst_parent, &mut stack);
    while let Some((node, parent)) = stack.pop() {
        if let Some(copied_node) = copy_parsed_node(dst, src, node, copied, metas, &mut stack) {
            dst.append_child(parent, copied_node);
        }
    }
}

fn copy_parsed_attrs(dst: &mut Document, src: &Document, src_node: NodeId, dst_node: NodeId) {
    let Some(el) = src.element(src_node) else {
        return;
    };
    let pool = src.attr_pool();
    let strings = src.strings();
    for (index, entry) in el.attrs(pool).iter().enumerate() {
        let slot = el.attr_start + index as u32;
        let prefix = pool.prefix(slot).cloned();
        let custom = pool.custom_attr_ns(slot).cloned();
        let value = strings.get(entry.value);
        let local = pool.names.name(entry.name).clone();
        let ns = entry.name.ns();
        if ns == NamespaceId::Custom {
            dst.set_attr_with_custom_ns(dst_node, local, ns, prefix, custom.as_ref(), value);
        } else {
            dst.set_attr(dst_node, local, ns, prefix, value);
        }
    }
}

fn copy_parsed_node(
    dst: &mut Document,
    src: &Document,
    node: NodeId,
    copied: &mut Vec<NodeId>,
    metas: &mut Vec<(NodeId, NodeId, ShadowMeta)>,
    stack: &mut Vec<(NodeId, NodeId)>,
) -> Option<NodeId> {
    let kind = src.links(node)?.kind;
    let created = match kind {
        NodeKind::Element => {
            let (local, ns, prefix, custom_ns) = {
                let el = src.element(node)?;
                (
                    src.tag_name(el).clone(),
                    el.ns(),
                    el.prefix().cloned(),
                    el.custom_namespace().cloned(),
                )
            };
            let created = dst.create_element(local, ns, prefix);
            if ns == NamespaceId::Custom
                && let Some(custom) = custom_ns
            {
                dst.set_element_custom_namespace(created, custom);
            }
            copy_parsed_attrs(dst, src, node, created);
            copied.push(created);
            let is_template = ns.is_html()
                && src.element(node).is_some_and(|el| {
                    let name: &str = src.tag_name(el).as_ref();
                    name == "template"
                });
            if is_template && let Some(src_contents) = src.template_contents(node) {
                let dst_contents = dst.create_node(NodeKind::Document);
                dst.set_template_contents(created, Some(dst_contents));
                copied.push(dst_contents);
                push_parsed_pairs(src, src_contents, dst_contents, stack);
            }
            if let Some(src_shadow) = src.attached_shadow_root_id(node)
                && let Some(data) = src.shadow_root_data(src_shadow)
            {
                let mode = data.mode;
                let options = data.options;
                if let Some(dst_shadow) = dst.attach_shadow(created, mode) {
                    copied.push(dst_shadow);
                    metas.push((
                        dst_shadow,
                        created,
                        ShadowMeta {
                            delegates_focus: options.delegates_focus,
                            serializable: options.serializable,
                            clonable: options.clonable,
                            manual_slots: false,
                            imperative: false,
                        },
                    ));
                    push_parsed_pairs(src, src_shadow, dst_shadow, stack);
                }
            }
            push_parsed_pairs(src, node, created, stack);
            return Some(created);
        }
        NodeKind::Text => dst.create_text(src.text(node).unwrap_or("")),
        NodeKind::Comment => dst.create_comment(src.text(node).unwrap_or("")),
        NodeKind::DocumentType => {
            let (name, public_id, system_id) = {
                let info = src.doctype_info(node)?;
                (
                    info.name.clone(),
                    info.public_id.clone(),
                    info.system_id.clone(),
                )
            };
            dst.create_document_type(&name, &public_id, &system_id)
        }
        NodeKind::ProcessingInstruction => {
            let (target, data) = {
                let info = src.pi_info(node)?;
                (info.target.clone(), info.data.clone())
            };
            dst.create_processing_instruction(&target, &data)
        }
        _ => return None,
    };
    copied.push(created);
    Some(created)
}
/// Walks the flat tree from a hit node to the deepest element in `scope`'s tree.
fn scoped_hit_element(page: &WavePage, mut node: NodeId, scope: Option<NodeId>) -> Option<NodeId> {
    loop {
        if page.node_type(node) == 1 {
            let is_slot = page.local_name(node).is_some_and(|name| {
                let tag: &str = name.as_ref();
                tag == "slot"
            });
            let in_scope = match scope {
                Some(root) => page.doc.containing_shadow_root_id(node) == Some(root),
                None => page.doc.containing_shadow_root_id(node).is_none(),
            };
            if in_scope {
                if is_slot && let Some(parent) = flat_parent(&page.doc, node) {
                    node = parent;
                    continue;
                }
                return Some(node);
            }
        }
        node = flat_parent(&page.doc, node)?;
    }
}

/// Drops listeners, cached node objects and pending state tied to the replaced document.
fn purge_document_state(s: &mut WaveWindState) {
    let root = s.page.document_root();
    let mut nodes = s.page.get_elements_by_tag_name(root, "*");
    nodes.push(root);
    for node in nodes {
        s.events.remove_all_for_node(node);
    }
    s.host_objs.clear_node_caches();
    s.timers.entries.clear();
    s.observers = Default::default();
    s.text_drag_selection = None;
    s.scroll_x = 0.0;
    s.scroll_y = 0.0;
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
        s.page.doc.flush_slot_assignments();
        s.page.ensure_layout();
        let hits = s.page.layout.hit_test_stack(PhysicalPoint { x, y });
        for hit in hits {
            let Some(node) = hit.node_id else {
                continue;
            };
            if let Some(element) = scoped_hit_element(&s.page, node, None) {
                return Some(element);
            }
        }
        None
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
        s.page.doc.flush_slot_assignments();
        s.page.ensure_layout();
        let mut out = Vec::new();
        let hits = s.page.layout.hit_test_stack(PhysicalPoint { x, y });
        for hit in hits {
            let Some(start) = hit.node_id else {
                continue;
            };
            if let Some(node) = scoped_hit_element(&s.page, start, None)
                && !out.contains(&node)
            {
                out.push(node);
            }
        }
        out
    });
    let items: Vec<Value> = nodes.into_iter().map(|n| wrap_node(vm, n)).collect();
    Ok(make_js_array(vm, host, &items, None))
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

fn has_complete_doctype_tag(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let Some(start) = lower.find("<!doctype") else {
        return false;
    };
    let mut quote = 0u8;
    for &byte in &lower.as_bytes()[start + 9..] {
        if quote == 0 && (byte == b'"' || byte == b'\'') {
            quote = byte;
        } else if quote != 0 && byte == quote {
            quote = 0;
        } else if quote == 0 && byte == b'>' {
            return true;
        }
    }
    false
}

pub(super) fn doc_open(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !doc_is_main(vm, host, this) {
        let root = doc_root_for_this(vm, this);
        let _ = remove_all_children(vm, host, root);
        let css1 = str_value(vm, "CSS1Compat");
        set_internal(vm, host, this, "__ks_compat_mode", css1);
        crate::cdp::frames::set_doc_quirks(root, false);
        bump_dom_epoch();
        let empty_buf = str_value(vm, "");
        set_internal(vm, host, this, "__ks_open_write", Value::TRUE);
        set_internal(vm, host, this, "__ks_open_write_buf", empty_buf);
        set_internal(vm, host, this, "__ks_open_write_flushed", Value::FALSE);
        return Ok(this);
    }
    let url = with_state(|s| s.url.to_string());
    with_state_mut(|s| {
        purge_document_state(s);
        s.page.load_html("", &url);
        s.strings.clear_interned_cache();
        let root = s.page.document_root();
        let saved_doc = s.reflectors.get(root);
        s.reflectors.clear();
        if let Some(obj) = saved_doc {
            s.reflectors.insert(root, obj);
        }
        s.page.text = wave_text::TextContext::new();
        s.resources.apply_ua_fonts(&mut s.page.text.fonts);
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
    Ok(doc_val)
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
    let is_main = doc_is_main(vm, host, this);
    let doc_val = if is_main { current_doc_value(vm) } else { this };
    let open_write =
        get_internal(vm, host, doc_val, "__ks_open_write").is_some_and(|v| bool_of(vm, v));
    let lower = html.to_ascii_lowercase();
    let full_doc = lower.contains("<html") || lower.contains("<!doctype");
    if is_main && (open_write || full_doc) {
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
            purge_document_state(s);
            s.page.load_html(&buf, &url);
            s.strings.clear_interned_cache();
            let root = s.page.document_root();
            let saved_doc = s.reflectors.get(root);
            s.reflectors.clear();
            if let Some(obj) = saved_doc {
                s.reflectors.insert(root, obj);
            }
            s.page.text = wave_text::TextContext::new();
            s.resources.apply_ua_fonts(&mut s.page.text.fonts);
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
    if !is_main {
        let mut current_quirks = get_internal(vm, host, doc_val, "__ks_compat_mode")
            .filter(|v| v.is_string())
            .map(|v| with_js_str(vm, v, |s| s == "BackCompat"))
            .unwrap_or(false);
        if !open_write {
            let root = doc_root_for_this(vm, this);
            let _ = remove_all_children(vm, host, root);
            let css1 = str_value(vm, "CSS1Compat");
            set_internal(vm, host, doc_val, "__ks_compat_mode", css1);
            crate::cdp::frames::set_doc_quirks(root, false);
            bump_dom_epoch();
            current_quirks = false;
        }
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
        let root = doc_root_for_this(vm, this);
        let base_url = with_state(|s| s.url.to_string());
        let quirks = with_state_mut(|s| {
            crate::cdp::frames::reparse_detached_doc(&mut s.page, root, &buf, &base_url)
        });
        let next_quirks = if has_complete_doctype_tag(&buf) {
            quirks
        } else {
            current_quirks
        };
        let mode = if next_quirks {
            "BackCompat"
        } else {
            "CSS1Compat"
        };
        let mode_val = str_value(vm, mode);
        set_internal(vm, host, doc_val, "__ks_compat_mode", mode_val);
        crate::cdp::frames::set_doc_quirks(root, next_quirks);
        bump_dom_epoch();
        let buf_val = str_value(vm, &buf);
        set_internal(vm, host, doc_val, "__ks_open_write", Value::TRUE);
        set_internal(vm, host, doc_val, "__ks_open_write_buf", buf_val);
        set_internal(vm, host, doc_val, "__ks_open_write_flushed", Value::TRUE);
        return Ok(Value::UNDEFINED);
    }
    let root = doc_root_for_this(vm, this);
    let target = with_state(|s| {
        s.page
            .body_element_of(root)
            .or_else(|| s.page.document_element_of(root))
            .unwrap_or(root)
    });
    let nodes = parse_html_fragment_nodes(vm, target, &html);
    let nodes = unwrap_body_document_nodes(vm, nodes);
    let allow_shadow = doc_is_main(vm, host, this)
        || get_internal(vm, host, this, "__ks_allow_declarative_shadow_roots").is_some();
    for node in nodes {
        dom_insert_before(vm, host, target, node, None)?;
        if allow_shadow {
            apply_declarative_shadow_roots(vm, host, node);
        }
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
        let open_write =
            get_internal(vm, host, this, "__ks_open_write").is_some_and(|v| bool_of(vm, v));
        if open_write {
            let buf = get_internal(vm, host, this, "__ks_open_write_buf")
                .filter(|v| v.is_string())
                .map(|v| with_js_str(vm, v, |s| s.to_owned()))
                .unwrap_or_default();
            let root = doc_root_for_this(vm, this);
            let base_url = with_state(|s| s.url.to_string());
            let quirks = with_state_mut(|s| {
                crate::cdp::frames::reparse_detached_doc(&mut s.page, root, &buf, &base_url)
            });
            let mode = if quirks { "BackCompat" } else { "CSS1Compat" };
            let mode_val = str_value(vm, mode);
            set_internal(vm, host, this, "__ks_compat_mode", mode_val);
            crate::cdp::frames::set_doc_quirks(root, quirks);
            bump_dom_epoch();
            let empty_buf = str_value(vm, "");
            set_internal(vm, host, this, "__ks_open_write", Value::FALSE);
            set_internal(vm, host, this, "__ks_open_write_buf", empty_buf);
            set_internal(vm, host, this, "__ks_open_write_flushed", Value::FALSE);
        }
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
                purge_document_state(s);
                s.page.load_html(&buf, &url);
                s.strings.clear_interned_cache();
                let root = s.page.document_root();
                let saved_doc = s.reflectors.get(root);
                s.reflectors.clear();
                if let Some(obj) = saved_doc {
                    s.reflectors.insert(root, obj);
                }
                s.page.text = wave_text::TextContext::new();
                s.resources.apply_ua_fonts(&mut s.page.text.fonts);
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
