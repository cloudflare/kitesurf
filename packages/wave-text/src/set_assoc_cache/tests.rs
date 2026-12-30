use super::SetAssocCache;

fn key(index: u64) -> u64 {
    ((index + 1) << 56) | (index + 1)
}

#[test]
fn hits_misses_and_tag_collisions() {
    let mut cache = SetAssocCache::new(8);
    let a = 0x0100_0000_0000_0000;
    let b = 0x0100_0000_0000_0100;
    let c = 0x0100_0000_0000_0200;
    cache.insert(a, 10u32);
    cache.insert(b, 20u32);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.get(a, |v| *v == 10), Some(10));
    assert_eq!(cache.get(b, |v| *v == 20), Some(20));
    assert_eq!(cache.get(c, |_| true), None);
    assert_eq!(cache.get(a, |_| false), None);
    assert_eq!(cache.len(), 2);
}

#[test]
fn enforces_entry_cap_and_zero_cap() {
    let mut cache = SetAssocCache::new(2);
    cache.insert(key(0), 0u32);
    cache.insert(key(1), 1u32);
    cache.insert(key(2), 2u32);
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.get(key(0), |_| true), None);
    assert!(cache.get(key(2), |_| true).is_some());
    let mut zero = SetAssocCache::<u32>::new(0);
    zero.insert(key(0), 1);
    assert_eq!(zero.len(), 0);
    assert_eq!(zero.get(key(0), |_| true), None);
}

#[test]
fn tree_plru_evicts_in_order_and_honours_hits() {
    let mut cache = SetAssocCache::new(8);
    for i in 0..8 {
        cache.insert(key(i), i as u32);
    }
    cache.insert(key(8), 8);
    assert_eq!(cache.get(key(0), |_| true), None);
    assert!(cache.get(key(8), |_| true).is_some());
    cache.insert(key(9), 9);
    assert_eq!(cache.get(key(4), |_| true), None);
    cache.insert(key(10), 10);
    assert_eq!(cache.get(key(2), |_| true), None);
    let mut cache = SetAssocCache::new(8);
    for i in 0..8 {
        cache.insert(key(i), i as u32);
    }
    assert!(cache.get(key(0), |_| true).is_some());
    cache.insert(key(8), 8);
    assert!(cache.get(key(0), |_| true).is_some());
    assert_eq!(cache.get(key(4), |_| true), None);
}

#[test]
fn lazy_groups_match_eager_allocation() {
    let mut lazy = SetAssocCache::new(64);
    let mut eager = SetAssocCache::new(64);
    eager.preallocate();
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut keys = Vec::new();
    for step in 0..2000 {
        let key = next() | 1;
        if step % 3 == 0 {
            keys.push(key);
            lazy.insert(key, key as u32);
            eager.insert(key, key as u32);
        } else {
            let probe = if keys.is_empty() {
                key
            } else {
                keys[next() as usize % keys.len()]
            };
            assert_eq!(lazy.get(probe, |_| true), eager.get(probe, |_| true));
        }
        assert_eq!(lazy.len(), eager.len());
    }
}

#[test]
fn clear_resets_tags_and_plru() {
    let mut cache = SetAssocCache::new(8);
    for i in 0..8 {
        cache.insert(key(i), i as u32);
    }
    cache.clear();
    assert_eq!(cache.len(), 0);
    for i in 0..8 {
        assert_eq!(cache.get(key(i), |_| true), None);
    }
    cache.insert(key(0), 7);
    assert_eq!(cache.get(key(0), |v| *v == 7), Some(7));
    assert_eq!(cache.len(), 1);
}
