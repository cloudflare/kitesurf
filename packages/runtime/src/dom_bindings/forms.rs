// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared form-control helpers plus input, textarea, select and option bindings.

use std::cell::RefCell;
use std::collections::HashMap;
use markup5ever::LocalName;
use wave_dom::element::FormControlState;
use wave_dom::{Damage, Document, NodeId};
use wind::builtins::regexp_cache::{RegExpCache, parse_regexp_flags};
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHooks, PropDesc};
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, make_js_array, with_state, with_state_mut};
use crate::strings::intern_js_str;
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};
use crate::wind_interface;

use super::collections::{
    is_array_index_name, make_collection_object, named_index_assign, named_list_name_at,
    named_list_names, refresh_collection,
};
use super::event_target::dispatch_simple_event;
use super::form_elements::{
    FORM_ENCTYPE_KEYWORDS, FORM_METHOD_KEYWORDS, enum_attr_pair,
    limited_positive_fallback_u32_attr_get, limited_positive_fallback_u32_attr_set,
    limited_positive_u32_attr_pair, unsigned_long_attr_pair, url_attr_pair,
};
use super::helpers::{
    arg, arg_bool, arg_i32, arg_str, arg_u32, arg_webidl_u32, attr_bool, attr_exists,
    attr_reflect_get, attr_string, bool_of, element_tag, f64_of, first_child_of, get_internal,
    get_prop, global_proto, global_value, hidden_proto, install_ctor_shared, make_plain_object,
    make_plain_object_with_proto, next_sibling_of, node_children, node_list_value, parent_of,
    set_attr_raw, set_bool_attr, set_internal, str_of, str_value, this_node, throw_dom_exception,
    wrap_node, wrap_opt,
};
use super::html_element::{input_type_kind, parse_html_integer};
use super::macros::{attr_string_getter, attr_string_setter, bool_attr_getter, bool_attr_setter};
use super::mutation::{dom_insert_before, dom_remove_child};
use super::named_props::sync_named_after_attr;
use super::node::pre_insert_validity;

#[cfg(test)]
thread_local! {
    static NEAREST_FORM_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn nearest_form_calls(reset: bool) -> usize {
    NEAREST_FORM_CALLS.with(|calls| {
        let count = calls.get();
        if reset {
            calls.set(0);
        }
        count
    })
}

pub(super) fn nearest_form(vm: &mut Vm, node: NodeId) -> Option<NodeId> {
    #[cfg(test)]
    NEAREST_FORM_CALLS.with(|calls| calls.set(calls.get() + 1));
    if let Some(id) = attr_string(vm, node, "form") {
        if id.is_empty() {
            return None;
        }
        let owner_root = with_state(|s| s.page.get_root_node(node));
        return with_state(|s| {
            let page = &s.page;
            let root = tree_root(page, node);
            page.get_elements_by_tag_name(root, "*")
                .into_iter()
                .find(|&candidate| {
                    page.namespace(candidate).is_some_and(|ns| ns.is_html())
                        && page
                            .local_name(candidate)
                            .is_some_and(|name| str::eq_ignore_ascii_case(name, "form"))
                        && page.get_root_node(candidate) == owner_root
                        && page
                            .get_attribute(candidate, &LocalName::from("id"))
                            .is_some_and(|(_, value)| value == id.as_str())
                })
        });
    }
    let mut cur = parent_of(vm, node);
    while let Some(n) = cur {
        if element_tag(vm, n) == "form" {
            return Some(n);
        }
        cur = parent_of(vm, n);
    }
    None
}

fn tree_root(page: &WavePage, node: NodeId) -> NodeId {
    let mut cur = node;
    while let Some(parent) = page.parent_node(cur) {
        if page.node_type(parent) == 11 {
            return parent;
        }
        cur = parent;
    }
    cur
}

fn labelable_control(page: &WavePage, node: NodeId) -> bool {
    if page.node_type(node) != 1 {
        return false;
    }
    let tag = page
        .local_name(node)
        .map(|name| {
            let s: &str = name.as_ref();
            s.to_ascii_lowercase()
        })
        .unwrap_or_default();
    match tag.as_str() {
        "input" => !page
            .get_attribute(node, &LocalName::from("type"))
            .is_some_and(|(_, value)| value.trim().eq_ignore_ascii_case("hidden")),
        "button" | "select" | "textarea" | "meter" | "output" | "progress" => true,
        _ => false,
    }
}

fn first_labelable_descendant(page: &WavePage, parent: NodeId) -> Option<NodeId> {
    let mut stack: Vec<NodeId> = page.child_nodes(parent);
    stack.reverse();
    while let Some(node) = stack.pop() {
        if labelable_control(page, node) {
            return Some(node);
        }
        let children = page.child_nodes(node);
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    None
}

pub(super) fn label_control_for(page: &WavePage, label: NodeId) -> Option<NodeId> {
    if let Some((_, raw_for)) = page.get_attribute(label, &LocalName::from("for")) {
        let id = raw_for.trim();
        if id.is_empty() {
            return None;
        }
        let root = tree_root(page, label);
        let target = page
            .get_elements_by_tag_name(root, "*")
            .into_iter()
            .find(|&node| {
                page.get_attribute(node, &LocalName::from("id"))
                    .is_some_and(|(_, value)| value == id)
            })?;
        if target == label || !labelable_control(page, target) {
            return None;
        }
        return Some(target);
    }
    first_labelable_descendant(page, label)
}

pub(super) fn labels_for(_vm: &mut Vm, node: NodeId) -> Vec<NodeId> {
    with_state(|s| {
        let page = &s.page;
        let root = tree_root(page, node);
        page.get_elements_by_tag_name(root, "label")
            .into_iter()
            .filter(|&label| label_control_for(page, label) == Some(node))
            .collect()
    })
}

fn utf16_len(text: &str) -> usize {
    if text.is_ascii() {
        text.len()
    } else {
        text.encode_utf16().count()
    }
}

pub(crate) fn byte_to_utf16(text: &str, byte: usize) -> usize {
    let mut end = byte.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    utf16_len(&text[..end])
}

fn utf16_to_byte(text: &str, unit: usize) -> usize {
    let mut seen = 0usize;
    for (byte, ch) in text.char_indices() {
        if seen >= unit {
            return byte;
        }
        seen += ch.len_utf16();
    }
    text.len()
}

/// Set the selection of a text control from UTF-16 offsets, as the DOM reports them.
pub(crate) fn set_text_input_selection_utf16(
    page: &mut WavePage,
    node: NodeId,
    anchor: usize,
    caret: usize,
) -> bool {
    let _ = page.doc.ensure_form_control_state(node);
    let value = page.input_value(node);
    let (anchor_byte, caret_byte) = (utf16_to_byte(&value, anchor), utf16_to_byte(&value, caret));
    let is_raw =
        byte_to_utf16(&value, anchor_byte) != anchor || byte_to_utf16(&value, caret_byte) != caret;
    page.text_selection_raw = is_raw.then_some((node, anchor, caret, anchor_byte, caret_byte));
    page.doc
        .set_text_input_selection(node, anchor_byte, caret_byte)
}

fn input_type_supports_selection(ty: &str) -> bool {
    matches!(ty, "text" | "search" | "url" | "tel" | "password")
}

fn node_supports_selection(vm: &Vm, node: NodeId) -> bool {
    match element_tag(vm, node).as_str() {
        "textarea" => true,
        "input" => input_type_supports_selection(input_type_kind(vm, node)),
        _ => false,
    }
}

fn field_utf16_len(vm: &Vm, node: NodeId) -> usize {
    utf16_len(&control_value(vm, node))
}

pub(super) fn input_selection(vm: &Vm, node: NodeId) -> Option<(usize, usize)> {
    if !node_supports_selection(vm, node) {
        return None;
    }
    let value = control_value(vm, node);
    let len = utf16_len(&value);
    let (stored, raw) = with_state(|s| {
        let stored = match s.page.doc.form_control_state(node) {
            Some(
                FormControlState::TextInput { selection, .. }
                | FormControlState::TextArea { selection, .. },
            ) => Some(*selection),
            _ => None,
        };
        let raw = s
            .page
            .text_selection_raw
            .filter(|&(at, _, _, a, b)| at == node && stored == Some((a, b)));
        (stored, raw)
    });
    let (a, b) = match raw {
        Some((_, a, b, _, _)) => (a, b),
        None => stored
            .map(|(a, b)| (byte_to_utf16(&value, a), byte_to_utf16(&value, b)))
            .unwrap_or((0, 0)),
    };
    Some((a.min(len), b.min(len)))
}

fn call_native_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
    args: &[Value],
) -> Option<Value> {
    let atom = vm.intern(name);
    let native = vm
        .natives
        .iter()
        .copied()
        .find(|native| native.name == atom)?;
    native.invoke(vm, host, obj, args).ok()
}

fn sync_document_selection(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let value = control_value(vm, node);
    let (a, b) = input_selection(vm, node).unwrap_or((0, 0));
    let units: Vec<u16> = value.encode_utf16().collect();
    let end = a.max(b).min(units.len());
    let start = a.min(b).min(end);
    let text = String::from_utf16_lossy(&units[start..end]);
    let text_node = with_state_mut(|s| s.page.create_text_node(&text));
    let node_val = with_state_mut(|s| s.wrap_node(vm, text_node));
    let len = text.encode_utf16().count() as i32;
    let range = crate::web_apis::create_range(vm, host);
    let _ = call_native_method(vm, host, range, "setStart", &[node_val, Value::from_i32(0)]);
    let _ = call_native_method(vm, host, range, "setEnd", &[node_val, Value::from_i32(len)]);
    let selection = crate::web_apis::get_selection(vm, host);
    let _ = call_native_method(vm, host, selection, "removeAllRanges", &[]);
    let _ = call_native_method(vm, host, selection, "addRange", &[range]);
}

const PENDING_SELECT_KEY: &str = "__ks_pending_select_events";

fn pending_select_array(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    let atom = vm.intern(PENDING_SELECT_KEY);
    if let Some(binding) = vm.global_binding(atom)
        && binding.value.is_object()
    {
        return binding.value;
    }
    let arr = make_js_array(vm, host, &[], None);
    vm.declare_global(atom, arr, true);
    arr
}

fn flush_select_events(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let pending = pending_select_array(vm, host);
    let empty = make_js_array(vm, host, &[], None);
    let key = vm.intern(PENDING_SELECT_KEY);
    vm.declare_global(key, empty, true);
    let mut nodes = Vec::new();
    let mut index = 0i32;
    loop {
        let Ok(value) = wind::vm::get_element(vm, host, pending, Value::from_i32(index)) else {
            break;
        };
        if value.is_undefined() {
            break;
        }
        index += 1;
        let Some(node) = WaveWindState::unwrap_node(vm, value) else {
            continue;
        };
        let current = with_state(|s| {
            s.page.doc.links(node).is_some()
                && s.reflectors
                    .get(node)
                    .is_some_and(|obj| Value::from_object(obj) == value)
        });
        if current {
            nodes.push(node);
        }
    }
    for node in nodes {
        let _ = dispatch_simple_event(vm, host, node, "select", true, false);
    }
    Ok(Value::UNDEFINED)
}

fn schedule_select_event(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let wrapped = wrap_node(vm, node);
    let pending = pending_select_array(vm, host);
    let mut index = 0i32;
    let mut present = false;
    loop {
        let Ok(value) = wind::vm::get_element(vm, host, pending, Value::from_i32(index)) else {
            break;
        };
        if value.is_undefined() {
            break;
        }
        if value == wrapped {
            present = true;
            break;
        }
        index += 1;
    }
    if !present {
        let _ = wind::vm::set_element(vm, host, pending, Value::from_i32(index), wrapped, false);
    }
    let resolved = super::helpers::resolved_promise(vm, host, Value::UNDEFINED);
    if !resolved.is_object() {
        return;
    }
    let Ok(then) = get_prop(vm, host, resolved, "then") else {
        return;
    };
    if !wind::vm::is_callable(vm, then) {
        return;
    }
    let atom = vm.intern("__ks_flush_select_events");
    let flush = vm.register_native(atom, flush_select_events);
    let _ = vm.call_value(then, resolved, &[flush], host);
}

fn set_selection_pair(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    start: usize,
    end: usize,
    direction: &str,
) {
    let before = input_selection(vm, node);
    let before_dir = selection_direction_string(vm, host, node);
    let len = field_utf16_len(vm, node);
    let start = start.min(len);
    let end = end.min(len);
    let (start, end) = if end <= start {
        (end, end)
    } else {
        (start, end)
    };
    let (anchor, caret) = if direction == "backward" {
        (end, start)
    } else {
        (start, end)
    };
    with_state_mut(|s| {
        set_text_input_selection_utf16(&mut s.page, node, anchor, caret);
    });
    set_selection_direction(vm, host, node, direction);
    sync_document_selection(vm, host, node);
    let after = input_selection(vm, node);
    let after_dir = selection_direction_string(vm, host, node);
    if before != after || before_dir != after_dir {
        schedule_select_event(vm, host, node);
    }
}

pub(super) fn control_custom_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
) -> String {
    let value = wrap_node(vm, node);
    match get_internal(vm, host, value, "__ks_custom_validity") {
        Some(v) if !v.is_undefined() => str_of(vm, host, v),
        _ => String::new(),
    }
}

pub(super) fn set_control_custom_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    message: &str,
) {
    let value = wrap_node(vm, node);
    let normalized = normalize_newlines(message);
    let msg_val = str_value(vm, &normalized);
    set_internal(vm, host, value, "__ks_custom_validity", msg_val);
}

fn normalize_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    out
}

fn strip_line_breaks(text: &str) -> String {
    text.chars()
        .filter(|&ch| ch != '\r' && ch != '\n')
        .collect()
}

fn trim_ascii_whitespace(text: &str) -> &str {
    text.trim_matches(|ch: char| ch.is_ascii_whitespace())
}

pub(super) fn number_to_string_value(n: f64) -> String {
    if !n.is_finite() {
        return String::new();
    }
    wind::builtins::number_ops::number_to_string(n, 10)
}

pub(super) fn control_value(_vm: &Vm, node: NodeId) -> String {
    let is_textarea = with_state(|s| {
        s.page
            .local_name(node)
            .is_some_and(|name| str::eq_ignore_ascii_case(name, "textarea"))
    });
    with_state(|s| match s.page.doc.form_control_state(node) {
        Some(FormControlState::Range { value, .. }) => number_to_string_value(*value),
        Some(FormControlState::TextInput { value, .. }) => value.clone(),
        Some(FormControlState::TextArea {
            value, value_dirty, ..
        }) if *value_dirty => value.clone(),
        _ if is_textarea => s.page.text_content(node),
        _ => s.page.input_value(node),
    })
}

#[derive(Clone, Copy, Default)]
pub(super) struct ValidityFlags {
    value_missing: bool,
    type_mismatch: bool,
    pattern_mismatch: bool,
    too_long: bool,
    too_short: bool,
    range_underflow: bool,
    range_overflow: bool,
    step_mismatch: bool,
    bad_input: bool,
    custom_error: bool,
}

impl ValidityFlags {
    fn any(&self) -> bool {
        self.value_missing
            || self.type_mismatch
            || self.pattern_mismatch
            || self.too_long
            || self.too_short
            || self.range_underflow
            || self.range_overflow
            || self.step_mismatch
            || self.bad_input
            || self.custom_error
    }
}

fn trim_ascii_ws(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_ascii_whitespace())
}

fn in_datalist(vm: &Vm, node: NodeId) -> bool {
    let mut cur = parent_of(vm, node);
    while let Some(p) = cur {
        if element_tag(vm, p) == "datalist" {
            return true;
        }
        cur = parent_of(vm, p);
    }
    false
}

fn first_legend(vm: &Vm, fieldset: NodeId) -> Option<NodeId> {
    let mut child = first_child_of(vm, fieldset);
    while let Some(c) = child {
        if element_tag(vm, c) == "legend" {
            return Some(c);
        }
        child = next_sibling_of(vm, c);
    }
    None
}

fn fieldset_disabled(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, fieldset: NodeId) -> bool {
    let wrapped = wrap_node(vm, fieldset);
    if let Ok(value) = get_prop(vm, host, wrapped, "disabled")
        && !value.is_undefined()
    {
        return bool_of(vm, value);
    }
    attr_exists(vm, fieldset, "disabled")
        || get_internal(vm, host, wrapped, "disabled").is_some_and(|v| bool_of(vm, v))
}

fn in_disabled_fieldset(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> bool {
    let mut cur = parent_of(vm, node);
    while let Some(p) = cur {
        if element_tag(vm, p) == "fieldset" && fieldset_disabled(vm, host, p) {
            let exempt = first_legend(vm, p)
                .is_some_and(|legend| with_state(|s| s.page.contains(legend, node)));
            if !exempt {
                return true;
            }
        }
        cur = parent_of(vm, p);
    }
    false
}

pub(super) fn control_will_validate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
) -> bool {
    let tag = element_tag(vm, node);
    let type_ok = match tag.as_str() {
        "input" => !matches!(input_type_kind(vm, node), "hidden" | "button" | "reset"),
        "button" => {
            let ty = attr_string(vm, node, "type")
                .map(|t| t.trim().to_ascii_lowercase())
                .unwrap_or_else(|| "submit".to_owned());
            !matches!(ty.as_str(), "button" | "reset")
        }
        "select" | "textarea" => true,
        _ => false,
    };
    if !type_ok || attr_exists(vm, node, "disabled") {
        return false;
    }
    if matches!(tag.as_str(), "input" | "textarea") && attr_exists(vm, node, "readonly") {
        return false;
    }
    !in_datalist(vm, node) && !in_disabled_fieldset(vm, host, node)
}

fn parse_ascii_uint(s: &str, min_len: usize, max_len: usize) -> Option<u32> {
    if !(min_len..=max_len).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn parse_html_float(raw: &str) -> Option<f64> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    if bytes[i] == b'-' {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;
    let mut frac_digits = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        frac_digits = i - frac_start;
    }
    if int_digits + frac_digits == 0 {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return None;
        }
    }
    if i != bytes.len() {
        return None;
    }
    let n: f64 = raw.parse().ok()?;
    n.is_finite().then_some(n)
}

fn parse_html_float_prefix(raw: &str) -> Option<f64> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    if bytes[i] == b'-' {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - int_start;
    let mut frac_digits = 0usize;
    if i < bytes.len() && bytes[i] == b'.' {
        let frac_start = i + 1;
        let mut j = frac_start;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if int_digits == 0 && j == frac_start {
            return None;
        }
        frac_digits = j - frac_start;
        i = j;
    }
    if int_digits + frac_digits == 0 {
        return None;
    }
    let exp_pos = i;
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        let exp_start = j;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        i = if j > exp_start { j } else { exp_pos };
    }
    let n: f64 = raw[..i].parse().ok()?;
    n.is_finite().then_some(n)
}

fn parse_decimal(raw: &str) -> Option<(i128, i32)> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    let mut negative = false;
    if bytes[i] == b'-' {
        negative = true;
        i += 1;
    }
    let mut digits = String::new();
    let mut frac_digits = 0i32;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        digits.push(bytes[i] as char);
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            digits.push(bytes[i] as char);
            frac_digits += 1;
            i += 1;
        }
    }
    if digits.is_empty() {
        return None;
    }
    let mut exp = 0i32;
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        let mut exp_negative = false;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            exp_negative = bytes[i] == b'-';
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            exp = exp
                .saturating_mul(10)
                .saturating_add(i32::from(bytes[i] - b'0'));
            i += 1;
        }
        if i == exp_start {
            return None;
        }
        if exp_negative {
            exp = -exp;
        }
    }
    if i != bytes.len() {
        return None;
    }
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some((0, 0));
    }
    if trimmed.len() > 38 {
        return None;
    }
    let mut mantissa: i128 = trimmed.parse().ok()?;
    if negative {
        mantissa = -mantissa;
    }
    Some((mantissa, exp - frac_digits))
}

fn pow10_i128(exp: i32) -> Option<i128> {
    if !(0..=38).contains(&exp) {
        return None;
    }
    let mut value: i128 = 1;
    for _ in 0..exp {
        value = value.checked_mul(10)?;
    }
    Some(value)
}

fn decimal_step_mismatch(
    value_raw: &str,
    base_raw: Option<&str>,
    step_raw: Option<&str>,
) -> Option<bool> {
    let (mut vm, mut ve) = parse_decimal(value_raw)?;
    if let Some(base_raw) = base_raw
        && let Some((bm, be)) = parse_decimal(base_raw)
    {
        let e = ve.min(be);
        let vs = pow10_i128(ve - e)?;
        let bs = pow10_i128(be - e)?;
        vm = vm.checked_mul(vs)?.checked_sub(bm.checked_mul(bs)?)?;
        ve = e;
    }
    let (sm, se) = step_raw
        .and_then(parse_decimal)
        .filter(|(m, _)| *m > 0)
        .unwrap_or((1, 0));
    let k = ve - se;
    if k >= 0 {
        let numerator = vm.checked_mul(pow10_i128(k)?)?;
        Some(numerator % sm != 0)
    } else {
        let denominator = sm.checked_mul(pow10_i128(-k)?)?;
        Some(vm % denominator != 0)
    }
}

fn is_leap_year(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn parse_date_value(raw: &str) -> Option<f64> {
    let mut parts = raw.split('-');
    let ys = parts.next()?;
    let ms = parts.next()?;
    let ds = parts.next()?;
    if parts.next().is_some() || ys.len() < 4 || !ys.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i64 = ys.parse().ok()?;
    let month = parse_ascii_uint(ms, 2, 2)?;
    let day = parse_ascii_uint(ds, 2, 2)?;
    if year < 1 || !(1..=12).contains(&month) || !(1..=days_in_month(year, month)).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day) as f64)
}

fn parse_month_value(raw: &str) -> Option<f64> {
    let (ys, ms) = raw.split_once('-')?;
    if ms.contains('-') || ys.len() < 4 || !ys.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i64 = ys.parse().ok()?;
    let month = parse_ascii_uint(ms, 2, 2)?;
    if year < 1 || !(1..=12).contains(&month) {
        return None;
    }
    Some(((year - 1970) * 12 + i64::from(month - 1)) as f64)
}

fn weeks_in_year(year: i64) -> u32 {
    let jan1 = days_from_civil(year, 1, 1);
    let weekday = (jan1 + 3).rem_euclid(7);
    if weekday == 3 || (weekday == 2 && is_leap_year(year)) {
        53
    } else {
        52
    }
}

fn parse_week_ms(raw: &str) -> Option<f64> {
    let (ys, ws) = raw.split_once("-W")?;
    if ys.len() < 4 || !ys.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i64 = ys.parse().ok()?;
    let week = parse_ascii_uint(ws, 2, 2)?;
    if year < 1 || !(1..=weeks_in_year(year)).contains(&week) {
        return None;
    }
    let jan4 = days_from_civil(year, 1, 4);
    let weekday = (jan4 + 3).rem_euclid(7);
    let monday_w1 = jan4 - weekday;
    let day = monday_w1 + i64::from(week - 1) * 7;
    Some(day as f64 * MS_PER_DAY)
}

fn parse_time_value(raw: &str) -> Option<f64> {
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    let hour = parse_ascii_uint(parts[0], 2, 2)?;
    let minute = parse_ascii_uint(parts[1], 2, 2)?;
    if hour > 23 || minute > 59 {
        return None;
    }
    let mut seconds = f64::from(hour * 3600 + minute * 60);
    if parts.len() == 3 {
        let sec_part = parts[2];
        let (sec, frac) = match sec_part.split_once('.') {
            Some((s, f)) => (s, Some(f)),
            None => (sec_part, None),
        };
        let s = parse_ascii_uint(sec, 2, 2)?;
        if s > 59 {
            return None;
        }
        seconds += f64::from(s);
        if let Some(f) = frac {
            if f.is_empty() || f.len() > 3 || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let digits: u32 = f.parse().ok()?;
            seconds += f64::from(digits) / 10f64.powi(f.len() as i32);
        }
    }
    Some(seconds)
}

const MS_PER_DAY: f64 = 86_400_000.0;

fn parse_datetime_local_value(raw: &str) -> Option<f64> {
    let idx = raw.find(['T', ' '])?;
    let date_part = &raw[..idx];
    let time_part = &raw[idx + 1..];
    let days = parse_date_value(date_part)?;
    let secs = parse_time_value(time_part)?;
    Some(days * MS_PER_DAY + secs * 1000.0)
}

/// Parses an input value into the units returned by `valueAsNumber`.
fn parse_input_value_for_type(ty: &str, raw: &str) -> Option<f64> {
    match ty {
        "number" | "range" => parse_html_float(raw),
        "date" => parse_date_value(raw).map(|days| days * MS_PER_DAY),
        "month" => parse_month_value(raw),
        "week" => parse_week_ms(raw),
        "time" => parse_time_value(raw).map(|secs| secs * 1000.0),
        "datetime-local" => parse_datetime_local_value(raw),
        _ => None,
    }
}

fn days_to_civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    (year, month as u32, day as u32)
}

fn format_date_days(days: i64) -> Option<String> {
    let (year, month, day) = days_to_civil(days);
    if !(1..=275760).contains(&year) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

fn format_time_ms(ms: f64) -> String {
    let rem = ms.rem_euclid(MS_PER_DAY).round() as i64 % 86_400_000;
    let total_ms = rem;
    let hours = total_ms / 3_600_000;
    let minutes = (total_ms / 60_000) % 60;
    let seconds = (total_ms / 1000) % 60;
    let millis = total_ms % 1000;
    if seconds == 0 && millis == 0 {
        return format!("{hours:02}:{minutes:02}");
    }
    if millis == 0 {
        return format!("{hours:02}:{minutes:02}:{seconds:02}");
    }
    let frac = format!("{millis:03}");
    let frac = frac.trim_end_matches('0');
    format!("{hours:02}:{minutes:02}:{seconds:02}.{frac}")
}

fn format_date_time_ms(ms: f64) -> String {
    let days = (ms / MS_PER_DAY).floor() as i64;
    let Some(date) = format_date_days(days) else {
        return String::new();
    };
    let rem = ms - days as f64 * MS_PER_DAY;
    format!("{date}T{}", format_time_ms(rem))
}

fn format_month_months(months: f64) -> String {
    let total = months.trunc() as i64;
    let year = 1970 + total.div_euclid(12);
    if !(1..=275760).contains(&year) {
        return String::new();
    }
    let month = total.rem_euclid(12) + 1;
    format!("{year:04}-{month:02}")
}

fn format_week_ms(ms: f64) -> String {
    let day = (ms / MS_PER_DAY).floor() as i64;
    let weekday = (day + 3).rem_euclid(7);
    let thursday = day - weekday + 3;
    let (year, _, _) = days_to_civil(thursday);
    if !(1..=275760).contains(&year) {
        return String::new();
    }
    let jan1 = days_from_civil(year, 1, 1);
    let week = ((thursday - jan1).div_euclid(7) + 1) as u32;
    if week == 0 || week > weeks_in_year(year) {
        return String::new();
    }
    format!("{year:04}-W{week:02}")
}

fn format_value_for_type(ty: &str, value: f64) -> String {
    match ty {
        "number" | "range" => number_to_string_value(value),
        "date" => {
            let days = (value / MS_PER_DAY).floor() as i64;
            format_date_days(days).unwrap_or_default()
        }
        "month" => format_month_months(value),
        "week" => format_week_ms(value),
        "time" => format_time_ms(value),
        "datetime-local" => format_date_time_ms(value),
        _ => String::new(),
    }
}

fn type_step_scale(ty: &str) -> f64 {
    match ty {
        "date" => MS_PER_DAY,
        "week" => 7.0 * MS_PER_DAY,
        "time" | "datetime-local" => 1000.0,
        _ => 1.0,
    }
}

fn default_step_size(ty: &str) -> f64 {
    match ty {
        "time" | "datetime-local" => 60.0,
        _ => 1.0,
    }
}

fn is_valid_floating_point_number(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    if bytes[i] == b'-' {
        i += 1;
    }
    let mut digits = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == frac_start {
            return false;
        }
        digits += i - frac_start;
    }
    if digits == 0 {
        return false;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == bytes.len() && raw.parse::<f64>().is_ok_and(f64::is_finite)
}

fn sanitize_color(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let valid =
        bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit);
    if valid {
        raw.to_ascii_lowercase()
    } else {
        "#000000".to_owned()
    }
}

fn sanitize_input_value(ty: &str, raw: &str) -> Option<String> {
    match ty {
        "color" => Some(sanitize_color(raw)),
        "number" => Some(if is_valid_floating_point_number(raw) {
            raw.to_owned()
        } else {
            String::new()
        }),
        "date" | "month" | "week" | "time" | "datetime-local" => {
            Some(if parse_input_value_for_type(ty, raw).is_some() {
                raw.to_owned()
            } else {
                String::new()
            })
        }
        _ => None,
    }
}

fn apply_color_input_state(doc: &mut Document, node: NodeId, value: &str, len: usize) {
    if let Some(FormControlState::TextInput {
        value: live,
        selection,
        value_dirty,
        ..
    }) = doc.ensure_form_control_state(node)
    {
        *live = value.to_owned();
        *selection = (len, len);
        *value_dirty = true;
    }
}

fn sanitize_value_for_type(vm: &mut Vm, node: NodeId, ty: &str, value: String) -> String {
    match ty {
        "text" | "search" | "tel" | "password" => strip_line_breaks(&value),
        "url" => trim_ascii_whitespace(&strip_line_breaks(&value)).to_owned(),
        "email" => {
            let stripped = strip_line_breaks(&value);
            if attr_exists(vm, node, "multiple") {
                stripped
                    .split(',')
                    .map(trim_ascii_whitespace)
                    .collect::<Vec<_>>()
                    .join(",")
            } else {
                trim_ascii_whitespace(&stripped).to_owned()
            }
        }
        "color" | "number" | "date" | "month" | "week" | "time" | "datetime-local" => {
            sanitize_input_value(ty, &value).unwrap_or(value)
        }
        _ => value,
    }
}

fn range_number(vm: &Vm, node: NodeId, attr: &str, fallback: f64) -> f64 {
    attr_string(vm, node, attr)
        .and_then(|raw| parse_html_float(&raw))
        .unwrap_or(fallback)
}

fn sanitize_range_number_f64(vm: &Vm, node: NodeId, raw: Option<&str>, fallback: f64) -> f64 {
    let min = range_number(vm, node, "min", 0.0);
    let max = range_number(vm, node, "max", 100.0).max(min);
    let mut value = raw
        .and_then(parse_html_float)
        .unwrap_or(fallback)
        .clamp(min, max);
    let step_attr = attr_string(vm, node, "step");
    let step_any = step_attr
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("any"));
    if !step_any {
        let step = range_number(vm, node, "step", 1.0);
        let step = if step > 0.0 { step } else { 1.0 };
        value = (min + ((value - min) / step).round() * step).clamp(min, max);
        let digits = decimal_places(step_attr.as_deref().unwrap_or(""))
            .max(decimal_places(
                &attr_string(vm, node, "min").unwrap_or_default(),
            ))
            .max(decimal_places(
                &attr_string(vm, node, "max").unwrap_or_default(),
            ));
        if digits > 0 && digits <= 12 {
            let scale = 10f64.powi(digits);
            value = (value * scale).round() / scale;
        }
    }
    value
}

fn decimal_places(raw: &str) -> i32 {
    let text = raw.trim();
    let Some((_, frac)) = text.split_once('.') else {
        return 0;
    };
    frac.chars().take_while(|ch| ch.is_ascii_digit()).count() as i32
}

fn sanitize_range_number(vm: &Vm, node: NodeId, raw: &str) -> f64 {
    let min = range_number(vm, node, "min", 0.0);
    let max = range_number(vm, node, "max", 100.0).max(min);
    sanitize_range_number_f64(vm, node, Some(raw), (min + max) / 2.0)
}

fn range_current_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> f64 {
    let min = range_number(vm, node, "min", 0.0);
    let max = range_number(vm, node, "max", 100.0).max(min);
    let fallback = (min + max) / 2.0;
    let wrapped = wrap_node(vm, node);
    let was_set =
        get_internal(vm, host, wrapped, "__ks_range_set").is_some_and(|value| bool_of(vm, value));
    let state_value = if was_set {
        with_state(|s| match s.page.doc.form_control_state(node) {
            Some(FormControlState::Range { value, .. }) => Some(format!("{value}")),
            _ => None,
        })
    } else {
        None
    };
    let raw = state_value.or_else(|| attr_string(vm, node, "value"));
    sanitize_range_number_f64(vm, node, raw.as_deref(), fallback)
}

fn is_valid_email(s: &str) -> bool {
    if s.is_empty() || s.chars().any(char::is_whitespace) {
        return false;
    }
    let mut parts = s.split('@');
    let (Some(local), Some(domain)) = (parts.next(), parts.next()) else {
        return false;
    };
    if parts.next().is_some() || local.is_empty() || domain.is_empty() {
        return false;
    }
    if local.starts_with('.') || local.ends_with('.') || local.contains("..") {
        return false;
    }
    domain.split('.').all(|label| !label.is_empty())
}

fn email_mismatch(vm: &Vm, node: NodeId, raw: &str) -> bool {
    let trimmed = trim_ascii_ws(raw);
    if trimmed.is_empty() {
        return false;
    }
    if attr_exists(vm, node, "multiple") {
        trimmed
            .split(',')
            .any(|part| !is_valid_email(trim_ascii_ws(part)))
    } else {
        !is_valid_email(trimmed)
    }
}

thread_local! {
    static REGEX_CACHE: RefCell<RegExpCache> = RefCell::new(RegExpCache::new());
}

fn js_regex_matches(vm: &mut Vm, pattern: &str, value: &str) -> Option<bool> {
    let flags = parse_regexp_flags("v").ok()?;
    let pattern_units: Vec<u16> = pattern.encode_utf16().collect();
    REGEX_CACHE.with(|cache| cache.borrow_mut().compile(&pattern_units, flags).ok())?;
    let anchored = format!("^(?:{pattern})$");
    let anchored_units: Vec<u16> = anchored.encode_utf16().collect();
    let compiled =
        REGEX_CACHE.with(|cache| cache.borrow_mut().compile(&anchored_units, flags).ok())?;
    let sid = intern_js_str(vm, value).as_string()?;
    Some(compiled.exec_heap(&mut vm.heap, sid, 0).is_some())
}

fn pattern_mismatch(vm: &mut Vm, node: NodeId, ty: &str, raw: &str) -> bool {
    if !matches!(ty, "text" | "search" | "tel" | "url" | "email" | "password") {
        return false;
    }
    if raw.is_empty() {
        return false;
    }
    let Some(pattern) = attr_string(vm, node, "pattern") else {
        return false;
    };
    if pattern.is_empty() {
        return false;
    }
    if ty == "email" && attr_exists(vm, node, "multiple") {
        return raw
            .split(',')
            .any(|part| js_regex_matches(vm, &pattern, part) == Some(false));
    }
    js_regex_matches(vm, &pattern, raw) == Some(false)
}

fn input_range_step_flags(
    vm: &mut Vm,
    node: NodeId,
    ty: &str,
    raw: &str,
    flags: &mut ValidityFlags,
) {
    let Some(value) = parse_input_value_for_type(ty, raw) else {
        return;
    };
    let min = attr_string(vm, node, "min").and_then(|s| parse_input_value_for_type(ty, &s));
    let max = attr_string(vm, node, "max").and_then(|s| parse_input_value_for_type(ty, &s));
    if ty == "time"
        && let (Some(min_value), Some(max_value)) = (min, max)
        && min_value > max_value
    {
        let outside = value > max_value && value < min_value;
        flags.range_underflow = outside;
        flags.range_overflow = outside;
    } else {
        if let Some(min) = min
            && value < min
        {
            flags.range_underflow = true;
        }
        if let Some(max) = max
            && value > max
        {
            flags.range_overflow = true;
        }
    }
    let step_attr = attr_string(vm, node, "step");
    if step_attr
        .as_deref()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("any"))
    {
        return;
    }
    if ty == "number" || ty == "range" {
        let base = attr_string(vm, node, "min")
            .filter(|s| parse_decimal(s).is_some())
            .or_else(|| attr_string(vm, node, "value").filter(|s| parse_decimal(s).is_some()));
        if let Some(mismatch) = decimal_step_mismatch(raw, base.as_deref(), step_attr.as_deref()) {
            flags.step_mismatch = mismatch;
        }
        return;
    }
    let step_steps = match step_attr {
        Some(s) => parse_html_float(trim_ascii_whitespace(&s))
            .filter(|n| *n > 0.0)
            .unwrap_or_else(|| default_step_size(ty)),
        None => default_step_size(ty),
    };
    let step = step_steps * type_step_scale(ty);
    let base = min
        .or_else(|| attr_string(vm, node, "value").and_then(|s| parse_input_value_for_type(ty, &s)))
        .unwrap_or_else(|| default_step_base(ty));
    let ratio = (value - base) / step;
    if (ratio - ratio.round()).abs() > 1e-5 {
        flags.step_mismatch = true;
    }
}

fn default_step_base(ty: &str) -> f64 {
    match ty {
        "week" => {
            let jan4 = days_from_civil(1970, 1, 4);
            let weekday = (jan4 + 3).rem_euclid(7);
            (jan4 - weekday) as f64 * MS_PER_DAY
        }
        _ => 0.0,
    }
}

fn radio_group_candidates(
    vm: &mut Vm,
    node: NodeId,
    name: &str,
    form: Option<NodeId>,
) -> Vec<NodeId> {
    let mut candidates = if let Some(form) = form {
        form_controls(vm, form)
    } else {
        let root = with_state(|s| tree_root(&s.page, node));
        let (all, forms) = with_state(|s| {
            let all = s.page.get_elements_by_tag_name(root, "*");
            let forms = first_forms_by_id(&s.page, &all);
            (all, forms)
        });
        all.into_iter()
            .filter(|&c| listed_form_element(vm, c) && form_owner_of(vm, c, &forms).is_none())
            .collect()
    };
    candidates.retain(|&c| {
        element_tag(vm, c) == "input"
            && input_type_kind(vm, c) == "radio"
            && attr_string(vm, c, "name").as_deref() == Some(name)
    });
    if !candidates.contains(&node) {
        candidates.insert(0, node);
    }
    candidates
}

fn radio_group_missing(vm: &mut Vm, node: NodeId) -> bool {
    let Some(name) = attr_string(vm, node, "name") else {
        return false;
    };
    if name.is_empty() {
        return false;
    }
    let form = nearest_form(vm, node);
    let inputs = radio_group_candidates(vm, node, &name, form);
    let mut any_required = false;
    let mut any_checked = false;
    for candidate in inputs {
        any_required |= attr_exists(vm, candidate, "required");
        any_checked |= with_state(|s| s.page.input_checked(candidate));
    }
    any_required && !any_checked
}

fn select_value_missing(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> bool {
    if !attr_exists(vm, node, "required") {
        return false;
    }
    let options = super::select::select_options(vm, node);
    if options.is_empty() {
        return true;
    }
    let index = select_selected_index_model(vm, host, node);
    if index < 0 || (index as usize) >= options.len() {
        return true;
    }
    super::select::option_value_string(vm, options[index as usize]).is_empty()
}

fn parse_non_negative_length(raw: Option<String>) -> Option<usize> {
    let raw = raw?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    trimmed.parse::<usize>().ok()
}

fn apply_length_validity(vm: &mut Vm, node: NodeId, value: &str, flags: &mut ValidityFlags) {
    if value.is_empty() {
        return;
    }
    let min = parse_non_negative_length(attr_string(vm, node, "minlength"));
    let max = parse_non_negative_length(attr_string(vm, node, "maxlength"));
    let len = utf16_len(value);
    if min.is_some_and(|min| len < min) {
        flags.too_short = true;
    }
    if max.is_some_and(|max| len > max) {
        flags.too_long = true;
    }
}

fn input_validity_flags(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> ValidityFlags {
    let mut flags = ValidityFlags {
        custom_error: !control_custom_validity(vm, host, node).is_empty(),
        ..Default::default()
    };
    let ty = input_type_kind(vm, node);
    match ty {
        "checkbox" => {
            let required = attr_exists(vm, node, "required");
            flags.value_missing = required && !with_state(|s| s.page.input_checked(node));
        }
        "radio" => {
            flags.value_missing = radio_group_missing(vm, node);
        }
        "file" => {
            flags.value_missing = attr_exists(vm, node, "required");
        }
        _ => {
            let raw = control_value(vm, node);
            let parsed = parse_input_value_for_type(ty, &raw);
            let effective_empty = if matches!(
                ty,
                "number" | "date" | "month" | "week" | "time" | "datetime-local"
            ) {
                parsed.is_none()
            } else {
                raw.is_empty()
            };
            let immutable = attr_exists(vm, node, "disabled") || attr_exists(vm, node, "readonly");
            flags.value_missing =
                attr_exists(vm, node, "required") && !immutable && effective_empty;
            if !trim_ascii_ws(&raw).is_empty() {
                match ty {
                    "email" => flags.type_mismatch = email_mismatch(vm, node, &raw),
                    "url" => flags.type_mismatch = url::Url::parse(trim_ascii_ws(&raw)).is_err(),
                    _ => {}
                }
            }
            flags.pattern_mismatch = pattern_mismatch(vm, node, ty, &raw);
            input_range_step_flags(vm, node, ty, &raw, &mut flags);
            if matches!(ty, "text" | "search" | "url" | "tel" | "email" | "password") {
                apply_length_validity(vm, node, &raw, &mut flags);
            }
        }
    }
    let pattern_invalid = flags.pattern_mismatch;
    with_state_mut(|s| {
        s.page
            .doc
            .set_control_pattern_invalid(node, pattern_invalid);
    });
    flags
}

pub(super) fn control_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
) -> ValidityFlags {
    let custom_error = !control_custom_validity(vm, host, node).is_empty();
    let tag = element_tag(vm, node);
    match tag.as_str() {
        "input" => input_validity_flags(vm, host, node),
        "textarea" => {
            let value = control_value(vm, node);
            let mut flags = ValidityFlags {
                custom_error,
                value_missing: attr_exists(vm, node, "required")
                    && !attr_exists(vm, node, "disabled")
                    && !attr_exists(vm, node, "readonly")
                    && value.is_empty(),
                ..Default::default()
            };
            apply_length_validity(vm, node, &value, &mut flags);
            flags
        }
        "select" => ValidityFlags {
            custom_error,
            value_missing: select_value_missing(vm, host, node),
            ..Default::default()
        },
        _ => ValidityFlags {
            custom_error,
            ..Default::default()
        },
    }
}

pub(super) fn control_check_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
) -> bool {
    if !control_will_validate(vm, host, node) {
        return true;
    }
    if !control_validity(vm, host, node).any() {
        return true;
    }
    let _ = dispatch_simple_event(vm, host, node, "invalid", false, true);
    false
}

pub(super) fn form_validate(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, form: NodeId) -> bool {
    let controls = form_controls(vm, form);
    let mut all_valid = true;
    for control in controls {
        if !control_will_validate(vm, host, control) {
            continue;
        }
        if !control_validity(vm, host, control).any() {
            continue;
        }
        all_valid = false;
        let _ = dispatch_simple_event(vm, host, control, "invalid", false, true);
    }
    all_valid
}

pub(super) fn control_will_validate_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ok = control_will_validate(vm, host, node);
    Ok(if ok { Value::TRUE } else { Value::FALSE })
}

pub(super) fn control_validity_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let flags = control_validity(vm, host, node);
    let entries = [
        (
            "valueMissing",
            if flags.value_missing {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ),
        (
            "typeMismatch",
            if flags.type_mismatch {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ),
        (
            "patternMismatch",
            if flags.pattern_mismatch {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ),
        (
            "tooLong",
            if flags.too_long {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ),
        (
            "tooShort",
            if flags.too_short {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ),
        (
            "rangeUnderflow",
            if flags.range_underflow {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ),
        (
            "rangeOverflow",
            if flags.range_overflow {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ),
        (
            "stepMismatch",
            if flags.step_mismatch {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ),
        (
            "badInput",
            if flags.bad_input {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ),
        (
            "customError",
            if flags.custom_error {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ),
        (
            "valid",
            if flags.any() {
                Value::FALSE
            } else {
                Value::TRUE
            },
        ),
    ];
    let proto = hidden_proto(vm, "__ks_validity_state_proto");
    Ok(make_plain_object_with_proto(vm, host, proto, &entries))
}

pub(super) fn control_validation_message_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if !control_will_validate(vm, host, node) {
        return Ok(str_value(vm, ""));
    }
    let custom = control_custom_validity(vm, host, node);
    if !custom.is_empty() {
        return Ok(str_value(vm, &custom));
    }
    let flags = control_validity(vm, host, node);
    let message = if flags.value_missing {
        "Please fill out this field."
    } else if flags.type_mismatch {
        "Please enter a valid value."
    } else if flags.pattern_mismatch {
        "Please match the requested format."
    } else if flags.range_underflow
        || flags.range_overflow
        || flags.step_mismatch
        || flags.too_long
        || flags.too_short
        || flags.bad_input
    {
        "Please enter a valid value."
    } else {
        ""
    };
    Ok(str_value(vm, message))
}

fn listed_form_element(vm: &Vm, node: NodeId) -> bool {
    let tag = element_tag(vm, node);
    matches!(
        tag.as_str(),
        "button" | "fieldset" | "input" | "object" | "output" | "select" | "textarea"
    )
}

fn first_forms_by_id(page: &WavePage, all: &[NodeId]) -> HashMap<String, NodeId> {
    let mut forms = HashMap::new();
    for &node in all {
        let is_form = page.namespace(node).is_some_and(|ns| ns.is_html())
            && page
                .local_name(node)
                .is_some_and(|name| str::eq_ignore_ascii_case(name, "form"));
        if is_form && let Some((_, id)) = page.get_attribute(node, &LocalName::from("id")) {
            forms.entry(id.to_owned()).or_insert(node);
        }
    }
    forms
}

fn form_owner_of(vm: &mut Vm, node: NodeId, forms: &HashMap<String, NodeId>) -> Option<NodeId> {
    if let Some(id) = attr_string(vm, node, "form") {
        if id.is_empty() {
            return None;
        }
        return forms.get(&id).copied();
    }
    let mut cur = parent_of(vm, node);
    while let Some(n) = cur {
        if element_tag(vm, n) == "form" {
            return Some(n);
        }
        cur = parent_of(vm, n);
    }
    None
}

pub(super) fn form_controls(vm: &mut Vm, form: NodeId) -> Vec<NodeId> {
    let (all, form_root, forms) = with_state(|s| {
        let root = tree_root(&s.page, form);
        let all = s.page.get_elements_by_tag_name(root, "*");
        let forms = first_forms_by_id(&s.page, &all);
        (all, s.page.get_root_node(form), forms)
    });
    all.into_iter()
        .filter(|&node| {
            listed_form_element(vm, node)
                && with_state(|s| s.page.get_root_node(node) == form_root)
                && form_owner_of(vm, node, &forms) == Some(form)
        })
        .collect()
}

fn fieldset_controls(vm: &mut Vm, fieldset: NodeId) -> Vec<NodeId> {
    let all = with_state(|s| s.page.get_elements_by_tag_name(fieldset, "*"));
    all.into_iter()
        .filter(|&node| listed_form_element(vm, node))
        .collect()
}

// ---------------------------------------------------------------------------
// HTMLInputElement / HTMLTextAreaElement / HTMLSelectElement / HTMLOptionElement
// ---------------------------------------------------------------------------

fn file_input_first_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> String {
    let Some(list) = get_internal(vm, host, this, "__ks_input_files") else {
        return String::new();
    };
    let Ok(first) = get_prop(vm, host, list, "0") else {
        return String::new();
    };
    if !first.is_object() {
        return String::new();
    }
    match get_prop(vm, host, first, "name") {
        Ok(name) if !name.is_undefined() => str_of(vm, host, name),
        _ => String::new(),
    }
}

fn empty_filelist_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    let proto = global_proto(vm, host, "FileList");
    let files = make_js_array(vm, host, &[], None);
    let obj = make_plain_object_with_proto(vm, host, proto, &[("length", Value::from_u32(0))]);
    set_internal(vm, host, obj, "__ks_files", files);
    obj
}

fn set_empty_input_files(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) {
    let empty = empty_filelist_value(vm, host);
    set_internal(vm, host, this, "__ks_input_files", empty);
}

pub(super) fn input_files_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if input_type_kind(vm, node) != "file" {
        return Ok(Value::NULL);
    }
    if let Some(existing) = get_internal(vm, host, this, "__ks_input_files") {
        return Ok(existing);
    }
    let empty = empty_filelist_value(vm, host);
    set_internal(vm, host, this, "__ks_input_files", empty);
    Ok(empty)
}

fn value_is_filelist(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> bool {
    let Some(proto) = global_proto(vm, host, "FileList") else {
        return true;
    };
    let Some(obj) = value.as_object() else {
        return false;
    };
    let mut cur = Some(obj);
    while let Some(id) = cur {
        if id == proto {
            return true;
        }
        cur = vm.heap.header(id).proto;
    }
    false
}

pub(super) fn input_files_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if input_type_kind(vm, node) != "file" {
        return Ok(Value::UNDEFINED);
    }
    let value = arg(args, 0);
    if value.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    if !value_is_filelist(vm, host, value) {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "The provided value is not a FileList.",
        ));
    }
    set_internal(vm, host, this, "__ks_input_files", value);
    Ok(Value::UNDEFINED)
}

fn input_value_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> String {
    let ty = input_type_kind(vm, node);
    match ty {
        "range" => number_to_string_value(range_current_value(vm, host, node)),
        "hidden" | "button" | "submit" | "image" | "reset" => {
            attr_string(vm, node, "value").unwrap_or_default()
        }
        "checkbox" | "radio" => attr_string(vm, node, "value").unwrap_or_else(|| "on".to_owned()),
        "file" => String::new(),
        _ => {
            let raw = control_value(vm, node);
            sanitize_value_for_type(vm, node, ty, raw)
        }
    }
}

fn set_selection_direction(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId, dir: &str) {
    let value = wrap_node(vm, node);
    let dir_value = str_value(vm, dir);
    set_internal(vm, host, value, "__ks_sel_dir", dir_value);
}

fn selection_direction_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> String {
    let value = wrap_node(vm, node);
    get_internal(vm, host, value, "__ks_sel_dir")
        .map(|v| str_of(vm, host, v))
        .unwrap_or_else(|| "none".to_owned())
}

pub(super) fn input_value_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = input_type_kind(vm, node);
    if ty == "file" {
        let name = file_input_first_name(vm, host, this);
        let value = if name.is_empty() {
            String::new()
        } else {
            format!("C:\\fakepath\\{name}")
        };
        return Ok(str_value(vm, &value));
    }
    let value = input_value_string(vm, host, node);
    Ok(str_value(vm, &value))
}

fn assign_input_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    ty: &str,
    value: String,
) -> Result<(), JsError> {
    if ty == "range" {
        let n = sanitize_range_number(vm, node, &value);
        with_state_mut(|s| {
            s.page.doc.set_range_input_value(node, n);
            s.page.doc.refresh_form_validity();
        });
        let wrapped = wrap_node(vm, node);
        set_internal(vm, host, wrapped, "__ks_range_set", Value::TRUE);
        return Ok(());
    }
    let value = sanitize_value_for_type(vm, node, ty, value);
    if matches!(
        ty,
        "hidden" | "button" | "submit" | "image" | "reset" | "checkbox" | "radio"
    ) {
        set_attr_raw(vm, node, "value", &value);
        if ty == "hidden" {
            with_state_mut(|s| {
                if let Some(FormControlState::TextInput {
                    value: live,
                    value_dirty,
                    ..
                }) = s.page.doc.form_control_state_mut(node)
                {
                    *live = value.clone();
                    *value_dirty = true;
                }
                s.page.doc.refresh_form_validity();
            });
        }
        return Ok(());
    }
    let old_raw = control_value(vm, node);
    let old_sanitized = sanitize_value_for_type(vm, node, ty, old_raw);
    let value_changed = old_sanitized != value;
    let len = value.len();
    let units = utf16_len(&value);
    with_state_mut(|s| {
        s.page.set_input_value(node, &value);
        if ty == "color" {
            apply_color_input_state(&mut s.page.doc, node, &value, len);
            s.page.doc.mark_node_dirty(node, true, true);
            s.page.doc.mark_damage(
                Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT,
            );
            s.page.mark_mutated();
            set_text_input_selection_utf16(&mut s.page, node, units, units);
            s.page.doc.refresh_form_validity();
            return;
        }
        if value_changed {
            set_text_input_selection_utf16(&mut s.page, node, units, units);
        }
        s.page.doc.refresh_form_validity();
    });
    if value_changed {
        set_selection_direction(vm, host, node, "none");
    }
    Ok(())
}

pub(super) fn input_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    let ty = input_type_kind(vm, node);
    if ty == "file" {
        if arg(args, 0).is_null() || value.is_empty() {
            set_empty_input_files(vm, host, this);
            return Ok(Value::UNDEFINED);
        }
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The value of a file input cannot be set.",
        ));
    }
    let ty_owned = ty.to_owned();
    assign_input_value(vm, host, node, &ty_owned, value)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn input_default_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(attr_reflect_get(vm, node, "value"))
}
pub(super) fn input_default_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    set_attr_raw(vm, node, "value", &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn input_checked_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = input_type_kind(vm, node);
    if ty != "checkbox" && ty != "radio" {
        let wrapped = wrap_node(vm, node);
        if let Some(value) = get_internal(vm, host, wrapped, "__ks_checked") {
            return Ok(if bool_of(vm, value) {
                Value::TRUE
            } else {
                Value::FALSE
            });
        }
        return Ok(if attr_exists(vm, node, "checked") {
            Value::TRUE
        } else {
            Value::FALSE
        });
    }
    let checked = with_state(|s| s.page.input_checked(node));
    Ok(if checked { Value::TRUE } else { Value::FALSE })
}

fn uncheck_radio_group(vm: &mut Vm, node: NodeId) {
    let name = attr_string(vm, node, "name").unwrap_or_default();
    if name.is_empty() {
        return;
    }
    let form = nearest_form(vm, node);
    let candidates = radio_group_candidates(vm, node, &name, form);
    let others: Vec<NodeId> = candidates
        .into_iter()
        .filter(|&candidate| candidate != node && with_state(|s| s.page.input_checked(candidate)))
        .collect();
    if !others.is_empty() {
        with_state_mut(|s| {
            for other in others {
                s.page.set_input_checked(other, false);
            }
        });
    }
}

pub(super) fn input_checked_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let checked = arg_bool(vm, args, 0);
    let ty = input_type_kind(vm, node);
    if ty != "checkbox" && ty != "radio" {
        let wrapped = wrap_node(vm, node);
        let flag = if checked { Value::TRUE } else { Value::FALSE };
        set_internal(vm, host, wrapped, "__ks_checked", flag);
        return Ok(Value::UNDEFINED);
    }
    with_state_mut(|s| s.page.set_input_checked(node, checked));
    if checked && ty == "radio" {
        uncheck_radio_group(vm, node);
    }
    Ok(Value::UNDEFINED)
}

bool_attr_getter!(input_default_checked_get, "checked");
bool_attr_setter!(input_default_checked_set, "checked");
bool_attr_getter!(input_disabled_get, "disabled");
bool_attr_setter!(input_disabled_set, "disabled");
bool_attr_getter!(input_required_get, "required");
bool_attr_setter!(input_required_set, "required");
bool_attr_getter!(input_read_only_get, "readonly");
bool_attr_setter!(input_read_only_set, "readonly");
bool_attr_getter!(input_multiple_get, "multiple");
bool_attr_setter!(input_multiple_set, "multiple");
attr_string_getter!(input_name_get, "name");
attr_string_setter!(input_name_set, "name");
attr_string_getter!(input_placeholder_get, "placeholder");
attr_string_setter!(input_placeholder_set, "placeholder");
attr_string_getter!(input_autocomplete_get, "autocomplete");
attr_string_setter!(input_autocomplete_set, "autocomplete");
attr_string_getter!(input_min_get, "min");
attr_string_setter!(input_min_set, "min");
attr_string_getter!(input_max_get, "max");
attr_string_setter!(input_max_set, "max");
attr_string_getter!(input_step_get, "step");
attr_string_setter!(input_step_set, "step");
attr_string_getter!(input_pattern_get, "pattern");
attr_string_setter!(input_pattern_set, "pattern");
attr_string_getter!(input_accept_get, "accept");
attr_string_setter!(input_accept_set, "accept");
attr_string_setter!(input_form_action_set, "formaction");

limited_positive_u32_attr_pair!(input_size_get, input_size_set, "size", "size", 20);
enum_attr_pair!(
    input_form_enctype_get,
    input_form_enctype_set,
    "formenctype",
    FORM_ENCTYPE_KEYWORDS,
    "",
    "application/x-www-form-urlencoded"
);
enum_attr_pair!(
    input_form_method_get,
    input_form_method_set,
    "formmethod",
    FORM_METHOD_KEYWORDS,
    "",
    "get"
);
bool_attr_getter!(input_form_no_validate_get, "formnovalidate");
bool_attr_setter!(input_form_no_validate_set, "formnovalidate");
attr_string_getter!(input_form_target_get, "formtarget");
attr_string_setter!(input_form_target_set, "formtarget");
url_attr_pair!(input_src_get, input_src_set, "src");
attr_string_getter!(input_alt_get, "alt");
attr_string_setter!(input_alt_set, "alt");
attr_string_getter!(input_dir_name_get, "dirname");
attr_string_setter!(input_dir_name_set, "dirname");
attr_string_getter!(input_align_get, "align");
attr_string_setter!(input_align_set, "align");
attr_string_getter!(input_use_map_get, "usemap");
attr_string_setter!(input_use_map_set, "usemap");
unsigned_long_attr_pair!(input_width_get, input_width_set, "width", 0);
unsigned_long_attr_pair!(input_height_get, input_height_set, "height", 0);

pub(super) fn input_form_action_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let action = form_action_url(vm, node, "formaction");
    Ok(str_value(vm, &action))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputValueMode {
    Value,
    Default,
    DefaultOn,
    Filename,
}

fn input_value_mode(ty: &str) -> InputValueMode {
    match ty {
        "checkbox" | "radio" => InputValueMode::DefaultOn,
        "file" => InputValueMode::Filename,
        "hidden" | "submit" | "reset" | "image" | "button" => InputValueMode::Default,
        _ => InputValueMode::Value,
    }
}

fn input_value_dirty(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId, ty: &str) -> bool {
    if input_value_mode(ty) != InputValueMode::Value {
        return false;
    }
    if ty == "range" {
        let wrapped = wrap_node(vm, node);
        return get_internal(vm, host, wrapped, "__ks_range_set").is_some_and(|v| bool_of(vm, v));
    }
    with_state(|s| {
        matches!(
            s.page.doc.form_control_state(node),
            Some(FormControlState::TextInput {
                value_dirty: true,
                ..
            })
        )
    })
}

fn reset_text_input_state(
    node: NodeId,
    value: String,
    value_dirty: bool,
    selection: (usize, usize),
) {
    with_state_mut(|s| {
        let Some(mut fresh) = s.page.doc.default_form_control_state(node) else {
            return;
        };
        if let FormControlState::TextInput {
            value: live,
            value_dirty: dirty,
            selection: live_sel,
            ..
        } = &mut fresh
        {
            *live = value;
            *dirty = value_dirty;
            *live_sel = selection;
        } else {
            return;
        }
        if let Some(state) = s.page.doc.ensure_form_control_state(node) {
            *state = fresh;
        }
    });
}

fn apply_input_type_transition(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    old_ty: &str,
    new_ty: &str,
    old_value: &str,
    old_dirty: bool,
) {
    let old_mode = input_value_mode(old_ty);
    let new_mode = input_value_mode(new_ty);
    match (old_mode, new_mode) {
        (InputValueMode::Value, InputValueMode::Default | InputValueMode::DefaultOn) => {
            if old_dirty && !old_value.is_empty() {
                set_attr_raw(vm, node, "value", old_value);
            }
            if old_ty == "range" {
                let wrapped = wrap_node(vm, node);
                set_internal(vm, host, wrapped, "__ks_range_set", Value::FALSE);
            }
        }
        (InputValueMode::Default | InputValueMode::DefaultOn, InputValueMode::Value) => {
            if new_ty == "range" {
                let wrapped = wrap_node(vm, node);
                set_internal(vm, host, wrapped, "__ks_range_set", Value::FALSE);
            } else {
                let attr_value = attr_string(vm, node, "value").unwrap_or_default();
                reset_text_input_state(node, attr_value, false, (0, 0));
            }
        }
        (InputValueMode::Value, InputValueMode::Value) => {
            if new_ty == "range" {
                if old_dirty {
                    let n = sanitize_range_number(vm, node, old_value);
                    with_state_mut(|s| {
                        s.page.doc.set_range_input_value(node, n);
                    });
                    let wrapped = wrap_node(vm, node);
                    set_internal(vm, host, wrapped, "__ks_range_set", Value::TRUE);
                } else {
                    let wrapped = wrap_node(vm, node);
                    set_internal(vm, host, wrapped, "__ks_range_set", Value::FALSE);
                }
            } else if old_ty == "range" && old_dirty {
                reset_text_input_state(node, old_value.to_owned(), true, (0, 0));
                let wrapped = wrap_node(vm, node);
                set_internal(vm, host, wrapped, "__ks_range_set", Value::FALSE);
            }
        }
        _ => {}
    }
}

pub(super) fn input_type_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(str_value(vm, input_type_kind(vm, node)))
}
pub(super) fn input_type_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let raw = arg_str(vm, host, args, 0);
    let old_ty = input_type_kind(vm, node);
    let old_selectable = input_type_supports_selection(old_ty);
    let old_value = input_value_string(vm, host, node);
    let old_dirty = input_value_dirty(vm, host, node, old_ty);
    let old_sel = with_state(|s| match s.page.doc.form_control_state(node) {
        Some(
            FormControlState::TextInput { selection, .. }
            | FormControlState::TextArea { selection, .. },
        ) => Some(*selection),
        _ => None,
    });
    let old_dir = selection_direction_string(vm, host, node);
    set_attr_raw(vm, node, "type", &raw);
    let new_ty = input_type_kind(vm, node);
    if old_ty != new_ty {
        apply_input_type_transition(vm, host, node, old_ty, new_ty, &old_value, old_dirty);
    }
    if new_ty == "hidden" {
        let wrapped = wrap_node(vm, node);
        if let Some(arr) = get_internal(vm, host, wrapped, "__ks_labels").filter(|v| v.is_object())
        {
            update_node_list_array(vm, host, arr, &[]);
        }
    }
    if input_type_supports_selection(new_ty) {
        let new_value = input_value_string(vm, host, node);
        if old_selectable && old_value == new_value {
            if let Some((anchor, caret)) = old_sel {
                let anchor = byte_to_utf16(&new_value, anchor);
                let caret = byte_to_utf16(&new_value, caret);
                with_state_mut(|s| {
                    set_text_input_selection_utf16(&mut s.page, node, anchor, caret);
                });
            }
            set_selection_direction(vm, host, node, &old_dir);
        } else {
            with_state_mut(|s| {
                set_text_input_selection_utf16(&mut s.page, node, 0, 0);
            });
            set_selection_direction(vm, host, node, "none");
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_start_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    match input_selection(vm, node) {
        Some((a, b)) => Ok(Value::from_u32(a.min(b) as u32)),
        None => Ok(Value::NULL),
    }
}
pub(super) fn selection_end_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    match input_selection(vm, node) {
        Some((a, b)) => Ok(Value::from_u32(a.max(b) as u32)),
        None => Ok(Value::NULL),
    }
}
pub(super) fn selection_start_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some((a, b)) = input_selection(vm, node) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "This input type does not support selection.",
        ));
    };
    let len = field_utf16_len(vm, node);
    let start = (arg_webidl_u32(vm, host, args, 0) as usize).min(len);
    let end = a.max(b).max(start).min(len);
    let dir = if start == end { "none" } else { "forward" };
    set_selection_pair(vm, host, node, start, end, dir);
    Ok(Value::UNDEFINED)
}
pub(super) fn selection_end_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some((a, b)) = input_selection(vm, node) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "This input type does not support selection.",
        ));
    };
    let len = field_utf16_len(vm, node);
    let end = (arg_webidl_u32(vm, host, args, 0) as usize).min(len);
    let start = a.min(b).min(end);
    let dir = if start == end { "none" } else { "forward" };
    set_selection_pair(vm, host, node, start, end, dir);
    Ok(Value::UNDEFINED)
}

pub(super) fn selection_direction_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if input_selection(vm, node).is_none() {
        return Ok(Value::NULL);
    }
    let dir = selection_direction_string(vm, host, node);
    Ok(str_value(vm, &dir))
}

pub(super) fn selection_direction_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some((a, b)) = input_selection(vm, node) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "This input type does not support selection.",
        ));
    };
    let raw = arg_str(vm, host, args, 0);
    let dir = match raw.as_str() {
        "forward" | "backward" | "none" => raw.as_str(),
        _ => "none",
    };
    let start = a.min(b);
    let end = a.max(b);
    set_selection_pair(vm, host, node, start, end, dir);
    Ok(Value::UNDEFINED)
}

pub(super) fn input_form_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = nearest_form(vm, node);
    Ok(wrap_opt(vm, form))
}

fn update_node_list_array(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, arr: Value, nodes: &[NodeId]) {
    let atom = vm.intern("length");
    let _ = wind::vm::set_property(vm, host, arr, atom, Value::from_u32(0), false);
    for (i, &n) in nodes.iter().enumerate() {
        let item = wrap_node(vm, n);
        let _ = wind::vm::set_element(vm, host, arr, Value::from_u32(i as u32), item, false);
    }
    let _ = wind::vm::set_property(
        vm,
        host,
        arr,
        atom,
        Value::from_u32(nodes.len() as u32),
        false,
    );
}

pub(super) fn control_labels_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if element_tag(vm, node) == "input" && input_type_kind(vm, node) == "hidden" {
        return Ok(Value::NULL);
    }
    let existing = get_internal(vm, host, this, "__ks_labels").filter(|v| v.is_object());
    let labels = labels_for(vm, node);
    if let Some(arr) = existing {
        update_node_list_array(vm, host, arr, &labels);
        return Ok(arr);
    }
    let list = node_list_value(vm, host, labels, false);
    set_internal(vm, host, this, "__ks_labels", list);
    Ok(list)
}

pub(super) fn input_labels_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    control_labels_get(vm, host, this, args)
}

pub(super) fn input_set_selection_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if input_selection(vm, node).is_none() {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "This input type does not support selection.",
        ));
    }
    let start = arg_webidl_u32(vm, host, args, 0) as usize;
    let end = if args.get(1).is_some_and(|v| !v.is_undefined()) {
        arg_webidl_u32(vm, host, args, 1) as usize
    } else {
        start
    };
    let dir = if args.get(2).is_some_and(|v| !v.is_undefined()) {
        match arg_str(vm, host, args, 2).as_str() {
            "forward" => "forward",
            "backward" => "backward",
            _ => "none",
        }
    } else {
        "none"
    };
    set_selection_pair(vm, host, node, start, end, dir);
    Ok(Value::UNDEFINED)
}

pub(super) fn input_set_range_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some((a, b)) = input_selection(vm, node) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "This input type does not support selection.",
        ));
    };
    let replacement = arg_str(vm, host, args, 0);
    let value = control_value(vm, node);
    let units: Vec<u16> = value.encode_utf16().collect();
    let len = units.len();
    let cur_start = a.min(b).min(len);
    let cur_end = a.max(b).min(len);
    let start = if args.get(1).is_some_and(|v| !v.is_nullish()) {
        (arg_webidl_u32(vm, host, args, 1) as usize).min(len)
    } else {
        cur_start
    };
    let end = if args.get(2).is_some_and(|v| !v.is_nullish()) {
        (arg_webidl_u32(vm, host, args, 2) as usize).min(len)
    } else {
        cur_end
    };
    let (start, end) = if start > end {
        (end, start)
    } else {
        (start, end)
    };
    let inserted: Vec<u16> = replacement.encode_utf16().collect();
    let inserted_len = inserted.len();
    let mut out = Vec::with_capacity(len - (end - start) + inserted_len);
    out.extend_from_slice(&units[..start]);
    out.extend_from_slice(&inserted);
    out.extend_from_slice(&units[end..]);
    let new_value = String::from_utf16_lossy(&out);
    let mode = if args.get(3).is_some_and(|v| !v.is_undefined()) {
        arg_str(vm, host, args, 3)
    } else {
        "preserve".to_owned()
    };
    with_state_mut(|s| {
        s.page.set_input_value(node, &new_value);
        s.page.doc.refresh_form_validity();
    });
    let (new_start, new_end) = match mode.as_str() {
        "select" => (start, start + inserted_len),
        "start" => (start, start),
        "end" => (start + inserted_len, start + inserted_len),
        _ => {
            let adjust = |offset: usize| {
                if offset > end {
                    offset - (end - start) + inserted_len
                } else if offset > start {
                    start + inserted_len
                } else {
                    offset
                }
            };
            (adjust(cur_start), adjust(cur_end))
        }
    };
    set_selection_pair(vm, host, node, new_start, new_end, "none");
    Ok(Value::UNDEFINED)
}

pub(super) fn input_select(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if !node_supports_selection(vm, node) {
        return Ok(Value::UNDEFINED);
    }
    let len = field_utf16_len(vm, node);
    set_selection_pair(vm, host, node, 0, len, "none");
    Ok(Value::UNDEFINED)
}

pub(super) fn input_check_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(if control_check_validity(vm, host, node) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn input_set_custom_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let message = arg_str(vm, host, args, 0);
    set_control_custom_validity(vm, host, node, &message);
    Ok(Value::UNDEFINED)
}

// TextArea
pub(super) fn textarea_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = control_value(vm, node);
    Ok(str_value(vm, &value))
}
pub(super) fn textarea_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    let old = control_value(vm, node);
    let changed = old != value;
    let len = utf16_len(&value);
    with_state_mut(|s| {
        s.page.set_input_value(node, &value);
        if changed {
            set_text_input_selection_utf16(&mut s.page, node, len, len);
        }
    });
    if changed {
        set_selection_direction(vm, host, node, "none");
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn textarea_default_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}
pub(super) fn textarea_default_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = str_of(vm, host, arg(args, 0));
    with_state_mut(|s| s.page.set_text_content(node, &text));
    Ok(Value::UNDEFINED)
}

bool_attr_getter!(textarea_disabled_get, "disabled");
bool_attr_setter!(textarea_disabled_set, "disabled");
bool_attr_getter!(textarea_required_get, "required");
bool_attr_setter!(textarea_required_set, "required");
bool_attr_getter!(textarea_read_only_get, "readonly");
bool_attr_setter!(textarea_read_only_set, "readonly");
attr_string_getter!(textarea_name_get, "name");
attr_string_setter!(textarea_name_set, "name");
attr_string_getter!(textarea_placeholder_get, "placeholder");
attr_string_setter!(textarea_placeholder_set, "placeholder");

pub(super) fn textarea_rows_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(limited_positive_fallback_u32_attr_get(vm, node, "rows", 2))
}
pub(super) fn textarea_rows_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    limited_positive_fallback_u32_attr_set(vm, host, node, "rows", 2, args);
    Ok(Value::UNDEFINED)
}
pub(super) fn textarea_cols_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(limited_positive_fallback_u32_attr_get(vm, node, "cols", 20))
}
pub(super) fn textarea_cols_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    limited_positive_fallback_u32_attr_set(vm, host, node, "cols", 20, args);
    Ok(Value::UNDEFINED)
}

fn input_type_applicable_for_number(ty: &str) -> bool {
    matches!(
        ty,
        "number" | "range" | "date" | "month" | "week" | "time" | "datetime-local"
    )
}

fn current_type_number(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    ty: &str,
) -> Option<f64> {
    let raw = input_value_string(vm, host, node);
    parse_input_value_for_type(ty, &raw)
}

pub(super) fn input_value_as_number_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = input_type_kind(vm, node);
    if !input_type_applicable_for_number(ty) {
        return Ok(Value::from_number(f64::NAN));
    }
    let value = current_type_number(vm, host, node, ty).unwrap_or(f64::NAN);
    Ok(Value::from_number(value))
}

pub(super) fn input_value_as_number_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let number = f64_of(vm, host, arg(args, 0));
    if !number.is_finite() {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "The provided value is not a finite number.",
        ));
    }
    let ty = input_type_kind(vm, node);
    if !input_type_applicable_for_number(ty) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "This input type does not support valueAsNumber.",
        ));
    }
    let formatted = format_value_for_type(ty, number);
    let ty_owned = ty.to_owned();
    assign_input_value(vm, host, node, &ty_owned, formatted)?;
    Ok(Value::UNDEFINED)
}

fn date_value_to_ms(ty: &str, value: f64) -> Option<f64> {
    match ty {
        "date" | "time" | "week" => Some(value),
        "month" => {
            let total = value.trunc() as i64;
            let year = 1970 + total.div_euclid(12);
            let month = (total.rem_euclid(12) + 1) as u32;
            if !(1..=275760).contains(&year) {
                return None;
            }
            Some(days_from_civil(year, month, 1) as f64 * MS_PER_DAY)
        }
        _ => None,
    }
}

pub(super) fn input_value_as_date_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = input_type_kind(vm, node);
    if !matches!(ty, "date" | "month" | "week" | "time") {
        return Ok(Value::NULL);
    }
    let Some(number) = current_type_number(vm, host, node, ty) else {
        return Ok(Value::NULL);
    };
    let Some(ms) = date_value_to_ms(ty, number) else {
        return Ok(Value::NULL);
    };
    let ctor = global_value(vm, host, "Date");
    let date = vm
        .construct_value_with_target(host, ctor, &[Value::from_number(ms)], ctor)
        .unwrap_or(Value::NULL);
    Ok(date)
}

pub(super) fn input_value_as_date_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = input_type_kind(vm, node);
    if !matches!(ty, "date" | "month" | "week" | "time") {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "This input type does not support valueAsDate.",
        ));
    }
    let value = arg(args, 0);
    if !value.is_object() {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "The provided value is not a Date.",
        ));
    }
    let get_time = get_prop(vm, host, value, "getTime")?;
    if !wind::vm::is_callable(vm, get_time) {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "The provided value is not a Date.",
        ));
    }
    let time_val = vm.call_value(get_time, value, &[], host)?;
    let ms = f64_of(vm, host, time_val);
    let formatted = if ms.is_nan() {
        String::new()
    } else {
        match ty {
            "date" => format_value_for_type("date", ms),
            "month" => {
                let days = (ms / MS_PER_DAY).floor() as i64;
                let (year, month, _) = days_to_civil(days);
                let months = ((year - 1970) * 12 + i64::from(month) - 1) as f64;
                format_month_months(months)
            }
            "week" => format_week_ms(ms),
            "time" => format_time_ms(ms),
            _ => String::new(),
        }
    };
    let ty_owned = ty.to_owned();
    assign_input_value(vm, host, node, &ty_owned, formatted)?;
    Ok(Value::UNDEFINED)
}

fn step_input(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    count: i32,
    up: bool,
) -> Result<(), JsError> {
    let ty = input_type_kind(vm, node);
    if !input_type_applicable_for_number(ty) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "This input type does not support stepping.",
        ));
    }
    let step_attr = attr_string(vm, node, "step");
    if step_attr
        .as_deref()
        .is_some_and(|s| trim_ascii_whitespace(s).eq_ignore_ascii_case("any"))
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidStateError",
            "The step attribute is set to any.",
        ));
    }
    let min = attr_string(vm, node, "min").and_then(|s| parse_input_value_for_type(ty, &s));
    let max = attr_string(vm, node, "max").and_then(|s| parse_input_value_for_type(ty, &s));
    if let (Some(min), Some(max)) = (min, max)
        && min > max
    {
        return Ok(());
    }
    let current = current_type_number(vm, host, node, ty);
    let base = min.unwrap_or_else(|| default_step_base(ty));
    let mut value = match current {
        Some(v) => {
            if let Some(min) = min
                && v < min
            {
                if !up {
                    return Ok(());
                }
                v
            } else if let Some(max) = max
                && v > max
            {
                if up {
                    return Ok(());
                }
                v
            } else {
                v
            }
        }
        None => {
            let mut start = default_step_base(ty);
            if let Some(min) = min {
                start = start.max(min);
            }
            if let Some(max) = max {
                start = start.min(max);
            }
            start
        }
    };
    let step_steps = match step_attr {
        Some(s) => parse_html_float(trim_ascii_whitespace(&s))
            .filter(|n| *n > 0.0)
            .unwrap_or_else(|| default_step_size(ty)),
        None => default_step_size(ty),
    };
    let step = step_steps * type_step_scale(ty);
    let delta = if up {
        step * f64::from(count)
    } else {
        -step * f64::from(count)
    };
    value += delta;
    if let Some(min) = min {
        value = value.max(min);
    }
    if let Some(max) = max {
        value = value.min(max);
    }
    if step > 0.0 {
        let ratio = (value - base) / step;
        value = base + ratio.floor() * step;
        if let Some(min) = min {
            value = value.max(min);
        }
        if let Some(max) = max {
            value = value.min(max);
        }
    }
    let formatted = format_value_for_type(ty, value);
    let ty_owned = ty.to_owned();
    assign_input_value(vm, host, node, &ty_owned, formatted)?;
    Ok(())
}

pub(super) fn input_step_up(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let count = if args.first().is_some_and(|v| !v.is_undefined()) {
        arg_i32(vm, host, args, 0)
    } else {
        1
    };
    step_input(vm, host, node, count, true)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn input_step_down(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let count = if args.first().is_some_and(|v| !v.is_undefined()) {
        arg_i32(vm, host, args, 0)
    } else {
        1
    };
    step_input(vm, host, node, count, false)?;
    Ok(Value::UNDEFINED)
}

fn length_attr_get(vm: &mut Vm, node: NodeId, attr: &str) -> Value {
    let value = attr_string(vm, node, attr)
        .and_then(|raw| parse_html_integer(&raw))
        .filter(|n| *n >= 0 && *n <= i64::from(i32::MAX))
        .map(|n| n as i32)
        .unwrap_or(-1);
    Value::from_i32(value)
}

fn length_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    attr: &str,
    args: &[Value],
) -> Result<Value, JsError> {
    let n = arg_i32(vm, host, args, 0);
    if n < 0 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The value provided is negative.",
        ));
    }
    set_attr_raw(vm, node, attr, &n.to_string());
    Ok(Value::UNDEFINED)
}

pub(super) fn input_max_length_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(length_attr_get(vm, node, "maxlength"))
}
pub(super) fn input_max_length_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    length_attr_set(vm, host, node, "maxlength", args)
}
pub(super) fn input_min_length_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(length_attr_get(vm, node, "minlength"))
}
pub(super) fn input_min_length_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    length_attr_set(vm, host, node, "minlength", args)
}
pub(super) fn textarea_max_length_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    input_max_length_get(vm, host, this, args)
}
pub(super) fn textarea_max_length_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    input_max_length_set(vm, host, this, args)
}
pub(super) fn textarea_min_length_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    input_min_length_get(vm, host, this, args)
}
pub(super) fn textarea_min_length_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    input_min_length_set(vm, host, this, args)
}

pub(super) fn input_list_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(id) = attr_string(vm, node, "list") else {
        return Ok(Value::NULL);
    };
    if id.is_empty() {
        return Ok(Value::NULL);
    }
    let found = with_state(|s| s.page.doc.get_element_by_id(&id));
    match found {
        Some(target) if element_tag(vm, target) == "datalist" => Ok(wrap_node(vm, target)),
        _ => Ok(Value::NULL),
    }
}

pub(super) fn input_alpha_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(if attr_exists(vm, node, "alpha") {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn input_alpha_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let on = arg_bool(vm, args, 0);
    set_bool_attr(vm, node, "alpha", on);
    Ok(Value::UNDEFINED)
}

pub(super) fn input_color_space_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let raw = attr_string(vm, node, "colorspace").unwrap_or_default();
    let value = match raw.trim().to_ascii_lowercase().as_str() {
        "display-p3" => "display-p3",
        _ => "limited-srgb",
    };
    Ok(str_value(vm, value))
}

pub(super) fn input_color_space_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "colorspace", &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn input_indeterminate_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let wrapped = wrap_node(vm, node);
    if let Some(value) = get_internal(vm, host, wrapped, "__ks_indeterminate") {
        return Ok(if bool_of(vm, value) {
            Value::TRUE
        } else {
            Value::FALSE
        });
    }
    if input_type_kind(vm, node) != "checkbox" {
        return Ok(Value::FALSE);
    }
    let value = with_state(|s| match s.page.doc.form_control_state(node) {
        Some(FormControlState::Checkbox { indeterminate, .. }) => *indeterminate,
        _ => false,
    });
    Ok(if value { Value::TRUE } else { Value::FALSE })
}

pub(super) fn input_indeterminate_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let flag = arg_bool(vm, args, 0);
    let wrapped = wrap_node(vm, node);
    let flag_value = if flag { Value::TRUE } else { Value::FALSE };
    set_internal(vm, host, wrapped, "__ks_indeterminate", flag_value);
    if input_type_kind(vm, node) == "checkbox" {
        with_state_mut(|s| {
            if let Some(FormControlState::Checkbox { indeterminate, .. }) =
                s.page.doc.ensure_form_control_state(node)
            {
                *indeterminate = flag;
            }
        });
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn textarea_type_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(str_value(vm, "textarea"))
}

fn parse_html_float_public(raw: &str) -> Option<f64> {
    let text = trim_ascii_whitespace(raw);
    if let Some(rest) = text.strip_prefix('+') {
        if rest.starts_with('+') || rest.starts_with('-') {
            return None;
        }
        return parse_html_float_prefix(rest);
    }
    parse_html_float_prefix(text)
}

fn f64_idl_arg(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> Result<f64, JsError> {
    let value = f64_of(vm, host, arg(args, 0));
    if !value.is_finite() {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "The provided value is not a finite number.",
        ));
    }
    Ok(value)
}

fn meter_attr(vm: &mut Vm, node: NodeId, name: &str) -> Option<f64> {
    attr_string(vm, node, name).and_then(|raw| parse_html_float_public(&raw))
}

struct MeterValues {
    value: f64,
    min: f64,
    max: f64,
    low: f64,
    high: f64,
    optimum: f64,
}

fn meter_values(vm: &mut Vm, node: NodeId) -> MeterValues {
    let min = meter_attr(vm, node, "min").unwrap_or(0.0);
    let max = meter_attr(vm, node, "max").unwrap_or(1.0).max(min);
    let low = meter_attr(vm, node, "low").unwrap_or(min).clamp(min, max);
    let high = meter_attr(vm, node, "high")
        .unwrap_or(max)
        .max(low)
        .clamp(min, max);
    let optimum = meter_attr(vm, node, "optimum")
        .unwrap_or((min + max) / 2.0)
        .clamp(min, max);
    let value = meter_attr(vm, node, "value").unwrap_or(0.0).clamp(min, max);
    MeterValues {
        value,
        min,
        max,
        low,
        high,
        optimum,
    }
}

macro_rules! meter_prop {
    ($get:ident, $set:ident, $field:ident) => {
        pub(super) fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(Value::from_number(meter_values(vm, node).$field))
        }
        pub(super) fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            let value = f64_idl_arg(vm, host, args)?;
            set_attr_raw(vm, node, stringify!($field), &number_to_string_value(value));
            Ok(Value::UNDEFINED)
        }
    };
}

meter_prop!(meter_value_get, meter_value_set, value);
meter_prop!(meter_min_get, meter_min_set, min);
meter_prop!(meter_max_get, meter_max_set, max);
meter_prop!(meter_low_get, meter_low_set, low);
meter_prop!(meter_high_get, meter_high_set, high);
meter_prop!(meter_optimum_get, meter_optimum_set, optimum);

fn progress_max_value(vm: &mut Vm, node: NodeId) -> f64 {
    match meter_attr(vm, node, "max") {
        Some(value) if value > 0.0 => value,
        _ => 1.0,
    }
}

fn progress_value_number(vm: &mut Vm, node: NodeId) -> f64 {
    let max = progress_max_value(vm, node);
    match meter_attr(vm, node, "value") {
        Some(value) if value > 0.0 => value.min(max),
        _ => 0.0,
    }
}

pub(super) fn progress_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(Value::from_number(progress_value_number(vm, node)))
}

pub(super) fn progress_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = f64_idl_arg(vm, host, args)?;
    set_attr_raw(vm, node, "value", &number_to_string_value(value));
    Ok(Value::UNDEFINED)
}

pub(super) fn progress_max_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(Value::from_number(progress_max_value(vm, node)))
}

pub(super) fn progress_max_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = f64_idl_arg(vm, host, args)?;
    if value > 0.0 {
        set_attr_raw(vm, node, "max", &number_to_string_value(value));
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn progress_position_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(raw) = attr_string(vm, node, "value") else {
        return Ok(Value::from_i32(-1));
    };
    let Some(parsed) = parse_html_float_public(&raw) else {
        return Ok(Value::from_i32(-1));
    };
    let max = progress_max_value(vm, node);
    let position = parsed.clamp(0.0, max) / max;
    Ok(Value::from_number(position))
}

pub(super) fn button_type_get_ext(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = attr_string(vm, node, "type");
    let keyword = ty
        .as_deref()
        .map(trim_ascii_whitespace)
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(keyword.as_str(), "submit" | "reset" | "button") {
        return Ok(str_value(vm, &keyword));
    }
    let has_command = attr_exists(vm, node, "command") || attr_exists(vm, node, "commandfor");
    let in_select = parent_of(vm, node).is_some_and(|parent| element_tag(vm, parent) == "select");
    let result = if has_command || in_select {
        "button"
    } else {
        "submit"
    };
    Ok(str_value(vm, result))
}

pub(super) fn button_type_set_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "type", &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn command_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let raw = attr_string(vm, node, "command").unwrap_or_default();
    let trimmed = trim_ascii_whitespace(&raw);
    let keyword = if trimmed.is_empty() {
        "".to_owned()
    } else {
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "show-modal" | "close" | "request-close" | "toggle-popover" | "hide-popover"
            | "show-popover" | "show-picker" | "hide-picker" | "toggle-picker" => lower,
            _ => match trimmed.strip_prefix("--") {
                Some(rest) if !rest.is_empty() => format!("--{rest}"),
                _ => "".to_owned(),
            },
        }
    };
    Ok(str_value(vm, &keyword))
}

pub(super) fn command_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let raw = arg_str(vm, host, args, 0);
    let trimmed = trim_ascii_whitespace(&raw);
    let lower = trimmed.to_ascii_lowercase();
    let value = match lower.as_str() {
        "show-modal" | "close" | "request-close" | "toggle-popover" | "hide-popover"
        | "show-popover" | "show-picker" | "hide-picker" | "toggle-picker" => lower,
        _ => trimmed.to_owned(),
    };
    set_attr_raw(vm, node, "command", &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn commandfor_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "commandfor", &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn commandfor_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(attr_reflect_get(vm, node, "commandfor"))
}

pub(super) fn fieldset_type_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(str_value(vm, "fieldset"))
}

pub(super) fn fieldset_form_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = nearest_form(vm, node);
    Ok(wrap_opt(vm, form))
}

pub(super) fn fieldset_elements_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let controls = fieldset_controls(vm, node);
    let obj = make_collection_object(vm, true);
    refresh_collection(vm, host, obj, &controls, true)?;
    Ok(obj)
}

pub(super) fn fieldset_name_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(attr_reflect_get(vm, node, "name"))
}

pub(super) fn fieldset_name_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "name", &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn fieldset_disabled_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(if attr_exists(vm, node, "disabled") {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn fieldset_disabled_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let on = arg_bool(vm, args, 0);
    set_bool_attr(vm, node, "disabled", on);
    Ok(Value::UNDEFINED)
}

pub(super) fn legend_form_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = parent_of(vm, node)
        .filter(|&parent| element_tag(vm, parent) == "fieldset")
        .and_then(|fieldset| nearest_form(vm, fieldset));
    Ok(wrap_opt(vm, form))
}

pub(super) fn label_control_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let control = with_state(|s| label_control_for(&s.page, node));
    Ok(wrap_opt(vm, control))
}

pub(super) fn form_elements_get_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let controls = form_controls(vm, node);
    let existing = get_internal(vm, host, this, "__ks_form_elements").filter(|v| v.is_object());
    if let Some(obj) = existing {
        refresh_collection(vm, host, obj, &controls, true)?;
        install_form_named_getters(vm, host, obj, node)?;
        return Ok(obj);
    }
    let obj = make_collection_object(vm, true);
    if let Some(proto) = hidden_proto(vm, "__ks_form_controls_proto") {
        super::helpers::set_reflector_proto(vm, obj, Some(proto));
    }
    refresh_collection(vm, host, obj, &controls, true)?;
    install_form_named_getters(vm, host, obj, node)?;
    set_internal(vm, host, this, "__ks_form_elements", obj);
    Ok(obj)
}

fn form_controls_matching_name(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    form: NodeId,
    name: &str,
) -> Vec<NodeId> {
    form_controls(vm, form)
        .into_iter()
        .filter(|&node| {
            attr_string(vm, node, "id").as_deref() == Some(name)
                || attr_string(vm, node, "name").as_deref() == Some(name)
        })
        .collect()
}

fn radio_list_owner_and_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Option<(NodeId, String)> {
    let owner = get_internal(vm, host, this, "__ks_radio_owner")?;
    let form = WaveWindState::unwrap_node(vm, owner)?;
    let name = get_internal(vm, host, this, "__ks_radio_name")?;
    Some((form, str_of(vm, host, name)))
}

fn define_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: Value,
    getter: Value,
    enumerable: bool,
) {
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(getter),
        set: None,
        enumerable: Some(enumerable),
        configurable: Some(true),
    };
    let _ = wind::vm::define_own_property(vm, host, obj, key, &desc);
}

fn node_array(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, arr: Value) -> Vec<NodeId> {
    let len = get_prop(vm, host, arr, "length")
        .ok()
        .map(|v| f64_of(vm, host, v) as u32)
        .unwrap_or(0);
    let mut nodes = Vec::new();
    for i in 0..len {
        if let Ok(item) = wind::vm::get_element(vm, host, arr, Value::from_i32(i as i32))
            && let Some(node) = WaveWindState::unwrap_node(vm, item)
        {
            nodes.push(node);
        }
    }
    nodes
}

fn radio_list_nodes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> Vec<NodeId> {
    if let Some(arr) = get_internal(vm, host, this, "__ks_radio_nodes")
        && arr.is_object()
    {
        return node_array(vm, host, arr);
    }
    let Some((form, name)) = radio_list_owner_and_name(vm, host, this) else {
        return Vec::new();
    };
    form_controls_matching_name(vm, host, form, &name)
}

fn radio_list_length_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_u32(
        radio_list_nodes(vm, host, this).len() as u32
    ))
}

fn radio_list_index_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let nodes = radio_list_nodes(vm, host, this);
    match nodes.get(magic as usize) {
        Some(&node) => Ok(wrap_node(vm, node)),
        None => Ok(Value::UNDEFINED),
    }
}

fn make_named_nodelist(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, nodes: &[NodeId]) -> Value {
    let obj = make_collection_object(vm, false);
    if let Some(proto) = hidden_proto(vm, "__ks_radio_node_list_proto") {
        super::helpers::set_reflector_proto(vm, obj, Some(proto));
    }
    let values: Vec<Value> = nodes.iter().map(|&node| wrap_node(vm, node)).collect();
    let arr = make_js_array(vm, host, &values, None);
    set_internal(vm, host, obj, "__ks_radio_nodes", arr);
    if let Some(id) = obj.as_object() {
        crate::state::install_accessor(vm, host, id, "length", Some(radio_list_length_get), None);
    }
    let atom = vm.intern("radioListIndex");
    for index in 0..nodes.len() {
        let Ok(magic) = u16::try_from(index) else {
            break;
        };
        let getter = vm.register_magic_native(atom, radio_list_index_get, magic);
        define_getter(vm, host, obj, Value::from_i32(index as i32), getter, true);
    }
    obj
}

fn make_radio_nodelist(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    form: NodeId,
    name: &str,
) -> Value {
    let obj = make_collection_object(vm, false);
    if let Some(proto) = hidden_proto(vm, "__ks_radio_node_list_proto") {
        super::helpers::set_reflector_proto(vm, obj, Some(proto));
    }
    let owner = wrap_node(vm, form);
    set_internal(vm, host, obj, "__ks_radio_owner", owner);
    let name_val = str_value(vm, name);
    set_internal(vm, host, obj, "__ks_radio_name", name_val);
    if let Some(id) = obj.as_object() {
        crate::state::install_accessor(vm, host, id, "length", Some(radio_list_length_get), None);
    }
    let count = form_controls_matching_name(vm, host, form, name).len();
    let atom = vm.intern("radioListIndex");
    let mut idx = 0u16;
    while usize::from(idx) < count.min(usize::from(u16::MAX)) {
        let getter = vm.register_magic_native(atom, radio_list_index_get, idx);
        let key = Value::from_i32(i32::from(idx));
        let desc = PropDesc {
            value: None,
            writable: None,
            get: Some(getter),
            set: None,
            enumerable: Some(true),
            configurable: Some(true),
        };
        let _ = wind::vm::define_own_property(vm, host, obj, key, &desc);
        idx += 1;
    }
    obj
}

fn form_named_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let Some(owner) = get_internal(vm, host, this, "__ks_form_named_owner") else {
        return Ok(Value::UNDEFINED);
    };
    let Some(form) = WaveWindState::unwrap_node(vm, owner) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(names) = get_internal(vm, host, this, "__ks_form_named_names") else {
        return Ok(Value::UNDEFINED);
    };
    let Ok(name_val) = wind::vm::get_element(vm, host, names, Value::from_u32(u32::from(magic)))
    else {
        return Ok(Value::UNDEFINED);
    };
    if name_val.is_undefined() {
        return Ok(Value::UNDEFINED);
    }
    let name = str_of(vm, host, name_val);
    let matches = form_controls_matching_name(vm, host, form, &name);
    match matches.len() {
        0 => Ok(Value::UNDEFINED),
        1 => Ok(wrap_node(vm, matches[0])),
        _ => Ok(make_radio_nodelist(vm, host, form, &name)),
    }
}

fn install_form_named_getters(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    form: NodeId,
) -> Result<(), JsError> {
    let controls = form_controls(vm, form);
    let mut names: Vec<String> = Vec::new();
    for node in controls {
        for key in ["id", "name"] {
            if let Some(name) = attr_string(vm, node, key)
                && !name.is_empty()
                && !name.chars().all(|ch| ch.is_ascii_digit())
                && !names.contains(&name)
            {
                names.push(name);
            }
        }
    }
    let owner = wrap_node(vm, form);
    set_internal(vm, host, obj, "__ks_form_named_owner", owner);
    let name_values: Vec<Value> = names.iter().map(|name| str_value(vm, name)).collect();
    let names_array = make_js_array(vm, host, &name_values, None);
    set_internal(vm, host, obj, "__ks_form_named_names", names_array);
    let atom = vm.intern("formNamedItem");
    for (index, name) in names.iter().enumerate() {
        let Ok(magic) = u16::try_from(index) else {
            break;
        };
        let getter = vm.register_magic_native(atom, form_named_get, magic);
        let key = str_value(vm, name);
        let desc = PropDesc {
            value: None,
            writable: None,
            get: Some(getter),
            set: None,
            enumerable: Some(false),
            configurable: Some(true),
        };
        let _ = wind::vm::define_own_property(vm, host, obj, key, &desc)?;
    }
    Ok(())
}

const FORM_OWN_NAMED_LIST_KEY: &str = "__ks_form_own_named_list";
const FORM_OWN_NAMED_PREFIX: &str = "__ks_form_own_nm_";
const FORM_PAST_KEY: &str = "__ks_form_past";
const FORM_INDEX_LEN_KEY: &str = "__ks_form_index_len";

fn has_own(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value, key: Value) -> bool {
    wind::vm::get_own_property_desc(vm, host, obj, key)
        .ok()
        .flatten()
        .is_some()
}

fn form_named_candidates(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    form: NodeId,
    name: &str,
) -> Vec<NodeId> {
    let nodes = form_controls_matching_name(vm, host, form, name);
    if !nodes.is_empty() {
        return nodes;
    }
    with_state(|s| s.page.get_elements_by_tag_name(form, "img"))
        .into_iter()
        .filter(|&node| {
            attr_string(vm, node, "id").as_deref() == Some(name)
                || attr_string(vm, node, "name").as_deref() == Some(name)
        })
        .collect()
}

fn node_in_form(vm: &mut Vm, form: NodeId, node: NodeId) -> bool {
    if form_controls(vm, form).contains(&node) {
        return true;
    }
    let mut current = parent_of(vm, node);
    while let Some(parent) = current {
        if parent == form {
            return true;
        }
        current = parent_of(vm, parent);
    }
    false
}

fn form_past_object(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> Value {
    if let Some(obj) = get_internal(vm, host, this, FORM_PAST_KEY)
        && obj.is_object()
    {
        return obj;
    }
    let obj = make_plain_object(vm, host, &[]);
    set_internal(vm, host, this, FORM_PAST_KEY, obj);
    obj
}

fn form_own_named_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let Some(form) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(name) = named_list_name_at(vm, host, this, FORM_OWN_NAMED_LIST_KEY, magic) else {
        return Ok(Value::UNDEFINED);
    };
    let nodes = form_named_candidates(vm, host, form, &name);
    if !nodes.is_empty() {
        let past = form_past_object(vm, host, this);
        let values: Vec<Value> = nodes.iter().map(|&node| wrap_node(vm, node)).collect();
        let arr = make_js_array(vm, host, &values, None);
        let desc = PropDesc::data(arr, true, true, true);
        let key = str_value(vm, &name);
        let _ = wind::vm::define_own_property(vm, host, past, key, &desc);
        if nodes.len() == 1 {
            return Ok(wrap_node(vm, nodes[0]));
        }
        return Ok(make_named_nodelist(vm, host, &nodes));
    }
    if let Some(past) = get_internal(vm, host, this, FORM_PAST_KEY)
        && past.is_object()
    {
        let live: Vec<NodeId> = get_prop(vm, host, past, &name)
            .ok()
            .filter(|arr| arr.is_object())
            .map(|arr| node_array(vm, host, arr))
            .unwrap_or_default()
            .into_iter()
            .filter(|&node| node_in_form(vm, form, node))
            .collect();
        if live.len() == 1 {
            return Ok(wrap_node(vm, live[0]));
        }
        if !live.is_empty() {
            return Ok(make_named_nodelist(vm, host, &live));
        }
        let atom = vm.intern(&name);
        let _ = wind::vm::delete_property(vm, host, past, atom);
    }
    let atom = vm.intern(&name);
    let _ = wind::vm::delete_property(vm, host, this, atom);
    Ok(Value::UNDEFINED)
}

fn form_index_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let form = this_node(vm, this)?;
    let controls = form_controls(vm, form);
    Ok(controls
        .get(magic as usize)
        .map_or(Value::UNDEFINED, |&node| wrap_node(vm, node)))
}

fn push_form_names(vm: &mut Vm, node: NodeId, names: &mut Vec<String>) {
    for attr in ["id", "name"] {
        if let Some(name) = attr_string(vm, node, attr)
            && !name.is_empty()
            && !is_array_index_name(&name)
            && !names.contains(&name)
        {
            names.push(name);
        }
    }
}

pub(super) fn sync_form_named_getters(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, form: NodeId) {
    let obj = wrap_node(vm, form);
    let controls = form_controls(vm, form);
    let count = controls.len();
    let mut names: Vec<String> = Vec::new();
    for &node in &controls {
        push_form_names(vm, node, &mut names);
    }
    let imgs = with_state(|s| s.page.get_elements_by_tag_name(form, "img"));
    for node in imgs {
        push_form_names(vm, node, &mut names);
    }
    if let Some(past) = get_internal(vm, host, obj, FORM_PAST_KEY)
        && past.is_object()
        && let Ok(keys) = wind::vm::own_property_keys(vm, host, past)
    {
        for key in keys {
            if key.is_string() {
                let name = str_of(vm, host, key);
                if !name.is_empty() && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    for old in named_list_names(vm, host, obj, FORM_OWN_NAMED_LIST_KEY) {
        let key = str_value(vm, &old);
        if !names.contains(&old) && has_own(vm, host, obj, key) {
            let atom = vm.intern(&old);
            let _ = wind::vm::delete_property(vm, host, obj, atom);
        }
    }
    let atom = vm.intern("formOwnNamed");
    for name in &names {
        let key = str_value(vm, name);
        if has_own(vm, host, obj, key) {
            continue;
        }
        let Some(idx) = named_index_assign(
            vm,
            host,
            obj,
            FORM_OWN_NAMED_LIST_KEY,
            FORM_OWN_NAMED_PREFIX,
            name,
        ) else {
            continue;
        };
        let getter = vm.register_magic_native(atom, form_own_named_get, idx);
        define_getter(vm, host, obj, key, getter, false);
    }
    let old_len = get_internal(vm, host, obj, FORM_INDEX_LEN_KEY)
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as usize;
    let index_atom = vm.intern("formIndex");
    for index in 0..count {
        let key = Value::from_i32(index as i32);
        if has_own(vm, host, obj, key) {
            continue;
        }
        let Ok(magic) = u16::try_from(index) else {
            break;
        };
        let getter = vm.register_magic_native(index_atom, form_index_get, magic);
        define_getter(vm, host, obj, key, getter, true);
    }
    for index in count..old_len {
        let _ = wind::vm::delete_element(vm, host, obj, Value::from_i32(index as i32));
    }
    let len_val = Value::from_number(count as f64);
    set_internal(vm, host, obj, FORM_INDEX_LEN_KEY, len_val);
}

pub(super) fn form_length_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let count = form_controls(vm, node).len() as u32;
    Ok(Value::from_u32(count))
}

/// The URL a form is sent to: an empty or missing attribute means the page itself, not `<base>`.
pub(super) fn form_action_url(vm: &mut Vm, node: NodeId, attr: &str) -> String {
    match attr_string(vm, node, attr) {
        Some(raw) if !raw.is_empty() => with_state(|s| {
            let resolved = s.page.doc.base_url().join(&raw);
            resolved.map(|url| url.to_string()).unwrap_or(raw)
        }),
        _ => with_state(|s| s.url.to_string()),
    }
}

pub(super) fn form_action_get_ext(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let resolved = form_action_url(vm, node, "action");
    Ok(str_value(vm, &resolved))
}

pub(super) fn form_action_set_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "action", &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn output_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}

pub(super) fn output_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = arg_str(vm, host, args, 0);
    with_state_mut(|s| s.page.set_text_content(node, &text));
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Option and select selectedness state
// ---------------------------------------------------------------------------

fn set_option_internal_bool(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    key: &str,
    value: bool,
) {
    let wrapped = wrap_node(vm, node);
    let flag = if value { Value::TRUE } else { Value::FALSE };
    set_internal(vm, host, wrapped, key, flag);
}

fn option_effective_selected(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> bool {
    let attr = attr_exists(vm, node, "selected");
    let wrapped = wrap_node(vm, node);
    let dirty = get_internal(vm, host, wrapped, "__ks_opt_dirty").is_some_and(|v| bool_of(vm, v));
    let Some(stored) = get_internal(vm, host, wrapped, "__ks_opt_sel") else {
        return attr;
    };
    let mut selected = bool_of(vm, stored);
    let last_attr = get_internal(vm, host, wrapped, "__ks_opt_attr")
        .map(|v| bool_of(vm, v))
        .unwrap_or(attr);
    if attr != last_attr {
        set_option_internal_bool(vm, host, node, "__ks_opt_attr", attr);
        if !dirty {
            selected = attr;
            set_option_internal_bool(vm, host, node, "__ks_opt_sel", selected);
            if selected
                && let Some(select) = super::select::option_owner_select(vm, node)
                && !attr_exists(vm, select, "multiple")
            {
                deselect_other_options(vm, host, select, node);
            }
        }
    }
    selected
}

fn deselect_other_options(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, select: NodeId, keep: NodeId) {
    for sibling in super::select::select_options(vm, select) {
        if sibling != keep {
            set_option_selection_state(vm, host, sibling, false, false);
        }
    }
}

fn set_option_selection_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    selected: bool,
    dirty: bool,
) {
    let attr = attr_exists(vm, node, "selected");
    set_option_internal_bool(vm, host, node, "__ks_opt_sel", selected);
    set_option_internal_bool(vm, host, node, "__ks_opt_dirty", dirty);
    set_option_internal_bool(vm, host, node, "__ks_opt_attr", attr);
}

fn reset_option_selection_state(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let attr = attr_exists(vm, node, "selected");
    set_option_internal_bool(vm, host, node, "__ks_opt_sel", attr);
    set_option_internal_bool(vm, host, node, "__ks_opt_dirty", false);
    set_option_internal_bool(vm, host, node, "__ks_opt_attr", attr);
}

fn select_display_size(vm: &mut Vm, select: NodeId) -> i64 {
    attr_string(vm, select, "size")
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(1)
}

fn select_selected_index_model(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, select: NodeId) -> i32 {
    let options = super::select::select_options(vm, select);
    if options.is_empty() {
        return -1;
    }
    for &opt in &options {
        let _ = option_effective_selected(vm, host, opt);
    }
    let multiple = attr_exists(vm, select, "multiple");
    if multiple {
        for (i, &opt) in options.iter().enumerate() {
            if option_effective_selected(vm, host, opt) {
                return i as i32;
            }
        }
        return -1;
    }
    for (i, &opt) in options.iter().enumerate().rev() {
        if option_effective_selected(vm, host, opt) {
            return i as i32;
        }
    }
    if select_display_size(vm, select) > 1 {
        return -1;
    }
    for (i, &opt) in options.iter().enumerate() {
        if !attr_exists(vm, opt, "disabled") {
            return i as i32;
        }
    }
    -1
}

pub(super) fn option_selected_get_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selected = match super::select::option_owner_select(vm, node) {
        Some(select) if !attr_exists(vm, select, "multiple") => {
            let options = super::select::select_options(vm, select);
            let index = select_selected_index_model(vm, host, select);
            let pos = options.iter().position(|&o| o == node).map(|i| i as i32);
            pos == Some(index)
        }
        _ => option_effective_selected(vm, host, node),
    };
    Ok(if selected { Value::TRUE } else { Value::FALSE })
}

pub(super) fn option_selected_set_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selected = arg_bool(vm, args, 0);
    match super::select::option_owner_select(vm, node) {
        Some(select) if !attr_exists(vm, select, "multiple") => {
            let options = super::select::select_options(vm, select);
            for &opt in &options {
                set_option_selection_state(vm, host, opt, opt == node && selected, true);
            }
        }
        _ => {
            set_option_selection_state(vm, host, node, selected, true);
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn option_text_get_ext(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state(|s| s.page.text_content(node));
    let collapsed = collapse_whitespace(&text);
    Ok(str_value(vm, &collapsed))
}

fn collapse_whitespace(text: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_ascii_whitespace() {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn option_replace_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId, text: &str) {
    for child in node_children(vm, node) {
        if let Some(parent) = parent_of(vm, child) {
            let _ = dom_remove_child(vm, host, parent, child);
        }
    }
    if !text.is_empty() {
        let text_node = with_state_mut(|s| s.page.create_text_node(text));
        let _ = dom_insert_before(vm, host, node, text_node, None);
    }
}

pub(super) fn option_text_set_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = arg_str(vm, host, args, 0);
    option_replace_text(vm, host, node, &text);
    Ok(Value::UNDEFINED)
}

fn select_option_value(vm: &mut Vm, option: NodeId) -> String {
    super::select::option_value_string(vm, option)
}

unsigned_long_attr_pair!(select_size_get, select_size_set, "size", 0);

pub(super) fn select_value_get_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = super::select::select_options(vm, node);
    let index = select_selected_index_model(vm, host, node);
    if index < 0 || (index as usize) >= options.len() {
        return Ok(str_value(vm, ""));
    }
    let value = select_option_value(vm, options[index as usize]);
    Ok(str_value(vm, &value))
}

pub(super) fn select_value_set_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let wanted = arg_str(vm, host, args, 0);
    let options = super::select::select_options(vm, node);
    let mut found = -1i32;
    for (i, &opt) in options.iter().enumerate() {
        if select_option_value(vm, opt) == wanted {
            found = i as i32;
            break;
        }
    }
    for (i, &opt) in options.iter().enumerate() {
        set_option_selection_state(vm, host, opt, i as i32 == found, false);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn select_selected_index_get_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let index = select_selected_index_model(vm, host, node);
    Ok(Value::from_i32(index))
}

pub(super) fn select_selected_index_set_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let index = arg_i32(vm, host, args, 0);
    let options = super::select::select_options(vm, node);
    let target = (index >= 0 && (index as usize) < options.len()).then_some(index as usize);
    for (i, &opt) in options.iter().enumerate() {
        set_option_selection_state(vm, host, opt, target == Some(i), false);
    }
    Ok(Value::UNDEFINED)
}

fn selected_option_nodes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, select: NodeId) -> Vec<NodeId> {
    let options = super::select::select_options(vm, select);
    let mut selected = Vec::new();
    if attr_exists(vm, select, "multiple") {
        for &opt in &options {
            if option_effective_selected(vm, host, opt) {
                selected.push(opt);
            }
        }
    } else {
        let index = select_selected_index_model(vm, host, select);
        if index >= 0 && (index as usize) < options.len() {
            selected.push(options[index as usize]);
        }
    }
    selected
}

fn selected_options_owner(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Option<NodeId> {
    let owner = get_internal(vm, host, this, "__ks_select_owner")?;
    WaveWindState::unwrap_node(vm, owner)
}

fn selected_options_length_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(select) = selected_options_owner(vm, host, this) else {
        return Ok(Value::from_u32(0));
    };
    let count = selected_option_nodes(vm, host, select).len() as u32;
    Ok(Value::from_u32(count))
}

fn selected_options_index_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
    magic: u16,
) -> Result<Value, JsError> {
    let Some(select) = selected_options_owner(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let nodes = selected_option_nodes(vm, host, select);
    match nodes.get(magic as usize) {
        Some(&node) => Ok(wrap_node(vm, node)),
        None => Ok(Value::UNDEFINED),
    }
}

pub(super) fn select_selected_options_get_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let obj = make_collection_object(vm, false);
    let owner = wrap_node(vm, node);
    set_internal(vm, host, obj, "__ks_select_owner", owner);
    if let Some(id) = obj.as_object() {
        crate::state::install_accessor(
            vm,
            host,
            id,
            "length",
            Some(selected_options_length_get),
            None,
        );
    }
    let count = selected_option_nodes(vm, host, node).len();
    let atom = vm.intern("selectSelectedOption");
    let mut idx = 0u16;
    while usize::from(idx) < count.min(usize::from(u16::MAX)) {
        let getter = vm.register_magic_native(atom, selected_options_index_get, idx);
        let key = Value::from_i32(i32::from(idx));
        let desc = PropDesc {
            value: None,
            writable: None,
            get: Some(getter),
            set: None,
            enumerable: Some(true),
            configurable: Some(true),
        };
        let _ = wind::vm::define_own_property(vm, host, obj, key, &desc)?;
        idx += 1;
    }
    Ok(obj)
}

pub(super) fn select_length_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let len = super::select::select_options(vm, node).len() as u32;
    Ok(Value::from_u32(len))
}

pub(super) fn select_length_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let target = arg_u32(vm, host, args, 0) as usize;
    let mut options = super::select::select_options(vm, node);
    while options.len() < target {
        let option = with_state_mut(|s| s.page.create_element(LocalName::from("option")));
        let _ = dom_insert_before(vm, host, node, option, None);
        options.push(option);
    }
    while options.len() > target {
        let Some(last) = options.pop() else {
            break;
        };
        if let Some(parent) = parent_of(vm, last) {
            let _ = dom_remove_child(vm, host, parent, last);
        } else {
            break;
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn select_named_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let name = arg_str(vm, host, args, 0);
    if name.is_empty() {
        return Ok(Value::NULL);
    }
    let options = super::select::select_options(vm, node);
    for opt in options {
        if attr_string(vm, opt, "id").as_deref() == Some(name.as_str())
            || attr_string(vm, opt, "name").as_deref() == Some(name.as_str())
        {
            return Ok(wrap_node(vm, opt));
        }
    }
    Ok(Value::NULL)
}

pub(super) fn select_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let index = arg_webidl_u32(vm, host, args, 0) as usize;
    let options = super::select::select_options(vm, node);
    match options.get(index) {
        Some(&opt) => Ok(wrap_node(vm, opt)),
        None => Ok(Value::NULL),
    }
}

fn select_from_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Option<NodeId> {
    let owner = get_internal(vm, host, this, "__ks_select_owner")?;
    WaveWindState::unwrap_node(vm, owner)
}

pub(super) fn select_add_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let element_val = arg(args, 0);
    let Some(element) = WaveWindState::unwrap_node(vm, element_val) else {
        return Ok(Value::UNDEFINED);
    };
    let before = arg(args, 1);
    let (parent, reference) = if before.is_nullish() {
        (node, None)
    } else if before.is_number() {
        let options = super::select::select_options(vm, node);
        let idx = before.as_f64().map(|n| n as i32).unwrap_or(-1);
        if idx >= 0 && (idx as usize) < options.len() {
            let target = options[idx as usize];
            (parent_of(vm, target).unwrap_or(node), Some(target))
        } else {
            (node, None)
        }
    } else {
        let before_node = WaveWindState::unwrap_node(vm, before);
        if before_node == Some(element) {
            return Ok(Value::UNDEFINED);
        }
        match before_node {
            Some(target) if parent_of(vm, target).is_some() => {
                (parent_of(vm, target).unwrap_or(node), Some(target))
            }
            _ => (node, None),
        }
    };
    pre_insert_validity(vm, host, parent, element, reference)?;
    dom_insert_before(vm, host, parent, element, reference)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn options_add(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(select) = select_from_collection(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(element) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Ok(Value::UNDEFINED);
    };
    let tag = element_tag(vm, element);
    if !matches!(tag.as_str(), "option" | "optgroup") {
        return Ok(Value::UNDEFINED);
    }
    let before = arg(args, 1);
    let (parent, reference) = if before.is_nullish() {
        (select, None)
    } else if before.is_number() {
        let options = super::select::select_options(vm, select);
        let idx = before.as_f64().map(|n| n as i32).unwrap_or(-1);
        if idx >= 0 && (idx as usize) < options.len() {
            let target = options[idx as usize];
            (parent_of(vm, target).unwrap_or(select), Some(target))
        } else {
            (select, None)
        }
    } else {
        let before_node = WaveWindState::unwrap_node(vm, before);
        if before_node == Some(element) {
            return Ok(Value::UNDEFINED);
        }
        match before_node {
            Some(target) if before.is_object() => {
                (parent_of(vm, target).unwrap_or(select), Some(target))
            }
            _ => (select, None),
        }
    };
    let _ = dom_insert_before(vm, host, parent, element, reference);
    Ok(Value::UNDEFINED)
}

pub(super) fn options_remove(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(select) = select_from_collection(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let index = arg_i32(vm, host, args, 0);
    if index < 0 {
        return Ok(Value::UNDEFINED);
    }
    let options = super::select::select_options(vm, select);
    if let Some(&option) = options.get(index as usize)
        && let Some(parent) = parent_of(vm, option)
    {
        let _ = dom_remove_child(vm, host, parent, option);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn select_remove(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if args.is_empty() {
        if let Some(parent) = parent_of(vm, node) {
            dom_remove_child(vm, host, parent, node)?;
        }
        return Ok(Value::UNDEFINED);
    }
    let index = arg_i32(vm, host, args, 0);
    if index < 0 {
        return Ok(Value::UNDEFINED);
    }
    let options = super::select::select_options(vm, node);
    if let Some(&option) = options.get(index as usize)
        && let Some(parent) = parent_of(vm, option)
    {
        let _ = dom_remove_child(vm, host, parent, option);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn select_options_get_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = super::select::select_options(vm, node);
    let list = node_list_value(vm, host, options, true);
    if let Some(id) = list.as_object() {
        let owner = wrap_node(vm, node);
        set_internal(vm, host, list, "__ks_select_owner", owner);
        crate::state::install_method(vm, host, id, "add", options_add);
        crate::state::install_method(vm, host, id, "remove", options_remove);
    }
    Ok(list)
}

// ---------------------------------------------------------------------------
// Form reset and reset-button click
// ---------------------------------------------------------------------------

fn reset_input_control(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let ty = input_type_kind(vm, node);
    if ty == "checkbox" || ty == "radio" {
        let checked = attr_exists(vm, node, "checked");
        with_state_mut(|s| s.page.set_input_checked(node, checked));
        return;
    }
    let default = attr_string(vm, node, "value").unwrap_or_default();
    if ty == "range" {
        let value = sanitize_range_number(vm, node, &default);
        with_state_mut(|s| s.page.doc.set_range_input_value(node, value));
        let wrapped = wrap_node(vm, node);
        set_internal(vm, host, wrapped, "__ks_range_set", Value::FALSE);
        return;
    }
    if matches!(ty, "hidden" | "button" | "submit" | "image" | "reset") {
        with_state_mut(|s| {
            if let Some(FormControlState::TextInput {
                value,
                selection,
                value_dirty,
                ..
            }) = s.page.doc.ensure_form_control_state(node)
            {
                *value = default.clone();
                *selection = (0, 0);
                *value_dirty = false;
            } else if let Some(FormControlState::Button { label }) =
                s.page.doc.ensure_form_control_state(node)
            {
                *label = default.clone();
            }
            s.page.doc.refresh_form_validity();
        });
        set_selection_direction(vm, host, node, "none");
        return;
    }
    let sanitized = sanitize_value_for_type(vm, node, ty, default);
    with_state_mut(|s| {
        if let Some(FormControlState::TextInput {
            value,
            selection,
            value_dirty,
            ..
        }) = s.page.doc.ensure_form_control_state(node)
        {
            *value = sanitized.clone();
            *selection = (0, 0);
            *value_dirty = false;
        }
        s.page.doc.refresh_form_validity();
    });
    set_selection_direction(vm, host, node, "none");
}

fn reset_form_controls_only(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, form: NodeId) {
    for control in form_controls(vm, form) {
        match element_tag(vm, control).as_str() {
            "input" => reset_input_control(vm, host, control),
            "textarea" => {
                let default = with_state(|s| s.page.text_content(control));
                with_state_mut(|s| {
                    if let Some(FormControlState::TextArea {
                        value,
                        selection,
                        value_dirty,
                        ..
                    }) = s.page.doc.ensure_form_control_state(control)
                    {
                        *value = default.clone();
                        *selection = (0, 0);
                        *value_dirty = false;
                    }
                    s.page.doc.refresh_form_validity();
                });
                set_selection_direction(vm, host, control, "none");
            }
            "select" => {
                let options = super::select::select_options(vm, control);
                for &opt in &options {
                    reset_option_selection_state(vm, host, opt);
                }
                let index = select_selected_index_model(vm, host, control);
                let label = if index >= 0 && (index as usize) < options.len() {
                    with_state(|s| s.page.text_content(options[index as usize]))
                } else {
                    String::new()
                };
                let selected = (index >= 0).then_some(index as usize);
                with_state_mut(|s| {
                    if let Some(FormControlState::Select {
                        selected_index,
                        label: live_label,
                    }) = s.page.doc.form_control_state_mut(control)
                    {
                        *selected_index = selected;
                        *live_label = label.clone();
                    }
                });
                with_state_mut(|s| {
                    s.page.doc.set_select_label(control, Some(&label));
                });
            }
            _ => {}
        }
    }
}

pub(super) fn form_reset_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let not_canceled = super::form_elements::dispatch_form_event(vm, host, node, "reset");
    if not_canceled {
        reset_form_controls_only(vm, host, node);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn control_click_ext(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let tag = element_tag(vm, node);
    let type_attr = attr_string(vm, node, "type");
    let is_reset = if tag == "input" {
        input_type_kind(vm, node) == "reset"
    } else if tag == "button" {
        let ty = type_attr.clone().unwrap_or_default();
        trim_ascii_whitespace(&ty).eq_ignore_ascii_case("reset")
    } else {
        false
    };
    let result = super::html_element::html_click(vm, host, this, args);
    result?;
    if is_reset
        && with_state(|s| s.page.doc.links(node).is_some())
        && let Some(form) = nearest_form(vm, node)
    {
        reset_form_controls_only(vm, host, form);
    }
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Extra prototype members installed after the base bindings
// ---------------------------------------------------------------------------

fn option_ctor_fix(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("option")));
    if let Some(text_arg) = args.first()
        && !text_arg.is_undefined()
    {
        let text = str_of(vm, host, *text_arg);
        if !text.is_empty() {
            let text_node = with_state_mut(|s| s.page.create_text_node(&text));
            with_state_mut(|s| s.page.append_child(node, text_node));
        }
    }
    if let Some(value_arg) = args.get(1)
        && !value_arg.is_undefined()
    {
        let value = str_of(vm, host, *value_arg);
        set_attr_raw(vm, node, "value", &value);
    }
    let default_selected = args.get(2).is_some_and(|v| bool_of(vm, *v));
    if default_selected {
        set_attr_raw(vm, node, "selected", "");
    }
    let selected = args.get(3).is_some_and(|v| bool_of(vm, *v));
    let attr = attr_exists(vm, node, "selected");
    set_option_internal_bool(vm, host, node, "__ks_opt_sel", selected);
    set_option_internal_bool(vm, host, node, "__ks_opt_dirty", false);
    set_option_internal_bool(vm, host, node, "__ks_opt_attr", attr);
    Ok(wrap_node(vm, node))
}

wind_interface! {
    pub(super) fn install_input_extras(vm, host, proto) {
        prop "type" => (input_type_get, input_type_set);
        prop "valueAsNumber" => (input_value_as_number_get, input_value_as_number_set);
        prop "valueAsDate" => (input_value_as_date_get, input_value_as_date_set);
        method "stepUp" => input_step_up;
        method "stepDown" => input_step_down;
        prop "maxLength" => (input_max_length_get, input_max_length_set);
        prop "minLength" => (input_min_length_get, input_min_length_set);
        readonly "list" => input_list_get;
        prop "alpha" => (input_alpha_get, input_alpha_set);
        prop "colorSpace" => (input_color_space_get, input_color_space_set);
        prop "indeterminate" => (input_indeterminate_get, input_indeterminate_set);
        prop "selectionDirection" => (selection_direction_get, selection_direction_set);
        method "setRangeText" => input_set_range_text;
        readonly "labels" => control_labels_get;
        method "click" => control_click_ext;
    }
}

wind_interface! {
    pub(super) fn install_textarea_extras(vm, host, proto) {
        readonly "type" => textarea_type_get;
        prop "maxLength" => (textarea_max_length_get, textarea_max_length_set);
        prop "minLength" => (textarea_min_length_get, textarea_min_length_set);
        prop "selectionDirection" => (selection_direction_get, selection_direction_set);
        method "setRangeText" => input_set_range_text;
        readonly "labels" => control_labels_get;
    }
}

wind_interface! {
    pub(super) fn install_select_extras(vm, host, proto) {
        prop "value" => (select_value_get_ext, select_value_set_ext);
        prop "selectedIndex" => (
            select_selected_index_get_ext,
            select_selected_index_set_ext
        );
        readonly "selectedOptions" => select_selected_options_get_ext;
        readonly "options" => select_options_get_ext;
        prop "length" => (select_length_get, select_length_set);
        method "namedItem" => select_named_item;
        method "item" => select_item;
        method "remove" => select_remove;
        method "add" => select_add_ext;
        readonly "labels" => control_labels_get;
    }
}

wind_interface! {
    pub(super) fn install_option_extras(vm, host, proto) {
        ctor "HTMLOptionElement" => option_ctor_fix;
        prop "selected" => (option_selected_get_ext, option_selected_set_ext);
        prop "text" => (option_text_get_ext, option_text_set_ext);
    }
}

wind_interface! {
    pub(super) fn install_button_extras(vm, host, proto) {
        prop "type" => (button_type_get_ext, button_type_set_ext);
        readonly "labels" => control_labels_get;
        prop "command" => (command_get, command_set);
        prop "commandfor" => (commandfor_get, commandfor_set);
        method "click" => control_click_ext;
    }
}

wind_interface! {
    pub(super) fn install_form_extras(vm, host, proto) {
        readonly "elements" => form_elements_get_ext;
        readonly "length" => form_length_get;
        prop "action" => (form_action_get_ext, form_action_set_ext);
        method "reset" => form_reset_ext;
    }
}

wind_interface! {
    pub(super) fn install_fieldset_extras(vm, host, proto) {
        readonly "type" => fieldset_type_get;
        readonly "form" => fieldset_form_get;
        readonly "elements" => fieldset_elements_get;
        prop "name" => (fieldset_name_get, fieldset_name_set);
        prop "disabled" => (fieldset_disabled_get, fieldset_disabled_set);
    }
}

wind_interface! {
    pub(super) fn install_legend_extras(vm, host, proto) {
        readonly "form" => legend_form_get;
    }
}

wind_interface! {
    pub(super) fn install_label_extras(vm, host, proto) {
        readonly "control" => label_control_get;
    }
}

wind_interface! {
    pub(super) fn install_meter_extras(vm, host, proto) {
        prop "value" => (meter_value_get, meter_value_set);
        prop "min" => (meter_min_get, meter_min_set);
        prop "max" => (meter_max_get, meter_max_set);
        prop "low" => (meter_low_get, meter_low_set);
        prop "high" => (meter_high_get, meter_high_set);
        prop "optimum" => (meter_optimum_get, meter_optimum_set);
        readonly "labels" => control_labels_get;
    }
}

wind_interface! {
    pub(super) fn install_progress_extras(vm, host, proto) {
        prop "value" => (progress_value_get, progress_value_set);
        prop "max" => (progress_max_get, progress_max_set);
        readonly "position" => progress_position_get;
        readonly "labels" => control_labels_get;
    }
}

wind_interface! {
    pub(super) fn install_output_extras(vm, host, proto) {
        prop "value" => (output_value_get, output_value_set);
        readonly "defaultValue" => output_value_get;
        readonly "labels" => control_labels_get;
        readonly "form" => fieldset_form_get;
    }
}

pub(super) fn install_late_tag_extras(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let ready = vm.intern("__ks_late_extras_ready");
    if vm.global_binding(ready).is_some() {
        return;
    }
    vm.declare_global(ready, Value::TRUE, true);
    let protos = with_state(|s| {
        (
            s.protos.tag_protos.get("fieldset").copied(),
            s.protos.tag_protos.get("legend").copied(),
            s.protos.tag_protos.get("meter").copied(),
            s.protos.tag_protos.get("progress").copied(),
        )
    });
    if let Some(proto) = protos.0 {
        install_fieldset_extras(vm, host, proto);
    }
    if let Some(proto) = protos.1 {
        install_legend_extras(vm, host, proto);
    }
    if let Some(proto) = protos.2 {
        install_meter_extras(vm, host, proto);
    }
    if let Some(proto) = protos.3 {
        install_progress_extras(vm, host, proto);
    }
    super::element_ops::install_late_tag_extras(vm, host);
}

pub(super) fn install_form_extras_all(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    crate::register_late_install(install_late_tag_extras);
    let protos = with_state(|s| {
        (
            s.protos.html_input,
            s.protos.html_textarea,
            s.protos.html_select,
            s.protos.html_option,
            s.protos.html_button,
            s.protos.html_form,
            s.protos.html_label,
            s.protos.tag_protos.get("output").copied(),
            s.protos.html_collection,
            s.protos.node_list,
        )
    });
    if let Some(proto) = protos.0 {
        install_input_extras(vm, host, proto);
    }
    if let Some(proto) = protos.1 {
        install_textarea_extras(vm, host, proto);
    }
    if let Some(proto) = protos.2 {
        install_select_extras(vm, host, proto);
    }
    if let Some(proto) = protos.3 {
        install_option_extras(vm, host, proto);
        install_ctor_shared(vm, host, "Option", proto, option_ctor_fix);
    }
    if let Some(proto) = protos.4 {
        install_button_extras(vm, host, proto);
    }
    if let Some(proto) = protos.5 {
        install_form_extras(vm, host, proto);
    }
    if let Some(proto) = protos.6 {
        install_label_extras(vm, host, proto);
    }
    if let Some(proto) = protos.7 {
        install_output_extras(vm, host, proto);
    }
    if let Some(parent) = protos.8 {
        let proto = super::helpers::child_proto(vm, parent);
        super::helpers::declare_hidden_proto(vm, "__ks_form_controls_proto", proto);
        crate::state::install_ctor(
            vm,
            host,
            "HTMLFormControlsCollection",
            proto,
            super::helpers::ctor_illegal,
        );
    }
    if let Some(parent) = protos.9 {
        let proto = super::helpers::child_proto(vm, parent);
        super::helpers::declare_hidden_proto(vm, "__ks_radio_node_list_proto", proto);
        crate::state::install_ctor(
            vm,
            host,
            "RadioNodeList",
            proto,
            super::helpers::ctor_illegal,
        );
    }
}

#[cfg(test)]
#[path = "forms_tests.rs"]
mod tests;
