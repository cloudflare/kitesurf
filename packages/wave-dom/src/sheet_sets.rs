// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style sheets with a title form sets, of which a page uses one. An HTTP `Default-Style` header
//! or `<meta http-equiv="default-style">` pragma picks the preferred set; otherwise the first set
//! with a non-alternate sheet wins, and alternate sheets wait for a script or the user.

use markup5ever::local_name;
use style::stylesheets::DocumentStyleSheet;

use crate::{Document, NodeId};

/// What gives the preferred set its name. An alternate sheet never does, nor does a link that is
/// disabled, as it has no sheet.
const NAMES_A_SET: &str =
    "style[title], link[title][href][rel~=stylesheet i]:not([rel~=alternate i], [disabled])";

impl Document {
    /// Whether a new sheet of `node` waits for a script to enable it.
    /// https://drafts.csswg.org/cssom/#add-a-css-style-sheet
    pub fn starts_disabled(&mut self, node: NodeId) -> bool {
        let has_title = self.sheet_title(node).is_some();
        if !has_title && !self.is_alternate_link(node) {
            return false;
        }
        // Titles mean nothing in a shadow tree, and a script that enabled a link wants its sheet
        // whatever its set is.
        if self.containing_shadow_root_for(node).is_some() || self.is_enabled_link(node) {
            return false;
        }
        if !has_title {
            return true;
        }
        let Some(title) = self.sheet_title(node).map(str::to_owned) else {
            return true;
        };
        self.preferred_sheet_set() != Some(title.as_str())
    }

    /// Note that a link lost its `disabled` attribute. Only that tells a link which a script
    /// enabled from one that nobody touched.
    pub fn note_enabled_link(&mut self, node: NodeId) {
        if self.is_html_tag(node, &local_name!("link")) {
            self.rare_doc_mut().enabled_links.insert(node);
        }
    }

    /// Apply the document's explicit default stylesheet set from `<meta http-equiv=default-style>`
    /// or the HTTP `Default-Style` response header. A non-empty `<meta>` overrides the header.
    pub fn apply_initial_default_style(&mut self, header: Option<&str>) {
        let header = header.filter(|value| !value.is_empty());
        let meta = self.meta_default_style();
        if let Some(name) = meta.as_deref().or(header) {
            self.change_preferred_sheet_set(name);
        }
    }

    /// Apply a `<meta http-equiv="default-style">` pragma when a `<meta>` enters the document.
    /// https://html.spec.whatwg.org/multipage/semantics.html#attr-meta-http-equiv-default-style
    pub fn note_inserted_meta(&mut self, node: NodeId) {
        let Some(name) = self.default_style_meta_content(node).map(str::to_owned) else {
            return;
        };
        self.change_preferred_sheet_set(&name);
    }

    /// Change the preferred stylesheet set name and enable matching titled sheets.
    /// https://drafts.csswg.org/cssom/#change-the-preferred-css-style-sheet-set-name
    pub fn change_preferred_sheet_set(&mut self, name: &str) {
        if name.is_empty() {
            return;
        }
        let rare = self.rare_doc.as_deref();
        if rare.and_then(|rare| rare.preferred_sheet_set.as_deref()) == Some(name) {
            return;
        }
        self.rare_doc_mut().preferred_sheet_set = Some(name.to_owned());
        for (owner, disabled) in self.sheet_set_updates(name) {
            self.set_stylesheet_disabled(owner, disabled);
        }
    }

    fn sheet_set_updates(&self, name: &str) -> Vec<(NodeId, bool)> {
        let mut updates = Vec::new();
        for entry in &self.author_stylesheets {
            let Some(owner) = entry.owner else {
                continue;
            };
            if self.containing_shadow_root_for(owner).is_some() {
                continue;
            }
            let Some(title) = self.sheet_title(owner) else {
                continue;
            };
            let disabled = title != name;
            if entry.disabled != disabled {
                updates.push((owner, disabled));
            }
        }
        updates
    }

    fn is_enabled_link(&self, node: NodeId) -> bool {
        let rare = self.rare_doc.as_deref();
        rare.is_some_and(|rare| rare.enabled_links.contains(&node))
    }

    fn sheet_title(&self, node: NodeId) -> Option<&str> {
        let title = self.attr(node, &local_name!("title"));
        title.filter(|title| !title.is_empty())
    }

    fn is_alternate_link(&self, node: NodeId) -> bool {
        if !self.is_html_tag(node, &local_name!("link")) {
            return false;
        }
        let rel = self.attr(node, &local_name!("rel")).unwrap_or("");
        rel.split_ascii_whitespace()
            .any(|token| token.eq_ignore_ascii_case("alternate"))
    }

    /// The name of the preferred set. An explicit `<meta http-equiv="default-style">` or
    /// `Default-Style` header decides it first; otherwise the first titled sheet does.
    fn preferred_sheet_set(&mut self) -> Option<&str> {
        let rare = self.rare_doc.as_deref();
        if rare.is_none_or(|rare| rare.preferred_sheet_set.is_none()) {
            let preferred = self
                .meta_default_style()
                .or_else(|| self.first_sheet_title());
            self.rare_doc_mut().preferred_sheet_set = preferred;
        }
        self.rare_doc.as_deref()?.preferred_sheet_set.as_deref()
    }

    fn default_style_meta_content(&self, node: NodeId) -> Option<&str> {
        if !self.is_html_tag(node, &local_name!("meta"))
            || self.containing_shadow_root_for(node).is_some()
        {
            return None;
        }
        let equiv = self.attr(node, &local_name!("http-equiv"))?;
        if !equiv.eq_ignore_ascii_case("default-style") {
            return None;
        }
        let content = self.attr(node, &local_name!("content"));
        content.filter(|content| !content.is_empty())
    }

    /// Whether any element is an HTML `<meta http-equiv="default-style">` with content.
    fn has_default_style_meta(&self) -> bool {
        let meta = local_name!("meta");
        let equiv = local_name!("http-equiv");
        let content = local_name!("content");
        let pool = self.attr_pool();
        let strings = self.strings();
        let count = u32::try_from(self.elements.len()).unwrap_or(u32::MAX);
        (0..count).any(|index| {
            self.elements.get(index).is_some_and(|el| {
                *self.tag_name(el) == meta
                    && el.ns().is_html()
                    && el
                        .attr(pool, strings, &equiv)
                        .is_some_and(|value| value.eq_ignore_ascii_case("default-style"))
                    && el
                        .attr(pool, strings, &content)
                        .is_some_and(|value| !value.is_empty())
            })
        })
    }

    /// Whether any element could name a sheet set, checked before the selector query.
    fn has_titled_sheet_element(&self) -> bool {
        let style = local_name!("style");
        let link = local_name!("link");
        let title = local_name!("title");
        let rel = local_name!("rel");
        let pool = self.attr_pool();
        let strings = self.strings();
        let count = u32::try_from(self.elements.len()).unwrap_or(u32::MAX);
        (0..count).any(|index| {
            self.elements.get(index).is_some_and(|el| {
                let titled = el
                    .attr(pool, strings, &title)
                    .is_some_and(|value| !value.is_empty());
                if !titled {
                    return false;
                }
                if *self.tag_name(el) == style {
                    return true;
                }
                *self.tag_name(el) == link
                    && el.attr(pool, strings, &rel).is_some_and(|value| {
                        value
                            .split_ascii_whitespace()
                            .any(|token| token.eq_ignore_ascii_case("stylesheet"))
                    })
            })
        })
    }

    /// Walk light-DOM elements in tree order (skipping `<template>` contents) to find the last
    /// non-empty `<meta http-equiv="default-style" content="...">` pragma.
    fn meta_default_style(&self) -> Option<String> {
        if !self.has_default_style_meta() {
            return None;
        }
        let mut stack = vec![self.root()];
        let mut chosen: Option<&str> = None;
        while let Some(node) = stack.pop() {
            if self.is_html_tag(node, &local_name!("template")) {
                continue;
            }
            if let Some(content) = self.default_style_meta_content(node) {
                chosen = Some(content);
            }
            let mut child = self.last_child(node);
            while let Some(id) = child {
                stack.push(id);
                child = self.prev_sibling(id);
            }
        }
        chosen.map(str::to_owned)
    }

    fn first_sheet_title(&self) -> Option<String> {
        if !self.has_titled_sheet_element() {
            return None;
        }
        let nodes = self.query_selector_all(self.root(), NAMES_A_SET).ok()?;
        let title = nodes.into_iter().find_map(|node| self.sheet_title(node))?;
        Some(title.to_owned())
    }

    /// Enable or disable the sheet that `node` has in a shadow tree. Returns false if it has none.
    /// The document does not list these sheets, so each tree is told that its own changed.
    pub(crate) fn set_shadow_sheet_disabled(&mut self, node: NodeId, disabled: bool) -> bool {
        let Some((payload, sheet)) = self.shadow_sheet(node) else {
            return false;
        };
        if !sheet.0.set_disabled(disabled) {
            return true;
        }
        if let Some(data) = self.shadows.get_mut(payload) {
            data.author_styles_dirty = true;
            data.author_stylesheets.force_dirty();
        }
        self.note_new_rules();
        true
    }

    pub(crate) fn shadow_sheet(&self, node: NodeId) -> Option<(u32, DocumentStyleSheet)> {
        let shadow = self.containing_shadow_root_for(node)?;
        let payload = self.shadow_payload_idx(shadow)?;
        let mut owners = self.shadows.get(payload)?.sheet_owners.iter();
        let (_, sheet) = owners.find(|(owner, _)| *owner == Some(node))?;
        Some((payload, sheet.clone()))
    }
}

#[cfg(test)]
mod tests {
    use markup5ever::LocalName;
    use style::color::AbsoluteColor;

    use crate::{Document, NamespaceId, NodeId, ShadowRootMode};

    fn page(head: &str) -> Document {
        let html = format!("<!doctype html><head>{head}</head><body><p id=t>text</p></body>");
        Document::from_html(&html)
    }

    fn rgb(red: u8, green: u8, blue: u8) -> AbsoluteColor {
        AbsoluteColor::srgb_legacy(red, green, blue, 1.0)
    }

    fn color(doc: &mut Document) -> AbsoluteColor {
        doc.resolve_styles();
        let node = doc.get_element_by_id("t").expect("target paragraph");
        let style = doc.computed_style(node).expect("computed style");
        *style.get_color()
    }

    fn by_id(doc: &Document, id: &str) -> NodeId {
        doc.get_element_by_id(id).expect("element by id")
    }

    fn new_default_style_meta(doc: &mut Document, content: &str) -> NodeId {
        let meta = doc.create_element(LocalName::from("meta"), NamespaceId::Html, None);
        let equiv = LocalName::from("http-equiv");
        assert!(doc.set_attr(meta, equiv, NamespaceId::None, None, "default-style"));
        let attr = LocalName::from("content");
        assert!(doc.set_attr(meta, attr, NamespaceId::None, None, content));
        meta
    }

    #[test]
    fn meta_default_style_selects_preferred_set_and_is_case_sensitive() {
        let mut doc = page(
            "<meta http-equiv='Default-Style' content='Dark'>\
             <style id=a title=light>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=dark>p { color: rgb(0, 0, 255) }</style>\
             <style id=c title=Dark>p { color: rgb(0, 255, 0) }</style>\
             <style id=p>p { font-weight: bold }</style>",
        );
        assert_eq!(color(&mut doc), rgb(0, 255, 0));
        assert_eq!(doc.stylesheet_disabled(by_id(&doc, "a")), Some(true));
        assert_eq!(doc.stylesheet_disabled(by_id(&doc, "b")), Some(true));
        assert_eq!(doc.stylesheet_disabled(by_id(&doc, "c")), Some(false));
        assert_eq!(doc.stylesheet_disabled(by_id(&doc, "p")), Some(false));
    }

    #[test]
    fn last_non_empty_meta_default_style_wins() {
        let mut doc = page(
            "<meta http-equiv='default-style' content='a'>\
             <meta http-equiv='default-style' content='b'>\
             <meta http-equiv='default-style' content=''>\
             <meta http-equiv='default-style'>\
             <style id=a title=a>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=b>p { color: rgb(0, 255, 0) }</style>",
        );
        assert_eq!(color(&mut doc), rgb(0, 255, 0));
        assert_eq!(doc.stylesheet_disabled(by_id(&doc, "a")), Some(true));
        assert_eq!(doc.stylesheet_disabled(by_id(&doc, "b")), Some(false));
    }

    #[test]
    fn template_and_shadow_meta_default_style_are_ignored() {
        let mut doc = page(
            "<template><meta http-equiv='default-style' content='b'></template>\
             <style id=a title=a>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=b>p { color: rgb(0, 255, 0) }</style>",
        );
        assert_eq!(color(&mut doc), rgb(255, 0, 0));

        let host = by_id(&doc, "t");
        let shadow = doc
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let meta = new_default_style_meta(&mut doc, "b");
        assert!(doc.append_child(shadow, meta));
        doc.note_inserted_meta(meta);
        assert_eq!(color(&mut doc), rgb(255, 0, 0));
    }

    #[test]
    fn http_default_style_header_selects_set_and_meta_overrides_header() {
        let mut doc = page(
            "<style id=a title=light>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=dark>p { color: rgb(0, 255, 0) }</style>\
             <link id=alt rel='alternate stylesheet' title=dark href='dark.css'>",
        );
        doc.apply_initial_default_style(Some("dark"));
        assert_eq!(color(&mut doc), rgb(0, 255, 0));
        assert_eq!(doc.stylesheet_disabled(by_id(&doc, "a")), Some(true));
        assert_eq!(doc.stylesheet_disabled(by_id(&doc, "b")), Some(false));
        let alt = by_id(&doc, "alt");
        assert!(!doc.starts_disabled(alt));

        let mut with_meta = page(
            "<meta http-equiv='default-style' content='light'>\
             <style id=a title=light>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=dark>p { color: rgb(0, 255, 0) }</style>",
        );
        with_meta.apply_initial_default_style(Some("dark"));
        assert_eq!(color(&mut with_meta), rgb(255, 0, 0));
        assert_eq!(
            with_meta.stylesheet_disabled(by_id(&with_meta, "a")),
            Some(false)
        );
        assert_eq!(
            with_meta.stylesheet_disabled(by_id(&with_meta, "b")),
            Some(true)
        );
    }

    #[test]
    fn unmatched_default_style_disables_titled_sheets_but_keeps_persistent() {
        let mut doc = page(
            "<style id=p>p { color: rgb(0, 0, 255) }</style>\
             <style id=a title=light>p { color: rgb(255, 0, 0) }</style>",
        );
        doc.apply_initial_default_style(Some("missing"));
        assert_eq!(color(&mut doc), rgb(0, 0, 255));
        assert_eq!(doc.stylesheet_disabled(by_id(&doc, "p")), Some(false));
        assert_eq!(doc.stylesheet_disabled(by_id(&doc, "a")), Some(true));
    }

    #[test]
    fn inserted_meta_switches_set_and_same_name_is_a_noop() {
        let mut doc = page(
            "<style id=a title=a>p { color: rgb(255, 0, 0) }</style>\
             <style id=b title=b>p { color: rgb(0, 255, 0) }</style>",
        );
        assert_eq!(color(&mut doc), rgb(255, 0, 0));

        let head = doc
            .query_selector_all(doc.root(), "head")
            .expect("head query")[0];
        let meta = new_default_style_meta(&mut doc, "b");
        assert!(doc.append_child(head, meta));
        doc.note_inserted_meta(meta);
        assert_eq!(color(&mut doc), rgb(0, 255, 0));

        let sheet_b = by_id(&doc, "b");
        assert!(doc.set_stylesheet_disabled(sheet_b, true));
        let same = new_default_style_meta(&mut doc, "b");
        assert!(doc.append_child(head, same));
        doc.note_inserted_meta(same);
        assert_eq!(doc.stylesheet_disabled(sheet_b), Some(true));
    }
}
