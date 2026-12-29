// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Randomized incremental layout checks against a fresh layout.

use markup5ever::LocalName;
use wave_dom::{Document, NamespaceId, NodeId, NodeKind, Viewport};
use wave_text::TextContext;

use crate::LayoutEngine;

const ONLY_SEED: Option<u64> = None;
const SEEDS: &[u64] = &[
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26,
    27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40,
];
const EDITS: usize = 30;
const WORDS: &str = "lorem ipsum dolor sit amet wide narrow";
const CLASSES: &str = "a b hot flip moved row fl rtl vert contents oa";
const PROPS: &str = "display:block|display:inline|display:inline-block|display:flex|display:grid|display:contents|flex-direction:column|flex-wrap:wrap|grid-template-columns:1fr auto minmax(10px, 1fr)|grid-column:span 2|float:left|float:right|clear:both|position:relative|position:absolute|position:fixed|position:sticky|left:3px|top:2px|columns:2|column-gap:3px|overflow:auto|overflow:hidden|width:40%|height:30%|min-width:10px|max-width:70px|min-height:5px|max-height:40px|aspect-ratio:2 / 1|margin:-3px 4px 2px -2px|margin-top:-2px|direction:rtl|writing-mode:vertical-rl|transform:translateX(4px) rotate(3deg)";
const BLOCKS: &str = "div:|span:|b:ib|div:fl|div:fr|div:cl|div:row|div:col|div:wrap|div:grid|div:abs|div:fix|div:rel|div:sticky|div:cols|div:oa|div:oh|div:pct|div:mm|div:ar|div:neg|div:rtl|div:vert|div:contents|div:xform|div:cnt|p:|pre:|ul:|table:";
pub(super) const STYLE: &str = "\
body { margin: 0; font-size: 12px; counter-reset: item; } p { margin: 4px 0; } \
.ib { display: inline-block; width: 20px; } .fl { float: left; width: 30px; } .fr { float: right; width: 30px; } .cl { clear: both; } \
.row { display: flex; gap: 2px; } .col { display: flex; flex-direction: column; } .wrap { display: flex; flex-wrap: wrap; width: 80px; } \
.grid { display: grid; grid-template-columns: 1fr auto minmax(10px, 1fr); gap: 2px; } .span2 { grid-column: span 2; } \
.abs { position: absolute; left: 4px; top: 3px; width: 20px; height: 10px; } .fix { position: fixed; right: 2px; bottom: 2px; width: 12px; height: 12px; } \
.rel { position: relative; left: 2px; top: 1px; } .sticky { position: sticky; top: 0; } .cols { columns: 2; column-gap: 3px; width: 70px; } \
.oa { overflow: auto; width: 40px; height: 20px; } .oh { overflow: hidden; width: 40px; height: 20px; } .pct { width: 50%; height: 40%; } \
.mm { min-width: 8px; max-width: 50px; min-height: 6px; max-height: 30px; } .ar { aspect-ratio: 2 / 1; width: 24px; } .neg { margin: -3px 4px 2px -2px; } \
.rtl { direction: rtl; } .vert { writing-mode: vertical-rl; } .contents { display: contents; } .xform { transform: translateX(4px) rotate(3deg); } \
.cnt { counter-increment: item; } .cnt::before { content: counter(item) '. '; } .a { margin-left: 5px; } .b { padding-top: 3px; } \
.hot { display: inline-block; width: 25px; } .flip { direction: rtl; } .moved { position: relative; left: 3px; } \
table { border-collapse: collapse; } td { padding: 1px; } ul { margin: 2px 0; padding-left: 12px; } pre { margin: 2px 0; white-space: pre; }";

#[derive(Clone, Copy)]
pub(super) struct Rng(u64);

impl Rng {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    pub(super) fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    pub(super) fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
    pub(super) fn range(&mut self, lo: usize, hi: usize) -> usize {
        if hi <= lo {
            lo
        } else {
            lo + self.below(hi - lo)
        }
    }
}

pub(super) fn create(doc: &mut Document, tag: &str, class: &str, attrs: &[(&str, &str)]) -> NodeId {
    let node = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
    if !class.is_empty() {
        assert!(doc.set_attr(
            node,
            LocalName::from("class"),
            NamespaceId::None,
            None,
            class
        ));
    }
    for &(name, value) in attrs {
        assert!(doc.set_attr(node, LocalName::from(name), NamespaceId::None, None, value));
    }
    node
}

pub(super) fn tag(doc: &Document, node: NodeId) -> String {
    doc.element(node)
        .map(|el| doc.tag_name(el).to_string())
        .unwrap_or_default()
}

pub(super) fn nodes(doc: &Document) -> (Vec<NodeId>, Vec<NodeId>) {
    fn walk(doc: &Document, node: NodeId, elements: &mut Vec<NodeId>, texts: &mut Vec<NodeId>) {
        let Some(links) = doc.links(node) else { return };
        if links.kind == NodeKind::Element {
            elements.push(node);
        }
        if links.kind == NodeKind::Text {
            texts.push(node);
        }
        let mut child = links.first_child();
        while let Some(id) = child {
            child = doc.links(id).and_then(|links| links.next_sibling);
            walk(doc, id, elements, texts);
        }
    }
    let (mut elements, mut texts) = (Vec::new(), Vec::new());
    walk(doc, doc.root(), &mut elements, &mut texts);
    (elements, texts)
}

fn is_container(doc: &Document, node: NodeId) -> bool {
    !matches!(tag(doc, node).as_str(), "html" | "table" | "tbody" | "tr")
}

fn random_text(rng: &mut Rng) -> String {
    let words: Vec<&str> = WORDS.split_whitespace().collect();
    (0..rng.range(2, 6))
        .map(|_| words[rng.below(words.len())])
        .collect::<Vec<_>>()
        .join(" ")
}

fn pick<'a>(list: &'a str, rng: &mut Rng) -> (&'a str, &'a str) {
    let pairs: Vec<(&'a str, &'a str)> = list
        .split('|')
        .filter_map(|item| item.split_once(':'))
        .collect();
    pairs[rng.below(pairs.len())]
}

pub(super) fn mutate_style(doc: &mut Document, node: NodeId, prop: &str, value: Option<&str>) {
    let local = LocalName::from("style");
    let existing = doc.attr(node, &local).unwrap_or("").to_string();
    let mut parts: Vec<String> = existing
        .split(';')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    parts.retain(|part| {
        !part
            .split_once(':')
            .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case(prop))
    });
    if let Some(value) = value {
        parts.push(format!("{prop}: {value}"));
    }
    if parts.is_empty() {
        doc.remove_attr(node, &local, NamespaceId::None);
    } else {
        assert!(doc.set_attr(node, local, NamespaceId::None, None, &parts.join("; ")));
    }
}

pub(super) fn toggle_class(doc: &mut Document, node: NodeId, class: &str) {
    let local = LocalName::from("class");
    let existing = doc.attr(node, &local).unwrap_or("").to_string();
    let mut tokens: Vec<&str> = existing.split_whitespace().collect();
    if let Some(pos) = tokens.iter().position(|&token| token == class) {
        tokens.remove(pos);
    } else {
        tokens.push(class);
    }
    let value = tokens.join(" ");
    if value.is_empty() {
        doc.remove_attr(node, &local, NamespaceId::None);
    } else {
        assert!(doc.set_attr(node, local, NamespaceId::None, None, &value));
    }
}

fn can_move(doc: &Document, parent: NodeId, node: NodeId) -> bool {
    let mut current = Some(parent);
    while let Some(id) = current {
        if id == node {
            return false;
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    true
}

fn add_text_all(doc: &mut Document, parent: NodeId, rng: &mut Rng, created: &mut Vec<NodeId>) {
    if rng.below(4) == 0 {
        return;
    }
    let text = doc.create_text(&random_text(rng));
    assert!(doc.append_child(parent, text));
    created.push(text);
}

fn child_all(
    doc: &mut Document,
    parent: NodeId,
    tag: &str,
    class: &str,
    rng: &mut Rng,
    created: &mut Vec<NodeId>,
) -> NodeId {
    let node = create(doc, tag, class, &[]);
    assert!(doc.append_child(parent, node));
    created.push(node);
    add_text_all(doc, node, rng, created);
    node
}

fn spawn_all(doc: &mut Document, parent: NodeId, rng: &mut Rng) -> Vec<NodeId> {
    let (tag, class) = pick(BLOCKS, rng);
    let root = create(doc, tag, class, &[]);
    assert!(doc.append_child(parent, root));
    let mut created = vec![root];
    if rng.below(4) == 0 {
        let (prop, value) = pick(PROPS, rng);
        mutate_style(doc, root, prop, Some(value));
    }
    match class {
        "row" | "col" | "wrap" | "grid" | "cols" => {
            for _ in 0..rng.range(1, 4) {
                let cls = if class == "grid" && rng.below(2) == 0 {
                    "span2"
                } else if rng.below(3) == 0 {
                    "pct"
                } else {
                    ""
                };
                let tag = if rng.below(3) == 0 { "span" } else { "div" };
                child_all(doc, root, tag, cls, rng, &mut created);
            }
        }
        "xform" => {
            child_all(doc, root, "div", "abs", rng, &mut created);
        }
        "contents" => {
            child_all(doc, root, "span", "", rng, &mut created);
        }
        "table" => {
            let (tbody, tr) = (create(doc, "tbody", "", &[]), create(doc, "tr", "", &[]));
            let first = create(doc, "td", "", &[("colspan", "2")]);
            let second = create(doc, "td", "", &[]);
            assert!(doc.append_child(root, tbody));
            assert!(doc.append_child(tbody, tr));
            assert!(doc.append_child(tr, first));
            assert!(doc.append_child(tr, second));
            created.extend([tbody, tr, first, second]);
            add_text_all(doc, first, rng, &mut created);
            add_text_all(doc, second, rng, &mut created);
        }
        "ul" => {
            for _ in 0..2 {
                child_all(doc, root, "li", "", rng, &mut created);
            }
        }
        "pre" => {
            let text = doc.create_text("pre text\nsecond line");
            assert!(doc.append_child(root, text));
            created.push(text);
        }
        _ => add_text_all(doc, root, rng, &mut created),
    }
    created
}

fn spawn(doc: &mut Document, parent: NodeId, rng: &mut Rng) -> Vec<NodeId> {
    spawn_all(doc, parent, rng)
        .into_iter()
        .filter(|&node| {
            doc.links(node)
                .is_some_and(|links| links.kind == NodeKind::Element)
        })
        .collect()
}

pub(super) fn build_doc(rng: &mut Rng) -> Document {
    let mut doc = Document::new();
    let (html, body) = (
        create(&mut doc, "html", "", &[]),
        create(&mut doc, "body", "", &[]),
    );
    assert!(doc.append_child(doc.root(), html));
    assert!(doc.append_child(html, body));
    let (mut containers, mut count) = (vec![body], 2);
    let total = rng.range(20, 61);
    while count < total {
        let parent = containers[rng.below(containers.len())];
        let made = spawn(&mut doc, parent, rng);
        count += made.len();
        for node in made {
            if is_container(&doc, node) {
                containers.push(node);
            }
        }
    }
    doc.add_author_stylesheet(STYLE);
    doc.resolve_styles();
    doc
}

#[derive(Clone, Debug)]
pub(super) enum Op {
    Style(NodeId, String, String),
    RemoveStyle(NodeId, String),
    ToggleClass(NodeId, String),
    SetText(NodeId, String),
    NewText(NodeId, String),
    Append(NodeId, u64),
    Remove(NodeId),
    Move(NodeId, NodeId),
    Wrap(NodeId),
    Viewport(f32, f32),
}

pub(super) fn choose_edit(doc: &Document, rng: &mut Rng) -> Op {
    let (elements, texts) = nodes(doc);
    let count = elements.len();
    let node = elements[rng.below(count)];
    let containers: Vec<NodeId> = elements
        .iter()
        .copied()
        .filter(|&n| is_container(doc, n))
        .collect();
    match rng.below(9) {
        0 => {
            let (prop, value) = pick(PROPS, rng);
            Op::Style(node, prop.into(), value.into())
        }
        1 => {
            let (prop, _) = pick(PROPS, rng);
            Op::RemoveStyle(node, prop.into())
        }
        2 => {
            let classes: Vec<&str> = CLASSES.split_whitespace().collect();
            let class = classes[rng.below(classes.len())];
            Op::ToggleClass(node, class.into())
        }
        3 => {
            let value = match rng.below(3) {
                0 => "alpha beta gamma delta".to_string(),
                1 => "hi".to_string(),
                _ => String::new(),
            };
            if texts.is_empty() {
                Op::NewText(node, value)
            } else {
                let text = texts[rng.below(texts.len())];
                Op::SetText(text, value)
            }
        }
        4 => {
            let parent = containers[rng.below(containers.len())];
            let state = rng.0;
            let mut scratch = Document::new();
            let root = scratch.root();
            let _ = spawn_all(&mut scratch, root, rng);
            Op::Append(parent, state)
        }
        5 if count > 2 => {
            let victim = elements[rng.range(2, count)];
            Op::Remove(victim)
        }
        6 if count > 2 => {
            let victim = elements[rng.range(2, count)];
            let parent = containers[rng.below(containers.len())];
            if can_move(doc, parent, victim) {
                Op::Move(victim, parent)
            } else {
                Op::ToggleClass(victim, "hot".into())
            }
        }
        7 if count > 2 => {
            let inner = elements[rng.range(2, count)];
            Op::Wrap(inner)
        }
        8 => {
            let widths = [320.0f32, 480.0, 640.0, 800.0];
            let heights = [300.0f32, 450.0, 600.0];
            let (width, height) = (
                widths[rng.below(widths.len())],
                heights[rng.below(heights.len())],
            );
            Op::Viewport(width, height)
        }
        _ => Op::ToggleClass(node, "hot".into()),
    }
}

pub(super) fn apply_edit_with_created(doc: &mut Document, op: &Op) -> Vec<NodeId> {
    let mut created = Vec::new();
    match op {
        Op::Style(node, prop, value) => mutate_style(doc, *node, prop, Some(value.as_str())),
        Op::RemoveStyle(node, prop) => mutate_style(doc, *node, prop, None),
        Op::ToggleClass(node, class) => toggle_class(doc, *node, class),
        Op::SetText(text, value) => assert!(doc.set_text(*text, value)),
        Op::NewText(parent, value) => {
            let text = doc.create_text(value);
            assert!(doc.append_child(*parent, text));
            created.push(text);
        }
        Op::Append(parent, state) => created = spawn_all(doc, *parent, &mut Rng(*state)),
        Op::Remove(node) => doc.remove_node(*node),
        Op::Move(node, parent) => {
            doc.detach_node(*node);
            assert!(doc.append_child(*parent, *node));
        }
        Op::Wrap(inner) => {
            let wrapper = create(doc, "div", "moved", &[]);
            assert!(doc.insert_before(*inner, wrapper));
            assert!(doc.append_child(wrapper, *inner));
            created.push(wrapper);
        }
        Op::Viewport(width, height) => {
            let old = doc.viewport();
            doc.set_viewport(Viewport {
                width: *width,
                height: *height,
                ..old
            });
        }
    }
    created
}

fn random_edit(doc: &mut Document, rng: &mut Rng) -> String {
    let op = choose_edit(doc, rng);
    let _ = apply_edit_with_created(doc, &op);
    format!("{op:?}")
}

pub(super) fn compare(doc: &Document, engine: &LayoutEngine) -> Result<(), String> {
    let mut fresh = LayoutEngine::new();
    fresh.set_inline_eviction_enabled(false);
    let _ = fresh.layout_document(doc, &mut TextContext::new());
    let (elements, _) = nodes(doc);
    for node in elements {
        let (old, new) = (
            engine.bounding_client_rect(node),
            fresh.bounding_client_rect(node),
        );
        if old != new {
            return Err(format!(
                "node {node:?} bbox incremental {old:?} fresh {new:?}"
            ));
        }
        let (old, new) = (engine.client_rects(node), fresh.client_rects(node));
        if old != new {
            return Err(format!(
                "node {node:?} client rects incremental {old:?} fresh {new:?}"
            ));
        }
        let (old, new) = (engine.scroll_metrics(node), fresh.scroll_metrics(node));
        if old != new {
            return Err(format!(
                "node {node:?} scroll metrics incremental {old:?} fresh {new:?}"
            ));
        }
    }
    let (old_view, new_view) = (engine.view(), fresh.view());
    let old_overflow = old_view
        .root_piece()
        .and_then(|piece| old_view.scroll_overflow(piece));
    let new_overflow = new_view
        .root_piece()
        .and_then(|piece| new_view.scroll_overflow(piece));
    if old_overflow != new_overflow {
        return Err(format!(
            "document overflow incremental {old_overflow:?} fresh {new_overflow:?}"
        ));
    }
    Ok(())
}

fn run_seed(seed: u64) -> Option<String> {
    let mut rng = Rng::new(seed);
    let mut doc = build_doc(&mut rng);
    let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let html = doc.outer_html(doc.root());
    if let Err(err) = compare(&doc, &engine) {
        return Some(format!("seed {seed} edit 0 (initial): {err}\nhtml: {html}"));
    }
    for edit in 1..=EDITS {
        let html = doc.outer_html(doc.root());
        let description = random_edit(&mut doc, &mut rng);
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        if let Err(err) = compare(&doc, &engine) {
            return Some(format!(
                "seed {seed} edit {edit} ({description}): {err}\nhtml: {html}"
            ));
        }
    }
    None
}

#[test]
fn incremental_matches_fresh_after_random_edits() {
    let seeds: Vec<u64> = ONLY_SEED.map_or_else(|| SEEDS.to_vec(), |seed| vec![seed]);
    let mut failures = Vec::new();
    for seed in seeds {
        if let Some(detail) = run_seed(seed) {
            eprintln!("{detail}");
            failures.push(detail.replace('\n', " "));
        }
    }
    assert!(
        failures.is_empty(),
        "{} failing seeds:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn comparison_reports_a_different_layout() {
    let mut doc = Document::new();
    let (html, body, block) = (
        create(&mut doc, "html", "", &[]),
        create(&mut doc, "body", "", &[]),
        create(&mut doc, "div", "", &[]),
    );
    assert!(doc.append_child(doc.root(), html));
    assert!(doc.append_child(html, body));
    assert!(doc.append_child(body, block));
    mutate_style(&mut doc, block, "width", Some("50px"));
    mutate_style(&mut doc, block, "height", Some("20px"));
    let text = doc.create_text("hello");
    assert!(doc.append_child(block, text));
    doc.resolve_styles();
    let (mut text_ctx, mut engine) = (TextContext::new(), LayoutEngine::new());
    let _ = engine.layout_document_incremental(&mut doc, &mut text_ctx);
    assert!(compare(&doc, &engine).is_ok());
    mutate_style(&mut doc, block, "width", Some("37px"));
    doc.resolve_styles();
    assert!(compare(&doc, &engine).is_err());
}
