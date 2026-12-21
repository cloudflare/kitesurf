// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dynamic object environment records for `with` statements and their closures.

use crate::atom::Atom;
use crate::compiler::bytecode::{WITH_DELETE, WITH_DELETE_LOCAL, WITH_SRC_CLOSURE};
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::Value;

use super::super::frame::FRAME_IS_STRICT;
use super::{
    ExtArgs, ExtOutcome, Vm, chunk_atom, error_outcome, iter, ops, property, property_cold,
    read_reg, set_dest, top_chunk, write_reg,
};

pub(super) const WITH_PUSH: u8 = 0xA0;
const WITH_GET: u8 = 0xA1;
const WITH_SET: u8 = 0xA2;
const WITH_TYPEOF: u8 = 0xA3;
const WITH_THIS: u8 = 0xA5;
const WITH_GET_REF: u8 = 0xA6;
const WITH_SET_REF: u8 = 0xA7;
const WITH_CAPTURE: u8 = 0xA8;
const CLOSURE_ENV_MAGIC: u8 = 0x5A;

pub(super) fn is_with_op(payload: u32) -> bool {
    (payload >> 24) as u8 >= WITH_PUSH
}

fn frame_strict(vm: &Vm) -> bool {
    vm.frames
        .last()
        .is_some_and(|frame| frame.has_flag(FRAME_IS_STRICT))
}

fn source_node(vm: &Vm, base: usize, source: u8) -> Option<Value> {
    if source == WITH_SRC_CLOSURE {
        let frame = vm.frames.last().copied()?;
        let header = vm.heap.header(frame.closure);
        let closure = vm.heap.closures.get_raw(header.payload as u32)?;
        return closure.env.map(Value::from_object);
    }
    let value = read_reg(vm, base, source);
    (!value.is_undefined()).then_some(value)
}

fn aux_regs(vm: &Vm, source: u8) -> (u8, u8, u8) {
    if source == WITH_SRC_CLOSURE {
        let frame = vm.frames.last();
        let max = frame
            .and_then(|frame| vm.chunks.get(frame.chunk))
            .and_then(|chunk| chunk.as_resident())
            .map_or(3, |body| body.max_regs);
        let base = max.saturating_sub(3) as u8;
        return (base, base.saturating_add(1), base.saturating_add(2));
    }
    (
        source.saturating_add(1),
        source.saturating_add(2),
        source.saturating_add(3),
    )
}

pub(super) fn to_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> Result<Value, JsError> {
    if value.is_nullish() {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Cannot convert undefined or null to object",
        ));
    }
    if value.is_object() {
        return Ok(value);
    }
    let boxed = crate::builtins::number::box_primitive(vm, host, value)?;
    if boxed.is_undefined() {
        return Err(JsError::new(
            ErrorKind::TypeError,
            "Cannot convert value to object",
        ));
    }
    Ok(boxed)
}

pub(super) fn capture_closure_env(
    vm: &mut Vm,
    base: usize,
    payload: u32,
    object: crate::value::ObjectId,
) {
    if (payload >> 24) as u8 != CLOSURE_ENV_MAGIC {
        return;
    }
    let source = ((payload >> 16) & 0xFF) as u8;
    let Some(node) = source_node(vm, base, source) else {
        return;
    };
    let Some(env) = node.as_object() else {
        return;
    };
    let header = vm.heap.header(object);
    if let Some(data) = vm.heap.closures.get_raw_mut(header.payload as u32) {
        data.env = Some(env);
    }
}

fn global_delete(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, atom: Atom) -> Result<bool, JsError> {
    if super::direct_eval::is_lexical_global(vm, atom) || vm.live_globals.contains_key(&atom) {
        return Ok(false);
    }
    let Some(global) = vm.global_object else {
        return Ok(vm.global_binding(atom).is_none());
    };
    let deleted = property_cold::delete_property(vm, host, Value::from_object(global), atom)?;
    if deleted {
        super::clear_global_identifier(vm, atom);
    }
    Ok(deleted)
}

fn global_get(vm: &Vm, atom: Atom) -> Result<Value, JsError> {
    match vm.global_binding(atom) {
        Some(binding) if binding.defined => Ok(binding.value),
        Some(_) => {
            let name = vm.atoms.resolve(atom).unwrap_or("<global>");
            Err(JsError::new(
                ErrorKind::ReferenceError,
                format!("Cannot access '{name}' before initialization"),
            ))
        }
        None => {
            let name = vm.atoms.resolve(atom).unwrap_or("<global>");
            Err(JsError::new(
                ErrorKind::ReferenceError,
                format!("{name} is not defined"),
            ))
        }
    }
}

fn global_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<(), JsError> {
    if strict && vm.global_binding(atom).is_none() {
        let name = vm.atoms.resolve(atom).unwrap_or("<global>");
        return Err(JsError::new(
            ErrorKind::ReferenceError,
            format!("{name} is not defined"),
        ));
    }
    vm.declare_global(atom, value, true);
    if super::direct_eval::is_direct_eval_chunk(vm) {
        let _ = super::direct_eval::write_global_object(vm, host, atom, value);
    }
    Ok(())
}

fn find_binding(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    source: u8,
    atom: Atom,
) -> Result<Option<Value>, JsError> {
    let unscopables = Atom::from_symbol(crate::builtins::symbol::SYMBOL_UNSCOPABLES);
    let mut node = source_node(vm, base, source);
    while let Some(value) = node {
        vm.root_temp(value);
        let obj = property::get_element(vm, host, value, Value::from_i32(0))?;
        let parent = property::get_element(vm, host, value, Value::from_i32(1))?;
        vm.root_temp(obj);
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

fn get_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    atom: Atom,
    strict: bool,
) -> Result<Value, JsError> {
    if !property_cold::has_property_full(vm, host, obj, atom)? {
        if strict {
            let name = vm.atoms.resolve(atom).unwrap_or("<with>");
            return Err(JsError::new(
                ErrorKind::ReferenceError,
                format!("{name} is not defined"),
            ));
        }
        return Ok(Value::UNDEFINED);
    }
    property::get_property(vm, host, obj, atom)
}

fn set_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<(), JsError> {
    let exists = property_cold::has_property_full(vm, host, obj, atom)?;
    if !exists && strict {
        let name = vm.atoms.resolve(atom).unwrap_or("<with>");
        return Err(JsError::new(
            ErrorKind::ReferenceError,
            format!("{name} is not defined"),
        ));
    }
    let _ = property::set_property(vm, host, obj, atom, value, strict)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn set_ref(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    source: u8,
    atom: Atom,
    reg: u8,
    skip: u8,
    strict: bool,
    instr_pc: u32,
    pc: &mut u32,
) -> Result<Option<()>, JsError> {
    let (_, ref_obj_reg, ref_atom_reg) = aux_regs(vm, source);
    let token = read_reg(vm, base, ref_atom_reg);
    if token.as_i32() != Some(atom.0 as i32) {
        return Ok(None);
    }
    write_reg(vm, base, ref_atom_reg, Value::UNDEFINED);
    let value = read_reg(vm, base, reg);
    let ref_obj = read_reg(vm, base, ref_obj_reg);
    if ref_obj.is_object() {
        set_value(vm, host, ref_obj, atom, value, strict)?;
        if skip > 0 {
            *pc = instr_pc + 2 + u32::from(skip);
        }
        return Ok(Some(()));
    }
    if skip == 0 {
        global_set(vm, host, atom, value, strict)?;
    }
    Ok(Some(()))
}

pub(super) fn with_op(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    payload: u32,
    instr_pc: u32,
    pc: &mut u32,
) -> ExtOutcome {
    let sub = (payload >> 24) as u8;
    let source = args.arg0 as u8;
    let skip = (args.arg0 >> 8) as u8;
    let reg = args.b2();
    let atom = if sub == WITH_PUSH {
        Atom::INVALID
    } else {
        let Some(chunk) = top_chunk(vm) else {
            return ExtOutcome::Unhandled;
        };
        match chunk_atom(vm, chunk, args.atom16()) {
            Ok(atom) => atom,
            Err(error) => return error_outcome(vm, instr_pc, error),
        }
    };
    let result = (|| -> Result<Option<()>, JsError> {
        match sub {
            WITH_PUSH => {
                let obj_reg = args.arg0 as u8;
                let parent_src = (args.arg0 >> 8) as u8;
                let raw = read_reg(vm, base, obj_reg);
                let obj = to_object(vm, host, raw)?;
                let parent = source_node(vm, base, parent_src).unwrap_or(Value::UNDEFINED);
                vm.root_temp(obj);
                vm.root_temp(parent);
                let node = iter::array_from_values(vm, &[obj, parent]);
                write_reg(vm, base, reg, node);
                return Ok(Some(()));
            }
            WITH_THIS => {
                let value = read_reg(vm, base, aux_regs(vm, source).0);
                set_dest(vm, base + usize::from(reg), value);
                return Ok(Some(()));
            }
            _ => {}
        }
        let strict = frame_strict(vm);
        if sub == WITH_SET_REF
            && set_ref(
                vm, host, base, source, atom, reg, skip, strict, instr_pc, pc,
            )?
            .is_some()
        {
            return Ok(Some(()));
        }
        let found = find_binding(vm, host, base, source, atom)?;
        match sub {
            WITH_GET | WITH_GET_REF => {
                let (this_reg, ref_obj_reg, ref_atom_reg) = aux_regs(vm, source);
                if let Some(obj) = found {
                    write_reg(vm, base, this_reg, obj);
                    if sub == WITH_GET_REF {
                        write_reg(vm, base, ref_obj_reg, obj);
                        write_reg(vm, base, ref_atom_reg, Value::from_i32(atom.0 as i32));
                    }
                    let value = get_value(vm, host, obj, atom, strict)?;
                    set_dest(vm, base + usize::from(reg), value);
                    if skip > 0 {
                        *pc = instr_pc + 2 + u32::from(skip);
                    }
                    return Ok(Some(()));
                }
                write_reg(vm, base, this_reg, Value::UNDEFINED);
                if sub == WITH_GET_REF {
                    write_reg(vm, base, ref_obj_reg, Value::UNDEFINED);
                    write_reg(vm, base, ref_atom_reg, Value::from_i32(atom.0 as i32));
                }
                if skip > 0 {
                    return Ok(Some(()));
                }
                let value = global_get(vm, atom)?;
                set_dest(vm, base + usize::from(reg), value);
            }
            WITH_SET | WITH_SET_REF => {
                let value = read_reg(vm, base, reg);
                if let Some(obj) = found {
                    set_value(vm, host, obj, atom, value, strict)?;
                    if skip > 0 {
                        *pc = instr_pc + 2 + u32::from(skip);
                    }
                    return Ok(Some(()));
                }
                if skip == 0 {
                    global_set(vm, host, atom, value, strict)?;
                }
            }
            WITH_CAPTURE => {
                let (_, ref_obj_reg, ref_atom_reg) = aux_regs(vm, source);
                write_reg(vm, base, ref_obj_reg, found.unwrap_or(Value::UNDEFINED));
                write_reg(vm, base, ref_atom_reg, Value::from_i32(atom.0 as i32));
            }
            WITH_TYPEOF => {
                if let Some(obj) = found {
                    let value = get_value(vm, host, obj, atom, strict)?;
                    let text = ops::typeof_value(vm, value);
                    set_dest(vm, base + usize::from(reg), text);
                    if skip > 0 {
                        *pc = instr_pc + 2 + u32::from(skip);
                    }
                    return Ok(Some(()));
                }
                if skip > 0 {
                    return Ok(Some(()));
                }
                let text = match vm.global_binding(atom) {
                    Some(binding) if binding.defined => ops::typeof_value(vm, binding.value),
                    Some(_) => {
                        let name = vm.atoms.resolve(atom).unwrap_or("<global>");
                        return Err(JsError::new(
                            ErrorKind::ReferenceError,
                            format!("Cannot access '{name}' before initialization"),
                        ));
                    }
                    None => ops::typeof_value(vm, Value::UNDEFINED),
                };
                set_dest(vm, base + usize::from(reg), text);
            }
            WITH_DELETE | WITH_DELETE_LOCAL => {
                let deleted = if let Some(obj) = found {
                    property_cold::delete_property(vm, host, obj, atom)?
                } else if sub == WITH_DELETE_LOCAL {
                    false
                } else {
                    global_delete(vm, host, atom)?
                };
                set_dest(vm, base + usize::from(reg), super::bool_value(deleted));
            }
            _ => return Ok(None),
        }
        Ok(Some(()))
    })();
    match result {
        Ok(Some(())) => ExtOutcome::Continue,
        Ok(None) => ExtOutcome::Unhandled,
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

#[cfg(test)]
mod tests {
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
}
