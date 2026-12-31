// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::collections::{BTreeSet, HashMap};
use alloc::{format, vec};
use alloc::string::String;
use alloc::vec::Vec;

const SPECIALS: [u32; 5] = [0x17F, 0x212A, 0x1E9E, 0x131, 0x130];
const BLOCK_MARGIN: u32 = 100_000;

fn reference_flags(unicode: bool, unicode_sets: bool, no_opt: bool) -> regress::Flags {
    regress::Flags {
        icase: true,
        dot_all: true,
        no_opt,
        unicode,
        unicode_sets,
        ..Default::default()
    }
}

fn is_scalar(codepoint: u32) -> bool {
    char::from_u32(codepoint).is_some()
}

fn all_letters() -> Vec<u32> {
    let mut letters = BTreeSet::new();
    for codepoint in 0..=0x10FFFFu32 {
        let Some(ch) = char::from_u32(codepoint) else {
            continue;
        };
        let differs = ch.to_lowercase().any(|lower| lower != ch)
            || ch.to_uppercase().any(|upper| upper != ch);
        if differs {
            letters.insert(codepoint);
        }
    }
    letters.extend(SPECIALS);
    letters.into_iter().collect()
}

fn candidates(all_letters: &[u32]) -> Vec<u32> {
    let mut set: BTreeSet<u32> = (0..128).collect();
    for &letter in all_letters {
        set.insert(letter);
        if letter > 0 && is_scalar(letter - 1) {
            set.insert(letter - 1);
        }
        if letter < 0x10FFFF && is_scalar(letter + 1) {
            set.insert(letter + 1);
        }
    }
    set.into_iter().collect()
}

fn find(parent: &mut [usize], mut index: usize) -> usize {
    while parent[index] != index {
        parent[index] = parent[parent[index]];
        index = parent[index];
    }
    index
}

fn union(parent: &mut [usize], left: usize, right: usize) {
    let left = find(parent, left);
    let right = find(parent, right);
    if left != right {
        parent[right] = left;
    }
}

fn join<K: std::hash::Hash + Eq>(
    parent: &mut [usize],
    seen: &mut HashMap<K, usize>,
    key: K,
    index: usize,
) {
    if let Some(&first) = seen.get(&key) {
        union(parent, first, index);
    } else {
        seen.insert(key, index);
    }
}

fn reference_groups(candidates: &[u32]) -> Vec<Vec<usize>> {
    let mut parent: Vec<usize> = (0..candidates.len()).collect();
    let mut lower_full = HashMap::new();
    let mut upper_full = HashMap::new();
    let mut lower_first = HashMap::new();
    let mut upper_first = HashMap::new();
    for (index, &codepoint) in candidates.iter().enumerate() {
        let ch = char::from_u32(codepoint).expect("scalar");
        let lower: String = ch.to_lowercase().collect();
        let upper: String = ch.to_uppercase().collect();
        let lower_head = lower.chars().next().expect("lowercase");
        let upper_head = upper.chars().next().expect("uppercase");
        join(&mut parent, &mut lower_full, lower.clone(), index);
        join(&mut parent, &mut upper_full, upper.clone(), index);
        join(&mut parent, &mut lower_first, lower_head, index);
        join(&mut parent, &mut upper_first, upper_head, index);
    }
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for index in 0..candidates.len() {
        let root = find(&mut parent, index);
        groups.entry(root).or_default().push(index);
    }
    let mut groups: Vec<Vec<usize>> = groups.into_values().collect();
    groups.sort_by_key(|group| group[0]);
    groups
}

fn pair_text(
    candidates: &[u32],
    groups: &[Vec<usize>],
) -> (String, HashMap<usize, (usize, usize)>) {
    let mut text = String::new();
    let mut pairs = HashMap::new();
    for group in groups {
        for &left in group {
            for &right in group {
                let start = text.len();
                text.push(char::from_u32(candidates[left]).expect("scalar"));
                text.push(char::from_u32(candidates[right]).expect("scalar"));
                text.push('\n');
                pairs.insert(start, (left, right));
            }
        }
    }
    (text, pairs)
}

fn equals_maps(
    candidates: &[u32],
    groups: &[Vec<usize>],
    flags: &[regress::Flags],
) -> Vec<Vec<Vec<usize>>> {
    let (text, pairs) = pair_text(candidates, groups);
    let mut maps = Vec::with_capacity(flags.len());
    for &flag in flags {
        let regex = regress::Regex::with_flags("(.)\\1", flag).expect("reference");
        let mut equals = vec![Vec::new(); candidates.len()];
        for found in regex.find_iter(&text) {
            if let Some(&(left, right)) = pairs.get(&found.range.start) {
                equals[left].push(right);
            }
        }
        for list in &mut equals {
            list.sort_unstable();
            list.dedup();
        }
        maps.push(equals);
    }
    maps
}

fn expected_range(candidates: &[u32], equals: &[Vec<usize>], lo: u32, hi: u32) -> Vec<usize> {
    let start = candidates.partition_point(|&codepoint| codepoint < lo);
    let end = candidates.partition_point(|&codepoint| codepoint <= hi);
    let mut expected = Vec::new();
    for (offset, list) in equals[start..end].iter().enumerate() {
        expected.push(start + offset);
        expected.extend(list.iter().copied());
    }
    expected.sort_unstable();
    expected.dedup();
    expected
}

fn text_for_indices(candidates: &[u32], indices: &[usize]) -> (String, Vec<usize>) {
    let mut text = String::new();
    let mut offsets = Vec::with_capacity(indices.len());
    for &index in indices {
        offsets.push((text.len(), index));
        text.push(char::from_u32(candidates[index]).expect("scalar"));
        text.push('\n');
    }
    let mut starts = vec![usize::MAX; text.len()];
    for (offset, index) in offsets {
        starts[offset] = index;
    }
    (text, starts)
}

fn matched_indices(regex: &regress::Regex, text: &str, starts: &[usize]) -> Vec<usize> {
    let mut matched = Vec::new();
    for found in regex.find_iter(text) {
        if let Some(&index) = starts.get(found.range.start)
            && index != usize::MAX
        {
            matched.push(index);
        }
    }
    matched.sort_unstable();
    matched.dedup();
    matched
}

fn filter_expected(expected: Vec<usize>, indices: &[usize]) -> Vec<usize> {
    expected
        .into_iter()
        .filter(|index| indices.binary_search(index).is_ok())
        .collect()
}

fn assert_pattern(
    pattern: &str,
    flags: regress::Flags,
    expected: &[usize],
    text: &str,
    starts: &[usize],
    label: &str,
) {
    let regex = regress::Regex::with_flags(pattern, flags).expect(pattern);
    let matched = matched_indices(&regex, text, starts);
    assert_eq!(matched.as_slice(), expected, "{label} {pattern}");
}

fn literal_pattern(codepoint: u32) -> String {
    format!("\\u{{{codepoint:x}}}")
}

fn single_class_pattern(codepoint: u32) -> String {
    format!("[\\u{{{codepoint:x}}}]")
}

fn range_class_pattern(lo: u32, hi: u32) -> String {
    format!("[\\u{{{lo:x}}}-\\u{{{hi:x}}}]")
}

fn letter_indices(candidates: &[u32], equals: &[Vec<Vec<usize>>], letter: u32) -> Vec<usize> {
    let mut set = BTreeSet::new();
    let low = letter.saturating_sub(16);
    let high = letter.saturating_add(16);
    let start = candidates.partition_point(|&codepoint| codepoint < low);
    let end = candidates.partition_point(|&codepoint| codepoint <= high);
    set.extend(start..end);
    for map in equals {
        for codepoint in [letter - 1, letter, letter + 1] {
            if let Ok(index) = candidates.binary_search(&codepoint) {
                set.insert(index);
                set.extend(map[index].iter().copied());
            }
        }
    }
    if letter < 128 {
        let ascii_end = candidates.partition_point(|&codepoint| codepoint < 128);
        set.extend(0..ascii_end);
    }
    for special in SPECIALS {
        if let Ok(index) = candidates.binary_search(&special) {
            set.insert(index);
        }
    }
    set.into_iter().collect()
}

fn add_block(ranges: &mut Vec<(u32, u32)>, lo: u32, hi: u32) {
    if hi < 0xD800 || lo > 0xDFFF {
        ranges.push((lo, hi));
    } else if lo < 0xD800 && hi > 0xDFFF {
        ranges.push((lo, 0xD7FF));
        ranges.push((0xE000, hi));
    } else if lo < 0xD800 {
        ranges.push((lo, 0xD7FF));
    } else if hi > 0xDFFF {
        ranges.push((0xE000, hi));
    }
}

fn block_ranges() -> Vec<(u32, u32)> {
    let mut ranges = Vec::new();
    for start in (0..=0x10FFFFu32).step_by(4096) {
        let hi = (start + 4095).min(0x10FFFF);
        add_block(&mut ranges, start, hi);
    }
    let mut start = 101u32;
    while start <= 0x10FFFF {
        let hi = (start + 4095).min(0x10FFFF);
        add_block(&mut ranges, start, hi);
        start += 4096;
    }
    ranges
}

fn block_indices(candidates: &[u32], equals: &[Vec<Vec<usize>>], lo: u32, hi: u32) -> Vec<usize> {
    let mut set = BTreeSet::new();
    let low = lo.saturating_sub(BLOCK_MARGIN);
    let high = hi.saturating_add(BLOCK_MARGIN).min(0x10FFFF);
    let start = candidates.partition_point(|&codepoint| codepoint < low);
    let end = candidates.partition_point(|&codepoint| codepoint <= high);
    set.extend(start..end);
    let member_start = candidates.partition_point(|&codepoint| codepoint < lo);
    let member_end = candidates.partition_point(|&codepoint| codepoint <= hi);
    for map in equals {
        for (offset, list) in map[member_start..member_end].iter().enumerate() {
            let index = member_start + offset;
            set.insert(index);
            set.extend(list.iter().copied());
        }
    }
    set.into_iter().collect()
}

#[test]
fn every_way_to_fold_case_agrees_with_the_table() {
    let all_letters = all_letters();
    let candidates = candidates(&all_letters);
    let groups = reference_groups(&candidates);
    let flags_i = reference_flags(false, false, false);
    let flags_iu = reference_flags(true, false, false);
    let flags_iv = reference_flags(true, true, false);
    let pattern_i = reference_flags(false, false, true);
    let pattern_iu = reference_flags(true, false, true);
    let pattern_iv = reference_flags(true, true, true);
    let equals = equals_maps(&candidates, &groups, &[flags_i, flags_iu, flags_iv]);
    for &letter in all_letters.iter().filter(|&&c| c <= 0xFFFF) {
        let indices = letter_indices(&candidates, &equals, letter);
        let (text, starts) = text_for_indices(&candidates, &indices);
        for (flag_index, flags) in [(0, pattern_i), (1, pattern_iu)] {
            let label = format!("U+{letter:04X} flags {flag_index}");
            let patterns = [
                (literal_pattern(letter), letter, letter),
                (single_class_pattern(letter), letter, letter),
                (range_class_pattern(letter, letter + 1), letter, letter + 1),
                (range_class_pattern(letter - 1, letter), letter - 1, letter),
            ];
            for (pattern, lo, hi) in patterns {
                let expected = expected_range(&candidates, &equals[flag_index], lo, hi);
                let expected = filter_expected(expected, &indices);
                assert_pattern(&pattern, flags, &expected, &text, &starts, &label);
            }
        }
        let label = format!("U+{letter:04X} flags iv");
        let expected = expected_range(&candidates, &equals[2], letter, letter);
        let expected = filter_expected(expected, &indices);
        let pattern = single_class_pattern(letter);
        assert_pattern(&pattern, pattern_iv, &expected, &text, &starts, &label);
    }
    for (lo, hi) in block_ranges() {
        let indices = block_indices(&candidates, &equals, lo, hi);
        let (text, starts) = text_for_indices(&candidates, &indices);
        for (flag_index, flags) in [(0, pattern_i), (1, pattern_iu)] {
            let label = format!("block U+{lo:04X}-U+{hi:04X} flags {flag_index}");
            let expected = expected_range(&candidates, &equals[flag_index], lo, hi);
            let expected = filter_expected(expected, &indices);
            let pattern = range_class_pattern(lo, hi);
            assert_pattern(&pattern, flags, &expected, &text, &starts, &label);
        }
    }
}
