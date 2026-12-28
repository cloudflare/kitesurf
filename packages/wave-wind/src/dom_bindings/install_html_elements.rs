// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTML element subclass prototype and constructor installation.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;
use crate::state::{install_ctor, make_proto, with_state_mut};
use crate::wind_interface;

use super::canvas_media::*;
use super::form_elements::{
    FETCH_PRIORITY_KEYWORDS, LOADING_KEYWORDS, REFERRER_POLICY_KEYWORDS, TABLE_SCOPE_KEYWORDS,
    TRACK_KIND_KEYWORDS, clamped_long_attr_pair, enum_attr_pair, form_accept_charset_get,
    form_accept_charset_set, null_empty_attr_pair, unsigned_long_attr_pair, url_attr_pair,
};
use super::helpers::*;
use super::html_element::{html_hide_popover, html_show_popover, html_toggle_popover};
use super::html_elements::*;
use super::iframe::*;
use super::install::DomProtos;

enum_attr_pair!(
    iframe_referrer_policy_get,
    iframe_referrer_policy_set,
    "referrerpolicy",
    REFERRER_POLICY_KEYWORDS,
    "",
    ""
);
enum_attr_pair!(
    iframe_loading_get,
    iframe_loading_set,
    "loading",
    LOADING_KEYWORDS,
    "eager",
    "eager"
);
enum_attr_pair!(
    iframe_fetch_priority_get,
    iframe_fetch_priority_set,
    "fetchpriority",
    FETCH_PRIORITY_KEYWORDS,
    "auto",
    "auto"
);
null_empty_attr_pair!(
    iframe_margin_height_get,
    iframe_margin_height_set,
    "marginheight"
);
null_empty_attr_pair!(
    iframe_margin_width_get,
    iframe_margin_width_set,
    "marginwidth"
);
url_attr_pair!(iframe_long_desc_get, iframe_long_desc_set, "longdesc");

wind_interface! {
    fn install_iframe_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
            string "frameBorder" => "frameborder";
            string "scrolling" => "scrolling";
            string "srcdoc" => "srcdoc";
            bool "allowFullscreen" => "allowfullscreen";
        }
        prop "referrerPolicy" => (
            iframe_referrer_policy_get,
            iframe_referrer_policy_set
        );
        prop "loading" => (iframe_loading_get, iframe_loading_set);
        prop "fetchPriority" => (
            iframe_fetch_priority_get,
            iframe_fetch_priority_set
        );
        prop "longDesc" => (iframe_long_desc_get, iframe_long_desc_set);
        prop "marginHeight" => (
            iframe_margin_height_get,
            iframe_margin_height_set
        );
        prop "marginWidth" => (iframe_margin_width_get, iframe_margin_width_set);
    }
}

unsigned_long_attr_pair!(object_hspace_get, object_hspace_set, "hspace", 0);
unsigned_long_attr_pair!(object_vspace_get, object_vspace_set, "vspace", 0);
url_attr_pair!(object_code_base_get, object_code_base_set, "codebase");
url_attr_pair!(object_data_get, object_data_set, "data");
null_empty_attr_pair!(object_border_get, object_border_set, "border");

wind_interface! {
    fn install_object_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
            string "archive" => "archive";
            string "code" => "code";
            string "codeType" => "codetype";
            bool "declare" => "declare";
            string "standby" => "standby";
            string "useMap" => "usemap";
            string "type" => "type";
            string "width" => "width";
            string "height" => "height";
        }
        prop "hspace" => (object_hspace_get, object_hspace_set);
        prop "vspace" => (object_vspace_get, object_vspace_set);
        prop "codeBase" => (object_code_base_get, object_code_base_set);
        prop "data" => (object_data_get, object_data_set);
        prop "border" => (object_border_get, object_border_set);
    }
}

clamped_long_attr_pair!(
    table_cell_col_span_get,
    table_cell_col_span_set,
    "colspan",
    1,
    1000,
    1
);
clamped_long_attr_pair!(
    table_cell_row_span_get,
    table_cell_row_span_set,
    "rowspan",
    0,
    65534,
    1
);
enum_attr_pair!(
    table_cell_scope_get,
    table_cell_scope_set,
    "scope",
    TABLE_SCOPE_KEYWORDS,
    "",
    ""
);
null_empty_attr_pair!(table_cell_bg_color_get, table_cell_bg_color_set, "bgcolor");

wind_interface! {
    fn install_table_cell_attrs(vm, host, proto) {
        prop "colSpan" => (table_cell_col_span_get, table_cell_col_span_set);
        prop "rowSpan" => (table_cell_row_span_get, table_cell_row_span_set);
        reflect {
            string "headers" => "headers";
            string "abbr" => "abbr";
            string "align" => "align";
            string "axis" => "axis";
            string "ch" => "char";
            string "chOff" => "charoff";
            string "height" => "height";
            bool "noWrap" => "nowrap";
            string "vAlign" => "valign";
            string "width" => "width";
        }
        prop "scope" => (table_cell_scope_get, table_cell_scope_set);
        prop "bgColor" => (table_cell_bg_color_get, table_cell_bg_color_set);
    }
}

clamped_long_attr_pair!(table_col_span_get, table_col_span_set, "span", 1, 1000, 1);

wind_interface! {
    fn install_table_col_attrs(vm, host, proto) {
        prop "span" => (table_col_span_get, table_col_span_set);
        reflect {
            string "align" => "align";
            string "ch" => "char";
            string "chOff" => "charoff";
            string "vAlign" => "valign";
            string "width" => "width";
        }
    }
}

enum_attr_pair!(
    track_kind_get,
    track_kind_set,
    "kind",
    TRACK_KIND_KEYWORDS,
    "subtitles",
    "metadata"
);
url_attr_pair!(track_src_get, track_src_set, "src");

wind_interface! {
    fn install_track_attrs(vm, host, proto) {
        reflect {
            string "srclang" => "srclang";
            string "label" => "label";
            bool "default" => "default";
        }
        prop "kind" => (track_kind_get, track_kind_set);
        prop "src" => (track_src_get, track_src_set);
    }
}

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
) -> ObjectId {
    let proto = child_proto(vm, parent);
    for &tag in tags {
        with_state_mut(|s| {
            s.protos.tag_protos.insert(tag.to_owned(), proto);
        });
    }
    install_to_string_tag(vm, host, proto, ctor_name);
    install_ctor(vm, host, ctor_name, proto, ctor_illegal);
    proto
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
    install_object_attrs(vm, host, protos.html_object);
    install_embed_proto(vm, host, protos.html_embed);
    install_iframe_proto(vm, host, protos.html_iframe);
    install_iframe_attrs(vm, host, protos.html_iframe);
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
    install_table_cell_attrs(vm, host, protos.table_cell_proto);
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
    let table_col = install_element_proto(
        vm,
        host,
        html_element,
        &["col", "colgroup"],
        "HTMLTableColElement",
    );
    install_table_col_attrs(vm, host, table_col);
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
    let track_proto = install_element_proto(vm, host, html_element, &["track"], "HTMLTrackElement");
    install_track_attrs(vm, host, track_proto);
    install_script_referrer_policy(vm, host, protos.html_script);
}
