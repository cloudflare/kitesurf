// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Implicit ARIA roles and disabled-control rules.

use wave_dom::NodeId;

use crate::traits::WavePage;

use super::{attr, parse_number, split_js_ws};

pub(super) fn role_attribute(page: &WavePage, node: NodeId) -> String {
    attr(page, node, "role")
        .and_then(|value| split_js_ws(&value).into_iter().next().map(str::to_owned))
        .unwrap_or_default()
}

pub(super) fn input_type(page: &WavePage, node: NodeId) -> String {
    attr(page, node, "type")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "text".to_owned())
        .to_ascii_lowercase()
}

pub(super) fn implicit_role(page: &WavePage, node: NodeId, tag: &str) -> String {
    let role = match tag {
        "a" | "area" => {
            if attr(page, node, "href").is_some() {
                "link"
            } else {
                "generic"
            }
        }
        "article" => "article",
        "aside" => "complementary",
        "blockquote" => "blockquote",
        "body" => "generic",
        "button" | "summary" => "button",
        "caption" => "caption",
        "code" => "code",
        "datalist" => "listbox",
        "del" => "deletion",
        "details" | "fieldset" => "group",
        "dfn" | "dt" => "term",
        "dialog" => "dialog",
        "dd" => "definition",
        "em" => "emphasis",
        "figure" => "figure",
        "footer" => "contentinfo",
        "form" => "form",
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading",
        "header" => "banner",
        "hr" => "separator",
        "html" => "document",
        "iframe" => "Iframe",
        "img" => {
            if attr(page, node, "alt").as_deref() == Some("") {
                "presentation"
            } else {
                "image"
            }
        }
        "input" => match input_type(page, node).as_str() {
            "button" | "submit" | "reset" | "image" => "button",
            "checkbox" => "checkbox",
            "radio" => "radio",
            "range" => "slider",
            "number" => "spinbutton",
            "search" => "searchbox",
            _ => "textbox",
        },
        "ins" => "insertion",
        "li" => "listitem",
        "main" => "main",
        "mark" => "mark",
        "math" => "math",
        "menu" | "ol" | "ul" => "list",
        "meter" => "meter",
        "nav" => "navigation",
        "option" => "option",
        "output" => "status",
        "p" => "paragraph",
        "progress" => "progressbar",
        "search" => "search",
        "section" => {
            if attr(page, node, "aria-label").is_some()
                || attr(page, node, "aria-labelledby").is_some()
            {
                "region"
            } else {
                "generic"
            }
        }
        "select" => {
            if attr(page, node, "multiple").is_some()
                || attr(page, node, "size")
                    .as_deref()
                    .and_then(parse_number)
                    .is_some_and(|size| size > 1.0)
            {
                "listbox"
            } else {
                "combobox"
            }
        }
        "strong" => "strong",
        "sub" => "subscript",
        "sup" => "superscript",
        "svg" => "graphics-document",
        "table" => "table",
        "textarea" => "textbox",
        "tbody" | "thead" | "tfoot" => "rowgroup",
        "td" => "cell",
        "th" => {
            if attr(page, node, "scope").as_deref() == Some("row") {
                "rowheader"
            } else {
                "columnheader"
            }
        }
        "time" => "time",
        "tr" => "row",
        _ => "generic",
    };
    role.to_owned()
}

pub(super) fn takes_disabled(tag: &str) -> bool {
    matches!(
        tag,
        "input" | "textarea" | "select" | "button" | "option" | "optgroup" | "fieldset"
    )
}
