// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dynamic object environment records for `with` statements and their closures.

use crate::atom::Atom;
use crate::compiler::bytecode::{ExtOp, SCOPE_FROM_CLOSURE};
use crate::error::{ErrorKind, JsError, error_wrap};
use crate::heap::{FLAG_INLINE_UPVALS, FLAG_VAR_OBJECT, ObjectKind, ObjHeader, SlabClass, UpvalListId};
use crate::host::HostHooks;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ShapeId, Value};

use super::super::frame::FRAME_IS_STRICT;
use super::{
    ExtArgs, ExtOutcome, Step, Vm, chunk_atom, iter, ops, property, property_cold, read_reg,
    set_dest, top_chunk, write_reg,
};

#[optimize(size)]
fn frame_strict(vm: &Vm) -> bool {
    vm.frames
        .last()
        .is_some_and(|frame| frame.has_flag(FRAME_IS_STRICT))
}

#[optimize(size)]
fn variable_dict_raw(vm: &Vm, value: Value) -> Option<u32> {
    let id = value.as_object()?;
    let h = vm.heap.header(id);
    let variable = h.kind == ObjectKind::Ordinary
        && h.shape == ShapeId::DICT
        && h.proto.is_none()
        && vm
            .heap
            .dicts
            .get_raw(h.aux)
            .is_some_and(|dict| dict.get(Atom::EVAL_VARS).is_some());
    variable.then_some(h.aux)
}

#[optimize(size)]
pub(super) fn is_variable_object(vm: &Vm, value: Value) -> bool {
    value.as_object().is_some_and(|id| {
        let header = vm.heap.header(id);
        header.kind == ObjectKind::Ordinary && header.flags & FLAG_VAR_OBJECT != 0
    })
}

/// Checks a variable object without rooting. `None` means `value` is a `with` object;
/// `Some(false)` skips a variable object holding only `Atom::EVAL_VARS` without scanning.
fn variable_object_lookup(vm: &Vm, value: Value, atom: Atom) -> Option<bool> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary || header.flags & FLAG_VAR_OBJECT == 0 {
        return None;
    }
    let found = vm
        .heap
        .dicts
        .get_raw(header.aux)
        .is_some_and(|dict| dict.len() > 1 && dict.get(atom).is_some());
    Some(found)
}

#[optimize(size)]
fn new_variable_object(vm: &mut Vm) -> Value {
    let mut dict = DictObject::new();
    dict.insert(
        Atom::EVAL_VARS,
        PropertyFlags::DEFAULT,
        Value::TRUE,
        Value::UNDEFINED,
    );
    let raw = vm.heap.alloc_dict(dict);
    let mut h = ObjHeader::new(ObjectKind::Ordinary);
    h.flags |= FLAG_VAR_OBJECT;
    h.shape = ShapeId::DICT;
    h.aux = raw.raw();
    h.proto = None;
    let id = vm.rooted_alloc_object(SlabClass::Class3, h);
    Value::from_object(id)
}

#[optimize(size)]
pub(super) fn source_node(vm: &Vm, base: usize, source: u8) -> Option<Value> {
    if source == SCOPE_FROM_CLOSURE {
        let frame = vm.frames.last().copied()?;
        let header = vm.heap.header(frame.closure());
        if header.kind != ObjectKind::Closure || header.flags & FLAG_INLINE_UPVALS != 0 {
            return None;
        }
        let closure = vm.heap.closures.get_raw(header.payload as u32)?;
        return closure.env.map(Value::from_object);
    }
    let value = read_reg(vm, base, source);
    (!value.is_undefined()).then_some(value)
}

#[optimize(size)]
pub(super) fn to_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    if value.is_nullish() {
        return Err(property::type_error(
            "Cannot convert undefined or null to object",
        ));
    }
    if value.is_object() {
        return Ok(value);
    }
    let boxed = crate::builtins::number::box_primitive(vm, host, value)?;
    if boxed.is_undefined() {
        return Err(property::type_error("Cannot convert value to object"));
    }
    Ok(boxed)
}

#[optimize(size)]
pub(super) fn capture_closure_env(
    vm: &mut Vm,
    base: usize,
    payload: u32,
    object: crate::value::ObjectId,
) {
    let source = ((payload >> 16) & 0xFF) as u8;
    if source == 0 {
        return;
    }
    let Some(node) = source_node(vm, base, source) else {
        return;
    };
    let Some(env) = node.as_object() else {
        return;
    };
    let mut header = vm.heap.header(object);
    if header.kind != ObjectKind::Closure {
        return;
    }
    let index = header.payload as u32;
    let inline = header.flags & FLAG_INLINE_UPVALS != 0;
    if index == 0 || inline {
        let upvalues = if inline {
            UpvalListId::from_raw(index).unwrap_or(UpvalListId::EMPTY)
        } else {
            UpvalListId::EMPTY
        };
        let new_index = vm.heap.alloc_closure(crate::heap::ClosureData {
            env: Some(env),
            upvalues,
            home: None,
        });
        let chunk = super::upvalue::closure_chunk(header);
        header.flags &= !FLAG_INLINE_UPVALS;
        header.payload = crate::vm::closure_payload(new_index, chunk);
        vm.heap.set_header(object, &header);
        return;
    }
    if let Some(mut data) = vm.heap.closures.get_raw_mut(index) {
        data.env = Some(env);
    }
}

#[optimize(size)]
fn scope_node(vm: &Vm, value: Value) -> Option<(Value, Value)> {
    let id = value.as_object()?;
    let elements = vm.heap.header(id).elements?;
    let object = vm.heap.elements.get_elem(elements, 0)?;
    let parent = vm
        .heap
        .elements
        .get_elem(elements, 1)
        .unwrap_or(Value::UNDEFINED);
    Some((object, parent))
}

/// Skips `FindScope` when the chain is empty, depth is zero, or holds one sentinel-only
/// variable object, avoiding root setup, `run_ext`, and chunk atom decoding.
pub(super) fn skip_empty_scope(vm: &mut Vm, base: usize, args: ExtArgs) -> bool {
    let depth = args.b2();
    let source = (args.arg0 >> 8) as u8;
    let Some(node) = (depth != 0)
        .then(|| source_node(vm, base, source))
        .flatten()
    else {
        write_reg(vm, base, args.reg0(), Value::UNDEFINED);
        return true;
    };
    let Some((obj, parent)) = scope_node(vm, node) else {
        return false;
    };
    if !parent.is_undefined() {
        return false;
    }
    let Some(id) = obj.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary || header.flags & FLAG_VAR_OBJECT == 0 {
        return false;
    }
    let empty = vm
        .heap
        .dicts
        .get_raw(header.aux)
        .is_some_and(|dict| dict.len() <= 1);
    if !empty {
        return false;
    }
    write_reg(vm, base, args.reg0(), Value::UNDEFINED);
    true
}

pub(crate) fn skip_empty_scope_step(
    vm: &mut Vm,
    base: usize,
    word: u32,
    payload: u32,
) -> Option<core::num::NonZeroI32> {
    let args = ExtArgs {
        arg0: (word >> 16) as u16,
        payload,
    };
    if !skip_empty_scope(vm, base, args) {
        return None;
    }
    core::num::NonZeroI32::new(2 + (payload >> 24) as i32)
}

#[optimize(size)]
fn find_binding(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    source: u8,
    depth: u8,
    atom: Atom,
) -> Result<Option<Value>, JsError> {
    let unscopables = Atom::from_symbol(crate::builtins::symbol::SYMBOL_UNSCOPABLES);
    let mut node = source_node(vm, base, source);
    let mut walked = 0u16;
    let step_base = vm.heap.roots.len();
    while let Some(value) = node {
        vm.heap.roots.truncate(step_base);
        if depth != u8::MAX && walked >= u16::from(depth) {
            break;
        }
        walked += 1;
        let Some((obj, parent)) = scope_node(vm, value) else {
            break;
        };
        if let Some(found) = variable_object_lookup(vm, obj, atom) {
            if found {
                return Ok(Some(obj));
            }
            node = (!parent.is_undefined()).then_some(parent);
            continue;
        }
        vm.root_temp(value);
        vm.root_temp(obj);
        vm.root_temp(parent);
        if property_cold::has_property_full(vm, host, obj, atom)? {
            let unc = property::get_property(vm, host, obj, unscopables)?;
            vm.root_temp(unc);
            if unc.is_object() {
                let blocked = property::get_property(vm, host, unc, atom)?;
                if ops::to_boolean(vm, blocked) {
                    node = (!parent.is_undefined()).then_some(parent);
                    continue;
                }
            }
            return Ok(Some(obj));
        }
        node = (!parent.is_undefined()).then_some(parent);
    }
    Ok(None)
}

#[optimize(size)]
fn missing_with_error(vm: &Vm, atom: Atom) -> JsError {
    let name = vm.atoms.resolve(atom).unwrap_or("<with>");
    error_wrap(ErrorKind::ReferenceError, "", name, " is not defined")
}

#[optimize(size)]
fn op_atom(vm: &mut Vm, index: u16) -> Result<Atom, JsError> {
    let Some(chunk) = top_chunk(vm) else {
        return Err(crate::error::error(
            ErrorKind::InternalError,
            "scope operation without a chunk",
        ));
    };
    chunk_atom(vm, chunk, index)
}

#[optimize(size)]
fn push_scope(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
) -> Result<(), JsError> {
    let dst = args.reg0();
    let object_reg = args.b0();
    let obj = if object_reg == 0xFF {
        new_variable_object(vm)
    } else {
        let raw = read_reg(vm, base, object_reg);
        let obj = to_object(vm, host, raw)?;
        vm.has_dynamic_binding = true;
        obj
    };
    let parent = source_node(vm, base, args.b1()).unwrap_or(Value::UNDEFINED);
    vm.root_temp(obj);
    vm.root_temp(parent);
    let node = iter::array_from_values(vm, &[obj, parent]);
    write_reg(vm, base, dst, node);
    Ok(())
}

#[optimize(size)]
fn find_scope(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    instr_pc: u32,
    pc: &mut u32,
) -> Result<(), JsError> {
    let dst = args.reg0();
    let source = (args.arg0 >> 8) as u8;
    let atom = op_atom(vm, args.atom16())?;
    let found = find_binding(vm, host, base, source, args.b2(), atom)?;
    write_reg(vm, base, dst, found.unwrap_or(Value::UNDEFINED));
    if found.is_none() {
        *pc = instr_pc + 2 + u32::from(args.b3());
    }
    Ok(())
}

#[optimize(size)]
fn scope_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
) -> Result<(), JsError> {
    let dst = args.reg0();
    let obj = read_reg(vm, base, (args.arg0 >> 8) as u8);
    let atom = op_atom(vm, args.atom16())?;
    let strict = frame_strict(vm);
    let value = if !property_cold::has_property_full(vm, host, obj, atom)? {
        if strict {
            return Err(missing_with_error(vm, atom));
        }
        Value::UNDEFINED
    } else {
        property::get_property(vm, host, obj, atom)?
    };
    set_dest(vm, base + usize::from(dst), value);
    Ok(())
}

#[optimize(size)]
fn scope_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
) -> Result<(), JsError> {
    let value = read_reg(vm, base, args.reg0());
    let obj = read_reg(vm, base, (args.arg0 >> 8) as u8);
    let atom = op_atom(vm, args.atom16())?;
    let strict = frame_strict(vm);
    let exists = property_cold::has_property_full(vm, host, obj, atom)?;
    if !exists && strict {
        return Err(missing_with_error(vm, atom));
    }
    let _ = property::set_property(vm, host, obj, atom, value, strict)?;
    Ok(())
}

#[optimize(size)]
fn scope_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
) -> Result<(), JsError> {
    let dst = args.reg0();
    let obj = read_reg(vm, base, (args.arg0 >> 8) as u8);
    let atom = op_atom(vm, args.atom16())?;
    let deleted = property_cold::delete_property(vm, host, obj, atom)?;
    set_dest(vm, base + usize::from(dst), super::bool_value(deleted));
    Ok(())
}

#[optimize(size)]
fn scope_this(vm: &mut Vm, base: usize, args: ExtArgs) -> Result<(), JsError> {
    let reg = args.reg0();
    let value = read_reg(vm, base, reg);
    if is_variable_object(vm, value) {
        write_reg(vm, base, reg, Value::UNDEFINED);
    }
    Ok(())
}

#[optimize(size)]
fn variable_scope(vm: &mut Vm, base: usize, args: ExtArgs) -> Result<(), JsError> {
    let dst = args.reg0();
    let source = (args.arg0 >> 8) as u8;
    let atom = op_atom(vm, args.atom16())?;
    let declare = args.b2() != 0;
    let mut node = source_node(vm, base, source);
    let mut found = Value::UNDEFINED;
    let step_base = vm.heap.roots.len();
    while let Some(value) = node {
        vm.heap.roots.truncate(step_base);
        vm.root_temp(value);
        let Some((obj, parent)) = scope_node(vm, value) else {
            break;
        };
        vm.root_temp(obj);
        vm.root_temp(parent);
        if let Some(raw) = variable_dict_raw(vm, obj) {
            vm.has_dynamic_binding = true;
            if declare
                && let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw)
                && dict.get(atom).is_none()
            {
                dict.insert(
                    atom,
                    PropertyFlags::DEFAULT,
                    Value::UNDEFINED,
                    Value::UNDEFINED,
                );
            }
            found = obj;
            break;
        }
        node = (!parent.is_undefined()).then_some(parent);
    }
    write_reg(vm, base, dst, found);
    Ok(())
}

#[optimize(size)]
fn global_delete_op(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
) -> Result<(), JsError> {
    let dst = args.reg0();
    let atom = op_atom(vm, args.atom16())?;
    let deleted = if super::direct_eval::is_lexical_global(vm, atom)
        || vm.live_globals.contains_key(&atom)
    {
        false
    } else if let Some(global) = vm.global_object {
        let deleted = property_cold::delete_property(vm, host, Value::from_object(global), atom)?;
        if deleted {
            super::clear_global_identifier(vm, atom);
        }
        deleted
    } else {
        vm.global_binding(atom).is_none()
    };
    set_dest(vm, base + usize::from(dst), super::bool_value(deleted));
    Ok(())
}

#[optimize(size)]
pub(super) fn scope_op(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    op: ExtOp,
    args: ExtArgs,
    instr_pc: u32,
    pc: &mut u32,
) -> Step {
    let result = match op {
        ExtOp::PushScope => push_scope(vm, host, base, args),
        ExtOp::FindScope => find_scope(vm, host, base, args, instr_pc, pc),
        ExtOp::ScopeGet => scope_get(vm, host, base, args),
        ExtOp::ScopeSet => scope_set(vm, host, base, args),
        ExtOp::ScopeThis => scope_this(vm, base, args),
        ExtOp::ScopeDelete => scope_delete(vm, host, base, args),
        ExtOp::GlobalDelete => global_delete_op(vm, host, base, args),
        ExtOp::VariableScope => variable_scope(vm, base, args),
        _ => return Ok(ExtOutcome::Unhandled),
    };
    result?;
    Ok(ExtOutcome::Continue)
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;

    use crate::error::ErrorKind;
    use crate::eval_fresh;

    #[test]
    fn with_assigns_object_property() {
        assert_eq!(
            eval_fresh("var o = { x: 1 }; with (o) { x = 2; } o.x").expect("with assign"),
            "2"
        );
        assert_eq!(
            eval_fresh("var x = 1; var o = {}; with (o) { x = 2; } x").expect("outer write"),
            "2"
        );
    }

    #[test]
    fn with_calls_function_with_object_this() {
        assert_eq!(
            eval_fresh(
                "var o = { f: function() { return this === o; } }; var r; \
                 with (o) { r = f(); } r"
            )
            .expect("with this"),
            "true"
        );
        assert_eq!(
            eval_fresh(
                "var o = { f: function() { return this === o; } }; var r; \
                 with (o) { r = (function() { return f(); })(); } r"
            )
            .expect("with closure this"),
            "true"
        );
    }

    #[test]
    fn with_respects_unscopables() {
        let source = "var x = 0; var o = { x: 1 }; o[Symbol.unscopables] = { x: true }; \
                      var r; with (o) { r = x; } r";
        assert_eq!(eval_fresh(source).expect("unscopables"), "0");
        let visible = "var x = 0; var o = { x: 1 }; o[Symbol.unscopables] = { x: false }; \
                       var r; with (o) { r = x; } r";
        assert_eq!(eval_fresh(visible).expect("visible"), "1");
    }

    #[test]
    fn with_nullish_throws_and_restores_on_throw() {
        let error = eval_fresh("with (null) {}").expect_err("null must throw");
        assert_eq!(error.kind, ErrorKind::TypeError);
        let source = "var a = 1; try { with ({ a: 2 }) { a = 3; throw 1; } } catch (e) {} \
                      var b = 1, o = { b: 2 }; with (o) { try { with ({ b: 4 }) { throw 2; } } \
                      catch (e) {} b = 5; } [a, b, o.b].join()";
        assert_eq!(eval_fresh(source).expect("restore"), "1,1,5");
    }

    #[test]
    fn with_closures_capture_environment() {
        assert_eq!(
            eval_fresh(
                "var o = { x: 1 }; var g; with (o) { g = function() { return x; }; } \
                 o.x = 9; g()"
            )
            .expect("closure capture"),
            "9"
        );
        assert_eq!(
            eval_fresh("var o = { x: 1 }; var r; with (o) { r = typeof x; } r").expect("typeof"),
            "number"
        );
    }

    #[test]
    fn with_object_literal_closures_capture_environment() {
        assert_eq!(
            eval_fresh(
                "var o = { x: 1 }; var r; with (o) { r = { g: function() { return x; } }; } \
                 o.x = 9; r.g()"
            )
            .expect("property closure"),
            "9"
        );
        assert_eq!(
            eval_fresh(
                "var o = { x: 1 }; var r; with (o) { r = { g() { return x; } }; } o.x = 9; r.g()"
            )
            .expect("method closure"),
            "9"
        );
        assert_eq!(
            eval_fresh(
                "var x = 1; var r; with ({ y: 2 }) { r = { g: function() { return x; } }; } r.g()"
            )
            .expect("outer fallback"),
            "1"
        );
    }

    #[test]
    fn with_multiple_assignments_keep_binding_object() {
        assert_eq!(
            eval_fresh(
                "var o = { a: 'a', b: 'b' }; var r = ''; \
                 with (o) { r += a; a = 'x'; r += b; b = 'y'; a = 'z'; } \
                 [r, o.a, o.b, typeof a, typeof b].join('|')"
            )
            .expect("multiple assignments"),
            "ab|z|y|undefined|undefined"
        );
    }

    #[test]
    fn with_assignment_captures_binding_before_rhs() {
        let deleted = "var env = { NaN: 100 }; \
             with (env) { \
                 (function () { 'use strict'; NaN = (delete env.NaN, 0); })(); \
             }";
        let error = eval_fresh(deleted).expect_err("strict deleted binding must throw");
        assert_eq!(error.kind, ErrorKind::ReferenceError);
        assert_eq!(
            eval_fresh(
                "var env = { x: 1 }; \
                 with (env) { \
                     (function () { x = (delete env.x, 2); })(); \
                 } env.x"
            )
            .expect("sloppy delete creates binding"),
            "2"
        );
        assert_eq!(
            eval_fresh(
                "var g = 1; var o = { p: 2 }; \
                 with (o) { \
                     (function () { 'use strict'; g = 3; p = 4; })(); \
                 } [g, o.p].join()"
            )
            .expect("strict assignments still resolve"),
            "3,4"
        );
    }

    #[test]
    fn with_declarations_resolve_their_name_before_the_value() {
        for (source, expected) in [
            (
                "var o = { x: 1 }; with (o) { var x = delete o.x } [o.x, x].join()",
                "true,",
            ),
            (
                "var o = {}; with (o) { var x = (o.x = 1, 2) } [o.x, x].join()",
                "1,2",
            ),
            (
                "function f() { var o = { x: 1 }; with (o) { var x = delete o.x } return [o.x, x] } \
                 f().join()",
                "true,",
            ),
            (
                "var o = { a: 1, b: 2, c: 3 }; with (o) { \
                    var { a = (delete o.a, 4), k: b = (delete o.b, 5) } = {}, \
                        [c = (delete o.c, 6)] = [] } \
                 [o.a, o.b, o.c, a, b, c].join()",
                "4,5,6,,,",
            ),
            (
                "var o = { r: 0 }; with (o) { \
                    var [...r] = { *[Symbol.iterator]() { delete o.r; yield 7 } } } \
                 [o.r, r].join()",
                "7,",
            ),
        ] {
            assert_eq!(eval_fresh(source).expect(source), expected, "{source}");
        }
    }

    #[test]
    fn with_patterns_ask_for_each_name_before_its_property() {
        let source = "var log = []; \
            var key = { toString() { log.push('key'); return 'p' } }; \
            var source = { get p() { log.push('get') } }; \
            var env = new Proxy({}, { has(t, k) { log.push(k); return false } }); \
            var fallback = 0, target; \
            with (env) { var { [key]: target = fallback } = source } \
            log.join() + '=' + target";
        assert_eq!(
            eval_fresh(source).expect("order"),
            "source,key,key,target,get,fallback=0"
        );
    }

    #[test]
    fn with_nested_lexical_fallbacks_resolve_params_and_locals() {
        assert_eq!(
            eval_fresh("function f(x){ with({}){ with({}){ return x } } } f(7)").expect("2 deep"),
            "7"
        );
        assert_eq!(
            eval_fresh("function f(x){ with({}){ with({}){ with({}){ return x } } } } f(7)")
                .expect("3 deep"),
            "7"
        );
        assert_eq!(
            eval_fresh("function f(x){ let y = x + 1; with({}){ with({}){ return y } } } f(6)")
                .expect("local"),
            "7"
        );
        assert_eq!(
            eval_fresh("function f(x){ with({}){ with({}){ x = 2 } } return x } f(1)")
                .expect("param assign"),
            "2"
        );
        assert_eq!(
            eval_fresh(
                "function f(x){ let y = 1; with({}){ with({}){ y = x + 2 } } return y } f(3)"
            )
            .expect("local assign"),
            "5"
        );
        assert_eq!(
            eval_fresh("function f(x){ with({}){ with({}){ return typeof x } } } f(1)")
                .expect("param typeof"),
            "number"
        );
        assert_eq!(
            eval_fresh("function f(){ let y = 'a'; with({}){ with({}){ return typeof y } } } f()")
                .expect("local typeof"),
            "string"
        );
    }

    #[test]
    fn with_nested_shadowing_and_inner_declarations() {
        assert_eq!(
            eval_fresh("function f(x){ with({x:10}){ with({}){ return x } } } f(1)")
                .expect("outer with shadows"),
            "10"
        );
        assert_eq!(
            eval_fresh("function f(x){ with({x:10}){ with({x:20}){ return x } } } f(1)")
                .expect("inner with shadows"),
            "20"
        );
        assert_eq!(
            eval_fresh("function f(){ with({}){ let y = 1; with({}){ return y } } } f()")
                .expect("outer with local fallback"),
            "1"
        );
        assert_eq!(
            eval_fresh("function f(){ with({}){ let y = 1; with({y:8}){ return y } } } f()")
                .expect("inner with shadows block local"),
            "8"
        );
        assert_eq!(
            eval_fresh("function f(){ with({}){ with({y:8}){ let y = 1; return y } } } f()")
                .expect("inner body local shadows with"),
            "1"
        );
    }

    #[test]
    fn with_nested_object_expressions_resolve_through_outer_scopes() {
        assert_eq!(
            eval_fresh(
                "function f(x){ var o = {}; with(o){ with(o){ with(o){ return x } } } } f(7)"
            )
            .expect("local object"),
            "7"
        );
        assert_eq!(
            eval_fresh(
                "function f(x){ var o = {x:5}; with(o){ with(o){ with(o){ return x } } } } f(7)"
            )
            .expect("object property"),
            "5"
        );
        assert_eq!(
            eval_fresh("function f(x){ var o = {o: {x: 9}}; with(o){ with(o){ return x } } } f(7)")
                .expect("inner object expression"),
            "9"
        );
    }

    #[test]
    fn with_nested_falls_back_to_wide_locals() {
        let locals: String = (0..300)
            .map(|index| format!("let v{index} = {index};"))
            .collect();
        let read =
            format!("function f(){{ {locals} with({{}}){{ with({{}}){{ return v299 }} }} }} f()");
        assert_eq!(eval_fresh(&read).expect("wide read"), "299");
        let write = format!(
            "function f(){{ {locals} with({{}}){{ with({{}}){{ v299 = 5 }} }} return v299 }} f()"
        );
        assert_eq!(eval_fresh(&write).expect("wide write"), "5");
    }

    #[test]
    fn with_closures_fall_back_to_outer_upvalues() {
        assert_eq!(
            eval_fresh("function f(x){ with({}){ return (function(){ return x; })(); } } f(7)")
                .expect("closure read"),
            "7"
        );
        assert_eq!(
            eval_fresh(
                "function f(x){ with({}){ with({}){ return (function(){ return x; })(); } } } f(7)"
            )
            .expect("nested closure read"),
            "7"
        );
        assert_eq!(
            eval_fresh(
                "function f(x){ with({}){ return (function(){ \
                 return (function(){ return x; })(); })(); } } f(7)"
            )
            .expect("chained closure read"),
            "7"
        );
        assert_eq!(
            eval_fresh("function f(x){ with({x:10}){ return (function(){ return x; })(); } } f(7)")
                .expect("closure with binding"),
            "10"
        );
        assert_eq!(
            eval_fresh(
                "function f(x){ with({}){ with({}){ var g = function(){ x = 2; }; g(); } } \
                 return x; } f(1)"
            )
            .expect("closure assign"),
            "2"
        );
        assert_eq!(
            eval_fresh(
                "function f(x){ with({}){ return (function(){ return typeof x; })(); } } f(1)"
            )
            .expect("closure typeof"),
            "number"
        );
        assert_eq!(
            eval_fresh(
                "function f(){ with({}){ let y = 4; return (function(){ return y; })(); } } f()"
            )
            .expect("closure inner local"),
            "4"
        );
        assert_eq!(
            eval_fresh(
                "function f(){ with({}){ let y = 4; with({}){ \
                 return (function(){ return y; })(); } } } f()"
            )
            .expect("closure nested local"),
            "4"
        );
        assert_eq!(
            eval_fresh(
                "function f(x){ var o = { x: 10 }; with (o) { \
                 var g = function() { x = 3; }; g(); } return [x, o.x].join(); } f(1)"
            )
            .expect("closure with assign"),
            "1,3"
        );
    }

    #[test]
    fn eval_variable_object_tracks_later_declarations_deletes_and_with() {
        let source = "var x = 'outer', y = 'outerY', seen = [];
            function f() {
              var read;
              eval(\"read = () => [x, y].join(',')\");
              seen.push(read());
              eval(\"var x = 'evalX'; var y = 'evalY';\");
              seen.push(read());
              eval('delete x');
              seen.push(read());
              eval('delete y');
              seen.push(read());
              eval('function declared() { return this; }');
              seen.push(eval('declared()') === globalThis);
              return seen.join('|');
            }
            f()";
        assert_eq!(
            eval_fresh(source).expect("eval variable object"),
            "outer,outerY|evalX,evalY|outer,evalY|outer,outerY|true"
        );
        let with_source = "var z = 'g', out = [];
            function h() {
              eval('');
              with ({ z: 'w' }) { out.push(z); }
              var hidden = { z: 'hidden' };
              hidden[Symbol.unscopables] = { z: true };
              with (hidden) { out.push(z); }
              var hits = 0;
              var p = new Proxy({ z: 'proxy' }, {
                has(t, k) { if (k === 'z') hits++; return Reflect.has(t, k); }
              });
              with (p) { out.push(z); }
              out.push(hits > 0);
              var ta = new Uint8Array(new ArrayBuffer(4, { maxByteLength: 8 }));
              ta.z = 'ta';
              with (ta) { out.push(z, byteLength); }
              with ({ z: 'nested' }) {
                var readNested;
                eval('readNested = () => z');
                out.push(readNested());
              }
              return out.join('|');
            }
            h()";
        assert_eq!(
            eval_fresh(with_source).expect("eval with variable object"),
            "w|g|proxy|true|ta|4|nested"
        );
    }

    #[test]
    fn find_scope_fast_path_transitions_and_callee_this() {
        let source = r#"
            var g_val = "global";
            function sloppyThis() { return this === globalThis; }
            function strictThis() { "use strict"; return this === undefined; }
            function makeEmptyOther() {
                var r;
                eval("r = () => g_val;");
                return r;
            }
            var b = makeEmptyOther();
            function runTest() {
                var r, c1, c2, t1, t2;
                eval("r = () => g_val; c1 = () => sloppyThis(); c2 = () => strictThis(); \
                    t1 = () => typeof g_val; t2 = () => typeof never_declared_xyz;");
                var out1 = [r(), c1(), c2(), t1(), t2(), b()].join(",");
                eval('var g_val = "shadowed";');
                var out2 = [r(), b()].join(",");
                var w_res;
                var w_obj = { x: "with_x", fn() { return this.x; } };
                with (w_obj) { w_res = [x, fn(), sloppyThis(), strictThis()].join(","); }
                return [out1, out2, w_res].join("|");
            }
            runTest()
        "#;
        assert_eq!(
            eval_fresh(source).expect("find_scope fast path"),
            "global,true,true,string,undefined,global|shadowed,global|with_x,with_x,true,true"
        );
    }
}
