// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS queries, selector matching, style sheet parsing and form state handlers.

mod forms;
mod parse;
mod sheets;

pub(super) use forms::{cdp_form_state_snapshot, cdp_set_control_value_as_user};
pub(super) use parse::cdp_parse_style_sheet;
pub(super) use sheets::{
    cdp_enumerate_style_sheets, cdp_get_ancestor_element_ids, cdp_match_selector_list,
};

use markup5ever::LocalName;
use wave_dom::NodeId;
use wave_dom::element::FormControlState;

use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::dispatch::opt_bool;
use super::dom::local_name_string;
use super::json::{CdpResult, Json, json_obj};

use forms::{option_value, select_current_index};

const MAX_ANCESTOR_STYLE_HOPS: usize = 128;
const NO_USER_VALUE: &[&str] = &["hidden", "file", "button", "submit", "reset", "image"];

fn node_id_param(params: &Json, key: &str) -> Option<NodeId> {
    params
        .get(key)
        .and_then(Json::as_u32)
        .and_then(NodeId::from_raw)
}

fn read_stamp_json(before: u64, after: u64, complete: bool) -> Json {
    json_obj(vec![
        ("before", Json::Number(before as f64)),
        ("after", Json::Number(after as f64)),
        ("complete", Json::Bool(complete)),
    ])
}

fn has_attr(page: &WavePage, node: NodeId, name: &str) -> bool {
    page.has_attribute(node, &LocalName::from(name))
}

fn attr_string(page: &WavePage, node: NodeId, name: &str) -> Option<String> {
    page.get_attribute(node, &LocalName::from(name))
        .map(|(_, value)| value.to_owned())
}

#[derive(Clone, Copy, PartialEq)]
enum RenderStatus {
    Rendered,
    DisplayNone,
    Invisible,
}

pub(super) fn cdp_not_rendered_node_ids(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let include_stamp = opt_bool(params, "includeReadStamp").unwrap_or(false);
    let mut state = engine.state.borrow_mut();
    let before = state.page.dom_ops;
    let (display_none, invisible) = collect_not_rendered(&mut state.page);
    let after = state.page.dom_ops;
    let mut fields = vec![
        ("displayNone", Json::Array(display_none)),
        ("invisible", Json::Array(invisible)),
    ];
    if include_stamp {
        fields.push(("readStamp", read_stamp_json(before, after, true)));
    }
    Ok(json_obj(fields))
}

fn collect_not_rendered(page: &mut WavePage) -> (Vec<Json>, Vec<Json>) {
    page.doc.resolve_styles();
    let mut display_none = Vec::new();
    let mut invisible = Vec::new();
    let mut stack = vec![page.document_root()];
    while let Some(node) = stack.pop() {
        if page.doc.links(node).is_none() {
            continue;
        }
        if page.node_type(node) == 1 {
            let status = page
                .doc
                .with_computed_style(node, render_status_for_style)
                .unwrap_or(RenderStatus::Rendered);
            match status {
                RenderStatus::DisplayNone => {
                    display_none.push(Json::Number(f64::from(node.raw())));
                    continue;
                }
                RenderStatus::Invisible => {
                    invisible.push(Json::Number(f64::from(node.raw())));
                }
                RenderStatus::Rendered => {}
            }
        }
        push_visibility_children(page, node, &mut stack);
    }
    (display_none, invisible)
}

fn push_visibility_children(page: &WavePage, node: NodeId, stack: &mut Vec<NodeId>) {
    if let Some(shadow) = page.doc.attached_shadow_root_id(node) {
        stack.push(shadow);
    }
    for child in page.child_nodes(node).into_iter().rev() {
        stack.push(child);
    }
}

fn render_status_for_style(cv: &style::properties::ComputedValues) -> RenderStatus {
    use style::properties::generated::longhands::visibility::computed_value::T as StyloVisibility;
    use style::values::specified::box_::{DisplayInside, DisplayOutside};
    let display = *cv.get_box().get_display();
    if display.outside() == DisplayOutside::None && display.inside() == DisplayInside::None {
        return RenderStatus::DisplayNone;
    }
    if cv.get_inherited_box().visibility != StyloVisibility::Visible {
        return RenderStatus::Invisible;
    }
    RenderStatus::Rendered
}

fn input_type_of(page: &WavePage, node: NodeId) -> String {
    let raw = attr_string(page, node, "type").unwrap_or_default();
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        "text".to_owned()
    } else {
        trimmed
    }
}

fn element_value(page: &WavePage, node: NodeId) -> String {
    let tag = local_name_string(page, node).to_ascii_lowercase();
    match tag.as_str() {
        "input" => input_element_value(page, node),
        "textarea" => textarea_element_value(page, node),
        "select" => select_element_value(page, node),
        _ => String::new(),
    }
}

fn input_element_value(page: &WavePage, node: NodeId) -> String {
    if input_type_of(page, node) == "range"
        && let Some(FormControlState::Range { value, .. }) = page.doc.form_control_state(node)
    {
        return number_to_string(*value);
    }
    page.input_value(node)
}

fn textarea_element_value(page: &WavePage, node: NodeId) -> String {
    match page.doc.form_control_state(node) {
        Some(FormControlState::TextArea {
            value,
            value_dirty: true,
            ..
        }) => value.clone(),
        _ => page.text_content(node),
    }
}

fn select_element_value(page: &WavePage, node: NodeId) -> String {
    let options = page.get_elements_by_tag_name(node, "option");
    if has_attr(page, node, "multiple") {
        return options
            .iter()
            .find(|&&option| has_attr(page, option, "selected"))
            .map(|&option| option_value(page, option))
            .unwrap_or_default();
    }
    let index = select_current_index(page, node, &options);
    if index < 0 {
        return String::new();
    }
    options
        .get(index as usize)
        .map(|&option| option_value(page, option))
        .unwrap_or_default()
}

fn number_to_string(value: f64) -> String {
    if !value.is_finite() {
        return String::new();
    }
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

fn js_string_value(value: &Json) -> String {
    match value {
        Json::Null => "null".to_owned(),
        Json::Bool(true) => "true".to_owned(),
        Json::Bool(false) => "false".to_owned(),
        Json::Number(number) => js_number_string(*number),
        Json::String(text) => text.clone(),
        Json::Array(items) => items
            .iter()
            .map(|item| match item {
                Json::Null => String::new(),
                other => js_string_value(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Json::Object(_) => "[object Object]".to_owned(),
    }
}

fn js_string_or_empty(value: &Json) -> String {
    if matches!(value, Json::Null) {
        String::new()
    } else {
        js_string_value(value)
    }
}

fn js_number_string(number: f64) -> String {
    if !number.is_finite() {
        return "null".to_owned();
    }
    if number == 0.0 {
        return "0".to_owned();
    }
    if number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{}", number as i64)
    } else {
        format!("{number}")
    }
}

#[cfg(test)]
mod tests;
