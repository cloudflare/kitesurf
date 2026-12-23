// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compares the generated text walker with the generated boxes of the old engine. Read only.

use std::fmt::Write as _;

use rustc_hash::{FxHashMap, FxHashSet};
use style::selector_parser::PseudoElement;
use style::values::computed::Display as StyloDisplay;
use wave_dom::flat_tree::for_each_flat_child;
use wave_dom::{Document, NodeId};

use super::generated::{Pseudo, Walker, HAS_AFTER, HAS_BEFORE, REFUSALS};
use crate::box_tree::{BoxKind, BoxTree, StyleId};
use crate::LayoutEngine;

const MAX_LISTED: usize = 12;

/// The comparison of the generated text walker with the old layout of one page.
pub struct GeneratedProbe {
    report: String,
}

struct OldText {
    text: String,
    style: StyleId,
}

struct OldPseudo {
    texts: Vec<OldText>,
    split: bool,
}

impl GeneratedProbe {
    /// Walk a page that `engine` has laid out and compare generated text and markers.
    pub fn new(engine: &LayoutEngine, doc: &Document) -> Self {
        let boxes = &engine.boxes;
        let old = gather(boxes, doc);
        let mut walker = Walker::new(doc);
        let mut counts = [0u32; REFUSALS.len()];
        let (mut asked, mut handled, mut equal) = (0u32, 0u32, 0u32);
        let mut differences = Vec::new();
        let mut buffer = String::new();
        let mut old = old;
        let mut seen = FxHashSet::default();
        let mut run = Run {
            doc,
            boxes,
            walker: &mut walker,
            buffer: &mut buffer,
            old: &mut old,
            seen: &mut seen,
            counts: &mut counts,
            asked: &mut asked,
            handled: &mut handled,
            equal: &mut equal,
            differences: &mut differences,
        };
        run.children(doc.root(), 0);
        for ((node, pseudo), entry) in old.iter() {
            if seen.contains(&(*node, *pseudo)) {
                continue;
            }
            asked += 1;
            handled += 1;
            push_diff(
                &mut differences,
                format!(
                    "{node:?} {pseudo:?}: old generated text {:?} was not asked",
                    entry
                        .texts
                        .iter()
                        .map(|t| t.text.as_str())
                        .collect::<Vec<_>>()
                ),
            );
        }
        let mut report = String::from("{");
        let _ = write!(
            report,
            "\"asked\":{asked},\"handled\":{handled},\"equal\":{equal}"
        );
        report.push_str(",\"refusals\":{");
        for (index, refusal) in REFUSALS.iter().enumerate() {
            if index > 0 {
                report.push(',');
            }
            let _ = write!(report, "\"{}\":{}", refusal.name(), counts[index]);
        }
        report.push_str("},\"differences\":[");
        for (index, line) in differences.iter().enumerate() {
            if index > 0 {
                report.push(',');
            }
            let _ = write!(report, "{line:?}");
        }
        report.push_str("]}");
        Self { report }
    }

    pub fn report(&self) -> &str {
        &self.report
    }

    pub fn into_report(self) -> String {
        self.report
    }
}

struct Run<'a> {
    doc: &'a Document,
    boxes: &'a BoxTree,
    walker: &'a mut Walker<'a>,
    buffer: &'a mut String,
    old: &'a mut FxHashMap<(NodeId, PseudoElement), OldPseudo>,
    seen: &'a mut FxHashSet<(NodeId, PseudoElement)>,
    counts: &'a mut [u32; REFUSALS.len()],
    asked: &'a mut u32,
    handled: &'a mut u32,
    equal: &'a mut u32,
    differences: &'a mut Vec<String>,
}

impl Run<'_> {
    fn children(&mut self, node: NodeId, depth: usize) {
        if depth > 512 {
            return;
        }
        let mut kids = Vec::new();
        for_each_flat_child(self.doc, node, |child| kids.push(child));
        for child in kids {
            self.visit(child, depth);
        }
    }

    fn visit(&mut self, node: NodeId, depth: usize) {
        let Some(el) = self.doc.element(node) else {
            self.children(node, depth + 1);
            return;
        };
        let flags = self.walker.enter(node);
        let display_none = self
            .doc
            .with_computed_style(node, |cv| {
                matches!(*cv.get_box().get_display(), StyloDisplay::None)
            })
            .unwrap_or(false);
        if display_none {
            self.walker.leave(node);
            return;
        }
        if flags & HAS_BEFORE != 0 {
            self.pseudo(node, PseudoElement::Before);
        }
        if &*el.local_name != "textarea" {
            self.children(node, depth + 1);
        }
        if flags & HAS_AFTER != 0 {
            self.pseudo(node, PseudoElement::After);
        }
        self.walker.leave(node);
    }

    fn pseudo(&mut self, node: NodeId, pseudo: PseudoElement) {
        let key = (node, pseudo);
        self.seen.insert(key);
        let old = self.old.remove(&key);
        *self.asked += 1;
        let result = self.walker.pseudo(node, pseudo, self.buffer);
        match result {
            Pseudo::Refuse(reason) => {
                let index = REFUSALS.iter().position(|r| *r == reason).unwrap_or(0);
                self.counts[index] += 1;
            }
            Pseudo::Nothing => {
                *self.handled += 1;
                match old {
                    None => *self.equal += 1,
                    Some(old) if old.texts.is_empty() && !old.split => *self.equal += 1,
                    Some(old) => push_diff(
                        self.differences,
                        format!(
                            "{node:?} {pseudo:?}: nothing instead of {:?}",
                            old.texts
                                .iter()
                                .map(|t| t.text.as_str())
                                .collect::<Vec<_>>()
                        ),
                    ),
                }
            }
            Pseudo::Text { text, style } => {
                *self.handled += 1;
                let actual = text.slice(self.buffer);
                let expected_style = self.walker.style(style);
                match old {
                    None => push_diff(
                        self.differences,
                        format!("{node:?} {pseudo:?}: {actual:?} with no old text"),
                    ),
                    Some(old) if old.split || old.texts.len() != 1 => push_diff(
                        self.differences,
                        format!(
                            "{node:?} {pseudo:?}: {actual:?} instead of {:?} (split {})",
                            old.texts
                                .iter()
                                .map(|t| t.text.as_str())
                                .collect::<Vec<_>>(),
                            old.split
                        ),
                    ),
                    Some(old) => {
                        let old_text = &old.texts[0];
                        let style_same = self.boxes.style_by_id(old_text.style) == expected_style;
                        if old_text.text == actual && style_same {
                            *self.equal += 1;
                        } else {
                            push_diff(
                                self.differences,
                                format!(
                                    "{node:?} {pseudo:?}: {actual:?} style {} instead of {:?} style {}",
                                    if style_same { "same" } else { "diff" },
                                    old_text.text,
                                    if style_same { "same" } else { "diff" },
                                ),
                            );
                        }
                    }
                }
            }
        }
    }
}

fn push_diff(differences: &mut Vec<String>, line: String) {
    if differences.len() < MAX_LISTED {
        differences.push(line);
    }
}

fn gather(boxes: &BoxTree, doc: &Document) -> FxHashMap<(NodeId, PseudoElement), OldPseudo> {
    let mut out: FxHashMap<(NodeId, PseudoElement), OldPseudo> = FxHashMap::default();
    let Some(root) = boxes.root() else {
        return out;
    };
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(node) = boxes.get(id) else {
            continue;
        };
        let children: Vec<_> = boxes.children(id).collect();
        for &child in children.iter().rev() {
            stack.push(child);
        }
        if node.kind == BoxKind::Text {
            let Some(text) = boxes.synthetic_text_of(node) else {
                continue;
            };
            let Some(source) = boxes.generating_pseudo(id) else {
                continue;
            };
            if source.pseudo != PseudoElement::Before && source.pseudo != PseudoElement::After {
                continue;
            }
            let parent_is_pseudo = node.parent.is_some_and(|parent| {
                boxes
                    .pseudo_box(parent)
                    .is_some_and(|s| s.origin == source.origin && s.pseudo == source.pseudo)
            });
            if parent_is_pseudo {
                continue;
            }
            out.entry((source.origin, source.pseudo))
                .or_insert_with(|| OldPseudo {
                    texts: Vec::new(),
                    split: false,
                })
                .texts
                .push(OldText {
                    text: text.to_owned(),
                    style: node.style_id,
                });
            continue;
        }
        if node.is_marker_image() {
            continue;
        }
        let Some(source) = boxes.pseudo_box(id) else {
            continue;
        };
        if source.pseudo != PseudoElement::Before && source.pseudo != PseudoElement::After {
            continue;
        }
        let _ = doc;
        let mut entry = OldPseudo {
            texts: Vec::new(),
            split: false,
        };
        for child in boxes.children(id) {
            let Some(child_node) = boxes.get(child) else {
                continue;
            };
            if child_node.kind == BoxKind::Text && !child_node.is_marker_image() {
                if let Some(text) = boxes.synthetic_text_of(child_node) {
                    entry.texts.push(OldText {
                        text: text.to_owned(),
                        style: child_node.style_id,
                    });
                    continue;
                }
            }
            if child_node.is_marker_image() {
                continue;
            }
            entry.split = true;
        }
        out.insert((source.origin, source.pseudo), entry);
    }
    out
}
