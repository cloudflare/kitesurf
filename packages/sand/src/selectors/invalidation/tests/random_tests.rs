use super::*;
use crate::cascade::changes::Reach;
use crate::cascade::{build_rule_index, resolve_document, resolve_env, DocumentStyles};
use crate::computed::{StyleId, StylePool};
use crate::dom::{DefaultFontMetrics, DefaultMediaEnv, TestDom};
use crate::limits::SandConfig;
use crate::selectors::PseudoElement;

const PROPS: [&str; 15] = [
    "color",
    "display",
    "padding-top",
    "margin-left",
    "width",
    "height",
    "font-size",
    "background-color",
    "content",
    "flex-direction",
    "line-height",
    "box-sizing",
    "justify-items",
    "margin-top",
    "--v",
];

const DECLS: [&str; 22] = [
    "display: flex",
    "display: contents",
    "color: rgb(1, 2, 3)",
    "color: var(--v, rgb(1, 1, 1))",
    "font-size: 20px",
    "font-size: 1.5em",
    "font-size: 2rem",
    "width: 2rem",
    "width: 1.5em",
    "padding-top: 5px",
    "padding-top: 1em",
    "margin-left: 2rem",
    "background-color: rgb(4, 5, 6)",
    "background-color: inherit",
    "box-sizing: inherit",
    "box-sizing: border-box",
    "justify-items: legacy",
    "--v: rgb(7, 8, 9)",
    "line-height: 1.5",
    "flex-direction: column",
    "content: \"x\"",
    "margin-top: 3px",
];

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }
    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

#[derive(Clone)]
struct Spec {
    tag: &'static str,
    parent: usize,
    classes: Vec<&'static str>,
    id: Option<&'static str>,
    attr: Option<&'static str>,
    alive: bool,
}

fn build_dom(specs: &[Spec]) -> (TestDom, Vec<NodeId>) {
    let mut dom = TestDom::new();
    for name in ["div", "span", "p", "a", "b", "c", "x", "y", "data-x"] {
        dom.atoms.intern(name);
    }
    let mut ids = vec![dom.root()];
    for spec in specs {
        let id = dom.create_element(spec.tag);
        if !spec.classes.is_empty() {
            dom.set_attr(id, "class", &spec.classes.join(" "));
        }
        if let Some(id_name) = spec.id {
            dom.set_attr(id, "id", id_name);
        }
        if let Some(value) = spec.attr {
            dom.set_attr(id, "data-x", value);
        }
        ids.push(id);
    }
    let mut live = vec![true];
    for spec in specs {
        live.push(spec.alive && live[spec.parent]);
    }
    for (index, spec) in specs.iter().enumerate() {
        if live[index + 1] {
            dom.append_child(ids[spec.parent], ids[index + 1]);
        }
    }
    (dom, ids)
}

fn compound(rng: &mut Rng) -> String {
    let mut out = String::new();
    if rng.below(2) == 0 {
        out.push_str(rng.pick(&["div", "span", "p"]));
    }
    for class in ["a", "b", "c"] {
        if rng.below(4) == 0 {
            out.push('.');
            out.push_str(class);
        }
    }
    if rng.below(6) == 0 {
        out.push_str(rng.pick(&["#x", "#y"]));
    }
    if rng.below(5) == 0 {
        out.push_str(rng.pick(&["[data-x]", "[data-x=y]"]));
    }
    if out.is_empty() {
        out.push_str(rng.pick(&[".a", ".b", ".c", "div", "span", "p"]));
    }
    out
}

fn relative(rng: &mut Rng) -> String {
    let mut out = String::from(*rng.pick(&["", "> ", "+ ", "~ "]));
    out.push_str(&compound(rng));
    if rng.below(2) == 0 {
        out.push_str(rng.pick(&[" ", " > ", " + ", " ~ "]));
        out.push_str(&compound(rng));
    }
    out
}

fn selector(rng: &mut Rng) -> String {
    let a = compound(rng);
    let b = compound(rng);
    match rng.below(7) {
        0 => format!("{a}:has({})", relative(rng)),
        1 => format!("{a}:is({b}:has({}))", relative(rng)),
        2 => format!("{a}:not({b}:has({}))", relative(rng)),
        3 => format!(
            "{a}:has({}){}{b}",
            relative(rng),
            rng.pick(&[" ", " > ", " + ", " ~ "])
        ),
        4 => format!("{a}:has({}):has({})", relative(rng), relative(rng)),
        5 => format!("{a}{}{b}", rng.pick(&[" ", " > ", " + ", " ~ "])),
        _ => format!("{a}:is({b})"),
    }
}

fn same_one(lp: &StylePool, ls: StyleId, rp: &StylePool, rs: StyleId) -> bool {
    lp.get(ls).flags == rp.get(rs).flags
        && PROPS
            .iter()
            .all(|prop| lp.serialize_property(ls, prop) == rp.serialize_property(rs, prop))
}

fn reachable(dom: &TestDom) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![dom.root()];
    while let Some(node) = stack.pop() {
        out.push(node);
        let mut children = Vec::new();
        let mut child = dom.first_child(node);
        while let Some(id) = child {
            children.push(id);
            child = dom.next_sibling(id);
        }
        stack.extend(children.into_iter().rev());
    }
    out
}

fn compare(dom: &TestDom, left: &DocumentStyles, right: &DocumentStyles) -> Option<String> {
    for node in reachable(dom) {
        let index = node.as_usize();
        let a = left.style_for(index);
        let b = right.style_for(index);
        if !same_one(&left.pool, a, &right.pool, b) {
            let detail: Vec<_> = PROPS
                .iter()
                .filter_map(|prop| {
                    let x = left.pool.serialize_property(a, prop);
                    let y = right.pool.serialize_property(b, prop);
                    (x != y).then(|| format!("{prop}: {x:?} vs {y:?}"))
                })
                .collect();
            return Some(format!("node {node:?} style differs {detail:?}"));
        }
        for pseudo in [
            PseudoElement::Before,
            PseudoElement::After,
            PseudoElement::Marker,
        ] {
            let a = left.pseudo_style_for(index, pseudo);
            let b = right.pseudo_style_for(index, pseudo);
            let same = match (a, b) {
                (None, None) => true,
                (Some(x), Some(y)) => same_one(&left.pool, x, &right.pool, y),
                _ => false,
            };
            if !same {
                return Some(format!("node {node:?} {pseudo:?} differs"));
            }
        }
    }
    None
}

#[test]
fn random_has_invalidation_marks_match_full_resolve() {
    let cfg = SandConfig::default();
    let media = DefaultMediaEnv::default();
    let fonts = DefaultFontMetrics;
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for seed in 0..500u32 {
        let count = 4 + rng.below(5);
        let mut specs: Vec<Spec> = Vec::new();
        for index in 0..count {
            let classes = ["a", "b", "c"]
                .into_iter()
                .filter(|_| rng.below(4) == 0)
                .collect();
            specs.push(Spec {
                tag: rng.pick(&["div", "span", "p"]),
                parent: rng.below(index + 1),
                classes,
                id: (rng.below(7) == 0).then(|| *rng.pick(&["x", "y"])),
                attr: (rng.below(5) == 0).then(|| *rng.pick(&["y", "n"])),
                alive: true,
            });
        }
        let rule_count = 3 + rng.below(4);
        let mut css = String::new();
        if rng.below(3) == 0 {
            css.push_str("* { box-sizing: inherit } ");
        }
        if rng.below(3) == 0 {
            css.push_str("* { --v: rgb(9, 8, 7) } ");
        }
        css.push_str("div::before { content: \"p\"; color: var(--v, rgb(2, 2, 2)); background-color: inherit } ");
        for _ in 0..rule_count {
            let sel = selector(&mut rng);
            let decl = *rng.pick(&DECLS);
            css.push_str(&format!("{sel} {{ {decl} }} "));
        }
        let (mut dom, ids) = build_dom(&specs);
        let sheets = [css.as_str()];
        let mut styles = resolve_document(&dom, &media, &fonts, &cfg, &sheets);
        let index = build_rule_index(&cfg.ua_stylesheet, &sheets, &media, &cfg.limits);
        let elements: Vec<usize> = (0..specs.len()).filter(|&i| specs[i].alive).collect();
        let target = *rng.pick(&elements);
        let node = ids[target + 1];
        let change_kind = rng.below(6);
        let mut inserted = None;
        let (changes, change_node): (Vec<Change<'_>>, NodeId) = match change_kind {
            0 => {
                let class = *rng.pick(&["a", "b", "c"]);
                if let Some(pos) = specs[target].classes.iter().position(|&c| c == class) {
                    specs[target].classes.remove(pos);
                } else {
                    specs[target].classes.push(class);
                }
                dom.set_attr(node, "class", &specs[target].classes.join(" "));
                (vec![Change::Class(class)], node)
            }
            1 => {
                let previous = specs[target].id;
                let old = previous.unwrap_or("x");
                let new = if old == "x" { "y" } else { "x" };
                specs[target].id = Some(new);
                dom.set_attr(node, "id", new);
                let mut changes = Vec::new();
                if let Some(old) = previous {
                    changes.push(Change::Id(old));
                }
                changes.push(Change::Id(new));
                (changes, node)
            }
            2 => {
                let new = if specs[target].attr == Some("y") {
                    "n"
                } else {
                    "y"
                };
                specs[target].attr = Some(new);
                dom.set_attr(node, "data-x", new);
                (vec![Change::Attr("data-x")], node)
            }
            3 => {
                let parents: Vec<usize> =
                    (1..=specs.len()).filter(|&p| specs[p - 1].alive).collect();
                let parent = *rng.pick(&parents);
                specs.push(Spec {
                    tag: rng.pick(&["div", "span", "p"]),
                    parent,
                    classes: vec!["a"],
                    id: None,
                    attr: None,
                    alive: true,
                });
                let (after, new_ids) = build_dom(&specs);
                dom = after;
                inserted = Some(new_ids[specs.len()]);
                (vec![Change::Children], new_ids[parent])
            }
            _ => {
                let leaves: Vec<usize> = (0..specs.len())
                    .filter(|&i| {
                        specs[i].alive
                            && specs[i].parent != 0
                            && !specs
                                .iter()
                                .enumerate()
                                .any(|(j, s)| s.alive && s.parent == i + 1 && j != i)
                    })
                    .collect();
                let leaf = if leaves.is_empty() {
                    target
                } else {
                    *rng.pick(&leaves)
                };
                let parent = specs[leaf].parent;
                specs[leaf].alive = false;
                let (after, new_ids) = build_dom(&specs);
                dom = after;
                (vec![Change::Children], new_ids[parent])
            }
        };
        let mut marks = Vec::new();
        for change in &changes {
            index
                .feature_set()
                .for_each_dirty(&dom, change_node, *change, &mut |id, kind| {
                    let reach = match kind {
                        DirtyMark::SelfOnly => Reach::SelfOnly,
                        DirtyMark::Subtree => Reach::Subtree,
                    };
                    marks.push((id, reach));
                });
        }
        if let Some(child) = inserted {
            marks.push((child, Reach::Subtree));
        }
        let mut restyled = Vec::new();
        let env = resolve_env(&media, &fonts);
        styles.restyle_marked(&dom, &index, &marks, env, &cfg.limits, &mut restyled);
        let fresh = resolve_document(&dom, &media, &fonts, &cfg, &sheets);
        if let Some(diff) = compare(&dom, &styles, &fresh) {
            panic!("seed {seed} changes {changes:?} node {change_node:?} css {css:?}: {diff}");
        }
    }
}
