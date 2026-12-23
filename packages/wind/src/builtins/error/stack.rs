// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Error` stack traces: frames kept from construction, text rendered on the first read.

use core::fmt::Write as _;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::object::{define_accessor, own_entry};
use crate::builtins::{R, arg, err, sval, to_str};
use crate::error::ErrorKind;
use crate::heap::{
    FLAG_ERROR, FLAG_EXOTIC, FLAG_TRACE, ObjHeader, ObjectKind, SlabClass, StackFrame,
    StackTraceData, payload_index,
};
use crate::host::{HostHooks, PropDesc};
use crate::realm::Intrinsics;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, Value};
use crate::vm::{CallFrame, FRAME_IS_CONSTRUCT, Vm, get_property};

mod call_sites;
#[cfg(test)]
mod header_tests;
mod position;

pub(crate) use position::source_offset_at;
pub(crate) use position::SourceTables;

type Frames = SmallVec<[StackFrame; 4]>;

const MAX_STACK_FRAMES: usize = 64;
const DEFAULT_STACK_TRACE_LIMIT: usize = 10;

enum StackLimit {
    Disabled,
    Frames(usize),
}

fn stack_limit(vm: &mut Vm) -> StackLimit {
    let Some(id) = vm.intrinsics.error_ctor else {
        return StackLimit::Disabled;
    };
    let atom = Atom::STACK_TRACE_LIMIT;
    let Some(entry) = own_entry(vm, id, atom) else {
        return StackLimit::Disabled;
    };
    if entry.flags.is_accessor() || !entry.value.is_number() {
        return StackLimit::Disabled;
    }
    let limit = entry.value.as_f64().unwrap_or(f64::NAN);
    if limit.is_nan() || limit <= 0.0 {
        return StackLimit::Frames(0);
    }
    if limit.is_infinite() || limit >= MAX_STACK_FRAMES as f64 {
        return StackLimit::Frames(MAX_STACK_FRAMES);
    }
    StackLimit::Frames(limit.trunc() as usize)
}

fn page_frames(vm: &Vm) -> impl Iterator<Item = &CallFrame> {
    let innermost = vm.frames.iter().rev();
    innermost.filter(|frame| !vm.chunks.is_builtin(frame.chunk))
}

fn kept_frames<'a>(frames: impl Iterator<Item = &'a CallFrame>, limit: usize) -> Frames {
    let kept = frames.take(limit).map(|frame| StackFrame {
        chunk: frame.chunk,
        offset: frame.pc,
        construct: frame.has_flag(FRAME_IS_CONSTRUCT),
        resolved: false,
    });
    kept.collect()
}

fn limited_frames(vm: &Vm, limit: usize) -> Frames {
    kept_frames(page_frames(vm), limit)
}

fn constructor_frames(vm: &Vm, constructor_opt: Value, limit: usize) -> Frames {
    if constructor_opt.is_undefined() {
        return limited_frames(vm, limit);
    }
    let chunk = constructor_opt
        .as_object()
        .and_then(|id| closure_chunk(vm, id));
    let Some(chunk) = chunk else {
        return SmallVec::new();
    };
    let outside = page_frames(vm).skip_while(|frame| frame.chunk != chunk);
    kept_frames(outside.skip(1), limit)
}

fn closure_chunk(vm: &Vm, id: ObjectId) -> Option<ChunkId> {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure {
        return None;
    }
    vm.heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
}

fn free_existing_trace(vm: &mut Vm, id: ObjectId) {
    let header = vm.heap.header(id);
    if header.flags & FLAG_EXOTIC != 0 {
        vm.heap.stack_traces.free_raw(payload_index(&header));
        let mut next = header;
        next.payload = 0;
        next.flags &= !FLAG_EXOTIC;
        vm.heap.set_header(id, &next);
    }
    if header.flags & FLAG_TRACE != 0
        && let Some(slot) = vm.heap.stack_trace_objects.remove(&id)
    {
        vm.heap.stack_traces.free_raw(slot);
        let mut next = vm.heap.header(id);
        next.flags &= !FLAG_TRACE;
        vm.heap.set_header(id, &next);
    }
}

fn store_trace(vm: &mut Vm, id: ObjectId, frames: Option<Frames>, message: Option<StringId>) {
    free_existing_trace(vm, id);
    let Some(frames) = frames else {
        return;
    };
    let slot = vm
        .heap
        .stack_traces
        .alloc_raw(StackTraceData::Frames(frames, message));
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Ordinary && header.flags & FLAG_ERROR != 0 {
        let mut next = header;
        next.payload = u64::from(slot);
        next.flags |= FLAG_EXOTIC;
        vm.heap.set_header(id, &next);
    } else {
        vm.heap.stack_trace_objects.insert(id, slot);
        let mut next = header;
        next.flags |= FLAG_TRACE;
        vm.heap.set_header(id, &next);
    }
}

fn stack_accessors(vm: &Vm) -> Option<(Value, Value)> {
    let get = vm.intrinsics.error_stack_getter?;
    let set = vm.intrinsics.error_stack_setter?;
    Some((Value::from_object(get), Value::from_object(set)))
}

fn install_error_accessor(vm: &mut Vm, id: ObjectId) {
    let Some((get, set)) = stack_accessors(vm) else {
        return;
    };
    let atom = Atom::STACK;
    let _ = define_accessor(vm, id, atom, get, set, false, true);
}

/// Keeps the message that the error `id` is constructed with, because its stack shows that one
/// even after the page has changed the property.
pub(crate) fn set_message(vm: &mut Vm, id: ObjectId, text: StringId) {
    if let Some(slot) = trace_slot(vm, id)
        && let Some(mut trace) = vm.heap.stack_traces.get_raw_mut(slot)
        && let StackTraceData::Frames(_, message) = &mut *trace
    {
        *message = Some(text);
    }
}

/// Marks `id` as an error and keeps the running frames on it. The names and URLs of chunks that
/// a trace mentions outlive their code, so an error nobody inspects costs no text.
pub(crate) fn capture(vm: &mut Vm, id: ObjectId) {
    let mut header = vm.heap.header(id);
    header.flags |= FLAG_ERROR;
    vm.heap.set_header(id, &header);
    let frames = match stack_limit(vm) {
        StackLimit::Disabled => None,
        StackLimit::Frames(limit) => Some(limited_frames(vm, limit)),
    };
    store_trace(vm, id, frames, Some(StringId::EMPTY));
    if !vm.proposals {
        install_error_accessor(vm, id);
    }
}

/// Builds a non-proposals error with its stack accessor, optional message and captured frames
/// in one step. Returns `None` in proposals mode or before handlers are installed.
pub(crate) fn alloc_error(
    vm: &mut Vm,
    proto: ObjectId,
    message: Option<StringId>,
) -> Option<ObjectId> {
    if vm.proposals {
        return None;
    }
    let (get, set) = stack_accessors(vm)?;
    if let Some(text) = message {
        vm.root_temp(Value::from_string(text));
    }
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = Some(proto);
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
    vm.root_temp(Value::from_object(id));
    let mut dict = DictObject::with_capacity(1 + usize::from(message.is_some()));
    let acc = PropertyFlags::CONFIGURABLE.union(PropertyFlags::ACCESSOR);
    dict.insert(Atom::STACK, acc, get, set);
    if let Some(text) = message {
        let hidden = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
        dict.insert(
            Atom::MESSAGE,
            hidden,
            Value::from_string(text),
            Value::UNDEFINED,
        );
    }
    let mut header = vm.heap.header(id);
    header.shape = ShapeId::DICT;
    header.aux = vm.heap.dicts.alloc_raw(dict);
    header.flags |= FLAG_ERROR;
    if let StackLimit::Frames(limit) = stack_limit(vm) {
        let frames = limited_frames(vm, limit);
        let text = Some(message.unwrap_or(StringId::EMPTY));
        let slot = vm
            .heap
            .stack_traces
            .alloc_raw(StackTraceData::Frames(frames, text));
        header.payload = u64::from(slot);
        header.flags |= FLAG_EXOTIC;
    }
    vm.heap.set_header(id, &header);
    Some(id)
}

fn store_override(vm: &mut Vm, id: ObjectId, value: Value) {
    let header = vm.heap.header(id);
    if header.flags & FLAG_EXOTIC != 0 {
        let slot = payload_index(&header);
        if let Some(mut trace) = vm.heap.stack_traces.get_raw_mut(slot) {
            *trace = StackTraceData::Override(value);
            return;
        }
    }
    if header.flags & FLAG_TRACE != 0
        && let Some(&slot) = vm.heap.stack_trace_objects.get(&id)
        && let Some(mut trace) = vm.heap.stack_traces.get_raw_mut(slot)
    {
        *trace = StackTraceData::Override(value);
        return;
    }
    let slot = vm
        .heap
        .stack_traces
        .alloc_raw(StackTraceData::Override(value));
    if header.kind == ObjectKind::Ordinary && header.flags & FLAG_ERROR != 0 {
        let mut next = header;
        next.payload = u64::from(slot);
        next.flags |= FLAG_EXOTIC;
        vm.heap.set_header(id, &next);
    } else {
        vm.heap.stack_trace_objects.insert(id, slot);
        let mut next = header;
        next.flags |= FLAG_TRACE;
        vm.heap.set_header(id, &next);
    }
}

pub(crate) fn stack_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, "get stack requires an object"));
    };
    if vm.proposals && !crate::builtins::error::is_error_object(vm, id) {
        return Ok(Value::UNDEFINED);
    }
    read(vm, host, id)
}

pub(crate) fn stack_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, "set stack requires an object"));
    };
    let value = arg(args, 0);
    let stack_atom = vm.atoms.intern("stack");
    if vm.proposals {
        if !value.is_string() {
            return Err(err(ErrorKind::TypeError, "set stack requires a string"));
        }
        if vm.intrinsics.error_proto == Some(id) {
            return Err(err(
                ErrorKind::TypeError,
                "cannot set stack on Error.prototype",
            ));
        }
        let stack_value = sval(vm, "stack");
        vm.root_temp(stack_value);
        let desc = crate::vm::get_own_property_desc(vm, host, this, stack_value)?;
        if let Some(own) = desc {
            let accessor = own.get.is_some() || own.set.is_some();
            if accessor
                && !own
                    .set
                    .is_some_and(|setter| crate::builtins::object::is_callable(vm, setter))
            {
                return Err(err(ErrorKind::TypeError, "stack has no setter"));
            }
            if !crate::builtins::reflect::object_set(vm, host, this, stack_atom, value, this)? {
                return Err(err(ErrorKind::TypeError, "cannot set stack"));
            }
        } else {
            let prop = PropDesc::data(value, true, true, true);
            if !crate::builtins::reflect::object_define_own(vm, host, this, stack_atom, &prop)? {
                return Err(err(ErrorKind::TypeError, "cannot define stack"));
            }
        }
        return Ok(Value::UNDEFINED);
    }
    let stack_value = sval(vm, "stack");
    vm.root_temp(stack_value);
    let desc = crate::vm::get_own_property_desc(vm, host, this, stack_value)?;
    if let Some(own) = desc {
        if own.get.is_some() || own.set.is_some() {
            if !own
                .set
                .is_some_and(|setter| crate::builtins::object::is_callable(vm, setter))
            {
                return Err(err(ErrorKind::TypeError, "stack has no setter"));
            }
            if own.set.and_then(Value::as_object) == vm.intrinsics.error_stack_setter {
                store_override(vm, id, value);
                return Ok(Value::UNDEFINED);
            }
            if let Some(setter) = own.set {
                vm.call_value(setter, this, &[value], host)?;
            }
            return Ok(Value::UNDEFINED);
        }
        if !crate::builtins::reflect::object_set(vm, host, this, stack_atom, value, this)? {
            return Err(err(ErrorKind::TypeError, "cannot set stack"));
        }
    } else {
        let prop = PropDesc::data(value, true, true, true);
        if !crate::builtins::reflect::object_define_own(vm, host, this, stack_atom, &prop)? {
            return Err(err(ErrorKind::TypeError, "cannot define stack"));
        }
    }
    Ok(Value::UNDEFINED)
}

fn capture_stack_trace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = arg(args, 0).as_object() else {
        return Err(err(ErrorKind::TypeError, "invalid_argument"));
    };
    let Some((get, set)) = stack_accessors(vm) else {
        return Err(err(ErrorKind::InternalError, "stack accessors missing"));
    };
    let atom = vm.atoms.intern("stack");
    let desc = PropDesc::accessor(get, set, false, true);
    let target = Value::from_object(id);
    vm.root_temp(target);
    if !crate::builtins::reflect::object_define_own(vm, host, target, atom, &desc)? {
        return Err(err(
            ErrorKind::TypeError,
            "Cannot define property stack, object is not extensible",
        ));
    }
    let constructor_opt = arg(args, 1);
    let frames = match stack_limit(vm) {
        StackLimit::Disabled => None,
        StackLimit::Frames(limit) => Some(constructor_frames(vm, constructor_opt, limit)),
    };
    let message = match trace_of(vm, id) {
        Some(&StackTraceData::Frames(_, message)) => message,
        _ => None,
    };
    store_trace(vm, id, frames, message);
    Ok(Value::UNDEFINED)
}

/// Installs the shared stack accessors, `Error.captureStackTrace`, and `Error.stackTraceLimit`.
pub(crate) fn install_handlers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    error_ctor: Value,
    error_proto: ObjectId,
    intrinsics: &mut Intrinsics,
) {
    let stack_atom = vm.atoms.intern("stack");
    let getter = vm.register_native(stack_atom, stack_getter);
    let setter = vm.register_native(stack_atom, stack_setter);
    if vm.proposals {
        crate::builtins::object::set_function_meta(vm, getter, "get stack", 0);
        crate::builtins::object::set_function_meta(vm, setter, "set stack", 1);
    } else {
        crate::builtins::object::set_function_meta(vm, getter, "", 0);
        crate::builtins::object::set_function_meta(vm, setter, "", 1);
    }
    vm.root_temp(getter);
    vm.root_temp(setter);
    intrinsics.error_stack_getter = getter.as_object();
    intrinsics.error_stack_setter = setter.as_object();
    if vm.proposals {
        let _ = define_accessor(vm, error_proto, stack_atom, getter, setter, false, true);
    }
    let Some(ctor_id) = error_ctor.as_object() else {
        return;
    };
    let capture_atom = vm.atoms.intern("captureStackTrace");
    let capture_fn = vm.register_native(capture_atom, capture_stack_trace);
    crate::builtins::object::set_function_meta(vm, capture_fn, "captureStackTrace", 2);
    let mutable =
        crate::shape::PropertyFlags::WRITABLE.union(crate::shape::PropertyFlags::CONFIGURABLE);
    let _ = crate::builtins::object::define_data(vm, ctor_id, capture_atom, capture_fn, mutable);
    let _ = host;
}

pub(crate) const fn default_stack_trace_limit() -> i32 {
    DEFAULT_STACK_TRACE_LIMIT as i32
}

/// Returns the stack text of error `id`, fixing it on the first read. The header is read then
/// and not at construction, so a name assigned by a subclass constructor still leads it.
pub(super) fn read(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> R<Value> {
    match trace_of(vm, id) {
        None => return Ok(Value::UNDEFINED),
        Some(&StackTraceData::Text(text)) => return Ok(Value::from_string(text)),
        Some(&StackTraceData::Override(value)) => return Ok(value),
        Some(StackTraceData::Frames(..)) => {}
    }
    let error = Value::from_object(id);
    let name = header_part(vm, host, error, "name", "Error")?;
    let constructed = match trace_of(vm, id) {
        Some(&StackTraceData::Frames(_, message)) => message,
        _ => None,
    };
    let message = match constructed {
        Some(text) => vm.heap.strings.name_text(text),
        None => header_part(vm, host, error, "message", "")?,
    };
    let frames = match trace_of(vm, id) {
        Some(StackTraceData::Frames(frames, _)) => frames.clone(),
        Some(&StackTraceData::Text(text)) => return Ok(Value::from_string(text)),
        Some(&StackTraceData::Override(value)) => return Ok(value),
        None => return Ok(Value::UNDEFINED),
    };
    // The hook below can run code of the page, and a collection may then free what the frames
    // refer to, because nothing but the trace keeps that.
    let rows: Vec<FrameInfo> = frame_infos(vm, &frames);
    let with_frames = name != "SuppressedError";
    let mut text = name;
    if !message.is_empty() {
        if !text.is_empty() {
            text.push_str(": ");
        }
        text.push_str(&message);
    }
    if with_frames {
        append_frames(&rows, &mut text);
    }
    let value = if text.is_ascii() {
        sval(vm, &text)
    } else {
        Value::from_string(vm.heap.strings.intern_name(&text))
    };
    if let Some(slot) = trace_slot(vm, id)
        && let Some(mut trace) = vm.heap.stack_traces.get_raw_mut(slot)
        && let Some(text) = value.as_string()
    {
        *trace = StackTraceData::Text(text);
    }
    if vm.proposals {
        return Ok(value);
    }
    let Some(result) = call_sites::prepare(vm, host, error, rows)? else {
        return Ok(value);
    };
    store_override(vm, id, result);
    Ok(result)
}

fn trace_slot(vm: &Vm, id: ObjectId) -> Option<u32> {
    let header = vm.heap.header(id);
    if header.flags & FLAG_TRACE != 0 {
        return vm.heap.stack_trace_objects.get(&id).copied();
    }
    (header.flags & FLAG_EXOTIC != 0).then(|| payload_index(&header))
}

fn trace_of(vm: &Vm, id: ObjectId) -> Option<&StackTraceData> {
    vm.heap.stack_traces.get_raw(trace_slot(vm, id)?)
}

fn header_part(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    error: Value,
    key: &str,
    missing: &str,
) -> R<String> {
    let atom = vm.atoms.intern(key);
    let value = get_property(vm, host, error, atom)?;
    if value.is_undefined() {
        return Ok(missing.to_owned());
    }
    let id = to_str(vm, host, value)?;
    Ok(vm.heap.strings.name_text(id))
}

/// One frame's name, URL, position and constructor mark, shared by stack text and call sites.
struct FrameInfo {
    name: Option<String>,
    url: Option<std::sync::Arc<str>>,
    line: usize,
    column: usize,
    construct: bool,
    offset: u32,
}

fn frame_infos(vm: &mut Vm, frames: &[StackFrame]) -> Vec<FrameInfo> {
    let mut tables = core::mem::take(&mut vm.source_tables);
    let infos = frames
        .iter()
        .filter_map(|frame| frame_info(vm, &mut tables, frame))
        .collect();
    vm.source_tables = tables;
    infos
}

fn frame_info(vm: &mut Vm, tables: &mut SourceTables, frame: &StackFrame) -> Option<FrameInfo> {
    if !frame.resolved {
        let _ = vm.load_chunk(frame.chunk);
    }
    let chunk = vm.chunks.get(frame.chunk)?;
    let name = vm.atoms.resolve(chunk.name()).unwrap_or("");
    let named = !matches!(name, "" | "script" | "module");
    let offset = if frame.resolved {
        frame.offset
    } else {
        position::source_offset_at(&vm.chunks, frame.chunk, frame.offset)
    };
    let table = chunk.text.as_ref().map(|(source, _)| tables.of(source));
    let own_url = table.and_then(|table| table.own_url.clone());
    let (line, column) = table.map_or((1, 1), |table| table.locate(offset));
    Some(FrameInfo {
        name: named.then(|| name.to_owned()),
        url: own_url.or_else(|| chunk.source_url.clone()),
        line,
        column,
        construct: frame.construct,
        offset,
    })
}

/// Writes the frames as V8 does, because pages and error reporters parse this text.
fn append_frames(frames: &[FrameInfo], text: &mut String) {
    for frame in frames {
        let url = frame.url.as_deref().unwrap_or("<anonymous>");
        text.push_str("\n    at ");
        if let Some(name) = &frame.name {
            text.push_str(if frame.construct { "new " } else { "" });
            text.push_str(name);
            text.push_str(" (");
        }
        let _ = write!(text, "{url}:{}:{}", frame.line, frame.column);
        if frame.name.is_some() {
            text.push(')');
        }
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;

    use crate::Engine;
    use crate::compiler::evict_chunk;
    use crate::host::CodeStore;
    use crate::value::ChunkId;

    /// Runs `setup` as its own job, so its frames are gone once `read` evaluates.
    /// A stack rendered from live frames would then only name `<main>`.
    fn after(setup: &str, read: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        let source = format!("var saved; {setup}");
        run(&mut engine, &source);
        names_only(&run(&mut engine, read))
    }

    /// Leaves the positions out, which `positions_match_v8` checks.
    fn names_only(text: &str) -> String {
        let lines = text.lines().map(|line| {
            if line.starts_with("    at <anonymous>:") {
                return "    at <main>";
            }
            line.split_once(" (<anonymous>:")
                .map_or(line, |(name, _)| name)
        });
        lines.collect::<Vec<_>>().join("\n")
    }

    fn run(engine: &mut Engine, source: &str) -> String {
        engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn assert_frames(text: &str, header: &str, expected: &[&str]) {
        let mut lines = text.split("\n    at ");
        assert_eq!(lines.next(), Some(header), "{text}");
        let frames: Vec<&str> = lines.collect();
        assert_eq!(frames.first(), expected.first(), "{text}");
        let mut rest = frames.iter();
        for name in expected {
            assert!(rest.any(|frame| frame == name), "{name} in order: {text}");
        }
    }

    fn assert_saved(setup: &str, header: &str, expected: &[&str]) {
        assert_frames(&after(setup, "saved.stack"), header, expected);
    }

    #[test]
    fn returned_and_caught_errors_keep_their_frames() {
        let source = "function innerFunction() { return new Error('m') } \
                      function o() { return innerFunction() } o().stack";
        let text = crate::eval_fresh(source).expect("returned");
        assert_eq!(
            names_only(&text),
            "Error: m\n    at innerFunction\n    at o\n    at <main>"
        );
        let thrown = "function a() { throw new RangeError('deep') } function b() { a() } \
                      function c() { b() } \
                      function d() { try { c() } catch (e) { saved = e } } d()";
        let names = ["a", "b", "c", "d", "<main>"];
        assert_saved(thrown, "RangeError: deep", &names);
        let method = "const obj = { m: function method() { return new Error('m') } }; \
                      saved = obj.m()";
        assert_saved(method, "Error: m", &["method", "<main>"]);
        let bare = "function plain() { return Error('m') } saved = plain()";
        assert_saved(bare, "Error: m", &["plain", "<main>"]);
        let many = "function agg() { return new AggregateError([1], 'm') } saved = agg()";
        assert_saved(many, "AggregateError: m", &["agg", "<main>"]);
    }

    #[test]
    fn engine_errors_keep_their_frames() {
        for (body, kind) in [
            ("null.x", "TypeError"),
            ("undefined.y = 1", "TypeError"),
            ("var u; u()", "TypeError"),
            ("missingName", "ReferenceError"),
            ("const c = 1; c = 2", "TypeError"),
            ("t; let t = 1", "ReferenceError"),
            ("JSON.parse('{')", "SyntaxError"),
            ("new Array(-1)", "RangeError"),
            ("Object.defineProperty(1, 'x', {})", "TypeError"),
            ("try { null.x } finally { saved = 1 }", "TypeError"),
        ] {
            let setup = format!(
                "function inner() {{ {body} }} function outer() {{ inner() }} \
                 try {{ outer() }} catch (e) {{ saved = e }}"
            );
            let header = after(&setup, "String(saved)");
            assert!(header.starts_with(kind), "{body}: {header}");
            let text = after(&setup, "saved.stack");
            assert_frames(&text, &header, &["inner", "outer", "<main>"]);
        }
        let callback = "function each() { [1].map(function cb() { null.x }) } \
                        try { each() } catch (e) { saved = e }";
        let text = after(callback, "saved.stack.replace(/^[^]*?\\n/, 'E\\n')");
        assert_frames(&text, "E", &["cb", "each", "<main>"]);
    }

    #[test]
    fn subclasses_keep_their_frames_and_read_name_on_first_read() {
        let default = "class Plain extends Error {} \
                       function make() { return new Plain('m') } saved = make()";
        assert_saved(default, "Error: m", &["make", "<main>"]);
        let explicit = "class Named extends TypeError { constructor(m) { super(m); \
                        this.name = 'Named' } } function make() { return new Named('m') } \
                        saved = make()";
        let text = after(explicit, "saved.stack");
        assert!(text.starts_with("Named: m\n    at "), "{text}");
        assert!(text.ends_with("\n    at make\n    at <main>"), "{text}");
        let proto = "class Proto extends Error { get name() { return 'Getter' } } \
                     function make() { return new Proto('m') } saved = make()";
        assert_saved(proto, "Getter: m", &["make", "<main>"]);
        let legacy = "function Old(m) { saved = Error.call(this, m) } \
                      Old.prototype = Object.create(Error.prototype); \
                      function make() { return new Old('m') } make()";
        assert_saved(legacy, "Error: m", &["new Old", "make", "<main>"]);
        let reflect = "function make() { return Reflect.construct(Error, ['m'], RangeError) } \
                       saved = make()";
        assert_saved(reflect, "RangeError: m", &["make", "<main>"]);
    }

    #[test]
    fn generators_async_functions_and_jobs_keep_their_frames() {
        let generator = "function* gen() { yield 1; yield new Error('g') } \
                         function drain() { var it = gen(); it.next(); return it.next().value } \
                         saved = drain()";
        assert_saved(generator, "Error: g", &["gen", "drain", "<main>"]);
        let eager = "async function load() { throw new Error('a') } \
                     function start() { load().catch(function (e) { saved = e }) } start()";
        assert_saved(eager, "Error: a", &["load", "start", "<main>"]);
        let resumed = "async function late() { await 1; null.x } \
                       late().catch(function (e) { saved = e })";
        let read = "saved.name + saved.stack.slice(saved.stack.indexOf('\\n'))";
        let text = after(resumed, read);
        assert_eq!(text, "TypeError\n    at late");
        let job = "Promise.resolve().then(function job() { saved = new Error('j') })";
        assert_eq!(after(job, "saved.stack"), "Error: j\n    at job");
        let native = "Promise.resolve('{').then(JSON.parse).catch(function (e) { saved = e })";
        let text = after(native, "saved.stack");
        assert!(text.starts_with("SyntaxError: "), "{text}");
    }

    #[test]
    fn evaluated_code_keeps_its_frames() {
        let direct = "function viaEval() { return eval(\"new Error('e')\") } saved = viaEval()";
        let text = after(direct, "saved.stack");
        assert_eq!(text, "Error: e\n    at eval\n    at viaEval\n    at <main>");
        let nested = "var code = \"(function named() { return Error('e') })()\"; \
                      function viaEval() { return eval(code) } saved = viaEval()";
        assert_saved(nested, "Error: e", &["named", "viaEval", "<main>"]);
        let dynamic = "var made = new Function(\"return new Error('f')\"); \
                       function callMade() { return made() } saved = callMade()";
        let text = after(dynamic, "saved.stack");
        assert!(text.contains("\n    at callMade\n    at <main>"), "{text}");
    }

    #[test]
    fn stack_stays_hidden_settable_and_fixed_after_the_first_read() {
        let caught = "try { null.x } catch (e) { saved = e }";
        for make in ["saved = new Error('m')", caught] {
            let hidden = "Object.keys(saved).length + '|' + JSON.stringify(saved) + '|' + \
                          ('stack' in saved) + '|' + typeof saved.stack + '|' + \
                          Error.isError(saved)";
            assert_eq!(after(make, hidden), "0|{}|true|string|true", "{make}");
            let replaced = "saved.stack = 'mine'; saved.stack";
            assert_eq!(after(make, replaced), "mine", "{make}");
            let renamed = "var made = saved.message; saved.name = 'ConfigError'; \
                           saved.message = 'n'; \
                           saved.stack.split('\\n')[0] === 'ConfigError: ' + made";
            assert_eq!(after(make, renamed), "true", "{make}");
        }
        let fixed = "var first = saved.stack; saved.message = 'later'; saved.stack === first";
        assert_eq!(after("saved = new Error('m')", fixed), "true");
        let throwing = "Object.defineProperty(saved, 'name', { configurable: true, \
                        get() { throw 7 } }); var seen; try { saved.stack } catch (e) { seen = e } \
                        delete saved.name; seen + saved.stack.split('\\n')[0]";
        assert_eq!(after("saved = new Error('m')", throwing), "7Error: m");
        let nested = "class Nested extends Error { get name() { \
                      if (!this.seen) { this.seen = 1; this.stack } return 'Nested' } } \
                      function make() { return new Nested('m') } saved = make()";
        assert_saved(nested, "Nested: m", &["make", "<main>"]);
    }

    /// The positions of the first frames, as d8 15.9 reports them for the same source.
    #[test]
    fn positions_match_v8() {
        let rows = [
            ("  a.b.c", "1:3"),
            ("var a={};  a['b'].c", "1:19"),
            ("var a={};  a.b.c()", "1:16"),
            ("var a={};  a.b().c", "1:14"),
            ("var a={};  a . b ( )", "1:16"),
            ("var a={};  a?.b()", "1:15"),
            ("var a={};  a.f`x`", "1:14"),
            ("  zz()", "1:3"),
            ("var a={};  new a.b(1)", "1:12"),
            ("  throw   new Error('x')", "1:11"),
            ("var a={b:{}};\n\n   a\n .b\n   .c()", "5:5"),
            ("var e;\r\n 'é😀'; null.x", "2:14"),
            ("'\u{2028}'; null.x", "2:9"),
            ("function g(){throw new Error('g')}  g()", "1:20 1:37"),
            ("var o={get g(){throw new Error('g')}};  o.g", "1:22 1:43"),
            ("  [1].map(()=>{throw new Error('m')})", "1:22 1:7"),
            (
                "class A{constructor(){throw new Error('g')}};  new A",
                "1:29 1:48",
            ),
            (
                "var o={valueOf(){throw new Error('v')}};  1 + o",
                "1:24 1:43",
            ),
            (
                "function f(){ return [2,1].sort(() => null.x) }; f()",
                "1:44 1:28 1:50",
            ),
        ];
        for (source, expected) in rows {
            let mut engine = Engine::new().expect("engine");
            let vm = &mut engine.realm_mut().vm;
            let error = vm.eval_source(source, &mut crate::DefaultHost);
            let error = error.expect_err(source);
            let value = crate::vm::caught_value(vm, &error);
            let id = value.as_object().expect("error object");
            let stack = super::read(vm, &mut crate::DefaultHost, id).expect("stack");
            let text = crate::builtins::to_text(vm, &mut crate::DefaultHost, stack).expect("text");
            let positions = text.split("<anonymous>:").skip(1);
            let found: Vec<&str> = positions
                .map(|part| part.split(['\n', ')']).next().unwrap_or(""))
                .collect();
            assert_eq!(found.join(" "), expected, "{source}: {text}");
        }
    }

    #[test]
    fn urls_of_unwound_frames_still_appear() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        let mut host = crate::DefaultHost;
        let script = "function inner() { return new Error('boom') } var saved = inner();";
        let url = Some("https://example.test/app.js");
        let vm = &mut realm.vm;
        vm.eval_source_named(&mut host, script, url).expect("setup");
        let value = vm.eval_source(" saved.stack", &mut host).expect("read");
        let text = crate::builtins::to_text(vm, &mut host, value).expect("text");
        assert_eq!(
            text,
            "Error: boom\n    at inner (https://example.test/app.js:1:27)\
             \n    at https://example.test/app.js:1:59"
        );
    }

    #[derive(Default)]
    struct MemStore(RefCell<Vec<Vec<u8>>>);

    impl CodeStore for MemStore {
        fn min_bytes(&self) -> usize {
            1
        }

        fn put(&self, bytes: &[u8]) -> Option<u32> {
            let mut entries = self.0.borrow_mut();
            entries.push(bytes.to_vec());
            Some(entries.len() as u32)
        }

        fn read(&self, _key: u32, _offset: usize, _len: usize, _out: &mut Vec<u8>) -> bool {
            false
        }

        fn release(&self, _key: u32, _len: usize) {}
    }

    #[test]
    fn frames_outlive_chunk_eviction_atom_reclaim_and_collection() {
        let mut engine = Engine::new().expect("engine");
        let setup = "var saved = (function evictedOuter() { \
                     return (function evictedInner() { return new Error('m') })() })(); 0";
        run(&mut engine, setup);
        let vm = &mut engine.realm_mut().vm;
        let store = MemStore::default();
        let last = vm.chunks.len() as u32;
        for raw in last - 2..=last {
            let id = ChunkId(core::num::NonZeroU32::new(raw).expect("chunk"));
            assert!(evict_chunk(&mut vm.chunks, &vm.frames, id, &store).expect("evict"));
        }
        vm.reclaim_atoms(0);
        vm.collect_garbage(&mut crate::DefaultHost);
        let text = names_only(&run(&mut engine, "saved.stack"));
        let names = ["evictedInner", "evictedOuter", "<main>"];
        assert_frames(&text, "Error: m", &names);
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut crate::DefaultHost);
        assert_eq!(names_only(&run(&mut engine, "saved.stack")), text);
    }

    /// The code is gone when the trace is read, and other code has its number by then. The hook
    /// is found by a getter, so even that can happen in between.
    #[test]
    fn frames_name_the_right_place_after_their_code_was_freed() {
        let mut engine = Engine::new().expect("engine");
        run(
            &mut engine,
            "var saved, other; eval(`\n\n function gone() { saved = new Error('m') }; gone()`); 0",
        );
        let first = "saved.stack.split('\\n').slice(1, 3).join()";
        let fill = "for (let i = 0; i < 50; i++) (0, eval)('(function other() {})()'); 0";
        let collect = |engine: &mut Engine| {
            let vm = &mut engine.realm_mut().vm;
            vm.collect_garbage(&mut crate::DefaultHost).chunks_freed
        };
        assert!(collect(&mut engine) > 0);
        run(&mut engine, fill);
        collect(&mut engine);
        let text = run(&mut engine, first);
        let expected = "    at gone (<anonymous>:3:28),    at eval (<anonymous>:3:46)";
        assert_eq!(text, expected);
    }

    #[test]
    fn a_foreign_payload_is_never_taken_for_a_trace() {
        let source = "var saved = new Error('kept'); saved.stack; \
                      var t = new Temporal.PlainTime(1, 2); \
                      Object.setPrototypeOf(t, Error.prototype); \
                      var made = Error.call(t, 'x'); \
                      Object.setPrototypeOf(t, Temporal.PlainTime.prototype); \
                      [made === t, t.hour, saved.stack.split('\\n')[0]].join('|')";
        let text = crate::eval_fresh(source).expect("foreign payload");
        assert_eq!(text, "false|1|Error: kept");
    }

    #[test]
    fn dead_errors_release_their_traces() {
        let mut engine = Engine::new().expect("engine");
        let live = |engine: &mut Engine| {
            let vm = &mut engine.realm_mut().vm;
            vm.collect_garbage(&mut crate::DefaultHost);
            vm.heap.stack_traces.live_len()
        };
        let before = live(&mut engine);
        let churn = "var saved = new Error('kept'); for (var i = 0; i < 100; i++) { \
                     new Error(i).stack; Error.call(saved, 'again'); \
                     try { null.x } catch (e) { e.message } } saved.stack; i";
        assert_eq!(run(&mut engine, churn), "100");
        assert_eq!(live(&mut engine), before + 1);
    }

    #[test]
    fn stack_is_an_own_lazy_accessor_limited_by_stack_trace_limit() {
        let shape = "var e = new Error('x'); var d = Object.getOwnPropertyDescriptor(e, 'stack'); \
                     [Object.getOwnPropertyNames(e).join(','), typeof d.get, d.get.name, d.get.length, \
                      d.set.name, d.set.length, d.writable, d.enumerable, d.configurable, \
                      Object.hasOwn(Error.prototype, 'stack'), \
                      Object.hasOwn(Error.prototype, Symbol.toStringTag), \
                      Object.prototype.toString.call(e), \
                      Object.prototype.toString.call(Error.prototype), \
                      String(Error.stackTraceLimit), Error.captureStackTrace.name, \
                      Error.captureStackTrace.length].join('|')";
        assert_eq!(
            crate::eval_fresh(shape).expect("shape"),
            "stack,message|function||0||1||false|true|false|false|[object Error]|[object Object]|10|captureStackTrace|2"
        );
        let limited = "Error.stackTraceLimit = 3; \
                       function deep(n) { return n ? deep(n - 1) : new Error('d') } \
                       [deep(30).stack.split('\\n').length - 1, \
                        (Error.stackTraceLimit = 0, new Error('z').stack), \
                        (Error.stackTraceLimit = undefined, typeof new Error('z').stack), \
                        (Error.stackTraceLimit = 10, 'ok')].join('|')";
        assert_eq!(
            crate::eval_fresh(limited).expect("limit"),
            "3|Error: z|undefined|ok"
        );
        let replaced = "var e = new Error('x'); e.stack = 42; e.stack";
        assert_eq!(crate::eval_fresh(replaced).expect("override"), "42");
        let captured = "var o = {}; Error.captureStackTrace(o); \
                        [Object.getOwnPropertyNames(o).join(','), typeof o.stack, \
                         Object.prototype.toString.call(o), Error.isError(o)].join('|')";
        assert_eq!(
            crate::eval_fresh(captured).expect("capture"),
            "stack|string|[object Object]|false"
        );
        let frozen = "try { Error.captureStackTrace(Object.freeze({})); 'none' } \
                      catch (e) { e.name }";
        assert_eq!(crate::eval_fresh(frozen).expect("frozen"), "TypeError");
        let invalid = "try { Error.captureStackTrace(5); 'none' } catch (e) { e.name }";
        assert_eq!(crate::eval_fresh(invalid).expect("invalid"), "TypeError");
    }

    #[test]
    fn deep_stacks_keep_the_innermost_frames() {
        let recurse = "Error.stackTraceLimit = Infinity; \
                       function leaf() { return new Error('m') } \
                       function down(n) { return n ? down(n - 1) : leaf() } saved = down(300)";
        let count = "saved.stack.split('\\n').length - 1 + saved.stack.slice(8, 32)";
        assert_eq!(after(recurse, count), "64\n    at leaf (<anonymous");
        let overflow = "Error.stackTraceLimit = Infinity; function forever() { forever() } \
                        try { forever() } catch (e) { saved = e }";
        let read = "saved.name + '|' + (saved.stack.split('\\n    at forever').length - 1)";
        assert_eq!(after(overflow, read), "RangeError|64");
    }
}
