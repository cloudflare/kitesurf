// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element and HTMLElement/SVGElement prototype installation.

use wind::host::HostHooks;
use wind::vm::Vm;
use crate::wind_interface;

use super::aria::install_aria_reflections;
use super::collections::{element_attributes_collection, element_dataset_proxy};
use super::dom_rect::install_geometry_proto;
use super::element::*;
use super::element_attrs::*;
use super::element_ops::*;
use super::helpers::*;
use super::html_element::*;
use super::install::DomProtos;
use super::select::*;

wind_interface! {
    fn install_element_early(vm, host, proto) {
        ctor "Element" => ctor_illegal;
        readonly "tagName" => element_tag_name;
        readonly "localName" => element_local_name;
        readonly "namespaceURI" => element_namespace_uri;
        readonly "prefix" => element_prefix;
        readonly "attributes" => element_attributes_collection;
        prop "innerHTML" => (element_inner_html, element_inner_html_set);
        readonly "outerHTML" => element_outer_html;
        readonly "classList" => element_class_list;
        readonly "children" => element_children;
        readonly "childElementCount" => element_child_element_count;
        readonly "firstElementChild" => element_first_element_child;
        readonly "lastElementChild" => element_last_element_child;
        readonly "nextElementSibling" => element_next_element_sibling;
        readonly "previousElementSibling" => element_prev_element_sibling;
        prop "id" => (element_id_get, element_id_set);
        prop "className" => (element_class_name_get, element_class_name_set);
        reflect {
            string "slot" => "slot";
        }
        readonly "assignedSlot" => element_assigned_slot;
    }
}

wind_interface! {
    fn install_assigned_slot(vm, host, proto) {
        readonly "assignedSlot" => element_assigned_slot;
    }
}

wind_interface! {
    fn install_element_late(vm, host, proto) {
        readonly "clientWidth" => element_client_width;
        readonly "clientHeight" => element_client_height;
        readonly "clientTop" => element_client_top;
        readonly "clientLeft" => element_client_left;
        readonly "scrollWidth" => element_scroll_width;
        readonly "scrollHeight" => element_scroll_height;
        prop "scrollTop" => (element_scroll_top_get, element_scroll_top_set);
        prop "scrollLeft" => (element_scroll_left_get, element_scroll_left_set);
        method "getAttribute" => element_get_attribute;
        method "setAttribute" => element_set_attribute;
        method "removeAttribute" => element_remove_attribute;
        method "hasAttribute" => element_has_attribute;
        method "toggleAttribute" => element_toggle_attribute;
        method "getAttributeNames" => element_get_attribute_names;
        method "hasAttributes" => element_has_attributes;
        method "getAttributeNode" => element_get_attribute_node;
        method "getAttributeNodeNS" => element_get_attribute_node_ns;
        method "setAttributeNS" => element_set_attribute_ns;
        method "getAttributeNS" => element_get_attribute_ns;
        method "removeAttributeNS" => element_remove_attribute_ns;
        method "hasAttributeNS" => element_has_attribute_ns;
        method "matches" => element_matches;
        method "closest" => element_closest;
        method "querySelector" => element_query_selector;
        method "querySelectorAll" => element_query_selector_all;
        method "getElementsByTagName" => element_get_elements_by_tag_name;
        method "getElementsByTagNameNS" => element_get_elements_by_tag_name_ns;
        method "getElementsByClassName" => element_get_elements_by_class_name;
        method "append" => element_append;
        method "prepend" => element_prepend;
        method "before" => element_before;
        method "after" => element_after;
        method "replaceWith" => element_replace_with;
        method "replaceChildren" => element_replace_children;
        method "remove" => element_remove;
        method "insertAdjacentHTML" => element_insert_adjacent_html;
        method "insertAdjacentElement" => element_insert_adjacent_element;
        method "insertAdjacentText" => element_insert_adjacent_text;
        method "getBoundingClientRect" => element_get_bounding_client_rect;
        method "getClientRects" => element_get_client_rects;
        method "scroll" => element_scroll;
        method "scrollTo" => element_scroll_to;
        method "scrollBy" => element_scroll_by;
        method "scrollIntoView" => element_scroll_into_view;
        method "setPointerCapture" => element_set_pointer_capture;
        method "releasePointerCapture" => element_release_pointer_capture;
        method "hasPointerCapture" => element_has_pointer_capture;
        method "requestFullscreen" => element_request_fullscreen;
        method "requestPointerLock" => element_request_pointer_lock;
        method "checkVisibility" => element_check_visibility;
        method "animate" => element_animate;
        method "getAnimations" => element_get_animations;
        method "attachShadow" => element_attach_shadow;
    }
}

wind_interface! {
    fn install_box_quads(vm, host, proto) {
        method "getBoxQuads" => element_get_box_quads;
        method "convertQuadFromNode" => element_convert_quad_from_node;
        method "convertRectFromNode" => element_convert_rect_from_node;
        method "convertPointFromNode" => element_convert_point_from_node;
    }
}

wind_interface! {
    fn install_html_element(vm, host, proto) {
        ctor "HTMLElement" => crate::web_apis::html_element_ctor;
        prop "style" => (html_style_get, html_style_set);
        readonly "dataset" => element_dataset_proxy;
        readonly "relList" => html_rel_list_get;
        prop "title" => (html_title_get, html_title_set);
        prop "lang" => (html_lang_get, html_lang_set);
        prop "dir" => (html_dir_get, html_dir_set);
        prop "hidden" => (html_hidden_get, html_hidden_set);
        prop "tabIndex" => (html_tab_index_get, html_tab_index_set);
        prop "contentEditable" => (html_content_editable_get, html_content_editable_set);
        readonly "isContentEditable" => html_is_content_editable;
        prop "innerText" => (html_inner_text_get, html_inner_text_set);
        prop "autofocus" => (html_autofocus_get, html_autofocus_set);
        prop "inert" => (html_inert_get, html_inert_set);
        prop "nonce" => (html_nonce_get, html_nonce_set);
        prop "accessKey" => (html_access_key_get, html_access_key_set);
        readonly "accessKeyLabel" => html_access_key_label_get;
        readonly "offsetWidth" => html_offset_width;
        readonly "offsetHeight" => html_offset_height;
        readonly "offsetTop" => html_offset_top;
        readonly "offsetLeft" => html_offset_left;
        readonly "offsetParent" => html_offset_parent;
        method "focus" => html_focus;
        method "blur" => html_blur;
        method "click" => html_click;
    }
}

wind_interface! {
    fn install_mathml_element(vm, host, proto) {
        ctor "MathMLElement" => ctor_illegal;
        readonly "relList" => html_rel_list_get;
    }
}

wind_interface! {
    fn install_svg_element(vm, host, proto) {
        ctor "SVGElement" => ctor_illegal;
        prop "style" => (html_style_get, html_style_set);
        readonly "dataset" => element_dataset_proxy;
        readonly "relList" => html_rel_list_get;
        prop "title" => (html_title_get, html_title_set);
        prop "lang" => (html_lang_get, html_lang_set);
        prop "dir" => (html_dir_get, html_dir_set);
        method "focus" => html_focus;
        method "blur" => html_blur;
        method "createSVGRect" => svg_create_svg_rect;
    }
}

pub(super) fn install_element_proto(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, protos: &DomProtos) {
    install_geometry_proto(vm, host, protos);
    install_element_early(vm, host, protos.element);
    install_assigned_slot(vm, host, protos.text);
    install_aria_reflections(vm, host, protos.element);
    install_element_late(vm, host, protos.element);
    for proto in [protos.element, protos.text, protos.document] {
        install_box_quads(vm, host, proto);
    }
    install_html_element(vm, host, protos.html_element);
    install_event_handler_props(vm, host, protos.html_element);
    install_mathml_element(vm, host, protos.mathml_element);
    install_svg_element(vm, host, protos.svg_element);
    install_event_handler_props(vm, host, protos.svg_element);
}
