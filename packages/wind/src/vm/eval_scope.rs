// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reads the caller bindings that the compiler records for direct eval.

use super::Vm;
use crate::atom::Atom;
use crate::value::ChunkId;

pub(crate) const EVAL_SCOPE_PREFIX: &str = "\u{1}ks-eval-scope|";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum EvalKind {
    Var,
    Let,
    Const,
    FunctionName,
    Class,
    Function,
    Param,
    Catch,
    Arguments,
}

impl EvalKind {
    pub(crate) fn code(self) -> u8 {
        match self {
            Self::Var => 0,
            Self::Let => 1,
            Self::Const => 2,
            Self::Class => 3,
            Self::Function => 4,
            Self::Param => 5,
            Self::Catch => 6,
            Self::Arguments => 7,
            Self::FunctionName => 8,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Var,
            1 => Self::Let,
            2 => Self::Const,
            3 => Self::Class,
            4 => Self::Function,
            5 => Self::Param,
            6 => Self::Catch,
            7 => Self::Arguments,
            8 => Self::FunctionName,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct EvalBinding {
    pub atom: Atom,
    pub slot: u16,
    pub kind: EvalKind,
    pub upvalue: bool,
    pub tdz: bool,
    pub own: bool,
    pub var_like: bool,
    /// A `catch` parameter without a variable of the same name in its function. A `var` in the
    /// eval sets the parameter, but it creates the variable too.
    pub hides_no_var: bool,
    pub depth: u8,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct EvalScope {
    pub script: bool,
    pub in_params: bool,
    /// The calling code may use `super()`.
    pub super_call: bool,
    pub total: u8,
    pub bindings: Vec<EvalBinding>,
}

pub(super) fn parse_eval_scope(vm: &mut Vm, chunk: ChunkId, const_index: u16) -> EvalScope {
    let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
        return EvalScope::default();
    };
    let Some(value) = body.consts.get(usize::from(const_index)).copied() else {
        return EvalScope::default();
    };
    let Some(id) = value.as_string() else {
        return EvalScope::default();
    };
    let text = vm.heap.strings.to_rust_string_lossy(id);
    let Some(rest) = text.strip_prefix(EVAL_SCOPE_PREFIX) else {
        return EvalScope::default();
    };
    let mut parts = rest.splitn(3, '|');
    let header = parts.next().unwrap_or("");
    let bytes = header.as_bytes();
    let script = bytes.first() == Some(&b'1');
    let in_params = bytes.get(1) == Some(&b'1');
    let total = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
    let mut bindings = Vec::new();
    for entry in parts
        .next()
        .unwrap_or("")
        .split(';')
        .filter(|entry| !entry.is_empty())
    {
        let mut fields = entry.split('=');
        let (Some(name), Some(slot), Some(flags)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (Ok(slot), Ok(flags)) = (slot.parse::<u16>(), flags.parse::<u32>()) else {
            continue;
        };
        let Some(kind) = EvalKind::from_code((flags & 0xF) as u8) else {
            continue;
        };
        bindings.push(EvalBinding {
            atom: vm.atoms.intern(name),
            slot,
            kind,
            upvalue: (flags >> 4) & 1 != 0,
            tdz: (flags >> 5) & 1 != 0,
            own: (flags >> 6) & 1 != 0,
            var_like: (flags >> 7) & 1 != 0,
            depth: (flags >> 8) as u8,
            hides_no_var: (flags >> 16) & 1 != 0,
        });
    }
    EvalScope {
        script,
        in_params,
        super_call: false,
        total,
        bindings,
    }
}
