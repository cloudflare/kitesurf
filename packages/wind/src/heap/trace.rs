// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What refers to what. Every list of the kinds and arenas that can hold a reference is in this
//! file, because the collector frees whatever it is not told about.

use core::ops::Range;
use alloc::vec::Vec;

use crate::bigint::BigInt;

use super::arena::{Arena, BufferBytes};
use super::header::FLAG_INLINE_RESOLVING;
use super::parts::clip;
use super::{
    ArgumentsData, ClosureData, ElementsKind, FLAG_EXOTIC, FLAG_INLINE_BOUND, FLAG_INLINE_UPVALS,
    FLAG_SHARED_ELEMENTS, FLAG_TRACE, FinalizationRegistryData, GeneratorData, Heap, MapData,
    NativeSlots, ObjHeader, ObjectKind, PromiseData, ProxyData, SetData, StackTraceData,
    SymbolData, TypedArrayData, UpvalListId, UpvalueCell, WeakMapData, WeakRefData, WeakSetData,
    payload_index,
};
use crate::builtins::function::FLAG_BOUND_ARGS;
use crate::gc::{FilteredEdges, Work};
use crate::heap::promise::{PROMISE_SPILLED, trace_inline_promise};
use crate::shape::DictObject;
use crate::string::JsStringData;
use crate::value::{ChunkId, ObjectId, StringId, UpvalId, Value};

/// Receives the references of a value one by one.
/// Values that are not collected, such as numbers, can be among them.
pub(crate) trait Edges {
    fn value(&mut self, value: Value);
    fn upvalue(&mut self, id: UpvalId);
    /// A target of a finalization registry. Weak collections and references are not reported,
    /// because the collector keeps lists of those.
    fn weak(&mut self, _target: Value) {}
    /// The code of a function. It lives in a table of the VM, so only a collection that was
    /// given that table does something with it.
    fn code(&mut self, _id: ChunkId) {}
    /// Code of which a stack trace shows the name and the URL.
    /// Nothing can run it because of that.
    fn code_name(&mut self, _id: ChunkId) {}
}

/// Content of an arena slot that can refer to other values.
/// It has no default, so that a new kind of slot cannot forget to say what it holds.
pub(crate) trait Trace {
    fn trace(&self, edges: &mut impl Edges);
}

/// Content with all its references in one list, so that a part of it can be read alone. It has to
/// be the content that `BufferBytes::entries` counts.
pub(crate) trait TraceEntries: Trace {
    fn trace_entries(&self, range: Range<usize>, edges: &mut impl Edges);
}

impl TraceEntries for ElementsKind {
    /// The array can be sparse by now, and then a position says nothing.
    fn trace_entries(&self, range: Range<usize>, edges: &mut impl Edges) {
        match self {
            Self::PackedValues(values) => {
                let part = clip(values, range).iter();
                part.for_each(|&value| edges.value(value));
            }
            _ => self.trace(edges),
        }
    }
}

impl TraceEntries for DictObject {
    fn trace_entries(&self, range: Range<usize>, edges: &mut impl Edges) {
        for entry in clip(self.slots(), range) {
            edges.value(entry.value);
            edges.value(entry.setter);
            if let Some(name) = crate::shape::collectable_symbol(entry.atom) {
                edges.value(Value::from_symbol(name));
            }
        }
    }
}

impl TraceEntries for MapData {
    fn trace_entries(&self, range: Range<usize>, edges: &mut impl Edges) {
        for &(key, value) in clip(self.entries(), range) {
            edges.value(key);
            edges.value(value);
        }
    }
}

impl TraceEntries for SetData {
    fn trace_entries(&self, range: Range<usize>, edges: &mut impl Edges) {
        for &value in clip(self.entries(), range) {
            edges.value(value);
        }
    }
}

impl Trace for ElementsKind {
    fn trace(&self, edges: &mut impl Edges) {
        match self {
            Self::PackedValues(values) => values.trace(edges),
            Self::InlineValue(value) => edges.value(*value),
            Self::Sparse(map) => map.values().for_each(|&value| edges.value(value)),
            Self::Empty | Self::PackedI32(_) | Self::PackedF64(_) | Self::InlineI32 { .. } => {}
        }
    }
}

impl Trace for Vec<Value> {
    #[inline]
    fn trace(&self, edges: &mut impl Edges) {
        for &value in self {
            edges.value(value);
        }
    }
}

impl Trace for DictObject {
    fn trace(&self, edges: &mut impl Edges) {
        for entry in self.iter() {
            edges.value(entry.value);
            edges.value(entry.setter);
            if let Some(name) = crate::shape::collectable_symbol(entry.atom) {
                edges.value(Value::from_symbol(name));
            }
        }
    }
}

pub(crate) fn trace_closure(
    upval_lists: &super::upval_slab::UpvalSlab,
    closure: &ClosureData,
    edges: &mut impl Edges,
) {
    if let Some(env) = closure.env {
        edges.value(Value::from_object(env));
    }
    if let Some(home) = closure.home {
        edges.value(Value::from_object(home));
    }
    for upvalue in upval_lists
        .slice(closure.upvalues)
        .iter()
        .filter_map(super::upval_slab::UpvalSlot::try_get)
    {
        edges.upvalue(upvalue);
    }
}

impl Trace for UpvalueCell {
    fn trace(&self, edges: &mut impl Edges) {
        if let Some(value) = self.closed_value() {
            edges.value(value);
        }
    }
}

impl Trace for SymbolData {
    fn trace(&self, edges: &mut impl Edges) {
        if let Some(description) = self.description {
            edges.value(Value::from_string(description));
        }
    }
}

impl Trace for JsStringData {
    fn trace(&self, edges: &mut impl Edges) {
        for part in self.children().into_iter().flatten() {
            edges.value(Value::from_string(part));
        }
    }
}

impl Trace for BigInt {
    fn trace(&self, _edges: &mut impl Edges) {}
}

impl Trace for TypedArrayData {
    fn trace(&self, edges: &mut impl Edges) {
        if let Some(buffer) = self.buffer {
            edges.value(Value::from_object(buffer));
        }
    }
}

impl Trace for MapData {
    fn trace(&self, edges: &mut impl Edges) {
        for &(key, value) in self.entries() {
            edges.value(key);
            edges.value(value);
        }
    }
}

impl Trace for SetData {
    fn trace(&self, edges: &mut impl Edges) {
        for &value in self.entries() {
            edges.value(value);
        }
    }
}

impl Trace for WeakMapData {
    fn trace(&self, _edges: &mut impl Edges) {}
}

impl Trace for WeakSetData {
    fn trace(&self, _edges: &mut impl Edges) {}
}

impl Trace for WeakRefData {
    fn trace(&self, _edges: &mut impl Edges) {}
}

impl Trace for FinalizationRegistryData {
    fn trace(&self, edges: &mut impl Edges) {
        edges.value(self.cleanup);
        for registration in &self.registrations {
            if registration.target.is_empty() {
                continue;
            }
            edges.value(registration.held);
            edges.weak(registration.target);
            edges.weak(registration.unregister_token);
        }
        for registration in &self.ready {
            edges.value(registration.held);
            edges.weak(registration.target);
            edges.weak(registration.unregister_token);
        }
    }
}

impl Trace for ProxyData {
    fn trace(&self, edges: &mut impl Edges) {
        edges.value(self.target);
        edges.value(self.handler);
    }
}

impl Trace for PromiseData {
    fn trace(&self, edges: &mut impl Edges) {
        self.trace(edges);
    }
}

impl Trace for NativeSlots {
    fn trace(&self, edges: &mut impl Edges) {
        self.visit(&mut |value| edges.value(value));
    }
}

impl Trace for GeneratorData {
    #[inline]
    fn trace(&self, edges: &mut impl Edges) {
        if let Some(closure) = self.closure {
            edges.value(Value::from_object(closure));
        }
        if let Some(this) = self.inline_this() {
            edges.value(this);
        }
        if !self.saved_stale {
            self.saved.trace(edges);
        }
        if let Some(extra) = self.extra.as_deref() {
            edges.value(extra.yielded);
            edges.value(extra.delegate);
            edges.value(extra.next);
            for &(_, upvalue) in &extra.saved_upvalues {
                edges.upvalue(upvalue);
            }
            if let Some(queue) = &extra.queue {
                queue.visit(&mut |value| edges.value(value));
            }
        }
    }
}

impl Trace for ArgumentsData {
    fn trace(&self, edges: &mut impl Edges) {
        for &upvalue in self.map.iter().flatten() {
            edges.upvalue(upvalue);
        }
    }
}

impl Trace for StackTraceData {
    fn trace(&self, edges: &mut impl Edges) {
        match self {
            Self::Text(text) => edges.value(Value::from_string(*text)),
            Self::Override(value) => edges.value(*value),
            Self::Frames(frames, message) => {
                if let Some(text) = message {
                    edges.value(Value::from_string(*text));
                }
                frames.iter().for_each(|frame| edges.code_name(frame.chunk));
            }
        }
    }
}

/// Runs `$body` with the arena that `payload` of an object of this kind is an index into.
/// Reading, marking and freeing must agree on it, so there is only this one list.
macro_rules! with_payload_arena {
    ([$($borrow:tt)+] $heap:ident, $header:expr, |$arena:ident| $body:expr, else $other:expr) => {
        match $header.kind {
            ObjectKind::TypedArray => { let $arena = $($borrow)+ $heap.typed_arrays; $body }
            ObjectKind::Map => { let $arena = $($borrow)+ $heap.maps; $body }
            ObjectKind::Set => { let $arena = $($borrow)+ $heap.sets; $body }
            ObjectKind::WeakMap => { let $arena = $($borrow)+ $heap.weak_maps; $body }
            ObjectKind::WeakSet => { let $arena = $($borrow)+ $heap.weak_sets; $body }
            ObjectKind::WeakRef => { let $arena = $($borrow)+ $heap.weak_refs; $body }
            ObjectKind::FinalizationRegistry => {
                let $arena = $($borrow)+ $heap.finalization_registries;
                $body
            }
            ObjectKind::Proxy => { let $arena = $($borrow)+ $heap.proxies; $body }
            ObjectKind::Promise if $header.aux_u32 == 0 => {
                let $arena = $($borrow)+ $heap.promises;
                $body
            }
            ObjectKind::NativeFn if $header.flags & FLAG_EXOTIC != 0 => {
                let $arena = $($borrow)+ $heap.native_slots;
                $body
            }
            ObjectKind::Generator => { let $arena = $($borrow)+ $heap.generators; $body }
            ObjectKind::Arguments => { let $arena = $($borrow)+ $heap.arguments; $body }
            ObjectKind::Ordinary if $header.flags & FLAG_EXOTIC != 0 => {
                let $arena = $($borrow)+ $heap.stack_traces;
                $body
            }
            _ => $other,
        }
    };
}

fn visit<T: BufferBytes + Trace>(arena: &Arena<T>, raw: u32, edges: &mut impl Edges) {
    if let Some(content) = arena.get_raw(raw) {
        content.trace(edges);
    }
}

/// Returns whether this is the first visit of the collection.
/// If it is not, the references in the slot are known already.
fn settle<T: BufferBytes + Trace>(arena: &mut Arena<T>, raw: u32, edges: &mut impl Edges) -> bool {
    let content = arena.settle(raw);
    if let Some(content) = content {
        content.trace(edges);
    }
    content.is_some()
}

fn revisit<T: BufferBytes + Trace>(arena: &mut Arena<T>, full: bool, edges: &mut impl Edges) {
    arena.begin_collection(full, |_, content| content.trace(edges));
}

/// As `revisit`, for the arenas whose values are written to by the entry.
fn revisit_large<T: BufferBytes + TraceEntries>(
    arena: &mut Arena<T>,
    full: bool,
    edges: &mut impl Edges,
) {
    arena.revisit_parts(|content, range| {
        if !full {
            content.trace_entries(range, edges);
        }
    });
    revisit(arena, full, edges);
}

struct Through<'a> {
    heap: &'a Heap,
    visit: &'a mut dyn FnMut(Value),
}

impl Edges for Through<'_> {
    fn value(&mut self, value: Value) {
        (self.visit)(value);
    }

    fn upvalue(&mut self, id: UpvalId) {
        if let Some(cell) = self.heap.upvalues.get_raw(id.raw())
            && let Some(value) = cell.closed_value()
        {
            (self.visit)(value);
        }
    }
}

impl Heap {
    /// Visits every strong GC-managed value held by `id`, excluding weak edges.
    pub(crate) fn visit_strong_values(&self, id: ObjectId, visit: &mut dyn FnMut(Value)) {
        let header = self.header(id);
        if header.kind != ObjectKind::Free {
            self.trace_object(id, &header, &mut Through { heap: self, visit });
        }
    }

    pub(crate) fn trace_object(&self, id: ObjectId, header: &ObjHeader, edges: &mut impl Edges) {
        self.trace_cell(id, header, edges);
        if let Some(elements) = header.elements {
            visit(&self.elements.slots, elements.raw(), edges);
        }
        if let Some(dict) = self.dict_of(header) {
            visit(&self.dicts, dict.raw(), edges);
        }
        if let Some(slot) = self.stack_trace_of(id, header) {
            visit(&self.stack_traces, slot, edges);
        }
        let payload = payload_index(header);
        if header.kind == ObjectKind::Closure
            && payload != 0
            && header.flags & (FLAG_INLINE_UPVALS | FLAG_INLINE_BOUND) == 0
            && let Some(closure) = self.closures.get_raw(payload)
        {
            trace_closure(&self.upval_lists, closure, edges);
        }
        with_payload_arena!([&] self, header, |arena| visit(arena, payload, edges), else {});
    }

    /// The references in the cell and in the buffer for properties outside of it, which share the
    /// flag for writes. Everything else an object holds is in slots of the arenas.
    #[inline]
    pub(crate) fn trace_cell(&self, id: ObjectId, header: &ObjHeader, edges: &mut impl Edges) {
        if let Some(proto) = header.proto {
            edges.value(Value::from_object(proto));
        }
        let first = id.raw() as usize + 2;
        let end = first + usize::from(header.inline_cap) / 2;
        for &bits in self.cells.get(first..end).unwrap_or(&[]).as_flattened() {
            edges.value(Value(bits));
        }
        for value in self.outside_values(header) {
            edges.value(value);
        }
        if header.kind == ObjectKind::Array
            && header.flags & FLAG_SHARED_ELEMENTS != 0
            && let Some(owner) = ObjectId::from_raw(header.payload as u32)
        {
            edges.value(Value::from_object(owner));
        }
        if header.kind == ObjectKind::Promise && header.aux_u32 != PROMISE_SPILLED {
            trace_inline_promise(header.aux_u32, header.payload, edges);
        }
        if header.kind == ObjectKind::NativeFn
            && header.flags & FLAG_INLINE_RESOLVING != 0
            && let Some(promise) = ObjectId::from_raw(header.payload as u32)
        {
            edges.value(Value::from_object(promise));
        }
        if header.kind == ObjectKind::RegExp {
            edges.value(Value::from_string(StringId(header.payload as u32)));
        }
        if header.kind == ObjectKind::AccessorPair {
            if let Some(get) = ObjectId::from_raw(header.payload as u32) {
                edges.value(Value::from_object(get));
            }
            if let Some(set) = ObjectId::from_raw((header.payload >> 32) as u32) {
                edges.value(Value::from_object(set));
            }
        }
        if header.kind == ObjectKind::Closure {
            if let Some(raw) = core::num::NonZeroU32::new((header.payload >> 32) as u32) {
                edges.code(ChunkId::new(raw));
            }
            if header.flags & FLAG_INLINE_BOUND != 0 {
                if let Some(target) = ObjectId::from_raw(header.payload as u32) {
                    edges.value(Value::from_object(target));
                }
                if let Some(&[this_bits, arg0_bits]) = self.cells.get(id.raw() as usize + 2) {
                    edges.value(Value(this_bits));
                    if header.flags & FLAG_BOUND_ARGS != 0 {
                        edges.value(Value(arg0_bits));
                    }
                }
            }
            if header.flags & FLAG_INLINE_UPVALS != 0
                && let Some(id) = UpvalListId::from_raw(header.payload as u32)
            {
                for upvalue in self
                    .upval_lists
                    .slice(id)
                    .iter()
                    .filter_map(super::upval_slab::UpvalSlot::try_get)
                {
                    edges.upvalue(upvalue);
                }
            }
        }
    }

    /// True when `header` is an ordinary object with no elements, overflow/dict, or stack trace.
    #[inline(always)]
    pub(crate) fn is_plain_inline(header: &ObjHeader) -> bool {
        let inline_kind = header.kind == ObjectKind::Ordinary
            || header.kind == ObjectKind::RegExp
            || header.kind == ObjectKind::AccessorPair
            || header.kind == ObjectKind::NativeFn
            || (header.kind == ObjectKind::Promise && header.aux_u32 != PROMISE_SPILLED)
            || (header.kind == ObjectKind::Closure
                && (header.payload as u32 == 0 || header.flags & FLAG_INLINE_BOUND != 0));
        inline_kind
            && header.elements.is_none()
            && header.aux == 0
            && header.shape != crate::value::ShapeId::DICT
            && header.flags & (FLAG_TRACE | FLAG_EXOTIC) == 0
    }

    /// Reads the slots that `id` owns, except those that the collection has seen. An object
    /// that was written to can own a large array that was not. Returns whether `payload` is new.
    #[inline]
    pub(crate) fn settle_slots(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        work: &mut Work,
    ) -> bool {
        if Self::is_plain_inline(header) {
            return false;
        }
        self.settle_slots_complex(id, header, work)
    }

    #[inline(never)]
    fn settle_slots_complex(&mut self, id: ObjectId, header: &ObjHeader, work: &mut Work) -> bool {
        let dict = self.dict_of(header);
        let stack_trace = self.stack_trace_of(id, header);
        let payload = payload_index(header);
        let mut edges = FilteredEdges::new(self.marks.words(), &self.strings, work);
        if let Some(elements) = header.elements {
            settle(&mut self.elements.slots, elements.raw(), &mut edges);
        }
        if let Some(dict) = dict {
            settle(&mut self.dicts, dict.raw(), &mut edges);
        }
        if let Some(slot) = stack_trace {
            settle(&mut self.stack_traces, slot, &mut edges);
        }
        if header.kind == ObjectKind::Closure && header.payload as u32 != 0 {
            if header.flags & (FLAG_INLINE_UPVALS | FLAG_INLINE_BOUND) != 0 {
                return false;
            }
            if let Some(&closure) = self.closures.settle(payload) {
                trace_closure(&self.upval_lists, &closure, &mut edges);
                return true;
            }
            return false;
        }
        with_payload_arena!(
            [&mut] self, header, |arena| settle(arena, payload, &mut edges), else false
        )
    }

    /// Frees the slots that only the dead object `id` refers to. Closures are swept instead,
    /// which lets a dead one leave its list of captured variables to the next.
    #[inline(always)]
    pub(crate) fn free_slots(&mut self, id: ObjectId, header: &ObjHeader) {
        if let Some(elements) = header.elements
            && header.flags & FLAG_SHARED_ELEMENTS == 0
        {
            self.elements.free_owner(elements);
        }
        if let Some(dict) = self.dict_of(header) {
            self.dicts.drop_raw(dict.raw());
        } else if let Some(buffer) = self.overflow_of(header) {
            self.free_overflow(buffer);
        }
        if let Some(slot) = self.stack_trace_of(id, header) {
            self.stack_trace_objects.remove(&id);
            self.stack_traces.drop_raw(slot);
        }
        if header.kind == ObjectKind::Closure {
            if header.flags & FLAG_INLINE_UPVALS != 0
                && let Some(id) = UpvalListId::from_raw(header.payload as u32)
            {
                self.upval_lists.free(id);
            }
            return;
        }
        let payload = payload_index(header);
        if header.kind == ObjectKind::ArrayBuffer {
            self.array_buffers.free_raw(payload);
            return;
        }
        with_payload_arena!([&mut] self, header, |arena| { arena.drop_raw(payload); }, else {});
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn free_slots_lazy(&mut self, id: ObjectId, header: &ObjHeader) {
        self.free_slots(id, header);
    }
    fn stack_trace_of(&self, id: ObjectId, header: &ObjHeader) -> Option<u32> {
        if header.flags & FLAG_TRACE == 0 {
            return None;
        }
        self.stack_trace_objects.get(&id).copied()
    }

    /// Writes any buffered capture-free legacy RegExp match into its realm's state array.
    /// Must run before GC scanning and before any read or conflicting write of legacy statics.
    #[inline(always)]
    pub(crate) fn flush_regexp_legacy(&mut self) {
        if self.regexp_lookups.legacy_pending.elements.is_some() {
            self.flush_regexp_legacy_slow();
        }
    }

    #[cold]
    #[inline(never)]
    fn flush_regexp_legacy_slow(&mut self) {
        let Some(elements) = self.regexp_lookups.legacy_pending.elements.take() else {
            return;
        };
        let pending = self.regexp_lookups.legacy_pending;
        let Some(mut kind) = self.elements.get_mut_same_bytes(elements) else {
            return;
        };
        let ElementsKind::PackedValues(slots) = &mut *kind else {
            return;
        };
        let groups = usize::from(pending.groups);
        let Some(slots) = slots.get_mut(..7 + 2 * groups) else {
            return;
        };
        let input = Value::from_string(pending.input);
        slots[0] = input;
        slots[1] = input;
        if groups == 0 {
            slots[2] = Value::ZERO;
            slots[5] = Value::ZERO;
            slots[6] = Value::ZERO;
        } else {
            slots[2] = Value::from_i32(groups as i32);
            slots[5] = Value::from_i32(pending.last_paren.0 as i32);
            slots[6] = Value::from_i32(pending.last_paren.1 as i32);
            for (index, &(start, end)) in pending.caps[..groups].iter().enumerate() {
                slots[7 + 2 * index] = Value::from_i32(start as i32);
                slots[7 + 2 * index + 1] = Value::from_i32(end as i32);
            }
        }
        slots[3] = Value::from_i32(pending.start as i32);
        slots[4] = Value::from_i32(pending.end as i32);
    }

    /// Passes on what was written since the last collection, and returns the objects among it.
    /// The pattern names every field, so a new arena does not compile until it is added here.
    pub(crate) fn begin_collection(&mut self, work: &mut Work) -> Vec<ObjectId> {
        self.flush_regexp_legacy();
        let room = self.marks.next_growth(self.cells.len());
        self.make_room_below_table(room);
        self.ensure_arena_room();
        let full = work.full;
        let Self {
            cells,
            marks,
            written,
            became_old,
            strings,
            symbols,
            bigints,
            elements,
            dicts,
            closures,
            upvalues,
            array_buffers,
            typed_arrays,
            maps,
            sets,
            weak_maps,
            weak_sets,
            weak_refs,
            finalization_registries,
            proxies,
            promises,
            native_slots,
            generators,
            arguments,
            stack_traces,
            buffers, // `trace_cell` reads these with their owners.
            page_class: _,
            free_heads: _,
            bump_next: _,
            bump_end: _,
            pages,
            allocs_since_gc: _,
            key_strings: _,
            shapes: _,
            upval_lists,
            regexp_lookups: _,
            stack_trace_objects: _,
            external: _,
            roots: _,
            keep_during_job: _,
            pending_finalizations: _,
            literal_sites: _,
            literal_settled: _,
            literal_settled_epoch: _,
            live_bytes,
            alloc_count: _,
            freed_count: _,
            gc_count: _,
            id: _,
            gc_threshold: _,
            pace: _,
            unswept: _,
            last_room_request: _,
            cell_table_ptr: _,
        } = self;
        marks.resize(cells.len());
        revisit(&mut strings.dynamic, full, work);
        {
            let mut edges = FilteredEdges::new(marks.words(), strings, work);
            revisit(symbols, full, &mut edges);
            revisit(bigints, full, &mut edges);
            revisit_large(&mut elements.slots, full, &mut edges);
            revisit_large(dicts, full, &mut edges);
            closures.begin_collection(full, |_, closure| {
                trace_closure(upval_lists, closure, &mut edges)
            });
            revisit(upvalues, full, &mut edges);
            array_buffers.begin_collection();
            revisit(typed_arrays, full, &mut edges);
            revisit_large(maps, full, &mut edges);
            revisit_large(sets, full, &mut edges);
            revisit(finalization_registries, full, &mut edges);
            revisit(proxies, full, &mut edges);
            revisit(promises, full, &mut edges);
            revisit(native_slots, full, &mut edges);
            revisit(arguments, full, &mut edges);
            revisit(stack_traces, full, &mut edges);
        }
        {
            let (str_clean, str_compound) = strings.mark_parts();
            crate::gc::revisit_generators(
                marks.words_mut(),
                str_clean,
                str_compound,
                generators,
                work,
                full,
            );
        }
        weak_maps.begin_collection(full, |raw, _| work.weak_maps.push(raw));
        weak_sets.begin_collection(full, |raw, _| work.weak_sets.push(raw));
        weak_refs.begin_collection(full, |raw, _| work.weak_refs.push(raw));
        let objects = core::mem::take(written);
        // These lost their flag to a write and get it back if they are alive.
        // None of them is new.
        *became_old = -(objects.len() as i64);
        pages.needed = pages.needed.max(*live_bytes + buffers.bytes);
        if full {
            marks.clear();
            return Vec::new();
        }
        objects
    }

    /// Whether the collection that is running, or else the last one, has reached `value`.
    /// Values that are never freed always count as reached.
    #[inline]
    pub(crate) fn is_settled(&self, value: Value) -> bool {
        if let Some(id) = value.as_object() {
            return self.marks.contains(id.raw());
        }
        if let Some(id) = value.as_string() {
            return self.strings.is_settled(id);
        }
        if let Some(id) = value.as_symbol() {
            return Self::symbol_slot(id).is_none_or(|raw| self.symbols.is_clean(raw));
        }
        value
            .as_bigint()
            .is_none_or(|id| self.bigints.is_clean(id.raw()))
    }
}

#[cfg(test)]
impl Heap {
    /// Traces every slot that a young collection would not read again.
    pub(crate) fn trace_clean_slots(&self, edges: &mut impl Edges) {
        fn clean<T: BufferBytes + Trace>(arena: &Arena<T>, edges: &mut impl Edges) {
            for (_, content) in arena.iter_live().filter(|&(raw, _)| arena.is_clean(raw)) {
                content.trace(edges);
            }
        }
        fn clean_parts<T: BufferBytes + TraceEntries>(arena: &Arena<T>, edges: &mut impl Edges) {
            for (raw, content) in arena.iter_live().filter(|&(raw, _)| arena.is_clean(raw)) {
                if !arena.parts().is_noted(raw) {
                    content.trace(edges);
                    continue;
                }
                for range in arena.parts().others(raw, content.entries()) {
                    content.trace_entries(range, edges);
                }
            }
        }
        clean(&self.strings.dynamic, edges);
        clean(&self.symbols, edges);
        clean_parts(&self.elements.slots, edges);
        clean_parts(&self.dicts, edges);
        for (_, closure) in self
            .closures
            .iter_live()
            .filter(|&(raw, _)| self.closures.is_clean(raw))
        {
            trace_closure(&self.upval_lists, closure, edges);
        }
        clean(&self.upvalues, edges);
        clean(&self.typed_arrays, edges);
        clean_parts(&self.maps, edges);
        clean_parts(&self.sets, edges);
        clean(&self.finalization_registries, edges);
        clean(&self.proxies, edges);
        clean(&self.promises, edges);
        clean(&self.native_slots, edges);
        clean(&self.generators, edges);
        clean(&self.arguments, edges);
        clean(&self.stack_traces, edges);
    }

    /// Whether a young collection reads the slots of `id` or knows that it need not. If neither,
    /// the object was given a new slot in a way that the collector did not hear about.
    pub(crate) fn knows_slots(&self, id: ObjectId, header: &ObjHeader) -> bool {
        fn known<T: BufferBytes>(arena: &Arena<T>, raw: Option<u32>) -> bool {
            raw.is_none_or(|raw| arena.is_old(raw) || arena.get_raw(raw).is_none())
        }
        let elements = header.elements.map(|elements| elements.raw());
        let dict = self.dict_of(header).map(|dict| dict.raw());
        let payload = Some(payload_index(header));
        let payload_known = if header.kind == ObjectKind::Closure
            && header.payload as u32 != 0
            && header.flags & (FLAG_INLINE_UPVALS | FLAG_INLINE_BOUND) == 0
        {
            known(&self.closures, payload)
        } else {
            with_payload_arena!([&] self, header, |arena| known(arena, payload), else true)
        };
        known(&self.elements.slots, elements)
            && known(&self.dicts, dict)
            && known(&self.stack_traces, self.stack_trace_of(id, header))
            && payload_known
    }

    /// Whether `value` still exists. Its id can only be trusted right after a collection, as it
    /// can name something else once there have been allocations.
    pub(crate) fn exists(&self, value: Value) -> bool {
        if let Some(id) = value.as_object() {
            return self.is_live(id);
        }
        if let Some(id) = value.as_string() {
            return !id.is_gc_managed() || self.strings.get(id).is_some();
        }
        if let Some(id) = value.as_symbol() {
            return !id.is_gc_managed() || self.symbol(id).is_some();
        }
        value.as_bigint().is_none_or(|id| self.bigint(id).is_some())
    }
}
