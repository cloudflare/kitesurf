// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rare-byte substring search with a linear-time `memmem` fallback.

use memchr::memmem;

use crate::builtins::string_ops::{Starts, find_byte};

const MAX_HOPS: u32 = 64;
const MAX_FALSE_VERIFIES: u32 = 16;

const fn build_byte_rank() -> [u8; 256] {
    let mut rank = [128u8; 256];
    let rare = *b"<>#@$?~^|&%!\\";
    let mut i = 0;
    while i < rare.len() {
        rank[rare[i] as usize] = i as u8;
        i += 1;
    }
    let mut byte = 128;
    while byte < 256 {
        rank[byte] = 32;
        byte += 1;
    }
    let mut digit = b'0';
    while digit <= b'9' {
        rank[digit as usize] = 210;
        digit += 1;
    }
    let mut upper = b'A';
    while upper <= b'Z' {
        rank[upper as usize] = 180;
        upper += 1;
    }
    let mut lower = b'a';
    while lower <= b'z' {
        rank[lower as usize] = 220;
        lower += 1;
    }
    rank[b' ' as usize] = 255;
    rank
}

const BYTE_RANK: [u8; 256] = build_byte_rank();

fn pick_rare_offsets(pat: &[u8]) -> (usize, usize) {
    let head = pat.len().min(12);
    let tail_start = if pat.len() > 12 {
        pat.len() - 4
    } else {
        pat.len()
    };
    let mut best = 0usize;
    let mut second = usize::MAX;
    let mut best_rank = u8::MAX;
    let mut second_rank = u8::MAX;
    for i in (0..head).chain(tail_start..pat.len()) {
        let rank = BYTE_RANK[pat[i] as usize];
        if rank < best_rank {
            second_rank = best_rank;
            second = best;
            best_rank = rank;
            best = i;
        } else if i != best && rank < second_rank {
            second_rank = rank;
            second = i;
        }
    }
    if second == usize::MAX || second == best {
        second = if best == 0 { pat.len() - 1 } else { 0 };
    }
    (best, second)
}

pub(crate) fn find_bytes_rare(hay: &[u8], pat: &[u8]) -> Option<usize> {
    let m = pat.len();
    if m == 0 {
        return Some(0);
    }
    if m > hay.len() {
        return None;
    }
    if m == 1 {
        return find_byte(hay, pat[0]);
    }
    let (r1, r2) = pick_rare_offsets(pat);
    let (b1, b2) = (pat[r1], pat[r2]);
    let max_start = hay.len() - m;
    let (mut pos, mut hops, mut false_verifies) = (0usize, 0u32, 0u32);
    while pos <= max_start {
        let rel = find_byte(&hay[pos + r1..=max_start + r1], b1)?;
        let start = pos + rel;
        if hay[start + r2] == b2 {
            if &hay[start..start + m] == pat {
                return Some(start);
            }
            false_verifies += 1;
        }
        hops += 1;
        if hops >= MAX_HOPS || false_verifies >= MAX_FALSE_VERIFIES {
            return memmem::find(&hay[start + 1..], pat).map(|r| start + 1 + r);
        }
        pos = start + 1;
    }
    None
}

pub(crate) fn find_bytes_rare_starts(hay: &[u8], pat: &[u8], limit: usize) -> Starts {
    let mut starts = Starts::new();
    let m = pat.len();
    if limit == 0 || m == 0 || m > hay.len() {
        return starts;
    }
    let (r1, r2) = pick_rare_offsets(pat);
    let (b1, b2) = (pat[r1], pat[r2]);
    let max_start = hay.len() - m;
    let (mut pos, mut hops, mut false_verifies) = (0usize, 0u32, 0u32);
    while starts.len() < limit && pos <= max_start {
        let Some(rel) = find_byte(&hay[pos + r1..=max_start + r1], b1) else {
            return starts;
        };
        let start = pos + rel;
        if hay[start + r2] == b2 {
            if &hay[start..start + m] == pat {
                starts.push(start as u32);
                pos = start + m;
                continue;
            }
            false_verifies += 1;
        }
        hops += 1;
        if hops >= MAX_HOPS || false_verifies >= MAX_FALSE_VERIFIES {
            let from = start + 1;
            let left = limit - starts.len();
            for rel in memmem::find_iter(&hay[from..], pat).take(left) {
                starts.push((from + rel) as u32);
            }
            return starts;
        }
        pos = start + 1;
    }
    starts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rare_search_handles_empty_short_longer_and_boundary_needles() {
        assert_eq!(find_bytes_rare(b"abc", b""), Some(0));
        assert_eq!(find_bytes_rare(b"ab", b"abc"), None);
        assert_eq!(find_bytes_rare(b"abc", b"b"), Some(1));
        assert_eq!(find_bytes_rare(b"abc", b"bc"), Some(1));
        assert_eq!(find_bytes_rare(b"abc", b"ab"), Some(0));
        assert_eq!(find_bytes_rare(b"abc", b"abc"), Some(0));
        assert_eq!(find_bytes_rare(b"abc", b"bd"), None);
    }

    #[test]
    fn rare_search_falls_back_cleanly_past_hop_and_verify_budgets() {
        let verify_hay = [vec![b'a'; 120], vec![b'b'], vec![b'a'; 120], vec![b'b']].concat();
        let verify_pat = [vec![b'a'; 30], vec![b'b']].concat();
        assert_eq!(find_bytes_rare(&verify_hay, &verify_pat), Some(90));
        assert_eq!(
            find_bytes_rare_starts(&verify_hay, &verify_pat, usize::MAX).as_slice(),
            &[90, 211]
        );
        assert_eq!(
            find_bytes_rare_starts(&verify_hay, &verify_pat, 1).as_slice(),
            &[90]
        );
        let mut x_hops = b"x".repeat(200);
        x_hops.extend_from_slice(b"xy");
        let mut b_hops = b"b".repeat(100);
        b_hops.extend_from_slice(b"bc");
        let b_pat = [b"b".repeat(20), b"c".to_vec()].concat();
        let mut include_hops = b"#a".repeat(80);
        include_hops.extend_from_slice(b"#include<z>");
        let mut bracket_hops = b"<>".repeat(80);
        bracket_hops.extend_from_slice(b"<>z");
        let cases: Vec<(Vec<u8>, Vec<u8>)> = vec![
            (x_hops, b"xy".to_vec()),
            (b_hops, b_pat),
            (include_hops, b"#include<z>".to_vec()),
            (bracket_hops, b"<>z".to_vec()),
            (verify_hay, verify_pat),
        ];
        for (hay, pat) in cases {
            for limit in [0usize, 1, 2, usize::MAX] {
                let expected: Vec<u32> = memchr::memmem::find_iter(&hay, &pat)
                    .take(limit)
                    .map(|at| at as u32)
                    .collect();
                assert_eq!(
                    find_bytes_rare_starts(&hay, &pat, limit).as_slice(),
                    expected.as_slice(),
                    "limit {limit} pat {pat:?}"
                );
            }
            assert_eq!(
                find_bytes_rare(&hay, &pat),
                memchr::memmem::find(&hay, &pat)
            );
        }
    }
}
