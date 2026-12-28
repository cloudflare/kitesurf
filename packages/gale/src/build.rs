// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compiles hot functions: one forward pass per function builds values and blocks. What the profile
//! saw becomes an assumption, and a guard that fails writes the live registers back so that the
//! interpreter resumes there. Registers become Wasm locals. Facts (types, shapes, loaded fields,
//! what memory already holds) flow along the pass, so a check happens once.

mod bytes;
mod calls;
mod compare;
mod driver;
mod flow;
mod frames;
mod index;
mod intrinsics;
mod ops;
mod props;
mod stubs;

use driver::pays_inlined;
pub use driver::{Output, compile, compile_live, compile_profile};
use flow::push_into;

use std::collections::BTreeMap;
use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::code::{self, Arith, Bit, Code, Flow, Ins, Regs};
use super::emit::*;
use super::profile::*;
use super::rt::{
    Abs, CLEAN, DeoptFrame, DeoptMeta, EXTENSIBLE, Expect, FnMeta, Guard, IS_PROTO, Meta, UpSlot,
    fingerprint,
};
use super::*;
use wind::compiler::bytecode::*;
use wind::heap::{ObjectKind, SlabClass};
use wind::shape::PropertyFlags;
use wind::value::*;
use wind::vm::Vm;

/// Compiler features, so that each step can be measured on its own.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Compiled functions call each other without the interpreter's call path.
    pub direct: bool,
    /// Keep what a check proved until something can change it.
    pub facts: bool,
    pub inline: bool,
    /// Common builtins, keyed reads and writes, `for...in`, dictionaries and arrays without the
    /// engine's general path.
    pub alloc: bool,
    /// Allocate objects inside compiled code, for literals and constructors.
    pub objects: bool,
    pub stress: bool,
    /// Experiment, not correct: leave out the checks that never failed, to see what they cost.
    pub bare: bool,
    /// Compile paths that visit 1 never took too, with the engine doing the work, instead of
    /// falling back there.
    pub cold: bool,
    pub inline_len: usize,
    pub inline_total: usize,
    /// Write bytecode into the log.
    pub dump: bool,
    /// Experiment: every failed guess leaves for the interpreter.
    pub leave: bool,
    /// Experiment: compile every function for several closures.
    pub multi: bool,
    /// Count fallbacks by the guard that failed, not by the point where the interpreter resumes.
    pub diagnose: bool,
    /// For tests: every second function, from this one on, only hands its calls to the
    /// interpreter, as those do for which there is no room.
    pub refuse: Option<usize>,
    /// To find a bad function: compile only this many of the hottest, from the first number on.
    pub only: (usize, usize),
    /// In how many visits a function has to save what V8 spends to compile it. Without it, all
    /// functions are compiled.
    pub visits: Option<u64>,
    /// Which functions the optimizer works on: those with a position below this.
    pub improve: usize,
    /// Take the first round out of inner loops.
    pub peel: bool,
}
impl Options {
    pub fn from_bits(bits: u32) -> Self {
        let on = |b: u32| bits >> b & 1 != 0;
        Self {
            direct: on(0),
            facts: on(1),
            inline: on(2),
            alloc: on(3),
            objects: on(3) && !on(7),
            stress: on(4),
            inline_len: 140,
            inline_total: 460,
            cold: bits >> 20 == 0xFFF,
            bare: bits >> 20 == 0xFFE,
            refuse: [0xFFC, 0xFFD].iter().position(|&n| bits >> 20 == n),
            visits: (bits >> 20 == 0).then_some(10),
            dump: on(5),
            leave: on(18),
            multi: on(19),
            diagnose: on(6),
            peel: bits >> 20 != 0xFFA,
            improve: if bits >> 20 == 0xFFB {
                (bits >> 8 & 0x3FF) as usize
            } else {
                usize::MAX
            },
            only: (
                if bits >> 20 == 0xFFB {
                    0
                } else {
                    (bits >> 8 & 0x3FF) as usize
                },
                if bits >> 20 >= 0xFFA {
                    0
                } else {
                    (bits >> 20) as usize
                },
            ),
        }
    }
}

impl Options {
    fn improves(&self, f: usize) -> bool {
        f < self.improve
    }
}

type V = u32;
/// Shape id and header flags, kind and inline capacity: what V8 would call a map.
type M = (u32, u32);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rep {
    Tagged,
    Int,
    F64,
    Bool,
    /// An object's id.
    Obj,
}
impl Rep {
    fn wasm(self) -> u8 {
        match self {
            Rep::Tagged => I64,
            Rep::F64 => F64,
            _ => I32,
        }
    }
}
#[derive(Clone, Debug)]
enum Def {
    Plain,
    Const(u64),
    /// A canonical string: where it is loaded from, and its text.
    Str(u32, Rc<str>),
    TypeOf(V),
    /// Value of an upvalue slot of a unique closure.
    Up(usize, usize),
    /// `a === b`, or its negation.
    Same(V, V, bool),
    /// What `Object.keys` returned, as long as nothing needs the array itself. The local holds the
    /// record of names.
    Keys(u32),
    /// An array literal or `Array(0)` kept unallocated until it escapes. `cell` is the shared
    /// scratch address where its elements are written before `h_array_mem` (0 when empty).
    VirtualArray(Box<[V]>, u32),
    /// The pieces of `text.split(sep)`, kept unallocated until an index reads one or it escapes.
    VirtualSplit {
        text: V,
        sep: V,
    },
    /// An ordinary object literal kept unallocated until it escapes. `props` are inline slots
    /// `0..props.len()` matching `shape`; `cell` is the shared scratch address for cold deopts.
    VirtualObj {
        class: u8,
        shape: u32,
        proto: u32,
        props: Box<[(Rc<str>, V)]>,
        cell: u32,
    },
    /// A RegExp literal kept unallocated until it escapes. `reject` holds compile-time
    /// `(min_len, first_lo, first_hi)` ASCII fast-reject masks when anchored at start.
    VirtualRegExp {
        pat: u16,
        flags: u16,
        reject: Option<(u32, u64, u64)>,
        global: bool,
    },
    /// A match result kept as capture `index`, or null when no match; `val` holds its raw value.
    VirtualMatchCap {
        index: u32,
        val: V,
    },
    /// A closure kept unallocated until it escapes. `ups` are captured values by upvalue index.
    VirtualClosure {
        chunk: u32,
        child_index: u16,
        parent_cl: u32,
        ups: Box<[Option<V>]>,
    },
    /// A bound function kept unallocated until it escapes.
    VirtualBoundFn {
        target: V,
        this_arg: V,
        args: Box<[V]>,
    },
    /// A `for...in` in progress: object, local with the record of names, local with the position.
    ForIn {
        obj: V,
        rec: u32,
        at: u32,
    },
    /// The value's type is among these; objects only when callable (1) or not (2), if that matters
    /// (0). `LOOSE` for a test that `document.all` passes too.
    IsType(V, u16, u8, bool),
}
#[derive(Clone, Debug)]
struct Val {
    rep: Rep,
    local: u32,
    ty: u16,
    def: Def,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ArrayKind {
    Int = 0,
    Float = 1,
    Values = 2,
}
impl ArrayKind {
    fn from_target(t: &Target) -> Option<Self> {
        match *t {
            Target::Native(0) => Some(Self::Int),
            Target::Native(1) => Some(Self::Float),
            Target::Native(2) => Some(Self::Values),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TypedKind {
    Int8 = 0,
    Uint8 = 1,
    Uint8Clamped = 2,
    Int16 = 3,
    Uint16 = 4,
    Int32 = 5,
    Uint32 = 6,
    Float32 = 7,
    Float64 = 8,
}
impl TypedKind {
    fn from_target(t: &Target) -> Option<Self> {
        match *t {
            Target::Native(10) => Some(Self::Int8),
            Target::Native(11) => Some(Self::Uint8),
            Target::Native(12) => Some(Self::Uint8Clamped),
            Target::Native(13) => Some(Self::Int16),
            Target::Native(14) => Some(Self::Uint16),
            Target::Native(15) => Some(Self::Int32),
            Target::Native(16) => Some(Self::Uint32),
            Target::Native(17) => Some(Self::Float32),
            Target::Native(18) => Some(Self::Float64),
            _ => None,
        }
    }
    fn shift(self) -> u8 {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 0,
            Self::Int16 | Self::Uint16 => 1,
            Self::Int32 | Self::Uint32 | Self::Float32 => 2,
            Self::Float64 => 3,
        }
    }
    fn is_int(self) -> bool {
        (self as u8) <= (Self::Int32 as u8)
    }
}

/// A DataView accessor's element kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DvKind {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}
impl DvKind {
    /// Width of the element in bytes.
    fn width(self) -> u32 {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }
    /// Whether `get*` yields a small signed or unsigned integer, not a number.
    fn int(self) -> bool {
        matches!(
            self,
            Self::I8 | Self::U8 | Self::I16 | Self::U16 | Self::I32
        )
    }
    /// Whether the accessor reads or writes an IEEE float.
    fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    Inline(u32),
    Over(u32),
}
/// Key of a remembered load: a slot of an object, or an upvalue cell (`obj` is `CELL`).
type LKey = (V, u32);
/// A TypedArray's kind, writable flag, data pointer and length.
type TypedInfo = (Option<(TypedKind, bool, u32)>, u32);
const CELL: V = V::MAX;
/// The same for a top-level variable, by its address in the area.
const GLOBAL: V = V::MAX - 1;

#[derive(Clone, Debug, Default)]
struct State {
    regs: Vec<V>,
    ty: BTreeMap<V, u16>,
    truth: BTreeMap<V, bool>,
    maps: BTreeMap<V, Vec<M>>,
    loads: BTreeMap<LKey, V>,
    addrs: BTreeMap<V, u32>,
    over: BTreeMap<V, u32>,
    /// Kind, data pointer (when known) and length of an array's elements.
    arrays: BTreeMap<V, (Option<(ArrayKind, u32)>, u32)>,
    /// Kind, writable flag, data pointer (when known) and length of a TypedArray.
    typed: BTreeMap<V, TypedInfo>,
    homes: BTreeMap<u32, V>,
    cells: bool,
    p: bool,
    fp: bool,
    pushed: usize,
    pcs: Vec<Option<u32>>,
    flen: Option<usize>,
    ckpt: Option<u32>,
    /// Objects whose writes the collector need not hear about: made or reported since the last
    /// point where it can run.
    fresh: std::collections::BTreeSet<V>,
    oks: Vec<u32>,
    /// Values known to be closures of a function that has several.
    instances: BTreeMap<V, usize>,
    /// For a string, the constant with the same text or the string itself. Entries that name
    /// themselves are such constants.
    canon: BTreeMap<V, V>,
    /// Names taken from a record of names: locals with the record and the position in it.
    names: BTreeMap<V, (u32, u32)>,
    /// Lists of upvalue numbers of such closures.
    ups: BTreeMap<u32, u32>,
}

impl State {
    /// Something was allocated, so the cells may have moved.
    fn moved(&mut self) {
        self.cells = false;
        self.addrs.clear();
        self.over.clear();
    }
}

/// No destination for a return value, as a setter ignores it. Same as Wind's frame sentinel.
pub(super) const NO_RET: u16 = u16::MAX;

struct Frame {
    f: usize,
    code: Rc<Code>,
    win: u32,
    /// The caller's registers while this frame runs, and which of them it still needs.
    saved: Vec<V>,
    saved_live: Regs,
    resume: u32,
    ret: u16,
    construct: bool,
    /// How many arguments the call passed, if the function asks.
    given: Option<V>,
    /// The running closure, when its function has several.
    closure: Option<V>,
    /// Captured upvalues of an inlined virtual closure, by upvalue index.
    pub(super) virtual_ups: Option<Box<[Option<V>]>>,
    /// Position of the block being compiled, to tell which loops it is in.
    rank: usize,
}
impl Frame {
    /// The registers that the interpreter needs to go on at `pc`. It returns the instance of a
    /// constructor, which the bytecode may not read any more.
    fn live_at(&self, pc: usize) -> Regs {
        let mut live = self.code.live_at(pc);
        if self.construct {
            live.add(0);
        }
        live
    }
}
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Stub {
    Unwind,
    Finished,
    Deopt {
        desc: u32,
        spills: Vec<(u32, V)>,
        closures: Vec<(u32, V)>,
    },
    /// Notes which guard failed, then goes on in another stub.
    Failed {
        guard: u32,
        then: u32,
    },
}

pub struct Fun {
    body: ChunkBody,
    code: Option<Rc<Code>>,
    profile: FnProfile,
    /// Text of the names and strings that the bytecode refers to. Strings with half a surrogate
    /// pair have none.
    ic_names: Vec<Option<Rc<str>>>,
    atom_names: Vec<Rc<str>>,
    strings: FxHashMap<usize, Rc<str>>,
    /// See `FnMeta::by_code`.
    by_code: bool,
    meta: Option<usize>,
    /// Position in the module, when compiled.
    index: Option<usize>,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Intrinsic {
    ObjectIs,
    ObjectAssign,
    ObjectDefineProperty,
    ObjectKeys,
    OwnSymbols,
    /// `Object.values` (1) or `Object.entries` (2), by mode.
    ObjCollect(u8),
    HasOwn,
    ObjToString,
    /// `Object.prototype.valueOf`.
    ObjValueOf,
    /// `Object.isExtensible` (0), `Object.isFrozen` (1) or `Object.isSealed` (2), by mode.
    ObjState(u8),
    Call,
    Apply,
    Bind,
    IsArray,
    NumberIsFinite,
    NumberIsNaN,
    NumToString,
    IsFinite,
    ParseFloat,
    ParseInt,
    JsonParse,
    /// `new Array`, which does the same without `new`.
    NewArray,
    Push,
    MapGet,
    MapHas,
    MapSet,
    MapDelete,
    SetHas,
    SetAdd,
    SetDelete,
    WeakMapGet,
    WeakMapHas,
    WeakMapSet,
    NumIdentity,
    DateGetTime,
    /// `Date.prototype.get*` or `getUTC*` by field (`0..=15`), or `getTimezoneOffset` (16).
    DateGet(u8),
    DateSetTime,
    DateToIso,
    Concat,
    ArrayJoin,
    Pop,
    /// `Array.prototype.shift`.
    ArrayShift,
    /// `Array.prototype.unshift`.
    ArrayUnshift,
    /// `Array.prototype.reverse`.
    ArrayReverse,
    /// `Array.prototype.fill`.
    ArrayFill,
    CharAt,
    CharCodeAt,
    StrIndexOf,
    StrIncludes,
    StrStartsWith,
    StrEndsWith,
    StrSlice,
    StrSubstring,
    StrSubstr,
    StrReplace,
    StrToLower,
    StrToUpper,
    StrSplit,
    StrMatch,
    StrSearch,
    RegExpTest,
    RegExpExec,
    FromCharCode,
    Math(MathOp),
    MathPow,
    /// `Math.*` unary functions, by opcode.
    MathUnary(u8),
    MathAtan2,
    /// An array method that calls back.
    Each(u8),
    /// `Map.prototype.forEach` (true) or `Set.prototype.forEach` (false).
    CollForEach(bool),
    /// `Array.prototype.keys`, `values` or `entries`, by kind.
    ArrayIter(u8),
    ArrayIterNext,
    ArraySlice,
    ArraySplice,
    /// `Array.prototype.indexOf` (false) or `includes` (true).
    ArrayIndexOf(bool),
    /// `encodeURIComponent`, `encodeURI`, `decodeURIComponent` or `decodeURI`, by mode.
    UriOp(u8),
    /// `String.prototype.trim`, `trimStart` or `trimEnd`, by mode.
    StrTrim(u8),
    StrLastIndexOf,
    /// `String.prototype.toString` and `valueOf` on a string.
    StrIdentity,
    /// `Boolean.prototype.valueOf` on a boolean.
    BoolIdentity,
    /// `Boolean.prototype.toString` on a boolean.
    BoolToString,
    StringCtor,
    BoolCtor,
    NumberCtor,
    /// `MapIterator.prototype.next` (true) or `SetIterator.prototype.next` (false).
    CollIterNext(bool),
    /// `DataView.prototype.get*`, by kind.
    DataViewGet(DvKind),
    /// `DataView.prototype.set*`, by kind.
    DataViewSet(DvKind),
}

/// Functions of numbers that Wasm has instructions for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MathOp {
    Floor,
    Ceil,
    Trunc,
    Abs,
    Sqrt,
    Max,
    Min,
    Imul,
    IsNan,
    Round,
    Fround,
    Clz32,
    Sign,
}

struct Cx<'a> {
    vm: &'a mut Vm,
    abs: Abs,
    el: ElementsLayout,
    opt: Options,
    hints: Option<&'a Hints>,
    funs: Vec<Rc<std::cell::RefCell<Fun>>>,
    /// Shapes of the profile that were needed so far, and how to make the others.
    shape_ids: Vec<Option<ShapeId>>,
    shape_paths: Vec<Option<ShapePath>>,
    meta: Meta,
    area_next: u32,
    /// Shared scratch address for materializing virtual arrays, made on first use.
    array_scratch: Option<u32>,
    /// Shared 8-byte scratch address for byte-swapped floats, made on first use.
    dv_scratch: Option<u32>,
    /// Shared 64-byte scratch address for virtual closures, made on first use.
    closure_scratch: Option<u32>,
    /// Shared 32-byte scratch address for virtual bound arguments, made on first use.
    bind_scratch: Option<u32>,
    /// The function of each chunk.
    by_chunk: FxHashMap<u32, usize>,
    intrinsics: FxHashMap<u32, Intrinsic>,
    /// The number of `Function.prototype.apply`.
    apply: Option<u32>,
    descs: FxHashMap<String, u32>,
    guard_ids: FxHashMap<Guard, u32>,
    names: FxHashMap<Rc<str>, u32>,
    /// Numbers of the questions that the optimizer remembers answers to.
    questions: FxHashMap<(Question, u32, u32), u32>,
    /// Top-level variables: number in the link data and address.
    globals: FxHashMap<Rc<str>, (u32, u32, bool)>,
    /// How often the recorded visit wrote each of them.
    writes: FxHashMap<Rc<str>, u64>,
    /// Loops that turned out to run other code, by function and header.
    impure: std::collections::HashSet<(usize, usize)>,
    log: Vec<String>,
    /// What calls of a built-in without a shortcut can do, by its number.
    quiet: Vec<(engine::Quiet, u16)>,
    /// The number of the module's function `call_any`.
    call_any: u32,
}
#[derive(Clone, Copy, Debug)]
struct ElementsLayout {
    tag: u32,
    ptr: u32,
    len: u32,
    cap: u32,
    i32s: u8,
    f64s: u8,
    values: u8,
    inline_i32: u8,
    inline_i32_len: u32,
    inline_i32_data: u32,
    inline_val: u8,
    inline_val_data: u32,
}
impl ElementsLayout {
    fn tag_of(self, kind: ArrayKind) -> u32 {
        u32::from(match kind {
            ArrayKind::Int => self.i32s,
            ArrayKind::Float => self.f64s,
            ArrayKind::Values => self.values,
        })
    }
}
/// Where `Option<ElementsKind>` keeps its tag, data pointer and length, read off real instances.
fn elements_layout() -> ElementsLayout {
    use wind::heap::ElementsKind as E;
    let mut v = Vec::with_capacity(77);
    v.extend([Value::UNDEFINED; 13]);
    let mut n: Vec<i32> = Vec::with_capacity(77);
    n.extend([5; 13]);
    let mut f: Vec<f64> = Vec::with_capacity(77);
    f.extend([5.0; 13]);
    let (vp, np, fp) = (
        v.as_ptr() as usize as u32,
        n.as_ptr() as usize as u32,
        f.as_ptr() as usize as u32,
    );
    let a = Some(E::PackedValues(v));
    let b = Some(E::PackedI32(n));
    let c = Some(E::PackedF64(f));
    let d = Some(E::Empty);
    let il = Some(E::InlineI32 {
        len: 2,
        data: [0x1122_3344, 0x5566_7788, 0],
    });
    let iv = Some(E::InlineValue(Value::from_i32(0x1357_2468)));
    let mut v2 = Vec::with_capacity(41);
    v2.extend([Value::UNDEFINED; 7]);
    let a2 = Some(E::PackedValues(v2));
    let bytes = |e: &Option<E>| -> Vec<u8> {
        // SAFETY: reads the storage of a live value of known size.
        unsafe {
            core::slice::from_raw_parts(e as *const Option<E> as *const u8, size_of::<Option<E>>())
        }
        .to_vec()
    };
    let raws = [&a, &b, &c, &d, &il, &iv].map(bytes);
    let a2raw = bytes(&a2);
    let (tag, tags) = (0..size_of::<Option<E>>())
        .find_map(|off| {
            let mut here = [0u8; 6];
            for (k, raw) in raws.iter().enumerate() {
                let byte = raw[off];
                if here[..k].contains(&byte) {
                    return None;
                }
                here[k] = byte;
            }
            (a2raw[off] == here[0]).then_some((off, here))
        })
        .unwrap_or((0, [0; 6]));
    let find4 = |raw: &[u8], x: u32| {
        raw.windows(4)
            .position(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]) == x)
            .unwrap_or(0) as u32
    };
    let (ptr, len) = (find4(&raws[0], vp), find4(&raws[0], 13));
    let cap = find4(&raws[0], 77);
    debug_assert!(find4(&raws[1], np) == ptr && find4(&raws[2], fp) == ptr);
    debug_assert!(find4(&raws[1], 13) == len && find4(&raws[2], 13) == len);
    debug_assert!(find4(&raws[1], 77) == cap && find4(&raws[2], 77) == cap);
    let il_base = core::ptr::from_ref(&il) as usize;
    let (inline_i32_len, inline_i32_data) = match &il {
        Some(E::InlineI32 { len, data }) => (
            (core::ptr::from_ref(len) as usize - il_base) as u32,
            (core::ptr::from_ref(data) as usize - il_base) as u32,
        ),
        _ => (0, 0),
    };
    let iv_base = core::ptr::from_ref(&iv) as usize;
    let inline_val_data = match &iv {
        Some(E::InlineValue(val)) => (core::ptr::from_ref(val) as usize - iv_base) as u32,
        _ => 0,
    };
    ElementsLayout {
        tag: tag as u32,
        ptr,
        len,
        cap,
        values: tags[0],
        i32s: tags[1],
        f64s: tags[2],
        inline_i32: tags[4],
        inline_val: tags[5],
        inline_i32_len,
        inline_i32_data,
        inline_val_data,
    }
}

fn text_type(text: &str) -> Option<(u16, u8)> {
    Some(match text {
        "undefined" => (T_UNDEF, 0),
        "object" => (T_NULL | T_OBJ, 2),
        "function" => (T_OBJ, 1),
        "string" => (T_STR, 0),
        "number" => (T_NUM, 0),
        "boolean" => (T_BOOL, 0),
        "symbol" => (T_SYM, 0),
        "bigint" => (T_BIG, 0),
        _ => return None,
    })
}
fn meta_kind(m: M) -> u32 {
    m.1 >> 16 & 255
}
fn meta_cap(m: M) -> u32 {
    m.1 >> 24
}
/// How many shapes these are when the size of the cell does not count.
fn shapes_in(maps: &[M]) -> usize {
    let mut shapes: Vec<_> = maps.iter().map(|&m| without_size(m)).collect();
    shapes.sort_unstable();
    shapes.dedup();
    shapes.len()
}
/// A shape that was seen in cells of two sizes can come in any size from the smaller one up. One
/// comparison covers all of these, so the maps of the others are possible too.
fn with_sizes(mut maps: Vec<M>) -> Vec<M> {
    maps.sort_unstable();
    maps.dedup();
    let mut all = maps.clone();
    for &m in &maps {
        let of = |k: &&M| without_size(**k) == without_size(m);
        if maps.iter().filter(of).count() < 2 {
            continue;
        }
        let least = maps.iter().filter(of).map(|&k| meta_cap(k)).min();
        for size in [0, 2, 4, 6, 8] {
            let more = (m.0, without_size(m).1 | size << 24);
            if Some(size) >= least && !all.contains(&more) {
                all.push(more);
            }
        }
    }
    all
}
fn callable(m: M) -> Option<bool> {
    match meta_kind(m) {
        3 | 4 => Some(true),
        6 => Some(m.1 >> 4 & 1 != 0),
        _ => Some(false),
    }
}

impl Cx<'_> {
    fn fun(&self, f: usize) -> std::cell::Ref<'_, Fun> {
        self.funs[f].borrow()
    }
    /// The function's entry in the link data, with its environment in the area.
    fn meta_of(&mut self, f: usize) -> usize {
        if let Some(m) = self.fun(f).meta {
            return m;
        }
        let (consts, env) = {
            let n = self.fun(f).body.consts.len() as u32;
            let ups = self.fun(f).body.upvalues.len() as u32;
            let env = self.area_next;
            let consts = env + 8 + UP_SLOT * ups;
            self.area_next = consts + 8 * n;
            (consts, env)
        };
        let m = self.meta.fns.len();
        let meta = {
            let fun = self.fun(f);
            FnMeta {
                start: fun.profile.start,
                end: fun.profile.end,
                scripts: fun.profile.scripts.clone(),
                hash: fun.profile.hash,
                by_code: fun.by_code,
                handlers: !fun.body.handlers().is_empty(),
                entry: u32::MAX,
                env,
                single: !fun.profile.multi,
                ups: Vec::new(),
                consts,
                nconsts: fun.body.consts.len() as u32,
                strings: Vec::new(),
                numbers: Vec::new(),
                params: fun.body.param_count,
                counts: fun.code.as_ref().is_some_and(|code| code.counts),
                most: fun
                    .code
                    .as_ref()
                    .map_or(u16::MAX, |code| code.most(&fun.body)),
                max_regs: fun
                    .code
                    .as_ref()
                    .map_or(fun.body.max_regs, |code| code.registers(&fun.body)),
                strict: fun.body.flags.has(ChunkFlags::STRICT),
                arrow: fun.body.flags.has(ChunkFlags::ARROW),
                few: fun.profile.made_few(),
                name: fun.profile.name.clone(),
            }
        };
        self.meta.fns.push(meta);
        self.funs[f].borrow_mut().meta = Some(m);
        m
    }
    /// Address of an upvalue's slot in the function's environment.
    fn up_slot(&mut self, f: usize, index: usize) -> (u32, Expect) {
        let m = self.meta_of(f);
        let meta = &mut self.meta.fns[m];
        if let Some(up) = meta.ups.iter().find(|u| usize::from(u.index) == index) {
            return (up.addr, up.expect);
        }
        let addr = meta.env + 8 + UP_SLOT * index as u32;
        meta.ups.push(UpSlot {
            index: index as u16,
            addr,
            expect: Expect::Any,
        });
        (addr, Expect::Any)
    }
    /// Asks the runtime to keep checking that this upvalue holds `want`. Fails when another site
    /// expects something else.
    fn up_expect(&mut self, f: usize, index: usize, want: Expect) -> Option<u32> {
        let (addr, have) = self.up_slot(f, index);
        if have != Expect::Any && have != want {
            return None;
        }
        let m = self.meta_of(f);
        if let Some(up) = self.meta.fns[m]
            .ups
            .iter_mut()
            .find(|u| usize::from(u.index) == index)
        {
            up.expect = want;
        }
        Some(addr + UP_OK)
    }
    fn name_id(&mut self, name: Rc<str>) -> u32 {
        let names = &mut self.meta.names;
        *self.names.entry(name).or_insert_with_key(|name| {
            names.push(name.to_string());
            names.len() as u32 - 1
        })
    }
    /// The number and address of a top-level variable, and whether it changes. Its first value is
    /// a write too.
    fn global(&mut self, name: &Rc<str>) -> (u32, u32, bool) {
        if let Some(&known) = self.globals.get(name) {
            return known;
        }
        let changes = self.writes.get(name).is_some_and(|&n| n > 1);
        let (id, at) = (self.name_id(name.clone()), self.cell(GLOBAL_SLOT));
        self.meta.globals.push((id, at, changes));
        let found = (self.meta.globals.len() as u32 - 1, at, changes);
        self.globals.insert(name.clone(), found);
        found
    }
    /// `n` places of `[what the object is compared with, value]` after a counter for
    /// `fill_place`. The engine empties them when a prototype changes.
    fn places(&mut self, n: u32) -> u32 {
        let at = self.cell(8 + 16 * n);
        self.meta.places.extend((0..n).map(|k| at + 8 + 16 * k));
        at
    }
    fn question(&mut self, q: Question, a: u32, b: u32) -> u32 {
        let list = matches!(
            q,
            Question::Elements | Question::Length | Question::TypedData | Question::TypedLen
        );
        let next = self.questions.len() as u32 | if list { crate::opt::ABOUT_ARRAY } else { 0 };
        *self.questions.entry((q, a, b)).or_insert(next)
    }
    fn cell(&mut self, bytes: u32) -> u32 {
        let at = self.area_next;
        self.area_next += (bytes + 7) & !7;
        at
    }
    /// 64 bytes of scratch for virtual arrays (at most 8 elements), shared by all of them.
    fn array_scratch(&mut self) -> u32 {
        if let Some(at) = self.array_scratch {
            return at;
        }
        let at = self.cell(64);
        self.array_scratch = Some(at);
        at
    }
    /// 8 bytes of scratch for byte-swapping floats, shared by all compiled code.
    fn dv_scratch(&mut self) -> u32 {
        if let Some(at) = self.dv_scratch {
            return at;
        }
        let at = self.cell(8);
        self.dv_scratch = Some(at);
        at
    }
    /// 64 bytes of scratch for a virtual closure's captured values, at most 8 of them.
    fn closure_scratch(&mut self) -> u32 {
        if let Some(at) = self.closure_scratch {
            return at;
        }
        let at = self.cell(64);
        self.closure_scratch = Some(at);
        at
    }
    /// 32 bytes of scratch for a virtual bound function's arguments, at most 4 of them.
    fn bind_scratch(&mut self) -> u32 {
        if let Some(at) = self.bind_scratch {
            return at;
        }
        let at = self.cell(32);
        self.bind_scratch = Some(at);
        at
    }
    /// The compiled function of a chunk, when this build compiles it.
    fn compiled_chunk(&self, chunk: u32) -> Option<usize> {
        let g = *self.by_chunk.get(&chunk)?;
        self.funs.get(g)?.borrow().code.is_some().then_some(g)
    }
    fn map(&mut self, m: (u32, u32)) -> Option<M> {
        // Transient representation flags (prototype, inline upvals, shared array buffer) change
        // during a visit without altering property reads, so maps strip them.
        let m = match meta_kind(m) {
            2 => (m.0, m.1 & !u32::from(wind::heap::FLAG_SHARED_ELEMENTS)),
            3 | 4 => (
                m.0,
                m.1 & !(IS_PROTO | u32::from(wind::heap::FLAG_INLINE_UPVALS)),
            ),
            _ => m,
        };
        if m.0 < 6 {
            return Some(m);
        }
        let n = m.0 as usize - 6;
        if self.shape_ids[n].is_none() {
            let path = self.shape_paths[n].clone()?;
            let mut at = ShapeId(path.root);
            for (name, flags) in path.props {
                let atom = engine::shared_atom(self.vm, &name);
                at = self.vm.heap.shapes.known_transition(at, atom, flags);
            }
            self.shape_ids[n] = Some(at);
        }
        self.shape_ids[n].map(|s| (s.0, m.1))
    }
    fn slot(&mut self, m: M, name: &str) -> Option<Place> {
        let atom = self.vm.atoms.intern(name);
        let slot = self.vm.heap.shapes.lookup(ShapeId(m.0), atom)?;
        let (o, cap) = (u32::from(slot.offset), meta_cap(m));
        Some(if o < cap {
            Place::Inline(o)
        } else {
            Place::Over(o - cap)
        })
    }
    /// Own accessor slot place and whether it stores a 2-slot `AccessorPair` cell.
    fn accessor_slot(&mut self, m: M, name: &str) -> Option<(Place, bool)> {
        let atom = self.vm.atoms.intern(name);
        let slot = self.vm.heap.shapes.lookup(ShapeId(m.0), atom)?;
        if !slot.flags.is_accessor() {
            return None;
        }
        let (o, cap) = (u32::from(slot.offset), meta_cap(m));
        let place = if o < cap {
            Place::Inline(o)
        } else {
            Place::Over(o - cap)
        };
        Some((place, slot.flags.is_accessor_pair()))
    }
    fn writable(&mut self, m: M, name: &str) -> bool {
        let atom = self.vm.atoms.intern(name);
        self.vm
            .heap
            .shapes
            .lookup(ShapeId(m.0), atom)
            .is_some_and(|s| s.flags.is_writable())
    }
    /// The shape after adding `name`, made here if need be and replayed at link time.
    fn next_shape(&mut self, shape: u32, name: &str) -> u32 {
        let atom = self.vm.atoms.intern(name);
        self.vm
            .heap
            .shapes
            .known_transition(ShapeId(shape), atom, PropertyFlags::DEFAULT)
            .0
    }
    fn target_fn(&self, t: Target) -> Option<usize> {
        let Target::Fn(n) = t else { return None };
        self.funs
            .get(n as usize)?
            .borrow()
            .code
            .is_some()
            .then_some(n as usize)
    }
}
/// What the optimizer remembers answers to, see `unless_noted`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Question {
    /// What objects with this shape and prototype inherit under a name, and what it has to be.
    Inherited,
    Getter,
    Setter,
    /// The value of a top-level variable.
    Global,
    /// Where the elements of the array with this record are, when they are boxed, and how many
    /// there are.
    Elements,
    Length,
    TypedData,
    TypedLen,
}
enum Callee {
    Fn(usize),
    Native(Intrinsic),
}
type Headers = BTreeMap<usize, (usize, Vec<(usize, V)>)>;
type Waiting = BTreeMap<usize, Vec<Pending>>;

const LOOSE: u8 = 3;
/// Header flag of a function made by `bind`, and the cells before its bound arguments.
const BOUND_FLAG: i32 = 1 << 11;
const BOUND_CELLS: usize = 2;
/// Whether `def` is a value that compiled code keeps only as a description so far.
fn described(def: &Def) -> bool {
    matches!(
        def,
        Def::Keys(_)
            | Def::ForIn { .. }
            | Def::VirtualArray(..)
            | Def::VirtualSplit { .. }
            | Def::VirtualObj { .. }
            | Def::VirtualRegExp { .. }
            | Def::VirtualMatchCap { .. }
            | Def::VirtualClosure { .. }
            | Def::VirtualBoundFn { .. }
    )
}
/// The top 17 bits of an object that scripts see as one. `document.all` has another one.
const OBJECT_BITS: i32 = 0x1FFFA;
/// The same of `null` and `undefined`.
const NULLISH_BITS: i32 = 0x1FFF3;

struct B<'c, 'a> {
    cx: &'c mut Cx<'a>,
    vals: Vec<Val>,
    locals: Vec<u8>,
    nparams: u32,
    blocks: Vec<Block>,
    cur: usize,
    nest: u32,
    st: State,
    frames: Vec<Frame>,
    stubs: Vec<Stub>,
    stub_ids: FxHashMap<Stub, u32>,
    /// Which places in memory the stubs for fallbacks take registers from.
    rests_on: FxHashMap<u32, Vec<u32>>,
    pc: usize,
    dead: bool,
    inlined: usize,
    undef: V,
    retry: bool,
    /// Where guards of the current instruction can go instead of leaving, see `step`.
    slow: Option<Slow>,
    /// The instruction is done the way that the recording suggests, not because a guess failed.
    guessed: bool,
    /// Whether the optimizer works on this function, which the pseudo instructions are for.
    improve: bool,
    /// What the code consists of, for the log: guards by reason, helpers, direct calls, inlined
    /// functions.
    made: BTreeMap<String, usize>,
    /// Values loaded from a profiled string-only global; narrowed lazily by string consumers.
    hint_str: FxHashSet<V>,
    /// Values loaded from a profiled object-only global; narrowed lazily by sloppy `this`.
    hint_obj: FxHashSet<V>,
    /// Highest register offset above `L_BASE` written by this function (0 if none).
    max_reg_written: u32,
}
const L_BASE: u32 = 0;
const L_DEPTH: u32 = 1;
const L_CLOSURE: u32 = 2;

type Pending = (State, usize, u8);
/// The states in which a guess about one instruction failed, and the local that says which one.
#[derive(Default)]
struct Slow {
    from: Vec<Pending>,
    guard: u32,
}
type Res<T> = Result<T, String>;

impl B<'_, '_> {
    // ------------------------------------------------------------ values
    fn val(&mut self, rep: Rep, ty: u16, def: Def) -> V {
        let local = self.local(rep.wasm());
        self.vals.push(Val {
            rep,
            local,
            ty,
            def,
        });
        self.vals.len() as V - 1
    }
    fn lazy(&mut self, ty: u16, def: Def) -> V {
        self.vals.push(Val {
            rep: Rep::Tagged,
            local: u32::MAX,
            ty,
            def,
        });
        self.vals.len() as V - 1
    }
    fn konst(&mut self, bits: u64) -> V {
        self.lazy(type_of(Value::from_bits(bits)), Def::Const(bits))
    }
    /// Names the value on the stack.
    fn take(&mut self, rep: Rep, ty: u16) -> V {
        let v = self.val(rep, ty, Def::Plain);
        let l = self.vals[v as usize].local;
        self.set(l);
        v
    }
    fn ty(&self, v: V) -> u16 {
        self.st
            .ty
            .get(&v)
            .copied()
            .unwrap_or(self.vals[v as usize].ty)
    }
    fn narrow(&mut self, v: V, ty: u16) {
        if self.cx.opt.facts {
            let t = self.ty(v) & ty;
            self.st.ty.insert(v, t);
        }
    }
    fn cbits(&self, v: V) -> Option<u64> {
        match self.vals[v as usize].def {
            Def::Const(b) => Some(b),
            _ => None,
        }
    }
    fn cint(&self, v: V) -> Option<i32> {
        self.cbits(v).and_then(|b| Value::from_bits(b).as_i32())
    }
    /// The number of arguments an inlined frame was called with, when the call fixed it.
    fn inlined_arity(&self) -> Option<usize> {
        if self.frames.len() < 2 {
            return None;
        }
        let given = self.frames.last().expect("a frame").given?;
        usize::try_from(self.cint(given)?).ok()
    }
    /// Pushes `v` in the wanted representation. The caller knows that the value has that type.
    fn push(&mut self, v: V, rep: Rep) {
        let mut code = std::mem::take(&mut self.blocks[self.cur].code);
        push_into(&self.vals, &self.st, v, rep, &mut code);
        self.blocks[self.cur].code = code;
    }
    fn tagged(&mut self, v: V) {
        self.push(v, Rep::Tagged);
    }

    // ------------------------------------------------------------ guards
    fn stub(&mut self, s: Stub) -> u32 {
        if let Some(&id) = self.stub_ids.get(&s) {
            return id;
        }
        let id = self.stubs.len() as u32;
        self.stubs.push(s.clone());
        self.stub_ids.insert(s, id);
        id
    }
    /// The stub that hands the state before the current instruction to the interpreter.
    fn deopt_stub(&mut self) -> u32 {
        if self.cx.opt.facts
            && let Some(id) = self.st.ckpt
        {
            return id;
        }
        let mut frames = Vec::new();
        let mut spills = Vec::new();
        let mut places = Vec::new();
        let n = self.frames.len();
        for k in 0..n {
            let f = &self.frames[k];
            let (pc, regs, live) = if k + 1 == n {
                (self.pc as u32, &self.st.regs, f.live_at(self.pc))
            } else {
                let g = &self.frames[k + 1];
                (g.resume, &g.saved, g.saved_live)
            };
            let mut live = live;
            if f.construct {
                live.add(0);
            }
            // An inlined callee's registers start inside this frame's; whatever lies there is no
            // longer this frame's.
            let end = self.frames.get(k + 1).map_or(u32::MAX, |g| g.win - f.win) as usize;
            for r in live.iter().filter(|&r| r < regs.len() && r < end) {
                let h = f.win + r as u32;
                if self.st.homes.get(&h) != Some(&regs[r]) {
                    spills.push((h, regs[r]));
                } else {
                    places.push(h);
                }
            }
            let given = f.given.and_then(|v| self.cint(v));
            let argc = given.map_or(self.cx.fun(f.f).body.param_count, |n| n as u16);
            frames.push((f.f, pc, f.win, f.ret, argc, f.construct));
        }
        let key = format!("{frames:?}");
        let desc = match self.cx.descs.get(&key) {
            Some(&d) => d,
            None => {
                let frames = frames
                    .into_iter()
                    .map(|(f, pc, win, ret, argc, construct)| DeoptFrame {
                        f: self.cx.meta_of(f) as u32,
                        pc,
                        win,
                        ret,
                        argc,
                        construct,
                    })
                    .collect();
                self.cx.meta.deopts.push(DeoptMeta { frames });
                let d = self.cx.meta.deopts.len() as u32 - 1;
                self.cx.descs.insert(key, d);
                d
            }
        };
        let closures = self
            .frames
            .iter()
            .enumerate()
            .filter_map(|(k, f)| f.closure.map(|v| (k as u32, v)))
            .collect();
        let id = self.stub(Stub::Deopt {
            desc,
            spills,
            closures,
        });
        self.rests_on.insert(id, places);
        self.st.ckpt = Some(id);
        id
    }
    /// The exit of one guard. Exits share the code that hands over the state, so each first says
    /// which guess it was.
    fn exit(&mut self, why: &'static str) -> u32 {
        let then = self.deopt_stub();
        let guard = self.guard_id(why);
        self.stub(Stub::Failed { guard, then })
    }
    fn guard_id(&mut self, why: &'static str) -> u32 {
        let f = self.frames.last().expect("a frame").f;
        let guard = Guard {
            f: self.cx.meta_of(f) as u32,
            pc: self.pc as u32,
            why: why.into(),
            again: self.site(self.pc).r & R_FAILED != 0,
        };
        let guards = &mut self.cx.meta.guards;
        *self.cx.guard_ids.entry(guard).or_insert_with_key(|guard| {
            guards.push(guard.clone());
            guards.len() as u32 - 1
        })
    }
    /// Whether the engine should do the instruction when this guess fails, and compiled code go on
    /// after it. That costs what is known about shapes, so a place that never failed guesses that
    /// it stays so, and leaves for the interpreter if not. In a loop over numbers that is worth a
    /// tenth of the time.
    fn comes_back(&self, why: &str) -> bool {
        if self.slow.is_none() || self.nest != 0 || !self.cx.opt.facts || self.cx.opt.leave {
            return false;
        }
        // A list of names that is only described would become an array on both ways.
        if self.has_described_names() {
            return false;
        }
        if why.ends_with("needs the interpreter") {
            return true;
        }
        let site = self.site(self.pc);
        site.r & R_FAILED != 0
            && matches!(
                why,
                "other map"
                    | "map known to differ"
                    | "not an object"
                    | "not a string"
                    | "not an integer"
                    | "not a number"
                    | "another callee"
                    | "another native callee"
                    | "callee is no closure"
                    | "closure of another function"
                    | "array of another kind"
                    | "index past the array"
                    | "hole in the array"
                    | "no such character"
            )
    }
    /// Starts the slow way of the current instruction from here.
    fn go_slow(&mut self, why: &'static str, blk: usize) {
        let guard = self.guard_id(why);
        if self.slow.as_ref().is_some_and(|s| s.from.is_empty()) {
            let local = self.local(I32);
            self.slow.iter_mut().for_each(|s| s.guard = local);
        }
        let Some(slow) = &mut self.slow else { return };
        slow.from.push((self.st.clone(), blk, 0));
        let block = &mut self.blocks[blk];
        block.code.push(0x41);
        sleb(&mut block.code, guard.into());
        block.code.push(0x21);
        uleb(&mut block.code, slow.guard.into());
        block.term = Term::Jump(Edge::default());
    }
    /// Whether static AOT hints certify that guard `why` cannot fail at the active `(frame, pc)`.
    fn proven_safe(&self, why: &str) -> bool {
        let Some(hints) = self.cx.hints else {
            return false;
        };
        let Some(frame) = self.frames.last() else {
            return false;
        };
        hints.allows_omit(frame.f, self.pc, why)
    }
    /// Falls back to the interpreter when the condition on the stack holds.
    fn guard(&mut self, why: &'static str) {
        if self.proven_safe(why)
            || (self.cx.opt.bare
                && matches!(
                    why,
                    "other map"
                        | "not an object"
                        | "not an integer"
                        | "not a number"
                        | "not a string"
                        | "index past the array"
                        | "hole in the array"
                        | "array of another kind"
                        | "integer overflow"
                        | "callee is no closure"
                ))
        {
            return self.e(&[0x1A]);
        }
        *self.made.entry(format!("check: {why}")).or_default() += 1;
        let back = self.comes_back(why);
        let stub = if back { 0 } else { self.exit(why) };
        // None of these may be taken at random: one resumes past the branch, the others follow a
        // helper that did the work.
        if self.cx.opt.stress
            && !matches!(
                why,
                "path not seen"
                    | "array needs the interpreter"
                    | "keyed write needs the interpreter"
                    | "built-in with effects needs the interpreter"
                    | "another apply"
            )
        {
            let t = self.local(I32);
            let at = area() + AREA_STRESS;
            self.i32c(0);
            self.abs32(at);
            self.i32c(1);
            self.e(&[0x6B]);
            self.tee(t);
            self.store32(at);
            self.get(t);
            self.e(&[0x45, 0x72]);
        }
        if back {
            let (slow, next) = (self.new_block(), self.new_block());
            let to = |to| Edge { to, moves: vec![] };
            self.blocks[self.cur].term = Term::If(to(slow), to(next));
            self.go_slow(why, slow);
            self.cur = next;
            return;
        }
        self.leave_if(stub);
    }
    /// The interpreter has to run from here.
    fn bail(&mut self, why: &'static str) {
        if self.dead {
            return;
        }
        if self.comes_back(why) {
            self.go_slow(why, self.cur);
            self.dead = true;
            return;
        }
        let stub = self.exit(why);
        self.leave(stub);
        self.blocks[self.cur].term = Term::End;
        self.dead = true;
    }
    /// Something visible happened, so execution cannot restart before this point.
    fn effect(&mut self) {
        self.st.ckpt = None;
    }

    // ------------------------------------------------------------ type checks
    fn object(&mut self, v: V) {
        let t = self.ty(v);
        if t == T_OBJ {
            return;
        }
        if t & T_OBJ == 0 {
            return self.bail("not an object");
        }
        self.tagged(v);
        self.e(&[0x42, 47, 0x88, 0xA7]);
        self.i32c(OBJECT_BITS);
        self.e(&[0x47]);
        self.guard("not an object");
        self.narrow(v, T_OBJ);
        if !self.cx.opt.facts {
            self.st.ty.insert(v, T_OBJ); // Within the instruction only; see `step`.
        }
    }
    /// `v` as an `i32`, checked.
    fn int(&mut self, v: V) -> V {
        let t = self.ty(v);
        if t == T_INT {
            return v;
        }
        if self.vals[v as usize].rep == Rep::F64 {
            self.push(v, Rep::F64);
            self.e(&[0xFC, 0x02]);
            let n = self.take(Rep::Int, T_INT);
            // By their bits, because -0 is no integer.
            self.push(n, Rep::Int);
            self.e(&[0xB7, 0xBD]);
            self.push(v, Rep::F64);
            self.e(&[0xBD, 0x52]);
            self.guard("not an integer");
            return n;
        }
        if t & T_INT == 0 {
            self.bail("not an integer");
            return v;
        }
        self.tagged(v);
        self.i64c(TAG_INT32);
        self.e(&[0x54]);
        self.guard("not an integer");
        self.st.ty.insert(v, T_INT);
        v
    }
    /// `v` as an `f64`, checked.
    fn number(&mut self, v: V) -> V {
        let val = &self.vals[v as usize];
        if val.rep == Rep::F64 {
            return v;
        }
        let t = self.ty(v);
        if t & T_NUM == 0 {
            self.bail("not a number");
            return v;
        }
        if t & !T_NUM != 0 {
            self.tagged(v);
            self.i64c(0x0001_0000_0000_0000);
            self.e(&[0x7C]);
            self.i64c(0xFFFA_0000_0000_0000);
            self.e(&[0x5A]);
            self.guard("not a number");
            self.st.ty.insert(v, t & T_NUM);
        }
        self.push(v, Rep::F64);
        self.take(Rep::F64, t & T_NUM)
    }

    // ------------------------------------------------------------ objects
    fn cells(&mut self) -> u32 {
        let l = self.nparams;
        if !self.st.cells {
            self.abs32(self.cx.abs.cells_ptr);
            self.set(l);
            self.st.cells = true;
        }
        l
    }
    /// Address of a known object's cell.
    fn addr(&mut self, v: V) -> u32 {
        if let Some(&l) = self.st.addrs.get(&v) {
            return l;
        }
        let cells = self.cells();
        let l = self.local(I32);
        self.get(cells);
        self.push(v, Rep::Obj);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.set(l);
        self.st.addrs.insert(v, l);
        l
    }
    /// Pointer to the properties past the inline slots.
    fn over(&mut self, v: V) -> u32 {
        if let Some(&l) = self.st.over.get(&v) {
            return l;
        }
        let a = self.addr(v);
        let l = self.local(I32);
        // They lie among the cells. The low four bits of their place are the size class.
        let cells = self.cells();
        self.get(cells);
        self.get(a);
        self.load32(12);
        self.i32c(!15);
        self.e(&[0x71, 0x6A]);
        self.set(l);
        self.st.over.insert(v, l);
        l
    }
    /// Makes sure that the object's map is one of `want`, and returns those that remain possible.
    fn check_maps(&mut self, v: V, want: &[M]) -> Vec<M> {
        self.check_most(v, want, None)
    }
    /// The same, but the caller compares with the shapes in `later` itself when there are any.
    fn check_most(&mut self, v: V, want: &[M], later: Option<&mut Vec<u32>>) -> Vec<M> {
        self.object(v);
        if self.dead {
            return vec![];
        }
        let known = self.st.maps.get(&v).cloned();
        let left: Vec<M> = match &known {
            Some(k) => want.iter().copied().filter(|m| k.contains(m)).collect(),
            None => want.to_vec(),
        };
        if left.is_empty() {
            self.bail("map known to differ");
            return vec![];
        }
        if known.is_some_and(|k| k.iter().all(|m| left.contains(m))) {
            return left;
        }
        let a = self.addr(v);
        if self.cx.opt.diagnose {
            for (from, to) in [(0, 0), (24, 4)] {
                self.i32c(0);
                self.get(a);
                self.load32(from);
                self.store32(area() + AREA_MAP + to);
            }
        }
        // Everything but the size, and the sizes. Mostly there is one shape, or a few that differ
        // in nothing else.
        let mut groups: Vec<(M, Vec<u32>)> = Vec::new();
        for &m in &left {
            let kind = self.for_reads(without_size(m));
            match groups.iter_mut().find(|g| g.0 == kind) {
                Some(g) => g.1.push(meta_cap(m)),
                None => groups.push((kind, vec![meta_cap(m)])),
            }
        }
        groups.iter_mut().for_each(|g| g.1.sort_unstable());
        let first = groups[0].clone();
        let (meta, shape) = (self.local(I32), self.local(I32));
        if groups.iter().all(|g| g.0.1 == first.0.1 && g.1 == first.1) {
            if let Some(later) = later {
                self.get(a);
                self.load32(24);
                self.meta_differs(first.0, &first.1);
                later.extend(groups.iter().map(|g| g.0.0));
                self.guard("other map");
                if self.cx.opt.facts {
                    self.st.maps.insert(v, left.clone());
                }
                return left;
            }
            if groups.len() == 1 {
                // The shape first, so a wrong object leaves on the first check.
                self.get(a);
                self.load32(0);
                self.i32c(first.0.0 as i32);
                self.e(&[0x47]);
                self.guard("other map");
                if !self.dead {
                    self.get(a);
                    self.load32(24);
                    self.meta_differs(first.0, &first.1);
                    self.guard("other map");
                }
            } else {
                self.get(a);
                self.load32(24);
                self.meta_differs(first.0, &first.1);
                self.get(a);
                self.load32(0);
                self.set(shape);
                for (i, g) in groups.iter().enumerate() {
                    self.get(shape);
                    self.i32c(g.0.0 as i32);
                    self.e(&[0x46]);
                    if i > 0 {
                        self.e(&[0x72]);
                    }
                }
                self.e(&[0x45, 0x72]);
                self.guard("other map");
            }
        } else {
            self.get(a);
            self.load32(24);
            self.set(meta);
            self.get(a);
            self.load32(0);
            self.set(shape);
            for (i, (kind, sizes)) in groups.iter().enumerate() {
                self.get(shape);
                self.i32c(kind.0 as i32);
                self.e(&[0x46]);
                self.get(meta);
                self.meta_differs(*kind, sizes);
                self.e(&[0x45, 0x71]);
                if i > 0 {
                    self.e(&[0x72]);
                }
            }
            self.e(&[0x45]);
            self.guard("other map");
        }
        if self.cx.opt.facts {
            self.st.maps.insert(v, left.clone());
        }
        left
    }
    /// Pushes whether the object at `a`, which has one of the maps in `all`, has one of `these`.
    /// `shape` holds its shape.
    fn map_is(&mut self, a: u32, shape: u32, these: &[M], all: &[M]) {
        let mut done: Vec<M> = Vec::new();
        for &m in these {
            // Only what sets this map apart from the others is compared.
            let others = || all.iter().filter(|k| !these.contains(k) && k.0 == m.0);
            let size = others().any(|&k| without_size(k) == without_size(m));
            let kind = others().any(|&k| without_size(k) != without_size(m));
            let what = if size { m } else { without_size(m) };
            if done.contains(&what) {
                continue;
            }
            self.get(shape);
            self.i32c(m.0 as i32);
            self.e(&[0x46]);
            if kind {
                self.get(a);
                self.load32(24);
                let sizes: Vec<u32> = all
                    .iter()
                    .filter(|&&k| without_size(k) == without_size(m))
                    .filter(|&k| !size || *k == m)
                    .map(|&k| meta_cap(k))
                    .collect();
                self.meta_differs(without_size(m), &sizes);
                self.e(&[0x45, 0x71]);
            } else if size {
                self.get(a);
                self.load8(27);
                self.i32c(meta_cap(m) as i32);
                self.e(&[0x46, 0x71]);
            }
            if !done.is_empty() {
                self.e(&[0x72]);
            }
            done.push(what);
        }
    }
    /// A map without transient representation flags that only writes need to check.
    fn for_reads(&self, m: M) -> M {
        let mut ignore = match meta_kind(m) {
            2 => u32::from(wind::heap::FLAG_SHARED_ELEMENTS),
            3 | 4 => u32::from(wind::heap::FLAG_INLINE_UPVALS),
            _ => 0,
        };
        if self.improve {
            ignore |= IS_PROTO;
        }
        (m.0, m.1 & !ignore)
    }
    /// Checks before a write that no cache relies on what the object has.
    fn not_proto(&mut self, v: V) {
        if self.improve {
            let a = self.addr(v);
            self.get(a);
            self.load32(24);
            self.i32c(IS_PROTO as i32);
            self.e(&[0x71]);
            self.guard("other map");
        }
    }
    /// Checks before an array element or length write that the array is neither a prototype nor
    /// sharing its elements buffer with another array.
    fn not_proto_or_shared(&mut self, v: V) {
        let mask =
            u32::from(wind::heap::FLAG_SHARED_ELEMENTS) | if self.improve { IS_PROTO } else { 0 };
        let a = self.addr(v);
        self.get(a);
        self.load32(24);
        self.i32c(mask as i32);
        self.e(&[0x71]);
        self.guard("other map");
    }
    /// Groups maps by what holds for each, in the order in which they were seen.
    fn by<T: PartialEq>(maps: &[M], mut of: impl FnMut(M) -> T) -> Vec<(T, Vec<M>)> {
        let mut groups: Vec<(T, Vec<M>)> = Vec::new();
        for &m in maps {
            let what = of(m);
            match groups.iter_mut().find(|g| g.0 == what) {
                Some(g) => g.1.push(m),
                None => groups.push((what, vec![m])),
            }
        }
        groups
    }
    /// Compares the header word on the stack with a kind of map in cells of these sizes. Functions
    /// and prototypes get their prototype flag at some point of a visit, which reads need not care
    /// about.
    fn meta_differs(&mut self, m: M, sizes: &[u32]) {
        let proto = IS_PROTO;
        let transient = match meta_kind(m) {
            2 => u32::from(wind::heap::FLAG_SHARED_ELEMENTS),
            3 | 4 => u32::from(wind::heap::FLAG_INLINE_UPVALS),
            _ => 0,
        };
        // The collector has a flag of its own there.
        let mask = if self.improve || matches!(meta_kind(m), 3 | 4) || m.1 & proto != 0 {
            !(proto | CLEAN | transient)
        } else {
            !(CLEAN | transient)
        };
        self.i32c(mask as i32);
        self.e(&[0x71]);
        if let [size] = sizes {
            self.i32c(((m.1 | size << 24) & mask) as i32);
            return self.e(&[0x47]);
        }
        // The size is in the upper byte. When the rest is equal, only the size is left, and moves
        // down. Anything else gives a number above all sizes.
        let least = sizes.iter().copied().min().unwrap_or(0);
        self.i32c((m.1 & mask) as i32);
        self.e(&[0x6B, 0x41, 8, 0x77]);
        self.i32c(least as i32);
        self.e(&[0x6B]);
        self.i32c(8 - least as i32);
        self.e(&[0x4B]);
    }
    fn place_ptr(&mut self, v: V, p: Place) -> (u32, u32) {
        match p {
            Place::Inline(s) => (self.addr(v), 32 + 8 * s),
            Place::Over(s) => (self.over(v), 8 * s),
        }
    }
    /// Whether the collector must hear of this value: constants stay alive anyway.
    fn needs_note(&self, value: V) -> bool {
        self.ty(value) & T_GC != 0 && !matches!(self.vals[value as usize].def, Def::Str(..))
    }
    /// Before `value` is written to `v` or to its storage outside the cell: tells the collector
    /// when the object is old, which only the first write after a collection has to.
    fn note_write(&mut self, v: V, value: V) {
        if !self.needs_note(value) || self.st.fresh.contains(&v) {
            return;
        }
        if self.cx.opt.facts {
            self.st.fresh.insert(v);
        }
        let a = self.addr(v);
        self.get(a);
        self.load32(24);
        self.i32c(CLEAN as i32);
        self.e(&[0x71]);
        self.if_(VOID);
        self.push(v, Rep::Obj);
        self.call("h_wrote");
        self.end();
    }
    /// The same for a list of elements or a variable, whose flag is in a set of bits. `raw` holds
    /// its number, and `tell` calls the helper.
    fn note_slot(&mut self, raw: u32, (bits, len): (u32, u32), tell: impl FnOnce(&mut Self)) {
        let word = self.local(I32);
        self.get(raw);
        self.e(&[0x41, 6, 0x76]);
        self.tee(word);
        self.abs32(len);
        self.e(&[0x49]);
        self.if_(VOID);
        self.abs32(bits);
        self.get(word);
        self.e(&[0x41, 3, 0x74, 0x6A]);
        self.load64(0);
        self.get(raw);
        self.e(&[0xAD, 0x88, 0xA7, 0x41, 1, 0x71]);
        self.if_(VOID);
        tell(self);
        self.end();
        self.end();
    }
    fn slot_key(p: Place) -> u32 {
        match p {
            Place::Inline(s) => s,
            Place::Over(s) => 1000 + s,
        }
    }
}
