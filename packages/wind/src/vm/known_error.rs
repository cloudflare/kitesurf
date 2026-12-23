// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Messages for the errors that compiled code throws itself, in the words that V8 uses.

use crate::builtins::describe::{call_site_text, value_text};
use crate::compiler::bytecode::{CHECK_ASYNC_ITERATOR, CHECK_ITERATOR, KnownError};
use crate::error::{ErrorKind, JsError};
use crate::parser::ast::ExprKind;
use crate::value::Value;

use super::Vm;
use super::call_text::{site_has_text, site_text, with_site};
use super::property::type_error;

const MISSING_SUPER: &str = "Must call super constructor in derived class before accessing \
                             'this' or returning from derived constructor";

/// The error of kind `known` about `value`, thrown at `instr_pc`.
pub(super) fn known_error(
    vm: &mut Vm,
    instr_pc: u32,
    known: KnownError,
    value: Value,
    payload: u32,
) -> JsError {
    match known {
        KnownError::ConstAssign => type_error("Assignment to constant variable."),
        KnownError::InvalidAssignTarget => crate::error::error(
            ErrorKind::ReferenceError,
            "Invalid left-hand side in assignment",
        ),
        KnownError::MissingSuper => missing_super(),
        KnownError::Uninitialized => uninitialized(vm, instr_pc),
        KnownError::NotIterable => not_iterable(vm, instr_pc, value),
        KnownError::NotAsyncIterable => {
            let text = site_text(vm, instr_pc, |_| false);
            let text = text.unwrap_or_else(|| call_site_text(vm, value));
            type_error(&format!("{text} is not async iterable"))
        }
        KnownError::NullPattern => null_pattern(vm, instr_pc, value, payload >> 16),
        KnownError::NotDisposable => type_error("An object is expected with `using` declarations"),
        KnownError::NoDisposeMethod => type_error("Symbol(Symbol.dispose) is not a function"),
    }
}

pub(super) fn missing_super() -> JsError {
    crate::error::error(ErrorKind::ReferenceError, MISSING_SUPER)
}

/// The error for reading a binding before its declaration, or `this` before `super()`.
pub(super) fn uninitialized(vm: &mut Vm, instr_pc: u32) -> JsError {
    let name = with_site(vm, instr_pc, |site| {
        let mut expr = site.expr;
        loop {
            expr = match site.arena.expr(expr).kind {
                ExprKind::Identifier(name) => {
                    return Some(site.atoms.resolve(name).unwrap_or("").to_owned());
                }
                ExprKind::Paren { inner } => inner,
                ExprKind::Assign { target, .. } => target,
                ExprKind::Update { arg, .. } => arg,
                _ => return None,
            };
        }
    });
    match name {
        Some(Some(name)) => JsError::new(
            ErrorKind::ReferenceError,
            format!("Cannot access '{name}' before initialization"),
        ),
        Some(None) => missing_super(),
        None => crate::error::error(
            ErrorKind::ReferenceError,
            "Cannot access a variable before initialization",
        ),
    }
}

/// The error for iterating `value`, whose text is at the instruction unless it has no source.
pub(super) fn not_iterable(vm: &mut Vm, instr_pc: u32, value: Value) -> JsError {
    let is_pattern = |kind: &ExprKind| matches!(kind, ExprKind::Array { .. });
    match site_text(vm, instr_pc, is_pattern) {
        Some(text) => type_error(&format!("{text} is not iterable")),
        None => value_not_iterable(vm, value),
    }
}

/// The error for a `value` that native code cannot iterate.
pub(crate) fn value_not_iterable(vm: &Vm, value: Value) -> JsError {
    let text = call_site_text(vm, value);
    type_error(&format!(
        "{text} is not iterable (cannot read property Symbol(Symbol.iterator))"
    ))
}

pub(super) fn not_an_object(vm: &Vm, value: Value, what: u32) -> JsError {
    match what {
        CHECK_ITERATOR => type_error("Result of the Symbol.iterator method is not an object"),
        CHECK_ASYNC_ITERATOR => {
            type_error("Result of the Symbol.asyncIterator method is not an object")
        }
        _ => type_error(&format!(
            "Iterator result {} is not an object",
            value_text(vm, value)
        )),
    }
}

/// A nested pattern has no text at the instruction. V8 reports it as a failed read.
fn null_pattern(vm: &mut Vm, instr_pc: u32, value: Value, key: u32) -> JsError {
    let what = value_text(vm, value);
    let key = first_key(vm, key);
    if let Some(key) = &key
        && !site_has_text(vm, instr_pc)
    {
        return type_error(&format!(
            "Cannot read properties of {what} (reading '{key}')"
        ));
    }
    let is_pattern =
        |kind: &ExprKind| matches!(kind, ExprKind::Array { .. } | ExprKind::Object { .. });
    let source = site_text(vm, instr_pc, is_pattern);
    let source = source.unwrap_or_else(|| call_site_text(vm, value));
    match key {
        Some(key) => type_error(&format!(
            "Cannot destructure property '{key}' of '{source}' as it is {what}."
        )),
        None => type_error(&format!("Cannot destructure '{source}' as it is {what}.")),
    }
}

fn first_key(vm: &Vm, key: u32) -> Option<String> {
    let index = key.checked_sub(1)?;
    let chunk = vm.chunks.get(vm.frames.last()?.chunk)?;
    let atom = *chunk.as_resident()?.atoms.get(index as usize)?;
    vm.atoms.resolve(atom).map(str::to_owned)
}
