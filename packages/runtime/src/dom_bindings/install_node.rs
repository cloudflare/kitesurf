// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Node prototype installation.

use wind::host::HostHooks;
use wind::vm::Vm;
use crate::binding_macros::install_const_i32;
use crate::state::{install_ctor, with_state};
use crate::traits::WaveNode;
use crate::wind_interface;

use super::helpers::{ctor_illegal, str_value, wrap_opt};
use super::install::DomProtos;
use super::node::{
    node_append_child, node_child_nodes, node_clone_node, node_compare_document_position,
    node_contains, node_first_child, node_get_root_node, node_has_child_nodes, node_insert_before,
    node_is_connected, node_is_default_namespace, node_is_equal_node, node_is_same_node,
    node_last_child, node_lookup_namespace_uri, node_lookup_prefix, node_name, node_next_sibling,
    node_node_value, node_node_value_set, node_normalize, node_owner_document, node_parent_node,
    node_previous_sibling, node_remove_child, node_replace_child, node_text_content,
    node_text_content_set, node_type,
};

const NODE_CONSTANTS: &[(&str, i32)] = &[
    ("ELEMENT_NODE", 1),
    ("ATTRIBUTE_NODE", 2),
    ("TEXT_NODE", 3),
    ("CDATA_SECTION_NODE", 4),
    ("ENTITY_REFERENCE_NODE", 5),
    ("ENTITY_NODE", 6),
    ("PROCESSING_INSTRUCTION_NODE", 7),
    ("COMMENT_NODE", 8),
    ("DOCUMENT_NODE", 9),
    ("DOCUMENT_TYPE_NODE", 10),
    ("DOCUMENT_FRAGMENT_NODE", 11),
    ("NOTATION_NODE", 12),
    ("DOCUMENT_POSITION_DISCONNECTED", 1),
    ("DOCUMENT_POSITION_PRECEDING", 2),
    ("DOCUMENT_POSITION_FOLLOWING", 4),
    ("DOCUMENT_POSITION_CONTAINS", 8),
    ("DOCUMENT_POSITION_CONTAINED_BY", 16),
    ("DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC", 32),
];

pub(super) fn install_node_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, protos: &DomProtos) {
    let node_ctor = install_ctor(vm, host, "Node", protos.node, ctor_illegal);
    for &(name, value) in NODE_CONSTANTS {
        install_const_i32(vm, host, node_ctor, name, value);
    }
    install_node_members(vm, host, protos.node);
}

wind_interface! {
    fn install_node_members(vm, host, proto) {
        const "ELEMENT_NODE" = 1;
        const "ATTRIBUTE_NODE" = 2;
        const "TEXT_NODE" = 3;
        const "CDATA_SECTION_NODE" = 4;
        const "ENTITY_REFERENCE_NODE" = 5;
        const "ENTITY_NODE" = 6;
        const "PROCESSING_INSTRUCTION_NODE" = 7;
        const "COMMENT_NODE" = 8;
        const "DOCUMENT_NODE" = 9;
        const "DOCUMENT_TYPE_NODE" = 10;
        const "DOCUMENT_FRAGMENT_NODE" = 11;
        const "NOTATION_NODE" = 12;
        const "DOCUMENT_POSITION_DISCONNECTED" = 1;
        const "DOCUMENT_POSITION_PRECEDING" = 2;
        const "DOCUMENT_POSITION_FOLLOWING" = 4;
        const "DOCUMENT_POSITION_CONTAINS" = 8;
        const "DOCUMENT_POSITION_CONTAINED_BY" = 16;
        const "DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC" = 32;
        readonly "nodeType" => node_type;
        readonly "nodeName" => node_name;
        readonly "ownerDocument" => node_owner_document;
        readonly "parentNode" => node_parent_node;
        get "parentElement" (|vm, _host, node| {
            let parent = with_state(|s| s.page.parent_element(node));
            wrap_opt(vm, parent)
        });
        readonly "firstChild" => node_first_child;
        readonly "lastChild" => node_last_child;
        readonly "nextSibling" => node_next_sibling;
        readonly "previousSibling" => node_previous_sibling;
        readonly "childNodes" => node_child_nodes;
        readonly "isConnected" => node_is_connected;
        get "baseURI" (|vm, _host, _node| {
            let url = with_state(|s| s.url.to_string());
            str_value(vm, &url)
        });
        prop "textContent" => (node_text_content, node_text_content_set);
        prop "nodeValue" => (node_node_value, node_node_value_set);
        method "appendChild" => node_append_child;
        method "insertBefore" => node_insert_before;
        method "removeChild" => node_remove_child;
        method "replaceChild" => node_replace_child;
        method "hasChildNodes" => node_has_child_nodes;
        method "contains" => node_contains;
        method "getRootNode" => node_get_root_node;
        method "isSameNode" => node_is_same_node;
        method "isEqualNode" => node_is_equal_node;
        method "normalize" => node_normalize;
        method "compareDocumentPosition" => node_compare_document_position;
        method "cloneNode" => node_clone_node;
        method "lookupNamespaceURI" => node_lookup_namespace_uri;
        method "lookupPrefix" => node_lookup_prefix;
        method "isDefaultNamespace" => node_is_default_namespace;
    }
}
