// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parts of large containers that were written to. A list of 100,000 old objects that gets one
//! more would otherwise be read from start to end by every young collection.

use core::ops::Range;

/// About one to three kibibytes, depending on the container.
const PART: usize = 128;
/// A container with fewer entries is read as a whole. For an array this is 4 KiB.
const MIN_ENTRIES: usize = 512;
/// After this many parts, containers are listed as a whole again. That ends the reports about
/// their next writes, so code that writes all over the place pays for a few of them only.
const MAX_NOTED: usize = 1024;

/// Slots with the number of a part. A slot is only read by its parts if it is still clean, so
/// what is left here of one that was freed or listed as a whole does no harm.
#[derive(Clone, Debug, Default)]
pub(super) struct Parts(Vec<(u32, u32)>);

impl Parts {
    /// Returns false when the whole container has to be listed instead.
    pub(super) fn note(&mut self, raw: u32, at: usize, entries: usize) -> bool {
        if entries < MIN_ENTRIES || self.0.len() == MAX_NOTED {
            return false;
        }
        let part = (raw, (at / PART) as u32);
        if self.0.last() != Some(&part) {
            self.0.push(part);
        }
        true
    }

    /// Returns each part once, with the entries that belong to it.
    /// The container can have become shorter since.
    pub(super) fn take(&mut self) -> impl Iterator<Item = (u32, Range<usize>)> + use<> {
        let noted = core::mem::take(&mut self.0);
        let mut packed: Vec<u64> = noted
            .into_iter()
            .map(|(raw, part)| (u64::from(raw) << 32) | u64::from(part))
            .collect();
        packed.sort_unstable();
        packed.dedup();
        packed.into_iter().map(|packed| {
            let raw = (packed >> 32) as u32;
            (raw, range_of(packed as u32))
        })
    }

    #[cfg(test)]
    pub(super) fn capacity_bytes(&self) -> usize {
        self.0.capacity() * size_of::<(u32, u32)>()
    }

    /// The parts of `raw` that nobody has reported, for the check that nothing in them is young.
    #[cfg(test)]
    pub(super) fn others(&self, raw: u32, entries: usize) -> impl Iterator<Item = Range<usize>> {
        let parts = 0..entries.div_ceil(PART) as u32;
        let others = parts.filter(move |&part| !self.0.contains(&(raw, part)));
        others.map(range_of)
    }

    #[cfg(test)]
    pub(super) fn is_noted(&self, raw: u32) -> bool {
        self.0.iter().any(|&(noted, _)| noted == raw)
    }
}

fn range_of(part: u32) -> Range<usize> {
    let start = part as usize * PART;
    start..start + PART
}

/// The entries of `list` that are in `range`, as far as it still has them.
pub(super) fn clip<T>(list: &[T], range: Range<usize>) -> &[T] {
    let rest = list.get(range.start..).unwrap_or_default();
    &rest[..rest.len().min(range.len())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_are_noted_once_until_there_are_too_many() {
        let mut parts = Parts::default();
        assert!(!parts.note(1, 0, MIN_ENTRIES - 1));
        for at in [0, 1, 127, 700, 128, 700] {
            assert!(parts.note(1, at, 1000));
        }
        assert!(parts.note(2, 0, 1000));
        let taken: Vec<_> = parts.take().collect();
        assert_eq!(
            taken,
            [(1, 0..128), (1, 128..256), (1, 640..768), (2, 0..128)]
        );
        for at in 0..MAX_NOTED {
            assert!(parts.note(1, at * PART, usize::MAX));
        }
        assert!(!parts.note(1, 0, usize::MAX));
        assert_eq!(parts.take().count(), MAX_NOTED);
        assert!(parts.note(1, 0, usize::MAX));
    }

    #[test]
    fn a_part_ends_where_its_list_ends() {
        let list: Vec<usize> = (0..200).collect();
        assert_eq!(clip(&list, range_of(0)).len(), 128);
        assert_eq!(clip(&list, range_of(1)), &list[128..]);
        assert!(clip(&list, range_of(2)).is_empty());
    }
}
