// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document, DocumentFragment, ShadowRoot and SVG alias prototype installation.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{install_ctor, with_state, with_state_mut};
use crate::traits::WaveDocument;
use crate::wind_interface;

use super::collections::{
    doc_get_elements_by_class_name_collection, doc_get_elements_by_tag_name_collection,
    doc_get_elements_by_tag_name_ns_collection,
};
use super::install::DomProtos;
use super::document::*;
use super::document_fragments::*;
use super::document_nodes::*;
use super::editing::*;
use super::helpers::*;
use super::html_element::*;
use super::mutation::{args_to_nodes, dom_insert_before, remove_all_children};

pub(super) fn install_document_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    super::xpath::install_xpath(vm, host);
    let document_proto = vm
        .heap
        .header(protos.document)
        .proto
        .unwrap_or(protos.document);
    install_document_members(vm, host, document_proto);
    install_ctor(vm, host, "HTMLDocument", protos.html_document, ctor_illegal);
    install_ctor(vm, host, "XMLDocument", protos.xml_document, ctor_illegal);
    install_event_handler_props(vm, host, document_proto);
    install_ctor(
        vm,
        host,
        "DocumentFragment",
        protos.document_fragment,
        fragment_ctor,
    );
    install_fragment_members(vm, host, protos.document_fragment);
    install_fragment_members(vm, host, protos.shadow_root);
    install_ctor_shared(vm, host, "ShadowRoot", protos.shadow_root, ctor_illegal);
    install_ctor(vm, host, "SVGSVGElement", protos.svg_element, ctor_illegal);
    install_ctor_shared(
        vm,
        host,
        "SVGGraphicsElement",
        protos.svg_element,
        ctor_illegal,
    );
    install_ctor_shared(vm, host, "SVGPathElement", protos.svg_element, ctor_illegal);
    install_ctor_shared(vm, host, "SVGGElement", protos.svg_element, ctor_illegal);
    install_ctor_shared(
        vm,
        host,
        "SVGCircleElement",
        protos.svg_element,
        ctor_illegal,
    );
    install_ctor_shared(vm, host, "SVGRectElement", protos.svg_element, ctor_illegal);
    super::node::install_post_install(vm, host);
}

fn convert_nodes_to_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Option<NodeId>, JsError> {
    if args.is_empty() {
        return Ok(None);
    }
    let nodes = args_to_nodes(vm, host, args)?;
    if nodes.len() == 1 {
        return Ok(Some(nodes[0]));
    }
    let fragment = with_state_mut(|s| s.page.create_document_fragment());
    for node in nodes {
        dom_insert_before(vm, host, fragment, node, None)?;
    }
    Ok(Some(fragment))
}

fn doc_prepend(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let Some(child) = convert_nodes_to_node(vm, host, args)? else {
        return Ok(Value::UNDEFINED);
    };
    let reference = first_child_of(vm, parent);
    super::node::pre_insert_validity(vm, host, parent, child, reference)?;
    dom_insert_before(vm, host, parent, child, reference)?;
    Ok(Value::UNDEFINED)
}

fn doc_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let Some(child) = convert_nodes_to_node(vm, host, args)? else {
        return Ok(Value::UNDEFINED);
    };
    super::node::pre_insert_validity(vm, host, parent, child, None)?;
    dom_insert_before(vm, host, parent, child, None)?;
    Ok(Value::UNDEFINED)
}

fn doc_replace_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let child = convert_nodes_to_node(vm, host, args)?;
    remove_all_children(vm, host, parent);
    if let Some(child) = child {
        super::node::pre_insert_validity(vm, host, parent, child, None)?;
        dom_insert_before(vm, host, parent, child, None)?;
    }
    Ok(Value::UNDEFINED)
}

fn doc_create_attribute_ns(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let ns_uri = opt_str(vm, host, args, 0);
    let qualified = arg_str(vm, host, args, 1);
    if qualified.is_empty() {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The name provided is empty.",
        ));
    }
    let (prefix, local) = match qualified.find(':') {
        Some(idx) if idx > 0 => (&qualified[..idx], &qualified[idx + 1..]),
        _ => ("", qualified.as_str()),
    };
    let is_html = ns_uri.as_deref() == Some("http://www.w3.org/1999/xhtml");
    let local_name = if is_html {
        local.to_ascii_lowercase()
    } else {
        local.to_owned()
    };
    let name = if prefix.is_empty() {
        local_name.clone()
    } else {
        format!("{prefix}:{local_name}")
    };
    let ns_value = match ns_uri.as_deref() {
        Some(uri) => str_value(vm, uri),
        None => Value::NULL,
    };
    let prefix_value = if prefix.is_empty() {
        Value::NULL
    } else {
        str_value(vm, prefix)
    };
    let name_v = str_value(vm, &name);
    let local_v = str_value(vm, &local_name);
    let empty = str_value(vm, "");
    let attr_proto = global_proto(vm, host, "Attr");
    Ok(make_plain_object_with_proto(
        vm,
        host,
        attr_proto,
        &[
            ("name", name_v),
            ("localName", local_v),
            ("namespaceURI", ns_value),
            ("prefix", prefix_value),
            ("value", empty),
            ("specified", Value::TRUE),
            ("ownerElement", Value::NULL),
            ("ownerDocument", this),
            ("nodeType", Value::from_i32(2)),
            ("nodeName", name_v),
        ],
    ))
}

wind_interface! {
    fn install_document_members(vm, host, proto) {
        ctor "Document" => document_ctor;
        readonly "documentElement" => doc_document_element;
        readonly "head" => doc_head;
        readonly "body" => doc_body;
        readonly "doctype" => doc_doctype;
        prop "title" => (doc_title_get, doc_title_set);
        readonly "URL" => doc_url_get;
        readonly "documentURI" => doc_url_get;
        readonly "baseURI" => doc_base_uri;
        get "domain" (|vm, _host, _node| {
            let host = with_state(|s| s.url.host_str().unwrap_or("").to_owned());
            str_value(vm, &host)
        });
        get "referrer" (|vm, _host, _node| {
            let referrer = with_state(|s| s.referrer.clone());
            str_value(vm, &referrer)
        });
        prop "cookie" => (doc_cookie_get, doc_cookie_set);
        get "readyState" (|vm, _host, _node| {
            let state = with_state(|s| s.ready_state);
            str_value(vm, state)
        });
        get "currentScript" (|vm, _host, _node| {
            let script = with_state(|s| s.current_script);
            wrap_opt(vm, script)
        });
        readonly "defaultView" => doc_default_view;
        readonly "location" => doc_location;
        get "activeElement" (|vm, _host, _node| {
            let active = with_state(|s| s.page.active_element());
            wrap_opt(vm, active)
        });
        get "scrollingElement" (|vm, _host, _node| {
            let node = with_state(|s| s.page.document_element());
            wrap_opt(vm, node)
        });
        readonly "styleSheets" => doc_style_sheets;
        readonly "scripts" => doc_scripts;
        readonly "images" => doc_images;
        readonly "links" => doc_links;
        readonly "forms" => doc_forms;
        readonly "embeds" => doc_embeds;
        readonly "plugins" => doc_embeds;
        readonly "characterSet" => doc_character_set;
        readonly "charset" => doc_character_set;
        readonly "inputEncoding" => doc_character_set;
        readonly "contentType" => doc_content_type;
        readonly "compatMode" => doc_compat_mode;
        prop "dir" => (doc_dir_get, doc_dir_set);
        readonly "designMode" => doc_design_mode;
        readonly "hidden" => doc_false;
        readonly "visibilityState" => doc_visible_state;
        readonly "fullscreenElement" => doc_fullscreen_element;
        readonly "fullscreenEnabled" => doc_true;
        readonly "pointerLockElement" => doc_pointer_lock_element;
        readonly "implementation" => doc_implementation;
        readonly "fonts" => doc_fonts;
        readonly "timeline" => doc_timeline;
        prop "adoptedStyleSheets" => (
            doc_adopted_style_sheets_get,
            doc_adopted_style_sheets_set
        );
        method "createElement" => doc_create_element;
        method "createElementNS" => doc_create_element_ns;
        method "createTextNode" => doc_create_text_node;
        method "createComment" => doc_create_comment;
        method "createProcessingInstruction" => doc_create_processing_instruction;
        method "createDocumentFragment" => doc_create_document_fragment;
        method "getElementById" => doc_get_element_by_id;
        method "querySelector" => doc_query_selector;
        method "querySelectorAll" => doc_query_selector_all;
        method "evaluate" => super::xpath::document_evaluate;
        method "createExpression" => super::xpath::create_expression;
        method "createNSResolver" => super::xpath::create_ns_resolver;
        method "getElementsByTagName" => doc_get_elements_by_tag_name;
        method "getElementsByTagName" => doc_get_elements_by_tag_name_collection;
        method "getElementsByTagNameNS" => doc_get_elements_by_tag_name_ns_collection;
        method "getElementsByClassName" => doc_get_elements_by_class_name;
        method "getElementsByClassName" => doc_get_elements_by_class_name_collection;
        method "getElementsByName" => doc_get_elements_by_name;
        method "hasFocus" => doc_has_focus;
        method "createEvent" => doc_create_event;
        method "importNode" => doc_import_node;
        method "adoptNode" => doc_adopt_node;
        method "elementFromPoint" => doc_element_from_point;
        method "elementsFromPoint" => doc_elements_from_point;
        method "execCommand" => doc_exec_command;
        method "queryCommandSupported" => doc_query_command_supported;
        method "queryCommandEnabled" => doc_query_command_enabled;
        method "queryCommandIndeterm" => doc_query_command_indeterm;
        method "queryCommandState" => doc_query_command_state;
        method "queryCommandValue" => doc_query_command_value;
        method "write" => doc_write;
        method "writeln" => doc_writeln;
        method "open" => doc_open;
        method "close" => doc_close;
        method "createRange" => doc_create_range;
        method "getSelection" => doc_get_selection;
        method "createTreeWalker" => doc_create_tree_walker;
        method "createNodeIterator" => doc_create_node_iterator;
        method "createAttribute" => doc_create_attribute;
        method "createAttributeNS" => doc_create_attribute_ns;
        method "createCDATASection" => doc_create_cdata_section;
        method "getAnimations" => doc_get_animations;
        method "exitFullscreen" => doc_exit_fullscreen;
        method "exitPointerLock" => doc_exit_pointer_lock;
        method "append" => doc_append;
        method "prepend" => doc_prepend;
        method "replaceChildren" => doc_replace_children;
    }
}

wind_interface! {
    fn install_fragment_members(vm, host, proto) {
        readonly "children" => fragment_children;
        readonly "childElementCount" => fragment_child_element_count;
        readonly "firstElementChild" => fragment_first_element_child;
        readonly "lastElementChild" => fragment_last_element_child;
        method "querySelector" => fragment_query_selector;
        method "querySelectorAll" => fragment_query_selector_all;
        method "getElementById" => fragment_get_element_by_id;
        method "getElementsByTagName" => fragment_get_elements_by_tag_name;
        method "getElementsByClassName" => fragment_get_elements_by_class_name;
        method "append" => fragment_append;
        method "prepend" => fragment_prepend;
        method "replaceChildren" => fragment_replace_children;
    }
}
