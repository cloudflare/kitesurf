// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frees what removed sheets own in a `RuleIndex`.

use super::{IndexedDecl, RuleIndex, RuleMeta, ScopeDef, TextSpan, NO_LAYER};
use crate::cssom::container::CompiledContainerQuery;
use crate::properties::PropertyId;

/// Lengths of the lists that a parse appends to, indexed by the constants below.
pub(super) type Lengths = [u32; 7];

pub(super) const RULES: usize = 0;
const DECLS: usize = 1;
const DECL_TEXT: usize = 2;
const CUSTOM_NAMES: usize = 3;
const LAZY_TEXT: usize = 4;
const SCOPES: usize = 5;
const CONTAINERS: usize = 6;

/// One parse of (part of) a sheet: it added one contiguous run to every list.
#[derive(Clone, Copy, Debug)]
pub(super) struct Run {
    pub(super) slot: u16,
    pub(super) removed: bool,
    pub(super) end: Lengths,
}

/// A run, and how far each of its lists moves down.
struct Move {
    keep: bool,
    end: Lengths,
    shift: Lengths,
}

/// Drops the items of removed runs and lets `fix` correct the offsets in each kept item.
fn keep_runs<'a, T: 'a>(
    moves: &'a [Move],
    list: usize,
    mut fix: impl FnMut(&mut T, &Lengths) + 'a,
) -> impl FnMut(&mut T) -> bool + 'a {
    let (mut run, mut at) = (0, 0);
    move |item| {
        while moves.get(run).is_some_and(|m| m.end[list] <= at) {
            run += 1;
        }
        at += 1;
        let Some(m) = moves.get(run).filter(|m| m.keep) else {
            return false;
        };
        fix(item, &m.shift);
        true
    }
}

fn keep_text(text: &mut String, moves: &[Move], list: usize) {
    let (mut kept, mut start) = (String::new(), 0);
    for m in moves {
        let end = m.end[list] as usize;
        if m.keep {
            kept.push_str(text.get(start..end).unwrap_or_default());
        }
        start = end;
    }
    *text = kept;
}

fn fix_meta(meta: &mut RuleMeta, shift: &Lengths) {
    if meta.decl_len != 0 {
        meta.decl_start -= shift[DECLS];
    }
    if meta.raw_decl_len != 0 {
        meta.raw_decl_start -= shift[LAZY_TEXT];
    }
    if meta.scope_id != RuleMeta::NONE {
        meta.scope_id -= shift[SCOPES];
    }
    if meta.container_query_id != RuleMeta::NONE {
        meta.container_query_id -= shift[CONTAINERS];
    }
}

fn fix_decl(decl: &mut IndexedDecl, shift: &Lengths) {
    if decl.value.start >= shift[DECL_TEXT] {
        decl.value.start -= shift[DECL_TEXT];
    }
    if decl.property == PropertyId::Custom && decl.custom_id >= shift[CUSTOM_NAMES] {
        decl.custom_id -= shift[CUSTOM_NAMES];
    }
}

impl RuleIndex {
    fn lengths(&self) -> Lengths {
        [
            self.rules.len(),
            self.decls.len(),
            self.decl_arena.len(),
            self.custom_names.len(),
            self.lazy_decl_arena.len(),
            self.scopes.len(),
            self.container_queries.len(),
        ]
        .map(|len| len as u32)
    }

    pub(super) fn end_run(&mut self, slot: u16) {
        let end = self.lengths();
        self.runs.push(Run {
            slot,
            removed: false,
            end,
        });
    }

    /// Frees the rules, text and layers of removed sheets, then the slots of those sheets.
    pub(super) fn compact_removed(&mut self) {
        let (mut start, mut shift) = (Lengths::default(), Lengths::default());
        let mut moves = Vec::with_capacity(self.runs.len());
        for run in &self.runs {
            let keep = self.is_active_sheet(run.slot) && !run.removed;
            let end = run.end;
            moves.push(Move { keep, end, shift });
            for list in 0..end.len() {
                if !keep {
                    shift[list] += end[list] - start[list];
                }
            }
            start = end;
        }
        self.rules.retain_mut(keep_runs(&moves, RULES, |_, _| {}));
        self.rule_filters
            .retain_mut(keep_runs(&moves, RULES, |_, _| {}));
        self.rule_meta
            .retain_mut(keep_runs(&moves, RULES, fix_meta));
        self.decls.retain_mut(keep_runs(&moves, DECLS, fix_decl));
        self.custom_names.retain_mut(keep_runs(
            &moves,
            CUSTOM_NAMES,
            |name: &mut TextSpan, shift| {
                name.start -= shift[DECL_TEXT];
            },
        ));
        self.scopes
            .retain_mut(keep_runs(&moves, SCOPES, |scope: &mut ScopeDef, shift| {
                scope.parent = scope.parent.map(|parent| parent - shift[SCOPES]);
            }));
        self.container_queries.retain_mut(keep_runs(
            &moves,
            CONTAINERS,
            |query: &mut CompiledContainerQuery, shift| {
                query.parent = query.parent.map(|parent| parent - shift[CONTAINERS]);
            },
        ));
        keep_text(&mut self.decl_arena, &moves, DECL_TEXT);
        keep_text(&mut self.lazy_decl_arena, &moves, LAZY_TEXT);
        let mut kept = moves.iter();
        self.runs.retain_mut(|run| {
            let Some(m) = kept.next() else {
                return false;
            };
            for (end, shift) in run.end.iter_mut().zip(m.shift) {
                *end -= shift;
            }
            m.keep
        });
        self.compact_layers();
        self.free_slots.append(&mut self.removed_slots);
    }

    /// Drops the layers that no sheet names any more and renumbers the others.
    fn compact_layers(&mut self) {
        let mut map = vec![NO_LAYER; self.layers.len()];
        for event in self.sheets.iter().flat_map(|sheet| &sheet.layer_events) {
            map[event.node as usize] = 0;
        }
        let used = map.iter_mut().filter(|new| **new != NO_LAYER);
        for (new, next) in used.zip(0..) {
            *new = next;
        }
        let mut old = map.iter();
        self.layers
            .retain(|_| old.next().is_some_and(|&new| new != NO_LAYER));
        let renumber = |layer: &mut u16| {
            *layer = map.get(*layer as usize).copied().unwrap_or(NO_LAYER);
        };
        for sheet in &mut self.sheets {
            for event in &mut sheet.layer_events {
                renumber(&mut event.node);
                renumber(&mut event.parent);
            }
            for (layer, _) in &mut sheet.pending_properties {
                renumber(layer);
            }
        }
        for meta in &mut self.rule_meta {
            renumber(&mut meta.layer);
        }
        let named = std::mem::take(&mut self.layer_index);
        for ((origin, mut parent, name), node) in named {
            let new = map[node as usize];
            if new != NO_LAYER {
                parent.iter_mut().for_each(renumber);
                self.layer_index.insert((origin, parent, name), new.into());
            }
        }
    }
}

#[cfg(test)]
mod tests;
