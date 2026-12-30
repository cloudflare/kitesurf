// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::mem::size_of;

use super::*;

fn box_id(index: u32) -> BoxId {
    BoxId::from_index(index).expect("box id")
}

fn fragment(index: u32) -> FragmentId {
    FragmentId::from_index(index).expect("fragment id")
}

fn entry(constraint_hash: u64, id: u32) -> LayoutCacheEntry {
    LayoutCacheEntry {
        constraint_hash,
        width: 9.0,
        prev_frag_id: Some(fragment(id)),
        ..LayoutCacheEntry::default()
    }
}

fn finish(cache: &mut LayoutCache, copies: &[(u32, u32)]) {
    cache.finish_pass(|id| {
        let copy = copies.iter().find(|(from, _)| fragment(*from) == id);
        copy.map(|(_, to)| fragment(*to))
    });
}

/// A cache after a pass that laid out each of the boxes, for the hash and with the fragment that
/// come after its index.
fn cache_of(layouts: &[(u32, u64, u32)]) -> LayoutCache {
    let mut cache = LayoutCache::new();
    cache.begin_pass();
    for &(index, hash, id) in layouts {
        cache.insert(box_id(index), entry(hash, id));
    }
    finish(&mut cache, &[]);
    cache
}

fn found(cache: &LayoutCache, index: u32, hash: u64) -> Option<FragmentId> {
    cache.lookup(box_id(index), hash)?.prev_frag_id
}

fn chunks(table: &LayoutTable) -> usize {
    table.chunk_count()
}

#[test]
fn a_page_of_any_size_keeps_a_small_layout_for_each_box() {
    assert_eq!(size_of::<LayoutCacheEntry>(), 24);
    assert_eq!(
        size_of::<crate::fragment::chunked_map::Chunk<LayoutCacheEntry>>(),
        56
    );
    let count = 300_000;
    let layouts: Vec<_> = (0..count).map(|index| (index, 7, index)).collect();
    let cache = cache_of(&layouts);
    assert_eq!(cache.len(), count as usize);
    assert_eq!(found(&cache, count - 1, 7), Some(fragment(count - 1)));
    let bytes = cache.last.heap_bytes();
    assert!(bytes <= 25 * count as usize, "{bytes} bytes");
    assert_eq!(cache.laid_out.capacity(), 0);
}

#[test]
fn boxes_without_a_layout_take_almost_no_memory() {
    let count = 100_000;
    let layouts: Vec<_> = (0..count).map(|index| (index * 3, 7, index)).collect();
    let cache = cache_of(&layouts);
    assert_eq!(cache.len(), count as usize);
    let bytes = cache.last.heap_bytes();
    assert!(bytes <= 27 * count as usize, "{bytes} bytes");
}

#[test]
fn a_layout_is_found_for_its_own_box_and_constraints_until_it_is_dropped() {
    let mut cache = cache_of(&[(1, 7, 3), (2, 7, 4)]);
    assert_eq!(found(&cache, 1, 7), Some(fragment(3)));
    assert_eq!(found(&cache, 1, 8), None);
    assert_eq!(found(&cache, 3, 7), None);
    assert_eq!(found(&cache, 9000, 7), None);
    assert_eq!(cache.last_fragment(box_id(2)), Some(fragment(4)));
    cache.invalidate_box(box_id(1));
    cache.invalidate_box(box_id(9000));
    assert_eq!(found(&cache, 1, 7), None);
    assert_eq!(cache.len(), 1);
    cache.clear();
    assert!(cache.is_empty());
}

#[test]
fn a_pass_reads_the_layouts_of_the_last_one_and_ends_with_its_own() {
    let mut cache = cache_of(&[(1, 7, 3), (2, 7, 4), (3, 7, 5)]);
    cache.begin_pass();
    cache.insert(box_id(1), entry(8, 0));
    assert_eq!(found(&cache, 1, 8), None, "its fragment is in the new tree");
    assert_eq!(found(&cache, 1, 7), None, "laid out again in this pass");
    assert_eq!(found(&cache, 2, 7), Some(fragment(4)));
    finish(&mut cache, &[(4, 1)]);
    assert_eq!(found(&cache, 1, 8), Some(fragment(0)), "laid out");
    assert_eq!(found(&cache, 1, 7), None, "replaced");
    assert_eq!(found(&cache, 2, 7), Some(fragment(1)), "copied");
    assert_eq!(found(&cache, 3, 7), None, "neither");
    assert_eq!(cache.len(), 2);
}

#[test]
fn a_layout_that_is_taken_back_leaves_the_last_one_in_place() {
    let mut cache = cache_of(&[(1, 7, 3), (2, 7, 4)]);
    cache.begin_pass();
    cache.insert(box_id(2), entry(8, 0));
    let mark = cache.mark();
    cache.insert(box_id(1), entry(8, 1));
    cache.insert(box_id(5), entry(8, 2));
    cache.take_back(mark);
    assert_eq!(found(&cache, 1, 7), Some(fragment(3)));
    finish(&mut cache, &[(3, 1)]);
    assert_eq!(found(&cache, 1, 8), None, "fragment 1 is a copy of 3 now");
    assert_eq!(found(&cache, 1, 7), Some(fragment(1)));
    assert_eq!(found(&cache, 2, 8), Some(fragment(0)));
    assert_eq!(found(&cache, 5, 8), None);
}

#[test]
fn a_pass_that_did_not_end_leaves_nothing() {
    let mut cache = cache_of(&[(1, 7, 3)]);
    cache.begin_pass();
    cache.insert(box_id(2), entry(7, 0));
    cache.begin_pass();
    assert_eq!((found(&cache, 1, 7), found(&cache, 2, 7)), (None, None));
    finish(&mut cache, &[]);
    assert!(cache.is_empty());
    cache.begin_pass();
    cache.clear();
    cache.insert(box_id(2), entry(7, 0));
    cache.begin_pass();
    finish(&mut cache, &[]);
    assert!(cache.is_empty(), "clearing it does not end the pass");
}

#[test]
fn layouts_follow_their_boxes_to_new_ids() {
    let far = 3 * 256;
    let mut cache = cache_of(&[(0, 7, 0), (1, 8, 1), (2, 9, 2), (far, 5, 3)]);
    cache.keep_boxes(|id| match id.index() {
        0 => Some(box_id(2)),
        1 => None,
        index => Some(box_id(index + 1)),
    });
    assert_eq!(cache.len(), 3);
    assert_eq!(found(&cache, 2, 7), Some(fragment(0)));
    assert_eq!(found(&cache, 3, 9), Some(fragment(2)));
    assert_eq!(found(&cache, far + 1, 5), Some(fragment(3)));
    assert_eq!(found(&cache, 1, 8), None);
}

#[test]
fn layouts_of_freed_fragments_go() {
    let mut cache = cache_of(&[(1, 7, 3), (2, 7, 4)]);
    cache.forget_fragments(&FxHashSet::from_iter([fragment(3), fragment(9)]));
    assert_eq!(found(&cache, 1, 7), None);
    assert_eq!(found(&cache, 2, 7), Some(fragment(4)));
}

#[test]
fn layouts_made_without_a_pass_give_their_table_back() {
    let mut cache = LayoutCache::new();
    cache.begin_pass();
    cache.insert(box_id(1), entry(7, 3));
    cache.keep_new_layouts();
    assert_eq!(chunks(&cache.current), 0);
    assert_eq!(found(&cache, 1, 7), Some(fragment(3)));
}

#[test]
fn a_pass_starts_without_the_layouts_of_an_attempt_that_gave_up() {
    let mut cache = cache_of(&[(1, 7, 3), (2, 7, 4)]);
    cache.insert(box_id(1), entry(9, 5));
    cache.begin_pass();
    assert_eq!(found(&cache, 1, 7), Some(fragment(3)));
    finish(&mut cache, &[(3, 0), (4, 1)]);
    assert_eq!(found(&cache, 1, 9), None);
    assert_eq!(found(&cache, 1, 7), Some(fragment(0)));
    assert_eq!(found(&cache, 2, 7), Some(fragment(1)));
}

#[test]
fn only_boxes_with_a_layout_take_memory() {
    let far = 100 * 256;
    let mut cache = cache_of(&[(1, 7, 3), (far, 7, 4)]);
    assert_eq!(chunks(&cache.last), 2, "none for the boxes between them");
    cache.begin_pass();
    cache.insert(box_id(1), entry(8, 0));
    assert_eq!(chunks(&cache.current), 1);
    finish(&mut cache, &[]);
    assert_eq!(chunks(&cache.last), 1, "the far box has no layout any more");
    assert_eq!(chunks(&cache.current), 0);
    for hash in 0..1000 {
        cache.begin_pass();
        cache.insert(box_id(1), entry(hash, 0));
        finish(&mut cache, &[]);
        assert_eq!((cache.len(), chunks(&cache.last)), (1, 1));
    }
}
