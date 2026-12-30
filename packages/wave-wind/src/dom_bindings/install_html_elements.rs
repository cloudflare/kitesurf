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
    TRACK_KIND_KEYWORDS, clamped_long_attr_pair, cross_origin_attr_pair, enum_attr_pair,
    form_accept_charset_get, form_accept_charset_set, long_attr_pair, null_empty_attr_pair,
    unsigned_long_attr_pair, url_attr_pair,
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
url_attr_pair!(iframe_src_url_get, iframe_src_url_set, "src");
url_attr_pair!(media_src_url_get, media_src_url_set, "src");
url_attr_pair!(video_poster_url_get, video_poster_url_set, "poster");
url_attr_pair!(source_src_url_get, source_src_url_set, "src");
url_attr_pair!(quote_cite_url_get, quote_cite_url_set, "cite");
url_attr_pair!(mod_cite_url_get, mod_cite_url_set, "cite");
url_attr_pair!(frame_src_url_get, frame_src_url_set, "src");
url_attr_pair!(frame_long_desc_url_get, frame_long_desc_url_set, "longdesc");
enum_attr_pair!(
    media_preload_get,
    media_preload_set,
    "preload",
    &["none", "metadata", "auto"],
    "auto",
    "auto"
);
enum_attr_pair!(
    media_loading_get,
    media_loading_set,
    "loading",
    LOADING_KEYWORDS,
    "eager",
    "eager"
);
cross_origin_attr_pair!(media_cross_origin_get, media_cross_origin_set);
enum_attr_pair!(
    marquee_behavior_get,
    marquee_behavior_set,
    "behavior",
    &["scroll", "slide", "alternate"],
    "scroll",
    "scroll"
);
enum_attr_pair!(
    marquee_direction_get,
    marquee_direction_set,
    "direction",
    &["up", "right", "down", "left"],
    "left",
    "left"
);
unsigned_long_attr_pair!(video_width_attr_get, video_width_attr_set, "width", 0);
unsigned_long_attr_pair!(video_height_attr_get, video_height_attr_set, "height", 0);
unsigned_long_attr_pair!(source_width_attr_get, source_width_attr_set, "width", 0);
unsigned_long_attr_pair!(source_height_attr_get, source_height_attr_set, "height", 0);
unsigned_long_attr_pair!(marquee_hspace_get, marquee_hspace_set, "hspace", 0);
unsigned_long_attr_pair!(marquee_vspace_get, marquee_vspace_set, "vspace", 0);
unsigned_long_attr_pair!(
    marquee_scroll_amount_get,
    marquee_scroll_amount_set,
    "scrollamount",
    6
);
unsigned_long_attr_pair!(
    marquee_scroll_delay_get,
    marquee_scroll_delay_set,
    "scrolldelay",
    85
);
long_attr_pair!(pre_width_attr_get, pre_width_attr_set, "width", 0);
long_attr_pair!(ol_start_attr_get, ol_start_attr_set, "start", 1);
long_attr_pair!(li_value_attr_get, li_value_attr_set, "value", 0);
null_empty_attr_pair!(table_bg_color_get, table_bg_color_set, "bgcolor");
null_empty_attr_pair!(
    table_cell_padding_get,
    table_cell_padding_set,
    "cellpadding"
);
null_empty_attr_pair!(
    table_cell_spacing_get,
    table_cell_spacing_set,
    "cellspacing"
);
null_empty_attr_pair!(table_row_bg_color_get, table_row_bg_color_set, "bgcolor");
null_empty_attr_pair!(body_text_get, body_text_set, "text");
null_empty_attr_pair!(body_link_get, body_link_set, "link");
null_empty_attr_pair!(body_v_link_get, body_v_link_set, "vlink");
null_empty_attr_pair!(body_a_link_get, body_a_link_set, "alink");
null_empty_attr_pair!(body_bg_color_get, body_bg_color_set, "bgcolor");
null_empty_attr_pair!(font_color_get, font_color_set, "color");
null_empty_attr_pair!(
    frame_margin_height_get,
    frame_margin_height_set,
    "marginheight"
);
null_empty_attr_pair!(
    frame_margin_width_get,
    frame_margin_width_set,
    "marginwidth"
);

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
        prop "src" => (iframe_src_url_get, iframe_src_url_set);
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
    fn install_media_attrs(vm, host, proto) {
        prop "src" => (media_src_url_get, media_src_url_set);
        prop "preload" => (media_preload_get, media_preload_set);
        prop "crossOrigin" => (media_cross_origin_get, media_cross_origin_set);
        prop "loading" => (media_loading_get, media_loading_set);
        reflect {
            bool "autoplay" => "autoplay";
            bool "loop" => "loop";
            bool "controls" => "controls";
            bool "defaultMuted" => "muted";
        }
    }
}

wind_interface! {
    fn install_video_attrs(vm, host, proto) {
        prop "width" => (video_width_attr_get, video_width_attr_set);
        prop "height" => (video_height_attr_get, video_height_attr_set);
        prop "poster" => (video_poster_url_get, video_poster_url_set);
        reflect {
            bool "playsInline" => "playsinline";
        }
    }
}

wind_interface! {
    fn install_canvas_attr_overrides(vm, host, proto) {
        prop "width" => (canvas_width_attr_get, canvas_width_attr_set);
        prop "height" => (canvas_height_attr_get, canvas_height_attr_set);
    }
}

wind_interface! {
    fn install_table_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
            string "border" => "border";
            string "frame" => "frame";
            string "rules" => "rules";
            string "summary" => "summary";
            string "width" => "width";
        }
        prop "bgColor" => (table_bg_color_get, table_bg_color_set);
        prop "cellPadding" => (table_cell_padding_get, table_cell_padding_set);
        prop "cellSpacing" => (table_cell_spacing_get, table_cell_spacing_set);
    }
}

wind_interface! {
    fn install_table_section_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
            string "ch" => "char";
            string "chOff" => "charoff";
            string "vAlign" => "valign";
        }
    }
}

wind_interface! {
    fn install_table_row_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
            string "ch" => "char";
            string "chOff" => "charoff";
            string "vAlign" => "valign";
        }
        prop "bgColor" => (table_row_bg_color_get, table_row_bg_color_set);
    }
}

wind_interface! {
    fn install_caption_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
        }
    }
}

wind_interface! {
    fn install_body_attrs(vm, host, proto) {
        prop "text" => (body_text_get, body_text_set);
        prop "link" => (body_link_get, body_link_set);
        prop "vLink" => (body_v_link_get, body_v_link_set);
        prop "aLink" => (body_a_link_get, body_a_link_set);
        prop "bgColor" => (body_bg_color_get, body_bg_color_set);
        reflect {
            string "background" => "background";
        }
    }
}

wind_interface! {
    fn install_heading_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
        }
    }
}

wind_interface! {
    fn install_p_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
        }
    }
}

wind_interface! {
    fn install_div_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
        }
    }
}

wind_interface! {
    fn install_hr_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
            string "color" => "color";
            bool "noShade" => "noshade";
            string "size" => "size";
            string "width" => "width";
        }
    }
}

wind_interface! {
    fn install_ol_attrs(vm, host, proto) {
        reflect {
            bool "compact" => "compact";
        }
        prop "start" => (ol_start_attr_get, ol_start_attr_set);
    }
}

wind_interface! {
    fn install_li_attrs(vm, host, proto) {
        reflect {
            string "type" => "type";
        }
        prop "value" => (li_value_attr_get, li_value_attr_set);
    }
}

wind_interface! {
    fn install_ul_attrs(vm, host, proto) {
        reflect {
            bool "compact" => "compact";
            string "type" => "type";
        }
    }
}

wind_interface! {
    fn install_dl_attrs(vm, host, proto) {
        reflect {
            bool "compact" => "compact";
        }
    }
}

wind_interface! {
    fn install_pre_attrs(vm, host, proto) {
        prop "width" => (pre_width_attr_get, pre_width_attr_set);
    }
}

wind_interface! {
    fn install_quote_attrs(vm, host, proto) {
        prop "cite" => (quote_cite_url_get, quote_cite_url_set);
    }
}

wind_interface! {
    fn install_mod_attrs(vm, host, proto) {
        prop "cite" => (mod_cite_url_get, mod_cite_url_set);
        reflect {
            string "dateTime" => "datetime";
        }
    }
}

wind_interface! {
    fn install_data_attrs(vm, host, proto) {
        reflect {
            string "value" => "value";
        }
    }
}

wind_interface! {
    fn install_br_attrs(vm, host, proto) {
        reflect {
            string "clear" => "clear";
        }
    }
}

wind_interface! {
    fn install_meta_attrs(vm, host, proto) {
        reflect {
            string "media" => "media";
            string "scheme" => "scheme";
        }
    }
}

wind_interface! {
    fn install_html_attrs(vm, host, proto) {
        reflect {
            string "version" => "version";
        }
    }
}

wind_interface! {
    fn install_dir_attrs(vm, host, proto) {
        reflect {
            bool "compact" => "compact";
        }
    }
}

wind_interface! {
    fn install_font_attrs(vm, host, proto) {
        prop "color" => (font_color_get, font_color_set);
        reflect {
            string "face" => "face";
            string "size" => "size";
        }
    }
}

wind_interface! {
    fn install_frame_attrs(vm, host, proto) {
        prop "name" => (name_attr_get, name_attr_set);
        reflect {
            string "scrolling" => "scrolling";
            string "frameBorder" => "frameborder";
            bool "noResize" => "noresize";
        }
        prop "src" => (frame_src_url_get, frame_src_url_set);
        prop "longDesc" => (frame_long_desc_url_get, frame_long_desc_url_set);
        prop "marginHeight" => (frame_margin_height_get, frame_margin_height_set);
        prop "marginWidth" => (frame_margin_width_get, frame_margin_width_set);
    }
}

wind_interface! {
    fn install_frameset_attrs(vm, host, proto) {
        reflect {
            string "cols" => "cols";
            string "rows" => "rows";
        }
    }
}

wind_interface! {
    fn install_menu_attrs(vm, host, proto) {
        reflect {
            bool "compact" => "compact";
        }
    }
}

wind_interface! {
    fn install_marquee_attrs(vm, host, proto) {
        prop "behavior" => (marquee_behavior_get, marquee_behavior_set);
        prop "direction" => (
            marquee_direction_get,
            marquee_direction_set
        );
        prop "hspace" => (marquee_hspace_get, marquee_hspace_set);
        prop "scrollAmount" => (
            marquee_scroll_amount_get,
            marquee_scroll_amount_set
        );
        prop "scrollDelay" => (
            marquee_scroll_delay_get,
            marquee_scroll_delay_set
        );
        prop "vspace" => (marquee_vspace_get, marquee_vspace_set);
        reflect {
            string "bgColor" => "bgcolor";
            string "height" => "height";
            bool "trueSpeed" => "truespeed";
            string "width" => "width";
        }
    }
}

wind_interface! {
    fn install_param_attrs(vm, host, proto) {
        prop "name" => (name_attr_get, name_attr_set);
        reflect {
            string "value" => "value";
            string "type" => "type";
            string "valueType" => "valuetype";
        }
    }
}

wind_interface! {
    fn install_map_attrs(vm, host, proto) {
        prop "name" => (name_attr_get, name_attr_set);
    }
}

wind_interface! {
    fn install_optgroup_attrs(vm, host, proto) {
        reflect {
            bool "disabled" => "disabled";
            string "label" => "label";
        }
    }
}

wind_interface! {
    fn install_legend_attrs(vm, host, proto) {
        reflect {
            string "align" => "align";
        }
    }
}

wind_interface! {
    fn install_source_attrs(vm, host, proto) {
        prop "src" => (source_src_url_get, source_src_url_set);
        prop "width" => (source_width_attr_get, source_width_attr_set);
        prop "height" => (source_height_attr_get, source_height_attr_set);
        reflect {
            string "type" => "type";
            string "srcset" => "srcset";
            string "sizes" => "sizes";
            string "media" => "media";
        }
    }
}

wind_interface! {
    fn install_document_color_attrs(vm, host, proto) {
        prop "fgColor" => (doc_fg_color_get, doc_fg_color_set);
        prop "linkColor" => (doc_link_color_get, doc_link_color_set);
        prop "vlinkColor" => (doc_vlink_color_get, doc_vlink_color_set);
        prop "alinkColor" => (doc_alink_color_get, doc_alink_color_set);
        prop "bgColor" => (doc_bg_color_get, doc_bg_color_set);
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
    install_canvas_attr_overrides(vm, host, protos.html_canvas);
    install_media_proto(vm, host, protos.html_media);
    install_media_attrs(vm, host, protos.html_media);
    install_video_proto(vm, host, protos.video_proto);
    install_video_attrs(vm, host, protos.video_proto);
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
    let br_proto = install_element_proto(vm, host, html_element, &["br"], "HTMLBRElement");
    let caption_proto = install_element_proto(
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
    let data_proto = install_element_proto(vm, host, html_element, &["data"], "HTMLDataElement");
    install_element_proto(vm, host, html_element, &["datalist"], "HTMLDataListElement");
    let mod_proto =
        install_element_proto(vm, host, html_element, &["del", "ins"], "HTMLModElement");
    let dir_proto = install_element_proto(vm, host, html_element, &["dir"], "HTMLDirectoryElement");
    let dl_proto = install_element_proto(vm, host, html_element, &["dl"], "HTMLDListElement");
    install_element_proto(vm, host, html_element, &["fieldset"], "HTMLFieldSetElement");
    let font_proto = install_element_proto(vm, host, html_element, &["font"], "HTMLFontElement");
    let frame_proto = install_element_proto(vm, host, html_element, &["frame"], "HTMLFrameElement");
    let hr_proto = install_element_proto(vm, host, html_element, &["hr"], "HTMLHRElement");
    let legend_proto =
        install_element_proto(vm, host, html_element, &["legend"], "HTMLLegendElement");
    let map_proto = install_element_proto(vm, host, html_element, &["map"], "HTMLMapElement");
    install_element_proto(vm, host, html_element, &["meter"], "HTMLMeterElement");
    let optgroup_proto =
        install_element_proto(vm, host, html_element, &["optgroup"], "HTMLOptGroupElement");
    let param_proto = install_element_proto(vm, host, html_element, &["param"], "HTMLParamElement");
    let pre_proto = install_element_proto(vm, host, html_element, &["pre"], "HTMLPreElement");
    install_element_proto(vm, host, html_element, &["progress"], "HTMLProgressElement");
    let quote_proto = install_element_proto(
        vm,
        host,
        html_element,
        &["blockquote", "q"],
        "HTMLQuoteElement",
    );
    let source_proto =
        install_element_proto(vm, host, html_element, &["source"], "HTMLSourceElement");
    install_element_proto(vm, host, html_element, &["time"], "HTMLTimeElement");
    let marquee_proto =
        install_element_proto(vm, host, html_element, &["marquee"], "HTMLMarqueeElement");
    let frameset_proto =
        install_element_proto(vm, host, html_element, &["frameset"], "HTMLFrameSetElement");
    let menu_proto = install_element_proto(vm, host, html_element, &["menu"], "HTMLMenuElement");
    let track_proto = install_element_proto(vm, host, html_element, &["track"], "HTMLTrackElement");
    install_track_attrs(vm, host, track_proto);
    install_document_color_attrs(vm, host, protos.html_document);
    install_body_attrs(vm, host, protos.body_proto);
    install_heading_attrs(vm, host, protos.heading_proto);
    install_p_attrs(vm, host, protos.p_proto);
    install_div_attrs(vm, host, protos.html_div);
    install_table_attrs(vm, host, protos.table_proto);
    install_table_section_attrs(vm, host, protos.table_section_proto);
    install_table_row_attrs(vm, host, protos.table_row_proto);
    install_ul_attrs(vm, host, protos.ul_proto);
    install_ol_attrs(vm, host, protos.ol_proto);
    install_li_attrs(vm, host, protos.li_proto);
    install_br_attrs(vm, host, br_proto);
    install_caption_attrs(vm, host, caption_proto);
    install_data_attrs(vm, host, data_proto);
    install_mod_attrs(vm, host, mod_proto);
    install_dir_attrs(vm, host, dir_proto);
    install_dl_attrs(vm, host, dl_proto);
    install_font_attrs(vm, host, font_proto);
    install_frame_attrs(vm, host, frame_proto);
    install_hr_attrs(vm, host, hr_proto);
    install_legend_attrs(vm, host, legend_proto);
    install_map_attrs(vm, host, map_proto);
    install_optgroup_attrs(vm, host, optgroup_proto);
    install_param_attrs(vm, host, param_proto);
    install_pre_attrs(vm, host, pre_proto);
    install_quote_attrs(vm, host, quote_proto);
    install_source_attrs(vm, host, source_proto);
    install_marquee_attrs(vm, host, marquee_proto);
    install_frameset_attrs(vm, host, frameset_proto);
    install_menu_attrs(vm, host, menu_proto);
    install_meta_attrs(vm, host, protos.html_meta);
    install_html_attrs(vm, host, protos.html_proto);
    install_script_referrer_policy(vm, host, protos.html_script);
}
