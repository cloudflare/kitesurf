// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Differential tests proving `PowerSortMachine` matches `power_sort_values`
//! comparison-for-comparison.

use alloc::{format, vec};
use alloc::vec::Vec;

use super::{MAX_RETAINED_TEMP, PowerSortMachine};
use crate::builtins::sort::power_sort_values;
use crate::value::Value;

fn to_values(input: &[i32]) -> Vec<Value> {
    input.iter().map(|&v| Value::from_i32(v)).collect()
}

fn to_ints(values: &[Value]) -> Vec<i32> {
    values.iter().map(|v| v.as_i32().unwrap()).collect()
}

fn run_reference(input: &[i32]) -> (Vec<i32>, Vec<(i32, i32)>) {
    let mut values = to_values(input);
    let mut calls = Vec::new();
    power_sort_values(&mut values, |left, right| {
        let l = left.as_i32().unwrap();
        let r = right.as_i32().unwrap();
        calls.push((l, r));
        Ok(l.cmp(&r))
    })
    .unwrap();
    (to_ints(&values), calls)
}

fn run_machine(machine: &mut PowerSortMachine, input: &[i32]) -> (Vec<i32>, Vec<(i32, i32)>) {
    let mut calls = Vec::new();
    let Some((first_left, first_right)) = machine.start(to_values(input)) else {
        assert!(machine.is_done());
        return (to_ints(&machine.take_values()), calls);
    };
    let mut pair = [first_left, first_right];
    loop {
        let l = pair[0].as_i32().unwrap();
        let r = pair[1].as_i32().unwrap();
        calls.push((l, r));
        if !machine.step_into(l < r, &mut pair) {
            break;
        }
    }
    assert!(machine.is_done());
    (to_ints(&machine.take_values()), calls)
}

fn stable_oracle(input: &[i32]) -> Vec<i32> {
    let mut pairs: Vec<(i32, usize)> = input
        .iter()
        .copied()
        .enumerate()
        .map(|(index, value)| (value, index))
        .collect();
    pairs.sort_by_key(|left| left.0);
    pairs.into_iter().map(|(value, _)| value).collect()
}

fn assert_matches(machine: &mut PowerSortMachine, label: &str, input: &[i32]) {
    let oracle = stable_oracle(input);
    let expected = run_reference(input);
    let actual = run_machine(machine, input);
    assert_eq!(
        expected.0, oracle,
        "{label}: reference disagrees with std stable sort"
    );
    assert_eq!(
        actual.0, oracle,
        "{label}: machine output disagrees with std stable sort"
    );
    assert_eq!(actual.0, expected.0, "{label}: sorted output mismatch");
    assert_eq!(actual.1, expected.1, "{label}: comparison order mismatch");
}

#[test]
fn machine_matches_power_sort_comparison_order_and_output() {
    let mut machine = PowerSortMachine::new();
    for len in 0..=64usize {
        let data: Vec<i32> = (0..len)
            .map(|i| ((i * 37 + 13) % len.max(1)) as i32)
            .collect();
        assert_matches(&mut machine, &format!("len={len}"), &data);
    }
    let asc: Vec<i32> = (0..120).collect();
    let desc: Vec<i32> = (0..120).rev().collect();
    let equal = vec![7i32; 120];
    let alt: Vec<i32> = (0..120).map(|i| i & 1).collect();
    let saw: Vec<i32> = (0..150).map(|i| i % 19).collect();
    assert_matches(&mut machine, "ascending", &asc);
    assert_matches(&mut machine, "descending", &desc);
    assert_matches(&mut machine, "equal", &equal);
    assert_matches(&mut machine, "alternating", &alt);
    assert_matches(&mut machine, "sawtooth", &saw);

    let mut disjoint_ab: Vec<i32> = (0..60).collect();
    disjoint_ab.extend(100..180);
    let mut disjoint_ba: Vec<i32> = (100..180).collect();
    disjoint_ba.extend(0..60);
    let mut merge_high_case: Vec<i32> = (0..120).collect();
    merge_high_case.extend(50..90);
    let mut gallop_blocks = Vec::new();
    for block in 0..4 {
        let base = block * 25;
        gallop_blocks.extend(base..base + 25);
        gallop_blocks.extend(100 + base..125 + base);
    }
    let bench_1000: Vec<i32> = (0..1000).map(|j| (j * 7919) % 1000).collect();
    assert_matches(&mut machine, "disjoint_ab", &disjoint_ab);
    assert_matches(&mut machine, "disjoint_ba", &disjoint_ba);
    assert_matches(&mut machine, "merge_high_case", &merge_high_case);
    assert_matches(&mut machine, "gallop_blocks", &gallop_blocks);
    assert_matches(&mut machine, "bench_1000", &bench_1000);
}

#[test]
fn machine_reuses_small_temp_and_releases_large_temp() {
    let mut machine = PowerSortMachine::new();
    let small: Vec<i32> = (0..1000).map(|j| (j * 7919) % 1000).collect();
    assert_matches(&mut machine, "small_1000", &small);
    machine.release_buffers();
    assert!(machine.temp.capacity() > 0 && machine.temp.capacity() <= MAX_RETAINED_TEMP);

    let large: Vec<i32> = (0..2000).map(|j| (j * 7919) % 2000).collect();
    assert_matches(&mut machine, "large_2000", &large);
    machine.release_buffers();
    assert_eq!(machine.temp.capacity(), 0);
    assert_eq!(machine.values.capacity(), 0);

    let tiny = [4, 2, 5, 1, 3];
    assert_matches(&mut machine, "tiny_after_release", &tiny);
    assert_eq!(machine.temp.capacity(), 0);
}
