use core::fmt::Write as _;

use crate::builtins::object::{define_accessor, own_entry};
use crate::error::ErrorKind;
use crate::heap::{
};
use crate::host::{HostHooks, PropDesc};
use crate::realm::Intrinsics;
use crate::value::{ObjectId, ShapeId, StringId, Value};

mod call_sites;
#[cfg(test)]
mod header_tests;
mod position;

pub(crate) use position::SourceTables;

type Frames = SmallVec<[StackFrame; 4]>;
const DEFAULT_STACK_TRACE_LIMIT: usize = 10;

/// The frame limit when stack capture is enabled, or `None` when it is off.
    let id = vm.intrinsics.error_ctor?;
        return None;
    }
    if limit.is_nan() || limit <= 0.0 {
        return Some(0);
    }
    if limit.is_infinite() || limit >= MAX_STACK_FRAMES as f64 {
        return Some(MAX_STACK_FRAMES);
    }
}

fn page_frames(vm: &Vm) -> impl Iterator<Item = &CallFrame> {
    let innermost = vm.frames.iter().rev();
}

    let kept = frames.take(limit).map(|frame| StackFrame {
        construct: frame.has_flag(FRAME_IS_CONSTRUCT),
    });
    kept.collect()
}

fn limited_frames(vm: &Vm, limit: usize) -> Frames {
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

#[optimize(size)]
    debug_assert_eq!(header.kind, ObjectKind::Ordinary);
    header.flags |= FLAG_ERROR;
    let frames = stack_limit(vm).map(|limit| limited_frames(vm, limit));
    store_trace(vm, id, frames, Some(StringId::EMPTY));
    if !vm.proposals {
        install_error_accessor(vm, id);
    }
            set_error_trace_slot(&mut header, slot);
            set_error_trace_slot(&mut next, slot);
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
        }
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
#[optimize(size)]
        Some(StackTraceData::Frames(frames, _)) => frames.clone(),
        Some(&StackTraceData::Override(value)) => return Ok(value),
        None => return Ok(Value::UNDEFINED),
    let rows: Vec<FrameInfo> = frame_infos(vm, &frames);
        if !text.is_empty() {
            text.push_str(": ");
        }
    let value = if text.is_ascii() {
        sval(vm, &text)
    } else {
        Value::from_string(vm.heap.strings.intern_name(&text))
    };
        && let Some(mut trace) = vm.heap.stack_traces.get_raw_mut(slot)
    let prepared = with_roots(vm, |vm| {
        vm.root_temp(value);
        call_sites::prepare(vm, host, Value::from_object(id), rows)
    })?;
    let Some(result) = prepared else {
        return Ok(value);
    };
    store_override(vm, id, result);
    Ok(result)
#[optimize(size)]
    if header.flags & FLAG_TRACE != 0 {
        return vm.heap.stack_trace_objects.get(&id).copied();
    }
    error_trace_slot(&header)
#[optimize(size)]
/// One frame's name, URL, position and constructor mark, shared by stack text and call sites.
struct FrameInfo {
    name: Option<String>,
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
    let named = !matches!(name, "" | "script" | "module");
    let own_url = table.and_then(|table| table.own_url.clone());
    Some(FrameInfo {
        name: named.then(|| name.to_owned()),
        line,
        column,
        construct: frame.construct,
    })
}

/// Writes the frames as V8 does, because pages and error reporters parse this text.
#[optimize(size)]
        let url = frame.url.as_deref().unwrap_or("<anonymous>");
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
            names_only(&text),
        assert_saved(legacy, "Error: m", &["new Old", "make", "<main>"]);
            let renamed = "var made = saved.message; saved.name = 'ConfigError'; \
                           saved.message = 'n'; \
                           saved.stack.split('\\n')[0] === 'ConfigError: ' + made";
            assert_eq!(after(make, renamed), "true", "{make}");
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

        let text = crate::builtins::to_text(vm, &mut host, value).expect("text");
            "Error: boom\n    at inner (https://example.test/app.js:1:27)\
             \n    at https://example.test/app.js:1:59"
        let text = names_only(&run(&mut engine, "saved.stack"));
        assert_eq!(names_only(&run(&mut engine, "saved.stack")), text);
    #[cfg(feature = "temporal")]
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

        let recurse = "Error.stackTraceLimit = Infinity; \
                       function leaf() { return new Error('m') } \
        assert_eq!(after(recurse, count), "64\n    at leaf (<anonymous");
        let overflow = "Error.stackTraceLimit = Infinity; function forever() { forever() } \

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
