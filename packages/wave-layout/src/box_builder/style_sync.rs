//! Style interning and dirty-style synchronization.

use std::sync::Arc;

use markup5ever::local_name;
use rustc_hash::FxHashSet;
use style::properties::ComputedValues;
use style::properties::generated::longhands::_moz_box_orient::computed_value::T as BoxOrient;
use style::selector_parser::PseudoElement;
use style::values::computed::{Appearance, Display as StyloDisplay};
use style::values::specified::box_::{DisplayInside, DisplayOutside};
use wave_dom::element::ElementData;
use wave_dom::flat_tree::{flat_parent, for_each_flat_child};
use wave_dom::{Damage, Document, NodeId};
use wave_text::fonts::FontRegistry;

use super::base_select;
use super::replaced_metadata::{is_checkable, populate_replaced_metadata};
use super::{default_display_for_element, inline_display_of, is_replaced_tag};
use crate::box_tree::{BoxKind, BoxMetadata, BoxTree, StyleId};
use crate::geometry::LogicalEdges;
use crate::style_extract::{
    extract_box_style, AlignValue, BorderCollapse, BoxStyle, DisplayMode, FlexDirection, FloatSide,
    LengthPct, LengthPctAuto, PositionKind, VerticalAlign,
};
use crate::BoxId;

pub(super) fn inline_content_style_of(base: &BoxStyle) -> BoxStyle {
    let mut cloned = base.clone();
    cloned.display = DisplayMode::Inline;
    cloned.position = PositionKind::Static;
    cloned.float = FloatSide::None;
    cloned.vertical_align = VerticalAlign::Baseline;
    let text_box = cloned.text_box().without_trim();
    cloned.keep_inherited_rare();
    cloned.set_text_box(text_box);
    cloned.margin = [LengthPctAuto::Px(0.0); 4];
    cloned.border = [0.0; 4];
    cloned.width = LengthPctAuto::Auto;
    cloned.height = LengthPctAuto::Auto;
    cloned
}

pub(crate) fn inline_text_style_id(tree: &mut BoxTree, base_id: StyleId) -> StyleId {
    let base = tree.style_by_id(base_id);
    if base.display == DisplayMode::Inline
        && base.position == PositionKind::Static
        && base.float == FloatSide::None
    {
        return base_id;
    }
    if let Some(cached) = tree.inline_text_style(base_id) {
        return cached;
    }
    let id = tree.push_style(inline_content_style_of(base));
    tree.cache_inline_text_style(base_id, id);
    id
}

fn intern_box_style(tree: &mut BoxTree, key: usize, style: BoxStyle) -> StyleId {
    let hash = style.hash64();
    let id = tree
        .find_style_with_hash(&style, hash)
        .unwrap_or_else(|| tree.push_style_hashed(style, hash));
    tree.cache_computed_style(key, id);
    id
}

/// Kept out of the recursion over the elements, so deep trees use less stack.
#[inline(never)]
pub(super) fn add_element_style(
    tree: &mut BoxTree,
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    computed: &ComputedValues,
) -> StyleId {
    let style = element_box_style(doc, node, el, computed);
    // Elements that were styled one at a time have equal styles at other addresses.
    intern_box_style(tree, computed as *const _ as usize, style)
}

/// The box style of `el`, with what its element or display type changes in the computed style.
#[cold]
#[inline(never)]
pub(crate) fn apply_native_control_style(style: &mut BoxStyle) {
    style.set_padding([LengthPct::Px(0.0); 4]);
    style.border = [0.0; 4];
}

#[cold]
#[inline(never)]
fn apply_ruby_display(
    doc: &Document,
    el: &ElementData,
    computed: &ComputedValues,
    style: &mut BoxStyle,
) {
    let default = default_display_for_element(doc, el);
    let inside_ruby = computed
        .flags
        .contains(style::computed_value_flags::ComputedValueFlags::SHOULD_SUPPRESS_LINEBREAK);
    style.display = if default == DisplayMode::Block && inside_ruby {
        DisplayMode::InlineBlock
    } else {
        default
    };
}

#[cold]
#[inline(never)]
pub(crate) fn button_align_content(style: &mut BoxStyle) {
    style.set_align_content(AlignValue::Center);
    if let Some(rare) = style.rare.as_mut().filter(|rare| rare.align_content_unsafe) {
        Arc::make_mut(rare).align_content_unsafe = false;
    }
}

fn is_internal_table_or_ruby(display: StyloDisplay) -> bool {
    matches!(
        display.outside(),
        DisplayOutside::InternalTable | DisplayOutside::InternalRuby
    ) || matches!(display, StyloDisplay::TableCaption)
}

pub(crate) fn element_box_style(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    computed: &ComputedValues,
) -> BoxStyle {
    let mut style = extract_box_style(computed);
    // The native look of a checkbox or radio button leaves no room for padding or a border.
    if computed.get_box().appearance != Appearance::None && is_checkable(doc, node, el) {
        apply_native_control_style(&mut style);
    }
    let display = *computed.get_box().get_display();
    if is_replaced_tag(doc, el) && is_internal_table_or_ruby(display) {
        style.display = DisplayMode::InlineBlock;
    } else if matches!(
        display,
        StyloDisplay::RubyBase | StyloDisplay::RubyBaseContainer | StyloDisplay::RubyTextContainer
    ) {
        apply_ruby_display(doc, el, computed, &mut style);
    }
    // CSS 2.1 §17.6.2: the collapsing border model ignores table padding.
    if matches!(style.display, DisplayMode::Table | DisplayMode::InlineTable)
        && style.border_collapse() == BorderCollapse::Collapse
    {
        style.set_padding([LengthPct::Px(0.0); 4]);
    }
    if display.inside() == DisplayInside::WebkitBox {
        style.display = DisplayMode::Flex;
        let flex_direction = match computed.get_xul().slow_clone__moz_box_orient() {
            BoxOrient::Vertical => FlexDirection::Column,
            _ => FlexDirection::Row,
        };
        style.set_flex_direction(flex_direction);
    }
    if style.display == DisplayMode::Inline && el.ns().is_html() {
        style.display = inline_display_of(doc, el);
    }
    // A button that is not a flex or grid container centres its content in the block axis.
    let flows = !matches!(
        style.display,
        DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid
    );
    if flows && el.ns().is_html() && *doc.tag_name(el) == local_name!("button") {
        button_align_content(&mut style);
    }
    style
}

fn computed_style_id(tree: &mut BoxTree, doc: &Document, node: NodeId) -> Option<StyleId> {
    doc.with_computed_style(node, |computed| {
        let key = computed as *const _ as usize;
        let style = match doc.element(node) {
            Some(el) => element_box_style(doc, node, el, computed),
            None => extract_box_style(computed),
        };
        if let Some(existing) = tree.style_id_for_computed(key) {
            if tree.style_by_id(existing) == &style {
                return existing;
            }
        }
        intern_box_style(tree, key, style)
    })
}

/// The style of the anonymous block that holds a split inline element's block children.
pub(super) fn split_block_style_of(element: &BoxStyle) -> BoxStyle {
    let mut block = BoxStyle::inherited_for_anonymous(element, DisplayMode::Block);
    if matches!(
        element.position,
        PositionKind::Relative | PositionKind::Sticky
    ) {
        block.position = element.position;
        block.set_rare(|rare| {
            rare.inset = element.inset();
            rare.z_index = element.z_index();
        });
    }
    block
}

/// Whether any laid-out form control's intrinsic metadata disagrees with the DOM.
pub fn form_control_metadata_changed(
    tree: &BoxTree,
    doc: &Document,
    fonts: Option<&FontRegistry>,
) -> bool {
    for &id in tree.form_controls() {
        let Some(node) = tree.get(id) else {
            continue;
        };
        let Some(nid) = node.node_id else {
            continue;
        };
        let Some(el) = doc.element(nid) else {
            continue;
        };
        if node.kind != BoxKind::Replaced {
            if base_select::has_old_label(tree, doc, id, nid) {
                return true;
            }
            continue;
        }
        let style = tree.style_by_id(node.style_id);
        let mut fresh = BoxMetadata {
            col_span: 1,
            row_span: 1,
            ..BoxMetadata::default()
        };
        populate_replaced_metadata(doc, nid, el, &mut fresh, style, fonts);
        let old = tree.meta_of(id, node);
        if old.natural_width != fresh.natural_width
            || old.natural_height != fresh.natural_height
            || old.aspect_ratio != fresh.aspect_ratio
            || old.has_natural_size != fresh.has_natural_size
            || old.is_form_control != fresh.is_form_control
            || old.is_compressible != fresh.is_compressible
            || old.is_color_input != fresh.is_color_input
        {
            return true;
        }
    }
    false
}

fn shadow_boxes_stale(tree: &BoxTree, doc: &Document) -> bool {
    let Some(root) = tree.root() else {
        return false;
    };
    let mut flat = FxHashSet::default();
    let mut stack = vec![doc.root()];
    while let Some(node) = stack.pop() {
        if !flat.insert(node) {
            continue;
        }
        for_each_flat_child(doc, node, |child| stack.push(child));
    }
    let mut boxes = vec![root];
    while let Some(id) = boxes.pop() {
        let Some(node) = tree.get(id) else {
            continue;
        };
        if let Some(nid) = node.node_id {
            if !flat.contains(&nid) {
                return true;
            }
        }
        boxes.extend(tree.children(id));
    }
    false
}

fn style_is_list_item(tree: &BoxTree, style_id: StyleId) -> bool {
    let style = tree.style_by_id(style_id);
    style.display == DisplayMode::ListItem || style.is_inline_list_item()
}

fn element_is_list_item(doc: &Document, node: NodeId) -> bool {
    doc.with_computed_style(node, |cv| cv.get_box().display.is_list_item())
        .unwrap_or(false)
}

/// Give layout-dirty boxes their new styles and return the boxes whose style changed, or `None`
/// if the change needs other boxes. The styles are unchanged then, and the caller builds a tree.
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn sync_dirty_styles(tree: &mut BoxTree, doc: &Document) -> Option<Vec<BoxId>> {
    let result = sync_dirty_styles_inner(tree, doc);
    tree.clear_computed_style_cache();
    result
}

/// The style of one piece of a split inline element, matching `Builder::piece_style`.
fn split_piece_style(element: &BoxStyle, cut_start: bool, cut_end: bool) -> BoxStyle {
    if !element.has_inline_edges() || (!cut_start && !cut_end) {
        return element.clone();
    }
    let kept = LogicalEdges {
        inline_start: f32::from(u8::from(!cut_start)),
        inline_end: f32::from(u8::from(!cut_end)),
        block_start: 1.0,
        block_end: 1.0,
    };
    let sides = kept.to_physical(element.writing_mode, element.direction);
    let mut piece = element.clone();
    for (side, kept) in [sides.top, sides.right, sides.bottom, sides.left]
        .into_iter()
        .enumerate()
    {
        if kept == 0.0 {
            piece.margin[side] = LengthPctAuto::Px(0.0);
            if piece.padding()[side] != LengthPct::Px(0.0) {
                piece.rare_mut().padding[side] = LengthPct::Px(0.0);
            }
            piece.border[side] = 0.0;
        }
    }
    piece
}

/// The new style of the box of `nid`, with the cut edges of a split inline piece.
fn restyled_style_id(
    tree: &mut BoxTree,
    doc: &Document,
    nid: NodeId,
    cut_start: bool,
    cut_end: bool,
) -> Option<StyleId> {
    let sid = computed_style_id(tree, doc, nid)?;
    if !tree.is_split_inline(nid) {
        return Some(sid);
    }
    let piece = split_piece_style(tree.style_by_id(sid), cut_start, cut_end);
    let hash = piece.hash64();
    let known = tree.find_style_with_hash(&piece, hash);
    Some(known.unwrap_or_else(|| tree.push_style_hashed(piece, hash)))
}

/// Whether the new style of the box of `nid` equals its old style in every layout field.
fn same_layout(
    tree: &mut BoxTree,
    doc: &Document,
    nid: NodeId,
    cut_start: bool,
    cut_end: bool,
    style_id: StyleId,
) -> bool {
    restyled_style_id(tree, doc, nid, cut_start, cut_end).is_some_and(|sid| {
        crate::restyle::is_same_style(tree.style_by_id(style_id), tree.style_by_id(sid))
    })
}

/// Whether a marker box still gets the layout style its list item gives it.
fn marker_keeps_layout(
    tree: &mut BoxTree,
    doc: &Document,
    origin: NodeId,
    parent_style: Option<StyleId>,
) -> bool {
    let restyled = doc.is_layout_dirty(origin)
        || doc
            .restyled_markers()
            .iter()
            .any(|&(item, _)| item == origin);
    if restyled {
        return false;
    }
    let Some(parent_style) = parent_style else {
        return false;
    };
    computed_style_id(tree, doc, origin).is_some_and(|sid| {
        crate::restyle::is_same_style(tree.style_by_id(parent_style), tree.style_by_id(sid))
    })
}

fn sync_dirty_styles_inner(tree: &mut BoxTree, doc: &Document) -> Option<Vec<BoxId>> {
    tree.clear_computed_style_cache();
    if doc.has_shadow_roots() && shadow_boxes_stale(tree, doc) {
        return None;
    }
    let Some(root) = tree.root() else {
        return Some(Vec::new());
    };
    let mut updates: Vec<(BoxId, StyleId)> = Vec::new();
    let mut stack = vec![(root, false, false, false)];
    while let Some((id, ancestor_dirty, dirty_subtree, ancestor_restyled)) = stack.pop() {
        let Some(node) = tree.get(id) else {
            continue;
        };
        let node_id = node.node_id;
        let kind = node.kind;
        let style_id = node.style_id;
        let (cut_start, cut_end) = (node.is_piece_cut_start(), node.is_piece_cut_end());
        let text_slice = tree.text_slice(id, node).is_some();
        let parent_style = node.parent.and_then(|p| tree.get(p)).map(|p| p.style_id);
        let mut descend = node_id.is_none();
        let mut child_dirty = ancestor_dirty;
        let mut child_subtree = dirty_subtree;
        let mut child_restyled = ancestor_restyled;
        if let Some(nid) = node_id {
            let dirty = doc.is_layout_dirty(nid);
            let dirty_desc = doc.has_dirty_layout_descendants(nid);
            descend |= dirty || dirty_desc;
            child_dirty |= dirty;
            child_subtree |= dirty || dirty_desc;
            let restyled = dirty || ancestor_dirty;
            if restyled && text_slice {
                let base_id = flat_parent(doc, nid)
                    .and_then(|parent| computed_style_id(tree, doc, parent))
                    .or(parent_style);
                let new_id = base_id.map(|base_id| inline_text_style_id(tree, base_id));
                let same = new_id.is_some_and(|sid| {
                    crate::restyle::is_same_style(tree.style_by_id(style_id), tree.style_by_id(sid))
                });
                if !same {
                    return None;
                }
            }
            if restyled
                && (style_is_list_item(tree, style_id)
                    || (kind != BoxKind::Text && element_is_list_item(doc, nid)))
            {
                let marker_damaged = doc
                    .restyled_markers()
                    .iter()
                    .any(|&(item, damage)| item == nid && damage.contains(Damage::LAYOUT));
                if marker_damaged || !same_layout(tree, doc, nid, cut_start, cut_end, style_id) {
                    return None;
                }
            }
            if restyled && kind == BoxKind::Text {
                child_restyled |= dirty;
                let base_id = flat_parent(doc, nid)
                    .and_then(|parent| computed_style_id(tree, doc, parent))
                    .or(parent_style);
                if let Some(base_id) = base_id {
                    let sid = inline_text_style_id(tree, base_id);
                    updates.push((id, sid));
                }
            } else if dirty && (holds_fieldset_content(tree, id) || changes_select(doc, nid, kind))
            {
                return None;
            } else if dirty {
                let sid = restyled_style_id(tree, doc, nid, cut_start, cut_end);
                if sid.is_some_and(|sid| {
                    tree.style_by_id(style_id).white_space != tree.style_by_id(sid).white_space
                }) {
                    return None;
                }
                // Each piece of a split element has its own edges, and edges decide which pieces
                // and lines exist at all. A piece with a different layout style rebuilds them.
                if tree.is_split_inline(nid)
                    && !sid.is_some_and(|sid| {
                        crate::restyle::is_same_style(
                            tree.style_by_id(style_id),
                            tree.style_by_id(sid),
                        )
                    })
                {
                    return None;
                }
                if tree.skips_auto_children(nid)
                    && doc
                        .with_computed_style(nid, |cv| {
                            *cv.get_content_visibility()
                                != style::values::computed::ContentVisibility::Auto
                        })
                        .unwrap_or(true)
                {
                    return None;
                }
                child_restyled |= sid != Some(style_id);
                // Columns need boxes for inline content, which other blocks lay out directly.
                let was_multicol = tree.style_by_id(style_id).is_multicol();
                if sid.is_some_and(|sid| was_multicol != tree.style_by_id(sid).is_multicol()) {
                    return None;
                }
                updates.extend(sid.map(|sid| (id, sid)));
            }
        } else if let Some(node) = tree.split_block_node(id) {
            if doc.is_layout_dirty(node) || ancestor_dirty || ancestor_restyled {
                let unchanged = computed_style_id(tree, doc, node).is_some_and(|sid| {
                    split_block_style_of(tree.style_by_id(sid)) == *tree.style_by_id(style_id)
                });
                if !unchanged {
                    return None;
                }
            }
        } else if let Some(source) = tree
            .generating_pseudo(id)
            .filter(|source| source.pseudo == PseudoElement::Marker)
        {
            let restyled =
                ancestor_dirty || ancestor_restyled || doc.is_layout_dirty(source.origin);
            if restyled && !marker_keeps_layout(tree, doc, source.origin, parent_style) {
                return None;
            }
        } else if (ancestor_dirty
            && (ancestor_restyled || !anonymous_takes_parent_style(tree, id, kind)))
            || (dirty_subtree && kind.is_anonymous_table_box())
            || tree
                .generating_pseudo(id)
                .is_some_and(|source| doc.is_layout_dirty(source.origin))
        {
            return None;
        }
        if descend {
            stack.extend(
                tree.children(id)
                    .map(|child| (child, child_dirty, child_subtree, child_restyled)),
            );
        }
    }
    Some(tree.restyle_boxes(updates))
}

/// Whether an anonymous box is an inline wrapper whose style is the parent's with its own
/// display. Pseudo boxes, table boxes and every other anonymous kind keep a rebuild.
fn anonymous_takes_parent_style(tree: &BoxTree, id: BoxId, kind: BoxKind) -> bool {
    kind == BoxKind::AnonymousBlock
        && tree.split_block_node(id).is_none()
        && tree.generating_pseudo(id).is_none()
}

/// Whether `node` is a select that has boxes inside or gets them. They follow from its style.
fn changes_select(doc: &Document, node: NodeId, kind: BoxKind) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    let is_select = el.ns().is_html() && *doc.tag_name(el) == local_name!("select");
    is_select && (kind != BoxKind::Replaced || base_select::is_base_select(doc, node, el))
}

/// Whether the box and its anonymous content share one style, of a flex or grid fieldset.
fn holds_fieldset_content(tree: &BoxTree, id: BoxId) -> bool {
    crate::fc::fieldset::content_container(tree, id).is_some()
}
