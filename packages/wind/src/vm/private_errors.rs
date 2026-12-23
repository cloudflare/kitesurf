// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What can be wrong with the use of a private member, and the words of V8 for it.

use super::Vm;
use super::call_text::with_site;
use super::property::type_error;
use crate::atom::{Atom, AtomTable};
use crate::builtins::describe::value_text;
use crate::error::JsError;
use crate::parser::ast::{BinaryOp, ExprKind, MemberProp};
use crate::value::Value;

pub(super) enum PrivateFault {
    NoBrand,
    NoGetter,
    NoSetter,
    NotWritable,
}

pub(super) enum PrivateFailure {
    MissingSuper,
    Fault(PrivateFault),
    Thrown(JsError),
}

impl From<JsError> for PrivateFailure {
    fn from(error: JsError) -> Self {
        Self::Thrown(error)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Verb {
    Read,
    Write,
    Has,
}

pub(super) fn present_failure(failure: PrivateFailure, verb: Verb) -> JsError {
    match failure {
        PrivateFailure::MissingSuper => super::known_error::missing_super(),
        PrivateFailure::Thrown(error) => error,
        PrivateFailure::Fault(fault) => type_error(present_fault_text(fault, verb)),
    }
}

fn present_fault_text(fault: PrivateFault, verb: Verb) -> &'static str {
    match (verb, fault) {
        (Verb::Read, PrivateFault::NoGetter) => "Cannot read private member which has no getter",
        (Verb::Read, _) => {
            "Cannot read private member from an object whose class did not declare it"
        }
        (Verb::Write, PrivateFault::NoSetter) => "Cannot write private member which has no setter",
        (Verb::Write, PrivateFault::NotWritable) => "Cannot write to readonly private member",
        (Verb::Write, _) => {
            "Cannot write private member to an object whose class did not declare it"
        }
        (Verb::Has, _) => "private in",
    }
}

/// The error with the name of the member, which V8 mentions and only the source text still has.
pub(super) fn named(
    vm: &mut Vm,
    instr_pc: u32,
    failure: PrivateFailure,
    verb: Verb,
    target: Value,
) -> JsError {
    let fault = match failure {
        PrivateFailure::MissingSuper => return super::known_error::missing_super(),
        PrivateFailure::Thrown(error) => return error,
        PrivateFailure::Fault(fault) => fault,
    };
    if target.is_empty() {
        return super::known_error::missing_super();
    }
    type_error(&fault_message(vm, instr_pc, fault, verb, target))
}

fn fault_message(
    vm: &mut Vm,
    instr_pc: u32,
    fault: PrivateFault,
    verb: Verb,
    target: Value,
) -> String {
    let name = member_name(vm, instr_pc);
    match (verb, fault, name) {
        (Verb::Read, PrivateFault::NoBrand, Some(name)) => format!(
            "Cannot read private member {name} from an object whose class did not declare it"
        ),
        (Verb::Write, PrivateFault::NoBrand, Some(name)) => format!(
            "Cannot write private member {name} to an object whose class did not declare it"
        ),
        (Verb::Read, PrivateFault::NoGetter, Some(name)) => {
            format!("'{name}' was defined without a getter")
        }
        (Verb::Write, PrivateFault::NoSetter, Some(name)) => {
            format!("'{name}' was defined without a setter")
        }
        (Verb::Write, PrivateFault::NotWritable, Some(name)) => {
            format!("Private method '{name}' is not writable")
        }
        (Verb::Has, PrivateFault::NoBrand, Some(name)) => format!(
            "Cannot use 'in' operator to search for '{name}' in {}",
            value_text(vm, target)
        ),
        (Verb::Has, PrivateFault::NoBrand, None) => format!(
            "Cannot use 'in' operator to search for a private name in {}",
            value_text(vm, target)
        ),
        (verb, fault, _) => present_fault_text(fault, verb).to_owned(),
    }
}

fn member_name(vm: &mut Vm, instr_pc: u32) -> Option<String> {
    with_site(vm, instr_pc, |site| {
        let mut expr = site.expr;
        loop {
            expr = match site.arena.expr(expr).kind {
                ExprKind::Paren { inner } => inner,
                ExprKind::Call { callee, .. } => callee,
                ExprKind::Assign { target, .. } => target,
                ExprKind::Update { arg, .. } => arg,
                ExprKind::Binary {
                    op: BinaryOp::In,
                    left,
                    ..
                } => left,
                ExprKind::Member {
                    property: MemberProp::Private(atom),
                    ..
                }
                | ExprKind::PrivateName(atom) => {
                    return Some(private_name_text(site.atoms, atom));
                }
                _ => return None,
            };
        }
    })?
}

fn private_name_text(atoms: &AtomTable, atom: Atom) -> String {
    let raw = atoms.resolve(atom).unwrap_or("");
    format!("#{}", raw.trim_start_matches('#'))
}

#[cfg(test)]
#[path = "private_ops_tests.rs"]
mod tests;
