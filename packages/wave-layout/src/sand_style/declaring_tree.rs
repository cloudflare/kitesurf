// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use sand::cascade::{
    apply::ResolveEnv, declaring_tree as sand_tree, rule_index::RuleIndex, DeclaredTree,
};
use sand::dom::{DomView, NodeId as SandNodeId};
use sand::limits::StyleLimits;
use sand::properties::{property_meta, PropertyId};
use sand::selectors::PseudoElement;
use wave_dom::{sand_dom::SandDom, Document, NodeId};

/// The tree that declares `property` for `node` in the document's current rule index.
pub fn declaring_tree_of(
    doc: &Document,
    node: NodeId,
    pseudo: Option<PseudoElement>,
    property: PropertyId,
) -> NodeId {
    let dom = SandDom::new(doc);
    let env = sand::cascade::resolve_env(&dom, &sand::dom::DefaultFontMetrics);
    let index = doc.rule_index();
    let limits = StyleLimits::default();
    declaring_tree(doc, &index, node, pseudo, property, env, &limits)
}

pub fn declaring_tree(
    doc: &Document,
    index: &RuleIndex,
    node: NodeId,
    pseudo: Option<PseudoElement>,
    property: PropertyId,
    env: ResolveEnv,
    limits: &StyleLimits,
) -> NodeId {
    let dom = SandDom::new(doc);
    let wave = |id: SandNodeId| {
        let gen = doc.node_slot_generation(id.0).unwrap_or(1);
        NodeId::from_parts(id.0, gen).unwrap_or(doc.root())
    };
    let mut state = Some((SandNodeId(node.index()), pseudo));
    while let Some((id, ask)) = state {
        state = match sand_tree(&dom, index, id, ask, property, env, limits) {
            DeclaredTree::Tree(tree) => return tree.map_or(doc.root(), wave),
            DeclaredTree::NotDeclared if ask.is_none() && !property_meta(property).inherited => {
                return doc.root();
            }
            _ if ask.is_some() => Some((id, None)),
            _ => dom.flat_parent(id).map(|parent| (parent, None)),
        };
    }
    doc.root()
}

#[cfg(test)]
mod tests;
