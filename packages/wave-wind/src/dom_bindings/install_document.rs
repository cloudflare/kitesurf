// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document, DocumentFragment, ShadowRoot and SVG alias prototype installation.

use wind::host::HostHooks;
use wind::vm::Vm;
use crate::state::{install_ctor, with_state};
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
use super::helpers::*;
use super::html_element::*;

pub(super) fn install_document_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    super::xpath::install_xpath(vm, host);
    install_document_members(vm, host, protos.document);
    install_ctor(vm, host, "HTMLDocument", protos.html_document, ctor_illegal);
    install_ctor(vm, host, "XMLDocument", protos.xml_document, ctor_illegal);
    install_event_handler_props(vm, host, protos.document);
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
        method "queryCommandSupported" => doc_exec_command;
        method "write" => doc_write;
        method "writeln" => doc_writeln;
        method "open" => doc_open;
        method "close" => doc_close;
        method "createRange" => doc_create_range;
        method "getSelection" => doc_get_selection;
        method "createTreeWalker" => doc_create_tree_walker;
        method "createNodeIterator" => doc_create_node_iterator;
        method "createAttribute" => doc_create_attribute;
        method "createCDATASection" => doc_create_cdata_section;
        method "getAnimations" => doc_get_animations;
        method "exitFullscreen" => doc_exit_fullscreen;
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
