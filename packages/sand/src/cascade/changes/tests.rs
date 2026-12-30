use super::*;
use crate::cascade::{build_rule_index, resolve_document, resolve_env};
use crate::computed::{DisplayMode, StylePool};
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};
use crate::limits::SandConfig;
use crate::selectors::invalidation::{Change, DirtyMark};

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

fn restyle_marked(
    dom: &TestDom,
    styles: &mut DocumentStyles,
    css: &str,
    marked: &[(NodeId, Reach)],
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
    styles.restyle_marked(dom, &index, marked, resolve, &env.config.limits, &mut out);
    let fresh = resolve_document(dom, &env.media, &env.fonts, &env.config, &sheets);
    assert!(
        same_styles(dom, styles, &fresh),
        "incremental differs from fresh"
    );
    out
}

#[test]
fn marked_siblings_match_fresh() {
    let e = env();
    let mut dom = TestDom::new();
    let root = dom.root();
    let css = ".a { color: red } .b { color: blue } div:nth-child(2n) { padding-top: 2px }";
    let mut nodes = Vec::new();
    for _ in 0..1000 {
        let node = dom.create_element("div");
        dom.set_attr(node, "class", "a");
        dom.append_child(root, node);
        nodes.push(node);
    }
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    for &node in &nodes {
        dom.set_attr(node, "class", "b");
    }
    let marked: Vec<(NodeId, Reach)> = nodes.iter().map(|&node| (node, Reach::SelfOnly)).collect();
    let out = restyle_marked(&dom, &mut styles, css, &marked, &e);
    assert_eq!(out.len(), nodes.len());
}

#[test]
fn marked_parent_and_child_match_fresh() {
    let e = env();
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "p");
    dom.append_child(root, parent);
    let child = dom.create_element("span");
    dom.set_attr(child, "class", "c");
    dom.append_child(parent, child);
    let css = ".p { color: red } .q { color: blue; font-size: 20px } \
                   .p .c { padding-top: 3px } .d { width: 10px }";
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    dom.set_attr(parent, "class", "p q");
    dom.set_attr(child, "class", "c d");
    let marked = [(parent, Reach::SelfOnly), (child, Reach::SelfOnly)];
    let out = restyle_marked(&dom, &mut styles, css, &marked, &e);
    assert!(out.iter().any(|r| r.node == parent && r.pseudo.is_none()));
    assert!(out.iter().any(|r| r.node == child && r.pseudo.is_none()));
    let mut keys: Vec<_> = out.iter().map(|r| (r.node, r.pseudo)).collect();
    keys.sort_unstable_by_key(|&(node, pseudo)| (node.as_usize(), pseudo.map(|p| p as u8)));
    keys.dedup();
    assert_eq!(keys.len(), out.len(), "duplicate report entries");
    dom.set_attr(child, "class", "c");
    let marked = [(parent, Reach::Subtree), (child, Reach::SelfOnly)];
    let out = restyle_marked(&dom, &mut styles, css, &marked, &e);
    let child_reports = out.iter().filter(|r| r.node == child).count();
    assert_eq!(child_reports, 1, "child reported once");
}

#[test]
fn inherited_change_skips_child_with_own_value() {
    let e = env();
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "a");
    dom.append_child(root, parent);
    let own = dom.create_element("span");
    dom.set_attr(own, "class", "c");
    dom.append_child(parent, own);
    let inherited = dom.create_element("p");
    dom.append_child(parent, inherited);
    let css = ".a { color: red } .b { color: blue } .c { color: green }";
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    dom.set_attr(parent, "class", "b");
    let out = restyle_marked(&dom, &mut styles, css, &[(parent, Reach::SelfOnly)], &e);
    assert!(out.iter().any(|r| r.node == parent && r.pseudo.is_none()));
    assert!(out
        .iter()
        .any(|r| r.node == inherited && r.pseudo.is_none()));
    assert!(!out.iter().any(|r| r.node == own));
}

#[test]
fn pseudo_styles_appear_and_go() {
    let e = env();
    let mut dom = TestDom::new();
    let root = dom.root();
    let node = dom.create_element("div");
    dom.append_child(root, node);
    let css = ".a::before { content: \"x\"; color: red } .a::after { content: \"y\" }";
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    dom.set_attr(node, "class", "a");
    let out = restyle_marked(&dom, &mut styles, css, &[(node, Reach::SelfOnly)], &e);
    let before = out
        .iter()
        .find(|r| r.node == node && r.pseudo == Some(PseudoElement::Before))
        .expect("before appears");
    assert_eq!(before.old, StyleId::INITIAL);
    assert_ne!(before.new, StyleId::INITIAL);
    assert!(styles
        .pseudo_style_for(node.as_usize(), PseudoElement::Before)
        .is_some());
    dom.set_attr(node, "class", "");
    let out = restyle_marked(&dom, &mut styles, css, &[(node, Reach::SelfOnly)], &e);
    let before = out
        .iter()
        .find(|r| r.node == node && r.pseudo == Some(PseudoElement::Before))
        .expect("before goes");
    assert_ne!(before.old, StyleId::INITIAL);
    assert_eq!(before.new, StyleId::INITIAL);
    assert!(styles
        .pseudo_style_for(node.as_usize(), PseudoElement::Before)
        .is_none());
}

fn tree_without(removed: bool) -> (TestDom, NodeId, NodeId, NodeId) {
    let mut dom = TestDom::new();
    for name in ["div", "span", "p"] {
        dom.atoms.intern(name);
    }
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "p");
    dom.append_child(root, parent);
    let removed_node = dom.create_element("span");
    dom.set_attr(removed_node, "class", "x");
    let kept = dom.create_element("p");
    dom.set_attr(kept, "class", "x");
    if !removed {
        dom.append_child(parent, removed_node);
    }
    dom.append_child(parent, kept);
    (dom, parent, removed_node, kept)
}

#[test]
fn removed_node_mark_is_skipped() {
    let e = env();
    let css = ".x { color: red } .p > .x:first-child { color: blue } \
                   .p > .x::before { content: \"y\" }";
    let (first, _, _, _) = tree_without(false);
    let mut styles = resolve_document(&first, &e.media, &e.fonts, &e.config, &[css]);
    let (dom, parent, removed_node, kept) = tree_without(true);
    let marked = [(parent, Reach::Subtree), (removed_node, Reach::SelfOnly)];
    let out = restyle_marked(&dom, &mut styles, css, &marked, &e);
    assert!(out
        .iter()
        .any(|r| r.node == kept && r.pseudo.is_none() && r.old != r.new));
    assert!(!out.iter().any(|r| r.node == removed_node));
}

fn page_tree() -> (TestDom, NodeId, Vec<NodeId>) {
    let mut dom = TestDom::new();
    let root = dom.root();
    let body = dom.create_element("body");
    dom.set_attr(body, "class", "page");
    dom.append_child(root, body);
    let mut mids = Vec::new();
    for _ in 0..10 {
        let mid = dom.create_element("div");
        dom.set_attr(mid, "class", "mid");
        dom.append_child(body, mid);
        for _ in 0..99 {
            let leaf = dom.create_element("div");
            dom.set_attr(leaf, "class", "leaf");
            dom.append_child(mid, leaf);
        }
        mids.push(mid);
    }
    (dom, body, mids)
}

fn marked_visit(
    dom: &TestDom,
    styles: &mut DocumentStyles,
    css: &str,
    node: NodeId,
    change: Change<'_>,
    env: &Env,
) -> usize {
    let sheets = [css];
    let index = build_rule_index(
        &env.config.ua_stylesheet,
        &sheets,
        &env.media,
        &env.config.limits,
    );
    let mut marks = Vec::new();
    index
        .feature_set()
        .for_each_dirty(dom, node, change, &mut |id, kind| {
            let reach = match kind {
                DirtyMark::SelfOnly => Reach::SelfOnly,
                DirtyMark::Subtree => Reach::Subtree,
            };
            marks.push((id, reach));
        });
    let resolve = resolve_env(&env.media, &env.fonts);
    let mut out = Vec::new();
    let visited = styles.restyle_marked(dom, &index, &marks, resolve, &env.config.limits, &mut out);
    let fresh = resolve_document(dom, &env.media, &env.fonts, &env.config, &sheets);
    assert!(
        same_styles(dom, styles, &fresh),
        "incremental differs from fresh"
    );
    visited
}

#[test]
fn self_only_restyles_body_background_alone() {
    let e = env();
    let css = ".bg { background-color: rgb(1, 2, 3) }";
    let (mut dom, body, _) = page_tree();
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    dom.set_attr(body, "class", "page bg");
    let visited = marked_visit(&dom, &mut styles, css, body, Change::Class("bg"), &e);
    assert_eq!(visited, 1);
}

#[test]
fn inherited_non_inherited_children_are_visited_selectively() {
    let e = env();
    let css = "* { box-sizing: inherit } .bg { background-color: rgb(1, 2, 3) }";
    let (mut dom, body, _) = page_tree();
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    dom.set_attr(body, "class", "page bg");
    let visited = marked_visit(&dom, &mut styles, css, body, Change::Class("bg"), &e);
    assert_eq!(visited, 11, "body and its ten direct children");
    let css = "* { box-sizing: inherit } .bb { box-sizing: border-box }";
    let (mut dom, body, _) = page_tree();
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    dom.set_attr(body, "class", "page bb");
    let visited = marked_visit(&dom, &mut styles, css, body, Change::Class("bb"), &e);
    assert_eq!(visited, 1001, "every descendant inherits box-sizing");
}

#[test]
fn inherited_color_restyles_every_descendant() {
    let e = env();
    let css = ".fg { color: rgb(1, 2, 3) }";
    let (mut dom, body, _) = page_tree();
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    dom.set_attr(body, "class", "page fg");
    let visited = marked_visit(&dom, &mut styles, css, body, Change::Class("fg"), &e);
    assert_eq!(visited, 1001);
}

#[test]
fn inline_margin_change_visits_flagged_children_only() {
    let e = env();
    let css = "* { box-sizing: inherit }";
    let (mut dom, body, _) = page_tree();
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    dom.set_attr(body, "style", "margin-left: 5px");
    let visited = marked_visit(&dom, &mut styles, css, body, Change::Attr("style"), &e);
    assert_eq!(visited, 11, "body plus flagged direct children");
}

#[test]
fn has_background_restyles_only_the_anchor_body() {
    let e = env();
    let css = "body:has(.x) { background-color: rgb(1, 2, 3) }";
    let (mut dom, body, mids) = page_tree();
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    let leaf = dom.first_child(mids[0]).unwrap();
    dom.set_attr(leaf, "class", "leaf x");
    let visited = marked_visit(&dom, &mut styles, css, leaf, Change::Class("x"), &e);
    assert_eq!(visited, 1);
    assert!(body != leaf);
}

#[test]
fn display_flex_restyles_children() {
    let e = env();
    let css = ".row { display: flex }";
    let mut dom = TestDom::new();
    let root = dom.root();
    let parent = dom.create_element("div");
    dom.set_attr(parent, "class", "box");
    dom.append_child(root, parent);
    let mut children = Vec::new();
    for _ in 0..3 {
        let child = dom.create_element("span");
        dom.append_child(parent, child);
        children.push(child);
    }
    let mut styles = resolve_document(&dom, &e.media, &e.fonts, &e.config, &[css]);
    dom.set_attr(parent, "class", "box row");
    let visited = marked_visit(&dom, &mut styles, css, parent, Change::Class("row"), &e);
    assert_eq!(visited, 4);
    for child in children {
        let style = styles.style_for(child.as_usize());
        assert_eq!(styles.pool.get(style).display, DisplayMode::Block);
    }
}
