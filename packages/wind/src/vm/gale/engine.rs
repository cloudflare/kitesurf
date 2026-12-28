// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What compiled code needs from the interpreter: single instructions, and lookups that run no page
//! code.
use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::heap::{FLAG_IS_PROTO, ObjectKind};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, Value};

pub(super) use crate::compiler::case_table::find_case;
use crate::vm::compare_jumps::{compare_slow, compare_values};
/// Names of the primitive types, in the order of `CmpPrimJmp` operands.
pub const TYPE_NAMES: [&str; 8] = crate::vm::ops::TYPE_NAMES;
use crate::vm::dispatch_cold::{
    fast_get_elem, fast_set_elem, CompareVerdict, binary_const_slow, fast_add, fast_binary_const,
    fast_bit_imm, fast_bit_op, fast_mod_value, fast_mul, fast_mul_imm, fast_sub, Pin,
};
use crate::vm::indexed_ops::{Ran, add_wrap_rest, get_at_rest, set_at_rest};
use crate::vm::property::own_private;
use crate::vm::gale::profile::{T_ANY, T_BOOL, T_INT, T_NULL, T_NUM, T_OBJ, T_STR, T_UNDEF};
use crate::vm::{OpResult, Vm, exception, ext, ic, ops};

// The interpreter's functions that compiled code calls.
pub(super) use crate::builtins::proxy::same_value;
pub(super) use crate::vm::call::{fast_prototype, instance};
pub(super) use crate::vm::call_cold::{
    closure_is_constructor as closure_can_construct, construct_value as construct_from_native,
};
pub(super) fn error_value(vm: &mut Vm, error: &crate::error::JsError) -> Value {
    crate::vm::caught_value(vm, error)
}
pub(super) use crate::vm::exception::{propagate, raise_error, thrown_to_error};
pub(super) use crate::vm::ops::{strict_eq_value, to_boolean, typeof_value};
pub(super) use crate::vm::property::{get_property, is_callable, read_own_slot, write_own_slot};
pub(super) use crate::vm::call::complete_frame;
pub(super) use crate::vm::call_text::not_a_function;
pub(super) use crate::vm::upvalue::close_upvalues;
use crate::vm::prop_policy::{creates_on_first_use, is_kind_computed_atom};

#[cold]
#[inline(never)]
fn typed_array_answers_itself(vm: &Vm, atom: Atom) -> bool {
    is_kind_computed_atom(vm, atom)
        || crate::vm::property::canonical_numeric_index(vm, atom).is_some()
}
#[cold]
#[inline(never)]
fn typed_array_indexed(vm: &Vm, id: ObjectId, atom: Atom) -> bool {
    crate::vm::property::is_integer_indexed(vm, id)
        && crate::vm::property::canonical_numeric_index(vm, atom).is_some()
}
/// Whether `id` handles `atom` itself before its shape and prototypes: an exotic object, or a
/// TypedArray's own canonical numeric indices and `length`.
#[inline(always)]
pub(super) fn answers_itself(
    vm: &Vm,
    _id: ObjectId,
    h: crate::heap::ObjHeader,
    atom: Atom,
) -> bool {
    if matches!(h.kind, ObjectKind::Host | ObjectKind::Proxy) || h.shape == ShapeId::PROXY {
        return true;
    }
    if h.kind == ObjectKind::TypedArray {
        return typed_array_answers_itself(vm, atom);
    }
    false
}
/// Whether reading (or writing) this property does more than touch a data slot: an accessor, an
/// exotic object, a read-only property.
pub(super) fn needs_engine(vm: &Vm, recv: Value, atom: Atom, write: bool) -> bool {
    let mut at = if recv.is_string() {
        vm.intrinsics.string_proto
    } else {
        recv.as_object()
    };
    if at.is_none() {
        return true;
    }
    while let Some(id) = at {
        let h = vm.heap.header(id);
        // TypedArray `.length` is a plain integer unless the receiver defines its own `length`.
        if Some(id) == recv.as_object()
            && h.kind == ObjectKind::TypedArray
            && !write
            && atom == Atom::LENGTH
            && h.shape != ShapeId::DICT
            && crate::vm::property::is_integer_indexed(vm, id)
            && vm.heap.shapes.lookup(h.shape, atom).is_none()
        {
            return false;
        }
        if h.kind == ObjectKind::TypedArray && (write || answers_itself(vm, id, h, atom)) {
            return true;
        }
        if matches!(h.kind, ObjectKind::Host | ObjectKind::Proxy) {
            return true;
        }
        if let Some((flags, _, _)) = own_private(vm, id, atom) {
            return flags.is_accessor() || (write && !flags.is_writable());
        }
        at = h.proto;
    }
    false
}
/// An own data property of any object whose named properties are plain storage.
pub(super) fn peek_own(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let h = vm.heap.header(id);
    if matches!(h.kind, ObjectKind::Host | ObjectKind::Proxy)
        || h.shape == ShapeId::PROXY
        || (h.kind == ObjectKind::TypedArray && typed_array_indexed(vm, id, atom))
    {
        return None;
    }
    own_private(vm, id, atom)
        .and_then(|(flags, value, _)| (!flags.is_accessor() && !value.is_empty()).then_some(value))
}
/// Whether nothing but the receiver's own shape decides what `for...in` visits.
pub(super) fn enumerates_only_own(vm: &Vm, id: ObjectId) -> bool {
    let mut at = vm.heap.header(id).proto;
    while let Some(o) = at {
        let h = vm.heap.header(o);
        if h.kind != ObjectKind::Ordinary || h.elements.is_some() || h.shape == ShapeId::PROXY {
            return false;
        }
        let clean =
            |a: Atom, f: PropertyFlags| a.is_symbol() || !f.contains(PropertyFlags::ENUMERABLE);
        if h.shape == ShapeId::DICT {
            if !vm
                .heap
                .dicts
                .get_raw(h.aux)
                .is_some_and(|d| d.iter().all(|e| clean(e.atom, e.flags)))
            {
                return false;
            }
        } else {
            let mut cursor = h.shape;
            while cursor.is_dynamic() {
                let Some(s) = vm.heap.shapes.shape(cursor) else {
                    return false;
                };
                if !clean(s.last_atom(), s.last_slot().flags) {
                    return false;
                }
                cursor = s.parent().unwrap_or(ShapeId::EMPTY);
            }
        }
        at = h.proto;
    }
    true
}
/// The getter behind a property, when it is an accessor on ordinary objects.
pub(super) fn getter_of(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let mut at = Some(id);
    while let Some(o) = at {
        let h = vm.heap.header(o);
        if matches!(h.kind, ObjectKind::Host | ObjectKind::Proxy)
            || (h.kind == ObjectKind::TypedArray && typed_array_indexed(vm, o, atom))
        {
            return None;
        }
        if let Some((flags, value, _)) = own_private(vm, o, atom) {
            return flags.is_accessor().then_some(value);
        }
        // A TypedArray's integer `length` is its own value, not a prototype getter.
        if h.kind == ObjectKind::TypedArray
            && atom == Atom::LENGTH
            && crate::vm::property::is_integer_indexed(vm, o)
        {
            return None;
        }
        at = h.proto;
    }
    None
}
/// The setter behind a property, when it is an accessor on ordinary objects.
pub(super) fn setter_of(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let mut at = Some(id);
    while let Some(o) = at {
        let h = vm.heap.header(o);
        if matches!(h.kind, ObjectKind::Host | ObjectKind::Proxy)
            || (h.kind == ObjectKind::TypedArray && typed_array_indexed(vm, o, atom))
        {
            return None;
        }
        if let Some((flags, _, setter)) = own_private(vm, o, atom) {
            return (flags.is_accessor() && !setter.is_undefined() && !setter.is_empty())
                .then_some(setter);
        }
        if h.kind == ObjectKind::TypedArray
            && atom == Atom::LENGTH
            && crate::vm::property::is_integer_indexed(vm, o)
        {
            return None;
        }
        at = h.proto;
    }
    None
}
/// Marks `id` and its prototypes, so that any change to their properties bumps the epoch.
pub(super) fn watch_chain(vm: &mut Vm, id: ObjectId) {
    let mut at = Some(id);
    while let Some(o) = at {
        let mut h = vm.heap.header(o);
        if h.flags & FLAG_IS_PROTO == 0 {
            h.flags |= FLAG_IS_PROTO;
            vm.heap.set_header(o, &h);
        }
        at = h.proto;
    }
}
/// A string-keyed read that runs no page code, on plain objects and TypedArray named properties.
pub(super) fn peek_plain(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let mut at = Some(id);
    while let Some(o) = at {
        let h = vm.heap.header(o);
        let plain = h.kind == ObjectKind::Ordinary
            || (h.kind == ObjectKind::TypedArray && !answers_itself(vm, o, h, atom));
        if !plain || h.elements.is_some() || h.shape == ShapeId::PROXY {
            return None;
        }
        if let Some((flags, value, _)) = own_private(vm, o, atom) {
            return (!flags.is_accessor()).then_some(value);
        }
        at = h.proto;
    }
    Some(Value::UNDEFINED)
}
pub(super) fn has_own_plain(vm: &Vm, id: ObjectId, atom: Atom) -> bool {
    own_private(vm, id, atom).is_some()
}
/// A data property on the receiver or its prototypes, when reading it runs no page code.
pub fn peek_property(vm: &Vm, recv: Value, atom: Atom) -> Option<Value> {
    let mut at = if recv.is_string() {
        vm.intrinsics.string_proto
    } else if recv.is_number() {
        vm.intrinsics.number_proto
    } else {
        recv.as_object()
    };
    while let Some(id) = at {
        let h = vm.heap.header(id);
        if matches!(h.kind, ObjectKind::Host | ObjectKind::Proxy) {
            return None;
        }
        if let Some((flags, value, _)) = own_private(vm, id, atom) {
            return (!flags.is_accessor()).then_some(value);
        }
        at = h.proto;
    }
    None
}
/// A property that `id` inherits or that nothing on its chain has. Marks the chain, so that any
/// later change bumps the epoch.
pub(super) fn inherited_or_absent(vm: &mut Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    if is_kind_computed_atom(vm, atom) {
        return None;
    }
    let first = vm.heap.header(id);
    if creates_on_first_use(vm, first, atom) || vm.global_object == Some(id) {
        return None;
    }
    let own_dict = first.shape == ShapeId::DICT;
    if own_dict {
        return on_chain(vm, Some(id), atom);
    }
    if answers_itself(vm, id, first, atom) || own_private(vm, id, atom).is_some() {
        return None;
    }
    on_chain(vm, first.proto, atom)
}
/// What a dictionary that lacks `atom` itself inherits, or `undefined`. Marks its prototypes.
pub(super) fn inherited_by_dict(vm: &mut Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let first = vm.heap.header(id);
    if is_kind_computed_atom(vm, atom)
        || answers_itself(vm, id, first, atom)
        || creates_on_first_use(vm, first, atom)
        || vm.global_object == Some(id)
    {
        return None;
    }
    on_chain(vm, first.proto, atom)
}
/// The value of a data property on this chain, or `undefined`. Marks what it passes.
fn on_chain(vm: &mut Vm, start: Option<ObjectId>, atom: Atom) -> Option<Value> {
    let mut at = start;
    let mut value = Value::UNDEFINED;
    let mut chain = Vec::new();
    while let Some(o) = at {
        let h = vm.heap.header(o);
        if answers_itself(vm, o, h, atom)
            || vm.global_object == Some(o)
            || creates_on_first_use(vm, h, atom)
        {
            return None;
        }
        chain.push(o);
        if let Some((flags, v, _)) = own_private(vm, o, atom) {
            if flags.is_accessor() || v.is_empty() {
                return None;
            }
            value = v;
            break;
        }
        at = h.proto;
    }
    for o in chain {
        let mut h = vm.heap.header(o);
        if h.flags & FLAG_IS_PROTO == 0 {
            h.flags |= FLAG_IS_PROTO;
            vm.heap.set_header(o, &h);
        }
    }
    Some(value)
}
/// Whether adding `atom` to `id` defines a plain data property: nothing on the chain intercepts it.
/// Marks the chain.
pub(super) fn plain_add(vm: &mut Vm, id: ObjectId, atom: Atom) -> bool {
    let mut at = vm.heap.header(id).proto;
    let mut chain = Vec::new();
    while let Some(o) = at {
        let h = vm.heap.header(o);
        if matches!(
            h.kind,
            ObjectKind::Host | ObjectKind::Proxy | ObjectKind::TypedArray
        ) {
            return false;
        }
        chain.push(o);
        if let Some((flags, _, _)) = own_private(vm, o, atom) {
            if flags.is_accessor() || !flags.is_writable() {
                return false;
            }
            break;
        }
        at = h.proto;
    }
    for o in chain {
        let mut h = vm.heap.header(o);
        if h.flags & FLAG_IS_PROTO == 0 {
            h.flags |= FLAG_IS_PROTO;
            vm.heap.set_header(o, &h);
        }
    }
    true
}
/// `Object.keys` of any plain object with this shape, or `None` when an index-like name changes the
/// order.
pub(super) fn shape_keys(vm: &mut Vm, shape: ShapeId) -> Option<Vec<Value>> {
    let mut keys = Vec::new();
    for (atom, _, flags) in crate::vm::property_cold::shape_props(vm, shape) {
        if atom.is_symbol() {
            continue;
        }
        if crate::vm::is_private_atom(atom)
            || vm
                .atoms
                .resolve(atom)
                .is_none_or(|n| n.starts_with(|c: char| c.is_ascii_digit()))
        {
            return None;
        }
        if flags.contains(PropertyFlags::ENUMERABLE) {
            keys.push(crate::vm::property::atom_key_value(vm, atom));
        }
    }
    Some(keys)
}
/// Runs one instruction of the top frame on registers in memory. `Err` means that the exception was
/// already unwound.
pub(super) fn exec_one(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    pc: u32,
) -> Result<u32, OpResult> {
    // Page code that the instruction runs can get back here.
    let outer = core::mem::replace(&mut vm.gale.alone, true);
    let result = exec(vm, host, base, pc);
    vm.gale.alone = outer;
    result
}
pub(super) use crate::vm::call::gale::{Called, passes_arguments};
/// Calls what register `at` holds, as far as that needs no loop.
pub(super) fn begin_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    at: usize,
    argc: usize,
) -> Called {
    let outer = core::mem::replace(&mut vm.gale.alone, true);
    let result = crate::vm::call::gale::begin(vm, host, at, argc);
    vm.gale.alone = outer;
    result
}
pub(super) use crate::vm::call::gale::{answer as answer_call, quiet as call_quiet};
/// Whether compiled code should ask for an answer before it calls this built-in.
pub fn has_answer(vm: &Vm, native: u32) -> bool {
    crate::vm::call::gale::has_answer(vm, native)
}
/// Which operands keep a built-in without a shortcut from running code of the page, so that it can
/// be called like one that has an answer.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Quiet {
    #[default]
    No,
    /// A method of strings: a string, and strings, numbers or nothing as arguments.
    Text,
    /// The same arguments, and the receiver does not matter.
    Convert,
    /// A method of strings that makes an array: the same operands as `Text`.
    Split,
    /// These need a regular expression that no script changed. It can move `lastIndex`, and
    /// `exec` makes an array.
    Test,
    Exec,
    /// `Object.prototype.toString`, which builds a tag string for some values and no object.
    ObjToString,
    /// A method of strings that takes a regular expression: `replace` and `replaceAll`.
    RxStr,
    /// `String.prototype.match` and `search` on a string and a plain regular expression.
    /// A match makes an array.
    RxMatch,
    /// `Object.values` and `Object.entries` on a plain object, which make an array.
    ObjValues,
    /// `Array.prototype.indexOf`, `lastIndexOf` and `includes` on a dense array.
    ArrayRead,
    /// `Array.prototype.join` on a dense array of primitives.
    ArrayJoin,
    /// `Array(...)` without `new`: a new array, and no page code.
    ArrayCtor,
    /// `Object.getPrototypeOf`, which reads a prototype and makes nothing.
    ObjProto,
    /// `Object(x)`: an object argument as it is, and a new object for nothing.
    ObjCtor,
    /// Built-ins that always answer without page code, allocation or an error.
    Pure,
}
impl Quiet {
    /// From the number that compiled code passes, which is `quiet as u32`.
    #[inline]
    pub fn from_bits(bits: u32) -> Self {
        match bits {
            1 => Self::Text,
            2 => Self::Convert,
            3 => Self::Split,
            4 => Self::Test,
            5 => Self::Exec,
            6 => Self::ObjToString,
            7 => Self::RxStr,
            8 => Self::RxMatch,
            9 => Self::ObjValues,
            10 => Self::ArrayRead,
            11 => Self::ArrayJoin,
            12 => Self::ArrayCtor,
            13 => Self::ObjProto,
            14 => Self::ObjCtor,
            15 => Self::Pure,
            _ => Self::No,
        }
    }
}
/// Where these built-ins are, and the types of their results.
const QUIET: [(&str, Quiet, u16, &str); 26] = [
    (
        "String.prototype",
        Quiet::Text,
        T_STR,
        "slice substring substr trim trimStart trimEnd toLowerCase toUpperCase concat repeat \
         padStart padEnd",
    ),
    (
        "String.prototype",
        Quiet::RxStr,
        T_STR,
        "replace replaceAll",
    ),
    ("String.prototype", Quiet::Split, T_OBJ, "split"),
    (
        "String.prototype",
        Quiet::Text,
        T_INT,
        "indexOf lastIndexOf",
    ),
    (
        "String.prototype",
        Quiet::Text,
        T_BOOL,
        "includes startsWith endsWith",
    ),
    (
        "String.prototype",
        Quiet::Text,
        T_INT | T_UNDEF,
        "codePointAt",
    ),
    ("String.prototype", Quiet::Text, T_STR | T_UNDEF, "at"),
    ("String.prototype", Quiet::RxMatch, T_OBJ | T_NULL, "match"),
    ("String.prototype", Quiet::RxMatch, T_INT, "search"),
    ("RegExp.prototype", Quiet::Test, T_BOOL, "test"),
    ("RegExp.prototype", Quiet::Exec, T_OBJ | T_NULL, "exec"),
    ("Object.prototype", Quiet::ObjToString, T_STR, "toString"),
    ("", Quiet::Convert, T_NUM, "parseInt parseFloat Number"),
    ("", Quiet::Convert, T_BOOL, "isNaN isFinite Boolean"),
    ("", Quiet::Convert, T_STR, "String"),
    ("Object", Quiet::ObjValues, T_OBJ, "values entries"),
    // `run_quiet` answers these before `call_quiet` sees the `ObjValues` kind.
    ("Object", Quiet::ObjValues, T_OBJ, "create"),
    ("JSON", Quiet::ObjValues, T_ANY, "parse"),
    ("Object", Quiet::ObjProto, T_OBJ | T_NULL, "getPrototypeOf"),
    ("Object", Quiet::Pure, T_BOOL, "is"),
    ("", Quiet::ObjCtor, T_OBJ, "Object"),
    ("", Quiet::ArrayCtor, T_OBJ, "Array"),
    ("Array.prototype", Quiet::ArrayRead, T_INT, "lastIndexOf"),
    (
        "Number",
        Quiet::Pure,
        T_BOOL,
        "isInteger isNaN isFinite isSafeInteger",
    ),
    ("Number.prototype", Quiet::Convert, T_STR, "toString"),
    (
        "Math",
        Quiet::Convert,
        T_NUM,
        "sin cos tan asin acos atan atan2 exp expm1 log log10 log2 log1p pow cbrt hypot \
         sinh cosh tanh asinh acosh atanh fround clz32 sign",
    ),
];
/// By the number of a built-in, in a realm that no script has changed.
pub fn quiet_natives(vm: &Vm) -> Vec<(Quiet, u16)> {
    let mut all = vec![(Quiet::No, T_ANY); vm.natives.len()];
    for (owner, quiet, result, names) in QUIET {
        for name in names.split_whitespace() {
            let mut path = owner
                .split('.')
                .filter(|part| !part.is_empty())
                .chain([name]);
            let first = path
                .next()
                .and_then(|part| vm.atoms.find_bytes(part.as_bytes()));
            let mut at = first.and_then(|name| {
                vm.global_binding(name)
                    .map(|binding| binding.value)
                    .or_else(|| {
                        vm.global_object
                            .and_then(|g| peek_property(vm, Value::from_object(g), name))
                    })
            });
            for part in path {
                let name = vm.atoms.find_bytes(part.as_bytes());
                at = at.and_then(|object| name.and_then(|name| peek_property(vm, object, name)));
            }
            let id = at.and_then(|value| value.as_object());
            let id = id.filter(|&id| vm.heap.kind_of(id) == ObjectKind::NativeFn);
            let index = id.map(|id| vm.heap.header(id).aux_u32 as usize);
            if let Some(entry) = index.and_then(|index| all.get_mut(index)) {
                *entry = (quiet, result);
            }
        }
    }
    all
}
/// Reads an element or a property with a computed name when that calls nothing, else `EMPTY`.
pub(super) fn element(vm: &mut Vm, object: Value, key: Value) -> Value {
    match fast_get_elem(vm, object, key) {
        Some(value) => value,
        None => ic::get_elem_by_name(vm, object, key),
    }
}
/// Writes one when that calls nothing. False when it did nothing.
pub(super) fn set_element(vm: &mut Vm, object: Value, key: Value, value: Value) -> bool {
    fast_set_elem(vm, object, key, value) || ic::set_elem_by_name(vm, object, key, value)
}
/// The cache of a property instruction of the top frame, with what else the interpreter's short
/// ways need.
fn cache_of<'a>(vm: &mut Vm, chunk: ChunkId, index: u8) -> Option<(ic::RawView, &'a InlineCache)> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    let cache: *const InlineCache = body.ics.get(usize::from(index))?;
    let pics = body.pics.as_ptr();
    let view = ic::RawView {
        cells: vm.heap.cells.as_mut_ptr() as *mut u64,
        pics,
    };
    // SAFETY: a chunk of a running function stays, and its caches do not move.
    Some((view, unsafe { &*cache }))
}
/// The upvalue cells of a closure, as the active-frame cells record them.
fn closure_upvals(vm: &Vm, closure: ObjectId) -> (usize, u32) {
    let header = vm.heap.header(closure);
    if header.kind != ObjectKind::Closure {
        return (0, 0);
    }
    let raw = header.payload as u32;
    let list = if header.flags & crate::heap::FLAG_INLINE_UPVALS != 0 {
        crate::heap::UpvalListId::from_raw(raw)
    } else {
        vm.heap.closures.get_raw(raw).map(|data| data.upvalues)
    };
    let Some(list) = list else {
        return (0, 0);
    };
    let cells = vm.heap.upval_lists.slice(list);
    (cells.as_ptr().expose_provenance(), cells.len() as u32)
}
fn exec(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, base: usize, pc: u32) -> Result<u32, OpResult> {
    let chunk = vm
        .frames
        .last()
        .map(|f| f.chunk())
        .ok_or(OpResult::Unhandled)?;
    let (body_ptr, code_ptr) = {
        let body = vm
            .chunks
            .get_mut(chunk)
            .and_then(|c| c.as_resident_mut())
            .ok_or(OpResult::Unhandled)?;
        body.warm_ics();
        (
            core::ptr::from_ref(&*body).expose_provenance(),
            body.code.as_ptr().expose_provenance(),
        )
    };
    let closure = vm.frames.last().map(|f| f.closure());
    let (upvals_ptr, upvals_len) = match closure {
        Some(closure) => closure_upvals(vm, closure),
        None => (0, 0),
    };
    crate::vm::slot::with_active_frame_guard(|| {
        crate::vm::slot::set_active_frame(body_ptr, code_ptr, upvals_ptr, upvals_len);
        exec_resident(&mut *vm, &mut *host, base, pc, chunk)
    })
}
/// Runs the instruction at `pc` of the resident `chunk` with it as the active frame.
fn exec_resident(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    pc: u32,
    chunk: ChunkId,
) -> Result<u32, OpResult> {
    let (word, payload) = {
        let code = &vm
            .chunks
            .get(chunk)
            .and_then(|c| c.as_resident())
            .ok_or(OpResult::Unhandled)?
            .code;
        (
            code[pc as usize],
            code.get(pc as usize + 1).copied().unwrap_or(0),
        )
    };
    let (op, a, b, c) = (
        decode_op(word),
        decode_a(word),
        decode_b(word),
        decode_c(word),
    );
    let reg = |vm: &Vm, r: u8| vm.regs[base + usize::from(r)];
    let konst = |vm: &Vm, i: u16| {
        vm.chunks
            .get(chunk)
            .and_then(|c| c.as_resident())
            .map_or(Value::UNDEFINED, |b| b.consts[usize::from(i)])
    };
    let next = pc + crate::vm::gale::code::len_of(op) as u32;
    let result = match op {
        Opcode::GetPropIc => {
            let object = reg(vm, b);
            let known = cache_of(vm, chunk, c).and_then(|(view, cache)| {
                let value = ic::fast_get_other(vm, view, c, cache.slot_aux, object);
                (!value.is_empty()).then_some(value)
            });
            match known {
                Some(value) => OpResult::Value(value),
                None => ic::get_prop_ic(vm, host, chunk, usize::from(c), object, pc, u16::from(a)),
            }
        }
        Opcode::SetPropIc | Opcode::DefinePropIc => {
            let (object, value) = (reg(vm, a), reg(vm, b));
            let defines = op == Opcode::DefinePropIc;
            if let Some((view, cache)) = cache_of(vm, chunk, c)
                && ic::fast_set_prop(vm, view, c, cache.slot_aux, object, value, defines)
            {
                return Ok(next);
            }
            return match ic::set_prop_ic(vm, host, word, reg(vm, a), reg(vm, b), pc) {
                OpResult::Value(_) => Ok(next),
                other => Err(other),
            };
        }
        Opcode::GetElem => {
            let (object, key) = (reg(vm, b), reg(vm, c));
            let known = element(vm, object, key);
            if known.is_empty() {
                ic::get_elem_slow(vm, host, object, key, None, pc)
            } else {
                OpResult::Value(known)
            }
        }
        Opcode::GetElemRef => ic::get_elem_slow(
            vm,
            host,
            reg(vm, b),
            reg(vm, c),
            Some(base + usize::from(c)),
            pc,
        ),
        Opcode::SetElem => {
            if set_element(vm, reg(vm, a), reg(vm, b), reg(vm, c)) {
                return Ok(next);
            }
            return match ic::set_elem_slow(vm, host, reg(vm, a), reg(vm, b), reg(vm, c), pc) {
                OpResult::Value(_) => Ok(next),
                other => Err(other),
            };
        }
        Opcode::GetGlobalIc | Opcode::GetGlobalSlot => ext::read_global(vm, host, word, pc),
        Opcode::SetGlobalSlot => {
            return match ext::write_global(vm, host, a, payload as u16, pc) {
                OpResult::Value(_) => Ok(next),
                other => Err(other),
            };
        }
        Opcode::GetElemAt => return ran(get_at_rest(vm, word, payload, pc, host), next),
        Opcode::SetElemAt => return ran(set_at_rest(vm, word, payload, pc, host), next),
        Opcode::AddWrap => return ran(add_wrap_rest(vm, word, payload, pc, host), next),
        Opcode::Add => {
            let (l, r) = (reg(vm, b), reg(vm, c));
            fast_add(l, r).map_or_else(|| ops::add_slow(vm, host, l, r, pc), OpResult::Value)
        }
        Opcode::Sub => {
            let (l, r) = (reg(vm, b), reg(vm, c));
            fast_sub(l, r).map_or_else(|| ops::sub_slow(vm, host, l, r, pc), OpResult::Value)
        }
        Opcode::Mul => {
            let (l, r) = (reg(vm, b), reg(vm, c));
            fast_mul(l, r).map_or_else(|| ops::mul_slow(vm, host, l, r, pc), OpResult::Value)
        }
        Opcode::Div => ops::div_slow(vm, host, reg(vm, b), reg(vm, c), pc),
        Opcode::Mod => {
            let (l, r) = (reg(vm, b), reg(vm, c));
            match fast_mod_value(l, r) {
                Some(value) => OpResult::Value(value),
                None => ops::mod_slow(vm, host, l, r, pc),
            }
        }
        Opcode::BitAnd
        | Opcode::BitOr
        | Opcode::BitXor
        | Opcode::Shl
        | Opcode::Shr
        | Opcode::Ushr => {
            let (l, r) = (reg(vm, b), reg(vm, c));
            fast_bit_op(op, l, r).map_or_else(
                || ops::bitwise_slow(vm, host, op, l, r, pc),
                OpResult::Value,
            )
        }
        Opcode::BitAndImm => bit_imm(vm, host, Opcode::BitAnd, reg(vm, b), i32::from(c), pc),
        Opcode::BitOrImm => bit_imm(vm, host, Opcode::BitOr, reg(vm, b), i32::from(c), pc),
        Opcode::BitXorImm => bit_imm(vm, host, Opcode::BitXor, reg(vm, b), i32::from(c), pc),
        Opcode::ShlImm => bit_imm(vm, host, Opcode::Shl, reg(vm, b), i32::from(c), pc),
        Opcode::ShrImm => bit_imm(vm, host, Opcode::Shr, reg(vm, b), i32::from(c), pc),
        Opcode::UshrImm => bit_imm(vm, host, Opcode::Ushr, reg(vm, b), i32::from(c), pc),
        Opcode::MulImm => {
            let l = reg(vm, b);
            match fast_mul_imm(l, i32::from(c)) {
                Some(v) => OpResult::Value(v),
                None => ops::mul_slow(vm, host, l, Value::from_i32(i32::from(c)), pc),
            }
        }
        Opcode::AddIntImm
        | Opcode::UpdateNumeric
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumericJmp => {
            let (l, imm) = (reg(vm, b), i32::from(decode_imm8(word)));
            let result = match l.as_i32().and_then(|x| x.checked_add(imm)) {
                Some(v) => OpResult::Value(Value::from_i32(v)),
                None => ops::add_imm_slow(vm, host, op, l, imm, pc),
            };
            if matches!(op, Opcode::AddIntImmJmp | Opcode::UpdateNumericJmp) {
                let OpResult::Value(v) = result else {
                    return Err(result);
                };
                vm.gale_note_regs_high(base + usize::from(a) + 1);
                vm.regs[base + usize::from(a)] = v;
                return Ok((i64::from(next) + crate::vm::sign_extend_24(payload)) as u32);
            }
            result
        }
        Opcode::Neg => {
            let v = reg(vm, decode_bx(word) as u8);
            ops::neg_slow(vm, host, v, pc)
        }
        Opcode::Not => {
            let v = reg(vm, decode_bx(word) as u8);
            OpResult::Value(if ops::to_boolean(vm, v) {
                Value::FALSE
            } else {
                Value::TRUE
            })
        }
        Opcode::StrictEq => {
            let e = ops::strict_eq_value(vm, reg(vm, b), reg(vm, c));
            OpResult::Value(if e { Value::TRUE } else { Value::FALSE })
        }
        Opcode::Lt | Opcode::Le => {
            let test = if op == Opcode::Lt {
                CompareTest::Lt
            } else {
                CompareTest::Le
            };
            let result = compare(vm, host, test, reg(vm, b), reg(vm, c), pc)?;
            OpResult::Value(if result { Value::TRUE } else { Value::FALSE })
        }
        Opcode::EqJmpFalse | Opcode::EqJmpFalseImm => {
            return Err(no_helper(vm, pc)); // Strict equality runs no page code.
        }
        Opcode::CmpJmp | Opcode::CmpImmJmp => {
            let l = reg(vm, a);
            let r = if op == Opcode::CmpImmJmp {
                Value::from_i32(i32::from(decode_bx(word)))
            } else {
                reg(vm, b)
            };
            let test = CompareTest::from_payload(payload).unwrap_or(CompareTest::StrictEq);
            let result = compare(vm, host, test, l, r, pc)?;
            return Ok(if result == (payload & JUMP_WHEN_TRUE != 0) {
                (i64::from(next) + crate::vm::sign_extend_24(payload)) as u32
            } else {
                next
            });
        }
        Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::LtJmpFalseImm | Opcode::LeJmpFalseImm => {
            let imm = matches!(op, Opcode::LtJmpFalseImm | Opcode::LeJmpFalseImm);
            let test = if matches!(op, Opcode::LtJmpFalse | Opcode::LtJmpFalseImm) {
                CompareTest::Lt
            } else {
                CompareTest::Le
            };
            let (l, r) = (
                reg(vm, a),
                if imm {
                    Value::from_i32(i32::from(decode_bx(word)))
                } else {
                    reg(vm, b)
                },
            );
            let result = compare(vm, host, test, l, r, pc)?;
            let delta = if imm {
                crate::vm::sign_extend_24(payload)
            } else {
                i64::from(decode_imm8(word))
            };
            return Ok(if result {
                next
            } else {
                (i64::from(next) + delta) as u32
            });
        }
        Opcode::BinaryConst => {
            let (k, x) = (konst(vm, payload as u16), reg(vm, b));
            let (l, r) = if c & BINARY_CONST_LEFT != 0 {
                (k, x)
            } else {
                (x, k)
            };
            let spec = BinaryConstOp::from_u8(c & !BINARY_CONST_LEFT).unwrap_or(BinaryConstOp::Add);
            match fast_binary_const(spec, l, r) {
                Some(v) => OpResult::Value(v),
                None => binary_const_slow(vm, host, spec, l, r, pc),
            }
        }
        Opcode::NewObject => OpResult::Value(crate::vm::new_object(vm, decode_bx(word))),
        Opcode::Ext => {
            vm.gale_note_regs_high(base + 256);
            let pin = Pin {
                regs: vm.regs.as_mut_ptr().wrapping_add(base),
            };
            if decode_a(word) == ExtOp::IterStep as u8 {
                let iter_val = pin.reg(usize::from(decode_bx(word) >> 8));
                if iter_val.is_i32()
                    && let Some(step) = crate::vm::iter::builtin::step_array_iter(
                        vm,
                        pin,
                        word,
                        payload & !ITER_STEP_SKIP_DONE,
                        iter_val,
                    )
                {
                    return Ok(pc.wrapping_add_signed(step.get()));
                }
            }
            return match ext::exec(vm, host, pin, pc, word, payload) {
                ext::MOVED => Err(OpResult::Caught),
                ext::UNHANDLED => Err(OpResult::Unhandled),
                distance => Ok(pc.wrapping_add_signed(distance)),
            };
        }
        // Compiled code does these itself, or falls back before them.
        Opcode::Mov
        | Opcode::LoadConst
        | Opcode::LoadSmi
        | Opcode::LoadPrim
        | Opcode::Jmp
        | Opcode::JmpIfFalse
        | Opcode::JmpIfTrue
        | Opcode::GetUpval
        | Opcode::SetUpval
        | Opcode::Call
        | Opcode::CallMethodIc
        | Opcode::Construct
        | Opcode::Return
        | Opcode::Invalid
        | Opcode::CmpPrimJmp
        | Opcode::StepLtJmp
        | Opcode::CmpConstJmp
        | Opcode::Switch
        | Opcode::LoadPrims
        | Opcode::KeepArguments
        | Opcode::ApplyArguments
        | Opcode::CompileLazy => return Err(no_helper(vm, pc)),
    };
    match result {
        OpResult::Value(v) => {
            vm.gale_note_regs_high(base + usize::from(a) + 1);
            vm.regs[base + usize::from(a)] = v;
            Ok(next)
        }
        other => Err(other),
    }
}

fn ran(result: Ran, next: u32) -> Result<u32, OpResult> {
    match result {
        Ran::Done => Ok(next),
        Ran::Caught => Err(OpResult::Caught),
        Ran::Unhandled => Err(OpResult::Unhandled),
    }
}
fn compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    test: CompareTest,
    left: Value,
    right: Value,
    pc: u32,
) -> Result<bool, OpResult> {
    if let Some(result) = compare_values(vm, test, left, right) {
        return Ok(result);
    }
    match compare_slow(vm, host, test, left, right, pc) {
        CompareVerdict::Bool(result) => Ok(result),
        CompareVerdict::Caught => Err(OpResult::Caught),
        CompareVerdict::Unhandled => Err(OpResult::Unhandled),
    }
}
/// Whether `exec_one` or a call through the engine can do this instruction.
pub fn can_run(op: Opcode) -> bool {
    !matches!(
        op,
        Opcode::Mov
            | Opcode::LoadConst
            | Opcode::LoadSmi
            | Opcode::LoadPrim
            | Opcode::Jmp
            | Opcode::JmpIfFalse
            | Opcode::JmpIfTrue
            | Opcode::EqJmpFalse
            | Opcode::EqJmpFalseImm
            | Opcode::CmpPrimJmp
            | Opcode::GetUpval
            | Opcode::SetUpval
            | Opcode::Return
            | Opcode::GetElemRef
            | Opcode::StepLtJmp
            | Opcode::CmpConstJmp
            | Opcode::Switch
            | Opcode::LoadPrims
            | Opcode::KeepArguments
            | Opcode::ApplyArguments
            | Opcode::Invalid
            | Opcode::CompileLazy
    )
}
fn no_helper(vm: &mut Vm, pc: u32) -> OpResult {
    let error = crate::vm::property::type_error("instruction has no helper");
    exception::raise_error(vm, pc, error)
}
fn bit_imm(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: Opcode,
    l: Value,
    imm: i32,
    pc: u32,
) -> OpResult {
    match fast_bit_imm(op, l, imm) {
        Some(v) => OpResult::Value(v),
        None => ops::bitwise_slow(vm, host, op, l, Value::from_i32(imm), pc),
    }
}

/// Compares two strings, without copying them when both are flat.
pub(super) fn same_text(vm: &Vm, a: StringId, b: StringId) -> bool {
    vm.heap.strings.same_text(a, b)
}
/// A data property that every string inherits, or `undefined`. Marks the prototypes, so that a
/// change bumps the epoch.
pub(super) fn string_method(vm: &mut Vm, atom: Atom) -> Option<Value> {
    if is_kind_computed_atom(vm, atom) {
        return None;
    }
    let start = vm.intrinsics.string_proto?;
    on_chain(vm, Some(start), atom)
}
/// A data property that every number inherits, or `undefined`. Marks the prototypes, so that a
/// change bumps the epoch.
pub(super) fn number_method(vm: &mut Vm, atom: Atom) -> Option<Value> {
    if is_kind_computed_atom(vm, atom) {
        return None;
    }
    let start = vm.intrinsics.number_proto?;
    on_chain(vm, Some(start), atom)
}
/// Whether reading a position that an array does not have gives `undefined`: no prototype has any.
pub(super) fn no_inherited_elements(vm: &Vm, array: ObjectId) -> bool {
    has_no_elements(vm, vm.heap.header(array).proto)
}
/// Whether neither this object nor its prototypes have elements.
pub(super) fn has_no_elements(vm: &Vm, mut at: Option<ObjectId>) -> bool {
    while let Some(id) = at {
        let h = vm.heap.header(id);
        let plain = matches!(h.kind, ObjectKind::Ordinary | ObjectKind::Array);
        if !plain
            || h.elements
                .is_some_and(|e| vm.heap.elements.get(e).is_some_and(|e| !e.is_empty()))
        {
            return false;
        }
        at = h.proto;
    }
    true
}
/// Set in the second word of `GetArgument` when that has the position itself, and no register.
pub const ARGUMENT_CONSTANT: u32 = crate::vm::arguments::ARG_INDEX_IMM;
/// Set in the second word of `GetArgument` when reading a kept rest parameter.
pub const ARGUMENT_REST: u32 = crate::vm::arguments::ARG_REST;
/// The last byte of `HasPrivateKey` when a cache and no register has the key.
pub const HAS_THROUGH_CACHE: u8 = crate::compiler::bytecode::HAS_THROUGH_CACHE;
/// Scripts of the engine itself, which run when a page first needs them.
pub const LATE_SCRIPTS: [&str; 7] = [
    crate::builtins::generator::ITERATOR_HELPERS,
    crate::builtins::generator::ITERATOR_METHODS,
    crate::builtins::array::COLD_PRELUDE,
    crate::builtins::promise::COMBINATORS_PRELUDE,
    crate::builtins::collections::SET_OPS_PRELUDE,
    crate::builtins::disposable::DISPOSABLE_PRELUDE,
    crate::builtins::atomics::WAIT_HELPER_PRELUDE,
];
/// How many instances of a class are large before Wind knows how much room they need.
pub const LARGE_INSTANCES: u32 = instance::SAMPLES;
/// What another visit can find this name by, if anything.
pub fn shared_name(vm: &Vm, atom: Atom) -> Option<String> {
    if let Some(symbol) = atom.symbol_id() {
        return vm.symbol_name(symbol);
    }
    let name = vm.atoms.resolve(atom)?;
    (!super::symbols::is_symbol_name(name)).then(|| name.to_owned())
}
pub fn shared_atom(vm: &mut Vm, name: &str) -> Atom {
    match vm.symbol_named(name) {
        Some(symbol) => Atom::from_symbol(symbol),
        None => vm.atoms.intern(name),
    }
}
/// Parses an ASCII hex escape of `n` digits (`\xHH` or `\uHHHH`), returning the byte if `< 128`.
fn parse_ascii_hex(bytes: &[u8], i: &mut usize, n: usize) -> Option<u8> {
    if *i + n > bytes.len() {
        return None;
    }
    let mut val = 0u32;
    for &b in &bytes[*i..*i + n] {
        let d = match b {
            b'0'..=b'9' => u32::from(b - b'0'),
            b'a'..=b'f' => u32::from(b - b'a' + 10),
            b'A'..=b'F' => u32::from(b - b'A' + 10),
            _ => return None,
        };
        val = (val << 4) | d;
    }
    *i += n;
    u8::try_from(val).ok().filter(|&b| b < 128)
}

/// Parses a single-byte escape after `\`. Returns `None` for classes, assertions, or backrefs.
fn parse_single_escape(bytes: &[u8], i: &mut usize) -> Option<u8> {
    let b = *bytes.get(*i)?;
    *i += 1;
    match b {
        b't' => Some(b'\t'),
        b'n' => Some(b'\n'),
        b'r' => Some(b'\r'),
        b'f' => Some(b'\x0C'),
        b'v' => Some(b'\x0B'),
        b'0' if !bytes.get(*i).is_some_and(u8::is_ascii_digit) => Some(0),
        b'x' => parse_ascii_hex(bytes, i, 2),
        b'u' => parse_ascii_hex(bytes, i, 4),
        b'/' | b'.' | b'-' | b'\\' | b'+' | b'*' | b'?' | b'[' | b']' | b'(' | b')' | b'{'
        | b'}' | b'^' | b'$' | b'|' | b':' | b',' | b'_' | b' ' => Some(b),
        _ => None,
    }
}

fn mask_set(lo: &mut u64, hi: &mut u64, b: u8, icase: bool) {
    let mut put = |c: u8| {
        if c < 64 {
            *lo |= 1u64 << c;
        } else if c < 128 {
            *hi |= 1u64 << (c - 64);
        }
    };
    put(b);
    if icase && b.is_ascii_alphabetic() {
        put(b ^ 0x20);
    }
}

/// Adds an ASCII character-class escape (`\d`, `\w`, `\s`) to `(lo, hi)`.
fn add_class_escape(b: u8, lo: &mut u64, hi: &mut u64) -> bool {
    match b {
        b'd' => {
            for c in b'0'..=b'9' {
                mask_set(lo, hi, c, false);
            }
            true
        }
        b'w' => {
            for c in b'0'..=b'9' {
                mask_set(lo, hi, c, false);
            }
            for c in b'A'..=b'Z' {
                mask_set(lo, hi, c, false);
            }
            for c in b'a'..=b'z' {
                mask_set(lo, hi, c, false);
            }
            mask_set(lo, hi, b'_', false);
            true
        }
        b's' => {
            for &c in b" \t\n\r\x0B\x0C" {
                mask_set(lo, hi, c, false);
            }
            true
        }
        _ => false,
    }
}

/// Parses a non-negated ASCII `[...]` class starting past `[`, returning its 128-bit mask.
fn parse_ascii_class(bytes: &[u8], i: &mut usize, icase: bool) -> Option<(u64, u64)> {
    if bytes.get(*i) == Some(&b'^') {
        return None;
    }
    let (mut lo, mut hi) = (0u64, 0u64);
    while *i < bytes.len() {
        let b = bytes[*i];
        if b == b']' {
            *i += 1;
            return Some((lo, hi));
        }
        let first = if b == b'\\' {
            *i += 1;
            let esc = *bytes.get(*i)?;
            if add_class_escape(esc, &mut lo, &mut hi) {
                *i += 1;
                continue;
            }
            parse_single_escape(bytes, i)?
        } else {
            *i += 1;
            b
        };
        if bytes.get(*i) == Some(&b'-') && bytes.get(*i + 1).is_some_and(|&c| c != b']') {
            *i += 1;
            let end = if bytes[*i] == b'\\' {
                *i += 1;
                parse_single_escape(bytes, i)?
            } else {
                let c = bytes[*i];
                *i += 1;
                c
            };
            if end < first || end >= 128 {
                return None;
            }
            for c in first..=end {
                mask_set(&mut lo, &mut hi, c, icase);
            }
        } else {
            mask_set(&mut lo, &mut hi, first, icase);
        }
    }
    None
}

/// Whether `bytes` contains an unescaped top-level `|` outside `[...]` and `(...)`.
fn has_top_level_alt(bytes: &[u8]) -> bool {
    let mut i = 0;
    let mut in_class = false;
    let mut depth = 0u32;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if in_class {
            in_class = b != b']';
        } else if b == b'[' {
            in_class = true;
        } else if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth = depth.saturating_sub(1);
        } else if b == b'|' && depth == 0 {
            return true;
        }
        i += 1;
    }
    false
}

/// Parses a quantifier at `*i`, returning `Some(true)` if optional (`*`, `?`, `{0,...}`).
fn parse_quantifier_optional(bytes: &[u8], i: &mut usize) -> Option<bool> {
    let opt = match bytes.get(*i).copied() {
        Some(b'*' | b'?') => {
            *i += 1;
            true
        }
        Some(b'+') => {
            *i += 1;
            false
        }
        Some(b'{') => {
            let mut j = *i + 1;
            let start = j;
            let mut min = 0u32;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                min = min
                    .saturating_mul(10)
                    .saturating_add(u32::from(bytes[j] - b'0'));
                j += 1;
            }
            if j == start {
                return None;
            }
            if bytes.get(j) == Some(&b',') {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
            }
            if bytes.get(j) != Some(&b'}') {
                return None;
            }
            *i = j + 1;
            min == 0
        }
        _ => return Some(false),
    };
    if bytes.get(*i) == Some(&b'?') {
        *i += 1;
    }
    Some(opt)
}

/// Conservative anchored-start reject mask for a `StringId` pattern in `vm`.
pub fn anchored_start_reject_id(
    vm: &Vm,
    source: crate::value::StringId,
    flags: u16,
) -> Option<(u32, u64, u64)> {
    let bytes = vm.heap.strings.ascii_bytes(source)?;
    let pat = core::str::from_utf8(bytes).ok()?;
    anchored_start_reject(pat, flags)
}

/// Conservative anchored-start ASCII reject mask `(min_len, first_lo, first_hi)` for `rx.test`.
pub fn anchored_start_reject(pattern: &str, flags: u16) -> Option<(u32, u64, u64)> {
    use crate::parser::RegExpFlags as F;
    let bad = F::GLOBAL | F::STICKY | F::MULTILINE | F::UNICODE | F::UNICODE_SETS;
    if flags & bad != 0 || !pattern.starts_with('^') || !pattern.is_ascii() {
        return None;
    }
    let bytes = pattern.as_bytes();
    if has_top_level_alt(bytes) {
        return None;
    }
    let icase = flags & F::IGNORE_CASE != 0;
    let (mut lo, mut hi) = (0u64, 0u64);
    let mut i = 1;
    while i < bytes.len() {
        let (mut a_lo, mut a_hi) = (0u64, 0u64);
        match bytes[i] {
            b'[' => {
                i += 1;
                (a_lo, a_hi) = parse_ascii_class(bytes, &mut i, icase)?;
            }
            b'\\' => {
                i += 1;
                let esc = *bytes.get(i)?;
                if add_class_escape(esc, &mut a_lo, &mut a_hi) {
                    i += 1;
                } else {
                    let c = parse_single_escape(bytes, &mut i)?;
                    mask_set(&mut a_lo, &mut a_hi, c, icase);
                }
            }
            b'^' | b'$' | b'.' | b'(' | b')' | b'|' | b'*' | b'+' | b'?' | b'{' | b'}' => {
                return None;
            }
            c => {
                i += 1;
                mask_set(&mut a_lo, &mut a_hi, c, icase);
            }
        }
        let optional = parse_quantifier_optional(bytes, &mut i)?;
        lo |= a_lo;
        hi |= a_hi;
        if !optional {
            return (lo != u64::MAX || hi != u64::MAX).then_some((1, lo, hi));
        }
    }
    None
}

/// Returns `byte` when `pattern` splits on runs of one ASCII byte (`c+`, `\c+`, `[c]+`, `[\c]+`).
pub fn single_byte_plus_class(pattern: &str, flags: u16) -> Option<u8> {
    use crate::parser::RegExpFlags as F;
    if flags & (F::STICKY | F::IGNORE_CASE) != 0 || !pattern.is_ascii() {
        return None;
    }
    let body = pattern.strip_suffix('+')?;
    let bytes = body.as_bytes();
    let inner = match bytes {
        [b'[', rest @ .., b']'] if !rest.starts_with(b"^") => rest,
        _ => bytes,
    };
    match inner {
        [b'\\', ..] => {
            let mut i = 1;
            let b = parse_single_escape(inner, &mut i)?;
            (i == inner.len()).then_some(b)
        }
        [c] if !matches!(
            *c,
            b'^' | b'$'
                | b'.'
                | b'*'
                | b'+'
                | b'?'
                | b'('
                | b')'
                | b'['
                | b']'
                | b'{'
                | b'}'
                | b'|'
                | b'\\'
        ) =>
        {
            Some(*c)
        }
        _ => None,
    }
}

/// Compiles a script the way `Vm::eval_source_named` does.
pub fn compile_source(vm: &mut Vm, source: &str) -> Result<ChunkId, crate::error::JsError> {
    crate::vm::lazy::compile_script_chunk(vm, source)
}
/// Compiles a built-in prelude eagerly, the way `evaluate_late_builtin` does.
pub fn compile_source_eager(vm: &mut Vm, source: &str) -> Result<ChunkId, crate::error::JsError> {
    let was_lazy = vm.lazy_enabled;
    vm.lazy_enabled = false;
    let out = crate::vm::lazy::compile_script_chunk(vm, source);
    vm.lazy_enabled = was_lazy;
    out
}
fn stub_id(vm: &Vm, chunk: ChunkId) -> Option<u32> {
    let entry = vm.chunks.get(chunk)?;
    if let crate::compiler::bytecode::ChunkStorage::Lazy(id) = entry.storage {
        return Some(id);
    }
    let code = &entry.as_resident()?.code;
    let first = code.first().map(|&word| decode_op(word));
    (first == Some(Opcode::CompileLazy)).then(|| code[1])
}
/// Whether Wind has put off compiling this function.
#[inline]
pub fn is_stub(vm: &Vm, chunk: ChunkId) -> bool {
    stub_id(vm, chunk).is_some()
}
/// Where a function is in its script.
pub fn place_of(vm: &Vm, chunk: ChunkId) -> Option<(u32, u32)> {
    // A stub's own span is wrong when its enclosing function was put off as well.
    if let Some(id) = stub_id(vm, chunk) {
        let entry = vm.lazy_store.entry(id)?;
        return Some((entry.source_start, entry.source_end));
    }
    match &vm.chunks.get(chunk)?.storage {
        crate::compiler::bytecode::ChunkStorage::Resident(body) => {
            Some((body.source_span.start, body.source_span.end))
        }
        crate::compiler::bytecode::ChunkStorage::Swapped(meta) => {
            Some((meta.source_span.start, meta.source_span.end))
        }
        _ => None,
    }
}
/// Upvalue descriptors of a chunk, whether resident or still lazy.
pub fn chunk_upvalues(vm: &Vm, chunk: ChunkId) -> Option<Vec<UpvalueDesc>> {
    match &vm.chunks.get(chunk)?.storage {
        crate::compiler::bytecode::ChunkStorage::Resident(body) => Some(body.upvalues.clone()),
        crate::compiler::bytecode::ChunkStorage::Lazy(id) => {
            Some(vm.lazy_store.plan_descs(*id).to_vec())
        }
        _ => None,
    }
}
/// Does what a stub's only instruction does, but for a function that need not be running.
pub fn compile_stub(vm: &mut Vm, chunk: ChunkId) -> Result<(), crate::error::JsError> {
    let Some(id) = stub_id(vm, chunk) else {
        return Ok(());
    };
    crate::compiler::lazy_store::compile_lazy_at(vm, id, chunk)?;
    if vm.gale.runs() {
        vm.gale_constants(chunk);
    }
    Ok(())
}
/// Upvalue `index` of a closure, whether its cell is open or closed.
pub(super) fn upvalue_of(vm: &Vm, closure: u32, index: usize) -> Option<Value> {
    let cell = upvalue_cell(vm, closure, index)?;
    Some(crate::vm::upvalue::read_cell(vm, cell))
}
pub(super) fn set_upvalue_of(vm: &mut Vm, closure: u32, index: usize, value: Value) {
    if let Some(cell) = upvalue_cell(vm, closure, index) {
        crate::vm::upvalue::write_cell(vm, cell, value);
    }
}
fn upvalue_cell(vm: &Vm, closure: u32, index: usize) -> Option<crate::value::UpvalId> {
    let header = vm.heap.header(ObjectId::from_raw(closure)?);
    if header.kind != ObjectKind::Closure {
        return None;
    }
    let raw = header.payload as u32;
    let list_id = if header.flags & crate::heap::FLAG_INLINE_UPVALS != 0 {
        crate::heap::UpvalListId::from_raw(raw)?
    } else {
        vm.heap.closures.get_raw(raw)?.upvalues
    };
    vm.heap.upval_lists.slice(list_id).get(index).copied()
}
/// The value under `key` in a real `Map`: `None` when `map` is something else, `Some(None)` when it
/// has no such key.
pub(super) fn map_entry(vm: &mut Vm, map: Value, key: Value) -> Option<Option<Value>> {
    let header = vm.heap.header(map.as_object()?);
    if header.kind != ObjectKind::Map {
        return None;
    }
    Some(
        crate::builtins::collections::keyed::lookup::<(Value, Value)>(
            vm,
            header.payload as u32,
            key,
        )
        .map(|entry| entry.1),
    )
}
