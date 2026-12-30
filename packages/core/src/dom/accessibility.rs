// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Serialization and DOM traversal for accessibility snapshots.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt;
use std::hash::Hasher;

use rustc_hash::{FxHashMap, FxHashSet};
use serde::de::{self, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use smallvec::SmallVec;
use wasm_bindgen::prelude::*;
use wave_dom::{Document, NodeKind};

use crate::dom::tree::{OuterHtmlBytes, OutputHasher, output_hash_key, output_hasher};
use crate::{DomHandle, NodeHandleMap, NodeId};

// The protocol's integer role id for RootWebArea.
const ROOT_WEB_AREA_ROLE_ID: u32 = 144;
// The engine holds decoded JSON in the outgoing frame plus transient chunks, about 2x the reply.
// Keep that beside the 40 to 60 MB baseline in a 128 MB isolate.
const AX_REPLY_BUDGET_BYTES: usize = 24 * 1024 * 1024;
// Rows nested deeper than this no longer mark a table as a layout table.
const LAYOUT_TABLE_MAX_DEPTH: usize = 4;
// The engine Worker, which other sessions share, builds names from page content as a fallback.
const MAX_ARIA_REFS: usize = 64;
const MAX_AX_NAME_BYTES: usize = 64 * 1024;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

pub(crate) trait JsonSink {
    fn push_str(&mut self, value: &str);

    fn node(&mut self) {}

    fn exceeded(&self) -> bool {
        false
    }
}

impl JsonSink for String {
    fn push_str(&mut self, value: &str) {
        String::push_str(self, value);
    }
}

impl JsonSink for Vec<u8> {
    fn push_str(&mut self, value: &str) {
        self.extend_from_slice(value.as_bytes());
    }
}

#[derive(Default)]
#[cfg(test)]
struct ByteCount(usize);

#[cfg(test)]
impl JsonSink for ByteCount {
    fn push_str(&mut self, value: &str) {
        self.0 += value.len();
    }
}

struct MeasureSink {
    bytes: usize,
    nodes: usize,
    budget: usize,
    hasher: Option<OutputHasher>,
}

impl MeasureSink {
    fn new(key: Option<(u64, u64)>, budget: usize) -> Self {
        Self {
            bytes: 0,
            nodes: 0,
            budget,
            hasher: key.map(output_hasher),
        }
    }

    fn finish_hash(&self) -> Option<u64> {
        self.hasher.as_ref().map(Hasher::finish)
    }
}

impl JsonSink for MeasureSink {
    fn push_str(&mut self, value: &str) {
        self.bytes += value.len();
        if self.bytes > self.budget {
            self.hasher = None;
        } else if let Some(hasher) = &mut self.hasher {
            hasher.write(value.as_bytes());
        }
    }

    fn node(&mut self) {
        self.nodes += 1;
    }

    fn exceeded(&self) -> bool {
        self.bytes > self.budget
    }
}

pub(crate) fn js_ws(c: char) -> bool {
    matches!(c, '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
        '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub(crate) fn js_trim(value: &str) -> &str {
    value.trim_matches(js_ws)
}

pub(crate) fn collapse(value: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for ch in value.chars() {
        if js_ws(ch) {
            space = !out.is_empty();
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(ch);
        }
    }
    out
}

// Like collapse(&parts.join(" ")), but stops at the byte budget; whitespace costs none.
fn collapse_parts(parts: &[&str], budget: usize) -> String {
    let mut out = String::new();
    for part in parts {
        let mut space = !out.is_empty();
        for ch in part.chars() {
            if js_ws(ch) {
                space = !out.is_empty();
                continue;
            }
            if out.len() + usize::from(space) + ch.len_utf8() > budget {
                return out;
            }
            if std::mem::take(&mut space) {
                out.push(' ');
            }
            out.push(ch);
        }
    }
    out
}

pub(crate) fn split_js_ws(value: &str) -> impl Iterator<Item = &str> {
    let trimmed = js_trim(value);
    trimmed
        .split(js_ws)
        .filter(move |part| !part.is_empty() || trimmed.is_empty())
}

/// The leading 53 bits of a radix-prefixed integer, plus what rounding needs from the rest.
#[derive(Default)]
struct FloatBits {
    significant: bool,
    bit_length: usize,
    leading_bits: u64,
    leading_bit_count: u32,
    round_bit: bool,
    sticky: bool,
}

impl FloatBits {
    fn fold(&mut self, bit: bool) {
        if !self.significant && !bit {
            return;
        }
        self.significant = true;
        self.bit_length += 1;
        if self.leading_bit_count < 53 {
            self.leading_bits = (self.leading_bits << 1) | u64::from(bit);
            self.leading_bit_count += 1;
        } else if self.leading_bit_count == 53 {
            self.round_bit = bit;
            self.leading_bit_count += 1;
        } else {
            self.sticky |= bit;
        }
    }
}

pub(crate) fn js_number(value: &str) -> f64 {
    let value = js_trim(value);
    if value.is_empty() {
        return 0.0;
    }
    if let Some(number) = radix_number(value) {
        return number;
    }
    match value {
        "Infinity" | "+Infinity" => f64::INFINITY,
        "-Infinity" => f64::NEG_INFINITY,
        _ if !is_decimal_literal(value) => f64::NAN,
        _ => value.parse().unwrap_or(f64::NAN),
    }
}

/// Reads a `0x`, `0o` or `0b` literal, or returns None when the text has no radix prefix.
fn radix_number(value: &str) -> Option<f64> {
    let (prefix, digits) = value.get(..2).zip(value.get(2..))?;
    let radix = match prefix {
        "0x" | "0X" => 16,
        "0o" | "0O" => 8,
        "0b" | "0B" => 2,
        _ => return None,
    };
    if digits.is_empty() {
        return Some(f64::NAN);
    }
    let bits_per_digit = match radix {
        2 => 1,
        8 => 3,
        _ => 4,
    };
    let mut exact = Some(0_u128);
    let mut bits = FloatBits::default();
    for ch in digits.chars() {
        let Some(digit) = ch.to_digit(radix) else {
            return Some(f64::NAN);
        };
        exact = exact.and_then(|value| {
            value
                .checked_mul(u128::from(radix))
                .and_then(|value| value.checked_add(u128::from(digit)))
        });
        for shift in (0..bits_per_digit).rev() {
            bits.fold(digit & (1 << shift) != 0);
        }
    }
    Some(radix_float(exact, bits))
}

/// Rebuilds the value from the exact accumulator, or from the rounded leading bits.
fn radix_float(exact: Option<u128>, bits: FloatBits) -> f64 {
    if let Some(exact) = exact {
        return exact as f64;
    }
    if bits.bit_length > 1024 {
        return f64::INFINITY;
    }
    let mut leading_bits = bits.leading_bits;
    if bits.round_bit && (bits.sticky || leading_bits & 1 == 1) {
        leading_bits += 1;
    }
    (leading_bits as f64) * 2.0_f64.powi((bits.bit_length - 53) as i32)
}

/// Checks the decimal `Number` grammar: optional sign, digits, fraction, exponent.
fn is_decimal_literal(value: &str) -> bool {
    let bytes = value.as_bytes();
    let mut index = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let mut digits = count_ascii_digits(bytes, &mut index);
    if bytes.get(index) == Some(&b'.') {
        index += 1;
        digits += count_ascii_digits(bytes, &mut index);
    }
    if digits == 0 {
        return false;
    }
    if matches!(bytes.get(index), Some(b'e' | b'E')) {
        index += 1;
        if matches!(bytes.get(index), Some(b'+' | b'-')) {
            index += 1;
        }
        if count_ascii_digits(bytes, &mut index) == 0 {
            return false;
        }
    }
    index == bytes.len()
}

fn count_ascii_digits(bytes: &[u8], index: &mut usize) -> usize {
    let start = *index;
    while bytes.get(*index).is_some_and(u8::is_ascii_digit) {
        *index += 1;
    }
    *index - start
}

pub(crate) fn js_parse_int(value: &str) -> f64 {
    let value = value.trim_start_matches(js_ws);
    let bytes = value.as_bytes();
    let sign = if bytes.first() == Some(&b'-') {
        -1.0
    } else {
        1.0
    };
    let mut i = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let start = i;
    let mut result = 0.0;
    while let Some(digit) = bytes.get(i).filter(|b| b.is_ascii_digit()) {
        result = result * 10.0 + f64::from(*digit - b'0');
        i += 1;
    }
    if i == start {
        f64::NAN
    } else {
        result * sign
    }
}

pub(crate) fn write_number(out: &mut dyn JsonSink, value: f64) {
    if !value.is_finite() {
        out.push_str("null");
    } else if value == 0.0 {
        out.push_str("0");
    } else {
        out.push_str(ryu_js::Buffer::new().format(value));
    }
}

pub(crate) fn write_string(out: &mut dyn JsonSink, value: &str) {
    write_escaped_units(out, value.encode_utf16());
}

fn write_utf16_string(out: &mut dyn JsonSink, value: &[u16]) {
    write_escaped_units(out, value.iter().copied());
}

/// Writes a quoted JSON string from UTF-16 code units, escaping a lone surrogate as JS does.
fn write_escaped_units(out: &mut dyn JsonSink, units: impl Iterator<Item = u16>) {
    let mut units = units.peekable();
    out.push_str("\"");
    while let Some(unit) = units.next() {
        match unit {
            0x0022 => out.push_str("\\\""),
            0x005c => out.push_str("\\\\"),
            0x0008 => out.push_str("\\b"),
            0x000c => out.push_str("\\f"),
            0x000a => out.push_str("\\n"),
            0x000d => out.push_str("\\r"),
            0x0009 => out.push_str("\\t"),
            0x0000..=0x001f => write_utf16_escape(out, unit),
            0xd800..=0xdbff => {
                let paired = units
                    .peek()
                    .is_some_and(|low| (0xdc00..=0xdfff).contains(low));
                if paired {
                    write_surrogate_pair(out, unit, units.next().unwrap_or(unit));
                } else {
                    write_utf16_escape(out, unit);
                }
            }
            0xdc00..=0xdfff => write_utf16_escape(out, unit),
            _ => {
                if let Some(character) = char::from_u32(u32::from(unit)) {
                    out.push_str(character.encode_utf8(&mut [0; 4]));
                }
            }
        }
    }
    out.push_str("\"");
}

fn write_surrogate_pair(out: &mut dyn JsonSink, high: u16, low: u16) {
    let scalar = 0x1_0000 + ((u32::from(high) - 0xd800) << 10) + (u32::from(low) - 0xdc00);
    if let Some(character) = char::from_u32(scalar) {
        out.push_str(character.encode_utf8(&mut [0; 4]));
    }
}

fn write_utf16_escape(out: &mut dyn JsonSink, unit: u16) {
    let encoded = [
        b'\\',
        b'u',
        HEX_DIGITS[usize::from(unit >> 12)],
        HEX_DIGITS[usize::from((unit >> 8) & 15)],
        HEX_DIGITS[usize::from((unit >> 4) & 15)],
        HEX_DIGITS[usize::from(unit & 15)],
    ];
    if let Ok(text) = std::str::from_utf8(&encoded) {
        out.push_str(text);
    }
}

pub(crate) fn abs_url(href: &str, base: &str) -> String {
    let result = if base.is_empty() {
        url::Url::parse(href)
    } else {
        url::Url::parse(base).and_then(|url| url.join(href))
    };
    result.map(|url| url.to_string()).unwrap_or_default()
}

#[derive(Clone)]
enum FormValue {
    String(String),
    Utf16(Vec<u16>),
}

impl FormValue {
    fn as_lossy_str(&self) -> Cow<'_, str> {
        match self {
            Self::String(value) => Cow::Borrowed(value),
            Self::Utf16(value) => Cow::Owned(String::from_utf16_lossy(value)),
        }
    }
}

#[derive(Default)]
struct Request {
    method: Method,
    node_id: Option<u32>,
    ax_id: Option<String>,
    fetch_relatives: bool,
    role: Option<String>,
    accessible_name: Option<String>,
    frame_id: String,
    title: String,
    url: String,
    depth: Option<i32>,
    buffered: bool,
    visibility: bool,
    values: Vec<(u32, FormValue)>,
    checked: Vec<(u32, bool)>,
    selected: Vec<(u32, bool)>,
    /// The focused element and its ancestors, innermost first, as external node ids: Chrome
    /// ignores aria-hidden on each of them.
    focus_path: Vec<u32>,
    /// Elements with their own listener or handler attribute for an event a click fires, which
    /// the tree marks clickable.
    clickable: Vec<u32>,
}

impl<'de> Deserialize<'de> for FormValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FormValueVisitor;
        impl<'de> Visitor<'de> for FormValueVisitor {
            type Value = FormValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a form value string or UTF-16 code units")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<FormValue, E> {
                Ok(FormValue::String(value.to_string()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<FormValue, A::Error> {
                let mut units = Vec::new();
                while let Some(unit) = seq.next_element::<u16>()? {
                    units.push(unit);
                }
                Ok(FormValue::Utf16(units))
            }
        }
        deserializer.deserialize_any(FormValueVisitor)
    }
}

impl<'de> Deserialize<'de> for Request {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct RequestVisitor;
        impl<'de> Visitor<'de> for RequestVisitor {
            type Value = Request;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an accessibility request object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Request, A::Error> {
                let mut request = Request {
                    fetch_relatives: true,
                    ..Request::default()
                };
                let mut method: Option<Method> = None;
                while let Some(key) = map.next_key::<&str>()? {
                    match key {
                        "method" => method = Some(map.next_value()?),
                        "nodeId" => request.node_id = map.next_value()?,
                        "axId" => request.ax_id = map.next_value()?,
                        "fetchRelatives" => request.fetch_relatives = map.next_value()?,
                        "role" => request.role = map.next_value()?,
                        "accessibleName" => request.accessible_name = map.next_value()?,
                        "frameId" => request.frame_id = map.next_value()?,
                        "title" => request.title = map.next_value()?,
                        "url" => request.url = map.next_value()?,
                        "depth" => request.depth = map.next_value()?,
                        "buffered" => request.buffered = map.next_value()?,
                        "visibility" => request.visibility = map.next_value()?,
                        "values" => request.values = map.next_value()?,
                        "checked" => request.checked = map.next_value()?,
                        "selected" => request.selected = map.next_value()?,
                        "focusPath" => request.focus_path = map.next_value()?,
                        "clickable" => request.clickable = map.next_value()?,
                        _ => {
                            let _: IgnoredAny = map.next_value()?;
                        }
                    }
                }
                request.method = method.ok_or_else(|| de::Error::missing_field("method"))?;
                Ok(request)
            }
        }
        deserializer.deserialize_map(RequestVisitor)
    }
}

impl Request {
    /// Reads the request object. Unknown keys are ignored and a repeated key keeps its last
    /// value, as a JSON object map does.
    fn from_json(request_json: &str) -> Result<Self, String> {
        serde_json::from_str(request_json).map_err(|error| error.to_string())
    }
    /// A negative or oversized depth means no limit.
    fn depth_limit(&self) -> Option<u32> {
        self.depth
            .filter(|depth| *depth >= 0)
            .and_then(|depth| u32::try_from(depth).ok())
    }

    /// Only whole-document replies are large enough to stream.
    fn is_streaming(&self) -> bool {
        !self.buffered
            && (self.method == Method::Full
                || (self.method == Method::Query && self.node_id.is_none()))
    }
}

#[derive(Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Method {
    #[default]
    Full,
    Root,
    Children,
    Ancestors,
    Partial,
    Query,
}

#[derive(Clone, Copy, Default)]
struct Inherited {
    aria_hidden: bool,
    hidden: bool,
    text_hidden: bool,
    layout_table: bool,
    list_depth: usize,
    /// Enclosing `<fieldset disabled>` elements that disable this node, counted so the first
    /// `<legend>` of one escapes only that fieldset, as HTML's disabled-ancestor rule says.
    disabled_fieldsets: u32,
    /// A `<select disabled>` or `<optgroup disabled>` holding this node: its options read as
    /// disabled but stay focusable, which is what Chrome reports.
    disabled_choice: bool,
    aria_disabled: bool,
}

// A button input's rendered text belongs to the accessibility tree, not to the
// light DOM. Its identity follows the control even when the value changes.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum AxNode {
    Dom(NodeId),
    InputLabel(NodeId),
}

impl AxNode {
    fn owner(self) -> NodeId {
        match self {
            Self::Dom(id) | Self::InputLabel(id) => id,
        }
    }

    fn key(self) -> u64 {
        let tag = u64::from(matches!(self, Self::InputLabel(_)));
        (u64::from(self.owner().raw()) << 1) | tag
    }
}

/// Whether `ax_id` is the root node id for `frame_id`, without building the string.
fn is_root_ax_id(ax_id: &str, frame_id: &str) -> bool {
    ax_id.strip_prefix("root-") == Some(frame_id)
}

/// Reads a node id only when written without sign or leading zero, as Chrome writes it.
fn canonical_u32(value: &str) -> Option<u32> {
    let bytes = value.as_bytes();
    if bytes.is_empty() || (bytes.len() > 1 && bytes[0] == b'0') {
        return None;
    }
    if !bytes.iter().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse::<u32>().ok()
}

/// Pushes `value`'s decimal digits onto `out` from a stack buffer.
fn push_u32_digits(out: &mut dyn JsonSink, value: u32) {
    let mut buffer = [0u8; 10];
    let mut start = buffer.len();
    let mut rest = value;
    loop {
        start -= 1;
        buffer[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if let Ok(digits) = std::str::from_utf8(&buffer[start..]) {
        out.push_str(digits);
    }
}

/// Writes a JSON string of `value`'s decimal digits, as `nodeId` and `parentId` want.
fn write_u32_string(out: &mut dyn JsonSink, value: u32) {
    out.push_str("\"");
    push_u32_digits(out, value);
    out.push_str("\"");
}

/// Writes the JSON string id of an accessibility node: a node id or a labelled one.
fn write_ax_id(out: &mut dyn JsonSink, node: AxNode, external: u32) {
    if matches!(node, AxNode::InputLabel(_)) {
        out.push_str("\"input-label-");
        push_u32_digits(out, external);
        out.push_str("\"");
    } else {
        write_u32_string(out, external);
    }
}

#[derive(Clone, Copy)]
struct BuildFrame {
    node: AxNode,
    parent: Option<NodeId>,
    inherited: Inherited,
    depth: u32,
}

struct ElementStatus<'a> {
    /// The element's tag name, not its accessible name.
    tag_name: Cow<'a, str>,
    explicit: &'a str,
    role: &'a str,
    reason: Option<&'static str>,
    no_box: bool,
    next: Inherited,
}

#[derive(Default)]
struct AxIndex {
    id_to_node: FxHashMap<String, NodeId>,
    label_for: FxHashMap<String, NodeId>,
    display_none: FxHashSet<u32>,
    invisible: FxHashSet<u32>,
    values: FxHashMap<u32, FormValue>,
    checked: FxHashMap<u32, bool>,
    selected: FxHashMap<u32, bool>,
    focus_path: FxHashSet<u32>,
    clickable: FxHashSet<u32>,
    base_url: String,
    root_ax: Option<NodeId>,
}

struct Context<'a> {
    doc: &'a Document,
    req: &'a Request,
    handles: RefCell<&'a mut NodeHandleMap>,
    index: &'a AxIndex,
    /// The document's dropped aria-hidden marks (`DomHandle::ax_discarded_aria_hidden`), which
    /// outlive this tree so that a mark stays dropped once focus moves on.
    discarded_aria_hidden: &'a RefCell<HashSet<u32>>,
}

fn tag(doc: &Document, id: NodeId) -> Cow<'_, str> {
    match doc.links(id).map(|links| links.kind) {
        Some(NodeKind::Element) => doc.element(id).map_or(Cow::Borrowed(""), |data| {
            let name = &**doc.tag_name(data);
            if !name.is_ascii() {
                return Cow::Owned(name.to_lowercase());
            }
            if name.bytes().any(|byte| byte.is_ascii_uppercase()) {
                Cow::Owned(name.to_ascii_lowercase())
            } else {
                Cow::Borrowed(name)
            }
        }),
        Some(NodeKind::Document) => Cow::Borrowed("#document"),
        Some(NodeKind::ShadowRoot) => Cow::Borrowed("#document-fragment"),
        Some(NodeKind::Text) => Cow::Borrowed("#text"),
        Some(NodeKind::Comment) => Cow::Borrowed("#comment"),
        Some(NodeKind::DocumentType) => Cow::Borrowed("#document-type"),
        Some(NodeKind::ProcessingInstruction) => Cow::Borrowed("#processing-instruction"),
        None => Cow::Borrowed(""),
    }
}

/// Whether `name` is `wanted`, an ASCII lowercase HTML name, without allocating.
fn name_is(name: &str, wanted: &str) -> bool {
    if name.is_ascii() {
        name.eq_ignore_ascii_case(wanted)
    } else {
        name.to_lowercase() == wanted
    }
}

/// Whether id is an element whose lowercase tag name is wanted.
fn tag_is(doc: &Document, id: NodeId, wanted: &str) -> bool {
    doc.element(id)
        .is_some_and(|element| name_is(doc.tag_name(element), wanted))
}

/// Whether `prefix:local` is `wanted`, a lowercase qualified name, without allocating.
fn prefixed_name_is(prefix: &str, local: &str, wanted: &str) -> bool {
    let Some((wanted_prefix, wanted_local)) = wanted.rsplit_once(':') else {
        return false;
    };
    name_is(prefix, wanted_prefix) && name_is(local, wanted_local)
}

fn attr<'a>(doc: &'a Document, id: NodeId, wanted: &str) -> Option<&'a str> {
    let data = doc.element(id)?;
    let pool = doc.attr_pool();
    let attrs = data.attrs(pool);
    for (index, attribute) in attrs.iter().enumerate().rev() {
        let local = &**pool.names.name(attribute.name);
        let matches = match doc.attr_prefix(id, index) {
            Some(prefix) => prefixed_name_is(&**prefix, local, wanted),
            None => name_is(local, wanted),
        };
        if matches {
            return Some(doc.strings().get(attribute.value));
        }
    }
    None
}

fn is_skipped_name(name: &str) -> bool {
    [
        "script", "style", "noscript", "template", "meta", "link", "base", "head", "title",
    ]
    .iter()
    .any(|wanted| name_is(name, wanted))
}

/// Whether the text has a character that collapsed text keeps.
fn has_visible_text(text: &str) -> bool {
    text.chars().any(|ch| !js_ws(ch))
}

fn is_buildable(doc: &Document, id: NodeId) -> bool {
    match doc.links(id).map(|links| links.kind) {
        Some(NodeKind::Text) => doc.text(id).is_some_and(has_visible_text),
        Some(NodeKind::Element) => doc
            .element(id)
            .is_some_and(|element| !is_skipped_name(doc.tag_name(element))),
        _ => false,
    }
}

impl AxIndex {
    #[inline(never)]
    fn new(
        doc: &Document,
        req: &Request,
        display_none: FxHashSet<u32>,
        invisible: FxHashSet<u32>,
    ) -> Self {
        let mut index = Self {
            id_to_node: FxHashMap::default(),
            label_for: FxHashMap::default(),
            display_none,
            invisible,
            values: req
                .values
                .iter()
                .map(|(id, value)| (*id, value.clone()))
                .collect(),
            checked: req.checked.iter().copied().collect(),
            selected: req.selected.iter().copied().collect(),
            focus_path: req.focus_path.iter().copied().collect(),
            clickable: req.clickable.iter().copied().collect(),
            base_url: req.url.clone(),
            root_ax: None,
        };
        index.walk(doc);
        index.root_ax = doc
            .children(doc.root())
            .into_iter()
            .find(|&id| is_buildable(doc, id));
        index
    }

    /// Visits every node and its attached shadow root depth first, in document order.
    fn walk(&mut self, doc: &Document) {
        let mut saw_base = false;
        let mut stack = vec![IndexFrame::new(doc, doc.root())];
        while let Some(frame) = stack.last_mut() {
            if doc.links(frame.id).is_none() {
                stack.pop();
                continue;
            }
            if !frame.entered {
                frame.entered = true;
                let id = frame.id;
                self.record(doc, id, &mut saw_base);
                continue;
            }
            if let Some(child) = frame.next_child {
                frame.next_child = doc.links(child).and_then(|links| links.next_sibling);
                stack.push(IndexFrame::new(doc, child));
                continue;
            }
            if frame.shadow_pending {
                frame.shadow_pending = false;
                if let Some(shadow) = doc.attached_shadow_root_id(frame.id) {
                    stack.push(IndexFrame::new(doc, shadow));
                    continue;
                }
            }
            stack.pop();
        }
    }

    /// Collects the ids, label targets and document base URL the name computation needs.
    fn record(&mut self, doc: &Document, id: NodeId, saw_base: &mut bool) {
        if let Some(id_attr) = attr(doc, id, "id").filter(|value| !value.is_empty()) {
            self.id_to_node.insert(id_attr.into(), id);
        }
        if tag_is(doc, id, "label") {
            if let Some(for_id) = attr(doc, id, "for").filter(|value| !value.is_empty()) {
                self.label_for.entry(for_id.into()).or_insert(id);
            }
        }
        if tag_is(doc, id, "base") && !*saw_base {
            let Some(href) = attr(doc, id, "href").filter(|value| !value.is_empty()) else {
                return;
            };
            *saw_base = true;
            let resolved = abs_url(href, &self.base_url);
            if !resolved.is_empty() {
                self.base_url = resolved;
            }
        }
    }
}

struct IndexFrame {
    id: NodeId,
    next_child: Option<NodeId>,
    shadow_pending: bool,
    entered: bool,
}

impl IndexFrame {
    fn new(doc: &Document, id: NodeId) -> Self {
        Self {
            id,
            next_child: doc.links(id).and_then(|links| links.first_child()),
            shadow_pending: true,
            entered: false,
        }
    }
}

#[derive(Clone, Copy)]
enum ChildStage {
    Start,
    Shadow,
    Light,
}

/// A sibling cursor over a node's buildable children: shadow children first, then light ones.
#[derive(Clone, Copy)]
struct ChildWalk {
    stage: ChildStage,
    next: Option<NodeId>,
}

impl ChildWalk {
    fn new() -> Self {
        Self {
            stage: ChildStage::Start,
            next: None,
        }
    }
}

impl<'a> Context<'a> {
    #[inline(never)]
    fn new(
        doc: &'a Document,
        req: &'a Request,
        handles: &'a mut NodeHandleMap,
        index: &'a AxIndex,
        discarded_aria_hidden: &'a RefCell<HashSet<u32>>,
    ) -> Self {
        Self {
            doc,
            req,
            handles: RefCell::new(handles),
            index,
            discarded_aria_hidden,
        }
    }

    fn id(&self, node: NodeId) -> u32 {
        self.handles.borrow_mut().external_for(node)
    }

    fn resolve(&self, external: u32) -> Option<NodeId> {
        self.handles.borrow().resolve(external)
    }

    fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.doc.links(id)?.parent
    }

    fn text_name(&self, node: AxNode) -> Option<String> {
        match node {
            AxNode::Dom(id) if self.doc.is_text_node(id) => {
                Some(collapse(self.doc.text(id).unwrap_or("")))
            }
            AxNode::Dom(_) => None,
            AxNode::InputLabel(id) => Some(self.input_label(id).unwrap_or("").to_owned()),
        }
    }

    fn input_label(&self, id: NodeId) -> Option<&str> {
        let element = self.doc.element(id)?;
        if !element.ns().is_html() || &**self.doc.tag_name(element) != "input" {
            return None;
        }
        let kind = attr(self.doc, id, "type")?;
        let default = if kind.eq_ignore_ascii_case("submit") {
            "Submit"
        } else if kind.eq_ignore_ascii_case("reset") {
            "Reset"
        } else if kind.eq_ignore_ascii_case("button") {
            ""
        } else {
            return None;
        };
        let text = attr(self.doc, id, "value").unwrap_or(default);
        (!text.is_empty()).then_some(text)
    }

    fn next_buildable_child(&self, parent: NodeId, walk: &mut ChildWalk) -> Option<AxNode> {
        self.doc.links(parent)?;
        loop {
            match walk.stage {
                ChildStage::Start => {
                    walk.stage = ChildStage::Shadow;
                    walk.next = self
                        .doc
                        .attached_shadow_root_id(parent)
                        .and_then(|shadow| self.doc.links(shadow))
                        .and_then(|links| links.first_child());
                    if self.input_label(parent).is_some() {
                        return Some(AxNode::InputLabel(parent));
                    }
                }
                ChildStage::Shadow => {
                    if let Some(child) = walk.next {
                        walk.next = self.doc.links(child).and_then(|links| links.next_sibling);
                        if is_buildable(self.doc, child) {
                            return Some(AxNode::Dom(child));
                        }
                    } else {
                        walk.stage = ChildStage::Light;
                        walk.next = self.doc.links(parent).and_then(|links| links.first_child());
                    }
                }
                ChildStage::Light => {
                    let child = walk.next?;
                    walk.next = self.doc.links(child).and_then(|links| links.next_sibling);
                    if is_buildable(self.doc, child) {
                        return Some(AxNode::Dom(child));
                    }
                }
            }
        }
    }

    fn descendant_inherited(&self, frame: BuildFrame) -> Option<Inherited> {
        let AxNode::Dom(id) = frame.node else {
            return None;
        };
        if self.doc.links(id)?.kind == NodeKind::Text {
            return None;
        }
        let status = self.element_status(id, frame.inherited);
        (!status.no_box).then_some(status.next)
    }

    fn in_select(&self, id: NodeId) -> bool {
        let mut parent = self.parent(id);
        if parent.is_some_and(|id| tag_is(self.doc, id, "optgroup")) {
            parent = parent.and_then(|id| self.parent(id));
        }
        parent.is_some_and(|id| tag_is(self.doc, id, "select"))
    }
}

#[cfg(test)]
pub(crate) fn build_json(dom: &DomHandle, request_json: &str) -> Result<String, String> {
    let request = Request::from_json(request_json)?;
    let visibility = if request.visibility {
        dom.not_rendered_ids()
    } else {
        Default::default()
    };
    let doc = match dom.doc.try_borrow() {
        Ok(doc) => doc,
        Err(_) if request.method == Method::Root => return Err("No document loaded".into()),
        Err(_) => return Ok("{\"nodes\":[]}".into()),
    };
    let mut handles = dom.node_handles.borrow_mut();
    let index = AxIndex::new(
        &doc,
        &request,
        visibility.display_none.into_iter().collect(),
        visibility.invisible.into_iter().collect(),
    );
    let context = Context::new(
        &doc,
        &request,
        &mut handles,
        &index,
        &dom.ax_discarded_aria_hidden,
    );
    let mut count = ByteCount::default();
    context.write_reply(&mut count);
    let mut result = String::with_capacity(count.0);
    context.write_reply(&mut result);
    drop(handles);
    drop(doc);
    Ok(result)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AxBudgetError {
    pub(crate) nodes: usize,
    pub(crate) bytes: usize,
    pub(crate) budget: usize,
}

#[derive(Debug)]
pub(crate) enum AxStartError {
    Request(String),
    NoDocument,
    Random(String),
    InternalState,
    Budget(AxBudgetError),
}

#[wasm_bindgen]
pub struct AxStart {
    budget_error: Option<AxBudgetError>,
    byte_length: usize,
    stream: Option<AxJsonStream>,
    bytes: Option<OuterHtmlBytes>,
}

#[wasm_bindgen]
impl AxStart {
    #[wasm_bindgen(js_name = "budgetError")]
    pub fn budget_error(&self) -> Option<String> {
        self.budget_error.as_ref().map(|error| {
            format!(
                "{{\"nodes\":{},\"bytes\":{},\"budget\":{}}}",
                error.nodes, error.bytes, error.budget
            )
        })
    }

    #[wasm_bindgen(getter, js_name = "byteLength")]
    pub fn byte_length(&self) -> usize {
        self.byte_length
    }

    #[wasm_bindgen(js_name = "takeStream")]
    pub fn take_stream(&mut self) -> Option<AxJsonStream> {
        self.stream.take()
    }

    #[wasm_bindgen(js_name = "takeBytes")]
    pub fn take_bytes(&mut self) -> Option<OuterHtmlBytes> {
        self.bytes.take()
    }
}

#[wasm_bindgen]
pub struct AxJsonStream {
    request: Request,
    index: AxIndex,
    traversal: AxTraversal,
    sink: AxStreamSink,
    expected_hash: u64,
    byte_length: usize,
    emitted: usize,
    torn: bool,
}

#[wasm_bindgen]
impl AxJsonStream {
    #[wasm_bindgen(getter, js_name = "byteLength")]
    pub fn byte_length(&self) -> usize {
        self.byte_length
    }

    #[wasm_bindgen(js_name = "nextChunk")]
    pub fn next_chunk(&mut self, dom: &DomHandle, max: usize) -> &[u8] {
        let remaining = self.remaining();
        if remaining == 0 || self.torn {
            self.sink.clear();
            return &[];
        }
        self.sink.compact();
        let want = max.max(1).min(remaining);
        let last = want == remaining;
        if !self.fill(dom, want, last) {
            return self.tear();
        }
        let unread = self.sink.unread();
        if last && !self.reply_matches_stream(unread) {
            return self.tear();
        }
        let count = want.min(unread);
        if count == 0 {
            return self.tear();
        }
        self.emitted += count;
        self.sink.take(count)
    }
}

impl AxJsonStream {
    #[cfg(test)]
    pub(crate) fn serialized_nodes(&self) -> usize {
        self.sink.serialized_nodes
    }

    fn remaining(&self) -> usize {
        self.byte_length.saturating_sub(self.emitted)
    }

    /// Serializes up to `want` more bytes. The document borrow must not outlive this call.
    fn fill(&mut self, dom: &DomHandle, want: usize, last: bool) -> bool {
        let Ok(doc) = dom.doc.try_borrow() else {
            return false;
        };
        let mut handles = dom.node_handles.borrow_mut();
        let context = Context::new(
            &doc,
            &self.request,
            &mut handles,
            &self.index,
            &dom.ax_discarded_aria_hidden,
        );
        self.traversal.fill(&context, &mut self.sink, want, last)
    }

    /// Confirms the last chunk reproduced the measured reply byte for byte.
    fn reply_matches_stream(&self, unread: usize) -> bool {
        self.traversal.done
            && unread == self.remaining()
            && self.sink.bytes == self.byte_length
            && self.sink.hasher.finish() == self.expected_hash
    }

    fn tear(&mut self) -> &'static [u8] {
        self.torn = true;
        self.traversal.stack.clear();
        self.sink.clear();
        self.index = AxIndex::default();
        &[]
    }
}

struct AxStreamSink {
    pending: Vec<u8>,
    taken: usize,
    bytes: usize,
    byte_limit: usize,
    overflowed: bool,
    hasher: OutputHasher,
    #[cfg(test)]
    serialized_nodes: usize,
}

impl JsonSink for AxStreamSink {
    fn push_str(&mut self, value: &str) {
        self.push_bytes(value.as_bytes());
    }

    fn node(&mut self) {
        #[cfg(test)]
        {
            self.serialized_nodes += 1;
        }
    }
}

impl AxStreamSink {
    fn new(byte_limit: usize, key: (u64, u64)) -> Self {
        Self {
            pending: Vec::new(),
            taken: 0,
            bytes: 0,
            byte_limit,
            overflowed: false,
            hasher: output_hasher(key),
            #[cfg(test)]
            serialized_nodes: 0,
        }
    }

    fn push_bytes(&mut self, value: &[u8]) {
        if self.overflowed {
            return;
        }
        let available = self.byte_limit.saturating_sub(self.bytes);
        let count = value.len().min(available);
        self.bytes += count;
        self.hasher.write(&value[..count]);
        self.pending.extend_from_slice(&value[..count]);
        self.overflowed = count != value.len();
    }

    fn unread(&self) -> usize {
        self.pending.len() - self.taken
    }

    /// Drops what earlier pulls returned, once it is at least half of `pending`. JS has copied
    /// those bytes by the next pull.
    fn compact(&mut self) {
        if self.taken * 2 >= self.pending.len() {
            self.pending.drain(..self.taken);
            self.taken = 0;
        }
    }

    fn take(&mut self, count: usize) -> &[u8] {
        let start = self.taken;
        self.taken += count;
        &self.pending[start..self.taken]
    }

    fn clear(&mut self) {
        self.pending = Vec::new();
        self.taken = 0;
    }
}

enum AxCurrent {
    Root,
    Node(BuildFrame),
}

/// What the streaming traversal resolved for the next turn.
enum Pending {
    Current(AxCurrent),
    /// The node did not match the query; its children were queued instead.
    Skipped,
    /// The traversal is exhausted and the node array can be closed.
    Finished,
    /// The document changed under the traversal, so the reply is torn.
    Failed,
}

struct AxTraversal {
    stack: Vec<ChildCursor>,
    full: bool,
    root_pending: bool,
    current: Option<AxCurrent>,
    opened: bool,
    first: bool,
    done: bool,
}

#[derive(Clone, Copy)]
struct ChildCursor {
    parent: NodeId,
    walk: ChildWalk,
    inherited: Inherited,
}

impl ChildCursor {
    fn new(parent: NodeId, inherited: Inherited) -> Self {
        Self {
            parent,
            walk: ChildWalk::new(),
            inherited,
        }
    }

    fn root(doc: &Document) -> Self {
        Self::new(doc.root(), Inherited::default())
    }
}

/// A depth limit of zero keeps only the root node.
fn initial_stack(doc: &Document, depth_limit: Option<u32>) -> Vec<ChildCursor> {
    if depth_limit == Some(0) {
        Vec::new()
    } else {
        vec![ChildCursor::root(doc)]
    }
}

/// Why a traversal over the document cannot continue.
struct ParentGone;

/// Advances a cursor stack to the next buildable node, popping exhausted cursors.
/// A cursor whose parent left the document is popped and reported, because callers
/// disagree about whether that tears the reply or just ends the walk.
fn advance_cursor(
    context: &Context<'_>,
    stack: &mut Vec<ChildCursor>,
) -> Result<Option<BuildFrame>, ParentGone> {
    loop {
        let depth = u32::try_from(stack.len()).unwrap_or(u32::MAX);
        let Some(cursor) = stack.last_mut() else {
            return Ok(None);
        };
        let parent = cursor.parent;
        let inherited = cursor.inherited;
        if let Some(node) = context.next_buildable_child(parent, &mut cursor.walk) {
            return Ok(Some(BuildFrame {
                node,
                parent: (parent != context.doc.root()).then_some(parent),
                inherited,
                depth,
            }));
        }
        stack.pop();
        if context.doc.links(parent).is_none() {
            return Err(ParentGone);
        }
    }
}

impl AxTraversal {
    fn new(context: &Context<'_>) -> Self {
        let full = context.req.method == Method::Full;
        let stack = if full {
            initial_stack(context.doc, context.req.depth_limit())
        } else {
            vec![ChildCursor::root(context.doc)]
        };
        Self {
            stack,
            full,
            root_pending: full || context.root_matches_query(),
            current: None,
            opened: false,
            first: true,
            done: false,
        }
    }

    fn fill(
        &mut self,
        context: &Context<'_>,
        sink: &mut AxStreamSink,
        target: usize,
        finish: bool,
    ) -> bool {
        if !self.opened {
            sink.push_str("{\"nodes\":[");
            self.opened = true;
        }
        let depth_limit = context.req.depth_limit();
        loop {
            if self.done || (sink.unread() >= target && !finish) {
                return true;
            }
            if self.current.is_none() && self.root_pending {
                self.current = Some(AxCurrent::Root);
            }
            if self.current.is_none() {
                match self.next_pending(context) {
                    Pending::Current(current) => self.current = Some(current),
                    Pending::Skipped => continue,
                    Pending::Finished => {
                        sink.push_str("]}");
                        self.done = true;
                        continue;
                    }
                    Pending::Failed => return false,
                }
            }
            let Some(current) = self.current.take() else {
                return false;
            };
            if !self.write_current(context, sink, current, depth_limit) {
                return false;
            }
            self.first = false;
        }
    }

    /// Resolves what to serialize next, skipping nodes a query does not match.
    fn next_pending(&mut self, context: &Context<'_>) -> Pending {
        let frame = match self.next_frame(context) {
            Ok(Some(frame)) => frame,
            Ok(None) => return Pending::Finished,
            Err(ParentGone) => return Pending::Failed,
        };
        if context.doc.links(frame.node.owner()).is_none() {
            return Pending::Failed;
        }
        if self.full || context.query_matches(frame) {
            return Pending::Current(AxCurrent::Node(frame));
        }
        self.skip_unmatched(context, frame);
        Pending::Skipped
    }

    fn write_current(
        &mut self,
        context: &Context<'_>,
        sink: &mut AxStreamSink,
        current: AxCurrent,
        depth_limit: Option<u32>,
    ) -> bool {
        match current {
            AxCurrent::Root => {
                context.write_root(sink);
                self.root_pending = false;
            }
            AxCurrent::Node(frame) => {
                if !self.first {
                    sink.push_str(",");
                }
                if context.doc.links(frame.node.owner()).is_none() {
                    return false;
                }
                let (has_children, inherited) =
                    context.write_node(sink, frame.node, frame.parent, frame.inherited);
                if has_children
                    && (!self.full || depth_limit.is_none_or(|limit| frame.depth < limit))
                {
                    self.stack
                        .push(ChildCursor::new(frame.node.owner(), inherited));
                }
            }
        }
        !sink.overflowed
    }

    fn skip_unmatched(&mut self, context: &Context<'_>, frame: BuildFrame) {
        if let Some(inherited) = context.descendant_inherited(frame) {
            self.stack
                .push(ChildCursor::new(frame.node.owner(), inherited));
        }
    }

    fn next_frame(&mut self, context: &Context<'_>) -> Result<Option<BuildFrame>, ParentGone> {
        advance_cursor(context, &mut self.stack)
    }
}

impl Context<'_> {
    fn root_matches_query(&self) -> bool {
        self.req
            .role
            .as_deref()
            .is_none_or(|role| role.is_empty() || role == "RootWebArea")
            && self
                .req
                .accessible_name
                .as_deref()
                .is_none_or(|name| name == self.req.title)
    }
}

pub(crate) fn start_accessibility_with_budget(
    dom: &DomHandle,
    request_json: &str,
    budget: usize,
) -> Result<AxStart, AxStartError> {
    let request = Request::from_json(request_json).map_err(AxStartError::Request)?;
    let streaming = request.is_streaming();
    let key = if streaming {
        Some(output_hash_key().map_err(|error| AxStartError::Random(error.to_string()))?)
    } else {
        None
    };
    let visibility = if request.visibility {
        dom.not_rendered_ids()
    } else {
        Default::default()
    };
    let doc = match dom.doc.try_borrow() {
        Ok(doc) => doc,
        Err(_) if request.method == Method::Root => return Err(AxStartError::NoDocument),
        Err(_) => return empty_start(budget),
    };
    let index = AxIndex::new(
        &doc,
        &request,
        visibility.display_none.into_iter().collect(),
        visibility.invisible.into_iter().collect(),
    );
    let mut handles = dom.node_handles.borrow_mut();
    let context = Context::new(
        &doc,
        &request,
        &mut handles,
        &index,
        &dom.ax_discarded_aria_hidden,
    );
    let mut measure = MeasureSink::new(key, budget);
    context.write_reply(&mut measure);
    if measure.bytes > budget {
        return Err(AxStartError::Budget(AxBudgetError {
            nodes: measure.nodes,
            bytes: measure.bytes,
            budget,
        }));
    }
    if streaming {
        let state = stream_state(&context, key, measure)?;
        drop(handles);
        drop(doc);
        return Ok(AxStart {
            budget_error: None,
            byte_length: state.byte_length,
            stream: Some(AxJsonStream {
                request,
                index,
                traversal: state.traversal,
                sink: AxStreamSink::new(state.byte_length, state.stream_key),
                expected_hash: state.expected_hash,
                byte_length: state.byte_length,
                emitted: 0,
                torn: false,
            }),
            bytes: None,
        });
    }
    let mut output = Vec::with_capacity(measure.bytes);
    context.write_reply(&mut output);
    drop(handles);
    drop(doc);
    Ok(buffered_start(output))
}

/// The reply for a request made while no document is loaded.
fn empty_start(budget: usize) -> Result<AxStart, AxStartError> {
    const EMPTY_REPLY: &[u8] = b"{\"nodes\":[]}";
    if EMPTY_REPLY.len() > budget {
        return Err(AxStartError::Budget(AxBudgetError {
            nodes: 0,
            bytes: EMPTY_REPLY.len(),
            budget,
        }));
    }
    Ok(buffered_start(EMPTY_REPLY.to_vec()))
}

fn buffered_start(output: Vec<u8>) -> AxStart {
    AxStart {
        budget_error: None,
        byte_length: output.len(),
        stream: None,
        bytes: Some(OuterHtmlBytes::from_vec(output)),
    }
}

/// The traversal and tear-check state a streamed reply needs, built while the document is borrowed.
struct StreamState {
    traversal: AxTraversal,
    stream_key: (u64, u64),
    expected_hash: u64,
    byte_length: usize,
}

#[inline(never)]
fn stream_state(
    context: &Context<'_>,
    key: Option<(u64, u64)>,
    measure: MeasureSink,
) -> Result<StreamState, AxStartError> {
    let traversal = AxTraversal::new(context);
    let (Some(stream_key), Some(expected_hash)) = (key, measure.finish_hash()) else {
        return Err(AxStartError::InternalState);
    };
    Ok(StreamState {
        traversal,
        stream_key,
        expected_hash,
        byte_length: measure.bytes,
    })
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "accessibilityStream")]
    pub fn accessibility_stream(&self, request_json: &str) -> Result<AxStart, JsError> {
        match start_accessibility_with_budget(self, request_json, AX_REPLY_BUDGET_BYTES) {
            Ok(start) => Ok(start),
            Err(AxStartError::Budget(error)) => Ok(AxStart {
                budget_error: Some(error),
                byte_length: 0,
                stream: None,
                bytes: None,
            }),
            Err(AxStartError::Request(error)) => Err(JsError::new(&error)),
            Err(AxStartError::NoDocument) => Err(JsError::new("No document loaded")),
            Err(AxStartError::Random(error)) => Err(JsError::new(&format!(
                "accessibility stream could not initialize its tear check: {error}"
            ))),
            Err(AxStartError::InternalState) => Err(JsError::new(
                "accessibility stream could not initialize its tear check",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{JsonSink, MeasureSink, output_hash_key};

    #[test]
    fn measure_sink_stops_hashing_after_budget_but_keeps_counting() {
        let key = output_hash_key().expect("hash key generation succeeds");
        let mut sink = MeasureSink::new(Some(key), 3);
        sink.push_str("abc");
        assert!(sink.hasher.is_some());
        sink.push_str("d");
        assert!(sink.hasher.is_none());
        sink.push_str("ef");
        assert_eq!(sink.bytes, 6);
    }
}

#[derive(Clone)]
enum Scalar<'a> {
    String(Cow<'a, str>),
    Utf16(Cow<'a, [u16]>),
    Number(f64),
    Bool(bool),
}

struct Value<'a> {
    kind: &'static str,
    value: Scalar<'a>,
}

struct Property<'a> {
    name: &'static str,
    value: Value<'a>,
}

/// The properties of one node; a node with more than eight spills to the heap.
type PropertyList<'a> = SmallVec<[Property<'a>; 8]>;

impl<'a> Property<'a> {
    fn new(name: &'static str, value: Value<'a>) -> Self {
        Self { name, value }
    }
}

/// Chrome sends one entry per property name, and each site above pushes the winner last: the
/// native state after `aria-*` for checked, disabled, required and readonly, `aria-level` after
/// the tag's own level, and the ARIA value where Core-AAM keeps it (valuemin, valuemax, selected).
fn keep_last_of_each(properties: &mut PropertyList<'_>) {
    let mut index = 0;
    while index < properties.len() {
        let name = properties[index].name;
        if properties[index + 1..]
            .iter()
            .any(|later| later.name == name)
        {
            properties.remove(index);
        } else {
            index += 1;
        }
    }
}

fn string_value<'a>(kind: &'static str, value: Cow<'a, str>) -> Value<'a> {
    Value {
        kind,
        value: Scalar::String(value),
    }
}

fn form_string_value<'a>(kind: &'static str, value: &'a FormValue) -> Value<'a> {
    Value {
        kind,
        value: match value {
            FormValue::String(value) => Scalar::String(Cow::Borrowed(value)),
            FormValue::Utf16(value) => Scalar::Utf16(Cow::Borrowed(value)),
        },
    }
}

fn number_value<'a>(kind: &'static str, value: f64) -> Value<'a> {
    Value {
        kind,
        value: Scalar::Number(value),
    }
}

fn bool_value<'a>(kind: &'static str, value: bool) -> Value<'a> {
    Value {
        kind,
        value: Scalar::Bool(value),
    }
}

fn write_value(out: &mut dyn JsonSink, value: &Value<'_>) {
    out.push_str("{\"type\":");
    write_string(out, value.kind);
    out.push_str(",\"value\":");
    match &value.value {
        Scalar::String(value) => write_string(out, value),
        Scalar::Utf16(value) => write_utf16_string(out, value),
        Scalar::Number(value) => write_number(out, *value),
        Scalar::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
    }
    out.push_str("}");
}

fn write_property(out: &mut dyn JsonSink, property: &Property<'_>) {
    out.push_str("{\"name\":");
    write_string(out, property.name);
    out.push_str(",\"value\":");
    write_value(out, &property.value);
    out.push_str("}");
}

/// The first token of the `role` attribute, or an empty string when it has none.
fn role_attribute<'a>(doc: &'a Document, id: NodeId) -> &'a str {
    attr(doc, id, "role")
        .and_then(|value| split_js_ws(value).next())
        .unwrap_or("")
}

fn input_type(doc: &Document, id: NodeId) -> String {
    attr(doc, id, "type")
        .filter(|v| !v.is_empty())
        .unwrap_or("text")
        .to_lowercase()
}

fn implicit_role(doc: &Document, id: NodeId, name: &str) -> &'static str {
    match name {
        "a" | "area" => {
            if attr(doc, id, "href").is_some() {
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
            if attr(doc, id, "alt") == Some("") {
                "presentation"
            } else {
                "image"
            }
        }
        "input" => match input_type(doc, id).as_str() {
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
            if attr(doc, id, "aria-label").is_some() || attr(doc, id, "aria-labelledby").is_some() {
                "region"
            } else {
                "generic"
            }
        }
        "select" => {
            if attr(doc, id, "multiple").is_some()
                || js_number(attr(doc, id, "size").unwrap_or("0")) > 1.0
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
            if attr(doc, id, "scope") == Some("row") {
                "rowheader"
            } else {
                "columnheader"
            }
        }
        "time" => "time",
        "tr" => "row",
        _ => "generic",
    }
}

// Only form controls carry a disabled state; a disabling ancestor says nothing about the text and
// generic boxes between them, which Chrome leaves unmarked.
fn takes_disabled(name: &str) -> bool {
    matches!(
        name,
        "input" | "textarea" | "select" | "button" | "option" | "optgroup" | "fieldset"
    )
}

fn focusable(doc: &Document, id: NodeId, name: &str) -> bool {
    if attr(doc, id, "disabled").is_some() {
        return false;
    }
    if attr(doc, id, "tabindex").is_some() {
        return true;
    }
    if attr(doc, id, "contenteditable").is_some_and(|v| v != "false") {
        return true;
    }
    match name {
        "a" | "area" => attr(doc, id, "href").is_some(),
        "button" | "input" | "select" | "textarea" | "summary" | "iframe" => true,
        "audio" | "video" => attr(doc, id, "controls").is_some(),
        _ => false,
    }
}

impl<'a> Context<'a> {
    fn text_from_subtree(&self, node: NodeId, exclude: Option<NodeId>) -> String {
        self.text_from_subtree_bounded(node, exclude, MAX_AX_NAME_BYTES)
    }

    fn text_from_subtree_bounded(
        &self,
        node: NodeId,
        exclude: Option<NodeId>,
        budget: usize,
    ) -> String {
        let doc = self.doc;
        let mut parts = Vec::new();
        let mut stack: Vec<NodeId> = doc.children(node).into_iter().rev().collect();
        while let Some(id) = stack.pop() {
            if Some(id) == exclude {
                continue;
            }
            let Some(kind) = doc.links(id).map(|links| links.kind) else {
                continue;
            };
            match kind {
                NodeKind::Text => {
                    if let Some(text) = doc.text(id) {
                        if !text.is_empty() {
                            parts.push(text);
                        }
                    }
                }
                NodeKind::Element => {
                    let Some(element) = doc.element(id) else {
                        continue;
                    };
                    let name = &**doc.tag_name(element);
                    if is_skipped_name(name) || attr(doc, id, "aria-hidden") == Some("true") {
                        continue;
                    }
                    if let Some(label) = attr(doc, id, "aria-label")
                        .map(js_trim)
                        .filter(|v| !v.is_empty())
                    {
                        parts.push(label);
                        continue;
                    }
                    if name_is(name, "img") {
                        if let Some(alt) = attr(doc, id, "alt").filter(|v| !v.is_empty()) {
                            parts.push(alt);
                        }
                        continue;
                    }
                    stack.extend(doc.children(id).into_iter().rev());
                }
                _ => {}
            }
        }
        collapse_parts(&parts, budget)
    }

    fn referenced_text(&self, value: &str) -> String {
        let mut out = String::new();
        let mut seen: FxHashSet<NodeId> = FxHashSet::default();
        for id in split_js_ws(value) {
            if seen.len() >= MAX_ARIA_REFS || out.len() >= MAX_AX_NAME_BYTES {
                break;
            }
            let Some(&node) = self.index.id_to_node.get(id) else {
                continue;
            };
            if !seen.insert(node) || self.doc.links(node).is_none() {
                continue;
            }
            let budget = MAX_AX_NAME_BYTES.saturating_sub(out.len() + usize::from(!out.is_empty()));
            let text = self.text_from_subtree_bounded(node, None, budget);
            if text.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            let remaining = MAX_AX_NAME_BYTES.saturating_sub(out.len());
            if text.len() <= remaining {
                out.push_str(&text);
            } else {
                let mut end = remaining;
                while end > 0 && !text.is_char_boundary(end) {
                    end -= 1;
                }
                out.push_str(&text[..end]);
                break;
            }
        }
        js_trim(&out).to_string()
    }

    fn wrapping_label(&self, node_id: NodeId) -> String {
        let mut parent = self.parent(node_id);
        while let Some(id) = parent {
            let Some(links) = self.doc.links(id) else {
                break;
            };
            // A shadow root's parent is its host, but a label outside the shadow
            // tree does not name a control inside it.
            if links.kind == NodeKind::ShadowRoot {
                break;
            }
            if tag_is(self.doc, id, "label") {
                return self.text_from_subtree(id, Some(node_id));
            }
            parent = self.parent(id);
        }
        String::new()
    }

    /// The accessible name, in the precedence the protocol expects.
    fn name(&self, node: NodeId, name: &str) -> String {
        if let Some(text) = self.labelledby_name(node) {
            return text;
        }
        if let Some(label) = attr(self.doc, node, "aria-label")
            .map(js_trim)
            .filter(|v| !v.is_empty())
        {
            return label.into();
        }
        if let Some(text) = self.markup_name(node, name) {
            return text;
        }
        if let Some(text) = self.control_label(node, name) {
            return text;
        }
        if let Some(text) = self.child_caption_name(node, name) {
            return text;
        }
        if let Some(text) = self.content_name(node, name) {
            return text;
        }
        attr(self.doc, node, "title")
            .map(js_trim)
            .unwrap_or("")
            .into()
    }

    fn labelledby_name(&self, node: NodeId) -> Option<String> {
        let ids = attr(self.doc, node, "aria-labelledby").filter(|value| !value.is_empty())?;
        let text = self.referenced_text(ids);
        (!text.is_empty()).then_some(text)
    }

    /// Names that come from the element's own attributes.
    fn markup_name(&self, node: NodeId, name: &str) -> Option<String> {
        if matches!(name, "img" | "area") {
            if let Some(alt) = attr(self.doc, node, "alt").filter(|value| !value.is_empty()) {
                return Some(alt.into());
            }
        }
        if name != "input" {
            return None;
        }
        let kind = input_type(self.doc, node);
        if matches!(kind.as_str(), "button" | "submit" | "reset") {
            if let Some(value) = attr(self.doc, node, "value").filter(|value| !value.is_empty()) {
                return Some(value.into());
            }
            if kind == "submit" {
                return Some("Submit".into());
            }
            if kind == "reset" {
                return Some("Reset".into());
            }
        }
        if kind == "image" {
            if let Some(alt) = attr(self.doc, node, "alt").filter(|value| !value.is_empty()) {
                return Some(alt.into());
            }
        }
        None
    }

    /// Labels a form control: `<label for>`, an ancestor `<label>`, then placeholder text.
    fn control_label(&self, node: NodeId, name: &str) -> Option<String> {
        if !matches!(name, "input" | "textarea" | "select") {
            return None;
        }
        let labelled = attr(self.doc, node, "id")
            .and_then(|id| self.index.label_for.get(id))
            .copied();
        if let Some(label) = labelled {
            let text = self.text_from_subtree(label, None);
            if !text.is_empty() {
                return Some(text);
            }
        }
        let wrapped = self.wrapping_label(node);
        if !wrapped.is_empty() {
            return Some(wrapped);
        }
        if name == "select" {
            return None;
        }
        attr(self.doc, node, "placeholder")
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    /// `<legend>`, `<caption>`, `<figcaption>` and `<title>` name their parent.
    fn child_caption_name(&self, node: NodeId, name: &str) -> Option<String> {
        let child_name = match name {
            "fieldset" => "legend",
            "table" => "caption",
            "figure" => "figcaption",
            "svg" => "title",
            _ => return None,
        };
        let child = self
            .doc
            .children(node)
            .into_iter()
            .find(|&child| tag_is(self.doc, child, child_name))?;
        Some(self.text_from_subtree(child, None))
    }

    /// Roles whose name may be taken from their subtree.
    fn content_name(&self, node: NodeId, name: &str) -> Option<String> {
        let names_from_contents = matches!(
            name,
            "a" | "button"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "summary"
                | "th"
                | "td"
                | "option"
                | "figcaption"
                | "label"
                | "legend"
        ) || matches!(
            role_attribute(self.doc, node),
            "button"
                | "cell"
                | "checkbox"
                | "columnheader"
                | "gridcell"
                | "heading"
                | "link"
                | "menuitem"
                | "menuitemcheckbox"
                | "menuitemradio"
                | "option"
                | "radio"
                | "row"
                | "rowheader"
                | "switch"
                | "tab"
                | "tooltip"
                | "treeitem"
        );
        if !names_from_contents {
            return None;
        }
        let text = self.text_from_subtree(node, None);
        (!text.is_empty()).then_some(text)
    }

    fn description(&self, node: NodeId) -> String {
        if let Some(value) = attr(self.doc, node, "aria-describedby").filter(|v| !v.is_empty()) {
            let text = self.referenced_text(value);
            if !text.is_empty() {
                return text;
            }
        }
        attr(self.doc, node, "aria-description")
            .map(js_trim)
            .unwrap_or("")
            .into()
    }

    /// The label of the option a closed `<select>` shows: live state first, then markup.
    fn selected_option(&self, select: NodeId) -> Option<String> {
        let options = self.select_options(select);
        let chosen = match self.live_selection(&options) {
            Some(live) => live,
            None => self
                .marked_option(&options)
                .or_else(|| self.default_selected_option(select)),
        }?;
        Some(self.option_label(chosen))
    }

    /// Every `<option>` in the select, including the ones inside `<optgroup>`s.
    fn select_options(&self, select: NodeId) -> Vec<NodeId> {
        let mut options = Vec::new();
        for child in self.doc.children(select) {
            if tag_is(self.doc, child, "option") {
                options.push(child);
            } else if tag_is(self.doc, child, "optgroup") {
                options.extend(
                    self.doc
                        .children(child)
                        .into_iter()
                        .filter(|&node| tag_is(self.doc, node, "option")),
                );
            }
        }
        options
    }

    /// The live selection. `None` means the request carried no state for these options;
    /// `Some(None)` means it did, and nothing was selected.
    fn live_selection(&self, options: &[NodeId]) -> Option<Option<NodeId>> {
        let tracked = options
            .iter()
            .any(|&node| self.index.selected.contains_key(&self.id(node)));
        if !tracked {
            return None;
        }
        Some(
            options
                .iter()
                .copied()
                .find(|&node| self.index.selected.get(&self.id(node)) == Some(&true)),
        )
    }

    fn marked_option(&self, options: &[NodeId]) -> Option<NodeId> {
        options
            .iter()
            .rev()
            .copied()
            .find(|&node| attr(self.doc, node, "selected").is_some())
    }

    /// A dropdown with no selection shows its first enabled option; a listbox shows none.
    fn default_selected_option(&self, select: NodeId) -> Option<NodeId> {
        if js_parse_int(attr(self.doc, select, "size").unwrap_or("")) > 1.0 {
            return None;
        }
        for child in self.doc.children(select) {
            if attr(self.doc, child, "disabled").is_some() {
                continue;
            }
            if tag_is(self.doc, child, "option") {
                return Some(child);
            }
            if tag_is(self.doc, child, "optgroup") {
                let option = self.doc.children(child).into_iter().find(|&node| {
                    tag_is(self.doc, node, "option") && attr(self.doc, node, "disabled").is_none()
                });
                if option.is_some() {
                    return option;
                }
            }
        }
        None
    }

    fn option_label(&self, option: NodeId) -> String {
        attr(self.doc, option, "label")
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.text_from_subtree(option, None))
    }

    fn value(&self, node: NodeId, name: &str) -> Option<Value<'a>> {
        let live = self.index.values.get(&self.id(node));
        if name == "input" {
            if matches!(input_type(self.doc, node).as_str(), "range" | "number") {
                let value = live
                    .map(FormValue::as_lossy_str)
                    .or_else(|| attr(self.doc, node, "value").map(Cow::Borrowed));
                if let Some(value) = value.filter(|value| !value.is_empty()) {
                    return Some(number_value("number", js_number(&value)));
                }
            } else if let Some(value) = live {
                return Some(form_string_value("string", value));
            } else if let Some(value) = attr(self.doc, node, "value") {
                return Some(string_value("string", Cow::Borrowed(value)));
            }
        }
        if name == "select" && attr(self.doc, node, "multiple").is_none() {
            if let Some(label) = self.selected_option(node) {
                return Some(string_value("string", Cow::Owned(label)));
            }
        }
        if attr(self.doc, node, "contenteditable").is_some_and(|v| v.to_lowercase() != "false") {
            let text = self.text_from_subtree(node, None);
            return Some(string_value("string", Cow::Owned(text)));
        }
        if name == "textarea" {
            if let Some(value) = live {
                return Some(form_string_value("string", value));
            }
            let text = self.text_from_subtree(node, None);
            if !text.is_empty() {
                return Some(string_value("string", Cow::Owned(text)));
            }
        }
        if let Some(value) = attr(self.doc, node, "aria-valuenow")
            .map(js_number)
            .filter(|n| n.is_finite())
        {
            return Some(number_value("number", value));
        }
        attr(self.doc, node, "aria-valuetext")
            .filter(|v| !v.is_empty())
            .map(|v| string_value("string", Cow::Borrowed(v)))
    }

    fn properties(
        &self,
        node: NodeId,
        name: &str,
        role: &str,
        inherited: Inherited,
    ) -> PropertyList<'a> {
        let mut properties = PropertyList::new();
        self.identity_properties(&mut properties, node, name, role, inherited);
        self.state_properties(&mut properties, node, name, inherited);
        self.value_properties(&mut properties, node, name);
        keep_last_of_each(&mut properties);
        properties
    }

    /// What the element is: heading level, URL, focusability and access key.
    fn identity_properties(
        &self,
        out: &mut PropertyList<'a>,
        node: NodeId,
        name: &str,
        role: &str,
        inherited: Inherited,
    ) {
        let depth = inherited.list_depth;
        if name.len() == 2 && name.starts_with('h') {
            if let Some(level @ b'1'..=b'6') = name.as_bytes().get(1).copied() {
                out.push(Property::new(
                    "level",
                    number_value("integer", f64::from(level - b'0')),
                ));
            }
        }
        let aria_level = attr(self.doc, node, "aria-level");
        if let Some(level) = aria_level.map(js_number).filter(|level| level.is_finite()) {
            out.push(Property::new("level", number_value("integer", level)));
        }
        if role == "listitem" && aria_level.is_none() && depth > 0 {
            out.push(Property::new(
                "level",
                number_value("integer", depth as f64),
            ));
        }

        let url_attribute = match role {
            "link" => Some("href"),
            _ if name == "img" => Some("src"),
            _ => None,
        };
        if let Some(raw) = url_attribute.and_then(|attribute| attr(self.doc, node, attribute)) {
            let resolved = abs_url(raw, &self.index.base_url);
            let url = if resolved.is_empty() {
                Cow::Borrowed(raw)
            } else {
                Cow::Owned(resolved)
            };
            out.push(Property::new("url", string_value("string", url)));
        }

        // A disabled fieldset takes focus from its descendants; aria-disabled does not, and an
        // option keeps the focusability its own select decides (option_focusable).
        let is_focusable = match name {
            "option" => self.option_focusable(node),
            _ => inherited.disabled_fieldsets == 0 && focusable(self.doc, node, name),
        };
        if is_focusable {
            out.push(Property::new(
                "focusable",
                bool_value("booleanOrUndefined", true),
            ));
        }
        // html and body are skipped: pages hang delegated listeners there, and a clickable root
        // claims every click. A framework's root container (React's div#root) is still flagged.
        if !matches!(name, "html" | "body") && self.index.clickable.contains(&self.id(node)) {
            out.push(Property::new("clickable", bool_value("boolean", true)));
        }

        if let Some(key) = attr(self.doc, node, "accesskey").filter(|value| !value.is_empty()) {
            if attr(self.doc, node, "aria-keyshortcuts").is_none_or(str::is_empty) {
                out.push(Property::new(
                    "keyshortcuts",
                    string_value("string", Cow::Owned(format!("Ctrl+Alt+{key}"))),
                ));
            }
        }
    }

    /// ARIA and HTML state flags, in the order the protocol serializes them.
    fn state_properties(
        &self,
        out: &mut PropertyList<'a>,
        node: NodeId,
        name: &str,
        inherited: Inherited,
    ) {
        for (property, aria) in [
            ("expanded", "aria-expanded"),
            ("disabled", "aria-disabled"),
            ("required", "aria-required"),
            ("readonly", "aria-readonly"),
            ("selected", "aria-selected"),
            ("modal", "aria-modal"),
            ("multiline", "aria-multiline"),
            ("multiselectable", "aria-multiselectable"),
            ("atomic", "aria-atomic"),
            ("busy", "aria-busy"),
        ] {
            match attr(self.doc, node, aria) {
                Some("true") => out.push(Property::new(property, bool_value("boolean", true))),
                Some("false") => out.push(Property::new(property, bool_value("boolean", false))),
                _ => {}
            }
        }
        for (property, aria) in [("checked", "aria-checked"), ("pressed", "aria-pressed")] {
            if let Some(value @ ("true" | "false" | "mixed")) = attr(self.doc, node, aria) {
                out.push(Property::new(
                    property,
                    string_value("tristate", Cow::Borrowed(value)),
                ));
            }
        }

        if matches!(name, "input" | "textarea" | "select" | "button") {
            for property in ["disabled", "required", "readonly"] {
                if attr(self.doc, node, property).is_some() {
                    out.push(Property::new(property, bool_value("boolean", true)));
                }
            }
        }
        // Chrome reports the state the element is in, not only the attribute it carries: a
        // disabled fieldset, select or optgroup disables what it holds, and so does aria-disabled.
        let inherited_disabled = inherited.disabled_fieldsets > 0
            || (inherited.disabled_choice && matches!(name, "option" | "optgroup"))
            || inherited.aria_disabled;
        if inherited_disabled && attr(self.doc, node, "disabled").is_none() && takes_disabled(name)
        {
            out.push(Property::new("disabled", bool_value("boolean", true)));
        }
        if name == "option" && attr(self.doc, node, "disabled").is_some() {
            out.push(Property::new("disabled", bool_value("boolean", true)));
        }
        if name == "input" && matches!(input_type(self.doc, node).as_str(), "checkbox" | "radio") {
            let checked = self.index.checked.get(&self.id(node)).copied();
            let checked = checked.unwrap_or_else(|| attr(self.doc, node, "checked").is_some());
            out.push(Property::new(
                "checked",
                string_value(
                    "tristate",
                    Cow::Borrowed(if checked { "true" } else { "false" }),
                ),
            ));
        }
        if name == "option"
            && attr(self.doc, node, "aria-selected").is_none()
            && self.option_is_selected(node)
        {
            out.push(Property::new("selected", bool_value("boolean", true)));
        }
        if name == "details" && attr(self.doc, node, "open").is_some() {
            out.push(Property::new("expanded", bool_value("boolean", true)));
        }
        if let Some(value) = attr(self.doc, node, "aria-haspopup")
            .filter(|value| !value.is_empty() && *value != "false")
        {
            out.push(Property::new(
                "hasPopup",
                string_value(
                    "token",
                    Cow::Borrowed(if value == "true" { "menu" } else { value }),
                ),
            ));
        }
    }

    /// ARIA value and position attributes, then a range input's own bounds.
    fn value_properties(&self, out: &mut PropertyList<'a>, node: NodeId, name: &str) {
        for (property, aria) in [
            ("keyshortcuts", "aria-keyshortcuts"),
            ("roledescription", "aria-roledescription"),
            ("autocomplete", "aria-autocomplete"),
            ("orientation", "aria-orientation"),
            ("live", "aria-live"),
            ("relevant", "aria-relevant"),
            ("placeholder", "aria-placeholder"),
            ("valuetext", "aria-valuetext"),
        ] {
            if let Some(value) = attr(self.doc, node, aria).filter(|value| !value.is_empty()) {
                out.push(Property::new(
                    property,
                    string_value("string", Cow::Borrowed(value)),
                ));
            }
        }

        for (property, aria) in [
            ("valuemin", "aria-valuemin"),
            ("valuemax", "aria-valuemax"),
            ("valuenow", "aria-valuenow"),
            ("setsize", "aria-setsize"),
            ("posinset", "aria-posinset"),
            ("colcount", "aria-colcount"),
            ("rowcount", "aria-rowcount"),
            ("colindex", "aria-colindex"),
            ("rowindex", "aria-rowindex"),
            ("colspan", "aria-colspan"),
            ("rowspan", "aria-rowspan"),
        ] {
            if let Some(value) = attr(self.doc, node, aria)
                .map(js_number)
                .filter(|value| value.is_finite())
            {
                out.push(Property::new(property, number_value("integer", value)));
            }
        }

        if name == "input" && matches!(input_type(self.doc, node).as_str(), "range" | "number") {
            // HTML-AAM declares no conflict for these, so Core-AAM keeps the ARIA value: Chrome
            // reports aria-valuemin over min, where native checked wins over aria-checked.
            for (property, attribute, aria) in [
                ("valuemin", "min", "aria-valuemin"),
                ("valuemax", "max", "aria-valuemax"),
                ("valuenow", "value", ""),
            ] {
                if !aria.is_empty() && attr(self.doc, node, aria).is_some() {
                    continue;
                }
                if let Some(value) = attr(self.doc, node, attribute)
                    .map(js_number)
                    .filter(|value| value.is_finite())
                {
                    out.push(Property::new(property, number_value("number", value)));
                }
            }
        }
    }

    fn option_is_selected(&self, node: NodeId) -> bool {
        self.index
            .selected
            .get(&self.id(node))
            .copied()
            .unwrap_or_else(|| attr(self.doc, node, "selected").is_some())
    }

    /// An option of a select is focusable in the tree though the DOM never focuses it. A disabled
    /// option or optgroup takes that away, even with a tabindex; a disabled select does not.
    fn option_focusable(&self, node: NodeId) -> bool {
        let parent = self.parent(node);
        let group_disabled = parent.is_some_and(|group| {
            tag_is(self.doc, group, "optgroup") && attr(self.doc, group, "disabled").is_some()
        });
        if group_disabled || attr(self.doc, node, "disabled").is_some() {
            return false;
        }
        self.in_select(node) || focusable(self.doc, node, "option")
    }
}

/// Reads the winning `display` declaration of an inline style, honouring `!important`.
fn inline_display_none(style: Option<&str>) -> bool {
    let mut hidden = false;
    let mut important = false;
    for declaration in style.unwrap_or("").split(';') {
        let Some((property, value)) = declaration.split_once(':') else {
            continue;
        };
        if js_trim(property).to_lowercase() != "display" {
            continue;
        }
        let value = js_trim(value).to_lowercase();
        let important_value = value
            .strip_suffix("important")
            .map(|rest| rest.trim_end_matches(js_ws));
        let marked = important_value.is_some_and(|rest| rest.ends_with('!'));
        if important && !marked {
            continue;
        }
        hidden = match important_value {
            Some(rest) => rest.strip_suffix('!').map(js_trim) == Some("none"),
            None => value == "none",
        };
        important = marked;
    }
    hidden
}

/// A caption, a header cell, or a cell carrying header attributes marks a data table.
fn marks_data_table(doc: &Document, id: NodeId, name: &str) -> bool {
    name_is(name, "caption")
        || name_is(name, "th")
        || (name_is(name, "td")
            && ["scope", "headers", "abbr"]
                .iter()
                .any(|attribute| attr(doc, id, attribute).is_some()))
}

impl<'a> Context<'a> {
    // True for an element on the focus path, and for one that was on it when an earlier tree of
    // this document was built: the mark is discarded once, not for as long as focus stays.
    fn drops_aria_hidden(&self, id: u32) -> bool {
        let mut discarded = self.discarded_aria_hidden.borrow_mut();
        if self.index.focus_path.contains(&id) {
            discarded.insert(id);
        }
        discarded.contains(&id)
    }

    fn element_status(&self, node: NodeId, inherited: Inherited) -> ElementStatus<'a> {
        let doc = self.doc;
        let external = self.id(node);
        let name = tag(doc, node);

        // Chrome drops aria-hidden on the focused element and its ancestors for good: a modal
        // inside an app root its modal manager marks aria-hidden stays exposed from then on.
        let marked = attr(doc, node, "aria-hidden") == Some("true");
        let self_aria = marked && !self.drops_aria_hidden(external);
        if !marked {
            self.discarded_aria_hidden.borrow_mut().remove(&external); // a later mark counts anew
        }
        let aria_hidden = inherited.aria_hidden || self_aria;
        let no_box = self.has_no_box(node, &name, external);
        let subtree_hidden = inherited.hidden || aria_hidden || no_box;
        let hidden = subtree_hidden || self.index.invisible.contains(&external);

        let explicit = role_attribute(doc, node);
        let role = if explicit.is_empty() {
            implicit_role(doc, node, &name)
        } else {
            explicit
        };

        let layout_table = &*name == "table" && explicit.is_empty() && self.is_layout_table(node);
        let table_part = matches!(
            &*name,
            "tr" | "td" | "th" | "thead" | "tbody" | "tfoot" | "caption" | "colgroup" | "col"
        );
        let demoted = layout_table || (inherited.layout_table && table_part && explicit.is_empty());

        let reason = if hidden {
            Some(if self_aria {
                "ariaHiddenElement"
            } else if aria_hidden {
                "ariaHiddenSubtree"
            } else {
                "notRendered"
            })
        } else if matches!(role, "presentation" | "none") || demoted {
            Some("presentationalRole")
        } else if &*name == "html" {
            Some("uninteresting")
        } else {
            None
        };

        let mut next = inherited;
        next.aria_hidden = aria_hidden;
        next.hidden = subtree_hidden;
        next.text_hidden = hidden;
        if &*name == "table" {
            next.layout_table = layout_table;
        }
        next.list_depth += usize::from(&*name == "ul" || &*name == "ol");
        let self_disabled = attr(doc, node, "disabled").is_some();
        next.disabled_fieldsets += u32::from(&*name == "fieldset" && self_disabled);
        if &*name == "legend" && self.escapes_disabled_fieldset(node) {
            next.disabled_fieldsets = next.disabled_fieldsets.saturating_sub(1);
        }
        next.disabled_choice |= matches!(&*name, "select" | "optgroup") && self_disabled;
        match attr(doc, node, "aria-disabled") {
            Some("true") => next.aria_disabled = true,
            Some("false") => next.aria_disabled = false,
            _ => {}
        }

        ElementStatus {
            tag_name: name,
            explicit,
            role,
            reason,
            no_box,
            next,
        }
    }

    /// HTML disables a `<fieldset disabled>`'s descendants except those in its first `<legend>`.
    fn escapes_disabled_fieldset(&self, node: NodeId) -> bool {
        let Some(parent) = self.parent(node) else {
            return false;
        };
        if !tag_is(self.doc, parent, "fieldset") || attr(self.doc, parent, "disabled").is_none() {
            return false;
        }
        self.doc
            .children(parent)
            .into_iter()
            .find(|&child| tag_is(self.doc, child, "legend"))
            .is_some_and(|first| first == node)
    }

    /// Whether the element lays out no box of its own.
    fn has_no_box(&self, node: NodeId, name: &str, id: u32) -> bool {
        // An option inside a `<select>` still has an AX node when CSS hides it.
        let hidden_option = name == "option"
            && self.in_select(node)
            && !inline_display_none(attr(self.doc, node, "style"));
        let hidden_input = name == "input"
            && attr(self.doc, node, "type")
                .is_some_and(|value| js_trim(value).to_lowercase() == "hidden");
        (self.index.display_none.contains(&id) && !hidden_option)
            || hidden_input
            || attr(self.doc, node, "hidden").is_some()
    }

    /// A table is a layout table unless something below marks it as real data.
    fn is_layout_table(&self, node: NodeId) -> bool {
        if attr(self.doc, node, "summary").is_some() {
            return false;
        }
        let mut stack = vec![(node, 0)];
        while let Some((id, depth)) = stack.pop() {
            if depth > LAYOUT_TABLE_MAX_DEPTH {
                continue;
            }
            if self.doc.links(id).is_none() {
                continue;
            }
            for child in self.doc.children(id) {
                let Some(links) = self.doc.links(child) else {
                    continue;
                };
                if links.kind != NodeKind::Element {
                    continue;
                }
                let Some(element) = self.doc.element(child) else {
                    continue;
                };
                let name = &**self.doc.tag_name(element);
                if marks_data_table(self.doc, child, name) {
                    return false;
                }
                if !name_is(name, "table") {
                    stack.push((child, depth + 1));
                }
            }
        }
        true
    }

    fn root_ax_id(&self) -> String {
        format!("root-{}", self.req.frame_id)
    }

    fn write_root(&self, out: &mut dyn JsonSink) {
        out.node();
        out.push_str("{\"nodeId\":");
        write_string(out, &self.root_ax_id());
        out.push_str(",\"ignored\":false,\"role\":{\"type\":\"internalRole\",\"value\":\"RootWebArea\"},\"chromeRole\":{\"type\":\"internalRole\",\"value\":");
        write_number(out, f64::from(ROOT_WEB_AREA_ROLE_ID));
        out.push_str("},\"name\":");
        write_value(
            out,
            &string_value("computedString", Cow::Borrowed(self.req.title.as_str())),
        );
        out.push_str(",\"value\":");
        write_value(
            out,
            &string_value("string", Cow::Borrowed(self.req.url.as_str())),
        );
        out.push_str(",\"backendDOMNodeId\":");
        write_number(out, f64::from(self.id(self.doc.root())));
        out.push_str(",\"frameId\":");
        write_string(out, &self.req.frame_id);
        out.push_str(",\"childIds\":[");
        if let Some(root) = self.index.root_ax {
            write_u32_string(out, self.id(root));
        }
        out.push_str("],\"properties\":[");
        write_property(
            out,
            &Property::new(
                "url",
                string_value("string", Cow::Borrowed(self.req.url.as_str())),
            ),
        );
        out.push_str(",");
        write_property(
            out,
            &Property::new("focusable", bool_value("booleanOrUndefined", true)),
        );
        out.push_str("]}");
    }

    #[inline(never)]
    fn write_reply(&self, out: &mut dyn JsonSink) {
        match self.req.method {
            Method::Root => {
                out.push_str("{\"node\":");
                self.write_root(out);
                out.push_str("}");
            }
            Method::Full => self.write_full(out),
            _ => self.write_scoped(out),
        }
    }

    fn write_full(&self, out: &mut dyn JsonSink) {
        out.push_str("{\"nodes\":[");
        self.write_root(out);
        let depth_limit = self.req.depth_limit();
        let mut stack = initial_stack(self.doc, depth_limit);
        while let Some(frame) = self.next_cursor_frame(&mut stack) {
            if self.doc.links(frame.node.owner()).is_none() {
                continue;
            }
            out.push_str(",");
            let (has_children, inherited) =
                self.write_node(out, frame.node, frame.parent, frame.inherited);
            if has_children && depth_limit.is_none_or(|limit| frame.depth < limit) {
                stack.push(ChildCursor::new(frame.node.owner(), inherited));
            }
        }
        out.push_str("]}");
    }

    fn build_parent(&self, id: NodeId) -> Option<NodeId> {
        let parent = self.parent(id)?;
        if parent == self.doc.root() {
            return None;
        }
        if self.doc.links(parent).is_none() {
            return None;
        }
        Some(
            self.doc
                .shadow_root_data(parent)
                .map_or(parent, |shadow| shadow.host),
        )
    }

    fn frames_for(&self, external: u32) -> Option<Vec<BuildFrame>> {
        let path = self.buildable_ancestors(external)?;
        let mut frames = Vec::with_capacity(path.len());
        let mut inherited = Inherited::default();
        let mut parent = None;
        let mut blocked = false;
        for id in path.into_iter().rev() {
            if blocked {
                return None;
            }
            self.doc.links(id)?;
            frames.push(BuildFrame {
                node: AxNode::Dom(id),
                parent,
                inherited,
                depth: u32::try_from(frames.len())
                    .unwrap_or(u32::MAX)
                    .saturating_add(1),
            });
            if self.doc.is_text_node(id) {
                blocked = true;
            } else {
                let status = self.element_status(id, inherited);
                blocked = status.no_box;
                inherited = status.next;
            }
            parent = Some(id);
        }
        Some(frames)
    }

    /// The node and its buildable ancestors, up to the topmost one the document root owns.
    fn buildable_ancestors(&self, external: u32) -> Option<Vec<NodeId>> {
        let mut id = self.resolve(external)?;
        let mut path = Vec::new();
        loop {
            self.doc.links(id)?;
            if !is_buildable(self.doc, id) {
                return None;
            }
            path.push(id);
            let Some(parent) = self.build_parent(id) else {
                break;
            };
            id = parent;
        }
        if !self.doc.children(self.doc.root()).contains(&id) {
            return None;
        }
        Some(path)
    }

    fn child_frames(&self, frame: BuildFrame) -> Vec<BuildFrame> {
        let Some(inherited) = self.descendant_inherited(frame) else {
            return Vec::new();
        };
        let parent = frame.node.owner();
        let mut walk = ChildWalk::new();
        std::iter::from_fn(|| self.next_buildable_child(parent, &mut walk))
            .map(|node| BuildFrame {
                node,
                parent: Some(parent),
                inherited,
                depth: frame.depth.saturating_add(1),
            })
            .collect()
    }

    fn query_matches(&self, frame: BuildFrame) -> bool {
        let id = frame.node.owner();
        if self.doc.links(id).is_none() {
            return false;
        }
        let (role, name) = if let Some(text) = self.text_name(frame.node) {
            if frame.inherited.hidden || frame.inherited.text_hidden {
                return false;
            }
            ("StaticText", text)
        } else {
            let status = self.element_status(id, frame.inherited);
            if status.reason.is_some() {
                return false;
            }
            (status.role, self.name(id, &status.tag_name))
        };
        self.req
            .role
            .as_deref()
            .is_none_or(|wanted| wanted.is_empty() || wanted == role)
            && self
                .req
                .accessible_name
                .as_deref()
                .is_none_or(|wanted| wanted == name)
    }

    fn write_scoped(&self, out: &mut dyn JsonSink) {
        out.push_str("{\"nodes\":[");
        let mut first = true;
        // Resolved even for Children, which does not use it, so handle numbering stays stable.
        let frames = self.req.node_id.and_then(|id| self.frames_for(id));
        match self.req.method {
            Method::Children => self.write_children_scope(out, &mut first),
            Method::Ancestors => self.write_ancestors_scope(out, &mut first, frames.as_deref()),
            Method::Partial => self.emit_partial(out, &mut first, frames.as_deref()),
            Method::Query => self.write_query_scope(out, &mut first, frames.as_deref()),
            Method::Full | Method::Root => {}
        }
        out.push_str("]}");
    }

    fn write_children_scope(&self, out: &mut dyn JsonSink, first: &mut bool) {
        let ax_id = self.req.ax_id.as_deref().unwrap_or("");
        if is_root_ax_id(ax_id, &self.req.frame_id) {
            let root_frame = self
                .index
                .root_ax
                .and_then(|id| self.frames_for(self.id(id)))
                .and_then(|path| path.last().copied());
            if let Some(frame) = root_frame {
                self.emit_frame(out, first, frame);
            }
            return;
        }
        let frame = canonical_u32(ax_id)
            .and_then(|id| self.frames_for(id))
            .and_then(|path| path.last().copied());
        if let Some(frame) = frame {
            for child in self.child_frames(frame) {
                if out.exceeded() {
                    break;
                }
                self.emit_frame(out, first, child);
            }
        }
    }

    fn write_ancestors_scope(
        &self,
        out: &mut dyn JsonSink,
        first: &mut bool,
        frames: Option<&[BuildFrame]>,
    ) {
        let Some(path) = frames else {
            return;
        };
        for frame in path.iter().rev() {
            if out.exceeded() {
                break;
            }
            self.emit_frame(out, first, *frame);
        }
        if self.path_reaches_root(path) {
            self.emit_root(out, first);
        }
    }

    fn write_query_scope(
        &self,
        out: &mut dyn JsonSink,
        first: &mut bool,
        frames: Option<&[BuildFrame]>,
    ) {
        if self.req.node_id.is_some() {
            self.write_subtree_query(out, first, frames);
        } else {
            self.write_document_query(out, first);
        }
    }

    /// Queries below one node, walking its subtree depth first.
    fn write_subtree_query(
        &self,
        out: &mut dyn JsonSink,
        first: &mut bool,
        frames: Option<&[BuildFrame]>,
    ) {
        let mut stack: Vec<BuildFrame> = frames
            .and_then(|path| path.last().copied())
            .into_iter()
            .collect();
        while let Some(frame) = stack.pop() {
            if out.exceeded() {
                break;
            }
            if self.query_matches(frame) {
                self.emit_frame(out, first, frame);
            }
            stack.extend(self.child_frames(frame));
        }
    }

    /// Queries the whole document, visiting every node to find the matches.
    fn write_document_query(&self, out: &mut dyn JsonSink, first: &mut bool) {
        if self.root_matches_query() {
            self.emit_root(out, first);
        }
        let mut cursors = vec![ChildCursor::root(self.doc)];
        while let Some(frame) = self.next_cursor_frame(&mut cursors) {
            if out.exceeded() {
                break;
            }
            if self.query_matches(frame) {
                self.emit_frame(out, first, frame);
            }
            if let Some(inherited) = self.descendant_inherited(frame) {
                cursors.push(ChildCursor::new(frame.node.owner(), inherited));
            }
        }
    }

    fn path_reaches_root(&self, path: &[BuildFrame]) -> bool {
        path.first()
            .is_some_and(|frame| self.index.root_ax == Some(frame.node.owner()))
    }

    fn emit_frame(&self, out: &mut dyn JsonSink, first: &mut bool, frame: BuildFrame) {
        if self.doc.links(frame.node.owner()).is_some() {
            if !*first {
                out.push_str(",");
            }
            self.write_node(out, frame.node, frame.parent, frame.inherited);
            *first = false;
        }
    }

    fn emit_partial(
        &self,
        out: &mut dyn JsonSink,
        first: &mut bool,
        frames: Option<&[BuildFrame]>,
    ) {
        let Some(path) = frames else {
            return;
        };
        let mut seen: FxHashSet<u64> = FxHashSet::default();
        if let Some(frame) = path.last().copied() {
            let mut stack = vec![frame];
            while let Some(frame) = stack.pop() {
                if out.exceeded() {
                    break;
                }
                if !seen.insert(frame.node.key()) {
                    continue;
                }
                self.emit_frame(out, first, frame);
                stack.extend(self.child_frames(frame));
            }
        }
        if self.req.fetch_relatives {
            for frame in path.iter().rev().skip(1) {
                if seen.insert(frame.node.key()) {
                    self.emit_frame(out, first, *frame);
                }
            }
            if self.path_reaches_root(path) {
                self.emit_root(out, first);
            }
        }
    }

    fn emit_root(&self, out: &mut dyn JsonSink, first: &mut bool) {
        if !*first {
            out.push_str(",");
        }
        self.write_root(out);
        *first = false;
    }

    fn next_cursor_frame(&self, stack: &mut Vec<ChildCursor>) -> Option<BuildFrame> {
        loop {
            match advance_cursor(self, stack) {
                Ok(frame) => return frame,
                // A vanished parent only ends a buffered walk; the cursors above it stay valid.
                Err(ParentGone) => continue,
            }
        }
    }

    fn write_node(
        &self,
        out: &mut dyn JsonSink,
        ax: AxNode,
        parent: Option<NodeId>,
        inherited: Inherited,
    ) -> (bool, Inherited) {
        out.node();
        let node = ax.owner();
        let id = self.id(node);
        out.push_str("{\"nodeId\":");
        write_ax_id(out, ax, id);

        if matches!(ax, AxNode::InputLabel(_)) || self.doc.is_text_node(node) {
            self.write_text_node(out, ax, parent, inherited, id);
            out.push_str("}");
            return (false, inherited);
        }

        let status = self.element_status(node, inherited);
        self.write_element_node(out, node, parent, id, &status, inherited);
        let has_children = self.write_child_ids(out, node, status.no_box);
        if self.index.root_ax == Some(node) {
            self.write_parent(out, node, parent);
        }
        out.push_str("}");
        (has_children, status.next)
    }

    /// The ignored flag, optional backend node id and frame id shared by node replies.
    fn write_node_header(&self, out: &mut dyn JsonSink, ignored: bool, backend_id: Option<u32>) {
        out.push_str(if ignored {
            ",\"ignored\":true"
        } else {
            ",\"ignored\":false"
        });
        if let Some(id) = backend_id {
            out.push_str(",\"backendDOMNodeId\":");
            write_number(out, f64::from(id));
        }
        out.push_str(",\"frameId\":");
        write_string(out, &self.req.frame_id);
    }

    fn write_text_node(
        &self,
        out: &mut dyn JsonSink,
        node: AxNode,
        parent: Option<NodeId>,
        inherited: Inherited,
        id: u32,
    ) {
        let hidden = inherited.hidden || inherited.text_hidden;
        let backend_id = matches!(node, AxNode::Dom(_)).then_some(id);
        self.write_node_header(out, hidden, backend_id);
        if hidden {
            let reason = if inherited.aria_hidden {
                "ariaHiddenSubtree"
            } else {
                "notRendered"
            };
            self.write_ignored(out, reason);
        } else {
            out.push_str(",\"role\":");
            write_value(
                out,
                &string_value("internalRole", Cow::Borrowed("StaticText")),
            );
            out.push_str(",\"name\":");
            let name = self.text_name(node).unwrap_or_default();
            write_value(out, &string_value("computedString", Cow::Owned(name)));
        }
        self.write_parent(out, node.owner(), parent);
    }

    fn write_element_node(
        &self,
        out: &mut dyn JsonSink,
        node: NodeId,
        parent: Option<NodeId>,
        id: u32,
        status: &ElementStatus<'_>,
        inherited: Inherited,
    ) {
        self.write_node_header(out, status.reason.is_some(), Some(id));
        match status.reason {
            Some(reason) => self.write_ignored(out, reason),
            None => self.write_element_ax(out, node, status, inherited),
        }
        if self.index.root_ax != Some(node) {
            self.write_parent(out, node, parent);
        }
    }

    /// The role, name, description, value and properties of a non-ignored element.
    fn write_element_ax(
        &self,
        out: &mut dyn JsonSink,
        node: NodeId,
        status: &ElementStatus<'_>,
        inherited: Inherited,
    ) {
        let role_kind = if status.explicit.is_empty() {
            "internalRole"
        } else {
            "role"
        };
        out.push_str(",\"role\":");
        write_value(out, &string_value(role_kind, Cow::Borrowed(status.role)));

        let accessible_name = self.name(node, &status.tag_name);
        if !accessible_name.is_empty() {
            out.push_str(",\"name\":");
            write_value(
                out,
                &string_value("computedString", Cow::Owned(accessible_name)),
            );
        }
        let description = self.description(node);
        if !description.is_empty() {
            out.push_str(",\"description\":");
            write_value(
                out,
                &string_value("computedString", Cow::Owned(description)),
            );
        }
        if let Some(value) = self.value(node, &status.tag_name) {
            out.push_str(",\"value\":");
            write_value(out, &value);
        }

        let properties = self.properties(node, &status.tag_name, status.role, inherited);
        if !properties.is_empty() {
            out.push_str(",\"properties\":[");
            for (index, property) in properties.iter().enumerate() {
                if index != 0 {
                    out.push_str(",");
                }
                write_property(out, property);
            }
            out.push_str("]");
        }
    }

    /// Writes the child id list and reports whether the node has any.
    fn write_child_ids(&self, out: &mut dyn JsonSink, node: NodeId, no_box: bool) -> bool {
        let mut walk = ChildWalk::new();
        let first_child = if no_box {
            None
        } else {
            self.next_buildable_child(node, &mut walk)
        };
        let Some(first_child) = first_child else {
            return false;
        };
        out.push_str(",\"childIds\":[");
        write_ax_id(out, first_child, self.id(first_child.owner()));
        while let Some(child) = self.next_buildable_child(node, &mut walk) {
            out.push_str(",");
            write_ax_id(out, child, self.id(child.owner()));
        }
        out.push_str("]");
        true
    }

    fn write_parent(&self, out: &mut dyn JsonSink, id: NodeId, parent: Option<NodeId>) {
        if let Some(parent) = parent {
            out.push_str(",\"parentId\":");
            write_u32_string(out, self.id(parent));
        } else if self.index.root_ax == Some(id) {
            out.push_str(",\"parentId\":");
            write_string(out, &self.root_ax_id());
        }
    }

    fn write_ignored(&self, out: &mut dyn JsonSink, reason: &str) {
        out.push_str(",\"ignoredReasons\":[{\"name\":");
        write_string(out, reason);
        out.push_str(",\"value\":{\"type\":\"boolean\",\"value\":true}}],\"role\":{\"type\":\"internalRole\",\"value\":\"none\"}");
    }
}
