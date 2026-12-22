// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-moving mark-sweep collector, `RootScope`, ephemerons, and gray-graph export.

use hashbrown::HashMap;
use rustc_hash::{FxBuildHasher, FxHashMap};
use smallvec::SmallVec;

use crate::heap::{
    payload_index, Heap, ObjectKind, ObjHeader, SlabClass, FLAG_EXOTIC, PAGE_GRANULES, PAGE_SHIFT,
};
use crate::host::HostHooks;
use crate::value::{ObjectId, StringId, SymbolId, UpvalId, Value};

/// Stack of GC roots with frame markers for RAII scopes.
#[derive(Clone, Debug, Default)]
pub struct RootStack {
    values: Vec<Value>,
    frames: Vec<usize>,
}

impl RootStack {
    /// Creates an empty root stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of rooted values.
    #[inline]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Returns `true` when no values are rooted.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Returns the rooted values in push order.
    #[inline]
    pub fn values(&self) -> &[Value] {
        &self.values
    }

    /// Pushes a rooted value.
    #[inline]
    pub fn push(&mut self, value: Value) {
        self.values.push(value);
    }

    /// Pops the most recently rooted value.
    #[inline]
    pub fn pop(&mut self) -> Option<Value> {
        self.values.pop()
    }

    /// Drops the values rooted since there were `len`. A loop can do this in every step, where
    /// opening and closing a frame would cost more than the step itself.
    #[inline]
    pub fn truncate(&mut self, len: usize) {
        self.values.truncate(len);
    }

    /// Records a new root frame and returns its base depth.
    pub fn push_frame(&mut self) -> usize {
        let base = self.values.len();
        self.frames.push(base);
        base
    }

    /// Pops a root frame back to `base`.
    pub fn pop_frame(&mut self, base: usize) {
        if self.frames.last() == Some(&base) {
            self.frames.pop();
        }
        self.values.truncate(base);
    }
}

/// RAII guard that roots values until it is dropped.
pub struct RootScope<'a> {
    heap: &'a mut Heap,
    base: usize,
}

impl<'a> RootScope<'a> {
    /// Opens a root scope on `heap`.
    pub fn new(heap: &'a mut Heap) -> Self {
        let base = heap.roots.push_frame();
        Self { heap, base }
    }

    /// Roots `value` and returns it.
    #[inline]
    pub fn root_val(&mut self, value: Value) -> Value {
        self.heap.roots.push(value);
        value
    }

    /// Roots `id` and returns it.
    #[inline]
    pub fn root_obj(&mut self, id: ObjectId) -> ObjectId {
        self.heap.roots.push(Value::from_object(id));
        id
    }

    /// Returns the number of values rooted by this scope.
    #[inline]
    pub fn depth(&self) -> usize {
        self.heap.roots.len().saturating_sub(self.base)
    }

    /// Borrows the guarded heap.
    #[inline]
    pub fn heap(&self) -> &Heap {
        self.heap
    }

    /// Mutably borrows the guarded heap.
    #[inline]
    pub fn heap_mut(&mut self) -> &mut Heap {
        self.heap
    }
}

impl Drop for RootScope<'_> {
    fn drop(&mut self) {
        self.heap.roots.pop_frame(self.base);
    }
}

/// Summary of one mark-sweep collection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GcStats {
    /// Live object cells remaining after sweep.
    pub objects_live: usize,
    /// Object cells returned to free lists.
    pub objects_freed: usize,
    /// Dynamic strings freed.
    pub strings_freed: usize,
    /// Dynamic symbols freed.
    pub symbols_freed: usize,
    /// BigInts freed.
    pub bigints_freed: usize,
    /// Upvalue cells freed.
    pub upvalues_freed: usize,
    /// Closure data slots freed.
    pub closures_freed: usize,
    /// Total cells and slots freed.
    pub total_freed: usize,
    /// Live object cell bytes after sweep.
    pub live_bytes: usize,
}

/// Strong-edge snapshot matching `packages/core/src/js/boa_cc_graph.rs::condense`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrayGraphSnapshot {
    /// External pin id mapped to its local node index.
    pub gray_pins: Vec<(u64, usize)>,
    /// Per-node strong edges to unmarked object nodes.
    pub edges: Vec<Vec<usize>>,
    /// Per-node owned V8 host handle values.
    pub owned: Vec<Vec<u64>>,
}

/// Tuple of `(gray_pins, edges, owned)` accepted by the cycle collector's `condense`.
pub type GrayGraphParts = (Vec<(u64, usize)>, Vec<Vec<usize>>, Vec<Vec<u64>>);

impl GrayGraphSnapshot {
    /// Splits the snapshot into the argument tuple accepted by `condense`.
    pub fn into_parts(self) -> GrayGraphParts {
        (self.gray_pins, self.edges, self.owned)
    }
}

struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn new(len: usize) -> Self {
        Self {
            words: vec![0; len.div_ceil(64)],
        }
    }

    fn test(&self, index: u32) -> bool {
        let word = self.words.get((index >> 6) as usize).copied().unwrap_or(0);
        (word >> (index & 63)) & 1 != 0
    }

    fn set(&mut self, index: u32) -> bool {
        let word = (index >> 6) as usize;
        let mask = 1u64 << (index & 63);
        let Some(slot) = self.words.get_mut(word) else {
            return false;
        };
        if *slot & mask != 0 {
            return false;
        }
        *slot |= mask;
        true
    }
}

struct Marks {
    objects: BitSet,
    strings: BitSet,
    symbols: BitSet,
    bigints: BitSet,
    upvalues: BitSet,
    closures: BitSet,
}

impl Marks {
    fn new(heap: &Heap) -> Self {
        Self {
            objects: BitSet::new(heap.cells.len()),
            strings: BitSet::new(heap.strings.dynamic.slots_len() as usize),
            symbols: BitSet::new(heap.symbols.slots_len() as usize),
            bigints: BitSet::new(heap.bigints.slots_len() as usize),
            upvalues: BitSet::new(heap.upvalues.slots_len() as usize),
            closures: BitSet::new(heap.closures.slots_len() as usize),
        }
    }
}

#[derive(Default)]
struct MarkWork {
    ephemerons: Vec<u32>,
    registries: Vec<ObjectId>,
    waiting: FxHashMap<u64, SmallVec<[Value; 1]>>,
}

#[cfg(test)]
thread_local! {
    static EPHEMERON_VISITS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_ephemeron_visits() -> usize {
    EPHEMERON_VISITS.with(|cell| cell.replace(0))
}

/// Runs a full stop-the-world mark-sweep collection.
pub fn collect<V>(heap: &mut Heap, extra_roots: &[Value], host: &mut dyn HostHooks<V>) -> GcStats {
    heap.key_strings.clear();
    let mut marks = Marks::new(heap);
    let mut work: Vec<Value> = Vec::new();
    work.extend_from_slice(heap.roots.values());
    work.extend_from_slice(extra_roots);
    work.extend_from_slice(&heap.keep_during_job);
    work.extend(heap.shapes.symbols());
    for (raw, cell) in heap.upvalues.iter_live().filter(|(_, cell)| cell.open) {
        marks.upvalues.set(raw);
        work.push(cell.value);
    }
    for (raw, _) in heap.symbols.iter_live().filter(|(_, data)| data.pinned) {
        work.push(Value::from_symbol(SymbolId(
            raw + SymbolId::WELL_KNOWN_COUNT - 1,
        )));
    }
    let mut context = MarkWork::default();
    #[cfg(test)]
    EPHEMERON_VISITS.with(|cell| cell.set(0));
    drain_worklist(heap, &mut marks, &mut work, &mut context);
    process_ephemerons(heap, &mut marks, &mut work, &mut context);
    prune_weak_collections(heap, &marks);
    clear_weak_refs(heap, &marks);
    expire_finalization_registries(heap, &marks, &context.registries);
    let mut stats = GcStats::default();
    let poison = cfg!(feature = "gc_zeal");
    sweep_objects(heap, &marks, host, &mut stats, poison);
    if stats.objects_freed > 0 {
        heap.shapes.bump_all_proto_epochs();
    }
    stats.strings_freed = sweep_strings(heap, &marks);
    stats.symbols_freed = heap.symbols.sweep(|raw| marks.symbols.test(raw), drop);
    stats.bigints_freed = heap.bigints.sweep(|raw| marks.bigints.test(raw), drop);
    stats.upvalues_freed = heap.upvalues.sweep(|raw| marks.upvalues.test(raw), drop);
    let spare = &mut heap.spare_lists;
    stats.closures_freed = heap.closures.sweep(
        |raw| marks.closures.test(raw),
        |closure| spare.keep(closure.upvalues),
    );
    stats.total_freed = stats.objects_freed
        + stats.strings_freed
        + stats.symbols_freed
        + stats.bigints_freed
        + stats.upvalues_freed
        + stats.closures_freed;
    heap.record_gc();
    for count in &mut heap.allocs_since_gc {
        *count = 0;
    }
    stats.live_bytes = heap.live_bytes();
    stats
}

fn drain_worklist(heap: &Heap, marks: &mut Marks, work: &mut Vec<Value>, context: &mut MarkWork) {
    while let Some(value) = work.pop() {
        mark_one(heap, marks, work, context, value);
    }
}

fn mark_one(
    heap: &Heap,
    marks: &mut Marks,
    work: &mut Vec<Value>,
    context: &mut MarkWork,
    value: Value,
) {
    if value.is_string() {
        mark_string(heap, marks, work, value);
        return;
    }
    if value.is_symbol() {
        mark_symbol(heap, marks, work, context, value);
        return;
    }
    if value.is_bigint() {
        if let Some(id) = value.as_bigint() {
            marks.bigints.set(id.raw());
        }
        return;
    }
    if value.is_object() {
        mark_object(heap, marks, work, context, value);
    }
}

fn mark_string(heap: &Heap, marks: &mut Marks, work: &mut Vec<Value>, value: Value) {
    let Some(id) = value.as_string() else {
        return;
    };
    if !id.is_gc_managed() {
        return;
    }
    if !marks.strings.set(id.0 - (StringId::FIRST_DYNAMIC - 1)) {
        return;
    }
    for child in heap.strings.children(id).into_iter().flatten() {
        work.push(Value::from_string(child));
    }
}

fn mark_symbol(
    heap: &Heap,
    marks: &mut Marks,
    work: &mut Vec<Value>,
    context: &mut MarkWork,
    value: Value,
) {
    let Some(id) = value.as_symbol() else {
        return;
    };
    if !id.is_gc_managed() {
        return;
    }
    let raw = id.0 - (SymbolId::WELL_KNOWN_COUNT - 1);
    if !marks.symbols.set(raw) {
        return;
    }
    if !context.waiting.is_empty() {
        wake_waiters(context, work, value);
    }
    if let Some(data) = heap.symbols.get_raw(raw)
        && let Some(description) = data.description
    {
        work.push(Value::from_string(description));
    }
}

fn mark_object(
    heap: &Heap,
    marks: &mut Marks,
    work: &mut Vec<Value>,
    context: &mut MarkWork,
    value: Value,
) {
    let Some(id) = value.as_object() else {
        return;
    };
    let raw = id.raw();
    if raw as usize >= heap.cells.len() || heap.class_of_granule(raw).is_none() {
        return;
    }
    let header = heap.header(id);
    if header.kind == ObjectKind::Free || !marks.objects.set(raw) {
        return;
    }
    if !context.waiting.is_empty() {
        wake_waiters(context, work, value);
    }
    mark_closure(heap, marks, work, &header);
    if header.kind == ObjectKind::Generator {
        mark_generator_upvalues(heap, marks, work, payload_index(&header));
    }
    if header.kind == ObjectKind::Arguments {
        mark_arguments_upvalues(heap, marks, work, payload_index(&header));
    }
    if header.kind == ObjectKind::WeakMap {
        context.ephemerons.push(payload_index(&header));
    }
    if header.kind == ObjectKind::FinalizationRegistry {
        context.registries.push(id);
    }
    heap.visit_strong_values(id, &mut |child| {
        if child.is_gc_managed() {
            work.push(child);
        }
    });
}

fn mark_closure(heap: &Heap, marks: &mut Marks, work: &mut Vec<Value>, header: &ObjHeader) {
    if header.kind != ObjectKind::Closure {
        return;
    }
    let index = payload_index(header);
    if !marks.closures.set(index) {
        return;
    }
    let Some(closure) = heap.closures.get_raw(index) else {
        return;
    };
    for &upvalue in &closure.upvalues {
        mark_upvalue(heap, marks, work, upvalue);
    }
}

fn mark_generator_upvalues(heap: &Heap, marks: &mut Marks, work: &mut Vec<Value>, index: u32) {
    let Some(generator) = heap.generators.get_raw(index) else {
        return;
    };
    for &(_, upvalue) in &generator.saved_upvalues {
        mark_upvalue(heap, marks, work, upvalue);
    }
}

fn mark_arguments_upvalues(heap: &Heap, marks: &mut Marks, work: &mut Vec<Value>, index: u32) {
    let Some(data) = heap.arguments.get_raw(index) else {
        return;
    };
    for &upvalue in data.map.iter().flatten() {
        mark_upvalue(heap, marks, work, upvalue);
    }
}

fn mark_upvalue(heap: &Heap, marks: &mut Marks, work: &mut Vec<Value>, upvalue: UpvalId) {
    if !marks.upvalues.set(upvalue.raw()) {
        return;
    }
    if let Some(cell) = heap.upvalues.get_raw(upvalue.raw())
        && cell.value.is_gc_managed()
    {
        work.push(cell.value);
    }
}

fn is_marked_value(marks: &Marks, value: Value) -> bool {
    if !value.is_gc_managed() {
        return true;
    }
    if let Some(id) = value.as_string() {
        return !id.is_gc_managed() || marks.strings.test(id.0 - (StringId::FIRST_DYNAMIC - 1));
    }
    if let Some(id) = value.as_symbol() {
        return !id.is_gc_managed() || marks.symbols.test(id.0 - (SymbolId::WELL_KNOWN_COUNT - 1));
    }
    if let Some(id) = value.as_bigint() {
        return marks.bigints.test(id.raw());
    }
    if let Some(id) = value.as_object() {
        return marks.objects.test(id.raw());
    }
    false
}

/// An object like `document.all` has a second value. Either one can reach it after a weak map
/// has been read, so the entry waits for the usual one.
fn waiting_key(key: Value) -> u64 {
    key.as_object().map_or(key, Value::from_object).to_bits()
}

fn wake_waiters(context: &mut MarkWork, work: &mut Vec<Value>, key: Value) {
    if let Some(values) = context.waiting.remove(&waiting_key(key)) {
        for value in values {
            if value.is_gc_managed() {
                work.push(value);
            }
        }
    }
}

fn process_ephemerons(
    heap: &Heap,
    marks: &mut Marks,
    work: &mut Vec<Value>,
    context: &mut MarkWork,
) {
    loop {
        while let Some(raw) = context.ephemerons.pop() {
            mark_ephemeron_map(heap, marks, work, context, raw);
        }
        if work.is_empty() {
            break;
        }
        drain_worklist(heap, marks, work, context);
    }
}

fn mark_ephemeron_map(
    heap: &Heap,
    marks: &mut Marks,
    work: &mut Vec<Value>,
    context: &mut MarkWork,
    raw: u32,
) {
    let Some(data) = heap.weak_maps.get_raw(raw) else {
        return;
    };
    for (&key, &value) in &data.entries {
        #[cfg(test)]
        EPHEMERON_VISITS.with(|cell| cell.set(cell.get() + 1));
        if is_marked_value(marks, key) {
            if value.is_gc_managed() && !is_marked_value(marks, value) {
                work.push(value);
            }
        } else {
            context
                .waiting
                .entry(waiting_key(key))
                .or_default()
                .push(value);
        }
    }
}

fn prune_weak_collections(heap: &mut Heap, marks: &Marks) {
    heap.weak_maps.for_each_live_mut(|_, data| {
        data.entries.retain(|&key, _| is_marked_value(marks, key));
    });
    heap.weak_sets.for_each_live_mut(|_, data| {
        data.entries.retain(|&value| is_marked_value(marks, value));
    });
}

fn clear_weak_refs(heap: &mut Heap, marks: &Marks) {
    heap.weak_refs.for_each_live_mut(|_, data| {
        if let Some(target) = data.target
            && !is_marked_value(marks, target)
        {
            data.target = None;
        }
    });
}

fn expire_finalization_registries(heap: &mut Heap, marks: &Marks, registries: &[ObjectId]) {
    heap.pending_finalizations
        .retain(|&registry| is_marked_value(marks, registry));
    for &registry in registries {
        let index = payload_index(&heap.header(registry));
        {
            let Some(mut data) = heap.finalization_registries.get_raw_mut(index) else {
                continue;
            };
            let data_ref: &mut crate::heap::FinalizationRegistryData = &mut data;
            for cell in data_ref.registrations.iter_mut().chain(&mut data_ref.ready) {
                if !is_marked_value(marks, cell.unregister_token) {
                    cell.unregister_token = Value::UNDEFINED;
                }
            }
            let mut ready = core::mem::take(&mut data_ref.ready);
            data_ref.registrations.retain_mut(|cell| {
                if is_marked_value(marks, cell.target) {
                    return true;
                }
                cell.target = Value::UNDEFINED;
                ready.push_back(*cell);
                false
            });
            data_ref.ready = ready;
        }
        heap.queue_finalization_cleanup(registry);
    }
}

fn sweep_objects<V>(
    heap: &mut Heap,
    marks: &Marks,
    host: &mut dyn HostHooks<V>,
    stats: &mut GcStats,
    poison: bool,
) {
    let page_count = heap.page_class.len();
    for page in 1..page_count {
        let Some(class) = SlabClass::from_u8(heap.page_class[page]) else {
            continue;
        };
        let stride = class.granules_per_cell();
        let page_start = (page as u32) << PAGE_SHIFT;
        let page_end = page_start + PAGE_GRANULES;
        let mut granule = page_start;
        while granule + stride <= page_end {
            sweep_cell(heap, marks, host, stats, poison, granule);
            granule += stride;
        }
    }
}

fn sweep_cell<V>(
    heap: &mut Heap,
    marks: &Marks,
    host: &mut dyn HostHooks<V>,
    stats: &mut GcStats,
    poison: bool,
    granule: u32,
) {
    let word3 = heap.get_word(granule, 3);
    let kind = ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8);
    if kind == ObjectKind::Free {
        return;
    }
    if marks.objects.test(granule) {
        stats.objects_live += 1;
        return;
    }
    let Some(id) = ObjectId::from_raw(granule) else {
        return;
    };
    let header = heap.header(id);
    let index = payload_index(&header);
    match header.kind {
        ObjectKind::ArrayBuffer => {
            if let Some(ext) = heap.external.remove_buffer(index) {
                host.on_external_object_swept(ext.handle);
            }
        }
        ObjectKind::TypedArray => {
            let view_buffer = heap
                .typed_arrays
                .get_raw(index)
                .and_then(|view| view.buffer);
            if let Some(buffer) = view_buffer {
                remove_buffer_view(heap, buffer, id);
            }
            if let Some(entry) = heap.external.remove_view(index) {
                if view_buffer != Some(entry.buffer) {
                    remove_buffer_view(heap, entry.buffer, entry.object);
                }
                host.on_external_object_swept(entry.handle);
            }
        }
        _ => {}
    }
    free_owned_resources(heap, id, &header);
    if header.kind == ObjectKind::Host {
        host.on_host_object_swept(header.host_handle());
    }
    if heap.release_object(id, poison) {
        stats.objects_freed += 1;
    }
}

fn remove_buffer_view(heap: &mut Heap, buffer: ObjectId, view: ObjectId) {
    if heap.kind_of(buffer) != ObjectKind::ArrayBuffer {
        return;
    }
    let payload = heap.header(buffer).payload as u32;
    heap.external.unlink_view(payload, view);
}

fn free_owned_resources(heap: &mut Heap, id: ObjectId, header: &ObjHeader) {
    if let Some(elements) = header.elements {
        heap.elements.free(elements);
    }
    if let Some(dict) = heap.dict_of(header) {
        heap.dicts.free_raw(dict.raw());
    } else if let Some(overflow) = heap.overflow_of(header) {
        heap.overflows.free_raw(overflow.raw());
    }
    if header.flags & crate::heap::FLAG_TRACE != 0
        && let Some(slot) = heap.stack_trace_objects.remove(&id)
    {
        heap.stack_traces.free_raw(slot);
    }
    let index = payload_index(header);
    match header.kind {
        ObjectKind::ArrayBuffer => {
            heap.array_buffers.free_raw(index);
        }
        ObjectKind::TypedArray => {
            heap.typed_arrays.free_raw(index);
        }
        ObjectKind::Map => {
            heap.maps.free_raw(index);
        }
        ObjectKind::Set => {
            heap.sets.free_raw(index);
        }
        ObjectKind::WeakMap => {
            heap.weak_maps.free_raw(index);
        }
        ObjectKind::WeakSet => {
            heap.weak_sets.free_raw(index);
        }
        ObjectKind::WeakRef => {
            heap.weak_refs.free_raw(index);
        }
        ObjectKind::FinalizationRegistry => {
            heap.finalization_registries.free_raw(index);
        }
        ObjectKind::Proxy => {
            heap.proxies.free_raw(index);
        }
        ObjectKind::RegExp => {
            heap.regexps.free_raw(index);
        }
        ObjectKind::Promise => {
            heap.promises.free_raw(index);
        }
        ObjectKind::NativeFn if header.flags & FLAG_EXOTIC != 0 => {
            heap.native_slots.free_raw(index);
        }
        ObjectKind::Generator => {
            heap.generators.free_raw(index);
        }
        ObjectKind::Arguments => {
            heap.arguments.free_raw(index);
        }
        ObjectKind::Ordinary if header.flags & FLAG_EXOTIC != 0 => {
            heap.stack_traces.free_raw(index);
        }
        _ => {}
    }
}

fn sweep_strings(heap: &mut Heap, marks: &Marks) -> usize {
    let doomed: Vec<StringId> = heap
        .strings
        .iter_dynamic()
        .filter(|(id, _)| !marks.strings.test(id.0 - (StringId::FIRST_DYNAMIC - 1)))
        .map(|(id, _)| id)
        .collect();
    for id in &doomed {
        heap.strings.free_dynamic(*id);
    }
    doomed.len()
}

impl Heap {
    /// Exports strong edges from `external_roots` that no heap root already marks.
    pub fn export_gray_graph(&self, external_roots: &[ObjectId]) -> GrayGraphSnapshot {
        let mut strong = BitSet::new(self.cells.len());
        let mut roots: Vec<Value> = self.roots.values().to_vec();
        roots.extend_from_slice(&self.keep_during_job);
        mark_gray_roots(self, &mut strong, &roots);
        let mut builder = GrayBuilder::new();
        for &pin in external_roots {
            if !self.is_live(pin) || strong.test(pin.raw()) {
                continue;
            }
            let start = builder.intern(pin);
            builder.gray_pins.push((u64::from(pin.raw()), start));
            builder.drain(self, &strong);
        }
        builder.finish()
    }

    /// Queues one cleanup job for `registry` when it holds collected targets.
    /// The queue is weak: a collection drops registries that died before their job ran.
    pub(crate) fn queue_finalization_cleanup(&mut self, registry: ObjectId) {
        let index = payload_index(&self.header(registry));
        let Some(mut data) = self.finalization_registries.get_raw_mut(index) else {
            return;
        };
        if data.queued || data.ready.is_empty() {
            return;
        }
        data.queued = true;
        self.pending_finalizations
            .push(Value::from_object(registry));
    }
}

fn mark_gray_roots(heap: &Heap, marks: &mut BitSet, roots: &[Value]) {
    let mut stack: Vec<ObjectId> = Vec::new();
    for &value in roots {
        if let Some(id) = value.as_object() {
            stack.push(id);
        }
    }
    while let Some(id) = stack.pop() {
        if !marks.set(id.raw()) {
            continue;
        }
        heap.visit_strong_values(id, &mut |child| {
            if let Some(object) = child.as_object() {
                stack.push(object);
            }
        });
    }
}

struct GrayBuilder {
    index: HashMap<u32, usize, FxBuildHasher>,
    nodes: Vec<ObjectId>,
    edges: Vec<Vec<usize>>,
    owned: Vec<Vec<u64>>,
    stack: Vec<usize>,
    gray_pins: Vec<(u64, usize)>,
}

impl GrayBuilder {
    fn new() -> Self {
        Self {
            index: HashMap::with_hasher(FxBuildHasher),
            nodes: Vec::new(),
            edges: Vec::new(),
            owned: Vec::new(),
            stack: Vec::new(),
            gray_pins: Vec::new(),
        }
    }

    fn intern(&mut self, id: ObjectId) -> usize {
        if let Some(&existing) = self.index.get(&id.raw()) {
            return existing;
        }
        let node = self.nodes.len();
        self.index.insert(id.raw(), node);
        self.nodes.push(id);
        self.edges.push(Vec::new());
        self.owned.push(Vec::new());
        self.stack.push(node);
        node
    }

    fn drain(&mut self, heap: &Heap, strong: &BitSet) {
        while let Some(node) = self.stack.pop() {
            let id = self.nodes[node];
            let header = heap.header(id);
            if header.kind == ObjectKind::Host {
                self.owned[node].push(u64::from(header.host_handle().raw()));
            }
            let mut children: Vec<ObjectId> = Vec::new();
            heap.visit_strong_values(id, &mut |value| {
                if let Some(object) = value.as_object() {
                    children.push(object);
                }
            });
            for child in children {
                if strong.test(child.raw()) || !heap.is_live(child) {
                    continue;
                }
                let child_node = self.intern(child);
                self.edges[node].push(child_node);
            }
        }
    }

    fn finish(mut self) -> GrayGraphSnapshot {
        for edges in &mut self.edges {
            edges.sort_unstable();
            edges.dedup();
        }
        for owned in &mut self.owned {
            owned.sort_unstable();
            owned.dedup();
        }
        GrayGraphSnapshot {
            gray_pins: self.gray_pins,
            edges: self.edges,
            owned: self.owned,
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod regression_tests {
    use super::{RootScope, collect};
    use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass, WeakMapData};
    use crate::host::NoopHostHooks;
    use crate::value::Value;

    #[test]
    fn weak_map_dead_key_does_not_alias_recycled_object() {
        let mut heap = Heap::new();
        let mut hooks = NoopHostHooks;
        let (map, key) = {
            let mut scope = RootScope::new(&mut heap);
            let key = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(key);
            let value = scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(value);
            let raw = scope.heap_mut().weak_maps.alloc_raw(WeakMapData {
                entries: [(Value::from_object(key), Value::from_object(value))]
                    .into_iter()
                    .collect(),
            });
            let mut header = ObjHeader::new(ObjectKind::WeakMap);
            header.payload = u64::from(raw);
            let map = scope.heap_mut().alloc_object(SlabClass::Class0, header);
            scope.root_obj(map);
            (map, key)
        };
        collect(&mut heap, &[Value::from_object(map)], &mut hooks);
        let raw = heap.header(map).payload as u32;
        assert!(!heap.is_live(key));
        let entries = heap
            .weak_maps
            .get_raw(raw)
            .map_or(0, |data| data.entries.len());
        assert_eq!(entries, 0);
        let recycled = {
            let mut scope = RootScope::new(&mut heap);
            scope.root_obj(map);
            scope
                .heap_mut()
                .alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary))
        };
        let aliased = heap
            .weak_maps
            .get_raw(raw)
            .is_some_and(|data| data.entries.contains_key(&Value::from_object(recycled)));
        assert!(!aliased);
    }
}
