// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Diagnosis only, never shipped: counts what the interpreter loop does and prints it when a
//! benchmark reports its result. Until then nothing here allocates, so memory stays comparable.

use core::fmt::Write;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;

use super::arguments::ARG_INDEX_IMM;
use super::compare_jumps::{second_word, word_after};
use super::{Vm, decode_extop};
use crate::atom::Atom;
use crate::compiler::bytecode::{
    ExtOp, IcKind, InlineCache, NO_RECEIVER, Opcode, PrimKind, RETURN_UNDEFINED, WrapOperand,
    decode_a, decode_b, decode_bx, decode_c, decode_op,
};
use crate::counters::Event;
use crate::heap::ObjectKind;
use crate::value::{ShapeId, Value};

/// Extended instructions are numbered after all others, so each has a row of its own.
/// The one opcode that announces them then only counts numbers that nobody knows.
const EXTENDED: usize = ExtOp::GetArgument as usize + 1;
const CODES: usize = Opcode::COUNT + EXTENDED;
const NONE: usize = usize::MAX;

static OPS: [AtomicU64; CODES] = [const { AtomicU64::new(0) }; CODES];
static PAIRS: [AtomicU64; CODES * CODES] = [const { AtomicU64::new(0) }; CODES * CODES];
/// Exact, without a sample or a hash: four million counts are 16 MB of zeros, which cost nothing
/// in the file. They stop at the largest `u32` instead of starting again.
static TRIPLES: [AtomicU32; CODES * CODES * CODES] =
    [const { AtomicU32::new(0) }; CODES * CODES * CODES];

static LAST: AtomicUsize = AtomicUsize::new(NONE);
static BEFORE: AtomicUsize = AtomicUsize::new(NONE);
static DEPTH: AtomicUsize = AtomicUsize::new(0);
static WRITTEN: AtomicUsize = AtomicUsize::new(NONE);

/// For each opcode: how often the instruction before it in the frame had a result, how often any
/// operand was that result, and the same for each of the three operands.
static OPERANDS: [[AtomicU64; 5]; CODES] = [const { [const { AtomicU64::new(0) }; 5] }; CODES];

static EXITS: Table<4096> = Table::new();
static NAMES: Table<16_384> = Table::new();
static OUTPUT: Mutex<Option<fn(&str)>> = Mutex::new(None);

/// What is counted besides instructions. Events of `counters.rs` follow after these, with the
/// instruction during which they happened.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Exit {
    /// The instruction called a helper of the loop that its fast path avoids. The others say why,
    /// so they are parts of this one and must not be added to it.
    LeftLoop = 1,
    LoopEntered,
    ReadMiss,
    WriteMiss,
    ElementRead,
    ElementWrite,
    ElementByName,
    Arithmetic,
    Compare,
    StrictEqual,
    IndirectCall,
    CallRetried,
    Builtin,
    LoopOp,
}

const KINDS: [&str; 15] = [
    "",
    "left-loop",
    "loop-entered",
    "read-miss",
    "write-miss",
    "element-read",
    "element-write",
    "element-by-name",
    "arithmetic",
    "compare",
    "strict-equal",
    "indirect-call",
    "call-retried",
    "builtin",
    "loop-op",
];

const EVENTS: [Event; 15] = [
    Event::ReadMiss,
    Event::WriteMiss,
    Event::SlowCall,
    Event::Intern,
    Event::Closure,
    Event::StatefulFunction,
    Event::NestedRun,
    Event::SlowInstanceOf,
    Event::GlobalMiss,
    Event::ArgumentsObject,
    Event::BuiltinCall,
    Event::UnusualStep,
    Event::NameList,
    Event::Buffer,
    Event::CodeVisit,
];

const EMPTY_CACHE: u32 = 1;
const OTHER_SHAPE: u32 = 2;
const SAME_SHAPE: u32 = 3;
const POLYMORPHIC: u32 = 4;
const MEGAMORPHIC: u32 = 5;
const NOT_AN_OBJECT: u32 = 6;
const ACCESSOR: u32 = 7;
const IN_LOOP_ACCESSOR: u32 = 8;
const IN_LOOP_PROXY: u32 = 9;
const REASONS: [&str; 10] = [
    "",
    "empty-cache",
    "other-shape",
    "same-shape",
    "polymorphic",
    "megamorphic",
    "not-an-object",
    "accessor-entered",
    "in-loop-accessor",
    "in-loop-proxy",
];

/// A fixed table with open addressing. A key is never 0, because its top byte is the kind and
/// kinds start at 1.
struct Table<const N: usize> {
    keys: [AtomicU64; N],
    counts: [AtomicU64; N],
    lost: AtomicU64,
}

impl<const N: usize> Table<N> {
    const fn new() -> Self {
        Self {
            keys: [const { AtomicU64::new(0) }; N],
            counts: [const { AtomicU64::new(0) }; N],
            lost: AtomicU64::new(0),
        }
    }

    fn add(&self, kind: u8, code: usize, detail: u32) {
        let code = if code == NONE { 0xFF } else { code as u64 };
        let key = (u64::from(kind) << 56) | (code << 48) | u64::from(detail);
        let start = (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize;
        for step in 0..64 {
            let slot = (start + step) % N;
            let found = self.keys[slot].load(Relaxed);
            if found == 0 {
                self.keys[slot].store(key, Relaxed);
            }
            if found == 0 || found == key {
                return add(&self.counts[slot]);
            }
        }
        add(&self.lost);
    }

    /// The counts from the largest to the smallest. Empties the table for the next benchmark.
    /// What found no place comes first, since the other rows are not to be trusted then.
    fn drain(&self) -> Vec<(u64, u64)> {
        let taken = self.keys.iter().zip(&self.counts);
        let mut rows: Vec<_> = taken
            .map(|(key, count)| (count.swap(0, Relaxed), key.swap(0, Relaxed)))
            .filter(|row| row.0 != 0)
            .collect();
        rows.sort_unstable_by(|left, right| right.cmp(left));
        let lost = self.lost.swap(0, Relaxed);
        if lost != 0 {
            rows.insert(0, (lost, 0));
        }
        rows
    }
}

fn add(count: &AtomicU64) {
    count.store(count.load(Relaxed) + 1, Relaxed);
}

/// The registers that an instruction reads, as rows of `(first, count)`, and the one it writes.
/// Rows are for calls, whose operands lie next to each other.
#[derive(Default)]
struct Uses {
    reads: [(usize, usize); 3],
    writes: Option<u8>,
}

impl Uses {
    fn new(reads: &[u8], writes: Option<u8>) -> Self {
        let mut uses = Self {
            writes,
            ..Self::default()
        };
        for (row, &register) in uses.reads.iter_mut().zip(reads) {
            *row = (usize::from(register), 1);
        }
        uses
    }

    fn rows(reads: [(u8, u8); 3], writes: u8) -> Self {
        Self {
            reads: reads.map(|(first, count)| (usize::from(first), usize::from(count))),
            writes: Some(writes),
        }
    }
}

fn uses(word: u32, ipc: *const u32) -> Uses {
    let (a, b, c) = (decode_a(word), decode_b(word), decode_c(word));
    match decode_op(word) {
        Opcode::Mov => Uses {
            reads: [(usize::from(decode_bx(word)), 1), (0, 0), (0, 0)],
            writes: Some(a),
        },
        Opcode::LoadPrim if decode_bx(word) == PrimKind::This as u16 => Uses::new(&[0], Some(a)),
        Opcode::LoadConst
        | Opcode::LoadSmi
        | Opcode::LoadPrim
        | Opcode::GetGlobalSlot
        | Opcode::GetGlobalIc
        | Opcode::GetUpval
        | Opcode::KeepArguments
        | Opcode::NewObject => Uses::new(&[], Some(a)),
        Opcode::Add
        | Opcode::Sub
        | Opcode::Mul
        | Opcode::Div
        | Opcode::Mod
        | Opcode::BitAnd
        | Opcode::BitOr
        | Opcode::BitXor
        | Opcode::Shl
        | Opcode::Shr
        | Opcode::Ushr
        | Opcode::StrictEq
        | Opcode::Lt
        | Opcode::Le
        | Opcode::GetElem
        | Opcode::GetElemRef
        | Opcode::GetElemAt => Uses::new(&[b, c], Some(a)),
        // With a constant the instruction names its left operand twice.
        // That must not count as a second one.
        Opcode::AddWrap => match WrapOperand::from_word(second_word(ipc)).constant() {
            Some(_) => Uses::new(&[b], Some(a)),
            None => Uses::new(&[b, c], Some(a)),
        },
        Opcode::AddIntImm
        | Opcode::UpdateNumeric
        | Opcode::BitAndImm
        | Opcode::BitOrImm
        | Opcode::BitXorImm
        | Opcode::ShlImm
        | Opcode::ShrImm
        | Opcode::UshrImm
        | Opcode::MulImm
        | Opcode::BinaryConst
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumericJmp
        | Opcode::Neg
        | Opcode::Not
        | Opcode::GetPropIc => Uses::new(&[b], Some(a)),
        Opcode::StepLtJmp => Uses::new(&[a, b], Some(a)),
        Opcode::JmpIfFalse
        | Opcode::JmpIfTrue
        | Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::CmpImmJmp
        | Opcode::CmpPrimJmp
        | Opcode::CmpConstJmp
        | Opcode::Switch
        | Opcode::SetGlobalSlot
        | Opcode::SetUpval => Uses::new(&[a], None),
        Opcode::Return if decode_bx(word) != RETURN_UNDEFINED => Uses::new(&[a], None),
        Opcode::LtJmpFalse
        | Opcode::LeJmpFalse
        | Opcode::EqJmpFalse
        | Opcode::CmpJmp
        | Opcode::SetPropIc
        | Opcode::DefinePropIc => Uses::new(&[a, b], None),
        Opcode::SetElem | Opcode::SetElemAt => Uses::new(&[a, b, c], None),
        Opcode::Call => {
            let receiver = u8::from(c != NO_RECEIVER);
            Uses::rows([(a, 1), (a + 1, receiver), (a.wrapping_add(2), b)], a)
        }
        Opcode::CallMethodIc => Uses::rows([(a + 1, 1), (a.wrapping_add(2), b), (0, 0)], a),
        Opcode::Construct => Uses::rows([(a, 1), (a.wrapping_add(1), b), (0, 0)], a),
        Opcode::ApplyArguments => Uses::rows([(a, 4), (b, 1), (0, 0)], a),
        Opcode::Ext => extended_uses(word, second_word(ipc)),
        Opcode::Return
        | Opcode::Jmp
        | Opcode::LoadPrims
        | Opcode::CompileLazy
        | Opcode::Invalid => Uses::default(),
    }
}

/// Only the instructions that programs run often. The others count as having neither operands nor
/// a result, which can only make the share of reused results too small.
fn extended_uses(word: u32, payload: u32) -> Uses {
    let (low, high) = (decode_b(word), decode_c(word));
    let [first, second, third, _] = payload.to_le_bytes();
    let Some(op) = decode_extop(decode_a(word)) else {
        return Uses::default();
    };
    match op {
        ExtOp::Pow
        | ExtOp::Eq
        | ExtOp::NotEq
        | ExtOp::StrictNotEq
        | ExtOp::Gt
        | ExtOp::Ge
        | ExtOp::In
        | ExtOp::InstanceOf
        | ExtOp::GetPrivateKey => Uses::new(&[first, second], Some(low)),
        ExtOp::BitNot
        | ExtOp::Pos
        | ExtOp::TypeOf
        | ExtOp::ToObject
        | ExtOp::ToPropertyKey
        | ExtOp::ToAddPrim => Uses::new(&[first], Some(low)),
        ExtOp::CheckTdz
        | ExtOp::CheckObject
        | ExtOp::Throw
        | ExtOp::JmpIfNullish
        | ExtOp::JmpIfNotNullish
        | ExtOp::SetGlobalIc
        | ExtOp::SetWideLocal => Uses::new(&[low], None),
        ExtOp::SetPrivateKey | ExtOp::DefinePrivateKey => Uses::new(&[first, second, third], None),
        ExtOp::NewArray | ExtOp::TemplateConcat | ExtOp::AddJoin => {
            Uses::rows([(first, second), (0, 0), (0, 0)], low)
        }
        ExtOp::GetArgument if payload & ARG_INDEX_IMM == 0 => Uses::new(&[first], Some(low)),
        ExtOp::IterStep => Uses::new(&[high], Some(low)),
        ExtOp::GetArgument
        | ExtOp::NewClosure
        | ExtOp::NewRegExp
        | ExtOp::LoadConstWide
        | ExtOp::GetNewTarget
        | ExtOp::GetArgumentsLength
        | ExtOp::GetWideLocal
        | ExtOp::CreateArguments
        | ExtOp::CreateClass
        | ExtOp::TypeOfGlobal => Uses::new(&[], Some(low)),
        _ => Uses::default(),
    }
}

fn code_of(word: u32) -> usize {
    let (code, extended) = (usize::from(word as u8), usize::from(decode_a(word)));
    if code == Opcode::Ext as usize && extended < EXTENDED {
        return Opcode::COUNT + extended;
    }
    code
}

/// After these another function runs in the same place of the call stack, so what comes next does
/// not follow them although the depth is the same.
fn leaves_function(code: usize) -> bool {
    let leaving = [ExtOp::Yield, ExtOp::YieldStar, ExtOp::Await];
    code == Opcode::Return as usize
        || leaving
            .iter()
            .any(|&op| code == Opcode::COUNT + op as usize)
}

/// Counts the instruction at `ipc`, which is about to run in a frame `depth` deep. It follows the
/// last one only if no call, return or nested run was between them.
#[inline(never)]
pub(super) fn step(depth: usize, ipc: *const u32) {
    let word = word_after(ipc, 0);
    let (code, last, before) = (code_of(word), LAST.load(Relaxed), BEFORE.load(Relaxed));
    let uses = uses(word, ipc);
    let follows = last != NONE && depth == DEPTH.load(Relaxed) && !leaves_function(last);
    add(&OPS[code]);
    if follows {
        add(&PAIRS[last * CODES + code]);
        count_operands(code, &uses);
    }
    if follows && before != NONE {
        let triple = &TRIPLES[(before * CODES + last) * CODES + code];
        triple.store(triple.load(Relaxed).saturating_add(1), Relaxed);
    }
    BEFORE.store(if follows { last } else { NONE }, Relaxed);
    LAST.store(code, Relaxed);
    DEPTH.store(depth, Relaxed);
    WRITTEN.store(uses.writes.map_or(NONE, usize::from), Relaxed);
}

fn count_operands(code: usize, uses: &Uses) {
    let written = WRITTEN.load(Relaxed);
    if written == NONE {
        return;
    }
    let row = &OPERANDS[code];
    add(&row[0]);
    let hits = uses
        .reads
        .map(|(first, count)| (first..first + count).contains(&written));
    if hits.contains(&true) {
        add(&row[1]);
    }
    for (operand, _) in hits.iter().enumerate().filter(|hit| *hit.1) {
        add(&row[2 + operand]);
    }
}

/// Counts something that the running instruction does. A nested run changes which one that is, so
/// this belongs before anything that can call a function.
#[inline(never)]
pub(crate) fn exit(kind: Exit, detail: u32) {
    EXITS.add(kind as u8, LAST.load(Relaxed), detail);
}

pub(crate) fn event(event: Event) {
    let kind = KINDS.len() as u8 + event as u8;
    EXITS.add(kind, LAST.load(Relaxed), 0);
}

fn describe(vm: &Vm, value: Value) -> u32 {
    if let Some(id) = value.as_object() {
        let header = vm.heap.header(id);
        return 1 + 2 * u32::from(header.kind.as_u8()) + u32::from(header.shape == ShapeId::DICT);
    }
    let kinds = [
        value.is_i32(),
        value.is_f64(),
        value.is_string(),
        value.is_undefined(),
        value.is_null(),
        value.is_bool(),
        value.is_symbol(),
        value.is_bigint(),
    ];
    200 + kinds.iter().position(|&is| is).unwrap_or(kinds.len()) as u32
}

fn description(code: u32) -> String {
    let primitives = [
        "int",
        "double",
        "string",
        "undefined",
        "null",
        "boolean",
        "symbol",
        "bigint",
        "other",
    ];
    match code {
        0 => String::new(),
        200.. => primitives[(code as usize - 200).min(8)].to_owned(),
        _ => {
            let kind = ObjectKind::from_u8(((code - 1) / 2) as u8);
            let table = if code.is_multiple_of(2) {
                "(dictionary)"
            } else {
                ""
            };
            format!("{kind:?}{table}")
        }
    }
}

pub(crate) fn values(kind: Exit, vm: &Vm, left: Value, right: Value) {
    exit(
        kind,
        (describe(vm, left) << 8) | (describe(vm, right) << 16),
    );
}

pub(crate) fn callee(vm: &Vm, callee: Value) {
    exit(Exit::IndirectCall, describe(vm, callee) << 8);
}

/// Counts an access that its inline cache did not answer, with what the cache held and the object.
/// A cache that is empty again and again belongs to a property that cannot be cached.
pub(crate) fn miss(kind: Exit, vm: &Vm, cache: &InlineCache, object: Value) {
    let shape = object.as_object().map(|id| vm.heap.header(id).shape);
    let reason = match (shape, cache.kind()) {
        (None, _) => NOT_AN_OBJECT,
        (_, IcKind::Uninitialized) => EMPTY_CACHE,
        (_, IcKind::Polymorphic) => POLYMORPHIC,
        (_, IcKind::Megamorphic) => MEGAMORPHIC,
        (Some(shape), _) if shape == cache.shape => SAME_SHAPE,
        _ => OTHER_SHAPE,
    };
    exit(kind, reason | (describe(vm, object) << 8));
    NAMES.add(kind as u8, LAST.load(Relaxed), cache.atom.0);
}

pub(crate) fn accessor(kind: Exit, vm: &Vm, cache: &InlineCache, object: Value) {
    exit(kind, ACCESSOR | (describe(vm, object) << 8));
    NAMES.add(kind as u8, LAST.load(Relaxed), cache.atom.0);
}

pub(crate) fn in_loop_accessor(kind: Exit, vm: &Vm, cache: &InlineCache, object: Value) {
    let is_proxy = object
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Proxy);
    let reason = if is_proxy {
        IN_LOOP_PROXY
    } else {
        IN_LOOP_ACCESSOR
    };
    exit(kind, reason | (describe(vm, object) << 8));
    NAMES.add(kind as u8, LAST.load(Relaxed), cache.atom.0);
}

/// Wind cannot print, so the program that contains it says how. Without that the counts are
/// taken all the same and nobody sees them.
pub fn set_output(print: fn(&str)) {
    if let Ok(mut output) = OUTPUT.lock() {
        *output = Some(print);
    }
}

/// Counts the call of a built-in. Benchmarks report each result by calling one of the harness,
/// which is therefore also the moment to print what they did.
pub(super) fn builtin(vm: &Vm, index: u32, first: Value) {
    let Some(name) = vm.natives.get(index as usize).map(|native| native.name) else {
        return;
    };
    let reports = matches!(vm.atoms.resolve(name), Some("print" | "__print"));
    if !reports {
        return NAMES.add(Exit::Builtin as u8, LAST.load(Relaxed), name.0);
    }
    let Some(text) = first.as_string() else {
        return;
    };
    let text = String::from_utf16_lossy(&vm.heap.string_code_units(text));
    // One harness prints "name: score". The other prints the times of a whole workload, which it
    // names itself, and then once more for every timer that is left.
    if text.starts_with('{') {
        if text.contains("\"times\"") {
            report(vm, "-");
        }
    } else if let Some((name, _)) = text.split_once(": ") {
        report(vm, name);
    }
}

fn ranked(counts: impl Iterator<Item = u64>) -> Vec<(u64, usize)> {
    let mut rows: Vec<_> = counts
        .enumerate()
        .filter(|row| row.1 != 0)
        .map(|(code, count)| (count, code))
        .collect();
    rows.sort_unstable_by(|left, right| right.cmp(left));
    rows
}

fn code_name(code: usize) -> String {
    if code < Opcode::COUNT {
        return format!("{:?}", Opcode::from_u8(code as u8));
    }
    let extended = decode_extop((code - Opcode::COUNT) as u8);
    extended.map_or_else(|| "-".to_owned(), |op| format!("{op:?}"))
}

fn sequence_name(mut code: usize, length: usize) -> String {
    let mut names = Vec::new();
    for _ in 0..length {
        names.insert(0, code_name(code % CODES));
        code /= CODES;
    }
    names.join(">")
}

fn kind_name(kind: usize) -> String {
    match kind.checked_sub(KINDS.len()) {
        Some(event) => EVENTS
            .get(event)
            .map_or_else(String::new, |event| format!("{event:?}")),
        None => KINDS[kind].to_owned(),
    }
}

fn exit_name(key: u64) -> String {
    if key == 0 {
        return "table-full".to_owned();
    }
    let [reason, left, right, ..] = (key as u32).to_le_bytes();
    let kind = kind_name((key >> 56) as usize);
    let mut name = format!("{kind} {}", code_name((key >> 48) as usize & 0xFF));
    let details = [
        REASONS[usize::from(reason)].to_owned(),
        description(u32::from(left)),
        description(u32::from(right)),
    ];
    for detail in details.iter().filter(|detail| !detail.is_empty()) {
        name.push(' ');
        name.push_str(detail);
    }
    name
}

fn property_name(vm: &Vm, key: u64) -> String {
    if key == 0 {
        return "table-full".to_owned();
    }
    let kind = kind_name((key >> 56) as usize);
    let text = vm.atoms.resolve(Atom(key as u32)).unwrap_or("(symbol)");
    let text: String = text
        .chars()
        .take(40)
        .flat_map(char::escape_default)
        .collect();
    format!("{kind} {} {text}", code_name((key >> 48) as usize & 0xFF))
}

fn line(head: &str, rows: impl Iterator<Item = (u64, String)>) -> String {
    let mut line = head.to_owned();
    for (count, name) in rows {
        let _ = write!(line, "\t{count} {name}");
    }
    line
}

fn operand_row(code: usize, executed: u64) -> (u64, String) {
    let counts = OPERANDS[code].each_ref().map(|count| count.load(Relaxed));
    let [had, any, first, second, third] = counts;
    let name = code_name(code);
    (
        executed,
        format!("{had} {any} {first} {second} {third} {name}"),
    )
}

/// Prints one line for each table and empties all of them. Every field after the third is a count,
/// a space and a name, since the name of a property can contain anything else.
fn report(vm: &Vm, benchmark: &str) {
    let ops = ranked(OPS.iter().map(|count| count.swap(0, Relaxed)));
    let pairs = ranked(PAIRS.iter().map(|count| count.swap(0, Relaxed)));
    let triples = ranked(TRIPLES.iter().map(|count| count.swap(0, Relaxed).into()));
    let (exits, names) = (EXITS.drain(), NAMES.drain());
    let total: u64 = ops.iter().map(|row| row.0).sum();
    let head = |table: &str| format!("{table}\t{benchmark}\t{total}");
    let sequences = |rows: Vec<(u64, usize)>, top: usize, length: usize| {
        let rows = rows.into_iter().take(top);
        rows.map(move |(count, code)| (count, sequence_name(code, length)))
    };
    let operands: Vec<_> = ops
        .iter()
        .take(15)
        .map(|row| operand_row(row.1, row.0))
        .collect();
    for count in OPERANDS.iter().flatten() {
        count.store(0, Relaxed);
    }
    let exits = exits.into_iter().take(60);
    let names = names.into_iter().take(20);
    let lines = [
        line(&head("OPS"), sequences(ops, 40, 1)),
        line(&head("PAIRS"), sequences(pairs, 60, 2)),
        line(&head("TRIPLES"), sequences(triples, 40, 3)),
        line(
            &head("EXITS"),
            exits.map(|(count, key)| (count, exit_name(key))),
        ),
        line(
            &head("NAMES"),
            names.map(|(count, key)| (count, property_name(vm, key))),
        ),
        line(&head("REGS"), operands.into_iter()),
    ];
    let print = OUTPUT.lock().ok().and_then(|output| *output);
    if let Some(print) = print {
        lines.iter().for_each(|line| print(line));
    }
}
