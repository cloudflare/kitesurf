// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared form-control helpers plus input, textarea, select and option bindings.

use markup5ever::LocalName;
use wave_dom::element::FormControlState;
use wave_dom::{Damage, Document, NodeId};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{make_js_array, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::event_target::dispatch_simple_event;
use super::helpers::{
    arg, arg_bool, arg_i32, arg_str, arg_u32, attr_bool, attr_exists, attr_reflect_get,
    attr_string, bool_of, element_tag, first_child_of, get_internal, get_prop, global_proto,
    global_value, hidden_proto, make_plain_object_with_proto, next_sibling_of, node_list_value,
    parent_of, resolve_url_attr, set_attr_raw, set_bool_attr, set_internal, str_of, str_value,
    this_node, wrap_node, wrap_opt,
};
use super::html_element::{input_type_kind, uncheck_other_radios};
use super::macros::{attr_string_getter, attr_string_setter, bool_attr_getter, bool_attr_setter};
use super::named_props::sync_named_after_attr;

pub(super) fn nearest_form(vm: &mut Vm, node: NodeId) -> Option<NodeId> {
    if let Some(id) = attr_string(vm, node, "form") {
        let root = with_state(|s| s.page.document_root());
        if let Some(form) = with_state(|s| s.page.doc.get_element_by_id(&id))
            && element_tag(vm, form) == "form"
        {
            let _ = root;
            return Some(form);
        }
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

fn label_control_for(page: &WavePage, label: NodeId) -> Option<NodeId> {
    if let Some((_, raw_for)) = page.get_attribute(label, &LocalName::from("for")) {
        let id = raw_for.trim();
        if id.is_empty() {
            return None;
        }
        let root = tree_root(page, label);
        return page
            .get_elements_by_tag_name(root, "*")
            .into_iter()
            .find(|&node| label_matches(page, node, label, id));
    }
    first_labelable_descendant(page, label)
}

fn label_matches(page: &WavePage, node: NodeId, label: NodeId, id: &str) -> bool {
    node != label
        && page
            .get_attribute(node, &LocalName::from("id"))
            .is_some_and(|(_, value)| value == id)
        && labelable_control(page, node)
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

pub(super) fn input_selection(_vm: &Vm, node: NodeId) -> Option<(usize, usize)> {
    with_state(|s| match s.page.doc.form_control_state(node) {
        Some(
            FormControlState::TextInput {
                value, selection, ..
            }
            | FormControlState::TextArea {
                value, selection, ..
            },
        ) => {
            let len = utf16_len(value);
            Some((selection.0.min(len), selection.1.min(len)))
        }
        _ => None,
    })
}

fn call_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    name: &str,
    args: &[Value],
) -> Option<Value> {
    let atom = vm.intern(name);
    let func = wind::vm::get_property(vm, host, obj, atom).ok()?;
    if !wind::vm::is_callable(vm, func) {
        return None;
    }
    vm.call_value(func, obj, args, host).ok()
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
    let _ = call_method(vm, host, range, "setStart", &[node_val, Value::from_i32(0)]);
    let _ = call_method(vm, host, range, "setEnd", &[node_val, Value::from_i32(len)]);
    let selection = crate::web_apis::get_selection(vm, host);
    let _ = call_method(vm, host, selection, "removeAllRanges", &[]);
    let _ = call_method(vm, host, selection, "addRange", &[range]);
}

pub(super) fn input_set_selection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    start: i32,
    end: i32,
) {
    let start = start.max(0) as usize;
    let end = end.max(0) as usize;
    with_state_mut(|s| {
        let len = match s.page.doc.form_control_state(node) {
            Some(
                FormControlState::TextInput { value, .. }
                | FormControlState::TextArea { value, .. },
            ) => utf16_len(value),
            _ => 0,
        };
        s.page
            .doc
            .set_text_input_selection(node, start.min(len), end.min(len));
    });
    sync_document_selection(vm, host, node);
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
    let msg_val = str_value(vm, message);
    set_internal(vm, host, value, "__ks_custom_validity", msg_val);
}

pub(super) fn number_to_string_value(n: f64) -> String {
    if !n.is_finite() {
        return String::new();
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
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

fn control_mutable(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> bool {
    if attr_exists(vm, node, "disabled") || attr_exists(vm, node, "readonly") {
        return false;
    }
    !in_datalist(vm, node) && !in_disabled_fieldset(vm, host, node)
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

fn parse_week_value(raw: &str) -> Option<f64> {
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
    Some(((day + 3) / 7) as f64)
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

fn parse_datetime_local_value(raw: &str) -> Option<f64> {
    let idx = raw.find(['T', ' '])?;
    let date_part = &raw[..idx];
    let time_part = &raw[idx + 1..];
    let days = parse_date_value(date_part)?;
    let secs = parse_time_value(time_part)?;
    Some(days * 86400.0 + secs)
}

fn parse_input_value_for_type(ty: &str, raw: &str) -> Option<f64> {
    match ty {
        "number" | "range" => parse_html_float(raw),
        "date" => parse_date_value(raw),
        "month" => parse_month_value(raw),
        "week" => parse_week_value(raw),
        "time" => parse_time_value(raw),
        "datetime-local" => parse_datetime_local_value(raw),
        _ => None,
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

fn is_plain_text_type(ty: &str) -> bool {
    matches!(ty, "text" | "search" | "url" | "tel" | "password" | "email")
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

fn sanitize_value_for_type(ty: &str, value: String) -> String {
    if is_plain_text_type(ty) && !value.contains(['\r', '\n']) {
        return value;
    }
    sanitize_input_value(ty, &value).unwrap_or(value)
}

fn range_number(vm: &Vm, node: NodeId, attr: &str, fallback: f64) -> f64 {
    attr_string(vm, node, attr)
        .and_then(|raw| parse_html_float(trim_ascii_ws(&raw)))
        .unwrap_or(fallback)
}

fn sanitize_range_number(vm: &Vm, node: NodeId, raw: &str) -> f64 {
    let min = range_number(vm, node, "min", 0.0);
    let max = range_number(vm, node, "max", 100.0).max(min);
    let mut value = parse_html_float(trim_ascii_ws(raw))
        .unwrap_or((min + max) / 2.0)
        .clamp(min, max);
    let step_any = attr_string(vm, node, "step")
        .is_some_and(|s| trim_ascii_ws(&s).eq_ignore_ascii_case("any"));
    if !step_any {
        let step = range_number(vm, node, "step", 1.0);
        let step = if step > 0.0 { step } else { 1.0 };
        value = (min + ((value - min) / step).round() * step).clamp(min, max);
    }
    value
}

fn default_step_for_type(ty: &str) -> f64 {
    match ty {
        "time" | "datetime-local" => 60.0,
        _ => 1.0,
    }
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
    domain.contains('.') && domain.split('.').all(|label| !label.is_empty())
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

fn js_regex_matches(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    pattern: &str,
    value: &str,
) -> Option<bool> {
    let ctor = global_value(vm, host, "RegExp");
    if !wind::vm::is_callable(vm, ctor) {
        return None;
    }
    let pat_val = str_value(vm, pattern);
    let flags = str_value(vm, "v");
    vm.call_value(ctor, Value::UNDEFINED, &[pat_val, flags], host)
        .ok()?;
    let anchored = format!("^(?:{pattern})$");
    let anchored_val = str_value(vm, &anchored);
    let flags = str_value(vm, "v");
    let re = vm
        .call_value(ctor, Value::UNDEFINED, &[anchored_val, flags], host)
        .ok()?;
    let test = get_prop(vm, host, re, "test").ok()?;
    let input = str_value(vm, value);
    let result = vm.call_value(test, re, &[input], host).ok()?;
    Some(bool_of(vm, result))
}

fn pattern_mismatch(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    ty: &str,
    raw: &str,
) -> bool {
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
            .any(|part| js_regex_matches(vm, host, &pattern, part) == Some(false));
    }
    js_regex_matches(vm, host, &pattern, raw) == Some(false)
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
    let step = match step_attr {
        Some(s) => parse_html_float(trim_ascii_ws(&s))
            .filter(|n| *n > 0.0)
            .unwrap_or_else(|| default_step_for_type(ty)),
        None => default_step_for_type(ty),
    };
    let base = min
        .or_else(|| attr_string(vm, node, "value").and_then(|s| parse_input_value_for_type(ty, &s)))
        .unwrap_or(0.0);
    let ratio = (value - base) / step;
    if (ratio - ratio.round()).abs() > 1e-6 {
        flags.step_mismatch = true;
    }
}

fn radio_group_missing(vm: &mut Vm, node: NodeId) -> bool {
    let Some(name) = attr_string(vm, node, "name") else {
        return false;
    };
    if name.is_empty() {
        return false;
    }
    let form = nearest_form(vm, node);
    let root = with_state(|s| tree_root(&s.page, node));
    let inputs = with_state(|s| s.page.get_elements_by_tag_name(root, "input"));
    let mut any_required = false;
    let mut any_checked = false;
    for candidate in inputs {
        if input_type_kind(vm, candidate) != "radio" {
            continue;
        }
        if attr_string(vm, candidate, "name").as_deref() != Some(name.as_str()) {
            continue;
        }
        if nearest_form(vm, candidate) != form {
            continue;
        }
        any_required |= attr_exists(vm, candidate, "required");
        any_checked |= with_state(|s| s.page.input_checked(candidate));
    }
    any_required && !any_checked
}

fn select_value_missing(vm: &mut Vm, node: NodeId) -> bool {
    if !attr_exists(vm, node, "required") {
        return false;
    }
    let options = super::select::select_options(vm, node);
    if options.is_empty() {
        return true;
    }
    let index = super::select::select_selected_index_for(vm, node, &options);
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
            flags.value_missing = attr_exists(vm, node, "required")
                && control_mutable(vm, host, node)
                && effective_empty;
            if !trim_ascii_ws(&raw).is_empty() {
                match ty {
                    "email" => flags.type_mismatch = email_mismatch(vm, node, &raw),
                    "url" => flags.type_mismatch = url::Url::parse(trim_ascii_ws(&raw)).is_err(),
                    _ => {}
                }
            }
            flags.pattern_mismatch = pattern_mismatch(vm, host, node, ty, &raw);
            input_range_step_flags(vm, node, ty, &raw, &mut flags);
            if matches!(ty, "text" | "search" | "url" | "tel" | "email" | "password") {
                apply_length_validity(vm, node, &raw, &mut flags);
            }
        }
    }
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
                    && control_mutable(vm, host, node)
                    && value.is_empty(),
                ..Default::default()
            };
            apply_length_validity(vm, node, &value, &mut flags);
            flags
        }
        "select" => ValidityFlags {
            custom_error,
            value_missing: select_value_missing(vm, node),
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

pub(super) fn form_controls(vm: &mut Vm, form: NodeId) -> Vec<NodeId> {
    let all = with_state(|s| s.page.get_elements_by_tag_name(form, "*"));
    let mut out = Vec::new();
    for node in all {
        let tag = element_tag(vm, node);
        if matches!(
            tag.as_str(),
            "input" | "select" | "textarea" | "button" | "fieldset" | "output" | "object"
        ) {
            out.push(node);
        }
    }
    out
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
        set_empty_input_files(vm, host, this);
    } else {
        set_internal(vm, host, this, "__ks_input_files", value);
    }
    Ok(Value::UNDEFINED)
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
    let value = control_value(vm, node);
    let value = sanitize_value_for_type(ty, value);
    Ok(str_value(vm, &value))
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
        if value.is_empty() {
            set_empty_input_files(vm, host, this);
        }
        return Ok(Value::UNDEFINED);
    }
    if ty == "range" {
        let n = sanitize_range_number(vm, node, &value);
        with_state_mut(|s| {
            s.page.doc.set_range_input_value(node, n);
            s.page.doc.refresh_form_validity();
        });
        return Ok(Value::UNDEFINED);
    }
    let value = sanitize_value_for_type(ty, value);
    let len = utf16_len(&value);
    with_state_mut(|s| {
        s.page.set_input_value(node, &value);
        if ty == "color" {
            apply_color_input_state(&mut s.page.doc, node, &value, len);
            s.page.doc.mark_node_dirty(node, true, true);
            s.page.doc.mark_damage(
                Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT,
            );
            s.page.mark_mutated();
            s.page.doc.set_text_input_selection(node, len, len);
            s.page.doc.refresh_form_validity();
            return;
        }
        let max = match s.page.doc.form_control_state(node) {
            Some(
                FormControlState::TextInput { value, .. }
                | FormControlState::TextArea { value, .. },
            ) => utf16_len(value),
            _ => 0,
        };
        let caret = len.min(max);
        s.page.doc.set_text_input_selection(node, caret, caret);
    });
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
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let checked = with_state(|s| s.page.input_checked(node));
    Ok(if checked { Value::TRUE } else { Value::FALSE })
}

pub(super) fn input_checked_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let checked = arg_bool(vm, args, 0);
    with_state_mut(|s| s.page.set_input_checked(node, checked));
    if checked && input_type_kind(vm, node) == "radio" {
        uncheck_other_radios(vm, node);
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

pub(super) fn input_form_action_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let action = resolve_url_attr(vm, node, "formaction");
    let action = if action.is_empty() {
        with_state(|s| s.url.to_string())
    } else {
        action
    };
    Ok(str_value(vm, &action))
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
    let mut ty = arg_str(vm, host, args, 0);
    ty.make_ascii_lowercase();
    let unchanged = with_state(|s| {
        s.page
            .get_attribute(node, &markup5ever::local_name!("type"))
            .is_some_and(|(_, value)| value == ty.as_str())
    });
    if !unchanged {
        set_attr_raw(vm, node, "type", &ty);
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
    let start = arg_i32(vm, host, args, 0);
    let end = input_selection(vm, node)
        .map(|(_, b)| b as i32)
        .unwrap_or(start);
    input_set_selection(vm, host, node, start, end);
    Ok(Value::UNDEFINED)
}
pub(super) fn selection_end_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let end = arg_i32(vm, host, args, 0);
    let start = input_selection(vm, node)
        .map(|(a, _)| a as i32)
        .unwrap_or(0);
    input_set_selection(vm, host, node, start, end);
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

pub(super) fn input_labels_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let labels = labels_for(vm, node);
    Ok(node_list_value(vm, host, labels, false))
}

pub(super) fn input_set_selection_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let start = arg_i32(vm, host, args, 0);
    let end = if args.get(1).is_some_and(|v| !v.is_undefined()) {
        arg_i32(vm, host, args, 1)
    } else {
        start
    };
    input_set_selection(vm, host, node, start, end);
    Ok(Value::UNDEFINED)
}

pub(super) fn input_select(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let len = utf16_len(&control_value(vm, node)) as i32;
    input_set_selection(vm, host, node, 0, len);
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
    with_state_mut(|s| s.page.set_input_value(node, &value));
    let len = utf16_len(&value) as i32;
    input_set_selection(vm, host, node, len, len);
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
    let rows = attr_string(vm, node, "rows")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(2);
    Ok(Value::from_i32(rows))
}
pub(super) fn textarea_rows_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_u32(vm, host, args, 0);
    set_attr_raw(vm, node, "rows", &n.to_string());
    Ok(Value::UNDEFINED)
}
pub(super) fn textarea_cols_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let cols = attr_string(vm, node, "cols")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(20);
    Ok(Value::from_i32(cols))
}
pub(super) fn textarea_cols_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_u32(vm, host, args, 0);
    set_attr_raw(vm, node, "cols", &n.to_string());
    Ok(Value::UNDEFINED)
}
