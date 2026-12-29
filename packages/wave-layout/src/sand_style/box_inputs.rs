// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Twins of the style reads that box construction makes, over Sand styles.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use sand::cascade::{apply::ResolveEnv, rule_index::RuleIndex, DocumentStyles};
use sand::computed::bg_filters::BgImage;
use sand::computed::{
    BorderStyle, DisplayMode as SandDisplay, FloatSide as SandFloat,
    ListStyleType as SandListStyleType, PositionKind as SandPosition, StyleId, StylePool,
    Visibility as SandVisibility,
};
use sand::dom::{DomView, NodeId as SandNodeId};
use sand::limits::StyleLimits;
use sand::properties::ext::ExtValue;
use sand::properties::PropertyId;
use sand::selectors::PseudoElement;
use wave_dom::{flat_tree::flat_parent, Document, NaturalSize, NodeId};

use super::box_style;
use crate::counters::CounterOp;
use crate::style_extract::{DisplayMode, ListStyleType};

pub fn display(pool: &StylePool, style: StyleId) -> DisplayMode {
    box_style(pool, style).display
}

pub fn element_display(pool: &StylePool, style: StyleId) -> (bool, bool) {
    let display = pool.get(style).display;
    let item = matches!(
        display.as_str(),
        "list-item" | "flow-root list-item" | "inline list-item" | "inline flow-root list-item"
    );
    (display == SandDisplay::None, item)
}

pub fn in_flow(pool: &StylePool, style: StyleId) -> bool {
    let box_ = pool.get(style);
    box_.position == SandPosition::Static
        && box_.float == SandFloat::None
        && !content_visibility_auto(pool, style)
}

pub fn content_visibility_auto(pool: &StylePool, style: StyleId) -> bool {
    ext_keyword(pool, style, PropertyId::ContentVisibility) == Some("auto")
}

fn ext_keyword(pool: &StylePool, style: StyleId, prop: PropertyId) -> Option<&'static str> {
    match pool.ext_value(pool.get(style).ext, prop) {
        Some(ExtValue::Keyword(word)) => Some(*word),
        _ => None,
    }
}

fn counter_items(pool: &StylePool, style: StyleId, prop: PropertyId) -> Option<&[ExtValue]> {
    match pool.ext_value(pool.get(style).ext, prop) {
        Some(ExtValue::List { items, .. }) => Some(items),
        _ => None,
    }
}

pub fn has_counters(pool: &StylePool, style: StyleId) -> bool {
    [
        PropertyId::CounterReset,
        PropertyId::CounterIncrement,
        PropertyId::CounterSet,
    ]
    .into_iter()
    .any(|prop| counter_items(pool, style, prop).is_some())
}

pub fn counter_ops(pool: &StylePool, style: StyleId) -> Vec<CounterOp> {
    let mut ops = Vec::new();
    push_counter_ops(pool, style, PropertyId::CounterReset, &mut ops);
    push_counter_ops(pool, style, PropertyId::CounterIncrement, &mut ops);
    push_counter_ops(pool, style, PropertyId::CounterSet, &mut ops);
    ops
}

fn push_counter_ops(pool: &StylePool, style: StyleId, prop: PropertyId, ops: &mut Vec<CounterOp>) {
    let Some(items) = counter_items(pool, style, prop) else {
        return;
    };
    let mut index = 0usize;
    while index < items.len() {
        let (name, reversed) = match &items[index] {
            ExtValue::Ident(name) => (name.as_ref(), false),
            ExtValue::Func {
                name: "reversed",
                args,
            } => match args.as_ref() {
                ExtValue::Ident(name) => (name.as_ref(), true),
                _ => {
                    index += 1;
                    continue;
                }
            },
            _ => {
                index += 1;
                continue;
            }
        };
        index += 1;
        let value = match items.get(index) {
            Some(ExtValue::Integer(value)) => {
                index += 1;
                *value
            }
            _ if prop == PropertyId::CounterIncrement => 1,
            _ => 0,
        };
        let name = name.to_owned();
        let op = match prop {
            PropertyId::CounterReset => CounterOp::Reset {
                name,
                value,
                reversed,
            },
            PropertyId::CounterIncrement => CounterOp::Increment { name, delta: value },
            _ => CounterOp::Set { name, value },
        };
        ops.push(op);
    }
}

pub fn quotes(pool: &StylePool, style: StyleId) -> Vec<(String, String)> {
    let Some(ExtValue::List { items, .. }) =
        pool.ext_value(pool.get(style).ext, PropertyId::Quotes)
    else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for item in items.iter() {
        if let ExtValue::List { items: pair, .. } = item {
            if let [ExtValue::Str(open), ExtValue::Str(close)] = pair.as_ref() {
                pairs.push((open.to_string(), close.to_string()));
            }
        }
    }
    pairs
}

pub fn has_native_appearance(pool: &StylePool, style: StyleId) -> bool {
    !matches!(
        ext_keyword(pool, style, PropertyId::Appearance),
        None | Some("none")
    )
}

pub fn is_base_select_appearance(pool: &StylePool, style: StyleId) -> bool {
    matches!(
        ext_keyword(pool, style, PropertyId::Appearance),
        Some("base" | "base-select")
    )
}

pub fn field_sizing_content(pool: &StylePool, style: StyleId) -> bool {
    ext_keyword(pool, style, PropertyId::FieldSizing) == Some("content")
}

pub fn unicode_bidi(pool: &StylePool, style: StyleId) -> &'static str {
    ext_keyword(pool, style, PropertyId::UnicodeBidi).unwrap_or("normal")
}

pub fn visibility_collapse(pool: &StylePool, style: StyleId) -> bool {
    pool.paint(pool.get(style).paint).visibility == SandVisibility::Collapse
}

#[derive(Clone, Copy)]
pub struct TableEdge {
    pub width: f32,
    pub style_rank: u8,
    pub hidden: bool,
}

pub fn table_edges(pool: &StylePool, style: StyleId) -> [TableEdge; 4] {
    let box_ = pool.get(style);
    let paint = pool.paint(box_.paint);
    let mut edges = [TableEdge {
        width: 0.0,
        style_rank: 0,
        hidden: false,
    }; 4];
    for (edge, (&width, &kind)) in edges
        .iter_mut()
        .zip(box_.border_width.iter().zip(paint.border_style.iter()))
    {
        *edge = table_edge(width, kind);
    }
    edges
}

fn table_edge(width: f32, style: BorderStyle) -> TableEdge {
    use BorderStyle::*;
    let rank = match style {
        Hidden => {
            return TableEdge {
                width: 0.0,
                style_rank: 9,
                hidden: true,
            }
        }
        Double => 8,
        Solid => 7,
        Dashed => 6,
        Dotted => 5,
        Ridge => 4,
        Outset => 3,
        Groove => 2,
        Inset => 1,
        _ => 0,
    };
    let width = if rank == 0 { 0.0 } else { width.max(0.0) };
    TableEdge {
        width,
        style_rank: rank,
        hidden: false,
    }
}

pub fn marker_image_size(doc: &Document, pool: &StylePool, style: StyleId) -> Option<NaturalSize> {
    let b = pool.get(style);
    let Some(ExtValue::Image(img)) = pool.ext_value(b.ext, PropertyId::ListStyleImage) else {
        return None;
    };
    match img.as_ref() {
        BgImage::Url(url) => doc.marker_image_size(url),
        BgImage::None => None,
        _ => Some(NaturalSize::default()),
    }
}

pub fn list_style_type(pool: &StylePool, style: StyleId) -> (ListStyleType, Option<String>) {
    let rare = pool.rare_layout(pool.get(style).rare_layout);
    let name = if rare.list_style_name.is_empty() {
        match rare.list_style_type {
            SandListStyleType::None => None,
            other => Some(other.as_str().to_owned()),
        }
    } else {
        Some(pool.atom_text(rare.list_style_name).to_owned())
    };
    (box_style(pool, style).list_style_type(), name)
}

pub fn pseudo_style(
    styles: &DocumentStyles,
    node: NodeId,
    pseudo: PseudoElement,
) -> Option<StyleId> {
    styles.pseudo_style_for(node.index() as usize, pseudo)
}

pub fn has_generated_pseudo(styles: &DocumentStyles, node: NodeId) -> bool {
    pseudo_style(styles, node, PseudoElement::Before).is_some()
        || pseudo_style(styles, node, PseudoElement::After).is_some()
}

pub struct PseudoResolver<'a, D: DomView> {
    pub styles: &'a mut DocumentStyles,
    pub dom: &'a D,
    pub index: &'a RuleIndex,
    pub env: ResolveEnv<'a>,
    pub limits: &'a StyleLimits,
}

impl<D: DomView> PseudoResolver<'_, D> {
    pub fn probe(&mut self, node: NodeId, pseudo: PseudoElement) -> Option<StyleId> {
        if let Some(style) = pseudo_style(self.styles, node, pseudo) {
            return Some(style);
        }
        let parent = self.styles.style_for(node.index() as usize);
        self.probe_with_parent(node, pseudo, parent)
    }

    pub fn probe_with_parent(
        &mut self,
        node: NodeId,
        pseudo: PseudoElement,
        parent: StyleId,
    ) -> Option<StyleId> {
        self.styles.pseudo_style_with_parent(
            self.dom,
            self.index,
            SandNodeId(node.index()),
            pseudo,
            parent,
            self.env,
            self.limits,
        )
    }

    pub fn first_line(&mut self, node: NodeId) -> Option<StyleId> {
        self.probe(node, PseudoElement::FirstLine)
    }

    pub fn first_letter(&mut self, node: NodeId) -> Option<StyleId> {
        self.probe(node, PseudoElement::FirstLetter)
    }

    pub fn reparented(
        &mut self,
        doc: &Document,
        origin: NodeId,
        target: Option<NodeId>,
        pseudo: StyleId,
        element: NodeId,
        cache: &mut FxHashMap<NodeId, StyleId>,
    ) -> Option<StyleId> {
        let mut pending: SmallVec<[NodeId; 8]> = SmallVec::new();
        let mut current = element;
        let mut style = loop {
            if current == origin || Some(current) == target {
                break pseudo;
            }
            if let Some(&known) = cache.get(&current) {
                break known;
            }
            pending.push(current);
            current = flat_parent(doc, current)?;
        };
        while let Some(node) = pending.pop() {
            style = self.styles.style_with_parent(
                self.dom,
                self.index,
                SandNodeId(node.index()),
                style,
                self.env,
                self.limits,
            );
            cache.insert(node, style);
        }
        Some(style)
    }
}

/// The Sand twin of `PseudoSource`: the element, its pseudo-element and what it inherits from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SandPseudoSource {
    pub origin: NodeId,
    pub pseudo: PseudoElement,
    pub parent: Option<(NodeId, Option<PseudoElement>)>,
}

impl<D: DomView> PseudoResolver<'_, D> {
    /// The style of `source`, the twin of `PseudoSource::style`.
    pub fn source_style(&mut self, source: &SandPseudoSource) -> Option<StyleId> {
        let parent = source.parent.and_then(|(node, pseudo)| match pseudo {
            Some(pseudo) => self.probe(node, pseudo),
            None => Some(self.styles.style_for(node.index() as usize)),
        });
        match parent {
            Some(parent) => self.probe_with_parent(source.origin, source.pseudo, parent),
            None => self.probe(source.origin, source.pseudo),
        }
    }
}

#[cfg(test)]
mod tests;
