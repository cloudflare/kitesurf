// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Exception handler lookup, frame unwinding, and finally completion state.

use alloc::string::String;

use crate::builtins::number_ops::number_to_string;
use crate::compiler::bytecode::{ChunkBody, ExceptionHandler};
use crate::error::{ErrorKind, JsError, push_i64, push_u64};
use crate::heap::{ObjHeader, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ShapeId, Value};

use super::frame::{
    CallFrameCold, FRAME_HAS_COLD, FRAME_IS_ASYNC, FRAME_IS_INVOKE, NO_RESULT, PROMISE_EXEC_DST,
    PendingCompletion,
};
use super::{OpResult, Vm};

const HIDDEN: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

const ERROR_LABELS: [&str; 9] = [
    "Error",
    "SyntaxError",
    "TypeError",
    "ReferenceError",
    "RangeError",
    "URIError",
    "EvalError",
    "AggregateError",
    "InternalError",
];

fn make_error_value(vm: &mut Vm, error: &JsError) -> Value {
    let base = vm.enter_roots();
    let proto = match error.kind {
        ErrorKind::Error => vm.intrinsics.error_proto,
        ErrorKind::SyntaxError => vm.intrinsics.syntax_error_proto,
        ErrorKind::TypeError => vm.intrinsics.type_error_proto,
        ErrorKind::ReferenceError => vm.intrinsics.reference_error_proto,
        ErrorKind::RangeError => vm.intrinsics.range_error_proto,
        ErrorKind::UriError => vm.intrinsics.uri_error_proto,
        ErrorKind::EvalError => vm.intrinsics.eval_error_proto,
        ErrorKind::AggregateError | ErrorKind::InternalError => vm.intrinsics.error_proto,
    };
    let needs_name = matches!(
        error.kind,
        ErrorKind::AggregateError | ErrorKind::InternalError
    );
    let direct_msg = if !needs_name && !error.message.is_empty() {
        let sid = vm.heap.strings.intern_str(&error.message);
        vm.root_temp(Value::from_string(sid));
        Some(sid)
    } else {
        None
    };
    if let Some(id) = proto
        .and_then(|proto_id| crate::builtins::error::stack::alloc_error(vm, proto_id, direct_msg))
    {
        if needs_name {
            let label = ERROR_LABELS[error.kind as usize];
            let name_atom = vm.atoms.intern("name");
            let name = Value::from_string(vm.heap.strings.intern_latin1(label.as_bytes()));
            vm.root_temp(name);
            let _ = crate::builtins::object::define_data(vm, id, name_atom, name, HIDDEN);
        }
        if needs_name && !error.message.is_empty() {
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
        return Value::from_object(id);
    }
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::EMPTY;
    header.proto = proto;
    let id = vm.rooted_alloc_object(SlabClass::Class2, header);
    let value = Value::from_object(id);
    vm.root_temp(value);
    crate::builtins::error::stack::capture(vm, id);
    // The prototype of the other kinds has their name.
    if needs_name {
        let label = ERROR_LABELS[error.kind as usize];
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
    for handler in body.handlers() {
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

/// Finds the innermost non-finally `catch` handler covering `instruction_pc`.
/// Returns `None` when a `finally` block runs first or no handler matches.
pub(crate) fn find_catch_handler(
    body: &ChunkBody,
    instruction_pc: u32,
) -> Option<ExceptionHandler> {
    find_handler(body, instruction_pc).filter(|handler| !handler.is_finally)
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

pub(super) fn ensure_cold_frame(vm: &mut Vm, frame_index: usize) -> Option<u16> {
    let frame = vm.frames[frame_index];
    if frame.has_cold() {
        return Some(frame.cold_idx());
    }
    let Some(id) = vm.alloc_cold_frame(CallFrameCold::new()) else {
        let _ = vm.terminate(
            crate::error::TerminationReason::MemoryLimit,
            crate::error::range_error("Maximum call stack size exceeded"),
        );
        return None;
    };
    let index = id.raw();
    let frame = &mut vm.frames[frame_index];
    frame.add_flags(FRAME_HAS_COLD);
    frame.set_cold_idx(index);
    Some(index)
}

pub(crate) fn store_pending_completion(
    vm: &mut Vm,
    frame_index: usize,
    completion: PendingCompletion,
) {
    let Some(cold_idx) = ensure_cold_frame(vm, frame_index) else {
        return;
    };
    if let Some(cold) = vm.cold_frames.get_mut(usize::from(cold_idx)) {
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
    let cold_idx = frame.cold_idx() as usize;
    vm.cold_frames
        .get_mut(cold_idx)
        .and_then(|cold| cold.pending_completion.take())
}

/// Unwinds frames to the nearest entry or invoke boundary without running any JS handlers.
#[cold]
#[inline(never)]
pub(crate) fn unwind_terminated(vm: &mut Vm) -> OpResult {
    vm.heap.strings.seal_tail();
    vm.pending_throw = None;
    vm.pending_error = None;
    vm.clear_pending_thrown();
    loop {
        let Some(frame) = vm.frames.last().copied() else {
            return OpResult::Unhandled;
        };
        let stops = frame.is_invoke() || frame.is_entry();
        super::call::pop_frame_for_unwind(vm);
        if stops || vm.frames.is_empty() {
            return OpResult::Unhandled;
        }
    }
}

/// Throws an engine error at `instruction_pc` and unwinds to a handler.
pub(crate) fn raise_error(vm: &mut Vm, instruction_pc: u32, mut error: JsError) -> OpResult {
    if vm.is_terminated() {
        return unwind_terminated(vm);
    }
    vm.pending_error = None;
    if let Some(value) = vm.take_thrown_value(&error) {
        vm.pending_thrown_error = Some(error);
        vm.pending_throw = Some(value);
        return propagate(vm, instruction_pc);
    }
    if error.span.is_none() {
        let chunk = vm.frames.last().map(|frame| frame.chunk());
        error.span = chunk.and_then(|chunk| {
            vm.chunk_body(chunk)
                .ok()
                .and_then(|body| body.span_at(instruction_pc as usize))
        });
    }
    super::call::store_pc(vm, instruction_pc + 1);
    let value = make_error_value(vm, &error);
    vm.pending_thrown_error = Some(error);
    vm.pending_throw = Some(value);
    propagate(vm, instruction_pc)
}

/// Throws a static engine error at `pc` through the shared cold constructor.
#[cold]
#[inline(never)]
pub(crate) fn throw(vm: &mut Vm, pc: u32, kind: ErrorKind, text: &'static str) -> OpResult {
    raise_error(vm, pc, crate::error::error(kind, text))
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
    let error = crate::error::error(ErrorKind::Error, "a rejected promise was passed on");
    vm.record_thrown_value(error.clone(), value);
    error
}

/// Throws an arbitrary JavaScript value at `instruction_pc`.
pub(crate) fn raise_throw(vm: &mut Vm, instruction_pc: u32, value: Value) -> OpResult {
    if vm.is_terminated() {
        return unwind_terminated(vm);
    }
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
    if value.is_undefined() || vm.is_terminated() {
        return false;
    }
    let Some(index) = vm.frames.len().checked_sub(1) else {
        return false;
    };
    let chunk = vm.chunks.get(vm.frames[index].chunk());
    let handler = chunk
        .and_then(|chunk| chunk.as_resident())
        .and_then(|body| find_handler(body, instruction_pc))
        .filter(|handler| !handler.is_finally);
    let Some(handler) = handler else {
        return false;
    };
    vm.clear_pending();
    bind_catch(vm, index, handler.catch_reg, value);
    vm.frames[index].set_pc(handler.handler_pc);
    vm.heap.strings.seal_tail();
    true
}

/// Unwinds pending exception state to the nearest handler or invoke boundary.
pub(crate) fn propagate(vm: &mut Vm, instruction_pc: u32) -> OpResult {
    if vm.is_terminated() {
        return unwind_terminated(vm);
    }
    vm.heap.strings.seal_tail();
    let mut current_pc = instruction_pc;
    loop {
        let Some(frame_index) = vm.frames.len().checked_sub(1) else {
            return OpResult::Unhandled;
        };
        let frame = vm.frames[frame_index];
        let handler = vm
            .chunks
            .get(frame.chunk())
            .and_then(|chunk| chunk.as_resident())
            .and_then(|body| find_handler(body, current_pc));
        if let Some(handler) = handler {
            if handler.is_finally {
                let completion = pending_completion(vm);
                let value = match &completion {
                    PendingCompletion::Throw(value) => *value,
                    PendingCompletion::Error(error) => make_error_value(vm, error),
                    PendingCompletion::Return(value) => *value,
                };
                store_pending_completion(vm, frame_index, completion);
                if vm.is_terminated() {
                    return unwind_terminated(vm);
                }
                vm.clear_pending_thrown();
                bind_catch(vm, frame_index, handler.catch_reg, value);
            } else {
                let value = exception_value(vm);
                bind_catch(vm, frame_index, handler.catch_reg, value);
                vm.clear_pending();
            }
            vm.frames[frame_index].set_pc(handler.handler_pc);
            return OpResult::Caught;
        }
        if frame.flags() & (FRAME_IS_ASYNC | FRAME_IS_INVOKE) == FRAME_IS_ASYNC {
            return reject_inline_async(vm, frame.ret_dst());
        }
        if frame.ret_dst() & PROMISE_EXEC_DST != 0 {
            return reject_promise_exec(vm, frame.ret_dst());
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
        current_pc = caller.pc().saturating_sub(1);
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
        let dst = caller.reg_base() as usize + usize::from(ret_dst);
        if dst < vm.regs.len() {
            vm.regs[dst] = Value::from_object(promise);
        }
    }
    vm.pending_rejection = Some(promise);
    OpResult::Caught
}

#[cold]
#[inline(never)]
fn reject_promise_exec(vm: &mut Vm, ret_dst: u16) -> OpResult {
    let reason = exception_value(vm);
    vm.clear_pending();
    super::call::pop_frame_for_unwind(vm);
    let Some(caller) = vm.frames.last() else {
        return OpResult::Unhandled;
    };
    let slot = caller.reg_base() as usize + usize::from(ret_dst as u8);
    if let Some(promise) = vm.regs.get(slot).copied().and_then(Value::as_object)
        && crate::builtins::promise::reject_from_executor(vm, promise, reason)
    {
        vm.pending_rejection = Some(promise);
    }
    OpResult::Caught
}

fn bind_catch(vm: &mut Vm, frame_index: usize, catch_reg: u8, value: Value) {
    let frame = vm.frames[frame_index];
    let index = frame.reg_base() as usize + catch_reg as usize;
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
    if vm.is_terminated() {
        return None;
    }
    let atom = vm.atoms.intern(name);
    let prop = super::property::get_property(vm, host, value, atom).ok()?;
    let id = prop.as_string()?;
    Some(vm.heap.strings.to_rust_string_lossy(id))
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn push_some_id(out: &mut String, prefix: &str, type_name: &str, raw: Option<u32>) {
    out.push_str(prefix);
    match raw {
        Some(raw) => {
            out.push_str("Some(");
            out.push_str(type_name);
            out.push('(');
            push_u64(out, u64::from(raw));
            out.push_str("))");
        }
        None => out.push_str("None"),
    }
    out.push(')');
}

fn push_digits(out: &mut String, digits: &[u8]) {
    for &digit in digits {
        out.push(char::from(digit));
    }
}

fn push_fixed_from_exponent(out: &mut String, mantissa: &str, exponent: &str) {
    let Ok(exponent) = exponent.parse::<i32>() else {
        out.push_str(mantissa);
        return;
    };
    let (negative, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, mantissa),
    };
    let mut digits = [0u8; 32];
    let mut len = 0;
    for byte in mantissa.bytes() {
        if byte != b'.' {
            digits[len] = byte;
            len += 1;
        }
    }
    if negative {
        out.push('-');
    }
    let point = 1 + exponent;
    if point <= 0 {
        out.push_str("0.");
        for _ in 0..-point {
            out.push('0');
        }
        push_digits(out, &digits[..len]);
    } else if point as usize >= len {
        push_digits(out, &digits[..len]);
        for _ in 0..point as usize - len {
            out.push('0');
        }
    } else {
        let split = point as usize;
        push_digits(out, &digits[..split]);
        out.push('.');
        push_digits(out, &digits[split..len]);
    }
}

fn push_f64_display(out: &mut String, value: f64) {
    if value.is_nan() {
        out.push_str("NaN");
        return;
    }
    if value.is_infinite() {
        if value < 0.0 {
            out.push_str("-inf");
        } else {
            out.push_str("inf");
        }
        return;
    }
    if value == 0.0 {
        if value.is_sign_negative() {
            out.push_str("-0");
        } else {
            out.push('0');
        }
        return;
    }
    // Rust's Display prints fixed decimal; number_to_string uses exponent forms.
    let text = number_to_string(value, 10);
    match text.find('e') {
        Some(at) => push_fixed_from_exponent(out, &text[..at], &text[at + 1..]),
        None => out.push_str(&text),
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn format_uncaught_value(value: Value) -> String {
    let mut out = String::with_capacity(64);
    out.push_str("uncaught exception: ");
    if value.is_f64() {
        out.push_str("f64(");
        push_f64_display(&mut out, value.as_f64_unchecked());
        out.push(')');
        return out;
    }
    if value.is_i32() {
        out.push_str("i32(");
        push_i64(&mut out, i64::from(value.as_i32_unchecked()));
        out.push(')');
        return out;
    }
    if value.is_object() {
        push_some_id(
            &mut out,
            "object(",
            "ObjectId",
            value.as_object().map(|id| id.raw()),
        );
        return out;
    }
    if value.is_string() {
        push_some_id(
            &mut out,
            "string(",
            "StringId",
            value.as_string().map(|id| id.0),
        );
        return out;
    }
    if value.is_symbol() {
        push_some_id(
            &mut out,
            "symbol(",
            "SymbolId",
            value.as_symbol().map(|id| id.0),
        );
        return out;
    }
    if value.is_bigint() {
        push_some_id(
            &mut out,
            "bigint(",
            "BigIntId",
            value.as_bigint().map(|id| id.raw()),
        );
        return out;
    }
    if value.is_nullish() {
        if value.is_null() {
            out.push_str("null");
        } else {
            out.push_str("undefined");
        }
        return out;
    }
    if value.is_bool() {
        if value.as_bool() == Some(true) {
            out.push_str("bool(true)");
        } else {
            out.push_str("bool(false)");
        }
        return out;
    }
    if value.is_empty() {
        out.push_str("EMPTY");
        return out;
    }
    out.push_str("raw(0x");
    for shift in (0..16u32).rev() {
        let nibble = ((value.to_bits() >> (shift * 4)) & 0xF) as usize;
        out.push(char::from(HEX[nibble]));
    }
    out.push(')');
    out
}

/// Converts an uncaught thrown value into a reportable error.
pub(crate) fn thrown_to_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> JsError {
    if let Some(error) = vm.terminated_error() {
        vm.pending_thrown_error = None;
        return error;
    }
    if vm.fuel == 0 {
        let recorded = vm.pending_thrown_error.take();
        return recorded.unwrap_or_else(fuel_error);
    }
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
            JsError::new(ErrorKind::Error, format_uncaught_value(value))
        }
    } else if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        JsError::new(ErrorKind::Error, text)
    } else {
        JsError::new(ErrorKind::Error, format_uncaught_value(value))
    };
    if let Some(terminated) = vm.terminated_error() {
        vm.exit_roots(base);
        return terminated;
    }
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
    let error = match vm.load_chunk(chunk) {
        Ok(true) => JsError::new(
            ErrorKind::InternalError,
            "instruction pointer out of bounds",
        ),
        Ok(false) => JsError::new(ErrorKind::InternalError, "chunk is not resident"),
        Err(error) => error,
    };
    vm.clear_pending_thrown();
    vm.pending_throw = None;
    vm.pending_error = Some(error);
}

pub(crate) fn upvalue_error(vm: &mut Vm, instr_pc: u32) -> OpResult {
    throw(
        vm,
        instr_pc,
        ErrorKind::InternalError,
        "upvalue index out of range",
    )
}

pub(crate) fn fuel_error() -> JsError {
    crate::error::error(ErrorKind::InternalError, super::FUEL_EXHAUSTED_MESSAGE)
}

pub(crate) fn fuel_exhausted(vm: &mut Vm, _instr_pc: u32) -> OpResult {
    let _ = vm.exhaust_fuel();
    unwind_terminated(vm)
}

/// Pops the cold side-table entry belonging to a returning frame.
pub(crate) fn pop_cold_frame(vm: &mut Vm, _frame_index: usize, has_cold: bool, cold_idx: u16) {
    if !has_cold {
        return;
    }
    vm.free_cold_frame(cold_idx);
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;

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

    #[test]
    fn eval_source_named_owned_preserves_span_over_64kib_without_functions() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        let pad = "// filler line for lone-source threshold\n".repeat(1700);
        let source = format!("{pad}null.x;");
        let error = realm
            .vm
            .eval_source_named_owned(
                &mut crate::DefaultHost,
                source,
                Some("https://example.test/large.js"),
            )
            .expect_err("type error");
        assert_eq!(error.kind, ErrorKind::TypeError);
        let span = error.span.expect("span");
        assert_eq!(span.start, pad.len() as u32);
        assert!(span.end > span.start);
    }

    #[test]
    fn eval_source_named_owned_reuses_exact_string_buffer() {
        let mut realm = crate::realm::Realm::new().expect("realm");
        let mut source = String::from("function keep() { return 42; }\nkeep();");
        source.shrink_to_fit();
        let input_ptr = source.as_ptr();
        let before = realm.vm.chunks.len();
        let val = realm
            .vm
            .eval_source_named_owned(
                &mut crate::DefaultHost,
                source,
                Some("https://example.test/reuse.js"),
            )
            .expect("eval");
        assert_eq!(val.as_i32(), Some(42));
        let mut reused = false;
        for index in before..realm.vm.chunks.len() {
            let id =
                crate::value::ChunkId::new(std::num::NonZeroU32::new((index + 1) as u32).unwrap());
            if realm
                .vm
                .chunk_script_source(id)
                .is_some_and(|text| text.as_ptr() == input_ptr)
            {
                reused = true;
            }
        }
        assert!(reused);
    }
}
