// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Focusability, focus events and tab-order traversal.

use markup5ever::LocalName;
use style::properties::{PropertyDeclarationId, PropertyId};
use wave_dom::NodeId;
use wind::value::Value;
use wind::vm::Vm;

use crate::events::TargetKey;
use crate::state::WaveWindHost;
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::super::dom::local_name_string;
use super::{ensure_inline_handlers_for_event, input_type_of, is_disabled, set_event_prop};

fn parse_tabindex(page: &WavePage, node: NodeId) -> Option<i32> {
    let (_, value) = page.get_attribute(node, &LocalName::from("tabindex"))?;
    value.trim().parse::<i32>().ok()
}

fn computed_style_string(page: &WavePage, node: NodeId, prop: &str) -> Option<String> {
    let id = PropertyId::parse_enabled_for_all_content(prop).ok()?;
    let longhand = id.longhand_id()?;
    page.doc.with_computed_style(node, |cv| {
        cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand))
    })
}

fn is_visible_for_focus(page: &WavePage, node: NodeId) -> bool {
    let hidden_display = computed_style_string(page, node, "display")
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("none"));
    if hidden_display {
        return false;
    }
    let hidden_visibility = computed_style_string(page, node, "visibility").is_some_and(|value| {
        let value = value.trim();
        value.eq_ignore_ascii_case("hidden") || value.eq_ignore_ascii_case("collapse")
    });
    !hidden_visibility
}

fn is_focusable(page: &WavePage, node: NodeId) -> bool {
    if page.node_type(node) != 1 || !is_visible_for_focus(page, node) {
        return false;
    }
    let tag = local_name_string(page, node);
    let natural = match tag.as_str() {
        "input" => input_type_of(page, node) != "hidden" && !is_disabled(page, node),
        "textarea" | "select" | "button" => !is_disabled(page, node),
        "a" | "area" => page.has_attribute(node, &LocalName::from("href")),
        "iframe" => true,
        _ => false,
    };
    if natural {
        return true;
    }
    if let Some((_, value)) = page.get_attribute(node, &LocalName::from("contenteditable"))
        && !value.eq_ignore_ascii_case("false")
    {
        return true;
    }
    parse_tabindex(page, node).is_some()
}

pub(super) fn is_editable(page: &WavePage, node: NodeId) -> bool {
    let tag = local_name_string(page, node);
    if matches!(tag.as_str(), "input" | "textarea") {
        return true;
    }
    if let Some((_, value)) = page.get_attribute(node, &LocalName::from("contenteditable")) {
        return !value.eq_ignore_ascii_case("false");
    }
    false
}

fn is_interactive_control(page: &WavePage, node: NodeId) -> bool {
    matches!(
        local_name_string(page, node).as_str(),
        "input"
            | "button"
            | "select"
            | "textarea"
            | "a"
            | "option"
            | "meter"
            | "output"
            | "progress"
    )
}

fn is_labelable_control(page: &WavePage, node: NodeId) -> bool {
    if page.node_type(node) != 1 {
        return false;
    }
    match local_name_string(page, node).as_str() {
        "input" => input_type_of(page, node) != "hidden",
        "button" | "select" | "textarea" | "meter" | "output" | "progress" => true,
        _ => false,
    }
}

fn label_control(page: &WavePage, label: NodeId) -> Option<NodeId> {
    if let Some((_, id)) = page.get_attribute(label, &LocalName::from("for")) {
        let id = id.trim();
        if !id.is_empty() {
            return page
                .get_element_by_id(id)
                .filter(|&node| is_labelable_control(page, node));
        }
    }
    for tag in [
        "input", "button", "select", "textarea", "meter", "output", "progress",
    ] {
        if let Some(control) = page
            .get_elements_by_tag_name(label, tag)
            .into_iter()
            .find(|&node| is_labelable_control(page, node))
        {
            return Some(control);
        }
    }
    None
}

fn label_ancestor(page: &WavePage, target: NodeId) -> Option<NodeId> {
    let mut current = Some(target);
    while let Some(node) = current {
        if page.node_type(node) == 1 && local_name_string(page, node) == "label" {
            return Some(node);
        }
        current = page.parent_node(node);
    }
    None
}

pub(super) fn label_activation_target(page: &WavePage, target: NodeId) -> Option<NodeId> {
    if is_interactive_control(page, target) {
        return None;
    }
    let control = label_control(page, label_ancestor(page, target)?)?;
    (!is_disabled(page, control)).then_some(control)
}

fn dispatch_focus_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    node: NodeId,
    event_type: &str,
    bubbles: bool,
    related: Option<NodeId>,
) {
    ensure_inline_handlers_for_event(vm, host, node, event_type);
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, node));
    let event =
        crate::web_apis::create_event_obj(vm, host, "FocusEvent", event_type, bubbles, false);
    let related_val = match related {
        Some(other) => crate::state::with_state_mut(|state| state.wrap_node(vm, other)),
        None => Value::NULL,
    };
    set_event_prop(vm, host, event, "relatedTarget", related_val);
    let _ =
        crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event);
}

pub(super) fn focus_element(vm: &mut Vm, host: &mut WaveWindHost, target: NodeId) -> bool {
    let (old, focusable) = {
        let state = host.state.borrow();
        let page = &state.page;
        (page.doc.get_focussed_node_id(), is_focusable(page, target))
    };
    if !focusable || old == Some(target) {
        return false;
    }
    if let Some(old) = old {
        dispatch_focus_event(vm, host, old, "blur", false, Some(target));
        dispatch_focus_event(vm, host, old, "focusout", true, Some(target));
    }
    let changed = {
        let mut state = host.state.borrow_mut();
        state.page.doc.set_focus_to(target)
    };
    if changed {
        dispatch_focus_event(vm, host, target, "focus", false, old);
        dispatch_focus_event(vm, host, target, "focusin", true, old);
    }
    changed
}

fn tabbable_nodes(page: &WavePage) -> Vec<NodeId> {
    let root = page.document_root();
    let nodes = page.get_elements_by_tag_name(root, "*");
    let mut entries = Vec::new();
    for (index, node) in nodes.into_iter().enumerate() {
        if !is_focusable(page, node) {
            continue;
        }
        let tabindex = parse_tabindex(page, node).unwrap_or(0);
        if tabindex < 0 {
            continue;
        }
        entries.push((tabindex, index, node));
    }
    entries.sort_by_key(|&(tabindex, index, _)| {
        let group = if tabindex > 0 { 0 } else { 1 };
        (group, if tabindex > 0 { tabindex } else { 0 }, index)
    });
    entries.into_iter().map(|(_, _, node)| node).collect()
}

pub(super) fn traverse_focus(vm: &mut Vm, host: &mut WaveWindHost, backward: bool) -> bool {
    let (list, current) = {
        let state = host.state.borrow();
        let page = &state.page;
        (tabbable_nodes(page), page.doc.get_focussed_node_id())
    };
    if list.is_empty() {
        return false;
    }
    let position = current.and_then(|node| list.iter().position(|&candidate| candidate == node));
    let next_index = match (position, backward) {
        (Some(index), true) => (index + list.len() - 1) % list.len(),
        (Some(index), false) => (index + 1) % list.len(),
        (None, true) => list.len() - 1,
        (None, false) => 0,
    };
    focus_element(vm, host, list[next_index])
}
