use super::*;

#[test]
fn pushes_and_gets_across_chunks() {
    let mut items = Chunked::new();
    for value in 0..1_000 {
        items.push(value);
    }
    assert_eq!(items.len(), 1_000);
    for (index, expected) in [(0, 0), (255, 255), (256, 256), (511, 511), (999, 999)] {
        assert_eq!(items.get(index), Some(&expected));
    }
    assert_eq!(items.get(1_000), None);
}

#[test]
fn iterates_in_push_order() {
    let mut items = Chunked::new();
    for value in 0..1_000 {
        items.push(value);
    }
    assert!(items.iter().copied().eq(0..1_000));
    assert!(items.iter_mut().map(|value| *value).eq(0..1_000));
}

#[test]
fn full_chunks_never_move() {
    let mut items = Chunked::new();
    for value in 0..CHUNK {
        items.push(value);
    }
    let first: Vec<*const usize> = items.iter().map(std::ptr::from_ref).collect();
    for value in CHUNK..1_000 {
        items.push(value);
    }
    let after: Vec<*const usize> = items.iter().take(CHUNK).map(std::ptr::from_ref).collect();
    assert_eq!(first, after);
}

#[test]
fn small_lists_do_not_reserve_a_full_chunk() {
    let mut items = Chunked::new();
    for value in 0..5 {
        items.push(value);
    }
    let first = items.chunks.first().expect("first chunk");
    assert!(first.capacity() < CHUNK, "capacity {}", first.capacity());
}
