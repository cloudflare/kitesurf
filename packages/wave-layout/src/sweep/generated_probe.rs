// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compares the generated text walker with the generated boxes of the old engine. Read only.

use std::fmt::Write as _;

use rustc_hash::{FxHashMap, FxHashSet};
use style::selector_parser::PseudoElement;
use style::values::computed::Display as StyloDisplay;
use wave_dom::flat_tree::for_each_flat_child;
use wave_dom::{Document, NaturalSize, NodeId};

use super::generated::{
    Marker, MarkerKind, Pseudo, Walker, HAS_AFTER, HAS_BEFORE, HAS_MARKER, REFUSALS,
};
use crate::box_tree::{BoxKind, BoxTree, StyleId};
use crate::style_extract::ListStyleType;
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

enum OldChild {
    Text {
        text: String,
        style: StyleId,
        outside: bool,
        symbol: bool,
    },
    Image {
        style: StyleId,
        inside: bool,
        natural: NaturalSize,
    },
    Other,
}

enum OldMarker {
    Text {
        text: String,
        style: StyleId,
        outside: bool,
        symbol: bool,
    },
    Image {
        style: StyleId,
        inside: bool,
        natural: NaturalSize,
    },
}

struct OldPseudo {
    texts: Vec<OldText>,
    children: Vec<OldChild>,
    split: bool,
    is_list_item: bool,
}

struct Gathered {
    pseudos: FxHashMap<(NodeId, PseudoElement), OldPseudo>,
    markers: FxHashMap<NodeId, OldMarker>,
}

impl GeneratedProbe {
    /// Walk a page that `engine` has laid out and compare generated text and markers.
    pub fn new(engine: &LayoutEngine, doc: &Document) -> Self {
        let boxes = &engine.boxes;
        let mut old = gather(boxes, doc);
        let mut walker = Walker::new(doc);
        let mut counts = [0u32; REFUSALS.len()];
        let (mut asked, mut handled, mut equal) = (0u32, 0u32, 0u32);
        let mut summaries = 0u32;
        let mut differences = Vec::new();
        let mut buffer = String::new();
        let mut seen = FxHashSet::default();
        let mut seen_markers = FxHashSet::default();
        let mut run = Run {
            doc,
            boxes,
            walker: &mut walker,
            buffer: &mut buffer,
            old: &mut old,
            seen: &mut seen,
            seen_markers: &mut seen_markers,
            counts: &mut counts,
            asked: &mut asked,
            handled: &mut handled,
            equal: &mut equal,
            summaries: &mut summaries,
            differences: &mut differences,
        };
        run.children(doc.root(), 0);
        for ((node, pseudo), entry) in old.pseudos.iter() {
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
        for (node, marker) in old.markers.iter() {
            if seen_markers.contains(node) {
                continue;
            }
            asked += 1;
            handled += 1;
            push_diff(
                &mut differences,
                format!(
                    "{node:?}: old marker {:?} was not asked",
                    marker_name(marker)
                ),
            );
        }
        let mut report = String::from("{");
        let _ = write!(
            report,
            "\"asked\":{asked},\"handled\":{handled},\"equal\":{equal},\"summaries\":{summaries}"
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

fn marker_name(marker: &OldMarker) -> String {
    match marker {
        OldMarker::Text { text, .. } => format!("text {text:?}"),
        OldMarker::Image { .. } => "image".to_owned(),
    }
}

struct Run<'a> {
    doc: &'a Document,
    boxes: &'a BoxTree,
    walker: &'a mut Walker<'a>,
    buffer: &'a mut String,
    old: &'a mut Gathered,
    seen: &'a mut FxHashSet<(NodeId, PseudoElement)>,
    seen_markers: &'a mut FxHashSet<NodeId>,
    counts: &'a mut [u32; REFUSALS.len()],
    asked: &'a mut u32,
    handled: &'a mut u32,
    equal: &'a mut u32,
    summaries: &'a mut u32,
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
            self.leave(node);
            return;
        }
        if flags & HAS_BEFORE != 0 {
            self.pseudo(node, PseudoElement::Before);
        }
        if flags & HAS_MARKER != 0 {
            self.marker(node);
        }
        if &*el.local_name != "textarea" {
            self.children(node, depth + 1);
        }
        if flags & HAS_AFTER != 0 {
            self.pseudo(node, PseudoElement::After);
        }
        self.leave(node);
    }

    fn leave(&mut self, node: NodeId) {
        let summary = self.walker.leave(node);
        if !summary.is_empty() {
            *self.summaries += 1;
        }
    }

    fn marker(&mut self, node: NodeId) {
        self.seen_markers.insert(node);
        let old = self.old.markers.remove(&node);
        *self.asked += 1;
        let result = self.walker.marker(node, self.buffer);
        self.compare_marker(&format!("{node:?}"), result, old);
    }

    fn compare_marker(&mut self, label: &str, result: Marker, old: Option<OldMarker>) {
        match result {
            Marker::Refuse(reason) => self.count_refusal(reason),
            Marker::Nothing => {
                *self.handled += 1;
                match old {
                    None => *self.equal += 1,
                    Some(old) => push_diff(
                        self.differences,
                        format!("{label}: nothing instead of {}", marker_name(&old)),
                    ),
                }
            }
            Marker::Text {
                text,
                style,
                inside,
                kind,
            } => {
                *self.handled += 1;
                let actual = text.slice(self.buffer);
                let expected_style = self.walker.style(style);
                match old {
                    Some(OldMarker::Text {
                        text: old_text,
                        style: old_style,
                        outside,
                        symbol,
                    }) => {
                        let style_same = self.boxes.style_by_id(old_style) == expected_style;
                        let same = old_text == actual
                            && style_same
                            && outside == !inside
                            && symbol == (kind == MarkerKind::Symbol);
                        if same {
                            *self.equal += 1;
                        } else {
                            push_diff(
                                self.differences,
                                format!(
                                    "{label}: marker {actual:?} style {} inside {} kind {kind:?} instead of {old_text:?} style {} inside {} symbol {symbol}",
                                    if style_same { "same" } else { "diff" },
                                    inside,
                                    if style_same { "same" } else { "diff" },
                                    !outside,
                                ),
                            );
                        }
                    }
                    Some(other) => push_diff(
                        self.differences,
                        format!(
                            "{label}: marker {actual:?} instead of {}",
                            marker_name(&other)
                        ),
                    ),
                    None => push_diff(
                        self.differences,
                        format!("{label}: marker {actual:?} with no old marker"),
                    ),
                }
            }
            Marker::Image {
                style,
                inside,
                natural,
            } => {
                *self.handled += 1;
                let expected_style = self.walker.style(style);
                match old {
                    Some(OldMarker::Image {
                        style: old_style,
                        inside: old_inside,
                        natural: old_natural,
                    }) => {
                        let same = self.boxes.style_by_id(old_style) == expected_style
                            && old_inside == inside
                            && old_natural == natural;
                        if same {
                            *self.equal += 1;
                        } else {
                            push_diff(
                                self.differences,
                                format!(
                                    "{label}: marker image style {} inside {inside} instead of style {} inside {old_inside}",
                                    if self.boxes.style_by_id(old_style) == expected_style {
                                        "same"
                                    } else {
                                        "diff"
                                    },
                                    if self.boxes.style_by_id(old_style) == expected_style {
                                        "same"
                                    } else {
                                        "diff"
                                    },
                                ),
                            );
                        }
                    }
                    Some(other) => push_diff(
                        self.differences,
                        format!("{label}: marker image instead of {}", marker_name(&other)),
                    ),
                    None => push_diff(
                        self.differences,
                        format!("{label}: marker image with no old marker"),
                    ),
                }
            }
        }
    }

    fn count_refusal(&mut self, reason: super::generated::Refusal) {
        let index = REFUSALS.iter().position(|r| *r == reason).unwrap_or(0);
        self.counts[index] += 1;
    }

    fn pseudo(&mut self, node: NodeId, pseudo: PseudoElement) {
        let key = (node, pseudo);
        self.seen.insert(key);
        let old = self.old.pseudos.remove(&key);
        *self.asked += 1;
        let result = self.walker.pseudo(node, pseudo, self.buffer);
        let old_is_list = old.as_ref().is_some_and(|entry| entry.is_list_item);
        let mut children = old.unwrap_or(OldPseudo {
            texts: Vec::new(),
            children: Vec::new(),
            split: false,
            is_list_item: false,
        });
        let label = format!("{node:?} {pseudo:?}");
        let marker_asked = old_is_list
            || matches!(
                result.marker,
                Marker::Text { .. } | Marker::Image { .. } | Marker::Refuse(_)
            );
        if marker_asked {
            *self.asked += 1;
            let marker_child = if matches!(
                result.marker,
                Marker::Text { .. } | Marker::Image { .. } | Marker::Refuse(_)
            ) && !children.children.is_empty()
            {
                Some(children.children.remove(0))
            } else {
                None
            };
            self.compare_marker(&label, result.marker, marker_child.and_then(to_old_marker));
        }
        let old_children = if children.children.is_empty() {
            children
                .texts
                .drain(..)
                .map(|t| OldChild::Text {
                    text: t.text,
                    style: t.style,
                    outside: false,
                    symbol: false,
                })
                .collect::<Vec<_>>()
        } else {
            children.children
        };
        self.compare_content(&label, result.content, old_children, children.split);
    }

    fn compare_content(&mut self, label: &str, result: Pseudo, old: Vec<OldChild>, split: bool) {
        match result {
            Pseudo::Refuse(reason) => self.count_refusal(reason),
            Pseudo::Nothing => {
                *self.handled += 1;
                if old.is_empty() && !split {
                    *self.equal += 1;
                } else {
                    push_diff(
                        self.differences,
                        format!("{label}: nothing instead of old children {}", old.len()),
                    );
                }
            }
            Pseudo::Text { text, style } => {
                *self.handled += 1;
                let actual = text.slice(self.buffer);
                let expected_style = self.walker.style(style);
                let matches = old.len() == 1
                    && !split
                    && match &old[0] {
                        OldChild::Text {
                            text: old_text,
                            style: old_style,
                            ..
                        } => {
                            old_text == actual
                                && self.boxes.style_by_id(*old_style) == expected_style
                        }
                        _ => false,
                    };
                if matches {
                    *self.equal += 1;
                } else {
                    push_diff(
                        self.differences,
                        format!(
                            "{label}: {actual:?} style {} instead of {} old children (split {split})",
                            if old.len() == 1
                                && matches!(&old[0], OldChild::Text { style, .. } if self.boxes.style_by_id(*style) == expected_style)
                            {
                                "same"
                            } else {
                                "diff"
                            },
                            old.len(),
                        ),
                    );
                }
            }
        }
    }
}

fn to_old_marker(child: OldChild) -> Option<OldMarker> {
    match child {
        OldChild::Text {
            text,
            style,
            outside,
            symbol,
        } => Some(OldMarker::Text {
            text,
            style,
            outside,
            symbol,
        }),
        OldChild::Image {
            style,
            inside,
            natural,
        } => Some(OldMarker::Image {
            style,
            inside,
            natural,
        }),
        OldChild::Other => None,
    }
}

fn push_diff(differences: &mut Vec<String>, line: String) {
    if differences.len() < MAX_LISTED {
        differences.push(line);
    }
}

fn natural_of(boxes: &BoxTree, id: crate::BoxId) -> NaturalSize {
    let meta = boxes.meta(id);
    NaturalSize {
        width: meta.natural_width,
        height: meta.natural_height,
        aspect_ratio: meta.aspect_ratio,
    }
}

fn is_symbol(style: &crate::style_extract::BoxStyle) -> bool {
    matches!(
        style.list_style_type,
        ListStyleType::Disc
            | ListStyleType::Circle
            | ListStyleType::Square
            | ListStyleType::DisclosureOpen
            | ListStyleType::DisclosureClosed
    )
}

fn is_list_item_element(doc: &Document, node: NodeId) -> bool {
    doc.with_computed_style(node, |cv| cv.get_box().get_display().is_list_item())
        .unwrap_or(false)
}

fn gather(boxes: &BoxTree, doc: &Document) -> Gathered {
    let mut out = Gathered {
        pseudos: FxHashMap::default(),
        markers: FxHashMap::default(),
    };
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
        if node.is_marker_image() {
            if let Some(source) = boxes.generating_pseudo(id) {
                if source.pseudo == PseudoElement::Marker
                    && is_list_item_element(doc, source.origin)
                {
                    let style = boxes.style_by_id(node.style_id);
                    out.markers.insert(
                        source.origin,
                        OldMarker::Image {
                            style: node.style_id,
                            inside: style.position == crate::style_extract::PositionKind::Static,
                            natural: natural_of(boxes, id),
                        },
                    );
                }
            }
            continue;
        }
        if node.kind == BoxKind::Text {
            let Some(text) = boxes.synthetic_text_of(node) else {
                continue;
            };
            let Some(source) = boxes.generating_pseudo(id) else {
                continue;
            };
            if source.pseudo == PseudoElement::Marker {
                if is_list_item_element(doc, source.origin) {
                    out.markers.insert(
                        source.origin,
                        OldMarker::Text {
                            text: text.to_owned(),
                            style: node.style_id,
                            outside: node.is_outside_marker(),
                            symbol: is_symbol(boxes.style_by_id(node.style_id)),
                        },
                    );
                }
                continue;
            }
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
            out.pseudos
                .entry((source.origin, source.pseudo))
                .or_insert_with(|| OldPseudo {
                    texts: Vec::new(),
                    children: Vec::new(),
                    split: false,
                    is_list_item: false,
                })
                .texts
                .push(OldText {
                    text: text.to_owned(),
                    style: node.style_id,
                });
            continue;
        }
        let Some(source) = boxes.pseudo_box(id) else {
            continue;
        };
        if source.pseudo != PseudoElement::Before && source.pseudo != PseudoElement::After {
            continue;
        }
        let style = boxes.style_by_id(node.style_id);
        let is_list_item = style.display == crate::style_extract::DisplayMode::ListItem
            || style.is_inline_list_item();
        let mut entry = OldPseudo {
            texts: Vec::new(),
            children: Vec::new(),
            split: false,
            is_list_item,
        };
        for child in boxes.children(id) {
            let Some(child_node) = boxes.get(child) else {
                continue;
            };
            if child_node.is_marker_image() {
                let style = boxes.style_by_id(child_node.style_id);
                entry.children.push(OldChild::Image {
                    style: child_node.style_id,
                    inside: style.position == crate::style_extract::PositionKind::Static,
                    natural: natural_of(boxes, child),
                });
                continue;
            }
            if child_node.kind == BoxKind::Text {
                if let Some(text) = boxes.synthetic_text_of(child_node) {
                    entry.children.push(OldChild::Text {
                        text: text.to_owned(),
                        style: child_node.style_id,
                        outside: child_node.is_outside_marker(),
                        symbol: is_symbol(boxes.style_by_id(child_node.style_id)),
                    });
                    continue;
                }
            }
            entry.children.push(OldChild::Other);
            entry.split = true;
        }
        out.pseudos.insert((source.origin, source.pseudo), entry);
    }
    out
}
