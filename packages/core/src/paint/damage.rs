// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The part of the screen that the next frame repaints. Every pixel that changed is in it, so
//! where the extent of a change is not certain, it is the whole page.

use std::iter::{once, successors};

use ::style::data::ElementStyles;
use ::style::properties::generated::longhands::position::computed_value::T as Position;
use ::style::properties::ComputedValues;
use ::style::selector_parser::PseudoElement;
use ::style::values::computed::{Filter, Visibility};
use ::style::values::specified::box_::DisplayOutside;
use kurbo::{Affine, Rect};
use rustc_hash::{FxHashMap, FxHashSet};
use wave_dom::flat_tree::for_each_flat_child;
use wave_dom::{Document, NodeId, BOX_PSEUDOS};
use wave_layout::fragment::{Fragment, FragmentPayload, FragmentTree, LineBox, LineItem};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::query::{visit_placed_fragments, ScrollState};
use wave_layout::{BoxId, FragmentId};
use wave_paint::style_extract::text_run_font;
use wave_text::fonts::FontId;

use super::render::{
    clamped_root_scroll, fragment_document_affine, fragment_local_ink, ink_bounds, outset_reach,
    root_scroll, transform_local_rect,
};
use crate::layout::geometry::establishes_fixed_containing_block;
use crate::layout::scroll::flat_tree_parent;
use crate::wave_doc::{clips_to_box, count_visits, is_near_pseudo, WaveDoc};

/// What a frame may repaint of the screen before a full one is better, as in PageScript
/// (`MAX_PARTIAL_DAMAGE_COVERAGE`), which decides. A longer search for the rest is of no use.
const MAX_COVERAGE: f64 = 0.6;
/// Edges are drawn on whole pixels, so what is just off the screen can show. PageScript pads the
/// area by as much.
const SCREEN_MARGIN: f64 = 8.0;
/// Lines over and under text start at fixed shares of the font size from the baseline, and are
/// a tenth of it thick. Styles that set the thickness are in the reach of their element.
const LINES_ABOVE: f32 = 0.85;
const LINES_BELOW: f32 = 0.25;
/// Glyphs that are slanted for want of an italic font lean by this share of their height. It is
/// always added, since it is less than most fonts leave around their letters.
const SLANT: f32 = 0.25;

/// Where the page changed since the last frame, in document coordinates. Pinned boxes have other
/// ones after a scroll, so areas from before and after it do not add up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum DamageArea {
    #[default]
    Nothing,
    Rect {
        rect: Rect,
        scroll: PhysicalPoint,
    },
    WholePage,
}

impl DamageArea {
    pub(crate) fn add(&mut self, other: Self) {
        *self = match (*self, other) {
            (Self::Nothing, area) | (area, Self::Nothing) => area,
            (
                Self::Rect { rect, scroll },
                Self::Rect {
                    rect: more,
                    scroll: at,
                },
            ) if is_same_place(scroll, at) => {
                let rect = rect.union(more);
                Self::Rect { rect, scroll }
            }
            _ => Self::WholePage,
        };
    }

    /// The area as PageScript reads it: `[]` for nothing, `[x, y, width, height]`, or `null` for
    /// the whole page. `scroll` is where the page is now.
    pub(crate) fn to_json(self, scroll: PhysicalPoint) -> String {
        match self {
            Self::Nothing => "[]".to_owned(),
            Self::Rect { rect, scroll: at } if is_same_place(scroll, at) => {
                let (width, height) = (rect.width(), rect.height());
                format!("[{},{},{width},{height}]", rect.x0, rect.y0)
            }
            _ => "null".to_owned(),
        }
    }
}

/// Whether two scroll offsets are the same. A frame puts the page on a whole pixel, which moves it
/// by less than one and is no scroll.
fn is_same_place(a: PhysicalPoint, b: PhysicalPoint) -> bool {
    (a.x - b.x).abs() < 1.0 && (a.y - b.y).abs() < 1.0
}

/// What `nodes` draw on the screen. The styles in `replaced` count instead of the current ones,
/// to find what is still on screen after a restyle.
pub(crate) fn damage_area(
    doc: &WaveDoc,
    nodes: &[NodeId],
    replaced: &[(NodeId, ElementStyles)],
) -> DamageArea {
    let mut walk = InkWalk::new(doc, replaced);
    if walk.add_nodes(nodes).is_none() || walk.meets_filter() {
        return DamageArea::WholePage;
    }
    let scroll = root_scroll(doc);
    let found = walk.found.map(|rect| DamageArea::Rect { rect, scroll });
    found.unwrap_or_default()
}

/// Whether the box of `node` alone is too much of the screen for a partial frame. Nothing else that
/// changes with it matters then, so there is no need to look for it.
pub(crate) fn fills_screen(doc: &WaveDoc, node: NodeId) -> bool {
    let mut walk = InkWalk::new(doc, &[]);
    let boxes = doc.layout.fragments().fragments_for_node(node);
    boxes.iter().any(|&id| walk.add_own_box(id).is_none())
}

/// How far the filters of an element or its pseudo-elements carry a change around them. Those
/// that only recolor carry it nowhere.
pub(crate) fn filter_reach(styles: &ElementStyles) -> f64 {
    let Some(primary) = styles.get_primary() else {
        return 0.0;
    };
    let own = primary.get_effects();
    let mut reach = spread(&own.filter.0) + spread(&own.backdrop_filter.0);
    let pseudos = BOX_PSEUDOS.iter();
    for pseudo in pseudos.filter_map(|pseudo| styles.pseudos.get(pseudo)) {
        let effects = pseudo.get_effects();
        let around = spread(&effects.filter.0) + spread(&effects.backdrop_filter.0);
        if around > 0.0 && !is_near_pseudo(primary, pseudo) {
            return f64::INFINITY;
        }
        reach = reach.max(around);
    }
    reach
}

pub(super) fn spread(filters: &[Filter]) -> f64 {
    const BLUR_DEVIATIONS: f32 = 3.0;
    let reach = |filter: &Filter| match filter {
        Filter::Blur(deviation) => f64::from(deviation.0.px() * BLUR_DEVIATIONS),
        Filter::DropShadow(shadow) => {
            let offset = shadow.horizontal.px().hypot(shadow.vertical.px());
            f64::from(offset + shadow.blur.0.px() * BLUR_DEVIATIONS)
        }
        Filter::Url(_) => f64::INFINITY,
        _ => 0.0,
    };
    filters.iter().map(reach).sum()
}

/// Whether a box with these styles has all placed boxes in it inside, even fixed ones. A stacking
/// context does not. Inline boxes are left out, as they can break into several.
fn holds_placed_boxes(styles: &ComputedValues) -> bool {
    styles.get_box().display.outside() == DisplayOutside::Block
        && establishes_fixed_containing_block(styles)
}

/// The descendants that an effect on `node` changes although their boxes are not inside its own,
/// because they are placed in a box further out. `None` if one is a pseudo-element, without id.
pub(crate) fn placed_outside(dom: &Document, node: NodeId) -> Option<Vec<NodeId>> {
    let mut outside = Vec::new();
    let mut pending = vec![(node, false)];
    while let Some((id, is_contained)) = pending.pop() {
        count_visits(1);
        let Some(data) = dom.element(id).map(|element| element.stylo_data.borrow()) else {
            continue;
        };
        let Some(primary) = data.styles.get_primary() else {
            continue;
        };
        let position = *primary.get_box().get_position();
        let escapes = |position: Position, is_contained: bool| {
            position == Position::Fixed || (position == Position::Absolute && !is_contained)
        };
        if id != node && escapes(position, is_contained) {
            outside.push(id);
        }
        if holds_placed_boxes(primary) {
            continue;
        }
        let contains = is_contained || position != Position::Static;
        let pseudos = BOX_PSEUDOS.iter();
        let mut pseudos = pseudos.filter_map(|pseudo| data.styles.pseudos.get(pseudo));
        if pseudos.any(|pseudo| escapes(*pseudo.get_box().get_position(), contains)) {
            return None;
        }
        for_each_flat_child(dom, id, |child| pending.push((child, contains)));
    }
    Some(outside)
}

#[derive(Clone, Copy)]
struct NodeInk {
    is_visible: bool,
    /// How far shadows, outlines and thick lines go past a box or text. `None` if that is not
    /// certain.
    reach: Option<f64>,
}

struct Place {
    matrix: Affine,
    /// What the scroll containers around the box leave of the screen, so rows that are scrolled
    /// out of a list are no damage.
    visible: Rect,
}

struct InkWalk<'a> {
    doc: &'a WaveDoc,
    tree: &'a FragmentTree,
    scroll: ScrollState,
    screen: Rect,
    replaced: FxHashMap<NodeId, &'a ElementStyles>,
    listed: FxHashSet<NodeId>,
    inks: FxHashMap<NodeId, NodeInk>,
    glyphs: FxHashMap<[u32; 4], Option<[f32; 4]>>,
    found: Option<Rect>,
}

/// Finds the union of what is drawn on the screen. All that return an option return `None` where
/// the extent is not certain, or once a full frame is better.
impl<'a> InkWalk<'a> {
    fn new(doc: &'a WaveDoc, replaced: &'a [(NodeId, ElementStyles)]) -> Self {
        let tree = doc.layout.fragments();
        let scroll = clamped_root_scroll(doc, tree);
        let root = tree.root();
        let origin = root.map_or(PhysicalPoint::default(), |root| scroll.get(root));
        let viewport = doc.dom.viewport();
        let screen = Rect::from_origin_size(
            (f64::from(origin.x), f64::from(origin.y)),
            (f64::from(viewport.width), f64::from(viewport.height)),
        );
        let mut oldest = FxHashMap::default();
        for (node, styles) in replaced {
            oldest.entry(*node).or_insert(styles);
        }
        Self {
            doc,
            tree,
            scroll,
            screen,
            replaced: oldest,
            listed: FxHashSet::default(),
            inks: FxHashMap::default(),
            glyphs: FxHashMap::default(),
            found: None,
        }
    }

    fn add_nodes(&mut self, nodes: &[NodeId]) -> Option<()> {
        let tree = self.tree;
        for &node in nodes {
            let shown = self.shown_by(node)?;
            self.listed.extend(shown);
        }
        let mut boxes = FxHashSet::default();
        let mut texts = FxHashSet::default();
        for &node in &self.listed {
            let own = tree.fragments_for_node(node).iter().copied();
            // Before its text has lines, an inline element has a box for each.
            // How far the text reaches is not known then.
            texts.extend(own.clone().filter_map(|id| tree.stand_in_owner(id)));
            let blocks = tree.split_parts(node).into_iter();
            boxes.extend(own.chain(blocks.filter(|&id| tree.split_block_node(id).is_some())));
            texts.extend(tree.inline_fragments_for_node(node));
        }
        let around = |id: &FragmentId| tree.get(*id)?.parent;
        let is_outermost = |id: &FragmentId| {
            let mut around = successors(around(id), around);
            !around.any(|id| boxes.contains(&id))
        };
        for &id in boxes.iter().filter(|&id| is_outermost(id)) {
            self.add_box(id)?;
        }
        let texts = texts.difference(&boxes);
        for &id in texts.filter(|&id| is_outermost(id)) {
            self.add_listed_text(id)?;
        }
        Some(())
    }

    /// The element whose boxes show `node`: itself or, for one like a table column, the closest
    /// around it. The page draws the background of the root and body all over the screen.
    fn shown_by(&self, node: NodeId) -> Option<Option<NodeId>> {
        let dom = &self.doc.dom;
        for id in successors(Some(node), |&id| flat_tree_parent(dom, id)) {
            let display = dom.with_computed_style(id, |styles| styles.get_box().display);
            if display.is_none_or(|display| display.is_none()) {
                return Some(None);
            }
            let element = dom.element(id)?;
            if matches!(&*element.local_name, "html" | "body") {
                return None;
            }
            let has_box = !self.tree.fragments_for_node(id).is_empty()
                || self.tree.inline_fragment_for_node(id).is_some();
            if has_box {
                return Some(Some(id));
            }
        }
        Some(None)
    }

    fn place(&self, id: FragmentId) -> Option<Place> {
        let tree = self.tree;
        let mut visible = self.screen.inflate(SCREEN_MARGIN, SCREEN_MARGIN);
        let mut current = tree.get(id)?;
        while let Some(parent) = current.parent {
            let is_page = tree.root() == Some(parent);
            if current.is_fixed_position() {
                // A transformed box around it takes it along when it scrolls.
                // The matrix leaves that out.
                is_page.then_some(())?;
                break;
            }
            current = tree.get(parent)?;
            if !is_page && self.hides_overflow(current) {
                visible = visible.intersect(self.box_on_page(parent, current));
            }
        }
        let matrix = fragment_document_affine(tree, id, &self.scroll);
        Some(Place { matrix, visible })
    }

    fn add_own_box(&mut self, id: FragmentId) -> Option<()> {
        let fragment = self.tree.get(id);
        let Some(fragment) = fragment.filter(|fragment| !fragment.visibility_hidden()) else {
            return Some(());
        };
        let place = self.place(id)?;
        self.add(&place, border_box(fragment), 0.0)
    }

    fn box_on_page(&self, id: FragmentId, fragment: &Fragment) -> Rect {
        let matrix = fragment_document_affine(self.tree, id, &self.scroll);
        transform_local_rect(matrix, border_box(fragment))
    }

    fn hides_overflow(&self, fragment: &Fragment) -> bool {
        let clips = |node| clips_to_box(&self.doc.dom, node);
        fragment.clips_overflow() && fragment.node_id.is_some_and(clips)
    }

    /// Add a box and all in it. Sticky boxes in it are placed on their own, because where they are
    /// also depends on the scroll offsets.
    fn add_box(&mut self, id: FragmentId) -> Option<()> {
        let tree = self.tree;
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            let place = self.place(id)?;
            let fragment = tree.get(id)?;
            self.add_fragment(fragment, &place)?;
            if self.hides_overflow(fragment) || fragment.skips_contents() {
                continue;
            }
            let visible = place.visible;
            let matrix = place.matrix.as_coeffs().map(|value| value as f32);
            let mut is_certain = true;
            visit_placed_fragments(tree, id, matrix, |id, fragment, matrix| {
                if matches!(fragment.payload(), FragmentPayload::Sticky(_)) {
                    pending.push(id);
                    return false;
                }
                let matrix = Affine::new(matrix.map(f64::from));
                let place = Place { matrix, visible };
                is_certain &= self.add_fragment(fragment, &place).is_some();
                is_certain && !self.hides_overflow(fragment) && !fragment.skips_contents()
            });
            is_certain.then_some(())?;
        }
        Some(())
    }

    fn add_fragment(&mut self, fragment: &Fragment, place: &Place) -> Option<()> {
        let owner = self.element_of(fragment.node_id);
        let owner = owner.or_else(|| self.origin_of(Some(fragment.box_id)));
        let hides_overflow = self.hides_overflow(fragment);
        if let Some(node) = owner {
            if self.is_open_svg(node) {
                return None;
            }
            // A hidden box can have visible content.
            // If it clips, its rect still counts, as it stands for all in it.
            if hides_overflow || !fragment.visibility_hidden() {
                let reach = self.ink_of(node).reach?;
                self.add(place, border_box(fragment), reach)?;
            }
        }
        if hides_overflow {
            return Some(());
        }
        self.add_text(fragment, place, false)
    }

    /// Add what listed elements draw in a text that has others in it: a link takes its own words,
    /// not the paragraph around them.
    fn add_listed_text(&mut self, id: FragmentId) -> Option<()> {
        let tree = self.tree;
        let fragment = tree.get(id)?;
        let mut place = self.place(id)?;
        if self.hides_overflow(fragment) {
            if self.scroll.get(id) != PhysicalPoint::default() {
                return self.add(&place, border_box(fragment), 0.0);
            }
            place.visible = place.visible.intersect(self.box_on_page(id, fragment));
        }
        self.add_text(fragment, &place, true)?;
        for child in tree.children(id) {
            let inner = tree.get(child)?;
            let owners = [
                self.element_of(inner.node_id),
                self.origin_of(Some(inner.box_id)),
            ];
            if self.may_be_listed(owners) {
                self.add_box(child)?;
            }
        }
        Some(())
    }

    fn add_text(&mut self, fragment: &Fragment, place: &Place, only_listed: bool) -> Option<()> {
        let tree = self.tree;
        if matches!(fragment.payload(), FragmentPayload::EvictedInline { .. }) {
            // A frame shapes such text once it is near where it can show, which in a list is
            // around the list. Only then is it known how far its glyphs reach.
            let visible = place.visible;
            let ink = transform_local_rect(place.matrix, fragment_local_ink(fragment, tree));
            let around = visible.inflate(visible.width(), visible.height());
            let is_hidden = visible.is_zero_area() || !do_touch(ink, around);
            return is_hidden.then_some(());
        }
        for line in tree.lines_for(fragment) {
            for item in tree.line_items(line) {
                self.add_item(line, item, place, only_listed)?;
            }
        }
        Some(())
    }

    fn add_item(
        &mut self,
        line: &LineBox,
        item: &LineItem,
        place: &Place,
        only_listed: bool,
    ) -> Option<()> {
        let (node, generated_by) = match item {
            LineItem::TextRun {
                node_id,
                generated_by,
                ..
            }
            | LineItem::InlineBoxDecoration {
                node_id,
                generated_by,
                ..
            } => (*node_id, *generated_by),
            LineItem::AtomicBox { .. } => return Some(()),
        };
        let owners = [self.element_of(node), self.origin_of(generated_by)];
        if only_listed && !self.may_be_listed(owners) {
            return Some(());
        }
        let mut reach = 0.0f64;
        for owner in owners.into_iter().flatten() {
            let ink = self.ink_of(owner);
            if !ink.is_visible && generated_by.is_none() {
                return Some(());
            }
            reach = reach.max(ink.reach?);
        }
        let ink = match item {
            LineItem::InlineBoxDecoration {
                rect,
                margin_offset_x,
                ..
            } => PhysicalRect {
                x: rect.x + margin_offset_x.min(0.0),
                width: rect.width + margin_offset_x.abs(),
                ..*rect
            },
            _ => self.text_ink(line, item, owners[0], generated_by)?,
        };
        self.add(place, ink, reach)
    }

    /// The rect of a text run and of its glyphs, which can be larger than their line. A selection
    /// fills the line behind them.
    fn text_ink(
        &mut self,
        line: &LineBox,
        item: &LineItem,
        owner: Option<NodeId>,
        generated_by: Option<BoxId>,
    ) -> Option<PhysicalRect> {
        let LineItem::TextRun {
            font_id,
            font_size_px,
            glyph_start,
            glyph_len,
            x,
            y,
            width,
            is_vertical,
            ..
        } = item
        else {
            return None;
        };
        let start = *glyph_start as usize;
        let glyphs = self.tree.glyphs().get(start..start + *glyph_len as usize)?;
        let weight = self.font_weight(owner, generated_by);
        let (mut left, mut right) = (0.0f32, 0.0f32);
        let (mut above, mut below) = (LINES_ABOVE * font_size_px, LINES_BELOW * font_size_px);
        for glyph in glyphs {
            // The glyphs overhang the run only at its ends.
            // That is not so if the pen can leave the run and come back.
            (glyph.advance >= 0.0).then_some(())?;
            let bounds = self.glyph_extent(*font_id, glyph.glyph_id, *font_size_px, weight)?;
            let [x_min, y_min, x_max, y_max] = bounds;
            left = left.max(-x_min - glyph.x_offset);
            right = right.max(x_max + glyph.x_offset - glyph.advance);
            above = above.max(y_max - glyph.y_offset);
            below = below.max(glyph.y_offset - y_min);
        }
        let slant = SLANT * above.max(below);
        let (left, right) = (left + slant, right + slant);
        if *is_vertical {
            let side = above.max(below);
            return Some(PhysicalRect {
                x: line.rect.x - side,
                y: y - left,
                width: line.rect.width + 2.0 * side,
                height: left + width + right,
            });
        }
        let baseline = line.rect.y + line.baseline;
        let top = line.rect.y.min(baseline - above);
        let bottom = (line.rect.y + line.rect.height).max(baseline + below);
        Some(PhysicalRect {
            x: x - left,
            y: top,
            width: left + width + right,
            height: bottom - top,
        })
    }

    fn glyph_extent(&mut self, font: u32, glyph: u32, size: f32, weight: f32) -> Option<[f32; 4]> {
        let fonts = &self.doc.text.fonts;
        let key = [font, glyph, size.to_bits(), weight.to_bits()];
        *self.glyphs.entry(key).or_insert_with(|| {
            let id = FontId::from_index(font)?;
            let coords = fonts.normalized_coords(id, weight, None);
            fonts.glyph_extent(id, glyph, size, &coords)
        })
    }

    fn font_weight(&self, owner: Option<NodeId>, generated_by: Option<BoxId>) -> f32 {
        let boxes = self.doc.layout.boxes();
        let source = generated_by.and_then(|id| boxes.generating_pseudo(id));
        let style = source.and_then(|source| source.style(&self.doc.dom));
        let style = style.or_else(|| self.doc.dom.computed_style(owner?));
        style.map_or(400.0, |style| text_run_font(&style).0)
    }

    fn add(&mut self, place: &Place, local: PhysicalRect, reach: f64) -> Option<()> {
        let reach = reach as f32;
        let grown = PhysicalRect {
            x: local.x - reach,
            y: local.y - reach,
            width: local.width + 2.0 * reach,
            height: local.height + 2.0 * reach,
        };
        let ink = transform_local_rect(place.matrix, grown);
        ink.is_finite().then_some(())?;
        let ink = ink.intersect(place.visible);
        if ink.width() <= 0.0 || ink.height() <= 0.0 {
            return Some(());
        }
        let found = self.found.map_or(ink, |found| found.union(ink));
        self.found = Some(found);
        (found.area() <= MAX_COVERAGE * self.screen.area()).then_some(())
    }

    fn element_of(&self, node: Option<NodeId>) -> Option<NodeId> {
        let node = node?;
        if self.doc.dom.element(node).is_some() {
            return Some(node);
        }
        flat_tree_parent(&self.doc.dom, node)
    }

    fn origin_of(&self, box_id: Option<BoxId>) -> Option<NodeId> {
        let source = self.doc.layout.boxes().generating_pseudo(box_id?)?;
        Some(source.origin)
    }

    /// Whether one of `owners` is a listed element or in one. Without an owner nothing tells, so
    /// it may be.
    fn may_be_listed(&self, owners: [Option<NodeId>; 2]) -> bool {
        let dom = &self.doc.dom;
        let is_listed = |node: NodeId| {
            successors(Some(node), |&id| flat_tree_parent(dom, id))
                .any(|id| self.listed.contains(&id))
        };
        let mut owners = owners.into_iter().flatten().peekable();
        owners.peek().is_none() || owners.any(is_listed)
    }

    /// Whether `node` is an SVG that can draw outside of its box. No rect of it tells how far that
    /// is.
    fn is_open_svg(&self, node: NodeId) -> bool {
        let dom = &self.doc.dom;
        let element = dom.element(node);
        let is_svg = element.is_some_and(|element| &*element.local_name == "svg");
        is_svg && !clips_to_box(dom, node)
    }

    fn ink_of(&mut self, node: NodeId) -> NodeInk {
        if let Some(&ink) = self.inks.get(&node) {
            return ink;
        }
        let own = self.with_styles(node, |styles| {
            let primary = styles.get_primary()?;
            let pseudos = BOX_PSEUDOS.iter();
            let pseudos = pseudos.filter_map(|pseudo| styles.pseudos.get(pseudo));
            let reaches = once(primary)
                .chain(pseudos)
                .map(|style| outset_reach(style));
            let reach = reaches.reduce(farther).flatten();
            let is_visible = primary.get_inherited_box().visibility == Visibility::Visible;
            Some(NodeInk { is_visible, reach })
        });
        let mut ink = own.flatten().unwrap_or(NodeInk {
            is_visible: true,
            reach: None,
        });
        for id in successors(Some(node), |&id| flat_tree_parent(&self.doc.dom, id)) {
            let around = self.with_styles(id, reach_into_content);
            ink.reach = farther(ink.reach, around.unwrap_or(Some(0.0)));
        }
        self.inks.insert(node, ink);
        ink
    }

    fn with_styles<R>(&self, node: NodeId, read: impl FnOnce(&ElementStyles) -> R) -> Option<R> {
        if let Some(styles) = self.replaced.get(&node) {
            return Some(read(styles));
        }
        let data = self.doc.dom.element(node)?.stylo_data.borrow();
        Some(read(&data.styles))
    }

    /// Whether a filter elsewhere reads from the area, and so changes what is outside of it. A
    /// blurred header does that to the page under it.
    fn meets_filter(&self) -> bool {
        let Some(found) = self.found else {
            return false;
        };
        self.doc.filters().any(|(node, reach)| {
            let is_shown = self.doc.dom.is_in_document(node);
            let ink = is_shown.then(|| ink_bounds(self.doc, node)).flatten();
            ink.is_some_and(|ink| do_touch(ink.inflate(reach, reach), found))
        })
    }
}

/// How far an element makes the ink of all in it reach: with thick lines through text, or
/// without a limit if it has a filter or another style for its first line.
fn reach_into_content(styles: &ElementStyles) -> Option<f64> {
    use ::style::values::generics::text::GenericTextDecorationLength::LengthPercentage;
    // The line starts at the offset that `LINES_BELOW` has.
    // A wavy one goes half its thickness to both sides of a straight one.
    const WAVY: f64 = 1.5;
    let Some(primary) = styles.get_primary() else {
        return Some(0.0);
    };
    let has_first_line = styles.pseudos.get(&PseudoElement::FirstLine).is_some();
    if has_first_line || spread(&primary.get_effects().filter.0) > 0.0 {
        return None;
    }
    let text = primary.get_text();
    match &text.text_decoration_thickness {
        LengthPercentage(thickness) if !text.text_decoration_line.is_empty() => {
            Some(f64::from(thickness.to_length()?.px()) * WAVY)
        }
        _ => Some(0.0),
    }
}

fn border_box(fragment: &Fragment) -> PhysicalRect {
    PhysicalRect {
        x: 0.0,
        y: 0.0,
        ..fragment.border_rect
    }
}

fn farther(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    Some(a?.max(b?))
}

fn do_touch(a: Rect, b: Rect) -> bool {
    a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1
}
