// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTML element subclass prototype and constructor installation.

use wind::host::HostHooks;
use wind::vm::{NativeFnPtr, Vm};
use crate::state::{install_accessor, install_ctor, install_method, make_proto, with_state_mut};

use super::install::DomProtos;
use super::canvas_media::*;
use super::document::*;
use super::helpers::*;
use super::html_elements::*;
use super::iframe::*;

pub(super) fn install_html_elements_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    install_ctor(vm, host, "HTMLLinkElement", protos.html_link, ctor_illegal);
    install_accessor(
        vm,
        host,
        protos.html_link,
        "href",
        Some(link_href_get),
        Some(link_href_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_link,
        "rel",
        Some(link_rel_get),
        Some(link_rel_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_link,
        "as",
        Some(link_as_get),
        Some(link_as_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_link,
        "media",
        Some(link_media_get),
        Some(link_media_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_link,
        "type",
        Some(link_type_get),
        Some(link_type_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_link,
        "crossOrigin",
        Some(link_cross_origin_get),
        Some(link_cross_origin_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_link,
        "integrity",
        Some(link_integrity_get),
        Some(link_integrity_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_link,
        "disabled",
        Some(link_disabled_get),
        Some(link_disabled_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_link,
        "sizes",
        Some(link_sizes_get),
        Some(link_sizes_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_link,
        "sheet",
        Some(link_sheet_get),
        None,
    );

    install_ctor(
        vm,
        host,
        "HTMLOutputElement",
        protos.html_output,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_output,
        "htmlFor",
        Some(output_html_for_get),
        Some(output_html_for_set),
    );

    let html_script_ctor = install_ctor(
        vm,
        host,
        "HTMLScriptElement",
        protos.html_script,
        ctor_illegal,
    );
    install_method(vm, host, html_script_ctor, "supports", script_supports);
    install_accessor(
        vm,
        host,
        protos.html_script,
        "src",
        Some(script_src_get),
        Some(script_src_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_script,
        "type",
        Some(script_type_get),
        Some(script_type_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_script,
        "async",
        Some(script_async_get),
        Some(script_async_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_script,
        "defer",
        Some(script_defer_get),
        Some(script_defer_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_script,
        "noModule",
        Some(script_no_module_get),
        Some(script_no_module_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_script,
        "crossOrigin",
        Some(script_cross_origin_get),
        Some(script_cross_origin_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_script,
        "integrity",
        Some(script_integrity_get),
        Some(script_integrity_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_script,
        "charset",
        Some(script_charset_get),
        Some(script_charset_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_script,
        "text",
        Some(script_text_get),
        Some(script_text_set),
    );

    install_ctor(
        vm,
        host,
        "HTMLStyleElement",
        protos.html_style,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_style,
        "media",
        Some(style_media_get),
        Some(style_media_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_style,
        "type",
        Some(style_type_get),
        Some(style_type_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_style,
        "disabled",
        Some(style_disabled_get),
        Some(style_disabled_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_style,
        "sheet",
        Some(style_sheet_get),
        None,
    );

    install_ctor(vm, host, "HTMLImageElement", protos.html_image, image_ctor);
    install_accessor(
        vm,
        host,
        protos.html_image,
        "name",
        Some(image_name_get),
        Some(image_name_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "src",
        Some(image_src_get),
        Some(image_src_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "alt",
        Some(image_alt_get),
        Some(image_alt_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "srcset",
        Some(image_srcset_get),
        Some(image_srcset_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "sizes",
        Some(image_sizes_get),
        Some(image_sizes_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "loading",
        Some(image_loading_get),
        Some(image_loading_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "decoding",
        Some(image_decoding_get),
        Some(image_decoding_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "width",
        Some(image_width_get),
        Some(image_width_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "height",
        Some(image_height_get),
        Some(image_height_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "complete",
        Some(image_complete_get),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "naturalWidth",
        Some(image_natural_width_get),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "naturalHeight",
        Some(image_natural_height_get),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.html_image,
        "currentSrc",
        Some(image_current_src_get),
        None,
    );
    install_method(vm, host, protos.html_image, "decode", image_decode);
    install_ctor_shared(vm, host, "Image", protos.html_image, image_ctor);

    install_ctor(
        vm,
        host,
        "HTMLObjectElement",
        protos.html_object,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_object,
        "name",
        Some(object_name_get),
        Some(object_name_set),
    );
    install_ctor(
        vm,
        host,
        "HTMLEmbedElement",
        protos.html_embed,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_embed,
        "name",
        Some(embed_name_get),
        Some(embed_name_set),
    );

    install_ctor(
        vm,
        host,
        "HTMLIFrameElement",
        protos.html_iframe,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_iframe,
        "src",
        Some(iframe_src_get),
        Some(iframe_src_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_iframe,
        "name",
        Some(iframe_name_get),
        Some(iframe_name_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_iframe,
        "allow",
        Some(iframe_allow_get),
        Some(iframe_allow_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_iframe,
        "width",
        Some(iframe_width_get),
        Some(iframe_width_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_iframe,
        "height",
        Some(iframe_height_get),
        Some(iframe_height_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_iframe,
        "sandbox",
        Some(iframe_sandbox_get),
        Some(iframe_sandbox_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_iframe,
        "contentWindow",
        Some(iframe_content_window),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.html_iframe,
        "contentDocument",
        Some(iframe_content_document),
        None,
    );

    // Lightweight per-iframe window and location objects (for contentWindow).
    let iframe_window_proto = make_proto(vm, None);
    let iframe_location_proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_iframe_window_proto", iframe_window_proto);
    declare_hidden_proto(vm, "__ks_iframe_location_proto", iframe_location_proto);
    install_accessor(
        vm,
        host,
        iframe_location_proto,
        "href",
        Some(iframe_location_href_get),
        Some(iframe_location_href_set),
    );
    install_method(
        vm,
        host,
        iframe_location_proto,
        "assign",
        iframe_location_assign,
    );
    install_method(
        vm,
        host,
        iframe_location_proto,
        "replace",
        iframe_location_assign,
    );
    install_method(
        vm,
        host,
        iframe_location_proto,
        "reload",
        iframe_location_reload,
    );
    install_method(
        vm,
        host,
        iframe_location_proto,
        "toString",
        iframe_location_to_string,
    );
    install_accessor(
        vm,
        host,
        iframe_window_proto,
        "document",
        Some(iframe_window_document_get),
        None,
    );
    install_accessor(
        vm,
        host,
        iframe_window_proto,
        "DOMException",
        Some(iframe_window_dom_exception_get),
        None,
    );
    install_accessor(
        vm,
        host,
        iframe_window_proto,
        "location",
        Some(iframe_window_location_get),
        Some(iframe_window_location_set),
    );
    for (name, get) in [
        ("Object", iframe_win_object as NativeFnPtr),
        ("TypeError", iframe_win_type_error),
        ("Proxy", iframe_win_proxy),
        ("EventTarget", iframe_win_event_target),
        ("Event", iframe_win_event),
        ("Node", iframe_win_node),
        ("Element", iframe_win_element),
        ("Document", iframe_win_document_ctor),
        ("NodeFilter", iframe_win_node_filter),
        ("window", iframe_win_window),
        ("self", iframe_win_window),
        ("globalThis", iframe_win_window),
        ("addEventListener", iframe_win_add_event_listener),
        ("removeEventListener", iframe_win_remove_event_listener),
        ("dispatchEvent", iframe_win_dispatch_event),
        ("postMessage", iframe_win_post_message),
        ("reportError", iframe_win_report_error),
        ("setTimeout", iframe_win_set_timeout),
        ("clearTimeout", iframe_win_clear_timeout),
    ] {
        install_accessor(vm, host, iframe_window_proto, name, Some(get), None);
    }

    install_ctor(
        vm,
        host,
        "HTMLTemplateElement",
        protos.html_template,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_template,
        "content",
        Some(template_content_get),
        None,
    );

    install_ctor(
        vm,
        host,
        "HTMLLabelElement",
        protos.html_label,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_label,
        "htmlFor",
        Some(label_html_for_get),
        Some(label_html_for_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_label,
        "control",
        Some(label_control_get),
        None,
    );

    install_ctor(vm, host, "HTMLMetaElement", protos.html_meta, ctor_illegal);
    install_accessor(
        vm,
        host,
        protos.html_meta,
        "name",
        Some(meta_name_get),
        Some(meta_name_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_meta,
        "content",
        Some(meta_content_get),
        Some(meta_content_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_meta,
        "httpEquiv",
        Some(meta_http_equiv_get),
        Some(meta_http_equiv_set),
    );

    install_ctor(
        vm,
        host,
        "HTMLCanvasElement",
        protos.html_canvas,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_canvas,
        "width",
        Some(canvas_width_get),
        Some(canvas_width_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_canvas,
        "height",
        Some(canvas_height_get),
        Some(canvas_height_set),
    );
    install_method(
        vm,
        host,
        protos.html_canvas,
        "getContext",
        canvas_get_context,
    );

    install_ctor(
        vm,
        host,
        "HTMLMediaElement",
        protos.html_media,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_media,
        "src",
        Some(media_src_get),
        Some(media_src_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_media,
        "paused",
        Some(media_paused_get),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.html_media,
        "muted",
        Some(media_muted_get),
        Some(media_muted_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_media,
        "currentTime",
        Some(media_current_time_get),
        Some(media_current_time_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_media,
        "duration",
        Some(media_duration_get),
        None,
    );
    install_accessor(
        vm,
        host,
        protos.html_media,
        "volume",
        Some(media_volume_get),
        Some(media_volume_set),
    );
    install_accessor(
        vm,
        host,
        protos.html_media,
        "readyState",
        Some(media_ready_state_get),
        None,
    );
    install_method(vm, host, protos.html_media, "play", media_play);
    install_method(vm, host, protos.html_media, "pause", media_pause);
    install_method(vm, host, protos.html_media, "load", media_load);
    install_method(
        vm,
        host,
        protos.html_media,
        "canPlayType",
        media_can_play_type,
    );
    install_ctor(
        vm,
        host,
        "HTMLVideoElement",
        protos.video_proto,
        ctor_illegal,
    );
    install_ctor(vm, host, "HTMLAudioElement", protos.audio_proto, audio_ctor);
    install_ctor_shared(vm, host, "Audio", protos.audio_proto, audio_ctor);

    install_ctor(
        vm,
        host,
        "HTMLDialogElement",
        protos.html_dialog,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_dialog,
        "open",
        Some(dialog_open_get),
        Some(dialog_open_set),
    );
    install_method(vm, host, protos.html_dialog, "show", dialog_show);
    install_method(vm, host, protos.html_dialog, "showModal", dialog_show_modal);
    install_method(vm, host, protos.html_dialog, "close", dialog_close);

    install_ctor(
        vm,
        host,
        "HTMLDetailsElement",
        protos.html_details,
        ctor_illegal,
    );
    install_accessor(
        vm,
        host,
        protos.html_details,
        "open",
        Some(details_open_get),
        Some(details_open_set),
    );

    install_ctor(vm, host, "HTMLDivElement", protos.html_div, ctor_illegal);
    install_ctor(vm, host, "HTMLSpanElement", protos.html_span, ctor_illegal);
    install_ctor(
        vm,
        host,
        "HTMLUnknownElement",
        protos.html_unknown,
        ctor_illegal,
    );

    let html_slot = child_proto(vm, protos.html_element);
    install_ctor(vm, host, "HTMLSlotElement", html_slot, slot_ctor);
    with_state_mut(|s| {
        s.protos.tag_protos.insert("slot".to_owned(), html_slot);
    });
    install_accessor(
        vm,
        host,
        html_slot,
        "name",
        Some(slot_name_get),
        Some(slot_name_set),
    );
    install_method(vm, host, html_slot, "assignedNodes", slot_assigned_nodes);
    install_method(
        vm,
        host,
        html_slot,
        "assignedElements",
        slot_assigned_elements,
    );

    // Alias constructors.
    install_ctor(
        vm,
        host,
        "HTMLParagraphElement",
        protos.p_proto,
        ctor_illegal,
    );
    install_ctor(
        vm,
        host,
        "HTMLHeadingElement",
        protos.heading_proto,
        ctor_illegal,
    );
    install_ctor(vm, host, "HTMLUListElement", protos.ul_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLOListElement", protos.ol_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLLIElement", protos.li_proto, ctor_illegal);
    install_ctor(
        vm,
        host,
        "HTMLTableElement",
        protos.table_proto,
        ctor_illegal,
    );
    install_ctor(
        vm,
        host,
        "HTMLTableSectionElement",
        protos.table_section_proto,
        ctor_illegal,
    );
    install_ctor(
        vm,
        host,
        "HTMLTableRowElement",
        protos.table_row_proto,
        ctor_illegal,
    );
    install_ctor(
        vm,
        host,
        "HTMLTableCellElement",
        protos.table_cell_proto,
        ctor_illegal,
    );
    install_ctor(vm, host, "HTMLBodyElement", protos.body_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLHeadElement", protos.head_proto, ctor_illegal);
    install_ctor(vm, host, "HTMLHtmlElement", protos.html_proto, ctor_illegal);
    install_ctor(
        vm,
        host,
        "HTMLTitleElement",
        protos.title_proto,
        ctor_illegal,
    );
}
