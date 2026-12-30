//! List markers and marker style resolution.

use style::counter_style::CounterStyle;
use style::properties::{ComputedValues, LonghandId};
use style::selector_parser::PseudoElement;
use style::values::computed::Image;
use wave_dom::{Document, NaturalSize, NodeId};
use wave_text::bidi_segment::WhiteSpaceMode;

use super::replaced_metadata::natural_meta;
use super::{Builder, IMAGE_MARKER_GAP};
use crate::box_tree::{StyleId, BOX_FLAG_MARKER_IMAGE, BOX_FLAG_OUTSIDE_MARKER};
use crate::counters::{format_marker, AuthorCounterStyles, CounterStyleKind, MarkerStyle};
use crate::sand_style::counter_styles::CounterStyleRef;
use crate::geometry::LogicalEdges;
use crate::style_extract::{
    counter_style_ref, extract_box_style, BoxStyle, DisplayMode, LengthPct, LengthPctAuto,
    ListStyleType, PositionKind, TextAlign,
};
use crate::BoxId;

impl Builder<'_> {
    #[inline(never)]
    pub(super) fn push_list_marker(&mut self, node: NodeId, style: StyleId) {
        let marker_style = self.marker_style_for(node, None, style);
        let style_data = self.tree.style_by_id(style);
        let inside = style_data.list_style_inside()
            || (style_data.is_inline_list_item() && style_data.display != DisplayMode::InlineBlock);
        let computed = self.doc.probe_pseudo_style(node, PseudoElement::Marker);
        let marker_pseudo = computed.as_deref().map(extract_box_style);
        if marker_pseudo.as_ref().is_some_and(BoxStyle::content_none) {
            return;
        }
        let content = computed
            .as_deref()
            .zip(marker_pseudo.as_ref())
            .and_then(|(cv, marker)| {
                let pseudo = Some(PseudoElement::Marker);
                let scope = self.counter_styles.scope(node, pseudo, LonghandId::Content);
                self.eval_content(marker, cv.get_quotes(), scope)
            });
        let (image, symbol) = match content {
            Some(_) => (None, None),
            None => (
                self.doc
                    .with_computed_style(node, |cv| marker_image_size(self.doc, cv))
                    .flatten(),
                symbol_list_style(&marker_style),
            ),
        };
        let is_number = content.is_none() && image.is_none() && symbol.is_none();
        let ordinal = self.current_ordinal;
        let styles = &mut self.counter_styles;
        let text = content.or_else(|| format_marker(&marker_style, ordinal, styles));
        if is_number && text.as_ref().is_some_and(|text| !text.is_empty()) {
            self.note_number();
        }
        if let Some(marker) = self.alloc_marker_box(
            node,
            style,
            marker_pseudo,
            inside,
            text.unwrap_or_default(),
            image,
            symbol,
        ) {
            self.child_stack.push(marker);
        }
    }

    pub(super) fn note_number(&mut self) {
        let list = self.ordinals.list().map(|(list, _)| list);
        self.tree.counters_mut().note_number(list);
        self.has_loose_numbers |= self.ordinals.are_loose();
    }

    /// Allocate the marker box of a list item from its resolved content. `marker_pseudo` is the
    /// item's `::marker` style when one matched; a pseudo-element list item passes `None`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn alloc_marker_box(
        &mut self,
        node: NodeId,
        style: StyleId,
        marker_pseudo: Option<BoxStyle>,
        inside: bool,
        text: String,
        image: Option<NaturalSize>,
        symbol: Option<ListStyleType>,
    ) -> Option<BoxId> {
        if image.is_none() && text.is_empty() {
            return None;
        }
        let mut text = text;
        let base_style = match marker_pseudo {
            Some(marker) => self.tree.push_style(marker),
            None => style,
        };
        let text_style = self.text_style_for(base_style);
        let marker = if let Some(image) = image {
            self.alloc_marker_image(image, text_style, inside)
        } else {
            if !inside && symbol.is_some() {
                text.truncate(text.trim_end().len());
            }
            let marker_text_style = self.marker_text_style(text_style, inside, symbol);
            self.tree.alloc_synthetic_text(text, marker_text_style)
        };
        if !inside {
            if let Some(node) = self.tree.get_mut(marker) {
                node.flags |= BOX_FLAG_OUTSIDE_MARKER;
            }
        }
        self.tree
            .set_pseudo_source(marker, node, PseudoElement::Marker);
        Some(marker)
    }

    #[cold]
    #[inline(never)]
    fn marker_text_style(
        &mut self,
        base: StyleId,
        inside: bool,
        symbol: Option<ListStyleType>,
    ) -> StyleId {
        let mut style = if inside {
            self.tree.style_by_id(base).clone()
        } else {
            let mut style = BoxStyle::inherited_for_anonymous(
                self.tree.style_by_id(base),
                DisplayMode::InlineBlock,
            );
            style.position = PositionKind::Absolute;
            style.text_align = TextAlign::Start;
            style.set_text_indent(LengthPct::Px(0.0));
            style
        };
        if !inside || symbol.is_some() {
            style.white_space = WhiteSpaceMode::Pre;
        }
        style.set_list_style_type(symbol.unwrap_or(ListStyleType::None));
        self.tree.push_style(style)
    }

    /// The marker of a list item, which is `node` or its `pseudo`. `style` is only read when there
    /// is no computed style, because a box style does not keep names and strings.
    pub(super) fn marker_style_for(
        &mut self,
        node: NodeId,
        pseudo: Option<PseudoElement>,
        style: StyleId,
    ) -> MarkerStyle {
        let computed = match pseudo {
            Some(pseudo) => self.doc.probe_pseudo_style(node, pseudo),
            None => self.doc.computed_style(node),
        };
        let Some(computed) = computed else {
            return marker_style_from_box(self.tree.style_by_id(style).list_style_type());
        };
        let author = &mut self.counter_styles;
        let scope = author.scope(node, pseudo, LonghandId::ListStyleType);
        marker_style_from_computed(&computed.get_list().list_style_type.0, scope, author)
    }

    /// The image is a replaced box so that line layout stands it on the baseline. Its end margin
    /// is the gap before the item's text, which stays when the marker is inside.
    fn alloc_marker_image(&mut self, natural: NaturalSize, base: StyleId, inside: bool) -> BoxId {
        let (display, position) = if inside {
            (DisplayMode::InlineBlock, PositionKind::Static)
        } else {
            (DisplayMode::Block, PositionKind::Absolute)
        };
        let mut style = BoxStyle::inherited_for_anonymous(self.tree.style_by_id(base), display);
        style.position = position;
        let gap = LogicalEdges {
            inline_end: IMAGE_MARKER_GAP,
            ..LogicalEdges::default()
        }
        .to_physical(style.writing_mode, style.direction);
        style.margin = [gap.top, gap.right, gap.bottom, gap.left].map(LengthPctAuto::Px);
        style.set_list_style_type(ListStyleType::None);
        let style_id = self.tree.push_style(style);
        let meta = natural_meta(natural.width, natural.height, natural.aspect_ratio, false);
        self.alloc_replaced_box(None, style_id, meta, BOX_FLAG_MARKER_IMAGE)
    }
}
pub(crate) fn marker_style_from_computed(
    value: &CounterStyle,
    scope: NodeId,
    author: &mut AuthorCounterStyles<'_>,
) -> MarkerStyle {
    match value {
        CounterStyle::String(text) => return MarkerStyle::Text(text.to_string()),
        CounterStyle::None => return MarkerStyle::None,
        CounterStyle::Name(_) | CounterStyle::Symbols { .. } => {}
    }
    let value = counter_style_ref(value);
    match (author.find(&value, scope), &value) {
        (Some(style), _) => MarkerStyle::Author(style),
        (None, CounterStyleRef::Name(name)) => MarkerStyle::from_name(name),
        (None, CounterStyleRef::Symbols { .. }) => MarkerStyle::None,
    }
}

/// The built-in symbol `marker` draws, which layout sizes by its kind when it is outside. An
/// author style is text even when it extends a symbol, because its rule can change that text.
pub(crate) fn symbol_list_style(marker: &MarkerStyle) -> Option<ListStyleType> {
    let MarkerStyle::BuiltIn(kind) = marker else {
        return None;
    };
    match kind {
        CounterStyleKind::Disc => Some(ListStyleType::Disc),
        CounterStyleKind::Circle => Some(ListStyleType::Circle),
        CounterStyleKind::Square => Some(ListStyleType::Square),
        CounterStyleKind::DisclosureOpen => Some(ListStyleType::DisclosureOpen),
        CounterStyleKind::DisclosureClosed => Some(ListStyleType::DisclosureClosed),
        _ => None,
    }
}

/// Natural size of the image that replaces the marker text of a list item with this style.
/// `None` falls back to `list-style-type`: no image, or one still loading, failed or unsupported.
pub(crate) fn marker_image_size(doc: &Document, item: &ComputedValues) -> Option<NaturalSize> {
    match &item.get_list().list_style_image {
        Image::Url(url) => doc.marker_image_size(url.url()?.as_str()),
        Image::Gradient(_) | Image::Image(_) => Some(NaturalSize::default()),
        _ => None,
    }
}

pub(crate) fn marker_style_from_box(value: ListStyleType) -> MarkerStyle {
    let kind = match value {
        ListStyleType::None => return MarkerStyle::None,
        ListStyleType::Disc => CounterStyleKind::Disc,
        ListStyleType::Circle => CounterStyleKind::Circle,
        ListStyleType::Square => CounterStyleKind::Square,
        ListStyleType::Decimal | ListStyleType::Other => CounterStyleKind::Decimal,
        ListStyleType::DecimalLeadingZero => CounterStyleKind::DecimalLeadingZero,
        ListStyleType::LowerRoman => CounterStyleKind::LowerRoman,
        ListStyleType::UpperRoman => CounterStyleKind::UpperRoman,
        ListStyleType::LowerAlpha => CounterStyleKind::LowerAlpha,
        ListStyleType::UpperAlpha => CounterStyleKind::UpperAlpha,
        ListStyleType::LowerGreek => CounterStyleKind::LowerGreek,
        ListStyleType::Armenian => CounterStyleKind::Armenian,
        ListStyleType::Georgian => CounterStyleKind::Georgian,
        ListStyleType::DisclosureOpen => CounterStyleKind::DisclosureOpen,
        ListStyleType::DisclosureClosed => CounterStyleKind::DisclosureClosed,
    };
    MarkerStyle::BuiltIn(kind)
}
