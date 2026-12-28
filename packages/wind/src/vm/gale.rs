// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Gale: a JIT for Wind whose result is for the next visit. One visit interprets and records
//! (`profile`). Another instance of the same binary compiles the hot functions from source plus
//! that profile (`code`, `build`, `emit`). The next visit links the result and calls it (`rt`).
//! Everything that Gale uses of the interpreter goes through `engine`.

// Addresses of engine state, reserved object ids and shape ids are constants in compiled code: both
// instances create their realm the same way, and linking replays the shape transitions that the
// compiler made.
pub mod access;
pub mod code;
pub mod emit;
pub mod engine;
mod meta;
pub mod profile;
pub mod rt;
mod symbols;

pub(crate) use rt::{cell_written, global_changed, globals_have_names};

use super::Vm;
use crate::compiler::bytecode::{ChunkBody, ChunkFlags, ExtOp, Opcode, SHOW_GALE, decode_a, decode_op};
use crate::value::{ChunkId, Value};

/// Not a JS value: the callee threw, and `Vm::pending_throw` holds what.
pub const SENTINEL: u64 = 0xFFFE_0000_0000_0001;
/// Compiled code nests on the Wasm stack, so deeper calls stay in the interpreter's loop.
pub const DEPTH_LIMIT: usize = 900;
/// The same for calls from Rust inside each other. When compiled code and the interpreter's loop
/// take turns, each round needs much more of the stack than a call, and the loop alone needs none.
pub const NESTING_LIMIT: u32 = 64;
/// Register file slots compiled frames may use. The file is reserved up front, so writes need no
/// growth check.
pub const REGS_CAP: usize = 96 * 1024;

pub const AREA_WORDS: usize = 256 * 1024;
/// Environments, constants and caches of compiled code, at an address that is fixed in the binary.
#[repr(C, align(16))]
pub struct Area(pub [u64; AREA_WORDS]);
pub static mut AREA: Area = Area([0; AREA_WORDS]);
/// Fixed slots at the start of the area.
pub const AREA_RET: u32 = 0;
pub const AREA_STRESS: u32 = 8;
/// Stays zero, which makes compiled code of stress builds stop for the collector everywhere.
pub const AREA_ZERO: u32 = 12;
pub const AREA_EPOCH_PAD: u32 = 16;
/// Diagnosis only: which guard failed last.
pub const AREA_WHY: u32 = 24;
/// How many arguments a call passes, for functions that ask, and for their fallbacks.
pub const AREA_ARGC: u32 = 28;
/// Closures of inlined functions that have several, by frame, for a fallback.
pub const AREA_CLOSURES: u32 = 32;
/// Diagnosis only: the map that a check found.
pub const AREA_MAP: u32 = 64;
/// Where the functions of the module are that a call can find, see `rt::Entry`.
pub const AREA_CALLS: u32 = 80;
/// `1` while `Array.prototype` and `Object.prototype` have no indexed properties.
pub const AREA_ARRAY_PROTO_CLEAN: u32 = 84;
/// Raw `ObjectId` of `Array.prototype` (0 if absent).
pub const AREA_ARRAY_PROTO: u32 = 88;
/// Raw `ObjectId` of `Object.prototype` (0 if absent).
pub const AREA_OBJECT_PROTO: u32 = 92;
/// Highest register index written since the last GC, so GC skips untouched `REGS_CAP` tail.
pub const AREA_REGS_HIGH: u32 = 96;
pub const AREA_FREE: u32 = 100;
/// An upvalue slot in a function's environment: where the cell's value is, two flags, the cell.
pub const UP_SLOT: u32 = 16;
pub const UP_OK: u32 = 4;
pub const UP_WATCHED: u32 = 8;
pub const UP_CELL: u32 = 12;
/// A top-level variable that hardly changes: whether the copy is right, how often it was made, and
/// the value. One that changes has the place of its binding in the first word.
pub const GLOBAL_SLOT: u32 = 16;
pub const GLOBAL_VALUE: u32 = 8;
pub const NO_PLACE: u32 = u32::MAX;
/// In place of a shape and prototype where a place has nothing. No object has these.
pub const NO_WAY: u64 = u64::MAX;
/// With the number of ways of `h_fill_get`: give up on what may be something else next time.
pub const ONLY_LASTING: u32 = 1 << 8;
pub fn area() -> u32 {
    &raw const AREA as *const u8 as usize as u32
}

/// What a chunk is to Gale: not looked up yet, not compiled, else a compiled function plus 2.
const UNKNOWN_CHUNK: u32 = 0;
const NOT_COMPILED: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Off,
    /// Interprets and records.
    Learn,
    /// Calls compiled code.
    Run,
}

/// One bit per arena slot. Empty, and so always false, while nothing is compiled.
#[derive(Clone, Debug, Default)]
struct Bits(Vec<u64>);
impl Bits {
    #[inline(always)]
    fn get(&self, at: u32) -> bool {
        self.0
            .get(at as usize / 64)
            .is_some_and(|word| word >> (at % 64) & 1 != 0)
    }
    fn set(&mut self, at: u32) {
        let word = at as usize / 64;
        if self.0.len() <= word {
            self.0.resize(word + 1, 0);
        }
        self.0[word] |= 1 << (at % 64);
    }
}

/// Whether any place of compiled code relies on prototypes as they are.
static RELIES: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Compiled code does not ask whether prototypes changed. Its places are emptied instead.
#[inline]
pub(crate) fn prototypes_changed() {
    if RUNS_CODE.load(core::sync::atomic::Ordering::Relaxed) {
        unsafe {
            *(&raw mut AREA.0 as *mut u32).add(AREA_ARRAY_PROTO_CLEAN as usize / 4) = 0;
        }
    }
    if RELIES.load(core::sync::atomic::Ordering::Relaxed) {
        rt::empty_places();
    }
}
/// Whether some realm of this instance runs compiled code. New chunks ask it, and nothing at hand
/// there knows the realm.
static RUNS_CODE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub(crate) fn runs_code() -> bool {
    RUNS_CODE.load(core::sync::atomic::Ordering::Relaxed)
}

/// Whether the interpreter shows Gale each instruction of code that runs for the first time.
static MARKS_CODE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
#[inline]
pub(crate) fn first_run(body: &mut ChunkBody) {
    if MARKS_CODE.load(core::sync::atomic::Ordering::Relaxed) {
        mark(body, true);
    }
}
/// Makes the interpreter show Gale the instructions of a function, or stop that. A function that
/// is not compiled yet has nothing to show.
pub(super) fn mark(body: &mut ChunkBody, on: bool) {
    let mut at = 0;
    while let Some(word) = body.code.get_mut(at) {
        let op = decode_op(*word);
        if op == Opcode::CompileLazy {
            return;
        }
        *word = if on {
            *word | SHOW_GALE
        } else {
            *word & !SHOW_GALE
        };
        at += code::len_of(op);
    }
}
/// Re-marks feedback-bearing instructions inside `[start..=end]` for a periodic re-sample burst.
pub(super) fn mark_range_feedback(body: &mut ChunkBody, start: u32, end: u32) {
    let mut at = start as usize;
    let limit = (end as usize).min(body.code.len().saturating_sub(1));
    while let Some(word) = body.code.get_mut(at) {
        if at > limit {
            break;
        }
        let op = decode_op(*word);
        if op == Opcode::CompileLazy {
            return;
        }
        if at != 0
            && !matches!(
                op,
                Opcode::Mov
                    | Opcode::LoadConst
                    | Opcode::LoadSmi
                    | Opcode::LoadPrim
                    | Opcode::LoadPrims
                    | Opcode::Jmp
                    | Opcode::SetGlobalSlot
                    | Opcode::KeepArguments
                    | Opcode::GetUpval
                    | Opcode::SetUpval
                    | Opcode::NewObject
                    | Opcode::Invalid
            )
        {
            *word |= SHOW_GALE;
        }
        at += code::len_of(op);
    }
}

/// Re-marks feedback-bearing instructions of a whole function for a 1-call re-sample burst.
/// Skips `pc == 0` when `include_entry` is false so loop bursts do not inflate `entries`.
pub(super) fn mark_chunk_feedback(body: &mut ChunkBody, include_entry: bool) {
    let end = body.code.len().saturating_sub(1) as u32;
    let Some(word) = body.code.first_mut() else {
        return;
    };
    let op = decode_op(*word);
    if op == Opcode::CompileLazy {
        return;
    }
    if include_entry {
        *word |= SHOW_GALE;
    }
    let next = code::len_of(op) as u32;
    if next <= end {
        mark_range_feedback(body, next, end);
    }
}

/// What the interpreter's own files consult.
#[derive(Clone, Debug, Default)]
pub struct State {
    pub mode: Mode,
    /// Diagnosis: whether the interpreter counts what it runs, see `rt/work.rs`.
    counts: bool,
    /// The interpreter records although compiled code runs, see `rt/learn.rs`. Holds the functions
    /// that it does this for.
    curious: Vec<ChunkId>,
    /// The instruction that Gale saw last. It has no mark, or it could not run. If it runs twice in
    /// a row, as when a recursive call returns to a return, Gale only sees the first.
    seen: Option<(ChunkId, u32)>,
    /// The engine does one instruction for compiled code. No interpreter loop would run a frame
    /// that it pushes for that, so everything that offers a frame has to take its other way.
    alone: bool,
    chunks: Vec<u32>,
    symbols: symbols::Symbols,
    /// Upvalue cells whose content compiled code relies on.
    watched: Bits,
    /// Upvalue cells that a suspended generator opens again.
    reopens: Bits,
    /// Remaining callee re-sample bursts allowed from the current loop-burst tick.
    pub(super) burst_budget: u8,
    /// Global count of `backward_slow` ticks in `Mode::Learn` for periodic full-realm bursts.
    pub(super) global_ticks: u32,
    /// Whether any compiled constructor in the linked Gale module expects `Class4` sizing.
    pub(super) has_few_ctors: bool,
}
impl State {
    /// Whether a call of this chunk is Gale's to look at.
    #[inline(always)]
    pub(crate) fn takes(&self, chunk: ChunkId) -> bool {
        self.mode == Mode::Run && self.chunk(chunk) != NOT_COMPILED
    }
    #[inline(always)]
    fn chunk(&self, chunk: ChunkId) -> u32 {
        self.chunks
            .get(chunk.index())
            .copied()
            .unwrap_or(UNKNOWN_CHUNK)
    }
    fn set_chunk(&mut self, chunk: ChunkId, known: u32) {
        let at = chunk.index();
        if self.chunks.len() <= at {
            self.chunks.resize(at + 64, UNKNOWN_CHUNK);
        }
        self.chunks[at] = known;
    }
    #[inline(always)]
    pub(crate) fn watches(&self, cell: u32) -> bool {
        self.watched.get(cell)
    }
    pub(crate) fn cell_reopens(&mut self, cell: u32) {
        if self.mode == Mode::Run {
            self.reopens.set(cell);
        }
    }
    /// Whether compiled code runs in this realm.
    pub(crate) fn runs(&self) -> bool {
        self.mode == Mode::Run
    }
    /// Whether any compiled constructor in this realm needs `keep_large`.
    #[inline(always)]
    pub(crate) fn has_few_ctors(&self) -> bool {
        self.has_few_ctors
    }
    /// Whether this realm is recording a Gale profile.
    #[inline(always)]
    pub(crate) fn learns(&self) -> bool {
        self.mode == Mode::Learn
    }
    #[inline]
    pub(crate) fn is_alone(&self) -> bool {
        self.alone
    }
    pub(super) fn starts_loop(&mut self) -> bool {
        core::mem::take(&mut self.alone)
    }
    pub(super) fn ends_loop(&mut self, alone: bool) {
        self.alone = alone;
    }
    pub(crate) fn visit_roots(&self, visit: &mut impl FnMut(Value)) {
        if self.mode == Mode::Run {
            rt::visit_roots(visit);
        }
    }
}

impl Vm {
    /// Records from now on.
    pub fn gale_learn(&mut self) {
        self.gale.mode = Mode::Learn;
        self.gale_mark_all();
    }
    fn gale_mark_all(&mut self) {
        MARKS_CODE.store(true, core::sync::atomic::Ordering::Relaxed);
        let ran = |body: &&mut ChunkBody| body.flags.has(ChunkFlags::HAS_RUN);
        self.chunks
            .resident_mut()
            .filter(ran)
            .for_each(|body| mark(body, true));
    }
    /// Clears learning marks and closes fast-call gates so live chunks enter compiled code.
    pub(super) fn gale_arm_live(&mut self) {
        MARKS_CODE.store(false, core::sync::atomic::Ordering::Relaxed);
        self.call_cache.clear();
        for i in 1..=self.chunks.len() as u32 {
            let Some(chunk) = ChunkId::new_checked(i).and_then(|id| self.chunks.get_mut(id)) else {
                continue;
            };
            if chunk.is_freed() {
                continue;
            }
            chunk.entry = crate::compiler::bytecode::Entry::from_raw(
                crate::compiler::bytecode::Entry::ASKS_GALE,
            );
            if let Some(body) = chunk.as_resident_mut() {
                mark(body, false);
            }
        }
    }
    /// Lets the instruction at `pc` run after Gale has seen it, and marks the one before again.
    /// Returns where it is.
    pub(super) fn gale_lets_run(&mut self, chunk: ChunkId, pc: u32, rearm: bool) -> *const u32 {
        let before = if rearm {
            self.gale.seen.replace((chunk, pc))
        } else {
            self.gale.seen.take()
        };
        let elsewhere = before.filter(|before| before.0 != chunk);
        if let Some((id, pc)) = elsewhere
            && let Some(word) = self.word_at(id, pc)
        {
            *word |= SHOW_GALE;
        }
        let Some(body) = self.chunks.get_mut(chunk).and_then(|c| c.as_resident_mut()) else {
            return core::ptr::null();
        };
        if let Some((_, pc)) = before.filter(|_| elsewhere.is_none())
            && let Some(word) = body.code.get_mut(pc as usize)
        {
            *word |= SHOW_GALE;
        }
        body.code
            .get_mut(pc as usize)
            .map_or(core::ptr::null(), |word| {
                *word &= !SHOW_GALE;
                core::ptr::from_ref(word)
            })
    }
    fn word_at(&mut self, chunk: ChunkId, pc: u32) -> Option<&mut u32> {
        let body = self.chunks.get_mut(chunk)?.as_resident_mut()?;
        body.code.get_mut(pc as usize)
    }
    /// Records what the interpreter does in these functions, until `gale_looks_away`.
    fn gale_looks_at(&mut self, chunks: Vec<ChunkId>) {
        for &chunk in &chunks {
            if let Some(body) = self.chunks.get_mut(chunk).and_then(|c| c.as_resident_mut()) {
                mark(body, true);
            }
        }
        self.gale.curious = chunks;
    }
    fn gale_looks_away(&mut self) {
        self.gale.seen = None;
        for chunk in core::mem::take(&mut self.gale.curious) {
            if let Some(body) = self.chunks.get_mut(chunk).and_then(|c| c.as_resident_mut()) {
                mark(body, false);
            }
        }
    }
    /// Atoms that must survive a reclaim.
    pub(crate) fn gale_atoms(&self, visit: &mut impl FnMut(crate::atom::Atom)) {
        if self.gale.runs() {
            self.gale_visit_atoms(visit);
        }
    }
    /// A stack trace needs the bytecode of functions that so far ran only as compiled code.
    pub(crate) fn gale_places(&mut self, limit: usize) {
        if self.gale.runs() {
            self.gale_ready_frames(limit);
        }
    }
    /// An exception looks for its handler in the bytecode, which a function that so far ran only as
    /// compiled code does not have yet.
    pub(super) fn gale_handlers(&mut self, chunk: ChunkId) {
        if self.gale.runs() && self.gale.chunk(chunk) > NOT_COMPILED {
            self.gale_ready_handlers(chunk);
        }
    }
    /// Records that register slots below `end` may hold values that GC must clear when dead.
    #[inline(always)]
    pub(crate) fn gale_note_regs_high(&self, end: usize) {
        unsafe {
            let p = (&raw mut AREA.0 as *mut u32).add(AREA_REGS_HIGH as usize / 4);
            let end = end as u32;
            if end > *p {
                *p = end;
            }
        }
    }
    /// Returns the register high-water mark since the last GC and resets it to `live`.
    #[inline(always)]
    pub(crate) fn gale_take_regs_high(&self, live: usize) -> usize {
        unsafe {
            let p = (&raw mut AREA.0 as *mut u32).add(AREA_REGS_HIGH as usize / 4);
            let prev = *p as usize;
            *p = live as u32;
            prev
        }
    }
    /// Called when the fast ways to call a function are closed. Whether they are open now, because
    /// Gale has not compiled it.
    pub(super) fn gale_admits(&mut self, chunk: ChunkId) -> bool {
        if !self.gale.runs() || !self.chunks.get(chunk).is_some_and(|c| c.asks_gale()) {
            return false;
        }
        if self.gale_fn_of(chunk) != NOT_COMPILED {
            return false;
        }
        if let Some(chunk) = self.chunks.get_mut(chunk) {
            chunk.set_asks_gale(false);
            chunk.entry = crate::compiler::bytecode::Entry::UNKNOWN;
        }
        true
    }
    /// Numbers of chunks that a collection freed will name other functions.
    pub(super) fn gale_forget_code(&mut self) {
        let stays = |id: ChunkId| self.chunks.get(id).is_some_and(|c| !c.is_freed());
        self.gale.seen = self.gale.seen.filter(|&(id, _)| stays(id));
        for at in 0..self.gale.chunks.len() {
            let known = self.gale.chunks[at];
            let id = ChunkId::from_index(at);
            if known == UNKNOWN_CHUNK || self.chunks.get(id).is_some_and(|c| !c.is_freed()) {
                continue;
            }
            self.gale.chunks[at] = UNKNOWN_CHUNK;
            if known > NOT_COMPILED {
                rt::forget_chunk(known - 2, id);
            }
        }
    }
}

/// Canonical strings by content, so that equal property names and constants share one id.
pub fn hash_text(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash = (*hash ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    *hash = (*hash ^ 0xFF).wrapping_mul(0x0000_0100_0000_01b3);
}

/// Identifies a script by its text. Never zero.
pub fn script_key(text: &str) -> u64 {
    const K: [u64; 2] = [0x9E37_79B9_7F4A_7C15, 0xC2B2_AE3D_27D4_EB4F];
    let mut lanes = [K[1], text.len() as u64];
    let mut step = |part: &[u8]| {
        for (lane, (half, k)) in lanes.iter_mut().zip(part.chunks_exact(8).zip(K)) {
            let word = u64::from_le_bytes(half.try_into().unwrap_or_default());
            *lane = (*lane ^ word).wrapping_mul(k).rotate_left(29);
        }
    };
    let parts = text.as_bytes().chunks_exact(16);
    let mut last = [0; 16];
    last[..parts.remainder().len()].copy_from_slice(parts.remainder());
    parts.for_each(&mut step);
    step(&last);
    let mixed = lanes[0].wrapping_mul(K[1]) ^ lanes[1].rotate_left(32);
    (mixed ^ mixed >> 32).wrapping_mul(K[0]).max(1)
}

/// Identifies a function's bytecode, with its constants and names. Together with the place in the
/// script it finds the function again when another part of the script changed.
pub fn key_hash(
    body: &crate::compiler::bytecode::ChunkBody,
    atoms: &crate::atom::AtomTable,
    strings: &crate::string::StringArena,
) -> u64 {
    use crate::compiler::bytecode::ChunkFlags as Is;
    // The same bytecode does something else in strict mode, or in another kind of function.
    const KIND: u16 = Is::STRICT
        | Is::ARROW
        | Is::GENERATOR
        | Is::ASYNC
        | Is::CONSTRUCTOR
        | Is::DERIVED_CTOR
        | Is::METHOD;
    let mut hash = 0xcbf2_9ce4_8422_2325_u64 ^ u64::from(body.flags.0 & KIND) << 16;
    hash ^= u64::from(body.param_count);
    let mut at = 0;
    while let Some(word) = body.code.get(at).map(|word| word & !SHOW_GALE) {
        let len = code::len_of(decode_op(word)).min(body.code.len() - at);
        // The running VM writes the place of a global into the instruction that names it.
        let word = match decode_op(word) {
            Opcode::GetGlobalIc | Opcode::GetGlobalSlot => word & 0xFF00 | 1,
            Opcode::SetGlobalSlot => word & 0xFF00 | 2,
            Opcode::Ext if decode_a(word) == ExtOp::SetGlobalIc as u8 => word >> 8 & 0xFF00 | 2,
            _ => word,
        };
        for word in core::iter::once(word).chain(body.code[at + 1..at + len].iter().copied()) {
            hash = (hash ^ u64::from(word)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        at += len;
    }
    for value in &body.consts {
        match value.as_string() {
            Some(id) => hash_text(&mut hash, strings.to_rust_string_lossy(id).as_bytes()),
            None => hash_text(
                &mut hash,
                &if value.is_number() {
                    value.to_bits()
                } else {
                    1
                }
                .to_le_bytes(),
            ),
        }
    }
    for atom in body.atoms() {
        hash_text(&mut hash, atoms.resolve(*atom).unwrap_or("?").as_bytes());
    }
    for i in 0..body.ic_len() {
        if let Some(atom) = body.ic_atom(i) {
            hash_text(&mut hash, atoms.resolve(atom).unwrap_or("?").as_bytes());
        }
    }
    hash
}
