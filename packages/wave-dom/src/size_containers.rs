// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Size containers: what they measured in the last layout, and which elements have a style that
//! depends on it. Most containers are never asked for their size, and a page grows with every
//! edit, so only those elements are styled again when a container changes.

use std::cell::{Cell, RefCell};

use rustc_hash::{FxHashMap, FxHashSet};
use style::invalidation::element::restyle_hints::RestyleHint;
use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use style::values::computed::ContainerType;

use crate::flat_tree::flat_parent;
use crate::{Damage, Document, NodeId};

#[derive(Debug, Default)]
pub(crate) struct SizeContainers {
    nodes: Vec<NodeId>,
    /// The same nodes as `nodes`, to test membership in constant time.
    node_set: FxHashSet<NodeId>,
    /// Content sizes. A side that queries cannot see is zero, so it never counts as a change.
    sizes: FxHashMap<NodeId, (f32, f32)>,
    /// Elements whose style asked for the size of a container. Can name some that no longer do.
    dependents: FxHashSet<NodeId>,
    /// Styled elements that became a container, so what is inside has not asked for its size.
    new_containers: FxHashSet<NodeId>,
    /// A style resolved outside the traversal asked for a size, and nothing says for whom.
    has_unknown_dependents: bool,
}

/// What one traversal finds out, merged into the document when it is over.
#[derive(Default)]
struct Traversal {
    containers: Vec<NodeId>,
    new_containers: Vec<NodeId>,
    dependents: Vec<NodeId>,
    /// Elements can share a style without matching rules themselves, so the style tells on them.
    dependent_styles: FxHashSet<usize>,
}

thread_local! {
    static TRAVERSAL: RefCell<Traversal> = RefCell::new(Traversal::default());
    static IS_STYLING: Cell<bool> = const { Cell::new(false) };
    static ASKED_FOR_SIZE: Cell<bool> = const { Cell::new(false) };
    static ASKED_ELSEWHERE: Cell<bool> = const { Cell::new(false) };
    static HAS_DEPENDENTS: Cell<bool> = const { Cell::new(false) };
}

/// Forget what a traversal that panicked left behind.
pub(crate) fn begin_traversal() {
    TRAVERSAL.with(|state| *state.borrow_mut() = Traversal::default());
    IS_STYLING.set(false);
    HAS_DEPENDENTS.set(false);
}

pub(crate) fn note_size_lookup() {
    if IS_STYLING.get() {
        ASKED_FOR_SIZE.set(true);
    } else {
        ASKED_ELSEWHERE.set(true);
    }
}

pub(crate) fn begin_element() {
    IS_STYLING.set(true);
    ASKED_FOR_SIZE.set(false);
}

pub(crate) fn end_element(
    node: NodeId,
    old: Option<&ServoArc<ComputedValues>>,
    new: Option<&ServoArc<ComputedValues>>,
) {
    IS_STYLING.set(false);
    let Some(new) = new else {
        return;
    };
    if !ASKED_FOR_SIZE.get()
        && !HAS_DEPENDENTS.get()
        && old.is_some_and(|old| std::ptr::eq(old.get_box(), new.get_box()))
    {
        return;
    }
    let kind = *new.get_box().get_container_type();
    let is_container = kind.is_size_container_type();
    let address = std::ptr::from_ref::<ComputedValues>(new) as usize;
    TRAVERSAL.with(|state| {
        let mut state = state.borrow_mut();
        if ASKED_FOR_SIZE.get() {
            state.dependent_styles.insert(address);
            state.dependents.push(node);
            HAS_DEPENDENTS.set(true);
        } else if state.dependent_styles.contains(&address) {
            state.dependents.push(node);
        }
        if is_container {
            state.containers.push(node);
            if old.is_some_and(|old| *old.get_box().get_container_type() != kind) {
                state.new_containers.push(node);
            }
        }
    });
}

impl Document {
    pub(crate) fn finish_container_traversal(&mut self) {
        let found = TRAVERSAL.with(|state| std::mem::take(&mut *state.borrow_mut()));
        self.prune_size_containers();
        if found.containers.is_empty() && found.dependents.is_empty() {
            return;
        }
        let state = &mut self.rare_doc_mut().size_containers;
        for node in found.containers {
            if state.node_set.insert(node) {
                state.nodes.push(node);
            }
        }
        state.new_containers.extend(found.new_containers);
        state.dependents.extend(found.dependents);
    }

    /// Drop recorded containers that are gone or no longer ask for a size.
    fn prune_size_containers(&mut self) {
        let Some(rare) = self.rare_doc.as_deref_mut() else {
            return;
        };
        let mut nodes = std::mem::take(&mut rare.size_containers.nodes);
        let mut gone = Vec::new();
        // `container_type` reads the document, so the recorded list is held aside meanwhile.
        nodes.retain(|&node| {
            let live = self.container_type(node).is_some();
            if !live {
                gone.push(node);
            }
            live
        });
        let Some(rare) = self.rare_doc.as_deref_mut() else {
            return;
        };
        let state = &mut rare.size_containers;
        state.nodes = nodes;
        for node in gone {
            state.node_set.remove(&node);
            state.sizes.remove(&node);
        }
    }

    fn size_containers(&self) -> Option<&SizeContainers> {
        self.rare_doc.as_deref().map(|rare| &rare.size_containers)
    }

    /// Whether any element has been styled as a size query container.
    pub fn has_size_container(&self) -> bool {
        self.size_containers()
            .is_some_and(|state| !state.nodes.is_empty())
    }

    fn container_type(&self, node: NodeId) -> Option<(ContainerType, bool)> {
        let style = self.primary_styles(node)?;
        let kind = *style.get_box().get_container_type();
        kind.is_size_container_type()
            .then(|| (kind, style.writing_mode.is_horizontal()))
    }

    /// Live size container nodes whose computed style is still a size container.
    pub fn size_container_nodes(&self) -> Vec<NodeId> {
        let nodes = self.size_containers().map(|state| state.nodes.as_slice());
        let nodes = nodes.unwrap_or_default().iter().copied();
        nodes
            .filter(|&node| self.container_type(node).is_some())
            .collect()
    }

    /// Update the laid-out sizes of query containers, returning nodes whose size changed.
    pub fn set_container_sizes(&mut self, sizes: &[(NodeId, f32, f32)]) -> Vec<NodeId> {
        let visible = |&(node, width, height): &(NodeId, f32, f32)| {
            let size = match self.container_type(node) {
                Some((kind, _)) if kind.intersects(ContainerType::SIZE) => (width, height),
                Some((_, true)) => (width, 0.0),
                Some((_, false)) => (0.0, height),
                None => (width, height),
            };
            (node, size)
        };
        let next: FxHashMap<NodeId, (f32, f32)> = sizes.iter().map(visible).collect();
        let Some(rare) = self.rare_doc.as_deref_mut() else {
            return Vec::new();
        };
        let state = &mut rare.size_containers;
        let mut changed = Vec::new();
        for (&node, size) in &next {
            if state.sizes.get(&node) != Some(size) {
                changed.push(node);
            }
        }
        for &node in state.sizes.keys() {
            if !next.contains_key(&node) {
                changed.push(node);
            }
        }
        state.sizes = next;
        changed
    }

    /// Laid-out content size recorded for query container `node`, zero on a side that queries
    /// cannot see.
    pub fn container_size(&self, node: NodeId) -> Option<(f32, f32)> {
        self.size_containers()?.sizes.get(&node).copied()
    }

    /// Ask for new styles where they depend on the size of the `changed` containers. Returns
    /// whether there are any, since without them the page is as it should be.
    pub fn restyle_for_container_sizes(&mut self, changed: &[NodeId]) -> bool {
        let asked_elsewhere = ASKED_ELSEWHERE.replace(false);
        let Some(rare) = self.rare_doc.as_deref_mut() else {
            return false;
        };
        let state = &mut rare.size_containers;
        state.has_unknown_dependents |= asked_elsewhere;
        let is_unknown = state.has_unknown_dependents;
        let new_containers = std::mem::take(&mut state.new_containers);
        let dependents: Vec<NodeId> = state.dependents.iter().copied().collect();
        let mut inside_known = FxHashSet::default();
        let mut restyles = false;
        for node in new_containers {
            self.set_restyle_hint(node, RestyleHint::restyle_subtree());
            restyles = true;
        }
        for &node in changed {
            let is_gone = self.container_size(node).is_none();
            if is_unknown || is_gone {
                self.set_restyle_hint(node, RestyleHint::restyle_subtree());
                restyles = true;
            } else {
                inside_known.insert(node);
            }
        }
        if inside_known.is_empty() {
            return restyles;
        }
        for node in dependents {
            if !self.is_in_document(node) {
                if let Some(rare) = self.rare_doc.as_deref_mut() {
                    rare.size_containers.dependents.remove(&node);
                }
                continue;
            }
            // An element is the container of its own `::before` and `::after`.
            let mut containers = std::iter::successors(Some(node), |&id| flat_parent(self, id));
            if containers.any(|id| inside_known.contains(&id)) {
                self.restyle_element(node);
                restyles = true;
            }
        }
        restyles
    }

    /// Match the rules for one element again. What inherits from it follows if it changes.
    fn restyle_element(&mut self, node: NodeId) {
        let Some(data) = self.stylo_data(node) else {
            return;
        };
        let hint = RestyleHint::RESTYLE_SELF | RestyleHint::RESTYLE_PSEUDOS;
        data.borrow_mut().hint.insert(hint);
        self.mark_node_dirty(node, true, false);
        self.mark_damage(Damage::STYLE);
    }
}

#[cfg(test)]
mod tests {
    use crate::{Document, NamespaceId, NodeId};
    use markup5ever::LocalName;

    const PAGE: &str = "<!doctype html><html><head><style>\
        .c { container-type: inline-size }</style></head>\
        <body id=body><div id=a class=c></div></body></html>";

    fn by_id(doc: &Document, id: &str) -> NodeId {
        doc.get_element_by_id(id).expect("element with the id")
    }

    #[test]
    fn removed_container_is_pruned_and_readded() {
        let mut doc = Document::from_html(PAGE);
        doc.resolve_styles();
        let first = by_id(&doc, "a");
        assert_eq!(doc.size_container_nodes(), vec![first]);

        doc.remove_node(first);
        doc.resolve_styles();
        assert!(doc.size_container_nodes().is_empty());
        assert!(!doc.has_size_container());

        let again = doc.create_element(LocalName::from("div"), NamespaceId::Html, None);
        assert!(doc.set_attr(
            again,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            "c"
        ));
        let body = by_id(&doc, "body");
        doc.append_child(body, again);
        doc.resolve_styles();
        assert_eq!(doc.size_container_nodes(), vec![again]);
    }

    #[test]
    fn a_container_that_loses_and_regains_its_type_restyles_its_content() {
        let mut doc = Document::from_html(
            "<!doctype html><style>#box{width:100px;height:100px}\
             #box.c{container-type:size}#child{color:rgb(0,0,0)}\
             @container (min-width:0px){#child{color:rgb(255,0,0)}}</style>\
             <div id=box class=c><span id=child>x</span></div>",
        );
        let red = style::color::AbsoluteColor::srgb_legacy(255, 0, 0, 1.0);
        let color = |doc: &Document, node| *doc.computed_style(node).expect("style").get_color();
        doc.resolve_styles();
        let container = by_id(&doc, "box");
        let child = by_id(&doc, "child");
        let changed = doc.set_container_sizes(&[(container, 100.0, 100.0)]);
        assert!(!changed.is_empty());
        assert!(doc.restyle_for_container_sizes(&changed));
        doc.resolve_styles();
        assert_eq!(color(&doc, child), red);

        assert!(doc.set_attr(
            container,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            ""
        ));
        doc.resolve_styles();
        assert_ne!(color(&doc, child), red);
        assert!(doc.set_attr(
            container,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            "c"
        ));
        doc.resolve_styles();
        let changed = doc.set_container_sizes(&[(container, 100.0, 100.0)]);
        assert!(!changed.is_empty(), "regaining container-type is a change");
        assert!(doc.restyle_for_container_sizes(&changed));
        doc.resolve_styles();
        assert_eq!(color(&doc, child), red);
    }
}
