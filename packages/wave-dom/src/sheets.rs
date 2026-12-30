//! Author, shadow and linked stylesheets: parsing, insertion, queries and removal.
use crate::Document;
use crate::attr_references;
use crate::css_compat;
use crate::element::EL_HAS_STYLESHEET;
use crate::{
    AllowImportRules, Arc, AuthorSheetEntry, Damage, DocumentStyleSheet, KnownRules, Locked,
    MAX_SHARED_MEDIA_LISTS, MediaList, NaturalSize, NodeId, NodeKind, Origin, PreparsedStylesheet,
    QuirksMode, ServoArc, ShadowSheetEntry, SharedRwLock, SheetArrival, SheetConditions,
    Stylesheet, Url, UrlExtraData, cached_ua_sheets,
};
use crate::sand_dom::SandDom;
use crate::sand_sheets::{SheetSpec, SheetTree};
use cssparser::Parser as CssParser;
use std::borrow::Cow;
use std::sync::atomic::AtomicBool;
use style::parser::ParserContext;
use style::shared_lock::SharedRwLockReadGuard;
use style::stylesheets::{CounterStyleRule, CssRule, CssRules, FontFaceRule, MediaRule, Namespaces};
use style::stylist::LayerOrderedMap;
use style::substitution::AttrTaint;
use style_traits::{CssWriter, ParsingMode};

#[cfg(test)]
use crate::SHEET_PARSES;

pub(super) fn has_page_wide_rules(rules: &[CssRule], guard: &SharedRwLockReadGuard) -> bool {
    rules.iter().any(|rule| match rule {
        CssRule::CounterStyle(_) | CssRule::FontFace(_) | CssRule::Property(_) => true,
        _ => has_page_wide_rules(rule.children(guard), guard),
    })
}

pub(super) fn sheet_has_page_wide_rules(sheet: &Stylesheet) -> bool {
    let guard = sheet.shared_lock.read();
    has_page_wide_rules(sheet.contents.read_with(&guard).rules(&guard), &guard)
}

fn remove_shadow_sheet_text(list: Option<&mut Vec<ShadowSheetEntry>>, at: usize) {
    let Some(list) = list else { return };
    if at < list.len() {
        list.remove(at);
    }
}

impl Document {
    /// Insert a sheet into Sand at `at` in its tree, keeping the cascade order.
    pub(super) fn sand_insert_sheet(&self, at: usize, spec: SheetSpec<'_>) {
        let dom = SandDom::new(self);
        let mut sheets = self.sheets_mut();
        sheets.set_quirks(self.is_quirks_mode());
        sheets.insert_sheet(at, spec, &dom);
    }

    /// Append a sheet to Sand in its tree.
    pub(super) fn sand_add_sheet(&self, spec: SheetSpec<'_>) {
        let dom = SandDom::new(self);
        let mut sheets = self.sheets_mut();
        sheets.set_quirks(self.is_quirks_mode());
        sheets.add_sheet(spec, &dom);
    }

    /// Parse an author stylesheet for a link before a document attaches it.
    pub fn preparse_external_stylesheet(
        css: &str,
        base_url: Option<&Url>,
        media: Option<&str>,
        quirks: QuirksMode,
    ) -> PreparsedStylesheet {
        let sheets = cached_ua_sheets();
        let url_extra_data = match base_url {
            Some(url) => UrlExtraData::from(url.clone()),
            None => UrlExtraData::from(Url::parse("about:blank").expect("static URL must parse")),
        };
        let scan = css_compat::SheetScan::of(css);
        let rewritten = css_compat::rewrite_legacy_widget_pseudo_rules(css, &scan.thumb_at);
        let css_text = rewritten.as_deref().unwrap_or(css);
        let css: Arc<str> = Arc::from(css_text);
        let sheet = feed_stylo_sheet(
            css.clone(),
            0..css_text.len(),
            url_extra_data,
            media,
            &sheets.lock,
            quirks,
        );
        let rule_texts = KnownRules::hashed(css.as_ref(), &sheet);
        PreparsedStylesheet {
            sheet,
            css,
            quirks,
            media: media.map(str::to_owned),
            references: scan.attr_references,
            rule_texts,
        }
    }

    pub(super) fn parse_media_list(&self, media: Option<&str>) -> ServoArc<Locked<MediaList>> {
        parse_media_list_for(
            media,
            &self.url_extra_data,
            self.quirks_mode,
            &self.shared_lock,
        )
    }

    /// Whether a `media` attribute, or a condition of a `sizes` attribute, matches the page.
    pub fn media_matches(&self, media: Option<&str>) -> bool {
        let Some(text) = crate::sand_sheets::at_rules::parse_media_list_for(media) else {
            return true;
        };
        let env = crate::sand_media::make_media_data(
            self.viewport(),
            self.quirks_mode,
            self.is_print_media(),
            self.is_dark_color_scheme(),
            self.media_features(),
        );
        sand::conditional::eval_media_query_list(&text, &env, &sand::limits::StyleLimits::default())
    }

    /// The one feed of an attached sheet's CSS to Stylo while Stylo still computes styles.
    /// Every Stylo `Stylesheet` for a DOM sheet is built here, so the feed cuts in one place.
    pub(super) fn feed_stylo_sheet_with_media(
        &self,
        contents: ServoArc<style::stylesheets::StylesheetContents>,
        media: Option<&str>,
        disabled: bool,
    ) -> ServoArc<Stylesheet> {
        ServoArc::new(Stylesheet {
            contents: self.shared_lock.wrap(contents),
            shared_lock: self.shared_lock.clone(),
            media: self.parse_media_list(media),
            disabled: AtomicBool::new(disabled),
        })
    }

    /// Feed Stylo an empty sheet for a deferred `<style>`.
    pub(super) fn feed_stylo_empty_sheet(
        &self,
        media: Option<&str>,
        disabled: bool,
    ) -> ServoArc<Stylesheet> {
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
        self.feed_stylo_sheet_with_media(contents, media, disabled)
    }

    pub(super) fn sheet_url_data(&self, base_url: Option<&Url>) -> UrlExtraData {
        match base_url {
            Some(url) => UrlExtraData::from(url.clone()),
            None => self.url_extra_data.clone(),
        }
    }

    pub(super) fn build_stylesheet(
        &self,
        css: &str,
        media: Option<&str>,
        base_url: Option<&Url>,
    ) -> (ServoArc<Stylesheet>, attr_references::AttrReferences) {
        let scan = css_compat::SheetScan::of(css);
        let rewritten = css_compat::rewrite_legacy_widget_pseudo_rules(css, &scan.thumb_at);
        let css = rewritten.as_deref().unwrap_or(css);
        let sheet = self.parse_sheet_source(Arc::from(css), 0..css.len(), media, base_url);
        (sheet, scan.attr_references)
    }

    pub(super) fn parse_sheet_source(
        &self,
        source: Arc<str>,
        range: std::ops::Range<usize>,
        media: Option<&str>,
        base_url: Option<&Url>,
    ) -> ServoArc<Stylesheet> {
        let sheet = feed_stylo_sheet(
            source,
            range,
            self.sheet_url_data(base_url),
            media,
            &self.shared_lock,
            self.quirks_mode,
        );
        self.share_media_lists(&sheet);
        sheet
    }

    /// Replace the media list of every `@media` rule in `sheet` with the page's list for the
    /// same text, so equal texts keep one list. Lists are never written in place.
    pub(super) fn share_media_lists(&self, sheet: &Stylesheet) {
        let guard = self.shared_lock.read();
        let rules = sheet.contents.read_with(&guard).rules.clone();
        drop(guard);
        self.share_media_lists_in(&rules);
    }

    fn share_media_lists_in(&self, rules: &ServoArc<Locked<CssRules>>) {
        let guard = self.shared_lock.read();
        let mut found = Vec::new();
        let mut children = Vec::new();
        let mut text = String::new();
        {
            let contents = rules.read_with(&guard);
            for (index, rule) in contents.0.iter().enumerate() {
                if let CssRule::Media(media) = rule {
                    text.clear();
                    let _ = media
                        .media_queries
                        .read_with(&guard)
                        .to_css(&mut CssWriter::new(&mut text));
                    let shared = {
                        let mut cache = self.media_lists.borrow_mut();
                        match cache.get(text.as_str()) {
                            Some(list) => list.clone(),
                            None => {
                                let list = media.media_queries.clone();
                                // A page that writes ever new conditions must not grow this
                                // for good. A list left out is only not shared.
                                if cache.len() < MAX_SHARED_MEDIA_LISTS {
                                    cache.insert(text.as_str().into(), list.clone());
                                }
                                list
                            }
                        }
                    };
                    if !ServoArc::ptr_eq(&shared, &media.media_queries) {
                        found.push((index, shared));
                    }
                }
                children.extend(Self::child_rule_lists(rule, &guard));
            }
        }
        drop(guard);
        if !found.is_empty() {
            let mut guard = self.shared_lock.write();
            let rules = rules.write_with(&mut guard);
            for (index, shared) in found {
                let CssRule::Media(media) = &mut rules.0[index] else {
                    continue;
                };
                if let Some(rule) = ServoArc::get_mut(media) {
                    rule.media_queries = shared;
                } else {
                    *media = ServoArc::new(MediaRule {
                        media_queries: shared,
                        rules: media.rules.clone(),
                        source_location: media.source_location,
                    });
                }
            }
        }
        for child in children {
            self.share_media_lists_in(&child);
        }
    }

    fn child_rule_lists(
        rule: &CssRule,
        guard: &SharedRwLockReadGuard,
    ) -> Vec<ServoArc<Locked<CssRules>>> {
        let list = match rule {
            CssRule::Style(rule) => rule.read_with(guard).rules.clone(),
            CssRule::Media(rule) => Some(rule.rules.clone()),
            CssRule::Container(rule) => Some(rule.rules.clone()),
            CssRule::Supports(rule) => Some(rule.rules.clone()),
            CssRule::Page(rule) => Some(rule.read_with(guard).rules.clone()),
            CssRule::Document(rule) => Some(rule.rules.clone()),
            CssRule::LayerBlock(rule) => Some(rule.rules.clone()),
            CssRule::Scope(rule) => Some(rule.rules.clone()),
            CssRule::StartingStyle(rule) => Some(rule.rules.clone()),
            CssRule::AppearanceBase(rule) => Some(rule.rules.clone()),
            _ => None,
        };
        list.into_iter().collect()
    }

    /// A fresh key for a sheet entry; zero is never a key.
    pub(crate) fn alloc_sheet_key(&mut self) -> u32 {
        let rare = self.rare_doc_mut();
        rare.next_sheet_key = rare.next_sheet_key.wrapping_add(1).max(1);
        rare.next_sheet_key
    }

    /// Parse and append an author CSS stylesheet into Stylo.
    pub fn add_author_stylesheet(&mut self, css: &str) {
        self.settle_style_elements();
        let (arc, references) = self.build_stylesheet(css, None, None);
        self.note_attr_references(references);
        let features = self.selector_features(&arc);
        self.note_end_reach(features);
        let guard = self.shared_lock.read();
        self.stylist
            .append_stylesheet(DocumentStyleSheet(arc.clone()), &guard);
        drop(guard);
        let page_wide = sheet_has_page_wide_rules(&arc);
        let key = self.alloc_sheet_key();
        self.author_stylesheets.push(AuthorSheetEntry {
            key,
            sheet: arc,
            css: Arc::from(css),
            base_url: None,
            owner: None,
            media: None,
            conditions: SheetConditions::default(),
            import_parent: None,
            import_order: 0,
            disabled: false,
            has_has_selector: features.has_relative,
            has_sibling_selector: features.has_sibling,
            rule_texts: None,
            load: 0,
        });
        let at = self.author_stylesheets.len() - 1;
        let spec = SheetSpec {
            css: self.author_stylesheets[at].css.clone(),
            owner: None,
            tree: SheetTree::Document,
            media: None,
            media_conditions: &[],
            layer: None,
            supports: None,
            import_parent: None,
            disabled: false,
            base: None,
        };
        self.sand_insert_sheet(at, spec);
        self.note_sand_sheets_changed();
        self.recompute_selector_features();
        self.restyle_for_sheet(false, page_wide);
    }

    /// Iterate over the document's author stylesheets in cascade order. Call it only after
    /// [`Self::settle_style_elements`] or a style resolution: it cannot parse a pending sheet.
    pub fn author_stylesheets(&self) -> impl Iterator<Item = &ServoArc<Stylesheet>> {
        debug_assert!(!self.has_pending_style_elements(), "unsettled sheets");
        self.author_stylesheets.iter().map(|entry| &entry.sheet)
    }

    /// The `@counter-style` rules in effect in `tree`, a shadow root or the document. Stylo applied
    /// media, disabled sheets and layer order when styles were last resolved.
    fn counter_styles_in(
        &self,
        tree: NodeId,
    ) -> &LayerOrderedMap<ServoArc<Locked<CounterStyleRule>>> {
        let data = match self.shadow_root_data(tree) {
            Some(shadow) => &*shadow.cascade_data,
            None => self
                .stylist
                .cascade_data()
                .borrow_for_origin(Origin::Author),
        };
        &data.extra_data().counter_styles
    }

    /// Whether any `@counter-style` rule of the document's author sheets is in effect. Shadow trees
    /// do not count, because `has_shadow_counter_style_rules` asks for those.
    pub fn has_counter_style_rules(&self) -> bool {
        !self.counter_styles_in(self.root).is_empty()
    }

    /// Whether any shadow tree has a `@counter-style` rule. Only then can one name mean different
    /// rules, and only then does it matter which tree uses it.
    pub fn has_shadow_counter_style_rules(&self) -> bool {
        (0..self.shadows.len() as u32)
            .filter_map(|index| self.shadows.get(index))
            .any(|shadow| !shadow.cascade_data.extra_data().counter_styles.is_empty())
    }

    pub(super) fn any_sheet_has_page_wide_rules(&self) -> bool {
        self.author_stylesheets
            .iter()
            .any(|entry| sheet_has_page_wide_rules(&entry.sheet))
            || (0..self.shadows.len() as u32)
                .filter_map(|index| self.shadows.get(index))
                .any(|shadow| {
                    shadow
                        .author_stylesheets
                        .iter()
                        .any(|sheet| sheet_has_page_wide_rules(&sheet.0))
                })
    }

    /// The tree with the author rule that `name` means in `scope`: that tree itself, or the nearest
    /// one around it that has a rule. `None` leaves the name to the built-in styles.
    pub fn counter_style_tree(&self, name: &style::Atom, scope: NodeId) -> Option<NodeId> {
        let mut tree = scope;
        while self.counter_styles_in(tree).get(name).is_none() {
            let host = self.shadow_root_data(tree)?.host;
            tree = self.containing_shadow_root_id(host).unwrap_or(self.root);
        }
        Some(tree)
    }

    /// The author rule for `name` in `tree` itself, which `counter_style_tree` finds. It is a copy,
    /// because a caller that resolves `extends` holds several rules at once.
    pub fn counter_style_rule(&self, name: &style::Atom, tree: NodeId) -> Option<CounterStyleRule> {
        let rule = self.counter_styles_in(tree).get(name)?;
        let guard = self.shared_lock.read();
        Some(rule.read_with(&guard).clone())
    }

    /// Return the media attribute text stored for author stylesheet `index`.
    pub fn author_stylesheet_media(&self, index: usize) -> Option<&str> {
        self.author_stylesheets
            .get(index)
            .and_then(|entry| entry.media.as_deref())
    }

    /// Return the URL a `<link rel=stylesheet>` was last requested with.
    pub fn linked_stylesheet_url(&self, node: NodeId) -> Option<&str> {
        self.rare_doc
            .as_deref()
            .and_then(|rare| rare.linked_stylesheet_urls.get(&node))
            .map(String::as_str)
    }

    /// Record the URL a `<link rel=stylesheet>` was requested with.
    pub fn set_linked_stylesheet_url(&mut self, node: NodeId, url: &str) {
        if url.is_empty() {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.linked_stylesheet_urls.remove(&node);
            }
            return;
        }
        self.rare_doc_mut()
            .linked_stylesheet_urls
            .insert(node, url.to_owned());
    }

    /// Natural size of the `list-style-image` at `url`, `None` until it has loaded. Box
    /// construction needs it to choose between the image and the `list-style-type` marker.
    pub fn marker_image_size(&self, url: &str) -> Option<NaturalSize> {
        self.rare_doc.as_ref()?.marker_image_sizes.get(url).copied()
    }

    /// Record a loaded `list-style-image`. Returns whether that is news, in which case the
    /// damage rebuilds the list items, since no node is dirty when an image arrives.
    pub fn set_marker_image_size(&mut self, url: &str, size: NaturalSize) -> bool {
        if self.marker_image_size(url) == Some(size) {
            return false;
        }
        self.rare_doc_mut()
            .marker_image_sizes
            .insert(url.to_owned(), size);
        self.mark_preserve_damage();
        self.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        true
    }

    /// Natural size of a `content: url()` image at `url`, `None` until it has loaded. Box
    /// construction makes a replaced box for each loaded piece and none for the others.
    pub fn content_image_size(&self, url: &str) -> Option<NaturalSize> {
        self.rare_doc
            .as_ref()?
            .content_image_sizes
            .get(url)
            .copied()
    }

    /// Record a loaded `content: url()` image. Returns whether that is news, in which case
    /// the damage rebuilds the boxes that the image belongs to.
    pub fn set_content_image_size(&mut self, url: &str, size: NaturalSize) -> bool {
        if self.content_image_size(url) == Some(size) {
            return false;
        }
        self.rare_doc_mut()
            .content_image_sizes
            .insert(url.to_owned(), size);
        self.mark_preserve_damage();
        self.mark_damage(Damage::CONSTRUCT_BOX | Damage::LAYOUT | Damage::PAINT);
        true
    }

    /// Whether the stylesheet owned by `node` is disabled, `None` if it owns none. A changed
    /// `<style>` gets a new sheet with a state of its own, so that one is made first.
    pub fn stylesheet_disabled(&mut self, node: NodeId) -> Option<bool> {
        self.settle_style_elements();
        self.sheets().owner_disabled(node)
    }

    /// Enable or disable the stylesheet owned by `node` in the cascade.
    pub fn set_stylesheet_disabled(&mut self, node: NodeId, disabled: bool) -> bool {
        self.settle_style_elements();
        let Some(current) = self.sheets().owner_disabled(node) else {
            return false;
        };
        if current == disabled {
            return true;
        }
        {
            let dom = SandDom::new(self);
            self.sheets_mut().set_owner_disabled(node, disabled, &dom);
        }
        let Some(index) = self
            .author_stylesheets
            .iter()
            .position(|entry| entry.owner == Some(node) && entry.import_parent.is_none())
        else {
            let changed = self.set_shadow_sheet_disabled(node, disabled);
            if changed {
                self.note_sand_sheets_changed();
            }
            return changed;
        };
        let is_local = self.is_local_sheet(&self.author_stylesheets[index]);
        let page_wide = sheet_has_page_wide_rules(&self.author_stylesheets[index].sheet);
        for entry in self
            .author_stylesheets
            .iter_mut()
            .filter(|entry| entry.owner == Some(node))
        {
            entry.disabled = disabled;
            entry.sheet.set_disabled(disabled);
        }
        self.note_sand_sheets_changed();
        let origins = style::stylesheets::OriginSet::ORIGIN_AUTHOR
            | style::stylesheets::OriginSet::ORIGIN_USER
            | style::stylesheets::OriginSet::ORIGIN_USER_AGENT;
        self.stylist.force_stylesheet_origins_dirty(origins);
        self.full_restyle_needed = true;
        self.restyle_for_sheet(is_local, page_wide);
        true
    }

    fn insert_stylesheet_entry(
        &mut self,
        node: NodeId,
        css: &str,
        media: Option<&str>,
        index: usize,
        base_url: Option<&Url>,
        arrival: SheetArrival,
    ) -> bool {
        let (sheet, references) = self.build_stylesheet(css, media, base_url);
        self.note_attr_references(references);
        let features = self.selector_features(&sheet);
        self.note_end_reach(features);
        let rule_texts = KnownRules::hashed(css, &sheet);
        let key = self.alloc_sheet_key();
        let entry = AuthorSheetEntry {
            key,
            sheet,
            css: Arc::from(css),
            base_url: base_url.cloned(),
            owner: Some(node),
            media: media.map(str::to_owned),
            conditions: SheetConditions::default(),
            import_parent: None,
            import_order: 0,
            disabled: arrival.disabled,
            has_has_selector: features.has_relative,
            has_sibling_selector: features.has_sibling,
            rule_texts,
            load: 0,
        };
        let page_wide = sheet_has_page_wide_rules(&entry.sheet);
        let is_local = !arrival.disabled
            && !arrival.replaced
            && media.is_none()
            && self.is_local_sheet(&entry);
        if let Some(shadow) = self.containing_shadow_root_for(node) {
            entry.sheet.set_disabled(arrival.disabled);
            let css_text = entry.css.clone();
            let sheet = entry.sheet;
            if self.insert_shadow_sheet_for_style(shadow, node, sheet, features, css_text, media) {
                self.set_element_has_stylesheet(node, true);
            }
            self.restyle_for_sheet(is_local, page_wide);
            return true;
        }
        self.insert_parsed_stylesheet(node, entry, index);
        self.restyle_for_sheet(is_local, page_wide);
        true
    }

    pub(super) fn insert_parsed_stylesheet(
        &mut self,
        node: NodeId,
        entry: AuthorSheetEntry,
        index: usize,
    ) {
        let sheet = DocumentStyleSheet(entry.sheet.clone());
        let insert_at = index.min(self.author_stylesheets.len());
        let before = self
            .author_stylesheets
            .get(insert_at)
            .map(|entry| DocumentStyleSheet(entry.sheet.clone()));
        let spec = SheetSpec {
            css: entry.css.clone(),
            owner: entry.owner,
            tree: SheetTree::Document,
            media: entry.media.as_deref(),
            media_conditions: &entry.conditions.media,
            layer: entry.conditions.layer.as_deref(),
            supports: entry.conditions.supports.as_deref(),
            import_parent: entry.import_parent,
            disabled: entry.disabled,
            base: entry.base_url.as_ref(),
        };
        self.sand_insert_sheet(insert_at, spec);
        self.author_stylesheets.insert(insert_at, entry);
        self.note_sand_sheets_changed();
        self.recompute_selector_features();
        let guard = self.shared_lock.read();
        match before {
            Some(before) => self.stylist.insert_stylesheet_before(sheet, before, &guard),
            None => self.stylist.append_stylesheet(sheet, &guard),
        }
        drop(guard);
        self.set_element_has_stylesheet(node, true);
    }

    /// Insert a stylesheet owned by `node` at an explicit cascade index.
    pub fn insert_stylesheet_at(
        &mut self,
        node: NodeId,
        css: &str,
        media: Option<&str>,
        index: usize,
    ) -> bool {
        if self.element(node).is_none() {
            return false;
        }
        self.settle_style_elements();
        let replaced = self.remove_stylesheet_for_node(node);
        let arrival = SheetArrival {
            disabled: false,
            replaced,
        };
        self.insert_stylesheet_entry(node, css, media, index, None, arrival)
    }

    /// Collect every `@font-face` rule from the document's author stylesheets.
    pub fn collect_font_face_rules(&mut self) -> Vec<ServoArc<Locked<FontFaceRule>>> {
        self.settle_style_elements();
        let guard = self.shared_lock.read();
        let mut rules = Vec::new();
        for entry in &self.author_stylesheets {
            if entry.disabled {
                continue;
            }
            let contents = entry.sheet.contents.read_with(&guard);
            for rule in contents.rules(&guard) {
                if let CssRule::FontFace(rule) = rule {
                    rules.push(rule.clone());
                }
            }
        }
        rules
    }

    /// The text of the shadow sheet owned by `node` in `shadow`.
    fn shadow_sheet_css(&self, shadow: NodeId, node: NodeId) -> Option<Arc<str>> {
        let payload = self.shadow_payload_idx(shadow)?;
        let list = self.shadow_sheet_entries.get(&shadow)?;
        let owners = &self.shadows.get(payload)?.sheet_owners;
        let pos = owners.iter().enumerate().position(|(index, (owner, _))| {
            *owner == Some(node)
                && list
                    .get(index)
                    .is_none_or(|entry| entry.import_parent.is_none())
        })?;
        list.get(pos).map(|entry| entry.css.clone())
    }

    /// Add a stylesheet scoped to `shadow_root`.
    pub fn add_shadow_stylesheet(&mut self, shadow_root: NodeId, css: &str) {
        let Some(payload) = self.shadow_payload_idx(shadow_root) else {
            return;
        };
        self.settle_style_elements();
        let (sheet, references) = self.build_stylesheet(css, None, None);
        self.note_attr_references(references);
        let features = self.selector_features(&sheet);
        self.note_end_reach(features);
        let page_wide = sheet_has_page_wide_rules(&sheet);
        let sheet = DocumentStyleSheet(sheet);
        let guard = self.shared_lock.read();
        let added = if let Some(data) = self.shadows.get_mut(payload) {
            data.author_stylesheets
                .append_stylesheet(sheet.clone(), &guard);
            data.sheet_owners.push((None, sheet));
            data.author_styles_dirty = true;
            true
        } else {
            false
        };
        drop(guard);
        if added {
            let key = self.alloc_sheet_key();
            self.shadow_sheet_entries
                .entry(shadow_root)
                .or_default()
                .push(ShadowSheetEntry {
                    key,
                    css: Arc::from(css),
                    media: None,
                    conditions: SheetConditions::default(),
                    import_parent: None,
                    import_order: 0,
                });
            let host = self
                .shadows
                .get(payload)
                .map_or(shadow_root, |data| data.host);
            let spec = SheetSpec {
                css: Arc::from(css),
                owner: Some(shadow_root),
                tree: SheetTree::Shadow(host),
                media: None,
                media_conditions: &[],
                layer: None,
                supports: None,
                import_parent: None,
                disabled: false,
                base: None,
            };
            self.sand_add_sheet(spec);
        }
        self.note_sand_sheets_changed();
        self.note_shadow_features(shadow_root, None, features);
        self.note_rules(page_wide);
    }

    /// Add an owner-tagged stylesheet (for a `<link>` element).
    pub fn add_linked_stylesheet(&mut self, node: NodeId, css: &str, media: Option<&str>) {
        if self.element(node).is_none() {
            return;
        }
        self.settle_style_elements();
        let replaced = self.remove_stylesheet_for_node(node);
        let base = self
            .linked_stylesheet_url(node)
            .and_then(|url| Url::parse(url).ok());
        let is_disabled = self.starts_disabled(node);
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        let arrival = SheetArrival {
            disabled: is_disabled,
            replaced,
        };
        self.insert_stylesheet_entry(node, css, media, insert_at, base.as_ref(), arrival);
        let rare = self.rare_doc_mut();
        rare.linked_loads = rare.linked_loads.wrapping_add(1).max(1);
        let load = rare.linked_loads;
        let mut entries = self.author_stylesheets.iter_mut();
        if let Some(entry) =
            entries.find(|entry| entry.owner == Some(node) && entry.import_parent.is_none())
        {
            entry.load = load;
            entry.disabled = is_disabled;
            entry.sheet.set_disabled(is_disabled);
        }
    }

    /// Attach a stylesheet parsed earlier when its quirks mode and media list still match.
    pub fn attach_preparsed_stylesheet(
        &mut self,
        node: NodeId,
        preparsed: &PreparsedStylesheet,
        media: Option<&str>,
    ) -> bool {
        if self.element(node).is_none() {
            return false;
        }
        if self.quirks_mode != preparsed.quirks || preparsed.media.as_deref() != media {
            return false;
        }
        self.settle_style_elements();
        let replaced = self.remove_stylesheet_for_node(node);
        let sheet = preparsed.sheet.clone();
        self.share_media_lists(&sheet);
        self.note_attr_references(preparsed.references.clone());
        let features = self.selector_features(&sheet);
        self.note_end_reach(features);
        let is_disabled = self.starts_disabled(node);
        let base_url = self
            .linked_stylesheet_url(node)
            .and_then(|url| Url::parse(url).ok());
        let key = self.alloc_sheet_key();
        let entry = AuthorSheetEntry {
            key,
            sheet,
            css: preparsed.css.clone(),
            base_url,
            owner: Some(node),
            media: media.map(str::to_owned),
            conditions: SheetConditions::default(),
            import_parent: None,
            import_order: 0,
            disabled: is_disabled,
            has_has_selector: features.has_relative,
            has_sibling_selector: features.has_sibling,
            rule_texts: preparsed.rule_texts.clone(),
            load: 0,
        };
        let page_wide = sheet_has_page_wide_rules(&entry.sheet);
        let is_local = !is_disabled && !replaced && media.is_none() && self.is_local_sheet(&entry);
        if let Some(shadow) = self.containing_shadow_root_for(node) {
            entry.sheet.set_disabled(is_disabled);
            let css_text = entry.css.clone();
            let sheet = entry.sheet;
            if self.insert_shadow_sheet_for_style(shadow, node, sheet, features, css_text, media) {
                self.set_element_has_stylesheet(node, true);
            }
            self.restyle_for_sheet(is_local, page_wide);
            return true;
        }
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        self.insert_parsed_stylesheet(node, entry, insert_at);
        self.restyle_for_sheet(is_local, page_wide);
        let rare = self.rare_doc_mut();
        rare.linked_loads = rare.linked_loads.wrapping_add(1).max(1);
        let load = rare.linked_loads;
        let mut entries = self.author_stylesheets.iter_mut();
        if let Some(entry) =
            entries.find(|entry| entry.owner == Some(node) && entry.import_parent.is_none())
        {
            entry.load = load;
            entry.disabled = is_disabled;
            entry.sheet.set_disabled(is_disabled);
        }
        true
    }

    /// Give the stylesheet owned by `node` another media list. The new sheet shares the parsed
    /// rules, so nobody has to keep the text for a `media` that changes after the load.
    pub fn set_linked_stylesheet_media(&mut self, node: NodeId, media: Option<&str>) -> bool {
        self.settle_style_elements();
        if let Some(shadow) = self.containing_shadow_root_for(node) {
            return self.set_shadow_linked_media(shadow, node, media);
        }
        let mut entries = self.author_stylesheets.iter();
        let Some(old) =
            entries.find(|entry| entry.owner == Some(node) && entry.import_parent.is_none())
        else {
            return false;
        };
        let guard = self.shared_lock.read();
        let contents = old.sheet.contents.read_with(&guard).clone();
        drop(guard);
        let entry = AuthorSheetEntry {
            key: old.key,
            sheet: self.feed_stylo_sheet_with_media(contents, media, old.disabled),
            css: old.css.clone(),
            base_url: old.base_url.clone(),
            owner: Some(node),
            media: media.map(str::to_owned),
            conditions: SheetConditions::default(),
            import_parent: None,
            import_order: 0,
            disabled: old.disabled,
            has_has_selector: old.has_has_selector,
            has_sibling_selector: old.has_sibling_selector,
            rule_texts: None,
            load: old.load,
        };
        let page_wide = sheet_has_page_wide_rules(&entry.sheet);
        self.forget_pending_style(node);
        self.forget_deferred_style(node);
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.edited_links.remove(&node);
        }
        self.remove_parsed_stylesheet_keeping_imports(node);
        let len = self.author_stylesheets.len();
        let insert_at =
            self.sheet_insert_index(node, len, |index| self.author_stylesheets[index].owner);
        self.insert_parsed_stylesheet(node, entry, insert_at);
        self.restyle_for_sheet(false, page_wide);
        true
    }

    /// Give the sheet of a `<link>` in `shadow` another media list, keeping its parsed rules.
    fn set_shadow_linked_media(
        &mut self,
        shadow: NodeId,
        node: NodeId,
        media: Option<&str>,
    ) -> bool {
        let Some((_, old)) = self.shadow_sheet(node) else {
            return false;
        };
        let guard = self.shared_lock.read();
        let contents = old.0.contents.read_with(&guard).clone();
        drop(guard);
        let sheet = self.feed_stylo_sheet_with_media(contents, media, old.0.disabled());
        let features = self.selector_features(&sheet);
        self.note_end_reach(features);
        let page_wide = sheet_has_page_wide_rules(&old.0) || sheet_has_page_wide_rules(&sheet);
        let css = self.shadow_sheet_css(shadow, node).unwrap_or_default();
        self.remove_shadow_sheet_for_node(shadow, node);
        if self.insert_shadow_sheet_for_style(shadow, node, sheet, features, css, media) {
            self.set_element_has_stylesheet(node, true);
        }
        self.restyle_for_sheet(false, page_wide);
        true
    }

    /// Call `visit` for every node that owns a stylesheet; stop early when it returns true.
    pub(super) fn any_stylesheet_owner(&self, mut visit: impl FnMut(NodeId) -> bool) -> bool {
        for entry in &self.author_stylesheets {
            if let Some(owner) = entry.owner {
                if visit(owner) {
                    return true;
                }
            }
        }
        if let Some(rare) = self.rare_doc.as_deref() {
            for &owner in &rare.pending_style_elements {
                if visit(owner) {
                    return true;
                }
            }
        }
        if !self.has_shadow_roots() {
            return false;
        }
        for data in (0..self.shadows.len() as u32).filter_map(|index| self.shadows.get(index)) {
            for &(owner, _) in &data.sheet_owners {
                if let Some(owner) = owner {
                    if visit(owner) {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub(super) fn has_owned_stylesheet_under(&self, root: NodeId, include_root: bool) -> bool {
        self.any_stylesheet_owner(|owner| self.is_descendant_of(owner, root, include_root))
    }

    /// Whether `node` has a stylesheet in the document or a shadow root, or gets one as soon as
    /// something reads the sheets.
    pub fn owns_stylesheet(&self, node: NodeId) -> bool {
        self.is_style_pending(node)
            || self
                .element(node)
                .is_some_and(|el| el.flags & EL_HAS_STYLESHEET != 0)
    }

    /// Remove every stylesheet owned by `node` from the document or its shadow root.
    pub fn remove_stylesheet_for_node(&mut self, node: NodeId) -> bool {
        let was_pending = self.forget_pending_style(node);
        let was_deferred = self.forget_deferred_style(node);
        if let Some(rare) = self.rare_doc.as_mut() {
            rare.edited_links.remove(&node);
        }
        self.remove_parsed_stylesheet(node) || was_pending || was_deferred
    }

    pub(super) fn remove_parsed_stylesheet(&mut self, node: NodeId) -> bool {
        self.remove_parsed_stylesheet_inner(node, true)
    }

    /// Remove the sheet of `node` but leave the sheets its `@import` rules brought.
    pub(super) fn remove_parsed_stylesheet_keeping_imports(&mut self, node: NodeId) -> bool {
        self.remove_parsed_stylesheet_inner(node, false)
    }

    fn remove_parsed_stylesheet_inner(&mut self, node: NodeId, include_imports: bool) -> bool {
        let has_sheet = self
            .element(node)
            .is_some_and(|el| el.flags & EL_HAS_STYLESHEET != 0);
        if !has_sheet {
            return false;
        }
        let mut removed = false;
        let mut removed_shadow = false;
        let mut removed_page_wide = false;
        let mut is_local = true;
        let guard = self.shared_lock.read();
        let mut index = 0;
        while index < self.author_stylesheets.len() {
            let entry = &self.author_stylesheets[index];
            let keep = !include_imports && entry.import_parent.is_some();
            if entry.owner == Some(node) && !keep {
                let entry = self.author_stylesheets.remove(index);
                is_local &= self.is_local_sheet(&entry);
                removed_page_wide |= sheet_has_page_wide_rules(&entry.sheet);
                self.stylist
                    .remove_stylesheet(DocumentStyleSheet(entry.sheet), &guard);
                removed = true;
            } else {
                index += 1;
            }
        }
        drop(guard);
        for shadow_index in 0..self.shadows.len() as u32 {
            let shadow_node = self
                .shadows
                .get(shadow_index)
                .and_then(|data| self.attached_shadow_root_id(data.host));
            let Some(data) = self.shadows.get_mut(shadow_index) else {
                continue;
            };
            let guard = self.shared_lock.read();
            let custom_media = style::stylesheets::CustomMediaMap::default();
            let mut pos = 0;
            while pos < data.sheet_owners.len() {
                let keep_import = !include_imports
                    && shadow_node
                        .and_then(|shadow| self.shadow_sheet_entries.get(&shadow))
                        .and_then(|list| list.get(pos))
                        .is_some_and(|entry| entry.import_parent.is_some());
                if data.sheet_owners[pos].0 == Some(node) && !keep_import {
                    let (_, sheet) = data.sheet_owners.remove(pos);
                    removed_page_wide |= sheet_has_page_wide_rules(&sheet.0);
                    data.author_stylesheets
                        .remove_stylesheet(None, &custom_media, sheet, &guard);
                    data.author_styles_dirty = true;
                    let list =
                        shadow_node.and_then(|shadow| self.shadow_sheet_entries.get_mut(&shadow));
                    remove_shadow_sheet_text(list, pos);
                    removed = true;
                    removed_shadow = true;
                } else {
                    pos += 1;
                }
            }
        }
        if removed {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.shadow_sheet_features
                    .retain(|&(_, owner, _, _)| owner != Some(node));
            }
            if include_imports {
                self.sheets_mut().remove_by_node(node);
            } else {
                self.sheets_mut().remove_own_sheet_by_node(node);
            }
            self.note_sand_sheets_changed();
            self.recompute_selector_features();
            self.set_element_has_stylesheet(node, false);
            self.damage.insert(Damage::STYLE);
            if removed_page_wide {
                self.note_rules(true);
            } else if removed_shadow || !is_local {
                self.bump_style_epoch_ordinary();
            }
        }
        removed
    }

    pub(super) fn remove_shadow_sheet_for_node(&mut self, shadow: NodeId, node: NodeId) -> bool {
        let Some(payload) = self.shadow_payload_idx(shadow) else {
            return false;
        };
        let guard = self.shared_lock.read();
        let custom_media = style::stylesheets::CustomMediaMap::default();
        let Some(data) = self.shadows.get_mut(payload) else {
            return false;
        };
        let mut removed = false;
        let mut pos = 0;
        while pos < data.sheet_owners.len() {
            if data.sheet_owners[pos].0 == Some(node) {
                let (_, sheet) = data.sheet_owners.remove(pos);
                data.author_stylesheets
                    .remove_stylesheet(None, &custom_media, sheet, &guard);
                data.author_styles_dirty = true;
                remove_shadow_sheet_text(self.shadow_sheet_entries.get_mut(&shadow), pos);
                removed = true;
            } else {
                pos += 1;
            }
        }
        drop(guard);
        if removed {
            if let Some(rare) = self.rare_doc.as_mut() {
                rare.shadow_sheet_features
                    .retain(|&(owner_shadow, owner, _, _)| {
                        owner_shadow != shadow || owner != Some(node)
                    });
            }
            self.sheets_mut().remove_by_node(node);
            self.note_sand_sheets_changed();
            self.recompute_selector_features();
            self.set_element_has_stylesheet(node, false);
        }
        removed
    }

    pub(super) fn set_element_has_stylesheet(&mut self, node: NodeId, has: bool) {
        if let Some(el) = self.element_mut(node) {
            if has {
                el.flags |= EL_HAS_STYLESHEET;
            } else {
                el.flags &= !EL_HAS_STYLESHEET;
            }
        }
    }

    pub(super) fn sheet_insert_index(
        &self,
        node: NodeId,
        len: usize,
        owner_at: impl Fn(usize) -> Option<NodeId>,
    ) -> usize {
        if len == 0 {
            return 0;
        }
        if let Some(last) = owner_at(len - 1) {
            if self.node_is_after_in_tree(node, last) {
                return len;
            }
        }
        for index in 0..len {
            if let Some(other) = owner_at(index) {
                if self.node_precedes(node, other) {
                    return index;
                }
            }
        }
        len
    }

    fn node_is_after_in_tree(&self, node: NodeId, other: NodeId) -> bool {
        if node == other {
            return false;
        }
        let node_parent = self.links(node).and_then(|links| links.parent);
        let other_parent = self.links(other).and_then(|links| links.parent);
        if node_parent.is_some() && node_parent == other_parent {
            let mut current = self.prev_sibling(node);
            while let Some(id) = current {
                if id == other {
                    return true;
                }
                current = self.prev_sibling(id);
            }
            return false;
        }
        self.node_precedes(other, node)
    }

    pub(super) fn collect_element_text(&self, node: NodeId) -> Cow<'_, str> {
        let is_text = |id: NodeId| {
            self.links(id)
                .is_some_and(|links| links.kind == NodeKind::Text)
        };
        let first = self.links(node).and_then(|links| links.first_child());
        if let Some(first) = first {
            let has_next = self
                .links(first)
                .and_then(|links| links.next_sibling)
                .is_some();
            if is_text(first) && !has_next {
                return Cow::Borrowed(self.text(first).unwrap_or(""));
            }
        }
        let mut css = String::new();
        let mut child = first;
        while let Some(id) = child {
            if is_text(id) {
                css.push_str(self.text(id).unwrap_or(""));
            }
            child = self.links(id).and_then(|links| links.next_sibling);
        }
        Cow::Owned(css)
    }

    pub(super) fn is_connected_to_root(&self, node: NodeId) -> bool {
        let mut current = Some(node);
        while let Some(id) = current {
            if id == self.root {
                return true;
            }
            if self.is_template_contents(id) {
                return false;
            }
            if self
                .links(id)
                .is_some_and(|links| links.kind == NodeKind::ShadowRoot)
            {
                return false;
            }
            current = self.links(id).and_then(|links| links.parent);
        }
        false
    }

    pub(super) fn ancestor_path(&self, node: NodeId) -> Vec<NodeId> {
        let mut path = Vec::new();
        let mut current = Some(node);
        while let Some(id) = current {
            path.push(id);
            current = self.links(id).and_then(|links| links.parent);
        }
        path.reverse();
        path
    }

    pub(super) fn node_precedes(&self, first: NodeId, second: NodeId) -> bool {
        if first == second {
            return false;
        }
        let path_a = self.ancestor_path(first);
        let path_b = self.ancestor_path(second);
        let common = path_a
            .iter()
            .zip(path_b.iter())
            .take_while(|(a, b)| a == b)
            .count();
        if common == 0 {
            return false;
        }
        if common == path_a.len() || common == path_b.len() {
            return path_a.len() < path_b.len();
        }
        let parent = path_a[common - 1];
        let child_a = path_a[common];
        let child_b = path_b[common];
        let mut child = self.links(parent).and_then(|links| links.first_child());
        while let Some(id) = child {
            if id == child_a {
                return true;
            }
            if id == child_b {
                return false;
            }
            child = self.links(id).and_then(|links| links.next_sibling);
        }
        false
    }
}

/// Parse a media attribute list against a base, quirks mode and shared lock.
fn parse_media_list_for(
    media: Option<&str>,
    url_extra_data: &UrlExtraData,
    quirks_mode: QuirksMode,
    shared_lock: &SharedRwLock,
) -> ServoArc<Locked<MediaList>> {
    let list = match media {
        Some(css) if !css.trim().is_empty() => {
            let mut parser = CssParser::new(css);
            let mut context = ParserContext::new(
                Origin::Author,
                url_extra_data,
                None,
                ParsingMode::DEFAULT,
                quirks_mode,
                Cow::Owned(Namespaces::default()),
                None,
                None,
                AttrTaint::default(),
            );
            MediaList::parse(&mut context, &mut parser)
        }
        _ => MediaList::empty(),
    };
    ServoArc::new(shared_lock.wrap(list))
}

/// The one feed that parses DOM sheet CSS into a Stylo `Stylesheet` while Stylo still computes.
/// Cut this function and the two `feed_stylo_*` helpers with Stylo's sheet store.
fn feed_stylo_sheet(
    source: Arc<str>,
    range: std::ops::Range<usize>,
    url_extra_data: UrlExtraData,
    media: Option<&str>,
    shared_lock: &SharedRwLock,
    quirks: QuirksMode,
) -> ServoArc<Stylesheet> {
    #[cfg(test)]
    SHEET_PARSES.set(SHEET_PARSES.get() + 1);
    let media_list = parse_media_list_for(media, &url_extra_data, quirks, shared_lock);
    let sheet = Stylesheet::from_shared(
        source,
        range,
        url_extra_data,
        Origin::Author,
        media_list,
        shared_lock.clone(),
        None,
        None,
        quirks,
        AllowImportRules::No,
    );
    ServoArc::new(sheet)
}
