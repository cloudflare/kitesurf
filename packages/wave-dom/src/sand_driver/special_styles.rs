// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand twins of the special style queries that layout and core ask Stylo for.

use markup5ever::local_name;
use sand::cascade::{declaring_tree, resolve_env, DeclaredTree, ProbedPseudo};
use sand::computed::StyleId;
use sand::dom::{DefaultFontMetrics, NodeId as SandNodeId};
use sand::limits::StyleLimits;
use sand::properties::PropertyId;
use sand::selectors::PseudoElement as SandPseudo;

use crate::flat_tree::flat_parent;
use crate::sand_dom::SandDom;
use crate::{Document, NodeId as WaveNodeId};

impl super::SandStyles {
    /// Resolves `node` with `parent` as its inheritance parent, leaving stored styles alone.
    pub fn style_with_parent(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        parent: StyleId,
        _layout_parent: Option<StyleId>,
    ) -> Option<StyleId> {
        if doc.element(node).is_none() || !doc.is_in_document(node) {
            return None;
        }
        let dom = SandDom::new(doc);
        let env = resolve_env(&dom, &DefaultFontMetrics);
        let limits = StyleLimits::default();
        Some(self.styles.style_with_parent(
            &dom,
            self.sheets.index(),
            SandNodeId(node.index()),
            parent,
            env,
            &limits,
        ))
    }

    /// Whether the size of `node` follows from an unstored pseudo-element part.
    pub fn has_unstored_part(&self, doc: &Document, node: WaveNodeId) -> bool {
        let Some(el) = doc.element(node).filter(|el| el.ns().is_html()) else {
            return false;
        };
        let name = &**doc.tag_name(el);
        if name == "select" {
            let style = self.style_of(node);
            if style == StyleId::INITIAL {
                return false;
            }
            let appearance = self.styles.pool.serialize_property(style, "appearance");
            return matches!(appearance.as_deref(), Some("base" | "base-select"));
        }
        name == "input" && crate::input_type_matches(doc.attr(node, &local_name!("type")), "file")
    }

    /// Stores the `::marker` style of a list item and returns the one before it.
    pub fn replace_marker_style(
        &mut self,
        item: WaveNodeId,
        style: Option<StyleId>,
    ) -> Option<StyleId> {
        let key = (item.index() as u32, SandPseudo::Marker);
        match style {
            Some(style) => self.styles.pseudo_styles.insert(key, style),
            None => self.styles.pseudo_styles.remove(&key),
        }
    }

    /// Resolves `pseudo` of `node` against `parent`, leaving stored styles alone.
    pub fn cascade_pseudo_style(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        pseudo: SandPseudo,
        parent: StyleId,
    ) -> Option<StyleId> {
        if doc.element(node).is_none() || !doc.is_in_document(node) {
            return None;
        }
        let dom = SandDom::new(doc);
        let env = resolve_env(&dom, &DefaultFontMetrics);
        let limits = StyleLimits::default();
        self.styles.pseudo_style_with_parent(
            &dom,
            self.sheets.index(),
            SandNodeId(node.index()),
            pseudo,
            parent,
            env,
            &limits,
        )
    }

    /// Resolves the style of an element inside `display: none` without storing it.
    pub fn resolve_undisplayed_style(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
    ) -> Option<StyleId> {
        if doc.element(node).is_none() || !doc.is_in_document(node) {
            return None;
        }
        let stored = self.style_of(node);
        if stored != StyleId::INITIAL {
            return Some(stored);
        }
        let mut chain = Vec::new();
        let mut parent_style = StyleId::INITIAL;
        let mut current = node;
        while let Some(parent) = flat_parent(doc, current) {
            let style = self.style_of(parent);
            if style != StyleId::INITIAL {
                parent_style = style;
                break;
            }
            chain.push(parent);
            current = parent;
        }
        let dom = SandDom::new(doc);
        let env = resolve_env(&dom, &DefaultFontMetrics);
        let limits = StyleLimits::default();
        let index = self.sheets.index();
        for &ancestor in chain.iter().rev() {
            parent_style = self.styles.style_with_parent(
                &dom,
                index,
                SandNodeId(ancestor.index()),
                parent_style,
                env,
                &limits,
            );
        }
        let style = self.styles.style_with_parent(
            &dom,
            index,
            SandNodeId(node.index()),
            parent_style,
            env,
            &limits,
        );
        Some(style)
    }

    /// The `::selection` style of `node`, and whether rules set its background or colour.
    pub fn highlight_style(&mut self, doc: &Document, node: WaveNodeId) -> Option<ProbedPseudo> {
        if doc.element(node).is_none() || !doc.is_in_document(node) {
            return None;
        }
        let dom = SandDom::new(doc);
        let env = resolve_env(&dom, &DefaultFontMetrics);
        let limits = StyleLimits::default();
        self.styles.probe_pseudo(
            &dom,
            self.sheets.index(),
            SandNodeId(node.index()),
            SandPseudo::Selection,
            env,
            &limits,
        )
    }

    /// The tree whose rules declare `property` for `node`, or `None` when it inherits.
    pub fn declaring_tree(
        &mut self,
        doc: &Document,
        node: WaveNodeId,
        pseudo: Option<SandPseudo>,
        property: PropertyId,
    ) -> DeclaredTree {
        let dom = SandDom::new(doc);
        let env = resolve_env(&dom, &DefaultFontMetrics);
        let limits = StyleLimits::default();
        declaring_tree(
            &dom,
            self.sheets.index(),
            SandNodeId(node.index()),
            pseudo,
            property,
            env,
            &limits,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sand_driver::SandStyles;

    fn both(html: &str) -> (Document, Document, SandStyles) {
        let mut doc_s = Document::from_html(html);
        let doc_n = Document::from_html(html);
        doc_s.resolve_styles();
        let mut sand = SandStyles::new(&doc_n);
        sand.resolve(&doc_n, 0.0);
        (doc_s, doc_n, sand)
    }

    fn stylo_cv_prop(cv: &style::properties::ComputedValues, property: &str) -> Option<String> {
        use style::properties::{PropertyDeclarationId, PropertyId};
        let Ok(PropertyId::NonCustom(id)) = PropertyId::parse_unchecked_for_testing(property)
        else {
            return None;
        };
        let longhand = id.unaliased().as_longhand()?;
        Some(cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand)))
    }

    fn stylo_prop(doc: &Document, node: WaveNodeId, property: &str) -> Option<String> {
        let cv = doc.computed_style(node)?;
        stylo_cv_prop(&cv, property)
    }

    fn sand_prop(sand: &SandStyles, style: StyleId, property: &str) -> Option<String> {
        sand.styles.pool.serialize_property(style, property)
    }

    #[test]
    fn highlight_style_matches_stylo() {
        let html = "<style>::selection{background-color:red}#a::selection{color:blue}</style>\
            <div id=a>x</div><div id=b>y</div>";
        let (doc_s, doc_n, mut sand) = both(html);
        for id in ["a", "b"] {
            let s = doc_s.get_element_by_id(id).expect(id);
            let n = doc_n.get_element_by_id(id).expect(id);
            let stylo = doc_s.highlight_style(s).expect("stylo selection");
            let sand_hi = sand.highlight_style(&doc_n, n).expect("sand selection");
            assert_eq!(stylo.sets_background, sand_hi.sets_background, "{id}");
            assert_eq!(stylo.sets_color, sand_hi.sets_color, "{id}");
            assert_eq!(
                stylo_cv_prop(&stylo.style, "color"),
                sand_prop(&sand, sand_hi.style, "color"),
                "{id} color"
            );
        }
    }

    #[test]
    fn style_with_parent_matches_stylo() {
        let html =
            "<style>#c{color:red}</style><div id=p style=\"color:blue\"><span id=c>x</span></div>";
        let (doc_s, doc_n, mut sand) = both(html);
        let p_s = doc_s.get_element_by_id("p").expect("p");
        let c_s = doc_s.get_element_by_id("c").expect("c");
        let p_n = doc_n.get_element_by_id("p").expect("p");
        let c_n = doc_n.get_element_by_id("c").expect("c");
        let parent_s = doc_s.computed_style(p_s).expect("parent style");
        let stylo = doc_s
            .style_with_parent(c_s, &parent_s, None)
            .expect("stylo");
        let parent_n = sand.style_of(p_n);
        let sand_id = sand
            .style_with_parent(&doc_n, c_n, parent_n, None)
            .expect("sand");
        assert_eq!(
            stylo_cv_prop(&stylo, "color"),
            sand_prop(&sand, sand_id, "color")
        );
    }

    #[test]
    fn undisplayed_and_unstored_part_match_stylo() {
        let html = "<style>.hide{display:none}</style><div class=hide><span id=x>a</span></div>\
            <input id=f type=file><div id=d></div>";
        let (doc_s, doc_n, mut sand) = both(html);
        let x_s = doc_s.get_element_by_id("x").expect("x");
        let x_n = doc_n.get_element_by_id("x").expect("x");
        let stylo = doc_s
            .resolve_undisplayed_style(x_s)
            .expect("stylo undisplayed");
        let sand_id = sand
            .resolve_undisplayed_style(&doc_n, x_n)
            .expect("sand undisplayed");
        assert_eq!(
            stylo_cv_prop(&stylo, "color"),
            sand_prop(&sand, sand_id, "color")
        );
        for id in ["f", "d"] {
            let s = doc_s.get_element_by_id(id).expect(id);
            let n = doc_n.get_element_by_id(id).expect(id);
            assert_eq!(
                doc_s.has_unstored_part(s),
                sand.has_unstored_part(&doc_n, n),
                "{id}"
            );
        }
    }
}
