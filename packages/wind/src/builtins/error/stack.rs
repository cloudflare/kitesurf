// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Error` stack traces: frames kept from construction, text rendered on the first read.

use core::fmt::Write as _;
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::object::{define_accessor, own_entry};
use crate::builtins::{R, arg, err, sval, with_roots};
use crate::error::ErrorKind;
use crate::heap::{
    FLAG_ERROR, FLAG_EXOTIC, FLAG_TRACE, ObjHeader, ObjectKind, StackFrame, StackTraceData,
    payload_index,
};
use crate::host::{HostHooks, PropDesc};
use crate::platform::math;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{CallFrame, FRAME_IS_CONSTRUCT, Vm};

mod call_sites;
mod format;
#[cfg(test)]
mod header_tests;
mod position;

pub(crate) use position::source_offset_at;
pub(crate) use position::SourceTables;

type Frames = SmallVec<[StackFrame; 4]>;

const MAX_STACK_FRAMES: usize = 64;
const DEFAULT_STACK_TRACE_LIMIT: usize = 10;

/// The frame limit when stack capture is enabled, or `None` when it is off.
fn stack_limit(vm: &Vm) -> Option<usize> {
    let id = vm.intrinsics.error_ctor?;
    let header = vm.heap.header(id);
    let value = if Some(header.shape) == vm.intrinsics.error_ctor_shape {
        crate::vm::property::read_own_slot(vm, id, header, vm.intrinsics.error_stack_limit_offset)
    } else {
        let entry = own_entry(vm, id, Atom::STACK_TRACE_LIMIT)?;
        if entry.flags.is_accessor() {
            return None;
        }
        entry.value
    };
    if let Some(n) = value.as_i32() {
        return Some(if n <= 0 {
            0
        } else {
            (n as usize).min(MAX_STACK_FRAMES)
        });
    }
    if !value.is_number() {
        return None;
    }
    let limit = value.as_f64().unwrap_or(f64::NAN);
    if limit.is_nan() || limit <= 0.0 {
        return Some(0);
    }
    if limit.is_infinite() || limit >= MAX_STACK_FRAMES as f64 {
        return Some(MAX_STACK_FRAMES);
    }
    Some(math::trunc(limit) as usize)
}

fn page_frames(vm: &Vm) -> impl Iterator<Item = &CallFrame> {
    let innermost = vm.frames.iter().rev();
    innermost.filter(|frame| !vm.chunks.is_builtin(frame.chunk()))
}

fn kept_frames<'a>(frames: impl Iterator<Item = &'a CallFrame>, limit: usize) -> Frames {
    let kept = frames.take(limit).map(|frame| StackFrame {
        chunk: frame.chunk(),
        offset: frame.pc(),
        construct: frame.has_flag(FRAME_IS_CONSTRUCT),
        resolved: false,
    });
    kept.collect()
}

fn limited_frames(vm: &Vm, limit: usize) -> Frames {
    kept_frames(page_frames(vm), limit)
}

#[optimize(size)]
fn constructor_frames(vm: &Vm, constructor_opt: Value, limit: usize) -> Frames {
    if constructor_opt.is_undefined() {
        return limited_frames(vm, limit);
    }
    let chunk = constructor_opt
        .as_object()
        .and_then(|id| crate::builtins::function::closure_chunk_of(vm, id));
    let Some(chunk) = chunk else {
        return SmallVec::new();
    };
    let outside = page_frames(vm).skip_while(|frame| frame.chunk() != chunk);
    kept_frames(outside.skip(1), limit)
}

/// Returns whether `header` carries the unforgeable `[[ErrorData]]` brand.
#[inline(always)]
pub(crate) fn is_error_header(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Ordinary && header.flags & FLAG_ERROR != 0
}

/// Returns the inline `stack_traces` slot only for genuine Error headers with `FLAG_EXOTIC`.
#[inline(always)]
pub(crate) fn error_trace_slot(header: &ObjHeader) -> Option<u32> {
    (is_error_header(header) && header.flags & FLAG_EXOTIC != 0).then(|| payload_index(header))
}

#[inline(always)]
fn set_error_trace_slot(header: &mut ObjHeader, slot: u32) {
    debug_assert!(is_error_header(header));
    header.payload = u64::from(slot);
    header.flags |= FLAG_EXOTIC;
}

#[inline(always)]
fn clear_error_trace_slot(header: &mut ObjHeader) -> Option<u32> {
    let slot = error_trace_slot(header)?;
    header.payload = 0;
    header.flags &= !FLAG_EXOTIC;
    Some(slot)
}

#[optimize(size)]
fn free_existing_trace(vm: &mut Vm, id: ObjectId) {
    let mut next = vm.heap.header(id);
    let inline_slot = clear_error_trace_slot(&mut next);
    let traced = next.flags & FLAG_TRACE != 0;
    if inline_slot.is_none() && !traced {
        return;
    }
    if let Some(slot) = inline_slot {
        vm.heap.stack_traces.free_raw(slot);
    }
    if traced {
        if let Some(slot) = vm.heap.stack_trace_objects.remove(&id) {
            vm.heap.stack_traces.free_raw(slot);
        }
        next.flags &= !FLAG_TRACE;
    }
    vm.heap.set_header(id, &next);
}

#[optimize(size)]
fn attach_trace(vm: &mut Vm, id: ObjectId, slot: u32) {
    let mut next = vm.heap.header(id);
    if is_error_header(&next) {
        set_error_trace_slot(&mut next, slot);
    } else {
        vm.heap.stack_trace_objects.insert(id, slot);
        next.flags |= FLAG_TRACE;
    }
    vm.heap.set_header(id, &next);
}

#[optimize(size)]
fn store_trace(vm: &mut Vm, id: ObjectId, frames: Option<Frames>, message: Option<StringId>) {
    free_existing_trace(vm, id);
    let Some(frames) = frames else {
        return;
    };
    let slot = vm
        .heap
        .stack_traces
        .alloc_raw(StackTraceData::Frames(frames, message));
    attach_trace(vm, id, slot);
}

fn stack_accessors(vm: &Vm) -> Option<(Value, Value)> {
    let get = vm.intrinsics.error_stack_getter?;
    let set = vm.intrinsics.error_stack_setter?;
    Some((Value::from_object(get), Value::from_object(set)))
}

#[optimize(size)]
fn install_error_accessor(vm: &mut Vm, id: ObjectId) {
    let Some((get, set)) = stack_accessors(vm) else {
        return;
    };
    let atom = Atom::STACK;
    let _ = define_accessor(vm, id, atom, get, set, false, true);
}

/// Keeps the message that the error `id` is constructed with, because its stack shows that one
/// even after the page has changed the property.
#[optimize(size)]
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
#[optimize(size)]
pub(crate) fn capture(vm: &mut Vm, id: ObjectId) {
    let mut header = vm.heap.header(id);
    debug_assert_eq!(header.kind, ObjectKind::Ordinary);
    header.flags |= FLAG_ERROR;
    vm.heap.set_header(id, &header);
    let frames = stack_limit(vm).map(|limit| limited_frames(vm, limit));
    store_trace(vm, id, frames, Some(StringId::EMPTY));
    if !vm.proposals {
        install_error_accessor(vm, id);
    }
}

/// Builds a non-proposals error with its stack accessor, optional message and captured frames
/// in one step. Returns `None` in proposals mode or before handlers are installed.
pub(crate) fn alloc_error_unrooted(
    vm: &mut Vm,
    proto: ObjectId,
    message: Option<StringId>,
) -> Option<ObjectId> {
    if vm.proposals {
        return None;
    }
    let pair = vm.intrinsics.error_stack_pair?;
    let (shape, second) = match message {
        Some(text) => (vm.intrinsics.error_msg_shape?, Value::from_string(text)),
        None => (vm.intrinsics.error_shape?, Value::UNDEFINED),
    };
    let first = Value::from_object(pair);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = shape;
    header.proto = Some(proto);
    header.flags |= FLAG_ERROR;
    #[cfg(not(feature = "gc_zeal"))]
    let id = {
        if let Some(limit) = stack_limit(vm) {
            let frames = limited_frames(vm, limit);
            let text = Some(message.unwrap_or(StringId::EMPTY));
            let slot = vm
                .heap
                .stack_traces
                .alloc_raw(StackTraceData::Frames(frames, text));
            set_error_trace_slot(&mut header, slot);
        }
        vm.heap.alloc_pair_object(header, first, second)
    };
    #[cfg(feature = "gc_zeal")]
    let id = {
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(proto));
        vm.root_temp(second);
        let id = vm.heap.alloc_pair_object(header, first, second);
        if let Some(limit) = stack_limit(vm) {
            let frames = limited_frames(vm, limit);
            let text = Some(message.unwrap_or(StringId::EMPTY));
            let slot = vm
                .heap
                .stack_traces
                .alloc_raw(StackTraceData::Frames(frames, text));
            let mut next = vm.heap.header(id);
            set_error_trace_slot(&mut next, slot);
            vm.heap.set_header(id, &next);
        }
        vm.exit_roots(base);
        id
    };
    Some(id)
}

pub(crate) fn alloc_error(
    vm: &mut Vm,
    proto: ObjectId,
    message: Option<StringId>,
) -> Option<ObjectId> {
    let id = alloc_error_unrooted(vm, proto, message)?;
    vm.root_temp(Value::from_object(id));
    Some(id)
}

#[optimize(size)]
fn store_override(vm: &mut Vm, id: ObjectId, value: Value) {
    if let Some(slot) = trace_slot(vm, id)
        && let Some(mut trace) = vm.heap.stack_traces.get_raw_mut(slot)
    {
        *trace = StackTraceData::Override(value);
        return;
    }
    let slot = vm
        .heap
        .stack_traces
        .alloc_raw(StackTraceData::Override(value));
    attach_trace(vm, id, slot);
}

#[optimize(size)]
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

#[optimize(size)]
fn set_stack_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    atom: crate::atom::Atom,
    value: Value,
) -> R<()> {
    if crate::builtins::reflect::object_set(vm, host, this, atom, value, this)? {
        Ok(())
    } else {
        Err(err(ErrorKind::TypeError, "cannot set stack"))
    }
}

#[optimize(size)]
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
    }
    with_roots(vm, |vm| {
        let stack_value = sval(vm, "stack");
        vm.root_temp(stack_value);
        let Some(own) = crate::vm::get_own_property_desc(vm, host, this, stack_value)? else {
            let prop = PropDesc::data(value, true, true, true);
            if !crate::builtins::reflect::object_define_own(vm, host, this, stack_atom, &prop)? {
                return Err(err(ErrorKind::TypeError, "cannot define stack"));
            }
            return Ok(Value::UNDEFINED);
        };
        if own.get.is_none() && own.set.is_none() {
            set_stack_property(vm, host, this, stack_atom, value)?;
            return Ok(Value::UNDEFINED);
        }
        if !own
            .set
            .is_some_and(|setter| crate::builtins::object::is_callable(vm, setter))
        {
            return Err(err(ErrorKind::TypeError, "stack has no setter"));
        }
        if vm.proposals {
            set_stack_property(vm, host, this, stack_atom, value)?;
        } else if own.set.and_then(Value::as_object) == vm.intrinsics.error_stack_setter {
            store_override(vm, id, value);
        } else if let Some(setter) = own.set {
            vm.call_value(setter, this, &[value], host)?;
        }
        Ok(Value::UNDEFINED)
    })
}

#[optimize(size)]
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
    with_roots(vm, |vm| {
        let target = Value::from_object(id);
        vm.root_temp(target);
        if !crate::builtins::reflect::object_define_own(vm, host, target, atom, &desc)? {
            return Err(err(
                ErrorKind::TypeError,
                "Cannot define property stack, object is not extensible",
            ));
        }
        let constructor_opt = arg(args, 1);
        let frames = stack_limit(vm).map(|limit| constructor_frames(vm, constructor_opt, limit));
        let message = trace_of(vm, id).and_then(|trace| match trace {
            StackTraceData::Frames(_, message) => *message,
            _ => None,
        });
        store_trace(vm, id, frames, message);
        Ok(Value::UNDEFINED)
    })
}

/// Installs the shared stack accessors, `Error.captureStackTrace`, and `Error.stackTraceLimit`.
#[optimize(size)]
pub(crate) fn install_handlers(
    vm: &mut Vm,
    error_ctor: Value,
    error_proto: ObjectId,
    intrinsics: &mut Intrinsics,
) {
    let stack_atom = vm.atoms.intern("stack");
    let getter = vm.register_native(stack_atom, stack_getter);
    let setter = vm.register_native(stack_atom, stack_setter);
    let (getter_name, setter_name) = if vm.proposals {
        ("get stack", "set stack")
    } else {
        ("", "")
    };
    crate::builtins::object::set_function_meta(vm, getter, getter_name, 0);
    crate::builtins::object::set_function_meta(vm, setter, setter_name, 1);
    vm.root_temp(getter);
    vm.root_temp(setter);
    intrinsics.error_stack_getter = getter.as_object();
    intrinsics.error_stack_setter = setter.as_object();
    if vm.proposals {
        let _ = define_accessor(vm, error_proto, stack_atom, getter, setter, false, true);
    } else {
        let pair = crate::vm::property::alloc_accessor_pair(vm, getter, setter);
        intrinsics.error_stack_pair = Some(pair);
        vm.intrinsics.error_stack_pair = Some(pair);
        let acc = PropertyFlags::CONFIGURABLE
            .union(PropertyFlags::ACCESSOR)
            .union(PropertyFlags::ACCESSOR_PAIR);
        let hidden = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
        let err_shape = vm.heap.shapes.transition(ShapeId::EMPTY, Atom::STACK, acc);
        let msg_shape = vm.heap.shapes.transition(err_shape, Atom::MESSAGE, hidden);
        intrinsics.error_shape = (err_shape != ShapeId::DICT).then_some(err_shape);
        intrinsics.error_msg_shape = (msg_shape != ShapeId::DICT).then_some(msg_shape);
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
}

pub(crate) const fn default_stack_trace_limit() -> i32 {
    DEFAULT_STACK_TRACE_LIMIT as i32
}

/// Returns the stack text of error `id`, fixing it on the first read. The header is read then
/// and not at construction, so a name assigned by a subclass constructor still leads it.
#[optimize(size)]
pub(super) fn read(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, id: ObjectId) -> R<Value> {
    format::read(vm, host, id)
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn finish_with_prepare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    name_id: Option<StringId>,
    msg_id: Option<StringId>,
) -> R<Value> {
    let frames = match trace_of(vm, id) {
        Some(StackTraceData::Frames(frames, _)) => frames.clone(),
        Some(&StackTraceData::Text(text)) => return Ok(Value::from_string(text)),
        Some(&StackTraceData::Override(value)) => return Ok(value),
        None => return Ok(Value::UNDEFINED),
    };
    let name = name_id.map_or_else(|| "Error".to_owned(), |sid| vm.heap.strings.name_text(sid));
    let message = msg_id.map_or_else(String::new, |sid| vm.heap.strings.name_text(sid));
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
    let prepared = with_roots(vm, |vm| {
        vm.root_temp(value);
        call_sites::prepare(vm, host, Value::from_object(id), rows)
    })?;
    let Some(result) = prepared else {
        return Ok(value);
    };
    store_override(vm, id, result);
    Ok(result)
}

#[optimize(size)]
pub(super) fn trace_slot(vm: &Vm, id: ObjectId) -> Option<u32> {
    let header = vm.heap.header(id);
    if header.flags & FLAG_TRACE != 0 {
        return vm.heap.stack_trace_objects.get(&id).copied();
    }
    error_trace_slot(&header)
}

#[optimize(size)]
pub(super) fn trace_of(vm: &Vm, id: ObjectId) -> Option<&StackTraceData> {
    vm.heap.stack_traces.get_raw(trace_slot(vm, id)?)
}

/// One frame's name, URL, position and constructor mark, shared by stack text and call sites.
struct FrameInfo {
    name: Option<String>,
    url: Option<alloc::sync::Arc<str>>,
    line: usize,
    column: usize,
    construct: bool,
    offset: u32,
}

#[optimize(size)]
fn frame_infos(vm: &mut Vm, frames: &[StackFrame]) -> Vec<FrameInfo> {
    let mut tables = core::mem::take(&mut vm.source_tables);
    let infos = frames
        .iter()
        .filter_map(|frame| frame_info(vm, &mut tables, frame))
        .collect();
    vm.source_tables = tables;
    infos
}

#[optimize(size)]
fn frame_info(vm: &mut Vm, tables: &mut SourceTables, frame: &StackFrame) -> Option<FrameInfo> {
    if !frame.resolved {
        let _ = vm.load_chunk(frame.chunk);
    }
    let name = vm.atoms.resolve(vm.chunk_name(frame.chunk)).unwrap_or("");
    let named = !matches!(name, "" | "script" | "module");
    let offset = if frame.resolved {
        frame.offset
    } else {
        position::source_offset_at(&vm.chunks, frame.chunk, frame.offset)
    };
    let source = vm.chunk_script_source(frame.chunk);
    let table = source.as_ref().map(|source| tables.of(source));
    let own_url = table.and_then(|table| table.own_url.clone());
    let (line, column) = table.map_or((1, 1), |table| table.locate(offset));
    Some(FrameInfo {
        name: named.then(|| name.to_owned()),
        url: own_url.or_else(|| vm.chunk_source_url_arc(frame.chunk)),
        line,
        column,
        construct: frame.construct,
        offset,
    })
}

/// Writes the frames as V8 does, because pages and error reporters parse this text.
#[optimize(size)]
fn append_frames(frames: &[FrameInfo], text: &mut String) {
    for frame in frames {
        let url = frame.url.as_deref().unwrap_or("<anonymous>");
        text.push_str("\n    at ");
        match &frame.name {
            Some(name) => {
                if frame.construct {
                    text.push_str("new ");
                }
                let _ = write!(text, "{name} ({url}:{}:{})", frame.line, frame.column);
            }
            None => {
                let _ = write!(text, "{url}:{}:{}", frame.line, frame.column);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use core::cell::RefCell;
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;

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

    #[cfg(feature = "temporal")]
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

    #[test]
    fn capture_stack_trace_and_stack_accessor_do_not_corrupt_exotic_native_functions() {
        let source = r#"
            const victim = new Error("victim-msg");
            let resolveFn;
            let settled = null;
            const p = new Promise((resolve) => { resolveFn = resolve; });
            p.then((v) => { settled = v; });
            const desc = Object.getOwnPropertyDescriptor(victim, "stack");
            const beforeGet = desc.get.call(resolveFn);
            Error.captureStackTrace(resolveFn);
            const captured = typeof resolveFn.stack === "string";
            const afterVictim = victim.stack.startsWith("Error: victim-msg");
            const second = new Error("second-msg");
            resolveFn.stack = "custom-resolve-stack";
            resolveFn(42);
            [
                beforeGet === undefined,
                captured,
                afterVictim,
                victim.stack.startsWith("Error: victim-msg"),
                second.stack.startsWith("Error: second-msg"),
                resolveFn.stack === "custom-resolve-stack",
            ].join("|")
        "#;
        let mut engine = Engine::new().expect("engine");
        let out = engine.eval_script(source).expect("exotic native fn");
        assert_eq!(out, "true|true|true|true|true|true");
        let settled = engine.eval_script("String(settled)").expect("settled");
        assert_eq!(settled, "42");
    }

    #[test]
    fn prepare_stack_trace_keeps_the_formatted_stack_across_gc() {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.intern("gc");
        let value = vm.register_native(atom, crate::builtins::error::gc_native);
        vm.declare_global(atom, value, true);
        let source = "var junk; Error.prepareStackTrace = function (error) { gc(); \
                      for (var i = 0; i < 64; i++) junk = 'j' + i; return error.stack; }; \
                      function inner() { return new Error('m') } saved = inner(); saved.stack";
        let text = run(&mut engine, source);
        assert!(text.starts_with("Error: m\n    at inner"), "{text}");
    }
}
