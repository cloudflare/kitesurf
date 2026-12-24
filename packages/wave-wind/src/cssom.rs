// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSSOM bindings: `CSSStyleDeclaration`, `DOMTokenList`, `CSSStyleSheet`, `window.CSS` and
//! `window.getComputedStyle`, plus the dynamic host-object property traps used by
//! `WaveWindHost` for style, dataset, token lists, stylesheets and storage.

use std::cell::RefCell;
use std::rc::Rc;

use markup5ever::LocalName;
use style::context::QuirksMode;
use style::properties::declaration_block::{
    Importance, SourcePropertyDeclarationUpdate, parse_one_declaration_into,
};
use style::properties::{
    NonCustomPropertyId, PropertyDeclarationBlock, PropertyDeclarationId, PropertyId,
    SourcePropertyDeclaration, parse_style_attribute,
};
use style::stylesheets::{CssRuleType, Origin, UrlExtraData};
use cssparser::ToCss;
use style_traits::ParsingMode;
use url::Url;
use wave_dom::NodeId;
use wave_dom::element::NamespaceId;
use wind::HostHandle;
use wind::atom::Atom;
use wind::error::{ErrorKind, JsError};
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, StringId, Value};
use wind::vm::{NativeFnPtr, Vm};

use crate::state::{
    HostObjData, WaveWindHost, WaveWindState, install_accessor, install_ctor, install_data,
    install_method, make_js_array, type_error, with_state, with_state_mut,
};
use crate::strings::{intern_js_str, with_js_str};
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

/// Core computed-style longhands exposed through `length`, `item()` and computed `cssText`.
const COMPUTED_CORE_PROPS: &[&str] = &[
    "display",
    "position",
    "visibility",
    "opacity",
    "color",
    "background-color",
    "font-size",
    "font-weight",
    "font-family",
    "line-height",
    "width",
    "height",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "overflow-x",
    "overflow-y",
    "z-index",
    "box-sizing",
    "flex-direction",
    "text-align",
    "white-space",
    "pointer-events",
    "cursor",
    "transform",
    "float",
    "clear",
    "direction",
    "top",
    "right",
    "bottom",
    "left",
];

const REL_TOKENS: &[&str] = &[
    "alternate",
    "author",
    "canonical",
    "dns-prefetch",
    "help",
    "icon",
    "license",
    "manifest",
    "modulepreload",
    "next",
    "pingback",
    "preconnect",
    "prefetch",
    "preload",
    "prerender",
    "prev",
    "search",
    "stylesheet",
];

// ---------------------------------------------------------------------------
// Allocation and prototype dispatch helpers
// ---------------------------------------------------------------------------

fn alloc_host_obj(vm: &mut Vm, h: HostHandle, proto: Option<ObjectId>) -> ObjectId {
    let value = vm.alloc_host_object(h, false);
    let id = value.as_object().expect("host object is an object");
    let mut header = vm.heap.header(id);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.set_header(id, &header);
    id
}

fn alloc_ordinary(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto.or(vm.intrinsics.object_proto);
    vm.heap.alloc_object(SlabClass::Class0, header)
}

fn alloc_plain(vm: &mut Vm) -> ObjectId {
    let proto = vm.intrinsics.object_proto;
    alloc_ordinary(vm, proto)
}

fn host_handle_of(vm: &Vm, value: Value) -> Option<HostHandle> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    (header.kind == ObjectKind::Host).then(|| header.host_handle())
}

fn temp_host(state: &Rc<RefCell<WaveWindState>>) -> WaveWindHost {
    WaveWindHost::new(Rc::clone(state))
}

fn atom_key_value(vm: &mut Vm, key: Atom) -> Value {
    if let Some(symbol) = key.symbol_id() {
        return Value::from_symbol(symbol);
    }
    let key_text = vm.atoms.resolve(key).unwrap_or("").to_owned();
    intern_js_str(vm, &key_text)
}

/// Walks a prototype chain looking for `key`, invoking accessors with `recv` as `this`.
/// Returns `Ok(None)` when no prototype in the chain owns the property.
fn get_proto_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Option<ObjectId>,
    recv: Value,
    key: Atom,
) -> Result<Option<Value>, JsError> {
    let key_value = atom_key_value(vm, key);
    let mut current = proto;
    while let Some(id) = current {
        if let Some(desc) =
            wind::vm::get_own_property_desc(vm, host, Value::from_object(id), key_value)?
        {
            if let Some(value) = desc.value {
                return Ok(Some(value));
            }
            if let Some(getter) = desc.get
                && wind::vm::is_callable(vm, getter)
            {
                return Ok(Some(vm.call_value(getter, recv, &[], host)?));
            }
            return Ok(Some(Value::UNDEFINED));
        }
        current = vm.heap.proto_of(id);
    }
    Ok(None)
}

/// Walks a prototype chain looking for an accessor setter for `key`. Returns `Ok(true)` when an
/// accessor was found (the write is either handled or ignored) and `Ok(false)` for data
/// properties or missing keys, so the caller can apply its dynamic-property behavior.
fn set_proto_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Option<ObjectId>,
    recv: Value,
    key: Atom,
    value: Value,
) -> Result<bool, JsError> {
    let key_value = atom_key_value(vm, key);
    let mut current = proto;
    while let Some(id) = current {
        if let Some(desc) =
            wind::vm::get_own_property_desc(vm, host, Value::from_object(id), key_value)?
        {
            if desc.is_accessor() {
                if let Some(setter) = desc.set
                    && wind::vm::is_callable(vm, setter)
                {
                    let _ = vm.call_value(setter, recv, &[value], host)?;
                }
                return Ok(true);
            }
            return Ok(false);
        }
        current = vm.heap.proto_of(id);
    }
    Ok(false)
}

fn is_truthy(value: Value) -> bool {
    if value.is_nullish() {
        return false;
    }
    if let Some(b) = value.as_bool() {
        return b;
    }
    if let Some(n) = value.as_f64() {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(sid) = value.as_string() {
        return sid != StringId::EMPTY;
    }
    true
}

fn arg_str(vm: &Vm, args: &[Value], index: usize) -> String {
    let value = args.get(index).copied().unwrap_or(Value::UNDEFINED);
    with_js_str(vm, value, |s| s.to_owned())
}

fn arg_i32(vm: &Vm, args: &[Value], index: usize, default: i32) -> i32 {
    let Some(value) = args.get(index).copied() else {
        return default;
    };
    if value.is_undefined() {
        return default;
    }
    if let Some(n) = value.as_i32() {
        return n;
    }
    if let Some(n) = value.as_f64() {
        return n as i32;
    }
    let text = with_js_str(vm, value, |s| s.to_owned());
    text.trim().parse::<i32>().unwrap_or(default)
}

// ---------------------------------------------------------------------------
// JS object, symbol, hidden-property and DOMException helpers
// ---------------------------------------------------------------------------

fn get_prop_named(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.intern(name);
    wind::vm::get_property(vm, host, value, atom)
}

fn global_object_value(vm: &Vm) -> Option<Value> {
    vm.global_object.map(Value::from_object)
}

fn global_ctor_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ctor_name: &str,
) -> Option<ObjectId> {
    let global = global_object_value(vm)?;
    let ctor = get_prop_named(vm, host, global, ctor_name).ok()?;
    if !ctor.is_object() {
        return None;
    }
    let proto = get_prop_named(vm, host, ctor, "prototype").ok()?;
    proto.as_object()
}

fn global_symbol(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, symbol_name: &str) -> Option<Value> {
    let global = global_object_value(vm)?;
    let ctor = get_prop_named(vm, host, global, "Symbol").ok()?;
    if !ctor.is_object() {
        return None;
    }
    let value = get_prop_named(vm, host, ctor, symbol_name).ok()?;
    if value.is_undefined() {
        None
    } else {
        Some(value)
    }
}

fn install_symbol_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    symbol_name: &str,
    value: Value,
    writable: bool,
) {
    let Some(symbol) = global_symbol(vm, host, symbol_name) else {
        return;
    };
    let desc = PropDesc::data(value, writable, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), symbol, &desc);
}

fn install_symbol_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    symbol_name: &str,
    func: NativeFnPtr,
) {
    let Some(symbol) = global_symbol(vm, host, symbol_name) else {
        return;
    };
    let atom = vm.intern(&format!("[Symbol.{symbol_name}]"));
    let function = vm.register_native(atom, func);
    let desc = PropDesc::data(function, true, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), symbol, &desc);
}

fn get_symbol_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    symbol_name: &str,
) -> Option<Value> {
    let symbol = global_symbol(vm, host, symbol_name)?;
    let desc =
        wind::vm::get_own_property_desc(vm, host, Value::from_object(target), symbol).ok()??;
    desc.value
}

fn install_hidden(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    value: Value,
) {
    install_data(vm, host, target, name, value, true, false, true);
}

fn get_hidden_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
) -> Value {
    get_prop_named(vm, host, Value::from_object(target), name).unwrap_or(Value::UNDEFINED)
}

fn hidden_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: ObjectId, name: &str) -> String {
    let value = get_hidden_value(vm, host, target, name);
    if value.is_string() {
        with_js_str(vm, value, |s| s.to_owned())
    } else {
        String::new()
    }
}

fn resolved_promise(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    let Some(global) = global_object_value(vm) else {
        return Ok(Value::UNDEFINED);
    };
    let ctor = get_prop_named(vm, host, global, "Promise")?;
    if !wind::vm::is_callable(vm, ctor) {
        return Ok(Value::UNDEFINED);
    }
    let resolve = get_prop_named(vm, host, ctor, "resolve")?;
    if !wind::vm::is_callable(vm, resolve) {
        return Ok(Value::UNDEFINED);
    }
    vm.call_value(resolve, ctor, &[value], host)
}

fn rejected_promise(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    reason: Value,
) -> Result<Value, JsError> {
    let Some(global) = global_object_value(vm) else {
        return Ok(Value::UNDEFINED);
    };
    let ctor = get_prop_named(vm, host, global, "Promise")?;
    if !wind::vm::is_callable(vm, ctor) {
        return Ok(Value::UNDEFINED);
    }
    let reject = get_prop_named(vm, host, ctor, "reject")?;
    if !wind::vm::is_callable(vm, reject) {
        return Ok(Value::UNDEFINED);
    }
    vm.call_value(reject, ctor, &[reason], host)
}

fn array_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    items: &[Value],
    method: &str,
) -> Result<Value, JsError> {
    let array = make_js_array(vm, host, items, None);
    let Some(array_id) = array.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let func = get_prop_named(vm, host, Value::from_object(array_id), method)?;
    if !wind::vm::is_callable(vm, func) {
        return Ok(Value::UNDEFINED);
    }
    vm.call_value(func, array, &[], host)
}

fn dom_exception_code(name: &str) -> i32 {
    match name {
        "IndexSizeError" => 1,
        "HierarchyRequestError" => 3,
        "WrongDocumentError" => 4,
        "InvalidCharacterError" => 5,
        "NoModificationAllowedError" => 7,
        "NotFoundError" => 8,
        "NotSupportedError" => 9,
        "InUseAttributeError" => 10,
        "InvalidStateError" => 11,
        "SyntaxError" => 12,
        "InvalidModificationError" => 13,
        "NamespaceError" => 14,
        "InvalidAccessError" => 15,
        "TypeMismatchError" => 17,
        "SecurityError" => 18,
        "NetworkError" => 19,
        "AbortError" => 20,
        "URLMismatchError" => 21,
        "QuotaExceededError" => 22,
        "TimeoutError" => 23,
        "InvalidNodeTypeError" => 24,
        "DataCloneError" => 25,
        _ => 0,
    }
}

fn make_dom_exception(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    message: &str,
) -> Value {
    let proto = global_ctor_proto(vm, host, "DOMException")
        .or(vm.intrinsics.error_proto)
        .or(vm.intrinsics.object_proto);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto;
    let base = vm.enter_roots();
    let id = vm.heap.alloc_object(SlabClass::Class0, header);
    let value = Value::from_object(id);
    vm.root_temp(value);
    let message_val = intern_js_str(vm, message);
    install_data(vm, host, id, "message", message_val, true, false, true);
    let name_val = intern_js_str(vm, name);
    install_data(vm, host, id, "name", name_val, true, false, true);
    install_data(
        vm,
        host,
        id,
        "code",
        Value::from_i32(dom_exception_code(name)),
        true,
        false,
        true,
    );
    vm.exit_roots(base);
    value
}

fn throw_dom_exception(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    message: &str,
) -> JsError {
    let value = make_dom_exception(vm, host, name, message);
    let error = JsError::new(ErrorKind::Error, name);
    vm.record_thrown_value(error.clone(), value);
    error
}

fn cssom_registry(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Option<ObjectId> {
    let global = global_object_value(vm)?;
    if let Ok(value) = get_prop_named(vm, host, global, "__ks_cssom_registry")
        && let Some(id) = value.as_object()
    {
        return Some(id);
    }
    let reg = alloc_plain(vm);
    let global_id = global.as_object()?;
    install_data(
        vm,
        host,
        global_id,
        "__ks_cssom_registry",
        Value::from_object(reg),
        true,
        false,
        true,
    );
    Some(reg)
}

fn registry_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: &str) -> Option<Value> {
    let reg = cssom_registry(vm, host)?;
    let value = get_prop_named(vm, host, Value::from_object(reg), key).ok()?;
    if value.is_undefined() {
        None
    } else {
        Some(value)
    }
}

fn registry_set(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: &str, value: Value) {
    if let Some(reg) = cssom_registry(vm, host) {
        install_data(vm, host, reg, key, value, true, false, true);
    }
}

// ---------------------------------------------------------------------------
// CSS rule text parsing / serialization helpers
// ---------------------------------------------------------------------------

fn normalize_css_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut pending_space = false;
    for ch in input.chars() {
        if let Some(q) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                if pending_space && !out.is_empty() {
                    out.push(' ');
                }
                pending_space = false;
                quote = Some(ch);
                out.push(ch);
            }
            c if c.is_whitespace() => {
                pending_space = !out.is_empty();
            }
            _ => {
                if pending_space && !out.is_empty() {
                    out.push(' ');
                }
                pending_space = false;
                out.push(ch);
            }
        }
    }
    out.trim().to_owned()
}

fn split_top_level_rules(css: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut start = 0usize;
    for (idx, ch) in css.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '{' => depth += 1,
            '}' => {
                if depth > 0 {
                    depth -= 1;
                }
                if depth == 0 {
                    let end = idx + ch.len_utf8();
                    let rule = normalize_css_text(&css[start..end]);
                    if !rule.is_empty() {
                        out.push(rule);
                    }
                    start = end;
                }
            }
            ';' if depth == 0 => {
                let end = idx + ch.len_utf8();
                let rule = normalize_css_text(&css[start..end]);
                if !rule.is_empty() {
                    out.push(rule);
                }
                start = end;
            }
            _ => {}
        }
    }
    if start < css.len() {
        let rest = normalize_css_text(&css[start..]);
        if !rest.is_empty() {
            out.push(rest);
        }
    }
    out
}

fn rule_body(text: &str) -> &str {
    let Some(open) = text.find('{') else {
        return "";
    };
    let Some(close) = text.rfind('}') else {
        return "";
    };
    if close <= open {
        return "";
    }
    text[open + 1..close].trim()
}

fn rule_prelude(text: &str) -> &str {
    match text.find('{') {
        Some(open) => text[..open].trim(),
        None => text.trim(),
    }
}

fn at_keyword(text: &str) -> Option<String> {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('@') {
        return None;
    }
    let rest = &trimmed[1..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '{' || c == ';')
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    Some(rest[..end].to_ascii_lowercase())
}

fn after_at_keyword(text: &str) -> &str {
    let trimmed = text.trim_start();
    if !trimmed.starts_with('@') {
        return "";
    }
    let rest = &trimmed[1..];
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '{' || c == ';')
        .unwrap_or(rest.len());
    rest[end..].trim()
}

fn at_rule_prelude(text: &str) -> String {
    let prelude = rule_prelude(text);
    if let Some(rest) = prelude.strip_prefix('@') {
        let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
        rest[end..].trim().to_owned()
    } else {
        prelude.to_owned()
    }
}

fn parse_css_url(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("url(") {
        return None;
    }
    let close = trimmed.rfind(')')?;
    if close <= 4 {
        return None;
    }
    let inner = trimmed[4..close].trim();
    let inner = inner
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(inner);
    Some(inner.to_owned())
}

fn parse_namespace_rule(text: &str) -> Option<(Option<String>, String)> {
    if at_keyword(text).as_deref() != Some("namespace") {
        return None;
    }
    let rest = after_at_keyword(text).trim_end_matches(';').trim();
    if rest.is_empty() {
        return None;
    }
    if rest.to_ascii_lowercase().starts_with("url(") {
        let url = parse_css_url(rest)?;
        Some((None, url))
    } else {
        let mut parts = rest.splitn(2, char::is_whitespace);
        let prefix = parts.next()?.trim().to_owned();
        let url_part = parts.next().unwrap_or("").trim();
        let url = parse_css_url(url_part)?;
        Some((Some(prefix), url))
    }
}

fn container_fields(text: &str) -> (String, String) {
    let prelude = at_rule_prelude(text);
    let prelude = prelude.trim();
    if prelude.starts_with('(') {
        (String::new(), prelude.to_owned())
    } else {
        let mut parts = prelude.splitn(2, char::is_whitespace);
        let name = parts.next().unwrap_or("").trim().to_owned();
        let query = parts.next().unwrap_or("").trim().to_owned();
        (name, query)
    }
}

fn keyframes_name(text: &str) -> String {
    let prelude = at_rule_prelude(text);
    let trimmed = prelude.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    unquoted.to_owned()
}

fn serialize_keyframes_name(name: &str) -> String {
    let needs_quote = name.is_empty()
        || name.eq_ignore_ascii_case("initial")
        || name.eq_ignore_ascii_case("inherit")
        || name.eq_ignore_ascii_case("unset")
        || name.eq_ignore_ascii_case("revert")
        || name.eq_ignore_ascii_case("revert-layer")
        || name.eq_ignore_ascii_case("none")
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if needs_quote {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name.to_owned()
    }
}

fn classify_rule(text: &str, in_keyframes: bool) -> i32 {
    if let Some(keyword) = at_keyword(text) {
        return match keyword.as_str() {
            "media" => 4,
            "supports" => 12,
            "container" => 28,
            "keyframes" | "-webkit-keyframes" => 7,
            "namespace" => 10,
            "font-face" => 5,
            "counter-style" => 11,
            "font-feature-values" => 14,
            "import" => 3,
            _ => 0,
        };
    }
    if in_keyframes {
        8
    } else if text.contains('{') {
        1
    } else {
        0
    }
}

fn proto_name_for_type(rule_type: i32) -> &'static str {
    match rule_type {
        1 => "CSSStyleRule",
        3 => "CSSImportRule",
        4 => "CSSMediaRule",
        5 => "CSSFontFaceRule",
        7 => "CSSKeyframesRule",
        8 => "CSSKeyframeRule",
        10 => "CSSNamespaceRule",
        11 => "CSSCounterStyleRule",
        12 => "CSSSupportsRule",
        14 => "CSSFontFeatureValuesRule",
        28 => "CSSContainerRule",
        _ => "CSSRule",
    }
}

fn is_valid_css_rule(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(keyword) = at_keyword(trimmed) {
        if keyword.is_empty() {
            return false;
        }
        if trimmed.contains('{') {
            return trimmed.ends_with('}') && rule_prelude(trimmed).len() > 1;
        }
        return trimmed.ends_with(';');
    }
    let Some(open) = trimmed.find('{') else {
        return false;
    };
    if !trimmed.ends_with('}') {
        return false;
    }
    let prelude = trimmed[..open].trim();
    if prelude.is_empty() {
        return false;
    }
    with_state(|s| s.page.doc.try_parse_selector_list(prelude).is_ok())
}

// ---------------------------------------------------------------------------
// CSS rule / rule-list object construction
// ---------------------------------------------------------------------------

fn create_rule_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    raw_text: &str,
    parent_sheet: Value,
    parent_rule: Value,
    sheet_h: Option<u32>,
    sheet_index: Option<u32>,
    in_keyframes: bool,
) -> Value {
    let text = normalize_css_text(raw_text);
    let rule_type = classify_rule(&text, in_keyframes);
    let proto =
        global_ctor_proto(vm, host, proto_name_for_type(rule_type)).or(vm.intrinsics.object_proto);
    let obj = alloc_ordinary(vm, proto);
    let text_val = intern_js_str(vm, &text);
    install_hidden(vm, host, obj, "__ks_text", text_val);
    install_hidden(vm, host, obj, "__ks_type", Value::from_i32(rule_type));
    install_hidden(vm, host, obj, "__ks_parent_sheet", parent_sheet);
    install_hidden(vm, host, obj, "__ks_parent_rule", parent_rule);
    install_hidden(
        vm,
        host,
        obj,
        "__ks_sheet_h",
        Value::from_i32(sheet_h.map(|v| v as i32).unwrap_or(-1)),
    );
    install_hidden(
        vm,
        host,
        obj,
        "__ks_sheet_index",
        Value::from_i32(sheet_index.map(|v| v as i32).unwrap_or(-1)),
    );
    if rule_type == 7 {
        let name = keyframes_name(&text);
        let name_val = intern_js_str(vm, &name);
        install_hidden(vm, host, obj, "__ks_name", name_val);
    }
    let value = Value::from_object(obj);
    if rule_type == 7 {
        let _ = sync_rule_children(vm, host, obj, value, true);
    }
    value
}

fn new_rule_list_object(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Value {
    let proto = global_ctor_proto(vm, host, "CSSRuleList").or(vm.intrinsics.object_proto);
    let obj = alloc_ordinary(vm, proto);
    install_hidden(vm, host, obj, "__ks_is_rule_list", Value::TRUE);
    Value::from_object(obj)
}

fn sheet_rule_list(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, h: HostHandle) -> Value {
    let key = format!("list{}", h.raw());
    if let Some(value) = registry_get(vm, host, &key)
        && value.is_object()
    {
        return value;
    }
    let list = new_rule_list_object(vm, host);
    registry_set(vm, host, &key, list);
    list
}

fn set_indexed_props(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    values: &[Value],
) -> Result<(), JsError> {
    let prev = get_hidden_value(vm, host, target, "__ks_idx_len")
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize;
    for (index, value) in values.iter().enumerate() {
        let key = intern_js_str(vm, &index.to_string());
        let desc = PropDesc::data(*value, false, true, true);
        let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), key, &desc)?;
    }
    for index in values.len()..prev {
        let atom = vm.intern(&index.to_string());
        let _ = wind::vm::delete_property(vm, host, Value::from_object(target), atom)?;
    }
    install_hidden(
        vm,
        host,
        target,
        "__ks_idx_len",
        Value::from_i32(values.len() as i32),
    );
    let len_key = intern_js_str(vm, "length");
    let desc = PropDesc::data(Value::from_i32(values.len() as i32), false, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(target), len_key, &desc)?;
    Ok(())
}

fn sync_rule_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    list_obj: ObjectId,
    texts: &[String],
    parent_sheet: Value,
    parent_rule: Value,
    sheet_h: Option<u32>,
    in_keyframes: bool,
) -> Result<Vec<Value>, JsError> {
    let mut values = Vec::with_capacity(texts.len());
    for (index, text) in texts.iter().enumerate() {
        let existing =
            get_prop_named(vm, host, Value::from_object(list_obj), &index.to_string()).ok();
        let mut reuse = None;
        if let Some(value) = existing
            && let Some(id) = value.as_object()
        {
            let old_text = hidden_text(vm, host, id, "__ks_text");
            let old_parent = get_hidden_value(vm, host, id, "__ks_parent_rule");
            if old_text == text.as_str() && old_parent == parent_rule {
                reuse = Some(value);
            }
        }
        let value = match reuse {
            Some(value) => value,
            None => create_rule_object(
                vm,
                host,
                text,
                parent_sheet,
                parent_rule,
                if parent_rule.is_object() {
                    None
                } else {
                    sheet_h
                },
                if parent_rule.is_object() {
                    None
                } else {
                    Some(index as u32)
                },
                in_keyframes,
            ),
        };
        if !parent_rule.is_object()
            && let Some(rule_id) = value.as_object()
        {
            install_hidden(
                vm,
                host,
                rule_id,
                "__ks_sheet_index",
                Value::from_i32(index as i32),
            );
        }
        let key = intern_js_str(vm, &index.to_string());
        let desc = PropDesc::data(value, false, true, true);
        let _ = wind::vm::define_own_property(vm, host, Value::from_object(list_obj), key, &desc)?;
        values.push(value);
    }
    let prev = get_hidden_value(vm, host, list_obj, "__ks_idx_len")
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize;
    for index in texts.len()..prev {
        let atom = vm.intern(&index.to_string());
        let _ = wind::vm::delete_property(vm, host, Value::from_object(list_obj), atom)?;
    }
    install_hidden(
        vm,
        host,
        list_obj,
        "__ks_idx_len",
        Value::from_i32(texts.len() as i32),
    );
    let len_key = intern_js_str(vm, "length");
    let desc = PropDesc::data(Value::from_i32(texts.len() as i32), false, false, true);
    let _ = wind::vm::define_own_property(vm, host, Value::from_object(list_obj), len_key, &desc)?;
    Ok(values)
}

fn normalized_sheet_rules(state: &WaveWindState, h: HostHandle) -> Vec<String> {
    match state.host_objs.get(h) {
        Some(HostObjData::StyleSheet { rules, .. }) => {
            let mut out = Vec::new();
            for raw in rules {
                out.extend(split_top_level_rules(raw));
            }
            out
        }
        _ => Vec::new(),
    }
}

fn write_sheet_rules(state: &mut WaveWindState, h: HostHandle, rules: Vec<String>) {
    if let Some(HostObjData::StyleSheet { rules: slot, .. }) = state.host_objs.get_mut(h) {
        *slot = rules;
    }
}

fn sheet_owner(state: &WaveWindState, h: HostHandle) -> Option<NodeId> {
    match state.host_objs.get(h) {
        Some(HostObjData::StyleSheet { owner, .. }) => *owner,
        _ => None,
    }
}

fn refresh_style_element_text(state: &mut WaveWindState, owner: Option<NodeId>, rules: &[String]) {
    let Some(node) = owner else {
        return;
    };
    let is_style = state
        .page
        .local_name(node)
        .map(|name| name.to_string())
        .is_some_and(|name| name == "style");
    if !is_style {
        return;
    }
    let css = rules.join("\n");
    state.page.set_text_content(node, &css);
    state.page.doc.update_style_element(node);
    state.page.mark_mutated();
}

fn js_array_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> usize {
    match get_prop_named(vm, host, value, "length") {
        Ok(len_val) => len_val
            .as_i32()
            .or_else(|| len_val.as_f64().map(|f| f as i32))
            .unwrap_or(0)
            .max(0) as usize,
        Err(_) => 0,
    }
}

fn sheet_meta_constructed_key(h: HostHandle) -> String {
    format!("sheet_constructed_{}", h.raw())
}

fn sheet_meta_base_url_key(h: HostHandle) -> String {
    format!("sheet_base_url_{}", h.raw())
}

fn sheet_meta_media_key(h: HostHandle) -> String {
    format!("sheet_media_{}", h.raw())
}

fn sheet_meta_doc_key(h: HostHandle) -> String {
    format!("sheet_doc_{}", h.raw())
}

fn sheet_meta_media_list_key(h: HostHandle) -> String {
    format!("sheet_media_list_{}", h.raw())
}

fn node_sheet_key(node: NodeId) -> String {
    format!("node_sheet_{}", node.raw())
}

fn link_explicit_enabled_key(node: NodeId) -> String {
    format!("link_explicit_enabled_{}", node.raw())
}

fn sheet_is_constructed(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, h: HostHandle) -> bool {
    registry_get(vm, host, &sheet_meta_constructed_key(h)).is_some_and(is_truthy)
}

fn sheet_mark_constructed(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, h: HostHandle) {
    registry_set(vm, host, &sheet_meta_constructed_key(h), Value::TRUE);
}

fn registry_str(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: &str) -> Option<String> {
    let value = registry_get(vm, host, key)?;
    Some(with_js_str(vm, value, |text| text.to_owned()))
}

fn sheet_base_url(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, h: HostHandle) -> Option<String> {
    registry_str(vm, host, &sheet_meta_base_url_key(h))
}

fn sheet_media_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, h: HostHandle) -> String {
    registry_str(vm, host, &sheet_meta_media_key(h)).unwrap_or_default()
}

fn sheet_constructor_doc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
) -> Option<NodeId> {
    let value = registry_get(vm, host, &sheet_meta_doc_key(h))?;
    let raw = value.as_i32()?;
    (raw >= 0).then(|| NodeId::from_raw(raw as u32)).flatten()
}

fn js_array_push(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array: Value,
    item: Value,
) -> Result<(), JsError> {
    if array.as_object().is_none() {
        return Ok(());
    }
    let push = get_prop_named(vm, host, array, "push")?;
    if wind::vm::is_callable(vm, push) {
        let _ = vm.call_value(push, array, &[item], host)?;
    }
    Ok(())
}

fn replace_js_array_contents(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    array: Value,
    items: &[Value],
) -> Result<(), JsError> {
    let len_atom = vm.intern("length");
    let _ = wind::vm::set_property(vm, host, array, len_atom, Value::from_i32(0), false)?;
    for (index, item) in items.iter().enumerate() {
        let atom = vm.intern(&index.to_string());
        let _ = wind::vm::set_property(vm, host, array, atom, *item, false)?;
    }
    let _ = wind::vm::set_property(
        vm,
        host,
        array,
        len_atom,
        Value::from_i32(items.len() as i32),
        false,
    )?;
    Ok(())
}

fn read_js_array_values(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Vec<Value> {
    let len = js_array_length(vm, host, value);
    let mut out = Vec::with_capacity(len);
    for index in 0..len {
        if let Ok(item) = get_prop_named(vm, host, value, &index.to_string()) {
            out.push(item);
        }
    }
    out
}

fn read_raw_nodes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Vec<NodeId> {
    read_js_array_values(vm, host, value)
        .into_iter()
        .filter_map(|item| item.as_i32())
        .filter(|raw| *raw >= 0)
        .filter_map(|raw| NodeId::from_raw(raw as u32))
        .collect()
}

fn scope_is_shadow(vm: &Vm, node: NodeId) -> bool {
    with_state(|s| s.page.node_type(node) == 11)
}

fn scope_key_for_node(vm: &Vm, node: NodeId) -> String {
    if scope_is_shadow(vm, node) {
        format!("shadow_{}", node.raw())
    } else {
        format!("doc_{}", node.raw())
    }
}

fn register_adopted_scope(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let key = format!("adopted_scope_node_{}", node.raw());
    if registry_get(vm, host, &key).is_some() {
        return;
    }
    registry_set(vm, host, &key, Value::TRUE);
    let scopes = match registry_get(vm, host, "adopted_scopes") {
        Some(value) if value.is_object() => value,
        _ => {
            let array = make_js_array(vm, host, &[], None);
            registry_set(vm, host, "adopted_scopes", array);
            array
        }
    };
    let _ = js_array_push(vm, host, scopes, Value::from_i32(node.raw() as i32));
}

fn adopted_scope_nodes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Vec<NodeId> {
    let Some(scopes) = registry_get(vm, host, "adopted_scopes") else {
        return Vec::new();
    };
    if !scopes.is_object() {
        return Vec::new();
    }
    read_raw_nodes(vm, host, scopes)
}

fn adopted_array_for_scope(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, scope_key: &str) -> Value {
    let key = format!("adopted_array_{scope_key}");
    if let Some(value) = registry_get(vm, host, &key)
        && value.is_object()
    {
        return value;
    }
    let array = make_js_array(vm, host, &[], None);
    registry_set(vm, host, &key, array);
    array
}

fn rewrite_css_urls(css: &str, base: &Url) -> String {
    let lower = css.to_ascii_lowercase();
    let mut out = String::with_capacity(css.len());
    let mut last = 0usize;
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find("url(") {
        let pos = search + rel;
        let open_end = pos + 4;
        let Some(close_rel) = css[open_end..].find(')') else {
            break;
        };
        let close = open_end + close_rel;
        let inner = css[open_end..close].trim();
        let unquoted = inner
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| inner.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(inner)
            .trim();
        let replacement =
            if unquoted.is_empty() || unquoted.starts_with('#') || Url::parse(unquoted).is_ok() {
                css[pos..=close].to_owned()
            } else if let Ok(joined) = base.join(unquoted) {
                format!("url(\"{}\")", joined.as_str())
            } else {
                css[pos..=close].to_owned()
            };
        out.push_str(&css[last..pos]);
        out.push_str(&replacement);
        last = close + 1;
        search = last;
    }
    out.push_str(&css[last..]);
    out
}

fn adopted_sheet_entries_for_scope(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    scope_key: &str,
) -> Vec<(String, bool)> {
    let Some(sheets) = registry_get(vm, host, &format!("adopted_array_{scope_key}")) else {
        return Vec::new();
    };
    if !sheets.is_object() {
        return Vec::new();
    }
    let items = read_js_array_values(vm, host, sheets);
    let mut entries = Vec::new();
    for item in items {
        let Some(h) = host_handle_of(vm, item) else {
            continue;
        };
        let (rules, disabled) = with_state(|s| match s.host_objs.get(h) {
            Some(HostObjData::StyleSheet { disabled, .. }) => {
                (normalized_sheet_rules(s, h), *disabled)
            }
            _ => (Vec::new(), false),
        });
        let mut css = rules.join("\n");
        if let Some(base_str) = sheet_base_url(vm, host, h)
            && let Ok(base) = Url::parse(&base_str)
        {
            css = rewrite_css_urls(&css, &base);
        }
        entries.push((css, disabled));
    }
    entries
}

fn sync_adopted_scope(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, scope_node: NodeId) {
    let scope_key = scope_key_for_node(vm, scope_node);
    let is_shadow = scope_is_shadow(vm, scope_node);
    let entries = adopted_sheet_entries_for_scope(vm, host, &scope_key);
    let mut sig = String::new();
    for (css, disabled) in &entries {
        sig.push(if *disabled { 'D' } else { 'E' });
        sig.push_str(&css.len().to_string());
        sig.push(':');
        sig.push_str(css);
        sig.push('\n');
    }
    let nodes_key = format!("adopted_nodes_{scope_key}");
    let sig_key = format!("adopted_sig_{scope_key}");
    let current = registry_str(vm, host, &sig_key).unwrap_or_default();
    let old_nodes = registry_get(vm, host, &nodes_key)
        .map(|value| read_raw_nodes(vm, host, value))
        .unwrap_or_default();
    let mut valid = current == sig;
    if valid {
        for old in &old_nodes {
            let still_present = if is_shadow {
                with_state(|s| s.page.parent_node(*old) == Some(scope_node))
            } else {
                with_state_mut(|s| s.page.doc.stylesheet_disabled(*old).is_some())
            };
            if !still_present {
                valid = false;
                break;
            }
        }
    }
    if valid {
        return;
    }
    for old in &old_nodes {
        with_state_mut(|s| {
            s.page.doc.remove_stylesheet_for_node(*old);
            if is_shadow {
                let _ = s.page.remove_child(scope_node, *old);
            }
            s.page.mark_mutated();
        });
        registry_set(
            vm,
            host,
            &format!("adopted_style_node_{}", old.raw()),
            Value::FALSE,
        );
    }
    let mut new_raws = Vec::with_capacity(entries.len());
    for (css, disabled) in &entries {
        if is_shadow {
            let style_node = with_state_mut(|s| s.page.create_element(LocalName::from("style")));
            with_state_mut(|s| {
                s.page.set_text_content(style_node, css);
                let _ = s.page.append_child(scope_node, style_node);
                s.page.doc.update_style_element(style_node);
                s.page.mark_mutated();
            });
            if *disabled {
                with_state_mut(|s| {
                    s.page.doc.set_stylesheet_disabled(style_node, true);
                    s.page.mark_mutated();
                });
            }
            registry_set(
                vm,
                host,
                &format!("adopted_style_node_{}", style_node.raw()),
                Value::TRUE,
            );
            new_raws.push(style_node.raw() as i32);
        } else {
            let style_node = with_state_mut(|s| s.page.create_element(LocalName::from("div")));
            with_state_mut(|s| {
                s.page
                    .doc
                    .insert_stylesheet_at(style_node, css, None, usize::MAX);
                if *disabled {
                    s.page.doc.set_stylesheet_disabled(style_node, true);
                }
                s.page.mark_mutated();
            });
            registry_set(
                vm,
                host,
                &format!("adopted_style_node_{}", style_node.raw()),
                Value::TRUE,
            );
            new_raws.push(style_node.raw() as i32);
        }
    }
    with_state_mut(|s| {
        s.page.doc.request_full_restyle();
        s.page.mark_mutated();
    });
    let raw_values: Vec<Value> = new_raws.iter().map(|raw| Value::from_i32(*raw)).collect();
    let nodes_value = make_js_array(vm, host, &raw_values, None);
    registry_set(vm, host, &nodes_key, nodes_value);
    let sig_value = intern_js_str(vm, &sig);
    registry_set(vm, host, &sig_key, sig_value);
}

fn sync_adopted_style_sheets(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let scopes = adopted_scope_nodes(vm, host);
    for node in scopes {
        sync_adopted_scope(vm, host, node);
    }
}

fn sheet_namespaces(
    state: &WaveWindState,
    h: HostHandle,
) -> (Option<String>, Vec<(String, String)>) {
    let mut default_ns = None;
    let mut prefixes = Vec::new();
    for rule in normalized_sheet_rules(state, h) {
        if let Some((prefix, url)) = parse_namespace_rule(&rule) {
            match prefix {
                Some(prefix) => prefixes.push((prefix, url)),
                None => default_ns = Some(url),
            }
        }
    }
    (default_ns, prefixes)
}

fn sync_sheet_rule_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
    sheet_value: Value,
) -> Result<Value, JsError> {
    let list = sheet_rule_list(vm, host, h);
    let list_obj = list.as_object().expect("rule list object");
    let texts = with_state(|s| normalized_sheet_rules(&s, h));
    sync_rule_list(
        vm,
        host,
        list_obj,
        &texts,
        sheet_value,
        Value::NULL,
        Some(h.raw()),
        false,
    )?;
    Ok(list)
}

fn sync_rule_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    rule_obj: ObjectId,
    rule_value: Value,
    in_keyframes: bool,
) -> Result<Vec<Value>, JsError> {
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let texts = split_top_level_rules(rule_body(&text));
    let existing = get_hidden_value(vm, host, rule_obj, "__ks_rules_list");
    let list_value = if existing.is_object() {
        existing
    } else {
        let list = new_rule_list_object(vm, host);
        install_hidden(vm, host, rule_obj, "__ks_rules_list", list);
        list
    };
    let list_obj = list_value.as_object().expect("rule list object");
    let parent_sheet = get_hidden_value(vm, host, rule_obj, "__ks_parent_sheet");
    let raw_h = get_hidden_value(vm, host, rule_obj, "__ks_sheet_h")
        .as_i32()
        .unwrap_or(-1);
    let sheet_h = if raw_h >= 0 { Some(raw_h as u32) } else { None };
    let values = sync_rule_list(
        vm,
        host,
        list_obj,
        &texts,
        parent_sheet,
        rule_value,
        sheet_h,
        in_keyframes,
    )?;
    if in_keyframes {
        set_indexed_props(vm, host, rule_obj, &values)?;
    }
    Ok(values)
}

fn style_decl_for_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    rule_obj: ObjectId,
) -> Result<Value, JsError> {
    let existing = get_hidden_value(vm, host, rule_obj, "__ks_style");
    if existing.is_object() {
        return Ok(existing);
    }
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let body = rule_body(&text).to_owned();
    let node = with_state_mut(|s| s.page.create_element(LocalName::from("div")));
    with_state_mut(|s| {
        let _ = inline_set_css_text(&mut s.page, node, &body);
    });
    let style = get_or_create_style_decl(vm, node);
    install_hidden(vm, host, rule_obj, "__ks_style", style);
    registry_set(
        vm,
        host,
        &format!("rule_style_node_{}", node.raw()),
        Value::from_object(rule_obj),
    );
    Ok(style)
}

fn sync_rule_from_style_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let Some(rule_value) = registry_get(vm, host, &format!("rule_style_node_{}", node.raw()))
    else {
        return;
    };
    let Some(rule_obj) = rule_value.as_object() else {
        return;
    };
    let old_text = hidden_text(vm, host, rule_obj, "__ks_text");
    let body = with_state_mut(|s| inline_get_css_text(&mut s.page, node));
    let prelude = old_text.split('{').next().unwrap_or("").trim();
    let new_text = normalize_css_text(&format!("{prelude} {{ {body} }}"));
    if new_text != old_text {
        let _ = update_sheet_rule_text(vm, host, rule_obj, &new_text);
    }
}

// ---------------------------------------------------------------------------
// Property-name conversion
// ---------------------------------------------------------------------------

/// Converts a JS style property name (`backgroundColor`, `cssFloat`, `--x`) to CSS syntax.
fn js_prop_to_css(key: &str) -> Option<String> {
    if key.is_empty() {
        return None;
    }
    if key.starts_with("--") {
        return Some(key.to_owned());
    }
    if key == "cssFloat" || key == "styleFloat" {
        return Some("float".to_owned());
    }
    let mut out = String::with_capacity(key.len() + 4);
    for (i, ch) in key.chars().enumerate() {
        if ch == '_' {
            out.push('-');
        } else if ch.is_ascii_uppercase() {
            if i == 0 || !out.ends_with('-') {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn normalize_css_prop_name(prop: &str) -> String {
    let trimmed = prop.trim();
    if trimmed.starts_with("--") {
        trimmed.to_owned()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn camel_to_kebab(key: &str) -> String {
    let mut out = String::with_capacity(key.len() + 4);
    for ch in key.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn kebab_to_camel(key: &str) -> String {
    let mut out = String::with_capacity(key.len());
    let mut upper_next = false;
    for ch in key.chars() {
        if ch == '-' {
            upper_next = true;
        } else if upper_next {
            out.push(ch.to_ascii_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Inline style helpers backed by Wave's Stylo declaration block
// ---------------------------------------------------------------------------

fn style_attr_text(page: &WavePage, node: NodeId) -> Option<String> {
    page.get_attribute(node, &LocalName::from("style"))
        .map(|(_, value)| value.to_owned())
}

fn parse_inline_block(doc: &wave_dom::Document, text: &str) -> PropertyDeclarationBlock {
    let url_data = doc.url_extra_data();
    parse_style_attribute(
        text,
        url_data,
        None,
        QuirksMode::NoQuirks,
        CssRuleType::Style,
    )
}

fn decl_id_name(id: PropertyDeclarationId<'_>) -> String {
    match id {
        PropertyDeclarationId::Longhand(longhand) => {
            NonCustomPropertyId::from(longhand).name().to_owned()
        }
        PropertyDeclarationId::Custom(name) => format!("--{}", name),
    }
}

fn inline_get_value(page: &mut WavePage, node: NodeId, prop: &str) -> String {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return String::new();
    };
    page.doc
        .read_inline_style(node, |block| {
            let mut out = String::new();
            let _ = block.property_value_to_css(&id, &mut out);
            out
        })
        .unwrap_or_default()
}

fn inline_get_priority(page: &mut WavePage, node: NodeId, prop: &str) -> String {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return String::new();
    };
    page.doc
        .read_inline_style(node, |block| {
            if block.property_priority(&id).important() {
                "important".to_owned()
            } else {
                String::new()
            }
        })
        .unwrap_or_default()
}

fn inline_set_property(
    page: &mut WavePage,
    node: NodeId,
    prop: &str,
    value: &str,
    priority: &str,
) -> bool {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return false;
    };
    if value.is_empty() {
        let changed = page.doc.change_inline_style(node, |current, _| {
            let mut next = current.clone();
            let first = next.first_declaration_to_remove(&id)?;
            next.remove_property(&id, first);
            Some(next)
        });
        if changed {
            page.mark_mutated();
        }
        return changed;
    }
    let importance = if priority.eq_ignore_ascii_case("important") {
        Importance::Important
    } else {
        Importance::Normal
    };
    let changed = page.doc.change_inline_style(node, |current, url_data| {
        let mut declarations = SourcePropertyDeclaration::default();
        parse_one_declaration_into(
            &mut declarations,
            id.clone(),
            value,
            Origin::Author,
            url_data,
            None,
            ParsingMode::DEFAULT,
            QuirksMode::NoQuirks,
            CssRuleType::Style,
        )
        .ok()?;
        let mut updates = SourcePropertyDeclarationUpdate::default();
        if !current.prepare_for_update(&declarations, importance, &mut updates) {
            return None;
        }
        let mut next = current.clone();
        next.update(declarations.drain(), importance, &mut updates);
        Some(next)
    });
    if changed {
        page.mark_mutated();
    }
    changed
}

fn inline_remove_property(page: &mut WavePage, node: NodeId, prop: &str) -> Option<String> {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return None;
    };
    let mut old = None;
    let changed = page.doc.change_inline_style(node, |current, _| {
        let mut next = current.clone();
        let first = next.first_declaration_to_remove(&id)?;
        let mut value = String::new();
        let _ = next.property_value_to_css(&id, &mut value);
        old = Some(value);
        next.remove_property(&id, first);
        Some(next)
    });
    if changed {
        page.mark_mutated();
        old
    } else {
        None
    }
}

fn inline_get_css_text(page: &mut WavePage, node: NodeId) -> String {
    page.doc
        .read_inline_style(node, |block| {
            let mut out = String::new();
            let _ = block.to_css(&mut out);
            out
        })
        .unwrap_or_default()
}

fn inline_set_css_text(page: &mut WavePage, node: NodeId, text: &str) -> bool {
    let parsed = parse_inline_block(&page.doc, text);
    let changed = page.doc.change_inline_style(node, move |_, _| Some(parsed));
    if changed {
        page.mark_mutated();
    }
    changed
}

// ---------------------------------------------------------------------------
// Computed style helpers backed by Wave's resolved Stylo style
// ---------------------------------------------------------------------------

fn computed_value_for_cv(cv: &style::properties::ComputedValues, prop: &str) -> String {
    let Ok(id) = PropertyId::parse_enabled_for_all_content(prop) else {
        return String::new();
    };
    match id.longhand_id() {
        Some(longhand) => cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)),
        None => match &id {
            PropertyId::Custom(name) => {
                cv.computed_value_to_string(PropertyDeclarationId::Custom(name))
            }
            _ => String::new(),
        },
    }
}

fn collapse_four(values: &[String]) -> String {
    if values.len() < 4 {
        return values.join(" ");
    }
    let (top, right, bottom, left) = (&values[0], &values[1], &values[2], &values[3]);
    if top == right && right == bottom && bottom == left {
        top.clone()
    } else if top == bottom && left == right {
        format!("{} {}", top, right)
    } else if left == right {
        format!("{} {} {}", top, right, bottom)
    } else {
        format!("{} {} {} {}", top, right, bottom, left)
    }
}

fn computed_shorthand_value(page: &mut WavePage, node: NodeId, prop: &str) -> Option<String> {
    let (kind, parts): (u8, &[&str]) = match prop {
        "margin" => (
            4,
            &["margin-top", "margin-right", "margin-bottom", "margin-left"],
        ),
        "padding" => (
            4,
            &[
                "padding-top",
                "padding-right",
                "padding-bottom",
                "padding-left",
            ],
        ),
        "inset" => (4, &["top", "right", "bottom", "left"]),
        "border-width" => (
            4,
            &[
                "border-top-width",
                "border-right-width",
                "border-bottom-width",
                "border-left-width",
            ],
        ),
        "border-style" => (
            4,
            &[
                "border-top-style",
                "border-right-style",
                "border-bottom-style",
                "border-left-style",
            ],
        ),
        "border-color" => (
            4,
            &[
                "border-top-color",
                "border-right-color",
                "border-bottom-color",
                "border-left-color",
            ],
        ),
        "border-radius" => (
            4,
            &[
                "border-top-left-radius",
                "border-top-right-radius",
                "border-bottom-right-radius",
                "border-bottom-left-radius",
            ],
        ),
        "overflow" => (2, &["overflow-x", "overflow-y"]),
        "gap" => (2, &["row-gap", "column-gap"]),
        _ => return None,
    };
    let values = page.doc.with_computed_style(node, |cv| {
        parts
            .iter()
            .map(|part| computed_value_for_cv(cv, part))
            .collect::<Vec<_>>()
    })?;
    if values.iter().any(|value| value.is_empty()) {
        return None;
    }
    if kind == 2 {
        if values[0] == values[1] {
            Some(values[0].clone())
        } else {
            Some(format!("{} {}", values[0], values[1]))
        }
    } else {
        Some(collapse_four(&values))
    }
}

fn computed_get_value(page: &mut WavePage, node: NodeId, prop: &str) -> String {
    page.doc.resolve_styles();
    if let Some(value) = page
        .doc
        .with_computed_style(node, |cv| computed_value_for_cv(cv, prop))
        && !value.is_empty()
    {
        return value;
    }
    if let Some(value) = computed_shorthand_value(page, node, prop)
        && !value.is_empty()
    {
        return value;
    }
    inline_get_value(page, node, prop)
}

fn computed_get_css_text(page: &mut WavePage, node: NodeId) -> String {
    page.doc.resolve_styles();
    page.doc
        .with_computed_style(node, |cv| {
            let mut out = String::new();
            for &prop in COMPUTED_CORE_PROPS {
                let value = computed_value_for_cv(cv, prop);
                if value.is_empty() {
                    continue;
                }
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(prop);
                out.push_str(": ");
                out.push_str(&value);
                out.push(';');
            }
            out
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Token list helpers
// ---------------------------------------------------------------------------

fn parse_token_list_value(value: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for token in value.split_ascii_whitespace() {
        if !tokens.iter().any(|t| t == token) {
            tokens.push(token.to_owned());
        }
    }
    tokens
}

fn token_list_tokens(
    state: &Rc<RefCell<WaveWindState>>,
    node: NodeId,
    attr: &'static str,
) -> Vec<String> {
    let s = state.borrow();
    s.page
        .get_attribute(node, &LocalName::from(attr))
        .map(|(_, value)| parse_token_list_value(value))
        .unwrap_or_default()
}

fn validate_token(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, token: &str) -> Result<(), JsError> {
    if token.is_empty() {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "The token provided must not be empty.",
        ));
    }
    if token.chars().any(char::is_whitespace) {
        return Err(throw_dom_exception(
            vm,
            host,
            "InvalidCharacterError",
            "The token provided contains HTML space characters, which are not valid in tokens.",
        ));
    }
    Ok(())
}

fn token_list_set(
    state: &Rc<RefCell<WaveWindState>>,
    node: NodeId,
    attr: &'static str,
    tokens: &[String],
) {
    let old = {
        let s = state.borrow();
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| value.to_owned())
    };
    let joined = tokens.join(" ");
    {
        let mut s = state.borrow_mut();
        let _ = s.page.set_attribute(node, LocalName::from(attr), &joined);
    }
    crate::observers::notify_attribute(node, attr, old);
}

fn token_list_read(node: NodeId, attr: &'static str) -> Vec<String> {
    with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| parse_token_list_value(value))
            .unwrap_or_default()
    })
}

fn token_list_update(node: NodeId, attr: &'static str, tokens: &[String]) {
    let old = with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| value.to_owned())
    });
    let joined = tokens.join(" ");
    with_state_mut(|s| {
        let _ = s.page.set_attribute(node, LocalName::from(attr), &joined);
    });
    crate::observers::notify_attribute(node, attr, old);
}

fn token_target(vm: &Vm, this: Value) -> Result<(NodeId, &'static str), JsError> {
    let h = host_handle_of(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::TokenList { node, attr }) => Some((*node, *attr)),
        _ => None,
    })
    .ok_or_else(|| type_error("Illegal invocation"))
}

fn style_target(vm: &Vm, this: Value) -> Result<(NodeId, bool), JsError> {
    let h = host_handle_of(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::CssStyleDecl { node, computed }) => Some((*node, *computed)),
        _ => None,
    })
    .ok_or_else(|| type_error("Illegal invocation"))
}

fn sheet_handle(vm: &Vm, this: Value) -> Result<HostHandle, JsError> {
    let h = host_handle_of(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    let ok = with_state(|s| matches!(s.host_objs.get(h), Some(HostObjData::StyleSheet { .. })));
    if ok {
        Ok(h)
    } else {
        Err(type_error("Illegal invocation"))
    }
}

fn style_prop_at(
    state: &Rc<RefCell<WaveWindState>>,
    node: NodeId,
    computed: bool,
    index: u32,
) -> Option<String> {
    if computed {
        return COMPUTED_CORE_PROPS
            .get(index as usize)
            .map(|prop| (*prop).to_owned());
    }
    let mut s = state.borrow_mut();
    s.page
        .doc
        .read_inline_style(node, |block| {
            block
                .declarations()
                .get(index as usize)
                .map(|declaration| decl_id_name(declaration.id()))
        })
        .flatten()
}

// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------

pub fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let object_proto = vm.intrinsics.object_proto;
    let style_decl_proto = alloc_ordinary(vm, object_proto);
    let token_list_proto = alloc_ordinary(vm, object_proto);
    let style_sheet_proto = alloc_ordinary(vm, object_proto);

    with_state_mut(|s| {
        s.protos.css_style_declaration = Some(style_decl_proto);
        s.protos.dom_token_list = Some(token_list_proto);
        s.protos.css_style_sheet = Some(style_sheet_proto);
    });

    // CSSStyleDeclaration.prototype
    install_accessor(
        vm,
        host,
        style_decl_proto,
        "cssText",
        Some(js_style_css_text_get),
        Some(js_style_css_text_set),
    );
    install_accessor(
        vm,
        host,
        style_decl_proto,
        "length",
        Some(js_style_length_get),
        None,
    );
    install_method(vm, host, style_decl_proto, "item", js_style_item);
    install_method(
        vm,
        host,
        style_decl_proto,
        "getPropertyValue",
        js_style_get_property_value,
    );
    install_method(
        vm,
        host,
        style_decl_proto,
        "getPropertyPriority",
        js_style_get_property_priority,
    );
    install_method(
        vm,
        host,
        style_decl_proto,
        "setProperty",
        js_style_set_property,
    );
    install_method(
        vm,
        host,
        style_decl_proto,
        "removeProperty",
        js_style_remove_property,
    );
    install_method(vm, host, style_decl_proto, "toString", js_style_to_string);
    install_ctor(
        vm,
        host,
        "CSSStyleDeclaration",
        style_decl_proto,
        js_css_style_declaration_ctor,
    );

    // DOMTokenList.prototype
    install_accessor(
        vm,
        host,
        token_list_proto,
        "value",
        Some(js_token_list_value_get),
        Some(js_token_list_value_set),
    );
    install_accessor(
        vm,
        host,
        token_list_proto,
        "length",
        Some(js_token_list_length_get),
        None,
    );
    install_method(vm, host, token_list_proto, "item", js_token_list_item);
    install_method(
        vm,
        host,
        token_list_proto,
        "contains",
        js_token_list_contains,
    );
    install_method(vm, host, token_list_proto, "add", js_token_list_add);
    install_method(vm, host, token_list_proto, "remove", js_token_list_remove);
    install_method(vm, host, token_list_proto, "toggle", js_token_list_toggle);
    install_method(vm, host, token_list_proto, "replace", js_token_list_replace);
    install_method(
        vm,
        host,
        token_list_proto,
        "supports",
        js_token_list_supports,
    );
    install_method(
        vm,
        host,
        token_list_proto,
        "forEach",
        js_token_list_for_each,
    );
    install_method(
        vm,
        host,
        token_list_proto,
        "toString",
        js_token_list_to_string,
    );
    install_ctor(
        vm,
        host,
        "DOMTokenList",
        token_list_proto,
        js_dom_token_list_ctor,
    );

    // CSSStyleSheet.prototype
    install_accessor(
        vm,
        host,
        style_sheet_proto,
        "cssRules",
        Some(js_style_sheet_rules_get),
        None,
    );
    install_accessor(
        vm,
        host,
        style_sheet_proto,
        "rules",
        Some(js_style_sheet_rules_get),
        None,
    );
    install_accessor(
        vm,
        host,
        style_sheet_proto,
        "disabled",
        Some(js_style_sheet_disabled_get),
        Some(js_style_sheet_disabled_set),
    );
    install_accessor(
        vm,
        host,
        style_sheet_proto,
        "href",
        Some(js_style_sheet_href_get),
        None,
    );
    install_accessor(
        vm,
        host,
        style_sheet_proto,
        "ownerNode",
        Some(js_style_sheet_owner_node_get),
        None,
    );
    install_accessor(
        vm,
        host,
        style_sheet_proto,
        "ownerRule",
        Some(js_style_sheet_owner_rule_get),
        None,
    );
    install_accessor(
        vm,
        host,
        style_sheet_proto,
        "title",
        Some(js_style_sheet_title_get),
        None,
    );
    install_accessor(
        vm,
        host,
        style_sheet_proto,
        "media",
        Some(js_style_sheet_media_get),
        None,
    );
    install_method(
        vm,
        host,
        style_sheet_proto,
        "insertRule",
        js_style_sheet_insert_rule,
    );
    install_method(
        vm,
        host,
        style_sheet_proto,
        "deleteRule",
        js_style_sheet_delete_rule,
    );
    install_ctor(
        vm,
        host,
        "CSSStyleSheet",
        style_sheet_proto,
        js_css_style_sheet_ctor,
    );

    // window.getComputedStyle and window.CSS
    let global = vm.global_object.expect("global object");
    install_method(vm, host, global, "getComputedStyle", js_get_computed_style);
    let css_obj = alloc_ordinary(vm, object_proto);
    install_method(vm, host, css_obj, "escape", js_css_escape);
    install_method(vm, host, css_obj, "supports", js_css_supports);
    install_data(
        vm,
        host,
        global,
        "CSS",
        Value::from_object(css_obj),
        true,
        false,
        true,
    );
    install_cssom_extensions(
        vm,
        host,
        object_proto,
        style_decl_proto,
        token_list_proto,
        style_sheet_proto,
        css_obj,
    );
}

// ---------------------------------------------------------------------------
// Extended CSSOM prototypes: CSSRule hierarchy, CSSRuleList, constructable sheets
// ---------------------------------------------------------------------------

fn js_illegal_constructor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

fn install_cssom_extensions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object_proto: Option<ObjectId>,
    style_decl_proto: ObjectId,
    token_list_proto: ObjectId,
    style_sheet_proto: ObjectId,
    css_obj: ObjectId,
) {
    // CSS namespace object @@toStringTag.
    let css_tag = intern_js_str(vm, "CSS");
    install_symbol_data(vm, host, css_obj, "toStringTag", css_tag, false);

    // CSSStyleDeclaration: iterable over property names and @@toStringTag.
    install_symbol_method(vm, host, style_decl_proto, "iterator", js_style_iterator);
    let decl_tag = intern_js_str(vm, "CSSStyleDeclaration");
    install_symbol_data(vm, host, style_decl_proto, "toStringTag", decl_tag, false);

    // DOMTokenList: borrow Array.prototype's iteration methods (same function objects) and
    // expose the class string.
    if let Some(array_proto) = vm.intrinsics.array_proto {
        for name in ["keys", "values", "entries", "forEach"] {
            let atom = vm.intern(name);
            if let Ok(func) =
                wind::vm::get_property(vm, host, Value::from_object(array_proto), atom)
                && !func.is_undefined()
            {
                install_data(vm, host, token_list_proto, name, func, true, false, true);
            }
        }
        if let Some(iter_func) = get_symbol_property(vm, host, array_proto, "iterator") {
            install_symbol_data(vm, host, token_list_proto, "iterator", iter_func, true);
        }
    }
    let token_list_tag = intern_js_str(vm, "DOMTokenList");
    install_symbol_data(
        vm,
        host,
        token_list_proto,
        "toStringTag",
        token_list_tag,
        false,
    );

    // CSSStyleSheet: constructable methods and @@toStringTag.
    install_method(
        vm,
        host,
        style_sheet_proto,
        "replaceSync",
        js_style_sheet_replace_sync,
    );
    install_method(
        vm,
        host,
        style_sheet_proto,
        "replace",
        js_style_sheet_replace,
    );
    install_method(
        vm,
        host,
        style_sheet_proto,
        "addRule",
        js_style_sheet_add_rule,
    );
    install_method(
        vm,
        host,
        style_sheet_proto,
        "removeRule",
        js_style_sheet_remove_rule,
    );
    let sheet_tag = intern_js_str(vm, "CSSStyleSheet");
    install_symbol_data(vm, host, style_sheet_proto, "toStringTag", sheet_tag, false);

    // MediaList.
    let media_list_proto = alloc_ordinary(vm, object_proto);
    install_accessor(
        vm,
        host,
        media_list_proto,
        "length",
        Some(js_media_list_length_get),
        None,
    );
    install_accessor(
        vm,
        host,
        media_list_proto,
        "mediaText",
        Some(js_media_list_text_get),
        Some(js_media_list_text_set),
    );
    install_method(vm, host, media_list_proto, "item", js_media_list_item);
    install_method(
        vm,
        host,
        media_list_proto,
        "appendMedium",
        js_media_list_append_medium,
    );
    install_method(
        vm,
        host,
        media_list_proto,
        "deleteMedium",
        js_media_list_delete_medium,
    );
    install_method(
        vm,
        host,
        media_list_proto,
        "toString",
        js_media_list_to_string,
    );
    let media_list_tag = intern_js_str(vm, "MediaList");
    install_symbol_data(
        vm,
        host,
        media_list_proto,
        "toStringTag",
        media_list_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "MediaList",
        media_list_proto,
        js_illegal_constructor,
    );

    // Document / ShadowRoot style sheet collections and adoptedStyleSheets overrides.
    if let Some(doc_proto) = global_ctor_proto(vm, host, "Document") {
        install_accessor(
            vm,
            host,
            doc_proto,
            "styleSheets",
            Some(js_document_style_sheets),
            None,
        );
        install_accessor(
            vm,
            host,
            doc_proto,
            "adoptedStyleSheets",
            Some(js_adopted_style_sheets_get),
            Some(js_adopted_style_sheets_set),
        );
    }
    if let Some(shadow_proto) = global_ctor_proto(vm, host, "ShadowRoot") {
        install_accessor(
            vm,
            host,
            shadow_proto,
            "styleSheets",
            Some(js_shadow_style_sheets),
            None,
        );
        install_accessor(
            vm,
            host,
            shadow_proto,
            "adoptedStyleSheets",
            Some(js_adopted_style_sheets_get),
            Some(js_adopted_style_sheets_set),
        );
        install_accessor(
            vm,
            host,
            shadow_proto,
            "innerHTML",
            Some(js_shadow_inner_html_get),
            Some(js_shadow_inner_html_set),
        );
    }
    if let Some(style_proto) = global_ctor_proto(vm, host, "HTMLStyleElement") {
        install_accessor(
            vm,
            host,
            style_proto,
            "sheet",
            Some(js_html_style_sheet_get),
            None,
        );
    }
    if let Some(link_proto) = global_ctor_proto(vm, host, "HTMLLinkElement") {
        install_accessor(
            vm,
            host,
            link_proto,
            "sheet",
            Some(js_html_link_sheet_get),
            None,
        );
    }

    // CSSRule and constants.
    let css_rule_proto = alloc_ordinary(vm, object_proto);
    install_accessor(
        vm,
        host,
        css_rule_proto,
        "type",
        Some(js_rule_type_get),
        None,
    );
    install_accessor(
        vm,
        host,
        css_rule_proto,
        "cssText",
        Some(js_rule_css_text_get),
        None,
    );
    install_accessor(
        vm,
        host,
        css_rule_proto,
        "parentRule",
        Some(js_rule_parent_rule_get),
        None,
    );
    install_accessor(
        vm,
        host,
        css_rule_proto,
        "parentStyleSheet",
        Some(js_rule_parent_style_sheet_get),
        None,
    );
    let rule_tag = intern_js_str(vm, "CSSRule");
    install_symbol_data(vm, host, css_rule_proto, "toStringTag", rule_tag, false);
    let css_rule_ctor = install_ctor(vm, host, "CSSRule", css_rule_proto, js_illegal_constructor);
    for (name, value) in [
        ("STYLE_RULE", 1),
        ("CHARSET_RULE", 2),
        ("IMPORT_RULE", 3),
        ("MEDIA_RULE", 4),
        ("FONT_FACE_RULE", 5),
        ("PAGE_RULE", 6),
        ("KEYFRAMES_RULE", 7),
        ("KEYFRAME_RULE", 8),
        ("MARGIN_RULE", 9),
        ("NAMESPACE_RULE", 10),
        ("COUNTER_STYLE_RULE", 11),
        ("SUPPORTS_RULE", 12),
        ("FONT_FEATURE_VALUES_RULE", 14),
        ("VIEWPORT_RULE", 15),
        ("CONTAINER_RULE", 28),
    ] {
        install_data(
            vm,
            host,
            css_rule_proto,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
        install_data(
            vm,
            host,
            css_rule_ctor,
            name,
            Value::from_i32(value),
            false,
            true,
            false,
        );
    }

    // CSSStyleRule.
    let style_rule_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        style_rule_proto,
        "selectorText",
        Some(js_style_rule_selector_text_get),
        Some(js_style_rule_selector_text_set),
    );
    install_accessor(
        vm,
        host,
        style_rule_proto,
        "style",
        Some(js_style_rule_style_get),
        Some(js_style_rule_style_set),
    );
    let style_rule_tag = intern_js_str(vm, "CSSStyleRule");
    install_symbol_data(
        vm,
        host,
        style_rule_proto,
        "toStringTag",
        style_rule_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSStyleRule",
        style_rule_proto,
        js_illegal_constructor,
    );

    // CSSGroupingRule -> CSSConditionRule -> CSSMediaRule / CSSSupportsRule / CSSContainerRule.
    let grouping_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        grouping_proto,
        "cssRules",
        Some(js_grouping_rules_get),
        None,
    );
    install_method(
        vm,
        host,
        grouping_proto,
        "insertRule",
        js_grouping_insert_rule,
    );
    install_method(
        vm,
        host,
        grouping_proto,
        "deleteRule",
        js_grouping_delete_rule,
    );
    let grouping_tag = intern_js_str(vm, "CSSGroupingRule");
    install_symbol_data(vm, host, grouping_proto, "toStringTag", grouping_tag, false);
    install_ctor(
        vm,
        host,
        "CSSGroupingRule",
        grouping_proto,
        js_illegal_constructor,
    );
    let condition_proto = alloc_ordinary(vm, Some(grouping_proto));
    install_accessor(
        vm,
        host,
        condition_proto,
        "conditionText",
        Some(js_condition_text_get),
        Some(js_condition_text_set),
    );
    let condition_tag = intern_js_str(vm, "CSSConditionRule");
    install_symbol_data(
        vm,
        host,
        condition_proto,
        "toStringTag",
        condition_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSConditionRule",
        condition_proto,
        js_illegal_constructor,
    );
    let media_proto = alloc_ordinary(vm, Some(condition_proto));
    install_accessor(
        vm,
        host,
        media_proto,
        "media",
        Some(js_media_rule_media_get),
        Some(js_media_rule_media_set),
    );
    let media_tag = intern_js_str(vm, "CSSMediaRule");
    install_symbol_data(vm, host, media_proto, "toStringTag", media_tag, false);
    install_ctor(
        vm,
        host,
        "CSSMediaRule",
        media_proto,
        js_illegal_constructor,
    );
    let supports_proto = alloc_ordinary(vm, Some(condition_proto));
    let supports_tag = intern_js_str(vm, "CSSSupportsRule");
    install_symbol_data(vm, host, supports_proto, "toStringTag", supports_tag, false);
    install_ctor(
        vm,
        host,
        "CSSSupportsRule",
        supports_proto,
        js_illegal_constructor,
    );
    let container_proto = alloc_ordinary(vm, Some(condition_proto));
    install_accessor(
        vm,
        host,
        container_proto,
        "containerName",
        Some(js_container_name_get),
        None,
    );
    install_accessor(
        vm,
        host,
        container_proto,
        "containerQuery",
        Some(js_container_query_get),
        None,
    );
    let container_tag = intern_js_str(vm, "CSSContainerRule");
    install_symbol_data(
        vm,
        host,
        container_proto,
        "toStringTag",
        container_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSContainerRule",
        container_proto,
        js_illegal_constructor,
    );

    // CSSKeyframesRule / CSSKeyframeRule.
    let keyframes_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        keyframes_proto,
        "name",
        Some(js_keyframes_name_get),
        Some(js_keyframes_name_set),
    );
    install_accessor(
        vm,
        host,
        keyframes_proto,
        "cssRules",
        Some(js_grouping_rules_get),
        None,
    );
    install_method(
        vm,
        host,
        keyframes_proto,
        "appendRule",
        js_keyframes_append_rule,
    );
    install_method(
        vm,
        host,
        keyframes_proto,
        "findRule",
        js_keyframes_find_rule,
    );
    install_method(
        vm,
        host,
        keyframes_proto,
        "deleteRule",
        js_keyframes_delete_rule,
    );
    let keyframes_tag = intern_js_str(vm, "CSSKeyframesRule");
    install_symbol_data(
        vm,
        host,
        keyframes_proto,
        "toStringTag",
        keyframes_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSKeyframesRule",
        keyframes_proto,
        js_illegal_constructor,
    );
    let keyframe_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        keyframe_proto,
        "style",
        Some(js_style_rule_style_get),
        Some(js_style_rule_style_set),
    );
    let keyframe_tag = intern_js_str(vm, "CSSKeyframeRule");
    install_symbol_data(vm, host, keyframe_proto, "toStringTag", keyframe_tag, false);
    install_ctor(
        vm,
        host,
        "CSSKeyframeRule",
        keyframe_proto,
        js_illegal_constructor,
    );

    // CSSNamespaceRule.
    let namespace_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        namespace_proto,
        "prefix",
        Some(js_namespace_prefix_get),
        None,
    );
    install_accessor(
        vm,
        host,
        namespace_proto,
        "namespaceURI",
        Some(js_namespace_uri_get),
        None,
    );
    let namespace_tag = intern_js_str(vm, "CSSNamespaceRule");
    install_symbol_data(
        vm,
        host,
        namespace_proto,
        "toStringTag",
        namespace_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSNamespaceRule",
        namespace_proto,
        js_illegal_constructor,
    );

    // CSSFontFeatureValuesRule and its per-feature maps.
    let ffv_proto = alloc_ordinary(vm, Some(css_rule_proto));
    install_accessor(
        vm,
        host,
        ffv_proto,
        "fontFamily",
        Some(js_ffv_family_get),
        Some(js_ffv_family_set),
    );
    let ffv_getters: [(&str, NativeFnPtr); 6] = [
        ("annotation", js_ffv_annotation_get),
        ("ornaments", js_ffv_ornaments_get),
        ("stylistic", js_ffv_stylistic_get),
        ("styleset", js_ffv_styleset_get),
        ("characterVariant", js_ffv_character_variant_get),
        ("swash", js_ffv_swash_get),
    ];
    for (prop_name, getter) in ffv_getters {
        install_accessor(vm, host, ffv_proto, prop_name, Some(getter), None);
    }
    let ffv_tag = intern_js_str(vm, "CSSFontFeatureValuesRule");
    install_symbol_data(vm, host, ffv_proto, "toStringTag", ffv_tag, false);
    install_ctor(
        vm,
        host,
        "CSSFontFeatureValuesRule",
        ffv_proto,
        js_illegal_constructor,
    );
    let ffv_map_proto = alloc_ordinary(vm, object_proto);
    install_method(vm, host, ffv_map_proto, "get", js_ffv_map_get);
    install_method(vm, host, ffv_map_proto, "set", js_ffv_map_set);
    install_method(vm, host, ffv_map_proto, "has", js_ffv_map_has);
    install_method(vm, host, ffv_map_proto, "delete", js_ffv_map_delete);
    install_method(vm, host, ffv_map_proto, "clear", js_ffv_map_clear);
    install_accessor(
        vm,
        host,
        ffv_map_proto,
        "size",
        Some(js_ffv_map_size_get),
        None,
    );
    let ffv_map_tag = intern_js_str(vm, "CSSFontFeatureValuesMap");
    install_symbol_data(vm, host, ffv_map_proto, "toStringTag", ffv_map_tag, false);
    install_ctor(
        vm,
        host,
        "CSSFontFeatureValuesMap",
        ffv_map_proto,
        js_illegal_constructor,
    );

    // Remaining CSSRule subclasses.
    for ctor_name in ["CSSFontFaceRule", "CSSCounterStyleRule", "CSSImportRule"] {
        let proto = alloc_ordinary(vm, Some(css_rule_proto));
        if ctor_name == "CSSImportRule" {
            install_accessor(
                vm,
                host,
                proto,
                "styleSheet",
                Some(js_import_rule_style_sheet_get),
                None,
            );
        }
        let ctor_tag = intern_js_str(vm, ctor_name);
        install_symbol_data(vm, host, proto, "toStringTag", ctor_tag, false);
        install_ctor(vm, host, ctor_name, proto, js_illegal_constructor);
    }

    // CSSRuleList.
    let rule_list_proto = alloc_ordinary(vm, object_proto);
    install_method(vm, host, rule_list_proto, "item", js_rule_list_item);
    let rule_list_tag = intern_js_str(vm, "CSSRuleList");
    install_symbol_data(
        vm,
        host,
        rule_list_proto,
        "toStringTag",
        rule_list_tag,
        false,
    );
    install_ctor(
        vm,
        host,
        "CSSRuleList",
        rule_list_proto,
        js_illegal_constructor,
    );
}

fn js_style_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    let length = if computed {
        COMPUTED_CORE_PROPS.len() as u32
    } else {
        with_state_mut(|s| {
            s.page
                .doc
                .read_inline_style(node, |block| block.len() as u32)
                .unwrap_or(0)
        })
    };
    let mut items = Vec::with_capacity(length as usize);
    for index in 0..length {
        let name = if computed {
            COMPUTED_CORE_PROPS
                .get(index as usize)
                .map(|prop| (*prop).to_owned())
        } else {
            with_state_mut(|s| {
                s.page
                    .doc
                    .read_inline_style(node, |block| {
                        block
                            .declarations()
                            .get(index as usize)
                            .map(|declaration| decl_id_name(declaration.id()))
                    })
                    .flatten()
            })
        };
        if let Some(name) = name {
            items.push(intern_js_str(vm, &name));
        }
    }
    array_iterator(vm, host, &items, "values")
}

fn js_rule_type_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_type = get_hidden_value(vm, host, obj, "__ks_type")
        .as_i32()
        .unwrap_or(0);
    Ok(Value::from_i32(rule_type))
}

fn js_rule_css_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_type = get_hidden_value(vm, host, obj, "__ks_type")
        .as_i32()
        .unwrap_or(0);
    let text = hidden_text(vm, host, obj, "__ks_text");
    let out = match rule_type {
        10 => match parse_namespace_rule(&text) {
            Some((prefix, uri)) => {
                let mut out = String::from("@namespace ");
                if let Some(prefix) = prefix {
                    out.push_str(&prefix);
                    out.push(' ');
                }
                out.push_str("url(\"");
                out.push_str(&uri);
                out.push_str("\");");
                out
            }
            None => text,
        },
        7 => {
            let name = hidden_text(vm, host, obj, "__ks_name");
            let inner = split_top_level_rules(rule_body(&text));
            let serialized_name = serialize_keyframes_name(&name);
            if inner.is_empty() {
                format!("@keyframes {serialized_name} {{}}")
            } else {
                format!("@keyframes {serialized_name} {{ {} }}", inner.join(" "))
            }
        }
        _ => text,
    };
    Ok(intern_js_str(vm, &out))
}

fn js_rule_parent_rule_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let value = get_hidden_value(vm, host, obj, "__ks_parent_rule");
    if value.is_nullish() {
        Ok(Value::NULL)
    } else {
        Ok(value)
    }
}

fn js_rule_parent_style_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let value = get_hidden_value(vm, host, obj, "__ks_parent_sheet");
    if value.is_nullish() {
        Ok(Value::NULL)
    } else {
        Ok(value)
    }
}

fn parse_and_normalize_selector(selector: &str, h: Option<HostHandle>) -> Option<String> {
    let (default_ns, prefixes) = match h {
        Some(handle) => with_state(|s| sheet_namespaces(&s, handle)),
        None => (None, Vec::new()),
    };
    with_state(|s| {
        let parsed = if prefixes.is_empty() && default_ns.is_none() {
            s.page.doc.try_parse_selector_list(selector)
        } else {
            s.page.doc.try_parse_selector_list_with_namespaces(
                selector,
                default_ns.as_deref(),
                &prefixes,
            )
        };
        parsed.ok().and_then(|list| {
            let mut out = String::new();
            if list.to_css(&mut out).is_ok() && !out.trim().is_empty() {
                Some(out.trim().to_owned())
            } else {
                None
            }
        })
    })
}

fn update_sheet_rule_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    rule_obj: ObjectId,
    new_text: &str,
) -> Result<(), JsError> {
    let text_val = intern_js_str(vm, new_text);
    install_hidden(vm, host, rule_obj, "__ks_text", text_val);
    let raw_h = get_hidden_value(vm, host, rule_obj, "__ks_sheet_h")
        .as_i32()
        .unwrap_or(-1);
    let sheet_index = get_hidden_value(vm, host, rule_obj, "__ks_sheet_index")
        .as_i32()
        .unwrap_or(-1);
    if raw_h >= 0 && sheet_index >= 0 {
        let handle = HostHandle::new(raw_h as u32);
        let (rules, owner) = with_state(|s| {
            let mut rules = normalized_sheet_rules(s, handle);
            let idx = sheet_index as usize;
            if idx < rules.len() {
                rules[idx] = new_text.to_owned();
            }
            (rules, sheet_owner(s, handle))
        });
        with_state_mut(|s| {
            write_sheet_rules(s, handle, rules.clone());
            refresh_style_element_text(s, owner, &rules);
        });
        let parent_sheet = get_hidden_value(vm, host, rule_obj, "__ks_parent_sheet");
        let _ = sync_sheet_rule_list(vm, host, handle, parent_sheet);
    }
    Ok(())
}

fn js_style_rule_selector_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let selector = rule_prelude(&text).to_owned();
    Ok(intern_js_str(vm, &selector))
}

fn js_style_rule_selector_text_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let selector = arg_str(vm, args, 0);
    let raw_h = get_hidden_value(vm, host, obj, "__ks_sheet_h")
        .as_i32()
        .unwrap_or(-1);
    let handle = if raw_h >= 0 {
        Some(HostHandle::new(raw_h as u32))
    } else {
        None
    };
    let Some(new_selector) = parse_and_normalize_selector(&selector, handle) else {
        return Ok(Value::UNDEFINED);
    };
    let old_text = hidden_text(vm, host, obj, "__ks_text");
    let new_text = match old_text.find('{') {
        Some(open) => format!("{} {}", new_selector, old_text[open..].trim_start()),
        None => new_selector,
    };
    update_sheet_rule_text(vm, host, obj, &new_text)?;
    Ok(Value::UNDEFINED)
}

fn js_style_rule_style_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    style_decl_for_rule(vm, host, obj)
}

fn js_style_rule_style_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let style = style_decl_for_rule(vm, host, obj)?;
    let (node, computed) = style_target(vm, style)?;
    if computed {
        return Ok(Value::UNDEFINED);
    }
    let text = arg_str(vm, args, 0);
    let old = with_state(|s| style_attr_text(&s.page, node));
    let changed = with_state_mut(|s| inline_set_css_text(&mut s.page, node, &text));
    if changed {
        crate::observers::notify_attribute(node, "style", old);
    }
    sync_rule_from_style_node(vm, host, node);
    Ok(Value::UNDEFINED)
}

fn js_condition_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_type = get_hidden_value(vm, host, obj, "__ks_type")
        .as_i32()
        .unwrap_or(0);
    let text = hidden_text(vm, host, obj, "__ks_text");
    let out = if rule_type == 28 {
        let (name, query) = container_fields(&text);
        if name.is_empty() {
            query
        } else {
            format!("{name} {query}")
        }
    } else {
        at_rule_prelude(&text)
    };
    Ok(intern_js_str(vm, &out))
}

fn js_condition_text_set(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn js_container_name_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let (name, _) = container_fields(&text);
    Ok(intern_js_str(vm, &name))
}

fn js_container_query_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let (_, query) = container_fields(&text);
    Ok(intern_js_str(vm, &query))
}

fn js_grouping_rules_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_type = get_hidden_value(vm, host, obj, "__ks_type")
        .as_i32()
        .unwrap_or(0);
    let _ = sync_rule_children(vm, host, obj, this, rule_type == 7)?;
    Ok(get_hidden_value(vm, host, obj, "__ks_rules_list"))
}

fn js_grouping_insert_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_text = normalize_css_text(&arg_str(vm, args, 0));
    let text = hidden_text(vm, host, obj, "__ks_text");
    let mut inner = split_top_level_rules(rule_body(&text));
    let len = inner.len() as i32;
    let requested = arg_i32(vm, args, 1, 0);
    let index = if args.len() > 1 && !args[1].is_undefined() {
        requested
    } else {
        0
    };
    if index < 0 || index > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index is greater than the number of rules.",
        ));
    }
    if let Some(keyword) = at_keyword(&rule_text)
        && (keyword == "import" || keyword == "namespace")
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Rule cannot be inserted here.",
        ));
    }
    if !is_valid_css_rule(&rule_text) {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Failed to parse rule.",
        ));
    }
    inner.insert(index as usize, rule_text);
    let prelude = rule_prelude(&text).to_owned();
    let new_text = format!("{prelude} {{ {} }}", inner.join(" "));
    let text_val = intern_js_str(vm, &new_text);
    install_hidden(vm, host, obj, "__ks_text", text_val);
    let _ = sync_rule_children(vm, host, obj, this, false)?;
    Ok(Value::from_i32(index))
}

fn js_grouping_delete_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let mut inner = split_top_level_rules(rule_body(&text));
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 || index >= inner.len() as i32 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index is greater than or equal to the number of rules.",
        ));
    }
    inner.remove(index as usize);
    let prelude = rule_prelude(&text).to_owned();
    let new_text = format!("{prelude} {{ {} }}", inner.join(" "));
    let text_val = intern_js_str(vm, &new_text);
    install_hidden(vm, host, obj, "__ks_text", text_val);
    let _ = sync_rule_children(vm, host, obj, this, false)?;
    Ok(Value::UNDEFINED)
}

fn js_keyframes_name_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let mut name = hidden_text(vm, host, obj, "__ks_name");
    if name.is_empty() {
        let text = hidden_text(vm, host, obj, "__ks_text");
        name = keyframes_name(&text);
    }
    Ok(intern_js_str(vm, &name))
}

fn js_keyframes_name_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let name = arg_str(vm, args, 0).trim().to_owned();
    let name_val = intern_js_str(vm, &name);
    install_hidden(vm, host, obj, "__ks_name", name_val);
    Ok(Value::UNDEFINED)
}

fn js_keyframes_append_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule_text = normalize_css_text(&arg_str(vm, args, 0));
    if rule_text.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let text = hidden_text(vm, host, obj, "__ks_text");
    let mut inner = split_top_level_rules(rule_body(&text));
    inner.push(rule_text);
    let name = hidden_text(vm, host, obj, "__ks_name");
    let new_text = format!(
        "@keyframes {} {{ {} }}",
        serialize_keyframes_name(&name),
        inner.join(" ")
    );
    let text_val = intern_js_str(vm, &new_text);
    install_hidden(vm, host, obj, "__ks_text", text_val);
    let _ = sync_rule_children(vm, host, obj, this, true)?;
    Ok(Value::UNDEFINED)
}

fn js_keyframes_find_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let query = arg_str(vm, args, 0).trim().to_owned();
    let text = hidden_text(vm, host, obj, "__ks_text");
    let inner = split_top_level_rules(rule_body(&text));
    let values = sync_rule_children(vm, host, obj, this, true)?;
    for (index, rule_text) in inner.iter().enumerate().rev() {
        if rule_prelude(rule_text).trim() == query.as_str()
            && let Some(value) = values.get(index)
        {
            return Ok(*value);
        }
    }
    Ok(Value::NULL)
}

fn js_keyframes_delete_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let query = arg_str(vm, args, 0).trim().to_owned();
    let text = hidden_text(vm, host, obj, "__ks_text");
    let mut inner = split_top_level_rules(rule_body(&text));
    let before = inner.len();
    inner.retain(|rule_text| rule_prelude(rule_text).trim() != query.as_str());
    if inner.len() != before {
        let name = hidden_text(vm, host, obj, "__ks_name");
        let new_text = format!(
            "@keyframes {} {{ {} }}",
            serialize_keyframes_name(&name),
            inner.join(" ")
        );
        let text_val = intern_js_str(vm, &new_text);
        install_hidden(vm, host, obj, "__ks_text", text_val);
        let _ = sync_rule_children(vm, host, obj, this, true)?;
    }
    Ok(Value::UNDEFINED)
}

fn ffv_family(text: &str) -> String {
    let prelude = at_rule_prelude(text);
    let trimmed = prelude.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed);
    unquoted.to_owned()
}

fn parse_ffv_blocks(text: &str) -> Vec<(String, Vec<(String, Vec<u32>)>)> {
    let mut blocks: Vec<(String, Vec<(String, Vec<u32>)>)> = Vec::new();
    for inner in split_top_level_rules(rule_body(text)) {
        let Some(kind) = at_keyword(&inner) else {
            continue;
        };
        let mut entries = Vec::new();
        for decl in rule_body(&inner).split(';') {
            let decl = decl.trim();
            if decl.is_empty() {
                continue;
            }
            let Some((name, values)) = decl.split_once(':') else {
                continue;
            };
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            let nums: Vec<u32> = values
                .split_ascii_whitespace()
                .filter_map(|value| value.parse::<u32>().ok())
                .collect();
            if nums.is_empty() {
                continue;
            }
            entries.push((name.to_owned(), nums));
        }
        if let Some(slot) = blocks.iter_mut().find(|(key, _)| *key == kind) {
            slot.1 = entries;
        } else {
            blocks.push((kind, entries));
        }
    }
    blocks
}

fn serialize_ffv_family(name: &str) -> String {
    let needs_quote = name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if needs_quote {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name.to_owned()
    }
}

fn serialize_ffv_rule(family: &str, blocks: &[(String, Vec<(String, Vec<u32>)>)]) -> String {
    let mut out = String::from("@font-feature-values ");
    out.push_str(&serialize_ffv_family(family));
    out.push_str(" {");
    for (kind, entries) in blocks {
        if entries.is_empty() {
            continue;
        }
        out.push_str(" @");
        out.push_str(kind);
        out.push_str(" {");
        for (name, nums) in entries {
            out.push(' ');
            out.push_str(name);
            out.push(':');
            for n in nums {
                out.push(' ');
                out.push_str(&n.to_string());
            }
            out.push(';');
        }
        out.push_str(" }");
    }
    out.push_str(" }");
    out
}

fn ffv_number(value: Value) -> Option<u32> {
    if let Some(n) = value.as_i32() {
        return u32::try_from(n).ok();
    }
    value
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as u32)
}

fn ffv_value_numbers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> Vec<u32> {
    if let Some(n) = ffv_number(value) {
        return vec![n];
    }
    if value.is_object()
        && let Ok(len_val) = get_prop_named(vm, host, value, "length")
    {
        let len = len_val
            .as_i32()
            .or_else(|| len_val.as_f64().map(|f| f as i32))
            .unwrap_or(0)
            .max(0);
        let mut out = Vec::with_capacity(len as usize);
        for index in 0..len {
            if let Ok(item) = get_prop_named(vm, host, value, &index.to_string())
                && let Some(n) = ffv_number(item)
            {
                out.push(n);
            }
        }
        return out;
    }
    Vec::new()
}

fn ffv_map_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<(ObjectId, String), JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let rule = get_hidden_value(vm, host, obj, "__ks_ffv_rule");
    let rule_obj = rule
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let kind = hidden_text(vm, host, obj, "__ks_ffv_kind");
    Ok((rule_obj, kind))
}

fn ffv_rule_map(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: &str,
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let proto =
        global_ctor_proto(vm, host, "CSSFontFeatureValuesMap").or(vm.intrinsics.object_proto);
    let map = alloc_ordinary(vm, proto);
    install_hidden(vm, host, map, "__ks_ffv_rule", Value::from_object(obj));
    let kind_val = intern_js_str(vm, kind);
    install_hidden(vm, host, map, "__ks_ffv_kind", kind_val);
    Ok(Value::from_object(map))
}

fn ffv_mutate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    mutate: impl FnOnce(&mut Vec<(String, Vec<u32>)>),
) -> Result<(), JsError> {
    let (rule_obj, kind) = ffv_map_target(vm, host, this)?;
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let family = ffv_family(&text);
    let mut blocks = parse_ffv_blocks(&text);
    if !blocks.iter().any(|(key, _)| *key == kind) {
        blocks.push((kind.clone(), Vec::new()));
    }
    let entries = &mut blocks
        .iter_mut()
        .find(|(key, _)| *key == kind)
        .expect("block present")
        .1;
    mutate(entries);
    let new_text = serialize_ffv_rule(&family, &blocks);
    update_sheet_rule_text(vm, host, rule_obj, &new_text)
}

fn js_ffv_family_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let family = ffv_family(&text);
    Ok(intern_js_str(vm, &family))
}

fn js_ffv_family_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let family = arg_str(vm, args, 0);
    let text = hidden_text(vm, host, obj, "__ks_text");
    let blocks = parse_ffv_blocks(&text);
    let new_text = serialize_ffv_rule(&family, &blocks);
    update_sheet_rule_text(vm, host, obj, &new_text)?;
    Ok(Value::UNDEFINED)
}

fn js_ffv_annotation_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "annotation")
}

fn js_ffv_ornaments_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "ornaments")
}

fn js_ffv_stylistic_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "stylistic")
}

fn js_ffv_styleset_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "styleset")
}

fn js_ffv_character_variant_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "character-variant")
}

fn js_ffv_swash_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_rule_map(vm, host, this, "swash")
}

fn js_ffv_map_size_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (rule_obj, kind) = ffv_map_target(vm, host, this)?;
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let blocks = parse_ffv_blocks(&text);
    let size = blocks
        .iter()
        .find(|(key, _)| *key == kind)
        .map(|(_, entries)| entries.len())
        .unwrap_or(0);
    Ok(Value::from_i32(size as i32))
}

fn js_ffv_map_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (rule_obj, kind) = ffv_map_target(vm, host, this)?;
    let name = arg_str(vm, args, 0);
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let blocks = parse_ffv_blocks(&text);
    let numbers = blocks
        .iter()
        .find(|(key, _)| *key == kind)
        .and_then(|(_, entries)| entries.iter().find(|(entry, _)| *entry == name))
        .map(|(_, nums)| nums.clone());
    let Some(numbers) = numbers else {
        return Ok(Value::UNDEFINED);
    };
    let items: Vec<Value> = numbers
        .iter()
        .map(|n| Value::from_number(f64::from(*n)))
        .collect();
    Ok(make_js_array(vm, host, &items, None))
}

fn js_ffv_map_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (rule_obj, kind) = ffv_map_target(vm, host, this)?;
    let name = arg_str(vm, args, 0);
    let text = hidden_text(vm, host, rule_obj, "__ks_text");
    let blocks = parse_ffv_blocks(&text);
    let has = blocks
        .iter()
        .find(|(key, _)| *key == kind)
        .is_some_and(|(_, entries)| entries.iter().any(|(entry, _)| *entry == name));
    Ok(if has { Value::TRUE } else { Value::FALSE })
}

fn js_ffv_map_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_str(vm, args, 0);
    let value = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let numbers = ffv_value_numbers(vm, host, value);
    if name.is_empty() || numbers.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    ffv_mutate(vm, host, this, |entries| {
        if let Some(slot) = entries.iter_mut().find(|(entry, _)| *entry == name) {
            slot.1 = numbers;
        } else {
            entries.push((name, numbers));
        }
    })?;
    Ok(Value::UNDEFINED)
}

fn js_ffv_map_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let name = arg_str(vm, args, 0);
    ffv_mutate(vm, host, this, |entries| {
        entries.retain(|(entry, _)| *entry != name);
    })?;
    Ok(Value::UNDEFINED)
}

fn js_ffv_map_clear(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    ffv_mutate(vm, host, this, |entries| entries.clear())?;
    Ok(Value::UNDEFINED)
}

fn js_namespace_prefix_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let prefix = parse_namespace_rule(&text)
        .and_then(|(prefix, _)| prefix)
        .unwrap_or_default();
    Ok(intern_js_str(vm, &prefix))
}

fn js_namespace_uri_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let text = hidden_text(vm, host, obj, "__ks_text");
    let uri = parse_namespace_rule(&text)
        .map(|(_, uri)| uri)
        .unwrap_or_default();
    Ok(intern_js_str(vm, &uri))
}

fn js_rule_list_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 {
        return Ok(Value::NULL);
    }
    let key = index.to_string();
    match get_prop_named(vm, host, Value::from_object(obj), &key) {
        Ok(value) if !value.is_undefined() => Ok(value),
        _ => Ok(Value::NULL),
    }
}

fn set_sheet_css(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
    this: Value,
    css: &str,
) -> Result<(), JsError> {
    let rules: Vec<String> = split_top_level_rules(css)
        .into_iter()
        .filter(|rule| at_keyword(rule).as_deref() != Some("import"))
        .collect();
    let owner = with_state(|s| sheet_owner(&s, h));
    with_state_mut(|s| {
        write_sheet_rules(s, h, rules.clone());
        refresh_style_element_text(s, owner, &rules);
    });
    let _ = sync_sheet_rule_list(vm, host, h, this)?;
    Ok(())
}

fn js_style_sheet_replace_sync(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    if !sheet_is_constructed(vm, host, h) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotAllowedError",
            "replaceSync is not allowed on non-constructed style sheets.",
        ));
    }
    let css = arg_str(vm, args, 0);
    set_sheet_css(vm, host, h, this, &css)?;
    Ok(Value::UNDEFINED)
}

fn js_style_sheet_replace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    if !sheet_is_constructed(vm, host, h) {
        let reason = make_dom_exception(
            vm,
            host,
            "NotAllowedError",
            "replace is not allowed on non-constructed style sheets.",
        );
        return rejected_promise(vm, host, reason);
    }
    let css = arg_str(vm, args, 0);
    set_sheet_css(vm, host, h, this, &css)?;
    resolved_promise(vm, host, this)
}

// ---------------------------------------------------------------------------
// Public helper constructors used by dom_bindings / web_apis
// ---------------------------------------------------------------------------

pub fn get_or_create_style_decl(vm: &mut Vm, node: NodeId) -> Value {
    let cached = with_state(|s| s.host_objs.style_cache.get(&node.raw()).copied());
    if let Some(obj) = cached
        && vm.heap.is_live(obj)
        && vm.heap.kind_of(obj) == ObjectKind::Host
    {
        let h = vm.heap.header(obj).host_handle();
        let valid = with_state(|s| {
            matches!(
                s.host_objs.get(h),
                Some(HostObjData::CssStyleDecl { node: n, computed: false }) if *n == node
            )
        });
        if valid {
            return Value::from_object(obj);
        }
    }
    if cached.is_some() {
        with_state_mut(|s| {
            s.host_objs.style_cache.remove(&node.raw());
        });
    }
    let proto = with_state(|s| s.protos.css_style_declaration);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::CssStyleDecl {
            node,
            computed: false,
        })
    });
    let obj = alloc_host_obj(vm, h, proto);
    with_state_mut(|s| {
        s.host_objs.style_cache.insert(node.raw(), obj);
    });
    Value::from_object(obj)
}

pub fn create_computed_style_decl(vm: &mut Vm, node: NodeId) -> Value {
    let proto = with_state(|s| s.protos.css_style_declaration);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::CssStyleDecl {
            node,
            computed: true,
        })
    });
    Value::from_object(alloc_host_obj(vm, h, proto))
}

pub fn get_or_create_class_list(vm: &mut Vm, node: NodeId) -> Value {
    let cached = with_state(|s| s.host_objs.class_list_cache.get(&node.raw()).copied());
    if let Some(obj) = cached
        && vm.heap.is_live(obj)
        && vm.heap.kind_of(obj) == ObjectKind::Host
    {
        let h = vm.heap.header(obj).host_handle();
        let valid = with_state(|s| {
            matches!(
                s.host_objs.get(h),
                Some(HostObjData::TokenList { node: n, attr: "class" }) if *n == node
            )
        });
        if valid {
            return Value::from_object(obj);
        }
    }
    if cached.is_some() {
        with_state_mut(|s| {
            s.host_objs.class_list_cache.remove(&node.raw());
        });
    }
    let proto = with_state(|s| s.protos.dom_token_list);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::TokenList {
            node,
            attr: "class",
        })
    });
    let obj = alloc_host_obj(vm, h, proto);
    with_state_mut(|s| {
        s.host_objs.class_list_cache.insert(node.raw(), obj);
    });
    Value::from_object(obj)
}

pub fn create_rel_list(vm: &mut Vm, node: NodeId) -> Value {
    let allowed = with_state(|s| {
        let name = s
            .page
            .local_name(node)
            .map(|local| local.to_string())
            .unwrap_or_default();
        let ns = s.page.namespace(node);
        match name.as_str() {
            "a" => ns
                .is_some_and(|ns| ns.is_html() || ns.is_svg() || matches!(ns, NamespaceId::MathMl)),
            "area" | "link" => ns.is_some_and(|ns| ns.is_html()),
            _ => false,
        }
    });
    if !allowed {
        return Value::UNDEFINED;
    }
    let proto = with_state(|s| s.protos.dom_token_list);
    let h = with_state_mut(|s| {
        s.host_objs
            .alloc(HostObjData::TokenList { node, attr: "rel" })
    });
    Value::from_object(alloc_host_obj(vm, h, proto))
}

pub fn get_or_create_dataset(vm: &mut Vm, node: NodeId) -> Value {
    let cached = with_state(|s| s.host_objs.dataset_cache.get(&node.raw()).copied());
    if let Some(obj) = cached
        && vm.heap.is_live(obj)
        && vm.heap.kind_of(obj) == ObjectKind::Host
    {
        let h = vm.heap.header(obj).host_handle();
        let valid = with_state(|s| {
            matches!(
                s.host_objs.get(h),
                Some(HostObjData::Dataset { node: n }) if *n == node
            )
        });
        if valid {
            return Value::from_object(obj);
        }
    }
    if cached.is_some() {
        with_state_mut(|s| {
            s.host_objs.dataset_cache.remove(&node.raw());
        });
    }
    let h = with_state_mut(|s| s.host_objs.alloc(HostObjData::Dataset { node }));
    let obj = alloc_host_obj(vm, h, None);
    with_state_mut(|s| {
        s.host_objs.dataset_cache.insert(node.raw(), obj);
    });
    Value::from_object(obj)
}

pub fn create_style_sheet(vm: &mut Vm, owner: Option<NodeId>, href: Option<String>) -> Value {
    let proto = with_state(|s| s.protos.css_style_sheet);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::StyleSheet {
            owner,
            href,
            disabled: false,
            rules: Vec::new(),
        })
    });
    Value::from_object(alloc_host_obj(vm, h, proto))
}

// ---------------------------------------------------------------------------
// Dynamic host-object property traps
// ---------------------------------------------------------------------------

pub fn host_get_prop(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    recv: Value,
    key: Atom,
) -> Result<Value, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(Value::UNDEFINED);
    };
    let proto = recv.as_object().and_then(|id| vm.heap.proto_of(id));
    let mut host = temp_host(state);
    if let Some(value) = get_proto_property(vm, &mut host, proto, recv, key)? {
        return Ok(value);
    }
    let key_text = vm.atoms.resolve(key).unwrap_or("").to_owned();
    match data {
        HostObjData::CssStyleDecl { node, computed } => {
            if computed {
                sync_adopted_style_sheets(vm, &mut host);
            }
            if let Ok(index) = key_text.parse::<u32>() {
                return Ok(match style_prop_at(state, node, computed, index) {
                    Some(name) => intern_js_str(vm, &name),
                    None => Value::UNDEFINED,
                });
            }
            let Some(prop) = js_prop_to_css(&key_text) else {
                return Ok(Value::UNDEFINED);
            };
            let value = {
                let mut s = state.borrow_mut();
                if computed {
                    computed_get_value(&mut s.page, node, &prop)
                } else {
                    inline_get_value(&mut s.page, node, &prop)
                }
            };
            Ok(intern_js_str(vm, &value))
        }
        HostObjData::TokenList { node, attr } => {
            if let Ok(index) = key_text.parse::<u32>() {
                let tokens = token_list_tokens(state, node, attr);
                return Ok(match tokens.get(index as usize) {
                    Some(token) => intern_js_str(vm, token),
                    None => Value::UNDEFINED,
                });
            }
            Ok(Value::UNDEFINED)
        }
        HostObjData::Dataset { node } => {
            let attr_name = format!("data-{}", camel_to_kebab(&key_text));
            let value = {
                let s = state.borrow();
                s.page
                    .get_attribute(node, &LocalName::from(attr_name.as_str()))
                    .map(|(_, value)| value.to_owned())
            };
            Ok(match value {
                Some(value) => intern_js_str(vm, &value),
                None => Value::UNDEFINED,
            })
        }
        HostObjData::Storage { is_session } => {
            let value = {
                let s = state.borrow();
                let map = if is_session {
                    &s.session_storage
                } else {
                    &s.local_storage
                };
                map.get(&key_text).cloned()
            };
            Ok(match value {
                Some(value) => intern_js_str(vm, &value),
                None => Value::UNDEFINED,
            })
        }
        HostObjData::StyleSheet { .. } => Ok(Value::UNDEFINED),
        _ => Ok(Value::UNDEFINED),
    }
}

pub fn host_set_prop(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    recv: Value,
    key: Atom,
    val: Value,
) -> Result<bool, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(true);
    };
    let proto = recv.as_object().and_then(|id| vm.heap.proto_of(id));
    let mut host = temp_host(state);
    if set_proto_property(vm, &mut host, proto, recv, key, val)? {
        return Ok(true);
    }
    let key_text = vm.atoms.resolve(key).unwrap_or("").to_owned();
    match data {
        HostObjData::CssStyleDecl { node, computed } => {
            if computed {
                return Ok(true);
            }
            let Some(prop) = js_prop_to_css(&key_text) else {
                return Ok(true);
            };
            let value_text = with_js_str(vm, val, |s| s.to_owned());
            let old = {
                let s = state.borrow();
                style_attr_text(&s.page, node)
            };
            let changed = {
                let mut s = state.borrow_mut();
                inline_set_property(&mut s.page, node, &prop, &value_text, "")
            };
            if changed {
                crate::observers::notify_attribute(node, "style", old);
            }
            sync_rule_from_style_node(vm, &mut host, node);
            Ok(true)
        }
        HostObjData::TokenList { node, attr } => {
            if let Ok(index) = key_text.parse::<u32>() {
                let mut tokens = token_list_tokens(state, node, attr);
                if let Some(slot) = tokens.get_mut(index as usize) {
                    let value_text = with_js_str(vm, val, |s| s.to_owned());
                    if validate_token(vm, &mut host, &value_text).is_ok() && *slot != value_text {
                        *slot = value_text;
                        token_list_set(state, node, attr, &tokens);
                    }
                }
            }
            Ok(true)
        }
        HostObjData::Dataset { node } => {
            let attr_name = format!("data-{}", camel_to_kebab(&key_text));
            let value_text = with_js_str(vm, val, |s| s.to_owned());
            let old = {
                let s = state.borrow();
                s.page
                    .get_attribute(node, &LocalName::from(attr_name.as_str()))
                    .map(|(_, value)| value.to_owned())
            };
            {
                let mut s = state.borrow_mut();
                let _ =
                    s.page
                        .set_attribute(node, LocalName::from(attr_name.as_str()), &value_text);
            }
            crate::observers::notify_attribute(node, &attr_name, old);
            Ok(true)
        }
        HostObjData::Storage { is_session } => {
            let value_text = with_js_str(vm, val, |s| s.to_owned());
            let mut s = state.borrow_mut();
            let map = if is_session {
                &mut s.session_storage
            } else {
                &mut s.local_storage
            };
            map.insert(key_text, value_text);
            Ok(true)
        }
        _ => Ok(true),
    }
}

pub fn host_get_elem(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    idx: u32,
) -> Result<Value, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(Value::UNDEFINED);
    };
    match data {
        HostObjData::CssStyleDecl { node, computed } => {
            Ok(match style_prop_at(state, node, computed, idx) {
                Some(name) => intern_js_str(vm, &name),
                None => Value::UNDEFINED,
            })
        }
        HostObjData::TokenList { node, attr } => {
            let tokens = token_list_tokens(state, node, attr);
            Ok(match tokens.get(idx as usize) {
                Some(token) => intern_js_str(vm, token),
                None => Value::UNDEFINED,
            })
        }
        _ => Ok(Value::UNDEFINED),
    }
}

pub fn host_own_keys(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
) -> Result<Vec<Value>, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(Vec::new());
    };
    let keys: Vec<String> = match data {
        HostObjData::CssStyleDecl { node, computed } => {
            if computed {
                COMPUTED_CORE_PROPS
                    .iter()
                    .map(|prop| (*prop).to_owned())
                    .collect()
            } else {
                let mut s = state.borrow_mut();
                s.page
                    .doc
                    .read_inline_style(node, |block| {
                        block
                            .declarations()
                            .iter()
                            .map(|declaration| decl_id_name(declaration.id()))
                            .collect()
                    })
                    .unwrap_or_default()
            }
        }
        HostObjData::TokenList { node, attr } => {
            let tokens = token_list_tokens(state, node, attr);
            (0..tokens.len()).map(|index| index.to_string()).collect()
        }
        HostObjData::Dataset { node } => {
            let s = state.borrow();
            s.page
                .attribute_names(node)
                .into_iter()
                .filter_map(|name| name.strip_prefix("data-").map(|rest| kebab_to_camel(rest)))
                .collect()
        }
        HostObjData::Storage { is_session } => {
            let s = state.borrow();
            let map = if is_session {
                &s.session_storage
            } else {
                &s.local_storage
            };
            map.keys().cloned().collect()
        }
        _ => Vec::new(),
    };
    Ok(keys
        .into_iter()
        .map(|key| intern_js_str(vm, &key))
        .collect())
}

pub fn host_set_elem(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    idx: u32,
    val: Value,
) -> Result<bool, JsError> {
    let atom = vm.intern(&idx.to_string());
    host_set_prop(state, vm, h, Value::UNDEFINED, atom, val)?;
    Ok(true)
}

pub fn host_get_prop_dynamic(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    recv: Value,
    key: Value,
) -> Result<Value, JsError> {
    if let Some(symbol) = key.as_symbol() {
        return host_get_prop(state, vm, h, recv, Atom::from_symbol(symbol));
    }
    let key_text = with_js_str(vm, key, |s| s.to_owned());
    if let Ok(index) = key_text.parse::<u32>() {
        return host_get_elem(state, vm, h, index);
    }
    let atom = vm.intern(&key_text);
    host_get_prop(state, vm, h, recv, atom)
}

fn host_data_proto(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &Vm,
    data: &HostObjData,
) -> Option<ObjectId> {
    let s = state.borrow();
    let proto = match data {
        HostObjData::CssStyleDecl { .. } => s.protos.css_style_declaration,
        HostObjData::TokenList { .. } => s.protos.dom_token_list,
        HostObjData::StyleSheet { .. } => s.protos.css_style_sheet,
        HostObjData::Storage { .. } => s.protos.storage,
        HostObjData::UrlObj { .. } => s.protos.url,
        HostObjData::UrlSearchParams { .. } => s.protos.url_search_params,
        HostObjData::MutationObserver { .. } => s.protos.mutation_observer,
        HostObjData::ResizeObserver { .. } => s.protos.resize_observer,
        HostObjData::IntersectionObserver { .. } => s.protos.intersection_observer,
        HostObjData::Range { .. } => s.protos.range,
        HostObjData::TreeWalker { .. } => s.protos.tree_walker,
        HostObjData::MediaQueryList { .. } => s.protos.media_query_list,
        HostObjData::Headers { .. } => s.protos.headers,
        HostObjData::Response { .. } => s.protos.response,
        HostObjData::Xhr { .. } => s.protos.xhr,
        HostObjData::MessagePort { .. } => s.protos.message_port,
        HostObjData::Dataset { .. } => None,
    };
    proto.or(vm.intrinsics.object_proto)
}

fn proto_has_key(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    proto: Option<ObjectId>,
    key_text: &str,
) -> Result<bool, JsError> {
    let Some(proto) = proto else {
        return Ok(false);
    };
    let atom = vm.intern(key_text);
    let mut host = temp_host(state);
    wind::vm::has_property(vm, &mut host, Value::from_object(proto), atom)
}

fn proto_has_value_key(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    proto: Option<ObjectId>,
    key: Value,
) -> Result<bool, JsError> {
    let Some(proto) = proto else {
        return Ok(false);
    };
    let atom = match key.as_symbol() {
        Some(symbol) => Atom::from_symbol(symbol),
        None => {
            let key_text = with_js_str(vm, key, |s| s.to_owned());
            vm.intern(&key_text)
        }
    };
    let mut host = temp_host(state);
    wind::vm::has_property(vm, &mut host, Value::from_object(proto), atom)
}

fn is_prefixed_css_name(key: &str, prop: &str) -> bool {
    key.starts_with("Webkit")
        || key.starts_with("Moz")
        || key.starts_with("ms")
        || (key.starts_with('O') && key.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase()))
        || prop.starts_with("-webkit-")
        || prop.starts_with("-moz-")
        || prop.starts_with("-ms-")
        || prop.starts_with("-o-")
}

fn is_known_css_prop(key: &str, prop: &str) -> bool {
    if key.starts_with("--") {
        return true;
    }
    if is_prefixed_css_name(key, prop) {
        return false;
    }
    PropertyId::parse_enabled_for_all_content(prop).is_ok()
}

fn css_style_value(
    state: &Rc<RefCell<WaveWindState>>,
    node: NodeId,
    computed: bool,
    prop: &str,
) -> String {
    let mut s = state.borrow_mut();
    if computed {
        computed_get_value(&mut s.page, node, prop)
    } else {
        inline_get_value(&mut s.page, node, prop)
    }
}

fn css_style_has_own(
    state: &Rc<RefCell<WaveWindState>>,
    node: NodeId,
    computed: bool,
    key_text: &str,
) -> bool {
    if let Ok(index) = key_text.parse::<u32>() {
        return style_prop_at(state, node, computed, index).is_some();
    }
    let Some(prop) = js_prop_to_css(key_text) else {
        return false;
    };
    if is_known_css_prop(key_text, &prop) {
        return true;
    }
    if PropertyId::parse_enabled_for_all_content(&prop).is_err() {
        return false;
    }
    !css_style_value(state, node, computed, &prop).is_empty()
}

pub fn host_has_prop(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    key: Value,
) -> Result<bool, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(false);
    };
    let proto = host_data_proto(state, vm, &data);
    if key.is_symbol() {
        return proto_has_value_key(state, vm, proto, key);
    }
    let key_text = with_js_str(vm, key, |s| s.to_owned());
    if let HostObjData::CssStyleDecl { computed: true, .. } = &data {
        let mut host = temp_host(state);
        sync_adopted_style_sheets(vm, &mut host);
    }
    match data {
        HostObjData::CssStyleDecl { node, computed } => {
            if css_style_has_own(state, node, computed, &key_text) {
                return Ok(true);
            }
        }
        HostObjData::Dataset { node } => {
            let attr_name = format!("data-{}", camel_to_kebab(&key_text));
            let exists = state
                .borrow()
                .page
                .has_attribute(node, &LocalName::from(attr_name.as_str()));
            if exists {
                return Ok(true);
            }
        }
        HostObjData::Storage { is_session } => {
            let exists = {
                let s = state.borrow();
                let map = if is_session {
                    &s.session_storage
                } else {
                    &s.local_storage
                };
                map.contains_key(&key_text)
            };
            if exists {
                return Ok(true);
            }
        }
        HostObjData::TokenList { node, attr } => {
            if let Ok(index) = key_text.parse::<u32>() {
                let tokens = token_list_tokens(state, node, attr);
                if (index as usize) < tokens.len() {
                    return Ok(true);
                }
            }
        }
        _ => {}
    }
    proto_has_key(state, vm, proto, &key_text)
}

pub fn host_delete_prop(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    key: Value,
) -> Result<bool, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(true);
    };
    if key.is_symbol() {
        return Ok(true);
    }
    let key_text = with_js_str(vm, key, |s| s.to_owned());
    match data {
        HostObjData::Dataset { node } => {
            let attr_name = format!("data-{}", camel_to_kebab(&key_text));
            let local = LocalName::from(attr_name.as_str());
            let old = {
                let s = state.borrow();
                s.page
                    .get_attribute(node, &local)
                    .map(|(_, value)| value.to_owned())
            };
            {
                let mut s = state.borrow_mut();
                let _ = s.page.remove_attribute(node, &local);
            }
            crate::observers::notify_attribute(node, &attr_name, old);
        }
        HostObjData::Storage { is_session } => {
            let mut s = state.borrow_mut();
            let map = if is_session {
                &mut s.session_storage
            } else {
                &mut s.local_storage
            };
            map.remove(&key_text);
        }
        _ => {}
    }
    Ok(true)
}

pub fn host_get_own_prop_desc(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    key: Value,
) -> Result<Option<PropDesc>, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    let Some(data) = data else {
        return Ok(None);
    };
    if key.is_symbol() {
        return Ok(None);
    }
    let key_text = with_js_str(vm, key, |s| s.to_owned());
    if let HostObjData::CssStyleDecl { computed: true, .. } = &data {
        let mut host = temp_host(state);
        sync_adopted_style_sheets(vm, &mut host);
    }
    match data {
        HostObjData::CssStyleDecl { node, computed } => {
            if let Ok(index) = key_text.parse::<u32>() {
                return Ok(style_prop_at(state, node, computed, index)
                    .map(|name| PropDesc::data(intern_js_str(vm, &name), true, true, true)));
            }
            let Some(prop) = js_prop_to_css(&key_text) else {
                return Ok(None);
            };
            if !is_known_css_prop(&key_text, &prop)
                && PropertyId::parse_enabled_for_all_content(&prop).is_err()
            {
                return Ok(None);
            }
            let value = css_style_value(state, node, computed, &prop);
            if is_known_css_prop(&key_text, &prop) || !value.is_empty() {
                return Ok(Some(PropDesc::data(
                    intern_js_str(vm, &value),
                    true,
                    true,
                    true,
                )));
            }
            Ok(None)
        }
        HostObjData::Dataset { node } => {
            let attr_name = format!("data-{}", camel_to_kebab(&key_text));
            let value = {
                let s = state.borrow();
                s.page
                    .get_attribute(node, &LocalName::from(attr_name.as_str()))
                    .map(|(_, value)| value.to_owned())
            };
            Ok(value.map(|value| PropDesc::data(intern_js_str(vm, &value), true, true, true)))
        }
        HostObjData::Storage { is_session } => {
            let value = {
                let s = state.borrow();
                let map = if is_session {
                    &s.session_storage
                } else {
                    &s.local_storage
                };
                map.get(&key_text).cloned()
            };
            Ok(value.map(|value| PropDesc::data(intern_js_str(vm, &value), true, true, true)))
        }
        HostObjData::TokenList { node, attr } => {
            if let Ok(index) = key_text.parse::<u32>() {
                let tokens = token_list_tokens(state, node, attr);
                if let Some(token) = tokens.get(index as usize) {
                    return Ok(Some(PropDesc::data(
                        intern_js_str(vm, token),
                        true,
                        true,
                        true,
                    )));
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

pub fn host_define_own_prop(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
    key: Value,
    desc: PropDesc,
) -> Result<bool, JsError> {
    if let Some(value) = desc.value {
        let key_text = with_js_str(vm, key, |s| s.to_owned());
        let atom = vm.intern(&key_text);
        let _ = host_set_prop(state, vm, h, Value::UNDEFINED, atom, value)?;
    }
    Ok(true)
}

pub fn host_get_proto(
    state: &Rc<RefCell<WaveWindState>>,
    vm: &mut Vm,
    h: HostHandle,
) -> Result<Option<ObjectId>, JsError> {
    let data = state.borrow().host_objs.get(h).cloned();
    Ok(match data {
        Some(data) => host_data_proto(state, vm, &data),
        None => vm.intrinsics.object_proto,
    })
}

pub fn host_set_proto(
    _state: &Rc<RefCell<WaveWindState>>,
    _vm: &mut Vm,
    _h: HostHandle,
    _proto: Option<ObjectId>,
) -> Result<bool, JsError> {
    Ok(false)
}

pub fn host_is_extensible(
    _state: &Rc<RefCell<WaveWindState>>,
    _vm: &mut Vm,
    _h: HostHandle,
) -> Result<bool, JsError> {
    Ok(true)
}

// ---------------------------------------------------------------------------
// CSSStyleDeclaration native methods
// ---------------------------------------------------------------------------

fn js_css_style_declaration_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

fn js_style_css_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    if computed {
        sync_adopted_style_sheets(vm, host);
    }
    let text = with_state_mut(|s| {
        if computed {
            computed_get_css_text(&mut s.page, node)
        } else {
            inline_get_css_text(&mut s.page, node)
        }
    });
    Ok(intern_js_str(vm, &text))
}

fn js_style_css_text_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    if computed {
        return Ok(Value::UNDEFINED);
    }
    let text = arg_str(vm, args, 0);
    let old = with_state(|s| style_attr_text(&s.page, node));
    let _ = with_state_mut(|s| inline_set_css_text(&mut s.page, node, &text));
    crate::observers::notify_attribute(node, "style", old);
    sync_rule_from_style_node(vm, host, node);
    Ok(Value::UNDEFINED)
}

fn js_style_length_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    let length = if computed {
        COMPUTED_CORE_PROPS.len() as i32
    } else {
        with_state_mut(|s| {
            s.page
                .doc
                .read_inline_style(node, |block| block.len() as i32)
                .unwrap_or(0)
        })
    };
    Ok(Value::from_i32(length))
}

fn js_style_item(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 {
        return Ok(intern_js_str(vm, ""));
    }
    let name = with_state_mut(|s| {
        if computed {
            COMPUTED_CORE_PROPS
                .get(index as usize)
                .map(|prop| (*prop).to_owned())
        } else {
            s.page
                .doc
                .read_inline_style(node, |block| {
                    block
                        .declarations()
                        .get(index as usize)
                        .map(|declaration| decl_id_name(declaration.id()))
                })
                .flatten()
        }
    });
    Ok(match name {
        Some(name) => intern_js_str(vm, &name),
        None => intern_js_str(vm, ""),
    })
}

fn js_style_get_property_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    let prop = normalize_css_prop_name(&arg_str(vm, args, 0));
    if computed {
        sync_adopted_style_sheets(vm, host);
    }
    let value = with_state_mut(|s| {
        if computed {
            computed_get_value(&mut s.page, node, &prop)
        } else {
            inline_get_value(&mut s.page, node, &prop)
        }
    });
    Ok(intern_js_str(vm, &value))
}

fn js_style_get_property_priority(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    if computed {
        return Ok(intern_js_str(vm, ""));
    }
    let prop = normalize_css_prop_name(&arg_str(vm, args, 0));
    let priority = with_state_mut(|s| inline_get_priority(&mut s.page, node, &prop));
    Ok(intern_js_str(vm, &priority))
}

fn js_style_set_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    if computed {
        return Ok(Value::UNDEFINED);
    }
    let prop = normalize_css_prop_name(&arg_str(vm, args, 0));
    let value = arg_str(vm, args, 1);
    let priority = if args.get(2).is_none_or(|v| v.is_undefined()) {
        String::new()
    } else {
        arg_str(vm, args, 2)
    };
    if !priority.is_empty() && !priority.eq_ignore_ascii_case("important") {
        return Ok(Value::UNDEFINED);
    }
    let old = with_state(|s| style_attr_text(&s.page, node));
    let changed =
        with_state_mut(|s| inline_set_property(&mut s.page, node, &prop, &value, &priority));
    if changed {
        crate::observers::notify_attribute(node, "style", old);
    }
    sync_rule_from_style_node(vm, host, node);
    Ok(Value::UNDEFINED)
}

fn js_style_remove_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, computed) = style_target(vm, this)?;
    if computed {
        return Ok(intern_js_str(vm, ""));
    }
    let prop = normalize_css_prop_name(&arg_str(vm, args, 0));
    let old = with_state(|s| style_attr_text(&s.page, node));
    let removed = with_state_mut(|s| inline_remove_property(&mut s.page, node, &prop));
    sync_rule_from_style_node(vm, host, node);
    match removed {
        Some(value) => {
            crate::observers::notify_attribute(node, "style", old);
            Ok(intern_js_str(vm, &value))
        }
        None => Ok(intern_js_str(vm, "")),
    }
}

fn js_style_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    js_style_css_text_get(vm, host, this, args)
}

// ---------------------------------------------------------------------------
// DOMTokenList native methods
// ---------------------------------------------------------------------------

fn js_dom_token_list_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(type_error("Illegal constructor"))
}

fn js_token_list_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let value = with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| value.to_owned())
            .unwrap_or_default()
    });
    Ok(intern_js_str(vm, &value))
}

fn js_token_list_value_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let value = arg_str(vm, args, 0);
    let old = with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| value.to_owned())
    });
    with_state_mut(|s| {
        let _ = s.page.set_attribute(node, LocalName::from(attr), &value);
    });
    crate::observers::notify_attribute(node, attr, old);
    Ok(Value::UNDEFINED)
}

fn js_token_list_length_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let len = token_list_read(node, attr).len();
    Ok(Value::from_i32(len as i32))
}

fn js_token_list_item(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 {
        return Ok(Value::NULL);
    }
    let tokens = token_list_read(node, attr);
    Ok(match tokens.get(index as usize) {
        Some(token) => intern_js_str(vm, token),
        None => Value::NULL,
    })
}

fn js_token_list_contains(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let token = arg_str(vm, args, 0);
    validate_token(vm, host, &token)?;
    let contains = token_list_read(node, attr)
        .iter()
        .any(|t| t == token.as_str());
    Ok(if contains { Value::TRUE } else { Value::FALSE })
}

fn js_token_list_add(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let mut tokens = token_list_read(node, attr);
    for value in args {
        let token = with_js_str(vm, *value, |s| s.to_owned());
        validate_token(vm, host, &token)?;
        if !tokens.iter().any(|t| t == &token) {
            tokens.push(token);
        }
    }
    token_list_update(node, attr, &tokens);
    Ok(Value::UNDEFINED)
}

fn js_token_list_remove(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let mut requested = Vec::with_capacity(args.len());
    for value in args {
        let token = with_js_str(vm, *value, |s| s.to_owned());
        validate_token(vm, host, &token)?;
        requested.push(token);
    }
    let attr_present = with_state(|s| s.page.get_attribute(node, &LocalName::from(attr)).is_some());
    let tokens = token_list_read(node, attr);
    let next: Vec<String> = tokens
        .into_iter()
        .filter(|token| !requested.iter().any(|r| r == token))
        .collect();
    if attr_present || !next.is_empty() {
        token_list_update(node, attr, &next);
    }
    Ok(Value::UNDEFINED)
}

fn js_token_list_toggle(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let token = arg_str(vm, args, 0);
    validate_token(vm, host, &token)?;
    let force = args.get(1).copied().filter(|value| !value.is_undefined());
    let mut tokens = token_list_read(node, attr);
    let present = tokens.iter().any(|t| *t == token);
    let result = match force {
        Some(value) => {
            let force = is_truthy(value);
            if force {
                if !present {
                    tokens.push(token);
                    token_list_update(node, attr, &tokens);
                }
                true
            } else {
                if present {
                    tokens.retain(|t| *t != token);
                    token_list_update(node, attr, &tokens);
                }
                false
            }
        }
        None => {
            if present {
                tokens.retain(|t| *t != token);
                token_list_update(node, attr, &tokens);
                false
            } else {
                tokens.push(token);
                token_list_update(node, attr, &tokens);
                true
            }
        }
    };
    Ok(if result { Value::TRUE } else { Value::FALSE })
}

fn js_token_list_replace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let old_token = arg_str(vm, args, 0);
    let new_token = arg_str(vm, args, 1);
    validate_token(vm, host, &old_token)?;
    validate_token(vm, host, &new_token)?;
    let mut tokens = token_list_read(node, attr);
    let Some(position) = tokens.iter().position(|t| *t == old_token) else {
        return Ok(Value::FALSE);
    };
    if old_token != new_token {
        if tokens.iter().any(|t| *t == new_token) {
            tokens.remove(position);
        } else {
            tokens[position] = new_token;
        }
    }
    token_list_update(node, attr, &tokens);
    Ok(Value::TRUE)
}

fn js_token_list_supports(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (_node, attr) = token_target(vm, this)?;
    if attr == "class" {
        return Err(type_error("DOMTokenList has no supported tokens."));
    }
    let token = arg_str(vm, args, 0).to_ascii_lowercase();
    let supported = REL_TOKENS.iter().any(|known| *known == token);
    Ok(if supported { Value::TRUE } else { Value::FALSE })
}

fn js_token_list_for_each(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let (node, attr) = token_target(vm, this)?;
    let callback = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !wind::vm::is_callable(vm, callback) {
        return Err(type_error("parameter 1 is not of type 'Function'"));
    }
    let this_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
    let tokens = token_list_read(node, attr);
    for (index, token) in tokens.iter().enumerate() {
        let token_value = intern_js_str(vm, token);
        let _ = vm.call_value(
            callback,
            this_arg,
            &[token_value, Value::from_i32(index as i32), this],
            host,
        )?;
    }
    Ok(Value::UNDEFINED)
}

fn js_token_list_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    js_token_list_value_get(vm, host, this, &[])
}

// ---------------------------------------------------------------------------
// CSSStyleSheet native methods
// ---------------------------------------------------------------------------

fn js_css_style_sheet_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut disabled = false;
    let mut base_url: Option<String> = None;
    let mut media_text = String::new();
    if let Some(options) = args.first().copied()
        && options.is_object()
    {
        let disabled_value =
            get_prop_named(vm, host, options, "disabled").unwrap_or(Value::UNDEFINED);
        if !disabled_value.is_undefined() {
            disabled = is_truthy(disabled_value);
        }
        let base_url_value =
            get_prop_named(vm, host, options, "baseURL").unwrap_or(Value::UNDEFINED);
        if !base_url_value.is_undefined() && !base_url_value.is_null() {
            let raw = with_js_str(vm, base_url_value, |s| s.to_owned());
            let resolved = {
                let doc_url = with_state(|s| s.url.clone());
                Url::parse(&raw).ok().or_else(|| doc_url.join(&raw).ok())
            };
            match resolved {
                Some(url) => base_url = Some(url.to_string()),
                None => {
                    return Err(throw_dom_exception(
                        vm,
                        host,
                        "NotAllowedError",
                        "Invalid base URL",
                    ));
                }
            }
        }
        let media_value = get_prop_named(vm, host, options, "media").unwrap_or(Value::UNDEFINED);
        if !media_value.is_undefined() && !media_value.is_null() {
            let raw = if media_value.is_object() {
                get_prop_named(vm, host, media_value, "mediaText")
                    .map(|value| with_js_str(vm, value, |s| s.to_owned()))
                    .unwrap_or_default()
            } else {
                with_js_str(vm, media_value, |s| s.to_owned())
            };
            media_text = media_text_join(&media_entries(&raw));
        }
    }
    let value = create_style_sheet(vm, None, None);
    if let Some(id) = value.as_object() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            let h = header.host_handle();
            with_state_mut(|s| {
                if let Some(HostObjData::StyleSheet { disabled: slot, .. }) = s.host_objs.get_mut(h)
                {
                    *slot = disabled;
                }
            });
            sheet_mark_constructed(vm, host, h);
            if let Some(url) = base_url {
                let url_value = intern_js_str(vm, &url);
                registry_set(vm, host, &sheet_meta_base_url_key(h), url_value);
            }
            let media_value = intern_js_str(vm, &media_text);
            registry_set(vm, host, &sheet_meta_media_key(h), media_value);
            let doc_node = {
                let global = global_object_value(vm);
                global
                    .and_then(|global| get_prop_named(vm, host, global, "document").ok())
                    .and_then(|doc| WaveWindState::unwrap_node(vm, doc))
                    .or_else(|| with_state(|s| Some(s.page.document_root())))
            };
            if let Some(doc_node) = doc_node {
                registry_set(
                    vm,
                    host,
                    &sheet_meta_doc_key(h),
                    Value::from_i32(doc_node.raw() as i32),
                );
            }
        }
    }
    Ok(value)
}

fn js_style_sheet_rules_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    sync_sheet_rule_list(vm, host, h, this)
}

fn js_style_sheet_disabled_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    let disabled = with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::StyleSheet { disabled, .. }) => *disabled,
        _ => false,
    });
    Ok(if disabled { Value::TRUE } else { Value::FALSE })
}

fn js_style_sheet_disabled_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    let disabled = is_truthy(args.first().copied().unwrap_or(Value::UNDEFINED));
    let owner = with_state(|s| sheet_owner(&s, h));
    with_state_mut(|s| {
        if let Some(HostObjData::StyleSheet { disabled: slot, .. }) = s.host_objs.get_mut(h) {
            *slot = disabled;
        }
        if let Some(node) = owner {
            s.page.doc.set_stylesheet_disabled(node, disabled);
            s.page.mark_mutated();
        }
    });
    sync_adopted_style_sheets(vm, host);
    Ok(Value::UNDEFINED)
}

fn js_style_sheet_href_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    let href = with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::StyleSheet { href, .. }) => href.clone(),
        _ => None,
    });
    Ok(match href {
        Some(href) => intern_js_str(vm, &href),
        None => Value::NULL,
    })
}

fn js_style_sheet_owner_node_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    let owner = with_state(|s| match s.host_objs.get(h) {
        Some(HostObjData::StyleSheet { owner, .. }) => *owner,
        _ => None,
    });
    Ok(match owner {
        Some(node) => with_state_mut(|s| s.wrap_node(vm, node)),
        None => Value::NULL,
    })
}

fn js_style_sheet_owner_rule_get(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::NULL)
}

fn js_style_sheet_title_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    let owner = with_state(|s| sheet_owner(&s, h));
    let Some(node) = owner else {
        return Ok(Value::NULL);
    };
    let title = with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from("title"))
            .map(|(_, value)| value.to_owned())
    });
    Ok(match title {
        Some(title) if !title.is_empty() => intern_js_str(vm, &title),
        _ => Value::NULL,
    })
}

fn js_style_sheet_media_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    let key = sheet_meta_media_list_key(h);
    if let Some(value) = registry_get(vm, host, &key)
        && value.is_object()
    {
        return Ok(value);
    }
    let text = sheet_media_text(vm, host, h);
    let list = create_media_list(vm, host, &text, Some(h), Value::NULL);
    registry_set(vm, host, &key, list);
    Ok(list)
}

fn shift_sheet_rule_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
    insert_at: Option<usize>,
    delete_at: Option<usize>,
) -> Result<(), JsError> {
    let list = sheet_rule_list(vm, host, h);
    let Some(list_obj) = list.as_object() else {
        return Ok(());
    };
    let old_len = get_hidden_value(vm, host, list_obj, "__ks_idx_len")
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize;
    let mut values = Vec::with_capacity(old_len);
    for index in 0..old_len {
        values.push(get_prop_named(vm, host, list, &index.to_string()).unwrap_or(Value::UNDEFINED));
    }
    if let Some(index) = insert_at
        && index <= values.len()
    {
        values.insert(index, Value::UNDEFINED);
    }
    if let Some(index) = delete_at
        && index < values.len()
    {
        values.remove(index);
    }
    for (index, value) in values.iter().enumerate() {
        let key = intern_js_str(vm, &index.to_string());
        let desc = PropDesc::data(*value, false, true, true);
        let _ = wind::vm::define_own_property(vm, host, list, key, &desc)?;
    }
    Ok(())
}

fn insert_sheet_rule_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
    this: Value,
    rule: String,
    index: i32,
) -> Result<i32, JsError> {
    let mut rules = with_state(|s| normalized_sheet_rules(&s, h));
    let len = rules.len() as i32;
    if index < 0 || index > len {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index is greater than the number of rules.",
        ));
    }
    if sheet_is_constructed(vm, host, h)
        && let Some(keyword) = at_keyword(&rule)
        && keyword == "import"
    {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Import rules are not allowed in constructed stylesheets.",
        ));
    }
    if !is_valid_css_rule(&rule) {
        return Err(throw_dom_exception(
            vm,
            host,
            "SyntaxError",
            "Failed to parse rule.",
        ));
    }
    rules.insert(index as usize, rule);
    let owner = with_state(|s| sheet_owner(&s, h));
    with_state_mut(|s| {
        write_sheet_rules(s, h, rules.clone());
        refresh_style_element_text(s, owner, &rules);
    });
    shift_sheet_rule_list(vm, host, h, Some(index as usize), None)?;
    let _ = sync_sheet_rule_list(vm, host, h, this)?;
    Ok(index)
}

fn delete_sheet_rule_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    h: HostHandle,
    this: Value,
    index: i32,
) -> Result<(), JsError> {
    let mut rules = with_state(|s| normalized_sheet_rules(&s, h));
    if index < 0 || index >= rules.len() as i32 {
        return Err(throw_dom_exception(
            vm,
            host,
            "IndexSizeError",
            "The index is greater than or equal to the number of rules.",
        ));
    }
    rules.remove(index as usize);
    let owner = with_state(|s| sheet_owner(&s, h));
    with_state_mut(|s| {
        write_sheet_rules(s, h, rules.clone());
        refresh_style_element_text(s, owner, &rules);
    });
    shift_sheet_rule_list(vm, host, h, None, Some(index as usize))?;
    let _ = sync_sheet_rule_list(vm, host, h, this)?;
    Ok(())
}

fn js_style_sheet_insert_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    if args.first().is_none_or(|value| value.is_undefined()) {
        return Err(type_error("insertRule requires at least 1 argument"));
    }
    let rule = normalize_css_text(&arg_str(vm, args, 0));
    let index = if args.len() > 1 && !args[1].is_undefined() {
        arg_i32(vm, args, 1, 0)
    } else {
        0
    };
    let index = insert_sheet_rule_at(vm, host, h, this, rule, index)?;
    Ok(Value::from_i32(index))
}

fn js_style_sheet_delete_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    if args.first().is_none_or(|value| value.is_undefined()) {
        return Err(type_error("deleteRule requires at least 1 argument"));
    }
    let index = arg_i32(vm, args, 0, 0);
    delete_sheet_rule_at(vm, host, h, this, index)?;
    Ok(Value::UNDEFINED)
}

fn js_style_sheet_add_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    let selector = match args.first().copied() {
        Some(value) if !value.is_undefined() => with_js_str(vm, value, |s| s.to_owned()),
        _ => "undefined".to_owned(),
    };
    let mut style = match args.get(1).copied() {
        Some(value) if !value.is_undefined() => with_js_str(vm, value, |s| s.to_owned()),
        _ => String::new(),
    };
    let trimmed = style.trim_end();
    if !trimmed.is_empty() && !trimmed.ends_with(';') && !trimmed.ends_with('}') {
        style.push(';');
    }
    let rule = normalize_css_text(&format!("{selector} {{ {style} }}"));
    let index = if args.len() > 2 && !args[2].is_undefined() {
        arg_i32(vm, args, 2, 0)
    } else {
        with_state(|s| normalized_sheet_rules(&s, h).len() as i32)
    };
    let _ = insert_sheet_rule_at(vm, host, h, this, rule, index)?;
    Ok(Value::from_i32(-1))
}

fn js_style_sheet_remove_rule(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let h = sheet_handle(vm, this)?;
    let index = if args.first().is_some_and(|value| !value.is_undefined()) {
        arg_i32(vm, args, 0, 0)
    } else {
        0
    };
    delete_sheet_rule_at(vm, host, h, this, index)?;
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// MediaList, CSSImportRule.styleSheet and style sheet collections
// ---------------------------------------------------------------------------

fn media_entries(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                let part = text[start..index].trim();
                if !part.is_empty() {
                    out.push(part.to_owned());
                }
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    let part = text[start..].trim();
    if !part.is_empty() {
        out.push(part.to_owned());
    }
    out
}

fn media_text_join(entries: &[String]) -> String {
    entries.join(", ")
}

fn sync_media_list_indices(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    entries: &[String],
) {
    let prev = get_hidden_value(vm, host, obj, "__ks_media_len")
        .as_i32()
        .unwrap_or(0)
        .max(0) as usize;
    for (index, entry) in entries.iter().enumerate() {
        let key = intern_js_str(vm, &index.to_string());
        let value = intern_js_str(vm, entry);
        let desc = PropDesc::data(value, true, true, true);
        let _ = wind::vm::define_own_property(vm, host, Value::from_object(obj), key, &desc);
    }
    for index in entries.len()..prev {
        let atom = vm.intern(&index.to_string());
        let _ = wind::vm::delete_property(vm, host, Value::from_object(obj), atom);
    }
    install_hidden(
        vm,
        host,
        obj,
        "__ks_media_len",
        Value::from_i32(entries.len() as i32),
    );
}

fn create_media_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    text: &str,
    sheet_h: Option<HostHandle>,
    rule: Value,
) -> Value {
    let proto = global_ctor_proto(vm, host, "MediaList").or(vm.intrinsics.object_proto);
    let obj = alloc_ordinary(vm, proto);
    let entries = media_entries(text);
    let normalized = media_text_join(&entries);
    let text_val = intern_js_str(vm, &normalized);
    install_hidden(vm, host, obj, "__ks_media", text_val);
    install_hidden(
        vm,
        host,
        obj,
        "__ks_media_sheet_h",
        Value::from_i32(sheet_h.map(|h| h.raw() as i32).unwrap_or(-1)),
    );
    install_hidden(vm, host, obj, "__ks_media_rule", rule);
    sync_media_list_indices(vm, host, obj, &entries);
    Value::from_object(obj)
}

fn media_list_target(vm: &Vm, this: Value) -> Result<ObjectId, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let _ = vm;
    Ok(obj)
}

fn media_list_entries_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: ObjectId) -> Vec<String> {
    let text = hidden_text(vm, host, obj, "__ks_media");
    media_entries(&text)
}

fn set_media_list_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    text: &str,
) -> Result<(), JsError> {
    let entries = media_entries(text);
    let normalized = media_text_join(&entries);
    let text_val = intern_js_str(vm, &normalized);
    install_hidden(vm, host, obj, "__ks_media", text_val);
    sync_media_list_indices(vm, host, obj, &entries);
    let sheet_raw = get_hidden_value(vm, host, obj, "__ks_media_sheet_h")
        .as_i32()
        .unwrap_or(-1);
    if sheet_raw >= 0 {
        let value = intern_js_str(vm, &normalized);
        registry_set(
            vm,
            host,
            &sheet_meta_media_key(HostHandle::new(sheet_raw as u32)),
            value,
        );
    }
    let rule = get_hidden_value(vm, host, obj, "__ks_media_rule");
    if let Some(rule_obj) = rule.as_object() {
        let old_text = hidden_text(vm, host, rule_obj, "__ks_text");
        if at_keyword(&old_text).as_deref() == Some("media") {
            let body = rule_body(&old_text).to_owned();
            let new_text = if normalized.is_empty() {
                format!("@media all {{ {body} }}")
            } else {
                format!("@media {normalized} {{ {body} }}")
            };
            let _ = update_sheet_rule_text(vm, host, rule_obj, &normalize_css_text(&new_text));
        }
    }
    Ok(())
}

fn js_media_list_length_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let len = media_list_entries_of(vm, host, obj).len();
    Ok(Value::from_i32(len as i32))
}

fn js_media_list_text_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let text = hidden_text(vm, host, obj, "__ks_media");
    Ok(intern_js_str(vm, &text))
}

fn js_media_list_text_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let text = if value.is_nullish() {
        String::new()
    } else {
        with_js_str(vm, value, |s| s.to_owned())
    };
    set_media_list_text(vm, host, obj, &text)?;
    Ok(Value::UNDEFINED)
}

fn js_media_list_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let index = arg_i32(vm, args, 0, 0);
    if index < 0 {
        return Ok(Value::NULL);
    }
    let entries = media_list_entries_of(vm, host, obj);
    Ok(match entries.get(index as usize) {
        Some(entry) => intern_js_str(vm, entry),
        None => Value::NULL,
    })
}

fn js_media_list_append_medium(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let medium = arg_str(vm, args, 0).trim().to_owned();
    if medium.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let mut entries = media_list_entries_of(vm, host, obj);
    if !entries.iter().any(|entry| *entry == medium) {
        entries.push(medium);
        let text = media_text_join(&entries);
        set_media_list_text(vm, host, obj, &text)?;
    }
    Ok(Value::UNDEFINED)
}

fn js_media_list_delete_medium(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = media_list_target(vm, this)?;
    let medium = arg_str(vm, args, 0).trim().to_owned();
    let mut entries = media_list_entries_of(vm, host, obj);
    let Some(position) = entries.iter().position(|entry| *entry == medium) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotFoundError",
            "The medium is not in the media list.",
        ));
    };
    entries.remove(position);
    let text = media_text_join(&entries);
    set_media_list_text(vm, host, obj, &text)?;
    Ok(Value::UNDEFINED)
}

fn js_media_list_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    js_media_list_text_get(vm, host, this, args)
}

fn media_rule_media_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Value, JsError> {
    let existing = get_hidden_value(vm, host, obj, "__ks_media_list");
    if existing.is_object() {
        return Ok(existing);
    }
    let text = hidden_text(vm, host, obj, "__ks_text");
    let media_text = if at_keyword(&text).as_deref() == Some("media") {
        at_rule_prelude(&text)
    } else {
        String::new()
    };
    let list = create_media_list(vm, host, &media_text, None, Value::from_object(obj));
    install_hidden(vm, host, obj, "__ks_media_list", list);
    Ok(list)
}

fn js_media_rule_media_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    media_rule_media_list(vm, host, obj)
}

fn js_media_rule_media_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let list = media_rule_media_list(vm, host, obj)?;
    let Some(list_obj) = list.as_object() else {
        return Ok(Value::UNDEFINED);
    };
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    let text = if value.is_nullish() {
        String::new()
    } else {
        with_js_str(vm, value, |s| s.to_owned())
    };
    set_media_list_text(vm, host, list_obj, &text)?;
    Ok(Value::UNDEFINED)
}

fn js_import_rule_style_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this
        .as_object()
        .ok_or_else(|| type_error("Illegal invocation"))?;
    let existing = get_hidden_value(vm, host, obj, "__ks_import_sheet");
    if existing.is_object() {
        return Ok(existing);
    }
    let text = hidden_text(vm, host, obj, "__ks_text");
    let rest = after_at_keyword(&text);
    let lower = rest.to_ascii_lowercase();
    let raw_url = if let Some(index) = lower.find("url(") {
        parse_css_url(&rest[index..])
    } else {
        rest.split_whitespace()
            .next()
            .map(|token| token.trim_matches('"').trim_matches('\'').to_owned())
    };
    let href = raw_url.map(|raw| {
        with_state(|s| s.resolve_url(&raw))
            .map(|url| url.to_string())
            .unwrap_or(raw)
    });
    let proto = with_state(|s| s.protos.css_style_sheet);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::StyleSheet {
            owner: None,
            href,
            disabled: false,
            rules: Vec::new(),
        })
    });
    let sheet = Value::from_object(alloc_host_obj(vm, h, proto));
    install_hidden(vm, host, obj, "__ks_import_sheet", sheet);
    Ok(sheet)
}

fn sheet_for_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    is_style: bool,
) -> Value {
    let key = node_sheet_key(node);
    if let Some(value) = registry_get(vm, host, &key)
        && value.is_object()
    {
        return value;
    }
    let disabled = with_state_mut(|s| s.page.doc.stylesheet_disabled(node)).unwrap_or(false);
    let (href, css) = if is_style {
        let css = with_state(|s| s.page.text_content(node));
        (None, css)
    } else {
        let href_raw = with_state(|s| {
            s.page
                .get_attribute(node, &LocalName::from("href"))
                .map(|(_, value)| value.to_owned())
        });
        let resolved = href_raw.as_deref().map(|raw| {
            with_state(|s| s.resolve_url(raw))
                .map(|url| url.to_string())
                .unwrap_or_else(|| raw.to_owned())
        });
        let css = if let Some(ref url) = resolved {
            match with_state_mut(|s| s.fetch_resource("GET", url)) {
                Some(resp) if resp.status < 400 => String::from_utf8_lossy(&resp.body).into_owned(),
                _ => String::new(),
            }
        } else {
            String::new()
        };
        (resolved, css)
    };
    let rules = split_top_level_rules(&css);
    let proto = with_state(|s| s.protos.css_style_sheet);
    let h = with_state_mut(|s| {
        s.host_objs.alloc(HostObjData::StyleSheet {
            owner: Some(node),
            href,
            disabled,
            rules,
        })
    });
    let value = Value::from_object(alloc_host_obj(vm, h, proto));
    registry_set(vm, host, &key, value);
    value
}

fn link_is_disabled(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) -> bool {
    let has_attr = with_state(|s| s.page.has_attribute(node, &LocalName::from("disabled")));
    if !has_attr {
        return false;
    }
    let explicit = registry_get(vm, host, &link_explicit_enabled_key(node)).is_some_and(is_truthy);
    !explicit
}

fn collect_style_sheet_items(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    scope: NodeId,
) -> Vec<Value> {
    let elements = with_state(|s| s.page.get_elements_by_tag_name(scope, "*"));
    let mut items = Vec::new();
    for node in elements {
        let tag = with_state(|s| {
            s.page
                .local_name(node)
                .map(|name| name.to_string())
                .unwrap_or_default()
        });
        if tag == "style" {
            if registry_get(vm, host, &format!("adopted_style_node_{}", node.raw()))
                .is_some_and(is_truthy)
            {
                continue;
            }
            items.push(sheet_for_node(vm, host, node, true));
        } else if tag == "link" {
            let rel = with_state(|s| {
                s.page
                    .get_attribute(node, &LocalName::from("rel"))
                    .map(|(_, value)| value.to_owned())
                    .unwrap_or_default()
            });
            if !rel
                .split_ascii_whitespace()
                .any(|token| token.eq_ignore_ascii_case("stylesheet"))
            {
                continue;
            }
            if link_is_disabled(vm, host, node) {
                continue;
            }
            items.push(sheet_for_node(vm, host, node, false));
        }
    }
    items
}

fn js_document_style_sheets(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let root = WaveWindState::unwrap_node(vm, this)
        .unwrap_or_else(|| with_state(|s| s.page.document_root()));
    let items = collect_style_sheet_items(vm, host, root);
    Ok(make_js_array(vm, host, &items, None))
}

fn js_shadow_style_sheets(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(root) = WaveWindState::unwrap_node(vm, this) else {
        return Ok(make_js_array(vm, host, &[], None));
    };
    let items = collect_style_sheet_items(vm, host, root);
    Ok(make_js_array(vm, host, &items, None))
}

fn js_html_style_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(sheet_for_node(vm, host, node, true))
}

fn js_html_link_sheet_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    Ok(sheet_for_node(vm, host, node, false))
}

fn js_shadow_inner_html_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    let html = with_state(|s| s.page.inner_html(node));
    Ok(intern_js_str(vm, &html))
}

fn js_shadow_inner_html_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    let html = arg_str(vm, args, 0);
    let ok = with_state_mut(|s| s.page.set_inner_html(node, &html));
    if ok {
        let styles = with_state(|s| s.page.get_elements_by_tag_name(node, "style"));
        with_state_mut(|s| {
            for style in styles {
                s.page.doc.update_style_element(style);
            }
            s.page.mark_mutated();
        });
    }
    Ok(Value::UNDEFINED)
}

fn scope_owner_document_node(vm: &Vm, node: NodeId) -> Option<NodeId> {
    if scope_is_shadow(vm, node) {
        with_state(|s| Some(s.page.document_root()))
    } else {
        Some(node)
    }
}

fn js_adopted_style_sheets_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    register_adopted_scope(vm, host, node);
    let key = scope_key_for_node(vm, node);
    Ok(adopted_array_for_scope(vm, host, &key))
}

fn js_adopted_style_sheets_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node =
        WaveWindState::unwrap_node(vm, this).ok_or_else(|| type_error("Illegal invocation"))?;
    register_adopted_scope(vm, host, node);
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    if !value.is_object() {
        return Err(type_error("adoptedStyleSheets requires a sequence"));
    }
    let items = read_js_array_values(vm, host, value);
    let target_doc = scope_owner_document_node(vm, node);
    for item in &items {
        let Some(h) = host_handle_of(vm, *item) else {
            return Err(type_error(
                "adoptedStyleSheets requires CSSStyleSheet objects",
            ));
        };
        let is_sheet =
            with_state(|s| matches!(s.host_objs.get(h), Some(HostObjData::StyleSheet { .. })));
        if !is_sheet {
            return Err(type_error(
                "adoptedStyleSheets requires CSSStyleSheet objects",
            ));
        }
        if !sheet_is_constructed(vm, host, h) {
            return Err(throw_dom_exception(
                vm,
                host,
                "NotAllowedError",
                "Style sheets must be constructed to be adopted.",
            ));
        }
        if let (Some(sheet_doc), Some(target_doc)) =
            (sheet_constructor_doc(vm, host, h), target_doc)
            && sheet_doc != target_doc
        {
            return Err(throw_dom_exception(
                vm,
                host,
                "NotAllowedError",
                "Style sheet was constructed in a different document.",
            ));
        }
    }
    let key = scope_key_for_node(vm, node);
    let array = adopted_array_for_scope(vm, host, &key);
    replace_js_array_contents(vm, host, array, &items)?;
    sync_adopted_style_sheets(vm, host);
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// window.getComputedStyle and window.CSS
// ---------------------------------------------------------------------------

fn js_get_computed_style(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(node) = WaveWindState::unwrap_node(vm, target) else {
        return Err(type_error("parameter 1 is not of type 'Element'"));
    };
    let is_element = with_state(|s| s.page.doc.element(node).is_some());
    if !is_element {
        return Err(type_error("parameter 1 is not of type 'Element'"));
    }
    Ok(create_computed_style_decl(vm, node))
}

fn css_escape(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 8);
    for (index, &ch) in chars.iter().enumerate() {
        let code = ch as u32;
        if code == 0 {
            out.push('\u{FFFD}');
        } else if (0x1..=0x1F).contains(&code)
            || code == 0x7F
            || (index == 0 && ch.is_ascii_digit())
            || (index == 1 && ch.is_ascii_digit() && chars[0] == '-')
        {
            out.push('\\');
            out.push_str(&format!("{:x} ", code));
        } else if index == 0 && ch == '-' && chars.len() == 1 {
            out.push_str("\\-");
        } else if code >= 0x80 || ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('\\');
            out.push(ch);
        }
    }
    out
}

fn js_css_escape(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("CSS.escape requires 1 argument"));
    }
    let input = arg_str(vm, args, 0);
    let escaped = css_escape(&input);
    Ok(intern_js_str(vm, &escaped))
}

fn supports_declaration(prop: &str, value: &str) -> bool {
    let prop = prop.trim();
    let value = value.trim();
    if prop.is_empty() || value.is_empty() {
        return false;
    }
    let Ok(url) = Url::parse("about:blank") else {
        return false;
    };
    let url_data = UrlExtraData::from(url);
    let css = format!("{}: {}", prop, value);
    let block = parse_style_attribute(
        &css,
        &url_data,
        None,
        QuirksMode::NoQuirks,
        CssRuleType::Style,
    );
    !block.is_empty()
}

fn js_css_supports(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if args.is_empty() {
        return Err(type_error("CSS.supports requires at least 1 argument"));
    }
    let supported = if args.len() >= 2 {
        let prop = arg_str(vm, args, 0);
        let value = arg_str(vm, args, 1);
        supports_declaration(&prop, &value)
    } else {
        let condition = arg_str(vm, args, 0);
        condition
            .split_once(':')
            .is_some_and(|(prop, value)| supports_declaration(prop, value))
    };
    Ok(if supported { Value::TRUE } else { Value::FALSE })
}
