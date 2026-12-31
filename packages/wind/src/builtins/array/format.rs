// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Array.prototype.toString` and `toLocaleString` formatting helpers.

use alloc::format;

use super::join::COMMA;
use super::ops;
use crate::builtins::sval;
use crate::string::TextBuilder;
use crate::value::StringId;
use smallvec::SmallVec;
use super::*;

pub(super) fn array_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let join_atom = vm.atoms.intern("join");
    let join_method = get_property(vm, host, this, join_atom)?;
    if is_callable(vm, join_method) {
        return vm.call_value(join_method, this, &[], host);
    }
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = get_property(vm, host, this, tag_atom)?;
    if let Some(id) = tag.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Ok(sval(vm, &format!("[object {text}]")));
    }
    let builtin = crate::builtins::object::builtin_tag(vm, host, this)?;
    Ok(sval(vm, &format!("[object {builtin}]")))
}

#[inline(never)]
pub(super) fn enter_active_join(vm: &mut Vm, id: ObjectId) -> bool {
    if vm.active_joins.contains(&id) {
        return false;
    }
    vm.active_joins.push(id);
    true
}

#[inline(never)]
pub(super) fn leave_active_join(vm: &mut Vm) {
    vm.active_joins.pop();
    if vm.active_joins.is_empty() && vm.active_joins.spilled() {
        vm.active_joins = SmallVec::new();
    }
}

pub(super) fn array_to_locale_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this = to_object(vm, host, this)?;
    let locales = arg(args, 0);
    let options = arg(args, 1);
    let base = vm.enter_roots();
    vm.root_temp(this);
    vm.root_temp(locales);
    vm.root_temp(options);
    let mut entered = false;
    let outcome = (|| -> R<Value> {
        let len = length_of(vm, host, this)?;
        if len == 0 {
            return Ok(Value::from_string(StringId::EMPTY));
        }
        if let Some(id) = this.as_object() {
            if !enter_active_join(vm, id) {
                return Ok(Value::from_string(StringId::EMPTY));
            }
            entered = true;
        }
        let locale_atom = vm.atoms.intern("toLocaleString");
        let mut out = TextBuilder::from_pooled(vm.scratch.take_bytes());
        for index in 0..len {
            let iter_roots = vm.heap.roots.len();
            if index > 0 {
                out.push_text(COMMA);
            }
            let value = get_at(vm, host, this, index)?;
            vm.root_temp(value);
            if value.is_nullish() {
                vm.heap.roots.truncate(iter_roots);
                continue;
            }
            let method = get_property(vm, host, value, locale_atom)?;
            if !is_callable(vm, method) {
                return Err(err(
                    ErrorKind::TypeError,
                    "toLocaleString is not a function",
                ));
            }
            let result = vm.call_value(method, value, &[locales, options], host)?;
            vm.root_temp(result);
            let text = ops::to_string_id_value(vm, host, result)?;
            out.push_string(&vm.heap.strings, text);
            vm.heap.roots.truncate(iter_roots);
        }
        let (id, buf) = out.try_finish_pooled(&mut vm.heap.strings)?;
        vm.scratch.put_bytes(buf);
        Ok(Value::from_string(id))
    })();
    if entered {
        leave_active_join(vm);
    }
    vm.exit_roots(base);
    outcome
}
