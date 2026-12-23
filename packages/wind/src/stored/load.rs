// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Copies stored functions into a VM. Opening a script makes stubs for its top level, and the
//! first call of a stub loads the function and makes stubs for the ones in it. Collections free
//! chunks and use their numbers again, so nothing in here remembers one: a stub names its script
//! and function, and a loaded function has all it needs.

use std::sync::Arc;

use num_bigint::BigInt;
use smallvec::SmallVec;

use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::{
    Checkpoint, ChunkArena, ChunkBody, ChunkFlags, ExceptionHandler, InlineCache, Opcode,
    SpanTable, UpvalueDesc, decode_bx, encode_abx,
};
use crate::compiler::bytecode::source_text::{MAX_LONE_SOURCE_BYTES, is_function_text};
use crate::compiler::private_atom;
use crate::error::{ErrorKind, JsError, Span};
use crate::heap::Heap;
use crate::value::{ChunkId, Value};
use crate::vm::Vm;

use super::carrier::StoredFile;
use super::format::{
    BUILD, CACHE_PLACE, CHECKPOINT_WORDS, CONST_LITERAL, HANDLER_WORDS, HEADER_WORDS, Header,
    LITERAL_BIGINT, LITERAL_LATIN1, LITERAL_WORDS, Layout, NAME_INDEX, NAME_LITERAL, NAME_PRIVATE,
    NO_NAME, RECORD_EAGER, RECORD_WORDS, Record, Source,
};
use super::write::{WriteOptions, write};

/// Operand of a `CompileLazy` that stands for a stored function. The other operand is the script,
/// and the payload is the number of the function.
const STORED: u8 = 1;

/// Why a file does not fit a script and a VM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It is not a stored script.
    Format,
    /// Another build of the engine wrote it, or this build has no name.
    Build,
    /// It belongs to another source text, or to a module instead of a script.
    Source,
    /// It was written with other options.
    Options,
    /// It is not as long as its header says.
    Length,
}

/// What a VM did with stored scripts so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoredCounts {
    pub scripts: u32,
    /// Functions copied out of files, with the top levels.
    pub functions: u32,
    /// Scripts compiled after all, for a function that was not in the file.
    pub compiled: u32,
}

/// One stored script of a page.
#[derive(Clone, Debug)]
pub(super) struct Script {
    file: StoredFile,
    layout: Layout,
    text: Arc<str>,
    /// Where each name starts, and one more for the end. These four tables are copied as a whole,
    /// because one `memory.init` for each name and string was the largest cost of loading.
    name_starts: Vec<u32>,
    name_text: String,
    literal_places: Vec<u32>,
    literal_bytes: Vec<u8>,
    /// The atom of each name that was needed so far. `visit_atoms` keeps them alive.
    names: Vec<Atom>,
    /// The bindings of a module, each with whether it is a `var`.
    pub(super) bindings: Vec<(Atom, bool)>,
    /// How many names at the start of the file linking has filled in.
    linked: usize,
}

/// The stored scripts of one VM.
#[derive(Clone, Debug, Default)]
pub(crate) struct StoredScripts {
    /// `None` is a free place, which no stub names.
    scripts: Vec<Option<Script>>,
    counts: StoredCounts,
    /// Sends every script and module through a file, for tests.
    pub(super) round_trip: bool,
}

impl StoredScripts {
    pub(super) fn script(&self, id: u32) -> Option<&Script> {
        self.scripts.get(id as usize)?.as_ref()
    }

    pub(super) fn script_mut(&mut self, id: u32) -> Option<&mut Script> {
        self.scripts.get_mut(id as usize)?.as_mut()
    }

    /// Visits the names that functions can still ask for.
    pub(crate) fn visit_atoms(&self, visit: impl FnMut(Atom)) {
        let names = self.scripts.iter().flatten();
        let names = names.flat_map(|script| script.names.iter().copied());
        names.filter(|name| !name.is_invalid()).for_each(visit);
    }

    /// Drops the scripts without a stub: all their functions are loaded, or a collection has
    /// freed the others. Another script can take the place then. Returns whether there was one.
    pub(crate) fn drop_unused(&mut self, chunks: &mut ChunkArena) -> bool {
        if self.scripts.is_empty() {
            return false;
        }
        let mut used = vec![false; self.scripts.len()];
        for body in chunks.resident_mut() {
            if let Some((script, _)) = stub_place(body) {
                used[script as usize] = true;
            }
        }
        let mut dropped = false;
        for (place, _) in used.into_iter().enumerate().filter(|(_, used)| !used) {
            dropped |= self.drop_script(place, chunks);
        }
        dropped
    }

    fn drop_script(&mut self, place: usize, chunks: &mut ChunkArena) -> bool {
        let Some(Script { text, .. }) = self.scripts[place].take() else {
            return false;
        };
        chunks.drop_text(text);
        true
    }

    #[cfg(test)]
    pub(super) fn places(&self) -> usize {
        self.scripts.iter().flatten().count()
    }

    /// The place for another script, or `None` if a stub has no room for its number.
    fn free_place(&self) -> Option<usize> {
        let free = self.scripts.iter().position(Option::is_none);
        let place = free.unwrap_or(self.scripts.len());
        (place <= usize::from(u16::MAX)).then_some(place)
    }
}

impl Script {
    pub(super) fn open(file: StoredFile, text: Arc<str>) -> Option<Self> {
        let header = Header::from_words(&file.read(0, HEADER_WORDS))?;
        let counts = header.counts;
        let layout = Layout::new(&counts);
        let name_text = file.read(layout.name_bytes, counts.name_bytes as usize);
        Some(Self {
            name_starts: file.read(layout.names, counts.names as usize + 1),
            name_text: String::from_utf8(name_text).ok()?,
            literal_places: file.read(layout.literals, counts.literals as usize * LITERAL_WORDS),
            literal_bytes: file.read(layout.literal_bytes, counts.literal_bytes as usize),
            names: vec![Atom::INVALID; counts.names as usize],
            bindings: Vec::new(),
            linked: 0,
            file,
            layout,
            text,
        })
    }

    fn records(&self, first: u32, count: u32) -> Vec<Record> {
        let at = self.layout.records + first as usize * RECORD_WORDS * 4;
        let words = self.file.read(at, count as usize * RECORD_WORDS);
        let (records, _) = words.as_chunks();
        records.iter().map(Record::from_words).collect()
    }

    pub(super) fn module_words(&self) -> Vec<u32> {
        let len = self.layout.code - self.layout.module;
        self.file.read(self.layout.module, len / 4)
    }

    /// Fills in the names of the placeholders.
    pub(super) fn link(&mut self, names: &[Atom]) {
        self.linked = names.len();
        self.names[..names.len()].copy_from_slice(names);
    }

    pub(super) fn text(&self, name: u32) -> &str {
        let index = name as usize;
        &self.name_text[self.name_starts[index] as usize..self.name_starts[index + 1] as usize]
    }

    pub(super) fn atom(&mut self, name: u32, atoms: &mut AtomTable) -> Atom {
        if name == NO_NAME {
            return Atom::INVALID;
        }
        let index = (name & NAME_INDEX) as usize;
        if self.names[index].is_invalid() {
            self.names[index] = atoms.intern(self.text(index as u32));
        }
        let atom = self.names[index];
        if name & NAME_PRIVATE == 0 {
            atom
        } else {
            private_atom(atom)
        }
    }

    /// Equal strings are shared and have their hash, as if the compiler had made them. The table
    /// of a `switch` depends on these hashes, which are the same in every page.
    fn literal(&self, index: usize, heap: &mut Heap) -> Value {
        let place = &self.literal_places[index * LITERAL_WORDS..];
        let (start, kind, units) = (place[0] as usize, place[1] & 3, (place[1] >> 2) as usize);
        let bytes = &self.literal_bytes[start..];
        if kind == LITERAL_BIGINT {
            let number = BigInt::from_signed_bytes_le(&bytes[..units]);
            return Value::from_bigint(heap.alloc_bigint(number));
        }
        let units: SmallVec<[u16; 64]> = if kind == LITERAL_LATIN1 {
            bytes[..units].iter().map(|&byte| u16::from(byte)).collect()
        } else {
            let pairs = bytes[..units * 2].chunks_exact(2);
            pairs.map(|p| u16::from_le_bytes([p[0], p[1]])).collect()
        };
        Value::from_string(heap.strings.literal(&units))
    }

    fn cache(&mut self, word: u32, atoms: &mut AtomTable) -> InlineCache {
        match word & CACHE_PLACE {
            CACHE_PLACE if word != NO_NAME => InlineCache::private(word & !CACHE_PLACE),
            NAME_LITERAL => InlineCache {
                slot_or_pic: u32::MAX,
                ..InlineCache::new(self.atom(word & !NAME_LITERAL, atoms))
            },
            _ => InlineCache::new(self.atom(word, atoms)),
        }
    }

    /// Copies a function into `body`, which already has what a stub has. Only its children are
    /// missing then. Nothing in here collects garbage.
    fn fill(
        &mut self,
        record: &Record,
        body: &mut ChunkBody,
        atoms: &mut AtomTable,
        heap: &mut Heap,
    ) {
        let file = self.file.clone();
        let mut at = self.layout.code + record.code_at as usize * 4;
        // A private copy, because the engine may rewrite instructions for one page.
        body.code = file.read(at, record.code_len as usize);
        at = self.layout.data + record.data_at as usize * 4;
        body.consts = file.read(at, record.consts as usize);
        for value in &mut body.consts {
            let bits = value.to_bits();
            if (value.is_string() || value.is_bigint()) && bits & CONST_LITERAL != 0 {
                *value = self.literal(bits as u32 as usize, heap);
            }
        }
        at += record.consts as usize * 8;
        body.atoms = file.read(at, record.atoms as usize);
        for atom in &mut body.atoms {
            *atom = self.atom(atom.0, atoms);
        }
        at += record.atoms as usize * 4;
        // These have more than a file says, or a layout that is up to the compiler.
        let handlers = record.handlers as usize * HANDLER_WORDS;
        let checkpoints = record.checkpoints as usize * CHECKPOINT_WORDS;
        let words: Vec<u32> = file.read(at, record.ics as usize + handlers + checkpoints);
        let (caches, words) = words.split_at(record.ics as usize);
        let (handlers, checkpoints) = words.split_at(handlers);
        body.ics = caches.iter().map(|&w| self.cache(w, atoms)).collect();
        let handlers = handlers.chunks_exact(HANDLER_WORDS);
        let handlers = handlers.map(|words| ExceptionHandler {
            try_start: words[0],
            try_end: words[1],
            handler_pc: words[2],
            catch_reg: words[3] as u8,
            is_finally: words[3] >> 8 != 0,
        });
        body.handlers = handlers.collect();
        let checkpoints = checkpoints.chunks_exact(CHECKPOINT_WORDS);
        let checkpoints = checkpoints.map(|words| Checkpoint {
            word: words[0],
            byte: words[1],
            start: words[2],
        });
        at = self.layout.spans + record.spans_at as usize;
        body.spans = SpanTable {
            words: record.code_len,
            origin: record.span_origin,
            runs: file.read(at, record.span_bytes as usize).into(),
            index: checkpoints.collect(),
        };
    }

    /// The body of a chunk with all that a page can see of a function without calling it. It also
    /// has the registers of the function, so its frame needs no change when the code arrives.
    fn make_stub(
        &mut self,
        record: &Record,
        (script, function): (u32, u32),
        upvalues: &[u32],
        atoms: &mut AtomTable,
    ) -> ChunkBody {
        let upvalues = upvalues.iter().map(|&word| UpvalueDesc {
            is_local: word >> 16 != 0,
            index: word as u16,
        });
        ChunkBody {
            name: self.atom(record.name, atoms),
            inferred_name: self.atom(record.inferred_name, atoms),
            flags: ChunkFlags(record.flags),
            param_count: record.param_count,
            length: record.length,
            max_regs: record.max_regs,
            code: vec![
                encode_abx(Opcode::CompileLazy, STORED, script as u16),
                function,
                encode_abx(Opcode::Return, 0, 0),
            ],
            consts: Vec::new(),
            atoms: Vec::new(),
            ics: Vec::new(),
            pics: Vec::new(),
            upvalues: upvalues.collect(),
            handlers: Vec::new(),
            child_chunks: Vec::new(),
            spans: SpanTable::default(),
            source_span: record.source_span,
            text_span: record.text_span,
            body_start: record.body_start,
            expected_slots: record.expected_slots,
            ctor_samples: record.ctor_samples,
        }
    }
}

/// The script and the number of the function that `body` is a stub for.
fn stub_place(body: &ChunkBody) -> Option<(u32, u32)> {
    let word = *body.code.first()?;
    let stub = word & 0xFFFF == encode_abx(Opcode::CompileLazy, STORED, 0);
    stub.then(|| (u32::from(decode_bx(word)), body.code[1]))
}

pub(super) fn place_of(vm: &Vm, chunk: ChunkId) -> Option<(u32, u32)> {
    stub_place(vm.chunks.get(chunk)?.as_resident()?)
}

/// Whether the function of `chunk` is still in its file.
pub(crate) fn is_stub(vm: &Vm, chunk: ChunkId) -> bool {
    place_of(vm, chunk).is_some()
}

/// Loads the function of `chunk` if it is a stub. Code that looks into the body of a function
/// before it runs has to ask for it.
pub(crate) fn ensure_loaded(vm: &mut Vm, chunk: ChunkId) -> Result<(), JsError> {
    match place_of(vm, chunk) {
        Some(_) => load_function(vm, chunk),
        None => Ok(()),
    }
}

/// Copies the function of the stub `chunk` out of its file, in place. A function that is not in
/// the file is compiled, which can fail for want of stack. The stub stays then.
#[cold]
#[inline(never)]
pub(crate) fn load_function(vm: &mut Vm, chunk: ChunkId) -> Result<(), JsError> {
    let Some((script_id, function)) = place_of(vm, chunk) else {
        return Ok(());
    };
    let Some(script) = vm.stored.script_mut(script_id) else {
        let message = "a stub without its script";
        return Err(JsError::new(ErrorKind::InternalError, message));
    };
    let mut record = script.records(function, 1)[0];
    let missing = record.code_len == 0;
    if missing {
        // Functions have the same numbers in any file of a script, so all stubs stay valid.
        *script = compile_again(script, vm.proposals)?;
        record = script.records(function, 1)[0];
    }
    let Some(entry) = vm.chunks.get_mut(chunk) else {
        return Ok(());
    };
    let url = entry.source_url.clone();
    let Some(body) = entry.as_resident_mut() else {
        return Ok(());
    };
    // Nothing looks at the chunk until its body is back.
    let mut body = core::mem::take(body);
    script.fill(&record, &mut body, &mut vm.atoms, &mut vm.heap);
    vm.stored.counts.functions += 1;
    vm.stored.counts.compiled += u32::from(missing);
    body.child_chunks = load_children(vm, script_id, &record, url.as_ref());
    vm.chunks.fill_stub(chunk, body);
    let bytes = vm.chunks.page_bytes();
    vm.heap.external.set_code_bytes(bytes);
    Ok(())
}

/// Makes stubs for the functions directly inside one, and loads those that are not worth a stub.
fn load_children(
    vm: &mut Vm,
    script_id: u32,
    parent: &Record,
    url: Option<&Arc<str>>,
) -> Vec<ChunkId> {
    let Some(script) = vm.stored.script_mut(script_id) else {
        return Vec::new();
    };
    let records = script.records(parent.first_child, parent.children);
    let Some(first) = records.first() else {
        return Vec::new();
    };
    let count: u32 = records.iter().map(|record| record.upvalues).sum();
    let at = script.layout.upvalues + first.upvalues_at as usize * 4;
    let upvalues: Vec<u32> = script.file.read(at, count as usize);
    let mut upvalues = upvalues.as_slice();
    let mut children = Vec::with_capacity(records.len());
    let mut loaded = 0;
    for (function, record) in (parent.first_child..).zip(&records) {
        let (own, rest) = upvalues.split_at(record.upvalues as usize);
        upvalues = rest;
        let mut body = script.make_stub(record, (script_id, function), own, &mut vm.atoms);
        if record.has(RECORD_EAGER) {
            script.fill(record, &mut body, &mut vm.atoms, &mut vm.heap);
            loaded += 1;
        }
        let id = vm.chunks.push(body);
        children.push(id);
        if let Some(entry) = vm.chunks.get_mut(id) {
            entry.source_url = url.cloned();
            // As in `set_source_text`, all code of a script with functions has its text.
            let span = Some(record.text_span).filter(|&span| is_function_text(span));
            entry.text = Some((Arc::clone(&script.text), span.unwrap_or_default()));
        }
    }
    vm.stored.counts.functions += loaded;
    children
}

/// Makes the complete file of a script in memory.
#[cold]
fn compile_again(script: &Script, proposals: bool) -> Result<Script, JsError> {
    let source = Source {
        text: &script.text,
        hash: [0; 32],
        module: script.linked != 0,
    };
    let options = WriteOptions {
        proposals,
        only: None,
    };
    let file = StoredFile::from_bytes(write(&source, options)?);
    let complete = Script::open(file, Arc::clone(&script.text));
    let mut complete = complete.expect("`write` returns a stored script");
    // The placeholders are the same in any file of a module.
    complete.link(&script.names[..script.linked]);
    Ok(complete)
}

/// Whether `file` was written for `source` by this build, whatever the options.
pub(super) fn check_source(source: &Source<'_>, file: &StoredFile) -> Result<Header, Refused> {
    if file.len() < HEADER_WORDS * 4 {
        return Err(Refused::Format);
    }
    let header = Header::from_words(&file.read(0, HEADER_WORDS)).ok_or(Refused::Format)?;
    if header.build != BUILD || (BUILD == [0; 32] && !cfg!(test)) {
        return Err(Refused::Build);
    }
    let counts = header.counts;
    if header.source != source.hash
        || counts.source_len as usize != source.text.len()
        || source.module != (counts.module_words != 0)
    {
        return Err(Refused::Source);
    }
    if Layout::new(&counts).end != file.len() {
        return Err(Refused::Length);
    }
    Ok(header)
}

impl Vm {
    /// Says whether this VM would use `file`, for the embedder's statistics.
    pub fn check_stored(&self, source: &Source<'_>, file: &StoredFile) -> Result<(), Refused> {
        let header = check_source(source, file)?;
        if header.proposals != self.proposals {
            return Err(Refused::Options);
        }
        Ok(())
    }

    /// Returns the chunk that runs a script, or compiles it as usual if the file does not fit.
    /// # Safety
    /// The interpreter trusts bytecode. So a file with the header of this build and this source
    /// has to be exactly what `write` returned. Compare a digest of a file that was stored.
    pub unsafe fn load_stored(
        &mut self,
        source: &Source<'_>,
        file: StoredFile,
        url: Option<&str>,
    ) -> Result<ChunkId, JsError> {
        assert!(!source.module, "a `ModuleRuntime` loads modules");
        let first = self.chunks.mark();
        let fits = self.takes_stored(source, &file);
        let script = fits.then(|| Script::open(file, Arc::from(source.text)));
        let chunk = match script.flatten() {
            Some(script) => self.add_roots(script, 1)[0],
            None => crate::vm::lazy::compile_script_chunk(self, source.text)?,
        };
        if let Some(url) = url {
            self.chunks.set_source_url(first, url);
        }
        // Whoever gets the chunk may look into it before it runs.
        let place = place_of(self, chunk);
        ensure_loaded(self, chunk)?;
        let body = self.chunks.get(chunk).and_then(|chunk| chunk.as_resident());
        if let Some((script, _)) = place
            && body.is_some_and(|body| body.child_chunks.is_empty())
        {
            // Such a script is often large data, which would stay twice until a collection.
            self.stored.drop_script(script as usize, &mut self.chunks);
        }
        Ok(chunk)
    }

    pub(super) fn takes_stored(&self, source: &Source<'_>, file: &StoredFile) -> bool {
        self.stored.free_place().is_some() && self.check_stored(source, file).is_ok()
    }

    /// Takes a script and makes stubs for its first `count` functions, which are in no other.
    pub(super) fn add_roots(&mut self, mut script: Script, count: u32) -> Vec<ChunkId> {
        let stored = &mut self.stored;
        let place = stored.free_place().expect("`takes_stored` found one");
        let records = script.records(0, count);
        let has_functions = records.iter().any(|record| record.children != 0);
        let keeps_text = has_functions || script.text.len() <= MAX_LONE_SOURCE_BYTES;
        let mut roots = Vec::with_capacity(records.len());
        for (function, record) in (0..).zip(&records) {
            let place = (place as u32, function);
            let stub = script.make_stub(record, place, &[], &mut self.atoms);
            let root = self.chunks.push(stub);
            if let Some(entry) = self.chunks.get_mut(root).filter(|_| keeps_text) {
                entry.text = Some((Arc::clone(&script.text), Span::default()));
            }
            roots.push(root);
        }
        self.chunks.add_text(&script.text);
        if place == stored.scripts.len() {
            stored.scripts.push(None);
        }
        stored.scripts[place] = Some(script);
        stored.counts.scripts += 1;
        roots
    }

    pub fn stored_counts(&self) -> StoredCounts {
        self.stored.counts
    }

    /// Sends every script and module through a file before it runs, for tests.
    #[doc(hidden)]
    pub fn store_every_script(&mut self) {
        self.stored.round_trip = true;
        self.lazy_enabled = true;
    }
}

/// In the test mode, writes `source` and loads the result. `None` leaves the script to the usual
/// path, which also reports the errors of scripts that do not compile.
pub(crate) fn round_trip(vm: &mut Vm, text: &str) -> Option<ChunkId> {
    if !vm.stored.round_trip {
        return None;
    }
    let source = Source {
        text,
        hash: [7; 32],
        module: false,
    };
    let options = WriteOptions {
        proposals: vm.proposals,
        only: None,
    };
    let file = StoredFile::from_bytes(write(&source, options).ok()?);
    assert_eq!(vm.check_stored(&source, &file), Ok(()));
    // SAFETY: `write` just returned this file.
    let chunk = unsafe { vm.load_stored(&source, file, None) };
    Some(chunk.expect("the script compiled a moment ago"))
}
