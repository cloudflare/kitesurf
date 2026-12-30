use super::RangePool;

const CHUNK: usize = RangePool::<u32>::CHUNK_LEN;

fn push(pool: &mut RangePool<u32>, first: usize, len: usize) -> usize {
    let values: Vec<u32> = (first..first + len).map(|value| value as u32).collect();
    pool.push_run(values.into_iter())
}

#[test]
fn runs_of_any_length_come_back_whole_and_in_parts() {
    let mut pool = RangePool::default();
    let mut runs = Vec::new();
    let lengths = [
        3,
        0,
        CHUNK - 5,
        4,
        CHUNK,
        1,
        2 * CHUNK,
        2 * CHUNK + 7,
        5,
        0,
        CHUNK - 1,
    ];
    for (index, len) in lengths.into_iter().enumerate() {
        let first = index * 1_000_000;
        runs.push((push(&mut pool, first, len), first, len));
    }
    for &(start, first, len) in &runs {
        let run = pool.get(start..start + len).expect("a run");
        assert!(run
            .iter()
            .enumerate()
            .all(|(at, &value)| value as usize == first + at));
        for at in [0, len / 2, len.saturating_sub(1)] {
            let part = pool.get(start + at..start + len).expect("a part");
            assert_eq!(part, &run[at..]);
        }
    }
    let count: usize = lengths.iter().sum();
    assert_eq!(pool.iter().count(), count);
}

#[test]
fn truncate_returns_to_an_earlier_end() {
    for before in [0, 3, CHUNK, 2 * CHUNK + 7] {
        for after in [1, CHUNK, 3 * CHUNK] {
            let mut pool = RangePool::default();
            let start = push(&mut pool, 7, before);
            let end = pool.end();
            push(&mut pool, 0, after);
            pool.truncate(end);
            assert_eq!(pool.end(), end, "{before} {after}");
            assert_eq!(
                pool.get(start..start + before).unwrap_or_default().len(),
                before
            );
            let next = push(&mut pool, 9, 2);
            assert_eq!(pool.get(next..next + 2), Some(&[9, 10][..]));
        }
    }
}

#[test]
fn a_run_grows_in_place_until_something_follows_it() {
    let mut pool = RangePool::default();
    push(&mut pool, 0, CHUNK - 2);
    let mut start = pool.end();
    let mut moves = 0;
    for len in 0..2 * CHUNK + 3 {
        let next = pool.grow_run(start..start + len, len as u32);
        moves += usize::from(next != start);
        start = next;
    }
    assert_eq!(moves, 1);
    let run = pool.get(start..start + 2 * CHUNK + 3).expect("a run");
    assert!(run
        .iter()
        .enumerate()
        .all(|(at, &value)| value as usize == at));
    let other = push(&mut pool, 5, 1);
    let moved = pool.grow_run(start..start + 1, 8);
    assert_eq!(pool.get(moved..moved + 2), Some(&[0, 8][..]));
    assert_eq!(pool.get(other..other + 1), Some(&[5][..]));
}

#[test]
fn a_position_after_the_end_has_no_values() {
    let mut pool = RangePool::<u32>::default();
    assert_eq!(pool.get(0..1), None);
    push(&mut pool, 0, 4);
    assert_eq!(pool.get(2..5), None);
    assert_eq!(pool.get(CHUNK..CHUNK + 1), None);
}
