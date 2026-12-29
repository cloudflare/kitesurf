use super::ic::{
    element_value_to_index, may_add, place, place_inline, probe_has_on_proto, probe_or_search,
};
use super::prop_policy::{is_exotic_raw, is_global};
use crate::value::{ObjectId, ShapeId, StringId, SymbolId, Value};
    let Some(text) = key.as_string() else {
        return match key.as_symbol() {
            Some(symbol) => write_symbol(vm, object, symbol, value),
            None => write_slow(vm, object, key, value),
        };
    };
    if kind == ObjectKind::Ordinary as u8 && elements == 0 {
    if is_global(vm, pid) {
    if let Some(symbol) = key.as_symbol() {
        return in_symbol_in_loop(vm, pin, word, payload, symbol);
    }
    if is_global(vm, id) {

/// Reads `id[symbol]` for non-exotic objects through `ProtoCache`'s shape and prototype tables.
/// Accessors, proxies, host objects, private names, and globals return `Value::EMPTY`.
#[inline(never)]
pub(super) fn read_symbol(vm: &mut Vm, id: ObjectId, symbol: SymbolId) -> Value {
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) || is_global(vm, id) {
        return Value::EMPTY;
    }
    let g = id.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(g..).and_then(|s| s.first_chunk::<2>()) else {
        return Value::EMPTY;
    };
    let shape = ShapeId(g0[0] as u32);
    let word3 = g1[1];
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if is_exotic_raw(shape, kind) {
        return Value::EMPTY;
    }
    if shape.is_dynamic() {
        if let Some(slot) = place_inline(vm, shape, atom) {
            if slot.flags.is_accessor() {
                return Value::EMPTY;
            }
            return read_slot_fast(vm, id, g, ((word3 >> 24) & 0xFF) as u16, slot.offset);
        }
    } else if shape == ShapeId::DICT {
        let aux = (g0[1] >> 32) as u32;
        if let Some(entry) = vm.heap.dicts.get_raw(aux).and_then(|d| d.get(atom)) {
            return if entry.flags.is_accessor() || entry.value.is_empty() {
                Value::EMPTY
            } else {
                entry.value
            };
        }
    } else if shape != ShapeId::EMPTY && shape != ShapeId::DENSE_ARRAY {
        return Value::EMPTY;
    }
    let Some(proto) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        return Value::UNDEFINED;
    };
    probe_or_search(vm, proto, atom)
}

/// Reads `str[symbol]` directly from `String.prototype` through `ProtoCache`.
/// Private names, accessors, and exotic prototypes return `Value::EMPTY` for the slow path.
#[inline(never)]
pub(super) fn read_string_symbol(vm: &mut Vm, symbol: SymbolId) -> Value {
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) {
        return Value::EMPTY;
    }
    let Some(proto) = vm.intrinsics.string_proto else {
        return Value::UNDEFINED;
    };
    probe_or_search(vm, proto, atom)
}

/// Assigns `id[symbol] = value` for non-exotic objects without leaving the keyed path.
/// Setters, read-only slots, non-extensible adds, proxies, and hosts return `false`.
#[inline(never)]
pub(super) fn write_symbol(vm: &mut Vm, id: ObjectId, symbol: SymbolId, value: Value) -> bool {
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) || is_global(vm, id) {
        return false;
    }
    let g = id.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(g..).and_then(|s| s.first_chunk::<2>()) else {
        return false;
    };
    let shape = ShapeId(g0[0] as u32);
    let word3 = g1[1];
    let flags = word3 as u16;
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if is_exotic_raw(shape, kind) {
        return false;
    }
    if shape.is_dynamic()
        && let Some(slot) = place_inline(vm, shape, atom)
    {
        let inline_cap = ((word3 >> 24) & 0xFF) as u16;
        return write_dynamic_slot(vm, id, g, flags, inline_cap, slot, value);
    }
    if shape == ShapeId::DICT {
        return plain_object::assign(vm, id, atom, value);
    }
    if kind != ObjectKind::Ordinary as u8 {
        return false;
    }
    let header = vm.heap.header(id);
    header.is_extensible()
        && may_add(vm, header.proto, atom)
        && add_computed(vm, id, header, atom, value).is_ok()
}

/// Evaluates `symbol in target` inside `loop_ops::run` via `ProtoCache` without `exec_ext`.
/// Proxies, host objects, globals, non-object targets, and private names bail to `exec_ext`.
#[inline(never)]
fn in_symbol_in_loop(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
    symbol: SymbolId,
) -> Option<NonZeroI32> {
    let id = pin.reg(usize::from((payload >> 8) as u8)).as_object()?;
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) || is_global(vm, id) {
        return None;
    }
    let g = id.raw() as usize;
    let &[g0, g1] = vm.heap.cells.get(g..)?.first_chunk::<2>()?;
    let shape = ShapeId(g0[0] as u32);
    let kind = ((g1[1] >> 16) & 0xFF) as u8;
    if is_exotic_raw(shape, kind) {
        return None;
    }
    let dst = usize::from(decode_bx(word) as u8);
    if shape.is_dynamic() {
        if place_inline(vm, shape, atom).is_some() {
            pin.set_reg(dst, Value::TRUE);
            return Some(STEP_TWO);
        }
    } else if shape == ShapeId::DICT {
        let aux = (g0[1] >> 32) as u32;
        if vm.heap.dicts.get_raw(aux)?.contains_key(atom) {
            pin.set_reg(dst, Value::TRUE);
            return Some(STEP_TWO);
        }
    } else if shape != ShapeId::EMPTY && shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    let Some(proto) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        pin.set_reg(dst, Value::FALSE);
        return Some(STEP_TWO);
    };
    let found = probe_has_on_proto(vm, proto, atom)?;
    pin.set_reg(dst, crate::vm::dispatch_cold::bool_value(found));
    Some(STEP_TWO)
}
