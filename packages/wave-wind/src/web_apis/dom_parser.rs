// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `DOMParser` and `XMLSerializer` bindings.

use markup5ever::LocalName;
use wave_dom::NodeKind;
use wave_dom::element::NamespaceId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use crate::state::{install_ctor, install_method, make_proto, with_state, with_state_mut};
use crate::traits::WaveElement;

use super::helpers::{arg, arg_string, new_object_proto, str_value, unwrap_node_arg, wrap_node_value};

// DOMParser and XMLSerializer

pub(super) fn dom_parser_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_object(new_object_proto(vm, host, "DOMParser")?))
}

pub(super) fn dom_parser_parse_from_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let html = arg_string(vm, host, args, 0)?;
    let mime = arg_string(vm, host, args, 1)?.to_ascii_lowercase();
    let doc_node = with_state_mut(|s| {
        let doc = &mut s.page.doc;
        let frag = doc.parse_fragment(&html, LocalName::from("body"), NamespaceId::Html, false);
        let doc_node = doc.create_node(NodeKind::Document);
        if mime.contains("html") {
            let html_el = doc.create_element(LocalName::from("html"), NamespaceId::Html, None);
            let head_el = doc.create_element(LocalName::from("head"), NamespaceId::Html, None);
            let body_el = doc.create_element(LocalName::from("body"), NamespaceId::Html, None);
            doc.append_child(doc_node, html_el);
            doc.append_child(html_el, head_el);
            doc.append_child(html_el, body_el);
            let kids = doc.children(frag);
            for k in kids {
                doc.detach_node(k);
                doc.append_child(body_el, k);
            }
        } else {
            let kids = doc.children(frag);
            for k in kids {
                doc.detach_node(k);
                doc.append_child(doc_node, k);
            }
        }
        doc_node
    });
    Ok(wrap_node_value(vm, doc_node))
}

pub(super) fn install_dom_parser(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "DOMParser", proto, dom_parser_ctor);
    install_method(
        vm,
        host,
        proto,
        "parseFromString",
        dom_parser_parse_from_string,
    );
}

pub(super) fn xml_serializer_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_object(new_object_proto(
        vm,
        host,
        "XMLSerializer",
    )?))
}

pub(super) fn xml_serializer_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = unwrap_node_arg(vm, arg(args, 0))?;
    let html = with_state(|s| s.page.outer_html(node));
    let _ = host;
    Ok(str_value(vm, &html))
}

pub(super) fn install_xml_serializer(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "XMLSerializer", proto, xml_serializer_ctor);
    install_method(
        vm,
        host,
        proto,
        "serializeToString",
        xml_serializer_to_string,
    );
}
