// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cached-trap fast paths for proxy `[[Get]]`, `[[Set]]`, `[[HasProperty]]`, and `[[Delete]]`.

use crate::atom::Atom;
use crate::builtins::proxy::checks;
use crate::error::JsError;
use crate::heap::{ObjectKind, ProxyData};
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{MAX_CALL_DEPTH, Vm, atom_key_value, find_plain, invoke_plain, is_private_atom};
use crate::vm::plain_object;

/// Whether the own properties of `target` are in the heap. The embedder has those of its objects
/// and of some typed arrays, and another proxy has traps of its own.
#[inline(always)]
fn answers_itself(vm: &Vm, target: Value) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let Some(&[g0, g1]) = vm
        .heap
        .cells
        .get(id.raw() as usize..)
        .and_then(|s| s.first_chunk::<2>())
    else {
        return false;
    };
    let kind = ((g1[1] >> 16) & 0xFF) as u8;
    g0[0] as u32 != ShapeId::PROXY.0
        && kind != ObjectKind::Host as u8
        && kind != ObjectKind::Proxy as u8
        && kind != ObjectKind::TypedArray as u8
}

fn fast_single_proxy(vm: &Vm, id: ObjectId, atom: Atom) -> Option<(u32, ProxyData)> {
    if is_private_atom(atom) || vm.frames.len() >= MAX_CALL_DEPTH {
        return None;
    }
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Proxy {
        return None;
    }
    let data = *vm.heap.proxies.get_raw(payload)?;
    if data.revoked || !answers_itself(vm, data.target) {
        return None;
    }
    Some((payload, data))
}

#[inline(never)]
pub(super) fn fast_proxy_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    receiver: Value,
) -> Option<Result<Value, JsError>> {
    let (payload, data) = fast_single_proxy(vm, id, atom)?;
    let trap = plain_object::read_get_trap(vm, payload, data)?;
    let Some(trap_val) = trap else {
        let val = plain_object::read_cached(vm, data.target.as_object()?, atom)?;
        if let Err(error) = vm.charge_work(1) {
            return Some(Err(error));
        }
        return Some(Ok(val));
    };
    let target = find_plain(vm, trap_val.as_object()?)?;
    if let Err(error) = vm.charge_work(1) {
        return Some(Err(error));
    }
    let key = atom_key_value(vm, atom);
    let roots = vm.heap.roots.len();
    vm.root_temp(data.target);
    if atom.is_symbol() {
        vm.root_atom(atom);
    }
    let outcome = invoke_plain(
        vm,
        host,
        &target,
        data.handler,
        &[data.target, key, receiver],
        2,
    );
    let result = match outcome {
        Ok(result) => result,
        Err(error) => {
            vm.heap.roots.truncate(roots);
            return Some(Err(error));
        }
    };
    if !plain_object::target_allows_any_get_set(vm, data.target) {
        let check = checks::get(vm, host, data.target, atom, result);
        vm.heap.roots.truncate(roots);
        if let Err(error) = check {
            return Some(Err(error));
        }
        return Some(Ok(result));
    }
    vm.heap.roots.truncate(roots);
    Some(Ok(result))
}

#[inline(never)]
pub(super) fn fast_proxy_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    value: Value,
    receiver: Value,
) -> Option<Result<bool, JsError>> {
    let (payload, data) = fast_single_proxy(vm, id, atom)?;
    let trap = plain_object::read_set_trap(vm, payload, data)?;
    let trap_val = trap?;
    let target = find_plain(vm, trap_val.as_object()?)?;
    if let Err(error) = vm.charge_work(1) {
        return Some(Err(error));
    }
    let key = atom_key_value(vm, atom);
    let roots = vm.heap.roots.len();
    vm.root_temp(data.target);
    vm.root_temp(value);
    if atom.is_symbol() {
        vm.root_atom(atom);
    }
    let outcome = invoke_plain(
        vm,
        host,
        &target,
        data.handler,
        &[data.target, key, value, receiver],
        2,
    );
    let result = match outcome {
        Ok(result) => result,
        Err(error) => {
            vm.heap.roots.truncate(roots);
            return Some(Err(error));
        }
    };
    let ok = super::super::to_bool(vm, result);
    if ok && !plain_object::target_allows_any_get_set(vm, data.target) {
        let check = checks::set(vm, host, data.target, atom, value);
        vm.heap.roots.truncate(roots);
        if let Err(error) = check {
            return Some(Err(error));
        }
        return Some(Ok(true));
    }
    vm.heap.roots.truncate(roots);
    Some(Ok(ok))
}

#[inline(never)]
pub(super) fn fast_proxy_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> Option<Result<bool, JsError>> {
    let (payload, data) = fast_single_proxy(vm, id, atom)?;
    let trap = plain_object::read_has_trap(vm, payload, data)?;
    let Some(trap_val) = trap else {
        let found = plain_object::has_cached(vm, data.target.as_object()?, atom)?;
        if let Err(error) = vm.charge_work(1) {
            return Some(Err(error));
        }
        return Some(Ok(found));
    };
    let target = find_plain(vm, trap_val.as_object()?)?;
    if let Err(error) = vm.charge_work(1) {
        return Some(Err(error));
    }
    let key = atom_key_value(vm, atom);
    let roots = vm.heap.roots.len();
    vm.root_temp(data.target);
    if atom.is_symbol() {
        vm.root_atom(atom);
    }
    let outcome = invoke_plain(vm, host, &target, data.handler, &[data.target, key], 2);
    let result = match outcome {
        Ok(result) => result,
        Err(error) => {
            vm.heap.roots.truncate(roots);
            return Some(Err(error));
        }
    };
    let present = super::super::to_bool(vm, result);
    if !present && !plain_object::target_allows_any_has_delete(vm, data.target, atom) {
        let check = checks::has(vm, host, data.target, atom, false);
        vm.heap.roots.truncate(roots);
        if let Err(error) = check {
            return Some(Err(error));
        }
        return Some(Ok(false));
    }
    vm.heap.roots.truncate(roots);
    Some(Ok(present))
}

#[inline(never)]
pub(super) fn fast_proxy_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> Option<Result<bool, JsError>> {
    let (payload, data) = fast_single_proxy(vm, id, atom)?;
    let trap = plain_object::read_delete_trap(vm, payload, data)?;
    let trap_val = trap?;
    let target = find_plain(vm, trap_val.as_object()?)?;
    if let Err(error) = vm.charge_work(1) {
        return Some(Err(error));
    }
    let key = atom_key_value(vm, atom);
    let roots = vm.heap.roots.len();
    vm.root_temp(data.target);
    if atom.is_symbol() {
        vm.root_atom(atom);
    }
    let outcome = invoke_plain(vm, host, &target, data.handler, &[data.target, key], 2);
    let result = match outcome {
        Ok(result) => result,
        Err(error) => {
            vm.heap.roots.truncate(roots);
            return Some(Err(error));
        }
    };
    let deleted = super::super::to_bool(vm, result);
    if deleted && !plain_object::target_allows_any_has_delete(vm, data.target, atom) {
        let check = checks::delete(vm, host, data.target, atom);
        vm.heap.roots.truncate(roots);
        if let Err(error) = check {
            return Some(Err(error));
        }
        return Some(Ok(true));
    }
    vm.heap.roots.truncate(roots);
    Some(Ok(deleted))
}
