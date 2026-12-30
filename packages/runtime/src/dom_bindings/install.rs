// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Installs the DOM prototype chain, constructors, accessors and methods on Wind.

use wind::host::HostHooks;
use wind::value::ObjectId;
use wind::vm::Vm;
use crate::state::{make_proto, with_state_mut};

use super::helpers::{child_proto, declare_hidden_proto, install_to_string_tag};

pub(super) struct DomProtos {
    pub(super) attr_proto: ObjectId,
    pub(super) audio_proto: ObjectId,
    pub(super) body_proto: ObjectId,
    pub(super) cdata_section: ObjectId,
    pub(super) character_data: ObjectId,
    pub(super) comment: ObjectId,
    pub(super) document: ObjectId,
    pub(super) document_fragment: ObjectId,
    pub(super) document_type: ObjectId,
    pub(super) dom_implementation: ObjectId,
    pub(super) dom_rect: ObjectId,
    pub(super) element: ObjectId,
    pub(super) event_target: ObjectId,
    pub(super) head_proto: ObjectId,
    pub(super) heading_proto: ObjectId,
    pub(super) html_anchor: ObjectId,
    pub(super) html_area: ObjectId,
    pub(super) html_base: ObjectId,
    pub(super) html_button: ObjectId,
    pub(super) html_canvas: ObjectId,
    pub(super) html_collection: ObjectId,
    pub(super) html_details: ObjectId,
    pub(super) html_dialog: ObjectId,
    pub(super) html_div: ObjectId,
    pub(super) html_document: ObjectId,
    pub(super) html_element: ObjectId,
    pub(super) html_embed: ObjectId,
    pub(super) html_form: ObjectId,
    pub(super) html_iframe: ObjectId,
    pub(super) html_image: ObjectId,
    pub(super) html_input: ObjectId,
    pub(super) html_label: ObjectId,
    pub(super) html_link: ObjectId,
    pub(super) html_media: ObjectId,
    pub(super) html_meta: ObjectId,
    pub(super) html_object: ObjectId,
    pub(super) html_option: ObjectId,
    pub(super) html_output: ObjectId,
    pub(super) html_proto: ObjectId,
    pub(super) html_script: ObjectId,
    pub(super) html_select: ObjectId,
    pub(super) html_span: ObjectId,
    pub(super) html_style: ObjectId,
    pub(super) html_template: ObjectId,
    pub(super) html_textarea: ObjectId,
    pub(super) html_unknown: ObjectId,
    pub(super) li_proto: ObjectId,
    pub(super) mathml_element: ObjectId,
    pub(super) named_node_map: ObjectId,
    pub(super) node: ObjectId,
    pub(super) node_list: ObjectId,
    pub(super) ol_proto: ObjectId,
    pub(super) p_proto: ObjectId,
    pub(super) processing_instruction: ObjectId,
    pub(super) shadow_root: ObjectId,
    pub(super) svg_element: ObjectId,
    pub(super) table_cell_proto: ObjectId,
    pub(super) table_proto: ObjectId,
    pub(super) table_row_proto: ObjectId,
    pub(super) table_section_proto: ObjectId,
    pub(super) text: ObjectId,
    pub(super) title_proto: ObjectId,
    pub(super) ul_proto: ObjectId,
    pub(super) video_proto: ObjectId,
    pub(super) xml_document: ObjectId,
}

/// Builds and registers the full DOM prototype chain and constructors in Wind.
pub fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    // ---- Prototype chain ----
    let event_target = make_proto(vm, None);
    let node = child_proto(vm, event_target);
    let character_data = child_proto(vm, node);
    let text = child_proto(vm, character_data);
    let cdata_section = child_proto(vm, text);
    declare_hidden_proto(vm, "__ks_cdata_proto", cdata_section);
    let comment = child_proto(vm, character_data);
    let processing_instruction = child_proto(vm, character_data);
    declare_hidden_proto(vm, "__ks_pi_proto", processing_instruction);
    let document_type = child_proto(vm, node);
    let document = child_proto(vm, node);
    let html_document = child_proto(vm, document);
    let xml_document = child_proto(vm, document);
    let document_fragment = child_proto(vm, node);
    let shadow_root = child_proto(vm, document_fragment);
    let dom_implementation = make_proto(vm, None);
    let named_node_map = make_proto(vm, None);
    let attr_proto = child_proto(vm, node);
    let element = child_proto(vm, node);
    let html_element = child_proto(vm, element);
    let svg_element = child_proto(vm, element);
    let mathml_element = child_proto(vm, element);
    declare_hidden_proto(vm, "__ks_mathml_element_proto", mathml_element);

    let html_input = child_proto(vm, html_element);
    let html_textarea = child_proto(vm, html_element);
    let html_select = child_proto(vm, html_element);
    let html_option = child_proto(vm, html_element);
    let html_button = child_proto(vm, html_element);
    let html_form = child_proto(vm, html_element);
    let html_anchor = child_proto(vm, html_element);
    let html_area = child_proto(vm, html_element);
    let html_base = child_proto(vm, html_element);
    let html_link = child_proto(vm, html_element);
    let html_output = child_proto(vm, html_element);
    let html_script = child_proto(vm, html_element);
    let html_style = child_proto(vm, html_element);
    let html_image = child_proto(vm, html_element);
    let html_object = child_proto(vm, html_element);
    let html_embed = child_proto(vm, html_element);
    let html_iframe = child_proto(vm, html_element);
    let html_template = child_proto(vm, html_element);
    let html_label = child_proto(vm, html_element);
    let html_meta = child_proto(vm, html_element);
    let html_canvas = child_proto(vm, html_element);
    let html_media = child_proto(vm, html_element);
    let video_proto = child_proto(vm, html_media);
    let audio_proto = child_proto(vm, html_media);
    let html_dialog = child_proto(vm, html_element);
    let html_details = child_proto(vm, html_element);
    let html_div = child_proto(vm, html_element);
    let html_span = child_proto(vm, html_element);
    let html_unknown = child_proto(vm, html_element);

    // Alias HTML element prototypes.
    let p_proto = child_proto(vm, html_element);
    let heading_proto = child_proto(vm, html_element);
    let ul_proto = child_proto(vm, html_element);
    let ol_proto = child_proto(vm, html_element);
    let li_proto = child_proto(vm, html_element);
    let table_proto = child_proto(vm, html_element);
    let table_section_proto = child_proto(vm, html_element);
    let table_row_proto = child_proto(vm, html_element);
    let table_cell_proto = child_proto(vm, html_element);
    let body_proto = child_proto(vm, html_element);
    let head_proto = child_proto(vm, html_element);
    let html_proto = child_proto(vm, html_element);
    let title_proto = child_proto(vm, html_element);

    let array_proto = vm.intrinsics.array_proto;
    let node_list = make_proto(vm, array_proto);
    let html_collection = make_proto(vm, array_proto);
    let dom_rect = make_proto(vm, None);

    with_state_mut(|s| {
        let p = &mut s.protos;
        p.event_target = Some(event_target);
        p.node = Some(node);
        p.character_data = Some(character_data);
        p.text = Some(text);
        p.comment = Some(comment);
        p.document_type = Some(document_type);
        p.document = Some(html_document);
        p.document_fragment = Some(document_fragment);
        p.shadow_root = Some(shadow_root);
        p.element = Some(element);
        p.html_element = Some(html_element);
        p.svg_element = Some(svg_element);
        p.html_input = Some(html_input);
        p.html_textarea = Some(html_textarea);
        p.html_select = Some(html_select);
        p.html_option = Some(html_option);
        p.html_button = Some(html_button);
        p.html_form = Some(html_form);
        p.html_anchor = Some(html_anchor);
        p.html_link = Some(html_link);
        p.html_script = Some(html_script);
        p.html_style = Some(html_style);
        p.html_image = Some(html_image);
        p.html_iframe = Some(html_iframe);
        p.html_template = Some(html_template);
        p.html_label = Some(html_label);
        p.html_meta = Some(html_meta);
        p.html_canvas = Some(html_canvas);
        p.html_media = Some(html_media);
        p.html_dialog = Some(html_dialog);
        p.html_details = Some(html_details);
        p.html_div = Some(html_div);
        p.html_span = Some(html_span);
        p.html_unknown = Some(html_unknown);
        p.node_list = Some(node_list);
        p.html_collection = Some(html_collection);
        p.dom_rect = Some(dom_rect);

        let tag_map: &[(&str, ObjectId)] = &[
            ("input", html_input),
            ("textarea", html_textarea),
            ("select", html_select),
            ("option", html_option),
            ("button", html_button),
            ("form", html_form),
            ("a", html_anchor),
            ("area", html_area),
            ("base", html_base),
            ("link", html_link),
            ("output", html_output),
            ("script", html_script),
            ("style", html_style),
            ("img", html_image),
            ("object", html_object),
            ("embed", html_embed),
            ("iframe", html_iframe),
            ("template", html_template),
            ("label", html_label),
            ("meta", html_meta),
            ("canvas", html_canvas),
            ("video", video_proto),
            ("audio", audio_proto),
            ("dialog", html_dialog),
            ("details", html_details),
            ("div", html_div),
            ("span", html_span),
            ("p", p_proto),
            ("h1", heading_proto),
            ("h2", heading_proto),
            ("h3", heading_proto),
            ("h4", heading_proto),
            ("h5", heading_proto),
            ("h6", heading_proto),
            ("ul", ul_proto),
            ("ol", ol_proto),
            ("li", li_proto),
            ("table", table_proto),
            ("thead", table_section_proto),
            ("tbody", table_section_proto),
            ("tfoot", table_section_proto),
            ("tr", table_row_proto),
            ("th", table_cell_proto),
            ("td", table_cell_proto),
            ("body", body_proto),
            ("head", head_proto),
            ("html", html_proto),
            ("title", title_proto),
        ];
        for &(tag, proto) in tag_map {
            p.tag_protos.insert(tag.to_owned(), proto);
        }
        let plain_tags = [
            "abbr",
            "acronym",
            "address",
            "article",
            "aside",
            "b",
            "bdi",
            "bdo",
            "bgsound",
            "big",
            "blockquote",
            "center",
            "cite",
            "code",
            "dd",
            "dfn",
            "dt",
            "figcaption",
            "figure",
            "footer",
            "header",
            "hgroup",
            "i",
            "isindex",
            "kbd",
            "main",
            "mark",
            "marquee",
            "nav",
            "nobr",
            "noframes",
            "noscript",
            "rp",
            "rt",
            "ruby",
            "s",
            "samp",
            "section",
            "small",
            "spacer",
            "strike",
            "sub",
            "summary",
            "sup",
            "tt",
            "u",
            "var",
            "wbr",
        ];
        for tag in plain_tags {
            p.tag_protos.insert(tag.to_owned(), html_element);
        }
    });
    let protos = DomProtos {
        attr_proto,
        audio_proto,
        body_proto,
        cdata_section,
        character_data,
        comment,
        document,
        document_fragment,
        document_type,
        dom_implementation,
        dom_rect,
        element,
        event_target,
        head_proto,
        heading_proto,
        html_anchor,
        html_area,
        html_base,
        html_button,
        html_canvas,
        html_collection,
        html_details,
        html_dialog,
        html_div,
        html_document,
        html_element,
        html_embed,
        html_form,
        html_iframe,
        html_image,
        html_input,
        html_label,
        html_link,
        html_media,
        html_meta,
        html_object,
        html_option,
        html_output,
        html_proto,
        html_script,
        html_select,
        html_span,
        html_style,
        html_template,
        html_textarea,
        html_unknown,
        li_proto,
        mathml_element,
        named_node_map,
        node,
        node_list,
        ol_proto,
        p_proto,
        processing_instruction,
        shadow_root,
        svg_element,
        table_cell_proto,
        table_proto,
        table_row_proto,
        table_section_proto,
        text,
        title_proto,
        ul_proto,
        video_proto,
        xml_document,
    };
    super::event_target::install_event_target_proto(vm, host, &protos);
    super::install_node::install_node_proto(vm, host, &protos);
    super::character_data::install_character_data_proto(vm, host, &protos);
    super::document_impl::install_document_impl_proto(vm, host, &protos);
    super::collections::install_collections_proto(vm, host, &protos);
    super::install_element::install_element_proto(vm, host, &protos);
    super::install_forms::install_forms_proto(vm, host, &protos);
    super::anchor::install_anchor_proto(vm, host, &protos);
    super::install_html_elements::install_html_elements_proto(vm, host, &protos);
    super::install_document::install_document_proto(vm, host, &protos);
    // ---- Symbol.toStringTag on interface prototypes ----
    let tags: &[(ObjectId, &str)] = &[
        (event_target, "EventTarget"),
        (node, "Node"),
        (character_data, "CharacterData"),
        (text, "Text"),
        (cdata_section, "CDATASection"),
        (comment, "Comment"),
        (processing_instruction, "ProcessingInstruction"),
        (document_type, "DocumentType"),
        (document, "Document"),
        (html_document, "HTMLDocument"),
        (xml_document, "XMLDocument"),
        (document_fragment, "DocumentFragment"),
        (shadow_root, "ShadowRoot"),
        (element, "Element"),
        (html_element, "HTMLElement"),
        (svg_element, "SVGElement"),
        (mathml_element, "MathMLElement"),
        (html_input, "HTMLInputElement"),
        (html_textarea, "HTMLTextAreaElement"),
        (html_select, "HTMLSelectElement"),
        (html_option, "HTMLOptionElement"),
        (html_button, "HTMLButtonElement"),
        (html_form, "HTMLFormElement"),
        (html_anchor, "HTMLAnchorElement"),
        (html_link, "HTMLLinkElement"),
        (html_output, "HTMLOutputElement"),
        (html_script, "HTMLScriptElement"),
        (html_style, "HTMLStyleElement"),
        (html_image, "HTMLImageElement"),
        (html_object, "HTMLObjectElement"),
        (html_embed, "HTMLEmbedElement"),
        (html_iframe, "HTMLIFrameElement"),
        (html_template, "HTMLTemplateElement"),
        (html_label, "HTMLLabelElement"),
        (html_meta, "HTMLMetaElement"),
        (html_canvas, "HTMLCanvasElement"),
        (html_media, "HTMLMediaElement"),
        (video_proto, "HTMLVideoElement"),
        (audio_proto, "HTMLAudioElement"),
        (html_dialog, "HTMLDialogElement"),
        (html_details, "HTMLDetailsElement"),
        (html_div, "HTMLDivElement"),
        (html_span, "HTMLSpanElement"),
        (html_unknown, "HTMLUnknownElement"),
        (p_proto, "HTMLParagraphElement"),
        (heading_proto, "HTMLHeadingElement"),
        (ul_proto, "HTMLUListElement"),
        (ol_proto, "HTMLOListElement"),
        (li_proto, "HTMLLIElement"),
        (table_proto, "HTMLTableElement"),
        (table_section_proto, "HTMLTableSectionElement"),
        (table_row_proto, "HTMLTableRowElement"),
        (table_cell_proto, "HTMLTableCellElement"),
        (body_proto, "HTMLBodyElement"),
        (head_proto, "HTMLHeadElement"),
        (html_proto, "HTMLHtmlElement"),
        (title_proto, "HTMLTitleElement"),
        (node_list, "NodeList"),
        (html_collection, "HTMLCollection"),
        (dom_rect, "DOMRect"),
        (dom_implementation, "DOMImplementation"),
        (named_node_map, "NamedNodeMap"),
        (attr_proto, "Attr"),
    ];
    for &(proto, tag) in tags {
        install_to_string_tag(vm, host, proto, tag);
    }
}
