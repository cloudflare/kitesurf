// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document core getters, fonts, timeline, DocumentFragment and ShadowRoot bindings.

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{NodeId, NodeKind};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, install_method, make_js_array, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::collections::{collection_refresh_if_stale, make_collection_object};
use super::helpers::{
    arg, arg_str, attr_string, get_internal, global_proto, make_plain_object, noop_method,
    resolved_promise, set_attr_raw, set_internal, str_of, str_value, throw_dom_exception,
    wrap_node, wrap_opt,
};
use super::html_elements::style_sheet_object;

pub(super) fn doc_root_for_this(vm: &Vm, this: Value) -> NodeId {
    WaveWindState::unwrap_node(vm, this).unwrap_or_else(|| with_state(|s| s.page.document_root()))
}

pub(super) fn is_main_doc_this(vm: &Vm, this: Value) -> bool {
    WaveWindState::unwrap_node(vm, this)
        .is_some_and(|node| with_state(|s| node == s.page.document_root()))
}

pub(super) fn doc_document_element(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let node = with_state(|s| s.page.document_element_of(root));
    Ok(wrap_opt(vm, node))
}
pub(super) fn doc_head(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let node = with_state(|s| s.page.head_element_of(root));
    Ok(wrap_opt(vm, node))
}
pub(super) fn doc_body(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let node = with_state(|s| s.page.body_element_of(root));
    Ok(wrap_opt(vm, node))
}
pub(super) fn doc_doctype(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let node = with_state(|s| {
        s.page.child_nodes(root).into_iter().find(|&n| {
            s.page
                .doc
                .links(n)
                .is_some_and(|l| l.kind == NodeKind::DocumentType)
        })
    });
    Ok(wrap_opt(vm, node))
}
/// Collapses ASCII whitespace runs to a single space and trims the ends.
pub(super) fn collapse_ascii_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if matches!(ch, '\t' | '\n' | '\x0C' | '\r' | ' ') {
            pending_space = true;
        } else {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        }
    }
    out
}

pub(super) fn element_ns_and_name(_vm: &Vm, node: NodeId) -> (Option<NamespaceId>, String) {
    with_state(|s| {
        let ns = s.page.namespace(node);
        let name = s
            .page
            .local_name(node)
            .map(|n| n.to_string())
            .unwrap_or_default();
        (ns, name)
    })
}

fn find_html_title(page: &WavePage, root: NodeId) -> Option<NodeId> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if page.node_type(node) == 1
            && page.namespace(node) == Some(NamespaceId::Html)
            && page.local_name(node).is_some_and(|name| name == "title")
        {
            return Some(node);
        }
        let mut children = page.child_nodes(node);
        children.reverse();
        stack.extend(children);
    }
    None
}

fn find_svg_title_child(page: &WavePage, root: NodeId) -> Option<NodeId> {
    page.element_children(root).into_iter().find(|&child| {
        page.namespace(child) == Some(NamespaceId::Svg)
            && page.local_name(child).is_some_and(|name| name == "title")
    })
}

fn create_title_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    doc_val: Value,
    parent: NodeId,
    namespace: NamespaceId,
    prepend: bool,
) -> NodeId {
    let node = with_state_mut(|s| {
        let el = s
            .page
            .doc
            .create_element(LocalName::from("title"), namespace, None);
        if prepend {
            let first = s.page.first_child(parent);
            s.page.insert_before(parent, el, first);
        } else {
            s.page.doc.append_child(parent, el);
        }
        el
    });
    let val = wrap_node(vm, node);
    set_internal(vm, host, val, "__ks_owner_document", doc_val);
    node
}

pub(super) fn doc_title_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let Some(de) = with_state(|s| s.page.document_element_of(root)) else {
        return Ok(str_value(vm, ""));
    };
    let (de_ns, de_name) = element_ns_and_name(vm, de);
    let title_node = with_state(|s| {
        if de_ns == Some(NamespaceId::Svg) && de_name == "svg" {
            find_svg_title_child(&s.page, de)
        } else {
            find_html_title(&s.page, root)
        }
    });
    let Some(title_node) = title_node else {
        return Ok(str_value(vm, ""));
    };
    let text = with_state(|s| s.page.text_content(title_node));
    Ok(str_value(vm, &collapse_ascii_whitespace(&text)))
}

pub(super) fn doc_title_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let title = str_of(vm, host, arg(args, 0));
    let root = doc_root_for_this(vm, this);
    let Some(de) = with_state(|s| s.page.document_element_of(root)) else {
        return Ok(Value::UNDEFINED);
    };
    let (de_ns, de_name) = element_ns_and_name(vm, de);
    if de_ns == Some(NamespaceId::Svg) && de_name == "svg" {
        let existing = with_state(|s| find_svg_title_child(&s.page, de));
        let title_node = match existing {
            Some(node) => node,
            None => create_title_node(vm, host, this, de, NamespaceId::Svg, true),
        };
        with_state_mut(|s| s.page.set_text_content(title_node, &title));
        return Ok(Value::UNDEFINED);
    }
    if de_ns == Some(NamespaceId::Html) && de_name == "html" {
        let existing = with_state(|s| find_html_title(&s.page, root));
        let title_node = match existing {
            Some(node) => node,
            None => {
                let Some(head) = with_state(|s| s.page.head_element_of(root)) else {
                    return Ok(Value::UNDEFINED);
                };
                create_title_node(vm, host, this, head, NamespaceId::Html, false)
            }
        };
        with_state_mut(|s| s.page.set_text_content(title_node, &title));
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn doc_url_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !is_main_doc_this(vm, this)
        && get_internal(vm, host, this, "__ks_detached_document").is_some()
    {
        return Ok(str_value(vm, "about:blank"));
    }
    let url = with_state(|s| s.url.to_string());
    Ok(str_value(vm, &url))
}
pub(super) fn doc_base_uri(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !is_main_doc_this(vm, this)
        && get_internal(vm, host, this, "__ks_detached_document").is_some()
    {
        return Ok(str_value(vm, "about:blank"));
    }
    let url = with_state(|s| s.page.doc.base_url().to_string());
    Ok(str_value(vm, &url))
}
pub(super) fn doc_cookie_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !with_state(|s| s.sandbox.same_origin) {
        let message = "Failed to read the 'cookie' property from 'Document': The document is sandboxed and lacks the 'allow-same-origin' flag.";
        return Err(throw_dom_exception(vm, host, "SecurityError", message));
    }
    let cookie = with_state(|s| s.cookie.clone());
    Ok(str_value(vm, &cookie))
}
pub(super) fn doc_cookie_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if !with_state(|s| s.sandbox.same_origin) {
        let message = "Failed to set the 'cookie' property on 'Document': The document is sandboxed and lacks the 'allow-same-origin' flag.";
        return Err(throw_dom_exception(vm, host, "SecurityError", message));
    }
    let value = arg_str(vm, host, args, 0);
    with_state_mut(|s| {
        s.cookie_writes.push(value.clone());
        if s.cookie.is_empty() {
            s.cookie = value;
        } else if !value.is_empty() {
            s.cookie.push_str("; ");
            s.cookie.push_str(&value);
        }
    });
    Ok(Value::UNDEFINED)
}
pub(super) fn doc_default_view(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(view) = get_internal(vm, host, this, "__ks_default_view")
        && view.is_object()
    {
        return Ok(view);
    }
    if !is_main_doc_this(vm, this)
        && get_internal(vm, host, this, "__ks_detached_document").is_some()
    {
        return Ok(Value::NULL);
    }
    Ok(vm.global_object.map_or(Value::NULL, Value::from_object))
}
pub(super) fn doc_location(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !is_main_doc_this(vm, this)
        && get_internal(vm, host, this, "__ks_detached_document").is_some()
    {
        return Ok(Value::NULL);
    }
    let loc = with_state(|s| s.location_obj);
    Ok(loc.map_or(Value::NULL, Value::from_object))
}
pub(super) fn doc_style_sheets(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let root = with_state(|s| s.page.document_root());
    let mut items = Vec::new();
    let styles = with_state(|s| s.page.get_elements_by_tag_name(root, "style"));
    for node in styles {
        let css = with_state(|s| s.page.text_content(node));
        let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
        items.push(style_sheet_object(vm, host, node, None, &css, disabled));
    }
    let links = with_state(|s| s.page.get_elements_by_tag_name(root, "link"));
    for node in links {
        let rel = attr_string(vm, node, "rel").unwrap_or_default();
        if !rel
            .split_ascii_whitespace()
            .any(|t| t.eq_ignore_ascii_case("stylesheet"))
        {
            continue;
        }
        let href = attr_string(vm, node, "href").map(|raw| {
            with_state(|s| s.resolve_url(&raw))
                .map(|u| u.to_string())
                .unwrap_or(raw)
        });
        let css = if let Some(ref url) = href {
            match with_state_mut(|s| s.fetch_resource("GET", url)) {
                Some(resp) if resp.status < 400 => String::from_utf8_lossy(&resp.body).into_owned(),
                _ => String::new(),
            }
        } else {
            String::new()
        };
        let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
        items.push(style_sheet_object(vm, host, node, href, &css, disabled));
    }
    Ok(make_js_array(vm, host, &items, None))
}

pub(super) fn doc_live_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    key: &str,
    kind: &str,
    named: bool,
    collection: bool,
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let (obj, created) = match get_internal(vm, host, this, key) {
        Some(v) if v.is_object() => {
            let stored_root = get_internal(vm, host, v, "__ks_col_root")
                .and_then(|r| r.as_f64())
                .unwrap_or(0.0) as u32;
            if stored_root != root.raw() {
                set_internal(
                    vm,
                    host,
                    v,
                    "__ks_col_root",
                    Value::from_number(root.raw() as f64),
                );
                set_internal(vm, host, v, "__ks_col_epoch", Value::from_number(-1.0));
                (v, true)
            } else {
                (v, false)
            }
        }
        _ => {
            let v = make_collection_object(vm, collection);
            set_internal(vm, host, this, key, v);
            let kind_val = str_value(vm, kind);
            set_internal(vm, host, v, "__ks_col_kind", kind_val);
            set_internal(
                vm,
                host,
                v,
                "__ks_col_root",
                Value::from_number(root.raw() as f64),
            );
            set_internal(
                vm,
                host,
                v,
                "__ks_col_named",
                if named { Value::TRUE } else { Value::FALSE },
            );
            set_internal(vm, host, v, "__ks_col_epoch", Value::from_number(-1.0));
            (v, true)
        }
    };
    if created {
        collection_refresh_if_stale(vm, host, obj)?;
    }
    Ok(obj)
}

pub(super) fn doc_scripts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    doc_live_collection(vm, host, this, "__ks_col_scripts", "scripts", true, true)
}
pub(super) fn doc_images(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    doc_live_collection(vm, host, this, "__ks_col_images", "images", true, true)
}
pub(super) fn doc_links(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    doc_live_collection(vm, host, this, "__ks_col_links", "links", true, true)
}
pub(super) fn doc_forms(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    doc_live_collection(vm, host, this, "__ks_col_forms", "forms", true, true)
}
pub(super) fn doc_embeds(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    doc_live_collection(vm, host, this, "__ks_col_embeds", "embeds", true, true)
}
pub(super) fn doc_character_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(value) = get_internal(vm, host, this, "__ks_character_set")
        && value.is_string()
    {
        return Ok(value);
    }
    if let Some(node) = WaveWindState::unwrap_node(vm, this)
        && let Some((character_set, _)) = crate::cdp::frames::doc_metadata(node)
    {
        return Ok(str_value(vm, &character_set));
    }
    let name = crate::web_apis::encoding::current_document_encoding().name();
    Ok(str_value(vm, name))
}
pub(super) fn doc_content_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(v) = get_internal(vm, host, this, "__ks_content_type")
        && v.is_string()
    {
        return Ok(v);
    }
    Ok(str_value(vm, "text/html"))
}
pub(super) fn doc_compat_mode(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(value) = get_internal(vm, host, this, "__ks_compat_mode")
        && value.is_string()
    {
        return Ok(value);
    }
    if !is_main_doc_this(vm, this)
        && get_internal(vm, host, this, "__ks_detached_document").is_some()
    {
        let quirks = WaveWindState::unwrap_node(vm, this)
            .and_then(crate::cdp::frames::doc_metadata)
            .is_some_and(|(_, quirks)| quirks);
        return Ok(str_value(
            vm,
            if quirks { "BackCompat" } else { "CSS1Compat" },
        ));
    }
    let quirks = with_state(|s| s.page.doc.is_quirks_mode());
    Ok(str_value(
        vm,
        if quirks { "BackCompat" } else { "CSS1Compat" },
    ))
}
pub(super) fn doc_dir_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let root = doc_root_for_this(vm, this);
    let raw = with_state(|s| s.page.document_element_of(root))
        .and_then(|el| attr_string(vm, el, "dir"))
        .map(|dir| dir.to_ascii_lowercase());
    let dir = match raw.as_deref() {
        Some("ltr") => "ltr",
        Some("rtl") => "rtl",
        Some("auto") => "auto",
        _ => "",
    };
    Ok(str_value(vm, dir))
}
pub(super) fn doc_dir_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let dir = arg_str(vm, host, args, 0);
    let root = doc_root_for_this(vm, this);
    if let Some(el) = with_state(|s| s.page.document_element_of(root)) {
        set_attr_raw(vm, el, "dir", &dir);
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn doc_design_mode(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(str_value(vm, "off"))
}
pub(super) fn doc_false(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::FALSE)
}
pub(super) fn doc_true(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::TRUE)
}

pub(super) fn script_supports(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(first) = args.first().copied() else {
        return Ok(Value::FALSE);
    };
    let text = str_of(vm, host, first);
    Ok(
        if matches!(text.as_str(), "classic" | "module" | "importmap") {
            Value::TRUE
        } else {
            Value::FALSE
        },
    )
}
pub(super) fn doc_visible_state(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(str_value(vm, "visible"))
}
pub(super) fn doc_fullscreen_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(get_internal(vm, host, this, "__ks_fullscreen_element").unwrap_or(Value::NULL))
}
pub(super) fn doc_pointer_lock_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !is_main_doc_this(vm, this) {
        return Ok(Value::NULL);
    }
    let doc_locked =
        get_internal(vm, host, this, "__ks_pointer_lock_element").is_some_and(|v| v.is_object());
    let node = with_state(|s| s.pointer_lock_element)
        .filter(|&node| doc_locked && with_state(|s| s.page.is_connected(node)));
    if node.is_none() {
        with_state_mut(|s| s.pointer_lock_element = None);
        if doc_locked {
            set_internal(vm, host, this, "__ks_pointer_lock_element", Value::NULL);
        }
    }
    Ok(wrap_opt(vm, node))
}
/// Fires a non-bubbling `pointerlockchange` event at the main document.
pub(super) fn dispatch_pointer_lock_change(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let doc_root = with_state(|s| s.page.document_root());
    let target = wrap_node(vm, doc_root);
    let event =
        crate::web_apis::create_event_obj(vm, host, "Event", "pointerlockchange", false, false);
    let _ = super::dispatch_event_on(
        vm,
        host,
        crate::events::TargetKey::Node(doc_root),
        target,
        event,
    );
}
pub(super) fn doc_exit_pointer_lock(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !is_main_doc_this(vm, this) {
        return Ok(Value::UNDEFINED);
    }
    let locked = with_state_mut(|s| s.pointer_lock_element.take()).is_some();
    set_internal(vm, host, this, "__ks_pointer_lock_element", Value::NULL);
    if locked {
        dispatch_pointer_lock_change(vm, host);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn doc_implementation(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(cached) = get_internal(vm, host, this, "__ks_implementation")
        && cached.is_object()
    {
        return Ok(cached);
    }
    let proto = global_proto(vm, host, "DOMImplementation");
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let obj = Value::from_object(id);
    set_internal(vm, host, obj, "__ks_impl_doc", this);
    set_internal(vm, host, this, "__ks_implementation", obj);
    Ok(obj)
}

pub(super) fn fonts_check(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::TRUE)
}
pub(super) fn fonts_load(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let arr = make_js_array(vm, host, &[], None);
    Ok(resolved_promise(vm, host, arr))
}
pub(super) fn doc_fonts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(cached) = get_internal(vm, host, this, "__ks_fonts")
        && cached.is_object()
    {
        return Ok(cached);
    }
    let ready = resolved_promise(vm, host, Value::UNDEFINED);
    let status = str_value(vm, "loaded");
    let obj = make_plain_object(vm, host, &[("status", status), ("ready", ready)]);
    if let Some(id) = obj.as_object() {
        install_method(vm, host, id, "check", fonts_check);
        install_method(vm, host, id, "load", fonts_load);
        install_method(vm, host, id, "addEventListener", noop_method);
        install_method(vm, host, id, "removeEventListener", noop_method);
    }
    set_internal(vm, host, this, "__ks_fonts", obj);
    Ok(obj)
}
pub(super) fn doc_timeline(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(cached) = get_internal(vm, host, this, "__ks_timeline")
        && cached.is_object()
    {
        return Ok(cached);
    }
    let now = with_state(|s| s.timers.now_ms);
    let obj = make_plain_object(
        vm,
        host,
        &[
            ("currentTime", Value::from_number(now)),
            ("duration", Value::from_number(0.0)),
        ],
    );
    set_internal(vm, host, this, "__ks_timeline", obj);
    Ok(obj)
}
pub(super) fn doc_adopted_style_sheets_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(v) = get_internal(vm, host, this, "__ks_adopted_sheets") {
        return Ok(v);
    }
    Ok(make_js_array(vm, host, &[], None))
}
pub(super) fn doc_adopted_style_sheets_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    set_internal(vm, host, this, "__ks_adopted_sheets", arg(args, 0));
    Ok(Value::UNDEFINED)
}
