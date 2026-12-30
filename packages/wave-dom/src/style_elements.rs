//! `<style>` element settling, deferred media sheets and owned sheet parsing.
use crate::attr_references;
use crate::css_compat;
use crate::linked_rules;
use crate::names::TAG_STYLE;
use crate::selector_features::SelectorFeatures;
use crate::sheets::sheet_has_page_wide_rules;
use crate::{
    AllowImportRules, Arc, AuthorSheetEntry, Damage, Document, DocumentStyleSheet,
    InlineStyleCache, KnownRules, NodeId, NodeKind, Origin, PreparsedStylesheet, Rc, RefCell,
    ServoArc, ShadowSheetEntry, SheetConditions, Stylesheet, TextSpan, Url,
};
use std::borrow::Cow;
use std::sync::atomic::AtomicBool;
use markup5ever::local_name;

impl Document {
    /// Share a parsed inline `<style>` cache with the documents that parse the same HTML.
    pub(crate) fn set_inline_style_cache(&mut self, cache: Rc<RefCell<InlineStyleCache>>) {
        self.rare_doc_mut().inline_style_cache = Some(cache);
    }

    pub(super) fn inline_style_cache(&self) -> Option<Rc<RefCell<InlineStyleCache>>> {
        self.rare_doc.as_ref()?.inline_style_cache.clone()
    }

    /// Forget the cached inline `<style>` sheets, before one of them changes in place.
    pub(super) fn clear_inline_style_cache(&self) {
        if let Some(cache) = self.inline_style_cache() {
            cache.borrow_mut().sheets.clear();
        }
    }

    /// Parse an inline `<style>` sheet through the shared cache when the document has one.
    fn cached_inline_stylesheet(
        &self,
        css: &str,
        media: Option<&str>,
        base: Option<&Url>,
    ) -> Option<PreparsedStylesheet> {
        let cache = self.inline_style_cache()?;
        let base_url = base.unwrap_or_else(|| self.base_url());
        let key = InlineStyleCache::key(css, media, base_url);
        if let Some(mut sheet) = cache.borrow().get(&key, self.quirks_mode) {
            // A hit gets its own sheet, so that disabling or editing one `<style>` leaves the
            // other alone.
            sheet.sheet = ServoArc::new(Stylesheet::clone(&sheet.sheet));
            return Some(sheet);
        }
        let sheet =
            Self::preparse_external_stylesheet(css, Some(base_url), media, self.quirks_mode);
        cache.borrow_mut().insert(key, sheet.clone());
        Some(sheet)
    }

    /// Parse a closed `<style>` element now when the document shares a stream cache, so that the
    /// end of the stream does not parse its CSS again.
    pub(crate) fn settle_streamed_style(&mut self, node: NodeId) {
        if self.inline_style_cache().is_none() || self.collect_element_text(node).is_empty() {
            return;
        }
        self.settle_style_elements();
    }

    /// Note that the text, media, type or place of a `<style>` element changed. Its sheet waits for
    /// the next reader: scripts write thousands of rules, one by one, between two reads.
    pub fn update_style_element(&mut self, node: NodeId) {
        if !is_style_element(self, node) {
            return;
        }
        self.bump_style_text_epoch();
        self.note_sand_sheets_changed();
        if !self.style_element_applies(node) {
            self.remove_stylesheet_for_node(node);
            return;
        }
        self.queue_sheet(node);
    }

    pub(super) fn queue_sheet(&mut self, node: NodeId) {
        let pending = &mut self.rare_doc_mut().pending_style_elements;
        if !pending.contains(&node) {
            pending.push(node);
        }
        self.damage.insert(Damage::STYLE);
    }

    /// Parse the sheets of the `<style>` elements and links that changed. Every reader of the sheet
    /// lists goes through this first, and so does every change to what a parse depends on.
    pub fn settle_style_elements(&mut self) {
        if !self.has_pending_style_elements() {
            return;
        }
        // Taken from the end one at a time, so that a panic in a parse loses only that sheet. The
        // reversal keeps the order of the changes, in which a sheet mostly goes last in its list.
        self.rare_doc_mut().pending_style_elements.reverse();
        while let Some(node) = self.rare_doc_mut().pending_style_elements.pop() {
            if self.linked_sheet(node).is_some() || self.style_element_applies(node) {
                if self.style_media_is_deferred(node) {
                    self.defer_media_style_element(node);
                } else {
                    self.forget_deferred_style(node);
                    self.parse_owned_sheet(node, false);
                }
            }
        }
    }

    /// Whether a `<style>` has a static media type that cannot match the current device.
    fn style_media_is_deferred(&self, node: NodeId) -> bool {
        self.is_style_element(node)
            && self.linked_sheet(node).is_none()
            && self.containing_shadow_root_for(node).is_none()
            && self.media_attr_excludes_current_media(self.attr(node, &local_name!("media")))
    }

    /// Whether every media query of a static `media` attribute is a known media type that fails.
    fn media_attr_excludes_current_media(&self, media: Option<&str>) -> bool {
        let Some(media) = media else {
            return false;
        };
        let print = self.is_print_media();
        let mut any = false;
        for query in media.split(',') {
            let mut words = query.split_ascii_whitespace();
            let Some(first) = words.next() else {
                return false;
            };
            let (negated, kind) = if first.eq_ignore_ascii_case("not") {
                let Some(kind) = words.next() else {
                    return false;
                };
                (true, kind)
            } else if first.eq_ignore_ascii_case("only") {
                let Some(kind) = words.next() else {
                    return false;
                };
                (false, kind)
            } else {
                (false, first)
            };
            if words.next().is_some() {
                return false;
            }
            let matches = if kind.eq_ignore_ascii_case("all") {
                true
            } else if kind.eq_ignore_ascii_case("print") {
                print
            } else if kind.eq_ignore_ascii_case("screen") {
                !print
            } else if kind.eq_ignore_ascii_case("speech") {
                false
            } else {
                return false;
            };
            if matches != negated {
                return false;
            }
            any = true;
        }
        any
    }

    /// Give a deferred `<style>` an empty sheet at its place, keeping its media and state.
    fn defer_media_style_element(&mut self, node: NodeId) {
        let media = self.attr(node, &local_name!("media")).map(str::to_owned);
        let disabled = self.starts_disabled(node);
        let sheet = self.placeholder_media_sheet(media.as_deref(), disabled);
        self.remove_parsed_stylesheet(node);
        let key = self.alloc_sheet_key();
        let entry = AuthorSheetEntry {
            key,
            sheet,
            css: Arc::from(""),
            base_url: None,
            owner: Some(node),
            media,
            conditions: SheetConditions::default(),
            import_parent: None,
            import_order: 0,
            disabled,
            has_has_selector: false,
            has_sibling_selector: false,
            rule_texts: None,
            load: 0,
        };
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        self.insert_parsed_stylesheet(node, entry, insert_at);
        let deferred = &mut self.rare_doc_mut().deferred_media_style_elements;
        if !deferred.contains(&node) {
            deferred.push(node);
        }
        self.restyle_for_sheet(false, false);
    }

    fn placeholder_media_sheet(&self, media: Option<&str>, disabled: bool) -> ServoArc<Stylesheet> {
        let contents = style::stylesheets::StylesheetContents::from_str(
            "",
            self.url_extra_data.clone(),
            Origin::Author,
            &self.shared_lock,
            None,
            None,
            self.quirks_mode,
            AllowImportRules::No,
            None,
        );
        ServoArc::new(Stylesheet {
            contents: self.shared_lock.wrap(contents),
            shared_lock: self.shared_lock.clone(),
            media: self.parse_media_list(media),
            disabled: AtomicBool::new(disabled),
        })
    }

    /// Parse the deferred `<style>` sheets that the new media type now lets match.
    pub(super) fn reparse_deferred_media_styles(&mut self) {
        let deferred = std::mem::take(&mut self.rare_doc_mut().deferred_media_style_elements);
        for node in deferred {
            if self.is_style_pending(node) {
                self.rare_doc_mut().deferred_media_style_elements.push(node);
                continue;
            }
            let excludes =
                self.media_attr_excludes_current_media(self.attr(node, &local_name!("media")));
            if excludes {
                self.rare_doc_mut().deferred_media_style_elements.push(node);
            } else if self.is_style_element(node) && self.style_element_applies(node) {
                self.parse_owned_sheet(node, true);
            }
        }
    }

    pub(super) fn forget_deferred_style(&mut self, node: NodeId) -> bool {
        let Some(rare) = self.rare_doc.as_mut() else {
            return false;
        };
        let deferred = &mut rare.deferred_media_style_elements;
        let Some(index) = deferred.iter().position(|&id| id == node) else {
            return false;
        };
        deferred.remove(index);
        true
    }

    pub(super) fn has_pending_style_elements(&self) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| !rare.pending_style_elements.is_empty())
    }

    pub(super) fn is_style_pending(&self, node: NodeId) -> bool {
        self.rare_doc
            .as_deref()
            .is_some_and(|rare| rare.pending_style_elements.contains(&node))
    }

    pub(super) fn forget_pending_style(&mut self, node: NodeId) -> bool {
        let Some(rare) = self.rare_doc.as_mut() else {
            return false;
        };
        let pending = &mut rare.pending_style_elements;
        let index = pending.iter().position(|&id| id == node);
        index.map(|index| pending.remove(index)).is_some()
    }

    fn style_element_applies(&self, node: NodeId) -> bool {
        let is_css = self.attr(node, &local_name!("type")).is_none_or(|value| {
            let value = value.trim();
            value.is_empty() || value.eq_ignore_ascii_case("text/css")
        });
        is_css
            && (self.containing_shadow_root_for(node).is_some() || self.is_connected_to_root(node))
    }

    pub(super) fn note_rules(&mut self, page_wide: bool) {
        if page_wide {
            self.damage
                .insert(Damage::STYLE | Damage::CONSTRUCT_BOX | Damage::PAINT);
            self.bump_style_epoch();
        } else {
            self.damage.insert(Damage::STYLE);
            self.bump_style_epoch_ordinary();
        }
    }

    /// All that changed rules of a shadow tree need. The next style resolution finds the tree by
    /// itself, and restyles only what they can match.
    pub(crate) fn note_new_rules(&mut self) {
        let page_wide = self.any_sheet_has_page_wide_rules();
        self.note_rules(page_wide);
    }

    pub(super) fn restyle_for_rules(&mut self, is_local: bool) {
        self.restyle_for_sheet(is_local, false);
    }

    pub(super) fn restyle_for_sheet(&mut self, is_local: bool, page_wide: bool) {
        if is_local && !page_wide {
            self.damage.insert(Damage::STYLE);
        } else {
            self.full_restyle_needed = true;
            self.note_rules(page_wide);
        }
    }

    fn parse_owned_sheet(&mut self, node: NodeId, keep_disabled: bool) {
        let starts_disabled = if keep_disabled {
            self.author_stylesheets
                .iter()
                .find(|entry| entry.owner == Some(node) && entry.import_parent.is_none())
                .is_some_and(|entry| entry.disabled)
        } else {
            self.linked_sheet(node).is_none() && self.starts_disabled(node)
        };
        self.buffer_style_text(node);
        let source = self.sheet_source(node);
        if let Some(change) = self.rule_change(node, &source) {
            drop(source);
            self.apply_rule_change(change);
            self.trim_style_text(node);
            self.note_sand_sheets_changed();
            return;
        }
        let linked_rules::SheetSource { css, media, base } = source;
        let original_css: Arc<str> = Arc::from(&*css);
        // An edit leaves a linked sheet what it was: disabled or not, and in the document's list
        // even if the link is in a shadow tree.
        let linked = self.linked_sheet(node);
        let linked = linked.map(|entry| (entry.load, entry.disabled));
        let (load, is_disabled) = linked.unwrap_or((0, starts_disabled));
        let shadow = match load {
            0 => self.containing_shadow_root_for(node),
            _ => None,
        };
        let inline = (load == 0)
            .then(|| self.cached_inline_stylesheet(&css, media.as_deref(), base.as_ref()))
            .flatten();
        let (sheet, references, hashed_rules, buffered, css) = match inline {
            Some(preparsed) => {
                let sheet = preparsed.sheet.clone();
                self.share_media_lists(&sheet);
                drop(css);
                (
                    sheet,
                    preparsed.references.clone(),
                    preparsed.rule_texts,
                    None,
                    Cow::Borrowed(""),
                )
            }
            None => match css {
                Cow::Borrowed(text) if text.len() >= 256 => {
                    let (sheet, references, source, range) =
                        self.parse_buffered_sheet(node, media.as_deref(), base.as_ref());
                    (
                        sheet,
                        references,
                        None,
                        Some((source, range)),
                        Cow::Borrowed(""),
                    )
                }
                css => {
                    let (sheet, references) =
                        self.build_stylesheet(&css, media.as_deref(), base.as_ref());
                    (sheet, references, None, None, css)
                }
            },
        };
        sheet.set_disabled(is_disabled);
        let features = self.selector_features(&sheet);
        let is_page_text = self.full_restyle_needed && load == 0;
        let rule_texts = if shadow.is_none() && is_page_text {
            Some(KnownRules::Written(self.style_text_spans(node)))
        } else {
            let sheet_text = match &buffered {
                Some((source, range)) => &source[range.clone()],
                None => css.as_ref(),
            };
            hashed_rules.or_else(|| KnownRules::hashed(sheet_text, &sheet))
        };
        let css_text: Arc<str> = match &buffered {
            Some((source, range)) => Arc::from(&source[range.clone()]),
            None => original_css,
        };
        drop(css);
        // The sheet reads these spans later, so an edit of the text must not change them.
        if let Some(KnownRules::Written(spans)) = &rule_texts {
            for &span in spans {
                self.text_buf.mark_shared(span);
            }
        }
        self.note_end_reach(features);
        self.note_attr_references(references);
        self.trim_style_text(node);
        if let Some(shadow) = shadow {
            let old_page_wide = self
                .shadow_sheet(node)
                .is_some_and(|(_, sheet)| sheet_has_page_wide_rules(&sheet.0));
            let replaced = self.remove_shadow_sheet_for_node(shadow, node);
            let page_wide = old_page_wide || sheet_has_page_wide_rules(&sheet);
            let key = self.alloc_sheet_key();
            let entry = AuthorSheetEntry {
                key,
                sheet: sheet.clone(),
                css: css_text.clone(),
                base_url: base.clone(),
                owner: Some(node),
                media: None,
                conditions: SheetConditions::default(),
                import_parent: None,
                import_order: 0,
                disabled: is_disabled,
                has_has_selector: features.has_relative,
                has_sibling_selector: features.has_sibling,
                rule_texts,
                load,
            };
            let is_local =
                !is_disabled && !replaced && media.is_none() && self.is_local_sheet(&entry);
            if self.insert_shadow_sheet_for_style(
                shadow,
                node,
                sheet,
                features,
                css_text,
                media.as_deref(),
            ) {
                self.set_element_has_stylesheet(node, true);
            }
            self.restyle_for_sheet(is_local, page_wide);
            return;
        }
        let old_key = self
            .author_stylesheets
            .iter()
            .find(|entry| entry.owner == Some(node) && entry.import_parent.is_none())
            .map(|entry| entry.key);
        self.remove_parsed_stylesheet_keeping_imports(node);
        let page_wide = sheet_has_page_wide_rules(&sheet);
        let key = old_key.unwrap_or_else(|| self.alloc_sheet_key());
        let entry = AuthorSheetEntry {
            key,
            sheet,
            css: css_text,
            base_url: base.clone(),
            owner: Some(node),
            media,
            conditions: SheetConditions::default(),
            import_parent: None,
            import_order: 0,
            disabled: is_disabled,
            has_has_selector: features.has_relative,
            has_sibling_selector: features.has_sibling,
            rule_texts,
            load,
        };
        let is_local = !is_disabled && entry.media.is_none() && self.is_local_sheet(&entry);
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        self.insert_parsed_stylesheet(node, entry, insert_at);
        self.restyle_for_sheet(is_local, page_wide);
    }

    // collect_element_text borrows only a single text child, buffered before parsing.
    fn parse_buffered_sheet(
        &mut self,
        node: NodeId,
        media: Option<&str>,
        base: Option<&Url>,
    ) -> (
        ServoArc<Stylesheet>,
        attr_references::AttrReferences,
        Arc<str>,
        std::ops::Range<usize>,
    ) {
        let [span] = self.style_text_spans(node)[..] else {
            unreachable!("borrowed sheet text has one span")
        };
        let css = self.text_buf.get(span);
        let scan = css_compat::SheetScan::of(css);
        let rewritten = css_compat::rewrite_legacy_widget_pseudo_rules(css, &scan.thumb_at);
        let (source, range) = self.text_buf.sheet_source(span, rewritten);
        let sheet = self.parse_sheet_source(source.clone(), range.clone(), media, base);
        (sheet, scan.attr_references, source, range)
    }

    /// Give back the space that the text of a `<style>` keeps for more rules. Each append may have
    /// doubled it, and the parse that just ran cost more than this copy.
    fn trim_style_text(&mut self, node: NodeId) {
        for span in self.style_text_spans(node) {
            self.text_buf.trim(span);
        }
    }

    /// Move short inline text children of a `<style>` into the text buffer before its sheet is
    /// built, because the rule hash needs their spans.
    fn buffer_style_text(&mut self, node: NodeId) {
        let mut child = self.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            child = self.links(id).and_then(|links| links.next_sibling);
            let Some(links) = self.links(id).cloned() else {
                continue;
            };
            if links.kind != NodeKind::Text || !links.is_inline_text() {
                continue;
            }
            let text = links.inline_text().unwrap_or("").to_owned();
            let span = self.text_buf.push(&text);
            if let Some(slot) = self.links_mut(id) {
                slot.set_text_span(span);
            }
        }
    }

    /// Where the text of a `<style>` is, in the pieces that `collect_element_text` joins. A later
    /// change of the sheet needs the old text, and a copy would double what the sheet takes.
    fn style_text_spans(&self, node: NodeId) -> Vec<TextSpan> {
        let mut spans = Vec::new();
        let mut child = self.links(node).and_then(|links| links.first_child());
        while let Some(id) = child {
            child = self.links(id).and_then(|links| links.next_sibling);
            let Some(links) = self.links(id) else {
                continue;
            };
            if links.kind != NodeKind::Text {
                continue;
            }
            if let Some(span) = links.text_span() {
                spans.push(span);
            }
        }
        spans
    }

    pub(super) fn insert_shadow_sheet_for_style(
        &mut self,
        shadow: NodeId,
        node: NodeId,
        arc: ServoArc<Stylesheet>,
        features: SelectorFeatures,
        css: Arc<str>,
        media: Option<&str>,
    ) -> bool {
        let Some(payload) = self.shadow_payload_idx(shadow) else {
            return false;
        };
        let sheet = DocumentStyleSheet(arc);
        let len = self
            .shadows
            .get(payload)
            .map_or(0, |data| data.sheet_owners.len());
        let insert_at = self.sheet_insert_index(node, len, |index| {
            self.shadows
                .get(payload)
                .and_then(|data| data.sheet_owners.get(index))
                .and_then(|(owner, _)| *owner)
        });
        let before = self
            .shadows
            .get(payload)
            .and_then(|data| data.sheet_owners.get(insert_at))
            .map(|(_, sheet)| sheet.clone());
        let guard = self.shared_lock.read();
        let Some(data) = self.shadows.get_mut(payload) else {
            return false;
        };
        match before {
            Some(before) => {
                data.author_stylesheets
                    .insert_stylesheet_before(sheet.clone(), before, &guard)
            }
            None => data
                .author_stylesheets
                .append_stylesheet(sheet.clone(), &guard),
        }
        data.sheet_owners.insert(insert_at, (Some(node), sheet));
        data.author_styles_dirty = true;
        drop(guard);
        let key = self.alloc_sheet_key();
        let list = self.shadow_sheet_entries.entry(shadow).or_default();
        let at = insert_at.min(list.len());
        list.insert(
            at,
            ShadowSheetEntry {
                key,
                css,
                media: media.map(str::to_owned),
                conditions: SheetConditions::default(),
                import_parent: None,
                import_order: 0,
            },
        );
        self.note_sand_sheets_changed();
        self.note_shadow_features(shadow, Some(node), features);
        true
    }

    pub(super) fn remove_all_stylesheets_in_subtree(&mut self, root: NodeId) {
        let has_children = self
            .links(root)
            .and_then(|links| links.first_child())
            .is_some();
        let has_shadow = self.element(root).and_then(|el| el.shadow_root()).is_some();
        if !has_children && !has_shadow && !self.owns_stylesheet(root) {
            return;
        }
        let mut owners = Vec::new();
        self.any_stylesheet_owner(|owner| {
            if self.is_descendant_of(owner, root, true) && !owners.contains(&owner) {
                owners.push(owner);
            }
            false
        });
        for owner in owners {
            self.remove_stylesheet_for_node(owner);
        }
    }

    pub(super) fn update_style_elements_in_subtree(&mut self, root: NodeId) {
        if self.rare_doc.as_ref().map_or(0, |rare| rare.style_elements) == 0 {
            return;
        }
        if !is_style_element(self, root)
            && self
                .links(root)
                .and_then(|links| links.first_child())
                .is_none()
        {
            return;
        }
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if is_style_element(self, id) {
                self.update_style_element(id);
            }
            self.push_children(id, &mut stack);
        }
    }
}
pub(super) fn is_style_element(doc: &Document, node: NodeId) -> bool {
    doc.element(node)
        .is_some_and(|el| el.ns().is_html() && doc.attr_pool.names.has(el.name, TAG_STYLE))
}
