use super::*;

/// Distinct strings that all collide under an unfinalized multiply-xor word hash.
fn multiply_xor_collisions(count: usize) -> Vec<String> {
    const SEED: u64 = 0x517c_c1b7_2722_0a95;
    (0u32..)
        .filter_map(|i| {
            let head = format!("{:08x}", i.reverse_bits());
            let word = u64::from_le_bytes(head.as_bytes().try_into().ok()?);
            let tail = !(SEED ^ 16 ^ word).wrapping_mul(SEED);
            let tail = tail.to_le_bytes();
            let tail = std::str::from_utf8(&tail).ok().filter(|t| t.is_ascii())?;
            Some(head + tail)
        })
        .take(count)
        .collect()
}

#[test]
fn crafted_strings_do_not_share_a_probe_chain() {
    let slots: std::collections::HashSet<u32> = multiply_xor_collisions(512)
        .iter()
        .map(|value| seeded_hash(0x243f_6a88_85a3_08d3, value) & 1023)
        .collect();
    assert!(slots.len() > 256, "only {} distinct slots", slots.len());
}

#[test]
fn intern_dedups_and_lowercases() {
    let mut table = AtomTable::new();
    assert_eq!(table.resolve(AtomId::EMPTY), "");
    let a = table.intern("div");
    let b = table.intern_ascii_lowercase("DIV");
    assert_eq!(a, b);
    assert_eq!(table.resolve(a), "div");
    assert_eq!(table.get("div"), Some(a));
    assert_eq!(table.get("span"), None);
}

#[test]
fn slab_stores_entries_contiguously() {
    let mut table = AtomTable::new();
    let values = ["div", "héllo", "世界", ""];
    for value in values {
        let id = table.intern(value);
        assert_eq!(table.resolve(id), value);
    }
    assert_eq!(table.offsets.len(), table.len() + 1);
    assert_eq!(table.offsets[0], 0);
    let total: usize = values.iter().map(|v| v.len()).sum();
    assert_eq!(table.buf.len(), total);
    assert_eq!(table.offsets[table.len()], total as u32);
}

#[test]
fn grows_across_many_atoms() {
    let mut table = AtomTable::new();
    let mut ids = Vec::new();
    for i in 0..200 {
        let text = format!("atom-{i}");
        let id = table.intern(&text);
        assert_eq!(table.resolve(id), text);
        assert_eq!(table.get(&text), Some(id));
        ids.push(id);
    }
    assert_eq!(table.len(), 201);
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(*id, AtomId(i as u32 + 1));
        assert_eq!(table.intern(&format!("atom-{i}")), *id);
    }
}

#[test]
fn get_ascii_lower_matches_case_and_long_inputs() {
    let mut table = AtomTable::new();
    let id = table.intern("font-family");
    assert_eq!(table.get_ascii_lower("FONT-FAMILY"), Some(id));
    assert_eq!(table.get_ascii_lower("font-family"), Some(id));
    assert_eq!(table.get_ascii_lower("FONT-FAMILY-X"), None);
    let long = "a".repeat(80);
    let long_id = table.intern(&long);
    assert_eq!(
        table.get_ascii_lower(&long.to_ascii_uppercase()),
        Some(long_id)
    );
}

fn assert_mirror(table: &AtomTable) {
    let cap = table.slot_ids.len();
    if cap == 0 {
        assert!(table.ctrl.is_empty());
        return;
    }
    assert_eq!(table.ctrl.len(), cap + 8);
    assert_eq!(&table.ctrl[cap..cap + 8], &table.ctrl[..8]);
}

#[test]
fn empty_table_has_mirrored_control_bytes() {
    let table = AtomTable::new();
    assert_eq!(table.slot_ids.len(), 8);
    assert_mirror(&table);
    assert_eq!(table.get(""), Some(AtomId::EMPTY));
    assert_eq!(table.get("missing"), None);
    assert_eq!(table.ctrl[..8].iter().filter(|&&b| b != 0).count(), 1);
    assert!(table.ctrl.iter().all(|&b| b == 0 || b & 0x80 != 0));
}

#[test]
fn single_item_is_found_and_mirrored() {
    let mut table = AtomTable::new();
    let id = table.intern("div");
    assert_eq!(table.get("div"), Some(id));
    assert_eq!(table.intern("div"), id);
    assert_eq!(table.resolve(id), "div");
    assert_mirror(&table);
    assert_eq!(table.get("sp"), None);
    assert_eq!(table.slot_ids.iter().filter(|&&s| s != 0).count(), 2);
}

#[test]
fn probe_wraps_through_mirror_tail() {
    let mut table = AtomTable::new();
    let cap = table.slot_ids.len();
    let tail_start = cap - 2;
    let mask = cap - 1;
    let seed = table.seed;
    let late = (0u32..10_000)
        .map(|i| format!("late-{i}"))
        .find(|s| seeded_hash(seed, s) as usize & mask == tail_start)
        .expect("tail key");
    let head = (0u32..10_000)
        .map(|i| format!("head-{i}"))
        .find(|s| seeded_hash(seed, s) as usize & mask == 0)
        .expect("head key");
    let late_id = table.intern(&late);
    let head_id = table.intern(&head);
    assert_eq!(table.slot_ids.len(), cap);
    assert_mirror(&table);
    assert_eq!(table.get(&late), Some(late_id));
    assert_eq!(table.get(&head), Some(head_id));
    let head_slot = table
        .slot_ids
        .iter()
        .position(|&s| s == head_id.0 + 1)
        .expect("head slot");
    let lane = (head_slot + cap - tail_start) % cap;
    let word = AtomTable::load_word(&table.ctrl, tail_start).expect("word");
    let hits = match_byte(word, h2_tag(seeded_hash(seed, &head)));
    assert_ne!(hits & (0x80u64 << (lane * 8)), 0);
}

#[test]
fn swar_table_grows_past_five_hundred_atoms() {
    let mut table = AtomTable::new();
    let mut ids = Vec::new();
    for i in 0..600 {
        let text = format!("swar-{i}");
        let id = table.intern(&text);
        assert_eq!(table.resolve(id), text);
        assert_mirror(&table);
        ids.push((id, text));
    }
    assert!(table.slot_ids.len() >= 1024);
    assert_eq!(table.len(), 601);
    for (id, text) in &ids {
        assert_eq!(table.get(text), Some(*id));
        assert_eq!(table.intern(text), *id);
    }
    assert_eq!(table.get("swar-missing"), None);
}

#[test]
fn swar_probe_rejects_non_matches() {
    let mut table = AtomTable::with_capacity(4, 16);
    let mut ids = Vec::new();
    for i in 0..40 {
        ids.push(table.intern(&format!("neg-{i}")));
    }
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(table.get(&format!("neg-{i}")), Some(*id));
        assert_eq!(table.get(&format!("neg-{i}x")), None);
        assert_eq!(table.get(&format!("neg-{}", i + 1000)), None);
    }
    assert_eq!(table.get_bytes(b"neg-7"), Some(ids[7]));
    assert_eq!(table.get_bytes(&[0xff, 0xfe]), None);
    assert_eq!(table.resolve(AtomId(u32::MAX)), "");
}

#[test]
fn span_rejects_overflowing_index() {
    let table = AtomTable::new();
    assert_eq!(AtomTable::span(&table.offsets, usize::MAX), None);
    assert_eq!(AtomTable::span(&table.offsets, usize::MAX - 1), None);
    assert_eq!(AtomTable::span(&table.offsets, 0), Some((0, 0)));
}

#[test]
fn match_byte_flags_only_present_lanes() {
    assert_eq!(match_byte(0, 0), 0x8080_8080_8080_8080);
    assert_eq!(match_byte(0, 0x80), 0);
    assert_eq!(
        match_byte(u64::from_le_bytes([0x80; 8]), 0x80),
        0x8080_8080_8080_8080
    );
    let word = u64::from_le_bytes([0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
    let hits = match_byte(word, 0x33);
    assert_eq!(hits.trailing_zeros() >> 3, 2);
    assert_ne!(hits & (0x80u64 << 16), 0);
    assert_eq!(match_byte(word, 0), 0);
    assert_eq!(h2_tag(0), 0x80);
    assert_eq!(h2_tag(u32::MAX), 0xff);
}

#[test]
fn distinct_seeds_keep_case_parity() {
    let mut first = AtomTable::new();
    let mut second = AtomTable::new();
    let third = AtomTable::with_capacity(4, 16);
    assert_ne!(first.seed, second.seed);
    assert_ne!(first.seed, third.seed);
    assert_ne!(second.seed, third.seed);
    for value in ["div", "DIV", "Span", "font-family"] {
        let a = first.intern(value);
        let b = second.intern(value);
        assert_eq!(a, b);
        assert_eq!(first.resolve(a), value);
        assert_eq!(second.resolve(b), value);
        assert_eq!(first.get(value), Some(a));
        assert_eq!(second.get(value), Some(b));
        let lower = first.intern_ascii_lowercase(value);
        assert_eq!(second.intern_ascii_lowercase(value), lower);
        assert_eq!(first.get_ascii_lower(value), Some(lower));
        assert_eq!(second.get_ascii_lower(value), Some(lower));
    }
    assert_eq!(first.get("missing"), None);
    assert_eq!(second.get("missing"), None);
}

#[test]
fn hashless_table_reports_the_same_ci_hashes() {
    let mut hashed = AtomTable::new();
    let mut plain = AtomTable::new_without_ci_hashes();
    assert!(plain.ci_hashes().is_empty());
    for value in ["", "div", "FONT-family", "x"] {
        let a = hashed.intern(value);
        let b = plain.intern(value);
        assert_eq!(a, b);
        assert_eq!(plain.ci_hash(a), hashed.ci_hash(a));
        assert_eq!(plain.ci_hash(a), hash_ascii_lower_64(value));
    }
    assert_eq!(plain.ci_hash(AtomId(u32::MAX)), 0);
    assert_eq!(hashed.ci_hash(AtomId(u32::MAX)), 0);
    plain.release_lookup();
    assert_eq!(plain.ci_hash(AtomId(2)), hashed.ci_hash(AtomId(2)));
}

#[test]
fn release_lookup_releases_spare_capacity() {
    let mut table = AtomTable::new();
    for i in 0..500 {
        table.intern(&format!("cap-{i}"));
    }
    assert!(table.offsets.capacity() > table.offsets.len());
    assert!(table.ci_hashes.capacity() > table.ci_hashes.len());
    assert!(table.buf.capacity() > table.buf.len());
    table.release_lookup();
    assert_eq!(table.offsets.capacity(), table.offsets.len());
    assert_eq!(table.ci_hashes.capacity(), table.ci_hashes.len());
    assert_eq!(table.buf.capacity(), table.buf.len());
    assert_eq!(table.get("cap-7"), Some(AtomId(8)));
}

#[test]
fn release_lookup_keeps_gets_and_rebuilds_on_intern() {
    let mut table = AtomTable::new();
    let ids: Vec<AtomId> = (0..50).map(|i| table.intern(&format!("k{i}"))).collect();
    table.release_lookup();
    assert!(table.slot_ids.is_empty());
    assert!(table.ctrl.is_empty());
    assert_mirror(&table);
    assert_eq!(table.get("k7"), Some(ids[7]));
    assert_eq!(table.get("missing"), None);
    assert_eq!(table.intern("k7"), ids[7]);
    assert!(!table.slot_ids.is_empty());
    assert_mirror(&table);
    let fresh = table.intern("fresh");
    assert_eq!(table.resolve(fresh), "fresh");
    assert_eq!(table.get("fresh"), Some(fresh));
    assert_eq!(table.len(), 52);
    table.release_lookup();
    assert_eq!(table.intern_ascii_lowercase("FRESH"), fresh);
}
