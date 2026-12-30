// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! XML name validation and DOMImplementation create-document methods.

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{NodeId, NodeKind};
use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{
    WaveWindState, install_accessor, install_ctor, install_method, type_error, with_state_mut,
};
use crate::traits::WaveNode;

use super::document_nodes::{attr_value_get, attr_value_set};
use super::helpers::{
    arg, arg_str, ctor_illegal, get_internal, global_proto, node_children, node_kind, opt_str,
    parent_of, set_internal, set_object_proto, str_of, str_value, throw_dom_exception, wrap_node,
};
use super::install::DomProtos;

fn is_excluded_name_char(c: char) -> bool {
    matches!(c, '\0' | '\t' | '\n' | '\x0C' | '\r' | ' ' | '/' | '>')
}

fn is_restricted_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | ':' | '_') || !c.is_ascii()
}

/// DOM's relaxed element local-name production (whatwg/dom#1079).
pub(super) fn is_valid_element_local_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first.is_ascii_alphabetic() {
        return !chars.any(is_excluded_name_char);
    }
    if first == ':' || first == '_' || !first.is_ascii() {
        return chars.all(is_restricted_name_char);
    }
    false
}
/// Attribute local names reject ASCII whitespace, NUL, `/`, `>` and `=`.
pub(super) fn is_valid_attribute_local_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(|c| is_excluded_name_char(c) || c == '=')
}

fn is_valid_namespace_prefix(prefix: &str) -> bool {
    !prefix.is_empty() && !prefix.chars().any(|c| is_excluded_name_char(c) || c == ':')
}

fn reject_reserved_namespace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    qualified: &str,
    prefix: Option<&str>,
    namespace: Option<&str>,
) -> Result<(), JsError> {
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";
    if prefix.is_some() && namespace.is_none() {
        return Err(throw_dom_exception(
            vm,
            host,
            "NamespaceError",
            "A namespace prefix requires a namespace.",
        ));
    }
    if prefix == Some("xml") && namespace != Some(XML_NS) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NamespaceError",
            "The prefix 'xml' can only be bound to the XML namespace.",
        ));
    }
    let uses_xmlns = qualified == "xmlns" || prefix == Some("xmlns");
    if uses_xmlns && namespace != Some(XMLNS_NS) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NamespaceError",
            "The prefix 'xmlns' can only be bound to the XMLNS namespace.",
        ));
    }
    if namespace == Some(XMLNS_NS) && qualified != "xmlns" && prefix != Some("xmlns") {
        return Err(throw_dom_exception(
            vm,
            host,
            "NamespaceError",
            "The XMLNS namespace can only be used with the xmlns prefix.",
        ));
    }
    Ok(())
}

pub(super) fn validate_qualified_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    qualified: &str,
    namespace: Option<&str>,
) -> Result<(Option<String>, String), JsError> {
    if qualified.is_empty() {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The qualified name provided is empty.",
        ));
    }
    let (prefix, local) = match qualified.find(':') {
        Some(idx) => {
            if idx == 0 || idx + 1 == qualified.len() {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "InvalidCharacterError",
                    "The qualified name provided has an empty prefix or local name.",
                ));
            }
            let prefix = &qualified[..idx];
            let local = &qualified[idx + 1..];
            if !is_valid_namespace_prefix(prefix) || !is_valid_element_local_name(local) {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "InvalidCharacterError",
                    "The qualified name provided is not valid.",
                ));
            }
            (Some(prefix), local)
        }
        None => {
            if !is_valid_element_local_name(qualified) {
                return Err(throw_dom_exception(
                    vm,
                    host,
                    "InvalidCharacterError",
                    "The qualified name provided is not valid.",
                ));
            }
            (None, qualified)
        }
    };
    reject_reserved_namespace(vm, host, qualified, prefix, namespace)?;
    Ok((prefix.map(str::to_owned), local.to_owned()))
}

pub(super) fn validate_doctype_qualified_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    qualified: &str,
) -> Result<(), JsError> {
    if qualified.chars().any(|c| c == '>' || c.is_whitespace()) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The qualified name provided is not a valid XML name.",
        ));
    }
    Ok(())
}

pub(super) fn set_owner_document_recursive(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root: NodeId,
    doc_val: Value,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let val = wrap_node(vm, node);
        set_internal(vm, host, val, "__ks_owner_document", doc_val);
        stack.extend(node_children(vm, node));
    }
}

pub(super) fn implementation_has_feature(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::TRUE)
}

pub(super) fn implementation_create_html_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let has_title = !args.is_empty() && !arg(args, 0).is_undefined();
    let title = if has_title {
        arg_str(vm, host, args, 0)
    } else {
        String::new()
    };
    let doc_node = with_state_mut(|s| {
        let doc = &mut s.page.doc;
        let doc_node = doc.create_node(NodeKind::Document);
        let doctype = doc.create_document_type("html", "", "");
        let html_el = doc.create_element(LocalName::from("html"), NamespaceId::Html, None);
        let head_el = doc.create_element(LocalName::from("head"), NamespaceId::Html, None);
        let body_el = doc.create_element(LocalName::from("body"), NamespaceId::Html, None);
        if has_title {
            let title_el = doc.create_element(LocalName::from("title"), NamespaceId::Html, None);
            let text = doc.create_text(&title);
            doc.append_child(title_el, text);
            doc.append_child(head_el, title_el);
        }
        doc.append_child(html_el, head_el);
        doc.append_child(html_el, body_el);
        doc.append_child(doc_node, doctype);
        doc.append_child(doc_node, html_el);
        doc_node
    });
    let doc_val = wrap_node(vm, doc_node);
    set_internal(vm, host, doc_val, "__ks_detached_document", Value::TRUE);
    let ct = str_value(vm, "text/html");
    set_internal(vm, host, doc_val, "__ks_content_type", ct);
    let charset = str_value(vm, "UTF-8");
    set_internal(vm, host, doc_val, "__ks_character_set", charset);
    for child in node_children(vm, doc_node) {
        set_owner_document_recursive(vm, host, child, doc_val);
    }
    Ok(doc_val)
}

pub(super) fn implementation_create_document_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 3 {
        return Err(type_error("createDocumentType requires 3 arguments"));
    }
    let qualified = arg_str(vm, host, args, 0);
    let public_id = arg_str(vm, host, args, 1);
    let system_id = arg_str(vm, host, args, 2);
    validate_doctype_qualified_name(vm, host, &qualified)?;
    let node = with_state_mut(|s| {
        s.page
            .doc
            .create_document_type(&qualified, &public_id, &system_id)
    });
    let val = wrap_node(vm, node);
    if let Some(doc) = get_internal(vm, host, this, "__ks_impl_doc") {
        set_internal(vm, host, val, "__ks_owner_document", doc);
    }
    Ok(val)
}

pub(super) fn implementation_create_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.len() < 2 {
        return Err(type_error("createDocument requires at least 2 arguments"));
    }
    let namespace_raw = opt_str(vm, host, args, 0);
    let namespace = namespace_raw.as_deref().filter(|s| !s.is_empty());
    let qn_val = arg(args, 1);
    let qualified = if qn_val.is_null() {
        String::new()
    } else {
        str_of(vm, host, qn_val)
    };
    let doctype_arg = arg(args, 2);
    let doctype_node = if doctype_arg.is_nullish() {
        None
    } else {
        match WaveWindState::unwrap_node(vm, doctype_arg) {
            Some(n) if node_kind(vm, n) == Some(NodeKind::DocumentType) => Some((n, doctype_arg)),
            _ => {
                return Err(type_error(
                    "The doctype argument must be a DocumentType or null.",
                ));
            }
        }
    };
    let (prefix, local) = if qualified.is_empty() {
        (None, String::new())
    } else {
        validate_qualified_name(vm, host, &qualified, namespace)?
    };
    let doc_node = with_state_mut(|s| s.page.doc.create_node(NodeKind::Document));
    let doc_val = wrap_node(vm, doc_node);
    if let Some(proto) = global_proto(vm, host, "XMLDocument") {
        set_object_proto(vm, host, doc_val, Value::from_object(proto));
    }
    set_internal(vm, host, doc_val, "__ks_detached_document", Value::TRUE);
    set_internal(vm, host, doc_val, "__ks_xml_document", Value::TRUE);
    let content_type = match namespace {
        Some("http://www.w3.org/1999/xhtml") => "application/xhtml+xml",
        Some("http://www.w3.org/2000/svg") => "image/svg+xml",
        _ => "application/xml",
    };
    let ct = str_value(vm, content_type);
    set_internal(vm, host, doc_val, "__ks_content_type", ct);
    let charset = str_value(vm, "UTF-8");
    set_internal(vm, host, doc_val, "__ks_character_set", charset);
    if let Some((dt_node, dt_val)) = doctype_node {
        if let Some(old_parent) = parent_of(vm, dt_node) {
            with_state_mut(|s| {
                s.page.remove_child(old_parent, dt_node);
            });
        }
        let ok = with_state_mut(|s| s.page.doc.append_child(doc_node, dt_node));
        if !ok {
            return Err(JsError::new(
                ErrorKind::Error,
                "createDocument failed to append doctype",
            ));
        }
        set_internal(vm, host, dt_val, "__ks_owner_document", doc_val);
    }
    if !qualified.is_empty() {
        let ns_id = match namespace {
            Some("http://www.w3.org/1999/xhtml") => NamespaceId::Html,
            Some("http://www.w3.org/2000/svg") => NamespaceId::Svg,
            Some("http://www.w3.org/1998/Math/MathML") => NamespaceId::MathMl,
            Some("http://www.w3.org/1999/xlink") => NamespaceId::XLink,
            Some("http://www.w3.org/XML/1998/namespace") => NamespaceId::Xml,
            Some("http://www.w3.org/2000/xmlns/") => NamespaceId::Xmlns,
            Some(_) => NamespaceId::Custom,
            None => NamespaceId::None,
        };
        let local_name = LocalName::from(local.as_str());
        let prefix_atom = prefix.as_deref().map(markup5ever::Prefix::from);
        let el = with_state_mut(|s| {
            let el = s.page.doc.create_element(local_name, ns_id, prefix_atom);
            if ns_id == NamespaceId::Custom
                && let Some(uri) = namespace
            {
                s.page
                    .doc
                    .set_element_custom_namespace(el, markup5ever::Namespace::from(uri));
            }
            s.page.doc.append_child(doc_node, el);
            el
        });
        let el_val = wrap_node(vm, el);
        set_internal(vm, host, el_val, "__ks_owner_document", doc_val);
    }
    Ok(doc_val)
}

fn is_valid_xml_name_utf16(units: &[u16]) -> bool {
    let mut index = 0usize;
    let mut first = true;
    while index < units.len() {
        let unit = units[index];
        let ch = if (0xD800..=0xDBFF).contains(&unit) {
            let Some(&low) = units.get(index + 1) else {
                return false;
            };
            if !(0xDC00..=0xDFFF).contains(&low) {
                return false;
            }
            index += 2;
            let code = 0x10000 + (((unit as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
            char::from_u32(code).unwrap_or('\u{FFFD}')
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            return false;
        } else {
            index += 1;
            char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}')
        };
        if first {
            if !super::document_nodes::is_xml_name_start(ch) {
                return false;
            }
            first = false;
        } else if !super::document_nodes::is_xml_name_char(ch) {
            return false;
        }
    }
    !first
}

pub(super) fn create_processing_instruction_checked(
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
    let target_units = super::character_data::value_to_utf16(vm, host, arg(args, 0));
    if !is_valid_xml_name_utf16(&target_units) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The target provided is not a valid XML name.",
        ));
    }
    let data_units = super::character_data::value_to_utf16(vm, host, arg(args, 1));
    if data_units
        .windows(2)
        .any(|pair| pair[0] == 0x003F && pair[1] == 0x003E)
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The data provided contains '?>'.",
        ));
    }
    super::document_nodes::doc_create_processing_instruction(vm, host, this, args)
}

pub(super) fn install_document_impl_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    // ---- DOMImplementation / NamedNodeMap / Attr ----
    install_method(
        vm,
        host,
        protos.dom_implementation,
        "hasFeature",
        implementation_has_feature,
    );
    install_method(
        vm,
        host,
        protos.dom_implementation,
        "createHTMLDocument",
        implementation_create_html_document,
    );
    install_method(
        vm,
        host,
        protos.dom_implementation,
        "createDocumentType",
        implementation_create_document_type,
    );
    install_method(
        vm,
        host,
        protos.dom_implementation,
        "createDocument",
        implementation_create_document,
    );
    install_ctor(
        vm,
        host,
        "DOMImplementation",
        protos.dom_implementation,
        ctor_illegal,
    );
    install_ctor(
        vm,
        host,
        "NamedNodeMap",
        protos.named_node_map,
        ctor_illegal,
    );
    install_ctor(vm, host, "Attr", protos.attr_proto, ctor_illegal);
    install_accessor(
        vm,
        host,
        protos.attr_proto,
        "nodeValue",
        Some(attr_value_get),
        Some(attr_value_set),
    );
    install_accessor(
        vm,
        host,
        protos.attr_proto,
        "textContent",
        Some(attr_value_get),
        Some(attr_value_set),
    );
}
