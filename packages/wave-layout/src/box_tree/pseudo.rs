//! Generated-box bookkeeping for pseudo-elements on the box tree.

use style::selector_parser::PseudoElement;
use wave_dom::{Document, NodeId};

use crate::style_extract::ListStyleType;
use crate::BoxId;
use super::{BoxKind, BoxNode, BoxTree, StyleId};

/// The pseudo-element that generated a box and the element it belongs to. Paint reads the style
/// through it, so a restyle that only changes colors needs no new boxes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PseudoSource {
    pub origin: NodeId,
    pub pseudo: PseudoElement,
    /// What the style inherits from when it is not `origin`: a `::first-letter` continues the
    /// inline element, or the `::before` of an element, that its text belongs to.
    pub parent: Option<(NodeId, Option<PseudoElement>)>,
}

impl PseudoSource {
    /// The Sand style of this pseudo-element, resolving a lazy one on request.
    pub fn sand_style_id(&self, doc: &Document) -> Option<sand::computed::StyleId> {
        let pseudo = self.sand_pseudo()?;
        let Some((node, parent_pseudo)) = self.parent else {
            return doc
                .pseudo_id(self.origin, pseudo)
                .map(|probed| probed.style);
        };
        let parent = match parent_pseudo {
            Some(parent_pseudo) => {
                let parent = PseudoSource {
                    origin: node,
                    pseudo: parent_pseudo,
                    parent: None,
                };
                doc.pseudo_id(node, parent.sand_pseudo()?)?.style
            }
            None => doc.style_id(node)?,
        };
        doc.pseudo_id_with_parent(self.origin, pseudo, parent)
    }

    /// The Sand name of `pseudo`, or `None` for a pseudo-element whose style Sand does not store.
    pub fn sand_pseudo(&self) -> Option<sand::selectors::PseudoElement> {
        use sand::selectors::PseudoElement as Sand;
        match self.pseudo {
            PseudoElement::Before => Some(Sand::Before),
            PseudoElement::After => Some(Sand::After),
            PseudoElement::Marker => Some(Sand::Marker),
            PseudoElement::FirstLine => Some(Sand::FirstLine),
            PseudoElement::FirstLetter => Some(Sand::FirstLetter),
            _ => None,
        }
    }
}

impl BoxTree {
    /// Record that `pseudo` of `origin` generated box `id`, since generated boxes carry no DOM
    /// node and both hit testing and paint must still reach their element.
    pub(crate) fn set_pseudo_source(&mut self, id: BoxId, origin: NodeId, pseudo: PseudoElement) {
        let source = PseudoSource {
            origin,
            pseudo,
            parent: None,
        };
        self.store_pseudo_source(id, source);
    }

    /// Record `source` in the side record of a synthetic text box, or in the map for other boxes.
    fn store_pseudo_source(&mut self, id: BoxId, source: PseudoSource) {
        let index = self
            .get(id)
            .and_then(|node| self.synthetic_text_index(id, node));
        if let Some(entry) = index.and_then(|index| self.synthetic_texts.get_mut(index)) {
            entry.source = Some(source);
        } else {
            self.pseudo_sources.insert(id, source);
        }
    }

    /// The pseudo source of `id`, wherever the box keeps it.
    pub(super) fn pseudo_source_of(&self, id: BoxId) -> Option<&PseudoSource> {
        let node = self.get(id)?;
        // Generated boxes carry no DOM node; every other box has no pseudo source.
        if node.node_id.is_some() {
            return None;
        }
        if let Some(index) = self.synthetic_text_index(id, node) {
            return self
                .synthetic_texts
                .get(index)
                .and_then(|text| text.source.as_ref());
        }
        if self.pseudo_sources.is_empty() {
            return None;
        }
        self.pseudo_sources.get(&id)
    }

    /// Record the image URL of a generated replaced box, which has no DOM node to find it by.
    pub(crate) fn set_content_image_url(&mut self, id: BoxId, url: String) {
        self.content_images.insert(id, url);
    }

    /// The image URL of the generated replaced box id, for paint.
    pub fn content_image_url(&self, id: BoxId) -> Option<&str> {
        self.content_images.get(&id).map(String::as_str)
    }

    /// Allocate the box of a `::first-letter`, to which the caller appends the text box. Unlike
    /// `set_pseudo_source`, this takes a source that can inherit from another box than `origin`.
    pub(crate) fn alloc_first_letter(
        &mut self,
        kind: BoxKind,
        style_id: StyleId,
        source: PseudoSource,
    ) -> BoxId {
        let id = self.alloc_box(BoxNode::new(kind, None, style_id));
        self.store_pseudo_source(id, source);
        id
    }

    /// Allocate the detached pseudo box paint uses to resolve a `::first-line` style.
    pub(crate) fn alloc_first_line_box(&mut self, origin: NodeId, style_id: StyleId) -> BoxId {
        if let Some(&id) = self.first_line_boxes.get(&origin) {
            return id;
        }
        let id = self.alloc_box(BoxNode::new(BoxKind::Inline, None, style_id));
        self.store_pseudo_source(
            id,
            PseudoSource {
                origin,
                pseudo: PseudoElement::FirstLine,
                parent: None,
            },
        );
        self.first_line_boxes.insert(origin, id);
        id
    }

    /// The detached `::first-line` pseudo box of `origin`, if it has one.
    pub fn first_line_box(&self, origin: NodeId) -> Option<BoxId> {
        self.first_line_boxes.get(&origin).copied()
    }

    /// The `::first-letter` box that text box `node` fills, if any. Runs of that text have a DOM
    /// node, so they need this to paint in the style of the letter.
    pub fn first_letter_box(&self, node: &BoxNode) -> Option<BoxId> {
        let parent = node.parent?;
        let source = self.pseudo_source_of(parent)?;
        source.pseudo.is_first_letter().then_some(parent)
    }

    /// The pseudo-element whose principal box is `id`. Bare text boxes (text markers, and text of
    /// a `display: contents` pseudo) are not one: they have no background, border or effects.
    pub fn pseudo_box(&self, id: BoxId) -> Option<PseudoSource> {
        let source = self.pseudo_source_of(id)?;
        let is_text = self.get(id)?.kind == BoxKind::Text;
        (!is_text).then_some(*source)
    }

    /// Whether `id` is the text box of an inside `disc`, `circle` or `square` marker. Such a
    /// marker takes its advance from the font size, not from the glyph it holds.
    pub fn is_symbol_marker_text(&self, id: BoxId) -> bool {
        let Some(node) = self.get(id) else {
            return false;
        };
        if node.kind != BoxKind::Text || node.is_outside_marker() {
            return false;
        }
        let is_marker = matches!(
            self.pseudo_source_of(id).map(|source| source.pseudo),
            Some(PseudoElement::Marker | PseudoElement::PickerIcon)
        );
        is_marker
            && matches!(
                self.style_by_id(node.style_id).list_style_type(),
                ListStyleType::Disc
                    | ListStyleType::Circle
                    | ListStyleType::Square
                    | ListStyleType::DisclosureOpen
                    | ListStyleType::DisclosureClosed
            )
    }

    /// The element that a hit on generated box `id` targets. A hit on bare generated text has
    /// none and resolves through the box's parent instead.
    #[inline]
    pub fn pseudo_origin(&self, id: BoxId) -> Option<NodeId> {
        Some(self.pseudo_box(id)?.origin)
    }

    /// The pseudo-element that generated box `id` or the pseudo box around it. The nearest DOM
    /// ancestor cannot stand in for its origin, which may be `display: contents`.
    pub fn generating_pseudo(&self, id: BoxId) -> Option<PseudoSource> {
        let mut current = Some(id);
        while let Some(id) = current {
            if let Some(source) = self.pseudo_source_of(id) {
                return Some(*source);
            }
            let node = self.get(id)?;
            if node.node_id.is_some() {
                return None;
            }
            current = node.parent;
        }
        None
    }
}
