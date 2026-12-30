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
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::query::ScrollState;
use wave_layout::view::{LayoutView, Line, Piece, Rounded, ViewItem};
use wave_layout::BoxId;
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
/// How many glyph extents a document keeps between walks. An entry takes about 46 bytes, so the
/// map holds about 1.5 MB at most. Past that it starts again: it is only a cache.
const MAX_GLYPHS: usize = 1 << 15;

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
    doc: &mut WaveDoc,
    nodes: &[NodeId],
    replaced: &[(NodeId, ElementStyles)],
) -> DamageArea {
    // The whole view is damaged already, so what these nodes draw cannot add to it.
    if doc.moved_ink == DamageArea::WholePage {
        return DamageArea::WholePage;
    }
    let mut extents = std::mem::take(&mut doc.glyph_extents);
    let area = {
        let doc = &*doc;
        let glyphs = extents.at(doc.text.fonts.generation());
        doc.layout.with_view(&doc.dom, |view| {
            let mut walk = InkWalk::new(doc, view, replaced, glyphs);
            if walk.add_nodes(nodes).is_none() || walk.meets_filter() {
                return DamageArea::WholePage;
            }
            let scroll = root_scroll(doc);
            let found = walk.found.map(|rect| DamageArea::Rect { rect, scroll });
            found.unwrap_or_default()
        })
    };
    doc.glyph_extents = extents;
    area
}

/// Whether the box of `node` alone is too much of the screen for a partial frame. Nothing else that
/// changes with it matters then, so there is no need to look for it.
pub(crate) fn fills_screen(doc: &mut WaveDoc, node: NodeId) -> bool {
    let mut extents = std::mem::take(&mut doc.glyph_extents);
    let result = {
        let doc = &*doc;
        let glyphs = extents.at(doc.text.fonts.generation());
        doc.layout.with_view(&doc.dom, |view| {
            let mut walk = InkWalk::new(doc, view, &[], glyphs);
            view.own_pieces(node)
                .any(|piece| walk.add_own_box(piece).is_none())
        })
    };
    doc.glyph_extents = extents;
    result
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
        let Some(wrapper) = dom.stylo_data(id) else {
            continue;
        };
        let data = wrapper.borrow();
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

/// Glyph ink extents read from the fonts, kept across damage walks. A font id names another face
/// once the generation changes, which drops what was read before.
#[derive(Default)]
pub(crate) struct GlyphExtents {
    generation: u32,
    extents: FxHashMap<[u32; 4], Option<[f32; 4]>>,
}

impl GlyphExtents {
    /// The map for `generation`, empty when the fonts changed since the last walk.
    fn at(&mut self, generation: u32) -> &mut FxHashMap<[u32; 4], Option<[f32; 4]>> {
        if self.generation != generation {
            self.generation = generation;
            self.extents.clear();
        }
        &mut self.extents
    }

    pub(crate) fn clear(&mut self) {
        self.extents.clear();
    }
}

struct InkWalk<'a, 'g> {
    doc: &'a WaveDoc,
    view: LayoutView<'a>,
    scroll: ScrollState,
    screen: Rect,
    /// The styles each node had before the restyle, its first entry for a node being the oldest.
    replaced: &'a [(NodeId, ElementStyles)],
    /// The first entry for each node in `replaced`, when that list is not in node order.
    oldest: Option<Vec<(NodeId, usize)>>,
    listed: FxHashSet<NodeId>,
    /// Nodes known to be in no listed element. Only filled once `listed` is complete.
    unlisted: FxHashSet<NodeId>,
    inks: FxHashMap<NodeId, NodeInk>,
    /// What the styles of a node and of all around it add to the reach of ink in it.
    content_reaches: FxHashMap<NodeId, Option<f64>>,
    /// Glyph extents read by this and earlier walks, kept in the document.
    glyphs: &'g mut FxHashMap<[u32; 4], Option<[f32; 4]>>,
    /// Variation coordinates of a font at a weight, which every glyph of it uses.
    coords: FxHashMap<(u32, u32), Vec<i16>>,
    found: Option<Rect>,
}

/// Finds the union of what is drawn on the screen. All that return an option return `None` where
/// the extent is not certain, or once a full frame is better.
impl<'a, 'g> InkWalk<'a, 'g> {
    fn new(
        doc: &'a WaveDoc,
        view: LayoutView<'a>,
        replaced: &'a [(NodeId, ElementStyles)],
        glyphs: &'g mut FxHashMap<[u32; 4], Option<[f32; 4]>>,
    ) -> Self {
        let scroll = clamped_root_scroll(doc, view);
        let root = view.root_piece();
        let origin = root.map_or(PhysicalPoint::default(), |root| {
            view.scroll_offset_in(&scroll, root)
        });
        let viewport = doc.dom.viewport();
        let screen = Rect::from_origin_size(
            (f64::from(origin.x), f64::from(origin.y)),
            (f64::from(viewport.width), f64::from(viewport.height)),
        );
        let oldest = (!in_node_order(replaced)).then(|| oldest_index(replaced));
        Self {
            doc,
            view,
            scroll,
            screen,
            replaced,
            oldest,
            listed: FxHashSet::default(),
            unlisted: FxHashSet::default(),
            inks: FxHashMap::default(),
            content_reaches: FxHashMap::default(),
            glyphs,
            coords: FxHashMap::default(),
            found: None,
        }
    }

    fn add_nodes(&mut self, nodes: &[NodeId]) -> Option<()> {
        let view = self.view;
        for &node in nodes {
            let shown = self.shown_by(node)?;
            self.listed.extend(shown);
        }
        let mut boxes: FxHashSet<Piece> = FxHashSet::default();
        let mut texts: FxHashSet<Piece> = FxHashSet::default();
        for &node in &self.listed {
            let own = view.own_pieces(node);
            // Before its text has lines, an inline element has a box for each.
            // How far the text reaches is not known then.
            texts.extend(own.clone().filter_map(|piece| view.stand_in_owner(piece)));
            let blocks = view.split_pieces(node);
            boxes.extend(own.chain(blocks.filter(|&piece| view.split_block_node(piece).is_some())));
            texts.extend(view.inline_pieces(node));
        }
        let is_outermost = |piece: &Piece| {
            let mut around = successors(view.parent(*piece), |&piece| view.parent(piece));
            !around.any(|piece| boxes.contains(&piece))
        };
        for &piece in boxes.iter().filter(|&piece| is_outermost(piece)) {
            self.add_box(piece)?;
        }
        let texts = texts.difference(&boxes);
        for &piece in texts.filter(|&piece| is_outermost(piece)) {
            self.add_listed_text(piece)?;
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
            if matches!(&**dom.tag_name(element), "html" | "body") {
                return None;
            }
            let has_box = self.view.first_piece(id).is_some();
            if has_box {
                return Some(Some(id));
            }
        }
        Some(None)
    }

    fn place(&self, piece: Piece) -> Option<Place> {
        let view = self.view;
        let mut visible = self.screen.inflate(SCREEN_MARGIN, SCREEN_MARGIN);
        view.border_box(piece)?;
        let mut current = piece;
        while let Some(parent) = view.parent(current) {
            let is_page = view.root_piece() == Some(parent);
            if view.is_fixed_position(current) {
                // A transformed box around it takes it along when it scrolls.
                // The matrix leaves that out.
                is_page.then_some(())?;
                break;
            }
            view.border_box(parent)?;
            current = parent;
            if !is_page && self.hides_overflow(current) {
                visible = visible.intersect(self.box_on_page(parent));
            }
        }
        let matrix = fragment_document_affine(view, piece, &self.scroll);
        Some(Place { matrix, visible })
    }

    fn add_own_box(&mut self, piece: Piece) -> Option<()> {
        let Some(Rounded(rect)) = self.view.border_box(piece) else {
            return Some(());
        };
        if self.view.visibility_hidden(piece) {
            return Some(());
        }
        let place = self.place(piece)?;
        self.add(&place, border_box(rect), 0.0)
    }

    fn box_on_page(&self, piece: Piece) -> Rect {
        let matrix = fragment_document_affine(self.view, piece, &self.scroll);
        let Rounded(rect) = self
            .view
            .border_box(piece)
            .unwrap_or(Rounded(PhysicalRect::default()));
        transform_local_rect(matrix, border_box(rect))
    }

    fn hides_overflow(&self, piece: Piece) -> bool {
        let clips = |node| clips_to_box(&self.doc.dom, node);
        self.view.clips_overflow(piece) && self.view.node(piece).is_some_and(clips)
    }

    /// Add a box and all in it. Sticky boxes in it are placed on their own, because where they are
    /// also depends on the scroll offsets.
    fn add_box(&mut self, piece: Piece) -> Option<()> {
        let view = self.view;
        let mut pending = vec![piece];
        while let Some(piece) = pending.pop() {
            let place = self.place(piece)?;
            self.add_fragment(piece, &place)?;
            if self.hides_overflow(piece) || view.skips_contents(piece) {
                continue;
            }
            let visible = place.visible;
            let matrix = place.matrix.as_coeffs().map(|value| value as f32);
            let mut is_certain = true;
            view.visit_placed(piece, matrix, |child, matrix| {
                if view.is_sticky(child) {
                    pending.push(child);
                    return false;
                }
                let matrix = Affine::new(matrix.map(f64::from));
                let place = Place { matrix, visible };
                is_certain &= self.add_fragment(child, &place).is_some();
                is_certain && !self.hides_overflow(child) && !view.skips_contents(child)
            });
            is_certain.then_some(())?;
        }
        Some(())
    }

    fn add_fragment(&mut self, piece: Piece, place: &Place) -> Option<()> {
        let view = self.view;
        let owner = self.element_of(view.node(piece));
        let owner = owner.or_else(|| self.origin_of(view.box_id(piece)));
        let hides_overflow = self.hides_overflow(piece);
        if let Some(node) = owner {
            if self.is_open_svg(node) {
                return None;
            }
            // A hidden box can have visible content.
            // If it clips, its rect still counts, as it stands for all in it.
            if hides_overflow || !view.visibility_hidden(piece) {
                let reach = self.ink_of(node).reach?;
                let Rounded(rect) = view
                    .border_box(piece)
                    .unwrap_or(Rounded(PhysicalRect::default()));
                self.add(place, border_box(rect), reach)?;
            }
        }
        if hides_overflow {
            return Some(());
        }
        self.add_text(piece, place, false)
    }

    /// Add what listed elements draw in a text that has others in it: a link takes its own words,
    /// not the paragraph around them.
    fn add_listed_text(&mut self, piece: Piece) -> Option<()> {
        let view = self.view;
        let Rounded(rect) = view.border_box(piece)?;
        let mut place = self.place(piece)?;
        if self.hides_overflow(piece) {
            if view.scroll_offset_in(&self.scroll, piece) != PhysicalPoint::default() {
                return self.add(&place, border_box(rect), 0.0);
            }
            place.visible = place.visible.intersect(self.box_on_page(piece));
        }
        self.add_text(piece, &place, true)?;
        for child in view.children(piece) {
            let box_id = view.box_id(child)?;
            let owners = [
                self.element_of(view.node(child)),
                self.origin_of(Some(box_id)),
            ];
            if self.may_be_listed(owners) {
                self.add_box(child)?;
            }
        }
        Some(())
    }

    fn add_text(&mut self, piece: Piece, place: &Place, only_listed: bool) -> Option<()> {
        let view = self.view;
        if view.is_evicted_inline(piece) {
            // A frame shapes such text once it is near where it can show, which in a list is
            // around the list. Only then is it known how far its glyphs reach.
            let visible = place.visible;
            let ink = transform_local_rect(place.matrix, fragment_local_ink(view, piece));
            let around = visible.inflate(visible.width(), visible.height());
            let is_hidden = visible.is_zero_area() || !do_touch(ink, around);
            return is_hidden.then_some(());
        }
        for line in view.lines(piece) {
            for item in line.items() {
                self.add_item(&line, item, place, only_listed)?;
            }
        }
        Some(())
    }

    fn add_item(
        &mut self,
        line: &Line<'_>,
        item: ViewItem,
        place: &Place,
        only_listed: bool,
    ) -> Option<()> {
        let (node, generated_by) = match item {
            ViewItem::TextRun {
                node, generated_by, ..
            }
            | ViewItem::Decoration {
                node, generated_by, ..
            } => (node, generated_by),
            ViewItem::Atomic { .. } => return Some(()),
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
            ViewItem::Decoration {
                rect,
                margin_offset_x,
                ..
            } => PhysicalRect {
                x: rect.x + margin_offset_x.min(0.0),
                width: rect.width + margin_offset_x.abs(),
                ..rect
            },
            _ => self.text_ink(line, item, owners[0], generated_by)?,
        };
        self.add(place, ink, reach)
    }

    /// The rect of a text run and of its glyphs, which can be larger than their line. A selection
    /// fills the line behind them.
    fn text_ink(
        &mut self,
        line: &Line<'_>,
        item: ViewItem,
        owner: Option<NodeId>,
        generated_by: Option<BoxId>,
    ) -> Option<PhysicalRect> {
        let ViewItem::TextRun {
            font_id,
            font_size_px,
            glyph_start,
            glyph_len,
            x,
            y,
            width,
            vertical: is_vertical,
            ..
        } = item
        else {
            return None;
        };
        let start = glyph_start as usize;
        let glyphs = self.view.glyphs().get(start..start + glyph_len as usize)?;
        let weight = self.font_weight(owner, generated_by);
        let (mut left, mut right) = (0.0f32, 0.0f32);
        let (mut above, mut below) = (LINES_ABOVE * font_size_px, LINES_BELOW * font_size_px);
        for glyph in glyphs {
            // The glyphs overhang the run only at its ends.
            // That is not so if the pen can leave the run and come back.
            (glyph.advance >= 0.0).then_some(())?;
            let bounds = self.glyph_extent(font_id, glyph.glyph_id, font_size_px, weight)?;
            let [x_min, y_min, x_max, y_max] = bounds;
            left = left.max(-x_min - glyph.x_offset);
            right = right.max(x_max + glyph.x_offset - glyph.advance);
            above = above.max(y_max - glyph.y_offset);
            below = below.max(glyph.y_offset - y_min);
        }
        let slant = SLANT * above.max(below);
        let (left, right) = (left + slant, right + slant);
        let line_rect = line.rect();
        if is_vertical {
            let side = above.max(below);
            return Some(PhysicalRect {
                x: line_rect.x - side,
                y: y - left,
                width: line_rect.width + 2.0 * side,
                height: left + width + right,
            });
        }
        let baseline = line_rect.y + line.baseline();
        let top = line_rect.y.min(baseline - above);
        let bottom = (line_rect.y + line_rect.height).max(baseline + below);
        Some(PhysicalRect {
            x: x - left,
            y: top,
            width: left + width + right,
            height: bottom - top,
        })
    }

    fn glyph_extent(&mut self, font: u32, glyph: u32, size: f32, weight: f32) -> Option<[f32; 4]> {
        let key = [font, glyph, size.to_bits(), weight.to_bits()];
        if let Some(&extent) = self.glyphs.get(&key) {
            return extent;
        }
        let extent = self.read_glyph_extent(font, glyph, size, weight);
        if self.glyphs.len() >= MAX_GLYPHS {
            self.glyphs.clear();
        }
        self.glyphs.insert(key, extent);
        extent
    }

    /// Read a glyph's ink extent from its font, with the font's coordinates for its weight worked
    /// out once per walk.
    fn read_glyph_extent(
        &mut self,
        font: u32,
        glyph: u32,
        size: f32,
        weight: f32,
    ) -> Option<[f32; 4]> {
        let fonts = &self.doc.text.fonts;
        let id = FontId::from_index(font)?;
        let coords = self
            .coords
            .entry((font, weight.to_bits()))
            .or_insert_with(|| fonts.normalized_coords(id, weight, None));
        fonts.glyph_extent(id, glyph, size, coords.as_slice())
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
    fn may_be_listed(&mut self, owners: [Option<NodeId>; 2]) -> bool {
        let mut owners = owners.into_iter().flatten().peekable();
        owners.peek().is_none() || owners.any(|node| self.is_in_listed(node))
    }

    fn is_in_listed(&mut self, node: NodeId) -> bool {
        let dom = &self.doc.dom;
        let mut path = Vec::new();
        for id in successors(Some(node), |&id| flat_tree_parent(dom, id)) {
            if self.listed.contains(&id) {
                return true;
            }
            if self.unlisted.contains(&id) {
                break;
            }
            path.push(id);
        }
        self.unlisted.extend(path);
        false
    }

    /// Whether `node` is an SVG that can draw outside of its box. No rect of it tells how far that
    /// is.
    fn is_open_svg(&self, node: NodeId) -> bool {
        let dom = &self.doc.dom;
        let element = dom.element(node);
        let is_svg = element.is_some_and(|element| &**dom.tag_name(element) == "svg");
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
        ink.reach = farther(ink.reach, self.content_reach_at(node));
        self.inks.insert(node, ink);
        ink
    }

    /// How far `node` and all around it make the ink in `node` reach.
    fn content_reach_at(&mut self, node: NodeId) -> Option<f64> {
        let dom = &self.doc.dom;
        let mut reach = Some(0.0);
        let mut path = Vec::new();
        for id in successors(Some(node), |&id| flat_tree_parent(dom, id)) {
            if let Some(&known) = self.content_reaches.get(&id) {
                reach = known;
                break;
            }
            path.push(id);
        }
        for id in path.into_iter().rev() {
            let own = self.with_styles(id, reach_into_content);
            reach = farther(reach, own.unwrap_or(Some(0.0)));
            self.content_reaches.insert(id, reach);
        }
        reach
    }

    fn with_styles<R>(&self, node: NodeId, read: impl FnOnce(&ElementStyles) -> R) -> Option<R> {
        if let Some(styles) = oldest_style(self.replaced, self.oldest.as_deref(), node) {
            return Some(read(styles));
        }
        let data = self.doc.dom.stylo_data(node)?.borrow();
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

/// Whether `replaced` is in node order, so the first entry for a node is found where it is.
pub(super) fn in_node_order<T>(replaced: &[(NodeId, T)]) -> bool {
    replaced.windows(2).all(|pair| pair[0].0 <= pair[1].0)
}

/// Where the first entry for each node is in `replaced`, sorted by node, for a list that is not
/// in node order. The first entry of a node is its oldest style, so the later ones are dropped.
pub(super) fn oldest_index<T>(replaced: &[(NodeId, T)]) -> Vec<(NodeId, usize)> {
    let mut index: Vec<(NodeId, usize)> = replaced
        .iter()
        .enumerate()
        .map(|(at, (node, _))| (*node, at))
        .collect();
    index.sort_unstable();
    index.dedup_by_key(|entry| entry.0);
    index
}

/// The first entry for `node` in `replaced`, which is in node order unless `oldest` indexes it.
pub(super) fn oldest_style<'a, T>(
    replaced: &'a [(NodeId, T)],
    oldest: Option<&[(NodeId, usize)]>,
    node: NodeId,
) -> Option<&'a T> {
    let at = match oldest {
        None => replaced.partition_point(|&(id, _)| id < node),
        Some(oldest) => {
            let found = oldest.partition_point(|&(id, _)| id < node);
            oldest.get(found).filter(|&&(id, _)| id == node)?.1
        }
    };
    let (id, value) = replaced.get(at)?;
    (*id == node).then_some(value)
}

/// How far an element makes the ink of all in it reach: with thick lines through text, or
/// without a limit if it has a filter or another style for its first line.
pub(crate) fn reach_into_content(styles: &ElementStyles) -> Option<f64> {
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

fn border_box(rect: PhysicalRect) -> PhysicalRect {
    PhysicalRect {
        x: 0.0,
        y: 0.0,
        ..rect
    }
}

fn farther(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    Some(a?.max(b?))
}

fn do_touch(a: Rect, b: Rect) -> bool {
    a.x0 < b.x1 && b.x0 < a.x1 && a.y0 < b.y1 && b.y0 < a.y1
}
