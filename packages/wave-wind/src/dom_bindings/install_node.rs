// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Node prototype installation.

use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{install_accessor, install_ctor, install_data, install_method};

use super::helpers::ctor_illegal;
use super::install::DomProtos;
use super::node::{
    node_append_child, node_base_uri, node_child_nodes, node_clone_node,
    node_compare_document_position, node_contains, node_first_child, node_get_root_node,
    node_has_child_nodes, node_insert_before, node_is_connected, node_is_equal_node,
    node_is_same_node, node_last_child, node_name, node_next_sibling, node_node_value,
    node_node_value_set, node_normalize, node_owner_document, node_parent_element,
    node_parent_node, node_previous_sibling, node_remove_child, node_replace_child,
    node_text_content, node_text_content_set, node_type,
};

pub(super) fn install_node_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, protos: &DomProtos) {
    // ---- Node ----
    let node_ctor = install_ctor(vm, host, "Node", protos.node, ctor_illegal);
    let node_constants: &[(&str, i32)] = &[
        ("ELEMENT_NODE", 1),
        ("ATTRIBUTE_NODE", 2),
        ("TEXT_NODE", 3),
        ("CDATA_SECTION_NODE", 4),
        ("PROCESSING_INSTRUCTION_NODE", 7),
        ("COMMENT_NODE", 8),
        ("DOCUMENT_NODE", 9),
        ("DOCUMENT_TYPE_NODE", 10),
        ("DOCUMENT_FRAGMENT_NODE", 11),
        ("DOCUMENT_POSITION_DISCONNECTED", 1),
        ("DOCUMENT_POSITION_PRECEDING", 2),
        ("DOCUMENT_POSITION_FOLLOWING", 4),
        ("DOCUMENT_POSITION_CONTAINS", 8),
        ("DOCUMENT_POSITION_CONTAINED_BY", 16),
        ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32),
    ];
    for &(name, value) in node_constants {
        let val = Value::from_i32(value);
        install_data(vm, host, node_ctor, name, val, false, true, false);
        install_data(vm, host, protos.node, name, val, false, true, false);
    }
    install_accessor(vm, host, protos.node, "nodeType", Some(node_type), None);
    install_accessor(vm, host, protos.node, "nodeName", Some(node_name), None);
    install_accessor(
        vm,
        host,
        protos.node,
        "ownerDocument",
        Some(node_owner_document),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.node,
        "parentNode",
        Some(node_parent_node),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.node,
        "parentElement",
        Some(node_parent_element),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.node,
        "firstChild",
        Some(node_first_child),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.node,
        "lastChild",
        Some(node_last_child),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.node,
        "nextSibling",
        Some(node_next_sibling),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.node,
        "previousSibling",
        Some(node_previous_sibling),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.node,
        "childNodes",
        Some(node_child_nodes),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.node,
        "isConnected",
        Some(node_is_connected),
        None,
    );
    install_accessor(vm, host, protos.node, "baseURI", Some(node_base_uri), None);
    install_accessor(
        vm,
        host,
        protos.node,
        "textContent",
        Some(node_text_content),
        Some(node_text_content_set),
    );
    install_accessor(
        vm,
        host,
        protos.node,
        "nodeValue",
        Some(node_node_value),
        Some(node_node_value_set),
    );
    install_method(vm, host, protos.node, "appendChild", node_append_child);
    install_method(vm, host, protos.node, "insertBefore", node_insert_before);
    install_method(vm, host, protos.node, "removeChild", node_remove_child);
    install_method(vm, host, protos.node, "replaceChild", node_replace_child);
    install_method(vm, host, protos.node, "hasChildNodes", node_has_child_nodes);
    install_method(vm, host, protos.node, "contains", node_contains);
    install_method(vm, host, protos.node, "getRootNode", node_get_root_node);
    install_method(vm, host, protos.node, "isSameNode", node_is_same_node);
    install_method(vm, host, protos.node, "isEqualNode", node_is_equal_node);
    install_method(vm, host, protos.node, "normalize", node_normalize);
    install_method(
        vm,
        host,
        protos.node,
        "compareDocumentPosition",
        node_compare_document_position,
    );
    install_method(vm, host, protos.node, "cloneNode", node_clone_node);
}
