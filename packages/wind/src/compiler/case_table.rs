// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constant `switch` cases. One instruction finds the clause of a value in a hash table, because
//! a chain of tests takes longest for the default and for all the cases near the end.

use crate::compiler::bytecode::{Opcode, TYPEOF_SWITCH_TABLE, encode_abx, encode_sjx};
use crate::compiler::emit::{Fixup, FixupKind, FuncCtx};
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

/// Returns the form that all numbers equal to this one share. NaN is not even equal to itself
/// and has none. Strings keep their id, although the same text can have another one.
pub(crate) fn strict_key(value: Value) -> Option<Value> {
    if !value.is_f64() {
        return Some(value);
    }
    let number = value.as_f64_unchecked();
    (!number.is_nan()).then(|| Value::from_number(number + 0.0))
}

/// The number of the slot where the search for a value starts, before it is cut to the size of
/// the table. The interpreter loop looks at that slot itself.
#[inline(always)]
pub(crate) fn case_hash(strings: &StringArena, value: Value) -> u32 {
    match value.as_string() {
        Some(id) => strings.known_hash(id),
        None => value.to_bits() as u32,
    }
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
#[optimize(size)]
pub(crate) fn find_case(
    strings: &mut StringArena,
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
    let slot = find_slot_charged(strings, slots, key, charge)?;
    Some(slot.filter(|&slot| !slots[slot].is_empty()))
}

/// Returns the slot of `key`, or the free slot where the search for it ends. A damaged table can
/// lack a free one, and must not make this search forever.
fn find_slot(strings: &StringArena, slots: &[Value], key: Value) -> Option<usize> {
    let start = case_hash(strings, key) as usize;
    let mask = slots.len().wrapping_sub(1);
    (0..slots.len())
        .map(|step| start.wrapping_add(step) & mask)
        .find(|&slot| slots[slot].is_empty() || is_same(strings, slots[slot], key))
}

fn find_slot_charged(
    strings: &mut StringArena,
    slots: &[Value],
    key: Value,
    charge: &mut CaseFuel,
) -> Option<Option<usize>> {
    let start = case_hash(strings, key) as usize;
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
    #[optimize(size)]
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
    #[optimize(size)]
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
        for &(value, label) in cases {
            let key = match value.as_string() {
                Some(id) => Value::from_string(text_key(strings, id)),
                None => value,
            };
            // The first of two equal cases gets the slot, as it would win a chain of tests.
            // The clause of the second one can still be reached from the clause above it.
            if let Some(slot) = find_slot(strings, &slots, key)
                && slots[slot].is_empty()
            {
                slots[slot] = key;
                labels[slot] = label;
            }
        }
        let header = encode_abx(Opcode::Switch, reg, (size - 1) as u16);
        self.code.extend([header, self.consts.len() as u32]);
        self.consts.extend(slots);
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
    #[optimize(size)]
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

    fn table(strings: &mut StringArena, cases: &[Value]) -> Vec<Value> {
        let mut slots = vec![Value::EMPTY; (cases.len() * 2).next_power_of_two()];
        for &case in cases {
            let slot = find_slot(strings, &slots, case).expect("free slot");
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
        find_case(strings, slots, value, &mut fuel).expect("charge")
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
        let found = find_case(&mut strings, &slots, probe, &mut fuel).expect("ok");
        assert_eq!(found.map(|slot| slots[slot]), Some(cases[2]));
        let spent = 10 - fuel.fuel;
        assert!(spent >= 1);
        let mut tight = CaseFuel {
            fuel: spent,
            remainder: 0,
        };
        assert_eq!(find_case(&mut strings, &slots, probe, &mut tight), None);
        assert_eq!(tight.fuel, 0);
        let mut enough = CaseFuel {
            fuel: spent + 1,
            remainder: 0,
        };
        assert_eq!(
            find_case(&mut strings, &slots, probe, &mut enough)
                .expect("enough")
                .map(|slot| slots[slot]),
            Some(cases[2])
        );
        assert_eq!(enough.fuel, 1);
    }
}
