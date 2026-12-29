use super::*;

fn build_ranges(keys: &[&str]) -> (AtomTable, BucketRanges, Vec<u32>) {
    let mut atoms = AtomTable::new();
    let mut entries = Vec::with_capacity(keys.len());
    let mut rules = Vec::with_capacity(keys.len());
    for (i, &key) in keys.iter().enumerate() {
        let start = rules.len() as u32;
        rules.push(i as u32 + 1);
        entries.push(BucketEntry {
            hash: seeded_hash(0, key),
            atom: atoms.intern(key),
            start,
        });
    }
    let end = rules.len() as u32;
    (atoms, BucketRanges::new(entries, end, 0), rules)
}

fn keys_with_low_bits(count: usize, bits: usize, want: usize) -> Vec<String> {
    let mask = (1usize << bits) - 1;
    let mut keys = Vec::new();
    let mut i = 0usize;
    while keys.len() < count {
        let key = format!("wrap{i}");
        if seeded_hash(0, &key) as usize & mask == want {
            keys.push(key);
        }
        i += 1;
    }
    keys
}

#[test]
fn empty_table_misses() {
    let atoms = AtomTable::new();
    let ranges = BucketRanges::new(Vec::new(), 0, 0);
    assert!(ranges.is_empty());
    assert!(ranges.ctrl.is_empty());
    assert!(ranges.lookup(&atoms, "missing", &[]).is_empty());
}

#[test]
fn single_entry_lookup_and_miss() {
    let (atoms, ranges, rules) = build_ranges(&["alpha"]);
    assert_eq!(ranges.lookup(&atoms, "alpha", &rules), &[1]);
    assert!(ranges.lookup(&atoms, "beta", &rules).is_empty());
}

#[test]
fn probe_wraps_across_group_boundary() {
    let keys = keys_with_low_bits(2, 3, 7);
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let (atoms, ranges, rules) = build_ranges(&refs);
    assert_eq!(ranges.slots.len(), 8);
    assert_eq!(&ranges.ctrl[8..16], &ranges.ctrl[0..8]);
    for (i, key) in keys.iter().enumerate() {
        assert_eq!(ranges.lookup(&atoms, key, &rules), &[i as u32 + 1]);
    }
    assert!(ranges.lookup(&atoms, "not-present", &rules).is_empty());
}

#[test]
fn many_entries_and_missing_keys() {
    let keys: Vec<String> = (0..100).map(|i| format!("cls{i}")).collect();
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let (atoms, ranges, rules) = build_ranges(&refs);
    assert!(ranges.slots.len() >= 128);
    for (i, key) in keys.iter().enumerate() {
        assert_eq!(ranges.lookup(&atoms, key, &rules), &[i as u32 + 1]);
    }
    for i in 0..100 {
        let missing = format!("absent{i}");
        assert!(ranges.lookup(&atoms, &missing, &rules).is_empty());
    }
}

#[test]
fn h2_collision_misses() {
    let (atoms, ranges, rules) = build_ranges(&["target"]);
    let target_h2 = hash_str("target") >> 25;
    let mut i = 0usize;
    let collision = loop {
        let candidate = format!("other{i}");
        if hash_str(&candidate) >> 25 == target_h2 {
            break candidate;
        }
        i += 1;
    };
    assert_ne!(collision, "target");
    assert!(ranges.lookup(&atoms, &collision, &rules).is_empty());
    assert_eq!(ranges.lookup(&atoms, "target", &rules), &[1]);
}
