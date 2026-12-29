/// Maximum linear-probe distance allowed when building a `Switch` hash table.
/// Cases that exceed this bound spill to a branch chain, preventing compile-time O(N^2) DoS.
const MAX_PROBE_LEN: usize = 16;

const CASE_STR_DOMAIN: u64 = 0x94d0_49bb_1331_11eb;

/// Computes the seeded starting slot hash for a constant `switch` key using the instance seed.
    let seed = crate::hash::seed();
        Some(id) => crate::hash::hash_u32(seed ^ CASE_STR_DOMAIN, strings.known_hash(id)),
        None => {
            let mixed = crate::hash::hash_u64(seed, value.to_bits());
            (mixed ^ (mixed >> 32)) as u32
        }
pub(crate) fn find_case(
    strings: &mut StringArena,
    slots: &[Value],
    value: Value,
    let Some(mut key) = strict_key(value) else {
    };
            for (index, &case) in slots.iter().enumerate() {
                }
            }
/// Returns the slot of `key` or the first free slot within `max_probes` steps.
/// Returning `None` signals pathological clustering so the compiler spills to a branch chain.
fn find_slot_bounded(
    strings: &StringArena,
    slots: &[Value],
    key: Value,
    max_probes: usize,
) -> Option<usize> {
    let limit = max_probes.min(slots.len());
    (0..limit)
fn find_slot_charged(
    strings: &mut StringArena,
    slots: &[Value],
    key: Value,
    let start = case_hash(strings, key) as usize;
    let mask = slots.len().wrapping_sub(1);
    for step in 0..slots.len() {
        let slot = start.wrapping_add(step) & mask;
        }
    }
}

fn is_same_charged(
    case: Value,
    key: Value,
    if case.to_bits() == key.to_bits() {
    }
    }
}

        let mut overflow: Vec<(Value, usize)> = Vec::new();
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
            return;
        }
        let overflow_label = self.labels.len();
        self.labels.push(None);
        for (idx, target) in labels.iter_mut().enumerate() {
            if idx == slots.len() || slots[idx].is_empty() {
                *target = overflow_label;
            }
        }
        self.emit_raw_switch_table(reg, slots, labels, span);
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
            self.emit_raw_switch_table(reg, single, single_labels, span);
            fell_through = false;
            if next != miss {
                self.last_label = Some(self.code.len());
                self.labels[next] = self.last_label;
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
        span: Span,
    ) {
        let size = slots.len();
            let slot = find_slot_bounded(strings, &slots, case, slots.len()).expect("free slot");
    fn find(strings: &mut StringArena, slots: &[Value], value: Value) -> Option<usize> {
    }

                let slot = find(&mut strings, &slots, value).expect("slot");
        let zero = find(&mut strings, &slots, Value::from_f64(-0.0));
            assert_eq!(find(&mut strings, &slots, value), None);
                let slot = find(&mut strings, &slots, Value::from_string(id));
        let slot = find(&mut strings, &slots, Value::from_string(rope));
            assert_eq!(find(&mut strings, &slots, value), None);
        let slot = find(&mut strings, &slots, Value::from_string(rope));
        assert_eq!(find(&mut strings, &slots, Value::from_string(other)), None);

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
