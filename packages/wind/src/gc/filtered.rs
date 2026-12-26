// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edges out of old objects that were written to. What is marked already stays out of the
//! work list, which would otherwise fill with old values in young collections.

use super::{Work, bit_contains};
use crate::heap::bits::MarkWords;
use crate::heap::{Edges, FLAG_INLINE_UPVALS, UpvalListId};
use crate::string::StringArena;
use crate::value::{ChunkId, UpvalId, Value};

pub(crate) struct FilteredEdges<'a> {
    marks: &'a [u64],
    strings: &'a StringArena,
    work: &'a mut Work,
}

impl<'a> FilteredEdges<'a> {
    #[inline(always)]
    pub(crate) fn new(marks: &'a [u64], strings: &'a StringArena, work: &'a mut Work) -> Self {
        Self {
            marks,
            strings,
            work,
        }
    }
}

#[inline(always)]
fn push_filtered_value(marks: &[u64], strings: &StringArena, work: &mut Work, value: Value) {
    if !value.is_gc_managed() {
        return;
    }
    if let Some(id) = value.as_object() {
        if bit_contains(marks, id.raw()) {
            return;
        }
    } else if let Some(id) = value.as_string()
        && strings.is_settled(id)
    {
        return;
    }
    work.values.push(value);
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn scan_generator_fast(
    marks: &mut MarkWords,
    str_clean: &mut [u64],
    str_compound: &[u64],
    generators: &mut crate::heap::Arena<crate::heap::GeneratorData>,
    work: &mut Work,
    next: &mut u32,
    word0: u64,
    payload: u64,
) {
    super::push_obj_raw(marks, &mut work.gray, next, (word0 >> 32) as u32);
    let Some(generator) = generators.settle(payload as u32) else {
        return;
    };
    if let Some(closure) = generator.closure {
        super::push_obj_raw(marks, &mut work.gray, next, closure.raw());
    }
    if generator.flags & crate::heap::data::GEN_FLAG_INLINE_THIS != 0 {
        super::push_obj_raw(marks, &mut work.gray, next, generator.pc);
    }
    for &value in &generator.saved {
        super::push_slot_words(marks, str_clean, str_compound, work, next, value);
    }
    if let Some(extra) = generator.extra.as_deref() {
        trace_gen_extra(extra, work);
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn scan_closure_fast(
    cells: &[[u64; 2]],
    marks: &mut MarkWords,
    str_clean: &mut [u64],
    str_compound: &[u64],
    closures: &mut crate::heap::Arena<crate::heap::ClosureData>,
    upvalues: &mut crate::heap::Arena<crate::heap::UpvalueCell>,
    upval_lists: &crate::heap::upval_slab::UpvalSlab,
    work: &mut Work,
    next: &mut u32,
    index: usize,
    word0: u64,
    word3: u64,
    payload: u64,
) {
    let mut cached = work.last[3];
    if (word3 & (0xFF << 24)) == 0 {
        super::mark_proto_words(
            marks,
            &mut work.gray,
            next,
            &mut cached,
            (word0 >> 32) as u32,
        );
    } else {
        super::scan_plain_fast(
            cells,
            marks,
            str_clean,
            str_compound,
            work,
            next,
            &mut cached,
            index,
            word0,
            word3,
        );
    }
    work.last[3] = cached;
    if let Some(raw) = core::num::NonZeroU32::new((payload >> 32) as u32) {
        work.code(ChunkId::new(raw));
    }
    let slot = payload as u32;
    if slot == 0 {
        return;
    }
    let upval_id = if word3 & u64::from(FLAG_INLINE_UPVALS) != 0 {
        let Some(id) = UpvalListId::from_raw(slot) else {
            return;
        };
        id
    } else {
        let Some(&closure) = closures.settle(slot) else {
            return;
        };
        if let Some(env) = closure.env {
            super::push_obj_raw(marks, &mut work.gray, next, env.raw());
        }
        if let Some(home) = closure.home {
            super::push_obj_raw(marks, &mut work.gray, next, home.raw());
        }
        closure.upvalues
    };
    for &id in upval_lists.slice(upval_id) {
        if let Some(cell) = upvalues.settle(id.raw())
            && let Some(value) = cell.closed_value()
        {
            super::push_slot_words(marks, str_clean, str_compound, work, next, value);
        }
    }
}

#[cold]
#[inline(never)]
fn trace_gen_extra(extra: &crate::heap::data::GenExtra, work: &mut Work) {
    work.value(extra.yielded);
    work.value(extra.delegate);
    work.value(extra.next);
    for &(_, upvalue) in &extra.saved_upvalues {
        work.upvalue(upvalue);
    }
    if let Some(queue) = &extra.queue {
        queue.visit(&mut |value| work.value(value));
    }
}

impl Edges for FilteredEdges<'_> {
    #[inline(always)]
    fn value(&mut self, value: Value) {
        push_filtered_value(self.marks, self.strings, self.work, value);
    }

    #[inline(always)]
    fn upvalue(&mut self, id: UpvalId) {
        self.work.upvalue(id);
    }

    #[inline]
    fn weak(&mut self, target: Value) {
        if !self.work.full {
            self.value(target);
        }
    }

    #[inline(always)]
    fn code(&mut self, id: ChunkId) {
        self.work.code(id);
    }

    fn code_name(&mut self, id: ChunkId) {
        self.work.code_name(id);
    }
}
