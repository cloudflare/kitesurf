// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element attribute getters, setters, namespaces, Attr nodes and selector errors.

use markup5ever::{LocalName, Namespace, Prefix};
use wave_dom::element::NamespaceId;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{make_js_array, with_state, with_state_mut};
use crate::strings::with_js_str;
use crate::traits::{WaveElement, WavePage};

use super::collections::bump_dom_epoch;
use super::event_target::sync_shadowed_handler_attr;
use super::helpers::{
    arg, arg_str, bool_of, ext_notify_attribute, global_proto, make_plain_object_with_proto,
    opt_str, str_of, str_value, this_node,
};
use super::named_props::sync_named_after_attr;

/// Encode an attribute's namespace URI with its local name for mutation observer records.
const MUTATION_NS_SEP: char = '\u{1f}';

pub(super) fn encode_mutation_attr_name(name: &str, namespace: Option<&str>) -> String {
    match namespace {
        Some(uri) => format!("{name}{MUTATION_NS_SEP}{uri}"),
        None => name.to_owned(),
    }
}

pub(super) fn attr_local_name_for(_vm: &mut Vm, _node: NodeId, raw: &str) -> LocalName {
    LocalName::from(raw)
}

struct FirstAttr {
    name: String,
    value: String,
}

fn qname_matches(prefix: Option<&Prefix>, local: &LocalName, wanted: &str) -> bool {
    let local: &str = local.as_ref();
    match prefix.filter(|p| !p.is_empty()) {
        Some(prefix) => {
            let prefix: &str = prefix.as_ref();
            let bytes = wanted.as_bytes();
            let prefix_bytes = prefix.as_bytes();
            let local_bytes = local.as_bytes();
            bytes.len() == prefix_bytes.len() + 1 + local_bytes.len()
                && bytes.starts_with(prefix_bytes)
                && bytes[prefix_bytes.len()] == b':'
                && &bytes[prefix_bytes.len() + 1..] == local_bytes
        }
        None => wanted == local,
    }
}

fn qualified_name(prefix: Option<&Prefix>, local: &LocalName) -> String {
    match prefix.filter(|p| !p.is_empty()) {
        Some(prefix) => {
            let prefix: &str = prefix.as_ref();
            let local: &str = local.as_ref();
            let mut out = String::with_capacity(prefix.len() + 1 + local.len());
            out.push_str(prefix);
            out.push(':');
            out.push_str(local);
            out
        }
        None => {
            let local: &str = local.as_ref();
            local.to_owned()
        }
    }
}

fn find_first_attr_for_qname(page: &WavePage, node: NodeId, wanted: &str) -> Option<FirstAttr> {
    let el = page.doc.element(node)?;
    let pool = page.doc.attr_pool();
    let strings = page.doc.strings();
    let attrs = el.attrs(pool);
    for (rel, entry) in attrs.iter().enumerate() {
        let slot = el.attr_start + rel as u32;
        let prefix = pool.prefix(slot);
        let local = pool.names.name(entry.name);
        if !qname_matches(prefix, local, wanted) {
            continue;
        }
        return Some(FirstAttr {
            name: qualified_name(prefix, local),
            value: strings.get(entry.value).to_owned(),
        });
    }
    None
}

fn lowercase_attr_name_in_place(page: &WavePage, node: NodeId, name: &mut str) {
    if page.namespace(node).is_some_and(|ns| ns.is_html()) {
        name.make_ascii_lowercase();
    }
}

pub(super) fn resolve_local_name(vm: &mut Vm, node: NodeId, value: Value) -> LocalName {
    let is_html = with_state(|s| s.page.namespace(node).is_some_and(|ns| ns.is_html()));
    if is_html {
        let id = with_state_mut(|s| s.strings.resolve_name_lower(vm, value));
        return with_state(|s| s.strings.local_name_of(id).clone());
    }
    let raw = with_js_str(vm, value, |s| s.to_owned());
    LocalName::from(raw.as_str())
}

fn hidden_nonce(vm: &Vm, node: NodeId, name: &str) -> bool {
    name.eq_ignore_ascii_case("nonce")
        && super::helpers::is_connected(vm, node)
        && crate::script_gate::nonce_attribute_hidden()
}

pub(super) fn element_get_attribute(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let mut raw = str_of(vm, host, arg(args, 0));
    let found = with_state_mut(|s| {
        lowercase_attr_name_in_place(&s.page, node, &mut raw);
        let el = s.page.doc.element(node)?;
        let pool = s.page.doc.attr_pool();
        let attrs = el.attrs(pool);
        let mut hit = None;
        for (rel, entry) in attrs.iter().enumerate() {
            let slot = el.attr_start + rel as u32;
            if qname_matches(pool.prefix(slot), pool.names.name(entry.name), &raw) {
                hit = Some(entry.value);
                break;
            }
        }
        let val_id = hit?;
        let text = s.page.doc.strings().get(val_id);
        Some(s.strings.js_for_wave_interned(vm, val_id.index(), text))
    });
    let Some(value) = found else {
        return Ok(Value::NULL);
    };
    if hidden_nonce(vm, node, &raw) {
        return Ok(str_value(vm, ""));
    }
    Ok(value)
}

pub(super) fn element_set_attribute(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    let local = resolve_local_name(vm, node, value);
    let attr_name = local.to_string();
    let text = str_of(vm, host, arg(args, 1));
    let sync_named = attr_name.eq_ignore_ascii_case("id") || attr_name.eq_ignore_ascii_case("name");
    let outcome = with_state_mut(|s| {
        let notify = !s.observers.mutation_observers.is_empty();
        let wanted: &str = local.as_ref();
        let matched = {
            let el = s.page.doc.element(node);
            match el {
                Some(el) => {
                    let pool = s.page.doc.attr_pool();
                    let strings = s.page.doc.strings();
                    let attrs = el.attrs(pool);
                    let mut found = None;
                    for (rel, entry) in attrs.iter().enumerate() {
                        let slot = el.attr_start + rel as u32;
                        let prefix = pool.prefix(slot);
                        let local = pool.names.name(entry.name);
                        if !qname_matches(prefix, local, wanted) {
                            continue;
                        }
                        let value = strings.get(entry.value);
                        found = Some((
                            local.clone(),
                            entry.name.ns(),
                            prefix.cloned(),
                            pool.custom_attr_ns(slot).cloned(),
                            value == text.as_str(),
                            notify.then(|| value.to_owned()),
                        ));
                        break;
                    }
                    found
                }
                None => None,
            }
        };
        if let Some((attr_local, ns, prefix, custom, same, old)) = matched {
            if same && !notify {
                return None;
            }
            let ns_uri = notify.then(|| match ns {
                NamespaceId::Custom => custom.as_ref().map(|n| n.to_string()),
                other => namespace_uri_for(other),
            });
            if ns == NamespaceId::Custom {
                s.page.doc.set_attr_with_custom_ns(
                    node,
                    attr_local,
                    ns,
                    prefix,
                    custom.as_ref(),
                    &text,
                );
            } else {
                s.page.doc.set_attr(node, attr_local, ns, prefix, &text);
            }
            s.page.dom_ops += 1;
            s.page.mark_mutated();
            let record_name = ns_uri
                .as_ref()
                .map(|uri| encode_mutation_attr_name(wanted, uri.as_deref()));
            return Some((old, record_name));
        }
        s.page.set_attribute(node, local.clone(), &text);
        let record_name = notify.then(|| encode_mutation_attr_name(wanted, None));
        Some((None, record_name))
    });
    let Some((old, record_name)) = outcome else {
        sync_shadowed_handler_attr(vm, host, node, &attr_name, &text);
        return Ok(Value::UNDEFINED);
    };
    bump_dom_epoch();
    crate::script_gate::note_meta_attribute_change(node, &attr_name);
    if let Some(record_name) = record_name {
        ext_notify_attribute(node, &record_name, old.clone());
    }
    crate::state::WaveWindState::notify_custom_element_attribute(
        vm,
        host,
        node,
        &attr_name,
        old.as_deref(),
        Some(&text),
        None,
    );
    sync_shadowed_handler_attr(vm, host, node, &attr_name, &text);
    if sync_named {
        sync_named_after_attr(vm, host, node);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn element_remove_attribute(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let local = resolve_local_name(vm, node, arg(args, 0));
    let sync_named = {
        let name: &str = local.as_ref();
        name.eq_ignore_ascii_case("id") || name.eq_ignore_ascii_case("name")
    };
    let outcome = with_state_mut(|s| {
        let notify = !s.observers.mutation_observers.is_empty();
        let wanted: &str = local.as_ref();
        let found = {
            let el = s.page.doc.element(node)?;
            let pool = s.page.doc.attr_pool();
            let strings = s.page.doc.strings();
            let attrs = el.attrs(pool);
            let mut found = None;
            for (rel, entry) in attrs.iter().enumerate() {
                let slot = el.attr_start + rel as u32;
                let prefix = pool.prefix(slot);
                let local = pool.names.name(entry.name);
                if !qname_matches(prefix, local, wanted) {
                    continue;
                }
                let record_name = notify.then(|| {
                    let ns_uri = match entry.name.ns() {
                        NamespaceId::Custom => pool.custom_attr_ns(slot).map(|n| n.to_string()),
                        other => namespace_uri_for(other),
                    };
                    let name = qualified_name(prefix, local);
                    encode_mutation_attr_name(&name, ns_uri.as_deref())
                });
                let old = notify.then(|| strings.get(entry.value).to_owned());
                found = Some((local.clone(), entry.name.ns(), old, record_name));
                break;
            }
            found
        };
        let (attr_local, ns, old, record_name) = found?;
        let removed = s.page.doc.remove_attr(node, &attr_local, ns);
        if removed {
            s.page.dom_ops += 1;
            s.page.mark_mutated();
        }
        Some((removed, old, record_name))
    });
    let Some((removed, old, record_name)) = outcome else {
        return Ok(Value::UNDEFINED);
    };
    if removed {
        bump_dom_epoch();
        if let Some(record_name) = record_name {
            ext_notify_attribute(node, &record_name, old.clone());
        }
        let attr_name: &str = local.as_ref();
        crate::state::WaveWindState::notify_custom_element_attribute(
            vm,
            host,
            node,
            attr_name,
            old.as_deref(),
            None,
            None,
        );
        if sync_named {
            sync_named_after_attr(vm, host, node);
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn element_has_attribute(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let mut raw = str_of(vm, host, arg(args, 0));
    let found = with_state(|s| {
        lowercase_attr_name_in_place(&s.page, node, &mut raw);
        let Some(el) = s.page.doc.element(node) else {
            return false;
        };
        let pool = s.page.doc.attr_pool();
        el.attrs(pool).iter().enumerate().any(|(rel, entry)| {
            let slot = el.attr_start + rel as u32;
            qname_matches(pool.prefix(slot), pool.names.name(entry.name), &raw)
        })
    });
    Ok(if found { Value::TRUE } else { Value::FALSE })
}

pub(super) fn element_toggle_attribute(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let local = resolve_local_name(vm, node, arg(args, 0));
    let attr_name = local.to_string();
    let force = args
        .get(1)
        .filter(|v| !v.is_undefined())
        .map(|v| bool_of(vm, *v));
    let existed = with_state(|s| s.page.has_attribute(node, &local));
    let target = force.unwrap_or(!existed);
    if target != existed {
        if target {
            let value = if args.get(2).is_some_and(|v| !v.is_undefined()) {
                str_of(vm, host, arg(args, 2))
            } else {
                String::new()
            };
            with_state_mut(|s| {
                s.page.set_attribute(node, local, &value);
            });
            ext_notify_attribute(node, &attr_name, None);
            crate::script_gate::note_meta_attribute_change(node, &attr_name);
        } else {
            let old = with_state_mut(|s| {
                let old = s
                    .page
                    .get_attribute(node, &local)
                    .map(|(_, v)| v.to_owned());
                s.page.remove_attribute(node, &local);
                old
            });
            ext_notify_attribute(node, &attr_name, old);
        }
        bump_dom_epoch();
        if attr_name.eq_ignore_ascii_case("id") || attr_name.eq_ignore_ascii_case("name") {
            sync_named_after_attr(vm, host, node);
        }
    }
    Ok(if target { Value::TRUE } else { Value::FALSE })
}

pub(super) fn element_get_attribute_names(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let names = with_state(|s| s.page.attribute_names(node));
    let items: Vec<Value> = names.iter().map(|n| str_value(vm, n)).collect();
    let _ = host;
    Ok(make_js_array(vm, host, &items, None))
}

pub(super) fn element_has_attributes(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let has = with_state(|s| {
        s.page
            .doc
            .element(node)
            .is_some_and(|el| !el.attrs(s.page.doc.attr_pool()).is_empty())
    });
    Ok(if has { Value::TRUE } else { Value::FALSE })
}

pub(super) fn element_get_attribute_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let mut raw = str_of(vm, host, arg(args, 0));
    let found = with_state(|s| {
        lowercase_attr_name_in_place(&s.page, node, &mut raw);
        find_first_attr_for_qname(&s.page, node, &raw)
    });
    match found {
        Some(attr) => {
            let name = attr.name;
            let text = if hidden_nonce(vm, node, &raw) {
                String::new()
            } else {
                attr.value
            };
            let name_v = str_value(vm, &name);
            let value_v = str_value(vm, &text);
            let local_v = str_value(vm, &name);
            let attr_proto = global_proto(vm, host, "Attr");
            let obj = make_plain_object_with_proto(
                vm,
                host,
                attr_proto,
                &[
                    ("name", name_v),
                    ("value", value_v),
                    ("nodeValue", value_v),
                    ("textContent", value_v),
                    ("localName", local_v),
                    ("namespaceURI", Value::NULL),
                    ("prefix", Value::NULL),
                    ("ownerElement", this),
                    ("specified", Value::TRUE),
                    ("nodeType", Value::from_i32(2)),
                    ("nodeName", name_v),
                ],
            );
            Ok(obj)
        }
        None => Ok(Value::NULL),
    }
}

pub(super) fn namespace_uri_for(ns: NamespaceId) -> Option<String> {
    match ns {
        NamespaceId::Html => Some("http://www.w3.org/1999/xhtml".to_owned()),
        NamespaceId::Svg => Some("http://www.w3.org/2000/svg".to_owned()),
        NamespaceId::MathMl => Some("http://www.w3.org/1998/Math/MathML".to_owned()),
        NamespaceId::XLink => Some("http://www.w3.org/1999/xlink".to_owned()),
        NamespaceId::Xml => Some("http://www.w3.org/XML/1998/namespace".to_owned()),
        NamespaceId::Xmlns => Some("http://www.w3.org/2000/xmlns/".to_owned()),
        NamespaceId::None | NamespaceId::Custom => None,
    }
}

pub(super) fn element_get_attribute_node_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns_uri = opt_str(vm, host, args, 0);
    let local_raw = arg_str(vm, host, args, 1);
    let local = attr_local_name_for(vm, node, &local_raw);
    let ns_id = ns_id_from_uri(ns_uri.as_deref());
    let found = with_state(|s| {
        let el = s.page.doc.element(node)?;
        let pool = s.page.doc.attr_pool();
        let strings = s.page.doc.strings();
        let attrs = el.attrs(pool);
        for (rel, entry) in attrs.iter().enumerate() {
            if entry.name.ns() != ns_id || *pool.names.name(entry.name) != local {
                continue;
            }
            let slot = el.attr_start + rel as u32;
            let prefix = pool.prefix(slot).map(|p| p.to_string());
            let local_name = pool.names.name(entry.name).to_string();
            let name = match &prefix {
                Some(p) => format!("{p}:{local_name}"),
                None => local_name.clone(),
            };
            let ns_uri = match entry.name.ns() {
                NamespaceId::Custom => pool.custom_attr_ns(slot).map(|n| n.to_string()),
                other => namespace_uri_for(other),
            };
            return Some((
                name,
                local_name,
                ns_uri,
                prefix,
                strings.get(entry.value).to_owned(),
            ));
        }
        None
    });
    let Some((name, local_name, ns_uri, prefix, value)) = found else {
        return Ok(Value::NULL);
    };
    let value = if ns_uri.is_none() && hidden_nonce(vm, node, &local_name) {
        String::new()
    } else {
        value
    };
    let name_v = str_value(vm, &name);
    let local_v = str_value(vm, &local_name);
    let value_v = str_value(vm, &value);
    let ns_v = match ns_uri {
        Some(s) => str_value(vm, &s),
        None => Value::NULL,
    };
    let prefix_v = match prefix {
        Some(p) => str_value(vm, &p),
        None => Value::NULL,
    };
    let attr_proto = global_proto(vm, host, "Attr");
    Ok(make_plain_object_with_proto(
        vm,
        host,
        attr_proto,
        &[
            ("name", name_v),
            ("nodeName", name_v),
            ("localName", local_v),
            ("value", value_v),
            ("nodeValue", value_v),
            ("textContent", value_v),
            ("namespaceURI", ns_v),
            ("prefix", prefix_v),
            ("specified", Value::TRUE),
            ("ownerElement", this),
            ("nodeType", Value::from_i32(2)),
        ],
    ))
}

pub(super) fn ns_id_from_uri(uri: Option<&str>) -> NamespaceId {
    match uri {
        None | Some("") => NamespaceId::None,
        Some("http://www.w3.org/1999/xhtml") => NamespaceId::Html,
        Some("http://www.w3.org/2000/svg") => NamespaceId::Svg,
        Some("http://www.w3.org/1998/Math/MathML") => NamespaceId::MathMl,
        Some("http://www.w3.org/1999/xlink") => NamespaceId::XLink,
        Some("http://www.w3.org/XML/1998/namespace") => NamespaceId::Xml,
        Some("http://www.w3.org/2000/xmlns/") => NamespaceId::Xmlns,
        Some(_) => NamespaceId::Custom,
    }
}

fn find_attr_ns_value(
    page: &crate::traits::WavePage,
    node: NodeId,
    ns_id: NamespaceId,
    ns_uri: Option<&str>,
    local: &LocalName,
) -> Option<String> {
    if ns_id == NamespaceId::Custom {
        let el = page.doc.element(node)?;
        let pool = page.doc.attr_pool();
        let strings = page.doc.strings();
        let uri = ns_uri.unwrap_or("");
        for (rel, entry) in el.attrs(pool).iter().enumerate() {
            if pool.names.name(entry.name) != local || entry.name.ns() != NamespaceId::Custom {
                continue;
            }
            let slot = el.attr_start + rel as u32;
            let exact = pool.custom_attr_ns(slot).is_some_and(|n| {
                let s: &str = n.as_ref();
                s == uri
            });
            if exact {
                return Some(strings.get(entry.value).to_owned());
            }
        }
        return None;
    }
    page.doc.attr_ns(node, ns_id, local).map(str::to_owned)
}

pub(super) fn element_set_attribute_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns_uri = opt_str(vm, host, args, 0).filter(|s| !s.is_empty());
    let qualified = arg_str(vm, host, args, 1);
    let value = str_of(vm, host, arg(args, 2));
    let (prefix, local_part) = match qualified.split_once(':') {
        Some((p, l)) => (Some(markup5ever::Prefix::from(p)), l.to_owned()),
        None => (None, qualified.clone()),
    };
    let local = attr_local_name_for(vm, node, &local_part);
    let ns_id = ns_id_from_uri(ns_uri.as_deref());
    let old = with_state(|s| find_attr_ns_value(&s.page, node, ns_id, ns_uri.as_deref(), &local));
    with_state_mut(|s| {
        if ns_id == NamespaceId::Custom {
            let ns_atom = ns_uri.as_deref().map(Namespace::from);
            s.page.doc.set_attr_with_custom_ns(
                node,
                local.clone(),
                ns_id,
                prefix,
                ns_atom.as_ref(),
                &value,
            );
        } else {
            s.page
                .doc
                .set_attr(node, local.clone(), ns_id, prefix, &value);
        }
        s.page.mark_mutated();
    });
    bump_dom_epoch();
    crate::script_gate::note_meta_attribute_change(node, &local_part);
    let record_name = encode_mutation_attr_name(&local_part, ns_uri.as_deref());
    ext_notify_attribute(node, &record_name, old);
    if local_part.eq_ignore_ascii_case("id") || local_part.eq_ignore_ascii_case("name") {
        sync_named_after_attr(vm, host, node);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn element_get_attribute_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns_uri = opt_str(vm, host, args, 0).filter(|s| !s.is_empty());
    let local = arg_str(vm, host, args, 1);
    let local = attr_local_name_for(vm, node, &local);
    let ns_id = ns_id_from_uri(ns_uri.as_deref());
    let found = with_state(|s| find_attr_ns_value(&s.page, node, ns_id, ns_uri.as_deref(), &local));
    match found {
        Some(text) => {
            if ns_uri.is_none() && hidden_nonce(vm, node, local.as_ref()) {
                return Ok(str_value(vm, ""));
            }
            Ok(str_value(vm, &text))
        }
        None => Ok(Value::NULL),
    }
}

pub(super) fn element_remove_attribute_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns_uri = opt_str(vm, host, args, 0).filter(|s| !s.is_empty());
    let local_part = arg_str(vm, host, args, 1);
    let local = attr_local_name_for(vm, node, &local_part);
    let ns_id = ns_id_from_uri(ns_uri.as_deref());
    let old = with_state(|s| find_attr_ns_value(&s.page, node, ns_id, ns_uri.as_deref(), &local));
    let Some(old) = old else {
        return Ok(Value::UNDEFINED);
    };
    let removed = with_state_mut(|s| {
        let removed = s.page.doc.remove_attr(node, &local, ns_id);
        if removed {
            s.page.mark_mutated();
        }
        removed
    });
    if removed {
        bump_dom_epoch();
        let record_name = encode_mutation_attr_name(&local_part, ns_uri.as_deref());
        ext_notify_attribute(node, &record_name, Some(old));
        if local_part.eq_ignore_ascii_case("id") || local_part.eq_ignore_ascii_case("name") {
            sync_named_after_attr(vm, host, node);
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn element_has_attribute_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ns_uri = opt_str(vm, host, args, 0).filter(|s| !s.is_empty());
    let local = arg_str(vm, host, args, 1);
    let local = attr_local_name_for(vm, node, &local);
    let ns_id = ns_id_from_uri(ns_uri.as_deref());
    let has = with_state(|s| {
        find_attr_ns_value(&s.page, node, ns_id, ns_uri.as_deref(), &local).is_some()
    });
    Ok(if has { Value::TRUE } else { Value::FALSE })
}
