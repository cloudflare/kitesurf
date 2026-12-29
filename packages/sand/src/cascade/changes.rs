// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Batched incremental restyles and change reporting.

#![forbid(unsafe_code)]

use rustc_hash::FxHashMap;

use crate::cascade::apply::ResolveEnv;
use crate::computed::StyleId;
use crate::dom::{DomView, ElementState, NodeId};
use crate::limits::StyleLimits;
use crate::selectors::{InvalidationScope, PseudoElement};

use super::{
    auto_direction_root, scan_doc_presence, sibling_index_and_count, sweep_pseudo_styles_if_needed,
    widen_dir_root, DocumentStyles, Resolver, RestyleCache, RuleIndex,
};

/// One arbitrary DOM change between two style passes.
#[derive(Clone, Copy, Debug)]
pub enum DomChange<'a> {
    Class { node: NodeId, name: &'a str },
    Id { node: NodeId, name: &'a str },
    Attr { node: NodeId, name: &'a str },
    State { node: NodeId, states: ElementState },
    Children { parent: NodeId },
    Text { parent: NodeId },
    Subtree { node: NodeId },
}

/// One node or pseudo-element whose resolved style changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Restyled {
    pub node: NodeId,
    pub pseudo: Option<PseudoElement>,
    pub old: StyleId,
    pub new: StyleId,
}

fn change_scope<D: DomView>(
    dom: &D,
    index: &RuleIndex,
    change: DomChange<'_>,
) -> (NodeId, InvalidationScope) {
    let features = index.feature_set();
    match change {
        DomChange::Class { node, name } => {
            let mut scope = features.scope_for_class(name);
            scope.merge(features.scope_for_attr("class"));
            (node, scope)
        }
        DomChange::Id { node, name } => {
            let mut scope = features.scope_for_id(name);
            scope.merge(features.scope_for_attr("id"));
            (node, scope)
        }
        DomChange::Attr { node, name } => (
            node,
            DocumentStyles::attr_change_scope(dom, index, node, name),
        ),
        DomChange::State { node, states } => (node, index.state_scope(states)),
        DomChange::Children { parent } => {
            let mut scope = InvalidationScope {
                self_dirty: true,
                descendants: true,
                ..InvalidationScope::default()
            };
            if index.has_empty_rules {
                scope.siblings = true;
            }
            if index.has_has_rules || index.has_dir_rules {
                scope.document = true;
            }
            (parent, scope)
        }
        DomChange::Text { parent } => {
            let mut scope = InvalidationScope::default();
            if index.has_empty_rules {
                scope.self_dirty = true;
            }
            if index.has_has_rules || index.has_dir_rules {
                scope.document = true;
            }
            (parent, scope)
        }
        DomChange::Subtree { node } => {
            let root = if index.has_has_rules {
                dom.root()
            } else if index.has_dir_rules {
                widen_dir_root(dom, node)
            } else {
                auto_direction_root(dom, node)
            };
            let mut scope = InvalidationScope {
                self_dirty: true,
                descendants: true,
                ..InvalidationScope::default()
            };
            if root == dom.root() {
                scope.document = true;
            }
            (root, scope)
        }
    }
}

fn prune_covered<D: DomView>(
    dom: &D,
    roots: Vec<(NodeId, InvalidationScope)>,
) -> Vec<(NodeId, InvalidationScope)> {
    let mut kept: Vec<(NodeId, InvalidationScope)> = Vec::new();
    for (node, scope) in roots {
        let mut ancestor = dom.parent(node);
        let mut covered = false;
        while let Some(parent) = ancestor {
            if let Some((_, parent_scope)) = kept.iter().find(|(kept_node, _)| *kept_node == parent)
            {
                if parent_scope.descendants || parent_scope.parent_children {
                    covered = true;
                    break;
                }
            }
            ancestor = dom.parent(parent);
        }
        if !covered {
            kept.push((node, scope));
        }
    }
    kept
}

fn diff_styles<D: DomView>(
    dom: &D,
    old_nodes: &[StyleId],
    old_pseudos: &FxHashMap<(u32, PseudoElement), StyleId>,
    styles: &DocumentStyles,
    out: &mut Vec<Restyled>,
) {
    for index in 0..dom.node_count() {
        let old = old_nodes.get(index).copied().unwrap_or(StyleId::INITIAL);
        let new = styles.style_for(index);
        if old != new {
            out.push(Restyled {
                node: NodeId(index as u32),
                pseudo: None,
                old,
                new,
            });
        }
    }
    let mut keys: Vec<(u32, PseudoElement)> = old_pseudos
        .keys()
        .chain(styles.pseudo_styles.keys())
        .copied()
        .collect();
    keys.sort_unstable_by_key(|&(node, pseudo)| (node, pseudo as u8));
    keys.dedup();
    for (node, pseudo) in keys {
        let old = old_pseudos
            .get(&(node, pseudo))
            .copied()
            .unwrap_or(StyleId::INITIAL);
        let new = styles
            .pseudo_styles
            .get(&(node, pseudo))
            .copied()
            .unwrap_or(StyleId::INITIAL);
        if old != new {
            out.push(Restyled {
                node: NodeId(node),
                pseudo: Some(pseudo),
                old,
                new,
            });
        }
    }
}

impl DocumentStyles {
    /// Restyles after a batch of DOM changes and reports each changed style.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_changes<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        changes: &[DomChange<'_>],
        env: ResolveEnv,
        limits: &StyleLimits,
        restyled: &mut Vec<Restyled>,
    ) {
        restyled.clear();
        let mut scopes: FxHashMap<NodeId, InvalidationScope> = FxHashMap::default();
        for &change in changes {
            let (node, scope) = change_scope(dom, index, change);
            if scope != InvalidationScope::default() {
                scopes.entry(node).or_default().merge(scope);
            }
        }
        if scopes.is_empty() && !self.poisoned {
            return;
        }
        let old_nodes = self.node_styles.clone();
        let old_pseudos = self.pseudo_styles.clone();
        let document = self.poisoned || scopes.values().any(|scope| scope.document);
        let roots = if document {
            Vec::new()
        } else {
            let mut roots: Vec<_> = scopes.into_iter().collect();
            roots.sort_unstable_by_key(|&(node, _)| node.as_usize());
            prune_covered(dom, roots)
        };
        self.poisoned = true;
        let cache = {
            let slot = &mut self.restyle_cache.0;
            let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
            let index_id = boxed.index_id;
            let mut cache = std::mem::take(&mut **boxed);
            cache.index_id = index_id;
            cache
        };
        let mut resolver = if document {
            Resolver::new_with_presence_cached(
                dom,
                index,
                limits,
                env,
                dom.is_quirks_mode(),
                scan_doc_presence(dom),
                cache,
            )
        } else {
            Resolver::new_incremental_cached(
                dom,
                index,
                limits,
                env,
                dom.is_quirks_mode(),
                Some(cache),
            )
        };
        if document {
            resolver.restyle_from(dom.root(), self);
        } else {
            for (node, scope) in roots {
                if scope.parent_children {
                    resolver.restyle_from(dom.parent(node).unwrap_or(node), self);
                    continue;
                }
                let known = resolver
                    .saw_sibling_value
                    .then(|| sibling_index_and_count(dom, node));
                resolver.restyle_siblings_with(
                    node,
                    self,
                    known,
                    scope.siblings,
                    scope.next_siblings,
                    !scope.descendants,
                );
            }
        }
        let slot = &mut self.restyle_cache.0;
        let boxed = slot.get_or_insert_with(|| Box::new(RestyleCache::default()));
        **boxed = resolver.into_restyle_cache();
        self.poisoned = false;
        sweep_pseudo_styles_if_needed(dom, self);
        diff_styles(dom, &old_nodes, &old_pseudos, self, restyled);
    }

    /// Drops the old pool generation after callers have read `Restyled::old` ids.
    pub fn compact_if_needed<D: DomView>(
        &mut self,
        dom: &D,
        index: &RuleIndex,
        env: ResolveEnv,
        limits: &StyleLimits,
    ) -> usize {
        if !self.pool.over_retained_limit() {
            return 0;
        }
        let visited = self.full_restyle_fresh(dom, index, limits, env);
        self.pseudo_sweep_at = self.pseudo_styles.len();
        visited
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cascade::{build_rule_index, resolve_document, resolve_env};
    use crate::computed::StylePool;
    use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};
    use crate::limits::SandConfig;

    struct Env {
        config: SandConfig,
        media: DefaultMediaEnv,
        fonts: DefaultFontMetrics,
    }

    fn env() -> Env {
        Env {
            config: SandConfig::default(),
            media: DefaultMediaEnv::default(),
            fonts: DefaultFontMetrics,
        }
    }

    const COMPARED_PROPS: [&str; 8] = [
        "color",
        "display",
        "padding-top",
        "margin-left",
        "width",
        "font-size",
        "background-color",
        "content",
    ];

    fn same_one(lp: &StylePool, ls: StyleId, rp: &StylePool, rs: StyleId) -> bool {
        COMPARED_PROPS
            .iter()
            .all(|prop| lp.serialize_property(ls, prop) == rp.serialize_property(rs, prop))
    }

    fn describe_style(pool: &StylePool, style: StyleId) -> String {
        COMPARED_PROPS
            .iter()
            .map(|prop| format!("{prop}: {:?}", pool.serialize_property(style, prop)))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The nodes connected to the root, in tree order.
    fn reachable(dom: &TestDom) -> Vec<NodeId> {
        let mut nodes = Vec::new();
        let mut stack = vec![dom.root()];
        while let Some(node) = stack.pop() {
            nodes.push(node);
            let mut children = Vec::new();
            let mut child = dom.first_child(node);
            while let Some(id) = child {
                children.push(id);
                child = dom.next_sibling(id);
            }
            stack.extend(children.into_iter().rev());
        }
        nodes
    }

    fn first_difference(
        dom: &TestDom,
        left: &DocumentStyles,
        right: &DocumentStyles,
    ) -> Option<(NodeId, Option<PseudoElement>, String, String)> {
        for node in reachable(dom) {
            let index = node.as_usize();
            let left_style = left.style_for(index);
            let right_style = right.style_for(index);
            if !same_one(&left.pool, left_style, &right.pool, right_style) {
                return Some((
                    node,
                    None,
                    describe_style(&left.pool, left_style),
                    describe_style(&right.pool, right_style),
                ));
            }
            for pseudo in [
                PseudoElement::Before,
                PseudoElement::After,
                PseudoElement::Marker,
            ] {
                match (
                    left.pseudo_style_for(index, pseudo),
                    right.pseudo_style_for(index, pseudo),
                ) {
                    (None, None) => {}
                    (Some(a), Some(b)) if same_one(&left.pool, a, &right.pool, b) => {}
                    (a, b) => {
                        let show = |pool: &StylePool, style: Option<StyleId>| match style {
                            Some(style) => describe_style(pool, style),
                            None => "none".to_owned(),
                        };
                        return Some((
                            node,
                            Some(pseudo),
                            show(&left.pool, a),
                            show(&right.pool, b),
                        ));
                    }
                }
            }
        }
        None
    }

    fn same_styles(dom: &TestDom, left: &DocumentStyles, right: &DocumentStyles) -> bool {
        first_difference(dom, left, right).is_none()
    }

    fn restyle(
        dom: &TestDom,
        styles: &mut DocumentStyles,
        css: &str,
        changes: &[DomChange<'_>],
        env: &Env,
    ) -> Vec<Restyled> {
        let sheets = [css];
        let index = build_rule_index(
            &env.config.ua_stylesheet,
            &sheets,
            &env.media,
            &env.config.limits,
        );
        let resolve = resolve_env(&env.media, &env.fonts);
        let mut out = Vec::new();
        styles.apply_changes(dom, &index, changes, resolve, &env.config.limits, &mut out);
        let fresh = resolve_document(dom, &env.media, &env.fonts, &env.config, &sheets);
        assert!(
            same_styles(dom, styles, &fresh),
            "incremental differs from fresh"
        );
        out
    }

    #[test]
    fn class_id_attr_and_state_changes_report_and_match_fresh() {
        let e = env();
        let mut dom = TestDom::new();
        let root = dom.root();
        let node = dom.create_element("div");
        dom.set_attr(node, "class", "b");
        dom.append_child(root, node);
        let css = ".a { color: red } .a .b { color: blue } \
                   .a::before { content: \"x\"; color: green } #x { padding-top: 3px } \
                   [data-x=y] { margin-left: 4px } div:hover { background-color: rgb(1, 2, 3) }";
        let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
        dom.set_attr(node, "class", "b a");
        let out = restyle(
            &dom,
            &mut styles,
            css,
            &[DomChange::Class { node, name: "a" }],
            &e,
        );
        assert!(out
            .iter()
            .any(|r| r.node == node && r.pseudo == Some(PseudoElement::Before)));
        dom.set_attr(node, "id", "x");
        let out = restyle(
            &dom,
            &mut styles,
            css,
            &[DomChange::Id { node, name: "x" }],
            &e,
        );
        assert!(out.iter().any(|r| r.node == node && r.pseudo.is_none()));
        dom.set_attr(node, "data-x", "y");
        let out = restyle(
            &dom,
            &mut styles,
            css,
            &[DomChange::Attr {
                node,
                name: "data-x",
            }],
            &e,
        );
        assert!(out.iter().any(|r| r.node == node && r.pseudo.is_none()));
        dom.set_state(node, ElementState::HOVER);
        let out = restyle(
            &dom,
            &mut styles,
            css,
            &[DomChange::State {
                node,
                states: ElementState::HOVER,
            }],
            &e,
        );
        assert!(out.iter().any(|r| r.node == node && r.pseudo.is_none()));
    }

    #[test]
    fn irrelevant_changes_restyle_nothing() {
        let e = env();
        let mut dom = TestDom::new();
        let root = dom.root();
        let node = dom.create_element("div");
        dom.append_child(root, node);
        let css = ".other { color: red } div:focus { color: blue }";
        let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
        dom.set_attr(node, "class", "a");
        dom.set_attr(node, "id", "x");
        dom.set_attr(node, "data-z", "y");
        dom.set_state(node, ElementState::HOVER);
        let changes = [
            DomChange::Class { node, name: "a" },
            DomChange::Id { node, name: "x" },
            DomChange::Attr {
                node,
                name: "data-z",
            },
            DomChange::State {
                node,
                states: ElementState::HOVER,
            },
        ];
        let out = restyle(&dom, &mut styles, css, &changes, &e);
        assert!(out.is_empty(), "unexpected restyles: {out:?}");
    }

    #[test]
    fn children_text_and_subtree_changes_report_and_match_fresh() {
        let e = env();
        let mut dom = TestDom::new();
        let root = dom.root();
        let parent = dom.create_element("div");
        dom.set_attr(parent, "class", "p");
        dom.append_child(root, parent);
        let css = ".p > span { color: red } .p:empty { padding-top: 5px } \
                   .p:has(> span) { margin-left: 3px }";
        let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
        let child = dom.create_element("span");
        dom.append_child(parent, child);
        let out = restyle(
            &dom,
            &mut styles,
            css,
            &[DomChange::Children { parent }],
            &e,
        );
        assert!(out
            .iter()
            .any(|r| r.node == child && r.pseudo.is_none() && r.old == StyleId::INITIAL));
        let out = restyle(
            &dom,
            &mut styles,
            css,
            &[DomChange::Subtree { node: parent }],
            &e,
        );
        assert!(out.is_empty());
        let empty = dom.create_element("div");
        dom.set_attr(empty, "class", "p");
        dom.append_child(root, empty);
        restyle(
            &dom,
            &mut styles,
            css,
            &[DomChange::Children { parent: root }],
            &e,
        );
        let text = dom.create_text("hi");
        dom.append_child(empty, text);
        let out = restyle(
            &dom,
            &mut styles,
            css,
            &[DomChange::Text { parent: empty }],
            &e,
        );
        assert!(out
            .iter()
            .any(|r| r.node == empty && r.pseudo.is_none() && r.old != r.new));
    }

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, limit: usize) -> usize {
            let mut value = self.0;
            value ^= value << 13;
            value ^= value >> 7;
            value ^= value << 17;
            self.0 = value;
            (value % limit as u64) as usize
        }
    }

    #[derive(Clone)]
    struct NodeSpec {
        tag: &'static str,
        parent: usize,
        classes: Vec<&'static str>,
        state: ElementState,
        text: Option<&'static str>,
        alive: bool,
    }

    fn build(specs: &[NodeSpec]) -> TestDom {
        let mut dom = TestDom::new();
        // Every step rebuilds the DOM, and the restyle cache needs the same atom ids each time.
        for name in ["div", "span", "p", "a", "b", "c"] {
            dom.atoms.intern(name);
        }
        let mut ids = vec![dom.root()];
        for spec in specs {
            let id = if let Some(text) = spec.text {
                dom.create_text(text)
            } else {
                let id = dom.create_element(spec.tag);
                if !spec.classes.is_empty() {
                    dom.set_attr(id, "class", &spec.classes.join(" "));
                }
                dom.set_state(id, spec.state);
                id
            };
            ids.push(id);
        }
        let mut live = vec![true];
        for spec in specs {
            let parent_live = live.get(spec.parent).copied().unwrap_or(false);
            live.push(spec.alive && parent_live);
        }
        for (offset, spec) in specs.iter().enumerate() {
            if live[offset + 1] {
                dom.append_child(ids[spec.parent], ids[offset + 1]);
            }
        }
        dom
    }

    const RANDOM_CSS: &str = "div + span { color: rgb(1, 2, 3) } \
        div ~ p { color: rgb(4, 5, 6) } div:nth-child(2) { padding-top: 2px } \
        span:nth-last-child(1) { margin-left: 3px } div:empty { background-color: rgb(7, 8, 9) } \
        div:has(> span) { color: rgb(10, 11, 12) } .a .b { font-size: 20px } \
        .a > .c { width: 30px } div:hover { color: rgb(13, 14, 15) } .b:hover { display: flex }";

    #[test]
    fn random_changes_match_fresh() {
        let e = env();
        for seed in 0..200u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let mut specs: Vec<NodeSpec> = Vec::new();
            let count = 3 + rng.below(4);
            for _ in 0..count {
                let parent = rng.below(specs.len() + 1);
                let tag = ["div", "span", "p"][rng.below(3)];
                let classes: Vec<&'static str> = ["a", "b", "c"]
                    .into_iter()
                    .filter(|_| rng.below(4) == 0)
                    .collect();
                let state = if rng.below(4) == 0 {
                    ElementState::HOVER
                } else {
                    ElementState::EMPTY
                };
                specs.push(NodeSpec {
                    tag,
                    parent,
                    classes,
                    state,
                    text: None,
                    alive: true,
                });
            }
            for _ in 0..1 + rng.below(2) {
                let parent = rng.below(specs.len() + 1);
                specs.push(NodeSpec {
                    tag: "span",
                    parent,
                    classes: Vec::new(),
                    state: ElementState::EMPTY,
                    text: Some("hi"),
                    alive: true,
                });
            }
            let mut dom = build(&specs);
            let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[RANDOM_CSS]);
            let index = build_rule_index(
                &e.config.ua_stylesheet,
                &[RANDOM_CSS],
                &e.media,
                &e.config.limits,
            );
            let resolve = resolve_env(&e.media, &e.fonts);
            for step in 0..4 {
                let elements: Vec<usize> = (0..specs.len())
                    .filter(|&i| specs[i].alive && specs[i].text.is_none())
                    .collect();
                let mut changes: Vec<DomChange<'static>> = Vec::new();
                match rng.below(6) {
                    0 => {
                        let i = elements[rng.below(elements.len())];
                        let class = ["a", "b", "c"][rng.below(3)];
                        if let Some(pos) = specs[i].classes.iter().position(|&c| c == class) {
                            specs[i].classes.remove(pos);
                        } else {
                            specs[i].classes.push(class);
                        }
                        changes.push(DomChange::Class {
                            node: NodeId((i + 1) as u32),
                            name: class,
                        });
                    }
                    1 => {
                        let i = elements[rng.below(elements.len())];
                        let old = specs[i].state;
                        specs[i].state = if old == ElementState::HOVER {
                            ElementState::EMPTY
                        } else {
                            ElementState::HOVER
                        };
                        changes.push(DomChange::State {
                            node: NodeId((i + 1) as u32),
                            states: old.union(specs[i].state),
                        });
                    }
                    2 => {
                        let parent = if rng.below(2) == 0 {
                            0
                        } else {
                            elements[rng.below(elements.len())] + 1
                        };
                        let tag = ["div", "span", "p"][rng.below(3)];
                        let classes = if rng.below(2) == 0 {
                            vec!["b"]
                        } else {
                            Vec::new()
                        };
                        specs.push(NodeSpec {
                            tag,
                            parent,
                            classes,
                            state: ElementState::EMPTY,
                            text: None,
                            alive: true,
                        });
                        changes.push(DomChange::Children {
                            parent: NodeId(parent as u32),
                        });
                    }
                    3 => {
                        let i = elements[rng.below(elements.len())];
                        let parent = specs[i].parent;
                        specs[i].alive = false;
                        changes.push(DomChange::Children {
                            parent: NodeId(parent as u32),
                        });
                    }
                    4 => {
                        let i = elements[rng.below(elements.len())];
                        let old_parent = specs[i].parent;
                        let choices: Vec<usize> = (0..=i)
                            .filter(|&p| {
                                p == 0
                                    || specs
                                        .get(p - 1)
                                        .is_some_and(|s| s.alive && s.text.is_none())
                            })
                            .collect();
                        let new_parent = choices[rng.below(choices.len())];
                        specs[i].parent = new_parent;
                        changes.push(DomChange::Children {
                            parent: NodeId(old_parent as u32),
                        });
                        if new_parent != old_parent {
                            changes.push(DomChange::Children {
                                parent: NodeId(new_parent as u32),
                            });
                        }
                    }
                    _ => {
                        let texts: Vec<usize> = (0..specs.len())
                            .filter(|&i| specs[i].text.is_some() && specs[i].alive)
                            .collect();
                        if texts.is_empty() {
                            continue;
                        }
                        let i = texts[rng.below(texts.len())];
                        specs[i].text = Some(if specs[i].text == Some("hi") {
                            "123"
                        } else {
                            "hi"
                        });
                        changes.push(DomChange::Text {
                            parent: NodeId(specs[i].parent as u32),
                        });
                    }
                }
                dom = build(&specs);
                let mut out = Vec::new();
                styles.apply_changes(&dom, &index, &changes, resolve, &e.config.limits, &mut out);
                let fresh = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[RANDOM_CSS]);
                if let Some((node, pseudo, left, right)) = first_difference(&dom, &styles, &fresh) {
                    panic!(
                        "seed {seed} step {step} changes {changes:?}: node {node:?} pseudo {pseudo:?}\n  incremental: {left}\n  fresh: {right}"
                    );
                }
            }
        }
    }
}
