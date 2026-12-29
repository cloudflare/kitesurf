fn stable_oracle(input: &[i32]) -> Vec<i32> {
    let mut pairs: Vec<(i32, usize)> = input
        .iter()
        .copied()
        .enumerate()
        .map(|(index, value)| (value, index))
        .collect();
    pairs.into_iter().map(|(value, _)| value).collect()
}

    let oracle = stable_oracle(input);
    assert_eq!(
        expected.0, oracle,
        "{label}: reference disagrees with std stable sort"
    );
    assert_eq!(
        actual.0, oracle,
        "{label}: machine output disagrees with std stable sort"
    );
