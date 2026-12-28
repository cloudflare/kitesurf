// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runtime side: links a compiled module, enters its functions, runs their fallbacks, and serves
//! their helper calls.
mod arrays;
mod caches;
mod fallback;
mod learn;
mod link;
mod pure;
mod work;

use arrays::h_in;
use fallback::{native_result, trace};
pub(super) use learn::keeps_watching;
use link::{Late, atom_of};
use pure::{h_push_slot, new_array};

use rustc_hash::FxHashMap;

use super::profile::{Target, target_of};
use super::*;
use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::error::JsError;
use crate::heap::{
    ArrayBufferData, ClosureData, CompiledHandle, ElementsKind, FLAG_EXTENSIBLE, FLAG_IS_PROTO,
    ObjHeader, ObjectKind, RegExpProtocol, SlabClass, TypedArrayData, UpvalListId, UpvalueCell,
};
use crate::host::HostHooks;
use crate::shape::{DictEntry, DictObject, PropertyFlags};
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, Value};
use super::engine as vm;
use crate::vm::string_key::string_to_atom;
use crate::vm::{
    CallFrame, CallFrameCold, FRAME_HAS_COLD, FRAME_IS_CONSTRUCT, FRAME_IS_INVOKE, FRAME_IS_STRICT,
    CallOutcome, GlobalBinding, OpResult,
};

pub const EXTENSIBLE: u32 = FLAG_EXTENSIBLE as u32;
pub const IS_PROTO: u32 = FLAG_IS_PROTO as u32;
pub const CLEAN: u32 = crate::heap::FLAG_CLEAN as u32;
/// Closures that cannot be called like others: classes and bound functions.
pub const NOT_PLAIN: u32 = (crate::heap::FLAG_CTOR | crate::builtins::function::FLAG_BOUND) as u32;
/// Place of a global binding that is its own slot, as `vm/global_cache.rs` records it.
pub const GLOBAL_BARE: u32 = u16::MAX as u32;
/// Place of a watched binding; places below it name entries of the global object's dictionary.
pub const GLOBAL_WATCHED: u32 = GLOBAL_BARE - 2;
const _: () = assert!(core::mem::size_of::<GlobalBinding>() == 16);

/// How compiled code calls a function of the module that it only knows when it gets there.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Entry {
    /// Its place in the function table, or zero when the engine has to look at the call.
    table: u32,
    /// The only closure that its code is for, if any.
    closure: u32,
    params: u16,
    most: u16,
    flags: u32,
    entered: u32,
    _free: [u32; 3],
}
pub const CALL_SHIFT: u32 = size_of::<Entry>().ilog2();
pub const CALL_ENTERED: u32 = core::mem::offset_of!(Entry, entered) as u32;
/// Bits of `Entry::flags`: what the function does with a primitive `this`, and whether it asks how
/// many arguments it got.
pub const CALL_NEEDS_OBJECT: u32 = 1;
pub const CALL_COUNTS: u32 = 2;

/// What an upvalue must hold for calls through it to skip their checks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Expect {
    Any,
    Fn(u32),
    Native(u32),
}
#[derive(Clone, Debug)]
pub struct UpSlot {
    pub index: u16,
    /// Holds where in the arena the cell's value is, whether the expectation holds, whether writes
    /// must be reported, and the cell's number.
    pub addr: u32,
    pub expect: Expect,
}
/// One function the module refers to: compiled, inlined, or both.
#[derive(Clone, Debug, Default)]
pub struct FnMeta {
    pub start: u32,
    pub end: u32,
    /// The scripts that have this function at this place, by their text.
    pub scripts: Vec<u64>,
    /// Of the bytecode, for scripts that are not among those.
    pub hash: u64,
    /// The place is not enough to know the function, or the link data lacks some constant.
    pub by_code: bool,
    pub handlers: bool,
    /// Position among the module's entry points, or `u32::MAX` when it is only inlined.
    pub entry: u32,
    /// Chunk id, then closure id. Upvalue slots follow.
    pub env: u32,
    /// Its closure is assumed to be the only one of its kind.
    pub single: bool,
    pub ups: Vec<UpSlot>,
    pub consts: u32,
    pub nconsts: u32,
    /// String constants that the code uses: position and name.
    pub strings: Vec<(u32, u32)>,
    /// The other constants that the code reads from memory.
    pub numbers: Vec<(u32, u64)>,
    pub params: u16,
    /// It asks how many arguments it got.
    pub counts: bool,
    /// How many it can have. The registers that keep them for `arguments` have an end.
    pub most: u16,
    pub max_regs: u16,
    pub strict: bool,
    pub arrow: bool,
    /// A constructor of fewer instances than Wind needs to find out their size.
    pub few: bool,
    pub name: String,
}
#[derive(Clone, Debug)]
pub struct DeoptFrame {
    pub f: u32,
    pub pc: u32,
    pub win: u32,
    pub ret: u16,
    /// As the call passed them, except that the outermost function only knows when it runs.
    pub argc: u16,
    pub construct: bool,
}
/// Where the interpreter goes on. Guards share these, so what failed is a `Guard`.
#[derive(Clone, Debug)]
pub struct DeoptMeta {
    pub frames: Vec<DeoptFrame>,
}
/// One assumption of compiled code: the instruction that needs it, and what it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Guard {
    pub f: u32,
    pub pc: u32,
    pub why: std::rc::Rc<str>,
    /// The record said that a guess failed here before.
    pub again: bool,
}
#[derive(Clone, Debug, Default)]
pub struct Meta {
    /// Of the engine that compiled this, see `fingerprint`.
    pub engine: u64,
    pub shapes_before: u32,
    /// Transitions to replay: parent id, name, flags.
    pub shapes: Vec<(u32, String, u8)>,
    /// Names and strings that code refers to by number.
    pub names: Vec<String>,
    pub fns: Vec<FnMeta>,
    pub deopts: Vec<DeoptMeta>,
    pub guards: Vec<Guard>,
    /// Top-level variables: name, address in the area, and whether the recording saw changes.
    pub globals: Vec<(u32, u32, bool)>,
    /// Where compiled code compares an object with one that had a property of a prototype.
    pub places: Vec<u32>,
    pub entries: u32,
}

#[derive(Clone, Debug, Default)]
struct FnState {
    off: bool,
    chunk: u32,
    entered: u32,
    deopts: u32,
    refused: [u32; 6],
}
/// The names `Object.keys` lists for a shape. Compiled code reads the first two words.
#[repr(C)]
struct Keys {
    len: u32,
    data: *const Value,
    shape: u32,
    /// Where an object of this shape keeps each named property.
    slots: *const u32,
    values: Vec<Value>,
}
/// Why a call of a compiled function ran in the interpreter.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Refused {
    /// Only inlined, or left out because it was not hot enough.
    NotBuilt,
    /// Fell back too often.
    Off,
    Deep,
    /// Built for one closure, called with another.
    Closure,
    /// A primitive `this` in a sloppy function.
    This,
    /// More than the registers for `arguments` hold.
    Arguments,
}
/// One `hasOwnProperty` answer for an ordinary shape and string key within a GC epoch.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct HasOwnEntry {
    pub(super) shape1: u32,
    pub(super) str_id: u32,
    pub(super) gc: u32,
    pub(super) result: u32,
}
/// One integer-keyed read answer for a dynamic shape within the current prototype epoch.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct IntNamedEntry {
    pub(super) known: u64,
    pub(super) slot: u32,
    pub(super) _pad: u32,
}
/// One named property answer for a shape and string key within a GC epoch.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct NamedEntry {
    pub(super) known: u64, // offset 0: (u64::from(shape) << 32) | u64::from(sid)
    pub(super) slot: u32,  // offset 8: own slot, ABSENT or ABSENT_NAMED_OBJ
    pub(super) gc: u32,    // offset 12: vm.heap.gc_count as u32
}
const NO_NAMED_ENTRY: NamedEntry = NamedEntry {
    known: u64::MAX,
    slot: 0,
    gc: 0,
};
/// One write transition for a shape, string key, prototype and GC epoch.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SetTransEntry {
    pub(super) known: u64, // offset 0: (u64::from(shape) << 32) | u64::from(sid)
    pub(super) next_shape: u32, // offset 8: next ShapeId.0
    pub(super) slot: u32,  // offset 12: last_slot().offset as u32
    pub(super) proto: u32, // offset 16: header.proto.map_or(0, ObjectId::raw)
    pub(super) gc: u32,    // offset 20: vm.heap.gc_count as u32
    pub(super) epoch: u64, // offset 24: vm.heap.shapes.global_proto_epoch
}
const NO_SET_TRANS: SetTransEntry = SetTransEntry {
    known: u64::MAX,
    next_shape: 0,
    slot: 0,
    proto: 0,
    gc: 0,
    epoch: 0,
};
/// One inherited or missing named property answer for an object word and name.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct AnyEntry {
    pub(super) word: u64,  // offset 0: vm.heap.get_word(id.raw(), 0)
    pub(super) name: u32,  // offset 8: compile-time `name: u32` argument to h_get_any!
    pub(super) slot: u32,  // offset 12: own slot offset, or u32::MAX if inherited/absent
    pub(super) epoch: u64, // offset 16: global_proto_epoch when slot == u32::MAX
    pub(super) value: u64, // offset 24: Value bits when slot == u32::MAX
}
const NO_ANY_ENTRY: AnyEntry = AnyEntry {
    word: u64::MAX,
    name: u32::MAX,
    slot: 0,
    epoch: 0,
    value: 0,
};
/// One plain RegExp test cache entry for an object word, GC count and epoch.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct RxTestEntry {
    pub(super) word: u64, // offset 0: vm.heap.get_word(rx_raw, 0) (shape | proto<<32)
    pub(super) obj_raw: u32, // offset 8: RegExp ObjectId.raw() (0 = empty)
    pub(super) gc: u32,   // offset 12: vm.heap.gc_count as u32
    pub(super) epoch: u64, // offset 16: vm.heap.shapes.global_proto_epoch
    pub(super) first_lo: u64, // offset 24: AsciiSet.lo
    pub(super) first_hi: u64, // offset 32: AsciiSet.hi
    pub(super) min_len: u32, // offset 40: minimum match length
    pub(super) kind: u32, // offset 44: 0 = anchored reject-only, 1 = no reject info
    pub(super) _pad: [u32; 4], // offset 48..64: 0
}
const NO_RX_TEST: RxTestEntry = RxTestEntry {
    word: 0,
    obj_raw: 0,
    gc: 0,
    epoch: 0,
    first_lo: 0,
    first_hi: 0,
    min_len: 0,
    kind: 0,
    _pad: [0; 4],
};
/// One cached global write: the name and the byte offset of its binding in `vm.globals`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct SetGlobalEntry {
    pub name: u32,
    pub slot: u32,
}
pub(super) const NO_SET_GLOBAL: SetGlobalEntry = SetGlobalEntry {
    name: u32::MAX,
    slot: 0,
};
pub(super) const SET_GLOBAL_SLOTS: usize = 64;
const _: () = assert!(core::mem::size_of::<SetGlobalEntry>() == 8);
/// Direct-mapped global write entries, outside `Rt` so compiled code reaches them.
static mut SET_GLOBAL_CACHE: [SetGlobalEntry; SET_GLOBAL_SLOTS] = [NO_SET_GLOBAL; SET_GLOBAL_SLOTS];
/// The address of the cache table, read by compiled code to keep its loads untracked.
static mut SET_GLOBAL_CACHE_ADDR: u32 = 0;
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn set_global_cache() -> &'static mut [SetGlobalEntry; SET_GLOBAL_SLOTS] {
    unsafe { &mut SET_GLOBAL_CACHE }
}
fn set_global_cache_clear() {
    set_global_cache().fill(NO_SET_GLOBAL);
    unsafe { SET_GLOBAL_CACHE_ADDR = (&raw mut SET_GLOBAL_CACHE) as usize as u32 };
}
/// One private field slot lookup for a closure, upvalue and dynamic shape.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct PrivateEntry {
    pub(super) closure: u32,   // offset 0
    pub(super) upval: u32,     // offset 4
    pub(super) shape: u32,     // offset 8 (0 = empty; real dynamic shapes are >= 6)
    pub(super) gc: u32,        // offset 12: vm.heap.gc_count as u32
    pub(super) offset: u32,    // offset 16: slot offset
    pub(super) writable: u32,  // offset 20: 0 or 1
    pub(super) _pad: [u32; 2], // offset 24..32: 0
}
const NO_PRIVATE: PrivateEntry = PrivateEntry {
    closure: 0,
    upval: 0,
    shape: 0,
    gc: 0,
    offset: 0,
    writable: 0,
    _pad: [0; 2],
};
/// One RegExp literal template cached by chunk, consts and GC count.
type RegexpCacheEntry = (
    u32,
    u32,
    u32,
    StringId,
    StringId,
    u16,
    Option<CompiledHandle>,
);
struct Rt {
    vm: *mut Vm,
    host: Option<*mut dyn HostHooks<Vm>>,
    meta: Meta,
    fns: Vec<FnState>,
    /// By what a chunk is to Gale.
    calls: Vec<Entry>,
    by_place: FxHashMap<(u32, u32), Vec<u32>>,
    /// Keys of the scripts that ran, by where their text is. Holding the text keeps the address
    /// from naming another one.
    scripts: FxHashMap<u32, (u64, std::sync::Arc<str>)>,
    /// The places that are not empty.
    filled: Vec<u32>,
    /// The watched variables, by the slot of their binding.
    copies: FxHashMap<u16, u32>,
    /// Of the names in the link data, once something asked.
    atoms: Vec<Option<Atom>>,
    /// Stubs that got their bytecode, by `Late`, and for which instructions.
    late: [u32; 5],
    late_for: FxHashMap<&'static str, u32>,
    table_base: u32,
    /// By guard.
    failures: Vec<u32>,
    /// Where the interpreter went on after the last random fallbacks, to find a wrong one.
    recent: std::collections::VecDeque<(u32, u32)>,
    /// How much longer fallbacks record what the interpreter meets.
    curious: u32,
    /// How many more instructions this look at a fallback records.
    watching: u32,
    /// The last call threw and the frames are unwound already, to a handler if this holds.
    threw: Option<bool>,
    /// Active `h_op` nesting depth so recursive `CallSpread` switches to the interpreter.
    pub(super) op_depth: u32,
    /// The guard whose instruction the engine is about to do, plus one, if it should be recorded.
    look: u32,
    /// Diagnosis: why the interpreter runs the frame at each depth, and how many instructions it
    /// ran for that, by chunk.
    why_at: Vec<u32>,
    work: FxHashMap<(u32, u32), u64>,
    /// Outer function and guard.
    blame: FxHashMap<(u32, u32), u32>,
    keys_cache: FxHashMap<u32, Box<Keys>>,
    /// Round-robin records of names from `h_keys_of` for arrays, dicts and element keyed objects.
    #[allow(clippy::vec_box)]
    pub(super) temp_keys: Vec<Box<Keys>>,
    pub(super) temp_keys_next: usize,
    /// Prototype, name and epoch of properties that can be added.
    adds: Vec<(u32, u32, u64)>,
    /// RegExp literal templates cached by chunk, consts and GC count.
    #[allow(dead_code)]
    pub(super) regexps: [RegexpCacheEntry; 256],
    /// Shape and prototype, epoch, record of names.
    forin: Vec<(u64, u64, u32)>,
    /// Prototype, name, epoch, native getter.
    getters: Vec<(u32, u32, u64, Value)>,
    rooted: Vec<Value>,
    canon: FxHashMap<Box<[u8]>, StringId>,
    /// Bit `n` for a canonical string of length `n`; bit 63 for 63 or more.
    canon_len_mask: u64,
    /// Prototype, name and epoch of names absent from a plain prototype chain.
    proto_absent: [(u32, u32, u64); 256],
    /// `typeof` has eight answers.
    typeofs: [Value; 8],
    /// The upvalue slots that name a cell.
    cells: FxHashMap<u32, Vec<(u32, Expect)>>,
    last_keys: (u32, u32),
    entered: u32,
    refused: u32,
    /// Guards that let the engine do their instruction and went on.
    came_back: Vec<bool>,
    /// Instructions that the engine did because a guess was wrong.
    slow_ways: u32,
    seed: u32,
    spacing: u32,
    stress: bool,
    helper_calls: [u32; 24],
    /// Diagnosis: how often each site needed the engine.
    trace: Option<FxHashMap<(u32, u32, &'static str), u32>>,
}
static mut RT: Option<Rt> = None;
/// Bits of canonical string ids, by id. Outside `Rt` so compiled code has a fixed address.
static mut CANONICAL_WORDS: Vec<u64> = Vec::new();
/// Direct-mapped `hasOwnProperty` answers: shape + 1, string, GC count, result.
static mut HAS_OWN_CACHE: [HasOwnEntry; 256] = [HasOwnEntry {
    shape1: 0,
    str_id: 0,
    gc: 0,
    result: 0,
}; 256];
/// Shape and integer index, then the slot of a found data property or an `ABSENT` code
/// on a dynamic shape. Shape and index are not GC-managed and shapes never change.
static mut INT_NAMED_CACHE: [IntNamedEntry; 256] = [IntNamedEntry {
    known: 0,
    slot: 0,
    _pad: 0,
}; 256];
/// Prototype epoch when the integer cache last stored a plain `Object.prototype` absence.
static mut INT_NAMED_PROTOS: u64 = u64::MAX;
/// Direct-mapped named property answers for shapes and string keys.
static mut NAMED_CACHE: [NamedEntry; 1024] = [NO_NAMED_ENTRY; 1024];
/// Direct-mapped named write answers for shapes and string keys.
static mut SET_NAMED_CACHE: [NamedEntry; 1024] = [NO_NAMED_ENTRY; 1024];
/// Direct-mapped write transitions for shapes and string keys.
static mut SET_TRANS_CACHE: [SetTransEntry; 1024] = [NO_SET_TRANS; 1024];
/// Direct-mapped inherited or missing named property answers.
static mut ANY_CACHE: [AnyEntry; 1024] = [NO_ANY_ENTRY; 1024];
/// Direct-mapped plain RegExp test entries, 128 slots of 64 bytes.
static mut RX_TEST_CACHE: [RxTestEntry; 128] = [NO_RX_TEST; 128];
const _: () = assert!(core::mem::size_of::<RxTestEntry>() == 64);
/// Direct-mapped private field slot lookups, 128 slots of 32 bytes.
static mut PRIVATE_CACHE: [PrivateEntry; 128] = [NO_PRIVATE; 128];
/// Prototype epoch when array iteration was last known intact; `u64::MAX` otherwise.
static mut ARRAY_ITER_EPOCH: u64 = u64::MAX;
const _: () = assert!(core::mem::size_of::<PrivateEntry>() == 32);
/// Prototype epoch when `RegExp.prototype` was last known intact; `u64::MAX` otherwise.
static mut REGEXP_PROTO_EPOCH: u64 = u64::MAX;
/// Prototype epoch when `Array.prototype` and `Array` species were last known stock.
static mut ARRAY_SPECIES_EPOCH: u64 = u64::MAX;
/// Bit `n` for a canonical string of length `n`; bit 63 for 63 or more.
static mut CANON_LEN_MASK: u64 = 0;
#[inline(always)]
#[allow(static_mut_refs)]
fn has_own_cache() -> &'static mut [HasOwnEntry; 256] {
    unsafe { &mut HAS_OWN_CACHE }
}
#[inline(always)]
#[allow(static_mut_refs)]
fn int_named_cache() -> &'static mut [IntNamedEntry; 256] {
    unsafe { &mut INT_NAMED_CACHE }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn int_named_protos() -> &'static mut u64 {
    unsafe { &mut INT_NAMED_PROTOS }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn named_cache() -> &'static mut [NamedEntry; 1024] {
    unsafe { &mut NAMED_CACHE }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn set_named_cache() -> &'static mut [NamedEntry; 1024] {
    unsafe { &mut SET_NAMED_CACHE }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn set_trans_cache() -> &'static mut [SetTransEntry; 1024] {
    unsafe { &mut SET_TRANS_CACHE }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn any_cache() -> &'static mut [AnyEntry; 1024] {
    unsafe { &mut ANY_CACHE }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn rx_test_cache() -> &'static mut [RxTestEntry; 128] {
    unsafe { &mut RX_TEST_CACHE }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn private_cache() -> &'static mut [PrivateEntry; 128] {
    unsafe { &mut PRIVATE_CACHE }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn array_iter_epoch() -> &'static mut u64 {
    unsafe { &mut ARRAY_ITER_EPOCH }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn canon_len_mask() -> &'static mut u64 {
    unsafe { &mut CANON_LEN_MASK }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn regexp_proto_epoch() -> &'static mut u64 {
    unsafe { &mut REGEXP_PROTO_EPOCH }
}
#[inline(always)]
#[allow(static_mut_refs)]
pub(super) fn array_species_epoch() -> &'static mut u64 {
    unsafe { &mut ARRAY_SPECIES_EPOCH }
}
#[allow(static_mut_refs)]
fn caches_clear() {
    unsafe {
        HAS_OWN_CACHE.fill(HasOwnEntry::default());
        INT_NAMED_CACHE.fill(IntNamedEntry::default());
        *int_named_protos() = u64::MAX;
        *array_iter_epoch() = u64::MAX;
        *regexp_proto_epoch() = u64::MAX;
        *array_species_epoch() = u64::MAX;
        *canon_len_mask() = 0;
    }
    set_global_cache_clear();
    arrays::clear_concat_cache();
    caches::clear_closure_cache();
    caches_clear_on_gc();
}
/// Clears the caches whose answers depend on object or prototype state.
pub(super) fn caches_clear_on_gc() {
    any_cache().fill(NO_ANY_ENTRY);
    named_cache().fill(NO_NAMED_ENTRY);
    set_named_cache().fill(NO_NAMED_ENTRY);
    set_trans_cache().fill(NO_SET_TRANS);
    rx_test_cache().fill(NO_RX_TEST);
    private_cache().fill(NO_PRIVATE);
}
#[inline(always)]
#[allow(static_mut_refs)]
fn canonical_get(at: u32) -> bool {
    let words = unsafe { &CANONICAL_WORDS };
    words
        .get(at as usize / 64)
        .is_some_and(|word| word >> (at % 64) & 1 != 0)
}
#[inline]
#[allow(static_mut_refs)]
fn canonical_set(at: u32) {
    let words = unsafe { &mut CANONICAL_WORDS };
    let word = at as usize / 64;
    if words.len() <= word {
        words.resize(word + 1, 0);
    }
    words[word] |= 1 << (at % 64);
}
#[allow(static_mut_refs)]
fn canonical_clear() {
    unsafe { CANONICAL_WORDS.clear() };
}
#[inline(always)]
#[allow(static_mut_refs)]
fn rt() -> &'static mut Rt {
    unsafe { RT.as_mut().unwrap_unchecked() }
}
#[inline(always)]
#[allow(static_mut_refs)]
fn rt_opt() -> Option<&'static mut Rt> {
    unsafe { RT.as_mut() }
}
#[inline(always)]
fn vm() -> &'static mut Vm {
    unsafe { &mut *rt().vm }
}
#[inline(always)]
fn host() -> &'static mut dyn HostHooks<Vm> {
    unsafe { &mut *rt().host.unwrap_unchecked() }
}
#[inline(always)]
unsafe fn peek32(addr: u32) -> u32 {
    unsafe { *(addr as usize as *const u32) }
}
#[inline(always)]
unsafe fn poke32(addr: u32, v: u32) {
    unsafe { *(addr as usize as *mut u32) = v }
}
unsafe fn poke64(addr: u32, v: u64) {
    unsafe { *(addr as usize as *mut u64) = v }
}

/// Engine addresses that compiled code uses directly. Valid for every instance of this binary,
/// because the `Vm` lives in a static.
#[derive(Clone, Copy, Debug, Default)]
pub struct Abs {
    pub regs_ptr: u32,
    pub frames_ptr: u32,
    pub frames_len: u32,
    pub cells_ptr: u32,
    pub elements_clean: u32,
    pub elements_clean_len: u32,
    pub upvalues_clean: u32,
    pub upvalues_clean_len: u32,
    /// Words of canonical string ids, and their length.
    pub canonical_words: u32,
    pub canonical_words_len: u32,
    pub bump_next: u32,
    pub bump_end: u32,
    pub vec_ptr: u32,
    pub vec_len: u32,
    pub elements_slots: u32,
    pub elements_stride: u32,
    pub made: u32,
    /// Zero when somebody has to look at the heap.
    pub call_limit: u32,
    pub free_heads: u32,
    pub globals_ptr: u32,
    pub global_value: u32,
    pub global_place: u32,
    pub global_atom: u32,
    /// Address of the word that points at the cached global writes.
    pub set_global_cache: u32,
    pub regexps: u32,
    pub regexps_stride: u32,
    /// Address of `OVERFLOW_ROOMS: [u16; 16]` for 4-bit overflow size-class checks.
    pub overflow_rooms: u32,
    /// Byte offset of `ObjHeader::aux_u32`, where a RegExp keeps its flags.
    pub regexp_flags: u32,
    /// Byte offset of `ObjHeader::payload`.
    pub header_payload: u32,
    pub open_upvals_top: u32,
    pub global_object: u32,
    pub cell_value: u32,
    pub cell_open: u32,
    pub closures: u32,
    pub closure_stride: u32,
    /// Byte offset of `ClosureData::env` inside `Option<ClosureData>`.
    pub closure_env: u32,
    /// Where a closure keeps its `UpvalListId`.
    pub closure_ups: u32,
    /// Address of `UpvalSlab::chunks`'s data pointer for inline small-slab lookup.
    pub upval_chunks: u32,
    pub closure_home: u32,
    pub upvalues: u32,
    pub upvalue_stride: u32,
    pub dicts: u32,
    pub dict_stride: u32,
    pub dict_entries: u32,
    pub dict_count: u32,
    pub entry_size: u32,
    pub entry_atom: u32,
    pub entry_flags: u32,
    pub entry_value: u32,
    pub gc_count: u32,
    pub chunks_ptr: u32,
    pub chunks_len: u32,
    pub function_call: u32,
    pub typed_arrays: u32,
    pub typed_array_stride: u32,
    pub ta_buffer: u32,
    pub ta_byte_offset: u32,
    pub ta_length: u32,
    pub ta_kind: u32,
    pub ta_data: u32,
    pub array_buffers: u32,
    pub array_buffer_stride: u32,
    pub ab_bytes_ptr: u32,
    pub ab_bytes_len: u32,
    pub ab_detached: u32,
    pub watched: u32,
    pub watched_len: u32,
    pub strings: u32,
    pub string_stride: u32,
    pub string_tag: u32,
    pub string_tag_short: u8,
    pub string_tag_long: u8,
    pub string_tag_latin1: u8,
    pub string_tag_utf16: u8,
    pub string_tag_slice: u8,
    pub string_tag_rope: u8,
    pub string_short_len: u32,
    pub string_short_bytes: u32,
    pub string_ptr: u32,
    pub string_len: u32,
    pub string_view_len: u32,
    pub string_slice_flags: u32,
    pub string_slice_parent: u32,
    pub string_slice_start: u32,
    pub string_buffers: u32,
    pub string_buf_stride: u32,
    pub string_buf_ptr: u32,
    /// Address of the direct-mapped has-own and integer-keyed caches.
    pub has_own_cache: u32,
    pub int_named_cache: u32,
    pub int_named_protos: u32,
    pub proto_epoch: u32,
    pub object_proto: u32,
    pub named_cache: u32,
    pub set_named_cache: u32,
    pub set_trans_cache: u32,
    pub any_cache: u32,
    pub fuel: u32,
    pub rx_test_cache: u32,
    pub private_cache: u32,
    pub work_rem: u32,
    pub regex_work_rem: u32,
    /// Prototype epoch when array iteration was known intact, or `u64::MAX`.
    pub array_iter_epoch: u32,
    pub canon_len_mask: u32,
    pub regexp_proto_epoch: u32,
    pub array_species_epoch: u32,
}
fn addr<T>(x: &T) -> u32 {
    x as *const T as usize as u32
}
/// Byte offsets of the pointer and length words inside `Box<[u8]>`.
fn box_slice_words() -> (u32, u32) {
    let b: Box<[u8]> = vec![1, 2, 3].into_boxed_slice();
    let words = unsafe { core::slice::from_raw_parts(&raw const b as *const usize, 2) };
    let find = |x: usize| {
        words
            .iter()
            .position(|&w| w == x)
            .map_or(0, |i| (i * size_of::<usize>()) as u32)
    };
    (find(b.as_ptr() as usize), find(3))
}
/// Byte offsets of the pointer and length words inside `Vec`.
fn vec_words() -> (u32, u32) {
    let v: Vec<u8> = {
        let mut v = Vec::with_capacity(77);
        v.extend_from_slice(&[1, 2, 3]);
        v
    };
    let words = unsafe { core::slice::from_raw_parts(&raw const v as *const usize, 3) };
    let find = |x: usize| {
        words
            .iter()
            .position(|&w| w == x)
            .map_or(0, |i| (i * size_of::<usize>()) as u32)
    };
    (find(v.as_ptr() as usize), find(3))
}
/// Whether the cached RegExp protocol has every bit in `bits` for the current prototype.
fn regexp_protocol_clean(vm: &Vm, bits: u8) -> bool {
    let Some(proto) = vm.intrinsics.regexp_proto else {
        return false;
    };
    let epoch = vm.heap.shapes.proto_epoch_for(proto);
    matches!(
        vm.heap.regexp_lookups.protocol,
        Some((seen, owner, verdict)) if seen == epoch && owner == proto && verdict.has(bits)
    )
}
/// Byte offsets of the entries pointer and length words inside an `Option<DictObject>`.
fn dict_layout() -> (u32, u32) {
    let mut dict = DictObject::new();
    let mut i = 0u32;
    while i < 17 {
        dict.append(Atom(0x4000 + i), PropertyFlags::DEFAULT, Value::UNDEFINED);
        i += 1;
    }
    let ptr = dict.slots().as_ptr() as usize as u32;
    let some = Some(dict);
    let base = core::ptr::from_ref(&some) as *const u32;
    let words = unsafe {
        core::slice::from_raw_parts(base, size_of::<Option<DictObject>>() / size_of::<u32>())
    };
    let entries = words
        .iter()
        .position(|&word| word == ptr)
        .map_or(0, |i| (i * size_of::<u32>()) as u32);
    let (p, l) = vec_words();
    (entries, entries + l.saturating_sub(p))
}

/// Updates the fixed `AREA` slots checked by inline dense-array hole writes and appends.
pub(super) fn refresh_array_proto(vm: &mut Vm) {
    let array = vm.intrinsics.array_proto.map_or(0, ObjectId::raw);
    let object = vm.intrinsics.object_proto.map_or(0, ObjectId::raw);
    let clean = u32::from(array != 0 && object != 0 && clean_protos(vm));
    let iteration = crate::vm::iter::arrays_are_intact(vm);
    let epoch = if iteration {
        vm.heap.shapes.global_proto_epoch()
    } else {
        u64::MAX
    };
    let rx_clean = regexp_protocol_clean(vm, RegExpProtocol::EXEC | RegExpProtocol::TEST);
    let rx_epoch = if rx_clean {
        vm.heap.shapes.global_proto_epoch()
    } else {
        u64::MAX
    };
    let species_clean = clean_array_species(vm);
    let species_epoch = if species_clean {
        vm.heap.shapes.global_proto_epoch()
    } else {
        u64::MAX
    };
    unsafe {
        poke32(area() + AREA_ARRAY_PROTO, array);
        poke32(area() + AREA_OBJECT_PROTO, object);
        poke32(area() + AREA_ARRAY_PROTO_CLEAN, clean);
        *array_iter_epoch() = epoch;
        *regexp_proto_epoch() = rx_epoch;
        *array_species_epoch() = species_epoch;
    }
}
/// Whether `Array.prototype` and `Object.prototype` are marked prototypes with no indexed names.
fn clean_protos(vm: &Vm) -> bool {
    let (Some(array), Some(object)) = (vm.intrinsics.array_proto, vm.intrinsics.object_proto)
    else {
        return false;
    };
    let (ah, oh) = (vm.heap.header(array), vm.heap.header(object));
    let marked = FLAG_IS_PROTO;
    ah.proto == Some(object)
        && oh.proto.is_none()
        && ah.shape != ShapeId::PROXY
        && oh.shape != ShapeId::PROXY
        && ah.flags & marked != 0
        && oh.flags & marked != 0
        && vm::has_no_elements(vm, Some(array))
        && !has_index_prop(vm, ah)
        && !has_index_prop(vm, oh)
}
/// Whether `Array.prototype.constructor` and `Array[Symbol.species]` are still the stock ones.
pub(super) fn clean_array_species(vm: &mut Vm) -> bool {
    let (Some(array_proto), Some(object_proto)) =
        (vm.intrinsics.array_proto, vm.intrinsics.object_proto)
    else {
        return false;
    };
    vm::watch_chain(vm, array_proto);
    vm::watch_chain(vm, object_proto);
    let Some(array_ctor) = vm
        .atoms
        .find_bytes(b"Array")
        .and_then(|atom| vm.global_binding(atom))
        .filter(|binding| binding.defined)
        .and_then(|binding| binding.value.as_object())
    else {
        return false;
    };
    let ctor = vm.heap.header(array_ctor);
    if !is_native_array_ctor(vm, array_ctor)
        || matches!(ctor.kind, ObjectKind::Host | ObjectKind::Proxy)
        || ctor.shape == ShapeId::PROXY
    {
        return false;
    }
    vm::watch_chain(vm, array_ctor);
    let ap = vm.heap.header(array_proto);
    if ap.proto != Some(object_proto)
        || matches!(ap.kind, ObjectKind::Host | ObjectKind::Proxy)
        || ap.shape == ShapeId::PROXY
    {
        return false;
    }
    let ctor_value = Value::from_object(array_ctor);
    let ctor_ok = crate::builtins::object::own_entry(vm, array_proto, Atom::CONSTRUCTOR)
        .is_some_and(|e| !e.flags.is_accessor() && e.value == ctor_value);
    if !ctor_ok {
        return false;
    }
    let species = Atom::from_symbol(crate::builtins::symbol::SYMBOL_SPECIES);
    match crate::builtins::object::own_entry(vm, array_ctor, species) {
        Some(e) => e.flags.is_accessor() && default_species_getter(vm, e.value),
        None => no_species_on_chain(vm, ctor.proto, species),
    }
}
/// Whether no object on the prototype chain from `start` has an own `species` property.
fn no_species_on_chain(vm: &Vm, start: Option<ObjectId>, species: Atom) -> bool {
    let mut at = start;
    while let Some(id) = at {
        let h = vm.heap.header(id);
        if matches!(h.kind, ObjectKind::Host | ObjectKind::Proxy)
            || h.shape == ShapeId::PROXY
            || crate::builtins::object::own_entry(vm, id, species).is_some()
        {
            return false;
        }
        at = h.proto;
    }
    true
}
/// Whether `id` is the native `Array` constructor.
fn is_native_array_ctor(vm: &Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::NativeFn
        && vm
            .natives
            .get(header.aux_u32 as usize)
            .is_some_and(|native| {
                core::ptr::fn_addr_eq(
                    native.func,
                    crate::builtins::array::array_ctor as crate::vm::NativeFnPtr,
                )
            })
}
/// Whether `getter` is the default `Array` species getter, which returns `this`.
fn default_species_getter(vm: &Vm, getter: Value) -> bool {
    crate::builtins::array::is_default_species_getter(vm, getter)
}
/// Whether an object's own shape or dictionary holds any property whose name is an array index.
fn has_index_prop(vm: &Vm, header: ObjHeader) -> bool {
    if header.shape == ShapeId::DICT {
        let Some(dict) = vm.heap.dicts.get_raw(header.aux) else {
            return true;
        };
        return dict
            .iter()
            .any(|e| crate::vm::property_cold::atom_index(vm, e.atom).is_some());
    }
    let mut shape = header.shape;
    while shape.is_dynamic() {
        let Some(data) = vm.heap.shapes.shape(shape) else {
            return true;
        };
        if crate::vm::property_cold::atom_index(vm, data.last_atom()).is_some() {
            return true;
        }
        shape = data.parent().unwrap_or(ShapeId::EMPTY);
    }
    false
}
fn slot_addr<T>(base: usize, slot: usize, x: &T) -> u32 {
    (core::ptr::from_ref(x) as usize)
        .wrapping_sub(base)
        .wrapping_add(slot) as u32
}

pub fn abs(vm: &Vm) -> Abs {
    let (p, l) = vec_words();
    let (bp, bl) = box_slice_words();
    let h = &vm.heap;
    let sl = crate::string::string_layout();
    let base = core::ptr::from_ref(vm) as usize;
    let slot = crate::vm::slot::addr() as usize;
    macro_rules! addr {
        ($e:expr) => {
            slot_addr(base, slot, $e)
        };
    }
    let canon = &raw const CANONICAL_WORDS as usize as u32;
    let set_global = &raw const SET_GLOBAL_CACHE_ADDR as usize as u32;
    let regexp_flags = core::mem::offset_of!(ObjHeader, aux_u32) as u32;
    let closure = ClosureData::default();
    let closure_env = inside(closure) + core::mem::offset_of!(ClosureData, env) as u32;
    let closure_ups = inside(closure) + core::mem::offset_of!(ClosureData, upvalues) as u32;
    let closure_home = inside(closure) + core::mem::offset_of!(ClosureData, home) as u32;
    let (dict_entries, dict_count) = dict_layout();
    Abs {
        regs_ptr: addr!(&vm.regs) + p,
        frames_ptr: addr!(&vm.frames) + p,
        frames_len: addr!(&vm.frames) + l,
        cells_ptr: addr!(&h.cells) + p,
        elements_clean: addr!(h.elements.slots.clean_vec()) + p,
        elements_clean_len: addr!(h.elements.slots.clean_vec()) + l,
        upvalues_clean: addr!(h.upvalues.clean_vec()) + p,
        upvalues_clean_len: addr!(h.upvalues.clean_vec()) + l,
        canonical_words: canon + p,
        canonical_words_len: canon + l,
        bump_next: addr!(&h.bump_next),
        bump_end: addr!(&h.bump_end),
        vec_ptr: p,
        vec_len: l,
        elements_slots: addr!(h.elements.slots.slots_vec()) + p,
        elements_stride: size_of::<Option<ElementsKind>>() as u32,
        made: addr!(&h.allocs_since_gc),
        call_limit: if cfg!(feature = "gc_zeal") {
            area() + AREA_ZERO
        } else {
            addr!(&h.strings.call_limit)
        },
        free_heads: addr!(&h.free_heads),
        globals_ptr: addr!(&vm.globals) + p,
        global_value: core::mem::offset_of!(GlobalBinding, value) as u32,
        global_place: core::mem::offset_of!(GlobalBinding, place) as u32,
        global_atom: core::mem::offset_of!(GlobalBinding, atom) as u32,
        set_global_cache: set_global,
        regexps: 0,
        regexps_stride: 0,
        overflow_rooms: (&raw const crate::heap::OVERFLOW_ROOMS) as usize as u32,
        regexp_flags,
        header_payload: core::mem::offset_of!(ObjHeader, payload) as u32,
        open_upvals_top: addr!(&vm.open_upvals_top),
        global_object: addr!(&vm.global_object),
        cell_value: 0,
        cell_open: 0,
        closures: addr!(h.closures.slots_vec()) + p,
        closure_stride: size_of::<Option<ClosureData>>() as u32,
        closure_env,
        closure_ups,
        upval_chunks: addr!(h.upval_lists.chunks_vec()) + p,
        closure_home,
        upvalues: addr!(h.upvalues.slots_vec()) + p,
        upvalue_stride: size_of::<Option<UpvalueCell>>() as u32,
        dicts: addr!(h.dicts.slots_vec()) + p,
        dict_stride: size_of::<Option<DictObject>>() as u32,
        dict_entries,
        dict_count,
        entry_size: size_of::<DictEntry>() as u32,
        entry_atom: core::mem::offset_of!(DictEntry, atom) as u32,
        entry_flags: core::mem::offset_of!(DictEntry, flags) as u32,
        entry_value: core::mem::offset_of!(DictEntry, value) as u32,
        gc_count: addr!(&h.gc_count),
        chunks_ptr: addr!(&vm.gale.chunks) + p,
        chunks_len: addr!(&vm.gale.chunks) + l,
        function_call: addr!(&vm.intrinsics.function_call),
        typed_arrays: addr!(h.typed_arrays.slots_vec()) + p,
        typed_array_stride: size_of::<Option<TypedArrayData>>() as u32,
        ta_buffer: inside(TypedArrayData::default())
            + core::mem::offset_of!(TypedArrayData, buffer) as u32,
        ta_byte_offset: inside(TypedArrayData::default())
            + core::mem::offset_of!(TypedArrayData, byte_offset) as u32,
        ta_length: inside(TypedArrayData::default())
            + core::mem::offset_of!(TypedArrayData, length) as u32,
        ta_kind: inside(TypedArrayData::default())
            + core::mem::offset_of!(TypedArrayData, kind) as u32,
        ta_data: inside(TypedArrayData::default())
            + core::mem::offset_of!(TypedArrayData, data) as u32,
        array_buffers: addr!(&h.array_buffers) + p,
        array_buffer_stride: size_of::<Option<ArrayBufferData>>() as u32,
        ab_bytes_ptr: inside(ArrayBufferData::default())
            + core::mem::offset_of!(ArrayBufferData, bytes) as u32
            + bp,
        ab_bytes_len: inside(ArrayBufferData::default())
            + core::mem::offset_of!(ArrayBufferData, bytes) as u32
            + bl,
        ab_detached: inside(ArrayBufferData::default())
            + core::mem::offset_of!(ArrayBufferData, kind) as u32,
        watched: addr!(&vm.gale.watched.0) + p,
        watched_len: addr!(&vm.gale.watched.0) + l,
        strings: addr!(h.strings.dynamic.slots_vec()) + p,
        string_stride: sl.stride,
        string_tag: sl.tag,
        string_tag_short: sl.tag_short,
        string_tag_long: sl.tag_long,
        string_tag_latin1: sl.tag_latin1,
        string_tag_utf16: sl.tag_utf16,
        string_tag_slice: sl.tag_slice,
        string_tag_rope: sl.tag_rope,
        string_short_len: sl.short_len,
        string_short_bytes: sl.short_bytes,
        string_ptr: sl.flat_ptr,
        string_len: sl.flat_len,
        string_view_len: sl.view_len,
        string_slice_flags: sl.slice_flags,
        string_slice_parent: sl.slice_parent,
        string_slice_start: sl.slice_start,
        string_buffers: addr!(h.strings.buffers_vec()) + p,
        string_buf_stride: sl.buf_stride,
        string_buf_ptr: sl.buf_ptr,
        has_own_cache: (&raw const HAS_OWN_CACHE) as usize as u32,
        int_named_cache: (&raw const INT_NAMED_CACHE) as usize as u32,
        int_named_protos: (&raw const INT_NAMED_PROTOS) as usize as u32,
        proto_epoch: addr!(&h.shapes.global_proto_epoch),
        object_proto: vm.intrinsics.object_proto.map_or(0, ObjectId::raw),
        named_cache: (&raw const NAMED_CACHE) as usize as u32,
        set_named_cache: (&raw const SET_NAMED_CACHE) as usize as u32,
        set_trans_cache: (&raw const SET_TRANS_CACHE) as usize as u32,
        any_cache: (&raw const ANY_CACHE) as usize as u32,
        fuel: addr!(&vm.fuel),
        rx_test_cache: (&raw const RX_TEST_CACHE) as usize as u32,
        private_cache: (&raw const PRIVATE_CACHE) as usize as u32,
        work_rem: addr(&vm.work_remainder),
        regex_work_rem: addr(&vm.regex_work_remainder),
        array_iter_epoch: (&raw const ARRAY_ITER_EPOCH) as usize as u32,
        canon_len_mask: (&raw const CANON_LEN_MASK) as usize as u32,
        regexp_proto_epoch: (&raw const REGEXP_PROTO_EPOCH) as usize as u32,
        array_species_epoch: (&raw const ARRAY_SPECIES_EPOCH) as usize as u32,
    }
}

/// What compiled code relies on in a fresh engine. A cheap second check: whoever stores the code
/// keys it by the exact engine binary.
pub fn fingerprint(vm: &Vm) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let counts = (vm.natives.len(), vm.atoms.len(), Opcode::COUNT);
    hash_text(&mut hash, format!("{:?} {counts:?}", abs(vm)).as_bytes());
    for (name, _, _) in super::emit::HELPERS {
        hash_text(&mut hash, name.as_bytes());
    }
    hash
}

/// Where the value sits inside `Some`.
fn inside<T>(value: T) -> u32 {
    let some = Some(value);
    some.as_ref().map_or(0, addr) - addr(&some)
}

/// A compiled callback that a built-in calls repeatedly, checked once.
#[derive(Clone, Copy)]
pub(crate) struct GaleCallback {
    f: u32,
    closure: ObjectId,
    this: Value,
    params: u16,
    max_regs: u16,
    most: u16,
    counts: bool,
    entry: u32,
}

/// A callback session: one register window and runtime setup reused for many calls.
pub(crate) struct GaleSession {
    f: u32,
    closure: ObjectId,
    this: Value,
    params: u16,
    counts: bool,
    base: usize,
    depth: u32,
    run: extern "C" fn(u32, u32, u32) -> u64,
}

/// Restores the runtime and register state of a session, including on panic.
struct SessionGuard {
    vm: *mut Vm,
    frame: Option<usize>,
    end: usize,
    prev_vm: *mut Vm,
    prev_host: Option<*mut dyn HostHooks<Vm>>,
    prev_threw: Option<bool>,
    prev_rests: bool,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let r = rt();
        r.threw = self.prev_threw;
        r.vm = self.prev_vm;
        r.host = self.prev_host;
        // SAFETY: the guard drops before the session's borrow of the VM ends.
        unsafe {
            let vm = &mut *self.vm;
            vm.heap.rests(self.prev_rests);
            if let Some(at) = self.frame
                && let Some(frame) = vm.frames.get_mut(at)
            {
                frame.set_reg_end(self.end as u32);
            }
        }
    }
}

impl Vm {
    /// Makes the module described by `meta` callable. Its entry points sit in the function table
    /// from `table_base`.
    pub fn gale_link(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        meta: Meta,
        table_base: u32,
        stress: u32,
    ) -> Result<(), String> {
        self.gale_link_inner(host, meta, table_base, stress, false)
    }

    /// Makes the module described by `meta` callable in a realm that already ran. Unlike
    /// `gale_link`, it keeps the heap, its shapes and its upvalues.
    pub fn gale_link_live(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        meta: Meta,
        table_base: u32,
        stress: u32,
    ) -> Result<(), String> {
        self.gale_link_inner(host, meta, table_base, stress, true)
    }

    fn gale_link_inner(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        meta: Meta,
        table_base: u32,
        stress: u32,
        live: bool,
    ) -> Result<(), String> {
        if fingerprint(self) != meta.engine {
            return Err("compiled by an engine that keeps its state elsewhere".into());
        }
        self.call_cache.clear();
        let shapes = self.heap.shapes.len() as u32;
        let wrong = if live {
            shapes < meta.shapes_before
        } else {
            shapes != meta.shapes_before
        };
        if wrong {
            return Err(format!(
                "shape table has {shapes} entries, the compiler had {}",
                meta.shapes_before
            ));
        }
        if !live {
            for (i, (parent, name, flags)) in meta.shapes.iter().enumerate() {
                let atom = vm::shared_atom(self, name);
                let id = self.heap.shapes.known_transition(
                    ShapeId(*parent),
                    atom,
                    PropertyFlags(*flags),
                );
                if id.0 != meta.shapes_before + i as u32 {
                    return Err(format!("shape {name} got id {}", id.0));
                }
            }
        }
        let has_compiled = meta.entries > 0;
        let has_few_ctors = meta.fns.iter().any(|f| f.few);
        if has_compiled {
            // Compiled code writes registers without looking at their number, so they are all
            // there from the start. The frames say which of them are in use.
            let old_high = self.regs.len().max(self.regs_limit);
            let missing = REGS_CAP.saturating_sub(self.regs.len());
            self.regs.reserve_exact(missing);
            self.regs
                .resize(REGS_CAP.max(self.regs.len()), Value::UNDEFINED);
            unsafe { poke32(area() + AREA_REGS_HIGH, old_high as u32) };
            self.regs_limit = self.live_registers().len();
            self.frames.reserve(DEPTH_LIMIT + 64);
        }
        let mut by_place: FxHashMap<(u32, u32), Vec<u32>> = FxHashMap::default();
        for (i, f) in meta.fns.iter().enumerate() {
            // A live heap may hold old slots, so every function starts unbound again.
            unsafe {
                poke32(f.env, u32::MAX);
                poke32(f.env + 4, 0);
            }
            by_place.entry((f.start, f.end)).or_default().push(i as u32);
        }
        for &(_, at, changes) in &meta.globals {
            let first = if changes { NO_PLACE } else { 0 };
            unsafe {
                poke32(at, first);
                poke32(at + 4, 0);
            }
        }
        for &at in &meta.places {
            unsafe { poke64(at, NO_WAY) };
        }
        let mut calls = vec![Entry::default(); 2];
        calls.extend(meta.fns.iter().map(|f| Entry {
            table: if f.entry == u32::MAX {
                0
            } else {
                table_base + f.entry
            },
            closure: if f.single { u32::MAX } else { 0 },
            params: f.params,
            most: f.most,
            flags: (u32::from(!f.strict && !f.arrow) * CALL_NEEDS_OBJECT)
                | (u32::from(f.counts) * CALL_COUNTS),
            ..Entry::default()
        }));
        unsafe { poke32(area() + AREA_CALLS, calls.as_ptr() as usize as u32) };
        let real_stress = stress;
        let stress = if stress == u32::MAX { 0 } else { stress };
        let host: *mut dyn HostHooks<Vm> = host;
        // SAFETY: only the lifetime changes; the embedder keeps its host in a static.
        let host: *mut (dyn HostHooks<Vm> + 'static) = unsafe { core::mem::transmute(host) };
        unsafe {
            canonical_clear();
            caches_clear();
            // The fresh realm has the stock match and exec protocols; its prototype is now watched.
            if regexp_protocol_clean(self, RegExpProtocol::EXEC | RegExpProtocol::MATCH) {
                *regexp_proto_epoch() = self.heap.shapes.global_proto_epoch();
            }
            RT = Some(Rt {
                vm: self,
                host: Some(host),
                fns: vec![FnState::default(); meta.fns.len()],
                calls,
                failures: vec![0; meta.guards.len()],
                recent: std::collections::VecDeque::new(),
                curious: 400,
                watching: 0,
                threw: None,
                op_depth: 0,
                look: 0,
                why_at: Vec::new(),
                work: FxHashMap::default(),
                blame: FxHashMap::default(),
                filled: Vec::new(),
                copies: FxHashMap::default(),
                atoms: vec![None; meta.names.len()],
                late: [0; 5],
                late_for: FxHashMap::default(),
                scripts: FxHashMap::default(),
                meta,
                by_place,
                table_base,
                keys_cache: FxHashMap::default(),
                last_keys: (0, 0),
                temp_keys: Vec::new(),
                temp_keys_next: 0,
                regexps: core::array::from_fn(|_| {
                    (u32::MAX, 0, 0, StringId::EMPTY, StringId::EMPTY, 0, None)
                }),
                adds: vec![(0, 0, 0); 1024],
                forin: vec![(0, 0, 0); 64],
                getters: vec![(0, 0, 0, Value::UNDEFINED); 256],
                rooted: Vec::new(),
                canon: FxHashMap::default(),
                canon_len_mask: 0,
                proto_absent: [(0, 0, u64::MAX); 256],
                typeofs: [Value::UNDEFINED; 8],
                cells: FxHashMap::default(),
                entered: 0,
                refused: 0,
                slow_ways: 0,
                came_back: Vec::new(),
                seed: 0x1234_5677 ^ stress.wrapping_mul(0x9E37_79B1),
                spacing: if stress & 1 != 0 { 61 } else { 997 },
                stress: stress != 0,
                helper_calls: [0; 24],
                trace: (real_stress == u32::MAX).then(FxHashMap::default),
            });
            *canon_len_mask() = 0;
            poke32(
                area() + AREA_STRESS,
                if stress != 0 {
                    1 + stress % 400
                } else {
                    0x7FFF_FFFF
                },
            );
        }
        refresh_array_proto(self);
        if !has_compiled {
            if live {
                MARKS_CODE.store(false, core::sync::atomic::Ordering::Relaxed);
                for body in self.chunks.resident_mut() {
                    super::mark(body, false);
                }
            }
            self.gale = State {
                mode: Mode::Off,
                counts: real_stress == u32::MAX,
                symbols: core::mem::take(&mut self.gale.symbols),
                ..State::default()
            };
            return Ok(());
        }
        RUNS_CODE.store(true, core::sync::atomic::Ordering::Relaxed);
        if live {
            self.gale_arm_live();
            let reopens = core::mem::take(&mut self.gale.reopens);
            self.gale = State {
                mode: Mode::Run,
                counts: real_stress == u32::MAX,
                symbols: core::mem::take(&mut self.gale.symbols),
                reopens,
                has_few_ctors,
                ..State::default()
            };
        } else {
            self.gale = State {
                mode: Mode::Run,
                counts: real_stress == u32::MAX,
                symbols: core::mem::take(&mut self.gale.symbols),
                has_few_ctors,
                ..State::default()
            };
        }
        if self.gale.counts {
            self.gale_mark_all();
        }
        Ok(())
    }

    /// The one string that stands for this text. Rooted, so its id never changes meaning.
    pub(crate) fn gale_canonical(&mut self, v: Value) -> Value {
        let Some(id) = v.as_string() else { return v };
        if is_canonical(id) {
            return v;
        }
        let Some(bytes) = self.heap.strings.as_latin1(id) else {
            return v;
        };
        if let [b] = *bytes
            && b < 128
        {
            return Value::from_string(StringId(u32::from(b) + 1));
        }
        if bytes.is_empty() {
            return Value::from_string(StringId::EMPTY);
        }
        let r = rt();
        if let Some(&known) = r.canon.get(bytes) {
            return Value::from_string(known);
        }
        r.canon_len_mask |= 1u64 << bytes.len().min(63);
        *canon_len_mask() = r.canon_len_mask;
        r.canon.insert(bytes.into(), id);
        canonical_set(id.0);
        r.rooted.push(v);
        v
    }

    /// Fills the environment of a function whose closure is meant to be unique.
    fn gale_bind(&mut self, f: u32, closure: ObjectId) -> bool {
        let r = rt();
        let m = &r.meta.fns[f as usize];
        let bound = unsafe { peek32(m.env + 4) };
        if bound != 0 && bound != closure.raw() {
            return false;
        }
        let header = self.heap.header(closure);
        let list_id = if header.flags & crate::heap::FLAG_INLINE_UPVALS != 0 {
            UpvalListId::from_raw(header.payload as u32).unwrap_or(UpvalListId::EMPTY)
        } else if header.payload as u32 == 0 {
            UpvalListId::EMPTY
        } else {
            match self.heap.closures.get_raw(header.payload as u32) {
                Some(data) => data.upvalues,
                None => return false,
            }
        };
        let raws: Vec<u32> = self
            .heap
            .upval_lists
            .slice(list_id)
            .iter()
            .map(|u| u.raw())
            .collect();
        for up in &m.ups {
            let Some(cell) = raws
                .get(usize::from(up.index))
                .and_then(|&raw| self.heap.upvalues.get_raw(raw))
            else {
                return false;
            };
            if cell.is_open() || self.gale.reopens.get(raws[usize::from(up.index)]) {
                return false;
            }
        }
        unsafe { poke32(m.env + 4, closure.raw()) };
        r.calls[f as usize + 2].closure = closure.raw();
        r.rooted.push(Value::from_object(closure));
        for up in m.ups.clone() {
            let raw = raws[usize::from(up.index)];
            let Some(value) = self.heap.upvalues.get_raw(raw).map(|cell| cell.value()) else {
                return false;
            };
            let slots = r.cells.entry(raw).or_default();
            slots.push((up.addr, up.expect));
            if up.expect != Expect::Any && !self.gale.watched.get(raw) {
                self.gale.watched.set(raw);
                slots
                    .iter()
                    .for_each(|slot| unsafe { poke32(slot.0 + UP_WATCHED, 1) });
            }
            unsafe {
                poke32(up.addr, cell_offset(raw));
                poke32(up.addr + UP_CELL, raw);
                poke32(up.addr + UP_WATCHED, u32::from(self.gale.watched.get(raw)));
            }
            let ok = self.gale_expected(value, up.expect);
            unsafe { poke32(up.addr + UP_OK, u32::from(ok)) };
        }
        true
    }
    fn gale_expected(&mut self, value: Value, expect: Expect) -> bool {
        let Some(id) = value.as_object() else {
            return expect == Expect::Any;
        };
        let header = self.heap.header(id);
        match expect {
            Expect::Any => true,
            Expect::Native(n) => header.kind == ObjectKind::NativeFn && header.aux_u32 == n,
            Expect::Fn(g) => {
                if header.kind != ObjectKind::Closure {
                    return false;
                }
                let Some(chunk) = crate::vm::upvalue::closure_chunk(header) else {
                    return false;
                };
                self.gale_fn_of(chunk) == g + 2 && !rt().meta.fns[g as usize].single
                    || self.gale_fn_of(chunk) == g + 2 && {
                        let bound = unsafe { peek32(rt().meta.fns[g as usize].env + 4) };
                        bound == id.raw() || (bound == 0 && self.gale_bind(g, id))
                    }
            }
        }
    }
    /// Whether the recorded visit made only a few objects with this prototype.
    pub(crate) fn gale_saw_few(&mut self, proto: ObjectId) -> bool {
        let class = vm::peek_own(self, proto, Atom::CONSTRUCTOR).and_then(Value::as_object);
        let Some(class) = class.filter(|&c| self.heap.kind_of(c) == ObjectKind::Closure) else {
            return false;
        };
        let chunk = crate::vm::upvalue::closure_chunk(self.heap.header(class));
        let known = chunk.map_or(NOT_COMPILED, |chunk| self.gale_fn_of(chunk));
        known >= 2 && rt().meta.fns[known as usize - 2].few
    }
    #[inline]
    pub(super) fn gale_fn_of(&mut self, chunk: ChunkId) -> u32 {
        match self.gale.chunk(chunk) {
            UNKNOWN_CHUNK => self.gale_resolve(chunk),
            known => known,
        }
    }

    /// Runs `callee` as compiled code when there is some, with `this` and the arguments at register
    /// `base`. The caller has stored its own pc. `SENTINEL` means that it threw.
    #[inline]
    pub(crate) fn gale_enter(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        callee: ObjectId,
        base: usize,
        argc: usize,
    ) -> Option<u64> {
        if self.heap.kind_of(callee) != ObjectKind::Closure {
            return None;
        }
        let chunk = crate::vm::upvalue::closure_chunk(self.heap.header(callee))?;
        let known = self.gale_fn_of(chunk);
        if known < 2 || self.heap.header(callee).flags & crate::heap::FLAG_CTOR != 0 {
            if let Some(t) = rt().trace.as_mut() {
                *t.entry((chunk.0.get(), 0, "interpreted")).or_default() += 1;
            }
            return None;
        }
        self.gale_enter_known(host, known - 2, callee, base, argc)
    }
    #[inline(never)]
    fn gale_enter_known(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        f: u32,
        callee: ObjectId,
        base: usize,
        argc: usize,
    ) -> Option<u64> {
        if !core::ptr::eq(self, crate::vm::slot::addr()) {
            return None;
        }
        let r = rt();
        let m = &r.meta.fns[f as usize];
        let state = &mut r.fns[f as usize];
        let depth = self.frames.len();
        // Callers may have inlined this function, which works only once its closure is known.
        if m.single && (m.entry == u32::MAX || state.off) && unsafe { peek32(m.env + 4) } == 0 {
            self.gale_bind(f, callee);
        }
        if rt().trace.is_some() && (m.entry == u32::MAX || state.off) {
            *rt()
                .trace
                .get_or_insert_default()
                .entry((state.chunk, 0, "interpreted"))
                .or_default() += 1;
        }
        let refused = if m.entry == u32::MAX {
            Some(Refused::NotBuilt)
        } else if state.off {
            Some(Refused::Off)
        } else if depth >= DEPTH_LIMIT
            || self.native_depth.saturating_add(r.op_depth) >= NESTING_LIMIT
            || base + usize::from(m.max_regs) + 300 >= REGS_CAP
        {
            Some(Refused::Deep)
        } else if m.single
            && unsafe { peek32(m.env + 4) } != callee.raw()
            && !self.gale_bind(f, callee)
        {
            Some(Refused::Closure)
        } else if argc > usize::from(m.most) {
            Some(Refused::Arguments)
        } else {
            None
        };
        if let Some(why) = refused {
            state.refused[why as usize] += 1;
            r.refused += 1;
            return None;
        }
        let params = usize::from(m.params);
        self.gale_note_regs_high(base + 1 + argc.max(params));
        for i in argc..params {
            self.regs[base + 1 + i] = Value::UNDEFINED;
        }
        let this = self.regs[base];
        if !m.strict && !m.arrow && !this.is_object() {
            if !this.is_nullish() {
                state.refused[Refused::This as usize] += 1;
                r.refused += 1;
                return None;
            }
            self.regs[base] = Value::from_object(self.global_object?);
        }
        state.entered += 1;
        r.entered += 1;
        let entry = r.table_base + m.entry;
        // Compiled code reaches the engine through these, so the compiler must treat both as
        // changed by the call.
        r.vm = self;
        let host: *mut dyn HostHooks<Vm> = host;
        r.host = Some(unsafe {
            core::mem::transmute::<*mut dyn HostHooks<Vm>, *mut (dyn HostHooks<Vm> + 'static)>(host)
        });
        // SAFETY: linking put functions of this type into the table.
        let run: extern "C" fn(u32, u32, u32) -> u64 =
            unsafe { core::mem::transmute(entry as usize) };
        if m.counts {
            unsafe { poke32(area() + AREA_ARGC, argc.min(usize::from(u16::MAX)) as u32) };
        }
        let rests = self.heap.rests(true);
        let bits = run(base as u32, depth as u32, callee.raw());
        self.heap.rests(rests);
        Some(bits)
    }
    /// A call or `new` in the interpreter: `[callee, this, arguments]` or `[callee, arguments]`
    /// from register `at.0` of the caller's frame.
    #[inline(never)]
    pub(crate) fn gale_call(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        callee: ObjectId,
        (a, argc): (u8, u8),
        construct: bool,
        resume_pc: u32,
    ) -> Option<CallOutcome> {
        let caller = self.frames.last_mut()?;
        caller.set_pc(resume_pc);
        let dest = caller.reg_base() as usize + usize::from(a);
        let mut at = dest;
        // A callee must not overwrite locals above the call window.
        if caller.is_wide() {
            let count = usize::from(argc) + if construct { 1 } else { 2 };
            at = self.register_top();
            if at + count > self.regs.len() {
                return None;
            }
            self.regs.copy_within(dest..dest + count, at);
        }
        let bits = if construct {
            self.gale_construct(host, callee, at, usize::from(argc))
        } else {
            self.gale_enter(host, callee, at + 1, usize::from(argc))
        }?;
        if bits == SENTINEL {
            return Some(match self.gale_rethrow(resume_pc - 1) {
                OpResult::Caught => CallOutcome::Caught,
                _ => CallOutcome::Unhandled,
            });
        }
        let value = Value::from_bits(bits);
        self.gale_note_regs_high(dest + 1);
        self.regs[dest] = value;
        Some(CallOutcome::Value(value))
    }
    /// A call from Rust. Its arguments go where the next frame would.
    pub(crate) fn gale_invoke(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        callee: ObjectId,
        this: Value,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        crate::vm::slot::with_slot(self, |vm| {
            let base = vm.register_top();
            vm.gale_note_regs_high(base + 1 + args.len());
            let window = vm.regs.get_mut(base..=base + args.len())?;
            window[0] = this;
            window[1..].copy_from_slice(args);
            let result = vm.gale_enter(host, callee, base, args.len());
            Some(match result? {
                SENTINEL => Err(vm.gale_take_error(host)),
                bits => Ok(Value::from_bits(bits)),
            })
        })
    }
    /// Checks once whether a built-in may call `closure` as compiled code with `this`.
    pub(crate) fn gale_prepare_callback(
        &mut self,
        closure: ObjectId,
        this: Value,
    ) -> Option<GaleCallback> {
        if !self.gale.runs() {
            return None;
        }
        if self.heap.kind_of(closure) != ObjectKind::Closure
            || self.heap.header(closure).flags & crate::heap::FLAG_CTOR != 0
        {
            return None;
        }
        let chunk = crate::vm::upvalue::closure_chunk(self.heap.header(closure))?;
        let known = self.gale_fn_of(chunk);
        if known < 2 {
            return None;
        }
        let f = known - 2;
        let r = rt();
        let m = &r.meta.fns[f as usize];
        if m.entry == u32::MAX
            || r.fns[f as usize].off
            || (m.single
                && unsafe { peek32(m.env + 4) } != closure.raw()
                && !self.gale_bind(f, closure))
        {
            return None;
        }
        let mut this = this;
        if !m.strict && !m.arrow && !this.is_object() {
            if this.is_nullish() {
                this = Value::from_object(self.global_object?);
            } else {
                return None;
            }
        }
        Some(GaleCallback {
            f,
            closure,
            this,
            params: m.params,
            max_regs: m.max_regs,
            most: m.most,
            counts: m.counts,
            entry: r.table_base + m.entry,
        })
    }
    /// Runs a prepared callback with `args`. `None` leaves the call to the interpreter.
    pub(crate) fn gale_run_callback(
        &mut self,
        cb: &GaleCallback,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        crate::vm::slot::with_slot(self, |vm| vm.gale_run_callback_in_slot(cb, host, args))
    }
    fn gale_run_callback_in_slot(
        &mut self,
        cb: &GaleCallback,
        host: &mut dyn HostHooks<Vm>,
        args: &[Value],
    ) -> Option<Result<Value, JsError>> {
        if !core::ptr::eq(self, crate::vm::slot::addr()) {
            return None;
        }
        if rt().fns[cb.f as usize].off || args.len() > usize::from(cb.most) {
            return None;
        }
        let depth = self.frames.len();
        if depth + 1 >= DEPTH_LIMIT || self.native_depth >= NESTING_LIMIT {
            return None;
        }
        let end = self.register_top();
        let base = end;
        if base + usize::from(cb.max_regs) + usize::from(cb.params) + 300 >= REGS_CAP {
            return None;
        }
        let slots = 1 + args.len().max(usize::from(cb.params));
        self.claim_registers(base + slots);
        self.regs[base] = cb.this;
        self.regs[base + 1..base + 1 + args.len()].copy_from_slice(args);
        for i in args.len()..usize::from(cb.params) {
            self.regs[base + 1 + i] = Value::UNDEFINED;
        }
        let r = rt();
        r.fns[cb.f as usize].entered += 1;
        r.entered += 1;
        let prev_vm = r.vm;
        let prev_host = r.host;
        r.vm = self;
        let host_ptr: *mut dyn HostHooks<Vm> = host;
        r.host = Some(unsafe {
            core::mem::transmute::<*mut dyn HostHooks<Vm>, *mut (dyn HostHooks<Vm> + 'static)>(
                host_ptr,
            )
        });
        let prev_threw = r.threw.take();
        if cb.counts {
            unsafe {
                poke32(
                    area() + AREA_ARGC,
                    args.len().min(usize::from(u16::MAX)) as u32,
                )
            };
        }
        // SAFETY: linking put functions of this type into the table.
        let run: extern "C" fn(u32, u32, u32) -> u64 =
            unsafe { core::mem::transmute(cb.entry as usize) };
        let rests = self.heap.rests(true);
        let bits = run(base as u32, depth as u32, cb.closure.raw());
        self.heap.rests(rests);
        if let Some(frame) = self.frames.last_mut() {
            frame.set_reg_end(end as u32);
        }
        let r = rt();
        r.threw = prev_threw;
        r.vm = prev_vm;
        r.host = prev_host;
        if bits == SENTINEL {
            let error = match self.pending_error.take() {
                Some(error) => {
                    self.pending_throw = None;
                    error
                }
                None => self.gale_take_error(host),
            };
            return Some(Err(error));
        }
        Some(Ok(Value::from_bits(bits)))
    }
    /// Runs `f` with a callback session that reuses one register window for every call.
    /// `None` leaves the whole loop to the interpreter.
    #[inline]
    pub(crate) fn gale_with_session<T>(
        &mut self,
        cb: &GaleCallback,
        host: &mut dyn HostHooks<Vm>,
        argc: usize,
        f: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, &GaleSession) -> T,
    ) -> Option<T> {
        crate::vm::slot::with_slot(self, |vm| vm.gale_with_session_in_slot(cb, host, argc, f))
    }
    fn gale_with_session_in_slot<T>(
        &mut self,
        cb: &GaleCallback,
        host: &mut dyn HostHooks<Vm>,
        argc: usize,
        f: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, &GaleSession) -> T,
    ) -> Option<T> {
        if !core::ptr::eq(self, crate::vm::slot::addr()) {
            return None;
        }
        if rt().fns[cb.f as usize].off || argc > usize::from(cb.most) {
            return None;
        }
        let depth = self.frames.len();
        if depth + 1 >= DEPTH_LIMIT || self.native_depth >= NESTING_LIMIT {
            return None;
        }
        let end = self.register_top();
        let base = end;
        let params = usize::from(cb.params);
        let slots = 1 + argc.max(params);
        if base + usize::from(cb.max_regs) + params + 300 >= REGS_CAP || base + slots >= REGS_CAP {
            return None;
        }
        self.claim_registers(base + slots);
        let session = GaleSession {
            f: cb.f,
            closure: cb.closure,
            this: cb.this,
            params: cb.params,
            counts: cb.counts,
            base,
            depth: depth as u32,
            // SAFETY: linking put functions of this type into the table.
            run: unsafe {
                let entry = cb.entry as usize;
                core::mem::transmute::<usize, extern "C" fn(u32, u32, u32) -> u64>(entry)
            },
        };
        self.gale_note_regs_high(base + slots);
        for slot in &mut self.regs[base..base + slots] {
            *slot = Value::UNDEFINED;
        }
        self.regs[base] = cb.this;
        let frame = (!self.frames.is_empty()).then(|| self.frames.len() - 1);
        let r = rt();
        let prev_vm = r.vm;
        let prev_host = r.host;
        let prev_threw = r.threw.take();
        let prev_rests = self.heap.rests(true);
        let guard = SessionGuard {
            vm: self as *mut Vm,
            frame,
            end,
            prev_vm,
            prev_host,
            prev_threw,
            prev_rests,
        };
        r.vm = self;
        let host_ptr: *mut dyn HostHooks<Vm> = host;
        r.host = Some(unsafe {
            core::mem::transmute::<*mut dyn HostHooks<Vm>, *mut (dyn HostHooks<Vm> + 'static)>(
                host_ptr,
            )
        });
        let result = f(self, host, &session);
        drop(guard);
        Some(result)
    }
    /// Calls the callback of `s` with two arguments in its session window.
    /// `None` leaves the call to the interpreter.
    #[inline]
    pub(crate) fn gale_call_2(
        &mut self,
        s: &GaleSession,
        host: &mut dyn HostHooks<Vm>,
        left: Value,
        right: Value,
    ) -> Option<Result<Value, JsError>> {
        let r = rt();
        if r.fns[s.f as usize].off {
            return None;
        }
        if self.pending_throw.is_some() || self.pending_error.is_some() {
            self.pending_throw = None;
            self.pending_error = None;
        }
        let win = &mut self.regs[s.base..s.base + 3];
        win[0] = s.this;
        win[1] = left;
        win[2] = right;
        for i in 2..usize::from(s.params) {
            self.regs[s.base + 1 + i] = Value::UNDEFINED;
        }
        if s.counts {
            unsafe { poke32(area() + AREA_ARGC, 2) };
        }
        r.fns[s.f as usize].entered += 1;
        r.entered += 1;
        let bits = (s.run)(s.base as u32, s.depth, s.closure.raw());
        rt().threw = None;
        if bits == SENTINEL {
            let error = match self.pending_error.take() {
                Some(error) => {
                    self.pending_throw = None;
                    error
                }
                None => self.gale_take_error(host),
            };
            return Some(Err(error));
        }
        Some(Ok(Value::from_bits(bits)))
    }
    /// Calls the callback of `s` with three arguments in its session window.
    /// `None` leaves the call to the interpreter.
    #[inline]
    pub(crate) fn gale_call_3(
        &mut self,
        s: &GaleSession,
        host: &mut dyn HostHooks<Vm>,
        a0: Value,
        a1: Value,
        a2: Value,
    ) -> Option<Result<Value, JsError>> {
        let r = rt();
        if r.fns[s.f as usize].off {
            return None;
        }
        if self.pending_throw.is_some() || self.pending_error.is_some() {
            self.pending_throw = None;
            self.pending_error = None;
        }
        let win = &mut self.regs[s.base..s.base + 4];
        win[0] = s.this;
        win[1] = a0;
        win[2] = a1;
        win[3] = a2;
        for i in 3..usize::from(s.params) {
            self.regs[s.base + 1 + i] = Value::UNDEFINED;
        }
        if s.counts {
            unsafe { poke32(area() + AREA_ARGC, 3) };
        }
        r.fns[s.f as usize].entered += 1;
        r.entered += 1;
        let bits = (s.run)(s.base as u32, s.depth, s.closure.raw());
        rt().threw = None;
        if bits == SENTINEL {
            let error = match self.pending_error.take() {
                Some(error) => {
                    self.pending_throw = None;
                    error
                }
                None => self.gale_take_error(host),
            };
            return Some(Err(error));
        }
        Some(Ok(Value::from_bits(bits)))
    }
    /// Calls the callback of `s` with four arguments in its session window.
    /// `None` leaves the call to the interpreter.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn gale_call_4(
        &mut self,
        s: &GaleSession,
        host: &mut dyn HostHooks<Vm>,
        a0: Value,
        a1: Value,
        a2: Value,
        a3: Value,
    ) -> Option<Result<Value, JsError>> {
        let r = rt();
        if r.fns[s.f as usize].off {
            return None;
        }
        if self.pending_throw.is_some() || self.pending_error.is_some() {
            self.pending_throw = None;
            self.pending_error = None;
        }
        let win = &mut self.regs[s.base..s.base + 5];
        win[0] = s.this;
        win[1] = a0;
        win[2] = a1;
        win[3] = a2;
        win[4] = a3;
        for i in 4..usize::from(s.params) {
            self.regs[s.base + 1 + i] = Value::UNDEFINED;
        }
        if s.counts {
            unsafe { poke32(area() + AREA_ARGC, 4) };
        }
        r.fns[s.f as usize].entered += 1;
        r.entered += 1;
        let bits = (s.run)(s.base as u32, s.depth, s.closure.raw());
        rt().threw = None;
        if bits == SENTINEL {
            let error = match self.pending_error.take() {
                Some(error) => {
                    self.pending_throw = None;
                    error
                }
                None => self.gale_take_error(host),
            };
            return Some(Err(error));
        }
        Some(Ok(Value::from_bits(bits)))
    }
    /// `new callee(...)` with the arguments from `base + 1`; `base` receives the instance.
    pub(crate) fn gale_construct(
        &mut self,
        host: &mut dyn HostHooks<Vm>,
        callee: ObjectId,
        base: usize,
        argc: usize,
    ) -> Option<u64> {
        if self.heap.kind_of(callee) != ObjectKind::Closure {
            return None;
        }
        let chunk = crate::vm::upvalue::closure_chunk(self.heap.header(callee))?;
        let known = self.gale_fn_of(chunk);
        if known < 2 || rt().meta.fns[known as usize - 2].entry == u32::MAX {
            return None;
        }
        // Constructors of derived classes are never compiled.
        if !vm::closure_can_construct(self, callee) {
            return None;
        }
        let proto =
            vm::fast_prototype(self, callee, self.atom_prototype)?.or(self.intrinsics.object_proto);
        let (instance, sampled) = vm::instance::create(self, proto);
        self.gale_note_regs_high(base + 1);
        self.regs[base] = instance;
        let bits = self.gale_enter_known(host, known - 2, callee, base, argc)?;
        if bits != SENTINEL && sampled != 0 {
            vm::instance::learn(self, instance);
        }
        Some(if bits == SENTINEL || Value::from_bits(bits).is_object() {
            bits
        } else {
            instance.to_bits()
        })
    }
    /// After a compiled callee threw into interpreted code whose frame is on top.
    pub(crate) fn gale_rethrow(&mut self, pc: u32) -> OpResult {
        self.pending_error = None;
        vm::propagate(self, pc)
    }
    pub(crate) fn gale_take_error(&mut self, host: &mut dyn HostHooks<Vm>) -> JsError {
        let thrown = self.pending_throw.take().unwrap_or(Value::UNDEFINED);
        vm::thrown_to_error(self, host, thrown)
    }

    /// Counters and the most frequent fallbacks, as text.
    pub fn gale_stats(&self) -> String {
        if self.gale.mode == Mode::Learn {
            return super::profile::coverage(self);
        }
        let Some(r) = rt_opt() else {
            return "off".into();
        };
        let deopts = r.failures.iter().sum::<u32>() - r.slow_ways;
        let mut out = format!(
            "entered {} refused {} fallbacks {deopts} functions {} off {} slow {}\n",
            r.entered,
            r.refused,
            r.meta.entries,
            r.fns.iter().filter(|f| f.off).count(),
            r.slow_ways
        );
        let (_, compiled, bytes) = self.lazy_run_stats();
        out.push_str(&format!(
            "compiled late: {compiled} functions of {bytes} bytes; although compiled by Gale: {} \
             for an instruction, {} for a fallback, {} for a handler, {} to know the function, \
             {} for a stack trace\n",
            r.late[0], r.late[1], r.late[2], r.late[3], r.late[4]
        ));
        let mut ops: Vec<_> = r.late_for.iter().collect();
        ops.sort_unstable_by_key(|x| core::cmp::Reverse(x.1));
        out.push_str(&format!("late for {ops:?}\n"));
        out.push_str(&format!("helpers {:?}\n", r.helper_calls));
        if let Some(t) = &r.trace {
            let mut merged: FxHashMap<(u32, u32, String), u32> = FxHashMap::default();
            let mut natives: FxHashMap<&str, u32> = FxHashMap::default();
            for ((_, _, w), n) in t.iter().filter(|x| x.0.2.starts_with("native")) {
                *natives.entry(w).or_default() += n;
            }
            let mut natives: Vec<_> = natives.into_iter().collect();
            natives.sort_unstable_by_key(|x| core::cmp::Reverse(x.1));
            for (w, n) in natives.into_iter().take(40) {
                out.push_str(&format!("{w} {n}\n"));
            }
            for ((c, pc, w), n) in t.iter().filter(|x| !x.0.2.starts_with("native")) {
                *merged.entry((*c, *pc, (*w).to_owned())).or_default() += n;
            }
            let mut list: Vec<_> = merged.into_iter().collect();
            list.sort_unstable_by_key(|x| core::cmp::Reverse(x.1));
            for ((c, pc, w), n) in list
                .into_iter()
                .enumerate()
                .filter(|(i, x)| *i < 60 || x.0.2 == "interpreted" || x.0.2.starts_with("write"))
                .map(|(_, x)| x)
                .take(160)
            {
                let body = ChunkId::new_checked(c)
                    .and_then(|c| self.chunks.get(c))
                    .and_then(|c| c.as_resident());
                let (name, span) = body.map_or(("?", (0, 0)), |b| {
                    (
                        self.atoms.resolve(b.name).unwrap_or("-"),
                        (b.source_span.start, b.source_span.end),
                    )
                });
                out.push_str(&format!(
                    "site {n} {name}[{}..{}] before {pc} {w}\n",
                    span.0, span.1
                ));
            }
        }
        let mut list: Vec<(u32, usize)> = r.failures.iter().copied().zip(0..).collect();
        list.retain(|x| x.0 > 0);
        list.sort_unstable_by(|a, b| b.cmp(a));
        for (n, i) in list
            .into_iter()
            .take(if self.gale.counts { usize::MAX } else { 40 })
        {
            let g = &r.meta.guards[i];
            let m = &r.meta.fns[g.f as usize];
            out.push_str(&format!(
                "failed {n} {}[{}..{}]@{} {}\n",
                m.name, m.start, m.end, g.pc, g.why
            ));
        }
        for (deopt, guard) in &r.recent {
            let place = |f: &DeoptFrame| {
                let m = &r.meta.fns[f.f as usize];
                format!("{}[{}..{}]@{}+{}", m.name, m.start, m.end, f.pc, f.win)
            };
            let frames = r.meta.deopts[*deopt as usize].frames.iter().map(place);
            let frames: Vec<_> = frames.collect();
            let why = r.meta.guards.get(*guard as usize).map_or("?", |g| &g.why);
            out.push_str(&format!("recent {} {why}\n", frames.join(" > ")));
        }
        out.push_str(&self.gale_work());
        for (f, s) in r.meta.fns.iter().zip(&r.fns) {
            if s.refused != [0; 6] {
                out.push_str(&format!(
                    "fn {}[{}..{}] entered {} fallbacks {} refused {:?}\n",
                    f.name, f.start, f.end, s.entered, s.deopts, s.refused
                ));
            }
        }
        out
    }
}

/// Where a cell keeps its bits, counted from the start of the arena.
fn cell_offset(raw: u32) -> u32 {
    raw * size_of::<Option<UpvalueCell>>() as u32 + inside(UpvalueCell::default())
}
/// The number of a function's chunk is free for other code.
pub(super) fn forget_chunk(f: u32, id: ChunkId) {
    let r = rt();
    if r.fns[f as usize].chunk == id.0.get() {
        r.fns[f as usize].chunk = 0;
        unsafe { poke32(r.meta.fns[f as usize].env, u32::MAX) };
    }
}
/// Helpers that find all live values in registers and frames wake the collector of stress builds,
/// which rests while compiled code keeps values to itself.
pub(super) struct Awake(bool);
pub(super) fn awake() -> Awake {
    Awake(vm().heap.rests(false))
}
impl Drop for Awake {
    fn drop(&mut self) {
        vm().heap.rests(self.0);
    }
}
#[cold]
pub(super) fn empty_places() {
    super::RELIES.store(false, core::sync::atomic::Ordering::Relaxed);
    for at in rt_opt().map(|r| r.filled.drain(..)).into_iter().flatten() {
        unsafe { poke64(at, NO_WAY) };
    }
}
fn free_place(at: u32, n: u32) -> Option<u32> {
    (0..n).find(|k| unsafe { peek32(at + 8 + 16 * k) } == NO_WAY as u32)
}
/// Remembers `word` and `value` in one of `n` places from `at`, which a counter precedes, until a
/// prototype changes.
fn fill_place(at: u32, n: u32, word: u64, value: u64) {
    let place = |k: u32| at + 8 + 16 * k;
    unsafe {
        let free = free_place(at, n);
        if let Some(k) = free {
            rt().filled.push(place(k));
            super::RELIES.store(true, core::sync::atomic::Ordering::Relaxed);
        }
        let k = free.unwrap_or_else(|| {
            // More objects than places take turns.
            let turn = peek32(at);
            poke32(at, turn.wrapping_add(1));
            turn % n
        });
        poke64(place(k), word);
        poke64(place(k) + 8, value);
    }
}
/// A variable that compiled code has a copy of was written, declared again or removed.
#[cold]
#[inline(never)]
pub(crate) fn global_changed(slot: u16) {
    if let Some(at) = rt_opt().and_then(|r| r.copies.remove(&slot)) {
        unsafe { poke32(at, 0) };
    }
}
/// The embedder exchanges the bindings, so none has a place any more.
#[cold]
pub(crate) fn globals_have_names(vm: &Vm) {
    let Some(r) = rt_opt().filter(|_| vm.gale.runs()) else {
        return;
    };
    set_global_cache_clear();
    for &(_, at, changes) in &r.meta.globals {
        unsafe { poke32(at, if changes { NO_PLACE } else { 0 }) };
    }
}
/// A watched cell was written: calls through it must look again.
#[cold]
#[inline(never)]
pub(crate) fn cell_written(vm: &mut Vm, raw: u32) {
    let Some(value) = vm.heap.upvalues.get_raw(raw).map(|cell| cell.value()) else {
        return;
    };
    let slots = rt().cells.get(&raw).cloned().unwrap_or_default();
    for (addr, expect) in slots {
        if expect != Expect::Any {
            let ok = vm.gale_expected(value, expect);
            unsafe { poke32(addr + UP_OK, u32::from(ok)) };
        }
    }
}
/// Two canonical strings with different ids have different texts.
#[inline]
fn is_canonical(id: StringId) -> bool {
    !id.is_gc_managed() || canonical_get(id.0)
}
pub(super) fn visit_roots(visit: &mut impl FnMut(Value)) {
    let Some(r) = rt_opt() else { return };
    r.rooted
        .iter()
        .chain(&r.typeofs)
        .copied()
        .for_each(&mut *visit);
    r.keys_cache
        .values()
        .chain(r.temp_keys.iter())
        .flat_map(|k| &k.values)
        .copied()
        .for_each(visit);
}
