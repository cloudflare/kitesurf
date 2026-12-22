// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Copies stored functions into a VM. Opening a script loads its top level and makes stubs for
//! the functions in it; the first call of a stub does the same for that function. Whatever is not
//! in a file is compiled from the source, so a missing file only costs time.

use std::sync::Arc;

use num_bigint::BigInt;

use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::{
    ChunkArena, ChunkBody, ChunkFlags, ExceptionHandler, InlineCache, Opcode, UpvalueDesc,
    decode_bx, encode_abx,
};
use crate::compiler::private_atom;
use crate::error::{JsError, Span};
use crate::heap::Heap;
use crate::value::{ChunkId, Value};
use crate::vm::Vm;

use super::carrier::StoredFile;
use super::format::{
    BUILD, CONST_LITERAL, HANDLER_WORDS, HEADER_WORDS, Header, LITERAL_BIGINT, LITERAL_LATIN1,
    LITERAL_WORDS, Layout, NAME_INDEX, NAME_LITERAL, NAME_PRIVATE, NO_NAME, RECORD_EAGER,
    RECORD_SPANS, RECORD_WORDS, Record, Source,
};
use super::write::{WriteOptions, positions, write};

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
    /// It belongs to another source text.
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
    /// Scripts compiled after all, for a function that was not in the file or for the position
    /// of an error.
    pub compiled: u32,
}

/// One stored script of a page.
#[derive(Clone, Debug)]
struct Script {
    file: StoredFile,
    layout: Layout,
    text: Arc<str>,
    /// Where each name starts, and one more for the end. These four tables are copied as a whole,
    /// because one `memory.init` for each name and string was the largest cost of loading.
    name_starts: Vec<u32>,
    name_text: String,
    literal_places: Vec<u32>,
    literal_bytes: Vec<u8>,
    /// The atom of each name that was needed so far. A chunk that is never freed refers to each
    /// of them, which keeps the atoms alive.
    names: Vec<Atom>,
    /// The same for strings and bigints. `Value::EMPTY` marks those not made yet.
    literals: Vec<Value>,
    /// The spans of all functions, once an error needed one.
    positions: Option<Arc<[Vec<Span>]>>,
}

/// The stubs of functions next to each other were made together and are next to each other too.
#[derive(Clone, Copy, Debug)]
struct Family {
    first_chunk: u32,
    first_function: u32,
    count: u32,
    script: u32,
}

/// The stored scripts of one VM.
#[derive(Clone, Debug, Default)]
pub(crate) struct StoredScripts {
    scripts: Vec<Script>,
    /// Sorted, because chunk ids only grow.
    families: Vec<Family>,
    /// The last error that the engine raised in code without spans, and where. The value is only
    /// compared, so it may be gone.
    raised: Option<(Value, ChunkId, u32)>,
    counts: StoredCounts,
    /// Sends every classic script through a file, for tests.
    round_trip: bool,
}

impl Script {
    fn open(file: StoredFile, text: Arc<str>) -> Option<Self> {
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
            literals: vec![Value::EMPTY; counts.literals as usize],
            positions: None,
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

    fn atom(&mut self, name: u32, atoms: &mut AtomTable) -> Atom {
        if name == NO_NAME {
            return Atom::INVALID;
        }
        let index = (name & NAME_INDEX) as usize;
        if self.names[index].is_invalid() {
            let (start, end) = (self.name_starts[index], self.name_starts[index + 1]);
            self.names[index] = atoms.intern(&self.name_text[start as usize..end as usize]);
        }
        let atom = self.names[index];
        if name & NAME_PRIVATE == 0 {
            atom
        } else {
            private_atom(atom)
        }
    }

    fn literal(&mut self, index: usize, heap: &mut Heap) -> Value {
        if self.literals[index].is_empty() {
            self.literals[index] = self.make_literal(index, heap);
        }
        self.literals[index]
    }

    fn make_literal(&self, index: usize, heap: &mut Heap) -> Value {
        let place = &self.literal_places[index * LITERAL_WORDS..];
        let (start, kind, units) = (place[0] as usize, place[1] & 3, (place[1] >> 2) as usize);
        let bytes = &self.literal_bytes[start..];
        match kind {
            LITERAL_LATIN1 => Value::from_string(heap.strings.intern_latin1(&bytes[..units])),
            LITERAL_BIGINT => {
                let number = BigInt::from_signed_bytes_le(&bytes[..units]);
                Value::from_bigint(heap.alloc_bigint(number))
            }
            _ => {
                let pairs = bytes[..units * 2].chunks_exact(2);
                let units: Vec<u16> = pairs.map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
                Value::from_string(heap.strings.intern_utf16(&units))
            }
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
        // `InlineCache` has more than a name, and the layout of handlers is up to the compiler.
        let handlers = record.handlers as usize * HANDLER_WORDS;
        let words: Vec<u32> = file.read(at, record.ics as usize + handlers);
        let (names, handlers) = words.split_at(record.ics as usize);
        let caches = names.iter().map(|&name| {
            let literal = name & NAME_LITERAL != 0;
            InlineCache {
                slot_or_pic: if literal { u32::MAX } else { 0 },
                ..InlineCache::new(self.atom(name & !NAME_LITERAL, atoms))
            }
        });
        body.ics = caches.collect();
        let handlers = handlers.chunks_exact(HANDLER_WORDS);
        let handlers = handlers.map(|words| ExceptionHandler {
            try_start: words[0],
            try_end: words[1],
            handler_pc: words[2],
            catch_reg: words[3] as u8,
            is_finally: words[3] >> 8 != 0,
        });
        body.handlers = handlers.collect();
        if record.has(RECORD_SPANS) {
            at += words.len() * 4;
            let words: Vec<u32> = file.read(at, record.code_len as usize * 2);
            let pairs = words.chunks_exact(2);
            body.spans = pairs.map(|pair| Span::new(pair[0], pair[1])).collect();
        }
    }

    /// Adds a chunk with all that a page can see of a function without calling it. It also has
    /// the registers of the function, so its frame needs no change when the code arrives.
    fn make_stub(
        &mut self,
        record: &Record,
        place: (u32, u32),
        upvalues: &[u32],
        atoms: &mut AtomTable,
        chunks: &mut ChunkArena,
    ) -> ChunkId {
        let (script, function) = place;
        let upvalues = upvalues.iter().map(|&word| UpvalueDesc {
            is_local: word >> 16 != 0,
            index: word as u16,
        });
        chunks.push(ChunkBody {
            name: self.atom(record.name, atoms),
            flags: ChunkFlags(record.flags),
            param_count: record.param_count,
            length: record.length,
            max_regs: record.max_regs,
            code: vec![
                encode_abx(Opcode::CompileLazy, STORED, script as u16),
                function,
                encode_abx(Opcode::Return, 0, 0),
            ],
            upvalues: upvalues.collect(),
            source_span: record.source_span,
            text_span: record.text_span,
            expected_slots: record.expected_slots,
            ctor_samples: record.ctor_samples,
            ..ChunkBody::default()
        })
    }
}

/// The script and the number of the function that `body` is a stub for.
fn stub_place(body: &ChunkBody) -> Option<(u32, u32)> {
    let word = *body.code.first()?;
    let stub = word & 0xFFFF == encode_abx(Opcode::CompileLazy, STORED, 0);
    stub.then(|| (u32::from(decode_bx(word)), body.code[1]))
}

fn place_of(vm: &Vm, chunk: ChunkId) -> Option<(u32, u32)> {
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
    let script = &mut vm.stored.scripts[script_id as usize];
    let mut record = script.records(function, 1)[0];
    if record.code_len == 0 {
        // Functions have the same numbers in any file of a script, so all stubs stay valid.
        *script = compile_again(&script.text, vm.proposals)?;
        record = script.records(function, 1)[0];
        vm.stored.counts.compiled += 1;
    }
    let first_new = vm.chunks.len();
    let Some(entry) = vm.chunks.get_mut(chunk) else {
        return Ok(());
    };
    // The new code has not been checked for how it ends.
    entry.checked = false;
    let url = entry.source_url.clone();
    let Some(body) = entry.as_resident_mut() else {
        return Ok(());
    };
    // Nothing looks at the chunk until its body is back.
    let mut body = core::mem::take(body);
    script.fill(&record, &mut body, &mut vm.atoms, &mut vm.heap);
    vm.stored.counts.functions += 1;
    body.child_chunks = load_children(vm, script_id, &record);
    if let Some(entry) = vm.chunks.get_mut(chunk).and_then(|e| e.as_resident_mut()) {
        *entry = body;
    }
    if let Some(url) = url {
        vm.chunks.set_source_url(first_new, &url);
    }
    let text = Arc::clone(&vm.stored.scripts[script_id as usize].text);
    vm.chunks.set_source_text(first_new, &text);
    Ok(())
}

/// Makes stubs for the functions directly inside one, and loads those that are not worth a stub.
fn load_children(vm: &mut Vm, script_id: u32, parent: &Record) -> Vec<ChunkId> {
    let script = &mut vm.stored.scripts[script_id as usize];
    let records = script.records(parent.first_child, parent.children);
    let Some(first) = records.first() else {
        return Vec::new();
    };
    vm.stored.families.push(Family {
        first_chunk: vm.chunks.len() as u32 + 1,
        first_function: parent.first_child,
        count: parent.children,
        script: script_id,
    });
    let count: u32 = records.iter().map(|record| record.upvalues).sum();
    let at = script.layout.upvalues + first.upvalues_at as usize * 4;
    let upvalues: Vec<u32> = script.file.read(at, count as usize);
    let mut upvalues = upvalues.as_slice();
    let mut children = Vec::with_capacity(records.len());
    for (function, record) in (parent.first_child..).zip(&records) {
        let (own, rest) = upvalues.split_at(record.upvalues as usize);
        upvalues = rest;
        let place = (script_id, function);
        let id = script.make_stub(record, place, own, &mut vm.atoms, &mut vm.chunks);
        children.push(id);
        let entry = vm.chunks.get_mut(id).and_then(|e| e.as_resident_mut());
        if record.has(RECORD_EAGER)
            && let Some(body) = entry
        {
            script.fill(record, body, &mut vm.atoms, &mut vm.heap);
            vm.stored.counts.functions += 1;
        }
    }
    children
}

/// Makes the complete file of a script in memory.
#[cold]
fn compile_again(text: &Arc<str>, proposals: bool) -> Result<Script, JsError> {
    let source = Source {
        text,
        hash: [0; 32],
    };
    let options = WriteOptions {
        proposals,
        only: None,
    };
    let file = StoredFile::from_bytes(write(&source, options)?);
    Ok(Script::open(file, Arc::clone(text)).expect("`write` returns a stored script"))
}

/// Remembers where the engine raised `value`, if that code came without spans.
pub(crate) fn raised(vm: &mut Vm, value: Value, chunk: ChunkId, pc: u32) {
    vm.stored.raised = Some((value, chunk, pc));
}

/// Finds the source span of an error that leaves the engine. Files have no spans, so this
/// compiles the script the first time. Errors that something catches never get here.
#[cold]
pub(crate) fn position_of(vm: &mut Vm, value: Value) -> Option<Span> {
    let (_, chunk, pc) = vm.stored.raised.filter(|&(raised, ..)| raised == value)?;
    if !vm.frames.is_empty() {
        return None;
    }
    let id = chunk.0.get();
    let families = &vm.stored.families;
    let next = families.partition_point(|family| family.first_chunk <= id);
    let family = *families.get(next.checked_sub(1)?)?;
    let offset = id - family.first_chunk;
    if offset >= family.count {
        return None;
    }
    let script = &mut vm.stored.scripts[family.script as usize];
    if script.positions.is_none() {
        script.positions = Some(positions(&script.text, vm.proposals).ok()?.into());
        vm.stored.counts.compiled += 1;
    }
    let spans = script.positions.as_ref()?;
    let function = spans.get((family.first_function + offset) as usize)?;
    function.get(pc as usize).copied()
}

impl Vm {
    /// Says whether `load_stored` would use `file`, for the embedder's statistics.
    pub fn check_stored(&self, source: &Source<'_>, file: &StoredFile) -> Result<(), Refused> {
        if file.len() < HEADER_WORDS * 4 {
            return Err(Refused::Format);
        }
        let header = Header::from_words(&file.read(0, HEADER_WORDS)).ok_or(Refused::Format)?;
        if header.build != BUILD || (BUILD == [0; 32] && !cfg!(test)) {
            return Err(Refused::Build);
        }
        if header.source != source.hash || header.counts.source_len as usize != source.text.len() {
            return Err(Refused::Source);
        }
        if header.proposals != self.proposals {
            return Err(Refused::Options);
        }
        if Layout::new(&header.counts).end != file.len() {
            return Err(Refused::Length);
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
        let first = self.chunks.len();
        let script_id = self.stored.scripts.len() as u32;
        // A stub has 16 bits for its script.
        let fits = script_id <= u32::from(u16::MAX) && self.check_stored(source, &file).is_ok();
        let script = fits.then(|| Script::open(file, Arc::from(source.text)));
        let chunk = match script.flatten() {
            Some(script) => self.load_root(script, script_id)?,
            None => crate::vm::lazy::compile_script_chunk(self, source.text)?,
        };
        if let Some(url) = url {
            self.chunks.set_source_url(first, url);
        }
        Ok(chunk)
    }

    fn load_root(&mut self, mut script: Script, script_id: u32) -> Result<ChunkId, JsError> {
        self.stored.families.push(Family {
            first_chunk: self.chunks.len() as u32 + 1,
            first_function: 0,
            count: 1,
            script: script_id,
        });
        let record = script.records(0, 1)[0];
        let root = script.make_stub(
            &record,
            (script_id, 0),
            &[],
            &mut self.atoms,
            &mut self.chunks,
        );
        self.stored.scripts.push(script);
        self.stored.counts.scripts += 1;
        load_function(self, root)?;
        Ok(root)
    }

    pub fn stored_counts(&self) -> StoredCounts {
        self.stored.counts
    }

    /// Sends every classic script through a file before it runs, for tests.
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
