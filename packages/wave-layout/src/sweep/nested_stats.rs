// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::collections::BTreeMap;

use rustc_hash::FxHashMap;

use crate::box_tree::BoxKind;
use crate::BoxId;

#[derive(Debug, Default)]
pub(in crate::sweep) struct Stats {
    pub(super) handled: usize,
    pub(in crate::sweep) leaves: BTreeMap<String, usize>,
    flex: usize,
    grid: usize,
    pub(super) live_intrinsic: usize,
    items: usize,
    pub(super) at: usize,
    pub(super) intrinsic: usize,
    pub(super) live: usize,
    pub(super) hits: usize,
    pub(super) reused: usize,
    layouts: usize,
    max: usize,
    twice: usize,
    more: usize,
    counts: Option<Box<FxHashMap<BoxId, Count>>>,
}

#[derive(Debug, Default)]
struct Count {
    layouts: usize,
    container: Option<BoxKind>,
}

impl Stats {
    pub(in crate::sweep) fn leaf(&mut self, reason: String) {
        *self.leaves.entry(reason).or_default() += 1;
    }

    pub(in crate::sweep) fn enable(&mut self) {
        self.counts = Some(Box::default());
    }

    pub(super) fn layout(&mut self, id: BoxId) {
        if let Some(counts) = &mut self.counts {
            counts.entry(id).or_default().layouts += 1;
        }
    }

    pub(super) fn container(&mut self, id: BoxId, kind: BoxKind) {
        if let Some(counts) = &mut self.counts {
            counts.entry(id).or_default().container = Some(kind);
        }
    }

    pub(super) fn finish(&mut self) {
        let Some(counts) = &mut self.counts else {
            return;
        };
        for (_, entry) in counts.drain() {
            self.flex += usize::from(entry.container == Some(BoxKind::Flex));
            self.grid += usize::from(entry.container == Some(BoxKind::Grid));
            let count = entry.layouts;
            if count == 0 {
                continue;
            }
            self.items += 1;
            self.layouts += count;
            self.max = self.max.max(count);
            self.twice += usize::from(count == 2);
            self.more += usize::from(count > 2);
        }
    }

    pub(in crate::sweep) fn json(&self) -> String {
        format!(
            ",\"nested\":{},\"leaves\":{:?},\"flex\":{},\"items\":{},\"at\":{},\"intrinsic\":{},\
             \"liveAt\":{},\"hits\":{},\"reused\":{},\"layouts\":{},\"max\":{},\"twice\":{},\"more\":{},\
             \"grid\":{},\"liveIntrinsic\":{}",
            self.handled,
            self.leaves,
            self.flex,
            self.items,
            self.at,
            self.intrinsic,
            self.live,
            self.hits,
            self.reused,
            self.layouts,
            self.max,
            self.twice,
            self.more,
            self.grid,
            self.live_intrinsic
        )
    }
}
