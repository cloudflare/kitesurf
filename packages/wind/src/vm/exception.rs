// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Exception handler lookup, frame unwinding, and finally completion state.

use crate::compiler::bytecode::{ChunkBody, ExceptionHandler};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ShapeId, Value};

use super::frame::{
    CallFrameCold, FRAME_HAS_COLD, FRAME_IS_ASYNC, FRAME_IS_INVOKE, NO_RESULT, PendingCompletion,
};
use super::{OpResult, Vm};

const HIDDEN: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

fn error_proto_for(vm: &Vm, kind: ErrorKind) -> Option<crate::value::ObjectId> {
    match kind {
        ErrorKind::Error => vm.intrinsics.error_proto,
        ErrorKind::SyntaxError => vm.intrinsics.syntax_error_proto,
        ErrorKind::TypeError => vm.intrinsics.type_error_proto,
        ErrorKind::ReferenceError => vm.intrinsics.reference_error_proto,
        ErrorKind::RangeError => vm.intrinsics.range_error_proto,
        ErrorKind::UriError => vm.intrinsics.uri_error_proto,
        ErrorKind::EvalError => vm.intrinsics.eval_error_proto,
        ErrorKind::AggregateError | ErrorKind::InternalError => vm.intrinsics.error_proto,
    }
}

fn error_label(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Error => "Error",
        ErrorKind::SyntaxError => "SyntaxError",
        ErrorKind::TypeError => "TypeError",
        ErrorKind::ReferenceError => "ReferenceError",
        ErrorKind::RangeError => "RangeError",
        ErrorKind::UriError => "URIError",
        ErrorKind::EvalError => "EvalError",
        ErrorKind::AggregateError => "AggregateError",
        ErrorKind::InternalError => "InternalError",
    }
}

fn make_error_value(vm: &mut Vm, error: &JsError) -> Value {
    let base = vm.enter_roots();
    let proto = error_proto_for(vm, error.kind);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::EMPTY;
    header.proto = proto;
    let id = vm.rooted_alloc_object(SlabClass::Class2, header);
    let value = Value::from_object(id);
    vm.root_temp(value);
    crate::builtins::error::stack::capture(vm, id);
    // The prototype of the other kinds has their name.
    if matches!(
        error.kind,
        ErrorKind::AggregateError | ErrorKind::InternalError
    ) {
        let label = error_label(error.kind);
        let name_atom = vm.atoms.intern("name");
        let name = Value::from_string(vm.heap.strings.intern_latin1(label.as_bytes()));
        vm.root_temp(name);
        let _ = crate::builtins::object::define_data(vm, id, name_atom, name, HIDDEN);
    }
    if !error.message.is_empty() {
        let atom = vm.atoms.intern("message");
        let text = error.message.clone();
        let message = Value::from_string(vm.heap.strings.intern_str(&text));
        vm.root_temp(message);
        let _ = crate::builtins::object::define_data(vm, id, atom, message, HIDDEN);
        if let Some(text) = message.as_string() {
            crate::builtins::error::stack::set_message(vm, id, text);
        }
    }
    vm.exit_roots(base);
    value
}

fn find_handler(body: &ChunkBody, instruction_pc: u32) -> Option<ExceptionHandler> {
    let mut selected: Option<ExceptionHandler> = None;
    for handler in &body.handlers {
        if instruction_pc < handler.try_start || instruction_pc >= handler.try_end {
            continue;
        }
        let better = selected.is_none_or(|current| {
            handler.try_start > current.try_start
                || (handler.try_start == current.try_start && handler.try_end < current.try_end)
        });
        if better {
            selected = Some(*handler);
        }
    }
    selected
}

fn exception_value(vm: &mut Vm) -> Value {
    if let Some(value) = vm.pending_throw.take() {
        vm.pending_error = None;
        return value;
    }
    if let Some(error) = vm.pending_error.take() {
        return make_error_value(vm, &error);
    }
    Value::UNDEFINED
}

fn pending_completion(vm: &mut Vm) -> PendingCompletion {
    if let Some(value) = vm.pending_throw.take() {
        vm.pending_error = None;
        return PendingCompletion::Throw(value);
    }
    if let Some(error) = vm.pending_error.take() {
        return PendingCompletion::Error(error);
    }
    PendingCompletion::Throw(Value::UNDEFINED)
}

fn completion_value(vm: &mut Vm, completion: &PendingCompletion) -> Value {
    match completion {
        PendingCompletion::Throw(value) => *value,
        PendingCompletion::Error(error) => make_error_value(vm, error),
        PendingCompletion::Return(value) => *value,
    }
}

pub(super) fn ensure_cold_frame(vm: &mut Vm, frame_index: usize) -> u16 {
    let frame = vm.frames[frame_index];
    if frame.has_cold() {
        return frame.cold_idx;
    }
    let index = vm.cold_frames.len() as u16;
    vm.cold_frames.push(CallFrameCold::new());
    let frame = &mut vm.frames[frame_index];
    frame.flags |= FRAME_HAS_COLD;
    frame.cold_idx = index;
    index
}

pub(crate) fn store_pending_completion(
    vm: &mut Vm,
    frame_index: usize,
    completion: PendingCompletion,
) {
    let cold_idx = ensure_cold_frame(vm, frame_index) as usize;
    if let Some(cold) = vm.cold_frames.get_mut(cold_idx) {
        cold.pending_completion = Some(completion);
    }
}

pub(crate) fn take_pending_completion(
    vm: &mut Vm,
    frame_index: usize,
) -> Option<PendingCompletion> {
    let frame = vm.frames.get(frame_index)?;
    if !frame.has_cold() {
        return None;
    }
    let cold_idx = frame.cold_idx as usize;
    vm.cold_frames
        .get_mut(cold_idx)
        .and_then(|cold| cold.pending_completion.take())
}

/// Throws an engine error at `instruction_pc` and unwinds to a handler.
pub(crate) fn raise_error(vm: &mut Vm, instruction_pc: u32, mut error: JsError) -> OpResult {
    vm.pending_error = None;
    if let Some(value) = vm.take_thrown_value(&error) {
        vm.pending_thrown_error = Some(error);
        vm.pending_throw = Some(value);
        return propagate(vm, instruction_pc);
    }
    if error.span.is_none() {
        error.span = vm.frames.last().and_then(|frame| {
            let chunk = vm.chunks.get(frame.chunk)?;
            chunk.as_resident()?.spans.get(instruction_pc as usize)
        });
    }
    super::call::store_pc(vm, instruction_pc + 1);
    vm.pending_thrown_error = Some(error.clone());
    vm.pending_throw = Some(make_error_value(vm, &error));
    propagate(vm, instruction_pc)
}

/// The value that a `catch` around the failed call would bind. It is no longer rooted by the
/// VM afterwards, so callers root it before they allocate.
pub(crate) fn caught_value(vm: &mut Vm, error: &JsError) -> Value {
    match vm.take_thrown_value(error) {
        Some(value) => value,
        None => make_error_value(vm, error),
    }
}

/// Makes native code throw `value` itself. The text is only seen if no caller looks for the
/// value, and reading a better one from it could run a getter of the page.
pub(crate) fn thrown_error(vm: &mut Vm, value: Value) -> JsError {
    let error = JsError::new(ErrorKind::Error, "a rejected promise was passed on");
    vm.record_thrown_value(error.clone(), value);
    error
}

/// Throws an arbitrary JavaScript value at `instruction_pc`.
pub(crate) fn raise_throw(vm: &mut Vm, instruction_pc: u32, value: Value) -> OpResult {
    vm.clear_pending_thrown();
    vm.pending_error = None;
    vm.pending_throw = Some(value);
    propagate(vm, instruction_pc)
}

/// Throws `value` to a `catch` in the running function. That needs no record of the exception,
/// which only matters while it passes other frames. Returns `false` for everything else.
#[inline(never)]
pub(crate) fn throw_to_own_catch(vm: &mut Vm, instruction_pc: u32, value: Value) -> bool {
    // A `finally` block ends by throwing `undefined`, to go on with what it interrupted.
    if value.is_undefined() {
        return false;
    }
    let Some(index) = vm.frames.len().checked_sub(1) else {
        return false;
    };
    let chunk = vm.chunks.get(vm.frames[index].chunk);
    let handler = chunk
        .and_then(|chunk| chunk.as_resident())
        .and_then(|body| find_handler(body, instruction_pc))
        .filter(|handler| !handler.is_finally);
    let Some(handler) = handler else {
        return false;
    };
    vm.clear_pending();
    bind_catch(vm, index, handler.catch_reg, value);
    vm.frames[index].pc = handler.handler_pc;
    true
}

/// Unwinds pending exception state to the nearest handler or invoke boundary.
pub(crate) fn propagate(vm: &mut Vm, instruction_pc: u32) -> OpResult {
    let mut current_pc = instruction_pc;
    loop {
        let Some(frame_index) = vm.frames.len().checked_sub(1) else {
            return OpResult::Unhandled;
        };
        let frame = vm.frames[frame_index];
        let handler = vm
            .chunks
            .get(frame.chunk)
            .and_then(|chunk| chunk.as_resident())
            .and_then(|body| find_handler(body, current_pc));
        if let Some(handler) = handler {
            if handler.is_finally {
                let completion = pending_completion(vm);
                let value = completion_value(vm, &completion);
                store_pending_completion(vm, frame_index, completion);
                vm.clear_pending_thrown();
                bind_catch(vm, frame_index, handler.catch_reg, value);
            } else {
                let value = exception_value(vm);
                bind_catch(vm, frame_index, handler.catch_reg, value);
                vm.clear_pending();
            }
            vm.frames[frame_index].pc = handler.handler_pc;
            return OpResult::Caught;
        }
        if frame.flags & (FRAME_IS_ASYNC | FRAME_IS_INVOKE) == FRAME_IS_ASYNC {
            return reject_inline_async(vm, frame.ret_dst);
        }
        if frame.is_invoke() {
            super::call::pop_frame_for_unwind(vm);
            return OpResult::Unhandled;
        }
        let was_entry = frame.is_entry();
        super::call::pop_frame_for_unwind(vm);
        if was_entry || vm.frames.is_empty() {
            return OpResult::Unhandled;
        }
        let caller = vm.frames[vm.frames.len() - 1];
        current_pc = caller.pc.saturating_sub(1);
    }
}

#[cold]
#[inline(never)]
fn reject_inline_async(vm: &mut Vm, ret_dst: u16) -> OpResult {
    let reason = exception_value(vm);
    vm.clear_pending();
    super::call::pop_frame_for_unwind(vm);
    let promise = crate::builtins::promise::new_rejected_promise_deferred(vm, reason);
    if let Some(caller) = vm.frames.last()
        && ret_dst != NO_RESULT
    {
        let dst = caller.reg_base as usize + usize::from(ret_dst);
        if dst < vm.regs.len() {
            vm.regs[dst] = Value::from_object(promise);
        }
    }
    vm.pending_rejection = Some(promise);
    OpResult::Caught
}

fn bind_catch(vm: &mut Vm, frame_index: usize, catch_reg: u8, value: Value) {
    let frame = vm.frames[frame_index];
    let index = frame.reg_base as usize + catch_reg as usize;
    if index < vm.regs.len() {
        vm.regs[index] = value;
    }
}

fn error_text_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    name: &str,
) -> Option<String> {
    let atom = vm.atoms.intern(name);
    let prop = super::property::get_property(vm, host, value, atom).ok()?;
    let id = prop.as_string()?;
    Some(vm.heap.strings.to_rust_string_lossy(id))
}

/// Converts an uncaught thrown value into a reportable error.
pub(crate) fn thrown_to_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> JsError {
    let base = vm.enter_roots();
    vm.root_temp(value);
    let recorded = vm.pending_thrown_error.take();
    let error = if value.is_object()
        && let Some(name) = error_text_property(vm, host, value, "name")
        && !name.is_empty()
    {
        let kind = match name.as_str() {
            "TypeError" => ErrorKind::TypeError,
            "RangeError" => ErrorKind::RangeError,
            "SyntaxError" => ErrorKind::SyntaxError,
            "ReferenceError" => ErrorKind::ReferenceError,
            "URIError" | "UriError" => ErrorKind::UriError,
            "EvalError" => ErrorKind::EvalError,
            "AggregateError" => ErrorKind::AggregateError,
            "InternalError" => ErrorKind::InternalError,
            _ => ErrorKind::Error,
        };
        let message = error_text_property(vm, host, value, "message")
            .or_else(|| recorded.as_ref().map(|error| error.message.clone()))
            .unwrap_or_default();
        let mut error = JsError::new(kind, message);
        error.span = recorded.as_ref().and_then(|recorded| recorded.span);
        if error.span.is_none() {
            error.stack =
                error_text_property(vm, host, value, "stack").filter(|text| !text.is_empty());
        }
        error
    } else if value.is_object() {
        if let Some(mut recorded) = recorded {
            if recorded.span.is_none()
                && let Some(stack) =
                    error_text_property(vm, host, value, "stack").filter(|text| !text.is_empty())
            {
                recorded.stack = Some(stack);
            }
            recorded
        } else if let Some(message) = error_text_property(vm, host, value, "message") {
            JsError::new(ErrorKind::Error, message)
        } else {
            JsError::new(ErrorKind::Error, format!("uncaught exception: {value:?}"))
        }
    } else if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        JsError::new(ErrorKind::Error, text)
    } else {
        JsError::new(ErrorKind::Error, format!("uncaught exception: {value:?}"))
    };
    vm.record_thrown_value(error.clone(), value);
    vm.exit_roots(base);
    error
}

pub(crate) fn throw_from_finally(vm: &mut Vm, instr_pc: u32, value: Value) -> OpResult {
    if value.is_undefined()
        && let Some(frame_index) = vm.frames.len().checked_sub(1)
        && let Some(completion) = take_pending_completion(vm, frame_index)
    {
        match completion {
            PendingCompletion::Throw(previous) => {
                return raise_throw(vm, instr_pc, previous);
            }
            PendingCompletion::Error(error) => {
                return raise_error(vm, instr_pc, error);
            }
            PendingCompletion::Return(_) => {}
        }
    }
    raise_throw(vm, instr_pc, value)
}

pub(crate) fn fetch_error(vm: &mut Vm, chunk: ChunkId, _instr_pc: u32) {
    let resident = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .is_some();
    let message = if resident {
        "instruction pointer out of bounds"
    } else {
        "chunk is not resident"
    };
    vm.clear_pending_thrown();
    vm.pending_throw = None;
    vm.pending_error = Some(JsError::new(ErrorKind::InternalError, message));
}

pub(crate) fn upvalue_error(vm: &mut Vm, instr_pc: u32) -> OpResult {
    raise_error(
        vm,
        instr_pc,
        JsError::new(ErrorKind::InternalError, "upvalue index out of range"),
    )
}

pub(crate) fn fuel_error() -> JsError {
    JsError::new(ErrorKind::InternalError, super::FUEL_EXHAUSTED_MESSAGE)
}

pub(crate) fn fuel_exhausted(vm: &mut Vm, instr_pc: u32) -> OpResult {
    raise_error(vm, instr_pc, fuel_error())
}

/// Pops the cold side-table entry belonging to a returning frame.
pub(crate) fn pop_cold_frame(vm: &mut Vm, frame_index: usize, has_cold: bool, cold_idx: u16) {
    if !has_cold {
        return;
    }
    let index = cold_idx as usize;
    if index + 1 == vm.cold_frames.len() {
        vm.cold_frames.pop();
    } else if let Some(cold) = vm.cold_frames.get_mut(index) {
        *cold = CallFrameCold::new();
    }
    let _ = frame_index;
}

#[cfg(test)]
mod tests {
    use super::{raise_error, thrown_to_error, OpResult, Vm};
    use crate::atom::Atom;
    use crate::error::{ErrorKind, JsError};
    use crate::eval_fresh;
    use crate::host::{HostHandle, HostHooks};
    use crate::value::Value;

    #[test]
    fn a_function_can_catch_what_it_throws() {
        let source = "const log = [];
            function f(v) { try { throw v } catch (e) { log.push(e === v) } }
            for (const v of [1, null, undefined, 'a', {}, NaN]) f(v);
            function nested(v) {
                try { try { throw v } finally { log.push('f') } } catch (e) { log.push(e) }
                try { try { throw v } catch (e) { throw e + 1 } } catch (e) { log.push(e) }
                try { for (const x of [v]) { throw x } } catch (e) { log.push(e) }
                try { try { throw 1 } finally { throw 2 } } catch (e) { log.push(e) }
            }
            nested(5);
            const outer = () => { throw 'out' };
            try { outer() } catch (e) { log.push(e) }
            const got = []; for (let i = 0; i < 3; i++) { try { throw i } catch (e) { got.push(() => e) } }
            log.push(got.map((g) => g()).join('-')); log.join()";
        assert_eq!(
            eval_fresh(source).expect("eval"),
            "true,true,true,true,true,false,f,5,6,5,2,out,0-1-2"
        );
    }

    /// The instruction for those errors is the one that throws a value.
    #[test]
    fn a_function_can_catch_the_errors_of_its_own_code() {
        let source = "const log = [];
            const note = (e) => log.push(e instanceof Error ? e.name : typeof e);
            function f(v) {
                const c = 5;
                try { c = 6 } catch (e) { note(e) }
                try { var { a } = v } catch (e) { note(e) }
                try { early; let early = 1 } catch (e) { note(e) }
                try { for (const x of 7) ; } catch (e) { note(e) }
            }
            f(null); f(undefined); log.join()";
        let errors = "TypeError,TypeError,ReferenceError,TypeError";
        assert_eq!(
            eval_fresh(source).expect("eval"),
            format!("{errors},{errors}")
        );
    }

    struct HostErrorHost;

    impl HostHooks<Vm> for HostErrorHost {
        fn host_get_prop(
            &mut self,
            vm: &mut Vm,
            _handle: HostHandle,
            _recv: Value,
            key: Atom,
        ) -> Result<Value, JsError> {
            if vm.atoms.resolve(key) == Some("name") {
                return Ok(Value::from_string(vm.heap.strings.intern_str("TypeError")));
            }
            if vm.atoms.resolve(key) == Some("message") {
                return Ok(Value::from_string(
                    vm.heap.strings.intern_str("broken styles"),
                ));
            }
            Ok(Value::UNDEFINED)
        }
    }

    struct FailingHost;

    impl HostHooks<Vm> for FailingHost {
        fn host_get_prop(
            &mut self,
            _vm: &mut Vm,
            _handle: HostHandle,
            _recv: Value,
            _key: Atom,
        ) -> Result<Value, JsError> {
            Err(JsError::new(ErrorKind::TypeError, "host read failed"))
        }
    }

    #[test]
    fn uncaught_host_error_uses_active_host_name_and_message() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        let object = realm.vm.alloc_host_object(HostHandle::new(7), false);
        realm.vm.root_temp(object);
        let atom = realm.vm.intern("hostErr");
        realm.vm.declare_global(atom, object, true);
        let mut host = HostErrorHost;
        let error = realm
            .vm
            .eval_source("throw hostErr;", &mut host)
            .expect_err("uncaught host error");
        assert_eq!(error, JsError::new(ErrorKind::TypeError, "broken styles"));
    }

    #[test]
    fn uncaught_host_error_preserves_recorded_error_when_read_fails() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        let object = realm.vm.alloc_host_object(HostHandle::new(8), false);
        realm.vm.root_temp(object);
        let recorded = JsError::new(ErrorKind::RangeError, "Maximum call stack size exceeded");
        realm.vm.record_thrown_value(recorded.clone(), object);
        let outcome = raise_error(&mut realm.vm, 0, recorded.clone());
        assert!(matches!(outcome, OpResult::Unhandled));
        let error = thrown_to_error(&mut realm.vm, &mut FailingHost, object);
        assert_eq!(error, recorded);
    }

    #[test]
    fn string_coercion_throw_preserves_value_identity() {
        let source = "(() => { const sentinel = { tag: 1 }; \
            try { String({ toString() { throw sentinel; } }); } \
            catch (e) { return e === sentinel; } return false; })()";
        assert_eq!(eval_fresh(source).expect("string identity"), "true");
    }

    #[test]
    fn callback_throw_preserves_custom_error_identity() {
        let source = "(() => { class CustomErr extends Error {} \
            const err = new CustomErr(\"x\"); \
            try { [1].map(() => { throw err; }); } \
            catch (e) { return e === err && e instanceof CustomErr; } \
            return false; })()";
        assert_eq!(eval_fresh(source).expect("callback identity"), "true");
    }

    #[test]
    fn caught_throw_does_not_leak_into_later_rust_error() {
        let source = "(() => { const sentinel = { tag: 1 }; \
            try { String({ toString() { throw sentinel; } }); } catch (e) {} \
            try { Object.keys(null); } catch (e) { \
                return e instanceof TypeError && e !== sentinel && e.name === \"TypeError\"; \
            } return false; })()";
        assert_eq!(eval_fresh(source).expect("stale identity guard"), "true");
    }

    #[test]
    fn runtime_errors_record_the_instruction_span() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        let mut host = crate::DefaultHost;
        let source = "var a = null;\na.x;";
        let error = realm
            .vm
            .eval_source_named(&mut host, source, Some("https://example.test/span.js"))
            .expect_err("type error");
        let span = error.span.expect("runtime error span");
        assert!(
            span.start >= 14,
            "span {span:?} points into the failing statement"
        );
        assert!(span.end > span.start);
    }
}
