// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Debug dumps of layout state, and test-only layout probes.

use std::fmt::Write as _;

use wasm_bindgen::prelude::*;
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::box_tree::BoxTree;
use wave_layout::fragment::{Fragment, FragmentTree, LineBox, LineItem};
use wave_layout::geometry::PhysicalRect;
use wave_layout::query;
use wave_layout::style_extract::{BoxStyle, OverflowMode, PositionKind};
use wave_layout::sweep::FloatsProbe;
use wave_layout::sweep::GeneratedProbe;
use wave_layout::sweep::IntrinsicProbe;
use wave_layout::sweep::LinesProbe;
use wave_layout::sweep::ReadProbe;
use wave_layout::sweep::ReadScrollProbe;
use wave_layout::sweep::ReadTransformProbe;
use wave_layout::sweep::{Since, SweepProbe};
use wave_layout::sweep::TableProbe;
use wave_layout::{BoxId, LayoutEngine};

use crate::layout::geometry::{bounding_rect_for_node, bounding_rect_for_node_with_scroll};
use crate::DomHandle;

/// A sweep over one page, for the bench.
#[wasm_bindgen]
pub struct SweepHandle(
    SweepProbe,
    std::rc::Weak<std::cell::RefCell<crate::wave_doc::WaveDoc>>,
    Option<Stamp>,
);

// wasm-bindgen needs this marker. The weak reference is only used to compare identity.
impl std::panic::RefUnwindSafe for SweepHandle {}

#[derive(PartialEq)]
struct Stamp {
    style: u32,
    resolves: [u32; 2],
    damage: wave_dom::Damage,
}

impl Stamp {
    fn clean(handle: &DomHandle, doc: &Document) -> Option<Self> {
        // Pending changes set layout_dirty. A resolve can clear it and the DOM lists,
        // but advances one of the two counts, including for animation-only resolves.
        let resolves = handle.resolve_counts.get();
        let damage = doc.raw_damage();
        if handle.layout_dirty.get()
            || resolves.contains(&u32::MAX)
            || !(damage.is_empty() || damage == wave_dom::Damage::PAINT)
            || doc.child_changes().is_some()
            || !doc.emptied_lists()?.is_empty()
            || doc.has_unstyled_change()
            || doc.is_layout_dirty(doc.root())
            || doc.has_dirty_layout_descendants(doc.root())
        {
            return None;
        }
        Some(Self {
            damage,
            style: doc.style_epoch(),
            resolves,
        })
    }
}

#[wasm_bindgen]
impl SweepHandle {
    pub fn report(&self) -> String {
        self.0.report().to_owned()
    }

    pub fn result(&self) -> String {
        self.0.result()
    }

    /// Field counts, round trip and timings of frozen record chunks, for the bench.
    #[wasm_bindgen(js_name = "debugFreeze")]
    pub fn debug_freeze(&self, mode: u32, reps: u32) -> String {
        wave_layout::sweep::freeze_probe::probe(&self.0, mode, reps)
    }

    /// Build the marks of an edit, sweep fresh and check that the marks explain every difference.
    #[wasm_bindgen(js_name = "debugReuse")]
    pub fn debug_reuse(&mut self, handle: &DomHandle, edit: &str, flags: u32) -> String {
        let marks = style_and_mark(&self.0, handle, flags);
        handle.ensure_layout();
        let mut doc = handle.doc.borrow_mut();
        let doc = &mut *doc;
        wave_layout::sweep::reuse_probe::check(
            &mut self.0,
            &doc.layout,
            &doc.dom,
            &mut doc.text,
            &marks,
            edit,
        )
    }

    /// Update the records of the last sweep after an edit, without a fresh sweep.
    #[wasm_bindgen(js_name = "debugUpdate")]
    pub fn debug_update(&mut self, handle: &DomHandle, edit: &str) -> String {
        let marks = style_and_mark(&self.0, handle, 0);
        let mut doc = handle.doc.borrow_mut();
        let doc = &mut *doc;
        wave_layout::sweep::reuse_probe::debug_update(
            &mut self.0,
            &doc.layout,
            &doc.dom,
            &mut doc.text,
            &marks,
            edit,
        )
    }

    /// Update the records and compare them with a fresh sweep.
    #[wasm_bindgen(js_name = "debugUpdateCheck")]
    pub fn debug_update_check(&mut self, handle: &DomHandle, edit: &str) -> String {
        let marks = style_and_mark(&self.0, handle, 0);
        handle.ensure_layout();
        let mut doc = handle.doc.borrow_mut();
        let doc = &mut *doc;
        wave_layout::sweep::reuse_probe::debug_update_check(
            &mut self.0,
            &doc.layout,
            &doc.dom,
            &mut doc.text,
            &marks,
            edit,
        )
    }
}

/// Style the edited page and mark the records of the last sweep that the edit touched.
fn style_and_mark(
    probe: &SweepProbe,
    handle: &DomHandle,
    flags: u32,
) -> wave_layout::sweep::reuse_probe::ReuseMarks {
    let mut doc = handle.doc.borrow_mut();
    let doc = &mut *doc;
    let emptied = doc.dom.emptied_lists();
    let raw_damage = doc.dom.raw_damage();
    doc.resolve_style_only(0.0);
    wave_layout::sweep::reuse_probe::build_marks(
        probe,
        &doc.dom,
        flags,
        emptied.as_deref(),
        raw_damage,
    )
}

/// The lines of a page on demand, for the bench.
#[wasm_bindgen]
pub struct LinesHandle(LinesProbe);

#[wasm_bindgen]
impl LinesHandle {
    pub fn report(&self) -> String {
        self.0.report().to_owned()
    }
}

fn debug_write_pseudo_child(
    handle: &DomHandle,
    doc: &Document,
    child_id: NodeId,
    out: &mut String,
) {
    let Some(links) = doc.links(child_id) else {
        return;
    };
    if links.kind == NodeKind::Text {
        let text = doc.text(child_id).unwrap_or("");
        let _ = writeln!(
            out,
            "    child #{}: text={:?}",
            handle.external_node_id(child_id),
            text
        );
    } else {
        let _ = writeln!(
            out,
            "    child #{}: (non-text)",
            handle.external_node_id(child_id)
        );
    }
}

fn node_display(styles: &style::properties::ComputedValues) -> String {
    format!("{:?}", *styles.get_display())
}

fn inline_span_fragments(
    tree: &FragmentTree,
    fragment: &Fragment,
) -> Vec<(usize, NodeId, PhysicalRect)> {
    let mut out = Vec::new();
    for (line_index, line) in tree.lines_for(fragment).iter().enumerate() {
        for item in tree.line_items(line) {
            let LineItem::InlineBoxDecoration {
                node_id: Some(node_id),
                rect,
                ..
            } = item
            else {
                continue;
            };
            out.push((line_index, *node_id, *rect));
        }
    }
    out
}

fn line_item_bounds(tree: &FragmentTree, line: &LineBox) -> Option<(f32, f32)> {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    for item in tree.line_items(line) {
        match item {
            LineItem::TextRun { x, width, .. } => {
                min_x = min_x.min(*x);
                max_x = max_x.max(*x + *width);
            }
            LineItem::InlineBoxDecoration { rect, .. } => {
                min_x = min_x.min(rect.x);
                max_x = max_x.max(rect.x + rect.width);
            }
            LineItem::AtomicBox { x, .. } => {
                min_x = min_x.min(*x);
                max_x = max_x.max(*x);
            }
        }
    }
    (min_x <= max_x).then_some((min_x, max_x))
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "debugDumpNodeChildren")]
    pub fn debug_dump_node_children(&self, node_id: u32) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return format!("no node #{}", node_id);
        };
        let doc = self.doc.borrow();
        let Some(links) = doc.links(internal_id) else {
            return format!("no node #{}", node_id);
        };
        let _ = links;
        let mut out = String::new();
        let _ = writeln!(out, "node #{} children:", node_id);
        let _ = writeln!(
            out,
            "  before: {:?}",
            doc.pe_by_index(internal_id, 1)
                .map(|id| self.external_node_id(id))
        );
        let _ = writeln!(
            out,
            "  after: {:?}",
            doc.pe_by_index(internal_id, 0)
                .map(|id| self.external_node_id(id))
        );
        let children: Vec<u32> = doc
            .children(internal_id)
            .iter()
            .map(|id| self.external_node_id(*id))
            .collect();
        let _ = writeln!(out, "  children: {:?}", children);
        let fragments: Vec<u32> = doc
            .layout
            .fragments()
            .fragments_for_node(internal_id)
            .iter()
            .map(|id| id.index())
            .collect();
        let _ = writeln!(out, "  fragments: {:?}", fragments);
        out
    }

    #[wasm_bindgen(js_name = "debugDumpNodeLayout")]
    pub fn debug_dump_node_layout(&self, node_id: u32) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return format!("no node #{}", node_id);
        };
        let doc = self.doc.borrow();
        let Some(_) = doc.links(internal_id) else {
            return format!("no node #{}", node_id);
        };
        let tree = doc.layout.fragments();
        let Some(frag_id) = tree.fragments_for_node(internal_id).first().copied() else {
            return format!("node #{}: no layout fragments", node_id);
        };
        let Some(fragment) = tree.get(frag_id) else {
            return format!("node #{}: no layout fragments", node_id);
        };
        let mut out = String::new();
        let rect = fragment.border_rect;
        let origin = query::doc_position(tree, frag_id).unwrap_or_default();
        let parent = fragment
            .parent
            .and_then(|id| tree.get(id))
            .and_then(|parent| parent.node_id)
            .map(|id| self.external_node_id(id));
        let _ = writeln!(
            out,
            "node #{}: location=({:.1},{:.1}), size={:.1}x{:.1}, absolute=({:.1},{:.1}), layout_parent={:?}",
            node_id, rect.x, rect.y, rect.width, rect.height, origin.x, origin.y, parent,
        );
        let border = fragment.border(tree);
        let padding = fragment.padding(tree);
        let _ = writeln!(
            out,
            "  border=({:.1},{:.1},{:.1},{:.1}) padding=({:.1},{:.1},{:.1},{:.1})",
            border.left,
            border.right,
            border.top,
            border.bottom,
            padding.left,
            padding.right,
            padding.top,
            padding.bottom,
        );
        if let Some(element) = doc.element(internal_id) {
            let _ = writeln!(out, "  tag=<{}>", element.local_name);
        }
        if let Some(styles) = doc.primary_styles(internal_id) {
            let position = *styles.get_box().get_position();
            let _ = writeln!(out, "  position={:?}", position);
        }
        out
    }

    #[wasm_bindgen(js_name = "debugDumpPseudoElements")]
    pub fn debug_dump_pseudo_elements(&self, node_id: u32) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return format!("no node #{}", node_id);
        };
        let doc = self.doc.borrow();
        let Some(_) = doc.links(internal_id) else {
            return format!("no node #{}", node_id);
        };
        let tree = doc.layout.fragments();
        let rect = tree
            .fragments_for_node(internal_id)
            .first()
            .and_then(|&id| tree.get(id))
            .map_or((0.0, 0.0, 0.0, 0.0), |fragment| {
                (
                    fragment.border_rect.x,
                    fragment.border_rect.y,
                    fragment.border_rect.width,
                    fragment.border_rect.height,
                )
            });
        let mut out = String::new();
        let _ = writeln!(
            out,
            "node #{} @ ({:.1}, {:.1}) {:.1}x{:.1} pseudo-elements:",
            node_id, rect.0, rect.1, rect.2, rect.3,
        );
        for (label, pe_id) in [
            ("::before", doc.pe_by_index(internal_id, 1)),
            ("::after", doc.pe_by_index(internal_id, 0)),
        ] {
            let Some(id) = pe_id else {
                let _ = writeln!(out, "  {}: none", label);
                continue;
            };
            let external_id = self.external_node_id(id);
            let _ = writeln!(out, "  {}: pe-node-id={}", label, external_id);
            if doc.links(id).is_none() {
                continue;
            }
            if let Some(&frag_id) = tree.fragments_for_node(id).first() {
                if let Some(fragment) = tree.get(frag_id) {
                    let r = fragment.border_rect;
                    let _ = writeln!(
                        out,
                        "    pe layout: ({:.1}, {:.1}) {:.1}x{:.1}",
                        r.x, r.y, r.width, r.height,
                    );
                }
            }
            let children: Vec<u32> = doc
                .children(id)
                .iter()
                .map(|child| self.external_node_id(*child))
                .collect();
            let _ = writeln!(out, "    children: {:?}", children);
            if let Some(styles) = doc.primary_styles(id) {
                let font = styles.get_font();
                let _ = writeln!(out, "    font-size={:?}", font.font_size.used_size.0.px());
                let _ = writeln!(out, "    display={}", node_display(&styles));
                let counters = styles.get_counters();
                let _ = writeln!(out, "    content={:?}", counters.content);
            } else {
                let _ = writeln!(out, "    no primary_styles");
            }
            for child_id in doc.children(id) {
                debug_write_pseudo_child(self, &doc.dom, child_id, &mut out);
            }
        }
        out
    }

    #[wasm_bindgen(js_name = "debugDumpBorderColors")]
    pub fn debug_dump_border_colors(&self, node_id: u32) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return format!("no node #{}", node_id);
        };
        let doc = self.doc.borrow();
        let Some(_) = doc.links(internal_id) else {
            return format!("no node #{}", node_id);
        };
        let Some(primary) = doc.primary_styles(internal_id) else {
            return format!("node #{} has no primary_styles", node_id);
        };
        let current_color = *primary.get_color();
        let border = primary.get_border();
        let top = border.border_top_color.resolve_to_absolute(&current_color);
        let right = border
            .border_right_color
            .resolve_to_absolute(&current_color);
        let bottom = border
            .border_bottom_color
            .resolve_to_absolute(&current_color);
        let left = border.border_left_color.resolve_to_absolute(&current_color);
        let mut out = String::new();
        let _ = writeln!(out, "node #{} border colors:", node_id);
        let _ = writeln!(out, "  top    = {:?}", top);
        let _ = writeln!(out, "  right  = {:?}", right);
        let _ = writeln!(out, "  bottom = {:?}", bottom);
        let _ = writeln!(out, "  left   = {:?}", left);
        let _ = writeln!(out, "  border-top-style    = {:?}", border.border_top_style);
        let _ = writeln!(
            out,
            "  border-right-style  = {:?}",
            border.border_right_style
        );
        let _ = writeln!(
            out,
            "  border-bottom-style = {:?}",
            border.border_bottom_style
        );
        let _ = writeln!(
            out,
            "  border-left-style   = {:?}",
            border.border_left_style
        );
        out
    }

    #[wasm_bindgen(js_name = "debugDumpLineOffsets")]
    pub fn debug_dump_line_offsets(&self) -> String {
        self.ensure_layout();
        let doc = self.doc.borrow();
        let tree = doc.layout.fragments();
        let mut out = String::new();
        for (nid, _) in doc.iter_nodes() {
            let Some(element) = doc.element(nid) else {
                continue;
            };
            let tag = element.local_name.to_string();
            for &frag_id in tree.fragments_for_node(nid) {
                let Some(fragment) = tree.get(frag_id) else {
                    continue;
                };
                let border = fragment.border(tree);
                let padding = fragment.padding(tree);
                let content_left = border.left + padding.left;
                for (idx, line) in tree.lines_for(fragment).iter().enumerate() {
                    let (min_x, max_x) =
                        line_item_bounds(tree, line).unwrap_or((line.rect.x, line.rect.x));
                    let offset = min_x - line.rect.x;
                    let inline_min_coord = line.rect.x - content_left;
                    let _ = writeln!(
                        out,
                        "node #{} <{}> line#{}: offset={:.2}, inline_min_coord={:.2}, advance={:.2}",
                        self.external_node_id(nid),
                        tag,
                        idx,
                        offset,
                        inline_min_coord,
                        max_x - min_x,
                    );
                }
            }
        }
        out
    }

    #[cfg(test)]
    pub fn debug_dump_background_images(&self) -> String {
        let doc = self.doc.borrow();
        let mut out = String::new();
        for (id, _) in doc.iter_nodes() {
            let Some(styles) = doc.primary_styles(id) else {
                continue;
            };
            let mut states = Vec::new();
            for image in &styles.get_background().background_image.0 {
                let state = match image {
                    style::values::computed::Image::None => continue,
                    style::values::computed::Image::Url(url) => {
                        let url_str = url.url().map(|u| u.as_str().to_string());
                        match url_str {
                            Some(url) if doc.image_cache_has(&url) => "Some",
                            _ => "None",
                        }
                    }
                    _ => continue,
                };
                states.push(state);
            }
            if states.is_empty() {
                continue;
            }
            let _ = writeln!(
                out,
                "node {} bg_images: [{}]",
                self.external_node_id(id),
                states.join(", ")
            );
        }
        out
    }

    /// Lay out the page once more in a new engine, with the styles it has. Only for timing.
    #[wasm_bindgen(js_name = "debugLayoutAgain")]
    pub fn debug_layout_again(&self) -> usize {
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        let mut engine = LayoutEngine::new();
        engine.layout_document(&doc.dom, &mut doc.text).len()
    }

    /// Compare flex geometry with the unrounded layout of this page.
    #[wasm_bindgen(js_name = "debugFlexKernel")]
    pub fn debug_flex_kernel(&self) -> String {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        wave_layout::sweep::flex_probe(&doc.layout, &doc.dom, &mut doc.text)
    }

    /// Compare grid geometry with the unrounded layout of this page.
    #[wasm_bindgen(js_name = "debugGridKernel")]
    pub fn debug_grid_kernel(&self) -> String {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        wave_layout::sweep::grid_report(&doc.layout, &doc.dom, &mut doc.text)
    }

    /// Compare replaced element sizes and baselines with the layout of this page.
    #[wasm_bindgen(js_name = "debugReplacedProbe")]
    pub fn debug_replaced_probe(&self) -> String {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        wave_layout::sweep::replaced_probe(&doc.layout, &doc.dom, &mut doc.text)
    }

    /// Compare out-of-flow box geometry with the unrounded layout of this page.
    #[wasm_bindgen(js_name = "debugPositioned")]
    pub fn debug_positioned(&self) -> String {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        wave_layout::sweep::positioned_probe(&doc.layout, &doc.dom, &mut doc.text)
    }

    /// The layout engine of the last layout: records or old, its reason and its leaves.
    #[wasm_bindgen(js_name = "layoutEngineReport")]
    pub fn layout_engine_report(&self) -> String {
        self.ensure_layout();
        let doc = self.doc.borrow();
        doc.layout.layout_report()
    }

    /// Compare the sweep of `wave_layout::sweep` with the layout of the page.
    #[wasm_bindgen(js_name = "debugSweep")]
    pub fn debug_sweep(&self) -> SweepHandle {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        SweepHandle(
            SweepProbe::new(&doc.layout, &doc.dom, &mut doc.text),
            std::rc::Rc::downgrade(&self.doc),
            Stamp::clean(self, &doc.dom),
        )
    }

    /// Only the styles. On a page with a size container `flushStyles` lays out too.
    #[wasm_bindgen(js_name = "debugStyle")]
    pub fn debug_style(&self) {
        self.doc.borrow_mut().resolve_style_only(0.0);
    }

    /// Repeat the sweep, `step` pixels at a time and with at most `stops` stops. A `counted` run
    /// has its work in the result.
    #[wasm_bindgen(js_name = "debugSweepRun")]
    pub fn debug_sweep_run(
        &self,
        sweep: &mut SweepHandle,
        step: f32,
        stops: u32,
        root_width: Option<f32>,
        counted: Option<bool>,
    ) {
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        let stamp = Stamp::clean(self, &doc.dom);
        let owner = std::rc::Rc::downgrade(&self.doc);
        let since = if owner.ptr_eq(&sweep.1) && stamp.is_some() && stamp == sweep.2 {
            Since::Unchanged
        } else {
            Since::Unknown
        };
        sweep.0.run(
            &doc.layout,
            &doc.dom,
            &mut doc.text,
            step,
            stops,
            root_width,
            since,
            counted.unwrap_or(false),
        );
        sweep.1 = owner;
        sweep.2 = stamp;
    }

    /// Compare the float arithmetic of `wave_layout::sweep` with the layout of the page.
    #[wasm_bindgen(js_name = "debugFloatsProbe")]
    pub fn debug_floats_probe(&self) -> String {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        FloatsProbe::new(&doc.layout, &doc.dom).into_report()
    }

    /// Compare the table kernel of `wave_layout::sweep` with the layout of the page.
    #[wasm_bindgen(js_name = "debugTableKernel")]
    pub fn debug_table_kernel(&self) -> String {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        TableProbe::new(&mut doc.layout, &doc.dom, &mut doc.text).into_report()
    }

    /// Compare DOM intrinsic widths with the old engine's measurement.
    #[wasm_bindgen(js_name = "debugIntrinsicKernel")]
    pub fn debug_intrinsic_kernel(&self) -> String {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        IntrinsicProbe::new(&mut doc.layout, &doc.dom, &mut doc.text).into_report()
    }

    /// Compare the lines that `wave_layout::sweep::lines` shapes with the old line items.
    #[wasm_bindgen(js_name = "debugLines")]
    pub fn debug_lines(&self) -> LinesHandle {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        LinesHandle(LinesProbe::new(&mut doc.layout, &doc.dom, &mut doc.text))
    }

    /// Shape the band of one screen again, into the same buffer. Only for timing.
    #[wasm_bindgen(js_name = "debugLinesRun")]
    pub fn debug_lines_run(&self, lines: &mut LinesHandle) {
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        lines.0.run(&doc.dom, &mut doc.text);
    }

    /// Compare the geometry read from the sweep's records with LayoutView on the old fragments.
    #[wasm_bindgen(js_name = "debugRead")]
    pub fn debug_read(&self) -> String {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        ReadProbe::new(&mut doc.layout, &doc.dom, &mut doc.text).into_report()
    }

    /// Compare transforms and sticky offsets read from the sweep's records.
    #[wasm_bindgen(js_name = "debugReadTransform")]
    pub fn debug_read_transform(&self) -> String {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        ReadTransformProbe::new(&mut doc.layout, &doc.dom, &mut doc.text).into_report()
    }

    /// Compare the overflow and scroll answers of the sweep's records with LayoutView.
    #[wasm_bindgen(js_name = "debugReadScroll")]
    pub fn debug_read_scroll(&self) -> String {
        self.ensure_layout();
        let mut doc = self.doc.borrow_mut();
        let doc = &mut *doc;
        ReadScrollProbe::new(&mut doc.layout, &doc.dom, &mut doc.text).into_report()
    }

    /// Compare the generated text walker of `wave_layout::sweep` with the layout of the page.
    #[wasm_bindgen(js_name = "debugGenerated")]
    pub fn debug_generated(&self) -> String {
        self.ensure_layout();
        let doc = self.doc.borrow();
        GeneratedProbe::new(&doc.layout, &doc.dom).into_report()
    }

    #[wasm_bindgen(js_name = "debugDumpInlineLayouts")]
    pub fn debug_dump_inline_layouts(&self) -> String {
        self.ensure_layout();
        let doc = self.doc.borrow();
        let tree = doc.layout.fragments();
        let mut out = String::new();
        for (nid, _) in doc.iter_nodes() {
            let Some(element) = doc.element(nid) else {
                continue;
            };
            let tag = element.local_name.to_string();
            for &frag_id in tree.fragments_for_node(nid) {
                let Some(fragment) = tree.get(frag_id) else {
                    continue;
                };
                let lines = tree.lines_for(fragment);
                if lines.is_empty() {
                    continue;
                }
                let rect = fragment.border_rect;
                let display = doc
                    .primary_styles(nid)
                    .map_or_else(|| "?".to_string(), |styles| node_display(&styles));
                let text_align = doc.primary_styles(nid).map_or_else(
                    || "?".to_string(),
                    |styles| format!("{:?}", *styles.get_text_align()),
                );
                let text = doc.text_content(nid);
                let frags = inline_span_fragments(tree, fragment);
                let _ = writeln!(
                    out,
                    "node #{} <{}> @ ({:.1}, {:.1}) {:.1}x{:.1}: display={}, text-align={}, {} fragment(s), text={:?}",
                    self.external_node_id(nid),
                    tag,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    display,
                    text_align,
                    frags.len(),
                    text,
                );
                for (line_index, node_id, span) in frags {
                    let style_node_id = self.external_node_id(node_id);
                    let style_tag = doc
                        .element(node_id)
                        .map_or_else(|| "?".to_string(), |element| element.local_name.to_string());
                    let _ = writeln!(
                        out,
                        "  frag: x_start={:.2}, x_end={:.2}, width={:.2}, line={}, style_node_id={} <{}>",
                        span.x,
                        span.x + span.width,
                        span.width,
                        line_index,
                        style_node_id,
                        style_tag,
                    );
                }
            }
        }
        let boxes = doc.layout.boxes();
        for index in 0..boxes.len() as u32 {
            let Some(id) = wave_layout::BoxId::from_index(index) else {
                continue;
            };
            let Some(node) = boxes.get(id) else {
                continue;
            };
            if let Some(text) = boxes.synthetic_text_of(node) {
                let _ = writeln!(out, "synthetic text: {:?}", text);
            }
        }
        out
    }
}

#[cfg(test)]
fn find_box_for_node(tree: &BoxTree, node: NodeId) -> Option<BoxId> {
    let root = tree.root()?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if tree.get(id).is_some_and(|b| b.node_id == Some(node)) {
            return Some(id);
        }
        stack.extend(tree.children(id));
    }
    None
}

#[cfg(test)]
fn is_paint_layer_root(style: &BoxStyle) -> bool {
    style.position != PositionKind::Static
        || !matches!(style.overflow_x, OverflowMode::Visible)
        || !matches!(style.overflow_y, OverflowMode::Visible)
        || style.has_contain_cb()
}

#[cfg(test)]
fn clips_descendants(style: &BoxStyle) -> bool {
    !matches!(style.overflow_x, OverflowMode::Visible)
        || !matches!(style.overflow_y, OverflowMode::Visible)
        || style.has_contain_cb()
}

#[cfg(test)]
fn containing_block_node(tree: &FragmentTree, boxes: &BoxTree, child: NodeId) -> Option<NodeId> {
    let frag_id = *tree.fragments_for_node(child).first()?;
    let parent_id = tree.get(frag_id)?.parent?;
    let parent = tree.get(parent_id)?;
    parent
        .node_id
        .or_else(|| boxes.get(parent.box_id).and_then(|b| b.node_id))
}

#[cfg(test)]
fn containing_block_is_next_layer_root(boxes: &BoxTree, flow_box: BoxId, cb: NodeId) -> bool {
    let mut current = boxes.get(flow_box).and_then(|b| b.parent);
    while let Some(box_id) = current {
        let Some(node) = boxes.get(box_id) else {
            return false;
        };
        if node.node_id == Some(cb) {
            return true;
        }
        let Some(style) = boxes.style(box_id) else {
            return false;
        };
        if is_paint_layer_root(style) || style.creates_stacking_context(false) {
            return false;
        }
        current = node.parent;
    }
    false
}

#[cfg(test)]
fn clipped_below(boxes: &BoxTree, flow_box: BoxId, cb: NodeId) -> bool {
    let mut current = boxes.get(flow_box).and_then(|b| b.parent);
    for _ in 0..512 {
        let Some(box_id) = current else {
            return true;
        };
        let Some(node) = boxes.get(box_id) else {
            return true;
        };
        if node.node_id == Some(cb) {
            return false;
        }
        if boxes.style(box_id).is_some_and(clips_descendants) {
            return true;
        }
        current = node.parent;
    }
    true
}

#[cfg(test)]
fn is_rehomed_paint_child(
    boxes: &BoxTree,
    tree: &FragmentTree,
    flow_node: NodeId,
    flow_box: BoxId,
    child_box: BoxId,
) -> bool {
    let Some(child_node) = boxes.get(child_box).and_then(|b| b.node_id) else {
        return false;
    };
    let Some(style) = boxes.style(child_box) else {
        return false;
    };
    if !matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) {
        return false;
    }
    if style.z_index.unwrap_or(0) != 0 {
        return false;
    }
    let Some(cb) = containing_block_node(tree, boxes, child_node) else {
        return false;
    };
    if cb == flow_node {
        return false;
    }
    if style.position == PositionKind::Fixed && clipped_below(boxes, flow_box, cb) {
        return false;
    }
    let flow_is_layer = boxes
        .style(flow_box)
        .is_some_and(|flow| is_paint_layer_root(flow) || flow.creates_stacking_context(false));
    if flow_is_layer {
        return true;
    }
    !containing_block_is_next_layer_root(boxes, flow_box, cb)
}

#[cfg(test)]
fn is_dom_descendant(doc: &Document, node: NodeId, root: NodeId) -> bool {
    let mut current = doc.links(node).and_then(|links| links.parent);
    while let Some(parent) = current {
        if parent == root {
            return true;
        }
        current = doc.links(parent).and_then(|links| links.parent);
    }
    false
}

#[cfg(test)]
impl DomHandle {
    /// getBoundingClientRect's rect as `(x, y, width, height)`, with no
    /// catch_unwind, so a panic in the geometry fails the test.
    pub fn test_bounding_rect(&self, node_id: u32) -> (f32, f32, f32, f32) {
        self.ensure_layout();
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return (0.0, 0.0, 0.0, 0.0);
        };
        let doc = self.doc.borrow();
        let rect = bounding_rect_for_node(&doc, node_id);
        (rect.x, rect.y, rect.width, rect.height)
    }

    /// The containing block that claimed an out-of-flow box, or `None`
    /// for an in-flow box.
    pub fn test_containing_block(&self, node_id: u32) -> Option<u32> {
        use style::properties::generated::longhands::position::computed_value::T as Position;
        let node_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        let position = doc
            .primary_styles(node_id)
            .map_or(Position::Static, |styles| *styles.get_box().get_position());
        if !matches!(position, Position::Absolute | Position::Fixed) {
            return None;
        }
        let tree = doc.layout.fragments();
        let frag_id = tree.fragments_for_node(node_id).first().copied()?;
        let parent = tree.get(frag_id)?.parent?;
        let parent_node = tree.get(parent)?.node_id?;
        Some(self.external_node_id(parent_node))
    }

    /// Every `(out-of-flow box, containing block)` claim, sorted.
    pub fn test_oof_containing_blocks(&self) -> Vec<(u32, u32)> {
        use style::properties::generated::longhands::position::computed_value::T as Position;
        let Ok(doc) = self.doc.try_borrow() else {
            return Vec::new();
        };
        let tree = doc.layout.fragments();
        let mut claims: Vec<(u32, u32)> = doc
            .iter_nodes()
            .filter_map(|(node_id, _)| {
                let position = doc
                    .primary_styles(node_id)
                    .map_or(Position::Static, |styles| *styles.get_box().get_position());
                if !matches!(position, Position::Absolute | Position::Fixed) {
                    return None;
                }
                let frag_id = tree.fragments_for_node(node_id).first().copied()?;
                let parent = tree.get(frag_id)?.parent?;
                let parent_node = tree.get(parent)?.node_id?;
                Some((
                    self.external_node_id(node_id),
                    self.external_node_id(parent_node),
                ))
            })
            .collect();
        claims.sort_unstable();
        claims
    }

    /// A node's resolved layout children.
    pub fn test_layout_children(&self, node_id: u32) -> Vec<u32> {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let Ok(doc) = self.doc.try_borrow() else {
            return Vec::new();
        };
        let boxes = doc.layout.boxes();
        let mut children = Vec::new();
        if let Some(box_id) = find_box_for_node(boxes, node_id) {
            for child in boxes.children(box_id) {
                let Some(child_node) = boxes.get(child).and_then(|b| b.node_id) else {
                    continue;
                };
                let ext = self.external_node_id(child_node);
                if !children.contains(&ext) {
                    children.push(ext);
                }
            }
            return children;
        }
        let Some(root) = boxes.root() else {
            return children;
        };
        let mut stack = vec![root];
        while let Some(box_id) = stack.pop() {
            let mut kids: Vec<BoxId> = boxes.children(box_id).collect();
            kids.reverse();
            stack.extend(kids);
            let Some(node) = boxes.get(box_id) else {
                continue;
            };
            let Some(child_node) = node.node_id else {
                continue;
            };
            if !is_dom_descendant(&doc, child_node, node_id) {
                continue;
            }
            let parent_node = node
                .parent
                .and_then(|parent| boxes.get(parent))
                .and_then(|parent| parent.node_id);
            if parent_node.is_some_and(|parent| is_dom_descendant(&doc, parent, node_id)) {
                continue;
            }
            let ext = self.external_node_id(child_node);
            if !children.contains(&ext) {
                children.push(ext);
            }
        }
        children
    }

    pub fn test_placed_floats(&self, node_id: u32) -> bool {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let Ok(doc) = self.doc.try_borrow() else {
            return false;
        };
        let tree = doc.layout.fragments();
        let Some(frag_id) = tree.fragments_for_node(node_id).first().copied() else {
            return false;
        };
        let mut stack: Vec<_> = tree.children(frag_id).collect();
        while let Some(id) = stack.pop() {
            let Some(fragment) = tree.get(id) else {
                continue;
            };
            if fragment.is_float() {
                return true;
            }
            stack.extend(tree.children(id));
        }
        false
    }

    pub fn test_rehomed_paint_children(&self, node_id: u32) -> Vec<u32> {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let Ok(doc) = self.doc.try_borrow() else {
            return Vec::new();
        };
        let boxes = doc.layout.boxes();
        let tree = doc.layout.fragments();
        let Some(flow_box) = find_box_for_node(boxes, node_id) else {
            return Vec::new();
        };
        let mut children = Vec::new();
        for child_box in boxes.children(flow_box) {
            if !is_rehomed_paint_child(boxes, tree, node_id, flow_box, child_box) {
                continue;
            }
            let Some(child_node) = boxes.get(child_box).and_then(|b| b.node_id) else {
                continue;
            };
            let ext = self.external_node_id(child_node);
            if !children.contains(&ext) {
                children.push(ext);
            }
        }
        children
    }

    pub fn test_rehomed_reach(&self, node_id: u32) -> Option<(f32, f32, f32, f32)> {
        let children = self.test_rehomed_paint_children(node_id);
        if children.is_empty() {
            return None;
        }
        let doc = self.doc.try_borrow().ok()?;
        let tree = doc.layout.fragments();
        let mut reach: Option<(f32, f32, f32, f32)> = None;
        for external in children {
            let Some(node) = self.resolve_node_id(external) else {
                continue;
            };
            let Some(&frag_id) = tree.fragments_for_node(node).first() else {
                continue;
            };
            let Some(fragment) = tree.get(frag_id) else {
                continue;
            };
            let origin = query::doc_position(tree, frag_id).unwrap_or_default();
            let rect = fragment.border_rect;
            let next = (
                origin.x + rect.x,
                origin.y + rect.y,
                origin.x + rect.x + rect.width,
                origin.y + rect.y + rect.height,
            );
            reach = Some(match reach {
                None => next,
                Some(current) => (
                    current.0.min(next.0),
                    current.1.min(next.1),
                    current.2.max(next.2),
                    current.3.max(next.3),
                ),
            });
        }
        reach
    }

    pub fn test_get_inline_aware_rect(&self, node_id: u32) -> (f32, f32, f32, f32) {
        self.ensure_layout();
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return (0.0, 0.0, 0.0, 0.0);
        };
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return (0.0, 0.0, 0.0, 0.0),
        };
        let tree = doc.layout.fragments();
        let mut scroll = query::ScrollState::default();
        if let Some(root) = tree.root() {
            scroll.set(root, doc.layout.scroll().get(root));
        }
        let rect = bounding_rect_for_node_with_scroll(&doc, node_id, &scroll);
        let round = |value: f32| (value * 1000.0).round() / 1000.0;
        (
            round(rect.x),
            round(rect.y),
            round(rect.width),
            round(rect.height),
        )
    }

    pub fn test_client_rects(&self, node_id: u32) -> Vec<(f32, f32, f32, f32)> {
        self.ensure_layout();
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return Vec::new(),
        };
        let tree = doc.layout.fragments();
        let mut scroll = query::ScrollState::default();
        if let Some(root) = tree.root() {
            scroll.set(root, doc.layout.scroll().get(root));
        }
        query::client_rects(tree, node_id, &scroll)
            .into_iter()
            .map(|r| {
                (
                    (r.x * 1000.0).round() / 1000.0,
                    (r.y * 1000.0).round() / 1000.0,
                    (r.width * 1000.0).round() / 1000.0,
                    (r.height * 1000.0).round() / 1000.0,
                )
            })
            .collect()
    }
}
