// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Frees what removed sheets own in a `RuleIndex`.

use super::{IndexedDecl, RuleIndex, RuleMeta, ScopeDef, TextSpan, NO_LAYER};
use crate::cssom::container::CompiledContainerQuery;
use crate::properties::PropertyId;

/// Lengths of the lists that a parse appends to, indexed by the constants below.
type Lengths = [u32; 7];

const RULES: usize = 0;
const DECLS: usize = 1;
const DECL_TEXT: usize = 2;
const CUSTOM_NAMES: usize = 3;
const LAZY_TEXT: usize = 4;
const SCOPES: usize = 5;
const CONTAINERS: usize = 6;

/// One parse of (part of) a sheet: it added one contiguous run to every list.
#[derive(Clone, Copy, Debug)]
pub(super) struct Run {
    slot: u16,
    end: Lengths,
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
    meta.decl_start -= shift[DECLS];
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
    decl.value.start -= shift[DECL_TEXT];
    if decl.property == PropertyId::Custom {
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
        self.runs.push(Run { slot, end });
    }

    /// Frees the rules, text and layers of removed sheets, then the slots of those sheets.
    pub(super) fn compact_removed(&mut self) {
        let (mut start, mut shift) = (Lengths::default(), Lengths::default());
        let mut moves = Vec::with_capacity(self.runs.len());
        for run in &self.runs {
            let keep = self.is_active_sheet(run.slot);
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
mod tests {
    use super::*;
    use crate::cascade::rule_index::{CustomNames, Origin};
    use crate::dom::DefaultMediaEnv;
    use crate::limits::StyleLimits;

    fn add_sheet(index: &mut RuleIndex, css: &str) -> u16 {
        index
            .append_sheet(
                css,
                Origin::Author,
                None,
                &DefaultMediaEnv::default(),
                &StyleLimits::default(),
            )
            .expect("sheet slot")
    }

    fn rule_signatures(index: &RuleIndex) -> Vec<String> {
        let names = CustomNames {
            eager: &index.custom_names,
            lazy: &[],
            eager_arena: &index.decl_arena,
            lazy_arena: "",
        };
        index
            .rule_meta
            .iter()
            .enumerate()
            .map(|(rule, meta)| {
                let start = meta.decl_start as usize;
                let end = start + meta.decl_len as usize;
                let decls: Vec<String> = index
                    .decls
                    .get(start..end)
                    .unwrap_or(&[])
                    .iter()
                    .map(|decl| {
                        let value = decl.value.get(&index.decl_arena).unwrap_or("");
                        let name = if decl.property == PropertyId::Custom {
                            names.get(decl.custom_id).unwrap_or("")
                        } else {
                            ""
                        };
                        format!("{:?}:{value}:{name}:{}", decl.property, decl.important)
                    })
                    .collect();
                let raw = meta
                    .raw_decl()
                    .map(|raw| index.lazy_decl_arena[raw.1 as usize..raw.2 as usize].to_owned())
                    .unwrap_or_default();
                let scope = meta
                    .scope_id()
                    .and_then(|id| index.scopes.get(id as usize))
                    .map(|scope| format!("{:?}", scope.root))
                    .unwrap_or_default();
                let container = meta
                    .container_query_id()
                    .and_then(|id| index.container_queries.get(id as usize))
                    .map(|query| format!("{:?}", query.condition))
                    .unwrap_or_default();
                format!(
                    "{:?}|{decls:?}|{raw}|{scope}|{container}|{}",
                    index.rules[rule].selector,
                    index.layer_rank(meta.layer)
                )
            })
            .collect()
    }

    #[test]
    fn removed_sheet_frees_all_its_storage() {
        let mut index = RuleIndex::default();
        add_sheet(&mut index, ".base { color: red; --base: 1 }");
        index.publish();
        let css = ".tmp { color: var(--x); --x: blue } \
                   .n { width: 1px } \
                   @scope (.tmp) { .s { color: red } } \
                   @container (width > 1px) { .c { color: blue } } \
                   @layer { .l { color: green } }";
        let mut first = None;
        for round in 0..200 {
            let slot = add_sheet(&mut index, css);
            index.publish();
            assert!(index.remove_sheet(slot));
            index.publish();
            let sizes = (
                index.decls.len(),
                index.decl_arena.len(),
                index.lazy_decl_arena.len(),
                index.custom_names.len(),
                index.scopes.len(),
                index.container_queries.len(),
                index.layers.len(),
                index.sheets.len(),
            );
            if round == 0 {
                first = Some(sizes);
            } else {
                assert_eq!(Some(sizes), first);
            }
        }
    }

    #[test]
    fn sheet_slots_are_reused_after_publish() {
        let mut index = RuleIndex::default();
        for round in 0..70_000 {
            let slot = index
                .append_sheet(
                    "",
                    Origin::Author,
                    None,
                    &DefaultMediaEnv::default(),
                    &StyleLimits::default(),
                )
                .expect("slot available");
            assert!(index.remove_sheet(slot));
            if round % 1000 == 999 {
                index.publish();
            }
        }
    }

    #[test]
    fn compacting_keeps_offsets_of_surviving_sheets() {
        let a = "@layer a { @scope (.a) { @container (width > 1px) { .a { --a: 1; color: var(--a) } } } }";
        let b = "@layer b { @scope (.b) { @container (width > 2px) { .b { --b: 2; color: var(--b) } } } }";
        let c = "@layer c { @scope (.c) { @container (width > 3px) { .c { --c: 3; color: var(--c) } } } }";
        let mut index = RuleIndex::default();
        add_sheet(&mut index, a);
        let slot_b = add_sheet(&mut index, b);
        add_sheet(&mut index, c);
        index.publish();
        assert!(index.remove_sheet(slot_b));
        index.publish();
        let mut reference = RuleIndex::default();
        add_sheet(&mut reference, a);
        add_sheet(&mut reference, c);
        reference.publish();
        assert_eq!(rule_signatures(&index), rule_signatures(&reference));
    }

    #[test]
    fn appended_rules_survive_compaction_in_order() {
        let a1 = ".a1 { color: red }";
        let a2 = ".a2 { color: blue }";
        let c = ".c { color: green }";
        let mut index = RuleIndex::default();
        let slot_a = add_sheet(&mut index, a1);
        let slot_c = add_sheet(&mut index, c);
        assert!(index.append_rules(
            slot_a,
            a2,
            &DefaultMediaEnv::default(),
            &StyleLimits::default(),
        ));
        assert!(index.remove_sheet(slot_c));
        index.publish();
        let mut reference = RuleIndex::default();
        add_sheet(&mut reference, &format!("{a1} {a2}"));
        reference.publish();
        assert_eq!(rule_signatures(&index), rule_signatures(&reference));
    }
}
