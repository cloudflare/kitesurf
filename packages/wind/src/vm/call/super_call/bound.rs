// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! In-loop construction of bound functions and their slow-path delegation.
//! Unwinds the bound target directly so no throwaway object or bound frame is created.

use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::builtins::function::{BOUND_CELLS, FLAG_BOUND, FLAG_BOUND_ARGS};
use crate::compiler::bytecode::Entry;
use crate::heap::{FLAG_DYNAMIC_CTOR, FLAG_INLINE_UPVALS, ObjectKind, SlabClass, UpvalListId};
use crate::host::HostHooks;
use crate::value::{ChunkId, ObjectId, Value};

use super::super::super::dispatch_cold::Resume;
use super::super::super::frame::{FRAME_IS_CONSTRUCT, FRAME_IS_SAMPLED};
use super::super::super::instance_of::{
    CTOR_KIND_NATIVE_BASE, cache_ctor_entry, cached_ctor_slot, constructor_prototype_with_header,
    ctor_cache_target,
};
use super::super::super::{CallOutcome, Vm, call_cold};
use super::super::leave::PackedResume;
use super::super::start::{Place, Target, push, target_cached};
use super::super::{CallSite, fail_call, instance, read_call_args, store_pc};
use super::{ctor_ways, set_caller_pc};

const MAX_FAST_BOUND_ARGS: usize = 64;

#[derive(Clone, Copy)]
enum BoundArgs {
    None,
    Inline(Value),
    List(UpvalListId),
}

#[derive(Clone, Copy)]
struct BoundSite {
    base: usize,
    own: usize,
    args: BoundArgs,
    site: u64,
}

/// Enters a single-level bound JS constructor inside `run_u32` without a bound frame.
/// Bails out untouched for chains, built-ins, proxies, non-constructors, or wide frames.
#[inline(never)]
pub(super) fn push_construct_bound_slot(
    vm: &mut Vm,
    callee: ObjectId,
    index: u32,
    marks: u16,
    site: u64,
) -> PackedResume {
    let depth = vm.frames.len();
    let Some(caller) = vm.frames.last() else {
        return PackedResume::NONE;
    };
    if depth >= caller.call_depth(vm.heap.call_limit()) {
        return PackedResume::NONE;
    }
    let argc = (site >> 8) as u8;
    let (target_id, own, args) = if marks & FLAG_INLINE_UPVALS != 0 {
        let Some(target_id) = ObjectId::from_raw(index) else {
            return PackedResume::NONE;
        };
        if marks & FLAG_BOUND_ARGS == 0 {
            (target_id, 0, BoundArgs::None)
        } else {
            if 1 + usize::from(argc) > usize::from(u8::MAX) {
                return PackedResume::NONE;
            }
            let Some(&[_, arg0_bits]) = vm.heap.cells.get(callee.raw() as usize + 2) else {
                return PackedResume::NONE;
            };
            (target_id, 1, BoundArgs::Inline(Value(arg0_bits)))
        }
    } else {
        let Some(data) = vm.heap.closures.get_raw(index).copied() else {
            return PackedResume::NONE;
        };
        let Some(target_id) = data.env else {
            return PackedResume::NONE;
        };
        let own = if marks & FLAG_BOUND_ARGS == 0 {
            0
        } else {
            let Some(own) = vm
                .heap
                .upval_lists
                .slice(data.upvalues)
                .len()
                .checked_sub(BOUND_CELLS)
            else {
                return PackedResume::NONE;
            };
            if own == 0
                || own > MAX_FAST_BOUND_ARGS
                || own + usize::from(argc) > usize::from(u8::MAX)
            {
                return PackedResume::NONE;
            }
            own
        };
        (target_id, own, BoundArgs::List(data.upvalues))
    };
    let bound = BoundSite {
        base: caller.reg_base() as usize + usize::from(site as u8),
        own,
        args,
        site,
    };
    if let Some((cache_slot, proto_bits, slot_class)) = cached_ctor_slot(vm, target_id) {
        let tag = ((slot_class >> 24) & 0x7F) as u8;
        if tag >= CTOR_KIND_NATIVE_BASE {
            return PackedResume::NONE;
        }
        return push_bound_cached(vm, target_id, depth, cache_slot, proto_bits, tag, bound);
    }
    push_bound_miss(vm, target_id, bound)
}

#[inline(always)]
fn push_bound_cached(
    vm: &mut Vm,
    target_id: ObjectId,
    depth: usize,
    cache_slot: usize,
    proto_bits: u64,
    tag: u8,
    bound: BoundSite,
) -> PackedResume {
    let class = SlabClass::from_u8(tag).unwrap_or(SlabClass::Class4);
    let proto = Value(proto_bits).as_object();
    #[cfg(not(feature = "gc_zeal"))]
    let inst = vm.heap.alloc_ordinary_empty_fast(class, proto);
    #[cfg(feature = "gc_zeal")]
    let inst = vm.alloc_ordinary_empty(class, proto);
    let Some((chunk, entry, body, code, upvals, upvals_len)) = ctor_cache_target(vm, cache_slot)
    else {
        return PackedResume::NONE;
    };
    let a = bound.site as u8;
    let argc = (bound.site >> 8) as u8;
    let resume_pc = (bound.site >> 32) as u32;
    if let Some(caller) = vm.frames.get_mut(depth - 1) {
        caller.set_pc_with_upvals_len(resume_pc, super::super::super::slot::active_upvals_len());
    }
    let target = Target {
        chunk,
        closure: target_id,
        entry,
        body,
        code,
        upvals,
        upvals_len,
    };
    let place = Place {
        ret_dst: u16::from(a),
        flags: FRAME_IS_CONSTRUCT,
        ..Place::new(bound.base, bound.own + usize::from(argc))
    };
    let frame = push(vm, &target, place);
    write_bound_ctor_regs(
        vm,
        bound.base,
        bound.own,
        usize::from(argc),
        bound.args,
        Value::from_object(inst),
    );
    PackedResume::some(Resume::at_code(vm, &frame, code))
}

#[cold]
#[inline(never)]
fn push_bound_miss(vm: &mut Vm, target_id: ObjectId, bound: BoundSite) -> PackedResume {
    let raw = target_id.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(raw..raw + 2) else {
        return PackedResume::NONE;
    };
    let word3 = g1[1];
    if (word3 >> 16) & 0xFF != ObjectKind::Closure as u64 {
        return PackedResume::NONE;
    }
    let t_marks = word3 as u16;
    if t_marks & (FLAG_NON_CONSTRUCTIBLE | FLAG_BOUND | FLAG_DYNAMIC_CTOR) != 0 {
        return PackedResume::NONE;
    }
    let t_payload = g1[0];
    let t_index = t_payload as u32;
    let Some(t_chunk) = core::num::NonZeroU32::new((t_payload >> 32) as u32).map(ChunkId::new)
    else {
        return PackedResume::NONE;
    };
    let ways = ctor_ways(t_marks);
    let Some(target) = target_cached(vm, target_id, t_index, t_chunk, t_marks) else {
        return PackedResume::NONE;
    };
    if !target.entry.has(ways) {
        return PackedResume::NONE;
    }
    let (this, sampled) = if target.entry.has(Entry::CONSTRUCTS_DERIVED) {
        let sampled = match constructor_prototype_with_header(vm, target_id, g0, g1) {
            Some(Some(proto)) => instance::sampled_flag(vm, proto),
            _ => FRAME_IS_SAMPLED,
        };
        (Value::EMPTY, sampled)
    } else {
        let Some(proto) = constructor_prototype_with_header(vm, target_id, g0, g1) else {
            return PackedResume::NONE;
        };
        let (this, sampled, class) =
            instance::create_inline_with_class(vm, proto.or(vm.intrinsics.object_proto));
        if sampled == 0
            && let Some(proto_id) = proto
        {
            cache_ctor_entry(
                vm,
                target_id,
                proto_id,
                class,
                target.chunk,
                target.entry,
                target.body,
                target.code,
                target.upvals,
                target.upvals_len,
            );
        }
        (this, sampled)
    };
    let a = bound.site as u8;
    let argc = (bound.site >> 8) as u8;
    let resume_pc = (bound.site >> 32) as u32;
    set_caller_pc(vm, resume_pc);
    let place = Place {
        ret_dst: u16::from(a),
        flags: FRAME_IS_CONSTRUCT | sampled,
        ..Place::new(bound.base, bound.own + usize::from(argc))
    };
    let frame = push(vm, &target, place);
    write_bound_ctor_regs(
        vm,
        bound.base,
        bound.own,
        usize::from(argc),
        bound.args,
        this,
    );
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[inline(always)]
fn write_bound_ctor_regs(
    vm: &mut Vm,
    base: usize,
    own: usize,
    argc: usize,
    args: BoundArgs,
    this: Value,
) {
    if own > 0 {
        match argc {
            0 => {}
            1 => vm.regs[base + 1 + own] = vm.regs[base + 1],
            2 => {
                let a0 = vm.regs[base + 1];
                let a1 = vm.regs[base + 2];
                vm.regs[base + 1 + own] = a0;
                vm.regs[base + 1 + own + 1] = a1;
            }
            _ => vm
                .regs
                .copy_within(base + 1..base + 1 + argc, base + 1 + own),
        }
        match args {
            BoundArgs::None => {}
            BoundArgs::Inline(value) => vm.regs[base + 1] = value,
            BoundArgs::List(upvalues) => {
                let cells = vm.heap.upval_lists.slice(upvalues);
                for (i, cell) in cells.iter().skip(BOUND_CELLS).enumerate() {
                    let value = vm
                        .heap
                        .upvalues
                        .get_raw(cell.raw())
                        .map_or(Value::UNDEFINED, |upval| upval.value());
                    vm.regs[base + 1 + i] = value;
                }
            }
        }
    }
    vm.regs[base] = this;
}

/// Unwinds a bound function on the slow `Construct` path without a throwaway instance.
/// Relies on the caller's `not a constructor` check to preserve source-site messages.
#[cold]
#[inline(never)]
pub(crate) fn construct_bound_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: ObjectId,
    site: CallSite,
) -> CallOutcome {
    store_pc(vm, site.resume_pc);
    let args = read_call_args(vm, site.caller_base + usize::from(site.a) + 1, site.argc);
    match call_cold::construct_value(vm, host, Value::from_object(callee), &args) {
        Ok(value) => CallOutcome::Value(value),
        Err(error) => fail_call(vm, site.instr_pc, error),
    }
}

#[cfg(test)]
mod tests {
    use crate::counters::{Event, total};

    #[test]
    fn bound_construct_fast_path_stays_in_loop() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "function Fn(a, b, c, d, e) { \
                   this.sum = (a || 0) + (b || 0) + (c || 0) + (d || 0) + (e || 0); \
                   this.ok = new.target === Fn; \
                 } \
                 class Cls { \
                   constructor(a, b, c, d, e) { \
                     this.sum = (a || 0) + (b || 0) + (c || 0) + (d || 0) + (e || 0); \
                     this.ok = new.target === Cls; \
                   } \
                 } \
                 class Der extends Cls { \
                   constructor(a, b) { \
                     super(a, b); this.z = 3; this.dok = new.target === Der; \
                   } \
                 } \
                 class WithFields { \
                   x = 10; \
                   constructor(a, b) { this.v = this.x + a + b; } \
                 } \
                 const fn0 = Fn.bind(null); \
                 const fn1 = Fn.bind(null, 1); \
                 const fn3 = Fn.bind(null, 1, 2, 3); \
                 const cls0 = Cls.bind(null); \
                 const cls2 = Cls.bind(null, 1, 2); \
                 const drv1 = Der.bind(null, 4); \
                 const fld1 = WithFields.bind(null, 5); \
                 let sum = 0; \
                 let ok = true; \
                 function step(i) { \
                   const a = new fn0(i, 2); \
                   const b = new fn1(i); \
                   const c = new fn3(i); \
                   const d = new cls0(i, 2); \
                   const e = new cls2(i, 9); \
                   const f = new cls2(i, 8, 9); \
                   const g = new drv1(i); \
                   const h = new fld1(i); \
                   sum += a.sum + b.sum + c.sum + d.sum + e.sum + f.sum + g.sum \
                     + g.z + h.v; \
                   ok = ok && a.ok && b.ok && c.ok && d.ok && e.ok && f.ok && g.dok \
                     && (g instanceof Cls) && (h instanceof WithFields); \
                 } \
                 step(0);",
            )
            .expect("setup");
        let before_runs = total(Event::NestedRun);
        let before_args = total(Event::ArgumentsObject);
        let result = engine
            .eval_script("for (let i = 1; i < 20; i++) step(i); sum + '|' + ok")
            .expect("script");
        assert_eq!(result, "2820|true");
        if !cfg!(feature = "gc_zeal") {
            assert_eq!(total(Event::NestedRun) - before_runs, 1);
            assert_eq!(total(Event::ArgumentsObject) - before_args, 0);
        }
    }

    #[test]
    fn bound_construct_handles_prototype_mutation_upvalues_and_many_args() {
        let result = crate::eval_fresh(
            "(() => { \
                let cap = 100; \
                function G(a, b) { this.v = cap + a.n + b.n; } \
                const BG = G.bind(null, { n: 5 }); \
                const custom = { tag: 'custom' }; \
                let ok = true; \
                for (let i = 0; i < 15; i++) { \
                  const o = new BG({ n: i }); \
                  ok = ok && o.v === 105 + i \
                    && Object.getPrototypeOf(o) === G.prototype; \
                } \
                G.prototype = custom; \
                const o2 = new BG({ n: 2 }); \
                ok = ok && o2.v === 107 && Object.getPrototypeOf(o2) === custom \
                  && o2.tag === 'custom'; \
                G.prototype = 42; \
                const o3 = new BG({ n: 3 }); \
                ok = ok && o3.v === 108 \
                  && Object.getPrototypeOf(o3) === Object.prototype; \
                function Many() { \
                  let s = 0; \
                  for (let i = 0; i < arguments.length; i++) s += arguments[i]; \
                  this.s = s; \
                } \
                const BMany = Many.bind(null, ...Array(70).fill(1)); \
                const o4 = new BMany(2, 3); \
                return [ok, o4.s, o4 instanceof Many].join('|'); \
            })()",
        )
        .expect("script");
        assert_eq!(result, "true|75|true");
    }
}
