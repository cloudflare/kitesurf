// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constant `switch` cases. One instruction finds the clause of a value in a hash table, because
//! a chain of tests takes longest for the default and for all the cases near the end.

use alloc::vec;
use alloc::vec::Vec;

use crate::compiler::bytecode::{Opcode, TYPEOF_SWITCH_TABLE, encode_abx, encode_sjx};
use crate::compiler::emit::{Fixup, FixupKind, FuncCtx};
pub(crate) use crate::compiler::strict_key::strict_key;
use crate::error::Span;
use crate::string::StringArena;
use crate::value::{StringId, Value};

/// A lookup costs about as much as two tests of a chain. Up to three cases, the average chain is
/// no longer than that; from four on, the default alone takes twice as long as a lookup.
pub(crate) const MIN_TABLE_CASES: usize = 4;

/// The instruction has 16 bits for the number of its slots, and half of them stay free so that
/// a search ends soon. A longer list of cases gets several tables.
const MAX_TABLE_CASES: usize = 1 << 15;

/// A text that grows piece by piece would be put together and hashed again for every `switch`.
/// Its length alone tells it from nearly every case, so a longer one is compared with each.
const LONG_TEXT: u32 = 256;

/// Maximum linear-probe distance allowed when building a `Switch` hash table.
/// Cases that exceed this bound spill to a branch chain, preventing compile-time O(N^2) DoS.
const MAX_PROBE_LEN: usize = 16;

const CASE_STR_DOMAIN: u64 = 0x94d0_49bb_1331_11eb;

/// Computes the seeded starting slot hash for a constant `switch` key using the given seed.
#[inline(always)]
pub(crate) fn case_hash_seeded(strings: &StringArena, seed: u64, value: Value) -> u32 {
    match value.as_string() {
        Some(id) => crate::hash::hash_u32(
            seed ^ CASE_STR_DOMAIN,
            strings.known_hash_for_seed(id, seed),
        ),
        None => {
            let mixed = crate::hash::hash_u64(seed, value.to_bits());
            (mixed ^ (mixed >> 32)) as u32
        }
    }
}

/// Computes the seeded starting slot hash for a constant `switch` key using the arena seed.
#[inline(always)]
pub(crate) fn case_hash(strings: &StringArena, value: Value) -> u32 {
    case_hash_seeded(strings, strings.seed(), value)
}

/// The two integer constants a table stores after its slots, so a lookup hashes with the seed
/// the table was laid out with even after `Vm::rekey` changed the arena seed.
pub(crate) fn table_seed_consts(seed: u64) -> [Value; 2] {
    [
        Value::from_i32(seed as u32 as i32),
        Value::from_i32((seed >> 32) as u32 as i32),
    ]
}

/// Rebuilds the seed stored after a table's slots.
#[inline(always)]
pub(crate) fn decode_table_seed(low: Value, high: Value) -> u64 {
    let low = low.as_i32().unwrap_or(0) as u32 as u64;
    let high = high.as_i32().unwrap_or(0) as u32 as u64;
    low | (high << 32)
}

/// Tracks remaining fuel and remainder while probing a `Switch` table without indirect
/// closures or `JsError` construction on each case comparison.
pub(crate) struct CaseFuel {
    pub(crate) fuel: u64,
    pub(crate) remainder: u64,
}

impl CaseFuel {
    #[inline(always)]
    fn charge(&mut self, units: u32) -> bool {
        let fuel = self.fuel;
        if fuel == u64::MAX {
            return true;
        }
        let total = self.remainder.wrapping_add(u64::from(units));
        self.remainder = total & (crate::vm::NATIVE_WORK_PER_STEP - 1);
        let steps = total / crate::vm::NATIVE_WORK_PER_STEP;
        if fuel <= steps {
            self.fuel = 0;
            return false;
        }
        self.fuel = fuel - steps;
        true
    }
}

/// Finds the slot of the case that is strictly equal to `value`. It runs no code of the page,
/// and a text that has no hash yet gets one, so the next search for it is short.
pub(crate) fn find_case(
    strings: &mut StringArena,
    seed: u64,
    slots: &[Value],
    value: Value,
    charge: &mut CaseFuel,
) -> Option<Option<usize>> {
    let Some(mut key) = strict_key(value) else {
        return Some(None);
    };
    if let Some(id) = value.as_string() {
        if strings.known_hash(id) == 0 && strings.len(id) > LONG_TEXT {
            for (index, &case) in slots.iter().enumerate() {
                if is_same_charged(strings, case, value, charge)? {
                    return Some(Some(index));
                }
            }
            return Some(None);
        }
        key = Value::from_string(text_key(strings, id));
    }
    let slot = find_slot_charged(strings, seed, slots, key, charge)?;
    Some(slot.filter(|&slot| !slots[slot].is_empty()))
}
fn find_slot_bounded(
    strings: &StringArena,
    slots: &[Value],
    key: Value,
    max_probes: usize,
) -> Option<usize> {
    let start = case_hash(strings, key) as usize;
    let mask = slots.len().wrapping_sub(1);
    let limit = max_probes.min(slots.len());
    (0..limit)
        .map(|step| start.wrapping_add(step) & mask)
        .find(|&slot| slots[slot].is_empty() || is_same(strings, slots[slot], key))
}

fn find_slot_charged(
    strings: &mut StringArena,
    seed: u64,
    slots: &[Value],
    key: Value,
    charge: &mut CaseFuel,
) -> Option<Option<usize>> {
    let start = case_hash_seeded(strings, seed, key) as usize;
    let mask = slots.len().wrapping_sub(1);
    for step in 0..slots.len() {
        let slot = start.wrapping_add(step) & mask;
        if slots[slot].is_empty() || is_same_charged(strings, slots[slot], key, charge)? {
            return Some(Some(slot));
        }
    }
    Some(None)
}

fn is_same(strings: &StringArena, case: Value, key: Value) -> bool {
    if let (Some(case), Some(key)) = (case.as_string(), key.as_string()) {
        return strings.same_text(case, key);
    }
    case.to_bits() == key.to_bits()
}

#[inline(always)]
fn is_same_charged(
    strings: &StringArena,
    case: Value,
    key: Value,
    charge: &mut CaseFuel,
) -> Option<bool> {
    if case.to_bits() == key.to_bits() {
        return Some(true);
    }
    let (Some(case), Some(key)) = (case.as_string(), key.as_string()) else {
        return Some(false);
    };
    let (eq, min_len) = strings.same_text_with_work(case, key);
    if !charge.charge(min_len.max(1)) {
        return None;
    }
    Some(eq.unwrap_or_else(|| strings.same_text(case, key)))
}

/// Equal texts have to start at the same slot. A single character has a fixed id in place of a
/// hash, but a view of a longer text can be a string of its own with just one character.
fn text_key(strings: &mut StringArena, id: StringId) -> StringId {
    if strings.len(id) == 1
        && let Some(character) = strings.ascii_char(id, 0)
    {
        return character;
    }
    strings.hash_of(id);
    id
}

impl FuncCtx {
    /// Tests `reg` against constants from `strict_key`, each with the label of its clause. Other
    /// values go on at `miss`, or behind the tests if this returns true.
    pub(crate) fn emit_constant_cases(
        &mut self,
        strings: &mut StringArena,
        reg: u8,
        mut cases: &[(Value, usize)],
        miss: usize,
        span: Span,
    ) -> bool {
        if cases.len() < MIN_TABLE_CASES {
            while let Some((&(value, label), rest)) = cases.split_first()
                && self.emit_constant_jump(reg, value, label, true, span)
            {
                cases = rest;
            }
        }
        if cases.is_empty() {
            return true;
        }
        while cases.len() > MAX_TABLE_CASES {
            let (table, rest) = cases.split_at(MAX_TABLE_CASES);
            let next = self.labels.len();
            self.labels.push(None);
            self.emit_case_table(strings, reg, table, next, span);
            self.last_label = Some(self.code.len());
            self.labels[next] = self.last_label;
            cases = rest;
        }
        self.emit_case_table(strings, reg, cases, miss, span);
        false
    }

    /// The constants of a table are in the pool, and a jump for each of them and one for a miss
    /// follow the instruction. Everything that reads code already knows both.
    fn emit_case_table(
        &mut self,
        strings: &mut StringArena,
        reg: u8,
        cases: &[(Value, usize)],
        miss: usize,
        span: Span,
    ) {
        let size = (cases.len() * 2).next_power_of_two();
        let mut slots = vec![Value::EMPTY; size];
        let mut labels = vec![miss; size + 1];
        let mut overflow: Vec<(Value, usize)> = Vec::new();
        for &(value, label) in cases {
            let key = match value.as_string() {
                Some(id) => Value::from_string(text_key(strings, id)),
                None => value,
            };
            // The first of two equal cases gets the slot, as it would win a chain of tests.
            // Cases exceeding `MAX_PROBE_LEN` spill in order so duplicates stay ordered too.
            match find_slot_bounded(strings, &slots, key, MAX_PROBE_LEN) {
                Some(slot) if slots[slot].is_empty() => {
                    slots[slot] = key;
                    labels[slot] = label;
                }
                Some(_) => {}
                None => overflow.push((key, label)),
            }
        }
        if !overflow.is_empty() {
            self.emit_case_table_overflow(strings, reg, slots, labels, overflow, miss, span);
            return;
        }
        self.emit_raw_switch_table(reg, slots, labels, strings.seed(), span);
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    #[allow(clippy::too_many_arguments)]
    fn emit_case_table_overflow(
        &mut self,
        strings: &StringArena,
        reg: u8,
        slots: Vec<Value>,
        mut labels: Vec<usize>,
        overflow: Vec<(Value, usize)>,
        miss: usize,
        span: Span,
    ) {
        let overflow_label = self.labels.len();
        self.labels.push(None);
        for (idx, target) in labels.iter_mut().enumerate() {
            if idx == slots.len() || slots[idx].is_empty() {
                *target = overflow_label;
            }
        }
        self.emit_raw_switch_table(reg, slots, labels, strings.seed(), span);
        self.last_label = Some(self.code.len());
        self.labels[overflow_label] = self.last_label;
        let mut fell_through = true;
        for (idx, &(value, label)) in overflow.iter().enumerate() {
            if self.emit_constant_jump(reg, value, label, true, span) {
                fell_through = true;
                continue;
            }
            let next = if idx + 1 < overflow.len() {
                let id = self.labels.len();
                self.labels.push(None);
                id
            } else {
                miss
            };
            let slot = (case_hash(strings, value) as usize) & 1;
            let mut single = vec![Value::EMPTY; 2];
            let mut single_labels = vec![next; 3];
            single[slot] = value;
            single_labels[slot] = label;
            self.emit_raw_switch_table(reg, single, single_labels, strings.seed(), span);
            fell_through = false;
            if next != miss {
                self.last_label = Some(self.code.len());
                self.labels[next] = self.last_label;
            }
        }
        if fell_through {
            let pc = self.code.len();
            self.fixups.push(Fixup {
                pc,
                label: miss,
                kind: FixupKind::Rel24,
            });
            self.code.push(encode_sjx(Opcode::Jmp, 0));
            self.spans.push(span);
            self.last_op = None;
        }
    }

    fn emit_raw_switch_table(
        &mut self,
        reg: u8,
        slots: Vec<Value>,
        labels: Vec<usize>,
        seed: u64,
        span: Span,
    ) {
        let size = slots.len();
        let header = encode_abx(Opcode::Switch, reg, (size - 1) as u16);
        self.code.extend([header, self.consts.len() as u32]);
        self.consts.extend(slots);
        self.consts.extend(table_seed_consts(seed));
        for label in labels {
            let pc = self.code.len();
            let kind = FixupKind::Case;
            self.fixups.push(Fixup { pc, label, kind });
            self.code.push(encode_sjx(Opcode::Jmp, 0));
        }
        self.spans.resize(self.code.len(), span);
        self.last_op = None;
    }
    /// Emits a `Switch` whose eight jumps correspond to `TYPE_NAMES`, skipping both `TypeOf`
    /// string materialization and a constant-pool hash lookup at runtime.
    pub(crate) fn emit_typeof_table(&mut self, reg: u8, labels: [usize; 8], span: Span) {
        let header = encode_abx(Opcode::Switch, reg, 7);
        self.code.extend([header, TYPEOF_SWITCH_TABLE]);
        for label in labels {
            let pc = self.code.len();
            let kind = FixupKind::Case;
            self.fixups.push(Fixup { pc, label, kind });
            self.code.push(encode_sjx(Opcode::Jmp, 0));
        }
        self.spans.resize(self.code.len(), span);
        self.last_op = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;

    fn table(strings: &mut StringArena, cases: &[Value]) -> Vec<Value> {
        let mut slots = vec![Value::EMPTY; (cases.len() * 2).next_power_of_two()];
        for &case in cases {
            let slot = find_slot_bounded(strings, &slots, case, slots.len()).expect("free slot");
            slots[slot] = case;
        }
        slots
    }

    fn text(strings: &mut StringArena, text: &str) -> Value {
        let units: Vec<u16> = text.encode_utf16().collect();
        Value::from_string(strings.literal(&units))
    }

    fn find(strings: &mut StringArena, slots: &[Value], value: Value) -> Option<usize> {
        let mut fuel = CaseFuel {
            fuel: u64::MAX,
            remainder: 0,
        };
        find_case(strings, strings.seed(), slots, value, &mut fuel).expect("charge")
    }

    #[test]
    fn numbers_are_found_in_every_form() {
        let mut strings = StringArena::new();
        let numbers = [
            0.0,
            1.0,
            1.5,
            -7.0,
            65_536.0,
            4_294_967_296.0,
            f64::INFINITY,
        ];
        let cases = numbers.map(Value::from_number);
        let slots = table(&mut strings, &cases);
        for (number, case) in numbers.into_iter().zip(cases) {
            for value in [case, Value::from_f64(number)] {
                let slot = find(&mut strings, &slots, value).expect("slot");
                assert_eq!(slots[slot], case, "{number}");
            }
        }
        let zero = find(&mut strings, &slots, Value::from_f64(-0.0));
        assert_eq!(zero.map(|slot| slots[slot]), Some(Value::from_i32(0)));
        for value in [Value::from_f64(f64::NAN), Value::from_i32(2), Value::NULL] {
            assert_eq!(find(&mut strings, &slots, value), None);
        }
    }

    #[test]
    fn texts_are_found_whatever_they_are_made_of() {
        let mut strings = StringArena::new();
        let names = ["", "a", "Identifier", "caf\u{e9}", "\u{3b1}\u{3b2}", "1"];
        let cases = names.map(|name| text(&mut strings, name));
        let slots = table(&mut strings, &cases);
        for (name, case) in names.into_iter().zip(cases) {
            let whole = strings.intern_str(&format!("<{name}>"));
            let slice = strings.slice_view(whole, 1, name.encode_utf16().count() as u32);
            let copy = strings.intern_str(name);
            for id in [slice, copy] {
                let slot = find(&mut strings, &slots, Value::from_string(id));
                assert_eq!(slot.map(|slot| slots[slot]), Some(case), "{name}");
            }
        }
        let (left, right) = (strings.intern_str("Ident"), strings.intern_str("ifier"));
        let rope = strings.rope(left, right);
        let slot = find(&mut strings, &slots, Value::from_string(rope));
        assert_eq!(slot.map(|slot| slots[slot]), Some(cases[2]));
        for value in [text(&mut strings, "Identifies"), Value::from_i32(1)] {
            assert_eq!(find(&mut strings, &slots, value), None);
        }
    }

    #[test]
    fn a_long_rope_is_compared_without_joining_it() {
        let mut strings = StringArena::new();
        let long = "x".repeat(400);
        let cases = [text(&mut strings, "x"), text(&mut strings, &long)];
        let slots = table(&mut strings, &cases);
        let half = strings.intern_str(&long[..200]);
        let rope = strings.rope(half, half);
        let slot = find(&mut strings, &slots, Value::from_string(rope));
        assert_eq!(slot.map(|slot| slots[slot]), Some(cases[1]));
        assert!(strings.text(rope).is_none(), "the rope is still one");
        let other = strings.rope(rope, half);
        assert_eq!(find(&mut strings, &slots, Value::from_string(other)), None);
    }

    #[test]
    fn case_fuel_charges_exact_steps_and_exhausts() {
        let mut strings = StringArena::new();
        let cases = [
            text(&mut strings, &"a".repeat(32)),
            text(&mut strings, &"b".repeat(32)),
            text(&mut strings, &"c".repeat(32)),
            text(&mut strings, &"d".repeat(32)),
        ];
        let slots = table(&mut strings, &cases);
        let whole = strings.intern_str(&format!("<{}>", "c".repeat(32)));
        let probe = Value::from_string(strings.slice_view(whole, 1, 32));
        let mut fuel = CaseFuel {
            fuel: 10,
            remainder: 0,
        };
        let seed = strings.seed();
        let found = find_case(&mut strings, seed, &slots, probe, &mut fuel).expect("ok");
        assert_eq!(found.map(|slot| slots[slot]), Some(cases[2]));
        let spent = 10 - fuel.fuel;
        assert!(spent >= 1);
        let mut tight = CaseFuel {
            fuel: spent,
            remainder: 0,
        };
        let seed = strings.seed();
        assert_eq!(
            find_case(&mut strings, seed, &slots, probe, &mut tight),
            None
        );
        assert_eq!(tight.fuel, 0);
        let mut enough = CaseFuel {
            fuel: spent + 1,
            remainder: 0,
        };
        let seed = strings.seed();
        assert_eq!(
            find_case(&mut strings, seed, &slots, probe, &mut enough)
                .expect("enough")
                .map(|slot| slots[slot]),
            Some(cases[2])
        );
        assert_eq!(enough.fuel, 1);
    }

    #[test]
    fn case_hash_disperses_multiples_of_table_size_and_low_zero_floats() {
        let strings = StringArena::new();
        let mask = (1u32 << 13) - 1;
        let mut int_buckets = vec![0u32; (mask + 1) as usize];
        for k in 0..4096i32 {
            let val = Value::from_i32(k.wrapping_mul(65_536));
            int_buckets[(case_hash(&strings, val) & mask) as usize] += 1;
        }
        let max_int_bucket = int_buckets.into_iter().max().unwrap_or(0);
        assert!(max_int_bucket < 16, "i32 clustering: {max_int_bucket}");

        let mut float_buckets = vec![0u32; 2048];
        for exp in 1..=512u32 {
            let val = Value::from_f64((f64::from(exp)) * 4_294_967_296.0);
            float_buckets[(case_hash(&strings, val) & 2047) as usize] += 1;
        }
        let max_float_bucket = float_buckets.into_iter().max().unwrap_or(0);
        assert!(max_float_bucket < 16, "f64 clustering: {max_float_bucket}");
    }

    #[test]
    fn find_slot_bounded_caps_probe_distance_on_full_cluster() {
        let strings = StringArena::new();
        let mut slots = vec![Value::EMPTY; 64];
        let key = Value::from_i32(42);
        let start = (case_hash(&strings, key) as usize) & 63;
        for step in 0..MAX_PROBE_LEN {
            slots[(start + step) & 63] = Value::from_i32(1000 + step as i32);
        }
        assert_eq!(
            find_slot_bounded(&strings, &slots, key, MAX_PROBE_LEN),
            None
        );
        assert!(
            find_slot_bounded(&strings, &slots, key, MAX_PROBE_LEN + 1).is_some(),
            "slot just beyond cap is free"
        );
    }
}
