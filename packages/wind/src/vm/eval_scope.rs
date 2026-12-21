// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reads the caller bindings that the compiler records for direct eval.

use super::Vm;
use crate::atom::Atom;
use crate::value::ChunkId;

const EVAL_SCOPE_MARKER: &str = "\u{1}ks-eval-scope|";

pub(super) fn eval_scope_bindings(
    vm: &mut Vm,
    chunk: ChunkId,
) -> (bool, bool, u32, Vec<(Atom, u16, u8)>) {
    let Some(body) = vm.chunks.get(chunk).and_then(|entry| entry.as_resident()) else {
        return (false, false, 0, Vec::new());
    };
    let text = body.consts.iter().find_map(|value| {
        let id = value.as_string()?;
        let text = vm.heap.strings.to_rust_string_lossy(id);
        text.starts_with(EVAL_SCOPE_MARKER).then_some(text)
    });
    let Some(text) = text else {
        return (false, false, 0, Vec::new());
    };
    let mut parts = text[EVAL_SCOPE_MARKER.len()..].split('|');
    let kind = parts.next().unwrap_or("");
    let arrow = kind == "arrow";
    let script = kind == "script";
    let param_end = parts.next().and_then(|text| text.parse().ok()).unwrap_or(0);
    let mut bindings = Vec::new();
    let (regs, upvalues) = (usize::from(body.max_regs), body.upvalues.len());
    for entry in parts
        .next()
        .unwrap_or("")
        .split(';')
        .filter(|entry| !entry.is_empty())
    {
        let mut fields = entry.split('=');
        let (Some(name), Some(slot), Some(tag)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Ok(slot) = slot.parse::<u16>() else {
            continue;
        };
        let limit = if tag == "u" { upvalues } else { regs };
        if usize::from(slot) >= limit {
            continue;
        }
        let kind = match tag {
            "v" => 0,
            "f" => 2,
            "p" => 3,
            "a" => 4,
            "c" => 5,
            "u" => 6,
            _ => 1,
        };
        bindings.push((vm.atoms.intern(name), slot, kind));
    }
    (arrow, script, param_end, bindings)
}
