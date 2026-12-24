// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Async functions. Many never wait, and those run like any other function: only an `await`
//! makes a record for the registers, and the promise is created when somebody can get it.

use super::resume::{close_captured, reopen_captured};
use super::*;
use crate::builtins::promise::{
    new_promise, new_resolved_promise, reject_promise, resolve_intrinsic, resolve_promise, wait_for,
};
use crate::builtins::with_roots;
use crate::compiler::bytecode::{
    ExtOp, Opcode, PrimKind, decode_a, decode_b, decode_bx, decode_c, decode_op, suspend_in_use,
    suspend_into_temp, suspend_source,
};
use crate::heap::Reaction;
use crate::vm::call::{
    ERR_MAX_STACK, pop_frame_cleanup, pop_frame_for_unwind, push_generator, push_invoke_frame,
    push_suspended,
};
use crate::vm::cold_ops::error_outcome;
use crate::vm::exception::raise_throw;
use crate::vm::frame::{FRAME_IS_ASYNC, FRAME_IS_INVOKE, PendingCompletion};
use crate::vm::{NativeCallGuard, VmRunGuard, caught_value};

/// A function that has waited at least once. The record is a generator object that no page
/// code ever sees, and the promise is the one that the caller of the function got.
#[derive(Clone, Copy)]
struct Task {
    record: ObjectId,
    promise: ObjectId,
}

/// How a function used its turn. An error that is not a thrown value has already become
/// the error object that a `catch` in the function would have seen.
enum Turn {
    Wait(Task, Value),
    Return(Value),
    Throw(Value),
}

/// The `await` that a frame stopped at. The instruction names the registers, so the frame
/// does not have to remember them.
struct Waiting {
    source: usize,
    dest: u8,
    in_use: usize,
    into_temp: bool,
}

fn stack_error() -> JsError {
    JsError::new(ErrorKind::RangeError, ERR_MAX_STACK)
}

const EXT_INSTRUCTION_WORDS: usize = 2;

/// The header and payload of the `ops` instruction that ends just before `pc`, and the number of
/// registers of the chunk.
pub(crate) fn suspend_before(
    vm: &mut Vm,
    chunk: ChunkId,
    pc: u32,
    ops: &[ExtOp],
) -> Option<(u32, u32, u16)> {
    let end = pc as usize;
    let body = vm.chunk_body(chunk).ok()?;
    let &[header, payload] = body
        .code
        .get(end.checked_sub(EXT_INSTRUCTION_WORDS)?..end)?
    else {
        return None;
    };
    let suspends =
        decode_op(header) == Opcode::Ext && ops.iter().any(|&op| op as u8 == decode_a(header));
    suspends.then_some((header, payload, body.max_regs))
}

/// The first register that a suspended function need not keep. Arguments stay, whatever the
/// instruction says, because a frame may read them through `arguments` or a rest parameter.
pub(crate) fn first_unkept_register(in_use: usize, argc: u16) -> usize {
    in_use.max(usize::from(argc) + 1)
}

fn waiting_at(vm: &mut Vm, frame: CallFrame) -> Option<Waiting> {
    let (header, payload, max_regs) =
        suspend_before(vm, frame.chunk(), frame.pc(), &[ExtOp::Await])?;
    Some(Waiting {
        source: usize::from(suspend_source(payload)),
        dest: decode_bx(header) as u8,
        in_use: usize::from(suspend_in_use(payload).map_or(max_regs, u16::from)),
        into_temp: suspend_into_temp(payload),
    })
}

/// Returns whether the running function is an async one that can wait here. The same `await`
/// can run outside of one, where there is nobody to come back to.
pub(crate) fn is_async_fn_frame(vm: &Vm) -> bool {
    let frame = vm.frames.last();
    frame.is_some_and(|frame| frame.has_flag(FRAME_IS_ASYNC))
}

/// Where `vm.await_suspend` keeps `SUSPEND_INTO_TEMP`, above the bit that marks it as set.
/// The low bits keep the register layout that `run` decodes.
const AWAIT_INTO_TEMP_SHIFT: u32 = 25;

/// Packs the suspension state that `run` reads back, including whether the result goes into a
/// temporary register that must be cleared while the function waits.
#[inline(always)]
fn pack_await_suspend(dest_reg: u8, payload: u32) -> u32 {
    let source_reg = suspend_source(payload);
    let in_use = suspend_in_use(payload).unwrap_or(0);
    let into_temp = u32::from(suspend_into_temp(payload)) << AWAIT_INTO_TEMP_SHIFT;
    (1 << 24)
        | into_temp
        | (u32::from(in_use) << 16)
        | (u32::from(dest_reg) << 8)
        | u32::from(source_reg)
}

/// Runs an `await`. Looking at the operand can throw, which a `catch` around the `await` has
/// to see, so that comes first. The frame then stays where it is, as only `run` can put it away.
#[inline(never)]
pub(crate) fn await_in_async_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    dest_reg: u8,
    payload: u32,
    instr_pc: u32,
) -> ExtOutcome {
    let source_reg = suspend_source(payload);
    let source = base + usize::from(source_reg);
    let value = vm.regs.get(source).copied().unwrap_or_default();
    let plain = value
        .as_object()
        .is_some_and(|id| crate::builtins::promise::is_plain_promise(vm, id));
    if value.is_object() && !plain {
        let promise = match with_roots(vm, |vm| {
            vm.root_temp(value);
            resolve_intrinsic(vm, host, value)
        }) {
            Ok(promise) => promise,
            Err(error) => return error_outcome(vm, instr_pc, error),
        };
        if let Some(slot) = vm.regs.get_mut(source) {
            *slot = promise;
        }
    }
    if let Some(frame) = vm.frames.last_mut() {
        frame.set_pc(instr_pc + 2);
    }
    vm.await_suspend = pack_await_suspend(dest_reg, payload);
    ExtOutcome::Unhandled
}

#[inline(always)]
fn try_handoff_to_await(vm: &mut Vm, ret_dst: u16, value: Value) -> bool {
    if ret_dst == crate::vm::frame::NO_RESULT {
        return false;
    }
    let Some(caller) = vm.frames.last().copied() else {
        return false;
    };
    const WANT: u16 = FRAME_IS_ASYNC | FRAME_IS_INVOKE;
    const MASK: u16 = WANT | FRAME_IS_GENERATOR | crate::vm::frame::FRAME_HAS_PARKED;
    if caller.flags() & MASK != WANT {
        return false;
    }
    let plain_value = !value.is_object()
        || value.as_object().is_some_and(|id| {
            vm.heap.kind_of(id) != ObjectKind::Promise
                && crate::vm::lookup_data(vm, id, vm.atom_then)
                    .is_some_and(|then| !then.is_object())
        });
    if !plain_value || !crate::builtins::promise::protocol_is_intact(vm) {
        return false;
    }
    let start_pc = caller.pc() as usize;
    let Some(code) = vm
        .chunks
        .get(caller.chunk())
        .and_then(|chunk| chunk.as_resident())
        .map(|body| body.code.as_ref())
    else {
        return false;
    };
    let mut pc = start_pc;
    // `clear_dead_locals` may emit undefined clears between the call and `Await`.
    // Scan first so no register changes if the instruction after them is not `Await`.
    while let Some(&word) = code.get(pc) {
        let op = decode_op(word);
        let touches_dst = if op == Opcode::LoadPrim && decode_bx(word) == PrimKind::Undefined as u16
        {
            u16::from(decode_a(word)) == ret_dst
        } else if op == Opcode::LoadPrims && decode_c(word) == PrimKind::Undefined as u8 {
            let first = u16::from(decode_a(word));
            ret_dst >= first && ret_dst < first + u16::from(decode_b(word))
        } else {
            break;
        };
        if touches_dst {
            return false;
        }
        pc += 1;
    }
    let Some(&[word, payload]) = code.get(pc..pc + 2) else {
        return false;
    };
    let source_reg = suspend_source(payload);
    if decode_op(word) != Opcode::Ext
        || decode_a(word) != ExtOp::Await as u8
        || u16::from(source_reg) != ret_dst
    {
        return false;
    }
    let caller_base = caller.reg_base() as usize;
    let dst = caller_base + usize::from(ret_dst);
    if dst >= vm.regs.len() {
        return false;
    }
    for &clear_word in &code[start_pc..pc] {
        let first = caller_base + usize::from(decode_a(clear_word));
        if decode_op(clear_word) == Opcode::LoadPrim {
            if let Some(slot) = vm.regs.get_mut(first) {
                *slot = Value::UNDEFINED;
            }
        } else {
            let count = usize::from(decode_b(clear_word));
            if let Some(slice) = vm.regs.get_mut(first..first + count) {
                slice.fill(Value::UNDEFINED);
            }
        }
    }
    vm.regs[dst] = value;
    if let Some(top) = vm.frames.last_mut() {
        top.set_pc(pc as u32 + 2);
    }
    vm.await_suspend = pack_await_suspend(decode_bx(word) as u8, payload);
    true
}

#[inline(never)]
pub(crate) fn finish_inline_async(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    mut value: Value,
) -> Option<crate::vm::ReturnOutcome> {
    let frame_index = vm.frames.len().checked_sub(1)?;
    let frame = vm.frames[frame_index];
    if frame.flags() & (FRAME_IS_ASYNC | FRAME_IS_INVOKE) != FRAME_IS_ASYNC {
        return None;
    }
    if frame.has_cold()
        && let Some(PendingCompletion::Return(returned)) =
            crate::vm::exception::take_pending_completion(vm, frame_index)
    {
        value = returned;
    }
    if vm.open_upvals_top > frame.reg_base() {
        crate::vm::upvalue::close_upvalues(vm, frame.reg_base());
    }
    pop_frame_cleanup(vm, frame);
    if try_handoff_to_await(vm, frame.ret_dst(), value) {
        return Some(crate::vm::ReturnOutcome::Invoked(Value::UNDEFINED));
    }
    let promise = new_resolved_promise(vm, host, value);
    if let Some(caller) = vm.frames.last()
        && frame.ret_dst() != crate::vm::frame::NO_RESULT
    {
        let dst = caller.reg_base() as usize + usize::from(frame.ret_dst());
        if dst < vm.regs.len() {
            vm.regs[dst] = Value::from_object(promise);
        }
    }
    Some(crate::vm::ReturnOutcome::Resumed)
}

/// Takes the error that ended the loop. A frame whose code could not be loaded is still
/// there then, and nothing else would remove it.
fn failure(vm: &mut Vm, callers: usize) -> Turn {
    while vm.frames.len() > callers {
        pop_frame_for_unwind(vm);
    }
    let thrown = vm.pending_throw.take();
    if let Some(error) = vm.pending_error.take() {
        return Turn::Throw(caught_value(vm, &error));
    }
    vm.clear_pending_thrown();
    Turn::Throw(thrown.unwrap_or_default())
}

/// Runs the top frame until the function ends or waits. `callers` is the number of frames
/// below it, so one more than that afterwards means that it waits.
fn run(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, callers: usize, task: Option<Task>) -> Turn {
    let value = loop {
        if let RunStep::Return(value) = vm.run_bytecode(host) {
            break value;
        }
    };
    let packed = core::mem::replace(&mut vm.await_suspend, 0);
    if vm.pending_error.is_some() || vm.pending_throw.is_some() {
        return failure(vm, callers);
    }
    if vm.frames.len() <= callers {
        return Turn::Return(value);
    }
    let Some(frame) = vm.frames.last().copied() else {
        return failure(vm, callers);
    };
    let waiting = if packed != 0 && ((packed >> 16) as u8) != 0 {
        Some(Waiting {
            source: usize::from(packed as u8),
            dest: (packed >> 8) as u8,
            in_use: usize::from((packed >> 16) as u8),
            into_temp: (packed >> AWAIT_INTO_TEMP_SHIFT) & 1 != 0,
        })
    } else {
        waiting_at(vm, frame)
    };
    match waiting {
        Some(waiting) => park(vm, frame, &waiting, task),
        None => failure(vm, callers),
    }
}

/// Moves the registers of a waiting function to its record and removes the frame. Registers
/// that the instruction does not list hold leftovers, which must not stay alive that long.
fn park(vm: &mut Vm, frame: CallFrame, waiting: &Waiting, task: Option<Task>) -> Turn {
    let base = frame.reg_base() as usize;
    let source = vm.regs.get_mut(base + waiting.source);
    let operand = source.map(core::mem::take).unwrap_or_default();
    vm.root_temp(operand);
    // Creating the record can collect garbage. The frame still has all registers then, and once
    // it is gone nothing here allocates an object.
    let task = task.unwrap_or_else(|| {
        let promise = new_promise(vm);
        vm.root_temp(Value::from_object(promise));
        let index = vm.heap.generators.alloc_raw(GeneratorData::default());
        let mut header = ObjHeader::new(ObjectKind::Generator);
        header.payload = u64::from(index);
        let record = vm.rooted_alloc_object(SlabClass::Class0, header);
        vm.root_temp(Value::from_object(record));
        Task { record, promise }
    });
    let index = vm.heap.kind_payload_of(task.record).1;
    let end = (base + waiting.in_use).min(frame.reg_end() as usize);
    let captures = vm.open_upvals_top > frame.reg_base();
    vm.heap.generators.note_write(index);
    let registers = &mut vm.regs[base..end];
    // Later waits often need a few registers more than earlier ones.
    // The spare room saves most of them from moving the list again.
    let needed = registers.len().next_multiple_of(4);
    vm.heap.generators.mutate_bytes(index, |data| {
        let before_cap = data.saved.capacity();
        data.state = GeneratorState::SuspendedYield;
        data.closure = Some(frame.closure());
        data.pc = frame.pc();
        data.argc = frame.argc();
        data.reg = u16::from(waiting.dest);
        data.saved.clear();
        if before_cap < needed {
            data.saved.reserve_exact(needed);
        }
        data.saved.extend_from_slice(registers);
        // The result goes there on return, so what an earlier expression left must not stay.
        // The saved registers start at the frame base, so no header slot is in front of it.
        if waiting.into_temp
            && let Some(slot) = data.saved.get_mut(usize::from(waiting.dest))
        {
            *slot = Value::UNDEFINED;
        }
        let after_cap = data.saved.capacity();
        let delta = (after_cap != before_cap).then_some((
            before_cap * size_of::<Value>(),
            after_cap * size_of::<Value>(),
        ));
        ((), delta)
    });
    if captures {
        close_captured(vm, index, 0, frame.reg_base());
    }
    pop_frame_cleanup(vm, frame);
    Turn::Wait(task, operand)
}

/// Makes a waiting function the top frame again and returns the register for the awaited
/// value. The record keeps its list, since most functions that wait do so more than once.
#[cold]
#[inline(never)]
fn unpark_push_slow(vm: &mut Vm, closure: ObjectId, place: Place) -> Result<CallFrame, JsError> {
    let chunk = crate::vm::upvalue::closure_chunk_of_id(vm, closure);
    if let Some(chunk) = chunk {
        vm.ensure_resident(chunk)?;
    }
    push_suspended(vm, closure, place).ok_or_else(|| internal_error("chunk is not resident"))
}

fn unpark(vm: &mut Vm, record: ObjectId) -> Result<usize, JsError> {
    if vm.parked_gen.is_some() {
        crate::vm::iter::spill_parked(vm);
    }
    let index = vm.heap.kind_payload_of(record).1;
    let data = vm.heap.generators.get_raw(index);
    let position = data
        .filter(|data| data.state == GeneratorState::SuspendedYield)
        .and_then(|data| Some((data.closure?, data.pc, data.argc, data.reg)));
    let Some((closure, pc, argc, dest)) = position else {
        return Err(internal_error("async function is not waiting"));
    };
    let base = vm.register_top();
    let place = Place {
        pc,
        flags: FRAME_IS_INVOKE | FRAME_IS_GUARDED | FRAME_IS_ASYNC,
        ..Place::new(base, usize::from(argc))
    };
    let frame = match push_generator(vm, closure, place) {
        Some(frame) => frame,
        None => unpark_push_slow(vm, closure, place)?,
    };
    let mut captures = false;
    if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(index, Value::UNDEFINED)
    {
        let registers = &mut vm.regs[base..frame.reg_end() as usize];
        let count = data.saved.len().min(registers.len());
        registers[..count].copy_from_slice(&data.saved[..count]);
        registers[count..].fill(Value::UNDEFINED);
        data.saved.clear();
        data.state = GeneratorState::Executing;
        captures = data.has_upvalues();
    }
    if captures {
        reopen_captured(vm, index, base);
    }
    Ok(base + usize::from(dest))
}

/// Settles the promise of a function that has ended, or subscribes one that waits. The caller
/// has opened a root frame that holds `task`, and gets the promise.
fn finish(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, task: Option<Task>, turn: Turn) -> ObjectId {
    let outcome = match turn {
        Turn::Wait(Task { record, promise }, operand) => {
            let reaction = Reaction::Await {
                frame: record,
                promise,
            };
            wait_for(vm, host, operand, reaction);
            return promise;
        }
        Turn::Return(value) => Ok(value),
        Turn::Throw(reason) => Err(reason),
    };
    let (Ok(value) | Err(value)) = outcome;
    vm.root_temp(value);
    let promise = match task {
        Some(Task { record, promise }) => {
            // Free what the record holds now, before the next collection counts it as in use.
            let index = vm.heap.kind_payload_of(record).1;
            if let Some(mut data) = vm.heap.generators.get_raw_mut(index) {
                *data = GeneratorData {
                    state: GeneratorState::Completed,
                    ..GeneratorData::default()
                };
            }
            promise
        }
        None => new_promise(vm),
    };
    vm.root_temp(Value::from_object(promise));
    match outcome {
        Ok(value) => resolve_promise(vm, host, promise, value),
        Err(reason) => reject_promise(vm, host, promise, reason),
    }
    promise
}

#[inline(always)]
fn resume_async_fn_turn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    record: ObjectId,
    task: Option<Task>,
    outcome: Result<Value, Value>,
) -> Turn {
    let callers = vm.frames.len();
    let dest = match unpark(vm, record) {
        Ok(dest) => dest,
        Err(error) => return Turn::Throw(caught_value(vm, &error)),
    };
    match outcome {
        Ok(value) => vm.regs[dest] = value,
        Err(reason) => {
            let after = vm.frames.last().map_or(0, |frame| frame.pc());
            let thrown = raise_throw(vm, after.saturating_sub(2), reason);
            if matches!(thrown, OpResult::Unhandled) {
                return failure(vm, callers);
            }
        }
    }
    run(vm, host, callers, task)
}

/// Continues a function whose awaited promise settled. The job that calls this has opened
/// a root frame that holds everything in its reaction.
#[inline(never)]
pub(crate) fn resume_async_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    record: ObjectId,
    promise: ObjectId,
    outcome: Result<Value, Value>,
    guarded: bool,
) {
    let task = Some(Task { record, promise });
    if guarded {
        if vm.frames.len() >= crate::vm::frame::MAX_CALL_DEPTH {
            let reason = caught_value(vm, &stack_error());
            finish(vm, host, task, Turn::Throw(reason));
            return;
        }
        let turn = resume_async_fn_turn(vm, host, record, task, outcome);
        finish(vm, host, task, turn);
        return;
    }
    let Some(guard) = NativeCallGuard::enter(vm) else {
        let reason = caught_value(vm, &stack_error());
        finish(vm, host, task, Turn::Throw(reason));
        return;
    };
    let vm = &mut *guard.vm;
    let turn = VmRunGuard::run(vm, |vm| {
        resume_async_fn_turn(vm, host, record, task, outcome)
    });
    finish(vm, host, task, turn);
}

/// Calls an async function: runs it to its first `await` and returns its promise.
/// Only running out of stack fails here, since every other error rejects the promise.
pub(crate) fn call_async_fn(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    closure: ObjectId,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(guard) = NativeCallGuard::enter(vm) else {
        return Err(stack_error());
    };
    let vm = &mut *guard.vm;
    let Some(chunk) = crate::vm::upvalue::closure_chunk_of_id(vm, closure) else {
        return Err(internal_error("closure has no chunk"));
    };
    with_roots(vm, |vm| {
        let turn = VmRunGuard::run(vm, |vm| -> Result<Turn, JsError> {
            let callers = vm.frames.len();
            push_invoke_frame(vm, closure, chunk, this, args)?;
            vm.clear_leftovers(args.len());
            if let Some(frame) = vm.frames.last_mut() {
                frame.add_flags(FRAME_IS_ASYNC);
            }
            Ok(run(vm, host, callers, None))
        })?;
        Ok(Value::from_object(finish(vm, host, None, turn)))
    })
}

#[cfg(test)]
mod tests {
    use crate::{DefaultHost, Engine};

    fn run_async(body: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        let script = format!(
            "var __res = 'pending'; \
             (async () => {{ {body} }})().then(\
                v => {{ __res = String(v); }}, \
                e => {{ __res = 'ERR:' + e; }}\
              ); 0"
        );
        assert_eq!(engine.eval_script(&script).expect("start"), "0", "{body}");
        engine.eval_script("__res").expect("result")
    }

    #[test]
    fn inline_async_handoff_matches_v8_semantics() {
        let cases = [
            (
                r#"
var log = [];
async function leaf(x) { return x; }
async function worker(tag) {
  for (let i = 0; i < 3; i++) {
    log.push(tag + i);
    await leaf(tag + "1");
    await leaf({ v: tag + "2" });
  }
  return tag;
}
return Promise.all([worker("A"), worker("B")]).then(() => log.join(","));
"#,
                "A0,B0,A1,B1,A2,B2",
            ),
            (
                r#"
var tlog = [];
async function thenable() {
  return { then(resolve) { tlog.push("then"); resolve(42); } };
}
async function badThen() { return { get then() { throw new Error("boom"); } }; }
async function rejected() { return Promise.reject("rej"); }
async function pending() {
  return new Promise(r => queueMicrotask(() => r("pend")));
}
const nullProtoP = Object.setPrototypeOf(Promise.resolve(99), null);
async function nullProto() { return nullProtoP; }
const out = [];
out.push(await thenable());
out.push(tlog.join());
try { await badThen(); } catch (e) { out.push(e.message); }
try { await rejected(); } catch (e) { out.push(e); }
out.push(await pending());
out.push(Object.getPrototypeOf(await nullProto()) === null);
return out.join("|");
"#,
                "42|then|boom|rej|pend|true",
            ),
            (
                r#"
await 0;
async function leaf(v) { return v; }
var ctorGets = 0, thenCalls = 0;
const desc = Object.getOwnPropertyDescriptor(Promise.prototype, "constructor");
const origThen = Promise.prototype.then;
Object.defineProperty(Promise.prototype, "constructor", {
  get() { ctorGets++; return Promise; },
  configurable: true
});
Promise.prototype.then = function (a, b) {
  thenCalls++;
  return origThen.call(this, a, b);
};
let v;
try {
  v = await leaf(7);
  if (thenCalls !== 0) throw new Error("then called " + thenCalls);
} finally {
  Object.defineProperty(Promise.prototype, "constructor", desc);
  Promise.prototype.then = origThen;
}
return v + "," + ctorGets;
"#,
                "7,1",
            ),
            (
                r#"
var flog = [];
async function leaf(v) { return v; }
async function withFinally() {
  try {
    flog.push("try");
    return await leaf("ret");
  } finally {
    flog.push("fin:" + await leaf("done"));
  }
}
async function* agen() { yield await leaf(11); yield await leaf(22); }
const a = await withFinally();
const p = leaf(5);
const isPromise = p instanceof Promise;
const b = await p;
const ag = [];
for await (const v of agen()) ag.push(v);
return [a, flog.join(","), isPromise, b, ag.join(",")].join("|");
"#,
                "ret|try,fin:done|true|5|11,22",
            ),
            (
                r#"
async function leaf(v) { return v; }
let x = 1;
const bump = () => ++x;
const a = await leaf(bump());
const o = await leaf({ n: bump() });
const b = await leaf(o.n);
const c = await leaf(bump());
return [a, o.n, b, c].join(",");
"#,
                "2,3,3,4",
            ),
            (
                r#"
var flog = [];
async function leaf(v) { return v; }
async function bad() { throw "sync-boom"; }
async function* genFinally() {
  try {
    yield "g";
  } finally {
    flog.push("fin:" + await leaf("done"));
  }
}
const out = [];
try { await bad(); } catch (e) { out.push("caught:" + e); }
for await (const v of genFinally()) {
  out.push("yield:" + v);
  break;
}
out.push(flog.join(","));
return out.join("|");
"#,
                "caught:sync-boom|yield:g|fin:done",
            ),
            (
                r#"
async function bad() { throw "sync-boom"; }
await bad();
"#,
                "ERR:sync-boom",
            ),
            (
                r#"
async function leaf(v) { return v; }
async function withDead(x) {
  const dead = { n: x + 1 };
  const kept = dead.n;
  const r = await leaf(kept);
  let p = leaf(42);
  p = undefined;
  return String(r) + "," + String(await p);
}
return await withDead(9);
"#,
                "10,undefined",
            ),
        ];
        for (body, expected) in cases {
            assert_eq!(run_async(body), expected, "{body}");
        }
    }

    #[test]
    fn parked_async_fn_survives_young_and_full_gc() {
        let mut engine = Engine::new().expect("engine");
        let source = "var go, out = 'waiting'; const gate = new Promise(r => { go = r; }); \
            async function hold() { const obj = { tag: 17 }; let n = 1; const get = () => n; \
            n = 2; const v = await gate; return obj.tag + get() + v; } \
            hold().then(v => { out = String(v); }); 0";
        assert_eq!(engine.eval_script(source).expect("start"), "0");
        engine.realm_mut().vm.collect_young(&mut DefaultHost);
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        assert_eq!(engine.eval_script("go(23); 0").expect("settle"), "0");
        assert_eq!(engine.eval_script("out").expect("out"), "42");
        assert!(engine.realm().vm.heap.generators.accounting_exact());
    }
}
