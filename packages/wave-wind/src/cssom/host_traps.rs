// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Public CSSOM constructors and dynamic host-object property traps.

use std::cell::RefCell;
use std::rc::Rc;

use markup5ever::LocalName;
use style::properties::PropertyId;
use wave_dom::NodeId;
use wave_dom::element::NamespaceId;
use wind::HostHandle;
use wind::atom::Atom;
use wind::error::JsError;
use wind::heap::ObjectKind;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use crate::state::{HostObjData, WaveWindState, with_state, with_state_mut};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::WaveElement;

use super::computed::computed_get_value;
use super::helpers::{
    COMPUTED_CORE_PROPS, alloc_host_obj, get_proto_property, set_proto_property, style_prop_at,
    temp_host,
};
use super::inline_style::{
    camel_to_kebab, decl_id_name, inline_get_value, inline_set_property, js_prop_to_css,
    kebab_to_camel, style_attr_text,
};
use super::rules::{sync_adopted_style_sheets, sync_rule_from_style_node};
use super::token_list::{token_list_set, token_list_tokens, validate_token};

pub fn get_or_create_style_decl(vm: &mut Vm, node: NodeId) -> Value {
    let cached = with_state(|s| s.host_objs.style_cache.get(&node.raw()).copied());
    if let Some(obj) = cached
        && vm.heap.is_live(obj)
        && vm.heap.kind_of(obj) == ObjectKind::Host
    {
        let h = vm.heap.header(obj).host_handle();
        let valid = with_state(|s| {
            matches!(
                s.host_objs.get(h),
                Some(HostObjData::CssStyleDecl { node: n, computed: false }) if *n == node
            )
        });
        if valid {
            return Value::from_object(obj);
        }
    }
    if cached.is_some() {
        with_state_mut(|s| {
            s.host_objs.style_cache.remove(&node.raw());
        });
    }
    let proto = with_state(|s| s.protos.css_style_declaration);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::CssStyleDecl {
            node,
            computed: false,
        })
    });
    let obj = alloc_host_obj(vm, h, proto);
    with_state_mut(|s| {
        s.host_objs.style_cache.insert(node.raw(), obj);
    });
    Value::from_object(obj)
}

pub fn create_computed_style_decl(vm: &mut Vm, node: NodeId) -> Value {
    let proto = with_state(|s| s.protos.css_style_declaration);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::CssStyleDecl {
            node,
            computed: true,
        })
    });
    Value::from_object(alloc_host_obj(vm, h, proto))
}

pub fn get_or_create_class_list(vm: &mut Vm, node: NodeId) -> Value {
    let cached = with_state(|s| s.host_objs.class_list_cache.get(&node.raw()).copied());
    if let Some(obj) = cached
        && vm.heap.is_live(obj)
        && vm.heap.kind_of(obj) == ObjectKind::Host
    {
        let h = vm.heap.header(obj).host_handle();
        let valid = with_state(|s| {
            matches!(
                s.host_objs.get(h),
                Some(HostObjData::TokenList { node: n, attr: "class" }) if *n == node
            )
        });
        if valid {
            return Value::from_object(obj);
        }
    }
    if cached.is_some() {
        with_state_mut(|s| {
            s.host_objs.class_list_cache.remove(&node.raw());
        });
    }
    let proto = with_state(|s| s.protos.dom_token_list);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::TokenList {
            node,
            attr: "class",
        })
    });
    let obj = alloc_host_obj(vm, h, proto);
    with_state_mut(|s| {
        s.host_objs.class_list_cache.insert(node.raw(), obj);
    });
    Value::from_object(obj)
}

pub fn create_rel_list(vm: &mut Vm, node: NodeId) -> Value {
    let allowed = with_state(|s| {
        let name = s
            .page
            .local_name(node)
            .map(|local| local.to_string())
            .unwrap_or_default();
        let ns = s.page.namespace(node);
        match name.as_str() {
            "a" => ns
                .is_some_and(|ns| ns.is_html() || ns.is_svg() || matches!(ns, NamespaceId::MathMl)),
            "area" | "link" => ns.is_some_and(|ns| ns.is_html()),
            _ => false,
        }
    });
    if !allowed {
        return Value::UNDEFINED;
    }
    let proto = with_state(|s| s.protos.dom_token_list);
    let h = with_state_mut(|s| {
        s.host_objs
            .alloc(HostObjData::TokenList { node, attr: "rel" })
    });
    Value::from_object(alloc_host_obj(vm, h, proto))
}

pub fn get_or_create_dataset(vm: &mut Vm, node: NodeId) -> Value {
    let cached = with_state(|s| s.host_objs.dataset_cache.get(&node.raw()).copied());
    if let Some(obj) = cached
        && vm.heap.is_live(obj)
        && vm.heap.kind_of(obj) == ObjectKind::Host
    {
        let h = vm.heap.header(obj).host_handle();
        let valid = with_state(|s| {
            matches!(
                s.host_objs.get(h),
                Some(HostObjData::Dataset { node: n }) if *n == node
            )
        });
        if valid {
            return Value::from_object(obj);
        }
    }
    if cached.is_some() {
        with_state_mut(|s| {
            s.host_objs.dataset_cache.remove(&node.raw());
        });
    }
    let h = with_state_mut(|s| s.host_objs.alloc(HostObjData::Dataset { node }));
    let obj = alloc_host_obj(vm, h, None);
    with_state_mut(|s| {
        s.host_objs.dataset_cache.insert(node.raw(), obj);
    });
    Value::from_object(obj)
}

pub fn create_style_sheet(vm: &mut Vm, owner: Option<NodeId>, href: Option<String>) -> Value {
    let proto = with_state(|s| s.protos.css_style_sheet);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::StyleSheet {
            owner,
            href,
            disabled: false,
            rules: Vec::new(),
        })
    });
    Value::from_object(alloc_host_obj(vm, h, proto))
}

// ---------------------------------------------------------------------------
// Dynamic host-object property traps
// ---------------------------------------------------------------------------

/// Host handle of the lazy `WindowProperties` prototype object; keep in sync with web_apis::window.
const WINDOW_NAMED_PROPS_HANDLE: u32 = 0xFFFF_FF01;

#[inline]
fn is_window_named_props(h: HostHandle) -> bool {
    h.raw() == WINDOW_NAMED_PROPS_HANDLE
}

fn is_window_named_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with("__ks")
}

fn window_named_lookup(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    key: Atom,
) -> Result<Option<Value>, JsError> {
    if key.is_symbol() {
        return Ok(None);
    }
    let named = {
        let name = vm.atoms.resolve(key).unwrap_or("");
        is_window_named_name(name) && state.borrow().window_named_exists(name)
    };
    if !named {
        return Ok(None);
    }
    let name = vm.atoms.resolve(key).unwrap_or("").to_owned();
    let (nodes, via_name) = state.borrow().window_named_nodes(vm, &name);
    if nodes.is_empty() {
        return Ok(None);
    }
    Ok(Some(window_named_value(state, vm, host, &nodes, via_name)))
}

fn window_named_descriptor_value(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    key: Value,
) -> Result<Option<Value>, JsError> {
    if key.is_symbol() {
        return Ok(None);
    }
    let named = with_js_str(vm, key, |name| {
        is_window_named_name(name) && state.borrow().window_named_exists(name)
    });
    if !named {
        return Ok(None);
    }
    let name = with_js_str(vm, key, |s| s.to_owned());
    let (nodes, via_name) = state.borrow().window_named_nodes(vm, &name);
    if nodes.is_empty() {
        return Ok(None);
    }
    Ok(Some(window_named_value(state, vm, host, &nodes, via_name)))
}

fn is_iframe_node(state: &Rc<RefCell<WaveWindState>>, node: NodeId) -> bool {
    let s = state.borrow();
    if !s.page.namespace(node).is_some_and(|ns| ns.is_html()) {
        return false;
    }
    s.page.local_name(node).is_some_and(|name| {
        let tag: &str = name.as_ref();
        tag == "iframe"
    })
}

fn window_named_value(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    nodes: &[NodeId],
    via_name: bool,
) -> Value {
    if nodes.len() == 1 {
        let node = nodes[0];
        let base = vm.enter_roots();
        let element = state.borrow_mut().wrap_node(vm, node);
        vm.root_temp(element);
        let mut value = element;
        if via_name && is_iframe_node(state, node) {
            let atom = vm.intern("contentWindow");
            if let Ok(window) = wind::vm::get_property(vm, host, element, atom) {
                value = window;
            }
        }
        vm.exit_roots(base);
        return value;
    }
    let base = vm.enter_roots();
    let mut items = Vec::with_capacity(nodes.len());
    for &node in nodes {
        let item = state.borrow_mut().wrap_node(vm, node);
        vm.root_temp(item);
        items.push(item);
    }
    let proto = state.borrow().protos.html_collection;
    let collection = crate::state::make_js_array(vm, host, &items, proto);
    vm.exit_roots(base);
    collection
}

pub fn host_get_prop(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    recv: Value,
    key: Atom,
) -> Result<Value, JsError> {
    if is_window_named_props(h) {
        let mut host = temp_host(state);
        let proto = state.borrow().protos.event_target;
        if let Some(value) = get_proto_property(vm, &mut host, proto, recv, key)? {
            return Ok(value);
        }
        if let Some(value) = window_named_lookup(state, vm, &mut host, key)? {
            return Ok(value);
        }
        return Ok(Value::UNDEFINED);
    }
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(Value::UNDEFINED);
    };
    let proto = recv.as_object().and_then(|id| vm.heap.proto_of(id));
    let mut host = temp_host(state);
    if let Some(value) = get_proto_property(vm, &mut host, proto, recv, key)? {
        return Ok(value);
    }
    let key_text = vm.atoms.resolve(key).unwrap_or("").to_owned();
    match data {
        HostObjData::CssStyleDecl { node, computed } => {
            if computed {
                sync_adopted_style_sheets(vm, &mut host);
            }
            if let Ok(index) = key_text.parse::<u32>() {
                return Ok(match style_prop_at(state, node, computed, index) {
                    Some(name) => intern_js_str(vm, &name),
                    None => Value::UNDEFINED,
                });
            }
            let Some(prop) = js_prop_to_css(&key_text) else {
                return Ok(Value::UNDEFINED);
            };
            let value = {
                let mut s = state.borrow_mut();
                if computed {
                    computed_get_value(&mut s.page, node, &prop)
                } else {
                    inline_get_value(&mut s.page, node, &prop)
                }
            };
            Ok(intern_js_str(vm, &value))
        }
        HostObjData::TokenList { node, attr } => {
            if let Ok(index) = key_text.parse::<u32>() {
                let tokens = token_list_tokens(state, node, attr);
                return Ok(match tokens.get(index as usize) {
                    Some(token) => intern_js_str(vm, token),
                    None => Value::UNDEFINED,
                });
            }
            Ok(Value::UNDEFINED)
        }
        HostObjData::Dataset { node } => {
            let attr_name = format!("data-{}", camel_to_kebab(&key_text));
            let value = {
                let s = state.borrow();
                s.page
                    .get_attribute(node, &LocalName::from(attr_name.as_str()))
                    .map(|(_, value)| value.to_owned())
            };
            Ok(match value {
                Some(value) => intern_js_str(vm, &value),
                None => Value::UNDEFINED,
            })
        }
        HostObjData::Storage { is_session } => {
            let value = {
                let s = state.borrow();
                let map = if is_session {
                    &s.session_storage
                } else {
                    &s.local_storage
                };
                map.get(&key_text).cloned()
            };
            Ok(match value {
                Some(value) => intern_js_str(vm, &value),
                None => Value::UNDEFINED,
            })
        }
        HostObjData::StyleSheet { .. } => Ok(Value::UNDEFINED),
        _ => Ok(Value::UNDEFINED),
    }
}

pub fn host_set_prop(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    recv: Value,
    key: Atom,
    val: Value,
) -> Result<bool, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(true);
    };
    let proto = recv.as_object().and_then(|id| vm.heap.proto_of(id));
    let mut host = temp_host(state);
    if set_proto_property(vm, &mut host, proto, recv, key, val)? {
        return Ok(true);
    }
    let key_text = vm.atoms.resolve(key).unwrap_or("").to_owned();
    match data {
        HostObjData::CssStyleDecl { node, computed } => {
            if computed {
                return Ok(true);
            }
            let Some(prop) = js_prop_to_css(&key_text) else {
                return Ok(true);
            };
            let value_text = with_js_str(vm, val, |s| s.to_owned());
            let old = {
                let s = state.borrow();
                style_attr_text(&s.page, node)
            };
            let changed = {
                let mut s = state.borrow_mut();
                inline_set_property(&mut s.page, node, &prop, &value_text, "")
            };
            if changed {
                crate::observers::notify_attribute(node, "style", old);
            }
            sync_rule_from_style_node(vm, &mut host, node);
            Ok(true)
        }
        HostObjData::TokenList { node, attr } => {
            if let Ok(index) = key_text.parse::<u32>() {
                let mut tokens = token_list_tokens(state, node, attr);
                if let Some(slot) = tokens.get_mut(index as usize) {
                    let value_text = with_js_str(vm, val, |s| s.to_owned());
                    if validate_token(vm, &mut host, &value_text).is_ok() && *slot != value_text {
                        *slot = value_text;
                        token_list_set(state, node, attr, &tokens);
                    }
                }
            }
            Ok(true)
        }
        HostObjData::Dataset { node } => {
            let attr_name = format!("data-{}", camel_to_kebab(&key_text));
            let value_text = with_js_str(vm, val, |s| s.to_owned());
            let old = {
                let s = state.borrow();
                s.page
                    .get_attribute(node, &LocalName::from(attr_name.as_str()))
                    .map(|(_, value)| value.to_owned())
            };
            {
                let mut s = state.borrow_mut();
                let _ =
                    s.page
                        .set_attribute(node, LocalName::from(attr_name.as_str()), &value_text);
            }
            crate::observers::notify_attribute(node, &attr_name, old);
            Ok(true)
        }
        HostObjData::Storage { is_session } => {
            let value_text = with_js_str(vm, val, |s| s.to_owned());
            let mut s = state.borrow_mut();
            let map = if is_session {
                &mut s.session_storage
            } else {
                &mut s.local_storage
            };
            map.insert(key_text, value_text);
            Ok(true)
        }
        _ => Ok(true),
    }
}

pub fn host_get_elem(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    idx: u32,
) -> Result<Value, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(Value::UNDEFINED);
    };
    match data {
        HostObjData::CssStyleDecl { node, computed } => {
            Ok(match style_prop_at(state, node, computed, idx) {
                Some(name) => intern_js_str(vm, &name),
                None => Value::UNDEFINED,
            })
        }
        HostObjData::TokenList { node, attr } => {
            let tokens = token_list_tokens(state, node, attr);
            Ok(match tokens.get(idx as usize) {
                Some(token) => intern_js_str(vm, token),
                None => Value::UNDEFINED,
            })
        }
        _ => Ok(Value::UNDEFINED),
    }
}

pub fn host_own_keys(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
) -> Result<Vec<Value>, JsError> {
    if is_window_named_props(h) {
        return Ok(Vec::new());
    }
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(Vec::new());
    };
    let keys: Vec<String> = match data {
        HostObjData::CssStyleDecl { node, computed } => {
            if computed {
                COMPUTED_CORE_PROPS
                    .iter()
                    .map(|prop| (*prop).to_owned())
                    .collect()
            } else {
                let mut s = state.borrow_mut();
                s.page
                    .doc
                    .read_inline_style(node, |block| {
                        block
                            .declarations()
                            .iter()
                            .map(|declaration| decl_id_name(declaration.id()))
                            .collect()
                    })
                    .unwrap_or_default()
            }
        }
        HostObjData::TokenList { node, attr } => {
            let tokens = token_list_tokens(state, node, attr);
            (0..tokens.len()).map(|index| index.to_string()).collect()
        }
        HostObjData::Dataset { node } => {
            let s = state.borrow();
            s.page
                .attribute_names(node)
                .into_iter()
                .filter_map(|name| name.strip_prefix("data-").map(kebab_to_camel))
                .collect()
        }
        HostObjData::Storage { is_session } => {
            let s = state.borrow();
            let map = if is_session {
                &s.session_storage
            } else {
                &s.local_storage
            };
            map.keys().cloned().collect()
        }
        _ => Vec::new(),
    };
    Ok(keys
        .into_iter()
        .map(|key| intern_js_str(vm, &key))
        .collect())
}

pub fn host_set_elem(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    idx: u32,
    val: Value,
) -> Result<bool, JsError> {
    let atom = vm.intern(&idx.to_string());
    host_set_prop(state, vm, h, Value::UNDEFINED, atom, val)?;
    Ok(true)
}

pub fn host_get_prop_dynamic(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    recv: Value,
    key: Value,
) -> Result<Value, JsError> {
    if let Some(symbol) = key.as_symbol() {
        return host_get_prop(state, vm, h, recv, Atom::from_symbol(symbol));
    }
    let key_text = with_js_str(vm, key, |s| s.to_owned());
    if let Ok(index) = key_text.parse::<u32>() {
        return host_get_elem(state, vm, h, index);
    }
    let atom = vm.intern(&key_text);
    host_get_prop(state, vm, h, recv, atom)
}

fn host_data_proto(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &Vm,
    data: &HostObjData,
) -> Option<ObjectId> {
    let s = state.borrow();
    let proto = match data {
        HostObjData::CssStyleDecl { .. } => s.protos.css_style_declaration,
        HostObjData::TokenList { .. } => s.protos.dom_token_list,
        HostObjData::StyleSheet { .. } => s.protos.css_style_sheet,
        HostObjData::Storage { .. } => s.protos.storage,
        HostObjData::UrlObj { .. } => s.protos.url,
        HostObjData::UrlSearchParams { .. } => s.protos.url_search_params,
        HostObjData::MutationObserver { .. } => s.protos.mutation_observer,
        HostObjData::ResizeObserver { .. } => s.protos.resize_observer,
        HostObjData::IntersectionObserver { .. } => s.protos.intersection_observer,
        HostObjData::Range { .. } => s.protos.range,
        HostObjData::TreeWalker { .. } => s.protos.tree_walker,
        HostObjData::MediaQueryList { .. } => s.protos.media_query_list,
        HostObjData::Headers { .. } => s.protos.headers,
        HostObjData::Response { .. } => s.protos.response,
        HostObjData::Xhr { .. } => s.protos.xhr,
        HostObjData::MessagePort { .. } => s.protos.message_port,
        HostObjData::Dataset { .. } => None,
    };
    proto.or(vm.intrinsics.object_proto)
}

fn proto_has_key(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    proto: Option<ObjectId>,
    key_text: &str,
) -> Result<bool, JsError> {
    let Some(proto) = proto else {
        return Ok(false);
    };
    let atom = vm.intern(key_text);
    let mut host = temp_host(state);
    wind::vm::has_property(vm, &mut host, Value::from_object(proto), atom)
}

fn proto_has_value_key(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    proto: Option<ObjectId>,
    key: Value,
) -> Result<bool, JsError> {
    let Some(proto) = proto else {
        return Ok(false);
    };
    let atom = match key.as_symbol() {
        Some(symbol) => Atom::from_symbol(symbol),
        None => {
            let key_text = with_js_str(vm, key, |s| s.to_owned());
            vm.intern(&key_text)
        }
    };
    let mut host = temp_host(state);
    wind::vm::has_property(vm, &mut host, Value::from_object(proto), atom)
}

fn is_prefixed_css_name(key: &str, prop: &str) -> bool {
    key.starts_with("Webkit")
        || key.starts_with("Moz")
        || key.starts_with("ms")
        || (key.starts_with('O') && key.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase()))
        || prop.starts_with("-webkit-")
        || prop.starts_with("-moz-")
        || prop.starts_with("-ms-")
        || prop.starts_with("-o-")
}

fn is_known_css_prop(key: &str, prop: &str) -> bool {
    if key.starts_with("--") {
        return true;
    }
    if is_prefixed_css_name(key, prop) {
        return false;
    }
    PropertyId::parse_enabled_for_all_content(prop).is_ok()
}

fn css_style_value(
    state: &Rc<RefCell<WaveWindState>>,
    node: NodeId,
    computed: bool,
    prop: &str,
) -> String {
    let mut s = state.borrow_mut();
    if computed {
        computed_get_value(&mut s.page, node, prop)
    } else {
        inline_get_value(&mut s.page, node, prop)
    }
}

fn css_style_has_own(
    state: &Rc<RefCell<WaveWindState>>,
    node: NodeId,
    computed: bool,
    key_text: &str,
) -> bool {
    if let Ok(index) = key_text.parse::<u32>() {
        return style_prop_at(state, node, computed, index).is_some();
    }
    let Some(prop) = js_prop_to_css(key_text) else {
        return false;
    };
    if is_known_css_prop(key_text, &prop) {
        return true;
    }
    if PropertyId::parse_enabled_for_all_content(&prop).is_err() {
        return false;
    }
    !css_style_value(state, node, computed, &prop).is_empty()
}

pub fn host_has_prop(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    key: Value,
) -> Result<bool, JsError> {
    if is_window_named_props(h) {
        if key.is_symbol() {
            return Ok(false);
        }
        let (skip, named) = with_js_str(vm, key, |name| {
            if is_window_named_name(name) {
                (false, state.borrow().window_named_exists(name))
            } else {
                (true, false)
            }
        });
        if skip {
            return Ok(false);
        }
        if named {
            return Ok(true);
        }
        let event_target = state.borrow().protos.event_target;
        return proto_has_value_key(state, vm, event_target, key);
    }
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(false);
    };
    let proto = host_data_proto(state, vm, &data);
    if key.is_symbol() {
        return proto_has_value_key(state, vm, proto, key);
    }
    let key_text = with_js_str(vm, key, |s| s.to_owned());
    if let HostObjData::CssStyleDecl { computed: true, .. } = &data {
        let mut host = temp_host(state);
        sync_adopted_style_sheets(vm, &mut host);
    }
    match data {
        HostObjData::CssStyleDecl { node, computed } => {
            if css_style_has_own(state, node, computed, &key_text) {
                return Ok(true);
            }
        }
        HostObjData::Dataset { node } => {
            let attr_name = format!("data-{}", camel_to_kebab(&key_text));
            let exists = state
                .borrow()
                .page
                .has_attribute(node, &LocalName::from(attr_name.as_str()));
            if exists {
                return Ok(true);
            }
        }
        HostObjData::Storage { is_session } => {
            let exists = {
                let s = state.borrow();
                let map = if is_session {
                    &s.session_storage
                } else {
                    &s.local_storage
                };
                map.contains_key(&key_text)
            };
            if exists {
                return Ok(true);
            }
        }
        HostObjData::TokenList { node, attr } => {
            if let Ok(index) = key_text.parse::<u32>() {
                let tokens = token_list_tokens(state, node, attr);
                if (index as usize) < tokens.len() {
                    return Ok(true);
                }
            }
        }
        _ => {}
    }
    proto_has_key(state, vm, proto, &key_text)
}

pub fn host_delete_prop(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    key: Value,
) -> Result<bool, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(true);
    };
    if key.is_symbol() {
        return Ok(true);
    }
    let key_text = with_js_str(vm, key, |s| s.to_owned());
    match data {
        HostObjData::Dataset { node } => {
            let attr_name = format!("data-{}", camel_to_kebab(&key_text));
            let local = LocalName::from(attr_name.as_str());
            let old = {
                let s = state.borrow();
                s.page
                    .get_attribute(node, &local)
                    .map(|(_, value)| value.to_owned())
            };
            {
                let mut s = state.borrow_mut();
                let _ = s.page.remove_attribute(node, &local);
            }
            crate::observers::notify_attribute(node, &attr_name, old);
        }
        HostObjData::Storage { is_session } => {
            let mut s = state.borrow_mut();
            let map = if is_session {
                &mut s.session_storage
            } else {
                &mut s.local_storage
            };
            map.remove(&key_text);
        }
        _ => {}
    }
    Ok(true)
}

pub fn host_get_own_prop_desc(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    key: Value,
) -> Result<Option<PropDesc>, JsError> {
    if is_window_named_props(h) {
        let event_target = state.borrow().protos.event_target;
        if proto_has_value_key(state, vm, event_target, key)? {
            return Ok(None);
        }
        let mut host = temp_host(state);
        let value = window_named_descriptor_value(state, vm, &mut host, key)?;
        return Ok(value.map(|value| PropDesc::data(value, true, false, true)));
    }
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(None);
    };
    if key.is_symbol() {
        return Ok(None);
    }
    let key_text = with_js_str(vm, key, |s| s.to_owned());
    if let HostObjData::CssStyleDecl { computed: true, .. } = &data {
        let mut host = temp_host(state);
        sync_adopted_style_sheets(vm, &mut host);
    }
    match data {
        HostObjData::CssStyleDecl { node, computed } => {
            if let Ok(index) = key_text.parse::<u32>() {
                return Ok(style_prop_at(state, node, computed, index)
                    .map(|name| PropDesc::data(intern_js_str(vm, &name), true, true, true)));
            }
            let Some(prop) = js_prop_to_css(&key_text) else {
                return Ok(None);
            };
            if !is_known_css_prop(&key_text, &prop)
                && PropertyId::parse_enabled_for_all_content(&prop).is_err()
            {
                return Ok(None);
            }
            let value = css_style_value(state, node, computed, &prop);
            if is_known_css_prop(&key_text, &prop) || !value.is_empty() {
                return Ok(Some(PropDesc::data(
                    intern_js_str(vm, &value),
                    true,
                    true,
                    true,
                )));
            }
            Ok(None)
        }
        HostObjData::Dataset { node } => {
            let attr_name = format!("data-{}", camel_to_kebab(&key_text));
            let value = {
                let s = state.borrow();
                s.page
                    .get_attribute(node, &LocalName::from(attr_name.as_str()))
                    .map(|(_, value)| value.to_owned())
            };
            Ok(value.map(|value| PropDesc::data(intern_js_str(vm, &value), true, true, true)))
        }
        HostObjData::Storage { is_session } => {
            let value = {
                let s = state.borrow();
                let map = if is_session {
                    &s.session_storage
                } else {
                    &s.local_storage
                };
                map.get(&key_text).cloned()
            };
            Ok(value.map(|value| PropDesc::data(intern_js_str(vm, &value), true, true, true)))
        }
        HostObjData::TokenList { node, attr } => {
            if let Ok(index) = key_text.parse::<u32>() {
                let tokens = token_list_tokens(state, node, attr);
                if let Some(token) = tokens.get(index as usize) {
                    return Ok(Some(PropDesc::data(
                        intern_js_str(vm, token),
                        true,
                        true,
                        true,
                    )));
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

pub fn host_define_own_prop(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    key: Value,
    desc: PropDesc,
) -> Result<bool, JsError> {
    if let Some(value) = desc.value {
        let key_text = with_js_str(vm, key, |s| s.to_owned());
        let atom = vm.intern(&key_text);
        let _ = host_set_prop(state, vm, h, Value::UNDEFINED, atom, value)?;
    }
    Ok(true)
}

pub fn host_get_proto(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
) -> Result<Option<ObjectId>, JsError> {
    if is_window_named_props(h) {
        return Ok(state.borrow().protos.event_target);
    }
    let data = state.borrow().host_objs.get(h).cloned();
    Ok(match data {
        Some(data) => host_data_proto(state, vm, &data),
        None => vm.intrinsics.object_proto,
    })
}

pub fn host_set_proto(
    _state: &Rc<RefCell<WaveWindState>>,
    _vm: &mut Vm,
    _h: HostHandle,
    _proto: Option<ObjectId>,
) -> Result<bool, JsError> {
    Ok(false)
}

pub fn host_is_extensible(
    _state: &Rc<RefCell<WaveWindState>>,
    _vm: &mut Vm,
    _h: HostHandle,
) -> Result<bool, JsError> {
    Ok(true)
}
