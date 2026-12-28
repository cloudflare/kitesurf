// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fallbacks, calls that leave compiled code, and single instructions done by the interpreter.
use super::*;

impl Rt {
    /// Tests let guards fail at random.
    pub(super) fn next_random_failure(&mut self) {
        if self.stress {
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 17;
            self.seed ^= self.seed << 5;
            unsafe { poke32(area() + AREA_STRESS, 1 + self.seed % self.spacing) };
        }
    }
}
/// Interprets the frame at `depth` until it returns.
pub(super) fn resume(depth: usize) -> u64 {
    let vm = vm();
    loop {
        if let crate::vm::RunStep::Return(value) = vm.run_bytecode(host()) {
            if let Some(error) = vm.pending_error.take() {
                vm.pending_throw = Some(vm::error_value(vm, &error));
            }
            debug_assert!(vm.frames.len() == depth);
            return if vm.pending_throw.is_some() {
                SENTINEL
            } else {
                value.to_bits()
            };
        }
    }
}
pub(super) fn frame_for(
    f: u32,
    closure: u32,
    pc: u32,
    base: u32,
    ret: u16,
    argc: u16,
    flags: u16,
) -> CallFrame {
    let m = &rt().meta.fns[f as usize];
    let closure_id = ObjectId::from_raw(closure).expect("closure id");
    let chunk = ChunkId::new_checked(rt().fns[f as usize].chunk)
        .or_else(|| crate::vm::upvalue::closure_chunk_of_id(vm(), closure_id))
        .expect("a running function has a chunk");
    CallFrame::new(
        chunk,
        closure_id,
        pc,
        base,
        ret,
        argc,
        flags | if m.strict { FRAME_IS_STRICT } else { 0 },
        u16::MAX,
        base + u32::from(m.max_regs),
        0,
        0,
        0,
    )
}
/// An assumption failed. The registers are back in memory; the interpreter finishes the call.
#[unsafe(no_mangle)]
pub extern "C" fn h_deopt(base: u32, depth: u32, closure: u32, id: u32) -> u64 {
    let _awake = awake();
    let r = rt();
    let vm = vm();
    // Every guard leaves its number plus one.
    let failed = unsafe { peek32(area() + AREA_WHY) }.wrapping_sub(1);
    unsafe { poke32(area() + AREA_WHY, 0) };
    let given = unsafe { peek32(area() + AREA_ARGC) } as u16;
    if let Some(n) = r.failures.get_mut(failed as usize) {
        *n += 1;
    }
    r.next_random_failure();
    if r.stress {
        r.recent.truncate(15);
        r.recent.push_front((id, failed));
    }
    let d = &r.meta.deopts[id as usize];
    for f in &d.frames {
        let Some(chunk) = ChunkId::new_checked(r.fns[f.f as usize].chunk) else {
            continue;
        };
        if let Err(error) = vm.gale_ready(chunk, Late::Fallback) {
            return native_result(Err(error));
        }
        if let Some(body) = vm.chunks.get_mut(chunk).and_then(|c| c.as_resident_mut()) {
            body.warm_ics();
        }
    }
    vm.frames.truncate(depth as usize);
    for (i, f) in d.frames.iter().enumerate() {
        let id = match i {
            0 => closure,
            _ if r.meta.fns[f.f as usize].single => unsafe {
                peek32(r.meta.fns[f.f as usize].env + 4)
            },
            _ => unsafe { peek32(area() + AREA_CLOSURES + 4 * i as u32) },
        };
        let mut frame = frame_for(
            f.f,
            id,
            f.pc,
            base + f.win,
            f.ret,
            if i == 0 && r.meta.fns[f.f as usize].counts {
                given
            } else {
                f.argc
            },
            if i == 0 { FRAME_IS_INVOKE } else { 0 },
        );
        if f.construct {
            let mut cold = CallFrameCold::new();
            cold.new_target = Value::from_object(frame.closure());
            frame.set_cold_idx(vm.cold_frames.len() as u16);
            frame.add_flags(FRAME_IS_CONSTRUCT | FRAME_HAS_COLD);
            vm.cold_frames.push(cold);
        }
        vm.gale_note_regs_high(frame.reg_end() as usize);
        vm.frames.push(frame);
        vm::complete_frame(vm, vm.frames.len() - 1);
        if vm.gale.counts {
            let depth = vm.frames.len();
            r.why_at.resize(r.why_at.len().max(depth + 1), 0);
            r.why_at[depth] = work::FELL_BACK + failed;
        }
    }
    super::pure::restore_forin(vm, base, &d.frames, &r.meta.fns);
    // The callee an upvalue holds may be bound by now.
    let guard = r.meta.guards.get(failed as usize);
    if guard.is_some_and(|g| &*g.why == "callee changed") {
        for f in &d.frames {
            for up in r.meta.fns[f.f as usize].ups.clone() {
                let at = unsafe { peek32(up.addr) };
                if up.expect != Expect::Any && at != 0 {
                    let raw = at / size_of::<Option<UpvalueCell>>() as u32;
                    let value = vm
                        .heap
                        .upvalues
                        .get_raw(raw)
                        .map_or(Value::UNDEFINED, |cell| cell.value());
                    let ok = vm.gale_expected(value, up.expect);
                    unsafe { poke32(up.addr + UP_OK, u32::from(ok)) };
                }
            }
        }
    }
    let outer = d.frames[0].f as usize;
    if vm.gale.counts {
        *r.blame.entry((outer as u32, failed)).or_default() += 1;
    }
    let s = &mut r.fns[outer];
    s.deopts += 1;
    let call = &mut r.calls[outer + 2];
    if !r.stress && s.deopts > 200 && s.deopts > (s.entered + call.entered) / 8 {
        s.off = true;
        call.table = 0;
    }
    if vm.gale.curious.is_empty() && vm.gale_curious(failed) {
        let chunks = d.frames.iter().map(|f| r.fns[f.f as usize].chunk);
        vm.gale_looks_at(chunks.filter_map(ChunkId::new_checked).collect());
        r.watching = 1500;
        let result = resume(depth as usize);
        vm.gale_looks_away();
        return result;
    }
    resume(depth as usize)
}
/// Something called from the frame at `depth` threw. Its handler runs in the interpreter.
#[unsafe(no_mangle)]
pub extern "C" fn h_unwind(depth: u32) -> u64 {
    let _awake = awake();
    let vm = vm();
    // A built-in that throws has already looked for a handler.
    match rt().threw.take() {
        Some(true) => return unwound(OpResult::Caught, depth),
        Some(false) => return unwound(OpResult::Unhandled, depth),
        None => {}
    }
    (depth as usize..vm.frames.len()).for_each(|at| vm::complete_frame(vm, at));
    let pc = vm.frames.last().map_or(0, |f| f.pc()).saturating_sub(1);
    unwound(vm::propagate(vm, pc), depth)
}
pub(super) fn unwound(result: OpResult, depth: u32) -> u64 {
    match result {
        OpResult::Caught => {
            let vm = vm();
            for at in depth as usize..vm.frames.len() {
                vm::complete_frame(vm, at);
            }
            resume(depth as usize)
        }
        _ => {
            let vm = vm();
            if let Some(error) = vm.pending_error.take() {
                vm.pending_throw = Some(vm::error_value(vm, &error));
            }
            SENTINEL
        }
    }
}
/// The helper already unwound; `ret` is what the compiled function must return.
pub(super) fn finish(result: OpResult, depth: u32) -> i32 {
    let bits = unwound(result, depth);
    unsafe { poke64(area() + AREA_RET, bits) };
    -1
}

pub(super) fn trace(what: &'static str) {
    if let Some(t) = rt().trace.as_mut()
        && let Some(f) = vm().frames.last()
    {
        *t.entry((f.chunk().0.get(), f.pc(), what)).or_default() += 1;
    }
}
const MAX_BOUND_LAYERS: usize = 8;
const MAX_BOUND_ARGS: usize = 8;
/// Reads a 64-bit word from linear memory.
#[inline(always)]
unsafe fn peek64(addr: u32) -> u64 {
    unsafe { *(addr as usize as *const u64) }
}
/// Calls a compiled target behind a bound function directly, else `None` for the general path.
#[cold]
#[inline(never)]
fn bound_compiled_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    at: usize,
    argc: usize,
) -> Option<u64> {
    use crate::builtins::function::{BOUND_CELLS, FLAG_BOUND};
    let mut current = vm.regs[at].as_object()?;
    let header = vm.heap.header(current);
    if header.kind != ObjectKind::Closure || header.flags & FLAG_BOUND == 0 {
        return None;
    }
    let mut args = [Value::UNDEFINED; MAX_BOUND_ARGS];
    let mut bound_count = 0usize;
    let mut this = Value::UNDEFINED;
    let mut layers = 0usize;
    let target = loop {
        let header = vm.heap.header(current);
        if header.kind != ObjectKind::Closure || header.flags & FLAG_BOUND == 0 {
            break current;
        }
        if layers == MAX_BOUND_LAYERS {
            return None;
        }
        layers += 1;
        let data = *vm.heap.closures.get_raw(header.payload as u32)?;
        let cells = vm.heap.upval_lists.slice(data.upvalues);
        if cells.len() < BOUND_CELLS {
            return None;
        }
        let read = |raw: u32| vm.heap.upvalues.get_raw(raw).map(|cell| cell.value());
        let next_target = data.env?;
        this = match data.home {
            Some(object) => Value::from_object(object),
            None => read(cells[1].raw())?,
        };
        let own = cells.len() - BOUND_CELLS;
        if own > MAX_BOUND_ARGS - bound_count {
            return None;
        }
        if own > 0 {
            args.copy_within(0..bound_count, own);
            for (slot, cell) in args[..own].iter_mut().zip(&cells[BOUND_CELLS..]) {
                *slot = read(cell.raw())?;
            }
            bound_count += own;
        }
        current = next_target;
    };
    let header = vm.heap.header(target);
    if header.kind != ObjectKind::Closure || header.flags & crate::heap::FLAG_CTOR != 0 {
        return None;
    }
    let chunk = crate::vm::upvalue::closure_chunk(header)?;
    let known = vm.gale_fn_of(chunk);
    if known < 2 {
        return None;
    }
    let f = known - 2;
    let (entry, off, max_regs) = {
        let r = rt();
        let entry = r.calls.get(f as usize + 2).copied()?;
        let off = r.fns.get(f as usize)?.off;
        (entry, off, r.meta.fns.get(f as usize)?.max_regs)
    };
    let total = bound_count + argc;
    if off
        || entry.table == 0
        || entry.flags & CALL_COUNTS != 0
        || (entry.closure != 0 && entry.closure != target.raw())
        || total > usize::from(entry.most)
    {
        return None;
    }
    if entry.flags & CALL_NEEDS_OBJECT != 0 {
        if this.is_undefined() || this.is_null() {
            this = Value::from_object(vm.global_object?);
        } else if !this.is_object() {
            return None;
        }
    }
    let depth = vm.frames.len();
    if depth == 0
        || depth + 1 >= DEPTH_LIMIT
        || vm.native_depth >= NESTING_LIMIT
        || vm.heap.call_limit() == 0
    {
        return None;
    }
    let params = usize::from(entry.params);
    let slots = 1 + total.max(params);
    let end = vm.register_top();
    let base = end;
    if base + slots >= REGS_CAP || base + usize::from(max_regs) + 300 >= REGS_CAP {
        return None;
    }
    vm.claim_registers(base + slots);
    vm.regs[base] = this;
    vm.regs
        .copy_within(at + 2..at + 2 + argc, base + 1 + bound_count);
    vm.regs[base + 1..base + 1 + bound_count].copy_from_slice(&args[..bound_count]);
    if total < params {
        vm.regs[base + 1 + total..base + 1 + params].fill(Value::UNDEFINED);
    }
    let table = entry.table;
    let r = rt();
    r.calls[f as usize + 2].entered += 1;
    r.vm = vm;
    let host_ptr: *mut dyn HostHooks<Vm> = host;
    r.host = Some(unsafe {
        core::mem::transmute::<*mut dyn HostHooks<Vm>, *mut (dyn HostHooks<Vm> + 'static)>(host_ptr)
    });
    // SAFETY: linking put functions of this type into the table.
    let run: extern "C" fn(u32, u32, u32) -> u64 = unsafe { core::mem::transmute(table as usize) };
    let bits = run(base as u32, depth as u32, target.raw());
    if let Some(frame) = vm.frames.last_mut() {
        frame.set_reg_end(end as u32);
    }
    Some(bits)
}
/// Materializes a bound function for an escaped or deopted virtual bind, else `SENTINEL`.
#[unsafe(no_mangle)]
pub extern "C" fn h_bind_fn(target: u64, this_arg: u64, scratch_at: u32, count: u32) -> u64 {
    let vm = vm();
    let Some(id) = Value::from_bits(target).as_object() else {
        return SENTINEL;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure
        || header.flags & crate::builtins::function::FLAG_BOUND != 0
    {
        return SENTINEL;
    }
    let count = count as usize;
    if count > MAX_BOUND_ARGS {
        return SENTINEL;
    }
    let mut args = [Value::UNDEFINED; MAX_BOUND_ARGS + 1];
    args[0] = Value::from_bits(this_arg);
    for (k, slot) in args[1..1 + count].iter_mut().enumerate() {
        // SAFETY: compiled code spilled `count` Values at `scratch_at` in linear memory.
        *slot = Value::from_bits(unsafe { peek64(scratch_at + 8 * k as u32) });
    }
    let Some(proto) = vm.intrinsics.function_proto else {
        return SENTINEL;
    };
    let Some(atom) = vm.atoms.find_bytes(b"bind") else {
        return SENTINEL;
    };
    let Some(entry) = crate::builtins::object::own_entry(vm, proto, atom) else {
        return SENTINEL;
    };
    if entry.flags.is_accessor() {
        return SENTINEL;
    }
    let Some(bind) = entry.value.as_object() else {
        return SENTINEL;
    };
    let bh = vm.heap.header(bind);
    if bh.kind != ObjectKind::NativeFn {
        return SENTINEL;
    }
    let Some(native) = vm.natives.get(bh.aux_u32 as usize).copied() else {
        return SENTINEL;
    };
    if rt().host.is_none() {
        return SENTINEL;
    }
    let host = host();
    match native.call(vm, host, bind, Value::from_bits(target), &args[..1 + count]) {
        Ok(value) => value.to_bits(),
        Err(_) => SENTINEL,
    }
}
/// Calls whatever register `at` holds, with `this` and arguments after it.
#[unsafe(no_mangle)]
pub extern "C" fn h_call(at: u32, argc: u32) -> u64 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    vm.safe_point(host);
    rt().helper_calls[0] += 1;
    if rt().look != 0 {
        vm.gale_look();
    }
    trace("call");
    let (at, argc) = (at as usize, argc as usize);
    let callee = vm.regs[at];
    if let Some(id) = callee.as_object() {
        let h = vm.heap.header(id);
        if h.kind == ObjectKind::Closure
            && h.flags & crate::builtins::function::FLAG_BOUND != 0
            && let Some(bits) = bound_compiled_call(vm, host, at, argc)
        {
            return bits;
        }
    }
    if rt().trace.is_some()
        && let Some(id) = callee.as_object()
        && vm.heap.kind_of(id) == ObjectKind::NativeFn
    {
        let name = vm
            .natives
            .get(vm.heap.header(id).aux_u32 as usize)
            .and_then(|n| vm.atoms.resolve(n.name))
            .unwrap_or("?")
            .to_owned();
        trace(format!("native {name}").leak());
    }
    let (callee, at, argc) = match vm::begin_call(vm, host, at, argc) {
        vm::Called::Value(value) => return value.to_bits(),
        vm::Called::Threw(caught) => {
            rt().threw = Some(caught);
            return SENTINEL;
        }
        // The function behind `call` can have other arguments than the call.
        vm::Called::Function(id, at, argc) => {
            if let Some(bits) = vm.gale_enter(host, id, at + 1, argc) {
                return bits;
            }
            (Value::from_object(id), at, argc)
        }
        vm::Called::Other => (callee, at, argc),
    };
    if !vm::is_callable(vm, callee) {
        // The error names the callee as the script does.
        vm.gale_places(1);
        let pc = vm.frames.last().map_or(0, |f| f.pc()).saturating_sub(1);
        let error = vm::not_a_function(vm, pc, callee);
        let caught = matches!(vm::raise_error(vm, pc, error), OpResult::Caught);
        rt().threw = Some(caught);
        return SENTINEL;
    }
    let args: smallvec::SmallVec<[Value; 8]> = vm.regs[at + 2..at + 2 + argc].into();
    let this = vm.regs[at + 1];
    native_result(vm.call_value(callee, this, &args, host))
}
/// `f.apply(x, arguments)` in the top frame, with `apply`, `f` and `x` from register `at`. Returns
/// `EMPTY` and has done nothing when that is another `apply`, or `f` no function.
#[unsafe(no_mangle)]
pub extern "C" fn h_apply(at: u32) -> u64 {
    let vm = vm();
    let at = at as usize;
    let end = vm.register_top();
    let Some(argc) = vm::passes_arguments(vm, at) else {
        return Value::EMPTY.to_bits();
    };
    let result = h_call(at as u32, argc as u32);
    if let Some(frame) = vm.frames.last_mut().filter(|_| result != SENTINEL) {
        frame.set_reg_end(end as u32);
    }
    result
}
pub(super) fn native_result(r: Result<Value, JsError>) -> u64 {
    match r {
        Ok(v) => v.to_bits(),
        Err(e) => {
            let vm = vm();
            vm.pending_throw = Some(match vm.take_thrown_value(&e) {
                Some(v) => v,
                None => vm::error_value(vm, &e),
            });
            SENTINEL
        }
    }
}
/// `receiver.name(...)` with the receiver in register `at + 1`.
#[unsafe(no_mangle)]
pub extern "C" fn h_call_method(at: u32, argc: u32, name: u32) -> u64 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    vm.safe_point(host);
    rt().helper_calls[11] += 1;
    if rt().look != 0 {
        vm.gale_look();
    }
    let receiver = vm.regs[at as usize + 1];
    let callee = if name & (1 << 31) != 0 {
        let ic = (name & 0x7FFF_FFFF) as usize;
        let Some(&frame) = vm.frames.last() else {
            return native_result(Err(crate::vm::property::type_error(
                "method cache out of range",
            )));
        };
        let chunk = frame.chunk();
        if vm::is_stub(vm, chunk)
            && let Err(error) = vm.gale_ready(chunk, Late::Instruction)
        {
            return native_result(Err(error));
        }
        if let Some(body) = vm.chunks.get_mut(chunk).and_then(|c| c.as_resident_mut()) {
            body.warm_ics();
        }
        let dest = crate::vm::frame::METHOD_GET_DST | (at - frame.reg_base()) as u16;
        match crate::vm::ic::get_prop_ic(
            vm,
            host,
            chunk,
            ic,
            receiver,
            frame.pc().saturating_sub(1),
            dest,
        ) {
            OpResult::Value(v) => v,
            OpResult::Caught => {
                rt().threw = Some(true);
                return SENTINEL;
            }
            OpResult::Unhandled => {
                rt().threw = Some(false);
                return SENTINEL;
            }
        }
    } else {
        let atom = atom_of(name);
        let known = match caches::h_get_any(receiver.to_bits(), name) {
            SENTINEL => vm::peek_property(vm, receiver, atom),
            bits => Some(Value::from_bits(bits)),
        };
        match known {
            Some(v) => v,
            None => match vm::get_property(vm, host, receiver, atom) {
                Ok(v) => v,
                Err(e) => return native_result(Err(e)),
            },
        }
    };
    vm.gale_note_regs_high(at as usize + 1);
    vm.regs[at as usize] = callee;
    h_call(at, argc)
}
/// `new` with the constructor in register `at` and arguments after it.
#[unsafe(no_mangle)]
pub extern "C" fn h_construct(at: u32, argc: u32) -> u64 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    vm.safe_point(host);
    rt().helper_calls[1] += 1;
    if rt().look != 0 {
        vm.gale_look();
    }
    trace("construct");
    let (at, argc) = (at as usize, argc as usize);
    let callee = vm.regs[at];
    if let Some(id) = callee.as_object()
        && let Some(bits) = vm.gale_construct(host, id, at, argc)
    {
        return bits;
    }
    let args: smallvec::SmallVec<[Value; 8]> = vm.regs[at + 1..at + 1 + argc].into();
    native_result(vm::construct_from_native(vm, host, callee, &args))
}

pub(super) fn op_name(word: u32) -> &'static str {
    let op = decode_op(word);
    if op == Opcode::Ext {
        return format!("{:?}", ExtOp::from_byte(decode_a(word))).leak();
    }
    format!("{op:?}").leak()
}
/// Decrements `rt().op_depth` when an `h_op` call exits, even on unwind.
struct OpDepthGuard;
impl Drop for OpDepthGuard {
    fn drop(&mut self) {
        let r = rt();
        r.op_depth = r.op_depth.saturating_sub(1);
    }
}
/// Runs the instruction at `pc` of the top frame on registers in memory. Returns the next pc, or -1
/// after unwinding.
#[unsafe(no_mangle)]
pub extern "C" fn h_op(base: u32, depth: u32, pc: u32) -> i32 {
    let _awake = awake();
    let (vm, host) = (vm(), host());
    rt().op_depth = rt().op_depth.saturating_add(1);
    let _depth_guard = OpDepthGuard;
    vm.safe_point(host);
    rt().helper_calls[2] += 1;
    if rt().look != 0 {
        vm.gale_look();
    }
    let chunk = vm
        .frames
        .last()
        .expect("the frame of the instruction")
        .chunk();
    let stub = vm::is_stub(vm, chunk);
    if stub && let Err(error) = vm.gale_ready(chunk, Late::Instruction) {
        return finish(vm::raise_error(vm, pc, error), depth);
    }
    if stub || rt().trace.is_some() {
        let word = vm
            .chunks
            .get(chunk)
            .and_then(|c| c.as_resident())
            .map_or(0, |b| b.code[pc as usize]);
        if stub {
            *rt().late_for.entry(op_name(word)).or_default() += 1;
        }
        trace(op_name(word));
    }
    match vm::exec_one(vm, host, base as usize, pc) {
        Ok(next) => next as i32,
        Err(result) => finish(result, depth),
    }
}
/// Somebody asked to look at the heap. The registers and frames are in memory.
#[unsafe(no_mangle)]
pub extern "C" fn h_gc() {
    let _awake = awake();
    if !cfg!(feature = "gc_zeal") {
        return vm().safe_point(host());
    }
    if vm().heap.gc_count() & 1 == 0 {
        vm().collect_garbage(host());
    } else {
        vm().collect_young(host());
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn h_close(base: u32) {
    vm::close_upvalues(vm(), base);
}
