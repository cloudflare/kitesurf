// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTMLElement and SVGElement getters, focus helpers and inline event handlers.

use markup5ever::LocalName;
use style::values::computed::{ContentVisibility, Display, Visibility, WhiteSpaceCollapse};
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use wave_dom::NodeId;
use wave_layout::query::absolute_layout_rect;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;
use crate::events::TargetKey;
use crate::state::{install_accessor, with_state, with_state_mut};
use crate::traits::{WaveCharacterData, WaveDocument, WaveElement, WaveGeometry, WaveNode, WavePage};

use super::event_target::{dispatch_event_on, dispatch_simple_event, target_key_for};
use super::form_elements::{ENTER_KEY_HINT_KEYWORDS, INPUT_MODE_KEYWORDS, enum_attr_pair};
use super::helpers::{
    arg, arg_bool, arg_i32, arg_str, attr_bool, attr_exists, attr_reflect_get, attr_string,
    element_tag, ext_dataset, ext_notify_character_data, ext_notify_child_list, ext_rel_list,
    ext_style_decl, get_internal, next_sibling_of, parent_of, prev_sibling_of, remove_attr_raw,
    set_attr_raw, set_bool_attr, set_internal, set_prop, str_of, str_value, this_node,
    throw_dom_exception, wrap_node, wrap_opt,
};
use super::macros::{attr_string_getter, attr_string_setter, bool_attr_getter, bool_attr_setter};
use super::mutation::{dom_insert_before, dom_remove_child};
use super::named_props::sync_named_after_attr;

pub(super) fn html_style_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(ext_style_decl(vm, host, node))
}

pub(super) fn html_style_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    if value.is_nullish() {
        remove_attr_raw(vm, node, "style");
    } else {
        let css = str_of(vm, host, value);
        set_attr_raw(vm, node, "style", &css);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn html_dataset_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(ext_dataset(vm, host, node))
}

pub(super) fn html_rel_list_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(ext_rel_list(vm, host, node))
}

attr_string_getter!(html_title_get, "title");
attr_string_setter!(html_title_set, "title");
attr_string_getter!(html_lang_get, "lang");
attr_string_setter!(html_lang_set, "lang");
pub(super) fn html_dir_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let canonical = attr_string(vm, node, "dir")
        .map(|raw| raw.to_ascii_lowercase())
        .filter(|lower| matches!(lower.as_str(), "ltr" | "rtl" | "auto"))
        .unwrap_or_default();
    Ok(str_value(vm, &canonical))
}
attr_string_setter!(html_dir_set, "dir");
bool_attr_getter!(html_hidden_get, "hidden");
bool_attr_setter!(html_hidden_set, "hidden");
bool_attr_getter!(html_autofocus_get, "autofocus");
bool_attr_setter!(html_autofocus_set, "autofocus");
bool_attr_getter!(html_inert_get, "inert");
bool_attr_setter!(html_inert_set, "inert");
pub(super) fn html_nonce_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(slot) = get_internal(vm, host, this, "__ks_nonce") {
        return Ok(slot);
    }
    Ok(attr_reflect_get(vm, node, "nonce"))
}
pub(super) fn html_nonce_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let _node = this_node(vm, this)?;
    let text = str_of(vm, host, arg(args, 0));
    let val = str_value(vm, &text);
    set_internal(vm, host, this, "__ks_nonce", val);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(html_access_key_get, "accesskey");
attr_string_setter!(html_access_key_set, "accesskey");

enum_attr_pair!(
    html_input_mode_get,
    html_input_mode_set,
    "inputmode",
    INPUT_MODE_KEYWORDS,
    "",
    ""
);
enum_attr_pair!(
    html_enter_key_hint_get,
    html_enter_key_hint_set,
    "enterkeyhint",
    ENTER_KEY_HINT_KEYWORDS,
    "",
    ""
);

pub(super) fn html_access_key_label_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let raw = attr_string(vm, node, "accesskey").unwrap_or_default();
    let mut tokens = raw.split_ascii_whitespace();
    let label = match (tokens.next(), tokens.next()) {
        (Some(tok), None) if tok.chars().count() == 1 => {
            format!("Alt+{}", tok.to_ascii_uppercase())
        }
        _ => String::new(),
    };
    Ok(str_value(vm, &label))
}

/// HTML "rules for parsing integers": leading ASCII whitespace, optional sign, then digits.
pub(super) fn parse_html_integer(raw: &str) -> Option<i64> {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b'\t' | b'\n' | 0x0C | b'\r' | b' ') {
        i += 1;
    }
    let mut negative = false;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        negative = bytes[i] == b'-';
        i += 1;
    }
    let digits_start = i;
    let mut value: i64 = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add(i64::from(bytes[i] - b'0'));
        i += 1;
    }
    if i == digits_start {
        return None;
    }
    Some(if negative { -value } else { value })
}

pub(super) fn html_tab_index_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(raw) = attr_string(vm, node, "tabindex")
        && let Some(n) = parse_html_integer(&raw)
        && n >= i64::from(i32::MIN)
        && n <= i64::from(i32::MAX)
    {
        return Ok(Value::from_i32(n as i32));
    }
    let tag = element_tag(vm, node);
    let default = match tag.as_str() {
        "a" | "area" => attr_exists(vm, node, "href"),
        "button" | "input" | "select" | "textarea" | "iframe" | "object" | "summary" => true,
        _ => false,
    };
    Ok(Value::from_i32(if default { 0 } else { -1 }))
}

pub(super) fn html_tab_index_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_i32(vm, host, args, 0);
    set_attr_raw(vm, node, "tabindex", &n.to_string());
    Ok(Value::UNDEFINED)
}

pub(super) fn html_content_editable_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = match attr_string(vm, node, "contenteditable")
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("" | "true") => "true",
        Some("false") => "false",
        Some("plaintext-only") => "plaintext-only",
        _ => "inherit",
    };
    Ok(str_value(vm, value))
}

pub(super) fn html_content_editable_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0).to_ascii_lowercase();
    match value.as_str() {
        "inherit" => remove_attr_raw(vm, node, "contenteditable"),
        "" | "true" => set_attr_raw(vm, node, "contenteditable", "true"),
        "false" => set_attr_raw(vm, node, "contenteditable", "false"),
        "plaintext-only" => set_attr_raw(vm, node, "contenteditable", "plaintext-only"),
        _ => {
            return Err(super::helpers::throw_dom_exception(
                vm,
                host,
                "SyntaxError",
                "The value provided is not one of 'true', 'false', 'plaintext-only', or 'inherit'.",
            ));
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn content_editable_state(vm: &Vm, node: NodeId) -> Option<bool> {
    let raw = attr_string(vm, node, "contenteditable")?;
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "" | "true" | "plaintext-only" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

pub(super) fn html_is_content_editable(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let mut cur = Some(node);
    while let Some(n) = cur {
        if let Some(state) = content_editable_state(vm, n) {
            return Ok(if state { Value::TRUE } else { Value::FALSE });
        }
        cur = parent_of(vm, n);
    }
    Ok(Value::FALSE)
}

#[derive(Clone, Copy)]
struct InnerTextStyle {
    display: Display,
    visible: bool,
    white_space: WhiteSpaceCollapse,
    content_visibility: ContentVisibility,
}

struct InnerText {
    out: String,
    pending_breaks: usize,
    pending_space: bool,
}

impl InnerText {
    fn new() -> Self {
        Self {
            out: String::new(),
            pending_breaks: 0,
            pending_space: false,
        }
    }

    fn line_break(&mut self, count: usize) {
        if self.out.is_empty() {
            return;
        }
        self.pending_space = false;
        self.pending_breaks = self.pending_breaks.max(count);
    }

    fn hard_break(&mut self) {
        if self.out.is_empty() {
            return;
        }
        self.pending_space = false;
        self.pending_breaks += 1;
    }

    fn space(&mut self) {
        if self.out.is_empty() || self.pending_breaks > 0 {
            return;
        }
        self.pending_space = true;
    }

    fn flush_breaks(&mut self) {
        for _ in 0..self.pending_breaks {
            self.out.push('\n');
        }
        self.pending_breaks = 0;
    }

    fn push_char(&mut self, ch: char) {
        self.flush_breaks();
        if self.pending_space && !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push(' ');
        }
        self.pending_space = false;
        self.out.push(ch);
    }

    fn push_raw(&mut self, text: &str) {
        self.flush_breaks();
        if self.pending_space && !self.out.is_empty() && !text.starts_with('\n') {
            self.out.push(' ');
        }
        self.pending_space = false;
        self.out.push_str(text);
    }

    fn cell_separator(&mut self) {
        self.pending_space = false;
        self.flush_breaks();
        if !self.out.is_empty() && !self.out.ends_with('\n') && !self.out.ends_with('\t') {
            self.out.push('\t');
        }
    }

    fn push_text(&mut self, text: &str, white_space: WhiteSpaceCollapse) {
        match white_space {
            WhiteSpaceCollapse::Collapse => self.push_collapsed(text),
            WhiteSpaceCollapse::PreserveBreaks => self.push_pre_line(text),
            _ => self.push_raw(text),
        }
    }

    fn push_collapsed(&mut self, text: &str) {
        for ch in text.chars() {
            if is_html_space(ch) {
                self.space();
            } else {
                self.push_char(ch);
            }
        }
    }

    fn push_pre_line(&mut self, text: &str) {
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\r' {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                self.hard_break();
            } else if ch == '\n' {
                self.hard_break();
            } else if ch == ' ' || ch == '\t' || ch == '\x0c' {
                self.space();
            } else {
                self.push_char(ch);
            }
        }
    }

    fn finish(self) -> String {
        self.out
    }
}

fn is_html_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0c')
}

fn inner_text_tag(page: &WavePage, node: NodeId) -> String {
    page.local_name(node)
        .map(|name| str::to_ascii_lowercase(name))
        .unwrap_or_default()
}

fn inner_text_style(page: &WavePage, node: NodeId) -> Option<InnerTextStyle> {
    page.doc.with_computed_style(node, |cv| InnerTextStyle {
        display: *cv.get_box().get_display(),
        visible: cv.get_inherited_box().visibility == Visibility::Visible,
        white_space: cv.get_inherited_text().white_space_collapse,
        content_visibility: *cv.get_box().get_content_visibility(),
    })
}

fn inner_text_is_closed_details(page: &WavePage, node: NodeId) -> bool {
    inner_text_tag(page, node) == "details"
        && page.get_attribute(node, &LocalName::from("open")).is_none()
}

fn inner_text_summary_child(page: &WavePage, details: NodeId) -> Option<NodeId> {
    page.child_nodes(details)
        .into_iter()
        .find(|&child| page.node_type(child) == 1 && inner_text_tag(page, child) == "summary")
}

pub(super) fn hidden_by_closed_details(page: &WavePage, node: NodeId) -> bool {
    let mut current = node;
    while let Some(parent) = page.parent_node(current) {
        if inner_text_is_closed_details(page, parent)
            && inner_text_summary_child(page, parent) != Some(current)
        {
            return true;
        }
        current = parent;
    }
    false
}

fn is_skipped_inner_text_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "noscript" | "template" | "head" | "title" | "meta" | "link" | "base"
    )
}

fn has_cell_before(page: &WavePage, node: NodeId) -> bool {
    page.prev_element_sibling(node).is_some_and(|prev| {
        inner_text_style(page, prev)
            .is_some_and(|style| style.display.inside() == DisplayInside::TableCell)
    })
}

fn visit_inner_text_children(
    page: &WavePage,
    node: NodeId,
    tag: &str,
    style: InnerTextStyle,
    out: &mut InnerText,
) {
    if tag == "details" && inner_text_is_closed_details(page, node) {
        if let Some(summary) = inner_text_summary_child(page, node) {
            collect_inner_text_node(page, summary, style, out);
        }
        return;
    }
    for child in page.child_nodes(node) {
        collect_inner_text_node(page, child, style, out);
    }
}

fn collect_inner_text_node(
    page: &WavePage,
    node: NodeId,
    parent: InnerTextStyle,
    out: &mut InnerText,
) {
    match page.node_type(node) {
        3 => {
            if parent.visible {
                let text = page.text_content(node);
                out.push_text(&text, parent.white_space);
            }
        }
        1 => collect_inner_text_element(page, node, out),
        _ => {}
    }
}

fn collect_inner_text_element(page: &WavePage, node: NodeId, out: &mut InnerText) {
    if hidden_by_closed_details(page, node) {
        return;
    }
    let tag = inner_text_tag(page, node);
    if is_skipped_inner_text_tag(&tag) {
        return;
    }
    let Some(style) = inner_text_style(page, node) else {
        return;
    };
    if style.display.is_none() || style.content_visibility == ContentVisibility::Hidden {
        return;
    }
    if tag == "br" {
        out.hard_break();
        return;
    }
    if style.display.is_contents() {
        visit_inner_text_children(page, node, &tag, style, out);
        return;
    }
    let inside = style.display.inside();
    if inside == DisplayInside::TableCell {
        if has_cell_before(page, node) {
            out.cell_separator();
        }
        visit_inner_text_children(page, node, &tag, style, out);
        return;
    }
    if inside == DisplayInside::TableRow {
        out.line_break(1);
        visit_inner_text_children(page, node, &tag, style, out);
        out.line_break(1);
        return;
    }
    if style.display.outside() == DisplayOutside::Block {
        let count = if matches!(tag.as_str(), "p" | "pre") {
            2
        } else {
            1
        };
        out.line_break(count);
        visit_inner_text_children(page, node, &tag, style, out);
        out.line_break(count);
        return;
    }
    visit_inner_text_children(page, node, &tag, style, out);
}

fn inner_text_rendered(page: &WavePage, node: NodeId) -> String {
    if hidden_by_closed_details(page, node) {
        return String::new();
    }
    let Some(style) = inner_text_style(page, node) else {
        return page.text_content(node);
    };
    if style.display.is_none() {
        return page.text_content(node);
    }
    let mut out = InnerText::new();
    collect_inner_text_element(page, node, &mut out);
    out.finish()
}

pub(super) fn html_inner_text_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state_mut(|s| {
        s.page.doc.resolve_styles();
        inner_text_rendered(&s.page, node)
    });
    Ok(str_value(vm, &text))
}

/// Splits on CRLF, CR or LF into `<br>` elements with text nodes between them.
fn rendered_text_fragment_nodes(text: &str) -> Vec<NodeId> {
    let mut nodes = Vec::new();
    let mut run = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' || ch == '\n' {
            if !run.is_empty() {
                let data = std::mem::take(&mut run);
                let node = with_state_mut(|s| s.page.create_text_node(&data));
                nodes.push(node);
            }
            let br = with_state_mut(|s| s.page.create_element(LocalName::from("br")));
            nodes.push(br);
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
        } else {
            run.push(ch);
        }
    }
    if !run.is_empty() {
        let node = with_state_mut(|s| s.page.create_text_node(&run));
        nodes.push(node);
    }
    nodes
}

fn replace_children_with_rendered_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    text: &str,
) {
    for child in super::helpers::node_children(vm, node) {
        let _ = dom_remove_child(vm, host, node, child);
    }
    for child in rendered_text_fragment_nodes(text) {
        let _ = dom_insert_before(vm, host, node, child, None);
    }
}

pub(super) fn html_inner_text_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    let text = if value.is_null() {
        String::new()
    } else {
        str_of(vm, host, value)
    };
    replace_children_with_rendered_text(vm, host, node, &text);
    Ok(Value::UNDEFINED)
}

pub(super) fn html_outer_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    html_inner_text_get(vm, host, this, args)
}

fn merge_adjacent_text_nodes(vm: &mut Vm, first: NodeId, second: NodeId) {
    let first_data = with_state(|s| s.page.data(first).map(str::to_owned).unwrap_or_default());
    let second_data = with_state(|s| s.page.data(second).map(str::to_owned).unwrap_or_default());
    let combined = format!("{first_data}{second_data}");
    let old = with_state_mut(|s| {
        let old = s.page.data(first).map(str::to_owned);
        s.page.set_data(first, &combined);
        old
    });
    ext_notify_character_data(first, old);
    if let Some(parent) = parent_of(vm, second) {
        let prev = prev_sibling_of(vm, second);
        let next = next_sibling_of(vm, second);
        with_state_mut(|s| {
            s.page.remove_child(parent, second);
        });
        ext_notify_child_list(parent, &[], &[second], prev, next);
    }
}

pub(super) fn html_outer_text_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg(args, 0);
    let text = if value.is_null() {
        String::new()
    } else {
        str_of(vm, host, value)
    };
    let Some(parent) = parent_of(vm, node) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "NoModificationAllowedError",
            "The element has no parent.",
        ));
    };
    let next = next_sibling_of(vm, node);
    let prev = prev_sibling_of(vm, node);
    let mut nodes = rendered_text_fragment_nodes(&text);
    if nodes.is_empty() {
        let empty = with_state_mut(|s| s.page.create_text_node(""));
        nodes.push(empty);
    }
    for child in nodes {
        let _ = dom_insert_before(vm, host, parent, child, Some(node));
    }
    let _ = dom_remove_child(vm, host, parent, node);
    if let Some(next) = next
        && let Some(before_next) = prev_sibling_of(vm, next)
        && with_state(|s| s.page.node_type(before_next) == 3)
    {
        merge_adjacent_text_nodes(vm, before_next, next);
    }
    if let Some(prev) = prev
        && with_state(|s| s.page.node_type(prev) == 3)
        && let Some(after_prev) = next_sibling_of(vm, prev)
        && with_state(|s| s.page.node_type(after_prev) == 3)
    {
        merge_adjacent_text_nodes(vm, prev, after_prev);
    }
    Ok(Value::UNDEFINED)
}

// Body and root offsets are measured from the initial containing block origin.
fn offset_parent_origin(page: &WavePage, parent: NodeId) -> (f32, f32) {
    let is_root = page.body_element() == Some(parent) || page.document_element() == Some(parent);
    if !is_root {
        return (0.0, 0.0);
    }
    let tree = page.layout.fragments();
    let Some(frag_id) = tree.fragments_for_node(parent).first().copied() else {
        return (0.0, 0.0);
    };
    let Some(rect) = absolute_layout_rect(tree, frag_id) else {
        return (0.0, 0.0);
    };
    let Some(fragment) = tree.get(frag_id) else {
        return (0.0, 0.0);
    };
    let border = fragment.border(tree);
    (rect.x + border.left, rect.y + border.top)
}

pub(super) fn html_offset_metrics(
    _vm: &mut Vm,
    node: NodeId,
) -> Option<(f32, f32, f32, f32, Option<NodeId>)> {
    with_state_mut(|s| {
        let m = s.page.offset_metrics(node)?;
        let (shift_x, shift_y) = m
            .offset_parent
            .map_or((0.0, 0.0), |parent| offset_parent_origin(&s.page, parent));
        Some((
            (m.offset_left + shift_x).round(),
            (m.offset_top + shift_y).round(),
            m.offset_width.round(),
            m.offset_height.round(),
            m.offset_parent,
        ))
    })
}

pub(super) fn html_offset_width(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let w = html_offset_metrics(vm, node).map(|m| m.2).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(w)))
}
pub(super) fn html_offset_height(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let h = html_offset_metrics(vm, node).map(|m| m.3).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(h)))
}
pub(super) fn html_offset_top(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let top = html_offset_metrics(vm, node).map(|m| m.1).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(top)))
}
pub(super) fn html_offset_left(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let left = html_offset_metrics(vm, node).map(|m| m.0).unwrap_or(0.0);
    Ok(Value::from_number(f64::from(left)))
}
pub(super) fn html_offset_parent(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let parent = html_offset_metrics(vm, node).and_then(|m| m.4);
    Ok(wrap_opt(vm, parent))
}

fn is_focusable_node(page: &WavePage, node: NodeId) -> bool {
    if page.node_type(node) != 1 {
        return false;
    }
    if let Some(style) = inner_text_style(page, node)
        && (style.display.is_none() || !style.visible)
    {
        return false;
    }
    let tag = inner_text_tag(page, node);
    let disabled = page.has_attribute(node, &LocalName::from("disabled"));
    let natural = match tag.as_str() {
        "input" => page_input_type_kind(page, node) != "hidden" && !disabled,
        "textarea" | "select" | "button" => !disabled,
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
    page.get_attribute(node, &LocalName::from("tabindex"))
        .and_then(|(_, value)| value.trim().parse::<i32>().ok())
        .is_some()
}

fn dispatch_focus_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    event_type: &str,
    bubbles: bool,
    related: Option<NodeId>,
) {
    let target_val = wrap_node(vm, node);
    let event =
        crate::web_apis::create_event_obj(vm, host, "FocusEvent", event_type, bubbles, false);
    let related_val = match related {
        Some(other) => wrap_node(vm, other),
        None => Value::NULL,
    };
    let _ = set_prop(vm, host, event, "relatedTarget", related_val);
    let _ = dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event);
}

pub(super) fn html_focus(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let (prev, focusable) = with_state(|s| {
        let page = &s.page;
        (
            page.doc.get_focussed_node_id(),
            is_focusable_node(page, node),
        )
    });
    if !focusable || prev == Some(node) {
        return Ok(Value::UNDEFINED);
    }
    if let Some(old) = prev {
        with_state_mut(|s| s.page.doc.clear_focus());
        dispatch_focus_event(vm, host, old, "blur", false, Some(node));
        dispatch_focus_event(vm, host, old, "focusout", true, Some(node));
        if with_state(|s| s.page.doc.get_focussed_node_id()).is_some() {
            return Ok(Value::UNDEFINED);
        }
    }
    let changed = with_state_mut(|s| s.page.doc.set_focus_to(node));
    if changed {
        dispatch_focus_event(vm, host, node, "focus", false, prev);
        dispatch_focus_event(vm, host, node, "focusin", true, prev);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn html_blur(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let focused = with_state(|s| s.page.doc.get_focussed_node_id());
    if focused == Some(node) {
        with_state_mut(|s| s.page.doc.clear_focus());
        dispatch_focus_event(vm, host, node, "blur", false, None);
        dispatch_focus_event(vm, host, node, "focusout", true, None);
    }
    Ok(Value::UNDEFINED)
}

const KNOWN_INPUT_TYPES: &[&str] = &[
    "text",
    "checkbox",
    "radio",
    "number",
    "range",
    "color",
    "date",
    "month",
    "week",
    "time",
    "datetime-local",
    "hidden",
    "submit",
    "button",
    "reset",
    "password",
    "search",
    "email",
    "url",
    "tel",
    "file",
    "image",
];

fn canonical_input_type(raw: &str) -> &'static str {
    for &known in KNOWN_INPUT_TYPES {
        if raw.eq_ignore_ascii_case(known) {
            return known;
        }
    }
    "text"
}

fn page_input_type_kind(page: &WavePage, node: NodeId) -> &'static str {
    let raw = page
        .get_attribute(node, &markup5ever::local_name!("type"))
        .map(|(_, value)| value.trim())
        .unwrap_or("text");
    canonical_input_type(raw)
}

pub(super) fn input_type_kind(_vm: &Vm, node: NodeId) -> &'static str {
    with_state(|s| page_input_type_kind(&s.page, node))
}

pub(super) fn input_type_of(vm: &Vm, node: NodeId) -> String {
    input_type_kind(vm, node).to_owned()
}

pub(super) fn uncheck_other_radios(vm: &mut Vm, node: NodeId) {
    let name = attr_string(vm, node, "name").unwrap_or_default();
    if name.is_empty() {
        return;
    }
    let root = with_state(|s| s.page.get_root_node(node));
    let candidates = with_state(|s| s.page.get_elements_by_tag_name(root, "input"));
    let mut others = Vec::new();
    for candidate in candidates {
        if candidate != node
            && input_type_kind(vm, candidate) == "radio"
            && attr_string(vm, candidate, "name").as_deref() == Some(name.as_str())
            && with_state(|s| s.page.input_checked(candidate))
        {
            others.push(candidate);
        }
    }
    if !others.is_empty() {
        with_state_mut(|s| {
            for other in others {
                s.page.set_input_checked(other, false);
            }
        });
    }
}

pub(super) fn html_click(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let tag = element_tag(vm, node);
    let input_type = if tag == "input" {
        input_type_kind(vm, node)
    } else {
        ""
    };
    let is_checkbox = input_type == "checkbox";
    let is_radio = input_type == "radio";
    let was_checked = if is_checkbox || is_radio {
        with_state(|s| s.page.input_checked(node))
    } else {
        false
    };
    if is_checkbox {
        with_state_mut(|s| s.page.set_input_checked(node, !was_checked));
    } else if is_radio {
        with_state_mut(|s| s.page.set_input_checked(node, true));
        uncheck_other_radios(vm, node);
    }
    let event = crate::web_apis::create_event_obj(vm, host, "MouseEvent", "click", true, true);
    let _ = set_prop(vm, host, event, "detail", Value::from_i32(1));
    let target_val = wrap_node(vm, node);
    let not_canceled =
        dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event).unwrap_or(true);
    if !not_canceled && (is_checkbox || is_radio) {
        with_state_mut(|s| s.page.set_input_checked(node, was_checked));
    }
    if is_checkbox || is_radio {
        with_state_mut(|s| s.page.doc.refresh_form_validity());
    }
    if not_canceled && (is_checkbox || is_radio) {
        dispatch_simple_event(vm, host, node, "input", true, false);
        dispatch_simple_event(vm, host, node, "change", true, false);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn html_show_popover(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn html_hide_popover(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn html_toggle_popover(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::FALSE)
}

// Inline `on*` event handler properties. Each pair is a pair of bare fn pointers so Wind's
// prototype NativeFn getter/setter IC hits directly.
macro_rules! on_handler_pair {
    ($get:ident, $set:ident, $event:literal) => {
        fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let Some(key) = target_key_for(vm, this) else {
                return Ok(Value::NULL);
            };
            let atom = vm.intern($event);
            Ok(with_state(|s| s.events.get_inline_handler(key, atom)))
        }
        fn $set(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            if let Some(key) = target_key_for(vm, this) {
                let atom = vm.intern($event);
                let handler = args.first().copied().unwrap_or(Value::NULL);
                with_state_mut(|s| s.events.set_inline_handler(key, atom, handler));
            }
            Ok(Value::UNDEFINED)
        }
    };
}

on_handler_pair!(onclick_get, onclick_set, "click");
on_handler_pair!(ondblclick_get, ondblclick_set, "dblclick");
on_handler_pair!(onmousedown_get, onmousedown_set, "mousedown");
on_handler_pair!(onmouseup_get, onmouseup_set, "mouseup");
on_handler_pair!(onmousemove_get, onmousemove_set, "mousemove");
on_handler_pair!(onmouseover_get, onmouseover_set, "mouseover");
on_handler_pair!(onmouseout_get, onmouseout_set, "mouseout");
on_handler_pair!(onmouseenter_get, onmouseenter_set, "mouseenter");
on_handler_pair!(onmouseleave_get, onmouseleave_set, "mouseleave");
on_handler_pair!(onkeydown_get, onkeydown_set, "keydown");
on_handler_pair!(onkeyup_get, onkeyup_set, "keyup");
on_handler_pair!(onkeypress_get, onkeypress_set, "keypress");
on_handler_pair!(oninput_get, oninput_set, "input");
on_handler_pair!(onchange_get, onchange_set, "change");
on_handler_pair!(onfocus_get, onfocus_set, "focus");
on_handler_pair!(onblur_get, onblur_set, "blur");
on_handler_pair!(onsubmit_get, onsubmit_set, "submit");
on_handler_pair!(onreset_get, onreset_set, "reset");
on_handler_pair!(onscroll_get, onscroll_set, "scroll");
on_handler_pair!(onwheel_get, onwheel_set, "wheel");
on_handler_pair!(ontouchstart_get, ontouchstart_set, "touchstart");
on_handler_pair!(ontouchend_get, ontouchend_set, "touchend");
on_handler_pair!(ontouchmove_get, ontouchmove_set, "touchmove");
on_handler_pair!(onpointerdown_get, onpointerdown_set, "pointerdown");
on_handler_pair!(onpointerup_get, onpointerup_set, "pointerup");
on_handler_pair!(onpointermove_get, onpointermove_set, "pointermove");
on_handler_pair!(onload_get, onload_set, "load");
on_handler_pair!(onerror_get, onerror_set, "error");
on_handler_pair!(oncontextmenu_get, oncontextmenu_set, "contextmenu");
on_handler_pair!(onselect_get, onselect_set, "select");
on_handler_pair!(oninvalid_get, oninvalid_set, "invalid");
on_handler_pair!(oncancel_get, oncancel_set, "cancel");
on_handler_pair!(onclose_get, onclose_set, "close");
on_handler_pair!(onanimationend_get, onanimationend_set, "animationend");
on_handler_pair!(ontransitionend_get, ontransitionend_set, "transitionend");
on_handler_pair!(oncopy_get, oncopy_set, "copy");
on_handler_pair!(oncut_get, oncut_set, "cut");
on_handler_pair!(onpaste_get, onpaste_set, "paste");
on_handler_pair!(onbeforematch_get, onbeforematch_set, "beforematch");

pub(super) fn install_event_handler_props(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: ObjectId,
) {
    macro_rules! install_on {
        ($name:literal, $get:ident, $set:ident) => {
            install_accessor(vm, host, proto, $name, Some($get), Some($set));
        };
    }
    install_on!("onclick", onclick_get, onclick_set);
    install_on!("ondblclick", ondblclick_get, ondblclick_set);
    install_on!("onmousedown", onmousedown_get, onmousedown_set);
    install_on!("onmouseup", onmouseup_get, onmouseup_set);
    install_on!("onmousemove", onmousemove_get, onmousemove_set);
    install_on!("onmouseover", onmouseover_get, onmouseover_set);
    install_on!("onmouseout", onmouseout_get, onmouseout_set);
    install_on!("onmouseenter", onmouseenter_get, onmouseenter_set);
    install_on!("onmouseleave", onmouseleave_get, onmouseleave_set);
    install_on!("onkeydown", onkeydown_get, onkeydown_set);
    install_on!("onkeyup", onkeyup_get, onkeyup_set);
    install_on!("onkeypress", onkeypress_get, onkeypress_set);
    install_on!("oninput", oninput_get, oninput_set);
    install_on!("onchange", onchange_get, onchange_set);
    install_on!("onfocus", onfocus_get, onfocus_set);
    install_on!("onblur", onblur_get, onblur_set);
    install_on!("onsubmit", onsubmit_get, onsubmit_set);
    install_on!("onreset", onreset_get, onreset_set);
    install_on!("onscroll", onscroll_get, onscroll_set);
    install_on!("onwheel", onwheel_get, onwheel_set);
    install_on!("ontouchstart", ontouchstart_get, ontouchstart_set);
    install_on!("ontouchend", ontouchend_get, ontouchend_set);
    install_on!("ontouchmove", ontouchmove_get, ontouchmove_set);
    install_on!("onpointerdown", onpointerdown_get, onpointerdown_set);
    install_on!("onpointerup", onpointerup_get, onpointerup_set);
    install_on!("onpointermove", onpointermove_get, onpointermove_set);
    install_on!("onload", onload_get, onload_set);
    install_on!("onerror", onerror_get, onerror_set);
    install_on!("oncontextmenu", oncontextmenu_get, oncontextmenu_set);
    install_on!("onselect", onselect_get, onselect_set);
    install_on!("oninvalid", oninvalid_get, oninvalid_set);
    install_on!("oncancel", oncancel_get, oncancel_set);
    install_on!("onclose", onclose_get, onclose_set);
    install_on!("onanimationend", onanimationend_get, onanimationend_set);
    install_on!("ontransitionend", ontransitionend_get, ontransitionend_set);
    install_on!("oncopy", oncopy_get, oncopy_set);
    install_on!("oncut", oncut_get, oncut_set);
    install_on!("onpaste", onpaste_get, onpaste_set);
    install_on!("onbeforematch", onbeforematch_get, onbeforematch_set);
}
