// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Document, DocumentFragment, ShadowRoot and SVG alias prototype installation.

use wind::host::HostHooks;
use wind::vm::Vm;
use crate::state::{install_accessor, install_ctor, install_method};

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
    // ---- Document ----
    super::xpath::install_xpath(vm, host);
    install_ctor(vm, host, "Document", protos.document, document_ctor);
    install_ctor(vm, host, "HTMLDocument", protos.html_document, ctor_illegal);
    install_ctor(vm, host, "XMLDocument", protos.xml_document, ctor_illegal);
    install_accessor(
        vm,
        host,
        protos.document,
        "documentElement",
        Some(doc_document_element),
        None,
    );
    install_accessor(vm, host, protos.document, "head", Some(doc_head), None);
    install_accessor(vm, host, protos.document, "body", Some(doc_body), None);
    install_accessor(
        vm,
        host,
        protos.document,
        "doctype",
        Some(doc_doctype),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "title",
        Some(doc_title_get),
        Some(doc_title_set),
    );
    install_accessor(vm, host, protos.document, "URL", Some(doc_url_get), None);
    install_accessor(
        vm,
        host,
        protos.document,
        "documentURI",
        Some(doc_url_get),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "baseURI",
        Some(doc_base_uri),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "domain",
        Some(doc_domain_get),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "referrer",
        Some(doc_referrer_get),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "cookie",
        Some(doc_cookie_get),
        Some(doc_cookie_set),
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "readyState",
        Some(doc_ready_state),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "currentScript",
        Some(doc_current_script),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "defaultView",
        Some(doc_default_view),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "location",
        Some(doc_location),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "activeElement",
        Some(doc_active_element),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "scrollingElement",
        Some(doc_scrolling_element),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "styleSheets",
        Some(doc_style_sheets),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "scripts",
        Some(doc_scripts),
        None,
    );
    install_accessor(vm, host, protos.document, "images", Some(doc_images), None);
    install_accessor(vm, host, protos.document, "links", Some(doc_links), None);
    install_accessor(vm, host, protos.document, "forms", Some(doc_forms), None);
    install_accessor(vm, host, protos.document, "embeds", Some(doc_embeds), None);
    install_accessor(vm, host, protos.document, "plugins", Some(doc_embeds), None);
    install_accessor(
        vm,
        host,
        protos.document,
        "characterSet",
        Some(doc_character_set),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "charset",
        Some(doc_character_set),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "inputEncoding",
        Some(doc_character_set),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "contentType",
        Some(doc_content_type),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "compatMode",
        Some(doc_compat_mode),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "dir",
        Some(doc_dir_get),
        Some(doc_dir_set),
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "designMode",
        Some(doc_design_mode),
        None,
    );
    install_accessor(vm, host, protos.document, "hidden", Some(doc_false), None);
    install_accessor(
        vm,
        host,
        protos.document,
        "visibilityState",
        Some(doc_visible_state),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "fullscreenElement",
        Some(doc_fullscreen_element),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "fullscreenEnabled",
        Some(doc_true),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "pointerLockElement",
        Some(doc_pointer_lock_element),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "implementation",
        Some(doc_implementation),
        None,
    );
    install_accessor(vm, host, protos.document, "fonts", Some(doc_fonts), None);
    install_accessor(
        vm,
        host,
        protos.document,
        "timeline",
        Some(doc_timeline),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.document,
        "adoptedStyleSheets",
        Some(doc_adopted_style_sheets_get),
        Some(doc_adopted_style_sheets_set),
    );
    install_method(
        vm,
        host,
        protos.document,
        "createElement",
        doc_create_element,
    );
    install_method(
        vm,
        host,
        protos.document,
        "createElementNS",
        doc_create_element_ns,
    );
    install_method(
        vm,
        host,
        protos.document,
        "createTextNode",
        doc_create_text_node,
    );
    install_method(
        vm,
        host,
        protos.document,
        "createComment",
        doc_create_comment,
    );
    install_method(
        vm,
        host,
        protos.document,
        "createProcessingInstruction",
        doc_create_processing_instruction,
    );
    install_method(
        vm,
        host,
        protos.document,
        "createDocumentFragment",
        doc_create_document_fragment,
    );
    install_method(
        vm,
        host,
        protos.document,
        "getElementById",
        doc_get_element_by_id,
    );
    install_method(
        vm,
        host,
        protos.document,
        "querySelector",
        doc_query_selector,
    );
    install_method(
        vm,
        host,
        protos.document,
        "querySelectorAll",
        doc_query_selector_all,
    );
    install_method(
        vm,
        host,
        protos.document,
        "evaluate",
        super::xpath::document_evaluate,
    );
    install_method(
        vm,
        host,
        protos.document,
        "getElementsByTagName",
        doc_get_elements_by_tag_name,
    );
    install_method(
        vm,
        host,
        protos.document,
        "getElementsByTagName",
        doc_get_elements_by_tag_name_collection,
    );
    install_method(
        vm,
        host,
        protos.document,
        "getElementsByTagNameNS",
        doc_get_elements_by_tag_name_ns_collection,
    );
    install_method(
        vm,
        host,
        protos.document,
        "getElementsByClassName",
        doc_get_elements_by_class_name,
    );
    install_method(
        vm,
        host,
        protos.document,
        "getElementsByClassName",
        doc_get_elements_by_class_name_collection,
    );
    install_method(
        vm,
        host,
        protos.document,
        "getElementsByName",
        doc_get_elements_by_name,
    );
    install_method(vm, host, protos.document, "hasFocus", doc_has_focus);
    install_method(vm, host, protos.document, "createEvent", doc_create_event);
    install_method(vm, host, protos.document, "importNode", doc_import_node);
    install_method(vm, host, protos.document, "adoptNode", doc_adopt_node);
    install_method(
        vm,
        host,
        protos.document,
        "elementFromPoint",
        doc_element_from_point,
    );
    install_method(
        vm,
        host,
        protos.document,
        "elementsFromPoint",
        doc_elements_from_point,
    );
    install_method(vm, host, protos.document, "execCommand", doc_exec_command);
    install_method(
        vm,
        host,
        protos.document,
        "queryCommandSupported",
        doc_exec_command,
    );
    install_method(vm, host, protos.document, "write", doc_write);
    install_method(vm, host, protos.document, "writeln", doc_writeln);
    install_method(vm, host, protos.document, "open", doc_open);
    install_method(vm, host, protos.document, "close", doc_close);
    install_method(vm, host, protos.document, "createRange", doc_create_range);
    install_method(vm, host, protos.document, "getSelection", doc_get_selection);
    install_method(
        vm,
        host,
        protos.document,
        "createTreeWalker",
        doc_create_tree_walker,
    );
    install_method(
        vm,
        host,
        protos.document,
        "createNodeIterator",
        doc_create_node_iterator,
    );
    install_method(
        vm,
        host,
        protos.document,
        "createAttribute",
        doc_create_attribute,
    );
    install_method(
        vm,
        host,
        protos.document,
        "createCDATASection",
        doc_create_cdata_section,
    );
    install_method(
        vm,
        host,
        protos.document,
        "getAnimations",
        doc_get_animations,
    );
    install_method(
        vm,
        host,
        protos.document,
        "exitFullscreen",
        doc_exit_fullscreen,
    );
    install_event_handler_props(vm, host, protos.document);

    // ---- DocumentFragment / ShadowRoot ----
    install_ctor(
        vm,
        host,
        "DocumentFragment",
        protos.document_fragment,
        fragment_ctor,
    );
    for proto in [protos.document_fragment, protos.shadow_root] {
        install_accessor(vm, host, proto, "children", Some(fragment_children), None);
        install_accessor(
            vm,
            host,
            proto,
            "childElementCount",
            Some(fragment_child_element_count),
            None,
        );
        install_accessor(
            vm,
            host,
            proto,
            "firstElementChild",
            Some(fragment_first_element_child),
            None,
        );
        install_accessor(
            vm,
            host,
            proto,
            "lastElementChild",
            Some(fragment_last_element_child),
            None,
        );
        install_method(vm, host, proto, "querySelector", fragment_query_selector);
        install_method(
            vm,
            host,
            proto,
            "querySelectorAll",
            fragment_query_selector_all,
        );
        install_method(
            vm,
            host,
            proto,
            "getElementById",
            fragment_get_element_by_id,
        );
        install_method(
            vm,
            host,
            proto,
            "getElementsByTagName",
            fragment_get_elements_by_tag_name,
        );
        install_method(
            vm,
            host,
            proto,
            "getElementsByClassName",
            fragment_get_elements_by_class_name,
        );
        install_method(vm, host, proto, "append", fragment_append);
        install_method(vm, host, proto, "prepend", fragment_prepend);
        install_method(
            vm,
            host,
            proto,
            "replaceChildren",
            fragment_replace_children,
        );
    }
    install_ctor_shared(vm, host, "ShadowRoot", protos.shadow_root, ctor_illegal);

    // ---- SVG alias constructors ----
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
