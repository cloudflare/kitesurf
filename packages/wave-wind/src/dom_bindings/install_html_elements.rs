// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTML element subclass prototype and constructor installation.

use wind::host::HostHooks;
use wind::value::ObjectId;
use wind::vm::Vm;
use crate::state::{install_ctor, make_proto, with_state_mut};
use crate::wind_interface;

use super::canvas_media::*;
use super::form_elements::{form_accept_charset_get, form_accept_charset_set};
use super::helpers::*;
use super::html_element::{html_hide_popover, html_show_popover, html_toggle_popover};
use super::html_elements::*;
use super::iframe::*;
use super::install::DomProtos;

wind_interface! {
    fn install_html_element_popover(vm, host, proto) {
        method "showPopover" => html_show_popover;
        method "hidePopover" => html_hide_popover;
        method "togglePopover" => html_toggle_popover;
    }
}

wind_interface! {
    fn install_form_accept_charset(vm, host, proto) {
        prop "acceptCharset" => (form_accept_charset_get, form_accept_charset_set);
    }
}

fn install_element_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: ObjectId,
    tags: &[&str],
    ctor_name: &str,
) {
    let proto = child_proto(vm, parent);
    for &tag in tags {
        with_state_mut(|s| {
            s.protos.tag_protos.insert(tag.to_owned(), proto);
        });
    }
    install_to_string_tag(vm, host, proto, ctor_name);
    install_ctor(vm, host, ctor_name, proto, ctor_illegal);
}

pub(super) fn install_html_elements_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    install_html_element_popover(vm, host, protos.html_element);
    install_link_proto(vm, host, protos.html_link);
    install_output_proto(vm, host, protos.html_output);
    let html_script_ctor = install_ctor(
        vm,
        host,
        "HTMLScriptElement",
        protos.html_script,
        ctor_illegal,
    );
    install_script_ctor(vm, host, html_script_ctor);
    install_script_proto(vm, host, protos.html_script);
    install_style_proto(vm, host, protos.html_style);
    install_image_proto(vm, host, protos.html_image);
    install_ctor_shared(vm, host, "Image", protos.html_image, image_ctor);
    install_object_proto(vm, host, protos.html_object);
    install_embed_proto(vm, host, protos.html_embed);
    install_iframe_proto(vm, host, protos.html_iframe);
    install_form_accept_charset(vm, host, protos.html_form);

    // Lightweight per-iframe window and location objects (for contentWindow).
    let iframe_window_proto = make_proto(vm, None);
    let iframe_location_proto = make_proto(vm, None);
    declare_hidden_proto(vm, "__ks_iframe_window_proto", iframe_window_proto);
    declare_hidden_proto(vm, "__ks_iframe_location_proto", iframe_location_proto);
    install_iframe_location_proto(vm, host, iframe_location_proto);
    install_iframe_window_proto(vm, host, iframe_window_proto);

    install_template_proto(vm, host, protos.html_template);
    install_label_proto(vm, host, protos.html_label);
    install_meta_proto(vm, host, protos.html_meta);
    install_canvas_proto(vm, host, protos.html_canvas);
    install_media_proto(vm, host, protos.html_media);
    install_video_proto(vm, host, protos.video_proto);
    install_audio_proto(vm, host, protos.audio_proto);
    install_ctor_shared(vm, host, "Audio", protos.audio_proto, audio_ctor);
    install_dialog_proto(vm, host, protos.html_dialog);
    install_details_proto(vm, host, protos.html_details);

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
    with_state_mut(|s| {
        s.protos.tag_protos.insert("slot".to_owned(), html_slot);
    });
    install_slot_proto(vm, host, html_slot);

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

    let html_element = protos.html_element;
    install_element_proto(vm, host, html_element, &["br"], "HTMLBRElement");
    install_element_proto(
        vm,
        host,
        html_element,
        &["caption"],
        "HTMLTableCaptionElement",
    );
    install_element_proto(
        vm,
        host,
        html_element,
        &["col", "colgroup"],
        "HTMLTableColElement",
    );
    install_element_proto(vm, host, html_element, &["data"], "HTMLDataElement");
    install_element_proto(vm, host, html_element, &["datalist"], "HTMLDataListElement");
    install_element_proto(vm, host, html_element, &["del", "ins"], "HTMLModElement");
    install_element_proto(vm, host, html_element, &["dir"], "HTMLDirectoryElement");
    install_element_proto(vm, host, html_element, &["dl"], "HTMLDListElement");
    install_element_proto(vm, host, html_element, &["fieldset"], "HTMLFieldSetElement");
    install_element_proto(vm, host, html_element, &["font"], "HTMLFontElement");
    install_element_proto(vm, host, html_element, &["frame"], "HTMLFrameElement");
    install_element_proto(vm, host, html_element, &["hr"], "HTMLHRElement");
    install_element_proto(vm, host, html_element, &["legend"], "HTMLLegendElement");
    install_element_proto(vm, host, html_element, &["map"], "HTMLMapElement");
    install_element_proto(vm, host, html_element, &["meter"], "HTMLMeterElement");
    install_element_proto(vm, host, html_element, &["optgroup"], "HTMLOptGroupElement");
    install_element_proto(vm, host, html_element, &["param"], "HTMLParamElement");
    install_element_proto(vm, host, html_element, &["pre"], "HTMLPreElement");
    install_element_proto(vm, host, html_element, &["progress"], "HTMLProgressElement");
    install_element_proto(vm, host, html_element, &["q"], "HTMLQuoteElement");
    install_element_proto(vm, host, html_element, &["source"], "HTMLSourceElement");
    install_element_proto(vm, host, html_element, &["time"], "HTMLTimeElement");
    install_element_proto(vm, host, html_element, &["track"], "HTMLTrackElement");
}
