// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM functions for page scripts in Wind. A node is an ordinary object whose header payload holds
//! the Wave node id (low half) and, for elements, the number of its name plus one (high half).
//! `aux_u32` marks it as a node.
use crate::dom::{count, dom};
use markup5ever::LocalName;
use rustc_hash::FxHashMap;
use wave_dom::NodeId;
use wind::error::{ErrorKind, JsError};
use wind::heap::{ObjHeader, ObjectKind, SlabClass};
use wind::host::HostHooks;
use wind::value::{ObjectId, StringId, Value};
use wind::vm::{NativeFnPtr, Vm};

const NODE_TAG: u32 = 0x4b53_4e4f;
/// Set in the name half of the payload for SVG and MathML elements, whose names keep their case.
const FOREIGN: u64 = 1 << 31;
type Host<'a> = &'a mut dyn HostHooks<Vm>;
type R = Result<Value, JsError>;

#[derive(Default)]
pub struct Bridge {
    /// Wrapper per Wave node index. `Vm::native_objects` holds the same wrappers as GC roots.
    wrappers: Vec<Value>,
    /// Prototype per element name number; `None` falls back to `HTMLElement`.
    protos: Vec<Option<ObjectId>>,
    element_proto: Option<ObjectId>,
    text_proto: Option<ObjectId>,
    comment_proto: Option<ObjectId>,
    document_proto: Option<ObjectId>,
    /// Name numbers of key strings seen before. The strings are rooted, so an id never changes
    /// meaning.
    names: FxHashMap<StringId, u32>,
    /// What the page hears from the host: a task runner and the like, by name.
    pub hooks: FxHashMap<String, Value>,
    fragment_proto: Option<ObjectId>,
    doctype_proto: Option<ObjectId>,
    svg_proto: Option<ObjectId>,
    /// `localName` and `nodeName` strings per name number.
    name_text: Vec<[Value; 2]>,
    /// JS strings for Wave's attribute values, by value number.
    value_text: Vec<Value>,
    pub log: Vec<String>,
}
static mut BRIDGE: Option<Bridge> = None;
#[inline(always)]
#[allow(static_mut_refs)]
pub fn bridge() -> &'static mut Bridge {
    unsafe { BRIDGE.as_mut().unwrap_unchecked() }
}

fn type_error(text: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, text)
}
#[inline(always)]
fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}
#[inline(always)]
fn node_and_name(vm: &Vm, value: Value) -> Result<(NodeId, u32), JsError> {
    if let Some(id) = value.as_object() {
        let header = vm.heap.header(id);
        if header.aux_u32 == NODE_TAG
            && header.kind == ObjectKind::Ordinary
            && let Some(node) = NodeId::from_raw(header.payload as u32)
        {
            return Ok((node, (header.payload >> 32) as u32));
        }
    }
    Err(type_error("Illegal invocation"))
}
#[inline(always)]
fn node(vm: &Vm, value: Value) -> Result<NodeId, JsError> {
    node_and_name(vm, value).map(|(node, _)| node)
}

pub fn wrap(vm: &mut Vm, node: NodeId) -> Value {
    let index = node.index() as usize;
    if let Some(&value) = bridge().wrappers.get(index)
        && value.is_object()
    {
        return value;
    }
    make_wrapper(vm, node, index)
}
#[inline(never)]
fn make_wrapper(vm: &mut Vm, node: NodeId, index: usize) -> Value {
    let b = bridge();
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.payload = u64::from(node.raw());
    header.aux_u32 = NODE_TAG;
    header.proto = match dom().node_type(node) {
        1 => {
            let name = dom().element_name(node).unwrap_or(0);
            header.payload |= u64::from(name + 1) << 32;
            if dom().ns_of(node) != 0 {
                header.payload |= FOREIGN << 32;
            }
            if header.payload >> 32 & FOREIGN != 0 {
                b.svg_proto.or(b.element_proto)
            } else {
                b.protos
                    .get(name as usize)
                    .copied()
                    .flatten()
                    .or(b.element_proto)
            }
        }
        3 => b.text_proto,
        9 => b.document_proto,
        10 => b.doctype_proto,
        11 => b.fragment_proto,
        _ => b.comment_proto,
    };
    let value = Value::from_object(vm.heap.alloc_object(SlabClass::Class3, header));
    if b.wrappers.len() <= index {
        b.wrappers
            .resize((index + 1).max(b.wrappers.len() * 2), Value::UNDEFINED);
    }
    b.wrappers[index] = value;
    vm.native_objects.push(value);
    value
}
#[inline(always)]
fn wrap_opt(vm: &mut Vm, node: Option<NodeId>) -> R {
    Ok(match node {
        Some(node) => wrap(vm, node),
        None => Value::NULL,
    })
}

/// Runs `f` on the text of a JS value. An ASCII string is read in place.
#[inline]
fn with_text<T>(vm: &mut Vm, value: Value, f: impl FnOnce(&str) -> T) -> T {
    let Some(id) = value.as_string() else {
        let text = if let Some(n) = value.as_i32() {
            n.to_string()
        } else if value.is_nullish() {
            if value.is_null() {
                "null".into()
            } else {
                "undefined".into()
            }
        } else if value == Value::TRUE {
            "true".into()
        } else if value == Value::FALSE {
            "false".into()
        } else if let Some(n) = value.as_f64() {
            n.to_string()
        } else {
            // Objects convert themselves, for example an array of numbers.
            let text = crate::object_text(vm, value);
            return with_text(vm, text, f);
        };
        return f(&text);
    };
    if let Some(bytes) = vm.heap.string_latin1_bytes(id)
        && bytes.is_ascii()
    {
        return f(unsafe { std::str::from_utf8_unchecked(bytes) });
    }
    f(&String::from_utf16_lossy(&vm.heap.string_code_units(id)))
}
pub fn text_value(vm: &mut Vm, text: &str) -> Value {
    Value::from_string(if text.is_ascii() {
        vm.heap.alloc_latin1(text.as_bytes())
    } else {
        vm.heap
            .alloc_utf16(&text.encode_utf16().collect::<Vec<_>>())
    })
}
/// The number of an element or attribute name.
#[inline]
fn name(vm: &mut Vm, value: Value) -> u32 {
    if let Some(id) = value.as_string()
        && let Some(&found) = bridge().names.get(&id)
    {
        return found;
    }
    name_slow(vm, value)
}
#[inline(never)]
fn name_slow(vm: &mut Vm, value: Value) -> u32 {
    let local = with_text(vm, value, |text| {
        if text.bytes().any(|b| b.is_ascii_uppercase()) {
            LocalName::from(text.to_ascii_lowercase())
        } else {
            LocalName::from(text)
        }
    });
    let number = dom().name_id(local);
    let names = &mut bridge().names;
    if let Some(id) = value.as_string()
        && names.len() < 1024
    {
        names.insert(id, number);
        vm.native_objects.push(value);
    }
    number
}
/// The number of an attribute name on `node`: lower case on HTML elements, as written elsewhere.
#[inline]
fn attr_name(vm: &mut Vm, node: NodeId, value: Value) -> u32 {
    if dom().ns_of(node) == 0 {
        return name(vm, value);
    }
    let local = with_text(vm, value, |text| LocalName::from(text));
    dom().name_id(local)
}
/// `localName` (0) or `nodeName` (1) as a shared JS string.
fn name_text(vm: &mut Vm, number: u32, which: usize) -> Value {
    let b = bridge();
    while b.name_text.len() <= number as usize {
        let local = dom().names[b.name_text.len()].to_string();
        let pair = [
            text_value(vm, &local),
            text_value(vm, &local.to_ascii_uppercase()),
        ];
        vm.native_objects.extend(pair);
        b.name_text.push(pair);
    }
    b.name_text[number as usize][which]
}
fn attr_value(vm: &mut Vm, node: NodeId, name: u32) -> Option<Value> {
    let index = dom().attr_value_index(node, name)? as usize;
    let b = bridge();
    if let Some(&value) = b.value_text.get(index)
        && value.is_string()
    {
        return Some(value);
    }
    let value = dom()
        .attr_text(node, name)
        .map(str::to_owned)
        .map(|text| text_value(vm, &text))?;
    if b.value_text.len() <= index {
        b.value_text.resize(index + 1, Value::UNDEFINED);
    }
    b.value_text[index] = value;
    vm.native_objects.push(value);
    Some(value)
}

macro_rules! natives {
    ($(fn $fun:ident($op:expr, $vm:ident, $this:ident, $args:ident) $body:block)*) => {
        $(#[inline(never)] fn $fun($vm: &mut Vm, _host: Host, $this: Value, $args: &[Value]) -> R { count($op); let _ = (&$vm, $this, $args); $body })*
        const NATIVES: &[(&str, NativeFnPtr)] = &[$((stringify!($fun), $fun as NativeFnPtr)),*];
    };
}
natives! {
    fn dom_node_type(0, vm, this, args) { let node = node(vm, this)?; Ok(Value::from_i32(dom().node_type(node) as i32)) }
    fn dom_node_name(1, vm, this, args) {
        let (node, name) = node_and_name(vm, this)?;
        if name != 0 { let foreign = u64::from(name) & FOREIGN != 0; return Ok(name_text(vm, (name & !(FOREIGN as u32)) - 1, usize::from(!foreign))); }
        let text = match dom().node_type(node) { 3 => "#text", 9 => "#document", 8 => "#comment", 11 => "#document-fragment", _ => "html" };
        Ok(text_value(vm, text))
    }
    fn dom_local_name(2, vm, this, args) { let (_, name) = node_and_name(vm, this)?; if name == 0 { return Ok(Value::UNDEFINED); } Ok(name_text(vm, (name & !(FOREIGN as u32)) - 1, 0)) }
    fn dom_parent(3, vm, this, args) { let node = node(vm, this)?; let next = dom().doc.links(node).and_then(|l| l.parent); wrap_opt(vm, next) }
    fn dom_first(4, vm, this, args) { let node = node(vm, this)?; let next = dom().doc.links(node).and_then(|l| l.first_child()); wrap_opt(vm, next) }
    fn dom_last(5, vm, this, args) { let node = node(vm, this)?; let next = dom().doc.last_child(node); wrap_opt(vm, next) }
    fn dom_next(6, vm, this, args) { let node = node(vm, this)?; let next = dom().doc.links(node).and_then(|l| l.next_sibling); wrap_opt(vm, next) }
    fn dom_prev(7, vm, this, args) { let node = node(vm, this)?; let next = dom().doc.prev_sibling(node); wrap_opt(vm, next) }
    fn dom_owner(8, vm, this, args) { let node = node(vm, this)?; let root = dom().doc.root(); if node == root { return Ok(Value::NULL); } Ok(wrap(vm, root)) }
    fn dom_create_element(9, vm, this, args) { let name = name(vm, arg(args, 0)); let node = dom().create_element(name); Ok(wrap(vm, node)) }
    fn dom_create_text(10, vm, this, args) { let node = with_text(vm, arg(args, 0), |text| dom().doc.create_text(text)); Ok(wrap(vm, node)) }
    fn dom_append(11, vm, this, args) {
        let (parent, child) = (node(vm, this)?, node(vm, arg(args, 0))?);
        if !dom().insert(parent, child, None) { return Err(type_error("HierarchyRequestError")); }
        Ok(args[0])
    }
    fn dom_insert_before(12, vm, this, args) {
        let (parent, child) = (node(vm, this)?, node(vm, arg(args, 0))?);
        let before = if arg(args, 1).is_nullish() { None } else { Some(node(vm, args[1])?) };
        if !dom().insert(parent, child, before) { return Err(type_error("NotFoundError")); }
        Ok(args[0])
    }
    fn dom_remove_child(13, vm, this, args) {
        let (parent, child) = (node(vm, this)?, node(vm, arg(args, 0))?);
        if !dom().remove_child(parent, child) { return Err(type_error("NotFoundError")); }
        Ok(args[0])
    }
    fn dom_get_text_content(14, vm, this, args) { let node = node(vm, this)?; let text = dom().doc.text_content(node); Ok(text_value(vm, &text)) }
    fn dom_set_text_content(15, vm, this, args) {
        let node = node(vm, this)?;
        let value = arg(args, 0);
        if value.is_null() { dom().set_text_content(node, ""); } else { with_text(vm, value, |text| dom().set_text_content(node, text)); }
        Ok(Value::UNDEFINED)
    }
    fn dom_get_data(16, vm, this, args) { let node = node(vm, this)?; match dom().data(node) { Some(text) => Ok(text_value(vm, text)), None => Ok(Value::NULL) } }
    fn dom_set_data(17, vm, this, args) { let node = node(vm, this)?; with_text(vm, arg(args, 0), |text| dom().doc.set_text(node, text)); Ok(Value::UNDEFINED) }
    fn dom_set_attribute(18, vm, this, args) {
        let node = node(vm, this)?;
        let name = attr_name(vm, node, arg(args, 0));
        with_text(vm, arg(args, 1), |text| dom().set_attr(node, name, text));
        Ok(Value::UNDEFINED)
    }
    fn dom_get_attribute(19, vm, this, args) { let node = node(vm, this)?; let name = attr_name(vm, node, arg(args, 0)); Ok(attr_value(vm, node, name).unwrap_or(Value::NULL)) }
    fn dom_remove_attribute(20, vm, this, args) { let node = node(vm, this)?; let name = attr_name(vm, node, arg(args, 0)); dom().remove_attr(node, name); Ok(Value::UNDEFINED) }
    fn dom_has_attribute(21, vm, this, args) { let node = node(vm, this)?; let name = attr_name(vm, node, arg(args, 0)); Ok(if dom().attr_value_index(node, name).is_some() { Value::TRUE } else { Value::FALSE }) }
    fn dom_get_value(22, vm, this, args) {
        let node = node(vm, this)?;
        if let Some(text) = dom().live_value(node) { return Ok(text_value(vm, text)); }
        let text = dom().doc.attr(node, &markup5ever::local_name!("value")).unwrap_or(if is_checkable(node) { "on" } else { "" });
        Ok(text_value(vm, text))
    }
    fn dom_set_value(23, vm, this, args) {
        let node = node(vm, this)?;
        let value = arg(args, 0);
        with_text(vm, value, |text| if is_checkable(node) { dom().doc.set_attr(node, markup5ever::local_name!("value"), wave_dom::element::NamespaceId::None, None, text) } else { dom().doc.set_text_input_value(node, text) });
        Ok(Value::UNDEFINED)
    }
    fn dom_get_checked(24, vm, this, args) { let node = node(vm, this)?; Ok(if dom().checked(node) { Value::TRUE } else { Value::FALSE }) }
    fn dom_set_checked(25, vm, this, args) { let node = node(vm, this)?; dom().doc.set_checkbox_checked(node, truthy(arg(args, 0))); Ok(Value::UNDEFINED) }
    fn dom_selection_start(26, vm, this, args) { let node = node(vm, this)?; if is_checkable(node) { return Ok(Value::NULL); } Ok(Value::from_i32(dom().selection(node).0 as i32)) }
    fn dom_selection_end(26, vm, this, args) { let node = node(vm, this)?; if is_checkable(node) { return Ok(Value::NULL); } Ok(Value::from_i32(dom().selection(node).1 as i32)) }
    fn dom_set_focus(27, vm, this, args) { let node = if arg(args, 0).is_nullish() { None } else { Some(node(vm, args[0])?) }; dom().set_focus(node); Ok(Value::UNDEFINED) }
    fn dom_get_focus(27, vm, this, args) { let node = dom().focus; wrap_opt(vm, node) }
    fn dom_query_selector(28, vm, this, args) {
        let node = node(vm, this)?;
        let found = with_text(vm, arg(args, 0), |text| dom().doc.query_selector(node, text)).map_err(|e| type_error(&e))?;
        wrap_opt(vm, found)
    }
    fn dom_get_element_by_id(28, vm, this, args) { let found = with_text(vm, arg(args, 0), |text| dom().doc.get_element_by_id(text)); wrap_opt(vm, found) }
    // Attribute names joined with a space; `getAttributeNames` splits them.
    fn dom_attribute_names(29, vm, this, args) {
        let node = node(vm, this)?;
        let d = dom();
        let text = d.doc.element(node).map(|el| el.attrs(d.doc.attr_pool()).iter().map(crate::dom::qualified).collect::<Vec<_>>().join(" ")).unwrap_or_default();
        Ok(text_value(vm, &text))
    }
    fn dom_ns(0, vm, this, args) { let node = node(vm, this)?; Ok(Value::from_i32(dom().ns_of(node) as i32)) }
    fn dom_create_ns(9, vm, this, args) { let ns = arg(args, 0).as_i32().unwrap_or(0) as u32; let node = with_text(vm, arg(args, 1), |text| dom().create_ns(ns, text)); Ok(wrap(vm, node)) }
    fn dom_create_comment(10, vm, this, args) { let node = with_text(vm, arg(args, 0), |text| dom().doc.create_comment(text)); Ok(wrap(vm, node)) }
    fn dom_create_fragment(10, vm, this, args) { let node = dom().doc.create_node(wave_dom::NodeKind::Document); Ok(wrap(vm, node)) }
    // Finds all matches and returns their number; `dom_found(i)` hands them out.
    fn dom_query_all(28, vm, this, args) {
        let node = node(vm, this)?;
        let found = with_text(vm, arg(args, 0), |text| dom().doc.query_selector_all(node, text)).map_err(|e| type_error(&e))?;
        let n = found.len();
        dom().found = found;
        Ok(Value::from_i32(n as i32))
    }
    fn dom_found(28, vm, this, args) { let node = arg(args, 0).as_i32().and_then(|i| dom().found.get(i as usize).copied()); wrap_opt(vm, node) }
    fn dom_inserted(11, vm, this, args) { let node = if dom().inserted.is_empty() { None } else { Some(dom().inserted.remove(0)) }; wrap_opt(vm, node) }
    fn dom_matches(28, vm, this, args) {
        let node = node(vm, this)?;
        let list = with_text(vm, arg(args, 0), |text| dom().doc.try_parse_selector_list(text)).map_err(|e| type_error(&e))?;
        Ok(if dom().doc.matches_selector_raw(node, &list) { Value::TRUE } else { Value::FALSE })
    }
    fn dom_closest(28, vm, this, args) {
        let node = node(vm, this)?;
        let list = with_text(vm, arg(args, 0), |text| dom().doc.try_parse_selector_list(text)).map_err(|e| type_error(&e))?;
        let found = dom().doc.closest_raw(node, &list);
        wrap_opt(vm, found)
    }
    fn dom_get_inner(29, vm, this, args) { let node = node(vm, this)?; let text = dom().doc.inner_html(node); Ok(text_value(vm, &text)) }
    fn dom_get_outer(29, vm, this, args) { let node = node(vm, this)?; let text = dom().doc.outer_html(node); Ok(text_value(vm, &text)) }
    fn dom_set_inner(15, vm, this, args) {
        let node = node(vm, this)?;
        // Nodes a script may still hold are only detached, not freed.
        while let Some(child) = dom().doc.links(node).and_then(|l| l.first_child()) { dom().doc.detach_node(child); }
        let value = if arg(args, 0).is_null() { String::new() } else { with_text(vm, arg(args, 0), str::to_owned) };
        if !value.is_empty() { dom().doc.set_inner_html(node, &value); }
        Ok(Value::UNDEFINED)
    }
    fn dom_clone(9, vm, this, args) { let node = node(vm, this)?; let copy = dom().clone_node(node, truthy(arg(args, 0))); Ok(wrap(vm, copy)) }
    fn dom_connected(3, vm, this, args) { let node = node(vm, this)?; Ok(if dom().doc.is_in_document(node) { Value::TRUE } else { Value::FALSE }) }
    fn dom_template(4, vm, this, args) { let node = node(vm, this)?; let next = dom().doc.template_contents(node); wrap_opt(vm, next) }
    fn dom_stylesheet(18, vm, this, args) { let node = node(vm, this)?; with_text(vm, arg(args, 0), |text| dom().doc.add_linked_stylesheet(node, text, None)); Ok(Value::UNDEFINED) }
    // Asks the embedder: an operation and an argument, both text. The answer is text or null.
    fn dom_host(0, vm, this, args) {
        let mut text = with_text(vm, arg(args, 0), str::to_owned);
        text.push('\0');
        with_text(vm, arg(args, 1), |t| text.push_str(t));
        Ok(match crate::ask_host(&text) { Some(answer) => text_value(vm, &answer), None => Value::NULL })
    }
    fn dom_hook(0, vm, this, args) {
        let name = with_text(vm, arg(args, 0), str::to_owned);
        vm.native_objects.push(arg(args, 1));
        bridge().hooks.insert(name, arg(args, 1));
        Ok(Value::UNDEFINED)
    }
    fn dom_perf(0, vm, this, args) { Ok(Value::from_f64(crate::perf_now(true))) }
    fn dom_tick(0, vm, this, args) { Ok(Value::from_f64(crate::perf_now(false))) }
    fn dom_url(0, vm, this, args) {
        let text = with_text(vm, arg(args, 0), str::to_owned);
        let base = if arg(args, 1).is_undefined() { None } else { Some(with_text(vm, args[1], str::to_owned)) };
        let part = if arg(args, 2).is_undefined() { None } else { Some((with_text(vm, args[2], str::to_owned), with_text(vm, arg(args, 3), str::to_owned))) };
        Ok(match crate::url_parts(&text, base.as_deref(), part) { Some(text) => text_value(vm, &text), None => Value::NULL })
    }
    fn dom_document(8, vm, this, args) { let root = dom().doc.root(); Ok(wrap(vm, root)) }
    // Bridge set-up: __dom.dom_set_proto(kind or element name, prototype).
    fn dom_set_proto(0, vm, this, args) {
        let proto = arg(args, 1).as_object();
        let kind = with_text(vm, arg(args, 0), str::to_owned);
        let b = bridge();
        match kind.as_str() {
            "#element" => b.element_proto = proto,
            "#text" => b.text_proto = proto,
            "#comment" => b.comment_proto = proto,
            "#document" => b.document_proto = proto,
            "#fragment" => b.fragment_proto = proto,
            "#doctype" => b.doctype_proto = proto,
            "#svg" => b.svg_proto = proto,
            tag => {
                let number = dom().name_id(LocalName::from(tag)) as usize;
                if b.protos.len() <= number { b.protos.resize(number + 1, None); }
                b.protos[number] = proto;
            }
        }
        if let Some(id) = proto { vm.native_objects.push(Value::from_object(id)); }
        Ok(Value::UNDEFINED)
    }
    fn dom_log(0, vm, this, args) { let text = with_text(vm, arg(args, 0), str::to_owned); bridge().log.push(text); Ok(Value::UNDEFINED) }
}
fn truthy(value: Value) -> bool {
    !(value == Value::FALSE || value.is_nullish() || value.as_i32() == Some(0))
}
pub fn is_checkable(node: NodeId) -> bool {
    dom()
        .doc
        .attr(node, &markup5ever::local_name!("type"))
        .is_some_and(|t| t.eq_ignore_ascii_case("checkbox") || t.eq_ignore_ascii_case("radio"))
}

/// Publishes the natives as `__dom`; wind-dom.js puts them on the prototypes.
pub fn install(vm: &mut Vm, host: Host) -> Result<(), JsError> {
    unsafe { BRIDGE = Some(Bridge::default()) };
    let table = vm.alloc_plain_object(SlabClass::Class3, wind::value::ShapeId::EMPTY);
    vm.native_objects.push(table);
    for (text, func) in NATIVES {
        let atom = vm.intern(text);
        let func = vm.register_native(atom, *func);
        wind::vm::set_property(vm, host, table, atom, func, true)?;
    }
    let atom = vm.intern("__dom");
    vm.declare_global(atom, table, true);
    if let Some(global) = vm.global_object {
        wind::vm::set_property(vm, host, Value::from_object(global), atom, table, true)?;
    }
    Ok(())
}
