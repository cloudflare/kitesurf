use super::{ChunkStore, ChunkedArena, ElementArena, CHUNK_TARGET_BYTES};

#[test]
fn first_chunk_starts_small_for_small_arenas() {
    let mut arena = ChunkedArena::<u32>::new();
    for value in 0..10 {
        let index = arena.alloc(value);
        assert_eq!(index, value);
    }
    assert_eq!(arena.chunk_count(), 1);
    assert!(arena.store.chunks[0].capacity() <= 32);
    assert!(arena.store.chunks[0].capacity() < ChunkedArena::<u32>::CHUNK_LEN);
    assert_eq!(arena.get(9), Some(&9));
}

#[test]
fn first_chunk_grows_to_full_and_transitions_across_chunks() {
    let mut arena = ChunkedArena::<u32>::new();
    let chunk_len = ChunkedArena::<u32>::CHUNK_LEN;
    let total = chunk_len * 2 + 5;
    for value in 0..total {
        let index = arena.alloc(value as u32);
        assert_eq!(index as usize, value);
    }
    assert_eq!(arena.chunk_count(), 3);
    assert_eq!(arena.store.chunks[0].len(), chunk_len);
    assert_eq!(arena.store.chunks[1].len(), chunk_len);
    assert_eq!(arena.store.chunks[2].len(), 5);
    assert_eq!(arena.store.chunks[1].capacity(), chunk_len);
    assert_eq!(arena.store.chunks[2].capacity(), chunk_len);
    for value in [0, chunk_len - 1, chunk_len, chunk_len * 2 - 1, total - 1] {
        assert_eq!(arena.get(value as u32), Some(&(value as u32)));
    }
}

#[test]
fn allocates_across_multiple_chunks() {
    let mut arena = ChunkedArena::<u32>::new();
    let chunk_len = ChunkedArena::<u32>::CHUNK_LEN;
    assert!(chunk_len.is_power_of_two());
    let total = chunk_len + 1;
    for value in 0..total {
        let index = arena.alloc(value as u32);
        assert_eq!(index as usize, value);
    }
    assert_eq!(arena.chunk_count(), 2);
    assert_eq!(arena.len(), total);
    assert_eq!(arena.live_count(), total);
    assert_eq!(arena.get(0), Some(&0));
    let last_index = chunk_len as u32;
    assert_eq!(arena.get(last_index), Some(&(chunk_len as u32)));
}

#[test]
fn free_list_reuses_slots_and_rejects_stale_indexes() {
    let mut arena = ChunkedArena::new();
    let first = arena.alloc(10_u32);
    let second = arena.alloc(20_u32);
    assert_eq!(arena.free(first), Some(10));
    assert_eq!(arena.free(first), None);
    assert_eq!(arena.get(first), None);
    assert_eq!(arena.live_count(), 1);
    let reused = arena.alloc(30_u32);
    assert_eq!(reused, first);
    assert_eq!(arena.get(reused), Some(&30));
    assert_eq!(arena.len(), 2);
    assert_eq!(arena.live_count(), 2);
    assert_eq!(arena.get(second), Some(&20));
    assert_eq!(arena.get(999), None);
    assert_eq!(arena.free(999), None);
}

#[test]
fn get_mut_updates_occupied_slot() {
    let mut arena = ChunkedArena::new();
    let index = arena.alloc(1_u32);
    if let Some(value) = arena.get_mut(index) {
        *value = 7;
    }
    assert_eq!(arena.get(index), Some(&7));
}

#[test]
fn clear_drops_values_and_chunks() {
    let mut arena = ChunkedArena::new();
    let index = arena.alloc(String::from("value"));
    assert_eq!(arena.get(index).map(String::as_str), Some("value"));
    arena.clear();
    assert_eq!(arena.len(), 0);
    assert_eq!(arena.live_count(), 0);
    assert_eq!(arena.chunk_count(), 0);
    assert!(arena.is_empty());
    assert_eq!(arena.get(index), None);
}

const _: () = {
    assert!(
        std::mem::size_of::<[u32; ChunkStore::<u32>::CHUNK_LEN]>()
            == ChunkStore::<u32>::CHUNK_LEN * std::mem::size_of::<u32>()
    );
    assert!(
        std::mem::size_of::<
            [style::data::ElementDataWrapper;
                ChunkStore::<style::data::ElementDataWrapper>::CHUNK_LEN],
        >() == ChunkStore::<style::data::ElementDataWrapper>::CHUNK_LEN
            * std::mem::size_of::<style::data::ElementDataWrapper>()
    );
    assert!(
        ChunkStore::<style::data::ElementDataWrapper>::CHUNK_LEN
            * std::mem::size_of::<style::data::ElementDataWrapper>()
            <= CHUNK_TARGET_BYTES
    );
};

#[test]
fn element_arena_allocates_and_frees() {
    let mut arena = ElementArena::<u32>::new();
    let first = arena.alloc(10);
    let second = arena.alloc(20);
    assert_eq!((first, second), (0, 1));
    assert_eq!(arena.get(first), Some(&10));
    assert_eq!(arena.len(), 2);
    assert_eq!(arena.free(first), Some(10));
    assert_eq!(arena.len(), 2);
    assert_eq!(arena.get(first), None);
    assert_eq!(arena.free(first), None);
    let reused = arena.alloc(30);
    assert_eq!(reused, first);
    assert_eq!(arena.get(reused), Some(&30));
    assert!(!arena.is_empty());
    assert_eq!(arena.live_count(), 2);
}

#[test]
fn element_arena_vacant_and_out_of_range_get_none() {
    let mut arena = ElementArena::<u32>::new();
    let index = arena.alloc(4);
    assert_eq!(arena.free(index), Some(4));
    assert_eq!(arena.get(index), None);
    assert_eq!(arena.get_mut(index), None);
    assert_eq!(arena.get(index + 1), None);
    assert_eq!(arena.get(u32::MAX), None);
    assert_eq!(arena.free(index + 1), None);
}

#[test]
fn element_arena_reuse_order_matches_chunked_arena() {
    let mut arena = ElementArena::<u32>::new();
    let mut reference = ChunkedArena::<u32>::new();
    let mut live = Vec::new();
    let mut state = 0x1234_5678u32;
    for step in 0..2000u32 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        if state % 3 == 0 && !live.is_empty() {
            let pick = (state >> 8) as usize % live.len();
            let index = live.swap_remove(pick);
            assert_eq!(arena.free(index), reference.free(index));
        } else {
            let index = arena.alloc(step);
            assert_eq!(index, reference.alloc(step));
            live.push(index);
        }
        for index in [live.first().copied().unwrap_or(0), step % 7] {
            assert_eq!(arena.get(index), reference.get(index));
        }
        assert_eq!(arena.live_count(), reference.live_count());
    }
}

#[test]
fn element_arena_free_releases_value() {
    use std::rc::Rc;
    let mut arena = ElementArena::<Option<Rc<u32>>>::new();
    let value = Rc::new(7);
    let index = arena.alloc(Some(Rc::clone(&value)));
    assert_eq!(Rc::strong_count(&value), 2);
    let freed = arena.free(index);
    assert_eq!(Rc::strong_count(&value), 2);
    drop(freed);
    assert_eq!(Rc::strong_count(&value), 1);
    assert_eq!(arena.get(index), None);
}
