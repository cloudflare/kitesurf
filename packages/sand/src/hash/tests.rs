use super::*;

#[test]
fn payload_counts_lengths_and_text_but_not_enum_tags() {
    #[derive(Hash)]
    #[allow(dead_code)]
    enum Tag {
        A,
        B,
        C,
    }
    let payload = |value: &dyn Fn(&mut KeyedHasher)| {
        let mut hasher = KeyedHasher::default();
        value(&mut hasher);
        hasher.payload()
    };
    assert_eq!(payload(&|h| Tag::C.hash(h)), 0);
    assert_eq!(payload(&|h| 7u32.hash(h)), 0);
    assert_eq!(payload(&|h| "abcd".hash(h)), 4);
    assert_eq!(payload(&|h| [1u32, 2, 3][..].hash(h)), 3 * 32 + 12);
}

#[test]
fn texts_of_different_length_do_not_share_a_hash() {
    for (short, long) in [
        ("bccccccc", "bcccccccc"),
        ("bccc", "bcccc"),
        ("xy\u{1}", "xy"),
    ] {
        assert_ne!(
            hash_text(short.as_bytes(), SEED),
            hash_text(long.as_bytes(), SEED),
            "{short:?} and {long:?} collide under every key"
        );
    }
}
use crate::atom::seeded_hash;
use crate::computed::hash_item;
use std::collections::HashSet;
use std::hash::Hash;

/// Table seeds are mixed; a zero half, as in a small number, would cancel input bytes.
const SEED: u64 = 0x243f_6a88_85a3_08d3;

fn crafted_strings(custom_prop: bool, count: u64) -> Vec<String> {
    const SEED1: u64 = 0x243f_6a88_85a3_08d3;
    const PREVENT_ZERO: u64 = 0xa409_3822_299f_31d0;
    const ALPHA: &[u8; 64] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-";
    fn mix(x: u64, y: u64) -> u64 {
        let full = u128::from(x).wrapping_mul(u128::from(y));
        (full as u64) ^ ((full >> 64) as u64)
    }
    let ok = |word: u64| word.to_le_bytes().iter().all(|byte| ALPHA.contains(byte));
    let y0 = *b"aaaaaaaa";
    let (x0, x2) = (0u64..)
        .find_map(|i| {
            let b0 = ALPHA[(i & 63) as usize];
            let b1 = ALPHA[((i >> 6) & 63) as usize];
            let b2 = ALPHA[((i >> 12) & 63) as usize];
            let b3 = ALPHA[((i >> 18) & 63) as usize];
            let b4 = ALPHA[((i >> 24) & 63) as usize];
            let x0 = if custom_prop {
                [b'-', b'-', b0, b1, b2, b3, b4, b'a']
            } else {
                [b'a', b0, b1, b2, b3, b4, b'a', b'a']
            };
            let t0 = mix(
                SEED1 ^ u64::from_le_bytes(x0),
                PREVENT_ZERO ^ u64::from_le_bytes(y0),
            );
            ok(t0).then(|| (x0, t0.to_le_bytes()))
        })
        .expect("crafted prefix");
    (0..count)
        .map(|n| {
            let mut bytes = [b'a'; 64];
            bytes[0..8].copy_from_slice(&x0);
            bytes[32..40].copy_from_slice(&x2);
            for (k, slot) in bytes[40..48].iter_mut().enumerate() {
                *slot = ALPHA[((n >> (k * 6)) & 63) as usize];
            }
            String::from_utf8(bytes.to_vec()).expect("ascii")
        })
        .collect()
}

#[test]
fn crafted_keys_spread_across_hashes() {
    for custom_prop in [false, true] {
        let strings = crafted_strings(custom_prop, 512);
        let atom_slots: HashSet<u32> = strings
            .iter()
            .map(|text| seeded_hash(0x9e37_79b9_7f4a_7c15, text) & 1023)
            .collect();
        assert!(atom_slots.len() > 256, "atom slots: {}", atom_slots.len());
        let item_hashes: HashSet<u32> = strings
            .iter()
            .map(|text| {
                let list = vec![text.clone()];
                hash_item(&list)
            })
            .collect();
        assert!(
            item_hashes.len() > 256,
            "item hashes: {}",
            item_hashes.len()
        );
    }
}

#[test]
fn different_keys_hash_same_text_differently() {
    let text = b"page-controlled text";
    assert_ne!(
        hash_text_state(text, 0, [0x1111_1111, 0x2222_2222]),
        hash_text_state(text, 0, [0x3333_3333, 0x4444_4444])
    );
}

#[test]
fn single_byte_changes_hash_at_every_position() {
    let base: Vec<u8> = (0..48u8)
        .map(|i| i.wrapping_mul(37).wrapping_add(11))
        .collect();
    for len in 0..=48 {
        let original = &base[..len];
        let original_hash = hash_text(original, SEED);
        for (pos, &byte) in original.iter().enumerate() {
            let mut changed = original.to_vec();
            *changed.get_mut(pos).expect("position in range") = byte ^ 0x40;
            assert_ne!(
                hash_text(&changed, SEED),
                original_hash,
                "len {len} pos {pos}"
            );
        }
    }
}

#[test]
fn short_names_fill_the_low_bits() {
    let mut slots = std::collections::HashSet::new();
    let letters = b"abcdefghijklmnop";
    for first in letters {
        for second in letters {
            for third in letters {
                slots.insert(hash_text(&[*first, *second, *third], SEED) & 4095);
            }
        }
    }
    // 4096 random picks out of 4096 slots leave about 63% of them used.
    assert!(slots.len() > 2300, "{} slots", slots.len());
}

#[test]
fn split_text_hashes_differently() {
    #[derive(Hash)]
    struct Pair(String, String);
    let mut first = KeyedHasher::default();
    Pair("ab".to_owned(), "c".to_owned()).hash(&mut first);
    let mut second = KeyedHasher::default();
    Pair("a".to_owned(), "bc".to_owned()).hash(&mut second);
    assert_ne!(first.finish(), second.finish());
}

#[test]
fn set_hash_key_rejects_after_default_use() {
    let _ = KeyedHasher::default();
    assert!(!set_hash_key([0x5555_5555, 0x6666_6666]));
}

#[test]
fn equal_text_and_lookup_forms_agree() {
    assert_eq!(hash_text(b"same", SEED), hash_text(b"same", SEED));
    let mut owned = KeyedHasher::default();
    "lookup".to_owned().hash(&mut owned);
    let mut borrowed = KeyedHasher::default();
    "lookup".hash(&mut borrowed);
    assert_eq!(owned.finish(), borrowed.finish());
    let mut map: TextMap<String, u32> = TextMap::default();
    map.insert("lookup".to_owned(), 7);
    assert_eq!(map.get("lookup"), Some(&7));
}
