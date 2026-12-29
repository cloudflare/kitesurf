// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Randomized hostile edits that read stale and reused node slots.
use wave_dom::{Document, NodeId, Viewport};
use wave_text::TextContext;
use crate::geometry::PhysicalPoint;
use crate::incremental_random_tests::{
    apply_edit_with_created, build_doc, choose_edit, compare, create, nodes, Op, Rng,
};
use crate::LayoutEngine;
const STEPS: usize = 40;
fn subtree_nodes(doc: &Document, root: NodeId) -> Vec<NodeId> {
    let mut ids = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        ids.push(node);
        let mut child = doc.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            child = doc.links(id).and_then(|links| links.next_sibling);
            stack.push(id);
        }
    }
    ids
}
fn add_spacer(doc: &mut Document) {
    let Some(body) = doc.query_selector(doc.root(), "body").ok().flatten() else {
        return;
    };
    let spacer = create(doc, "div", "", &[("style", "height: 6000px")]);
    if let Some(first) = doc.links(body).and_then(|links| links.first_child()) {
        assert!(doc.insert_before(first, spacer));
    } else {
        assert!(doc.append_child(body, spacer));
    }
}
fn detached_subtree(doc: &mut Document, rng: &mut Rng) -> Vec<NodeId> {
    let root = create(doc, "div", "rel", &[]);
    let mut ids = vec![root];
    for _ in 0..rng.range(2, 5) {
        let child = create(doc, "div", "", &[]);
        let text = doc.create_text("detached words");
        assert!(doc.append_child(root, child));
        assert!(doc.append_child(child, text));
        ids.extend([child, text]);
    }
    ids
}
fn remove_and_reuse(
    doc: &mut Document,
    rng: &mut Rng,
    removed: &mut Vec<NodeId>,
    reused: &mut Vec<NodeId>,
) -> String {
    let (elements, _) = nodes(doc);
    if elements.len() <= 2 {
        return "remove skipped".to_string();
    }
    let victim = elements[rng.range(2, elements.len())];
    let parent = doc.links(victim).and_then(|links| links.parent);
    let dropped = subtree_nodes(doc, victim);
    let count = dropped.len();
    doc.remove_node(victim);
    removed.extend(dropped.iter().copied());
    reused.extend(dropped.iter().copied());
    for index in 0..count {
        let node = if index % 3 == 2 {
            doc.create_text("reused slot")
        } else {
            create(doc, "div", "", &[])
        };
        if let Some(parent) = parent {
            assert!(doc.append_child(parent, node));
        }
    }
    format!("remove {victim:?} subtree of {count} nodes and recreate")
}
fn clear_children(doc: &mut Document, rng: &mut Rng, removed: &mut Vec<NodeId>) -> String {
    let (elements, _) = nodes(doc);
    if elements.len() <= 1 {
        return "clear skipped".to_string();
    }
    let node = elements[rng.range(1, elements.len())];
    let children = doc.children(node);
    let mut dropped = Vec::new();
    for &child in &children {
        dropped.extend(subtree_nodes(doc, child));
    }
    for child in children {
        doc.remove_node(child);
    }
    removed.extend(dropped.iter().copied());
    format!("clear {} children of {node:?}", dropped.len())
}
fn scroll_or_viewport(
    doc: &mut Document,
    engine: &mut LayoutEngine,
    text: &mut TextContext,
    rng: &mut Rng,
    scroll: &mut (f32, f32),
) -> (String, bool) {
    let (description, viewport_changed) = if rng.below(2) == 0 {
        let ys = [0.0f32, 120.0, 600.0, 3000.0, 7000.0];
        let y = ys[rng.below(ys.len())];
        *scroll = (0.0, y);
        engine.set_page_scroll(0.0, y);
        (format!("scroll {y}"), false)
    } else {
        let widths = [320.0f32, 480.0, 640.0, 800.0];
        let heights = [300.0f32, 450.0, 600.0];
        let old = doc.viewport();
        doc.set_viewport(Viewport {
            width: widths[rng.below(widths.len())],
            height: heights[rng.below(heights.len())],
            ..old
        });
        (format!("viewport {:?}", doc.viewport()), true)
    };
    engine.evict_far_text();
    engine.drop_far_lines();
    engine.ensure_visible_inline_shaped(doc, text);
    (description, viewport_changed)
}
/// Lay out what was freed or evicted at `node` before a read, as the callers in core do.
fn open_for_read(doc: &Document, engine: &mut LayoutEngine, text: &mut TextContext, node: NodeId) {
    engine.ensure_block_materialized(doc, text, node);
    let mut current = Some(node);
    while let Some(id) = current {
        current = doc.links(id).and_then(|links| links.parent);
        let fragments = engine.fragments();
        let inline = fragments.inline_fragment_for_node(id);
        let own = fragments.fragments_for_node(id).to_vec();
        for fragment in own.into_iter().chain(inline) {
            engine.ensure_inline_shaped(doc, text, fragment);
        }
    }
}
fn compare_at_scroll(
    doc: &Document,
    engine: &mut LayoutEngine,
    text: &mut TextContext,
    scroll: (f32, f32),
) -> Result<(), String> {
    let (elements, texts) = nodes(doc);
    for node in elements.into_iter().chain(texts) {
        open_for_read(doc, engine, text, node);
    }
    engine.set_page_scroll(0.0, 0.0);
    let result = compare(doc, engine);
    engine.set_page_scroll(scroll.0, scroll.1);
    result
}
fn read_dead(
    doc: &mut Document,
    engine: &mut LayoutEngine,
    text: &mut TextContext,
    node: NodeId,
    point: PhysicalPoint,
) -> Result<(), String> {
    if let Some(rect) = engine.bounding_client_rect(node) {
        return Err(format!("dead {node:?} bbox {rect:?}"));
    }
    let fragments = engine.fragments().fragments_for_node(node);
    if !fragments.is_empty() {
        return Err(format!("dead {node:?} fragments {fragments:?}"));
    }
    if let Some(metrics) = engine.scroll_metrics(node) {
        return Err(format!("dead {node:?} scroll metrics {metrics:?}"));
    }
    if let Some(metrics) = engine.offset_metrics(node) {
        return Err(format!("dead {node:?} offset metrics {metrics:?}"));
    }
    if engine.ensure_skipped_descendant_laid_out(doc, text, node) {
        return Err(format!("dead {node:?} opened a skipped ancestor"));
    }
    if engine.hit_test(point).and_then(|hit| hit.node_id) == Some(node) {
        return Err(format!("dead {node:?} hit"));
    }
    if engine.caret_from_point(doc, point).map(|(n, _)| n) == Some(node) {
        return Err(format!("dead {node:?} caret"));
    }
    Ok(())
}
fn read_step(
    doc: &mut Document,
    engine: &mut LayoutEngine,
    text: &mut TextContext,
    rng: &mut Rng,
    removed: &[NodeId],
    reused: &[NodeId],
    detached: &[NodeId],
) -> Result<String, String> {
    let (elements, _) = nodes(doc);
    let live = elements[rng.below(elements.len())];
    open_for_read(doc, engine, text, live);
    let rect = engine.bounding_client_rect(live);
    let fragments = engine.fragments().fragments_for_node(live).len();
    let _ = engine.scroll_metrics(live);
    let _ = engine.offset_metrics(live);
    let opened = engine.ensure_skipped_descendant_laid_out(doc, text, live);
    let point = rect.map_or(PhysicalPoint { x: 1.0, y: 1.0 }, |rect| PhysicalPoint {
        x: rect.x + rect.width / 2.0,
        y: rect.y + rect.height / 2.0,
    });
    let _ = engine.hit_test(point);
    let _ = engine.caret_from_point(doc, point);
    let dead = if reused.is_empty() { removed } else { reused };
    if let Some(&node) = dead.get(rng.below(dead.len())) {
        read_dead(doc, engine, text, node, point)?;
    }
    if let Some(&node) = detached.get(rng.below(detached.len())) {
        read_dead(doc, engine, text, node, point)?;
    }
    Ok(format!(
        "reads live {live:?} fragments={fragments} opened={opened}"
    ))
}
fn run_seed(seed: u64, log: &mut Vec<String>) -> Result<(), String> {
    let mut rng = Rng::new(seed);
    let mut doc = build_doc(&mut rng);
    add_spacer(&mut doc);
    let detached = detached_subtree(&mut doc, &mut rng);
    let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
    let (mut removed, mut reused, mut scroll) = (Vec::new(), Vec::new(), (0.0f32, 0.0f32));
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    compare_at_scroll(&doc, &mut engine, &mut text, scroll)
        .map_err(|err| format!("initial: {err}"))?;
    let mut dirty = false;
    for step in 1..=STEPS {
        let kind = rng.below(6);
        let description = match kind {
            0 => {
                let op = choose_edit(&doc, &mut rng);
                let dropped = if let Op::Remove(victim) = &op {
                    subtree_nodes(&doc, *victim)
                } else {
                    Vec::new()
                };
                let _ = apply_edit_with_created(&mut doc, &op);
                removed.extend(dropped);
                dirty = true;
                format!("edit {op:?}")
            }
            1 => {
                dirty = true;
                remove_and_reuse(&mut doc, &mut rng, &mut removed, &mut reused)
            }
            2 => {
                dirty = true;
                clear_children(&mut doc, &mut rng, &mut removed)
            }
            3 => {
                let (description, viewport_changed) =
                    scroll_or_viewport(&mut doc, &mut engine, &mut text, &mut rng, &mut scroll);
                if viewport_changed {
                    dirty = true;
                } else if !dirty {
                    compare_at_scroll(&doc, &mut engine, &mut text, scroll)
                        .map_err(|err| format!("step {step}: after scroll: {err}"))?;
                }
                description
            }
            4 => {
                doc.resolve_styles();
                let _ = engine.layout_document_incremental(&mut doc, &mut text);
                dirty = false;
                compare_at_scroll(&doc, &mut engine, &mut text, scroll)
                    .map_err(|err| format!("step {step}: layout: {err}"))?;
                "layout".to_string()
            }
            // A caller lays the page out before it reads, so a removed node is gone by then.
            _ if dirty => "read skipped".to_string(),
            _ => read_step(
                &mut doc,
                &mut engine,
                &mut text,
                &mut rng,
                &removed,
                &reused,
                &detached,
            )
            .map_err(|err| format!("step {step}: {err}"))?,
        };
        log.push(format!("{step}: {description}"));
        if log.len() > 8 {
            log.remove(0);
        }
    }
    Ok(())
}
#[derive(Clone, Copy)]
enum Cut {
    Node(usize),
    Attr(usize, &'static str),
}
fn cut_doc(seed: u64, cuts: &[Cut]) -> Document {
    let mut doc = build_doc(&mut Rng::new(seed));
    add_spacer(&mut doc);
    for cut in cuts {
        let (elements, texts) = nodes(&doc);
        let all: Vec<NodeId> = elements.into_iter().chain(texts).collect();
        match *cut {
            Cut::Node(at) => {
                doc.remove_node(all[at]);
            }
            Cut::Attr(at, name) => {
                let local = markup5ever::LocalName::from(name);
                doc.remove_attr(all[at], &local, wave_dom::NamespaceId::None);
            }
        }
    }
    doc
}
fn first_layout_error(seed: u64, cuts: &[Cut]) -> Option<String> {
    let run = || {
        let mut doc = cut_doc(seed, cuts);
        let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
        doc.resolve_styles();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        compare_at_scroll(&doc, &mut engine, &mut text, (0.0, 0.0))
    };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(result) => result.err(),
        Err(_) => Some("panic".to_string()),
    }
}
#[test]
fn probe_open() {
    for (name, body) in [
        ("vert", "<div><div class=vert>sit narrow dolor lorem</div><div></div></div>"),
        ("cols", "<div><div class=cols><span>narrow lorem ipsum wide wide</span></div></div>"),
        ("colsdiv", "<div><div><div class=cols><div><div>amet sit amet</div></div></div></div></div>"),
        ("colsvert", "<div><div class=cols><span><div class=vert>dolor ipsum narrow dolor</div></span></div></div>"),
    ] {
        let html = format!(
            "<!doctype html><html><head><style>{}</style></head><body><div style='height:6000px'></div>{body}</body></html>",
            crate::incremental_random_tests::STYLE
        );
        let mut doc = Document::from_html(&html);
        doc.resolve_styles();
        let dump = |label: &str, doc: &Document, engine: &LayoutEngine| {
            let rects: Vec<String> = nodes(doc).0.iter().skip(5).map(|&node| format!("{:?}", engine.client_rects(node))).collect();
            eprintln!("PROBE {name} {label} {}", rects.join(" ; "));
        };
        let mut fresh = LayoutEngine::new();
        fresh.set_inline_eviction_enabled(false);
        let _ = fresh.layout_document(&doc, &mut TextContext::new());
        dump("fresh", &doc, &fresh);
        let (mut text, mut engine) = (TextContext::new(), LayoutEngine::new());
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        dump("first", &doc, &engine);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for node in nodes(&doc).0 {
                open_for_read(&doc, &mut engine, &mut text, node);
            }
            dump("opened", &doc, &engine);
        }));
    }
}
#[test]
fn shrink_first_layout() {
    let mut shown = 0;
    for seed in 1..=60u64 {
        if first_layout_error(seed, &[]).is_none() {
            continue;
        }
        let mut cuts = Vec::new();
        loop {
            let doc = cut_doc(seed, &cuts);
            let (elements, texts) = nodes(&doc);
            let count = elements.len() + texts.len();
            let found = (1..count)
                .map(Cut::Node)
                .chain((1..elements.len()).flat_map(|at| {
                    ["style", "class"]
                        .into_iter()
                        .filter(|name| {
                            let local = markup5ever::LocalName::from(*name);
                            doc.attr(elements[at], &local).is_some()
                        })
                        .map(move |name| Cut::Attr(at, name))
                        .collect::<Vec<_>>()
                }))
                .find(|&cut| {
                    let mut next = cuts.clone();
                    next.push(cut);
                    first_layout_error(seed, &next).is_some()
                });
            match found {
                Some(cut) => cuts.push(cut),
                None => break,
            }
        }
        let doc = cut_doc(seed, &cuts);
        eprintln!(
            "SHRUNK {seed}: {:?}\nPAGE {}",
            first_layout_error(seed, &cuts),
            doc.outer_html(nodes(&doc).0[0])
        );
        shown += 1;
        if shown == 12 {
            break;
        }
    }
}
#[test]
fn hostile_edits_do_not_expose_stale_state() {
    let mut failures = Vec::new();
    for seed in 1..=60u64 {
        let mut log = Vec::new();
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_seed(seed, &mut log)));
        let failure = match result {
            Ok(Ok(())) => None,
            Ok(Err(err)) => Some(format!("seed {seed}: {err}")),
            Err(payload) => {
                let message = payload
                    .downcast_ref::<&str>()
                    .map(|message| (*message).to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "panic".to_string());
                Some(format!("seed {seed} panicked: {message}"))
            }
        };
        if let Some(mut detail) = failure {
            detail.push_str(&format!("\nlast steps: {}", log.join(" | ")));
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
