// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the linear memory is made of when it is largest.

use core::cell::{Cell, RefCell};
use core::fmt::Write as _;

use super::Vm;
use crate::compiler::bytecode::SourceText;
use rustc_hash::FxHashSet;
use std::sync::Arc;

/// The largest block that has grown, which can have moved to another place for that. `reserved` is
/// what the allocator keeps for it beyond the new size, or zero.
#[derive(Clone, Copy, Debug, Default)]
pub struct Block {
    pub old: usize,
    pub new: usize,
    pub reserved: usize,
    pub moved: bool,
}

/// What only the allocator knows. `fixed` lies below its heap, `live` is what it has handed out,
/// and `block` starts over with every note while `largest` stays.
#[derive(Clone, Copy, Debug, Default)]
pub struct Gauges {
    pub wasm: usize,
    pub fixed: usize,
    pub live: usize,
    pub slab_pages: usize,
    pub slab_live: usize,
    pub slab_free: usize,
    pub slab_unused_chunk: usize,
    pub slab_active_pages: usize,
    pub top_size: usize,
    pub top_gap: usize,
    pub hi_span: usize,
    pub top_at_end: bool,
    pub block: Block,
    pub largest: Block,
}

/// Reads the gauges. With `true` it also starts over with the largest block.
/// The allocator is in the crate of the embedder, so it has to hand this in.
pub type Probe = fn(bool) -> Gauges;

pub(crate) type Parts = Vec<(&'static str, usize)>;

pub(crate) struct HeapParts {
    pub(crate) parts: Parts,
    pub(crate) extra: String,
    pub(crate) caches: (usize, usize, usize, usize),
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AstPart {
    pub(crate) len: usize,
    pub(crate) cap: usize,
    pub(crate) bytes: usize,
}

pub(crate) const AST_NAMES: [&str; 25] = [
    "exprs",
    "expr_list",
    "stmts",
    "stmt_list",
    "pats",
    "pat_list",
    "functions",
    "classes",
    "class_elem_list",
    "props",
    "prop_list",
    "module_items",
    "module_item_list",
    "declarator_list",
    "case_list",
    "template_list",
    "array_elem_list",
    "const_arrays",
    "pat_prop_list",
    "import_spec_list",
    "export_spec_list",
    "import_attr_list",
    "name_list",
    "strs",
    "utf16",
];

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AstStats {
    pub(crate) lists: [AstPart; 25],
    pub(crate) total_bytes: usize,
}

impl AstStats {
    fn add(&mut self, other: &AstStats) {
        self.total_bytes += other.total_bytes;
        for (dst, src) in self.lists.iter_mut().zip(other.lists) {
            dst.len += src.len;
            dst.cap += src.cap;
            dst.bytes += src.bytes;
        }
    }

    fn line(&self) -> String {
        let mut line = format!("NAMES\tAST\ttotal_B={}", self.total_bytes);
        for (name, part) in AST_NAMES.iter().zip(self.lists) {
            let _ = write!(line, " {name}={}/{}/{}", part.len, part.cap, part.bytes);
        }
        line
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LazyStats {
    pub(crate) entries_live: usize,
    pub(crate) entries_cap: usize,
    pub(crate) entries_vec_b: usize,
    pub(crate) entries_box_b: usize,
    pub(crate) plan_pairs_b: usize,
    pub(crate) plan_descs_b: usize,
    pub(crate) privates_b: usize,
    pub(crate) snapshots_n: usize,
    pub(crate) snapshots_b: usize,
    pub(crate) scripts_live: usize,
    pub(crate) scripts_cap: usize,
    pub(crate) scripts_vec_b: usize,
    pub(crate) meta_b: usize,
    pub(crate) total_bytes: usize,
}

impl LazyStats {
    fn line(&self) -> String {
        format!(
            "NAMES\tOBJ_LAZY\tentries_live={} entries_cap={} entries_vec_b={} entries_box_b={} plan_pairs_b={} plan_descs_b={} privates_b={} snapshots_n={} snapshots_b={} scripts_live={} scripts_cap={} scripts_vec_b={} meta_b={} total_B={}",
            self.entries_live,
            self.entries_cap,
            self.entries_vec_b,
            self.entries_box_b,
            self.plan_pairs_b,
            self.plan_descs_b,
            self.privates_b,
            self.snapshots_n,
            self.snapshots_b,
            self.scripts_live,
            self.scripts_cap,
            self.scripts_vec_b,
            self.meta_b,
            self.total_bytes
        )
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ShapeStats {
    pub(crate) shapes_len: usize,
    pub(crate) shapes_cap: usize,
    pub(crate) shapes_b: usize,
    pub(crate) names_len: usize,
    pub(crate) names_cap: usize,
    pub(crate) names_vec_b: usize,
    pub(crate) names_inner_b: usize,
    pub(crate) symbols_len: usize,
    pub(crate) symbols_cap: usize,
    pub(crate) symbols_b: usize,
    pub(crate) trans_tables_count: usize,
    pub(crate) trans_tables_b: usize,
    pub(crate) lookups_count: usize,
    pub(crate) lookups_b: usize,
    pub(crate) total_bytes: usize,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct StringStats {
    pub(crate) slots_cap: usize,
    pub(crate) slots_len: usize,
    pub(crate) live: usize,
    pub(crate) free_slots: usize,
    pub(crate) slots_cap_b: usize,
    pub(crate) slots_free_b: usize,
    pub(crate) meta_b: usize,
    pub(crate) lit_b: usize,
    pub(crate) ascii_inline_n: usize,
    pub(crate) ascii_inline_units: usize,
    pub(crate) ascii_heap_n: usize,
    pub(crate) ascii_heap_units: usize,
    pub(crate) ascii_heap_b: usize,
    pub(crate) latin1_n: usize,
    pub(crate) latin1_units: usize,
    pub(crate) latin1_b: usize,
    pub(crate) utf16_n: usize,
    pub(crate) utf16_units: usize,
    pub(crate) utf16_b: usize,
    pub(crate) slice_gc_n: usize,
    pub(crate) slice_gc_units: usize,
    pub(crate) slice_shared_n: usize,
    pub(crate) slice_shared_units: usize,
    pub(crate) slice_buf_n: usize,
    pub(crate) slice_buf_units: usize,
    pub(crate) slice_wide_n: usize,
    pub(crate) slice_wide_units: usize,
    pub(crate) wide_n: usize,
    pub(crate) wide_narrow_b: usize,
    pub(crate) wide_wide_b: usize,
    pub(crate) wide_index_b: usize,
    pub(crate) wide_vec_b: usize,
    pub(crate) rope_n: usize,
    pub(crate) rope_units: usize,
    pub(crate) chunk512k_n: usize,
    pub(crate) chunk512k_b: usize,
    pub(crate) shared_slots_n: usize,
    pub(crate) shared_slots_cap_b: usize,
    pub(crate) buffers_n: usize,
    pub(crate) buffers_len: usize,
    pub(crate) buffers_cap: usize,
    pub(crate) buffers_vec_b: usize,
    pub(crate) total_bytes: usize,
}

thread_local! {
    static PROBE: Cell<Option<Probe>> = const { Cell::new(None) };
    static INPUT: Cell<usize> = const { Cell::new(0) };
    static EVAL_TEXT: Cell<usize> = const { Cell::new(0) };
    static AST_BYTES: Cell<usize> = const { Cell::new(0) };
    static AST_STATS: RefCell<Vec<AstStats>> = const { RefCell::new(Vec::new()) };
    static NOTE: RefCell<Option<(Gauges, Parts, String)>> = const { RefCell::new(None) };
    static HELD_SOURCES: RefCell<Vec<(usize, usize)>> = const { RefCell::new(Vec::new()) };
}

pub fn install(probe: Probe) {
    PROBE.set(Some(probe));
}

enum HeldKind {
    Input(usize),
    Text(usize),
    SourceText,
    Ast(usize),
}

/// Memory of a compilation or of a running `eval` that no list of the engine knows: the copy of the
/// text and the syntax tree. It counts until this is dropped.
pub(crate) struct Held {
    kind: HeldKind,
}

impl Held {
    pub(crate) fn input(bytes: usize) -> Self {
        INPUT.set(INPUT.get() + bytes);
        Self {
            kind: HeldKind::Input(bytes),
        }
    }

    pub(crate) fn text(bytes: usize) -> Self {
        EVAL_TEXT.set(EVAL_TEXT.get() + bytes);
        Self {
            kind: HeldKind::Text(bytes),
        }
    }

    pub(crate) fn source_text(text: &SourceText) -> Self {
        let addr = Arc::as_ptr(text).cast::<u8>().addr();
        let bytes = text.len() + size_of::<Box<str>>() + 2 * size_of::<usize>();
        HELD_SOURCES.with_borrow_mut(|stack| stack.push((addr, bytes)));
        Self {
            kind: HeldKind::SourceText,
        }
    }

    pub(crate) fn ast(program: &crate::parser::ast::Program) -> Self {
        let stats = program.arena.memory_parts();
        let bytes = stats.total_bytes;
        AST_BYTES.set(AST_BYTES.get() + bytes);
        AST_STATS.with_borrow_mut(|stats_stack| stats_stack.push(stats));
        Self {
            kind: HeldKind::Ast(bytes),
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        match self.kind {
            HeldKind::Input(bytes) => INPUT.set(INPUT.get().saturating_sub(bytes)),
            HeldKind::Text(bytes) => EVAL_TEXT.set(EVAL_TEXT.get().saturating_sub(bytes)),
            HeldKind::SourceText => {
                HELD_SOURCES.with_borrow_mut(|stack| {
                    stack.pop();
                });
            }
            HeldKind::Ast(bytes) => {
                AST_BYTES.set(AST_BYTES.get().saturating_sub(bytes));
                AST_STATS.with_borrow_mut(|stats_stack| {
                    stats_stack.pop();
                });
            }
        }
    }
}

pub(crate) fn list<T>(items: &Vec<T>) -> usize {
    items.capacity() * size_of::<T>()
}

/// The table behind a map of hashbrown, which has a power of two of places and one more byte for
/// each. Up to an eighth of the places stay empty.
pub(crate) fn table(capacity: usize, entry: usize) -> usize {
    let places = match capacity {
        0 => return 0,
        1..8 => capacity + 1,
        _ => (capacity * 8).div_ceil(7),
    };
    places.next_power_of_two() * (entry + 1)
}

/// Texts that several chunks share count once. The realm is a copy of the snapshot and shares them
/// with it too.
#[derive(Default)]
pub(crate) struct Texts {
    seen: FxHashSet<usize>,
    pub(crate) bytes: usize,
    pub(crate) detailed: bool,
}

impl Texts {
    pub(crate) fn add_raw(&mut self, addr: usize, bytes: usize) {
        if self.seen.insert(addr) {
            self.bytes += bytes;
        }
    }

    pub(crate) fn add_arc_str(&mut self, text: &Arc<str>) {
        self.add_raw(
            Arc::as_ptr(text).cast::<u8>().addr(),
            text.len() + 2 * size_of::<usize>(),
        );
    }

    pub(crate) fn add_source(&mut self, text: &SourceText) {
        self.add_raw(
            Arc::as_ptr(text).cast::<u8>().addr(),
            text.len() + size_of::<Box<str>>() + 2 * size_of::<usize>(),
        );
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Part {
    pub(crate) used: usize,
    pub(crate) reserved: usize,
    pub(crate) count: usize,
    pub(crate) allocs: usize,
}

impl Part {
    pub(crate) fn add(&mut self, used: usize, reserved: usize, count: usize, allocs: usize) {
        self.used += used;
        self.reserved += reserved;
        self.count += count;
        self.allocs += allocs;
    }

    pub(crate) fn add_vec<T>(&mut self, items: &Vec<T>) {
        let size = size_of::<T>();
        self.add(
            items.len() * size,
            items.capacity() * size,
            items.len(),
            usize::from(items.capacity() > 0),
        );
    }

    pub(crate) fn add_slice<T>(&mut self, items: &[T]) {
        let bytes = size_of_val(items);
        self.add(bytes, bytes, items.len(), usize::from(!items.is_empty()));
    }
}

#[derive(Clone, Copy, Default)]
struct Hist {
    used: usize,
    reserved: usize,
    count: usize,
}

#[derive(Default)]
pub(crate) struct CodeStats {
    pub(crate) chunk_table: Part,
    pub(crate) free: Part,
    pub(crate) recent: Part,
    pub(crate) pending_text: Part,
    pub(crate) renewed: Part,
    pub(crate) held: Part,
    pub(crate) unwanted: Part,
    pub(crate) bodies: Part,
    pub(crate) cold: Part,
    pub(crate) const_arrays: Part,
    pub(crate) swapped: Part,
    pub(crate) words: Part,
    pub(crate) consts: Part,
    pub(crate) switches: Part,
    pub(crate) ics: Part,
    pub(crate) ic_atoms: Part,
    pub(crate) pics: Part,
    pub(crate) atoms: Part,
    pub(crate) upvalues: Part,
    pub(crate) handlers: Part,
    pub(crate) children: Part,
    pub(crate) spans: Part,
    pub(crate) strings: Part,
    pub(crate) counted_texts: Part,
    pub(crate) chunks: usize,
    pub(crate) stubs: usize,
    pub(crate) run: usize,
    pub(crate) unrun: usize,
    pub(crate) evicted: usize,
    pub(crate) freed: usize,
    pub(crate) unrun_code: usize,
    pub(crate) ic_words: usize,
    pub(crate) wide_words: usize,
    hist: [Hist; 7],
    strings_seen: FxHashSet<usize>,
}

impl CodeStats {
    pub(crate) fn add_url(&mut self, text: &Arc<str>) {
        if self
            .strings_seen
            .insert(Arc::as_ptr(text).cast::<u8>().addr())
        {
            let bytes = text.len() + 2 * size_of::<usize>();
            self.strings.add(bytes, bytes, 1, 1);
        }
    }

    pub(crate) fn add_source(&mut self, text: &SourceText) {
        if self
            .strings_seen
            .insert(Arc::as_ptr(text).cast::<u8>().addr())
        {
            let bytes = text.len() + size_of::<Box<str>>() + 2 * size_of::<usize>();
            self.strings.add(bytes, bytes, 1, 1);
        }
    }

    pub(crate) fn add_function(&mut self, words: usize, used: usize, reserved: usize) {
        let bucket = match words {
            0..=8 => 0,
            9..=16 => 1,
            17..=32 => 2,
            33..=64 => 3,
            65..=128 => 4,
            129..=256 => 5,
            _ => 6,
        };
        let hist = &mut self.hist[bucket];
        hist.used += used;
        hist.reserved += reserved;
        hist.count += 1;
    }
}

fn kib(bytes: usize) -> f64 {
    bytes as f64 / 1024.0
}

fn show_part(line: &mut String, name: &str, part: Part) {
    let _ = write!(
        line,
        " {name}={:.1}/{:.1}/{}/{}",
        kib(part.used),
        kib(part.reserved),
        part.count,
        part.allocs
    );
}

impl CodeStats {
    fn line(&self) -> String {
        let mut line = String::from("NAMES\tCODE");
        show_part(&mut line, "chunk_table", self.chunk_table);
        show_part(&mut line, "free", self.free);
        show_part(&mut line, "recent", self.recent);
        show_part(&mut line, "pending_text", self.pending_text);
        show_part(&mut line, "renewed", self.renewed);
        show_part(&mut line, "held", self.held);
        show_part(&mut line, "unwanted", self.unwanted);
        show_part(&mut line, "bodies", self.bodies);
        show_part(&mut line, "cold", self.cold);
        show_part(&mut line, "const_arrays", self.const_arrays);
        show_part(&mut line, "swapped", self.swapped);
        show_part(&mut line, "words", self.words);
        show_part(&mut line, "consts", self.consts);
        show_part(&mut line, "switches", self.switches);
        show_part(&mut line, "ics", self.ics);
        show_part(&mut line, "ic_atoms", self.ic_atoms);
        show_part(&mut line, "pics", self.pics);
        show_part(&mut line, "atoms", self.atoms);
        show_part(&mut line, "upvalues", self.upvalues);
        show_part(&mut line, "handlers", self.handlers);
        show_part(&mut line, "children", self.children);
        show_part(&mut line, "spans", self.spans);
        show_part(&mut line, "strings", self.strings);
        show_part(&mut line, "counted_texts", self.counted_texts);
        let _ = write!(
            line,
            " chunks={} stubs={} run={} unrun={} evicted={} freed={} unrun_code={:.1} ic_words={} wide_words={}",
            self.chunks,
            self.stubs,
            self.run,
            self.unrun,
            self.evicted,
            self.freed,
            kib(self.unrun_code),
            self.ic_words,
            self.wide_words
        );
        let names = [
            "h0_8", "h9_16", "h17_32", "h33_64", "h65_128", "h129_256", "hmore",
        ];
        for (name, hist) in names.iter().zip(self.hist) {
            let _ = write!(
                line,
                " {name}={:.1}/{:.1}/{}",
                kib(hist.used),
                kib(hist.reserved),
                hist.count
            );
        }
        if let Some(pos) = line.find(' ') {
            line.replace_range(pos..pos + 1, "\t");
        }
        line
    }
}

fn append_line(extra: &mut String, line: &str) {
    if line.is_empty() {
        return;
    }
    if !extra.is_empty() {
        extra.push('\n');
    }
    extra.push_str(line);
}

impl Vm {
    /// Keeps the parts of the memory if it is larger than at the last note. Just before a
    /// collection the heap is as full as it gets, and no operation is halfway through.
    pub(crate) fn note_memory(&self) {
        self.note_memory_with_store(&self.lazy_store);
    }

    pub(crate) fn note_memory_with_store(
        &self,
        lazy_store: &crate::compiler::lazy_store::LazyStore,
    ) {
        let Some(probe) = PROBE.get().filter(|_| !self.installing_builtins) else {
            return;
        };
        let now = probe(false);
        let last = NOTE.with_borrow(|note| note.as_ref().map(|(at, _, _)| (at.wasm, at.live)));
        if last.is_some_and(|(wasm, live)| now.wasm <= wasm && now.live <= live + live / 64) {
            return;
        }
        let (parts, extra) = self.memory_parts(lazy_store);
        NOTE.set(Some((now, parts, extra)));
        probe(true);
    }

    fn memory_parts(&self, lazy_store: &crate::compiler::lazy_store::LazyStore) -> (Parts, String) {
        let mut texts = Texts {
            detailed: true,
            ..Default::default()
        };
        let (mut parts, mut extra) = self.own_parts(&mut texts, lazy_store, true);
        let ast_stats = AST_STATS.with_borrow(|stats| {
            if stats.is_empty() {
                None
            } else {
                let mut total = AstStats::default();
                for stat in stats {
                    total.add(stat);
                }
                Some(total)
            }
        });
        if let Some(ast) = ast_stats {
            append_line(&mut extra, &ast.line());
        }
        let obj = crate::heap::accounting::obj_probe::format_obj_parts(self);
        append_line(&mut extra, &obj);
        texts.detailed = false;
        let mut snapshot = 0usize;
        for vm in crate::realm::snapshot_vms() {
            let (copy, _) = vm.own_parts(&mut texts, &vm.lazy_store, false);
            snapshot += copy.iter().map(|(_, bytes)| *bytes).sum::<usize>();
        }
        HELD_SOURCES.with_borrow(|held| {
            for &(addr, bytes) in held {
                texts.add_raw(addr, bytes);
            }
        });
        parts.extend([("snapshot", snapshot), ("text", texts.bytes)]);
        let input = INPUT.get() + EVAL_TEXT.get();
        let ast = AST_BYTES.get();
        parts.extend([("input", input), ("ast", ast)]);
        (parts, extra)
    }

    fn own_parts(
        &self,
        texts: &mut Texts,
        lazy_store: &crate::compiler::lazy_store::LazyStore,
        include_thread_locals: bool,
    ) -> (Parts, String) {
        let heap = self.heap.memory_parts(texts);
        let mut parts = heap.parts;
        let mut extra = heap.extra;
        let code = {
            let cell = RefCell::new(&mut *texts);
            self.chunks
                .memory_bytes(&mut |u| cell.borrow_mut().add_arc_str(u), &mut |s| {
                    cell.borrow_mut().add_source(s)
                })
        };
        let lazy_stats = lazy_store.memory_parts(&mut |s| texts.add_source(s));
        let lazy = lazy_stats.total_bytes;
        let stack = list(&self.regs)
            + list(&self.frames)
            + list(&self.cold_frames)
            + list(&self.handle_stack)
            + list(&self.iterators);
        let globals = list(&self.globals)
            + table(
                self.global_index.capacity(),
                size_of::<(crate::atom::Atom, u32)>(),
            )
            + table(
                self.hidden_globals.capacity(),
                size_of::<(crate::atom::Atom, crate::value::Value)>(),
            )
            + table(
                self.live_globals.capacity(),
                size_of::<(crate::atom::Atom, (crate::atom::Atom, crate::atom::Atom))>(),
            )
            + list(&self.natives)
            + list(&self.native_objects)
            + list(&self.open_upvals)
            + list(&self.open_for_slot)
            + table(
                self.kept_targets.capacity(),
                size_of::<crate::value::Value>(),
            )
            + self
                .active_replace
                .as_deref()
                .map_or(0, crate::vm::call::ActiveReplace::memory_bytes)
            + self.microtasks.capacity() * size_of::<crate::builtins::promise::Job>()
            + self.host_microtasks.capacity() * size_of::<crate::builtins::promise::Job>()
            + self.bigint_scratch.capacity_bytes()
            + usize::from(self.active_sort.is_some())
                * size_of::<crate::builtins::sort::machine::ActiveSort>();
        #[cfg(feature = "intl")]
        let globals = globals + list(&self.shared_natives);
        let (literal_sites, key_strings, short_cache, view_cache) = heap.caches;
        let call_cache = self.call_cache.memory_bytes();
        let proto_parts = self.proto_cache.memory_parts();
        let proto_cache: usize = proto_parts.iter().sum();
        let name_lists = self.name_lists.memory_bytes();
        let source_tables = {
            let cell = RefCell::new(&mut *texts);
            self.source_tables
                .memory_bytes(&mut |u| cell.borrow_mut().add_arc_str(u), &mut |s| {
                    cell.borrow_mut().add_source(s)
                })
        };
        let global_cache = self.global_cache.memory_bytes();
        let private_names = self.private_names.memory_bytes();
        let constructor_shapes = self.constructor_shapes.memory_bytes();
        let (pattern_cache, valid_literals, match_scratch) = if include_thread_locals {
            (
                crate::builtins::regexp::pattern_cache_bytes(),
                crate::builtins::regexp_cache::valid_literals_bytes(),
                crate::builtins::regexp_cache::match_scratch_bytes(),
            )
        } else {
            (0, 0, 0)
        };
        let parsed_literals = if include_thread_locals {
            crate::builtins::regexp_cache::parsed_literals_bytes()
        } else {
            0
        };
        let caches = call_cache
            + proto_cache
            + name_lists
            + literal_sites
            + key_strings
            + short_cache
            + view_cache
            + source_tables
            + global_cache
            + private_names
            + constructor_shapes
            + pattern_cache
            + valid_literals
            + match_scratch
            + parsed_literals;
        parts.extend([
            ("code", code),
            ("lazy", lazy),
            ("atoms", self.atoms.memory_bytes()),
            ("stack", stack),
            ("globals", globals),
            ("caches", caches),
        ]);
        if texts.detailed {
            let mut stats = CodeStats::default();
            self.chunks.code_parts(&mut stats);
            append_line(&mut extra, &stats.line());
            if lazy_stats.total_bytes > 0 {
                append_line(&mut extra, &lazy_stats.line());
            }
            let caches_line = format!(
                "NAMES\tCACHES\tcall={} proto_entries={} proto_accessors={} proto_additions={} proto_places={} proto_getters={} proto_typed_lengths={} name_lists={} literal_sites={} key_strings={} short_cache={} view_cache={} source_tables={} global_cache={} private_names={} constructor_shapes={} pattern_cache={} valid_literals={} match_scratch={} parsed_literals={} total={}",
                call_cache,
                proto_parts[0],
                proto_parts[1],
                proto_parts[2],
                proto_parts[3],
                proto_parts[4],
                proto_parts[5],
                name_lists,
                literal_sites,
                key_strings,
                short_cache,
                view_cache,
                source_tables,
                global_cache,
                private_names,
                constructor_shapes,
                pattern_cache,
                valid_literals,
                match_scratch,
                parsed_literals,
                caches
            );
            append_line(&mut extra, &caches_line);
        }
        (parts, extra)
    }
}

fn mib(bytes: usize) -> f64 {
    bytes as f64 / 1_048_576.0
}

fn show_block(line: &mut String, name: &str, block: Block) {
    let Block {
        old,
        new,
        reserved,
        moved,
    } = block;
    let how = if moved { "moved" } else { "grown" };
    let (old, new, reserved) = (mib(old), mib(new), mib(reserved));
    let _ = write!(line, " {name}={old:.2}>{new:.2}/{reserved:.2},{how}");
}

/// One line for the last note. The parts, `other`, `free`, `fixed` and `late` add up to `wasm`,
/// which is the memory now, and what follows the bar is contained in them.
pub fn report() -> String {
    let Some(probe) = PROBE.get() else {
        return String::new();
    };
    let now = probe(false);
    let Some((at, parts, extra)) = NOTE.take() else {
        return String::new();
    };
    let known: usize = parts.iter().map(|(_, bytes)| bytes).sum();
    let mut line = format!(
        "NAMES\tPARTS\twasm={:.2} fixed={:.2}",
        mib(now.wasm),
        mib(at.fixed)
    );
    for (name, bytes) in &parts {
        let _ = write!(line, " {name}={:.2}", mib(*bytes));
    }
    let other = mib(at.live) - mib(known);
    let free = mib(at.wasm.saturating_sub(at.fixed)) - mib(at.live);
    let late = mib(now.wasm.saturating_sub(at.wasm));
    let _ = write!(line, " other={other:.2} free={free:.2} late={late:.2}");
    let talc_free = at.wasm.saturating_sub(at.fixed).saturating_sub(
        at.slab_pages
            .saturating_add(at.live.saturating_sub(at.slab_live)),
    );
    let _ = write!(
        line,
        " | slabfree={:.2} slablive={:.2} slabpages={:.2} talcfree={:.2} topsize={:.2} topgap={:.2} hispan={:.2} topend={}",
        mib(at.slab_free),
        mib(at.slab_live),
        mib(at.slab_pages),
        mib(talc_free),
        mib(at.top_size),
        mib(at.top_gap),
        mib(at.hi_span),
        at.top_at_end
    );
    show_block(&mut line, "block", at.block);
    show_block(&mut line, "largest", now.largest);
    let other_b = at.live as isize - known as isize;
    let free_b = at.wasm as isize - at.fixed as isize - at.live as isize;
    let late_b = now.wasm as isize - at.wasm as isize;
    let alloc = format!(
        "NAMES\tALLOC\twasm_B={} fixed_B={} live_B={} known_B={} other_B={} free_B={} late_B={} slab_pages_B={} slab_live_B={} slab_free_B={} slab_unused_chunk_B={} slab_active_pages={} talc_free_B={} top_size_B={} top_gap_B={} hi_span_B={} top_at_end={}",
        now.wasm,
        at.fixed,
        at.live,
        known,
        other_b,
        free_b,
        late_b,
        at.slab_pages,
        at.slab_live,
        at.slab_free,
        at.slab_unused_chunk,
        at.slab_active_pages,
        talc_free,
        at.top_size,
        at.top_gap,
        at.hi_span,
        at.top_at_end
    );
    line.push('\n');
    line.push_str(&alloc);
    if !extra.is_empty() {
        line.push('\n');
        line.push_str(&extra);
    }
    line
}
