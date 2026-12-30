//! Attribute damage classification and layout change notes.
use crate::Document;
use crate::attr_references;
use crate::{Damage, ElementData, LocalName, NamespaceId, NodeId, ReplacedData};
use markup5ever::local_name;

impl Document {
    pub(super) fn note_attr_references(&mut self, found: attr_references::AttrReferences) {
        if !found.is_empty() {
            self.rare_doc_mut().attr_references.extend(found);
        }
    }

    pub(super) fn attr_affects_generated_content(
        &self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) -> bool {
        // A pending sheet may name the attribute too. That needs no answer here: the elements of
        // its rules get new pseudo-element styles and with them new boxes, whatever is written.
        let references = self.rare_doc.as_deref().map(|rare| &rare.attr_references);
        if ns != NamespaceId::None {
            return references.is_some_and(|references| !references.is_empty());
        }
        let tag_listed = match &**local {
            "value" => self.html_tag(node) == Some(&local_name!("li")),
            "start" | "reversed" => self.html_tag(node) == Some(&local_name!("ol")),
            _ => false,
        };
        tag_listed || references.is_some_and(|references| references.may_name(local))
    }

    /// Whether layout reads the attribute itself. No computed style changes along with it, so the
    /// cascade would find nothing to lay out and drop the damage.
    pub(super) fn attr_changes_boxes(
        &self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) -> bool {
        let local: &str = local;
        if ns != NamespaceId::None {
            return false;
        }
        if matches!(local, "contenteditable" | "lang") {
            return true;
        }
        if matches!(local, "width" | "height") {
            let is_svg_root = self
                .element(node)
                .is_some_and(|el| el.ns().is_svg() && *self.tag_name(el) == local_name!("svg"));
            if is_svg_root {
                return true;
            }
        }
        let Some(el) = self.element(node).filter(|el| el.ns().is_html()) else {
            return false;
        };
        match &**self.tag_name(el) {
            "details" => local == "open",
            "img" => {
                matches!(local, "src" | "srcset" | "sizes")
                    || (matches!(local, "alt" | "title") && self.image_without_picture(node))
            }
            "td" | "th" => matches!(local, "colspan" | "rowspan"),
            "select" => matches!(local, "size" | "multiple"),
            "optgroup" => local == "label",
            "input" => {
                local == "type" || (matches!(local, "alt" | "value") && self.is_button_input(el))
            }
            "object" => matches!(local, "data" | "type"),
            "canvas" => matches!(local, "width" | "height"),
            "legend" => local == "align",
            _ => false,
        }
    }

    /// An element that is not on the page has no boxes to damage. It gets all of them once it is
    /// put in, whatever its attributes are by then.
    pub(super) fn mark_attr_damage(&mut self, node: NodeId, damage: Damage, changes_boxes: bool) {
        if !self.is_in_document(node) {
            self.damage.insert(Damage::TEXT);
            return;
        }
        if changes_boxes {
            self.mark_preserve_damage();
        }
        self.damage.insert(damage);
    }

    /// Whether the attribute only changes what a control shows in the box that it has. Frameworks
    /// set `value` again for each letter, which must not cost the page its boxes.
    pub(super) fn attr_is_shown_text(
        &self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) -> bool {
        let is_placeholder = *local == local_name!("placeholder");
        if ns != NamespaceId::None || !(is_placeholder || *local == local_name!("value")) {
            return false;
        }
        let Some(el) = self.element(node).filter(|el| el.ns().is_html()) else {
            return false;
        };
        match &**self.tag_name(el) {
            "input" => !self.is_button_input(el),
            "textarea" => is_placeholder,
            _ => false,
        }
    }

    /// Whether no style can depend on such an attribute. A restyle would look at all siblings of
    /// the field and of everything around it, and find nothing.
    pub(super) fn attr_is_only_shown(
        &self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) -> bool {
        self.attr_is_shown_text(node, local, ns)
            && !self.attr_affects_generated_content(node, local, ns)
            && !self.styles_read_attr(node, local)
    }

    /// Whether a selector or the last style of `node` reads the attribute. An inline style can do
    /// so with `attr()`, and no sheet tells about that.
    fn styles_read_attr(&self, node: NodeId, local: &LocalName) -> bool {
        let name = style::LocalName::from(&**local);
        let reads = |style: &style::properties::ComputedValues| {
            let names = style.attribute_references.as_ref();
            names.is_some_and(|names| names.contains_key(&name))
        };
        self.has_attribute_selector(local) || self.with_computed_style(node, reads).unwrap_or(true)
    }

    /// Whether an `<input>` is as wide as the label that its attributes give it.
    fn is_button_input(&self, el: &ElementData) -> bool {
        let kind = el.attr(&self.attr_pool, &self.strings, &local_name!("type"));
        kind.is_some_and(|kind| {
            ["button", "image", "reset", "submit"]
                .iter()
                .any(|name| kind.eq_ignore_ascii_case(name))
        })
    }

    /// Whether an attribute only reaches layout through the cascade. A style resolution turns its
    /// change into layout damage when a rule gives it another box.
    pub(super) fn attr_only_reaches_layout_through_style(
        local: &LocalName,
        ns: NamespaceId,
    ) -> bool {
        if ns != NamespaceId::None {
            return false;
        }
        let name: &str = local;
        matches!(name, "class" | "id" | "style" | "role")
            || name.starts_with("data-")
            || name.starts_with("aria-")
    }

    /// Layout reads some attributes itself, such as spans and labels, so a restyle without any
    /// effect does not show that it can be left out. These names only reach it through styles.
    pub(super) fn note_layout_attr_change(
        &mut self,
        node: NodeId,
        local: &LocalName,
        ns: NamespaceId,
    ) {
        if !self.is_in_document(node) {
            return;
        }
        if !Self::attr_only_reaches_layout_through_style(local, ns) {
            self.rare_doc_mut().has_unstyled_change = true;
            self.rare_doc_mut().has_unplaced_change = true;
        }
    }

    /// Whether anything besides styles that layout may read changed since the last layout: text,
    /// children, the state of a control or an attribute.
    pub fn has_unstyled_change(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.has_unstyled_change)
    }

    /// Whether one of these changes is neither a dirty text nor a noted change of a child list.
    /// Then nothing tells layout where it is, and only a pass finds it.
    pub fn has_unplaced_change(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.has_unplaced_change)
    }

    /// Forget the changes that `has_unstyled_change` reports, once a layout has read them.
    pub fn clear_unstyled_change(&mut self) {
        if let Some(rare) = self.rare_doc.as_deref_mut() {
            rare.has_unstyled_change = false;
            rare.has_unplaced_change = false;
        }
    }

    pub(super) fn image_without_picture(&self, node: NodeId) -> bool {
        let Some(el) = self.element(node).filter(|el| el.ns().is_html()) else {
            return false;
        };
        if *self.tag_name(el) != local_name!("img") {
            return false;
        }
        let src = self.attr(node, &local_name!("src"));
        let srcset = self.attr(node, &local_name!("srcset"));
        let src_empty = src.is_some_and(str::is_empty);
        let no_source = src.is_none() && srcset.is_none();
        match el.replaced() {
            Some(ReplacedData::Image(state)) => {
                if state.failed {
                    return true;
                }
                if state.loaded {
                    return false;
                }
                src_empty
            }
            Some(_) => false,
            None => no_source || src_empty,
        }
    }
}
