// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What refers to what. Every list of the kinds and arenas that can hold a reference is in this
//! file, because the collector frees whatever it is not told about.

use core::ops::Range;

use num_bigint::BigInt;

use super::arena::{Arena, BufferBytes};
use super::parts::clip;
use super::{
    ArgumentsData, ArrayBufferData, ClosureData, ElementsKind, FLAG_EXOTIC, FLAG_TRACE,
    FinalizationRegistryData, GeneratorData, Heap, MapData, NativeSlots, ObjHeader, ObjectKind,
    PromiseData, ProxyData, RegExpData, SetData, StackTraceData, SymbolData, TypedArrayData,
    UpvalueCell, WeakMapData, WeakRefData, WeakSetData, payload_index,
};
use crate::gc::{Begin, Work};
use crate::shape::DictObject;
use crate::string::JsStringData;
use crate::value::{ChunkId, ObjectId, UpvalId, Value};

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
            Self::Sparse(map) => map.values().for_each(|&value| edges.value(value)),
            Self::Empty | Self::PackedI32(_) | Self::PackedF64(_) => {}
        }
    }
}

impl Trace for Vec<Value> {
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

impl Trace for ClosureData {
    fn trace(&self, edges: &mut impl Edges) {
        if let Some(chunk) = self.chunk {
            edges.code(chunk);
        }
        for object in self.env.into_iter().chain(self.home) {
            edges.value(Value::from_object(object));
        }
        for &upvalue in &self.upvalues {
            edges.upvalue(upvalue);
        }
    }
}

impl Trace for UpvalueCell {
    fn trace(&self, edges: &mut impl Edges) {
        edges.value(self.value);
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

impl Trace for ArrayBufferData {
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
        for registration in self.registrations.iter().chain(&self.ready) {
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

impl Trace for RegExpData {
    fn trace(&self, edges: &mut impl Edges) {
        edges.value(Value::from_string(self.source));
        edges.value(Value::from_string(self.flags));
    }
}

impl Trace for PromiseData {
    fn trace(&self, edges: &mut impl Edges) {
        self.visit(&mut |value| edges.value(value));
    }
}

impl Trace for NativeSlots {
    fn trace(&self, edges: &mut impl Edges) {
        self.visit(&mut |value| edges.value(value));
    }
}

impl Trace for GeneratorData {
    fn trace(&self, edges: &mut impl Edges) {
        if let Some(closure) = self.closure {
            edges.value(Value::from_object(closure));
        }
        self.saved.trace(edges);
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
            ObjectKind::Closure => { let $arena = $($borrow)+ $heap.closures; $body }
            ObjectKind::ArrayBuffer => { let $arena = $($borrow)+ $heap.array_buffers; $body }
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
            ObjectKind::RegExp => { let $arena = $($borrow)+ $heap.regexps; $body }
            ObjectKind::Promise => { let $arena = $($borrow)+ $heap.promises; $body }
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

fn revisit<T: BufferBytes + Trace>(arena: &mut Arena<T>, work: &mut Work) {
    arena.begin_collection(work.full, |_, content| content.trace(work));
}

/// As `revisit`, for the arenas whose values are written to by the entry.
fn revisit_large<T: BufferBytes + TraceEntries>(arena: &mut Arena<T>, work: &mut Work) {
    arena.revisit_parts(|content, range| {
        if !work.full {
            content.trace_entries(range, work);
        }
    });
    revisit(arena, work);
}

fn step_arena<T: BufferBytes>(arena: &mut Arena<T>, begin: Begin, written: impl FnMut(u32, &T)) {
    arena.begin_collection(begin == Begin::Afresh, written);
}

fn step_large<T: BufferBytes + TraceEntries>(arena: &mut Arena<T>, begin: Begin, work: &mut Work) {
    arena.revisit_parts(|content, range| {
        if begin == Begin::WithWritten {
            content.trace_entries(range, work);
        }
    });
    arena.begin_collection(begin == Begin::Afresh, |_, content| content.trace(work));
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
        if let Some(cell) = self.heap.upvalues.get_raw(id.raw()) {
            (self.visit)(cell.value);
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
    }

    /// Reads the slots that `id` owns, except those that the collection has seen. An object
    /// that was written to can own a large array that was not. Returns whether `payload` is new.
    pub(crate) fn settle_slots(
        &mut self,
        id: ObjectId,
        header: &ObjHeader,
        edges: &mut impl Edges,
    ) -> bool {
        if let Some(elements) = header.elements {
            settle(&mut self.elements.slots, elements.raw(), edges);
        }
        if let Some(dict) = self.dict_of(header) {
            settle(&mut self.dicts, dict.raw(), edges);
        }
        if let Some(slot) = self.stack_trace_of(id, header) {
            settle(&mut self.stack_traces, slot, edges);
        }
        let payload = payload_index(header);
        with_payload_arena!(
            [&mut] self, header, |arena| settle(arena, payload, edges), else false
        )
    }

    /// Frees the slots that only the dead object `id` refers to. Closures are swept instead,
    /// which lets a dead one leave its list of captured variables to the next.
    #[inline]
    pub(crate) fn free_slots(&mut self, id: ObjectId, header: &ObjHeader) {
        if let Some(elements) = header.elements {
            self.elements.free(elements);
        }
        if let Some(dict) = self.dict_of(header) {
            self.dicts.free_raw(dict.raw());
        } else if let Some(buffer) = self.overflow_of(header) {
            self.free_overflow(buffer);
        }
        if let Some(slot) = self.stack_trace_of(id, header) {
            self.stack_trace_objects.remove(&id);
            self.stack_traces.free_raw(slot);
        }
        if header.kind == ObjectKind::Closure {
            return;
        }
        let payload = payload_index(header);
        with_payload_arena!([&mut] self, header, |arena| { arena.free_raw(payload); }, else {});
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn free_slots_lazy(&mut self, id: ObjectId, header: &ObjHeader) {
        if let Some(slot) = self.stack_trace_of(id, header) {
            self.stack_trace_objects.remove(&id);
            self.stack_traces.free_raw(slot);
        }
        if let Some(elements) = header.elements {
            self.elements.free(elements);
        }
        if let Some(dict) = self.dict_of(header) {
            self.dicts.free_raw(dict.raw());
        } else if let Some(buffer) = self.overflow_of(header) {
            self.free_overflow(buffer);
        }
        if header.kind == ObjectKind::Closure {
            return;
        }
        let payload = payload_index(header);
        with_payload_arena!([&mut] self, header, |arena| { arena.free_raw(payload); }, else {});
    }

    fn stack_trace_of(&self, id: ObjectId, header: &ObjHeader) -> Option<u32> {
        if header.flags & FLAG_TRACE == 0 {
            return None;
        }
        self.stack_trace_objects.get(&id).copied()
    }

    /// Passes on what was written since the last collection, and returns the objects among it.
    /// The pattern names every field, so a new arena does not compile until it is added here.
    pub(crate) fn begin_collection(&mut self, work: &mut Work) -> Vec<ObjectId> {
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
            regexps,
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
            spare_lists: _,
            regexp_lookups: _,
            stack_trace_objects: _,
            external: _,
            roots: _,
            keep_during_job: _,
            pending_finalizations: _,
            live_bytes,
            alloc_count: _,
            freed_count: _,
            gc_count: _,
            gc_threshold: _,
            pace: _,
            watched: _,
            unswept: _,
            marking: _,
            last_marked_nodes: _,
            last_followed: _,
        } = self;
        revisit(&mut strings.dynamic, work);
        revisit(symbols, work);
        revisit(bigints, work);
        revisit_large(&mut elements.slots, work);
        revisit_large(dicts, work);
        revisit(closures, work);
        revisit(upvalues, work);
        revisit(array_buffers, work);
        revisit(typed_arrays, work);
        revisit_large(maps, work);
        revisit_large(sets, work);
        revisit(finalization_registries, work);
        revisit(proxies, work);
        revisit(regexps, work);
        revisit(promises, work);
        revisit(native_slots, work);
        revisit(generators, work);
        revisit(arguments, work);
        revisit(stack_traces, work);
        weak_maps.begin_collection(full, |raw, _| work.weak_maps.push(raw));
        weak_sets.begin_collection(full, |raw, _| work.weak_sets.push(raw));
        weak_refs.begin_collection(full, |raw, _| work.weak_refs.push(raw));
        marks.resize(cells.len());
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

    pub(crate) fn cover_new_slots_for_marking(&mut self) {
        self.marks.resize(self.cells.len());
        self.strings.dynamic.cover_new_slots();
        self.symbols.cover_new_slots();
        self.bigints.cover_new_slots();
        self.elements.slots.cover_new_slots();
        self.dicts.cover_new_slots();
        self.closures.cover_new_slots();
        self.upvalues.cover_new_slots();
        self.array_buffers.cover_new_slots();
        self.typed_arrays.cover_new_slots();
        self.maps.cover_new_slots();
        self.sets.cover_new_slots();
        self.weak_maps.cover_new_slots();
        self.weak_sets.cover_new_slots();
        self.weak_refs.cover_new_slots();
        self.finalization_registries.cover_new_slots();
        self.proxies.cover_new_slots();
        self.regexps.cover_new_slots();
        self.promises.cover_new_slots();
        self.native_slots.cover_new_slots();
        self.generators.cover_new_slots();
        self.arguments.cover_new_slots();
        self.stack_traces.cover_new_slots();
    }

    pub(crate) fn has_written_for_marking(&self) -> bool {
        !self.written.is_empty()
            || self.strings.dynamic.has_written()
            || self.symbols.has_written()
            || self.bigints.has_written()
            || self.elements.slots.has_written()
            || self.dicts.has_written()
            || self.closures.has_written()
            || self.upvalues.has_written()
            || self.array_buffers.has_written()
            || self.typed_arrays.has_written()
            || self.maps.has_written()
            || self.sets.has_written()
            || self.weak_maps.has_written()
            || self.weak_sets.has_written()
            || self.weak_refs.has_written()
            || self.finalization_registries.has_written()
            || self.proxies.has_written()
            || self.regexps.has_written()
            || self.promises.has_written()
            || self.native_slots.has_written()
            || self.generators.has_written()
            || self.arguments.has_written()
            || self.stack_traces.has_written()
    }

    pub(crate) fn begin_step_collection(&mut self, work: &mut Work, begin: Begin) -> Vec<ObjectId> {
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
            regexps,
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
            spare_lists: _,
            regexp_lookups: _,
            stack_trace_objects: _,
            external: _,
            roots: _,
            keep_during_job: _,
            pending_finalizations: _,
            live_bytes,
            alloc_count: _,
            freed_count: _,
            gc_count: _,
            gc_threshold: _,
            pace: _,
            watched: _,
            unswept: _,
            marking: _,
            last_marked_nodes: _,
            last_followed: _,
        } = self;
        step_arena(&mut strings.dynamic, begin, |_, content| {
            content.trace(work)
        });
        step_arena(symbols, begin, |_, content| content.trace(work));
        step_arena(bigints, begin, |_, content| content.trace(work));
        step_large(&mut elements.slots, begin, work);
        step_large(dicts, begin, work);
        step_arena(closures, begin, |_, content| content.trace(work));
        step_arena(upvalues, begin, |_, content| content.trace(work));
        step_arena(array_buffers, begin, |_, content| content.trace(work));
        step_arena(typed_arrays, begin, |_, content| content.trace(work));
        step_large(maps, begin, work);
        step_large(sets, begin, work);
        step_arena(finalization_registries, begin, |_, content| {
            content.trace(work)
        });
        step_arena(proxies, begin, |_, content| content.trace(work));
        step_arena(regexps, begin, |_, content| content.trace(work));
        step_arena(promises, begin, |_, content| content.trace(work));
        step_arena(native_slots, begin, |_, content| content.trace(work));
        step_arena(generators, begin, |_, content| content.trace(work));
        step_arena(arguments, begin, |_, content| content.trace(work));
        step_arena(stack_traces, begin, |_, content| content.trace(work));
        step_arena(weak_maps, begin, |raw, _| work.weak_maps.push(raw));
        step_arena(weak_sets, begin, |raw, _| work.weak_sets.push(raw));
        step_arena(weak_refs, begin, |raw, _| work.weak_refs.push(raw));
        marks.resize(cells.len());
        let objects = core::mem::take(written);
        pages.needed = pages.needed.max(*live_bytes + buffers.bytes);
        if begin == Begin::Afresh {
            *became_old = -(objects.len() as i64);
            marks.clear();
            return Vec::new();
        }
        *became_old -= objects.len() as i64;
        objects
    }

    /// Whether the collection that is running, or else the last one, has reached `value`.
    /// Values that are never freed always count as reached.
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
        clean(&self.closures, edges);
        clean(&self.upvalues, edges);
        clean(&self.typed_arrays, edges);
        clean_parts(&self.maps, edges);
        clean_parts(&self.sets, edges);
        clean(&self.finalization_registries, edges);
        clean(&self.proxies, edges);
        clean(&self.regexps, edges);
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
        known(&self.elements.slots, elements)
            && known(&self.dicts, dict)
            && known(&self.stack_traces, self.stack_trace_of(id, header))
            && with_payload_arena!([&] self, header, |arena| known(arena, payload), else true)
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
