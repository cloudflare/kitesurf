// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edges out of old objects that were written to. What is marked already stays out of the
//! work list, which would otherwise fill with old values in young collections.

use super::{Work, bit_contains};
use crate::heap::Edges;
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
