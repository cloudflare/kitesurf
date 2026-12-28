// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls that compiled code hands over. They take the interpreter's short ways, but no frame may
//! be left for a loop, because there is none.

use super::native::{self, Native, Shortcut};
use super::{CallSite, forward};
use crate::atom::Atom;
use crate::builtins::array::array_ctor;
use crate::builtins::number::is_construct_call;
use crate::builtins::regexp::{exec_or_test_shortcut, regexp_protocol};
use crate::builtins::symbol::{SYMBOL_SPECIES, SYMBOL_TO_STRING_TAG};
use crate::heap::{
    ElementsKind, FLAG_EXOTIC, FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjHeader, ObjectKind, SlabClass,
};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::gale::engine::Quiet;
use crate::vm::indexed_ops::Ran;
use crate::vm::packed::Packed;
use crate::vm::property::is_callable;
use crate::vm::Vm;

pub(crate) enum Called {
    Value(Value),
    /// It threw, and the frames were unwound to a handler if this holds.
    Threw(bool),
    /// This has to be called, with this window in the registers.
    Function(ObjectId, usize, usize),
    /// Nothing happened yet.
    Other,
}

/// Calls the built-in function in register `at`, or finds the function behind `call`, `apply` and
/// bound functions. The top frame is that of the caller.
pub(crate) fn begin(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, at: usize, argc: usize) -> Called {
    let Some(frame) = vm.frames.last().copied() else {
        return Called::Other;
    };
    let caller_base = frame.reg_base() as usize;
    let pc = frame.pc();
    let (Ok(a), Ok(argc)) = (u8::try_from(at - caller_base), u8::try_from(argc)) else {
        return Called::Other;
    };
    let mut site = CallSite {
        caller_base,
        a,
        argc,
        instr_pc: pc.saturating_sub(1),
        resume_pc: pc,
    };
    let Some(mut callee) = vm.regs[at].as_object() else {
        return Called::Other;
    };
    for _ in 0..8 {
        let Some((target, next)) = forward::forwarded(vm, callee, site) else {
            break;
        };
        site = next;
        match target {
            forward::Target::Closure { id, .. } => {
                return Called::Function(id, site.window(), usize::from(site.argc));
            }
            forward::Target::Native(native) if !native.forwards() => {
                return call_native(vm, host, native, site);
            }
            forward::Target::Native(native) => callee = native.callee(),
            forward::Target::Other(id) => callee = id,
        }
    }
    if let Some(native) = Native::find(vm, callee)
        && !native.forwards()
    {
        return call_native(vm, host, native, site);
    }
    Called::Function(callee, site.window(), usize::from(site.argc))
}

#[inline(always)]
fn call_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    native: Native,
    site: CallSite,
) -> Called {
    match native::call_slow(
        vm,
        host,
        native,
        site.a,
        site.argc,
        site.instr_pc,
        site.resume_pc,
    ) {
        Ran::Done => {
            let value = vm
                .regs
                .get(site.window())
                .copied()
                .unwrap_or(Value::UNDEFINED);
            Called::Value(value)
        }
        Ran::Caught => Called::Threw(true),
        Ran::Unhandled => Called::Threw(false),
    }
}

/// Turns `f.apply(x, arguments)` in the top frame, with `apply`, `f` and `x` from register `at`,
/// into a call of `f`, and returns the number of its arguments. They are still in the registers of
/// the function that got them. `None` has changed nothing.
pub(crate) fn passes_arguments(vm: &mut Vm, at: usize) -> Option<usize> {
    let frame = *vm.frames.last()?;
    let applies = vm.regs[at].as_object() == vm.intrinsics.function_apply;
    if !applies || !is_callable(vm, vm.regs[at + 1]) {
        return None;
    }
    let (first, argc) = (frame.reg_base() as usize + 1, usize::from(frame.argc()));
    vm.claim_registers(at + 2 + argc);
    vm.regs[at] = vm.regs[at + 1];
    vm.regs[at + 1] = vm.regs[at + 2];
    vm.regs.copy_within(first..first + argc, at + 2);
    Some(argc)
}

/// Whether a built-in with this shortcut can answer calls of up to two arguments.
fn answers_shortcut(shortcut: Shortcut) -> bool {
    if Shortcut::is_leaf(shortcut.0) || Shortcut::is_map(shortcut.0) {
        return true;
    }
    matches!(
        shortcut,
        Shortcut::JOIN
            | Shortcut::WEAK_MAP_SET
            | Shortcut::TO_FIXED
            | Shortcut::DV_GET_F64
            | Shortcut::DV_SET_F64
            | Shortcut::DATE_SET_TIME
            | Shortcut::DATE_GET_FULL_YEAR
            | Shortcut::DATE_GET_MONTH
            | Shortcut::DATE_GET_DATE
            | Shortcut::DATE_GET_DAY
            | Shortcut::DATE_GET_HOURS
            | Shortcut::DATE_GET_MINUTES
            | Shortcut::DATE_GET_SECONDS
            | Shortcut::DATE_GET_MILLISECONDS
            | Shortcut::STRING_CALL
            | Shortcut::TO_LOWER_CASE
            | Shortcut::TO_UPPER_CASE
            | Shortcut::REPLACE
            | Shortcut::LAST_INDEX_OF
            | Shortcut::CODE_POINT_AT
            | Shortcut::CHAR_AT
            | Shortcut::FROM_CHAR_CODE
            | Shortcut::PUSH
            | Shortcut::STRING_INDEX_OF
            | Shortcut::GLOBAL_IS_NAN
            | Shortcut::GLOBAL_IS_FINITE
            | Shortcut::STRING_INCLUDES
            | Shortcut::STRING_STARTS_WITH
            | Shortcut::STRING_ENDS_WITH
            | Shortcut::STRING_LAST_INDEX_OF
            | Shortcut::STRING_TRIM
            | Shortcut::OBJECT_GET_PROTOTYPE_OF
            | Shortcut::MAP_DELETE
            | Shortcut::SET_DELETE
            | Shortcut::MAP_CLEAR
            | Shortcut::SET_CLEAR
            | Shortcut::DECODE_URI_COMPONENT
            | Shortcut::DECODE_URI
            | Shortcut::STRING_SUBSTRING
            | Shortcut::STRING_SUBSTR
            | Shortcut::STRING_REPEAT
            | Shortcut::STRING_PAD_START
            | Shortcut::STRING_REPLACE_ALL
            | Shortcut::STRING_CONCAT
            | Shortcut::FROM_CODE_POINT
            | Shortcut::ARRAY_AT
            | Shortcut::ENCODE_URI_COMPONENT
            | Shortcut::ENCODE_URI
            | Shortcut::SYMBOL_FOR
            | Shortcut::IS_PROTOTYPE_OF
            | Shortcut::GET_OWN_PROPERTY_SYMBOLS
            | Shortcut::OBJECT_CREATE
            | Shortcut::TA_SUBARRAY
            | Shortcut::TA_SET
            | Shortcut::TA_FILL
            | Shortcut::DV_GET_INT8
            | Shortcut::DV_GET_UINT8
            | Shortcut::DV_SET_8
            | Shortcut::DV_GET_INT16
            | Shortcut::DV_GET_UINT16
            | Shortcut::DV_SET_16
            | Shortcut::DV_GET_INT32
            | Shortcut::DV_GET_UINT32
            | Shortcut::DV_SET_32
            | Shortcut::DV_GET_F32
            | Shortcut::DV_SET_F32
            | Shortcut::CLZ32
    )
}

/// Whether calls of this built-in can be answered without making them.
pub(crate) fn has_answer(vm: &Vm, native: u32) -> bool {
    let Some(entry) = vm.natives.get(native as usize) else {
        return false;
    };
    if entry.has_state {
        return false;
    }
    vm.native_objects.iter().any(|&value| {
        let Some(id) = value.as_object() else {
            return false;
        };
        let header = vm.heap.header(id);
        header.kind == ObjectKind::NativeFn
            && header.aux_u32 == native
            && answers_shortcut(Shortcut((header.payload >> 32) as u32))
    })
}

/// The answer of a built-in with up to two arguments, or `EMPTY`. It runs nothing of the page and
/// makes no objects.
pub(crate) fn answer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    window: [Value; 3],
    count: usize,
) -> Value {
    if count > 2 {
        return Value::EMPTY;
    }
    let Some(id) = callee.as_object() else {
        return Value::EMPTY;
    };
    let Some(native) = Native::find(vm, id) else {
        return Value::EMPTY;
    };
    let shortcut = Shortcut(native.shortcut_id());
    if !answers_shortcut(shortcut) {
        return Value::EMPTY;
    }
    let Some(frame) = vm.frames.last().copied() else {
        return Value::EMPTY;
    };
    let old_end = frame.reg_end();
    let slot = old_end as usize;
    vm.claim_registers(slot + 4);
    // Compiled callers do not push their own frame before `h_answer`, so `slot..slot + 4`
    // can alias their live captured registers; preserve and root them across the call.
    let saved = [
        vm.regs[slot],
        vm.regs[slot + 1],
        vm.regs[slot + 2],
        vm.regs[slot + 3],
    ];
    let roots = (!Shortcut::is_leaf(shortcut.0)).then(|| {
        let base = vm.enter_roots();
        for value in saved {
            if value.is_gc_managed() {
                vm.root_temp(value);
            }
        }
        base
    });
    vm.regs[slot] = callee;
    vm.regs[slot + 1] = window[0];
    vm.regs[slot + 2] = window[1];
    vm.regs[slot + 3] = window[2];
    let argc = count as u8;
    let packed_sc = u32::from(argc) | (shortcut.0 << 8);
    let value = if Shortcut::is_leaf(shortcut.0) {
        let leaf = native::run_leaf(vm, slot as u32, packed_sc);
        if leaf.is_empty() {
            let base = vm.enter_roots();
            for value in saved {
                if value.is_gc_managed() {
                    vm.root_temp(value);
                }
            }
            let out = answer_shortcut_value(vm, host, shortcut, slot, argc);
            vm.exit_roots(base);
            out
        } else {
            leaf
        }
    } else if Shortcut::is_map(shortcut.0) {
        native::run_map(vm, slot as u32, packed_sc)
    } else {
        answer_shortcut_value(vm, host, shortcut, slot, argc)
    };
    if let Some(base) = roots {
        vm.exit_roots(base);
    }
    if let Some(frame) = vm.frames.last_mut() {
        frame.set_reg_end(old_end);
    }
    vm.regs[slot..slot + 4].copy_from_slice(&saved);
    value
}

fn answer_shortcut_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shortcut: Shortcut,
    slot: usize,
    argc: u8,
) -> Value {
    let site_bits = u64::from(argc) << 8;
    Value::from_bits(native::run_shortcut(
        vm, host, shortcut, slot, slot, site_bits,
    ))
}

/// Whether any built-in can turn it into a number or a text without code of the page or an error.
fn is_simple(value: &Value) -> bool {
    value.is_string() || value.is_number() || value.is_nullish() || value.is_bool()
}

/// Whether `value` is the native function with the given name.
fn native_named(vm: &Vm, value: Value, name: &str) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    header.kind == ObjectKind::NativeFn
        && vm
            .natives
            .get(header.aux_u32 as usize)
            .is_some_and(|native| vm.atoms.resolve(native.name) == Some(name))
}

/// What a plain RegExp must support for a string method.
const RX_MATCH: u8 = 1;
const RX_REPLACE: u8 = 2;
const RX_SPLIT: u8 = 4;
const RX_SEARCH: u8 = 8;

/// Whether a plain RegExp makes its splitter with the built-in constructor and species getter.
fn species_is_builtin(vm: &Vm, proto: ObjectId) -> Option<ObjectId> {
    let entry = crate::builtins::object::own_entry(vm, proto, Atom::CONSTRUCTOR)?;
    if entry.flags.is_accessor() || !native_named(vm, entry.value, "RegExp") {
        return None;
    }
    let ctor = entry.value.as_object()?;
    let ok = crate::builtins::object::own_entry(vm, ctor, Atom::from_symbol(SYMBOL_SPECIES))
        .is_some_and(|species| {
            species.flags.is_accessor()
                && crate::builtins::array::is_default_species_getter(vm, species.value)
        });
    ok.then_some(ctor)
}

/// Computes the stock `RegExp.prototype` capability mask and watches the involved objects.
#[inline(never)]
fn regexp_proto_mask(vm: &mut Vm, proto: ObjectId) -> u8 {
    use crate::heap::RegExpProtocol;
    if vm.intrinsics.regexp_proto != Some(proto) {
        return 0;
    }
    let verdict = regexp_protocol(vm);
    if !verdict.has(RegExpProtocol::EXEC) {
        return 0;
    }
    let mut mask = 0;
    if verdict.has(RegExpProtocol::MATCH) {
        mask |= RX_MATCH;
    }
    if verdict.has(RegExpProtocol::REPLACE) {
        mask |= RX_REPLACE;
    }
    if verdict.has(RegExpProtocol::SEARCH) {
        mask |= RX_SEARCH;
    }
    let ctor = if verdict.has(RegExpProtocol::SPLIT) {
        species_is_builtin(vm, proto)
    } else {
        None
    };
    if ctor.is_some() {
        mask |= RX_SPLIT;
    }
    crate::vm::ic::watch(vm, proto, Some(proto));
    if let Some(ctor) = ctor {
        crate::vm::ic::watch(vm, ctor, Some(ctor));
    }
    mask
}

std::thread_local! {
    /// Cached `(epoch, proto_raw, vm_addr, mask)` for stock `RegExp.prototype` checks.
    static RX_PROTO_CACHE: core::cell::Cell<(u64, u32, usize, u8)> =
        const { core::cell::Cell::new((u64::MAX, 0, 0, 0)) };
}

/// Whether `value` is a plain RegExp with the stock protocol members that `need` requires, so
/// the string method runs no page code.
fn is_plain_regexp(vm: &mut Vm, value: Value, need: u8) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return false;
    };
    let Some(shape) = vm.heap.regexp_lookups.object_shape else {
        return false;
    };
    if header.kind != ObjectKind::RegExp
        || header.proto != Some(proto)
        || header.flags & FLAG_IS_PROTO != 0
        || header.shape != shape
        || header.inline_cap == 0
        || !vm.heap.inline_value(id, 0).is_number()
    {
        return false;
    }
    let epoch = vm.heap.shapes.global_proto_epoch();
    let vm_addr = vm as *const Vm as usize;
    let cached = RX_PROTO_CACHE.with(core::cell::Cell::get);
    let mask = if cached.0 == epoch && cached.1 == proto.raw() && cached.2 == vm_addr {
        cached.3
    } else {
        let mask = regexp_proto_mask(vm, proto);
        let after = vm.heap.shapes.global_proto_epoch();
        RX_PROTO_CACHE.with(|c| c.set((after, proto.raw(), vm_addr, mask)));
        mask
    };
    mask & need == need
}

/// Whether `value` is an object whose enumerable own properties are all data properties.
fn is_plain_data_object(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.shape == ShapeId::PROXY
        || header.flags & FLAG_EXOTIC != 0
        || vm.global_object == Some(id)
    {
        return false;
    }
    match header.kind {
        ObjectKind::Ordinary => {}
        ObjectKind::Array if header.shape == ShapeId::DENSE_ARRAY => {}
        _ => return false,
    }
    if header.shape == ShapeId::DICT {
        let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
            return false;
        };
        return dict.iter().all(|entry| {
            !(entry.flags.contains(PropertyFlags::ENUMERABLE) && entry.flags.is_accessor())
        });
    }
    let mut cursor = header.shape;
    while cursor.is_dynamic() {
        let Some(shape) = vm.heap.shapes.shape(cursor) else {
            return false;
        };
        let flags = shape.last_slot().flags;
        if flags.contains(PropertyFlags::ENUMERABLE) && flags.is_accessor() {
            return false;
        }
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    true
}

/// Whether `this` is a dense array with no holes for a read that would check the prototype.
fn dense_array_readable(vm: &Vm, this: Value) -> bool {
    let Some(id) = this.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.flags & FLAG_IS_PROTO != 0
    {
        return false;
    }
    let Some(elements) = header.elements else {
        return true;
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return false;
    };
    match kind {
        ElementsKind::Empty
        | ElementsKind::PackedI32(_)
        | ElementsKind::PackedF64(_)
        | ElementsKind::InlineI32 { .. } => true,
        ElementsKind::PackedValues(values) => {
            values.len() <= 64 && values.iter().all(|value| !value.is_empty())
        }
        ElementsKind::InlineValue(value) => !value.is_empty(),
        ElementsKind::Sparse(_) => false,
    }
}

/// Whether `this` is a dense array of primitives that `join` formats without page code.
fn dense_array_joinable(vm: &Vm, this: Value) -> bool {
    let Some(id) = this.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Array
        || header.shape != ShapeId::DENSE_ARRAY
        || header.flags & FLAG_IS_PROTO != 0
    {
        return false;
    }
    let Some(elements) = header.elements else {
        return true;
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return false;
    };
    match kind {
        ElementsKind::Empty
        | ElementsKind::PackedI32(_)
        | ElementsKind::PackedF64(_)
        | ElementsKind::InlineI32 { .. } => true,
        ElementsKind::PackedValues(values) => {
            values.len() <= 128
                && values
                    .iter()
                    .all(|value| !value.is_object() && !value.is_symbol() && !value.is_empty())
        }
        ElementsKind::InlineValue(value) => {
            !value.is_object() && !value.is_symbol() && !value.is_empty()
        }
        ElementsKind::Sparse(_) => false,
    }
}

/// Calls the built-in with the number `native` when it runs nothing of the page for these operands,
/// or gives `EMPTY`. One that throws has changed nothing, and does so again for a caller that wrote
/// its frame.
pub(crate) fn quiet(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    (native, kind): (usize, Quiet),
    [this, first, second]: [Value; 3],
    count: usize,
) -> Value {
    let few = [first, second];
    let args = few.get(..count).unwrap_or(&few);
    let fits = match kind {
        Quiet::No => false,
        Quiet::Test | Quiet::Exec => {
            let pc = vm.frames.last().map_or(0, |f| f.pc());
            let pcs = u64::from(pc) | (u64::from(pc) << 32);
            let raw = exec_or_test_shortcut(vm, this, first, kind == Quiet::Test, pcs);
            let packed = Packed::from_bits(raw);
            if packed.is_value() && !packed.value().is_empty() {
                return packed.value();
            }
            return Value::EMPTY;
        }
        Quiet::ObjToString => {
            return fast_proto_to_string(vm, host, this).unwrap_or(Value::EMPTY);
        }
        Quiet::ObjProto => {
            if count >= 1 {
                if let Some(id) = first.as_object() {
                    let opaque = {
                        let header = vm.heap.header(id);
                        header.shape == ShapeId::PROXY
                            || matches!(header.kind, ObjectKind::Proxy | ObjectKind::Host)
                    };
                    if !opaque {
                        return vm.heap.proto_of(id).map_or(Value::NULL, Value::from_object);
                    }
                } else if first.is_string() || first.is_number() || first.is_bool() {
                    let proto = if first.is_string() {
                        vm.intrinsics.string_proto
                    } else if first.is_number() {
                        vm.intrinsics.number_proto
                    } else {
                        vm.intrinsics.boolean_proto
                    };
                    return proto.map_or(Value::EMPTY, Value::from_object);
                }
            }
            return Value::EMPTY;
        }
        Quiet::ObjCtor => {
            let source = args.first().copied().unwrap_or(Value::UNDEFINED);
            if source.is_object() {
                return source;
            }
            if source.is_nullish() {
                let mut header = ObjHeader::new(ObjectKind::Ordinary);
                header.proto = vm.intrinsics.object_proto;
                header.flags |= FLAG_EXTENSIBLE;
                let id = vm.rooted_alloc_object(SlabClass::Class1, header);
                return Value::from_object(id);
            }
            if source.is_string() || source.is_number() || source.is_bool() {
                let base = vm.enter_roots();
                vm.root_temp(source);
                let boxed = crate::builtins::number::box_primitive(vm, host, source);
                vm.exit_roots(base);
                return boxed.unwrap_or(Value::EMPTY);
            }
            return Value::EMPTY;
        }
        Quiet::ArrayCtor => {
            let is_array = vm.natives.get(native).is_some_and(|entry| {
                core::ptr::fn_addr_eq(entry.func, array_ctor as crate::vm::NativeFnPtr)
            });
            if !is_array || is_construct_call(vm, this, array_ctor) {
                return Value::EMPTY;
            }
            let result = match args {
                [] => crate::builtins::array_with_len(vm, 0),
                [only] => {
                    let value = *only;
                    if let Some(int) = value.as_i32() {
                        if int < 0 {
                            return Value::EMPTY;
                        }
                        crate::builtins::array_with_len(vm, int as u32)
                    } else if value.is_number() {
                        return Value::EMPTY;
                    } else {
                        crate::builtins::make_array(vm, args)
                    }
                }
                _ => crate::builtins::make_array(vm, args),
            };
            return result.unwrap_or(Value::EMPTY);
        }
        Quiet::Pure => true,
        Quiet::ObjValues => count >= 1 && is_plain_data_object(vm, first),
        Quiet::ArrayRead => {
            dense_array_readable(vm, this)
                && args
                    .get(1)
                    .is_none_or(|&value| value.is_undefined() || value.as_i32().is_some())
        }
        Quiet::ArrayJoin => {
            if !dense_array_joinable(vm, this) {
                return Value::EMPTY;
            }
            let separator = args.first().copied().unwrap_or(Value::UNDEFINED);
            if !(separator.is_undefined() || separator.is_string()) {
                return Value::EMPTY;
            }
            if count <= 1 {
                let base = vm.enter_roots();
                vm.root_temp(this);
                vm.root_temp(separator);
                let joined = crate::builtins::array::join::join_plain(vm, this, separator);
                vm.exit_roots(base);
                if !joined.is_empty() {
                    return joined;
                }
            }
            true
        }
        Quiet::Text => this.is_string() && args.iter().all(is_simple),
        Quiet::RxStr => {
            this.is_string()
                && (args.iter().all(is_simple)
                    || (count >= 1
                        && is_plain_regexp(vm, first, RX_REPLACE)
                        && args.get(1).is_none_or(is_simple)))
        }
        Quiet::Split => {
            this.is_string()
                && (args.iter().all(is_simple)
                    || (count >= 1
                        && is_plain_regexp(vm, first, RX_SPLIT)
                        && args.get(1).is_none_or(is_simple)))
        }
        Quiet::RxMatch => {
            if !(this.is_string() && count >= 1) {
                false
            } else {
                let need = match vm
                    .natives
                    .get(native)
                    .and_then(|entry| vm.atoms.resolve(entry.name))
                {
                    Some("match") => RX_MATCH,
                    Some("search") => RX_SEARCH,
                    _ => return Value::EMPTY,
                };
                is_plain_regexp(vm, first, need)
            }
        }
        Quiet::Convert => {
            let wrapper = this.as_object().is_some_and(|id| {
                let header = vm.heap.header(id);
                header.kind == ObjectKind::NativeFn && header.aux_u32 == native as u32
            });
            !wrapper && args.iter().all(is_simple)
        }
    };
    let entry = vm
        .natives
        .get(native)
        .copied()
        .filter(|e| fits && !e.has_state);
    match entry {
        Some(entry) => {
            let base = vm.enter_roots();
            vm.root_temp(this);
            for &arg in args {
                vm.root_temp(arg);
            }
            let value = entry.invoke(vm, host, this, args).unwrap_or(Value::EMPTY);
            vm.exit_roots(base);
            value
        }
        None => Value::EMPTY,
    }
}

/// `Object.prototype.toString` when reading its tag can run no page code.
fn fast_proto_to_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> Option<Value> {
    if this.is_undefined() {
        return Some(crate::builtins::sval(vm, "[object Undefined]"));
    }
    if this.is_null() {
        return Some(crate::builtins::sval(vm, "[object Null]"));
    }
    let builtin = crate::builtins::object::builtin_tag(vm, host, this).ok()?;
    let start = if let Some(id) = this.as_object() {
        let header = vm.heap.header(id);
        if matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy)
            || header.shape == ShapeId::PROXY
        {
            return None;
        }
        id
    } else if this.is_string() {
        vm.intrinsics.string_proto?
    } else if this.is_number() {
        vm.intrinsics.number_proto?
    } else if this.is_bool() {
        vm.intrinsics.boolean_proto?
    } else if this.is_symbol() {
        vm.intrinsics.symbol_proto?
    } else if this.is_bigint() {
        vm.intrinsics.bigint_proto?
    } else {
        return None;
    };
    let atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
    let custom = quiet_tag_value(vm, start, atom)?;
    let tag = match custom.and_then(Value::as_string) {
        Some(id) => vm.heap.strings.to_rust_string_lossy(id),
        None => builtin.to_owned(),
    };
    Some(crate::builtins::sval(vm, &format!("[object {tag}]")))
}

/// The `Symbol.toStringTag` data property on a plain prototype chain.
fn quiet_tag_value(vm: &Vm, mut at: ObjectId, atom: Atom) -> Option<Option<Value>> {
    loop {
        let header = vm.heap.header(at);
        if matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy)
            || header.shape == ShapeId::PROXY
        {
            return None;
        }
        if let Some((flags, value, _)) = crate::vm::property::own_private(vm, at, atom) {
            if flags.is_accessor() {
                return None;
            }
            return Some(Some(value));
        }
        let Some(proto) = header.proto else {
            return Some(None);
        };
        at = proto;
    }
}
