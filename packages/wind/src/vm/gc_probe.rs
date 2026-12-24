// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Temporary non-destructive probe for compile pressure and collection timelines.
//! It measures reclaimable code and heap bytes before compilation without GC side effects.

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;

use rustc_hash::{FxHashMap, FxHashSet};

use super::Vm;
use crate::heap::bits::BitSet;
use crate::heap::{Edges, Heap, ObjectKind, Trace, payload_index};
use crate::value::{ChunkId, ObjectId, StringId, SymbolId, UpvalId, Value};

const MIN_PROBE_BYTES: usize = 40 * 1024;
const MAX_COMPILE_PROBES: usize = 32;
const MAX_GC_LOGS: usize = 300;

/// Allocator gauges captured by the benchmark host for probe lines.
/// Returns `(alloc_live, alloc_peak, wasm_bytes)`; zeros until installed.
pub type AllocProbe = fn() -> (usize, usize, usize);

thread_local! {
    static ALLOC_PROBE: Cell<Option<AllocProbe>> = const { Cell::new(None) };
    static SITE: Cell<&'static str> = const { Cell::new("") };
    static LOG: RefCell<ProbeLog> = RefCell::new(ProbeLog::default());
}

#[derive(Default)]
struct ProbeLog {
    next_seq: u64,
    compiles: Vec<CompileEntry>,
    gcs: Vec<GcEntry>,
    compiles_ge64k: usize,
    compiles_ge40k: usize,
    gc_full: usize,
    gc_young: usize,
    gc_pre_full: usize,
}

struct CompileEntry {
    seq: u64,
    source_bytes: usize,
    live: usize,
    owned: usize,
    code: usize,
    gc_at: usize,
    full_at: usize,
    compile_after: usize,
    wants_full: bool,
    would_free: usize,
    would_free_code: usize,
    would_free_heap: usize,
    action: &'static str,
    alloc_live: usize,
    alloc_peak: usize,
    wasm: usize,
}

struct GcEntry {
    seq: u64,
    site: &'static str,
    full: bool,
    live_before: usize,
    live_after: usize,
    freed: usize,
    code_before: usize,
    code_after: usize,
    gc_at_before: usize,
    gc_at_after: usize,
    full_at_before: usize,
    full_at_after: usize,
    compile_after: usize,
    chunks_freed: usize,
    alloc_live: usize,
    alloc_peak: usize,
    wasm: usize,
}

/// Installs the allocator gauge callback used by compile and GC probe lines.
/// The probe reports `(alloc_live, alloc_peak, wasm_bytes)` at each capture.
pub fn install_alloc_probe(probe: AllocProbe) {
    ALLOC_PROBE.with(|slot| slot.set(Some(probe)));
}

fn read_alloc() -> (usize, usize, usize) {
    ALLOC_PROBE.with(|slot| slot.get().map_or((0, 0, 0), |probe| probe()))
}

fn next_seq(log: &mut ProbeLog) -> u64 {
    let seq = log.next_seq;
    log.next_seq += 1;
    seq
}

/// Restores the previous collection site when its collection returns.
/// Keeping the site in a guard covers early returns without extra branches.
pub(super) struct SiteGuard(&'static str);

impl SiteGuard {
    pub(super) fn enter(site: &'static str) -> Self {
        let previous = SITE.with(|cell| cell.replace(site));
        Self(previous)
    }
}

impl Drop for SiteGuard {
    fn drop(&mut self) {
        SITE.with(|cell| cell.set(self.0));
    }
}

/// Pre-collection heap and allocator state captured before a collection runs.
/// Its finish method records the matching GC line and updates summary counters.
pub(super) struct GcBefore {
    seq: u64,
    site: &'static str,
    full: bool,
    live_before: usize,
    code_before: usize,
    gc_at_before: usize,
    full_at_before: usize,
    alloc_live: usize,
    alloc_peak: usize,
    wasm: usize,
}

impl GcBefore {
    pub(super) fn capture(vm: &Vm, full: bool) -> Self {
        let seq = LOG.with(|log| {
            let mut log = log.borrow_mut();
            next_seq(&mut log)
        });
        let (alloc_live, alloc_peak, wasm) = read_alloc();
        Self {
            seq,
            site: SITE.with(|cell| cell.get()),
            full,
            live_before: vm.heap.live_bytes(),
            code_before: vm.chunks.page_bytes(),
            gc_at_before: vm.heap.gc_threshold(),
            full_at_before: vm.heap.full_gc_threshold(),
            alloc_live,
            alloc_peak,
            wasm,
        }
    }

    pub(super) fn finish(self, vm: &Vm, chunks_freed: usize) {
        let live_after = vm.heap.live_bytes();
        let entry = GcEntry {
            seq: self.seq,
            site: self.site,
            full: self.full,
            live_before: self.live_before,
            live_after,
            freed: self.live_before.saturating_sub(live_after),
            code_before: self.code_before,
            code_after: vm.chunks.page_bytes(),
            gc_at_before: self.gc_at_before,
            gc_at_after: vm.heap.gc_threshold(),
            full_at_before: self.full_at_before,
            full_at_after: vm.heap.full_gc_threshold(),
            compile_after: vm.heap.compile_after(),
            chunks_freed,
            alloc_live: self.alloc_live,
            alloc_peak: self.alloc_peak,
            wasm: self.wasm,
        };
        LOG.with(|log| {
            let mut log = log.borrow_mut();
            if self.full {
                log.gc_full += 1;
                if self.site == "pre_full" {
                    log.gc_pre_full += 1;
                }
            } else {
                log.gc_young += 1;
            }
            if log.gcs.len() < MAX_GC_LOGS {
                log.gcs.push(entry);
            }
        });
    }
}

pub(super) fn update_last_compile_after(compile_after: usize) {
    LOG.with(|log| {
        let mut log = log.borrow_mut();
        if let Some(last) = log.gcs.last_mut() {
            last.compile_after = compile_after;
        }
    });
}

pub(super) fn note_compile(vm: &Vm, source_bytes: usize, action: &'static str) {
    let seq = LOG.with(|log| {
        let mut log = log.borrow_mut();
        if source_bytes >= 64 * 1024 {
            log.compiles_ge64k += 1;
        }
        if source_bytes >= MIN_PROBE_BYTES {
            log.compiles_ge40k += 1;
        }
        if source_bytes < MIN_PROBE_BYTES || log.compiles.len() >= MAX_COMPILE_PROBES {
            return None;
        }
        Some(next_seq(&mut log))
    });
    let Some(seq) = seq else {
        return;
    };
    let (alloc_live, alloc_peak, wasm) = read_alloc();
    let live = vm.heap.live_bytes();
    let owned = live.saturating_sub(vm.heap.external.bytes());
    let code = vm.chunks.page_bytes();
    let gc_at = vm.heap.gc_threshold();
    let full_at = vm.heap.full_gc_threshold();
    let compile_after = vm.heap.compile_after();
    let wants_full = vm.heap.wants_full_collection();
    let (live_after, live_code) = dry_run_full_mark(vm);
    let would_free = live.saturating_sub(live_after);
    let would_free_code = code.saturating_sub(live_code);
    let would_free_heap = would_free.saturating_sub(would_free_code);
    let entry = CompileEntry {
        seq,
        source_bytes,
        live,
        owned,
        code,
        gc_at,
        full_at,
        compile_after,
        wants_full,
        would_free,
        would_free_code,
        would_free_heap,
        action,
        alloc_live,
        alloc_peak,
        wasm,
    };
    LOG.with(|log| {
        let mut log = log.borrow_mut();
        if log.compiles.len() < MAX_COMPILE_PROBES {
            log.compiles.push(entry);
        }
    });
}

fn waiting_key(key: Value) -> Value {
    key.as_object().map_or(key, Value::from_object)
}

fn dry_run_full_mark(vm: &Vm) -> (usize, usize) {
    let heap = &vm.heap;
    let mut dry = DryMark {
        vm,
        objects: BitSet::with_len(heap.cells.len()),
        strings: BitSet::with_len(heap.strings.dynamic.slots_len() as usize),
        symbols: BitSet::with_len(heap.symbols.slots_len() as usize),
        bigints: BitSet::with_len(heap.bigints.slots_len() as usize),
        upvalues: BitSet::with_len(heap.upvalues.slots_len() as usize),
        closures: BitSet::with_len(heap.closures.slots_len() as usize),
        code_live: BitSet::with_len(vm.chunks.len()),
        code_named: BitSet::with_len(vm.chunks.len()),
        values: Vec::new(),
        upvalues_q: Vec::new(),
        code_queue: Vec::new(),
        weak_maps: Vec::new(),
        maps_read: 0,
        waiting: FxHashMap::default(),
        live_heap: 0,
        live_code_body: 0,
        live_texts: FxHashSet::default(),
    };
    dry.seed_roots();
    dry.run_to_fixpoint();
    dry.add_named_texts();
    let live_texts: usize = dry.live_texts.iter().map(|&(_, len)| len).sum();
    let live_code = dry.live_code_body + live_texts;
    let live_heap = dry.live_heap + vm.heap.shapes.held_bytes();
    (live_heap + live_code, live_code)
}

struct DryMark<'a> {
    vm: &'a Vm,
    objects: BitSet,
    strings: BitSet,
    symbols: BitSet,
    bigints: BitSet,
    upvalues: BitSet,
    closures: BitSet,
    code_live: BitSet,
    code_named: BitSet,
    values: Vec<Value>,
    upvalues_q: Vec<UpvalId>,
    code_queue: Vec<ChunkId>,
    weak_maps: Vec<u32>,
    maps_read: usize,
    waiting: FxHashMap<Value, Vec<Value>>,
    live_heap: usize,
    live_code_body: usize,
    live_texts: FxHashSet<(usize, usize)>,
}

impl Edges for DryMark<'_> {
    fn value(&mut self, value: Value) {
        if value.is_gc_managed() {
            self.values.push(value);
        }
    }

    fn upvalue(&mut self, id: UpvalId) {
        self.upvalues_q.push(id);
    }

    fn weak(&mut self, _target: Value) {}

    fn code(&mut self, id: ChunkId) {
        if self.code_live.insert(id.index() as u32) {
            self.code_queue.push(id);
        }
    }

    fn code_name(&mut self, id: ChunkId) {
        self.code_named.insert(id.index() as u32);
    }
}

impl<'a> DryMark<'a> {
    fn seed_roots(&mut self) {
        let vm = self.vm;
        vm.visit_data_roots(&mut |value| self.value(value));
        for &value in vm.heap.roots.values() {
            self.value(value);
        }
        for &value in &vm.heap.keep_during_job {
            self.value(value);
        }
        for frame in &vm.frames {
            self.code(frame.chunk);
        }
        if let Some(parked) = vm.parked_gen {
            self.code(parked.frame.chunk);
        }
        let stays = vm.chunks.builtins().chain(vm.chunks.held().iter().copied());
        stays.for_each(|id| self.code(id));
        for (raw, cell) in vm.heap.upvalues.iter_live() {
            if cell.open
                && let Some(id) = UpvalId::from_raw(raw)
            {
                self.upvalue(id);
            }
        }
        for (raw, sym) in vm.heap.symbols.iter_live() {
            let id = SymbolId(raw + SymbolId::WELL_KNOWN_COUNT - 1);
            if sym.pinned || vm.heap.shapes.names_symbol(id) {
                self.value(Value::from_symbol(id));
            }
        }
    }

    fn run_to_fixpoint(&mut self) {
        loop {
            self.drain_code();
            self.drain_values();
            self.drain_weak_maps();
            if self.code_queue.is_empty()
                && self.values.is_empty()
                && self.upvalues_q.is_empty()
                && self.maps_read == self.weak_maps.len()
            {
                break;
            }
        }
    }

    fn drain_code(&mut self) {
        while let Some(id) = self.code_queue.pop() {
            let vm = self.vm;
            let Some(chunk) = vm.chunks.get(id) else {
                continue;
            };
            if !vm.chunks.is_builtin(id) {
                self.live_code_body += chunk.bytes();
                if let Some((arc, _)) = &chunk.text {
                    self.live_texts.insert((arc.as_ptr() as usize, arc.len()));
                }
            }
            self.values.extend_from_slice(chunk.constants());
            chunk.parts().for_each(|part| self.code(part));
        }
    }

    fn drain_values(&mut self) {
        loop {
            while let Some(value) = self.values.pop() {
                self.mark_value(value);
            }
            let Some(id) = self.upvalues_q.pop() else {
                return;
            };
            self.mark_upvalue(id);
        }
    }

    fn drain_weak_maps(&mut self) {
        while self.maps_read < self.weak_maps.len() {
            let raw = self.weak_maps[self.maps_read];
            self.maps_read += 1;
            let vm = self.vm;
            let heap = &vm.heap;
            let Some(data) = heap.weak_maps.get_raw(raw) else {
                continue;
            };
            for (&key, &val) in &data.entries {
                if self.is_marked(key) {
                    self.value(val);
                } else {
                    let entry = waiting_key(key);
                    self.waiting.entry(entry).or_default().push(val);
                }
            }
        }
    }

    fn mark_value(&mut self, value: Value) {
        if let Some(id) = value.as_object() {
            self.mark_object(id, value);
        } else if let Some(id) = value.as_string() {
            self.mark_string(id);
        } else if let Some(id) = value.as_bigint() {
            self.mark_bigint(id.raw());
        } else if let Some(id) = value.as_symbol() {
            self.mark_symbol(id, value);
        }
    }

    fn mark_object(&mut self, id: ObjectId, value: Value) {
        let vm = self.vm;
        let heap = &vm.heap;
        if !heap.is_live(id) || !self.objects.insert(id.raw()) {
            return;
        }
        let header = heap.header(id);
        self.live_heap += heap.object_owned_bytes(id, &header);
        let payload = payload_index(&header);
        if header.kind == ObjectKind::Closure && payload != 0 && self.closures.insert(payload) {
            self.live_heap += heap.closures.slot_held_bytes(payload);
        }
        if header.kind == ObjectKind::WeakMap {
            self.weak_maps.push(payload);
        }
        self.wake(value);
        heap.trace_object(id, &header, self);
    }

    fn mark_string(&mut self, id: StringId) {
        if !id.is_gc_managed() {
            return;
        }
        let raw = id.0 - (StringId::FIRST_DYNAMIC - 1);
        let vm = self.vm;
        let heap = &vm.heap;
        if !self.strings.insert(raw) {
            return;
        }
        let Some(text) = heap.strings.dynamic.get_raw(raw) else {
            return;
        };
        self.live_heap += heap.strings.dynamic.slot_held_bytes(raw);
        text.trace(self);
    }

    fn mark_bigint(&mut self, raw: u32) {
        let vm = self.vm;
        if self.bigints.insert(raw) {
            self.live_heap += vm.heap.bigints.slot_held_bytes(raw);
        }
    }

    fn mark_symbol(&mut self, id: SymbolId, value: Value) {
        let vm = self.vm;
        let heap = &vm.heap;
        let Some(raw) = Heap::symbol_slot(id) else {
            return;
        };
        if !self.symbols.insert(raw) {
            return;
        }
        let Some(sym) = heap.symbols.get_raw(raw) else {
            return;
        };
        self.live_heap += heap.symbols.slot_held_bytes(raw);
        sym.trace(self);
        self.wake(value);
    }

    fn mark_upvalue(&mut self, id: UpvalId) {
        let vm = self.vm;
        let heap = &vm.heap;
        if !self.upvalues.insert(id.raw()) {
            return;
        }
        let Some(cell) = heap.upvalues.get_raw(id.raw()) else {
            return;
        };
        self.live_heap += heap.upvalues.slot_held_bytes(id.raw());
        cell.trace(self);
    }

    fn wake(&mut self, key: Value) {
        let key = waiting_key(key);
        if let Some(waiters) = self.waiting.remove(&key) {
            self.values.extend(waiters);
        }
    }

    fn is_marked(&self, value: Value) -> bool {
        if let Some(id) = value.as_object() {
            return self.objects.contains(id.raw());
        }
        if let Some(id) = value.as_string() {
            if !id.is_gc_managed() {
                return true;
            }
            let raw = id.0 - (StringId::FIRST_DYNAMIC - 1);
            return self.strings.contains(raw);
        }
        if let Some(id) = value.as_symbol() {
            return Heap::symbol_slot(id).is_none_or(|raw| self.symbols.contains(raw));
        }
        value
            .as_bigint()
            .is_none_or(|id| self.bigints.contains(id.raw()))
    }

    fn add_named_texts(&mut self) {
        let vm = self.vm;
        for raw in 0..vm.chunks.len() as u32 {
            if !self.code_named.contains(raw) || self.code_live.contains(raw) {
                continue;
            }
            let id = ChunkId::from_index(raw as usize);
            if vm.chunks.is_builtin(id) {
                continue;
            }
            let Some(chunk) = vm.chunks.get(id) else {
                continue;
            };
            if let Some((arc, _)) = &chunk.text {
                self.live_texts.insert((arc.as_ptr() as usize, arc.len()));
            }
        }
    }
}

fn format_compile(e: &CompileEntry) -> String {
    let mut line = String::new();
    let _ = write!(
        line,
        "NAMES\tCOMPILE\t{}\tsrc={}\tlive={}\towned={}",
        e.seq, e.source_bytes, e.live, e.owned
    );
    let _ = write!(
        line,
        "\tcode={}\tgc_at={}\tfull_at={}\tcompile_after={}\twants_full={}",
        e.code,
        e.gc_at,
        e.full_at,
        e.compile_after,
        usize::from(e.wants_full)
    );
    let _ = write!(
        line,
        "\twould_free={}\twould_free_code={}\twould_free_heap={}\taction={}",
        e.would_free, e.would_free_code, e.would_free_heap, e.action
    );
    let _ = write!(
        line,
        "\talloc_live={}\talloc_peak={}\twasm={}",
        e.alloc_live, e.alloc_peak, e.wasm
    );
    line
}

fn format_gc(e: &GcEntry) -> String {
    let mut line = String::new();
    let _ = write!(
        line,
        "NAMES\tGC\t{}\tsite={}\tfull={}\tbefore={}\tafter={}\tfreed={}",
        e.seq,
        e.site,
        usize::from(e.full),
        e.live_before,
        e.live_after,
        e.freed
    );
    let _ = write!(
        line,
        "\tcode={}>{}\tgc_at={}>{}\tfull_at={}>{}\tcompile_after={}",
        e.code_before,
        e.code_after,
        e.gc_at_before,
        e.gc_at_after,
        e.full_at_before,
        e.full_at_after,
        e.compile_after
    );
    let _ = write!(
        line,
        "\tchunks={}\talloc_live={}\talloc_peak={}\twasm={}",
        e.chunks_freed, e.alloc_live, e.alloc_peak, e.wasm
    );
    line
}

fn format_summary(
    n64: usize,
    n40: usize,
    nf: usize,
    ny: usize,
    np: usize,
    peak: usize,
    wasm: usize,
) -> String {
    let mut line = String::new();
    let _ = write!(
        line,
        "NAMES\tSUMMARY\tcompiles_ge64k={n64}\tcompiles_ge40k={n40}\tgc_full={nf}"
    );
    let _ = write!(
        line,
        "\tgc_young={ny}\tgc_pre_full={np}\talloc_peak={peak}\twasm={wasm}"
    );
    line
}

/// Returns all probe lines in event order followed by the summary line.
/// Lines are tab-separated and carry no trailing newline.
pub fn report() -> String {
    let (entries, (n64, n40, nf, ny, np)) = LOG.with(|log| {
        let log = log.borrow();
        let mut entries = Vec::with_capacity(log.compiles.len() + log.gcs.len());
        for e in &log.compiles {
            entries.push((e.seq, format_compile(e)));
        }
        for e in &log.gcs {
            entries.push((e.seq, format_gc(e)));
        }
        entries.sort_by_key(|(seq, _)| *seq);
        let counts = (
            log.compiles_ge64k,
            log.compiles_ge40k,
            log.gc_full,
            log.gc_young,
            log.gc_pre_full,
        );
        (entries, counts)
    });
    let (_, peak, wasm) = read_alloc();
    let mut lines: Vec<String> = entries.into_iter().map(|(_, line)| line).collect();
    lines.push(format_summary(n64, n40, nf, ny, np, peak, wasm));
    lines.join("\n")
}
