// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
use super::{GIVE_UP_TRIALS, KEPT_TRIALS};
use crate::fragment::LineItem;
use crate::LayoutEngine;
use wave_dom::Document;
use wave_text::TextContext;
const CSS: &str = "body{margin:0;font:10px/12px Arimo}td,th{padding:1px}table.col{border-collapse:collapse}table.sep{border-collapse:separate;border-spacing:2px}.h14{height:14px}.h30{height:30px}.h10{height:10px}.h18{height:18px}.h24{height:24px}.h40{height:40px}.p30{height:30%}.p40{height:40%}.p50{height:50%}.pct{height:50%}.p{position:relative}.o{overflow:auto}.h{visibility:hidden}.c{visibility:collapse}.r{direction:rtl}.v{writing-mode:vertical-rl}.fl{float:left;width:8px;height:6px}.ib{display:inline-block;width:10px;height:5px}.ab{position:absolute;left:2px;top:1px;width:5px;height:4px}.vb{vertical-align:baseline}.vm{vertical-align:middle}.vt{vertical-align:bottom}.vtop{vertical-align:top}.flex{display:flex}.item{flex:1}.cols{columns:2;width:120px}.h120{height:120px}";
const CH: [&str; 4] = ["", "h14", "p40", "h30"];
const RH: [&str; 4] = ["", "h10", "p30", "h18"];
const VS: [&str; 4] = ["", "", "h", "c"];
const EX: [&str; 10] = ["", "p", "o", "h", "c", "r", "v", "h", "c", ""];
const TE: [&str; 8] = ["", "h24", "p50", "h40", "r", "v", "r h24", "v p50"];
const VA: [&str; 4] = ["vb", "vm", "vt", "vtop"];
const PARTS: &str = "<div class=pct>x</div>|<div class=fl></div><span class=ib></span>|<div class=ab></div>|<div class=p><div class=ab></div></div>|<div class=o style='height:12px'>x</div>";
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
}
fn describe_item(item: &LineItem) -> String {
    match item {
        LineItem::TextRun { x, y, width, .. } => format!("text {x} {y} {width}"),
        LineItem::AtomicBox { x, y, .. } => format!("atomic {x} {y}"),
        LineItem::InlineBoxDecoration { rect, .. } => format!("inline {rect:?}"),
    }
}
fn describe(engine: &LayoutEngine) -> Vec<String> {
    let (tree, boxes) = (engine.fragments(), engine.boxes());
    let mut out = Vec::new();
    let mut stack: Vec<_> = tree.root().into_iter().map(|id| (id, 0)).collect();
    while let Some((id, depth)) = stack.pop() {
        let Some(f) = tree.get(id) else { continue };
        let kind = boxes.get(f.box_id).map(|node| node.kind);
        let (scroll, ink) = (f.scroll_overflow(tree), f.ink_overflow(tree));
        let baselines = [f.first_baseline(), f.last_baseline()];
        let flow = [f.is_positioned(), f.is_float(), f.is_fixed_position()];
        let info = format!(
            "{:?} {:?} {:?} {scroll:?} {ink:?} {baselines:?} {flow:?}",
            f.node_id,
            f.border_rect,
            f.margin(tree)
        );
        out.push(format!("{depth} {kind:?} {info}"));
        for line in tree.lines_for(f) {
            let l = (line.rect, line.baseline, line.ascent, line.descent);
            out.push(format!("line {l:?}"));
            out.extend(tree.line_items(line).iter().map(describe_item));
        }
        stack.extend(tree.children(id).map(|child| (child, depth + 1)));
    }
    out
}
fn layout_tree(doc: &Document, text: &mut TextContext, give_up: bool) -> (Vec<String>, u32) {
    GIVE_UP_TRIALS.with(|flag| flag.set(give_up));
    KEPT_TRIALS.with(|count| count.set(0));
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document(doc, text);
    let kept = KEPT_TRIALS.with(|count| count.get());
    GIVE_UP_TRIALS.with(|flag| flag.set(false));
    (describe(&engine), kept)
}
fn assert_same(doc: &Document, text: &mut [TextContext; 2], label: &str, html: &str) -> u32 {
    let (kept_tree, kept) = layout_tree(doc, &mut text[0], false);
    let (given_tree, given) = layout_tree(doc, &mut text[1], true);
    assert_eq!(given, 0, "{label}: giving every trial up kept one\n{html}");
    let different = kept_tree.iter().zip(&given_tree).find(|(a, b)| a != b);
    assert!(different.is_none(), "{label}: {different:#?}\n{html}");
    assert_eq!(kept_tree.len(), given_tree.len(), "{label}\n{html}");
    kept
}
fn content(rng: &mut Rng, depth: usize) -> String {
    match rng.below(20) {
        0 => return String::new(),
        1 if depth < 2 => return table_html(rng, depth + 1),
        _ => {}
    }
    let mut inner = String::new();
    for part in PARTS.split('|') {
        inner.push_str(rng.pick(&["", "", "", "", part]));
    }
    inner.push_str(rng.pick(&["a", "two words", "wide text that wraps", "x y z"]));
    inner
}
fn table_html(rng: &mut Rng, depth: usize) -> String {
    let class = format!("{} {}", rng.pick(&["col", "sep"]), rng.pick(&TE));
    let mut html = format!("<table class='{class}'>");
    html.push_str(rng.pick(&["", "", "", "<caption>cap</caption>"]));
    for _ in 0..1 + rng.below(3) {
        let row = format!("{} {}", rng.pick(&RH), rng.pick(&VS));
        html.push_str(&format!("<tr class='{row}'>"));
        for _ in 0..1 + rng.below(3) {
            let cell = format!("{} {} {}", rng.pick(&CH), rng.pick(&EX), rng.pick(&VA));
            let attrs = rng.pick(&["", "", "", " rowspan=2", " colspan=2"]);
            let inner = content(rng, depth);
            html.push_str(&format!("<td{attrs} class='{cell}'>{inner}</td>"));
        }
        html.push_str("</tr>");
    }
    html.push_str("</table>");
    match rng.below(4) {
        0 => format!("<div class=flex><div class=item>{html}</div></div>"),
        1 => format!("<div class=cols>{html}</div>"),
        2 => format!("<div class=h120>{html}</div>"),
        _ => html,
    }
}
#[test]
fn kept_cell_trials_match_layouts_that_give_them_up() {
    let mut text = [TextContext::new(), TextContext::new()];
    let mut rng = Rng(0x51ed_270b_u64.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let (mut total_kept, mut gave_up) = (0u32, 0usize);
    for index in 0..250 {
        let body = match index {
            0 => "<table><tr><td><div class=ab></div></td></tr></table>".into(),
            _ => table_html(&mut rng, 0),
        };
        let html = format!("<!doctype html><style>{CSS}</style><body>{body}</body>");
        let mut doc = Document::from_html(&html);
        doc.resolve_styles();
        let label = format!("table {index}");
        let kept = assert_same(&doc, &mut text, &label, &html);
        total_kept += kept;
        let found = doc.query_selector_all(doc.root(), "td,th");
        let cells = found.expect("selector");
        gave_up += usize::from(kept < cells.len() as u32);
        let cell = cells[0];
        let children = doc.children(cell);
        let text_node = children.into_iter().find(|&n| doc.text(n).is_some());
        match text_node {
            Some(node) => assert!(doc.set_text(node, "changed words here")),
            None => assert!(doc.set_inner_html(cell, "changed words here")),
        }
        doc.resolve_styles();
        let after = assert_same(&doc, &mut text, &format!("{label} changed"), &html);
        total_kept += after;
    }
    assert!(total_kept > 0, "the random tables kept no trial");
    assert!(gave_up > 0, "no random table gave a trial up");
}
#[test]
fn a_kept_trial_leaves_no_undo_log_for_the_rest_of_the_page() {
    let cells = "<table><tr><td>a</td><td>b</td></tr></table>";
    let paragraphs = "<p>c</p>".repeat(500);
    let html = format!("<!doctype html><body>{cells}{paragraphs}</body>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    KEPT_TRIALS.with(|count| count.set(0));
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document(&doc, &mut TextContext::new());
    assert_eq!(KEPT_TRIALS.with(|count| count.get()), 2);
    let peak = engine.fragments().inline_log_peak();
    assert!(peak < 50, "{peak} entries");
}
#[test]
fn a_trial_keeps_the_lines_of_its_final_place() {
    let html = "<!doctype html><style>body{margin:0;font:10px/12px Arimo}</style><body>\
        <div style='height:1650px'></div>\
        <table><tr><td style='position:relative;top:100px'>\
        <div style='height:300px;padding-top:60px'>words</div></td></tr></table></body>";
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let mut text = [TextContext::new(), TextContext::new()];
    assert_same(&doc, &mut text, "relative cell near band", html);
}
