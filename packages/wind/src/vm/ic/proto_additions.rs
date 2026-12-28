// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{ADDITION_ENTRIES, Addition, ROOT_ADDITIONS, index_of, subject, table, watch};
use crate::atom::Atom;
use crate::heap::{FLAG_IS_PROTO, ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId};
use crate::vm::Vm;
use crate::vm::prop_policy::{addition_name, computes_properties, creates_on_first_use, is_global};
use crate::vm::property::own_private;

#[inline(always)]
pub(crate) fn inherited_allows_addition(vm: &mut Vm, start: ObjectId, atom: Atom) -> bool {
    let index = index_of(start.raw(), atom) & (ADDITION_ENTRIES - 1);
    if let Some(additions) = vm.proto_cache.additions.as_deref() {
        let entry = &additions[index];
        if entry.subject == subject(start.raw(), atom)
            && entry.epoch == vm.heap.shapes.global_proto_epoch_u32()
        {
            return true;
        }
    }
    check_addition(vm, start, atom, index)
}
#[inline(never)]
fn check_root_addition(
    vm: &mut Vm,
    start: ObjectId,
    header: ObjHeader,
    atom: Atom,
    main_index: usize,
) -> bool {
    let slot = index_of(header.shape.0, atom) & (ROOT_ADDITIONS - 1);
    let subj = subject(header.shape.0, atom);
    let root_epoch = vm.proto_cache.root_addition_epoch;
    let hit = vm
        .proto_cache
        .root_additions
        .as_deref()
        .is_some_and(|entries| {
            let entry = &entries[slot];
            entry.subject == subj && entry.epoch == root_epoch
        });
    if hit {
        if header.flags & FLAG_IS_PROTO == 0 {
            watch(vm, start, None);
        }
        let epoch = vm.fresh_global_proto_epoch_u32();
        debug_assert_ne!(epoch, u32::MAX);
        let additions =
            table::<Addition, ADDITION_ENTRIES>(&mut vm.proto_cache.additions, Addition::EMPTY);
        additions[main_index] = Addition {
            subject: subject(start.raw(), atom),
            epoch,
        };
        return true;
    }
    if addition_name(vm, atom).is_none() {
        return false;
    }
    if let Some((flags, _, _)) = own_private(vm, start, atom)
        && (flags.is_accessor() || !flags.is_writable())
    {
        return false;
    }
    if header.flags & FLAG_IS_PROTO == 0 {
        watch(vm, start, None);
    }
    let epoch = vm.fresh_global_proto_epoch_u32();
    debug_assert_ne!(epoch, u32::MAX);
    let root_epoch = vm.proto_cache.root_addition_epoch;
    let root_additions =
        table::<Addition, ROOT_ADDITIONS>(&mut vm.proto_cache.root_additions, Addition::EMPTY);
    root_additions[slot] = Addition {
        subject: subj,
        epoch: root_epoch,
    };
    let additions =
        table::<Addition, ADDITION_ENTRIES>(&mut vm.proto_cache.additions, Addition::EMPTY);
    additions[main_index] = Addition {
        subject: subject(start.raw(), atom),
        epoch,
    };
    true
}

#[inline(never)]
fn check_addition(vm: &mut Vm, start: ObjectId, atom: Atom, index: usize) -> bool {
    let header = vm.heap.header(start);
    if header.proto.is_none()
        && header.kind == ObjectKind::Ordinary
        && !is_global(vm, start)
        && (header.shape == ShapeId::EMPTY || header.shape.is_dynamic())
    {
        return check_root_addition(vm, start, header, atom, index);
    }
    let Some(is_length) = addition_name(vm, atom) else {
        return false;
    };
    let mut owner = None;
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if computes_properties(header) || is_global(vm, id) {
            return false;
        }
        if creates_on_first_use(vm, header, atom) {
            return false;
        }
        if is_length && header.kind != ObjectKind::Ordinary {
            return false;
        }
        if atom == vm.atom_prototype && header.kind == ObjectKind::Closure {
            return false;
        }
        if let Some((flags, _, _)) = own_private(vm, id, atom) {
            if flags.is_accessor() || !flags.is_writable() {
                return false;
            }
            owner = Some(id);
            break;
        }
        current = header.proto;
    }
    watch(vm, start, owner);
    let epoch = vm.fresh_global_proto_epoch_u32();
    debug_assert_ne!(epoch, u32::MAX);
    let additions =
        table::<Addition, ADDITION_ENTRIES>(&mut vm.proto_cache.additions, Addition::EMPTY);
    additions[index] = Addition {
        subject: subject(start.raw(), atom),
        epoch,
    };
    true
}
