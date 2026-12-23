// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Writes the file that holds the functions of a script or a module.

use rustc_hash::FxHashMap;

use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::{
    Checkpoint, ChunkArena, ChunkBody, ChunkFlags, ExceptionHandler, InlineCache, Opcode,
    SpanTable, UpvalueDesc, decode_op,
};
use crate::error::{JsError, Span};
use crate::heap::Heap;
use crate::value::{ChunkId, SymbolId, TAG_BIGINT, TAG_STRING, Value};
use crate::vm::Vm;

use super::format::{
    BUILD, CACHE_PLACE, CONST_LITERAL, Counts, Header, LITERAL_BIGINT, LITERAL_LATIN1,
    LITERAL_UTF16, LITERAL_WORDS, NAME_INDEX, NAME_LITERAL, NAME_PRIVATE, NO_NAME, RECORD_EAGER,
    RECORD_WORDS, Record, Source,
};
use super::module::Module;

/// Functions up to this many words are loaded with their parent.
const EAGER_WORDS: usize = 3;

#[derive(Clone, Copy, Default)]
pub struct WriteOptions<'a> {
    /// Accept proposal syntax. A VM only takes files written with its own setting.
    pub proposals: bool,
    /// Leaves out the functions whose source span this rejects, for example those that did not
    /// run. Calling one of them makes a page compile the whole script.
    pub only: Option<&'a dyn Fn(Span) -> bool>,
}

/// Compiles a script or a module completely and writes the file that holds its functions. Equal
/// input gives equal bytes. A source that does not compile has no file.
pub fn write(source: &Source<'_>, options: WriteOptions<'_>) -> Result<Vec<u8>, JsError> {
    // A VM of its own, which never runs the code.
    let mut vm = Vm::new();
    vm.proposals = options.proposals;
    let (module, roots) = compile_without_deferring(&mut vm, source)?;
    let mut first_child = roots.len() as u32;
    let mut writer = Writer::new(&mut vm.atoms, &vm.heap);
    if let Some(module) = &module {
        writer.module(module);
    }
    let first_function = roots.len();
    for (index, id) in breadth_first(&vm.chunks, roots).into_iter().enumerate() {
        let body = body_of(&vm.chunks, id);
        // The roots always run, and short functions have no stub.
        let always = index < first_function || is_short(body);
        let wanted = always || options.only.is_none_or(|only| only(body.source_span));
        writer.function(body, first_child, wanted);
        first_child += body.child_chunks.len() as u32;
    }
    Ok(writer.finish(source, options.proposals))
}

/// The only place where the writer parses and compiles. Pages defer functions, but a file needs
/// all of them. So deferring has to be off here, in the parser as well as in the compiler.
fn compile_without_deferring(
    vm: &mut Vm,
    source: &Source<'_>,
) -> Result<(Option<Module>, Vec<ChunkId>), JsError> {
    vm.lazy_enabled = false;
    let compiled = if source.module {
        let (module, chunks) = Module::compile(vm, source.text)?;
        (Some(module), vec![chunks.link, chunks.body])
    } else {
        let (text, proposals) = (source.text, vm.proposals);
        let program =
            crate::parser::parse_script_with_proposals(text, &mut vm.atoms, false, proposals)?;
        let (heap, atoms, chunks) = (&mut vm.heap, &mut vm.atoms, &mut vm.chunks);
        let root = crate::compiler::compile_script(&program, heap, atoms, chunks, false)?;
        (None, vec![root])
    };
    assert!(
        !has_deferred(vm),
        "a function was deferred, see `compile_without_deferring`"
    );
    Ok(compiled)
}

/// Whether a function still waits for its first call. In a file, its stub would name an entry in
/// the store of another VM.
pub(super) fn has_deferred(vm: &Vm) -> bool {
    let mut chunks = (1..=vm.chunks.len() as u32).filter_map(core::num::NonZeroU32::new);
    let is_stub = |id| {
        let first = body_of(&vm.chunks, ChunkId::new(id)).code.first();
        first.is_some_and(|&word| decode_op(word) == Opcode::CompileLazy)
    };
    !vm.lazy_store.entries.is_empty() || chunks.any(is_stub)
}

/// Orders all chunks so that siblings are neighbors.
fn breadth_first(chunks: &ChunkArena, roots: Vec<ChunkId>) -> Vec<ChunkId> {
    let mut order = roots;
    let mut next = 0;
    while let Some(&id) = order.get(next) {
        next += 1;
        order.extend(&body_of(chunks, id).child_chunks);
    }
    assert_eq!(order.len(), chunks.len(), "each chunk has one parent");
    order
}

fn body_of(chunks: &ChunkArena, id: ChunkId) -> &ChunkBody {
    let chunk = chunks.get(id).and_then(|chunk| chunk.as_resident());
    chunk.expect("the compiler returned this chunk")
}

/// The implicit constructor of a derived class has to be among these, because calls recognize it
/// by its code.
fn is_short(body: &ChunkBody) -> bool {
    body.code.len() <= EAGER_WORDS && body.child_chunks.is_empty()
}

/// The name of a cache that no code has used, and whether it is for an object literal.
fn unused_cache(ic: &InlineCache) -> (Atom, bool) {
    let InlineCache {
        atom,
        shape,
        slot_or_pic,
        aux,
    } = *ic;
    let new = InlineCache::new(atom);
    let literal = slot_or_pic == u32::MAX;
    assert_eq!((shape, aux), (new.shape, new.aux), "a cache was used");
    assert!(
        literal || slot_or_pic == new.slot_or_pic,
        "a cache was used"
    );
    (atom, literal)
}

pub(super) struct Writer<'a> {
    pub(super) atoms: &'a mut AtomTable,
    heap: &'a Heap,
    records: Vec<u32>,
    upvalues: Vec<u32>,
    names: Vec<u32>,
    name_bytes: Vec<u8>,
    name_of: FxHashMap<Atom, u32>,
    literals: Vec<u32>,
    literal_bytes: Vec<u8>,
    literal_of: FxHashMap<(u32, Vec<u8>), u32>,
    code: Vec<u32>,
    data: Vec<u32>,
    spans: Vec<u8>,
    pub(super) module: Vec<u32>,
}

impl<'a> Writer<'a> {
    fn new(atoms: &'a mut AtomTable, heap: &'a Heap) -> Self {
        Self {
            atoms,
            heap,
            records: Vec::new(),
            upvalues: Vec::new(),
            names: Vec::new(),
            name_bytes: Vec::new(),
            name_of: FxHashMap::default(),
            literals: Vec::new(),
            literal_bytes: Vec::new(),
            literal_of: FxHashMap::default(),
            code: Vec::new(),
            data: Vec::new(),
            spans: Vec::new(),
            module: Vec::new(),
        }
    }

    /// Names every field of `ChunkBody`, so that a new one cannot be forgotten here.
    fn function(&mut self, body: &ChunkBody, first_child: u32, with_body: bool) {
        let ChunkBody {
            name,
            inferred_name,
            flags,
            param_count,
            length,
            max_regs,
            code,
            consts,
            atoms,
            ics,
            pics,
            upvalues,
            handlers,
            child_chunks,
            spans,
            source_span,
            text_span,
            body_start,
            expected_slots,
            ctor_samples,
        } = body;
        assert!(pics.is_empty() && !flags.has(ChunkFlags::HAS_RUN));
        assert_eq!(spans.len(), code.len());
        let SpanTable {
            words: _,
            origin,
            runs,
            index,
        } = spans;
        let mut record = Record {
            name: self.name(*name),
            inferred_name: self.name(*inferred_name),
            flags: flags.0,
            param_count: *param_count,
            length: *length,
            max_regs: *max_regs,
            bits: 0,
            expected_slots: *expected_slots,
            ctor_samples: *ctor_samples,
            code_at: self.code.len() as u32,
            code_len: 0,
            data_at: self.data.len() as u32,
            consts: consts.len() as u32,
            atoms: atoms.len() as u32,
            ics: ics.len() as u32,
            handlers: handlers.len() as u32,
            upvalues_at: self.upvalues.len() as u32,
            upvalues: upvalues.len() as u32,
            first_child,
            children: child_chunks.len() as u32,
            source_span: *source_span,
            text_span: *text_span,
            body_start: *body_start,
            spans_at: self.spans.len() as u32,
            span_bytes: runs.len() as u32,
            span_origin: *origin,
            checkpoints: index.len() as u32,
        };
        self.upvalues.extend(upvalues.iter().map(|upvalue| {
            let UpvalueDesc { is_local, index } = *upvalue;
            u32::from(index) | u32::from(is_local) << 16
        }));
        if with_body {
            record.code_len = code.len() as u32;
            self.code.extend(code);
            self.data(consts, atoms, ics, handlers);
            let index = index
                .iter()
                .map(|&Checkpoint { word, byte, start }| [word, byte, start]);
            self.data.extend(index.flatten());
            self.spans.extend_from_slice(runs);
        }
        if is_short(body) {
            record.bits |= RECORD_EAGER;
        }
        self.records.extend(record.to_words());
    }

    fn data(
        &mut self,
        consts: &[Value],
        atoms: &[Atom],
        ics: &[InlineCache],
        handlers: &[ExceptionHandler],
    ) {
        for &value in consts {
            let bits = self.constant(value);
            self.data.extend([bits as u32, (bits >> 32) as u32]);
        }
        for &atom in atoms {
            let name = self.name(atom);
            self.data.push(name);
        }
        for ic in ics {
            let (atom, literal) = unused_cache(ic);
            let word = match ic.private_place() {
                Some(place) => {
                    assert!(place & CACHE_PLACE == 0 && !literal, "too many variables");
                    CACHE_PLACE | place
                }
                None if literal => {
                    let name = self.name(atom);
                    assert!(name & NAME_PRIVATE == 0, "a literal has no private names");
                    NAME_LITERAL | name
                }
                None => self.name(atom),
            };
            self.data.push(word);
        }
        for handler in handlers {
            let ExceptionHandler {
                try_start,
                try_end,
                handler_pc,
                catch_reg,
                is_finally,
            } = *handler;
            let catch = u32::from(catch_reg) | u32::from(is_finally) << 8;
            self.data.extend([try_start, try_end, handler_pc, catch]);
        }
    }

    /// Adds a name without a text for an atom that stands for something else.
    pub(super) fn placeholder(&mut self, atom: Atom) {
        self.name_of.insert(atom, self.names.len() as u32);
        self.names.push(self.name_bytes.len() as u32);
    }

    pub(super) fn name(&mut self, atom: Atom) -> u32 {
        if atom.is_invalid() {
            return NO_NAME;
        }
        let (text_atom, private) = match crate::vm::private_raw_atom(atom) {
            Some(raw) => (raw, NAME_PRIVATE),
            None => (atom, 0),
        };
        let next = self.names.len() as u32;
        let index = *self.name_of.entry(text_atom).or_insert(next);
        if index == next {
            assert!(index < NAME_INDEX, "too many names");
            let text = self.atoms.resolve(text_atom);
            self.names.push(self.name_bytes.len() as u32);
            self.name_bytes
                .extend_from_slice(text.expect("a name").as_bytes());
        }
        index | private
    }

    fn constant(&mut self, value: Value) -> u64 {
        if let Some(id) = value.as_string() {
            if id.is_static() {
                return value.to_bits();
            }
            let units = self.heap.string_code_units(id);
            let index = if units.iter().all(|&unit| unit <= 0xFF) {
                let bytes = units.iter().map(|&unit| unit as u8).collect();
                self.literal(LITERAL_LATIN1, units.len(), bytes)
            } else {
                let bytes = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
                self.literal(LITERAL_UTF16, units.len(), bytes)
            };
            return TAG_STRING | CONST_LITERAL | u64::from(index);
        }
        if let Some(id) = value.as_bigint() {
            let number = self.heap.bigint(id).expect("a bigint of the compiler");
            let bytes = number.to_signed_bytes_le();
            let index = self.literal(LITERAL_BIGINT, bytes.len(), bytes);
            return TAG_BIGINT | CONST_LITERAL | u64::from(index);
        }
        let shared = value.as_symbol().is_none_or(SymbolId::is_well_known);
        assert!(shared && !value.is_object(), "a constant of one page");
        value.to_bits()
    }

    /// A string that many functions use is in the file once.
    fn literal(&mut self, kind: u32, units: usize, bytes: Vec<u8>) -> u32 {
        let next = self.literal_of.len() as u32;
        let start = self.literal_bytes.len() as u32;
        match self.literal_of.entry((kind, bytes)) {
            std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                self.literals.extend([start, kind | (units as u32) << 2]);
                self.literal_bytes.extend_from_slice(&entry.key().1);
                *entry.insert(next)
            }
        }
    }

    fn finish(mut self, source: &Source<'_>, proposals: bool) -> Vec<u8> {
        let counts = Counts {
            source_len: source.text.len() as u32,
            functions: (self.records.len() / RECORD_WORDS) as u32,
            upvalues: self.upvalues.len() as u32,
            names: self.names.len() as u32,
            name_bytes: self.name_bytes.len() as u32,
            literals: (self.literals.len() / LITERAL_WORDS) as u32,
            literal_bytes: self.literal_bytes.len() as u32,
            code_words: self.code.len() as u32,
            data_words: self.data.len() as u32,
            span_bytes: self.spans.len() as u32,
            module_words: self.module.len() as u32,
        };
        let header = Header {
            proposals,
            build: BUILD,
            source: source.hash,
            counts,
        };
        self.names.push(counts.name_bytes);
        let words = [
            &header.to_words(),
            &self.records,
            &self.upvalues,
            &self.names,
            &self.literals,
            &self.module,
            &self.code,
            &self.data,
        ];
        let words = words.into_iter().flatten();
        let mut out: Vec<u8> = words.flat_map(|word| word.to_le_bytes()).collect();
        out.extend_from_slice(&self.name_bytes);
        out.extend_from_slice(&self.literal_bytes);
        out.extend_from_slice(&self.spans);
        out
    }
}
