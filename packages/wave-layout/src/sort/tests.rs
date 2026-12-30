use super::*;

#[test]
fn keeps_stability_and_tie_breaks() {
    let mut items = vec![(2u32, 1u32, 'a'), (1, 2, 'b'), (2, 1, 'c'), (1, 1, 'd')];
    sort_keyed(&mut items, &mut |item| (item.0 as usize, item.1 as usize));
    let order: Vec<char> = items.iter().map(|item| item.2).collect();
    assert_eq!(order, vec!['d', 'b', 'a', 'c']);
}

#[test]
fn handles_edge_sizes_and_duplicates() {
    let mut empty: Vec<u32> = Vec::new();
    sort_keyed(&mut empty, &mut |value| (*value as usize, 0));
    assert!(empty.is_empty());
    let mut one = vec![7u32];
    sort_keyed(&mut one, &mut |value| (*value as usize, 0));
    assert_eq!(one, vec![7]);
    let mut sorted = vec![1u32, 2, 3, 4];
    sort_keyed(&mut sorted, &mut |value| (*value as usize, 0));
    assert_eq!(sorted, vec![1, 2, 3, 4]);
    let mut reverse = vec![4u32, 3, 2, 1];
    sort_keyed(&mut reverse, &mut |value| (*value as usize, 0));
    assert_eq!(reverse, vec![1, 2, 3, 4]);
    let mut duplicates = vec![3u32, 1, 3, 1, 3];
    sort_keyed(&mut duplicates, &mut |value| (*value as usize, 0));
    assert_eq!(duplicates, vec![1, 1, 3, 3, 3]);
}

#[test]
fn f32_keys_match_total_cmp() {
    let values = [
        f32::NAN,
        1.0,
        -0.0,
        0.0,
        f32::NEG_INFINITY,
        f32::INFINITY,
        -2.5,
        2.5,
    ];
    let mut by_key = values.to_vec();
    sort_keyed(&mut by_key, &mut |value| (ordered_f32(*value), 0));
    let mut expected = values.to_vec();
    expected.sort_by(|a, b| a.total_cmp(b));
    assert_eq!(by_key.len(), expected.len());
    for (got, want) in by_key.iter().zip(&expected) {
        assert_eq!(ordered_f32(*got), ordered_f32(*want));
    }
}

#[test]
fn signed_and_reverse_keys_order_as_documented() {
    assert!(ordered_i32(i32::MIN) < ordered_i32(-1));
    assert!(ordered_i32(-1) < ordered_i32(0));
    assert!(ordered_i32(0) < ordered_i32(i32::MAX));
    let mut ranks = vec![1u32, 3, 2];
    sort_keyed(&mut ranks, &mut |rank| (reverse_u32(*rank), 0));
    assert_eq!(ranks, vec![3, 2, 1]);
}
