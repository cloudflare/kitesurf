// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iframe, template, label and meta element bindings including iframe window objects.

use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{HostObjData, WaveWindState, alloc_host_with_proto, with_state, with_state_mut};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement};
use crate::wind_interface;

use super::helpers::{
    arg, arg_str, attr_string, ctor_illegal, element_tag, get_internal, get_prop, global_value,
    hidden_proto, is_connected, resolve_url_attr, set_attr_raw, set_internal, str_of, str_value,
    this_node, throw_dom_exception, wrap_node,
};
use super::html_elements::{name_attr_get, name_attr_set};

pub(super) fn iframe_src_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let src = resolve_url_attr(vm, node, "src");
    Ok(str_value(vm, &src))
}
pub(super) fn iframe_src_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "src", &value);
    Ok(Value::UNDEFINED)
}
pub(super) fn attr_token_list_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    attr: &'static str,
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let key = format!("__ks_tl_{attr}");
    if let Some(v) = get_internal(vm, host, this, &key)
        && v.is_object()
    {
        return Ok(v);
    }
    let proto = with_state(|s| s.protos.dom_token_list);
    let h = with_state_mut(|s| s.host_objs.alloc(HostObjData::TokenList { node, attr }));
    let val = Value::from_object(alloc_host_with_proto(vm, h, proto));
    set_internal(vm, host, this, &key, val);
    Ok(val)
}

pub(super) fn attr_token_list_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    attr: &'static str,
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, attr, &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn iframe_sandbox_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    attr_token_list_get(vm, host, this, "sandbox")
}
pub(super) fn iframe_sandbox_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    attr_token_list_set(vm, host, this, args, "sandbox")
}
pub(super) fn iframe_content_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let owner_raw = node.raw();
    let (doc_node, character_set, quirks_mode) =
        match crate::cdp::frames::lookup_owner_dom(owner_raw) {
            Some(record) if record.cross_origin => return Ok(Value::NULL),
            Some(record) => match record.content_doc_root {
                Some(doc) => (doc, record.character_set, record.quirks_mode),
                None => return Ok(Value::NULL),
            },
            None => iframe_owner_doc_node(vm, node, owner_raw),
        };
    let charset_val = str_value(vm, &character_set);
    let mode = if quirks_mode {
        "BackCompat"
    } else {
        "CSS1Compat"
    };
    let mode_val = str_value(vm, mode);
    if let Some(cached) = get_internal(vm, host, this, "__ks_iframe_document")
        && WaveWindState::unwrap_node(vm, cached) == Some(doc_node)
    {
        set_internal(vm, host, cached, "__ks_character_set", charset_val);
        set_internal(vm, host, cached, "__ks_compat_mode", mode_val);
        set_iframe_default_view(vm, host, this, cached);
        return Ok(cached);
    }
    let doc_val = wrap_node(vm, doc_node);
    set_internal(vm, host, doc_val, "__ks_detached_document", Value::TRUE);
    let ct = str_value(vm, "text/html");
    set_internal(vm, host, doc_val, "__ks_content_type", ct);
    set_internal(vm, host, doc_val, "__ks_character_set", charset_val);
    set_internal(vm, host, doc_val, "__ks_compat_mode", mode_val);
    set_internal(vm, host, this, "__ks_iframe_document", doc_val);
    set_iframe_default_view(vm, host, this, doc_val);
    Ok(doc_val)
}

fn set_iframe_default_view(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iframe_el: Value,
    doc_val: Value,
) {
    let window = iframe_content_window(vm, host, iframe_el, &[]).unwrap_or(Value::NULL);
    set_internal(vm, host, doc_val, "__ks_default_view", window);
}

fn iframe_owner_doc_node(
    vm: &mut Vm,
    node: wave_dom::NodeId,
    owner_raw: u32,
) -> (wave_dom::NodeId, String, bool) {
    let base_url = with_state(|s| s.url.to_string());
    let frame_id = format!("iframe:{owner_raw}");
    if let Some(html) = attr_string(vm, node, "srcdoc") {
        let (doc_node, charset, quirks) = with_state_mut(|s| {
            crate::cdp::frames::parse_html_into_detached_doc_meta(
                &mut s.page,
                &html,
                &base_url,
                None,
            )
        });
        crate::cdp::frames::register_frame(crate::cdp::frames::FrameRecord {
            frame_id,
            owner_node_raw: owner_raw,
            url: "about:srcdoc".to_owned(),
            html,
            cross_origin: false,
            content_doc_root: Some(doc_node),
            character_set: charset.clone(),
            quirks_mode: quirks,
        });
        return (doc_node, charset, quirks);
    }
    let resolved = attr_string(vm, node, "src")
        .and_then(|raw| with_state(|s| s.resolve_url(&raw).map(|url| url.to_string())))
        .unwrap_or_else(|| "about:blank".to_owned());
    let content_type = crate::cdp::frames::preloaded_content_type(&resolved);
    let (doc_node, charset, quirks) = with_state_mut(|s| {
        crate::cdp::frames::parse_html_into_detached_doc_meta(
            &mut s.page,
            "<html><head></head><body></body></html>",
            &base_url,
            content_type.as_deref(),
        )
    });
    crate::cdp::frames::register_frame(crate::cdp::frames::FrameRecord {
        frame_id,
        owner_node_raw: owner_raw,
        url: resolved,
        html: String::new(),
        cross_origin: false,
        content_doc_root: Some(doc_node),
        character_set: charset.clone(),
        quirks_mode: quirks,
    });
    (doc_node, charset, quirks)
}

pub(super) fn validate_iframe_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    input: &str,
) -> Result<String, JsError> {
    match with_state(|s| s.resolve_url(input)) {
        Some(url) => Ok(url.to_string()),
        None => Err(throw_dom_exception(vm, host, "SyntaxError", "Invalid URL")),
    }
}

pub(super) fn iframe_content_window(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if !is_connected(vm, node) {
        return Ok(Value::NULL);
    }
    if let Some(win) = get_internal(vm, host, this, "__ks_iframe_window") {
        return Ok(win);
    }
    let proto = hidden_proto(vm, "__ks_iframe_window_proto");
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let win = Value::from_object(id);
    set_internal(vm, host, win, "__ks_iframe_host", this);
    set_internal(vm, host, this, "__ks_iframe_window", win);
    Ok(win)
}

pub(super) fn iframe_window_document_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(host_el) = get_internal(vm, host, this, "__ks_iframe_host") else {
        return Ok(Value::NULL);
    };
    iframe_content_document(vm, host, host_el, &[])
}

pub(super) fn ensure_ctor_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, ctor: Value, name: &str) {
    if !ctor.is_object() {
        return;
    }
    let current = get_prop(vm, host, ctor, "name").unwrap_or(Value::UNDEFINED);
    if current.is_string() {
        let text = with_js_str(vm, current, |s| s.to_owned());
        if text == name {
            return;
        }
    }
    let name_val = str_value(vm, name);
    let key = intern_js_str(vm, "name");
    let desc = PropDesc::data(name_val, false, false, true);
    let _ = wind::vm::define_own_property(vm, host, ctor, key, &desc);
}

pub(super) fn iframe_window_dom_exception_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let ctor = global_value(vm, host, "DOMException");
    ensure_ctor_name(vm, host, ctor, "DOMException");
    Ok(ctor)
}

macro_rules! iframe_global_getter {
    ($fn_name:ident, $global:literal) => {
        pub(super) fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(global_value(vm, host, $global))
        }
    };
}

macro_rules! iframe_global_method {
    ($fn_name:ident, $global:literal) => {
        pub(super) fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let func = global_value(vm, host, $global);
            if !wind::vm::is_callable(vm, func) {
                return Ok(Value::UNDEFINED);
            }
            let global_this = vm
                .global_object
                .map(Value::from_object)
                .unwrap_or(Value::UNDEFINED);
            vm.call_value(func, global_this, args, host)
        }
    };
}

iframe_global_getter!(iframe_win_object, "Object");
iframe_global_getter!(iframe_win_type_error, "TypeError");
iframe_global_getter!(iframe_win_error, "Error");
iframe_global_getter!(iframe_win_syntax_error, "SyntaxError");
iframe_global_getter!(iframe_win_range_error, "RangeError");
iframe_global_getter!(iframe_win_reference_error, "ReferenceError");
iframe_global_getter!(iframe_win_eval_error, "EvalError");
iframe_global_getter!(iframe_win_uri_error, "URIError");
iframe_global_getter!(iframe_win_proxy, "Proxy");
iframe_global_getter!(iframe_win_event_target, "EventTarget");
iframe_global_getter!(iframe_win_event, "Event");
iframe_global_getter!(iframe_win_node, "Node");
iframe_global_getter!(iframe_win_node_list, "NodeList");
iframe_global_getter!(iframe_win_html_collection, "HTMLCollection");
iframe_global_getter!(iframe_win_element, "Element");
iframe_global_getter!(iframe_win_document_ctor, "Document");
iframe_global_getter!(iframe_win_document_fragment, "DocumentFragment");
iframe_global_getter!(iframe_win_text, "Text");
iframe_global_getter!(iframe_win_comment, "Comment");
iframe_global_getter!(iframe_win_attr, "Attr");
iframe_global_getter!(iframe_win_character_data, "CharacterData");
iframe_global_getter!(iframe_win_range, "Range");
iframe_global_getter!(iframe_win_node_filter, "NodeFilter");
iframe_global_getter!(iframe_win_window, "window");
iframe_global_method!(iframe_win_add_event_listener, "addEventListener");
iframe_global_method!(iframe_win_remove_event_listener, "removeEventListener");
iframe_global_method!(iframe_win_dispatch_event, "dispatchEvent");
iframe_global_method!(iframe_win_post_message, "postMessage");
iframe_global_method!(iframe_win_report_error, "reportError");
iframe_global_method!(iframe_win_set_timeout, "setTimeout");
iframe_global_method!(iframe_win_clear_timeout, "clearTimeout");
iframe_global_method!(iframe_win_get_computed_style, "getComputedStyle");
iframe_global_method!(iframe_win_eval, "eval");

pub(super) fn new_iframe_location_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: Value,
) -> Value {
    let proto = hidden_proto(vm, "__ks_iframe_location_proto");
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let loc = Value::from_object(id);
    if let Some(host_el) = get_internal(vm, host, window, "__ks_iframe_host") {
        set_internal(vm, host, loc, "__ks_iframe_host", host_el);
    }
    set_internal(vm, host, window, "__ks_iframe_location", loc);
    loc
}

pub(super) fn iframe_window_location_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(loc) = get_internal(vm, host, this, "__ks_iframe_location") {
        return Ok(loc);
    }
    Ok(new_iframe_location_object(vm, host, this))
}

pub(super) fn iframe_location_href_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if let Some(href) = get_internal(vm, host, this, "__ks_iframe_href") {
        return Ok(href);
    }
    Ok(str_value(vm, "about:blank"))
}

pub(super) fn iframe_location_href_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = str_of(vm, host, arg(args, 0));
    let url = validate_iframe_url(vm, host, &input)?;
    let href = str_value(vm, &url);
    set_internal(vm, host, this, "__ks_iframe_href", href);
    Ok(Value::UNDEFINED)
}

pub(super) fn iframe_window_location_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let input = str_of(vm, host, arg(args, 0));
    let url = validate_iframe_url(vm, host, &input)?;
    let href = str_value(vm, &url);
    let loc = match get_internal(vm, host, this, "__ks_iframe_location") {
        Some(loc) => loc,
        None => new_iframe_location_object(vm, host, this),
    };
    set_internal(vm, host, loc, "__ks_iframe_href", href);
    Ok(Value::UNDEFINED)
}

pub(super) fn iframe_location_assign(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    iframe_location_href_set(vm, host, this, args)
}

pub(super) fn iframe_location_reload(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn iframe_location_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    iframe_location_href_get(vm, host, this, args)
}

fn iframe_location_href_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> String {
    match get_internal(vm, host, this, "__ks_iframe_href") {
        Some(v) => str_of(vm, host, v),
        None => "about:blank".to_owned(),
    }
}

fn iframe_location_part(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    part: &str,
) -> String {
    let href = iframe_location_href_string(vm, host, this);
    let Ok(u) = url::Url::parse(&href) else {
        return String::new();
    };
    match part {
        "protocol" => format!("{}:", u.scheme()),
        "hostname" => u.host_str().unwrap_or("").to_owned(),
        "port" => u.port().map(|p| p.to_string()).unwrap_or_default(),
        "host" => match u.port() {
            Some(port) => format!("{}:{}", u.host_str().unwrap_or(""), port),
            None => u.host_str().unwrap_or("").to_owned(),
        },
        "pathname" => u.path().to_owned(),
        "search" => u
            .query()
            .filter(|q| !q.is_empty())
            .map(|q| format!("?{q}"))
            .unwrap_or_default(),
        "hash" => u
            .fragment()
            .filter(|f| !f.is_empty())
            .map(|f| format!("#{f}"))
            .unwrap_or_default(),
        "origin" => u.origin().ascii_serialization(),
        _ => String::new(),
    }
}

macro_rules! iframe_location_getter {
    ($fn_name:ident, $part:literal) => {
        pub(super) fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let text = iframe_location_part(vm, host, this, $part);
            Ok(str_value(vm, &text))
        }
    };
}

iframe_location_getter!(iframe_location_protocol_get, "protocol");
iframe_location_getter!(iframe_location_host_get, "host");
iframe_location_getter!(iframe_location_hostname_get, "hostname");
iframe_location_getter!(iframe_location_port_get, "port");
iframe_location_getter!(iframe_location_pathname_get, "pathname");
iframe_location_getter!(iframe_location_search_get, "search");
iframe_location_getter!(iframe_location_hash_get, "hash");
iframe_location_getter!(iframe_location_origin_get, "origin");

fn iframe_nav_callback(vm: &mut Vm) -> Value {
    if let Some(value) = crate::state::private_global(vm, "__ks_iframe_nav_cb")
        && value.is_object()
    {
        return value;
    }
    let atom = vm.intern("__ks_iframe_nav_cb");
    let cb = vm.register_native(atom, iframe_dispatch_load_cb);
    crate::state::declare_private_global(vm, "__ks_iframe_nav_cb", cb);
    cb
}

pub(super) fn navigate_iframe_to_url(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    iframe_node: wave_dom::NodeId,
    url: &str,
) {
    let iframe_val = wrap_node(vm, iframe_node);
    let url_val = str_value(vm, url);
    let cb = iframe_nav_callback(vm);
    let _ = with_state_mut(|s| {
        s.timers
            .schedule(0.0, None, cb, vec![iframe_val, url_val], false)
    });
}

fn iframe_dispatch_load_cb(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let iframe_val = arg(args, 0);
    let url_val = arg(args, 1);
    let Some(iframe_node) = WaveWindState::unwrap_node(vm, iframe_val) else {
        return Ok(Value::UNDEFINED);
    };
    if let Ok(window) = iframe_content_window(vm, host, iframe_val, &[])
        && window.is_object()
        && let Ok(loc) = iframe_window_location_get(vm, host, window, &[])
    {
        set_internal(vm, host, loc, "__ks_iframe_href", url_val);
    }
    let event = crate::web_apis::create_event_obj(vm, host, "Event", "load", false, false);
    let _ = super::dispatch_event_on(
        vm,
        host,
        crate::events::TargetKey::Node(iframe_node),
        iframe_val,
        event,
    );
    Ok(Value::UNDEFINED)
}

pub(super) fn template_content_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let content = with_state_mut(|s| {
        if let Some(frag) = s.page.template_content(node) {
            return frag;
        }
        let frag = s.page.create_document_fragment();
        s.page.doc.set_template_contents(node, Some(frag));
        frag
    });
    Ok(wrap_node(vm, content))
}

pub(super) fn output_html_for_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    attr_token_list_get(vm, host, this, "for")
}
pub(super) fn output_html_for_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    attr_token_list_set(vm, host, this, args, "for")
}
pub(super) fn link_sizes_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    attr_token_list_get(vm, host, this, "sizes")
}
pub(super) fn link_sizes_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    attr_token_list_set(vm, host, this, args, "sizes")
}

pub(super) fn label_control_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(id) = attr_string(vm, node, "for")
        && let Some(target) = with_state(|s| s.page.doc.get_element_by_id(&id))
    {
        return Ok(wrap_node(vm, target));
    }
    let root = with_state(|s| s.page.document_root());
    let all = with_state(|s| s.page.get_elements_by_tag_name(node, "*"));
    for candidate in all {
        let tag = element_tag(vm, candidate);
        if matches!(
            tag.as_str(),
            "input" | "select" | "textarea" | "button" | "meter" | "output" | "progress"
        ) {
            let _ = root;
            return Ok(wrap_node(vm, candidate));
        }
    }
    Ok(Value::NULL)
}

wind_interface! {
    pub(super) fn install_iframe_proto(vm, host, proto) {
        ctor "HTMLIFrameElement" => ctor_illegal;
        prop "src" => (iframe_src_get, iframe_src_set);
        prop "name" => (name_attr_get, name_attr_set);
        reflect {
            string "allow" => "allow";
            string "width" => "width";
            string "height" => "height";
        }
        prop "sandbox" => (iframe_sandbox_get, iframe_sandbox_set);
        readonly "contentWindow" => iframe_content_window;
        readonly "contentDocument" => iframe_content_document;
    }
}

wind_interface! {
    pub(super) fn install_iframe_location_proto(vm, host, proto) {
        prop "href" => (iframe_location_href_get, iframe_location_href_set);
        readonly "protocol" => iframe_location_protocol_get;
        readonly "host" => iframe_location_host_get;
        readonly "hostname" => iframe_location_hostname_get;
        readonly "port" => iframe_location_port_get;
        readonly "pathname" => iframe_location_pathname_get;
        readonly "search" => iframe_location_search_get;
        readonly "hash" => iframe_location_hash_get;
        readonly "origin" => iframe_location_origin_get;
        method "assign" => iframe_location_assign;
        method "replace" => iframe_location_assign;
        method "reload" => iframe_location_reload;
        method "toString" => iframe_location_to_string;
    }
}

wind_interface! {
    pub(super) fn install_iframe_window_proto(vm, host, proto) {
        readonly "document" => iframe_window_document_get;
        readonly "DOMException" => iframe_window_dom_exception_get;
        prop "location" => (iframe_window_location_get, iframe_window_location_set);
        readonly "Object" => iframe_win_object;
        readonly "TypeError" => iframe_win_type_error;
        readonly "Error" => iframe_win_error;
        readonly "SyntaxError" => iframe_win_syntax_error;
        readonly "RangeError" => iframe_win_range_error;
        readonly "ReferenceError" => iframe_win_reference_error;
        readonly "EvalError" => iframe_win_eval_error;
        readonly "URIError" => iframe_win_uri_error;
        readonly "Proxy" => iframe_win_proxy;
        readonly "EventTarget" => iframe_win_event_target;
        readonly "Event" => iframe_win_event;
        readonly "Node" => iframe_win_node;
        readonly "NodeList" => iframe_win_node_list;
        readonly "HTMLCollection" => iframe_win_html_collection;
        readonly "Element" => iframe_win_element;
        readonly "Document" => iframe_win_document_ctor;
        readonly "DocumentFragment" => iframe_win_document_fragment;
        readonly "Text" => iframe_win_text;
        readonly "Comment" => iframe_win_comment;
        readonly "Attr" => iframe_win_attr;
        readonly "CharacterData" => iframe_win_character_data;
        readonly "Range" => iframe_win_range;
        readonly "NodeFilter" => iframe_win_node_filter;
        readonly "window" => iframe_win_window;
        readonly "self" => iframe_win_window;
        readonly "globalThis" => iframe_win_window;
        readonly "addEventListener" => iframe_win_add_event_listener;
        readonly "removeEventListener" => iframe_win_remove_event_listener;
        readonly "dispatchEvent" => iframe_win_dispatch_event;
        readonly "postMessage" => iframe_win_post_message;
        readonly "reportError" => iframe_win_report_error;
        readonly "setTimeout" => iframe_win_set_timeout;
        readonly "clearTimeout" => iframe_win_clear_timeout;
        method "getComputedStyle" => iframe_win_get_computed_style;
        method "eval" => iframe_win_eval;
    }
}

wind_interface! {
    pub(super) fn install_template_proto(vm, host, proto) {
        ctor "HTMLTemplateElement" => ctor_illegal;
        readonly "content" => template_content_get;
    }
}

wind_interface! {
    pub(super) fn install_label_proto(vm, host, proto) {
        ctor "HTMLLabelElement" => ctor_illegal;
        reflect {
            string "htmlFor" => "for";
        }
        readonly "control" => label_control_get;
    }
}

wind_interface! {
    pub(super) fn install_meta_proto(vm, host, proto) {
        ctor "HTMLMetaElement" => ctor_illegal;
        prop "name" => (name_attr_get, name_attr_set);
        reflect {
            string "content" => "content";
            string "httpEquiv" => "http-equiv";
        }
    }
}
