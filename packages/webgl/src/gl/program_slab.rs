// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Contiguous post-link name storage for uniform locations and uniform blocks.

use std::mem::size_of;

use super::constants;

/// One name inside a `StringSlab`, as a byte range of the shared payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    offset: u32,
    len: u32,
}

/// Every post-link program name in one allocation, with sorted span tables for lookup.
/// Names are never duplicated: `location` and `block_index` binary-search the sorted
/// span tables and compare against the shared payload, so a lookup allocates nothing.
#[derive(Clone, Debug, Default)]
pub struct StringSlab {
    bytes: Box<str>,
    /// Sorted by name; the value is the uniform location.
    locations: Box<[(Span, i32)]>,
    /// Sorted by name; the value is the uniform block index.
    blocks: Box<[(Span, u32)]>,
}

/// Stable name sort shared by location and block pairs so one sort is compiled.
fn sort_by_name(pairs: &mut [(String, i64)]) {
    pairs.sort_by(|left, right| left.0.cmp(&right.0));
}

impl StringSlab {
    /// Packs uniform `(name, location)` pairs and block names into one payload.
    /// Duplicate location names keep their first location, matching the old map insert.
    pub fn build(locations: Vec<(String, i32)>, blocks: Vec<String>) -> Self {
        let mut locations: Vec<(String, i64)> = locations
            .into_iter()
            .map(|(name, location)| (name, i64::from(location)))
            .collect();
        sort_by_name(&mut locations);
        locations.dedup_by(|left, right| left.0 == right.0);
        // The block index is its declaration order, so keep it across the sort.
        let mut blocks: Vec<(String, i64)> = blocks
            .into_iter()
            .enumerate()
            .map(|(index, name)| (name, index as i64))
            .collect();
        sort_by_name(&mut blocks);
        let payload_len = locations.iter().map(|(name, _)| name.len()).sum::<usize>()
            + blocks.iter().map(|(name, _)| name.len()).sum::<usize>();
        let mut bytes = String::with_capacity(payload_len);
        let mut spans = Vec::with_capacity(locations.len());
        for (name, location) in &locations {
            spans.push((push_name(&mut bytes, name), *location as i32));
        }
        let mut block_spans = Vec::with_capacity(blocks.len());
        for (name, index) in &blocks {
            block_spans.push((push_name(&mut bytes, name), *index as u32));
        }
        Self {
            bytes: bytes.into_boxed_str(),
            locations: spans.into_boxed_slice(),
            blocks: block_spans.into_boxed_slice(),
        }
    }

    /// Location for `name`, or `-1` when the program has no such uniform.
    pub fn location(&self, name: &str) -> i32 {
        match self
            .locations
            .binary_search_by(|(span, _)| self.name(*span).cmp(name))
        {
            Ok(index) => self.locations[index].1,
            Err(_) => -1,
        }
    }

    /// Block index for `name`, or `INVALID_INDEX` when the program has no such block.
    pub fn block_index(&self, name: &str) -> u32 {
        match self
            .blocks
            .binary_search_by(|(span, _)| self.name(*span).cmp(name))
        {
            Ok(index) => self.blocks[index].1,
            Err(_) => constants::INVALID_INDEX,
        }
    }

    /// Number of distinct uniform blocks this program declares.
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Name of block `index`, or `None` when the program has no such block.
    pub fn block_name(&self, index: u32) -> Option<&str> {
        self.blocks
            .iter()
            .find(|(_, i)| *i == index)
            .map(|(span, _)| self.name(*span))
    }

    /// Retained heap bytes: the payload plus the two span tables, with no capacity slack.
    pub fn heap_bytes(&self) -> usize {
        self.bytes.len()
            + self.locations.len() * size_of::<(Span, i32)>()
            + self.blocks.len() * size_of::<(Span, u32)>()
    }

    fn name(&self, span: Span) -> &str {
        &self.bytes[span.offset as usize..span.offset as usize + span.len as usize]
    }
}

fn push_name(bytes: &mut String, name: &str) -> Span {
    let offset = bytes.len() as u32;
    bytes.push_str(name);
    Span {
        offset,
        len: name.len() as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::{constants, StringSlab};

    #[test]
    fn lookups_match_the_unpacked_names() {
        let slab = StringSlab::build(
            vec![
                ("u_weights[0]".to_string(), 4),
                ("u_mvp".to_string(), 0),
                ("u_weights".to_string(), 4),
                ("u_tint".to_string(), 3),
                ("u_tint".to_string(), 9),
            ],
            vec!["Camera".to_string(), "Block".to_string()],
        );
        assert_eq!(slab.location("u_mvp"), 0);
        assert_eq!(
            slab.location("u_tint"),
            3,
            "a duplicate name must keep its first location"
        );
        assert_eq!(slab.location("u_weights[0]"), 4);
        assert_eq!(slab.location("u_weights"), 4);
        assert_eq!(slab.location("u_missing"), -1);
        assert_eq!(
            slab.block_index("Block"),
            1,
            "sorted order must keep the source index"
        );
        assert_eq!(slab.block_index("Camera"), 0);
        assert_eq!(slab.block_index("Missing"), constants::INVALID_INDEX);
        assert_eq!(slab.block_count(), 2);
    }

    #[test]
    fn empty_slab_answers_misses_without_allocating() {
        let slab = StringSlab::default();
        assert_eq!(slab.location("u_any"), -1);
        assert_eq!(slab.block_index("Block"), constants::INVALID_INDEX);
        assert_eq!(slab.block_count(), 0);
        assert_eq!(slab.heap_bytes(), 0);
    }

    #[test]
    fn heap_bytes_counts_the_payload_and_exact_span_tables() {
        let slab = StringSlab::build(
            vec![("u_abc".to_string(), 0), ("u_de".to_string(), 1)],
            vec!["Block".to_string()],
        );
        // 14 payload bytes plus two location spans and one block span, with no slack.
        let expected = 14
            + 2 * core::mem::size_of::<(super::Span, i32)>()
            + core::mem::size_of::<(super::Span, u32)>();
        assert_eq!(slab.heap_bytes(), expected);
    }
}
