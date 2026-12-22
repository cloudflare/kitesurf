// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What refers to what. Every list of the kinds and arenas that can hold a reference is in this
//! file, because the collector frees whatever it is not told about.

use num_bigint::BigInt;

use super::arena::{Arena, BufferBytes};
use super::{
    ArgumentsData, ArrayBufferData, ClosureData, ElementsKind, FLAG_EXOTIC, FLAG_TRACE,
    FinalizationRegistryData, GeneratorData, Heap, MapData, NativeSlots, ObjHeader, ObjectKind,
    PromiseData, ProxyData, RegExpData, SetData, StackTraceData, SymbolData, TypedArrayData,
    UpvalueCell, WeakMapData, WeakRefData, WeakSetData, payload_index,
};
use crate::gc::{Begin, Work};
use crate::shape::DictObject;
use crate::string::JsStringData;
use crate::value::{ObjectId, UpvalId, Value};

/// Receives the references of a value one by one.
/// Values that are not collected, such as numbers, can be among them.
pub(crate) trait Edges {
    fn value(&mut self, value: Value);
    fn upvalue(&mut self, id: UpvalId);
    /// A target of a finalization registry. Weak collections and references are not reported,
    /// because the collector keeps lists of those.
    fn weak(&mut self, _target: Value) {}
}

/// Content of an arena slot that can refer to other values. `trace` has no default, so that a new
/// kind of slot cannot forget to say what it holds.
pub(crate) trait Trace {
    /// Set for content that can be long enough to be read in parts.
    /// It says where marking finds the slot again.
    const LIST: Option<LongList> = None;

    fn trace(&self, edges: &mut impl Edges);

    /// Reads one part of the content, and returns where the next one begins if there is another.
    /// The content can have changed since the part before, but then it is read again later.
    fn trace_part(&self, _from: usize, edges: &mut impl Edges) -> Option<usize> {
        self.trace(edges);
        None
    }
}

/// The arenas with content that marking reads in parts. Weak maps are missing, because a hash
/// table has no position to go on from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum LongList {
    Elements,
    Dict,
    Map,
    Set,
}

/// What marking has not read yet of a long list. The slot counts as read already, so that every
/// write to it is reported.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RestOfList {
    list: LongList,
    raw: u32,
    from: usize,
}

/// How many entries make a part. Everything a part refers to is queued before the next one is
/// read, and that queue would otherwise be as long as the largest array.
pub(crate) const ENTRIES_PER_PART: usize = 4096;

fn part_of<T>(list: &[T], from: usize) -> (&[T], Option<usize>) {
    let rest = list.get(from..).unwrap_or(&[]);
    match rest.get(..ENTRIES_PER_PART) {
        Some(part) if rest.len() > ENTRIES_PER_PART => (part, Some(from + ENTRIES_PER_PART)),
        _ => (rest, None),
    }
}

impl Trace for ElementsKind {
    const LIST: Option<LongList> = Some(LongList::Elements);

    fn trace_part(&self, from: usize, edges: &mut impl Edges) -> Option<usize> {
        let Self::PackedValues(values) = self else {
            self.trace(edges);
            return None;
        };
        let (part, next) = part_of(values, from);
        part.iter().for_each(|&value| edges.value(value));
        next
    }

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
    const LIST: Option<LongList> = Some(LongList::Dict);

    fn trace_part(&self, from: usize, edges: &mut impl Edges) -> Option<usize> {
        let (part, next) = part_of(self.slots(), from);
        for entry in part {
            edges.value(entry.value);
            edges.value(entry.setter);
        }
        next
    }

    fn trace(&self, edges: &mut impl Edges) {
        for entry in self.iter() {
            edges.value(entry.value);
            edges.value(entry.setter);
        }
    }
}

impl Trace for ClosureData {
    fn trace(&self, edges: &mut impl Edges) {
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
    const LIST: Option<LongList> = Some(LongList::Map);

    fn trace_part(&self, from: usize, edges: &mut impl Edges) -> Option<usize> {
        let (part, next) = part_of(self.entries(), from);
        for &(key, value) in part {
            edges.value(key);
            edges.value(value);
        }
        next
    }

    fn trace(&self, edges: &mut impl Edges) {
        for &(key, value) in self.entries() {
            edges.value(key);
            edges.value(value);
        }
    }
}

impl Trace for SetData {
    const LIST: Option<LongList> = Some(LongList::Set);

    fn trace_part(&self, from: usize, edges: &mut impl Edges) -> Option<usize> {
        let (part, next) = part_of(self.entries(), from);
        part.iter().for_each(|&value| edges.value(value));
        next
    }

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
        self.saved.trace(edges);
        for &(_, upvalue) in &self.saved_upvalues {
            edges.upvalue(upvalue);
        }
        if let Some(queue) = &self.queue {
            queue.visit(&mut |value| edges.value(value));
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
            Self::Frames(_) => {}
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
fn settle<T: BufferBytes + Trace>(arena: &mut Arena<T>, raw: u32, work: &mut Work) -> bool {
    let content = arena.settle(raw);
    if let Some(content) = content {
        read(content, raw, 0, work);
    }
    content.is_some()
}

fn read<T: Trace>(content: &T, raw: u32, from: usize, work: &mut Work) {
    let next = content.trace_part(from, work);
    if let Some((list, from)) = T::LIST.zip(next) {
        work.rests.push(RestOfList { list, raw, from });
    }
}

/// Runs `$body` with the arena that has the rest of a list.
macro_rules! with_list_arena {
    ($heap:ident, $rest:expr, |$arena:ident| $body:expr) => {
        match $rest.list {
            LongList::Elements => {
                let $arena = &$heap.elements.slots;
                $body
            }
            LongList::Dict => {
                let $arena = &$heap.dicts;
                $body
            }
            LongList::Map => {
                let $arena = &$heap.maps;
                $body
            }
            LongList::Set => {
                let $arena = &$heap.sets;
                $body
            }
        }
    };
}

fn begin_arena<T: BufferBytes>(arena: &mut Arena<T>, begin: Begin, written: impl FnMut(u32, &T)) {
    match begin {
        Begin::Again => arena.cover_new_slots(),
        Begin::Afresh | Begin::WithWritten => {
            arena.begin_collection(begin == Begin::Afresh, written);
        }
    }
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
        work: &mut Work,
    ) -> bool {
        if let Some(elements) = header.elements {
            settle(&mut self.elements.slots, elements.raw(), work);
        }
        if let Some(dict) = self.dict_of(header) {
            settle(&mut self.dicts, dict.raw(), work);
        }
        if let Some(slot) = self.stack_trace_of(id, header) {
            settle(&mut self.stack_traces, slot, work);
        }
        let payload = payload_index(header);
        with_payload_arena!(
            [&mut] self, header, |arena| settle(arena, payload, work), else false
        )
    }

    /// Reads the next part of a list. If the slot has a new owner by now, this may read something
    /// that nobody has reached yet, which keeps too much alive and never too little.
    pub(crate) fn read_rest(&self, rest: RestOfList, work: &mut Work) {
        with_list_arena!(self, rest, |arena| {
            if let Some(content) = arena.get_raw(rest.raw) {
                read(content, rest.raw, rest.from, work);
            }
        });
    }

    /// Frees the slots that only the dead object `id` refers to. Closures are swept instead,
    /// which lets a dead one leave its list of captured variables to the next.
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

    fn stack_trace_of(&self, id: ObjectId, header: &ObjHeader) -> Option<u32> {
        if header.flags & FLAG_TRACE == 0 {
            return None;
        }
        self.stack_trace_objects.get(&id).copied()
    }

    /// Passes on what was written since the last collection, and returns the objects among it.
    /// The pattern names every field, so a new arena does not compile until it is added here.
    pub(crate) fn begin_collection(&mut self, work: &mut Work, begin: Begin) -> Vec<ObjectId> {
        let Self {
            cells,
            marks,
            written,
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
            buffers: _, // `trace_cell` reads these with their owners.
            page_class: _,
            free_heads: _,
            bump_next: _,
            bump_end: _,
            pages: _,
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
            live_bytes: _,
            alloc_count: _,
            freed_count: _,
            gc_count: _,
            gc_threshold: _,
            pace: _,
            marking: _,
            longest_step: _,
            watched: _,
            unswept,
            longest_sweep_step: _,
        } = self;
        // The marks also tell a sweep in pieces what is alive.
        debug_assert!(unswept.is_none());
        macro_rules! revisit {
            ($($arena:expr),*) => {
                $(begin_arena($arena, begin, |raw, content| read(content, raw, 0, work));)*
            };
        }
        revisit!(
            &mut strings.dynamic,
            symbols,
            bigints,
            &mut elements.slots,
            dicts,
            closures
        );
        revisit!(
            upvalues,
            array_buffers,
            typed_arrays,
            maps,
            sets,
            finalization_registries
        );
        revisit!(
            proxies,
            regexps,
            promises,
            native_slots,
            generators,
            arguments,
            stack_traces
        );
        begin_arena(weak_maps, begin, |raw, _| work.weak_maps.push(raw));
        begin_arena(weak_sets, begin, |raw, _| work.weak_sets.push(raw));
        begin_arena(weak_refs, begin, |raw, _| work.weak_refs.push(raw));
        marks.resize(cells.len());
        if begin == Begin::Again {
            return Vec::new();
        }
        let objects = core::mem::take(written);
        if begin == Begin::Afresh {
            marks.clear();
            return Vec::new();
        }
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
        clean(&self.strings.dynamic, edges);
        clean(&self.symbols, edges);
        clean(&self.elements.slots, edges);
        clean(&self.dicts, edges);
        clean(&self.closures, edges);
        clean(&self.upvalues, edges);
        clean(&self.typed_arrays, edges);
        clean(&self.maps, edges);
        clean(&self.sets, edges);
        clean(&self.finalization_registries, edges);
        clean(&self.proxies, edges);
        clean(&self.regexps, edges);
        clean(&self.promises, edges);
        clean(&self.native_slots, edges);
        clean(&self.generators, edges);
        clean(&self.arguments, edges);
        clean(&self.stack_traces, edges);
    }

    pub(crate) fn trace_rest(&self, rest: RestOfList, edges: &mut impl Edges) {
        with_list_arena!(self, rest, |arena| {
            let content = arena.get_raw(rest.raw);
            let mut from = content.map(|_| rest.from);
            while let Some((content, at)) = content.zip(from) {
                from = content.trace_part(at, edges);
            }
        });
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
